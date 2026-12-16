//! Unified generational/mark-region heap integrating nursery, Immix, SATB, weakness,
//! snapshots, external pointers, and Dual-Region DOM slot reclamation.
//!
//! Spec: SPEC.md §4 (32 GB Heap Sandbox Cage and Trusted Space), §5 (GC barriers,
//! safepoints, and cage safety), and §9 (Dual-Region Unified GC design).
//!
//! # Safepoint model
//!
//! `GcHeap::mutate` is a mutator epoch. Moving collections are never started re-entrantly
//! from inside that epoch, because doing so could invalidate unregistered stack-local
//! `Gc<'gc, T>` handles. Collections run at explicit safepoints after the epoch ends; the
//! invariant lifetime brand makes it a Rust compile error to carry a `Gc<'gc, T>` across
//! one. Persistent cross-safepoint references must use [`Root<T>`], and weak conditional
//! references must use [`WeakRef<T>`] or ephemerons.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Instant;

use ae_base::{NodeSlot, SlotAllocator};

use crate::cage::{
    CAGE_ALIGNMENT, CAGE_CHUNK_SIZE, CAGE_SIZE, CageRegionKind, CompressedPtr, GUARD_PREFIX_SIZE,
    HeapCage, MAX_OBJECT_ALIGN,
};
use crate::error::{GcError, InvariantViolation, SnapshotError};
use crate::external_table::{ExternalHandle, ExternalPointerTable, ExternalTypeTag};
use crate::immix::{IMMIX_MEDIUM_THRESHOLD, ImmixSpace, ImmixSweepStats};
use crate::nursery::NurserySpace;
use crate::rooting::{
    DomNodeCell, Gc, GcBarrierToken, GcField, PointerUpdater, Root, RootRegistry, Trace, Tracer,
};
use crate::satb::{PauseStats, SatbCoordinator};
use crate::snapshot::{
    HeapSnapshot, RestoredRoots, SnapshotCell, SnapshotInitFn, SnapshotRegion, SnapshotRootEntry,
    SnapshotTypeEntry, SnapshotTypeRegistry,
};
use crate::trusted_space::{CellRecord, CellRegion, MarkColor, TrustedSpace, TypeDescriptorId};
use crate::weak::{
    EphemeronMapId, EphemeronTable, FinalizationRecord, FinalizationRegistryId, FinalizationTable,
    WeakRef, WeakTable,
};

/// Default nursery semi-space capacity (8 MiB per semi-space, 16 MiB total nursery region).
pub const DEFAULT_NURSERY_SEMI_SPACE_BYTES: usize = 8 * 1024 * 1024;

/// Default number of minor scavenges a nursery object survives before promotion to Immix.
pub const DEFAULT_TENURE_AGE: u8 = 2;

/// Maximum number of fragmented Immix blocks evacuated opportunistically per major sweep.
///
/// Evacuation is incremental so compaction work cannot dominate the collector critical path.
const MAX_EVACUATED_BLOCKS_PER_SWEEP: usize = 1;

/// Heap sizing and generational configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcConfig {
    /// Reserved virtual cage size in bytes. The production default is exactly 32 GiB.
    pub reserved_bytes: usize,
    /// Capacity of each copying nursery semi-space in bytes.
    pub nursery_semi_space_bytes: usize,
    /// Minor-scavenge survival age at which objects promote to old space.
    pub tenure_age: u8,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            reserved_bytes: CAGE_SIZE,
            nursery_semi_space_bytes: DEFAULT_NURSERY_SEMI_SPACE_BYTES,
            tenure_age: DEFAULT_TENURE_AGE,
        }
    }
}

/// Statistics produced by one copying nursery scavenge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MinorGcStats {
    /// Nursery objects copied into the survivor semi-space.
    pub survivors_copied: usize,
    /// Nursery objects promoted into Immix old space.
    pub objects_promoted: usize,
    /// Unreachable nursery objects dropped and reclaimed.
    pub dead_objects_swept: usize,
    /// Old-space owners present in the rebuilt remembered set.
    pub remembered_owners: usize,
    /// Duration of the minor stop-the-world scavenge.
    pub duration_ns: u64,
}

/// Statistics produced by the STW final-remark phase of SATB marking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MajorRemarkStats {
    /// Objects traced on the mutator thread during final remark.
    pub remark_traced: usize,
    /// Ephemeron values rescued by the iterative fixpoint.
    pub ephemeron_values_marked: usize,
    /// Weak references cleared.
    pub weak_refs_cleared: usize,
    /// Ephemeron entries whose keys died.
    pub ephemeron_entries_cleared: usize,
    /// Finalization registrations whose targets died.
    pub finalizations_queued: usize,
    /// White objects placed in the pending lazy sweep set.
    pub dead_objects_pending_sweep: usize,
    /// Measured final-remark STW duration in nanoseconds.
    pub pause_ns: u64,
}

/// Statistics produced by the non-Lattice/lazy old-space sweep and evacuation phase.
#[derive(Debug, Clone, Copy, Default)]
pub struct MajorSweepStats {
    /// Dead cells dropped and removed from Trusted Space.
    pub cells_swept: usize,
    /// Immix block classification and OS-release summary.
    pub immix: ImmixSweepStats,
    /// Live objects evacuated out of the selected fragmented block.
    pub evacuated_objects: usize,
    /// Fragmented Immix blocks evacuated this cycle.
    pub evacuated_blocks: usize,
    /// Bytes in dead large objects returned to the operating system.
    pub large_object_bytes_released: usize,
    /// Wall-clock duration of the lazy sweep (not counted as a STW SATB pause).
    pub duration_ns: u64,
}

/// Point-in-time heap telemetry useful for embedders, `DevTools`, and tests.
#[derive(Debug, Clone, Copy)]
pub struct GcHeapStats {
    /// Completed nursery scavenges since heap creation, including in-script safepoints.
    pub minor_collections: u64,
    /// Completed major sweeps since heap creation.
    pub major_collections: u64,
    /// Total reserved virtual bytes.
    pub reserved_bytes: usize,
    /// Currently committed cage bytes.
    pub committed_bytes: usize,
    /// Physical bytes explicitly returned to the OS since heap creation.
    pub pages_released_bytes: u64,
    /// Live cells in Trusted Space.
    pub live_cells: usize,
    /// Used bytes in active nursery From-Space.
    pub nursery_used_bytes: usize,
    /// Immix blocks currently allocated (including free/reusable block metadata).
    pub immix_blocks: usize,
    /// Recyclable Immix blocks with reusable free line holes.
    pub recyclable_immix_blocks: usize,
    /// Live persistent roots.
    pub roots: usize,
    /// Live external pointer handles.
    pub external_handles: usize,
    /// Objects traced by the concurrent background marker over the heap lifetime.
    pub concurrent_marked: u64,
    /// SATB pre-write barrier captures over the heap lifetime.
    pub satb_barrier_hits: u64,
    /// Remembered old-space owner objects.
    pub remembered_owners: usize,
    /// Allocated weak-handle slots in Trusted Space, including reusable retired slots.
    pub weak_slots: usize,
    /// Free Immix blocks available for reuse.
    pub free_immix_blocks: usize,
    /// Allocations reused from Immix line holes over the heap lifetime.
    pub immix_recycled_line_allocations: u64,
    /// Immix blocks evacuated over the heap lifetime.
    pub immix_evacuated_blocks_total: u64,
    /// Recorded p99 STW pause.
    pub pause_p99: std::time::Duration,
}

#[derive(Debug, Clone, Copy)]
struct NamedRootEntry {
    ptr: CompressedPtr,
    type_id: TypeId,
    root_id: u32,
    root_generation: u64,
}

#[derive(Debug)]
struct PendingMajorSweep {
    dead_ptrs: Vec<CompressedPtr>,
}

/// Reusable Final Remark scratch buffers.
///
/// Spec: SPEC.md §9 (brief final remark). Every container below retains its capacity
/// across major cycles so the STW remark performs zero heap allocation in the steady
/// state: no allocator lock touch, no page faults, minimal preemption exposure.
#[derive(Debug, Default)]
struct RemarkScratch {
    roots: Vec<CompressedPtr>,
    queue: VecDeque<CompressedPtr>,
    repair_queue: VecDeque<CompressedPtr>,
    children: Vec<CompressedPtr>,
    dead: Vec<CompressedPtr>,
}

/// Unified moving garbage-collected heap inside one 32 GiB compressed-pointer cage.
///
/// Spec: SPEC.md §9 (Generational + Mark-Region, Low-Latency Concurrency, Compile-Time
/// Precise Rooting, Weakness & Ephemerons, Multi-Heap/Cold Snapshots/Memory Return).
pub struct GcHeap {
    cage: HeapCage,
    trusted: TrustedSpace,
    nursery: NurserySpace,
    immix: ImmixSpace,
    roots: Arc<Mutex<RootRegistry>>,
    named_roots: HashMap<String, NamedRootEntry>,
    weak: WeakTable,
    finalization: FinalizationTable,
    ephemerons: EphemeronTable,
    external: ExternalPointerTable,
    dom_slot_allocator: Option<Arc<Mutex<SlotAllocator>>>,
    /// Slots abandoned by a live cell. Reclaimed when the allocator lock is free, at the next
    /// collection, or at heap teardown — never while another live cell still records the slot.
    pending_dom_slots: Vec<NodeSlot>,
    satb: SatbCoordinator,
    satb_mutated_owners: BTreeSet<CompressedPtr>,
    pause_stats: PauseStats,
    pending_major_sweep: Option<PendingMajorSweep>,
    remark_scratch: RemarkScratch,
    nursery_semi_space_bytes: usize,
    tenure_age: u8,
    minor_collections: u64,
    major_collections: u64,
}

impl fmt::Debug for GcHeap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcHeap")
            .field("reserved_bytes", &self.cage.reserved_size())
            .field("committed_bytes", &self.cage.committed_bytes())
            .field("live_cells", &self.trusted.live_cell_count())
            .field("nursery_used_bytes", &self.nursery.used_in_from_space())
            .field("immix_blocks", &self.immix.block_count())
            .field("minor_collections", &self.minor_collections)
            .field("major_collections", &self.major_collections)
            .finish_non_exhaustive()
    }
}

impl GcHeap {
    /// Creates a heap with the production default full **32 GiB** virtual reservation.
    ///
    /// # Errors
    /// Returns [`GcError::Cage`] if the OS refuses the virtual reservation.
    pub fn new() -> Result<Self, GcError> {
        Self::with_config(GcConfig::default())
    }

    /// Creates a heap with explicit region sizing.
    ///
    /// Tests and constrained embedders may reserve less than 32 GiB. Production configuration
    /// uses the full cage; no object-placement or API capability is removed at smaller sizes.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidConfiguration`] or [`GcError::Cage`].
    pub fn with_config(config: GcConfig) -> Result<Self, GcError> {
        if config.tenure_age == 0 {
            return Err(GcError::InvalidConfiguration(
                "tenure age must be at least one minor scavenge",
            ));
        }
        if config.nursery_semi_space_bytes < CAGE_CHUNK_SIZE
            || !config
                .nursery_semi_space_bytes
                .is_multiple_of(CAGE_CHUNK_SIZE)
        {
            return Err(GcError::InvalidConfiguration(
                "nursery semi-space size must be a non-zero multiple of 32 KiB",
            ));
        }
        let nursery_len = config
            .nursery_semi_space_bytes
            .checked_mul(2)
            .ok_or(GcError::InvalidConfiguration("nursery size overflow"))?;
        let nursery_end = GUARD_PREFIX_SIZE
            .checked_add(nursery_len)
            .ok_or(GcError::InvalidConfiguration("nursery end overflow"))?;
        if nursery_end >= config.reserved_bytes {
            return Err(GcError::InvalidConfiguration(
                "nursery leaves no old-space capacity in the cage",
            ));
        }

        let mut cage = HeapCage::with_size(config.reserved_bytes)?;
        cage.reserve_region(GUARD_PREFIX_SIZE, nursery_len, CageRegionKind::Nursery)?;
        let nursery = NurserySpace::new(
            GUARD_PREFIX_SIZE,
            config.nursery_semi_space_bytes,
            config.tenure_age,
        );
        let immix = ImmixSpace::new(nursery.region_end(), cage.reserved_size());
        let trusted =
            TrustedSpace::with_nursery_bounds(GUARD_PREFIX_SIZE, config.nursery_semi_space_bytes);
        let satb = SatbCoordinator::new(
            cage.shared_mapping(),
            trusted.shared_mark_slab(),
            trusted.shared_directory(),
        )?;

        Ok(Self {
            cage,
            trusted,
            nursery,
            immix,
            roots: Arc::new(Mutex::new(RootRegistry::new())),
            named_roots: HashMap::new(),
            weak: WeakTable::new(),
            finalization: FinalizationTable::new(),
            ephemerons: EphemeronTable::new(),
            external: ExternalPointerTable::new(),
            dom_slot_allocator: None,
            pending_dom_slots: Vec::new(),
            satb,
            satb_mutated_owners: BTreeSet::new(),
            pause_stats: PauseStats::new(),
            pending_major_sweep: None,
            remark_scratch: RemarkScratch::default(),
            nursery_semi_space_bytes: config.nursery_semi_space_bytes,
            tenure_age: config.tenure_age,
            minor_collections: 0,
            major_collections: 0,
        })
    }

    /// Enters a compile-time-branded mutation epoch.
    ///
    /// Spec: SPEC.md §9 (Compile-Time Precise Rooting). The higher-ranked lifetime makes
    /// `Gc<'gc, T>` invariantly bound to this epoch, so it cannot be returned or stored across
    /// a safepoint. Use [`GcScope::root`] for persistent cross-safepoint ownership.
    pub fn mutate<R>(&mut self, f: impl for<'gc> FnOnce(GcScope<'gc>) -> R) -> R {
        let epoch = MutationEpoch(self);
        let scope = GcScope {
            heap: &mut *epoch.0,
            _brand: PhantomData,
        };
        f(scope)
    }

    /// Attaches the pinned `SoA` DOM slot allocator whose dead node slots are reclaimed by sweep
    /// and by heap teardown.
    ///
    /// Spec: SPEC.md §9 (`NodeSlot` is returned to a typed free-list when a dead DOM node is swept).
    /// A slot replaced inside a barrier transaction is returned at the end of that mutation epoch
    /// when no other live cell still owns it. The allocator lock must not be held across
    /// collection or heap drop; mutation epochs only reclaim when the lock is free.
    pub fn attach_dom_slot_allocator(&mut self, allocator: Arc<Mutex<SlotAllocator>>) {
        self.dom_slot_allocator = Some(allocator);
    }

    /// Inserts an out-of-cage resource into the type-tagged External Pointer Table.
    ///
    /// # Errors
    /// Returns [`GcError::External`] when table capacity is exhausted.
    pub fn insert_external<T: Send + 'static>(
        &mut self,
        tag: ExternalTypeTag,
        value: T,
    ) -> Result<ExternalHandle, GcError> {
        self.external.insert(tag, value).map_err(GcError::External)
    }

    /// Resolves an external handle after generation, tag, and concrete type validation.
    ///
    /// # Errors
    /// Returns [`GcError::External`] for stale, forged, or type-confused handles.
    pub fn external<T: 'static>(
        &self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<&T, GcError> {
        self.external.get(handle, tag).map_err(GcError::External)
    }

    /// Resolves an external handle mutably after generation, tag, and concrete type validation.
    ///
    /// # Errors
    /// Returns [`GcError::External`] for stale, forged, or type-confused handles.
    pub fn external_mut<T: 'static>(
        &mut self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<&mut T, GcError> {
        self.external
            .get_mut(handle, tag)
            .map_err(GcError::External)
    }

    /// Removes an external resource and invalidates all stale generations of its handle.
    ///
    /// # Errors
    /// Returns [`GcError::External`] if the handle or type is invalid.
    pub fn remove_external<T: Send + 'static>(
        &mut self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<T, GcError> {
        self.external.remove(handle, tag).map_err(GcError::External)
    }

    /// Live cells whose registered type is `T`.
    #[must_use]
    pub fn cells_of<T: 'static>(&self) -> Vec<CompressedPtr> {
        self.trusted
            .cells_iter()
            .filter(|record| self.trusted.verify_live::<T>(record.ptr).is_ok())
            .map(|record| record.ptr)
            .collect()
    }

    /// Reads a live cell by its compressed address.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] when `ptr` is not a live `T`.
    pub fn read_cell<T: 'static>(&self, ptr: CompressedPtr) -> Result<&T, GcError> {
        let verified = self.trusted.verify_live::<T>(ptr)?;
        self.cage.cell_ref(&verified).map_err(GcError::Cage)
    }

    /// Mutates a live cell inside the same SATB and generational barrier as [`GcScope::mutate_cell`].
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] when `ptr` is not a live `T`.
    pub fn write_cell<T: 'static, R>(
        &mut self,
        ptr: CompressedPtr,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, GcError> {
        let pause_guard = self.satb.pause_guard();
        for old in self.trace_children(ptr) {
            self.record_satb_pre_write(old);
        }
        let verified = self.trusted.verify_live::<T>(ptr)?;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let cell = match self.cage.cell_mut(&verified).map_err(GcError::Cage) {
                Ok(cell) => cell,
                Err(err) => return Err(err),
            };
            Ok::<R, GcError>(f(cell))
        }));
        self.sync_dom_slot_ownership(ptr);
        for new_edge in self.trace_children(ptr) {
            self.record_generational_post_write(ptr, new_edge);
        }
        drop(pause_guard);
        match outcome {
            Ok(result) => result,
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Drains finalization records for one registry. Other registries stay queued.
    #[must_use]
    pub fn drain_finalization_registry(
        &mut self,
        registry: FinalizationRegistryId,
    ) -> Vec<FinalizationRecord> {
        self.finalization.drain_registry(registry)
    }

    /// Registers a strong named root suitable for snapshotting Realm/bootstrap objects.
    ///
    /// The name itself owns an independent root slot, so the target remains live even if the
    /// source [`Root<T>`] handle is dropped.
    ///
    /// # Errors
    /// Returns [`GcError::ForeignRoot`], [`GcError::InvalidRoot`], or [`GcError::LockPoisoned`].
    pub fn register_named_root<T: 'static>(
        &mut self,
        name: impl Into<String>,
        root: &Root<T>,
    ) -> Result<(), GcError> {
        if !root.belongs_to(&self.roots) {
            return Err(GcError::ForeignRoot);
        }
        let ptr = root.compressed().ok_or(GcError::InvalidRoot)?;
        self.trusted.verify_live::<T>(ptr)?;
        let mut registry = self.roots.lock().map_err(|_| GcError::LockPoisoned)?;
        let (root_id, root_generation) = registry.register_type_erased(ptr, TypeId::of::<T>())?;
        drop(registry);
        let replaced = self.named_roots.insert(
            name.into(),
            NamedRootEntry {
                ptr,
                type_id: TypeId::of::<T>(),
                root_id,
                root_generation,
            },
        );
        if let Some(old) = replaced {
            let mut registry = self.roots.lock().map_err(|_| GcError::LockPoisoned)?;
            registry.unregister(old.root_id, old.root_generation);
        }
        self.record_satb_pre_write(ptr);
        Ok(())
    }

    /// Removes a named strong root. Returns `true` when the name existed.
    pub fn unregister_named_root(&mut self, name: &str) -> bool {
        let Some(entry) = self.named_roots.remove(name) else {
            return false;
        };
        if let Ok(mut registry) = self.roots.lock() {
            registry.unregister(entry.root_id, entry.root_generation);
        }
        true
    }

    /// Drains queued finalization notifications for the host event loop.
    ///
    /// Spec: ECMA-262 §26.2 (`FinalizationRegistry` cleanup jobs are host-scheduled, never
    /// invoked synchronously inside the collector).
    pub fn drain_finalization_records(&mut self) -> Vec<FinalizationRecord> {
        self.finalization.drain_pending()
    }

    /// Number of pending finalization notifications.
    #[must_use]
    pub fn pending_finalization_count(&self) -> usize {
        self.finalization.pending_len()
    }

    /// Returns the shared pause-statistics recorder.
    #[must_use]
    pub const fn pause_stats(&self) -> &PauseStats {
        &self.pause_stats
    }

    /// Returns `true` when active nursery occupancy crossed the minor collection trigger.
    #[must_use]
    pub const fn should_collect_minor(&self) -> bool {
        self.nursery.should_scavenge()
    }

    /// Returns `true` when a major SATB cycle is active.
    #[must_use]
    pub fn is_marking_active(&self) -> bool {
        self.satb.is_active()
    }

    /// Returns `true` when a final remark has completed but lazy sweep is pending.
    #[must_use]
    pub fn is_major_sweep_pending(&self) -> bool {
        self.pending_major_sweep.is_some()
    }

    /// Point-in-time heap telemetry.
    #[must_use]
    pub fn stats(&self) -> GcHeapStats {
        GcHeapStats {
            minor_collections: self.minor_collections,
            major_collections: self.major_collections,
            reserved_bytes: self.cage.reserved_size(),
            committed_bytes: self.cage.committed_bytes(),
            pages_released_bytes: self.cage.pages_released_bytes(),
            live_cells: self.trusted.live_cell_count(),
            nursery_used_bytes: self.nursery.used_in_from_space(),
            immix_blocks: self.immix.block_count(),
            recyclable_immix_blocks: self.immix.recyclable_block_count(),
            remembered_owners: self.nursery.remembered().owner_count(),
            weak_slots: self.weak.allocated_slots(),
            free_immix_blocks: self.immix.free_block_count(),
            immix_recycled_line_allocations: self.immix.recycled_line_allocations(),
            immix_evacuated_blocks_total: self.immix.evacuated_blocks_total(),
            roots: self
                .roots
                .lock()
                .map_or(0, |registry| registry.live_count()),
            external_handles: self.external.live_count(),
            concurrent_marked: self.satb.marked_concurrently_count(),
            satb_barrier_hits: self.satb.satb_barrier_hits(),
            pause_p99: self.pause_stats.p99(),
        }
    }

    /// Allocating constructor for a DOM node cell paired with its `SoA` [`ae_base::NodeSlot`].
    ///
    /// This convenience keeps the exact dual-region ownership pattern visible to `ae-dom` while
    /// preserving compile-time rooting rules.
    ///
    /// # Errors
    /// Propagates allocation/type-registration errors.
    pub fn alloc_dom_node<'gc, T: Trace + Sync + Send>(
        scope: &mut GcScope<'gc>,
        slot: ae_base::NodeSlot,
        payload: T,
    ) -> Result<Gc<'gc, DomNodeCell<T>>, GcError> {
        scope.alloc(DomNodeCell::new(slot, payload))
    }

    /// Starts the Initial Mark STW pause and launches concurrent SATB marking.
    ///
    /// Spec: SPEC.md §9 (main-thread pause limited to root scan) and §5 (tri-color SATB invariant).
    ///
    /// # Errors
    /// Returns an error if a cycle is already active or lazy sweep state is inconsistent.
    pub fn begin_major_collection(&mut self) -> Result<u32, GcError> {
        if self.satb.is_active() {
            return Err(GcError::InvalidConfiguration(
                "major SATB cycle already active",
            ));
        }
        if self.pending_major_sweep.is_some() {
            self.sweep_major()?;
        }

        let pause_start = Instant::now();
        self.satb.pause_worker();
        self.trusted.activate_directory_for_marking();
        let epoch = self.satb.next_epoch();
        self.satb_mutated_owners.clear();
        let mut roots = Vec::new();
        {
            let registry = self.roots.lock().map_err(|_| GcError::LockPoisoned)?;
            registry.collect_live_ptrs(&mut roots);
        }
        self.finalization.collect_held_roots(&mut roots);

        let mut initial_gray = Vec::new();
        for ptr in roots {
            if self.trusted.try_mark_gray(ptr, epoch) {
                initial_gray.push(ptr);
            }
        }
        self.satb.start_cycle(epoch, initial_gray);
        self.pause_stats.record(pause_start.elapsed());
        Ok(epoch)
    }

    /// Traces currently queued `!Sync` objects on the owning mutator thread.
    ///
    /// `Sync` objects are drained by the background SATB worker. Rust correctly prevents the
    /// worker from sharing `!Sync` objects, so their slice of tracing is cooperatively executed
    /// here before Final Remark.
    ///
    /// # Errors
    /// This operation is infallible at present but returns `Result` for forward-compatible
    /// checked tracing failures without breaking embedders.
    pub fn process_main_thread_marking(&mut self) -> Result<usize, GcError> {
        if !self.satb.is_active() {
            return Ok(0);
        }
        let epoch = self.satb.current_epoch();
        let pending = self.satb.take_mutator_gray();
        let mut queue = VecDeque::from(pending);
        let mut traced = 0;
        while let Some(ptr) = queue.pop_front() {
            if self.trusted.color_of(ptr, epoch) != MarkColor::Gray {
                continue;
            }
            for child in self.trace_children(ptr) {
                if self.trusted.try_mark_gray(child, epoch) {
                    queue.push_back(child);
                }
            }
            self.trusted.mark_black(ptr, epoch);
            traced += 1;
        }
        Ok(traced)
    }

    /// Waits until the concurrent SATB worker has drained all currently available `Sync` work.
    ///
    /// Embedders normally call this near frame slack or after an allocation burst before asking
    /// for Final Remark. It is not itself a stop-the-world pause and is not included in
    /// [`PauseStats`].
    pub fn wait_for_concurrent_marking(&self) {
        self.satb.wait_until_idle();
    }

    /// Performs the brief STW Final Remark, including SATB drain and ephemeron fixpoint.
    ///
    /// Sweep is intentionally deferred to [`GcHeap::sweep_major`]. The mutator may legally resume
    /// between remark and sweep because unreachable objects have no typed handle path back into
    /// the program: `Gc` handles are lifetime-branded, roots/weak tables have been updated, and
    /// ephemeron dead entries have been removed.
    ///
    /// Spec: SPEC.md §9 (brief final remark; ephemeron fixpoint) and ECMA-262 §24.3/§26.1/§26.2.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidConfiguration`] if no SATB cycle is active.
    pub fn finish_major_remark(&mut self) -> Result<MajorRemarkStats, GcError> {
        if !self.satb.is_active() {
            return Err(GcError::InvalidConfiguration(
                "no active major SATB cycle to finish",
            ));
        }
        let epoch = self.satb.current_epoch();
        let pause_start = Instant::now();
        // Steady-state zero-allocation remark: all scratch containers are reused across
        // cycles (capacity retained) so the STW window never touches the allocator.
        let mut scratch = std::mem::take(&mut self.remark_scratch);
        let (remaining, satb_entries) = self.satb.drain_remaining_for_remark();
        scratch.queue.extend(remaining);
        for ptr in satb_entries {
            if self.trusted.try_mark_gray(ptr, epoch) {
                scratch.queue.push_back(ptr);
            }
        }
        // Rescan every persistent root, named root, and FinalizationRegistry strong held value
        // during Final Remark so objects rooted or registered while SATB marking was active can
        // never remain White and be swept.
        {
            let registry = self.roots.lock();
            let Ok(registry) = registry else {
                self.remark_scratch = scratch;
                return Err(GcError::LockPoisoned);
            };
            registry.collect_live_ptrs(&mut scratch.roots);
        }
        for entry in self.named_roots.values() {
            scratch.roots.push(entry.ptr);
        }
        self.finalization.collect_held_roots(&mut scratch.roots);
        for ptr in scratch.roots.drain(..) {
            if self.trusted.try_mark_gray(ptr, epoch) {
                scratch.queue.push_back(ptr);
            }
        }
        let mut remark_traced =
            self.drain_mark_queue(&mut scratch.queue, epoch, &mut scratch.children);

        // Final Remark repairs insertion-edge mutations recorded by unforgeable barrier
        // transactions. `GcField` edge construction is capability-gated, raw compressed integers
        // are non-capabilities, and unsafe `Trace` implementations are forbidden from moving edge
        // slots outside those transactions. Only dirty owners need re-reading here; SATB pre-write
        // queues and allocation-edge capture cover deletion and initialization paths.
        // (`satb_mutated_owners` is a set; drain it through the scratch queue so the repair
        // works entirely within reused buffers.)
        for owner in std::mem::take(&mut self.satb_mutated_owners) {
            if self.trusted.get_cell(owner).is_none() {
                continue;
            }
            self.trace_children_into(owner, &mut scratch.children);
            for &child in &scratch.children {
                if self.trusted.try_mark_gray(child, epoch) {
                    scratch.repair_queue.push_back(child);
                }
            }
        }
        remark_traced +=
            self.drain_mark_queue(&mut scratch.repair_queue, epoch, &mut scratch.children);

        // Ephemeron iterative fixpoint: values become reachable exactly when their key is
        // already marked, and newly marked values may in turn be keys for later entries.
        // (Only allocates when an entry actually becomes newly reachable.)
        let mut ephemeron_values_marked = 0;
        loop {
            let newly = self.ephemerons.collect_newly_reachable_values(|ptr| {
                self.trusted.color_of(ptr, epoch) != MarkColor::White
            });
            if newly.is_empty() {
                break;
            }
            let mut fixpoint_queue = VecDeque::new();
            for value in newly {
                if self.trusted.try_mark_gray(value, epoch) {
                    fixpoint_queue.push_back(value);
                    ephemeron_values_marked += 1;
                }
            }
            if fixpoint_queue.is_empty() {
                break;
            }
            self.drain_mark_queue(&mut fixpoint_queue, epoch, &mut scratch.children);
        }

        // Single-pass white collection over the dense live list with direct mark-word
        // reads and inline pending-death stamping (no per-cell map re-probes and no
        // second lookup pass), keeping the STW remark proportional to live cells.
        // The dead buffer is recycled through the pending sweep (see `sweep_major`).
        scratch.dead.clear();
        let dead_len = {
            let dead = self.trusted.collect_white_into(epoch, &mut scratch.dead);
            dead.len()
        };
        let is_live = |ptr: CompressedPtr| {
            self.trusted.get_cell(ptr).is_some()
                && self.trusted.color_of(ptr, epoch) != MarkColor::White
        };
        let weak_refs_cleared = self.weak.clear_unmarked(is_live);
        let ephemeron_entries_cleared = self.ephemerons.sweep_dead_keys(is_live);
        let finalizations_queued = self.finalization.process_dead_targets(is_live);

        let stats = MajorRemarkStats {
            remark_traced,
            ephemeron_values_marked,
            weak_refs_cleared,
            ephemeron_entries_cleared,
            finalizations_queued,
            dead_objects_pending_sweep: dead_len,
            pause_ns: u64::try_from(pause_start.elapsed().as_nanos()).unwrap_or(u64::MAX),
        };
        // The dead buffer moves into the pending sweep and is recycled on sweep
        // completion; every other scratch buffer is restored with capacity intact.
        let dead_ptrs = std::mem::take(&mut scratch.dead);
        self.remark_scratch = scratch;
        self.pending_major_sweep = Some(PendingMajorSweep { dead_ptrs });
        self.satb.finish_cycle();
        self.pause_stats.record(pause_start.elapsed());
        Ok(stats)
    }

    /// Completes the non-STW lazy sweep after Final Remark, returning physical memory where possible.
    ///
    /// Spec: SPEC.md §9 (Immix reuse/evacuation and memory return via `madvise`) and §4
    /// (dead metadata remains out-of-cage in Trusted Space).
    ///
    /// # Errors
    /// Propagates cage decommit/commit errors and internal lock poisoning.
    pub fn sweep_major(&mut self) -> Result<MajorSweepStats, GcError> {
        self.flush_orphaned_dom_slots();
        let Some(mut pending) = self.pending_major_sweep.take() else {
            return Ok(MajorSweepStats::default());
        };
        // SATB marking is inactive between Final Remark and the next `begin_major_collection`;
        // deactivate the concurrent directory before sweeping so sweep and subsequent nursery
        // traffic avoid sharded directory lock churn.
        self.trusted.deactivate_directory();
        let start = Instant::now();
        let mut stats = MajorSweepStats::default();

        let mut first_destructor_panic: Option<Box<dyn Any + Send>> = None;
        for ptr in pending.dead_ptrs.drain(..) {
            let before = self.cage.committed_bytes();
            let (swept, destructor_panic) = self.sweep_dead_cell(ptr)?;
            if first_destructor_panic.is_none() {
                first_destructor_panic = destructor_panic;
            }
            if swept {
                stats.cells_swept += 1;
                if self.cage.committed_bytes() < before {
                    stats.large_object_bytes_released += before - self.cage.committed_bytes();
                }
            }
        }

        self.immix.begin_sweep();
        let live_records: Vec<CellRecord> = self.trusted.cells_iter().copied().collect();
        for record in live_records {
            if let CellRegion::Immix {
                block_id,
                start_line,
                line_count,
            } = record.region
            {
                self.immix
                    .mark_surviving_object(block_id, start_line, line_count);
            }
        }
        let (immix_stats, evacuation_candidates) = self.immix.finish_sweep(&mut self.cage)?;
        stats.immix = immix_stats;

        for block_id in evacuation_candidates
            .iter()
            .copied()
            .take(MAX_EVACUATED_BLOCKS_PER_SWEEP)
        {
            let evacuated = self.evacuate_immix_block(block_id)?;
            stats.evacuated_objects += evacuated;
            if evacuated > 0 {
                stats.evacuated_blocks += 1;
            }
        }

        stats.duration_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.major_collections = self.major_collections.saturating_add(1);
        // Recycle the dead-set buffer into the remark scratch so the next STW remark
        // reuses its capacity instead of reallocating (sweep itself is not a STW pause).
        self.remark_scratch.dead = std::mem::take(&mut pending.dead_ptrs);
        if let Some(payload) = first_destructor_panic {
            resume_unwind(payload);
        }
        Ok(stats)
    }

    /// Convenience full major collection: Initial Mark, cooperative concurrent drain wait,
    /// Final Remark, and lazy sweep.
    ///
    /// Latency-sensitive embedders should prefer the split phase APIs so mutator work resumes
    /// between remark and sweep.
    ///
    /// # Errors
    /// Propagates all collector phase errors.
    pub fn collect_major(&mut self) -> Result<(MajorRemarkStats, MajorSweepStats), GcError> {
        self.begin_major_collection()?;
        self.wait_for_concurrent_marking();
        let _ = self.process_main_thread_marking()?;
        let remark = self.finish_major_remark()?;
        let sweep = self.sweep_major()?;
        Ok((remark, sweep))
    }

    /// Runs one copying minor scavenge at an explicit safepoint.
    ///
    /// Spec: SPEC.md §9 (bump nursery, copying scavenger, forwarding, remembered sets).
    /// The collector performs discovery before moving so allocation failure aborts before any
    /// object bytes or Trusted Space records are relocated.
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
    pub fn collect_minor_with_stack_roots(
        &mut self,
        stack_roots: &mut [CompressedPtr],
    ) -> Result<MinorGcStats, GcError> {
        self.flush_orphaned_dom_slots();
        if self.pending_major_sweep.is_some() {
            self.sweep_major()?;
        }
        let stw_start = Instant::now();
        let pause_guard = self.satb.pause_guard();
        if self.satb.is_active() {
            self.drain_satb_nursery_before_minor();
        }
        let discovery = self.discover_minor_live_with_stack(stack_roots);
        let live_young = discovery.live_young;
        let old_owners_with_young_edges = discovery.old_owners_with_young_edges;
        let plans = self.prepare_minor_evacuation_plans(&live_young)?;
        let evacuation = match self.execute_minor_evacuation(plans) {
            Ok(evacuation) => evacuation,
            Err(err) => {
                self.nursery.reset_to_space_after_aborted_scavenge();
                return Err(err);
            }
        };
        let forwarding = evacuation.forwarding;
        let promoted = evacuation.promoted;
        if !forwarding.is_empty() {
            for slot in stack_roots.iter_mut() {
                if let Some(&moved) = forwarding.get(slot) {
                    *slot = moved;
                }
            }
        }
        let dead_young: Vec<CompressedPtr> = self
            .nursery
            .active_from_space_ptrs()
            .iter()
            .copied()
            .filter(|ptr| !live_young.contains_key(ptr))
            .collect();
        self.update_minor_object_pointers(&forwarding, &old_owners_with_young_edges);
        self.apply_forwarding_everywhere(&forwarding)?;
        let mut swept = 0usize;
        let mut first_destructor_panic: Option<Box<dyn Any + Send>> = None;
        for ptr in dead_young {
            let (cell_swept, destructor_panic) = self.sweep_dead_cell(ptr)?;
            if first_destructor_panic.is_none() {
                first_destructor_panic = destructor_panic;
            }
            if cell_swept {
                swept += 1;
            }
        }
        self.nursery.finish_scavenge(&mut self.cage, true)?;
        let remembered_count = self.rebuild_remembered_set(promoted);
        self.process_weakness_after_collection();
        let elapsed = stw_start.elapsed();
        self.pause_stats.record(elapsed);
        self.minor_collections = self.minor_collections.saturating_add(1);
        drop(pause_guard);
        if let Some(payload) = first_destructor_panic {
            resume_unwind(payload);
        }
        Ok(MinorGcStats {
            survivors_copied: evacuation.survivors,
            objects_promoted: evacuation.promoted_count,
            dead_objects_swept: swept,
            remembered_owners: remembered_count,
            duration_ns: u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
        })
    }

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
        self.flush_orphaned_dom_slots();
        if self.pending_major_sweep.is_some() {
            self.sweep_major()?;
        }
        let stw_start = Instant::now();
        let pause_guard = self.satb.pause_guard();

        // If a concurrent SATB major cycle is active, trace all pending SATB nursery worklists
        // (gray, !Sync mutator-gray, SATB pre-write buffer, and mutated nursery owners) BEFORE
        // minor GC sweeps dead nursery objects so no old-space targets reachable through dying
        // nursery holders are lost.
        if self.satb.is_active() {
            self.drain_satb_nursery_before_minor();
        }

        let discovery = self.discover_minor_live();
        let live_young = discovery.live_young;
        let old_owners_with_young_edges = discovery.old_owners_with_young_edges;
        let plans = self.prepare_minor_evacuation_plans(&live_young)?;

        let evacuation = match self.execute_minor_evacuation(plans) {
            Ok(evacuation) => evacuation,
            Err(err) => {
                self.nursery.reset_to_space_after_aborted_scavenge();
                return Err(err);
            }
        };
        let forwarding = evacuation.forwarding;
        let promoted = evacuation.promoted;
        let dead_young: Vec<CompressedPtr> = self
            .nursery
            .active_from_space_ptrs()
            .iter()
            .copied()
            .filter(|ptr| !live_young.contains_key(ptr))
            .collect();

        self.update_minor_object_pointers(&forwarding, &old_owners_with_young_edges);
        self.apply_forwarding_everywhere(&forwarding)?;

        let mut swept = 0usize;
        let mut first_destructor_panic: Option<Box<dyn Any + Send>> = None;
        for ptr in dead_young {
            let (cell_swept, destructor_panic) = self.sweep_dead_cell(ptr)?;
            if first_destructor_panic.is_none() {
                first_destructor_panic = destructor_panic;
            }
            if cell_swept {
                swept += 1;
            }
        }

        self.nursery.finish_scavenge(&mut self.cage, true)?;
        let remembered_count = self.rebuild_remembered_set(promoted);
        self.process_weakness_after_collection();

        let elapsed = stw_start.elapsed();
        self.pause_stats.record(elapsed);
        self.minor_collections = self.minor_collections.saturating_add(1);
        drop(pause_guard);
        if let Some(payload) = first_destructor_panic {
            resume_unwind(payload);
        }
        Ok(MinorGcStats {
            survivors_copied: evacuation.survivors,
            objects_promoted: evacuation.promoted_count,
            dead_objects_swept: swept,
            remembered_owners: remembered_count,
            duration_ns: u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
        })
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

    fn is_concurrent_trace_safe(&self, ptr: CompressedPtr) -> bool {
        self.trusted
            .get_cell(ptr)
            .and_then(|record| self.trusted.descriptor(record.descriptor_id))
            .is_some_and(|descriptor| descriptor.concurrent_trace_safe)
    }

    fn prepare_minor_evacuation_plans(
        &mut self,
        live_young: &BTreeMap<CompressedPtr, u8>,
    ) -> Result<Vec<YoungEvacuationPlan>, GcError> {
        let mut plans = Vec::with_capacity(live_young.len());
        let mut survivor_upper_bound = 0usize;
        for (&ptr, &age) in live_young {
            let Some(record) = self.trusted.get_cell(ptr).copied() else {
                continue;
            };
            let eff_align = record.align.max(CAGE_ALIGNMENT);
            let eff_size = record.size.max(CAGE_ALIGNMENT);
            survivor_upper_bound = survivor_upper_bound
                .saturating_add(eff_size)
                .saturating_add(eff_align.saturating_sub(1));
            plans.push(YoungEvacuationPlan {
                old_ptr: ptr,
                record,
                next_age: age.saturating_add(1),
                promote: age.saturating_add(1) >= self.nursery.tenure_age(),
                destination: None,
            });
        }

        // If even the alignment worst case does not fit in To-Space, promote survivors instead of
        // risking mid-copy evacuation failure. Semi-space capacity remains a hard reservation.
        if survivor_upper_bound > self.nursery.semi_space_capacity() {
            for plan in &mut plans {
                plan.promote = true;
            }
        }

        let immix_checkpoint = self.immix.checkpoint();
        for plan in &mut plans {
            if let Err(err) = self.preflight_minor_destination(plan) {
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
        Ok(plans)
    }

    fn preflight_minor_destination(
        &mut self,
        plan: &mut YoungEvacuationPlan,
    ) -> Result<(), GcError> {
        if plan.promote {
            let alloc = self.immix.alloc_small(
                &mut self.cage,
                plan.record.size,
                plan.record.align,
                None,
            )?;
            plan.destination = Some(EvacuationDestination {
                ptr: alloc.ptr,
                region: CellRegion::Immix {
                    block_id: alloc.block_id,
                    start_line: alloc.start_line,
                    line_count: alloc.line_count,
                },
            });
            return Ok(());
        }

        let Some(ptr) =
            self.nursery
                .try_alloc_survivor(&mut self.cage, plan.record.size, plan.record.align)?
        else {
            return Err(GcError::OutOfMemory {
                requested_bytes: plan.record.size,
            });
        };
        plan.destination = Some(EvacuationDestination {
            ptr,
            region: CellRegion::Nursery { age: plan.next_age },
        });
        Ok(())
    }

    fn execute_minor_evacuation(
        &mut self,
        plans: Vec<YoungEvacuationPlan>,
    ) -> Result<MinorEvacuationOutcome, GcError> {
        let mut forwarding = HashMap::with_capacity(plans.len());
        let mut promoted = Vec::new();
        let mut survivors = 0usize;
        let mut promoted_count = 0usize;
        let mut completed: Vec<(CompressedPtr, CompressedPtr, CellRegion)> = Vec::new();
        for plan in plans {
            let Some(destination) = plan.destination else {
                continue;
            };
            let step = (|| -> Result<(), GcError> {
                self.trusted
                    .validate_non_overlapping(destination.ptr, plan.record.size)?;
                self.cage
                    .relocate_bytes(plan.old_ptr, destination.ptr, plan.record.size)?;
                self.trusted
                    .relocate_cell(plan.old_ptr, destination.ptr, destination.region)?;
                Ok(())
            })();
            if let Err(err) = step {
                // Source bytes are never destroyed by copying. Roll back every completed Trusted
                // Space move in reverse order so all handles/roots still denote intact source cells.
                for (old_ptr, new_ptr, region) in completed.iter().rev().copied() {
                    if self
                        .trusted
                        .relocate_cell(new_ptr, old_ptr, region)
                        .is_err()
                    {
                        return Err(GcError::InvalidConfiguration(
                            "minor evacuation rollback failed after relocation error",
                        ));
                    }
                }
                return Err(err);
            }
            completed.push((plan.old_ptr, destination.ptr, destination.region));
            forwarding.insert(plan.old_ptr, destination.ptr);
            if matches!(destination.region, CellRegion::Immix { .. }) {
                promoted.push(destination.ptr);
                promoted_count += 1;
            } else {
                survivors += 1;
            }
        }
        Ok(MinorEvacuationOutcome {
            forwarding,
            promoted,
            survivors,
            promoted_count,
        })
    }

    /// Creates an offset-preserving cold heap snapshot.
    ///
    /// Spec: SPEC.md §9 (serializable heap snapshots) and §14 (fast Realm boot snapshots).
    ///
    /// # Errors
    /// Returns [`SnapshotError::UnknownType`] if a live cell type was not registered, or a cage
    /// read error if collector metadata and committed memory disagree.
    pub fn create_snapshot(
        &self,
        registry: &SnapshotTypeRegistry,
    ) -> Result<HeapSnapshot, SnapshotError> {
        if self.pending_major_sweep.is_some() {
            return Err(SnapshotError::HeapError(
                "cannot create snapshot while a major sweep is pending; call sweep_major() first"
                    .to_owned(),
            ));
        }
        let _pause_guard = self.satb.pause_guard();
        self.create_snapshot_inner(registry)
    }

    /// Restores an offset-preserving snapshot into a fresh heap.
    ///
    /// Raw compressed pointers are preserved exactly; no in-heap pointer fixup pass is needed.
    /// Types are validated against `registry` for concrete `TypeId`, size, and alignment.
    ///
    /// # Errors
    /// Returns [`SnapshotError`] for malformed layouts, unknown types, overlapping cells,
    /// unsupported regions, or cage commit/write failures.
    pub fn restore_snapshot(
        snapshot: &HeapSnapshot,
        registry: &SnapshotTypeRegistry,
    ) -> Result<(Self, RestoredRoots), SnapshotError> {
        let reserved = usize::try_from(snapshot.cage_size).map_err(|_| {
            SnapshotError::HeapError("snapshot cage size overflows usize".to_owned())
        })?;
        let nursery_size = usize::try_from(snapshot.nursery_semi_space_bytes).map_err(|_| {
            SnapshotError::HeapError("snapshot nursery size overflows usize".to_owned())
        })?;
        let tenure_age = u8::try_from(snapshot.tenure_age)
            .map_err(|_| SnapshotError::HeapError("invalid snapshot tenure age".to_owned()))?;
        let mut heap = Self::with_config(GcConfig {
            reserved_bytes: reserved,
            nursery_semi_space_bytes: nursery_size,
            tenure_age,
        })
        .map_err(|err| SnapshotError::HeapError(err.to_string()))?;

        let mut type_map = HashMap::new();
        for entry in &snapshot.types {
            let resolved = registry.resolve_and_register(entry, &mut heap.trusted)?;
            if type_map.insert(entry.id, resolved).is_some() {
                return Err(SnapshotError::HeapError(
                    "duplicate snapshot type descriptor id".to_owned(),
                ));
            }
        }

        Self::restore_snapshot_cells(&mut heap, snapshot, &type_map)?;
        Self::restore_ephemerons(&mut heap, snapshot)?;
        // Snapshot bytes do not carry collector-local remembered-set side metadata. Rebuild it
        // from authoritative restored object edges before any collection can run. This is also
        // validated again at minor safepoints by the complete old-owner scan.
        let restored_old_owners: Vec<CompressedPtr> = heap
            .trusted
            .cells_iter()
            .filter(|record| !matches!(record.region, CellRegion::Nursery { .. }))
            .map(|record| record.ptr)
            .collect();
        let _remembered = heap.rebuild_remembered_set(restored_old_owners);
        let restored = Self::restore_snapshot_roots(&mut heap, snapshot, &type_map)?;
        Ok((heap, restored))
    }

    fn restore_ephemerons(heap: &mut Self, snapshot: &HeapSnapshot) -> Result<(), SnapshotError> {
        let mut entries = Vec::with_capacity(snapshot.ephemerons.len());
        for entry in &snapshot.ephemerons {
            if heap.trusted.get_cell(entry.key).is_none()
                || heap.trusted.get_cell(entry.value).is_none()
            {
                return Err(SnapshotError::HeapError(
                    "ephemeron entry points outside the restored cells".to_owned(),
                ));
            }
            entries.push((entry.map_id, entry.key, entry.value));
        }
        heap.ephemerons
            .import_snapshot(snapshot.ephemeron_next_id, entries);
        Ok(())
    }

    fn restore_snapshot_cells(
        heap: &mut Self,
        snapshot: &HeapSnapshot,
        type_map: &HashMap<
            u32,
            (
                crate::trusted_space::TypeDescriptorId,
                TypeId,
                SnapshotInitFn,
            ),
        >,
    ) -> Result<(), SnapshotError> {
        Self::validate_snapshot_cell_layout(snapshot, type_map)?;
        let mut nursery_cells = Vec::new();
        let mut immix_cells = Vec::new();
        let mut large_cells = Vec::new();
        Self::partition_snapshot_cells(
            snapshot,
            &mut nursery_cells,
            &mut immix_cells,
            &mut large_cells,
        )?;
        Self::validate_snapshot_nursery_spaces(heap, &nursery_cells)?;

        for cell in nursery_cells
            .into_iter()
            .chain(immix_cells)
            .chain(large_cells)
        {
            Self::restore_snapshot_cell(heap, cell, type_map)?;
        }
        let records: Vec<CellRecord> = heap.trusted.cells_iter().copied().collect();
        for record in records {
            for child in heap.trace_children(record.ptr) {
                if heap.trusted.get_cell(child).is_none() {
                    return Err(SnapshotError::HeapError(format!(
                        "snapshot strong edge {:?} -> {:?} is not closed over live cells",
                        record.ptr, child
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_snapshot_cell_layout(
        snapshot: &HeapSnapshot,
        type_map: &HashMap<
            u32,
            (
                crate::trusted_space::TypeDescriptorId,
                TypeId,
                SnapshotInitFn,
            ),
        >,
    ) -> Result<(), SnapshotError> {
        let cage_limit = usize::try_from(snapshot.cage_size).map_err(|_| {
            SnapshotError::HeapError("snapshot cage size overflows usize".to_owned())
        })?;
        let mut ranges = Vec::with_capacity(snapshot.cells.len());
        for cell in &snapshot.cells {
            if !type_map.contains_key(&cell.type_id) {
                return Err(SnapshotError::HeapError(
                    "cell references unknown snapshot type".to_owned(),
                ));
            }
            let descriptor = snapshot
                .types
                .iter()
                .find(|entry| entry.id == cell.type_id)
                .ok_or(SnapshotError::Truncated)?;
            let object_size = descriptor.size;
            let Some(start) = cell.ptr.offset() else {
                return Err(SnapshotError::HeapError(
                    "null cell pointer in snapshot".to_owned(),
                ));
            };
            if !start.is_multiple_of(descriptor.align) {
                return Err(SnapshotError::HeapError(
                    "snapshot cell pointer violates type alignment".to_owned(),
                ));
            }
            let byte_len = match cell.region {
                SnapshotRegion::LargeObject { committed_len } => {
                    let committed = usize::try_from(committed_len).map_err(|_| {
                        SnapshotError::HeapError("large object length overflows usize".to_owned())
                    })?;
                    if committed < object_size {
                        return Err(SnapshotError::HeapError(
                            "large object committed length is smaller than its type".to_owned(),
                        ));
                    }
                    committed
                }
                SnapshotRegion::Nursery { .. } | SnapshotRegion::Immix { .. } => object_size,
            };
            let end = start
                .checked_add(byte_len)
                .ok_or(SnapshotError::Truncated)?;
            if start < GUARD_PREFIX_SIZE || end > cage_limit {
                return Err(SnapshotError::HeapError(
                    "snapshot cell range escapes the reserved cage".to_owned(),
                ));
            }
            ranges.push((start, end, cell.ptr));
        }
        ranges.sort_by_key(|(start, _, _)| *start);
        for pair in ranges.windows(2) {
            let [(_, previous_end, previous_ptr), (start, _, ptr)] = pair else {
                continue;
            };
            if start < previous_end {
                return Err(SnapshotError::HeapError(format!(
                    "snapshot cell {ptr:?} overlaps cell {previous_ptr:?}"
                )));
            }
        }
        Ok(())
    }

    fn partition_snapshot_cells<'a>(
        snapshot: &'a HeapSnapshot,
        nursery_cells: &mut Vec<&'a SnapshotCell>,
        immix_cells: &mut Vec<&'a SnapshotCell>,
        large_cells: &mut Vec<&'a SnapshotCell>,
    ) -> Result<(), SnapshotError> {
        let mut seen = HashSet::new();
        for cell in &snapshot.cells {
            if cell.ptr.is_null() || !seen.insert(cell.ptr) {
                return Err(SnapshotError::HeapError(
                    "duplicate or null cell pointer in snapshot".to_owned(),
                ));
            }
            match cell.region {
                SnapshotRegion::Nursery { .. } => nursery_cells.push(cell),
                SnapshotRegion::Immix { .. } => immix_cells.push(cell),
                SnapshotRegion::LargeObject { .. } => large_cells.push(cell),
            }
        }
        nursery_cells.sort_by_key(|cell| cell.ptr);
        immix_cells.sort_by_key(|cell| cell.ptr);
        large_cells.sort_by_key(|cell| std::cmp::Reverse(cell.ptr));
        Ok(())
    }

    fn validate_snapshot_nursery_spaces(
        heap: &mut Self,
        nursery_cells: &[&SnapshotCell],
    ) -> Result<(), SnapshotError> {
        let Some(first) = nursery_cells.first() else {
            return Ok(());
        };
        let first_in_initial = heap.nursery.in_initial_from_space(first.ptr);
        if !first_in_initial {
            heap.nursery.swap_empty_spaces_for_restore();
        }
        for cell in nursery_cells {
            if heap.nursery.in_initial_from_space(cell.ptr) != first_in_initial {
                return Err(SnapshotError::HeapError(
                    "snapshot nursery cells span both semi-spaces".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn restore_snapshot_cell(
        heap: &mut Self,
        cell: &SnapshotCell,
        type_map: &HashMap<
            u32,
            (
                crate::trusted_space::TypeDescriptorId,
                TypeId,
                SnapshotInitFn,
            ),
        >,
    ) -> Result<(), SnapshotError> {
        let &(descriptor_id, _type_id, init_fn) = type_map.get(&cell.type_id).ok_or_else(|| {
            SnapshotError::HeapError("cell references unknown snapshot type".to_owned())
        })?;
        let object_size = heap
            .trusted
            .descriptor(descriptor_id)
            .ok_or_else(|| SnapshotError::HeapError("restored type descriptor missing".to_owned()))?
            .size;
        let region = Self::restore_snapshot_cell_region(heap, cell, object_size)?;
        heap.trusted
            .validate_non_overlapping(cell.ptr, object_size)
            .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
        init_fn(&mut heap.cage, cell.ptr, &cell.bytes)?;
        heap.trusted
            .insert_cell(cell.ptr, descriptor_id, region, cell.dom_slot, None)
            .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
        heap.trusted.publish_cell(cell.ptr);
        Ok(())
    }

    fn restore_snapshot_cell_region(
        heap: &mut Self,
        cell: &SnapshotCell,
        object_size: usize,
    ) -> Result<CellRegion, SnapshotError> {
        match cell.region {
            SnapshotRegion::Nursery { age } => {
                heap.nursery
                    .restore_slot(&mut heap.cage, cell.ptr, object_size)
                    .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
                Ok(CellRegion::Nursery { age })
            }
            SnapshotRegion::Immix {
                start_line,
                line_count,
            } => {
                let offset = cell.ptr.offset().ok_or(SnapshotError::Truncated)?;
                let (block_id, actual_start, actual_count) = heap
                    .immix
                    .restore_block_slot(&mut heap.cage, offset, object_size)
                    .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
                if actual_start != start_line || actual_count != line_count {
                    return Err(SnapshotError::HeapError(
                        "snapshot Immix line metadata does not match object layout".to_owned(),
                    ));
                }
                Ok(CellRegion::Immix {
                    block_id,
                    start_line,
                    line_count,
                })
            }
            SnapshotRegion::LargeObject { committed_len } => {
                let offset = cell.ptr.offset().ok_or(SnapshotError::Truncated)?;
                let len = usize::try_from(committed_len).map_err(|_| {
                    SnapshotError::HeapError("large object length overflows usize".to_owned())
                })?;
                heap.immix
                    .restore_large_slot(&mut heap.cage, offset, len)
                    .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
                Ok(CellRegion::LargeObject {
                    start_offset: offset,
                    committed_len: len,
                })
            }
        }
    }

    fn restore_snapshot_roots(
        heap: &mut Self,
        snapshot: &HeapSnapshot,
        type_map: &HashMap<
            u32,
            (
                crate::trusted_space::TypeDescriptorId,
                TypeId,
                SnapshotInitFn,
            ),
        >,
    ) -> Result<RestoredRoots, SnapshotError> {
        let mut restored = RestoredRoots::new();
        for root in &snapshot.roots {
            let Some(&(descriptor_id, type_id, _init_fn)) = type_map.get(&root.type_id) else {
                return Err(SnapshotError::HeapError(
                    "root references unknown snapshot type".to_owned(),
                ));
            };
            let Some(record) = heap.trusted.get_cell(root.ptr) else {
                return Err(SnapshotError::HeapError(
                    "root references missing snapshot cell".to_owned(),
                ));
            };
            if record.descriptor_id != descriptor_id {
                return Err(SnapshotError::HeapError(
                    "root type does not match snapshot cell type".to_owned(),
                ));
            }
            let (root_id, root_generation) = {
                let mut registry_guard = heap
                    .roots
                    .lock()
                    .map_err(|_| SnapshotError::HeapError("root registry poisoned".to_owned()))?;
                registry_guard
                    .register_type_erased(root.ptr, type_id)
                    .map_err(|err| SnapshotError::HeapError(err.to_string()))?
            };
            if heap
                .named_roots
                .insert(
                    root.name.clone(),
                    NamedRootEntry {
                        ptr: root.ptr,
                        type_id,
                        root_id,
                        root_generation,
                    },
                )
                .is_some()
            {
                return Err(SnapshotError::HeapError(
                    "duplicate snapshot root name".to_owned(),
                ));
            }
            if restored
                .insert_unique(root.name.clone(), root.ptr, type_id)
                .is_err()
            {
                return Err(SnapshotError::HeapError(
                    "duplicate snapshot root name".to_owned(),
                ));
            }
        }
        Ok(restored)
    }

    /// Audits core heap invariants and returns every violation found.
    ///
    /// Checks cover cage bounds/commitment, region metadata consistency, absence of dangling
    /// strong traced edges, root/weak/ephemeron validity, Immix line coverage, inactive nursery
    /// contamination, and live DOM `NodeSlot` ownership.
    ///
    /// Spec: SPEC.md §5 (no reachable object freed; no in-cage external pointer forgery).
    ///
    /// # Errors
    /// Returns `Err(Vec<InvariantViolation>)` when one or more invariants fail.
    pub fn audit_invariants(&self) -> Result<(), Vec<InvariantViolation>> {
        let mut violations = Vec::new();
        let records: Vec<CellRecord> = self.trusted.cells_iter().copied().collect();
        for record in records {
            self.audit_cell_invariants(record, &mut violations);
        }
        if self.satb.trace_panic_count() != 0 {
            violations.push(InvariantViolation::new(
                "SATB worker observed a panicking Trace implementation",
            ));
        }
        self.audit_region_ownership_and_cell_overlap(&mut violations);
        self.audit_immix_block_metadata(&mut violations);
        self.audit_root_weak_and_ephemeron_references(&mut violations);

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }

    fn audit_cell_invariants(&self, record: CellRecord, violations: &mut Vec<InvariantViolation>) {
        let Some(offset) = record.ptr.offset() else {
            violations.push(InvariantViolation::new(format!(
                "cell {:?} is null",
                record.ptr
            )));
            return;
        };
        if !offset.is_multiple_of(record.align.clamp(CAGE_ALIGNMENT, MAX_OBJECT_ALIGN)) {
            violations.push(InvariantViolation::new(format!(
                "cell {:?} offset {offset:#x} violates alignment {}",
                record.ptr, record.align
            )));
        }
        if !self.cage.is_range_committed(offset, record.size.max(1)) {
            violations.push(InvariantViolation::new(format!(
                "cell {:?} range is not committed",
                record.ptr
            )));
        }
        if self.nursery.contains(record.ptr) && !self.nursery.in_from_space(record.ptr) {
            violations.push(InvariantViolation::new(format!(
                "live cell {:?} lies in inactive nursery semi-space",
                record.ptr
            )));
        }
        self.audit_cell_region(record, offset, violations);
        self.audit_cell_edges_and_dom_slot(record, violations);
    }

    fn audit_cell_region(
        &self,
        record: CellRecord,
        offset: usize,
        violations: &mut Vec<InvariantViolation>,
    ) {
        match record.region {
            CellRegion::Nursery { .. } => {
                if !self.nursery.in_from_space(record.ptr) {
                    violations.push(InvariantViolation::new(format!(
                        "nursery cell {:?} is outside active From-Space",
                        record.ptr
                    )));
                }
            }
            CellRegion::Immix {
                block_id,
                start_line,
                line_count,
            } => {
                let Some(block) = self.immix.block(block_id) else {
                    violations.push(InvariantViolation::new(format!(
                        "Immix cell {:?} references missing block {block_id}",
                        record.ptr
                    )));
                    return;
                };
                let rel = offset.saturating_sub(block.cage_offset);
                if offset < block.cage_offset
                    || rel / crate::immix::IMMIX_LINE_SIZE != usize::from(start_line)
                    || line_count == 0
                {
                    violations.push(InvariantViolation::new(format!(
                        "Immix cell {:?} line metadata does not match block offset",
                        record.ptr
                    )));
                }
                for line in
                    usize::from(start_line)..usize::from(start_line) + usize::from(line_count)
                {
                    if !crate::immix::BlockMeta::is_line_set(&block.line_occupied, line) {
                        violations.push(InvariantViolation::new(format!(
                            "Immix cell {:?} occupies unmarked line {line}",
                            record.ptr
                        )));
                    }
                }
            }
            CellRegion::LargeObject {
                start_offset,
                committed_len,
            } => {
                if start_offset != offset || committed_len < record.size {
                    violations.push(InvariantViolation::new(format!(
                        "large object {:?} region metadata mismatch",
                        record.ptr
                    )));
                }
            }
        }
    }

    fn audit_cell_edges_and_dom_slot(
        &self,
        record: CellRecord,
        violations: &mut Vec<InvariantViolation>,
    ) {
        if let Some(slot) = record.dom_slot
            && self.dom_slot_allocator.is_some()
            && !self.dom_slot_is_live(slot)
        {
            violations.push(InvariantViolation::new(format!(
                "live DOM cell {:?} owns dead NodeSlot {slot:?}",
                record.ptr
            )));
        }

        for child in self.trace_children(record.ptr) {
            if self.trusted.get_cell(child).is_none() {
                violations.push(InvariantViolation::new(format!(
                    "cell {:?} has dangling strong edge to {:?}",
                    record.ptr, child
                )));
            }
        }
    }

    fn audit_region_ownership_and_cell_overlap(&self, violations: &mut Vec<InvariantViolation>) {
        let mut previous_reservation_end = 0usize;
        for (start, end, kind) in self.cage.reservations_iter() {
            if start >= end {
                violations.push(InvariantViolation::new(
                    "cage ownership reservation has an empty or inverted extent",
                ));
            }
            if start < previous_reservation_end {
                violations.push(InvariantViolation::new(format!(
                    "cage ownership reservation [{start:#x}, {end:#x}) overlaps a prior reservation"
                )));
            }
            previous_reservation_end = previous_reservation_end.max(end);
            let _ = kind;
        }

        let mut extents = Vec::new();
        for record in self.trusted.cells_iter() {
            let Some(start) = record.ptr.offset() else {
                continue;
            };
            let Some(end) = start.checked_add(record.size.max(CAGE_ALIGNMENT)) else {
                violations.push(InvariantViolation::new(format!(
                    "cell {:?} extent overflows usize",
                    record.ptr
                )));
                continue;
            };
            let owner = self.cage.region_kind_at(start);
            let owner_valid = match record.region {
                CellRegion::Nursery { .. } => owner == Some(crate::cage::CageRegionKind::Nursery),
                CellRegion::Immix { .. } => owner == Some(crate::cage::CageRegionKind::ImmixBlock),
                CellRegion::LargeObject {
                    start_offset,
                    committed_len,
                } => {
                    owner == Some(crate::cage::CageRegionKind::LargeObject)
                        && start_offset == start
                        && end <= start_offset + committed_len
                }
            };
            if !owner_valid {
                violations.push(InvariantViolation::new(format!(
                    "cell {:?} is not covered by the authoritative owner for its region",
                    record.ptr
                )));
            }
            extents.push((start, end, record.ptr));
        }
        extents.sort_by_key(|(start, _, _)| *start);
        for pair in extents.windows(2) {
            let [(_, previous_end, previous_ptr), (start, end, ptr)] = pair else {
                continue;
            };
            if *start < *previous_end {
                violations.push(InvariantViolation::new(format!(
                    "live cell {ptr:?} at {start:#x}..{end:#x} overlaps live cell {previous_ptr:?}"
                )));
            }
        }
    }

    fn audit_immix_block_metadata(&self, violations: &mut Vec<InvariantViolation>) {
        for block in self.immix.blocks_iter() {
            if !block
                .cage_offset
                .is_multiple_of(crate::immix::IMMIX_BLOCK_SIZE)
            {
                violations.push(InvariantViolation::new(format!(
                    "Immix block {} has misaligned cage offset {:#x}",
                    block.block_id, block.cage_offset
                )));
            }
            if block.marked_line_count
                != crate::immix::BlockMeta::count_set_lines(&block.line_marks)
            {
                violations.push(InvariantViolation::new(format!(
                    "Immix block {} marked-line counter disagrees with bitmap",
                    block.block_id
                )));
            }
        }
    }

    fn audit_root_weak_and_ephemeron_references(&self, violations: &mut Vec<InvariantViolation>) {
        if let Ok(registry) = self.roots.lock() {
            let mut roots = Vec::new();
            registry.collect_live_ptrs(&mut roots);
            for ptr in roots {
                if self.trusted.get_cell(ptr).is_none() {
                    violations.push(InvariantViolation::new(format!(
                        "persistent root points to dead cell {ptr:?}"
                    )));
                }
            }
        } else {
            violations.push(InvariantViolation::new("root registry lock poisoned"));
        }

        for target in self.weak.live_targets() {
            if self.trusted.get_cell(target).is_none() {
                violations.push(InvariantViolation::new(format!(
                    "weak reference target {target:?} was not cleared after sweep"
                )));
            }
        }
        for (key, value) in self.ephemerons.entries_iter() {
            if self.trusted.get_cell(key).is_none() {
                violations.push(InvariantViolation::new(format!(
                    "ephemeron key {key:?} is dead"
                )));
            }
            if self.trusted.get_cell(value).is_none() {
                violations.push(InvariantViolation::new(format!(
                    "ephemeron value {value:?} is dead while key remains live"
                )));
            }
        }
    }

    fn create_snapshot_inner(
        &self,
        registry: &SnapshotTypeRegistry,
    ) -> Result<HeapSnapshot, SnapshotError> {
        let mut records: Vec<CellRecord> = self
            .trusted
            .cells_iter()
            .copied()
            .filter(|record| !self.trusted.is_pending_death(record.ptr))
            .collect();
        records.sort_by_key(|record| record.ptr);

        let mut types = Vec::<SnapshotTypeEntry>::new();
        let mut desc_to_snapshot = HashMap::new();
        let mut cells = Vec::with_capacity(records.len());
        for record in records {
            let descriptor = self
                .trusted
                .descriptor(record.descriptor_id)
                .ok_or_else(|| SnapshotError::HeapError("missing type descriptor".to_owned()))?;
            let type_name = registry
                .name_for_type_id(descriptor.type_id)
                .ok_or_else(|| SnapshotError::UnknownType(descriptor.type_name.to_owned()))?;
            let snapshot_type_id =
                if let Some(&existing) = desc_to_snapshot.get(&record.descriptor_id) {
                    existing
                } else {
                    let next_id = u32::try_from(types.len()).map_err(|_| {
                        SnapshotError::HeapError("snapshot type table exhausted".to_owned())
                    })?;
                    types.push(SnapshotTypeEntry {
                        id: next_id,
                        name: type_name.to_owned(),
                        size: descriptor.size,
                        align: descriptor.align,
                    });
                    desc_to_snapshot.insert(record.descriptor_id, next_id);
                    next_id
                };

            let region = match record.region {
                CellRegion::Nursery { age } => SnapshotRegion::Nursery { age },
                CellRegion::Immix {
                    start_line,
                    line_count,
                    ..
                } => SnapshotRegion::Immix {
                    start_line,
                    line_count,
                },
                CellRegion::LargeObject { committed_len, .. } => SnapshotRegion::LargeObject {
                    committed_len: committed_len as u64,
                },
            };
            let bytes = registry.encode_cell(descriptor.type_id, &self.cage, record.ptr)?;
            cells.push(SnapshotCell {
                ptr: record.ptr,
                type_id: snapshot_type_id,
                region,
                dom_slot: record.dom_slot,
                bytes,
            });
        }

        let roots = self.snapshot_named_roots(&desc_to_snapshot)?;

        let (ephemeron_next_id, exported) = self.ephemerons.export_snapshot();
        let ephemerons = exported
            .into_iter()
            .map(|(map_id, key, value)| crate::snapshot::SnapshotEphemeron { map_id, key, value })
            .collect();

        let mut snapshot = HeapSnapshot {
            version: 3,
            cage_size: self.cage.reserved_size() as u64,
            nursery_semi_space_bytes: self.nursery_semi_space_bytes as u64,
            tenure_age: u32::from(self.tenure_age),
            types,
            cells,
            roots,
            ephemeron_next_id,
            ephemerons,
            sha256: [0; 32],
        };
        snapshot.sha256 = snapshot.compute_digest();
        Ok(snapshot)
    }

    fn snapshot_named_roots(
        &self,
        desc_to_snapshot: &HashMap<TypeDescriptorId, u32>,
    ) -> Result<Vec<SnapshotRootEntry>, SnapshotError> {
        let mut roots = Vec::new();
        for (name, root) in &self.named_roots {
            let Some(record) = self.trusted.get_cell(root.ptr) else {
                return Err(SnapshotError::HeapError(
                    "named root points at missing cell".to_owned(),
                ));
            };
            let descriptor_matches = self
                .trusted
                .descriptor(record.descriptor_id)
                .is_some_and(|descriptor| descriptor.type_id == root.type_id);
            if !descriptor_matches {
                return Err(SnapshotError::HeapError(
                    "named root type identity does not match cell descriptor".to_owned(),
                ));
            }
            let Some(&type_id) = desc_to_snapshot.get(&record.descriptor_id) else {
                return Err(SnapshotError::HeapError(
                    "named root type missing from snapshot type table".to_owned(),
                ));
            };
            roots.push(SnapshotRootEntry {
                name: name.clone(),
                ptr: root.ptr,
                type_id,
            });
        }
        roots.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(roots)
    }

    fn allocate_sync<T: Trace + Sync + Send + 'static>(
        &mut self,
        value: T,
        sparse_block_offset: Option<usize>,
    ) -> Result<CompressedPtr, GcError> {
        if align_of::<T>() > MAX_OBJECT_ALIGN {
            return Err(GcError::UnsupportedAlignment {
                align: align_of::<T>(),
                max_align: MAX_OBJECT_ALIGN,
            });
        }
        let descriptor_id = self.trusted.register_sync_type::<T>()?;
        self.allocate_with_descriptor::<T>(value, descriptor_id, sparse_block_offset)
    }

    fn allocate_local<T: Trace + Send + 'static>(
        &mut self,
        value: T,
    ) -> Result<CompressedPtr, GcError> {
        if align_of::<T>() > MAX_OBJECT_ALIGN {
            return Err(GcError::UnsupportedAlignment {
                align: align_of::<T>(),
                max_align: MAX_OBJECT_ALIGN,
            });
        }
        let descriptor_id = self.trusted.register_local_type::<T>()?;
        self.allocate_with_descriptor::<T>(value, descriptor_id, None)
    }

    fn allocate_with_descriptor<T: Trace + 'static>(
        &mut self,
        value: T,
        descriptor_id: crate::trusted_space::TypeDescriptorId,
        sparse_block_offset: Option<usize>,
    ) -> Result<CompressedPtr, GcError> {
        let size = size_of::<T>();
        let align = align_of::<T>();
        let dom_slot = value.dom_node_slot();
        let active_epoch = self.satb.is_active().then(|| self.satb.current_epoch());

        let (ptr, region) = if let Some(block_offset) = sparse_block_offset {
            if size > IMMIX_MEDIUM_THRESHOLD {
                return Err(GcError::ObjectTooLarge { size });
            }
            let alloc =
                self.immix
                    .alloc_at_sparse_offset(&mut self.cage, block_offset, size, align)?;
            (
                alloc.ptr,
                CellRegion::Immix {
                    block_id: alloc.block_id,
                    start_line: alloc.start_line,
                    line_count: alloc.line_count,
                },
            )
        } else if size <= self.nursery.max_object_size() {
            match self.nursery.try_alloc(&mut self.cage, size, align)? {
                Some(ptr) => (ptr, CellRegion::Nursery { age: 0 }),
                None if size <= IMMIX_MEDIUM_THRESHOLD => {
                    let alloc = self.immix.alloc_small(&mut self.cage, size, align, None)?;
                    (
                        alloc.ptr,
                        CellRegion::Immix {
                            block_id: alloc.block_id,
                            start_line: alloc.start_line,
                            line_count: alloc.line_count,
                        },
                    )
                }
                None => {
                    let (ptr, start_offset, committed_len) =
                        self.immix.alloc_large(&mut self.cage, size, align)?;
                    (
                        ptr,
                        CellRegion::LargeObject {
                            start_offset,
                            committed_len,
                        },
                    )
                }
            }
        } else if size <= IMMIX_MEDIUM_THRESHOLD {
            let alloc = self.immix.alloc_small(&mut self.cage, size, align, None)?;
            (
                alloc.ptr,
                CellRegion::Immix {
                    block_id: alloc.block_id,
                    start_line: alloc.start_line,
                    line_count: alloc.line_count,
                },
            )
        } else {
            let (ptr, start_offset, committed_len) =
                self.immix.alloc_large(&mut self.cage, size, align)?;
            (
                ptr,
                CellRegion::LargeObject {
                    start_offset,
                    committed_len,
                },
            )
        };

        // Validate non-overlap and register metadata in Trusted Space BEFORE `ptr::write`
        // (`init_cell`) so an overlapping allocation can never overwrite an initialized live cell.
        // The cell is not yet published to the concurrent marker directory until initialization
        // and initial edge capture succeed.
        self.trusted
            .insert_cell(ptr, descriptor_id, region, dom_slot, active_epoch)?;
        if let Err(err) = self.cage.init_cell(ptr, value) {
            let _ = self.trusted.remove_cell(ptr);
            return Err(err.into());
        }
        self.record_allocation_edges(ptr, region);
        // The background marker may observe the object only after initialization, Trusted Space
        // registration, and initial edge capture have all completed. This closes the partial
        // write-before-registration publication window without imposing a marker pause per object.
        self.trusted.publish_cell(ptr);
        Ok(ptr)
    }

    fn record_allocation_edges(&mut self, owner: CompressedPtr, owner_region: CellRegion) {
        let satb_active = self.satb.is_active();
        let owner_is_old = !matches!(owner_region, CellRegion::Nursery { .. });
        if !satb_active && !owner_is_old {
            return;
        }
        let children = self.trace_children(owner);
        for child in children {
            if satb_active {
                // A newly black object may initially reference a white snapshot object; capture
                // that edge exactly as an insertion/write barrier would.
                self.satb.record_pre_write(child);
            }
            if owner_is_old && self.nursery.in_from_space(child) {
                self.nursery.remembered_mut().record_old_to_young(owner);
            }
        }
    }

    fn record_satb_pre_write(&mut self, old: CompressedPtr) {
        if self.satb.is_active() {
            self.satb.record_pre_write(old);
        }
    }

    fn record_generational_post_write(&mut self, owner: CompressedPtr, new: CompressedPtr) {
        if self.satb.is_active() {
            self.satb_mutated_owners.insert(owner);
        }
        let owner_is_old = self
            .trusted
            .get_cell(owner)
            .is_some_and(|record| !matches!(record.region, CellRegion::Nursery { .. }));
        if owner_is_old && self.nursery.in_from_space(new) {
            self.nursery.remembered_mut().record_old_to_young(owner);
        }
    }

    fn trace_record_children_into(&self, record: &CellRecord, out: &mut Vec<CompressedPtr>) {
        out.clear();
        let Some(descriptor) = self.trusted.descriptor(record.descriptor_id) else {
            return;
        };
        let mut tracer = Tracer::new(out);
        (descriptor.trace_fn)(&self.cage, record.ptr, &mut tracer);
    }

    fn trace_record_children_in_range(
        &self,
        record: &CellRecord,
        range: (u32, u32),
        out: &mut Vec<CompressedPtr>,
    ) {
        out.clear();
        let Some(descriptor) = self.trusted.descriptor(record.descriptor_id) else {
            return;
        };
        let mut tracer = Tracer::new_in_range(out, range.0, range.1);
        (descriptor.trace_fn)(&self.cage, record.ptr, &mut tracer);
    }

    fn cell_has_from_space_edge(&self, ptr: CompressedPtr) -> bool {
        let Some(record) = self.trusted.get_cell(ptr) else {
            return false;
        };
        let range = self.nursery.active_from_space_raw_range();
        let mut out = Vec::new();
        self.trace_record_children_in_range(record, range, &mut out);
        !out.is_empty()
    }

    fn trace_children_into(&self, ptr: CompressedPtr, out: &mut Vec<CompressedPtr>) {
        out.clear();
        let Some(record) = self.trusted.get_cell(ptr) else {
            return;
        };
        self.trace_record_children_into(record, out);
    }

    fn trace_children(&self, ptr: CompressedPtr) -> Vec<CompressedPtr> {
        let mut out = Vec::new();
        self.trace_children_into(ptr, &mut out);
        out
    }

    fn drain_mark_queue(
        &self,
        queue: &mut VecDeque<CompressedPtr>,
        epoch: u32,
        children: &mut Vec<CompressedPtr>,
    ) -> usize {
        let mut traced = 0;
        while let Some(ptr) = queue.pop_front() {
            if self.trusted.color_of(ptr, epoch) != MarkColor::Gray {
                continue;
            }
            self.trace_children_into(ptr, children);
            for &child in &*children {
                if self.trusted.try_mark_gray(child, epoch) {
                    queue.push_back(child);
                }
            }
            self.trusted.mark_black(ptr, epoch);
            traced += 1;
        }
        traced
    }

    /// Updates in-object pointers after a copying minor scavenge.
    ///
    /// Spec: SPEC.md §9 (generational forwarding updates).
    /// Only pre-scavenge old-space objects discovered with a From-Space edge and newly evacuated
    /// young survivors/promoted cells can contain a forwarded From-Space address.
    fn update_minor_object_pointers(
        &mut self,
        forwarding: &HashMap<CompressedPtr, CompressedPtr>,
        old_owners_with_young_edges: &[CompressedPtr],
    ) {
        if forwarding.is_empty() {
            return;
        }
        for &ptr in old_owners_with_young_edges
            .iter()
            .chain(forwarding.values())
        {
            let Some(record) = self.trusted.get_cell(ptr) else {
                continue;
            };
            let Some(update_fn) = self
                .trusted
                .descriptor(record.descriptor_id)
                .map(|descriptor| descriptor.update_fn)
            else {
                continue;
            };
            let mut updater = PointerUpdater::new(forwarding);
            update_fn(&mut self.cage, ptr, &mut updater);
        }
    }

    fn update_all_object_pointers(
        &mut self,
        forwarding: &HashMap<CompressedPtr, CompressedPtr>,
        skip: Option<&HashSet<CompressedPtr>>,
    ) {
        if forwarding.is_empty() {
            return;
        }
        let records: Vec<CellRecord> = self.trusted.cells_iter().copied().collect();
        for record in records {
            if skip.is_some_and(|set| set.contains(&record.ptr)) {
                continue;
            }
            let Some(update_fn) = self
                .trusted
                .descriptor(record.descriptor_id)
                .map(|descriptor| descriptor.update_fn)
            else {
                continue;
            };
            let mut updater = PointerUpdater::new(forwarding);
            update_fn(&mut self.cage, record.ptr, &mut updater);
        }
    }

    fn apply_forwarding_everywhere(
        &mut self,
        forwarding: &HashMap<CompressedPtr, CompressedPtr>,
    ) -> Result<(), GcError> {
        if forwarding.is_empty() {
            return Ok(());
        }
        {
            let mut registry = self.roots.lock().map_err(|_| GcError::LockPoisoned)?;
            registry.apply_forwarding(forwarding);
        }
        for entry in &mut self.named_roots.values_mut() {
            if let Some(&moved) = forwarding.get(&entry.ptr) {
                entry.ptr = moved;
            }
        }
        self.weak.apply_forwarding(forwarding);
        self.finalization.apply_forwarding(forwarding);
        self.ephemerons.apply_forwarding(forwarding);
        self.satb.apply_forwarding(forwarding);
        if !self.satb_mutated_owners.is_empty() {
            let mut forwarded_owners = BTreeSet::new();
            for owner in std::mem::take(&mut self.satb_mutated_owners) {
                let next = forwarding.get(&owner).copied().unwrap_or(owner);
                forwarded_owners.insert(next);
            }
            self.satb_mutated_owners = forwarded_owners;
        }
        self.nursery.remembered_mut().apply_forwarding(forwarding);
        Ok(())
    }

    /// Sweeps one dead cell with exactly-once destructor ownership.
    ///
    /// Trusted Space metadata is invalidated **before** user/payload destructor code runs. Thus
    /// even a panicking destructor cannot expose the dead object through weak handles, roots,
    /// remembered edges, or later compressed metadata validation. Cleanup of DOM slots and LOS
    /// ownership always runs before the captured panic is returned to the batch sweep driver.
    fn sweep_dead_cell(
        &mut self,
        ptr: CompressedPtr,
    ) -> Result<(bool, Option<Box<dyn Any + Send>>), GcError> {
        let Some(record) = self.trusted.get_cell(ptr).copied() else {
            return Ok((false, None));
        };
        let Some(drop_fn) = self
            .trusted
            .descriptor(record.descriptor_id)
            .map(|descriptor| descriptor.drop_fn)
        else {
            return Err(GcError::InvalidPointer(ptr));
        };

        // Re-read the embedded slot before the destructor so a barrier transaction that replaced
        // the cell does not free a slot another object now owns, or leak the slot it holds now.
        self.sync_dom_slot_ownership(ptr);
        let slot = self.trusted.get_cell(ptr).and_then(|cell| cell.dom_slot);

        // Invalidate object identity before destructor invocation. From this point onward the
        // object is dead even if the destructor panics; teardown will never run it again.
        if !matches!(record.region, CellRegion::Nursery { .. }) {
            self.nursery.remembered_mut().remove(ptr);
        }
        if !self.satb_mutated_owners.is_empty() {
            self.satb_mutated_owners.remove(&ptr);
        }
        let _removed = self.trusted.remove_cell(ptr);

        let destructor_panic = catch_unwind(AssertUnwindSafe(|| {
            drop_fn(&mut self.cage, ptr);
        }))
        .err();

        // DOM node slots belong to the object's logical destructor lifetime: release only after
        // destructor invocation, but regardless of whether that invocation panicked. A poisoned
        // allocator mutex still holds the free-list and must not abort reclamation.
        if let Some(slot) = slot {
            self.release_dom_slot_if_unowned(slot);
        }
        self.flush_orphaned_dom_slots();

        if let CellRegion::LargeObject {
            start_offset,
            committed_len,
        } = record.region
        {
            self.immix
                .release_large(&mut self.cage, start_offset, committed_len)?;
        }
        Ok((true, destructor_panic))
    }

    /// Spec: SPEC.md §9. The embedded [`NodeSlot`] is the ownership source of truth. When a
    /// barrier transaction replaces it, the previous slot is queued unless another live cell
    /// still records that exact index and generation.
    fn sync_dom_slot_ownership(&mut self, ptr: CompressedPtr) {
        let Some(record) = self.trusted.get_cell(ptr) else {
            return;
        };
        let recorded = record.dom_slot;
        let may_have_dom_slot = self
            .trusted
            .descriptor(record.descriptor_id)
            .is_some_and(|descriptor| descriptor.may_have_dom_slot);
        if !may_have_dom_slot && recorded.is_none() {
            return;
        }
        let Ok(current) = self.read_embedded_dom_slot(ptr) else {
            return;
        };
        if current == recorded {
            return;
        }
        self.trusted.set_dom_slot(ptr, current);
        let Some(previous) = recorded else {
            return;
        };
        let still_owned = self
            .trusted
            .cells_iter()
            .any(|cell| cell.dom_slot == Some(previous));
        if !still_owned {
            self.pending_dom_slots.push(previous);
        }
    }

    fn read_embedded_dom_slot(&self, ptr: CompressedPtr) -> Result<Option<NodeSlot>, GcError> {
        let Some(record) = self.trusted.get_cell(ptr) else {
            return Err(GcError::InvalidPointer(ptr));
        };
        let Some(descriptor) = self.trusted.descriptor(record.descriptor_id) else {
            return Err(GcError::InvalidPointer(ptr));
        };
        (descriptor.dom_slot_fn)(&self.cage, ptr)
    }

    fn dom_slot_is_live(&self, slot: NodeSlot) -> bool {
        let Some(allocator) = &self.dom_slot_allocator else {
            return false;
        };
        let guard = match allocator.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.is_live(slot)
    }

    fn release_dom_slot_if_unowned(&mut self, slot: NodeSlot) {
        if self
            .trusted
            .cells_iter()
            .any(|cell| cell.dom_slot == Some(slot))
        {
            return;
        }
        self.release_dom_slots_unconditionally(std::slice::from_ref(&slot));
    }

    fn release_dom_slots_unconditionally(&self, slots: &[NodeSlot]) {
        let Some(allocator) = &self.dom_slot_allocator else {
            return;
        };
        let mut guard = match allocator.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        release_unique_slots(&mut guard, slots);
    }

    fn drain_unowned_pending_slots(&mut self) -> Vec<NodeSlot> {
        let pending = std::mem::take(&mut self.pending_dom_slots);
        pending
            .into_iter()
            .filter(|slot| {
                !self
                    .trusted
                    .cells_iter()
                    .any(|cell| cell.dom_slot == Some(*slot))
            })
            .collect()
    }

    /// Returns queued slots to the `SoA` free-list. Blocks until the allocator lock is available.
    fn flush_orphaned_dom_slots(&mut self) {
        if self.pending_dom_slots.is_empty() || self.dom_slot_allocator.is_none() {
            return;
        }
        let releasable = self.drain_unowned_pending_slots();
        self.release_dom_slots_unconditionally(&releasable);
    }

    /// Like [`Self::flush_orphaned_dom_slots`], but leaves the queue intact when the embedder
    /// currently holds the allocator lock so a mutation epoch cannot deadlock against it.
    fn try_flush_orphaned_dom_slots(&mut self) {
        if self.pending_dom_slots.is_empty() {
            return;
        }
        let Some(allocator) = self.dom_slot_allocator.as_ref().map(Arc::clone) else {
            return;
        };
        let releasable = self.drain_unowned_pending_slots();
        if releasable.is_empty() {
            return;
        }
        match allocator.try_lock() {
            Ok(mut guard) => release_unique_slots(&mut guard, &releasable),
            Err(TryLockError::WouldBlock) => self.pending_dom_slots.extend(releasable),
            Err(TryLockError::Poisoned(poisoned)) => {
                release_unique_slots(&mut poisoned.into_inner(), &releasable);
            }
        }
    }

    fn discover_minor_live(&self) -> MinorDiscovery {
        self.discover_minor_live_with_stack(&[])
    }

    fn discover_minor_live_with_stack(&self, stack_roots: &[CompressedPtr]) -> MinorDiscovery {
        let mut discovery = MinorDiscovery::default();
        let mut owner_children = Vec::with_capacity(16);
        let mut young_stack = Vec::with_capacity(64);
        let mut young_children = Vec::with_capacity(16);
        let mut seeds = Vec::new();
        if let Ok(registry) = self.roots.lock() {
            registry.collect_live_ptrs(&mut seeds);
        }
        self.finalization.collect_held_roots(&mut seeds);
        for ptr in seeds {
            discovery.scan_root(ptr, self, &mut young_stack, &mut young_children);
        }
        // Host-driven in-eval safepoint: interpreter-stack capabilities are
        // live roots for this scavenge. They are not otherwise registered,
        // so each one seeds young-generation discovery exactly like a named
        // root. SPEC.md §9 (precise rooting at safepoints).
        for ptr in stack_roots.iter().copied() {
            discovery.scan_root(ptr, self, &mut young_stack, &mut young_children);
        }
        // Generational correctness must never depend on the mutator having perfectly intercepted
        // every interior write. Scan all old-space owners for nursery edges at the minor safepoint,
        // filtering directly in `Tracer` to From-Space compressed pointers so old->old edges never
        // touch the scratch vector.
        let from_range = self.nursery.active_from_space_raw_range();
        for record in self.trusted.cells_iter() {
            if matches!(record.region, CellRegion::Nursery { .. }) {
                continue;
            }
            self.trace_record_children_in_range(record, from_range, &mut owner_children);
            if !owner_children.is_empty() {
                for &child in &owner_children {
                    discovery.scan_young(child, self, &mut young_stack, &mut young_children);
                }
                discovery.old_owners_with_young_edges.push(record.ptr);
            }
        }

        loop {
            let mut added = Vec::new();
            for (key, value) in self.ephemerons.entries_iter() {
                let key_live = if self.nursery.in_from_space(key) {
                    discovery.live_young.contains_key(&key)
                } else {
                    self.trusted.get_cell(key).is_some()
                };
                if key_live
                    && self.nursery.in_from_space(value)
                    && !discovery.visited_young.contains(&value)
                {
                    added.push(value);
                }
            }
            if added.is_empty() {
                break;
            }
            for value in added {
                discovery.scan_young(value, self, &mut young_stack, &mut young_children);
            }
        }
        discovery
    }

    fn rebuild_remembered_set(&mut self, promoted_objects: Vec<CompressedPtr>) -> usize {
        let mut candidates: BTreeSet<CompressedPtr> = self.nursery.remembered().owners().collect();
        candidates.extend(promoted_objects);
        let mut owners = BTreeSet::new();
        let mut children = Vec::with_capacity(16);
        for owner in candidates {
            if self.trusted.get_cell(owner).is_none() {
                continue;
            }
            self.trace_children_into(owner, &mut children);
            if children
                .iter()
                .any(|&child| self.nursery.in_from_space(child))
            {
                owners.insert(owner);
            }
        }
        let count = owners.len();
        self.nursery.remembered_mut().replace_owners(owners);
        count
    }

    fn process_weakness_after_collection(&mut self) {
        let is_live = |ptr: CompressedPtr| self.trusted.get_cell(ptr).is_some();
        let _ = self.weak.clear_unmarked(is_live);
        let _ = self.ephemerons.sweep_dead_keys(is_live);
        let _ = self.finalization.process_dead_targets(is_live);
    }

    fn evacuate_immix_block(&mut self, block_id: u32) -> Result<usize, GcError> {
        let mut records: Vec<CellRecord> = self
            .trusted
            .cells_iter()
            .copied()
            .filter(|record| {
                matches!(
                    record.region,
                    CellRegion::Immix {
                        block_id: id,
                        ..
                    } if id == block_id
                )
            })
            .collect();
        records.sort_by_key(|record| record.ptr);
        if records.is_empty() {
            self.immix
                .release_evacuated_block(&mut self.cage, block_id)?;
            return Ok(0);
        }

        let immix_checkpoint = self.immix.checkpoint();
        let mut plans = Vec::with_capacity(records.len());
        for record in records {
            match self
                .immix
                .alloc_small(&mut self.cage, record.size, record.align, Some(block_id))
            {
                Ok(alloc) => plans.push((record, alloc)),
                Err(err) => {
                    if self
                        .immix
                        .rollback_to_checkpoint(&mut self.cage, immix_checkpoint)
                        .is_err()
                    {
                        return Err(GcError::InvalidConfiguration(
                            "immix evacuation allocation rollback failed",
                        ));
                    }
                    return Err(err);
                }
            }
        }

        let mut forwarding = HashMap::with_capacity(plans.len());
        let mut completed = Vec::new();
        for (record, alloc) in plans {
            let region = CellRegion::Immix {
                block_id: alloc.block_id,
                start_line: alloc.start_line,
                line_count: alloc.line_count,
            };
            let step = (|| -> Result<(), GcError> {
                self.trusted
                    .validate_non_overlapping(alloc.ptr, record.size)?;
                self.cage
                    .relocate_bytes(record.ptr, alloc.ptr, record.size)?;
                self.trusted.relocate_cell(record.ptr, alloc.ptr, region)?;
                Ok(())
            })();
            if let Err(err) = step {
                for (old_ptr, new_ptr, old_region) in completed.iter().rev().copied() {
                    if self
                        .trusted
                        .relocate_cell(new_ptr, old_ptr, old_region)
                        .is_err()
                    {
                        return Err(GcError::InvalidConfiguration(
                            "immix evacuation rollback failed after relocation error",
                        ));
                    }
                }
                return Err(err);
            }
            completed.push((record.ptr, alloc.ptr, record.region));
            forwarding.insert(record.ptr, alloc.ptr);
        }
        let count = forwarding.len();
        self.update_all_object_pointers(&forwarding, None);
        self.apply_forwarding_everywhere(&forwarding)?;
        self.immix
            .release_evacuated_block(&mut self.cage, block_id)?;
        Ok(count)
    }
}

#[derive(Debug)]
struct MinorEvacuationOutcome {
    forwarding: HashMap<CompressedPtr, CompressedPtr>,
    promoted: Vec<CompressedPtr>,
    survivors: usize,
    promoted_count: usize,
}

#[derive(Debug)]
struct EvacuationDestination {
    ptr: CompressedPtr,
    region: CellRegion,
}

#[derive(Debug)]
struct YoungEvacuationPlan {
    old_ptr: CompressedPtr,
    record: CellRecord,
    next_age: u8,
    promote: bool,
    destination: Option<EvacuationDestination>,
}

/// Mutation-epoch guard. Reclaims abandoned DOM slots and resumes the SATB worker on both
/// normal return and unwind, after the `GcScope` borrow has ended.
struct MutationEpoch<'a>(&'a mut GcHeap);

impl Drop for MutationEpoch<'_> {
    fn drop(&mut self) {
        self.0.try_flush_orphaned_dom_slots();
        self.0.satb.resume_worker_if_active();
    }
}

fn release_unique_slots(allocator: &mut SlotAllocator, slots: &[NodeSlot]) {
    let mut seen = HashSet::new();
    for &slot in slots {
        if seen.insert(slot) {
            let _released = allocator.release(slot);
        }
    }
}

impl Drop for GcHeap {
    fn drop(&mut self) {
        // Quiesce the marker before running type destructors so no shared object reference can
        // alias destructor-owned mutable/host state during heap teardown.
        self.satb.pause_worker();
        let ptrs: Vec<CompressedPtr> = self.trusted.cells_iter().map(|record| record.ptr).collect();
        for ptr in ptrs {
            self.sync_dom_slot_ownership(ptr);
        }
        self.flush_orphaned_dom_slots();
        let records: Vec<CellRecord> = self.trusted.cells_iter().copied().collect();
        let owned_slots: Vec<NodeSlot> = records
            .iter()
            .filter_map(|record| record.dom_slot)
            .collect();
        let mut first_destructor_panic: Option<Box<dyn Any + Send>> = None;
        // Invalidate every cell in Trusted Space before invoking any destructor so a panicking
        // destructor can never cause a second teardown attempt or expose dead GC metadata.
        self.trusted.clear_for_drop();
        for record in records {
            if let Some(descriptor) = self.trusted.descriptor(record.descriptor_id) {
                let panic = catch_unwind(AssertUnwindSafe(|| {
                    (descriptor.drop_fn)(&mut self.cage, record.ptr);
                }))
                .err();
                if first_destructor_panic.is_none() {
                    first_destructor_panic = panic;
                }
            }
        }
        // Every cell is gone, so each remaining embedded slot is unowned. Release after
        // destructors, including when a destructor panicked, and dedup slots shared by cells.
        self.release_dom_slots_unconditionally(&owned_slots);
        if let Some(payload) = first_destructor_panic {
            resume_unwind(payload);
        }
    }
}

#[derive(Debug, Default)]
struct MinorDiscovery {
    visited_young: HashSet<CompressedPtr>,
    live_young: BTreeMap<CompressedPtr, u8>,
    old_owners_with_young_edges: Vec<CompressedPtr>,
}

impl MinorDiscovery {
    /// Seeds a root edge. Old-space roots are not recursively scanned: old-to-young edges are
    /// discovered directly from old-space owners, which keeps minor collection generational
    /// instead of degenerating into a full-heap trace.
    fn scan_root(
        &mut self,
        ptr: CompressedPtr,
        heap: &GcHeap,
        stack: &mut Vec<CompressedPtr>,
        children: &mut Vec<CompressedPtr>,
    ) {
        if heap.nursery.in_from_space(ptr) {
            self.scan_young(ptr, heap, stack, children);
        }
    }

    fn scan_young(
        &mut self,
        seed: CompressedPtr,
        heap: &GcHeap,
        stack: &mut Vec<CompressedPtr>,
        children: &mut Vec<CompressedPtr>,
    ) {
        stack.clear();
        stack.push(seed);
        while let Some(ptr) = stack.pop() {
            if ptr.is_null() || !self.visited_young.insert(ptr) {
                continue;
            }
            let Some(record) = heap.trusted.get_cell(ptr).copied() else {
                continue;
            };
            if !heap.nursery.in_from_space(ptr) {
                continue;
            }
            if let CellRegion::Nursery { age } = record.region {
                self.live_young.insert(ptr, age);
            }
            heap.trace_record_children_into(&record, children);
            for &child in &*children {
                if heap.nursery.in_from_space(child) && !self.visited_young.contains(&child) {
                    stack.push(child);
                }
            }
        }
    }
}

/// Compile-time-branded mutator scope for one [`GcHeap`] epoch.
///
/// `'gc` is invariant. This is the precise-rooting mechanism specified in SPEC.md §9:
/// `Gc<'gc, T>` handles may be freely copied inside this epoch but cannot escape it.
pub struct GcScope<'gc> {
    heap: &'gc mut GcHeap,
    _brand: PhantomData<fn(&'gc ()) -> &'gc ()>,
}

impl<'gc> GcScope<'gc> {
    /// Whether the nursery has crossed its minor-collection trigger.
    ///
    /// Spec: SPEC.md §9 (host-driven safepoints). The interpreter polls this
    /// at loop backedges; a `true` value means the next safepoint should
    /// scavenge before further allocation.
    #[must_use]
    pub fn should_collect_minor(&self) -> bool {
        self.heap.should_collect_minor()
    }

    /// Host-driven minor safepoint with explicit interpreter-stack roots.
    ///
    /// Spec: SPEC.md §9 (precise rooting at safepoints). `stack_roots` holds
    /// every live interpreter-stack capability; the collector treats them as
    /// roots for young-generation discovery and rewrites them in place
    /// through evacuation forwarding, so the interpreter resumes with valid
    /// handles and cached value words refreshed by the caller.
    ///
    /// # Errors
    /// Propagates collection, commit, and synchronization errors.
    pub fn collect_minor_with_stack_roots(
        &mut self,
        stack_roots: &mut [CompressedPtr],
    ) -> Result<MinorGcStats, GcError> {
        self.heap.collect_minor_with_stack_roots(stack_roots)
    }

    /// Allocates a `Trace + Sync` object in the unified heap.
    ///
    /// Small objects use nursery bump allocation; medium objects use Immix; large objects use
    /// dedicated chunk-aligned LOS. During active SATB marking the object is allocated black.
    ///
    /// # Errors
    /// Propagates cage commitment, alignment, and memory-exhaustion errors.
    pub fn alloc<T: Trace + Sync + Send + 'static>(
        &mut self,
        value: T,
    ) -> Result<Gc<'gc, T>, GcError> {
        let ptr = self.heap.allocate_sync(value, None)?;
        Ok(Gc::from_compressed_verified(ptr))
    }

    /// Constructs and allocates a `Sync` object whose initial direct edges are minted inside an
    /// unforgeable collector transaction.
    ///
    /// # Errors
    /// Propagates allocation errors.
    pub fn alloc_with<T: Trace + Sync + Send + 'static>(
        &mut self,
        construct: impl FnOnce(&GcBarrierToken<'gc>) -> T,
    ) -> Result<Gc<'gc, T>, GcError> {
        let token = GcBarrierToken::new();
        self.alloc(construct(&token))
    }

    /// Constructs and allocates a thread-local object whose initial direct edges are minted
    /// inside an unforgeable collector transaction.
    ///
    /// # Errors
    /// Propagates allocation errors.
    pub fn alloc_local_with<T: Trace + Send + 'static>(
        &mut self,
        construct: impl FnOnce(&GcBarrierToken<'gc>) -> T,
    ) -> Result<Gc<'gc, T>, GcError> {
        let token = GcBarrierToken::new();
        self.alloc_local(construct(&token))
    }

    /// Allocates a thread-local (`!Sync`-capable) object in the unified heap.
    ///
    /// `!Sync` objects are traced only on the owning mutator thread, never by the concurrent
    /// SATB worker, preserving Rust's thread-safety rules.
    ///
    /// # Errors
    /// Propagates cage commitment, alignment, and memory-exhaustion errors.
    pub fn alloc_local<T: Trace + Send + 'static>(
        &mut self,
        value: T,
    ) -> Result<Gc<'gc, T>, GcError> {
        let ptr = self.heap.allocate_local(value)?;
        Ok(Gc::from_compressed_verified(ptr))
    }

    /// Allocates an old-space object in a dedicated Immix block committed at a sparse explicit
    /// cage offset (for example, the 8 GiB or 16 GiB boundary of the 32 GiB reservation).
    ///
    /// # Errors
    /// Returns an error if the sparse block is misaligned, out of range, unavailable, or the
    /// object exceeds Immix's medium-object threshold.
    pub fn alloc_at_sparse_offset<T: Trace + Sync + Send + 'static>(
        &mut self,
        block_cage_offset: usize,
        value: T,
    ) -> Result<Gc<'gc, T>, GcError> {
        let ptr = self.heap.allocate_sync(value, Some(block_cage_offset))?;
        Ok(Gc::from_compressed_verified(ptr))
    }

    /// Reads a live typed object.
    ///
    /// The returned borrow is tied to this immutable scope borrow, not to `'gc`; it therefore
    /// cannot be held across any allocation or collection safepoint requiring `&mut GcScope`.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] for invalid handles.
    #[inline]
    pub fn get<T: 'static>(&self, handle: Gc<'gc, T>) -> Result<&T, GcError> {
        let verified = self.heap.trusted.verify_live::<T>(handle.compressed())?;
        self.heap.cage.cell_ref(&verified).map_err(GcError::Cage)
    }

    /// Mutates object payload data inside a GC barrier transaction.
    ///
    /// All outgoing edges are captured before the closure receives `&mut T` (SATB pre-write),
    /// and the mutated edge set is scanned before the transaction returns (generational post-write).
    /// Unlike a bare `&mut T` escape, whole-object replacement cannot bypass either barrier.
    ///
    /// # Errors
    /// Propagates pointer/type validation errors.
    pub fn mutate_cell<T: 'static, R>(
        &mut self,
        handle: Gc<'gc, T>,
        f: impl FnOnce(&mut T, &GcBarrierToken<'gc>) -> R,
    ) -> Result<R, GcError> {
        let pause_guard = self.heap.satb.pause_guard();
        let owner_ptr = handle.compressed();
        let satb_active = self.heap.satb.is_active();
        if satb_active {
            let old_edges = self.heap.trace_children(owner_ptr);
            for old in old_edges {
                self.heap.record_satb_pre_write(old);
            }
        }
        let verified = self.heap.trusted.verify_live::<T>(owner_ptr)?;
        let owner_is_old = self
            .heap
            .trusted
            .get_cell(owner_ptr)
            .is_some_and(|record| !matches!(record.region, CellRegion::Nursery { .. }));
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let cell = match self.heap.cage.cell_mut(&verified).map_err(GcError::Cage) {
                Ok(cell) => cell,
                Err(err) => return Err(err),
            };
            let token = GcBarrierToken::new();
            Ok::<R, GcError>(f(cell, &token))
        }));
        // Even when the mutation closure panics, scan the possibly-partially-mutated edge set
        // before unwinding leaves the GC barrier transaction. Slot ownership is updated first so
        // a panicking trace cannot skip returning a replaced `NodeSlot`.
        self.heap.sync_dom_slot_ownership(owner_ptr);
        if satb_active {
            self.heap.satb_mutated_owners.insert(owner_ptr);
        }
        if owner_is_old
            && !self.heap.nursery.remembered().contains(owner_ptr)
            && self.heap.cell_has_from_space_edge(owner_ptr)
        {
            self.heap
                .nursery
                .remembered_mut()
                .record_old_to_young(owner_ptr);
        }
        drop(pause_guard);
        match outcome {
            Ok(result) => result,
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Mutates object payload data inside a GC barrier transaction that
    /// rewrites exactly one edge slot.
    ///
    /// `edge` selects the one [`GcField`] the closure may replace. The
    /// collector records that field's pre-image (SATB pre-write) before the
    /// closure runs and the value it holds afterwards (generational
    /// remembered-set update), both in O(1) instead of tracing every outgoing
    /// edge. This is the transaction form of [`GcScope::write_field`] and suits
    /// wide containers — array elements, dense property tables — where the
    /// whole-object scan would make a single store cost O(size).
    ///
    /// The closure must leave every other outgoing edge of `handle` untouched;
    /// use [`GcScope::mutate_cell`] when a transaction can rewrite an arbitrary
    /// edge set. `edge` may select a nested field that does not exist yet as
    /// long as it yields a null edge before the closure creates it.
    ///
    /// Spec: SPEC.md §5 (write barriers, safepoints, and cage safety).
    ///
    /// # Errors
    /// Propagates pointer/type validation errors.
    pub fn mutate_cell_field<T: 'static, V: ?Sized + 'static, R>(
        &mut self,
        handle: Gc<'gc, T>,
        edge: impl for<'a> Fn(&'a T) -> &'a GcField<V>,
        f: impl FnOnce(&mut T, &GcBarrierToken<'gc>) -> R,
    ) -> Result<R, GcError> {
        let pause_guard = self.heap.satb.pause_guard();
        let owner_ptr = handle.compressed();
        let verified = self.heap.trusted.verify_live::<T>(owner_ptr)?;
        if self.heap.satb.is_active() {
            let old_ptr = {
                let object = self.heap.cage.cell_ref(&verified).map_err(GcError::Cage)?;
                edge(object).raw()
            };
            self.heap.record_satb_pre_write(old_ptr);
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let cell = match self.heap.cage.cell_mut(&verified).map_err(GcError::Cage) {
                Ok(cell) => cell,
                Err(err) => return Err(err),
            };
            let token = GcBarrierToken::new();
            let value = f(cell, &token);
            // Read the edge back so a caller that declines to store a new value
            // still records the true post-image.
            Ok::<(R, CompressedPtr), GcError>((value, edge(cell).raw()))
        }));
        // Slot ownership is refreshed before the post-write so a panicking
        // closure cannot skip returning a replaced `NodeSlot`.
        self.heap.sync_dom_slot_ownership(owner_ptr);
        let new_ptr = match &outcome {
            Ok(Ok((_, ptr))) => *ptr,
            _ => CompressedPtr::NULL,
        };
        self.heap.record_generational_post_write(owner_ptr, new_ptr);
        drop(pause_guard);
        match outcome {
            Ok(Ok((value, _))) => Ok(value),
            Ok(Err(err)) => Err(err),
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Mutates non-edge payload of a cell without a write barrier.
    ///
    /// The closure runs without a [`GcBarrierToken`], so it cannot mint a new
    /// edge, and it must leave every [`GcField`] of `T` untouched — an edge
    /// write needs [`GcScope::mutate_cell`] or [`GcScope::mutate_cell_field`].
    /// Use this for plain data fields only (lengths, flags, indexes), where
    /// scanning the object graph would cost far more than the store.
    ///
    /// Spec: SPEC.md §5 (write barriers, safepoints, and cage safety).
    ///
    /// # Errors
    /// Propagates pointer/type validation errors.
    pub fn mutate_cell_payload<T: 'static, R>(
        &mut self,
        handle: Gc<'gc, T>,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, GcError> {
        // The background marker must not observe the payload while the
        // closure holds exclusive access, but no edge changes, so neither
        // barrier arm runs.
        let pause_guard = self.heap.satb.pause_guard();
        let verified = self.heap.trusted.verify_live::<T>(handle.compressed())?;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let cell = self.heap.cage.cell_mut(&verified).map_err(GcError::Cage)?;
            Ok::<R, GcError>(f(cell))
        }));
        drop(pause_guard);
        outcome.unwrap_or_else(|payload| resume_unwind(payload))
    }

    /// Resolves one GC field of an already-verified owner.
    ///
    /// The owner is not re-verified — the caller obtained it from
    /// [`GcScope::get`] — so only the field target is validated against Trusted
    /// Space. Use it to resolve several fields of one object without paying the
    /// owner's lookup per field.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] when the
    /// field target is not a live `V`.
    pub fn resolve_field<V: 'static>(
        &self,
        field: &GcField<V>,
    ) -> Result<Option<Gc<'gc, V>>, GcError> {
        let ptr = field.raw();
        if ptr.is_null() {
            return Ok(None);
        }
        self.heap.trusted.verify_live::<V>(ptr)?;
        Ok(Some(Gc::from_compressed_verified(ptr)))
    }

    /// Reads a GC reference field as a capability bounded to the current mutation epoch.
    ///
    /// Unlike raw compressed addresses, this validates the field target against Trusted Space
    /// and can only mint a handle while the owner object itself is live and well-typed.
    ///
    /// # Errors
    /// Returns owner/target pointer or type validation errors.
    pub fn read_field<O: 'static, V: 'static>(
        &self,
        owner: Gc<'gc, O>,
        selector: impl for<'a> Fn(&'a O) -> &'a GcField<V>,
    ) -> Result<Option<Gc<'gc, V>>, GcError> {
        let ptr = {
            let object = self.get(owner)?;
            selector(object).raw()
        };
        if ptr.is_null() {
            return Ok(None);
        }
        self.heap.trusted.verify_live::<V>(ptr)?;
        Ok(Some(Gc::from_compressed_verified(ptr)))
    }

    /// Writes a GC field through the automatic SATB pre-write and generational barrier.
    ///
    /// Spec: SPEC.md §9 (Automatic Write Barriers generated inside VM/WebIDL field mutators).
    /// The selector pattern avoids aliasing an object borrow across the mutator-scope mutation.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] if either handle is invalid.
    pub fn write_field<O: 'static, V: ?Sized + 'static>(
        &mut self,
        owner: Gc<'gc, O>,
        selector: impl for<'a> Fn(&'a O) -> &'a GcField<V>,
        new_val: Option<Gc<'gc, V>>,
    ) -> Result<(), GcError> {
        let new_ptr = new_val.map_or(CompressedPtr::NULL, Gc::compressed);
        let old_ptr = {
            let object = self.get(owner)?;
            selector(object).raw()
        };
        // Capture the SATB snapshot edge before making the new value visible.
        self.heap.record_satb_pre_write(old_ptr);
        let overwritten = {
            let object = self.get(owner)?;
            selector(object).swap_with_barrier(new_ptr)
        };
        debug_assert_eq!(overwritten, old_ptr);
        self.heap
            .record_generational_post_write(owner.compressed(), new_ptr);
        Ok(())
    }

    /// Creates a persistent cross-safepoint root for `handle`.
    ///
    /// # Errors
    /// Returns [`GcError::LockPoisoned`] or propagates root-table exhaustion.
    pub fn root<T: 'static>(&mut self, handle: Gc<'gc, T>) -> Result<Root<T>, GcError> {
        let ptr = handle.compressed();
        self.heap.trusted.verify_live::<T>(ptr)?;
        let (id, generation) = {
            let mut registry = self.heap.roots.lock().map_err(|_| GcError::LockPoisoned)?;
            registry.register::<T>(ptr)?
        };
        // Shade newly rooted objects during active SATB marking so they cannot remain White.
        self.heap.record_satb_pre_write(ptr);
        Ok(Root::new(id, generation, Arc::clone(&self.heap.roots)))
    }

    /// Re-enters a persistent root as a lifetime-branded handle for this mutation epoch.
    ///
    /// # Errors
    /// Returns [`GcError::ForeignRoot`], [`GcError::InvalidRoot`], or type/pointer errors.
    pub fn handle_from_root<T: 'static>(&self, root: &Root<T>) -> Result<Gc<'gc, T>, GcError> {
        if !root.belongs_to(&self.heap.roots) {
            return Err(GcError::ForeignRoot);
        }
        let ptr = root.compressed().ok_or(GcError::InvalidRoot)?;
        self.heap.trusted.verify_live::<T>(ptr)?;
        Ok(Gc::from_compressed_verified(ptr))
    }

    /// Re-enters a named persistent root without ever accepting a compressed address as a capability.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidRoot`] for unknown/stale names or type/pointer errors.
    pub fn handle_from_named_root<T: 'static>(&self, name: &str) -> Result<Gc<'gc, T>, GcError> {
        let entry = self
            .heap
            .named_roots
            .get(name)
            .copied()
            .ok_or(GcError::InvalidRoot)?;
        {
            let registry = self.heap.roots.lock().map_err(|_| GcError::LockPoisoned)?;
            let current = registry
                .lookup_raw(entry.root_id, entry.root_generation)
                .ok_or(GcError::InvalidRoot)?;
            if current != entry.ptr {
                return Err(GcError::InvalidRoot);
            }
        }
        self.heap.trusted.verify_live::<T>(entry.ptr)?;
        Ok(Gc::from_compressed_verified(entry.ptr))
    }

    /// Creates a weak reference that does not keep its target alive.
    /// # Errors
    /// Returns [`GcError::InvalidConfiguration`] if the weak-reference table is exhausted.
    pub fn weak<T: 'static>(&mut self, handle: Gc<'gc, T>) -> Result<WeakRef<T>, GcError> {
        self.heap.weak.create::<T>(handle.compressed())
    }

    /// Attempts to dereference/resurrect a weak target inside the current epoch.
    ///
    /// During active SATB marking a successful dereference fires the weak read barrier so the
    /// target cannot be swept underneath the returned handle.
    ///
    /// # Errors
    /// Returns type/pointer validation errors other than ordinary death of the referent.
    pub fn upgrade_weak<T: 'static>(
        &mut self,
        weak: &WeakRef<T>,
    ) -> Result<Option<Gc<'gc, T>>, GcError> {
        let Some(ptr) = self.heap.weak.deref(weak) else {
            return Ok(None);
        };
        match self.heap.trusted.verify_live::<T>(ptr) {
            Ok(_) => {
                if self.heap.satb.is_active() {
                    self.heap.satb.record_weak_resurrection(ptr);
                }
                Ok(Some(Gc::from_compressed_verified(ptr)))
            }
            Err(GcError::InvalidPointer(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Creates an empty ephemeron `WeakMap` table.
    pub fn create_ephemeron_map(&mut self) -> EphemeronMapId {
        self.heap.ephemerons.create_map()
    }

    /// Inserts or replaces an ephemeron `(key -> value)` edge.
    pub fn ephemeron_set(&mut self, map: EphemeronMapId, key: Gc<'gc, ()>, value: Gc<'gc, ()>) {
        if let Some(old_val) = self
            .heap
            .ephemerons
            .set(map, key.compressed(), value.compressed())
        {
            self.heap.record_satb_pre_write(old_val);
        }
    }

    /// Recovers a typed handle from a type-erased live cell.
    ///
    /// Ephemeron values are stored as `Gc<'gc, ()>`. Callers that allocated the cell as `T`
    /// use this after [`Self::ephemeron_get`].
    ///
    /// # Errors
    /// The pointer is not a live cell of type `T`.
    pub fn cast<T: 'static>(&self, handle: Gc<'gc, ()>) -> Result<Gc<'gc, T>, GcError> {
        self.heap.trusted.verify_live::<T>(handle.compressed())?;
        Ok(Gc::from_compressed_verified(handle.compressed()))
    }

    /// Reads an ephemeron value if both entry and value remain live.
    ///
    /// During active SATB marking, returning an ephemeron value triggers the SATB read/shade
    /// barrier so a White value cannot be swept if the ephemeron entry is subsequently deleted.
    pub fn ephemeron_get(&mut self, map: EphemeronMapId, key: Gc<'gc, ()>) -> Option<Gc<'gc, ()>> {
        let ptr = self.heap.ephemerons.get(map, key.compressed())?;
        self.heap.trusted.verify_any_live(ptr).ok()?;
        if self.heap.satb.is_active() {
            self.heap.satb.record_weak_resurrection(ptr);
        }
        Some(Gc::from_compressed_verified(ptr))
    }

    /// Deletes an ephemeron entry. Returns `true` when present.
    pub fn ephemeron_delete(&mut self, map: EphemeronMapId, key: Gc<'gc, ()>) -> bool {
        if let Some(old_val) = self.heap.ephemerons.delete(map, key.compressed()) {
            self.heap.record_satb_pre_write(old_val);
            true
        } else {
            false
        }
    }

    /// Creates a `FinalizationRegistry` identity.
    pub fn create_finalization_registry(&mut self) -> FinalizationRegistryId {
        self.heap.finalization.create_registry()
    }

    /// Registers a target for finalization without keeping the target alive.
    ///
    /// `held_gc` is strong (as required for held values), while `target` remains weak.
    pub fn finalization_register(
        &mut self,
        registry: FinalizationRegistryId,
        target: Gc<'gc, ()>,
        held_value: u64,
        held_gc: Option<Gc<'gc, ()>>,
        unregister_token: Option<u64>,
    ) {
        let held_ptr = held_gc.map(Gc::compressed);
        if let Some(ptr) = held_ptr {
            // Strong held values must be shaded immediately when registered during active SATB.
            self.heap.record_satb_pre_write(ptr);
        }
        self.heap.finalization.register(
            registry,
            target.compressed(),
            held_value,
            held_ptr,
            unregister_token,
        );
    }

    /// Unregisters all entries matching `unregister_token`; returns the number removed.
    pub fn finalization_unregister(
        &mut self,
        registry: FinalizationRegistryId,
        unregister_token: u64,
    ) -> usize {
        self.heap
            .finalization
            .unregister(registry, unregister_token)
    }

    /// Inserts an out-of-cage resource. See [`GcHeap::insert_external`].
    ///
    /// # Errors
    /// Returns [`GcError::External`] when table capacity is exhausted.
    pub fn insert_external<T: Send + 'static>(
        &mut self,
        tag: ExternalTypeTag,
        value: T,
    ) -> Result<ExternalHandle, GcError> {
        self.heap.insert_external(tag, value)
    }

    /// Resolves an external handle. See [`GcHeap::external`].
    ///
    /// # Errors
    /// Returns [`GcError::External`] for stale, forged, or type-confused handles.
    pub fn external<T: 'static>(
        &self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<&T, GcError> {
        self.heap.external(handle, tag)
    }

    /// Resolves an external handle mutably. See [`GcHeap::external_mut`].
    ///
    /// # Errors
    /// Returns [`GcError::External`] for stale, forged, or type-confused handles.
    pub fn external_mut<T: 'static>(
        &mut self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<&mut T, GcError> {
        self.heap.external_mut(handle, tag)
    }

    /// Removes an external resource. See [`GcHeap::remove_external`].
    ///
    /// # Errors
    /// Returns [`GcError::External`] if the handle or type is invalid.
    pub fn remove_external<T: Send + 'static>(
        &mut self,
        handle: ExternalHandle,
        tag: ExternalTypeTag,
    ) -> Result<T, GcError> {
        self.heap.remove_external(handle, tag)
    }

    /// Mints a handle only after Trusted Space has validated `ptr` as a live `T`.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidPointer`] or [`GcError::TypeMismatch`] for a stale or forged address.
    pub fn handle_from_live<T: 'static>(&self, ptr: CompressedPtr) -> Result<Gc<'gc, T>, GcError> {
        let _verified = self.heap.trusted.verify_live::<T>(ptr)?;
        Ok(Gc::from_compressed_verified(ptr))
    }
}

impl fmt::Debug for GcScope<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcScope").finish_non_exhaustive()
    }
}
