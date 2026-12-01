use std::env;
use std::path::PathBuf;
use std::process::Command;

fn binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let deps = exe
        .parent()
        .ok_or_else(|| format!("no parent for {}", exe.display()))?;
    let profile = deps
        .parent()
        .ok_or_else(|| format!("no profile directory for {}", deps.display()))?;
    let path = profile.join("ae-shell");
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("ae-shell binary not found at {}", path.display()))
    }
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
