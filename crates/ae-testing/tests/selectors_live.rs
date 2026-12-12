#![forbid(unsafe_code)]

//! Spec: DOM §4.9, `Element.matches()`, Selectors 4 §4.5, relational pseudo-class.
//! Complements `ae-style/tests/selectors_wpt.rs`. Run every document containing
//! `test_matches`, including subjects constructed entirely inside the script.
//! No markup injection or helper substitution is needed.

use std::fs;
use std::path::{Path, PathBuf};

use ae_testing::wpt_dom::{RunOptions, SubtestStatus, run};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn discover(dir: &Path, out: &mut Vec<(PathBuf, String)>) -> TestResult {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            discover(&path, out)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("html" | "xhtml" | "xml")
        ) {
            let bytes = fs::read(&path)?;
            if bytes
                .windows("test_matches(".len())
                .any(|part| part == b"test_matches(")
            {
                out.push((path, String::from_utf8(bytes)?));
            }
        }
    }
    Ok(())
}

#[test]
fn wpt_matches_scripts_execute_all_literal_expectations() -> TestResult {
    let root = Path::new(env!("AUX_CORPORA_DIR")).join("wpt/css/selectors");
    let mut fixtures = Vec::new();
    discover(&root, &mut fixtures)?;
    fixtures.sort();
    let mut evidence = Vec::new();
    for (path, source) in fixtures {
        let report = run(&RunOptions {
            tests: path.clone(),
            filter: None,
            limit: None,
        })?;
        let [file] = report.files.as_slice() else {
            return Err(format!("expected one result for {}", path.display()).into());
        };
        assert!(file.notes.is_empty(), "{file:?}");
        assert!(file.skipped_externals().is_empty(), "{file:?}");
        assert_eq!(
            file.count(SubtestStatus::Pass),
            file.subtests.len(),
            "{file:?}"
        );
        // The WPT helper names each subtest after its selector. Match every
        // literal call to one successful assertion, even in mixed-helper files.
        let mut positive = 0;
        let mut negative = 0;
        let mut members = 0;
        for call in source
            .lines()
            .filter_map(|line| line.trim().strip_prefix("test_matches("))
        {
            let (subject, args) = call.split_once(',').ok_or("missing subject")?;
            let (literal, expected) = args.rsplit_once(',').ok_or("missing boolean")?;
            let selector = literal.trim().trim_matches(['\'', '"']);
            let name = format!("{selector} matches expectedly");
            assert_eq!(
                file.subtests.iter().filter(|row| row.name == name).count(),
                1,
                "{call} in {file:?}"
            );
            members += usize::from(subject.contains('.'));
            match expected.trim() {
                "true);" => positive += 1,
                "false);" => negative += 1,
                _ => return Err(format!("unaccounted expectation in {call}").into()),
            }
        }
        evidence.push((
            file.executed_scripts,
            file.subtests.len(),
            positive,
            negative,
            members,
        ));
    }
    evidence.sort_unstable();
    // Twelve detached rows including four child receivers, plus one static
    // cross-check in a document with seventeen other assertions.
    assert_eq!(evidence, [(1, 12, 8, 4, 4), (1, 18, 1, 0, 0)]);
    Ok(())
}
