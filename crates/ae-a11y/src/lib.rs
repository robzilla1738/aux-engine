#![forbid(unsafe_code)]

//! Accessibility tree computed from an explicit snapshot.
//!
//! Spec: Aux Engine SPEC §19, `AccName` 1.2 §4.3 (`w3c.github.io/accname/`),
//! HTML-AAM element role mappings and §4.1 per-element accessible name
//! computation (`w3c.github.io/html-aam/`), and WAI-ARIA 1.2 §5.2.8 naming
//! characteristics.
//!
//! Covers: the `AccName` §4.3.2 step machine (hidden-not-referenced,
//! `aria-labelledby` with traversal-cycle protection, embedded control
//! values, `aria-label`, host language labels, name from content, tooltip),
//! HTML-AAM host labels (`label` encapsulation exclusion, `fieldset`/`legend`,
//! `table`/`caption`, `img`/`alt` terminal rule, input `value`, `title`,
//! `placeholder`), `aria-describedby`/`aria-description` descriptions, and
//! HTML-AAM roles for form controls, tables, lists, landmarks, and document
//! structure. The `html` element is the `document` object (HTML-AAM `el-html`),
//! so text that no other element exposes still reaches an accessible ancestor.
//! Each exposed node carries the WAI-ARIA 1.2 §6 states that
//! [`panel_json`] serializes for the devtools panel.
//!
//! [`SnapshotProjection`] optionally adds computed-style and tree-projection
//! facts without changing [`Snapshot::new`] callers: CSS `display: none` /
//! `visibility: hidden`/`collapse` / `display: contents` / block-level text
//! separation (CSS Display 3 §2, CSS 2.2 §11.2, `AccName` §4.3.2 steps 2.1
//! and 2.6), `text-transform` case mapping (CSS Text 3 §2.1), resolved
//! `::before`/`::after`/`::marker` text alternatives (CSS Generated Content 3
//! §2, CSS Lists 3 §3.1), and shadow-root/slot flat-tree projection (CSS
//! Scoping 1 §4, WHATWG DOM §4.2.2.3–5). The snapshot still carries facts
//! rather than CSSOM: the caller resolves the cascade and presents computed
//! values. [`computed_role_of`] projects the `WebDriver` computed role without
//! accessibility-tree visibility exclusion.
//!
//! Absent: the stylesheet-driven layouts of `datalist` and closed `details`;
//! evaluating raw CSS `content`/counter syntax inside this crate (the
//! projection supplies already-resolved text alternatives); the localized
//! default strings of valueless `input type="submit"`/`reset`/`image`; the
//! full HTML table header-cell inference (a `th` without `scope` is a column
//! header); `grid`/`treegrid` and the presentational-conflict resolution. The
//! owned macOS `NSAccessibility` adapter model is [`macos_tree`]; live
//! `AppKit` linkage, the `AT-SPI` bridge, OOPIF stitching, text ranges, and
//! live regions are absent.

mod name;
mod platform_macos;
mod role;
mod snapshot;
mod tree;

pub use platform_macos::{
    MacAction, MacAttribute, MacNode, MacRole, MacValue, mac_actions, mac_role, macos_tree,
};
pub use role::{Role, mapped_role};
pub use snapshot::{
    Attribute, Display, NodeFacts, Snapshot, SnapshotError, SnapshotNode, SnapshotProjection,
    TextTransform, Visibility,
};
pub use tree::{
    AccessibleNode, Invalid, States, Toggle, accessibility_tree, computed_role_of, panel_json,
};

/// `AccName` 1.2 §4.1 accessible name computation for any snapshot node.
///
/// This computes the name from the snapshot even when the node itself is
/// ignored in [`accessibility_tree`] (for example a `generic` container with
/// author-provided naming). Hidden nodes contribute nothing unless referenced
/// by the computation. Returns `None` when `id` is not in `snapshot`.
#[must_use]
pub fn accessible_name_of(snapshot: &Snapshot, id: u32) -> Option<String> {
    let forest = snapshot::Forest::index(snapshot);
    forest
        .node(id)
        .map(|_| name::accessible_name(&forest, id).text)
}

#[cfg(test)]
mod tests {
    use super::{
        Attribute, Role, Snapshot, SnapshotError, SnapshotNode, accessibility_tree, mapped_role,
        panel_json,
    };

    fn attribute(name: &str, value: &str) -> Attribute {
        Attribute {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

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
                .map(|(name, value)| attribute(name, value))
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

    fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<super::AccessibleNode> {
        let snapshot = Snapshot::new(nodes);
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => accessibility_tree(&snapshot),
            Err(_) => Vec::new(),
        }
    }

    fn outline(nodes: Vec<SnapshotNode>) -> Vec<(u32, Role, String)> {
        let mut flat = Vec::new();
        let mut pending: Vec<super::AccessibleNode> = tree_of(nodes).into_iter().rev().collect();
        while let Some(node) = pending.pop() {
            flat.push((node.id, node.role, node.name.clone()));
            for child in node.children.into_iter().rev() {
                pending.push(child);
            }
        }
        flat
    }

    fn one_name(nodes: Vec<SnapshotNode>) -> String {
        let tree = tree_of(nodes);
        assert_eq!(tree.len(), 1, "expected exactly one tree root");
        tree[0].name.clone()
    }

    fn find(tree: &[super::AccessibleNode], id: u32) -> Option<&super::AccessibleNode> {
        let mut pending: Vec<&super::AccessibleNode> = tree.iter().collect();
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

    fn precedence_nodes() -> Vec<SnapshotNode> {
        vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "label", &[("for", "save")]),
            text(3, 2, "From label"),
            element(
                4,
                Some(1),
                "button",
                &[("id", "save"), ("aria-label", "From aria")],
            ),
            text(5, 4, "From contents"),
            element(6, Some(1), "span", &[("id", "by")]),
            text(7, 6, "From"),
            element(41, Some(1), "span", &[("id", "by2")]),
            text(42, 41, "labelledby"),
            element(8, Some(1), "label", &[("for", "both")]),
            text(9, 8, "Native"),
            element(
                10,
                Some(1),
                "button",
                &[
                    ("id", "both"),
                    ("aria-labelledby", "by by2"),
                    ("aria-label", "Aria"),
                ],
            ),
            text(11, 10, "Inside"),
            element(
                12,
                Some(1),
                "button",
                &[("aria-labelledby", "missing"), ("aria-label", "Fallback")],
            ),
            element(13, Some(1), "label", &[("for", "only")]),
            text(14, 13, "Outside"),
            element(15, Some(1), "button", &[("id", "only")]),
            text(16, 15, "Inside"),
        ]
    }

    fn content_nodes() -> Vec<SnapshotNode> {
        vec![
            element(17, Some(1), "a", &[("href", "/home")]),
            text(18, 17, "Home"),
            element(19, Some(1), "h2", &[]),
            text(20, 19, "Section"),
            element(21, Some(1), "button", &[]),
            text(22, 21, "Press"),
            element(23, Some(1), "input", &[("id", "q"), ("type", "text")]),
            element(24, Some(1), "label", &[("for", "q")]),
            text(25, 24, "Query"),
            element(26, Some(1), "img", &[("alt", "Logo")]),
            element(
                27,
                Some(1),
                "span",
                &[("role", "button"), ("aria-label", "Close")],
            ),
            text(28, 27, "x"),
            element(
                29,
                Some(1),
                "div",
                &[("role", "heading"), ("aria-level", "3")],
            ),
            text(30, 29, "Topic"),
            element(31, Some(1), "h1", &[("role", "button")]),
            text(32, 31, "Act"),
            element(33, Some(1), "label", &[]),
            text(34, 33, "Wrap "),
            element(35, Some(33), "button", &[]),
            text(36, 35, "Go"),
            element(37, Some(1), "button", &[("aria-label", "  Save\nfile  ")]),
            element(38, Some(1), "img", &[("alt", "")]),
            element(39, Some(1), "a", &[]),
            text(40, 39, "Not a link"),
            element(43, Some(1), "button", &[("aria-label", "say \"hi\"")]),
        ]
    }

    fn reference_nodes() -> Vec<SnapshotNode> {
        vec![
            element(44, Some(1), "span", &[("id", "file")]),
            text(45, 44, "Notes"),
            element(
                46,
                Some(1),
                "span",
                &[
                    ("id", "del"),
                    ("role", "button"),
                    ("aria-label", "Delete"),
                    ("aria-labelledby", "del file"),
                ],
            ),
            element(60, Some(1), "span", &[("id", "el3")]),
            text(63, 60, "hello"),
            element(
                61,
                Some(1),
                "button",
                &[("id", "el1"), ("aria-labelledby", "el3")],
            ),
            element(62, Some(1), "button", &[("aria-labelledby", "el1")]),
            element(70, Some(1), "button", &[("aria-labelledby", "hid")]),
            element(
                71,
                Some(1),
                "span",
                &[("id", "hid"), ("aria-hidden", "true")],
            ),
            element(72, Some(71), "span", &[("aria-hidden", "true")]),
            text(73, 72, "hello"),
            element(74, Some(1), "button", &[("aria-labelledby", "vis")]),
            element(75, Some(1), "span", &[("id", "vis")]),
            element(76, Some(75), "span", &[("aria-hidden", "true")]),
            text(77, 76, "secret"),
            element(
                78,
                Some(1),
                "img",
                &[("alt", "Logo"), ("aria-label", "Mark")],
            ),
        ]
    }

    fn sample() -> Vec<SnapshotNode> {
        let mut nodes = precedence_nodes();
        nodes.extend(content_nodes());
        nodes.extend(reference_nodes());
        nodes
    }

    #[test]
    fn snapshot_names_follow_accname_order() -> Result<(), String> {
        let snapshot = Snapshot::new(sample()).map_err(|error| error.to_string())?;
        let tree = accessibility_tree(&snapshot);
        let outline: Vec<(u32, Role, String)> = tree
            .iter()
            .map(|node| (node.id, node.role, node.name.clone()))
            .collect();
        assert_eq!(
            outline,
            vec![
                (4, Role::Button, "From aria".to_owned()),
                (10, Role::Button, "From labelledby".to_owned()),
                (12, Role::Button, "Fallback".to_owned()),
                (15, Role::Button, "Outside".to_owned()),
                (17, Role::Link, "Home".to_owned()),
                (19, Role::Heading { level: 2 }, "Section".to_owned()),
                (21, Role::Button, "Press".to_owned()),
                (23, Role::Textbox, "Query".to_owned()),
                (26, Role::Image, "Logo".to_owned()),
                (27, Role::Button, "Close".to_owned()),
                (29, Role::Heading { level: 3 }, "Topic".to_owned()),
                (31, Role::Button, "Act".to_owned()),
                // HTML-AAM §4.1.4: the encapsulated button's subtree is
                // excluded from the label-derived name.
                (35, Role::Button, "Wrap".to_owned()),
                (37, Role::Button, "Save file".to_owned()),
                (43, Role::Button, "say \"hi\"".to_owned()),
                (46, Role::Button, "Delete Notes".to_owned()),
                (61, Role::Button, "hello".to_owned()),
                (62, Role::Button, String::new()),
                (70, Role::Button, "hello".to_owned()),
                (74, Role::Button, String::new()),
                (78, Role::Image, "Mark".to_owned()),
            ]
        );
        let json = panel_json(&tree);
        assert!(json.contains("\"id\":19,\"role\":\"heading\",\"name\":\"Section\""));
        assert!(json.contains("\"name\":\"say \\\"hi\\\"\""));
        Ok(())
    }

    #[test]
    fn role_map_covers_native_controls() {
        let password = element(1, None, "input", &[("type", "password")]);
        let submit = element(1, None, "input", &[("type", "submit")]);
        let anchor = element(1, None, "a", &[]);
        let presentational = element(1, None, "img", &[("role", "presentation")]);
        assert_eq!(mapped_role(&password), Some(Role::Textbox));
        assert_eq!(mapped_role(&submit), Some(Role::Button));
        assert_eq!(mapped_role(&anchor), None);
        assert_eq!(mapped_role(&presentational), None);
    }

    #[test]
    fn snapshot_rejects_bad_structure() {
        let duplicate = Snapshot::new(vec![
            element(1, None, "button", &[]),
            element(1, None, "a", &[("href", "/")]),
        ]);
        assert_eq!(duplicate, Err(SnapshotError::DuplicateId(1)));
        let missing = Snapshot::new(vec![element(2, Some(9), "button", &[])]);
        assert_eq!(
            missing,
            Err(SnapshotError::MissingParent { node: 2, parent: 9 })
        );
        let reserved = Snapshot::new(vec![element(0, None, "button", &[])]);
        assert_eq!(reserved, Err(SnapshotError::ReservedId));
        let cycle = Snapshot::new(vec![
            element(1, Some(2), "div", &[]),
            element(2, Some(1), "div", &[]),
        ]);
        assert!(matches!(cycle, Err(SnapshotError::Cycle(_))));
    }

    #[test]
    fn deep_acyclic_snapshot_is_named() -> Result<(), String> {
        let mut nodes = vec![element(1, None, "button", &[])];
        for id in 2..=2048 {
            nodes.push(element(id, Some(id - 1), "span", &[]));
        }
        nodes.push(text(3000, 2048, "Deep"));
        let snapshot = Snapshot::new(nodes).map_err(|error| error.to_string())?;
        let tree = accessibility_tree(&snapshot);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].id, 1);
        assert_eq!(tree[0].role, Role::Button);
        assert_eq!(tree[0].name, "Deep");
        Ok(())
    }

    // --- Input type role mappings (HTML-AAM §3 input rows) ---

    #[test]
    fn input_type_roles() {
        let cases = [
            ("checkbox", Some(Role::Checkbox)),
            ("radio", Some(Role::Radio)),
            ("range", Some(Role::Slider)),
            ("number", Some(Role::SpinButton)),
            ("search", Some(Role::Searchbox)),
            ("email", Some(Role::Textbox)),
            ("tel", Some(Role::Textbox)),
            ("url", Some(Role::Textbox)),
            ("reset", Some(Role::Button)),
            ("image", Some(Role::Button)),
            ("hidden", None),
            ("date", None),
            ("file", None),
        ];
        for (kind, expected) in cases {
            let input = element(1, None, "input", &[("type", kind)]);
            assert_eq!(mapped_role(&input), expected, "type={kind}");
        }
        // HTML §4.10.5.1.2: missing, empty, or invalid type is the Text state.
        assert_eq!(
            mapped_role(&element(1, None, "input", &[])),
            Some(Role::Textbox)
        );
        assert_eq!(
            mapped_role(&element(1, None, "input", &[("type", "")])),
            Some(Role::Textbox)
        );
        assert_eq!(
            mapped_role(&element(1, None, "input", &[("type", "bogus")])),
            Some(Role::Textbox)
        );
    }

    #[test]
    fn textarea_is_textbox() {
        let area = element(1, None, "textarea", &[]);
        assert_eq!(mapped_role(&area), Some(Role::Textbox));
    }

    #[test]
    fn select_roles_depend_on_rendering() {
        let dropdown = element(1, None, "select", &[]);
        assert_eq!(mapped_role(&dropdown), Some(Role::Combobox));
        let multiple = element(1, None, "select", &[("multiple", "")]);
        assert_eq!(mapped_role(&multiple), Some(Role::Listbox));
        let sized = element(1, None, "select", &[("size", "4")]);
        assert_eq!(mapped_role(&sized), Some(Role::Listbox));
        let size_one = element(1, None, "select", &[("size", "1")]);
        assert_eq!(mapped_role(&size_one), Some(Role::Combobox));
    }

    #[test]
    fn table_list_and_landmark_roles() {
        let cases: Vec<(&str, Option<Role>)> = vec![
            ("table", Some(Role::Table)),
            ("tr", Some(Role::Row)),
            ("td", Some(Role::Cell)),
            ("thead", Some(Role::RowGroup)),
            ("tbody", Some(Role::RowGroup)),
            ("caption", Some(Role::Caption)),
            ("ul", Some(Role::List)),
            ("ol", Some(Role::List)),
            ("li", Some(Role::ListItem)),
            ("nav", Some(Role::Navigation)),
            ("main", Some(Role::Main)),
            ("fieldset", Some(Role::Group)),
            ("hr", Some(Role::Separator)),
            ("output", Some(Role::Status)),
            ("progress", Some(Role::Progressbar)),
            ("meter", Some(Role::Meter)),
            ("dialog", Some(Role::Dialog)),
            ("article", Some(Role::Article)),
            ("figure", Some(Role::Figure)),
            ("option", Some(Role::Option)),
            ("div", None),
            ("span", None),
            ("p", Some(Role::Paragraph)),
        ];
        for (local, expected) in cases {
            let node = element(1, None, local, &[]);
            assert_eq!(mapped_role(&node), expected, "element {local}");
        }
        let th_col = element(1, None, "th", &[("scope", "col")]);
        assert_eq!(mapped_role(&th_col), Some(Role::ColumnHeader));
        let th_row = element(1, None, "th", &[("scope", "row")]);
        assert_eq!(mapped_role(&th_row), Some(Role::RowHeader));
        let th_auto = element(1, None, "th", &[]);
        assert_eq!(mapped_role(&th_auto), Some(Role::ColumnHeader));
    }

    #[test]
    fn explicit_role_tokens_expand() {
        let cases = [
            ("checkbox", Role::Checkbox),
            ("radio", Role::Radio),
            ("combobox", Role::Combobox),
            ("listbox", Role::Listbox),
            ("option", Role::Option),
            ("slider", Role::Slider),
            ("spinbutton", Role::SpinButton),
            ("list", Role::List),
            ("listitem", Role::ListItem),
            ("table", Role::Table),
            ("row", Role::Row),
            ("cell", Role::Cell),
            ("columnheader", Role::ColumnHeader),
            ("rowheader", Role::RowHeader),
            ("navigation", Role::Navigation),
            ("main", Role::Main),
            ("region", Role::Region),
            ("search", Role::Search),
            ("status", Role::Status),
            ("separator", Role::Separator),
        ];
        for (token, expected) in cases {
            let node = element(1, None, "div", &[("role", token)]);
            assert_eq!(mapped_role(&node), Some(expected), "role={token}");
        }
        // The first recognized token wins; unrecognized tokens are skipped.
        let fallback = element(1, None, "div", &[("role", "bogus button")]);
        assert_eq!(mapped_role(&fallback), Some(Role::Button));
    }

    // --- HTML-AAM host label sources ---

    #[test]
    fn fieldset_name_comes_from_first_legend() {
        let name = one_name(vec![
            element(1, None, "fieldset", &[]),
            element(2, Some(1), "legend", &[]),
            text(3, 2, "fieldset legend label"),
            element(4, Some(1), "input", &[("type", "text")]),
        ]);
        assert_eq!(name, "fieldset legend label");
    }

    #[test]
    fn table_name_comes_from_caption_and_cells_have_no_content_names() {
        let tree = tree_of(vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "caption", &[]),
            text(3, 2, "table caption label"),
            element(4, Some(1), "tr", &[]),
            element(5, Some(4), "th", &[]),
            text(6, 5, "heading cell"),
            element(7, Some(4), "td", &[]),
            text(8, 7, "data cell"),
        ]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].role, Role::Table);
        assert_eq!(tree[0].name, "table caption label");
        // HTML-AAM §4.1.12: tr/td/th have no name from their subtree.
        let row = tree[0].children.iter().find(|node| node.role == Role::Row);
        assert!(row.is_some(), "table has a row");
        let Some(row) = row else { return };
        assert_eq!(row.name, "");
        assert_eq!(row.children[0].role, Role::ColumnHeader);
        assert_eq!(row.children[0].name, "");
        assert_eq!(row.children[1].role, Role::Cell);
    }

    #[test]
    fn input_button_family_uses_value() {
        for kind in ["button", "submit", "reset"] {
            let name = one_name(vec![element(
                1,
                None,
                "input",
                &[("type", kind), ("value", "go")],
            )]);
            assert_eq!(name, "go", "type={kind}");
        }
    }

    #[test]
    fn input_image_uses_nonempty_alt_then_title() {
        let name = one_name(vec![element(
            1,
            None,
            "input",
            &[("type", "image"), ("alt", "image input label")],
        )]);
        assert_eq!(name, "image input label");
        // Unlike img, an empty alt falls through to title (HTML-AAM §4.1.3).
        let titled = one_name(vec![element(
            1,
            None,
            "input",
            &[("type", "image"), ("alt", ""), ("title", "titled")],
        )]);
        assert_eq!(titled, "titled");
    }

    #[test]
    fn text_input_falls_through_title_then_placeholder() {
        let titled = one_name(vec![element(
            1,
            None,
            "input",
            &[
                ("type", "text"),
                ("title", "title"),
                ("placeholder", "placeholder"),
            ],
        )]);
        assert_eq!(titled, "title");
        let placeholder = one_name(vec![element(
            1,
            None,
            "input",
            &[("type", "text"), ("placeholder", "placeholder")],
        )]);
        assert_eq!(placeholder, "placeholder");
        let aria_placeholder = one_name(vec![element(
            1,
            None,
            "input",
            &[("type", "text"), ("aria-placeholder", "aria placeholder")],
        )]);
        assert_eq!(aria_placeholder, "aria placeholder");
        // placeholder beats aria-placeholder (HTML-AAM §4.1.1).
        let both = one_name(vec![element(
            1,
            None,
            "input",
            &[
                ("type", "text"),
                ("placeholder", "placeholder"),
                ("aria-placeholder", "aria placeholder"),
            ],
        )]);
        assert_eq!(both, "placeholder");
    }

    #[test]
    fn checkbox_and_radio_use_label_then_title() {
        let nodes = vec![
            element(1, None, "label", &[("for", "cb")]),
            text(2, 1, "checkbox label"),
            element(
                3,
                None,
                "input",
                &[("id", "cb"), ("type", "checkbox"), ("value", "ignored")],
            ),
        ];
        let outline = outline(nodes);
        assert_eq!(
            outline,
            vec![(3, Role::Checkbox, "checkbox label".to_owned())]
        );
        let titled = one_name(vec![element(
            1,
            None,
            "input",
            &[("type", "radio"), ("title", "title")],
        )]);
        assert_eq!(titled, "title");
    }

    #[test]
    fn multiple_labels_concatenate_in_dom_order() {
        let name = one_name(vec![
            element(1, None, "label", &[("for", "multi")]),
            text(2, 1, "textfield label 1"),
            element(3, None, "label", &[("for", "multi")]),
            text(4, 3, "textfield label 2"),
            element(5, None, "input", &[("id", "multi"), ("type", "text")]),
        ]);
        assert_eq!(name, "textfield label 1 textfield label 2");
    }

    #[test]
    fn encapsulation_excludes_own_value_but_includes_other_controls() {
        // WPT comp_host_language_label: the encapsulated input's own value
        // never joins the name.
        let name = one_name(vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "text"), ("value", "test")]),
            text(3, 1, "textfield label with non-empty value"),
        ]);
        assert_eq!(name, "textfield label with non-empty value");
    }

    #[test]
    fn embedded_control_values_join_label_text() {
        // WPT comp_embedded_control: "Flash the screen 3 times".
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "input",
                &[
                    ("type", "text"),
                    ("value", "3"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 1, " times"),
        ];
        let tree = tree_of(nodes);
        let checkbox = tree.iter().find(|node| node.role == Role::Checkbox);
        let textbox = tree.iter().find(|node| node.role == Role::Textbox);
        assert!(checkbox.is_some() && textbox.is_some(), "tree: {tree:?}");
        // The embedded input contributes its value, not its aria-label...
        assert_eq!(
            checkbox.map(|node| node.name.as_str()),
            Some("Flash the screen 3 times")
        );
        // ...but its own name is still the aria-label.
        assert_eq!(
            textbox.map(|node| node.name.as_str()),
            Some("number of times")
        );
    }

    #[test]
    fn embedded_select_contributes_chosen_option() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[]),
            element(5, Some(4), "option", &[]),
            text(6, 5, "1"),
            element(7, Some(4), "option", &[("selected", "")]),
            text(8, 7, "3"),
            text(9, 1, " times"),
        ];
        let tree = tree_of(nodes);
        let checkbox = tree.iter().find(|node| node.role == Role::Checkbox);
        assert_eq!(
            checkbox.map(|node| node.name.as_str()),
            Some("Flash the screen 3 times")
        );
    }

    #[test]
    fn embedded_range_uses_valuetext_valuenow_then_value() {
        for (attrs, expected) in [
            (
                vec![
                    ("type", "range"),
                    ("min", "1"),
                    ("max", "5"),
                    ("value", "3"),
                ],
                "Flash the screen 3 times",
            ),
            (
                vec![
                    ("role", "slider"),
                    ("aria-valuenow", "3"),
                    ("aria-valuetext", "three"),
                ],
                "Flash the screen three times",
            ),
            (
                vec![("role", "spinbutton"), ("aria-valuenow", "3")],
                "Flash the screen 3 times",
            ),
        ] {
            let owned: Vec<(&str, &str)> = attrs;
            let nodes = vec![
                element(1, None, "label", &[]),
                element(2, Some(1), "input", &[("type", "checkbox")]),
                text(3, 1, "Flash the screen "),
                element(4, Some(1), "input", &owned),
                text(5, 1, " times"),
            ];
            let tree = tree_of(nodes);
            let checkbox = tree.iter().find(|node| node.role == Role::Checkbox);
            assert_eq!(
                checkbox.map(|node| node.name.as_str()),
                Some(expected),
                "attrs: {owned:?}"
            );
        }
    }

    #[test]
    fn encapsulated_select_excludes_its_option_text() {
        // WPT comp_host_language_label select encapsulation.
        let nodes = vec![
            element(1, None, "label", &[]),
            text(2, 1, "select label "),
            element(3, Some(1), "select", &[]),
            element(4, Some(3), "option", &[]),
            text(5, 4, "foo"),
        ];
        let tree = tree_of(nodes);
        let select = tree.iter().find(|node| node.role == Role::Combobox);
        assert_eq!(select.map(|node| node.name.as_str()), Some("select label"));
    }

    #[test]
    fn textarea_name_never_includes_its_contents() {
        let nodes = vec![
            element(1, None, "label", &[("for", "ta")]),
            text(2, 1, "textarea label"),
            element(3, None, "textarea", &[("id", "ta")]),
            text(4, 3, "the initial value"),
        ];
        let tree = tree_of(nodes);
        let area = tree.iter().find(|node| node.role == Role::Textbox);
        assert_eq!(area.map(|node| node.name.as_str()), Some("textarea label"));
    }

    // --- AccName traversal semantics ---

    #[test]
    fn nested_link_aria_label_wins_in_content_recursion() {
        // WPT comp_name_from_content: nested link using aria-label.
        let name = one_name(vec![
            element(1, None, "h3", &[]),
            text(2, 1, "heading "),
            element(
                3,
                Some(1),
                "a",
                &[("href", "#"), ("aria-label", "link aria-label")],
            ),
            text(4, 3, "ignored link text"),
            text(5, 1, " heading"),
        ]);
        assert_eq!(name, "heading link aria-label heading");
    }

    #[test]
    fn nested_reference_is_followed_in_content_recursion() {
        // WPT comp_name_from_content: nested link using aria-labelledby.
        let tree = tree_of(vec![
            element(1, None, "h3", &[]),
            text(2, 1, "heading "),
            element(
                3,
                Some(1),
                "a",
                &[("href", "#"), ("aria-labelledby", "imgref")],
            ),
            text(4, 3, "ignored"),
            element(5, None, "img", &[("id", "imgref"), ("alt", "image")]),
            text(6, 1, " heading"),
        ]);
        assert_eq!(
            find(&tree, 1).map(|node| node.name.as_str()),
            Some("heading image heading"),
            "tree: {tree:?}"
        );
    }

    #[test]
    fn self_reference_uses_aria_label_then_other_refs() {
        // AccName example 5.
        let tree = tree_of(vec![
            element(1, None, "a", &[("id", "file_row1"), ("href", "#")]),
            text(2, 1, "Documentation.pdf"),
            element(
                3,
                None,
                "span",
                &[
                    ("role", "button"),
                    ("id", "del_row1"),
                    ("aria-label", "Delete"),
                    ("aria-labelledby", "del_row1 file_row1"),
                ],
            ),
        ]);
        assert_eq!(
            find(&tree, 3).map(|node| node.name.as_str()),
            Some("Delete Documentation.pdf")
        );
    }

    #[test]
    fn reference_cycles_terminate() {
        // Mutual host-label hopping must terminate.
        let tree = tree_of(vec![
            element(1, None, "label", &[("for", "y"), ("id", "l1")]),
            text(2, 1, "A "),
            element(3, Some(1), "input", &[("id", "x"), ("type", "checkbox")]),
            element(4, None, "label", &[("for", "x"), ("id", "l2")]),
            text(5, 4, "B "),
            element(6, Some(4), "input", &[("id", "y"), ("type", "checkbox")]),
        ]);
        // Termination is the assertion: the machine returns at all.
        let _ = &tree;
        // Self-referencing aria-labelledby on the root terminates.
        let selfref = tree_of(vec![
            element(1, None, "button", &[("id", "b"), ("aria-labelledby", "b")]),
            text(2, 1, "self contents"),
        ]);
        assert_eq!(
            find(&selfref, 1).map(|node| node.name.as_str()),
            Some("self contents"),
            "tree: {selfref:?}"
        );
    }

    #[test]
    fn whitespace_is_collapsed_and_trimmed() {
        let name = one_name(vec![
            element(1, None, "button", &[]),
            text(2, 1, "  padded\t\ntext  "),
            element(3, Some(1), "span", &[]),
            text(4, 3, "\u{000c}more\r\n space   here "),
        ]);
        assert_eq!(name, "padded text more space here");
    }

    #[test]
    fn hidden_subtrees_leave_the_tree() {
        let tree = tree_of(vec![
            element(1, None, "button", &[("aria-hidden", "true")]),
            text(2, 1, "gone"),
            element(3, None, "div", &[]),
            element(4, Some(3), "button", &[("hidden", "")]),
            text(5, 4, "also gone"),
            element(6, None, "button", &[]),
            text(7, 6, "visible"),
        ]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].name, "visible");
    }

    #[test]
    fn aria_hidden_false_does_not_unhide_descendants() {
        let tree = tree_of(vec![
            element(1, None, "div", &[("aria-hidden", "true")]),
            element(2, Some(1), "button", &[("aria-hidden", "false")]),
            text(3, 2, "still hidden"),
        ]);
        assert!(tree.is_empty(), "tree: {tree:?}");
    }

    #[test]
    fn name_from_content_needs_no_spaces_added() {
        let name = one_name(vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[]),
            text(3, 2, "one"),
            text(4, 1, " "),
            element(5, Some(1), "span", &[]),
            text(6, 5, "two"),
        ]);
        assert_eq!(name, "one two");
    }

    #[test]
    fn img_rules_terminal_alt_and_title() {
        // alt wins over title, even for interior whitespace handling.
        let name = one_name(vec![element(
            1,
            None,
            "img",
            &[("alt", "foo\nbar"), ("title", "ignored")],
        )]);
        assert_eq!(name, "foo bar");
        // No alt: title is used.
        let titled = one_name(vec![element(1, None, "img", &[("title", "title")])]);
        assert_eq!(titled, "title");
        // Whitespace-only alt is presentational: no tree node.
        assert_eq!(
            tree_of(vec![element(1, None, "img", &[("alt", "  ")])]).len(),
            0
        );
    }

    #[test]
    fn img_figure_figcaption_fallback() {
        let tree = tree_of(vec![
            element(1, None, "figure", &[]),
            element(2, Some(1), "img", &[("src", "a.png")]),
            element(3, Some(1), "figcaption", &[]),
            text(4, 3, "caption text"),
        ]);
        assert_eq!(
            find(&tree, 2).map(|node| node.name.as_str()),
            Some("caption text"),
            "tree: {tree:?}"
        );
        // Other non-whitespace content blocks the figcaption rule.
        let blocked = tree_of(vec![
            element(1, None, "figure", &[]),
            element(2, Some(1), "img", &[("src", "a.png")]),
            text(5, 1, "other content"),
            element(3, Some(1), "figcaption", &[]),
            text(4, 3, "caption text"),
        ]);
        let img = find(&blocked, 2);
        assert_eq!(
            img.map(|node| node.name.as_str()),
            Some(""),
            "tree: {blocked:?}"
        );
    }

    // --- Landmark scoping and conditional roles ---

    #[test]
    fn header_footer_scope_to_body_and_sections() {
        let tree = tree_of(vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "header", &[]),
            element(3, Some(2), "nav", &[]),
            element(4, Some(1), "article", &[]),
            element(5, Some(4), "header", &[]),
            element(6, Some(4), "footer", &[]),
            element(7, Some(1), "footer", &[]),
        ]);
        let mut roles = Vec::new();
        let mut pending: Vec<&super::AccessibleNode> = tree.iter().collect();
        while let Some(node) = pending.pop() {
            roles.push(node.role);
            for child in &node.children {
                pending.push(child);
            }
        }
        assert!(roles.contains(&Role::Banner), "roles: {roles:?}");
        assert!(roles.contains(&Role::ContentInfo), "roles: {roles:?}");
        assert!(roles.contains(&Role::SectionHeader), "roles: {roles:?}");
        assert!(roles.contains(&Role::SectionFooter), "roles: {roles:?}");
    }

    #[test]
    fn section_and_form_need_names_for_landmarks() {
        // Unnamed section and form flatten; named ones keep their roles.
        let tree = tree_of(vec![
            element(1, None, "section", &[]),
            element(2, Some(1), "h2", &[]),
            text(3, 2, "inner"),
            element(4, None, "section", &[("aria-label", "named")]),
            element(5, None, "form", &[]),
            element(6, None, "form", &[("aria-labelledby", "fl")]),
            element(7, None, "span", &[("id", "fl")]),
            text(8, 7, "form name"),
        ]);
        let roles: Vec<(u32, Role)> = tree.iter().map(|node| (node.id, node.role)).collect();
        assert!(!roles.iter().any(|(id, _)| *id == 1), "roles: {roles:?}");
        assert!(roles.contains(&(4, Role::Region)), "roles: {roles:?}");
        assert!(!roles.iter().any(|(id, _)| *id == 5), "roles: {roles:?}");
        assert!(roles.contains(&(6, Role::Form)), "roles: {roles:?}");
    }

    #[test]
    fn aside_scoping_rules() {
        // aside at body level is always complementary.
        let body = tree_of(vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "aside", &[]),
        ]);
        assert_eq!(body.len(), 1);
        assert_eq!(body[0].role, Role::Complementary);
        // aside inside sectioning content is complementary only when named.
        let scoped = tree_of(vec![
            element(1, None, "article", &[]),
            element(2, Some(1), "aside", &[]),
        ]);
        assert!(find(&scoped, 2).is_none(), "tree: {scoped:?}");
        let named = tree_of(vec![
            element(1, None, "article", &[]),
            element(2, Some(1), "aside", &[("aria-label", "related")]),
        ]);
        assert_eq!(
            find(&named, 2).map(|node| node.role),
            Some(Role::Complementary),
            "tree: {named:?}"
        );
    }

    // --- Description computation (AccName §4.2) ---

    #[test]
    fn describedby_description_and_title_precedence() {
        let tree = tree_of(vec![
            element(1, None, "button", &[("aria-describedby", "hint")]),
            text(2, 1, "Save"),
            element(3, None, "span", &[("id", "hint")]),
            text(4, 3, "Writes the file"),
            element(5, None, "button", &[("aria-description", "Direct")]),
            text(6, 5, "Open"),
            element(
                7,
                None,
                "input",
                &[
                    ("type", "text"),
                    ("title", "tooltip"),
                    ("aria-description", "wins"),
                ],
            ),
        ]);
        let by_id = |id: u32| tree.iter().find(|node| node.id == id);
        assert_eq!(
            by_id(1).map(|node| node.description.as_str()),
            Some("Writes the file")
        );
        assert_eq!(
            by_id(5).map(|node| node.description.as_str()),
            Some("Direct")
        );
        assert_eq!(by_id(7).map(|node| node.description.as_str()), Some("wins"));
    }

    #[test]
    fn title_is_description_only_when_not_the_name() {
        // title becomes the name, so no description.
        let tree = tree_of(vec![element(
            1,
            None,
            "input",
            &[("type", "checkbox"), ("title", "tip")],
        )]);
        assert_eq!(tree[0].name, "tip");
        assert_eq!(tree[0].description, "");
        // Name from contents means title is free for the description.
        let tree = tree_of(vec![
            element(1, None, "button", &[("title", "tip")]),
            text(2, 1, "contents"),
        ]);
        assert_eq!(tree[0].name, "contents");
        assert_eq!(tree[0].description, "tip");
    }

    #[test]
    fn describedby_references_hidden_nodes() {
        let tree = tree_of(vec![
            element(1, None, "button", &[("aria-describedby", "h")]),
            text(2, 1, "x"),
            element(3, None, "span", &[("id", "h"), ("hidden", "")]),
            text(4, 3, "hidden hint"),
        ]);
        assert_eq!(tree[0].description, "hidden hint");
    }

    // --- JSON panel ---

    #[test]
    fn panel_json_includes_description_and_escapes() {
        let tree = tree_of(vec![element(
            1,
            None,
            "button",
            &[("aria-label", "a\"b"), ("aria-description", "c\nd")],
        )]);
        let json = panel_json(&tree);
        assert!(json.contains("\"role\":\"button\""), "{json}");
        assert!(json.contains("\"name\":\"a\\\"b\""), "{json}");
        assert!(json.contains("\"description\":\"c d\""), "{json}");
        assert!(json.contains("\"level\":0"), "{json}");
    }

    #[test]
    fn datalist_turns_text_input_into_combobox_only_when_present() {
        // With a matching datalist the input is a combobox (HTML-AAM
        // el-input-text "with a suggestions source element").
        let tree = tree_of(vec![
            element(1, None, "input", &[("type", "text"), ("list", "dl")]),
            element(2, None, "datalist", &[("id", "dl")]),
            element(3, Some(2), "option", &[("value", "x")]),
        ]);
        assert_eq!(tree[0].role, Role::Combobox);
        // Without one it stays a textbox.
        let plain = tree_of(vec![element(
            1,
            None,
            "input",
            &[("type", "text"), ("list", "dl")],
        )]);
        assert_eq!(plain[0].role, Role::Textbox);
    }

    #[test]
    fn caption_name_is_prohibited() {
        // WAI-ARIA 1.2 §5.2.8.6: caption cannot be named at the root.
        let tree = tree_of(vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "caption", &[("aria-label", "ignored")]),
            text(3, 2, "contents"),
        ]);
        let caption = tree[0]
            .children
            .iter()
            .find(|node| node.role == Role::Caption);
        assert_eq!(caption.map(|node| node.name.as_str()), Some(""));
    }

    #[test]
    fn button_with_empty_contents_falls_to_title() {
        let tree = tree_of(vec![element(1, None, "button", &[("title", "tip")])]);
        assert_eq!(tree[0].name, "tip");
        // A whitespace-only label does not block the content fallback.
        let tree = tree_of(vec![
            element(1, None, "label", &[("for", "b")]),
            text(2, 1, "   "),
            element(3, None, "button", &[("id", "b")]),
            text(4, 3, "contents"),
        ]);
        assert_eq!(tree[0].name, "contents");
    }

    #[test]
    fn describedby_joins_references_in_order() {
        let tree = tree_of(vec![
            element(1, None, "button", &[("aria-describedby", "d1 d2")]),
            text(2, 1, "x"),
            element(3, None, "span", &[("id", "d1")]),
            text(4, 3, "first"),
            element(5, None, "span", &[("id", "d2")]),
            text(6, 5, "second"),
        ]);
        assert_eq!(tree[0].description, "first second");
    }

    #[test]
    fn list_structure_nests_items() {
        let tree = tree_of(vec![
            element(1, None, "ul", &[]),
            element(2, Some(1), "li", &[]),
            text(3, 2, "one"),
            element(4, Some(1), "li", &[]),
            text(5, 4, "two"),
        ]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].role, Role::List);
        assert_eq!(tree[0].children.len(), 2);
        assert_eq!(tree[0].children[0].role, Role::ListItem);
        // listitem takes name from contents is not in ARIA; contents are
        // still traversed for the tree but the item itself is unnamed.
    }

    #[test]
    fn heading_levels_map_from_tags() {
        for (tag, level) in [("h1", 1), ("h4", 4), ("h6", 6)] {
            let node = element(1, None, tag, &[]);
            assert_eq!(mapped_role(&node), Some(Role::Heading { level }), "{tag}");
        }
        // aria-level overrides the role=heading default of 2.
        let node = element(1, None, "div", &[("role", "heading")]);
        assert_eq!(mapped_role(&node), Some(Role::Heading { level: 2 }));
        let node = element(1, None, "div", &[("role", "heading"), ("aria-level", "5")]);
        assert_eq!(mapped_role(&node), Some(Role::Heading { level: 5 }));
        let node = element(1, None, "div", &[("role", "heading"), ("aria-level", "0")]);
        assert_eq!(mapped_role(&node), Some(Role::Heading { level: 2 }));
    }

    #[test]
    fn empty_alt_inside_content_contributes_nothing() {
        let name = one_name(vec![
            element(1, None, "button", &[]),
            text(2, 1, "one "),
            element(3, Some(1), "img", &[("alt", "")]),
            text(4, 1, " two"),
        ]);
        assert_eq!(name, "one two");
        // and non-empty alt contributes in content recursion
        let name = one_name(vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[]),
            text(3, 2, "one "),
            element(4, Some(1), "img", &[("alt", "two")]),
            text(5, 1, " three"),
        ]);
        assert_eq!(name, "one two three");
    }

    #[test]
    fn multiple_select_embedded_value_concatenates_chosen_options() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Pick "),
            element(4, Some(1), "select", &[("multiple", "")]),
            element(5, Some(4), "option", &[("selected", "")]),
            text(6, 5, "a"),
            element(7, Some(4), "option", &[("selected", "")]),
            text(8, 7, "b"),
        ];
        let tree = tree_of(nodes);
        let checkbox = tree.iter().find(|node| node.role == Role::Checkbox);
        assert_eq!(
            checkbox.map(|node| node.name.as_str()),
            Some("Pick a b"),
            "tree: {tree:?}"
        );
    }
}
