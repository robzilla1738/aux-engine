//! WPT `wpt.fyi` report loading, audited exclusions, scoring, and ratchet evaluation.
//!
//! Spec: Aux Engine SPEC §1 (WPT north-star gates) and §24 (Conformance Suites).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;

use ae_specgen::{JsonError, JsonValue, parse_json, to_json_string_pretty};

use crate::{ConformanceSnapshot, DirectoryScore, RatchetRegression, evaluate_ratchet};

/// Machine-readable harness or subtest status used by WPT reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WptStatus {
    /// Test or subtest passed.
    Pass,
    /// Test harness completed without a harness-level error.
    Ok,
    /// Test or subtest failed.
    Fail,
    /// Harness-level error.
    Error,
    /// Test timed out.
    Timeout,
    /// Test or browser process crashed.
    Crash,
    /// Test was deliberately skipped by the runner.
    Skip,
    /// Test was not run.
    NotRun,
    /// A declared test precondition was not met.
    PreconditionFailed,
}

impl WptStatus {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "PASS" => Some(Self::Pass),
            "OK" => Some(Self::Ok),
            "FAIL" => Some(Self::Fail),
            "ERROR" => Some(Self::Error),
            "TIMEOUT" => Some(Self::Timeout),
            "CRASH" => Some(Self::Crash),
            "SKIP" => Some(Self::Skip),
            "NOTRUN" => Some(Self::NotRun),
            "PRECONDITION_FAILED" => Some(Self::PreconditionFailed),
            _ => None,
        }
    }

    /// Canonical uppercase WPT spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Ok => "OK",
            Self::Fail => "FAIL",
            Self::Error => "ERROR",
            Self::Timeout => "TIMEOUT",
            Self::Crash => "CRASH",
            Self::Skip => "SKIP",
            Self::NotRun => "NOTRUN",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
        }
    }

    /// Whether this status represents a standards-conforming pass.
    ///
    /// `OK` is a harness-level file status used when a file has no explicit subtest rows;
    /// explicit subtests pass only with `PASS`.
    #[must_use]
    pub const fn is_passing(self) -> bool {
        matches!(self, Self::Pass | Self::Ok)
    }

    /// Whether this result participates in the pass-rate denominator.
    ///
    /// Skipped, not-run, and precondition-inapplicable rows are reported separately by WPT
    /// runners and do not represent an executed conformance measurement.
    #[must_use]
    pub const fn counts_in_denominator(self) -> bool {
        !matches!(self, Self::Skip | Self::NotRun | Self::PreconditionFailed)
    }
}

/// One explicit WPT subtest result.
#[derive(Debug, Clone, PartialEq)]
pub struct WptSubtestResult {
    /// Subtest name.
    pub name: String,
    /// Actual status.
    pub status: WptStatus,
    /// Expected status when the runner emitted one.
    pub expected: Option<WptStatus>,
    /// Optional diagnostic message.
    pub message: Option<String>,
}

/// One test-file row in a `wpt.fyi`/wptrunner JSON report.
#[derive(Debug, Clone, PartialEq)]
pub struct WptTestResult {
    /// WPT test path beginning with `/`.
    pub test: String,
    /// Harness-level test status.
    pub status: WptStatus,
    /// Expected harness-level status when emitted.
    pub expected: Option<WptStatus>,
    /// Optional harness diagnostic.
    pub message: Option<String>,
    /// Duration in milliseconds when emitted.
    pub duration_ms: Option<f64>,
    /// Explicit subtest rows.
    pub subtests: Vec<WptSubtestResult>,
}

/// Parsed `wpt.fyi`/wptrunner JSON report.
#[derive(Debug, Clone, PartialEq)]
pub struct WptFyiReport {
    /// Runner metadata retained as structured JSON values.
    pub run_info: BTreeMap<String, JsonValue>,
    /// Ordered test rows.
    pub results: Vec<WptTestResult>,
}

/// One audited non-standard or deprecated WPT directory exclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WptExclusion {
    /// Top-level WPT directory.
    pub directory: String,
    /// Owner-approved standards justification.
    pub reason: String,
}

/// Parsed `wpt-exclusions.toml` manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WptExclusions {
    /// Ordered audited exclusion entries.
    pub entries: Vec<WptExclusion>,
    /// Fast directory lookup set.
    pub directories: BTreeSet<String>,
}

/// Errors produced by WPT report or exclusion loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WptError {
    /// Filesystem read failure.
    Io(String),
    /// JSON syntax error.
    Json(JsonError),
    /// Valid JSON that does not match the WPT report schema.
    Schema(String),
    /// TOML exclusion manifest syntax/schema error.
    ExclusionManifest(String),
}

impl fmt::Display for WptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "WPT I/O error: {msg}"),
            Self::Json(err) => write!(f, "WPT report JSON error: {err}"),
            Self::Schema(msg) => write!(f, "WPT report schema error: {msg}"),
            Self::ExclusionManifest(msg) => write!(f, "WPT exclusion manifest error: {msg}"),
        }
    }
}

impl std::error::Error for WptError {}

impl From<JsonError> for WptError {
    fn from(err: JsonError) -> Self {
        Self::Json(err)
    }
}

/// Parses a `wpt.fyi`/wptrunner JSON report from text.
///
/// # Errors
/// Returns [`WptError`] for malformed JSON or schema violations.
pub fn parse_wpt_fyi_report(input: &str) -> Result<WptFyiReport, WptError> {
    let root = parse_json(input)?;
    let object = root
        .as_object()
        .ok_or_else(|| WptError::Schema("root must be a JSON object".to_owned()))?;
    let run_info = object
        .get("run_info")
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_default();
    let results_value = object
        .get("results")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| WptError::Schema("missing array field 'results'".to_owned()))?;

    let mut results = Vec::with_capacity(results_value.len());
    for (index, value) in results_value.iter().enumerate() {
        results.push(parse_test_result(value, index)?);
    }
    Ok(WptFyiReport { run_info, results })
}

/// Loads a `wpt.fyi`/wptrunner JSON report from an explicit caller-provided path.
///
/// # Errors
/// Returns [`WptError`] if the file cannot be read or parsed.
pub fn load_wpt_fyi_report(path: &Path) -> Result<WptFyiReport, WptError> {
    let source = fs::read_to_string(path)
        .map_err(|err| WptError::Io(format!("failed to read {}: {err}", path.display())))?;
    parse_wpt_fyi_report(&source)
}

/// Parses the audited `wpt-exclusions.toml` format.
///
/// # Errors
/// Returns [`WptError`] if the TOML subset is malformed, entries are incomplete or duplicated,
/// or `schema_version` is not `1`.
pub fn parse_wpt_exclusions(input: &str) -> Result<WptExclusions, WptError> {
    let mut entries = Vec::new();
    let mut directories = BTreeSet::new();
    let mut schema_version: Option<u64> = None;
    let mut in_entry = false;
    let mut directory: Option<String> = None;
    let mut reason: Option<String> = None;

    for (line_index, raw_line) in input.lines().enumerate() {
        let line_no = line_index + 1;
        let line = strip_toml_comment(raw_line).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if line == "[[exclusion]]" {
            flush_exclusion_entry(
                &mut entries,
                &mut directories,
                &mut in_entry,
                &mut directory,
                &mut reason,
                line_no,
            )?;
            in_entry = true;
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            return Err(WptError::ExclusionManifest(format!(
                "line {line_no}: expected key/value assignment"
            )));
        };
        let key = key.trim();
        let raw_value = raw_value.trim();
        if key == "schema_version" && !in_entry {
            let parsed = raw_value.parse::<u64>().map_err(|_| {
                WptError::ExclusionManifest(format!(
                    "line {line_no}: schema_version must be an integer"
                ))
            })?;
            schema_version = Some(parsed);
            continue;
        }
        if !in_entry {
            return Err(WptError::ExclusionManifest(format!(
                "line {line_no}: key '{key}' outside an [[exclusion]] entry"
            )));
        }
        let value = parse_toml_basic_string(raw_value).map_err(|msg| {
            WptError::ExclusionManifest(format!(
                "line {line_no}: invalid string for '{key}': {msg}"
            ))
        })?;
        match key {
            "directory" => directory = Some(value),
            "reason" => reason = Some(value),
            other => {
                return Err(WptError::ExclusionManifest(format!(
                    "line {line_no}: unsupported exclusion key '{other}'"
                )));
            }
        }
    }
    flush_exclusion_entry(
        &mut entries,
        &mut directories,
        &mut in_entry,
        &mut directory,
        &mut reason,
        input.lines().count() + 1,
    )?;

    if schema_version != Some(1) {
        return Err(WptError::ExclusionManifest(
            "schema_version must be present and equal to 1".to_owned(),
        ));
    }
    Ok(WptExclusions {
        entries,
        directories,
    })
}

/// Loads audited WPT exclusions from an explicit caller-provided path.
///
/// # Errors
/// Returns [`WptError`] if the file cannot be read or parsed.
pub fn load_wpt_exclusions(path: &Path) -> Result<WptExclusions, WptError> {
    let source = fs::read_to_string(path)
        .map_err(|err| WptError::Io(format!("failed to read {}: {err}", path.display())))?;
    parse_wpt_exclusions(&source)
}

/// Computes a per-top-level-directory conformance snapshot from a parsed WPT report.
///
/// Files without explicit subtests contribute one denominator row using their harness status.
/// `SKIP`, `NOTRUN`, and `PRECONDITION_FAILED` rows are excluded from the denominator. Audited
/// excluded directories are omitted entirely.
#[must_use]
pub fn score_wpt_report(
    report: &WptFyiReport,
    exclusions: Option<&WptExclusions>,
) -> ConformanceSnapshot {
    let mut snapshot = ConformanceSnapshot::default();
    for test in &report.results {
        let Some(directory) = wpt_top_level_directory(&test.test) else {
            continue;
        };
        if exclusions.is_some_and(|excluded| excluded.directories.contains(directory)) {
            continue;
        }
        let entry = snapshot
            .directories
            .entry(directory.to_owned())
            .or_insert(DirectoryScore {
                passed: 0,
                total: 0,
            });
        if test.subtests.is_empty() {
            if test.status.counts_in_denominator() {
                entry.total += 1;
                if test.status.is_passing() {
                    entry.passed += 1;
                }
            }
        } else {
            for subtest in &test.subtests {
                if !subtest.status.counts_in_denominator() {
                    continue;
                }
                entry.total += 1;
                if subtest.status.is_passing() {
                    entry.passed += 1;
                }
            }
        }
    }
    snapshot.directories.retain(|_, score| score.total > 0);
    snapshot
}

/// Structural or score regression detected by the strict WPT ratchet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WptRatchetViolation {
    /// Machine-stable violation kind.
    pub kind: &'static str,
    /// Directory or test identifier concerned.
    pub subject: String,
    /// Human-readable deterministic detail.
    pub detail: String,
}

fn violation(
    kind: &'static str,
    subject: impl Into<String>,
    detail: impl Into<String>,
) -> WptRatchetViolation {
    WptRatchetViolation {
        kind,
        subject: subject.into(),
        detail: detail.into(),
    }
}

/// Result of comparing a baseline and current WPT report under audited exclusions.
#[derive(Debug, Clone, PartialEq)]
pub struct WptRatchetOutcome {
    /// Baseline score snapshot.
    pub baseline: ConformanceSnapshot,
    /// Current score snapshot.
    pub current: ConformanceSnapshot,
    /// Audited exclusion directories applied to both reports.
    pub excluded_directories: Vec<String>,
    /// Blocking regressions.
    pub regressions: Vec<RatchetRegression>,
    /// Structural, provenance, denominator, and completeness violations.
    pub violations: Vec<WptRatchetViolation>,
}

/// Evaluates two WPT reports with the shared pass-count ratchet.
#[must_use]
pub fn evaluate_wpt_ratchet(
    baseline: &WptFyiReport,
    current: &WptFyiReport,
    exclusions: &WptExclusions,
) -> WptRatchetOutcome {
    let baseline_score = score_wpt_report(baseline, Some(exclusions));
    let current_score = score_wpt_report(current, Some(exclusions));
    let regressions = evaluate_ratchet(&baseline_score, &current_score, &exclusions.directories);
    let mut violations = Vec::new();

    let baseline_revision = wpt_revision(baseline);
    let current_revision = wpt_revision(current);
    match (baseline_revision, current_revision) {
        (Some(left), Some(right)) if left == right => {}
        (Some(left), Some(right)) => violations.push(violation(
            "revision-mismatch",
            "run_info.revision",
            format!("baseline revision '{left}' differs from current revision '{right}'"),
        )),
        _ => violations.push(violation(
            "missing-revision-provenance",
            "run_info.revision",
            "both reports must carry identical nonempty run_info.revision values",
        )),
    }

    let baseline_ids = stable_result_ids(baseline, exclusions, &mut violations, "baseline");
    let current_ids = stable_result_ids(current, exclusions, &mut violations, "current");
    for id in baseline_ids.difference(&current_ids) {
        violations.push(violation(
            "stable-test-id-loss",
            id.clone(),
            "baseline test/subtest identifier is absent from the current run",
        ));
    }

    for (directory, base_score) in &baseline_score.directories {
        if exclusions.directories.contains(directory) {
            continue;
        }
        let Some(current_score_row) = current_score.directories.get(directory) else {
            violations.push(violation(
                "missing-directory",
                directory.clone(),
                format!(
                    "baseline directory had {} denominator rows but is absent",
                    base_score.total
                ),
            ));
            continue;
        };
        if current_score_row.total < base_score.total {
            violations.push(violation(
                "denominator-shrink",
                directory.clone(),
                format!(
                    "total denominator shrank from {} to {}",
                    base_score.total, current_score_row.total
                ),
            ));
        }
    }

    collect_incomplete_results(current, exclusions, &mut violations);
    violations
        .sort_by(|a, b| (a.kind, &a.subject, &a.detail).cmp(&(b.kind, &b.subject, &b.detail)));
    violations.dedup_by(|a, b| (a.kind, &a.subject, &a.detail) == (b.kind, &b.subject, &b.detail));

    WptRatchetOutcome {
        baseline: baseline_score,
        current: current_score,
        excluded_directories: exclusions
            .entries
            .iter()
            .map(|e| e.directory.clone())
            .collect(),
        regressions,
        violations,
    }
}

fn valid_wpt_revision(value: &str) -> bool {
    (7..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn wpt_revision(report: &WptFyiReport) -> Option<&str> {
    report
        .run_info
        .get("revision")
        .and_then(JsonValue::as_str)
        .filter(|v| valid_wpt_revision(v))
}

fn stable_result_ids(
    report: &WptFyiReport,
    exclusions: &WptExclusions,
    violations: &mut Vec<WptRatchetViolation>,
    label: &str,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for test in &report.results {
        let Some(directory) = wpt_top_level_directory(&test.test) else {
            continue;
        };
        if exclusions.directories.contains(directory) {
            continue;
        }
        if !ids.insert(test.test.clone()) {
            violations.push(violation(
                "duplicate-test-id",
                test.test.clone(),
                format!("{label} report duplicates a test path"),
            ));
        }
        if test.subtests.is_empty() {
            let id = format!("{}::<harness>", test.test);
            if !ids.insert(id.clone()) {
                violations.push(violation(
                    "duplicate-stable-test-id",
                    id,
                    format!("{label} report duplicates harness result identity"),
                ));
            }
        }
        for subtest in &test.subtests {
            let id = format!("{}::{}", test.test, subtest.name);
            if !ids.insert(id.clone()) {
                violations.push(violation(
                    "duplicate-stable-test-id",
                    id,
                    format!("{label} report duplicates subtest identity"),
                ));
            }
        }
    }
    ids
}

fn collect_incomplete_results(
    report: &WptFyiReport,
    exclusions: &WptExclusions,
    violations: &mut Vec<WptRatchetViolation>,
) {
    for test in &report.results {
        let Some(directory) = wpt_top_level_directory(&test.test) else {
            continue;
        };
        if exclusions.directories.contains(directory) {
            continue;
        }
        let harness_incomplete = matches!(
            test.status,
            WptStatus::Error | WptStatus::Timeout | WptStatus::Crash | WptStatus::NotRun
        ) && test.expected != Some(test.status);
        if harness_incomplete {
            violations.push(violation(
                "incomplete-run",
                test.test.clone(),
                format!("harness status is {}", test.status.as_str()),
            ));
        }
        for subtest in &test.subtests {
            if matches!(subtest.status, WptStatus::NotRun)
                && subtest.expected != Some(WptStatus::NotRun)
            {
                violations.push(violation(
                    "incomplete-run",
                    format!("{}::{}", test.test, subtest.name),
                    "subtest was NOTRUN",
                ));
            }
        }
    }
}

/// Serializes a WPT ratchet outcome as deterministic pretty JSON for CI evidence.
#[must_use]
pub fn wpt_ratchet_outcome_json(outcome: &WptRatchetOutcome) -> String {
    let mut root = BTreeMap::new();
    root.insert(
        "baseline".to_owned(),
        conformance_snapshot_json(&outcome.baseline),
    );
    root.insert(
        "current".to_owned(),
        conformance_snapshot_json(&outcome.current),
    );
    root.insert(
        "excluded_directories".to_owned(),
        JsonValue::Array(
            outcome
                .excluded_directories
                .iter()
                .map(|dir| JsonValue::String(dir.clone()))
                .collect(),
        ),
    );
    root.insert(
        "regressions".to_owned(),
        JsonValue::Array(
            outcome
                .regressions
                .iter()
                .map(|regression| {
                    let mut row = BTreeMap::new();
                    row.insert(
                        "directory".to_owned(),
                        JsonValue::String(regression.directory.clone()),
                    );
                    row.insert(
                        "baseline_passed".to_owned(),
                        json_u64(regression.baseline_passed),
                    );
                    row.insert(
                        "current_passed".to_owned(),
                        json_u64(regression.current_passed),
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
                .map(|row| {
                    let mut object = BTreeMap::new();
                    object.insert("kind".to_owned(), JsonValue::String(row.kind.to_owned()));
                    object.insert("subject".to_owned(), JsonValue::String(row.subject.clone()));
                    object.insert("detail".to_owned(), JsonValue::String(row.detail.clone()));
                    JsonValue::Object(object)
                })
                .collect(),
        ),
    );
    root.insert(
        "passed".to_owned(),
        JsonValue::Bool(outcome.regressions.is_empty() && outcome.violations.is_empty()),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn parse_test_result(value: &JsonValue, index: usize) -> Result<WptTestResult, WptError> {
    let object = value
        .as_object()
        .ok_or_else(|| WptError::Schema(format!("results[{index}] must be an object")))?;
    let test = required_string(object, "test", &format!("results[{index}]"))?;
    if !test.starts_with('/') || test.len() == 1 {
        return Err(WptError::Schema(format!(
            "results[{index}].test must be an absolute WPT path"
        )));
    }
    let status = parse_status_field(object, "status", &format!("results[{index}]"))?;
    let expected = parse_optional_status_field(object, "expected", &format!("results[{index}]"))?;
    let message = optional_string(object, "message", &format!("results[{index}]"))?;
    let duration_ms = object
        .get("duration")
        .and_then(JsonValue::as_f64)
        .filter(|value| value.is_finite() && *value >= 0.0);
    if object.contains_key("duration") && duration_ms.is_none() {
        return Err(WptError::Schema(format!(
            "results[{index}].duration must be a non-negative finite number"
        )));
    }
    let mut subtests = Vec::new();
    if let Some(rows) = object.get("subtests") {
        let rows = rows.as_array().ok_or_else(|| {
            WptError::Schema(format!("results[{index}].subtests must be an array"))
        })?;
        for (sub_index, row) in rows.iter().enumerate() {
            let context = format!("results[{index}].subtests[{sub_index}]");
            let object = row
                .as_object()
                .ok_or_else(|| WptError::Schema(format!("{context} must be an object")))?;
            subtests.push(WptSubtestResult {
                name: required_string(object, "name", &context)?,
                status: parse_status_field(object, "status", &context)?,
                expected: parse_optional_status_field(object, "expected", &context)?,
                message: optional_string(object, "message", &context)?,
            });
        }
    }
    Ok(WptTestResult {
        test,
        status,
        expected,
        message,
        duration_ms,
        subtests,
    })
}

fn required_string(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<String, WptError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| WptError::Schema(format!("{context} missing string field '{key}'")))
}

fn optional_string(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<String>, WptError> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(WptError::Schema(format!(
            "{context}.{key} must be null or a string"
        ))),
    }
}

fn parse_status_field(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<WptStatus, WptError> {
    let raw = required_string(object, key, context)?;
    WptStatus::parse(&raw).ok_or_else(|| {
        WptError::Schema(format!(
            "{context}.{key} has unsupported WPT status '{raw}'"
        ))
    })
}

fn parse_optional_status_field(
    object: &BTreeMap<String, JsonValue>,
    key: &str,
    context: &str,
) -> Result<Option<WptStatus>, WptError> {
    match object.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(raw)) => WptStatus::parse(raw).map(Some).ok_or_else(|| {
            WptError::Schema(format!(
                "{context}.{key} has unsupported WPT status '{raw}'"
            ))
        }),
        Some(_) => Err(WptError::Schema(format!(
            "{context}.{key} must be null or a status string"
        ))),
    }
}

fn wpt_top_level_directory(test_path: &str) -> Option<&str> {
    test_path
        .strip_prefix('/')?
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
}

fn conformance_snapshot_json(snapshot: &ConformanceSnapshot) -> JsonValue {
    let mut directories = BTreeMap::new();
    for (name, score) in &snapshot.directories {
        let mut row = BTreeMap::new();
        row.insert("passed".to_owned(), json_u64(score.passed));
        row.insert("total".to_owned(), json_u64(score.total));
        row.insert(
            "pass_percent".to_owned(),
            JsonValue::Number(score.pass_percent()),
        );
        directories.insert(name.clone(), JsonValue::Object(row));
    }
    let mut object = BTreeMap::new();
    object.insert("directories".to_owned(), JsonValue::Object(directories));
    JsonValue::Object(object)
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

fn flush_exclusion_entry(
    entries: &mut Vec<WptExclusion>,
    directories: &mut BTreeSet<String>,
    in_entry: &mut bool,
    directory: &mut Option<String>,
    reason: &mut Option<String>,
    line_no: usize,
) -> Result<(), WptError> {
    if !*in_entry {
        return Ok(());
    }
    let dir = directory.take().ok_or_else(|| {
        WptError::ExclusionManifest(format!("line {line_no}: exclusion missing 'directory'"))
    })?;
    let why = reason.take().ok_or_else(|| {
        WptError::ExclusionManifest(format!("line {line_no}: exclusion missing 'reason'"))
    })?;
    if dir.is_empty() || dir.contains('/') || dir.starts_with('.') {
        return Err(WptError::ExclusionManifest(format!(
            "line {line_no}: invalid top-level exclusion directory '{dir}'"
        )));
    }
    if why.len() < 20 {
        return Err(WptError::ExclusionManifest(format!(
            "line {line_no}: exclusion reason must contain a written justification"
        )));
    }
    if !directories.insert(dir.clone()) {
        return Err(WptError::ExclusionManifest(format!(
            "line {line_no}: duplicate exclusion directory '{dir}'"
        )));
    }
    entries.push(WptExclusion {
        directory: dir,
        reason: why,
    });
    *in_entry = false;
    Ok(())
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (index, byte) in line.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'#' if !in_string => return &line[..index],
            _ => {}
        }
    }
    line
}

fn parse_toml_basic_string(raw: &str) -> Result<String, String> {
    if !raw.starts_with('"') {
        return Err("value must be a basic quoted string".to_owned());
    }
    let mut out = String::new();
    let mut escaped = false;
    let mut index = 1usize;
    while index < raw.len() {
        let ch = raw[index..]
            .chars()
            .next()
            .ok_or_else(|| "truncated string".to_owned())?;
        let width = ch.len_utf8();
        if escaped {
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => return Err(format!("unsupported escape '\\{other}'")),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            let trailing = &raw[index + width..];
            if trailing.trim().is_empty() {
                return Ok(out);
            }
            return Err("trailing characters after closing quote".to_owned());
        } else {
            out.push(ch);
        }
        index += width;
    }
    Err("unterminated basic string".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{
      "run_info": {"product": "aux", "bits": 64, "revision": "0123456789abcdef"},
      "results": [
        {
          "test": "/css/example.html",
          "status": "OK",
          "duration": 12.5,
          "subtests": [
            {"name": "layout", "status": "PASS", "message": null},
            {"name": "paint", "status": "FAIL", "expected": "PASS"}
          ]
        },
        {"test": "/dom/example.html", "status": "OK", "subtests": []},
        {"test": "/topics/example.html", "status": "FAIL", "subtests": []}
      ]
    }"#;

    const EXCLUSIONS: &str = r#"
    schema_version = 1
    # audited exclusion
    [[exclusion]]
    directory = "topics"
    reason = "Vendor-specific ad-tech proposal outside standard web platform."
    "#;

    #[test]
    fn parses_wpt_fyi_report_and_scores_directories() -> Result<(), WptError> {
        let report = parse_wpt_fyi_report(REPORT)?;
        assert_eq!(report.results.len(), 3);
        assert_eq!(report.results[0].subtests[0].status, WptStatus::Pass);
        let exclusions = parse_wpt_exclusions(EXCLUSIONS)?;
        let snapshot = score_wpt_report(&report, Some(&exclusions));
        assert_eq!(
            snapshot.directories.get("css"),
            Some(&DirectoryScore {
                passed: 1,
                total: 2
            })
        );
        assert_eq!(
            snapshot.directories.get("dom"),
            Some(&DirectoryScore {
                passed: 1,
                total: 1
            })
        );
        assert!(!snapshot.directories.contains_key("topics"));
        Ok(())
    }

    #[test]
    fn ratchet_reports_blocking_regressions_as_json() -> Result<(), WptError> {
        let baseline = parse_wpt_fyi_report(REPORT)?;
        let regressed = REPORT.replace("\"status\": \"PASS\"", "\"status\": \"FAIL\"");
        let current = parse_wpt_fyi_report(&regressed)?;
        let exclusions = parse_wpt_exclusions(EXCLUSIONS)?;
        let outcome = evaluate_wpt_ratchet(&baseline, &current, &exclusions);
        assert_eq!(outcome.regressions.len(), 1);
        let json = wpt_ratchet_outcome_json(&outcome);
        assert!(json.contains("\"directory\": \"css\""));
        assert!(json.contains("\"baseline_passed\": 1"));
        Ok(())
    }

    #[test]
    fn ratchet_blocks_denominator_shrink_missing_ids_incomplete_and_revision_mismatch()
    -> Result<(), WptError> {
        let baseline = parse_wpt_fyi_report(REPORT)?;
        let exclusions = parse_wpt_exclusions(EXCLUSIONS)?;
        let shrunk = r#"{"run_info":{"revision":"0123456789abcdef"},"results":[{"test":"/css/example.html","status":"OK","subtests":[{"name":"layout","status":"PASS"}]}]}"#;
        let current = parse_wpt_fyi_report(shrunk)?;
        let outcome = evaluate_wpt_ratchet(&baseline, &current, &exclusions);
        assert!(
            outcome
                .violations
                .iter()
                .any(|v| v.kind == "denominator-shrink")
        );
        assert!(
            outcome
                .violations
                .iter()
                .any(|v| v.kind == "stable-test-id-loss")
        );
        assert!(
            outcome
                .violations
                .iter()
                .any(|v| v.kind == "missing-directory")
        );
        let mismatched = shrunk.replace("0123456789abcdef", "fedcba9876543210");
        let current = parse_wpt_fyi_report(&mismatched)?;
        let outcome = evaluate_wpt_ratchet(&baseline, &current, &exclusions);
        assert!(
            outcome
                .violations
                .iter()
                .any(|v| v.kind == "revision-mismatch")
        );
        let incomplete = shrunk.replace("\"PASS\"", "\"NOTRUN\"");
        let current = parse_wpt_fyi_report(&incomplete)?;
        let outcome = evaluate_wpt_ratchet(&baseline, &current, &exclusions);
        assert!(
            outcome
                .violations
                .iter()
                .any(|v| v.kind == "incomplete-run")
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_reports_and_manifests() {
        assert!(parse_wpt_fyi_report("{\"results\":{}}").is_err());
        assert!(
            parse_wpt_fyi_report("{\"results\":[{\"test\":\"relative\",\"status\":\"OK\"}]}")
                .is_err()
        );
        assert!(parse_wpt_exclusions("schema_version = 2").is_err());
        assert!(parse_wpt_exclusions("schema_version = 1\n[[exclusions]]\ndirectory = \"/vendor/\" trailing\nreason = \"long enough substantive reason\"").is_err());
        assert!(
            parse_wpt_exclusions(
                "schema_version = 1\n[[exclusion]]\ndirectory = \"topics\"\nreason = \"short\""
            )
            .is_err()
        );
    }
}
