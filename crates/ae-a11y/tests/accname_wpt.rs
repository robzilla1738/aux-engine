//! Ported `web-platform-tests/accname/name` cases.
//!
//! Each test restates the WPT markup (attributes, element nesting, text nodes)
//! and the `data-expectedlabel` value from the pinned WPT revision
//! `e537cb40fa870f31d68471d5ba37d72342a5acb2` (`corpus-pins.toml`
//! `[corpus.wpt]`, BSD-3-Clause). The snapshot model carries no style, shadow
//! tree, or generated content, so only cases decided by markup, `aria-*`
//! attributes, the `hidden` attribute, and text-node boundaries are ported;
//! cases that depend on `display`/`visibility`, `::before`/`::after`,
//! `::marker`, counters, `content-visibility`, `text-transform`, or
//! `shadowdom/` are out of scope.
//!
//! The `CorpusRow` tables below restate larger slices of `comp_label.html`,
//! `comp_embedded_control.html`, `comp_labeledby_non_standard.html`, and
//! `comp_tooltip.html` for the roles this crate maps. Each row carries the
//! fragments its name computation needs (the labelled control, its `label`
//! elements, `aria-labelledby` targets, and host-language containers) and is
//! built through a small test-local HTML reader, so a row exercises the same
//! markup tree the pinned file declares.
//!
//! Spec: `AccName` 1.2 §4.3 (`w3c.github.io/accname/`), HTML-AAM §4.1.

use ae_a11y::{AccessibleNode, Attribute, Role, Snapshot, SnapshotNode, accessibility_tree};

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
            .map(|(name, value)| Attribute {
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

/// One restated row of the pinned WPT corpus.
struct CorpusRow {
    /// `data-testname` from the pinned file.
    testname: &'static str,
    /// `data-expectedlabel` from the pinned file, with character references
    /// decoded.
    expected: &'static str,
    /// Self-contained markup: the row's target element plus the fragments its
    /// name computation consults.
    markup: &'static str,
}

/// Test-local HTML reader that builds the snapshot tree for [`CorpusRow`].
///
/// The tables are static, well-formed fragments: elements with quoted or
/// unquoted attributes, character data, comments, and HTML void elements. The
/// reader keeps source order and the literal nesting, so the snapshot sees the
/// tree the WPT markup declares. It is scaffolding for these fixed inputs, not
/// a production HTML parser.
struct Markup {
    nodes: Vec<SnapshotNode>,
    open: Vec<u32>,
    next: u32,
}

/// HTML void elements (WHATWG HTML §13.1.2).
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

impl Markup {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            open: Vec::new(),
            next: 1,
        }
    }

    fn element(&mut self, tag: &str, attributes: Vec<Attribute>) {
        let id = self.next;
        self.next += 1;
        self.nodes.push(SnapshotNode {
            id,
            parent: self.open.last().copied(),
            local_name: tag.to_owned(),
            attributes,
            text: String::new(),
        });
        if !VOID_ELEMENTS
            .iter()
            .any(|void| void.eq_ignore_ascii_case(tag))
        {
            self.open.push(id);
        }
    }

    fn close(&mut self, tag: &str) {
        for index in (0..self.open.len()).rev() {
            let matches = self.nodes.iter().any(|node| {
                node.id == self.open[index] && node.local_name.eq_ignore_ascii_case(tag)
            });
            if matches {
                self.open.truncate(index);
                return;
            }
        }
    }

    fn text(&mut self, value: &str) {
        // Character data outside any element carries no name source.
        let Some(parent) = self.open.last().copied() else {
            return;
        };
        let id = self.next;
        self.next += 1;
        self.nodes.push(SnapshotNode {
            id,
            parent: Some(parent),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: value.to_owned(),
        });
    }
}

/// Decode the character references the corpus uses (`&nbsp;`, `&amp;`, and
/// numeric forms). Unknown references stay literal, as HTML requires.
fn decode_references(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(position) = rest.find('&') {
        out.push_str(&rest[..position]);
        rest = &rest[position..];
        let Some(end) = rest.find(';').filter(|end| *end <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => name.strip_prefix('#').and_then(|digits| {
                if let Some(hex) = digits
                    .strip_prefix('x')
                    .or_else(|| digits.strip_prefix('X'))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else {
                    digits.parse::<u32>().ok().and_then(char::from_u32)
                }
            }),
        };
        if let Some(character) = decoded {
            out.push(character);
            rest = &rest[end + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn parse_markup(html: &str) -> Vec<SnapshotNode> {
    let mut dom = Markup::new();
    let mut rest = html;
    loop {
        let Some(start) = rest.find('<') else {
            dom.text(&decode_references(rest));
            break;
        };
        dom.text(&decode_references(&rest[..start]));
        rest = &rest[start..];
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                break;
            };
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            let Some(end) = rest.find('>') else {
                break;
            };
            rest = &rest[end + 1..];
            continue;
        }
        if let Some(raw) = rest.strip_prefix("</") {
            let Some(end) = raw.find('>') else {
                break;
            };
            let tag = raw[..end].trim().to_ascii_lowercase();
            dom.close(&tag);
            rest = &raw[end + 1..];
            continue;
        }
        let name_end = rest[1..]
            .find(|character: char| {
                character.is_whitespace() || character == '>' || character == '/'
            })
            .map_or(rest.len(), |offset| offset + 1);
        if name_end <= 1 || name_end >= rest.len() {
            dom.text("<");
            rest = &rest[1..];
            continue;
        }
        let tag = rest[1..name_end].to_ascii_lowercase();
        let (attributes, cursor) = read_attributes(rest, name_end);
        dom.element(&tag, attributes);
        rest = &rest[cursor.min(rest.len())..];
    }
    dom.nodes
}

/// Read the attribute list of the start tag at `rest\[..\]`, returning the
/// attributes and the index just past the closing `>`.
fn read_attributes(rest: &str, mut cursor: usize) -> (Vec<Attribute>, usize) {
    let mut attributes = Vec::new();
    let bytes = rest.as_bytes();
    loop {
        while cursor < rest.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= rest.len() {
            break;
        }
        if bytes[cursor] == b'>' {
            cursor += 1;
            break;
        }
        if bytes[cursor] == b'/' {
            cursor += 1;
            if cursor < rest.len() && bytes[cursor] == b'>' {
                cursor += 1;
                break;
            }
            continue;
        }
        let name_start = cursor;
        while cursor < rest.len()
            && !bytes[cursor].is_ascii_whitespace()
            && !matches!(bytes[cursor], b'=' | b'>' | b'/')
        {
            cursor += 1;
        }
        let name = rest[name_start..cursor].to_ascii_lowercase();
        while cursor < rest.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let mut value = String::new();
        if cursor < rest.len() && bytes[cursor] == b'=' {
            cursor += 1;
            while cursor < rest.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < rest.len() && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
                let quote = bytes[cursor];
                cursor += 1;
                let value_start = cursor;
                while cursor < rest.len() && bytes[cursor] != quote {
                    cursor += 1;
                }
                value = decode_references(&rest[value_start..cursor]);
                if cursor < rest.len() {
                    cursor += 1;
                }
            } else {
                let value_start = cursor;
                while cursor < rest.len()
                    && !bytes[cursor].is_ascii_whitespace()
                    && bytes[cursor] != b'>'
                {
                    cursor += 1;
                }
                value = decode_references(&rest[value_start..cursor]);
            }
        }
        attributes.push(Attribute { name, value });
    }
    (attributes, cursor)
}

/// Accessible name of the element whose `data-testname` matches, or of the
/// first element carrying `data-expectedlabel`, exactly as
/// `AriaUtils.verifyLabelsBySelector` reads it.
fn corpus_name(row: &CorpusRow) -> String {
    name_of_markup(row.markup, Some(row.testname))
}

fn name_of_markup(markup: &str, testname: Option<&str>) -> String {
    let nodes = parse_markup(markup);
    let matched = testname.and_then(|testname| {
        nodes.iter().find(|node| {
            node.attributes.iter().any(|attribute| {
                attribute.name.eq_ignore_ascii_case("data-testname") && attribute.value == testname
            })
        })
    });
    let target = matched
        .or_else(|| {
            nodes.iter().find(|node| {
                node.attributes
                    .iter()
                    .any(|attribute| attribute.name.eq_ignore_ascii_case("data-expectedlabel"))
            })
        })
        .map(|node| node.id);
    let Some(target) = target else {
        return String::new();
    };
    let Ok(snapshot) = Snapshot::new(nodes) else {
        return String::new();
    };
    let tree = accessibility_tree(&snapshot);
    name_of(&tree, target).unwrap_or_default()
}

fn check_corpus(rows: &[CorpusRow]) {
    for row in rows {
        assert_eq!(corpus_name(row), row.expected, "testname: {}", row.testname);
    }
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

// --- Pinned corpus tables -------------------------------------------------
//
// Each table restates rows from the pinned file named above it. Only rows whose
// target role this crate maps, and whose name is decided by markup rather than
// style or generated content, are included; the remaining rows are listed in
// the lane report as unsupported.

/// `accname/name/comp_embedded_control.html` rows ported to the snapshot model.
/// `accname/name/comp_embedded_control.html` rows ported to the snapshot model.
const EMBEDDED_CONTROL_ROWS: &[CorpusRow] = &[
    CorpusRow {
        testname: r"checkbox label with embedded textfield",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded textfield" class="ex">
  Flash the screen
  <input value="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded textfield inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded textfield inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded textfield" class="ex">
  Flash the screen
  <input value="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded textfield inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded select:not([size])",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded select:not([size])" class="ex">
  Flash the screen
  <select aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded select:not([size]) inside checkbox label" class="ex">
    <option value="1">1</option>
    <option value="2">2</option>
    <option value="3" selected="">3</option>
    <option value="4">4</option>
    <option value="5">5</option>
  </select>
  times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded select:not([size]) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded select:not([size])" class="ex">
  Flash the screen
  <select aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded select:not([size]) inside checkbox label" class="ex">
    <option value="1">1</option>
    <option value="2">2</option>
    <option value="3" selected="">3</option>
    <option value="4">4</option>
    <option value="5">5</option>
  </select>
  times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded select[size]",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded select[size]" class="ex">
  Flash the screen
  <select size="5" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded select[size] inside checkbox label" class="ex">
    <option value="1">1</option>
    <option value="2">2</option>
    <option value="3" selected="">3</option>
    <option value="4">4</option>
    <option value="5">5</option>
  </select>
  times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded select[size] inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded select[size]" class="ex">
  Flash the screen
  <select size="5" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded select[size] inside checkbox label" class="ex">
    <option value="1">1</option>
    <option value="2">2</option>
    <option value="3" selected="">3</option>
    <option value="4">4</option>
    <option value="5">5</option>
  </select>
  times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded combobox (input[type=text])",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (input[type=text])" class="ex">
  Flash the screen
  <input role="combobox" value="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (input[type=text]) inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded combobox (input[type=text]) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (input[type=text])" class="ex">
  Flash the screen
  <input role="combobox" value="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (input[type=text]) inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded combobox (span)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (span)" class="ex">
  Flash the screen
  <span role="combobox" tabindex="0" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (span) inside checkbox label" class="ex">3</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded combobox (span) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (span)" class="ex">
  Flash the screen
  <span role="combobox" tabindex="0" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (span) inside checkbox label" class="ex">3</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded combobox (div)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (div)" class="ex">
  Flash the screen
  <div style="display: inline-block;" role="combobox" tabindex="0" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (div) inside checkbox label" class="ex">3</div> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded combobox (div) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded combobox (div)" class="ex">
  Flash the screen
  <div style="display: inline-block;" role="combobox" tabindex="0" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded combobox (div) inside checkbox label" class="ex">3</div> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded listbox>option[aria-selected=true]",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded listbox&gt;option[aria-selected=true]" class="ex">
  Flash the screen
  <ul role="listbox" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded listbox&gt;option[aria-selected=true] inside checkbox label" class="ex" style="padding:0; list-style:none; border: solid 1px gray; width: 15em; display: inline-block;">
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">1</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">2</li>
    <li role="option" tabindex="0" aria-selected="true" style="padding:0.2em 0.8em; list-style:none; color: white; background-color: #555;">3</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">4</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">5</li>
  </ul> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded listbox>option[aria-selected=true] inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded listbox&gt;option[aria-selected=true]" class="ex">
  Flash the screen
  <ul role="listbox" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded listbox&gt;option[aria-selected=true] inside checkbox label" class="ex" style="padding:0; list-style:none; border: solid 1px gray; width: 15em; display: inline-block;">
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">1</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">2</li>
    <li role="option" tabindex="0" aria-selected="true" style="padding:0.2em 0.8em; list-style:none; color: white; background-color: #555;">3</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">4</li>
    <li role="option" tabindex="-1" style="padding:0.2em 0.8em; list-style:none;">5</li>
  </ul> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded input[type=range]",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded input[type=range]" class="ex">
  Flash the screen
  <input type="range" min="1" max="5" value="3" step="1" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded input[type=range] inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded input[type=range] inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded input[type=range]" class="ex">
  Flash the screen
  <input type="range" min="1" max="5" value="3" step="1" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded input[type=range] inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded input[type=number]",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded input[type=number]" class="ex">
  Flash the screen
  <input type="number" min="1" max="5" value="3" step="1" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded input[type=number] inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded input[type=number] inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded input[type=number]" class="ex">
  Flash the screen
  <input type="number" min="1" max="5" value="3" step="1" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded input[type=number] inside checkbox label" class="ex"> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded ARIA slider (aria-valuenow)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA slider (aria-valuenow)" class="ex">
  Flash the screen
  <span tabindex="0" role="slider" aria-valuemin="1" aria-valuemax="5" aria-valuenow="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA slider (aria-valuenow) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded ARIA slider (aria-valuenow) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA slider (aria-valuenow)" class="ex">
  Flash the screen
  <span tabindex="0" role="slider" aria-valuemin="1" aria-valuemax="5" aria-valuenow="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA slider (aria-valuenow) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded ARIA slider (aria-valuetext)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA slider (aria-valuetext)" class="ex">
  Flash the screen
  <span tabindex="0" role="slider" aria-valuemin="1.0" aria-valuemax="5.0" aria-valuenow="3.0" aria-valuetext="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA slider (aria-valuetext) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded ARIA slider (aria-valuetext) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA slider (aria-valuetext)" class="ex">
  Flash the screen
  <span tabindex="0" role="slider" aria-valuemin="1.0" aria-valuemax="5.0" aria-valuenow="3.0" aria-valuetext="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA slider (aria-valuetext) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded ARIA spinbutton (aria-valuenow)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA spinbutton (aria-valuenow)" class="ex">
  Flash the screen
  <span tabindex="0" role="spinbutton" aria-valuemin="1" aria-valuemax="5" aria-valuenow="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA spinbutton (aria-valuenow) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded ARIA spinbutton (aria-valuenow) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA spinbutton (aria-valuenow)" class="ex">
  Flash the screen
  <span tabindex="0" role="spinbutton" aria-valuemin="1" aria-valuemax="5" aria-valuenow="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA spinbutton (aria-valuenow) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"checkbox label with embedded ARIA spinbutton (aria-valuetext)",
        expected: r"Flash the screen 3 times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA spinbutton (aria-valuetext)" class="ex">
  Flash the screen
  <span tabindex="0" role="spinbutton" aria-valuemin="1.0" aria-valuemax="5.0" aria-valuenow="3.0" aria-valuetext="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA spinbutton (aria-valuetext) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"label of embedded ARIA spinbutton (aria-valuetext) inside checkbox label",
        expected: r"number of times",
        markup: r#"<label>
  <input type="checkbox" data-expectedlabel="Flash the screen 3 times" data-testname="checkbox label with embedded ARIA spinbutton (aria-valuetext)" class="ex">
  Flash the screen
  <span tabindex="0" role="spinbutton" aria-valuemin="1.0" aria-valuemax="5.0" aria-valuenow="3.0" aria-valuetext="3" aria-label="number of times" data-expectedlabel="number of times" data-testname="label of embedded ARIA spinbutton (aria-valuetext) inside checkbox label" class="ex">3.0</span> times
</label>"#,
    },
    CorpusRow {
        testname: r"button aria-labelledby referencing checkbox labelled via label element",
        expected: r"Checkbox Label Text",
        markup: r#"<button aria-labelledby="checkbox-with-label" data-expectedlabel="Checkbox Label Text" data-testname="button aria-labelledby referencing checkbox labelled via label element" class="ex">Toggle</button><input type="checkbox" id="checkbox-with-label" value="checkbox-value"><label for="checkbox-with-label">Checkbox Label Text</label>"#,
    },
    CorpusRow {
        testname: r"button aria-labelledby referencing checkbox labelled via aria-label",
        expected: r"Checkbox ARIA Label",
        markup: r#"<button aria-labelledby="checkbox-with-arialabel" data-expectedlabel="Checkbox ARIA Label" data-testname="button aria-labelledby referencing checkbox labelled via aria-label" class="ex">Toggle</button><input type="checkbox" id="checkbox-with-arialabel" value="checkbox-value" aria-label="Checkbox ARIA Label"><label for="checkbox-with-arialabel">Label for checkbox with aria-label</label>"#,
    },
    CorpusRow {
        testname: r"button aria-labelledby referencing radio button labelled via label element",
        expected: r"Radio Label Text",
        markup: r#"<button aria-labelledby="radio-with-label" data-expectedlabel="Radio Label Text" data-testname="button aria-labelledby referencing radio button labelled via label element" class="ex">Toggle</button><input type="radio" id="radio-with-label" name="radios" value="radio-value"><label for="radio-with-label">Radio Label Text</label>"#,
    },
];

/// `accname/name/comp_label.html` rows ported to the snapshot model.
const LABEL_ROWS: &[CorpusRow] = &[
    CorpusRow {
        testname: r"label valid on div with article role",
        expected: r"label",
        markup: r#"<div role="article" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with article role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with banner role",
        expected: r"label",
        markup: r#"<div role="banner" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with banner role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with button role",
        expected: r"label",
        markup: r#"<div role="button" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with button role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with cell role",
        expected: r"label",
        markup: r#"<div role="cell" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with cell role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with checkbox role",
        expected: r"label",
        markup: r#"<div role="checkbox" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with checkbox role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with columnheader role",
        expected: r"label",
        markup: r#"<div role="columnheader" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with columnheader role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with combobox role",
        expected: r"label",
        markup: r#"<div role="combobox" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with combobox role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with complementary role",
        expected: r"label",
        markup: r#"<div role="complementary" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with complementary role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with contentinfo role",
        expected: r"label",
        markup: r#"<div role="contentinfo" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with contentinfo role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with dialog role",
        expected: r"label",
        markup: r#"<div role="dialog" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with dialog role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with figure role",
        expected: r"label",
        markup: r#"<div role="figure" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with figure role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with form role",
        expected: r"label",
        markup: r#"<div role="form" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with form role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with grid role",
        expected: r"label",
        markup: r#"<div role="grid" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with grid role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with gridcell role",
        expected: r"label",
        markup: r#"<div role="gridcell" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with gridcell role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with group role",
        expected: r"label",
        markup: r#"<div role="group" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with group role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with heading role",
        expected: r"label",
        markup: r#"<div role="heading" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with heading role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with img role",
        expected: r"label",
        markup: r#"<div role="img" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with img role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with link role",
        expected: r"label",
        markup: r#"<div role="link" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with link role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with list role",
        expected: r"label",
        markup: r#"<div role="list" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with list role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with listbox role",
        expected: r"label",
        markup: r#"<div role="listbox" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with listbox role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with listitem role",
        expected: r"label",
        markup: r#"<div role="listitem" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with listitem role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with main role",
        expected: r"label",
        markup: r#"<div role="main" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with main role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with meter role",
        expected: r"label",
        markup: r#"<div role="meter" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with meter role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with navigation role",
        expected: r"label",
        markup: r#"<div role="navigation" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with navigation role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with option role",
        expected: r"label",
        markup: r#"<div role="option" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with option role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with progressbar role",
        expected: r"label",
        markup: r#"<div role="progressbar" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with progressbar role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with radio role",
        expected: r"label",
        markup: r#"<div role="radio" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with radio role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with region role",
        expected: r"label",
        markup: r#"<div role="region" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with region role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with row role",
        expected: r"label",
        markup: r#"<div role="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with row role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with rowgroup role",
        expected: r"label",
        markup: r#"<div role="rowgroup" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with rowgroup role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with rowheader role",
        expected: r"label",
        markup: r#"<div role="rowheader" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with rowheader role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with search role",
        expected: r"label",
        markup: r#"<div role="search" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with search role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with searchbox role",
        expected: r"label",
        markup: r#"<div role="searchbox" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with searchbox role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with separator role",
        expected: r"label",
        markup: r#"<div role="separator" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with separator role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with slider role",
        expected: r"label",
        markup: r#"<div role="slider" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with slider role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with spinbutton role",
        expected: r"label",
        markup: r#"<div role="spinbutton" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with spinbutton role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with status role",
        expected: r"label",
        markup: r#"<div role="status" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with status role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with table role",
        expected: r"label",
        markup: r#"<div role="table" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with table role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with textbox role",
        expected: r"label",
        markup: r#"<div role="textbox" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with textbox role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on div with treegrid role",
        expected: r"label",
        markup: r#"<div role="treegrid" aria-label="label" data-expectedlabel="label" data-testname="label valid on div with treegrid role" class="ex">x</div>"#,
    },
    CorpusRow {
        testname: r"label valid on link element",
        expected: r"label",
        markup: r#"<a href="" aria-label="label" data-expectedlabel="label" data-testname="label valid on link element" class="ex">x</a>"#,
    },
    CorpusRow {
        testname: r"label valid on article element",
        expected: r"label",
        markup: r#"<article aria-label="label" data-expectedlabel="label" data-testname="label valid on article element" class="ex">x</article>"#,
    },
    CorpusRow {
        testname: r"label valid on aside element",
        expected: r"label",
        markup: r#"<aside aria-label="label" data-expectedlabel="label" data-testname="label valid on aside element" class="ex">x</aside>"#,
    },
    CorpusRow {
        testname: r"label valid on button element",
        expected: r"label",
        markup: r#"<button aria-label="label" data-expectedlabel="label" data-testname="label valid on button element" class="ex">x</button>"#,
    },
    CorpusRow {
        testname: r"label valid on dl element",
        expected: r"label",
        markup: r#"<dl aria-label="label" data-expectedlabel="label" data-testname="label valid on dl element" class="ex">
  
  
  
  
  <dt>x</dt>
  <dd>x</dd>
</dl>"#,
    },
    CorpusRow {
        testname: r"label valid on footer element",
        expected: r"label",
        markup: r#"<footer aria-label="label" data-expectedlabel="label" data-testname="label valid on footer element" class="ex">x</footer>"#,
    },
    CorpusRow {
        testname: r"label valid on fieldset element",
        expected: r"label",
        markup: r#"<fieldset aria-label="label" data-expectedlabel="label" data-testname="label valid on fieldset element" class="ex">x</fieldset>"#,
    },
    CorpusRow {
        testname: r"label valid on figure element",
        expected: r"label",
        markup: r#"<figure aria-label="label" data-expectedlabel="label" data-testname="label valid on figure element" class="ex">x</figure>"#,
    },
    CorpusRow {
        testname: r"label valid on form element",
        expected: r"label",
        markup: r#"<form action="" aria-label="label" data-expectedlabel="label" data-testname="label valid on form element" class="ex">x</form>"#,
    },
    CorpusRow {
        testname: r"label valid on header element",
        expected: r"label",
        markup: r#"<header aria-label="label" data-expectedlabel="label" data-testname="label valid on header element" class="ex">x</header>"#,
    },
    CorpusRow {
        testname: r"label valid on h1 element",
        expected: r"label",
        markup: r#"<h1 aria-label="label" data-expectedlabel="label" data-testname="label valid on h1 element" class="ex">x</h1>"#,
    },
    CorpusRow {
        testname: r"label valid on h2 element",
        expected: r"label",
        markup: r#"<h2 aria-label="label" data-expectedlabel="label" data-testname="label valid on h2 element" class="ex">x</h2>"#,
    },
    CorpusRow {
        testname: r"label valid on h3 element",
        expected: r"label",
        markup: r#"<h3 aria-label="label" data-expectedlabel="label" data-testname="label valid on h3 element" class="ex">x</h3>"#,
    },
    CorpusRow {
        testname: r"label valid on h4 element",
        expected: r"label",
        markup: r#"<h4 aria-label="label" data-expectedlabel="label" data-testname="label valid on h4 element" class="ex">x</h4>"#,
    },
    CorpusRow {
        testname: r"label valid on h5 element",
        expected: r"label",
        markup: r#"<h5 aria-label="label" data-expectedlabel="label" data-testname="label valid on h5 element" class="ex">x</h5>"#,
    },
    CorpusRow {
        testname: r"label valid on h6 element",
        expected: r"label",
        markup: r#"<h6 aria-label="label" data-expectedlabel="label" data-testname="label valid on h6 element" class="ex">x</h6>"#,
    },
    CorpusRow {
        testname: r"label valid on hr element",
        expected: r"label",
        markup: r#"<hr aria-label="label" data-expectedlabel="label" data-testname="label valid on hr element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on img element",
        expected: r"label",
        markup: r#"<img alt="" aria-label="label" data-expectedlabel="label" data-testname="label valid on img element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on input type checkbox element",
        expected: r"label",
        markup: r#"<input type="checkbox" aria-label="label" data-expectedlabel="label" data-testname="label valid on input type checkbox element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on input type radio element",
        expected: r"label",
        markup: r#"<input type="radio" aria-label="label" data-expectedlabel="label" data-testname="label valid on input type radio element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on input type search element",
        expected: r"label",
        markup: r#"<input type="search" aria-label="label" data-expectedlabel="label" data-testname="label valid on input type search element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on input type text element",
        expected: r"label",
        markup: r#"<input type="text" aria-label="label" data-expectedlabel="label" data-testname="label valid on input type text element" class="ex">"#,
    },
    CorpusRow {
        testname: r"label valid on listitem element",
        expected: r"label",
        markup: r#"<li aria-label="label" data-expectedlabel="label" data-testname="label valid on listitem element" class="ex">x</li>"#,
    },
    CorpusRow {
        testname: r"label valid on main element",
        expected: r"label",
        markup: r#"<main aria-label="label" data-expectedlabel="label" data-testname="label valid on main element" class="ex">x</main>"#,
    },
    CorpusRow {
        testname: r"label valid on meter element",
        expected: r"label",
        markup: r#"<meter aria-label="label" data-expectedlabel="label" data-testname="label valid on meter element" class="ex">x</meter>"#,
    },
    CorpusRow {
        testname: r"label valid on nav element",
        expected: r"label",
        markup: r#"<nav aria-label="label" data-expectedlabel="label" data-testname="label valid on nav element" class="ex">x</nav>"#,
    },
    CorpusRow {
        testname: r"label valid on list (ordered) element",
        expected: r"label",
        markup: r#"<ol aria-label="label" data-expectedlabel="label" data-testname="label valid on list (ordered) element" class="ex">x</ol>"#,
    },
    CorpusRow {
        testname: r"label valid on section element",
        expected: r"label",
        markup: r#"<section aria-label="label" data-expectedlabel="label" data-testname="label valid on section element" class="ex">x</section>"#,
    },
    CorpusRow {
        testname: r"label valid on select element",
        expected: r"label",
        markup: r#"<select aria-label="label" data-expectedlabel="label" data-testname="label valid on select element" class="ex">x</select>"#,
    },
    CorpusRow {
        testname: r"label valid on option element",
        expected: r"label",
        markup: r#"<select size="2">
  <option aria-label="label" value="foo" data-expectedlabel="label" data-testname="label valid on option element" class="ex">x</option>
</select>"#,
    },
    CorpusRow {
        testname: r"label valid on table element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on thead element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on th element with the scope of col",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on th (scope row) element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on tbody element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on tr element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on td element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on tfoot element",
        expected: r"label",
        markup: r#"<table aria-label="label" data-expectedlabel="label" data-testname="label valid on table element" class="ex">
  <thead aria-label="label" data-expectedlabel="label" data-testname="label valid on thead element" class="ex">
    <tr>
      <th scope="col" aria-label="label" data-expectedlabel="label" data-testname="label valid on th element with the scope of col" class="ex">x</th>
      <th scope="row" aria-label="label" data-expectedlabel="label" data-testname="label valid on th (scope row) element" class="ex">x</th>
    </tr>
  </thead>
  <tbody aria-label="label" data-expectedlabel="label" data-testname="label valid on tbody element" class="ex">
    <tr aria-label="label" data-expectedlabel="label" data-testname="label valid on tr element" class="ex">
      <td aria-label="label" data-expectedlabel="label" data-testname="label valid on td element" class="ex">x</td>
      <td>x</td>
    </tr>
  </tbody>
    <tfoot aria-label="label" data-expectedlabel="label" data-testname="label valid on tfoot element" class="ex">
      <tr>
        <td>x</td>
        <td>x</td>
      </tr>
    </tfoot>
</table>"#,
    },
    CorpusRow {
        testname: r"label valid on textarea element",
        expected: r"label",
        markup: r#"<textarea aria-label="label" data-expectedlabel="label" data-testname="label valid on textarea element" class="ex">x</textarea>"#,
    },
    CorpusRow {
        testname: r"label valid on list (unordered) element",
        expected: r"label",
        markup: r#"<ul aria-label="label" data-expectedlabel="label" data-testname="label valid on list (unordered) element" class="ex">x</ul>"#,
    },
    CorpusRow {
        testname: r"link's aria-labelledby name supercedes aria-label",
        expected: r"label",
        markup: r##"<a href="#" aria-labelledby="span7" aria-label="foo" data-expectedlabel="label" data-testname="link's aria-labelledby name supercedes aria-label" class="ex">x</a><span id="span7">label</span>"##,
    },
    CorpusRow {
        testname: r"img's aria-label supercedes alt attribute",
        expected: r"foo",
        markup: r#"<img alt="alt" aria-label="foo" data-expectedlabel="foo" data-testname="img's aria-label supercedes alt attribute" class="ex">"#,
    },
    CorpusRow {
        testname: r"input with label for association is superceded by aria-label",
        expected: r"foo",
        markup: r#"<label for="input1">label</label><input type="text" id="input1" aria-label="foo" data-expectedlabel="foo" data-testname="input with label for association is superceded by aria-label" class="ex">"#,
    },
    CorpusRow {
        testname: r"button name from contents is superceded by aria-label",
        expected: r"label",
        markup: r#"<button aria-label="label" data-expectedlabel="label" data-testname="button name from contents is superceded by aria-label" class="ex">x</button>"#,
    },
    CorpusRow {
        testname: r"h1 text is superceded by aria-label",
        expected: r"label",
        markup: r#"<h1 aria-label="label" data-expectedlabel="label" data-testname="h1 text is superceded by aria-label" class="ex">x</h1>"#,
    },
    CorpusRow {
        testname: r"button with title is superceded by aria-label",
        expected: r"label",
        markup: r#"<button aria-label="label" title="foo" data-expectedlabel="label" data-testname="button with title is superceded by aria-label" class="ex">x</button>"#,
    },
    CorpusRow {
        testname: r"textarea's name with trailing whitespace in aria-label is valid",
        expected: r"label",
        markup: r#"<textarea aria-label="label  " data-expectedlabel="label" data-testname="textarea's name with trailing whitespace in aria-label is valid" class="ex">x</textarea>"#,
    },
    CorpusRow {
        testname: r"link's name with leading whitespace in aria-label is valid",
        expected: r"label",
        markup: r##"<a href="#" aria-label="     label" data-expectedlabel="label" data-testname="link's name with leading whitespace in aria-label is valid" class="ex">x</a>"##,
    },
    CorpusRow {
        testname: r"button with blank braille pattern has name as such (not treated as whitespace per Unicode standard)",
        expected: r"⠀",
        markup: r#"<button aria-label="⠀" data-expectedlabel="⠀" data-testname="button with blank braille pattern has name as such (not treated as whitespace per Unicode standard)" class="ex">my button</button>"#,
    },
    CorpusRow {
        testname: r"link's name with tab in aria-label is valid",
        expected: r"label",
        markup: r##"<a href="#" aria-label="  label" data-expectedlabel="label" data-testname="link's name with tab in aria-label is valid" class="ex">x</a>"##,
    },
    CorpusRow {
        testname: r"button with leading form feed control character in aria-label is valid",
        expected: r"label",
        markup: r#"<button aria-label="label" data-expectedlabel="label" data-testname="button with leading form feed control character in aria-label is valid" class="ex">my button</button>"#,
    },
    CorpusRow {
        testname: r"nav with trailing nbsp char aria-label is valid (nbsp is preserved in name)",
        expected: r"label ",
        markup: r#"<nav aria-label="label " data-expectedlabel="label " data-testname="nav with trailing nbsp char aria-label is valid (nbsp is preserved in name)" class="ex">x</nav>"#,
    },
    CorpusRow {
        testname: r"button with leading nbsp char in aria-label is valid (and uses aria-label)",
        expected: r" label",
        markup: r#"<button aria-label=" label" data-expectedlabel=" label" data-testname="button with leading nbsp char in aria-label is valid (and uses aria-label)" class="ex">my button</button>"#,
    },
    CorpusRow {
        testname: r"button with empty aria-label does not use aria-label as name",
        expected: r"my button",
        markup: r#"<button aria-label="" data-testname="button with empty aria-label does not use aria-label as name" data-expectedlabel="my button" class="ex">my button</button>"#,
    },
    CorpusRow {
        testname: r"textarea with tab character as aria-label does not use aria-label as name",
        expected: r"title",
        markup: r#"<textarea aria-label="  " title="title" data-testname="textarea with tab character as aria-label does not use aria-label as name" data-expectedlabel="title" class="ex">textarea contents</textarea>"#,
    },
    CorpusRow {
        testname: r"button with carriage return as aria-label does not use aria-label as name",
        expected: r"my button",
        markup: r#"<button aria-label="
" data-testname="button with carriage return as aria-label does not use aria-label as name" data-expectedlabel="my button" class="ex">my button</button>"#,
    },
    CorpusRow {
        testname: r"button with space characters as aria-label does not use aria-label as name",
        expected: r"my button",
        markup: r#"<button aria-label="      " data-testname="button with space characters as aria-label does not use aria-label as name" data-expectedlabel="my button" class="ex">my button</button>"#,
    },
];

/// `accname/name/comp_labeledby_non_standard.html` rows ported to the snapshot model.
const LABELEDBY_ROWS: &[CorpusRow] = &[
    CorpusRow {
        testname: r"div group with aria-labeledby",
        expected: r"",
        markup: r#"<div role="group" aria-labeledby="h" class="ex" data-expectedlabel="" data-testname="div group with aria-labeledby">
  <h2 id="h">first heading</h2>
  <p>text inside div group</p>
</div>"#,
    },
    CorpusRow {
        testname: r"div group with aria-label and aria-labeledby",
        expected: r"self label",
        markup: r#"<div role="group" aria-label="self label" id="g2" aria-labeledby="g2 h2" class="ex" data-expectedlabel="self label" data-testname="div group with aria-label and aria-labeledby">
  <h2 id="h2">+ first heading</h2>
  <p>text inside div group</p>
</div>"#,
    },
    CorpusRow {
        testname: r"div group with aria-labeledby and aria-labelledby",
        expected: r"text inside div group",
        markup: r#"<div role="group" aria-labeledby="h2" aria-labelledby="p3" class="ex" data-expectedlabel="text inside div group" data-testname="div group with aria-labeledby and aria-labelledby">
  <h2 id="h3">+ first heading</h2>
  <p id="p3">text inside div group</p>
</div>"#,
    },
];

/// `accname/name/comp_tooltip.html` rows ported to the snapshot model.
const TOOLTIP_ROWS: &[CorpusRow] = &[
    CorpusRow {
        testname: r"link with img with tooltip label",
        expected: r"title",
        markup: r##"<a href="#" title="title" data-expectedlabel="title" data-testname="link with img with tooltip label" class="ex"><img alt="" src="data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="></a>"##,
    },
    CorpusRow {
        testname: r"link with text with tooltip label and no contents",
        expected: r"title",
        markup: r##"<a href="#" title="title" data-expectedlabel="title" data-testname="link with text with tooltip label and no contents" class="ex"></a>"##,
    },
    CorpusRow {
        testname: r"link with text with tooltip label and contents",
        expected: r"contents",
        markup: r##"<a href="#" title="title" data-expectedlabel="contents" data-testname="link with text with tooltip label and contents" class="ex">contents</a>"##,
    },
    CorpusRow {
        testname: r"div with text with tooltip label",
        expected: r"title",
        markup: r#"<div title="title" role="group" data-expectedlabel="title" data-testname="div with text with tooltip label" class="ex">contents</div>"#,
    },
    CorpusRow {
        testname: r"img with tooltip label without alt",
        expected: r"title",
        markup: r#"<img title="title" data-expectedlabel="title" data-testname="img with tooltip label without alt" class="ex" src="data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==">"#,
    },
    CorpusRow {
        testname: r"img with tooltip label with alt",
        expected: r"alt",
        markup: r#"<img title="title" data-expectedlabel="alt" alt="alt" data-testname="img with tooltip label with alt" class="ex" src="data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==">"#,
    },
    CorpusRow {
        testname: r"img with tooltip label without title",
        expected: r"alt",
        markup: r#"<img data-expectedlabel="alt" alt="alt" data-testname="img with tooltip label without title" class="ex" src="data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==">"#,
    },
    CorpusRow {
        testname: r"select with tooltip label",
        expected: r"title",
        markup: r#"<select title="title" data-expectedlabel="title" data-testname="select with tooltip label" class="ex">
  <option value="" disabled="" selected="">select options</option>
  <option value="1">option 1</option>
  <option value="2">option 2</option>
  <option value="3">option 3</option>
</select>"#,
    },
    CorpusRow {
        testname: r"button with tooltip label",
        expected: r"contents",
        markup: r#"<button title="title" data-expectedlabel="contents" data-testname="button with tooltip label" class="ex">contents</button>"#,
    },
    CorpusRow {
        testname: r"checkbox input with tooltip label",
        expected: r"title",
        markup: r#"<input type="checkbox" title="title" data-expectedlabel="title" data-testname="checkbox input with tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"radio input with tooltip label",
        expected: r"title",
        markup: r#"<input type="radio" title="title" data-expectedlabel="title" data-testname="radio input with tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"text input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="text" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="text input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"password input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="password" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="password input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"number input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="number" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="number input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"search input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="search" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="search input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"tel input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="tel" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="tel input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"email input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="email" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="email input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"url input with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<input type="url" title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="url input with placeholder and tooltip label" class="ex">"#,
    },
    CorpusRow {
        testname: r"textarea with placeholder and tooltip label",
        expected: r"title",
        markup: r#"<textarea title="title" data-expectedlabel="title" placeholder="placeholder" data-testname="textarea with placeholder and tooltip label" class="ex"></textarea>"#,
    },
    CorpusRow {
        testname: r"summary with tooltip label and contents",
        expected: r"contents",
        markup: r#"<details>
  <summary title="title" data-expectedlabel="contents" data-testname="summary with tooltip label and contents" class="ex">contents</summary>
  details
</details>"#,
    },
];

#[test]
fn wpt_embedded_control_corpus_rows() {
    check_corpus(EMBEDDED_CONTROL_ROWS);
}

/// `accname/name/comp_label.html` rows for the roles this crate maps: the
/// name-from-author matrix, the precedence table, and the empty/whitespace
/// `aria-label` cases.
#[test]
fn wpt_label_corpus_rows() {
    check_corpus(LABEL_ROWS);
}

/// `accname/name/comp_labeledby_non_standard.html`: the misspelled
/// `aria-labeledby` attribute is not a name source.
#[test]
fn wpt_labeledby_non_standard_corpus_rows() {
    check_corpus(LABELEDBY_ROWS);
}

/// `accname/name/comp_tooltip.html` rows whose target this crate maps.
#[test]
fn wpt_tooltip_corpus_rows() {
    check_corpus(TOOLTIP_ROWS);
}

/// WAI-ARIA 1.2 §5.2.8.6 name-prohibited roles and the HTML elements that map
/// to them must reject every name source, including `aria-labelledby` and
/// `title` (`AccName` §4.3.2 step 1). The pinned accname corpus has no row whose
/// target carries a prohibited role, so this table restates the role set
/// directly.
#[test]
fn wpt_name_prohibited_roles_ignore_every_source() {
    let roles = [
        "caption",
        "code",
        "deletion",
        "emphasis",
        "generic",
        "insertion",
        "paragraph",
        "strong",
        "subscript",
        "superscript",
    ];
    for role in roles {
        let markup = format!(
            r#"<div role="{role}" aria-label="ignored" aria-labelledby="ref" title="ignored">contents</div><span id="ref">referenced</span>"#
        );
        assert_eq!(name_of_markup(&markup, None), "", "role={role}");
    }
    // Native HTML elements whose implicit role prohibits naming (HTML-AAM §3:
    // `del`, `em`, `ins`, `strong`, `sub`, `sup`, and the table `caption`).
    let elements = [
        "caption", "code", "del", "em", "ins", "strong", "sub", "sup",
    ];
    for name in elements {
        let markup = format!(
            r#"<{name} aria-label="ignored" aria-labelledby="ref" title="ignored">contents</{name}><span id="ref">referenced</span>"#
        );
        assert_eq!(name_of_markup(&markup, None), "", "element={name}");
    }
}
