//! Spec: WHATWG HTML §15.5, CSS Pseudo-Elements 4 §§4.3 and 4.5.
//! Pseudo boxes originate at the control and never mutate its light DOM.

use super::{
    Builder, LayoutTreeError, OwnedElement, OwnedNode, OwnedText, adjust_atomic_display,
    is_auto_size, is_display_none,
};
use ae_base::NodeSlot;
use ae_css::values::{LengthPercentage, LengthUnit};
use ae_dom::ControlDisplay;
use ae_style::computed::{BoxPseudo, ComputedStyle, PropertyValue};
use std::sync::Arc;

/// A non-widget column count for controls that size to content.
const AUTO_COLUMNS: u32 = 0;

/// What one control's children and intrinsic size contribute.
struct ControlParts {
    /// Generated child boxes and text runs, in paint order.
    children: Vec<OwnedNode>,
    /// Character columns for the `ch` intrinsic inline size, or
    /// [`AUTO_COLUMNS`] when the control sizes to its content instead.
    columns: u32,
    /// Line boxes for the `lh` intrinsic block size.
    lines: u32,
    /// A widget's fixed CSS-pixel box, when it has one.
    widget_size: Option<(f64, f64)>,
}

impl Builder<'_> {
    pub(super) fn control(
        &self,
        node: NodeSlot,
        name: &str,
        style: &ComputedStyle,
        display: ControlDisplay,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let mut style = style.clone();
        adjust_atomic_display(&mut style);
        let parts = self.control_parts(node, display)?;
        apply_control_size(&mut style, &parts);
        Ok(OwnedElement {
            name: name.to_owned(),
            node,
            style: Arc::new(style),
            first_line: None,
            marker: None,
            ran_in: false,
            children: parts.children,
        })
    }

    /// Projects a control's children and intrinsic size.
    ///
    /// Spec: WHATWG HTML §15.5.1 (each input type's UA presentation) and CSS
    /// Pseudo-Elements 4 §4.5 (`::file-selector-button` is a tree-abiding
    /// pseudo-element inside the control).
    fn control_parts(
        &self,
        node: NodeSlot,
        display: ControlDisplay,
    ) -> Result<ControlParts, LayoutTreeError> {
        let text_node = |data| {
            OwnedNode::Text(OwnedText {
                node,
                data,
                inline: None,
            })
        };
        let mut children = Vec::new();
        let mut pseudo = |kind, label: &str, data| -> Result<(), LayoutTreeError> {
            let part = self
                .styles
                .pseudo_style(node, kind)
                .ok_or(LayoutTreeError::MissingStyle(node))?;
            if !is_display_none(part) {
                children.push(OwnedNode::Element(OwnedElement {
                    name: label.to_owned(),
                    style: Arc::clone(part),
                    node,
                    first_line: None,
                    marker: None,
                    ran_in: false,
                    children: vec![text_node(data)],
                }));
            }
            Ok(())
        };
        // Intrinsic CSS-pixel sizes for the widget controls. The HTML
        // rendering section leaves these UA-defined; these match the desktop
        // browser sizes a user recognizes.
        let mut widget_size = None;
        let (columns, lines) = match display {
            ControlDisplay::Text {
                text,
                placeholder,
                columns,
                rows,
            } => {
                if !text.is_empty() {
                    if placeholder {
                        pseudo(BoxPseudo::Placeholder, "placeholder", text)?;
                    } else {
                        children.push(text_node(text));
                    }
                }
                (columns, rows)
            }
            ControlDisplay::Button { label } => {
                if !label.is_empty() {
                    children.push(text_node(label));
                }
                // A button sizes to its label plus UA padding; only the
                // one-line minimum block size is imposed.
                (AUTO_COLUMNS, 1)
            }
            ControlDisplay::Checkbox { .. } | ControlDisplay::Radio { .. } => {
                widget_size = Some((13.0, 13.0));
                (AUTO_COLUMNS, 1)
            }
            ControlDisplay::Color { .. } => {
                widget_size = Some((44.0, 23.0));
                (AUTO_COLUMNS, 1)
            }
            ControlDisplay::Range { .. } => {
                widget_size = Some((129.0, 21.0));
                (AUTO_COLUMNS, 1)
            }
            ControlDisplay::Opaque => {
                widget_size = Some((16.0, 16.0));
                (AUTO_COLUMNS, 1)
            }
            ControlDisplay::File { multiple } => {
                let caption = if multiple {
                    "Choose Files"
                } else {
                    "Choose File"
                };
                pseudo(
                    BoxPseudo::FileSelectorButton,
                    "file-selector-button",
                    caption.to_owned(),
                )?;
                let empty = if multiple {
                    " No files chosen"
                } else {
                    " No file chosen"
                };
                children.push(text_node(empty.to_owned()));
                (32, 1)
            }
        };
        Ok(ControlParts {
            children,
            columns,
            lines,
            widget_size,
        })
    }
}

/// Applies a control's intrinsic size to its computed style.
///
/// A widget keeps its fixed border-box size (CSS UI 4 §3.1); a text control
/// takes `ch` columns and an `lh` minimum block size, so a taller generated
/// child still sizes the control.
fn apply_control_size(style: &mut ComputedStyle, parts: &ControlParts) {
    if let Some((width, height)) = parts.widget_size {
        for (axis, value) in [("width", width), ("height", height)] {
            if is_auto_size(style.properties.get(axis)) {
                style.properties.insert(
                    axis.to_owned(),
                    PropertyValue::LengthPercentage(LengthPercentage::Length(
                        value,
                        LengthUnit::Px,
                    )),
                );
            }
        }
        style.properties.insert(
            "box-sizing".to_owned(),
            PropertyValue::Keyword("border-box".to_owned()),
        );
        return;
    }
    if parts.columns != AUTO_COLUMNS && is_auto_size(style.properties.get("width")) {
        style.properties.insert(
            "width".to_owned(),
            PropertyValue::LengthPercentage(LengthPercentage::Length(
                f64::from(parts.columns),
                LengthUnit::Ch,
            )),
        );
    }
    if is_auto_size(style.properties.get("height")) {
        style.properties.insert(
            "min-height".to_owned(),
            PropertyValue::LengthPercentage(LengthPercentage::Length(
                f64::from(parts.lines),
                LengthUnit::Lh,
            )),
        );
    }
}
