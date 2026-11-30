//! Bump-allocated generational nursery with From/To survivor semi-spaces and remembered set.
//!
//! Spec: SPEC.md §9 (Generational Bump-Allocated Nursery & Copying Minor Scavenger).
//!
//! New allocations bump contiguously through From-Space inside the 32 GiB cage.
//! During a minor scavenge, live nursery objects are evacuated into To-Space (for
//! objects below `tenure_age`) or promoted directly to Old Space (Immix), forwarding
//! pointers are recorded in Trusted Space, remembered old-to-young references are updated,
//! dead nursery objects are finalized, and From/To semi-spaces swap in microseconds.

use std::collections::BTreeSet;

use crate::cage::{CAGE_ALIGNMENT, CAGE_CHUNK_SIZE, CompressedPtr, HeapCage, align_up};
use crate::error::GcError;

/// Granularity of the generational card table (512 bytes per card).
pub const CARD_SHIFT: u32 = 9;
/// Byte size covered by one generational card table entry.
pub const CARD_SIZE: usize = 1 << CARD_SHIFT;

/// One semi-space inside the nursery region of the 32 GiB cage.
#[derive(Debug, Clone)]
pub(crate) struct SemiSpace {
    base_offset: usize,
    capacity: usize,
    cursor: usize,
    committed_end: usize,
}

impl SemiSpace {
    const fn new(base_offset: usize, capacity: usize) -> Self {
        Self {
            base_offset,
            capacity,
            cursor: base_offset,
            committed_end: base_offset,
        }
    }

    pub(crate) const fn base_offset(&self) -> usize {
        self.base_offset
    }

    pub(crate) const fn end_offset(&self) -> usize {
        self.base_offset + self.capacity
    }

    pub(crate) const fn used_bytes(&self) -> usize {
        self.cursor - self.base_offset
    }

    pub(crate) const fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn try_bump_alloc(
        &mut self,
        cage: &mut HeapCage,
        size: usize,
        align: usize,
    ) -> Result<Option<CompressedPtr>, GcError> {
        let eff_align = align.max(CAGE_ALIGNMENT);
        let eff_size = size.max(CAGE_ALIGNMENT);
        let Some(aligned) = align_up(self.cursor, eff_align) else {
            return Ok(None);
        };
        let Some(next_cursor) = aligned.checked_add(eff_size) else {
            return Ok(None);
        };
        if next_cursor > self.end_offset() {
            return Ok(None);
        }

        if next_cursor > self.committed_end {
            let commit_target = align_up(next_cursor, CAGE_CHUNK_SIZE)
                .unwrap_or(self.end_offset())
                .min(self.end_offset());
            let commit_len = commit_target - self.committed_end;
            if commit_len > 0 {
                cage.commit_range(self.committed_end, commit_len)?;
                self.committed_end = commit_target;
            }
        }

        self.cursor = next_cursor;
        let ptr = CompressedPtr::from_offset(aligned)?;
        Ok(Some(ptr))
    }

    pub(crate) fn reset(&mut self, cage: &mut HeapCage, release_excess_pages: bool) -> Result<(), GcError> {
        self.cursor = self.base_offset;
        if release_excess_pages && self.committed_end > self.base_offset + CAGE_CHUNK_SIZE {
            // Keep one hot chunk warm for immediate bump allocation; release the rest via madvise.
            let release_start = self.base_offset + CAGE_CHUNK_SIZE;
            let release_len = self.committed_end - release_start;
            cage.decommit_range(release_start, release_len)?;
            self.committed_end = release_start;
        }
        Ok(())
    }
}

/// Generational card table + precise remembered object set tracking old-to-young references.
#[derive(Debug, Default)]
pub(crate) struct RememberedSet {
    dirty_cards: BTreeSet<usize>,
    old_owners: BTreeSet<CompressedPtr>,
}

impl RememberedSet {
    pub(crate) const fn new() -> Self {
        Self {
            dirty_cards: BTreeSet::new(),
            old_owners: BTreeSet::new(),
        }
    }

    /// Records an old-space object whose `GcField` was updated to point into the nursery.
    pub(crate) fn record_old_to_young(&mut self, owner: CompressedPtr) {
        if let Some(off) = owner.offset() {
            self.dirty_cards.insert(off >> CARD_SHIFT);
            self.old_owners.insert(owner);
        }
    }

    /// Returns all currently remembered old-space owners.
    pub(crate) fn owners(&self) -> impl Iterator<Item = CompressedPtr> + '_ {
        self.old_owners.iter().copied()
    }

    /// Number of dirty 512-byte cards currently marked.
    pub(crate) fn dirty_card_count(&self) -> usize {
        self.dirty_cards.len()
    }

    /// Number of remembered old-space owner objects.
    pub(crate) fn owner_count(&self) -> usize {
        self.old_owners.len()
    }

    /// Clears the card table and remembered owners (rebuilt after minor scavenge if needed).
    pub(crate) fn clear(&mut self) {
        self.dirty_cards.clear();
        self.old_owners.clear();
    }

    /// Removes a swept or relocated old-space owner.
    pub(crate) fn remove(&mut self, owner: CompressedPtr) {
        self.old_owners.remove(&owner);
    }

    /// Replaces the remembered set with a freshly rebuilt set of old owners.
    pub(crate) fn replace_owners(&mut self, new_owners: BTreeSet<CompressedPtr>) {
        self.dirty_cards.clear();
        for &owner in &new_owners {
            if let Some(off) = owner.offset() {
                self.dirty_cards.insert(off >> CARD_SHIFT);
            }
        }
        self.old_owners = new_owners;
    }
}

/// Dual-semispace bump-allocated nursery with generational tenuring threshold.
#[derive(Debug)]
pub(crate) struct NurserySpace {
    from_space: SemiSpace,
    to_space: SemiSpace,
    region_start: usize,
    region_end: usize,
    tenure_age: u8,
    max_nursery_object_size: usize,
    remembered: RememberedSet,
}

impl NurserySpace {
    /// Initializes a From/To nursery pair inside `[base_offset, base_offset + 2 * semi_space_bytes)`.
    pub(crate) const fn new(
        base_offset: usize,
        semi_space_bytes: usize,
        tenure_age: u8,
    ) -> Self {
        let from_space = SemiSpace::new(base_offset, semi_space_bytes);
        let to_space = SemiSpace::new(base_offset + semi_space_bytes, semi_space_bytes);
        let max_obj = if semi_space_bytes / 8 > 4096 {
            4096
        } else {
            semi_space_bytes / 8
        };
        Self {
            from_space,
            to_space,
            region_start: base_offset,
            region_end: base_offset + semi_space_bytes * 2,
            tenure_age,
            max_nursery_object_size: max_obj,
            remembered: RememberedSet::new(),
        }
    }

    pub(crate) const fn region_end(&self) -> usize {
        self.region_end
    }

    pub(crate) const fn tenure_age(&self) -> u8 {
        self.tenure_age
    }

    pub(crate) const fn max_object_size(&self) -> usize {
        self.max_nursery_object_size
    }

    pub(crate) const fn from_used_bytes(&self) -> usize {
        self.from_space.used_bytes()
    }

    pub(crate) const fn semi_space_capacity(&self) -> usize {
        self.from_space.capacity()
    }

    /// Returns `true` if `ptr` lies inside either nursery semi-space.
    pub(crate) fn contains(&self, ptr: CompressedPtr) -> bool {
        ptr.offset()
            .is_some_and(|off| off >= self.region_start && off < self.region_end)
    }

    /// Returns `true` if `ptr` lies in the currently active From-Space.
    pub(crate) fn in_from_space(&self, ptr: CompressedPtr) -> bool {
        ptr.offset().is_some_and(|off| {
            off >= self.from_space.base_offset() && off < self.from_space.end_offset()
        })
    }

    /// Attempts fast bump allocation inside From-Space. Returns `Ok(None)` when full or too large.
    pub(crate) fn try_alloc(
        &mut self,
        cage: &mut HeapCage,
        size: usize,
        align: usize,
    ) -> Result<Option<CompressedPtr>, GcError> {
        if size > self.max_nursery_object_size {
            return Ok(None);
        }
        self.from_space.try_bump_alloc(cage, size, align)
    }

    /// Allocates a survivor slot inside To-Space during minor scavenge.
    pub(crate) fn try_alloc_survivor(
        &mut self,
        cage: &mut HeapCage,
        size: usize,
        align: usize,
    ) -> Result<Option<CompressedPtr>, GcError> {
        self.to_space.try_bump_alloc(cage, size, align)
    }

    /// Resets the evacuated From-Space and swaps From <-> To semi-spaces.
    pub(crate) fn finish_scavenge(
        &mut self,
        cage: &mut HeapCage,
        release_excess_pages: bool,
    ) -> Result<(), GcError> {
        self.from_space.reset(cage, release_excess_pages)?;
        std::mem::swap(&mut self.from_space, &mut self.to_space);
        Ok(())
    }

    /// Returns `true` when From-Space usage has exceeded the minor-GC trigger threshold (75%).
    pub(crate) const fn should_scavenge(&self) -> bool {
        self.from_space.used_bytes() * 4 >= self.from_space.capacity() * 3
    }

    pub(crate) const fn remembered(&self) -> &RememberedSet {
        &self.remembered
    }

    pub(crate) const fn remembered_mut(&mut self) -> &mut RememberedSet {
        &mut self.remembered
    }
}
