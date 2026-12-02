//! Accessibility tree built from a [`Snapshot`](crate::Snapshot).

use std::collections::BTreeMap;

use crate::name::{accessible_description, accessible_name};
use crate::role::{Role, aside_needs_name, role_in_context};
use crate::snapshot::{Forest, Snapshot, is_hidden, local_eq};

/// One node in the accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleNode {
    /// Snapshot node id.
    pub id: u32,
    /// Mapped role.
    pub role: Role,
    /// `AccName` result. Empty when no source produced a name.
    pub name: String,
    /// `AccName` §4.2 accessible description. Empty when no source produced
    /// one.
    pub description: String,
    /// Accessible descendants. Unmapped elements are flattened.
    pub children: Vec<AccessibleNode>,
}

/// Build the accessibility tree. Unmapped nodes are transparent.
///
/// Elements hidden by the `hidden` attribute or `aria-hidden="true"` are
/// excluded with their whole subtree (`AccName` §4.3.2 step 2.1 note:
/// `aria-hidden="false"` does not unhide descendants). `section`, `form`,
/// and `aside` elements scoped to sectioning content only keep their
/// landmark role when they have an accessible name (HTML-AAM rows
/// `el-section`, `el-form`, `el-aside`).
///
/// Naming walks an explicit heap stack, so a deep acyclic snapshot still
/// produces a name. Parent cycles never reach this function.
#[must_use]
pub fn accessibility_tree(snapshot: &Snapshot) -> Vec<AccessibleNode> {
    let forest = Forest::index(snapshot);
    let hidden = hidden_subtrees(&forest);
    let mut produced = BTreeMap::<u32, Vec<AccessibleNode>>::new();
    for id in forest.order.iter().rev().copied() {
        let mut children = Vec::new();
        for child in forest.child_ids(id) {
            if let Some(mut nested) = produced.remove(child) {
                children.append(&mut nested);
            }
        }
        let role = if hidden.contains(&id) {
            None
        } else {
            forest
                .node(id)
                .and_then(|_| role_in_context(&forest, id))
                .filter(|role| keeps_landmark_role(&forest, id, *role))
        };
        if let Some(role) = role {
            let name = accessible_name(&forest, id);
            let description = accessible_description(&forest, id, name.title_consumed);
            produced.insert(
                id,
                vec![AccessibleNode {
                    id,
                    role,
                    name: name.text,
                    description,
                    children,
                }],
            );
        } else {
            produced.insert(id, children);
        }
    }
    let mut roots = Vec::new();
    for id in &forest.roots {
        if let Some(mut nodes) = produced.remove(id) {
            roots.append(&mut nodes);
        }
    }
    roots
}

/// Whether a landmark-conditional element keeps its role. HTML-AAM makes
/// `section` a region, `form` a form landmark, and a scoped `aside`
/// complementary only when the element has an accessible name.
fn keeps_landmark_role(forest: &Forest<'_>, id: u32, role: Role) -> bool {
    let Some(node) = forest.node(id) else {
        return false;
    };
    let conditional = (local_eq(node, "section") && matches!(role, Role::Region))
        || (local_eq(node, "form") && matches!(role, Role::Form))
        || (local_eq(node, "aside")
            && matches!(role, Role::Complementary)
            && aside_needs_name(forest, id));
    if !conditional {
        return true;
    }
    // The conditional roles never take name from content, so the answer is
    // the same whether the role is kept or flattened.
    !accessible_name(forest, id).text.is_empty()
}

/// Ids hidden by the `hidden` attribute or `aria-hidden="true"` on
/// themselves or any ancestor. `forest.order` is preorder, so a parent is
/// always visited before its children.
fn hidden_subtrees(forest: &Forest<'_>) -> std::collections::BTreeSet<u32> {
    let mut hidden = std::collections::BTreeSet::new();
    for id in &forest.order {
        let Some(node) = forest.node(*id) else {
            continue;
        };
        let parent_hidden = node.parent.is_some_and(|parent| hidden.contains(&parent));
        if parent_hidden || is_hidden(node) {
            hidden.insert(*id);
        }
    }
    hidden
}

/// JSON snapshot the devtools panel reads.
///
/// `{"tree":[{"id":1,"role":"button","name":"Save","description":"","level":0,"children":[]}]}`.
/// `level` is `0` unless `role` is `heading`.
#[must_use]
pub fn panel_json(tree: &[AccessibleNode]) -> String {
    let mut out = String::from("{\"tree\":[");
    for (index, node) in tree.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_node(&mut out, node);
    }
    out.push_str("]}");
    out
}

fn push_node(out: &mut String, node: &AccessibleNode) {
    out.push_str("{\"id\":");
    out.push_str(&node.id.to_string());
    out.push_str(",\"role\":\"");
    out.push_str(node.role.name());
    out.push_str("\",\"name\":\"");
    push_escaped(out, &node.name);
    out.push_str("\",\"description\":\"");
    push_escaped(out, &node.description);
    out.push_str("\",\"level\":");
    out.push_str(&node.role.level().unwrap_or(0).to_string());
    out.push_str(",\"children\":[");
    for (index, child) in node.children.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_node(out, child);
    }
    out.push_str("]}");
}

fn push_hex_escape(out: &mut String, code: u32) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        let nibble = (code >> shift) & 0x0f;
        let index = usize::try_from(nibble).unwrap_or(0);
        out.push(char::from(b"0123456789abcdef"[index]));
    }
}

fn push_escaped(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => push_hex_escape(out, u32::from(other)),
            other => out.push(other),
        }
    }
}
