//! Default editing actions for trusted keyboard and composition input.
//!
//! Spec: WHATWG HTML §4.10.5.3 (`readonly`), §4.10.18.3 (`maxlength`),
//! §4.10.20 (text control selection), Input Events 2.

use ae_base::NodeSlot;
use ae_dom::Document;
use std::cell::RefCell;

/// One default editing action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit<'a> {
    /// Replace the selection with this text.
    Insert(&'a str),
    /// Delete the selection, or the character before the caret.
    DeleteBackward,
}

/// The result of an edit that changed the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edited {
    /// New caret offset in UTF-16 units, for a text control.
    pub caret: Option<u32>,
}

/// The kind of editable target an element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Editable {
    /// `<input>` or `<textarea>`, with its `maxlength` when one applies.
    Control { max_length: Option<usize> },
    /// An element inside an editing host.
    Content,
}

fn editable(document: &Document, target: NodeSlot) -> Option<Editable> {
    let tag = document.element_local_name(target).ok()?;
    if !matches!(tag, "input" | "textarea") {
        return document
            .is_editable(target)
            .unwrap_or(false)
            .then_some(Editable::Content);
    }
    let attribute = |name| document.attribute(target, name).ok().flatten();
    if attribute("readonly").is_some() || document.is_disabled_control(target).unwrap_or(false) {
        return None;
    }
    let limited = if tag == "textarea" {
        true
    } else {
        let kind = attribute("type").unwrap_or("text").to_ascii_lowercase();
        match kind.as_str() {
            "button" | "checkbox" | "color" | "date" | "datetime-local" | "file" | "hidden"
            | "image" | "month" | "radio" | "range" | "reset" | "submit" | "time" | "week" => {
                return None;
            }
            "number" => false,
            _ => true,
        }
    };
    let max_length = attribute("maxlength")
        .filter(|_| limited)
        .and_then(|raw| raw.trim().parse::<usize>().ok());
    Some(Editable::Control { max_length })
}

/// Whether typed text can change `target`.
#[must_use]
pub fn accepts_text(doc: &RefCell<Document>, target: NodeSlot) -> bool {
    doc.try_borrow()
        .is_ok_and(|document| editable(&document, target).is_some())
}

/// Applies `change` to `target`. `selection` is the control's selection in
/// UTF-16 units; `None` means the caret is at the end.
///
/// Returns `None` when nothing changed.
pub fn apply(
    document: &mut Document,
    target: NodeSlot,
    change: TextEdit<'_>,
    selection: Option<(u32, u32)>,
) -> Option<Edited> {
    document.set_user_activation(true);
    match editable(document, target)? {
        Editable::Control { max_length } => {
            edit_control(document, target, change, selection, max_length)
        }
        Editable::Content => edit_content(document, target, change),
    }
}

fn control_text(document: &mut Document, target: NodeSlot) -> String {
    document
        .control_value(target)
        .or_else(|_| {
            document
                .attribute(target, "value")
                .map(|opt| opt.unwrap_or("").to_owned())
        })
        .unwrap_or_default()
}

fn edit_control(
    document: &mut Document,
    target: NodeSlot,
    change: TextEdit<'_>,
    selection: Option<(u32, u32)>,
    max_length: Option<usize>,
) -> Option<Edited> {
    let value: Vec<u16> = control_text(document, target).encode_utf16().collect();
    let clamp = |offset: u32| usize::try_from(offset).map_or(value.len(), |o| o.min(value.len()));
    let (mut start, end) = selection.map_or((value.len(), value.len()), |(start, end)| {
        (clamp(start), clamp(end))
    });
    let inserted: Vec<u16> = match change {
        TextEdit::Insert(text) => {
            let kept = value.len().saturating_sub(end.saturating_sub(start));
            let room = max_length.map_or(usize::MAX, |max| max.saturating_sub(kept));
            truncate_utf16(text, room)
        }
        TextEdit::DeleteBackward => {
            if start == end {
                start = previous_boundary(&value, start)?;
            }
            Vec::new()
        }
    };
    if inserted.is_empty() && start == end {
        return None;
    }
    let mut next = value.get(..start)?.to_vec();
    next.extend_from_slice(&inserted);
    next.extend_from_slice(value.get(end..)?);
    let text = String::from_utf16_lossy(&next);
    document
        .set_control_value_from_user(target, &text)
        .or_else(|_| document.set_attribute(target, "value", &text))
        .ok()?;
    let caret = u32::try_from(start + inserted.len()).ok();
    Some(Edited { caret })
}

/// The first `room` UTF-16 units of `text`, never splitting a surrogate pair.
fn truncate_utf16(text: &str, room: usize) -> Vec<u16> {
    let mut units = Vec::new();
    for ch in text.chars() {
        if units.len() + ch.len_utf16() > room {
            break;
        }
        let mut buffer = [0_u16; 2];
        units.extend_from_slice(ch.encode_utf16(&mut buffer));
    }
    units
}

/// The offset of the code point before `offset`.
fn previous_boundary(value: &[u16], offset: usize) -> Option<usize> {
    let before = offset.checked_sub(1)?;
    let low_surrogate = value
        .get(before)
        .is_some_and(|unit| (0xDC00..0xE000).contains(unit));
    Some(if low_surrogate {
        before.saturating_sub(1)
    } else {
        before
    })
}

fn edit_content(document: &mut Document, target: NodeSlot, change: TextEdit<'_>) -> Option<Edited> {
    let first = document.first_child(target).ok().flatten();
    let text_child =
        first.filter(|child| document.node_name(*child).ok().as_deref() == Some("#text"));
    match (change, text_child) {
        (TextEdit::Insert(text), Some(child)) => {
            let mut next = document.text_content(child).unwrap_or_default();
            next.push_str(text);
            document.set_text_content(child, &next).ok()?;
        }
        (TextEdit::Insert(text), None) => {
            let child = document.create_text(text).ok()?;
            document.append_child(target, child).ok()?;
        }
        (TextEdit::DeleteBackward, Some(child)) => {
            let mut next = document.text_content(child).unwrap_or_default();
            next.pop()?;
            document.set_text_content(child, &next).ok()?;
        }
        (TextEdit::DeleteBackward, None) => return None,
    }
    Some(Edited { caret: None })
}
