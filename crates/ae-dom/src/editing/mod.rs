//! Boundary-point ranges and one document selection.
//!
//! Spec: WHATWG DOM §5.2 (boundary points), §5.6 (live ranges, the `Range`
//! mutation surface, and range stringification), §5.5 (`StaticRange`), and
//! §4.2.3 (tree mutation). Registered ranges are live and document-owned. The
//! [`Range`] value is a snapshot type; the spec method surface is exposed on
//! [`Document`] keyed by [`LiveRangeId`] in [`range`], while the document
//! selection's stored points track insertion and removal.
//! Offsets are UTF-16 code units. An offset that would split a supplementary
//! scalar is [`crate::DomError::IndexSize`]. Character data replacement, text
//! splitting, `normalize()`, and `deleteContents` update live ranges.
//! `moveBefore()`, `execCommand`, `designMode`, and `EditContext` are absent.

mod clipboard;
mod data;
mod drag;
mod find;
mod host;
mod live;
mod normalize;
mod range;
mod static_range;
mod utf16;

pub(crate) use drag::DragState;
pub use drag::{DragOperation, EffectAllowed};
pub use host::ContentEditableState;
pub use live::LiveRangeId;
pub(crate) use live::LiveRangeRegistry;
pub use range::CompareHow;
pub use static_range::StaticRange;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use ae_base::NodeSlot;

use crate::DomError;
use crate::document::{Document, NodeKind};

pub(crate) use utf16::{byte_index, slice, unit_len};

/// Which boundary a collapsed range keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollapseTo {
    /// Move the end to the start.
    Start,
    /// Move the start to the end.
    End,
}

/// A boundary point. Validity is checked when a range is set or read.
///
/// Spec: WHATWG DOM §5.2 (boundary points).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundaryPoint {
    /// Node that anchors the point.
    pub node: NodeSlot,
    /// UTF-16 offset in a text node, or a child index in any other node.
    pub offset: u32,
}

/// An ordered range value. The start is not after the end at the time of [`Range::set`].
///
/// This value is a snapshot boundary-point pair. Document-owned ranges created
/// with [`Document::create_range`] are live; copying this value does not register it.
///
/// Spec: WHATWG DOM §5.3 (ranges) and §5.6 (live ranges).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    start: BoundaryPoint,
    end: BoundaryPoint,
}

/// The document's single selection. `None` extracts as an empty string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    range: Option<Range>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointOrder {
    Before,
    Equal,
    After,
}

impl Selection {
    /// The range stored in this selection value, if one has been set.
    ///
    /// Tree mutations update the document's selection. Call [`Document::selection`]
    /// again after a mutation; an already copied [`Selection`] value cannot move by
    /// itself.
    #[must_use]
    pub const fn range(self) -> Option<Range> {
        self.range
    }
}

impl Range {
    /// Stores an ordered range. Reversed points are swapped.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`], [`DomError::IndexSize`], or
    /// [`DomError::WrongDocument`].
    pub fn set(
        document: &Document,
        start_node: NodeSlot,
        start_offset: u32,
        end_node: NodeSlot,
        end_offset: u32,
    ) -> Result<Self, DomError> {
        let mut start = validate_point(document, start_node, start_offset)?;
        let mut end = validate_point(document, end_node, end_offset)?;
        if point_order(document, start, end)? == PointOrder::After {
            std::mem::swap(&mut start, &mut end);
        }
        Ok(Self { start, end })
    }

    /// Builds a range from boundary points that were already validated, in the
    /// order given. Callers validating points against different documents (a
    /// selection spanning trees) use this instead of [`Self::set`].
    #[must_use]
    pub const fn from_points(start: BoundaryPoint, end: BoundaryPoint) -> Self {
        Self { start, end }
    }

    /// Start boundary.
    #[must_use]
    pub const fn start(self) -> BoundaryPoint {
        self.start
    }

    /// End boundary.
    #[must_use]
    pub const fn end(self) -> BoundaryPoint {
        self.end
    }

    /// Whether both boundaries are the same point.
    #[must_use]
    pub fn is_collapsed(self) -> bool {
        self.start.node == self.end.node && self.start.offset == self.end.offset
    }

    /// Collapses this range to one of its boundaries.
    pub const fn collapse(&mut self, to: CollapseTo) {
        match to {
            CollapseTo::Start => self.end = self.start,
            CollapseTo::End => self.start = self.end,
        }
    }

    /// Selected string, using the WHATWG range stringifier.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`], [`DomError::IndexSize`], or
    /// [`DomError::WrongDocument`] when a boundary no longer names a point in
    /// the tree.
    pub fn extract(&self, document: &Document) -> Result<String, DomError> {
        stringify(document, self)
    }
}

impl Document {
    /// Replaces the selection with an ordered range.
    ///
    /// The stored boundary points are live for later tree insertion and removal,
    /// using the mutation rules in WHATWG DOM §4.2.3 and §5.6.
    ///
    /// # Errors
    /// Returns the same errors as [`Range::set`].
    pub fn set_selection(
        &mut self,
        start_node: NodeSlot,
        start_offset: u32,
        end_node: NodeSlot,
        end_offset: u32,
    ) -> Result<(), DomError> {
        self.selection.range = Some(Range::set(
            self,
            start_node,
            start_offset,
            end_node,
            end_offset,
        )?);
        Ok(())
    }

    /// Stores an already-ordered range as the selection.
    ///
    /// Use this when the points were validated in their own documents; the two
    /// ends may then belong to different trees.
    pub fn set_selection_range(&mut self, range: Range) {
        self.selection.range = Some(range);
    }

    /// Validates one boundary point against this document.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale slot,
    /// [`DomError::InvalidNodeType`] for a doctype, [`DomError::IndexSize`] for an
    /// offset past the node or inside a surrogate pair.
    pub fn validate_boundary_point(
        &self,
        node: NodeSlot,
        offset: u32,
    ) -> Result<BoundaryPoint, DomError> {
        validate_point(self, node, offset)
    }

    /// Order of two boundary points inside this document.
    ///
    /// # Errors
    /// Returns [`DomError::WrongDocument`] when the points are in different trees.
    pub fn compare_boundary_points(
        &self,
        start: BoundaryPoint,
        end: BoundaryPoint,
    ) -> Result<PointOrder, DomError> {
        point_order(self, start, end)
    }

    /// A snapshot of the current selection.
    ///
    /// The document's stored selection is live, but this returned value is not;
    /// call this method again after tree mutation.
    #[must_use]
    pub const fn selection(&self) -> Selection {
        self.selection
    }

    /// Whether `node` lies entirely inside the document selection.
    ///
    /// Spec: WHATWG DOM §5.6 (contained: `(node, 0)` is after the range start
    /// and `(node, length)` is before the range end). An empty or collapsed
    /// selection contains nothing. CSS Pseudo-Elements 4 §3.2 paints the
    /// highlight over that contained range.
    ///
    /// # Errors
    /// Returns a boundary error when the stored range or `node` is not a point
    /// in this tree.
    pub fn selection_contains_node(&self, node: NodeSlot) -> Result<bool, DomError> {
        let Some(range) = self.selection.range else {
            return Ok(false);
        };
        if range.is_collapsed() {
            return Ok(false);
        }
        contained(self, range.start(), range.end(), node)
    }

    /// Dissociates the selection from its range.
    ///
    /// Spec: Selection API §Selection interface (`removeAllRanges` and its
    /// `empty` alias). An empty selection has no anchor, no focus, and a
    /// `rangeCount` of zero.
    pub fn clear_selection(&mut self) {
        self.selection.range = None;
    }

    /// Collapses the selection. An empty selection is [`DomError::NotFound`].
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when nothing is selected, or a boundary
    /// error when a stored point is no longer in the tree.
    pub fn collapse_selection(&mut self, to: CollapseTo) -> Result<(), DomError> {
        let Some(mut range) = self.selection.range else {
            return Err(DomError::NotFound);
        };
        validate_point(self, range.start.node, range.start.offset)?;
        validate_point(self, range.end.node, range.end.offset)?;
        range.collapse(to);
        self.selection.range = Some(range);
        Ok(())
    }

    /// Selected string, or `""` when the selection is empty.
    ///
    /// # Errors
    /// Returns a boundary error when the stored range no longer fits the tree.
    pub fn extract_selection(&self) -> Result<String, DomError> {
        let Some(range) = self.selection.range else {
            return Ok(String::new());
        };
        range.extract(self)
    }
}

/// Light-tree preorder starting at `start`, inclusive.
pub(crate) fn preorder(document: &Document, start: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
    document.must(start)?;
    let mut ordered = Vec::new();
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    let limit = document.columns.kind.len().saturating_add(1);
    while let Some(node) = stack.pop() {
        if ordered.len() > limit || !seen.insert(node) {
            continue;
        }
        ordered.push(node);
        let mut child_nodes = document.children(node);
        child_nodes.reverse();
        stack.extend(child_nodes);
    }
    Ok(ordered)
}

fn stringify(document: &Document, range: &Range) -> Result<String, DomError> {
    let start = validate_point(document, range.start.node, range.start.offset)?;
    let end = validate_point(document, range.end.node, range.end.offset)?;
    if point_order(document, start, end)? == PointOrder::After {
        return Err(DomError::IndexSize);
    }
    if start.node == end.node && is_text(document, start.node)? {
        let text = document.text(start.node)?;
        return Ok(slice(text, start.offset, end.offset)?.to_owned());
    }
    let mut extracted = String::new();
    if is_text(document, start.node)? {
        let text = document.text(start.node)?;
        let end_unit = unit_len(text)?;
        extracted.push_str(slice(text, start.offset, end_unit)?);
    }
    let root = document.tree_root(start.node)?;
    for node in preorder(document, root)? {
        if is_text(document, node)? && contained(document, start, end, node)? {
            extracted.push_str(document.text(node)?);
        }
    }
    if start.node != end.node && is_text(document, end.node)? {
        let text = document.text(end.node)?;
        extracted.push_str(slice(text, 0, end.offset)?);
    }
    Ok(extracted)
}

fn contained(
    document: &Document,
    start: BoundaryPoint,
    end: BoundaryPoint,
    node: NodeSlot,
) -> Result<bool, DomError> {
    let length = node_length(document, node)?;
    let at_start = BoundaryPoint { node, offset: 0 };
    let at_end = BoundaryPoint {
        node,
        offset: length,
    };
    let after_start = point_order(document, at_start, start)? == PointOrder::After;
    let before_end = point_order(document, at_end, end)? == PointOrder::Before;
    Ok(after_start && before_end)
}

fn validate_point(
    document: &Document,
    node: NodeSlot,
    offset: u32,
) -> Result<BoundaryPoint, DomError> {
    let index = document.must(node)?;
    // Spec: WHATWG DOM §5.6, set the start/set the end: a doctype is not a valid
    // boundary node. The host binding reports the spec's `InvalidNodeTypeError`.
    if document.columns.kind[index] == NodeKind::DocumentType {
        return Err(DomError::InvalidNodeType);
    }
    let length = node_length(document, node)?;
    if offset > length {
        return Err(DomError::IndexSize);
    }
    if is_character_data(document, node)? {
        byte_index(document.character_data(node)?, offset)?;
    }
    Ok(BoundaryPoint { node, offset })
}

fn node_length(document: &Document, node: NodeSlot) -> Result<u32, DomError> {
    document.node_length(node)
}

fn is_text(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    let index = document.must(node)?;
    Ok(document.columns.kind[index] == NodeKind::Text)
}

/// Whether `node` is `CharacterData` for the §5.6 extract, clone, and delete steps:
/// `Text`, `ProcessingInstruction`, or `Comment`.
pub(crate) fn is_character_data(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    let index = document.must(node)?;
    Ok(matches!(
        document.columns.kind[index],
        NodeKind::Text | NodeKind::ProcessingInstruction | NodeKind::Comment
    ))
}

fn point_order(
    document: &Document,
    start: BoundaryPoint,
    end: BoundaryPoint,
) -> Result<PointOrder, DomError> {
    let start_root = document.tree_root(start.node)?;
    let end_root = document.tree_root(end.node)?;
    if start_root != end_root {
        return Err(DomError::WrongDocument);
    }
    let order = preorder(document, start_root)?;
    let mut indexes = HashMap::with_capacity(order.len());
    for (index, node) in order.into_iter().enumerate() {
        indexes.insert(node, index);
    }
    compare_points(document, start, end, &indexes)
}

fn compare_points(
    document: &Document,
    start: BoundaryPoint,
    end: BoundaryPoint,
    indexes: &HashMap<NodeSlot, usize>,
) -> Result<PointOrder, DomError> {
    if start.node == end.node {
        return Ok(order_offsets(start.offset, end.offset));
    }
    let start_index = indexes
        .get(&start.node)
        .copied()
        .ok_or(DomError::InvalidNode)?;
    let end_index = indexes
        .get(&end.node)
        .copied()
        .ok_or(DomError::InvalidNode)?;
    if start_index > end_index {
        return Ok(invert(compare_points(document, end, start, indexes)?));
    }
    if let Some(child) = child_under(document, start.node, end.node)? {
        let child_index = index_of_child(document, start.node, child)?;
        if child_index < start.offset {
            return Ok(PointOrder::After);
        }
        return Ok(PointOrder::Before);
    }
    Ok(PointOrder::Before)
}

fn child_under(
    document: &Document,
    ancestor: NodeSlot,
    descendant: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    let mut node = descendant;
    let limit = document.columns.kind.len().saturating_add(1);
    for _ in 0..limit {
        let index = document.must(node)?;
        let Some(parent) = document.columns.parent[index] else {
            return Ok(None);
        };
        if parent == ancestor {
            return Ok(Some(node));
        }
        node = parent;
    }
    Err(DomError::InvalidNode)
}

fn index_of_child(document: &Document, parent: NodeSlot, child: NodeSlot) -> Result<u32, DomError> {
    let children = document.children(parent);
    let position = children
        .iter()
        .position(|candidate| *candidate == child)
        .ok_or(DomError::InvalidNode)?;
    u32::try_from(position).map_err(|_| DomError::Capacity)
}

fn order_offsets(left: u32, right: u32) -> PointOrder {
    match left.cmp(&right) {
        Ordering::Less => PointOrder::Before,
        Ordering::Equal => PointOrder::Equal,
        Ordering::Greater => PointOrder::After,
    }
}

fn invert(order: PointOrder) -> PointOrder {
    match order {
        PointOrder::Before => PointOrder::After,
        PointOrder::After => PointOrder::Before,
        PointOrder::Equal => PointOrder::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_strings_tree_order_and_rejects_bad_points() -> Result<(), DomError> {
        let mut document = Document::new()?;
        assert_eq!(document.extract_selection()?, "");
        assert_eq!(
            document.collapse_selection(CollapseTo::Start),
            Err(DomError::NotFound)
        );

        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let middle = document.create_text("cd")?;
        let last = document.create_text("ef")?;
        let emoji = document.create_text("a😀b")?;
        document.append_child(span, middle)?;
        document.append_child(div, first)?;
        document.append_child(div, span)?;
        document.append_child(div, last)?;
        document.append_child(div, emoji)?;
        document.append_child(document.root(), div)?;

        document.set_selection(first, 1, last, 1)?;
        assert_eq!(document.extract_selection()?, "bcde");
        document.set_selection(div, 0, div, 1)?;
        assert_eq!(document.extract_selection()?, "ab");

        document.set_selection(first, 2, first, 1)?;
        let range = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(range.start().offset, 1);
        assert_eq!(range.end().offset, 2);
        assert_eq!(document.extract_selection()?, "b");
        document.collapse_selection(CollapseTo::End)?;
        let collapsed = document.selection().range().ok_or(DomError::NotFound)?;
        assert!(collapsed.is_collapsed());
        assert_eq!(collapsed.start().offset, 2);
        assert_eq!(document.extract_selection()?, "");

        assert_eq!(
            document.set_selection(emoji, 2, emoji, 3),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            document.set_selection(emoji, 0, emoji, 5),
            Err(DomError::IndexSize)
        );
        let fragment = document.create_document_fragment()?;
        let other = document.create_text("z")?;
        document.append_child(fragment, other)?;
        assert_eq!(
            document.set_selection(first, 0, other, 0),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }
}
