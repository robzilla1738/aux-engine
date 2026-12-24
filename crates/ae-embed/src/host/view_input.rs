//! Host input for one view. Every event goes through the engine's input
//! dispatcher, so the page sees it trusted and can cancel its default.
//!
//! Spec: Aux Engine SPEC §21; UI Events §5; Pointer Events 3.

use ae_base::NodeSlot;
use ae_dom::{CompositionSession, EditSession};
use ae_runtime::input::{
    DispatchOutcome, InputModifiers, NativeCompositionAction, NativeCompositionEvent,
    NativeKeyAction, NativeKeyEvent, NativePointerAction, NativePointerEvent, NativePointerType,
    PointerSample, buttons_for, document_fallback_target,
};

use super::EventBus;
use super::diag::{Clock, Diagnostics, OutcomeClass};
use super::error::{HostError, InputReject};
use super::event::{EventKind, InputRecord};
use super::input::{HitTarget, InputEvent, InputReport, Modifiers, PointerButton, ShortcutAction};
use super::view::{ViewState, zero_range};

/// The mouse as a pointer, before the fields one event sets.
fn mouse(action: NativePointerAction, x: i32, y: i32) -> NativePointerEvent {
    NativePointerEvent {
        pointer_id: 1,
        pointer_type: NativePointerType::Mouse,
        action,
        button: -1,
        buttons: 0,
        click_count: 0,
        modifiers: InputModifiers::default(),
        is_primary: true,
        sample: PointerSample {
            x: f64::from(x),
            y: f64::from(y),
            pressure: 0.0,
            ..PointerSample::default()
        },
        coalesced: Vec::new(),
        predicted: Vec::new(),
    }
}

const fn modifiers_of(modifiers: Modifiers) -> InputModifiers {
    InputModifiers {
        alt: modifiers.alt,
        ctrl: modifiers.control,
        meta: modifiers.meta,
        shift: modifiers.shift,
    }
}

impl ViewState {
    /// Applies one input event.
    ///
    /// # Errors
    /// [`HostError::Input`] when the event cannot be trusted or applied.
    pub(super) fn dispatch_input(
        &mut self,
        event: InputEvent,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<InputReport, HostError> {
        if let Some(error) = self.lost_error() {
            diag.bump(OutcomeClass::Error);
            return Err(error);
        }
        let mut report = InputReport::idle();
        match event {
            InputEvent::PointerDown {
                target,
                x,
                y,
                button,
            } => self.pointer_down(target, (x, y), button, &mut report, diag)?,
            InputEvent::PointerMove { x, y } => self.pointer_move(x, y)?,
            InputEvent::PointerUp { x, y, button } => {
                self.pointer_up(x, y, button, &mut report, diag)?;
            }
            InputEvent::PointerCancel => {
                self.pointer_cancel()?;
                self.pressed_button = None;
                self.capture = false;
                self.record(bus, diag, clock, InputRecord::CaptureReleased);
            }
            InputEvent::Text { text } => report.prevented = !self.insert_text(&text)?,
            InputEvent::Key { key, modifiers } => {
                report.prevented = !self.key(&key, modifiers)?;
                if !report.prevented
                    && let Some(action) = self.match_shortcut(&key, modifiers)
                {
                    report.shortcut = Some(action.clone());
                    self.record(bus, diag, clock, InputRecord::Shortcut { action });
                }
            }
            InputEvent::ImeStart => {
                self.composition = CompositionSession::default();
                self.composition_event(NativeCompositionAction::Start, "")?;
                self.record(bus, diag, clock, InputRecord::CompositionStarted);
            }
            InputEvent::ImeUpdate { text } => {
                let marked = self.ime_update(&text, diag)?;
                report.marked_text = Some(marked.clone());
                self.record(bus, diag, clock, InputRecord::MarkedText { text: marked });
            }
            InputEvent::ImeCommit => {
                self.ime_commit()?;
                self.record(bus, diag, clock, InputRecord::CompositionCommitted);
            }
            InputEvent::ImeCancel => {
                let active = self.input.is_composing() || self.composition.has_marked_text();
                self.composition.unmark_text();
                if !active {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::NoComposition));
                }
                self.composition_event(NativeCompositionAction::Cancel, "")?;
                self.record(
                    bus,
                    diag,
                    clock,
                    InputRecord::CompositionCancelled {
                        reason: "host".to_owned(),
                    },
                );
            }
            InputEvent::Select {
                start,
                start_offset,
                end,
                end_offset,
            } => {
                self.embed
                    .with_document_mut(|document| {
                        document.set_selection(
                            start.to_slot(),
                            start_offset,
                            end.to_slot(),
                            end_offset,
                        )
                    })
                    .map_err(|error| HostError::Engine(error.to_string()))?;
            }
            InputEvent::Focus { target } => match target {
                Some(target) => self.focus_target(target)?,
                None => self.focus = None,
            },
        }
        report.capture_held = self.capture;
        Ok(report)
    }

    fn record(
        &self,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
        record: InputRecord,
    ) {
        self.emit(bus, clock.now_us(), EventKind::Input(record), diag);
    }

    /// Dispatches one pointer event at `target`.
    fn dispatch_mouse(
        &mut self,
        target: Option<NodeSlot>,
        event: &NativePointerEvent,
    ) -> Result<Option<DispatchOutcome>, HostError> {
        let Some(document) = self.embed.document_ref() else {
            return Ok(None);
        };
        let mut sink = self.embed.input_sink();
        self.input
            .dispatch_pointer(&mut sink, &document, target, event)
            .map(Some)
            .map_err(HostError::Engine)
    }

    /// The node under a viewport point, by the hit test `elementFromPoint` uses.
    fn node_at(&mut self, x: i32, y: i32) -> Result<Option<NodeSlot>, HostError> {
        self.embed
            .element_at(f64::from(x), f64::from(y))
            .map_err(|error| HostError::Engine(error.to_string()))
    }

    fn pointer_down(
        &mut self,
        target: Option<HitTarget>,
        (x, y): (i32, i32),
        button: PointerButton,
        report: &mut InputReport,
        diag: &mut Diagnostics,
    ) -> Result<(), HostError> {
        let Some(target) = target else {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::Input(InputReject::NoTarget));
        };
        if !self.surface_visible() {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::Input(InputReject::SurfaceHidden));
        }
        let mut event = mouse(NativePointerAction::Down, x, y);
        event.button = i32::from(button.dom_button());
        event.buttons = buttons_for(button.dom_button());
        event.click_count = 1;
        event.sample.pressure = 0.5;
        self.pressed = Some(target);
        self.pressed_button = Some(button);
        if let Some(outcome) = self.dispatch_mouse(Some(target.to_slot()), &event)? {
            report.prevented = !outcome.allowed;
            if outcome.allowed {
                self.focus = Some(target);
            }
        }
        Ok(())
    }

    fn pointer_move(&mut self, x: i32, y: i32) -> Result<(), HostError> {
        let over = self.node_at(x, y)?;
        let mut event = mouse(NativePointerAction::Move, x, y);
        event.buttons = self.pressed_button.map_or_else(
            || u16::from(self.capture),
            |button| buttons_for(button.dom_button()),
        );
        self.dispatch_mouse(over, &event)?;
        Ok(())
    }

    /// The release goes to what is under it, which need not be what was
    /// pressed; outside the viewport it goes to the pressed node.
    fn pointer_up(
        &mut self,
        x: i32,
        y: i32,
        button: PointerButton,
        report: &mut InputReport,
        diag: &mut Diagnostics,
    ) -> Result<(), HostError> {
        let pressed = self.pressed.take();
        self.pressed_button = None;
        let target = self
            .node_at(x, y)?
            .or_else(|| pressed.or(self.focus).map(HitTarget::to_slot));
        let Some(target) = target else {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::Input(InputReject::NoTarget));
        };
        let mut event = mouse(NativePointerAction::Up, x, y);
        event.button = i32::from(button.dom_button());
        // The dispatcher fires `auxclick` for a button that is not primary.
        event.click_count = 1;
        if let Some(outcome) = self.dispatch_mouse(Some(target), &event)? {
            report.prevented = !outcome.allowed;
        }
        Ok(())
    }

    fn pointer_cancel(&mut self) -> Result<(), HostError> {
        let target = self.pressed.take().or(self.focus).map(HitTarget::to_slot);
        self.pressed_button = None;
        self.dispatch_mouse(target, &mouse(NativePointerAction::Cancel, 0, 0))?;
        Ok(())
    }

    /// Sets focus to `target`, firing the focus events.
    fn focus_target(&mut self, target: HitTarget) -> Result<(), HostError> {
        if let Some(document) = self.embed.document_ref() {
            let mut sink = self.embed.input_sink();
            self.input
                .set_focus(&mut sink, &document, Some(target.to_slot()), false)
                .map_err(HostError::Engine)?;
        }
        self.focus = Some(target);
        Ok(())
    }

    /// Sends one key transition to the focused node, or to the body.
    fn key_transition(&mut self, event: &NativeKeyEvent) -> Result<bool, HostError> {
        let Some(document) = self.embed.document_ref() else {
            return Ok(true);
        };
        let target = self.focus.map(HitTarget::to_slot).or_else(|| {
            let document = document.try_borrow().ok()?;
            document
                .focused_element()
                .or_else(|| document_fallback_target(&document))
        });
        let Some(target) = target else {
            return Ok(true);
        };
        let mut sink = self.embed.input_sink();
        self.input
            .dispatch_key(&mut sink, &document, target, event)
            .map(|outcome| outcome.allowed)
            .map_err(HostError::Engine)
    }

    /// Presses and releases `key`; `false` when the page canceled the press.
    fn press(&mut self, key: &str, text: &str, modifiers: Modifiers) -> Result<bool, HostError> {
        let mut event = NativeKeyEvent {
            action: NativeKeyAction::Down,
            key: key.to_owned(),
            code: String::new(),
            text: text.to_owned(),
            modifiers: modifiers_of(modifiers),
            repeat: false,
            is_composing: self.input.is_composing(),
            timestamp_us: 0,
        };
        let allowed = self.key_transition(&event)?;
        event.action = NativeKeyAction::Up;
        event.text.clear();
        self.key_transition(&event)?;
        Ok(allowed)
    }

    fn key(&mut self, key: &str, modifiers: Modifiers) -> Result<bool, HostError> {
        self.press(key, "", modifiers)
    }

    /// Committed text: one character is a key press that types it, more is
    /// inserted at once.
    fn insert_text(&mut self, text: &str) -> Result<bool, HostError> {
        if self.focus.is_none() {
            return Err(HostError::Input(InputReject::NoFocus));
        }
        let mut characters = text.chars();
        match (characters.next(), characters.next()) {
            (Some(_), None) => self.press(text, text, Modifiers::none()),
            (None, _) => Ok(true),
            _ => self.composition_event(NativeCompositionAction::Commit, text),
        }
    }

    /// Advances the dispatcher's composition in the focused node.
    fn composition_event(
        &mut self,
        action: NativeCompositionAction,
        text: &str,
    ) -> Result<bool, HostError> {
        let (Some(document), Some(focus)) = (self.embed.document_ref(), self.focus) else {
            return Ok(true);
        };
        let event = NativeCompositionEvent {
            action,
            text: text.to_owned(),
            timestamp_us: 0,
        };
        let mut sink = self.embed.input_sink();
        self.input
            .dispatch_composition(&mut sink, &document, focus.to_slot(), &event)
            .map(|outcome| outcome.allowed)
            .map_err(HostError::Engine)
    }

    fn ime_update(&mut self, text: &str, diag: &mut Diagnostics) -> Result<String, HostError> {
        if self
            .composition
            .set_marked_text(text, zero_range(), None)
            .is_err()
        {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::Input(InputReject::NoComposition));
        }
        let marked = self
            .composition
            .marked_text()
            .ok()
            .flatten()
            .unwrap_or("")
            .to_owned();
        self.composition_event(NativeCompositionAction::Preedit, &marked)?;
        Ok(marked)
    }

    fn ime_commit(&mut self) -> Result<(), HostError> {
        let active = self.input.is_composing() || self.composition.has_marked_text();
        let marked = self
            .composition
            .marked_text()
            .ok()
            .flatten()
            .map(str::to_owned);
        self.composition.unmark_text();
        if !active {
            return Ok(());
        }
        if self.focus.is_none() {
            return Err(HostError::Input(InputReject::NoFocus));
        }
        let text = marked.unwrap_or_default();
        self.composition_event(NativeCompositionAction::Commit, &text)?;
        Ok(())
    }

    fn match_shortcut(&self, key: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
        let mut chord = String::new();
        if modifiers.meta {
            chord.push_str("meta+");
        }
        if modifiers.control {
            chord.push_str("ctrl+");
        }
        if modifiers.alt {
            chord.push_str("alt+");
        }
        if modifiers.shift {
            chord.push_str("shift+");
        }
        chord.push_str(&key.to_ascii_lowercase());
        self.shortcuts.get(&chord).cloned()
    }
}
