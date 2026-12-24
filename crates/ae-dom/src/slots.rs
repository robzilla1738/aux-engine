//! Named and manual slot assignment for one immutable view of a DOM tree.
//! Spec: WHATWG DOM §4.2.2.3–5, WHATWG HTML §4.12.4, CSS Shadow 1 §3.2.5 and §4.1.

use std::cell::OnceCell;
use std::collections::HashMap;

use ae_base::NodeSlot;

use crate::{Document, DomError, SlotAssignmentMode};

/// Direct assignment in both directions, plus fallback children for slots
/// encountered during reprojection. Rebuild after mutating the tree.
#[derive(Debug, Default)]
pub struct SlotAssignments {
    assigned: HashMap<NodeSlot, Vec<NodeSlot>>,
    slot_of: HashMap<NodeSlot, NodeSlot>,
    fallback: HashMap<NodeSlot, Vec<NodeSlot>>,
    fallback_of: HashMap<NodeSlot, NodeSlot>,
    owner: HashMap<NodeSlot, NodeSlot>,
}

impl Document {
    /// Assigns `nodes` to `slot` (`HTMLSlotElement.prototype.assign(...nodes)`).
    ///
    /// Spec: WHATWG HTML §4.12.4. Removes any supplied node from any previous
    /// slot's manual assignment list and records the deduplicated list on `slot`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `<slot>`
    /// or when any entry of `nodes` is neither an `Element` nor a `Text` node.
    pub fn assign_slot(&mut self, slot: NodeSlot, nodes: &[NodeSlot]) -> Result<(), DomError> {
        if self.html_local_name(slot)? != Some("slot") {
            return Err(DomError::TypeMismatch);
        }
        let mut dedup = Vec::with_capacity(nodes.len());
        for &node in nodes {
            if !matches!(self.node_type(node)?, 1 | 3) {
                return Err(DomError::TypeMismatch);
            }
            if !dedup.contains(&node) {
                dedup.push(node);
            }
        }
        let old_nodes = self
            .manual_slot_assignments
            .get(&slot)
            .cloned()
            .unwrap_or_default();
        let mut affected = Vec::new();
        for (&other_slot, list) in &mut self.manual_slot_assignments {
            if other_slot == slot {
                continue;
            }
            if list.iter().any(|n| dedup.contains(n)) {
                let prev = list.clone();
                list.retain(|n| !dedup.contains(n));
                affected.push((other_slot, prev, list.clone()));
            }
        }
        self.manual_slot_assignments
            .retain(|_, list| !list.is_empty());
        if dedup.is_empty() {
            self.manual_slot_assignments.remove(&slot);
        } else {
            self.manual_slot_assignments.insert(slot, dedup.clone());
        }
        for (other_slot, prev, next) in affected {
            self.record_delta(crate::DomDelta::SlotAssigned {
                slot: other_slot,
                old_nodes: prev,
                new_nodes: next,
            });
        }
        if old_nodes != dedup {
            self.record_delta(crate::DomDelta::SlotAssigned {
                slot,
                old_nodes,
                new_nodes: dedup,
            });
        }
        Ok(())
    }

    /// Manually assigned candidate slottables recorded for `slot`.
    #[must_use]
    pub fn manual_slot_assignment(&self, slot: NodeSlot) -> &[NodeSlot] {
        self.manual_slot_assignments
            .get(&slot)
            .map_or(&[], Vec::as_slice)
    }

    /// Returns the slot that `node` is assigned to (`Element.assignedSlot` /
    /// `Text.assignedSlot`, WHATWG DOM §4.2.2).
    ///
    /// Spec: the slot assignment is computed from the shadow-including tree
    /// containing `node`; a node outside any shadow tree answers `None`.
    ///
    /// # Errors
    /// Returns a DOM error for stale or inconsistent tree links.
    pub fn assigned_slot_node(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let assignments = SlotAssignments::collect(self, node)?;
        Ok(assignments.assigned_slot(node))
    }

    /// The parent of `node` in the flat tree: its assigned slot when it is a
    /// child of a shadow host, and the host for a child of a shadow root.
    ///
    /// `slots` is filled from the whole document the first time a slotted node
    /// is asked about, so one cell serves a walk of an unchanging tree.
    ///
    /// Spec: CSS Scoping 1 §3.2 (flat tree).
    ///
    /// # Errors
    /// Returns a DOM error for stale or inconsistent tree links.
    pub fn flat_tree_parent(
        &self,
        node: NodeSlot,
        slots: &OnceCell<SlotAssignments>,
    ) -> Result<Option<NodeSlot>, DomError> {
        let Some(parent) = self.parent(node)? else {
            return Ok(None);
        };
        if let Some(host) = self.shadow_host(parent)? {
            return Ok(Some(host));
        }
        if self.node_type(parent)? == 1 && self.shadow_root_for_rendering(parent)?.is_some() {
            if let Some(assignments) = slots.get() {
                return Ok(assignments.assigned_slot(node));
            }
            let collected = SlotAssignments::collect(self, self.root())?;
            return Ok(slots.get_or_init(|| collected).assigned_slot(node));
        }
        Ok(Some(parent))
    }

    /// Returns `HTMLSlotElement.assignedNodes({ flatten })` for `slot`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `<slot>`.
    pub fn slot_assigned_nodes(
        &self,
        slot: NodeSlot,
        flatten: bool,
    ) -> Result<Vec<NodeSlot>, DomError> {
        if self.html_local_name(slot)? != Some("slot") {
            return Err(DomError::TypeMismatch);
        }
        let assignments = SlotAssignments::collect(self, slot)?;
        Ok(assignments.assigned_nodes_list(slot, flatten))
    }

    /// Returns `HTMLSlotElement.assignedElements({ flatten })` for `slot`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `slot` is not an HTML `<slot>`.
    pub fn slot_assigned_elements(
        &self,
        slot: NodeSlot,
        flatten: bool,
    ) -> Result<Vec<NodeSlot>, DomError> {
        let nodes = self.slot_assigned_nodes(slot, flatten)?;
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            if self.node_type(node)? == 1 {
                out.push(node);
            }
        }
        Ok(out)
    }
}

impl SlotAssignments {
    /// Resolve every slot before selector matching. In shadow-including order
    /// a slot can be visited *before* a slot assigned to it. Selectors can
    /// also test a later sibling or a descendant while matching an ancestor.
    ///
    /// Spec: WHATWG DOM §4.2.2.3–4 (finding slottables for named and manual modes).
    ///
    /// # Errors
    /// Returns a DOM error for stale or inconsistent tree links.
    pub fn collect(document: &Document, scope: NodeSlot) -> Result<Self, DomError> {
        let mut slots = Self::default();
        let mut waiting = HashMap::<NodeSlot, HashMap<&str, Vec<NodeSlot>>>::new();
        let mut manual_hosts = HashMap::<NodeSlot, bool>::new();
        let root = document.shadow_including_root(scope)?;
        document.visit_shadow_tree(root, |node, owner| {
            if let Some(shadow) = document.shadow_root_for_rendering(node)? {
                match document.shadow_options(shadow)?.slot_assignment {
                    SlotAssignmentMode::Named => {
                        let names = waiting.entry(node).or_default();
                        for child in document.children(node) {
                            let name = match document.node_type(child)? {
                                1 => document.attribute(child, "slot")?.unwrap_or_default(),
                                3 => "",
                                _ => continue,
                            };
                            names.entry(name).or_default().push(child);
                        }
                    }
                    SlotAssignmentMode::Manual => {
                        manual_hosts.insert(node, true);
                    }
                }
            }
            if let Some(host) = owner
                && document.html_local_name(node)? == Some("slot")
            {
                slots.owner.insert(node, host);
                let assigned_opt = if manual_hosts.get(&host).copied().unwrap_or(false) {
                    let mut valid = Vec::new();
                    for &candidate in document.manual_slot_assignment(node) {
                        if matches!(document.node_type(candidate), Ok(1 | 3))
                            && document.parent(candidate)? == Some(host)
                            && !slots.slot_of.contains_key(&candidate)
                        {
                            valid.push(candidate);
                        }
                    }
                    (!valid.is_empty()).then_some(valid)
                } else {
                    let name = document.attribute(node, "name")?.unwrap_or_default();
                    // Only the first slot with this name in this tree receives nodes.
                    waiting.get_mut(&host).and_then(|names| names.remove(name))
                };
                if let Some(assigned) = assigned_opt {
                    slots
                        .slot_of
                        .extend(assigned.iter().map(|&child| (child, node)));
                    slots.assigned.insert(node, assigned);
                } else {
                    let mut fallback = Vec::new();
                    for child in document.children(node) {
                        if matches!(document.node_type(child)?, 1 | 3) {
                            slots.fallback_of.insert(child, node);
                            fallback.push(child);
                        }
                    }
                    // Even an empty slot must be recognized when reprojected.
                    slots.fallback.insert(node, fallback);
                }
            }
            Ok(())
        })?;
        Ok(slots)
    }

    /// Direct slot for inheritance, before flattening.
    #[must_use]
    pub fn assigned_slot(&self, node: NodeSlot) -> Option<NodeSlot> {
        self.slot_of.get(&node).copied()
    }

    /// Spec: WHATWG DOM §4.2.2.3 & §4.2.2.5 (`assignedNodes` with optional `{ flatten }`).
    #[must_use]
    pub fn assigned_nodes_list(&self, slot: NodeSlot, flatten: bool) -> Vec<NodeSlot> {
        if !self.owner.contains_key(&slot) {
            return Vec::new();
        }
        if !flatten {
            return self.assigned.get(&slot).cloned().unwrap_or_default();
        }
        let Some(initial) = self
            .assigned
            .get(&slot)
            .or_else(|| self.fallback.get(&slot))
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut pending = vec![initial.iter()];
        while let Some(nodes) = pending.last_mut() {
            let Some(&node) = nodes.next() else {
                pending.pop();
                continue;
            };
            if self.owner.contains_key(&node)
                && let Some(nested) = self
                    .assigned
                    .get(&node)
                    .or_else(|| self.fallback.get(&node))
            {
                pending.push(nested.iter());
            } else {
                out.push(node);
            }
        }
        out
    }

    /// Spec: CSS Shadow 1 §3.2.4. Each (slot, host) exposing this element via
    /// `::slotted()`, from direct assignment to deepest reprojection.
    /// Projecting slots are replaced by their flattened contents. Fallback
    /// contributes to later projections but not to its own slot.
    pub fn exposing_slots(
        &self,
        node: NodeSlot,
    ) -> impl Iterator<Item = (NodeSlot, NodeSlot)> + '_ {
        let is_projection = self.assigned.contains_key(&node) || self.fallback.contains_key(&node);
        let mut cursor = (!is_projection).then_some(node);
        std::iter::from_fn(move || {
            while let Some(child) = cursor {
                if let Some(slot) = self.assigned_slot(child) {
                    cursor = Some(slot);
                    return Some((slot, *self.owner.get(&slot)?));
                }
                cursor = self.fallback_of.get(&child).copied();
            }
            None
        })
    }

    /// Consume the snapshot, keeping only the distribution used by layout.
    #[must_use]
    pub fn into_assigned_nodes(self) -> HashMap<NodeSlot, Vec<NodeSlot>> {
        self.assigned
    }

    /// Spec: CSS Shadow 1 §3.2.5 and WHATWG DOM §4.2.2.3. The queried slot's
    /// own fallback is not an assignment. When an assigned node is itself
    /// a slot in a shadow tree, flatten its assignments or fallback instead.
    /// Use an explicit stack so deep reprojection never recurses.
    pub fn any_flattened(&self, slot: NodeSlot, mut test: impl FnMut(NodeSlot) -> bool) -> bool {
        let Some(assigned) = self.assigned.get(&slot) else {
            return false;
        };
        let mut pending = vec![assigned.iter()];
        while let Some(nodes) = pending.last_mut() {
            let Some(node) = nodes.next() else {
                pending.pop();
                continue;
            };
            if let Some(nested) = self.assigned.get(node).or_else(|| self.fallback.get(node)) {
                pending.push(nested.iter());
            } else if test(*node) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use ae_base::NodeSlot;
    use ae_html::{ShadowRootMode, SlotAssignmentMode};

    use super::SlotAssignments;
    use crate::{Document, DomError, ShadowOptions};

    fn open_shadow() -> ShadowOptions {
        ShadowOptions {
            mode: ShadowRootMode::Open,
            delegates_focus: false,
            slot_assignment: SlotAssignmentMode::Named,
            clonable: false,
            serializable: false,
        }
    }

    /// Host with a shadow tree containing `slot`; returns `(host, root, slot)`.
    fn host_with_slot(document: &mut Document) -> Result<(NodeSlot, NodeSlot, NodeSlot), DomError> {
        let host = document.create_element("div")?;
        let root = document.attach_shadow(host, open_shadow())?;
        let slot = document.create_element("slot")?;
        document.append_child(root, slot)?;
        Ok((host, root, slot))
    }

    #[test]
    fn flattened_visits_assigned_text_and_ignores_fallback() -> Result<(), DomError> {
        // Spec: CSS Shadow 1 §3.2.5 — the slot's own fallback content is not an
        // assignment, and a text slottable (even a whitespace and even an empty one)
        // is a flattened slottable.
        let mut document = Document::new()?;
        let (host, _root, slot) = host_with_slot(&mut document)?;
        let assignments = SlotAssignments::collect(&document, slot)?;
        assert!(!assignments.any_flattened(slot, |_| true));

        let fallback = document.create_element("span")?;
        document.append_child(slot, fallback)?;
        let assignments = SlotAssignments::collect(&document, slot)?;
        assert!(!assignments.any_flattened(slot, |_| true));

        let empty_text = document.create_text("")?;
        document.append_child(host, empty_text)?;
        let assignments = SlotAssignments::collect(&document, slot)?;
        let mut visited = Vec::new();
        assert!(assignments.any_flattened(slot, |node| {
            visited.push(node);
            true
        }));
        assert_eq!(visited, vec![empty_text]);
        Ok(())
    }

    #[test]
    fn flattened_skips_an_empty_nested_slot_and_keeps_its_host_a_slottable() -> Result<(), DomError>
    {
        // Spec: CSS Shadow 1 §3.2.5 with WHATWG DOM §4.2.2.3 — a slottable that is
        // itself a slot flattens to its own assigned nodes (or fallback). An empty
        // nested slot therefore contributes nothing to the projecting slot, while the
        // element that hosts it stays an ordinary slottable.
        let mut document = Document::new()?;
        let outer = document.create_element("div")?;
        let outer_root = document.attach_shadow(outer, open_shadow())?;
        let projection = document.create_element("slot")?;
        document.append_child(outer_root, projection)?;

        let inner = document.create_element("div")?;
        document.append_child(outer, inner)?;
        let inner_root = document.attach_shadow(inner, open_shadow())?;
        let inner_slot = document.create_element("slot")?;
        document.append_child(inner_root, inner_slot)?;

        // The inner slot has nothing assigned and no fallback: `:has-slotted` is false.
        let assignments = SlotAssignments::collect(&document, inner_slot)?;
        assert!(!assignments.any_flattened(inner_slot, |_| true));

        // The projecting slot still exposes the inner host, which is a slottable.
        let assignments = SlotAssignments::collect(&document, projection)?;
        let mut visited = Vec::new();
        assert!(assignments.any_flattened(projection, |node| {
            visited.push(node);
            true
        }));
        assert_eq!(visited, vec![inner]);

        // A `<slot>` in the *light* tree carries no assignments of its own, so it is
        // an ordinary leaf slottable rather than a projection point.
        let nested = document.create_element("slot")?;
        document.append_child(inner, nested)?;
        let item = document.create_element("em")?;
        document.append_child(nested, item)?;
        let assignments = SlotAssignments::collect(&document, inner_slot)?;
        let mut visited = Vec::new();
        assert!(assignments.any_flattened(inner_slot, |node| {
            visited.push(node);
            true
        }));
        assert_eq!(visited, vec![nested]);
        Ok(())
    }

    #[test]
    fn flattened_is_empty_for_a_manual_slot_until_assign_is_called() -> Result<(), DomError> {
        // Spec: WHATWG HTML §4.12.4 — in manual mode the host's children are not
        // candidates until `assign()` lists them, so `:has-slotted` stays false.
        let mut document = Document::new()?;
        let host = document.create_element("div")?;
        let root = document.attach_shadow(
            host,
            ShadowOptions {
                slot_assignment: SlotAssignmentMode::Manual,
                ..open_shadow()
            },
        )?;
        let slot = document.create_element("slot")?;
        document.append_child(root, slot)?;
        let child = document.create_element("span")?;
        document.append_child(host, child)?;

        let assignments = SlotAssignments::collect(&document, slot)?;
        assert!(!assignments.any_flattened(slot, |_| true));

        document.assign_slot(slot, &[child])?;
        let assignments = SlotAssignments::collect(&document, slot)?;
        let mut visited = Vec::new();
        assert!(assignments.any_flattened(slot, |node| {
            visited.push(node);
            true
        }));
        assert_eq!(visited, vec![child]);
        Ok(())
    }
}
