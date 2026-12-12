#![forbid(unsafe_code)]

//! Smoke run for `wpt_dom_runner` over the committed curated fixtures.
//!
//! The fixture set is a hand-written, WPT-shaped subset that exercises the bridge
//! surface `dom/nodes` uses (node mutation, attributes, selectors, events,
//! promises, single-test files, `any.js`) without depending on the WPT corpus, so
//! this test is deterministic and offline. It pins executed counts and statuses,
//! never a pass rate: `dom/nodes` conformance belongs in run evidence.

use std::path::PathBuf;

use ae_testing::wpt_dom::{RunOptions, RunReport, SubtestStatus, report_json, run};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wpt-dom")
}

fn run_fixtures(filter: Option<&str>, limit: Option<usize>) -> TestResult<RunReport> {
    Ok(run(&RunOptions {
        tests: fixtures(),
        filter: filter.map(ToOwned::to_owned),
        limit,
        ..RunOptions::default()
    })?)
}

fn file<'a>(
    report: &'a RunReport,
    path: &str,
) -> Result<&'a ae_testing::wpt_dom::FileResult, String> {
    report
        .files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| format!("report is missing {path}"))
}

#[test]
fn executes_the_curated_subset_deterministically() -> TestResult {
    let report = run_fixtures(None, None)?;
    let totals = &report.totals;
    assert_eq!(totals.files_selected, 9, "fixture files");
    assert_eq!(totals.files_executed, 9, "files with evaluated scripts");
    assert_eq!(totals.skipped_by_extension, 0);
    assert!(totals.subtests > 0, "the run must execute subtests");
    assert_eq!(totals.subtests, 23, "curated subtest rows");
    assert!(totals.pass > 0, "the harness must be able to record passes");
    assert!(totals.fail > 0, "assertion failures must be recorded");
    assert!(
        totals.unsupported > 0,
        "missing bridge surface must be recorded"
    );
    assert_eq!(totals.error, 0, "no harness-level errors in the fixtures");
    assert_eq!(
        totals.pass + totals.fail + totals.error + totals.unsupported,
        totals.subtests
    );

    // A pass is a clean row; nothing may report PASS with a diagnostic.
    for file in &report.files {
        for row in &file.subtests {
            if row.status == SubtestStatus::Pass {
                assert_eq!(row.message, "", "{}::{}", file.path, row.name);
            }
        }
    }

    // Failures are real failures, not silently missing rows.
    let failures = file(&report, "reported-failures.html")?;
    assert_eq!(failures.count(SubtestStatus::Fail), 3);
    assert_eq!(failures.count(SubtestStatus::Unsupported), 0);

    // Unsupported rows name the globals the bridge does not expose. The
    // MutationObserver row is a live interface now, so it must pass here.
    let unsupported = file(&report, "unsupported-globals.html")?;
    // `DOMParser` and `MutationObserver` are real interfaces now, so only the
    // still-absent surfaces report as unsupported.
    assert_eq!(unsupported.count(SubtestStatus::Unsupported), 3);
    assert_eq!(unsupported.count(SubtestStatus::Pass), 2);
    let names: Vec<&str> = report
        .missing_apis
        .iter()
        .map(|api| api.name.as_str())
        .collect();
    for expected in ["FileReader", "Worker", "WebSocket"] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }
    assert!(
        !names.contains(&"DOMParser") && !names.contains(&"MutationObserver"),
        "DOMParser and MutationObserver are installed: {names:?}"
    );

    // Single-test files and any.js files are executed, not skipped.
    assert_eq!(
        file(&report, "document-fragment-single-test.html")?.count(SubtestStatus::Pass),
        1
    );
    assert_eq!(
        file(&report, "parent-node-append.any.js")?.count(SubtestStatus::Pass),
        1
    );

    // An HTML file's own markup is the runtime document: id/class/data-*
    // attributes, selectors, document.title, element attributes, and comments all
    // come from the file rather than the empty skeleton.
    let markup = file(&report, "document-markup.html")?;
    assert_eq!(markup.count(SubtestStatus::Pass), 4);
    assert_eq!(markup.count(SubtestStatus::Error), 0);
    assert!(
        !markup
            .notes
            .iter()
            .any(|note| note == "document-load-error"),
        "the fixture document must parse: {:?}",
        markup.notes
    );

    // Two identical runs produce identical evidence.
    let repeat = run_fixtures(None, None)?;
    assert_eq!(report_json(&report), report_json(&repeat));
    Ok(())
}

#[test]
fn filter_and_limit_select_files_without_changing_rows() -> TestResult {
    let filtered = run_fixtures(Some("events"), None)?;
    assert_eq!(filtered.totals.files_selected, 1);
    assert_eq!(filtered.files[0].path, "events-promise.html");
    assert_eq!(filtered.totals.files_executed, 1);

    let limited = run_fixtures(None, Some(3))?;
    assert_eq!(limited.totals.files_selected, 3);
    let all = run_fixtures(None, None)?;
    let expected: Vec<String> = all
        .files
        .iter()
        .take(3)
        .map(|file| file.path.clone())
        .collect();
    let actual: Vec<String> = limited.files.iter().map(|file| file.path.clone()).collect();
    assert_eq!(actual, expected, "limit runs the first sorted files");

    let empty = run_fixtures(Some("no-such-fixture"), None)?;
    assert_eq!(empty.totals.files_selected, 0);
    assert_eq!(empty.totals.subtests, 0);
    Ok(())
}

#[test]
fn a_single_file_path_is_executed() -> TestResult {
    let report = run(&RunOptions {
        tests: fixtures().join("parent-node-append.any.js"),
        ..RunOptions::default()
    })?;
    assert_eq!(report.totals.files_selected, 1);
    assert_eq!(report.files[0].path, "parent-node-append.any.js");
    assert_eq!(report.totals.subtests, 1);
    assert_eq!(report.totals.pass, 1);
    Ok(())
}
