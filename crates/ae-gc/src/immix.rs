//! Immix / LXR-lineage Mark-Region Old Space with 32 KiB blocks and 256 × 128-byte lines.
//!
//! Spec: SPEC.md §9 (Immix/LXR-Lineage Mark-Region Old Space, Opportunistic Evacuation,
//! and OS Page Return via `madvise`).
//!
//! All block headers and 256-bit line mark bitmaps live strictly **out-of-cage** in host
//! Trusted Space, while object payloads bump-allocate across contiguous free line spans
//! ("holes") inside committed 32 KiB cage blocks. Fully empty blocks are immediately
//! decommitted (`madvise` + `mprotect(PROT_NONE)`), partially free blocks are recycled
//! without moving live objects, and heavily fragmented blocks are opportunistically
//! evacuated to fresh blocks.

use std::collections::{BTreeMap, VecDeque};

use crate::cage::{
    CAGE_ALIGNMENT, CAGE_CHUNK_SIZE, CageRegionKind, CompressedPtr, HeapCage, align_up,
};
use crate::error::GcError;

/// Immix block size: 32 KiB (matches [`CAGE_CHUNK_SIZE`] for 1:1 OS `mprotect`/`madvise`).
pub(crate) const IMMIX_BLOCK_SIZE: usize = CAGE_CHUNK_SIZE;

/// Immix line size: 128 bytes.
pub(crate) const IMMIX_LINE_SIZE: usize = 128;

/// Number of 128-byte lines per 32 KiB Immix block (`32_768 / 128 = 256`).
pub(crate) const LINES_PER_BLOCK: usize = IMMIX_BLOCK_SIZE / IMMIX_LINE_SIZE;

/// Objects larger than 8 KiB (1/4 of an Immix block) route to Large Object Space.
pub(crate) const IMMIX_MEDIUM_THRESHOLD: usize = IMMIX_BLOCK_SIZE / 4;

/// Lifecycle state of an Immix 32 KiB block (stored out-of-cage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockStatus {
    /// Block is empty and decommitted (`madvise` + `PROT_NONE`), ready to be recommitted.
    Free,
    /// Block has all 256 lines unmarked and committed, ready for fast bump allocation.
    Fresh,
    /// Block has a mix of marked live lines and unmarked free holes available for reuse.
    Recyclable,
    /// Block has no remaining usable free line spans.
    Full,
    /// Block is fragmented and selected for opportunistic evacuation on the next compacting pass.
    EvacuateCandidate,
}

/// Out-of-cage metadata header for a single 32 KiB Immix block.
#[derive(Debug, Clone)]
pub(crate) struct BlockMeta {
    /// Logical block identifier inside `ImmixSpace`.
    pub block_id: u32,
    /// Byte offset inside the 32 GiB virtual cage (always 32 KiB aligned).
    pub cage_offset: usize,
    /// 256-bit line mark bitmap (`bit i == 1` means line `i` holds a live object).
    pub line_marks: [u64; 4],
    /// 256-bit line occupancy bitmap (`bit i == 1` means line `i` was allocated in current cycle).
    pub line_occupied: [u64; 4],
    /// Current lifecycle state.
    pub status: BlockStatus,
    /// Number of marked live lines after the latest sweep.
    pub marked_line_count: u16,
    /// Number of distinct contiguous unmarked free spans ("holes").
    pub hole_count: u16,
    /// Number of live objects residing in this block.
    pub live_objects: u32,
}

impl BlockMeta {
    pub(crate) const fn new(block_id: u32, cage_offset: usize) -> Self {
        Self {
            block_id,
            cage_offset,
            line_marks: [0; 4],
            line_occupied: [0; 4],
            status: BlockStatus::Fresh,
            marked_line_count: 0,
            hole_count: 1,
            live_objects: 0,
        }
    }

    /// Sets line bits `[start_line, start_line + line_count)` in `bitmap`.
    pub(crate) fn set_lines(bitmap: &mut [u64; 4], start_line: u16, line_count: u16) {
        let end = (usize::from(start_line) + usize::from(line_count)).min(LINES_PER_BLOCK);
        for line in usize::from(start_line)..end {
            bitmap[line / 64] |= 1u64 << (line % 64);
        }
    }

    /// Returns `true` if `line` (`0..256`) is set in `bitmap`.
    #[must_use]
    pub(crate) const fn is_line_set(bitmap: &[u64; 4], line: usize) -> bool {
        if line >= LINES_PER_BLOCK {
            return true;
        }
        (bitmap[line / 64] & (1u64 << (line % 64))) != 0
    }

    /// Counts total set bits in `bitmap`.
    #[must_use]
    pub(crate) fn count_set_lines(bitmap: &[u64; 4]) -> u16 {
        let mut total = 0_u16;
        for &word in bitmap {
            let mut remaining = word;
            while remaining != 0 {
                remaining &= remaining - 1;
                total += 1;
            }
        }
        total
    }

    /// Finds the next contiguous span of unmarked (free) lines `[start, end)` at or after `from_line`.
    #[must_use]
    pub(crate) fn next_free_hole(&self, from_line: usize) -> Option<(usize, usize)> {
        let mut line = from_line;
        while line < LINES_PER_BLOCK && Self::is_line_set(&self.line_occupied, line) {
            line += 1;
        }
        if line >= LINES_PER_BLOCK {
            return None;
        }
        let start = line;
        while line < LINES_PER_BLOCK && !Self::is_line_set(&self.line_occupied, line) {
            line += 1;
        }
        Some((start, line))
    }

    /// Counts distinct contiguous free line holes in `line_marks`.
    #[must_use]
    pub(crate) fn count_holes(bitmap: &[u64; 4]) -> u16 {
        let mut holes: u16 = 0;
        let mut in_hole = false;
        for line in 0..LINES_PER_BLOCK {
            let marked = Self::is_line_set(bitmap, line);
            if !marked && !in_hole {
                holes += 1;
                in_hole = true;
            } else if marked {
                in_hole = false;
            }
        }
        holes
    }

    /// Resets per-cycle mark bitmaps prior to recomputing live line coverage.
    pub(crate) const fn clear_marks(&mut self) {
        self.line_marks = [0; 4];
        self.live_objects = 0;
    }
}

/// Active bump-allocation cursor inside a single free line span ("hole") of an Immix block.
#[derive(Debug, Clone, Copy)]
struct ActiveHole {
    block_id: u32,
    cursor_offset: usize,
    limit_offset: usize,
    next_search_line: usize,
}

/// Result of allocating an object inside `ImmixSpace`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImmixAlloc {
    pub(crate) ptr: CompressedPtr,
    pub(crate) block_id: u32,
    pub(crate) start_line: u16,
    pub(crate) line_count: u16,
}

/// Summary of an Immix sweep pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImmixSweepStats {
    /// Blocks that became completely empty and were released to the OS via `madvise`.
    pub blocks_released_to_os: usize,
    /// Partially free blocks returned to the recyclable pool for line-hole reuse.
    pub blocks_recycled: usize,
    /// Fragmented blocks marked as opportunistic evacuation candidates.
    pub evacuation_candidates: usize,
    /// Fully occupied blocks.
    pub full_blocks: usize,
}

/// Old-space Immix mark-region allocator managing 32 KiB blocks and Large Object Space.
#[derive(Debug)]
pub(crate) struct ImmixSpace {
    base_offset: usize,
    limit_offset: usize,
    next_fresh_offset: usize,
    blocks: BTreeMap<u32, BlockMeta>,
    offset_to_block: BTreeMap<usize, u32>,
    next_block_id: u32,
    recyclable_blocks: VecDeque<u32>,
    free_blocks: VecDeque<u32>,
    active_hole: Option<ActiveHole>,
    /// Large-object region allocated downward from the top of the cage so it never collides
    /// with upward Immix block growth or sparse mid-cage blocks.
    los_cursor_from_top: usize,
    /// Coalesced free large-object ranges (`start -> length`) reclaimed by sweep.
    large_free_blocks: BTreeMap<usize, usize>,
    evacuation_hole_threshold: u16,
    evacuation_max_live_lines: u16,
    recycled_line_allocations: u64,
    evacuated_blocks_total: u64,
}

/// Complete allocator metadata checkpoint used to roll back an aborted batch preflight.
///
/// This does not roll back object payloads because transactional preflight aborts before any
/// source object is copied or any Trusted Space cell is relocated.
#[derive(Debug, Clone)]
pub(crate) struct ImmixCheckpoint {
    next_fresh_offset: usize,
    blocks: BTreeMap<u32, BlockMeta>,
    offset_to_block: BTreeMap<usize, u32>,
    next_block_id: u32,
    recyclable_blocks: VecDeque<u32>,
    free_blocks: VecDeque<u32>,
    active_hole: Option<ActiveHole>,
    los_cursor_from_top: usize,
    large_free_blocks: BTreeMap<usize, usize>,
    recycled_line_allocations: u64,
    evacuated_blocks_total: u64,
}

impl ImmixSpace {
    pub(crate) fn new(base_offset: usize, limit_offset: usize) -> Self {
        Self {
            base_offset,
            limit_offset,
            next_fresh_offset: base_offset,
            blocks: BTreeMap::new(),
            offset_to_block: BTreeMap::new(),
            next_block_id: 0,
            recyclable_blocks: VecDeque::new(),
            free_blocks: VecDeque::new(),
            active_hole: None,
            los_cursor_from_top: limit_offset,
            large_free_blocks: BTreeMap::new(),
            evacuation_hole_threshold: 4,
            evacuation_max_live_lines: 64, // <= 25% live lines => evacuate candidate
            recycled_line_allocations: 0,
            evacuated_blocks_total: 0,
        }
    }

    pub(crate) fn checkpoint(&self) -> ImmixCheckpoint {
        ImmixCheckpoint {
            next_fresh_offset: self.next_fresh_offset,
            blocks: self.blocks.clone(),
            offset_to_block: self.offset_to_block.clone(),
            next_block_id: self.next_block_id,
            recyclable_blocks: self.recyclable_blocks.clone(),
            free_blocks: self.free_blocks.clone(),
            active_hole: self.active_hole,
            los_cursor_from_top: self.los_cursor_from_top,
            large_free_blocks: self.large_free_blocks.clone(),
            recycled_line_allocations: self.recycled_line_allocations,
            evacuated_blocks_total: self.evacuated_blocks_total,
        }
    }

    /// Restores allocator metadata after an aborted no-copy preflight.
    ///
    /// Blocks first created after the checkpoint are decommitted and their cage ownership
    /// reservation is released exactly; pre-existing blocks keep their reservation and simply
    /// restore line occupancy/cursors. No live-cell metadata is altered here.
    pub(crate) fn rollback_to_checkpoint(
        &mut self,
        cage: &mut HeapCage,
        checkpoint: ImmixCheckpoint,
    ) -> Result<(), GcError> {
        let created: Vec<(u32, usize)> = self
            .blocks
            .iter()
            .filter(|(id, _)| !checkpoint.blocks.contains_key(*id))
            .map(|(id, block)| (*id, block.cage_offset))
            .collect();
        for (_id, offset) in created {
            cage.decommit_range(offset, IMMIX_BLOCK_SIZE)
                .map_err(GcError::Cage)?;
            cage.release_region_exact(offset, IMMIX_BLOCK_SIZE, CageRegionKind::ImmixBlock)
                .map_err(GcError::Cage)?;
        }
        self.next_fresh_offset = checkpoint.next_fresh_offset;
        self.blocks = checkpoint.blocks;
        self.offset_to_block = checkpoint.offset_to_block;
        self.next_block_id = checkpoint.next_block_id;
        self.recyclable_blocks = checkpoint.recyclable_blocks;
        self.free_blocks = checkpoint.free_blocks;
        self.active_hole = checkpoint.active_hole;
        self.los_cursor_from_top = checkpoint.los_cursor_from_top;
        self.large_free_blocks = checkpoint.large_free_blocks;
        self.recycled_line_allocations = checkpoint.recycled_line_allocations;
        self.evacuated_blocks_total = checkpoint.evacuated_blocks_total;
        Ok(())
    }

    pub(crate) fn block(&self, block_id: u32) -> Option<&BlockMeta> {
        self.blocks.get(&block_id)
    }

    pub(crate) fn blocks_iter(&self) -> impl Iterator<Item = &BlockMeta> {
        self.blocks.values()
    }

    pub(crate) fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub(crate) fn recyclable_block_count(&self) -> usize {
        self.recyclable_blocks.len()
    }

    pub(crate) fn free_block_count(&self) -> usize {
        self.free_blocks.len()
    }

    pub(crate) const fn recycled_line_allocations(&self) -> u64 {
        self.recycled_line_allocations
    }

    pub(crate) const fn evacuated_blocks_total(&self) -> u64 {
        self.evacuated_blocks_total
    }

    /// Allocates a small/medium object (`size <= IMMIX_MEDIUM_THRESHOLD`) using fast hole bumping.
    pub(crate) fn alloc_small(
        &mut self,
        cage: &mut HeapCage,
        size: usize,
        align: usize,
        avoid_block: Option<u32>,
    ) -> Result<ImmixAlloc, GcError> {
        let eff_align = align.max(CAGE_ALIGNMENT);
        let eff_size = size.max(CAGE_ALIGNMENT);

        // 1. Fast path: bump inside current active hole.
        if let Some(alloc) = self.try_alloc_in_active_hole(eff_size, eff_align, avoid_block)? {
            return Ok(alloc);
        }

        // 2. Advance to next hole in current block, or pull a recyclable block.
        let mut attempts = self.recyclable_blocks.len() + 1;
        while attempts > 0 {
            attempts -= 1;
            if let Some(hole) = self.active_hole
                && avoid_block != Some(hole.block_id)
                && let Some(next_hole) =
                    self.find_next_hole_in_block(hole.block_id, hole.next_search_line)
            {
                self.active_hole = Some(next_hole);
                if let Some(alloc) =
                    self.try_alloc_in_active_hole(eff_size, eff_align, avoid_block)?
                {
                    return Ok(alloc);
                }
                continue;
            }

            if let Some(block_id) = self.pop_recyclable_block(avoid_block) {
                if let Some(hole) = self.find_next_hole_in_block(block_id, 0) {
                    self.active_hole = Some(hole);
                    if let Some(alloc) =
                        self.try_alloc_in_active_hole(eff_size, eff_align, avoid_block)?
                    {
                        self.recycled_line_allocations += 1;
                        return Ok(alloc);
                    }
                } else if let Some(meta) = self.blocks.get_mut(&block_id) {
                    meta.status = BlockStatus::Full;
                }
            } else {
                break;
            }
        }

        // 3. Acquire a free (decommitted) block or carve a fresh 32 KiB block from the cage.
        let fresh_block_id = self.acquire_fresh_block(cage)?;
        let cage_offset = self
            .blocks
            .get(&fresh_block_id)
            .ok_or(GcError::OutOfMemory {
                requested_bytes: eff_size,
            })?
            .cage_offset;
        self.active_hole = Some(ActiveHole {
            block_id: fresh_block_id,
            cursor_offset: cage_offset,
            limit_offset: cage_offset + IMMIX_BLOCK_SIZE,
            next_search_line: LINES_PER_BLOCK,
        });

        self.try_alloc_in_active_hole(eff_size, eff_align, None)?
            .ok_or(GcError::OutOfMemory {
                requested_bytes: eff_size,
            })
    }

    /// Allocates an object inside a dedicated sparse 32 KiB block committed at an explicit
    /// `block_cage_offset` (e.g., 8 GiB or 16 GiB inside the 32 GiB virtual cage).
    pub(crate) fn alloc_at_sparse_offset(
        &mut self,
        cage: &mut HeapCage,
        block_cage_offset: usize,
        size: usize,
        align: usize,
    ) -> Result<ImmixAlloc, GcError> {
        let Some(block_end) = block_cage_offset.checked_add(IMMIX_BLOCK_SIZE) else {
            return Err(GcError::OutOfMemory {
                requested_bytes: size,
            });
        };
        if !block_cage_offset.is_multiple_of(IMMIX_BLOCK_SIZE)
            || block_cage_offset < self.base_offset
            || block_end > self.limit_offset
        {
            return Err(GcError::OutOfMemory {
                requested_bytes: size,
            });
        }
        let eff_align = align.max(CAGE_ALIGNMENT);
        let eff_size = size.max(CAGE_ALIGNMENT);
        if eff_size > IMMIX_MEDIUM_THRESHOLD {
            return Err(GcError::ObjectTooLarge { size });
        }

        if let Some(&existing_id) = self.offset_to_block.get(&block_cage_offset) {
            let meta = self.blocks.get(&existing_id).ok_or(GcError::OutOfMemory {
                requested_bytes: eff_size,
            })?;
            if meta.status == BlockStatus::Free || meta.status == BlockStatus::EvacuateCandidate {
                return Err(GcError::InvalidConfiguration(
                    "attempted allocation into a free or evacuation-candidate Immix block",
                ));
            }
            let mut search_line = 0;
            let mut found_aligned = None;
            while let Some((start_line, end_line)) = meta.next_free_hole(search_line) {
                let hole_start = meta.cage_offset + start_line * IMMIX_LINE_SIZE;
                let hole_end = meta.cage_offset + end_line * IMMIX_LINE_SIZE;
                if let Some(aligned) = align_up(hole_start, eff_align)
                    && let Some(obj_end) = aligned.checked_add(eff_size)
                    && obj_end <= hole_end
                {
                    found_aligned = Some(aligned);
                    break;
                }
                search_line = end_line;
            }
            let Some(aligned) = found_aligned else {
                return Err(GcError::OutOfMemory {
                    requested_bytes: eff_size,
                });
            };
            cage.commit_range(block_cage_offset, IMMIX_BLOCK_SIZE)?;
            // Explicit-offset allocation into the block backing `active_hole` invalidates the
            // bump cursor so normal allocations can never walk into or overlap the sparse object.
            if self
                .active_hole
                .is_some_and(|hole| hole.block_id == existing_id)
            {
                self.active_hole = None;
            }
            return self.commit_alloc_in_block(existing_id, aligned, eff_size, None);
        }

        cage.reserve_region(
            block_cage_offset,
            IMMIX_BLOCK_SIZE,
            CageRegionKind::ImmixBlock,
        )?;
        if let Err(err) = cage.commit_range(block_cage_offset, IMMIX_BLOCK_SIZE) {
            let _rollback = cage.release_region_exact(
                block_cage_offset,
                IMMIX_BLOCK_SIZE,
                CageRegionKind::ImmixBlock,
            );
            return Err(err.into());
        }
        let block_id = self.next_block_id;
        self.next_block_id = self
            .next_block_id
            .checked_add(1)
            .ok_or(GcError::OutOfMemory {
                requested_bytes: IMMIX_BLOCK_SIZE,
            })?;
        self.blocks
            .insert(block_id, BlockMeta::new(block_id, block_cage_offset));
        self.offset_to_block.insert(block_cage_offset, block_id);

        let meta = self.blocks.get(&block_id).ok_or(GcError::OutOfMemory {
            requested_bytes: eff_size,
        })?;
        let mut search_line = 0;
        while let Some((start_line, end_line)) = meta.next_free_hole(search_line) {
            let hole_start = meta.cage_offset + start_line * IMMIX_LINE_SIZE;
            let hole_end = meta.cage_offset + end_line * IMMIX_LINE_SIZE;
            if let Some(aligned) = align_up(hole_start, eff_align)
                && let Some(obj_end) = aligned.checked_add(eff_size)
                && obj_end <= hole_end
            {
                return self.commit_alloc_in_block(block_id, aligned, eff_size, None);
            }
            search_line = end_line;
        }
        Err(GcError::OutOfMemory {
            requested_bytes: eff_size,
        })
    }

    /// Commits a specific offset range for snapshot restoration so exact `CompressedPtr`s hold.
    pub(crate) fn restore_block_slot(
        &mut self,
        cage: &mut HeapCage,
        obj_offset: usize,
        size: usize,
    ) -> Result<(u32, u16, u16), GcError> {
        let block_offset = (obj_offset / IMMIX_BLOCK_SIZE) * IMMIX_BLOCK_SIZE;
        if obj_offset < self.base_offset || obj_offset >= self.limit_offset {
            return Err(GcError::InvalidConfiguration(
                "snapshot Immix object escapes old-space bounds",
            ));
        }
        if obj_offset < block_offset || obj_offset >= block_offset + IMMIX_BLOCK_SIZE {
            return Err(GcError::InvalidConfiguration(
                "snapshot object offset escapes its Immix block",
            ));
        }
        let rel = obj_offset - block_offset;
        let eff_size = size.max(CAGE_ALIGNMENT);
        let start_line = u16::try_from(rel / IMMIX_LINE_SIZE).map_err(|_| {
            GcError::InvalidConfiguration("snapshot object start line exceeds Immix metadata")
        })?;
        let end_line_exclusive = rel.checked_add(eff_size).ok_or(GcError::OutOfMemory {
            requested_bytes: eff_size,
        })?;
        if end_line_exclusive > IMMIX_BLOCK_SIZE {
            return Err(GcError::InvalidConfiguration(
                "snapshot object payload escapes its Immix block",
            ));
        }
        let end_line =
            u16::try_from(end_line_exclusive.div_ceil(IMMIX_LINE_SIZE)).map_err(|_| {
                GcError::InvalidConfiguration("snapshot object end line exceeds Immix metadata")
            })?;
        let line_count = end_line.saturating_sub(start_line).max(1);

        let block_id = if let Some(&id) = self.offset_to_block.get(&block_offset) {
            cage.commit_range(block_offset, IMMIX_BLOCK_SIZE)?;
            id
        } else {
            cage.reserve_region(block_offset, IMMIX_BLOCK_SIZE, CageRegionKind::ImmixBlock)?;
            if let Err(err) = cage.commit_range(block_offset, IMMIX_BLOCK_SIZE) {
                let _rollback = cage.release_region_exact(
                    block_offset,
                    IMMIX_BLOCK_SIZE,
                    CageRegionKind::ImmixBlock,
                );
                return Err(err.into());
            }
            let id = self.next_block_id;
            self.next_block_id = self
                .next_block_id
                .checked_add(1)
                .ok_or(GcError::OutOfMemory {
                    requested_bytes: IMMIX_BLOCK_SIZE,
                })?;
            self.blocks.insert(id, BlockMeta::new(id, block_offset));
            self.offset_to_block.insert(block_offset, id);
            if block_offset >= self.next_fresh_offset
                && block_offset + IMMIX_BLOCK_SIZE <= self.los_cursor_from_top
            {
                self.next_fresh_offset = block_offset + IMMIX_BLOCK_SIZE;
            }
            id
        };

        if self
            .active_hole
            .is_some_and(|hole| hole.block_id == block_id)
        {
            self.active_hole = None;
        }
        if let Some(meta) = self.blocks.get_mut(&block_id) {
            BlockMeta::set_lines(&mut meta.line_occupied, start_line, line_count);
            BlockMeta::set_lines(&mut meta.line_marks, start_line, line_count);
            meta.live_objects += 1;
            meta.marked_line_count = BlockMeta::count_set_lines(&meta.line_marks);
            meta.hole_count = BlockMeta::count_holes(&meta.line_marks);
            meta.status = if meta.marked_line_count as usize == LINES_PER_BLOCK {
                BlockStatus::Full
            } else {
                BlockStatus::Recyclable
            };
        }
        Ok((block_id, start_line, line_count))
    }

    /// Allocates a chunk-aligned Large Object (`size > IMMIX_MEDIUM_THRESHOLD`) in LOS.
    pub(crate) fn alloc_large(
        &mut self,
        cage: &mut HeapCage,
        size: usize,
        align: usize,
    ) -> Result<(CompressedPtr, usize, usize), GcError> {
        if align > CAGE_CHUNK_SIZE {
            return Err(GcError::UnsupportedAlignment {
                align,
                max_align: CAGE_CHUNK_SIZE,
            });
        }
        let committed_len = align_up(size.max(CAGE_ALIGNMENT), CAGE_CHUNK_SIZE)
            .ok_or(GcError::ObjectTooLarge { size })?;

        if let Some((start_offset, remaining_prefix)) = self.take_large_free_range(committed_len) {
            if remaining_prefix > 0 {
                let prefix_start = start_offset - remaining_prefix;
                self.large_free_blocks
                    .insert(prefix_start, remaining_prefix);
            }
            let free_start = start_offset - remaining_prefix;
            let free_len = remaining_prefix + committed_len;
            if let Err(err) =
                cage.allocate_large_from_free(free_start, free_len, start_offset, committed_len)
            {
                self.insert_coalesced_large_free_range(start_offset, committed_len);
                return Err(err.into());
            }
            if let Err(err) = cage.commit_range(start_offset, committed_len) {
                let _rollback = cage.release_large_live(start_offset, committed_len);
                self.insert_coalesced_large_free_range(start_offset, committed_len);
                return Err(err.into());
            }
            let ptr = CompressedPtr::from_offset(start_offset)?;
            return Ok((ptr, start_offset, committed_len));
        }

        let start_offset = self.find_downward_large_range(committed_len)?;
        cage.reserve_region(start_offset, committed_len, CageRegionKind::LargeObject)?;
        if let Err(err) = cage.commit_range(start_offset, committed_len) {
            let _rollback =
                cage.release_region_exact(start_offset, committed_len, CageRegionKind::LargeObject);
            return Err(err.into());
        }
        self.los_cursor_from_top = start_offset;
        let ptr = CompressedPtr::from_offset(start_offset)?;
        Ok((ptr, start_offset, committed_len))
    }

    /// Releases a dead large object back to the OS and makes its exact virtual range reusable.
    pub(crate) fn release_large(
        &mut self,
        cage: &mut HeapCage,
        start_offset: usize,
        committed_len: usize,
    ) -> Result<(), GcError> {
        cage.decommit_range(start_offset, committed_len)?;
        cage.release_large_live(start_offset, committed_len)?;
        self.insert_coalesced_large_free_range(start_offset, committed_len);
        Ok(())
    }

    fn take_large_free_range(&mut self, committed_len: usize) -> Option<(usize, usize)> {
        let (&range_start, &range_len) = self
            .large_free_blocks
            .iter()
            .filter(|(_, len)| **len >= committed_len)
            .min_by_key(|(_, len)| **len)?;
        self.large_free_blocks.remove(&range_start);
        let object_start = range_start + range_len - committed_len;
        let prefix_len = object_start - range_start;
        Some((object_start, prefix_len))
    }

    fn insert_coalesced_large_free_range(&mut self, start_offset: usize, committed_len: usize) {
        let mut start = start_offset;
        let mut len = committed_len;
        if let Some((&prev_start, &prev_len)) = self.large_free_blocks.range(..start).next_back()
            && prev_start + prev_len == start
        {
            self.large_free_blocks.remove(&prev_start);
            start = prev_start;
            len += prev_len;
        }
        let end = start_offset + committed_len;
        if let Some((&next_start, &next_len)) = self.large_free_blocks.range(end..).next()
            && next_start == end
        {
            self.large_free_blocks.remove(&next_start);
            len += next_len;
        }
        self.large_free_blocks.insert(start, len);
    }

    fn find_downward_large_range(&mut self, committed_len: usize) -> Result<usize, GcError> {
        loop {
            let start_offset = self.los_cursor_from_top.checked_sub(committed_len).ok_or(
                GcError::OutOfMemory {
                    requested_bytes: committed_len,
                },
            )?;
            if start_offset < self.next_fresh_offset {
                return Err(GcError::OutOfMemory {
                    requested_bytes: committed_len,
                });
            }
            let end_offset = start_offset + committed_len;
            if let Some(colliding_block) =
                self.first_immix_block_overlapping(start_offset, end_offset)
            {
                // Sparse blocks may live high in the cage. Allocate underneath them rather than
                // colliding, while preserving the downward LOS growth discipline.
                self.los_cursor_from_top = colliding_block;
                continue;
            }
            return Ok(start_offset);
        }
    }

    fn first_immix_block_overlapping(&self, start: usize, end: usize) -> Option<usize> {
        if let Some((&block_start, _)) = self.offset_to_block.range(start..end).next() {
            return Some(block_start);
        }
        if let Some((&block_start, _)) = self.offset_to_block.range(..start).next_back()
            && block_start + IMMIX_BLOCK_SIZE > start
        {
            return Some(block_start);
        }
        None
    }

    /// Reserves and commits an exact large-object range during offset-preserving snapshot restore.
    ///
    /// Restore passes cells in descending large-object offset order, so moving the LOS cursor
    /// below each restored range preserves all free space underneath it without risking overlap.
    pub(crate) fn restore_large_slot(
        &mut self,
        cage: &mut HeapCage,
        start_offset: usize,
        committed_len: usize,
    ) -> Result<(), GcError> {
        if !start_offset.is_multiple_of(CAGE_CHUNK_SIZE)
            || !committed_len.is_multiple_of(CAGE_CHUNK_SIZE)
            || committed_len == 0
            || start_offset < self.base_offset
            || start_offset.checked_add(committed_len) > Some(self.limit_offset)
        {
            return Err(GcError::OutOfMemory {
                requested_bytes: committed_len,
            });
        }
        cage.reserve_region(start_offset, committed_len, CageRegionKind::LargeObject)?;
        cage.commit_range(start_offset, committed_len)?;
        if start_offset < self.los_cursor_from_top {
            self.los_cursor_from_top = start_offset;
        }
        Ok(())
    }

    /// Begins sweep by clearing per-block live line mark bitmaps.
    pub(crate) fn begin_sweep(&mut self) {
        self.active_hole = None;
        self.recyclable_blocks.clear();
        for meta in self.blocks.values_mut() {
            if meta.status != BlockStatus::Free {
                meta.clear_marks();
            }
        }
    }

    /// Records a surviving old-space object's exact line span in its block's mark bitmap.
    pub(crate) fn mark_surviving_object(
        &mut self,
        block_id: u32,
        start_line: u16,
        line_count: u16,
    ) {
        if let Some(meta) = self.blocks.get_mut(&block_id) {
            BlockMeta::set_lines(&mut meta.line_marks, start_line, line_count);
            meta.live_objects += 1;
        }
    }

    /// Classifies every block after marking:
    /// - Empty blocks -> `madvise` + `PROT_NONE` OS release -> `free_blocks`
    /// - Fragmented blocks -> `EvacuateCandidate`
    /// - Partially free blocks -> `Recyclable` (holes available for bump reuse!)
    /// - Full blocks -> `Full`
    pub(crate) fn finish_sweep(
        &mut self,
        cage: &mut HeapCage,
    ) -> Result<(ImmixSweepStats, Vec<u32>), GcError> {
        let mut stats = ImmixSweepStats::default();
        let mut evacuate_candidates = Vec::new();

        let block_ids: Vec<u32> = self.blocks.keys().copied().collect();
        for block_id in block_ids {
            let Some(meta) = self.blocks.get_mut(&block_id) else {
                continue;
            };
            if meta.status == BlockStatus::Free {
                continue;
            }

            let marked_lines = BlockMeta::count_set_lines(&meta.line_marks);
            meta.marked_line_count = marked_lines;
            meta.line_occupied = meta.line_marks;
            meta.hole_count = BlockMeta::count_holes(&meta.line_marks);

            if marked_lines == 0 {
                // Entire 32 KiB block is dead: immediately release physical pages to OS!
                let offset = meta.cage_offset;
                cage.decommit_range(offset, IMMIX_BLOCK_SIZE)?;
                meta.status = BlockStatus::Free;
                meta.line_occupied = [0; 4];
                meta.hole_count = 1;
                self.free_blocks.push_back(block_id);
                if self
                    .active_hole
                    .is_some_and(|hole| hole.block_id == block_id)
                {
                    self.active_hole = None;
                }
                stats.blocks_released_to_os += 1;
            } else if usize::from(marked_lines) == LINES_PER_BLOCK {
                meta.status = BlockStatus::Full;
                stats.full_blocks += 1;
            } else if meta.hole_count >= self.evacuation_hole_threshold
                || marked_lines <= self.evacuation_max_live_lines
            {
                meta.status = BlockStatus::EvacuateCandidate;
                evacuate_candidates.push(block_id);
                stats.evacuation_candidates += 1;
            } else {
                meta.status = BlockStatus::Recyclable;
                self.recyclable_blocks.push_back(block_id);
                stats.blocks_recycled += 1;
            }
        }

        // Sort recyclable blocks by highest live density first to pack holes tightly.
        let mut sorted: Vec<u32> = self.recyclable_blocks.drain(..).collect();
        sorted.sort_by(|a, b| {
            let la = self.blocks.get(a).map_or(0, |m| m.marked_line_count);
            let lb = self.blocks.get(b).map_or(0, |m| m.marked_line_count);
            lb.cmp(&la)
        });
        self.recyclable_blocks.extend(sorted);

        Ok((stats, evacuate_candidates))
    }

    /// Marks an evacuated source block as empty and releases its physical pages to the OS.
    pub(crate) fn release_evacuated_block(
        &mut self,
        cage: &mut HeapCage,
        block_id: u32,
    ) -> Result<(), GcError> {
        if let Some(meta) = self.blocks.get_mut(&block_id) {
            let offset = meta.cage_offset;
            cage.decommit_range(offset, IMMIX_BLOCK_SIZE)?;
            meta.line_marks = [0; 4];
            meta.line_occupied = [0; 4];
            meta.marked_line_count = 0;
            meta.live_objects = 0;
            meta.hole_count = 1;
            meta.status = BlockStatus::Free;
            self.free_blocks.push_back(block_id);
            if self
                .active_hole
                .is_some_and(|hole| hole.block_id == block_id)
            {
                self.active_hole = None;
            }
            self.evacuated_blocks_total += 1;
        }
        Ok(())
    }

    fn try_alloc_in_active_hole(
        &mut self,
        eff_size: usize,
        eff_align: usize,
        avoid_block: Option<u32>,
    ) -> Result<Option<ImmixAlloc>, GcError> {
        let Some(mut hole) = self.active_hole else {
            return Ok(None);
        };
        if avoid_block == Some(hole.block_id) {
            return Ok(None);
        }
        let Some(meta) = self.blocks.get(&hole.block_id) else {
            self.active_hole = None;
            return Ok(None);
        };
        if matches!(
            meta.status,
            BlockStatus::Free | BlockStatus::EvacuateCandidate
        ) {
            self.active_hole = None;
            return Ok(None);
        }
        let Some(aligned) = align_up(hole.cursor_offset, eff_align) else {
            return Ok(None);
        };
        let Some(obj_end) = aligned.checked_add(eff_size) else {
            return Ok(None);
        };
        if obj_end > hole.limit_offset {
            return Ok(None);
        }
        let rel_cursor = hole.cursor_offset.saturating_sub(meta.cage_offset);
        let allow_partial_line = if rel_cursor.is_multiple_of(IMMIX_LINE_SIZE) {
            None
        } else {
            u16::try_from(rel_cursor / IMMIX_LINE_SIZE).ok()
        };
        let rel_start = aligned.saturating_sub(meta.cage_offset);
        let rel_end = obj_end.saturating_sub(meta.cage_offset);
        let start_line = rel_start / IMMIX_LINE_SIZE;
        let end_line = rel_end.div_ceil(IMMIX_LINE_SIZE);
        for line in start_line..end_line {
            let is_allowed_partial = allow_partial_line.is_some_and(|l| usize::from(l) == line);
            if !is_allowed_partial && BlockMeta::is_line_set(&meta.line_occupied, line) {
                self.active_hole = None;
                return Ok(None);
            }
        }
        let alloc =
            self.commit_alloc_in_block(hole.block_id, aligned, eff_size, allow_partial_line)?;
        hole.cursor_offset = obj_end;
        self.active_hole = Some(hole);
        Ok(Some(alloc))
    }

    fn commit_alloc_in_block(
        &mut self,
        block_id: u32,
        aligned_offset: usize,
        eff_size: usize,
        allow_partial_start_line: Option<u16>,
    ) -> Result<ImmixAlloc, GcError> {
        let meta = self.blocks.get_mut(&block_id).ok_or(GcError::OutOfMemory {
            requested_bytes: eff_size,
        })?;
        if meta.status == BlockStatus::Free || meta.status == BlockStatus::EvacuateCandidate {
            return Err(GcError::InvalidConfiguration(
                "attempted allocation into a free or evacuation-candidate Immix block",
            ));
        }
        if aligned_offset < meta.cage_offset
            || aligned_offset >= meta.cage_offset + IMMIX_BLOCK_SIZE
        {
            return Err(GcError::InvalidConfiguration(
                "Immix allocation offset escapes its block",
            ));
        }
        let rel = aligned_offset - meta.cage_offset;
        let end_byte = rel.checked_add(eff_size).ok_or(GcError::OutOfMemory {
            requested_bytes: eff_size,
        })?;
        if end_byte > IMMIX_BLOCK_SIZE {
            return Err(GcError::InvalidConfiguration(
                "Immix allocation payload escapes its block",
            ));
        }
        let start_line = u16::try_from(rel / IMMIX_LINE_SIZE).map_err(|_| {
            GcError::InvalidConfiguration("Immix start line exceeds metadata width")
        })?;
        let end_line = u16::try_from(end_byte.div_ceil(IMMIX_LINE_SIZE))
            .map_err(|_| GcError::InvalidConfiguration("Immix end line exceeds metadata width"))?;
        let line_count = end_line.saturating_sub(start_line).max(1);
        for line in usize::from(start_line)..usize::from(start_line) + usize::from(line_count) {
            let is_allowed_partial =
                allow_partial_start_line.is_some_and(|l| usize::from(l) == line);
            if !is_allowed_partial && BlockMeta::is_line_set(&meta.line_occupied, line) {
                return Err(GcError::InvalidConfiguration(
                    "Immix allocation overlaps an already-occupied line",
                ));
            }
        }
        BlockMeta::set_lines(&mut meta.line_occupied, start_line, line_count);
        meta.live_objects += 1;
        let ptr = CompressedPtr::from_offset(aligned_offset)?;
        Ok(ImmixAlloc {
            ptr,
            block_id,
            start_line,
            line_count,
        })
    }

    fn find_next_hole_in_block(&self, block_id: u32, from_line: usize) -> Option<ActiveHole> {
        let meta = self.blocks.get(&block_id)?;
        if matches!(
            meta.status,
            BlockStatus::Free | BlockStatus::EvacuateCandidate
        ) {
            return None;
        }
        let (start_line, end_line) = meta.next_free_hole(from_line)?;
        Some(ActiveHole {
            block_id,
            cursor_offset: meta.cage_offset + start_line * IMMIX_LINE_SIZE,
            limit_offset: meta.cage_offset + end_line * IMMIX_LINE_SIZE,
            next_search_line: end_line,
        })
    }

    fn pop_recyclable_block(&mut self, avoid_block: Option<u32>) -> Option<u32> {
        let len = self.recyclable_blocks.len();
        for _ in 0..len {
            let id = self.recyclable_blocks.pop_front()?;
            if avoid_block == Some(id) {
                self.recyclable_blocks.push_back(id);
            } else {
                return Some(id);
            }
        }
        None
    }

    fn acquire_fresh_block(&mut self, cage: &mut HeapCage) -> Result<u32, GcError> {
        if let Some(block_id) = self.free_blocks.pop_front() {
            let offset = self
                .blocks
                .get(&block_id)
                .ok_or(GcError::OutOfMemory {
                    requested_bytes: IMMIX_BLOCK_SIZE,
                })?
                .cage_offset;
            cage.commit_range(offset, IMMIX_BLOCK_SIZE)?;
            if let Some(meta) = self.blocks.get_mut(&block_id) {
                meta.status = BlockStatus::Fresh;
                meta.line_marks = [0; 4];
                meta.line_occupied = [0; 4];
                meta.marked_line_count = 0;
                meta.live_objects = 0;
                meta.hole_count = 1;
            }
            return Ok(block_id);
        }

        // Skip any offset already occupied by a sparse high-offset allocation.
        while self.offset_to_block.contains_key(&self.next_fresh_offset) {
            self.next_fresh_offset = self.next_fresh_offset.checked_add(IMMIX_BLOCK_SIZE).ok_or(
                GcError::OutOfMemory {
                    requested_bytes: IMMIX_BLOCK_SIZE,
                },
            )?;
        }

        let end =
            self.next_fresh_offset
                .checked_add(IMMIX_BLOCK_SIZE)
                .ok_or(GcError::OutOfMemory {
                    requested_bytes: IMMIX_BLOCK_SIZE,
                })?;
        if end > self.los_cursor_from_top {
            return Err(GcError::OutOfMemory {
                requested_bytes: IMMIX_BLOCK_SIZE,
            });
        }

        let offset = self.next_fresh_offset;
        cage.reserve_region(offset, IMMIX_BLOCK_SIZE, CageRegionKind::ImmixBlock)?;
        if let Err(err) = cage.commit_range(offset, IMMIX_BLOCK_SIZE) {
            let _rollback =
                cage.release_region_exact(offset, IMMIX_BLOCK_SIZE, CageRegionKind::ImmixBlock);
            return Err(err.into());
        }
        self.next_fresh_offset = end;

        let id = self.next_block_id;
        self.next_block_id = self
            .next_block_id
            .checked_add(1)
            .ok_or(GcError::OutOfMemory {
                requested_bytes: IMMIX_BLOCK_SIZE,
            })?;
        self.blocks.insert(id, BlockMeta::new(id, offset));
        self.offset_to_block.insert(offset, id);
        Ok(id)
    }
}
