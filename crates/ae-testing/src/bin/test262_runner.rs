#![forbid(unsafe_code)]

//! Deterministic upstream-capable Test262 runner using in-process `ae-js-vm` realms.
//!
//! A completed run exits zero after writing its report even when tests fail or expose missing
//! engine tiers/capabilities; conformance state belongs in the deterministic JSON evidence.
//! Command-line, corpus-loading, harness-loading, and report-writing failures exit nonzero.

use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ae_testing::test262::{
    Test262Case, Test262Tier, Test262Tier0Oracle, collect_test262_files, load_test262_case,
    load_test262_cases, run_test262_tier_matrix_parallel, test262_parity_matrix_json,
};
use ae_testing::test262_vm::AeJsVmTest262Executor;

fn main() {
    if let Err(err) = run() {
        let _ = writeln!(std::io::stderr().lock(), "test262-runner: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().collect();
    let options = RunnerOptions::parse(&args)?;
    let executor = AeJsVmTest262Executor::new(&options.harness).map_err(|err| err.message)?;
    let cases = load_selected_cases(&options)?;
    let started = std::time::Instant::now();
    let mut matrix =
        run_test262_tier_matrix_parallel(&cases, &executor, options.jobs, &options.tiers);
    if let Some(oracle_path) = &options.tier0_oracle {
        let text = fs::read_to_string(oracle_path)
            .map_err(|err| format!("read tier0 oracle {}: {err}", oracle_path.display()))?;
        let oracle = Test262Tier0Oracle::parse(&text)
            .map_err(|err| format!("parse tier0 oracle {}: {err}", oracle_path.display()))?;
        matrix.apply_tier0_oracle(&oracle);
    }
    let elapsed = started.elapsed();
    if let Some(parent) = options.out.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    fs::write(&options.out, test262_parity_matrix_json(&matrix))
        .map_err(|err| format!("write {}: {err}", options.out.display()))?;
    if let Some(oracle_path) = &options.tier0_oracle_out {
        let oracle = matrix.tier0_oracle();
        if let Some(parent) = oracle_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        fs::write(oracle_path, oracle.to_lines())
            .map_err(|err| format!("write {}: {err}", oracle_path.display()))?;
    }
    let _ = writeln!(
        std::io::stderr().lock(),
        "test262-runner: {} cases, tiers {:?}, {} in {:.1}s",
        matrix.cases.len(),
        options
            .tiers
            .iter()
            .map(|tier| tier.report_label())
            .collect::<Vec<_>>(),
        options.out.display(),
        elapsed.as_secs_f64()
    );
    // Per-tier counters on stderr so a run is self-describing without opening
    // the JSON. Tier 1 separates the two compiled paths (`emitted`, `osr`).
    let mut lines = String::new();
    for tier in &options.tiers {
        let Some(summary) = matrix.tier_summaries.get(tier) else {
            continue;
        };
        let line = format!(
            "  {}: passed {}/{} emitted {} osr {} deoptimized {} unavailable {} harness_errors {}\n",
            tier.report_label(),
            summary.passed,
            summary.total,
            summary.emitted,
            summary.osr,
            summary.deoptimized,
            summary.unavailable,
            summary.harness_errors
        );
        lines.push_str(&line);
    }
    let osr = format!(
        "  loop-osr: cases {} entries {} iterations {} emulated {} deopts {}\n",
        matrix.osr.cases_with_compiled_entries,
        matrix.osr.compiled_entries,
        matrix.osr.compiled_iterations,
        matrix.osr.emulated_iterations,
        matrix.osr.deopts
    );
    lines.push_str(&osr);
    let _ = std::io::stderr().lock().write_all(lines.as_bytes());
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunnerOptions {
    tests: PathBuf,
    harness: PathBuf,
    out: PathBuf,
    limit: Option<usize>,
    skip: usize,
    filter: Option<String>,
    exclude: Option<String>,
    jobs: usize,
    tiers: Vec<Test262Tier>,
    tier0_oracle: Option<PathBuf>,
    tier0_oracle_out: Option<PathBuf>,
}

impl RunnerOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut tests = None;
        let mut harness = None;
        let mut out = None;
        let mut limit = None;
        let mut skip = 0usize;
        let mut filter = None;
        let mut exclude = None;
        let mut jobs = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let mut tiers = Test262Tier::ALL.to_vec();
        let mut tier0_oracle = None;
        let mut tier0_oracle_out = None;
        let mut index = 1;
        while index < args.len() {
            let name = args[index].as_str();
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("missing value for {name}"))?;
            match name {
                "--tests" => tests = Some(PathBuf::from(value)),
                "--harness" => harness = Some(PathBuf::from(value)),
                "--out" => out = Some(PathBuf::from(value)),
                "--limit" => {
                    let parsed = value
                        .parse::<usize>()
                        .map_err(|_| "--limit must be a positive integer".to_owned())?;
                    if parsed == 0 {
                        return Err("--limit must be a positive integer".to_owned());
                    }
                    limit = Some(parsed);
                }
                "--skip" => {
                    skip = value
                        .parse::<usize>()
                        .map_err(|_| "--skip must be a non-negative integer".to_owned())?;
                }
                "--filter" => filter = Some(value.clone()),
                "--exclude" => exclude = Some(value.clone()),
                "--jobs" => {
                    let parsed = value
                        .parse::<usize>()
                        .map_err(|_| "--jobs must be a positive integer".to_owned())?;
                    if parsed == 0 {
                        return Err("--jobs must be a positive integer".to_owned());
                    }
                    jobs = parsed;
                }
                "--tier" => {
                    tiers = match value.as_str() {
                        "all" => Test262Tier::ALL.to_vec(),
                        "0" | "tier0" => vec![Test262Tier::Tier0Interpreter],
                        "1" | "tier1" => vec![Test262Tier::Tier1BaselineJit],
                        "2" | "tier2" => vec![Test262Tier::Tier2FastOptimizingJit],
                        "3" | "tier3" => vec![Test262Tier::Tier3PeakOptimizingCompiler],
                        other => {
                            return Err(format!(
                                "--tier must be all, 0, 1, 2, or 3 (got '{other}')"
                            ));
                        }
                    };
                }
                "--tier0-oracle" => tier0_oracle = Some(PathBuf::from(value)),
                "--tier0-oracle-out" => tier0_oracle_out = Some(PathBuf::from(value)),
                _ if name.starts_with('-') => return Err(format!("unknown option {name}")),
                _ => return Err(format!("unexpected positional argument {name}")),
            }
            index += 2;
        }
        let usage = || {
            "usage: test262_runner --tests PATH --harness PATH --out FILE [--limit N] [--filter TEXT] [--exclude TEXT] [--jobs N] [--tier all|0|1|2|3] [--tier0-oracle FILE] [--tier0-oracle-out FILE]"
                .to_owned()
        };
        // The oracle is derived from Tier 0 rows, so writing one from a run that
        // never executes Tier 0 would silently produce an empty file.
        if tier0_oracle_out.is_some() && !tiers.contains(&Test262Tier::Tier0Interpreter) {
            return Err("--tier0-oracle-out needs a run that includes tier 0".to_owned());
        }
        Ok(Self {
            tests: tests.ok_or_else(usage)?,
            harness: harness.ok_or_else(usage)?,
            out: out.ok_or_else(usage)?,
            limit,
            skip,
            filter,
            exclude,
            jobs,
            tiers,
            tier0_oracle,
            tier0_oracle_out,
        })
    }
}

fn load_selected_cases(options: &RunnerOptions) -> Result<Vec<Test262Case>, String> {
    let tests = &options.tests;
    let metadata = fs::metadata(tests)
        .map_err(|err| format!("inspect tests path {}: {err}", tests.display()))?;
    if metadata.is_file() {
        let root = tests
            .parent()
            .ok_or_else(|| format!("tests file {} has no parent directory", tests.display()))?;
        let case = load_test262_case(tests, root)
            .map_err(|err| format!("load {}: {err}", tests.display()))?;
        if options
            .filter
            .as_ref()
            .is_some_and(|filter| !case.test_id.contains(filter))
            || options
                .exclude
                .as_ref()
                .is_some_and(|exclude| case.test_id.contains(exclude))
        {
            return Ok(Vec::new());
        }
        return Ok(vec![case]);
    }
    if !metadata.is_dir() {
        return Err(format!(
            "tests path {} is neither a file nor a directory",
            tests.display()
        ));
    }
    let files = collect_test262_files(tests)
        .map_err(|err| format!("collect Test262 files below {}: {err}", tests.display()))?;
    if files.is_empty() {
        return Err(format!(
            "no Test262 JavaScript files found below {}",
            tests.display()
        ));
    }
    let mut selected = Vec::new();
    let mut skipped = 0usize;
    for path in files {
        let test_id = path_test_id(&path, tests)?;
        if options
            .filter
            .as_ref()
            .is_some_and(|filter| !test_id.contains(filter))
            || options
                .exclude
                .as_ref()
                .is_some_and(|exclude| test_id.contains(exclude))
        {
            continue;
        }
        // The conformance floor is the non-staging corpus. Staging proposals
        // are not passes and are not part of the denominator.
        if test_id.split('/').any(|part| part == "staging") {
            continue;
        }
        if skipped < options.skip {
            skipped += 1;
            continue;
        }
        selected.push(path);
        if options.limit.is_some_and(|limit| selected.len() >= limit) {
            break;
        }
    }
    load_test262_cases(&selected, tests)
        .map_err(|err| format!("load Test262 corpus below {}: {err}", tests.display()))
}

fn path_test_id(path: &Path, root: &Path) -> Result<String, String> {
    let relative = path.strip_prefix(root).map_err(|_| {
        format!(
            "test path {} is outside corpus root {}",
            path.display(),
            root.display()
        )
    })?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::{RunnerOptions, load_selected_cases};
    use ae_testing::test262::Test262Tier;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> std::io::Result<Self> {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "ae-testing-test262-runner-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&root)?;
            Ok(Self { root })
        }

        fn write(&self, relative: &str, source: &str) -> std::io::Result<()> {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, source)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn parses_explicit_runner_options() -> Result<(), String> {
        let args = vec![
            "test262_runner".to_owned(),
            "--tests".to_owned(),
            "tests".to_owned(),
            "--harness".to_owned(),
            "harness".to_owned(),
            "--out".to_owned(),
            "out.json".to_owned(),
            "--limit".to_owned(),
            "7".to_owned(),
            "--filter".to_owned(),
            "language/".to_owned(),
        ];
        let options = RunnerOptions::parse(&args)?;
        assert_eq!(options.tests, PathBuf::from("tests"));
        assert_eq!(options.harness, PathBuf::from("harness"));
        assert_eq!(options.out, PathBuf::from("out.json"));
        assert_eq!(options.limit, Some(7));
        assert_eq!(options.filter.as_deref(), Some("language/"));
        assert!(options.jobs > 0);
        assert_eq!(options.tiers, Test262Tier::ALL.to_vec());
        assert!(options.tier0_oracle.is_none());
        assert!(options.tier0_oracle_out.is_none());
        Ok(())
    }

    #[test]
    fn tier1_only_selection_and_oracle_io_are_explicit() -> Result<(), String> {
        let base = [
            "test262_runner",
            "--tests",
            "tests",
            "--harness",
            "harness",
            "--out",
            "out.json",
            "--tier",
        ];
        let mut args = base.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        args.push("1".to_owned());
        args.push("--tier0-oracle".to_owned());
        args.push("tier0.oracle".to_owned());
        let options = RunnerOptions::parse(&args)?;
        assert_eq!(options.tiers, vec![Test262Tier::Tier1BaselineJit]);
        assert_eq!(options.tier0_oracle, Some(PathBuf::from("tier0.oracle")));
        assert!(options.jobs > 0);

        // A Tier 1-only run cannot write a Tier 0 oracle.
        args.push("--tier0-oracle-out".to_owned());
        args.push("write.oracle".to_owned());
        assert!(RunnerOptions::parse(&args).is_err());

        // A run that includes Tier 0 can.
        let mut tier0_args = base.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        tier0_args.push("0".to_owned());
        tier0_args.push("--tier0-oracle-out".to_owned());
        tier0_args.push("write.oracle".to_owned());
        let options = RunnerOptions::parse(&tier0_args)?;
        assert_eq!(options.tiers, vec![Test262Tier::Tier0Interpreter]);
        assert_eq!(
            options.tier0_oracle_out,
            Some(PathBuf::from("write.oracle"))
        );

        assert!(
            RunnerOptions::parse(&[
                "test262_runner".to_owned(),
                "--tests".to_owned(),
                "t".to_owned(),
                "--harness".to_owned(),
                "h".to_owned(),
                "--out".to_owned(),
                "o".to_owned(),
                "--tier".to_owned(),
                "4".to_owned(),
            ])
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn filter_and_limit_select_before_frontmatter_loading() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new()?;
        fixture.write("tests/a/invalid.js", "this file has no frontmatter\n")?;
        fixture.write(
            "tests/z/pass.js",
            "/*---\ndescription: selected\n---*/\n1;\n",
        )?;
        let options = RunnerOptions {
            tests: fixture.root.join("tests"),
            harness: fixture.root.join("harness"),
            out: fixture.root.join("out.json"),
            limit: Some(1),
            skip: 0,
            filter: Some("z/".to_owned()),
            exclude: None,
            jobs: 1,
            tiers: Test262Tier::ALL.to_vec(),
            tier0_oracle: None,
            tier0_oracle_out: None,
        };
        let cases = load_selected_cases(&options)?;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].test_id, "z/pass.js");
        Ok(())
    }

    #[test]
    fn staging_paths_are_outside_the_conformance_corpus() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new()?;
        let body = "/*---\ndescription: case\n---*/\n1;\n";
        fixture.write("tests/language/pass.js", body)?;
        fixture.write("tests/staging/early.js", body)?;
        fixture.write("tests/built-ins/staging/nested.js", body)?;
        let options = RunnerOptions {
            tests: fixture.root.join("tests"),
            harness: fixture.root.join("harness"),
            out: fixture.root.join("out.json"),
            limit: None,
            skip: 0,
            filter: None,
            exclude: None,
            jobs: 1,
            tiers: Test262Tier::ALL.to_vec(),
            tier0_oracle: None,
            tier0_oracle_out: None,
        };
        let cases = load_selected_cases(&options)?;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].test_id, "language/pass.js");
        Ok(())
    }

    #[test]
    fn excluded_substrings_are_outside_the_selected_corpus()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let body = "/*---\ndescription: case\n---*/\n1;\n";
        fixture.write("tests/language/pass.js", body)?;
        fixture.write("tests/language/slow/generated.js", body)?;
        let options = RunnerOptions {
            tests: fixture.root.join("tests"),
            harness: fixture.root.join("harness"),
            out: fixture.root.join("out.json"),
            limit: None,
            skip: 0,
            filter: None,
            exclude: Some("slow/".to_owned()),
            jobs: 1,
            tiers: Test262Tier::ALL.to_vec(),
            tier0_oracle: None,
            tier0_oracle_out: None,
        };
        let cases = load_selected_cases(&options)?;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].test_id, "language/pass.js");
        Ok(())
    }

    #[test]
    fn rejects_invalid_runner_options() {
        assert!(RunnerOptions::parse(&["test262_runner".to_owned()]).is_err());
        assert!(
            RunnerOptions::parse(&[
                "test262_runner".to_owned(),
                "--tests".to_owned(),
                "x".to_owned(),
                "--harness".to_owned(),
                "h".to_owned(),
                "--out".to_owned(),
                "o".to_owned(),
                "--limit".to_owned(),
                "0".to_owned(),
            ])
            .is_err()
        );
    }
}
