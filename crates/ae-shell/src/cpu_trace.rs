#![forbid(unsafe_code)]

//! Frozen frame-request, damage-report, and opt-in CPU trace evidence contracts
//! (`aux-engine/cpu-trace@2`) shared across shell scheduling (`Node S`), live-page
//! render retention (`Node R`), compositor pacing (`Node C`), and qualification
//! harnesses (`Node T`/`Q`).
//!
//! Tracing is strictly opt-in via `AUX_CPU_TRACE_JSON=<path>` and incurs zero
//! allocations or I/O when unset.
//!
//! # Schema history
//!
//! * `@1` — counters, present/render duration percentiles, wake reasons.
//! * `@2` — adds the display-cadence and input-latency block that the ≥99 %
//!   on-time and ≤50 ms gates had always read but nothing ever wrote: observed
//!   refresh rate and its source, expected frames for the elapsed run, presented
//!   frames, present intervals, on-time present share, missed 120 Hz frames, and
//!   input-latency percentiles split by chrome/page. Every `@1` key keeps its
//!   name and meaning, so `@1` consumers keep working.
//!
//! # Input latency clock
//!
//! `NSEvent.timestamp` is not surfaced by the `ae-appkit` event pump, so the
//! arrival stamp is taken at the pump iteration that drained the OS event batch
//! (`WakeReason::UserInput`) or, for `--script` runs, at the scripted step
//! dispatch (`WakeReason::Journey`). A sample is closed by the first presentation
//! that uploads pixels ("shows the effect"), which also decides whether the
//! answer landed in the chrome band or the page. It is a drain-to-present
//! measurement, not a hardware-arrival-to-scanout one, and `input_latency_source`
//! says so in the output.
//!
//! `input_samples_from_os` versus `step_latency_samples` separates the two
//! populations: a scripted `--script` journey dispatches through
//! `handle_rich_event` instead of the `AppKit` queue, so under automation most
//! samples are step-dispatch samples. `input_*` covers both; `step_*` isolates the
//! scripted share. A `wait_ms` step also stamps, and a present that lands inside
//! the wait is attributed to it, so a mixed run's p95 is bounded by the longest
//! wait.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Environment variable that enables bounded JSON trace output on exit.
pub const CPU_TRACE_ENV: &str = "AUX_CPU_TRACE_JSON";

/// Frozen schema identifier emitted in trace JSON payloads.
pub const CPU_TRACE_SCHEMA: &str = "aux-engine/cpu-trace@2";

/// Environment override for the display refresh rate, in Hz.
///
/// The window owns the authoritative value (`Window::display_refresh_hz`),
/// but no scoped caller passes it in yet, so the harness probe or the measured
/// present cadence stands in. `refresh_source` records which one was used.
pub const REFRESH_HZ_ENV: &str = "AUX_CPU_TRACE_REFRESH_HZ";

/// Height of the browser chrome band in points, used to classify a presentation
/// as a chrome repaint rather than a page repaint.
pub const CHROME_BAND_PTS: u32 = 78;

/// A present interval within this many frame periods of the refresh counts as
/// on time; beyond it the frame missed its deadline.
pub const ON_TIME_FRAME_PERIODS_NUM: u32 = 3;
/// Denominator of [`ON_TIME_FRAME_PERIODS_NUM`] (1.5 periods = 3/2).
pub const ON_TIME_FRAME_PERIODS_DEN: u32 = 2;

/// Refresh assumed for 120 Hz miss accounting when the display rate is unknown.
pub const FALLBACK_NOMINAL_120_HZ: u32 = 120;

/// Age after which an unanswered input stops being attributed to a later frame.
pub const MAX_INPUT_AGE_MS: u64 = 1_500;

/// Upper bound on queued input stamps so a stalled host cannot grow the queue.
pub const MAX_PENDING_INPUTS: usize = 32;

/// Two stamps closer than this are one input burst, not two.
pub const INPUT_STAMP_DEDUPE_MS: u64 = 2;

/// Smallest present-interval sample set that can suggest a refresh rate.
const MIN_INTERVALS_FOR_REFRESH_MEASURE: usize = 16;

/// Upper bound on stored per-frame timing samples so multi-hour soaks stay O(1) memory.
pub const MAX_TIMING_SAMPLES: usize = 4096;

/// Why the native window event loop woke to run a shell scheduling step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReason {
    /// OS input event (mouse, keyboard, wheel, drag, focus).
    UserInput,
    /// Due JavaScript timer (`setTimeout` / `setInterval`).
    Timer,
    /// Display-paced animation or `requestAnimationFrame` opportunity.
    Animation,
    /// Pending network/navigation worker completion or loading indicator update.
    Navigation,
    /// Asynchronous subresource (image, font, stylesheet) arrival.
    ResourceArrival,
    /// Window resize, backing-scale change, theme change, or occlusion restore.
    AppearanceOrResize,
    /// Automated journey runner step timer (`--script`).
    Journey,
}

/// Visibility state of a native browser window used to suppress hidden paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowVisibility {
    /// Window is visible on screen and eligible to present frames.
    Visible,
    /// Window is completely occluded behind other windows.
    Occluded,
    /// Window is miniaturized into the Dock.
    Minimized,
    /// Window has been closed.
    Closed,
}

impl WindowVisibility {
    /// Whether presenting visual frames is meaningful in this visibility state.
    #[must_use]
    pub const fn should_paint(self) -> bool {
        matches!(self, Self::Visible)
    }
}

/// Coalesced request describing the next piece of work needed by a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRequest {
    /// Primary cause that scheduled this frame request.
    pub reason: WakeReason,
    /// Minimum delay before presentation (0 means immediate on next opportunity).
    pub earliest_present_after_ms: u64,
    /// Whether the active page viewport needs re-rendering or compositor commit.
    pub page_dirty: bool,
    /// Whether the browser chrome strip needs re-rendering.
    pub chrome_dirty: bool,
    /// Whether surface or navigation changes require a full page redraw.
    pub force_full_page: bool,
}

/// Explicit reason why a page render fell back to a full cold render.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FallbackReason {
    /// Incremental or retained fast path handled the frame.
    #[default]
    None,
    /// First rendered frame for this document or tab surface.
    FirstFrame,
    /// Viewport dimensions, DPR, or zoom factor changed.
    SurfaceChange,
    /// Document contained an external `<img>` / `<picture>` not yet retained.
    ExternalImage,
    /// Document referenced an external `<link rel="stylesheet">` or `@import`.
    ExternalStylesheet,
    /// Document referenced `@font-face` / webfont resources.
    WebFont,
    /// Document contained a `<canvas>` element.
    Canvas,
    /// Document contained an `<iframe>` or `<object>`.
    IframeOrObject,
    /// Document contained shadow roots.
    ShadowDom,
    /// Document required unretained `backdrop-filter` readback.
    BackdropFilter,
    /// Dirty coverage exceeded the threshold where full rasterization is cheaper.
    LargeDirtyArea,
    /// Safety fallback when dependency tracking could not prove narrow damage.
    UncertainDependency,
}

/// Device-pixel damage rectangle clamped to the rendered viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DamageRect {
    /// Left edge in device pixels.
    pub x: u32,
    /// Top edge in device pixels.
    pub y: u32,
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
}

impl DamageRect {
    /// Total device pixels covered by this rectangle.
    #[must_use]
    pub const fn pixel_area(self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }
}

/// Which rendering tier executed for a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderPath {
    /// No rendering work was needed (frame reused as-is).
    #[default]
    NoOp,
    /// Eligible transform/opacity/scroll update stayed in `ae-compositor`.
    CompositorOnly,
    /// Retained incremental renderer updated only dirty rects or scrolled rows.
    Incremental,
    /// Full cold render ran for an explicit [`FallbackReason`].
    FullFallback(FallbackReason),
}

/// Per-frame damage and cost report emitted by `ViewportRenderer` / compositor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DamageReport {
    /// Execution path taken by this frame.
    pub path: RenderPath,
    /// Whether style/layout/display-list work was skipped.
    pub reused_scene: bool,
    /// Whether unchanged pixels were blitted from the previous surface.
    pub blitted_previous: bool,
    /// Device-pixel dirty rectangles rasterized for this frame.
    pub dirty_rects: Vec<DamageRect>,
    /// Total device pixels rasterized on CPU.
    pub pixels_rasterized: u64,
    /// Total device pixels uploaded to the native presentation layer.
    pub pixels_uploaded: u64,
    /// Wall-clock render duration in microseconds.
    pub render_us: u64,
    /// Wall-clock presentation/upload duration in microseconds.
    pub present_us: u64,
    /// Whether any still-running, time-driven, visible animation remains active.
    pub has_active_animations: bool,
}

/// Aggregate wakeup counts broken down by [`WakeReason`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeCounters {
    /// OS input events.
    pub user_input: u64,
    /// Due JavaScript timers.
    pub timer: u64,
    /// Display-paced animation opportunities.
    pub animation: u64,
    /// Pending navigation updates.
    pub navigation: u64,
    /// Async subresource arrivals.
    pub resource_arrival: u64,
    /// Resize, appearance, or occlusion restore events.
    pub appearance_or_resize: u64,
    /// Journey automation runner ticks.
    pub journey: u64,
}

/// Aggregate full-render fallback counts broken down by [`FallbackReason`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FallbackCounters {
    /// Initial frame renders.
    pub first_frame: u64,
    /// Viewport, DPR, or zoom changes.
    pub surface_change: u64,
    /// External image fallbacks.
    pub external_image: u64,
    /// External stylesheet fallbacks.
    pub external_stylesheet: u64,
    /// Webfont fallbacks.
    pub web_font: u64,
    /// Canvas fallbacks.
    pub canvas: u64,
    /// Iframe or object fallbacks.
    pub iframe_or_object: u64,
    /// Shadow DOM fallbacks.
    pub shadow_dom: u64,
    /// Backdrop-filter fallbacks.
    pub backdrop_filter: u64,
    /// Large dirty area fallbacks.
    pub large_dirty_area: u64,
    /// Uncertain dependency safety fallbacks.
    pub uncertain_dependency: u64,
}

/// Bounded ring of microsecond samples for O(1)-memory p50/p95 reporting.
#[derive(Clone, Debug, Default)]
struct BoundedSamples {
    values: Vec<u64>,
    next_slot: usize,
}

impl BoundedSamples {
    fn push(&mut self, value: u64) {
        if self.values.len() < MAX_TIMING_SAMPLES {
            self.values.push(value);
        } else {
            self.values[self.next_slot] = value;
            self.next_slot = (self.next_slot + 1) % MAX_TIMING_SAMPLES;
        }
    }

    fn percentile_ms(&self, num: usize, den: usize) -> f64 {
        if self.values.is_empty() || den == 0 {
            return 0.0;
        }
        let mut sorted = self.values.clone();
        sorted.sort_unstable();
        let idx = ((sorted.len().saturating_sub(1)) * num) / den;
        #[allow(clippy::cast_precision_loss)]
        {
            sorted[idx] as f64 / 1000.0
        }
    }
}

/// One arrival stamp waiting for the presentation that shows its effect.
#[derive(Clone, Copy, Debug)]
struct InputStamp {
    at: Instant,
    /// `true` when the stamp is a real OS event batch drained by the pump.
    from_os: bool,
}

/// Opt-in bounded CPU/frame telemetry collector for native window runs.
#[derive(Clone, Debug)]
pub struct CpuTraceCollector {
    output_path: PathBuf,
    started_at: Instant,
    final_url: String,
    refresh_override_hz: Option<u32>,
    viewport_pts: (u32, u32),
    backing_scale: f64,
    wakeups: u64,
    wake_reasons: WakeCounters,
    ticks_run: u64,
    ticks_mutated: u64,
    page_renders: u64,
    incremental_renders: u64,
    compositor_only_frames: u64,
    full_fallbacks: u64,
    fallback_reasons: FallbackCounters,
    presents: u64,
    hidden_paints: u64,
    pixels_rasterized: u64,
    pixels_uploaded: u64,
    render_us: BoundedSamples,
    present_us: BoundedSamples,
    present_intervals: BoundedSamples,
    input_latency: BoundedSamples,
    input_latency_chrome: BoundedSamples,
    input_latency_page: BoundedSamples,
    step_latency: BoundedSamples,
    pending_inputs: VecDeque<InputStamp>,
    last_present_at: Option<Instant>,
    present_intervals_count: u64,
    present_intervals_all: u64,
    on_time_frames: u64,
    last_render_animated: bool,
    animation_wakes_since_present: u64,
    input_since_present: bool,
    missed_120hz_frames: u64,
    input_samples: u64,
    input_samples_from_os: u64,
    input_superseded: u64,
    max_queue_depth: u64,
}

impl CpuTraceCollector {
    /// Creates a collector targeting `output_path`.
    #[must_use]
    pub fn new(output_path: PathBuf, viewport_pts: (u32, u32), backing_scale: f64) -> Self {
        Self::build(output_path, viewport_pts, backing_scale, env_refresh_hz())
    }

    /// Builds a collector with an explicit refresh override (used by tests and
    /// by [`Self::new`] after reading [`REFRESH_HZ_ENV`]).
    fn build(
        output_path: PathBuf,
        viewport_pts: (u32, u32),
        backing_scale: f64,
        refresh_override_hz: Option<u32>,
    ) -> Self {
        Self {
            output_path,
            started_at: Instant::now(),
            final_url: String::new(),
            refresh_override_hz,
            viewport_pts,
            backing_scale,
            wakeups: 0,
            wake_reasons: WakeCounters::default(),
            ticks_run: 0,
            ticks_mutated: 0,
            page_renders: 0,
            incremental_renders: 0,
            compositor_only_frames: 0,
            full_fallbacks: 0,
            fallback_reasons: FallbackCounters::default(),
            presents: 0,
            hidden_paints: 0,
            pixels_rasterized: 0,
            pixels_uploaded: 0,
            render_us: BoundedSamples::default(),
            present_us: BoundedSamples::default(),
            present_intervals: BoundedSamples::default(),
            input_latency: BoundedSamples::default(),
            input_latency_chrome: BoundedSamples::default(),
            input_latency_page: BoundedSamples::default(),
            step_latency: BoundedSamples::default(),
            pending_inputs: VecDeque::new(),
            last_present_at: None,
            present_intervals_count: 0,
            present_intervals_all: 0,
            on_time_frames: 0,
            last_render_animated: false,
            animation_wakes_since_present: 0,
            input_since_present: false,
            missed_120hz_frames: 0,
            input_samples: 0,
            input_samples_from_os: 0,
            input_superseded: 0,
            max_queue_depth: 0,
        }
    }

    /// Returns a collector when `AUX_CPU_TRACE_JSON` is set and non-empty, else `None`.
    #[must_use]
    pub fn from_env(viewport_pts: (u32, u32), backing_scale: f64) -> Option<Self> {
        let raw = std::env::var_os(CPU_TRACE_ENV)?;
        if raw.is_empty() {
            return None;
        }
        Some(Self::new(PathBuf::from(raw), viewport_pts, backing_scale))
    }

    /// Output path where JSON will be written on [`Self::flush_to_disk`].
    #[must_use]
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Updates metadata recorded at window close.
    pub fn update_context(
        &mut self,
        final_url: &str,
        viewport_pts: (u32, u32),
        backing_scale: f64,
    ) {
        self.final_url.clear();
        self.final_url.push_str(final_url);
        self.viewport_pts = viewport_pts;
        self.backing_scale = backing_scale;
    }

    /// Records one event-loop wakeup and its primary reason.
    ///
    /// `UserInput` (a drained OS event batch) and `Journey` (a scripted step
    /// dispatch) also stamp an input arrival for latency accounting.
    pub fn record_wakeup(&mut self, reason: WakeReason) {
        match reason {
            WakeReason::UserInput => self.stamp_input(true),
            WakeReason::Journey => self.stamp_input(false),
            WakeReason::Animation => {
                self.animation_wakes_since_present =
                    self.animation_wakes_since_present.saturating_add(1);
            }
            _ => {}
        }
        self.wakeups = self.wakeups.saturating_add(1);
        match reason {
            WakeReason::UserInput => {
                self.wake_reasons.user_input = self.wake_reasons.user_input.saturating_add(1);
            }
            WakeReason::Timer => {
                self.wake_reasons.timer = self.wake_reasons.timer.saturating_add(1);
            }
            WakeReason::Animation => {
                self.wake_reasons.animation = self.wake_reasons.animation.saturating_add(1);
            }
            WakeReason::Navigation => {
                self.wake_reasons.navigation = self.wake_reasons.navigation.saturating_add(1);
            }
            WakeReason::ResourceArrival => {
                self.wake_reasons.resource_arrival =
                    self.wake_reasons.resource_arrival.saturating_add(1);
            }
            WakeReason::AppearanceOrResize => {
                self.wake_reasons.appearance_or_resize =
                    self.wake_reasons.appearance_or_resize.saturating_add(1);
            }
            WakeReason::Journey => {
                self.wake_reasons.journey = self.wake_reasons.journey.saturating_add(1);
            }
        }
    }

    /// Records one browser tick and whether it mutated observable DOM/style state.
    pub fn record_tick(&mut self, mutated: bool) {
        self.ticks_run = self.ticks_run.saturating_add(1);
        if mutated {
            self.ticks_mutated = self.ticks_mutated.saturating_add(1);
        }
    }

    /// Records one page render/composition outcome from a [`DamageReport`].
    pub fn record_render(&mut self, report: &DamageReport) {
        self.page_renders = self.page_renders.saturating_add(1);
        match report.path {
            RenderPath::NoOp => {}
            RenderPath::CompositorOnly => {
                self.compositor_only_frames = self.compositor_only_frames.saturating_add(1);
            }
            RenderPath::Incremental => {
                self.incremental_renders = self.incremental_renders.saturating_add(1);
            }
            RenderPath::FullFallback(reason) => {
                self.full_fallbacks = self.full_fallbacks.saturating_add(1);
                self.bump_fallback(reason);
            }
        }
        self.last_render_animated = report.has_active_animations;
        self.pixels_rasterized = self
            .pixels_rasterized
            .saturating_add(report.pixels_rasterized);
        self.render_us.push(report.render_us);
    }

    /// Records one native surface presentation and whether the window was hidden.
    pub fn record_present(
        &mut self,
        visibility: WindowVisibility,
        pixels_uploaded: u64,
        present_us: u64,
        queue_depth: u64,
    ) {
        self.presents = self.presents.saturating_add(1);
        if !visibility.should_paint() {
            self.hidden_paints = self.hidden_paints.saturating_add(1);
        }
        self.record_present_cadence(visibility);
        if pixels_uploaded > 0 {
            self.close_input_sample(pixels_uploaded);
        }
        self.pixels_uploaded = self.pixels_uploaded.saturating_add(pixels_uploaded);
        self.present_us.push(present_us);
        self.max_queue_depth = self.max_queue_depth.max(queue_depth);
    }

    /// Classifies the gap since the previous presentation against the refresh.
    ///
    /// Hidden presents are excluded: an occluded window is not paced by the
    /// display, so counting its gaps would invent missed frames.
    fn record_present_cadence(&mut self, visibility: WindowVisibility) {
        let now = Instant::now();
        let previous = self.last_present_at.replace(now);
        // "Active" is any frame the host was working for: an animation frame, or
        // one answering input. A caret/edit repaint is interaction-driven and is
        // not reported as an active animation, but it is still a paced frame.
        let was_animating = self.last_render_animated
            || self.animation_wakes_since_present > 0
            || self.input_since_present;
        self.animation_wakes_since_present = 0;
        self.input_since_present = false;
        if !visibility.should_paint() {
            return;
        }
        let Some(previous) = previous else {
            return;
        };
        let interval_us =
            u64::try_from(now.saturating_duration_since(previous).as_micros()).unwrap_or(u64::MAX);
        self.present_intervals_all = self.present_intervals_all.saturating_add(1);
        // Only an interval the host was animating for can miss a display deadline.
        // Counting a settled document's gaps would score it at a few percent on
        // time purely because nothing was scheduled.
        if !was_animating {
            return;
        }
        self.present_intervals.push(interval_us);
        self.present_intervals_count = self.present_intervals_count.saturating_add(1);
        let deadline_us = self.on_time_deadline_us();
        if interval_us <= deadline_us {
            self.on_time_frames = self.on_time_frames.saturating_add(1);
        }
        let nominal_120_us = 1_000_000 / u64::from(FALLBACK_NOMINAL_120_HZ);
        if interval_us.saturating_mul(u64::from(ON_TIME_FRAME_PERIODS_DEN))
            > nominal_120_us.saturating_mul(u64::from(ON_TIME_FRAME_PERIODS_NUM))
        {
            self.missed_120hz_frames = self.missed_120hz_frames.saturating_add(1);
        }
    }

    /// Queues an input arrival stamp, dropping any stamp that has gone stale.
    fn stamp_input(&mut self, from_os: bool) {
        let now = Instant::now();
        if let Some(last) = self.pending_inputs.back()
            && now.saturating_duration_since(last.at).as_millis()
                < u128::from(INPUT_STAMP_DEDUPE_MS)
        {
            return;
        }
        self.expire_inputs(now);
        if self.pending_inputs.len() >= MAX_PENDING_INPUTS {
            self.pending_inputs.pop_front();
            self.input_superseded = self.input_superseded.saturating_add(1);
        }
        self.input_since_present = true;
        self.pending_inputs
            .push_back(InputStamp { at: now, from_os });
    }

    /// Drops stamps older than [`MAX_INPUT_AGE_MS`]; they are counted as
    /// superseded instead of being attributed to a much later frame.
    fn expire_inputs(&mut self, now: Instant) {
        while let Some(front) = self.pending_inputs.front() {
            if now.saturating_duration_since(front.at).as_millis() <= u128::from(MAX_INPUT_AGE_MS) {
                break;
            }
            self.pending_inputs.pop_front();
            self.input_superseded = self.input_superseded.saturating_add(1);
        }
    }

    /// Closes the oldest pending input with the presentation that shows it.
    fn close_input_sample(&mut self, pixels_uploaded: u64) {
        let now = Instant::now();
        self.expire_inputs(now);
        let Some(stamp) = self.pending_inputs.pop_front() else {
            return;
        };
        let latency_us =
            u64::try_from(now.saturating_duration_since(stamp.at).as_micros()).unwrap_or(u64::MAX);
        self.input_samples = self.input_samples.saturating_add(1);
        if stamp.from_os {
            self.input_samples_from_os = self.input_samples_from_os.saturating_add(1);
        } else {
            self.step_latency.push(latency_us);
        }
        if pixels_uploaded == self.chrome_band_pixels() {
            self.input_latency_chrome.push(latency_us);
        } else {
            self.input_latency_page.push(latency_us);
        }
        self.input_latency.push(latency_us);
    }

    /// Device pixels covered by the chrome band for the current viewport.
    #[must_use]
    fn chrome_band_pixels(&self) -> u64 {
        let scale = self.backing_scale.max(1.0);
        let scale_squared = (scale * scale).round();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let side = ((u64::from(self.viewport_pts.0) as f64) * scale_squared).round() as u64;
        side.saturating_mul(u64::from(CHROME_BAND_PTS))
    }

    /// Intervals up to this many microseconds count as on time at the refresh.
    #[must_use]
    fn on_time_deadline_us(&self) -> u64 {
        let refresh = self.refresh_hz();
        if refresh == 0 {
            let period = 1_000_000 / u64::from(FALLBACK_NOMINAL_120_HZ);
            return period.saturating_mul(u64::from(ON_TIME_FRAME_PERIODS_NUM))
                / u64::from(ON_TIME_FRAME_PERIODS_DEN);
        }
        let period = 1_000_000 / u64::from(refresh);
        period.saturating_mul(u64::from(ON_TIME_FRAME_PERIODS_NUM))
            / u64::from(ON_TIME_FRAME_PERIODS_DEN)
    }

    /// Effective refresh rate: environment probe, then measured cadence, then 0.
    #[must_use]
    pub fn refresh_hz(&self) -> u32 {
        if let Some(hz) = self.refresh_override_hz {
            return hz;
        }
        self.measured_refresh_hz().unwrap_or(0)
    }

    /// A short label naming where [`Self::refresh_hz`] came from.
    #[must_use]
    pub fn refresh_source(&self) -> &'static str {
        if self.refresh_override_hz.is_some() {
            return "env-probe";
        }
        if self.measured_refresh_hz().is_some() {
            return "measured-present-cadence";
        }
        "unavailable"
    }

    /// Fastest credible cadence in the samples: the median of the shortest quarter.
    ///
    /// The fastest gaps are the least contended ones, so they approximate the
    /// panel rate; the median of that quarter resists one lucky outlier.
    #[must_use]
    fn measured_refresh_hz(&self) -> Option<u32> {
        if self.present_intervals.values.len() < MIN_INTERVALS_FOR_REFRESH_MEASURE {
            return None;
        }
        let mut sorted = self.present_intervals.values.clone();
        sorted.sort_unstable();
        let take = (sorted.len() / 4).max(1);
        let fastest = sorted.get(..take)?;
        let median = fastest[fastest.len() / 2];
        if median == 0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        let hz = (1_000_000.0 / median as f64).round();
        if !(24.0..=480.0).contains(&hz) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(hz as u32)
    }

    fn bump_fallback(&mut self, reason: FallbackReason) {
        match reason {
            FallbackReason::None => {}
            FallbackReason::FirstFrame => {
                self.fallback_reasons.first_frame =
                    self.fallback_reasons.first_frame.saturating_add(1);
            }
            FallbackReason::SurfaceChange => {
                self.fallback_reasons.surface_change =
                    self.fallback_reasons.surface_change.saturating_add(1);
            }
            FallbackReason::ExternalImage => {
                self.fallback_reasons.external_image =
                    self.fallback_reasons.external_image.saturating_add(1);
            }
            FallbackReason::ExternalStylesheet => {
                self.fallback_reasons.external_stylesheet =
                    self.fallback_reasons.external_stylesheet.saturating_add(1);
            }
            FallbackReason::WebFont => {
                self.fallback_reasons.web_font = self.fallback_reasons.web_font.saturating_add(1);
            }
            FallbackReason::Canvas => {
                self.fallback_reasons.canvas = self.fallback_reasons.canvas.saturating_add(1);
            }
            FallbackReason::IframeOrObject => {
                self.fallback_reasons.iframe_or_object =
                    self.fallback_reasons.iframe_or_object.saturating_add(1);
            }
            FallbackReason::ShadowDom => {
                self.fallback_reasons.shadow_dom =
                    self.fallback_reasons.shadow_dom.saturating_add(1);
            }
            FallbackReason::BackdropFilter => {
                self.fallback_reasons.backdrop_filter =
                    self.fallback_reasons.backdrop_filter.saturating_add(1);
            }
            FallbackReason::LargeDirtyArea => {
                self.fallback_reasons.large_dirty_area =
                    self.fallback_reasons.large_dirty_area.saturating_add(1);
            }
            FallbackReason::UncertainDependency => {
                self.fallback_reasons.uncertain_dependency =
                    self.fallback_reasons.uncertain_dependency.saturating_add(1);
            }
        }
    }

    /// Serializes the collected counters into frozen `aux-engine/cpu-trace@1` JSON.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_json(&self) -> String {
        let duration_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let render_p50 = self.render_us.percentile_ms(50, 100);
        let render_p95 = self.render_us.percentile_ms(95, 100);
        let present_p50 = self.present_us.percentile_ms(50, 100);
        let present_p95 = self.present_us.percentile_ms(95, 100);
        let w = &self.wake_reasons;
        let f = &self.fallback_reasons;
        let mut out = String::with_capacity(1024);
        let _ = writeln!(out, "{{");
        let _ = writeln!(out, "  \"schema\": \"{CPU_TRACE_SCHEMA}\",");
        let _ = writeln!(
            out,
            "  \"final_url\": \"{}\",",
            escape_json_str(&self.final_url)
        );
        let _ = writeln!(
            out,
            "  \"viewport_pts\": [{}, {}],",
            self.viewport_pts.0, self.viewport_pts.1
        );
        let _ = writeln!(out, "  \"backing_scale\": {:.2},", self.backing_scale);
        let _ = writeln!(out, "  \"duration_ms\": {duration_ms},");
        let _ = writeln!(out, "  \"wakeups\": {},", self.wakeups);
        let _ = writeln!(out, "  \"wake_reasons\": {{");
        let _ = writeln!(out, "    \"user_input\": {},", w.user_input);
        let _ = writeln!(out, "    \"timer\": {},", w.timer);
        let _ = writeln!(out, "    \"animation\": {},", w.animation);
        let _ = writeln!(out, "    \"navigation\": {},", w.navigation);
        let _ = writeln!(out, "    \"resource_arrival\": {},", w.resource_arrival);
        let _ = writeln!(
            out,
            "    \"appearance_or_resize\": {},",
            w.appearance_or_resize
        );
        let _ = writeln!(out, "    \"journey\": {}", w.journey);
        let _ = writeln!(out, "  }},");
        let _ = writeln!(out, "  \"ticks_run\": {},", self.ticks_run);
        let _ = writeln!(out, "  \"ticks_mutated\": {},", self.ticks_mutated);
        let _ = writeln!(out, "  \"page_renders\": {},", self.page_renders);
        let _ = writeln!(
            out,
            "  \"incremental_renders\": {},",
            self.incremental_renders
        );
        let _ = writeln!(
            out,
            "  \"compositor_only_frames\": {},",
            self.compositor_only_frames
        );
        let _ = writeln!(out, "  \"full_fallbacks\": {},", self.full_fallbacks);
        let _ = writeln!(out, "  \"fallback_reasons\": {{");
        let _ = writeln!(out, "    \"first_frame\": {},", f.first_frame);
        let _ = writeln!(out, "    \"surface_change\": {},", f.surface_change);
        let _ = writeln!(out, "    \"external_image\": {},", f.external_image);
        let _ = writeln!(
            out,
            "    \"external_stylesheet\": {},",
            f.external_stylesheet
        );
        let _ = writeln!(out, "    \"web_font\": {},", f.web_font);
        let _ = writeln!(out, "    \"canvas\": {},", f.canvas);
        let _ = writeln!(out, "    \"iframe_or_object\": {},", f.iframe_or_object);
        let _ = writeln!(out, "    \"shadow_dom\": {},", f.shadow_dom);
        let _ = writeln!(out, "    \"backdrop_filter\": {},", f.backdrop_filter);
        let _ = writeln!(out, "    \"large_dirty_area\": {},", f.large_dirty_area);
        let _ = writeln!(
            out,
            "    \"uncertain_dependency\": {}",
            f.uncertain_dependency
        );
        let _ = writeln!(out, "  }},");
        let _ = writeln!(out, "  \"presents\": {},", self.presents);
        let _ = writeln!(out, "  \"hidden_paints\": {},", self.hidden_paints);
        let _ = writeln!(out, "  \"pixels_rasterized\": {},", self.pixels_rasterized);
        let _ = writeln!(out, "  \"pixels_uploaded\": {},", self.pixels_uploaded);
        let _ = writeln!(out, "  \"render_ms_p50\": {render_p50:.3},");
        let _ = writeln!(out, "  \"render_ms_p95\": {render_p95:.3},");
        let _ = writeln!(out, "  \"present_ms_p50\": {present_p50:.3},");
        let _ = writeln!(out, "  \"present_ms_p95\": {present_p95:.3},");
        let _ = writeln!(out, "  \"max_queue_depth\": {},", self.max_queue_depth);

        // @2 display-cadence and input-latency block.
        let refresh_hz = self.refresh_hz();
        let expected_frames = if refresh_hz == 0 {
            0
        } else {
            let elapsed_us =
                u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX);
            let period_us = 1_000_000 / u64::from(refresh_hz);
            elapsed_us.checked_div(period_us).unwrap_or(0)
        };
        #[allow(clippy::cast_precision_loss)]
        let on_time_pct = if self.present_intervals_count == 0 {
            0.0
        } else {
            (self.on_time_frames as f64 / self.present_intervals_count as f64) * 100.0
        };
        let interval_p50 = self.present_intervals.percentile_ms(50, 100);
        let interval_p95 = self.present_intervals.percentile_ms(95, 100);
        let input_p50 = self.input_latency.percentile_ms(50, 100);
        let input_p95 = self.input_latency.percentile_ms(95, 100);
        let chrome_p50 = self.input_latency_chrome.percentile_ms(50, 100);
        let chrome_p95 = self.input_latency_chrome.percentile_ms(95, 100);
        let page_p50 = self.input_latency_page.percentile_ms(50, 100);
        let page_p95 = self.input_latency_page.percentile_ms(95, 100);
        let step_p50 = self.step_latency.percentile_ms(50, 100);
        let step_p95 = self.step_latency.percentile_ms(95, 100);
        let _ = writeln!(out, "  \"refresh_hz\": {refresh_hz},");
        let _ = writeln!(out, "  \"refresh_source\": \"{}\",", self.refresh_source());
        let _ = writeln!(out, "  \"expected_frames\": {expected_frames},");
        let _ = writeln!(out, "  \"presented_frames\": {},", self.presents);
        let _ = writeln!(
            out,
            "  \"present_intervals\": {},",
            self.present_intervals_count
        );
        let _ = writeln!(
            out,
            "  \"present_intervals_all\": {},",
            self.present_intervals_all
        );
        #[allow(clippy::cast_precision_loss)]
        let on_time_all_pct = if self.present_intervals_all == 0 {
            0.0
        } else {
            (self.on_time_frames as f64 / self.present_intervals_all as f64) * 100.0
        };
        let _ = writeln!(out, "  \"on_time_60hz_pct_all\": {on_time_all_pct:.3},");
        let _ = writeln!(out, "  \"on_time_frames\": {},", self.on_time_frames);
        let _ = writeln!(out, "  \"on_time_60hz_pct\": {on_time_pct:.3},");
        let _ = writeln!(
            out,
            "  \"missed_120hz_frames\": {},",
            self.missed_120hz_frames
        );
        let _ = writeln!(out, "  \"present_interval_ms_p50\": {interval_p50:.3},");
        let _ = writeln!(out, "  \"present_interval_ms_p95\": {interval_p95:.3},");
        let _ = writeln!(out, "  \"input_samples\": {},", self.input_samples);
        let _ = writeln!(
            out,
            "  \"input_samples_from_os\": {},",
            self.input_samples_from_os
        );
        let _ = writeln!(out, "  \"input_superseded\": {},", self.input_superseded);
        let _ = writeln!(
            out,
            "  \"input_unanswered\": {},",
            self.pending_inputs.len()
        );
        let _ = writeln!(out, "  \"input_latency_ms_p50\": {input_p50:.3},");
        let _ = writeln!(out, "  \"input_latency_ms_p95\": {input_p95:.3},");
        let _ = writeln!(out, "  \"input_latency_chrome_ms_p50\": {chrome_p50:.3},");
        let _ = writeln!(out, "  \"input_latency_chrome_ms_p95\": {chrome_p95:.3},");
        let _ = writeln!(out, "  \"input_latency_page_ms_p50\": {page_p50:.3},");
        let _ = writeln!(out, "  \"input_latency_page_ms_p95\": {page_p95:.3},");
        let _ = writeln!(
            out,
            "  \"step_latency_samples\": {},",
            self.step_latency.values.len()
        );
        let _ = writeln!(out, "  \"step_latency_ms_p50\": {step_p50:.3},");
        let _ = writeln!(out, "  \"step_latency_ms_p95\": {step_p95:.3},");
        let _ = writeln!(
            out,
            "  \"input_latency_source\": \"pump-drain-or-scripted-step-to-first-uploading-present\","
        );
        let _ = writeln!(out, "  \"on_time_period_tolerance\": 1.5");
        let _ = writeln!(out, "}}");
        out
    }

    /// Writes the serialized JSON trace to [`Self::output_path`], creating parent directories.
    ///
    /// # Errors
    /// Returns a human-readable error if directory creation or file writing fails.
    pub fn flush_to_disk(&self) -> Result<(), String> {
        if let Some(parent) = self.output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("create trace dir {}: {err}", parent.display()))?;
        }
        std::fs::write(&self.output_path, self.to_json())
            .map_err(|err| format!("write trace {}: {err}", self.output_path.display()))
    }
}

/// Reads the optional refresh probe from the environment.
fn env_refresh_hz() -> Option<u32> {
    std::env::var(REFRESH_HZ_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|hz| (24..=480).contains(hz))
}

fn escape_json_str(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(escaped, "\\u{:04x}", c as u32);
            }
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn collector(refresh: Option<u32>) -> CpuTraceCollector {
        CpuTraceCollector::build(
            PathBuf::from("/tmp/never-written.json"),
            (900, 620),
            2.0,
            refresh,
        )
    }

    fn chrome_band_bytes(trace: &CpuTraceCollector) -> u64 {
        trace.chrome_band_pixels()
    }

    fn present_after(trace: &mut CpuTraceCollector, delay_ms: u64, pixels: u64) {
        // Pin the previous present's timestamp to the exact requested gap so
        // scheduler oversleep under parallel test load cannot turn an 8 ms gap
        // into a 12.5 ms+ miss.
        if trace.last_present_at.is_some() {
            let now = Instant::now();
            trace.last_present_at = Some(
                now.checked_sub(Duration::from_millis(delay_ms))
                    .unwrap_or(now),
            );
        }
        trace.record_present(WindowVisibility::Visible, pixels, 100, 0);
    }

    /// Marks the next frames as animation frames, which is what on-time means.
    fn mark_animating(trace: &mut CpuTraceCollector) {
        trace.record_wakeup(WakeReason::Animation);
        trace.record_render(&DamageReport {
            has_active_animations: true,
            ..DamageReport::default()
        });
    }

    #[test]
    fn chrome_band_matches_a_900pt_wide_retina_strip() {
        // 900 pt * 78 pt * 2x * 2x = 280_800 device pixels.
        assert_eq!(chrome_band_bytes(&collector(Some(120))), 280_800);
        let scale_one =
            CpuTraceCollector::build(PathBuf::from("/tmp/x.json"), (900, 620), 1.0, None);
        assert_eq!(chrome_band_bytes(&scale_one), 70_200);
    }

    #[test]
    fn refresh_prefers_the_override_and_reports_its_source() {
        let trace = collector(Some(60));
        assert_eq!(trace.refresh_hz(), 60);
        assert_eq!(trace.refresh_source(), "env-probe");
        let unknown = collector(None);
        assert_eq!(unknown.refresh_hz(), 0);
        assert_eq!(unknown.refresh_source(), "unavailable");
    }

    #[test]
    fn on_time_counts_frames_inside_one_and_a_half_periods() {
        let mut trace = collector(Some(120)); // 8.33 ms period, 12.5 ms tolerance
        mark_animating(&mut trace);
        present_after(&mut trace, 8, 1);
        mark_animating(&mut trace);
        present_after(&mut trace, 8, 1);
        mark_animating(&mut trace);
        present_after(&mut trace, 40, 1);
        let json = trace.to_json();
        assert!(json.contains("\"present_intervals\": 2"), "{json}");
        assert!(json.contains("\"on_time_frames\": 1"), "{json}");
        assert!(json.contains("\"missed_120hz_frames\": 1"), "{json}");
        assert!(json.contains("\"on_time_60hz_pct\": 50.000"), "{json}");
    }

    #[test]
    fn hidden_presents_do_not_count_as_missed_frames() {
        let mut trace = collector(Some(120));
        mark_animating(&mut trace);
        trace.record_present(WindowVisibility::Visible, 1, 10, 0);
        std::thread::sleep(Duration::from_millis(30));
        trace.record_present(WindowVisibility::Occluded, 1, 10, 0);
        std::thread::sleep(Duration::from_millis(30));
        trace.record_present(WindowVisibility::Visible, 1, 10, 0);
        let json = trace.to_json();
        assert!(json.contains("\"present_intervals\": 1"), "{json}");
        assert!(json.contains("\"missed_120hz_frames\": 1"), "{json}");
    }

    #[test]
    fn an_idle_page_is_not_scored_on_animation_cadence() {
        let mut trace = collector(Some(120));
        // Two starts 40 ms apart with no animation anywhere: counted as display
        // activity, but not as an on-time animation interval.
        present_after(&mut trace, 0, 1);
        present_after(&mut trace, 40, 1);
        let json = trace.to_json();
        assert!(json.contains("\"present_intervals\": 0"), "{json}");
        assert!(json.contains("\"present_intervals_all\": 1"), "{json}");
        assert!(json.contains("\"on_time_60hz_pct_all\": 0.000"), "{json}");

        // The same gap while animating is a miss.
        mark_animating(&mut trace);
        present_after(&mut trace, 40, 1);
        assert!(trace.to_json().contains("\"present_intervals\": 1"));
    }

    #[test]
    fn input_latency_is_split_by_the_answering_frame() {
        let mut trace = collector(Some(120));
        let chrome = chrome_band_bytes(&trace);
        trace.record_wakeup(WakeReason::UserInput);
        // Backdate the stamps by the exact intended answer latencies instead of
        // sleeping, so parallel test-load oversleep cannot leave the 8..=30 ms
        // chrome window.
        if let Some(stamp) = trace.pending_inputs.front_mut() {
            stamp.at -= Duration::from_millis(12);
        }
        trace.record_present(WindowVisibility::Visible, chrome, 10, 0);
        trace.stamp_input(true);
        if let Some(stamp) = trace.pending_inputs.front_mut() {
            stamp.at -= Duration::from_millis(30);
        }
        trace.record_present(WindowVisibility::Visible, 9_000, 10, 0);
        assert_eq!(trace.input_samples, 2);
        assert_eq!(trace.input_samples_from_os, 2);
        // The chrome answer was slept 12 ms, the page answer 30 ms: the split must
        // follow the answering frame, not the stamp order, and stay in that order.
        let chrome = trace.input_latency_chrome.percentile_ms(50, 100);
        let page = trace.input_latency_page.percentile_ms(50, 100);
        assert!((8.0..=30.0).contains(&chrome), "chrome p50 {chrome}");
        assert!((25.0..=250.0).contains(&page), "page p50 {page}");
        assert!(
            chrome < page,
            "chrome {chrome} should answer faster than page {page}"
        );
        let json = trace.to_json();
        assert!(json.contains("\"input_latency_chrome_ms_p50\""), "{json}");
        assert!(json.contains("\"input_latency_page_ms_p50\""), "{json}");
    }

    #[test]
    fn an_upload_free_present_does_not_close_an_input() {
        let mut trace = collector(Some(120));
        trace.record_wakeup(WakeReason::UserInput);
        trace.record_present(WindowVisibility::Visible, 0, 10, 0);
        assert!(trace.to_json().contains("\"input_samples\": 0"));
        trace.record_present(WindowVisibility::Visible, 9_000, 10, 0);
        assert_eq!(trace.input_samples, 1);
    }

    #[test]
    fn stale_inputs_are_dropped_instead_of_attributed_to_a_later_frame() {
        let mut trace = collector(Some(120));
        trace.stamp_input(false);
        std::thread::sleep(Duration::from_millis(60));
        trace.stamp_input(false);
        trace.pending_inputs.front_mut().unwrap().at -= Duration::from_millis(MAX_INPUT_AGE_MS);
        trace.record_present(WindowVisibility::Visible, 9_000, 10, 0);
        let json = trace.to_json();
        assert!(json.contains("\"input_superseded\": 1"), "{json}");
        assert!(json.contains("\"input_samples\": 1"), "{json}");
    }

    #[test]
    fn schema_is_bumped_and_old_keys_survive() {
        let json = collector(Some(60)).to_json();
        assert!(json.contains("\"schema\": \"aux-engine/cpu-trace@2\""));
        for key in [
            "present_ms_p50",
            "present_ms_p95",
            "presents",
            "max_queue_depth",
            "wake_reasons",
            "fallback_reasons",
        ] {
            assert!(json.contains(key), "@1 key {key} vanished");
        }
        assert!(json.contains("\"on_time_period_tolerance\": 1.5"));
    }
}
