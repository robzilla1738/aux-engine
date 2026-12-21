//! Unit rules exercised by the pinned WPT accessibility corpus.
//!
//! Spec: WAI-ARIA 1.2 §5.4 role attribute token fallback and §6 naming
//! characteristics, `AccName` 1.2 §4.3 text alternative computation, HTML-AAM
//! §3 role mappings and §4.1 naming sources, SVG-AAM §6.2/§8.1.

use ae_a11y::{
    AccessibleNode, Attribute, Role, Snapshot, SnapshotNode, accessibility_tree, accessible_name_of,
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

fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<AccessibleNode> {
    let snapshot = Snapshot::new(nodes);
    assert!(snapshot.is_ok(), "test snapshot must be valid");
    snapshot.map_or_else(|_| Vec::new(), |snapshot| accessibility_tree(&snapshot))
}

fn snapshot_of(nodes: Vec<SnapshotNode>) -> Option<Snapshot> {
    let snapshot = Snapshot::new(nodes);
    assert!(snapshot.is_ok(), "test snapshot must be valid");
    snapshot.ok()
}

fn find(tree: &[AccessibleNode], id: u32) -> Option<&AccessibleNode> {
    let mut stack: Vec<&AccessibleNode> = tree.iter().collect();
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

fn name(nodes: Vec<SnapshotNode>, id: u32) -> String {
    let Some(snapshot) = snapshot_of(nodes) else {
        return String::new();
    };
    accessible_name_of(&snapshot, id).unwrap_or_default()
}

#[test]
fn region_token_falls_back_without_an_author_name() {
    // WAI-ARIA 1.2 §5.4 / 9.1: a `region` token requires a name; without one
    // the next valid role token is selected, or the host-language mapping.
    let tree = tree_of(vec![
        element(1, None, "nav", &[("role", "region")]),
        text(2, 1, "x"),
    ]);
    assert_eq!(tree[0].role, Role::Navigation);

    let tree = tree_of(vec![
        element(1, None, "nav", &[("role", "region group")]),
        text(2, 1, "x"),
    ]);
    assert_eq!(tree[0].role, Role::Group);

    let tree = tree_of(vec![
        element(
            1,
            None,
            "nav",
            &[("role", "region group"), ("aria-label", "x")],
        ),
        text(2, 1, "x"),
    ]);
    assert_eq!(tree[0].role, Role::Region);
}

#[test]
fn generic_role_with_a_name_uses_the_region_mapping() {
    // Core-AAM role mapping: role="region" computes as region only with an
    // author name; an unnamed div region stays generic.
    let nameless = tree_of(vec![element(1, None, "div", &[("role", "region")])]);
    assert_eq!(nameless.len(), 0);
    let named = tree_of(vec![
        element(
            1,
            None,
            "div",
            &[("role", "region"), ("aria-labelledby", "l")],
        ),
        element(2, None, "span", &[("id", "l")]),
        text(3, 2, "Label"),
    ]);
    assert_eq!(named[0].role, Role::Region);
    assert_eq!(named[0].name, "Label");
}

#[test]
fn minimum_role_attributes_upgrade_generic_elements() {
    // HTML-AAM Minimum Role: autofocus, draggable and popover upgrade a
    // generic element to group; an explicit non-generic role still wins.
    for attribute in ["autofocus", "draggable", "popover"] {
        let tree = tree_of(vec![element(1, None, "div", &[(attribute, "")])]);
        assert_eq!(tree[0].role, Role::Group, "attribute {attribute}");
    }
    let explicit = tree_of(vec![element(
        1,
        None,
        "div",
        &[("draggable", ""), ("role", "article")],
    )]);
    assert_eq!(explicit[0].role, Role::Article);
    let section = tree_of(vec![element(1, None, "section", &[("draggable", "")])]);
    assert_eq!(section[0].role, Role::Group);
}

#[test]
fn summary_is_only_the_disclosure_of_the_first_details_child() {
    // HTML-AAM `el-summary`: only the first summary child of details maps to
    // button; orphaned or later summaries are generic.
    let tree = tree_of(vec![
        element(1, None, "summary", &[]),
        text(2, 1, "orphan"),
        element(3, None, "details", &[]),
        element(4, Some(3), "summary", &[]),
        text(5, 4, "first"),
        element(6, Some(3), "summary", &[]),
        text(7, 6, "second"),
    ]);
    assert!(find(&tree, 1).is_none());
    assert_eq!(find(&tree, 4).map(|node| node.role), Some(Role::Button));
    assert!(find(&tree, 6).is_none());
}

#[test]
fn hidden_host_language_labels_captions_and_legends_do_not_name() {
    // HTML-AAM §4.1: hidden host-language label/caption/legend elements are
    // excluded, and the next visible element of that kind names the host.
    let nodes = vec![
        element(1, None, "label", &[("for", "i"), ("hidden", "")]),
        text(2, 1, "Hidden"),
        element(3, None, "input", &[("id", "i"), ("type", "text")]),
        element(4, None, "table", &[]),
        element(5, Some(4), "caption", &[("hidden", "")]),
        text(6, 5, "Hidden caption"),
        element(7, Some(4), "caption", &[]),
        text(8, 7, "Visible caption"),
        element(9, None, "fieldset", &[]),
        element(10, Some(9), "legend", &[("hidden", "")]),
        text(11, 10, "Hidden legend"),
        element(12, Some(9), "legend", &[]),
        text(13, 12, "Visible legend"),
    ];
    let tree = tree_of(nodes.clone());
    assert_eq!(find(&tree, 3).map(|node| node.name.as_str()), Some(""));
    assert_eq!(
        find(&tree, 4).map(|node| node.name.as_str()),
        Some("Visible caption")
    );
    assert_eq!(
        find(&tree, 9).map(|node| node.name.as_str()),
        Some("Visible legend")
    );
    // A hidden aria-labelledby target is still included (AccName §4.3.2).
    let hidden_ref = vec![
        element(1, None, "button", &[("aria-labelledby", "h")]),
        element(2, None, "span", &[("id", "h"), ("hidden", "")]),
        text(3, 2, "Hidden target"),
    ];
    assert_eq!(name(hidden_ref, 1), "Hidden target");
}

#[test]
fn invalid_heading_nesting_excludes_descendant_heading_names() {
    // HTML-AAM heading mapping: a heading does not inherit the name from a
    // nested heading, but the nested heading still has its own name.
    let nodes = vec![
        element(1, None, "h1", &[]),
        element(2, Some(1), "h2", &[]),
        text(3, 2, "Invalid h2"),
        element(4, None, "h1", &[]),
        text(5, 4, "Chocolate"),
        element(6, Some(4), "h2", &[]),
        text(7, 6, "Peanut butter"),
    ];
    assert_eq!(name(nodes.clone(), 1), "");
    assert_eq!(name(nodes.clone(), 2), "Invalid h2");
    assert_eq!(name(nodes.clone(), 4), "Chocolate");
    assert_eq!(name(nodes, 6), "Peanut butter");
}

#[test]
fn aria_actions_targets_are_excluded_from_host_name_from_content() {
    // ARIA 1.3 aria-actions (tentative): listed targets are excluded from the
    // host button's name-from-content but keep their own accessible name.
    let nodes = vec![
        element(1, None, "button", &[("aria-actions", "edit")]),
        text(2, 1, "Save document "),
        element(3, Some(1), "span", &[("id", "edit")]),
        text(4, 3, "Edit"),
        element(5, None, "button", &[("aria-actions", "a b")]),
        text(6, 5, "File menu "),
        element(7, Some(5), "span", &[("id", "a")]),
        text(8, 7, "Open"),
        element(9, Some(5), "span", &[("id", "b")]),
        text(10, 9, "Close"),
    ];
    assert_eq!(name(nodes, 1), "Save document");
    assert_eq!(
        name(
            vec![
                element(1, None, "button", &[("aria-actions", "edit")]),
                text(2, 1, "Run "),
                element(
                    3,
                    Some(1),
                    "span",
                    &[("id", "edit"), ("aria-label", "Edit document")]
                ),
                text(4, 3, "Edit"),
            ],
            1
        ),
        "Run"
    );
}

#[test]
fn img_source_and_empty_alt_rescue_rules() {
    // HTML-AAM `el-img`: an empty alt is presentational unless an author name
    // rescues it; a rendered source keeps an unlabelled image exposed.
    let nodes = vec![
        element(1, None, "img", &[("src", "a.png")]),
        element(2, None, "img", &[("src", "a.png"), ("alt", "")]),
        element(
            3,
            None,
            "img",
            &[("src", "a.png"), ("alt", ""), ("aria-label", "Logo")],
        ),
        element(
            4,
            None,
            "img",
            &[("src", "a.png"), ("alt", ""), ("aria-labelledby", "t")],
        ),
        element(5, None, "span", &[("id", "t")]),
        text(6, 5, "Text"),
        element(7, None, "img", &[]),
    ];
    let Some(snapshot) = snapshot_of(nodes) else {
        return;
    };
    let tree = accessibility_tree(&snapshot);
    assert!(find(&tree, 1).is_some(), "src image stays exposed");
    assert!(find(&tree, 2).is_none(), "empty alt is presentational");
    assert_eq!(find(&tree, 3).map(|node| node.role), Some(Role::Image));
    assert_eq!(find(&tree, 3).map(|node| node.name.as_str()), Some("Logo"));
    assert_eq!(find(&tree, 4).map(|node| node.role), Some(Role::Image));
    assert_eq!(find(&tree, 4).map(|node| node.name.as_str()), Some("Text"));
    assert!(find(&tree, 7).is_none(), "src-less unnamed img is generic");
}

#[test]
fn optgroup_name_uses_first_legend_or_label_attribute() {
    // HTML-AAM `el-optgroup`: the first element-child legend wins over the
    // label attribute; a non-first legend is ignored.
    let label = vec![element(1, None, "optgroup", &[("label", "attribute")])];
    assert_eq!(name(label, 1), "attribute");
    let legend = vec![
        element(1, None, "optgroup", &[("label", "attribute")]),
        element(2, Some(1), "legend", &[]),
        text(3, 2, "legend"),
    ];
    assert_eq!(name(legend, 1), "legend");
    let later = vec![
        element(1, None, "optgroup", &[("label", "attribute")]),
        element(2, Some(1), "option", &[]),
        text(3, 2, "a"),
        element(4, Some(1), "legend", &[]),
        text(5, 4, "legend"),
    ];
    assert_eq!(name(later, 1), "attribute");
}

#[test]
fn form_token_requires_an_author_name_and_falls_back() {
    // WAI-ARIA 1.2 §5.4 / 9.1: role="form" without a name falls back to the
    // host mapping; with a name it stays form.
    let tree = tree_of(vec![
        element(1, None, "nav", &[("role", "form")]),
        text(2, 1, "x"),
    ]);
    assert_eq!(tree[0].role, Role::Navigation);
    let tree = tree_of(vec![
        element(1, None, "nav", &[("role", "form"), ("aria-label", "x")]),
        text(2, 1, "x"),
    ]);
    assert_eq!(tree[0].role, Role::Form);
}

#[test]
fn listitem_requires_a_list_context_or_aria_owns_owner() {
    // HTML-AAM `el-li`: orphan list items are generic; descendants of a list
    // element and aria-owns targets of a list are listitems.
    let tree = tree_of(vec![
        element(1, None, "li", &[]),
        element(2, None, "ul", &[]),
        element(3, Some(2), "div", &[]),
        element(4, Some(3), "li", &[]),
        element(5, None, "ul", &[("aria-owns", "owned")]),
        element(6, None, "li", &[("id", "owned")]),
    ]);
    assert!(find(&tree, 1).is_none());
    assert_eq!(find(&tree, 4).map(|node| node.role), Some(Role::ListItem));
    assert_eq!(find(&tree, 6).map(|node| node.role), Some(Role::ListItem));
}

#[test]
fn empty_alt_img_with_broken_labelledby_stays_presentational() {
    // HTML-AAM `el-img-empty-alt`: an unreferenced or broken aria-labelledby
    // does not rescue an empty-alt image.
    let nodes = vec![
        element(
            1,
            None,
            "img",
            &[
                ("src", "a.png"),
                ("alt", ""),
                ("aria-labelledby", "missing"),
            ],
        ),
        element(
            2,
            None,
            "img",
            &[("src", "a.png"), ("alt", ""), ("aria-label", "Logo")],
        ),
    ];
    let tree = tree_of(nodes);
    assert!(find(&tree, 1).is_none());
    assert_eq!(find(&tree, 2).map(|node| node.role), Some(Role::Image));
}

#[test]
fn svg_container_and_shapes_need_a_name_to_be_exposed() {
    // SVG-AAM 5.1.2 / 6.2: unnamed svg shapes are generic; named shapes get
    // graphics-symbol and a named g gets group.
    let nodes = vec![
        element(1, None, "svg", &[]),
        element(2, Some(1), "circle", &[]),
        element(3, Some(1), "rect", &[("aria-label", "Box")]),
        element(4, Some(1), "g", &[]),
        element(5, Some(1), "g", &[("aria-label", "Group")]),
    ];
    let tree = tree_of(nodes);
    assert!(find(&tree, 2).is_none());
    assert_eq!(
        find(&tree, 3).map(|node| node.role),
        Some(Role::GraphicsSymbol)
    );
    assert!(find(&tree, 4).is_none());
    assert_eq!(find(&tree, 5).map(|node| node.role), Some(Role::Group));
}

#[test]
fn name_from_heading_for_article_alertdialog_and_dialog() {
    // AccName 1.2 tentative name-from-heading: these roles use their first
    // visible heading descendant; group does not.
    let nodes = vec![
        element(1, None, "div", &[("role", "article")]),
        element(2, Some(1), "div", &[("role", "group")]),
        element(3, Some(2), "h3", &[]),
        text(4, 3, "Article heading"),
        element(5, None, "div", &[("role", "group")]),
        element(6, Some(5), "h2", &[]),
        text(7, 6, "Not a name"),
        element(8, None, "dialog", &[("open", "")]),
        element(9, Some(8), "h2", &[]),
        text(10, 9, "Dialog heading"),
    ];
    assert_eq!(name(nodes.clone(), 1), "Article heading");
    assert_eq!(name(nodes.clone(), 5), "");
    assert_eq!(name(nodes, 8), "Dialog heading");
}

#[test]
fn aria_owns_contributes_visible_targets_to_name_from_content() {
    // WAI-ARIA 1.2 §7.3: aria-owns children join the owner's content in
    // IDREF order; targets under plain aria-hidden ancestors are relocated,
    // while a hidden host-language ancestor or target stays excluded.
    let nodes = vec![
        element(1, None, "button", &[("aria-owns", "play")]),
        element(2, Some(1), "div", &[("aria-hidden", "true")]),
        element(3, Some(2), "span", &[("id", "play")]),
        text(4, 3, "Play"),
        element(5, None, "a", &[("href", "#"), ("aria-owns", "warn")]),
        text(6, 5, "World Wide Web Consortium"),
        element(7, None, "div", &[("hidden", "")]),
        element(8, Some(7), "span", &[("id", "warn")]),
        text(9, 8, " (opens in a new window)"),
        element(
            10,
            None,
            "a",
            &[("href", "#"), ("aria-owns", "hidden-owned")],
        ),
        text(11, 10, "Only"),
        element(12, None, "div", &[("hidden", "")]),
        element(13, Some(12), "span", &[("id", "hidden-owned")]),
        text(14, 13, " ignored"),
    ];
    assert_eq!(name(nodes.clone(), 1), "Play");
    assert_eq!(name(nodes.clone(), 5), "World Wide Web Consortium");
    assert_eq!(name(nodes, 10), "Only");
}

#[test]
fn svg_roles_title_names_and_empty_image_title() {
    // SVG-AAM §6.2 maps svg/g/shapes/image and §8.1 names from title or
    // xlink:title; an explicit empty title makes an image generic.
    let nodes = vec![
        element(1, None, "svg", &[]),
        element(2, Some(1), "circle", &[]),
        element(3, Some(2), "title", &[]),
        text(4, 3, "Circle label"),
        element(
            5,
            Some(1),
            "a",
            &[("xlink:href", "#"), ("xlink:title", "Link label")],
        ),
        element(6, Some(1), "g", &[]),
        element(7, Some(6), "title", &[]),
        text(8, 7, "Group label"),
        element(9, Some(1), "image", &[]),
        element(10, Some(9), "title", &[]),
        element(11, Some(1), "image", &[]),
    ];
    let Some(snapshot) = snapshot_of(nodes) else {
        return;
    };
    let tree = accessibility_tree(&snapshot);
    assert_eq!(
        find(&tree, 1).map(|node| node.role),
        Some(Role::GraphicsDocument)
    );
    assert_eq!(
        find(&tree, 2).map(|node| node.role),
        Some(Role::GraphicsSymbol)
    );
    assert_eq!(
        find(&tree, 2).map(|node| node.name.as_str()),
        Some("Circle label")
    );
    assert_eq!(find(&tree, 5).map(|node| node.role), Some(Role::Link));
    assert_eq!(
        find(&tree, 5).map(|node| node.name.as_str()),
        Some("Link label")
    );
    assert_eq!(find(&tree, 6).map(|node| node.role), Some(Role::Group));
    assert_eq!(
        find(&tree, 6).map(|node| node.name.as_str()),
        Some("Group label")
    );
    assert!(find(&tree, 9).is_none(), "empty SVG image title is generic");
    assert_eq!(find(&tree, 11).map(|node| node.role), Some(Role::Image));
}
