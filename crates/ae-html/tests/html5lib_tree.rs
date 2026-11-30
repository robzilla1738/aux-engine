//! html5lib-tests tree-construction corpus harness.
//!
//! The corpus is copied verbatim from <https://github.com/html5lib/html5lib-tests>.

use ae_html::{
    HtmlParserOptions, Namespace, parse_document_with_options, parse_fragment_with_options,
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
    let result = if let Some(context) = &case.fragment {
        let context = context.trim();
        let (ns, tag) = if let Some(rest) = context.strip_prefix("svg ") {
            (Namespace::Svg, rest)
        } else if let Some(rest) = context.strip_prefix("math ") {
            (Namespace::MathMl, rest)
        } else {
            (Namespace::Html, context)
        };
        parse_fragment_with_options(ns, tag, &case.data, options)
    } else {
        parse_document_with_options(&case.data, options)
    }
    .map_err(|e| format!("fatal parser failure: {e}"))?;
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
    let mut files = Vec::new();
    for entry in fs::read_dir(&root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().is_some_and(|x| x == "dat") {
            files.push(path);
        }
    }
    files.sort();
    let mut total = 0usize;
    let mut failures = Vec::new();
    for file in files {
        for case in cases(&file)? {
            total += 1;
            if let Err(error) = run_case(&case) {
                failures.push(format!(
                    "{} case {}: {error}",
                    case.file.display(),
                    case.index
                ));
            }
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!(
        "{} of {} tree-construction cases failed\n",
        failures.len(),
        total
    );
    for failure in failures.iter().take(30) {
        report.push_str("\n---\n");
        report.push_str(failure);
    }
    Err(report)
}
