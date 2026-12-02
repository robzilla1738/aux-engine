//! Owned semantic tree, budgeted preorder outline, and id-ordered diff.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ae_a11y::{Snapshot, accessibility_tree};

/// One accessibility node. The tree owns every id, name, description, and child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticNode {
    /// Snapshot node id.
    pub id: u32,
    /// ARIA role name, preserving every distinct `ae_a11y::Role` mapping.
    pub role: &'static str,
    /// Heading level when [`Self::role`] is `heading`.
    pub level: Option<u8>,
    /// Accessible name. Empty when no source produced a name.
    pub name: String,
    /// Accessible description. Empty when no source produced one.
    pub description: String,
    /// Accessible descendants, in tree order.
    pub children: Vec<SemanticNode>,
}

/// Preorder prefix of a semantic tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    /// Included nodes, still nested. Their preorder is a prefix of the tree.
    pub nodes: Vec<SemanticNode>,
    /// Nodes not included in [`Self::nodes`].
    pub omitted: usize,
}

/// Ids that differ between two semantic trees.
///
/// Each list is sorted by id. A rename is the same id with a different role
/// name, heading level, accessible name, or accessible description. Position
/// alone is not a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticDiff {
    /// Ids present only in the later tree.
    pub added: Vec<u32>,
    /// Ids present only in the earlier tree.
    pub removed: Vec<u32>,
    /// Ids whose role name, heading level, accessible name, or accessible
    /// description changed.
    pub renamed: Vec<u32>,
}

/// Owned semantic tree for `snapshot`.
///
/// Unmapped snapshot nodes stay flattened, matching
/// `ae_a11y::accessibility_tree`.
#[must_use]
pub fn semantic_tree(snapshot: &Snapshot) -> Vec<SemanticNode> {
    convert(&accessibility_tree(snapshot))
}

/// First `budget` nodes in preorder.
///
/// `None` includes every node. `Some(n)` includes the first `n` and reports
/// the rest in [`Outline::omitted`]. A finite tree is not rejected for depth
/// or width; only the caller budget shortens the result.
#[must_use]
pub fn outline(tree: &[SemanticNode], budget: Option<usize>) -> Outline {
    let total = count_nodes(tree);
    let nodes = take_preorder(tree, budget);
    let included = count_nodes(&nodes);
    Outline {
        nodes,
        omitted: total.saturating_sub(included),
    }
}

/// Ids added, removed, or renamed from `before` to `after`.
///
/// The first preorder occurrence of an id wins when a tree repeats one.
#[must_use]
pub fn diff(before: &[SemanticNode], after: &[SemanticNode]) -> SemanticDiff {
    let left = index(before);
    let right = index(after);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut renamed = Vec::new();
    let mut left_iter = left.iter();
    let mut right_iter = right.iter();
    let mut left_item = left_iter.next();
    let mut right_item = right_iter.next();
    loop {
        match (left_item, right_item) {
            (None, None) => break,
            (Some((id, _)), None) => {
                removed.push(*id);
                left_item = left_iter.next();
            }
            (None, Some((id, _))) => {
                added.push(*id);
                right_item = right_iter.next();
            }
            (Some((left_id, left_value)), Some((right_id, right_value))) => {
                match left_id.cmp(right_id) {
                    Ordering::Less => {
                        removed.push(*left_id);
                        left_item = left_iter.next();
                    }
                    Ordering::Greater => {
                        added.push(*right_id);
                        right_item = right_iter.next();
                    }
                    Ordering::Equal => {
                        if left_value != right_value {
                            renamed.push(*left_id);
                        }
                        left_item = left_iter.next();
                        right_item = right_iter.next();
                    }
                }
            }
        }
    }
    SemanticDiff {
        added,
        removed,
        renamed,
    }
}

type Identity<'a> = (&'a str, Option<u8>, &'a str, &'a str);

fn index(tree: &[SemanticNode]) -> BTreeMap<u32, Identity<'_>> {
    let mut map = BTreeMap::new();
    let mut stack: Vec<&SemanticNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        map.entry(node.id).or_insert((
            node.role,
            node.level,
            node.name.as_str(),
            node.description.as_str(),
        ));
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    map
}

fn count_nodes(tree: &[SemanticNode]) -> usize {
    let mut count = 0usize;
    let mut stack: Vec<&SemanticNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        count = count.saturating_add(1);
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    count
}

enum Build<'a, T> {
    Visit(&'a T),
    Finish {
        id: u32,
        role: &'static str,
        level: Option<u8>,
        name: String,
        description: String,
        mark: usize,
    },
}

fn append_finished(
    built: &mut Vec<SemanticNode>,
    mark: usize,
    id: u32,
    role: &'static str,
    level: Option<u8>,
    name: String,
    description: String,
) {
    let children = if mark > built.len() {
        Vec::new()
    } else {
        built.split_off(mark)
    };
    built.push(SemanticNode {
        id,
        role,
        level,
        name,
        description,
        children,
    });
}

fn convert(roots: &[ae_a11y::AccessibleNode]) -> Vec<SemanticNode> {
    let mut tasks = Vec::new();
    for node in roots.iter().rev() {
        tasks.push(Build::Visit(node));
    }
    let mut built = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            Build::Visit(node) => {
                let mark = built.len();
                tasks.push(Build::Finish {
                    id: node.id,
                    role: node.role.name(),
                    level: node.role.level(),
                    name: node.name.clone(),
                    description: node.description.clone(),
                    mark,
                });
                for child in node.children.iter().rev() {
                    tasks.push(Build::Visit(child));
                }
            }
            Build::Finish {
                id,
                role,
                level,
                name,
                description,
                mark,
            } => append_finished(&mut built, mark, id, role, level, name, description),
        }
    }
    built
}

fn take_preorder(roots: &[SemanticNode], mut budget: Option<usize>) -> Vec<SemanticNode> {
    let mut tasks = Vec::new();
    for node in roots.iter().rev() {
        tasks.push(Build::Visit(node));
    }
    let mut built = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            Build::Visit(node) => {
                if let Some(left) = budget.as_mut() {
                    if *left == 0 {
                        continue;
                    }
                    *left -= 1;
                }
                let mark = built.len();
                tasks.push(Build::Finish {
                    id: node.id,
                    role: node.role,
                    level: node.level,
                    name: node.name.clone(),
                    description: node.description.clone(),
                    mark,
                });
                for child in node.children.iter().rev() {
                    tasks.push(Build::Visit(child));
                }
            }
            Build::Finish {
                id,
                role,
                level,
                name,
                description,
                mark,
            } => append_finished(&mut built, mark, id, role, level, name, description),
        }
    }
    built
}

#[cfg(test)]
fn preorder_ids(tree: &[SemanticNode]) -> Vec<u32> {
    let mut ids = Vec::new();
    let mut stack: Vec<&SemanticNode> = tree.iter().rev().collect();
    while let Some(node) = stack.pop() {
        ids.push(node.id);
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::{Outline, SemanticDiff, SemanticNode, diff, outline, preorder_ids, semantic_tree};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};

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

    fn node(
        id: u32,
        role: &'static str,
        level: Option<u8>,
        name: &str,
        children: Vec<SemanticNode>,
    ) -> SemanticNode {
        described_node(id, role, level, name, "", children)
    }

    fn described_node(
        id: u32,
        role: &'static str,
        level: Option<u8>,
        name: &str,
        description: &str,
        children: Vec<SemanticNode>,
    ) -> SemanticNode {
        SemanticNode {
            id,
            role,
            level,
            name: name.to_owned(),
            description: description.to_owned(),
            children,
        }
    }

    fn sample_tree() -> Vec<SemanticNode> {
        vec![
            node(
                1,
                "button",
                None,
                "A",
                vec![
                    node(2, "link", None, "B", Vec::new()),
                    node(
                        3,
                        "button",
                        None,
                        "C",
                        vec![node(4, "image", None, "D", Vec::new())],
                    ),
                ],
            ),
            described_node(5, "textbox", None, "E", "help for E", Vec::new()),
        ]
    }

    #[test]
    fn semantic_tree_preserves_expanded_roles_levels_and_descriptions() -> Result<(), String> {
        let snapshot = Snapshot::new(vec![
            element(1, None, "body", &[]),
            element(
                2,
                Some(1),
                "input",
                &[
                    ("type", "checkbox"),
                    ("aria-label", "Agree"),
                    ("aria-description", "Required before continuing"),
                ],
            ),
            element(
                3,
                Some(1),
                "input",
                &[("type", "search"), ("aria-label", "Find")],
            ),
            element(
                4,
                Some(1),
                "select",
                &[("size", "2"), ("aria-label", "Choices")],
            ),
            element(5, Some(4), "option", &[]),
            text(6, 5, "One"),
            element(
                7,
                Some(1),
                "th",
                &[("scope", "row"), ("aria-label", "Name")],
            ),
            text(8, 7, "Name"),
            element(9, Some(1), "h4", &[]),
            text(10, 9, "Details"),
            element(11, Some(1), "nav", &[("aria-label", "Primary")]),
        ])
        .map_err(|error| error.to_string())?;

        assert_eq!(
            semantic_tree(&snapshot),
            vec![
                described_node(
                    2,
                    "checkbox",
                    None,
                    "Agree",
                    "Required before continuing",
                    Vec::new(),
                ),
                node(3, "searchbox", None, "Find", Vec::new()),
                node(
                    4,
                    "listbox",
                    None,
                    "Choices",
                    vec![node(5, "option", None, "One", Vec::new())],
                ),
                node(7, "rowheader", None, "Name", Vec::new()),
                node(9, "heading", Some(4), "Details", Vec::new()),
                node(11, "navigation", None, "Primary", Vec::new()),
            ]
        );
        Ok(())
    }

    #[test]
    fn diff_reports_a_renamed_button_and_an_added_node() -> Result<(), String> {
        let before = Snapshot::new(vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "button", &[("aria-label", "Save")]),
            element(9, Some(1), "img", &[("alt", "Logo")]),
        ])
        .map_err(|error| error.to_string())?;
        let after = Snapshot::new(vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "button", &[("aria-label", "Save as")]),
            element(4, Some(1), "a", &[("href", "/home")]),
            text(5, 4, "Home"),
        ])
        .map_err(|error| error.to_string())?;
        let before_tree = semantic_tree(&before);
        let after_tree = semantic_tree(&after);
        assert_eq!(
            before_tree,
            vec![
                node(2, "button", None, "Save", Vec::new()),
                node(9, "image", None, "Logo", Vec::new()),
            ]
        );
        assert_eq!(
            after_tree,
            vec![
                node(2, "button", None, "Save as", Vec::new()),
                node(4, "link", None, "Home", Vec::new()),
            ]
        );
        assert_eq!(
            diff(&before_tree, &after_tree),
            SemanticDiff {
                added: vec![4],
                removed: vec![9],
                renamed: vec![2],
            }
        );
        assert_eq!(
            diff(&before_tree, &before_tree),
            SemanticDiff {
                added: Vec::new(),
                removed: Vec::new(),
                renamed: Vec::new(),
            }
        );
        Ok(())
    }

    #[test]
    fn diff_orders_ids_and_treats_identity_change_as_a_rename() {
        let before = vec![
            node(10, "button", None, "Save", Vec::new()),
            node(2, "heading", Some(2), "Title", Vec::new()),
        ];
        let after = vec![
            node(7, "link", None, "Later", Vec::new()),
            node(2, "heading", Some(3), "Title", Vec::new()),
            node(3, "image", None, "New", Vec::new()),
        ];
        assert_eq!(
            diff(&before, &after),
            SemanticDiff {
                added: vec![3, 7],
                removed: vec![10],
                renamed: vec![2],
            }
        );
        let role_only = vec![node(2, "link", None, "Title", Vec::new())];
        assert_eq!(diff(&before[1..], &role_only).renamed, vec![2]);

        let described_before = vec![described_node(
            2,
            "button",
            None,
            "Save",
            "Writes the file",
            Vec::new(),
        )];
        let described_after = vec![described_node(
            2,
            "button",
            None,
            "Save",
            "Writes the file and closes it",
            Vec::new(),
        )];
        assert_eq!(diff(&described_before, &described_after).renamed, vec![2]);
    }

    #[test]
    fn outline_budget_keeps_a_preorder_prefix() {
        let tree = sample_tree();
        assert_eq!(preorder_ids(&tree), vec![1, 2, 3, 4, 5]);

        let all = outline(&tree, None);
        assert_eq!(all.omitted, 0);
        assert_eq!(all.nodes, tree);
        assert_eq!(preorder_ids(&all.nodes), vec![1, 2, 3, 4, 5]);

        let prefix = outline(&tree, Some(3));
        assert_eq!(
            prefix,
            Outline {
                nodes: vec![node(
                    1,
                    "button",
                    None,
                    "A",
                    vec![
                        node(2, "link", None, "B", Vec::new()),
                        node(3, "button", None, "C", Vec::new()),
                    ],
                )],
                omitted: 2,
            }
        );

        let none = outline(&tree, Some(0));
        assert_eq!(none.nodes, Vec::<SemanticNode>::new());
        assert_eq!(none.omitted, 5);

        let wide = outline(&tree, Some(100));
        assert_eq!(wide.omitted, 0);
        assert_eq!(preorder_ids(&wide.nodes), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn deep_finite_tree_is_not_rejected() -> Result<(), String> {
        const NESTED: u32 = 32;
        const CHAIN: u32 = 8192;
        let mut nested = vec![element(1, None, "button", &[("aria-label", "Top")])];
        for id in 2..=NESTED {
            nested.push(element(id, Some(id - 1), "button", &[]));
        }
        let snapshot = Snapshot::new(nested).map_err(|error| error.to_string())?;
        let nested_tree = semantic_tree(&snapshot);
        assert_eq!(preorder_ids(&outline(&nested_tree, None).nodes).len(), 32);
        let root = nested_tree.first().ok_or("missing nested root")?;
        assert_eq!(root.role, "button");
        assert_eq!(root.name, "Top");
        assert_eq!(outline(&nested_tree, Some(1)).omitted, 31);

        let mut deep_nodes = vec![element(1, None, "button", &[])];
        for id in 2..=2048 {
            deep_nodes.push(element(id, Some(id - 1), "span", &[]));
        }
        deep_nodes.push(text(3000, 2048, "Deep"));
        let deep = Snapshot::new(deep_nodes).map_err(|error| error.to_string())?;
        let named = semantic_tree(&deep);
        let named_root = named.first().ok_or("missing deep root")?;
        assert_eq!(named_root.id, 1);
        assert_eq!(named_root.role, "button");
        assert_eq!(named_root.name, "Deep");
        assert_eq!(named_root.children, Vec::<SemanticNode>::new());

        let mut chain = node(CHAIN, "button", None, "leaf", Vec::new());
        for id in (1..CHAIN).rev() {
            chain = node(id, "button", None, "step", vec![chain]);
        }
        let chain_tree = vec![chain];
        let chain_len = usize::try_from(CHAIN).map_err(|_| "chain length".to_owned())?;
        let full = outline(&chain_tree, None);
        assert_eq!(full.omitted, 0);
        assert_eq!(preorder_ids(&full.nodes).len(), chain_len);
        let capped = outline(&chain_tree, Some(1));
        assert_eq!(capped.omitted, chain_len - 1);
        let capped_root = capped.nodes.first().ok_or("missing capped root")?;
        assert_eq!(capped_root.id, 1);
        assert_eq!(capped_root.children, Vec::<SemanticNode>::new());
        let zero = outline(&chain_tree, Some(0));
        assert_eq!(zero.nodes, Vec::<SemanticNode>::new());
        assert_eq!(zero.omitted, chain_len);
        Ok(())
    }
}
