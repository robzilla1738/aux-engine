//! Old-address to new-address table for one moving collection.
//!
//! Spec: SPEC.md §9 (Copying Minor Scavenger and Immix opportunistic evacuation).
//!
//! A scavenge or a block evacuation moves cells out of one contiguous address
//! interval, while the pointer-update pass visits every edge of every moved
//! cell. Most of those edges leave the interval (old-space prototypes, realms,
//! functions), so the table keeps the bounds of its keys and rejects them with
//! two integer compares before hashing.

use std::hash::BuildHasherDefault;

use crate::cage::CompressedPtr;
use crate::trusted_space::CellMap;

/// Forwarding addresses recorded while cells are relocated at a safepoint.
#[derive(Debug, Clone)]
pub(crate) struct ForwardingTable {
    map: CellMap<CompressedPtr>,
    min_raw: u32,
    max_raw: u32,
}

impl Default for ForwardingTable {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl ForwardingTable {
    /// Creates a table sized for `capacity` moved cells.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            map: CellMap::with_capacity_and_hasher(capacity, BuildHasherDefault::default()),
            min_raw: u32::MAX,
            max_raw: 0,
        }
    }

    /// Forgets every move but keeps the storage, and makes room for `capacity` moved cells.
    pub(crate) fn reset(&mut self, capacity: usize) {
        self.map.clear();
        self.map.reserve(capacity);
        self.min_raw = u32::MAX;
        self.max_raw = 0;
    }

    /// Records that the cell at `from` now lives at `to`.
    pub(crate) fn insert(&mut self, from: CompressedPtr, to: CompressedPtr) {
        self.min_raw = self.min_raw.min(from.raw());
        self.max_raw = self.max_raw.max(from.raw());
        self.map.insert(from, to);
    }

    /// New address of `ptr`, or `None` when it did not move.
    #[inline]
    pub(crate) fn get(&self, ptr: CompressedPtr) -> Option<CompressedPtr> {
        let raw = ptr.raw();
        if raw < self.min_raw || raw > self.max_raw {
            return None;
        }
        self.map.get(&ptr).copied()
    }

    /// Address of `ptr` after the collection, moved or not.
    #[inline]
    pub(crate) fn resolve(&self, ptr: CompressedPtr) -> CompressedPtr {
        self.get(ptr).unwrap_or(ptr)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::ForwardingTable;
    use crate::cage::CompressedPtr;

    #[test]
    fn moved_cells_resolve_and_everything_else_is_unchanged() -> Result<(), crate::GcError> {
        let at = CompressedPtr::from_offset;
        let mut table = ForwardingTable::with_capacity(2);
        assert!(table.is_empty());
        assert_eq!(table.get(at(64)?), None);
        table.insert(at(128)?, at(4096)?);
        table.insert(at(256)?, at(8192)?);
        assert_eq!(table.len(), 2);
        assert_eq!(table.get(at(128)?), Some(at(4096)?));
        assert_eq!(table.resolve(at(256)?), at(8192)?);
        // Inside the key bounds but never moved, and on both sides of them.
        assert_eq!(table.get(at(192)?), None);
        assert_eq!(table.resolve(at(64)?), at(64)?);
        assert_eq!(table.resolve(at(4096)?), at(4096)?);
        assert_eq!(table.resolve(CompressedPtr::NULL), CompressedPtr::NULL);

        table.reset(1);
        assert!(table.is_empty());
        assert_eq!(table.get(at(128)?), None);
        table.insert(at(64)?, at(256)?);
        assert_eq!(table.get(at(64)?), Some(at(256)?));
        assert_eq!(table.get(at(128)?), None);
        Ok(())
    }
}
