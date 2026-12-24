use super::{
    BfcachePolicy, ClickNavigation, CrashRecoveryReceipt, DocumentSnapshot, DomOp, DomResult,
    EmbedError, FocusAction, FocusTarget, FrameId, FrameRenderReceipt, FrameRuntime, GeometryQuery,
    HashMap, HistoryEntryViewState, HistoryEvent, HistoryOutcome, Instant, InteractionError,
    InteractionTelemetry, InteractiveBrowser, IsolationMode, MemorySnapshot, NavigateDisposition,
    NodeSlot, PendingNavigation, ProcessId, RecordingDelegate, SessionHistory, TextSource, Url,
    child_focusables, geometry, handle_from_slot, run_view_scripts_with_mode, slot_from_handle,
};

impl InteractiveBrowser {
    /// Reads the frame's current script `location.href` when a JS realm exists.
    pub(super) fn frame_location_href(&mut self, frame_id: FrameId) -> Option<String> {
        self.evaluate_child(frame_id, "location.href").ok()
    }

    /// Consumes a JS-initiated `location.href = ...` / `location.assign(...)` /
    /// `location.replace(...)` / `location.reload()` request from the root
    /// frame (WHATWG HTML §7.2.4), enforcing cross-scheme isolation so an
    /// `http:`/`https:` page can never navigate to `file:` or `about:` URLs.
    pub fn take_root_pending_navigation(&mut self) -> Option<ClickNavigation> {
        let root = self.root_frame();
        self.take_pending_location_navigation(root)
    }

    pub(super) fn take_pending_location_navigation(
        &mut self,
        frame_id: FrameId,
    ) -> Option<ClickNavigation> {
        let frame_url = self.frame_ref(frame_id).ok()?.url.clone();
        let pending = self.take_child_pending_navigation(frame_id)?;
        if pending.reload {
            return resolve_pending_location_navigation(&frame_url, &frame_url);
        }
        resolve_pending_location_navigation(&frame_url, &pending.url)
    }

    /// Drains a script-requested navigation from the child realm.
    fn take_child_pending_navigation(&mut self, frame_id: FrameId) -> Option<PendingNavigation> {
        let Ok(DomResult::Navigation { pending }) = self.await_dom(frame_id, DomOp::TakeNavigation)
        else {
            return None;
        };
        pending
    }

    /// Synchronizes the root frame's displayed URL with `location.href` when a
    /// same-origin client-side SPA transition (`history.pushState` /
    /// `history.replaceState`, WHATWG HTML §7.2.2.2) updated `location.href`
    /// without requesting a full document reload, and records the corresponding
    /// same-document entry in [`SessionHistory`] so Back/Forward traverses SPA
    /// routes cleanly.
    pub fn sync_root_spa_url(&mut self) -> Option<String> {
        let root = self.root_frame();
        let current = self.frame_ref(root).ok()?.url.clone();
        let after = self.frame_location_href(root)?;
        if after == current || after == "about:blank" {
            return None;
        }
        let same_origin = geometry::url_origin(&current)
            .zip(geometry::url_origin(&after))
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(&b));
        if !same_origin {
            return None;
        }
        self.save_current_entry_view_state();
        let js_len = self
            .evaluate_child(root, "history.length")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(self.last_js_history_len.saturating_add(1));
        let history_res = if js_len > self.last_js_history_len {
            self.history.push_state(&after, NavigateDisposition::Allow)
        } else {
            self.history
                .replace_state(&after, NavigateDisposition::Allow)
        };
        if history_res.is_ok() {
            self.last_js_history_len = js_len;
        }
        if let Ok(frame) = self.frame_mut(root) {
            frame.url.clone_from(&after);
        }
        Some(after)
    }

    pub(super) fn sync_js_history_len(&mut self) {
        let root = self.root_frame();
        if let Some(len) = self
            .evaluate_child(root, "history.length")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
        {
            self.last_js_history_len = len;
        }
    }

    /// Detects a programmatic `Location` navigation (`location.href = ...`,
    /// `location.assign(...)`, `location.replace(...)`) initiated by a script
    /// event handler.
    ///
    /// Spec: WHATWG HTML §7.2.4 (`Location` interface). Distinguishes
    /// `Location` navigations (which reset `history.state` to `null`) from
    /// stateful same-document `history.pushState(state, ...)` calls (§7.2.2.2)
    /// so SPA state updates do not trigger redundant full reloads while
    /// programmatic redirects (such as Turbo Drive / click handlers calling
    /// `preventDefault()` followed by `location.href = target`) navigate.
    pub(super) fn script_location_navigation(
        &mut self,
        frame_id: FrameId,
        before_loc: Option<&str>,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let Some(after_loc) = self.frame_location_href(frame_id) else {
            return Ok(None);
        };
        if before_loc == Some(after_loc.as_str()) {
            return Ok(None);
        }
        let state_is_null = self
            .evaluate_child(frame_id, "history.state === null")
            .is_ok_and(|v| v == "true");
        if !state_is_null {
            return Ok(None);
        }
        let frame_url = self.frame_ref(frame_id)?.url.clone();
        let navigation = resolve_click_navigation(&frame_url, &after_loc, None);
        if navigation.is_some() {
            let _ = self.take_child_pending_navigation(frame_id);
        }
        Ok(navigation)
    }

    /// Performs one [`ClickNavigation`] and returns the navigation receipt.
    ///
    /// # Errors
    /// Returns [`InteractionError`] for an unsupported or unloadable target or
    /// a navigation/history failure.
    pub fn navigate(
        &mut self,
        navigation: ClickNavigation,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        match navigation {
            ClickNavigation::Load(url) | ClickNavigation::NewTab(url) => self.navigate_to_url(&url),
            ClickNavigation::Fragment(url) => self.navigate_fragment(&url),
            ClickNavigation::Post {
                url,
                body,
                content_type,
            } => {
                let fetched = ae_shell_headless::net_loader::fetch_document_post_with_profile(
                    &self.network_profile,
                    &url,
                    &body,
                    &content_type,
                )
                .map_err(|error| InteractionError::Network(error.to_string()))?;
                self.navigate_root(&fetched.final_url, &fetched.html)
            }
        }
    }

    /// Performs a same-document `#fragment` navigation on the root frame:
    /// updates session history without reloading the document and scrolls the
    /// indicated element into view (WHATWG HTML §7.4.2.2 / §7.4.6.3).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history update, layout, or compositing fails.
    pub fn navigate_fragment(
        &mut self,
        target_url: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        if target_url != self.current_url() {
            self.save_current_entry_view_state();
            let _ = self
                .history
                .navigate(target_url, NavigateDisposition::Allow)?;
        }
        let current = self.history.current().url;
        self.frame_mut(root)?.url.clone_from(&current);
        let _ = self.scroll_to_url_fragment(&current)?;
        let pid = self.kernel.root_process()?;
        let receipt = self.composite_frame(root)?;
        Ok((pid, receipt))
    }

    /// Scrolls the root frame to the `#fragment` target encoded in `url`
    /// (`id` attribute, `<a name="...">`, or top of document for empty/`#top`).
    ///
    /// Spec: WHATWG HTML §7.4.6.3 ("Scrolling to a fragment").
    ///
    /// # Errors
    /// Returns [`InteractionError`] when layout or scrolling fails.
    pub fn scroll_to_url_fragment(&mut self, url: &str) -> Result<bool, InteractionError> {
        let Some((_, raw_fragment)) = url.split_once('#') else {
            self.scroll_to(0, 0)?;
            return Ok(false);
        };
        let decoded = ae_url::percent_decode_str(raw_fragment);
        if decoded.is_empty() || decoded.eq_ignore_ascii_case("top") {
            self.scroll_to(0, 0)?;
            return Ok(true);
        }
        let root = self.root_frame();
        let DomResult::Geometry(report) = self.await_dom(
            root,
            DomOp::Geometry(GeometryQuery::FragmentTarget(decoded)),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected fragment geometry outcome".to_owned(),
            ));
        };
        if !report.found {
            return Ok(false);
        }
        if let Some(slot) = slot_from_handle(report.handle) {
            self.note_child_handle(root, slot);
        }
        #[allow(clippy::cast_possible_truncation)]
        let target_y = report.y.max(0.0).round() as i32;
        self.scroll_to(0, target_y)?;
        Ok(true)
    }

    /// Navigates the root frame to `url`, fetching `http`/`https` documents
    /// through the network loader and reading `file` documents from disk.
    ///
    /// # Errors
    /// Returns [`InteractionError`] for an unsupported scheme, a fetch failure,
    /// an unreadable file, or a navigation/history failure.
    pub fn navigate_to_url(
        &mut self,
        url: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let parsed = Url::parse(url)
            .map_err(|error| InteractionError::Network(format!("invalid URL {url}: {error}")))?;
        match parsed.protocol().as_str() {
            "http:" | "https:" => {
                let fetched = ae_shell_headless::net_loader::fetch_document_with_profile(
                    &self.network_profile,
                    &parsed.href(),
                    ae_shell_headless::net_loader::NetworkPolicy::default().document_timeout,
                )
                .map_err(|error| InteractionError::Network(error.to_string()))?;
                self.navigate_root(&fetched.final_url, &fetched.html)
            }
            "file:" => {
                let decoded = ae_url::percent_decode_str(parsed.pathname().trim_start_matches('/'));
                let path = format!("/{decoded}");
                let html = std::fs::read_to_string(&path).map_err(|error| {
                    InteractionError::Network(format!("cannot read {path}: {error}"))
                })?;
                self.navigate_root(&parsed.href(), &html)
            }
            scheme => Err(InteractionError::Network(format!(
                "unsupported navigation scheme {scheme}"
            ))),
        }
    }

    /// Crashes the renderer process owning `frame_id`, notifies [`ViewDelegate::on_crash`],
    /// spawns a fresh site-locked replacement renderer, reloads `recovery_html` in
    /// `frame_id`, and verifies surviving parent/sibling processes stay responsive.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if `frame_id` is the root frame or recovery fails.
    pub fn crash_and_restart_child_frame(
        &mut self,
        frame_id: FrameId,
        recovery_html: &str,
    ) -> Result<(CrashRecoveryReceipt, FrameRenderReceipt), InteractionError> {
        let root_frame = self.root_frame();
        if frame_id == root_frame {
            return Err(InteractionError::InvalidState(
                "crash_and_restart_child_frame expects a child OOPIF".to_owned(),
            ));
        }
        let surviving_root_pid = self.kernel.root_process()?;
        let crashed_pid = self.kernel.frame_process(frame_id)?;
        let frame_url = self.frame_ref(frame_id)?.url.clone();
        let width = self.frame_ref(frame_id)?.viewport_width;
        let height = self.frame_ref(frame_id)?.viewport_height;

        self.frame_ref(frame_id)?.view.notify_crash(&format!(
            "renderer pid={} crashed for {frame_url}",
            crashed_pid.raw()
        ));

        self.kernel.warm_spare()?;
        let (replacement_pid, affected) = self.kernel.restart_process(crashed_pid, 0xDEAD_BEEF)?;
        if !affected.contains(&frame_id) {
            return Err(InteractionError::InvalidState(
                "restarted process did not rebind target child frame".to_owned(),
            ));
        }
        // Observe the real death the delegate was told about: the kill already
        // happened, so `poll_exits` reaps it here rather than inventing one.
        let observed = self
            .kernel
            .poll_exits(&mut self.trace)?
            .into_iter()
            .any(|death| death.frame_id == frame_id);
        {
            let frame = self.frame_mut(frame_id)?;
            // Every frame the dead child produced is stale now.
            frame.child_frame = None;
            frame.renderer_os_pid = None;
        }
        let crashed_ping_failed = self.kernel.ping_process(crashed_pid, 0x0001).is_err();
        self.kernel.ping_process(surviving_root_pid, 0x0002)?;
        self.kernel.ping_process(replacement_pid, 0x0003)?;

        let mut recovered_view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = recovered_view.navigate_html(&frame_url, recovery_html)?;

        let child_frame = self.load_child_pixels(frame_id, &frame_url, recovery_html, (0, 0))?;
        let focus_map = child_focusables(&mut self.kernel, frame_id)?;
        let stops: Vec<u32> = focus_map.iter().map(|stop| stop.id).collect();
        self.kernel.set_focusables(frame_id, &stops)?;
        self.frames.insert(
            frame_id,
            FrameRuntime {
                url: frame_url,
                html: recovery_html.to_owned(),
                view: recovered_view,
                viewport_width: width,
                viewport_height: height,
                focus_map,
                last_render: None,
                known_scroll: (0, 0),
                renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                dead_document: None,
                child_frame,
            },
        );
        let render_receipt = self.composite_frame(frame_id)?;
        let _ = observed;
        let delegate_crash_reports = self
            .crashes_seen
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        Ok((
            CrashRecoveryReceipt {
                frame_id,
                crashed_pid,
                replacement_pid,
                surviving_root_pid,
                crashed_ping_failed,
                survivors_responsive: true,
                delegate_crash_reports,
            },
            render_receipt,
        ))
    }

    /// Seeds the per-tab script cache with externally preloaded classic scripts
    /// and ES modules fetched off the window thread by `ProgressiveNavigation`.
    pub fn seed_preloaded_scripts(&self, preloaded: &HashMap<String, String>) {
        for (url, body) in preloaded {
            self.scripts.insert(url.clone(), Some(body.clone()));
        }
    }

    /// Navigates the root frame to `url` with `html` using preloaded external
    /// scripts/modules and **zero blocking network script fetches** on the
    /// calling thread (WHATWG HTML §4.12.1.1 / Moonshot 02 Node F).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if session history, site assignment, or paint fails.
    pub fn navigate_root_preloaded(
        &mut self,
        url: &str,
        html: &str,
        preloaded_scripts: &HashMap<String, String>,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        self.seed_preloaded_scripts(preloaded_scripts);
        self.navigate_root_inner(url, html, false)
    }

    /// Navigates the root frame to `url` with `html`, freezing the current root
    /// document into [`SessionHistory`]'s `BFCache` (when eligible), rebinding the
    /// root process for cross-site destinations, detaching old child subframes,
    /// and compositing the new root document.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if session history, site assignment, or paint fails.
    pub fn navigate_root(
        &mut self,
        url: &str,
        html: &str,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        self.navigate_root_inner(url, html, true)
    }

    fn navigate_root_inner(
        &mut self,
        url: &str,
        html: &str,
        allow_network_scripts: bool,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        // A traversal to an entry whose document is no longer cached, or a
        // navigation after a failed one, fills the entry that is waiting.
        let outcome = if self.history.awaits_load() {
            self.history.retarget_load(url)?
        } else {
            self.save_current_entry_view_state();
            if !self.history.navigation_stays(url) {
                self.capture_leaving_document();
            }
            self.history.navigate(url, NavigateDisposition::Allow)?
        };
        self.control_edits.clear();
        self.pointer_down_state = None;
        match outcome {
            HistoryOutcome::Aborted => Err(InteractionError::InvalidState(
                "root navigation aborted".to_owned(),
            )),
            HistoryOutcome::SameDocument { .. } => {
                let current = self.history.current().url;
                self.frame_mut(root)?.url.clone_from(&current);
                let _ = self.scroll_to_url_fragment(&current)?;
                let pid = self.kernel.root_process()?;
                let receipt = self.composite_frame(root)?;
                Ok((pid, receipt))
            }
            HistoryOutcome::Restored { snapshot, .. } => self.restore_root_snapshot(url, &snapshot),
            HistoryOutcome::Load { .. } => {
                self.kernel.warm_spare()?;
                let (new_pid, detached) = self.kernel.navigate_root(url, IsolationMode::Site)?;
                for child_id in detached {
                    self.frames.remove(&child_id);
                }
                let mut view = self.partition.create_view(
                    self.surface.clone(),
                    Box::new(RecordingDelegate::shared(
                        &self.navigations_seen,
                        &self.crashes_seen,
                    )),
                )?;
                let _ = view.navigate_html(url, html)?;
                view.set_document_view(self.build_document_view(url));
                let script_report = run_view_scripts_with_mode(
                    &mut view,
                    url,
                    html,
                    self.base_dir.as_deref(),
                    &self.scripts,
                    allow_network_scripts,
                    &self.network_profile,
                )?;
                self.scripts_executed =
                    self.scripts_executed.saturating_add(script_report.executed);
                self.had_script_interaction = false;
                self.script_errors.extend(script_report.errors);
                self.kernel.set_scroll(root, 0.0, 0.0)?;
                let child_frame = self.load_child_pixels(root, url, html, (0, 0))?;
                // A fresh entry restores from the markup it was loaded from;
                // leaving it replaces this with the child's live state.
                let snapshot = DocumentSnapshot {
                    body: html.to_owned(),
                    scroll_x: 0,
                    scroll_y: 0,
                };
                self.history.commit_load(
                    snapshot,
                    BfcachePolicy {
                        unload_listener: false,
                        no_store: false,
                    },
                )?;
                let focus_map = child_focusables(&mut self.kernel, root)?;
                let stops: Vec<u32> = focus_map.iter().map(|stop| stop.id).collect();
                self.kernel.set_focusables(root, &stops)?;
                self.frames.insert(
                    root,
                    FrameRuntime {
                        url: url.to_owned(),
                        html: html.to_owned(),
                        view,
                        viewport_width: self.viewport.0,
                        viewport_height: self.viewport.1,
                        focus_map,
                        last_render: None,
                        known_scroll: (0, 0),
                        renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                        dead_document: None,
                        child_frame,
                    },
                );
                let receipt = self.composite_frame(root)?;
                self.sync_js_history_len();
                if url.contains('#') {
                    let _ = self.scroll_to_url_fragment(url);
                }
                Ok((new_pid, receipt))
            }
        }
    }

    /// Replaces the tab's session history with a single entry at the root
    /// frame's currently committed document. Used by tabs opened directly to a
    /// target URL (CLI launch or `target="_blank"` new tabs) whose initial
    /// `about:newtab` document was only a temporary loading placeholder, so
    /// Back navigation never returns to a spurious `about:newtab` entry.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame or snapshot is missing.
    pub fn reset_initial_history_to_current(&mut self) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let (url, body) = (frame.url.clone(), frame.html.clone());
        self.history = start_root_history(&url, body)?;
        self.entry_view_states.clear();
        self.sync_js_history_len();
        Ok(())
    }

    /// Traverses back one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go back or restore fails.
    pub fn go_back(&mut self) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.save_current_entry_view_state();
        if !self.history.traversal_stays(-1) {
            self.capture_leaving_document();
        }
        let outcome = self.history.back(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome, -1)
    }

    /// Traverses forward one entry in [`SessionHistory`], restoring from the
    /// back-forward cache when persisted.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if history cannot go forward or restore fails.
    pub fn go_forward(
        &mut self,
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        self.save_current_entry_view_state();
        if !self.history.traversal_stays(1) {
            self.capture_leaving_document();
        }
        let outcome = self.history.forward(NavigateDisposition::Allow)?;
        self.finish_traversal(outcome, 1)
    }

    /// Aggregates GC memory and process telemetry across all active frame views.
    #[must_use]
    pub fn memory_snapshot(&self) -> MemorySnapshot {
        let root_stats = self
            .frames
            .get(&self.root_frame())
            .map(|frame| frame.view.heap_stats());
        let mut total_reserved = 0_usize;
        let mut total_committed = 0_usize;
        let mut minor_collections = 0_u64;
        let mut major_collections = 0_u64;
        let mut pids = std::collections::BTreeSet::new();
        for (&frame_id, frame) in &self.frames {
            let stats = frame.view.heap_stats();
            total_reserved = total_reserved.saturating_add(stats.reserved_bytes);
            total_committed = total_committed.saturating_add(stats.committed_bytes);
            minor_collections = minor_collections.saturating_add(stats.minor_collections);
            major_collections = major_collections.saturating_add(stats.major_collections);
            if let Ok(pid) = self.kernel.frame_process(frame_id) {
                pids.insert(pid);
            }
        }
        MemorySnapshot {
            root_reserved_bytes: root_stats.map_or(0, |s| s.reserved_bytes),
            root_committed_bytes: root_stats.map_or(0, |s| s.committed_bytes),
            total_reserved_bytes: total_reserved,
            total_committed_bytes: total_committed,
            minor_collections,
            major_collections,
            active_processes: pids.len(),
        }
    }

    /// Returns measured startup, spare-pool, compositor frame-time, and memory telemetry.
    #[must_use]
    pub fn telemetry(&self) -> InteractionTelemetry {
        let max_frame_time_us = self.frame_times_us.iter().copied().max().unwrap_or(0);
        InteractionTelemetry {
            startup_us: self.startup_us,
            spare_assign_us: self.spare_assign_us,
            frame_times_us: self.frame_times_us.clone(),
            max_frame_time_us,
            scheduled_refresh_hz: self.schedule.target_hz(),
            missed_deadlines: self.schedule.dropped(),
            memory: self.memory_snapshot(),
        }
    }

    /// Whether a `pageshow` with `persisted == true` has fired on session history.
    #[must_use]
    pub fn saw_bfcache_restore(&self) -> bool {
        self.history.events().iter().any(|event| {
            matches!(
                event,
                HistoryEvent::PageShow {
                    persisted: true,
                    ..
                }
            )
        })
    }

    /// Cleanly shuts down every kernel renderer process spawned by this session.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if any renderer fails the shutdown handshake.
    pub fn shutdown(self) -> Result<(), InteractionError> {
        self.kernel.shutdown()?;
        Ok(())
    }

    fn finish_traversal(
        &mut self,
        outcome: HistoryOutcome,
        delta: i32,
    ) -> Result<(bool, ProcessId, FrameRenderReceipt), InteractionError> {
        let entry = self.history.current();
        let target_url = entry.url;
        let saved_view = self.entry_view_states.get(&entry.id).cloned();
        match outcome {
            HistoryOutcome::Restored { snapshot, .. } => {
                let (pid, receipt) = self.restore_root_snapshot(&target_url, &snapshot)?;
                if let Some(view_state) = saved_view {
                    let _ = self.restore_entry_focus(&view_state);
                }
                Ok((true, pid, receipt))
            }
            HistoryOutcome::SameDocument { .. } => {
                let root = self.root_frame();
                self.frame_mut(root)?.url.clone_from(&target_url);
                // Spec: WHATWG HTML §7.4.6 — synchronize the live realm's
                // `history`/`window.location` and dispatch `popstate` (and
                // `hashchange` if applicable) on same-document SPA traversals.
                self.sync_same_document_js_history(root, delta, &target_url);
                if let Some(view_state) = saved_view {
                    let _ = self.sync_root_scroll(view_state.scroll_x, view_state.scroll_y);
                    let _ = self.restore_entry_focus(&view_state);
                } else {
                    let _ = self.scroll_to_url_fragment(&target_url)?;
                }
                let pid = self.kernel.root_process()?;
                let receipt = self.composite_frame(root)?;
                Ok((false, pid, receipt))
            }
            HistoryOutcome::Load { url, .. } => {
                let (pid, receipt) = self.navigate_to_url(&url)?;
                Ok((false, pid, receipt))
            }
            HistoryOutcome::Aborted => Err(InteractionError::InvalidState(
                "history traversal was aborted".to_owned(),
            )),
        }
    }

    fn sync_same_document_js_history(&mut self, frame_id: FrameId, delta: i32, target_url: &str) {
        let step_expr = match delta.cmp(&0) {
            std::cmp::Ordering::Less => "history.back()",
            std::cmp::Ordering::Greater => "history.forward()",
            std::cmp::Ordering::Equal => return,
        };
        if let Err(InteractionError::Embed(EmbedError::Session(err))) =
            self.evaluate_child(frame_id, step_expr)
        {
            self.script_errors.push(err.to_string());
        }
        // If JS history did not already have an entry (e.g. host-driven anchor
        // fragment jump), align `location.href` cleanly so `sync_root_spa_url`
        // never snaps the tab URL back on the next idle tick.
        if self
            .frame_location_href(frame_id)
            .is_some_and(|href| href != target_url)
            && let Ok(frame) = self.frame_mut(frame_id)
        {
            let _ = frame.view.embed_mut().set_url_base(target_url);
        }
        self.had_script_interaction = true;
    }

    fn save_current_entry_view_state(&mut self) {
        let entry_id = self.history.current().id;
        let root = self.root_frame();
        let (scroll_x, scroll_y) = self.frame_scroll(root).unwrap_or((0, 0));
        let state = self.child_state(root).ok();
        let focused_slot = state
            .as_ref()
            .and_then(|state| state.focused_handle)
            .and_then(slot_from_handle);
        let focused_id = state
            .as_ref()
            .and_then(|state| (!state.focused_id.is_empty()).then(|| state.focused_id.clone()));
        let focused_stop_index = focused_slot.and_then(|slot| {
            self.frame_ref(root).ok().and_then(|frame| {
                frame
                    .focus_map
                    .iter()
                    .position(|stop| slot_from_handle(stop.handle) == Some(slot))
            })
        });
        self.entry_view_states.insert(
            entry_id,
            HistoryEntryViewState {
                scroll_x,
                scroll_y,
                focused_id,
                focused_stop_index,
            },
        );
    }

    fn restore_entry_focus(
        &mut self,
        state: &HistoryEntryViewState,
    ) -> Result<(), InteractionError> {
        let root = self.root_frame();
        self.refresh_frame_focusables(root)?;
        if let Some(target_id) = state.focused_id.as_deref() {
            let DomResult::Focus { focused, .. } = self.await_dom(
                root,
                DomOp::Focus(FocusAction::ElementId(target_id.to_owned())),
            )?
            else {
                return Err(InteractionError::InvalidState(
                    "unexpected focus outcome".to_owned(),
                ));
            };
            if let Some(slot) = focused.and_then(slot_from_handle) {
                self.note_child_handle(root, slot);
                if let Some(local_id) = self.stop_id_for_slot(root, slot) {
                    self.advance_focus_until(root, local_id)?;
                }
                return Ok(());
            }
        }
        if let Some(idx) = state.focused_stop_index {
            let target_slot = self
                .frame_ref(root)?
                .focus_map
                .get(idx)
                .and_then(|stop| slot_from_handle(stop.handle));
            let Some(slot) = target_slot else {
                return Ok(());
            };
            if let Some(local_id) = self.stop_id_for_slot(root, slot) {
                self.advance_focus_until(root, local_id)?;
            } else {
                let _ = self.apply_dom_focus(root, Some(slot))?;
            }
        }
        Ok(())
    }

    fn restore_root_snapshot(
        &mut self,
        url: &str,
        snapshot: &DocumentSnapshot,
    ) -> Result<(ProcessId, FrameRenderReceipt), InteractionError> {
        let root = self.root_frame();
        let (pid, detached) = self.kernel.navigate_root(url, IsolationMode::Site)?;
        for child_id in detached {
            self.frames.remove(&child_id);
        }
        let mut view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = view.navigate_html(url, &snapshot.body)?;
        view.set_document_view(self.build_document_view(url));
        view.embed_mut().with_document_mut(|document| {
            document.set_scroll_offset(snapshot.scroll_x, snapshot.scroll_y);
            Ok(())
        })?;
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(root, snapshot.scroll_x as f32, snapshot.scroll_y as f32)?;

        let body = snapshot.body.clone();
        let child_frame =
            self.load_child_pixels(root, url, &body, (snapshot.scroll_x, snapshot.scroll_y))?;
        let focus_map = child_focusables(&mut self.kernel, root)?;
        let stops: Vec<u32> = focus_map.iter().map(|stop| stop.id).collect();
        self.kernel.set_focusables(root, &stops)?;
        self.frames.insert(
            root,
            FrameRuntime {
                url: url.to_owned(),
                html: body,
                view,
                viewport_width: self.viewport.0,
                viewport_height: self.viewport.1,
                focus_map,
                last_render: None,
                known_scroll: (snapshot.scroll_x, snapshot.scroll_y),
                renderer_os_pid: child_frame.as_ref().and_then(|frame| frame.os_process_id),
                dead_document: None,
                child_frame,
            },
        );
        let receipt = self.composite_frame(root)?;
        Ok((pid, receipt))
    }

    /// Replaces the active entry's snapshot with the document as the user leaves
    /// it, edits and form state included.
    ///
    /// The child may be hung, dead, or refuse a document past the message
    /// bounds. None of that may keep the user on the page: the entry then keeps
    /// the snapshot it already has.
    fn capture_leaving_document(&mut self) {
        let root = self.root_frame();
        let Ok(body) = self.checkpoint_root_document() else {
            return;
        };
        let (scroll_x, scroll_y) = self.frame_scroll(root).unwrap_or((0, 0));
        self.history.update_active_snapshot(DocumentSnapshot {
            body,
            scroll_x,
            scroll_y,
        });
    }

    /// Serializes the live root document held by the assigned child, with the
    /// current state of its form controls.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if serialization fails.
    pub fn checkpoint_root_document(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        self.read_child_text(root, TextSource::Document)
    }

    pub(super) fn advance_focus_until(
        &mut self,
        frame_id: FrameId,
        local_id: u32,
    ) -> Result<(), InteractionError> {
        let max_steps = self
            .frames
            .values()
            .map(|f| f.focus_map.len().max(1))
            .sum::<usize>()
            .saturating_add(2);
        for _ in 0..max_steps {
            let next = self.kernel.focus_next()?;
            if next.frame_id == frame_id && next.local_id == local_id {
                let _ = self.sync_dom_focus_to_target(next)?;
                return Ok(());
            }
        }
        Err(InteractionError::InvalidState(
            "focus target not reachable in frame tree".to_owned(),
        ))
    }

    pub(super) fn sync_dom_focus_to_target(
        &mut self,
        target: FocusTarget,
    ) -> Result<Option<String>, InteractionError> {
        let slot = self
            .frame_ref(target.frame_id)?
            .focus_map
            .iter()
            .find_map(|stop| {
                (stop.id == target.local_id)
                    .then(|| slot_from_handle(stop.handle))
                    .flatten()
            });
        self.apply_dom_focus(target.frame_id, slot)
    }

    pub(super) fn apply_dom_focus(
        &mut self,
        focused_frame: FrameId,
        slot: Option<NodeSlot>,
    ) -> Result<Option<String>, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut focused_id = None;
        for id in frame_ids {
            let action = if id == focused_frame {
                slot.map_or(FocusAction::None, |target| {
                    FocusAction::Handle(handle_from_slot(target))
                })
            } else {
                FocusAction::None
            };
            let DomResult::Focus {
                focused,
                focused_id: child_id,
            } = self.await_dom(id, DomOp::Focus(action))?
            else {
                return Err(InteractionError::InvalidState(
                    "unexpected focus outcome".to_owned(),
                ));
            };
            if id == focused_frame {
                if let Some(slot) = focused.and_then(slot_from_handle) {
                    self.note_child_handle(id, slot);
                }
                if slot.is_some() && focused.is_some() && !child_id.is_empty() {
                    focused_id = Some(child_id);
                }
            }
        }
        Ok(focused_id)
    }
}

pub(super) fn start_root_history(
    url: &str,
    body: String,
) -> Result<SessionHistory, InteractionError> {
    let snapshot = DocumentSnapshot {
        body,
        scroll_x: 0,
        scroll_y: 0,
    };
    Ok(SessionHistory::start(
        url,
        snapshot,
        BfcachePolicy {
            unload_listener: false,
            no_store: false,
        },
    )?)
}

/// Validates a JS-initiated `location` navigation (`location.href = ...`,
/// `assign`, `replace`, `reload`) against the owning document's URL scheme:
/// `http:`/`https:` pages may only navigate to `http:`/`https:` URLs (never
/// `file:`, `about:`, `javascript:`, or `data:`).
fn resolve_pending_location_navigation(
    frame_url: &str,
    raw_target: &str,
) -> Option<ClickNavigation> {
    let base = Url::parse(frame_url).ok()?;
    let resolved = base.join(raw_target).ok()?;
    let base_is_http = matches!(base.protocol().as_str(), "http:" | "https:");
    let target_is_http = matches!(resolved.protocol().as_str(), "http:" | "https:");
    if base_is_http && !target_is_http {
        return None;
    }
    if !base_is_http && resolved.protocol() != base.protocol() && !target_is_http {
        return None;
    }
    resolve_click_navigation(frame_url, &resolved.href(), None)
}

/// Resolves a link `href` and optional `target` against the frame URL.
///
/// Spec: WHATWG HTML §4.5.1 (`a`), §7.1.2 (`target="_blank"`), §7.4.2.2
/// (same-document fragment navigation).
///
/// Internal shell surfaces (`about:newtab`, `about:aux`, `about:error`,
/// `about:crash`) may link to built-in `about:newtab`/`about:aux`/`about:reload`
/// routes; untrusted web origins are never allowed to navigate to `about:`.
pub(super) fn resolve_click_navigation(
    frame_url: &str,
    href: &str,
    target_attr: Option<&str>,
) -> Option<ClickNavigation> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return None;
    }
    let open_new_tab = target_attr.is_some_and(|t| t.trim().eq_ignore_ascii_case("_blank"));
    if frame_url.starts_with("about:") {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "about:newtab" | "about:aux" | "about:reload"
        ) {
            return Some(if open_new_tab && lower != "about:reload" {
                ClickNavigation::NewTab(lower)
            } else {
                ClickNavigation::Load(lower)
            });
        }
    }
    let base = Url::parse(frame_url).ok()?;
    let target = base.join(trimmed).ok()?;
    if !matches!(target.protocol().as_str(), "http:" | "https:" | "file:") {
        return None;
    }
    let resolved = target.href();
    if open_new_tab {
        return Some(ClickNavigation::NewTab(resolved));
    }
    if resolved.split('#').next() == frame_url.split('#').next()
        && (resolved.contains('#') || trimmed.starts_with('#'))
    {
        return Some(ClickNavigation::Fragment(resolved));
    }
    Some(ClickNavigation::Load(resolved))
}

pub(super) fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}
