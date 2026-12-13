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
        for (axis, extent, unit) in [
            ("width", columns, LengthUnit::Ch),
            ("height", lines, LengthUnit::Lh),
        ] {
            if is_auto_size(style.properties.get(axis)) {
                let value = PropertyValue::LengthPercentage(LengthPercentage::Length(
                    f64::from(extent),
                    unit,
                ));
                if axis == "height" {
                    // Form-control intrinsic block size is a minimum, not a hard
                    // replaced-element height: a tree-abiding pseudo box such as
                    // ::file-selector-button can be taller than the one-line
                    // default and then sizes the control (CSS Pseudo-Elements 4 §4.5).
                    style.properties.insert("min-height".to_owned(), value);
                } else {
                    style.properties.insert(axis.to_owned(), value);
                }
            }
        }
        Ok(OwnedElement {
            name: name.to_owned(),
            node,
            style: Arc::new(style),
            first_line: None,
            marker: None,
            ran_in: false,
            children,
        })
    }
}
