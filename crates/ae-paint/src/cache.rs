//! NodeSlot-keyed cached per-box display lists.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` cached display items; unchanged boxes reuse
//! cached display items).

use std::collections::HashMap;

use ae_base::NodeSlot;

use crate::display::{DisplayItem, DisplayList};

/// Cache entry version used for invalidation and compositor damage decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheVersion(pub u64);

/// Cached display items generated for one layout box.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedBoxDisplayItems {
    /// Owning generational node slot.
    pub node: NodeSlot,
    /// Monotonic cache version.
    pub version: CacheVersion,
    /// Owned cached items. Every item must carry the same `node`.
    pub items: Vec<DisplayItem>,
}

/// Generational `NodeSlot`-keyed display-list cache.
///
/// Because [`NodeSlot`] embeds a generation counter, stale entries from recycled
/// layout boxes cannot collide with live entries.
#[derive(Debug, Default)]
pub struct DisplayListCache {
    entries: HashMap<NodeSlot, CachedBoxDisplayItems>,
    next_version: u64,
}

impl DisplayListCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_version: 1,
        }
    }

    /// Inserts or replaces cached items for `node` and returns their new version.
    ///
    /// Items whose `node` differs from the key are filtered out rather than
    /// allowing cross-box cache poisoning from a compromised or buggy paint caller.
    pub fn insert(&mut self, node: NodeSlot, items: Vec<DisplayItem>) -> CacheVersion {
        let version = CacheVersion(self.next_version);
        self.next_version = self.next_version.saturating_add(1);
        let items = items.into_iter().filter(|item| item.node == node).collect();
        self.entries.insert(
            node,
            CachedBoxDisplayItems {
                node,
                version,
                items,
            },
        );
        version
    }

    /// Returns cached items for a live slot.
    #[must_use]
    pub fn get(&self, node: NodeSlot) -> Option<&CachedBoxDisplayItems> {
        self.entries.get(&node)
    }

    /// Invalidates one box. Returns true if an entry existed.
    pub fn invalidate(&mut self, node: NodeSlot) -> bool {
        self.entries.remove(&node).is_some()
    }

    /// Removes entries not present in `live_slots`, preserving cache reuse for
    /// unchanged live boxes.
    pub fn retain_live(&mut self, live_slots: &[NodeSlot]) {
        self.entries
            .retain(|slot, _| live_slots.iter().any(|live| live == slot));
    }

    /// Builds a paint-order display list from cache entries in caller-supplied order.
    ///
    /// Missing boxes contribute no items, allowing incremental invalidation while
    /// paint recording is in progress.
    #[must_use]
    pub fn build_display_list(&self, paint_order: &[NodeSlot]) -> DisplayList {
        let mut items = Vec::new();
        for slot in paint_order {
            if let Some(entry) = self.entries.get(slot) {
                items.extend(entry.items.iter().cloned());
            }
        }
        DisplayList { items }
    }

    /// Number of cached boxes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when no boxes are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
