#![allow(unsafe_code)]

//! Isolated SATB pause-latency probe.
//!
//! This test measures the stop-the-world pause of the concurrent marking
//! cycle. It lives in its own integration-test binary so the measurement is
//! not disturbed by the forty-odd unrelated GC tests that share
//! `tests/smoke.rs`; cargo runs test binaries sequentially, while tests inside
//! one binary run in parallel threads on the same machine.
//!
//! On a virtualized host the hypervisor can take 10 ms from a busy loop at a
//! stroke, which is host time, not an engine pause. Each collection cycle is
//! therefore classified with [`ae_base::host_timing`] readings at the grain
//! of the cycle: pauses count only from cycles in which the measuring thread
//! stayed on one CPU, that CPU recorded no steal, the thread's scheduler run
//! delay stayed small, and no steal anywhere landed inside the two
//! stop-the-world windows (the Initial Mark window waits for the marker
//! thread, whose CPU is unknown). Cycles neighbouring a steal increment
//! within one coarse tick are dropped too. The cycle loop runs until enough
//! clean samples exist; the 0.5 ms p99 limit itself is unchanged, and when a
//! disturbed host never yields the samples the test fails as
//! "host unfit for timing" instead of blaming the engine.
//!
//! Spec: SPEC.md §9 (main-thread pause limited to root scan) and §14.

use std::error::Error;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ae_base::host_timing::{STEAL_TICK, ThreadCpuReading, verdict_between};
use ae_gc::{
    Gc, GcBarrierToken, GcConfig, GcError, GcField, GcHeap, InvariantViolation, PointerUpdater,
    Trace, Tracer,
};

type TestResult = Result<(), Box<dyn Error>>;

/// Arms the gate's negative control: while set, tracing the sentinel node
/// sleeps [`CONTROL_PAUSE`] on whichever thread traces it. The sentinel is
/// the chain head itself: its unlink/relink each cycle records it as a
/// SATB-mutated owner, and Final Remark re-traces every mutated owner on
/// the main thread — inside the measured pause window, with no hook in the
/// engine.
static SLOW_TRACE: AtomicBool = AtomicBool::new(false);
/// Payload value marking the sentinel node.
const SENTINEL: u64 = u64::MAX;
/// The artificial engine-side pause the negative control injects.
const CONTROL_PAUSE: Duration = Duration::from_millis(1);

#[derive(Debug)]
struct Node {
    child: GcField<Node>,
    /// Allocation payload; the pause probe never reads it, but distinct
    /// values keep the allocations from being folded by the optimizer.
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
        if SLOW_TRACE.load(Ordering::Relaxed) && self.value.load(Ordering::Relaxed) == SENTINEL {
            std::thread::sleep(CONTROL_PAUSE);
        }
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

/// The gate's limit. Unchanged: it applies to the p99 of all clean samples.
const P99_LIMIT: Duration = Duration::from_micros(500);
/// Clean pause samples required before judging, matching the 120 the gate
/// has always judged (each cycle contributes two: Initial Mark and Remark).
const CLEAN_SAMPLES_NEEDED: usize = 120;
/// What a clean STW window allows the scheduler to delay the measuring
/// thread inside it: essentially nothing — an in-window preemption inflates
/// the window itself. Delay outside the windows (waking from the marking
/// wait, the mutator phases) does not distort the pauses and is not judged.
const WINDOW_DELAY_BUDGET: Duration = Duration::from_micros(100);
/// Bounds on the collection loop; past either, the host is unfit.
const MAX_CYCLES: usize = 3_000;
const MAX_WALL: Duration = Duration::from_secs(90);

/// Why one cycle's pauses cannot be attributed to the engine.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Disturbance {
    /// The host left the cycle alone: its pauses count.
    None,
    /// The measuring thread changed CPU inside an STW window.
    Migrated,
    /// The scheduler held the measuring thread runnable inside a window.
    WindowDelay,
    /// A steal tick landed inside an STW window (any CPU — Initial Mark
    /// blocks on the marker thread, whose CPU is unknown).
    WindowSteal,
    /// The measuring thread's own CPU recorded steal somewhere in the
    /// cycle; the coarse counter may flush window steal late.
    CpuSteal,
    /// A clean cycle within one coarse tick of a steal observation.
    NearSteal,
}

/// One cycle's measurements and host verdict.
struct Cycle {
    begin_pause: Duration,
    remark_pause: Duration,
    ended: Instant,
    disturbance: Disturbance,
}

struct Collected {
    clean_ns: Vec<u64>,
    cycles: usize,
    dropped: usize,
    migrated: usize,
    window_delay: usize,
    steal: usize,
    concurrent_marked: u64,
    satb_barrier_hits: u64,
}

/// One cycle's raw measurements: the two pause wall times and the four
/// host readings bracketing them.
struct MeasuredCycle {
    begin_pause: Duration,
    remark_pause: Duration,
    before_begin: ThreadCpuReading,
    after_begin: ThreadCpuReading,
    before_remark: ThreadCpuReading,
    after_remark: ThreadCpuReading,
}

/// Runs one concurrent collection cycle and measures its two STW windows.
fn run_cycle(
    heap: &mut GcHeap,
    root: &ae_gc::Root<Node>,
    cycle_index: u64,
) -> Result<MeasuredCycle, Box<dyn Error>> {
    let before_begin = ThreadCpuReading::now();
    let begin_at = Instant::now();
    heap.begin_major_collection()?;
    let begin_pause = begin_at.elapsed();
    let after_begin = ThreadCpuReading::now();

    heap.mutate(|mut scope| -> Result<(), GcError> {
        for index in 0..40 {
            let _garbage = scope.alloc(Node::new(1_000_000 + cycle_index * 1000 + index))?;
        }
        Ok(())
    })?;
    heap.wait_for_concurrent_marking();
    // The unlink/relink records the chain head as a SATB-mutated owner, so
    // Final Remark re-traces it on this thread inside the measured window.
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let chain_head = scope.handle_from_root(root)?;
        if let Some(child) = scope.read_field(chain_head, |node| &node.child)? {
            scope.write_field(chain_head, |node| &node.child, None)?;
            scope.write_field(chain_head, |node| &node.child, Some(child))?;
        }
        Ok(())
    })?;
    let traced_main = heap.process_main_thread_marking()?;
    assert_eq!(traced_main, 0);

    let before_remark = ThreadCpuReading::now();
    let remark_at = Instant::now();
    let _remark = heap.finish_major_remark()?;
    let remark_pause = remark_at.elapsed();
    let after_remark = ThreadCpuReading::now();

    // The remark/sweep phase split is real: mutation may resume before lazy sweep.
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let _post_remark = scope.alloc(Node::new(9_000_000 + cycle_index))?;
        Ok(())
    })?;
    let _sweep = heap.sweep_major()?;
    Ok(MeasuredCycle {
        begin_pause,
        remark_pause,
        before_begin,
        after_begin,
        before_remark,
        after_remark,
    })
}

/// The verdicts are taken at the grain of what is measured: the two STW
/// windows. Inside a window nothing may disturb the thread (migration,
/// own-CPU steal, run delay), and no steal may land anywhere — Initial Mark
/// blocks on the marker thread, whose descheduling the measuring thread's
/// own counters cannot show. Whole-cycle own-CPU steal also dirties the
/// cycle, because the coarse counter may flush a window's steal late.
fn classify(measured: &MeasuredCycle) -> Disturbance {
    let whole = verdict_between(&measured.before_begin, &measured.after_remark);
    let begin_window = verdict_between(&measured.before_begin, &measured.after_begin);
    let remark_window = verdict_between(&measured.before_remark, &measured.after_remark);
    let budget_ns = u64::try_from(WINDOW_DELAY_BUDGET.as_nanos()).unwrap_or(u64::MAX);
    let window_steal = begin_window.cpu_steal_ticks > 0
        || remark_window.cpu_steal_ticks > 0
        || begin_window.total_steal_ticks > 0
        || remark_window.total_steal_ticks > 0;
    if window_steal {
        Disturbance::WindowSteal
    } else if whole.cpu_steal_ticks > 0 {
        Disturbance::CpuSteal
    } else if begin_window.migrated || remark_window.migrated {
        Disturbance::Migrated
    } else if begin_window.run_delay_ns > budget_ns || remark_window.run_delay_ns > budget_ns {
        Disturbance::WindowDelay
    } else {
        Disturbance::None
    }
}

/// Builds a fresh heap and runs collection cycles until
/// `CLEAN_SAMPLES_NEEDED` pauses from undisturbed cycles exist (or the
/// bounds run out). Pauses are the wall time of the engine's two STW calls,
/// bracketed by host readings; `slow` arms the negative control.
fn collect_clean_pauses(slow: bool) -> Result<Collected, Box<dyn Error>> {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 256 * 1024 * 1024,
        nursery_semi_space_bytes: 2 * 1024 * 1024,
        tenure_age: 2,
    })?;

    let root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let mut previous = None;
        for index in 0..400 {
            // The chain head carries the sentinel payload: its unlink and
            // relink each cycle record it as a SATB-mutated owner, and
            // Final Remark re-traces mutated owners on the main thread
            // inside the measured window.
            let value = if index == 399 { SENTINEL } else { index };
            let node = scope.alloc_with(|edges| Node::with_child(value, previous, edges))?;
            previous = Some(node);
        }
        let chain_head = previous.ok_or(GcError::InvalidConfiguration("empty mark chain"))?;
        scope.root(chain_head)
    })?;
    SLOW_TRACE.store(slow, Ordering::Relaxed);

    let started = Instant::now();
    let mut cycles: Vec<Cycle> = Vec::new();
    let mut clean_samples = 0_usize;
    // A small surplus absorbs the clean cycles the coarse-tick neighbour
    // rule drops after the fact.
    while clean_samples < CLEAN_SAMPLES_NEEDED + 16
        && cycles.len() < MAX_CYCLES
        && started.elapsed() < MAX_WALL
    {
        let cycle_index = u64::try_from(cycles.len()).unwrap_or(u64::MAX);
        let measured = run_cycle(&mut heap, &root, cycle_index)?;
        let disturbance = classify(&measured);
        let (begin_pause, remark_pause) = (measured.begin_pause, measured.remark_pause);
        let ended = Instant::now();
        if disturbance == Disturbance::None {
            clean_samples += 2;
        }
        // The steal counters are one coarse tick granular: an increment
        // observed now may describe steal from up to one tick in the past,
        // so a steal observation also taints still-clean earlier cycles
        // within that margin, and the loop keeps collecting until enough
        // genuinely clean samples exist.
        if matches!(
            disturbance,
            Disturbance::WindowSteal | Disturbance::CpuSteal
        ) {
            for earlier in cycles.iter_mut().rev() {
                if ended.duration_since(earlier.ended) > STEAL_TICK {
                    break;
                }
                if earlier.disturbance == Disturbance::None {
                    earlier.disturbance = Disturbance::NearSteal;
                    clean_samples = clean_samples.saturating_sub(2);
                }
            }
        }
        cycles.push(Cycle {
            begin_pause,
            remark_pause,
            ended,
            disturbance,
        });
    }
    SLOW_TRACE.store(false, Ordering::Relaxed);

    let mut clean_ns = Vec::new();
    let mut dropped = 0_usize;
    for cycle in &cycles {
        if cycle.disturbance != Disturbance::None {
            dropped += 1;
            continue;
        }
        clean_ns.push(u64::try_from(cycle.begin_pause.as_nanos()).unwrap_or(u64::MAX));
        clean_ns.push(u64::try_from(cycle.remark_pause.as_nanos()).unwrap_or(u64::MAX));
    }

    let stats = heap.stats();
    audit(&heap)?;
    Ok(Collected {
        clean_ns,
        cycles: cycles.len(),
        dropped,
        migrated: count_of(&cycles, Disturbance::Migrated),
        window_delay: count_of(&cycles, Disturbance::WindowDelay),
        steal: count_of(&cycles, Disturbance::WindowSteal)
            + count_of(&cycles, Disturbance::CpuSteal)
            + count_of(&cycles, Disturbance::NearSteal),
        concurrent_marked: stats.concurrent_marked,
        satb_barrier_hits: stats.satb_barrier_hits,
    })
}

/// The `numerator/denominator` percentile of `samples` (ceiling rank), in
/// integer arithmetic.
fn count_of(cycles: &[Cycle], disturbance: Disturbance) -> usize {
    cycles
        .iter()
        .filter(|cycle| cycle.disturbance == disturbance)
        .count()
}

fn percentile(samples: &mut [u64], numerator: usize, denominator: usize) -> Duration {
    samples.sort_unstable();
    let Some(last) = samples.len().checked_sub(1) else {
        return Duration::ZERO;
    };
    let rank = (last * numerator).div_ceil(denominator);
    Duration::from_nanos(samples[rank.min(last)])
}

#[test]
fn concurrent_satb_p99_stw_pause_is_below_half_millisecond() -> TestResult {
    let collected = collect_clean_pauses(false)?;
    let mut samples = collected.clean_ns.clone();
    if samples.len() < CLEAN_SAMPLES_NEEDED {
        return Err(format!(
            "host unfit for timing: only {} of {CLEAN_SAMPLES_NEEDED} clean pause samples in {} cycles ({} dropped: {} migrated, {} window delay, {} steal or near steal) within the bounds",
            samples.len(),
            collected.cycles,
            collected.dropped,
            collected.migrated,
            collected.window_delay,
            collected.steal,
        )
        .into());
    }
    assert!(collected.concurrent_marked > 0);
    assert!(collected.satb_barrier_hits > 0);
    let p50 = percentile(&mut samples, 50, 100);
    let p99 = percentile(&mut samples, 99, 100);
    let max = Duration::from_nanos(samples.last().copied().unwrap_or(0));
    assert!(
        p99 < P99_LIMIT,
        "measured SATB p99 {p99:?} exceeds 0.5 ms (p50 {p50:?}, max {max:?}) over {} clean samples ({} of {} cycles dropped as host-disturbed)",
        samples.len(),
        collected.dropped,
        collected.cycles,
    );

    // Negative control (anti-gaming: a gate without a deliberate break is
    // unmeasured): a 1 ms pause inside the engine's own Remark window —
    // injected purely from the test side through a slow-tracing node — must
    // fail this same judgement on its clean samples.
    let control = collect_clean_pauses(true)?;
    let mut control_samples = control.clean_ns.clone();
    if control_samples.len() < 40 {
        return Err(format!(
            "host unfit for timing: only {} clean negative-control samples in {} cycles",
            control_samples.len(),
            control.cycles,
        )
        .into());
    }
    let control_p99 = percentile(&mut control_samples, 99, 100);
    assert!(
        control_p99 >= P99_LIMIT,
        "a {CONTROL_PAUSE:?} pause injected inside the STW window must trip the gate, measured p99 {control_p99:?}"
    );

    let evidence_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    fs::create_dir_all(&evidence_dir)?;
    fs::write(
        evidence_dir.join("n07-pause-evidence.txt"),
        format!(
            "cycles={}\ncycles_dropped_host_disturbed={}\nclean_pause_samples={}\np50_ns={}\np99_ns={}\nmax_ns={}\nconcurrent_marked={}\nsatb_barrier_hits={}\nnegative_control_p99_ns={}\n",
            collected.cycles,
            collected.dropped,
            samples.len(),
            p50.as_nanos(),
            p99.as_nanos(),
            max.as_nanos(),
            collected.concurrent_marked,
            collected.satb_barrier_hits,
            control_p99.as_nanos(),
        ),
    )?;
    Ok(())
}
