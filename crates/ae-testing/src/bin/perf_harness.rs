#![forbid(unsafe_code)]

//! Local deterministic performance harness for the shell, JavaScript, and DOM.
//!
//! Runs the engine-owned Speedometer-like workload from [`ae_testing::perf`],
//! writes a deterministic JSON report (per-scenario ops/sec, p50/p99 latency,
//! and raw samples), and can ratchet the run against a recorded baseline. A
//! blocked ratchet exits nonzero after both documents are written, so CI keeps
//! its evidence. Argument, I/O, and harness failures also exit nonzero;
//! performance *state* lives in the JSON.
//!
//! Usage:
//! `perf_harness --out <json> [--iterations N] [--warmup N]`
//! `             [--baseline-out <json>]`
//! `             [--baseline <json> --ratchet-out <json>]`
//!
//! Record and ratchet on the same machine class: this harness covers the local
//! deterministic workload, not Speedometer 3.x parity with shipping browsers
//! (SPEC §23's pinned perf lab owns that claim).

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use ae_testing::perf::{
    PerfRatchetConfig, PerfReport, PerfRunOptions, compare_ratchet, local_workload, parse_report,
    ratchet_json, report_json, run_workload,
};
use ae_testing::receipt::{
    CorpusInfo, DesignInfo, EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind,
    now_rfc3339_utc, probe_git, write_receipt_for_report,
};

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "perf-harness: {message}");
        std::process::exit(1);
    }
}

struct HarnessArgs {
    out: PathBuf,
    options: PerfRunOptions,
    baseline_out: Option<PathBuf>,
    baseline: Option<PathBuf>,
    ratchet_out: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<HarnessArgs, String> {
    let mut out = None;
    let mut iterations = PerfRunOptions::default().iterations;
    let mut warmup = PerfRunOptions::default().warmup;
    let mut baseline_out = None;
    let mut baseline = None;
    let mut ratchet_out = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                index += 1;
                out = Some(PathBuf::from(args.get(index).ok_or("missing --out value")?));
            }
            "--iterations" => {
                index += 1;
                iterations = parse_count(
                    args.get(index).ok_or("missing --iterations value")?,
                    "--iterations",
                )?;
            }
            "--warmup" => {
                index += 1;
                warmup = parse_usize(args.get(index).ok_or("missing --warmup value")?, "--warmup")?;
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
    Ok(HarnessArgs {
        out: out.ok_or("missing --out")?,
        options: PerfRunOptions { iterations, warmup },
        baseline_out,
        baseline,
        ratchet_out,
    })
}

fn parse_count(value: &str, flag: &str) -> Result<usize, String> {
    let count = parse_usize(value, flag)?;
    if count == 0 {
        return Err(format!("{flag} must be a positive integer"));
    }
    Ok(count)
}

fn parse_usize(value: &str, flag: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("{flag} must be a non-negative integer"))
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
    let git_state = probe_git(std::path::Path::new("."))
        .map_err(|error| format!("probe git state: {error}"))?;
    let started_at = now_rfc3339_utc();
    let workload = local_workload();
    let report = run_workload(&workload, parsed.options).map_err(|error| error.to_string())?;
    let ended_at = now_rfc3339_utc();
    write_json(&parsed.out, &report_json(&report))?;
    let counts = ReceiptCounts::from_buckets(
        u64::try_from(report.scenarios.len()).unwrap_or(0),
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    )
    .map_err(|error| error.to_string())?;
    write_receipt_for_report(
        &parsed.out,
        EmitReceiptParams {
            gate: "perf/local-workload".to_owned(),
            argv: args,
            started_at,
            ended_at,
            corpus: CorpusInfo::named("local-workload"),
            selection: SelectionInfo {
                kind: SelectionKind::Full,
                expression: None,
                inventory_count: Some(counts.total),
            },
            counts,
            tolerance: ae_specgen::JsonValue::Null,
            timeout_ms: None,
            process_model: "in-process".to_owned(),
            reference: None,
            design: Some(DesignInfo {
                runs: Some(u64::try_from(parsed.options.iterations).unwrap_or(1)),
                launches: Some(1),
                order: Some("fixed".to_owned()),
                seed: None,
            }),
            estimate: None,
            aa: None,
            git_state: Some(git_state),
        },
    )
    .map_err(|error| error.to_string())?;
    if let Some(path) = &parsed.baseline_out {
        write_json(path, &report_json(&report))?;
    }

    let mut blocked = None;
    if let Some(path) = &parsed.baseline {
        let source = fs::read_to_string(path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let baseline = parse_report(&source).map_err(|error| error.to_string())?;
        let outcome = compare_ratchet(&baseline, &report, PerfRatchetConfig::default())
            .map_err(|error| error.to_string())?;
        let ratchet_path = parsed
            .ratchet_out
            .as_ref()
            .ok_or("--baseline requires --ratchet-out")?;
        write_json(ratchet_path, &ratchet_json(&outcome))?;
        let _ = writeln!(
            std::io::stdout().lock(),
            "perf ratchet: {} regressions, {} violations{}",
            outcome.regressions.len(),
            outcome.violations.len(),
            if outcome.is_clean() { "" } else { " (blocked)" }
        );
        if !outcome.is_clean() {
            blocked = Some(format!(
                "ratchet blocked: {} regressions, {} violations",
                outcome.regressions.len(),
                outcome.violations.len()
            ));
        }
    }

    print_summary(&report);
    if let Some(message) = blocked {
        return Err(message);
    }
    Ok(())
}

fn print_summary(report: &PerfReport) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(
        stdout,
        "perf: {}, {} scenarios, {} iterations, {} warmup",
        report.workload,
        report.scenarios.len(),
        report.iterations,
        report.warmup
    );
    for scenario in &report.scenarios {
        let _ = writeln!(
            stdout,
            "  {:<16} {:>6} ops/iter {:>14.1} ops/s  p50 {:>8}  p99 {:>8}",
            scenario.name,
            scenario.operations_per_iteration,
            scenario.ops_per_sec,
            micros(scenario.p50_ns),
            micros(scenario.p99_ns)
        );
    }
    let _ = writeln!(
        stdout,
        "  {:<16} {:>6} ops/iter {:>14.1} ops/s  p50 {:>8}  p99 {:>8}",
        "total",
        report.totals.operations,
        report.totals.ops_per_sec,
        micros(report.totals.p50_ns),
        micros(report.totals.p99_ns)
    );
}

fn micros(nanoseconds: f64) -> String {
    format!("{:.1}us", nanoseconds / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let mut values = vec!["perf_harness".to_owned()];
        values.extend(extra.iter().map(|value| (*value).to_owned()));
        values
    }

    #[test]
    fn requires_out_and_parses_counts() -> Result<(), String> {
        assert_eq!(
            parse_args(&args(&[])).err(),
            Some("missing --out".to_owned())
        );
        let parsed = parse_args(&args(&[
            "--out",
            "out/perf.json",
            "--iterations",
            "3",
            "--warmup",
            "1",
            "--baseline-out",
            "out/baseline.json",
        ]))?;
        assert_eq!(parsed.out, PathBuf::from("out/perf.json"));
        assert_eq!(parsed.options.iterations, 3);
        assert_eq!(parsed.options.warmup, 1);
        assert_eq!(
            parsed.baseline_out,
            Some(PathBuf::from("out/baseline.json"))
        );
        assert_eq!(parsed.baseline, None);
        assert_eq!(parsed.ratchet_out, None);
        Ok(())
    }

    #[test]
    fn defaults_to_seven_iterations_and_two_warmup() -> Result<(), String> {
        let parsed = parse_args(&args(&["--out", "perf.json"]))?;
        assert_eq!(parsed.options, PerfRunOptions::default());
        Ok(())
    }

    #[test]
    fn rejects_conflicting_or_orphan_ratchet_flags() {
        assert_eq!(
            parse_args(&args(&[
                "--out",
                "perf.json",
                "--baseline",
                "b.json",
                "--baseline-out",
                "new.json",
                "--ratchet-out",
                "r.json",
            ]))
            .err(),
            Some("--baseline and --baseline-out are mutually exclusive".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "perf.json", "--baseline", "b.json",])).err(),
            Some("--baseline requires --ratchet-out".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "perf.json", "--ratchet-out", "r.json",])).err(),
            Some("--ratchet-out requires --baseline".to_owned())
        );
    }

    #[test]
    fn rejects_unknown_arguments_and_bad_counts() {
        assert_eq!(
            parse_args(&args(&["--out", "perf.json", "--bogus", "x"])).err(),
            Some("unknown argument '--bogus'".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "perf.json", "--iterations", "0"])).err(),
            Some("--iterations must be a positive integer".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out", "perf.json", "--iterations", "-1"])).err(),
            Some("--iterations must be a non-negative integer".to_owned())
        );
        assert_eq!(
            parse_args(&args(&["--out"])).err(),
            Some("missing --out value".to_owned())
        );
    }

    #[test]
    fn human_summary_uses_microseconds() {
        assert_eq!(micros(1500.0), "1.5us");
    }
}
