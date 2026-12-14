//! Read-only form contents for selectors and rendering.
//! Spec: WHATWG HTML §4.10.5, §4.10.11 and §15.5.

use super::ControlFlags;
use crate::{Document, DomError};
use ae_base::NodeSlot;
use ae_html::forms::{InputType, parse_nonnegative_integer};

/// A control's displayed contents. Password values never leave this projection.
#[derive(Clone, Debug, PartialEq)]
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
    /// A button-like control showing `label` (its `value`, or the UA default
    /// for submit and reset). Spec: WHATWG HTML §4.10.5.1.19, §15.5.1.
    Button {
        /// Visible label.
        label: String,
    },
    /// A checkbox with its checkedness. Spec: WHATWG HTML §4.10.5.1.14.
    Checkbox {
        /// Current checkedness.
        checked: bool,
    },
    /// A radio button with its checkedness. Spec: WHATWG HTML §4.10.5.1.15.
    Radio {
        /// Current checkedness.
        checked: bool,
    },
    /// A color swatch, as 8-bit sRGB when the value parses.
    /// Spec: WHATWG HTML §4.10.5.1.10.
    Color {
        /// `(red, green, blue)`, or `None` for the default black swatch.
        rgb: Option<(u8, u8, u8)>,
    },
    /// A range slider with its value position in `0.0..=1.0`.
    /// Spec: WHATWG HTML §4.10.5.1.16.
    Range {
        /// Fraction of the way from `min` to `max`.
        fraction: f64,
    },
    /// A replaced control with no inline content this tier draws (image
    /// buttons and other types without a text presentation).
    Opaque,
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
        if let Some(display) = self.widget_display(node, kind)? {
            return Ok(Some(display));
        }
        if !supports_placeholder(kind) {
            return Ok(Some(ControlDisplay::Opaque));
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

/// Parses the simple color syntax (`#rgb` or `#rrggbb`) an `input type=color`
/// sanitizes to (WHATWG HTML §2.3.6, simple color).
fn parse_simple_color(text: &str) -> Option<(u8, u8, u8)> {
    let digits = text.trim().strip_prefix('#')?;
    let nibble = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    match digits.len() {
        3 => {
            let bytes = digits.as_bytes();
            let r = nibble(bytes[0])? * 17;
            let g = nibble(bytes[1])? * 17;
            let b = nibble(bytes[2])? * 17;
            Some((r, g, b))
        }
        6 => {
            let bytes = digits.as_bytes();
            let pairs =
                |pair: &[u8]| -> Option<u8> { Some(nibble(pair[0])? * 16 + nibble(pair[1])?) };
            Some((
                pairs(&bytes[0..2])?,
                pairs(&bytes[2..4])?,
                pairs(&bytes[4..6])?,
            ))
        }
        _ => None,
    }
}

/// The UA field pattern for a date or time input, or `None` for other types.
///
/// Spec: WHATWG HTML §4.10.5.1.7-§4.10.5.1.13 leave the presentation
/// UA-defined; these are the shapes a user recognizes from a desktop browser.
const fn date_time_pattern(kind: InputType) -> Option<&'static str> {
    match kind {
        InputType::Date => Some("mm/dd/yyyy"),
        InputType::Month => Some("yyyy-mm"),
        InputType::Week => Some("yyyy-Www"),
        InputType::Time => Some("--:--"),
        InputType::LocalDateTime => Some("mm/dd/yyyy, --:--"),
        _ => None,
    }
}

impl Document {
    /// The UA presentation of a widget input, or `None` when `kind` uses the
    /// text-control path.
    ///
    /// Spec: WHATWG HTML §4.10.5.1 (the input types) and §15.5.1 (UA widget
    /// rendering; presentation is UA-defined for the non-text types).
    fn widget_display(
        &self,
        node: NodeSlot,
        kind: InputType,
    ) -> Result<Option<ControlDisplay>, DomError> {
        let display = match kind {
            InputType::Checkbox => ControlDisplay::Checkbox {
                checked: self.checkedness(node)?,
            },
            InputType::Radio => ControlDisplay::Radio {
                checked: self.checkedness(node)?,
            },
            InputType::Submit | InputType::Reset | InputType::Button => {
                let default_label = match kind {
                    InputType::Submit => "Submit",
                    InputType::Reset => "Reset",
                    _ => "",
                };
                let label = self
                    .attribute(node, "value")?
                    .map_or_else(|| default_label.to_owned(), str::to_owned);
                ControlDisplay::Button { label }
            }
            InputType::Color => {
                let rgb = self.attribute(node, "value")?.and_then(parse_simple_color);
                ControlDisplay::Color { rgb }
            }
            InputType::Range => {
                let value = self
                    .attribute(node, "value")?
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|value| value.is_finite())
                    .unwrap_or(50.0);
                let min = self
                    .attribute(node, "min")?
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|value| value.is_finite())
                    .unwrap_or(0.0);
                let max = self
                    .attribute(node, "max")?
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|value| value.is_finite())
                    .unwrap_or(100.0);
                let fraction = if max > min {
                    ((value - min) / (max - min)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ControlDisplay::Range { fraction }
            }
            InputType::Image => ControlDisplay::Opaque,
            _ => return date_time_display(self, node, kind),
        };
        Ok(Some(display))
    }
}

/// The field presentation of a date or time input, or `None` for other types.
fn date_time_display(
    document: &Document,
    node: NodeSlot,
    kind: InputType,
) -> Result<Option<ControlDisplay>, DomError> {
    let Some(pattern) = date_time_pattern(kind) else {
        return Ok(None);
    };
    let value = document
        .attribute(node, "value")?
        .unwrap_or_default()
        .replace(['\r', '\n'], "");
    let text = if value.is_empty() {
        pattern.to_owned()
    } else {
        value
    };
    Ok(Some(ControlDisplay::Text {
        text,
        // The pattern is field text, not a `placeholder` attribute, so
        // `:placeholder-shown` and `::placeholder` do not apply to it.
        placeholder: false,
        columns: u32::try_from(pattern.len()).unwrap_or(20),
        rows: 1,
    }))
}

fn supports_placeholder(kind: InputType) -> bool {
    kind.applies_length_constraints() || kind == InputType::Number
}
