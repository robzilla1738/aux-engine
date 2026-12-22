#![forbid(unsafe_code)]

//! Conformance ratchet harness and end-to-end integration test support for Aux Engine.

use std::collections::{BTreeMap, BTreeSet};

pub mod energy;
pub mod frame;
pub mod html5lib;
pub mod html5lib_reconciliation;
pub mod idlharness;
pub mod ipc_fuzz;
pub mod memory;
pub mod oracle;
pub mod perf;
pub mod receipt;
pub mod repeatability;
pub mod replay;
pub mod startup;
pub mod test262;
pub mod test262_vm;
pub mod url_suite;
pub mod wasm_suite;
pub mod wpt;
pub mod wpt_dom;
pub mod wpt_server;
pub mod wpt_wasm;

/// Pass/total summary for a single test directory (for example `css-break` or `dom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryScore {
    /// Number of subtests passed.
    pub passed: u64,
    /// Total subtests executed.
    pub total: u64,
}

impl DirectoryScore {
    /// Pass rate in percent (`0.0..=100.0`), or `100.0` for an empty directory.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn pass_percent(self) -> f64 {
        if self.total == 0 {
            return 100.0;
        }
        (self.passed as f64 / self.total as f64) * 100.0
    }
}

/// Snapshot of a conformance suite run keyed by top-level directory name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConformanceSnapshot {
    /// Per-directory scores.
    pub directories: BTreeMap<String, DirectoryScore>,
}

/// Regression detected by [`evaluate_ratchet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetRegression {
    /// Directory whose pass count dropped.
    pub directory: String,
    /// Previous high-water pass count.
    pub baseline_passed: u64,
    /// Current pass count.
    pub current_passed: u64,
}

/// Compares `current` against `baseline`, ignoring only directories listed in `excluded`.
///
/// Any drop in `passed` count for an included directory is reported as a blocking regression.
#[must_use]
pub fn evaluate_ratchet(
    baseline: &ConformanceSnapshot,
    current: &ConformanceSnapshot,
    excluded: &BTreeSet<String>,
) -> Vec<RatchetRegression> {
    let mut regressions = Vec::new();
    for (dir, base_score) in &baseline.directories {
        if excluded.contains(dir) {
            continue;
        }
        let curr_passed = current.directories.get(dir).map_or(0, |score| score.passed);
        if curr_passed < base_score.passed {
            regressions.push(RatchetRegression {
                directory: dir.clone(),
                baseline_passed: base_score.passed,
                current_passed: curr_passed,
            });
        }
    }
    regressions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratchet_blocks_regressions_and_respects_audited_exclusions() {
        let mut baseline = ConformanceSnapshot::default();
        baseline.directories.insert(
            "css-break".into(),
            DirectoryScore {
                passed: 990,
                total: 1000,
            },
        );
        baseline.directories.insert(
            "topics".into(),
            DirectoryScore {
                passed: 10,
                total: 10,
            },
        );

        let mut current = ConformanceSnapshot::default();
        current.directories.insert(
            "css-break".into(),
            DirectoryScore {
                passed: 989,
                total: 1000,
            },
        );

        let excluded = BTreeSet::from([String::from("topics")]);
        let regressions = evaluate_ratchet(&baseline, &current, &excluded);
        assert_eq!(
            regressions,
            vec![RatchetRegression {
                directory: "css-break".into(),
                baseline_passed: 990,
                current_passed: 989,
            }]
        );
    }
}
