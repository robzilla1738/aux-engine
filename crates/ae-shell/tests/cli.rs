use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let name = "ae-shell";
    let candidates: Vec<PathBuf> = exe.ancestors().skip(1).map(|dir| dir.join(name)).collect();
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(format!(
        "ae-shell binary not found under {}",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn temp_html(body: &str) -> Result<PathBuf, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!("ae-shell-cli-{}_{id}.html", std::process::id()));
    std::fs::write(
        &path,
        format!("<!doctype html><html><body>{body}</body></html>"),
    )
    .map_err(|error| error.to_string())?;
    Ok(path)
}

fn run(args: &[&str]) -> Result<String, String> {
    let output = Command::new(binary()?)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("status {}: {stderr}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn binary_prints_version_and_name() -> Result<(), String> {
    let output = Command::new(binary()?)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("status {}: {stderr}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected = format!("{}\nSave", ae_embed::ABI_VERSION);
    if stdout.trim_end() != expected {
        return Err(stdout.into_owned());
    }
    Ok(())
}

#[test]
fn binary_opens_a_file_through_the_address_bar() -> Result<(), String> {
    let path = temp_html("<button aria-label=\"Save\">Click</button>")?;
    let text = run(&["open", &path.to_string_lossy(), "--headless"]);
    let _ = std::fs::remove_file(&path);
    let text = text?;
    if !text.contains("surface=headless") || !text.contains("tab=0") || !text.contains("Save") {
        return Err(text);
    }
    Ok(())
}

#[test]
fn binary_evaluates_and_snapshots() -> Result<(), String> {
    let value = run(&["eval", "1+2"])?;
    if value.trim_end() != "3" {
        return Err(value);
    }
    let path = temp_html("<button aria-label=\"Go\">x</button>")?;
    let names = run(&["snapshot", &path.to_string_lossy()]);
    let _ = std::fs::remove_file(&path);
    let names = names?;
    if names.trim_end() != "Go" {
        return Err(names);
    }
    Ok(())
}

#[test]
fn binary_replays_canonical_journey_across_surfaces() -> Result<(), String> {
    for (surface, surface_tag) in [
        ("macos", "\"surface\": \"macos:"),
        ("wayland", "\"surface\": \"wayland:"),
        ("headless", "\"surface\": \"headless:"),
    ] {
        let json = run(&["replay", "--surface", surface, "--ipc-worker", "--json"])?;
        for needle in [
            surface_tag,
            "\"launcher\": \"unix-socket-worker\"",
            "\"steps_completed\": 8",
            "\"strict_process_isolation\": true",
            "\"strict_state_isolation\": true",
            "\"clean_crash_recovery\": true",
            "\"bfcache_round_trip\": true",
            "\"copied_selection\": \"Interactive\"",
            "\"selection_highlighted\": true",
        ] {
            if !json.contains(needle) {
                return Err(format!("missing {needle} in {surface} trace: {json}"));
            }
        }
    }
    let summary = run(&["replay", "--surface", "headless", "--ipc-worker"])?;
    if !summary.contains("steps=8") && summary.trim().is_empty() {
        return Err(format!("unexpected replay summary: {summary}"));
    }
    Ok(())
}

/// Idle-tick gate (manual): needs a macOS `WindowServer` session. Proves the
/// window runs `requestAnimationFrame`/timers and presents frames without any
/// input, which is what makes CSS animations and clock-driven pages live.
#[test]
#[ignore = "needs a macOS WindowServer session"]
fn binary_window_presents_idle_animation_frames() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("idle animation smoke only runs on macOS aarch64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let path = temp_html(
            "<div id=box style=\"width:200px;height:100px;background:#ff0000\"></div>\
             <script>\
               var frame = 0;\
               function tick() {\
                 frame += 1;\
                 document.getElementById('box').style.background = \
                   frame % 2 ? '#00ff00' : '#0000ff';\
                 requestAnimationFrame(tick);\
               }\
               requestAnimationFrame(tick);\
               setTimeout(function () {\
                 document.title = 'timed ' + frame;\
               }, 100);\
             </script>",
        )?;
        let text = run(&["window", &path.to_string_lossy(), "--timeout-ms", "1200"]);
        let _ = std::fs::remove_file(&path);
        let text = text?;
        let frames = text
            .lines()
            .find_map(|line| line.strip_prefix("frames_presented="))
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| format!("missing frames_presented receipt: {text}"))?;
        if frames < 3 {
            return Err(format!(
                "idle animation presented only {frames} frames: {text}"
            ));
        }
        if !text.contains("scripts_executed=1") {
            return Err(format!("the page script did not run: {text}"));
        }
        Ok(())
    }
}

/// Native-window smoke gate (manual): needs a macOS `WindowServer` session, so
/// it is ignored in CI. Run with:
/// `cargo build -p ae-renderer && cargo test -p ae-shell --test cli binary_opens_native_window -- --ignored`
/// (the `ae-renderer` binary must exist because the window loop opens its
/// live `InteractiveBrowser` session through the sandboxed renderer,
/// exactly like `replay`).
#[test]
#[ignore = "needs a macOS WindowServer session"]
fn binary_opens_native_window() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("native window smoke only runs on macOS aarch64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let path = temp_html(
            "<div style=\"background:#ff0000;width:200px;height:100px\"></div>\
             <div style=\"background:#0000ff;width:200px;height:100px\"></div>",
        )?;
        let text = run(&["window", &path.to_string_lossy(), "--timeout-ms", "2000"]);
        let _ = std::fs::remove_file(&path);
        let text = text?;
        if !text.contains("window=created ") {
            return Err(text);
        }
        let frames = text
            .lines()
            .find_map(|line| line.strip_prefix("frames_presented="))
            .ok_or_else(|| format!("missing frames_presented receipt: {text}"))?;
        let frames: u64 = frames
            .parse()
            .map_err(|_| format!("bad frames_presented receipt: {text}"))?;
        if frames < 1 {
            return Err(text);
        }
        if !text.contains("close_reason=timeout") {
            return Err(text);
        }
        // Timeout-only run: the classified pump must not crash and must
        // report zero handled input events (receipt lines must parse).
        for counter in [
            "events_handled",
            "clicks",
            "keys",
            "resizes",
            "typed_refused",
        ] {
            let prefix = format!("{counter}=");
            let value = text
                .lines()
                .find_map(|line| line.strip_prefix(&prefix))
                .ok_or_else(|| format!("missing {counter} receipt line: {text}"))?;
            let value: u64 = value
                .parse()
                .map_err(|_| format!("bad {counter} receipt value {value:?}: {text}"))?;
            if counter != "typed_refused" && value != 0 {
                return Err(format!(
                    "timeout-only run reported {counter}={value}, expected 0: {text}"
                ));
            }
        }
        if !text.lines().any(|line| line.starts_with("backing_scale=")) {
            return Err(format!("missing backing_scale receipt line: {text}"));
        }
        Ok(())
    }
}

/// Live-window replay gate (manual): needs a macOS `WindowServer` session, so
/// it is ignored in CI like the other native-window gates. Run with:
/// `cargo build -p ae-renderer && cargo test -p ae-shell --test cli binary_replays_the_journey_in_a_live_window -- --ignored`
///
/// The `ae-renderer` binary must exist because the live replay opens its
/// `InteractiveBrowser` sessions through the sandboxed renderer, exactly like
/// `window` and the synthetic `replay`.
#[test]
#[ignore = "needs a macOS WindowServer session"]
fn binary_replays_the_journey_in_a_live_window() -> Result<(), String> {
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Err("live-window replay only runs on macOS aarch64".to_owned())
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let text = run(&["replay", "--surface", "macos", "--window"])?;
        // Every step must pass and be named, so a failure says which one broke.
        for step in [
            "navigate_root_initial",
            "attach_cross_site_oopif",
            "hit_test_focus_and_type",
            "select_copy_and_highlight",
            "stitched_accessibility_bounds",
            "verify_state_and_partition_isolation",
            "crash_and_restart_oopif_renderer",
            "history_bfcache_back_and_forward",
        ] {
            let needle = format!("name={step} verdict=pass");
            if !text.contains(&needle) {
                return Err(format!("step {step} did not pass: {text}"));
            }
        }
        for needle in [
            "result=pass steps=8 failed=0",
            "click=1 expected=search",
            "click=2 expected=widget-input",
            "focus=1 by=tab expected=widget-btn",
            "ring_painted=true",
            "isolation=process:true state:true verdict=pass",
            "recovery=verdict=pass",
            "bfcache=",
        ] {
            if !text.contains(needle) {
                return Err(format!("missing {needle} in live receipt: {text}"));
            }
        }
        // Focus rings are only expected for keyboard focus.
        if !text.contains("focus=1 by=click expected=search element=search child=false ring_pixels=0 ring_painted=false verdict=pass") {
            return Err(format!("pointer focus painted a ring: {text}"));
        }
        // Measurements must be present and plausible.
        for line in text.lines() {
            for prefix in [
                "startup_us=",
                "rss=start:",
                "frames=presented:",
                "deadline_us:",
                "p99_us:",
            ] {
                if line.starts_with(prefix) {
                    let value = line
                        .split_once(prefix)
                        .map(|(_, value)| value)
                        .unwrap_or_default();
                    let first = value
                        .split([' ', ':'].as_slice())
                        .next()
                        .unwrap_or_default();
                    let parsed = first.parse::<u64>();
                    if parsed.map_or(true, |number| number == 0) {
                        return Err(format!("bad measurement line {line:?}: {text}"));
                    }
                }
            }
        }
        if !text.contains("frames=presented:") || !text.contains("dropped:0") {
            // Dropped frames may legitimately be non-zero on a loaded host; the
            // line must still parse.
            if !text
                .lines()
                .any(|line| line.starts_with("frames=presented:"))
            {
                return Err(format!("missing frame statistics: {text}"));
            }
        }
        Ok(())
    }
}
