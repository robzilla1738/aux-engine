//! Runs the vendored WPT accessibility corpora through the engine's HTML
//! parser, snapshot projection, and accessibility tree.
//!
//! Scope: static `data-expectedrole`, `data-expectedlabel`, `data-expectedproperties`,
//! and `class="ex-generic"` expectations in `.corpora/wpt/{accname,wai-aria,
//! html-aam,core-aam,svg-aam}`. Rows generated at runtime by `aria-utils.js`
//! (`assignAndVerifyRolesByRoleNames`, `HtmlAamAccnameUtils`) or requiring
//! shadow DOM / computed CSS / the `test_driver` `WebDriver` extension are not
//! statically present and are reported separately.
//!
//! Spec: `AccName` 1.2 §4.3, WAI-ARIA 1.2 §5/§6, HTML-AAM, SVG-AAM §6/§8.

#![allow(clippy::print_stderr)]

use std::error::Error;
use std::path::{Path, PathBuf};

use ae_a11y::{Attribute, Role, Snapshot, SnapshotNode, accessibility_tree, accessible_name_of};
use ae_base::NodeSlot;
use ae_dom::Document;

const DIRECTORIES: [&str; 5] = ["accname", "wai-aria", "html-aam", "core-aam", "svg-aam"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn collect_html(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if matches!(
                name,
                "manual" | "aamtests" | "resources" | "scripts" | "tools"
            ) {
                continue;
            }
            collect_html(&path, out)?;
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Project a parsed document onto snapshot nodes. Mirrors
/// `tests/render_path.rs::snapshot_of`.
fn snapshot_of(document: &Document) -> Result<Snapshot, Box<dyn Error>> {
    let mut nodes: Vec<SnapshotNode> = Vec::new();
    let mut next_id: u32 = 1;
    let mut stack: Vec<(NodeSlot, Option<u32>)> = Vec::new();
    for child in children_of(document, document.root())?.into_iter().rev() {
        stack.push((child, None));
    }
    while let Some((node, parent)) = stack.pop() {
        let (local_name, text, attributes, id) = match document.node_type(node)? {
            1 => {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                let attributes = document
                    .attribute_pairs_ns(node)?
                    .into_iter()
                    .map(|attribute| Attribute {
                        name: attribute.name,
                        value: attribute.value,
                    })
                    .collect();
                (
                    document.element_local_name(node)?.to_owned(),
                    String::new(),
                    attributes,
                    Some(id),
                )
            }
            3 => {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                (
                    "#text".to_owned(),
                    document.text(node)?.to_owned(),
                    Vec::new(),
                    Some(id),
                )
            }
            _ => (String::new(), String::new(), Vec::new(), None),
        };
        let child_parent = match id {
            Some(id) => {
                nodes.push(SnapshotNode {
                    id,
                    parent,
                    local_name,
                    attributes,
                    text,
                });
                Some(id)
            }
            None => parent,
        };
        for child in children_of(document, node)?.into_iter().rev() {
            stack.push((child, child_parent));
        }
    }
    Ok(Snapshot::new(nodes)?)
}

fn children_of(document: &Document, node: NodeSlot) -> Result<Vec<NodeSlot>, Box<dyn Error>> {
    let mut children = Vec::new();
    let mut cursor = document.first_child(node)?;
    while let Some(child) = cursor {
        children.push(child);
        cursor = document.next_sibling(child)?;
    }
    Ok(children)
}

fn ascii_flat(value: &str) -> String {
    let mut out = String::new();
    let mut pending = false;
    for character in value.chars() {
        if matches!(character, ' ' | '\n' | '\r' | '\t' | '\u{000c}') {
            pending = !out.is_empty();
            continue;
        }
        if pending {
            out.push(' ');
            pending = false;
        }
        out.push(character);
    }
    out
}

#[derive(Default)]
struct Totals {
    rows: usize,
    passed: usize,
    failed: Vec<String>,
    unsupported: Vec<String>,
    harness: Vec<String>,
    no_static: Vec<String>,
    parse_errors: Vec<String>,
}

/// Rows whose expectation is decided by computed CSS, generated content,
/// shadow DOM, or a conflicting tentative file. The snapshot model carries no
/// styles or shadow roots, so these need a style/shadow-aware WPT harness.
fn needs_harness(relative: &str, testname: &str) -> bool {
    const FILES: [&str; 6] = [
        "shadowdom/",
        "comp_name_from_pseudo_content_marker",
        "comp_name_from_content_alt_counter",
        "comp_name_from_content_display_contents",
        "comp_content_visibility",
        "role-img.tentative.html",
    ];
    if FILES.iter().any(|needle| relative.contains(needle)) {
        return true;
    }
    [
        "::before",
        "::after",
        "::marker",
        "counter",
        "display:block",
        "display:inline-block",
        "display:",
        "visibility:",
        "text-transform",
        "shadow",
        "slotted",
        "slot",
        "content-visibility",
        "display contents",
    ]
    .iter()
    .any(|needle| testname.contains(needle))
}

fn find_node(tree: &[ae_a11y::AccessibleNode], id: u32) -> Option<&ae_a11y::AccessibleNode> {
    let mut stack: Vec<&ae_a11y::AccessibleNode> = tree.iter().collect();
    while let Some(node) = stack.pop() {
        if node.id == id {
            return Some(node);
        }
        for child in &node.children {
            stack.push(child);
        }
    }
    None
}

fn attr<'a>(attributes: &'a [Attribute], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value.as_str())
}

fn parse_properties(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = raw.trim();
    if let Some(stripped) = rest.strip_prefix('{') {
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_suffix('}') {
        rest = stripped;
    }
    for pair in rest.split(',') {
        let Some((key, value)) = pair.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches('"').to_owned();
        let value = value.trim().trim_matches('"').trim_matches('\'').to_owned();
        out.push((key, value));
    }
    out
}

fn property_value(node: Option<&ae_a11y::AccessibleNode>, key: &str) -> Option<String> {
    let node = node?;
    match key {
        "role" => Some(node.role.name().to_owned()),
        "label" => Some(node.name.clone()),
        "description" => Some(node.description.clone()),
        "checked" => Some(match node.states.checked {
            Some(ae_a11y::Toggle::True) => "true".to_owned(),
            Some(ae_a11y::Toggle::False) => "false".to_owned(),
            Some(ae_a11y::Toggle::Mixed) => "mixed".to_owned(),
            None => "undefined".to_owned(),
        }),
        "pressed" => Some(match node.states.pressed {
            Some(ae_a11y::Toggle::True) => "true".to_owned(),
            Some(ae_a11y::Toggle::False) => "false".to_owned(),
            Some(ae_a11y::Toggle::Mixed) => "mixed".to_owned(),
            None => "undefined".to_owned(),
        }),
        "expanded" => Some(match node.states.expanded {
            Some(true) => "true".to_owned(),
            Some(false) => "false".to_owned(),
            None => "undefined".to_owned(),
        }),
        "selected" => Some(match node.states.selected {
            Some(true) => "true".to_owned(),
            Some(false) => "false".to_owned(),
            None => "undefined".to_owned(),
        }),
        other => {
            eprintln!("unmodeled property {other}");
            None
        }
    }
}

fn is_role_expectation(expected: &str) -> bool {
    !expected.is_empty()
        && expected
            .chars()
            .all(|character| character.is_ascii_lowercase() || character == '-')
        && !matches!(expected, "undefined")
}

#[allow(clippy::too_many_lines)]
fn run_file(path: &Path, relative: &str, totals: &mut Totals) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: read: {error}"));
            return;
        }
    };
    let has_static = text.contains("data-expectedrole")
        || text.contains("data-expectedlabel")
        || text.contains("data-expectedproperties")
        || text.contains("ex-generic");
    if !has_static {
        totals.no_static.push(relative.to_owned());
        return;
    }
    let mut document = match Document::new() {
        Ok(document) => document,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: document: {error}"));
            return;
        }
    };
    if let Err(error) = document.set_document_html(&text) {
        totals
            .parse_errors
            .push(format!("{relative}: parse: {error}"));
        return;
    }
    let snapshot = match snapshot_of(&document) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            totals
                .parse_errors
                .push(format!("{relative}: snapshot: {error}"));
            return;
        }
    };
    let tree = accessibility_tree(&snapshot);

    for node in snapshot.nodes() {
        if let Some(expected_role) = attr(&node.attributes, "data-expectedrole") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if needs_harness(relative, name) {
                totals.harness.push(format!("{relative} [{name}] role"));
                continue;
            }
            if !is_role_expectation(expected_role) {
                totals.unsupported.push(format!(
                    "{relative} [{name}] role expectation {expected_role:?}"
                ));
                continue;
            }
            totals.rows += 1;
            let actual =
                find_node(&tree, node.id).map_or("generic", |accessible| accessible.role.name());
            if actual == expected_role {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{name}] expected role {expected_role}, got {actual}"
                ));
            }
        } else if attr(&node.attributes, "class").is_some_and(|class| {
            class
                .split_ascii_whitespace()
                .any(|part| part == "ex-generic")
        }) {
            // `class="ex-generic"` rows accept generic / "" / none.
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if needs_harness(relative, name) {
                totals.harness.push(format!("{relative} [{name}] generic"));
                continue;
            }
            totals.rows += 1;
            let actual = find_node(&tree, node.id).map(|accessible| accessible.role.name());
            if actual.is_none() || actual == Some("generic") {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{}] expected generic/ignored, got {}",
                    attr(&node.attributes, "data-testname").unwrap_or("<unnamed>"),
                    actual.unwrap_or("<none>")
                ));
            }
        }
    }

    for node in snapshot.nodes() {
        if let Some(raw_expected) = attr(&node.attributes, "data-expectedlabel") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if needs_harness(relative, name) {
                totals.harness.push(format!("{relative} [{name}] label"));
                continue;
            }
            if raw_expected.contains("SPEC_AMBIGUOUS") {
                totals
                    .unsupported
                    .push(format!("{relative} [{name}] ambiguous label expectation"));
                continue;
            }
            totals.rows += 1;
            let expected = ascii_flat(raw_expected);
            let actual = accessible_name_of(&snapshot, node.id).unwrap_or_default();
            if ascii_flat(&actual) == expected {
                totals.passed += 1;
            } else {
                totals.failed.push(format!(
                    "{relative} [{name}] expected label {expected:?}, got {:?}",
                    ascii_flat(&actual)
                ));
            }
        }
        if let Some(raw_expected) = attr(&node.attributes, "data-expectedproperties") {
            let name = attr(&node.attributes, "data-testname").unwrap_or("<unnamed>");
            if needs_harness(relative, name) {
                totals
                    .harness
                    .push(format!("{relative} [{name}] properties"));
                continue;
            }
            let actual = find_node(&tree, node.id);
            for (key, expected) in parse_properties(raw_expected) {
                totals.rows += 1;
                match property_value(actual, &key) {
                    Some(value) if value == expected => totals.passed += 1,
                    Some(value) => totals.failed.push(format!(
                        "{relative} [{name}] property {key}: expected {expected:?}, got {value:?}"
                    )),
                    None => totals.failed.push(format!(
                        "{relative} [{name}] property {key}: expected {expected:?}, element ignored"
                    )),
                }
            }
        }
    }
}

fn run_corpus() -> Vec<(&'static str, Totals)> {
    let root = workspace_root();
    let mut results = Vec::new();
    for directory in DIRECTORIES {
        let dir = root.join(".corpora/wpt").join(directory);
        let mut files = Vec::new();
        if collect_html(&dir, &mut files).is_err() {
            continue;
        }
        let mut totals = Totals::default();
        for file in files {
            let relative = file
                .strip_prefix(&root)
                .unwrap_or(&file)
                .to_string_lossy()
                .into_owned();
            run_file(&file, &relative, &mut totals);
        }
        results.push((directory, totals));
    }
    results
}

#[test]
fn wpt_a11y_corpus_has_no_regressions() {
    let results = run_corpus();
    let expected: [(&str, usize); 5] = [
        ("accname", 410),
        ("wai-aria", 264),
        ("html-aam", 362),
        ("core-aam", 8),
        ("svg-aam", 44),
    ];
    let mut total_rows = 0usize;
    let mut total_failed = 0usize;
    let mut total_parse_errors = 0usize;
    for (directory, totals) in &results {
        eprintln!(
            "a11y WPT {directory}: {}/{} static rows passed; {} failed; {} needs style/shadow harness; {} unsupported expectations; {} files with no static rows; {} parse errors",
            totals.passed,
            totals.rows,
            totals.failed.len(),
            totals.harness.len(),
            totals.unsupported.len(),
            totals.no_static.len(),
            totals.parse_errors.len()
        );
        for failure in totals.failed.iter().take(400) {
            eprintln!("FAIL {failure}");
        }
        for unsupported in totals.unsupported.iter().take(100) {
            eprintln!("UNSUPPORTED {unsupported}");
        }
        for error in &totals.parse_errors {
            eprintln!("ERROR {error}");
        }
        let Some((_, expected_rows)) = expected.iter().find(|(name, _)| name == directory) else {
            continue;
        };
        assert_eq!(
            totals.rows, *expected_rows,
            "{directory} runnable row count drifted; update evidence and this ratchet together"
        );
        total_rows += totals.rows;
        total_failed += totals.failed.len();
        total_parse_errors += totals.parse_errors.len();
    }
    assert!(total_rows > 0, "corpus not found under .corpora/wpt");
    assert_eq!(
        total_failed, 0,
        "{total_failed} of {total_rows} static WPT accessibility rows failed; see stderr"
    );
    assert_eq!(
        total_parse_errors, 0,
        "static WPT accessibility rows hit parse errors; see stderr"
    );
}

#[test]
fn every_corpus_directory_is_present() {
    let root = workspace_root();
    for directory in DIRECTORIES {
        let path = root.join(".corpora/wpt").join(directory);
        assert!(path.is_dir(), "missing corpus directory {}", path.display());
    }
}

#[allow(dead_code)]
fn _role_type_check(role: Role) -> &'static str {
    role.name()
}
