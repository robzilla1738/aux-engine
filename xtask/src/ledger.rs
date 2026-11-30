use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Parsed budget entry from `security/unsafe-ledger.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LedgerBudget {
    pub(crate) tier: u8,
    pub(crate) max_unsafe_blocks: usize,
}

/// Summary row for a workspace crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrateAudit {
    pub(crate) name: String,
    pub(crate) tier: u8,
    pub(crate) actual_unsafe: usize,
    pub(crate) max_unsafe: usize,
}

/// Full result of auditing the workspace against `security/unsafe-ledger.toml` and anti-slop rules.
#[derive(Debug, Default)]
pub(crate) struct AuditReport {
    pub(crate) crates: Vec<CrateAudit>,
    pub(crate) violations: Vec<String>,
}

pub(crate) fn audit_workspace(root: &Path) -> Result<AuditReport, String> {
    let ledger_path = root.join("security/unsafe-ledger.toml");
    let ledger_src = fs::read_to_string(&ledger_path)
        .map_err(|err| format!("failed to read {}: {err}", ledger_path.display()))?;
    let budgets = parse_ledger(&ledger_src)?;

    let mut report = AuditReport::default();
    let crates_dir = root.join("crates");
    let mut crate_dirs = collect_immediate_dirs(&crates_dir)?;
    crate_dirs.sort();

    for dir in crate_dirs {
        let Some(name) = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let (tier, max_unsafe) = budgets
            .get(&name)
            .map_or((0, 0), |entry| (entry.tier, entry.max_unsafe_blocks));

        if tier == 0 {
            check_tier0_crate_root(&dir, &name, &mut report.violations)?;
        }
        check_module_reachability(&dir, &name, &mut report.violations)?;

        let rs_files = collect_rust_files(&dir.join("src"))?;
        let mut actual_unsafe = 0;
        for file in rs_files {
            let source = fs::read_to_string(&file)
                .map_err(|err| format!("failed to read {}: {err}", file.display()))?;
            let scan = scan_rust_source(&source);
            actual_unsafe += scan.unsafe_lines.len();

            for line in scan.slop_hits {
                report.violations.push(format!(
                    "{}:{}: banned anti-slop macro (`todo!`, `unimplemented!`, or `dbg!`)",
                    file.display(),
                    line
                ));
            }

            if tier == 0 {
                for line in scan.allow_unsafe_lines {
                    report.violations.push(format!(
                        "{}:{}: Tier 0 crate '{}' must not allow unsafe_code",
                        file.display(),
                        line,
                        name
                    ));
                }
            } else {
                for line in scan.unsafe_lines {
                    if !has_nearby_safety_comment(&source, line) {
                        report.violations.push(format!(
                            "{}:{}: `unsafe` in Tier {} crate '{}' missing preceding `// SAFETY:` comment",
                            file.display(),
                            line,
                            tier,
                            name
                        ));
                    }
                }
            }
        }

        if actual_unsafe > max_unsafe {
            report.violations.push(format!(
                "crate '{name}' has {actual_unsafe} unsafe occurrence(s), exceeding ledger budget {max_unsafe}"
            ));
        }

        report.crates.push(CrateAudit {
            name,
            tier,
            actual_unsafe,
            max_unsafe,
        });
    }

    // Also audit `xtask/src` for banned slop macros and Tier 0 safety.
    for file in collect_rust_files(&root.join("xtask/src"))? {
        let source = fs::read_to_string(&file)
            .map_err(|err| format!("failed to read {}: {err}", file.display()))?;
        let scan = scan_rust_source(&source);
        for line in scan.slop_hits {
            report.violations.push(format!(
                "{}:{}: banned anti-slop macro in xtask",
                file.display(),
                line
            ));
        }
        for line in scan.unsafe_lines {
            report.violations.push(format!(
                "{}:{}: unexpected unsafe in Tier 0 xtask",
                file.display(),
                line
            ));
        }
    }

    Ok(report)
}

fn check_tier0_crate_root(
    crate_dir: &Path,
    name: &str,
    violations: &mut Vec<String>,
) -> Result<(), String> {
    let lib_rs = crate_dir.join("src/lib.rs");
    let main_rs = crate_dir.join("src/main.rs");
    let root_file = if lib_rs.is_file() {
        lib_rs
    } else if main_rs.is_file() {
        main_rs
    } else {
        violations.push(format!(
            "crate '{name}' has neither src/lib.rs nor src/main.rs"
        ));
        return Ok(());
    };

    let content = fs::read_to_string(&root_file)
        .map_err(|err| format!("failed to read {}: {err}", root_file.display()))?;
    if !content.contains("#![forbid(unsafe_code)]") {
        violations.push(format!(
            "{}: Tier 0 crate '{}' must declare `#![forbid(unsafe_code)]`",
            root_file.display(),
            name
        ));
    }
    Ok(())
}

fn check_module_reachability(
    crate_dir: &Path,
    name: &str,
    violations: &mut Vec<String>,
) -> Result<(), String> {
    let src_dir = crate_dir.join("src");
    let all_files = collect_rust_files(&src_dir)?;
    if all_files.is_empty() {
        return Ok(());
    }

    let mut roots = Vec::new();
    for root in [src_dir.join("lib.rs"), src_dir.join("main.rs")] {
        if root.is_file() {
            roots.push(root);
        }
    }
    roots.extend(collect_bin_roots(&src_dir)?);

    if roots.is_empty() {
        violations.push(format!(
            "crate '{name}' has Rust sources but no src/lib.rs, src/main.rs, or src/bin target root"
        ));
        return Ok(());
    }

    let mut reachable = BTreeSet::new();
    let mut pending = roots;
    while let Some(file) = pending.pop() {
        if !reachable.insert(file.clone()) {
            continue;
        }
        let source = fs::read_to_string(&file)
            .map_err(|err| format!("failed to read {}: {err}", file.display()))?;
        let stripped = strip_comments_and_strings(&source);
        for module in module_declarations(&stripped) {
            let candidates = module_file_candidates(&file, &module);
            let existing: Vec<PathBuf> = candidates
                .into_iter()
                .filter(|candidate| candidate.is_file())
                .collect();
            if existing.is_empty() {
                violations.push(format!(
                    "{}: declares module '{module}' but no corresponding source file exists",
                    file.display()
                ));
                continue;
            }
            if existing.len() > 1 {
                violations.push(format!(
                    "{}: module '{module}' is ambiguous because both file and directory forms exist",
                    file.display()
                ));
            }
            for candidate in existing {
                if !reachable.contains(&candidate) {
                    pending.push(candidate);
                }
            }
        }
    }

    for file in all_files {
        if !reachable.contains(&file) {
            violations.push(format!(
                "{}: source file in crate '{name}' is unreachable from any crate target root",
                file.display()
            ));
        }
    }
    Ok(())
}

fn collect_bin_roots(src_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let bin_dir = src_dir.join("bin");
    let mut roots = Vec::new();
    if !bin_dir.is_dir() {
        return Ok(roots);
    }

    let entries = fs::read_dir(&bin_dir)
        .map_err(|err| format!("failed to list {}: {err}", bin_dir.display()))?;
    for entry in entries {
        let path = entry
            .map_err(|err| format!("dir entry error: {err}"))?
            .path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            roots.push(path);
            continue;
        }
        if path.is_dir() {
            let main = path.join("main.rs");
            if main.is_file() {
                roots.push(main);
            }
        }
    }
    Ok(roots)
}

fn module_declarations(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut modules = Vec::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] != b"mod"
            || (i > 0 && is_ident_byte(bytes[i - 1]))
            || (i + 3 < bytes.len() && is_ident_byte(bytes[i + 3]))
        {
            i += 1;
            continue;
        }

        let mut cursor = i + 3;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) == Some(&b'r') && bytes.get(cursor + 1) == Some(&b'#') {
            cursor += 2;
        }
        let ident_start = cursor;
        while cursor < bytes.len() && is_ident_byte(bytes[cursor]) {
            cursor += 1;
        }
        if cursor == ident_start {
            i += 1;
            continue;
        }
        let ident_end = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) == Some(&b';') {
            modules.push(source[ident_start..ident_end].to_owned());
        }
        i = cursor;
    }
    modules
}

fn module_file_candidates(parent_file: &Path, module: &str) -> Vec<PathBuf> {
    let Some(parent_dir) = parent_file.parent() else {
        return Vec::new();
    };
    let file_name = parent_file.file_name().and_then(|name| name.to_str());
    let base_dir = match file_name {
        Some("lib.rs" | "main.rs" | "mod.rs") => parent_dir.to_path_buf(),
        _ => parent_file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map_or_else(|| parent_dir.to_path_buf(), |stem| parent_dir.join(stem)),
    };
    vec![
        base_dir.join(format!("{module}.rs")),
        base_dir.join(module).join("mod.rs"),
    ]
}

fn parse_ledger(src: &str) -> Result<BTreeMap<String, LedgerBudget>, String> {
    let mut result = BTreeMap::new();
    let mut current_name: Option<String> = None;
    let mut current_tier: Option<u8> = None;
    let mut current_max: Option<usize> = None;

    let flush = |name: &mut Option<String>,
                 tier: &mut Option<u8>,
                 max: &mut Option<usize>,
                 map: &mut BTreeMap<String, LedgerBudget>|
     -> Result<(), String> {
        if let Some(crate_name) = name.take() {
            let t = tier
                .take()
                .ok_or_else(|| format!("ledger entry '{crate_name}' missing `tier`"))?;
            let m = max.take().ok_or_else(|| {
                format!("ledger entry '{crate_name}' missing `max_unsafe_blocks`")
            })?;
            if t != 1 && t != 2 {
                return Err(format!(
                    "ledger entry '{crate_name}' has invalid tier {t} (only Tier 1 or 2 permitted)"
                ));
            }
            map.insert(
                crate_name,
                LedgerBudget {
                    tier: t,
                    max_unsafe_blocks: m,
                },
            );
        }
        Ok(())
    };

    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[crate]]" {
            flush(
                &mut current_name,
                &mut current_tier,
                &mut current_max,
                &mut result,
            )?;
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            match key {
                "name" => {
                    current_name = Some(val.trim_matches('"').to_owned());
                }
                "tier" => {
                    current_tier = Some(
                        val.parse::<u8>()
                            .map_err(|err| format!("invalid tier '{val}': {err}"))?,
                    );
                }
                "max_unsafe_blocks" => {
                    current_max = Some(
                        val.parse::<usize>()
                            .map_err(|err| format!("invalid max_unsafe_blocks '{val}': {err}"))?,
                    );
                }
                _ => {}
            }
        }
    }
    flush(
        &mut current_name,
        &mut current_tier,
        &mut current_max,
        &mut result,
    )?;
    Ok(result)
}

fn collect_immediate_dirs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut dirs = Vec::new();
    let entries =
        fs::read_dir(dir).map_err(|err| format!("failed to list {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("dir entry error: {err}"))?;
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    Ok(dirs)
}

fn collect_rust_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return Ok(files);
    }
    let entries =
        fs::read_dir(dir).map_err(|err| format!("failed to list {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("dir entry error: {err}"))?;
        let path = entry.path();
        if path.is_dir() {
            files.extend(collect_rust_files(&path)?);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[derive(Debug, Default)]
struct SourceScan {
    unsafe_lines: Vec<usize>,
    allow_unsafe_lines: Vec<usize>,
    slop_hits: Vec<usize>,
}

/// Scans Rust source while stripping line/block comments and string literals so comments
/// and diagnostic strings do not trigger false positives.
fn scan_rust_source(source: &str) -> SourceScan {
    let stripped = strip_comments_and_strings(source);
    let mut scan = SourceScan::default();

    for (idx, line) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("allow(unsafe_code)") {
            scan.allow_unsafe_lines.push(line_no);
        }
        if contains_keyword_unsafe(line) {
            scan.unsafe_lines.push(line_no);
        }
        if contains_slop_macro(line) {
            scan.slop_hits.push(line_no);
        }
    }
    scan
}

fn contains_keyword_unsafe(line: &str) -> bool {
    // Match standalone `unsafe` keyword (ignoring `unsafe_code` lint identifier).
    let bytes = line.as_bytes();
    let needle = b"unsafe";
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after_idx = i + needle.len();
            let after_ok = after_idx == bytes.len() || !is_ident_byte(bytes[after_idx]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_slop_macro(line: &str) -> bool {
    const BANNED: [&str; 3] = ["todo!", "unimplemented!", "dbg!"];
    BANNED.iter().any(|needle| {
        let bytes = line.as_bytes();
        let nb = needle.as_bytes();
        let mut i = 0;
        while i + nb.len() <= bytes.len() {
            if &bytes[i..i + nb.len()] == nb && (i == 0 || !is_ident_byte(bytes[i - 1])) {
                return true;
            }
            i += 1;
        }
        false
    })
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_nearby_safety_comment(source: &str, line_no: usize) -> bool {
    let lines: Vec<&str> = source.lines().collect();
    let start = line_no.saturating_sub(12);
    let end = line_no.min(lines.len());
    lines[start..end]
        .iter()
        .any(|line| line.contains("// SAFETY:"))
}

fn strip_comments_and_strings(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut block_depth: usize = 0;

    while i < bytes.len() {
        if block_depth > 0 {
            if bytes[i] == b'\n' {
                out.push('\n');
                i += 1;
            } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        // Line comment
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comment
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }

        // Char / byte literal (skip `'...'` while not consuming lifetime tokens like `'a`)
        if bytes[i] == b'\''
            && let Some(next_i) = skip_char_literal(bytes, i)
        {
            out.push(' ');
            i = next_i;
            continue;
        }

        // Raw string literal: r"...", r#"..."#, br"...", br#"..."#
        if bytes[i] == b'r'
            && (i == 0 || !is_ident_byte(bytes[i - 1]) || bytes[i - 1] == b'b')
            && let Some(next_i) = skip_raw_string(bytes, i, &mut out)
        {
            i = next_i;
            continue;
        }

        // Regular string literal
        if bytes[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i + 1] == b'\n' {
                        out.push('\n');
                    }
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }

        out.push(bytes[i] as char);
        i += 1;
    }

    out
}

fn skip_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if start + 2 >= bytes.len() {
        return None;
    }
    if bytes[start + 1] == b'\\' {
        // Escaped char literal like `'\''`, `'\n'`, `'\x7f'`, `'\u{...}'`
        let mut j = start + 3;
        while j < bytes.len() && bytes[j] != b'\'' && bytes[j] != b'\n' {
            j += 1;
        }
        return (j < bytes.len() && bytes[j] == b'\'').then_some(j + 1);
    }
    // Single-character literal like `'"'` or `'a'` (must close immediately with `'`)
    if bytes[start + 1] != b'\n' && bytes[start + 2] == b'\'' {
        return Some(start + 3);
    }
    None
}

fn skip_raw_string(bytes: &[u8], start: usize, out: &mut String) -> Option<usize> {
    let mut j = start + 1;
    let mut hashes = 0;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'"' {
        return None;
    }
    j += 1;
    out.push(' ');
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            out.push('\n');
            j += 1;
            continue;
        }
        if bytes[j] == b'"' {
            let mut matched = 0;
            while matched < hashes
                && j + 1 + matched < bytes.len()
                && bytes[j + 1 + matched] == b'#'
            {
                matched += 1;
            }
            if matched == hashes {
                return Some(j + 1 + hashes);
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanner_ignores_comments_and_strings_but_flags_real_code() {
        let src = r#"
            // unsafe { todo!() }
            const QUOTE: u8 = b'"';
            const MSG: &str = "unsafe todo!() dbg!()";
            fn real<'a>(s: &'a str) -> &'a str {
                // SAFETY: test justification
                unsafe { let _ = QUOTE; }
                s
            }
            fn sloppy() {
                todo!();
            }
        "#;

        let scan = scan_rust_source(src);
        assert_eq!(scan.unsafe_lines.len(), 1);
        assert!(has_nearby_safety_comment(src, scan.unsafe_lines[0]));
        assert_eq!(scan.slop_hits.len(), 1);
    }

    #[test]
    fn ledger_parser_reads_tier_and_budget() -> Result<(), String> {
        let toml = r#"
            schema_version = 1
            [[crate]]
            name = "ae-ipc"
            tier = 1
            max_unsafe_blocks = 1
        "#;
        let parsed = parse_ledger(toml)?;
        assert_eq!(
            parsed.get("ae-ipc"),
            Some(&LedgerBudget {
                tier: 1,
                max_unsafe_blocks: 1,
            })
        );
        Ok(())
    }

    #[test]
    fn module_declarations_find_file_modules_not_inline_modules() {
        let source = r"
            pub mod foo;
            pub(crate) mod bar;
            mod tests {
                fn nested() {}
            }
            mod r#raw;
        ";
        assert_eq!(module_declarations(source), ["foo", "bar", "raw"]);
    }

    #[test]
    fn module_reachability_flags_orphaned_source_files() -> Result<(), String> {
        let root = temp_fixture_root("orphaned-sources")?;
        let crate_dir = root.join("crate");
        write_fixture(&crate_dir.join("src/lib.rs"), "pub mod used;\n")?;
        write_fixture(&crate_dir.join("src/used.rs"), "pub mod nested;\n")?;
        write_fixture(
            &crate_dir.join("src/used/nested.rs"),
            "pub fn present() {}\n",
        )?;
        write_fixture(&crate_dir.join("src/orphan.rs"), "pub fn orphan() {}\n")?;

        let mut violations = Vec::new();
        let result = check_module_reachability(&crate_dir, "fixture", &mut violations);
        let _ = fs::remove_dir_all(&root);
        result?;

        assert!(
            violations
                .iter()
                .any(|violation| violation.contains("src/orphan.rs"))
        );
        assert!(
            violations
                .iter()
                .all(|violation| !violation.contains("src/used/nested.rs"))
        );
        Ok(())
    }

    #[test]
    fn module_reachability_flags_sources_below_empty_crate_root() -> Result<(), String> {
        let root = temp_fixture_root("empty-root")?;
        let crate_dir = root.join("crate");
        write_fixture(&crate_dir.join("src/lib.rs"), "#![forbid(unsafe_code)]\n")?;
        write_fixture(
            &crate_dir.join("src/implementation.rs"),
            "pub fn hidden() {}\n",
        )?;

        let mut violations = Vec::new();
        let result = check_module_reachability(&crate_dir, "fixture", &mut violations);
        let _ = fs::remove_dir_all(&root);
        result?;

        assert!(
            violations
                .iter()
                .any(|violation| violation.contains("src/implementation.rs"))
        );
        Ok(())
    }

    fn temp_fixture_root(name: &str) -> Result<PathBuf, String> {
        let root = std::env::temp_dir().join(format!("aux-xtask-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).map_err(|err| format!("failed to clean fixture: {err}"))?;
        }
        fs::create_dir_all(&root).map_err(|err| format!("failed to create fixture: {err}"))?;
        Ok(root)
    }

    fn write_fixture(path: &Path, contents: &str) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("failed to create fixture: {err}"))?;
        }
        fs::write(path, contents).map_err(|err| format!("failed to write fixture: {err}"))
    }
}
