use super::{
    ActivationResult, ActivationTarget, CaretMove, ClickNavigation, ClickOutcome, DomError, DomHit,
    DomOp, DomResult, EditableOp, FocusAction, FocusTarget, FrameId, HoverOutcome,
    InteractionError, InteractiveBrowser, NodeSlot, PointerDownOutcome, PointerDownState,
    PointerStep, SelectionOp, SelectionOutcome, TextSource, ViewportRenderer,
    activation_form_navigation, broker, dom_hit_from, handle_from_slot, input_edit,
    resolve_click_navigation, slot_from_handle,
};

impl InteractiveBrowser {
    /// Hit-tests `(root_x, root_y)` across OOPIF boundaries down to the deepest
    /// frame and DOM element border box.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or layout fails.
    pub fn hit_test_point(&mut self, root_x: f32, root_y: f32) -> Result<DomHit, InteractionError> {
        if !root_x.is_finite() || !root_y.is_finite() {
            return Err(InteractionError::InvalidState(
                "hit-test coordinates are not finite".to_owned(),
            ));
        }
        // The frame tree resolves which document owns the point; the child then
        // answers with its own element, id, link and border box.
        let target = self.kernel.hit_test(root_x, root_y)?;
        let frame_id = target.frame_id;
        let request = self.submit_hit_test(frame_id, target.viewport_x, target.viewport_y)?;
        let ae_kernel::Outcome::Hit(info) = self.await_request(request)? else {
            return Err(InteractionError::InvalidState(
                "unexpected hit-test outcome".to_owned(),
            ));
        };
        let element = self.child_handle_token(frame_id, info.handle);
        let origin = self.kernel.viewport_to_root(frame_id, 0.0, 0.0)?;
        let hit = dom_hit_from(
            frame_id,
            target.process_id,
            (target.content_x, target.content_y),
            (origin.x, origin.y),
            element,
            &info,
        );
        Ok(hit)
    }

    /// Markup handed to a child: load-time subresources inlined so the child
    /// needs no filesystem or network of its own.
    pub(super) fn child_document(&self, url: &str, html: &str) -> String {
        if std::env::var_os("AE_NO_BROKER").is_some() {
            return html.to_owned();
        }
        // Large brokered documents transfer over read-only shared memory via
        // `LoadDocumentShm`, so never fall back to raw unbrokered markup (`R03`).
        broker::broker_document_with_profile(
            url,
            html,
            self.base_dir.as_deref(),
            Some(&self.scripts),
            self.subresource_cache.as_ref(),
            Some(&self.network_profile),
        )
    }

    /// Hit-tests `(root_x, root_y)`.
    ///
    /// Kept for callers that already hold a painted [`ViewportRenderer`]: the
    /// child answers the query, so the renderer's cached scene is no longer
    /// consulted here.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or hit-testing fails.
    pub fn hit_test_point_with_renderer(
        &mut self,
        _renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<DomHit, InteractionError> {
        self.hit_test_point(root_x, root_y)
    }

    /// Returns the resolved link URL at `(root_x, root_y)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing fails.
    pub fn link_at_point_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<Option<String>, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.link_for_dom_hit(&hit)
    }

    /// Resolves the hit's nearest link into a click navigation.
    fn resolved_hit_navigation(
        &self,
        hit: &DomHit,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let Some(href) = hit.href.as_deref() else {
            return Ok(None);
        };
        let frame_url = self.frame_ref(hit.frame_id)?.url.clone();
        Ok(resolve_click_navigation(&frame_url, href, None))
    }

    /// Resolves the hit's nearest link against its frame URL.
    fn link_for_dom_hit(&self, hit: &DomHit) -> Result<Option<String>, InteractionError> {
        let Some(href) = hit.href.as_deref() else {
            return Ok(None);
        };
        let frame_url = self.frame_ref(hit.frame_id)?.url.clone();
        Ok(match resolve_click_navigation(&frame_url, href, None) {
            Some(
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. },
            ) => Some(url),
            None => None,
        })
    }

    /// Returns the resolved link URL at `(root_x, root_y)` if the hit element
    /// is inside an `<a>` or `<area>` with a navigable `href` (for context menu
    /// actions such as "Open Link in New Tab" and "Copy Link Address").
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing fails.
    pub fn link_at_point(
        &mut self,
        root_x: f32,
        root_y: f32,
    ) -> Result<Option<String>, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.link_for_dom_hit(&hit)
    }

    /// Handles a genuine pointer-down event reusing a painted
    /// [`ViewportRenderer`]'s cached `HitTestScene` (zero duplicate layout).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event dispatch fails.
    pub fn pointer_down_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_down(hit, root_x, root_y, click_count)
    }

    /// Handles a genuine pointer-down event at `(root_x, root_y)` in viewport
    /// CSS coordinates: fires `mousedown`, focuses the hit element on default
    /// action, updates double/triple-click selection, and records the drag
    /// anchor for subsequent [`Self::pointer_move`] / [`Self::pointer_up`].
    ///
    /// Spec: UI Events §5.3 (`mousedown`), WHATWG HTML §6.6.3 (focusing).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event dispatch fails.
    pub fn pointer_down(
        &mut self,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_down(hit, root_x, root_y, click_count)
    }

    /// Dispatches one pointer step into the hit's child frame.
    ///
    /// The child reports both its observable DOM change and whether the event's
    /// default action may proceed; the host never consults the shadow document.
    #[allow(clippy::too_many_arguments)]
    fn child_pointer(
        &mut self,
        hit: &DomHit,
        pointer: ae_kernel::PointerKind,
        dx: f32,
        dy: f32,
        button: u8,
        click_count: u8,
        modifiers: u8,
    ) -> Result<PointerStep, InteractionError> {
        let (scroll_x, scroll_y) = self.frame_scroll(hit.frame_id)?;
        #[allow(clippy::cast_precision_loss)]
        let x = hit.frame_content_x - scroll_x as f32;
        #[allow(clippy::cast_precision_loss)]
        let y = hit.frame_content_y - scroll_y as f32;
        let request = self.submit_pointer(
            hit.frame_id,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        )?;
        match self.await_request(request)? {
            ae_kernel::Outcome::Input(input) => {
                if let Some(frame) = input.frame.as_ref() {
                    let (document, generation) = (self.document, self.surface_generation);
                    self.accept_presented(frame, document, generation);
                }
                Ok(PointerStep {
                    changed: input.changed,
                    allowed: input.allowed,
                    hover_changed: input.hover_changed,
                })
            }
            _ => Err(InteractionError::InvalidState(
                "unexpected pointer outcome".to_owned(),
            )),
        }
    }

    fn finish_pointer_down(
        &mut self,
        hit: DomHit,
        root_x: f32,
        root_y: f32,
        click_count: usize,
    ) -> Result<PointerDownOutcome, InteractionError> {
        let frame_id = hit.frame_id;
        #[allow(clippy::cast_possible_truncation)]
        let step = self.child_pointer(
            &hit,
            ae_kernel::PointerKind::Down,
            0.0,
            0.0,
            0,
            click_count.min(255) as u8,
            0,
        )?;
        let applied = step.changed;
        let before_loc = self.frame_location_href(frame_id);
        let Some(element) = hit.element else {
            self.pointer_down_state = Some(PointerDownState {
                frame_id,
                element: None,
                root_x,
                root_y,
                dragged: false,
                before_loc,
            });
            return Ok(PointerDownOutcome {
                hit,
                default_allowed: applied,
                selection_changed: false,
            });
        };
        let mut selection_changed = false;
        if step.allowed {
            let _ = self.refresh_frame_focusables(frame_id);
            if let Some(target_stop) = self.stop_id_for_slot(frame_id, element) {
                self.advance_focus_until(frame_id, target_stop)?;
            } else {
                self.apply_dom_focus(frame_id, Some(element))?;
            }
            self.set_focus_visible(false)?;
            selection_changed =
                self.apply_pointer_down_selection(frame_id, element, click_count)?;
        }
        self.pointer_down_state = Some(PointerDownState {
            frame_id,
            element: Some(element),
            root_x,
            root_y,
            dragged: false,
            before_loc,
        });
        Ok(PointerDownOutcome {
            hit,
            default_allowed: step.allowed || applied,
            selection_changed,
        })
    }

    /// Updates CSS `:hover` state, link-hover preview, and drag text selection
    /// reusing a painted [`ViewportRenderer`]'s cached `HitTestScene`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing or DOM updates fail.
    pub fn pointer_move_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_move(&hit, root_x, root_y, dragging)
    }

    /// Updates CSS `:hover` state, link-hover preview, and (when `dragging`)
    /// live text selection from the pointer-down anchor to `(root_x, root_y)`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing or DOM updates fail.
    pub fn pointer_move(
        &mut self,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_move(&hit, root_x, root_y, dragging)
    }

    fn finish_pointer_move(
        &mut self,
        hit: &DomHit,
        root_x: f32,
        root_y: f32,
        dragging: bool,
    ) -> Result<HoverOutcome, InteractionError> {
        let frame_id = hit.frame_id;
        let (dx, dy) = self
            .pointer_down_state
            .as_ref()
            .filter(|down| down.frame_id == frame_id)
            .map_or((0.0, 0.0), |down| {
                (root_x - down.root_x, root_y - down.root_y)
            });
        let step = self.child_pointer(hit, ae_kernel::PointerKind::Move, dx, dy, 0, 0, 0)?;
        let mut outcome = HoverOutcome {
            applied: step.changed,
            hover_changed: step.hover_changed,
            ..HoverOutcome::default()
        };
        if hit.element.is_some() {
            outcome.hovered_link = self.link_for_dom_hit(hit)?;
        }
        if dragging
            && let Some(mut down) = self.pointer_down_state.clone()
            && down.frame_id == frame_id
        {
            let dx = root_x - down.root_x;
            let dy = root_y - down.root_y;
            if dx * dx + dy * dy >= 16.0 {
                down.dragged = true;
                if let (Some(start), Some(target)) = (down.element, hit.element) {
                    let DomResult::Selection(report) = self.await_dom(
                        frame_id,
                        DomOp::Selection(SelectionOp::DragRange {
                            start_handle: handle_from_slot(start),
                            end_handle: handle_from_slot(target),
                        }),
                    )?
                    else {
                        return Err(InteractionError::InvalidState(
                            "unexpected drag-selection outcome".to_owned(),
                        ));
                    };
                    outcome.selection_changed = report.changed;
                }
            }
            self.pointer_down_state = Some(down);
        }
        Ok(outcome)
    }

    /// Completes a genuine pointer press reusing a painted
    /// [`ViewportRenderer`]'s cached `HitTestScene`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM dispatch, or activation fails.
    pub fn pointer_up_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
    ) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point_with_renderer(renderer, root_x, root_y)?;
        self.finish_pointer_up(hit)
    }

    /// Completes a genuine pointer press at `(root_x, root_y)`: fires `mouseup`,
    /// and when the gesture was not a text-selection drag, fires `click` and
    /// runs link/control activation unless canceled by `preventDefault()`.
    ///
    /// Spec: UI Events §5.3 (`mouseup`, `click`), WHATWG HTML §6.5.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM dispatch, or activation fails.
    pub fn pointer_up(
        &mut self,
        root_x: f32,
        root_y: f32,
    ) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        self.finish_pointer_up(hit)
    }

    fn finish_pointer_up(&mut self, hit: DomHit) -> Result<ClickOutcome, InteractionError> {
        let down = self.pointer_down_state.take();
        let dragging = down.as_ref().is_some_and(|d| d.dragged);
        // The child completes the gesture (mouseup, and click unless a text
        // drag was in progress) even when the host cannot name a child handle.
        let step = self.child_pointer(
            &hit,
            ae_kernel::PointerKind::Up,
            0.0,
            0.0,
            0,
            u8::from(!dragging),
            0,
        )?;
        let applied = step.changed;
        let target_element = hit
            .element
            .or_else(|| down.as_ref().and_then(|d| d.element));
        let Some(element) = target_element else {
            return Ok(ClickOutcome {
                navigation: self.resolved_hit_navigation(&hit)?,
                hit,
                activated: applied,
                applied,
            });
        };
        let frame_id = hit.frame_id;
        let has_drag_selection = dragging && self.child_state(frame_id)?.has_selected_text;
        if has_drag_selection {
            return Ok(ClickOutcome {
                hit,
                navigation: None,
                activated: false,
                applied,
            });
        }

        let before_loc = down
            .and_then(|d| d.before_loc)
            .or_else(|| self.frame_location_href(frame_id));
        let activated = step.allowed;
        let mut navigation = if activated {
            self.activation_target(frame_id, element)?
        } else {
            None
        };
        if navigation.is_none() {
            navigation = self.take_pending_location_navigation(frame_id);
        }
        if navigation.is_none() {
            navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
        }
        Ok(ClickOutcome {
            hit,
            navigation,
            activated,
            applied,
        })
    }

    fn apply_pointer_down_selection(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
        click_count: usize,
    ) -> Result<bool, InteractionError> {
        let state = self.child_state(frame_id)?;
        let focused = state.focused_handle.and_then(slot_from_handle);
        if focused == Some(element) && state.focused_is_text_entry {
            let value = self.read_child_text(frame_id, TextSource::FocusedValue)?;
            let edit = self.control_edits.entry((frame_id, element)).or_default();
            edit.sync_with_dom(&value);
            if click_count >= 2 {
                edit.select_all();
                return Ok(true);
            }
            return Ok(edit.clear_selection());
        }
        let op = if click_count >= 2 {
            SelectionOp::SelectElementText {
                handle: handle_from_slot(element),
            }
        } else {
            SelectionOp::Clear
        };
        let DomResult::Selection(report) = self.await_dom(frame_id, DomOp::Selection(op))? else {
            return Err(InteractionError::InvalidState(
                "unexpected pointer-selection outcome".to_owned(),
            ));
        };
        Ok(report.changed)
    }

    /// Clicks at `(root_x, root_y)` in viewport coordinates: dispatches trusted
    /// `mousedown`, `mouseup`, and `click` events at the hit element, focuses
    /// it on the mouse-down default action, and runs the click activation
    /// behavior (following a link, toggling a checkbox or radio) unless a
    /// listener canceled the event.
    ///
    /// Spec: WHATWG HTML §6.5 (activation behavior), UI Events §3.2/§5.3, and
    /// WHATWG DOM §2.9. The returned [`ClickOutcome::navigation`] is the URL a
    /// link activation requests, resolved against the frame's URL; the caller
    /// decides whether to fetch it (see [`Self::navigate_to_url`]). Form
    /// submission, `javascript:` URLs, and same-document fragment scrolling
    /// are not activated here and are reported as no navigation.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if hit-testing, DOM focus, or event
    /// dispatch fails (including a throwing listener).
    pub fn click_at(&mut self, root_x: f32, root_y: f32) -> Result<ClickOutcome, InteractionError> {
        let hit = self.hit_test_point(root_x, root_y)?;
        let down = self.child_pointer(&hit, ae_kernel::PointerKind::Down, 0.0, 0.0, 0, 1, 0)?;
        let Some(element) = hit.element else {
            let step = self.child_pointer(&hit, ae_kernel::PointerKind::Up, 0.0, 0.0, 0, 1, 0)?;
            return Ok(ClickOutcome {
                hit: hit.clone(),
                navigation: self.resolved_hit_navigation(&hit)?,
                activated: step.changed,
                applied: step.changed,
            });
        };
        let frame_id = hit.frame_id;
        let before_loc = self.frame_location_href(frame_id);
        if down.allowed {
            let _ = self.refresh_frame_focusables(frame_id);
            if let Some(target_stop) = self.stop_id_for_slot(frame_id, element) {
                self.advance_focus_until(frame_id, target_stop)?;
            } else {
                self.apply_dom_focus(frame_id, Some(element))?;
            }
            self.set_focus_visible(false)?;
        }
        let up = self.child_pointer(&hit, ae_kernel::PointerKind::Up, 0.0, 0.0, 0, 1, 0)?;
        let applied = up.changed;
        let activated = up.allowed;
        let mut navigation = if activated {
            self.activation_target(frame_id, element)?
        } else {
            None
        };
        if navigation.is_none() {
            navigation = self.take_pending_location_navigation(frame_id);
        }
        if navigation.is_none() {
            navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
        }
        Ok(ClickOutcome {
            hit,
            navigation,
            activated,
            applied,
        })
    }

    /// The frame's stored viewport scroll offset in CSS pixels, read from the
    /// child document that owns the viewport.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the frame is unknown or the child
    /// query fails.
    pub fn frame_scroll(&mut self, frame_id: FrameId) -> Result<(i32, i32), InteractionError> {
        let state = self.child_state(frame_id)?;
        Ok((state.scroll_x, state.scroll_y))
    }

    /// Runs the activation behavior for a completed click at `element` and
    /// returns the navigation it requests, if any.
    ///
    /// Spec: WHATWG HTML §6.5 (activation behavior), §4.5.1 (`a`/`area` with an
    /// `href`), §4.10.22.2 (`implicit submission`), §4.10.22.3 (the form
    /// submission algorithm), and §4.10.5.1.4 (checkbox/radio checkedness
    /// toggling). A submit button wins over an enclosing link, which is the
    /// order the activation behavior list runs.
    fn activation_target(
        &mut self,
        frame_id: FrameId,
        element: NodeSlot,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let DomResult::Activation(result) = self.await_dom(
            frame_id,
            DomOp::Activate(ActivationTarget::Handle(handle_from_slot(element))),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected activation outcome".to_owned(),
            ));
        };
        let frame_url = self.frame_ref(frame_id)?.url.clone();
        match result {
            ActivationResult::None | ActivationResult::Toggled => Ok(None),
            ActivationResult::Link { href, target } => Ok(resolve_click_navigation(
                &frame_url,
                &href,
                target.as_deref(),
            )),
            ActivationResult::Form {
                action,
                method,
                encoding,
                body,
            } => Ok(Some(activation_form_navigation(
                action, method, encoding, body,
            )?)),
        }
    }

    /// Activates the currently focused element with `Enter` (`is_enter == true`)
    /// or `Space` (`is_enter == false`):
    /// - `Enter` on `<a href>`, `<button>`, or `<input type="submit|button">`
    ///   dispatches trusted `click` (respecting `preventDefault()`) and follows
    ///   any link/form navigation.
    /// - `Enter` inside `<textarea>` inserts a newline.
    /// - `Enter` inside a form text field runs implicit form submission.
    /// - `Space` on `<button>` or `<input type="checkbox|radio|submit|button">`
    ///   dispatches trusted `click` and runs activation (toggling checkedness).
    ///
    /// Spec: WHATWG HTML §6.5, §4.10.22.2, UI Events §5.6.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM inspection or event dispatch fails.
    pub fn activate_focused_with_key(
        &mut self,
        is_enter: bool,
    ) -> Result<Option<ClickNavigation>, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let state = self.child_state(frame_id)?;
        let Some(slot) = state.focused_handle.and_then(slot_from_handle) else {
            return Ok(None);
        };
        let tag = state.focused_tag;
        let input_type = if state.focused_input_type.is_empty() {
            "text".to_owned()
        } else {
            state.focused_input_type
        };
        let has_link = state.focused_has_link;
        if is_enter && tag == "textarea" {
            let _ = self.type_into_focused("\n")?;
            return Ok(None);
        }
        let (name, code) = if is_enter {
            ("Enter", "Enter")
        } else {
            (" ", "Space")
        };
        let request =
            self.submit_key(frame_id, ae_kernel::KeyKind::Down, name, code, "", 0, false)?;
        let allowed = match self.await_request(request)? {
            ae_kernel::Outcome::Input(input) => {
                if let Some(frame) = input.frame.as_ref() {
                    let (document, generation) = (self.document, self.surface_generation);
                    self.accept_presented(frame, document, generation);
                }
                input.allowed
            }
            _ => {
                return Err(InteractionError::InvalidState(
                    "unexpected key outcome".to_owned(),
                ));
            }
        };
        let clickable = if is_enter {
            has_link
                || tag == "button"
                || (tag == "input" && matches!(input_type.as_str(), "submit" | "button" | "reset"))
        } else {
            tag == "button"
                || (tag == "input"
                    && matches!(
                        input_type.as_str(),
                        "checkbox" | "radio" | "submit" | "button" | "reset"
                    ))
        };
        if clickable {
            let before_loc = self.frame_location_href(frame_id);
            let activated = allowed;
            let mut navigation = if activated {
                self.activation_target(frame_id, slot)?
            } else {
                None
            };
            if navigation.is_none() {
                navigation = self.script_location_navigation(frame_id, before_loc.as_deref())?;
            }
            return Ok(navigation);
        }
        if is_enter {
            return self.submit_focused_form().or(Ok(None));
        }
        Ok(None)
    }

    /// Whether the currently focused DOM element is an `<input type="password">`.
    #[must_use]
    pub fn is_focused_secure_field(&mut self) -> bool {
        let focused = self.kernel.focused();
        self.child_state(focused.frame_id)
            .is_ok_and(|state| state.focused_is_password)
    }

    /// Whether the currently focused DOM element accepts typed text input.
    #[must_use]
    pub fn is_focused_text_entry(&mut self) -> bool {
        let focused = self.kernel.focused();
        self.child_state(focused.frame_id)
            .is_ok_and(|state| state.focused_is_text_entry || state.focused_is_editable)
    }

    /// Whether the currently focused control has an active marked-text (IME) range.
    #[must_use]
    pub fn has_marked_text(&mut self) -> bool {
        let focused = self.kernel.focused();
        let Ok(state) = self.child_state(focused.frame_id) else {
            return false;
        };
        let Some(slot) = state.focused_handle.and_then(slot_from_handle) else {
            return false;
        };
        self.control_edits
            .get(&(focused.frame_id, slot))
            .is_some_and(input_edit::ControlEditSession::has_marked_text)
    }

    /// Returns the `id` attribute of the currently focused DOM element, if any.
    ///
    /// Queried from the child that owns the document, so it reflects focus
    /// changes made in the page itself.
    #[must_use]
    pub fn focused_element_id(&mut self) -> Option<String> {
        self.focused_dom_id().ok().flatten()
    }

    /// Runs the implicit submission algorithm for the focused field
    /// (`Enter` in a text control) and returns the navigation it requests.
    ///
    /// Spec: WHATWG HTML §4.10.22.2. The default button is the first submit
    /// button owned by the form; a form without one submits the form itself.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no control is focused or the DOM read
    /// fails.
    pub fn submit_focused_form(&mut self) -> Result<Option<ClickNavigation>, InteractionError> {
        let focused = self.kernel.focused();
        let DomResult::Activation(result) = self.await_dom(
            focused.frame_id,
            DomOp::Activate(ActivationTarget::FocusedForm),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected form-submission outcome".to_owned(),
            ));
        };
        match result {
            ActivationResult::Form {
                action,
                method,
                encoding,
                body,
            } => Ok(Some(activation_form_navigation(
                action, method, encoding, body,
            )?)),
            ActivationResult::None | ActivationResult::Toggled | ActivationResult::Link { .. } => {
                Ok(None)
            }
        }
    }

    /// Advances `Tab` focus to the next stop across root and cross-site child frames.
    ///
    /// Refreshes focusable elements before stepping so dynamically added,
    /// hidden, or disabled elements follow WHATWG HTML §6.6.3 sequential
    /// navigation order. Tab is a keyboard interaction, so the new focus
    /// matches `:focus-visible` (Selectors 4 §8.2).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn tab_next(&mut self) -> Result<(FocusTarget, Option<String>), InteractionError> {
        self.refresh_all_focusables()?;
        let target = self.kernel.focus_next()?;
        let focused_id = self.sync_dom_focus_to_target(target)?;
        self.set_focus_visible(true)?;
        Ok((target, focused_id))
    }

    /// Records whether the current focus should match `:focus-visible`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the focused frame has no live document.
    pub fn set_focus_visible(&mut self, visible: bool) -> Result<(), InteractionError> {
        // The flag belongs to the document that owns the focused element, which
        // for a cross-process `Tab` stop is the child frame, not the root.
        let focused = self.kernel.focused();
        let DomResult::Focus { .. } = self.await_dom(
            focused.frame_id,
            DomOp::Focus(FocusAction::SetVisible(visible)),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected focus-visible outcome".to_owned(),
            ));
        };
        Ok(())
    }

    /// Moves `Shift+Tab` focus to the previous stop across root and child frames.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn tab_prev(&mut self) -> Result<(FocusTarget, Option<String>), InteractionError> {
        self.refresh_all_focusables()?;
        let target = self.kernel.focus_prev()?;
        let focused_id = self.sync_dom_focus_to_target(target)?;
        self.set_focus_visible(true)?;
        Ok((target, focused_id))
    }

    fn refresh_all_focusables(&mut self) -> Result<(), InteractionError> {
        let frame_ids: Vec<FrameId> = self.frames.keys().copied().collect();
        for frame_id in frame_ids {
            self.refresh_frame_focusables(frame_id)?;
        }
        Ok(())
    }

    pub(super) fn refresh_frame_focusables(
        &mut self,
        frame_id: FrameId,
    ) -> Result<(), InteractionError> {
        let request = self.submit_focusables(frame_id)?;
        let ae_kernel::Outcome::Focusables(new_map) = self.await_request(request)? else {
            return Err(InteractionError::InvalidState(
                "unexpected focusables outcome".to_owned(),
            ));
        };
        let changed = self.frame_ref(frame_id)?.focus_map != new_map;
        if !changed {
            return Ok(());
        }
        let stops: Vec<u32> = new_map.iter().map(|stop| stop.id).collect();
        let current_focused = self
            .child_state(frame_id)?
            .focused_handle
            .and_then(slot_from_handle);
        self.frame_mut(frame_id)?.focus_map = new_map;
        self.kernel.set_focusables(frame_id, &stops)?;
        if let Some(slot) = current_focused
            && let Some(local_id) = self.stop_id_for_slot(frame_id, slot)
        {
            let _ = self.advance_focus_until(frame_id, local_id);
        }
        Ok(())
    }

    /// The local stop id whose element is `slot`.
    pub(super) fn stop_id_for_slot(&self, frame_id: FrameId, slot: NodeSlot) -> Option<u32> {
        let frame = self.frame_ref(frame_id).ok()?;
        frame
            .focus_map
            .iter()
            .find_map(|stop| (slot_from_handle(stop.handle) == Some(slot)).then_some(stop.id))
    }

    /// Types `text` into the currently focused form control (`<input>`/`<textarea>`)
    /// or `contenteditable` element, honoring caret position and active selection,
    /// and re-compositing the owning frame.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no editable element is focused or paint fails.
    pub fn type_into_focused(&mut self, text: &str) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let control_info = self.focused_text_control_info(frame_id)?;
        if let Some((slot, dom_value, is_password)) = control_info {
            let next_value = {
                let edit = self.control_edits.entry((frame_id, slot)).or_default();
                edit.sync_with_dom(&dom_value);
                edit.insert_text(text).to_owned()
            };
            self.write_control_value(frame_id, slot, &next_value, is_password)?;
            self.push_control_value(frame_id, &next_value);
            let _ = self.composite_frame(frame_id)?;
            return Ok(next_value);
        }
        let DomResult::Text {
            text: resulting_value,
        } = self.await_dom(
            frame_id,
            DomOp::Editable(EditableOp::InsertText(text.to_owned())),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected editable outcome".to_owned(),
            ));
        };
        let _ = self.composite_frame(frame_id)?;
        Ok(resulting_value)
    }

    /// Deletes the active selection or one character before the caret in the
    /// focused control and returns the resulting value or element text.
    ///
    /// Spec: WHATWG HTML §4.10.5.5 (`input` value sanitization runs on each
    /// edit) and §6.6.5 (Backspace deletes backward in an editing host).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no editable element is focused or
    /// paint fails.
    pub fn backspace_in_focused(&mut self) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        if let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? {
            let next_value = {
                let edit = self.control_edits.entry((frame_id, slot)).or_default();
                edit.sync_with_dom(&dom_value);
                edit.backspace().to_owned()
            };
            self.write_control_value(frame_id, slot, &next_value, is_password)?;
            self.push_control_value(frame_id, &next_value);
            let _ = self.composite_frame(frame_id)?;
            return Ok(next_value);
        }
        let DomResult::Text { text: resulting } =
            self.await_dom(frame_id, DomOp::Editable(EditableOp::Backspace))?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected editable outcome".to_owned(),
            ));
        };
        let _ = self.composite_frame(frame_id)?;
        Ok(resulting)
    }

    /// Deletes the active selection or one character after the caret (`ForwardDelete`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when no editable control is focused.
    pub fn delete_forward_in_focused(&mut self) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.delete_forward().to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Moves the caret inside the currently focused text control, optionally
    /// extending selection (`Shift`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when reading the focused control fails.
    pub fn move_caret_in_focused(
        &mut self,
        dir: CaretMove,
        extend: bool,
    ) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, _)) = self.focused_text_control_info(frame_id)? else {
            return Ok(false);
        };
        let edit = self.control_edits.entry((frame_id, slot)).or_default();
        edit.sync_with_dom(&dom_value);
        edit.move_caret(dir, extend);
        let range = edit.selection_range().unwrap_or_else(|| {
            let end = edit.text().chars().count();
            (end, end)
        });
        self.push_control_selection(frame_id, range.0, range.1);
        Ok(true)
    }

    /// Updates or begins marked-text (IME) composition inside the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no text control is focused or DOM write fails.
    pub fn ime_preedit_in_focused(
        &mut self,
        marked: &str,
        selection_utf16: (u32, u32),
    ) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.set_marked_text(marked, selection_utf16).to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        let _ = self.submit_ime(frame_id, ae_kernel::ImeKind::Preedit, marked);
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Commits marked-text (IME) composition inside the focused control.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if no text control is focused or DOM write fails.
    pub fn ime_commit_in_focused(
        &mut self,
        committed: Option<&str>,
    ) -> Result<String, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Err(InteractionError::Dom(DomError::InvalidState));
        };
        let next_value = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            edit.commit_marked_text(committed).to_owned()
        };
        self.write_control_value(frame_id, slot, &next_value, is_password)?;
        let _ = self.submit_ime(
            frame_id,
            ae_kernel::ImeKind::Commit,
            committed.unwrap_or(""),
        );
        self.push_control_value(frame_id, &next_value);
        let _ = self.composite_frame(frame_id)?;
        Ok(next_value)
    }

    /// Cancels active marked-text (IME) composition inside the focused control,
    /// removing uncommitted text while preserving focus.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM write fails.
    pub fn ime_cancel_in_focused(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        let frame_id = focused.frame_id;
        let Some((slot, dom_value, is_password)) = self.focused_text_control_info(frame_id)? else {
            return Ok(false);
        };
        let cancelled = {
            let edit = self.control_edits.entry((frame_id, slot)).or_default();
            edit.sync_with_dom(&dom_value);
            if !edit.cancel_marked_text() {
                return Ok(false);
            }
            edit.text().to_owned()
        };
        self.write_control_value(frame_id, slot, &cancelled, is_password)?;
        let _ = self.submit_ime(frame_id, ae_kernel::ImeKind::Cancel, "");
        self.push_control_value(frame_id, &cancelled);
        let _ = self.composite_frame(frame_id)?;
        Ok(true)
    }

    /// Selects all text in the focused text control, or selects all visible
    /// text in the root document when no text control is focused (`Cmd+A`).
    ///
    /// # Errors
    /// Returns [`InteractionError`] if DOM selection fails.
    pub fn select_all_in_root(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, dom_value, _)) = self.focused_text_control_info(focused.frame_id)? {
            let edit = self
                .control_edits
                .entry((focused.frame_id, slot))
                .or_default();
            edit.sync_with_dom(&dom_value);
            edit.select_all();
            let end = edit.text().chars().count();
            self.push_control_selection(focused.frame_id, 0, end);
            return Ok(true);
        }
        let root = self.root_frame();
        let DomResult::Selection(report) =
            self.await_dom(root, DomOp::Selection(SelectionOp::SelectAllText))?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected select-all outcome".to_owned(),
            ));
        };
        Ok(report.changed)
    }

    /// Clears any active selection in the focused control or root document.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the document borrow fails.
    pub fn clear_active_selection(&mut self) -> Result<bool, InteractionError> {
        let focused = self.kernel.focused();
        if let Some((slot, _, _)) = self.focused_text_control_info(focused.frame_id)?
            && let Some(edit) = self.control_edits.get_mut(&(focused.frame_id, slot))
            && edit.clear_selection()
        {
            return Ok(true);
        }
        let root = self.root_frame();
        let DomResult::Selection(report) =
            self.await_dom(root, DomOp::Selection(SelectionOp::Clear))?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected clear-selection outcome".to_owned(),
            ));
        };
        Ok(report.changed)
    }

    pub(super) fn focused_text_control_info(
        &mut self,
        frame_id: FrameId,
    ) -> Result<Option<(NodeSlot, String, bool)>, InteractionError> {
        let state = self.child_state(frame_id)?;
        let Some(slot) = state.focused_handle.and_then(slot_from_handle) else {
            return Ok(None);
        };
        if !state.focused_is_text_entry {
            return Ok(None);
        }
        let value = self.read_child_text(frame_id, TextSource::FocusedValue)?;
        Ok(Some((slot, value, state.focused_is_password)))
    }

    pub(super) fn write_control_value(
        &mut self,
        frame_id: FrameId,
        slot: NodeSlot,
        value: &str,
        is_password: bool,
    ) -> Result<(), InteractionError> {
        let DomResult::Ack { .. } = self.await_dom(
            frame_id,
            DomOp::ControlWrite {
                handle: Some(handle_from_slot(slot)),
                value: value.to_owned(),
                reflect_attribute: !is_password,
            },
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected control-write outcome".to_owned(),
            ));
        };
        Ok(())
    }

    /// Pushes an authoritative control value into the child's focused input.
    ///
    /// The host edit session mirrors the value into the child's realm so page
    /// `input` listeners and the child's caret see the edit.
    pub(super) fn push_control_value(&mut self, frame_id: FrameId, value: &str) {
        let script = format!(
            "(function(){{var e=document.activeElement;if(!e||typeof e.value!=='string')return '';\
             e.value={value:?};\
             if(e.setSelectionRange&&typeof e.selectionStart==='number'){{e.setSelectionRange(e.value.length,e.value.length);}}\
             e.dispatchEvent(new Event('input',{{bubbles:true}}));return e.value;}})()"
        );
        let _ = self.evaluate_child(frame_id, &script);
    }

    /// Pushes a caret or selection range into the child's focused control.
    fn push_control_selection(&mut self, frame_id: FrameId, start: usize, end: usize) {
        let script = format!(
            "(function(){{var e=document.activeElement;\
             if(e&&e.setSelectionRange&&typeof e.selectionStart==='number')e.setSelectionRange({start},{end});}})()"
        );
        let _ = self.evaluate_child(frame_id, &script);
    }

    /// Moves focus to the next stop (`Tab`) and returns the focused id.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if focus traversal or DOM focus sync fails.
    pub fn focus_next(&mut self) -> Result<Option<String>, InteractionError> {
        let (_, focused_id) = self.tab_next()?;
        Ok(focused_id)
    }

    /// Selects `[start_utf16, end_utf16)` inside `#element_id`'s text node in
    /// `frame_id`, copies it to the document clipboard, and re-composites so
    /// selection highlight fragments are recorded.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if `#element_id` has no text node or range
    /// bounds are invalid.
    pub fn select_and_copy_text(
        &mut self,
        frame_id: FrameId,
        element_id: &str,
        start_utf16: u32,
        end_utf16: u32,
    ) -> Result<SelectionOutcome, InteractionError> {
        let DomResult::Selection(report) = self.await_dom(
            frame_id,
            DomOp::Selection(SelectionOp::SelectTextById {
                element_id: element_id.to_owned(),
                start: start_utf16,
                end: end_utf16,
            }),
        )?
        else {
            return Err(InteractionError::InvalidState(
                "unexpected selection outcome".to_owned(),
            ));
        };
        Ok(SelectionOutcome {
            frame_id,
            selected_text: report.selected_text,
            copied_text: report.copied_text,
            highlighted_fragments: usize::from(report.highlighted_fragments),
        })
    }

    /// Scrolls the innermost nested `overflow: auto | scroll` container under
    /// `(root_x, root_y)` (using `renderer`'s cached paint-order `HitTestScene`),
    /// chaining to the root viewport scroll when the container is absent or
    /// already at its scroll boundary (CSS Overflow 3 §3, CSS Overscroll Behavior).
    ///
    /// Returns `Ok(true)` when a nested element or root viewport scroll offset
    /// changed.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if coordinates are non-finite or DOM scroll fails.
    pub fn scroll_at_with_renderer(
        &mut self,
        renderer: &ViewportRenderer,
        root_x: f32,
        root_y: f32,
        dx: f32,
        dy: f32,
    ) -> Result<bool, InteractionError> {
        if let Ok(Some(container)) = renderer.scroll_container_at_viewport_point(root_x, root_y) {
            let root = self.root_frame();
            let consumed = {
                let frame = self.frame_mut(root)?;
                frame.view.embed_mut().with_document_mut(|document| {
                    let (cur_x, cur_y) = document.element_scroll_offset(container.dom_node);
                    let next_x = (cur_x + dx).clamp(0.0, container.max_scroll_x.max(0.0));
                    let next_y = (cur_y + dy).clamp(0.0, container.max_scroll_y.max(0.0));
                    if (next_x - cur_x).abs() > 0.25 || (next_y - cur_y).abs() > 0.25 {
                        document.set_element_scroll_offset(container.dom_node, next_x, next_y);
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                })?
            };
            if consumed {
                return Ok(true);
            }
        }
        let _ = self.scroll_at(root_x, root_y, dx, dy)?;
        Ok(true)
    }

    /// Scrolls the frame under `(root_x, root_y)` by `(dx, dy)` CSS pixels.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if the scroll coordinates are non-finite.
    pub fn scroll_at(
        &mut self,
        root_x: f32,
        root_y: f32,
        dx: f32,
        dy: f32,
    ) -> Result<FrameId, InteractionError> {
        let hit = self.kernel.scroll_frame_at(root_x, root_y, dx, dy)?;
        let frame_id = hit.frame_id;
        let (cur_x, cur_y) = self.frame_scroll(frame_id)?;
        #[allow(clippy::cast_possible_truncation)]
        let (delta_x, delta_y) = (dx as i32, dy as i32);
        // A negative offset is outside the scrollable region (CSS Overflow 3
        // §3); the paint clamps the upper bound to the content.
        let next_x = cur_x.saturating_add(delta_x).max(0);
        let next_y = cur_y.saturating_add(delta_y).max(0);
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            frame.known_scroll = (next_x, next_y);
            let _ = frame.view.embed_mut().with_document_mut(|document| {
                document.set_scroll_offset(next_x, next_y);
                Ok(())
            });
        }
        let request = self.submit_scroll(frame_id, (next_x, next_y))?;
        if let ae_kernel::Outcome::Scroll(outcome) = self.await_request(request)? {
            let (document, generation) = (self.document, self.surface_generation);
            self.accept_presented(&outcome, document, generation);
        }
        #[allow(clippy::cast_precision_loss)]
        self.kernel
            .set_scroll(frame_id, next_x as f32, next_y as f32)?;
        Ok(frame_id)
    }

    /// Sets the root frame's viewport scroll offset directly.
    ///
    /// A scrollbar jump is an absolute position, not a wheel delta; negative
    /// values clamp to zero here and the paint clamps the upper bound to the
    /// scrollable extent.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the root frame has no live document
    /// or re-compositing fails.
    pub fn scroll_to(&mut self, x: i32, y: i32) -> Result<(), InteractionError> {
        self.sync_root_scroll(x, y)?;
        let root = self.root_frame();
        let _ = self.composite_frame(root)?;
        Ok(())
    }

    /// Synchronizes the root document and kernel scroll offsets without
    /// triggering a full composite pass (used when clamping to painted extent).
    ///
    /// # Errors
    /// Returns [`InteractionError`] when the root frame is unknown or has no
    /// live document.
    pub fn sync_root_scroll(&mut self, x: i32, y: i32) -> Result<(), InteractionError> {
        let root = self.root_frame();
        let (cx, cy) = (x.max(0), y.max(0));
        {
            let frame = self.frame_mut(root)?;
            frame.known_scroll = (cx, cy);
            let _ = frame.view.embed_mut().with_document_mut(|document| {
                document.set_scroll_offset(cx, cy);
                Ok(())
            });
        }
        let request = self.submit_scroll(root, (cx, cy))?;
        if let ae_kernel::Outcome::Scroll(outcome) = self.await_request(request)? {
            let (document, generation) = (self.document, self.surface_generation);
            self.accept_presented(&outcome, document, generation);
        }
        #[allow(clippy::cast_precision_loss)]
        self.kernel.set_scroll(root, cx as f32, cy as f32)?;
        Ok(())
    }

    /// Clears the cached external stylesheets used for styled hit-testing.
    pub const fn clear_stylesheet_cache(&self) {}
}
