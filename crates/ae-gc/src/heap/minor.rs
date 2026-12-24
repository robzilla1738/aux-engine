//! Copying minor scavenge: discovery, evacuation, pointer updates and nursery sweep.
//!
//! Spec: SPEC.md §9 (bump nursery, copying scavenger, forwarding, remembered sets).
//!
//! # What keeps a young cell alive
//!
//! Discovery starts from persistent roots, interpreter-stack roots, finalization held values,
//! ephemeron values whose key is live, and the old-space owners in the remembered set. It does not
//! read the rest of old space, so every way an old-space cell can come to hold a young pointer has
//! to put that cell in the set first:
//!
//! - **Mutation.** `GcHeap::write_cell` and `GcScope::{mutate_cell, mutate_cell_field,
//!   mutate_cell_payload}` are the only calls that hand out `&mut` to a cell. Each records an
//!   old-space owner before the closure runs, whatever the closure writes.
//! - **Field stores.** `GcScope::write_field` is the only caller of the shared-reference store
//!   `GcField::swap_with_barrier`. It records the owner when the stored pointer is young.
//! - **Birth in old space.** Medium and large objects, and small ones once the nursery is full,
//!   are recorded at allocation when their initial edges reach the nursery.
//! - **Promotion.** Cells tenured by a scavenge are recorded by that scavenge when they still
//!   point at a survivor.
//! - **Snapshot restore.** Restored old-space cells are recorded from their decoded edges.
//! - **Old-space moves.** Immix evacuation rewrites the owner addresses held in the set.
//! - **Edges behind `&self`.** Types that do not promise [`crate::Trace::BARRIERED_EDGES`] are
//!   read at every scavenge.
//!
//! [`GcHeap::find_unremembered_owner`] is the independent check of that list: it reads all of old
//! space and reports a cell the set missed. Debug builds run it before every scavenge, and
//! [`GcHeap::audit_invariants`] runs it on demand.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::Instant;

use super::{GcHeap, MinorGcStats};
use crate::cage::{CAGE_ALIGNMENT, CompressedPtr};
use crate::error::GcError;
use crate::forwarding::ForwardingTable;
use crate::rooting::PointerUpdater;
use crate::trusted_space::{CellRecord, CellRegion, MarkColor};

/// Containers reused by every scavenge of one heap, so a collection of a mostly dead nursery does
/// not go to the system allocator.
#[derive(Debug, Default)]
pub(super) struct MinorScratch {
    marks: YoungMarks,
    /// Marked From-Space cells whose edges are still to be read.
    pending: Vec<CompressedPtr>,
    children: Vec<CompressedPtr>,
    live: Vec<CellRecord>,
    dead: Vec<CompressedPtr>,
    /// Remembered owners found to point into From-Space.
    owners: Vec<CompressedPtr>,
    evacuation: MinorEvacuation,
}

/// One bit per possible cell address in the used part of From-Space.
#[derive(Debug, Default)]
struct YoungMarks {
    words: Vec<u64>,
    min_raw: u32,
}

impl YoungMarks {
    fn reset(&mut self, min_raw: u32, used_bytes: usize) {
        self.min_raw = min_raw;
        self.words.clear();
        self.words
            .resize((used_bytes / CAGE_ALIGNMENT).div_ceil(64), 0);
    }

    const fn position(&self, ptr: CompressedPtr) -> Option<(usize, u64)> {
        let Some(granule) = ptr.raw().checked_sub(self.min_raw) else {
            return None;
        };
        Some(((granule / 64) as usize, 1 << (granule % 64)))
    }

    /// Marks `ptr`; `false` when it was marked already or lies outside the used range.
    fn insert(&mut self, ptr: CompressedPtr) -> bool {
        let Some((index, bit)) = self.position(ptr) else {
            return false;
        };
        let Some(word) = self.words.get_mut(index) else {
            return false;
        };
        let fresh = *word & bit == 0;
        *word |= bit;
        fresh
    }

    fn contains(&self, ptr: CompressedPtr) -> bool {
        self.position(ptr)
            .and_then(|(index, bit)| self.words.get(index).map(|word| word & bit != 0))
            .unwrap_or(false)
    }
}

#[derive(Debug)]
struct EvacuationDestination {
    ptr: CompressedPtr,
    region: CellRegion,
}

/// Where the live young cells go, and what moved.
#[derive(Debug, Default)]
struct MinorEvacuation {
    /// Reserved destination of each entry of [`MinorScratch::live`], in the same order.
    destinations: Vec<EvacuationDestination>,
    forwarding: ForwardingTable,
    /// New addresses of the cells that stay in the nursery.
    survivors: Vec<CompressedPtr>,
    /// New addresses of the cells that moved to old space.
    promoted: Vec<CompressedPtr>,
}

impl GcHeap {
    /// Runs one copying minor scavenge at an explicit safepoint.
    ///
    /// Spec: SPEC.md §9 (bump nursery, copying scavenger, forwarding, remembered sets).
    /// The collector performs discovery before moving so allocation failure aborts before any
    /// object bytes or Trusted Space records are relocated.
    ///
    /// # Errors
    /// Propagates allocation, commit, and internal synchronization errors. If destination
    /// preflight fails, no object has been relocated and existing handles/roots remain valid.
    pub fn collect_minor(&mut self) -> Result<MinorGcStats, GcError> {
        self.collect_minor_with_stack_roots(&mut [])
    }

    /// Runs one copying minor scavenge at an explicit safepoint.
    ///
    /// Spec: SPEC.md §9 (bump nursery, copying scavenger, forwarding, remembered sets).
    /// The collector performs discovery before moving so allocation failure aborts before any
    /// object bytes or Trusted Space records are relocated.
    ///
    /// This moves young cells only; a pending major sweep frees its dead cells but
    /// leaves old-space compaction to [`GcHeap::compact_old_space`].
    ///
    /// Host-driven in-eval safepoint: `stack_roots` are live interpreter-stack
    /// capabilities (registers, environments, argument stacks) that are not
    /// otherwise rooted. They participate in young-generation discovery exactly
    /// like named roots and are rewritten in place through the evacuation
    /// forwarding table, so the interpreter resumes with valid handles.
    ///
    /// # Errors
    /// Propagates allocation, commit, and internal synchronization errors. If destination
    /// preflight fails, no object has been relocated and existing handles/roots remain valid.
    /// With remembered-set verification on, returns [`GcError::MissedWriteBarrier`] before
    /// anything moves when an old-space cell points into the nursery without being remembered.
    pub fn collect_minor_with_stack_roots(
        &mut self,
        stack_roots: &mut [CompressedPtr],
    ) -> Result<MinorGcStats, GcError> {
        self.flush_orphaned_dom_slots();
        // The scavenge needs the dead cells gone. It must not compact: see
        // `evacuate_immix_block`.
        if self.pending_major_sweep.is_some() {
            self.free_dead_cells(usize::MAX)?;
        }
        let stw_start = Instant::now();
        let pause_guard = self.satb.pause_guard();
        if self.verify_remembered_set
            && let Some(owner) = self.find_unremembered_owner()
        {
            return Err(GcError::MissedWriteBarrier(owner));
        }
        // If a concurrent SATB major cycle is active, trace all pending SATB nursery worklists
        // (gray, !Sync mutator-gray, SATB pre-write buffer, and mutated nursery owners) BEFORE
        // minor GC sweeps dead nursery objects so no old-space targets reachable through dying
        // nursery holders are lost.
        if self.satb.is_active() {
            self.drain_satb_nursery_before_minor();
        }

        let mut scratch = std::mem::take(&mut self.minor_scratch);
        let outcome = self.scavenge(stack_roots, &mut scratch);
        self.minor_scratch = scratch;
        let (mut stats, destructor_panic) = outcome?;

        let elapsed = stw_start.elapsed();
        self.pause_stats.record(elapsed);
        self.minor_collections = self.minor_collections.saturating_add(1);
        self.update_nursery_external_trigger();
        drop(pause_guard);
        if let Some(payload) = destructor_panic {
            resume_unwind(payload);
        }
        stats.duration_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        Ok(stats)
    }

    /// Turns the exhaustive remembered-set check before every minor scavenge on or off.
    ///
    /// The check reads the edges of all old-space cells, which is the work the remembered set
    /// exists to avoid. It is on by default in builds with debug assertions and off otherwise.
    pub const fn set_remembered_set_verification(&mut self, enabled: bool) {
        self.verify_remembered_set = enabled;
    }

    fn scavenge(
        &mut self,
        stack_roots: &mut [CompressedPtr],
        scratch: &mut MinorScratch,
    ) -> Result<(MinorGcStats, Option<Box<dyn Any + Send>>), GcError> {
        self.discover_minor_live(stack_roots, scratch);
        let evacuation = &mut scratch.evacuation;
        self.plan_minor_evacuation(&scratch.live, &mut evacuation.destinations)?;
        if let Err(err) = self.execute_minor_evacuation(&scratch.live, evacuation) {
            self.nursery.reset_to_space_after_aborted_scavenge();
            return Err(err);
        }
        self.relocation_epoch = self.relocation_epoch.saturating_add(1);
        let forwarding = &evacuation.forwarding;
        for slot in stack_roots {
            *slot = forwarding.resolve(*slot);
        }
        let remembered_owners = self.update_after_scavenge(evacuation, &mut scratch.owners);
        self.apply_forwarding_everywhere(forwarding)?;

        scratch.dead.clear();
        scratch.dead.extend(
            self.nursery
                .active_from_space_ptrs()
                .iter()
                .copied()
                .filter(|ptr| !scratch.marks.contains(*ptr)),
        );
        let (dead_objects_swept, destructor_panic) = self.sweep_dead_nursery(&scratch.dead)?;
        self.nursery.finish_scavenge(&mut self.cage, true)?;
        self.process_weakness_after_collection();
        Ok((
            MinorGcStats {
                survivors_copied: evacuation.survivors.len(),
                objects_promoted: evacuation.promoted.len(),
                dead_objects_swept,
                remembered_owners,
                duration_ns: 0,
            },
            destructor_panic,
        ))
    }

    /// Fills `scratch.live` with every reachable From-Space cell in address order and
    /// `scratch.owners` with the remembered owners that point at one.
    fn discover_minor_live(&self, stack_roots: &[CompressedPtr], scratch: &mut MinorScratch) {
        let from_range = self.nursery.active_from_space_raw_range();
        scratch
            .marks
            .reset(from_range.0, self.nursery.used_in_from_space());
        scratch.pending.clear();
        scratch.live.clear();
        scratch.owners.clear();

        // Old-space roots are not recursively scanned: old-to-young edges come from the
        // remembered set, which keeps the scavenge proportional to the young generation.
        scratch.children.clear();
        if let Ok(registry) = self.roots.lock() {
            registry.collect_live_ptrs(&mut scratch.children);
        }
        self.finalization.collect_held_roots(&mut scratch.children);
        // Interpreter-stack capabilities are live roots for this scavenge. They are not otherwise
        // registered. SPEC.md §9 (precise rooting at safepoints).
        scratch.children.extend_from_slice(stack_roots);
        scratch.mark_young(from_range);

        for owner in self.nursery.remembered().owners() {
            let Some(record) = self.trusted.get_cell(owner) else {
                continue;
            };
            self.trace_record_children_in_range(record, from_range, &mut scratch.children);
            if !scratch.children.is_empty() {
                scratch.mark_young(from_range);
                scratch.owners.push(owner);
            }
        }
        self.trace_marked_young(from_range, scratch);

        // Ephemeron fixpoint (ECMA-262 §24.3): a value lives when its key does, and may itself
        // reach the key of another entry.
        loop {
            scratch.children.clear();
            for (key, value) in self.ephemerons.entries_iter() {
                let key_live = (!self.nursery.in_from_space(key) || scratch.marks.contains(key))
                    && self.trusted.get_cell(key).is_some();
                if key_live && self.nursery.in_from_space(value) && !scratch.marks.contains(value) {
                    scratch.children.push(value);
                }
            }
            if scratch.children.is_empty() {
                break;
            }
            scratch.mark_young(from_range);
            if scratch.pending.is_empty() {
                break;
            }
            self.trace_marked_young(from_range, scratch);
        }
        // Copy in address order, so placement does not depend on the order edges were found in.
        scratch.live.sort_unstable_by_key(|record| record.ptr);
    }

    fn trace_marked_young(&self, from_range: (u32, u32), scratch: &mut MinorScratch) {
        while let Some(ptr) = scratch.pending.pop() {
            let Some(record) = self.trusted.get_cell(ptr) else {
                continue;
            };
            scratch.live.push(*record);
            self.trace_record_children_in_range(record, from_range, &mut scratch.children);
            scratch.mark_young(from_range);
        }
    }

    /// Reads the edges of every old-space cell and returns one that points into From-Space
    /// although the remembered set does not cover it.
    pub(super) fn find_unremembered_owner(&self) -> Option<CompressedPtr> {
        let from_range = self.nursery.active_from_space_raw_range();
        let mut children = Vec::new();
        self.trusted
            .cells_iter()
            .filter(|record| !matches!(record.region, CellRegion::Nursery { .. }))
            .find(|record| {
                if self.nursery.remembered().covers(record.ptr) {
                    return false;
                }
                self.trace_record_children_in_range(record, from_range, &mut children);
                !children.is_empty()
            })
            .map(|record| record.ptr)
    }

    /// Records every restored old-space cell that needs to be read by the first scavenge.
    pub(super) fn remember_restored_owners(&mut self) {
        let from_range = self.nursery.active_from_space_raw_range();
        let old: Vec<CellRecord> = self
            .trusted
            .cells_iter()
            .filter(|record| !matches!(record.region, CellRegion::Nursery { .. }))
            .copied()
            .collect();
        let mut children = Vec::new();
        for record in old {
            self.trace_record_children_in_range(&record, from_range, &mut children);
            if !children.is_empty() {
                self.nursery.remembered_mut().record_opened(record.ptr);
            }
            self.remember_if_unbarriered(record.ptr);
        }
    }

    /// Keeps an old-space cell in every scavenge when its type can move edges behind `&self`.
    pub(super) fn remember_if_unbarriered(&mut self, owner: CompressedPtr) {
        let unbarriered = self
            .trusted
            .get_cell(owner)
            .and_then(|record| self.trusted.descriptor(record.descriptor_id))
            .is_some_and(|descriptor| !descriptor.barriered_edges);
        if unbarriered {
            self.nursery.remembered_mut().record_unbarriered(owner);
        }
    }

    /// Reserves a destination for every live young cell before the first one moves.
    fn plan_minor_evacuation(
        &mut self,
        live: &[CellRecord],
        destinations: &mut Vec<EvacuationDestination>,
    ) -> Result<(), GcError> {
        let survivor_upper_bound = live.iter().fold(0usize, |bound, record| {
            bound
                .saturating_add(record.size.max(CAGE_ALIGNMENT))
                .saturating_add(record.align.max(CAGE_ALIGNMENT) - 1)
        });
        // If even the alignment worst case does not fit in To-Space, promote survivors instead of
        // risking mid-copy evacuation failure. Semi-space capacity remains a hard reservation.
        let promote_all = survivor_upper_bound > self.nursery.semi_space_capacity();

        let immix_checkpoint = self.immix.checkpoint();
        destinations.clear();
        destinations.reserve(live.len());
        for record in live {
            match self.reserve_minor_destination(record, promote_all) {
                Ok(destination) => destinations.push(destination),
                Err(err) => {
                    self.nursery.reset_to_space_after_aborted_scavenge();
                    if self
                        .immix
                        .rollback_to_checkpoint(&mut self.cage, immix_checkpoint)
                        .is_err()
                    {
                        return Err(GcError::InvalidConfiguration(
                            "minor evacuation allocation rollback failed; heap metadata is inconsistent",
                        ));
                    }
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn reserve_minor_destination(
        &mut self,
        record: &CellRecord,
        promote_all: bool,
    ) -> Result<EvacuationDestination, GcError> {
        let next_age = match record.region {
            CellRegion::Nursery { age } => age.saturating_add(1),
            CellRegion::Immix { .. } | CellRegion::LargeObject { .. } => {
                return Err(GcError::InvalidConfiguration(
                    "old-space cell found inside nursery From-Space",
                ));
            }
        };
        if promote_all || next_age >= self.nursery.tenure_age() {
            let alloc = self
                .immix
                .alloc_small(&mut self.cage, record.size, record.align, None)?;
            return Ok(EvacuationDestination {
                ptr: alloc.ptr,
                region: CellRegion::Immix {
                    block_id: alloc.block_id,
                    start_line: alloc.start_line,
                    line_count: alloc.line_count,
                },
            });
        }
        let ptr = self
            .nursery
            .try_alloc_survivor(&mut self.cage, record.size, record.align)?
            .ok_or(GcError::OutOfMemory {
                requested_bytes: record.size,
            })?;
        Ok(EvacuationDestination {
            ptr,
            region: CellRegion::Nursery { age: next_age },
        })
    }

    fn execute_minor_evacuation(
        &mut self,
        live: &[CellRecord],
        evacuation: &mut MinorEvacuation,
    ) -> Result<(), GcError> {
        let MinorEvacuation {
            destinations,
            forwarding,
            survivors,
            promoted,
        } = evacuation;
        forwarding.reset(live.len());
        survivors.clear();
        promoted.clear();
        for (completed, (record, destination)) in live.iter().zip(&*destinations).enumerate() {
            let from = record.ptr;
            let to = destination.ptr;
            let step = (|| -> Result<(), GcError> {
                let span = self.trusted.validate_non_overlapping(to, record.size)?;
                self.cage.relocate_bytes(from, to, record.size)?;
                self.trusted
                    .relocate_cell(from, &span, destination.region)?;
                Ok(())
            })();
            if let Err(err) = step {
                // Source bytes are never destroyed by copying. Roll back every completed Trusted
                // Space move in reverse order so all handles/roots still denote intact source cells.
                for (original, moved) in live.iter().zip(&*destinations).take(completed).rev() {
                    if self.trusted.undo_relocation(moved.ptr, original).is_err() {
                        return Err(GcError::InvalidConfiguration(
                            "minor evacuation rollback failed after relocation error",
                        ));
                    }
                }
                return Err(err);
            }
            forwarding.insert(from, to);
            if matches!(destination.region, CellRegion::Immix { .. }) {
                promoted.push(to);
            } else {
                survivors.push(to);
            }
        }
        Ok(())
    }

    /// Rewrites every edge that can point at a moved cell and settles the remembered set.
    ///
    /// Only the old-space `owners` that reached From-Space and the evacuated cells themselves can
    /// hold a From-Space address. Reading those same edges also answers which old-space cells
    /// still point at a survivor, which is exactly the remembered set the next scavenge needs.
    /// Returns its size.
    fn update_after_scavenge(
        &mut self,
        evacuation: &MinorEvacuation,
        owners: &mut Vec<CompressedPtr>,
    ) -> usize {
        let forwarding = &evacuation.forwarding;
        let young_range = self.nursery.survivor_raw_range();
        for &ptr in &evacuation.survivors {
            self.update_cell_pointers(ptr, forwarding, young_range);
        }
        owners.extend_from_slice(&evacuation.promoted);
        owners.retain(|&owner| self.update_cell_pointers(owner, forwarding, young_range));
        self.nursery.remembered_mut().replace_opened(owners);
        for &ptr in &evacuation.promoted {
            self.remember_if_unbarriered(ptr);
        }
        owners.len()
    }

    /// Forwards the edges of one cell; `true` when one of them ends up inside `young_range`.
    fn update_cell_pointers(
        &mut self,
        ptr: CompressedPtr,
        forwarding: &ForwardingTable,
        young_range: (u32, u32),
    ) -> bool {
        let Some(update_fn) = self
            .trusted
            .get_cell(ptr)
            .and_then(|record| self.trusted.descriptor(record.descriptor_id))
            .map(|descriptor| descriptor.update_fn)
        else {
            return false;
        };
        let mut updater = PointerUpdater::with_young_range(forwarding, young_range);
        update_fn(&mut self.cage, ptr, &mut updater);
        updater.saw_young()
    }

    /// Drops the unreachable cells left in From-Space.
    ///
    /// Like [`Self::sweep_dead_cell`], metadata is invalidated before the destructor runs and a
    /// destructor panic is returned after the whole batch has been swept.
    fn sweep_dead_nursery(
        &mut self,
        dead: &[CompressedPtr],
    ) -> Result<(usize, Option<Box<dyn Any + Send>>), GcError> {
        let mut swept = 0usize;
        let mut first_destructor_panic = None;
        for &ptr in dead {
            let Some(record) = self.trusted.get_cell(ptr) else {
                continue;
            };
            let Some(descriptor) = self.trusted.descriptor(record.descriptor_id) else {
                return Err(GcError::InvalidPointer(ptr));
            };
            let destructor_panic = if descriptor.may_have_dom_slot {
                self.sweep_dead_cell(ptr)?.1
            } else {
                let drop_fn = descriptor.drop_fn;
                if !self.satb_mutated_owners.is_empty() {
                    self.satb_mutated_owners.remove(&ptr);
                }
                let _removed = self.trusted.remove_cell(ptr);
                catch_unwind(AssertUnwindSafe(|| drop_fn(&mut self.cage, ptr))).err()
            };
            swept += 1;
            if first_destructor_panic.is_none() {
                first_destructor_panic = destructor_panic;
            }
        }
        Ok((swept, first_destructor_panic))
    }

    /// Drains every pending SATB reference rooted in or passing through From-Space nursery
    /// objects while the background SATB worker is paused, shading any old-space targets before
    /// minor collection sweeps unreachable nursery cells.
    fn drain_satb_nursery_before_minor(&mut self) {
        let epoch = self.satb.current_epoch();
        let (matching_gray, matching_satb) = self
            .satb
            .take_matching_work(|ptr| self.nursery.in_from_space(ptr));

        let mut young_gray = VecDeque::from(matching_gray);
        for ptr in matching_satb {
            if self.trusted.try_mark_gray(ptr, epoch) {
                young_gray.push_back(ptr);
            }
        }
        // Catch any From-Space cell currently marked Gray regardless of queue placement.
        for &ptr in self.nursery.active_from_space_ptrs() {
            if self.trusted.color_of(ptr, epoch) == MarkColor::Gray {
                young_gray.push_back(ptr);
            }
        }

        let mut old_sync_gray = Vec::new();
        let mut old_local_gray = Vec::new();
        let mut children = Vec::with_capacity(16);

        // Also capture outgoing edges of any mutated From-Space owner (allocated Black during
        // active SATB) before minor GC can sweep it.
        let mutated_young: Vec<CompressedPtr> = self
            .satb_mutated_owners
            .iter()
            .copied()
            .filter(|&ptr| self.nursery.in_from_space(ptr))
            .collect();
        for owner in mutated_young {
            self.trace_children_into(owner, &mut children);
            for &child in &children {
                if self.trusted.try_mark_gray(child, epoch) {
                    if self.nursery.in_from_space(child) {
                        young_gray.push_back(child);
                    } else if self.is_concurrent_trace_safe(child) {
                        old_sync_gray.push(child);
                    } else {
                        old_local_gray.push(child);
                    }
                }
            }
        }

        while let Some(ptr) = young_gray.pop_front() {
            if self.trusted.color_of(ptr, epoch) != MarkColor::Gray {
                continue;
            }
            self.trace_children_into(ptr, &mut children);
            for &child in &children {
                if self.trusted.try_mark_gray(child, epoch) {
                    if self.nursery.in_from_space(child) {
                        young_gray.push_back(child);
                    } else if self.is_concurrent_trace_safe(child) {
                        old_sync_gray.push(child);
                    } else {
                        old_local_gray.push(child);
                    }
                }
            }
            self.trusted.mark_black(ptr, epoch);
        }

        self.satb.push_gray_batch(old_sync_gray, old_local_gray);
    }
}

impl MinorScratch {
    /// Moves the From-Space addresses in `children` that were not seen before to `pending`.
    fn mark_young(&mut self, from_range: (u32, u32)) {
        for &ptr in &self.children {
            if (from_range.0..from_range.1).contains(&ptr.raw()) && self.marks.insert(ptr) {
                self.pending.push(ptr);
            }
        }
    }
}
