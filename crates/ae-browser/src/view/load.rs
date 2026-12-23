//! Navigation, history and the documents that come out of them.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::{
    Cancel, EmbedError, FetchedDocument, HANG_THRESHOLD, HistoryEntry, HistoryState, HistoryStep,
    IsolatedSession, IsolationMode, LOAD_DEADLINE, LoadEvent, Navigation, NavigationDecision,
    NavigationId, NavigationRequest, NewWindowRequest, Outcome, PageState, PendingNavigation,
    ReputationCheck, ReputationDecision, ResultSender, Url, View, ViewCommand, Waiter,
    empty_document_state, endpoint, failed, fetch_document, is_fragment_navigation, site_of,
    system_font_bundle,
};

impl View {
    pub(super) fn next_navigation(&self) -> NavigationId {
        NavigationId(self.host.next_navigation.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) fn navigation_is_rendering(&self) -> bool {
        self.navigation
            .as_ref()
            .is_some_and(|navigation| navigation.rendering.is_some())
    }

    /// Starts loading `request`, ending whatever was loading.
    ///
    /// Spec: WHATWG HTML §7.4.2.2 (beginning navigation).
    pub(super) fn navigate(
        &mut self,
        id: NavigationId,
        request: NavigationRequest,
        step: HistoryStep,
        tx: Option<ResultSender<NavigationId>>,
    ) {
        if let Err(error) = self.may_navigate(&request) {
            if let Some(tx) = tx {
                tx.send(Err(error));
            }
            return;
        }
        self.end_navigation("a newer navigation replaced this one");
        self.delegate.on_load(
            id,
            &LoadEvent::Started {
                url: request.url.clone(),
            },
        );
        if step == HistoryStep::Push && request.body.is_none() && request.html_override.is_none() {
            if self.session.is_some() && is_fragment_navigation(&self.page.url, &request.url) {
                self.navigate_to_fragment(id, request, tx);
                return;
            }
        }
        let cancel = Arc::new(Cancel::default());
        self.navigation = Some(Navigation {
            id,
            request: request.clone(),
            step,
            cancel: Arc::clone(&cancel),
            tx,
            rendering: None,
        });
        let host = self.host.clone();
        let commands = self.commands.clone();
        let loader = std::thread::Builder::new()
            .name("ae-browser-document".to_owned())
            .spawn(move || {
                let result = fetch_document(&host.network, &host.partition, &request, &cancel);
                let _ = commands.send(ViewCommand::Fetched { id, result });
            });
        if let Err(error) = loader {
            self.fail_navigation(&failed(error.to_string()));
        }
    }

    fn may_navigate(&self, request: &NavigationRequest) -> Result<(), EmbedError> {
        let check = ReputationCheck {
            url: request.url.clone(),
        };
        if self.delegate.on_url_reputation(&check) == ReputationDecision::Block {
            return Err(failed("navigation blocked by reputation hook"));
        }
        if self.delegate.on_navigation(&request.url) == NavigationDecision::Cancel {
            return Err(failed("navigation cancelled by delegate"));
        }
        Ok(())
    }

    /// Moves within the live document.
    ///
    /// Spec: WHATWG HTML §7.4.2.3.3 (fragment navigations).
    fn navigate_to_fragment(
        &mut self,
        id: NavigationId,
        request: NavigationRequest,
        tx: Option<ResultSender<NavigationId>>,
    ) {
        let fragment = Url::parse(&request.url)
            .ok()
            .and_then(|url| url.fragment().map(str::to_owned))
            .unwrap_or_default();
        let script = format!("void (location.hash = {})", js_string(&fragment));
        let submitted = self.submit(|session, trace| {
            session.submit_eval(session.root_frame(), &script, trace, Instant::now())
        });
        match submitted {
            Ok(request_id) => {
                self.waiting.insert(request_id, Waiter::Location);
            }
            Err(error) => {
                if let Some(tx) = tx {
                    tx.send(Err(error));
                }
                return;
            }
        }
        let url = request.url.clone();
        self.commit_history(HistoryStep::Push, request, &url);
        self.page.url.clone_from(&url);
        self.report_commit(id, url);
        if let Some(tx) = tx {
            tx.send(Ok(id));
        }
        self.delegate.on_page_state(&self.page);
        self.refresh_state();
    }

    /// Steps through the history; zero reloads.
    ///
    /// Spec: WHATWG HTML §7.4.3 (reloading and traversing).
    pub(super) fn traverse(
        &mut self,
        id: NavigationId,
        delta: i32,
        tx: ResultSender<NavigationId>,
    ) {
        let target = isize::try_from(delta)
            .ok()
            .and_then(|delta| self.position.checked_add_signed(delta));
        let Some((target, entry)) = target.and_then(|at| Some((at, self.history.get(at)?))) else {
            tx.send(Err(failed(match delta {
                0 => "there is nothing to reload",
                ..0 => "there is no earlier entry",
                _ => "there is no later entry",
            })));
            return;
        };
        let mut request = entry.request.clone();
        // A same-document change left the entry at another URL.
        if request.html_override.is_none() && request.body.is_none() {
            request.url.clone_from(&entry.url);
        }
        self.navigate(id, request, HistoryStep::To(target), Some(tx));
    }

    /// Follows what the page's own script asked for.
    pub(super) fn page_navigates(&mut self, pending: PendingNavigation) {
        let id = self.next_navigation();
        if pending.reload {
            let (_, tx) = crate::contract::PendingResult::pair();
            self.traverse(id, 0, tx);
            return;
        }
        let step = if pending.replace {
            HistoryStep::Replace
        } else {
            HistoryStep::Push
        };
        self.follow(id, &pending.url, None, step);
    }

    /// Follows a URL that came from the page.
    pub(super) fn follow(
        &mut self,
        id: NavigationId,
        href: &str,
        target: Option<&str>,
        step: HistoryStep,
    ) {
        let base = Url::parse(&self.page.url).ok();
        let Ok(url) = Url::parse_with_base(href, base.as_ref()) else {
            return;
        };
        if url.scheme() == "javascript" {
            let source = ae_url::percent_decode_str(url.href().split_at("javascript:".len()).1);
            let submitted = self.submit(|session, trace| {
                session.submit_eval(session.root_frame(), &source, trace, Instant::now())
            });
            if let Ok(request) = submitted {
                self.waiting.insert(request, Waiter::Location);
            }
            return;
        }
        // A page cannot open a top-level `data:` document in its place.
        if !matches!(url.scheme(), "http" | "https" | "about") {
            return;
        }
        let new_window = target.is_some_and(|target| {
            !matches!(
                target.to_ascii_lowercase().as_str(),
                "" | "_self" | "_top" | "_parent"
            )
        });
        if new_window {
            self.delegate
                .on_new_window(&NewWindowRequest { url: url.href() });
            return;
        }
        let mut request = NavigationRequest::get(url.href());
        request.referrer = base
            .filter(|base| matches!(base.scheme(), "http" | "https"))
            .map(|base| {
                // Spec: Referrer Policy §8.3 (strict-origin-when-cross-origin).
                if base.origin() == url.origin() {
                    base.serialize(true)
                } else {
                    format!("{}/", base.origin())
                }
            })
            .filter(|referrer| !(referrer.starts_with("https:") && url.scheme() == "http"));
        self.navigate(id, request, step, None);
    }

    /// Ends the navigation in flight, or interrupts the page's script.
    pub(super) fn stop(&mut self) {
        if self.navigation.is_some() {
            self.end_navigation("navigation stopped");
        } else if let Some(session) = self.session.as_mut() {
            session.stop_frame(session.root_frame(), &mut self.trace);
        }
    }

    fn end_navigation(&mut self, reason: &str) {
        let Some(navigation) = self.navigation.take() else {
            return;
        };
        navigation.cancel.cancel();
        if navigation.rendering.is_some()
            && let Some(session) = self.session.as_mut()
        {
            session.stop_frame(session.root_frame(), &mut self.trace);
        }
        self.delegate.on_load(navigation.id, &LoadEvent::Stopped);
        if let Some(tx) = navigation.tx {
            tx.send(Err(failed(reason)));
        }
    }

    fn fail_navigation(&mut self, error: &EmbedError) {
        let Some(navigation) = self.navigation.take() else {
            return;
        };
        self.delegate.on_load(
            navigation.id,
            &LoadEvent::Failed {
                url: navigation.request.url,
                reason: error.to_string(),
            },
        );
        if let Some(tx) = navigation.tx {
            tx.send(Err(failed(error.to_string())));
        }
    }

    /// Gives a fetched document to the renderer its site belongs to.
    pub(super) fn fetched(
        &mut self,
        id: NavigationId,
        result: Result<FetchedDocument, EmbedError>,
    ) {
        if self.navigation.as_ref().is_none_or(|at| at.id != id) {
            return;
        }
        let submitted = result.and_then(|document| self.render(id, &document));
        if let Err(error) = submitted {
            self.fail_navigation(&error);
        }
    }

    fn render(&mut self, id: NavigationId, document: &FetchedDocument) -> Result<(), EmbedError> {
        let site = site_of(&document.url);
        if self.session.is_none() || self.site.as_deref() != Some(site.as_str()) {
            self.open_session(&document.url)?;
            self.site = Some(site);
        }
        let loader = Url::parse(&document.url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .and_then(|url| self.host.partition.key_for(&url))
            .map(|key| endpoint::open(Arc::clone(&self.host.network), key))
            .transpose()
            .map_err(|err| failed(err.to_string()))?;
        self.resized = false;
        self.ticking = false;
        self.next_tick = None;
        let extent = self.extent;
        let request = self.submit(|session, trace| {
            session.set_extent(extent);
            let (frame, now) = (session.root_frame(), Instant::now());
            match loader {
                Some(loader) => session.submit_load_with_loader(
                    frame,
                    &document.url,
                    &document.html,
                    loader,
                    trace,
                    now,
                ),
                None => session.submit_load(frame, &document.url, &document.html, trace, now),
            }
        })?;
        self.waiting.insert(request, Waiter::Load(id));
        if let Some(navigation) = self.navigation.as_mut() {
            navigation.rendering = Some((request, document.url.clone()));
        }
        Ok(())
    }

    /// Moves the view to the renderer of `url`'s site.
    fn open_session(&mut self, url: &str) -> Result<(), EmbedError> {
        // Answers of the old renderer would carry the new one's request ids.
        for (_, waiter) in std::mem::take(&mut self.waiting) {
            self.answer(waiter, Err(failed("the page was replaced")));
        }
        if let Some(old) = self.session.take() {
            let _ = old.shutdown();
        }
        let mut session = IsolatedSession::with_browser_kernel(
            Arc::clone(&self.host.kernel),
            self.host.partition.storage_id,
            url,
            IsolationMode::Site,
        )
        .map_err(|err| failed(format!("start the page's process: {err}")))?;
        session.set_load_deadline(LOAD_DEADLINE);
        session.set_hang_threshold(HANG_THRESHOLD);
        if self.host.system_fonts {
            let bundle = system_font_bundle();
            let process = session
                .root_process()
                .map_err(|err| failed(err.to_string()))?;
            let pid = session.frame_os_pid(session.root_frame()).ok();
            if !bundle.is_empty() && self.host.telemetry.needs_fonts(pid) {
                session
                    .attach_font_bundle(process, bundle)
                    .map_err(|err| failed(err.to_string()))?;
            }
        }
        self.session = Some(session);
        Ok(())
    }

    /// Commits the document whose load finished.
    pub(super) fn loaded(&mut self, id: NavigationId, result: Result<Outcome, EmbedError>) {
        if self.navigation.as_ref().is_none_or(|at| at.id != id) {
            return;
        }
        let frame = match result {
            Ok(Outcome::Load(frame)) => frame,
            other => {
                self.fail_navigation(&super::unexpected(other));
                return;
            }
        };
        let Some(navigation) = self.navigation.take() else {
            return;
        };
        let url = navigation
            .rendering
            .map_or_else(|| navigation.request.url.clone(), |(_, url)| url);
        self.epoch = Instant::now();
        self.committed_url.clone_from(&url);
        self.page = PageState {
            url: url.clone(),
            ..PageState::default()
        };
        self.document = empty_document_state();
        self.host.telemetry.set_renderer(self.id, frame.os_process_id);
        let scroll = self.commit_history(navigation.step, navigation.request, &url);
        self.present(&frame);
        self.report_commit(id, url);
        if scroll != (0, 0) {
            let submitted = self.submit(|session, trace| {
                let frame = session.root_frame();
                session.submit_scroll(frame, scroll.0, scroll.1, trace, Instant::now())
            });
            if let Ok(request) = submitted {
                self.waiting.insert(request, Waiter::Frame);
            }
        }
        self.delegate.on_page_state(&self.page);
        self.refresh_state();
        if let Some(tx) = navigation.tx {
            tx.send(Ok(id));
        }
    }

    fn report_commit(&self, id: NavigationId, url: String) {
        let history = HistoryState {
            can_go_back: self.position > 0,
            can_go_forward: self.position + 1 < self.history.len(),
        };
        self.delegate
            .on_load(id, &LoadEvent::Committed { url, history });
        self.delegate.on_load(id, &LoadEvent::Finished);
    }

    /// Applies `step` and returns the scroll offset to restore.
    fn commit_history(
        &mut self,
        step: HistoryStep,
        request: NavigationRequest,
        url: &str,
    ) -> (i32, i32) {
        let mut entry = HistoryEntry {
            request,
            url: url.to_owned(),
            scroll: (0, 0),
        };
        match step {
            HistoryStep::To(position) if position < self.history.len() => {
                self.position = position;
                entry.scroll = self.history[position].scroll;
                let scroll = entry.scroll;
                self.history[position] = entry;
                return scroll;
            }
            HistoryStep::Replace if self.position < self.history.len() => {
                self.history[self.position] = entry;
            }
            _ => {
                self.history
                    .truncate(self.position.saturating_add(1).min(self.history.len()));
                self.history.push(entry);
                self.position = self.history.len() - 1;
            }
        }
        (0, 0)
    }
}

/// `text` as a JavaScript string literal.
fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' | '\\' => {
                out.push('\\');
                out.push(character);
            }
            '\u{2028}' | '\u{2029}' | '\0'..='\u{1f}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(character)));
            }
            _ => out.push(character),
        }
    }
    out.push('"');
    out
}
