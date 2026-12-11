//! Scroll frame-timing traces and the zero-dropped-frames gate.
//!
//! Spec: Aux Engine SPEC §1 (zero dropped frames for compositor-driven
//! scroll, pinch-zoom, and animations at the full native display refresh
//! rate, including 120–240 Hz VRR/ProMotion) and §13 (display-locked frame
//! scheduling, tile prioritization ahead of scroll).
//!
//! The trace drives [`FrameSchedule`] at an exact cadence over a scroll
//! corpus while sweeping a viewport across a [`TileGrid`]. Deadline math is
//! the scheduler's own accounting; display-vsync proof needs the hardware
//! latency rig on the pinned lab. Traces are emitted as Perfetto-compatible
//! JSON so the lab can open them with standard tooling.

use std::collections::BTreeMap;
use std::fmt;

use ae_compositor::{CompositorError, ContentRect, FrameSchedule, ScrollVelocity, TileGrid};
use ae_specgen::{JsonValue, to_json_string_pretty};

/// Refresh rates of the scroll corpus (SPEC §13: up to 240 Hz).
pub const FRAME_TRACE_RATES_HZ: [u32; 3] = [60, 120, 240];

/// Frames captured per trace row.
pub const FRAME_TRACE_FRAMES: u64 = 240;

/// Content scrolled under the viewport, in CSS pixels.
pub const TRACE_CONTENT: (u32, u32) = (4096, 4096);

/// Viewport swept across the content, in CSS pixels.
pub const TRACE_VIEWPORT: (u32, u32) = (1024, 768);

/// One scroll trace row.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameTrace {
    /// Target refresh rate.
    pub hz: u32,
    /// Frames captured.
    pub frames: u64,
    /// Scheduler drops across the trace.
    pub dropped: u64,
    /// Median frame step in nanoseconds.
    pub p50_step_ns: f64,
    /// 99th-percentile frame step in nanoseconds.
    pub p99_step_ns: f64,
    /// Worst frame step in nanoseconds.
    pub max_step_ns: u64,
    /// Mean missing (not yet rastered) tiles per frame.
    pub mean_missing_tiles: f64,
}

/// Frame trace failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// Scheduler or tile grid rejected the trace.
    Compositor(String),
    /// Trace configuration is invalid.
    Harness(String),
    /// Perfetto serialization failed.
    Encode(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compositor(message) => write!(f, "frame trace: {message}"),
            Self::Harness(message) => write!(f, "frame trace harness: {message}"),
            Self::Encode(message) => write!(f, "frame trace encode: {message}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<CompositorError> for FrameError {
    fn from(error: CompositorError) -> Self {
        Self::Compositor(error.to_string())
    }
}

/// Runs one scroll trace at `hz` over `frames` frames.
///
/// Pacing is ideal (every wake lands exactly on its deadline) and the
/// viewport sweeps diagonally across the content at a constant velocity so
/// tile prefetch runs every frame. Any scheduler drop is counted.
///
/// # Errors
/// Returns [`FrameError`] for an invalid rate, frame count, or a scheduler
/// or tile-grid failure.
pub fn run_scroll_trace(hz: u32, frames: u64) -> Result<FrameTrace, FrameError> {
    if hz == 0 || hz > 240 {
        return Err(FrameError::Harness(format!(
            "trace rate must be 1..=240 Hz, got {hz}"
        )));
    }
    if frames == 0 {
        return Err(FrameError::Harness(
            "trace needs at least one frame".to_owned(),
        ));
    }
    let mut schedule = FrameSchedule::new(0, hz)?;
    let grid = TileGrid::new(TRACE_CONTENT.0, TRACE_CONTENT.1)?;
    let (content_width, content_height) = grid.content_size();
    let max_x = content_width.saturating_sub(TRACE_VIEWPORT.0);
    let max_y = content_height.saturating_sub(TRACE_VIEWPORT.1);
    let velocity = ScrollVelocity { x: 512.0, y: 384.0 };
    let mut steps: Vec<f64> = Vec::new();
    let mut missing_total: u64 = 0;
    let mut previous_ns: Option<u64> = None;
    for frame in 0..frames {
        let fraction = frame_fraction(frame, frames);
        let viewport = ContentRect {
            x: max_x.saturating_mul(fraction) / 1000,
            y: max_y.saturating_mul(fraction) / 1000,
            width: TRACE_VIEWPORT.0,
            height: TRACE_VIEWPORT.1,
        };
        let prioritized = grid.prioritize(viewport, velocity)?;
        let missing = grid.missing(&prioritized).len();
        missing_total = missing_total.saturating_add(u64::try_from(missing).unwrap_or(u64::MAX));
        let ticket = schedule.begin_frame(deadline_for(&schedule, frame)?)?;
        if let Some(previous) = previous_ns {
            let step = ticket
                .deadline_ns
                .checked_sub(previous)
                .ok_or_else(|| FrameError::Harness("frame deadline went backwards".to_owned()))?;
            steps.push(u64_to_f64(step));
        }
        previous_ns = Some(ticket.deadline_ns);
    }
    let dropped = schedule.dropped();
    let (p50_step_ns, p99_step_ns, max_step_ns) = summarize_steps(&steps)?;
    let frames_f64 = u64_to_f64(frames);
    let mean_missing_tiles = if frames_f64 > 0.0 {
        u64_to_f64(missing_total) / frames_f64
    } else {
        0.0
    };
    Ok(FrameTrace {
        hz,
        frames,
        dropped,
        p50_step_ns,
        p99_step_ns,
        max_step_ns,
        mean_missing_tiles,
    })
}

/// Whether a trace meets the zero-dropped-frames gate.
#[must_use]
pub const fn check_zero_drops(trace: &FrameTrace) -> bool {
    trace.dropped == 0
}

/// Serializes one trace as Perfetto-compatible JSON (`traceEvents` with one
/// complete event per frame plus a metadata event).
///
/// # Errors
/// Returns [`FrameError::Encode`] when a statistic is non-finite.
pub fn perfetto_json(trace: &FrameTrace) -> Result<String, FrameError> {
    if !trace.p50_step_ns.is_finite()
        || !trace.p99_step_ns.is_finite()
        || !trace.mean_missing_tiles.is_finite()
    {
        return Err(FrameError::Encode(
            "frame trace holds non-finite statistics".to_owned(),
        ));
    }
    let mut events = Vec::new();
    let mut timestamp_us = 0.0;
    for frame in 0..trace.frames {
        let duration_us = trace.p50_step_ns / 1000.0;
        let mut event = BTreeMap::new();
        event.insert("name".to_owned(), JsonValue::String("Frame".to_owned()));
        event.insert("cat".to_owned(), JsonValue::String("compositor".to_owned()));
        event.insert("ph".to_owned(), JsonValue::String("X".to_owned()));
        event.insert("ts".to_owned(), JsonValue::Number(timestamp_us));
        event.insert("dur".to_owned(), JsonValue::Number(duration_us));
        event.insert("pid".to_owned(), JsonValue::Number(1.0));
        event.insert(
            "tid".to_owned(),
            JsonValue::Number(u64_to_f64(u64::from(trace.hz))),
        );
        event.insert(
            "args".to_owned(),
            JsonValue::Object({
                let mut args = BTreeMap::new();
                args.insert("frame".to_owned(), JsonValue::Number(u64_to_f64(frame)));
                args
            }),
        );
        events.push(JsonValue::Object(event));
        timestamp_us += duration_us;
    }
    let mut root = BTreeMap::new();
    root.insert("traceEvents".to_owned(), JsonValue::Array(events));
    Ok(format!(
        "{}\n",
        to_json_string_pretty(&JsonValue::Object(root))
    ))
}

fn frame_fraction(frame: u64, frames: u64) -> u32 {
    if frames <= 1 {
        return 0;
    }
    let scaled = frame.saturating_mul(1000);
    let denominator = frames.saturating_sub(1).max(1);
    u32::try_from(scaled / denominator).unwrap_or(u32::MAX)
}

fn deadline_for(schedule: &FrameSchedule, frame: u64) -> Result<u64, FrameError> {
    schedule
        .deadline_ns(frame)
        .ok_or_else(|| FrameError::Harness(format!("deadline overflow at frame {frame}")))
}

#[allow(clippy::cast_precision_loss)]
fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

fn summarize_steps(steps: &[f64]) -> Result<(f64, f64, u64), FrameError> {
    if steps.is_empty() {
        return Ok((0.0, 0.0, 0));
    }
    let mut sorted = steps.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    let Some(p50) = sorted.get(middle).copied() else {
        return Err(FrameError::Harness("empty sorted steps".to_owned()));
    };
    let tail = sorted.len().saturating_mul(99) / 100;
    let Some(p99) = sorted.get(tail.min(sorted.len() - 1)).copied() else {
        return Err(FrameError::Harness("empty sorted steps".to_owned()));
    };
    let Some(max) = sorted.last().copied() else {
        return Err(FrameError::Harness("empty sorted steps".to_owned()));
    };
    if max < 0.0 || max > 9_007_199_254_740_991.0 {
        return Err(FrameError::Harness("frame step out of range".to_owned()));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_ns = max as u64;
    Ok((p50, p99, max_ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ideal_pacing_drops_nothing_at_lab_rates() -> Result<(), FrameError> {
        for hz in FRAME_TRACE_RATES_HZ {
            let trace = run_scroll_trace(hz, 60)?;
            assert_eq!(trace.hz, hz);
            assert_eq!(trace.frames, 60);
            assert!(check_zero_drops(&trace));
            assert!(trace.p50_step_ns > 0.0);
            assert!(trace.p99_step_ns >= trace.p50_step_ns);
        }
        Ok(())
    }

    #[test]
    fn late_wakes_count_as_drops() -> Result<(), FrameError> {
        let mut schedule = FrameSchedule::new(0, 120)?;
        schedule.begin_frame(0)?;
        let jumped = schedule.begin_frame(1_000_000_000)?;
        assert!(jumped.dropped_since_previous > 0);
        assert!(schedule.dropped() > 0);
        Ok(())
    }

    #[test]
    fn perfetto_output_is_a_trace_event_document() -> Result<(), FrameError> {
        let trace = run_scroll_trace(120, 8)?;
        let json = perfetto_json(&trace)?;
        assert!(json.contains("traceEvents"));
        assert!(json.contains("\"ph\": \"X\""));
        assert!(run_scroll_trace(0, 8).is_err());
        assert!(run_scroll_trace(120, 0).is_err());
        assert!(run_scroll_trace(241, 8).is_err());
        Ok(())
    }
}
