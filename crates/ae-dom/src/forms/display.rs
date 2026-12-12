//! Read-only form contents for selectors and rendering.
//! Spec: WHATWG HTML §4.10.5, §4.10.11 and §15.5.

use super::ControlFlags;
use crate::{Document, DomError};
use ae_base::NodeSlot;
use ae_html::forms::{InputType, parse_nonnegative_integer};

/// A control's displayed contents. Password values never leave this projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlDisplay {
    /// Single-line input or multiline text area, measured in character cells.
    Text {
        /// Live display string after placeholder selection or password masking.
        text: String,
        /// Whether CSS should style the string as `::placeholder`.
        placeholder: bool,
        /// Preferred character width.
        columns: u32,
        /// Preferred number of lines.
        rows: u32,
    },
    /// File selection button. The platform currently exposes an empty file list.
    File {
        /// Whether multiple selection is permitted.
        multiple: bool,
    },
}

impl Document {
    /// Spec: Selectors 4 §13.1.3 and HTML §4.10.5.3.10, §4.10.11.
    /// Test the live value without constructing or masking its display text.
    ///
    /// # Errors
    /// Returns a DOM error for a stale slot or an inaccessible attribute.
    pub fn placeholder_shown(&self, node: NodeSlot) -> Result<bool, DomError> {
        let area = self.is_html(node, "textarea")?;
        if (!area && !self.is_html(node, "input")?)
            || self.attribute(node, "placeholder")?.is_none()
        {
            return Ok(false);
        }
        let dirty = self
            .controls
            .entries
            .get(&node)
            .filter(|control| control.flags.contains(ControlFlags::DIRTY_VALUE))
            .map(|control| control.value.as_str());
        if area {
            return match dirty {
                Some(value) => Ok(value.is_empty()),
                None => Ok(!self.any_descendant_text(node, |data| !data.is_empty())?),
            };
        }
        if !supports_placeholder(self.input_type(node)?) {
            return Ok(false);
        }
        let value = dirty.or(self.attribute(node, "value")?).unwrap_or("");
        Ok(value.bytes().all(|byte| matches!(byte, b'\r' | b'\n')))
    }

    /// Spec: WHATWG HTML §4.10.5.1 and §4.10.11. Read the same dirty value
    /// as the IDL getter, without initializing state during a style traversal.
    ///
    /// # Errors
    /// Returns a DOM error for a stale slot or an inaccessible attribute.
    pub fn control_display(&self, node: NodeSlot) -> Result<Option<ControlDisplay>, DomError> {
        let area = self.is_html(node, "textarea")?;
        if !area && !self.is_html(node, "input")? {
            return Ok(None);
        }
        let kind = if area {
            InputType::Text
        } else {
            self.input_type(node)?
        };
        if kind == InputType::File {
            return Ok(Some(ControlDisplay::File {
                multiple: self.attribute(node, "multiple")?.is_some(),
            }));
        }
        if !supports_placeholder(kind) {
            return Ok(None);
        }
        let mut text = if self.controls.entries.contains_key(&node) {
            self.stored_value(node)?
        } else {
            self.snapshot(node)?.value
        };
        if !area {
            text.retain(|ch| !matches!(ch, '\n' | '\r'));
        }
        let hint = self
            .attribute(node, "placeholder")?
            .filter(|_| text.is_empty());
        if let Some(hint) = hint {
            text = if area {
                super::newline_normalize(hint)
            } else {
                hint.replace(['\r', '\n'], "")
            };
        } else if kind == InputType::Password {
            text = "•".repeat(text.chars().count());
        }
        let dimension = |name, fallback| -> Result<u32, DomError> {
            Ok(self
                .attribute(node, name)?
                .and_then(parse_nonnegative_integer)
                .filter(|value| *value > 0)
                .unwrap_or(fallback))
        };
        let columns = if area {
            dimension("cols", 20)?
        } else if kind == InputType::Number {
            20
        } else {
            dimension("size", 20)?
        };
        let rows = if area { dimension("rows", 2)? } else { 1 };
        Ok(Some(ControlDisplay::Text {
            text,
            placeholder: hint.is_some(),
            columns,
            rows,
        }))
    }
}

fn supports_placeholder(kind: InputType) -> bool {
    kind.applies_length_constraints() || kind == InputType::Number
}
