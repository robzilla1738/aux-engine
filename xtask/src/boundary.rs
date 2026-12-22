#![forbid(unsafe_code)]
//! App-boundary architectural check: every app under `apps/*/Cargo.toml` may
//! depend ONLY on `ae-embed` among all `ae-*` engine crates.
//!
//! Spec: Aux Engine SPEC §21 (`HOST-11b`).

use std::fs;
use std::path::Path;

/// Audits every `apps/*/Cargo.toml` under `root` and returns a violation list.
///
/// Checks `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, and
/// `[target.*.dependencies]` / `[target.*.dev-dependencies]` /
/// `[target.*.build-dependencies]`.
pub fn audit_app_boundaries(root: &Path) -> Result<Vec<String>, String> {
    let apps_dir = root.join("apps");
    if !apps_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<_> = fs::read_dir(&apps_dir)
        .map_err(|err| format!("read {}: {err}", apps_dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| format!("list {}: {err}", apps_dir.display()))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);

    let mut violations = Vec::new();
    for entry in entries {
        let path = entry.path().join("Cargo.toml");
        if !path.is_file() {
            continue;
        }
        let text =
            fs::read_to_string(&path).map_err(|err| format!("read {}: {err}", path.display()))?;
        let app_name = entry.file_name().to_string_lossy().into_owned();
        for (line_no, dep) in forbidden_ae_deps(&text) {
            violations.push(format!(
                "apps/{app_name}/Cargo.toml:{line_no}: forbidden engine dependency '{dep}' (apps may depend only on 'ae-embed')"
            ));
        }
    }
    Ok(violations)
}

/// Parses dependency table entries and returns `(1-based line, crate_name)` for
/// every `ae-*` crate other than `ae-embed`.
fn forbidden_ae_deps(manifest: &str) -> Vec<(usize, String)> {
    let mut in_dep_section = false;
    let mut hits = Vec::new();
    for (idx, raw_line) in manifest.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let header = line[1..line.len() - 1].trim();
            in_dep_section = is_dependency_table(header);
            continue;
        }
        if !in_dep_section {
            continue;
        }
        let Some((lhs, _rhs)) = line.split_once('=') else {
            continue;
        };
        let key = lhs.trim().trim_matches('"').trim_matches('\'');
        if key.starts_with("ae-") && key != "ae-embed" {
            hits.push((idx + 1, key.to_owned()));
        }
    }
    hits
}

fn is_dependency_table(header: &str) -> bool {
    matches!(
        header,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    ) || header.starts_with("target.")
        && (header.ends_with(".dependencies")
            || header.ends_with(".dev-dependencies")
            || header.ends_with(".build-dependencies"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn allows_ae_embed_and_rejects_other_ae_crates() -> Result<(), String> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let temp = std::env::temp_dir().join(format!("xtask-boundary-{unique}"));
        let good = temp.join("apps/good-app");
        let bad = temp.join("apps/bad-app");
        fs::create_dir_all(&good).map_err(|err| err.to_string())?;
        fs::create_dir_all(&bad).map_err(|err| err.to_string())?;

        fs::write(
            good.join("Cargo.toml"),
            "[package]\nname = \"good\"\n[dependencies]\nae-embed = { path = \"../../crates/ae-embed\" }\n# ae-kernel = \"commented\"\n",
        )
        .map_err(|err| err.to_string())?;
        fs::write(
            bad.join("Cargo.toml"),
            "[package]\nname = \"bad\"\n[dependencies]\nae-embed = { path = \"../../crates/ae-embed\" }\nae-kernel = { path = \"../../crates/ae-kernel\" }\n[target.'cfg(unix)'.dev-dependencies]\nae-net = { path = \"../../crates/ae-net\" }\n",
        )
        .map_err(|err| err.to_string())?;

        let violations = audit_app_boundaries(&temp)?;
        let _ = fs::remove_dir_all(&temp);
        assert_eq!(violations.len(), 2, "violations: {violations:?}");
        assert!(violations[0].contains("ae-kernel"));
        assert!(violations[1].contains("ae-net"));
        Ok(())
    }
}
