#![forbid(unsafe_code)]

//! Deterministic WPT `idlharness` runner over the engine's JavaScript DOM bridge.
//!
//! Runs `.idlharness.*.js` documents, writes `aux-engine/wpt-idlharness/2` JSON
//! evidence, and exits zero when the run completes: conformance state lives in the
//! JSON, not in the process status. Argument and I/O failures exit nonzero.
//!
//! Usage:
//! `wpt_idlharness_runner --tests <dir-or-file> --corpus-root <wpt-root> --out <json>`
//! `                      [--filter <substring>] [--limit N] [--fuel N]`
//!
//! `--help` prints that usage and exits zero. `--tests` points at a directory of
//! `*.idlharness.*.js` files or at one file; `--corpus-root` must be the pinned
//! corpus so `/resources/*` and `/interfaces/*.idl` resolve. `--filter` is matched
//! against each file's path relative to `--tests`. See the `ae_testing::idlharness`
//! module for the status policy and the reasons each result is trustworthy.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_testing::idlharness::{RunOptions, report_json, run};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, write_receipt_for_report,
};

const USAGE: &str = "\
usage: wpt_idlharness_runner --tests <dir-or-file> --corpus-root <wpt-root> --out <json>
                             [--filter <substring>] [--limit N] [--fuel N] [--help]

Runs WPT `.idlharness.*.js` documents against the engine DOM bridge and writes
`aux-engine/wpt-idlharness/2` JSON evidence. Exit status is zero when the run
completes; conformance lives in the JSON. Argument and I/O failures exit 1.
";

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-idlharness-runner: {message}");
        std::process::exit(1);
    }
}

struct RunnerArgs {
    tests: PathBuf,
    corpus_root: Option<PathBuf>,
    out: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
    fuel: Option<u64>,
}

enum Parsed {
    Run(RunnerArgs),
    Help,
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut tests = None;
    let mut corpus_root = None;
    let mut out = None;
    let mut filter = None;
    let mut limit = None;
    let mut fuel = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--tests" => {
                index += 1;
                tests = Some(PathBuf::from(
                    args.get(index).ok_or("missing --tests value")?,
                ));
            }
            "--corpus-root" => {
                index += 1;
                corpus_root = Some(PathBuf::from(
                    args.get(index).ok_or("missing --corpus-root value")?,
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
            "--fuel" => {
                index += 1;
                fuel = Some(
                    args.get(index)
                        .ok_or("missing --fuel value")?
                        .parse::<u64>()
                        .map_err(|_| "--fuel must be a non-negative integer")?,
                );
            }
            "--help" | "-h" => return Ok(Parsed::Help),
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
        index += 1;
    }
    Ok(Parsed::Run(RunnerArgs {
        tests: tests.ok_or("missing --tests")?,
        corpus_root,
        out: out.ok_or("missing --out")?,
        filter,
        limit,
        fuel,
    }))
}

fn write_json(path: &PathBuf, json: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(path, json).map_err(|error| format!("write {}: {error}", path.display()))
}

fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let Parsed::Run(parsed) = parsed else {
        let _ = write!(std::io::stdout().lock(), "{USAGE}");
        return Ok(());
    };
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let report = run(&RunOptions {
        tests: parsed.tests,
        corpus_root: parsed.corpus_root,
        filter: parsed.filter.clone(),
        limit: parsed.limit,
        fuel: parsed.fuel,
    })
    .map_err(|error| error.to_string())?;
    let ended_at = now_rfc3339_utc();
    write_json(&parsed.out, &report_json(&report))?;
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
            gate: "wpt/idlharness".to_owned(),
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
    let _ = writeln!(
        std::io::stdout().lock(),
        "wpt idlharness: {} files selected, {} executed, {} subtests: {} pass, {} fail, {} error, {} unsupported, {} missing interfaces",
        totals.files_selected,
        totals.files_executed,
        totals.subtests,
        totals.pass,
        totals.fail,
        totals.error,
        totals.unsupported,
        report.missing_interfaces.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let mut values = vec!["wpt_idlharness_runner".to_owned()];
        values.extend(extra.iter().map(|value| (*value).to_owned()));
        values
    }

    #[test]
    fn requires_tests_and_out() {
        assert_eq!(
            parse_args(&args(&[])).err(),
            Some("missing --tests".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--tests", "corpus"])).err(),
            Some("missing --out".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--tests"])).err(),
            Some("missing --tests value".to_owned())
        );
    }

    #[test]
    fn parses_report_flags() -> Result<(), String> {
        let Parsed::Run(parsed) = parse_args(&args(&[
            "--tests",
            "sel/dom.idlharness.any.js",
            "--corpus-root",
            ".corpora/wpt",
            "--out",
            "out/report.json",
            "--filter",
            "dom",
            "--limit",
            "3",
        ]))?
        else {
            return Err("expected a run".to_owned());
        };
        assert_eq!(parsed.tests, PathBuf::from("sel/dom.idlharness.any.js"));
        assert_eq!(parsed.corpus_root, Some(PathBuf::from(".corpora/wpt")));
        assert_eq!(parsed.out, PathBuf::from("out/report.json"));
        assert_eq!(parsed.filter.as_deref(), Some("dom"));
        assert_eq!(parsed.limit, Some(3));
        Ok(())
    }

    #[test]
    fn help_wins_and_unknown_arguments_fail() {
        assert!(matches!(
            parse_args(&args(&["--tests", "x", "--out", "y", "--help"])),
            Ok(Parsed::Help)
        ));
        assert!(
            parse_args(&args(&["--bogus"]))
                .err()
                .is_some_and(|message| message.starts_with("unknown argument '--bogus'"))
        );
        assert_eq!(
            parse_args(&args(&["--tests", "x", "--out", "y", "--limit", "-1"])).err(),
            Some("--limit must be a non-negative integer".to_owned())
        );
    }
}
