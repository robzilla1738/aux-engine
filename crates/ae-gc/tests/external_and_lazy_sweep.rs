#![allow(unsafe_code)]

//! Integration tests for JS-05: external byte accounting, lazy incremental sweep,
//! budgeted `!Sync` main-thread marking, and bounded `PauseStats`.
//!
//! Spec: SPEC.md §9 (Dual-Region Unified GC, concurrent SATB, lazy sweep).

use std::cell::RefCell;
use std::error::Error;
use std::time::Duration;

use ae_gc::{
    ExternalTypeTag, Gc, GcBarrierToken, GcConfig, GcField, GcHeap, PointerUpdater, Trace, Tracer,
};

type TestResult = Result<(), Box<dyn Error>>;

const ONE_MIB: usize = 1024 * 1024;

#[derive(Debug)]
struct ExternalPayload {
    bytes: Vec<u8>,
}

// SAFETY: ExternalPayload owns no GC edges; `bytes` is host-heap data charged via `external_bytes`.
unsafe impl Trace for ExternalPayload {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}
    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}

    fn external_bytes(&self) -> usize {
        self.bytes.capacity()
    }
}

#[derive(Debug)]
struct LocalNode {
    child: GcField<LocalNode>,
    _cell: RefCell<u64>,
}

impl LocalNode {
    fn with_child<'gc>(
        value: u64,
        child: Option<Gc<'gc, LocalNode>>,
        edges: &GcBarrierToken<'gc>,
    ) -> Self {
        Self {
            child: edges.field_option(child),
            _cell: RefCell::new(value),
        }
    }
}

// SAFETY: LocalNode visits exactly its sole `GcField` edge.
unsafe impl Trace for LocalNode {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.child);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.child);
    }
}

#[test]
fn external_bytes_charge_release_and_trigger_minor_safepoint() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * ONE_MIB,
        nursery_semi_space_bytes: 2 * ONE_MIB,
        tenure_age: 2,
    })?;

    assert_eq!(heap.stats().external_bytes, 0);
    assert!(!heap.should_collect_minor());

    // Allocate 3 MiB of unrooted external payload in small cells so nursery bytes alone stay low.
    heap.mutate(|mut scope| -> Result<(), ae_gc::GcError> {
        for _ in 0..3 {
            let _dead = scope.alloc(ExternalPayload {
                bytes: vec![0xAA; ONE_MIB],
            })?;
        }
        Ok(())
    })?;
    let stats = heap.stats();
    assert!(
        stats.nursery_external_bytes >= 3 * ONE_MIB,
        "expected >= 3 MiB nursery external bytes, got {}",
        stats.nursery_external_bytes
    );
    assert!(
        heap.should_collect_minor(),
        "external byte pressure must trigger minor collection"
    );

    heap.collect_minor()?;
    let after = heap.stats();
    assert_eq!(after.nursery_external_bytes, 0);
    assert_eq!(after.external_bytes, 0);
    assert!(!heap.should_collect_minor());
    heap.audit_invariants()
        .map_err(|v| format!("audit failed: {v:?}"))?;
    Ok(())
}

#[test]
fn external_table_tracks_vec_sized_and_host_bytes() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * ONE_MIB,
        nursery_semi_space_bytes: ONE_MIB,
        tenure_age: 2,
    })?;

    let vec_handle = heap.insert_external(ExternalTypeTag::BACKING_STORE, vec![0_u8; 4096])?;
    assert_eq!(heap.stats().external_bytes, 4096);

    let sized_handle = heap.insert_external_sized(ExternalTypeTag::DOM_NATIVE, 7_u32, 8192)?;
    assert_eq!(heap.stats().external_bytes, 4096 + 8192);

    heap.update_external_bytes(sized_handle, ExternalTypeTag::DOM_NATIVE, 16_384)?;
    assert_eq!(heap.stats().external_bytes, 4096 + 16_384);

    heap.set_host_external_bytes(32_768);
    assert_eq!(heap.stats().external_bytes, 4096 + 16_384 + 32_768);

    let _ = heap.remove_external::<Vec<u8>>(vec_handle, ExternalTypeTag::BACKING_STORE)?;
    let _ = heap.remove_external::<u32>(sized_handle, ExternalTypeTag::DOM_NATIVE)?;
    heap.set_host_external_bytes(0);
    assert_eq!(heap.stats().external_bytes, 0);
    Ok(())
}

#[test]
fn live_nursery_external_bytes_ratchet_without_thrashing_then_reset_on_promotion() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * ONE_MIB,
        nursery_semi_space_bytes: 2 * ONE_MIB,
        tenure_age: 2,
    })?;

    let root = heap.mutate(|mut scope| {
        let cell = scope.alloc(ExternalPayload {
            bytes: vec![1_u8; 3 * ONE_MIB],
        })?;
        scope.root(cell)
    })?;
    assert!(heap.should_collect_minor());

    // After 1st minor scavenge the 3 MiB cell survives at age 1 in nursery; trigger ratchets up.
    heap.collect_minor()?;
    assert!(heap.stats().nursery_external_bytes >= 3 * ONE_MIB);
    assert!(!heap.should_collect_minor());

    // After 2nd minor scavenge the cell promotes to old space; nursery external drops to 0.
    heap.collect_minor()?;
    assert_eq!(heap.stats().nursery_external_bytes, 0);
    assert!(heap.stats().external_bytes >= 3 * ONE_MIB);
    drop(root);
    let _ = heap.collect_major()?;
    assert_eq!(heap.stats().external_bytes, 0);
    heap.audit_invariants()
        .map_err(|v| format!("audit failed: {v:?}"))?;
    Ok(())
}

#[test]
fn lazy_sweep_advances_incrementally_and_preserves_live_objects() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * ONE_MIB,
        nursery_semi_space_bytes: ONE_MIB,
        tenure_age: 1,
    })?;

    let mut live_root = None;
    let mut dead_roots = Vec::new();
    heap.mutate(|mut scope| -> Result<(), ae_gc::GcError> {
        let keeper = scope.alloc(ExternalPayload {
            bytes: vec![42_u8; 1024],
        })?;
        live_root = Some(scope.root(keeper)?);
        for i in 0..10_u8 {
            let garbage = scope.alloc(ExternalPayload {
                bytes: vec![i; 1024],
            })?;
            dead_roots.push(scope.root(garbage)?);
        }
        Ok(())
    })?;
    heap.collect_minor()?;
    drop(dead_roots);

    let before_major = heap.stats().major_collections;
    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking_budget(usize::MAX)?;
    let remark = heap.finish_major_remark()?;
    assert!(
        remark.dead_objects_pending_sweep >= 10,
        "expected >= 10 dead objects pending lazy sweep, got {}",
        remark.dead_objects_pending_sweep
    );
    assert!(heap.is_major_sweep_pending());

    // Allocate mid-sweep: mutator remains valid while dead cells wait for lazy sweep steps.
    let mid_root = heap.mutate(|mut scope| {
        let cell = scope.alloc(ExternalPayload {
            bytes: vec![99_u8; 512],
        })?;
        scope.root(cell)
    })?;

    let mut steps = 0_usize;
    let mut swept_total = 0_usize;
    loop {
        let (done, step) = heap.sweep_major_step(3)?;
        swept_total += step.cells_swept;
        steps += 1;
        if done {
            break;
        }
        assert!(heap.is_major_sweep_pending());
    }

    assert!(
        steps >= 3,
        "expected incremental lazy sweep steps, got {steps}"
    );
    assert!(swept_total >= 10);
    assert!(!heap.is_major_sweep_pending());
    assert_eq!(heap.stats().major_collections, before_major + 1);
    let keeper = live_root.ok_or("missing live root")?;
    let keeper_ptr = keeper.compressed().ok_or("missing keeper ptr")?;
    assert_eq!(heap.read_cell::<ExternalPayload>(keeper_ptr)?.bytes[0], 42);
    let mid_ptr = mid_root.compressed().ok_or("missing mid ptr")?;
    assert_eq!(heap.read_cell::<ExternalPayload>(mid_ptr)?.bytes[0], 99);
    heap.audit_invariants()
        .map_err(|v| format!("audit failed: {v:?}"))?;
    Ok(())
}

#[test]
fn budgeted_main_thread_marking_preserves_local_chain() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * ONE_MIB,
        nursery_semi_space_bytes: ONE_MIB,
        tenure_age: 2,
    })?;

    let root = heap.mutate(|mut scope| -> Result<_, ae_gc::GcError> {
        let mut prev = None;
        for i in 0..8_u64 {
            let node = scope.alloc_local_with(|edges| LocalNode::with_child(i, prev, edges))?;
            prev = Some(node);
        }
        let chain_top = prev.ok_or(ae_gc::GcError::InvalidConfiguration("empty chain"))?;
        scope.root(chain_top)
    })?;

    heap.begin_major_collection()?;
    heap.wait_for_concurrent_marking();
    let mut total_traced = 0_usize;
    loop {
        let (traced, has_more) = heap.process_main_thread_marking_budget(2)?;
        total_traced += traced;
        if !has_more && heap.is_concurrent_marking_idle() {
            break;
        }
        if traced == 0 && !has_more {
            heap.wait_for_concurrent_marking();
        }
    }
    assert!(
        total_traced >= 8,
        "expected >= 8 local nodes traced, got {total_traced}"
    );
    let _ = heap.finish_major_remark()?;
    let _ = heap.sweep_major()?;

    let mut cur = root.compressed();
    let mut count = 0_usize;
    while let Some(ptr) = cur {
        let node = heap.read_cell::<LocalNode>(ptr)?;
        count += 1;
        let next = node.child.raw();
        cur = (!next.is_null()).then_some(next);
    }
    assert_eq!(count, 8);
    heap.audit_invariants()
        .map_err(|v| format!("audit failed: {v:?}"))?;
    Ok(())
}

#[test]
fn pause_stats_ring_buffer_remains_bounded_over_many_samples() {
    let mut stats = ae_gc::PauseStats::new();
    for i in 1..=10_000_u64 {
        stats.record(Duration::from_micros(i));
    }
    assert_eq!(stats.count(), 10_000);
    assert_eq!(stats.max(), Duration::from_micros(10_000));
    assert!(stats.p99() >= Duration::from_micros(9_900));
    assert!(stats.p50() >= Duration::from_micros(7_500));
}

#[test]
fn incremental_cycles_never_spawn_marker_worker_until_concurrent_cycle() -> TestResult {
    let mut heaps = Vec::new();
    for _ in 0..64 {
        let heap = GcHeap::with_config(GcConfig {
            reserved_bytes: 16 * ONE_MIB,
            nursery_semi_space_bytes: ONE_MIB,
            tenure_age: 2,
        })?;
        assert!(!heap.is_satb_worker_spawned());
        heaps.push(heap);
    }
    drop(heaps);

    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 32 * ONE_MIB,
        nursery_semi_space_bytes: ONE_MIB,
        tenure_age: 2,
    })?;
    let root = heap.mutate(|mut scope| {
        let cell = scope.alloc(42_u64)?;
        scope.root(cell)
    })?;
    assert!(!heap.is_satb_worker_spawned());

    heap.begin_major_collection_incremental()?;
    let _ = heap.process_main_thread_marking_budget(usize::MAX)?;
    let _ = heap.finish_major_remark()?;
    let _ = heap.sweep_major()?;
    assert!(!heap.is_satb_worker_spawned());
    let ptr = root
        .compressed()
        .ok_or(ae_gc::GcError::InvalidConfiguration("missing root ptr"))?;
    assert_eq!(*heap.read_cell::<u64>(ptr)?, 42);

    // Concurrent cycle spawns the worker once and reuses it across cycles.
    heap.begin_major_collection()?;
    assert!(heap.is_satb_worker_spawned());
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;
    let _ = heap.finish_major_remark()?;
    let _ = heap.sweep_major()?;

    heap.begin_major_collection()?;
    assert!(heap.is_satb_worker_spawned());
    heap.wait_for_concurrent_marking();
    let _ = heap.process_main_thread_marking()?;
    let _ = heap.finish_major_remark()?;
    let _ = heap.sweep_major()?;
    heap.audit_invariants()
        .map_err(|v| format!("audit failed: {v:?}"))?;
    Ok(())
}
