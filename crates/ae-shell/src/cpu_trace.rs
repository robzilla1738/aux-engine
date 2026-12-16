#![forbid(unsafe_code)]

//! Frozen frame-request, damage-report, and opt-in CPU trace evidence contracts
//! (`aux-engine/cpu-trace@1`) shared across shell scheduling (`Node S`), live-page
//! render retention (`Node R`), compositor pacing (`Node C`), and qualification
//! harnesses (`Node T`/`Q`).
//!
//! Tracing is strictly opt-in via `AUX_CPU_TRACE_JSON=<path>` and incurs zero
//! allocations or I/O when unset.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Environment variable that enables bounded JSON trace output on exit.
pub const CPU_TRACE_ENV: &str = "AUX_CPU_TRACE_JSON";

/// Frozen schema identifier emitted in trace JSON payloads.
pub const CPU_TRACE_SCHEMA: &str = "aux-engine/cpu-trace@1";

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

/// Opt-in bounded CPU/frame telemetry collector for native window runs.
#[derive(Clone, Debug)]
pub struct CpuTraceCollector {
    output_path: PathBuf,
    started_at: Instant,
    final_url: String,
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
    max_queue_depth: u64,
}

impl CpuTraceCollector {
    /// Creates a collector targeting `output_path`.
    #[must_use]
    pub fn new(output_path: PathBuf, viewport_pts: (u32, u32), backing_scale: f64) -> Self {
        Self {
            output_path,
            started_at: Instant::now(),
            final_url: String::new(),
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
    pub fn record_wakeup(&mut self, reason: WakeReason) {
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
        self.pixels_uploaded = self.pixels_uploaded.saturating_add(pixels_uploaded);
        self.present_us.push(present_us);
        self.max_queue_depth = self.max_queue_depth.max(queue_depth);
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
        let _ = writeln!(out, "  \"max_queue_depth\": {}", self.max_queue_depth);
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
