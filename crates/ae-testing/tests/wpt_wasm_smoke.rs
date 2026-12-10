#![forbid(unsafe_code)]

//! Smoke run for `wpt_wasm_runner` over committed, WPT-shaped fixtures.
//!
//! The fixture set is a hand-written subset that exercises the JS-API surface the
//! runner uses (compile, instantiate, validate, exports shape, includes, promise
//! rejection, missing-surface classification) without depending on the WPT
//! corpus, so this test is deterministic and offline. It pins executed counts and
//! statuses, never a corpus pass rate: `/wasm/jsapi` conformance belongs in run
//! evidence.

use std::path::PathBuf;

use ae_testing::wpt_wasm::{RunOptions, RunReport, report_json, run};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wpt-wasm")
}

fn run_fixtures(filter: Option<&str>, limit: Option<usize>) -> TestResult<RunReport> {
    Ok(run(&RunOptions {
        tests: fixtures(),
        url_root: None,
        filter: filter.map(ToOwned::to_owned),
        limit,
    })?)
}

#[test]
fn executes_the_curated_subset_deterministically() -> TestResult {
    let report = run_fixtures(None, None)?;
    let totals = &report.totals;
    assert_eq!(totals.files_selected, 5, "fixture files");
    assert_eq!(totals.files_executed, 5);
    assert_eq!(totals.subtests, 5, "one row per fixture");
    assert_eq!(totals.pass, 3, "arithmetic, module surface, include");
    assert_eq!(totals.fail, 1, "the deliberate assertion failure");
    assert_eq!(totals.unsupported, 1, "compileStreaming is absent");
    assert_eq!(totals.error, 0);
    assert_eq!(
        totals.pass + totals.fail + totals.error + totals.unsupported,
        totals.subtests
    );

    for file in &report.files {
        if file.path == "meta-include.any.js" {
            assert_eq!(file.executed_externals, 1);
            assert_eq!(file.count(ae_testing::wpt_dom::SubtestStatus::Pass), 1);
        }
        if file.path == "unsupported.any.js" {
            assert_eq!(
                file.count(ae_testing::wpt_dom::SubtestStatus::Unsupported),
                1
            );
        }
    }

    let repeat = run_fixtures(None, None)?;
    assert_eq!(report_json(&report), report_json(&repeat));
    Ok(())
}

#[test]
fn filter_and_limit_select_files_without_changing_rows() -> TestResult {
    let filtered = run_fixtures(Some("pass"), None)?;
    assert_eq!(filtered.totals.files_selected, 1);
    assert_eq!(filtered.files[0].path, "pass.any.js");
    assert_eq!(filtered.totals.pass, 1);

    let limited = run_fixtures(None, Some(2))?;
    assert_eq!(limited.totals.files_selected, 2);
    let all = run_fixtures(None, None)?;
    let expected: Vec<String> = all
        .files
        .iter()
        .take(2)
        .map(|file| file.path.clone())
        .collect();
    let actual: Vec<String> = limited.files.iter().map(|file| file.path.clone()).collect();
    assert_eq!(actual, expected, "limit runs the first sorted files");
    Ok(())
}
