#![forbid(unsafe_code)]

//! Accessibility tree computed from an explicit snapshot.
//!
//! Spec: Aux Engine SPEC §19, `AccName` 1.2 §4.3.2, and HTML-AAM roles for
//! button, link, heading, textbox, and image.
//!
//! The `AppKit` `NSAccessibility` bridge is absent. A live adapter needs
//! `Objective-C` FFI and a logged-in GUI session; this crate stays Tier 0.
//! `AT-SPI`, OOPIF stitching, text ranges, and live regions are absent.

mod name;
mod role;
mod snapshot;
mod tree;

pub use name::TreeError;
pub use role::{Role, mapped_role};
pub use snapshot::{Attribute, Snapshot, SnapshotError, SnapshotNode};
pub use tree::{AccessibleNode, accessibility_tree, panel_json};

#[cfg(test)]
mod tests {
    use super::{
        Attribute, Role, Snapshot, SnapshotError, SnapshotNode, TreeError, accessibility_tree,
        mapped_role, panel_json,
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
        let tree = accessibility_tree(&snapshot).map_err(|error| error.to_string())?;
        let outline: Vec<(u32, Role, String)> = tree
            .iter()
            .map(|node| {
                assert!(
                    node.children.is_empty(),
                    "node {} nested a control",
                    node.id
                );
                (node.id, node.role, node.name.clone())
            })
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
                (35, Role::Button, "Wrap Go".to_owned()),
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
        assert!(json.contains("\"id\":19,\"role\":\"heading\",\"name\":\"Section\",\"level\":2"));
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
    fn deep_snapshot_is_rejected() -> Result<(), String> {
        let mut nodes = vec![element(1, None, "div", &[])];
        for id in 2..=1025 {
            nodes.push(element(id, Some(id - 1), "div", &[]));
        }
        let Err(error) = Snapshot::new(nodes) else {
            return Err("expected a depth error".to_owned());
        };
        assert!(matches!(error, SnapshotError::TooDeep { .. }));
        Ok(())
    }

    #[test]
    fn deep_name_walk_is_an_error() -> Result<(), String> {
        let mut nodes = vec![element(1, None, "button", &[])];
        for id in 2..=257 {
            nodes.push(element(id, Some(id - 1), "span", &[]));
        }
        nodes.push(text(300, 257, "Deep"));
        let snapshot = Snapshot::new(nodes).map_err(|error| error.to_string())?;
        let Err(error) = accessibility_tree(&snapshot) else {
            return Err("expected a name depth error".to_owned());
        };
        assert!(matches!(error, TreeError::TooDeep { .. }));
        Ok(())
    }
}
