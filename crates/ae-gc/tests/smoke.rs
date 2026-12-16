#![allow(unsafe_code)]

use std::cell::RefCell;
use std::error::Error;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ae_base::SlotAllocator;
use ae_gc::cage::{CAGE_CHUNK_SIZE, CAGE_SIZE, CompressedPtr};
use ae_gc::{
    DomNodeCell, ExternalTypeTag, Gc, GcBarrierToken, GcConfig, GcError, GcField, GcHeap,
    InvariantViolation, PointerUpdater, SnapshotError, SnapshotTypeRegistry, Trace, Tracer,
};

const EIGHT_GIB: usize = 8 * 1024 * 1024 * 1024;
const SIXTEEN_GIB: usize = 16 * 1024 * 1024 * 1024;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug)]
struct Node {
    child: GcField<Node>,
    value: AtomicU64,
}

impl Node {
    fn new(value: u64) -> Self {
        Self {
            child: GcField::null(),
            value: AtomicU64::new(value),
        }
    }

    fn with_child<'gc>(
        value: u64,
        child: Option<Gc<'gc, Node>>,
        edges: &GcBarrierToken<'gc>,
    ) -> Self {
        Self {
            child: edges.field_option(child),
            value: AtomicU64::new(value),
        }
    }
}

// SAFETY: test type traces exactly its only GcField edge.
unsafe impl Trace for Node {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.child);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.child);
    }
}

#[derive(Debug)]
struct LocalNode {
    child: GcField<LocalNode>,
    value: RefCell<u64>,
}

impl LocalNode {
    fn with_child<'gc>(
        value: u64,
        child: Option<Gc<'gc, LocalNode>>,
        edges: &GcBarrierToken<'gc>,
    ) -> Self {
        Self {
            child: edges.field_option(child),
            value: RefCell::new(value),
        }
    }
}

// SAFETY: test type traces exactly its only GcField edge.
unsafe impl Trace for LocalNode {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.child);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.child);
    }
}

#[derive(Debug)]
struct MediumNode {
    padding: [u64; 639],
    child: GcField<Node>,
}

impl MediumNode {
    fn new(fill: u64) -> Self {
        Self {
            padding: [fill; 639],
            child: GcField::null(),
        }
    }

    fn with_child<'gc>(fill: u64, child: Gc<'gc, Node>, edges: &GcBarrierToken<'gc>) -> Self {
        Self {
            padding: [fill; 639],
            child: edges.field(child),
        }
    }
}

// SAFETY: test type traces exactly its only GcField edge; padding has no references.
unsafe impl Trace for MediumNode {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.child);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.child);
    }
}

#[derive(Debug)]
struct LargeObject {
    data: [u64; 2048],
}

impl LargeObject {
    fn new(fill: u64) -> Self {
        Self { data: [fill; 2048] }
    }
}

// SAFETY: test type has no GC references.
unsafe impl Trace for LargeObject {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
}

struct DropCounter {
    drops: Arc<AtomicU64>,
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::AcqRel);
    }
}

// SAFETY: host-owned Arc counter is not a GC object edge.
unsafe impl Trace for DropCounter {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
}

struct PanicDropCounter {
    drops: Arc<AtomicU64>,
}

#[allow(clippy::panic)]
impl Drop for PanicDropCounter {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::AcqRel);
        panic!("intentional destructor panic for exactly-once regression");
    }
}

// SAFETY: host-owned Arc counter is not a GC object edge.
unsafe impl Trace for PanicDropCounter {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
}

#[derive(Debug)]
struct HugeObject {
    data: [u64; 6144],
}

impl HugeObject {
    #[allow(clippy::large_stack_arrays)]
    fn new(fill: u64) -> Self {
        Self { data: [fill; 6144] }
    }
}

// SAFETY: test type has no GC references.
unsafe impl Trace for HugeObject {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
}

#[repr(C)]
#[derive(Debug)]
struct SnapshotPod {
    alpha: u64,
    beta: u32,
    gamma: u32,
}

// SAFETY: test type has no GC references.
unsafe impl Trace for SnapshotPod {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
}

impl ae_gc::snapshot::SnapshotCodec for SnapshotPod {
    fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&self.alpha.to_le_bytes());
        out.extend_from_slice(&self.beta.to_le_bytes());
        out.extend_from_slice(&self.gamma.to_le_bytes());
        Ok(out)
    }

    fn decode_snapshot(bytes: &[u8]) -> Result<Self, SnapshotError> {
        if bytes.len() != 16 {
            return Err(SnapshotError::CodecError(
                "SnapshotPod payload must be exactly 16 bytes".to_owned(),
            ));
        }
        let alpha = u64::from_le_bytes(
            bytes[0..8]
                .try_into()
                .map_err(|_| SnapshotError::CodecError("invalid alpha".to_owned()))?,
        );
        let beta = u32::from_le_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| SnapshotError::CodecError("invalid beta".to_owned()))?,
        );
        let gamma = u32::from_le_bytes(
            bytes[12..16]
                .try_into()
                .map_err(|_| SnapshotError::CodecError("invalid gamma".to_owned()))?,
        );
        Ok(Self { alpha, beta, gamma })
    }
}

#[derive(Debug)]
struct SnapshotGcFieldOwner {
    child: GcField<SnapshotPod>,
    _padding: [u64; 520],
}

// SAFETY: owner traces and updates exactly its one inline GcField edge; padding is scalar.
unsafe impl Trace for SnapshotGcFieldOwner {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.child);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.child);
    }
}

impl ae_gc::snapshot::SnapshotCodec for SnapshotGcFieldOwner {
    fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
        Ok(self.child.raw().raw().to_le_bytes().to_vec())
    }

    fn decode_snapshot(_bytes: &[u8]) -> Result<Self, SnapshotError> {
        Err(SnapshotError::CodecError(
            "SnapshotGcFieldOwner requires snapshot edge decoding".to_owned(),
        ))
    }

    fn decode_snapshot_with_edges(
        bytes: &[u8],
        edges: &ae_gc::SnapshotEdgeBuilder,
    ) -> Result<Self, SnapshotError> {
        if bytes.len() != 4 {
            return Err(SnapshotError::CodecError(
                "SnapshotGcFieldOwner edge payload must be four bytes".to_owned(),
            ));
        }
        let raw = u32::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| SnapshotError::CodecError("invalid edge bytes".to_owned()))?,
        );
        Ok(Self {
            child: edges.field(CompressedPtr::from_raw(raw)),
            _padding: [0; 520],
        })
    }
}

#[derive(Debug)]
struct SnapshotCycleNode {
    next: GcField<SnapshotCycleNode>,
    _padding: [u64; 520],
}

// SAFETY: cycle node traces and updates exactly its one recursive edge; padding is scalar.
unsafe impl Trace for SnapshotCycleNode {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.next);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.next);
    }
}

impl ae_gc::snapshot::SnapshotCodec for SnapshotCycleNode {
    fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
        Ok(self.next.raw().raw().to_le_bytes().to_vec())
    }

    fn decode_snapshot(_bytes: &[u8]) -> Result<Self, SnapshotError> {
        Err(SnapshotError::CodecError(
            "SnapshotCycleNode requires snapshot edge decoding".to_owned(),
        ))
    }

    fn decode_snapshot_with_edges(
        bytes: &[u8],
        edges: &ae_gc::SnapshotEdgeBuilder,
    ) -> Result<Self, SnapshotError> {
        if bytes.len() != 4 {
            return Err(SnapshotError::CodecError(
                "SnapshotCycleNode edge payload must be four bytes".to_owned(),
            ));
        }
        let raw = u32::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| SnapshotError::CodecError("invalid cycle edge bytes".to_owned()))?,
        );
        Ok(Self {
            next: edges.field(CompressedPtr::from_raw(raw)),
            _padding: [0; 520],
        })
    }
}

#[derive(Debug)]
struct InteriorMutexOwner {
    edge: Mutex<GcField<Node>>,
    _padding: [u64; 520],
}

fn lock_test_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl InteriorMutexOwner {
    fn new() -> Self {
        Self {
            edge: Mutex::new(GcField::null()),
            _padding: [0; 520],
        }
    }

    fn with_child<'gc>(child: Gc<'gc, Node>, edges: &GcBarrierToken<'gc>) -> Self {
        Self {
            edge: Mutex::new(edges.field(child)),
            _padding: [0; 520],
        }
    }

    fn take_edge_without_barrier(&self) -> GcField<Node> {
        std::mem::replace(&mut *lock_test_mutex(&self.edge), GcField::null())
    }

    fn install_existing_edge_without_barrier(&self, edge: GcField<Node>) {
        *lock_test_mutex(&self.edge) = edge;
    }
}

// SAFETY: traces/updates exactly the single inline GcField inside the Mutex. The GC additionally
// revalidates all old-owner edges at safepoints, so interior mutation cannot bypass reachability.
unsafe impl Trace for InteriorMutexOwner {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        let guard = lock_test_mutex(&self.edge);
        tracer.mark_field(&guard);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        let mut guard = lock_test_mutex(&self.edge);
        updater.update_field(&mut guard);
    }
}

fn test_heap() -> Result<GcHeap, GcError> {
    GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * 1024 * 1024,
        nursery_semi_space_bytes: 1024 * 1024,
        tenure_age: 2,
    })
}

fn audit(heap: &GcHeap) -> Result<(), InvariantViolation> {
    heap.audit_invariants()
        .map_err(|violations| InvariantViolation::new(format!("audit violations: {violations:?}")))
}

#[test]
fn cage_reserves_32gib_and_allocates_sparse_8_and_16gib_blocks() -> TestResult {
    let mut heap = GcHeap::new()?;
    assert_eq!(heap.stats().reserved_bytes, CAGE_SIZE);

    let offsets = heap.mutate(|mut scope| -> Result<Vec<usize>, GcError> {
        let at_eight = scope.alloc_at_sparse_offset(EIGHT_GIB, Node::new(8))?;
        let at_sixteen = scope.alloc_at_sparse_offset(SIXTEEN_GIB, Node::new(16))?;
        let eight_offset = at_eight
            .compressed()
            .offset()
            .ok_or(GcError::InvalidConfiguration("null sparse object"))?;
        let sixteen_offset = at_sixteen
            .compressed()
            .offset()
            .ok_or(GcError::InvalidConfiguration("null sparse object"))?;
        Ok(vec![eight_offset, sixteen_offset])
    })?;

    assert_eq!(offsets.len(), 2);
    assert!(offsets[0] >= EIGHT_GIB && offsets[0] < EIGHT_GIB + CAGE_CHUNK_SIZE);
    assert!(offsets[1] >= SIXTEEN_GIB && offsets[1] < SIXTEEN_GIB + CAGE_CHUNK_SIZE);
    assert_eq!(heap.stats().committed_bytes, 2 * CAGE_CHUNK_SIZE);
    audit(&heap)?;
    Ok(())
}

#[test]
fn generational_scavenge_copies_then_promotes_live_graph() -> TestResult {
    let mut heap = test_heap()?;
    let (root, parent_before) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(Node::new(2))?;
        let parent = scope.alloc(Node::new(1))?;
        scope.write_field(parent, |node| &node.child, Some(child))?;
        let parent_ptr = parent.compressed();
        let root = scope.root(parent)?;
        Ok((root, parent_ptr))
    })?;

    let first = heap.collect_minor()?;
    assert_eq!(first.survivors_copied, 2);
    assert_eq!(first.objects_promoted, 0);
    let after_first = root.compressed().ok_or(GcError::InvalidRoot)?;
    assert_ne!(after_first, parent_before);

    let second = heap.collect_minor()?;
    assert_eq!(second.survivors_copied, 0);
    assert_eq!(second.objects_promoted, 2);

    heap.mutate(|scope| -> Result<(), GcError> {
        let parent = scope.handle_from_root(&root)?;
        let child = scope
            .read_field(parent, |node| &node.child)?
            .ok_or(GcError::InvalidPointer(parent.compressed()))?;
        assert_eq!(scope.get(parent)?.value.load(Ordering::Acquire), 1);
        assert_eq!(scope.get(child)?.value.load(Ordering::Acquire), 2);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn unrooted_young_objects_are_swept_by_minor_collection() -> TestResult {
    let mut heap = test_heap()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _garbage = scope.alloc(Node::new(99))?;
        Ok(())
    })?;
    let stats = heap.collect_minor()?;
    assert_eq!(stats.survivors_copied, 0);
    assert_eq!(stats.dead_objects_swept, 1);
    assert_eq!(heap.stats().live_cells, 0);
    audit(&heap)?;
    Ok(())
}

#[test]
fn old_to_young_write_barrier_keeps_remembered_child_alive() -> TestResult {
    let mut heap = test_heap()?;
    let (owner_root, child_weak) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(Node::new(77))?;
        let owner = scope.alloc(MediumNode::new(5))?;
        scope.write_field(owner, |node| &node.child, Some(child))?;
        let weak = scope.weak(child)?;
        let root = scope.root(owner)?;
        Ok((root, weak))
    })?;

    let stats = heap.collect_minor()?;
    assert_eq!(stats.survivors_copied, 1);
    assert!(stats.remembered_owners > 0);
    let child_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&child_weak)?.is_some())
    })?;
    assert!(child_alive);
    drop(owner_root);
    audit(&heap)?;
    Ok(())
}

#[test]
fn immix_sweep_reuses_lines_and_evacuates_fragmented_block() -> TestResult {
    let mut heap = test_heap()?;
    let roots = heap.mutate(|mut scope| -> Result<Vec<_>, GcError> {
        let mut roots = Vec::new();
        for index in 0..6 {
            let object = scope.alloc(MediumNode::new(index))?;
            roots.push(scope.root(object)?);
        }
        Ok(roots)
    })?;

    let mut iter = roots.into_iter();
    let kept = iter
        .next()
        .ok_or(GcError::InvalidConfiguration("missing evacuation root"))?;
    drop(iter);

    let before = kept.compressed().ok_or(GcError::InvalidRoot)?;
    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.evacuated_objects > 0);
    assert!(sweep.evacuated_blocks > 0);
    assert!(heap.stats().immix_evacuated_blocks_total > 0);
    let after = kept.compressed().ok_or(GcError::InvalidRoot)?;
    assert_ne!(before, after);
    heap.mutate(|scope| -> Result<(), GcError> {
        let object = scope.handle_from_root(&kept)?;
        assert_eq!(scope.get(object)?.padding[0], 0);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn ephemeron_chains_survive_only_through_live_keys() -> TestResult {
    let mut heap = test_heap()?;
    let (key_root, weak_middle, weak_leaf, weak_value) =
        heap.mutate(|mut scope| -> Result<_, GcError> {
            let key1 = scope.alloc(Node::new(1))?;
            let key2 = scope.alloc(Node::new(2))?;
            let key3 = scope.alloc(Node::new(3))?;
            let value = scope.alloc(Node::new(4))?;
            let map = scope.create_ephemeron_map();
            scope.ephemeron_set(map, key1.erase(), key2.erase());
            scope.ephemeron_set(map, key2.erase(), key3.erase());
            scope.ephemeron_set(map, key3.erase(), value.erase());
            let root = scope.root(key1)?;
            Ok((
                root,
                scope.weak(key2)?,
                scope.weak(key3)?,
                scope.weak(value)?,
            ))
        })?;

    let _ = heap.collect_major()?;
    let middle_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_middle)?.is_some())
    })?;
    let leaf_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_leaf)?.is_some())
    })?;
    let value_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_value)?.is_some())
    })?;
    assert!(middle_alive && leaf_alive && value_alive);

    drop(key_root);
    let _ = heap.collect_major()?;
    let middle_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_middle)?.is_some())
    })?;
    let value_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_value)?.is_some())
    })?;
    assert!(!middle_alive && !value_alive);
    audit(&heap)?;
    Ok(())
}

#[test]
fn external_table_rejects_type_confusion_and_stale_handles() -> TestResult {
    let mut heap = test_heap()?;
    let handle = heap.insert_external(ExternalTypeTag::DOM_NATIVE, 123_u32)?;
    assert_eq!(
        *heap.external::<u32>(handle, ExternalTypeTag::DOM_NATIVE)?,
        123
    );
    assert!(
        heap.external::<u32>(handle, ExternalTypeTag::BACKING_STORE)
            .is_err()
    );
    assert!(
        heap.external::<u64>(handle, ExternalTypeTag::DOM_NATIVE)
            .is_err()
    );

    let forged = ae_gc::ExternalHandle::from_raw(handle.raw() ^ (1 << 31));
    assert!(
        heap.external::<u32>(forged, ExternalTypeTag::DOM_NATIVE)
            .is_err()
    );
    let removed = heap.remove_external::<u32>(handle, ExternalTypeTag::DOM_NATIVE)?;
    assert_eq!(removed, 123);
    assert!(
        heap.external::<u32>(handle, ExternalTypeTag::DOM_NATIVE)
            .is_err()
    );
    Ok(())
}

#[test]
fn snapshot_round_trip_restores_exact_compressed_offsets_and_payload() -> TestResult {
    let mut heap = test_heap()?;
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");

    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(SnapshotPod {
            alpha: 0x1122_3344_5566_7788,
            beta: 0x99aa,
            gamma: 0xbbcc,
        })?;
        scope.root(object)
    })?;
    let original_ptr = root.compressed().ok_or(GcError::InvalidRoot)?;
    heap.register_named_root("snapshotPod", &root)?;

    let snapshot = heap.create_snapshot(&registry)?;
    let encoded = snapshot.to_bytes();
    let decoded = ae_gc::HeapSnapshot::from_bytes(&encoded)?;
    assert_eq!(decoded.cells.len(), 1);
    assert_eq!(decoded.roots.len(), 1);

    let mut tampered = encoded.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 1;
    }
    assert!(ae_gc::HeapSnapshot::from_bytes(&tampered).is_err());

    let (mut restored_heap, restored) = GcHeap::restore_snapshot(&decoded, &registry)?;
    let restored_ptr = restored
        .get_compressed::<SnapshotPod>("snapshotPod")
        .ok_or(GcError::InvalidConfiguration("missing restored root"))?;
    assert_eq!(restored_ptr, original_ptr);
    restored_heap.mutate(|scope| -> Result<(), GcError> {
        let object = scope.handle_from_named_root::<SnapshotPod>("snapshotPod")?;
        assert_eq!(scope.get(object)?.alpha, 0x1122_3344_5566_7788);
        assert_eq!(scope.get(object)?.beta, 0x99aa);
        assert_eq!(scope.get(object)?.gamma, 0xbbcc);
        Ok(())
    })?;
    audit(&restored_heap)?;
    Ok(())
}

#[test]
fn ephemeron_snapshot_restores_the_map_and_the_value() -> TestResult {
    let mut heap = test_heap()?;
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");

    let (key_root, value_root, map_id) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let key = scope.alloc(SnapshotPod {
            alpha: 1,
            beta: 2,
            gamma: 3,
        })?;
        let value = scope.alloc(SnapshotPod {
            alpha: 4,
            beta: 5,
            gamma: 6,
        })?;
        let map_id = scope.create_ephemeron_map();
        scope.ephemeron_set(map_id, key.erase(), value.erase());
        Ok((scope.root(key)?, scope.root(value)?, map_id))
    })?;
    heap.register_named_root("eph.key", &key_root)?;
    heap.register_named_root("eph.value", &value_root)?;

    let snapshot = heap.create_snapshot(&registry)?;
    assert_eq!(snapshot.ephemerons.len(), 1);
    assert_eq!(snapshot.ephemerons[0].map_id, map_id.0);
    assert_eq!(snapshot.ephemeron_next_id, map_id.0.saturating_add(1));

    let encoded = snapshot.to_bytes();
    let decoded = ae_gc::HeapSnapshot::from_bytes(&encoded)?;
    assert_eq!(decoded.ephemerons.len(), 1);
    let (mut restored, _) = GcHeap::restore_snapshot(&decoded, &registry)?;
    restored.mutate(|mut scope| -> Result<(), GcError> {
        let key = scope.handle_from_named_root::<SnapshotPod>("eph.key")?;
        let value = scope.handle_from_named_root::<SnapshotPod>("eph.value")?;
        let found = scope
            .ephemeron_get(map_id, key.erase())
            .ok_or(GcError::InvalidConfiguration("missing ephemeron"))?;
        let typed = scope.cast::<SnapshotPod>(found)?;
        assert_eq!(scope.get(typed)?.alpha, 4);
        assert_eq!(scope.get(typed)?.beta, 5);
        assert_eq!(typed.compressed(), value.compressed());
        let next = scope.create_ephemeron_map();
        assert_ne!(next, map_id);
        Ok(())
    })?;
    audit(&restored)?;
    Ok(())
}

#[test]
fn dead_dom_node_slots_return_to_slot_allocator() -> TestResult {
    let mut heap = test_heap()?;
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let (live_slot, dead_slot) = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        (slots.allocate()?, slots.allocate()?)
    };

    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let live = scope.alloc(DomNodeCell::new(live_slot, ()))?;
        let _dead = scope.alloc(DomNodeCell::new(dead_slot, ()))?;
        scope.root(live)
    })?;
    let _ = heap.collect_major()?;

    let reused = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(slots.is_live(live_slot));
        assert!(!slots.is_live(dead_slot));
        slots.allocate()?
    };
    assert_eq!(reused.raw_index(), dead_slot.raw_index());
    assert_ne!(reused.generation(), dead_slot.generation());
    drop(root);
    audit(&heap)?;
    Ok(())
}

#[test]
fn dead_large_objects_return_committed_pages_to_os() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(LargeObject::new(7))?;
        scope.root(object)
    })?;
    heap.mutate(|scope| -> Result<(), GcError> {
        let object = scope.handle_from_root(&root)?;
        assert_eq!(scope.get(object)?.data[0], 7);
        Ok(())
    })?;
    let committed_with_large = heap.stats().committed_bytes;
    assert!(committed_with_large >= CAGE_CHUNK_SIZE);
    drop(root);
    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.large_object_bytes_released >= CAGE_CHUNK_SIZE);
    assert!(heap.stats().pages_released_bytes >= CAGE_CHUNK_SIZE as u64);
    audit(&heap)?;
    Ok(())
}

#[test]
fn external_generations_never_wrap_to_resurrect_stale_handles() -> TestResult {
    let mut table = ae_gc::ExternalPointerTable::new();
    let original = table.insert(ExternalTypeTag::BACKING_STORE, 1_u32)?;
    let mut current = original;
    for value in 0..1100_u32 {
        let _removed = table.remove::<u32>(current, ExternalTypeTag::BACKING_STORE)?;
        current = table.insert(ExternalTypeTag::BACKING_STORE, value + 2)?;
    }
    assert!(
        table
            .get::<u32>(original, ExternalTypeTag::BACKING_STORE)
            .is_err()
    );
    Ok(())
}

#[test]
fn immix_recycles_dead_line_holes_without_evacuation() -> TestResult {
    let mut heap = test_heap()?;
    let roots = heap.mutate(|mut scope| -> Result<Vec<_>, GcError> {
        let mut roots = Vec::new();
        for index in 0..6 {
            let object = scope.alloc(MediumNode::new(index))?;
            roots.push(scope.root(object)?);
        }
        Ok(roots)
    })?;

    // Keep four non-contiguous survivors (164/256 lines live, two holes). This is dense enough
    // to recycle rather than evacuate, while still leaving reusable dead line spans.
    let mut iter = roots.into_iter();
    let keep0 = iter.next();
    let drop1 = iter.next();
    let keep2 = iter.next();
    let keep3 = iter.next();
    let drop4 = iter.next();
    let keep5 = iter.next();
    drop(drop1);
    drop(drop4);
    let kept = [keep0, keep2, keep3, keep5];

    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.immix.blocks_recycled > 0);
    assert_eq!(sweep.evacuated_objects, 0);

    let replacement = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(MediumNode::new(42))?;
        scope.root(object)
    })?;
    assert!(heap.stats().immix_recycled_line_allocations > 0);
    drop(replacement);
    drop(kept);
    audit(&heap)?;
    Ok(())
}

#[test]
fn large_object_free_ranges_are_reused_after_os_release() -> TestResult {
    let mut heap = test_heap()?;
    let (first_root, first_ptr) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(LargeObject::new(11))?;
        let ptr = object.compressed();
        let root = scope.root(object)?;
        Ok((root, ptr))
    })?;
    drop(first_root);
    let (_remark, first_sweep) = heap.collect_major()?;
    assert!(first_sweep.large_object_bytes_released >= CAGE_CHUNK_SIZE);

    let second_ptr = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(LargeObject::new(22))?;
        let ptr = object.compressed();
        let _root = scope.root(object)?;
        Ok(ptr)
    })?;
    assert_eq!(second_ptr, first_ptr);
    audit(&heap)?;
    Ok(())
}

#[test]
fn snapshot_restore_rejects_overlapping_cell_ranges() -> TestResult {
    let mut heap = test_heap()?;
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(SnapshotPod {
            alpha: 1,
            beta: 2,
            gamma: 3,
        })?;
        scope.root(object)
    })?;
    heap.register_named_root("snapshotPod", &root)?;
    let snapshot = heap.create_snapshot(&registry)?;
    let mut malformed = snapshot.clone();
    let Some(first_cell) = malformed.cells.first() else {
        return Err(GcError::InvalidConfiguration("missing snapshot cell").into());
    };
    let Some(first_offset) = first_cell.ptr.offset() else {
        return Err(GcError::InvalidConfiguration("null snapshot cell").into());
    };
    let overlapping_ptr = ae_gc::cage::CompressedPtr::from_offset(first_offset + 8)
        .map_err(|_| GcError::InvalidConfiguration("cannot construct overlapping test pointer"))?;
    let mut overlapping = first_cell.clone();
    overlapping.ptr = overlapping_ptr;
    malformed.cells.push(overlapping);
    assert!(GcHeap::restore_snapshot(&malformed, &registry).is_err());
    Ok(())
}

#[test]
fn non_sync_objects_are_traced_on_owner_thread_during_satb() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let mut previous = None;
        for index in 0..80 {
            let node =
                scope.alloc_local_with(|edges| LocalNode::with_child(index, previous, edges))?;
            previous = Some(node);
        }
        let local_head = previous.ok_or(GcError::InvalidConfiguration("empty local chain"))?;
        scope.root(local_head)
    })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let owner_traced = heap.process_main_thread_marking()?;
    assert!(owner_traced > 0);
    let _remark = heap.finish_major_remark()?;
    let _sweep = heap.sweep_major()?;

    heap.mutate(|scope| -> Result<(), GcError> {
        let local_head = scope.handle_from_root(&root)?;
        assert_eq!(*scope.get(local_head)?.value.borrow(), 79);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn minor_scavenge_during_active_satb_preserves_moving_mark_closure() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let mut previous = None;
        for index in 0..60 {
            let node = scope.alloc_with(|edges| Node::with_child(index, previous, edges))?;
            previous = Some(node);
        }
        let interleaved_head =
            previous.ok_or(GcError::InvalidConfiguration("empty interleaving chain"))?;
        scope.root(interleaved_head)
    })?;

    heap.begin_major_collection()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        for index in 0..30 {
            let _garbage = scope.alloc(Node::new(5000 + index))?;
        }
        Ok(())
    })?;
    let minor = heap.collect_minor()?;
    assert!(minor.survivors_copied > 0 || minor.objects_promoted > 0);
    heap.wait_for_concurrent_marking();
    let _main = heap.process_main_thread_marking()?;
    let _remark = heap.finish_major_remark()?;
    let _sweep = heap.sweep_major()?;

    heap.mutate(|scope| -> Result<(), GcError> {
        let interleaved_head = scope.handle_from_root(&root)?;
        assert_eq!(
            scope.get(interleaved_head)?.value.load(Ordering::Acquire),
            59
        );
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn sparse_immix_cannot_overlap_live_or_free_los_extents() -> TestResult {
    let mut heap = test_heap()?;
    let (root, los_offset) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(HugeObject::new(0xA5))?;
        let offset = object
            .compressed()
            .offset()
            .ok_or(GcError::InvalidConfiguration("null LOS object"))?;
        assert_eq!(offset % CAGE_CHUNK_SIZE, 0);
        let root = scope.root(object)?;
        Ok((root, offset))
    })?;

    heap.mutate(|mut scope| -> Result<(), GcError> {
        assert!(
            scope
                .alloc_at_sparse_offset(los_offset, MediumNode::new(1))
                .is_err(),
            "sparse Immix allocation at live LOS start must be rejected"
        );
        assert!(
            scope
                .alloc_at_sparse_offset(los_offset + CAGE_CHUNK_SIZE, MediumNode::new(2))
                .is_err(),
            "sparse Immix allocation inside live LOS extent must be rejected"
        );
        let object = scope.handle_from_root(&root)?;
        assert_eq!(scope.get(object)?.data[0], 0xA5);
        Ok(())
    })?;
    audit(&heap)?;

    drop(root);
    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.large_object_bytes_released >= CAGE_CHUNK_SIZE);
    heap.mutate(|mut scope| -> Result<(), GcError> {
        assert!(
            scope
                .alloc_at_sparse_offset(los_offset, MediumNode::new(3))
                .is_err(),
            "sparse Immix allocation must not claim an explicitly owned free LOS range"
        );
        assert!(
            scope
                .alloc_at_sparse_offset(los_offset + CAGE_CHUNK_SIZE, MediumNode::new(4))
                .is_err(),
            "sparse Immix allocation must not claim the interior of a free LOS range"
        );
        assert!(
            scope
                .alloc_at_sparse_offset(los_offset + 8, MediumNode::new(5))
                .is_err(),
            "malformed unaligned sparse block offsets are rejected"
        );
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn whole_object_replacement_is_inside_ordered_write_barrier_transaction() -> TestResult {
    let mut heap = test_heap()?;
    let (owner_root, child_weak) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(Node::new(1234))?;
        let owner = scope.alloc(MediumNode::new(8))?;
        let weak = scope.weak(child)?;
        scope.mutate_cell(owner, |cell, edges| {
            *cell = MediumNode::with_child(9, child, edges);
        })?;
        let root = scope.root(owner)?;
        Ok((root, weak))
    })?;

    let stats = heap.collect_minor()?;
    assert_eq!(stats.survivors_copied, 1);
    assert!(stats.remembered_owners > 0);
    let child_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&child_weak)?.is_some())
    })?;
    assert!(child_alive);
    heap.mutate(|scope| -> Result<(), GcError> {
        let owner = scope.handle_from_root(&owner_root)?;
        let child = scope
            .read_field(owner, |node| &node.child)?
            .ok_or(GcError::InvalidConfiguration("replacement edge missing"))?;
        assert_eq!(scope.get(child)?.value.load(Ordering::Acquire), 1234);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn panicking_whole_object_replacement_still_completes_post_write_barrier() -> TestResult {
    let mut heap = test_heap()?;
    let (owner_root, child_weak) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(Node::new(4321))?;
        let owner = scope.alloc(MediumNode::new(11))?;
        let weak = scope.weak(child)?;
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = scope.mutate_cell(owner, |cell, edges| {
                *cell = MediumNode::with_child(12, child, edges);
                panic!("intentional mutation panic for barrier regression test");
            });
        }));
        assert!(panic.is_err());
        let root = scope.root(owner)?;
        Ok((root, weak))
    })?;

    let stats = heap.collect_minor()?;
    assert_eq!(stats.survivors_copied, 1);
    let child_alive = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&child_weak)?.is_some())
    })?;
    assert!(child_alive);
    heap.mutate(|scope| -> Result<(), GcError> {
        let owner = scope.handle_from_root(&owner_root)?;
        let child =
            scope
                .read_field(owner, |node| &node.child)?
                .ok_or(GcError::InvalidConfiguration(
                    "panic replacement edge missing",
                ))?;
        assert_eq!(scope.get(child)?.value.load(Ordering::Acquire), 4321);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn sweep_and_heap_teardown_run_exactly_one_type_destructor_per_object() -> TestResult {
    let drops = Arc::new(AtomicU64::new(0));
    let mut heap = test_heap()?;
    let live_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let _dead = scope.alloc(DropCounter {
            drops: Arc::clone(&drops),
        })?;
        let live = scope.alloc(DropCounter {
            drops: Arc::clone(&drops),
        })?;
        scope.root(live)
    })?;

    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.cells_swept >= 1);
    assert_eq!(drops.load(Ordering::Acquire), 1);
    drop(live_root);
    drop(heap);
    assert_eq!(drops.load(Ordering::Acquire), 2);
    Ok(())
}

#[test]
fn interior_mutated_gcfield_edge_cannot_bypass_generational_reachability() -> TestResult {
    let mut heap = test_heap()?;
    let owner_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(Node::new(0xBAAA_AAAD))?;
        let source = scope.alloc_with(|edges| InteriorMutexOwner::with_child(child, edges))?;
        let destination = scope.alloc(InteriorMutexOwner::new())?;
        // Move the already-minted edge between interior-mutable slots outside any write barrier.
        // This is a contract violation for user types, but must still not make the moving-collector
        // reachability result incorrect; safepoints reconstruct old-owner edges authoritatively.
        let stolen = scope.get(source)?.take_edge_without_barrier();
        scope
            .get(destination)?
            .install_existing_edge_without_barrier(stolen);
        scope.root(destination)
    })?;

    let before = heap.stats().live_cells;
    let stats = heap.collect_minor()?;
    assert_eq!(stats.dead_objects_swept, 0);
    assert_eq!(heap.stats().live_cells, before);
    assert!(owner_root.compressed().is_some());
    audit(&heap)?;
    Ok(())
}

#[test]
fn guessed_raw_compressed_integer_is_not_a_strong_object_capability() -> TestResult {
    struct GuessingOwner {
        guessed: CompressedPtr,
        _padding: [u64; 520],
    }

    // SAFETY: intentionally traces the legacy raw integer. Under the capability contract this
    // contributes no edge; the regression proves guessed integers cannot retain objects.
    unsafe impl Trace for GuessingOwner {
        #[allow(deprecated)]
        fn trace(&self, tracer: &mut Tracer<'_>) {
            tracer.mark_compressed(self.guessed);
        }

        #[allow(deprecated)]
        fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
            updater.update_compressed(&mut self.guessed);
        }
    }

    let mut heap = test_heap()?;
    let owner_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let _victim = scope.alloc(Node::new(0xF06))?;
        let guessed = CompressedPtr::from_offset(0x10000)
            .map_err(|_| GcError::InvalidConfiguration("bad guessed offset"))?;
        let owner = scope.alloc(GuessingOwner {
            guessed,
            _padding: [0; 520],
        })?;
        scope.root(owner)
    })?;

    let before = heap.stats().live_cells;
    let stats = heap.collect_minor()?;
    assert_eq!(stats.dead_objects_swept, 1);
    assert_eq!(heap.stats().live_cells, before - 1);
    assert!(owner_root.compressed().is_some());
    audit(&heap)?;
    Ok(())
}

#[test]
fn snapshot_direct_gcfield_edges_restore_remembered_old_to_young_references() -> TestResult {
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");
    registry.register_sync::<SnapshotGcFieldOwner>("aux.test.SnapshotGcFieldOwner");

    let mut heap = test_heap()?;
    let (owner_root, child_root) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let child = scope.alloc(SnapshotPod {
            alpha: 0x00C0_FFEE,
            beta: 1,
            gamma: 2,
        })?;
        let owner = scope.alloc_with(|edges| SnapshotGcFieldOwner {
            child: edges.field(child),
            _padding: [0; 520],
        })?;
        Ok((scope.root(owner)?, scope.root(child)?))
    })?;
    heap.register_named_root("owner", &owner_root)?;
    heap.register_named_root("child", &child_root)?;
    let snapshot = heap.create_snapshot(&registry)?;
    let bytes = snapshot.to_bytes();
    let decoded = ae_gc::HeapSnapshot::from_bytes(&bytes)?;
    let (mut restored, _) = GcHeap::restore_snapshot(&decoded, &registry)
        .map_err(|_err| GcError::InvalidConfiguration("snapshot restore failed"))?;

    assert!(restored.unregister_named_root("child"));
    assert!(restored.stats().remembered_owners > 0);
    let stats = restored.collect_minor()?;
    assert_eq!(stats.dead_objects_swept, 0);
    restored.mutate(|scope| -> Result<(), GcError> {
        let owner = scope.handle_from_named_root::<SnapshotGcFieldOwner>("owner")?;
        let child = scope
            .read_field(owner, |object| &object.child)?
            .ok_or(GcError::InvalidConfiguration("restored child edge missing"))?;
        assert_eq!(scope.get(child)?.alpha, 0x00C0_FFEE);
        Ok(())
    })?;
    audit(&restored)?;
    Ok(())
}

#[test]
fn sparse_offset_overflow_returns_error_instead_of_panicking() -> TestResult {
    let mut heap = test_heap()?;
    let evil = usize::MAX - (CAGE_CHUNK_SIZE - 1);
    heap.mutate(|mut scope| -> Result<(), GcError> {
        assert!(scope.alloc_at_sparse_offset(evil, Node::new(1)).is_err());
        Ok(())
    })?;
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn panicking_destructor_is_exactly_once_and_never_resurrects_dead_object() -> TestResult {
    let drops = Arc::new(AtomicU64::new(0));
    let mut heap = test_heap()?;
    let weak = heap.mutate(|mut scope| -> Result<_, GcError> {
        let object = scope.alloc(PanicDropCounter {
            drops: Arc::clone(&drops),
        })?;
        scope.weak(object)
    })?;

    let collect = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| heap.collect_major()));
    assert!(collect.is_err());
    assert_eq!(drops.load(Ordering::Acquire), 1);
    assert_eq!(heap.stats().live_cells, 0);
    audit(&heap)?;
    let upgrade = heap.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak)?.is_some())
    })?;
    assert!(!upgrade);
    let teardown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(heap)));
    assert!(teardown.is_ok());
    assert_eq!(drops.load(Ordering::Acquire), 1);
    Ok(())
}

#[test]
fn snapshot_direct_edges_round_trip_cyclic_object_graph() -> TestResult {
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotCycleNode>("aux.test.SnapshotCycleNode");

    let mut heap = test_heap()?;
    let a_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let a = scope.alloc_with(|edges| SnapshotCycleNode {
            next: edges.field_option(None),
            _padding: [0; 520],
        })?;
        let b = scope.alloc_with(|edges| SnapshotCycleNode {
            next: edges.field(a),
            _padding: [0; 520],
        })?;
        scope.write_field(a, |object| &object.next, Some(b))?;
        scope.root(a)
    })?;
    heap.register_named_root("cycle", &a_root)?;
    let snapshot = heap.create_snapshot(&registry)?;
    let bytes = snapshot.to_bytes();
    let decoded = ae_gc::HeapSnapshot::from_bytes(&bytes)?;
    let (mut restored, _) = GcHeap::restore_snapshot(&decoded, &registry)
        .map_err(|_err| GcError::InvalidConfiguration("cyclic snapshot restore failed"))?;

    restored.mutate(|scope| -> Result<(), GcError> {
        let a = scope.handle_from_named_root::<SnapshotCycleNode>("cycle")?;
        let b = scope
            .read_field(a, |object| &object.next)?
            .ok_or(GcError::InvalidConfiguration("missing cyclic edge a→b"))?;
        let back = scope
            .read_field(b, |object| &object.next)?
            .ok_or(GcError::InvalidConfiguration("missing cyclic edge b→a"))?;
        if back.compressed() != a.compressed() {
            return Err(GcError::InvalidConfiguration(
                "cyclic edge does not point back",
            ));
        }
        Ok(())
    })?;
    audit(&restored)?;
    Ok(())
}

#[test]
fn dropped_weak_handles_reuse_slots_without_stale_resurrection() -> TestResult {
    let mut heap = test_heap()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let target = scope.alloc(Node::new(77))?;
        for _ in 0..512 {
            let weak = scope.weak(target)?;
            assert!(scope.upgrade_weak(&weak)?.is_some());
            drop(weak);
        }
        Ok(())
    })?;
    assert!(
        heap.stats().weak_slots <= 32,
        "weak slots grew without bound: {}",
        heap.stats().weak_slots
    );
    audit(&heap)?;
    Ok(())
}

#[test]
fn sparse_alloc_in_active_hole_block_never_overlaps_live_cells() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 16 * 1024 * 1024,
        nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    let (victim_root, victim_before, victim_after) =
        heap.mutate(|mut scope| -> Result<_, GcError> {
            let mut first_immix = None;
            for i in 0..5000_u64 {
                let h = scope.alloc(i)?;
                let Some(off) = h.compressed().offset() else {
                    return Err(GcError::InvalidPointer(h.compressed()));
                };
                if off >= 0x20000 {
                    first_immix = Some(off);
                    break;
                }
            }
            let first_off =
                first_immix.ok_or(GcError::InvalidConfiguration("expected spill into Immix"))?;
            let block_offset = (first_off / CAGE_CHUNK_SIZE) * CAGE_CHUNK_SIZE;

            let victim = scope.alloc_at_sparse_offset(block_offset, 0xCAFE_BABE_DEAD_BEEF_u64)?;
            let before = *scope.get(victim)?;
            let _ = scope.alloc(0_u64)?;
            for _ in 0..16 {
                let _ = scope.alloc(String::from("must_not_overwrite_sparse_cell"))?;
            }
            let after = *scope.get(victim)?;
            Ok((scope.root(victim)?, before, after))
        })?;
    assert_eq!(victim_before, 0xCAFE_BABE_DEAD_BEEF);
    assert_eq!(victim_after, victim_before);
    assert!(victim_root.compressed().is_some());
    audit(&heap)?;
    Ok(())
}

#[test]
fn sparse_alloc_on_free_block_rejects_without_committing_pages() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 16 * 1024 * 1024,
        nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    let sparse_off = 4 * 1024 * 1024;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _ = scope.alloc_at_sparse_offset(sparse_off, 123_u64)?;
        Ok(())
    })?;
    let _ = heap.collect_major()?;
    let committed_before = heap.stats().committed_bytes;
    let res = heap.mutate(|mut scope| {
        scope
            .alloc_at_sparse_offset(sparse_off, 456_u64)
            .map(Gc::compressed)
    });
    let committed_after = heap.stats().committed_bytes;
    assert!(res.is_err());
    assert_eq!(committed_after, committed_before);
    audit(&heap)?;
    Ok(())
}

#[test]
fn satb_ephemeron_get_delete_set_and_root_preserve_live_objects() -> TestResult {
    let mut heap = test_heap()?;
    let (key1_root, key2_root, key3_root, weak_v2, weak_v3, map) =
        heap.mutate(|mut scope| -> Result<_, GcError> {
            let key1 = scope.alloc(1_u64)?;
            let val1 = scope.alloc(())?;
            let key2 = scope.alloc(2_u64)?;
            let val2 = scope.alloc(0xFACE_FEED_u64)?;
            let key3 = scope.alloc(3_u64)?;
            let val3 = scope.alloc(0xDEAD_BEEF_u64)?;
            let map = scope.create_ephemeron_map();
            scope.ephemeron_set(map, key1.erase(), val1.erase());
            scope.ephemeron_set(map, key2.erase(), val2.erase());
            scope.ephemeron_set(map, key3.erase(), val3.erase());
            Ok((
                scope.root(key1)?,
                scope.root(key2)?,
                scope.root(key3)?,
                scope.weak(val2)?,
                scope.weak(val3)?,
                map,
            ))
        })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;

    // 1. ephemeron_get + ephemeron_delete + scope.root on val1 (must stay live via root)
    // 2. ephemeron_set overwriting val2 WITHOUT calling ephemeron_get (tests set pre-write barrier)
    // 3. ephemeron_delete removing val3 WITHOUT calling ephemeron_get (tests delete pre-write barrier)
    let val1_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let k1 = scope.handle_from_root(&key1_root)?;
        let v1 = scope
            .ephemeron_get(map, k1.erase())
            .ok_or(GcError::InvalidConfiguration("ephemeron 1 hit expected"))?;
        assert!(scope.ephemeron_delete(map, k1.erase()));
        let v1_root = scope.root(v1)?;

        let k2 = scope.handle_from_root(&key2_root)?;
        let replacement = scope.alloc(999_u64)?;
        scope.ephemeron_set(map, k2.erase(), replacement.erase());

        let k3 = scope.handle_from_root(&key3_root)?;
        assert!(scope.ephemeron_delete(map, k3.erase()));
        Ok(v1_root)
    })?;

    let remark = heap.finish_major_remark()?;
    let sweep = heap.sweep_major()?;
    assert_eq!(remark.dead_objects_pending_sweep, 0);
    assert_eq!(sweep.cells_swept, 0);
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _ = scope.handle_from_root(&val1_root)?;
        let v2 = scope
            .upgrade_weak(&weak_v2)?
            .ok_or(GcError::InvalidConfiguration(
                "overwritten ephemeron value swept",
            ))?;
        assert_eq!(*scope.get(v2)?, 0xFACE_FEED);
        let v3 = scope
            .upgrade_weak(&weak_v3)?
            .ok_or(GcError::InvalidConfiguration(
                "deleted ephemeron value swept",
            ))?;
        assert_eq!(*scope.get(v3)?, 0xDEAD_BEEF);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn satb_finalization_register_preserves_held_gc() -> TestResult {
    let mut heap = test_heap()?;
    let (key_root, map, reg) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let key = scope.alloc(1_u64)?;
        let held = scope.alloc(String::from("must stay alive as held_gc"))?;
        let map = scope.create_ephemeron_map();
        let reg = scope.create_finalization_registry();
        scope.ephemeron_set(map, key.erase(), held.erase());
        Ok((scope.root(key)?, map, reg))
    })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;

    let held_ptr = heap.mutate(|mut scope| -> Result<_, GcError> {
        let k = scope.handle_from_root(&key_root)?;
        let v = scope
            .ephemeron_get(map, k.erase())
            .ok_or(GcError::InvalidConfiguration("ephemeron hit expected"))?;
        let ptr = v.compressed();
        assert!(scope.ephemeron_delete(map, k.erase()));
        scope.finalization_register(reg, k.erase(), 0x777, Some(v), None);
        Ok(ptr)
    })?;

    let remark = heap.finish_major_remark()?;
    let sweep = heap.sweep_major()?;
    assert_eq!(remark.dead_objects_pending_sweep, 0);
    assert_eq!(sweep.cells_swept, 0);
    assert_eq!(heap.stats().live_cells, 2);
    audit(&heap)?;

    drop(key_root);
    let _ = heap.collect_major()?;
    let records = heap.drain_finalization_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].held_value, 0x777);
    assert_eq!(records[0].held_gc, Some(held_ptr));
    assert_eq!(heap.stats().live_cells, 1);
    audit(&heap)?;
    Ok(())
}

#[test]
fn cross_heap_weakref_upgrade_always_returns_none() -> TestResult {
    let mut heap_a = test_heap()?;
    let mut heap_b = test_heap()?;

    let (_root_a, weak_a) = heap_a.mutate(|mut scope| -> Result<_, GcError> {
        let a = scope.alloc(111_u64)?;
        Ok((scope.root(a)?, scope.weak(a)?))
    })?;
    let (_root_b, weak_b) = heap_b.mutate(|mut scope| -> Result<_, GcError> {
        let b = scope.alloc(222_u64)?;
        Ok((scope.root(b)?, scope.weak(b)?))
    })?;

    let foreign_in_b = heap_b.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_a)?.is_some())
    })?;
    assert!(!foreign_in_b);
    let foreign_in_a = heap_a.mutate(|mut scope| -> Result<bool, GcError> {
        Ok(scope.upgrade_weak(&weak_b)?.is_some())
    })?;
    assert!(!foreign_in_a);
    let local_b_value = heap_b.mutate(|mut scope| -> Result<Option<u64>, GcError> {
        scope
            .upgrade_weak(&weak_b)?
            .map(|h| scope.get(h).copied())
            .transpose()
    })?;
    assert_eq!(local_b_value, Some(222));
    Ok(())
}

#[test]
fn minor_gc_during_active_satb_preserves_old_targets_of_dying_gray_nursery_holders() -> TestResult {
    struct TrackedOld {
        drops: Arc<AtomicU64>,
        _padding: [u64; 520],
    }

    impl Drop for TrackedOld {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::AcqRel);
        }
    }

    // SAFETY: TrackedOld has no GC edges.
    unsafe impl Trace for TrackedOld {
        fn trace(&self, _tracer: &mut Tracer<'_>) {}
        fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
    }

    struct LocalHolder {
        child: GcField<TrackedOld>,
        _local_marker: std::cell::Cell<u64>,
    }

    // SAFETY: LocalHolder traces and updates exactly its one inline GcField.
    unsafe impl Trace for LocalHolder {
        fn trace(&self, tracer: &mut Tracer<'_>) {
            tracer.mark_field(&self.child);
        }
        fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
            updater.update_field(&mut self.child);
        }
    }

    let drops = Arc::new(AtomicU64::new(0));
    let mut heap = test_heap()?;

    let (holder_root, child_weak) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let old_child = scope.alloc(TrackedOld {
            drops: Arc::clone(&drops),
            _padding: [7; 520],
        })?;
        let holder = scope.alloc_local_with(|edges| LocalHolder {
            child: edges.field(old_child),
            _local_marker: std::cell::Cell::new(0),
        })?;
        Ok((scope.root(holder)?, scope.weak(old_child)?))
    })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();

    let child_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let h = scope.handle_from_root(&holder_root)?;
        let c = scope
            .read_field(h, |x| &x.child)?
            .ok_or(GcError::InvalidConfiguration("expected old child"))?;
        scope.root(c)
    })?;

    // Drop the !Sync nursery holder while it is still unscanned in mutator_gray_queue, then run
    // minor GC before finishing the major SATB cycle.
    drop(holder_root);
    let minor = heap.collect_minor()?;
    assert_eq!(minor.dead_objects_swept, 1);

    let _ = heap.process_main_thread_marking()?;
    let remark = heap.finish_major_remark()?;
    let sweep = heap.sweep_major()?;
    assert_eq!(remark.dead_objects_pending_sweep, 0);
    assert_eq!(sweep.cells_swept, 0);
    assert_eq!(drops.load(Ordering::Acquire), 0);
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _ = scope.handle_from_root(&child_root)?;
        assert!(scope.upgrade_weak(&child_weak)?.is_some());
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn satb_mutated_owners_forwarded_during_minor_gc() -> TestResult {
    struct SyncHolder {
        child: GcField<()>,
    }

    // SAFETY: SyncHolder traces and updates exactly its one inline GcField.
    unsafe impl Trace for SyncHolder {
        fn trace(&self, tracer: &mut Tracer<'_>) {
            tracer.mark_field(&self.child);
        }
        fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
            updater.update_field(&mut self.child);
        }
    }

    struct TrackedOld {
        drops: Arc<AtomicU64>,
        _padding: [u64; 520],
    }

    impl Drop for TrackedOld {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::AcqRel);
        }
    }

    // SAFETY: TrackedOld has no GC edges.
    unsafe impl Trace for TrackedOld {
        fn trace(&self, _tracer: &mut Tracer<'_>) {}
        fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
    }

    let drops = Arc::new(AtomicU64::new(0));
    let mut heap = test_heap()?;

    let (key_root, map) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let key = scope.alloc(1_u64)?;
        let val = scope.alloc(TrackedOld {
            drops: Arc::clone(&drops),
            _padding: [9; 520],
        })?;
        let map = scope.create_ephemeron_map();
        scope.ephemeron_set(map, key.erase(), val.erase());
        Ok((scope.root(key)?, map))
    })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;

    let owner_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let owner = scope.alloc(SyncHolder {
            child: GcField::null(),
        })?;
        let k = scope.handle_from_root(&key_root)?;
        let v = scope
            .ephemeron_get(map, k.erase())
            .ok_or(GcError::InvalidConfiguration("ephemeron hit expected"))?;
        assert!(scope.ephemeron_delete(map, k.erase()));
        scope.write_field(owner, |o| &o.child, Some(v))?;
        scope.root(owner)
    })?;

    let owner_before = owner_root.compressed();
    let minor = heap.collect_minor()?;
    assert!(minor.survivors_copied >= 1);
    assert_ne!(owner_before, owner_root.compressed());

    let remark = heap.finish_major_remark()?;
    let sweep = heap.sweep_major()?;
    assert_eq!(remark.dead_objects_pending_sweep, 0);
    assert_eq!(sweep.cells_swept, 0);
    assert_eq!(drops.load(Ordering::Acquire), 0);
    audit(&heap)?;
    Ok(())
}

#[test]
fn remembered_set_forwarded_during_immix_evacuation() -> TestResult {
    let mut heap = test_heap()?;
    let (survivor_owner_root, young_weak) = heap.mutate(|mut scope| -> Result<_, GcError> {
        // Fill one Immix block with 6 medium objects (~5120 bytes each), rooting only one so
        // the block becomes a fragmented evacuation candidate on major sweep.
        let mut rooted_owner = None;
        for i in 0..6_u64 {
            let obj = scope.alloc(MediumNode::new(i))?;
            if i == 0 {
                rooted_owner = Some(obj);
            }
        }
        let owner = rooted_owner.ok_or(GcError::InvalidConfiguration("missing owner"))?;
        let young = scope.alloc(Node::new(0xBEEF))?;
        scope.write_field(owner, |m| &m.child, Some(young))?;
        Ok((scope.root(owner)?, scope.weak(young)?))
    })?;

    let before_owner = survivor_owner_root.compressed();
    assert_eq!(heap.stats().remembered_owners, 1);

    // Major collection sweeps the 5 dead medium objects and opportunistically evacuates the
    // surviving owner to a fresh Immix block, forwarding its address in `nursery.remembered`.
    let (_remark, sweep) = heap.collect_major()?;
    assert!(sweep.evacuated_objects >= 1);
    let after_owner = survivor_owner_root.compressed();
    assert_ne!(before_owner, after_owner);
    assert_eq!(heap.stats().remembered_owners, 1);

    // Minor GC must keep the young child alive through the forwarded old-space owner.
    let minor = heap.collect_minor()?;
    assert_eq!(minor.dead_objects_swept, 0);
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let upgraded = scope
            .upgrade_weak(&young_weak)?
            .ok_or(GcError::InvalidConfiguration("young child lost"))?;
        assert_eq!(scope.get(upgraded)?.value.load(Ordering::Acquire), 0xBEEF);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

#[test]
fn create_snapshot_rejects_when_major_sweep_is_pending() -> TestResult {
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");

    let mut heap = test_heap()?;
    let live_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let _dead = scope.alloc(SnapshotPod {
            alpha: 1,
            beta: 2,
            gamma: 3,
        })?;
        let live = scope.alloc(SnapshotPod {
            alpha: 42,
            beta: 7,
            gamma: 9,
        })?;
        scope.root(live)
    })?;
    heap.register_named_root("live", &live_root)?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;
    let remark = heap.finish_major_remark()?;
    assert_eq!(remark.dead_objects_pending_sweep, 1);
    assert!(heap.is_major_sweep_pending());

    let snapshot_err = heap.create_snapshot(&registry);
    assert!(snapshot_err.is_err());

    let sweep = heap.sweep_major()?;
    assert_eq!(sweep.cells_swept, 1);
    let snapshot = heap.create_snapshot(&registry)?;
    assert_eq!(snapshot.cells.len(), 1);
    audit(&heap)?;
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn panicking_snapshot_codec_resumes_satb_worker_without_deadlock() -> TestResult {
    struct PanickingSnapshotCell {
        value: u64,
    }

    // SAFETY: PanickingSnapshotCell has no GC edges.
    unsafe impl Trace for PanickingSnapshotCell {
        fn trace(&self, _tracer: &mut Tracer<'_>) {}
        fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
    }

    impl ae_gc::snapshot::SnapshotCodec for PanickingSnapshotCell {
        fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
            let _ = self.value;
            panic!("intentional codec panic for SATB pause-guard regression");
        }

        fn decode_snapshot(_bytes: &[u8]) -> Result<Self, SnapshotError> {
            Ok(Self { value: 0 })
        }
    }

    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<PanickingSnapshotCell>("aux.test.PanickingSnapshotCell");

    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell = scope.alloc(PanickingSnapshotCell { value: 99 })?;
        scope.root(cell)
    })?;

    heap.begin_major_collection()?;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = heap.create_snapshot(&registry);
    }));
    assert!(panicked.is_err());

    // The RAII pause guard must have cleared `pause_requested` and resumed the SATB worker,
    // so waiting for concurrent marking and finishing the cycle completes without deadlocking.
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;
    let remark = heap.finish_major_remark()?;
    let sweep = heap.sweep_major()?;
    assert_eq!(remark.dead_objects_pending_sweep, 0);
    assert_eq!(sweep.cells_swept, 0);
    assert!(root.compressed().is_some());
    audit(&heap)?;
    Ok(())
}

#[test]
fn replaced_dom_slot_stays_live_while_another_cell_owns_it() -> TestResult {
    let mut heap = test_heap()?;
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let (slot_a, slot_b) = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        (slots.allocate()?, slots.allocate()?)
    };

    let (root_a, root_b) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell_a = scope.alloc(DomNodeCell::new(slot_a, ()))?;
        let cell_b = scope.alloc(DomNodeCell::new(slot_b, ()))?;
        scope.mutate_cell(cell_b, |cell, _edges| {
            *cell = DomNodeCell::new(slot_a, ());
        })?;
        Ok((scope.root(cell_a)?, scope.root(cell_b)?))
    })?;

    {
        let slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(slots.is_live(slot_a), "shared slot must stay live");
        assert!(
            !slots.is_live(slot_b),
            "replaced slot must return when the mutation epoch ends"
        );
    }

    drop(root_a);
    let _ = heap.collect_major()?;
    {
        let slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(
            slots.is_live(slot_a),
            "sweep must not free a slot still owned by a live cell"
        );
    }

    drop(root_b);
    let _ = heap.collect_major()?;
    {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(!slots.is_live(slot_a));
        let reused = slots.allocate()?;
        assert_eq!(reused.raw_index(), slot_a.raw_index());
        assert_ne!(reused.generation(), slot_a.generation());
    }
    audit(&heap)?;
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn panicking_dom_slot_replacement_still_returns_previous_slot() -> TestResult {
    let mut heap = test_heap()?;
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let (slot_a, slot_b) = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        (slots.allocate()?, slots.allocate()?)
    };

    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell = scope.alloc(DomNodeCell::new(slot_a, ()))?;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = scope.mutate_cell(cell, |live, _edges| {
                *live = DomNodeCell::new(slot_b, ());
                panic!("intentional slot-replacement panic");
            });
        }));
        assert!(panicked.is_err());
        scope.root(cell)
    })?;

    {
        let slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(!slots.is_live(slot_a));
        assert!(slots.is_live(slot_b));
    }
    drop(root);
    audit(&heap)?;
    Ok(())
}

#[test]
fn heap_teardown_returns_dom_slots_without_a_collection() -> TestResult {
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    let slot = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        slots.allocate()?
    };
    let mut heap = test_heap()?;
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell = scope.alloc(DomNodeCell::new(slot, ()))?;
        scope.root(cell)
    })?;

    drop(heap);
    {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(!slots.is_live(slot));
        let reused = slots.allocate()?;
        assert_eq!(reused.raw_index(), slot.raw_index());
        assert_ne!(reused.generation(), slot.generation());
    }
    drop(root);
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn heap_teardown_releases_dom_slot_when_destructor_panics() -> TestResult {
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    let slot = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        slots.allocate()?
    };
    let drops = Arc::new(AtomicU64::new(0));
    let mut heap = test_heap()?;
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell = scope.alloc(DomNodeCell::new(
            slot,
            PanicDropCounter {
                drops: Arc::clone(&drops),
            },
        ))?;
        scope.root(cell)
    })?;

    let teardown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(heap)));
    assert!(teardown.is_err());
    assert_eq!(drops.load(Ordering::Acquire), 1);
    {
        let slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(!slots.is_live(slot));
    }
    drop(root);
    Ok(())
}

#[test]
fn mutation_epoch_defers_slot_release_while_embedder_holds_allocator_lock() -> TestResult {
    let mut heap = test_heap()?;
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    let (slot_a, slot_b) = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        (slots.allocate()?, slots.allocate()?)
    };

    let guard = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let cell = scope.alloc(DomNodeCell::new(slot_a, ()))?;
        scope.mutate_cell(cell, |cell, _edges| {
            *cell = DomNodeCell::new(slot_b, ());
        })?;
        scope.root(cell)
    })?;
    assert!(
        guard.is_live(slot_a),
        "epoch must not block on the held lock"
    );
    assert!(guard.is_live(slot_b));
    drop(guard);

    let _ = heap.collect_minor()?;
    {
        let slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        assert!(!slots.is_live(slot_a));
        assert!(slots.is_live(slot_b));
    }
    drop(root);
    audit(&heap)?;
    Ok(())
}

#[test]
#[allow(clippy::panic)]
fn poisoned_dom_allocator_does_not_skip_slot_reclamation() -> TestResult {
    let allocator = Arc::new(Mutex::new(SlotAllocator::new()));
    let slot = {
        let mut slots = allocator.lock().map_err(|_| GcError::LockPoisoned)?;
        slots.allocate()?
    };
    {
        let poisonable = Arc::clone(&allocator);
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poisonable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("intentional allocator poison");
        }));
        assert!(poisoned.is_err());
    }

    let mut heap = test_heap()?;
    heap.attach_dom_slot_allocator(Arc::clone(&allocator));
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _dead = scope.alloc(DomNodeCell::new(slot, ()))?;
        Ok(())
    })?;
    let _ = heap.collect_major()?;

    let slots = match allocator.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert!(
        !slots.is_live(slot),
        "poisoned allocator must not leave a swept DOM slot live"
    );
    audit(&heap)?;
    Ok(())
}

#[test]
fn repeated_minor_scavenges_preserve_old_to_young_and_promoted_chains() -> TestResult {
    let mut heap = test_heap()?;
    let old_owner = heap.mutate(|mut scope| -> Result<_, GcError> {
        let owner = scope.alloc(Node::new(1))?;
        scope.root(owner)
    })?;
    // Promote `old_owner` into Old Space across `tenure_age` minor scavenges.
    for _ in 0..3 {
        let _ = heap.collect_minor()?;
    }

    // Repeatedly link fresh nursery chains from the old owner, mix in dead nursery garbage,
    // and scavenge across multiple semi-space flips to exercise O(1) nursery extents, semi-space
    // high-water reset, From-Space dead scanning, and targeted minor pointer updates.
    for round in 0..8_u64 {
        let expected_leaf = 10_000 + round;
        heap.mutate(|mut scope| -> Result<(), GcError> {
            for garbage in 0..120_u64 {
                let _ = scope.alloc(Node::new(garbage))?;
            }
            let leaf = scope.alloc(Node::new(expected_leaf))?;
            let mid = scope.alloc_with(|edges| Node::with_child(round, Some(leaf), edges))?;
            let owner = scope.handle_from_root(&old_owner)?;
            scope.write_field(owner, |node| &node.child, Some(mid))?;
            Ok(())
        })?;

        let stats = heap.collect_minor()?;
        assert!(stats.dead_objects_swept >= 120);
        assert!(stats.remembered_owners >= 1);

        let (mid_val, leaf_val) = heap.mutate(|scope| -> Result<(u64, u64), GcError> {
            let owner = scope.handle_from_root(&old_owner)?;
            let mid = scope
                .read_field(owner, |node| &node.child)?
                .ok_or(GcError::InvalidConfiguration("missing mid node"))?;
            let leaf = scope
                .read_field(mid, |node| &node.child)?
                .ok_or(GcError::InvalidConfiguration("missing leaf node"))?;
            Ok((
                scope.get(mid)?.value.load(Ordering::Acquire),
                scope.get(leaf)?.value.load(Ordering::Acquire),
            ))
        })?;
        assert_eq!(mid_val, round);
        assert_eq!(leaf_val, expected_leaf);
        audit(&heap)?;
    }
    Ok(())
}

#[test]
fn lazy_concurrent_directory_survives_interleaved_major_and_minor_cycles() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let mut chain_head = None;
        for idx in 0..64_u64 {
            let node = scope.alloc_with(|edges| Node::with_child(idx, chain_head, edges))?;
            chain_head = Some(node);
        }
        let chain_head = chain_head.ok_or(GcError::InvalidConfiguration("empty chain"))?;
        scope.root(chain_head)
    })?;

    for cycle in 0..4_u64 {
        // Allocate nursery traffic while SATB directory is inactive.
        heap.mutate(|mut scope| -> Result<(), GcError> {
            for idx in 0..100_u64 {
                let _garbage = scope.alloc(Node::new(cycle * 1000 + idx))?;
            }
            Ok(())
        })?;
        let _minor = heap.collect_minor()?;

        // Now run a concurrent SATB major cycle; lazy directory activation must expose all live
        // cells to the background worker and deactivate again on sweep.
        heap.begin_major_collection()?;
        heap.wait_for_concurrent_marking();
        let _ = heap.process_main_thread_marking()?;
        let _remark = heap.finish_major_remark()?;
        let _sweep = heap.sweep_major()?;

        // Verify the full 64-node chain survived intact.
        let count = heap.mutate(|scope| -> Result<u64, GcError> {
            let mut cursor = Some(scope.handle_from_root(&root)?);
            let mut seen = 0_u64;
            while let Some(node) = cursor {
                seen += 1;
                cursor = scope.read_field(node, |cell| &cell.child)?;
            }
            Ok(seen)
        })?;
        assert_eq!(count, 64);
        audit(&heap)?;
    }
    assert!(heap.stats().concurrent_marked > 0);
    Ok(())
}

#[test]
fn snapshot_restore_rejects_reverse_order_overlapping_nursery_cells() -> TestResult {
    let mut heap = test_heap()?;
    let mut registry = SnapshotTypeRegistry::new();
    registry.register_sync::<SnapshotPod>("aux.test.SnapshotPod");
    let (root_a, root_b) = heap.mutate(|mut scope| -> Result<_, GcError> {
        let a = scope.alloc(SnapshotPod {
            alpha: 1,
            beta: 2,
            gamma: 3,
        })?;
        let b = scope.alloc(SnapshotPod {
            alpha: 4,
            beta: 5,
            gamma: 6,
        })?;
        Ok((scope.root(a)?, scope.root(b)?))
    })?;
    heap.register_named_root("podA", &root_a)?;
    heap.register_named_root("podB", &root_b)?;
    let snapshot = heap.create_snapshot(&registry)?;

    // Place the higher-offset nursery cell first so it takes the O(1) monotonic fast path,
    // followed by a lower-offset cell whose extent overlaps it.
    let mut malformed = snapshot.clone();
    malformed.cells.sort_by_key(|cell| cell.ptr);
    let Some(high_cell) = malformed.cells.last().cloned() else {
        return Err(GcError::InvalidConfiguration("missing high snapshot cell").into());
    };
    let Some(high_offset) = high_cell.ptr.offset() else {
        return Err(GcError::InvalidConfiguration("null high snapshot cell").into());
    };
    let low_overlapping_ptr = ae_gc::cage::CompressedPtr::from_offset(high_offset - 8)
        .map_err(|_| GcError::InvalidConfiguration("cannot construct overlapping test pointer"))?;
    let mut low_overlapping = high_cell.clone();
    low_overlapping.ptr = low_overlapping_ptr;
    malformed.cells = vec![high_cell, low_overlapping];
    assert!(GcHeap::restore_snapshot(&malformed, &registry).is_err());
    Ok(())
}
