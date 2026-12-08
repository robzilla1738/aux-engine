//! HTML popover showing, hiding, and the auto/hint stacks.
//!
//! Spec: WHATWG HTML, the popover attribute, showing and hiding popovers, and
//! the popover toggle event task. Focus is not moved: this document has no
//! focus state. `toggle` is not a microtask; [`Document::flush_popover_toggles`]
//! is the rendering step that fires the queued tasks.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::types::{EventInit, PopoverKind, PopoverToggle};

const OPEN: &str = "open";
const CLOSED: &str = "closed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingToggle {
    element: NodeSlot,
    old_state: &'static str,
    new_state: &'static str,
}

impl Document {
    /// The popover state reflected by the `popover` attribute, or `None` when
    /// the attribute is absent.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element, or
    /// [`DomError::InvalidNode`] for a stale slot.
    pub fn popover_kind(&self, element: NodeSlot) -> Result<Option<PopoverKind>, DomError> {
        let index = self.require_element(element)?;
        Ok(self
            .attribute_at(index, "popover")
            .map(popover_kind_from_value))
    }

    /// Sets or removes the `popover` content attribute.
    ///
    /// `None` removes it. HTML attribute storage already ASCII-lowercases the
    /// name and, for this call, the value is stored as given after that
    /// existing lowercase step.
    ///
    /// # Errors
    /// Returns the attribute or popover-hide error.
    pub fn set_popover(&mut self, element: NodeSlot, value: Option<&str>) -> Result<(), DomError> {
        match value {
            Some(value) => self.set_attribute(element, "popover", value),
            None => self.remove_attribute(element, "popover"),
        }
    }

    /// Whether the popover is showing. A non-popover is not showing.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot.
    pub fn popover_open(&self, element: NodeSlot) -> Result<bool, DomError> {
        self.must(element)?;
        Ok(self.popover_showing.contains(&element))
    }

    /// Shows `element`.
    ///
    /// An auto popover hides other auto popovers that are not its open
    /// ancestor, and hides every hint. A hint hides hints that are not its
    /// open ancestor. A manual popover hides nothing else. `beforetoggle` runs
    /// before the visibility change and can cancel the show.
    ///
    /// # Errors
    /// [`DomError::NotSupported`] when the attribute is absent.
    /// [`DomError::InvalidState`] when the element is disconnected, already
    /// showing, or a popover transition is already running.
    pub fn show_popover(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.enter_popover()?;
        let result = self.show_inner(element);
        self.popover_busy = false;
        result
    }

    /// Hides `element` and every popover stacked above it.
    ///
    /// # Errors
    /// [`DomError::NotSupported`] when the attribute is absent.
    /// [`DomError::InvalidState`] when the element is disconnected, not
    /// showing, or a popover transition is already running.
    pub fn hide_popover(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.enter_popover()?;
        let result = self.hide_inner(element);
        self.popover_busy = false;
        result
    }

    /// Toggles showing. `force` of `Some(true)` shows and `Some(false)` hides
    /// without throwing when the popover is already in that state.
    ///
    /// The result is whether the popover is showing afterward.
    ///
    /// # Errors
    /// The same errors as [`Self::show_popover`] and [`Self::hide_popover`],
    /// except an already-showing popover is not an error when `force` is
    /// `Some(true)`, and a hidden popover is not an error when `force` is
    /// `Some(false)`.
    pub fn toggle_popover(
        &mut self,
        element: NodeSlot,
        force: Option<bool>,
    ) -> Result<bool, DomError> {
        self.enter_popover()?;
        let result = self.toggle_inner(element, force);
        self.popover_busy = false;
        result
    }

    /// Fires every queued `toggle` event, in order.
    ///
    /// A show followed by a hide before this runs cancels the task when the
    /// original and final states match.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when a queued popover slot is stale.
    pub fn flush_popover_toggles(&mut self) -> Result<(), DomError> {
        let pending = std::mem::take(&mut self.popover_pending);
        for item in pending {
            self.fire_popover_toggle(
                item.element,
                "toggle",
                item.old_state,
                item.new_state,
                false,
            )?;
        }
        Ok(())
    }

    /// `beforetoggle` and `toggle` events fired so far, in order.
    #[must_use]
    pub fn popover_toggles(&self) -> &[PopoverToggle] {
        &self.popover_log
    }

    pub(crate) fn popover_attribute_changed(
        &mut self,
        element: NodeSlot,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<(), DomError> {
        if !self.popover_open(element)? {
            return Ok(());
        }
        let old_state = old_value.map(popover_kind_from_value);
        let new_state = new_value.map(popover_kind_from_value);
        if old_state != new_state {
            self.close_one(element)?;
        }
        Ok(())
    }

    pub(crate) fn hide_popovers_in_removed_subtree(
        &mut self,
        root: NodeSlot,
    ) -> Result<(), DomError> {
        loop {
            let next = self
                .hint_popovers
                .iter()
                .rev()
                .chain(self.auto_popovers.iter().rev())
                .chain(self.popover_showing.iter().rev())
                .copied()
                .find(|slot| self.popover_showing.contains(slot) && self.within(*slot, root));
            let Some(next) = next else {
                break;
            };
            self.close_one(next)?;
        }
        Ok(())
    }

    fn enter_popover(&mut self) -> Result<(), DomError> {
        if self.popover_busy {
            return Err(DomError::InvalidState);
        }
        self.popover_busy = true;
        Ok(())
    }

    fn show_inner(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.check_popover(element, false)?;
        let kind = self.popover_kind(element)?.ok_or(DomError::NotSupported)?;
        match kind {
            PopoverKind::Auto => {
                let ancestor = self.open_ancestor(element, PopoverKind::Auto)?;
                self.close_until_hint(None)?;
                self.close_until_auto(ancestor)?;
            }
            PopoverKind::Hint => {
                let ancestor = self.open_ancestor(element, PopoverKind::Hint)?;
                self.close_until_hint(ancestor)?;
            }
            PopoverKind::Manual => {}
        }
        let outcome = self.fire_popover_toggle(element, "beforetoggle", CLOSED, OPEN, true)?;
        if outcome {
            return Ok(());
        }
        self.popover_showing.push(element);
        match kind {
            PopoverKind::Auto => self.auto_popovers.push(element),
            PopoverKind::Hint => self.hint_popovers.push(element),
            PopoverKind::Manual => {}
        }
        self.queue_popover_toggle(element, CLOSED, OPEN);
        Ok(())
    }

    fn hide_inner(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.check_popover(element, true)?;
        let kind = self.popover_kind(element)?;
        if matches!(kind, Some(PopoverKind::Auto) | None) {
            self.close_until_hint(None)?;
            self.close_above_auto(element)?;
        } else if matches!(kind, Some(PopoverKind::Hint)) {
            self.close_above_hint(element)?;
        }
        self.close_one(element)
    }

    fn toggle_inner(&mut self, element: NodeSlot, force: Option<bool>) -> Result<bool, DomError> {
        let open = self.popover_open(element)?;
        match (force, open) {
            (None | Some(false), true) => self.hide_inner(element)?,
            (None | Some(true), false) => self.show_inner(element)?,
            (Some(true), true) | (Some(false), false) => {}
        }
        self.popover_open(element)
    }

    fn check_popover(&self, element: NodeSlot, expect_showing: bool) -> Result<(), DomError> {
        self.require_element(element)?;
        if !self.is_connected(element)? {
            return Err(DomError::InvalidState);
        }
        if self.popover_kind(element)?.is_none() {
            return Err(DomError::NotSupported);
        }
        if self.popover_open(element)? != expect_showing {
            return Err(DomError::InvalidState);
        }
        Ok(())
    }

    pub(crate) fn hide_popovers_until(
        &mut self,
        endpoint: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        while let Some(top) = self.popover_showing.last().copied() {
            if Some(top) == endpoint {
                break;
            }
            self.close_one(top)?;
        }
        Ok(())
    }

    fn close_until_auto(&mut self, endpoint: Option<NodeSlot>) -> Result<(), DomError> {
        while let Some(top) = self.auto_popovers.last().copied() {
            if Some(top) == endpoint {
                break;
            }
            self.close_one(top)?;
        }
        Ok(())
    }

    fn close_until_hint(&mut self, endpoint: Option<NodeSlot>) -> Result<(), DomError> {
        while let Some(top) = self.hint_popovers.last().copied() {
            if Some(top) == endpoint {
                break;
            }
            self.close_one(top)?;
        }
        Ok(())
    }

    fn close_above_auto(&mut self, element: NodeSlot) -> Result<(), DomError> {
        while let Some(top) = self.auto_popovers.last().copied() {
            if top == element {
                break;
            }
            self.close_one(top)?;
        }
        Ok(())
    }

    fn close_above_hint(&mut self, element: NodeSlot) -> Result<(), DomError> {
        while let Some(top) = self.hint_popovers.last().copied() {
            if top == element {
                break;
            }
            self.close_one(top)?;
        }
        Ok(())
    }

    fn close_one(&mut self, element: NodeSlot) -> Result<(), DomError> {
        if !self.popover_showing.contains(&element) {
            return Ok(());
        }
        let _ = self.fire_popover_toggle(element, "beforetoggle", OPEN, CLOSED, false)?;
        self.popover_showing.retain(|slot| *slot != element);
        self.auto_popovers.retain(|slot| *slot != element);
        self.hint_popovers.retain(|slot| *slot != element);
        self.queue_popover_toggle(element, OPEN, CLOSED);
        Ok(())
    }

    fn open_ancestor(
        &self,
        element: NodeSlot,
        kind: PopoverKind,
    ) -> Result<Option<NodeSlot>, DomError> {
        if let Some(ancestor) = self.ancestor_in_parents(element, kind)? {
            return Ok(Some(ancestor));
        }
        let Some(id) = self.attribute(element, "id")?.map(str::to_owned) else {
            return Ok(None);
        };
        let mut invoker = None;
        for index in 0..self.columns.kind.len() {
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            let Some(slot) = self.slot_at(index) else {
                continue;
            };
            if self.attribute(slot, "popovertarget")? == Some(id.as_str()) {
                invoker = Some(slot);
                break;
            }
        }
        let Some(invoker) = invoker else {
            return Ok(None);
        };
        self.ancestor_in_parents(invoker, kind)
    }

    fn ancestor_in_parents(
        &self,
        element: NodeSlot,
        kind: PopoverKind,
    ) -> Result<Option<NodeSlot>, DomError> {
        let mut current = self.parent(element)?;
        while let Some(node) = current {
            if self.popover_showing.contains(&node) && self.popover_kind(node)? == Some(kind) {
                return Ok(Some(node));
            }
            current = self.parent(node)?;
        }
        Ok(None)
    }

    fn within(&self, node: NodeSlot, root: NodeSlot) -> bool {
        if node == root {
            return true;
        }
        let mut current = self.parent(node).ok().flatten();
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(next) = current else {
                return false;
            };
            if next == root {
                return true;
            }
            current = self.parent(next).ok().flatten();
        }
        false
    }

    fn slot_at(&self, index: usize) -> Option<NodeSlot> {
        let generation = *self.columns.generation.get(index)?;
        let index = u32::try_from(index).ok()?;
        Some(NodeSlot::new(index, generation))
    }

    /// Dispatches the event. Returns whether the default was prevented.
    fn fire_popover_toggle(
        &mut self,
        element: NodeSlot,
        name: &'static str,
        old_state: &'static str,
        new_state: &'static str,
        cancelable: bool,
    ) -> Result<bool, DomError> {
        let outcome = self.dispatch(
            element,
            name,
            EventInit {
                bubbles: false,
                cancelable,
                composed: false,
            },
        )?;
        self.popover_log.push(PopoverToggle {
            element,
            name,
            old_state,
            new_state,
            cancelable,
            bubbles: false,
        });
        Ok(outcome.default_prevented)
    }

    fn queue_popover_toggle(
        &mut self,
        element: NodeSlot,
        old_state: &'static str,
        new_state: &'static str,
    ) {
        if let Some(pending) = self
            .popover_pending
            .iter_mut()
            .find(|pending| pending.element == element)
        {
            pending.new_state = new_state;
            if pending.old_state == pending.new_state {
                self.popover_pending
                    .retain(|pending| pending.element != element);
            }
            return;
        }
        self.popover_pending.push(PendingToggle {
            element,
            old_state,
            new_state,
        });
    }
}

fn popover_kind_from_value(value: &str) -> PopoverKind {
    match value {
        "" | "auto" => PopoverKind::Auto,
        "hint" => PopoverKind::Hint,
        _ => PopoverKind::Manual,
    }
}
