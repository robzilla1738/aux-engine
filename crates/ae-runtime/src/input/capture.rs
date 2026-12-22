//! Pointer capture state machine (Pointer Events 3 §9.1).

use std::collections::BTreeMap;

use ae_base::NodeSlot;

/// Capture transition events emitted before the next pointer event dispatches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureTransition {
    /// Element that lost active pointer capture, if any.
    pub lost: Option<NodeSlot>,
    /// Element that gained active pointer capture, if any.
    pub got: Option<NodeSlot>,
}

/// Per-view pointer capture table mapping `pointer_id` to active and pending
/// capture targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PointerCaptureTable {
    active: BTreeMap<i32, NodeSlot>,
    pending: BTreeMap<i32, Option<NodeSlot>>,
}

impl PointerCaptureTable {
    /// Empty capture table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    /// Requests pending pointer capture for `pointer_id` onto `target`.
    ///
    /// Takes effect when [`Self::process_pending`] runs before the next
    /// pointer event (Pointer Events 3 §9.1).
    pub fn set_pending(&mut self, pointer_id: i32, target: NodeSlot) {
        self.pending.insert(pointer_id, Some(target));
    }

    /// Schedules release of `pointer_id`'s capture on the next transition.
    pub fn release_pending(&mut self, pointer_id: i32) {
        if self.active.contains_key(&pointer_id) || self.pending.contains_key(&pointer_id) {
            self.pending.insert(pointer_id, None);
        }
    }

    /// Active capture target for `pointer_id`, if any.
    #[must_use]
    pub fn active_target(&self, pointer_id: i32) -> Option<NodeSlot> {
        self.active.get(&pointer_id).copied()
    }

    /// Whether `target` currently holds active or pending capture for `pointer_id`.
    #[must_use]
    pub fn has_capture(&self, pointer_id: i32, target: NodeSlot) -> bool {
        if let Some(pending) = self.pending.get(&pointer_id) {
            return *pending == Some(target);
        }
        self.active.get(&pointer_id).copied() == Some(target)
    }

    /// Whether any pointer is currently captured.
    #[must_use]
    pub fn is_any_captured(&self) -> bool {
        !self.active.is_empty()
    }

    /// Applies any pending capture update for `pointer_id` (Pointer Events 3 §9.1.4).
    pub fn process_pending(&mut self, pointer_id: i32) -> CaptureTransition {
        let Some(next) = self.pending.remove(&pointer_id) else {
            return CaptureTransition::default();
        };
        let prev = self.active.get(&pointer_id).copied();
        if prev == next {
            return CaptureTransition::default();
        }
        match next {
            Some(target) => {
                self.active.insert(pointer_id, target);
            }
            None => {
                self.active.remove(&pointer_id);
            }
        }
        CaptureTransition {
            lost: prev,
            got: next,
        }
    }

    /// Implicitly releases capture for `pointer_id` on `pointerup` / `pointercancel`.
    pub fn release_implicit(&mut self, pointer_id: i32) -> Option<NodeSlot> {
        self.pending.remove(&pointer_id);
        self.active.remove(&pointer_id)
    }

    /// Revokes all active and pending captures referencing a removed or destroyed node.
    pub fn revoke_node(&mut self, node: NodeSlot) -> Vec<(i32, NodeSlot)> {
        let mut released = Vec::new();
        self.pending.retain(|_, target| *target != Some(node));
        self.active.retain(|&id, target| {
            if *target == node {
                released.push((id, *target));
                false
            } else {
                true
            }
        });
        released
    }

    /// Clears all captures (view destroy, navigation commit, or cancel all).
    pub fn clear(&mut self) -> Vec<(i32, NodeSlot)> {
        self.pending.clear();
        let released: Vec<_> = self.active.iter().map(|(&id, &t)| (id, t)).collect();
        self.active.clear();
        released
    }
}
