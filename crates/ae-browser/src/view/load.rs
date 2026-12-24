//! Navigation, history and the documents that come out of them.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ae_ipc_schema::{DomOp, DomResult};
use ae_kernel::DocumentLoader;
use ae_net::partition::NetworkPartitionKey;
use ae_page::load::net_loader::NetworkProfile;
use ae_page::load::policy::document_policy;

use super::{
    EmbedError, FetchedDocument, HANG_THRESHOLD, HistoryEntry, HistoryState, HistoryStep,
    IsolatedSession, IsolationMode, LOAD_DEADLINE, LoadEvent, Navigation, NavigationId,
    NavigationRequest, NewWindowRequest, Notice, Outcome, PageState, PendingNavigation, Rendering,
    Reply, ResultSender, Url, Verdict, View, ViewCommand, Waiter, empty_document_state, endpoint,
    failed, fetch_document, is_fragment_navigation, site_of, system_font_bundle, unexpected,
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

    /// Asks the delegate about `request`. The navigation begins when it agrees;
    /// until then whatever is loading goes on.
    pub(super) fn propose(
        &mut self,
        id: NavigationId,
        request: NavigationRequest,
        step: HistoryStep,
        reply: Reply,
    ) {
        self.ask_about(Navigation {
            id,
            request,
            step,
            cancel: Arc::new(AtomicBool::new(false)),
            reply,
            rendering: None,
        });
    }

    fn ask_about(&mut self, navigation: Navigation) {
        let (id, url) = (navigation.id, navigation.request.url.clone());
        if let Some(older) = self.proposal.replace(navigation) {
            older
                .reply
                .settle(Err(failed("a newer navigation replaced this one")));
        }
        let commands = self.commands.clone();
        self.callbacks.may_navigate(url, move |verdict| {
            let _ = commands.send(ViewCommand::Decided { id, verdict });
        });
    }

    pub(super) fn decided(&mut self, id: NavigationId, verdict: Verdict) {
        if self.proposal.as_ref().is_none_or(|at| at.id != id) {
            return;
        }
        let Some(navigation) = self.proposal.take() else {
            return;
        };
        match verdict {
            Ok(()) => self.begin(navigation),
            Err(reason) => navigation.reply.settle(Err(failed(reason))),
        }
    }

    /// Starts loading, ending whatever was loading.
    ///
    /// Spec: WHATWG HTML §7.4.2.2 (beginning navigation).
    fn begin(&mut self, navigation: Navigation) {
        self.end_navigation("a newer navigation replaced this one");
        self.last_change = Instant::now();
        let id = navigation.id;
        let request = navigation.request.clone();
        self.callbacks.notify(Notice::Load(
            id,
            LoadEvent::Started {
                url: request.url.clone(),
            },
        ));
        if navigation.step == HistoryStep::Push
            && request.body.is_none()
            && request.html_override.is_none()
            && self.session.is_some()
            && is_fragment_navigation(&self.page.url, &request.url)
        {
            self.navigate_to_fragment(navigation);
            return;
        }
        let cancel = Arc::clone(&navigation.cancel);
        self.navigation = Some(navigation);
        let profile = NetworkProfile::from_service(
            Arc::clone(&self.host.network),
            self.host.storage_partition,
        );
        let commands = self.commands.clone();
        let callbacks = self.callbacks.clone();
        let loader = std::thread::Builder::new()
            .name("ae-browser-document".to_owned())
            .spawn(move || {
                let result = fetch_document(&profile, &request, &cancel, &callbacks);
                let _ = commands.send(ViewCommand::Fetched { id, result });
            });
        if let Err(error) = loader {
            self.fail_navigation(&failed(error.to_string()));
        }
    }

    /// Moves within the live document.
    ///
    /// Spec: WHATWG HTML §7.4.2.3.3 (fragment navigations).
    fn navigate_to_fragment(&mut self, navigation: Navigation) {
        let Navigation {
            id, request, reply, ..
        } = navigation;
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
                reply.settle(Err(error));
                return;
            }
        }
        let url = request.url.clone();
        self.commit_history(HistoryStep::Push, request, &url);
        self.page.url.clone_from(&url);
        self.report_commit(id, url);
        reply.settle(Ok(id));
        self.callbacks.notify(Notice::PageState(self.page.clone()));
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
        if delta == 0 || self.session.is_none() {
            return self.traverse_document(id, delta, tx);
        }
        let now = i64::try_from(self.page_time()).unwrap_or(i64::MAX);
        let submitted = self.submit(|session, trace| {
            session.submit_dom(
                session.root_frame(),
                DomOp::State { now_ms: now },
                trace,
                Instant::now(),
            )
        });
        match submitted {
            Ok(request_id) => {
                self.waiting
                    .insert(request_id, Waiter::HistoryProbe { id, delta, tx });
            }
            Err(error) => tx.send(Err(error)),
        }
    }

    /// Checks the child's session history before choosing between a
    /// same-document traversal and a document load.
    pub(super) fn history_probe_answer(
        &mut self,
        id: NavigationId,
        delta: i32,
        tx: ResultSender<NavigationId>,
        result: Result<Outcome, EmbedError>,
    ) {
        let state = match result {
            Ok(Outcome::Dom(DomResult::State(state))) => state,
            other => {
                tx.send(Err(unexpected(other)));
                return;
            }
        };
        self.set_document_state(state);
        let target = i64::from(self.document.history_index) + i64::from(delta);
        let stays = target >= 0 && target < i64::from(self.document.history_length);
        if !stays {
            self.traverse_document(id, delta, tx);
            return;
        }
        let script = format!("(function(){{history.go({delta});return String(location.href);}})()");
        let submitted = self.submit(|session, trace| {
            session.submit_eval(session.root_frame(), &script, trace, Instant::now())
        });
        match submitted {
            Ok(request_id) => {
                self.waiting
                    .insert(request_id, Waiter::HistoryStep { id, tx });
            }
            Err(error) => tx.send(Err(error)),
        }
    }

    /// Presents the result of a same-document history traversal.
    pub(super) fn history_step_answer(
        &mut self,
        id: NavigationId,
        tx: ResultSender<NavigationId>,
        result: Result<Outcome, EmbedError>,
    ) {
        match result {
            Ok(Outcome::Eval(outcome)) => {
                if let Some(frame) = &outcome.frame {
                    self.present(frame);
                }
                self.last_change = Instant::now();
                self.set_location(&outcome.value);
                tx.send(Ok(id));
                self.refresh_state();
            }
            other => tx.send(Err(unexpected(other))),
        }
    }

    /// Steps through the browser's document history.
    fn traverse_document(&mut self, id: NavigationId, delta: i32, tx: ResultSender<NavigationId>) {
        match self.history_entry(delta) {
            Some((position, request)) => self.ask_about(Navigation {
                id,
                request,
                step: HistoryStep::To(position),
                cancel: Arc::new(AtomicBool::new(false)),
                reply: Reply::Navigation(tx),
                rendering: None,
            }),
            None => tx.send(Err(failed(match delta {
                0 => "there is nothing to reload",
                ..0 => "there is no earlier entry",
                _ => "there is no later entry",
            }))),
        }
    }

    /// Where `delta` steps lead, and the request that loads it again.
    fn history_entry(&self, delta: i32) -> Option<(usize, NavigationRequest)> {
        let position = self
            .position
            .checked_add_signed(isize::try_from(delta).ok()?)?;
        let entry = self.history.get(position)?;
        let mut request = entry.request.clone();
        // A same-document change left the entry at another URL.
        if request.html_override.is_none() && request.body.is_none() {
            request.url.clone_from(&entry.url);
        }
        Some((position, request))
    }

    /// Follows what the page's own script asked for.
    pub(super) fn page_navigates(&mut self, pending: &PendingNavigation) {
        let id = self.next_navigation();
        if pending.history_delta != 0 {
            let (_, tx) = crate::contract::PendingResult::pair();
            self.traverse(id, pending.history_delta, tx);
            return;
        }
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
            self.run_javascript_url(&url);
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
            self.callbacks
                .notify(Notice::NewWindow(NewWindowRequest { url: url.href() }));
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
        self.propose(id, request, step, Reply::Nobody);
    }

    /// Spec: WHATWG HTML §7.4.2.3.2 (the `javascript:` URL special case) and
    /// CSP3 §4.2 (which counts it as inline script).
    fn run_javascript_url(&mut self, url: &Url) {
        if self
            .policy
            .as_ref()
            .is_some_and(|policy| !policy.allows_inline_handlers())
        {
            return;
        }
        let source = ae_url::percent_decode_str(url.href().split_at("javascript:".len()).1);
        let submitted = self.submit(|session, trace| {
            session.submit_eval(session.root_frame(), &source, trace, Instant::now())
        });
        if let Ok(request) = submitted {
            self.waiting.insert(request, Waiter::Location);
        }
    }

    /// Ends the navigation in flight, or interrupts the page's script.
    pub(super) fn stop(&mut self) {
        if let Some(proposal) = self.proposal.take() {
            proposal.reply.settle(Err(failed("navigation stopped")));
        }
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
        navigation.cancel.store(true, Ordering::Release);
        if navigation.rendering.is_some()
            && let Some(session) = self.session.as_mut()
        {
            session.stop_frame(session.root_frame(), &mut self.trace);
        }
        self.callbacks
            .notify(Notice::Load(navigation.id, LoadEvent::Stopped));
        navigation.reply.settle(Err(failed(reason)));
    }

    fn fail_navigation(&mut self, error: &EmbedError) {
        let Some(navigation) = self.navigation.take() else {
            return;
        };
        self.last_change = Instant::now();
        self.callbacks.notify(Notice::Load(
            navigation.id,
            LoadEvent::Failed {
                url: navigation.request.url,
                reason: error.to_string(),
            },
        ));
        navigation.reply.settle(Err(failed(error.to_string())));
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
        let submitted = result.and_then(|document| self.render(id, document));
        if let Err(error) = submitted {
            self.fail_navigation(&error);
        }
    }

    fn render(&mut self, id: NavigationId, document: FetchedDocument) -> Result<(), EmbedError> {
        // A renderer that died while nothing was asked of it has to go first.
        self.next_exit_check = Instant::now();
        self.check_renderer();
        let site = site_of(&document.url);
        if self.session.is_none() || self.site.as_deref() != Some(site.as_str()) {
            self.open_session(&document.url)?;
            self.site = Some(site);
        }
        // Whatever the document before this one could load, it no longer can.
        self.loader = None;
        let loader = match self.loader_for(&document)? {
            Some((loader, hold)) => {
                self.loader = Some(hold);
                Some(loader)
            }
            None => None,
        };
        self.told = self.extent;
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
            navigation.rendering = Some(Rendering {
                url: document.url,
                policy: document.policy,
            });
        }
        Ok(())
    }

    /// The loader endpoint of a network document, bound to its origin and this
    /// view's partition before the renderer sees it.
    fn loader_for(
        &mut self,
        document: &FetchedDocument,
    ) -> Result<Option<(DocumentLoader, endpoint::Revoker)>, EmbedError> {
        let Some(key) = Url::parse(&document.url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .and_then(|url| {
                NetworkPartitionKey::from_urls(self.host.storage_partition, &url, &url)
            })
        else {
            return Ok(None);
        };
        let space = self.host.address_spaces.of_document(
            &key.origin,
            &document.url,
            document.address_space,
        );
        let process = self
            .session
            .as_mut()
            .ok_or_else(|| failed("no process for the document"))?
            .root_process()
            .map_err(|err| failed(err.to_string()))?;
        let budget = self.host.telemetry.budget_of(process);
        let policy = document_policy(&document.policy, &document.url);
        let (endpoint, hold) = endpoint::open(
            Arc::clone(&self.host.network),
            key,
            (space, policy),
            &budget,
        )
        .map_err(|err| failed(err.to_string()))?;
        let loader = DocumentLoader {
            endpoint,
            policy: document.policy.clone(),
        };
        Ok(Some((loader, hold)))
    }

    /// Moves the view to the renderer of `url`'s site.
    fn open_session(&mut self, url: &str) -> Result<(), EmbedError> {
        // Answers of the old renderer would carry the new one's request ids.
        for (_, waiter) in std::mem::take(&mut self.waiting) {
            self.answer(waiter, Err(failed("the page was replaced")));
        }
        self.end_session();
        let mut session = IsolatedSession::with_browser_kernel(
            Arc::clone(&self.host.kernel),
            self.host.storage_partition,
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
            if !bundle.is_empty() && self.host.telemetry.needs_fonts(process) {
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
        let rendering = navigation.rendering.unwrap_or_else(|| Rendering {
            url: navigation.request.url.clone(),
            policy: String::new(),
        });
        let url = rendering.url;
        self.epoch = Instant::now();
        self.last_change = self.epoch;
        self.committed_url.clone_from(&url);
        self.policy = document_policy(&rendering.policy, &url);
        self.page = PageState {
            url: url.clone(),
            ..PageState::default()
        };
        self.document = empty_document_state();
        self.host
            .telemetry
            .set_renderer(self.id, frame.os_process_id);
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
        self.callbacks.notify(Notice::PageState(self.page.clone()));
        self.refresh_state();
        navigation.reply.settle(Ok(id));
    }

    fn report_commit(&self, id: NavigationId, url: String) {
        let history = HistoryState {
            can_go_back: self.position > 0,
            can_go_forward: self.position + 1 < self.history.len(),
        };
        self.callbacks
            .notify(Notice::Load(id, LoadEvent::Committed { url, history }));
        self.callbacks.notify(Notice::Load(id, LoadEvent::Finished));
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
                // Writing to a string cannot fail.
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            _ => out.push(character),
        }
    }
    out.push('"');
    out
}
