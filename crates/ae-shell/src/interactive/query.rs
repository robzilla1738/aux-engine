#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::CompositorError;
use super::{
    A11yBounds, ClickNavigation, ClipboardCopyOutcome, DEFAULT_VIEWPORT_H, DEFAULT_VIEWPORT_W,
    Document, DocumentView, DomHit, DomOp, DomResult, EmbedError, FRAME_CENTER_RGBA, FocusStop,
    FrameId, FrameRaster, GeometryQuery, HostSurface, InteractionError, InteractiveBrowser,
    IsolatedSession, NodeSlot, ProcessId, Rc, SelectionOp, SharedSubresourceCache,
    ShellDocumentView, StitchedA11yNode, TILE_EDGE_PX, TextSource, TickOutcome, ViewportRenderer,
    a11y, geometry, handle_from_slot, kernel_extent, pixel_offset, present_one_frame,
    resolve_click_navigation,
};

impl InteractiveBrowser {
    /// Resolves one geometry query against the child's live layout.
    fn child_geometry_bounds(
        &mut self,
        frame_id: FrameId,
        query: GeometryQuery,
    ) -> Result<Option<A11yBounds>, InteractionError> {
        let DomResult::Geometry(report) = self.await_dom(frame_id, DomOp::Geometry(query))? else {
            return Err(InteractionError::InvalidState(
                "unexpected geometry outcome".to_owned(),
            ));
        };
        if !report.found {
            return Ok(None);
        }
        let _ = self.child_handle_token(frame_id, report.handle);
        Ok(Some(A11yBounds {
            x: report.x,
            y: report.y,
            width: report.width,
            height: report.height,
        }))
    }

    /// Computes the CSS-pixel bounding box of `slot` in root-document content
    /// coordinates (before viewport scroll).
    ///
    /// Child-owned handles returned by this session query the child directly.
    /// A legacy shadow-document slot is translated through its element `id` and
    /// then answered by the child, so the answer is still the child's layout.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child layout query fails or the root
    /// frame is missing.
    pub fn node_bounds_in_root(
        &mut self,
        slot: NodeSlot,
    ) -> Result<Option<A11yBounds>, InteractionError> {
        let root = self.root_frame();
        let query = if self.child_handles.contains(&(root, slot)) {
            GeometryQuery::Handle(handle_from_slot(slot))
        } else {
            let legacy_id = self.with_root_document(|doc| {
                doc.attribute(slot, "id").ok().flatten().map(str::to_owned)
            })?;
            match legacy_id {
                Some(id) => GeometryQuery::ElementId(id),
                None => GeometryQuery::Handle(handle_from_slot(slot)),
            }
        };
        self.child_geometry_bounds(root, query)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible `<a href>` matching `query`, reusing `renderer`'s cached
    /// `HitTestScene` (zero duplicate layout).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_link_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        query: &str,
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        self.visible_link_center(query)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible safe same-origin `<a href>`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_same_origin_link_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        allowed_origins: &[String],
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        self.visible_same_origin_link_center(allowed_origins)
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible enabled text/search `<input>` or `<textarea>`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_text_input_center_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
    ) -> Result<Option<(f32, f32, String)>, InteractionError> {
        self.visible_text_input_center()
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible `<a href>` whose text or resolved URL matches `query`
    /// (case-insensitive). Returns `(vx, vy, resolved_href, link_text)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if layout or DOM inspection fails.
    pub fn visible_link_center(
        &mut self,
        query: &str,
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_child(root, VISIBLE_LINKS)?;
        let frame_url = self.frame_ref(root)?.url.clone();
        Ok(listed.lines().find_map(|line| {
            let mut fields = line.split('\t');
            let x = fields.next()?.parse::<f32>().ok()?;
            let y = fields.next()?.parse::<f32>().ok()?;
            let href = fields.next()?.to_owned();
            let text = fields.next()?.to_owned();
            let matches = query.is_empty()
                || href.to_lowercase().contains(&query.to_lowercase())
                || text.to_lowercase().contains(&query.to_lowercase());
            if !matches {
                return None;
            }
            let Some(
                ClickNavigation::Load(resolved)
                | ClickNavigation::Fragment(resolved)
                | ClickNavigation::NewTab(resolved)
                | ClickNavigation::Post { url: resolved, .. },
            ) = resolve_click_navigation(&frame_url, &href, None)
            else {
                return None;
            };
            Some((x, y, resolved, text))
        }))
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible safe `<a href>` navigating to a different URL within
    /// `allowed_origins` (or the current document's origin when empty).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_same_origin_link_center(
        &mut self,
        allowed_origins: &[String],
    ) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_child(root, VISIBLE_LINKS)?;
        let frame_url = self.frame_ref(root)?.url.clone();
        let current_origin = geometry::url_origin(&frame_url);
        let current_no_hash = frame_url.split('#').next().unwrap_or(&frame_url).to_owned();
        let mut new_tab_fallback = None;
        let mut same_path_fallback = None;
        for line in listed.lines() {
            let mut fields = line.split('\t');
            let Some(x) = fields.next().and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let Some(y) = fields.next().and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let href = fields.next().unwrap_or_default().to_owned();
            let text = fields.next().unwrap_or_default().to_owned();
            let target = fields.next().unwrap_or_default();
            let rel = fields.next().unwrap_or_default();
            let aria_current = fields.next().unwrap_or_default();
            let Some(navigation) = resolve_click_navigation(&frame_url, &href, None) else {
                continue;
            };
            let resolved = match navigation {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            if resolved.split('#').next() == Some(current_no_hash.as_str()) {
                continue;
            }
            if geometry::is_unsafe_journey_href(&resolved.to_lowercase()) {
                continue;
            }
            let non_navigational = rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("sponsored"))
                || aria_current.trim().eq_ignore_ascii_case("page");
            if non_navigational {
                continue;
            }
            let Some(origin) = geometry::url_origin(&resolved) else {
                continue;
            };
            let origin_ok = if allowed_origins.is_empty() {
                current_origin.as_deref() == Some(origin.as_str())
            } else {
                allowed_origins
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
            };
            if !origin_ok {
                continue;
            }
            if target.eq_ignore_ascii_case("_blank") {
                new_tab_fallback.get_or_insert((x, y, resolved, text));
                continue;
            }
            // Prefer a link that leaves the current path; a query-only change
            // on the same path is a weaker candidate.
            let distinct_path = match (
                geometry::normalized_pathname(&resolved),
                geometry::normalized_pathname(&frame_url),
            ) {
                (Some(target), Some(current)) => target != current,
                _ => true,
            };
            if distinct_path {
                return Ok(Some((x, y, resolved, text)));
            }
            same_path_fallback.get_or_insert((x, y, resolved, text));
        }
        Ok(new_tab_fallback.or(same_path_fallback))
    }

    /// Finds an on-screen clickable viewport point `(vx, vy)` for the first
    /// visible enabled text/search `<input>` or `<textarea>` control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the child query fails.
    pub fn visible_text_input_center(
        &mut self,
    ) -> Result<Option<(f32, f32, String)>, InteractionError> {
        let root = self.root_frame();
        let listed = self.evaluate_child(root, VISIBLE_TEXT_INPUTS)?;
        Ok(listed.lines().find_map(|line| {
            let mut fields = line.split('\t');
            let x = fields.next()?.parse::<f32>().ok()?;
            let y = fields.next()?.parse::<f32>().ok()?;
            let id = fields.next()?.to_owned();
            Some((x, y, id))
        }))
    }

    /// Finds case-insensitive matches in the root child's rendered text nodes.
    ///
    /// Each match is `(child text node handle token, start UTF-16, end UTF-16)`,
    /// for find-in-page selection and bounds queries answered by the child.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the child query fails.
    pub fn find_text_matches(
        &mut self,
        query: &str,
    ) -> Result<Vec<(NodeSlot, u32, u32)>, InteractionError> {
        let root = self.root_frame();
        let DomResult::Find(matches) = self.await_dom(
            root,
            DomOp::FindText {
                query: query.to_ascii_lowercase(),
            },
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected find-text outcome".to_owned(),
            ));
        };
        let mut out = Vec::with_capacity(matches.len());
        for (handle, start, end) in matches {
            if let Some(slot) = self.child_handle_token(root, handle) {
                out.push((slot, start, end));
            }
        }
        Ok(out)
    }

    /// Returns the root document's `<title>` text answered by the child.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the child state query fails.
    pub fn document_title(&mut self) -> Result<Option<String>, InteractionError> {
        let root = self.root_frame();
        let state = self.child_state(root)?;
        Ok((!state.title.is_empty()).then_some(state.title))
    }

    /// Returns the currently focused control's value or text in the root document,
    /// or `None` when no element has DOM focus.
    ///
    /// Answered by the child that owns the document, so it reflects edits the
    /// page itself made to the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown or the child
    /// query fails.
    pub fn focused_control_value(&mut self) -> Result<Option<String>, InteractionError> {
        let root = self.root_frame();
        let raw = self.evaluate_child(
            root,
            "(function(){var e=document.activeElement;if(!e)return 'N';\
             var t=e.tagName;\
             var v=(t==='INPUT'||t==='TEXTAREA'||t==='SELECT')&&typeof e.value==='string'\
               ?e.value:(e.innerText||e.textContent||'');\
             return 'F'+v;})()",
        )?;
        Ok(raw.strip_prefix('F').map(str::to_owned))
    }

    /// Collects visible text from the root document, skipping non-rendered
    /// subtrees (`head`, `script`, `style`, `noscript`, `template`, `title`,
    /// and `hidden` elements).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root document is missing or unreadable.
    pub fn visible_text(&mut self) -> Result<String, InteractionError> {
        let root = self.root_frame();
        let request = self.submit_visible_text(root)?;
        match self.await_request(request)? {
            ae_kernel::Outcome::Text(text) => Ok(text),
            _ => Err(InteractionError::InvalidState(
                "unexpected visible-text outcome".to_owned(),
            )),
        }
    }

    /// Whether any page script executed or a script-capable interaction ran,
    /// indicating that JS timers or `requestAnimationFrame` callbacks may exist.
    #[must_use]
    pub const fn has_script_activity(&self) -> bool {
        self.scripts_executed > 0 || self.had_script_interaction
    }

    /// Whether any frame currently has active DOM-tracked transitions or
    /// pending animation/transition events.
    ///
    /// Answered by each child's live document state.
    ///
    pub fn has_active_dom_animations(&mut self) -> bool {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        for frame_id in frame_ids {
            if self.frame_is_busy(frame_id) {
                if self
                    .cached_states
                    .get(&frame_id)
                    .is_some_and(|state| state.active_transitions || state.pending_animation_events)
                {
                    return true;
                }
                continue;
            }
            let Ok(state) = self.child_state(frame_id) else {
                continue;
            };
            if state.active_transitions || state.pending_animation_events {
                return true;
            }
        }
        false
    }

    /// Earliest host timestamp (in milliseconds relative to navigation start)
    /// at which any frame needs a wakeup for due timers, queued
    /// `requestAnimationFrame` callbacks, or active CSS transitions/animations,
    /// or `None` when completely idle.
    #[must_use]
    pub fn next_wake_deadline_ms(&mut self, now_ms: i64) -> Option<i64> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut earliest: Option<i64> = None;
        let mut any_active = false;
        for frame_id in frame_ids {
            if self.frame_is_busy(frame_id) {
                if let Some(state) = self.cached_states.get(&frame_id) {
                    any_active |= state.active_transitions || state.pending_animation_events;
                    if let Some(deadline) = state.next_wake_deadline_ms {
                        earliest = Some(earliest.map_or(deadline, |current| current.min(deadline)));
                    }
                }
                continue;
            }
            let Ok(state) = self.child_state_at(frame_id, now_ms) else {
                continue;
            };
            any_active |= state.active_transitions || state.pending_animation_events;
            if let Some(deadline) = state.next_wake_deadline_ms {
                earliest = Some(earliest.map_or(deadline, |current| current.min(deadline)));
            }
        }
        if !self.has_script_activity() && !any_active {
            return None;
        }
        earliest
    }

    /// Advances every frame's document animation timeline to `now_ms` without
    /// entering the JS timer/observer pump. Used for pure visual CSS animation
    /// ticks when `next_wake_deadline_ms` reports no due script or lifecycle
    /// event work.
    ///
    /// Spec: CSS Animations 1 §4.2, CSS Transitions 2 §2.3.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when updating a frame's transition clock fails.
    pub fn advance_animation_clock(&mut self, now_ms: i64) -> Result<(), InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let child_now = now_ms.max(0).cast_unsigned();
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms as f64;
        for frame_id in frame_ids {
            if self.frame_is_busy(frame_id) {
                continue;
            }
            let _ =
                self.kernel
                    .advance_animation_clock_frame(frame_id, child_now, &mut self.trace)?;
            if let Some(frame) = self.frames.get_mut(&frame_id) {
                // Legacy shadow mirror for the window CPU painter.
                let _ = frame.view.set_transition_time_ms(now);
            }
        }
        Ok(())
    }

    /// Advances every frame's timers and animation-frame callbacks to `now_ms`,
    /// separating callback execution from observable DOM/style/canvas mutation
    /// and avoiding accessibility snapshot rebuilds on idle ticks.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when a frame has no live document or the
    /// interpreter fails.
    pub fn tick_scheduled(
        &mut self,
        now_ms: i64,
        advance_animation_clock: bool,
    ) -> Result<TickOutcome, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let script_active = self.has_script_activity();
        let mut outcome = TickOutcome::default();
        #[allow(clippy::cast_precision_loss)]
        let now = now_ms as f64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let child_now = now_ms.max(0) as u64;
        let mut shadow_errors = Vec::new();
        for frame_id in frame_ids {
            if self.frame_is_busy(frame_id) {
                continue;
            }
            // The child owns the document, so its timers and animation frames
            // are the ones that mutate what is displayed and the ones whose
            // result the host reports.
            let request = self.submit_tick(frame_id, child_now, false)?;
            let ae_kernel::Outcome::Tick(tick) = self.await_request(request)? else {
                return Err(InteractionError::InvalidState(
                    "unexpected tick outcome".to_owned(),
                ));
            };
            outcome.callbacks_ran |= tick.callbacks_ran;
            outcome.dom_mutated |= tick.dom_mutations > 0;
            outcome.has_active_dom_animations |= tick.active_dom_animations;
            if let Some(frame) = self.frames.get_mut(&frame_id) {
                // Legacy shadow mirror for the window CPU painter and the
                // compatibility `with_root_document` seam.
                if advance_animation_clock || tick.active_dom_animations {
                    let _ = frame.view.set_transition_time_ms(now);
                }
                if script_active {
                    match frame.view.tick_detailed(now_ms) {
                        Ok(_) => {}
                        Err(EmbedError::Session(err)) => {
                            shadow_errors.push(err.to_string());
                        }
                        Err(other) => return Err(InteractionError::Embed(other)),
                    }
                }
            }
        }
        self.script_errors.extend(shadow_errors);
        Ok(outcome)
    }

    /// Advances every frame's timers and animation-frame callbacks to
    /// `now_ms` and records the document animation clock, returning whether
    /// any callback ran.
    ///
    /// The headed window calls [`Self::tick_scheduled`] for demand-driven wake
    /// scheduling; `tick` remains for compatibility with replay/conformance
    /// callers and uses a shared document borrow so it never rebuilds the
    /// accessibility snapshot on idle ticks.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when a frame has no live document or the
    /// interpreter fails.
    pub fn tick(&mut self, now_ms: i64) -> Result<bool, InteractionError> {
        let outcome = self.tick_scheduled(now_ms, true)?;
        Ok(outcome.callbacks_ran)
    }

    /// Attaches the tab's shared progressive [`SharedSubresourceCache`] so
    /// in-page CSSOM and layout measurements (`getComputedStyle`,
    /// `getBoundingClientRect`, `offsetWidth`/`offsetHeight`, `matchMedia`)
    /// read already-prefetched external `<link rel="stylesheet">` CSS without
    /// blocking on the network thread.
    pub fn set_subresource_cache(&mut self, cache: SharedSubresourceCache) {
        self.subresource_cache = Some(cache);
        self.invalidate_document_view();
    }

    /// Refreshes the root frame's [`DocumentView`] so cached styles/layout drop
    /// after viewport resize or progressive stylesheet/font arrival.
    pub fn invalidate_document_view(&mut self) {
        let root = self.root_frame();
        let Some(url) = self.frames.get(&root).map(|frame| frame.url.clone()) else {
            return;
        };
        let doc_view = self.build_document_view(&url);
        if let Some(frame) = self.frames.get_mut(&root) {
            frame.view.set_document_view(doc_view);
        }
    }

    pub(super) fn build_document_view(&self, url: &str) -> Rc<dyn DocumentView> {
        Rc::new(ShellDocumentView::new(
            Rc::clone(&self.viewport_cell),
            url,
            self.base_dir.as_deref(),
            self.subresource_cache.clone(),
            self.system_fonts,
        ))
    }

    /// Resizes the root frame's viewport to `(width, height)` CSS pixels
    /// and re-composites the root frame at the new size.
    ///
    /// Only the root frame's `FrameRuntime` viewport changes (plus the
    /// browser-level viewport cache new frames are sized from); child
    /// frames keep their own viewports. Hit-testing and layout already
    /// read the viewport from the frame, so they pick the new size up
    /// with no further changes.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if either dimension is zero, the root
    /// frame is unknown, or re-compositing fails.
    pub fn resize_root_frame(&mut self, width: u32, height: u32) -> Result<(), InteractionError> {
        if width == 0 || height == 0 {
            return Err(InteractionError::InvalidState(format!(
                "root viewport dimensions must be non-zero, got {width}x{height}"
            )));
        }
        let root = self.root_frame();
        self.viewport = (width, height);
        self.viewport_cell
            .set((f64::from(width), f64::from(height)));
        {
            let frame = self.frame_mut(root)?;
            frame.viewport_width = width;
            frame.viewport_height = height;
        }
        self.kernel
            .set_extent(kernel_extent(self.viewport, self.child_scale()));
        // The child's live viewport is fixed when its page is created, so a
        // resize has to reload it at the new extent.
        let (url, html) = {
            let frame = self.frame_ref(root)?;
            (frame.url.clone(), frame.html.clone())
        };
        let scroll = self.frame_scroll(root).unwrap_or((0, 0));
        let _ = self.load_child_pixels(root, &url, &html, scroll);
        self.invalidate_document_view();
        let _ = self.composite_frame(root)?;
        Ok(())
    }

    /// The root frame's current viewport size in CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown.
    pub fn root_viewport(&self) -> Result<(u32, u32), InteractionError> {
        let frame = self.frame_ref(self.root_frame())?;
        Ok((frame.viewport_width, frame.viewport_height))
    }

    /// Classic scripts evaluated so far, across the initial load and every
    /// navigation.
    #[must_use]
    pub const fn scripts_executed(&self) -> usize {
        self.scripts_executed
    }

    /// Script failures recorded so far, in load order.
    #[must_use]
    pub fn script_errors(&self) -> &[String] {
        &self.script_errors
    }

    /// Runs `f` against the root frame's host mirror document.
    ///
    /// This is the remaining public compatibility seam: the legacy window CPU
    /// painter and a few regression tests read the in-process mirror directly,
    /// while every host answer and action runs against the child renderer over
    /// typed IPC. No script runs while the borrow is held.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the root frame is unknown or has no
    /// live document.
    pub fn with_root_document<R>(
        &self,
        f: impl FnOnce(&Document) -> R,
    ) -> Result<R, InteractionError> {
        let root = self.root_frame();
        let frame = self.frame_ref(root)?;
        let document = frame.view.embed().document().ok_or_else(|| {
            InteractionError::InvalidState("root frame has no live document".into())
        })?;
        Ok(f(&document))
    }

    /// Selects `[start_utf16, end_utf16)` in `slot` inside the root document
    /// (for find-in-page highlighting), or clears the selection when `None`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document or range is invalid.
    pub fn set_root_selection(
        &mut self,
        range: Option<(NodeSlot, u32, u32)>,
    ) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let op = match range {
            Some((slot, start, end)) => SelectionOp::SetRange {
                handle: handle_from_slot(slot),
                start,
                end,
            },
            None => SelectionOp::Clear,
        };
        let DomResult::Selection(_) = self.await_dom(root, DomOp::Selection(op))? else {
            return Err(InteractionError::InvalidState(
                "unexpected selection outcome".to_owned(),
            ));
        };
        Ok(())
    }

    /// Returns the currently selected text or focused form control value in the
    /// root document for copying to the OS clipboard, blocking secure password
    /// fields from leaking plaintext.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn copy_root_selection_or_control(&mut self) -> Result<String, InteractionError> {
        Ok(self.copy_root_selection_or_control_checked()?.text)
    }

    /// Returns clipboard-copy text and whether copying was blocked because the
    /// focused element is a secure `<input type="password">` field.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn copy_root_selection_or_control_checked(
        &mut self,
    ) -> Result<ClipboardCopyOutcome, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, dom_value, is_password)) =
            self.focused_text_control_info(focused.frame_id)?
        {
            if is_password {
                return Ok(ClipboardCopyOutcome {
                    text: String::new(),
                    blocked_secure: true,
                });
            }
            let edit = self
                .control_edits
                .entry((focused.frame_id, slot))
                .or_default();
            edit.sync_with_dom(&dom_value);
            let text = edit.selected_text().unwrap_or(dom_value);
            return Ok(ClipboardCopyOutcome {
                text,
                blocked_secure: false,
            });
        }
        let root = self.root_frame();
        let text = self.read_child_text(root, TextSource::Selection)?;
        Ok(ClipboardCopyOutcome {
            text,
            blocked_secure: false,
        })
    }

    /// Cuts selected text (or full value) from the focused editable control,
    /// blocking secure `<input type="password">` fields from leaking plaintext.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM updates fail.
    pub fn cut_in_focused(&mut self) -> Result<ClipboardCopyOutcome, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Ok(ClipboardCopyOutcome::default());
        };
        if is_password {
            return Ok(ClipboardCopyOutcome {
                text: String::new(),
                blocked_secure: true,
            });
        }
        let (cut_text, remaining) = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            let cut = edit.cut_selection_or_all();
            (cut, edit.text().to_owned())
        };
        if !cut_text.is_empty() {
            self.write_control_value(frame_id, slot, &remaining, false)?;
            self.push_control_value(frame_id, &remaining);
            let _ = self.composite_frame(frame_id)?;
        }
        Ok(ClipboardCopyOutcome {
            text: cut_text,
            blocked_secure: false,
        })
    }

    /// Computes the OOPIF-stitched accessibility tree across the root document
    /// and all live child frames, with every node's bounds mapped to root-viewport
    /// CSS pixels.
    ///
    /// Each frame's accessible nodes and layout bounds come from its child
    /// renderer over typed IPC (`Accessibility`), never from the host's shadow
    /// document, so the host reports what the sandboxed document actually
    /// exposes.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if a child query, role decode, or frame
    /// geometry lookup fails.
    pub fn stitched_accessibility_tree(
        &mut self,
    ) -> Result<Vec<StitchedA11yNode>, InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut stitched = Vec::new();
        for frame_id in frame_ids {
            let process_id = self.kernel.frame_process(frame_id)?;
            let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
            let nodes = self.frame_accessibility(frame_id)?;
            for node in nodes {
                let role = a11y::role_from_wire(&node.role, node.level).ok_or_else(|| {
                    InteractionError::InvalidState(format!(
                        "child reported unknown accessibility role {:?}",
                        node.role
                    ))
                })?;
                stitched.push(StitchedA11yNode {
                    frame_id,
                    process_id,
                    node_id: node.id,
                    role,
                    name: node.name,
                    description: node.description,
                    focused: node.focused,
                    bounds_in_root: A11yBounds {
                        x: origin.x + node.x,
                        y: origin.y + node.y,
                        width: node.width,
                        height: node.height,
                    },
                });
            }
        }
        Ok(stitched)
    }

    /// Issues one child accessibility query and waits for its typed answer.
    fn frame_accessibility(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Vec<ae_kernel::A11yNode>, InteractionError> {
        let request = self.submit_accessibility(frame_id)?;
        match self.await_request(request)? {
            ae_kernel::Outcome::A11y(nodes) => Ok(nodes),
            other => Err(InteractionError::InvalidState(format!(
                "unexpected accessibility outcome {other:?}"
            ))),
        }
    }

    /// The focused node's frame-local border box, from the child's own
    /// accessibility answer.
    fn focused_child_bounds(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Option<A11yBounds>, InteractionError> {
        let nodes = self.frame_accessibility(frame_id)?;
        Ok(nodes
            .into_iter()
            .find(|node| node.focused)
            .map(|node| A11yBounds {
                x: node.x,
                y: node.y,
                width: node.width,
                height: node.height,
            }))
    }

    /// The focused frame and the focused element's border box in that frame's
    /// own viewport CSS pixels, if an element holds focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child accessibility query fails.
    pub fn focused_local_bounds(
        &mut self,
    ) -> Result<Option<(FrameId, A11yBounds)>, InteractionError> {
        let focused = self.kernel.focused();
        Ok(self
            .focused_child_bounds(focused.frame_id)?
            .map(|bounds| (focused.frame_id, bounds)))
    }

    /// Rasterizes one frame's document as the window shows it: the child's own
    /// pixels when a child frame answers the current document and binding, and
    /// the shadow raster otherwise.
    ///
    /// This is the pixels accessor. [`Self::shadow_raster`] is the CSS-pixel
    /// twin that focus, caret and selection state are measured on until input
    /// moves over IPC.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown, has no live
    /// document, or paint fails.
    pub fn frame_raster(&mut self, frame_id: FrameId) -> Result<FrameRaster, InteractionError> {
        let scroll_now = self.frame_scroll(frame_id)?;
        let child = self
            .child_frame(frame_id, self.document, self.surface_generation, scroll_now)
            .cloned();
        if let Some(slot) = child {
            let state = self.child_state(frame_id)?;
            return Ok(FrameRaster {
                width: slot.width,
                height: slot.height,
                non_background_pixels: slot.non_background_pixels,
                selected_fragments: usize::from(state.selected_fragments),
                pixels: slot.pixels,
            });
        }
        self.shadow_raster(frame_id)
    }

    /// Rasterizes one frame's live document at its current binding and scroll.
    ///
    /// The historical `shadow_raster` name is kept for API compatibility; the
    /// pixels now always come from the sandboxed child renderer that owns the
    /// document (a synchronous child scroll/render round trip), never from a
    /// host shadow layout.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown, its child is
    /// dead, or the child render fails.
    pub fn shadow_raster(&mut self, frame_id: FrameId) -> Result<FrameRaster, InteractionError> {
        let scroll = self.frame_scroll(frame_id)?;
        let outcome = self
            .kernel
            .scroll_frame(frame_id, scroll.0, scroll.1, &mut self.trace)?;
        self.kernel.note_presented(&outcome, &mut self.trace)?;
        let slot = self.child_frame_slot(&outcome, frame_id, scroll);
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.dead_document = None;
            frame.known_scroll = scroll;
            if let Some(pid) = slot.os_process_id {
                frame.renderer_os_pid = Some(pid);
            }
            frame.child_frame = Some(slot.clone());
        }
        let state = self.child_state(frame_id)?;
        Ok(FrameRaster {
            width: slot.width,
            height: slot.height,
            non_background_pixels: slot.non_background_pixels,
            selected_fragments: usize::from(state.selected_fragments),
            pixels: slot.pixels,
        })
    }

    /// The DOM `id` of the element that currently holds keyboard focus, if
    /// focus is attached to an element with an `id`.
    ///
    /// Read from the focused frame's own child document, so it reports what
    /// focus actually landed on rather than what a stale host copy held.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child query fails.
    pub fn focused_dom_id(&mut self) -> Result<Option<String>, InteractionError> {
        let focused = self.kernel.focused();
        let _ = self.frame_ref(focused.frame_id)?;
        let value = self.evaluate_child(
            focused.frame_id,
            "(function(){var e=document.activeElement;return (e&&e.id)?e.id:'';})()",
        )?;
        Ok((!value.is_empty()).then_some(value))
    }

    /// The focused frame and the focused element's border box in root-viewport
    /// CSS pixels, if an element holds focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame is unknown or the
    /// child accessibility query fails.
    pub fn focused_element_bounds(
        &mut self,
    ) -> Result<Option<(FrameId, A11yBounds)>, InteractionError> {
        let focused = self.kernel.focused();
        let Some(bounds) = self.focused_child_bounds(focused.frame_id)? else {
            return Ok(None);
        };
        let origin = self.kernel.viewport_to_root(focused.frame_id, 0.0, 0.0)?;
        Ok(Some((focused.frame_id, bounds.offset(origin.x, origin.y))))
    }

    /// The DOM slot and root-viewport bounds of the accessible node named
    /// `name` inside `frame_id`.
    ///
    /// The child owns the accessible tree and layout bounds; the host only
    /// resolves the child-reported element `id` to its shadow slot for callers
    /// that still address a local node. This is an independent second path to
    /// the same geometry the stitched tree produces.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when `frame_id` is unknown or the child
    /// accessibility query fails.
    pub fn slot_a11y_target(
        &mut self,
        frame_id: FrameId,
        name: &str,
    ) -> Result<Option<(NodeSlot, A11yBounds)>, InteractionError> {
        let nodes = self.frame_accessibility(frame_id)?;
        let Some(node) = nodes.into_iter().find(|node| node.name == name) else {
            return Ok(None);
        };
        let Some(slot) = self.child_handle_token(frame_id, node.handle) else {
            return Ok(None);
        };
        let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
        Ok(Some((
            slot,
            A11yBounds {
                x: origin.x + node.x,
                y: origin.y + node.y,
                width: node.width,
                height: node.height,
            },
        )))
    }
}

pub(super) fn surface_dimensions(surface: &HostSurface) -> (u32, u32) {
    match *surface {
        HostSurface::Headless { width, height } | HostSurface::OffscreenGpu { width, height } => {
            (width.max(1), height.max(1))
        }
        HostSurface::Wayland { .. }
        | HostSurface::MacOS { .. }
        | HostSurface::Windows { .. }
        | HostSurface::Android { .. } => (DEFAULT_VIEWPORT_W, DEFAULT_VIEWPORT_H),
    }
}

// The signature stays uniform across platforms: the macOS-aarch64 body below
// can fail with `InteractionError` (present/pixel checks), while every other
// platform deliberately returns `Ok(false)`. The sole caller consumes the
// `Result` uniformly with `?`, so splitting the signature per-platform would
// only spread `cfg` noise to that caller without changing any behavior.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(clippy::unnecessary_wraps)
)]
pub(super) fn maybe_present_gpu_frame(surface: &HostSurface) -> Result<bool, InteractionError> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if matches!(
        surface,
        HostSurface::MacOS { .. } | HostSurface::OffscreenGpu { .. }
    ) {
        let edge = TILE_EDGE_PX.min(64);
        return match present_one_frame(edge, edge) {
            Ok(presented) => {
                let center = pixel_offset(&presented, edge / 2, edge / 2)
                    .and_then(|off| presented.pixels.get(off..off + 4))
                    .ok_or_else(|| InteractionError::Render("missing GPU center pixel".into()))?;
                if center != FRAME_CENTER_RGBA {
                    return Err(InteractionError::Render(
                        "Metal offscreen pixel mismatch".into(),
                    ));
                }
                Ok(true)
            }
            Err(CompositorError::Metal(_)) => Ok(false),
            Err(other) => Err(InteractionError::Compositor(other)),
        };
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = (
            surface,
            TILE_EDGE_PX,
            FRAME_CENTER_RGBA,
            pixel_offset,
            present_one_frame,
        );
    }
    Ok(false)
}

/// Serializes the root document as the child holds it, carrying current form
/// control values into the markup so a restored document keeps typed edits.
pub(super) const CHILD_SERIALIZE_HTML: &str = "(function(){var c=document.documentElement.cloneNode(true);\
     var a=document.querySelectorAll('input,textarea'),b=c.querySelectorAll('input,textarea');\
     for(var i=0;i<a.length&&i<b.length;i++){var t=String(a[i].type||'').toLowerCase();\
     if(t==='password'){continue;}\
     if(t==='checkbox'||t==='radio'){if(a[i].checked){b[i].setAttribute('checked','');}else{b[i].removeAttribute('checked');}}\
     else if('value' in a[i]){b[i].setAttribute('value',a[i].value);}}\
     return c.outerHTML;})()";

/// Child query for visible links: `x`, `y`, `href`, and trimmed text per line.
const VISIBLE_LINKS: &str = "(function(){var out=[];var as=document.querySelectorAll('a[href],area[href]');\
     for(var i=0;i<as.length;i++){var a=as[i];var r=a.getBoundingClientRect();\
     if(!(r.width>0&&r.height>0&&r.bottom>0&&r.right>0&&r.top<innerHeight&&r.left<innerWidth))continue;\
     var cx=r.left+2,cy=(r.top+r.bottom)/2;\
     out.push([cx,cy,a.href,(a.innerText||a.textContent||'').trim().slice(0,120),\
     a.target||'',a.rel||'',a.getAttribute('aria-current')||''].join('\\t'));}\
     return out.join('\\n');})()";

/// Child query for visible text entry controls: `x`, `y`, and `id` per line.
const VISIBLE_TEXT_INPUTS: &str = "(function(){var out=[];var in2=['text','search','email','url','tel','password'];\
     var els=document.querySelectorAll('input,textarea');\
     for(var i=0;i<els.length;i++){var e=els[i];\
     if(e.tagName==='INPUT'&&in2.indexOf((e.type||'text').toLowerCase())<0)continue;\
     if(e.disabled||e.readOnly)continue;var r=e.getBoundingClientRect();\
     if(!(r.width>0&&r.height>0&&r.bottom>0&&r.right>0&&r.top<innerHeight&&r.left<innerWidth))continue;\
     var cx=(r.left+r.right)/2,cy=(r.top+r.bottom)/2;out.push([cx,cy,e.id||e.tagName.toLowerCase()].join('\\t'));}\
     return out.join('\\n');})()";

/// Builds the host-side [`DomHit`] from a child answer.
///
/// `bounds` arrives in the frame's viewport, so `origin` (the frame's
/// viewport-to-root offset) converts it to root coordinates.
pub(super) fn dom_hit_from(
    frame_id: FrameId,
    process_id: ProcessId,
    content: (f32, f32),
    origin: (f32, f32),
    element: Option<NodeSlot>,
    info: &ae_kernel::HitTargetInfo,
) -> DomHit {
    let dom_id = info
        .found
        .then(|| info.dom_id.clone())
        .filter(|id| !id.is_empty());
    let tag_name = info
        .found
        .then(|| info.tag.clone())
        .filter(|tag| !tag.is_empty());
    let href = (!info.href.is_empty()).then(|| info.href.clone());
    let bounds_in_root = info.found.then_some(A11yBounds {
        x: origin.0 + info.bounds.0,
        y: origin.1 + info.bounds.1,
        width: info.bounds.2,
        height: info.bounds.3,
    });
    DomHit {
        frame_id,
        process_id,
        element,
        dom_id: dom_id.clone(),
        href,
        tag_name,
        element_id: dom_id,
        bounds_in_root,
        frame_content_x: content.0,
        frame_content_y: content.1,
    }
}

/// Asks `frame` for its focus stops (child labels, `tag#id`).
pub(super) fn child_focusables(
    kernel: &mut IsolatedSession,
    frame: FrameId,
) -> Result<Vec<FocusStop>, InteractionError> {
    let mut trace = ae_kernel::Trace::sink();
    let (view, nav) = kernel
        .frame_view(frame)
        .ok_or_else(|| InteractionError::InvalidState("frame has no view".to_owned()))?;
    Ok(kernel.focusables_in_frame(frame, view, nav, &mut trace)?)
}
