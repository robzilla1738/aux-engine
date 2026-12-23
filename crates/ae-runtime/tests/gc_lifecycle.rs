#![forbid(unsafe_code)]

//! Red-first lifecycle regressions for JS-05:
//! 1. Continuous allocations in timers, animation frames, and events without
//!    document end must drive major GC and keep live cells, external handles,
//!    and RSS bounded.
//! 2. 80,000 string appends (`s += 'ab'`) must stay below 100 MB peak RSS.
//!
//! Spec: SPEC.md §9 (Dual-Region Unified GC, concurrent SATB, lazy sweep).

use std::error::Error;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use ae_gc::GcConfig;
use ae_runtime::{EventLoop, WindowProxy};

type TestResult = Result<(), Box<dyn Error>>;

const ONE_MIB: u64 = 1024 * 1024;
const ONE_MIB_USIZE: usize = 1024 * 1024;
const STRING_APPEND_PEAK_LIMIT_BYTES: u64 = 100 * ONE_MIB;

fn format_mib(bytes: u64) -> String {
    let whole = bytes / ONE_MIB;
    let hundredths = ((bytes % ONE_MIB).saturating_mul(100)) / ONE_MIB;
    format!("{whole}.{hundredths:02}")
}

fn current_rss_bytes() -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kib.saturating_mul(1024));
            }
        }
    }
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let kib: u64 = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(kib.saturating_mul(1024))
}

struct RssSampler {
    stop: Arc<AtomicBool>,
    peak_bytes: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RssSampler {
    fn start(interval: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak_bytes = Arc::new(AtomicU64::new(current_rss_bytes().unwrap_or(0)));
        let stop_bg = Arc::clone(&stop);
        let peak_bg = Arc::clone(&peak_bytes);
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if let Some(rss) = current_rss_bytes() {
                    peak_bg.fetch_max(rss, Ordering::Relaxed);
                }
                thread::sleep(interval);
            }
            if let Some(rss) = current_rss_bytes() {
                peak_bg.fetch_max(rss, Ordering::Relaxed);
            }
        });
        Self {
            stop,
            peak_bytes,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(rss) = current_rss_bytes() {
            self.peak_bytes.fetch_max(rss, Ordering::Relaxed);
        }
        self.peak_bytes.load(Ordering::Relaxed)
    }
}

#[test]
fn continuous_timer_allocations_trigger_major_gc_and_stay_bounded() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().eval(
        "var tickCount = 0; \
         var lastKeep = null; \
         setInterval(function () { \
             var batch = []; \
             for (var i = 0; i < 400; i++) { \
                 batch.push({ id: tickCount * 400 + i, text: 'item-' + i + '-' + tickCount }); \
             } \
             lastKeep = batch[0]; \
             tickCount += 1; \
         }, 16);",
    )?;

    let before = event_loop.window().gc_stats();
    let mut max_live = before.live_cells;
    let mut live_at_200 = 0_usize;
    for step in 1..=400_i64 {
        let outcome = event_loop.run_due_timers(step * 16)?;
        assert!(
            outcome.errors.is_empty(),
            "timer errors: {:?}",
            outcome.errors
        );
        let s = event_loop.window().gc_stats();
        max_live = max_live.max(s.live_cells);
        if step == 200 {
            live_at_200 = s.live_cells;
        }
    }
    let after = event_loop.window().gc_stats();

    assert_eq!(event_loop.window().eval("tickCount")?.value, "400");
    assert!(
        after.major_collections >= before.major_collections + 4,
        "expected repeated major GC cycles during continuous timer ticks without document end \
         (major_collections: {} -> {}, live_cells: {} -> {}, minor_collections: {} -> {})",
        before.major_collections,
        after.major_collections,
        before.live_cells,
        after.live_cells,
        before.minor_collections,
        after.minor_collections,
    );
    assert!(
        max_live < 90_000,
        "expected peak live_cells to remain bounded across 400 timer ticks (~640k objects allocated), \
         got max_live={max_live} live_at_200={live_at_200} final={} (major_collections={})",
        after.live_cells,
        after.major_collections,
    );
    assert!(
        after.live_cells < 90_000,
        "expected final live_cells to remain bounded across 400 timer ticks, got {} (major_collections={})",
        after.live_cells,
        after.major_collections,
    );
    Ok(())
}

#[test]
fn continuous_timer_array_buffers_trigger_major_gc_and_reclaim_handles() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().eval(
        "var bufTicks = 0; \
         setInterval(function () { \
             var buf = new ArrayBuffer(512 * 1024); \
             var view = new Uint8Array(buf); \
             view[0] = bufTicks & 255; \
             bufTicks += 1; \
         }, 16);",
    )?;

    let before = event_loop.window().gc_stats();
    for step in 1..=160_i64 {
        let outcome = event_loop.run_due_timers(step * 16)?;
        assert!(
            outcome.errors.is_empty(),
            "timer errors: {:?}",
            outcome.errors
        );
    }
    let after = event_loop.window().gc_stats();

    assert_eq!(event_loop.window().eval("bufTicks")?.value, "160");
    assert!(
        after.external_handles < 64,
        "expected dead ArrayBuffer backing stores to be reclaimed during timers, got {} live external handles (major_collections: {} -> {})",
        after.external_handles,
        before.major_collections,
        after.major_collections,
    );
    Ok(())
}

#[test]
fn buffers_that_die_inside_one_script_are_freed_before_it_returns() -> TestResult {
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    let before = window.gc_stats();
    let made = window.eval(
        "var made = 0; \
         for (var i = 0; i < 400; i++) { \
             new Uint8Array(new ArrayBuffer(4096)); \
             made += 1; \
             for (var j = 0; j < 400; j++) { ({ j: j, s: 'garbage-' + j }); } \
         } \
         made",
    )?;
    let after = window.gc_stats();

    assert_eq!(made.value, "400");
    assert!(
        after.external_handles < before.external_handles + 200,
        "dead buffers stayed allocated: {} -> {} external handles",
        before.external_handles,
        after.external_handles,
    );
    Ok(())
}

#[test]
fn resizing_a_buffer_updates_what_the_collector_is_charged() -> TestResult {
    const MIB: usize = 1 << 20;
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    window.eval("var buf = new ArrayBuffer(0, { maxByteLength: 8 << 20 })")?;
    let empty = window.gc_stats().external_bytes;
    window.eval("buf.resize(8 << 20)")?;
    let grown = window.gc_stats().external_bytes;
    window.eval("buf.resize(0)")?;
    let shrunk = window.gc_stats().external_bytes;

    assert!(grown >= empty + 8 * MIB, "{empty} -> {grown} bytes");
    assert!(shrunk + 7 * MIB < grown, "{grown} -> {shrunk} bytes");
    Ok(())
}

#[test]
fn continuous_animation_frame_allocations_trigger_major_gc_and_stay_bounded() -> TestResult {
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    window.eval(
        "var frameCount = 0; \
         var frameRing = [null, null, null, null, null]; \
         function step() { \
             var batch = []; \
             for (var i = 0; i < 400; i++) { \
                 batch.push({ f: frameCount, s: 'frame-' + i }); \
             } \
             frameRing[frameCount % 5] = batch; \
             frameCount += 1; \
             requestAnimationFrame(step); \
         } \
         requestAnimationFrame(step);",
    )?;

    let before = window.gc_stats();
    for _ in 0..200 {
        assert_eq!(window.pump_animation_frames()?, 1);
    }
    let after = window.gc_stats();

    assert_eq!(window.eval("frameCount")?.value, "200");
    assert!(
        after.major_collections > before.major_collections,
        "expected major GC during continuous rAF loop (major_collections: {} -> {}, live_cells: {} -> {})",
        before.major_collections,
        after.major_collections,
        before.live_cells,
        after.live_cells,
    );
    assert!(
        after.live_cells < 40_000,
        "expected bounded live_cells during continuous rAF loop, got {}",
        after.live_cells,
    );
    Ok(())
}

#[test]
fn continuous_dom_event_allocations_trigger_major_gc_and_stay_bounded() -> TestResult {
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    window.install_dom()?;
    window.set_document_html("<!doctype html><html><body id='target'></body></html>")?;
    window.eval(
        "var eventCount = 0; \
         var eventRing = [null, null, null, null, null]; \
         document.getElementById('target').addEventListener('load', function () { \
             var batch = []; \
             for (var i = 0; i < 400; i++) { \
                 batch.push({ e: eventCount, t: 'ev-' + i }); \
             } \
             eventRing[eventCount % 5] = batch; \
             eventCount += 1; \
         });",
    )?;
    let body_slot = window
        .document()
        .and_then(|doc| doc.get_element_by_id("target").ok().flatten())
        .ok_or("missing target slot")?;

    let before = window.gc_stats();
    for _ in 0..200 {
        window.fire_element_load(body_slot)?;
    }
    let after = window.gc_stats();

    assert_eq!(window.eval("eventCount")?.value, "200");
    assert!(
        after.major_collections > before.major_collections,
        "expected major GC during continuous DOM events (major_collections: {} -> {}, live_cells: {} -> {})",
        before.major_collections,
        after.major_collections,
        before.live_cells,
        after.live_cells,
    );
    assert!(
        after.live_cells < 40_000,
        "expected bounded live_cells during continuous DOM events, got {}",
        after.live_cells,
    );
    Ok(())
}

#[test]
fn idle_gc_and_host_external_image_bytes_drive_major_gc() -> TestResult {
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    window.eval("var imgHolder = { ok: true };")?;
    let before = window.gc_stats();
    window.set_host_external_bytes(20 * ONE_MIB_USIZE);
    window.run_idle_gc();
    let after = window.gc_stats();
    assert!(
        after.major_collections > before.major_collections,
        "expected host external image/canvas bytes to trigger major GC on idle"
    );
    window.set_host_external_bytes(0);
    assert!(window.gc_stats().external_bytes < 20 * ONE_MIB_USIZE);
    Ok(())
}

#[test]
#[ignore = "measures process peak RSS in isolation; run with --ignored --test-threads=1"]
fn eighty_thousand_string_appends_peak_below_100mb() -> TestResult {
    let sampler = RssSampler::start(Duration::from_millis(2));
    let mut window = WindowProxy::with_config(GcConfig::default())?;
    let outcome = window.eval(
        "var s = ''; \
         for (var i = 0; i < 80000; i++) { \
             s += 'ab'; \
         } \
         s.length",
    )?;
    let peak_bytes = sampler.finish();
    assert_eq!(outcome.value, "160000");
    assert!(
        peak_bytes < STRING_APPEND_PEAK_LIMIT_BYTES,
        "80,000 string appends peaked at {} MiB (limit: 100.00 MiB)",
        format_mib(peak_bytes),
    );
    Ok(())
}

#[test]
#[ignore = "long-run timer RSS soak; set AUX_JS05_SOAK_SECS (default 60s, use 600s for 10-min receipt)"]
fn sustained_timer_allocation_soak_has_flat_rss() -> TestResult {
    let soak_secs: u64 = std::env::var("AUX_JS05_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().eval(
        "var ticks = 0; \
         var ring = [null, null, null, null, null]; \
         setInterval(function () { \
             var batch = []; \
             for (var i = 0; i < 400; i++) { \
                 batch.push({ id: ticks * 400 + i, s: 'soak-' + i + '-' + ticks }); \
             } \
             var buf = new ArrayBuffer(64 * 1024); \
             new Uint8Array(buf)[0] = ticks & 255; \
             ring[ticks % 5] = { batch: batch, buf: buf }; \
             ticks += 1; \
         }, 16);",
    )?;

    // Warm up so initial allocator arenas and heap caches settle.
    for step in 1..=200_i64 {
        let out = event_loop.run_due_timers(step * 16)?;
        assert!(out.errors.is_empty(), "timer errors: {:?}", out.errors);
    }
    let start_rss = current_rss_bytes().ok_or("failed to read start RSS")?;
    let start = std::time::Instant::now();
    let mut step = 201_i64;
    let mut mid_rss = None;
    let mut peak_rss = start_rss;
    while start.elapsed() < Duration::from_secs(soak_secs) {
        let out = event_loop.run_due_timers(step * 16)?;
        assert!(out.errors.is_empty(), "timer errors: {:?}", out.errors);
        if step % 200 == 0
            && let Some(rss) = current_rss_bytes()
        {
            peak_rss = peak_rss.max(rss);
            if mid_rss.is_none() && start.elapsed() >= Duration::from_secs(soak_secs / 2) {
                mid_rss = Some(rss);
            }
        }
        step += 1;
    }
    let end_rss = current_rss_bytes().ok_or("failed to read end RSS")?;
    peak_rss = peak_rss.max(end_rss);
    let stats = event_loop.window().gc_stats();
    let growth = end_rss.saturating_sub(start_rss);
    let receipt = format!(
        "soak_secs={soak_secs}\nticks={}\nstart_rss_mib={}\nmid_rss_mib={}\nend_rss_mib={}\npeak_rss_mib={}\ngrowth_mib={}\nmajor_collections={}\nminor_collections={}\nlive_cells={}\nexternal_handles={}\nexternal_bytes={}\nmajor_pause_p99_us={}\npause_p99_us={}\n",
        step - 1,
        format_mib(start_rss),
        format_mib(mid_rss.unwrap_or(end_rss)),
        format_mib(end_rss),
        format_mib(peak_rss),
        format_mib(growth),
        stats.major_collections,
        stats.minor_collections,
        stats.live_cells,
        stats.external_handles,
        stats.external_bytes,
        stats.major_pause_p99.as_micros(),
        stats.pause_p99.as_micros(),
    );
    let out_path = std::env::var("AUX_JS05_SOAK_RECEIPT")
        .unwrap_or_else(|_| "/tmp/js05-soak-receipt.txt".to_owned());
    std::fs::write(&out_path, &receipt)?;
    assert!(
        growth < 32 * ONE_MIB,
        "RSS grew by {} MiB over {soak_secs}s (start {} -> end {}, peak {})",
        format_mib(growth),
        format_mib(start_rss),
        format_mib(end_rss),
        format_mib(peak_rss),
    );
    assert!(
        stats.major_pause_p99 < Duration::from_millis(2),
        "p99 major pause {:?} exceeded 2 ms (combined minor+major p99: {:?})",
        stats.major_pause_p99,
        stats.pause_p99,
    );
    Ok(())
}
