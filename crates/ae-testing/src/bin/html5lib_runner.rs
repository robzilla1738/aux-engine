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
    AeHtmlTokenizerExecutor, AeHtmlTreeBuilderExecutor, TokenizerCaseStatus, TreeCaseStatus,
    TreeRunOptions, load_tokenizer_test, load_tree_construction_dat,
    run_tokenizer_cases_with_source, run_tree_construction_cases_with_source,
};
use ae_testing::receipt::{
    CorpusInfo, EmitReceiptParams, GitState, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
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
    tree_mode: bool,
    tree_only: bool,
}

fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut out = None;
    let mut limit = None;
    let mut filter = None;
    let mut tree_mode = false;
    let mut tree_only = false;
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
            "--tree" => {
                tree_mode = true;
            }
            "--tree-only" => {
                tree_only = true;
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
        tree_mode,
        tree_only,
    })
}

#[allow(clippy::too_many_lines)]
fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let parsed = parse_args(&args)?;
    let git_state =
        probe_git(Path::new(".")).map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let tests = parsed.tests;
    let out = parsed.out;
    let limit = parsed.limit;
    let filter = parsed.filter;
    let tree_mode = parsed.tree_mode;

    let mut files = Vec::new();
    collect_test_files(&tests, &mut files)?;
    files.sort();
    if let Some(filter) = &filter {
        files.retain(|path| path.display().to_string().contains(filter.as_str()));
    }

    if tree_mode {
        return run_tree_mode(
            &files,
            limit,
            filter.as_deref(),
            parsed.tree_only,
            &out,
            &args,
            started_at,
            git_state,
        );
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
    let mut reconciled = 0usize;
    let mut reconciled_cases: Vec<String> = Vec::new();

    'files: for file in &files {
        if file.extension().is_none_or(|ext| ext != "test") {
            continue;
        }
        let cases =
            load_tokenizer_test(file).map_err(|err| format!("load {}: {err}", file.display()))?;
        let report =
            run_tokenizer_cases_with_source(&cases, &executor, &file.display().to_string());
        total_runs += report.total_runs;
        matched += report.matched;
        reconciled += report.reconciled;
        reconciled_cases.extend(
            report
                .reconciled_cases
                .iter()
                .map(|entry| format!("{}: {entry}", file.display())),
        );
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
        ReportCounts {
            total_runs,
            matched,
            token_mismatches,
            error_mismatches,
            harness_errors,
            diagnostics_ignored: 0,
            reconciled,
        },
        &per_file,
        &first_failures,
        &reconciled_cases,
    );

    let ended_at = now_rfc3339_utc();
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(&out, &report).map_err(|err| format!("write {}: {err}", out.display()))?;
    emit_html5lib_receipt(
        &out,
        "html5lib/tokenizer",
        total_runs,
        matched,
        harness_errors,
        limit.is_some() || filter.is_some(),
        limit,
        filter.as_deref(),
        false,
        &args,
        started_at,
        ended_at,
        git_state,
    )?;
    let _ = writeln!(
        std::io::stdout().lock(),
        "html5lib tokenizer: {matched}/{total_runs} matched ({token_mismatches} token, {error_mismatches} error, {harness_errors} harness, {reconciled} reconciled)"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_tree_mode(
    files: &[PathBuf],
    limit: Option<usize>,
    filter: Option<&str>,
    tree_only: bool,
    out: &Path,
    args: &[String],
    started_at: String,
    git_state: GitState,
) -> Result<(), String> {
    let executor = AeHtmlTreeBuilderExecutor::new();
    let options = TreeRunOptions {
        compare_parse_errors: !tree_only,
    };
    let mut total = 0usize;
    let mut matched = 0usize;
    let mut tree_mismatches = 0usize;
    let mut error_mismatches = 0usize;
    let mut count_mismatches = 0usize;
    let mut harness_errors = 0usize;
    let mut diagnostics_ignored = 0usize;
    let mut reconciled = 0usize;
    let mut reconciled_cases: Vec<String> = Vec::new();
    let mut first_failures: Vec<String> = Vec::new();
    let mut cases_seen = 0usize;
    let mut per_file = Vec::new();

    'files: for file in files {
        if file.extension().is_none_or(|ext| ext != "dat") {
            continue;
        }
        let cases = load_tree_construction_dat(file)
            .map_err(|err| format!("load {}: {err}", file.display()))?;
        let report = run_tree_construction_cases_with_source(
            &cases,
            &executor,
            options,
            &file.display().to_string(),
        );
        total += report.total_runs;
        matched += report.matched;
        diagnostics_ignored += report.diagnostics_mismatched;
        reconciled += report.reconciled;
        reconciled_cases.extend(
            report
                .reconciled_cases
                .iter()
                .map(|entry| format!("{}: {entry}", file.display())),
        );
        cases_seen += cases.len();
        for failure in &report.failures {
            match &failure.status {
                TreeCaseStatus::TreeMismatch { .. } => tree_mismatches += 1,
                TreeCaseStatus::ParseErrorMismatch { .. } => error_mismatches += 1,
                TreeCaseStatus::ParseErrorCountMismatch { .. } => count_mismatches += 1,
                TreeCaseStatus::HarnessError(_) => harness_errors += 1,
                TreeCaseStatus::Match => {}
            }
            if first_failures.len() < 500 {
                first_failures.push(format!(
                    "{}:{} scripting={}: {:?}",
                    file.display(),
                    failure.case_index,
                    failure.scripting_enabled,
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
        ReportCounts {
            total_runs: total,
            matched,
            token_mismatches: tree_mismatches,
            error_mismatches: error_mismatches + count_mismatches,
            harness_errors,
            diagnostics_ignored,
            reconciled,
        },
        &per_file,
        &first_failures,
        &reconciled_cases,
    );
    let ended_at = now_rfc3339_utc();
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(out, &report).map_err(|err| format!("write {}: {err}", out.display()))?;
    emit_html5lib_receipt(
        out,
        "html5lib/tree",
        total,
        matched,
        harness_errors,
        limit.is_some() || filter.is_some() || tree_only,
        limit,
        filter,
        tree_only,
        args,
        started_at,
        ended_at,
        git_state,
    )?;
    let _ = writeln!(
        std::io::stdout().lock(),
        "html5lib tree: {matched}/{total} matched ({tree_mismatches} tree, {error_mismatches} error, {count_mismatches} count, {harness_errors} harness, {diagnostics_ignored} diagnostics ignored, {reconciled} reconciled)"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_html5lib_receipt(
    out: &Path,
    gate: &str,
    total_runs: usize,
    matched: usize,
    harness_errors: usize,
    is_subset: bool,
    limit: Option<usize>,
    filter: Option<&str>,
    tree_only: bool,
    args: &[String],
    started_at: String,
    ended_at: String,
    git_state: GitState,
) -> Result<(), String> {
    let total = u64::try_from(total_runs).unwrap_or(0);
    let pass = u64::try_from(matched).unwrap_or(0);
    let error = u64::try_from(harness_errors).unwrap_or(0);
    let fail = total.saturating_sub(pass).saturating_sub(error);
    let counts = ReceiptCounts::from_buckets(pass, fail, error, 0, 0, 0, 0, 0)
        .map_err(|err| err.to_string())?;
    let expression = is_subset.then(|| {
        format!(
            "filter={} limit={} tree_only={tree_only}",
            filter.unwrap_or("none"),
            limit.map_or_else(|| "none".to_owned(), |n| n.to_string())
        )
    });
    write_receipt_for_report(
        out,
        EmitReceiptParams {
            gate: gate.to_owned(),
            argv: args.to_vec(),
            started_at,
            ended_at,
            corpus: CorpusInfo::named("html5lib-tests"),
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
    .map_err(|err| err.to_string())?;
    Ok(())
}

#[derive(Clone, Copy)]
struct ReportCounts {
    total_runs: usize,
    matched: usize,
    token_mismatches: usize,
    error_mismatches: usize,
    harness_errors: usize,
    diagnostics_ignored: usize,
    reconciled: usize,
}

fn render_json_report(
    counts: ReportCounts,
    per_file: &[String],
    first_failures: &[String],
    reconciled_cases: &[String],
) -> String {
    use std::fmt::Write as _;
    let ReportCounts {
        total_runs,
        matched,
        token_mismatches,
        error_mismatches,
        harness_errors,
        diagnostics_ignored,
        reconciled,
    } = counts;
    let mut report = String::from("{\n");
    let _ = write!(
        report,
        "  \"totalRuns\": {total_runs},\n  \"matched\": {matched},\n  \"tokenMismatches\": {token_mismatches},\n  \"errorMismatches\": {error_mismatches},\n  \"harnessErrors\": {harness_errors},\n  \"diagnosticsIgnored\": {diagnostics_ignored},\n  \"reconciled\": {reconciled},\n  \"files\": [\n"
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
    report.push_str("  ],\n  \"reconciledCases\": [\n");
    for (index, line) in reconciled_cases.iter().enumerate() {
        let _ = writeln!(
            report,
            "    \"{}\"{}",
            line.replace('\\', "\\\\").replace('"', "\\\""),
            if index + 1 == reconciled_cases.len() {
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
        } else if path
            .extension()
            .is_some_and(|ext| ext == "test" || ext == "dat")
        {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_rejects_missing_tests_or_unknown_flags() {
        assert!(parse_args(&["html5lib_runner".to_owned()]).is_err());
        assert!(
            parse_args(&[
                "html5lib_runner".to_owned(),
                "--tests".to_owned(),
                "a".to_owned(),
                "--out".to_owned(),
                "b".to_owned(),
                "--bogus".to_owned(),
            ])
            .is_err()
        );
    }

    #[test]
    fn render_json_report_keeps_all_counts_explicit() {
        let json = render_json_report(
            ReportCounts {
                total_runs: 10,
                matched: 7,
                token_mismatches: 2,
                error_mismatches: 0,
                harness_errors: 1,
                diagnostics_ignored: 0,
                reconciled: 0,
            },
            &["a.test: 7/10 matched".to_owned()],
            &["a.test:0: mismatch".to_owned()],
            &[],
        );
        assert!(json.contains("\"totalRuns\": 10"));
        assert!(json.contains("\"matched\": 7"));
        assert!(json.contains("\"tokenMismatches\": 2"));
        assert!(json.contains("\"harnessErrors\": 1"));
    }
}
