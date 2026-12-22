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
    RunOptions, WptServeRunOptions, baseline_json, compare_ratchet, parse_baseline, ratchet_json,
    report_json, run, run_wptserve,
};
use ae_testing::wpt_server::WptServeConfig;

fn main() {
    if let Err(message) = execute() {
        let _ = writeln!(std::io::stderr().lock(), "wpt-dom-runner: {message}");
        std::process::exit(1);
    }
}

#[allow(clippy::struct_excessive_bools)]
struct RunnerArgs {
    tests: Option<PathBuf>,
    wptserve_url: Option<String>,
    wptserve_http_port: Option<u16>,
    wptserve_http_alt_port: Option<u16>,
    wptserve_https_port: Option<u16>,
    wptserve_https_alt_port: Option<u16>,
    wptserve_h2_port: Option<u16>,
    wptserve_ca: Option<PathBuf>,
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

fn parse_port(args: &[String], index: usize, flag: &str) -> Result<u16, String> {
    args.get(index)
        .ok_or_else(|| format!("missing {flag} value"))?
        .parse::<u16>()
        .map_err(|_| format!("{flag} must be a valid TCP port"))
}

#[allow(clippy::too_many_lines)]
fn parse_args(args: &[String]) -> Result<RunnerArgs, String> {
    let mut tests = None;
    let mut wptserve_url = None;
    let mut wptserve_http_port = None;
    let mut wptserve_http_alt_port = None;
    let mut wptserve_tls_port = None;
    let mut wptserve_tls_alt_port = None;
    let mut wptserve_h2_port = None;
    let mut wptserve_ca = None;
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
            "--wptserve-url" => {
                index += 1;
                wptserve_url = Some(
                    args.get(index)
                        .ok_or("missing --wptserve-url value")?
                        .clone(),
                );
            }
            "--wptserve-http-port" => {
                index += 1;
                wptserve_http_port = Some(parse_port(args, index, "--wptserve-http-port")?);
            }
            "--wptserve-http-alt-port" => {
                index += 1;
                wptserve_http_alt_port = Some(parse_port(args, index, "--wptserve-http-alt-port")?);
            }
            "--wptserve-https-port" => {
                index += 1;
                wptserve_tls_port = Some(parse_port(args, index, "--wptserve-https-port")?);
            }
            "--wptserve-https-alt-port" => {
                index += 1;
                wptserve_tls_alt_port = Some(parse_port(args, index, "--wptserve-https-alt-port")?);
            }
            "--wptserve-h2-port" => {
                index += 1;
                wptserve_h2_port = Some(parse_port(args, index, "--wptserve-h2-port")?);
            }
            "--wptserve-ca" => {
                index += 1;
                wptserve_ca = Some(PathBuf::from(
                    args.get(index).ok_or("missing --wptserve-ca value")?,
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
    if tests.is_none() && wptserve_url.is_none() {
        return Err("missing --tests".to_owned());
    }
    if tests.is_some() && wptserve_url.is_some() {
        return Err("--tests and --wptserve-url are mutually exclusive".to_owned());
    }
    if wptserve_url.is_some()
        && (wptserve_http_port.is_none()
            || wptserve_tls_port.is_none()
            || wptserve_h2_port.is_none()
            || wptserve_ca.is_none())
    {
        return Err(
            "--wptserve-url requires --wptserve-http-port, --wptserve-https-port, --wptserve-h2-port, and --wptserve-ca"
                .to_owned(),
        );
    }
    Ok(RunnerArgs {
        tests,
        wptserve_url,
        wptserve_http_port,
        wptserve_http_alt_port,
        wptserve_https_port: wptserve_tls_port,
        wptserve_https_alt_port: wptserve_tls_alt_port,
        wptserve_h2_port,
        wptserve_ca,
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
    let is_wptserve = parsed.wptserve_url.is_some();
    let report = if let Some(url) = parsed.wptserve_url {
        let http_port = parsed
            .wptserve_http_port
            .ok_or("missing --wptserve-http-port")?;
        let tls_port = parsed
            .wptserve_https_port
            .ok_or("missing --wptserve-https-port")?;
        let h2_port = parsed
            .wptserve_h2_port
            .ok_or("missing --wptserve-h2-port")?;
        let ca_cert_pem = parsed.wptserve_ca.ok_or("missing --wptserve-ca")?;
        run_wptserve(&WptServeRunOptions {
            url,
            server: WptServeConfig {
                http_port,
                http_alt_port: parsed.wptserve_http_alt_port.unwrap_or(http_port),
                https_port: tls_port,
                https_alt_port: parsed.wptserve_https_alt_port.unwrap_or(tls_port),
                h2_port,
                ca_cert_pem,
            },
            corpus_root: parsed.corpus_root,
            fuel: parsed.fuel,
        })
        .map_err(|error| error.to_string())?
    } else {
        let tests = parsed.tests.ok_or("missing --tests")?;
        run(&RunOptions {
            tests,
            corpus_root: parsed.corpus_root,
            filter: parsed.filter.clone(),
            limit: parsed.limit,
            top_level_only: parsed.top_level_only,
            testharness_only: parsed.testharness_only,
            fuel: parsed.fuel,
        })
        .map_err(|error| error.to_string())?
    };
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
    let is_subset = is_wptserve
        || parsed.filter.is_some()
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
        assert_eq!(parsed.tests, Some(PathBuf::from("corpus/dom")));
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
