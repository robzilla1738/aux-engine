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

/// What the manifest lines after a table header belong to.
enum Table {
    /// Not a dependency table.
    Other,
    /// `[dependencies]` and its kin, one dependency per key.
    Dependencies,
    /// `[dependencies.name]`: one dependency, renamed by a `package` key.
    Dependency {
        line: usize,
        name: String,
        package: Option<String>,
    },
}

/// Parses dependency table entries and returns `(1-based line, crate_name)` for
/// every `ae-*` crate other than `ae-embed`, however the manifest spells it.
fn forbidden_ae_deps(manifest: &str) -> Vec<(usize, String)> {
    let mut table = Table::Other;
    let mut found = Vec::new();
    for (idx, raw_line) in manifest.lines().enumerate() {
        let line = without_comment(raw_line).trim();
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            close(&table, &mut found);
            table = open_table(header.trim(), idx + 1);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key_segments(key), value.trim());
        match &mut table {
            Table::Other => {}
            Table::Dependency { package, .. } => {
                if key == ["package"] {
                    *package = Some(unquoted(value).to_owned());
                }
            }
            Table::Dependencies => {
                let Some(name) = key.first() else { continue };
                // `name = { package = "x" }`, `name.package = "x"`, or `name`.
                let renamed = if key.get(1).is_some_and(|part| part == "package") {
                    Some(unquoted(value))
                } else {
                    inline_package(value)
                };
                found.push((idx + 1, renamed.unwrap_or(name).to_owned()));
            }
        }
    }
    close(&table, &mut found);
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|(_, name)| {
        name.starts_with("ae-") && name != "ae-embed" && seen.insert(name.clone())
    });
    found
}

fn open_table(header: &str, line: usize) -> Table {
    let segments = key_segments(header);
    let holds_dependencies = |segment: &String| {
        matches!(
            segment.as_str(),
            "dependencies" | "dev-dependencies" | "build-dependencies"
        )
    };
    match segments.as_slice() {
        [.., last] if holds_dependencies(last) => Table::Dependencies,
        [.., parent, name] if holds_dependencies(parent) => Table::Dependency {
            line,
            name: name.clone(),
            package: None,
        },
        _ => Table::Other,
    }
}

fn close(table: &Table, found: &mut Vec<(usize, String)>) {
    if let Table::Dependency {
        line,
        name,
        package,
    } = table
    {
        found.push((*line, package.as_ref().unwrap_or(name).clone()));
    }
}

/// `line` up to the comment that ends it, if one does.
fn without_comment(line: &str) -> &str {
    let mut quote = None;
    for (at, character) in line.char_indices() {
        match (quote, character) {
            (None, '#') => return &line[..at],
            (None, '"' | '\'') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            _ => {}
        }
    }
    line
}

/// The parts of a dotted key, without the quotes around any of them.
fn key_segments(key: &str) -> Vec<String> {
    let mut segments = vec![String::new()];
    let mut quote = None;
    for character in key.trim().chars() {
        match (quote, character) {
            (None, '.') => segments.push(String::new()),
            (None, '"' | '\'') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            _ => {
                if let Some(last) = segments.last_mut()
                    && (quote.is_some() || !character.is_whitespace())
                {
                    last.push(character);
                }
            }
        }
    }
    segments
}

fn unquoted(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

/// The `package` of an inline table such as `{ package = "x", path = "y" }`.
fn inline_package(value: &str) -> Option<&str> {
    let fields = value.strip_prefix('{')?.trim_end_matches('}');
    fields.split(',').find_map(|field| {
        let (key, value) = field.split_once('=')?;
        (key.trim() == "package").then(|| unquoted(value))
    })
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

    #[test]
    fn table_style_and_renamed_dependencies_are_the_crate_they_name() {
        let manifest = r#"
[dependencies]
ae-embed.workspace = true
renamed = { package = "ae-kernel", path = "../../crates/ae-kernel" } # inline
dotted.package = "ae-js-vm"
fragment = { git = "https://example.test/x#main", package = "ae-gc" }

[dependencies.ae-net]
path = "../../crates/ae-net"

[target.'cfg(unix)'.dependencies.other]
path = "../../crates/ae-page"
package = "ae-page"

[dev-dependencies.ae-embed]
path = "../../crates/ae-embed"

[features]
ae-css = []
"#;
        let names: Vec<_> = forbidden_ae_deps(manifest)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(
            names,
            ["ae-kernel", "ae-js-vm", "ae-gc", "ae-net", "ae-page"]
        );
    }
}
