use std::env;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let name = "ae-shell-headless";
    let candidates: Vec<PathBuf> = exe.ancestors().skip(1).map(|dir| dir.join(name)).collect();
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(format!(
        "ae-shell-headless binary not found under {}",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn run(args: &[&str]) -> Result<Output, String> {
    Command::new(binary()?)
        .args(args)
        .output()
        .map_err(|error| error.to_string())
}

#[test]
fn serve_answers_json_rpc_lines_until_eof() -> Result<(), String> {
    let mut child = Command::new(binary()?)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let requests = [
        r#"{"id":1,"expression":"1+2"}"#,
        r#"{"id":2,"expression":"let serve_state = 40"}"#,
        r#"{"id":3,"expression":"serve_state + 2"}"#,
        r#"{"id":4,"expression":"nope"}"#,
    ]
    .join("\n")
        + "\n";
    child
        .stdin
        .as_mut()
        .ok_or("serve has no stdin")?
        .write_all(requests.as_bytes())
        .map_err(|error| error.to_string())?;
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("status {}: {stderr}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    for needle in [
        r#"{"id":1,"result":"3"}"#,
        r#"{"id":3,"result":"42"}"#,
        r#"{"id":4,"error":"#, // the ReferenceError text follows
    ] {
        if !stdout.contains(needle) {
            return Err(stdout);
        }
    }
    Ok(())
}

#[test]
fn render_explicit_height_clips_to_the_requested_viewport() -> Result<(), String> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/pages/full-page-viewport-overflow.html");
    let output = env::temp_dir().join(format!("ae-full-page-{}.png", std::process::id()));
    let result = run(&[
        "render",
        fixture.to_str().ok_or("fixture path is not utf-8")?,
        output.to_str().ok_or("output path is not utf-8")?,
        "--width",
        "320",
        "--height",
        "300",
        "--builtin-fonts",
    ])?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned());
    }
    let png = std::fs::read(&output).map_err(|error| error.to_string())?;
    let _ = std::fs::remove_file(&output);
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("render did not write a PNG".to_owned());
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    if (width, height) != (320, 300) {
        return Err(format!(
            "expected 320x300 viewport clip, got {width}x{height}"
        ));
    }
    Ok(())
}

#[test]
fn binary_prints_the_value_and_fails_on_errors() -> Result<(), String> {
    let ok = run(&["1+2"])?;
    if !ok.status.success() {
        let stderr = String::from_utf8_lossy(&ok.stderr);
        return Err(format!("status {}: {stderr}", ok.status));
    }
    let stdout = String::from_utf8_lossy(&ok.stdout);
    if stdout.trim_end() != "3" {
        return Err(stdout.into_owned());
    }

    let thrown = run(&["nope"])?;
    if thrown.status.success() {
        return Err("exception should exit non-zero".to_owned());
    }
    let missing = run(&[])?;
    if missing.status.success() {
        return Err("missing expression should exit non-zero".to_owned());
    }
    Ok(())
}

#[test]
fn a_missing_decoder_is_reported() -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    // A copy with no `ae-decoder` anywhere above it, as a broken install has.
    let dir = env::temp_dir().join(format!("ae-no-decoder-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(error)?;
    let alone = dir.join("ae-shell-headless");
    std::fs::copy(binary()?, &alone).map_err(error)?;
    let page = dir.join("page.html");
    std::fs::write(&page, "<!doctype html><p>no images</p>").map_err(error)?;
    let output = Command::new(&alone)
        .arg("render")
        .arg(&page)
        .arg(dir.join("page.png"))
        .output();
    std::fs::remove_dir_all(&dir).map_err(error)?;
    let output = output.map_err(error)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("ae-decoder"), "stderr: {stderr:?}");
    Ok(())
}
