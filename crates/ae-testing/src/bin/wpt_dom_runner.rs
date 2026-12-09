#![forbid(unsafe_code)]

//! Deterministic WPT DOM runner over the engine's JavaScript DOM bridge.
//!
//! Executes `.html` (inline classic scripts) and `.any.js` files, writes
//! deterministic JSON evidence, and exits zero when the run completes: conformance
//! state belongs in the JSON, not in the process status. Argument and I/O failures
//! exit nonzero.
//!
//! Usage:
//! `wpt_dom_runner --tests <dir-or-file> --out <json> [--filter <substring>] [--limit N]`

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_testing::wpt_dom::{RunOptions, report_json, run};

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-dom-runner: {message}");
        std::process::exit(1);
    }
}

struct RunnerArgs {
    tests: PathBuf,
    out: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
}

fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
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
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(RunnerArgs {
        tests: tests.ok_or("missing --tests")?,
        out: out.ok_or("missing --out")?,
        filter,
        limit,
    })
}

fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let report = run(&RunOptions {
        tests: parsed.tests,
        filter: parsed.filter,
        limit: parsed.limit,
    })
    .map_err(|error| error.to_string())?;
    let json = report_json(&report);
    if let Some(parent) = parsed.out.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(&parsed.out, json)
        .map_err(|error| format!("write {}: {error}", parsed.out.display()))?;
    let totals = &report.totals;
    let _ = writeln!(
        std::io::stdout().lock(),
        "wpt dom: {} files, {} subtests: {} pass, {} fail, {} error, {} unsupported, {} missing APIs",
        totals.files_selected,
        totals.subtests,
        totals.pass,
        totals.fail,
        totals.error,
        totals.unsupported,
        report.missing_apis.len()
    );
    Ok(())
}
