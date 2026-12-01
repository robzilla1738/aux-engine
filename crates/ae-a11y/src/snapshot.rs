//! Explicit accessibility snapshot. Callers own the nodes; this crate does not
//! read `ae-dom` fields.

use std::collections::BTreeMap;
use std::fmt;

/// Longest root-to-node chain this crate will name. Deeper snapshots fail
/// instead of recursing until the thread stack overflows.
pub(crate) const MAX_TREE_DEPTH: usize = 1024;

/// One element or text node supplied by the embedder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotNode {
    /// Stable id. Zero is reserved for the devtools document node.
    pub id: u32,
    /// Parent id. `None` is a root.
    pub parent: Option<u32>,
    /// HTML local name, or `#text`.
    pub local_name: String,
    /// Attributes in source order. Names are matched ASCII-case-insensitively.
    pub attributes: Vec<Attribute>,
    /// Character data. Used only when [`local_name`](Self::local_name) is `#text`.
    pub text: String,
}

/// One attribute on a [`SnapshotNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// Attribute name, such as `aria-label` or `for`.
    pub name: String,
    /// Attribute value.
    pub value: String,
}

/// Validated node list. Construct it with [`Snapshot::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    nodes: Vec<SnapshotNode>,
}

/// Why a snapshot was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// `id` is `0`, which devtools uses for the document node.
    ReservedId,
    /// Two nodes share `id`.
    DuplicateId(u32),
    /// `parent` is not in the snapshot.
    MissingParent { node: u32, parent: u32 },
    /// Parent links loop through `node`.
    Cycle(u32),
    /// A root-to-leaf chain is longer than [`MAX_TREE_DEPTH`].
    TooDeep { node: u32 },
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedId => formatter.write_str("snapshot node id 0 is reserved"),
            Self::DuplicateId(id) => write!(formatter, "duplicate snapshot node id {id}"),
            Self::MissingParent { node, parent } => {
                write!(formatter, "node {node} parent {parent} is missing")
            }
            Self::Cycle(node) => write!(formatter, "snapshot parent cycle at node {node}"),
            Self::TooDeep { node } => {
                write!(formatter, "snapshot deeper than limit at node {node}")
            }
        }
    }
}

impl std::error::Error for SnapshotError {}

impl Snapshot {
    /// Validate `nodes` and keep them in the order given.
    ///
    /// # Errors
    /// Duplicate ids, a missing parent, a parent cycle, id `0`, or a chain
    /// longer than [`MAX_TREE_DEPTH`].
    pub fn new(nodes: Vec<SnapshotNode>) -> Result<Self, SnapshotError> {
        let mut by_id = BTreeMap::new();
        for node in &nodes {
            if node.id == 0 {
                return Err(SnapshotError::ReservedId);
            }
            if by_id.insert(node.id, node.parent).is_some() {
                return Err(SnapshotError::DuplicateId(node.id));
            }
        }
        for node in &nodes {
            if let Some(parent) = node.parent
                && !by_id.contains_key(&parent)
            {
                return Err(SnapshotError::MissingParent {
                    node: node.id,
                    parent,
                });
            }
        }
        for node in &nodes {
            let mut cursor = node.parent;
            let mut guard = 0usize;
            while let Some(id) = cursor {
                if id == node.id || guard > nodes.len() {
                    return Err(SnapshotError::Cycle(node.id));
                }
                guard += 1;
                cursor = by_id.get(&id).copied().flatten();
            }
        }
        let snapshot = Self { nodes };
        let forest = Forest::index(&snapshot);
        if forest.depth >= MAX_TREE_DEPTH {
            return Err(SnapshotError::TooDeep {
                node: forest.deepest,
            });
        }
        Ok(snapshot)
    }

    /// Nodes in insertion order.
    #[must_use]
    pub fn nodes(&self) -> &[SnapshotNode] {
        &self.nodes
    }
}

pub(crate) struct Forest<'a> {
    nodes: &'a [SnapshotNode],
    by_id: BTreeMap<u32, usize>,
    children: BTreeMap<u32, Vec<u32>>,
    pub(crate) roots: Vec<u32>,
    pub(crate) order: Vec<u32>,
    element_ids: BTreeMap<String, u32>,
    depth: usize,
    deepest: u32,
}

impl<'a> Forest<'a> {
    pub(crate) fn index(snapshot: &'a Snapshot) -> Self {
        let mut by_id = BTreeMap::new();
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut roots = Vec::new();
        for (index, node) in snapshot.nodes.iter().enumerate() {
            by_id.insert(node.id, index);
            if let Some(parent) = node.parent {
                children.entry(parent).or_default().push(node.id);
            } else {
                roots.push(node.id);
            }
        }
        let order = preorder(&roots, &children);
        let (depth, deepest) = measure_depth(&roots, &children);
        let mut element_ids = BTreeMap::new();
        for id in &order {
            let Some(node) = by_id.get(id).and_then(|index| snapshot.nodes.get(*index)) else {
                continue;
            };
            let Some(value) = attribute(node, "id") else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            element_ids.entry(value.to_owned()).or_insert(*id);
        }
        Self {
            nodes: &snapshot.nodes,
            by_id,
            children,
            roots,
            order,
            element_ids,
            depth,
            deepest,
        }
    }

    pub(crate) fn node(&self, id: u32) -> Option<&SnapshotNode> {
        self.by_id.get(&id).and_then(|index| self.nodes.get(*index))
    }

    pub(crate) fn child_ids(&self, id: u32) -> &[u32] {
        self.children.get(&id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn element_id(&self, id: &str) -> Option<u32> {
        self.element_ids.get(id).copied()
    }

    /// `<label for>` matches and ancestor labels whose first labelable
    /// descendant is `id`, in tree order.
    pub(crate) fn labels_for(&self, id: u32) -> Vec<u32> {
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        if !is_html_labelable(node) {
            return Vec::new();
        }
        let element_id = attribute(node, "id")
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let mut labels = Vec::new();
        for candidate in &self.order {
            let Some(label) = self.node(*candidate) else {
                continue;
            };
            if !local_eq(label, "label") {
                continue;
            }
            let for_target = attribute(label, "for").map(str::to_owned);
            if let Some(target) = for_target {
                if element_id.as_deref() == Some(target.as_str()) {
                    labels.push(*candidate);
                }
                continue;
            }
            if self.first_labelable(*candidate) == Some(id) {
                labels.push(*candidate);
            }
        }
        labels
    }

    fn first_labelable(&self, label_id: u32) -> Option<u32> {
        let mut stack: Vec<u32> = self.child_ids(label_id).to_vec();
        stack.reverse();
        while let Some(id) = stack.pop() {
            let Some(node) = self.node(id) else {
                continue;
            };
            if is_html_labelable(node) {
                return Some(id);
            }
            let mut kids = self.child_ids(id).to_vec();
            kids.reverse();
            stack.extend(kids);
        }
        None
    }
}

fn preorder(roots: &[u32], children: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut order = Vec::new();
    let mut stack: Vec<u32> = roots.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        order.push(id);
        if let Some(kids) = children.get(&id) {
            for kid in kids.iter().rev() {
                stack.push(*kid);
            }
        }
    }
    order
}

fn measure_depth(roots: &[u32], children: &BTreeMap<u32, Vec<u32>>) -> (usize, u32) {
    let mut best_depth = 0usize;
    let mut deepest = 0u32;
    let mut stack: Vec<(u32, usize)> = roots.iter().copied().map(|id| (id, 0)).collect();
    while let Some((id, depth)) = stack.pop() {
        if depth >= best_depth {
            best_depth = depth;
            deepest = id;
        }
        if let Some(kids) = children.get(&id) {
            for kid in kids {
                stack.push((*kid, depth + 1));
            }
        }
    }
    (best_depth, deepest)
}

pub(crate) fn attribute<'node>(node: &'node SnapshotNode, name: &str) -> Option<&'node str> {
    node.attributes
        .iter()
        .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value.as_str())
}

pub(crate) fn local_eq(node: &SnapshotNode, name: &str) -> bool {
    node.local_name.eq_ignore_ascii_case(name)
}

pub(crate) fn is_text(node: &SnapshotNode) -> bool {
    local_eq(node, "#text")
}

pub(crate) fn is_hidden(node: &SnapshotNode) -> bool {
    node.attributes
        .iter()
        .any(|attribute| attribute.name.eq_ignore_ascii_case("hidden"))
        || attribute(node, "aria-hidden").is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

pub(crate) fn is_html_labelable(node: &SnapshotNode) -> bool {
    const NAMES: &[&str] = &[
        "button", "input", "textarea", "select", "output", "meter", "progress",
    ];
    NAMES.iter().any(|name| local_eq(node, name))
}

/// `AccName` flat string: newlines, tabs, and form feeds become spaces, runs of
/// spaces collapse, and the ends are trimmed.
pub(crate) fn flat(input: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for character in input.chars() {
        if matches!(character, ' ' | '\n' | '\r' | '\t' | '\u{000c}') {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(character);
    }
    out
}
