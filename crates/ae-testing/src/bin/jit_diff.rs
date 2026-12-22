#![forbid(unsafe_code)]

//! Differential tier oracle: Tier 0 reference vs every available JIT tier.
//!
//! Tier 0 is the reference implementation. Every available JIT tier must
//! reproduce the interpreter's observable completion for the same Test262 case,
//! and every asymmetry is listed with the case identifier, the tier, and the
//! expected (Tier 0) and actual (tier) result. The classification is:
//!
//! - `agreed`: the tier produced a completion with the same canonical class and
//!   the same diagnostic text as Tier 0.
//! - `diverged`: the tier produced a completion whose class differs from Tier 0
//!   (`normal`, `throw:T`, `parse-error:T`, `resolution-error:T`). This is the
//!   only semantic failure.
//! - `diagnostic_drift`: same completion class, different diagnostic text. It is
//!   reported but not gated: no specification fixes exception message text and
//!   Test262 itself matches error types only.
//! - `deoptimized`: the baseline declined to publish a leaf, so the observable
//!   result is the Tier 0 fallback. A deopt is never a divergence, because the
//!   fallback result is the reference itself; it is counted per tier. A deopt
//!   whose reference produced no completion at all is counted separately.
//! - `unavailable`: the tier cannot execute the case at all (absent execution
//!   engine, module/async evaluation, parse rejection, no bytecode entry).
//!   Reported per tier with counts and sample reasons, never as divergence.
//! - `unverified`: the tier produced a completion where Tier 0 produced none
//!   (a capability or harness error). An emission the reference cannot confirm
//!   is listed, not counted as agreement.
//! - `tier_error`: the tier itself failed. Listed as an infrastructure failure.
//!
//! Exit status: 0 when the report is clean (no divergence, no unverified
//! emission, no tier error), 1 when the report lists one, 2 on usage or I/O
//! failure. A completed run always writes its report before exiting.
//!
//! Spec: Aux Engine SPEC §14 (forced four-tier execution), §24 (differential
//! oracles), and Test262 INTERPRETING.md.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ae_specgen::{JsonValue, to_json_string_pretty};
use ae_testing::receipt::{
    EmitReceiptParams, ReceiptCounts, SelectionInfo, SelectionKind, now_rfc3339_utc, probe_git,
    write_receipt_for_report,
};
use ae_testing::test262::{
    JsCompletion, Test262BaselineState, Test262Case, Test262ParityMatrix, Test262Tier,
    Test262TierCell, collect_test262_files, load_test262_case, load_test262_cases,
    run_test262_tier_matrix_parallel,
};
use ae_testing::test262_vm::AeJsVmTest262Executor;

/// Diagnostic text kept for one reported row, in characters.
const MAX_DETAIL_CHARS: usize = 240;

/// Distinct unavailable reasons sampled per tier.
const UNAVAILABLE_SAMPLE_LIMIT: usize = 3;

fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "jit-diff: {err}");
            std::process::exit(2);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run() -> Result<bool, String> {
    let argv: Vec<String> = env::args().collect();
    let options = DiffOptions::parse(&argv)?;
    let git_state = if options.out.is_some() {
        Some(probe_git(Path::new(".")).map_err(|error| format!("probe git state: {error}"))?)
    } else {
        None
    };
    let started_at = now_rfc3339_utc();
    let executor = AeJsVmTest262Executor::new(&options.harness).map_err(|err| err.message)?;
    let cases = select_cases(&options)?;
    let started = std::time::Instant::now();
    // Every tier is requested; availability is then derived from the reported
    // baseline states instead of being assumed here.
    let matrix =
        run_test262_tier_matrix_parallel(&cases, &executor, options.jobs, &Test262Tier::ALL);
    let report = JitDiffReport::build(&matrix);
    let ended_at = now_rfc3339_utc();
    let corpus = CorpusInfo::from_options(&options, &cases);
    report.validate(corpus.case_count)?;
    let json = report_json(&report, &corpus);
    match &options.out {
        Some(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("create {}: {err}", parent.display()))?;
            }
            fs::write(path, json).map_err(|err| format!("write {}: {err}", path.display()))?;
            let (mut pass, mut fail, mut error, mut skip, mut unrun) =
                (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
            for summary in report.tier_summaries.values() {
                pass = pass.saturating_add(summary.agreed);
                fail = fail.saturating_add(summary.diverged);
                error = error
                    .saturating_add(summary.tier_errors)
                    .saturating_add(summary.unverified);
                skip = skip
                    .saturating_add(summary.diagnostic_drift)
                    .saturating_add(summary.deoptimized)
                    .saturating_add(summary.deoptimized_without_reference);
                unrun = unrun.saturating_add(summary.unavailable);
            }
            let counts = ReceiptCounts::from_buckets(pass, fail, error, 0, 0, skip, unrun, 0)
                .map_err(|err| err.to_string())?;
            let is_subset = options.limit.is_some()
                || options.skip > 0
                || options.filter.is_some()
                || options.exclude.is_some();
            let expression = is_subset.then(|| {
                format!(
                    "skip={} limit={} filter={} exclude={}",
                    options.skip,
                    options
                        .limit
                        .map_or_else(|| "none".to_owned(), |n| n.to_string()),
                    options.filter.as_deref().unwrap_or("none"),
                    options.exclude.as_deref().unwrap_or("none")
                )
            });
            write_receipt_for_report(
                path,
                EmitReceiptParams {
                    gate: "test262/jit-diff".to_owned(),
                    argv,
                    started_at,
                    ended_at,
                    corpus: ae_testing::receipt::CorpusInfo::named("test262"),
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
                    tolerance: JsonValue::Null,
                    timeout_ms: None,
                    process_model: "in-process".to_owned(),
                    reference: None,
                    design: None,
                    estimate: None,
                    aa: None,
                    git_state,
                },
            )
            .map_err(|err| err.to_string())?;
        }
        None => {
            std::io::stdout()
                .lock()
                .write_all(json.as_bytes())
                .map_err(|err| format!("write report to stdout: {err}"))?;
        }
    }
    let _ = writeln!(
        std::io::stderr().lock(),
        "jit-diff: {} cases in {:.1}s",
        corpus.case_count,
        started.elapsed().as_secs_f64()
    );
    report.write_summary(&mut std::io::stderr().lock());
    Ok(report.is_clean())
}

/// Command-line options. Corpus selection mirrors the conformance runner so a
/// slice is expressed identically, including the staging exclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DiffOptions {
    tests: PathBuf,
    harness: PathBuf,
    out: Option<PathBuf>,
    limit: Option<usize>,
    skip: usize,
    filter: Option<String>,
    exclude: Option<String>,
    jobs: usize,
}

impl DiffOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        let usage = || {
            "usage: jit_diff --tests PATH --harness PATH [--out FILE] [--limit N] [--skip N] \
             [--filter TEXT] [--exclude TEXT] [--jobs N]"
                .to_owned()
        };
        let mut tests = None;
        let mut harness = None;
        let mut out = None;
        let mut limit = None;
        let mut skip = 0usize;
        let mut filter = None;
        let mut exclude = None;
        let mut jobs = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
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
                _ if name.starts_with('-') => return Err(format!("unknown option {name}")),
                _ => return Err(format!("unexpected positional argument {name}")),
            }
            index += 2;
        }
        Ok(Self {
            tests: tests.ok_or_else(usage)?,
            harness: harness.ok_or_else(usage)?,
            out,
            limit,
            skip,
            filter,
            exclude,
            jobs,
        })
    }
}

fn select_cases(options: &DiffOptions) -> Result<Vec<Test262Case>, String> {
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
            return Err(format!("selection excluded the only case {}", case.test_id));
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
        // Staging proposals are not part of the conformance corpus, so they are
        // not part of the differential denominator either.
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
    // An empty selection would produce a trivially clean report; that is a
    // false green, so it is a usage error instead.
    if selected.is_empty() {
        return Err("selection matched no Test262 cases".to_owned());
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

/// Canonical completion class used for comparison.
///
/// Exception message text is excluded because no specification fixes it and
/// Test262 matches error types only. Textual differences are reported
/// separately as diagnostic drift rather than hidden.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CompletionClass {
    Normal,
    ParseError(String),
    ResolutionError(String),
    Throw(String),
}

impl CompletionClass {
    fn of(completion: &JsCompletion) -> Self {
        match completion {
            JsCompletion::Normal => Self::Normal,
            JsCompletion::ParseError { error_type, .. } => Self::ParseError(error_type.clone()),
            JsCompletion::ResolutionError { error_type, .. } => {
                Self::ResolutionError(error_type.clone())
            }
            JsCompletion::Throw { error_type, .. } => Self::Throw(error_type.clone()),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Normal => "normal".to_owned(),
            Self::ParseError(error_type) => format!("parse-error:{error_type}"),
            Self::ResolutionError(error_type) => format!("resolution-error:{error_type}"),
            Self::Throw(error_type) => format!("throw:{error_type}"),
        }
    }
}

/// How one JIT tier's observation relates to the Tier 0 reference.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TierComparison {
    /// The tier reproduced the reference completion exactly.
    Agreed,
    /// The tier produced a different completion class than the reference.
    Diverged {
        expected: JsCompletion,
        actual: JsCompletion,
    },
    /// Same completion class, different diagnostic text.
    DiagnosticDrift {
        expected: JsCompletion,
        actual: JsCompletion,
    },
    /// The baseline declined and the Tier 0 fallback produced the reference.
    DeoptFallback,
    /// The baseline declined and the Tier 0 fallback had no completion either.
    DeoptWithoutReference,
    /// The tier cannot execute this case.
    Unavailable { reason: String },
    /// The tier produced a completion the Tier 0 reference cannot confirm.
    Unverified { actual: JsCompletion },
    /// The tier itself failed, so no comparison is possible.
    TierError { message: String },
}

fn compare_cell(cell: &Test262TierCell, reference: Option<&JsCompletion>) -> TierComparison {
    match cell.baseline {
        Test262BaselineState::Unavailable => match &cell.outcome {
            Err(reason) => TierComparison::Unavailable {
                reason: reason.clone(),
            },
            // A completion returned by an uncompiled tier must still be checked
            // against Tier 0 so a wrong result is never masked as `unavailable`.
            Ok(actual) => match reference {
                None => TierComparison::Unverified {
                    actual: actual.clone(),
                },
                Some(expected) if CompletionClass::of(expected) != CompletionClass::of(actual) => {
                    TierComparison::Diverged {
                        expected: expected.clone(),
                        actual: actual.clone(),
                    }
                }
                Some(_) => TierComparison::Unavailable {
                    reason: "tier reported unavailable but produced a matching completion"
                        .to_owned(),
                },
            },
        },
        Test262BaselineState::Deoptimized => match &cell.outcome {
            Err(_) => {
                if reference.is_some() {
                    TierComparison::DeoptFallback
                } else {
                    TierComparison::DeoptWithoutReference
                }
            }
            // Never assume a deoptimized cell matched Tier 0 when it supplied an
            // explicit completion: a wrong result is always `Diverged`.
            Ok(actual) => match reference {
                None => TierComparison::Unverified {
                    actual: actual.clone(),
                },
                Some(expected) if CompletionClass::of(expected) != CompletionClass::of(actual) => {
                    TierComparison::Diverged {
                        expected: expected.clone(),
                        actual: actual.clone(),
                    }
                }
                Some(expected) if expected != actual => TierComparison::DiagnosticDrift {
                    expected: expected.clone(),
                    actual: actual.clone(),
                },
                Some(_) => TierComparison::DeoptFallback,
            },
        },
        Test262BaselineState::Unreported
        | Test262BaselineState::Emitted
        | Test262BaselineState::Osr => match &cell.outcome {
            Err(message) => TierComparison::TierError {
                message: message.clone(),
            },
            Ok(actual) => match reference {
                None => TierComparison::Unverified {
                    actual: actual.clone(),
                },
                Some(expected) => {
                    if CompletionClass::of(expected) == CompletionClass::of(actual) {
                        if expected == actual {
                            TierComparison::Agreed
                        } else {
                            TierComparison::DiagnosticDrift {
                                expected: expected.clone(),
                                actual: actual.clone(),
                            }
                        }
                    } else {
                        TierComparison::Diverged {
                            expected: expected.clone(),
                            actual: actual.clone(),
                        }
                    }
                }
            },
        },
    }
}

/// One listed comparison row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseComparison {
    test_id: String,
    tier: Test262Tier,
    comparison: TierComparison,
}

/// Per-tier classification counters.
///
/// Every executed case is accounted for exactly once:
/// `total = agreed + diverged + diagnostic_drift + deoptimized +
/// deoptimized_without_reference + unavailable + unverified + tier_errors`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TierDiffSummary {
    total: u64,
    agreed: u64,
    diverged: u64,
    diagnostic_drift: u64,
    deoptimized: u64,
    deoptimized_without_reference: u64,
    unavailable: u64,
    unverified: u64,
    tier_errors: u64,
    correct: u64,
    wrong: u64,
    not_compiled: u64,
    not_run: u64,
    native_entered: u64,
    native_correct: u64,
    native_wrong: u64,
    native_not_run: u64,
}

impl TierDiffSummary {
    /// Cases where the tier produced its own result and a reference existed.
    fn compared(self) -> u64 {
        self.agreed + self.diverged + self.diagnostic_drift
    }

    /// Whether the tier executed at least one case.
    fn available(self) -> bool {
        self.total > self.unavailable
    }

    fn accounted(self) -> u64 {
        self.agreed
            + self.diverged
            + self.diagnostic_drift
            + self.deoptimized
            + self.deoptimized_without_reference
            + self.unavailable
            + self.unverified
            + self.tier_errors
    }

    fn record_cell(
        &mut self,
        comparison: &TierComparison,
        tier: Test262Tier,
        cell: &Test262TierCell,
    ) {
        self.total += 1;
        match comparison {
            TierComparison::Agreed => self.agreed += 1,
            TierComparison::Diverged { .. } => self.diverged += 1,
            TierComparison::DiagnosticDrift { .. } => self.diagnostic_drift += 1,
            TierComparison::DeoptFallback => self.deoptimized += 1,
            TierComparison::DeoptWithoutReference => self.deoptimized_without_reference += 1,
            TierComparison::Unavailable { .. } => self.unavailable += 1,
            TierComparison::Unverified { .. } => self.unverified += 1,
            TierComparison::TierError { .. } => self.tier_errors += 1,
        }
        let native_entered = match tier {
            Test262Tier::Tier0Interpreter => false,
            Test262Tier::Tier1BaselineJit | Test262Tier::Tier3PeakOptimizingCompiler => {
                match cell.baseline {
                    Test262BaselineState::Emitted => true,
                    Test262BaselineState::Osr => cell
                        .osr
                        .as_ref()
                        .is_some_and(ae_testing::test262::Test262OsrObservation::executed_compiled),
                    Test262BaselineState::Unreported
                    | Test262BaselineState::Deoptimized
                    | Test262BaselineState::Unavailable => false,
                }
            }
            Test262Tier::Tier2FastOptimizingJit => cell.baseline == Test262BaselineState::Emitted,
        };
        if native_entered {
            self.native_entered += 1;
        }
        match comparison {
            TierComparison::Agreed | TierComparison::DiagnosticDrift { .. } => {
                self.correct += 1;
                if native_entered {
                    self.native_correct += 1;
                }
            }
            TierComparison::Diverged { .. } => {
                self.wrong += 1;
                if native_entered {
                    self.native_wrong += 1;
                }
            }
            TierComparison::DeoptFallback | TierComparison::Unavailable { .. }
                if cell.outcome.is_ok() =>
            {
                self.not_compiled += 1;
            }
            TierComparison::DeoptFallback
            | TierComparison::DeoptWithoutReference
            | TierComparison::Unavailable { .. }
            | TierComparison::Unverified { .. }
            | TierComparison::TierError { .. } => {
                self.not_run += 1;
                if native_entered {
                    self.native_not_run += 1;
                }
            }
        }
    }
}

/// Complete differential report: counters plus every non-agreement row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct JitDiffReport {
    tier_summaries: BTreeMap<Test262Tier, TierDiffSummary>,
    unavailable_samples: BTreeMap<Test262Tier, Vec<String>>,
    /// Cases where the Tier 0 reference produced a completion.
    reference_completed: u64,
    /// Cases where the Tier 0 reference produced no completion (harness or
    /// capability error), so no JIT tier could be compared against it.
    reference_missing: u64,
    divergences: Vec<CaseComparison>,
    diagnostic_drift: Vec<CaseComparison>,
    unverified: Vec<CaseComparison>,
    tier_errors: Vec<CaseComparison>,
}

impl JitDiffReport {
    fn build(matrix: &Test262ParityMatrix) -> Self {
        let mut report = Self::default();
        for case in &matrix.cases {
            // Tier 0 supplies the reference; a Tier 0 harness error means no
            // completion was observed and no reference exists for this case.
            let reference = case
                .cells
                .get(&Test262Tier::Tier0Interpreter)
                .and_then(|cell| cell.outcome.as_ref().ok());
            if reference.is_some() {
                report.reference_completed += 1;
            } else {
                report.reference_missing += 1;
            }
            for (tier, cell) in &case.cells {
                if *tier == Test262Tier::Tier0Interpreter {
                    continue;
                }
                let comparison = compare_cell(cell, reference);
                report.record(&case.test_id, *tier, cell, comparison);
            }
        }
        report
    }

    fn record(
        &mut self,
        test_id: &str,
        tier: Test262Tier,
        cell: &Test262TierCell,
        comparison: TierComparison,
    ) {
        self.tier_summaries
            .entry(tier)
            .or_default()
            .record_cell(&comparison, tier, cell);
        if let TierComparison::Unavailable { reason } = &comparison {
            let sample = truncate_detail(reason);
            let samples = self.unavailable_samples.entry(tier).or_default();
            if samples.len() < UNAVAILABLE_SAMPLE_LIMIT && !samples.contains(&sample) {
                samples.push(sample);
            }
        }
        let bucket = match comparison {
            TierComparison::Diverged { .. } => &mut self.divergences,
            TierComparison::DiagnosticDrift { .. } => &mut self.diagnostic_drift,
            TierComparison::Unverified { .. } => &mut self.unverified,
            TierComparison::TierError { .. } => &mut self.tier_errors,
            TierComparison::Agreed
            | TierComparison::DeoptFallback
            | TierComparison::DeoptWithoutReference
            | TierComparison::Unavailable { .. } => return,
        };
        bucket.push(CaseComparison {
            test_id: test_id.to_owned(),
            tier,
            comparison,
        });
    }

    /// Whether every tier observation is an agreement, a deopt fallback, or a
    /// reported unavailability. Diagnostic drift is advisory and does not make a
    /// report unclean, but it is always listed.
    fn is_clean(&self) -> bool {
        self.divergences.is_empty() && self.unverified.is_empty() && self.tier_errors.is_empty()
    }

    /// Checks that every executed case was classified exactly once per tier.
    ///
    /// A comparator that dropped a case would otherwise report a clean run with
    /// fewer observations than cases, so this is a hard pre-report check.
    fn validate(&self, cases: u64) -> Result<(), String> {
        for (tier, summary) in &self.tier_summaries {
            if summary.total != cases {
                return Err(format!(
                    "{} saw {} of {cases} cases",
                    tier.report_label(),
                    summary.total
                ));
            }
            if summary.accounted() != summary.total {
                return Err(format!(
                    "{} classified {} of {} cases",
                    tier.report_label(),
                    summary.accounted(),
                    summary.total
                ));
            }
        }
        Ok(())
    }

    fn write_summary(&self, out: &mut impl std::io::Write) {
        let _ = writeln!(
            out,
            "jit-diff: tier0 reference produced a completion for {} cases ({} without one)",
            self.reference_completed, self.reference_missing
        );
        for (tier, summary) in &self.tier_summaries {
            let _ = writeln!(
                out,
                "jit-diff: {}: {} compared ({} agreed, {} diverged, {} drift), {} deoptimized ({} without reference), {} unavailable, {} unverified, {} tier errors",
                tier.report_label(),
                summary.compared(),
                summary.agreed,
                summary.diverged,
                summary.diagnostic_drift,
                summary.deoptimized,
                summary.deoptimized_without_reference,
                summary.unavailable,
                summary.unverified,
                summary.tier_errors
            );
        }
        let _ = writeln!(
            out,
            "jit-diff: divergences {}, unverified {}, tier errors {} -> {}",
            self.divergences.len(),
            self.unverified.len(),
            self.tier_errors.len(),
            if self.is_clean() { "CLEAN" } else { "LISTED" }
        );
    }
}

/// Selection metadata recorded with the report.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CorpusInfo {
    tests: String,
    harness: String,
    case_count: u64,
    limit: Option<u64>,
    skip: u64,
    filter: Option<String>,
    exclude: Option<String>,
}

impl CorpusInfo {
    fn from_options(options: &DiffOptions, cases: &[Test262Case]) -> Self {
        Self {
            tests: options.tests.display().to_string(),
            harness: options.harness.display().to_string(),
            case_count: u64::try_from(cases.len()).unwrap_or(u64::MAX),
            limit: options
                .limit
                .map(|limit| u64::try_from(limit).unwrap_or(u64::MAX)),
            skip: u64::try_from(options.skip).unwrap_or(u64::MAX),
            filter: options.filter.clone(),
            exclude: options.exclude.clone(),
        }
    }
}

fn report_json(report: &JitDiffReport, corpus: &CorpusInfo) -> String {
    let mut root = BTreeMap::new();
    root.insert("corpus".to_owned(), corpus_json(corpus));
    let mut reference = BTreeMap::new();
    reference.insert("completed".to_owned(), json_u64(report.reference_completed));
    reference.insert(
        "no_completion".to_owned(),
        json_u64(report.reference_missing),
    );
    root.insert("reference".to_owned(), JsonValue::Object(reference));
    root.insert("tiers".to_owned(), tiers_json(report));
    root.insert(
        "divergences".to_owned(),
        comparisons_json(&report.divergences),
    );
    root.insert(
        "diagnostic_drift".to_owned(),
        comparisons_json(&report.diagnostic_drift),
    );
    root.insert(
        "unverified".to_owned(),
        comparisons_json(&report.unverified),
    );
    root.insert(
        "tier_errors".to_owned(),
        comparisons_json(&report.tier_errors),
    );
    let mut gate = BTreeMap::new();
    gate.insert("clean".to_owned(), JsonValue::Bool(report.is_clean()));
    gate.insert(
        "divergences".to_owned(),
        json_u64(u64::try_from(report.divergences.len()).unwrap_or(u64::MAX)),
    );
    gate.insert(
        "unverified".to_owned(),
        json_u64(u64::try_from(report.unverified.len()).unwrap_or(u64::MAX)),
    );
    gate.insert(
        "tier_errors".to_owned(),
        json_u64(u64::try_from(report.tier_errors.len()).unwrap_or(u64::MAX)),
    );
    root.insert("gate".to_owned(), JsonValue::Object(gate));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn corpus_json(corpus: &CorpusInfo) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert("tests".to_owned(), JsonValue::String(corpus.tests.clone()));
    row.insert(
        "harness".to_owned(),
        JsonValue::String(corpus.harness.clone()),
    );
    row.insert("case_count".to_owned(), json_u64(corpus.case_count));
    row.insert("limit".to_owned(), optional_u64(corpus.limit));
    row.insert("skip".to_owned(), json_u64(corpus.skip));
    row.insert(
        "filter".to_owned(),
        optional_string(corpus.filter.as_deref()),
    );
    row.insert(
        "exclude".to_owned(),
        optional_string(corpus.exclude.as_deref()),
    );
    JsonValue::Object(row)
}

fn tiers_json(report: &JitDiffReport) -> JsonValue {
    let mut tiers = BTreeMap::new();
    for (tier, summary) in &report.tier_summaries {
        let mut row = BTreeMap::new();
        row.insert("available".to_owned(), JsonValue::Bool(summary.available()));
        row.insert("total".to_owned(), json_u64(summary.total));
        row.insert("compared".to_owned(), json_u64(summary.compared()));
        row.insert("agreed".to_owned(), json_u64(summary.agreed));
        row.insert("diverged".to_owned(), json_u64(summary.diverged));
        row.insert(
            "diagnostic_drift".to_owned(),
            json_u64(summary.diagnostic_drift),
        );
        row.insert("deoptimized".to_owned(), json_u64(summary.deoptimized));
        row.insert(
            "deoptimized_without_reference".to_owned(),
            json_u64(summary.deoptimized_without_reference),
        );
        row.insert("unavailable".to_owned(), json_u64(summary.unavailable));
        row.insert("unverified".to_owned(), json_u64(summary.unverified));
        row.insert("tier_errors".to_owned(), json_u64(summary.tier_errors));
        let samples = report
            .unavailable_samples
            .get(tier)
            .map(|samples| {
                samples
                    .iter()
                    .map(|sample| JsonValue::String(sample.clone()))
                    .collect()
            })
            .unwrap_or_default();
        row.insert("unavailable_samples".to_owned(), JsonValue::Array(samples));
        let mut accounting = BTreeMap::new();
        accounting.insert("correct".to_owned(), json_u64(summary.correct));
        accounting.insert("wrong".to_owned(), json_u64(summary.wrong));
        accounting.insert("not_compiled".to_owned(), json_u64(summary.not_compiled));
        accounting.insert("not_run".to_owned(), json_u64(summary.not_run));
        accounting.insert(
            "native_entered".to_owned(),
            json_u64(summary.native_entered),
        );
        accounting.insert(
            "native_correct".to_owned(),
            json_u64(summary.native_correct),
        );
        accounting.insert("native_wrong".to_owned(), json_u64(summary.native_wrong));
        accounting.insert(
            "native_not_run".to_owned(),
            json_u64(summary.native_not_run),
        );
        row.insert("accounting".to_owned(), JsonValue::Object(accounting));
        tiers.insert(tier.report_label().to_owned(), JsonValue::Object(row));
    }
    JsonValue::Object(tiers)
}

fn comparisons_json(rows: &[CaseComparison]) -> JsonValue {
    JsonValue::Array(
        rows.iter()
            .map(|row| {
                let mut entry = BTreeMap::new();
                entry.insert("case".to_owned(), JsonValue::String(row.test_id.clone()));
                entry.insert(
                    "tier".to_owned(),
                    JsonValue::String(row.tier.report_label().to_owned()),
                );
                entry.insert(
                    "expected".to_owned(),
                    JsonValue::String(expected_label(&row.comparison)),
                );
                entry.insert(
                    "actual".to_owned(),
                    JsonValue::String(actual_label(&row.comparison)),
                );
                entry.insert(
                    "expected_detail".to_owned(),
                    JsonValue::String(expected_detail(&row.comparison)),
                );
                entry.insert(
                    "actual_detail".to_owned(),
                    JsonValue::String(actual_detail(&row.comparison)),
                );
                JsonValue::Object(entry)
            })
            .collect(),
    )
}

fn expected_label(comparison: &TierComparison) -> String {
    match comparison {
        TierComparison::Diverged { expected, .. }
        | TierComparison::DiagnosticDrift { expected, .. } => CompletionClass::of(expected).label(),
        TierComparison::Unverified { .. } | TierComparison::TierError { .. } => {
            "no-reference".to_owned()
        }
        TierComparison::Agreed
        | TierComparison::DeoptFallback
        | TierComparison::DeoptWithoutReference
        | TierComparison::Unavailable { .. } => "not-listed".to_owned(),
    }
}

fn actual_label(comparison: &TierComparison) -> String {
    match comparison {
        TierComparison::Diverged { actual, .. }
        | TierComparison::DiagnosticDrift { actual, .. }
        | TierComparison::Unverified { actual } => CompletionClass::of(actual).label(),
        TierComparison::TierError { .. } => "tier-error".to_owned(),
        TierComparison::Agreed
        | TierComparison::DeoptFallback
        | TierComparison::DeoptWithoutReference
        | TierComparison::Unavailable { .. } => "not-listed".to_owned(),
    }
}

fn expected_detail(comparison: &TierComparison) -> String {
    match comparison {
        TierComparison::Diverged { expected, .. }
        | TierComparison::DiagnosticDrift { expected, .. } => {
            truncate_detail(&format!("{expected:?}"))
        }
        TierComparison::Unverified { .. } => "Tier 0 produced no completion".to_owned(),
        TierComparison::TierError { .. } => "Tier 0 completion was not compared".to_owned(),
        TierComparison::Agreed
        | TierComparison::DeoptFallback
        | TierComparison::DeoptWithoutReference
        | TierComparison::Unavailable { .. } => String::new(),
    }
}

fn actual_detail(comparison: &TierComparison) -> String {
    match comparison {
        TierComparison::Diverged { actual, .. }
        | TierComparison::DiagnosticDrift { actual, .. }
        | TierComparison::Unverified { actual } => truncate_detail(&format!("{actual:?}")),
        TierComparison::TierError { message } => truncate_detail(message),
        TierComparison::Agreed
        | TierComparison::DeoptFallback
        | TierComparison::DeoptWithoutReference
        | TierComparison::Unavailable { .. } => String::new(),
    }
}

fn optional_string(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, |text| JsonValue::String(text.to_owned()))
}

fn optional_u64(value: Option<u64>) -> JsonValue {
    value.map_or(JsonValue::Null, json_u64)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

fn truncate_detail(text: &str) -> String {
    if text.chars().count() <= MAX_DETAIL_CHARS {
        return text.to_owned();
    }
    let mut truncated = text.chars().take(MAX_DETAIL_CHARS).collect::<String>();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::{
        CorpusInfo, DiffOptions, JitDiffReport, Test262BaselineState, Test262ParityMatrix,
        Test262Tier, Test262TierCell, TierComparison, compare_cell, report_json, select_cases,
    };
    use ae_testing::test262::{
        JsCompletion, Test262Case, Test262CaseMatrix, Test262ExecutionError,
        parse_test262_frontmatter, run_test262_tier_matrix_parallel,
    };
    use ae_testing::test262_vm::AeJsVmTest262Executor;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TIER0: Test262Tier = Test262Tier::Tier0Interpreter;
    const TIER1: Test262Tier = Test262Tier::Tier1BaselineJit;
    const TIER2: Test262Tier = Test262Tier::Tier2FastOptimizingJit;
    const TIER3: Test262Tier = Test262Tier::Tier3PeakOptimizingCompiler;

    fn normal() -> JsCompletion {
        JsCompletion::Normal
    }

    fn thrown(error_type: &str, message: &str) -> JsCompletion {
        JsCompletion::Throw {
            error_type: error_type.to_owned(),
            message: Some(message.to_owned()),
        }
    }

    fn cell(
        outcome: Result<JsCompletion, &str>,
        baseline: Test262BaselineState,
    ) -> Test262TierCell {
        Test262TierCell {
            outcome: outcome.map_err(str::to_owned),
            expectation_passed: false,
            completion_passed: false,
            baseline,
            osr: None,
            variants: Vec::new(),
        }
    }

    fn emitted(outcome: Result<JsCompletion, &str>) -> Test262TierCell {
        cell(outcome, Test262BaselineState::Emitted)
    }

    fn deoptimized() -> Test262TierCell {
        cell(
            Err("tier1-baseline-jit deoptimized: synthetic"),
            Test262BaselineState::Deoptimized,
        )
    }

    fn unavailable(reason: &str) -> Test262TierCell {
        cell(Err(reason), Test262BaselineState::Unavailable)
    }

    fn row(id: &str, cells: Vec<(Test262Tier, Test262TierCell)>) -> Test262CaseMatrix {
        Test262CaseMatrix {
            test_id: id.to_owned(),
            cells: cells.into_iter().collect(),
            completions_parity: true,
        }
    }

    fn matrix(cases: Vec<Test262CaseMatrix>) -> Test262ParityMatrix {
        Test262ParityMatrix {
            cases,
            tier_summaries: BTreeMap::new(),
            divergent_cases: Vec::new(),
            oracle: None,
            osr: ae_testing::test262::Test262OsrSummary::default(),
        }
    }

    fn corpus() -> CorpusInfo {
        CorpusInfo {
            tests: "synthetic/test".to_owned(),
            harness: "synthetic/harness".to_owned(),
            case_count: 1,
            limit: None,
            skip: 0,
            filter: None,
            exclude: None,
        }
    }

    #[test]
    fn tiers_that_agree_report_no_divergence() {
        let report = JitDiffReport::build(&matrix(vec![row(
            "language/agree.js",
            vec![
                (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                (TIER1, emitted(Ok(normal()))),
                (TIER2, unavailable("tier2 is unavailable: absent engine")),
                (TIER3, unavailable("tier3 is unavailable: absent engine")),
            ],
        )]));
        assert!(report.is_clean());
        assert_eq!(report.divergences, []);
        assert_eq!(report.tier_summaries[&TIER1].compared(), 1);
        assert_eq!(report.tier_summaries[&TIER1].agreed, 1);
        assert_eq!(report.tier_summaries[&TIER2].unavailable, 1);
        assert!(!report.tier_summaries[&TIER2].available());
        assert_eq!(report.tier_summaries[&TIER2].total, 1);
    }

    #[test]
    fn differing_completion_is_a_listed_divergence_with_case_tier_and_values() {
        let report = JitDiffReport::build(&matrix(vec![row(
            "language/boom.js",
            vec![
                (
                    TIER0,
                    cell(
                        Ok(thrown("TypeError", "interpreter boom")),
                        Test262BaselineState::Unreported,
                    ),
                ),
                (TIER1, emitted(Ok(normal()))),
                (TIER2, unavailable("tier2 is unavailable: absent engine")),
                (TIER3, unavailable("tier3 is unavailable: absent engine")),
            ],
        )]));
        assert!(!report.is_clean());
        assert_eq!(report.divergences.len(), 1);
        let entry = &report.divergences[0];
        assert_eq!(entry.test_id, "language/boom.js");
        assert_eq!(entry.tier, TIER1);
        assert_eq!(
            entry.comparison,
            TierComparison::Diverged {
                expected: thrown("TypeError", "interpreter boom"),
                actual: normal(),
            }
        );
        let json = report_json(&report, &corpus());
        for needle in [
            "\"case\": \"language/boom.js\"",
            "\"tier\": \"tier1-baseline-jit\"",
            "\"expected\": \"throw:TypeError\"",
            "\"actual\": \"normal\"",
            "\"clean\": false",
        ] {
            assert!(json.contains(needle), "missing {needle} in\n{json}");
        }
    }

    #[test]
    fn a_deopt_falls_back_to_the_reference_and_is_not_divergence() {
        let report = JitDiffReport::build(&matrix(vec![
            row(
                "language/deopt-ok.js",
                vec![
                    (
                        TIER0,
                        cell(
                            Ok(thrown("Test262Error", "assert failed")),
                            Test262BaselineState::Unreported,
                        ),
                    ),
                    // The tier declined; the observable result is the Tier 0
                    // fallback, which is the reference by construction.
                    (TIER1, deoptimized()),
                ],
            ),
            row(
                "language/deopt-no-reference.js",
                vec![
                    (
                        TIER0,
                        cell(
                            Err("feature 'Temporal' is unavailable"),
                            Test262BaselineState::Unreported,
                        ),
                    ),
                    (TIER1, deoptimized()),
                ],
            ),
        ]));
        let summary = report.tier_summaries[&TIER1];
        assert_eq!(summary.total, 2);
        assert_eq!(summary.deoptimized, 1);
        assert_eq!(summary.deoptimized_without_reference, 1);
        assert_eq!(summary.diverged, 0);
        assert_eq!(report.reference_completed, 1);
        assert_eq!(report.reference_missing, 1);
        assert_eq!(report.divergences, []);
        assert!(report.is_clean());
        assert_eq!(summary.accounted(), summary.total);
    }

    #[test]
    fn unavailable_tiers_are_reported_with_counts_and_reasons_not_diverged() {
        let report = JitDiffReport::build(&matrix(vec![
            row(
                "language/a.js",
                vec![
                    (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                    (TIER2, unavailable("tier2 is unavailable: absent engine")),
                ],
            ),
            row(
                "language/b.js",
                vec![
                    (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                    (TIER2, unavailable("tier2 is unavailable: absent engine")),
                ],
            ),
        ]));
        let summary = report.tier_summaries[&TIER2];
        assert_eq!(summary.total, 2);
        assert_eq!(summary.unavailable, 2);
        assert_eq!(summary.compared(), 0);
        assert!(!summary.available());
        assert_eq!(report.divergences, []);
        assert!(report.is_clean());
        // The reason is sampled once, not once per case.
        assert_eq!(
            report.unavailable_samples[&TIER2],
            vec!["tier2 is unavailable: absent engine".to_owned()]
        );
        let json = report_json(&report, &corpus());
        assert!(json.contains("\"available\": false"), "{json}");
        assert!(
            json.contains("\"unavailable\": 2"),
            "unavailable count missing in\n{json}"
        );
    }

    #[test]
    fn message_only_difference_is_drift_not_divergence() {
        let report = JitDiffReport::build(&matrix(vec![row(
            "language/drift.js",
            vec![
                (
                    TIER0,
                    cell(
                        Ok(thrown("TypeError", "tier zero text")),
                        Test262BaselineState::Unreported,
                    ),
                ),
                (TIER1, emitted(Ok(thrown("TypeError", "tier one text")))),
            ],
        )]));
        assert_eq!(
            report.tier_summaries[&TIER1].diagnostic_drift, 1,
            "same class, different text"
        );
        assert_eq!(report.diagnostic_drift.len(), 1);
        assert_eq!(report.divergences, []);
        assert!(report.is_clean(), "advisory drift does not fail the gate");
        let json = report_json(&report, &corpus());
        assert!(json.contains("\"diagnostic_drift\": ["), "{json}");
        assert!(json.contains("tier zero text"), "{json}");
    }

    #[test]
    fn tier_failure_and_unverified_emission_are_listed_and_gate() {
        let report = JitDiffReport::build(&matrix(vec![
            row(
                "language/tier-error.js",
                vec![
                    (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                    (
                        TIER2,
                        cell(
                            Err("tier2 codegen failure"),
                            Test262BaselineState::Unreported,
                        ),
                    ),
                ],
            ),
            row(
                "language/unverified.js",
                vec![
                    (
                        TIER0,
                        cell(
                            Err("host capability 'Proxy' is unavailable"),
                            Test262BaselineState::Unreported,
                        ),
                    ),
                    (TIER1, emitted(Ok(normal()))),
                ],
            ),
        ]));
        assert_eq!(report.tier_errors.len(), 1);
        assert_eq!(report.tier_errors[0].test_id, "language/tier-error.js");
        assert_eq!(report.unverified.len(), 1);
        assert_eq!(report.unverified[0].test_id, "language/unverified.js");
        assert!(!report.is_clean());
        let json = report_json(&report, &corpus());
        assert!(json.contains("\"tier_errors\": ["), "{json}");
        assert!(json.contains("\"expected\": \"no-reference\""), "{json}");
        assert!(json.contains("\"clean\": false"), "{json}");
    }

    #[test]
    fn every_case_is_accounted_for_exactly_once() {
        let report = JitDiffReport::build(&matrix(vec![
            row(
                "language/a.js",
                vec![
                    (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                    (TIER1, emitted(Ok(normal()))),
                    (TIER2, unavailable("tier2 is unavailable")),
                    (TIER3, unavailable("tier3 is unavailable")),
                ],
            ),
            row(
                "language/b.js",
                vec![
                    (
                        TIER0,
                        cell(
                            Ok(thrown("SyntaxError", "expected")),
                            Test262BaselineState::Unreported,
                        ),
                    ),
                    (TIER1, deoptimized()),
                    (TIER2, unavailable("tier2 is unavailable")),
                    (TIER3, unavailable("tier3 is unavailable")),
                ],
            ),
        ]));
        for (tier, summary) in &report.tier_summaries {
            assert_eq!(
                summary.accounted(),
                summary.total,
                "{} lost a case",
                tier.report_label()
            );
            assert_eq!(summary.total, 2);
        }
        assert_eq!(report.tier_summaries.len(), 3);
        assert_eq!(report.reference_completed, 2);
        assert_eq!(report.reference_missing, 0);
        assert!(report.validate(2).is_ok());
        let json = report_json(&report, &corpus());
        assert!(json.contains("\"completed\": 2"), "{json}");
        assert!(json.contains("\"no_completion\": 0"), "{json}");
    }

    #[test]
    fn validate_rejects_a_matrix_that_dropped_a_tier_cell() {
        let report = JitDiffReport::build(&matrix(vec![
            row(
                "language/a.js",
                vec![
                    (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                    (TIER1, emitted(Ok(normal()))),
                ],
            ),
            row(
                "language/b.js",
                vec![(TIER0, cell(Ok(normal()), Test262BaselineState::Unreported))],
            ),
        ]));
        assert_eq!(report.tier_summaries[&TIER1].total, 1);
        assert!(
            report.validate(2).is_err(),
            "a partially observed tier must fail the pre-report check"
        );
        assert!(report.validate(1).is_ok());
    }

    #[test]
    fn cli_requires_tests_and_harness_and_rejects_bad_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = [
            "jit_diff",
            "--tests",
            "corpus/test",
            "--harness",
            "corpus/harness",
        ]
        .map(str::to_owned)
        .to_vec();
        let options = DiffOptions::parse(&base).map_err(|err| format!("parse: {err}"))?;
        assert_eq!(options.out, None);
        assert!(options.jobs >= 1);
        assert_eq!(options.limit, None);
        assert_eq!(options.skip, 0);

        let mut with_out = base.clone();
        with_out.extend(["--out", "report.json", "--limit", "5"].map(str::to_owned));
        let options = DiffOptions::parse(&with_out).map_err(|err| format!("parse: {err}"))?;
        assert_eq!(options.out, Some(PathBuf::from("report.json")));
        assert_eq!(options.limit, Some(5));

        assert!(DiffOptions::parse(&["jit_diff".to_owned()]).is_err());
        let mut zero_limit = base.clone();
        zero_limit.extend(["--limit", "0"].map(str::to_owned));
        assert!(DiffOptions::parse(&zero_limit).is_err());
        let mut unknown = base.clone();
        unknown.extend(["--tiers", "1"].map(str::to_owned));
        assert!(DiffOptions::parse(&unknown).is_err());
        Ok(())
    }

    #[test]
    fn empty_selection_is_an_error_not_a_clean_report() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("empty-selection")?;
        fixture.write(
            "test/language/case.js",
            "/*---\ndescription: synthetic\n---*/\n1;\n",
        )?;
        let options = DiffOptions {
            tests: fixture.root.join("test"),
            harness: fixture.harness(),
            out: None,
            limit: None,
            skip: 0,
            filter: Some("no-such-directory/".to_owned()),
            exclude: None,
            jobs: 1,
        };
        assert!(select_cases(&options).is_err());
        Ok(())
    }

    #[test]
    fn staging_cases_are_outside_the_differential_corpus() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("staging")?;
        let body = "/*---\ndescription: synthetic\n---*/\n1;\n";
        fixture.write("test/language/case.js", body)?;
        fixture.write("test/staging/proposal.js", body)?;
        fixture.write("test/built-ins/staging/nested.js", body)?;
        let options = DiffOptions {
            tests: fixture.root.join("test"),
            harness: fixture.harness(),
            out: None,
            limit: None,
            skip: 0,
            filter: None,
            exclude: None,
            jobs: 1,
        };
        let cases = select_cases(&options)?;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].test_id, "language/case.js");
        Ok(())
    }

    #[test]
    fn real_tiers_agree_deopt_and_report_unavailable_end_to_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("real-tiers")?;
        let executor = fixture.executor()?;
        let cases = vec![
            test_case(
                "language/emitted.js",
                "/*---\ndescription: baseline leaf\n---*/\n1.5 + 1.25;\n",
            )?,
            test_case(
                "language/deopt.js",
                "/*---\ndescription: harness call deopts\n---*/\nassert.sameValue(1 + 2, 3);\n",
            )?,
        ];
        let matrix = run_test262_tier_matrix_parallel(&cases, &executor, 2, &Test262Tier::ALL);
        let report = JitDiffReport::build(&matrix);

        let tier1 = report.tier_summaries[&TIER1];
        assert_eq!(tier1.total, 2);
        assert_eq!(tier1.agreed, 1, "the emitted leaf matches the interpreter");
        assert_eq!(tier1.deoptimized, 1, "the harness call deopts");
        assert_eq!(tier1.diverged, 0);
        assert_eq!(tier1.tier_errors, 0);
        // Tier 2 compiles both cases. The harness call's inline `1 + 2` is a
        // guarded value region; Tier 0 still performs the call. That cell
        // agrees with the interpreter rather than staying unavailable.
        let tier2 = report.tier_summaries[&TIER2];
        assert_eq!(tier2.total, 2);
        assert_eq!(
            tier2.agreed, 2,
            "both guarded regions match the interpreter"
        );
        assert_eq!(tier2.unavailable, 0, "the harness call has a value region");
        assert!(tier2.available());
        assert_eq!(tier2.diverged, 0);
        // Tier 3 is now a real peak engine: the arithmetic case compiles
        // through the peak pipeline, the harness call is a typed unavailable
        // cell.
        let tier3 = report.tier_summaries[&TIER3];
        assert_eq!(tier3.total, 2);
        assert_eq!(tier3.agreed, 1, "the peak region matches the interpreter");
        assert_eq!(tier3.unavailable, 1, "the harness call has no peak region");
        assert!(tier3.available());
        assert_eq!(tier3.diverged, 0);
        assert_eq!(report.divergences, []);
        assert!(report.is_clean());
        assert!(report_json(&report, &corpus()).contains("\"clean\": true"));
        Ok(())
    }

    // ---- fixtures -------------------------------------------------------

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> std::io::Result<Self> {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "ae-testing-jit-diff-{name}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(root.join("harness"))?;
            fs::create_dir_all(root.join("test"))?;
            let fixture = Self { root };
            fixture.write(
                "harness/assert.js",
                "function assert(value, message) {\n\
                 \x20 if (value !== true) throw new Test262Error(message || 'assert');\n\
                 }\n\
                 assert.sameValue = function(actual, expected, message) {\n\
                 \x20 if (actual !== expected) throw new Test262Error(message || 'not same');\n\
                 };\n",
            )?;
            fixture.write(
                "harness/sta.js",
                "function Test262Error(message) {\n\
                 \x20 if (!(this instanceof Test262Error)) return new Test262Error(message);\n\
                 \x20 this.message = message || '';\n\
                 }\n",
            )?;
            Ok(fixture)
        }

        fn write(&self, relative: &str, source: &str) -> std::io::Result<()> {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, source)
        }

        fn harness(&self) -> PathBuf {
            self.root.join("harness")
        }

        fn executor(&self) -> Result<AeJsVmTest262Executor, Test262ExecutionError> {
            AeJsVmTest262Executor::new(self.harness())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn test_case(test_id: &str, source: &str) -> Result<Test262Case, Box<dyn std::error::Error>> {
        Ok(Test262Case {
            test_id: test_id.to_owned(),
            path: PathBuf::from(test_id),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        })
    }

    #[test]
    fn wrong_completion_cannot_hide_behind_deopt_or_unavailable() {
        let report = JitDiffReport::build(&matrix(vec![row(
            "language/wrong-uncompiled.js",
            vec![
                (TIER0, cell(Ok(normal()), Test262BaselineState::Unreported)),
                (
                    TIER1,
                    cell(
                        Ok(thrown("TypeError", "wrong deopt")),
                        Test262BaselineState::Deoptimized,
                    ),
                ),
                (
                    TIER2,
                    cell(
                        Ok(thrown("TypeError", "wrong unavailable")),
                        Test262BaselineState::Unavailable,
                    ),
                ),
                (
                    TIER3,
                    cell(
                        Ok(thrown("TypeError", "wrong native")),
                        Test262BaselineState::Emitted,
                    ),
                ),
            ],
        )]));
        assert!(!report.is_clean());
        assert_eq!(report.divergences.len(), 3);
        for tier in [TIER1, TIER2, TIER3] {
            let summary = report.tier_summaries[&tier];
            assert_eq!(summary.diverged, 1, "{tier:?}");
            assert_eq!(summary.wrong, 1, "{tier:?}");
            assert_eq!(summary.correct, 0, "{tier:?}");
            assert_eq!(summary.not_compiled, 0, "{tier:?}");
            assert_eq!(summary.not_run, 0, "{tier:?}");
        }
        assert_eq!(report.tier_summaries[&TIER1].native_entered, 0);
        assert_eq!(report.tier_summaries[&TIER2].native_entered, 0);
        assert_eq!(report.tier_summaries[&TIER3].native_entered, 1);
        assert_eq!(report.tier_summaries[&TIER3].native_wrong, 1);
    }

    #[test]
    fn comparator_is_total_over_every_baseline_state() {
        // Every baseline state is classified, including the contradictory
        // `Available`-with-error shapes a future adapter could report.
        let reference = normal();
        let cases = [
            (
                cell(Ok(normal()), Test262BaselineState::Unreported),
                TierComparison::Agreed,
            ),
            (emitted(Ok(normal())), TierComparison::Agreed),
            (
                cell(Err("boom"), Test262BaselineState::Unreported),
                TierComparison::TierError {
                    message: "boom".to_owned(),
                },
            ),
            (deoptimized(), TierComparison::DeoptFallback),
            (
                unavailable("absent"),
                TierComparison::Unavailable {
                    reason: "absent".to_owned(),
                },
            ),
            (
                cell(
                    Ok(thrown("RangeError", "nope")),
                    Test262BaselineState::Unreported,
                ),
                TierComparison::Diverged {
                    expected: normal(),
                    actual: thrown("RangeError", "nope"),
                },
            ),
        ];
        for (cell, expected) in cases {
            assert_eq!(compare_cell(&cell, Some(&reference)), expected);
        }
        assert_eq!(
            compare_cell(&deoptimized(), None),
            TierComparison::DeoptWithoutReference
        );
        assert_eq!(
            compare_cell(&emitted(Ok(normal())), None),
            TierComparison::Unverified { actual: normal() }
        );
    }
}
