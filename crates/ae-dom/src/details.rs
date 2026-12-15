//! HTML `<details>` disclosure and exclusive name groups.
//!
//! Spec: WHATWG HTML, the details element. The `open` attribute queues a
//! `toggle` task. A non-empty `name` groups details elements in the same node
//! tree so at most one is open. Inserting a details element, or changing its
//! `name`, closes that element when the group already has another open member.
//! Opening one closes the other open member. [`Document::flush_details_toggles`]
//! runs the queued toggle tasks. Summary activation toggles the parent details
//! only when the summary is that parent's first summary child.

use std::collections::{BTreeSet, HashMap, VecDeque};

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::types::{DetailsToggle, EventInit};

const CLOSED: &str = "closed";
const OPEN: &str = "open";

#[derive(Debug, Clone, Copy)]
struct ToggleTracker {
    task: u64,
    old_state: &'static str,
}

#[derive(Debug)]
struct DetailsTask {
    id: u64,
    element: NodeSlot,
    old_state: &'static str,
    new_state: &'static str,
}

/// Queued details toggle tasks and the events already fired.
#[derive(Debug, Default)]
pub(crate) struct DetailsHost {
    trackers: HashMap<NodeSlot, ToggleTracker>,
    tasks: VecDeque<DetailsTask>,
    cancelled: BTreeSet<u64>,
    events: Vec<DetailsToggle>,
    next_task: u64,
}

impl Document {
    /// Whether the `open` attribute is present.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `details` is not an HTML `details` element.
    /// [`DomError::InvalidNode`] when the slot is stale.
    pub fn details_open(&self, details: NodeSlot) -> Result<bool, DomError> {
        self.require_details(details)?;
        self.details_has_open(details)
    }

    /// Runs the activation behavior of a `summary`.
    ///
    /// A summary that is not the first summary child of a `details` parent does
    /// not change that parent. The open-attribute change queues the toggle task.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `summary` is not an HTML `summary`.
    /// [`DomError::InvalidNode`] when the slot is stale.
    pub fn activate_summary(&mut self, summary: NodeSlot) -> Result<(), DomError> {
        self.require_summary(summary)?;
        if !self.summary_for_parent(summary)? {
            return Ok(());
        }
        let Some(parent) = self.parent(summary)? else {
            return Ok(());
        };
        if self.details_has_open(parent)? {
            self.remove_attribute(parent, OPEN)
        } else {
            self.set_attribute(parent, OPEN, "")
        }
    }

    /// Fires every queued details `toggle` event, in order.
    ///
    /// Opening and closing the same element before this runs keeps the original
    /// old state on the one remaining task.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when a queued element is stale.
    pub fn flush_details_toggles(&mut self) -> Result<(), DomError> {
        let tasks: Vec<DetailsTask> = self.details_host.tasks.drain(..).collect();
        for task in tasks {
            if self.details_host.cancelled.contains(&task.id) {
                continue;
            }
            if self
                .details_host
                .trackers
                .get(&task.element)
                .is_some_and(|tracker| tracker.task == task.id)
            {
                self.details_host.trackers.remove(&task.element);
            }
            let outcome = self.dispatch(
                task.element,
                "toggle",
                EventInit {
                    bubbles: false,
                    cancelable: false,
                    composed: false,
                },
            )?;
            self.details_host.events.push(DetailsToggle {
                element: task.element,
                old_state: task.old_state,
                new_state: task.new_state,
                default_prevented: outcome.default_prevented,
            });
        }
        self.details_host.cancelled.clear();
        Ok(())
    }

    /// Details `toggle` events fired so far, in order.
    #[must_use]
    pub fn details_toggles(&self) -> &[DetailsToggle] {
        &self.details_host.events
    }

    /// Drains pending `<details>` toggle tasks so an embedder JS realm can
    /// dispatch the non-bubbling `toggle` event on each element in task order.
    ///
    /// Spec: WHATWG HTML §4.11.1 (`details` toggle task).
    pub fn drain_details_toggles_for_host(&mut self) -> Vec<DetailsToggle> {
        let tasks: Vec<DetailsTask> = self.details_host.tasks.drain(..).collect();
        let mut out = Vec::with_capacity(tasks.len());
        for task in tasks {
            if self.details_host.cancelled.contains(&task.id) {
                continue;
            }
            if self
                .details_host
                .trackers
                .get(&task.element)
                .is_some_and(|tracker| tracker.task == task.id)
            {
                self.details_host.trackers.remove(&task.element);
            }
            out.push(DetailsToggle {
                element: task.element,
                old_state: task.old_state,
                new_state: task.new_state,
                default_prevented: false,
            });
        }
        self.details_host.cancelled.clear();
        out
    }

    pub(crate) fn details_inserted(&mut self, node: NodeSlot) -> Result<(), DomError> {
        for current in self.preorder(node) {
            if self.is_html_named(current, "details")? {
                self.close_details_if_needed(current)?;
            }
        }
        Ok(())
    }

    pub(crate) fn details_attribute_changed(
        &mut self,
        element: NodeSlot,
        name: &str,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<(), DomError> {
        if !self.is_html_named(element, "details")? {
            return Ok(());
        }
        if name == "name" {
            return self.close_details_if_needed(element);
        }
        if name != OPEN {
            return Ok(());
        }
        let opened = old_value.is_none() && new_value.is_some();
        let closed = old_value.is_some() && new_value.is_none();
        if opened {
            self.queue_details_toggle(element, CLOSED, OPEN);
        } else if closed {
            self.queue_details_toggle(element, OPEN, CLOSED);
        }
        if opened {
            self.close_other_details(element)?;
        }
        Ok(())
    }

    fn close_other_details(&mut self, element: NodeSlot) -> Result<(), DomError> {
        if !self.details_has_open(element)? {
            return Ok(());
        }
        for member in self.details_group(element)? {
            if self.details_has_open(member)? {
                return self.remove_attribute(member, OPEN);
            }
        }
        Ok(())
    }

    fn close_details_if_needed(&mut self, element: NodeSlot) -> Result<(), DomError> {
        if !self.details_has_open(element)? || self.details_name(element)?.is_none() {
            return Ok(());
        }
        for member in self.details_group(element)? {
            if self.details_has_open(member)? {
                return self.remove_attribute(element, OPEN);
            }
        }
        Ok(())
    }

    fn details_group(&self, element: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let Some(name) = self.details_name(element)? else {
            return Ok(Vec::new());
        };
        let root = self.tree_root(element)?;
        let mut members = Vec::new();
        for index in 0..self.columns.kind.len() {
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            let Some(slot) = self.node_slot(index) else {
                continue;
            };
            if slot == element || !self.is_html_named(slot, "details")? {
                continue;
            }
            if self.tree_root(slot)? != root
                || self.details_name(slot)?.as_deref() != Some(name.as_str())
            {
                continue;
            }
            members.push(slot);
        }
        let order = self.preorder(root);
        members.sort_by_key(|slot| order.iter().position(|node| node == slot));
        Ok(members)
    }

    fn details_name(&self, element: NodeSlot) -> Result<Option<String>, DomError> {
        let Some(name) = self.attribute(element, "name")? else {
            return Ok(None);
        };
        if name.is_empty() {
            Ok(None)
        } else {
            Ok(Some(name.to_owned()))
        }
    }

    fn queue_details_toggle(
        &mut self,
        element: NodeSlot,
        mut old_state: &'static str,
        new_state: &'static str,
    ) {
        if let Some(tracker) = self.details_host.trackers.get(&element).copied() {
            old_state = tracker.old_state;
            self.details_host.cancelled.insert(tracker.task);
            self.details_host.trackers.remove(&element);
        }
        let id = self.details_host.next_task;
        self.details_host.next_task = id.saturating_add(1);
        self.details_host.tasks.push_back(DetailsTask {
            id,
            element,
            old_state,
            new_state,
        });
        self.details_host.trackers.insert(
            element,
            ToggleTracker {
                task: id,
                old_state,
            },
        );
    }

    fn summary_for_parent(&self, summary: NodeSlot) -> Result<bool, DomError> {
        let Some(parent) = self.parent(summary)? else {
            return Ok(false);
        };
        if !self.is_html_named(parent, "details")? {
            return Ok(false);
        }
        Ok(self.details_summary(parent)? == Some(summary))
    }

    /// The first summary child labels a disclosure. All other children
    /// participate in its content box. Spec: WHATWG HTML §4.11.1–2.
    ///
    /// # Errors
    /// Returns a DOM error if `details` is stale or not an HTML disclosure.
    pub fn details_summary(&self, details: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        self.require_details(details)?;
        for child in self.children(details) {
            if self.is_html_named(child, "summary")? {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    fn details_has_open(&self, element: NodeSlot) -> Result<bool, DomError> {
        Ok(self.attribute(element, OPEN)?.is_some())
    }

    fn require_details(&self, element: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named(element, "details")? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn require_summary(&self, element: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named(element, "summary")? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn is_html_named(&self, node: NodeSlot, local: &str) -> Result<bool, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.kind[index] == NodeKind::Element
            && self.columns.namespace[index] == Some(ae_html::Namespace::Html)
            && self.columns.local_name[index].as_deref() == Some(local))
    }
}
