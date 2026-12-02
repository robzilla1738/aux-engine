use std::env;
use std::path::PathBuf;
use std::process::{Command, Output};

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
