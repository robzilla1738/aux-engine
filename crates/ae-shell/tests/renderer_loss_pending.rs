//! Renderer-loss settlement: an in-flight request for a killed child must be
//! refused as `renderer-exited` at observation, not left pending or reported
//! as a timeout, and the dead document's cached frame must read stale.

use std::time::{Duration, Instant};

use ae_embed::sdk::HostSurface;
use ae_shell::{InteractiveBrowser, ProcessLauncher};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE: &str = "<!doctype html><html><body style=\"margin:0\">\
<div id=mark>alive</div></body></html>";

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

#[cfg(unix)]
#[test]
fn renderer_death_settles_inflight_request_as_exited_and_marks_the_frame_stale() -> TestResult {
    let mut browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 320,
            height: 240,
        },
        launcher(),
        "https://loss.test/page",
        PAGE,
    )?;
    let root = browser.root_frame();
    let pid = browser
        .frame_os_pid(root)
        .ok_or("root child has no OS pid")?;

    // Keep the child busy so the request is still in flight when it dies.
    browser.submit_eval(root, "while(true){}")?;
    assert_eq!(browser.pending_on_frame(root), 1);

    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()?;
    assert!(killed.success(), "kill -9 {pid} failed");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut deaths = Vec::new();
    while Instant::now() < deadline {
        deaths = browser.poll_child_deaths()?;
        if !deaths.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(deaths, vec![pid], "child death was observed once");
    assert_eq!(browser.stale_child_frame(root), Some("child-died"));
    assert!(browser.frame_child_is_dead(root));

    let outcomes = browser.poll_requests(Instant::now());
    let request = outcomes
        .iter()
        .find(|outcome| outcome.result.is_err())
        .ok_or("dead child did not settle its in-flight request")?;
    let error = request
        .result
        .as_ref()
        .err()
        .ok_or("missing settlement error")?;
    assert!(
        error.contains("renderer exited"),
        "expected renderer-exited settlement, got {error:?}"
    );
    assert_eq!(browser.pending_on_frame(root), 0);
    assert_eq!(browser.pending_requests(), 0);

    browser.shutdown()?;
    Ok(())
}
