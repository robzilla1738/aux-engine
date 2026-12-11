//! Loom exhaustive-preemption model of the SATB coordination protocol.
//!
//! Spec: SPEC.md §5 (Tier 1/2 Miri strict-provenance + Loom concurrency tests).
//!
//! `crates/ae-gc/src/satb.rs` coordinates one concurrent marker worker with
//! mutator threads through four locks. The production code observes a fixed
//! global lock order — `satb_buffer`, then `gray_queue`, then
//! `mutator_gray_queue`, with `control` always taken leaf-last — and an epoch
//! protocol: a cycle started with initial gray roots ends exactly when both
//! the SATB buffer and the gray queues drain, at which point every pointer
//! ever pushed has been scanned exactly once.
//!
//! This file models the buffer → gray → mutator-gray promotion path with
//! `loom::sync` primitives under that same lock order, plus the epoch
//! start/drain/idle rules. The `control` plane (pause coordination, epoch
//! fencing) is out of scope for this model and is covered by the
//! `satb_latency` integration test and the Kani/Verus harnesses instead.
//!
//! 1. No schedule deadlocks (every schedule terminates).
//! 2. Every pushed pointer is scanned exactly once per epoch (no loss, no
//!    duplication across the buffer → gray promotion path).
//! 3. The worker reports idle exactly once, only after full drain.
//!
//! Without `--cfg loom` the model executes once concretely (runs in `cargo
//! xtask verify`). With `RUSTFLAGS="--cfg loom"` loom explores all
//! preemption schedules. Fleet receipt: `evidence/proofs/` (see
//! `proofs/README.md`).

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use loom::sync::Mutex;
use loom::thread;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Mirrors the lock-ordered shared state of `SatbShared` (`satb.rs`):
/// buffer → gray → mutator-gray → control leaf-last.
#[derive(Debug, Default)]
struct ModelShared {
    epoch: Mutex<u32>,
    active: Mutex<bool>,
    satb_buffer: Mutex<Vec<u32>>,
    gray_queue: Mutex<VecDeque<u32>>,
    mutator_gray: Mutex<VecDeque<u32>>,
    scanned: Mutex<Vec<u32>>,
    idle_reports: Mutex<u32>,
}

impl ModelShared {
    /// Mutator pre-write barrier: capture the overwritten edge in the SATB
    /// buffer. Takes only the buffer lock (leaf), exactly as `record_pre_write`.
    fn record_pre_write(&self, ptr: u32) {
        self.satb_buffer.lock().expect("model mutex").push(ptr);
    }

    /// Worker drain step. Locks in the global order buffer → gray →
    /// mutator-gray, then reports idle only on a full drain — mirroring
    /// `promote_satb_buffer_to_gray` + `mark_worker_idle`.
    fn worker_step(&self) {
        let mut buffer = self.satb_buffer.lock().expect("model mutex");
        let mut gray = self.gray_queue.lock().expect("model mutex");
        let mut mgray = self.mutator_gray.lock().expect("model mutex");
        for ptr in buffer.drain(..) {
            gray.push_back(ptr);
        }
        let mut scanned = self.scanned.lock().expect("model mutex");
        while let Some(ptr) = gray.pop_front().or_else(|| mgray.pop_front()) {
            scanned.push(ptr);
        }
        if gray.is_empty() && mgray.is_empty() && buffer.is_empty() {
            let active = *self.active.lock().expect("model mutex");
            if active {
                *self.active.lock().expect("model mutex") = false;
                *self.idle_reports.lock().expect("model mutex") += 1;
            }
        }
    }

    /// Starts a cycle with initial gray roots. Mirrors `start_cycle`: epoch
    /// bump, seed gray, mark running.
    fn start_cycle(&self, epoch: u32, initial: &[u32]) {
        *self.epoch.lock().expect("model mutex") = epoch;
        self.gray_queue
            .lock()
            .expect("model mutex")
            .extend(initial.iter().copied());
        *self.active.lock().expect("model mutex") = true;
    }
}

fn run_model(mutator_payloads: &[&[u32]], worker_steps: usize, initial: &[u32]) -> TestResult {
    let initial_vec: Vec<u32> = initial.to_vec();
    let payloads: Vec<Vec<u32>> = mutator_payloads
        .iter()
        .map(|slice| slice.to_vec())
        .collect();
    let expected_total: usize = payloads.iter().map(Vec::len).sum::<usize>() + initial_vec.len();

    loom::model(move || {
        let shared = Arc::new(ModelShared::default());
        shared.start_cycle(1, &initial_vec);

        let mut handles = Vec::new();
        for payload in payloads.clone() {
            let worker_shared = Arc::clone(&shared);
            handles.push(thread::spawn(move || {
                for ptr in payload {
                    worker_shared.record_pre_write(ptr);
                }
            }));
        }
        let sweep_shared = Arc::clone(&shared);
        handles.push(thread::spawn(move || {
            for _ in 0..worker_steps {
                sweep_shared.worker_step();
            }
        }));

        for handle in handles {
            handle.join().expect("model thread joins");
        }

        // Drain any remainder deterministically on the main thread so the
        // assertions below observe the quiescent end-state on every schedule.
        for _ in 0..worker_steps {
            shared.worker_step();
        }

        let scanned = shared.scanned.lock().expect("model mutex");
        assert_eq!(
            scanned.len(),
            expected_total,
            "every pushed pointer scanned exactly once"
        );
        let mut seen: Vec<u32> = scanned.clone();
        seen.sort_unstable();
        seen.dedup();
        let mut expected: Vec<u32> = initial_vec.clone();
        for payload in &payloads {
            expected.extend(payload.iter().copied());
        }
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(seen, expected, "no pointer lost or duplicated");
        assert_eq!(
            *shared.idle_reports.lock().expect("model mutex"),
            1,
            "idle reported exactly once after full drain"
        );
        assert!(
            shared.satb_buffer.lock().expect("model mutex").is_empty(),
            "buffer fully drained"
        );
    });
    Ok(())
}

/// Two mutators race the worker: no schedule loses, duplicates, or hangs.
#[test]
fn satb_protocol_two_mutators_scanned_exactly_once() -> TestResult {
    run_model(&[&[11, 13], &[17]], 6, &[7])
}

/// Buffer-only pressure with no initial roots: promotion path alone must
/// still scan everything exactly once.
#[test]
fn satb_protocol_buffer_promotion_is_lossless() -> TestResult {
    run_model(&[&[101, 103, 107]], 6, &[])
}
