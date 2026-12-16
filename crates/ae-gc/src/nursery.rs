//! Bump-allocated generational nursery with From/To survivor semi-spaces and remembered set.
//!
//! Spec: SPEC.md §9 (Generational Bump-Allocated Nursery & Copying Minor Scavenger).
//!
//! New allocations bump contiguously through From-Space inside the 32 GiB cage.
//! During a minor scavenge, live nursery objects are evacuated into To-Space (for
//! objects below `tenure_age`) or promoted directly to Old Space (Immix), forwarding
//! pointers are recorded in Trusted Space, remembered old-to-young references are updated,
//! dead nursery objects are finalized, and From/To semi-spaces swap in microseconds.

use std::collections::{BTreeSet, HashMap};

use crate::cage::{CAGE_ALIGNMENT, CAGE_CHUNK_SIZE, CompressedPtr, HeapCage, align_up};
use crate::error::GcError;

/// One semi-space inside the nursery region of the 32 GiB cage.
#[derive(Debug, Clone)]
pub(crate) struct SemiSpace {
    base_offset: usize,
    capacity: usize,
    cursor: usize,
    committed_end: usize,
    /// Addresses handed out in this semi-space since its last reset.
    /// Minor scavenge walks this slice in O(young) instead of scanning all live cells in the heap.
    cells: Vec<CompressedPtr>,
}

impl SemiSpace {
    const fn new(base_offset: usize, capacity: usize) -> Self {
        Self {
            base_offset,
            capacity,
            cursor: base_offset,
            committed_end: base_offset,
            cells: Vec::new(),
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
        self.cells.push(ptr);
        Ok(Some(ptr))
    }

    pub(crate) fn reset(
        &mut self,
        cage: &mut HeapCage,
        release_excess_pages: bool,
    ) -> Result<(), GcError> {
        self.cursor = self.base_offset;
        self.cells.clear();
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

/// Precise remembered object set tracking old-to-young references.
#[derive(Debug, Default)]
pub(crate) struct RememberedSet {
    old_owners: BTreeSet<CompressedPtr>,
}

impl RememberedSet {
    pub(crate) const fn new() -> Self {
        Self {
            old_owners: BTreeSet::new(),
        }
    }

    /// Records an old-space object whose `GcField` was updated to point into the nursery.
    pub(crate) fn record_old_to_young(&mut self, owner: CompressedPtr) {
        if owner.offset().is_some() {
            self.old_owners.insert(owner);
        }
    }

    /// Returns `true` when `owner` is already recorded in the remembered set.
    pub(crate) fn contains(&self, owner: CompressedPtr) -> bool {
        self.old_owners.contains(&owner)
    }

    /// Returns all currently remembered old-space owners.
    pub(crate) fn owners(&self) -> impl Iterator<Item = CompressedPtr> + '_ {
        self.old_owners.iter().copied()
    }

    /// Number of remembered old-space owner objects.
    pub(crate) fn owner_count(&self) -> usize {
        self.old_owners.len()
    }

    /// Removes a swept or relocated old-space owner.
    pub(crate) fn remove(&mut self, owner: CompressedPtr) {
        self.old_owners.remove(&owner);
    }

    /// Replaces the remembered set with a freshly rebuilt set of old owners.
    pub(crate) fn replace_owners(&mut self, new_owners: BTreeSet<CompressedPtr>) {
        self.old_owners = new_owners;
    }

    /// Updates remembered old-space owner addresses after moving collection (e.g., Immix evacuation).
    pub(crate) fn apply_forwarding(&mut self, forwarding: &HashMap<CompressedPtr, CompressedPtr>) {
        if self.old_owners.is_empty() || forwarding.is_empty() {
            return;
        }
        let mut updated = BTreeSet::new();
        for owner in std::mem::take(&mut self.old_owners) {
            let next = forwarding.get(&owner).copied().unwrap_or(owner);
            updated.insert(next);
        }
        self.old_owners = updated;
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
    pub(crate) const fn new(base_offset: usize, semi_space_bytes: usize, tenure_age: u8) -> Self {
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

    pub(crate) const fn used_in_from_space(&self) -> usize {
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

    /// Raw `[min, max)` compressed-pointer encoding bounds for From-Space.
    pub(crate) fn active_from_space_raw_range(&self) -> (u32, u32) {
        let min_raw = u32::try_from(self.from_space.base_offset() / CAGE_ALIGNMENT).unwrap_or(0);
        let max_raw =
            u32::try_from(self.from_space.end_offset() / CAGE_ALIGNMENT).unwrap_or(u32::MAX);
        (min_raw, max_raw)
    }

    /// Returns all cell addresses allocated or restored in the currently active From-Space.
    pub(crate) fn active_from_space_ptrs(&self) -> &[CompressedPtr] {
        &self.from_space.cells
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

    /// Returns `true` if `ptr` lies in the first (initially active) semi-space.
    pub(crate) fn in_initial_from_space(&self, ptr: CompressedPtr) -> bool {
        let first_end = self.region_start + self.from_space.capacity();
        ptr.offset()
            .is_some_and(|off| off >= self.region_start && off < first_end)
    }

    /// Swaps the two empty semi-spaces before snapshot restoration when the snapshot's
    /// nursery objects were captured in the second semi-space.
    pub(crate) fn swap_empty_spaces_for_restore(&mut self) {
        if self.from_space.used_bytes() == 0 && self.to_space.used_bytes() == 0 {
            std::mem::swap(&mut self.from_space, &mut self.to_space);
        }
    }

    /// Commits and reserves the exact address of a nursery cell being restored from a snapshot.
    ///
    /// Restoration preserves compressed offsets, so holes between objects are intentionally
    /// retained until the first post-restore copying scavenge compacts survivors.
    pub(crate) fn restore_slot(
        &mut self,
        cage: &mut HeapCage,
        ptr: CompressedPtr,
        size: usize,
    ) -> Result<(), GcError> {
        if !self.in_from_space(ptr) {
            return Err(GcError::InvalidPointer(ptr));
        }
        let offset = ptr.offset().ok_or(GcError::InvalidPointer(ptr))?;
        let eff_size = size.max(CAGE_ALIGNMENT);
        let end = offset
            .checked_add(eff_size)
            .ok_or(GcError::ObjectTooLarge { size })?;
        if end > self.from_space.end_offset() {
            return Err(GcError::ObjectTooLarge { size });
        }
        let contiguous_len = end - self.from_space.base_offset();
        cage.commit_range(self.from_space.base_offset(), contiguous_len)?;
        if end > self.from_space.cursor {
            self.from_space.cursor = end;
        }
        if end > self.from_space.committed_end {
            self.from_space.committed_end = align_up(end, CAGE_CHUNK_SIZE)
                .unwrap_or(self.from_space.end_offset())
                .min(self.from_space.end_offset());
        }
        self.from_space.cells.push(ptr);
        Ok(())
    }

    /// Discards unregistered destination allocations made while preflighting a scavenge.
    ///
    /// To-Space is empty by collector invariant before a scavenge, so resetting its cursor is
    /// sufficient; committed pages remain hot for the next allocation or scavenge.
    pub(crate) fn reset_to_space_after_aborted_scavenge(&mut self) {
        self.to_space.cursor = self.to_space.base_offset;
        self.to_space.cells.clear();
    }

    pub(crate) const fn remembered(&self) -> &RememberedSet {
        &self.remembered
    }

    pub(crate) const fn remembered_mut(&mut self) -> &mut RememberedSet {
        &mut self.remembered
    }
}
