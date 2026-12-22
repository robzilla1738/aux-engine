#![forbid(unsafe_code)]

//! Deterministic WPT `/wasm/jsapi` runner over the engine's `WebAssembly`
//! JavaScript namespace.
//!
//! Executes `.any.js` files with the engine-owned testharness prelude and writes
//! deterministic JSON evidence. Exits zero when the run completes; argument and
//! I/O failures exit nonzero. Conformance state lives in the JSON, never in the
//! process status.
//!
//! Usage:
//! `wpt_wasm_runner --tests <dir-or-file> --out <json> [--root <wpt-root>] [--filter <substring>] [--limit N]`

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, write_receipt_for_report,
};
use ae_testing::wpt_wasm::{RunOptions, report_json, run};

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-wasm-runner: {message}");
        std::process::exit(1);
    }
}

struct RunnerArgs {
    tests: PathBuf,
    root: Option<PathBuf>,
    out: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
}

fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut root = None;
    let mut out = None;
    let mut filter = None;
    let mut limit = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--tests" => {
                index += 1;
                tests = Some(PathBuf::from(
                    args.get(index).ok_or("missing --tests value")?,
                ));
            }
            "--root" => {
                index += 1;
                root = Some(PathBuf::from(
                    args.get(index).ok_or("missing --root value")?,
                ));
            }
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(args.get(index).ok_or("missing --out value")?));
            }
            "--filter" => {
                index += 1;
                filter = Some(args.get(index).ok_or("missing --filter value")?.clone());
            }
            "--limit" => {
                index += 1;
                limit = Some(
                    args.get(index)
                        .ok_or("missing --limit value")?
                        .parse::<usize>()
                        .map_err(|_| "--limit must be a non-negative integer")?,
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
        index += 1;
    }
    Ok(RunnerArgs {
        tests: tests.ok_or("missing --tests")?,
        root,
        out: out.ok_or("missing --out")?,
        filter,
        limit,
    })
}

fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let report = run(&RunOptions {
        tests: parsed.tests,
        url_root: parsed.root,
        filter: parsed.filter.clone(),
        limit: parsed.limit,
    })
    .map_err(|error| error.to_string())?;
    let ended_at = now_rfc3339_utc();
    fs::write(&parsed.out, report_json(&report))
        .map_err(|error| format!("cannot write {}: {error}", parsed.out.display()))?;
    let totals = &report.totals;
    let counts = ReceiptCounts::from_buckets(
        u64::try_from(totals.pass).unwrap_or(0),
        u64::try_from(totals.fail).unwrap_or(0),
        u64::try_from(totals.error).unwrap_or(0),
        0,
        0,
        u64::try_from(totals.unsupported).unwrap_or(0),
        0,
        0,
    )
    .map_err(|error| error.to_string())?;
    let is_subset = parsed.filter.is_some() || parsed.limit.is_some();
    let expression = is_subset.then(|| {
        format!(
            "filter={} limit={}",
            parsed.filter.as_deref().unwrap_or("none"),
            parsed
                .limit
                .map_or_else(|| "none".to_owned(), |n| n.to_string())
        )
    });
    write_receipt_for_report(
        &parsed.out,
        EmitReceiptParams {
            gate: "wpt/wasm-jsapi".to_owned(),
            argv: args,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("wpt"),
            selection: SelectionInfo {
                kind: if is_subset {
                    SelectionKind::Subset
                } else {
                    SelectionKind::Full
                },
                expression,
                inventory_count: (!is_subset).then_some(counts.total),
            },
            counts,
            tolerance: ae_specgen::JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: None,
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}
