//! Ported `web-platform-tests/accname/name` cases.
//!
//! Each test restates the WPT markup (attributes, element nesting, text nodes)
//! and the `data-expectedlabel` value from the pinned WPT revision
//! `e537cb40fa870f31d68471d5ba37d72342a5acb2` (`corpus-pins.toml`
//! `[corpus.wpt]`). The snapshot model carries no style, shadow tree, or
//! generated content, so only cases decided by markup, `aria-*` attributes,
//! the `hidden` attribute, and text-node boundaries are ported; cases that
//! depend on `display`/`visibility`, `::before`/`::after`, or `shadowdom/`
//! are out of scope.
//!
//! Spec: `AccName` 1.2 §4.3 (`w3c.github.io/accname/`), HTML-AAM §4.1.

use ae_a11y::{AccessibleNode, Role, Snapshot, SnapshotNode, accessibility_tree};

fn element(
    id: u32,
    parent: Option<u32>,
    local_name: &str,
    attributes: &[(&str, &str)],
) -> SnapshotNode {
    SnapshotNode {
        id,
        parent,
        local_name: local_name.to_owned(),
        attributes: attributes
            .iter()
            .map(|(name, value)| ae_a11y::Attribute {
                name: (*name).to_owned(),
                value: (*value).to_owned(),
            })
            .collect(),
        text: String::new(),
    }
}

fn text(id: u32, parent: u32, value: &str) -> SnapshotNode {
    SnapshotNode {
        id,
        parent: Some(parent),
        local_name: "#text".to_owned(),
        attributes: Vec::new(),
        text: value.to_owned(),
    }
}

fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<AccessibleNode> {
    let snapshot = Snapshot::new(nodes);
    assert!(snapshot.is_ok(), "test snapshots are valid by construction");
    snapshot.map_or_else(|_| Vec::new(), |snapshot| accessibility_tree(&snapshot))
}

fn find(tree: &[AccessibleNode], id: u32) -> Option<&AccessibleNode> {
    let mut pending: Vec<&AccessibleNode> = tree.iter().collect();
    while let Some(node) = pending.pop() {
        if node.id == id {
            return Some(node);
        }
        for child in &node.children {
            pending.push(child);
        }
    }
    None
}

fn name_of(tree: &[AccessibleNode], id: u32) -> Option<String> {
    find(tree, id).map(|node| node.name.clone())
}

fn role_of(tree: &[AccessibleNode], id: u32) -> Option<Role> {
    find(tree, id).map(|node| node.role)
}

/// `accname/name/comp_hidden_not_referenced.html`, testname "button containing
/// a rendered, unreferenced element that is aria-hidden=true, an unreferenced
/// element with the hidden host language attribute, and an unreferenced
/// element that is unconditionally rendered".
///
/// ```html
/// <button data-expectedlabel="visible to all users">
///   <span aria-hidden="true">hidden,</span>
///   <span hidden>hidden from all users,</span>
///   <span>visible to all users</span>
/// </button>
/// ```
#[test]
fn wpt_hidden_not_referenced_ignores_unreferenced_hidden_children() {
    let tree = tree_of(vec![
        element(1, None, "button", &[]),
        element(2, Some(1), "span", &[("aria-hidden", "true")]),
        text(3, 2, "hidden,"),
        element(4, Some(1), "span", &[("hidden", "")]),
        text(5, 4, "hidden from all users,"),
        element(6, Some(1), "span", &[]),
        text(7, 6, "visible to all users"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Button));
    assert_eq!(name_of(&tree, 1).as_deref(), Some("visible to all users"));
}

/// `accname/name/comp_hidden_not_referenced.html`, testnames "button labelled
/// by element that is aria-hidden=true" and "link labelled by elements with
/// assorted visibility and a11y tree exposure".
///
/// ```html
/// <button aria-labelledby="b2">
///   <span aria-hidden="true" id="b2">hidden but referenced,</span>
///   <span hidden>hidden from all users,</span>
///   <span>visible to all users</span>
/// </button>
/// <a href="#" aria-labelledby="l1 l2 l3">
///   <span id="l1"><span>visible to all users,</span><span aria-hidden="true">hidden,</span></span>
///   <span aria-hidden="true" id="l2">hidden but referenced,</span>
///   <span hidden id="l3">hidden from all users but referenced</span>
/// </a>
/// ```
#[test]
fn wpt_hidden_not_referenced_includes_referenced_hidden_subtrees() {
    let tree = tree_of(vec![
        element(1, None, "button", &[("aria-labelledby", "b2")]),
        element(2, Some(1), "span", &[("aria-hidden", "true"), ("id", "b2")]),
        text(3, 2, "hidden but referenced,"),
        element(4, Some(1), "span", &[("hidden", "")]),
        text(5, 4, "hidden from all users,"),
        element(6, Some(1), "span", &[]),
        text(7, 6, "visible to all users"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("hidden but referenced,"));

    let tree = tree_of(vec![
        element(
            1,
            None,
            "a",
            &[("href", "#"), ("aria-labelledby", "l1 l2 l3")],
        ),
        element(2, Some(1), "span", &[("id", "l1")]),
        element(3, Some(2), "span", &[]),
        text(4, 3, "visible to all users,"),
        element(5, Some(2), "span", &[("aria-hidden", "true")]),
        text(6, 5, "hidden,"),
        element(7, Some(1), "span", &[("aria-hidden", "true"), ("id", "l2")]),
        text(8, 7, "hidden but referenced,"),
        element(9, Some(1), "span", &[("hidden", ""), ("id", "l3")]),
        text(10, 9, "hidden from all users but referenced"),
    ]);
    assert_eq!(
        name_of(&tree, 1).as_deref(),
        Some("visible to all users, hidden but referenced, hidden from all users but referenced")
    );
}

/// `accname/name/comp_hidden_not_referenced.html`, testnames "Input that is
/// aria-labelledby hidden label", "Table that is aria-labelledby hidden
/// caption", and "Fieldset that is aria-labelledby hidden legend".
///
/// ```html
/// <label id="hidden-label" for="input-01" hidden>Hidden label</label>
/// <input id="input-01" aria-labelledby="hidden-label">
/// <table aria-labelledby="hidden-caption"><caption id="hidden-caption" hidden>Hidden caption</caption></table>
/// <fieldset aria-labelledby="hidden-legend"><legend id="hidden-legend" hidden>Hidden legend</legend></fieldset>
/// ```
#[test]
fn wpt_hidden_not_referenced_host_language_targets() {
    let tree = tree_of(vec![
        element(
            1,
            None,
            "label",
            &[("id", "hidden-label"), ("for", "input-01"), ("hidden", "")],
        ),
        text(2, 1, "Hidden label"),
        element(
            3,
            None,
            "input",
            &[("id", "input-01"), ("aria-labelledby", "hidden-label")],
        ),
    ]);
    assert_eq!(role_of(&tree, 3), Some(Role::Textbox));
    assert_eq!(name_of(&tree, 3).as_deref(), Some("Hidden label"));

    let tree = tree_of(vec![
        element(1, None, "table", &[("aria-labelledby", "hidden-caption")]),
        element(
            2,
            Some(1),
            "caption",
            &[("id", "hidden-caption"), ("hidden", "")],
        ),
        text(3, 2, "Hidden caption"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Table));
    assert_eq!(name_of(&tree, 1).as_deref(), Some("Hidden caption"));

    let tree = tree_of(vec![
        element(1, None, "fieldset", &[("aria-labelledby", "hidden-legend")]),
        element(
            2,
            Some(1),
            "legend",
            &[("id", "hidden-legend"), ("hidden", "")],
        ),
        text(3, 2, "Hidden legend"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Group));
    assert_eq!(name_of(&tree, 1).as_deref(), Some("Hidden legend"));
}

/// `accname/name/comp_labelledby.html`, testname "nav with verified spaces
/// appended between each of IDREFS".
///
/// ```html
/// <nav aria-labelledby="s1 s2 s3 s4">
///   <span id="s1">verify</span><span id="s2">spaces</span><span>FAIL IF INCLUDED</span>
///   <span id="s3">between</span><span id="s4">foreach</span>
/// </nav>
/// ```
#[test]
fn wpt_labelledby_joins_idrefs_with_single_spaces() {
    let tree = tree_of(vec![
        element(1, None, "nav", &[("aria-labelledby", "s1 s2 s3 s4")]),
        element(2, Some(1), "span", &[("id", "s1")]),
        text(3, 2, "verify"),
        element(4, Some(1), "span", &[("id", "s2")]),
        text(5, 4, "spaces"),
        element(6, Some(1), "span", &[]),
        text(7, 6, "FAIL IF INCLUDED"),
        element(8, Some(1), "span", &[("id", "s3")]),
        text(9, 8, "between"),
        element(10, Some(1), "span", &[("id", "s4")]),
        text(11, 10, "foreach"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Navigation));
    assert_eq!(
        name_of(&tree, 1).as_deref(),
        Some("verify spaces between foreach")
    );
}

/// `accname/name/comp_labelledby.html`, testname "div group explicitly
/// labelledby self and heading".
///
/// ```html
/// <div role="group" aria-label="self label" id="g2" aria-labelledby="g2 h2">
///   <h2 id="h2">+ first heading</h2>
///   <p>text inside div group</p>
/// </div>
/// ```
#[test]
fn wpt_labelledby_self_reference_uses_aria_label() {
    let tree = tree_of(vec![
        element(
            1,
            None,
            "div",
            &[
                ("role", "group"),
                ("aria-label", "self label"),
                ("id", "g2"),
                ("aria-labelledby", "g2 h2"),
            ],
        ),
        element(2, Some(1), "h2", &[("id", "h2")]),
        text(3, 2, "+ first heading"),
        element(4, Some(1), "p", &[]),
        text(5, 4, "text inside div group"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Group));
    assert_eq!(
        name_of(&tree, 1).as_deref(),
        Some("self label + first heading")
    );
}

/// `accname/name/comp_labelledby_hidden_nodes.html`, testnames "button with
/// aria-labelledby using aria-hidden span (with nested spans, depth 2)" and
/// "button with aria-labelledby using span without aria-hidden (with nested
/// aria-hidden spans, depth 2)".
///
/// ```html
/// <button aria-labelledby="d21">x</button>
/// <span id="d21" aria-hidden="true">foo<span id="d22">bar<span id="d23">baz</span></span></span>
/// <button aria-labelledby="d31">x</button>
/// <span id="d31">foo<span id="d32" aria-hidden="true">bar<span id="d33">baz</span></span></span>
/// ```
#[test]
fn wpt_labelledby_hidden_nodes_include_the_referenced_subtree() {
    let tree = tree_of(vec![
        element(1, None, "button", &[("aria-labelledby", "d21")]),
        element(2, None, "span", &[("id", "d21"), ("aria-hidden", "true")]),
        text(3, 2, "\n        foo\n        "),
        element(4, Some(2), "span", &[("id", "d22")]),
        text(5, 4, "\n            bar\n            "),
        element(6, Some(4), "span", &[("id", "d23")]),
        text(7, 6, "baz"),
        text(8, 2, "\n    "),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("foo bar baz"));

    let tree = tree_of(vec![
        element(1, None, "button", &[("aria-labelledby", "d31")]),
        element(2, None, "span", &[("id", "d31")]),
        text(3, 2, "\n        foo\n        "),
        element(
            4,
            Some(2),
            "span",
            &[("id", "d32"), ("aria-hidden", "true")],
        ),
        text(5, 4, "\n            bar\n            "),
        element(6, Some(4), "span", &[("id", "d33")]),
        text(7, 6, "baz"),
        text(8, 4, "\n        "),
        text(9, 2, "\n    "),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("foo"));
}

/// `accname/name/comp_embedded_control.html`, testnames "button
/// aria-labelledby referencing checkbox labelled via label element", "button
/// aria-labelledby referencing checkbox labelled via aria-label", and "button
/// aria-labelledby referencing radio button labelled via label element".
///
/// ```html
/// <button aria-labelledby="checkbox-with-label">Toggle</button>
/// <input type="checkbox" id="checkbox-with-label" value="checkbox-value">
/// <label for="checkbox-with-label">Checkbox Label Text</label>
/// ```
#[test]
fn wpt_embedded_control_referenced_controls_use_their_name() {
    let tree = tree_of(vec![
        element(
            1,
            None,
            "button",
            &[("aria-labelledby", "checkbox-with-label")],
        ),
        text(2, 1, "Toggle"),
        element(
            3,
            None,
            "input",
            &[
                ("type", "checkbox"),
                ("id", "checkbox-with-label"),
                ("value", "checkbox-value"),
            ],
        ),
        element(4, None, "label", &[("for", "checkbox-with-label")]),
        text(5, 4, "Checkbox Label Text"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("Checkbox Label Text"));

    let tree = tree_of(vec![
        element(
            1,
            None,
            "button",
            &[("aria-labelledby", "checkbox-with-arialabel")],
        ),
        text(2, 1, "Toggle"),
        element(
            3,
            None,
            "input",
            &[
                ("type", "checkbox"),
                ("id", "checkbox-with-arialabel"),
                ("value", "checkbox-value"),
                ("aria-label", "Checkbox ARIA Label"),
            ],
        ),
        element(4, None, "label", &[("for", "checkbox-with-arialabel")]),
        text(5, 4, "Label for checkbox with aria-label"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("Checkbox ARIA Label"));

    let tree = tree_of(vec![
        element(
            1,
            None,
            "button",
            &[("aria-labelledby", "radio-with-label")],
        ),
        text(2, 1, "Toggle"),
        element(
            3,
            None,
            "input",
            &[
                ("type", "radio"),
                ("id", "radio-with-label"),
                ("value", "radio-value"),
            ],
        ),
        element(4, None, "label", &[("for", "radio-with-label")]),
        text(5, 4, "Radio Label Text"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("Radio Label Text"));
}

/// `accname/name/comp_tooltip.html` cases where `title` supplies the name.
///
/// ```html
/// <a href="#" title="title"><img alt=""></a>       <!-- title -->
/// <div title="title" role="group">contents</div>  <!-- title -->
/// <button title="title">contents</button>         <!-- contents -->
/// <input type="checkbox" title="title">           <!-- title -->
/// <img title="title">                             <!-- title -->
/// <img title="title" alt="alt">                   <!-- alt -->
/// ```
#[test]
fn wpt_tooltip_supplies_the_name_only_when_no_higher_source_does() {
    let tree = tree_of(vec![
        element(1, None, "a", &[("href", "#"), ("title", "title")]),
        element(2, Some(1), "img", &[("alt", "")]),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("title"));

    let tree = tree_of(vec![
        element(1, None, "div", &[("role", "group"), ("title", "title")]),
        text(2, 1, "contents"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("title"));

    let tree = tree_of(vec![
        element(1, None, "button", &[("title", "title")]),
        text(2, 1, "contents"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("contents"));

    let tree = tree_of(vec![element(
        1,
        None,
        "input",
        &[("type", "checkbox"), ("title", "title")],
    )]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("title"));

    let tree = tree_of(vec![element(1, None, "img", &[("title", "title")])]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("title"));

    let tree = tree_of(vec![element(
        1,
        None,
        "img",
        &[("title", "title"), ("alt", "alt")],
    )]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("alt"));
}

/// `accname/name/comp_text_node.html`, testnames "button with text/element/
/// text nodes, no space", "link with text node, with tab char", "button with
/// text node, with non-breaking space", "button with text node, with deeply
/// nested space", and "heading with text node, with single line break".
#[test]
fn wpt_text_node_boundaries_are_preserved_or_collapsed() {
    let tree = tree_of(vec![
        element(1, None, "button", &[]),
        text(2, 1, "button"),
        element(3, Some(1), "span", &[]),
        text(4, 1, "label"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("buttonlabel"));

    let tree = tree_of(vec![
        element(1, None, "a", &[("href", "#")]),
        text(2, 1, "link\tlabel"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("link label"));

    let tree = tree_of(vec![
        element(1, None, "button", &[]),
        text(2, 1, "button\u{a0}label"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("button\u{a0}label"));

    let tree = tree_of(vec![
        element(1, None, "button", &[]),
        text(2, 1, "button"),
        element(3, Some(1), "span", &[]),
        element(4, Some(3), "span", &[]),
        element(5, Some(4), "span", &[]),
        text(6, 5, " "),
        text(7, 1, "label"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("button label"));

    let tree = tree_of(vec![
        element(1, None, "h3", &[]),
        text(2, 1, "heading\nlabel"),
    ]);
    assert_eq!(name_of(&tree, 1).as_deref(), Some("heading label"));
}

/// `accname/name/comp_name_from_content.html`, testname "heading name from
/// content for each child including two nested links using aria-labelledby
/// with nested image" (plus the nested link's own testname "link name from
/// content for each child including nested image (referenced elsewhere via
/// labelledby)").
///
/// The heading's label recursion consults the image once, through the first
/// link's `aria-labelledby`; content descent in the second link must not
/// consult it again (`AccName` §4.3.2 step 2.6 note). Computed standalone,
/// the second link still includes the image.
///
/// ```html
/// <h3 data-expectedlabel="image link2 link3">
///   <a href="#" aria-labelledby="nested_image_label2">link1</a>
///   <a href="#" data-expectedlabel="link2 image link3">
///     link2 <img id="nested_image_label2" alt="image"> link3
///   </a>
/// </h3>
/// ```
#[test]
fn wpt_name_from_content_consults_each_node_once() {
    let tree = tree_of(vec![
        element(1, None, "h3", &[]),
        text(2, 1, " "),
        element(
            3,
            Some(1),
            "a",
            &[("href", "#"), ("aria-labelledby", "nested_image_label2")],
        ),
        text(4, 3, "link1"),
        text(5, 1, " "),
        element(6, Some(1), "a", &[("href", "#")]),
        text(7, 6, "link2 "),
        element(
            8,
            Some(6),
            "img",
            &[("id", "nested_image_label2"), ("alt", "image")],
        ),
        text(9, 6, " link3"),
    ]);
    assert_eq!(role_of(&tree, 1), Some(Role::Heading { level: 3 }));
    assert_eq!(name_of(&tree, 1).as_deref(), Some("image link2 link3"));
    assert_eq!(name_of(&tree, 6).as_deref(), Some("link2 image link3"));
}
