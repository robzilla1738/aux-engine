//! Live-window replay receipt: per-step verdicts and honest measurements.
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell` headed reference browser) and the
//! roadmap work-queue row that connects `replay` to the native event loop.
//!
//! `ae-shell replay --surface macos --window` drives the canonical eight-step
//! journey through real `NSEvent`s on a real `NSWindow`. This module holds the
//! parts of that run that do not touch the window: the step ledger, the
//! measurement records (focus, per-click hit test, accessibility bounds,
//! isolation, crash recovery, `BFCache`, startup, frame durations, RSS), the
//! aggregation maths, and the receipt/JSON serialisers. The window half lives
//! in `window_ui` so the maths here stays unit-testable without a
//! `WindowServer`.

use std::fmt::Write as _;

use crate::A11yBounds;

/// Display refresh assumed when a display reports nothing usable. 60 Hz is the
/// pre-`ProMotion` `AppKit` default, so a missing measurement never flatters
/// the frame deadline.
pub const FALLBACK_REFRESH_HZ: u32 = 60;

/// How a focus stop was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusCause {
    /// Pointer click (focuses without matching `:focus-visible`, so no ring).
    Click,
    /// `Tab` key (`:focus-visible` matches, so the ring paints).
    Tab,
}

impl FocusCause {
    /// Whether a correct focus from this cause paints the UA focus ring.
    #[must_use]
    pub const fn expects_ring(self) -> bool {
        matches!(self, Self::Tab)
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Tab => "tab",
        }
    }
}

/// One recorded journey step and whether it held on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepVerdict {
    /// Stable step name, identical to the synthetic replay's step names.
    pub step: &'static str,
    /// Whether every assertion of the step held.
    pub passed: bool,
    /// Deterministic outcome summary (or the first failure).
    pub detail: String,
}

impl StepVerdict {
    /// Records a passing step.
    #[must_use]
    pub fn pass(step: &'static str, detail: impl Into<String>) -> Self {
        Self {
            step,
            passed: true,
            detail: detail.into(),
        }
    }

    /// Records a failing step.
    #[must_use]
    pub fn fail(step: &'static str, detail: impl Into<String>) -> Self {
        Self {
            step,
            passed: false,
            detail: detail.into(),
        }
    }

    /// The verdict as the receipt/JSON word.
    #[must_use]
    pub const fn verdict(&self) -> &'static str {
        if self.passed { "pass" } else { "fail" }
    }
}

/// One click the journey posted, with the element the engine actually hit.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickRecord {
    /// 1-based click index in the journey.
    pub index: u32,
    /// The `id` the journey expects to be hit.
    pub expected_id: &'static str,
    /// Whether the expected element lives in the cross-site child frame.
    pub expected_child_frame: bool,
    /// Posted point in window content points (`AppKit` origin, y up).
    pub content_point: (f64, f64),
    /// Posted point in page CSS pixels (after chrome and origin correction).
    pub page_point: (f64, f64),
    /// Hit element local name, if any element was hit.
    pub hit_tag: Option<String>,
    /// Hit element `id`, if any.
    pub hit_id: Option<String>,
    /// Whether the hit both landed in and came from the child frame.
    pub in_child_frame: bool,
    /// Hit element bounds in root-viewport CSS pixels.
    pub hit_bounds: Option<A11yBounds>,
    /// Whether the click landed on the expected element in the expected frame.
    pub passed: bool,
}

/// One focus stop, the element focus actually attached to, and ring evidence.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusRecord {
    /// 1-based focus index in the journey.
    pub index: u32,
    /// How focus was requested.
    pub cause: FocusCause,
    /// The `id` the journey expects to hold focus.
    pub expected_id: &'static str,
    /// The focused element's `id`, when focus attached to an element with one.
    pub element: Option<String>,
    /// Whether the focused element lives in the cross-site child frame.
    pub in_child_frame: bool,
    /// Count of UA focus-ring (`outline`) pixels painted around the element.
    pub ring_pixels: usize,
    /// Whether any ring pixel painted.
    pub ring_painted: bool,
    /// Whether element, frame, and ring painting all matched expectation.
    pub passed: bool,
}

/// One accessibility node touched by the journey, cross-checked two ways.
#[derive(Debug, Clone, PartialEq)]
pub struct A11yRecord {
    /// Accessible name that identifies the node.
    pub name: String,
    /// Formatted role.
    pub role: String,
    /// Whether the node belongs to the cross-site child frame.
    pub in_child_frame: bool,
    /// Bounds from the stitched tree, in root-viewport CSS pixels.
    pub stitched_bounds: A11yBounds,
    /// Bounds recomputed from `Embed::accessibility_tree_with_slots` alone.
    pub slot_bounds: Option<A11yBounds>,
    /// Absolute per-edge difference between the two sources, in CSS pixels.
    pub slot_delta_px: f32,
    /// The journey's click point for this node, when it has one.
    pub hit_point: Option<(f64, f64)>,
    /// Whether hit testing landed inside the node's accessible bounds.
    pub hit_agrees: bool,
    /// Whether bounds are non-zero, both sources agree, and hit testing agrees.
    pub passed: bool,
}

/// Process, state, and crash-recovery isolation verdicts from the live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsolationVerdict {
    /// Strict site-per-process inequality across root, child, replacement, and
    /// second-site processes.
    pub strict_process_isolation: bool,
    /// Realm-global and cookie/cache partition isolation.
    pub strict_state_isolation: bool,
    /// Child renderer crash and restart recovered without disturbing root.
    pub clean_crash_recovery: bool,
}

/// `BFCache` round-trip verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BfcacheVerdict {
    /// Whether `back()` restored the frozen root document with edits intact.
    pub restored_back: bool,
    /// Whether the restore went through `PageShow { persisted: true }`.
    pub persisted: bool,
    /// Whether `forward()` returned to the second site.
    pub restored_forward: bool,
    /// Whether the whole round trip held.
    pub passed: bool,
}

/// Present durations against the display frame deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameStats {
    /// Every measured present duration in microseconds, in present order.
    pub durations_us: Vec<u64>,
    /// 50th-percentile present duration (nearest rank).
    pub p50_us: u64,
    /// 99th-percentile present duration (nearest rank).
    pub p99_us: u64,
    /// One display frame period in microseconds.
    pub deadline_us: u64,
    /// Presents that took longer than one display frame.
    pub dropped: u64,
    /// Display refresh the deadline was derived from, in Hz.
    pub refresh_hz: u32,
}

impl FrameStats {
    /// Aggregates `durations_us` against a `refresh_hz` display.
    ///
    /// A zero or absent refresh falls back to [`FALLBACK_REFRESH_HZ`], so the
    /// deadline is never infinite.
    #[must_use]
    pub fn new(durations_us: Vec<u64>, refresh_hz: u32) -> Self {
        let refresh_hz = if refresh_hz == 0 {
            FALLBACK_REFRESH_HZ
        } else {
            refresh_hz
        };
        let deadline_us = 1_000_000 / u64::from(refresh_hz);
        let mut sorted = durations_us.clone();
        sorted.sort_unstable();
        let p50_us = percentile(&sorted, 50);
        let p99_us = percentile(&sorted, 99);
        let dropped = durations_us
            .iter()
            .filter(|duration| **duration > deadline_us)
            .count();
        Self {
            durations_us,
            p50_us,
            p99_us,
            deadline_us,
            dropped: u64::try_from(dropped).unwrap_or(u64::MAX),
            refresh_hz,
        }
    }

    /// Presents measured.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.durations_us.len()
    }
}

/// Nearest-rank percentile of an ascending slice. An empty slice is 0.
#[must_use]
pub fn percentile(sorted: &[u64], percent: u32) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let percent = percent.min(100);
    let len = u64::try_from(sorted.len()).unwrap_or(u64::MAX);
    let rank = (u64::from(percent) * len).div_ceil(100).max(1);
    // Rank is 1-based and bounded by `len`, so the index is in range.
    let index = usize::try_from(rank.min(len).saturating_sub(1)).unwrap_or(0);
    sorted.get(index).copied().unwrap_or(0)
}

/// One resident-memory sample and when it was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RssSample {
    /// Resident set size in bytes.
    pub resident_bytes: u64,
    /// High-water resident set size in bytes.
    pub peak_resident_bytes: u64,
}

/// Everything the live run measured, and every step verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveReplayReport {
    /// Surface tag (`macos:layer-N`).
    pub surface: String,
    /// Renderer launcher kind.
    pub launcher: String,
    /// `NSWindow.windowNumber` the posted events carried.
    pub window_number: isize,
    /// Window content size in points (`width`, `height`).
    pub content_pts: (u32, u32),
    /// Page viewport size in CSS pixels (`width`, `height`).
    pub page_px: (u32, u32),
    /// `(dx, dy)` between a posted content point and the content point the
    /// pump read back; zero when `AppKit` round-trips the location unchanged.
    pub location_offset: (f64, f64),
    /// Per-step verdicts, in journey order.
    pub steps: Vec<StepVerdict>,
    /// Per-click hit-test records.
    pub clicks: Vec<ClickRecord>,
    /// Per-focus records.
    pub focuses: Vec<FocusRecord>,
    /// Accessibility records for every node the journey touched.
    pub a11y: Vec<A11yRecord>,
    /// Isolation verdicts.
    pub isolation: IsolationVerdict,
    /// `BFCache` round-trip verdict.
    pub bfcache: BfcacheVerdict,
    /// Process RSS at the start of the run.
    pub rss_start: Option<RssSample>,
    /// Process RSS at the end of the run.
    pub rss_end: Option<RssSample>,
    /// Cold start (process entry to first presented frame) in microseconds.
    pub startup_us: u64,
    /// Present durations and their statistics.
    pub frames: FrameStats,
    /// Why the pump returned.
    pub close_reason: String,
    /// Events delivered to the window handler.
    pub events_handled: u64,
    /// Steps that did not hold on this host.
    pub failed_steps: Vec<&'static str>,
}

impl LiveReplayReport {
    /// Whether every step held.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.failed_steps.is_empty() && self.steps.iter().all(|step| step.passed)
    }

    /// Renders the human receipt: one line per step plus every measurement.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_lines(&self) -> String {
        let mut lines = Vec::with_capacity(24 + self.steps.len());
        lines.push(format!("live_window={}", self.surface));
        lines.push(format!("live_launcher={}", self.launcher));
        lines.push(format!(
            "window=created {}x{} page={}x{} number={} location_offset={:.2},{:.2}",
            self.content_pts.0,
            self.content_pts.1,
            self.page_px.0,
            self.page_px.1,
            self.window_number,
            self.location_offset.0,
            self.location_offset.1
        ));
        for (index, step) in self.steps.iter().enumerate() {
            lines.push(format!(
                "step={} name={} verdict={} detail={}",
                index.saturating_add(1),
                step.step,
                step.verdict(),
                step.detail
            ));
        }
        for click in &self.clicks {
            lines.push(format!(
                "click={} expected={} page_point={:.1},{:.1} hit={}#{} child={} bounds={} verdict={}",
                click.index,
                click.expected_id,
                click.page_point.0,
                click.page_point.1,
                click.hit_tag.as_deref().unwrap_or("-"),
                click.hit_id.as_deref().unwrap_or("-"),
                click.in_child_frame,
                bounds_text(click.hit_bounds),
                pass_word(click.passed)
            ));
        }
        for focus in &self.focuses {
            lines.push(format!(
                "focus={} by={} expected={} element={} child={} ring_pixels={} ring_painted={} verdict={}",
                focus.index,
                focus.cause.label(),
                focus.expected_id,
                focus.element.as_deref().unwrap_or("-"),
                focus.in_child_frame,
                focus.ring_pixels,
                focus.ring_painted,
                pass_word(focus.passed)
            ));
        }
        for node in &self.a11y {
            lines.push(format!(
                "a11y={:?} role={} child={} bounds={} slot_bounds={} delta_px={:.2} hit_agrees={} verdict={}",
                node.name,
                node.role,
                node.in_child_frame,
                bounds_text(Some(node.stitched_bounds)),
                bounds_text(node.slot_bounds),
                node.slot_delta_px,
                node.hit_agrees,
                pass_word(node.passed)
            ));
        }
        lines.push(format!(
            "isolation=process:{} state:{} verdict={}",
            self.isolation.strict_process_isolation,
            self.isolation.strict_state_isolation,
            pass_word(
                self.isolation.strict_process_isolation && self.isolation.strict_state_isolation
            )
        ));
        lines.push(format!(
            "recovery=verdict={}",
            pass_word(self.isolation.clean_crash_recovery)
        ));
        lines.push(format!(
            "bfcache=restored_back:{} persisted:{} restored_forward:{} verdict={}",
            self.bfcache.restored_back,
            self.bfcache.persisted,
            self.bfcache.restored_forward,
            pass_word(self.bfcache.passed)
        ));
        lines.push(format!("startup_us={}", self.startup_us));
        lines.push(format!(
            "frames=presented:{} p50_us:{} p99_us:{} deadline_us:{} refresh_hz:{} dropped:{}",
            self.frames.frames(),
            self.frames.p50_us,
            self.frames.p99_us,
            self.frames.deadline_us,
            self.frames.refresh_hz,
            self.frames.dropped
        ));
        lines.push(format!(
            "rss=start:{} end:{} peak:{}",
            self.rss_start
                .map_or_else(|| "unknown".to_owned(), |s| s.resident_bytes.to_string()),
            self.rss_end
                .map_or_else(|| "unknown".to_owned(), |s| s.resident_bytes.to_string()),
            self.rss_end.map_or_else(
                || "unknown".to_owned(),
                |s| s.peak_resident_bytes.to_string()
            )
        ));
        lines.push(format!("events_handled={}", self.events_handled));
        lines.push(format!("close_reason={}", self.close_reason));
        lines.push(format!(
            "result={} steps={} failed={}",
            pass_word(self.passed()),
            self.steps.len(),
            self.failed_steps.len()
        ));
        lines.join("\n")
    }

    /// Renders the JSON receipt.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str("{\n");
        let _ = writeln!(
            out,
            "  \"live_window\": \"{}\",",
            escape_json(&self.surface)
        );
        let _ = writeln!(
            out,
            "  \"live_launcher\": \"{}\",",
            escape_json(&self.launcher)
        );
        let _ = writeln!(out, "  \"window_number\": {},", self.window_number);
        let _ = writeln!(
            out,
            "  \"content_pts\": [{}, {}],",
            self.content_pts.0, self.content_pts.1
        );
        let _ = writeln!(
            out,
            "  \"page_px\": [{}, {}],",
            self.page_px.0, self.page_px.1
        );
        let _ = writeln!(
            out,
            "  \"location_offset\": [{}, {}],",
            self.location_offset.0, self.location_offset.1
        );
        out.push_str("  \"steps\": [\n");
        for (index, step) in self.steps.iter().enumerate() {
            let comma = if index + 1 == self.steps.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(
                out,
                "    {{\"step\": \"{}\", \"verdict\": \"{}\", \"detail\": \"{}\"}}{comma}",
                escape_json(step.step),
                step.verdict(),
                escape_json(&step.detail)
            );
        }
        out.push_str("  ],\n");
        out.push_str("  \"clicks\": [\n");
        for (index, click) in self.clicks.iter().enumerate() {
            let comma = if index + 1 == self.clicks.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(
                out,
                "    {{\"index\": {}, \"expected\": \"{}\", \"content_point\": [{}, {}], \
                 \"page_point\": [{}, {}], \"hit_tag\": {}, \"hit_id\": {}, \
                 \"in_child_frame\": {}, \"hit_bounds\": {}, \"verdict\": \"{}\"}}{comma}",
                click.index,
                escape_json(click.expected_id),
                click.content_point.0,
                click.content_point.1,
                click.page_point.0,
                click.page_point.1,
                json_opt_str(click.hit_tag.as_deref()),
                json_opt_str(click.hit_id.as_deref()),
                click.in_child_frame,
                json_bounds(click.hit_bounds),
                pass_word(click.passed)
            );
        }
        out.push_str("  ],\n");
        out.push_str("  \"focus\": [\n");
        for (index, focus) in self.focuses.iter().enumerate() {
            let comma = if index + 1 == self.focuses.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(
                out,
                "    {{\"index\": {}, \"by\": \"{}\", \"expected\": \"{}\", \"element\": {}, \
                 \"in_child_frame\": {}, \"ring_pixels\": {}, \"ring_painted\": {}, \
                 \"verdict\": \"{}\"}}{comma}",
                focus.index,
                focus.cause.label(),
                escape_json(focus.expected_id),
                json_opt_str(focus.element.as_deref()),
                focus.in_child_frame,
                focus.ring_pixels,
                focus.ring_painted,
                pass_word(focus.passed)
            );
        }
        out.push_str("  ],\n");
        out.push_str("  \"accessibility\": [\n");
        for (index, node) in self.a11y.iter().enumerate() {
            let comma = if index + 1 == self.a11y.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(
                out,
                "    {{\"name\": \"{}\", \"role\": \"{}\", \"in_child_frame\": {}, \
                 \"bounds\": {}, \"slot_bounds\": {}, \"delta_px\": {}, \
                 \"hit_agrees\": {}, \"verdict\": \"{}\"}}{comma}",
                escape_json(&node.name),
                escape_json(&node.role),
                node.in_child_frame,
                json_bounds(Some(node.stitched_bounds)),
                json_bounds(node.slot_bounds),
                node.slot_delta_px,
                node.hit_agrees,
                pass_word(node.passed)
            );
        }
        out.push_str("  ],\n");
        let _ = writeln!(
            out,
            "  \"isolation\": {{\"strict_process_isolation\": {}, \
             \"strict_state_isolation\": {}, \"clean_crash_recovery\": {}}},",
            self.isolation.strict_process_isolation,
            self.isolation.strict_state_isolation,
            self.isolation.clean_crash_recovery
        );
        let _ = writeln!(
            out,
            "  \"bfcache\": {{\"restored_back\": {}, \"persisted\": {}, \
             \"restored_forward\": {}, \"verdict\": \"{}\"}},",
            self.bfcache.restored_back,
            self.bfcache.persisted,
            self.bfcache.restored_forward,
            pass_word(self.bfcache.passed)
        );
        let _ = writeln!(out, "  \"startup_us\": {},", self.startup_us);
        let _ = writeln!(
            out,
            "  \"frames\": {{\"presented\": {}, \"p50_us\": {}, \"p99_us\": {}, \
             \"deadline_us\": {}, \"refresh_hz\": {}, \"dropped\": {}}},",
            self.frames.frames(),
            self.frames.p50_us,
            self.frames.p99_us,
            self.frames.deadline_us,
            self.frames.refresh_hz,
            self.frames.dropped
        );
        let _ = writeln!(
            out,
            "  \"rss\": {{\"start\": {}, \"end\": {}, \"peak\": {}}},",
            json_rss(self.rss_start),
            json_rss(self.rss_end),
            json_opt_u64(self.rss_end.map(|sample| sample.peak_resident_bytes))
        );
        let _ = writeln!(out, "  \"events_handled\": {},", self.events_handled);
        let _ = writeln!(
            out,
            "  \"close_reason\": \"{}\",",
            escape_json(&self.close_reason)
        );
        out.push_str("  \"failed_steps\": [");
        for (index, step) in self.failed_steps.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "\"{}\"", escape_json(step));
        }
        out.push_str("],\n");
        let _ = writeln!(out, "  \"result\": \"{}\"", pass_word(self.passed()));
        out.push('}');
        out
    }
}

const fn pass_word(passed: bool) -> &'static str {
    if passed { "pass" } else { "fail" }
}

fn bounds_text(bounds: Option<A11yBounds>) -> String {
    bounds.map_or_else(
        || "-".to_owned(),
        |bounds| {
            format!(
                "{:.1},{:.1},{:.1},{:.1}",
                bounds.x, bounds.y, bounds.width, bounds.height
            )
        },
    )
}

fn json_bounds(bounds: Option<A11yBounds>) -> String {
    bounds.map_or_else(
        || "null".to_owned(),
        |bounds| {
            format!(
                "[{}, {}, {}, {}]",
                bounds.x, bounds.y, bounds.width, bounds.height
            )
        },
    )
}

fn json_rss(sample: Option<RssSample>) -> String {
    sample.map_or_else(
        || "null".to_owned(),
        |sample| sample.resident_bytes.to_string(),
    )
}

fn json_opt_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}

fn json_opt_str(value: Option<&str>) -> String {
    value.map_or_else(
        || "null".to_owned(),
        |text| format!("\"{}\"", escape_json(text)),
    )
}

fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Compares two accessibility bounds rectangles per edge.
///
/// Returns the largest absolute edge difference in CSS pixels, or
/// [`f32::INFINITY`] when either side is missing.
#[must_use]
pub fn bounds_delta(left: Option<A11yBounds>, right: Option<A11yBounds>) -> f32 {
    let (Some(left), Some(right)) = (left, right) else {
        return f32::INFINITY;
    };
    (left.x - right.x)
        .abs()
        .max((left.y - right.y).abs())
        .max((left.width - right.width).abs())
        .max((left.height - right.height).abs())
}

#[cfg(test)]
mod tests {
    use super::{
        A11yBounds, A11yRecord, BfcacheVerdict, ClickRecord, FALLBACK_REFRESH_HZ, FocusCause,
        FocusRecord, FrameStats, IsolationVerdict, LiveReplayReport, RssSample, StepVerdict,
        bounds_delta, percentile,
    };

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> A11yBounds {
        A11yBounds {
            x,
            y,
            width,
            height,
        }
    }

    fn report() -> LiveReplayReport {
        LiveReplayReport {
            surface: "macos:layer-0".to_owned(),
            launcher: "sandboxed-renderer".to_owned(),
            window_number: 42,
            content_pts: (1024, 768),
            page_px: (1024, 704),
            location_offset: (0.0, 0.0),
            steps: vec![
                StepVerdict::pass("navigate_root_initial", "url=about:blank"),
                StepVerdict::fail("hit_test_focus_and_type", "click 1 missed"),
            ],
            clicks: vec![ClickRecord {
                index: 1,
                expected_id: "search",
                expected_child_frame: false,
                content_point: (30.0, 678.0),
                page_point: (30.0, 26.0),
                hit_tag: Some("input".to_owned()),
                hit_id: Some("search".to_owned()),
                in_child_frame: false,
                hit_bounds: Some(bounds(12.0, 12.0, 220.0, 28.0)),
                passed: true,
            }],
            focuses: vec![FocusRecord {
                index: 1,
                cause: FocusCause::Click,
                expected_id: "search",
                element: Some("search".to_owned()),
                in_child_frame: false,
                ring_pixels: 0,
                ring_painted: false,
                passed: true,
            }],
            a11y: vec![A11yRecord {
                name: "Workspace Search".to_owned(),
                role: "TextField".to_owned(),
                in_child_frame: false,
                stitched_bounds: bounds(12.0, 12.0, 220.0, 28.0),
                slot_bounds: Some(bounds(12.0, 12.0, 220.0, 28.0)),
                slot_delta_px: 0.0,
                hit_point: Some((30.0, 26.0)),
                hit_agrees: true,
                passed: true,
            }],
            isolation: IsolationVerdict {
                strict_process_isolation: true,
                strict_state_isolation: true,
                clean_crash_recovery: true,
            },
            bfcache: BfcacheVerdict {
                restored_back: true,
                persisted: true,
                restored_forward: true,
                passed: true,
            },
            rss_start: Some(RssSample {
                resident_bytes: 1_048_576,
                peak_resident_bytes: 2_097_152,
            }),
            rss_end: Some(RssSample {
                resident_bytes: 1_572_864,
                peak_resident_bytes: 4_194_304,
            }),
            startup_us: 1234,
            frames: FrameStats::new(vec![500, 900, 12_000], 120),
            close_reason: "timeout".to_owned(),
            events_handled: 17,
            failed_steps: vec!["hit_test_focus_and_type"],
        }
    }

    #[test]
    fn percentile_uses_nearest_rank_and_handles_edges() {
        assert_eq!(percentile(&[], 50), 0);
        assert_eq!(percentile(&[7], 99), 7);
        assert_eq!(percentile(&[1, 2, 3, 4], 50), 2);
        assert_eq!(percentile(&[1, 2, 3, 4], 99), 4);
        assert_eq!(percentile(&[1, 2, 3, 4], 0), 1);
        assert_eq!(percentile(&[1, 2, 3, 4], 100), 4);
        let many: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&many, 50), 50);
        assert_eq!(percentile(&many, 99), 99);
    }

    #[test]
    fn frame_stats_count_dropped_frames_against_the_display_deadline() {
        let stats = FrameStats::new(vec![100, 8333, 8334, 9000], 120);
        assert_eq!(stats.deadline_us, 8333);
        assert_eq!(stats.frames(), 4);
        assert_eq!(stats.dropped, 2);
        assert_eq!(stats.p50_us, 8333);
        assert_eq!(stats.p99_us, 9000);
        let empty = FrameStats::new(Vec::new(), 0);
        assert_eq!(
            empty.deadline_us,
            1_000_000 / u64::from(FALLBACK_REFRESH_HZ)
        );
        assert_eq!(empty.refresh_hz, FALLBACK_REFRESH_HZ);
        assert_eq!(empty.p50_us, 0);
        assert_eq!(empty.dropped, 0);
    }

    #[test]
    fn bounds_delta_reports_the_worst_edge_and_infinity_when_missing() {
        let left = bounds(1.0, 2.0, 3.0, 4.0);
        assert_eq!(bounds_delta(Some(left), Some(left)), 0.0);
        assert_eq!(
            bounds_delta(Some(left), Some(bounds(1.5, 2.0, 3.0, 4.0))),
            0.5
        );
        assert!(bounds_delta(Some(left), None).is_infinite());
        assert!(bounds_delta(None, None).is_infinite());
    }

    #[test]
    fn focus_cause_expects_a_ring_only_for_keyboard_focus() {
        assert!(FocusCause::Tab.expects_ring());
        assert!(!FocusCause::Click.expects_ring());
    }

    #[test]
    fn verdicts_serialise_and_name_every_failing_step() {
        let report = report();
        assert!(!report.passed());
        assert_eq!(report.failed_steps, vec!["hit_test_focus_and_type"]);
        let lines = report.to_lines();
        assert!(lines.contains("step=2 name=hit_test_focus_and_type verdict=fail"));
        assert!(lines.contains("click=1 expected=search page_point=30.0,26.0"));
        assert!(lines.contains("focus=1 by=click expected=search"));
        assert!(lines.contains("a11y=\"Workspace Search\" role=TextField"));
        assert!(lines.contains("frames=presented:3 p50_us:900 p99_us:12000"));
        assert!(lines.contains("result=fail steps=2 failed=1"));
        assert!(lines.contains("rss=start:1048576 end:1572864 peak:4194304"));
        assert_eq!(StepVerdict::pass("x", "y").verdict(), "pass");
        assert_eq!(StepVerdict::fail("x", "y").verdict(), "fail");
    }

    #[test]
    fn json_document_carries_every_measurement() {
        let json = report().to_json();
        for needle in [
            "\"live_window\": \"macos:layer-0\"",
            "\"window_number\": 42",
            "\"verdict\": \"fail\"",
            "\"hit_id\": \"search\"",
            "\"hit_bounds\": [12, 12, 220, 28]",
            "\"ring_painted\": false",
            "\"slot_bounds\": [12, 12, 220, 28]",
            "\"strict_process_isolation\": true",
            "\"restored_back\": true",
            "\"p99_us\": 12000",
            "\"dropped\": 1",
            "\"rss\": {\"start\": 1048576, \"end\": 1572864, \"peak\": 4194304}",
            "\"failed_steps\": [\"hit_test_focus_and_type\"]",
            "\"result\": \"fail\"",
        ] {
            assert!(json.contains(needle), "missing {needle} in {json}");
        }
        assert!(json.trim_end().ends_with('}'));
    }

    #[test]
    fn json_escapes_strings_and_renders_missing_measurements_as_null() {
        let mut report = report();
        report.close_reason = "user \"closed\"\n".to_owned();
        report.clicks[0].hit_id = None;
        report.a11y.clear();
        report.rss_start = None;
        let json = report.to_json();
        assert!(json.contains("\"hit_id\": null"), "{json}");
        assert!(json.contains("\"rss\": {\"start\": null"), "{json}");
        assert!(json.contains("user \\\"closed\\\"\\n"), "{json}");
        assert!(json.contains("\"accessibility\": [\n  ]"), "{json}");
    }
}
