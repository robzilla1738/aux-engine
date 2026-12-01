//! Accessibility tree built from a [`Snapshot`](crate::Snapshot).

use std::collections::BTreeMap;

use crate::name::accessible_name;
use crate::role::{Role, mapped_role, role_level, role_name};
use crate::snapshot::{Forest, Snapshot};

/// One node in the accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleNode {
    /// Snapshot node id.
    pub id: u32,
    /// Mapped role.
    pub role: Role,
    /// `AccName` result. Empty when no source produced a name.
    pub name: String,
    /// Accessible descendants. Unmapped elements are flattened.
    pub children: Vec<AccessibleNode>,
}

/// Build the accessibility tree. Unmapped nodes are transparent.
///
/// Naming walks an explicit heap stack, so a deep acyclic snapshot still
/// produces a name. Parent cycles never reach this function.
#[must_use]
pub fn accessibility_tree(snapshot: &Snapshot) -> Vec<AccessibleNode> {
    let forest = Forest::index(snapshot);
    let mut produced = BTreeMap::<u32, Vec<AccessibleNode>>::new();
    for id in forest.order.iter().rev().copied() {
        let mut children = Vec::new();
        for child in forest.child_ids(id) {
            if let Some(mut nested) = produced.remove(child) {
                children.append(&mut nested);
            }
        }
        if let Some(role) = forest.node(id).and_then(mapped_role) {
            let name = accessible_name(&forest, id);
            produced.insert(
                id,
                vec![AccessibleNode {
                    id,
                    role,
                    name,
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

/// JSON snapshot the devtools panel reads.
///
/// `{"tree":[{"id":1,"role":"button","name":"Save","level":0,"children":[]}]}`.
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
    out.push_str(role_name(node.role));
    out.push_str("\",\"name\":\"");
    push_escaped(out, &node.name);
    out.push_str("\",\"level\":");
    out.push_str(&role_level(node.role).to_string());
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
