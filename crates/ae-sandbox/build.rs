#![forbid(unsafe_code)]

//! Build-time guard verifying every Seatbelt profile stays deny-by-default
//! with no unfiltered `mach-lookup` or `ipc-posix-shm` rules.

use std::fs;
use std::path::Path;

#[path = "src/profile_policy.rs"]
mod profile_policy;

fn main() -> Result<(), String> {
    let profiles_dir = Path::new("profiles");
    println!("cargo:rerun-if-changed={}", profiles_dir.display());

    let entries = fs::read_dir(profiles_dir)
        .map_err(|err| format!("failed to read {}: {err}", profiles_dir.display()))?;

    let mut count = 0_usize;
    for entry in entries {
        let path = entry
            .map_err(|err| format!("failed to inspect profile entry: {err}"))?
            .path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("sb") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        let content = fs::read_to_string(&path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        profile_policy::validate_seatbelt_profile(&path.display().to_string(), &content)?;
        count += 1;
    }

    if count == 0 {
        return Err(format!(
            "no .sb profiles found in {}",
            profiles_dir.display()
        ));
    }
    Ok(())
}
