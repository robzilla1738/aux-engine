//! Daily-driver certification smoke for `ae-shell` on macOS and Linux.
//!
//! This is the runnable slice of the N21 daily-driver gate that a
//! developer machine or CI runner can check directly:
//!
//! - session surface detection never panics and never selects X11 (Linux
//!   embeds through Wayland or falls back to headless rendering);
//! - cold start (engine, partition, first view, first navigation, first
//!   script) completes within the smoke bound;
//! - RSS stays within the smoke bound after representative app flows;
//! - ten representative app flows navigate, name, script, and render.
//!
//! The strict N21 numbers (cold start < 150 ms, RSS <= 70% of Chromium)
//! are measured in release on the pinned perf-lab hardware and recorded in
//! the evidence bundle; the bounds here keep debug and shared CI runners
//! green while still catching hangs and leaks.
//!
//! Spec: Aux Engine SPEC §21 (daily-driver gate), SPEC §4 (OS sandboxes).

use std::time::{Duration, Instant};

use ae_embed::sdk::{
    AllowAllDelegate, Engine, EngineConfig, HostSurface, NavigationDecision, PartitionSpec,
    StoragePartition,
};
use ae_shell_headless::render::{RenderOptions, render_html};

/// Smoke bound for one cold start (engine to first script) on any runner.
const COLD_START_BOUND: Duration = Duration::from_millis(2_000);

/// Smoke bound for total RSS after the representative flows.
const RSS_BOUND_KB: u64 = 1_000_000;

/// Ten representative daily-driver flows.
const FLOWS: [(&str, &str); 10] = [
    ("inbox", "Inbox message 0"),
    ("article", "Feature article 1"),
    ("store", "Product card 2"),
    ("settings", "Preference row 3"),
    ("calendar", "Event block 4"),
    ("chat", "Chat message 5"),
    ("search", "Search hit 6"),
    ("docs", "Document section 7"),
    ("checkout", "Order summary 8"),
    ("dashboard", "Metric tile 9"),
];

/// Reads this process's RSS in KiB through `ps` (macOS and Linux).
///
/// # Errors
/// `ps` could not be spawned or its output did not parse.
fn rss_kb() -> Result<u64, String> {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("ps exited with {}", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|error| error.to_string())
}

fn flow_html(label: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{label}</title><style>\
         html, body {{ margin: 0; width: 600px; }}\
         body {{ font-size: 16px; line-height: 24px; background-color: #ffffff; }}\
         .card {{ margin: 8px; padding: 6px; border: 3px solid #1f2937; \
         background-color: #dbeafe; }}\
         </style></head><body>\
         <div class=\"card\" role=\"button\" aria-label=\"{label}\">{label}</div>\
         <p>{label} body copy.</p>\
         </body></html>"
    )
}

#[test]
fn daily_driver_certification_smoke() -> Result<(), String> {
    let surface = HostSurface::detect_or_headless(1280, 800);
    #[cfg(target_os = "macos")]
    if !matches!(surface, HostSurface::MacOS { .. }) {
        return Err(format!(
            "macOS must detect its native surface, got {surface:?}"
        ));
    }
    #[cfg(not(target_os = "macos"))]
    if !matches!(
        surface,
        HostSurface::Headless { .. } | HostSurface::Wayland { .. }
    ) {
        return Err(format!(
            "non-macOS must be headless or Wayland, got {surface:?}"
        ));
    }

    let before_kb = rss_kb()?;
    let cold = Instant::now();
    let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
    let partition = engine.partition(PartitionSpec::ephemeral("daily-driver"));
    let mut first = partition
        .create_view(
            HostSurface::Headless {
                width: 800,
                height: 600,
            },
            Box::new(AllowAllDelegate),
        )
        .map_err(|error| error.to_string())?;
    first
        .navigate_html("about:blank", "<!doctype html><html><body></body></html>")
        .map_err(|error| error.to_string())?;
    let tag = first
        .evaluate("document.documentElement.tagName")
        .map_err(|error| error.to_string())?;
    if tag != "HTML" {
        return Err(format!("live document tag is {tag:?}"));
    }
    let cold_elapsed = cold.elapsed();
    if cold_elapsed > COLD_START_BOUND {
        return Err(format!("cold start took {cold_elapsed:?}"));
    }

    run_flows(&partition)?;
    render_smoke()?;

    let after_kb = rss_kb()?;
    if after_kb > RSS_BOUND_KB {
        return Err(format!("RSS {after_kb} KiB exceeds the smoke bound"));
    }
    let growth_kb = after_kb.saturating_sub(before_kb);
    if growth_kb > 768_000 {
        return Err(format!("RSS grew {growth_kb} KiB across ten flows"));
    }
    Ok(())
}

/// Navigates, names, and scripts ten representative flows.
fn run_flows(partition: &StoragePartition) -> Result<(), String> {
    for (slug, label) in FLOWS {
        let html = flow_html(label);
        let mut view = partition
            .create_view(
                HostSurface::Headless {
                    width: 800,
                    height: 600,
                },
                Box::new(AllowAllDelegate),
            )
            .map_err(|error| error.to_string())?;
        let url = format!("https://example.invalid/{slug}");
        let decision = view
            .navigate_html(&url, &html)
            .map_err(|error| error.to_string())?;
        if decision != NavigationDecision::Allow {
            return Err(format!("{slug}: navigation was cancelled"));
        }
        let names = view.accessible_names();
        if !names.iter().any(|name| name == label) {
            return Err(format!("{slug}: names {names:?} miss {label:?}"));
        }
        let sum = view.evaluate("1+2").map_err(|error| error.to_string())?;
        if sum != "3" {
            return Err(format!("{slug}: script returned {sum:?}"));
        }
    }
    Ok(())
}

/// Renders one representative page to a PNG.
fn render_smoke() -> Result<(), String> {
    let html = flow_html("Render smoke");
    let page = render_html(&html, &RenderOptions::new(600.0)).map_err(|error| error.to_string())?;
    if !page.png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("render did not produce a PNG".to_owned());
    }
    if page.width == 0 || page.height == 0 {
        return Err("render produced an empty page".to_owned());
    }
    Ok(())
}
