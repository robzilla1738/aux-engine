//! Repeatability gate over full conformance status maps.
//!
//! Spec: Aux Engine SPEC §24 (deterministic conformance suites with published
//! evidence) and §23 (deterministic workload evidence).
//!
//! One conformance report is a single observation. This module reruns a fixed
//! slice several times, normalizes every repetition into a sorted
//! `(subject, case) -> (status, detail)` map, and diffs every repetition against
//! the first. The map is the comparison unit, never the totals: two runs can
//! swap one `PASS` and one `FAIL` and still report identical totals, which is
//! exactly the flake a totals-only ratchet hides.
//!
//! Determinism comes from the harnesses this module consumes. The WPT DOM
//! runner pumps timers and animation frames on the engine's virtual clock, and
//! the Test262 adapter settles agent waits on its virtual clock while the parity
//! matrix preserves input order under any worker count. Selection is sorted
//! (`load_selected_test262_cases` sorts by `test_id`; the WPT runner sorts
//! paths), each realm's PRNG starts from the VM's fixed constant seed, and
//! neither harness reads wall time, entropy, or hash iteration order, so a fixed
//! selection has one deterministic schedule. This module adds no clock and no
//! randomness of its own.
//!
//! A flaky row is always reported. [`DiffField::Status`] means the
//! classification changed, [`DiffField::Detail`] means the diagnostic text that
//! accompanies an unchanged classification changed, and [`DiffField::Presence`]
//! means a subject or row appeared or disappeared. Nothing is filtered as
//! expected noise.

use std::collections::{BTreeMap, BTreeSet};

use ae_specgen::{JsonValue, to_json_string_pretty};

use crate::test262::{JsCompletion, Test262BaselineState, Test262ParityMatrix, Test262TierCell};
use crate::wpt_dom::{RunReport, SubtestResult};

/// Schema version of the repeatability evidence document.
pub const SCHEMA: usize = 1;

/// Generator identity written into every repeatability document.
pub const HARNESS_NAME: &str = "aux-engine/repeatability";

const PRESENT: &str = "<present>";
const ABSENT: &str = "<absent>";

/// Conformance suite normalized by the repeatability gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suite {
    /// WPT DOM report produced by [`crate::wpt_dom::run`].
    WptDom,
    /// Test262 four-tier parity matrix produced by
    /// [`crate::test262::run_test262_parity_matrix`].
    Test262,
}

impl Suite {
    /// Stable lowercase label used in JSON evidence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WptDom => "wpt-dom",
            Self::Test262 => "test262",
        }
    }
}

/// Stable identity of one conformance row.
///
/// `subject` is the WPT file path or the Test262 `test_id`; `case` is the
/// subtest name or the Test262 tier label. WPT files that register the same
/// subtest name more than once get `#2`, `#3`, … on the repeated names, so every
/// registration keeps its own row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RowKey {
    /// File path or Test262 test identifier.
    pub subject: String,
    /// Subtest name or tier label.
    pub case: String,
}

/// Normalized classification of one row in one repetition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowState {
    /// Outcome classification: a WPT [`crate::wpt_dom::SubtestStatus`] label or
    /// the Test262 expectation verdict (`PASS`/`FAIL`).
    pub status: String,
    /// Deterministic diagnostic detail: the WPT subtest message (plus
    /// `error_name` when present) or the Test262 baseline state and completion
    /// classification. Detail must be stable across repetitions too.
    pub detail: String,
}

/// One repetition normalized to a status map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusMap {
    /// Subjects that participated in the repetition, sorted.
    pub subjects: BTreeSet<String>,
    /// Row states sorted by [`RowKey`].
    pub rows: BTreeMap<RowKey, RowState>,
}

/// What changed for one row between the first run and a later run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffField {
    /// The outcome classification changed.
    Status,
    /// The classification held but its diagnostic detail changed.
    Detail,
    /// A subject or row appeared or disappeared.
    Presence,
}

impl DiffField {
    /// Stable lowercase label used in JSON evidence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Detail => "detail",
            Self::Presence => "presence",
        }
    }
}

/// One differing row between repetition `run` and repetition 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowDiff {
    /// File path or Test262 test identifier.
    pub subject: String,
    /// Subtest name or tier label; `None` for a subject-level presence diff.
    pub case: Option<String>,
    /// 1-based repetition index that differs from repetition 1.
    pub run: usize,
    /// Which part of the row changed.
    pub field: DiffField,
    /// Value observed in repetition 1 (`<present>`/`<absent>` for presence).
    pub baseline: String,
    /// Value observed in repetition `run` (`<present>`/`<absent>` for presence).
    pub current: String,
}

/// Summary of one repetition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatRun {
    /// 1-based repetition index.
    pub index: usize,
    /// Number of subjects in the repetition.
    pub subjects: usize,
    /// Number of normalized rows in the repetition.
    pub rows: usize,
    /// Rows per status label, sorted by label.
    pub status_counts: BTreeMap<String, usize>,
    /// Number of diffs this repetition has against repetition 1.
    pub nonzero_diffs: usize,
}

/// Repeatability evidence for one suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatabilityReport {
    /// Suite that was repeated.
    pub suite: Suite,
    /// Fixed selection description recorded as provenance.
    pub selection: String,
    /// One summary per repetition, in execution order.
    pub runs: Vec<RepeatRun>,
    /// Row count in repetition 1.
    pub row_count: usize,
    /// Every differing row in every later repetition, in deterministic order.
    pub diffs: Vec<RowDiff>,
}

impl RepeatabilityReport {
    /// Whether every repetition produced an identical status map.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.diffs.is_empty()
    }
}

/// Compares every `maps` entry against the first and records the diffs.
///
/// With fewer than two maps the report is trivially clean, because a single run
/// has nothing to disagree with; the runner requires at least two.
#[must_use]
pub fn evaluate_repeatability(
    suite: Suite,
    selection: String,
    maps: &[StatusMap],
) -> RepeatabilityReport {
    let baseline = maps.first();
    let mut runs = Vec::with_capacity(maps.len());
    let mut diffs = Vec::new();
    for (offset, map) in maps.iter().enumerate() {
        let index = offset + 1;
        let mut run_diffs =
            baseline.map_or_else(Vec::new, |first| compare_status_maps(first, map, index));
        let nonzero_diffs = run_diffs.len();
        diffs.append(&mut run_diffs);
        let mut status_counts = BTreeMap::new();
        for state in map.rows.values() {
            *status_counts.entry(state.status.clone()).or_insert(0) += 1;
        }
        runs.push(RepeatRun {
            index,
            subjects: map.subjects.len(),
            rows: map.rows.len(),
            status_counts,
            nonzero_diffs,
        });
    }
    RepeatabilityReport {
        suite,
        selection,
        runs,
        row_count: baseline.map_or(0, |map| map.rows.len()),
        diffs,
    }
}

/// Diffs one repetition against the baseline repetition.
///
/// Subject-level presence is reported once per missing or extra subject; row
/// diffs below a subject that is itself missing are suppressed because the
/// subject row already explains them.
#[must_use]
pub fn compare_status_maps(baseline: &StatusMap, current: &StatusMap, run: usize) -> Vec<RowDiff> {
    let mut diffs = Vec::new();
    let mut missing_subjects = BTreeSet::new();
    for subject in baseline.subjects.difference(&current.subjects) {
        missing_subjects.insert(subject.as_str());
        diffs.push(RowDiff {
            subject: subject.clone(),
            case: None,
            run,
            field: DiffField::Presence,
            baseline: PRESENT.to_owned(),
            current: ABSENT.to_owned(),
        });
    }
    for subject in current.subjects.difference(&baseline.subjects) {
        missing_subjects.insert(subject.as_str());
        diffs.push(RowDiff {
            subject: subject.clone(),
            case: None,
            run,
            field: DiffField::Presence,
            baseline: ABSENT.to_owned(),
            current: PRESENT.to_owned(),
        });
    }

    let mut keys: BTreeSet<RowKey> = baseline.rows.keys().cloned().collect();
    keys.extend(current.rows.keys().cloned());
    for key in keys {
        if missing_subjects.contains(key.subject.as_str()) {
            continue;
        }
        let mut push = |field: DiffField, baseline_value: String, current_value: String| {
            diffs.push(RowDiff {
                subject: key.subject.clone(),
                case: Some(key.case.clone()),
                run,
                field,
                baseline: baseline_value,
                current: current_value,
            });
        };
        match (baseline.rows.get(&key), current.rows.get(&key)) {
            (Some(first), Some(repeat)) => {
                // One diff per row per repetition: a reclassification already
                // implies its diagnostic changed, so status takes precedence.
                if first.status != repeat.status {
                    push(
                        DiffField::Status,
                        first.status.clone(),
                        repeat.status.clone(),
                    );
                } else if first.detail != repeat.detail {
                    push(
                        DiffField::Detail,
                        first.detail.clone(),
                        repeat.detail.clone(),
                    );
                }
            }
            (Some(first), None) => {
                push(DiffField::Presence, render_state(first), ABSENT.to_owned());
            }
            (None, Some(repeat)) => {
                push(DiffField::Presence, ABSENT.to_owned(), render_state(repeat));
            }
            (None, None) => {}
        }
    }
    diffs
}

/// Normalizes a WPT DOM report into a status map.
#[must_use]
pub fn wpt_status_map(report: &RunReport) -> StatusMap {
    let mut map = StatusMap::default();
    for file in &report.files {
        map.subjects.insert(file.path.clone());
        let mut occurrences = BTreeMap::<&str, usize>::new();
        for row in &file.subtests {
            let occurrence = occurrences.entry(row.name.as_str()).or_insert(0);
            *occurrence += 1;
            let case = if *occurrence == 1 {
                row.name.clone()
            } else {
                format!("{}#{}", row.name, *occurrence)
            };
            map.rows.insert(
                RowKey {
                    subject: file.path.clone(),
                    case,
                },
                wpt_row_state(row),
            );
        }
    }
    map
}

fn wpt_row_state(row: &SubtestResult) -> RowState {
    let detail = match (row.message.is_empty(), row.error_name.is_empty()) {
        (true, true) => String::new(),
        (false, true) => row.message.clone(),
        (true, false) => format!("error_name={}", row.error_name),
        (false, false) => format!("{} [error_name={}]", row.message, row.error_name),
    };
    RowState {
        status: row.status.as_str().to_owned(),
        detail,
    }
}

/// Normalizes a Test262 parity matrix into a status map.
///
/// Each `(test_id, tier)` cell is one row. `status` is the metadata expectation
/// verdict; `detail` records the baseline publication state and the completion
/// classification so two `FAIL` cells with different completions are still
/// distinguishable.
#[must_use]
pub fn test262_status_map(matrix: &Test262ParityMatrix) -> StatusMap {
    let mut map = StatusMap::default();
    for case in &matrix.cases {
        map.subjects.insert(case.test_id.clone());
        for (tier, cell) in &case.cells {
            map.rows.insert(
                RowKey {
                    subject: case.test_id.clone(),
                    case: tier.report_label().to_owned(),
                },
                test262_row_state(cell),
            );
        }
    }
    map
}

fn test262_row_state(cell: &Test262TierCell) -> RowState {
    let status = if cell.expectation_passed {
        "PASS"
    } else {
        "FAIL"
    };
    RowState {
        status: status.to_owned(),
        detail: test262_detail(cell),
    }
}

fn test262_detail(cell: &Test262TierCell) -> String {
    let baseline = match cell.baseline {
        Test262BaselineState::Unreported => "unreported",
        Test262BaselineState::Emitted => "emitted",
        Test262BaselineState::Osr => "osr",
        Test262BaselineState::Deoptimized => "deoptimized",
        Test262BaselineState::Unavailable => "unavailable",
    };
    let completion = match &cell.outcome {
        Ok(JsCompletion::Normal) => "normal".to_owned(),
        Ok(JsCompletion::Throw {
            error_type,
            message,
        }) => format!("throw:{error_type}{}", message_suffix(message.as_deref())),
        Ok(JsCompletion::ParseError {
            error_type,
            message,
        }) => format!(
            "parse-error:{error_type}{}",
            message_suffix(message.as_deref())
        ),
        Ok(JsCompletion::ResolutionError {
            error_type,
            message,
        }) => format!(
            "resolution-error:{error_type}{}",
            message_suffix(message.as_deref())
        ),
        Err(message) => format!("harness-error:{message}"),
    };
    format!("{baseline}:{completion}")
}

fn message_suffix(message: Option<&str>) -> String {
    message.map_or_else(String::new, |text| format!(":{text}"))
}

fn render_state(state: &RowState) -> String {
    if state.detail.is_empty() {
        state.status.clone()
    } else {
        format!("{}:{}", state.status, state.detail)
    }
}

/// Renders the repeatability evidence as deterministic pretty JSON.
///
/// `ordering` names the fixed selection order and `jobs` is the Test262 worker
/// count (`None` when only the WPT DOM suite ran). Both are provenance: they
/// make the schedule that produced the evidence auditable.
#[must_use]
pub fn report_json(
    repeat: usize,
    ordering: &str,
    jobs: Option<usize>,
    suites: &[RepeatabilityReport],
) -> String {
    let mut root = BTreeMap::new();
    root.insert("schema".to_owned(), json_usize(SCHEMA));
    root.insert(
        "harness".to_owned(),
        JsonValue::String(HARNESS_NAME.to_owned()),
    );
    root.insert("repeat".to_owned(), json_usize(repeat));
    root.insert(
        "ordering".to_owned(),
        JsonValue::String(ordering.to_owned()),
    );
    root.insert("jobs".to_owned(), jobs.map_or(JsonValue::Null, json_usize));
    root.insert(
        "clean".to_owned(),
        JsonValue::Bool(suites.iter().all(RepeatabilityReport::is_clean)),
    );
    root.insert(
        "suites".to_owned(),
        JsonValue::Array(suites.iter().map(suite_json).collect()),
    );
    format!("{}\n", to_json_string_pretty(&JsonValue::Object(root)))
}

fn suite_json(report: &RepeatabilityReport) -> JsonValue {
    let mut root = BTreeMap::new();
    root.insert(
        "suite".to_owned(),
        JsonValue::String(report.suite.as_str().to_owned()),
    );
    root.insert(
        "selection".to_owned(),
        JsonValue::String(report.selection.clone()),
    );
    root.insert("clean".to_owned(), JsonValue::Bool(report.is_clean()));
    root.insert("row_count".to_owned(), json_usize(report.row_count));
    root.insert(
        "runs".to_owned(),
        JsonValue::Array(report.runs.iter().map(run_json).collect()),
    );
    root.insert(
        "nonzero_diff_count".to_owned(),
        json_usize(report.diffs.len()),
    );
    root.insert(
        "nonzero_diffs".to_owned(),
        JsonValue::Array(report.diffs.iter().map(diff_json).collect()),
    );
    JsonValue::Object(root)
}

fn run_json(run: &RepeatRun) -> JsonValue {
    let mut root = BTreeMap::new();
    root.insert("index".to_owned(), json_usize(run.index));
    root.insert("subjects".to_owned(), json_usize(run.subjects));
    root.insert("rows".to_owned(), json_usize(run.rows));
    root.insert("nonzero_diffs".to_owned(), json_usize(run.nonzero_diffs));
    let mut counts = BTreeMap::new();
    for (status, count) in &run.status_counts {
        counts.insert(status.clone(), json_usize(*count));
    }
    root.insert("status_counts".to_owned(), JsonValue::Object(counts));
    JsonValue::Object(root)
}

fn diff_json(diff: &RowDiff) -> JsonValue {
    let mut root = BTreeMap::new();
    root.insert("run".to_owned(), json_usize(diff.run));
    root.insert(
        "subject".to_owned(),
        JsonValue::String(diff.subject.clone()),
    );
    root.insert(
        "case".to_owned(),
        diff.case
            .as_ref()
            .map_or(JsonValue::Null, |case| JsonValue::String(case.clone())),
    );
    root.insert(
        "field".to_owned(),
        JsonValue::String(diff.field.as_str().to_owned()),
    );
    root.insert(
        "baseline".to_owned(),
        JsonValue::String(diff.baseline.clone()),
    );
    root.insert(
        "current".to_owned(),
        JsonValue::String(diff.current.clone()),
    );
    JsonValue::Object(root)
}

#[allow(clippy::cast_precision_loss)] // evidence counters are far below 2^53
fn json_usize(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test262::{Test262CaseMatrix, Test262Tier};
    use crate::wpt_dom::{FileResult, SubtestStatus, Totals};

    fn wpt_subtest(name: &str, status: SubtestStatus, message: &str) -> SubtestResult {
        SubtestResult {
            name: name.to_owned(),
            status,
            message: message.to_owned(),
            error_name: String::new(),
        }
    }

    fn wpt_report(path: &str, subtests: Vec<SubtestResult>) -> RunReport {
        RunReport {
            tests: "corpus".to_owned(),
            filter: None,
            limit: None,
            files: vec![FileResult {
                path: path.to_owned(),
                executed_scripts: 1,
                executed_externals: 0,
                externals: Vec::new(),
                notes: Vec::new(),
                subtests,
            }],
            directories: BTreeMap::new(),
            missing_apis: Vec::new(),
            totals: Totals::default(),
        }
    }

    fn test262_cell(
        expectation_passed: bool,
        baseline: Test262BaselineState,
        outcome: Result<JsCompletion, String>,
    ) -> Test262TierCell {
        Test262TierCell {
            outcome,
            expectation_passed,
            completion_passed: expectation_passed,
            baseline,
            osr: None,
            variants: Vec::new(),
        }
    }

    fn test262_matrix(cells: Vec<(Test262Tier, Test262TierCell)>) -> Test262ParityMatrix {
        Test262ParityMatrix {
            cases: vec![Test262CaseMatrix {
                test_id: "language/expressions/a.js".to_owned(),
                cells: cells.into_iter().collect(),
                completions_parity: true,
            }],
            tier_summaries: BTreeMap::new(),
            divergent_cases: Vec::new(),
            oracle: None,
            osr: crate::test262::Test262OsrSummary::default(),
        }
    }

    #[test]
    fn equal_totals_cannot_hide_a_status_swap() {
        let first = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![
                wpt_subtest("one", SubtestStatus::Pass, ""),
                wpt_subtest("two", SubtestStatus::Fail, "boom"),
            ],
        ));
        let second = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![
                wpt_subtest("one", SubtestStatus::Fail, "boom"),
                wpt_subtest("two", SubtestStatus::Pass, ""),
            ],
        ));
        let report = evaluate_repeatability(
            Suite::WptDom,
            "tests=corpus".to_owned(),
            &[first.clone(), second],
        );
        assert!(!report.is_clean());
        assert_eq!(report.runs[0].status_counts.get("PASS"), Some(&1));
        assert_eq!(report.runs[1].status_counts.get("PASS"), Some(&1));
        assert_eq!(report.diffs.len(), 2, "two status rows changed");
        for diff in &report.diffs {
            assert_eq!(diff.field, DiffField::Status);
            assert_eq!(diff.run, 2);
        }
    }

    #[test]
    fn unchanged_status_with_changed_detail_is_a_diff() {
        let first = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let second = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "diagnostic")],
        ));
        let report = evaluate_repeatability(Suite::WptDom, "sel".to_owned(), &[first, second]);
        assert_eq!(report.diffs.len(), 1);
        assert_eq!(report.diffs[0].field, DiffField::Detail);
        assert_eq!(report.diffs[0].baseline, "");
        assert_eq!(report.diffs[0].current, "diagnostic");
    }

    #[test]
    fn subject_and_row_presence_are_reported_once() {
        let first = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let second = wpt_status_map(&wpt_report(
            "dom/b.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let report = evaluate_repeatability(Suite::WptDom, "sel".to_owned(), &[first, second]);
        assert_eq!(report.diffs.len(), 2, "one removed, one added subject");
        assert!(report.diffs.iter().all(|diff| diff.case.is_none()));
        assert!(
            report
                .diffs
                .iter()
                .all(|diff| diff.field == DiffField::Presence)
        );

        let shrunk = wpt_status_map(&wpt_report("dom/a.html", Vec::new()));
        let baseline = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let report = evaluate_repeatability(Suite::WptDom, "sel".to_owned(), &[baseline, shrunk]);
        assert_eq!(report.diffs.len(), 1);
        assert_eq!(report.diffs[0].case.as_deref(), Some("one"));
        assert_eq!(report.diffs[0].baseline, "PASS");
        assert_eq!(report.diffs[0].current, ABSENT);
    }

    #[test]
    fn duplicate_wpt_subtest_names_keep_distinct_rows() {
        let report = wpt_report(
            "dom/dup.html",
            vec![
                wpt_subtest("same", SubtestStatus::Pass, ""),
                wpt_subtest("same", SubtestStatus::Fail, "second"),
                wpt_subtest("same", SubtestStatus::Pass, ""),
            ],
        );
        let map = wpt_status_map(&report);
        assert_eq!(map.rows.len(), 3);
        assert_eq!(
            map.rows
                .get(&RowKey {
                    subject: "dom/dup.html".to_owned(),
                    case: "same".to_owned(),
                })
                .map(|state| state.status.as_str()),
            Some("PASS")
        );
        assert_eq!(
            map.rows
                .get(&RowKey {
                    subject: "dom/dup.html".to_owned(),
                    case: "same#2".to_owned(),
                })
                .map(|state| state.status.as_str()),
            Some("FAIL")
        );
        assert_eq!(
            map.rows
                .get(&RowKey {
                    subject: "dom/dup.html".to_owned(),
                    case: "same#3".to_owned(),
                })
                .map(|state| state.status.as_str()),
            Some("PASS")
        );
    }

    #[test]
    fn test262_cells_carry_status_baseline_and_completion_class()
    -> Result<(), Box<dyn std::error::Error>> {
        let matrix = test262_matrix(vec![
            (
                Test262Tier::Tier0Interpreter,
                test262_cell(
                    true,
                    Test262BaselineState::Unreported,
                    Ok(JsCompletion::Normal),
                ),
            ),
            (
                Test262Tier::Tier1BaselineJit,
                test262_cell(
                    false,
                    Test262BaselineState::Deoptimized,
                    Err("baseline declined".to_owned()),
                ),
            ),
        ]);
        let map = test262_status_map(&matrix);
        assert_eq!(map.subjects.len(), 1);
        assert_eq!(map.rows.len(), 2);
        let tier0 = map
            .rows
            .get(&RowKey {
                subject: "language/expressions/a.js".to_owned(),
                case: "tier0-interpreter".to_owned(),
            })
            .ok_or("tier 0 row")?;
        assert_eq!(tier0.status, "PASS");
        assert_eq!(tier0.detail, "unreported:normal");
        let tier1 = map
            .rows
            .get(&RowKey {
                subject: "language/expressions/a.js".to_owned(),
                case: "tier1-baseline-jit".to_owned(),
            })
            .ok_or("tier 1 row")?;
        assert_eq!(tier1.status, "FAIL");
        assert_eq!(tier1.detail, "deoptimized:harness-error:baseline declined");
        Ok(())
    }

    #[test]
    fn evidence_json_is_deterministic_and_lists_diffs() -> Result<(), Box<dyn std::error::Error>> {
        let first = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let second = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Fail, "boom")],
        ));
        let report =
            evaluate_repeatability(Suite::WptDom, "tests=corpus".to_owned(), &[first, second]);
        let json = report_json(2, "sorted-path", None, std::slice::from_ref(&report));
        assert_eq!(
            json,
            report_json(2, "sorted-path", None, std::slice::from_ref(&report)),
            "rendering is deterministic"
        );
        let parsed = ae_specgen::parse_json(&json)?;
        let root = parsed.as_object().ok_or("root object")?;
        assert_eq!(root.get("clean").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(root.get("repeat").and_then(JsonValue::as_u64), Some(2));
        let suites = root
            .get("suites")
            .and_then(JsonValue::as_array)
            .ok_or("suite array")?;
        assert_eq!(suites.len(), 1);
        let suite = suites[0].as_object().ok_or("suite object")?;
        assert_eq!(
            suite.get("nonzero_diff_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        let diffs = suite
            .get("nonzero_diffs")
            .and_then(JsonValue::as_array)
            .ok_or("diff array")?;
        let field = diffs
            .first()
            .and_then(JsonValue::as_object)
            .and_then(|diff| diff.get("field"));
        assert_eq!(field, Some(&JsonValue::String("status".to_owned())));
        Ok(())
    }

    #[test]
    fn identical_runs_render_clean() {
        let map = wpt_status_map(&wpt_report(
            "dom/a.html",
            vec![wpt_subtest("one", SubtestStatus::Pass, "")],
        ));
        let report = evaluate_repeatability(
            Suite::WptDom,
            "sel".to_owned(),
            &[map.clone(), map.clone(), map],
        );
        assert!(report.is_clean());
        assert_eq!(report.runs.len(), 3);
        assert!(report.runs.iter().all(|run| run.nonzero_diffs == 0));
        let json = report_json(3, "sorted-path", None, std::slice::from_ref(&report));
        assert!(json.contains("\"clean\": true"));
        assert!(json.contains("\"nonzero_diffs\": []"));
    }
}
