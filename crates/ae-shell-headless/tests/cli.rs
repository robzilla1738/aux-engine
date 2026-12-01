use std::env;
use std::path::PathBuf;
use std::process::{Command, Output};

fn binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let deps = exe
        .parent()
        .ok_or_else(|| format!("no parent for {}", exe.display()))?;
    let profile = deps
        .parent()
        .ok_or_else(|| format!("no profile directory for {}", deps.display()))?;
    let path = profile.join("ae-shell-headless");
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "ae-shell-headless binary not found at {}",
            path.display()
        ))
    }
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
