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
    if stdout.trim_end() != "1\nSave" {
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
