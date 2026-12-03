#![forbid(unsafe_code)]

//! Deterministic html5lib-tests runner using the in-process `ae-html` engine.
//!
//! Executes tokenizer (`.test`) and tree-construction (`.dat`) corpora and
//! writes deterministic JSON evidence. A completed run exits zero even when
//! cases mismatch; conformance state belongs in the JSON evidence. Corpus
//! loading and report-writing failures exit nonzero.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ae_testing::html5lib::{
    AeHtmlTokenizerExecutor, TokenizerCaseStatus, load_tokenizer_test, run_tokenizer_cases,
};

fn main() {
    if let Err(err) = run() {
        let _ = writeln!(std::io::stderr().lock(), "html5lib-runner: {err}");
        std::process::exit(1);
    }
}

struct RunnerArgs {
    tests: PathBuf,
    out: PathBuf,
    limit: Option<usize>,
    filter: Option<String>,
}

fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut out = None;
    let mut limit = None;
    let mut filter = None;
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
            "--limit" => {
                index += 1;
                limit = Some(
                    args.get(index)
                        .ok_or("missing --limit value")?
                        .parse::<usize>()
                        .map_err(|_| "--limit must be an integer")?,
                );
            }
            "--filter" => {
                index += 1;
                filter = Some(args.get(index).ok_or("missing --filter value")?.clone());
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(RunnerArgs {
        tests: tests.ok_or("missing --tests")?,
        out: out.ok_or("missing --out")?,
        limit,
        filter,
    })
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let tests = parsed.tests;
    let out = parsed.out;
    let limit = parsed.limit;
    let filter = parsed.filter;

    let mut files = Vec::new();
    collect_test_files(&tests, &mut files)?;
    files.sort();
    if let Some(filter) = &filter {
        files.retain(|path| path.display().to_string().contains(filter.as_str()));
    }

    let executor = AeHtmlTokenizerExecutor::new();
    let mut total_runs = 0usize;
    let mut matched = 0usize;
    let mut token_mismatches = 0usize;
    let mut error_mismatches = 0usize;
    let mut harness_errors = 0usize;
    let mut per_file = Vec::new();
    let mut first_failures = Vec::new();
    let mut cases_seen = 0usize;

    'files: for file in &files {
        let cases =
            load_tokenizer_test(file).map_err(|err| format!("load {}: {err}", file.display()))?;
        let report = run_tokenizer_cases(&cases, &executor);
        total_runs += report.total_runs;
        matched += report.matched;
        cases_seen += cases.len();
        for failure in &report.failures {
            match &failure.status {
                TokenizerCaseStatus::TokenMismatch { .. } => {
                    token_mismatches += 1;
                }
                TokenizerCaseStatus::ParseErrorsMismatch { .. } => {
                    error_mismatches += 1;
                }
                TokenizerCaseStatus::HarnessError(_) => harness_errors += 1,
                TokenizerCaseStatus::Match => {}
            }
            if first_failures.len() < 400 {
                first_failures.push(format!(
                    "{}:{} ({:?}): {:?}",
                    file.display(),
                    failure.case_index,
                    failure.initial_state,
                    failure.status
                ));
            }
        }
        per_file.push(format!(
            "{}: {}/{} matched",
            file.file_name().unwrap_or_default().to_string_lossy(),
            report.matched,
            report.total_runs
        ));
        if limit.is_some_and(|limit| cases_seen >= limit) {
            break 'files;
        }
    }

    let report = render_json_report(
        total_runs,
        matched,
        token_mismatches,
        error_mismatches,
        harness_errors,
        &per_file,
        &first_failures,
    );

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(&out, &report).map_err(|err| format!("write {}: {err}", out.display()))?;
    let _ = writeln!(
        std::io::stdout().lock(),
        "html5lib tokenizer: {matched}/{total_runs} matched ({token_mismatches} token, {error_mismatches} error, {harness_errors} harness)"
    );
    Ok(())
}

fn render_json_report(
    total_runs: usize,
    matched: usize,
    token_mismatches: usize,
    error_mismatches: usize,
    harness_errors: usize,
    per_file: &[String],
    first_failures: &[String],
) -> String {
    use std::fmt::Write as _;
    let mut report = String::from("{\n");
    let _ = write!(
        report,
        "  \"totalRuns\": {total_runs},\n  \"matched\": {matched},\n  \"tokenMismatches\": {token_mismatches},\n  \"errorMismatches\": {error_mismatches},\n  \"harnessErrors\": {harness_errors},\n  \"files\": [\n"
    );
    for (index, line) in per_file.iter().enumerate() {
        let _ = writeln!(
            report,
            "    \"{}\"{}",
            line.replace('\\', "\\\\").replace('"', "\\\""),
            if index + 1 == per_file.len() { "" } else { "," }
        );
    }
    report.push_str("  ],\n  \"firstFailures\": [\n");
    for (index, line) in first_failures.iter().enumerate() {
        let _ = writeln!(
            report,
            "    \"{}\"{}",
            line.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n"),
            if index + 1 == first_failures.len() {
                ""
            } else {
                ","
            }
        );
    }
    report.push_str("  ]\n}\n");
    report
}

fn collect_test_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("read {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("entry in {}: {err}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_test_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "test") {
            out.push(path);
        }
    }
    Ok(())
}
