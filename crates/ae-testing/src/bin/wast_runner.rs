#![forbid(unsafe_code)]

//! Measure upstream WebAssembly `.wast` scripts with the ae-wasm-backed executor.
//!
//! Accepts explicit `<file.wast>...` paths or `--corpus-dir <dir>` (recursive
//! discovery of sorted `*.wast` files). When `--out <json>` is supplied, writes
//! a deterministic `aux-engine/wasm-wast/1` report JSON and a sidecar
//! `aux-engine/receipt/2` receipt.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, GitState, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
};
use ae_testing::wasm_suite::{AeWasmExecutor, WastCommandStatus, load_wast, run_wast_directives};

struct RunnerArgs {
    paths: Vec<PathBuf>,
    corpus_dir: Option<PathBuf>,
    filter: Option<String>,
    full_failures: bool,
    out_path: Option<PathBuf>,
}

struct FileResult {
    path: String,
    matched: u64,
    total: u64,
    failures: u64,
    unimplemented: u64,
    parse_error: Option<String>,
}

fn parse_args(argv: &[String]) -> Result<RunnerArgs, String> {
    let mut paths = Vec::new();
    let mut corpus_dir = None;
    let mut filter = None;
    let mut full_failures = false;
    let mut out_path = None;
    let mut index = 1;
    while index < argv.len() {
        let arg = argv[index].as_str();
        if arg == "--full-failures" {
            full_failures = true;
        } else if arg == "--out" {
            index += 1;
            let value = argv.get(index).ok_or("missing value for --out")?;
            out_path = Some(PathBuf::from(value));
        } else if arg == "--corpus-dir" {
            index += 1;
            let value = argv.get(index).ok_or("missing value for --corpus-dir")?;
            corpus_dir = Some(PathBuf::from(value));
        } else if arg == "--filter" {
            index += 1;
            let value = argv.get(index).ok_or("missing value for --filter")?;
            filter = Some(value.clone());
        } else {
            paths.push(PathBuf::from(arg));
        }
        index += 1;
    }
    if paths.is_empty() && corpus_dir.is_none() {
        return Err(
            "usage: wast_runner [--full-failures] [--out <json>] [--corpus-dir <dir>] [--filter <substr>] [<file.wast>...]"
                .to_owned(),
        );
    }
    Ok(RunnerArgs {
        paths,
        corpus_dir,
        filter,
        full_failures,
        out_path,
    })
}

fn collect_wast_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("entry in {}: {err}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_wast_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "wast") {
            out.push(path);
        }
    }
    Ok(())
}

fn resolve_files(args: &RunnerArgs) -> Result<(Vec<PathBuf>, bool, Option<String>), String> {
    let mut files = Vec::new();
    let from_corpus_dir = args.corpus_dir.is_some();
    if let Some(dir) = &args.corpus_dir {
        collect_wast_files(dir, &mut files)?;
    }
    files.extend(args.paths.iter().cloned());
    files.sort();
    files.dedup();
    if let Some(filter) = &args.filter {
        files.retain(|path| path.display().to_string().contains(filter.as_str()));
    }
    if files.is_empty() {
        return Err("no .wast files selected".to_owned());
    }
    let is_full = from_corpus_dir && args.paths.is_empty() && args.filter.is_none();
    let expression = (!is_full).then(|| {
        if let Some(filter) = &args.filter {
            format!("filter={filter}")
        } else {
            format!("files={}", files.len())
        }
    });
    Ok((files, is_full, expression))
}

fn display_path(path: &Path, corpus_dir: Option<&Path>) -> String {
    if let Some(root) = corpus_dir
        && let Ok(rel) = path.strip_prefix(root)
    {
        return rel.display().to_string().replace('\\', "/");
    }
    path.display().to_string().replace('\\', "/")
}

fn run_single_file(
    path: &Path,
    corpus_dir: Option<&Path>,
    full_failures: bool,
    stdout: &mut impl Write,
) -> FileResult {
    let label = display_path(path, corpus_dir);
    let directives = match load_wast(path) {
        Ok(directives) => directives,
        Err(err) => {
            let _ = writeln!(stdout, "{label}: parse-error {err}");
            return FileResult {
                path: label,
                matched: 0,
                total: 0,
                failures: 0,
                unimplemented: 0,
                parse_error: Some(err.to_string()),
            };
        }
    };
    let executor = AeWasmExecutor::new();
    let report = run_wast_directives(&directives, &executor);
    let unimplemented = report
        .failures
        .iter()
        .filter(|failure| matches!(failure.status, WastCommandStatus::Unimplemented(_)))
        .count();
    let real_failures = report.failures.len() - unimplemented;
    let matched_u64 = u64::try_from(report.matched).unwrap_or(0);
    let total_u64 = u64::try_from(report.total).unwrap_or(0);
    let failures_u64 = u64::try_from(real_failures).unwrap_or(0);
    let unimplemented_u64 = u64::try_from(unimplemented).unwrap_or(0);
    let _ = writeln!(
        stdout,
        "{label}: matched={}/{} failures={} unimplemented={}",
        report.matched, report.total, real_failures, unimplemented
    );
    let shown = if full_failures {
        report.failures.len()
    } else {
        report.failures.len().min(40)
    };
    for failure in report.failures.iter().take(shown) {
        let _ = writeln!(
            stdout,
            "  directive {}: {:?}",
            failure.directive_index, failure.status
        );
    }
    FileResult {
        path: label,
        matched: matched_u64,
        total: total_u64,
        failures: failures_u64,
        unimplemented: unimplemented_u64,
        parse_error: None,
    }
}

#[allow(clippy::cast_precision_loss)]
fn render_report_json(
    corpus_dir: Option<&Path>,
    selection_kind: SelectionKind,
    expression: Option<&str>,
    results: &[FileResult],
) -> String {
    let mut matched = 0_u64;
    let mut directives = 0_u64;
    let mut failures = 0_u64;
    let mut unimplemented = 0_u64;
    let mut parse_errors = 0_u64;
    let mut files_json = Vec::with_capacity(results.len());
    for row in results {
        matched = matched.saturating_add(row.matched);
        directives = directives.saturating_add(row.total);
        failures = failures.saturating_add(row.failures);
        unimplemented = unimplemented.saturating_add(row.unimplemented);
        if row.parse_error.is_some() {
            parse_errors = parse_errors.saturating_add(1);
        }
        files_json.push(JsonValue::Object(BTreeMap::from([
            ("path".to_owned(), JsonValue::String(row.path.clone())),
            ("matched".to_owned(), JsonValue::Number(row.matched as f64)),
            ("total".to_owned(), JsonValue::Number(row.total as f64)),
            (
                "failures".to_owned(),
                JsonValue::Number(row.failures as f64),
            ),
            (
                "unimplemented".to_owned(),
                JsonValue::Number(row.unimplemented as f64),
            ),
            (
                "parseError".to_owned(),
                row.parse_error
                    .as_ref()
                    .map_or(JsonValue::Null, |msg| JsonValue::String(msg.clone())),
            ),
        ])));
    }
    let kind_str = match selection_kind {
        SelectionKind::Full => "full",
        SelectionKind::Subset => "subset",
    };
    let totals = JsonValue::Object(BTreeMap::from([
        ("files".to_owned(), JsonValue::Number(results.len() as f64)),
        (
            "directives".to_owned(),
            JsonValue::Number(directives as f64),
        ),
        ("matched".to_owned(), JsonValue::Number(matched as f64)),
        ("failures".to_owned(), JsonValue::Number(failures as f64)),
        (
            "unimplemented".to_owned(),
            JsonValue::Number(unimplemented as f64),
        ),
        (
            "parseErrors".to_owned(),
            JsonValue::Number(parse_errors as f64),
        ),
    ]));
    let selection = JsonValue::Object(BTreeMap::from([
        ("kind".to_owned(), JsonValue::String(kind_str.to_owned())),
        (
            "expression".to_owned(),
            expression.map_or(JsonValue::Null, |expr| JsonValue::String(expr.to_owned())),
        ),
    ]));
    let root = JsonValue::Object(BTreeMap::from([
        (
            "schema".to_owned(),
            JsonValue::String("aux-engine/wasm-wast/1".to_owned()),
        ),
        (
            "corpusDir".to_owned(),
            corpus_dir.map_or(JsonValue::Null, |dir| {
                JsonValue::String(dir.display().to_string().replace('\\', "/"))
            }),
        ),
        ("selection".to_owned(), selection),
        ("totals".to_owned(), totals),
        ("files".to_owned(), JsonValue::Array(files_json)),
    ]));
    format!("{}\n", to_json_string_pretty(&root))
}

#[allow(clippy::too_many_arguments)]
fn write_report_and_receipt(
    out: &Path,
    argv: &[String],
    corpus_dir: Option<&Path>,
    selection_kind: SelectionKind,
    expression: Option<String>,
    results: &[FileResult],
    started_at: String,
    ended_at: String,
    git_state: GitState,
) -> Result<(), String> {
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    let json = render_report_json(corpus_dir, selection_kind, expression.as_deref(), results);
    fs::write(out, json).map_err(|err| format!("write {}: {err}", out.display()))?;

    let mut matched = 0_u64;
    let mut failures = 0_u64;
    let mut unimplemented = 0_u64;
    let mut parse_errors = 0_u64;
    for row in results {
        matched = matched.saturating_add(row.matched);
        failures = failures.saturating_add(row.failures);
        unimplemented = unimplemented.saturating_add(row.unimplemented);
        if row.parse_error.is_some() {
            parse_errors = parse_errors.saturating_add(1);
        }
    }
    let counts =
        ReceiptCounts::from_buckets(matched, failures, parse_errors, 0, 0, 0, unimplemented, 0)
            .map_err(|err| err.to_string())?;
    let inventory_count = matches!(selection_kind, SelectionKind::Full).then_some(counts.total);
    write_receipt_for_report(
        out,
        EmitReceiptParams {
            gate: "wasm/spec-wast".to_owned(),
            argv: argv.to_vec(),
            started_at,
            ended_at,
            corpus: CorpusInfo::named("wasm-spec"),
            selection: SelectionInfo {
                kind: selection_kind,
                expression,
                inventory_count,
            },
            counts,
            tolerance: JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: None,
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}

fn main() -> ExitCode {
    let mut stdout = io::stdout().lock();
    let argv: Vec<String> = env::args().collect();
    let parsed = match parse_args(&argv) {
        Ok(parsed) => parsed,
        Err(msg) => {
            let _ = writeln!(stdout, "{msg}");
            return ExitCode::from(2);
        }
    };
    let (files, is_full, expression) = match resolve_files(&parsed) {
        Ok(resolved) => resolved,
        Err(msg) => {
            let _ = writeln!(io::stderr().lock(), "wast_runner: {msg}");
            return ExitCode::from(2);
        }
    };
    let git_state = if parsed.out_path.is_some() {
        match probe_git(Path::new(".")) {
            Ok(state) => Some(state),
            Err(error) => {
                let _ = writeln!(io::stderr().lock(), "wast_runner: probe git state: {error}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };

    let started_at = now_rfc3339_utc();
    let mut results = Vec::with_capacity(files.len());
    let mut failed = false;
    for path in &files {
        let row = run_single_file(
            path,
            parsed.corpus_dir.as_deref(),
            parsed.full_failures,
            &mut stdout,
        );
        if row.failures != 0 || row.parse_error.is_some() {
            failed = true;
        }
        results.push(row);
    }
    let ended_at = now_rfc3339_utc();

    if let Some(out) = &parsed.out_path
        && let Some(state) = git_state
    {
        let kind = if is_full {
            SelectionKind::Full
        } else {
            SelectionKind::Subset
        };
        if let Err(error) = write_report_and_receipt(
            out,
            &argv,
            parsed.corpus_dir.as_deref(),
            kind,
            expression,
            &results,
            started_at,
            ended_at,
            state,
        ) {
            let _ = writeln!(io::stderr().lock(), "wast_runner: {error}");
            return ExitCode::from(1);
        }
    }

    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> Result<PathBuf, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let dir = env::temp_dir().join(format!("aux-wast-runner-{label}-{nanos}"));
        fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
        Ok(dir)
    }

    #[test]
    fn corpus_dir_discovers_sorted_wast_and_filter_downgrades_to_subset() -> Result<(), String> {
        let root = temp_dir("discover")?;
        let nested = root.join("sub");
        fs::create_dir_all(&nested).map_err(|err| err.to_string())?;
        fs::write(root.join("b.wast"), "(module)\n").map_err(|err| err.to_string())?;
        fs::write(nested.join("a.wast"), "(module)\n").map_err(|err| err.to_string())?;
        fs::write(root.join("ignore.txt"), "nope\n").map_err(|err| err.to_string())?;

        let full_args = parse_args(&[
            "wast_runner".to_owned(),
            "--corpus-dir".to_owned(),
            root.display().to_string(),
        ])?;
        let (full_files, is_full, expr) = resolve_files(&full_args)?;
        assert_eq!(full_files.len(), 2);
        assert!(is_full);
        assert!(expr.is_none());

        let filtered_args = parse_args(&[
            "wast_runner".to_owned(),
            "--corpus-dir".to_owned(),
            root.display().to_string(),
            "--filter".to_owned(),
            "a.wast".to_owned(),
        ])?;
        let (filtered_files, is_filtered_full, filter_expr) = resolve_files(&filtered_args)?;
        assert_eq!(filtered_files.len(), 1);
        assert!(!is_filtered_full);
        assert_eq!(filter_expr.as_deref(), Some("filter=a.wast"));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn report_json_records_failures_and_parse_errors_deterministically() {
        let results = vec![
            FileResult {
                path: "a.wast".to_owned(),
                matched: 3,
                total: 5,
                failures: 1,
                unimplemented: 1,
                parse_error: None,
            },
            FileResult {
                path: "bad.wast".to_owned(),
                matched: 0,
                total: 0,
                failures: 0,
                unimplemented: 0,
                parse_error: Some("bad token".to_owned()),
            },
        ];
        let json = render_report_json(
            Some(Path::new("/corpus")),
            SelectionKind::Full,
            None,
            &results,
        );
        assert!(json.contains("\"schema\": \"aux-engine/wasm-wast/1\""));
        assert!(json.contains("\"directives\": 5"));
        assert!(json.contains("\"failures\": 1"));
        assert!(json.contains("\"unimplemented\": 1"));
        assert!(json.contains("\"parseErrors\": 1"));
        assert!(json.contains("\"path\": \"bad.wast\""));
    }
}
