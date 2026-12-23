//! Trusted native input event sequencing and default actions.
//!
//! Spec: Pointer Events 3 §5 & §9, UI Events §5, Touch Events 2 §5,
//! WHATWG HTML §6.5 & §6.6.
//!
//! Every `RefCell<Document>` borrow is dropped before invoking [`InputEventSink`]
//! so JavaScript listeners can freely re-enter the DOM via `RuntimeDomHost`
//! without causing a `BorrowMutError`.

use std::cell::RefCell;
use std::collections::BTreeMap;

use ae_base::NodeSlot;
use ae_dom::Document;

use super::capture::PointerCaptureTable;
use super::edit::{self, TextEdit};
use super::{
    InputEventSink, NativeCompositionAction, NativeCompositionEvent, NativeKeyAction,
    NativeKeyEvent, NativePointerAction, NativePointerEvent, NativePointerType, NativeTouchEvent,
    NativeTouchPoint, NativeWheelDeltaMode, NativeWheelEvent,
};

const LINE_HEIGHT_PX: f64 = 16.0;
const PAGE_HEIGHT_PX: f64 = 600.0;

/// Converts a [`NativeWheelEvent`] delta to CSS pixels according to `deltaMode`.
#[must_use]
pub fn wheel_pixel_delta(event: &NativeWheelEvent, viewport_height: f64) -> (f64, f64) {
    let page = if viewport_height.is_finite() && viewport_height > 0.0 {
        viewport_height
    } else {
        PAGE_HEIGHT_PX
    };
    let scale = match event.delta_mode {
        NativeWheelDeltaMode::Pixel => 1.0,
        NativeWheelDeltaMode::Line => LINE_HEIGHT_PX,
        NativeWheelDeltaMode::Page => page,
    };
    (event.dx * scale, event.dy * scale)
}

/// Which per-view states one trusted input dispatch changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StateChanges {
    /// The hovered element changed.
    pub hover: bool,
    /// The focused element changed.
    pub focus: bool,
    /// Editable text or a control value was modified.
    pub edited: bool,
}

/// Summary of one dispatched trusted native input event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DispatchOutcome {
    /// Whether the event's primary action was NOT canceled via `preventDefault()`.
    pub allowed: bool,
    /// Which per-view states the dispatch changed.
    pub changes: StateChanges,
    /// Scroll delta `(dx, dy)` in CSS pixels when a `wheel` event was not prevented.
    pub scroll_delta: Option<(f64, f64)>,
    /// Element activated by a trusted click or Enter/Space key press, if allowed.
    pub activation_target: Option<NodeSlot>,
    /// Number of capture transitions (`lostpointercapture` + `gotpointercapture`).
    pub capture_transitions: usize,
}

/// Per-view trusted input state machine.
#[derive(Debug, Default)]
pub struct InputDispatcher {
    /// Active and pending pointer captures.
    pub capture: PointerCaptureTable,
    hovered: Option<NodeSlot>,
    /// Press target and its ancestors, per `(pointer id, button)` still down.
    pressed: BTreeMap<(i32, i32), Vec<NodeSlot>>,
    composing: bool,
    ime_preedit: String,
    active_touches: BTreeMap<i32, (NodeSlot, NativeTouchPoint)>,
}

impl InputDispatcher {
    /// Creates a clean dispatcher.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Currently hovered element.
    #[must_use]
    pub const fn hovered(&self) -> Option<NodeSlot> {
        self.hovered
    }

    /// Whether an IME composition is active.
    #[must_use]
    pub const fn is_composing(&self) -> bool {
        self.composing
    }

    /// Current IME preedit string.
    #[must_use]
    pub fn ime_preedit(&self) -> &str {
        &self.ime_preedit
    }

    /// Clears transient state on navigation commit or view destroy.
    pub fn reset(&mut self) {
        self.capture.clear();
        self.hovered = None;
        self.pressed.clear();
        self.composing = false;
        self.ime_preedit.clear();
        self.active_touches.clear();
    }

    /// Flushes pending pointer capture transitions before dispatching a pointer event.
    fn flush_capture(
        &mut self,
        sink: &mut dyn InputEventSink,
        event: &NativePointerEvent,
        outcome: &mut DispatchOutcome,
    ) -> Result<(), String> {
        let transition = self.capture.process_pending(event.pointer_id);
        if let Some(lost) = transition.lost {
            let _ = sink.pointer_event(lost, "lostpointercapture", event, None, true, false)?;
            outcome.capture_transitions += 1;
        }
        if let Some(got) = transition.got {
            let _ = sink.pointer_event(got, "gotpointercapture", event, None, true, false)?;
            outcome.capture_transitions += 1;
        }
        Ok(())
    }

    /// Moves hover state and fires `pointerout`/`pointerleave`/`pointerover`/`pointerenter`.
    fn update_hover(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        next: Option<NodeSlot>,
        event: &NativePointerEvent,
    ) -> Result<bool, String> {
        let prev = self.hovered;
        if prev == next {
            return Ok(false);
        }
        if let Some(old) = prev {
            let _ = sink.pointer_event(old, "pointerout", event, next, true, true)?;
            let _ = sink.pointer_event(old, "pointerleave", event, next, false, false)?;
        }
        if let Some(new) = next {
            let _ = sink.pointer_event(new, "pointerover", event, prev, true, true)?;
            let _ = sink.pointer_event(new, "pointerenter", event, prev, false, false)?;
        }
        self.hovered = next;
        if let Ok(mut document) = doc.try_borrow_mut() {
            document.set_hovered_element(next);
        }
        Ok(true)
    }

    /// Moves document focus and fires `blur`/`focusout`/`focus`/`focusin`.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn set_focus(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        next: Option<NodeSlot>,
        focus_visible: bool,
    ) -> Result<bool, String> {
        let (prev, effective) = {
            let Ok(mut document) = doc.try_borrow_mut() else {
                return Err("document is busy".to_owned());
            };
            let prev = document.focused_element();
            let effective = match next {
                Some(slot) if document.is_connected(slot).unwrap_or(false) => {
                    if document.focus_element(slot).is_ok() {
                        document.focused_element()
                    } else {
                        prev
                    }
                }
                Some(_) => prev,
                None => {
                    document.set_focused_element(None);
                    None
                }
            };
            if effective.is_some() && focus_visible {
                document.set_focus_visible(true);
            }
            (prev, effective)
        };
        if prev == effective {
            return Ok(false);
        }
        if let Some(old) = prev {
            sink.focus_event(old, "blur", false, effective)?;
            sink.focus_event(old, "focusout", true, effective)?;
        }
        if let Some(new) = effective {
            sink.focus_event(new, "focus", false, prev)?;
            sink.focus_event(new, "focusin", true, prev)?;
        }
        Ok(true)
    }

    /// Dispatches a trusted native pointer event with capture, hover, mouse
    /// compatibility events, focus transfer, and activation reporting.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn dispatch_pointer(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        hit_target: Option<NodeSlot>,
        event: &NativePointerEvent,
    ) -> Result<DispatchOutcome, String> {
        let mut outcome = DispatchOutcome {
            allowed: true,
            ..DispatchOutcome::default()
        };
        self.flush_capture(sink, event, &mut outcome)?;
        let target = self.capture.active_target(event.pointer_id).or(hit_target);
        let Some(target) = target else {
            if matches!(
                event.action,
                NativePointerAction::Move | NativePointerAction::Leave
            ) {
                outcome.changes.hover = self.update_hover(sink, doc, None, event)?;
            }
            if matches!(
                event.action,
                NativePointerAction::Up | NativePointerAction::Cancel
            ) {
                self.pressed.remove(&(event.pointer_id, event.button));
                let _ = self.capture.release_implicit(event.pointer_id);
            }
            return Ok(outcome);
        };
        let (x, y) = (event.sample.x, event.sample.y);
        // HTML §6.4.2: a mouse activates on press, touch and pen on release.
        let mouse = event.pointer_type == NativePointerType::Mouse;
        if (mouse && event.action == NativePointerAction::Down)
            || (!mouse && event.action == NativePointerAction::Up)
        {
            notify_activation(doc);
        }
        match event.action {
            NativePointerAction::Down => {
                // Recorded before any listener can move or remove the target,
                // and even when canceled: canceling suppresses compatibility
                // mouse events, not `click` (Pointer Events 3 §11).
                self.pressed
                    .insert((event.pointer_id, event.button), ancestors(doc, target));
                outcome.changes.hover = self.update_hover(sink, doc, Some(target), event)?;
                let ptr_ok = sink.pointer_event(target, "pointerdown", event, None, true, true)?;
                let mouse_ok = if event.is_primary && ptr_ok {
                    sink.mouse_event(
                        target,
                        "mousedown",
                        x,
                        y,
                        event.button,
                        event.buttons,
                        0,
                        event.modifiers,
                        None,
                        true,
                        true,
                    )?
                } else {
                    ptr_ok
                };
                outcome.allowed = ptr_ok && mouse_ok;
                if outcome.allowed {
                    outcome.changes.focus = self.set_focus(sink, doc, Some(target), false)?;
                }
            }
            NativePointerAction::Move => {
                outcome.changes.hover = self.update_hover(sink, doc, Some(target), event)?;
                let ptr_ok = sink.pointer_event(target, "pointermove", event, None, true, true)?;
                let mouse_ok = if event.is_primary {
                    sink.mouse_event(
                        target,
                        "mousemove",
                        x,
                        y,
                        -1,
                        event.buttons,
                        0,
                        event.modifiers,
                        None,
                        true,
                        true,
                    )?
                } else {
                    ptr_ok
                };
                outcome.allowed = ptr_ok && mouse_ok;
            }
            NativePointerAction::Up => {
                self.pointer_up(sink, doc, target, event, &mut outcome)?;
            }
            NativePointerAction::Cancel => {
                let _ = sink.pointer_event(target, "pointercancel", event, None, true, false)?;
                self.pressed.retain(|(id, _), _| *id != event.pointer_id);
                if let Some(lost) = self.capture.release_implicit(event.pointer_id) {
                    let _ =
                        sink.pointer_event(lost, "lostpointercapture", event, None, true, false)?;
                    outcome.capture_transitions += 1;
                }
                outcome.allowed = false;
            }
            NativePointerAction::Enter => {
                outcome.changes.hover = self.update_hover(sink, doc, Some(target), event)?;
            }
            NativePointerAction::Leave => {
                outcome.changes.hover = self.update_hover(sink, doc, None, event)?;
            }
        }
        Ok(outcome)
    }

    /// The `pointerup` tail of [`Self::dispatch_pointer`]: `pointerup`,
    /// `mouseup`, `click`/`auxclick`/`dblclick`, implicit capture release, and
    /// the activation target.
    ///
    /// Spec: UI Events §5.3 and Pointer Events 3 §11: the click target is the
    /// nearest common inclusive ancestor of the press and release targets,
    /// except that a captured pointer clicks its capture target.
    fn pointer_up(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        target: NodeSlot,
        event: &NativePointerEvent,
        outcome: &mut DispatchOutcome,
    ) -> Result<(), String> {
        let (x, y) = (event.sample.x, event.sample.y);
        let released = ancestors(doc, target);
        let captured = self.capture.active_target(event.pointer_id);
        let pressed = self.pressed.remove(&(event.pointer_id, event.button));
        let ptr_ok = sink.pointer_event(target, "pointerup", event, None, true, true)?;
        let mouse_ok = if event.is_primary {
            sink.mouse_event(
                target,
                "mouseup",
                x,
                y,
                event.button,
                event.buttons,
                0,
                event.modifiers,
                None,
                true,
                true,
            )?
        } else {
            ptr_ok
        };
        let mut click_ok = true;
        // A press in another document, or one whose whole chain has left the
        // tree, has no common ancestor and therefore no click.
        let click_target = pressed.and_then(|chain| {
            let document = doc.try_borrow().ok()?;
            let connected = |node: &NodeSlot| document.is_connected(*node).unwrap_or(false);
            match captured {
                Some(node) => Some(node).filter(connected),
                None => chain
                    .into_iter()
                    .find(|node| released.contains(node) && connected(node)),
            }
        });
        if let Some(click_target) = click_target
            && event.is_primary
            && event.click_count >= 1
        {
            let click_type = if event.button == 0 {
                "click"
            } else {
                "auxclick"
            };
            click_ok = sink.mouse_event(
                click_target,
                click_type,
                x,
                y,
                event.button,
                0,
                u32::from(event.click_count),
                event.modifiers,
                None,
                true,
                true,
            )?;
            if event.click_count == 2 && event.button == 0 {
                let _ = sink.mouse_event(
                    click_target,
                    "dblclick",
                    x,
                    y,
                    event.button,
                    0,
                    2,
                    event.modifiers,
                    None,
                    true,
                    true,
                )?;
            }
            if click_ok && event.button == 0 {
                outcome.activation_target = Some(click_target);
            }
        }
        if let Some(lost) = self.capture.release_implicit(event.pointer_id) {
            let _ = sink.pointer_event(lost, "lostpointercapture", event, None, true, false)?;
            outcome.capture_transitions += 1;
        }
        outcome.allowed = ptr_ok && mouse_ok && click_ok;
        Ok(())
    }

    /// Dispatches a trusted `wheel` event and reports scroll delta when allowed.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn dispatch_wheel(
        &mut self,
        sink: &mut dyn InputEventSink,
        target: NodeSlot,
        event: &NativeWheelEvent,
        viewport_height: f64,
    ) -> Result<DispatchOutcome, String> {
        let allowed = sink.wheel_event(target, event)?;
        let scroll_delta = if allowed && (event.dx != 0.0 || event.dy != 0.0) {
            Some(wheel_pixel_delta(event, viewport_height))
        } else {
            None
        };
        Ok(DispatchOutcome {
            allowed,
            scroll_delta,
            ..DispatchOutcome::default()
        })
    }

    /// Dispatches a trusted multi-touch event, maintaining active touch points.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn dispatch_touch(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        hit_target: NodeSlot,
        event: &NativeTouchEvent,
    ) -> Result<DispatchOutcome, String> {
        let (type_name, cancelable, remove_after) = match event.action {
            NativePointerAction::Down => {
                for &pt in &event.changed {
                    self.active_touches.insert(pt.id, (hit_target, pt));
                }
                ("touchstart", true, false)
            }
            NativePointerAction::Move => {
                for &pt in &event.changed {
                    let target = self
                        .active_touches
                        .get(&pt.id)
                        .map_or(hit_target, |(t, _)| *t);
                    self.active_touches.insert(pt.id, (target, pt));
                }
                ("touchmove", true, false)
            }
            NativePointerAction::Up => {
                notify_activation(doc);
                ("touchend", true, true)
            }
            NativePointerAction::Cancel
            | NativePointerAction::Leave
            | NativePointerAction::Enter => ("touchcancel", false, true),
        };
        let changed: Vec<(NodeSlot, NativeTouchPoint)> = event
            .changed
            .iter()
            .map(|&pt| {
                let target = self
                    .active_touches
                    .get(&pt.id)
                    .map_or(hit_target, |(t, _)| *t);
                (target, pt)
            })
            .collect();
        if remove_after {
            for &pt in &event.changed {
                self.active_touches.remove(&pt.id);
            }
        }
        let touches: Vec<(NodeSlot, NativeTouchPoint)> =
            self.active_touches.values().copied().collect();
        let target_touches: Vec<(NodeSlot, NativeTouchPoint)> = touches
            .iter()
            .copied()
            .filter(|(t, _)| *t == hit_target)
            .collect();
        let allowed = sink.touch_event(
            hit_target,
            type_name,
            super::TouchLists {
                touches: &touches,
                target_touches: &target_touches,
                changed_touches: &changed,
            },
            event.modifiers,
            cancelable,
        )?;
        Ok(DispatchOutcome {
            allowed,
            ..DispatchOutcome::default()
        })
    }

    /// Dispatches a trusted keyboard event and performs native default editing
    /// or activation behavior without evaluating JavaScript.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn dispatch_key(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        target: NodeSlot,
        event: &NativeKeyEvent,
    ) -> Result<DispatchOutcome, String> {
        let type_name = if event.action == NativeKeyAction::Down {
            "keydown"
        } else {
            "keyup"
        };
        let mut outcome = DispatchOutcome::default();
        if event.action == NativeKeyAction::Down && event.key != "Escape" {
            notify_activation(doc);
        }
        let key_ok = sink.key_event(target, type_name, event)?;
        outcome.allowed = key_ok;
        if event.action != NativeKeyAction::Down || !key_ok {
            return Ok(outcome);
        }
        let typed = !event.text.is_empty() && !event.modifiers.ctrl && !event.modifiers.meta;
        if typed && edit::accepts_text(doc, target) {
            outcome.changes.edited = apply_edit(
                sink,
                doc,
                target,
                TextEdit::Insert(&event.text),
                "insertText",
                event.is_composing,
            )?;
        } else if event.key == "Backspace" && edit::accepts_text(doc, target) {
            outcome.changes.edited = apply_edit(
                sink,
                doc,
                target,
                TextEdit::DeleteBackward,
                "deleteContentBackward",
                event.is_composing,
            )?;
        } else if event.key == "Enter" || event.key == " " {
            let click_ok = sink.mouse_event(
                target,
                "click",
                0.0,
                0.0,
                0,
                0,
                1,
                event.modifiers,
                None,
                true,
                true,
            )?;
            outcome.allowed = click_ok;
            if click_ok {
                outcome.activation_target = Some(target);
            }
        }
        Ok(outcome)
    }

    /// Dispatches a trusted IME composition step without mutating DOM
    /// attributes via JavaScript `eval`.
    ///
    /// # Errors
    /// Returns a human-readable error if the event sink fails.
    pub fn dispatch_composition(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        target: NodeSlot,
        event: &NativeCompositionEvent,
    ) -> Result<DispatchOutcome, String> {
        let mut outcome = DispatchOutcome {
            allowed: true,
            ..DispatchOutcome::default()
        };
        match event.action {
            NativeCompositionAction::Start => {
                self.composing = true;
                self.ime_preedit.clear();
                outcome.allowed = sink.composition_event(target, "compositionstart", "")?;
            }
            NativeCompositionAction::Preedit => {
                if !self.composing {
                    self.composing = true;
                    let _ = sink.composition_event(target, "compositionstart", "")?;
                }
                self.ime_preedit.clone_from(&event.text);
                outcome.allowed =
                    sink.composition_event(target, "compositionupdate", &event.text)?;
            }
            NativeCompositionAction::Commit => {
                let committed = if event.text.is_empty() {
                    std::mem::take(&mut self.ime_preedit)
                } else {
                    self.ime_preedit.clear();
                    event.text.clone()
                };
                if !committed.is_empty() && edit::accepts_text(doc, target) {
                    outcome.changes.edited = apply_edit(
                        sink,
                        doc,
                        target,
                        TextEdit::Insert(&committed),
                        "insertCompositionText",
                        true,
                    )?;
                }
                self.composing = false;
                let _ = sink.composition_event(target, "compositionend", &committed)?;
            }
            NativeCompositionAction::Cancel => {
                self.composing = false;
                self.ime_preedit.clear();
                let _ = sink.composition_event(target, "compositionend", "")?;
            }
        }
        Ok(outcome)
    }
}

/// Records the activation a person's input gives the window, before the page
/// sees the event.
///
/// Spec: WHATWG HTML §6.4.2, "activation notification".
fn notify_activation(doc: &RefCell<Document>) {
    if let Ok(mut document) = doc.try_borrow_mut() {
        document.set_user_activation(true);
    }
}

/// `target` and its ancestors along the event path, innermost first.
///
/// Spec: WHATWG DOM §2.9 "get the parent": the assigned slot, else the parent,
/// and the host above a shadow root. Only elements are kept.
#[must_use]
pub fn event_path_elements(document: &Document, target: NodeSlot) -> Vec<NodeSlot> {
    let mut chain = Vec::new();
    let mut current = Some(target);
    while let Some(node) = current {
        if document.node_type(node).ok() == Some(1) {
            chain.push(node);
        }
        current = document
            .assigned_slot_node(node)
            .ok()
            .flatten()
            .or_else(|| document.parent(node).ok().flatten())
            .or_else(|| document.shadow_host(node).ok().flatten());
    }
    chain
}

fn ancestors(doc: &RefCell<Document>, target: NodeSlot) -> Vec<NodeSlot> {
    doc.try_borrow()
        .map(|document| event_path_elements(&document, target))
        .unwrap_or_default()
}

/// Fires `beforeinput`, performs the edit at the caret, and fires `input`.
///
/// Spec: UI Events §5.5 and Input Events 2. Returns whether text changed.
fn apply_edit(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    change: TextEdit<'_>,
    input_type: &str,
    is_composing: bool,
) -> Result<bool, String> {
    let data = match change {
        TextEdit::Insert(text) => Some(text),
        TextEdit::DeleteBackward => None,
    };
    if !sink.input_event(target, "beforeinput", data, input_type, is_composing, true)? {
        return Ok(false);
    }
    let selection = sink.text_selection(target)?;
    let Ok(mut document) = doc.try_borrow_mut() else {
        return Ok(false);
    };
    let edited = edit::apply(&mut document, target, change, selection);
    drop(document);
    let Some(edited) = edited else {
        return Ok(false);
    };
    if let Some(caret) = edited.caret {
        sink.set_text_selection(target, caret)?;
    }
    // A committed composition is over by the time its `input` event fires.
    let composing = is_composing && input_type != "insertCompositionText";
    let _ = sink.input_event(target, "input", data, input_type, composing, false)?;
    Ok(true)
}
