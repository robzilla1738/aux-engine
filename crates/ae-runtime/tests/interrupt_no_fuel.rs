//! Regression tests for JS-03: live document scripts run without an arbitrary
//! instruction-fuel cutoff and still unwind promptly on host interrupt.

use std::error::Error;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ae_runtime::EventLoop;

type TestResult = Result<(), Box<dyn Error>>;

/// Live classic scripts must not be cut off by a hidden per-script instruction
/// budget (previously `CLASSIC_SCRIPT_INSTRUCTION_FUEL = 40_000_000`).
#[test]
fn classic_script_exceeds_old_40m_instruction_fuel_without_cutoff() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_document_html(
        "<!doctype html><body><script>\
         var s = 0;\
         for (var i = 0; i < 6000000; i++) { s += 1; }\
         window.done = s;\
         </script></body>",
    )?;
    let report = event_loop.window().run_classic_scripts()?;
    assert!(
        report.errors.is_empty(),
        "classic script hit unexpected error: {:?}",
        report.errors
    );
    assert_eq!(event_loop.window().eval("window.done")?.value, "6000000");
    Ok(())
}

#[test]
fn window_proxy_interrupt_handle_stops_runaway_script_within_100ms() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    let flag = event_loop.window().interrupt_handle();
    let (sent_tx, sent_rx) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        let signaled_at = Instant::now();
        flag.store(true, Ordering::Release);
        let _ = sent_tx.send(signaled_at);
    });
    let outcome = event_loop.window().eval("while (true) {}");
    let finished_at = Instant::now();
    let signaled_at = sent_rx.recv()?;
    let _ = watchdog.join();
    let latency = finished_at.saturating_duration_since(signaled_at);
    let err = outcome.err().ok_or("while (true) {} must be interrupted")?;
    assert!(err.to_string().contains("script interrupted"), "{err}");
    assert!(
        latency < Duration::from_millis(100),
        "interrupt latency {latency:?} exceeded 100 ms"
    );
    event_loop.window().clear_interrupt();
    assert_eq!(event_loop.window().eval("2 + 2")?.value, "4");
    Ok(())
}

/// A real 60-second script completes in live mode without any instruction
/// cutoff. Run manually in release mode:
/// `cargo test --release -p ae-runtime --test interrupt_no_fuel -- --ignored --nocapture`.
#[test]
#[ignore = "runs for 60 real wall-clock seconds"]
fn classic_script_runs_for_60_seconds_without_cutoff() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    let started = Instant::now();
    event_loop.window().set_document_html(
        "<!doctype html><body><script>\
         var t0 = Date.now();\
         var iters = 0;\
         while (Date.now() - t0 < 60000) { iters += 1; }\
         window.elapsed = Date.now() - t0;\
         window.iters = iters;\
         </script></body>",
    )?;
    let report = event_loop.window().run_classic_scripts()?;
    let elapsed = started.elapsed();
    assert!(
        report.errors.is_empty(),
        "60s script hit unexpected error after {elapsed:?}: {:?}",
        report.errors
    );
    assert!(
        elapsed >= Duration::from_millis(59_990),
        "script ended early: {elapsed:?}"
    );
    let js_elapsed: f64 = event_loop.window().eval("window.elapsed")?.value.parse()?;
    assert!(js_elapsed >= 60_000.0, "JS Date.now delta: {js_elapsed}");
    Ok(())
}
