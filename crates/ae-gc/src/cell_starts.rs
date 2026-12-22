//! Object-start map of the cage: which addresses hold a live cell, and of which type.
//!
//! Spec: SPEC.md §5 (checked references into the cage), §9 (Unified GC Metadata).
//!
//! Every checked access has to prove that an address names a live cell of the expected type. The
//! full per-cell record answers that too, but it is a hash probe plus a large entry away. This map
//! keeps the answer in one byte per possible cell address, next to the bytes of the neighbouring
//! cells, so the check costs one load. It lives outside the cage like the rest of Trusted Space.

use crate::cage::{CAGE_ALIGNMENT, CAGE_CHUNK_SIZE, CompressedPtr};
use crate::trusted_space::TypeDescriptorId;

/// Cell addresses covered by one page: exactly one cage chunk.
const PAGE_LEN: usize = CAGE_CHUNK_SIZE / CAGE_ALIGNMENT;

/// No cell starts here.
const EMPTY: u8 = 0;
/// A cell starts here whose descriptor index does not fit the byte.
const WIDE: u8 = 0x7F;
/// Final Remark declared the cell dead; sweep has not reached it yet.
const PENDING_DEATH: u8 = 0x80;

/// What the map knows about one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CellStart {
    /// No live cell starts at the address, or it is waiting to be swept.
    Dead,
    /// A live cell of this type starts at the address.
    Live(TypeDescriptorId),
    /// A live cell starts at the address; its record names the type.
    LiveWide,
}

/// One byte per possible cell address, in pages allocated when a chunk first holds a cell.
///
/// Pages stay allocated, so the map is bounded by one eighth of the cage bytes ever used.
#[derive(Debug, Default)]
pub(crate) struct CellStarts {
    pages: Vec<Option<Box<[u8; PAGE_LEN]>>>,
}

impl CellStarts {
    const fn position(ptr: CompressedPtr) -> (usize, usize) {
        let raw = ptr.raw() as usize;
        (raw / PAGE_LEN, raw % PAGE_LEN)
    }

    #[inline]
    fn byte(&self, ptr: CompressedPtr) -> u8 {
        let (page, slot) = Self::position(ptr);
        match self.pages.get(page) {
            Some(Some(page)) => page[slot],
            _ => EMPTY,
        }
    }

    fn byte_mut(&mut self, ptr: CompressedPtr) -> Option<&mut u8> {
        let (page, slot) = Self::position(ptr);
        self.pages.get_mut(page)?.as_mut()?.get_mut(slot)
    }

    /// Records that a live cell of type `descriptor` starts at `ptr`.
    pub(crate) fn insert(&mut self, ptr: CompressedPtr, descriptor: TypeDescriptorId) {
        let (page, slot) = Self::position(ptr);
        if self.pages.len() <= page {
            self.pages.resize_with(page + 1, || None);
        }
        let tag = u8::try_from(descriptor.0)
            .ok()
            .and_then(|index| index.checked_add(1))
            .filter(|tag| *tag < WIDE)
            .unwrap_or(WIDE);
        self.pages[page].get_or_insert_with(|| Box::new([EMPTY; PAGE_LEN]))[slot] = tag;
    }

    /// Forgets the cell at `ptr`.
    pub(crate) fn remove(&mut self, ptr: CompressedPtr) {
        if let Some(byte) = self.byte_mut(ptr) {
            *byte = EMPTY;
        }
    }

    /// Marks the cell at `ptr` irrevocably dead, so no access can validate it again.
    pub(crate) fn set_pending_death(&mut self, ptr: CompressedPtr) {
        if let Some(byte) = self.byte_mut(ptr)
            && *byte != EMPTY
        {
            *byte |= PENDING_DEATH;
        }
    }

    /// Whether the cell at `ptr` waits to be swept.
    pub(crate) fn is_pending_death(&self, ptr: CompressedPtr) -> bool {
        self.byte(ptr) & PENDING_DEATH != 0
    }

    /// Whether any cell, live or waiting to be swept, starts at `ptr`.
    pub(crate) fn is_occupied(&self, ptr: CompressedPtr) -> bool {
        self.byte(ptr) != EMPTY
    }

    /// Looks up the live cell that starts exactly at `ptr`.
    #[inline]
    pub(crate) fn get(&self, ptr: CompressedPtr) -> CellStart {
        match self.byte(ptr) {
            EMPTY | PENDING_DEATH.. => CellStart::Dead,
            WIDE => CellStart::LiveWide,
            tag => CellStart::Live(TypeDescriptorId(u32::from(tag) - 1)),
        }
    }

    /// Number of recorded cells. Reads the whole map.
    pub(crate) fn occupied_count(&self) -> usize {
        self.pages
            .iter()
            .flatten()
            .map(|page| page.iter().filter(|byte| **byte != EMPTY).count())
            .sum()
    }

    pub(crate) fn clear(&mut self) {
        self.pages.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_resolve_exactly_and_dead_cells_do_not() {
        let mut starts = CellStarts::default();
        let first = CompressedPtr::from_raw(4096);
        let distant = CompressedPtr::from_raw(u32::MAX);
        starts.insert(first, TypeDescriptorId(0));
        starts.insert(distant, TypeDescriptorId(125));
        assert_eq!(starts.get(first), CellStart::Live(TypeDescriptorId(0)));
        assert_eq!(starts.get(distant), CellStart::Live(TypeDescriptorId(125)));
        for neighbour in [4095, 4097, 0, u32::MAX - 1] {
            assert_eq!(
                starts.get(CompressedPtr::from_raw(neighbour)),
                CellStart::Dead
            );
        }
        assert_eq!(starts.occupied_count(), 2);

        starts.set_pending_death(first);
        assert_eq!(starts.get(first), CellStart::Dead);
        assert!(starts.is_occupied(first) && starts.is_pending_death(first));
        starts.remove(first);
        assert!(!starts.is_occupied(first));
    }

    #[test]
    fn descriptors_beyond_the_byte_fall_back_to_the_record() {
        let mut starts = CellStarts::default();
        for index in [126, 127, 255, u32::MAX] {
            let ptr = CompressedPtr::from_raw(64);
            starts.insert(ptr, TypeDescriptorId(index));
            assert_eq!(starts.get(ptr), CellStart::LiveWide);
        }
    }

    #[test]
    fn pending_death_needs_a_cell() {
        let mut starts = CellStarts::default();
        let ptr = CompressedPtr::from_raw(8);
        starts.set_pending_death(ptr);
        assert!(!starts.is_occupied(ptr) && !starts.is_pending_death(ptr));
    }
}
