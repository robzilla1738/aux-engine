//! Named slot assignment for one immutable view of a DOM tree.
//! Spec: WHATWG DOM §4.2.2.3–4, CSS Shadow 1 §3.2.5 and §4.1.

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

impl SlotAssignments {
    /// Resolve every slot before selector matching. In shadow-including order
    /// a slot can be visited *before* a slot assigned to it. Selectors can
    /// also test a later sibling or a descendant while matching an ancestor.
    ///
    /// Spec: WHATWG DOM §4.2.2.3 (finding slottables).
    ///
    /// # Errors
    /// Returns a DOM error for stale or inconsistent tree links.
    pub fn collect(document: &Document, scope: NodeSlot) -> Result<Self, DomError> {
        let mut slots = Self::default();
        let mut waiting = HashMap::<NodeSlot, HashMap<&str, Vec<NodeSlot>>>::new();
        let root = document.shadow_including_root(scope)?;
        document.visit_shadow_tree(root, |node, owner| {
            if let Some(shadow) = document.shadow_root_for_rendering(node)?
                && document.shadow_options(shadow)?.slot_assignment == SlotAssignmentMode::Named
            {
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
            if let Some(host) = owner
                && document.html_local_name(node)? == Some("slot")
            {
                slots.owner.insert(node, host);
                let name = document.attribute(node, "name")?.unwrap_or_default();
                // Only the first slot with this name in this tree receives nodes.
                if let Some(assigned) = waiting.get_mut(&host).and_then(|names| names.remove(name))
                {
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
