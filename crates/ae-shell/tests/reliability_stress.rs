#![forbid(unsafe_code)]

//! Automated 500-operation mixed interactive reliability & memory stress test.
//!
//! Covers repeated tab open/close/switch, navigation, history back/forward,
//! desktop/narrow resize, scrolling, focus/typing, selection, Retina chrome
//! generation, OOPIF child renderer crash recovery, and bounded process RSS.

use std::process::Command;

use ae_embed::sdk::HostSurface;
use ae_shell::window_chrome::{
    ChromeHit, ChromeState, ChromeTab, FindBarState, OmniboxEditState, ThemeMode,
    chrome_html_scaled, hit_test_state, new_tab_html, resolve_omnibox_input,
};
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE_A: &str = "<!doctype html><html><head><title>Stress Alpha</title></head>\
    <body style=\"margin:0;height:2200px\">\
    <h1 id=\"top\">Alpha Surface</h1>\
    <input id=\"q\" type=\"text\" value=\"\">\
    <p>Searchable alpha payload for stress testing.</p>\
    </body></html>";

const PAGE_B: &str = "<!doctype html><html><head><title>Stress Beta</title></head>\
    <body style=\"margin:0;height:2600px\">\
    <h1>Beta Surface</h1>\
    <input id=\"b\" type=\"text\" value=\"init\">\
    <p>Beta document body content.</p>\
    </body></html>";

const CHILD_HTML: &str = "<!doctype html><html><body style=\"margin:0\">\
    <button aria-label=\"Frame Action\">OK</button></body></html>";

const RECOVERED_HTML: &str = "<!doctype html><html><body style=\"margin:0\">\
    <button aria-label=\"Recovered Action\">Recovered</button></body></html>";

fn current_rss_kib() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse::<u64>().ok()
}

fn open_tab(url: &str, html: &str) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    let launcher = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    let browser = InteractiveBrowser::open(
        HostSurface::Headless {
            width: 1120,
            height: 760,
        },
        launcher,
        url,
        html,
    )?;
    Ok(browser)
}

fn run_crash_recovery_cycles(rounds: usize) -> Result<usize, Box<dyn std::error::Error>> {
    let mut ops = 0usize;
    for round in 0..rounds {
        let mut isolated = open_tab("https://root.example/app", PAGE_A)?;
        let root_frame = isolated.root_frame();
        let rect = ae_kernel::FrameBox::new(20.0, 40.0, 260.0, 120.0)?;
        let (child, _) = isolated.attach_child_frame(
            root_frame,
            &format!("https://widget-{round}.other.example/embed"),
            CHILD_HTML,
            rect,
        )?;
        let (crash_receipt, _frame_receipt) =
            isolated.crash_and_restart_child_frame(child.frame_id, RECOVERED_HTML)?;
        assert!(crash_receipt.crashed_ping_failed);
        assert!(crash_receipt.survivors_responsive);
        assert_ne!(crash_receipt.replacement_pid, crash_receipt.crashed_pid);
        let a11y = isolated.stitched_accessibility_tree()?;
        assert!(
            a11y.iter().any(|n| n.name == "Recovered Action"),
            "recovered child accessibility node missing"
        );
        isolated.shutdown()?;
        ops += 4;
    }
    Ok(ops)
}

fn exercise_chrome_and_omnibox_step(
    chrome_state: &ChromeState,
    omnibox: &mut OmniboxEditState,
) -> usize {
    let html = chrome_html_scaled(chrome_state, 2.0);
    assert!(html.contains("Tab 0"));
    assert_eq!(
        hit_test_state(chrome_state, 20.0, 14.0),
        Some(ChromeHit::TrafficLights)
    );
    let _ = hit_test_state(chrome_state, 150.0, 56.0);
    let _ = hit_test_state(chrome_state, 160.0, 96.0);
    omnibox.select_all();
    omnibox.insert_str("aux.org");
    omnibox.move_left(false);
    omnibox.backspace();
    let _ = resolve_omnibox_input(&omnibox.text);
    9
}

#[test]
fn mixed_500_op_tab_nav_resize_scroll_and_crash_recovery_stays_stable() -> TestResult {
    let mut tabs: Vec<InteractiveBrowser> = vec![
        open_tab("https://alpha.example/", PAGE_A)?,
        open_tab("https://beta.example/", PAGE_B)?,
        open_tab("about:newtab", &new_tab_html(ThemeMode::Light, "stress"))?,
    ];
    let mut ops = 0usize;

    // Warmup cycle before measuring baseline RSS.
    tabs[0].resize_root_frame(1120, 682)?;
    tabs[0].navigate_root("https://alpha.example/warmup", PAGE_A)?;
    let warmup_rss_kib = current_rss_kib();

    let viewports = [(1120_u32, 682_u32), (420, 682), (1280, 800), (960, 640)];
    let mut omnibox = OmniboxEditState::new("https://alpha.example/");

    for step in 0_usize..32 {
        let tab_count = tabs.len();
        let active = step % tab_count;
        let tab = &mut tabs[active];
        let (w, h) = viewports[step % viewports.len()];

        // 1. Switch active tab, build Retina chrome HTML, hit-test, and edit omnibox.
        let chrome_state = ChromeState {
            width: f64::from(w),
            tabs: (0..tab_count)
                .map(|i| ChromeTab::simple(format!("Tab {i}")))
                .collect(),
            active,
            address: tab.current_url(),
            theme: if step % 2 == 0 {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            },
            find: FindBarState {
                open: step % 2 == 1,
                focused: step % 2 == 1,
                query: "alpha".to_owned(),
                active_match: 1,
                total_matches: 1,
            },
            ..ChromeState::default()
        };
        ops += exercise_chrome_and_omnibox_step(&chrome_state, &mut omnibox);

        // 2. Resize across desktop & narrow sizes.
        if step % 3 == 0 {
            tab.resize_root_frame(w, h)?;
            assert_eq!(tab.root_viewport()?, (w, h));
            ops += 1;
        }

        // 3. Scroll down and back up cleanly, asserting clamping.
        if step % 2 == 0 {
            let scrolled_frame = tab.scroll_at(20.0, 20.0, 0.0, 180.0)?;
            let (_, sy) = tab.frame_scroll(scrolled_frame)?;
            assert!(sy >= 0);
            tab.scroll_to(0, 0)?;
            let (_, sy_top) = tab.frame_scroll(scrolled_frame)?;
            assert_eq!(sy_top, 0);
            ops += 4;
        }

        // 4. Advance animation/timer tick + focus/input cycle.
        let _ = tab.tick(i64::try_from(step * 16).unwrap_or(0))?;
        let _ = tab.tab_next();
        let _ = tab.tab_prev();
        let _ = tab.type_into_focused("a");
        let _ = tab.backspace_in_focused();
        ops += 5;

        // 5. Periodic navigation & back/forward history.
        if step % 5 == 0 {
            let next_url = format!("https://nav.example/step-{step}");
            let body = if step % 10 == 0 { PAGE_B } else { PAGE_A };
            let _ = tab.navigate_root(&next_url, body)?;
            let _ = tab.go_back()?;
            let _ = tab.go_forward()?;
            ops += 3;
        }

        // 6. Periodic tab open / close churn (keeping 3..5 tabs active).
        if step % 8 == 4 {
            let extra = open_tab(
                &format!("https://tab-{step}.example/"),
                &new_tab_html(ThemeMode::Dark, "stress"),
            )?;
            tabs.push(extra);
            ops += 1;
            if tabs.len() > 5 {
                let closed = tabs.remove(tabs.len() - 1);
                closed.shutdown()?;
                ops += 1;
            }
        }
    }

    // 7. Real OOPIF child renderer crash & isolated recovery cycles.
    ops += run_crash_recovery_cycles(3)?;

    assert!(ops >= 500, "expected >= 500 mixed ops, ran {ops}");

    for tab in tabs {
        tab.shutdown()?;
    }

    if let (Some(before_kib), Some(after_kib)) = (warmup_rss_kib, current_rss_kib()) {
        // Guard against runaway memory leaks over 500+ mixed operations.
        let growth_kib = after_kib.saturating_sub(before_kib);
        assert!(
            growth_kib < 262_144,
            "unexpected RSS growth: before={before_kib} KiB after={after_kib} KiB (+{growth_kib} KiB)"
        );
    }

    Ok(())
}
