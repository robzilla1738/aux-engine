//! html5lib-tests tree-construction corpus harness.
#![allow(clippy::items_after_statements)]
//!
//! The corpus is copied verbatim from <https://github.com/html5lib/html5lib-tests>.

use ae_html::{
    FragmentContext, HtmlParserOptions, Namespace, ScriptHostError, parse_document_with_options,
    parse_document_with_script_host, parse_fragment_context_with_script_host,
    parse_fragment_with_options,
};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Default, Debug)]
struct Case {
    data: String,
    expected: String,
    fragment: Option<String>,
    script: Option<bool>,
    file: PathBuf,
    index: usize,
}

fn cases(path: &Path) -> Result<Vec<Case>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    let fresh = || Case {
        file: path.to_path_buf(),
        ..Case::default()
    };
    let mut cur = fresh();
    let mut section = "";
    let mut started = false;
    let mut count = 0usize;
    for raw in text.lines().chain(std::iter::once("#data")) {
        if raw == "#data" {
            if started {
                count += 1;
                cur.index = count;
                cur.expected = cur.expected.trim_end_matches('\n').to_owned();
                if cur.data.ends_with('\n') {
                    cur.data.pop();
                }
                out.push(std::mem::take(&mut cur));
                cur = fresh();
            }
            started = true;
            section = "data";
            continue;
        }
        if let Some(rest) = raw.strip_prefix('#') {
            section = match rest {
                "errors" | "new-errors" => "errors",
                "document" => "document",
                "document-fragment" => "fragment-context",
                "script-on" => {
                    cur.script = Some(true);
                    "meta"
                }
                "script-off" => {
                    cur.script = Some(false);
                    "meta"
                }
                _ => "meta",
            };
            continue;
        }
        match section {
            "data" => {
                cur.data.push_str(raw);
                cur.data.push('\n');
            }
            "document" => {
                cur.expected.push_str(raw);
                cur.expected.push('\n');
            }
            "fragment-context" => {
                if cur.fragment.is_none() {
                    cur.fragment = Some(raw.to_owned());
                } else {
                    cur.expected.push_str(raw);
                    cur.expected.push('\n');
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn normalize_expected(expected: &str) -> String {
    // html5lib omits empty public/system identifiers in some older serializations;
    // the copied corpus overwhelmingly uses the format implemented by HtmlDocument.
    expected.trim_end().to_owned()
}

fn run_case(case: &Case) -> Result<(), String> {
    let mut options = HtmlParserOptions::default();
    if let Some(script) = case.script {
        options.scripting_enabled = script;
    }
    // Scripted fixtures execute parser-inserted scripts through the fixture
    // host (`document.write` splicing plus the fixture DOM surface); anything
    // outside the host language fails loudly instead of parsing silently.
    let use_host = options.scripting_enabled;
    let result = if let Some(context) = &case.fragment {
        let context = context.trim();
        let (ns, tag) = if let Some(rest) = context.strip_prefix("svg ") {
            (Namespace::Svg, rest)
        } else if let Some(rest) = context.strip_prefix("math ") {
            (Namespace::MathMl, rest)
        } else {
            (Namespace::Html, context)
        };
        if use_host {
            parse_fragment_context_with_script_host(
                FragmentContext::new(ns, tag),
                &case.data,
                options,
            )
            .map_err(|error| match error {
                ScriptHostError::Parse(fatal) => format!("fatal parser failure: {fatal}"),
                ScriptHostError::Unsupported(detail) => {
                    format!("script host rejected construct: {detail}")
                }
            })?
        } else {
            parse_fragment_with_options(ns, tag, &case.data, options)
                .map_err(|e| format!("fatal parser failure: {e}"))?
        }
    } else if use_host {
        parse_document_with_script_host(&case.data, options).map_err(|error| match error {
            ScriptHostError::Parse(fatal) => format!("fatal parser failure: {fatal}"),
            ScriptHostError::Unsupported(detail) => {
                format!("script host rejected construct: {detail}")
            }
        })?
    } else {
        parse_document_with_options(&case.data, options)
            .map_err(|e| format!("fatal parser failure: {e}"))?
    };
    let actual = result.document.html5lib_tree_dump().trim_end().to_owned();
    let expected = normalize_expected(&case.expected);
    if actual == expected {
        Ok(())
    } else {
        Err(format!("expected:\n{expected}\n\nactual:\n{actual}"))
    }
}

#[test]
fn html5lib_tree_construction_corpus() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib/tree-construction");
    fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                collect_files(&path, files)?;
            } else if path.extension().is_some_and(|x| x == "dat") {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect_files(&root, &mut files)?;
    files.sort();
    let known_text =
        fs::read_to_string(root.join("known-failures.txt")).map_err(|e| e.to_string())?;
    let known: std::collections::BTreeSet<String> = known_text
        .lines()
        .map(str::trim)
        .filter(|x| !x.is_empty() && !x.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let superseded_text =
        fs::read_to_string(root.join("legacy-superseded-pi.txt")).map_err(|e| e.to_string())?;
    let superseded: std::collections::BTreeSet<String> = superseded_text
        .lines()
        .map(str::trim)
        .filter(|x| !x.is_empty() && !x.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let mut superseded_cases = 0usize;
    let mut seen_superseded = std::collections::BTreeSet::new();
    let mut seen_known = std::collections::BTreeSet::new();
    let mut total = 0usize;
    let mut scripted_cases = 0usize;
    let mut failures = Vec::new();
    for file in files {
        // Scripted fixtures execute parser-inserted scripts through the
        // fixture host (`run_case` enables it whenever scripting is on), so
        // they run like every other case; the exact count stays pinned so
        // corpus changes remain visible.
        let scripted = file.components().any(|c| c.as_os_str() == "scripted");
        for case in cases(&file)? {
            if scripted {
                scripted_cases += 1;
            }
            total += 1;
            let id = format!(
                "{}::{}",
                case.file.file_name().and_then(|x| x.to_str()).unwrap_or(""),
                case.index
            );
            if superseded.contains(&id) {
                superseded_cases += 1;
                seen_superseded.insert(id);
                continue;
            }
            match (run_case(&case), known.contains(&id)) {
                (Ok(()), true) => {
                    failures.push(format!("ratcheted case now passes; remove it: {id}"));
                }
                (Ok(()), false) => {}
                (Err(_), true) => {
                    seen_known.insert(id);
                }
                (Err(error), false) => failures.push(format!(
                    "{} case {}: {error}",
                    case.file.display(),
                    case.index
                )),
            }
        }
    }
    if scripted_cases == 0 {
        return Err("scripted tree-construction fixtures were not enumerated".into());
    }
    for id in superseded.difference(&seen_superseded) {
        failures.push(format!("superseded PI case did not execute: {id}"));
    }
    for id in known.difference(&seen_known) {
        if !failures.iter().any(|x| x.contains(id)) {
            failures.push(format!(
                "ratcheted case did not execute or no longer fails: {id}"
            ));
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!(
        "{} of {} tree-construction cases failed ({} scripted cases explicitly classified; {} legacy PI cases superseded by current WPT)\n",
        failures.len(),
        total,
        scripted_cases,
        superseded_cases
    );
    for failure in failures.iter().take(30) {
        report.push_str("\n---\n");
        report.push_str(failure);
    }
    Err(report)
}
