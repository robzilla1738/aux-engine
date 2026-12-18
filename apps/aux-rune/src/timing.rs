//! Monotonic microsecond timing for pacing and input-latency receipts.
//!
//! One process-wide origin; every sample is a delta from it, so ordering is total and unaffected
//! by wall-clock changes. The clock is only read on the AppKit main thread.

#![forbid(unsafe_code)]

use std::sync::OnceLock;
use std::time::Instant;

fn origin() -> &'static Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now)
}

/// Microseconds since the process timing origin.
#[must_use]
pub fn now_us() -> u64 {
    let micros = origin().elapsed().as_micros();
    u64::try_from(micros).unwrap_or(u64::MAX)
}

/// Percentiles (p50, p99) and the maximum of a sample set, in microseconds.
///
/// Returns `None` for an empty set. The input is copied, so the caller keeps its order.
#[must_use]
pub fn percentiles(samples: &[u64]) -> Option<(u64, u64, u64)> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let last = sorted.len() - 1;
    let pick = |share: f64| sorted[((last as f64) * share).round() as usize];
    Some((pick(0.50), pick(0.99), sorted[last]))
}
