use super::{
    ChildFrame, ChildFramePixels, ContentRect, DiagnosticsSource, DomOp, DomResult, Duration,
    FrameBox, FrameId, FrameRenderReceipt, FrameRuntime, Instant, InteractionError,
    InteractiveBrowser, IsolationMode, KernelError, NodeSlot, PendingKind, PendingRequest,
    PolledOutcome, RecordingDelegate, StaleReason, TextSource, TileGrid, child_focusables,
    elapsed_us, kernel_extent, maybe_present_gpu_frame, slot_from_handle,
};

impl InteractiveBrowser {
    /// Attaches a child `<iframe>` at `rect` in `parent`, assigning a separate
    /// renderer process when `url` crosses sites, and composites the child frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if site assignment, document load, or paint fails.
    pub fn attach_child_frame(
        &mut self,
        parent: FrameId,
        url: &str,
        html: &str,
        rect: FrameBox,
    ) -> Result<(ChildFrame, FrameRenderReceipt), InteractionError> {
        self.kernel.warm_spare()?;
        let spare_started = Instant::now();
        let child = self
            .kernel
            .open_child(parent, url, IsolationMode::Site, rect)?;
        self.spare_assign_us = elapsed_us(spare_started);

        let mut view = self.partition.create_view(
            self.surface.clone(),
            Box::new(RecordingDelegate::shared(
                &self.navigations_seen,
                &self.crashes_seen,
            )),
        )?;
        let _ = view.navigate_html(url, html)?;

        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let width = rect.width().ceil().max(1.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let height = rect.height().ceil().max(1.0) as u32;

        let child_frame = self.load_child_pixels(child.frame_id, url, html, (0, 0))?;
        let focus_map = child_focusables(&mut self.kernel, child.frame_id)?;
        let stops: Vec<u32> = focus_map.iter().map(|stop| stop.id).collect();
        self.kernel.set_focusables(child.frame_id, &stops)?;
        self.frames.insert(
            child.frame_id,
            FrameRuntime {
                url: url.to_owned(),
                html: html.to_owned(),
                view,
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
        let receipt = self.composite_frame(child.frame_id)?;
        Ok((child, receipt))
    }

    /// Loads `url`/`html` through the frame's sandboxed child and returns the
    /// pixels it produced, stamped with the host document and surface
    /// generation they answer.
    ///
    /// A failure is not fatal: the shadow document still rasterizes, so the
    /// caller keeps a frame and the receipt says where the pixels came from.
    pub(super) fn load_child_pixels(
        &mut self,
        frame_id: FrameId,
        url: &str,
        html: &str,
        scroll: (i32, i32),
    ) -> Result<Option<ChildFramePixels>, InteractionError> {
        // The child owns the document for queries on every surface; only a
        // window presents its pixels, a headless session just keeps its state.
        let extent = self.kernel.extent();
        self.last_child_extent = Some((extent.width, extent.height, extent.scale_milli));
        self.child_loads = self.child_loads.saturating_add(1);
        let markup = self.child_document(url, html);
        let outcome = match self
            .kernel
            .load_in_frame(frame_id, url, &markup, &mut self.trace)
        {
            Ok(outcome) => outcome,
            Err(error) => {
                self.child_frame_failures = self.child_frame_failures.saturating_add(1);
                #[allow(clippy::print_stderr)]
                {
                    eprintln!(
                        "ae-shell: child frame load failed for frame {} (fallback count={}): {error}",
                        frame_id.raw(),
                        self.child_frame_failures
                    );
                }
                return Ok(None);
            }
        };
        // A load starts the child at the document origin; the shadow may be
        // scrolled, so ask the child for that offset too.
        let outcome = if scroll == (0, 0) {
            outcome
        } else {
            match self
                .kernel
                .scroll_frame(frame_id, scroll.0, scroll.1, &mut self.trace)
            {
                Ok(scrolled) => scrolled,
                Err(error) => {
                    self.child_scroll_fallbacks = self.child_scroll_fallbacks.saturating_add(1);
                    #[allow(clippy::print_stderr)]
                    {
                        eprintln!(
                            "ae-shell: child scroll failed for frame {} (fallback count={}): {error}",
                            frame_id.raw(),
                            self.child_scroll_fallbacks
                        );
                    }
                    outcome
                }
            }
        };
        self.kernel.note_presented(&outcome, &mut self.trace)?;
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.dead_document = None;
            frame.known_scroll = scroll;
        }
        let nb = ChildFramePixels::count_non_background(&outcome.pixels);
        let px = outcome.pixels.clone();
        Ok(Some(ChildFramePixels {
            frame_id,
            document: self.document,
            generation: self.surface_generation,
            width: outcome.width,
            height: outcome.height,
            non_background_pixels: nb,
            pixels: px,
            os_process_id: outcome.os_process_id,
            sequence: outcome.frame_seq.raw(),
            scroll,
        }))
    }

    /// Presentation document/generation the browser currently stamps frames with.
    #[must_use]
    pub const fn presentation_target(&self) -> (u64, u64) {
        (self.document, self.surface_generation)
    }

    /// A frame's CSS viewport, when the frame is known.
    #[must_use]
    pub fn frame_viewport(&self, frame_id: FrameId) -> Option<(u32, u32)> {
        self.frames
            .get(&frame_id)
            .map(|frame| (frame.viewport_width, frame.viewport_height))
    }

    /// Child loads and scroll round trips issued so far.
    #[must_use]
    pub const fn child_round_trips(&self) -> (u64, u64) {
        (self.child_loads, self.child_scrolls)
    }

    /// Extent the last child load was issued at.
    #[must_use]
    pub const fn last_child_extent(&self) -> Option<(u32, u32, u32)> {
        self.last_child_extent
    }

    /// Device extent new child views are created at: `(width, height, milli)`.
    #[must_use]
    pub const fn child_extent(&self) -> (u32, u32, u32) {
        let extent = self.kernel.extent();
        (extent.width, extent.height, extent.scale_milli)
    }

    /// Device scale the child renders at, so its frames are device-resolution.
    pub fn set_device_scale(&mut self, scale: f64) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        self.device_scale = scale;
        self.kernel
            .set_extent(kernel_extent(self.viewport, self.child_scale()));
    }

    /// Scale the child rasterizes at.
    ///
    /// One: a child frame is CSS-pixel sized and the host upscales it on
    /// composite, so a child paint costs a quarter of a Retina paint. The
    /// chrome band is still drawn at device scale. Damage-region child rasters
    /// are what makes device-resolution child paint worth its cost.
    #[must_use]
    pub fn child_scale(&self) -> f64 {
        self.device_scale
    }

    /// Device scale the child rasterizes at.
    #[must_use]
    pub const fn device_scale(&self) -> f64 {
        self.device_scale
    }

    /// Records the host document and surface generation the next child frame
    /// must answer. A frame produced for an older binding is not shown.
    pub fn set_presentation_target(&mut self, document: u64, generation: u64) {
        self.document = document;
        self.surface_generation = generation;
    }

    /// Child-produced pixels for `frame_id` that still answer `document` on
    /// `generation`, if any.
    #[must_use]
    pub fn child_frame(
        &self,
        frame_id: FrameId,
        document: u64,
        generation: u64,
        scroll: (i32, i32),
    ) -> Option<&ChildFramePixels> {
        let frame = self.frames.get(&frame_id)?;
        if frame.dead_document == Some(document) {
            return None;
        }
        frame.child_frame.as_ref().filter(|slot| {
            // The document counter advances on every composite, so holding
            // out for an exact match would refuse a new frame forever. The
            // slot is replaced by the next accepted load; a dead document
            // was already screened above.
            let _ = document;
            slot.answers(document, generation, scroll)
                || (slot.generation == generation && slot.scroll == scroll)
        })
    }

    /// Asks the child for a frame of the committed document on the current
    /// binding and stores it. Returns whether a frame came back.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the frame has no shadow document to
    /// re-render.
    pub fn request_child_frame(&mut self, frame_id: FrameId) -> Result<bool, InteractionError> {
        // One request per frame is enough: a second would be superseded.
        if self.pending_on_frame(frame_id) > 0 {
            return Ok(false);
        }
        let scroll = self.frame_scroll(frame_id).unwrap_or((0, 0));
        let same_document = self
            .frame_ref(frame_id)?
            .child_frame
            .as_ref()
            .is_some_and(|slot| {
                slot.document == self.document && slot.generation == self.surface_generation
            });
        if same_document {
            // Only the scroll moved: ask for a scrolled frame instead of a
            // whole re-load.
            self.child_scrolls = self.child_scrolls.saturating_add(1);
            if self.external_presenter {
                self.submit_scroll(frame_id, scroll)?;
                return Ok(false);
            }
            match self
                .kernel
                .scroll_frame(frame_id, scroll.0, scroll.1, &mut self.trace)
            {
                Ok(outcome) => {
                    self.kernel.note_presented(&outcome, &mut self.trace)?;
                    let slot = self.child_frame_slot(&outcome, frame_id, scroll);
                    self.frame_mut(frame_id)?.child_frame = Some(slot);
                    return Ok(true);
                }
                Err(error) => {
                    self.child_scroll_fallbacks = self.child_scroll_fallbacks.saturating_add(1);
                    #[allow(clippy::print_stderr)]
                    {
                        eprintln!(
                            "ae-shell: child scroll failed for frame {}, reloading (fallback count={}): {error}",
                            frame_id.raw(),
                            self.child_scroll_fallbacks
                        );
                    }
                }
            }
        }
        let (url, html) = {
            let frame = self.frame_ref(frame_id)?;
            (frame.url.clone(), frame.html.clone())
        };
        if self.external_presenter {
            // A window never waits for the child: the submission is polled on
            // the next tick and the shadow raster covers the gap.
            let id = self.submit_load(frame_id, &url, &self.child_document(&url, &html))?;
            let _ = id;
            return Ok(false);
        }
        let slot = self.load_child_pixels(frame_id, &url, &html, scroll)?;
        let produced = slot.is_some();
        {
            let frame = self.frame_mut(frame_id)?;
            if let Some(pid) = slot.as_ref().and_then(|frame| frame.os_process_id) {
                frame.renderer_os_pid = Some(pid);
            }
            frame.child_frame = slot;
        }
        Ok(produced)
    }

    /// Pending requests for `frame_id`.
    #[must_use]
    pub fn pending_on_frame(&self, frame_id: FrameId) -> usize {
        self.pending
            .values()
            .filter(|request| request.frame == frame_id)
            .count()
    }

    /// Submits a scroll for `frame_id` without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_scroll(
        &mut self,
        frame_id: FrameId,
        scroll: (i32, i32),
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_scroll(frame_id, scroll.0, scroll.1, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Scroll, id);
        Ok(id)
    }

    /// Builds a cache slot from an accepted outcome.
    pub(super) fn child_frame_slot(
        &self,
        outcome: &ae_kernel::NavigationOutcome,
        frame_id: FrameId,
        scroll: (i32, i32),
    ) -> ChildFramePixels {
        ChildFramePixels {
            frame_id,
            document: self.document,
            generation: self.surface_generation,
            width: outcome.width,
            height: outcome.height,
            non_background_pixels: ChildFramePixels::count_non_background(&outcome.pixels),
            pixels: outcome.pixels.clone(),
            os_process_id: outcome.os_process_id,
            sequence: outcome.frame_seq.raw(),
            scroll,
        }
    }

    /// Polls the kernel for dead children and marks their frames dead.
    ///
    /// Returns the OS pids of the children that died. A frame keeps the
    /// document it was last stamped for, so the host can refuse the cached
    /// pixels (and say why) instead of showing them over a dead child.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel poll fails.
    pub fn poll_child_deaths(&mut self) -> Result<Vec<u32>, InteractionError> {
        let exits = self.kernel.poll_exits(&mut self.trace)?;
        let mut pids = Vec::with_capacity(exits.len());
        for death in exits {
            let document = self.document;
            if let Some(frame) = self.frames.get_mut(&death.frame_id) {
                frame.child_frame = None;
                frame.dead_document = Some(document);
            }
            if let Some(pid) = death.os_process_id {
                pids.push(pid);
            }
        }
        Ok(pids)
    }

    /// Why the cached child frame for `frame_id` may no longer be shown.
    ///
    /// `Some("child-died")` while the child that produced the current document
    /// is dead and the document has not been reloaded since; the host refuses
    /// the frame and records the reason.
    #[must_use]
    pub fn stale_child_frame(&self, frame_id: FrameId) -> Option<&'static str> {
        let frame = self.frames.get(&frame_id)?;
        (frame.dead_document == Some(self.document)).then_some("child-died")
    }

    /// Whether the child owning `frame_id` is known dead.
    #[must_use]
    pub fn frame_child_is_dead(&self, frame_id: FrameId) -> bool {
        self.frames
            .get(&frame_id)
            .is_some_and(|frame| frame.dead_document.is_some())
    }

    /// Real OS pid of the child owning `frame_id`, whatever its liveness.
    #[must_use]
    pub fn frame_os_pid(&self, frame_id: FrameId) -> Option<u32> {
        self.frames
            .get(&frame_id)
            .and_then(|frame| frame.renderer_os_pid)
    }

    /// Live pending requests, and the totals since open.
    #[must_use]
    pub fn pending_requests(&self) -> usize {
        self.pending.len()
    }

    /// `(submitted, settled, retried)` request totals for the receipt.
    #[must_use]
    pub const fn request_totals(&self) -> (u64, u64, u64) {
        (
            self.requests_submitted,
            self.requests_settled,
            self.requests_retried,
        )
    }

    /// Records a submission and reports whether it was accepted.
    fn note_submitted(&mut self, frame: FrameId, kind: PendingKind, id: ae_kernel::RequestId) {
        self.pending.insert(
            id,
            PendingRequest {
                frame,
                kind,
                document: self.document,
                generation: self.surface_generation,
                retries: 0,
            },
        );
        self.requests_submitted = self.requests_submitted.saturating_add(1);
    }

    /// Submits one typed child document operation without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_dom(
        &mut self,
        frame_id: FrameId,
        op: DomOp,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self.kernel.submit_dom(frame_id, op, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Dom, id);
        Ok(id)
    }

    /// Runs one typed child document operation and waits for its answer.
    pub(super) fn await_dom(
        &mut self,
        frame_id: FrameId,
        op: DomOp,
    ) -> Result<DomResult, InteractionError> {
        let request = self.submit_dom(frame_id, op)?;
        match self.await_request(request)? {
            ae_kernel::Outcome::Dom(result) => Ok(result),
            other => Err(InteractionError::InvalidState(format!(
                "unexpected dom outcome {other:?}"
            ))),
        }
    }

    /// Reads one text of unbounded size out of the child's live document.
    pub(super) fn read_child_text(
        &mut self,
        frame_id: FrameId,
        source: TextSource,
    ) -> Result<String, InteractionError> {
        match self.await_dom(frame_id, DomOp::ReadText(source))? {
            DomResult::Text { text } => Ok(text),
            other => Err(InteractionError::InvalidState(format!(
                "unexpected text answer {other:?}"
            ))),
        }
    }

    /// Reads the child's current document state.
    pub(super) fn child_state_at(
        &mut self,
        frame_id: FrameId,
        now_ms: i64,
    ) -> Result<ae_kernel::DocumentState, InteractionError> {
        let DomResult::State(state) = self.await_dom(frame_id, DomOp::State { now_ms })? else {
            return Err(InteractionError::InvalidState(
                "unexpected child state answer".to_owned(),
            ));
        };
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.known_scroll = (state.scroll_x, state.scroll_y);
        }
        self.cached_states.insert(frame_id, state.clone());
        if let Some(slot) = state.focused_handle.and_then(slot_from_handle) {
            self.note_child_handle(frame_id, slot);
        }
        Ok(state)
    }

    /// Reads the child's current document state with a zero wake clock.
    pub(super) fn child_state(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::DocumentState, InteractionError> {
        self.child_state_at(frame_id, 0)
    }

    /// Records a child element handle handed to callers.
    pub(super) fn note_child_handle(&mut self, frame_id: FrameId, slot: NodeSlot) {
        self.child_handles.insert((frame_id, slot));
    }

    /// Reinterprets a typed DOM result handle and records it.
    pub(super) fn child_handle_token(
        &mut self,
        frame_id: FrameId,
        handle: u64,
    ) -> Option<NodeSlot> {
        let slot = slot_from_handle(handle)?;
        self.note_child_handle(frame_id, slot);
        Some(slot)
    }

    /// Submits a tick without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub(super) fn submit_tick(
        &mut self,
        frame_id: FrameId,
        now_ms: u64,
        advance_clock_only: bool,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id =
            self.kernel
                .submit_tick(frame_id, now_ms, advance_clock_only, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Tick, id);
        Ok(id)
    }

    /// Submits a load without waiting for it.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_load(
        &mut self,
        frame_id: FrameId,
        url: &str,
        html: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_load(frame_id, url, html, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Load, id);
        Ok(id)
    }

    /// Submits an expression for `frame_id` without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_eval(
        &mut self,
        frame_id: FrameId,
        expr: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        self.pending_expr.clear();
        self.pending_expr.push_str(expr);
        let id = self
            .kernel
            .submit_eval(frame_id, expr, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Eval, id);
        Ok(id)
    }

    /// Submits one hit test without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_hit_test(
        &mut self,
        frame_id: FrameId,
        x: f32,
        y: f32,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        self.pending_hit = Some((x, y));
        let id = self
            .kernel
            .submit_hit_test(frame_id, x, y, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::HitTest, id);
        Ok(id)
    }

    /// Submits a focusables query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_focusables(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_focusables(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Focusables, id);
        Ok(id)
    }

    /// Submits a rendered-text query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_visible_text(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_visible_text(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::VisibleText, id);
        Ok(id)
    }

    /// Submits an accessibility tree query without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_accessibility(
        &mut self,
        frame_id: FrameId,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_accessibility(frame_id, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::A11y, id);
        Ok(id)
    }

    /// Submits one pointer step without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_pointer(
        &mut self,
        frame_id: FrameId,
        pointer: ae_kernel::PointerKind,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self.kernel.submit_pointer(
            frame_id,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
            &mut self.trace,
            now,
        )?;
        self.note_submitted(frame_id, PendingKind::Pointer, id);
        Ok(id)
    }

    /// Submits a key transition without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_key(
        &mut self,
        frame_id: FrameId,
        key: ae_kernel::KeyKind,
        name: &str,
        code: &str,
        text: &str,
        modifiers: u8,
        repeat: bool,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self.kernel.submit_key(
            frame_id,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
            &mut self.trace,
            now,
        )?;
        self.note_submitted(frame_id, PendingKind::Key, id);
        Ok(id)
    }

    /// Submits an IME step without waiting.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the kernel refuses the submission.
    pub fn submit_ime(
        &mut self,
        frame_id: FrameId,
        ime: ae_kernel::ImeKind,
        text: &str,
    ) -> Result<ae_kernel::RequestId, InteractionError> {
        let now = Instant::now();
        let id = self
            .kernel
            .submit_ime(frame_id, ime, text, &mut self.trace, now)?;
        self.note_submitted(frame_id, PendingKind::Ime, id);
        Ok(id)
    }

    /// Sets the pending-request age after which a frame is flagged unresponsive.
    pub const fn set_hang_threshold(&mut self, threshold: Duration) {
        self.kernel.set_hang_threshold(threshold);
    }

    /// Bounds pointer, key, and IME input acknowledgements independently of
    /// longer document loads.
    pub const fn set_input_ack_timeout(&mut self, timeout: Duration) {
        self.kernel.set_input_ack_timeout(timeout);
    }

    /// Whether the hang monitor currently marks `frame_id` unresponsive.
    #[must_use]
    pub fn is_frame_unresponsive(&self, frame_id: FrameId) -> bool {
        self.kernel.is_frame_unresponsive(frame_id)
    }

    /// Whether any frame owned by this tab is currently marked unresponsive.
    #[must_use]
    pub fn has_unresponsive_frame(&self) -> bool {
        !self.kernel.unresponsive_frames().is_empty()
    }

    /// Whether a cancelled task on `frame_id` is still awaiting its renderer
    /// `Cancelled` acknowledgement.
    #[must_use]
    pub fn awaiting_cancel_ack(&self, frame_id: FrameId) -> bool {
        self.kernel.awaiting_cancel_ack(frame_id)
    }

    /// Whether `frame_id` should skip synchronous UI-thread queries right now.
    #[must_use]
    pub fn frame_is_busy(&self, frame_id: FrameId) -> bool {
        self.pending_on_frame(frame_id) > 0
            || self.kernel.is_frame_unresponsive(frame_id)
            || self.kernel.awaiting_cancel_ack(frame_id)
    }

    /// Whether any frame in this tab has pending work, is unresponsive, or is
    /// awaiting a cancel acknowledgement.
    #[must_use]
    pub fn any_frame_busy(&self) -> bool {
        !self.pending.is_empty()
            || self.has_unresponsive_frame()
            || self
                .frames
                .keys()
                .any(|frame| self.kernel.awaiting_cancel_ack(*frame))
    }

    /// Cancels all in-flight work on `frame_id` without blocking the UI thread.
    pub fn stop_frame(&mut self, frame_id: FrameId) -> usize {
        let ids: Vec<ae_kernel::RequestId> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.frame == frame_id)
            .map(|(id, _)| *id)
            .collect();
        let stopped = self.kernel.stop_frame(frame_id, &mut self.trace);
        for id in ids {
            self.pending.remove(&id);
            self.requests_settled = self.requests_settled.saturating_add(1);
        }
        stopped
    }

    /// Cancels all in-flight work across every frame in this tab without blocking.
    pub fn stop_all_frames(&mut self) -> usize {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        let mut stopped = 0_usize;
        for frame_id in frame_ids {
            stopped = stopped.saturating_add(self.stop_frame(frame_id));
        }
        stopped
    }

    /// Polls every in-flight request without blocking and applies the answers.
    ///
    /// Requests whose deadline expired are settled here too. A stale refusal on
    /// a query is re-submitted once; any other failure is reported to the
    /// caller, which owns the user-visible consequence.
    pub fn poll_requests(&mut self, now: Instant) -> Vec<PolledOutcome> {
        let mut out = Vec::new();
        for settled in self.kernel.poll_deadline(now, &mut self.trace) {
            self.settle(settled, &mut out);
        }
        match self.kernel.try_poll(&mut self.trace) {
            Ok(settled) => {
                for settled in settled {
                    self.settle(settled, &mut out);
                }
            }
            Err(error) => out.push(PolledOutcome {
                id: ae_kernel::RequestId::default(),
                frame: self.root_frame(),
                kind: PendingKind::Load,
                result: Err(error.to_string()),
            }),
        }
        out
    }

    /// Waits for one request and returns its outcome.
    ///
    /// This is the synchronous shim the event loop still uses where a caller
    /// needs the answer immediately; loads stay fire-and-forget.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the request fails or its deadline
    /// passes.
    pub(super) fn await_request(
        &mut self,
        id: ae_kernel::RequestId,
    ) -> Result<ae_kernel::Outcome, InteractionError> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut current = id;
        loop {
            // Drain anything already settled without blocking.
            for outcome in self.poll_requests(Instant::now()) {
                if outcome.id == id || outcome.id == current {
                    return outcome.result.map_err(InteractionError::InvalidState);
                }
            }
            let Some(frame) = self.pending.get(&current).map(|pending| pending.frame) else {
                return Err(InteractionError::InvalidState(
                    "child request is no longer pending".to_owned(),
                ));
            };
            if Instant::now() >= deadline {
                return Err(InteractionError::InvalidState(
                    "child request deadline passed".to_owned(),
                ));
            }
            let before: Vec<ae_kernel::RequestId> = self.pending.keys().copied().collect();
            // Block in the child reply read instead of polling the socket with
            // fixed sleeps (event-driven completion).
            let result = self.kernel.wait_for(current, &mut self.trace);
            let mut outcomes = Vec::new();
            self.settle(
                ae_kernel::Settled {
                    id: current,
                    frame,
                    result,
                },
                &mut outcomes,
            );
            if let Some(outcome) = outcomes
                .into_iter()
                .find(|outcome| outcome.id == id || outcome.id == current)
            {
                return outcome.result.map_err(InteractionError::InvalidState);
            }
            // A stale refusal resubmitted a replacement request; wait for it.
            if let Some(next) = self
                .pending
                .keys()
                .copied()
                .find(|pending| !before.contains(pending))
            {
                current = next;
                continue;
            }
            return Err(InteractionError::InvalidState(
                "child request produced no outcome".to_owned(),
            ));
        }
    }

    /// Folds one settled request into `out`, retrying a stale query once.
    fn settle(&mut self, settled: ae_kernel::Settled, out: &mut Vec<PolledOutcome>) {
        let Some(pending) = self.pending.remove(&settled.id) else {
            return;
        };
        self.requests_settled = self.requests_settled.saturating_add(1);
        match settled.result {
            Ok(outcome) => {
                if let ae_kernel::Outcome::Load(ref load) | ae_kernel::Outcome::Scroll(ref load) =
                    outcome
                {
                    if matches!(outcome, ae_kernel::Outcome::Load(_)) {
                        self.cached_states.remove(&pending.frame);
                    }
                    self.accept_presented(load, pending.document, pending.generation);
                }
                if let ae_kernel::Outcome::Dom(DomResult::State(ref state)) = outcome {
                    self.cached_states.insert(pending.frame, state.clone());
                }
                if let ae_kernel::Outcome::Eval(ref eval) = outcome
                    && let Some(frame) = eval.frame.as_ref()
                {
                    self.accept_presented(frame, pending.document, pending.generation);
                }
                if let ae_kernel::Outcome::Input(ref input) = outcome
                    && let Some(frame) = input.frame.as_ref()
                {
                    self.accept_presented(frame, pending.document, pending.generation);
                }
                if let ae_kernel::Outcome::Tick(ref tick) = outcome
                    && let Some(frame) = tick.frame.as_ref()
                {
                    self.accept_presented(frame, pending.document, pending.generation);
                }
                out.push(PolledOutcome {
                    id: settled.id,
                    frame: pending.frame,
                    kind: pending.kind,
                    result: Ok(outcome),
                });
            }
            Err(KernelError::Stale(StaleReason::SupersededView | StaleReason::OlderNavigation))
                if pending.kind.retries_when_stale() =>
            {
                self.requests_retried = self.requests_retried.saturating_add(1);
                if let Err(superseded) = self.resubmit(pending) {
                    out.push(PolledOutcome {
                        id: settled.id,
                        frame: pending.frame,
                        kind: pending.kind,
                        result: Err(superseded.to_string()),
                    });
                }
            }
            Err(error) => out.push(PolledOutcome {
                id: settled.id,
                frame: pending.frame,
                kind: pending.kind,
                result: Err(error.to_string()),
            }),
        }
    }

    /// Re-issues `pending` once after a stale refusal.
    fn resubmit(&mut self, pending: PendingRequest) -> Result<(), InteractionError> {
        let retries = pending.retries.saturating_add(1);
        let id = match pending.kind {
            PendingKind::HitTest => {
                let (x, y) = self.pending_hit.unwrap_or((0.0, 0.0));
                self.submit_hit_test(pending.frame, x, y)?
            }
            PendingKind::Focusables => self.submit_focusables(pending.frame)?,
            PendingKind::VisibleText => self.submit_visible_text(pending.frame)?,
            PendingKind::A11y => self.submit_accessibility(pending.frame)?,
            PendingKind::Eval => {
                let expr = std::mem::take(&mut self.pending_expr);
                self.submit_eval(pending.frame, &expr)?
            }
            other => {
                // Input has no replayable payload; record it as settled.
                self.requests_settled = self.requests_settled.saturating_add(1);
                let _ = other;
                return Ok(());
            }
        };
        if let Some(slot) = self.pending.get_mut(&id) {
            slot.retries = retries;
        }
        Ok(())
    }

    /// Notes the accepted frame a settled command produced.
    ///
    /// `document`/`generation` are the target the request was issued under, not
    /// whatever the host has advanced to since; a late reply must not claim a
    /// newer binding than the one it was made for.
    pub(super) fn accept_presented(
        &mut self,
        outcome: &ae_kernel::NavigationOutcome,
        document: u64,
        generation: u64,
    ) {
        let frame_id = outcome.frame_id;
        let scroll = self
            .frames
            .get(&frame_id)
            .map_or((0, 0), |frame| frame.known_scroll);
        let slot = self.child_frame_slot(outcome, frame_id, scroll);
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.dead_document = None;
            if let Some(pid) = slot.os_process_id {
                frame.renderer_os_pid = Some(pid);
            }
            let slot = ChildFramePixels {
                document,
                generation,
                ..slot
            };
            frame.child_frame = Some(slot);
        }
    }

    /// Settles every in-flight request as cancelled (tab teardown, stop).
    ///
    /// Returns how many were settled.
    pub fn cancel_requests(&mut self) -> usize {
        let ids: Vec<ae_kernel::RequestId> = self.pending.keys().copied().collect();
        let mut cancelled = 0_usize;
        for id in ids {
            if self.kernel.cancel_request(id).is_some() {
                self.pending.remove(&id);
                self.requests_settled = self.requests_settled.saturating_add(1);
                cancelled = cancelled.saturating_add(1);
            }
        }
        cancelled
    }

    /// Counts one present that showed child pixels.
    pub fn note_child_frame_consumed(&mut self) {
        self.child_frames_consumed = self.child_frames_consumed.saturating_add(1);
        self.diagnostics = DiagnosticsSource::ChildFrame;
    }

    /// Records that a present fell back to the shadow raster.
    pub fn note_shadow_present(&mut self) {
        self.shadow_presents = self.shadow_presents.saturating_add(1);
        self.diagnostics = DiagnosticsSource::ShadowRaster;
    }

    /// Presents that fell back to the shadow raster.
    #[must_use]
    pub const fn shadow_presents(&self) -> u64 {
        self.shadow_presents
    }

    /// Where the most recent present's pixels came from.
    #[must_use]
    pub const fn diagnostics_source(&self) -> DiagnosticsSource {
        self.diagnostics
    }

    /// Child frames consumed for presentation so far.
    #[must_use]
    pub const fn child_frames_consumed(&self) -> u64 {
        self.child_frames_consumed
    }

    /// Real OS pid of the child owning `frame_id`, when it is a process.
    #[must_use]
    pub fn renderer_os_pid(&self, frame_id: FrameId) -> Option<u32> {
        self.frames
            .get(&frame_id)
            .and_then(|frame| frame.renderer_os_pid)
    }

    /// Child frame load failures so far (the shadow raster covered them).
    #[must_use]
    pub const fn child_frame_failures(&self) -> u64 {
        self.child_frame_failures
    }

    /// Child scroll requests that fell back to an unscrolled frame or full reload.
    #[must_use]
    pub const fn child_scroll_fallbacks(&self) -> u64 {
        self.child_scroll_fallbacks
    }

    /// Total host-side fallbacks observed across presents, child loads, and scrolls.
    #[must_use]
    pub const fn host_fallback_count(&self) -> u64 {
        self.shadow_presents
            .saturating_add(self.child_frame_failures)
            .saturating_add(self.child_scroll_fallbacks)
    }

    /// Single-line diagnostics summary reporting frame source and every fallback counter.
    #[must_use]
    pub fn diagnostics_summary(&self) -> String {
        format!(
            "source={} child_frames_consumed={} shadow_presents={} child_frame_failures={} child_scroll_fallbacks={} total_fallbacks={}",
            self.diagnostics.label(),
            self.child_frames_consumed,
            self.shadow_presents,
            self.child_frame_failures,
            self.child_scroll_fallbacks,
            self.host_fallback_count()
        )
    }

    pub(super) fn composite_frame(
        &mut self,
        frame_id: FrameId,
    ) -> Result<FrameRenderReceipt, InteractionError> {
        let started = Instant::now();
        let process_id = self.kernel.frame_process(frame_id)?;
        let scroll_now = self
            .frames
            .get(&frame_id)
            .map_or((0, 0), |frame| frame.known_scroll);
        let child = self
            .child_frame(frame_id, self.document, self.surface_generation, scroll_now)
            .cloned();
        let (width, height, painted, png_bytes) = if let Some(slot) = child {
            self.note_child_frame_consumed();
            (
                slot.width,
                slot.height,
                slot.non_background_pixels,
                slot.pixels.len(),
            )
        } else if self.external_presenter {
            // Legacy window path: the presenter still draws the shadow mirror
            // while the child frame is unavailable; count and announce the fallback.
            self.note_shadow_present();
            #[allow(clippy::print_stderr)]
            {
                eprintln!(
                    "ae-shell: shadow fallback present for frame {} ({})",
                    frame_id.raw(),
                    self.diagnostics_summary()
                );
            }
            let frame = self.frame_ref(frame_id)?;
            (frame.viewport_width, frame.viewport_height, 0, 0)
        } else {
            return Err(InteractionError::InvalidState(format!(
                "child frame unavailable for frame {}",
                frame_id.raw()
            )));
        };
        let mut grid = TileGrid::new(width.max(1), height.max(1))?;
        let visible = grid.tiles_covering(ContentRect {
            x: 0,
            y: 0,
            width: width.max(1),
            height: height.max(1),
        })?;
        for &coord in &visible {
            grid.mark_ready(coord)?;
        }
        let _ticket = self.schedule.begin_frame(self.clock_ns)?;
        self.clock_ns = self.clock_ns.saturating_add(8_333_333);
        let gpu_presented = maybe_present_gpu_frame(&self.surface)?;
        let render_us = elapsed_us(started);
        self.frame_times_us.push(render_us);

        let receipt = FrameRenderReceipt {
            frame_id,
            process_id,
            width,
            height,
            png_bytes,
            non_background_pixels: painted,
            display_items: 0,
            selected_fragments: 0,
            ready_tiles: visible.len(),
            gpu_presented,
            render_us,
        };
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.last_render = Some(receipt.clone());
        }
        Ok(receipt)
    }
}
