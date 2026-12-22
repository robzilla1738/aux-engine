//! The WHATWG DOM `Range` mutation surface over document-owned live ranges.
//!
//! Spec: WHATWG DOM §5.6 (`Range`, including clone the contents, extract a range,
//! insert node, and `surroundContents`), and §5.2 (boundary-point position).
//! [`Range`] itself stays a snapshot value; a live range is addressed by
//! [`LiveRangeId`], and each method below documents the spec member it
//! implements. Writes go through the same registry the tree-mutation steps use,
//! so the range and the document selection stay valid without stale slots.
//! `isPointInRange`, `intersectsNode`, `commonAncestorContainer`, `cloneRange`,
//! and the no-op `detach` live here beside the §5.6 mutation members.

use std::cmp::Ordering;

use ae_base::NodeSlot;

use crate::DomError;
use crate::document::{Document, NodeKind};

use super::live::{LiveRangeId, RangeTarget};
use super::{
    BoundaryPoint, CollapseTo, PointOrder, Range, child_under, contained, index_of_child,
    is_character_data, is_text, point_order, slice, validate_point,
};

/// The `how` argument of [`Document::range_compare_boundary_points`].
///
/// Spec: WHATWG DOM §5.6, `START_TO_START` = 0, `START_TO_END` = 1,
/// `END_TO_END` = 2, and `END_TO_START` = 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareHow {
    /// Compare this range's start with the source range's start.
    StartToStart,
    /// Compare this range's end with the source range's start.
    StartToEnd,
    /// Compare this range's end with the source range's end.
    EndToEnd,
    /// Compare this range's start with the source range's end.
    EndToStart,
}

impl CompareHow {
    /// The spec's `unsigned short` constant for this mode.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::StartToStart => 0,
            Self::StartToEnd => 1,
            Self::EndToEnd => 2,
            Self::EndToStart => 3,
        }
    }
}

impl TryFrom<u16> for CompareHow {
    type Error = DomError;

    /// Maps the spec's `unsigned short` to a mode.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] for any value other than 0 through 3,
    /// matching the spec's `NotSupportedError`.
    fn try_from(value: u16) -> Result<Self, DomError> {
        match value {
            0 => Ok(Self::StartToStart),
            1 => Ok(Self::StartToEnd),
            2 => Ok(Self::EndToEnd),
            3 => Ok(Self::EndToStart),
            _ => Err(DomError::NotSupported),
        }
    }
}

impl Document {
    /// Writes a new start boundary point, moving the end when needed.
    ///
    /// Spec: WHATWG DOM §5.6, `setStart`. When `node` is in another tree, or the
    /// point is after the current end, the end moves to the point first, so the
    /// range stays ordered.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle,
    /// [`DomError::InvalidNode`] for a stale node, or [`DomError::IndexSize`]
    /// when `offset` is past the node or splits a Unicode scalar.
    pub fn range_set_start(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
        offset: u32,
    ) -> Result<(), DomError> {
        let range = set_start(self, self.range(id)?, node, offset)?;
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Writes a new end boundary point, moving the start when needed.
    ///
    /// Spec: WHATWG DOM §5.6, `setEnd`. When `node` is in another tree, or the
    /// point is before the current start, the start moves to the point first.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::range_set_start`].
    pub fn range_set_end(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
        offset: u32,
    ) -> Result<(), DomError> {
        let range = set_end(self, self.range(id)?, node, offset)?;
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Sets the end boundary to `point`, collapsing when `collapse` says so.
    ///
    /// The caller decides `collapse` because it may hold the range endpoints in
    /// other documents (WHATWG DOM §5.6 compares trees and positions).
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for an unknown live range.
    pub fn range_set_end_collapsing(
        &mut self,
        id: LiveRangeId,
        point: BoundaryPoint,
        collapse: bool,
    ) -> Result<(), DomError> {
        let range = set_end_with(self.range(id)?, point, collapse);
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// [`Self::range_set_end_collapsing`] for the start boundary.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for an unknown live range.
    pub fn range_set_start_collapsing(
        &mut self,
        id: LiveRangeId,
        point: BoundaryPoint,
        collapse: bool,
    ) -> Result<(), DomError> {
        let range = set_start_with(self.range(id)?, point, collapse);
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Sets the start boundary just before `node`.
    ///
    /// Spec: WHATWG DOM §5.6, `setStartBefore`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` has no parent, or the
    /// errors of [`Self::range_set_start`].
    pub fn range_set_start_before(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
    ) -> Result<(), DomError> {
        let point = sibling_point(self, node, 0)?;
        self.range_set_start(id, point.node, point.offset)
    }

    /// Sets the start boundary just after `node`.
    ///
    /// Spec: WHATWG DOM §5.6, `setStartAfter`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` has no parent, or the
    /// errors of [`Self::range_set_start`].
    pub fn range_set_start_after(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
    ) -> Result<(), DomError> {
        let point = sibling_point(self, node, 1)?;
        self.range_set_start(id, point.node, point.offset)
    }

    /// Sets the end boundary just before `node`.
    ///
    /// Spec: WHATWG DOM §5.6, `setEndBefore`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` has no parent, or the
    /// errors of [`Self::range_set_end`].
    pub fn range_set_end_before(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
    ) -> Result<(), DomError> {
        let point = sibling_point(self, node, 0)?;
        self.range_set_end(id, point.node, point.offset)
    }

    /// Sets the end boundary just after `node`.
    ///
    /// Spec: WHATWG DOM §5.6, `setEndAfter`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` has no parent, or the
    /// errors of [`Self::range_set_end`].
    pub fn range_set_end_after(&mut self, id: LiveRangeId, node: NodeSlot) -> Result<(), DomError> {
        let point = sibling_point(self, node, 1)?;
        self.range_set_end(id, point.node, point.offset)
    }

    /// Collapses the range to one of its boundaries.
    ///
    /// Spec: WHATWG DOM §5.6, `collapse(toStart)`.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle.
    pub fn range_collapse(&mut self, id: LiveRangeId, to: CollapseTo) -> Result<(), DomError> {
        let mut range = self.range(id)?;
        range.collapse(to);
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Selects one node and its whole subtree boundary.
    ///
    /// Spec: WHATWG DOM §5.6, `selectNode`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` has no parent, or the
    /// errors of [`Self::range_set_start`].
    pub fn range_select_node(&mut self, id: LiveRangeId, node: NodeSlot) -> Result<(), DomError> {
        let range = self.range(id)?;
        let parent = self.parent(node)?.ok_or(DomError::InvalidNodeType)?;
        let index = index_of_child(self, parent, node)?;
        let end_offset = index.checked_add(1).ok_or(DomError::Capacity)?;
        let range = set_start(self, range, parent, index)?;
        let range = set_end(self, range, parent, end_offset)?;
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Selects all children of `node`, or its whole character data.
    ///
    /// Spec: WHATWG DOM §5.6, `selectNodeContents`.
    ///
    /// # Errors
    /// Returns the errors of [`Self::range_set_start`] and
    /// [`Self::range_set_end`].
    pub fn range_select_node_contents(
        &mut self,
        id: LiveRangeId,
        node: NodeSlot,
    ) -> Result<(), DomError> {
        let range = self.range(id)?;
        let length = self.node_length(node)?;
        let range = set_start(self, range, node, 0)?;
        let range = set_end(self, range, node, length)?;
        self.set_range_target(RangeTarget::Live(id), range)
    }

    /// Reports where a point sits relative to the range: `Less` is −1, `Equal`
    /// is 0, and `Greater` is 1.
    ///
    /// Spec: WHATWG DOM §5.6, `comparePoint`.
    ///
    /// # Errors
    /// Returns [`DomError::WrongDocument`] when `node` is in another tree,
    /// [`DomError::NotFound`] for a released handle, [`DomError::InvalidNode`]
    /// for a stale node, or [`DomError::IndexSize`] when `offset` is past it.
    pub fn range_compare_point(
        &self,
        id: LiveRangeId,
        node: NodeSlot,
        offset: u32,
    ) -> Result<Ordering, DomError> {
        let range = self.range(id)?;
        if self.tree_root(range.start().node)? != self.tree_root(node)? {
            return Err(DomError::WrongDocument);
        }
        let point = validate_point(self, node, offset)?;
        if point_order(self, point, range.start())? == PointOrder::Before {
            return Ok(Ordering::Less);
        }
        if point_order(self, point, range.end())? == PointOrder::After {
            return Ok(Ordering::Greater);
        }
        Ok(Ordering::Equal)
    }

    /// Compares one boundary of this range with one boundary of `source`.
    ///
    /// Spec: WHATWG DOM §5.6, `compareBoundaryPoints(how, sourceRange)`. `Less`
    /// is −1, `Equal` is 0, and `Greater` is 1.
    ///
    /// # Errors
    /// Returns [`DomError::WrongDocument`] when the ranges are in different
    /// trees, [`DomError::NotFound`] for a released handle, or
    /// [`DomError::InvalidNode`] when a snapshotted boundary is stale.
    pub fn range_compare_boundary_points(
        &self,
        id: LiveRangeId,
        how: CompareHow,
        source: &Range,
    ) -> Result<Ordering, DomError> {
        let range = self.range(id)?;
        if self.tree_root(range.start().node)? != self.tree_root(source.start().node)? {
            return Err(DomError::WrongDocument);
        }
        let (this_point, source_point) = match how {
            CompareHow::StartToStart => (range.start(), source.start()),
            CompareHow::StartToEnd => (range.end(), source.start()),
            CompareHow::EndToEnd => (range.end(), source.end()),
            CompareHow::EndToStart => (range.start(), source.end()),
        };
        match point_order(self, this_point, source_point)? {
            PointOrder::Before => Ok(Ordering::Less),
            PointOrder::Equal => Ok(Ordering::Equal),
            PointOrder::After => Ok(Ordering::Greater),
        }
    }

    /// Clones the selected content into a new document fragment.
    ///
    /// Spec: WHATWG DOM §5.6, clone the contents of a range. Partially
    /// contained character data is cloned from the boundary offsets, and partially
    /// contained elements are cloned shallowly around a cloned subfragment. A
    /// contained doctype is a hierarchy failure, as §5.6 requires. The tree is not
    /// modified.
    ///
    /// # Errors
    /// Returns a boundary error when the stored points no longer fit the tree, or a
    /// table allocation error.
    pub fn range_clone_contents(&mut self, id: LiveRangeId) -> Result<NodeSlot, DomError> {
        let range = self.range(id)?;
        self.extract_range(range, true, None)
    }

    /// Deletes the selected content, collapsing the range at the removal point.
    ///
    /// Spec: WHATWG DOM §5.6, `deleteContents`.
    ///
    /// # Errors
    /// Returns a boundary error when the stored points no longer fit the tree,
    /// or [`DomError::NotFound`] for a released handle.
    pub fn range_delete_contents(&mut self, id: LiveRangeId) -> Result<(), DomError> {
        let range = self.range(id)?;
        self.delete_range(range, Some(RangeTarget::Live(id)))
    }

    /// Moves the selected content into a new document fragment, collapsing the
    /// range at the removal point.
    ///
    /// Spec: WHATWG DOM §5.6, extract a range.
    ///
    /// # Errors
    /// Returns a boundary error when the stored points no longer fit the tree,
    /// or a table allocation error.
    pub fn range_extract_contents(&mut self, id: LiveRangeId) -> Result<NodeSlot, DomError> {
        let range = self.range(id)?;
        self.extract_range(range, false, Some(RangeTarget::Live(id)))
    }

    /// Parses `html` in the context of the range's start node and returns a new
    /// `DocumentFragment`.
    ///
    /// Spec: DOM Parsing & Serialization §6 / WHATWG HTML §13.5,
    /// `Range.prototype.createContextualFragment`.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle or [`DomError::Capacity`]
    /// if the arena cannot allocate the parsed fragment.
    pub fn range_create_contextual_fragment(
        &mut self,
        id: LiveRangeId,
        is_html_document: bool,
        html: &str,
    ) -> Result<NodeSlot, DomError> {
        let start_node = self.range(id)?.start().node;
        self.create_contextual_fragment(Some(start_node), is_html_document, html)
    }

    /// The prospective target of a §5.6 "insert node into range": the parent
    /// that receives the insertion and the pre-split reference child.
    ///
    /// Spec: WHATWG DOM §5.6, insert node, steps 1–5: a comment or processing
    /// instruction start container, or a text start container without a
    /// parent, is a hierarchy failure before any mutation. Callers inserting a
    /// node of another document validate against this target first
    /// ([`Self::ensure_pre_insert_from`]) and adopt afterwards.
    ///
    /// # Errors
    /// Returns [`DomError::HierarchyRequest`] for an invalid start container,
    /// [`DomError::NotFound`] for a released handle, or a boundary error when
    /// the stored points no longer fit the tree.
    pub fn range_insert_target(
        &self,
        id: LiveRangeId,
    ) -> Result<(NodeSlot, Option<NodeSlot>), DomError> {
        let range = self.range(id)?;
        let start = validate_point(self, range.start().node, range.start().offset)?;
        let start_index = self.must(start.node)?;
        if matches!(
            self.columns.kind[start_index],
            NodeKind::Comment | NodeKind::ProcessingInstruction
        ) {
            return Err(DomError::HierarchyRequest);
        }
        let start_is_text = is_text(self, start.node)?;
        if start_is_text && self.parent(start.node)?.is_none() {
            return Err(DomError::HierarchyRequest);
        }
        let offset = usize::try_from(start.offset).map_err(|_| DomError::Capacity)?;
        let initial_reference = if start_is_text {
            Some(start.node)
        } else {
            self.children(start.node).get(offset).copied()
        };
        let parent = match initial_reference {
            Some(reference) => self.parent(reference)?.ok_or(DomError::InvalidNode)?,
            None => start.node,
        };
        Ok((parent, initial_reference))
    }

    /// Inserts `node` at the range's start, splitting a start character-data node
    /// first.
    ///
    /// Spec: WHATWG DOM §5.6, insert node. A comment start container is rejected
    /// before any mutation, a document fragment contributes its children, and a
    /// collapsed range grows its end over the inserted content.
    ///
    /// # Errors
    /// Returns [`DomError::HierarchyRequest`] when the start node cannot accept
    /// the insertion, [`DomError::NotFound`] for a released handle, or a
    /// boundary error when the stored points no longer fit the tree.
    pub fn range_insert_node(&mut self, id: LiveRangeId, node: NodeSlot) -> Result<(), DomError> {
        let range = self.range(id)?;
        let start = validate_point(self, range.start().node, range.start().offset)?;
        self.must(node)?;
        if start.node == node {
            return Err(DomError::HierarchyRequest);
        }
        let (parent, initial_reference) = self.range_insert_target(id)?;
        let start_is_text = is_text(self, start.node)?;
        self.ensure_pre_insert(parent, node, initial_reference)?;
        let initial_reference = if start_is_text {
            Some(self.split_text(start.node, start.offset)?)
        } else {
            initial_reference
        };
        let reference = if initial_reference == Some(node) {
            self.next_sibling(node)?
        } else {
            initial_reference
        };
        if self.parent(node)?.is_some() {
            self.remove_node(node, false)?;
        }
        let offset = match reference {
            Some(reference) => index_of_child(self, parent, reference)?,
            None => self.node_length(parent)?,
        };
        let added = if self.kind(node)? == NodeKind::DocumentFragment {
            self.node_length(node)?
        } else {
            1
        };
        let new_offset = offset.checked_add(added).ok_or(DomError::Capacity)?;
        match reference {
            Some(reference) => self.insert_before(parent, node, reference)?,
            None => self.append_child(parent, node)?,
        };
        let current = self.range(id)?;
        if current.is_collapsed() {
            let end = BoundaryPoint {
                node: parent,
                offset: new_offset,
            };
            self.set_range_target(
                RangeTarget::Live(id),
                Range::from_points(current.start(), end),
            )?;
        }
        Ok(())
    }

    /// Wraps the range content in `new_parent`.
    ///
    /// Spec: WHATWG DOM §5.6, `surroundContents`. A partially contained non-`Text`
    /// node is [`DomError::InvalidState`]; `new_parent` must not be a document,
    /// document type, or document fragment, which is [`DomError::InvalidNode`]. The
    /// spec deliberately leaves `CharacterData` unchecked here, so it reaches the
    /// later hierarchy failure.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`], [`DomError::InvalidNodeType`],
    /// [`DomError::NotFound`] for a released handle, or a boundary or hierarchy
    /// error from the extract and insert steps.
    pub fn range_surround_contents(
        &mut self,
        id: LiveRangeId,
        new_parent: NodeSlot,
    ) -> Result<(), DomError> {
        self.range_surround_pre_check_from(id, self, new_parent)?;
        let range = self.range(id)?;
        let fragment = self.extract_range(range, false, Some(RangeTarget::Live(id)))?;
        for child in self.children(new_parent) {
            self.remove_child(new_parent, child)?;
        }
        self.range_insert_node(id, new_parent)?;
        self.append_child(new_parent, fragment)?;
        self.range_select_node(id, new_parent)
    }

    /// The `surroundContents` checks that precede any mutation, for a
    /// `new_parent` that lives in `source` (this document itself for the
    /// same-document call).
    ///
    /// Spec: WHATWG DOM §5.6, `surroundContents`, steps 1–2: a partially
    /// contained non-`Text` node is [`DomError::InvalidState`], and a
    /// document, doctype, or fragment parent is [`DomError::InvalidNodeType`].
    /// Callers surrounding with a node of another document run this before
    /// extracting or adopting anything, so a failing call mutates neither
    /// tree.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`], [`DomError::InvalidNodeType`],
    /// [`DomError::NotFound`] for a released handle, or a boundary error when
    /// the stored points no longer fit the tree.
    pub fn range_surround_pre_check_from(
        &self,
        id: LiveRangeId,
        source: &Document,
        new_parent: NodeSlot,
    ) -> Result<(), DomError> {
        let range = self.range(id)?;
        for node in self.partially_contained_nodes(range)? {
            if !is_text(self, node)? {
                return Err(DomError::InvalidState);
            }
        }
        if matches!(
            source.kind(new_parent)?,
            NodeKind::Document | NodeKind::DocumentType | NodeKind::DocumentFragment
        ) {
            return Err(DomError::InvalidNodeType);
        }
        Ok(())
    }

    /// The selected string, using the existing WHATWG range stringifier.
    ///
    /// Spec: WHATWG DOM §5.6, `toString` (the stringifier).
    ///
    /// # Errors
    /// Returns a boundary error when the stored points no longer fit the tree,
    /// or [`DomError::NotFound`] for a released handle.
    pub fn range_to_string(&self, id: LiveRangeId) -> Result<String, DomError> {
        self.range(id)?.extract(self)
    }

    /// The common inclusive ancestor of both boundary nodes.
    ///
    /// Spec: WHATWG DOM §5.6, "get the common ancestor". The walk starts at the
    /// start container and rises until it also contains the end container, so a
    /// collapsed range answers the boundary node itself.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle, or
    /// [`DomError::InvalidNode`] when a stored boundary no longer names a node.
    pub fn range_common_ancestor(&self, id: LiveRangeId) -> Result<NodeSlot, DomError> {
        let range = self.range(id)?;
        self.common_ancestor(range.start(), range.end())
    }

    /// Whether a boundary point lies inside the range.
    ///
    /// Spec: WHATWG DOM §5.6, `isPointInRange`. A node in another tree answers
    /// `false` (never an error). A doctype is a hierarchy error before the offset
    /// is examined, and an offset past the node's length is a size error. The
    /// point is inclusive of both boundaries.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNodeType`] when `node` is a doctype, or
    /// [`DomError::InvalidNode`] for a stale
    /// slot, [`DomError::IndexSize`] when `offset` is past the node, or
    /// [`DomError::NotFound`] for a released handle.
    pub fn range_is_point_in_range(
        &self,
        id: LiveRangeId,
        node: NodeSlot,
        offset: u32,
    ) -> Result<bool, DomError> {
        let range = self.range(id)?;
        if self.tree_root(range.start().node)? != self.tree_root(node)? {
            return Ok(false);
        }
        if self.kind(node)? == NodeKind::DocumentType {
            return Err(DomError::InvalidNodeType);
        }
        if offset > self.node_length(node)? {
            return Err(DomError::IndexSize);
        }
        let point = BoundaryPoint { node, offset };
        if point_order(self, point, range.start())? == PointOrder::Before {
            return Ok(false);
        }
        if point_order(self, point, range.end())? == PointOrder::After {
            return Ok(false);
        }
        Ok(true)
    }

    /// Whether `node` intersects the range.
    ///
    /// Spec: WHATWG DOM §5.6, `intersectsNode`. A node in another tree answers
    /// `false`; a node with no parent (a detached root) always intersects.
    /// Otherwise the node intersects when the point before it is before the
    /// range's end and the point after it is after the range's start.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle, or
    /// [`DomError::InvalidNode`] when a stored boundary or `node` is stale.
    pub fn range_intersects_node(&self, id: LiveRangeId, node: NodeSlot) -> Result<bool, DomError> {
        let range = self.range(id)?;
        if self.tree_root(range.start().node)? != self.tree_root(node)? {
            return Ok(false);
        }
        let Some(parent) = self.parent(node)? else {
            return Ok(true);
        };
        let index = index_of_child(self, parent, node)?;
        let after = index.checked_add(1).ok_or(DomError::Capacity)?;
        let before_end = point_order(
            self,
            BoundaryPoint {
                node: parent,
                offset: index,
            },
            range.end(),
        )? == PointOrder::Before;
        let after_start = point_order(
            self,
            BoundaryPoint {
                node: parent,
                offset: after,
            },
            range.start(),
        )? == PointOrder::After;
        Ok(before_end && after_start)
    }

    /// Creates a second live range with the same boundary points.
    ///
    /// Spec: WHATWG DOM §5.6, `cloneRange`. The clone joins the document's live
    /// registry independently of `id`, so later tree mutation moves each range
    /// on its own; the two handles never alias.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle, or
    /// [`DomError::Capacity`] when the registry cannot allocate another slot.
    pub fn range_clone(&mut self, id: LiveRangeId) -> Result<LiveRangeId, DomError> {
        let range = self.range(id)?;
        self.live_ranges.insert(range)
    }

    /// `Range.detach()`: a compatibility no-op.
    ///
    /// Spec: WHATWG DOM §5.6, `detach`. The algorithm does nothing, so a live
    /// range keeps working exactly as the spec requires: calling `detach` twice,
    /// or `detach` then `cloneRange`, is legal. The handle is still resolved so a
    /// released range reports [`DomError::NotFound`] like every other member.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] for a released handle.
    pub fn range_detach(&self, id: LiveRangeId) -> Result<(), DomError> {
        self.range(id).map(|_| ())
    }

    /// Extracts or clones the range content per the §5.6 extract and clone steps.
    ///
    /// `target` receives the collapsing point before the partial data is
    /// trimmed; recursion on a temporary subrange passes `None`.
    fn extract_range(
        &mut self,
        range: Range,
        clone: bool,
        target: Option<RangeTarget>,
    ) -> Result<NodeSlot, DomError> {
        let fragment = self.create_document_fragment()?;
        let start = validate_point(self, range.start().node, range.start().offset)?;
        let end = validate_point(self, range.end().node, range.end().offset)?;
        if self.tree_root(start.node)? != self.tree_root(end.node)? {
            return Err(DomError::WrongDocument);
        }
        if point_order(self, start, end)? == PointOrder::After {
            return Err(DomError::IndexSize);
        }
        if start == end {
            return Ok(fragment);
        }
        if start.node == end.node && is_character_data(self, start.node)? {
            let data =
                slice(self.character_data(start.node)?, start.offset, end.offset)?.to_owned();
            let cloned = self.clone_character_data(start.node, &data)?;
            self.append_child(fragment, cloned)?;
            if !clone {
                let count = end
                    .offset
                    .checked_sub(start.offset)
                    .ok_or(DomError::IndexSize)?;
                self.delete_data(start.node, start.offset, count)?;
            }
            return Ok(fragment);
        }

        let common = self.common_ancestor(start, end)?;
        let first_partial = self.partial_child(common, start.node, end.node)?;
        let last_partial = self.partial_child(common, end.node, start.node)?;
        let contained_children = self.contained_children(common, start, end)?;
        for child in &contained_children {
            if self.kind(*child)? == NodeKind::DocumentType {
                return Err(DomError::HierarchyRequest);
            }
        }
        let (new_node, new_offset) = self.deletion_caret(start.node, start.offset, end.node)?;
        if !clone && let Some(target) = target {
            let point = BoundaryPoint {
                node: new_node,
                offset: new_offset,
            };
            self.set_range_target(target, Range::from_points(point, point))?;
        }

        if let Some(node) = first_partial {
            if is_character_data(self, node)? {
                let length = self.node_length(node)?;
                let data = slice(self.character_data(node)?, start.offset, length)?.to_owned();
                let cloned = self.clone_character_data(node, &data)?;
                self.append_child(fragment, cloned)?;
                if !clone {
                    let count = length
                        .checked_sub(start.offset)
                        .ok_or(DomError::IndexSize)?;
                    self.delete_data(node, start.offset, count)?;
                }
            } else {
                let shallow = self.clone_node(node, false)?;
                self.append_child(fragment, shallow)?;
                let subrange = Range::from_points(
                    start,
                    BoundaryPoint {
                        node,
                        offset: self.node_length(node)?,
                    },
                );
                let subfragment = self.extract_range(subrange, clone, None)?;
                self.append_child(shallow, subfragment)?;
            }
        }

        for child in contained_children {
            if clone {
                let cloned = self.clone_node(child, true)?;
                self.append_child(fragment, cloned)?;
            } else {
                self.append_child(fragment, child)?;
            }
        }

        if let Some(node) = last_partial {
            if is_character_data(self, node)? {
                let data = slice(self.character_data(node)?, 0, end.offset)?.to_owned();
                let cloned = self.clone_character_data(node, &data)?;
                self.append_child(fragment, cloned)?;
                if !clone {
                    self.delete_data(node, 0, end.offset)?;
                }
            } else {
                let shallow = self.clone_node(node, false)?;
                self.append_child(fragment, shallow)?;
                let subrange = Range::from_points(BoundaryPoint { node, offset: 0 }, end);
                let subfragment = self.extract_range(subrange, clone, None)?;
                self.append_child(shallow, subfragment)?;
            }
        }
        Ok(fragment)
    }

    /// A detached clone of the same character-data kind carrying `data`.
    ///
    /// Spec: WHATWG DOM §5.6, cloning part of a `CharacterData` node: clone the
    /// node, then set the clone's data to the substring.
    fn clone_character_data(&mut self, node: NodeSlot, data: &str) -> Result<NodeSlot, DomError> {
        match self.kind(node)? {
            NodeKind::Comment => self.create_comment(data),
            NodeKind::ProcessingInstruction => {
                let target = self.processing_instruction_target(node)?.to_owned();
                self.create_processing_instruction_raw(&target, data)
            }
            // A clone of a `CDATASection` is a `CDATASection` (WHATWG DOM §4.9,
            // cloning steps preserve the interface), even inside an HTML
            // document that could not create one directly.
            _ if self.is_cdata(self.must(node)?) => self.create_cdata_section_raw(data),
            _ => self.create_text(data),
        }
    }

    /// The node kind of `node`, or [`DomError::InvalidNode`] for a stale slot.
    fn kind(&self, node: NodeSlot) -> Result<NodeKind, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.kind[index])
    }

    /// The common inclusive ancestor of both boundaries.
    ///
    /// Spec: WHATWG DOM §5.6, get the common ancestor.
    fn common_ancestor(
        &self,
        start: BoundaryPoint,
        end: BoundaryPoint,
    ) -> Result<NodeSlot, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        let mut container = start.node;
        for _ in 0..limit {
            if self.inclusive_ancestor(container, end.node)? {
                return Ok(container);
            }
            container = self.parent(container)?.ok_or(DomError::InvalidNode)?;
        }
        Err(DomError::InvalidNode)
    }

    /// The child of `common` that is an inclusive ancestor of `from` but not of
    /// `other`, if one exists.
    ///
    /// Spec: WHATWG DOM §5.6, the first and last partially contained children.
    fn partial_child(
        &self,
        common: NodeSlot,
        from: NodeSlot,
        other: NodeSlot,
    ) -> Result<Option<NodeSlot>, DomError> {
        if from == common {
            return Ok(None);
        }
        let Some(child) = child_under(self, common, from)? else {
            return Ok(None);
        };
        if self.inclusive_ancestor(child, other)? {
            return Ok(None);
        }
        Ok(Some(child))
    }

    /// The children of `common` that are contained in the range, in tree order.
    ///
    /// Spec: WHATWG DOM §5.6, contained children.
    fn contained_children(
        &self,
        common: NodeSlot,
        start: BoundaryPoint,
        end: BoundaryPoint,
    ) -> Result<Vec<NodeSlot>, DomError> {
        let mut children = Vec::new();
        for child in self.children(common) {
            if contained(self, start, end, child)? {
                children.push(child);
            }
        }
        Ok(children)
    }

    /// Every node partially contained in `range`.
    ///
    /// Spec: WHATWG DOM §5.6, partially contained: an inclusive ancestor of one
    /// boundary node but not of the other.
    fn partially_contained_nodes(&self, range: Range) -> Result<Vec<NodeSlot>, DomError> {
        let start = range.start();
        let end = range.end();
        if start.node == end.node {
            return Ok(Vec::new());
        }
        let limit = self.columns.kind.len().saturating_add(1);
        let mut nodes = Vec::new();
        for boundary in [start.node, end.node] {
            let mut cursor = Some(boundary);
            for _ in 0..limit {
                let Some(node) = cursor else {
                    break;
                };
                let holds_start = self.inclusive_ancestor(node, start.node)?;
                let holds_end = self.inclusive_ancestor(node, end.node)?;
                if holds_start != holds_end {
                    nodes.push(node);
                }
                cursor = self.parent(node)?;
            }
        }
        Ok(nodes)
    }
}

/// Applies the §5.6 set-the-start steps.
///
/// Spec: WHATWG DOM §5.6 — the start always becomes `point`; the end collapses
/// onto it when the new point follows the current end or sits in another tree.
fn set_start(
    document: &Document,
    range: Range,
    node: NodeSlot,
    offset: u32,
) -> Result<Range, DomError> {
    let point = validate_point(document, node, offset)?;
    let collapse = document.tree_root(range.start().node)? != document.tree_root(point.node)?
        || point_order(document, point, range.end())? == PointOrder::After;
    Ok(set_start_with(range, point, collapse))
}

/// [`set_start`] with the collapse decision already made by the caller (a range
/// whose endpoints live in different documents).
#[must_use]
pub(crate) fn set_start_with(range: Range, point: BoundaryPoint, collapse: bool) -> Range {
    if collapse {
        return Range::from_points(point, point);
    }
    Range::from_points(point, range.end())
}

/// Applies the §5.6 set-the-end steps.
///
/// Spec: WHATWG DOM §5.6 — the end always becomes `point`; the start collapses
/// onto it when the new point precedes the current start or sits in another tree.
fn set_end(
    document: &Document,
    range: Range,
    node: NodeSlot,
    offset: u32,
) -> Result<Range, DomError> {
    let point = validate_point(document, node, offset)?;
    let collapse = document.tree_root(range.end().node)? != document.tree_root(point.node)?
        || point_order(document, point, range.start())? == PointOrder::Before;
    Ok(set_end_with(range, point, collapse))
}

/// [`set_end`] with the collapse decision already made by the caller.
#[must_use]
pub(crate) fn set_end_with(range: Range, point: BoundaryPoint, collapse: bool) -> Range {
    if collapse {
        return Range::from_points(point, point);
    }
    Range::from_points(range.start(), point)
}

/// The boundary point at `node`'s index plus `delta` in its parent.
fn sibling_point(
    document: &Document,
    node: NodeSlot,
    delta: u32,
) -> Result<BoundaryPoint, DomError> {
    let parent = document.parent(node)?.ok_or(DomError::InvalidNodeType)?;
    let index = index_of_child(document, parent, node)?;
    let offset = index.checked_add(delta).ok_or(DomError::Capacity)?;
    Ok(BoundaryPoint {
        node: parent,
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Namespace;
    use crate::editing::CollapseTo;

    fn point(node: NodeSlot, offset: u32) -> BoundaryPoint {
        BoundaryPoint { node, offset }
    }

    fn expect_range(
        document: &Document,
        id: LiveRangeId,
        start: (NodeSlot, u32),
        end: (NodeSlot, u32),
    ) -> Result<(), DomError> {
        let range = document.range(id)?;
        assert_eq!(range.start(), point(start.0, start.1));
        assert_eq!(range.end(), point(end.0, end.1));
        Ok(())
    }

    /// `<div>Hello <b>world</b>!</div>` in a connected document.
    fn greeting(
        document: &mut Document,
    ) -> Result<(NodeSlot, NodeSlot, NodeSlot, NodeSlot), DomError> {
        let div = document.create_element("div")?;
        let first = document.create_text("Hello ")?;
        let bold = document.create_element("b")?;
        let middle = document.create_text("world")?;
        let last = document.create_text("!")?;
        document.append_child(bold, middle)?;
        document.append_child(div, first)?;
        document.append_child(div, bold)?;
        document.append_child(div, last)?;
        document.append_child(document.root(), div)?;
        Ok((div, first, bold, last))
    }

    #[test]
    fn set_start_and_set_end_keep_the_start_before_the_end() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcd")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(text, 1, text, 3)?;

        document.range_set_start(id, text, 4)?;
        expect_range(&document, id, (text, 4), (text, 4))?;
        document.range_set_start(id, text, 0)?;
        expect_range(&document, id, (text, 0), (text, 4))?;
        document.range_set_end(id, text, 2)?;
        expect_range(&document, id, (text, 0), (text, 2))?;
        document.range_set_end(id, text, 0)?;
        expect_range(&document, id, (text, 0), (text, 0))?;

        document.range_set_start(id, paragraph, 0)?;
        expect_range(&document, id, (paragraph, 0), (text, 0))?;
        document.range_set_start(id, text, 2)?;
        expect_range(&document, id, (text, 2), (text, 2))?;
        document.range_set_end(id, paragraph, 1)?;
        expect_range(&document, id, (text, 2), (paragraph, 1))?;
        Ok(())
    }

    #[test]
    fn before_after_setters_use_parent_offsets_and_reject_roots() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("a")?;
        let middle = document.create_text("b")?;
        let last = document.create_text("c")?;
        document.append_child(paragraph, first)?;
        document.append_child(paragraph, middle)?;
        document.append_child(paragraph, last)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(paragraph, 1, paragraph, 1)?;

        document.range_set_start_before(id, middle)?;
        expect_range(&document, id, (paragraph, 1), (paragraph, 1))?;
        document.range_set_end_after(id, middle)?;
        expect_range(&document, id, (paragraph, 1), (paragraph, 2))?;
        document.range_set_start_after(id, middle)?;
        expect_range(&document, id, (paragraph, 2), (paragraph, 2))?;
        document.range_set_end_before(id, first)?;
        expect_range(&document, id, (paragraph, 0), (paragraph, 0))?;
        document.range_set_end_after(id, last)?;
        expect_range(&document, id, (paragraph, 0), (paragraph, 3))?;
        document.range_set_start_before(id, first)?;
        expect_range(&document, id, (paragraph, 0), (paragraph, 3))?;

        assert_eq!(
            document.range_set_start_before(id, document.root()),
            Err(DomError::InvalidNodeType)
        );
        assert_eq!(
            document.range_set_end_after(id, document.root()),
            Err(DomError::InvalidNodeType)
        );
        let detached = document.create_text("detached")?;
        assert_eq!(
            document.range_set_start_after(id, detached),
            Err(DomError::InvalidNodeType)
        );
        Ok(())
    }

    #[test]
    fn setters_reject_index_size_and_collapse_across_trees() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("abcd")?;
        let emoji = document.create_text("a😀b")?;
        let html = document.create_element("html")?;
        document.append_child(document.root(), html)?;
        let id = document.create_range(text, 0, text, 0)?;
        assert_eq!(
            document.range_set_start(id, text, 5),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            document.range_set_end(id, emoji, 5),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            document.range_set_start(id, emoji, 2),
            Err(DomError::IndexSize)
        );

        let fragment = document.create_document_fragment()?;
        let other = document.create_text("z")?;
        document.append_child(fragment, other)?;
        document.range_set_start(id, other, 1)?;
        expect_range(&document, id, (other, 1), (other, 1))?;
        assert_eq!(
            document.range_compare_point(id, text, 0),
            Err(DomError::WrongDocument)
        );
        let source = Range::set(&document, text, 0, text, 1)?;
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToStart, &source),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }

    #[test]
    fn collapse_select_node_and_select_node_contents() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let middle = document.create_text("cd")?;
        let emoji = document.create_text("a😀b")?;
        document.append_child(span, middle)?;
        document.append_child(div, first)?;
        document.append_child(div, span)?;
        document.append_child(div, emoji)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(div, 0, div, 2)?;

        document.range_collapse(id, CollapseTo::End)?;
        expect_range(&document, id, (div, 2), (div, 2))?;
        document.range_collapse(id, CollapseTo::Start)?;
        expect_range(&document, id, (div, 2), (div, 2))?;

        document.range_select_node(id, span)?;
        expect_range(&document, id, (div, 1), (div, 2))?;
        assert_eq!(
            document.range_select_node(id, document.root()),
            Err(DomError::InvalidNodeType)
        );

        document.range_select_node_contents(id, first)?;
        expect_range(&document, id, (first, 0), (first, 2))?;
        document.range_select_node_contents(id, span)?;
        expect_range(&document, id, (span, 0), (span, 1))?;
        document.range_select_node_contents(id, emoji)?;
        expect_range(&document, id, (emoji, 0), (emoji, 4))?;
        Ok(())
    }

    #[test]
    fn compare_point_classifies_before_inside_and_after() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcd")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(text, 1, text, 3)?;

        assert_eq!(document.range_compare_point(id, text, 0)?, Ordering::Less);
        assert_eq!(document.range_compare_point(id, text, 2)?, Ordering::Equal);
        assert_eq!(document.range_compare_point(id, text, 3)?, Ordering::Equal);
        assert_eq!(
            document.range_compare_point(id, text, 4)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_point(id, paragraph, 0)?,
            Ordering::Less
        );
        assert_eq!(
            document.range_compare_point(id, paragraph, 1)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_point(id, text, 5),
            Err(DomError::IndexSize)
        );
        let other = document.create_text("ox")?;
        assert_eq!(
            document.range_compare_point(id, other, 0),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }

    #[test]
    fn compare_boundary_points_covers_all_four_modes() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcd")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(text, 1, text, 3)?;

        let earlier = Range::set(&document, text, 0, text, 2)?;
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToStart, &earlier)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToEnd, &earlier)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::EndToEnd, &earlier)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::EndToStart, &earlier)?,
            Ordering::Less
        );

        let same = Range::set(&document, text, 1, text, 3)?;
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToStart, &same)?,
            Ordering::Equal
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::EndToEnd, &same)?,
            Ordering::Equal
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToEnd, &same)?,
            Ordering::Greater
        );
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::EndToStart, &same)?,
            Ordering::Less
        );

        assert_eq!(CompareHow::try_from(1), Ok(CompareHow::StartToEnd));
        assert_eq!(CompareHow::EndToStart.as_u16(), 3);
        assert_eq!(CompareHow::try_from(4), Err(DomError::NotSupported));
        let fragment = document.create_document_fragment()?;
        let detached = document.create_text("x")?;
        document.append_child(fragment, detached)?;
        let elsewhere = Range::set(&document, detached, 0, detached, 1)?;
        assert_eq!(
            document.range_compare_boundary_points(id, CompareHow::StartToStart, &elsewhere),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }

    #[test]
    fn extract_contents_splits_both_partial_texts_and_moves_contained_nodes() -> Result<(), DomError>
    {
        let mut document = Document::new()?;
        let (div, first, bold, last) = greeting(&mut document)?;
        let id = document.create_range(first, 3, last, 1)?;

        let fragment = document.range_extract_contents(id)?;
        assert_eq!(document.text(first)?, "Hel");
        assert_eq!(document.text(last)?, "");
        assert_eq!(document.parent(bold)?, Some(fragment));
        let children = document.children(div);
        assert_eq!(children, vec![first, last]);
        let picked = document.children(fragment);
        assert_eq!(picked.len(), 3);
        assert_eq!(document.text(picked[0])?, "lo ");
        assert_eq!(picked[1], bold);
        assert_eq!(document.text(picked[2])?, "!");
        expect_range(&document, id, (div, 1), (div, 1))?;
        assert_eq!(document.range_to_string(id)?, "");
        Ok(())
    }

    #[test]
    fn clone_contents_deep_clones_attributes_and_namespaces() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let middle = document.create_text("cd")?;
        let svg = document.create_element_ns(Namespace::Svg, "rect")?;
        document.set_attribute(paragraph, "id", "p1")?;
        document.set_attribute(svg, "width", "2")?;
        document.append_child(span, middle)?;
        document.append_child(paragraph, first)?;
        document.append_child(paragraph, span)?;
        document.append_child(paragraph, svg)?;
        document.append_child(div, paragraph)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(div, 0, div, 1)?;

        let fragment = document.range_clone_contents(id)?;
        let picked = document.children(fragment);
        assert_eq!(picked.len(), 1);
        let clone = picked[0];
        let clone_index = document.must(clone)?;
        assert_ne!(clone, paragraph);
        assert_eq!(document.attribute(clone, "id")?, Some("p1"));
        assert_eq!(document.children(clone).len(), 3);
        assert_eq!(
            document.text(document.first_child(clone)?.ok_or(DomError::NotFound)?)?,
            "ab"
        );
        let cloned_svg = document.last_child(clone)?.ok_or(DomError::NotFound)?;
        let svg_index = document.must(cloned_svg)?;
        assert_eq!(
            document.columns.namespace[clone_index],
            Some(Namespace::Html)
        );
        assert_eq!(document.columns.namespace[svg_index], Some(Namespace::Svg));
        assert_eq!(document.attribute(cloned_svg, "width")?, Some("2"));
        assert_eq!(document.children(paragraph).len(), 3);
        expect_range(&document, id, (div, 0), (div, 1))?;
        Ok(())
    }

    #[test]
    fn clone_and_extract_inside_one_text_node() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcdef")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(text, 1, text, 4)?;

        let cloned = document.range_clone_contents(id)?;
        let picked = document.children(cloned);
        assert_eq!(picked.len(), 1);
        assert_eq!(document.text(picked[0])?, "bcd");
        assert_eq!(document.text(text)?, "abcdef");
        expect_range(&document, id, (text, 1), (text, 4))?;

        let extracted = document.range_extract_contents(id)?;
        let picked = document.children(extracted);
        assert_eq!(picked.len(), 1);
        assert_eq!(document.text(picked[0])?, "bcd");
        assert_eq!(document.text(text)?, "aef");
        expect_range(&document, id, (text, 1), (text, 1))?;
        assert_eq!(document.range_to_string(id)?, "");
        Ok(())
    }

    #[test]
    fn clone_and_extract_inside_one_comment_node() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let comment = document.create_comment("abcdef")?;
        document.append_child(div, comment)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(comment, 1, comment, 4)?;

        assert_eq!(document.range_to_string(id)?, "");
        let cloned = document.range_clone_contents(id)?;
        let picked = document.children(cloned);
        assert_eq!(picked.len(), 1);
        assert_eq!(document.node_type(picked[0])?, 8);
        assert_eq!(document.character_data(picked[0])?, "bcd");
        assert_eq!(document.character_data(comment)?, "abcdef");
        expect_range(&document, id, (comment, 1), (comment, 4))?;

        let extracted = document.range_extract_contents(id)?;
        let picked = document.children(extracted);
        assert_eq!(picked.len(), 1);
        assert_eq!(document.node_type(picked[0])?, 8);
        assert_eq!(document.character_data(picked[0])?, "bcd");
        assert_eq!(document.character_data(comment)?, "aef");
        expect_range(&document, id, (comment, 1), (comment, 1))?;
        Ok(())
    }

    #[test]
    fn comment_nodes_move_as_whole_contained_children() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let comment = document.create_comment("note")?;
        let last = document.create_text("cd")?;
        document.append_child(div, first)?;
        document.append_child(div, comment)?;
        document.append_child(div, last)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(first, 1, last, 1)?;

        let extracted = document.range_extract_contents(id)?;
        assert_eq!(document.character_data(comment)?, "note");
        assert_eq!(document.parent(comment)?, Some(extracted));
        assert_eq!(document.children(div), vec![first, last]);
        assert_eq!(document.text(first)?, "a");
        assert_eq!(document.text(last)?, "d");
        expect_range(&document, id, (div, 1), (div, 1))?;
        Ok(())
    }

    #[test]
    fn range_methods_reject_comment_and_doctype_containers() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let doctype = document.create_document_type("html", "", "")?;
        let html = document.create_element("html")?;
        document.append_child(document.root(), doctype)?;
        document.append_child(document.root(), html)?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abc")?;
        document.append_child(paragraph, text)?;
        document.append_child(html, paragraph)?;

        assert_eq!(
            document.create_range(doctype, 0, doctype, 0),
            Err(DomError::InvalidNodeType)
        );
        let document_range = document.create_range(document.root(), 0, document.root(), 2)?;
        assert_eq!(
            document.range_clone_contents(document_range),
            Err(DomError::HierarchyRequest)
        );

        let comment = document.create_comment("note")?;
        document.append_child(paragraph, comment)?;
        let comment_id = document.create_range(comment, 1, comment, 1)?;
        let span = document.create_element("span")?;
        assert_eq!(
            document.range_insert_node(comment_id, span),
            Err(DomError::HierarchyRequest)
        );
        assert_eq!(document.parent(span)?, None);

        let text_id = document.create_range(text, 0, text, 1)?;
        assert_eq!(
            document.range_surround_contents(text_id, doctype),
            Err(DomError::InvalidNodeType)
        );

        // `deleteContents` has no doctype exception; it removes a contained doctype.
        document.range_delete_contents(document_range)?;
        assert_eq!(document.doctype()?, None);
        assert_eq!(document.parent(html)?, None);
        assert_eq!(
            document.range(document_range)?.start(),
            point(document.root(), 0)
        );
        Ok(())
    }

    #[test]
    fn delete_contents_trims_partial_texts_and_removes_contained_nodes() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let middle = document.create_text("cd")?;
        let last = document.create_text("ef")?;
        document.append_child(span, middle)?;
        document.append_child(div, first)?;
        document.append_child(div, span)?;
        document.append_child(div, last)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(first, 1, last, 1)?;

        document.range_delete_contents(id)?;
        assert_eq!(document.text(first)?, "a");
        assert_eq!(document.text(last)?, "f");
        assert!(document.parent(span)?.is_none());
        expect_range(&document, id, (div, 1), (div, 1))?;

        let collapsed = document.create_range(first, 0, first, 0)?;
        document.range_delete_contents(collapsed)?;
        assert_eq!(document.text(first)?, "a");
        expect_range(&document, collapsed, (first, 0), (first, 0))?;
        Ok(())
    }

    #[test]
    fn insert_node_splits_text_and_moves_fragment_children() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcdef")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let fragment = document.create_document_fragment()?;
        let fragment_text = document.create_text("X")?;
        let em = document.create_element("em")?;
        let nested = document.create_text("Y")?;
        document.append_child(em, nested)?;
        document.append_child(fragment, fragment_text)?;
        document.append_child(fragment, em)?;
        let id = document.create_range(text, 3, text, 3)?;

        document.range_insert_node(id, fragment)?;
        let children = document.children(paragraph);
        assert_eq!(children.len(), 4);
        assert_eq!(document.text(children[0])?, "abc");
        assert_eq!(children[1], fragment_text);
        assert_eq!(children[2], em);
        assert_eq!(document.text(children[3])?, "def");
        assert_eq!(document.parent(fragment_text)?, Some(paragraph));
        expect_range(&document, id, (text, 3), (paragraph, 3))?;

        let element = document.create_element("strong")?;
        document.range_insert_node(id, element)?;
        let children = document.children(paragraph);
        assert!(children.contains(&element));
        Ok(())
    }

    #[test]
    fn insert_node_rejects_detached_text_itself_and_document_parents() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let html = document.create_element("html")?;
        document.append_child(document.root(), html)?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcd")?;
        document.append_child(paragraph, text)?;
        document.append_child(html, paragraph)?;

        let detached = document.create_text("lonely")?;
        let detached_id = document.create_range(detached, 0, detached, 0)?;
        let em = document.create_element("em")?;
        assert_eq!(
            document.range_insert_node(detached_id, em),
            Err(DomError::HierarchyRequest)
        );
        let id = document.create_range(text, 1, text, 2)?;
        assert_eq!(
            document.range_insert_node(id, text),
            Err(DomError::HierarchyRequest)
        );
        let root_id = document.create_range(document.root(), 1, document.root(), 1)?;
        let block = document.create_element("div")?;
        assert_eq!(
            document.range_insert_node(root_id, block),
            Err(DomError::HierarchyRequest)
        );
        Ok(())
    }

    #[test]
    fn surround_contents_wraps_the_range_and_selects_the_wrapper() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let (div, first, bold, last) = greeting(&mut document)?;
        let id = document.create_range(first, 3, last, 1)?;
        let wrapper = document.create_element("section")?;

        document.range_surround_contents(id, wrapper)?;
        assert_eq!(document.parent(wrapper)?, Some(div));
        assert_eq!(document.children(div), vec![first, wrapper, last]);
        let inside = document.children(wrapper);
        assert_eq!(inside.len(), 3);
        assert_eq!(document.text(inside[0])?, "lo ");
        assert_eq!(inside[1], bold);
        assert_eq!(document.text(inside[2])?, "!");
        expect_range(&document, id, (div, 1), (div, 2))?;
        assert_eq!(document.range_to_string(id)?, "lo world!");
        Ok(())
    }

    #[test]
    fn surround_contents_rejects_partial_elements_and_bad_parents() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("abc")?;
        let span = document.create_element("span")?;
        let second = document.create_text("xyz")?;
        document.append_child(paragraph, first)?;
        document.append_child(span, second)?;
        document.append_child(div, paragraph)?;
        document.append_child(div, span)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(first, 1, second, 1)?;

        let wrapper = document.create_element("section")?;
        assert_eq!(
            document.range_surround_contents(id, wrapper),
            Err(DomError::InvalidState)
        );
        assert_eq!(document.parent(wrapper)?, None);
        expect_range(&document, id, (first, 1), (second, 1))?;

        let inner = document.create_range(first, 0, first, 1)?;
        let canvas = document.create_document_fragment()?;
        assert_eq!(
            document.range_surround_contents(inner, canvas),
            Err(DomError::InvalidNodeType)
        );
        assert_eq!(
            document.range_surround_contents(inner, document.root()),
            Err(DomError::InvalidNodeType)
        );

        let single = document.create_text("abcd")?;
        document.append_child(paragraph, single)?;
        document.remove_child(paragraph, first)?;
        document.remove_child(div, span)?;
        let short = document.create_range(single, 1, single, 3)?;
        let character_data = document.create_text("z")?;
        assert_eq!(
            document.range_surround_contents(short, character_data),
            Err(DomError::HierarchyRequest)
        );
        Ok(())
    }

    #[test]
    fn surround_contents_fails_when_the_parent_rejects_the_wrapper() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let html = document.create_element("html")?;
        let body = document.create_element("body")?;
        document.append_child(html, body)?;
        document.append_child(document.root(), html)?;
        let id = document.create_range(document.root(), 0, document.root(), 0)?;
        let wrapper = document.create_element("div")?;

        assert_eq!(
            document.range_surround_contents(id, wrapper),
            Err(DomError::HierarchyRequest)
        );
        assert_eq!(document.parent(wrapper)?, None);
        assert_eq!(document.first_child(document.root())?, Some(html));
        Ok(())
    }

    #[test]
    fn live_ranges_follow_mutation_and_released_handles_stay_dead() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("ab")?;
        let moving = document.create_text("cd")?;
        document.append_child(paragraph, first)?;
        document.append_child(paragraph, moving)?;
        document.append_child(document.root(), paragraph)?;
        document.set_selection(first, 0, first, 1)?;
        let id = document.create_range(moving, 1, moving, 2)?;

        let inserted = document.create_text("ef")?;
        document.append_child(paragraph, inserted)?;
        expect_range(&document, id, (moving, 1), (moving, 2))?;
        assert_eq!(document.extract_selection()?, "a");

        document.remove_child(paragraph, moving)?;
        expect_range(&document, id, (paragraph, 1), (paragraph, 1))?;
        let selection = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(selection.start(), point(first, 0));

        document.release_range(id)?;
        assert_eq!(
            document.range_set_start(id, first, 0),
            Err(DomError::NotFound)
        );
        assert_eq!(
            document.range_collapse(id, CollapseTo::Start),
            Err(DomError::NotFound)
        );
        assert_eq!(document.range_to_string(id), Err(DomError::NotFound));
        assert_eq!(document.range_delete_contents(id), Err(DomError::NotFound));
        Ok(())
    }

    #[test]
    fn document_boundaries_and_detached_fragments_are_separate_trees() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let html = document.create_element("html")?;
        let body = document.create_element("body")?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("hi")?;
        document.append_child(paragraph, text)?;
        document.append_child(body, paragraph)?;
        document.append_child(html, body)?;
        document.append_child(document.root(), html)?;
        let id = document.create_range(document.root(), 0, document.root(), 1)?;

        assert_eq!(document.range_to_string(id)?, "hi");
        let cloned = document.range_clone_contents(id)?;
        let picked = document.children(cloned);
        assert_eq!(picked.len(), 1);
        let clone_index = document.must(picked[0])?;
        assert_eq!(
            document.columns.local_name[clone_index].as_deref(),
            Some("html")
        );
        assert_eq!(document.text(text)?, "hi");

        let fragment = document.create_document_fragment()?;
        let detached = document.create_text("xy")?;
        document.append_child(fragment, detached)?;
        let fragment_id = document.create_range(fragment, 0, fragment, 1)?;
        assert_eq!(
            document.range_compare_point(fragment_id, text, 0),
            Err(DomError::WrongDocument)
        );
        let extracted = document.range_extract_contents(fragment_id)?;
        assert_eq!(document.children(fragment), Vec::new());
        let picked = document.children(extracted);
        assert_eq!(picked, vec![detached]);
        assert_eq!(document.text(detached)?, "xy");
        expect_range(&document, fragment_id, (fragment, 0), (fragment, 0))?;
        Ok(())
    }

    #[test]
    fn collapsed_ranges_clone_and_extract_empty_fragments() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcd")?;
        document.append_child(paragraph, text)?;
        document.append_child(document.root(), paragraph)?;
        let id = document.create_range(text, 2, text, 2)?;

        let cloned = document.range_clone_contents(id)?;
        assert_eq!(document.children(cloned), Vec::new());
        let extracted = document.range_extract_contents(id)?;
        assert_eq!(document.children(extracted), Vec::new());
        assert_eq!(document.text(text)?, "abcd");
        expect_range(&document, id, (text, 2), (text, 2))?;
        Ok(())
    }

    #[test]
    fn common_ancestor_walks_up_from_the_start_boundary() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let inner = document.create_text("cd")?;
        document.append_child(span, inner)?;
        document.append_child(div, first)?;
        document.append_child(div, span)?;
        document.append_child(document.root(), div)?;

        let inside = document.create_range(inner, 0, inner, 2)?;
        assert_eq!(document.range_common_ancestor(inside)?, inner);
        let siblings = document.create_range(first, 1, span, 0)?;
        assert_eq!(document.range_common_ancestor(siblings)?, div);
        let cross = document.create_range(first, 0, document.root(), 1)?;
        assert_eq!(document.range_common_ancestor(cross)?, document.root());
        let collapsed = document.create_range(first, 2, first, 2)?;
        assert_eq!(document.range_common_ancestor(collapsed)?, first);

        document.release_range(inside)?;
        assert_eq!(
            document.range_common_ancestor(inside),
            Err(DomError::NotFound)
        );
        Ok(())
    }

    #[test]
    fn is_point_in_range_is_inclusive_and_reports_spec_errors() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let text = document.create_text("abcd")?;
        let second = document.create_text("ef")?;
        let doctype = document.create_document_type("html", "", "")?;
        document.append_child(div, text)?;
        document.append_child(div, second)?;
        document.append_child(document.root(), doctype)?;
        document.append_child(document.root(), div)?;

        let inner = document.create_range(text, 1, text, 3)?;
        assert!(document.range_is_point_in_range(inner, text, 1)?);
        assert!(document.range_is_point_in_range(inner, text, 3)?);
        assert!(!document.range_is_point_in_range(inner, text, 0)?);
        assert!(!document.range_is_point_in_range(inner, text, 4)?);
        // `(div, 0)` and `(div, 1)` sit around the partially selected text node.
        assert!(!document.range_is_point_in_range(inner, div, 0)?);
        assert!(!document.range_is_point_in_range(inner, div, 1)?);

        let whole = document.create_range(div, 0, div, 2)?;
        assert!(document.range_is_point_in_range(whole, div, 0)?);
        assert!(document.range_is_point_in_range(whole, div, 1)?);
        assert!(document.range_is_point_in_range(whole, div, 2)?);

        assert_eq!(
            document.range_is_point_in_range(inner, text, 5),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            document.range_is_point_in_range(inner, doctype, 0),
            Err(DomError::InvalidNodeType)
        );

        let fragment = document.create_document_fragment()?;
        let detached = document.create_text("x")?;
        document.append_child(fragment, detached)?;
        assert!(!document.range_is_point_in_range(inner, detached, 0)?);
        Ok(())
    }

    #[test]
    fn intersects_node_tracks_partial_and_detached_subtrees() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let second = document.create_text("cd")?;
        let third = document.create_text("ef")?;
        document.append_child(div, first)?;
        document.append_child(div, second)?;
        document.append_child(div, third)?;
        document.append_child(document.root(), div)?;

        let id = document.create_range(div, 1, div, 2)?;
        assert!(!document.range_intersects_node(id, first)?);
        assert!(document.range_intersects_node(id, second)?);
        assert!(!document.range_intersects_node(id, third)?);
        assert!(document.range_intersects_node(id, div)?);

        // A collapsed range at a child boundary touches no sibling.
        let collapsed = document.create_range(div, 1, div, 1)?;
        assert!(!document.range_intersects_node(collapsed, first)?);
        assert!(!document.range_intersects_node(collapsed, second)?);

        let whole = document.create_range(div, 0, div, 3)?;
        assert!(document.range_intersects_node(whole, first)?);
        assert!(document.range_intersects_node(whole, third)?);

        let detached = document.create_text("lonely")?;
        assert!(!document.range_intersects_node(id, detached)?);

        // A disconnected tree with no parent always intersects itself.
        let fragment = document.create_document_fragment()?;
        let child = document.create_text("x")?;
        document.append_child(fragment, child)?;
        let fragment_range = document.create_range(fragment, 0, fragment, 1)?;
        assert!(document.range_intersects_node(fragment_range, child)?);
        assert!(document.range_intersects_node(fragment_range, fragment)?);
        Ok(())
    }

    #[test]
    fn clone_range_is_independent_and_detach_is_a_compatibility_no_op() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("ab")?;
        let second = document.create_text("cd")?;
        document.append_child(div, first)?;
        document.append_child(div, second)?;
        document.append_child(document.root(), div)?;
        let id = document.create_range(first, 1, second, 1)?;
        let clone = document.range_clone(id)?;

        assert_ne!(clone, id);
        expect_range(&document, clone, (first, 1), (second, 1))?;

        document.range_set_start(id, first, 0)?;
        expect_range(&document, id, (first, 0), (second, 1))?;
        expect_range(&document, clone, (first, 1), (second, 1))?;

        document.remove_child(div, second)?;
        expect_range(&document, id, (first, 0), (div, 1))?;
        expect_range(&document, clone, (first, 1), (div, 1))?;

        document.range_detach(clone)?;
        document.range_detach(clone)?;
        expect_range(&document, clone, (first, 1), (div, 1))?;

        assert_eq!(LiveRangeId::unpacked(clone.packed()), clone);
        assert_eq!(LiveRangeId::unpacked(id.packed()), id);
        assert_ne!(clone.packed(), id.packed());

        document.release_range(clone)?;
        assert_eq!(document.range(clone), Err(DomError::NotFound));
        assert_eq!(document.range(id)?.start(), point(first, 0));
        Ok(())
    }
}
