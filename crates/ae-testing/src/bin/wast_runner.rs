#![forbid(unsafe_code)]

//! Measure upstream WebAssembly `.wast` scripts with the ae-wasm-backed executor.
//!
//! When `--out <json>` is supplied, writes a deterministic summary JSON compatible
//! with `tools/evidence/bundle.py` and a sidecar `aux-engine/receipt/2` receipt.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, write_receipt_for_report,
};
use ae_testing::wasm_suite::{AeWasmExecutor, WastCommandStatus, load_wast, run_wast_directives};

#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    let mut stdout = io::stdout().lock();
    let argv: Vec<String> = env::args().collect();
    let mut paths = Vec::new();
    let mut full_failures = false;
    let mut out_path: Option<PathBuf> = None;
    let mut index = 1;
    while index < argv.len() {
        let arg = argv[index].as_str();
        if arg == "--full-failures" {
            full_failures = true;
        } else if arg == "--out" {
            index += 1;
            let Some(value) = argv.get(index) else {
                let _ = writeln!(stdout, "wast_runner: missing value for --out");
                return ExitCode::from(2);
            };
            out_path = Some(PathBuf::from(value));
        } else {
            paths.push(argv[index].clone());
        }
        index += 1;
    }
    if paths.is_empty() {
        let _ = writeln!(
            stdout,
            "usage: wast_runner [--full-failures] [--out <json>] <file.wast>..."
        );
        return ExitCode::from(2);
    }

    let git_state = if out_path.is_some() {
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
    let mut failed = false;
    let mut total_matched = 0_u64;
    let mut total_directives = 0_u64;
    let mut total_failures = 0_u64;
    let mut total_unimplemented = 0_u64;
    let mut parse_errors = 0_u64;

    for path in &paths {
        let directives = match load_wast(Path::new(path)) {
            Ok(directives) => directives,
            Err(err) => {
                let _ = writeln!(stdout, "{path}: parse-error {err}");
                failed = true;
                parse_errors = parse_errors.saturating_add(1);
                continue;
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
        total_matched = total_matched.saturating_add(u64::try_from(report.matched).unwrap_or(0));
        total_directives =
            total_directives.saturating_add(u64::try_from(report.total).unwrap_or(0));
        total_failures = total_failures.saturating_add(u64::try_from(real_failures).unwrap_or(0));
        total_unimplemented =
            total_unimplemented.saturating_add(u64::try_from(unimplemented).unwrap_or(0));
        let _ = writeln!(
            stdout,
            "{path}: matched={}/{} failures={} unimplemented={}",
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
        if real_failures != 0 {
            failed = true;
        }
    }
    let ended_at = now_rfc3339_utc();

    if let Some(out) = &out_path
        && let Err(error) = write_summary_and_receipt(
            out,
            &argv,
            paths.len(),
            total_matched,
            total_directives,
            total_failures,
            total_unimplemented,
            parse_errors,
            started_at,
            ended_at,
            git_state,
        )
    {
        let _ = writeln!(io::stderr().lock(), "wast_runner: {error}");
        return ExitCode::from(1);
    }

    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn write_summary_and_receipt(
    out: &Path,
    argv: &[String],
    file_count: usize,
    matched: u64,
    total_directives: u64,
    failures: u64,
    unimplemented: u64,
    parse_errors: u64,
    started_at: String,
    ended_at: String,
    git_state: Option<ae_testing::receipt::GitState>,
) -> Result<(), String> {
    let summary = JsonValue::Object(BTreeMap::from([
        ("files".to_owned(), JsonValue::Number(file_count as f64)),
        ("matched".to_owned(), JsonValue::Number(matched as f64)),
        (
            "total".to_owned(),
            JsonValue::Number(total_directives as f64),
        ),
        ("failures".to_owned(), JsonValue::Number(failures as f64)),
        (
            "unimplemented".to_owned(),
            JsonValue::Number(unimplemented as f64),
        ),
        (
            "parse_errors".to_owned(),
            JsonValue::Number(parse_errors as f64),
        ),
    ]));
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(out, format!("{}\n", to_json_string_pretty(&summary)))
        .map_err(|err| format!("write {}: {err}", out.display()))?;
    let counts =
        ReceiptCounts::from_buckets(matched, failures, parse_errors, 0, 0, unimplemented, 0, 0)
            .map_err(|err| err.to_string())?;
    write_receipt_for_report(
        out,
        EmitReceiptParams {
            gate: "wasm/spec-wast".to_owned(),
            argv: argv.to_vec(),
            started_at,
            ended_at,
            corpus: CorpusInfo::named("wasm-spec"),
            selection: SelectionInfo {
                kind: SelectionKind::Subset,
                expression: Some(format!("files={file_count}")),
                inventory_count: None,
            },
            counts,
            tolerance: JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: None,
            estimate: None,
            aa: None,
            git_state,
        },
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}
