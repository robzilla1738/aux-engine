//! Concurrent Snapshot-At-The-Beginning (SATB) marking coordinator and pause telemetry.
//!
//! Spec: SPEC.md §9 (Concurrent SATB Marking, target p99 STW pause < 0.5 ms).
//!
//! A persistent background marker thread drains the Gray worklist and SATB pre-write
//! buffers concurrently with mutator execution across `T: Trace + Sync` heap objects
//! using lock-free epoch-stamped tri-color mark words in Trusted Space.

use std::collections::VecDeque;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::cage::{CageMapping, CompressedPtr};
use crate::forwarding::ForwardingTable;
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

/// Bounded spin iterations before `pause_worker` sleeps in the kernel.
///
/// The worker yields within one object trace once `pause_requested` is latched, so a
/// quiescing worker is typically observable within microseconds of its own CPU time;
/// spinning briefly avoids a futex sleep/wakeup round trip on the STW path and only
/// falls back to the condvar when the worker is descheduled longer.
const PAUSE_SPIN_ITERATIONS: u32 = 256;

/// Shared synchronization state between `GcHeap` and its concurrent SATB background marker thread.
pub(crate) struct SatbShared {
    active: AtomicBool,
    mutator_only: AtomicBool,
    pause_requested: AtomicBool,
    epoch: AtomicU32,
    satb_buffer: Mutex<Vec<CompressedPtr>>,
    gray_queue: Mutex<VecDeque<CompressedPtr>>,
    mutator_gray_queue: Mutex<VecDeque<CompressedPtr>>,
    marked_concurrently: AtomicU64,
    satb_barrier_hits: AtomicU64,
    trace_panics: AtomicU64,
    control: Mutex<WorkerControl>,
    /// Lock-free mirror of [`WorkerControl::in_flight`] for the STW pause fast path.
    /// Every mutation of the guarded flag stores this atomically under the same lock,
    /// so an `Acquire` load that observes `false` followed by a re-check under the
    /// control lock is a sound quiescence proof (see `pause_worker`).
    in_flight: AtomicBool,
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

#[derive(Debug, Default)]
struct BatchScan {
    newly_gray: Vec<CompressedPtr>,
    mutator_gray: Vec<CompressedPtr>,
    scanned_count: u64,
}

impl SatbShared {
    /// Sets the guarded in-flight flag and its lock-free mirror together.
    ///
    /// Must be called with the control lock held; the `Release` store pairs with the
    /// `Acquire` fast-path load in `pause_worker` (see the mirror's docs).
    fn set_in_flight(shared: &Arc<Self>, ctrl: &mut WorkerControl, value: bool) {
        ctrl.in_flight = value;
        shared.in_flight.store(value, Ordering::Release);
    }

    fn run_worker_loop(shared: &Arc<Self>) {
        let mut local_gray: Vec<CompressedPtr> = Vec::with_capacity(WORKER_BATCH_SIZE);
        let mut scratch_children: Vec<CompressedPtr> = Vec::with_capacity(64);

        loop {
            let Some(epoch) = Self::wait_for_epoch(shared) else {
                return;
            };

            loop {
                if shared.pause_requested.load(Ordering::Acquire) {
                    break;
                }
                local_gray.clear();
                Self::pop_gray_batch(shared, &mut local_gray);
                if local_gray.is_empty() {
                    Self::promote_satb_buffer_to_gray(shared, epoch, &mut local_gray);
                }
                if local_gray.is_empty() {
                    Self::mark_worker_idle(shared, epoch);
                    break;
                }

                let scan = Self::scan_gray_batch(shared, epoch, &local_gray, &mut scratch_children);
                if scan.scanned_count > 0 {
                    shared
                        .marked_concurrently
                        .fetch_add(scan.scanned_count, Ordering::Relaxed);
                }
                Self::enqueue_scan_results(shared, scan);
            }

            // Guarantee quiescence signal when breaking out due to pause request.
            if let Ok(mut ctrl) = shared.control.lock() {
                Self::set_in_flight(shared, &mut ctrl, false);
                shared.worker_quiescent.notify_all();
            }
        }
    }

    fn wait_for_epoch(shared: &Arc<Self>) -> Option<u32> {
        let Ok(mut ctrl) = shared.control.lock() else {
            return None;
        };
        loop {
            match ctrl.state {
                WorkerState::Shutdown => {
                    Self::set_in_flight(shared, &mut ctrl, false);
                    shared.worker_quiescent.notify_all();
                    return None;
                }
                WorkerState::Running { epoch }
                    if !shared.pause_requested.load(Ordering::Acquire) =>
                {
                    Self::set_in_flight(shared, &mut ctrl, true);
                    return Some(epoch);
                }
                WorkerState::Idle | WorkerState::Running { .. } => {
                    Self::set_in_flight(shared, &mut ctrl, false);
                    shared.worker_quiescent.notify_all();
                    let Ok(next_ctrl) = shared.wake_worker.wait(ctrl) else {
                        return None;
                    };
                    ctrl = next_ctrl;
                }
            }
        }
    }

    fn pop_gray_batch(shared: &Arc<Self>, local_gray: &mut Vec<CompressedPtr>) {
        let Ok(mut gray) = shared.gray_queue.lock() else {
            return;
        };
        for _ in 0..WORKER_BATCH_SIZE {
            let Some(ptr) = gray.pop_front() else {
                break;
            };
            local_gray.push(ptr);
        }
    }

    fn promote_satb_buffer_to_gray(
        shared: &Arc<Self>,
        epoch: u32,
        local_gray: &mut Vec<CompressedPtr>,
    ) {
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

    fn mark_worker_idle(shared: &Arc<Self>, epoch: u32) {
        if let Ok(mut ctrl) = shared.control.lock() {
            if ctrl.state == (WorkerState::Running { epoch }) {
                ctrl.state = WorkerState::Idle;
            }
            Self::set_in_flight(shared, &mut ctrl, false);
            shared.worker_quiescent.notify_all();
        }
    }

    fn scan_gray_batch(
        shared: &Arc<Self>,
        epoch: u32,
        local_gray: &[CompressedPtr],
        scratch_children: &mut Vec<CompressedPtr>,
    ) -> BatchScan {
        let mut scan = BatchScan::default();
        for &ptr in local_gray {
            if shared.pause_requested.load(Ordering::Acquire) {
                scan.newly_gray.push(ptr);
                continue;
            }
            let Some(info) = shared.directory.get(ptr) else {
                continue;
            };
            let Some(trace_sync) = info.trace_sync else {
                scan.mutator_gray.push(ptr);
                continue;
            };

            scratch_children.clear();
            let trace_result = catch_unwind(AssertUnwindSafe(|| {
                let mut tracer = Tracer::new(scratch_children);
                trace_sync(&shared.mapping, ptr, &mut tracer);
            }));
            if trace_result.is_err() {
                // Unsafe Trace implementations contractually must not panic. If one does, do not
                // kill the persistent worker or loop forever on the same gray object. Discard the
                // partial edge vector, poison telemetry/audit, and conservatively blacken this
                // object; Final Remark's authoritative all-owner rescan repairs missed children.
                scratch_children.clear();
                shared.trace_panics.fetch_add(1, Ordering::Relaxed);
            }
            for &child in scratch_children.iter() {
                if let Some(child_info) = shared.directory.get(child)
                    && shared.mark_slab.try_mark_gray(child_info.mark_slot, epoch)
                {
                    scan.newly_gray.push(child);
                }
            }
            shared.mark_slab.mark_black(info.mark_slot, epoch);
            scan.scanned_count += 1;
        }
        scan
    }

    fn enqueue_scan_results(shared: &Arc<Self>, scan: BatchScan) {
        if !scan.newly_gray.is_empty()
            && let Ok(mut gray) = shared.gray_queue.lock()
        {
            gray.extend(scan.newly_gray);
        }
        if !scan.mutator_gray.is_empty()
            && let Ok(mut mutator_gray) = shared.mutator_gray_queue.lock()
        {
            mutator_gray.extend(scan.mutator_gray);
        }
    }

    fn resume_worker_if_active(&self) {
        // Always release the pause flag so an unwinding caller or inactive cycle can never leave
        // `pause_requested` latched and deadlock subsequent `wait_for_concurrent_marking` calls.
        self.pause_requested.store(false, Ordering::Release);
        if !self.active.load(Ordering::Acquire) || self.mutator_only.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        if let Ok(mut ctrl) = self.control.lock() {
            ctrl.state = WorkerState::Running { epoch };
            self.wake_worker.notify_one();
        }
    }
}

/// RAII guard keeping the concurrent SATB worker paused until dropped.
///
/// Guarantees `pause_requested` is always cleared and the worker resumed on normal return,
/// early `?` error returns, and unwinding panics (for example from a user `SnapshotCodec`).
pub(crate) struct SatbPauseGuard {
    shared: Option<Arc<SatbShared>>,
}

impl Drop for SatbPauseGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared.resume_worker_if_active();
        }
    }
}

/// Maximum retained pause samples so long-running pages never grow telemetry unboundedly.
const MAX_PAUSE_SAMPLES: usize = 4096;

/// Summary statistics for stop-the-world (STW) GC pauses.
#[derive(Debug, Clone, Default)]
pub struct PauseStats {
    samples_ns: Vec<u64>,
    write_index: usize,
    total_count: usize,
    max_ns: u64,
}

impl PauseStats {
    /// Creates an empty pause recorder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            samples_ns: Vec::new(),
            write_index: 0,
            total_count: 0,
            max_ns: 0,
        }
    }

    /// Records a single STW pause duration into a bounded ring buffer.
    pub fn record(&mut self, duration: Duration) {
        let ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.max_ns = self.max_ns.max(ns);
        self.total_count = self.total_count.saturating_add(1);
        if self.samples_ns.len() < MAX_PAUSE_SAMPLES {
            self.samples_ns.push(ns);
        } else {
            self.samples_ns[self.write_index] = ns;
            self.write_index = (self.write_index + 1) % MAX_PAUSE_SAMPLES;
        }
    }

    /// Total number of recorded STW pauses.
    #[must_use]
    pub const fn count(&self) -> usize {
        self.total_count
    }

    /// Maximum observed STW pause duration.
    #[must_use]
    pub const fn max(&self) -> Duration {
        Duration::from_nanos(self.max_ns)
    }

    /// Percentile pause duration (e.g., `0.99` for p99, `0.50` for median).
    #[must_use]
    pub fn percentile(&self, quantile: f64) -> Duration {
        if self.samples_ns.is_empty() {
            return Duration::ZERO;
        }
        let mut sorted = self.samples_ns.clone();
        sorted.sort_unstable();
        let idx = exact_percentile_index(sorted.len(), quantile);
        Duration::from_nanos(sorted[idx])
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

/// Computes `ceil((len - 1) * quantile)` using the exact IEEE-754 rational value of `quantile`.
///
/// This avoids precision-loss and truncating float-to-int casts in pause-percentile telemetry.
/// NaN follows Rust's established float-to-int saturation behavior for the legacy API and maps to 0.
fn exact_percentile_index(len: usize, quantile: f64) -> usize {
    if len <= 1 || quantile.is_nan() || quantile <= 0.0 {
        return 0;
    }
    let last = len - 1;
    if quantile >= 1.0 {
        return last;
    }

    let bits = quantile.to_bits();
    let exponent_bits = (bits >> 52) & 0x7ff;
    let fraction = bits & ((1_u64 << 52) - 1);
    // The early returns above constrain quantile to the open interval (0, 1). Normal inputs
    // therefore have exponent_bits <= 1022, so this subtraction cannot underflow.
    let (mantissa, denominator_shift) = if exponent_bits == 0 {
        (fraction, 1074_u32)
    } else {
        (
            (1_u64 << 52) | fraction,
            u32::try_from(1075_u64 - exponent_bits).unwrap_or(1074),
        )
    };

    let numerator = u128::from(mantissa) * (last as u128);
    if numerator == 0 {
        return 0;
    }
    if denominator_shift >= 128 {
        // Positive but below one integer index after scaling by any representable sample count.
        return 1;
    }
    let denominator = 1_u128 << denominator_shift;
    let ceil = numerator.div_ceil(denominator);
    usize::try_from(ceil).unwrap_or(last).min(last)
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
            mutator_only: AtomicBool::new(false),
            pause_requested: AtomicBool::new(false),
            epoch: AtomicU32::new(0),
            satb_buffer: Mutex::new(Vec::new()),
            gray_queue: Mutex::new(VecDeque::new()),
            mutator_gray_queue: Mutex::new(VecDeque::new()),
            marked_concurrently: AtomicU64::new(0),
            satb_barrier_hits: AtomicU64::new(0),
            trace_panics: AtomicU64::new(0),
            control: Mutex::new(WorkerControl {
                state: WorkerState::Idle,
                in_flight: false,
            }),
            in_flight: AtomicBool::new(false),
            wake_worker: Condvar::new(),
            worker_quiescent: Condvar::new(),
            mapping,
            mark_slab,
            directory,
        });

        Self {
            shared,
            worker: None,
        }
    }

    /// Lazily spawns the persistent concurrent SATB marker thread on first concurrent cycle.
    fn ensure_worker(&mut self) -> Result<(), crate::error::GcError> {
        if self.worker.is_some() {
            return Ok(());
        }
        let thread_shared = Arc::clone(&self.shared);
        let worker = thread::Builder::new()
            .name("ae-gc-satb-marker".to_owned())
            .spawn(move || SatbShared::run_worker_loop(&thread_shared))
            .map_err(crate::error::GcError::WorkerSpawn)?;
        self.worker = Some(worker);
        Ok(())
    }

    /// Returns `true` if the background concurrent SATB marker thread has been spawned.
    pub(crate) const fn is_worker_spawned(&self) -> bool {
        self.worker.is_some()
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
            self.shared.mark_slab.clear_all();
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
        self.shared
            .satb_barrier_hits
            .fetch_add(1, Ordering::Relaxed);
        if let Ok(mut buf) = self.shared.satb_buffer.lock() {
            buf.push(old_ptr);
        }

        // The worker may have become idle after transiently observing an empty queue. Transition
        // it back to Running after releasing the SATB buffer lock so lock ordering remains
        // control -> queue everywhere else and newly captured snapshot edges are drained
        // concurrently instead of waiting for Final Remark.
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        if let Ok(mut ctrl) = self.shared.control.lock()
            && matches!(ctrl.state, WorkerState::Idle)
            && !self.shared.pause_requested.load(Ordering::Acquire)
            && !self.shared.mutator_only.load(Ordering::Acquire)
        {
            ctrl.state = WorkerState::Running { epoch };
            self.shared.wake_worker.notify_one();
        }
    }

    /// Records a resurrected weak referent during active SATB marking (read barrier).
    pub(crate) fn record_weak_resurrection(&self, ptr: CompressedPtr) {
        self.record_pre_write(ptr);
    }

    /// Starts a concurrent SATB mark cycle and wakes the background marker thread,
    /// spawning the worker lazily on first concurrent cycle.
    pub(crate) fn start_cycle(
        &mut self,
        epoch: u32,
        initial_gray: Vec<CompressedPtr>,
    ) -> Result<(), crate::error::GcError> {
        self.ensure_worker()?;
        self.shared.mutator_only.store(false, Ordering::Release);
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
        Ok(())
    }

    /// Starts an incremental SATB mark cycle solely on the owning mutator thread
    /// when no registered type supports concurrent `Sync` tracing.
    pub(crate) fn start_mutator_only_cycle(&self, _epoch: u32, initial_gray: Vec<CompressedPtr>) {
        self.shared.mutator_only.store(true, Ordering::Release);
        self.shared.pause_requested.store(false, Ordering::Release);
        if let Ok(mut gray) = self.shared.gray_queue.lock() {
            gray.clear();
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            mgray.clear();
            mgray.extend(initial_gray);
        }
        if let Ok(mut satb) = self.shared.satb_buffer.lock() {
            satb.clear();
        }
        self.shared.active.store(true, Ordering::Release);

        if let Ok(mut ctrl) = self.shared.control.lock()
            && matches!(ctrl.state, WorkerState::Running { .. })
        {
            ctrl.state = WorkerState::Idle;
        }
    }

    /// Pauses the background marker thread until it reaches quiescence (required before `&mut T`
    /// access or STW relocation/sweep to uphold Rust exclusive-aliasing guarantees).
    ///
    /// Fast path: when the lock-free in-flight mirror reads clear, a re-check under the
    /// control lock proves quiescence without sleeping. This is sound because every
    /// transition into the in-flight state happens under that lock after observing
    /// `pause_requested` clear — and the pause flag was stored *before* this check, so a
    /// worker that could still go in-flight is already ordered after our lock acquisition
    /// and will observe the pause. Only a genuinely in-flight worker takes the slow path.
    pub(crate) fn pause_worker(&self) {
        self.shared.pause_requested.store(true, Ordering::Release);
        if !self.shared.in_flight.load(Ordering::Acquire)
            && let Ok(ctrl) = self.shared.control.lock()
            && !ctrl.in_flight
        {
            return;
        }
        self.pause_worker_slow();
    }

    /// Slow pause: bounded spin for a promptly quiescing worker, then a kernel sleep.
    ///
    /// The worker exits its scan within one object trace of observing the pause flag, so
    /// spinning briefly avoids a futex sleep/wakeup round trip on the STW path; the
    /// condvar wait below only fires when the worker is descheduled longer.
    fn pause_worker_slow(&self) {
        for _ in 0..PAUSE_SPIN_ITERATIONS {
            if !self.shared.in_flight.load(Ordering::Acquire) {
                return;
            }
            std::hint::spin_loop();
        }
        if let Ok(mut ctrl) = self.shared.control.lock() {
            while ctrl.in_flight {
                let Ok(next) = self.shared.worker_quiescent.wait(ctrl) else {
                    break;
                };
                ctrl = next;
            }
        }
    }

    /// Pauses the background marker thread and returns an RAII guard that resumes it on drop.
    ///
    /// Fast path: when no SATB marking cycle is active and the background worker is not in flight,
    /// the worker is guaranteed idle in `wait_for_epoch` and cannot start until `&mut GcHeap`
    /// begins a new major cycle, so no mutex acquisition or `Arc` refcount update is needed.
    #[inline]
    pub(crate) fn pause_guard(&self) -> SatbPauseGuard {
        if !self.shared.active.load(Ordering::Acquire)
            && !self.shared.in_flight.load(Ordering::Acquire)
        {
            return SatbPauseGuard { shared: None };
        }
        self.pause_worker();
        SatbPauseGuard {
            shared: Some(Arc::clone(&self.shared)),
        }
    }

    /// Resumes the background marker thread if an active SATB marking cycle is still running.
    pub(crate) fn resume_worker_if_active(&self) {
        self.shared.resume_worker_if_active();
    }

    /// Extracts all queued gray, mutator-gray, and SATB pre-write entries matching `pred`.
    ///
    /// The caller must have paused/quiesced the background marker thread first. Non-matching
    /// entries remain untouched in their original queues.
    pub(crate) fn take_matching_work(
        &self,
        mut pred: impl FnMut(CompressedPtr) -> bool,
    ) -> (Vec<CompressedPtr>, Vec<CompressedPtr>) {
        let mut matching_gray = Vec::new();
        if let Ok(mut gray) = self.shared.gray_queue.lock() {
            let mut keep = VecDeque::with_capacity(gray.len());
            while let Some(ptr) = gray.pop_front() {
                if pred(ptr) {
                    matching_gray.push(ptr);
                } else {
                    keep.push_back(ptr);
                }
            }
            *gray = keep;
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            let mut keep = VecDeque::with_capacity(mgray.len());
            while let Some(ptr) = mgray.pop_front() {
                if pred(ptr) {
                    matching_gray.push(ptr);
                } else {
                    keep.push_back(ptr);
                }
            }
            *mgray = keep;
        }
        let mut matching_satb = Vec::new();
        if let Ok(mut satb) = self.shared.satb_buffer.lock() {
            let mut keep = Vec::with_capacity(satb.len());
            for ptr in satb.drain(..) {
                if pred(ptr) {
                    matching_satb.push(ptr);
                } else {
                    keep.push(ptr);
                }
            }
            *satb = keep;
        }
        (matching_gray, matching_satb)
    }

    /// Re-enqueues newly grayed old-space objects discovered while draining nursery SATB work.
    pub(crate) fn push_gray_batch(
        &self,
        sync_gray: Vec<CompressedPtr>,
        local_gray: Vec<CompressedPtr>,
    ) {
        if !sync_gray.is_empty()
            && let Ok(mut gray) = self.shared.gray_queue.lock()
        {
            gray.extend(sync_gray);
        }
        if !local_gray.is_empty()
            && let Ok(mut mgray) = self.shared.mutator_gray_queue.lock()
        {
            mgray.extend(local_gray);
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

    /// Returns `true` when the background marker has drained all currently available `Sync` work.
    ///
    /// Lock ordering matches `satb_loom_model`: `satb_buffer -> gray_queue -> mutator_gray_queue -> control`.
    pub(crate) fn is_idle(&self) -> bool {
        let Ok(satb) = self.shared.satb_buffer.try_lock() else {
            return false;
        };
        if !satb.is_empty() {
            return false;
        }
        let Ok(gray) = self.shared.gray_queue.try_lock() else {
            return false;
        };
        if !gray.is_empty() {
            return false;
        }
        let Ok(mgray) = self.shared.mutator_gray_queue.try_lock() else {
            return false;
        };
        if !mgray.is_empty() {
            return false;
        }
        let Ok(ctrl) = self.shared.control.try_lock() else {
            return false;
        };
        !matches!(ctrl.state, WorkerState::Running { .. }) && !ctrl.in_flight
    }

    /// Returns `true` when the active cycle runs solely on the owning mutator thread.
    pub(crate) fn is_mutator_only(&self) -> bool {
        self.shared.mutator_only.load(Ordering::Acquire)
    }

    /// Drains pending SATB pre-write entries for mutator-only incremental marking.
    pub(crate) fn take_satb_buffer(&self) -> Vec<CompressedPtr> {
        self.shared
            .satb_buffer
            .lock()
            .map_or_else(|_| Vec::new(), |mut satb| std::mem::take(&mut *satb))
    }

    /// Takes up to `max` queued `!Sync` objects for cooperative main-thread tracing.
    ///
    /// Returns the popped batch and whether additional `!Sync` entries remain queued.
    pub(crate) fn take_mutator_gray_up_to(&self, max: usize) -> (Vec<CompressedPtr>, bool) {
        let mut out = Vec::new();
        let mut has_more = false;
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            for _ in 0..max {
                let Some(ptr) = mgray.pop_front() else {
                    break;
                };
                out.push(ptr);
            }
            has_more = !mgray.is_empty();
        }
        (out, has_more)
    }

    /// Returns unvisited `!Sync` gray objects back to the front of the mutator queue.
    pub(crate) fn push_mutator_gray_back(&self, mut pending: VecDeque<CompressedPtr>) {
        if pending.is_empty() {
            return;
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            while let Some(ptr) = pending.pop_back() {
                mgray.push_front(ptr);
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

    /// Applies moving-collector forwarding to all queued SATB and gray worklist entries.
    ///
    /// The caller must already have paused/quiesced the worker or be executing at a STW
    /// safepoint. Mark identity lives in the per-cell mark slot and therefore moves with the
    /// object; only these queued compressed addresses need rewriting.
    pub(crate) fn apply_forwarding(&self, forwarding: &ForwardingTable) {
        self.pause_worker();
        if let Ok(mut gray) = self.shared.gray_queue.lock() {
            for ptr in gray.iter_mut() {
                if let Some(moved) = forwarding.get(*ptr) {
                    *ptr = moved;
                }
            }
        }
        if let Ok(mut mgray) = self.shared.mutator_gray_queue.lock() {
            for ptr in mgray.iter_mut() {
                if let Some(moved) = forwarding.get(*ptr) {
                    *ptr = moved;
                }
            }
        }
        if let Ok(mut satb) = self.shared.satb_buffer.lock() {
            for ptr in &mut *satb {
                if let Some(moved) = forwarding.get(*ptr) {
                    *ptr = moved;
                }
            }
        }
    }

    /// Ends the active SATB marking cycle after Final Remark completes.
    pub(crate) fn finish_cycle(&self) {
        self.shared.active.store(false, Ordering::Release);
        self.shared.mutator_only.store(false, Ordering::Release);
        self.shared.pause_requested.store(false, Ordering::Release);
        if let Ok(mut ctrl) = self.shared.control.lock()
            && matches!(ctrl.state, WorkerState::Running { .. })
        {
            ctrl.state = WorkerState::Idle;
        }
    }

    /// Total worker-contained trace panics. Any nonzero value means the unsafe Trace proof
    /// contract was violated and invariant audit must fail closed.
    pub(crate) fn trace_panic_count(&self) -> u64 {
        self.shared.trace_panics.load(Ordering::Relaxed)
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
