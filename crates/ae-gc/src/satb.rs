//! Concurrent Snapshot-At-The-Beginning (SATB) marking coordinator and pause telemetry.
//!
//! Spec: SPEC.md §9 (Concurrent SATB Marking, target p99 STW pause < 0.5 ms).
//!
//! A persistent background marker thread drains the Gray worklist and SATB pre-write
//! buffers concurrently with mutator execution across `T: Trace + Sync` heap objects
//! using lock-free epoch-stamped tri-color mark words in Trusted Space.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::cage::{CageMapping, CompressedPtr};
use crate::rooting::Tracer;
use crate::trusted_space::{ConcurrentCellDirectory, MarkSlab};

const WORKER_BATCH_SIZE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerState {
    Idle,
    Running { epoch: u32 },
    Shutdown,
}

struct WorkerControl {
    state: WorkerState,
    in_flight: bool,
}

/// Shared synchronization state between `GcHeap` and its concurrent SATB background marker thread.
pub(crate) struct SatbShared {
    active: AtomicBool,
    pause_requested: AtomicBool,
    epoch: AtomicU32,
    satb_buffer: Mutex<Vec<CompressedPtr>>,
    gray_queue: Mutex<VecDeque<CompressedPtr>>,
    mutator_gray_queue: Mutex<VecDeque<CompressedPtr>>,
    marked_concurrently: AtomicU64,
    satb_barrier_hits: AtomicU64,
    control: Mutex<WorkerControl>,
    wake_worker: Condvar,
    worker_quiescent: Condvar,
    mapping: Arc<CageMapping>,
    mark_slab: Arc<MarkSlab>,
    directory: Arc<ConcurrentCellDirectory>,
}

impl fmt::Debug for SatbShared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SatbShared")
            .field("active", &self.active.load(Ordering::Relaxed))
            .field("epoch", &self.epoch.load(Ordering::Relaxed))
            .field(
                "marked_concurrently",
                &self.marked_concurrently.load(Ordering::Relaxed),
            )
            .field(
                "satb_barrier_hits",
                &self.satb_barrier_hits.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl SatbShared {
    fn run_worker_loop(shared: &Arc<Self>) {
        let mut local_gray: Vec<CompressedPtr> = Vec::with_capacity(WORKER_BATCH_SIZE);
        let mut scratch_children: Vec<CompressedPtr> = Vec::with_capacity(64);

        loop {
            let epoch = {
                let Ok(mut ctrl) = shared.control.lock() else {
                    return;
                };
                loop {
                    match ctrl.state {
                        WorkerState::Shutdown => {
                            ctrl.in_flight = false;
                            shared.worker_quiescent.notify_all();
                            return;
                        }
                        WorkerState::Running { epoch }
                            if !shared.pause_requested.load(Ordering::Acquire) =>
                        {
                            ctrl.in_flight = true;
                            break epoch;
                        }
                        WorkerState::Idle | WorkerState::Running { .. } => {
                            ctrl.in_flight = false;
                            shared.worker_quiescent.notify_all();
                            let Ok(next_ctrl) = shared.wake_worker.wait(ctrl) else {
                                return;
                            };
                            ctrl = next_ctrl;
                        }
                    }
                }
            };

            // Drain gray & SATB work in batches until paused, shut down, or empty.
            loop {
                if shared.pause_requested.load(Ordering::Acquire) {
                    break;
                }

                local_gray.clear();
                {
                    let Ok(mut gray) = shared.gray_queue.lock() else {
                        break;
                    };
                    for _ in 0..WORKER_BATCH_SIZE {
                        let Some(ptr) = gray.pop_front() else {
                            break;
                        };
                        local_gray.push(ptr);
                    }
                }

                if local_gray.is_empty() {
                    // Drain any pre-write SATB pointers captured by mutator barriers.
                    let mut satb_drained = Vec::new();
                    if let Ok(mut satb) = shared.satb_buffer.lock()
                        && !satb.is_empty()
                    {
                        std::mem::swap(&mut satb_drained, &mut *satb);
                    }
                    for ptr in satb_drained {
                        if let Some(info) = shared.directory.get(ptr)
                            && shared.mark_slab.try_mark_gray(info.mark_slot, epoch)
                        {
                            local_gray.push(ptr);
                        }
                    }
                }

                if local_gray.is_empty() {
                    // Mark cycle drained for now; transition worker back to Idle.
                    if let Ok(mut ctrl) = shared.control.lock() {
                        if ctrl.state == (WorkerState::Running { epoch }) {
                            ctrl.state = WorkerState::Idle;
                        }
                        ctrl.in_flight = false;
                        shared.worker_quiescent.notify_all();
                    }
                    break;
                }

                let mut newly_gray: Vec<CompressedPtr> = Vec::new();
                let mut local_mutator_gray: Vec<CompressedPtr> = Vec::new();
                let mut scanned_count: u64 = 0;

                for &ptr in &local_gray {
                    if shared.pause_requested.load(Ordering::Acquire) {
                        newly_gray.push(ptr);
                        continue;
                    }
                    let Some(info) = shared.directory.get(ptr) else {
                        continue;
                    };
                    let Some(trace_sync) = info.trace_sync else {
                        // `!Sync` object: hand back to mutator thread for safe main-thread tracing.
                        local_mutator_gray.push(ptr);
                        continue;
                    };

                    scratch_children.clear();
                    let mut tracer = Tracer::new(&mut scratch_children);
                    trace_sync(&shared.mapping, ptr, &mut tracer);

                    for &child in &scratch_children {
                        if let Some(child_info) = shared.directory.get(child)
                            && shared.mark_slab.try_mark_gray(child_info.mark_slot, epoch)
                        {
                            newly_gray.push(child);
                        }
                    }

                    shared.mark_slab.mark_black(info.mark_slot, epoch);
                    scanned_count += 1;
                }

                if scanned_count > 0 {
                    shared
                        .marked_concurrently
                        .fetch_add(scanned_count, Ordering::Relaxed);
                }

                if !newly_gray.is_empty()
                    && let Ok(mut gray) = shared.gray_queue.lock()
                {
                    gray.extend(newly_gray);
                }

                if !local_mutator_gray.is_empty()
                    && let Ok(mut mgray) = shared.mutator_gray_queue.lock()
                {
                    mgray.extend(local_mutator_gray);
                }
            }

            // Guarantee quiescence signal when breaking out due to pause request.
            if let Ok(mut ctrl) = shared.control.lock() {
                ctrl.in_flight = false;
                shared.worker_quiescent.notify_all();
            }
        }
    }
}

/// Summary statistics for stop-the-world (STW) GC pauses.
#[derive(Debug, Clone, Default)]
pub struct PauseStats {
    samples_ns: Vec<u64>,
}

impl PauseStats {
    /// Creates an empty pause recorder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            samples_ns: Vec::new(),
        }
    }

    /// Records a single STW pause duration.
    pub fn record(&mut self, duration: Duration) {
        let ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.samples_ns.push(ns);
    }

    /// Total number of recorded STW pauses.
    #[must_use]
    pub fn count(&self) -> usize {
        self.samples_ns.len()
    }

    /// Maximum observed STW pause duration.
    #[must_use]
    pub fn max(&self) -> Duration {
        self.samples_ns
            .iter()
            .copied()
            .max()
            .map_or(Duration::ZERO, Duration::from_nanos)
    }

    /// Percentile pause duration (e.g., `0.99` for p99, `0.50` for median).
    #[must_use]
    pub fn percentile(&self, quantile: f64) -> Duration {
        if self.samples_ns.is_empty() {
            return Duration::ZERO;
        }
        let mut sorted = self.samples_ns.clone();
        sorted.sort_unstable();
        let clamped = quantile.clamp(0.0, 1.0);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let idx = ((sorted.len().saturating_sub(1)) as f64 * clamped).ceil() as usize;
        Duration::from_nanos(sorted[idx.min(sorted.len() - 1)])
    }

    /// Convenience helper returning p99 STW pause duration.
    #[must_use]
    pub fn p99(&self) -> Duration {
        self.percentile(0.99)
    }

    /// Convenience helper returning p50 (median) STW pause duration.
    #[must_use]
    pub fn p50(&self) -> Duration {
        self.percentile(0.50)
    }
}

/// Manages the persistent concurrent SATB marking worker thread and pre-write SATB logs.
pub(crate) struct SatbCoordinator {
    shared: Arc<SatbShared>,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for SatbCoordinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SatbCoordinator")
            .field("shared", &self.shared)
            .field("worker_spawned", &self.worker.is_some())
            .finish()
    }
}

impl SatbCoordinator {
    pub(crate) fn new(
        mapping: Arc<CageMapping>,
        mark_slab: Arc<MarkSlab>,
        directory: Arc<ConcurrentCellDirectory>,
    ) -> Self {
        let shared = Arc::new(SatbShared {
            active: AtomicBool::new(false),
            pause_requested: AtomicBool::new(false),
            epoch: AtomicU32::new(0),
            satb_buffer: Mutex::new(Vec::new()),
            gray_queue: Mutex::new(VecDeque::new()),
            mutator_gray_queue: Mutex::new(VecDeque::new()),
            marked_concurrently: AtomicU64::new(0),
            satb_barrier_hits: AtomicU64::new(0),
            control: Mutex::new(WorkerControl {
                state: WorkerState::Idle,
                in_flight: false,
            }),
            wake_worker: Condvar::new(),
            worker_quiescent: Condvar::new(),
            mapping,
            mark_slab,
            directory,
        });

        let thread_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("ae-gc-satb-marker".to_owned())
            .spawn(move || SatbShared::run_worker_loop(&thread_shared))
            .ok();

        Self { shared, worker }
    }

    /// Returns `true` if a concurrent SATB marking cycle is currently active.
    pub(crate) fn is_active(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }

    /// Returns the active marking epoch (or latest completed epoch).
    pub(crate) fn current_epoch(&self) -> u32 {
        self.shared.epoch.load(Ordering::Acquire)
    }

    /// Advances to a fresh marking epoch (O(1) implicit White reset across the entire heap!).
    pub(crate) fn next_epoch(&self) -> u32 {
        let prev = self.shared.epoch.fetch_add(1, Ordering::AcqRel);
        let next = prev.wrapping_add(1);
        if next == 0 {
            self.shared.epoch.store(1, Ordering::Release);
            1
        } else {
            next
        }
    }

    /// Records an overwritten old reference in the SATB pre-write buffer during active marking.
    pub(crate) fn record_pre_write(&self, old_ptr: CompressedPtr) {
        if old_ptr.is_null() || !self.shared.active.load(Ordering::Acquire) {
            return;
        }
        self.shared.satb_barrier_hits.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut buf) = self.shared.satb_buffer.lock() {
            buf.push(old_ptr);
        }
    }

    /// Records a resurrected weak referent during active SATB marking (read barrier).
    pub(crate) fn record_weak_resurrection(&self, ptr: CompressedPtr) {
        self.record_pre_write(ptr);
    }

    /// Starts a concurrent SATB mark cycle and wakes the background marker thread.
    pub(crate) fn start_cycle(&self, epoch: u32, initial_gray: Vec<CompressedPtr>) {
        self.shared.pause_requested.store(false, Ordering::Release);
        if let Ok(mut gray) = self.shared.gray_queue.lock() {
            gray.clear();
            gray.extend(initial_gray);
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            mgray.clear();
        }
        if let Ok(mut satb) = self.shared.satb_buffer.lock() {
            satb.clear();
        }
        self.shared.active.store(true, Ordering::Release);

        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.state = WorkerState::Running { epoch };
            self.shared.wake_worker.notify_one();
        }
    }

    /// Pauses the background marker thread until it reaches quiescence (required before `&mut T`
    /// access or STW relocation/sweep to uphold Rust exclusive-aliasing guarantees).
    pub(crate) fn pause_worker(&self) {
        self.shared.pause_requested.store(true, Ordering::Release);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            while ctrl.in_flight {
                let Ok(next) = self.shared.worker_quiescent.wait(ctrl) else {
                    break;
                };
                ctrl = next;
            }
        }
    }

    /// Resumes the background marker thread if an active SATB marking cycle is still running.
    pub(crate) fn resume_worker_if_active(&self) {
        if !self.shared.active.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        self.shared.pause_requested.store(false, Ordering::Release);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.state = WorkerState::Running { epoch };
            self.shared.wake_worker.notify_one();
        }
    }

    /// Waits for the background marker thread to finish draining its current gray worklist.
    pub(crate) fn wait_until_idle(&self) {
        if self.worker.is_none() {
            return;
        }
        if let Ok(mut ctrl) = self.shared.control.lock() {
            while matches!(ctrl.state, WorkerState::Running { .. }) || ctrl.in_flight {
                let Ok(next) = self.shared.worker_quiescent.wait(ctrl) else {
                    break;
                };
                ctrl = next;
            }
        }
    }

    /// Drains all remaining gray, mutator-gray, and SATB pre-write pointers for Final Remark.
    pub(crate) fn drain_remaining_for_remark(&self) -> (Vec<CompressedPtr>, Vec<CompressedPtr>) {
        self.pause_worker();

        let mut remaining_gray = Vec::new();
        if let Ok(mut gray) = self.shared.gray_queue.lock() {
            remaining_gray.extend(gray.drain(..));
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            remaining_gray.extend(mgray.drain(..));
        }

        let mut satb_entries = Vec::new();
        if let Ok(mut satb) = self.shared.satb_buffer.lock() {
            std::mem::swap(&mut satb_entries, &mut *satb);
        }

        (remaining_gray, satb_entries)
    }

    /// Ends the active SATB marking cycle after Final Remark completes.
    pub(crate) fn finish_cycle(&self) {
        self.shared.active.store(false, Ordering::Release);
        self.shared.pause_requested.store(false, Ordering::Release);
        if let Ok(mut ctrl) = self.shared.control.lock()
            && matches!(ctrl.state, WorkerState::Running { .. })
        {
            ctrl.state = WorkerState::Idle;
        }
    }

    /// Total objects traced concurrently on the background worker thread across the heap's lifetime.
    pub(crate) fn marked_concurrently_count(&self) -> u64 {
        self.shared.marked_concurrently.load(Ordering::Relaxed)
    }

    /// Total pre-write SATB barrier captures across the heap's lifetime.
    pub(crate) fn satb_barrier_hits(&self) -> u64 {
        self.shared.satb_barrier_hits.load(Ordering::Relaxed)
    }
}

impl Drop for SatbCoordinator {
    fn drop(&mut self) {
        self.shared.pause_requested.store(true, Ordering::Release);
        self.shared.active.store(false, Ordering::Release);
        if let Ok(mut ctrl) = self.shared.control.lock() {
            ctrl.state = WorkerState::Shutdown;
            self.shared.wake_worker.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
