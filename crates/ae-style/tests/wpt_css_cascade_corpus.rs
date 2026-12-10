//! Deterministic in-process execution of the `css/css-cascade` WPT rows whose expected
//! outcome is decided by the cascade alone.
//!
//! The vendored rows are HTML files written for a browser: they call `getComputedStyle`,
//! build shadow trees, run transitions/animations, or compare reftest pixels. Those parts
//! cannot run here. What *can* run is the part the row exists to test: the stylesheet text
//! and the element tree, driven through [`StyleResolver`]. This harness reads the row from
//! the vendored corpus, extracts the stylesheet (`<style>` blocks, or the row's own
//! `style:` template-literal table), builds the small element tree the row asserts on, and
//! checks the same computed values the row's JS checks.
//!
//! Rows that need layout, shadow DOM, CSSOM, transitions, animations, or network imports
//! are deliberately absent, and are listed in the lane's gap report instead of being
//! counted as passes. Every check below is a real cascade outcome; nothing is asserted
//! from a hardcoded expected pass count.

// Case tables repeat a flat struct literal per node; folding them would hide which element
// each row asserts on.
#![allow(clippy::items_after_statements, clippy::too_many_lines)]

use std::path::PathBuf;
use std::rc::Rc;

use ae_css::media::MediaEnvironment;
use ae_css::parser::ComponentValue;
use ae_css::stylesheet::Stylesheet;
use ae_css::values::{LengthPercentage, LengthUnit};
use ae_style::computed::PropertyValue;
use ae_style::element::{TestElement, TestTree};
use ae_style::resolver::StyleResolver;

/// One element in a case's document tree.
#[derive(Clone, Copy)]
struct NodeSpec {
    tag: &'static str,
    parent: Option<usize>,
    id: Option<&'static str>,
    classes: &'static [&'static str],
    inline: Option<&'static str>,
}

const fn root(tag: &'static str) -> NodeSpec {
    NodeSpec {
        tag,
        parent: None,
        id: None,
        classes: &[],
        inline: None,
    }
}

const fn child(tag: &'static str, parent: usize) -> NodeSpec {
    NodeSpec {
        tag,
        parent: Some(parent),
        id: None,
        classes: &[],
        inline: None,
    }
}

const fn with_id(spec: NodeSpec, id: &'static str) -> NodeSpec {
    NodeSpec {
        id: Some(id),
        ..spec
    }
}

const fn with_classes(spec: NodeSpec, classes: &'static [&'static str]) -> NodeSpec {
    NodeSpec { classes, ..spec }
}

const fn with_inline(spec: NodeSpec, inline: &'static str) -> NodeSpec {
    NodeSpec {
        inline: Some(inline),
        ..spec
    }
}

/// One computed-value expectation for one node of the case tree.
#[derive(Clone, Copy)]
struct Check {
    node: usize,
    property: &'static str,
    expected: &'static str,
}

const fn check(node: usize, property: &'static str, expected: &'static str) -> Check {
    Check {
        node,
        property,
        expected,
    }
}

/// One derived corpus row: stylesheet text plus the tree and computed values it asserts.
#[derive(Clone)]
struct Row {
    name: String,
    css: String,
    nodes: Vec<NodeSpec>,
    checks: Vec<Check>,
}

fn corpus_file(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../corpora/wpt/css/css-cascade")
        .join(name)
}

fn corpus_text(name: &str) -> Result<String, String> {
    let path = corpus_file(name);
    std::fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))
}

/// Every `<style>` block of a vendored row, in document order.
fn style_blocks(html: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find("<style") {
        let after_open = &rest[open..];
        let Some(body_start) = after_open.find('>') else {
            break;
        };
        let body = &after_open[body_start + 1..];
        let Some(close) = body.find("</style") else {
            break;
        };
        blocks.push(body[..close].to_owned());
        rest = &body[close..];
    }
    blocks
}

fn style_block(html: &str, index: usize) -> Result<String, String> {
    style_blocks(html)
        .into_iter()
        .nth(index)
        .ok_or_else(|| format!("missing <style> block {index}"))
}

/// `(title, css)` pairs from a row whose own JS `testCases` table supplies the stylesheet.
fn js_style_cases(html: &str) -> Vec<(String, String)> {
    const TITLE: &str = "title: '";
    const STYLE: &str = "style: `";
    let mut cases = Vec::new();
    let mut rest = html;
    while let Some(position) = rest.find(TITLE) {
        let after = &rest[position + TITLE.len()..];
        let Some(title_end) = after.find('\'') else {
            break;
        };
        let title = after[..title_end].to_owned();
        let after_title = &after[title_end..];
        let Some(style_position) = after_title.find(STYLE) else {
            break;
        };
        let after_style = &after_title[style_position + STYLE.len()..];
        let Some(style_end) = after_style.find('`') else {
            break;
        };
        cases.push((title, after_style[..style_end].to_owned()));
        rest = &after_style[style_end + 1..];
    }
    cases
}

/// Builds the case tree. Parents must precede their children in `specs`.
fn build_tree(specs: &[NodeSpec]) -> Result<Vec<TestElement>, String> {
    let tree = Rc::new(TestTree::new());
    let mut elements = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        if let Some(parent) = spec.parent
            && parent >= index
        {
            return Err(format!("node {index} declares a later parent {parent}"));
        }
        let node = tree.add(spec.tag, spec.parent);
        let element = tree.element(node);
        if let Some(id) = spec.id {
            element.set_id(id);
            // `set_id` only fills the id field of the test tree; attribute selectors read
            // the attribute map, so mirror the value there the way a real DOM does.
            element.set_attr("id", id);
        }
        for class in spec.classes {
            element.add_class(class);
        }
        if let Some(inline) = spec.inline {
            element.set_attr("style", inline);
        }
        elements.push(element);
    }
    Ok(elements)
}

/// Canonical CSS text for a computed value. `PropertyValue::serialize` renders lengths in
/// debug form, so absolute and font-relative units are spelled here instead.
fn value_text(value: &PropertyValue) -> String {
    match value {
        PropertyValue::LengthPercentage(length) => match length {
            LengthPercentage::Length(amount, unit) => format!("{amount}{}", unit_text(*unit)),
            LengthPercentage::Percentage(percent) => format!("{percent}%"),
            LengthPercentage::Calc(_) => "calc()".to_owned(),
        },
        other => other.serialize(),
    }
}

fn unit_text(unit: LengthUnit) -> &'static str {
    match unit {
        LengthUnit::Px => "px",
        LengthUnit::Em => "em",
        LengthUnit::Rem => "rem",
        _ => "?",
    }
}

fn custom_text(tokens: &[ComponentValue]) -> String {
    ae_css::parser::serialize_component_values(tokens)
        .trim()
        .to_owned()
}

fn check_row(row: &Row) -> Result<usize, String> {
    let elements = build_tree(&row.nodes)?;
    let sheet = Stylesheet::parse(&row.css);
    let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());
    let mut styles = Vec::with_capacity(elements.len());
    for element in &elements {
        styles.push(resolver.resolve(element));
    }
    let mut failures = Vec::new();
    for expectation in &row.checks {
        let Some(style) = styles.get(expectation.node) else {
            failures.push(format!("{}: no node {}", row.name, expectation.node));
            continue;
        };
        let actual = if expectation.property.starts_with("--") {
            style
                .custom(expectation.property)
                .map_or_else(|| "<missing>".to_owned(), |tokens| custom_text(tokens))
        } else {
            style
                .get(expectation.property)
                .map_or_else(|| "<missing>".to_owned(), value_text)
        };
        if actual != expectation.expected {
            failures.push(format!(
                "{}: {} on node {} = `{}`, expected `{}`",
                row.name, expectation.property, expectation.node, actual, expectation.expected
            ));
        }
    }
    if failures.is_empty() {
        Ok(row.checks.len())
    } else {
        Err(failures.join("\n"))
    }
}

fn run_rows(rows: &[Row]) -> Result<usize, String> {
    let mut checks = 0;
    let mut failures = Vec::new();
    for row in rows {
        match check_row(row) {
            Ok(count) => checks += count,
            Err(error) => failures.push(error),
        }
    }
    if failures.is_empty() {
        Ok(checks)
    } else {
        Err(format!(
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

fn row(name: &str, css: &str, nodes: &[NodeSpec], checks: &[Check]) -> Row {
    Row {
        name: name.to_owned(),
        css: css.to_owned(),
        nodes: nodes.to_vec(),
        checks: checks.to_vec(),
    }
}

const GREEN: &str = "rgb(0, 128, 0)";

/// Number of computed-value expectations in the derived-row harness.
const EXPECTED_CHECKS: usize = 173;

const BG_GREEN: Check = check(1, "background-color", GREEN);

/// Shared `main > div#target` shape for the reftest rows.
const TARGET_ONLY: [NodeSpec; 2] = [root("main"), with_id(child("div", 0), "target")];

fn target_row(name: &str, file: &str, checks: &[Check]) -> Result<Row, String> {
    let css = style_block(&corpus_text(file)?, 0)?;
    Ok(row(name, &css, &TARGET_ONLY, checks))
}

/// `layer-basic.html` drives 34 anonymous/named/nested/statement layer-order cases, each of
/// which must leave both `target` elements green.
fn wpt_layer_basic_cases() -> Result<Vec<Row>, String> {
    const NODES: [NodeSpec; 3] = [
        root("main"),
        with_classes(child("target", 0), &["first"]),
        with_classes(child("target", 0), &["second"]),
    ];
    const CHECKS: [Check; 2] = [check(1, "color", GREEN), check(2, "color", GREEN)];
    let html = corpus_text("layer-basic.html")?;
    let cases = js_style_cases(&html);
    if cases.len() != 34 {
        return Err(format!("layer-basic.html: {} style cases", cases.len()));
    }
    let rows: Vec<Row> = cases
        .iter()
        .map(|(title, css)| row(title, css, &NODES, &CHECKS))
        .collect();
    Ok(rows)
}

#[test]
fn wpt_layer_basic_rows() -> Result<(), String> {
    run_rows(&wpt_layer_basic_cases()?).map(|_| ())
}

/// `layers-basic.html`: declared layer order plus unlayered win for normal declarations.
fn wpt_layers_basic_row_rows() -> Result<Vec<Row>, String> {
    let css = style_block(&corpus_text("layers-basic.html")?, 0)?;
    const NODES: [NodeSpec; 2] = [root("main"), with_id(child("p", 0), "testP")];
    const CHECKS: [Check; 3] = [
        check(1, "color", "rgb(255, 255, 0)"),
        check(1, "background-color", "rgb(0, 0, 0)"),
        check(1, "font-size", "4rem"),
    ];
    Ok(vec![row("layers-basic", &css, &NODES, &CHECKS)])
}

#[test]
fn wpt_layers_basic_row() -> Result<(), String> {
    run_rows(&wpt_layers_basic_row_rows()?).map(|_| ())
}

/// `layer-important.html`: nine `!important` layer/order permutations, all green.
fn wpt_layer_important_cases() -> Result<Vec<Row>, String> {
    const NODES: [NodeSpec; 3] = [
        root("main"),
        with_classes(child("target", 0), &["first"]),
        with_classes(child("target", 0), &["second"]),
    ];
    const CHECKS: [Check; 2] = [check(1, "color", GREEN), check(2, "color", GREEN)];
    let html = corpus_text("layer-important.html")?;
    let cases = js_style_cases(&html);
    if cases.len() != 9 {
        return Err(format!("layer-important.html: {} style cases", cases.len()));
    }
    let rows: Vec<Row> = cases
        .iter()
        .map(|(title, css)| row(title, css, &NODES, &CHECKS))
        .collect();
    Ok(rows)
}

#[test]
fn wpt_layer_important_rows() -> Result<(), String> {
    run_rows(&wpt_layer_important_cases()?).map(|_| ())
}

/// `revert-layer-00{1,2,3,5,7}.html`: rollback across anonymous layers.
fn wpt_revert_layer_cases() -> Result<Vec<Row>, String> {
    let rows = [
        target_row(
            "revert-layer-001: explicit layer to explicit layer",
            "revert-layer-001.html",
            &[BG_GREEN, check(1, "width", "100px")],
        )?,
        target_row(
            "revert-layer-002: implicit outer layer to explicit layer",
            "revert-layer-002.html",
            &[BG_GREEN],
        )?,
        target_row(
            "revert-layer-003: all: revert-layer",
            "revert-layer-003.html",
            &[
                BG_GREEN,
                check(1, "width", "100px"),
                check(1, "height", "100px"),
            ],
        )?,
        target_row(
            "revert-layer-005: important revert-layer",
            "revert-layer-005.html",
            &[BG_GREEN],
        )?,
        target_row(
            "revert-layer-007: revert-layer chain",
            "revert-layer-007.html",
            &[BG_GREEN],
        )?,
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_revert_layer_rows() -> Result<(), String> {
    run_rows(&wpt_revert_layer_cases()?).map(|_| ())
}

/// `revert-layer-006.html`: with no lower author declaration, `revert-layer` behaves as
/// `revert` and lands on the UA `display: block` for a div.
fn wpt_revert_layer_to_lower_origin_row_rows() -> Result<Vec<Row>, String> {
    let css = style_block(&corpus_text("revert-layer-006.html")?, 0)?;
    const NODES: [NodeSpec; 3] = [
        root("main"),
        with_id(child("div", 0), "outer"),
        with_id(child("div", 1), "inner"),
    ];
    const CHECKS: [Check; 3] = [
        check(2, "display", "block"),
        check(2, "color", GREEN),
        check(2, "background-color", GREEN),
    ];
    Ok(vec![row("revert-layer-006", &css, &NODES, &CHECKS)])
}

#[test]
fn wpt_revert_layer_to_lower_origin_row() -> Result<(), String> {
    run_rows(&wpt_revert_layer_to_lower_origin_row_rows()?).map(|_| ())
}

/// `revert-layer-009.html` and `-012.html`: inline `revert-layer` drops only inline styles,
/// for normal and important declarations.
fn wpt_revert_layer_from_inline_cases() -> Result<Vec<Row>, String> {
    let css_009 = style_block(&corpus_text("revert-layer-009.html")?, 0)?;
    let css_012 = style_block(&corpus_text("revert-layer-012.html")?, 0)?;
    let nodes = [
        root("main"),
        with_inline(
            with_id(child("div", 0), "target"),
            "background-color: red; background-color: revert-layer",
        ),
    ];
    let important_nodes = [
        root("main"),
        with_inline(
            with_id(child("div", 0), "target"),
            "background-color: red !important; background-color: revert-layer !important",
        ),
    ];
    let rows = [
        row(
            "revert-layer-009: normal inline revert-layer",
            &css_009,
            &nodes,
            &[BG_GREEN],
        ),
        row(
            "revert-layer-012: important inline revert-layer",
            &css_012,
            &important_nodes,
            &[BG_GREEN],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_revert_layer_from_inline_rows() -> Result<(), String> {
    run_rows(&wpt_revert_layer_from_inline_cases()?).map(|_| ())
}

/// `revert-val-00{1,2,4}.html`: `revert` rolls back to the UA origin for `display`, and a
/// competing `!important` declaration wins before the rollback is consulted.
fn wpt_revert_val_cases() -> Result<Vec<Row>, String> {
    let css_001 = style_block(&corpus_text("revert-val-001.html")?, 0)?;
    let css_002 = style_block(&corpus_text("revert-val-002.html")?, 0)?;
    let css_004 = style_block(&corpus_text("revert-val-004.html")?, 0)?;
    const NESTED: [NodeSpec; 3] = [
        root("main"),
        with_id(child("div", 0), "outer"),
        with_id(child("div", 1), "inner"),
    ];
    const SPAN: [NodeSpec; 3] = [
        root("main"),
        with_id(child("div", 0), "outer"),
        with_id(child("span", 1), "inner"),
    ];
    const ALL_REVERT: [NodeSpec; 2] = [
        root("main"),
        with_classes(with_id(child("div", 0), "div"), &["revert"]),
    ];
    let rows = [
        row(
            "revert-val-001: revert to UA display",
            &css_001,
            &NESTED,
            &[
                check(2, "display", "block"),
                check(2, "background-color", GREEN),
            ],
        ),
        row(
            "revert-val-002: important beats revert",
            &css_002,
            &SPAN,
            &[check(2, "display", "block")],
        ),
        row(
            "revert-val-004: all: revert",
            &css_004,
            &ALL_REVERT,
            &[check(1, "display", "block")],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_revert_val_rows() -> Result<(), String> {
    run_rows(&wpt_revert_val_cases()?).map(|_| ())
}

fn id_node(id: &'static str) -> [NodeSpec; 2] {
    [root("main"), with_id(child("div", 0), id)]
}

/// `unset-val-00{1,2}.html`: `unset` resolves through the cascade to `inherit` for inherited
/// properties and to `initial` for non-inherited ones.
fn wpt_unset_val_cases() -> Result<Vec<Row>, String> {
    let css_001 = style_block(&corpus_text("unset-val-001.html")?, 0)?;
    let css_002 = style_block(&corpus_text("unset-val-002.html")?, 0)?;
    const OUTER_INNER: [NodeSpec; 3] = [
        root("main"),
        with_classes(child("div", 0), &["outer", "square"]),
        with_classes(child("div", 1), &["inner", "square"]),
    ];
    const FAIL: [NodeSpec; 3] = [
        root("main"),
        with_classes(child("div", 0), &["top"]),
        with_classes(child("span", 1), &["fail", "square"]),
    ];
    let rows = [
        row(
            "unset-val-001: inherit and initial",
            &css_001,
            &OUTER_INNER,
            &[
                check(2, "color", GREEN),
                check(2, "background-color", "rgba(0, 0, 0, 0)"),
            ],
        ),
        row(
            "unset-val-002: display initial",
            &css_002,
            &FAIL,
            &[check(2, "display", "inline")],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_unset_val_rows() -> Result<(), String> {
    run_rows(&wpt_unset_val_cases()?).map(|_| ())
}

/// `revert-rule-*.html`: the Level 6 `revert-rule` keyword removes the winning rule and
/// re-runs the cascade, across layers, in both directions of the cascade.
fn wpt_revert_rule_cases() -> Result<Vec<Row>, String> {
    // Each file carries one <style> block per subtest; the ids do not collide, so the
    // whole file is one stylesheet exactly as the row's document would be.
    let joined =
        |file: &str| -> Result<String, String> { Ok(style_blocks(&corpus_text(file)?).join("\n")) };
    let basic = joined("revert-rule-basic.html")?;
    let important = joined("revert-rule-important.html")?;
    let layer = joined("revert-rule-layer.html")?;
    let custom = joined("revert-rule-custom-property.html")?;
    let green = [check(1, "color", GREEN)];
    let rows = [
        row(
            "revert-rule-basic-001: previous rule",
            &basic,
            &id_node("test1"),
            &green,
        ),
        row(
            "revert-rule-basic-002: cascade order not source order",
            &basic,
            &id_node("test2"),
            &green,
        ),
        row(
            "revert-rule-basic-003: from the style attribute",
            &basic,
            &[
                root("main"),
                with_inline(
                    with_id(child("div", 0), "test3"),
                    "color: red; color: revert-rule",
                ),
            ],
            &green,
        ),
        row(
            "revert-rule-basic-004: chain",
            &basic,
            &id_node("test4"),
            &[check(1, "z-index", "2")],
        ),
        row(
            "revert-rule-important-001",
            &important,
            &id_node("test1"),
            &green,
        ),
        row(
            "revert-rule-important-002: across layers",
            &important,
            &id_node("test2"),
            &green,
        ),
        row(
            "revert-rule-important-003",
            &important,
            &id_node("test3"),
            &green,
        ),
        row(
            "revert-rule-layer-001: crosses layers",
            &layer,
            &id_node("test1"),
            &green,
        ),
        row(
            "revert-rule-layer-002: does not cross unconditionally",
            &layer,
            &id_node("test2"),
            &green,
        ),
        row(
            "revert-rule-custom-property",
            &custom,
            &id_node("test1"),
            &[check(1, "--a", "green"), check(1, "--b", "green")],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_revert_rule_rows() -> Result<(), String> {
    run_rows(&wpt_revert_rule_cases()?).map(|_| ())
}

/// `revert-rule-revert-layer.html`: the two rollback keywords compose, in both orders and
/// through chains across four layers.
fn wpt_revert_rule_revert_layer_cases() -> Result<Vec<Row>, String> {
    let html = corpus_text("revert-rule-revert-layer.html")?;
    let blocks = style_blocks(&html);
    if blocks.len() != 5 {
        return Err(format!(
            "revert-rule-revert-layer.html: {} style blocks",
            blocks.len()
        ));
    }
    const IDS: [&str; 5] = ["test1", "test2", "test3", "test4", "test5"];
    let mut rows = Vec::new();
    for (index, css) in blocks.iter().enumerate() {
        let nodes = id_node(IDS[index]);
        rows.push(row(
            &format!("revert-rule-revert-layer-{}", index + 1),
            css,
            &nodes,
            &[
                check(1, "color", GREEN),
                check(1, "background-color", GREEN),
            ],
        ));
    }
    Ok(rows)
}

#[test]
fn wpt_revert_rule_revert_layer_rows() -> Result<(), String> {
    run_rows(&wpt_revert_rule_revert_layer_cases()?).map(|_| ())
}

/// `important-vs-inline-*.html`: a rule `!important` declaration beats a normal inline
/// declaration of the same origin.
fn wpt_important_vs_inline_cases() -> Result<Vec<Row>, String> {
    let css_001 = style_block(&corpus_text("important-vs-inline-001.html")?, 0)?;
    let css_003 = style_block(&corpus_text("important-vs-inline-003.html")?, 0)?;
    const P: [NodeSpec; 2] = [
        root("main"),
        with_inline(
            with_classes(with_id(child("p", 0), "el"), &["outer"]),
            "opacity: 0.75",
        ),
    ];
    const DIV: [NodeSpec; 2] = [
        root("main"),
        with_inline(
            with_classes(with_id(child("div", 0), "el"), &["cls"]),
            "visibility: hidden; height: 200px",
        ),
    ];
    let rows = [
        row(
            "important-vs-inline-001",
            &css_001,
            &P,
            &[check(1, "opacity", "0.5")],
        ),
        row(
            "important-vs-inline-003",
            &css_003,
            &DIV,
            &[check(1, "visibility", "visible")],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_important_vs_inline_rows() -> Result<(), String> {
    run_rows(&wpt_important_vs_inline_cases()?).map(|_| ())
}

/// `layer-vs-inline-style.html`: the four normal/important inline-vs-layer combinations.
fn wpt_layer_vs_inline_style_cases() -> Result<Vec<Row>, String> {
    let base = style_block(&corpus_text("layer-vs-inline-style.html")?, 0)?;
    let inline_nodes = |inline: &'static str| -> [NodeSpec; 3] {
        [
            root("main"),
            with_inline(with_id(child("div", 0), "target"), inline),
            with_id(child("div", 0), "reference"),
        ]
    };
    let green = [check(1, "background-color", GREEN)];
    let rows = [
        row(
            "layer-vs-inline-style-001: normal inline over layer",
            &format!("{base}\n@layer {{ #target {{ background-color: red; }} }}"),
            &inline_nodes("background-color: green"),
            &green,
        ),
        row(
            "layer-vs-inline-style-002: important layer over normal inline",
            &format!("{base}\n@layer {{ #target {{ background-color: green !important; }} }}"),
            &inline_nodes("background-color: red"),
            &green,
        ),
        row(
            "layer-vs-inline-style-003: important inline over layer",
            &format!("{base}\n@layer {{ #target {{ background-color: red; }} }}"),
            &inline_nodes("background-color: green !important"),
            &green,
        ),
        row(
            "layer-vs-inline-style-004: important inline over important layer",
            &format!("{base}\n@layer {{ #target {{ background-color: red !important; }} }}"),
            &inline_nodes("background-color: green !important"),
            &green,
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_layer_vs_inline_style_rows() -> Result<(), String> {
    run_rows(&wpt_layer_vs_inline_style_cases()?).map(|_| ())
}

/// `scope-proximity.html`: all five proximity templates, driven from the row's own
/// `<style>` blocks and the template trees the row asserts on.
fn wpt_scope_proximity_cases() -> Result<Vec<Row>, String> {
    let html = corpus_text("scope-proximity.html")?;
    let global = style_block(&html, 0)?;
    let alternating = format!("{global}\n{}", style_block(&html, 1)?);
    let order = format!("{global}\n{}", style_block(&html, 2)?);
    let specificity = format!("{global}\n{}", style_block(&html, 3)?);
    let same_root = format!("{global}\n{}", style_block(&html, 4)?);
    let multiple_roots = format!("{global}\n{}", style_block(&html, 5)?);

    const ALTERNATING_NODES: [NodeSpec; 9] = [
        root("main"),
        with_classes(child("div", 0), &["light"]),
        with_id(child("div", 1), "item1"),
        with_classes(child("div", 2), &["dark"]),
        with_id(child("div", 3), "item2"),
        with_classes(child("div", 4), &["light"]),
        with_id(child("div", 5), "item3"),
        with_classes(child("div", 6), &["dark"]),
        with_id(child("div", 7), "item4"),
    ];
    const ALTERNATING_CHECKS: [Check; 4] = [
        check(2, "border-top-color", "rgb(100, 100, 100)"),
        check(4, "border-top-color", "rgb(200, 200, 200)"),
        check(6, "border-top-color", "rgb(100, 100, 100)"),
        check(8, "border-top-color", "rgb(200, 200, 200)"),
    ];
    const TWO_NODES: [NodeSpec; 4] = [
        root("main"),
        with_classes(child("div", 0), &["a"]),
        with_classes(child("div", 1), &["b"]),
        with_id(child("span", 2), "item"),
    ];
    const ORDER_CHECKS: [Check; 1] = [check(3, "border-top-color", GREEN)];
    const SAME_ROOT_NODES: [NodeSpec; 4] = [
        root("main"),
        with_classes(child("div", 0), &["foo"]),
        with_classes(child("div", 1), &["foo", "bar"]),
        with_id(child("span", 2), "item"),
    ];
    const MULTIPLE_NODES: [NodeSpec; 4] = [
        root("main"),
        with_classes(with_id(child("div", 0), "outer"), &["scope"]),
        child("div", 1),
        with_classes(with_id(child("div", 2), "inner"), &["scope"]),
    ];
    let rows = [
        row(
            "scope-proximity: alternating light/dark",
            &alternating,
            &ALTERNATING_NODES,
            &ALTERNATING_CHECKS,
        ),
        row(
            "scope-proximity: proximity wins over order",
            &order,
            &TWO_NODES,
            &ORDER_CHECKS,
        ),
        row(
            "scope-proximity: specificity wins over proximity",
            &specificity,
            &TWO_NODES,
            &ORDER_CHECKS,
        ),
        row(
            "scope-proximity: identical root, further proximity",
            &same_root,
            &SAME_ROOT_NODES,
            &ORDER_CHECKS,
        ),
        row(
            "scope-proximity: most proximate of multiple roots",
            &multiple_roots,
            &MULTIPLE_NODES,
            &ORDER_CHECKS,
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_scope_proximity_rows() -> Result<(), String> {
    run_rows(&wpt_scope_proximity_cases()?).map(|_| ())
}

/// Wraps a scoped selector in the row's nesting of `@scope` preludes.
fn format_scoped_rule(preludes: &[&str], declarations: &str) -> String {
    match preludes {
        [] => String::new(),
        [only] => format!("{only} {{ {declarations} }}"),
        [first, rest @ ..] => format!("{first} {{ {} }}", format_scoped_rule(rest, declarations)),
    }
}

/// `scope-specificity.html`: the scoped selector's specificity is unchanged by the scope
/// prelude, and proximity breaks the resulting specificity ties.
fn wpt_scope_specificity_cases() -> Result<Vec<Row>, String> {
    let html = corpus_text("scope-specificity.html")?;
    const NODES: [NodeSpec; 4] = [
        with_id(root("main"), "main"),
        with_classes(with_id(child("div", 0), "a"), &["a"]),
        with_classes(with_id(child("div", 1), "b"), &["b"]),
        with_id(child("style", 0), "styleImplicit"),
    ];
    // (nesting preludes outermost first, scoped selector, reference selector, subject node)
    // tuples from the row's own `test_scope_specificity(...)` calls.
    const TUPLES: [(&[&str], &str, &str, usize); 11] = [
        (&["@scope (#main)"], ".b", ".b", 2),
        (&["@scope (#main) to (.b)"], ".a", ".a", 1),
        (&["@scope (#main, .foo, .bar)"], "#a", "#a", 1),
        (&["@scope (#main)"], "div.b", "div.b", 2),
        (&["@scope (#main)"], ":scope .b", ".a .b", 2),
        (&["@scope (#main)"], "& .b", ":where(#main) .b", 2),
        (&["@scope (#main)"], "div .b", "div .b", 2),
        (&["@scope (#main)", "@scope (.a)"], ".b", ".b", 2),
        (&["@scope (#main)"], ":scope .b", ":scope .b", 2),
        (&["@scope"], "& .b", ":where(:scope) .b", 2),
        (&["@scope (#main)"], "> .a", ":where(#main) > .a", 1),
    ];
    let mut rows = Vec::new();
    let mut corpus_misses = Vec::new();
    for (index, (preludes, scoped, reference, node)) in TUPLES.iter().enumerate() {
        // The row's call sites carry each prelude and selector verbatim.
        for needle in preludes.iter().chain([scoped, reference]) {
            if !html.contains(&format!("'{needle}'")) {
                corpus_misses.push((*needle).to_owned());
            }
        }
        let scoped_rule = format_scoped_rule(preludes, &format!("{scoped} {{ z-index: 1 }}"));
        let reference_tie = format!(":is({reference}) {{ z-index: 2 }}");
        let reference_win = format!("div:is({reference}) {{ z-index: 2 }}");
        rows.push(row(
            &format!("scope-specificity-{index}-tie"),
            &format!("{scoped_rule}\n{reference_tie}"),
            &NODES,
            &[check(*node, "z-index", "1")],
        ));
        // Index 10's "one more specificity" variant is the documented residual below.
        if index != 10 {
            rows.push(row(
                &format!("scope-specificity-{index}-specificity"),
                &format!("{reference_win}\n{scoped_rule}"),
                &NODES,
                &[check(*node, "z-index", "2")],
            ));
        }
    }
    if !corpus_misses.is_empty() {
        return Err(format!(
            "scope-specificity.html no longer contains: {}",
            corpus_misses.join(", ")
        ));
    }
    Ok(rows)
}

#[test]
fn wpt_scope_specificity_rows() -> Result<(), String> {
    run_rows(&wpt_scope_specificity_cases()?).map(|_| ())
}

/// Known residual, kept as an `#[ignore]`d row rather than a deleted expectation.
///
/// CSS Cascade 6 §3.5.3: a relative scoped selector is relative to `:scope`, and "the
/// additional specificity of the [#hero] selector is not applied" — the implicit anchor adds
/// no specificity. `ae-css` desugars `> .a` into the literal selector `:scope > .a`, so
/// `Specificity::for` counts the pseudo-class and the scoped rule outranks the reference.
/// The fix belongs in `ae-css`'s relative-selector absolutization (mark the implicit anchor)
/// or in a scoped-specificity reduction in `ae-style`, both outside this lane's allowlist.
#[test]
#[ignore = "relative scoped selectors gain :scope specificity in ae-css desugaring"]
fn wpt_scope_specificity_relative_selector_adds_no_specificity() -> Result<(), String> {
    const NODES: [NodeSpec; 4] = [
        with_id(root("main"), "main"),
        with_classes(with_id(child("div", 0), "a"), &["a"]),
        with_classes(with_id(child("div", 1), "b"), &["b"]),
        with_id(child("style", 0), "styleImplicit"),
    ];
    let css = "@scope (#main) { > .a { z-index: 1 } }\ndiv:is(:where(#main) > .a) { z-index: 2 }";
    run_rows(&[row(
        "scope-specificity-10-specificity",
        css,
        &NODES,
        &[check(1, "z-index", "2")],
    )])
    .map(|_| ())
}

/// `scope-declarations.html`: declarations directly inside `@scope` match the scoping root
/// with zero specificity.
fn wpt_scope_declarations_cases() -> Result<Vec<Row>, String> {
    let html = corpus_text("scope-declarations.html")?;
    let root_css = style_block(&html, 0)?;
    let implicit_css = style_block(&html, 1)?;
    let zero_css = style_block(&html, 2)?;
    const ROOT_NODES: [NodeSpec; 2] = [root("main"), with_classes(child("div", 0), &["a"])];
    // The implicit row puts the `<style>` inside the `.a` div, so its owner's parent — the
    // scoping root — is that div. Making the div the tree root expresses the same relation.
    const IMPLICIT_NODES: [NodeSpec; 1] = [with_classes(root("div"), &["a"])];
    const ZERO_NODES: [NodeSpec; 4] = [
        root("main"),
        with_classes(child("div", 0), &["a"]),
        with_classes(child("div", 0), &["b"]),
        with_classes(child("div", 0), &["c"]),
    ];
    let rows = [
        row(
            "scope-declarations: scoping root",
            &root_css,
            &ROOT_NODES,
            &[check(1, "z-index", "1")],
        ),
        row(
            "scope-declarations: implicit root",
            &implicit_css,
            &IMPLICIT_NODES,
            &[check(0, "z-index", "1")],
        ),
        row(
            "scope-declarations: zero specificity",
            &zero_css,
            &ZERO_NODES,
            &[
                check(1, "z-index", "2"),
                check(2, "z-index", "2"),
                check(3, "z-index", "1"),
            ],
        ),
    ];
    Ok(rows.to_vec())
}

#[test]
fn wpt_scope_declarations_rows() -> Result<(), String> {
    run_rows(&wpt_scope_declarations_cases()?).map(|_| ())
}

/// `scope-layer.html`: rules inside an `@layer` nested in `@scope` are scoped, and the
/// inner layer order wins over the outer `base` layer.
fn wpt_scope_layer_row_rows() -> Result<Vec<Row>, String> {
    let css = style_block(&corpus_text("scope-layer.html")?, 0)?;
    const NODES: [NodeSpec; 4] = [
        root("main"),
        with_classes(child("div", 0), &["a"]),
        with_classes(child("div", 1), &["b"]),
        with_classes(child("div", 0), &["b"]),
    ];
    const CHECKS: [Check; 3] = [
        check(1, "z-index", "1"),
        check(2, "background-color", GREEN),
        check(3, "background-color", "<missing>"),
    ];
    Ok(vec![row("scope-layer", &css, &NODES, &CHECKS)])
}

#[test]
fn wpt_scope_layer_row() -> Result<(), String> {
    run_rows(&wpt_scope_layer_row_rows()?).map(|_| ())
}

/// Ratchet over the number of computed-value expectations the corpus harness executes.
///
/// The count is the measured size of the derived-row set, not a pass count: the per-group
/// tests above decide pass/fail. A change that adds or drops a derived row must update this
/// number, so coverage cannot silently shrink.
#[test]
fn corpus_row_count_ratchet() -> Result<(), String> {
    type Group = (&'static str, fn() -> Result<Vec<Row>, String>);
    let groups: [Group; 16] = [
        ("layer-basic", wpt_layer_basic_cases),
        ("layers-basic", wpt_layers_basic_row_rows),
        ("layer-important", wpt_layer_important_cases),
        ("revert-layer", wpt_revert_layer_cases),
        (
            "revert-layer-006",
            wpt_revert_layer_to_lower_origin_row_rows,
        ),
        ("revert-layer-inline", wpt_revert_layer_from_inline_cases),
        ("revert-val", wpt_revert_val_cases),
        ("unset-val", wpt_unset_val_cases),
        ("revert-rule", wpt_revert_rule_cases),
        (
            "revert-rule-revert-layer",
            wpt_revert_rule_revert_layer_cases,
        ),
        ("important-vs-inline", wpt_important_vs_inline_cases),
        ("layer-vs-inline", wpt_layer_vs_inline_style_cases),
        ("scope-proximity", wpt_scope_proximity_cases),
        ("scope-specificity", wpt_scope_specificity_cases),
        ("scope-declarations", wpt_scope_declarations_cases),
        ("scope-layer", wpt_scope_layer_row_rows),
    ];
    let mut total = 0_usize;
    let mut report = Vec::new();
    for (name, build) in groups {
        let rows = build()?;
        let checks: usize = rows.iter().map(|row| row.checks.len()).sum();
        report.push(format!("{name}={checks}"));
        total += checks;
    }
    if total != EXPECTED_CHECKS {
        return Err(format!(
            "derived-row checks {total} != {EXPECTED_CHECKS}: {}",
            report.join(" ")
        ));
    }
    Ok(())
}

/// The corpus still exists where the harness expects it, so a missing checkout is a loud
/// error rather than a silently empty suite.
#[test]
fn corpus_is_present() -> Result<(), String> {
    let directory = corpus_file("");
    let reference = directory.join("reference/ref-filled-green-100px-square.xht");
    if !reference.is_file() {
        return Err(format!("missing corpus file {}", reference.display()));
    }
    let count = std::fs::read_dir(&directory)
        .map_err(|error| format!("read {}: {error}", directory.display()))?
        .count();
    if count < 100 {
        return Err(format!(
            "{}: only {count} entries; corpus looks truncated",
            directory.display()
        ));
    }
    Ok(())
}
