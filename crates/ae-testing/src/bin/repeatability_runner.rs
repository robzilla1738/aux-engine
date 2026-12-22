#![forbid(unsafe_code)]

//! Repeatability gate: reruns fixed WPT DOM and Test262 slices and diffs their
//! full per-subject/per-row status maps.
//!
//! Usage:
//! `repeatability_runner --out <json> [--repeat N]`
//! `    (--wpt <dir-or-file> [--wpt-filter <text>] [--wpt-limit N])`
//! `    [--test262 <dir-or-file> --harness <dir> [--test262-filter <text>]`
//! `     [--test262-limit N] [--jobs N]]`
//!
//! Every repetition executes the identical selection in sorted order: the WPT
//! runner sorts paths and the Test262 loader sorts by `test_id`. Test262 runs
//! serially unless `--jobs` is supplied, so the default schedule is fixed. Both
//! suites execute on the engine's virtual clock; this harness never reads wall
//! time or entropy.
//!
//! The document lists every row that differs from repetition 1. A single
//! difference exits nonzero after the evidence is written: a flaky row is a gate
//! failure, never expected noise.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
};
use ae_testing::repeatability::{
    RepeatabilityReport, Suite, evaluate_repeatability, report_json, test262_status_map,
    wpt_status_map,
};
use ae_testing::test262::{load_selected_test262_cases, run_test262_parity_matrix_parallel};
use ae_testing::test262_vm::AeJsVmTest262Executor;
use ae_testing::wpt_dom::{RunOptions, run as run_wpt_dom};

const DEFAULT_REPEAT: usize = 5;
const DEFAULT_JOBS: usize = 1;
const ORDERING: &str = "sorted-path";
const DIFF_PREVIEW: usize = 20;
const PREVIEW_CHARS: usize = 160;

fn main() {
    match execute() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(message) => {
            let _ = writeln!(std::io::stderr().lock(), "repeatability-runner: {message}");
            std::process::exit(1);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WptSelection {
    tests: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Test262Selection {
    tests: PathBuf,
    harness: PathBuf,
    filter: Option<String>,
    limit: Option<usize>,
    jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    out: PathBuf,
    repeat: usize,
    wpt: Option<WptSelection>,
    test262: Option<Test262Selection>,
}

fn usage() -> String {
    "usage: repeatability_runner --out FILE [--repeat N] \
     (--wpt DIR [--wpt-filter TEXT] [--wpt-limit N] | \
     --test262 DIR --harness DIR [--test262-filter TEXT] \
     [--test262-limit N] [--jobs N])..."
        .to_owned()
}

fn parse_count(flag: &str, value: &str, minimum: usize) -> Result<usize, String> {
    let message = format!("{flag} must be an integer >= {minimum}");
    let parsed = value.parse::<usize>().map_err(|_| message.clone())?;
    if parsed < minimum {
        return Err(message);
    }
    Ok(parsed)
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut out = None;
    let mut repeat = DEFAULT_REPEAT;
    let mut wpt_tests = None;
    let mut wpt_filter = None;
    let mut wpt_limit = None;
    let mut test262_tests = None;
    let mut harness = None;
    let mut test262_filter = None;
    let mut test262_limit = None;
    let mut jobs = DEFAULT_JOBS;
    let mut jobs_set = false;
    let mut index = 1;
    while index < args.len() {
        let name = args[index].as_str();
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {name}"))?;
        match name {
            "--out" => out = Some(PathBuf::from(value)),
            "--repeat" => repeat = parse_count(name, value, 2)?,
            "--wpt" => wpt_tests = Some(PathBuf::from(value)),
            "--wpt-filter" => wpt_filter = Some(value.clone()),
            "--wpt-limit" => wpt_limit = Some(parse_count(name, value, 0)?),
            "--test262" => test262_tests = Some(PathBuf::from(value)),
            "--harness" => harness = Some(PathBuf::from(value)),
            "--test262-filter" => test262_filter = Some(value.clone()),
            "--test262-limit" => test262_limit = Some(parse_count(name, value, 1)?),
            "--jobs" => {
                jobs = parse_count(name, value, 1)?;
                jobs_set = true;
            }
            _ if name.starts_with('-') => return Err(format!("unknown option {name}")),
            _ => return Err(format!("unexpected positional argument {name}")),
        }
        index += 2;
    }
    if wpt_tests.is_none() && test262_tests.is_none() {
        return Err(usage());
    }
    if wpt_tests.is_none() && (wpt_filter.is_some() || wpt_limit.is_some()) {
        return Err("--wpt-filter and --wpt-limit require --wpt".to_owned());
    }
    if test262_tests.is_none()
        && (harness.is_some() || test262_filter.is_some() || test262_limit.is_some() || jobs_set)
    {
        return Err("Test262 options require --test262".to_owned());
    }
    let test262 = match test262_tests {
        Some(tests) => Some(Test262Selection {
            tests,
            harness: harness.ok_or("--test262 requires --harness")?,
            filter: test262_filter,
            limit: test262_limit,
            jobs,
        }),
        None => None,
    };
    let wpt = wpt_tests.map(|tests| WptSelection {
        tests,
        filter: wpt_filter,
        limit: wpt_limit,
    });
    Ok(Options {
        out: out.ok_or_else(usage)?,
        repeat,
        wpt,
        test262,
    })
}

fn execute() -> Result<bool, String> {
    let args: Vec<String> = env::args().collect();
    let options = parse_args(&args)?;
    let git_state =
        probe_git(Path::new(".")).map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let mut suites = Vec::new();
    if let Some(selection) = &options.wpt {
        suites.push(repeat_wpt(selection, options.repeat)?);
    }
    if let Some(selection) = &options.test262 {
        suites.push(repeat_test262(selection, options.repeat)?);
    }
    let ended_at = now_rfc3339_utc();
    let jobs = options.test262.as_ref().map(|selection| selection.jobs);
    let document = report_json(options.repeat, ORDERING, jobs, &suites);
    if let Some(parent) = options.out.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(&options.out, document)
        .map_err(|error| format!("write {}: {error}", options.out.display()))?;
    let (mut pass, mut fail) = (0_u64, 0_u64);
    for suite in &suites {
        let rows = u64::try_from(suite.row_count).unwrap_or(0);
        let diffs = u64::try_from(suite.diffs.len()).unwrap_or(0).min(rows);
        pass = pass.saturating_add(rows.saturating_sub(diffs));
        fail = fail.saturating_add(diffs);
    }
    let counts = ReceiptCounts::from_buckets(pass, fail, 0, 0, 0, 0, 0, 0)
        .map_err(|error| error.to_string())?;
    write_receipt_for_report(
        &options.out,
        EmitReceiptParams {
            gate: "repeatability".to_owned(),
            argv: args,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("repeatability"),
            selection: SelectionInfo {
                kind: SelectionKind::Subset,
                expression: Some(format!("repeat={}", options.repeat)),
                inventory_count: None,
            },
            counts,
            tolerance: ae_specgen::JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: Some(DesignInfo {
                runs: Some(u64::try_from(options.repeat).unwrap_or(1)),
                launches: Some(1),
                order: Some(ORDERING.to_owned()),
                seed: None,
            }),
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|error| error.to_string())?;
    report_to_stdout(&suites, &options.out);
    Ok(suites.iter().all(RepeatabilityReport::is_clean))
}

fn repeat_wpt(selection: &WptSelection, repeat: usize) -> Result<RepeatabilityReport, String> {
    let mut maps = Vec::with_capacity(repeat);
    for _ in 0..repeat {
        let report = run_wpt_dom(&RunOptions {
            tests: selection.tests.clone(),
            filter: selection.filter.clone(),
            limit: selection.limit,
            ..RunOptions::default()
        })
        .map_err(|error| error.to_string())?;
        maps.push(wpt_status_map(&report));
    }
    Ok(evaluate_repeatability(
        Suite::WptDom,
        wpt_selection_label(selection),
        &maps,
    ))
}

fn repeat_test262(
    selection: &Test262Selection,
    repeat: usize,
) -> Result<RepeatabilityReport, String> {
    // The case bytes are loaded once so every repetition executes the identical
    // slice; only the engine realm is recreated per repetition.
    let cases = load_selected_test262_cases(
        &selection.tests,
        selection.filter.as_deref(),
        None,
        0,
        selection.limit,
    )
    .map_err(|error| error.to_string())?;
    if cases.is_empty() {
        return Err(format!(
            "no Test262 cases selected below {}",
            selection.tests.display()
        ));
    }
    let mut maps = Vec::with_capacity(repeat);
    for _ in 0..repeat {
        let executor =
            AeJsVmTest262Executor::new(&selection.harness).map_err(|error| error.message)?;
        let matrix = run_test262_parity_matrix_parallel(&cases, &executor, selection.jobs);
        maps.push(test262_status_map(&matrix));
    }
    Ok(evaluate_repeatability(
        Suite::Test262,
        test262_selection_label(selection),
        &maps,
    ))
}

fn option_label(value: Option<&str>) -> &str {
    value.unwrap_or("none")
}

fn limit_label(limit: Option<usize>) -> String {
    limit.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

fn wpt_selection_label(selection: &WptSelection) -> String {
    format!(
        "tests={} filter={} limit={}",
        selection.tests.display(),
        option_label(selection.filter.as_deref()),
        limit_label(selection.limit),
    )
}

fn test262_selection_label(selection: &Test262Selection) -> String {
    format!(
        "tests={} harness={} filter={} limit={} jobs={}",
        selection.tests.display(),
        selection.harness.display(),
        option_label(selection.filter.as_deref()),
        limit_label(selection.limit),
        selection.jobs,
    )
}

fn preview(text: &str) -> String {
    let escaped = text.replace('\n', "\\n").replace('\r', "\\r");
    if escaped.chars().count() <= PREVIEW_CHARS {
        return escaped;
    }
    let mut truncated = escaped.chars().take(PREVIEW_CHARS).collect::<String>();
    truncated.push('…');
    truncated
}

fn report_to_stdout(suites: &[RepeatabilityReport], out: &Path) {
    let mut stdout = std::io::stdout().lock();
    for suite in suites {
        let subjects = suite.runs.first().map_or(0, |run| run.subjects);
        let _ = writeln!(
            stdout,
            "repeatability: {}: {} runs, {subjects} subjects, {} rows, {} nonzero diffs",
            suite.suite.as_str(),
            suite.runs.len(),
            suite.row_count,
            suite.diffs.len(),
        );
        for diff in suite.diffs.iter().take(DIFF_PREVIEW) {
            let _ = writeln!(
                stdout,
                "  diff run {} {}::{} {}: {} -> {}",
                diff.run,
                diff.subject,
                diff.case.as_deref().unwrap_or("<file>"),
                diff.field.as_str(),
                preview(&diff.baseline),
                preview(&diff.current),
            );
        }
        if suite.diffs.len() > DIFF_PREVIEW {
            let _ = writeln!(
                stdout,
                "  ... {} more differing rows in {}",
                suite.diffs.len() - DIFF_PREVIEW,
                out.display(),
            );
        }
    }
    if suites.iter().all(RepeatabilityReport::is_clean) {
        let _ = writeln!(stdout, "repeatability: clean");
    } else {
        let total: usize = suites.iter().map(|suite| suite.diffs.len()).sum();
        let _ = writeln!(
            stdout,
            "repeatability: NONZERO-DIFF, {total} differing rows; evidence {}",
            out.display(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let mut values = vec!["repeatability_runner".to_owned()];
        values.extend(extra.iter().map(|value| (*value).to_owned()));
        values
    }

    #[test]
    fn requires_out_and_a_suite() {
        assert_eq!(parse_args(&args(&[])).err(), Some(usage()));
        assert_eq!(
            parse_args(&args(&["--out", "out.json"])).err(),
            Some(usage())
        );
        assert_eq!(parse_args(&args(&["--wpt", "corpus"])).err(), Some(usage()));
    }

    #[test]
    fn defaults_to_five_serial_repetitions() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_args(&args(&[
            "--out",
            "out.json",
            "--wpt",
            "wpt/dom",
            "--test262",
            "test262/test",
            "--harness",
            "test262/harness",
        ]))?;
        assert_eq!(parsed.repeat, 5);
        assert_eq!(
            parsed.wpt.as_ref().map(|wpt| wpt.tests.clone()),
            Some(PathBuf::from("wpt/dom"))
        );
        let test262 = parsed.test262.ok_or("test262 selection")?;
        assert_eq!(test262.jobs, 1);
        assert_eq!(test262.harness, PathBuf::from("test262/harness"));
        Ok(())
    }

    #[test]
    fn parses_filters_limits_and_jobs() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_args(&args(&[
            "--out",
            "out.json",
            "--repeat",
            "3",
            "--wpt",
            "wpt",
            "--wpt-filter",
            "dom/traversal",
            "--wpt-limit",
            "7",
            "--test262",
            "t262",
            "--harness",
            "harness",
            "--test262-filter",
            "language/expressions",
            "--test262-limit",
            "11",
            "--jobs",
            "2",
        ]))?;
        assert_eq!(parsed.repeat, 3);
        let wpt = parsed.wpt.ok_or("wpt selection")?;
        assert_eq!(wpt.filter.as_deref(), Some("dom/traversal"));
        assert_eq!(wpt.limit, Some(7));
        let test262 = parsed.test262.ok_or("test262 selection")?;
        assert_eq!(test262.filter.as_deref(), Some("language/expressions"));
        assert_eq!(test262.limit, Some(11));
        assert_eq!(test262.jobs, 2);
        Ok(())
    }

    #[test]
    fn rejects_unusable_counts_and_orphan_flags() {
        for (flag, value) in [("--repeat", "1"), ("--repeat", "x")] {
            assert_eq!(
                parse_args(&args(&["--out", "out.json", "--wpt", "wpt", flag, value])).err(),
                Some(format!("{flag} must be an integer >= 2"))
            );
        }
        assert_eq!(
            parse_args(&args(&[
                "--out",
                "out.json",
                "--test262",
                "t262",
                "--harness",
                "harness",
                "--test262-limit",
                "0"
            ]))
            .err(),
            Some("--test262-limit must be an integer >= 1".to_owned())
        );
        assert_eq!(
            parse_args(&args(&[
                "--out",
                "out.json",
                "--test262",
                "t262",
                "--harness",
                "harness",
                "--jobs",
                "0"
            ]))
            .err(),
            Some("--jobs must be an integer >= 1".to_owned())
        );
        assert_eq!(
            parse_args(&args(&[
                "--out",
                "out.json",
                "--wpt",
                "wpt",
                "--harness",
                "harness"
            ]))
            .err(),
            Some("Test262 options require --test262".to_owned())
        );
        assert_eq!(
            parse_args(&args(&[
                "--out",
                "out.json",
                "--wpt-filter",
                "dom",
                "--wpt",
                "wpt"
            ]))
            .err(),
            None
        );
        assert_eq!(
            parse_args(&args(&["--out", "out.json", "--test262", "t262"])).err(),
            Some("--test262 requires --harness".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "out.json", "--wpt"])).err(),
            Some("missing value for --wpt".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "out.json", "--bogus", "x"])).err(),
            Some("unknown option --bogus".to_owned())
        );
    }
}
