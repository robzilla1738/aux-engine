#![forbid(unsafe_code)]

//! HOST-08 gate test: with `while(true){}` running in one tab, chrome input
//! latency p99 stays <= 8 ms, tab switching and healthy sibling tabs continue
//! answering immediately, the hang monitor marks the tab unresponsive with
//! non-blocking wake queries, input acks time out cleanly, and Stop terminates
//! the runaway loop inside the sandboxed renderer within 100 ms.

use std::time::{Duration, Instant};

use ae_embed::sdk::HostSurface;
use ae_shell::window_chrome::{ChromeState, ChromeTab};
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE: &str = "<!doctype html><html><body><p>ready</p></body></html>";

fn open_tab(url: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    let launcher = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    Ok(InteractiveBrowser::open(
        HostSurface::Headless {
            width: 640,
            height: 400,
        },
        launcher,
        url,
        PAGE,
    )?)
}

fn percentile_ms(samples: &mut [Duration], pct: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_unstable();
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let idx = (((samples.len() - 1) as f64) * pct).round() as usize;
    samples[idx.min(samples.len() - 1)].as_secs_f64() * 1000.0
}

#[test]
fn hung_tab_keeps_chrome_input_p99_under_8ms_and_stops_within_100ms() -> TestResult {
    let mut tab1 = open_tab("https://hung.test/page")?;
    let mut tab2 = open_tab("https://healthy.test/page")?;
    let root1 = tab1.root_frame();
    let root2 = tab2.root_frame();

    tab1.set_hang_threshold(Duration::from_millis(40));
    tab1.set_input_ack_timeout(Duration::from_millis(60));
    let _ = tab1.submit_eval(root1, "while(true){}")?;

    std::thread::sleep(Duration::from_millis(60));
    let _ = tab1.poll_requests(Instant::now());
    assert!(tab1.has_unresponsive_frame());
    assert!(tab1.is_frame_unresponsive(root1));

    let mut chrome = ChromeState {
        tabs: vec![
            ChromeTab {
                title: "Hung".to_owned(),
                has_error: false,
                loading: false,
                crashed: false,
                unresponsive: tab1.has_unresponsive_frame(),
                badge_char: Some('H'),
            },
            ChromeTab::simple("Healthy"),
        ],
        active: 0,
        ..ChromeState::default()
    };
    assert!(chrome.is_active_unresponsive());

    // Measure 100 non-blocking UI-loop cycles: poll hung tab, query wake/animation
    // state (must never block!), switch active tab, and update chrome omnibox state.
    let mut latencies = Vec::with_capacity(100);
    for step in 0..100_usize {
        let t0 = Instant::now();
        let _ = tab1.poll_requests(t0);
        let _ = tab1.has_active_dom_animations();
        let _ = tab1.next_wake_deadline_ms(i64::try_from(step).unwrap_or(0));
        chrome.active = step % 2;
        chrome.address.push(if step % 2 == 0 { 'a' } else { 'b' });
        chrome.caret = chrome.address.len();
        latencies.push(t0.elapsed());
    }
    let p99_ms = percentile_ms(&mut latencies, 0.99);
    assert!(
        p99_ms <= 8.0,
        "chrome UI/input loop p99 was {p99_ms:.3} ms (budget 8.0 ms)"
    );

    // Tab 2 answers immediately while Tab 1 is still stuck in while(true){}.
    assert_eq!(tab2.evaluate_in_frame(root2, "20 + 22")?, "42");

    // Input submitted to the hung tab settles on input_ack_timeout without blocking UI.
    let pointer_id = tab1.submit_pointer(
        root1,
        ae_kernel::PointerKind::Down,
        10.0,
        10.0,
        0.0,
        0.0,
        0,
        1,
        0,
    )?;
    std::thread::sleep(Duration::from_millis(80));
    let settled = tab1.poll_requests(Instant::now());
    assert!(settled.iter().any(|item| {
        item.id == pointer_id
            && item
                .result
                .as_ref()
                .err()
                .is_some_and(|msg| msg.contains("deadline expired"))
    }));

    // Stop interrupts Tab 1's runaway loop inside the sandboxed renderer within 100 ms.
    let stop_started = Instant::now();
    let _ = tab1.stop_all_frames();
    loop {
        let _ = tab1.poll_requests(Instant::now());
        if !tab1.awaiting_cancel_ack(root1) {
            break;
        }
        if stop_started.elapsed() >= Duration::from_millis(100) {
            return Err(format!(
                "Stop took {} ms (budget 100 ms)",
                stop_started.elapsed().as_millis()
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!tab1.has_unresponsive_frame());
    assert_eq!(tab1.evaluate_in_frame(root1, "1 + 1")?, "2");

    tab1.shutdown()?;
    tab2.shutdown()?;
    Ok(())
}
