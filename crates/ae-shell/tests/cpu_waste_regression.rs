#![forbid(unsafe_code)]

//! Focused Node P CPU-waste and frozen telemetry contract regression tests.
//!
//! Guards the core invariants established in the CPU Moonshot baseline profile:
//! 1. Repeating a static viewport render performs zero dirty-pixel rasterization.
//! 2. Localized CSS `@keyframes` damage on a multi-card viewport stays bounded
//!    to the changed region instead of rasterizing the full Retina surface.
//! 3. Advancing `InteractiveBrowser::tick` on a static page without timers or
//!    `requestAnimationFrame` reports zero work (`Ok(false)`).
//! 4. The frozen `aux-engine/cpu-trace@1` contract (`CpuTraceCollector`) stays
//!    bounded in memory, counts every wake/fallback/hidden-paint reason, and
//!    returns `None` when `AUX_CPU_TRACE_JSON` is unset.

use std::fmt::Write as _;
use std::path::PathBuf;

use ae_dom::Document;
use ae_embed::sdk::HostSurface;
use ae_shell::cpu_trace::{
    CPU_TRACE_SCHEMA, CpuTraceCollector, DamageRect, DamageReport, FallbackReason,
    MAX_TIMING_SAMPLES, RenderPath, WakeReason, WindowVisibility,
};
use ae_shell::{InteractiveBrowser, ProcessLauncher, ViewportRenderer};
use ae_shell_headless::render::RenderOptions;

type TestResult = Result<(), String>;

/// The real renderer next to the test binary, for tests that read the child.
fn launcher() -> ProcessLauncher {
    let renderer = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(std::path::Path::parent)
                .map(|debug| debug.join("ae-renderer"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("target/debug/ae-renderer"));
    ProcessLauncher::SandboxedRenderer(renderer)
}

fn cards_markup(count: usize, extra_in_header: &str, style_extra: &str) -> String {
    let mut cards = String::with_capacity(count * 120);
    for idx in 0..count {
        let _ = write!(
            cards,
            "<div class=\"card\"><h3>Card {}</h3><p>Deterministic regression card.</p></div>",
            idx + 1
        );
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>\
         *{{box-sizing:border-box;}}body{{margin:0;background:#0b0d12;color:#f5f7fa;font-family:sans-serif;}}\
         .wrap{{max-width:1040px;margin:0 auto;padding:24px;}}\
         header{{display:flex;align-items:center;justify-content:space-between;padding:12px 16px;background:#141923;margin-bottom:16px;}}\
         .grid{{display:grid;grid-template-columns:repeat(4,1fr);gap:12px;}}\
         .card{{background:#141923;border:1px solid #232b3a;border-radius:10px;padding:12px;}}\
         .dot{{width:12px;height:12px;border-radius:6px;background:#4ade80;display:inline-block;}}\
         {style_extra}\
         </style></head><body><div class=\"wrap\">\
         <header><strong>CPU Regression Fixture</strong><div>{extra_in_header}</div></header>\
         <div class=\"grid\">{cards}</div>\
         </div></body></html>"
    )
}

fn retina_options() -> RenderOptions {
    let mut options = RenderOptions::new(1120.0);
    options.viewport_height = 682.0;
    options.device_scale = 2.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;
    options
}

#[test]
fn static_viewport_repeat_render_rasterizes_zero_dirty_pixels() -> TestResult {
    let html = cards_markup(48, "", "");
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(&html)
        .map_err(|err| err.to_string())?;

    let options = retina_options();
    let mut renderer = ViewportRenderer::new();

    let first = renderer.render_document_view(&doc, &options)?;
    if first.has_active_animations {
        return Err("static document must not report active animations".to_owned());
    }
    let first_stats = renderer.last_stats();
    if !first_stats.incremental {
        return Err("self-contained static page must render on incremental path".to_owned());
    }

    let second = renderer.render_document_view(&doc, &options)?;
    let second_stats = renderer.last_stats();
    if !second_stats.incremental {
        return Err("second static render must remain incremental".to_owned());
    }
    if second_stats.dirty_rects != 0 || second_stats.dirty_pixels != 0 {
        return Err(format!(
            "unchanged static page must rasterize 0 dirty pixels, got rects={} pixels={}",
            second_stats.dirty_rects, second_stats.dirty_pixels
        ));
    }
    if first.image.width != second.image.width || first.image.height != second.image.height {
        return Err("repeat static frame changed surface dimensions".to_owned());
    }
    Ok(())
}

#[test]
fn localized_css_keyframe_animation_bounds_dirty_pixels_below_five_percent() -> TestResult {
    let anim_css = "@keyframes pulse{0%,100%{opacity:0.35;}50%{opacity:1.0;}}\
                    .dot{animation:pulse 1.6s linear infinite;}";
    let html = cards_markup(48, "<span class=\"dot\"></span>", anim_css);
    let mut doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_document_html(&html)
        .map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(0.0);

    let options = retina_options();
    let mut renderer = ViewportRenderer::new();
    let frame0 = renderer.render_document_view(&doc, &options)?;
    if !frame0.has_active_animations {
        return Err("animated fixture must report active animations".to_owned());
    }

    doc.set_transition_time_ms(400.0);
    let frame1 = renderer.render_document_view(&doc, &options)?;
    let stats = renderer.last_stats();
    let total_pixels = usize::try_from(frame1.image.width)
        .unwrap_or(0)
        .saturating_mul(usize::try_from(frame1.image.height).unwrap_or(0));
    if !stats.incremental || !stats.blitted_previous {
        return Err(format!(
            "localized animation must reuse previous frame incrementally, got {stats:?}"
        ));
    }
    if stats.dirty_pixels == 0 {
        return Err("animated frame produced zero dirty pixels (frozen animation)".to_owned());
    }
    let max_allowed = total_pixels / 20; // 5% of 2x Retina viewport
    if stats.dirty_pixels > max_allowed {
        return Err(format!(
            "localized 12x12 dot animation rasterized {} px (> 5% of {} total px)",
            stats.dirty_pixels, total_pixels
        ));
    }
    if frame0.image.pixels == frame1.image.pixels {
        return Err(
            "localized animation frames at t=0ms and t=400ms were byte-identical".to_owned(),
        );
    }
    Ok(())
}

#[test]
fn static_interactive_browser_tick_reports_no_work() -> TestResult {
    let html = cards_markup(12, "", "");
    let mut browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 1120,
            height: 682,
        },
        launcher(),
        "https://example.invalid/static",
        &html,
        None,
        (1120, 682),
    )
    .map_err(|err| err.to_string())?;

    for step in 1..=5_i64 {
        let worked = browser.tick(step * 100).map_err(|err| err.to_string())?;
        if worked {
            return Err(format!(
                "static document tick at {}ms must return false, got true",
                step * 100
            ));
        }
    }
    Ok(())
}

#[test]
fn static_tick_scheduled_skips_animation_clock_and_script_activity() -> TestResult {
    let html = cards_markup(12, "", "");
    let mut browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 1120,
            height: 682,
        },
        launcher(),
        "https://example.invalid/static-idle",
        &html,
        None,
        (1120, 682),
    )
    .map_err(|err| err.to_string())?;

    if browser.has_script_activity() {
        return Err("static document must report has_script_activity() == false".to_owned());
    }
    if browser.has_active_dom_animations() {
        return Err("static document must report has_active_dom_animations() == false".to_owned());
    }
    browser
        .with_root_document(|doc| doc.set_transition_time_ms(12.5))
        .map_err(|err| err.to_string())?;
    let outcome = browser
        .tick_scheduled(500, false)
        .map_err(|err| err.to_string())?;
    if outcome.callbacks_ran || outcome.dom_mutated || outcome.has_active_dom_animations {
        return Err(format!(
            "static tick_scheduled must be a complete no-op, got {outcome:?}"
        ));
    }
    let clock = browser
        .with_root_document(Document::transition_time_ms)
        .map_err(|err| err.to_string())?;
    if (clock - 12.5).abs() > f64::EPSILON {
        return Err(format!(
            "static tick_scheduled(advance_animation_clock=false) must not bump transition_time_ms, got {clock}"
        ));
    }
    Ok(())
}

#[test]
fn tick_scheduled_separates_noop_callbacks_from_dom_mutations() -> TestResult {
    let noop_html = "<!doctype html><html><body><span id=\"b\">idle</span>\
        <script>\
          function f(){ requestAnimationFrame(f); }\
          requestAnimationFrame(f);\
          setInterval(function(){}, 25);\
        </script></body></html>";
    let mut noop_browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.invalid/noop-raf",
        noop_html,
        None,
        (800, 600),
    )
    .map_err(|err| err.to_string())?;

    let noop = noop_browser
        .tick_scheduled(100, false)
        .map_err(|err| err.to_string())?;
    if !noop.callbacks_ran {
        return Err("no-op rAF/interval fixture must run callbacks".to_owned());
    }
    if noop.dom_mutated {
        return Err("no-op rAF/interval callbacks must NOT report dom_mutated == true".to_owned());
    }

    let mutating_html = "<!doctype html><html><body><span id=\"b\">0</span>\
        <script>\
          var n = 0;\
          function f(){ n += 1; document.getElementById('b').textContent = String(n); requestAnimationFrame(f); }\
          requestAnimationFrame(f);\
        </script></body></html>";
    let mut mutating_browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.invalid/mutating-raf",
        mutating_html,
        None,
        (800, 600),
    )
    .map_err(|err| err.to_string())?;

    let mutated = mutating_browser
        .tick_scheduled(100, false)
        .map_err(|err| err.to_string())?;
    if !mutated.callbacks_ran || !mutated.dom_mutated {
        return Err(format!(
            "mutating rAF callback must report callbacks_ran=true & dom_mutated=true, got {mutated:?}"
        ));
    }
    Ok(())
}

#[test]
fn next_wake_deadline_ms_returns_none_for_idle_hydrated_scripts_and_exact_for_timers() -> TestResult
{
    let hydrated_html = "<!doctype html><html><body><div id=\"card\">hello</div>\
        <script>\
          var io = new IntersectionObserver(function(){});\
          var ro = new ResizeObserver(function(){});\
          var el = document.getElementById('card');\
          io.observe(el); ro.observe(el);\
        </script></body></html>";
    let mut hydrated = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.invalid/hydrated-idle",
        hydrated_html,
        None,
        (800, 600),
    )
    .map_err(|err| err.to_string())?;

    if !hydrated.has_script_activity() {
        return Err("hydrated page must report script activity".to_owned());
    }
    if let Some(deadline) = hydrated.next_wake_deadline_ms(50) {
        return Err(format!(
            "idle hydrated page with observers only must return None wake deadline, got Some({deadline})"
        ));
    }

    let timed_html = "<!doctype html><html><body><div id=\"card\">hello</div>\
        <script>setTimeout(function(){ document.getElementById('card').textContent = 'done'; }, 150);</script>\
        </body></html>";
    let mut timed = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.invalid/timed",
        timed_html,
        None,
        (800, 600),
    )
    .map_err(|err| err.to_string())?;

    let Some(deadline) = timed.next_wake_deadline_ms(20) else {
        return Err("pending setTimeout(150) must return a wake deadline".to_owned());
    };
    if !(140..=160).contains(&deadline) {
        return Err(format!(
            "expected setTimeout(150) deadline near 150ms, got {deadline}ms"
        ));
    }
    let fired = timed
        .tick_scheduled(200, false)
        .map_err(|err| err.to_string())?;
    if !fired.callbacks_ran || !fired.dom_mutated {
        return Err(format!(
            "setTimeout(150) at t=200ms must fire and mutate DOM, got {fired:?}"
        ));
    }
    if let Some(after) = timed.next_wake_deadline_ms(200) {
        return Err(format!(
            "after one-shot setTimeout fires, next_wake_deadline_ms must be None, got Some({after})"
        ));
    }
    Ok(())
}

#[test]
fn cpu_trace_contract_serializes_frozen_schema_and_bounds_samples() -> TestResult {
    if std::env::var_os(ae_shell::cpu_trace::CPU_TRACE_ENV).is_none()
        && CpuTraceCollector::from_env((1120, 760), 2.0).is_some()
    {
        return Err("CpuTraceCollector::from_env must be None when env var is unset".to_owned());
    }
    if !WindowVisibility::Visible.should_paint()
        || WindowVisibility::Occluded.should_paint()
        || WindowVisibility::Minimized.should_paint()
        || WindowVisibility::Closed.should_paint()
    {
        return Err("WindowVisibility::should_paint mismatch".to_owned());
    }

    let mut collector = CpuTraceCollector::new(PathBuf::from("trace.json"), (1120, 760), 2.0);
    collector.update_context("https://example.test/scene", (1120, 760), 2.0);
    collector.record_wakeup(WakeReason::UserInput);
    collector.record_wakeup(WakeReason::Animation);
    collector.record_tick(false);
    collector.record_tick(true);

    let rect = DamageRect {
        x: 10,
        y: 12,
        width: 24,
        height: 24,
    };
    let report = DamageReport {
        path: RenderPath::Incremental,
        reused_scene: false,
        blitted_previous: true,
        dirty_rects: vec![rect],
        pixels_rasterized: rect.pixel_area(),
        pixels_uploaded: rect.pixel_area(),
        render_us: 4_500,
        present_us: 1_200,
        has_active_animations: true,
    };
    collector.record_render(&report);
    collector.record_render(&DamageReport {
        path: RenderPath::FullFallback(FallbackReason::ExternalImage),
        pixels_rasterized: 3_055_360,
        render_us: 650_000,
        ..DamageReport::default()
    });
    for i in 0..(MAX_TIMING_SAMPLES + 64) {
        collector.record_present(
            if i == 0 {
                WindowVisibility::Minimized
            } else {
                WindowVisibility::Visible
            },
            rect.pixel_area(),
            800,
            1,
        );
    }

    let json = collector.to_json();
    for expected in [
        &format!("\"schema\": \"{CPU_TRACE_SCHEMA}\""),
        "\"final_url\": \"https://example.test/scene\"",
        "\"viewport_pts\": [1120, 760]",
        "\"wakeups\": 2",
        "\"ticks_run\": 2",
        "\"ticks_mutated\": 1",
        "\"page_renders\": 2",
        "\"incremental_renders\": 1",
        "\"full_fallbacks\": 1",
        "\"external_image\": 1",
        "\"hidden_paints\": 1",
        "\"max_queue_depth\": 1",
    ] {
        if !json.contains(expected) {
            return Err(format!(
                "missing expected JSON field `{expected}` in:\n{json}"
            ));
        }
    }
    Ok(())
}

#[test]
fn advance_animation_clock_updates_timeline_without_running_script_timers() -> TestResult {
    let html = "<!doctype html><html><head><style>\
        @keyframes pulse { 0% { opacity: 0.4; } 50% { opacity: 1; } 100% { opacity: 0.4; } }\
        #badge { width: 80px; height: 24px; animation: pulse 2s linear infinite; }\
        </style></head><body><div id=\"badge\">live</div><span id=\"out\">init</span>\
        <script>\
          var io = new IntersectionObserver(function(){});\
          io.observe(document.getElementById('badge'));\
          setTimeout(function(){ document.getElementById('out').textContent = 'fired'; }, 500);\
        </script></body></html>";
    let mut browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: 800,
            height: 600,
        },
        launcher(),
        "https://example.invalid/anim-clock-fast-path",
        html,
        None,
        (800, 600),
    )
    .map_err(|err| err.to_string())?;

    // Before the 500ms timer is due, `next_wake_deadline_ms(100)` reports the
    // future timer (> 100ms), so visual CSS animation ticks use
    // `advance_animation_clock` without invoking JS timers/observers.
    let deadline = browser.next_wake_deadline_ms(100);
    if deadline.is_none_or(|d| d <= 100) {
        return Err(format!(
            "expected future timer deadline > 100ms, got {deadline:?}"
        ));
    }
    browser
        .advance_animation_clock(250)
        .map_err(|err| err.to_string())?;
    let clock_ms = browser
        .with_root_document(ae_dom::Document::transition_time_ms)
        .map_err(|err| err.to_string())?;
    if (clock_ms - 250.0).abs() > f64::EPSILON {
        return Err(format!(
            "expected document transition_time_ms == 250.0, got {clock_ms}"
        ));
    }
    let text_before = browser.visible_text().map_err(|err| err.to_string())?;
    if text_before.contains("fired") {
        return Err(format!(
            "advance_animation_clock must not fire JS timers; got {text_before:?}"
        ));
    }

    // Once the 500ms timer is due, `tick_scheduled` runs it accurately.
    let due = browser
        .tick_scheduled(550, true)
        .map_err(|err| err.to_string())?;
    if !due.callbacks_ran || !due.dom_mutated {
        return Err(format!(
            "due timer must still fire via tick_scheduled, got {due:?}"
        ));
    }
    let text_after = browser.visible_text().map_err(|err| err.to_string())?;
    if !text_after.contains("fired") {
        return Err(format!(
            "expected timer DOM mutation after 550ms, got {text_after:?}"
        ));
    }
    Ok(())
}
