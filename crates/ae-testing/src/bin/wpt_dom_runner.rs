#![forbid(unsafe_code)]

//! Deterministic WPT DOM runner over the engine's JavaScript DOM bridge.
//!
//! Executes `.html` (inline classic scripts) and `.any.js` files, writes
//! deterministic JSON evidence, and exits zero when the run completes and every
//! supplied ratchet gate passes: conformance state belongs in the JSON, not in the
//! process status. Argument, I/O, and ratchet-baseline failures exit nonzero.
//!
//! Usage:
//! `wpt_dom_runner --tests <dir-or-file> --out <json> [--filter <substring>] [--limit N]`
//! `                [--fuel N]`
//! `                [--baseline-out <json>]`
//! `                [--baseline <json> --ratchet-out <json>]`
//!
//! `--baseline-out` records the run's per-directory counts as a baseline document.
//! `--baseline` re-runs the ratchet against a committed baseline and writes the
//! outcome to `--ratchet-out`; a blocked ratchet exits nonzero after both JSON
//! documents are written, so CI keeps its evidence. Record and ratchet with the
//! same `--tests`/`--filter`/`--limit` selection: per-directory denominators must
//! not shrink.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc,
    probe_git, write_receipt_for_report,
};
use ae_testing::wpt_dom::{
    RunOptions, baseline_json, compare_ratchet, parse_baseline, ratchet_json, report_json, run,
};

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-dom-runner: {message}");
        std::process::exit(1);
    }
}

#[allow(clippy::struct_excessive_bools)]
struct RunnerArgs {
    tests: PathBuf,
    corpus_root: Option<PathBuf>,
    out: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
    top_level_only: bool,
    testharness_only: bool,
    fuel: Option<u64>,
    baseline_out: Option<PathBuf>,
    baseline: Option<PathBuf>,
    ratchet_out: Option<PathBuf>,
}

#[allow(clippy::too_many_lines)]
fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut corpus_root = None;
    let mut out = None;
    let mut filter = None;
    let mut limit = None;
    let mut top_level_only = false;
    let mut testharness_only = false;
    let mut fuel = None;
    let mut baseline_out = None;
    let mut baseline = None;
    let mut ratchet_out = None;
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
            "--top-level-only" => {
                top_level_only = true;
            }
            "--testharness-only" => {
                testharness_only = true;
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
            "--baseline-out" => {
                index += 1;
                baseline_out = Some(PathBuf::from(
                    args.get(index).ok_or("missing --baseline-out value")?,
                ));
            }
            "--baseline" => {
                index += 1;
                baseline = Some(PathBuf::from(
                    args.get(index).ok_or("missing --baseline value")?,
                ));
            }
            "--ratchet-out" => {
                index += 1;
                ratchet_out = Some(PathBuf::from(
                    args.get(index).ok_or("missing --ratchet-out value")?,
                ));
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    if baseline.is_some() && baseline_out.is_some() {
        return Err("--baseline and --baseline-out are mutually exclusive".to_owned());
    }
    if baseline.is_some() && ratchet_out.is_none() {
        return Err("--baseline requires --ratchet-out".to_owned());
    }
    if ratchet_out.is_some() && baseline.is_none() {
        return Err("--ratchet-out requires --baseline".to_owned());
    }
    Ok(RunnerArgs {
        tests: tests.ok_or("missing --tests")?,
        corpus_root,
        out: out.ok_or("missing --out")?,
        filter,
        limit,
        top_level_only,
        testharness_only,
        fuel,
        baseline_out,
        baseline,
        ratchet_out,
    })
}

fn write_json(path: &PathBuf, json: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(path, json).map_err(|error| format!("write {}: {error}", path.display()))
}

#[allow(clippy::too_many_lines)]
fn execute() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let report = run(&RunOptions {
        tests: parsed.tests,
        corpus_root: parsed.corpus_root,
        filter: parsed.filter.clone(),
        limit: parsed.limit,
        top_level_only: parsed.top_level_only,
        testharness_only: parsed.testharness_only,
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
    let is_subset = parsed.filter.is_some()
        || parsed.limit.is_some()
        || parsed.top_level_only
        || parsed.testharness_only;
    let expression = is_subset.then(|| {
        format!(
            "filter={} limit={} top_level_only={} testharness_only={}",
            parsed.filter.as_deref().unwrap_or("none"),
            parsed
                .limit
                .map_or_else(|| "none".to_owned(), |n| n.to_string()),
            parsed.top_level_only,
            parsed.testharness_only
        )
    });
    write_receipt_for_report(
        &parsed.out,
        EmitReceiptParams {
            gate: "wpt/dom".to_owned(),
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
    if let Some(path) = &parsed.baseline_out {
        write_json(path, &baseline_json(&report.directories))?;
    }

    let mut blocked = None;
    if let Some(path) = &parsed.baseline {
        let source = fs::read_to_string(path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let baseline = parse_baseline(&source).map_err(|error| error.to_string())?;
        let outcome = compare_ratchet(&baseline, &report.directories);
        let ratchet_path = parsed
            .ratchet_out
            .as_ref()
            .ok_or("--baseline requires --ratchet-out")?;
        write_json(ratchet_path, &ratchet_json(&outcome))?;
        let _ = writeln!(
            std::io::stdout().lock(),
            "wpt dom ratchet: {} regressions, {} violations{}",
            outcome.regressions.len(),
            outcome.violations.len(),
            if outcome.is_clean() { "" } else { " (blocked)" }
        );
        if !outcome.is_clean() {
            blocked = Some(format!(
                "ratchet blocked: {} pass regressions, {} violations",
                outcome.regressions.len(),
                outcome.violations.len()
            ));
        }
    }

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
    if let Some(message) = blocked {
        return Err(message);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let mut values = vec!["wpt_dom_runner".to_owned()];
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
    fn parses_report_and_baseline_flags() -> Result<(), String> {
        let parsed = parse_args(&args(&[
            "--tests",
            "corpus/dom",
            "--out",
            "out/report.json",
            "--filter",
            "nodes",
            "--limit",
            "7",
            "--baseline-out",
            "out/baseline.json",
        ]))?;
        assert_eq!(parsed.tests, PathBuf::from("corpus/dom"));
        assert_eq!(parsed.out, PathBuf::from("out/report.json"));
        assert_eq!(parsed.filter.as_deref(), Some("nodes"));
        assert_eq!(parsed.limit, Some(7));
        assert_eq!(
            parsed.baseline_out,
            Some(PathBuf::from("out/baseline.json"))
        );
        assert_eq!(parsed.baseline, None);
        assert_eq!(parsed.ratchet_out, None);

        let ratcheting = parse_args(&args(&[
            "--tests",
            "corpus",
            "--out",
            "report.json",
            "--baseline",
            "baseline.json",
            "--ratchet-out",
            "ratchet.json",
        ]))?;
        assert_eq!(ratcheting.baseline, Some(PathBuf::from("baseline.json")));
        assert_eq!(ratcheting.ratchet_out, Some(PathBuf::from("ratchet.json")));
        assert_eq!(ratcheting.baseline_out, None);
        Ok(())
    }

    #[test]
    fn rejects_conflicting_or_orphan_ratchet_flags() {
        let both = args(&[
            "--tests",
            "corpus",
            "--out",
            "report.json",
            "--baseline",
            "baseline.json",
            "--baseline-out",
            "new.json",
            "--ratchet-out",
            "ratchet.json",
        ]);
        assert_eq!(
            parse_args(&both).err(),
            Some("--baseline and --baseline-out are mutually exclusive".to_owned())
        );
        let missing_out = args(&[
            "--tests",
            "corpus",
            "--out",
            "report.json",
            "--baseline",
            "baseline.json",
        ]);
        assert_eq!(
            parse_args(&missing_out).err(),
            Some("--baseline requires --ratchet-out".to_owned())
        );
        let orphan = args(&[
            "--tests",
            "corpus",
            "--out",
            "report.json",
            "--ratchet-out",
            "ratchet.json",
        ]);
        assert_eq!(
            parse_args(&orphan).err(),
            Some("--ratchet-out requires --baseline".to_owned())
        );
    }

    #[test]
    fn rejects_unknown_arguments_and_bad_limits() {
        assert_eq!(
            parse_args(&args(&[
                "--tests",
                "corpus",
                "--out",
                "report.json",
                "--bogus",
                "x"
            ]))
            .err(),
            Some("unknown argument '--bogus'".to_owned())
        );
        assert_eq!(
            parse_args(&args(&[
                "--tests",
                "corpus",
                "--out",
                "report.json",
                "--limit",
                "-1"
            ]))
            .err(),
            Some("--limit must be a non-negative integer".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--tests", "corpus", "--out"])).err(),
            Some("missing --out value".to_owned())
        );
    }
}
