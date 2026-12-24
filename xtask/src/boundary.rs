#![forbid(unsafe_code)]
//! App-boundary architectural check: every app under `apps/*/Cargo.toml` may
//! depend ONLY on `ae-embed` among all `ae-*` engine crates.
//!
//! Spec: Aux Engine SPEC §21 (`HOST-11b`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Audits every `apps/*/Cargo.toml` under `root` and returns a violation list.
///
/// Checks `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, and
/// `[target.*.dependencies]` / `[target.*.dev-dependencies]` /
/// `[target.*.build-dependencies]`, resolving `workspace = true` names through
/// the root workspace's `[workspace.dependencies]` and the app manifest's own.
pub fn audit_app_boundaries(root: &Path) -> Result<Vec<String>, String> {
    let apps_dir = root.join("apps");
    if !apps_dir.exists() {
        return Ok(Vec::new());
    }
    let root_manifest = root.join("Cargo.toml");
    let root_workspace = if root_manifest.is_file() {
        let text = fs::read_to_string(&root_manifest)
            .map_err(|err| format!("read {}: {err}", root_manifest.display()))?;
        workspace_packages(&parse_manifest(&text).1)
    } else {
        BTreeMap::new()
    };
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
        for (line_no, dep) in forbidden_ae_deps_with(&text, &root_workspace) {
            violations.push(format!(
                "apps/{app_name}/Cargo.toml:{line_no}: forbidden engine dependency '{dep}' (apps may depend only on 'ae-embed')"
            ));
        }
    }
    Ok(violations)
}

#[derive(Debug)]
struct Dep {
    line: usize,
    key: String,
    package: Option<String>,
    workspace: bool,
}

/// Which dependency table a key path belongs to, with the remaining path
/// segments that name the dependency and its fields.
fn dependency_path(segments: &[String]) -> Option<(bool, &[String])> {
    let is_dependency_table = |segment: &String| {
        matches!(
            segment.as_str(),
            "dependencies" | "dev-dependencies" | "build-dependencies"
        )
    };
    match segments.first()?.as_str() {
        "dependencies" | "dev-dependencies" | "build-dependencies" => Some((false, &segments[1..])),
        "workspace" if segments.get(1).is_some_and(|s| s == "dependencies") => {
            Some((true, &segments[2..]))
        }
        "target" if segments.len() >= 3 && is_dependency_table(&segments[2]) => {
            Some((false, &segments[3..]))
        }
        _ => None,
    }
}

fn dependency_entry<'a>(entries: &'a mut Vec<Dep>, key: &str, line: usize) -> &'a mut Dep {
    if let Some(at) = entries.iter().position(|entry| entry.key == key) {
        return &mut entries[at];
    }
    let index = entries.len();
    entries.push(Dep {
        line,
        key: key.to_owned(),
        package: None,
        workspace: false,
    });
    &mut entries[index]
}

/// Dependency entries and whether the manifest declares a workspace of its own.
fn parse_manifest(manifest: &str) -> (Vec<Dep>, Vec<Dep>, bool) {
    let mut table: Vec<String> = Vec::new();
    let mut deps = Vec::new();
    let mut workspace_deps = Vec::new();
    let mut owns_workspace = false;
    for (idx, raw_line) in manifest.lines().enumerate() {
        let line_no = idx + 1;
        let line = without_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            table = key_segments(header.trim());
            if table.first().is_some_and(|first| first == "workspace") {
                owns_workspace = true;
            }
            if let Some((workspace, rest)) = dependency_path(&table)
                && rest.len() == 1
            {
                let entries = if workspace {
                    &mut workspace_deps
                } else {
                    &mut deps
                };
                let _ = dependency_entry(entries, &rest[0], line_no);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let mut path = table.clone();
        path.extend(key_segments(key));
        if path.first().is_some_and(|first| first == "workspace") {
            owns_workspace = true;
        }
        record_dependency_value(&mut deps, &mut workspace_deps, &path, value, line_no, 0);
    }
    (deps, workspace_deps, owns_workspace)
}

const MAX_INLINE_DEPTH: usize = 32;

/// Records dependency entries or tables nested under `path` in an inline value.
fn record_dependency_value(
    deps: &mut Vec<Dep>,
    workspace_deps: &mut Vec<Dep>,
    path: &[String],
    value: &str,
    line_no: usize,
    depth: usize,
) {
    if depth > MAX_INLINE_DEPTH {
        return;
    }
    if let Some((workspace, rest)) = dependency_path(path) {
        let entries = if workspace { workspace_deps } else { deps };
        if rest.is_empty() {
            if let Some(fields) = inline_table_fields(value) {
                for (segments, field_value) in fields {
                    let Some(name) = segments.first() else {
                        continue;
                    };
                    let entry = dependency_entry(entries, name, line_no);
                    apply_entry_field(entry, segments.get(1).map(String::as_str), &field_value);
                }
            }
            return;
        }
        let Some(key_name) = rest.first() else {
            return;
        };
        let entry = dependency_entry(entries, key_name, line_no);
        apply_entry_field(entry, rest.get(1).map(String::as_str), value);
        return;
    }
    let Some(fields) = inline_table_fields(value) else {
        return;
    };
    for (segments, field_value) in fields {
        let mut child = path.to_vec();
        child.extend(segments);
        record_dependency_value(
            deps,
            workspace_deps,
            &child,
            &field_value,
            line_no,
            depth + 1,
        );
    }
}

fn apply_entry_field(entry: &mut Dep, field: Option<&str>, value: &str) {
    match field {
        None => {
            if let Some(fields) = inline_table_fields(value) {
                for (segments, field_value) in fields {
                    if segments.len() == 1 {
                        apply_entry_field(entry, Some(segments[0].as_str()), &field_value);
                    }
                }
            }
        }
        Some("package") => entry.package = Some(unquoted(value).to_owned()),
        Some("workspace") => entry.workspace = unquoted(value) == "true",
        Some(_) => {}
    }
}

fn workspace_packages(workspace_deps: &[Dep]) -> BTreeMap<String, String> {
    workspace_deps
        .iter()
        .map(|dep| {
            let package = dep.package.clone().unwrap_or_else(|| dep.key.clone());
            (dep.key.clone(), package)
        })
        .collect()
}

/// Parses dependency tables and returns `(1-based line, crate_name)` for every
/// `ae-*` crate other than `ae-embed`, however the manifest spells it.
#[cfg(test)]
fn forbidden_ae_deps(manifest: &str) -> Vec<(usize, String)> {
    forbidden_ae_deps_with(manifest, &BTreeMap::new())
}

fn forbidden_ae_deps_with(
    manifest: &str,
    root_workspace: &BTreeMap<String, String>,
) -> Vec<(usize, String)> {
    let (deps, app_workspace_deps, owns_workspace) = parse_manifest(manifest);
    let aliases = if owns_workspace {
        workspace_packages(&app_workspace_deps)
    } else {
        root_workspace.clone()
    };
    let mut found: Vec<(usize, String)> = deps
        .into_iter()
        .map(|dep| {
            let name = dep
                .package
                .or_else(|| {
                    dep.workspace
                        .then(|| aliases.get(&dep.key).cloned())
                        .flatten()
                })
                .unwrap_or_else(|| dep.key.clone());
            (dep.line, name)
        })
        .collect();
    let mut seen = BTreeSet::new();
    found.retain(|(_, name)| {
        name.starts_with("ae-") && name != "ae-embed" && seen.insert(name.clone())
    });
    found
}

/// `line` up to the comment that ends it, if one does.
fn without_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (at, character) in line.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if open == '"' && character == '\\' {
                escaped = true;
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '#' => return &line[..at],
            '"' | '\'' => quote = Some(character),
            _ => {}
        }
    }
    line
}

/// The parts of a dotted key, without the quotes around any of them.
fn key_segments(key: &str) -> Vec<String> {
    let mut segments = vec![String::new()];
    let mut quote = None;
    let mut escaped = false;
    for character in key.trim().chars() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
                if let Some(last) = segments.last_mut() {
                    last.push(character);
                }
                continue;
            }
            if open == '"' && character == '\\' {
                escaped = true;
                if let Some(last) = segments.last_mut() {
                    last.push(character);
                }
                continue;
            }
            if character == open {
                quote = None;
                continue;
            }
            if let Some(last) = segments.last_mut() {
                last.push(character);
            }
            continue;
        }
        match character {
            '.' => segments.push(String::new()),
            '"' | '\'' => quote = Some(character),
            _ if !character.is_whitespace() => {
                if let Some(last) = segments.last_mut() {
                    last.push(character);
                }
            }
            _ => {}
        }
    }
    segments
}

fn unquoted(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

/// Splits `input` at top-level `delimiter` characters, respecting quoted
/// strings and nested inline tables/arrays.
fn split_top_level(input: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0_usize;
    let mut depth = 0_usize;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in input.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if open == '"' && character == '\\' {
                escaped = true;
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '{' | '[' | '(' => depth = depth.saturating_add(1),
            '}' | ']' | ')' => depth = depth.saturating_sub(1),
            _ if character == delimiter && depth == 0 => {
                parts.push(&input[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

/// Fields of an inline table such as `{ package = "x", path = "y" }` as
/// `(key segments, raw value)` pairs.
fn inline_table_fields(value: &str) -> Option<Vec<(Vec<String>, String)>> {
    let trimmed = value.trim();
    let inner = trimmed.strip_prefix('{')?.strip_suffix('}')?;
    let mut fields = Vec::new();
    for field in split_top_level(inner, ',') {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        let (key, value) = field.split_once('=')?;
        let segments = key_segments(key.trim());
        if segments.is_empty() {
            return None;
        }
        fields.push((segments, value.trim().to_owned()));
    }
    Some(fields)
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

    #[test]
    fn inline_dependency_tables_and_entries_are_audited() {
        let direct = r#"
dependencies = { engine = { package = "ae-kernel", path = "../../crates/ae-kernel" }, embed = { package = "ae-embed" } }
"#;
        let names: Vec<_> = forbidden_ae_deps(direct)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel"]);

        let root = r#"
[workspace]
dependencies = {  kernel = { package = "ae-kernel", path = "crates/ae-kernel" }, embed = { package = "ae-embed" } }
"#;
        let root_workspace = workspace_packages(&parse_manifest(root).1);
        let app = r"
[dependencies]
kernel = { workspace = true }
embed = { workspace = true }
";
        let names: Vec<_> = forbidden_ae_deps_with(app, &root_workspace)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel"]);

        let app_inline = r#"
dependencies = { kernel = { workspace = true }, embed = { workspace = true }, ae-net = "0.1" }
"#;
        let names: Vec<_> = forbidden_ae_deps_with(app_inline, &root_workspace)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel", "ae-net"]);

        let allowed = r#"
dependencies = { embed = { package = "ae-embed" }, other = { package = "rune" } }
"#;
        assert_eq!(forbidden_ae_deps(allowed), Vec::<(usize, String)>::new());
    }

    #[test]
    fn inline_workspace_and_target_containers_are_audited() {
        let root = r#"
workspace = { members = ["apps/bad-app"], resolver = "2", dependencies = { engine = { package = "ae-kernel", path = "crates/ae-kernel" }, embed = { package = "ae-embed", path = "crates/ae-embed" } } }
"#;
        let root_workspace = workspace_packages(&parse_manifest(root).1);
        let app = r"
[dependencies]
engine = { workspace = true }
embed = { workspace = true }
";
        let names: Vec<_> = forbidden_ae_deps_with(app, &root_workspace)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel"]);

        let quoted = r#"
workspace = { "dependencies" = { "engine" = { "package" = "ae-kernel" }, embed = { package = "ae-embed" } } }
"#;
        let root_workspace = workspace_packages(&parse_manifest(quoted).1);
        let names: Vec<_> = forbidden_ae_deps_with(app, &root_workspace)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel"]);

        let target = r#"
target = { 'cfg(unix)' = { dependencies = { engine = { package = "ae-kernel", path = "../../crates/ae-kernel" } } } }
"#;
        let names: Vec<_> = forbidden_ae_deps(target)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel"]);

        let nested_target = r#"
target.'cfg(unix)' = { dependencies = { engine = { package = "ae-kernel" } }, dev-dependencies = { net = { package = "ae-net" } } }
"#;
        let names: Vec<_> = forbidden_ae_deps(nested_target)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel", "ae-net"]);

        let allowed = r#"
workspace = { dependencies = { embed = { package = "ae-embed" }, rune = { package = "rune" } } }
target = { 'cfg(unix)' = { dependencies = { other = { package = "rune" } } } }
"#;
        assert_eq!(forbidden_ae_deps(allowed), Vec::<(usize, String)>::new());

        for broken in [
            "workspace = {",
            "workspace = { dependencies = {",
            "target = { 'cfg(unix)' = {",
            "workspace = { dependencies = { engine = { package = \"ae-kernel\" } }",
            "package = \"escaped \\\" quote = {",
            "workspace = { \"dependencies\" = { \"engine\" = { \"package\" = nil } } }",
        ] {
            let _ = forbidden_ae_deps(broken);
        }
    }

    #[test]
    fn audit_catches_inline_workspace_and_target_containers() -> Result<(), String> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let temp = std::env::temp_dir().join(format!("xtask-boundary-containers-{unique}"));
        let app = temp.join("apps/bad-app");
        fs::create_dir_all(&app).map_err(|err| err.to_string())?;
        fs::write(
            temp.join("Cargo.toml"),
            "workspace = { members = [\"apps/bad-app\"], resolver = \"2\", dependencies = { engine = { package = \"ae-kernel\", path = \"crates/ae-kernel\" }, embed = { package = \"ae-embed\", path = \"crates/ae-embed\" } } }\n",
        )
        .map_err(|err| err.to_string())?;
        fs::write(
            app.join("Cargo.toml"),
            "target = { 'cfg(unix)' = { dependencies = { net = { package = \"ae-net\", path = \"../../crates/ae-net\" } } } }\n\
             [package]\nname = \"bad\"\n\
             [dependencies]\nengine = { workspace = true }\nembed = { workspace = true }\n",
        )
        .map_err(|err| err.to_string())?;
        let violations = audit_app_boundaries(&temp)?;
        let _ = fs::remove_dir_all(&temp);
        assert_eq!(violations.len(), 2, "violations: {violations:?}");
        assert!(
            violations.iter().any(|line| line.contains("ae-kernel")),
            "{violations:?}"
        );
        assert!(
            violations.iter().any(|line| line.contains("ae-net")),
            "{violations:?}"
        );
        Ok(())
    }

    #[test]
    fn audit_resolves_inline_root_workspace_dependencies() -> Result<(), String> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let temp = std::env::temp_dir().join(format!("xtask-boundary-inline-{unique}"));
        let app = temp.join("apps/bad-app");
        fs::create_dir_all(&app).map_err(|err| err.to_string())?;
        fs::write(
            temp.join("Cargo.toml"),
            "[workspace]\nmembers = [\"apps/bad-app\"]\ndependencies = { engine = { package = \"ae-kernel\", path = \"crates/ae-kernel\" } }\n",
        )
        .map_err(|err| err.to_string())?;
        fs::write(
            app.join("Cargo.toml"),
            "dependencies = { engine = { workspace = true } }\n[package]\nname = \"bad\"\n",
        )
        .map_err(|err| err.to_string())?;
        let violations = audit_app_boundaries(&temp)?;
        let _ = fs::remove_dir_all(&temp);
        assert_eq!(violations.len(), 1, "violations: {violations:?}");
        assert!(violations[0].contains("ae-kernel"), "{violations:?}");
        Ok(())
    }

    #[test]
    fn app_resolves_workspace_renames_from_the_root_manifest() -> Result<(), String> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let temp = std::env::temp_dir().join(format!("xtask-boundary-root-{unique}"));
        let app = temp.join("apps/bad-app");
        fs::create_dir_all(&app).map_err(|err| err.to_string())?;
        fs::write(
            temp.join("Cargo.toml"),
            "[workspace]\nmembers = [\"apps/bad-app\"]\n[workspace.dependencies]\nengine = { package = \"ae-kernel\", path = \"crates/ae-kernel\" }\nembed = { package = \"ae-embed\", path = \"crates/ae-embed\" }\n",
        )
        .map_err(|err| err.to_string())?;
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"bad\"\n[dependencies]\nengine = { workspace = true }\nembed = { workspace = true }\n",
        )
        .map_err(|err| err.to_string())?;
        let violations = audit_app_boundaries(&temp)?;
        let _ = fs::remove_dir_all(&temp);
        assert_eq!(violations.len(), 1, "violations: {violations:?}");
        assert!(violations[0].contains("ae-kernel"), "{violations:?}");
        Ok(())
    }

    #[test]
    fn dotted_root_keys_and_workspace_renames_are_the_crate_they_name() {
        let dotted = r#"
dependencies.ae-kernel = { path = "../../crates/ae-kernel" }
dependencies.renamed.package = "ae-js-vm"
dev-dependencies.ae-embed = { path = "../../crates/ae-embed" }
"#;
        let names: Vec<_> = forbidden_ae_deps(dotted)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel", "ae-js-vm"]);

        let workspace = r#"
[workspace.dependencies]
kernel = { package = "ae-kernel", path = "../../crates/ae-kernel" }
net.package = "ae-net"
embed = { package = "ae-embed", path = "../../crates/ae-embed" }

[dependencies]
kernel = { workspace = true }
net.workspace = true
embed = { workspace = true }
"#;
        let names: Vec<_> = forbidden_ae_deps(workspace)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["ae-kernel", "ae-net"]);
    }
}
