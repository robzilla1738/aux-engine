#![forbid(unsafe_code)]

//! Live sandboxed `ae-renderer` interrupt and hang-monitor integration test.
//!
//! Spawns real OS-sandboxed `ae-renderer` children over Unix-socket IPC and
//! verifies that a dedicated reader thread inside `SandboxProfile::Renderer`
//! delivers `Cancel` to the JS VM safepoint interrupt flag so `while(true){}`
//! terminates cleanly within 100 ms while sibling tabs stay responsive.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_kernel::{IsolatedSession, IsolationMode, Outcome, Trace};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn renderer_binary() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(std::path::Path::parent)
                .map(|profile| profile.join("ae-renderer"))
        })
        .unwrap_or_else(|| PathBuf::from("target/debug/ae-renderer"))
}

fn trace(name: &str) -> Result<Trace, Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("ae-kernel-interrupt-{name}.jsonl"));
    let _ = std::fs::remove_file(&path);
    Ok(Trace::create(&path, "host-08", "test")?)
}

fn wait_for_cancel_ack(
    session: &mut IsolatedSession,
    frame: ae_base::FrameId,
    trace: &mut Trace,
    budget: Duration,
) -> Result<Duration, Box<dyn std::error::Error>> {
    let started = Instant::now();
    loop {
        let _ = session.try_poll(trace)?;
        if !session.awaiting_cancel_ack(frame) {
            return Ok(started.elapsed());
        }
        if started.elapsed() >= budget {
            return Err(format!(
                "renderer did not acknowledge Cancel within {} ms",
                budget.as_millis()
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn open_pair(
    name: &str,
) -> Result<(IsolatedSession, IsolatedSession, Trace), Box<dyn std::error::Error>> {
    let bin = renderer_binary();
    let trace = trace(name)?;
    let stuck = IsolatedSession::new(
        bin.clone(),
        StoragePartitionId::new(1),
        "https://stuck.test/",
        IsolationMode::Site,
    )?;
    let healthy = IsolatedSession::new(
        bin,
        StoragePartitionId::new(2),
        "https://healthy.test/",
        IsolationMode::Site,
    )?;
    Ok((stuck, healthy, trace))
}

#[test]
fn sandboxed_renderer_stops_infinite_eval_loop_within_100ms() -> TestResult {
    let (mut stuck, mut healthy, mut trace) = open_pair("eval")?;
    let stuck_frame = stuck.root_frame();
    let healthy_frame = healthy.root_frame();
    stuck.load_in_frame(
        stuck_frame,
        "https://stuck.test/",
        "<!doctype html><body><p>ready</p></body>",
        &mut trace,
    )?;
    healthy.load_in_frame(
        healthy_frame,
        "https://healthy.test/",
        "<!doctype html><body><p>ok</p></body>",
        &mut trace,
    )?;
    let (stuck_view, stuck_nav) = stuck
        .frame_view(stuck_frame)
        .ok_or("stuck frame missing view")?;
    let (healthy_view, healthy_nav) = healthy
        .frame_view(healthy_frame)
        .ok_or("healthy frame missing view")?;

    stuck.set_hang_threshold(Duration::from_millis(40));
    let started = Instant::now();
    let eval_id = stuck.submit_eval(stuck_frame, "while(true){}", &mut trace, started)?;
    std::thread::sleep(Duration::from_millis(60));
    let newly = stuck.poll_hangs(Instant::now(), &mut trace);
    assert_eq!(newly, vec![stuck_frame]);
    assert!(stuck.is_frame_unresponsive(stuck_frame));

    // Sibling renderer tab keeps answering immediately while tab 1 is hung.
    let sibling = healthy.eval_in_frame(
        healthy_frame,
        healthy_view,
        healthy_nav,
        "20 + 22",
        &mut trace,
    )?;
    assert_eq!(sibling.value, "42");

    assert_eq!(stuck.stop_frame(stuck_frame, &mut trace), 1);
    let stop_elapsed = wait_for_cancel_ack(
        &mut stuck,
        stuck_frame,
        &mut trace,
        Duration::from_millis(100),
    )?;
    assert!(
        stop_elapsed <= Duration::from_millis(100),
        "eval Stop took {} ms (budget 100 ms)",
        stop_elapsed.as_millis()
    );
    assert!(!stuck.is_frame_unresponsive(stuck_frame));
    assert_ne!(eval_id.raw(), 0);

    // Renderer remains alive and usable immediately after interrupt.
    let after = stuck.eval_in_frame(stuck_frame, stuck_view, stuck_nav, "1 + 1", &mut trace)?;
    assert_eq!(after.value, "2");

    stuck.shutdown()?;
    healthy.shutdown()?;
    Ok(())
}

#[test]
fn sandboxed_renderer_stops_infinite_load_script_within_100ms() -> TestResult {
    let bin = renderer_binary();
    let mut trace = trace("load")?;
    let mut stuck = IsolatedSession::new(
        bin,
        StoragePartitionId::new(1),
        "https://stuck.test/",
        IsolationMode::Site,
    )?;
    let stuck_frame = stuck.root_frame();
    // The promise is about a renderer that runs. Starting the process reads its
    // program from disk, which is not part of Stop; the test below covers that case.
    stuck.load_in_frame(
        stuck_frame,
        "https://stuck.test/",
        "<!doctype html><body><p>ready</p></body>",
        &mut trace,
    )?;
    let load_at = Instant::now();
    let load_id = stuck.submit_load(
        stuck_frame,
        "https://stuck.test/loop",
        "<!doctype html><body><script>while(true){}</script></body>",
        &mut trace,
        load_at,
    )?;
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(stuck.stop_frame(stuck_frame, &mut trace), 1);
    let load_stop_elapsed = wait_for_cancel_ack(
        &mut stuck,
        stuck_frame,
        &mut trace,
        Duration::from_millis(100),
    )?;
    assert!(
        load_stop_elapsed <= Duration::from_millis(100),
        "load Stop took {} ms (budget 100 ms)",
        load_stop_elapsed.as_millis()
    );
    let drained = stuck.try_poll(&mut trace)?;
    assert!(
        drained
            .iter()
            .all(|item| item.id != load_id || matches!(item.result, Ok(Outcome::Cancelled)))
    );

    // Subsequent clean load succeeds on the same view.
    stuck.load_in_frame(
        stuck_frame,
        "https://stuck.test/recovered",
        "<!doctype html><body><p>recovered</p></body>",
        &mut trace,
    )?;
    let (rec_view, rec_nav) = stuck
        .frame_view(stuck_frame)
        .ok_or("recovered frame missing view")?;
    let text = stuck.visible_text_in_frame(stuck_frame, rec_view, rec_nav, &mut trace)?;
    assert!(text.contains("recovered"), "unexpected text: {text:?}");

    stuck.shutdown()?;
    Ok(())
}

/// A Stop that arrives before the script runs, or before the process is even up,
/// must neither get lost nor leave the view unusable.
#[test]
fn stop_during_renderer_start_is_never_lost() -> TestResult {
    for delay_ms in [0_u64, 1, 5, 10, 20, 40] {
        let mut trace = trace(&format!("early-stop-{delay_ms}"))?;
        let mut session = IsolatedSession::new(
            renderer_binary(),
            StoragePartitionId::new(1),
            "https://early.test/",
            IsolationMode::Site,
        )?;
        let frame = session.root_frame();
        session.submit_load(
            frame,
            "https://early.test/loop",
            "<!doctype html><body><script>while(true){}</script></body>",
            &mut trace,
            Instant::now(),
        )?;
        std::thread::sleep(Duration::from_millis(delay_ms));
        assert_eq!(session.stop_frame(frame, &mut trace), 1);
        // Bounded by process start, not by the script, which would never end.
        wait_for_cancel_ack(&mut session, frame, &mut trace, Duration::from_secs(10))
            .map_err(|err| format!("Stop after {delay_ms} ms: {err}"))?;
        session.load_in_frame(
            frame,
            "https://early.test/recovered",
            "<!doctype html><body><p>recovered</p></body>",
            &mut trace,
        )?;
        let (view, nav) = session
            .frame_view(frame)
            .ok_or("recovered frame missing view")?;
        let text = session.visible_text_in_frame(frame, view, nav, &mut trace)?;
        assert!(text.contains("recovered"), "after {delay_ms} ms: {text:?}");
        session.shutdown()?;
    }
    Ok(())
}
