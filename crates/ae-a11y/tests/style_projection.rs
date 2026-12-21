//! Unit coverage for style, generated-content, and shadow projections.
//!
//! Spec: `AccName` 1.2 §4.3.2, CSS Display 3 §2, CSS 2.2 §11.2, CSS Text 3
//! §2.1, CSS Generated Content 3 §2, CSS Lists 3 §3.1, CSS Scoping 1 §4,
//! WHATWG DOM §4.2.2.3–5, HTML-AAM element role mappings and minimum roles.

use ae_a11y::{
    Attribute, Display, NodeFacts, Role, Snapshot, SnapshotError, SnapshotNode, SnapshotProjection,
    TextTransform, Visibility, accessibility_tree, accessible_name_of, computed_role_of,
};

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

fn snapshot(
    nodes: Vec<SnapshotNode>,
    facts: &[(u32, NodeFacts)],
) -> Result<Snapshot, SnapshotError> {
    let mut projection = SnapshotProjection::new();
    for (id, node_facts) in facts {
        projection.set_facts(*id, node_facts.clone());
    }
    Snapshot::with_projection(nodes, projection)
}

fn name(snapshot: &Snapshot, id: u32) -> String {
    accessible_name_of(snapshot, id).unwrap_or_default()
}

fn find(tree: &[ae_a11y::AccessibleNode], id: u32) -> Option<&ae_a11y::AccessibleNode> {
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

#[test]
fn display_none_hides_subtree_but_a_reference_includes_it() {
    // AccName 1.2 §4.3.2 step 2.1 / CSS Display 3 §2: display:none removes a
    // subtree unless the hidden node is the direct reference target.
    let nodes = vec![
        element(1, None, "button", &[]),
        element(2, Some(1), "span", &[("id", "gone")]),
        text(3, 2, " secret"),
        element(4, None, "button", &[("aria-labelledby", "gone")]),
    ];
    let result = snapshot(nodes, &[(2, NodeFacts::new().with_display(Display::None))]);
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "");
    assert_eq!(name(&snapshot, 4), "secret");
    let tree = accessibility_tree(&snapshot);
    assert!(find(&tree, 2).is_none(), "display:none node is not exposed");
    assert!(find(&tree, 3).is_none());
}

#[test]
fn visibility_hidden_hides_the_element_but_not_a_visible_descendant() {
    // CSS 2.2 §11.2 / AccName §4.3.2 step 2.1: visibility:hidden hides the
    // node itself; a descendant with visibility:visible still contributes.
    let nodes = vec![
        element(1, None, "h2", &[]),
        text(2, 1, " visible,"),
        element(3, Some(1), "span", &[("id", "hidden")]),
        text(4, 3, " hidden,"),
        element(5, Some(3), "span", &[]),
        text(6, 5, " visible again"),
        element(7, Some(1), "button", &[("aria-labelledby", "hidden")]),
    ];
    let result = snapshot(
        nodes,
        &[
            (3, NodeFacts::new().with_visibility(Visibility::Hidden)),
            (4, NodeFacts::new().with_visibility(Visibility::Hidden)),
            (5, NodeFacts::new().with_visibility(Visibility::Visible)),
            (6, NodeFacts::new().with_visibility(Visibility::Visible)),
        ],
    );
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "visible, visible again");
    assert_eq!(name(&snapshot, 7), "hidden, visible again");
    let tree = accessibility_tree(&snapshot);
    let heading = find(&tree, 1).map_or("", |node| node.text.as_str());
    assert_eq!(heading, "visible, visible again");
    assert!(find(&tree, 3).is_none());
}

#[test]
fn visibility_collapse_also_hides_the_element() {
    // CSS 2.2 §11.2 lists collapse as a hiding value alongside hidden.
    let referenced = snapshot(
        vec![
            element(1, None, "button", &[("aria-labelledby", "c")]),
            element(2, Some(1), "span", &[("id", "c")]),
            text(3, 2, "collapsed"),
        ],
        &[(2, NodeFacts::new().with_visibility(Visibility::Collapse))],
    );
    assert!(referenced.is_ok(), "test snapshot must be valid");
    let Ok(referenced) = referenced else {
        return;
    };
    assert_eq!(name(&referenced, 1), "collapsed");
    let simple = snapshot(
        vec![
            element(1, None, "h3", &[]),
            element(2, Some(1), "span", &[]),
            text(3, 2, "hidden"),
        ],
        &[(2, NodeFacts::new().with_visibility(Visibility::Collapse))],
    );
    assert!(simple.is_ok(), "test snapshot must be valid");
    let Ok(simple) = simple else {
        return;
    };
    assert_eq!(name(&simple, 1), "");
}

#[test]
fn display_contents_keeps_children_and_excludes_siblings() {
    // CSS Display 3 §2.5: display:contents generates no principal box but its
    // children remain; name-from-content still reads those children only.
    let nodes = vec![
        element(1, None, "div", &[("role", "button")]),
        text(2, 1, "x"),
        element(3, None, "span", &[]),
        text(4, 3, "should not appear"),
    ];
    let result = snapshot(
        nodes,
        &[(1, NodeFacts::new().with_display(Display::Contents))],
    );
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "x");
    let tree = accessibility_tree(&snapshot);
    let button = find(&tree, 1);
    assert!(
        button.is_some(),
        "display:contents role element stays exposed"
    );
    assert_eq!(button.map_or(Role::Generic, |node| node.role), Role::Button);
}

#[test]
fn block_level_and_atomic_inline_boxes_separate_text_but_inline_boxes_do_not() {
    // CSS Display 3 §2 / AccName §4.3.2 step 2.6: block-level and atomic
    // inline-level children separate adjacent text alternatives.
    let build = |display: Display| -> Result<Snapshot, SnapshotError> {
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[]),
            text(3, 2, "one"),
            element(4, Some(1), "span", &[]),
            text(5, 4, "two"),
            element(6, Some(1), "span", &[]),
            text(7, 6, "three"),
        ];
        snapshot(
            nodes,
            &[
                (2, NodeFacts::new().with_display(display)),
                (4, NodeFacts::new().with_display(display)),
                (6, NodeFacts::new().with_display(display)),
            ],
        )
    };
    for (display, expected) in [
        (Display::Inline, "onetwothree"),
        (Display::Block, "one two three"),
        (Display::InlineBlock, "one two three"),
    ] {
        let result = build(display);
        assert!(result.is_ok(), "test snapshot must be valid");
        let Ok(snapshot) = result else {
            return;
        };
        assert_eq!(name(&snapshot, 1), expected);
    }
}

#[test]
fn text_transform_applies_to_accessible_names_and_tree_text() {
    // CSS Text 3 §2.1: case-changing text-transform values affect rendered
    // text, which is the source of accessible names and tree text.
    for (transform, expected) in [
        (TextTransform::None, "Call us"),
        (TextTransform::Uppercase, "CALL US"),
        (TextTransform::Lowercase, "call us"),
        (TextTransform::Capitalize, "Call Us"),
    ] {
        let nodes = vec![element(1, None, "h1", &[]), text(2, 1, "Call us")];
        let result = snapshot(
            nodes,
            &[
                (1, NodeFacts::new().with_text_transform(transform)),
                (2, NodeFacts::new().with_text_transform(transform)),
            ],
        );
        assert!(result.is_ok(), "test snapshot must be valid");
        let Ok(snapshot) = result else {
            return;
        };
        assert_eq!(name(&snapshot, 1), expected);
        let tree = accessibility_tree(&snapshot);
        assert_eq!(
            find(&tree, 1).map_or("", |node| node.name.as_str()),
            expected
        );
        assert_eq!(
            find(&tree, 1).map_or("", |node| node.text.as_str()),
            expected
        );
    }
}

#[test]
fn generated_before_after_and_marker_order_and_empty_alternatives() {
    // CSS Generated Content 3 §2 / CSS Lists 3 §3.1 / AccName §4.3.2 step 2.6.
    let nodes = vec![
        element(1, None, "button", &[]),
        text(2, 1, "label"),
        element(3, None, "button", &[]),
        text(4, 3, "label"),
        element(5, None, "ul", &[("role", "list")]),
        element(6, Some(5), "li", &[("role", "listitem"), ("id", "item")]),
        text(7, 6, "item"),
        element(8, None, "button", &[("aria-labelledby", "item")]),
    ];
    let result = snapshot(
        nodes,
        &[
            (
                1,
                NodeFacts::new()
                    .with_before(" before ")
                    .with_after(" after "),
            ),
            (3, NodeFacts::new().with_before("").with_after("nospace")),
            (6, NodeFacts::new().with_marker("• ")),
        ],
    );
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "before label after");
    assert_eq!(name(&snapshot, 3), "labelnospace");
    assert_eq!(name(&snapshot, 8), "• item");
}

#[test]
fn generated_content_uses_the_element_text_transform() {
    // CSS Text 3 §2.1 inherits into generated boxes; generated text joins the
    // element's rendered text alternative.
    let nodes = vec![element(1, None, "button", &[]), text(2, 1, "mid")];
    let result = snapshot(
        nodes,
        &[(
            1,
            NodeFacts::new()
                .with_text_transform(TextTransform::Uppercase)
                .with_before("pre")
                .with_after("post"),
        )],
    );
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "PREMIDPOST");
}

#[test]
fn shadow_tree_and_slot_projection_replaces_light_children() {
    // CSS Scoping 1 §4 / WHATWG DOM §4.2.2.3–5: the flat tree substitutes a
    // host's shadow tree and slots' assigned nodes or fallback content.
    let build = |assigned: Vec<u32>| -> Result<Snapshot, SnapshotError> {
        let nodes = vec![
            element(1, None, "div", &[("role", "button")]),
            text(2, 1, "foo "),
            element(3, Some(1), "slot", &[("aria-label", "label")]),
            text(4, 3, "default"),
            element(5, Some(1), "span", &[]),
            text(6, 5, "slotted"),
        ];
        let projection = SnapshotProjection::new()
            .with_shadow_tree(1, vec![2, 3])
            .with_slot_assignment(3, assigned);
        Snapshot::with_projection(nodes, projection)
    };
    let assigned = build(vec![5]);
    assert!(assigned.is_ok(), "shadow projection must validate");
    let Ok(assigned) = assigned else {
        return;
    };
    assert_eq!(name(&assigned, 1), "foo slotted");
    let fallback = build(Vec::new());
    assert!(fallback.is_ok(), "shadow projection must validate");
    let Ok(fallback) = fallback else {
        return;
    };
    assert_eq!(name(&fallback, 1), "foo default");

    // A host with no slot ignores unassigned light children.
    let nodes = vec![
        element(1, None, "div", &[("role", "button")]),
        text(2, 1, "shadow"),
        element(3, Some(1), "span", &[]),
        text(4, 3, "unassigned"),
    ];
    let projection = SnapshotProjection::new().with_shadow_tree(1, vec![2]);
    let result = Snapshot::with_projection(nodes, projection);
    assert!(result.is_ok(), "shadow projection must validate");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(name(&snapshot, 1), "shadow");
}

#[test]
fn computed_role_ignores_style_hiding_while_the_tree_excludes_it() {
    // HTML-AAM `el-area`/minimum role; WebDriver getComputedRole reports the
    // computed role even when CSS hides the element from the accessible tree.
    let nodes = vec![
        element(1, None, "area", &[("href", "#")]),
        element(2, None, "div", &[("popover", "")]),
        element(3, None, "button", &[]),
    ];
    let result = snapshot(
        nodes,
        &[
            (1, NodeFacts::new().with_display(Display::None)),
            (2, NodeFacts::new().with_display(Display::None)),
            (3, NodeFacts::new().with_visibility(Visibility::Hidden)),
        ],
    );
    assert!(result.is_ok(), "test snapshot must be valid");
    let Ok(snapshot) = result else {
        return;
    };
    assert_eq!(accessibility_tree(&snapshot).len(), 0);
    assert_eq!(computed_role_of(&snapshot, 1), Some(Role::Link));
    assert_eq!(computed_role_of(&snapshot, 2), Some(Role::Group));
    assert_eq!(computed_role_of(&snapshot, 3), Some(Role::Button));
}

#[test]
fn projection_validation_rejects_missing_nodes_and_default_matches_new() {
    let nodes = vec![element(1, None, "div", &[])];
    let mut projection = SnapshotProjection::new();
    projection.set_facts(9, NodeFacts::new());
    assert_eq!(
        Snapshot::with_projection(nodes.clone(), projection),
        Err(SnapshotError::UnknownProjectionNode(9))
    );
    let bad_shadow = SnapshotProjection::new().with_shadow_tree(1, vec![8]);
    assert_eq!(
        Snapshot::with_projection(nodes.clone(), bad_shadow),
        Err(SnapshotError::UnknownProjectionNode(8))
    );
    let plain = Snapshot::new(nodes);
    assert!(plain.is_ok());
    if let Ok(plain) = plain {
        assert!(plain.projection().facts.is_empty());
        assert!(plain.facts(1).is_none());
    }
}
