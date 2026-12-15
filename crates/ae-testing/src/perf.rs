//! Noise-aware performance regression gate using median + MAD bands.
//!
//! Spec: Aux Engine SPEC §23 (Noise-Aware Regression Blocking) and §24 (perf gates).
//!
//! Two layers live here:
//!
//! * [`evaluate_perf_gate`] turns baseline samples into a median+MAD noise band
//!   and blocks a regression that escapes it. It is metric-agnostic and is the
//!   single comparison authority for throughput.
//! * [`run_workload`] executes the local, deterministic Speedometer-like
//!   workload over the shell event loop, JavaScript, and DOM, and
//!   [`compare_ratchet`] re-runs the gate against a recorded baseline. The
//!   baseline is the report itself, so `--baseline-out` and `--baseline` read
//!   and write the same document shape (SPEC §24: ratchet-only CI).
//!
//! The workload is deterministic in its *work*: every scenario returns the
//! number of platform operations it performed, and a mismatch against the
//! declared count is a harness error, never a fast result. Only the timings
//! vary between runs; those are what the median+MAD band and the p99 tail gate
//! exist to judge.
//!
//! Report/baseline shape (stable for `REPORT_SCHEMA = "aux-engine-perf/1"`):
//!
//! ```text
//! { "schema", "workload", "iterations", "warmup",
//!   "scenarios": [ { "name", "operations_per_iteration", "iterations",
//!                    "ops_per_sec", "p50_ns", "p99_ns", "latency_ns": [...] } ],
//!   "totals":    { "operations", "ops_per_sec", "p50_ns", "p99_ns", "iterations" } }
//! ```
//!
//! `latency_ns` carries the raw per-iteration samples so a recorded baseline
//! can reproduce its own noise band. The ratchet document adds `clean`,
//! `regressions` (`scenario/metric/baseline/current/half_width`), and
//! `violations` (`kind/scenario/detail`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, Instant};

use ae_gc::GcConfig;
use ae_runtime::{EventLoop, Task, TaskSource, Turn};
use ae_specgen::{JsonValue, parse_json, to_json_string_pretty};

/// Direction in which a benchmark improves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerfDirection {
    /// Lower values are better (time, memory, energy).
    LowerIsBetter,
    /// Higher values are better (throughput, score).
    HigherIsBetter,
}

/// Configuration for the noise band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseBandConfig {
    /// Multiplier applied to the normal-consistent scaled MAD (`1.4826 * MAD`).
    pub mad_multiplier: f64,
    /// Minimum relative half-width as a fraction of baseline median.
    pub relative_floor: f64,
    /// Minimum absolute half-width in benchmark units.
    pub absolute_floor: f64,
}

impl Default for NoiseBandConfig {
    fn default() -> Self {
        Self {
            mad_multiplier: 3.0,
            relative_floor: 0.005,
            absolute_floor: 0.0,
        }
    }
}

/// Measured baseline noise band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseBand {
    /// Baseline median.
    pub median: f64,
    /// Median absolute deviation.
    pub mad: f64,
    /// Normal-consistent scaled MAD (`1.4826 * MAD`).
    pub scaled_mad: f64,
    /// Final regression half-width after configured floors.
    pub half_width: f64,
}

/// Regression gate outcome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerfGateReport {
    /// Baseline noise band.
    pub baseline: NoiseBand,
    /// Current-run median.
    pub current_median: f64,
    /// Signed regression magnitude in the regression direction.
    pub regression_delta: f64,
    /// Whether the regression exceeds the noise band.
    pub regression_blocked: bool,
}

/// Perf gate input error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerfError {
    /// Empty sample set.
    EmptySamples,
    /// NaN or infinite sample/config value.
    NonFinite,
    /// A run has no measured iterations.
    NoIterations,
    /// A workload has no scenarios.
    NoScenarios,
    /// Two scenarios share a name.
    DuplicateScenario(String),
    /// A scenario declares zero operations per iteration.
    ZeroOperations(String),
    /// A scenario performed a different number of operations than it declared.
    OperationMismatch {
        /// Scenario name.
        scenario: String,
        /// Declared operations per iteration.
        expected: u64,
        /// Operations the scenario reported.
        actual: u64,
    },
    /// The shell, realm, or DOM bridge failed while running a scenario.
    Harness(String),
    /// A JSON document is not a valid perf report/baseline.
    Malformed(String),
}

impl fmt::Display for PerfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySamples => f.write_str("performance samples may not be empty"),
            Self::NonFinite => f.write_str("performance values must be finite"),
            Self::NoIterations => f.write_str("a perf run needs at least one iteration"),
            Self::NoScenarios => f.write_str("a perf workload needs at least one scenario"),
            Self::DuplicateScenario(name) => write!(f, "duplicate perf scenario '{name}'"),
            Self::ZeroOperations(name) => {
                write!(
                    f,
                    "perf scenario '{name}' declares zero operations per iteration"
                )
            }
            Self::OperationMismatch {
                scenario,
                expected,
                actual,
            } => write!(
                f,
                "perf scenario '{scenario}' performed {actual} operations, expected {expected}"
            ),
            Self::Harness(message) => write!(f, "perf harness: {message}"),
            Self::Malformed(message) => write!(f, "invalid perf document: {message}"),
        }
    }
}

impl std::error::Error for PerfError {}

/// Computes the median of finite samples.
///
/// # Errors
/// Returns [`PerfError`] for empty or non-finite input.
pub fn median(samples: &[f64]) -> Result<f64, PerfError> {
    validate_samples(samples)?;
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        return sorted.get(mid).copied().ok_or(PerfError::EmptySamples);
    }
    let left = sorted
        .get(mid - 1)
        .copied()
        .ok_or(PerfError::EmptySamples)?;
    let right = sorted.get(mid).copied().ok_or(PerfError::EmptySamples)?;
    Ok(f64::midpoint(left, right))
}

/// Computes a median+MAD noise band.
///
/// # Errors
/// Returns [`PerfError`] for invalid samples or non-finite/negative configuration.
pub fn compute_noise_band(
    baseline_samples: &[f64],
    config: NoiseBandConfig,
) -> Result<NoiseBand, PerfError> {
    if !config.mad_multiplier.is_finite()
        || !config.relative_floor.is_finite()
        || !config.absolute_floor.is_finite()
        || config.mad_multiplier < 0.0
        || config.relative_floor < 0.0
        || config.absolute_floor < 0.0
    {
        return Err(PerfError::NonFinite);
    }
    let baseline_median = median(baseline_samples)?;
    let deviations: Vec<f64> = baseline_samples
        .iter()
        .map(|sample| (sample - baseline_median).abs())
        .collect();
    let mad = median(&deviations)?;
    let scaled_mad = mad * 1.4826;
    let half_width = (scaled_mad * config.mad_multiplier)
        .max(baseline_median.abs() * config.relative_floor)
        .max(config.absolute_floor);
    Ok(NoiseBand {
        median: baseline_median,
        mad,
        scaled_mad,
        half_width,
    })
}

/// Evaluates current samples against baseline median+MAD noise.
///
/// # Errors
/// Returns [`PerfError`] for empty/non-finite samples or invalid config.
pub fn evaluate_perf_gate(
    baseline_samples: &[f64],
    current_samples: &[f64],
    direction: PerfDirection,
    config: NoiseBandConfig,
) -> Result<PerfGateReport, PerfError> {
    let baseline = compute_noise_band(baseline_samples, config)?;
    let current_median = median(current_samples)?;
    let regression_delta = match direction {
        PerfDirection::LowerIsBetter => current_median - baseline.median,
        PerfDirection::HigherIsBetter => baseline.median - current_median,
    };
    Ok(PerfGateReport {
        baseline,
        current_median,
        regression_delta,
        regression_blocked: regression_delta > baseline.half_width,
    })
}

fn validate_samples(samples: &[f64]) -> Result<(), PerfError> {
    if samples.is_empty() {
        return Err(PerfError::EmptySamples);
    }
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(PerfError::NonFinite);
    }
    Ok(())
}

/// Linear-interpolated percentile (the `R-7` method, as used by `NumPy`'s default).
///
/// `quantile` is a fraction in `(0.0, 1.0)`: `0.50` is the median and `0.99` the
/// tail. A single-sample set returns that sample for every quantile.
///
/// # Errors
/// Returns [`PerfError`] for an empty/non-finite sample set or a quantile outside
/// `(0.0, 1.0]`.
pub fn percentile(samples: &[f64], quantile: f64) -> Result<f64, PerfError> {
    if !quantile.is_finite() || quantile <= 0.0 || quantile > 1.0 {
        return Err(PerfError::NonFinite);
    }
    validate_samples(samples)?;
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let Some(last) = sorted.len().checked_sub(1) else {
        return Err(PerfError::EmptySamples);
    };
    let rank = quantile * index_as_f64(last);
    let lower = floor_as_usize(rank);
    let upper = (lower + 1).min(last);
    let low = sorted.get(lower).copied().ok_or(PerfError::EmptySamples)?;
    let high = sorted.get(upper).copied().ok_or(PerfError::EmptySamples)?;
    let weight = rank - index_as_f64(lower);
    Ok(low + (high - low) * weight)
}

/// Stable schema identifier of a perf report/baseline document.
pub const REPORT_SCHEMA: &str = "aux-engine-perf/1";
/// Stable schema identifier of a perf ratchet document.
pub const RATCHET_SCHEMA: &str = "aux-engine-perf-ratchet/1";

/// One deterministic benchmark scenario.
///
/// `source` is a JavaScript function expression with no arguments; one measured
/// iteration calls it and expects it to return the number of platform
/// operations it performed. The function must build its own fixture so the work
/// is identical on every call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfScenario {
    /// Stable scenario name used by the report and the ratchet.
    pub name: String,
    /// JavaScript function expression with no arguments.
    pub source: String,
    /// Operations the scenario must report per iteration.
    pub operations_per_iteration: u64,
}

/// A named set of scenarios.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfWorkload {
    /// Workload name recorded in the report.
    pub name: String,
    /// Scenarios in execution order.
    pub scenarios: Vec<PerfScenario>,
}

/// Iteration counts for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerfRunOptions {
    /// Measured iterations. Must be positive.
    pub iterations: usize,
    /// Unmeasured warm-up iterations (compilation, caches, first DOM build).
    pub warmup: usize,
}

impl Default for PerfRunOptions {
    fn default() -> Self {
        Self {
            iterations: 7,
            warmup: 2,
        }
    }
}

/// Measured result for one scenario.
#[derive(Debug, Clone, PartialEq)]
pub struct PerfScenarioReport {
    /// Scenario name.
    pub name: String,
    /// Declared operations per iteration.
    pub operations_per_iteration: u64,
    /// Measured iterations; equals `latency_ns.len()`.
    pub iterations: usize,
    /// Median per-iteration throughput in operations per second.
    pub ops_per_sec: f64,
    /// Median per-iteration latency in nanoseconds.
    pub p50_ns: f64,
    /// 99th-percentile per-iteration latency in nanoseconds.
    pub p99_ns: f64,
    /// Raw per-iteration latencies, retained so a baseline reproduces its band.
    pub latency_ns: Vec<f64>,
}

/// Run-wide totals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerfTotals {
    /// Declared operations multiplied by measured iterations.
    pub operations: u64,
    /// Run throughput in operations per second.
    pub ops_per_sec: f64,
    /// Median per-iteration latency in nanoseconds.
    pub p50_ns: f64,
    /// 99th-percentile per-iteration latency in nanoseconds.
    pub p99_ns: f64,
    /// Measured iterations.
    pub iterations: usize,
}

/// One complete perf run; also the baseline document shape.
#[derive(Debug, Clone, PartialEq)]
pub struct PerfReport {
    /// Workload name.
    pub workload: String,
    /// Measured iterations.
    pub iterations: usize,
    /// Unmeasured warm-up iterations.
    pub warmup: usize,
    /// Per-scenario results in execution order.
    pub scenarios: Vec<PerfScenarioReport>,
    /// Run-wide totals.
    pub totals: PerfTotals,
}

/// Which reported statistic regressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerfMetric {
    /// Throughput in operations per second (higher is better).
    OpsPerSec,
    /// 99th-percentile latency in nanoseconds (lower is better).
    P99Ns,
}

impl PerfMetric {
    /// Stable machine-readable metric name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpsPerSec => "ops_per_sec",
            Self::P99Ns => "p99_ns",
        }
    }
}

/// A blocked regression for one metric of one scenario.
#[derive(Debug, Clone, PartialEq)]
pub struct PerfRegression {
    /// Scenario whose metric regressed.
    pub scenario: String,
    /// Regressed metric.
    pub metric: PerfMetric,
    /// Baseline statistic.
    pub baseline: f64,
    /// Current statistic.
    pub current: f64,
    /// Allowed half-width (the noise band, or the configured tail floor).
    pub half_width: f64,
}

/// A structural difference that must be resolved before the ratchet can pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfViolation {
    /// Machine-stable violation kind.
    pub kind: &'static str,
    /// Scenario concerned, or an empty string for a workload-level violation.
    pub scenario: String,
    /// Deterministic human-readable detail.
    pub detail: String,
}

/// Deterministic comparison of a run against a baseline report.
#[derive(Debug, Clone, PartialEq)]
pub struct PerfRatchetOutcome {
    /// Workload name shared by both documents.
    pub workload: String,
    /// Blocking metric regressions.
    pub regressions: Vec<PerfRegression>,
    /// Blocking structural differences.
    pub violations: Vec<PerfViolation>,
}

impl PerfRatchetOutcome {
    /// `true` when nothing blocks the merge.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.regressions.is_empty() && self.violations.is_empty()
    }
}

/// Noise and tail-tolerance settings for [`compare_ratchet`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerfRatchetConfig {
    /// Median+MAD band for throughput (higher-is-better).
    pub throughput: NoiseBandConfig,
    /// Relative half-width applied to the baseline p99 latency.
    pub tail_relative_floor: f64,
    /// Absolute half-width applied to the baseline p99 latency, in nanoseconds.
    pub tail_absolute_floor: f64,
}

impl Default for PerfRatchetConfig {
    fn default() -> Self {
        Self {
            throughput: NoiseBandConfig::default(),
            // A tail statistic is noisier than a median, so its default floor is
            // wider than the throughput band's relative floor.
            tail_relative_floor: 0.05,
            tail_absolute_floor: 0.0,
        }
    }
}

const TABLE_ROWS: u64 = 48;
const TABLE_CELLS: u64 = 6;
const QUERY_ITEMS: u64 = 40;
const QUERY_ROUNDS: u64 = 100;
const EVENT_TARGETS: u64 = 40;
const EVENT_CLICKS: u64 = 100;

/// The workload's document: one empty container every scenario rebuilds.
const WORKLOAD_DOCUMENT: &str = concat!(
    "<!DOCTYPE html><html><head><title>Aux Engine perf harness</title></head>",
    "<body><div id=\"perf-root\"></div></body></html>"
);

/// The local Speedometer-like workload: table creation, table mutation,
/// selector queries, and event dispatch over the real DOM bridge.
///
/// Sizes are fixed constants so the declared operation counts are exact and a
/// behavior change shows up as an operation mismatch instead of a faster score.
#[must_use]
pub fn local_workload() -> PerfWorkload {
    PerfWorkload {
        name: "speedometer-local".to_owned(),
        scenarios: vec![
            PerfScenario {
                name: "dom-create".to_owned(),
                source: function_source(&format!(
                    "{}\n  return ops;",
                    table_build_source(TABLE_ROWS, TABLE_CELLS)
                )),
                operations_per_iteration: table_build_operations(TABLE_ROWS, TABLE_CELLS),
            },
            PerfScenario {
                name: "dom-update".to_owned(),
                source: function_source(&format!(
                    "{}\n  var rows = host.querySelectorAll(\"tr\");\n  ops += 1;\n  var updated = 0;\n  for (var i = 0; i < rows.length; i += 1) {{\n    var row = rows[i];\n    var cells = row.children;\n    ops += 2;\n    for (var j = 0; j < cells.length; j += 1) {{\n      var cell = cells[j];\n      cell.textContent = \"u\" + i + \":\" + j;\n      cell.setAttribute(\"data-updated\", \"1\");\n      ops += 3;\n      updated += 1;\n    }}\n    row.setAttribute(\"data-active\", \"1\");\n    ops += 1;\n  }}\n  if (updated !== {TABLE_ROWS} * {TABLE_CELLS}) {{ throw new Error(\"update mismatch\"); }}\n  return ops;",
                    table_build_source(TABLE_ROWS, TABLE_CELLS),
                )),
                operations_per_iteration: table_build_operations(TABLE_ROWS, TABLE_CELLS)
                    + 1
                    + TABLE_ROWS * (3 + TABLE_CELLS * 3),
            },
            PerfScenario {
                name: "dom-query".to_owned(),
                source: function_source(&format!(
                    "var host = document.getElementById(\"perf-root\");\n  host.textContent = \"\";\n  var list = document.createElement(\"ul\");\n  var ops = 2;\n  for (var i = 0; i < {QUERY_ITEMS}; i += 1) {{\n    var item = document.createElement(\"li\");\n    item.setAttribute(\"class\", i % 2 === 0 ? \"item even\" : \"item odd\");\n    item.setAttribute(\"data-index\", String(i));\n    item.textContent = \"item \" + i;\n    list.appendChild(item);\n    ops += 5;\n  }}\n  host.appendChild(list);\n  ops += 1;\n  for (var round = 0; round < {QUERY_ROUNDS}; round += 1) {{\n    var all = document.querySelectorAll(\".item\");\n    var odd = document.getElementsByClassName(\"odd\");\n    var root = document.getElementById(\"perf-root\");\n    ops += 3;\n    if (all.length !== {QUERY_ITEMS} || odd.length !== {QUERY_ITEMS} / 2 || root === null) {{\n      throw new Error(\"query mismatch\");\n    }}\n  }}\n  return ops;",
                )),
                operations_per_iteration: 3 + QUERY_ITEMS * 5 + QUERY_ROUNDS * 3,
            },
            PerfScenario {
                name: "dom-events".to_owned(),
                source: function_source(&format!(
                    "var host = document.getElementById(\"perf-root\");\n  host.textContent = \"\";\n  var list = document.createElement(\"ul\");\n  var clicks = 0;\n  function onClick() {{ clicks += 1; }}\n  host.addEventListener(\"click\", onClick);\n  var ops = 3;\n  for (var i = 0; i < {EVENT_TARGETS}; i += 1) {{\n    var button = document.createElement(\"li\");\n    button.setAttribute(\"data-index\", String(i));\n    list.appendChild(button);\n    ops += 3;\n  }}\n  host.appendChild(list);\n  ops += 1;\n  for (var c = 0; c < {EVENT_CLICKS}; c += 1) {{\n    var target = list.children[c % {EVENT_TARGETS}];\n    var event = new Event(\"click\", {{ bubbles: true }});\n    target.dispatchEvent(event);\n    ops += 4;\n  }}\n  host.removeEventListener(\"click\", onClick);\n  ops += 1;\n  if (clicks !== {EVENT_CLICKS}) {{ throw new Error(\"click mismatch\"); }}\n  return ops;",
                )),
                operations_per_iteration: 3 + EVENT_TARGETS * 3 + 1 + EVENT_CLICKS * 4 + 1,
            },
        ],
    }
}

fn function_source(body: &str) -> String {
    format!("function () {{\n  \"use strict\";\n  {body}\n}}")
}

fn table_build_source(rows: u64, cells: u64) -> String {
    format!(
        "var host = document.getElementById(\"perf-root\");\n  host.textContent = \"\";\n  var ops = 2;\n  var tbody = document.createElement(\"tbody\");\n  for (var r = 0; r < {rows}; r += 1) {{\n    var tr = document.createElement(\"tr\");\n    tr.setAttribute(\"data-row\", String(r));\n    ops += 2;\n    for (var c = 0; c < {cells}; c += 1) {{\n      var td = document.createElement(\"td\");\n      td.setAttribute(\"data-col\", String(c));\n      td.textContent = \"r\" + r + \"c\" + c;\n      tr.appendChild(td);\n      ops += 4;\n    }}\n    tbody.appendChild(tr);\n    ops += 1;\n  }}\n  host.appendChild(tbody);\n  ops += 1;"
    )
}

const fn table_build_operations(rows: u64, cells: u64) -> u64 {
    3 + rows * (3 + cells * 4)
}

/// Runs `workload` over one shell event loop, one JavaScript realm, and one DOM
/// document, returning a report whose latency arrays are the measured samples.
///
/// Every scenario must return its declared operation count, including during
/// warm-up. A mismatch aborts the run with [`PerfError::OperationMismatch`]: a
/// workload that silently performs less work must not produce a better score.
///
/// # Errors
/// Returns [`PerfError`] for an invalid workload, a realm/DOM failure, a scenario
/// exception, or an operation-count mismatch.
pub fn run_workload(
    workload: &PerfWorkload,
    options: PerfRunOptions,
) -> Result<PerfReport, PerfError> {
    validate_workload(workload, options)?;
    let mut shell = EventLoop::with_config(GcConfig::default())
        .map_err(|error| PerfError::Harness(error.to_string()))?;
    shell
        .window()
        .install_dom()
        .map_err(|error| PerfError::Harness(error.to_string()))?;
    shell
        .window()
        .set_document_html(WORKLOAD_DOCUMENT)
        .map_err(|error| PerfError::Harness(error.to_string()))?;
    install_scenarios(&mut shell, workload)?;

    for _ in 0..options.warmup {
        for (index, scenario) in workload.scenarios.iter().enumerate() {
            let (reported, _) = run_scenario(&mut shell, index, scenario)?;
            if reported != scenario.operations_per_iteration {
                return Err(operation_mismatch(scenario, reported));
            }
        }
    }

    let mut latencies: Vec<Vec<f64>> = workload
        .scenarios
        .iter()
        .map(|_| Vec::with_capacity(options.iterations))
        .collect();
    let mut iteration_totals = Vec::with_capacity(options.iterations);
    for _ in 0..options.iterations {
        let mut total_ns = 0.0;
        for (index, scenario) in workload.scenarios.iter().enumerate() {
            let (reported, latency_ns) = run_scenario(&mut shell, index, scenario)?;
            if reported != scenario.operations_per_iteration {
                return Err(operation_mismatch(scenario, reported));
            }
            let Some(samples) = latencies.get_mut(index) else {
                return Err(PerfError::Harness(format!(
                    "scenario '{}' has no sample bucket",
                    scenario.name
                )));
            };
            samples.push(latency_ns);
            total_ns += latency_ns;
        }
        iteration_totals.push(total_ns);
    }

    let scenarios = workload
        .scenarios
        .iter()
        .zip(latencies)
        .map(|(scenario, samples)| {
            summarize_scenario(&scenario.name, scenario.operations_per_iteration, samples)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let totals = summarize_totals(&scenarios, &iteration_totals)?;
    Ok(PerfReport {
        workload: workload.name.clone(),
        iterations: options.iterations,
        warmup: options.warmup,
        scenarios,
        totals,
    })
}

fn validate_workload(workload: &PerfWorkload, options: PerfRunOptions) -> Result<(), PerfError> {
    if options.iterations == 0 {
        return Err(PerfError::NoIterations);
    }
    if workload.scenarios.is_empty() {
        return Err(PerfError::NoScenarios);
    }
    let mut names = BTreeSet::new();
    for scenario in &workload.scenarios {
        if !names.insert(scenario.name.as_str()) {
            return Err(PerfError::DuplicateScenario(scenario.name.clone()));
        }
        if scenario.operations_per_iteration == 0 {
            return Err(PerfError::ZeroOperations(scenario.name.clone()));
        }
    }
    Ok(())
}

fn operation_mismatch(scenario: &PerfScenario, actual: u64) -> PerfError {
    PerfError::OperationMismatch {
        scenario: scenario.name.clone(),
        expected: scenario.operations_per_iteration,
        actual,
    }
}

fn install_scenarios(shell: &mut EventLoop, workload: &PerfWorkload) -> Result<(), PerfError> {
    let mut source = String::from("window.__perf_scenarios = [\n");
    for scenario in &workload.scenarios {
        source.push_str(&scenario.source);
        source.push_str(",\n");
    }
    source.push_str("];");
    shell
        .window()
        .eval(&source)
        .map_err(|error| PerfError::Harness(format!("scenario install failed: {error}")))?;
    Ok(())
}

/// Runs one scenario iteration and returns its reported operation count and
/// wall-clock latency.
fn run_scenario(
    shell: &mut EventLoop,
    index: usize,
    scenario: &PerfScenario,
) -> Result<(u64, f64), PerfError> {
    let script = format!("window.__perf_scenarios[{index}]()");
    shell.queue_task(
        TaskSource::UserInteraction,
        Task {
            script,
            microtasks: Vec::new(),
        },
    );
    let started = Instant::now();
    let turn = shell.run_one();
    let elapsed = started.elapsed();
    match turn {
        Turn::Completed(outcome) => {
            let reported = outcome.value.trim().parse::<u64>().map_err(|_| {
                PerfError::Harness(format!(
                    "scenario '{}' returned a non-integer completion '{}'",
                    scenario.name, outcome.value
                ))
            })?;
            Ok((reported, nanoseconds(elapsed).max(1.0)))
        }
        Turn::Threw(message) => Err(PerfError::Harness(format!(
            "scenario '{}' threw: {message}",
            scenario.name
        ))),
        Turn::Checkpoint => Err(PerfError::Harness(format!(
            "scenario '{}' did not run",
            scenario.name
        ))),
        Turn::StorageEvent(_) => Err(PerfError::Harness(format!(
            "scenario '{}' observed an unrelated storage event",
            scenario.name
        ))),
    }
}

fn summarize_scenario(
    name: &str,
    operations_per_iteration: u64,
    latency_ns: Vec<f64>,
) -> Result<PerfScenarioReport, PerfError> {
    if latency_ns.is_empty() {
        return Err(PerfError::EmptySamples);
    }
    let operations = operations_as_f64(operations_per_iteration);
    let throughput: Vec<f64> = latency_ns
        .iter()
        .map(|latency| operations * 1.0e9 / latency.max(1.0))
        .collect();
    Ok(PerfScenarioReport {
        name: name.to_owned(),
        operations_per_iteration,
        iterations: latency_ns.len(),
        ops_per_sec: median(&throughput)?,
        p50_ns: percentile(&latency_ns, 0.50)?,
        p99_ns: percentile(&latency_ns, 0.99)?,
        latency_ns,
    })
}

fn summarize_totals(
    scenarios: &[PerfScenarioReport],
    iteration_totals: &[f64],
) -> Result<PerfTotals, PerfError> {
    let operations_per_iteration = scenarios
        .iter()
        .try_fold(0u64, |total, scenario| {
            total.checked_add(scenario.operations_per_iteration)
        })
        .ok_or(PerfError::NonFinite)?;
    let iterations = u64::try_from(iteration_totals.len()).map_err(|_| PerfError::NonFinite)?;
    let operations = operations_per_iteration
        .checked_mul(iterations)
        .ok_or(PerfError::NonFinite)?;
    let total_ns: f64 = iteration_totals.iter().sum();
    Ok(PerfTotals {
        operations,
        ops_per_sec: operations_as_f64(operations) * 1.0e9 / total_ns.max(1.0),
        p50_ns: percentile(iteration_totals, 0.50)?,
        p99_ns: percentile(iteration_totals, 0.99)?,
        iterations: iteration_totals.len(),
    })
}

fn throughput_samples(scenario: &PerfScenarioReport) -> Vec<f64> {
    let operations = operations_as_f64(scenario.operations_per_iteration);
    scenario
        .latency_ns
        .iter()
        .map(|latency| operations * 1.0e9 / latency.max(1.0))
        .collect()
}

/// Compares `current` against a recorded `baseline` report.
///
/// Throughput is gated with the median+MAD noise band
/// ([`evaluate_perf_gate`], higher-is-better). The p99 latency is gated with the
/// configured relative/absolute tail floor, because a tail statistic recorded in
/// one run has no within-statistic sample set to band with MAD.
///
/// # Errors
/// Returns [`PerfError`] when either report is structurally unusable or the
/// tail floors are non-finite/negative.
pub fn compare_ratchet(
    baseline: &PerfReport,
    current: &PerfReport,
    config: PerfRatchetConfig,
) -> Result<PerfRatchetOutcome, PerfError> {
    validate_report(baseline)?;
    validate_report(current)?;
    if !config.tail_relative_floor.is_finite()
        || !config.tail_absolute_floor.is_finite()
        || config.tail_relative_floor < 0.0
        || config.tail_absolute_floor < 0.0
    {
        return Err(PerfError::NonFinite);
    }
    let mut outcome = PerfRatchetOutcome {
        workload: baseline.workload.clone(),
        regressions: Vec::new(),
        violations: Vec::new(),
    };
    if baseline.workload != current.workload {
        outcome.violations.push(PerfViolation {
            kind: "workload",
            scenario: String::new(),
            detail: format!(
                "baseline workload '{}' does not match current workload '{}'",
                baseline.workload, current.workload
            ),
        });
        return Ok(outcome);
    }
    let baseline_by_name: BTreeMap<&str, &PerfScenarioReport> = baseline
        .scenarios
        .iter()
        .map(|scenario| (scenario.name.as_str(), scenario))
        .collect();
    let current_by_name: BTreeMap<&str, &PerfScenarioReport> = current
        .scenarios
        .iter()
        .map(|scenario| (scenario.name.as_str(), scenario))
        .collect();
    for name in baseline_by_name.keys() {
        if !current_by_name.contains_key(name) {
            outcome.violations.push(PerfViolation {
                kind: "scenario-missing",
                scenario: (*name).to_owned(),
                detail: format!("scenario '{name}' is missing from the current run"),
            });
        }
    }
    for name in current_by_name.keys() {
        if !baseline_by_name.contains_key(name) {
            outcome.violations.push(PerfViolation {
                kind: "scenario-added",
                scenario: (*name).to_owned(),
                detail: format!("scenario '{name}' is not in the baseline; re-record it"),
            });
        }
    }
    for (name, baseline_scenario) in &baseline_by_name {
        let Some(current_scenario) = current_by_name.get(name) else {
            continue;
        };
        if baseline_scenario.operations_per_iteration != current_scenario.operations_per_iteration {
            outcome.violations.push(PerfViolation {
                kind: "operations",
                scenario: (*name).to_owned(),
                detail: format!(
                    "scenario '{name}' declares {} operations per iteration, baseline declares {}",
                    current_scenario.operations_per_iteration,
                    baseline_scenario.operations_per_iteration
                ),
            });
            continue;
        }
        let gate = evaluate_perf_gate(
            &throughput_samples(baseline_scenario),
            &throughput_samples(current_scenario),
            PerfDirection::HigherIsBetter,
            config.throughput,
        )?;
        if gate.regression_blocked {
            outcome.regressions.push(PerfRegression {
                scenario: (*name).to_owned(),
                metric: PerfMetric::OpsPerSec,
                baseline: gate.baseline.median,
                current: gate.current_median,
                half_width: gate.baseline.half_width,
            });
        }
        let half_width = (baseline_scenario.p99_ns.abs() * config.tail_relative_floor)
            .max(config.tail_absolute_floor);
        if current_scenario.p99_ns - baseline_scenario.p99_ns > half_width {
            outcome.regressions.push(PerfRegression {
                scenario: (*name).to_owned(),
                metric: PerfMetric::P99Ns,
                baseline: baseline_scenario.p99_ns,
                current: current_scenario.p99_ns,
                half_width,
            });
        }
    }
    Ok(outcome)
}

/// Validates the structural invariants of a report or baseline document.
///
/// # Errors
/// Returns [`PerfError::Malformed`] for impossible counts or sample lengths and
/// [`PerfError::NonFinite`] for non-finite statistics.
pub fn validate_report(report: &PerfReport) -> Result<(), PerfError> {
    if report.iterations == 0 {
        return Err(PerfError::NoIterations);
    }
    if report.scenarios.is_empty() {
        return Err(PerfError::NoScenarios);
    }
    let mut names = BTreeSet::new();
    for scenario in &report.scenarios {
        if !names.insert(scenario.name.as_str()) {
            return Err(PerfError::Malformed(format!(
                "duplicate scenario '{}'",
                scenario.name
            )));
        }
        if scenario.iterations != report.iterations
            || scenario.latency_ns.len() != report.iterations
        {
            return Err(PerfError::Malformed(format!(
                "scenario '{}' has {} samples for {} iterations",
                scenario.name,
                scenario.latency_ns.len(),
                report.iterations
            )));
        }
        if scenario.operations_per_iteration == 0 {
            return Err(PerfError::ZeroOperations(scenario.name.clone()));
        }
        validate_samples(&scenario.latency_ns)?;
        if !scenario.ops_per_sec.is_finite()
            || !scenario.p50_ns.is_finite()
            || !scenario.p99_ns.is_finite()
            || scenario.ops_per_sec < 0.0
            || scenario.p50_ns < 0.0
            || scenario.p99_ns < 0.0
        {
            return Err(PerfError::NonFinite);
        }
    }
    let expected_operations = report
        .scenarios
        .iter()
        .try_fold(0u64, |total, scenario| {
            total.checked_add(scenario.operations_per_iteration)
        })
        .and_then(|per_iteration| {
            per_iteration.checked_mul(u64::try_from(report.iterations).ok()?)
        });
    if report.totals.iterations != report.iterations
        || expected_operations != Some(report.totals.operations)
        || !report.totals.ops_per_sec.is_finite()
        || !report.totals.p50_ns.is_finite()
        || !report.totals.p99_ns.is_finite()
        || report.totals.ops_per_sec < 0.0
        || report.totals.p50_ns < 0.0
        || report.totals.p99_ns < 0.0
    {
        return Err(PerfError::Malformed("invalid run totals".to_owned()));
    }
    Ok(())
}

/// Serialises a report (which is also the baseline document) as deterministic JSON.
#[must_use]
pub fn report_json(report: &PerfReport) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(REPORT_SCHEMA.to_owned()),
    );
    root.insert(
        "workload".to_owned(),
        JsonValue::String(report.workload.clone()),
    );
    root.insert("iterations".to_owned(), json_usize(report.iterations));
    root.insert("warmup".to_owned(), json_usize(report.warmup));
    root.insert(
        "scenarios".to_owned(),
        JsonValue::Array(report.scenarios.iter().map(scenario_json).collect()),
    );
    let mut totals = BTreeMap::new();
    totals.insert("operations".to_owned(), json_u64(report.totals.operations));
    totals.insert(
        "ops_per_sec".to_owned(),
        JsonValue::Number(report.totals.ops_per_sec),
    );
    totals.insert("p50_ns".to_owned(), JsonValue::Number(report.totals.p50_ns));
    totals.insert("p99_ns".to_owned(), JsonValue::Number(report.totals.p99_ns));
    totals.insert(
        "iterations".to_owned(),
        json_usize(report.totals.iterations),
    );
    root.insert("totals".to_owned(), JsonValue::Object(totals));
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

/// Parses a report or baseline document produced by [`report_json`].
///
/// # Errors
/// Returns [`PerfError::Malformed`] for JSON/schema/shape problems and
/// [`PerfError::NonFinite`] for non-finite statistics.
pub fn parse_report(json: &str) -> Result<PerfReport, PerfError> {
    let root = parse_json(json).map_err(|error| PerfError::Malformed(format!("JSON: {error}")))?;
    let object = as_object(&root, "report")?;
    let schema = required_str(object, "schema", "report")?;
    if schema != REPORT_SCHEMA {
        return Err(PerfError::Malformed(format!(
            "unexpected schema '{schema}', expected '{REPORT_SCHEMA}'"
        )));
    }
    let workload = required_str(object, "workload", "report")?.to_owned();
    let iterations = required_usize(object, "iterations", "report")?;
    let warmup = required_usize(object, "warmup", "report")?;
    let scenario_values = required_array(object, "scenarios", "report")?;
    let mut scenarios = Vec::with_capacity(scenario_values.len());
    for (index, value) in scenario_values.iter().enumerate() {
        let row = as_object(value, &format!("scenarios[{index}]"))?;
        let name = required_str(row, "name", "scenario")?.to_owned();
        let operations_per_iteration = required_u64(row, "operations_per_iteration", "scenario")?;
        let scenario_iterations = required_usize(row, "iterations", "scenario")?;
        let ops_per_sec = required_f64(row, "ops_per_sec", "scenario")?;
        let p50_ns = required_f64(row, "p50_ns", "scenario")?;
        let p99_ns = required_f64(row, "p99_ns", "scenario")?;
        let latencies = required_array(row, "latency_ns", "scenario")?;
        let latency_ns = latencies
            .iter()
            .map(|value| {
                value.as_f64().ok_or_else(|| {
                    PerfError::Malformed(format!("scenario '{name}' latency_ns must be numbers"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        scenarios.push(PerfScenarioReport {
            name,
            operations_per_iteration,
            iterations: scenario_iterations,
            ops_per_sec,
            p50_ns,
            p99_ns,
            latency_ns,
        });
    }
    let totals_object = as_object(
        object
            .get("totals")
            .ok_or_else(|| PerfError::Malformed("report is missing 'totals'".to_owned()))?,
        "totals",
    )?;
    let totals = PerfTotals {
        operations: required_u64(totals_object, "operations", "totals")?,
        ops_per_sec: required_f64(totals_object, "ops_per_sec", "totals")?,
        p50_ns: required_f64(totals_object, "p50_ns", "totals")?,
        p99_ns: required_f64(totals_object, "p99_ns", "totals")?,
        iterations: required_usize(totals_object, "iterations", "totals")?,
    };
    let report = PerfReport {
        workload,
        iterations,
        warmup,
        scenarios,
        totals,
    };
    validate_report(&report)?;
    Ok(report)
}

/// Serialises a ratchet outcome as deterministic JSON.
#[must_use]
pub fn ratchet_json(outcome: &PerfRatchetOutcome) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "schema".to_owned(),
        JsonValue::String(RATCHET_SCHEMA.to_owned()),
    );
    root.insert(
        "workload".to_owned(),
        JsonValue::String(outcome.workload.clone()),
    );
    root.insert("clean".to_owned(), JsonValue::Bool(outcome.is_clean()));
    root.insert(
        "regressions".to_owned(),
        JsonValue::Array(
            outcome
                .regressions
                .iter()
                .map(|regression| {
                    let mut row = BTreeMap::new();
                    row.insert(
                        "scenario".to_owned(),
                        JsonValue::String(regression.scenario.clone()),
                    );
                    row.insert(
                        "metric".to_owned(),
                        JsonValue::String(regression.metric.as_str().to_owned()),
                    );
                    row.insert(
                        "baseline".to_owned(),
                        JsonValue::Number(regression.baseline),
                    );
                    row.insert("current".to_owned(), JsonValue::Number(regression.current));
                    row.insert(
                        "half_width".to_owned(),
                        JsonValue::Number(regression.half_width),
                    );
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    root.insert(
        "violations".to_owned(),
        JsonValue::Array(
            outcome
                .violations
                .iter()
                .map(|violation| {
                    let mut row = BTreeMap::new();
                    row.insert(
                        "kind".to_owned(),
                        JsonValue::String(violation.kind.to_owned()),
                    );
                    row.insert(
                        "scenario".to_owned(),
                        JsonValue::String(violation.scenario.clone()),
                    );
                    row.insert(
                        "detail".to_owned(),
                        JsonValue::String(violation.detail.clone()),
                    );
                    JsonValue::Object(row)
                })
                .collect(),
        ),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn scenario_json(scenario: &PerfScenarioReport) -> JsonValue {
    let mut row = BTreeMap::new();
    row.insert("name".to_owned(), JsonValue::String(scenario.name.clone()));
    row.insert(
        "operations_per_iteration".to_owned(),
        json_u64(scenario.operations_per_iteration),
    );
    row.insert("iterations".to_owned(), json_usize(scenario.iterations));
    row.insert(
        "ops_per_sec".to_owned(),
        JsonValue::Number(scenario.ops_per_sec),
    );
    row.insert("p50_ns".to_owned(), JsonValue::Number(scenario.p50_ns));
    row.insert("p99_ns".to_owned(), JsonValue::Number(scenario.p99_ns));
    row.insert(
        "latency_ns".to_owned(),
        JsonValue::Array(
            scenario
                .latency_ns
                .iter()
                .map(|latency| JsonValue::Number(*latency))
                .collect(),
        ),
    );
    JsonValue::Object(row)
}

fn as_object<'a>(
    value: &'a JsonValue,
    what: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, PerfError> {
    value
        .as_object()
        .ok_or_else(|| PerfError::Malformed(format!("{what} must be a JSON object")))
}

fn required_str<'a>(
    object: &'a BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<&'a str, PerfError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| PerfError::Malformed(format!("{what} is missing string '{key}'")))
}

fn required_array<'a>(
    object: &'a BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<&'a [JsonValue], PerfError> {
    object
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| PerfError::Malformed(format!("{what} is missing array '{key}'")))
}

fn required_f64(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<f64, PerfError> {
    object
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| PerfError::Malformed(format!("{what} is missing number '{key}'")))
}

fn required_u64(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<u64, PerfError> {
    object
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| PerfError::Malformed(format!("{what} is missing integer '{key}'")))
}

fn required_usize(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<usize, PerfError> {
    usize::try_from(required_u64(object, key, what)?)
        .map_err(|_| PerfError::Malformed(format!("{what} integer '{key}' is out of range")))
}

#[allow(clippy::cast_precision_loss)]
fn operations_as_f64(operations: u64) -> f64 {
    operations as f64
}

#[allow(clippy::cast_precision_loss)]
fn index_as_f64(index: usize) -> f64 {
    index as f64
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn floor_as_usize(value: f64) -> usize {
    value.floor() as usize
}

#[allow(clippy::cast_precision_loss)]
fn nanoseconds(duration: Duration) -> f64 {
    duration.as_nanos() as f64
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn json_usize(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_mad_are_robust() -> Result<(), PerfError> {
        assert_eq!(median(&[3.0, 1.0, 2.0])?, 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0])?, 2.5);
        let band = compute_noise_band(
            &[10.0, 10.2, 9.8, 10.1, 9.9],
            NoiseBandConfig {
                mad_multiplier: 3.0,
                relative_floor: 0.0,
                absolute_floor: 0.0,
            },
        )?;
        assert_eq!(band.median, 10.0);
        assert!(band.mad > 0.0);
        assert!(band.half_width > band.scaled_mad);
        Ok(())
    }

    #[test]
    fn gate_blocks_only_regressions_beyond_noise() -> Result<(), PerfError> {
        let baseline = [100.0, 101.0, 99.0, 100.5, 99.5];
        let config = NoiseBandConfig {
            mad_multiplier: 3.0,
            relative_floor: 0.01,
            absolute_floor: 0.0,
        };
        let inside = evaluate_perf_gate(
            &baseline,
            &[100.4, 100.6, 100.5],
            PerfDirection::LowerIsBetter,
            config,
        )?;
        assert!(!inside.regression_blocked);
        let outside = evaluate_perf_gate(
            &baseline,
            &[103.0, 103.1, 103.2],
            PerfDirection::LowerIsBetter,
            config,
        )?;
        assert!(outside.regression_blocked);
        let throughput = evaluate_perf_gate(
            &baseline,
            &[97.0, 96.9, 96.8],
            PerfDirection::HigherIsBetter,
            config,
        )?;
        assert!(throughput.regression_blocked);
        Ok(())
    }

    #[test]
    fn rejects_empty_and_nonfinite_inputs() {
        assert_eq!(median(&[]), Err(PerfError::EmptySamples));
        assert_eq!(median(&[f64::NAN]), Err(PerfError::NonFinite));
    }
}

#[cfg(test)]
mod harness_tests {
    use super::*;

    fn scenario_report(
        name: &str,
        operations: u64,
        latencies: &[f64],
    ) -> Result<PerfScenarioReport, PerfError> {
        summarize_scenario(name, operations, latencies.to_vec())
    }

    fn report(
        workload: &str,
        scenarios: Vec<PerfScenarioReport>,
        iterations: usize,
    ) -> Result<PerfReport, PerfError> {
        let iteration_totals = (0..iterations)
            .map(|iteration| {
                scenarios
                    .iter()
                    .filter_map(|scenario| scenario.latency_ns.get(iteration).copied())
                    .sum()
            })
            .collect::<Vec<_>>();
        let totals = summarize_totals(&scenarios, &iteration_totals)?;
        Ok(PerfReport {
            workload: workload.to_owned(),
            iterations,
            warmup: 0,
            scenarios,
            totals,
        })
    }

    fn strict_config() -> PerfRatchetConfig {
        PerfRatchetConfig {
            throughput: NoiseBandConfig {
                mad_multiplier: 3.0,
                relative_floor: 0.0,
                absolute_floor: 0.0,
            },
            tail_relative_floor: 0.0,
            tail_absolute_floor: 0.0,
        }
    }

    #[test]
    fn percentile_interpolates_and_rejects_bad_input() -> Result<(), PerfError> {
        let samples = [100.0, 100.0, 100.0, 100.0, 200.0];
        assert_eq!(percentile(&samples, 0.50)?, 100.0);
        assert!((percentile(&samples, 0.99)? - 196.0).abs() < 1.0e-9);
        assert_eq!(percentile(&[7.0], 0.99)?, 7.0);
        assert_eq!(percentile(&[], 0.50), Err(PerfError::EmptySamples));
        assert_eq!(percentile(&samples, 0.0), Err(PerfError::NonFinite));
        assert_eq!(percentile(&samples, 1.5), Err(PerfError::NonFinite));
        Ok(())
    }

    #[test]
    fn report_json_round_trips_deterministically() -> Result<(), PerfError> {
        let scenarios = vec![
            scenario_report("a", 1000, &[100.0, 110.0, 120.0])?,
            scenario_report("b", 500, &[50.0, 60.0, 70.0])?,
        ];
        let original = report("local", scenarios, 3)?;
        let json = report_json(&original);
        let parsed = parse_report(&json)?;
        assert_eq!(parsed, original);
        assert_eq!(report_json(&parsed), json);
        assert!(json.contains("\"schema\": \"aux-engine-perf/1\""));
        Ok(())
    }

    #[test]
    fn validate_report_rejects_inconsistent_totals() -> Result<(), PerfError> {
        let mut report = report(
            "local",
            vec![scenario_report("dom", 1000, &[100.0, 100.0])?],
            2,
        )?;
        report.totals.operations -= 1;
        assert!(matches!(
            validate_report(&report),
            Err(PerfError::Malformed(_))
        ));
        let json = report_json(&report);
        assert!(matches!(parse_report(&json), Err(PerfError::Malformed(_))));
        Ok(())
    }

    #[test]
    fn ratchet_blocks_throughput_and_tail_regressions() -> Result<(), PerfError> {
        let baseline = report(
            "local",
            vec![scenario_report("dom", 1000, &[1000.0; 5])?],
            5,
        )?;
        let steady = report(
            "local",
            vec![scenario_report("dom", 1000, &[1000.0; 5])?],
            5,
        )?;
        assert!(compare_ratchet(&baseline, &steady, strict_config())?.is_clean());

        let slower = report(
            "local",
            vec![scenario_report("dom", 1000, &[1100.0; 5])?],
            5,
        )?;
        let outcome = compare_ratchet(&baseline, &slower, strict_config())?;
        assert!(!outcome.is_clean());
        assert!(
            outcome
                .regressions
                .iter()
                .any(|regression| regression.metric == PerfMetric::OpsPerSec)
        );

        let tail = report(
            "local",
            vec![scenario_report(
                "dom",
                1000,
                &[1000.0, 1000.0, 1000.0, 1000.0, 2000.0],
            )?],
            5,
        )?;
        let outcome = compare_ratchet(&baseline, &tail, strict_config())?;
        assert_eq!(outcome.regressions.len(), 1);
        assert_eq!(outcome.regressions[0].metric, PerfMetric::P99Ns);
        assert!(outcome.regressions[0].current > outcome.regressions[0].baseline);
        Ok(())
    }

    #[test]
    fn ratchet_reports_structural_violations() -> Result<(), PerfError> {
        let baseline = report(
            "local",
            vec![
                scenario_report("keep", 1000, &[100.0, 100.0])?,
                scenario_report("gone", 1000, &[100.0, 100.0])?,
            ],
            2,
        )?;

        let missing = report(
            "local",
            vec![scenario_report("keep", 1000, &[100.0, 100.0])?],
            2,
        )?;
        let outcome = compare_ratchet(&baseline, &missing, strict_config())?;
        assert_eq!(outcome.violations.len(), 1);
        assert_eq!(outcome.violations[0].kind, "scenario-missing");
        assert_eq!(outcome.violations[0].scenario, "gone");

        let changed = report(
            "local",
            vec![
                scenario_report("keep", 1001, &[100.0, 100.0])?,
                scenario_report("gone", 1000, &[100.0, 100.0])?,
            ],
            2,
        )?;
        let outcome = compare_ratchet(&baseline, &changed, strict_config())?;
        assert_eq!(outcome.violations.len(), 1);
        assert_eq!(outcome.violations[0].kind, "operations");

        let added = report(
            "local",
            vec![
                scenario_report("keep", 1000, &[100.0, 100.0])?,
                scenario_report("gone", 1000, &[100.0, 100.0])?,
                scenario_report("new", 1000, &[100.0, 100.0])?,
            ],
            2,
        )?;
        let outcome = compare_ratchet(&baseline, &added, strict_config())?;
        assert_eq!(outcome.violations.len(), 1);
        assert_eq!(outcome.violations[0].kind, "scenario-added");
        assert_eq!(outcome.violations[0].scenario, "new");

        let renamed = report(
            "different",
            vec![
                scenario_report("keep", 1000, &[100.0, 100.0])?,
                scenario_report("gone", 1000, &[100.0, 100.0])?,
            ],
            2,
        )?;
        let outcome = compare_ratchet(&baseline, &renamed, strict_config())?;
        assert_eq!(outcome.violations.len(), 1);
        assert_eq!(outcome.violations[0].kind, "workload");
        Ok(())
    }

    #[test]
    fn ratchet_json_is_complete_and_deterministic() -> Result<(), PerfError> {
        let baseline = report(
            "local",
            vec![scenario_report("dom", 1000, &[100.0, 100.0])?],
            2,
        )?;
        let slower = report(
            "local",
            vec![scenario_report("dom", 1000, &[110.0, 110.0])?],
            2,
        )?;
        let outcome = compare_ratchet(&baseline, &slower, strict_config())?;
        let json = ratchet_json(&outcome);
        assert!(json.contains("\"schema\": \"aux-engine-perf-ratchet/1\""));
        assert!(json.contains("\"clean\": false"));
        assert!(json.contains("\"metric\": \"ops_per_sec\""));
        assert_eq!(ratchet_json(&outcome), json);
        Ok(())
    }

    #[test]
    fn local_workload_declares_exact_operation_counts() {
        let workload = local_workload();
        assert_eq!(workload.name, "speedometer-local");
        let names: Vec<&str> = workload
            .scenarios
            .iter()
            .map(|scenario| scenario.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["dom-create", "dom-update", "dom-query", "dom-events"]
        );
        let operations: Vec<u64> = workload
            .scenarios
            .iter()
            .map(|scenario| scenario.operations_per_iteration)
            .collect();
        assert_eq!(
            operations,
            [
                table_build_operations(TABLE_ROWS, TABLE_CELLS),
                table_build_operations(TABLE_ROWS, TABLE_CELLS)
                    + 1
                    + TABLE_ROWS * (3 + TABLE_CELLS * 3),
                3 + QUERY_ITEMS * 5 + QUERY_ROUNDS * 3,
                3 + EVENT_TARGETS * 3 + 1 + EVENT_CLICKS * 4 + 1,
            ]
        );
        assert!(
            workload
                .scenarios
                .iter()
                .all(|scenario| scenario.source.starts_with("function () {"))
        );
    }

    // Requires `ae_gc::cage` (`mmap` with `PROT_NONE`), which Miri does not support.
    #[cfg(not(miri))]
    #[test]
    fn run_workload_executes_scenarios_round_robin() -> Result<(), PerfError> {
        let workload = PerfWorkload {
            name: "tiny".to_owned(),
            scenarios: vec![
                PerfScenario {
                    name: "noop".to_owned(),
                    source: "function () { return 1; }".to_owned(),
                    operations_per_iteration: 1,
                },
                PerfScenario {
                    name: "dom".to_owned(),
                    source: "function () { var d = document.createElement(\"div\"); d.setAttribute(\"a\", \"b\"); return 2; }".to_owned(),
                    operations_per_iteration: 2,
                },
            ],
        };
        let report = run_workload(
            &workload,
            PerfRunOptions {
                iterations: 3,
                warmup: 1,
            },
        )?;
        assert_eq!(report.iterations, 3);
        assert_eq!(report.totals.operations, 9);
        assert_eq!(report.scenarios.len(), 2);
        for measured in &report.scenarios {
            assert_eq!(measured.iterations, 3);
            assert_eq!(measured.latency_ns.len(), 3);
            assert!(measured.ops_per_sec.is_finite() && measured.ops_per_sec > 0.0);
            assert!(measured.p50_ns > 0.0);
            assert!(measured.p99_ns >= measured.p50_ns);
        }
        assert!(report.totals.ops_per_sec > 0.0);
        assert!(report.totals.p99_ns >= report.totals.p50_ns);
        Ok(())
    }

    // Requires `ae_gc::cage` (`mmap` with `PROT_NONE`), which Miri does not support.
    #[cfg(not(miri))]
    #[test]
    fn local_workload_scenarios_execute_in_the_shell() -> Result<(), PerfError> {
        let workload = local_workload();
        let expected_operations: u64 = workload
            .scenarios
            .iter()
            .map(|scenario| scenario.operations_per_iteration)
            .sum();
        let report = run_workload(
            &workload,
            PerfRunOptions {
                iterations: 1,
                warmup: 0,
            },
        )?;
        assert_eq!(report.iterations, 1);
        assert_eq!(report.scenarios.len(), workload.scenarios.len());
        assert_eq!(report.totals.operations, expected_operations);
        for (scenario, measured) in workload.scenarios.iter().zip(&report.scenarios) {
            assert_eq!(measured.name, scenario.name);
            assert_eq!(
                measured.operations_per_iteration,
                scenario.operations_per_iteration
            );
            assert_eq!(measured.iterations, 1);
            assert_eq!(measured.latency_ns.len(), 1);
            assert!(measured.ops_per_sec.is_finite() && measured.ops_per_sec > 0.0);
            assert!(measured.p50_ns > 0.0);
            assert!(measured.p99_ns >= measured.p50_ns);
        }
        assert!(report.totals.ops_per_sec > 0.0);
        assert!(report.totals.p99_ns >= report.totals.p50_ns);
        Ok(())
    }

    // Requires `ae_gc::cage` (`mmap` with `PROT_NONE`), which Miri does not support.
    #[cfg(not(miri))]
    #[test]
    fn changed_operation_count_aborts_the_run() {
        let mut workload = local_workload();
        if let Some(scenario) = workload.scenarios.first_mut() {
            scenario.operations_per_iteration += 1;
        }
        let result = run_workload(
            &workload,
            PerfRunOptions {
                iterations: 1,
                warmup: 0,
            },
        );
        assert!(matches!(result, Err(PerfError::OperationMismatch { .. })));
    }
}
