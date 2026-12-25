//! Keys and IME composition: the events a person's typing fires and the default
//! actions a page can cancel.
//!
//! Spec: UI Events §5 (keyboard) and §5.6 (legacy `keypress`), Input Events 2,
//! WHATWG HTML §6.5 (activation behaviour).

use std::cell::RefCell;

use ae_base::NodeSlot;
use ae_dom::Document;

use super::dispatch::{DispatchOutcome, InputDispatcher, notify_activation};
use super::edit::{self, Editable, TextEdit};
use super::{
    InputEventSink, InputModifiers, NativeCompositionAction, NativeCompositionEvent,
    NativeKeyAction, NativeKeyEvent, TextSelection,
};

/// The text a composition has put into its target and not yet committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MarkedRange {
    target: NodeSlot,
    /// The caret just after the marked text, and its length, in UTF-16 units.
    end: u32,
    length: u32,
}

/// One edit and the `beforeinput`/`input` pair that reports it.
#[derive(Debug, Clone, Copy)]
struct Edit<'a> {
    change: TextEdit<'a>,
    input_type: &'static str,
    /// `InputEvent.data`.
    data: Option<&'a str>,
}

impl<'a> Edit<'a> {
    const fn insert(text: &'a str, input_type: &'static str) -> Self {
        Self {
            change: TextEdit::Insert(text),
            input_type,
            data: Some(text),
        }
    }

    const fn delete(change: TextEdit<'a>, input_type: &'static str) -> Self {
        Self {
            change,
            input_type,
            data: None,
        }
    }
}

impl InputDispatcher {
    /// Dispatches a trusted key transition: `keydown`, `keypress` for a key
    /// that types, and the default action of a key nothing canceled, or
    /// `keyup`.
    ///
    /// An event with text and no `key` is the `DevTools` `char` event: it types
    /// without a `keydown`.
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
        let mut outcome = DispatchOutcome {
            allowed: true,
            ..DispatchOutcome::default()
        };
        if event.action == NativeKeyAction::Up {
            outcome.allowed = sink.key_event(target, "keyup", event)?;
            let armed = self.space_down.take_if(|down| *down == target).is_some();
            if armed && event.key == " " && outcome.allowed {
                click_by_key(sink, doc, target, event, &mut outcome)?;
            }
            return Ok(outcome);
        }
        if event.key != "Escape" {
            notify_activation(doc);
        }
        if !event.key.is_empty() {
            outcome.allowed = sink.key_event(target, "keydown", event)?;
        }
        let command = event.modifiers.ctrl || event.modifiers.meta;
        let types = !command && (!event.text.is_empty() || event.key == "Enter");
        if outcome.allowed && types {
            outcome.allowed = sink.key_event(target, "keypress", event)?;
        }
        if !outcome.allowed {
            return Ok(outcome);
        }
        if command && !event.modifiers.alt {
            command_default(sink, doc, target, event, &mut outcome)?;
        } else {
            self.key_default(sink, doc, target, event, &mut outcome)?;
        }
        Ok(outcome)
    }

    /// What a key with no command modifier does.
    fn key_default(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        target: NodeSlot,
        event: &NativeKeyEvent,
        outcome: &mut DispatchOutcome,
    ) -> Result<(), String> {
        let kind = edit::editable_kind(doc, target);
        let edit = match (event.key.as_str(), kind) {
            ("Backspace", Some(_)) => {
                Edit::delete(TextEdit::DeleteBackward, "deleteContentBackward")
            }
            ("Delete", Some(_)) => Edit::delete(TextEdit::DeleteForward, "deleteContentForward"),
            ("Enter", Some(Editable::TextArea { .. } | Editable::Content)) => Edit {
                change: TextEdit::Insert("\n"),
                input_type: "insertLineBreak",
                data: None,
            },
            ("ArrowLeft" | "ArrowRight" | "Home" | "End", Some(kind)) if kind.is_control() => {
                return move_caret(sink, doc, target, event);
            }
            // `Space` presses a control when it is released.
            (" ", None) => {
                self.space_down = Some(target);
                return Ok(());
            }
            ("Enter", None) => return click_by_key(sink, doc, target, event, outcome),
            ("Enter", Some(_)) => return Ok(()),
            (_, Some(_)) if !event.text.is_empty() => Edit::insert(&event.text, "insertText"),
            _ => return Ok(()),
        };
        outcome.changes.edited = apply_edit(sink, doc, target, edit, event.is_composing)?;
        Ok(())
    }

    /// Advances an IME composition. A commit with no composition open is text
    /// inserted directly, as `insertText:` does on macOS.
    ///
    /// Spec: UI Events §5.7 and Input Events 2 §4.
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
        if event.action != NativeCompositionAction::Cancel {
            notify_activation(doc);
        }
        match event.action {
            NativeCompositionAction::Start => {
                self.composing = true;
                self.marked = None;
                self.ime_preedit.clear();
                outcome.allowed = sink.composition_event(target, "compositionstart", "")?;
            }
            NativeCompositionAction::Preedit => {
                if !self.composing {
                    self.composing = true;
                    self.marked = None;
                    let _ = sink.composition_event(target, "compositionstart", "")?;
                }
                self.ime_preedit.clone_from(&event.text);
                outcome.changes.edited = self.compose(sink, doc, target, &event.text)?;
            }
            NativeCompositionAction::Commit => {
                let committed = if event.text.is_empty() {
                    std::mem::take(&mut self.ime_preedit)
                } else {
                    self.ime_preedit.clear();
                    event.text.clone()
                };
                if !self.composing {
                    if !committed.is_empty() && edit::editable_kind(doc, target).is_some() {
                        let edit = Edit::insert(&committed, "insertText");
                        outcome.changes.edited = apply_edit(sink, doc, target, edit, false)?;
                    }
                    return Ok(outcome);
                }
                outcome.changes.edited = self.compose(sink, doc, target, &committed)?;
                self.composing = false;
                self.marked = None;
                let _ = sink.composition_event(target, "compositionend", &committed)?;
            }
            NativeCompositionAction::Cancel => {
                if self.composing {
                    outcome.changes.edited = self.compose(sink, doc, target, "")?;
                    let _ = sink.composition_event(target, "compositionend", "")?;
                }
                self.composing = false;
                self.marked = None;
                self.ime_preedit.clear();
            }
        }
        Ok(outcome)
    }

    /// Replaces the marked text (or, at first, the selection) with `text`,
    /// reporting it as composition. Returns whether the target changed.
    fn compose(
        &mut self,
        sink: &mut dyn InputEventSink,
        doc: &RefCell<Document>,
        target: NodeSlot,
        text: &str,
    ) -> Result<bool, String> {
        let marked = self.marked.filter(|marked| marked.target == target);
        let kind = edit::editable_kind(doc, target);
        // `beforeinput` of a composition cannot be canceled.
        let _ = sink.input_event(
            target,
            "beforeinput",
            Some(text),
            "insertCompositionText",
            true,
            false,
        )?;
        let _ = sink.composition_event(target, "compositionupdate", text)?;
        let Some(kind) = kind else {
            return Ok(false);
        };
        let replaced = match marked {
            Some(marked) => Some(TextSelection {
                start: marked.end.saturating_sub(marked.length),
                end: marked.end,
                backward: false,
            }),
            None if kind.is_control() => sink.text_selection(target)?,
            None => None,
        };
        let Ok(mut document) = doc.try_borrow_mut() else {
            return Ok(false);
        };
        if !kind.is_control()
            && marked.is_some()
            && let Some(range) = document.selection().range()
            && let Some(replaced) = replaced
        {
            let node = range.end().node;
            document
                .set_selection(node, replaced.start, node, replaced.end)
                .map_err(|err| err.to_string())?;
        }
        let change = if text.is_empty() {
            TextEdit::DeleteBackward
        } else {
            TextEdit::Insert(text)
        };
        // Canceling before anything was marked leaves the text alone.
        if text.is_empty() && marked.is_none_or(|marked| marked.length == 0) {
            return Ok(false);
        }
        let edited = edit::apply(&mut document, target, change, replaced);
        drop(document);
        let Some(edited) = edited else {
            return Ok(false);
        };
        self.marked = Some(MarkedRange {
            target,
            end: edited.caret,
            length: edited.inserted,
        });
        if kind.is_control() {
            sink.set_text_selection(target, TextSelection::caret(edited.caret))?;
        }
        let _ = sink.input_event(
            target,
            "input",
            Some(text),
            "insertCompositionText",
            true,
            false,
        )?;
        Ok(true)
    }
}

/// The editing shortcuts: select all, cut and paste.
fn command_default(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    event: &NativeKeyEvent,
    outcome: &mut DispatchOutcome,
) -> Result<(), String> {
    let Some(kind) = edit::editable_kind(doc, target) else {
        return Ok(());
    };
    let edit = match event.key.as_str() {
        "a" | "A" => return select_all(sink, doc, target, kind),
        "x" | "X" => {
            let collapsed = if kind.is_control() {
                sink.text_selection(target)?
                    .is_none_or(|selection| selection.start == selection.end)
            } else {
                doc.try_borrow().is_ok_and(|document| {
                    document
                        .selection()
                        .range()
                        .is_none_or(ae_dom::Range::is_collapsed)
                })
            };
            if collapsed {
                return Ok(());
            }
            Edit::delete(TextEdit::DeleteBackward, "deleteByCut")
        }
        "v" | "V" if !event.text.is_empty() => Edit::insert(&event.text, "insertFromPaste"),
        _ => return Ok(()),
    };
    outcome.changes.edited = apply_edit(sink, doc, target, edit, event.is_composing)?;
    Ok(())
}

/// Fires `beforeinput`, performs the edit at the caret, and fires `input`.
///
/// Spec: UI Events §5.5 and Input Events 2. Returns whether text changed.
fn apply_edit(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    edit: Edit<'_>,
    is_composing: bool,
) -> Result<bool, String> {
    if !sink.input_event(
        target,
        "beforeinput",
        edit.data,
        edit.input_type,
        is_composing,
        true,
    )? {
        return Ok(false);
    }
    // A `beforeinput` listener may have changed what the element is.
    let Some(kind) = edit::editable_kind(doc, target) else {
        return Ok(false);
    };
    let selection = if kind.is_control() {
        sink.text_selection(target)?
    } else {
        None
    };
    let Ok(mut document) = doc.try_borrow_mut() else {
        return Ok(false);
    };
    let edited = edit::apply(&mut document, target, edit.change, selection);
    drop(document);
    let Some(edited) = edited else {
        return Ok(false);
    };
    if kind.is_control() {
        sink.set_text_selection(target, TextSelection::caret(edited.caret))?;
    }
    let _ = sink.input_event(
        target,
        "input",
        edit.data,
        edit.input_type,
        is_composing,
        false,
    )?;
    Ok(true)
}

fn select_all(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    kind: Editable,
) -> Result<(), String> {
    if kind.is_control() {
        let end = edit::control_length(doc, target);
        return sink.set_text_selection(
            target,
            TextSelection {
                start: 0,
                end,
                backward: false,
            },
        );
    }
    let mut document = doc.try_borrow_mut().map_err(|err| err.to_string())?;
    let end = document
        .node_length(target)
        .map_err(|err| err.to_string())?;
    document
        .set_selection(target, 0, target, end)
        .map_err(|err| err.to_string())
}

/// Arrow, Home and End in a text control; Shift extends the selection from its
/// anchor.
fn move_caret(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    event: &NativeKeyEvent,
) -> Result<(), String> {
    let length = edit::control_length(doc, target);
    let selection = sink
        .text_selection(target)?
        .unwrap_or_else(|| TextSelection::caret(length));
    let value: Vec<u16> = doc.try_borrow_mut().map_or_else(
        |_| Vec::new(),
        |mut document| {
            document
                .control_value(target)
                .unwrap_or_default()
                .encode_utf16()
                .collect()
        },
    );
    let (anchor, focus) = if selection.backward {
        (selection.end, selection.start)
    } else {
        (selection.start, selection.end)
    };
    let step = |offset: u32, backwards: bool| {
        let at = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(value.len());
        let moved = if backwards {
            edit::previous_boundary(&value, at).unwrap_or(0)
        } else {
            let high = value
                .get(at)
                .is_some_and(|unit| (0xD800..0xDC00).contains(unit));
            (at + if high { 2 } else { 1 }).min(value.len())
        };
        u32::try_from(moved).unwrap_or(length)
    };
    let extend = event.modifiers.shift;
    let collapsed = selection.start == selection.end;
    let next = match event.key.as_str() {
        "Home" => 0,
        "End" => length,
        // Without Shift an arrow first collapses a selection to its side.
        "ArrowLeft" if !extend && !collapsed => selection.start,
        "ArrowRight" if !extend && !collapsed => selection.end,
        "ArrowLeft" => step(focus, true),
        _ => step(focus, false),
    };
    let moved = if extend {
        TextSelection {
            start: anchor.min(next),
            end: anchor.max(next),
            backward: next < anchor,
        }
    } else {
        TextSelection::caret(next)
    };
    sink.set_text_selection(target, moved)
}

/// `Enter` on a link or button, or `Space` on a control, clicks it.
fn click_by_key(
    sink: &mut dyn InputEventSink,
    doc: &RefCell<Document>,
    target: NodeSlot,
    event: &NativeKeyEvent,
    outcome: &mut DispatchOutcome,
) -> Result<(), String> {
    let enter = event.key == "Enter";
    let clickable = doc.try_borrow().is_ok_and(|document| {
        let tag = document.element_local_name(target).unwrap_or_default();
        let attribute = |name| document.attribute(target, name).ok().flatten();
        if document.is_disabled_control(target).unwrap_or(false) {
            return false;
        }
        match tag {
            "button" | "summary" => true,
            "a" | "area" => enter && attribute("href").is_some(),
            "input" => {
                let kind = attribute("type").unwrap_or("").to_ascii_lowercase();
                match kind.as_str() {
                    "button" | "submit" | "reset" | "image" => true,
                    "checkbox" | "radio" => !enter,
                    _ => false,
                }
            }
            // Widgets built from plain elements take keys as their own script
            // decides; the default action here is nothing.
            _ => false,
        }
    });
    if !clickable {
        return Ok(());
    }
    outcome.allowed = sink.mouse_event(
        target,
        "click",
        0.0,
        0.0,
        0,
        0,
        1,
        InputModifiers { ..event.modifiers },
        None,
        true,
        true,
    )?;
    if outcome.allowed {
        outcome.activation_target = Some(target);
    }
    Ok(())
}
