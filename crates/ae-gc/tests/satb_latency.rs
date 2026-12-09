#![allow(unsafe_code)]

//! Isolated SATB pause-latency probe.
//!
//! This test measures the stop-the-world pause of the concurrent marking
//! cycle. It lives in its own integration-test binary so the measurement is
//! not disturbed by the forty-odd unrelated GC tests that share
//! `tests/smoke.rs`; cargo runs test binaries sequentially, while tests inside
//! one binary run in parallel threads on the same machine.
//!
//! Spec: SPEC.md §9 (main-thread pause limited to root scan) and §14.

use std::error::Error;
use std::fs;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use ae_gc::{
    Gc, GcBarrierToken, GcConfig, GcError, GcField, GcHeap, InvariantViolation, PointerUpdater,
    Trace, Tracer,
};

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Debug)]
struct Node {
    child: GcField<Node>,
    /// Allocation payload; the pause probe never reads it, but distinct
    /// values keep the allocations from being folded by the optimizer.
    #[allow(dead_code)]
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

fn audit(heap: &GcHeap) -> Result<(), InvariantViolation> {
    heap.audit_invariants()
        .map_err(|violations| InvariantViolation::new(format!("audit violations: {violations:?}")))
}

#[test]
fn concurrent_satb_p99_stw_pause_is_below_half_millisecond() -> TestResult {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 256 * 1024 * 1024,
        nursery_semi_space_bytes: 2 * 1024 * 1024,
        tenure_age: 2,
    })?;

    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let mut previous = None;
        for index in 0..400 {
            let node = scope.alloc_with(|edges| Node::with_child(index, previous, edges))?;
            previous = Some(node);
        }
        let chain_head = previous.ok_or(GcError::InvalidConfiguration("empty mark chain"))?;
        scope.root(chain_head)
    })?;

    for cycle in 0..60_u64 {
        heap.begin_major_collection()?;
        heap.mutate(|mut scope| -> Result<(), GcError> {
            let chain_head = scope.handle_from_root(&root)?;
            if let Some(child) = scope.read_field(chain_head, |node| &node.child)? {
                scope.write_field(chain_head, |node| &node.child, None)?;
                scope.write_field(chain_head, |node| &node.child, Some(child))?;
            }
            for index in 0..40 {
                let _garbage = scope.alloc(Node::new(cycle * 1000 + index))?;
            }
            Ok(())
        })?;
        heap.wait_for_concurrent_marking();
        let traced_main = heap.process_main_thread_marking()?;
        assert_eq!(traced_main, 0);
        let _remark = heap.finish_major_remark()?;

        // The remark/sweep phase split is real: mutation may resume before lazy sweep.
        heap.mutate(|mut scope| -> Result<(), GcError> {
            let _post_remark = scope.alloc(Node::new(9_000_000 + cycle))?;
            Ok(())
        })?;
        let _sweep = heap.sweep_major()?;
    }

    let stats = heap.stats();
    let p50 = heap.pause_stats().p50();
    let p99 = heap.pause_stats().p99();
    let max = heap.pause_stats().max();
    let samples = heap.pause_stats().count();
    assert!(samples >= 120);
    assert!(stats.concurrent_marked > 0);
    assert!(stats.satb_barrier_hits > 0);
    assert!(
        p99 < Duration::from_micros(500),
        "measured SATB p99 {p99:?} exceeds 0.5 ms (p50 {p50:?}, max {max:?})"
    );
    let evidence_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    fs::create_dir_all(&evidence_dir)?;
    fs::write(
        evidence_dir.join("n07-pause-evidence.txt"),
        format!(
            "cycles=60\npause_samples={samples}\np50_ns={}\np99_ns={}\nmax_ns={}\nconcurrent_marked={}\nsatb_barrier_hits={}\n",
            p50.as_nanos(),
            p99.as_nanos(),
            max.as_nanos(),
            stats.concurrent_marked,
            stats.satb_barrier_hits,
        ),
    )?;
    audit(&heap)?;
    Ok(())
}
