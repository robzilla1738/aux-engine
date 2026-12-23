//! Default editing actions for trusted keyboard and composition input.
//!
//! Spec: WHATWG HTML §4.10.5.3 (`readonly`), §4.10.18.3 (`maxlength`),
//! §4.10.20 (text control selection), Input Events 2.

use ae_base::NodeSlot;
use ae_dom::Document;
use std::cell::RefCell;

use super::TextSelection;

/// One default editing action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit<'a> {
    /// Replace the selection with this text.
    Insert(&'a str),
    /// Delete the selection, or the character before the caret.
    DeleteBackward,
    /// Delete the selection, or the character after the caret.
    DeleteForward,
}

/// The result of an edit that changed the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edited {
    /// The caret after the edit, in UTF-16 units of the text control or of the
    /// text node that was edited.
    pub caret: u32,
    /// UTF-16 units the edit inserted.
    pub inserted: u32,
}

/// The kind of editable target an element is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Editable {
    /// `<input>`, with its `maxlength` when one applies.
    Input { max_length: Option<usize> },
    /// `<textarea>`, which also takes line breaks.
    TextArea { max_length: Option<usize> },
    /// An element inside an editing host.
    Content,
}

impl Editable {
    /// Whether this is a text control, which keeps its own selection.
    #[must_use]
    pub const fn is_control(self) -> bool {
        !matches!(self, Self::Content)
    }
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
    let textarea = tag == "textarea";
    let limited = if textarea {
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
    Some(if textarea {
        Editable::TextArea { max_length }
    } else {
        Editable::Input { max_length }
    })
}

/// How typed text can change `target`, if at all.
#[must_use]
pub fn editable_kind(doc: &RefCell<Document>, target: NodeSlot) -> Option<Editable> {
    doc.try_borrow()
        .ok()
        .and_then(|document| editable(&document, target))
}

/// The UTF-16 length of a text control's value.
#[must_use]
pub fn control_length(doc: &RefCell<Document>, target: NodeSlot) -> u32 {
    doc.try_borrow_mut().map_or(0, |mut document| {
        let units = control_text(&mut document, target).encode_utf16().count();
        u32::try_from(units).unwrap_or(u32::MAX)
    })
}

/// Applies `change` to `target`. `selection` is what the edit replaces, in
/// UTF-16 units of a text control; `None` means the caret is at the end. An
/// editing host takes the document selection instead.
///
/// Returns `None` when nothing changed.
pub fn apply(
    document: &mut Document,
    target: NodeSlot,
    change: TextEdit<'_>,
    selection: Option<TextSelection>,
) -> Option<Edited> {
    let edited = match editable(document, target)? {
        Editable::Input { max_length } | Editable::TextArea { max_length } => {
            edit_control(document, target, change, selection, max_length)
        }
        Editable::Content => edit_content(document, target, change),
    };
    // The document's editing commands consume the activation this input gave.
    document.set_user_activation(true);
    edited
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
    selection: Option<TextSelection>,
    max_length: Option<usize>,
) -> Option<Edited> {
    let value: Vec<u16> = control_text(document, target).encode_utf16().collect();
    let clamp = |offset: u32| usize::try_from(offset).map_or(value.len(), |o| o.min(value.len()));
    let (mut start, mut end) = selection.map_or((value.len(), value.len()), |selection| {
        (clamp(selection.start), clamp(selection.end))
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
        TextEdit::DeleteForward => {
            if start == end {
                end = next_boundary(&value, end)?;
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
    Some(Edited {
        caret: u32::try_from(start + inserted.len()).ok()?,
        inserted: u32::try_from(inserted.len()).ok()?,
    })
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
pub(super) fn previous_boundary(value: &[u16], offset: usize) -> Option<usize> {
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

/// The offset after the code point at `offset`.
fn next_boundary(value: &[u16], offset: usize) -> Option<usize> {
    let unit = value.get(offset)?;
    let width = if (0xD800..0xDC00).contains(unit) {
        2
    } else {
        1
    };
    Some((offset + width).min(value.len()))
}

/// Edits an editing host at the document selection, which moves to the end of
/// the host's text first when it is somewhere else.
fn edit_content(document: &mut Document, target: NodeSlot, change: TextEdit<'_>) -> Option<Edited> {
    let inside = document.selection().range().is_some_and(|range| {
        document
            .contains(target, range.start().node)
            .unwrap_or(false)
    });
    if !inside {
        let (node, offset) = end_of_content(document, target)?;
        document.set_selection(node, offset, node, offset).ok()?;
    }
    let range = document.selection().range()?;
    let collapsed = range.start() == range.end();
    let (node, offset) = (range.start().node, range.start().offset);
    let inserted = match change {
        TextEdit::Insert(text) => {
            document.set_user_activation(true);
            document.insert_text(text).ok()?;
            u32::try_from(text.encode_utf16().count()).ok()?
        }
        TextEdit::DeleteBackward | TextEdit::DeleteForward => {
            if collapsed {
                let units: Vec<u16> = document.character_data(node).ok()?.encode_utf16().collect();
                let at = usize::try_from(offset).ok()?;
                let (from, to) = if change == TextEdit::DeleteBackward {
                    (previous_boundary(&units, at)?, at)
                } else {
                    (at, next_boundary(&units, at)?)
                };
                document
                    .set_selection(
                        node,
                        u32::try_from(from).ok()?,
                        node,
                        u32::try_from(to).ok()?,
                    )
                    .ok()?;
            }
            document.set_user_activation(true);
            document.delete_editable_selection().ok()?;
            0
        }
    };
    let caret = document
        .selection()
        .range()
        .map_or(0, |range| range.end().offset);
    Some(Edited { caret, inserted })
}

/// The last boundary point of `target`: the end of its last text node, or of
/// the element itself when it has none.
fn end_of_content(document: &Document, target: NodeSlot) -> Option<(NodeSlot, u32)> {
    let mut node = target;
    while let Some(last) = document.last_child(node).ok().flatten() {
        node = last;
    }
    let length = document.node_length(node).ok()?;
    if node != target && document.node_type(node).ok()? == 3 {
        return Some((node, length));
    }
    Some((target, document.node_length(target).ok()?))
}
