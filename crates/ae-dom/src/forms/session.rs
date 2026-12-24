//! Form control state written into markup for session history.
//!
//! A control's value, checkedness and selectedness are state, not attributes, so
//! markup serialized for a later restore has to carry them explicitly or a
//! restored page loses what the user typed.
//!
//! Spec: WHATWG HTML §7.4.6.1 (restoring the document state of a session history
//! entry, "persisted user state").

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_html::forms::InputType;

use super::ControlFlags;
use crate::{Document, DomError};

/// Selectedness gathered from each `<select>` as the walk enters it, read when
/// the walk reaches its options.
#[derive(Debug, Default)]
pub(crate) struct LiveFormState {
    settled: HashSet<NodeSlot>,
    selected: HashSet<NodeSlot>,
}

impl Document {
    /// Rewrites `attributes` of `node` to express its live form state.
    ///
    /// Returns replacement text content for a `<textarea>` whose value no longer
    /// matches its children. Password and file inputs keep their markup: neither
    /// value may be persisted.
    pub(crate) fn write_live_form_state(
        &self,
        node: NodeSlot,
        attributes: &mut Vec<(String, String)>,
        state: &mut LiveFormState,
    ) -> Result<Option<String>, DomError> {
        if self.is_html(node, "input")? {
            match self.input_type(node)? {
                InputType::Password | InputType::File => {}
                InputType::Checkbox | InputType::Radio => {
                    set_flag(attributes, "checked", self.checkedness(node)?);
                }
                _ => {
                    if let Some(value) = self.dirty_value(node) {
                        attributes.retain(|(name, _)| name != "value");
                        attributes.push(("value".to_owned(), value.to_owned()));
                    }
                }
            }
        } else if self.is_html(node, "textarea")? {
            return Ok(self.dirty_value(node).map(str::to_owned));
        } else if self.is_html(node, "select")? {
            let chosen = self
                .controls
                .entries
                .get(&node)
                .and_then(|entry| entry.select.as_ref())
                .is_some_and(|select| select.chosen.is_some());
            if chosen {
                state.settled.extend(self.options(node)?);
                state.selected.extend(self.selected_options(node)?);
            }
        } else if state.settled.contains(&node) {
            set_flag(attributes, "selected", state.selected.contains(&node));
        }
        Ok(None)
    }

    /// The value a script or the user gave `node`, when it has one.
    fn dirty_value(&self, node: NodeSlot) -> Option<&str> {
        self.controls
            .entries
            .get(&node)
            .filter(|entry| entry.flags.contains(ControlFlags::DIRTY_VALUE))
            .map(|entry| entry.value.as_str())
    }
}

/// Adds or removes a boolean attribute.
fn set_flag(attributes: &mut Vec<(String, String)>, name: &str, on: bool) {
    let present = attributes.iter().any(|(existing, _)| existing == name);
    if on && !present {
        attributes.push((name.to_owned(), String::new()));
    } else if !on {
        attributes.retain(|(existing, _)| existing != name);
    }
}
