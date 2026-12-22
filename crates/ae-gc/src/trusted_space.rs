//! Out-of-cage Trusted Space metadata arena.
//!
//! Spec: SPEC.md §4 (Trusted Space), §9 (Unified GC Metadata).
//!
//! Lives completely outside the 32 GiB virtual heap cage in normal host memory,
//! making it unreachable by arbitrary in-cage [`CompressedPtr`] offsets:
//! - [`TypeDescriptor`] table (sizes, alignments, trace/update/drop function pointers)
//! - Object-start map validated by every checked access (`CellStarts`)
//! - Authoritative per-cell metadata (`CellRecord`) and sharded concurrent mark directory
//! - Lock-free epoch-stamped tri-color mark bitmap slab (`MarkSlab`)
//! - Out-of-cage hidden-class / shape descriptor slots (`ShapeDescriptor`)

use std::any::{TypeId, type_name};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use ae_base::NodeSlot;

use crate::cage::{CAGE_ALIGNMENT, CageMapping, CompressedPtr, HeapCage, VerifiedCell};
use crate::cell_starts::{CellStart, CellStarts};
use crate::error::GcError;
use crate::rooting::{PointerUpdater, Trace, Tracer};

const MARK_SEGMENT_LEN: usize = 65_536;
const MARK_SEGMENT_COUNT: usize = 128; // 8,388,608 concurrent live cell slots
const DIR_SHARDS: usize = 64;

/// Multiplicative hasher for cage-relative cell addresses.
///
/// The trusted-space tables below are keyed by [`CompressedPtr`] — an allocator
/// produced cage offset, never attacker-chosen text — and are probed on every
/// validated cell access, several times per property operation. The default
/// `RandomState` (SipHash-1-3, keyed per map) spends more time hashing eight
/// bytes than the probe that follows. A multiplicative mix of the offset
/// matches the collision resistance actually needed here: `CompressedPtr`
/// values are dense and sequential, which this scrambles across buckets.
#[derive(Default, Clone, Copy)]
pub(crate) struct CellHasher(u64);

impl CellHasher {
    const MIX: u64 = 0x9E37_79B9_7F4A_7C15;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::MIX);
    }
}

impl std::hash::Hasher for CellHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(u64::try_from(value).unwrap_or(u64::MAX));
    }
}

/// [`CellHasher`] as a [`std::hash::BuildHasher`] for the hot metadata maps.
pub(crate) type CellBuildHasher = std::hash::BuildHasherDefault<CellHasher>;
/// Cell metadata map keyed by cage offset.
pub(crate) type CellMap<V> = HashMap<CompressedPtr, V, CellBuildHasher>;
/// Set of cells keyed by cage offset.
pub(crate) type CellSet = HashSet<CompressedPtr, CellBuildHasher>;

/// Tri-color SATB marking state for a GC cell (stored out-of-cage in Trusted Space).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MarkColor {
    /// Unvisited in the current cycle (candidate for sweep after Final Remark).
    White = 0,
    /// Reachable and queued for outgoing reference scanning.
    Gray = 1,
    /// Reachable and fully scanned (or allocated Black during an active SATB cycle).
    Black = 2,
}

const fn mark_color_from_packed(packed: u64) -> MarkColor {
    match packed & 0xFF {
        1 => MarkColor::Gray,
        2 => MarkColor::Black,
        _ => MarkColor::White,
    }
}

/// Unique identifier for a registered Rust type in Trusted Space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeDescriptorId(pub u32);

/// Unique identifier for an out-of-cage hidden-class / shape descriptor slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapeId(pub u32);

/// Hidden-class / shape metadata slot stored in Trusted Space (unreachable from the 32 GiB cage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeDescriptor {
    /// Unique shape identifier.
    pub id: ShapeId,
    /// Optional parent shape in the transition tree.
    pub parent: Option<ShapeId>,
    /// Number of named properties described by this shape.
    pub property_count: u16,
    /// Number of inline object slots.
    pub inline_slot_count: u16,
    /// Shape flags (frozen, sealed, dictionary mode, DOMJIT fast-path).
    pub flags: u32,
    /// Human-readable diagnostic label.
    pub label: String,
}

/// Region within the 32 GiB cage where a live GC cell currently resides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRegion {
    /// Bump-allocated young generation nursery cell with tenuring survival age.
    Nursery {
        /// Number of minor scavenges survived so far.
        age: u8,
    },
    /// Old-space Immix mark-region block cell.
    Immix {
        /// Immix block index within Old Space.
        block_id: u32,
        /// Starting 128-byte line index within the 32 KiB block (`0..256`).
        start_line: u16,
        /// Number of 128-byte lines spanned by this cell.
        line_count: u16,
    },
    /// Dedicated chunk-aligned large object allocation (> Immix medium threshold).
    LargeObject {
        /// Byte offset inside the 32 GiB cage (chunk-aligned).
        start_offset: usize,
        /// Committed byte length (multiple of `CAGE_CHUNK_SIZE`).
        committed_len: usize,
    },
}

pub(crate) type TraceFn = fn(&HeapCage, CompressedPtr, &mut Tracer<'_>);
pub(crate) type SyncTraceFn = fn(&CageMapping, CompressedPtr, &mut Tracer<'_>);
pub(crate) type UpdateFn = fn(&mut HeapCage, CompressedPtr, &mut PointerUpdater<'_>);
pub(crate) type DropFn = fn(&mut HeapCage, CompressedPtr);
pub(crate) type DomSlotFn = fn(&HeapCage, CompressedPtr) -> Result<Option<NodeSlot>, GcError>;
pub(crate) type ExternalBytesFn = fn(&HeapCage, CompressedPtr) -> usize;

/// Out-of-cage type descriptor storing size, alignment, and GC dispatch hooks.
#[derive(Clone)]
pub struct TypeDescriptor {
    /// Descriptor table index.
    pub id: TypeDescriptorId,
    /// Rust concrete `TypeId`.
    pub type_id: TypeId,
    /// Rust diagnostic type name.
    pub type_name: &'static str,
    /// Byte size (`size_of::<T>()`).
    pub size: usize,
    /// Byte alignment (`align_of::<T>()`).
    pub align: usize,
    /// `true` when `T: Sync`, allowing lock-free concurrent background thread tracing.
    pub concurrent_trace_safe: bool,
    /// `true` when `T::MAY_HAVE_DOM_SLOT` is set (e.g. `DomNodeCell<T>`).
    pub may_have_dom_slot: bool,
    /// `true` when `T::BARRIERED_EDGES` is set, so an old-space cell of this type is visited by a
    /// minor scavenge only after a barrier transaction opened it.
    pub barriered_edges: bool,
    pub(crate) trace_fn: TraceFn,
    pub(crate) trace_sync_fn: Option<SyncTraceFn>,
    pub(crate) update_fn: UpdateFn,
    pub(crate) drop_fn: DropFn,
    /// Reads the `NodeSlot` currently embedded in the cell, if the type exposes one.
    pub(crate) dom_slot_fn: DomSlotFn,
    /// Reads approximate out-of-cage heap bytes owned by a live cell.
    pub(crate) external_bytes_fn: ExternalBytesFn,
}

impl fmt::Debug for TypeDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypeDescriptor")
            .field("id", &self.id)
            .field("type_name", &self.type_name)
            .field("size", &self.size)
            .field("align", &self.align)
            .field("concurrent_trace_safe", &self.concurrent_trace_safe)
            .finish_non_exhaustive()
    }
}

/// Authoritative out-of-cage metadata record for a single live GC cell.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CellRecord {
    pub(crate) ptr: CompressedPtr,
    pub(crate) descriptor_id: TypeDescriptorId,
    pub(crate) mark_slot: u32,
    pub(crate) size: usize,
    pub(crate) align: usize,
    pub(crate) region: CellRegion,
    pub(crate) dom_slot: Option<NodeSlot>,
    /// Out-of-cage heap bytes charged to `TrustedSpace` when this cell was inserted.
    pub(crate) external_bytes: usize,
    /// Position of this cell's entry in the dense [`TrustedSpace::live_list`].
    /// Maintained by insert/remove/relocate so Final Remark can scan live cells
    /// with cache-dense iteration instead of hashing the whole cell map.
    pub(crate) live_index: u32,
    /// `true` when this cell's byte range is recorded in [`TrustedSpace::live_extents`].
    /// Monotonic nursery bump allocations bypass the `BTreeMap` in O(1) using per-semispace
    /// high-water marks and set this flag to `false`.
    pub(crate) in_extents_map: bool,
}

/// Proof that a cage range held no cell when it was checked.
///
/// Only [`TrustedSpace::validate_non_overlapping`] creates one. It has to be used before any other
/// cell is inserted or moved, so callers check and consume it for one cell at a time.
#[derive(Debug)]
pub(crate) struct FreeSpan {
    ptr: CompressedPtr,
    start: usize,
    end: usize,
    semi_idx: Option<usize>,
    /// The range lies above every cell of its nursery semi-space.
    use_fast_path: bool,
}

/// Dense live-cell entry for the Final Remark white scan.
///
/// Kept in lockstep with [`CellRecord::live_index`] by every cell-map mutation
/// so the STW remark walks one contiguous array instead of the whole hash map.
#[derive(Debug, Clone, Copy)]
struct LiveEntry {
    ptr: CompressedPtr,
    mark_slot: u32,
    /// Whether `directory` currently holds this cell's concurrent trace info.
    /// Keeping published entries across SATB cycles turns Initial Mark's
    /// directory sync into O(new cells) instead of an O(all live cells)
    /// rebuild inside the STW pause.
    in_directory: bool,
}

/// Lock-free epoch-stamped tri-color mark slab living in Trusted Space.
///
/// Each mark word packs `(epoch: u32, color: u8)` into an `AtomicU64`. Advancing
/// `current_epoch` resets every cell to `MarkColor::White` in **O(1)** time without
/// scanning the heap during STW Initial Mark.
pub(crate) struct MarkSlab {
    segments: Vec<OnceLock<Box<[AtomicU64]>>>,
}

impl fmt::Debug for MarkSlab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let allocated_segments = self.segments.iter().filter(|s| s.get().is_some()).count();
        f.debug_struct("MarkSlab")
            .field("allocated_segments", &allocated_segments)
            .field("max_slots", &(MARK_SEGMENT_LEN * MARK_SEGMENT_COUNT))
            .finish()
    }
}

impl MarkSlab {
    pub(crate) fn new() -> Self {
        let mut segments = Vec::with_capacity(MARK_SEGMENT_COUNT);
        for _ in 0..MARK_SEGMENT_COUNT {
            segments.push(OnceLock::new());
        }
        Self { segments }
    }

    fn slot_atomic(&self, mark_slot: u32) -> Option<&AtomicU64> {
        let idx = mark_slot as usize;
        let seg_idx = idx / MARK_SEGMENT_LEN;
        let off = idx % MARK_SEGMENT_LEN;
        let cell = self.segments.get(seg_idx)?;
        let segment = cell.get_or_init(|| {
            let mut words = Vec::with_capacity(MARK_SEGMENT_LEN);
            words.resize_with(MARK_SEGMENT_LEN, || AtomicU64::new(0));
            words.into_boxed_slice()
        });
        Some(&segment[off])
    }

    /// Borrows the first mark segment when it is already allocated.
    ///
    /// Cell mark slots are issued densely from zero and freed slots are recycled, so
    /// active JS heaps up to `65_536` live slots stay on segment 0. The Final Remark
    /// white scan hoists this borrow out of its per-cell loop, replacing a vector
    /// index plus an `OnceLock` probe per object with one bounds check.
    fn segment_zero(&self) -> Option<&[AtomicU64]> {
        self.segments.first()?.get().map(std::ops::Deref::deref)
    }

    /// Reads the color of a segment-0 slot without any lookup (see `segment_zero`).
    /// Slots outside segment 0 must use [`MarkSlab::color_of`].
    fn color_of_segment_zero(
        segment: &[AtomicU64],
        mark_slot: u32,
        current_epoch: u32,
    ) -> MarkColor {
        let idx = mark_slot as usize;
        if idx >= MARK_SEGMENT_LEN {
            return MarkColor::White;
        }
        let packed = segment[idx].load(Ordering::Acquire);
        let Ok(epoch) = u32::try_from(packed >> 8) else {
            return MarkColor::White;
        };
        if epoch == current_epoch {
            mark_color_from_packed(packed)
        } else {
            MarkColor::White
        }
    }

    pub(crate) fn ensure_slot(&self, mark_slot: u32) -> Result<(), GcError> {
        self.slot_atomic(mark_slot)
            .map(|_| ())
            .ok_or(GcError::OutOfMemory {
                requested_bytes: size_of::<AtomicU64>(),
            })
    }

    pub(crate) fn color_of(&self, mark_slot: u32, current_epoch: u32) -> MarkColor {
        let Some(atom) = self.slot_atomic(mark_slot) else {
            return MarkColor::White;
        };
        let packed = atom.load(Ordering::Acquire);
        let Ok(epoch) = u32::try_from(packed >> 8) else {
            return MarkColor::White;
        };
        if epoch == current_epoch {
            mark_color_from_packed(packed)
        } else {
            MarkColor::White
        }
    }

    /// Atomically transitions a White cell to Gray for `current_epoch`.
    /// Returns `true` iff this call won the transition (cell must be pushed to Gray queue).
    pub(crate) fn try_mark_gray(&self, mark_slot: u32, current_epoch: u32) -> bool {
        let Some(atom) = self.slot_atomic(mark_slot) else {
            return false;
        };
        let target = pack_mark(current_epoch, MarkColor::Gray);
        let mut current = atom.load(Ordering::Acquire);
        loop {
            let Ok(epoch) = u32::try_from(current >> 8) else {
                return false;
            };
            let color = if epoch == current_epoch {
                mark_color_from_packed(current)
            } else {
                MarkColor::White
            };
            if color != MarkColor::White {
                return false;
            }
            match atom.compare_exchange_weak(current, target, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    pub(crate) fn mark_black(&self, mark_slot: u32, current_epoch: u32) {
        if let Some(atom) = self.slot_atomic(mark_slot) {
            atom.store(
                pack_mark(current_epoch, MarkColor::Black),
                Ordering::Release,
            );
        }
    }

    pub(crate) fn clear_slot(&self, mark_slot: u32) {
        if let Some(atom) = self.slot_atomic(mark_slot) {
            atom.store(0, Ordering::Release);
        }
    }

    /// Clears every allocated mark word. This is intentionally O(slots) and is used only on the
    /// exceedingly rare u32 epoch wrap so a stale epoch-1 word can never be mistaken for a new cycle.
    pub(crate) fn clear_all(&self) {
        for segment in &self.segments {
            if let Some(words) = segment.get() {
                for word in words {
                    word.store(0, Ordering::Release);
                }
            }
        }
    }
}

const fn pack_mark(epoch: u32, color: MarkColor) -> u64 {
    ((epoch as u64) << 8) | (color as u64)
}

/// Compact cell entry read by the concurrent SATB background marker thread.
#[derive(Clone, Copy)]
pub(crate) struct ConcurrentCellInfo {
    pub(crate) mark_slot: u32,
    pub(crate) trace_sync: Option<SyncTraceFn>,
}

impl fmt::Debug for ConcurrentCellInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConcurrentCellInfo")
            .field("mark_slot", &self.mark_slot)
            .field("is_sync", &self.trace_sync.is_some())
            .finish()
    }
}

/// Sharded concurrent cell lookup directory enabling lock-free/low-contention background
/// marking alongside mutator allocations.
pub(crate) struct ConcurrentCellDirectory {
    shards: Vec<RwLock<CellMap<ConcurrentCellInfo>>>,
}

impl fmt::Debug for ConcurrentCellDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConcurrentCellDirectory")
            .field("shards", &self.shards.len())
            .finish()
    }
}

impl ConcurrentCellDirectory {
    pub(crate) fn new() -> Self {
        let mut shards = Vec::with_capacity(DIR_SHARDS);
        for _ in 0..DIR_SHARDS {
            shards.push(RwLock::new(CellMap::default()));
        }
        Self { shards }
    }

    const fn shard_idx(ptr: CompressedPtr) -> usize {
        // Fibonacci-style mix over raw 32-bit compressed offset.
        let mixed = ptr.raw().wrapping_mul(0x9E37_79B1);
        ((mixed >> 26) as usize) & (DIR_SHARDS - 1)
    }

    pub(crate) fn insert(&self, ptr: CompressedPtr, info: ConcurrentCellInfo) {
        let shard = &self.shards[Self::shard_idx(ptr)];
        if let Ok(mut map) = shard.write() {
            map.insert(ptr, info);
        }
    }

    pub(crate) fn remove(&self, ptr: CompressedPtr) {
        let shard = &self.shards[Self::shard_idx(ptr)];
        if let Ok(mut map) = shard.write() {
            map.remove(&ptr);
        }
    }

    pub(crate) fn get(&self, ptr: CompressedPtr) -> Option<ConcurrentCellInfo> {
        let shard = &self.shards[Self::shard_idx(ptr)];
        shard.read().ok()?.get(&ptr).copied()
    }

    pub(crate) fn clear(&self) {
        for shard in &self.shards {
            if let Ok(mut map) = shard.write() {
                map.clear();
            }
        }
    }
}

/// Out-of-cage Trusted Space metadata arena owned by [`crate::GcHeap`].
#[derive(Debug)]
pub struct TrustedSpace {
    descriptors: Vec<TypeDescriptor>,
    type_id_to_desc: HashMap<TypeId, TypeDescriptorId, CellBuildHasher>,
    cells: CellMap<CellRecord>,
    /// Start address and type of every cell in `cells`, plus the tombstone Final Remark sets on a
    /// dead cell whose record waits for sweep. Validated accesses read only this map.
    starts: CellStarts,
    /// Dense list of every live cell, parallel to `cells` and indexed by
    /// [`CellRecord::live_index`]. Insert appends, remove swap-removes, relocate
    /// rewrites in place; Final Remark scans this instead of the hash map.
    live_list: Vec<LiveEntry>,
    /// Disjoint half-open byte extents `[start_offset, end_offset)` for every cell in `cells`
    /// that is not tracked by the O(1) monotonic nursery fast path (all old-space/large cells
    /// plus any non-monotonic nursery restores). Enforces non-overlap before any raw `ptr::write`
    /// or relocation into the cage.
    live_extents: BTreeMap<usize, usize>,
    /// Start offset of the two contiguous nursery semi-spaces (`0` if unbounded/standalone).
    nursery_start: usize,
    /// Capacity in bytes of one nursery semi-space (`0` disables the O(1) nursery fast path).
    nursery_semi_bytes: usize,
    /// Monotonic high-water end offsets for `[semi_space_0, semi_space_1]`.
    nursery_semi_high: [usize; 2],
    /// Number of live cells currently tracked via the O(1) fast path in each semi-space.
    nursery_fast_count: [usize; 2],
    next_mark_slot: u32,
    free_mark_slots: Vec<u32>,
    mark_slab: Arc<MarkSlab>,
    directory: Arc<ConcurrentCellDirectory>,
    /// `true` while `directory` is synchronized for an active SATB concurrent major cycle.
    /// When `false`, short-lived nursery allocations and minor scavenges skip sharded lock churn.
    directory_active: bool,
    total_external_bytes: usize,
    nursery_external_bytes: usize,
    shapes: Vec<ShapeDescriptor>,
}

impl TrustedSpace {
    /// Creates a fresh out-of-cage Trusted Space arena.
    #[must_use]
    pub fn new() -> Self {
        Self::with_nursery_bounds(0, 0)
    }

    /// Creates a Trusted Space arena aware of the two contiguous bump-allocated nursery
    /// semi-spaces `[nursery_start, nursery_start + 2 * nursery_semi_bytes)`.
    pub(crate) fn with_nursery_bounds(nursery_start: usize, nursery_semi_bytes: usize) -> Self {
        Self {
            descriptors: Vec::new(),
            type_id_to_desc: HashMap::default(),
            cells: CellMap::default(),
            starts: CellStarts::default(),
            live_list: Vec::new(),
            live_extents: BTreeMap::new(),
            nursery_start,
            nursery_semi_bytes,
            nursery_semi_high: [
                nursery_start,
                nursery_start.saturating_add(nursery_semi_bytes),
            ],
            nursery_fast_count: [0, 0],
            next_mark_slot: 0,
            free_mark_slots: Vec::new(),
            mark_slab: Arc::new(MarkSlab::new()),
            directory: Arc::new(ConcurrentCellDirectory::new()),
            directory_active: false,
            total_external_bytes: 0,
            nursery_external_bytes: 0,
            shapes: Vec::new(),
        }
    }

    /// Registers or retrieves the [`TypeDescriptorId`] for a `Trace + Sync` type.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidConfiguration`] if the descriptor identifier space is exhausted.
    pub fn register_sync_type<T: Trace + Sync + 'static>(
        &mut self,
    ) -> Result<TypeDescriptorId, GcError> {
        self.register_type_internal::<T>(Some(trace_sync_trampoline::<T>))
    }

    /// Registers or retrieves the [`TypeDescriptorId`] for a thread-local (`!Sync`) `Trace` type.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidConfiguration`] if the descriptor identifier space is exhausted.
    pub fn register_local_type<T: Trace + 'static>(&mut self) -> Result<TypeDescriptorId, GcError> {
        self.register_type_internal::<T>(None)
    }

    fn register_type_internal<T: Trace + 'static>(
        &mut self,
        trace_sync_fn: Option<SyncTraceFn>,
    ) -> Result<TypeDescriptorId, GcError> {
        let tid = TypeId::of::<T>();
        if let Some(&existing) = self.type_id_to_desc.get(&tid) {
            // Upgrade descriptor to concurrent-safe if later registered via `alloc` (`Sync`).
            if trace_sync_fn.is_some()
                && let Some(desc) = self.descriptors.get_mut(existing.0 as usize)
                && desc.trace_sync_fn.is_none()
            {
                desc.trace_sync_fn = trace_sync_fn;
                desc.concurrent_trace_safe = true;
            }
            return Ok(existing);
        }
        let descriptor_index = u32::try_from(self.descriptors.len()).map_err(|_| {
            GcError::InvalidConfiguration("trusted-space type descriptor table exhausted")
        })?;
        let id = TypeDescriptorId(descriptor_index);
        self.descriptors.push(TypeDescriptor {
            id,
            type_id: tid,
            type_name: type_name::<T>(),
            size: size_of::<T>(),
            align: align_of::<T>(),
            concurrent_trace_safe: trace_sync_fn.is_some(),
            may_have_dom_slot: T::MAY_HAVE_DOM_SLOT,
            barriered_edges: T::BARRIERED_EDGES,
            trace_fn: trace_trampoline::<T>,
            trace_sync_fn,
            update_fn: update_trampoline::<T>,
            drop_fn: drop_trampoline::<T>,
            dom_slot_fn: dom_slot_trampoline::<T>,
            external_bytes_fn: external_bytes_trampoline::<T>,
        });
        self.type_id_to_desc.insert(tid, id);
        Ok(id)
    }

    /// Looks up a registered [`TypeDescriptor`] by ID.
    #[must_use]
    pub fn descriptor(&self, id: TypeDescriptorId) -> Option<&TypeDescriptor> {
        self.descriptors.get(id.0 as usize)
    }

    /// Returns all registered type descriptors.
    #[must_use]
    pub fn descriptors(&self) -> &[TypeDescriptor] {
        &self.descriptors
    }

    /// Allocates an out-of-cage [`ShapeDescriptor`] slot (hidden class metadata).
    ///
    /// # Errors
    /// Returns [`GcError::OutOfMemory`] if `u32::MAX` shapes are exhausted.
    pub fn register_shape(
        &mut self,
        parent: Option<ShapeId>,
        property_count: u16,
        inline_slot_count: u16,
        flags: u32,
        label: impl Into<String>,
    ) -> Result<ShapeId, GcError> {
        let raw = u32::try_from(self.shapes.len()).map_err(|_| GcError::OutOfMemory {
            requested_bytes: size_of::<ShapeDescriptor>(),
        })?;
        let id = ShapeId(raw);
        self.shapes.push(ShapeDescriptor {
            id,
            parent,
            property_count,
            inline_slot_count,
            flags,
            label: label.into(),
        });
        Ok(id)
    }

    /// Reads an out-of-cage [`ShapeDescriptor`] by ID.
    #[must_use]
    pub fn shape(&self, id: ShapeId) -> Option<&ShapeDescriptor> {
        self.shapes.get(id.0 as usize)
    }

    /// Number of currently live cells tracked in Trusted Space.
    #[must_use]
    pub fn live_cell_count(&self) -> usize {
        self.cells.len()
    }

    pub(crate) fn shared_mark_slab(&self) -> Arc<MarkSlab> {
        Arc::clone(&self.mark_slab)
    }

    pub(crate) fn shared_directory(&self) -> Arc<ConcurrentCellDirectory> {
        Arc::clone(&self.directory)
    }

    pub(crate) fn alloc_mark_slot(&mut self) -> Result<u32, GcError> {
        let slot = if let Some(reused) = self.free_mark_slots.pop() {
            reused
        } else {
            let slot = self.next_mark_slot;
            self.next_mark_slot =
                self.next_mark_slot
                    .checked_add(1)
                    .ok_or(GcError::OutOfMemory {
                        requested_bytes: size_of::<AtomicU64>(),
                    })?;
            slot
        };
        self.mark_slab.ensure_slot(slot)?;
        self.mark_slab.clear_slot(slot);
        Ok(slot)
    }

    fn nursery_semi_bounds(&self, idx: usize) -> (usize, usize) {
        let base = self.nursery_start + idx * self.nursery_semi_bytes;
        (base, base + self.nursery_semi_bytes)
    }

    const fn nursery_semi_index(&self, start: usize, end: usize) -> Option<usize> {
        if self.nursery_semi_bytes == 0 {
            return None;
        }
        let semi0 = self.nursery_start;
        let semi1 = semi0 + self.nursery_semi_bytes;
        let semi_end = semi1 + self.nursery_semi_bytes;
        if start >= semi0 && end <= semi1 {
            Some(0)
        } else if start >= semi1 && end <= semi_end {
            Some(1)
        } else {
            None
        }
    }

    fn maybe_reset_nursery_semi(&mut self, semi_idx: usize) {
        if self.nursery_fast_count[semi_idx] != 0 {
            return;
        }
        let (base, limit) = self.nursery_semi_bounds(semi_idx);
        if self.live_extents.range(base..limit).next().is_none() {
            self.nursery_semi_high[semi_idx] = base;
        }
    }

    fn release_cell_extent(&mut self, ptr: CompressedPtr, size: usize, in_extents_map: bool) {
        let Some(start) = ptr.offset() else {
            return;
        };
        let end = start.saturating_add(size.max(CAGE_ALIGNMENT));
        if in_extents_map {
            self.live_extents.remove(&start);
            if let Some(semi_idx) = self.nursery_semi_index(start, end) {
                self.maybe_reset_nursery_semi(semi_idx);
            }
        } else if let Some(semi_idx) = self.nursery_semi_index(start, end) {
            self.nursery_fast_count[semi_idx] = self.nursery_fast_count[semi_idx].saturating_sub(1);
            self.maybe_reset_nursery_semi(semi_idx);
        }
    }

    fn record_cell_extent(&mut self, span: &FreeSpan) -> bool {
        if span.use_fast_path
            && let Some(idx) = span.semi_idx
        {
            self.nursery_semi_high[idx] = span.end;
            self.nursery_fast_count[idx] += 1;
            false
        } else {
            self.live_extents.insert(span.start, span.end);
            if let Some(idx) = span.semi_idx {
                self.nursery_semi_high[idx] = self.nursery_semi_high[idx].max(span.end);
            }
            true
        }
    }

    fn has_fast_nursery_overlap(&self, start: usize, end: usize) -> bool {
        self.cells.values().any(|record| {
            if record.in_extents_map {
                return false;
            }
            let Some(cell_start) = record.ptr.offset() else {
                return false;
            };
            let cell_end = cell_start.saturating_add(record.size.max(CAGE_ALIGNMENT));
            cell_start < end && cell_end > start
        })
    }

    /// Validates that `[ptr, ptr + size.max(CAGE_ALIGNMENT))` does not overlap any live or
    /// pending-death cell currently tracked in Trusted Space.
    pub(crate) fn validate_non_overlapping(
        &self,
        ptr: CompressedPtr,
        size: usize,
    ) -> Result<FreeSpan, GcError> {
        if self.starts.is_occupied(ptr) {
            return Err(if self.starts.is_pending_death(ptr) {
                GcError::InvalidPointer(ptr)
            } else {
                GcError::DuplicateCell(ptr)
            });
        }
        let start = ptr.offset().ok_or(GcError::InvalidPointer(ptr))?;
        let eff_size = size.max(CAGE_ALIGNMENT);
        let end = start
            .checked_add(eff_size)
            .ok_or(GcError::ObjectTooLarge { size })?;

        if let Some(semi_idx) = self.nursery_semi_index(start, end) {
            if start >= self.nursery_semi_high[semi_idx] {
                return Ok(FreeSpan {
                    ptr,
                    start,
                    end,
                    semi_idx: Some(semi_idx),
                    use_fast_path: true,
                });
            }
            if let Some((&_prev_start, &prev_end)) = self.live_extents.range(..end).next_back()
                && prev_end > start
            {
                return Err(GcError::InvalidConfiguration(
                    "allocated cell range overlaps an existing live cell",
                ));
            }
            if self.nursery_fast_count[semi_idx] > 0 && self.has_fast_nursery_overlap(start, end) {
                return Err(GcError::InvalidConfiguration(
                    "allocated cell range overlaps an existing live cell",
                ));
            }
            return Ok(FreeSpan {
                ptr,
                start,
                end,
                semi_idx: Some(semi_idx),
                use_fast_path: false,
            });
        }

        if let Some((&_prev_start, &prev_end)) = self.live_extents.range(..end).next_back()
            && prev_end > start
        {
            return Err(GcError::InvalidConfiguration(
                "allocated cell range overlaps an existing live cell",
            ));
        }
        let nursery_end = self
            .nursery_start
            .saturating_add(self.nursery_semi_bytes.saturating_mul(2));
        if self.nursery_semi_bytes > 0
            && start < nursery_end
            && end > self.nursery_start
            && (self.nursery_fast_count[0] > 0 || self.nursery_fast_count[1] > 0)
            && self.has_fast_nursery_overlap(start, end)
        {
            return Err(GcError::InvalidConfiguration(
                "allocated cell range overlaps an existing live cell",
            ));
        }
        Ok(FreeSpan {
            ptr,
            start,
            end,
            semi_idx: None,
            use_fast_path: false,
        })
    }

    /// Total out-of-cage heap bytes charged by live cells.
    #[must_use]
    pub const fn total_external_bytes(&self) -> usize {
        self.total_external_bytes
    }

    /// Out-of-cage heap bytes charged by live cells currently in the nursery.
    #[must_use]
    pub const fn nursery_external_bytes(&self) -> usize {
        self.nursery_external_bytes
    }

    /// Recomputes and updates the charged external bytes for an initialized cell (for example after snapshot restore).
    pub(crate) fn refresh_external_bytes(&mut self, cage: &HeapCage, ptr: CompressedPtr) {
        let Some(record) = self.cells.get(&ptr) else {
            return;
        };
        let Some(descriptor) = self.descriptors.get(record.descriptor_id.0 as usize) else {
            return;
        };
        let next = (descriptor.external_bytes_fn)(cage, ptr);
        let Some(record) = self.cells.get_mut(&ptr) else {
            return;
        };
        let prev = record.external_bytes;
        let is_nursery = matches!(record.region, CellRegion::Nursery { .. });
        record.external_bytes = next;
        self.total_external_bytes = self
            .total_external_bytes
            .saturating_sub(prev)
            .saturating_add(next);
        if is_nursery {
            self.nursery_external_bytes = self
                .nursery_external_bytes
                .saturating_sub(prev)
                .saturating_add(next);
        }
    }

    pub(crate) fn insert_cell(
        &mut self,
        ptr: CompressedPtr,
        descriptor_id: TypeDescriptorId,
        region: CellRegion,
        dom_slot: Option<NodeSlot>,
        allocate_black_epoch: Option<u32>,
        external_bytes: usize,
    ) -> Result<u32, GcError> {
        let desc = self
            .descriptors
            .get(descriptor_id.0 as usize)
            .ok_or(GcError::InvalidPointer(ptr))?;
        let size = desc.size;
        let align = desc.align;
        let trace_sync = desc.trace_sync_fn;
        let span = self.validate_non_overlapping(ptr, size)?;

        let mark_slot = self.alloc_mark_slot()?;
        if let Some(epoch) = allocate_black_epoch {
            self.mark_slab.mark_black(mark_slot, epoch);
        }

        let in_extents_map = self.record_cell_extent(&span);
        let record = CellRecord {
            ptr,
            descriptor_id,
            mark_slot,
            size,
            align,
            region,
            dom_slot,
            external_bytes,
            live_index: u32::try_from(self.live_list.len()).unwrap_or(u32::MAX),
            in_extents_map,
        };
        self.live_list.push(LiveEntry {
            ptr,
            mark_slot,
            in_directory: false,
        });
        self.cells.insert(ptr, record);
        self.starts.insert(ptr, descriptor_id);
        self.total_external_bytes = self.total_external_bytes.saturating_add(external_bytes);
        if matches!(region, CellRegion::Nursery { .. }) {
            self.nursery_external_bytes =
                self.nursery_external_bytes.saturating_add(external_bytes);
        }
        // Concurrent publication is deliberately a separate second phase. The heap first finishes
        // object initialization, metadata registration, and allocation-edge capture; only then may
        // the background marker observe this cell in the lock-free directory.
        let _ = trace_sync;
        Ok(mark_slot)
    }

    /// Returns `true` when at least one registered type descriptor supports concurrent `Sync` tracing.
    pub(crate) fn has_sync_descriptors(&self) -> bool {
        self.descriptors.iter().any(|d| d.trace_sync_fn.is_some())
    }

    /// Synchronizes the sharded concurrent marker directory with the live cells
    /// that were not published in an earlier cycle. Entries for cells already
    /// present stay in place; entries for cells removed/relocated while the
    /// directory was inactive were removed/updated by the mutators, so only
    /// new live cells are inserted here. Caller holds the SATB worker paused.
    pub(crate) fn activate_directory_for_marking(&mut self) {
        if self.directory_active {
            return;
        }
        for index in 0..self.live_list.len() {
            if self.live_list[index].in_directory {
                continue;
            }
            let ptr = self.live_list[index].ptr;
            let Some(record) = self.cells.get(&ptr) else {
                continue;
            };
            if self.starts.is_pending_death(ptr) {
                continue;
            }
            let trace_sync = self
                .descriptors
                .get(record.descriptor_id.0 as usize)
                .and_then(|d| d.trace_sync_fn);
            self.directory.insert(
                ptr,
                ConcurrentCellInfo {
                    mark_slot: record.mark_slot,
                    trace_sync,
                },
            );
            self.live_list[index].in_directory = true;
        }
        self.directory_active = true;
    }

    /// Deactivates the concurrent marker directory once SATB marking is
    /// inactive. Published entries stay for the next cycle; cells allocated
    /// while inactive remain unpublished until activation. Removals and
    /// relocations clean up published entries immediately, so no stale
    /// mapping can be observed when the worker is resumed.
    pub(crate) fn deactivate_directory(&mut self) {
        if !self.directory_active {
            return;
        }
        self.directory_active = false;
    }

    /// Publishes a fully initialized/registered cell to the concurrent marker directory.
    pub(crate) fn publish_cell(&mut self, ptr: CompressedPtr) {
        if !self.directory_active {
            return;
        }
        let Some(record) = self.cells.get(&ptr) else {
            return;
        };
        let Some(descriptor) = self.descriptor(record.descriptor_id) else {
            return;
        };
        let live_index = record.live_index as usize;
        let info = ConcurrentCellInfo {
            mark_slot: record.mark_slot,
            trace_sync: descriptor.trace_sync_fn,
        };
        self.directory.insert(ptr, info);
        if let Some(entry) = self.live_list.get_mut(live_index)
            && entry.ptr == ptr
        {
            entry.in_directory = true;
        }
    }

    pub(crate) fn remove_cell(&mut self, ptr: CompressedPtr) -> Option<CellRecord> {
        let record = self.cells.remove(&ptr)?;
        self.starts.remove(ptr);
        // Keep the dense live list in lockstep via swap-remove, repairing the moved
        // entry's back-pointer. The index is always in range by construction; the
        // fallback retains consistency if that invariant ever broke.
        let idx = record.live_index as usize;
        let in_directory = self
            .live_list
            .get(idx)
            .is_some_and(|entry| entry.ptr == ptr && entry.in_directory);
        if idx < self.live_list.len() && self.live_list[idx].ptr == ptr {
            self.live_list.swap_remove(idx);
            if let Some(moved) = self.live_list.get(idx)
                && let Some(moved_record) = self.cells.get_mut(&moved.ptr)
            {
                moved_record.live_index = u32::try_from(idx).unwrap_or(u32::MAX);
            }
        } else {
            debug_assert!(false, "live_list out of lockstep in remove_cell");
            self.live_list.retain(|entry| entry.ptr != ptr);
        }
        self.release_cell_extent(ptr, record.size, record.in_extents_map);
        self.total_external_bytes = self
            .total_external_bytes
            .saturating_sub(record.external_bytes);
        if matches!(record.region, CellRegion::Nursery { .. }) {
            self.nursery_external_bytes = self
                .nursery_external_bytes
                .saturating_sub(record.external_bytes);
        }
        if in_directory {
            // Entries persist across inactive cycles, so remove published cells
            // even when the directory is currently inactive; otherwise a later
            // activation could expose a stale mapping to the marker.
            self.directory.remove(ptr);
        }
        self.mark_slab.clear_slot(record.mark_slot);
        self.free_mark_slots.push(record.mark_slot);
        Some(record)
    }

    /// Moves the metadata of the cell at `old_ptr` to `destination`.
    ///
    /// Taking the [`FreeSpan`] ties the move to one overlap check: the caller proves the
    /// destination free, copies the object bytes there, and hands that same proof over.
    pub(crate) fn relocate_cell(
        &mut self,
        old_ptr: CompressedPtr,
        destination: &FreeSpan,
        new_region: CellRegion,
    ) -> Result<CellRecord, GcError> {
        let mut record = self
            .cells
            .remove(&old_ptr)
            .ok_or(GcError::InvalidPointer(old_ptr))?;
        let new_ptr = destination.ptr;
        self.release_cell_extent(old_ptr, record.size, record.in_extents_map);
        record.in_extents_map = self.record_cell_extent(destination);
        let was_nursery = matches!(record.region, CellRegion::Nursery { .. });
        let is_nursery = matches!(new_region, CellRegion::Nursery { .. });
        record.ptr = new_ptr;
        record.region = new_region;
        if was_nursery && !is_nursery {
            self.nursery_external_bytes = self
                .nursery_external_bytes
                .saturating_sub(record.external_bytes);
        } else if !was_nursery && is_nursery {
            self.nursery_external_bytes = self
                .nursery_external_bytes
                .saturating_add(record.external_bytes);
        }
        // The mark slot travels with the object; only the address changes in the dense list.
        let live_index = record.live_index as usize;
        let old_in_directory = self
            .live_list
            .get(live_index)
            .is_some_and(|entry| entry.ptr == old_ptr && entry.in_directory);
        if old_in_directory {
            // Published entries persist across inactive cycles; move or retire
            // the mapping immediately so no stale address survives.
            self.directory.remove(old_ptr);
        }
        if live_index < self.live_list.len() && self.live_list[live_index].ptr == old_ptr {
            self.live_list[live_index].ptr = new_ptr;
            self.live_list[live_index].in_directory = false;
        } else {
            debug_assert!(false, "live_list out of lockstep in relocate_cell");
        }

        let trace_sync = if self.directory_active {
            self.descriptors
                .get(record.descriptor_id.0 as usize)
                .and_then(|d| d.trace_sync_fn)
        } else {
            None
        };

        let pending_death = self.starts.is_pending_death(old_ptr);
        self.starts.remove(old_ptr);
        self.starts.insert(new_ptr, record.descriptor_id);
        if pending_death {
            self.starts.set_pending_death(new_ptr);
        }
        self.cells.insert(new_ptr, record);
        if self.directory_active {
            self.directory.insert(
                new_ptr,
                ConcurrentCellInfo {
                    mark_slot: record.mark_slot,
                    trace_sync,
                },
            );
            if let Some(entry) = self.live_list.get_mut(live_index)
                && entry.ptr == new_ptr
            {
                entry.in_directory = true;
            }
        }
        Ok(record)
    }

    /// Moves a cell's metadata from `moved_to` back to where `original` describes it.
    pub(crate) fn undo_relocation(
        &mut self,
        moved_to: CompressedPtr,
        original: &CellRecord,
    ) -> Result<(), GcError> {
        let span = self.validate_non_overlapping(original.ptr, original.size)?;
        self.relocate_cell(moved_to, &span, original.region)?;
        Ok(())
    }

    /// Clears all live cell metadata during `GcHeap::drop` before cell destructors run so
    /// heap teardown invalidates every cell in bulk without O(N log N) `BTreeMap` removals.
    pub(crate) fn clear_for_drop(&mut self) {
        self.cells.clear();
        self.starts.clear();
        self.live_list.clear();
        self.live_extents.clear();
        self.nursery_fast_count = [0, 0];
        self.nursery_semi_high = [
            self.nursery_start,
            self.nursery_start.saturating_add(self.nursery_semi_bytes),
        ];
        self.directory_active = false;
        self.directory.clear();
        self.total_external_bytes = 0;
        self.nursery_external_bytes = 0;
    }

    #[inline]
    pub(crate) fn get_cell(&self, ptr: CompressedPtr) -> Option<&CellRecord> {
        self.cells.get(&ptr)
    }

    /// Updates the collector-owned DOM slot after a barrier transaction replaces the cell.
    pub(crate) fn set_dom_slot(&mut self, ptr: CompressedPtr, slot: Option<NodeSlot>) {
        if let Some(record) = self.cells.get_mut(&ptr) {
            record.dom_slot = slot;
        }
    }

    pub(crate) fn cells_iter(&self) -> impl Iterator<Item = &CellRecord> {
        self.cells.values()
    }

    pub(crate) fn color_of_slot(&self, mark_slot: u32, current_epoch: u32) -> MarkColor {
        self.mark_slab.color_of(mark_slot, current_epoch)
    }

    pub(crate) fn mark_black_slot(&self, mark_slot: u32, current_epoch: u32) {
        self.mark_slab.mark_black(mark_slot, current_epoch);
    }

    pub(crate) fn color_of(&self, ptr: CompressedPtr, current_epoch: u32) -> MarkColor {
        let Some(record) = self.cells.get(&ptr) else {
            return MarkColor::White;
        };
        self.mark_slab.color_of(record.mark_slot, current_epoch)
    }

    pub(crate) fn try_mark_gray(&self, ptr: CompressedPtr, current_epoch: u32) -> bool {
        let Some(record) = self.cells.get(&ptr) else {
            return false;
        };
        self.mark_slab
            .try_mark_gray(record.mark_slot, current_epoch)
    }

    pub(crate) fn mark_black(&self, ptr: CompressedPtr, current_epoch: u32) {
        if let Some(record) = self.cells.get(&ptr) {
            self.mark_slab.mark_black(record.mark_slot, current_epoch);
        }
    }

    /// Single-pass Final Remark white collection over the dense live list.
    ///
    /// Spec: SPEC.md §9 (brief final remark). Walks one contiguous array with direct
    /// mark-word reads instead of hashing the whole cell map, stamps the pending-death
    /// tombstone inline so swept cells can never validate as capabilities again, and appends the
    /// white (dead) set to the caller-supplied buffer so the STW remark performs no
    /// allocation in the steady state.
    ///
    /// Callers must hold the SATB worker paused: no concurrent marker may change mark
    /// words while the scan runs, and no mutator epoch may be active.
    pub(crate) fn collect_white_into<'a>(
        &mut self,
        epoch: u32,
        dead: &'a mut Vec<CompressedPtr>,
    ) -> &'a [CompressedPtr] {
        // Disjoint field borrows: the dense list is read-only here while pending-death
        // stamps go to the start map, one byte store per white cell.
        // Hoist the segment-0 borrow: nearly all live slots live there, so the hot path
        // is one bounds check plus an atomic load per cell. Slots outside segment 0
        // take the general path per slot (heaps with more issued slots than one
        // segment holds must never misread a live mark word as White).
        if let Some(segment) = self.mark_slab.segment_zero() {
            for entry in &self.live_list {
                let is_white = if (entry.mark_slot as usize) < MARK_SEGMENT_LEN {
                    MarkSlab::color_of_segment_zero(segment, entry.mark_slot, epoch)
                        == MarkColor::White
                } else {
                    self.mark_slab.color_of(entry.mark_slot, epoch) == MarkColor::White
                };
                if is_white {
                    self.starts.set_pending_death(entry.ptr);
                    dead.push(entry.ptr);
                }
            }
        } else {
            for entry in &self.live_list {
                if self.mark_slab.color_of(entry.mark_slot, epoch) == MarkColor::White {
                    self.starts.set_pending_death(entry.ptr);
                    dead.push(entry.ptr);
                }
            }
        }
        dead
    }

    /// Returns `true` if `ptr` has been marked pending death by Final Remark.
    pub(crate) fn is_pending_death(&self, ptr: CompressedPtr) -> bool {
        self.starts.is_pending_death(ptr)
    }

    /// Validates that `ptr` is a live cell of concrete Rust type `T`, minting a [`VerifiedCell<T>`].
    #[inline]
    pub(crate) fn verify_live<T: 'static>(
        &self,
        ptr: CompressedPtr,
    ) -> Result<VerifiedCell<T>, GcError> {
        if let CellStart::Live(id) = self.starts.get(ptr)
            && let Some(desc) = self.descriptors.get(id.0 as usize)
            && desc.type_id == TypeId::of::<T>()
        {
            return Ok(VerifiedCell::new_verified(ptr));
        }
        self.verify_live_in_full(ptr)
    }

    /// [`Self::verify_live`] for everything but a match on the first look: a type whose descriptor
    /// index does not fit the start map, or an error to describe.
    #[cold]
    #[inline(never)]
    fn verify_live_in_full<T: 'static>(
        &self,
        ptr: CompressedPtr,
    ) -> Result<VerifiedCell<T>, GcError> {
        let descriptor_id = match self.starts.get(ptr) {
            CellStart::Live(id) => id,
            CellStart::LiveWide => {
                self.cells
                    .get(&ptr)
                    .ok_or(GcError::InvalidPointer(ptr))?
                    .descriptor_id
            }
            CellStart::Dead => return Err(GcError::InvalidPointer(ptr)),
        };
        let desc = self
            .descriptors
            .get(descriptor_id.0 as usize)
            .ok_or(GcError::InvalidPointer(ptr))?;
        // Size and alignment need no separate check: every cell takes them from its descriptor,
        // and one `TypeId` has one layout.
        if desc.type_id != TypeId::of::<T>() {
            return Err(GcError::TypeMismatch {
                ptr,
                expected: type_name::<T>(),
                actual: desc.type_name,
            });
        }
        Ok(VerifiedCell::new_verified(ptr))
    }

    /// Validates that `ptr` is any live cell (for type-erased `Gc<'gc, ()>`).
    pub(crate) fn verify_any_live(&self, ptr: CompressedPtr) -> Result<(), GcError> {
        match self.starts.get(ptr) {
            CellStart::Dead => Err(GcError::InvalidPointer(ptr)),
            CellStart::Live(_) | CellStart::LiveWide => Ok(()),
        }
    }

    /// Whether `ptr` is a live cell whose type can never own a DOM node slot. `false` also covers
    /// every cell the start map alone cannot answer for.
    pub(crate) fn type_has_no_dom_slot(&self, ptr: CompressedPtr) -> bool {
        matches!(self.starts.get(ptr), CellStart::Live(id)
            if self.descriptors.get(id.0 as usize).is_some_and(|desc| !desc.may_have_dom_slot))
    }

    /// Whether the start map and the cell records name the same cells with the same types.
    pub(crate) fn starts_match_records(&self) -> bool {
        self.starts.occupied_count() == self.cells.len()
            && self.cells.values().all(|record| {
                self.starts.is_occupied(record.ptr)
                    && match self.starts.get(record.ptr) {
                        CellStart::Live(id) => id == record.descriptor_id,
                        CellStart::LiveWide | CellStart::Dead => true,
                    }
            })
    }
}

impl Default for TrustedSpace {
    fn default() -> Self {
        Self::new()
    }
}

fn trace_trampoline<T: Trace + 'static>(
    cage: &HeapCage,
    ptr: CompressedPtr,
    tracer: &mut Tracer<'_>,
) {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    if let Ok(obj) = cage.cell_ref(&verified) {
        obj.trace(tracer);
    }
}

fn trace_sync_trampoline<T: Trace + Sync + 'static>(
    mapping: &CageMapping,
    ptr: CompressedPtr,
    tracer: &mut Tracer<'_>,
) {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    if let Ok(obj) = mapping.cell_ref_verified(&verified) {
        obj.trace(tracer);
    }
}

fn update_trampoline<T: Trace + 'static>(
    cage: &mut HeapCage,
    ptr: CompressedPtr,
    updater: &mut PointerUpdater<'_>,
) {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    if let Ok(obj) = cage.cell_mut(&verified) {
        obj.update_pointers(updater);
    }
}

fn drop_trampoline<T: Trace + 'static>(cage: &mut HeapCage, ptr: CompressedPtr) {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    let _ = cage.drop_cell(&verified);
}

fn dom_slot_trampoline<T: Trace + 'static>(
    cage: &HeapCage,
    ptr: CompressedPtr,
) -> Result<Option<NodeSlot>, GcError> {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    cage.cell_ref(&verified)
        .map(Trace::dom_node_slot)
        .map_err(GcError::Cage)
}

fn external_bytes_trampoline<T: Trace + 'static>(cage: &HeapCage, ptr: CompressedPtr) -> usize {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    cage.cell_ref(&verified).map_or(0, Trace::external_bytes)
}
