//! Wave 9 measurement and crash-recovery verification tests for `ae-shell`:
//! 1. Real Retina scroll + CSS animation 60 Hz frame-deadline & input-to-visible-
//!    response latency benchmark (p50/p95, never an idle loop).
//! 2. Dedicated renderer-termination crash-recovery verification proving
//!    unrelated tabs remain responsive, zero cross-origin/credential leakage
//!    occurs, and crash incidents are logged cleanly.

use std::time::Instant;

use ae_embed::sdk::HostSurface;
use ae_kernel::FrameBox;
use ae_shell::window_chrome::{ThemeMode, paint_overlay_scrollbar};
use ae_shell::{InteractiveBrowser, ProcessLauncher, ViewportRenderer};
use ae_shell_headless::render::RenderOptions;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SCROLL_ANIM_DOC: &str = r#"<!doctype html>
<html>
<head>
  <title>Wave 9 Scroll &amp; Input Benchmark</title>
  <style>
    * { box-sizing: border-box; }
    body { margin: 0; font-family: -apple-system, sans-serif; background: #fafafb; color: #18181b; }
    @keyframes pulse { 0% { opacity: 0.5; } 50% { opacity: 1.0; } 100% { opacity: 0.5; } }
    .banner { padding: 16px 24px; background: #2563eb; color: #fff; animation: pulse 1.2s linear infinite; }
    .controls { padding: 16px 24px; background: #fff; border-bottom: 1px solid #e4e4e7; }
    input { width: 260px; height: 32px; font-size: 15px; padding: 4px 8px; }
    .card { margin: 14px 24px; padding: 18px; background: #fff; border: 1px solid #e4e4e7; border-radius: 10px; }
  </style>
</head>
<body>
  <div class="banner">Active CSS Animation Header</div>
  <div class="controls">
    <input id="search" type="text" placeholder="Type query">
  </div>
  <div class="card"><h3>Card 1</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 2</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 3</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 4</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 5</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 6</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 7</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 8</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 9</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 10</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 11</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
  <div class="card"><h3>Card 12</h3><p>Scrollable content block for real Retina raster benchmark.</p></div>
</body>
</html>"#;

/// Real renderer beside the test binary: `visible_text_input_center` and the
/// typed values read the child, which the in-process stub does not implement.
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

fn measure_input_latency_ms(
    browser: &mut InteractiveBrowser,
    renderer: &mut ViewportRenderer,
    options: &RenderOptions,
    vw: u32,
) -> Result<Vec<f64>, Box<dyn std::error::Error>> {
    browser.scroll_to(0, 0)?;
    let (ix, iy, _) = browser
        .visible_text_input_center()?
        .ok_or("benchmark input must be visible")?;
    let _ = browser.click_at(ix, iy)?;
    let _ = browser.with_root_document(|doc| renderer.render_document_view(doc, options))??;
    let mut input_ms = Vec::with_capacity(BENCH_INPUT_STEPS.len());
    for &ch in BENCH_INPUT_STEPS {
        let started = Instant::now();
        let _ = browser.type_into_focused(&ch.to_string())?;
        let live =
            browser.with_root_document(|doc| renderer.render_document_view(doc, options))??;
        assert_eq!(live.image.width, vw * 2);
        input_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let expected: String = BENCH_INPUT_STEPS.iter().collect();
    assert_eq!(
        browser.focused_control_value()?.as_deref(),
        Some(expected.as_str())
    );
    Ok(input_ms)
}

fn write_perf_report(
    path: &str,
    viewport: (u32, u32),
    frame_ms: &[f64],
    input_ms: &[f64],
    missed_60hz: usize,
    frame_pcts: (f64, f64),
    input_pcts: (f64, f64),
) -> TestResult {
    let frame_list = frame_ms
        .iter()
        .map(|v| format!("{v:.2}"))
        .collect::<Vec<_>>()
        .join(", ");
    let input_list = input_ms
        .iter()
        .map(|v| format!("{v:.2}"))
        .collect::<Vec<_>>()
        .join(", ");
    let json = format!(
        "{{\n  \"viewport\": [{}, {}],\n  \"device_scale\": 2.0,\n  \"frames\": {},\n  \"missed_60hz\": {missed_60hz},\n  \"frame_p50_ms\": {:.2},\n  \"frame_p95_ms\": {:.2},\n  \"input_samples\": {},\n  \"input_p50_ms\": {:.2},\n  \"input_p95_ms\": {:.2},\n  \"frame_ms_samples\": [{frame_list}],\n  \"input_ms_samples\": [{input_list}]\n}}\n",
        viewport.0,
        viewport.1,
        frame_ms.len(),
        frame_pcts.0,
        frame_pcts.1,
        input_ms.len(),
        input_pcts.0,
        input_pcts.1,
    );
    std::fs::write(path, json)?;
    Ok(())
}

fn percentile_ms(samples: &mut [f64], pct: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(f64::total_cmp);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let idx = (((samples.len() - 1) as f64) * pct).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

#[cfg(debug_assertions)]
const BENCH_VIEWPORT: (u32, u32) = (480, 320);
#[cfg(not(debug_assertions))]
const BENCH_VIEWPORT: (u32, u32) = (1120, 682);

#[cfg(debug_assertions)]
const BENCH_SCROLL_FRAMES: i64 = 4;
#[cfg(not(debug_assertions))]
const BENCH_SCROLL_FRAMES: i64 = 20;

#[cfg(debug_assertions)]
const BENCH_INPUT_STEPS: &[char] = &['a', 'u', 'x'];
#[cfg(not(debug_assertions))]
const BENCH_INPUT_STEPS: &[char] = &['a', 'u', 'x', ' ', 'w', 'a', 'v', 'e'];

#[test]
fn retina_scroll_and_animation_frame_deadlines_and_input_latency() -> TestResult {
    let (vw, vh) = BENCH_VIEWPORT;
    let mut browser = InteractiveBrowser::open_for_window(
        HostSurface::Headless {
            width: vw,
            height: vh,
        },
        launcher(),
        "https://bench.local/scroll-anim",
        SCROLL_ANIM_DOC,
        None,
        (vw, vh),
    )?;
    let mut options = RenderOptions::new(f64::from(vw));
    options.viewport_height = f64::from(vh);
    options.device_scale = 2.0;
    options.canvas_covers_viewport = true;
    options.system_fonts = false;

    let mut renderer = ViewportRenderer::new();
    // Prime the initial cold frame (just like opening a tab before scrolling).
    let _ = browser.with_root_document(|doc| renderer.render_document_view(doc, &options))??;

    // 1. Measure real 2x Retina scroll + animation frames.
    let mut frame_ms = Vec::with_capacity(usize::try_from(BENCH_SCROLL_FRAMES)?);
    let mut prev_pixels_sample: Option<Vec<u8>> = None;
    let mut visible_changes = 0_usize;
    let mut blitted_frames = 0_usize;
    for step in 0..BENCH_SCROLL_FRAMES {
        let started = Instant::now();
        let _ = browser.tick(step * 16)?;
        let _ = browser.scroll_at(120.0, 120.0, 0.0, 24.0)?;
        let mut live =
            browser.with_root_document(|doc| renderer.render_document_view(doc, &options))??;
        paint_overlay_scrollbar(
            &mut live.image,
            0,
            f64::from(vh),
            live.content_height,
            f64::from(live.scroll.1),
            2.0,
            ThemeMode::Light,
        );
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        frame_ms.push(elapsed);
        if renderer.last_stats().blitted_previous {
            blitted_frames += 1;
        }
        assert_eq!((live.image.width, live.image.height), (vw * 2, vh * 2));
        let sample: Vec<u8> = live.image.pixels.iter().step_by(2048).copied().collect();
        if prev_pixels_sample.as_ref() != Some(&sample) {
            visible_changes += 1;
            prev_pixels_sample = Some(sample);
        }
    }
    assert!(
        visible_changes >= 3,
        "scrolling + animation must produce real visible Retina pixel updates"
    );
    assert!(
        blitted_frames > 0,
        "incremental viewport renderer must reuse unchanged scrolled rows"
    );

    // 2. Measure real input-to-visible-response latency (focus + type + Retina paint).
    let input_ms = measure_input_latency_ms(&mut browser, &mut renderer, &options, vw)?;

    let frame_p50 = percentile_ms(&mut frame_ms.clone(), 0.50);
    let frame_p95 = percentile_ms(&mut frame_ms.clone(), 0.95);
    let missed_60hz = frame_ms.iter().filter(|&&ms| ms > 16.67).count();
    let input_p50 = percentile_ms(&mut input_ms.clone(), 0.50);
    let input_p95 = percentile_ms(&mut input_ms.clone(), 0.95);
    if let Ok(report_path) = std::env::var("AUX_PERF_REPORT_PATH") {
        write_perf_report(
            &report_path,
            (vw, vh),
            &frame_ms,
            &input_ms,
            missed_60hz,
            (frame_p50, frame_p95),
            (input_p50, input_p95),
        )?;
    }
    assert!(frame_p50 > 0.0 && input_p50 > 0.0);
    #[cfg(not(debug_assertions))]
    assert!(
        frame_p50 <= 16.67 && input_p95 < 100.0,
        "Wave 9 release budget exceeded: frames={} missed_60hz={missed_60hz} frame_p50={frame_p50:.2}ms frame_p95={frame_p95:.2}ms input_p50={input_p50:.2}ms input_p95={input_p95:.2}ms",
        frame_ms.len()
    );
    #[cfg(debug_assertions)]
    assert!(
        frame_p95 < 10_000.0 && input_p95 < 10_000.0,
        "sanity bound exceeded: frames={} missed_60hz={missed_60hz} frame_p50={frame_p50:.2}ms frame_p95={frame_p95:.2}ms input_p50={input_p50:.2}ms input_p95={input_p95:.2}ms",
        frame_ms.len()
    );

    browser.shutdown()?;
    Ok(())
}

#[test]
fn renderer_termination_preserves_unrelated_tabs_and_blocks_leakage() -> TestResult {
    let alpha_html = r#"<!doctype html>
<html><body style="margin:0;padding:16px">
  <h1>Tab A Private Workspace</h1>
  <input id="note" type="text" value="alpha-">
</body></html>"#;
    let beta_html = r#"<!doctype html>
<html><body style="margin:0;padding:16px">
  <h1>Tab B Host</h1>
</body></html>"#;
    let child_html = "<!doctype html><html><body><p>Cross-site widget</p></body></html>";
    let recovered_child_html = "<!doctype html><html><body><p>Recovered widget</p></body></html>";

    let mut tab_a = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher(),
        "https://alpha.local/private",
        alpha_html,
    )?;
    let mut tab_b = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher(),
        "https://beta.local/dashboard",
        beta_html,
    )?;

    // Focus and type into unrelated Tab A before terminating Tab B's child renderer.
    let (ax, ay, _) = tab_a
        .visible_text_input_center()?
        .ok_or("Tab A input should be visible")?;
    let _ = tab_a.click_at(ax, ay)?;
    assert_eq!(tab_a.type_into_focused("before")?, "alpha-before");

    // Attach a cross-site OOPIF inside Tab B and forcibly terminate its renderer process.
    let root_b = tab_b.root_frame();
    let (child, _) = tab_b.attach_child_frame(
        root_b,
        "https://widget.other/frame",
        child_html,
        FrameBox::new(0.0, 80.0, 400.0, 180.0)?,
    )?;
    assert_ne!(
        tab_b.frame_process(root_b)?,
        tab_b.frame_process(child.frame_id)?,
        "cross-site child frame must live in a distinct isolated process"
    );

    let (recovery, _) =
        tab_b.crash_and_restart_child_frame(child.frame_id, recovered_child_html)?;
    assert!(recovery.crashed_ping_failed);
    assert_ne!(recovery.crashed_pid, recovery.replacement_pid);
    assert!(recovery.survivors_responsive);
    assert!(
        !recovery.delegate_crash_reports.is_empty(),
        "crash incident must be recorded in delegate_crash_reports"
    );

    // Unrelated Tab A must stay completely responsive with intact state.
    assert_eq!(tab_a.type_into_focused("-after")?, "alpha-before-after");
    assert_eq!(tab_a.evaluate_in_frame(tab_a.root_frame(), "1 + 2")?, "3");

    // Zero cross-origin / cookie / cache leakage after recovery on both tabs.
    let iso_a = tab_a.verify_partition_isolation("https://beta.local/dashboard")?;
    assert_eq!(iso_a.cross_site_visible_root_cookies, 0);
    assert!(iso_a.cross_jar_write_rejected);
    assert!(iso_a.cache_double_keyed);

    let iso_b = tab_b.verify_partition_isolation("https://alpha.local/private")?;
    assert_eq!(iso_b.cross_site_visible_root_cookies, 0);
    assert!(iso_b.cross_jar_write_rejected);
    assert!(iso_b.cache_double_keyed);

    tab_a.shutdown()?;
    tab_b.shutdown()?;
    Ok(())
}
