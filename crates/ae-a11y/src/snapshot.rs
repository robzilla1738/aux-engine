//! Explicit accessibility snapshot. Callers own the nodes; this crate does not
//! read `ae-dom` fields.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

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

/// Accessibility-relevant computed CSS `display` value.
///
/// Spec: CSS Display 3 §2; `AccName` 1.2 §4.3.2 step 2.1 (`display: none`
/// removes a subtree) and step 2.6 (block-level and atomic inline-level boxes
/// separate adjacent text alternatives; `display: contents` contributes its
/// children without a principal box).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    /// Inline-level box; adjacent inline boxes concatenate with no separator.
    #[default]
    Inline,
    /// `display: none`; no box and no subtree content.
    None,
    /// `display: contents`; no principal box, children remain.
    Contents,
    /// Block-level box; separates adjacent text alternatives.
    Block,
    /// Atomic inline-level box (`inline-block`, `inline-flex`, ...).
    InlineBlock,
}

impl Display {
    /// Maps a computed CSS `display` keyword string to the accessibility fact.
    ///
    /// Spec: CSS Display 3 §2 (display-outside/display-inside keywords).
    #[must_use]
    pub fn from_css_keyword(keyword: &str) -> Self {
        let lower = keyword.trim().to_ascii_lowercase();
        let tokens: Vec<&str> = lower.split_ascii_whitespace().collect();
        if tokens.is_empty() {
            return Self::Inline;
        }
        if tokens.contains(&"none") {
            return Self::None;
        }
        if tokens.contains(&"contents") {
            return Self::Contents;
        }
        if tokens.len() == 1 && tokens[0] == "inline" {
            return Self::Inline;
        }
        if tokens.contains(&"inline")
            || (tokens.len() == 1
                && matches!(
                    tokens[0],
                    "inline-block" | "inline-flex" | "inline-grid" | "inline-table"
                ))
        {
            return Self::InlineBlock;
        }
        Self::Block
    }

    pub(crate) fn hides_subtree(self) -> bool {
        matches!(self, Self::None)
    }

    pub(crate) fn separates_text(self) -> bool {
        matches!(self, Self::Block | Self::InlineBlock)
    }
}

/// Computed CSS `visibility` value.
///
/// Spec: CSS 2.2 §11.2; `AccName` 1.2 §4.3.2 step 2.1. Unlike `display: none`,
/// `visibility: hidden`/`collapse` hides the element itself while a descendant
/// with computed `visibility: visible` remains visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// `visibility: visible`.
    #[default]
    Visible,
    /// `visibility: hidden`.
    Hidden,
    /// `visibility: collapse`.
    Collapse,
}

impl Visibility {
    /// Maps a computed CSS `visibility` keyword to the accessibility fact.
    ///
    /// Spec: CSS 2.2 §11.2.
    #[must_use]
    pub fn from_css_keyword(keyword: &str) -> Self {
        match keyword.trim().to_ascii_lowercase().as_str() {
            "hidden" => Self::Hidden,
            "collapse" => Self::Collapse,
            _ => Self::Visible,
        }
    }

    pub(crate) fn hides_self(self) -> bool {
        !matches!(self, Self::Visible)
    }
}

/// Computed CSS `text-transform` case mapping.
///
/// Spec: CSS Text 3 §2.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextTransform {
    /// `text-transform: none`.
    #[default]
    None,
    /// `text-transform: capitalize`.
    Capitalize,
    /// `text-transform: uppercase`.
    Uppercase,
    /// `text-transform: lowercase`.
    Lowercase,
}

impl TextTransform {
    /// Maps a computed CSS `text-transform` keyword to the accessibility fact.
    ///
    /// Spec: CSS Text 3 §2.1.
    #[must_use]
    pub fn from_css_keyword(keyword: &str) -> Self {
        match keyword.trim().to_ascii_lowercase().as_str() {
            "capitalize" => Self::Capitalize,
            "uppercase" => Self::Uppercase,
            "lowercase" => Self::Lowercase,
            _ => Self::None,
        }
    }

    pub(crate) fn apply(self, text: &str) -> String {
        match self {
            Self::None => text.to_owned(),
            Self::Uppercase => text.to_uppercase(),
            Self::Lowercase => text.to_lowercase(),
            Self::Capitalize => {
                // CSS Text 3 §2.1: titlecase the first typographic letter unit
                // of each word; the remainder of the word keeps its case.
                let mut out = String::with_capacity(text.len());
                let mut word_start = true;
                for character in text.chars() {
                    if character.is_alphanumeric() {
                        if word_start {
                            out.extend(character.to_uppercase());
                            word_start = false;
                        } else {
                            out.push(character);
                        }
                    } else {
                        out.push(character);
                        word_start = true;
                    }
                }
                out
            }
        }
    }
}

/// Computed style and generated-content facts supplied for one snapshot node.
///
/// Callers that have no style pass use the defaults (`Inline` display, visible,
/// no generated content), which preserves the attribute-only behavior of
/// [`Snapshot::new`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodeFacts {
    /// Computed `display`.
    pub display: Display,
    /// Computed `visibility`.
    pub visibility: Visibility,
    /// Computed `text-transform`.
    pub text_transform: TextTransform,
    /// Text alternative generated by `::before`; `None` means no generated box.
    pub before: Option<String>,
    /// Text alternative generated by `::after`; `None` means no generated box.
    pub after: Option<String>,
    /// Text alternative generated by `::marker` for a list item.
    pub marker: Option<String>,
}

impl NodeFacts {
    /// Default facts for a node with no style information.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the computed display fact.
    #[must_use]
    pub fn with_display(mut self, display: Display) -> Self {
        self.display = display;
        self
    }

    /// Sets the computed visibility fact.
    #[must_use]
    pub fn with_visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    /// Sets the computed text-transform fact.
    #[must_use]
    pub fn with_text_transform(mut self, text_transform: TextTransform) -> Self {
        self.text_transform = text_transform;
        self
    }

    /// Sets the `::before` generated text alternative.
    #[must_use]
    pub fn with_before(mut self, text: impl Into<String>) -> Self {
        self.before = Some(text.into());
        self
    }

    /// Sets the `::after` generated text alternative.
    #[must_use]
    pub fn with_after(mut self, text: impl Into<String>) -> Self {
        self.after = Some(text.into());
        self
    }

    /// Sets the `::marker` generated text alternative.
    #[must_use]
    pub fn with_marker(mut self, text: impl Into<String>) -> Self {
        self.marker = Some(text.into());
        self
    }
}

/// Style, generated-content, and shadow-tree projection supplied with a
/// [`Snapshot`].
///
/// Spec: `AccName` 1.2 §4.3.2; CSS Scoping 1 §4 (flattened element tree),
/// WHATWG DOM §4.2.2.3–5 (slot assignment). `shadow_trees` maps each shadow
/// host id to the ordered children of its shadow root; `slot_assignments`
/// maps each slot id to its assigned light-tree nodes (an empty list makes the
/// slot's own DOM children its fallback). Slot elements are transparent in the
/// flattened tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapshotProjection {
    /// Per-node computed style and generated-content facts.
    pub facts: BTreeMap<u32, NodeFacts>,
    /// Shadow root children per shadow host id.
    pub shadow_trees: BTreeMap<u32, Vec<u32>>,
    /// Assigned light-tree nodes per slot id.
    pub slot_assignments: BTreeMap<u32, Vec<u32>>,
}

impl SnapshotProjection {
    /// Empty projection: no style facts and no shadow trees.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts facts for `id`.
    pub fn set_facts(&mut self, id: u32, facts: NodeFacts) {
        self.facts.insert(id, facts);
    }

    /// Builder form of [`Self::set_facts`].
    #[must_use]
    pub fn with_facts(mut self, id: u32, facts: NodeFacts) -> Self {
        self.set_facts(id, facts);
        self
    }

    /// Sets the ordered shadow-root children of `host`.
    pub fn set_shadow_tree(&mut self, host: u32, children: Vec<u32>) {
        self.shadow_trees.insert(host, children);
    }

    /// Builder form of [`Self::set_shadow_tree`].
    #[must_use]
    pub fn with_shadow_tree(mut self, host: u32, children: Vec<u32>) -> Self {
        self.set_shadow_tree(host, children);
        self
    }

    /// Sets the assigned light-tree nodes of `slot`.
    pub fn set_slot_assignment(&mut self, slot: u32, assigned: Vec<u32>) {
        self.slot_assignments.insert(slot, assigned);
    }

    /// Builder form of [`Self::set_slot_assignment`].
    #[must_use]
    pub fn with_slot_assignment(mut self, slot: u32, assigned: Vec<u32>) -> Self {
        self.set_slot_assignment(slot, assigned);
        self
    }
}

/// Validated node list. Construct it with [`Snapshot::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    nodes: Vec<SnapshotNode>,
    projection: SnapshotProjection,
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
    /// A projection map references `node`, which is not in the snapshot.
    UnknownProjectionNode(u32),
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
            Self::UnknownProjectionNode(node) => {
                write!(
                    formatter,
                    "projection references missing snapshot node {node}"
                )
            }
        }
    }
}

impl std::error::Error for SnapshotError {}

impl Snapshot {
    /// Validate `nodes` and keep them in the order given.
    ///
    /// # Errors
    /// Duplicate ids, a missing parent, a parent cycle, or id `0`.
    pub fn new(nodes: Vec<SnapshotNode>) -> Result<Self, SnapshotError> {
        Self::with_projection(nodes, SnapshotProjection::default())
    }

    /// Validate `nodes` together with style, generated-content, and shadow
    /// projection facts.
    ///
    /// # Errors
    /// The node errors of [`Snapshot::new`], or a projection entry that names
    /// an id absent from `nodes`.
    pub fn with_projection(
        nodes: Vec<SnapshotNode>,
        projection: SnapshotProjection,
    ) -> Result<Self, SnapshotError> {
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
        let check = |id: u32| -> Result<(), SnapshotError> {
            if by_id.contains_key(&id) {
                Ok(())
            } else {
                Err(SnapshotError::UnknownProjectionNode(id))
            }
        };
        for &id in projection.facts.keys() {
            check(id)?;
        }
        for (&host, children) in &projection.shadow_trees {
            check(host)?;
            for &child in children {
                check(child)?;
            }
        }
        for (&slot, assigned) in &projection.slot_assignments {
            check(slot)?;
            for &node in assigned {
                check(node)?;
            }
        }
        Ok(Self { nodes, projection })
    }

    /// Nodes in insertion order.
    #[must_use]
    pub fn nodes(&self) -> &[SnapshotNode] {
        &self.nodes
    }

    /// Style, generated-content, and shadow projection supplied at construction.
    #[must_use]
    pub fn projection(&self) -> &SnapshotProjection {
        &self.projection
    }

    /// Facts for `id`, when the projection supplied them.
    #[must_use]
    pub fn facts(&self, id: u32) -> Option<&NodeFacts> {
        self.projection.facts.get(&id)
    }
}

pub(crate) struct Forest<'a> {
    nodes: &'a [SnapshotNode],
    by_id: BTreeMap<u32, usize>,
    /// Flattened-tree children (shadow hosts replaced by shadow roots, slots
    /// replaced by assigned nodes or fallback).
    children: BTreeMap<u32, Vec<u32>>,
    parents: BTreeMap<u32, u32>,
    facts: &'a BTreeMap<u32, NodeFacts>,
    pub(crate) roots: Vec<u32>,
    pub(crate) order: Vec<u32>,
    element_ids: BTreeMap<String, u32>,
    /// Visible `<label>` elements in tree order, for repeated name lookups.
    labels: Vec<u32>,
    /// Visible `aria-owns` target -> owner edges in document order.
    reparented: Vec<(u32, u32)>,
}

impl<'a> Forest<'a> {
    pub(crate) fn index(snapshot: &'a Snapshot) -> Self {
        let mut by_id = BTreeMap::new();
        let mut dom_children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (index, node) in snapshot.nodes.iter().enumerate() {
            by_id.insert(node.id, index);
            if let Some(parent) = node.parent {
                dom_children.entry(parent).or_default().push(node.id);
            }
        }
        let projection = &snapshot.projection;
        let slot_ids: BTreeSet<u32> = projection.slot_assignments.keys().copied().collect();
        let slot_content = |id: u32| -> Vec<u32> {
            if slot_ids.contains(&id)
                && let Some(assigned) = projection.slot_assignments.get(&id)
                && !assigned.is_empty()
            {
                return assigned.clone();
            }
            if let Some(shadow) = projection.shadow_trees.get(&id) {
                return shadow.clone();
            }
            dom_children.get(&id).cloned().unwrap_or_default()
        };
        let expand_slots = |raw: &[u32]| -> Vec<u32> {
            let mut out = Vec::new();
            let mut stack: Vec<u32> = raw.iter().rev().copied().collect();
            let limit = snapshot.nodes.len().saturating_mul(4).saturating_add(8);
            let mut steps = 0usize;
            while let Some(id) = stack.pop() {
                steps += 1;
                if steps > limit {
                    break;
                }
                if slot_ids.contains(&id) {
                    let content = slot_content(id);
                    for child in content.into_iter().rev() {
                        stack.push(child);
                    }
                } else {
                    out.push(id);
                }
            }
            out
        };
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for node in &snapshot.nodes {
            let flat = expand_slots(&slot_content(node.id));
            children.insert(node.id, flat);
        }
        let mut parents = BTreeMap::new();
        for (&parent, kids) in &children {
            for &kid in kids {
                if kid != parent {
                    parents.entry(kid).or_insert(parent);
                }
            }
        }
        let mut roots = Vec::new();
        for node in &snapshot.nodes {
            if node.parent.is_none() && !parents.contains_key(&node.id) {
                roots.push(node.id);
            }
        }
        let order = preorder(&roots, &children);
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
        let mut forest = Self {
            nodes: &snapshot.nodes,
            by_id,
            children,
            parents,
            facts: &projection.facts,
            roots,
            order,
            element_ids,
            labels: Vec::new(),
            reparented: Vec::new(),
        };
        forest.labels = forest
            .order
            .iter()
            .copied()
            .filter(|id| {
                forest.node(*id).is_some_and(|node| local_eq(node, "label"))
                    && !forest.is_hidden(*id)
            })
            .collect();
        forest.reparented = crate::name::resolve_reparented(&forest);
        forest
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

    pub(crate) fn reparented(&self) -> &[(u32, u32)] {
        &self.reparented
    }

    pub(crate) fn parent_of(&self, id: u32) -> Option<u32> {
        self.parents
            .get(&id)
            .copied()
            .or_else(|| self.node(id).and_then(|node| node.parent))
    }

    pub(crate) fn display(&self, id: u32) -> Display {
        self.facts
            .get(&id)
            .map_or(Display::Inline, |facts| facts.display)
    }

    pub(crate) fn visibility(&self, id: u32) -> Visibility {
        if let Some(facts) = self.facts.get(&id) {
            return facts.visibility;
        }
        if self.node(id).is_some_and(is_text)
            && let Some(parent) = self.parent_of(id)
        {
            return self.visibility(parent);
        }
        Visibility::Visible
    }

    pub(crate) fn text_transform(&self, id: u32) -> TextTransform {
        if let Some(facts) = self.facts.get(&id) {
            return facts.text_transform;
        }
        if self.node(id).is_some_and(is_text)
            && let Some(parent) = self.parent_of(id)
        {
            return self.text_transform(parent);
        }
        TextTransform::None
    }

    /// Text after the node's computed `text-transform`.
    pub(crate) fn transformed_text(&self, id: u32, text: &str) -> String {
        self.text_transform(id).apply(text)
    }

    pub(crate) fn generated_before(&self, id: u32) -> Option<&str> {
        self.facts.get(&id)?.before.as_deref()
    }

    pub(crate) fn generated_after(&self, id: u32) -> Option<&str> {
        self.facts.get(&id)?.after.as_deref()
    }

    pub(crate) fn generated_marker(&self, id: u32) -> Option<&str> {
        self.facts.get(&id)?.marker.as_deref()
    }

    /// Whether this node removes its entire subtree (`hidden`, `aria-hidden`,
    /// never-rendered metadata, or computed `display: none`).
    ///
    /// Spec: `AccName` 1.2 §4.3.2 step 2.1; CSS Display 3 §2.
    pub(crate) fn is_subtree_hidden(&self, id: u32) -> bool {
        self.node(id).is_some_and(is_hidden) || self.display(id).hides_subtree()
    }

    /// Whether `visibility: hidden`/`collapse` hides this node itself while a
    /// visible descendant may still contribute.
    ///
    /// Spec: CSS 2.2 §11.2; `AccName` 1.2 §4.3.2 step 2.1.
    pub(crate) fn is_self_hidden(&self, id: u32) -> bool {
        self.visibility(id).hides_self()
    }

    /// Subtree-hidden or visibility-hidden.
    pub(crate) fn is_hidden(&self, id: u32) -> bool {
        self.is_subtree_hidden(id) || self.is_self_hidden(id)
    }

    /// The control a `<label>` labels, per WHATWG HTML §4.10.4: the `for`
    /// target when present and labelable, otherwise the first labelable
    /// descendant in tree order.
    pub(crate) fn labelled_control(&self, label_id: u32) -> Option<u32> {
        let label = self.node(label_id)?;
        if !local_eq(label, "label") {
            return None;
        }
        if let Some(target) = attribute(label, "for") {
            let target_id = self.element_id(target)?;
            let target_node = self.node(target_id)?;
            if is_html_labelable(target_node) {
                return Some(target_id);
            }
            return None;
        }
        self.first_labelable(label_id)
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
        for candidate in &self.labels {
            let Some(label) = self.node(*candidate) else {
                continue;
            };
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

/// Whether the element's character data is source, stylesheet, or metadata
/// text that the rendering rules never paint.
///
/// A snapshot carries no computed style, so display-driven exclusion
/// (`display: none`, `visibility: hidden`) is out of this crate's reach; this
/// covers only the subtrees no author stylesheet can turn into page content.
/// `noscript` is absent because this engine's parser runs with scripting
/// disabled, so its children are ordinary rendered content.
const UNRENDERED: &[&str] = &["head", "script", "style", "template", "title"];

pub(crate) fn is_unrendered(node: &SnapshotNode) -> bool {
    UNRENDERED.iter().any(|name| local_eq(node, name))
}

/// Whether the node is never rendered regardless of styles.
///
/// Covers the `hidden` attribute, `aria-hidden="true"`, and the never-rendered
/// metadata subtrees of [`is_unrendered`]: source text in `<style>`/`<script>`
/// and a document's `<title>` are not page text, so they must not reach the
/// text of an exposed ancestor or a name-from-content computation. Computed
/// `display: none` and `visibility` are added by [`Forest`] from
/// [`NodeFacts`].
pub(crate) fn is_hidden(node: &SnapshotNode) -> bool {
    node.attributes
        .iter()
        .any(|attribute| attribute.name.eq_ignore_ascii_case("hidden"))
        || attribute(node, "aria-hidden").is_some_and(|value| value.eq_ignore_ascii_case("true"))
        || is_unrendered(node)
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
