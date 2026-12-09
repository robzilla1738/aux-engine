//! Character data replacement, text splitting, and `Range.deleteContents`.
//!
//! Spec: WHATWG DOM replace data, split a `Text` node, and `deleteContents`.
//! `characterData` records carry the previous data. Processing-instruction
//! attribute updates and the children-changed extension point have no
//! implementor here. `normalize()` is absent.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

use super::live::RangeTarget;
use super::{
    BoundaryPoint, Range, byte_index, contained, index_of_child, is_text, node_length, preorder,
    unit_len,
};

impl Document {
    /// Replaces `count` UTF-16 code units at `offset` with `data`.
    ///
    /// Spec: WHATWG DOM replace data. A boundary inside the replaced span moves
    /// to `offset`. A boundary strictly after the span shifts by the change in
    /// length. A boundary at `offset` stays put.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a text node.
    /// Returns [`DomError::IndexSize`] when `offset` is past the text or would
    /// split a scalar. Returns [`DomError::InvalidNode`] when `node` is stale.
    pub fn replace_data(
        &mut self,
        node: NodeSlot,
        offset: u32,
        mut count: u32,
        data: &str,
    ) -> Result<(), DomError> {
        let old = self.text_data(node)?;
        let length = unit_len(&old)?;
        if offset > length {
            return Err(DomError::IndexSize);
        }
        if offset.checked_add(count).ok_or(DomError::Capacity)? > length {
            count = length.checked_sub(offset).ok_or(DomError::IndexSize)?;
        }
        let start = byte_index(&old, offset)?;
        let end = byte_index(&old, offset.checked_add(count).ok_or(DomError::Capacity)?)?;
        let mut next = String::with_capacity(old.len().saturating_sub(end - start) + data.len());
        next.push_str(&old[..start]);
        next.push_str(data);
        next.push_str(&old[end..]);
        let index = self.must(node)?;
        self.columns.text[index] = Some(next);
        let inserted = unit_len(data)?;
        self.adjust_boundaries_for_replace(node, offset, count, inserted)?;
        self.queue_character_data(node, old);
        Ok(())
    }

    /// Deletes `count` UTF-16 code units at `offset`, keeping the rest.
    ///
    /// Spec: WHATWG DOM delete data. This is replace data with empty data.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::replace_data`].
    pub fn delete_data(&mut self, node: NodeSlot, offset: u32, count: u32) -> Result<(), DomError> {
        self.replace_data(node, offset, count, "")
    }

    /// Splits a text node at `offset` and returns the new sibling node.
    ///
    /// Spec: WHATWG DOM §4.2.3, split a `Text` node. The original node keeps the
    /// first `offset` code units, the new node takes the rest, live range points
    /// past the split move to the new node, and a `characterData` record for the
    /// shortened node is queued.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a text node,
    /// [`DomError::InvalidState`] when `node` has no parent,
    /// [`DomError::IndexSize`] when `offset` is past the text or would split a
    /// scalar, and [`DomError::HierarchyRequest`] when the parent cannot hold a
    /// text node.
    pub fn split_text(&mut self, node: NodeSlot, offset: u32) -> Result<NodeSlot, DomError> {
        let data = self.text_data(node)?;
        let length = unit_len(&data)?;
        if offset > length {
            return Err(DomError::IndexSize);
        }
        let start = byte_index(&data, offset)?;
        let parent = self.parent(node)?.ok_or(DomError::InvalidState)?;
        let parent_index = self.must(parent)?;
        if self.columns.kind[parent_index] == NodeKind::Document {
            return Err(DomError::HierarchyRequest);
        }
        let new_node = self.create_text(&data[start..])?;
        let next = self.next_sibling(node)?;
        match next {
            Some(reference) => self.insert_before(parent, new_node, reference)?,
            None => self.append_child(parent, new_node)?,
        };
        self.live_range_split_text(node, new_node, offset)?;
        let count = length.checked_sub(offset).ok_or(DomError::IndexSize)?;
        self.replace_data(node, offset, count, "")?;
        Ok(new_node)
    }

    /// Deletes the selected contents and collapses the selection.
    ///
    /// Spec: WHATWG DOM `deleteContents`, applied to the document selection.
    /// A collapsed selection is left unchanged.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when nothing is selected, or a boundary
    /// error when a stored point no longer fits the tree.
    pub fn delete_selection_contents(&mut self) -> Result<(), DomError> {
        self.delete_range_contents()
    }

    pub(crate) fn delete_range_contents(&mut self) -> Result<(), DomError> {
        let range = self.selection.range.ok_or(DomError::NotFound)?;
        self.delete_range(range, Some(RangeTarget::Selection))
    }

    /// Implements WHATWG DOM `deleteContents` for any ordered range.
    ///
    /// Spec: WHATWG DOM §5.6, `deleteContents`. A collapsed range is a no-op.
    /// `target`, when present, receives the collapsing point before the partial
    /// text is trimmed, matching the spec's mutation order.
    pub(crate) fn delete_range(
        &mut self,
        range: Range,
        target: Option<RangeTarget>,
    ) -> Result<(), DomError> {
        let start = super::validate_point(self, range.start().node, range.start().offset)?;
        let end = super::validate_point(self, range.end().node, range.end().offset)?;
        if self.tree_root(start.node)? != self.tree_root(end.node)? {
            return Err(DomError::WrongDocument);
        }
        if start == end {
            return Ok(());
        }
        if start.node == end.node && is_text(self, start.node)? {
            let count = end
                .offset
                .checked_sub(start.offset)
                .ok_or(DomError::IndexSize)?;
            return self.delete_data(start.node, start.offset, count);
        }
        let nodes = self.contained_roots(start, end)?;
        let (new_node, new_offset) = self.deletion_caret(start.node, start.offset, end.node)?;
        if let Some(target) = target {
            let point = BoundaryPoint {
                node: new_node,
                offset: new_offset,
            };
            self.set_range_target(target, Range::from_points(point, point))?;
        }
        if is_text(self, start.node)? {
            let length = node_length(self, start.node)?;
            let count = length
                .checked_sub(start.offset)
                .ok_or(DomError::IndexSize)?;
            self.delete_data(start.node, start.offset, count)?;
        }
        for node in nodes {
            let parent = self.parent(node)?.ok_or(DomError::NotFound)?;
            self.remove_child(parent, node)?;
        }
        if start.node != end.node && is_text(self, end.node)? {
            self.delete_data(end.node, 0, end.offset)?;
        }
        Ok(())
    }

    pub(crate) fn contained_roots(
        &self,
        start: BoundaryPoint,
        end: BoundaryPoint,
    ) -> Result<Vec<NodeSlot>, DomError> {
        let root = self.tree_root(start.node)?;
        let mut nodes = Vec::new();
        for node in preorder(self, root)? {
            if !contained(self, start, end, node)? {
                continue;
            }
            let index = self.must(node)?;
            if let Some(parent) = self.columns.parent[index]
                && contained(self, start, end, parent)?
            {
                continue;
            }
            nodes.push(node);
        }
        Ok(nodes)
    }

    fn text_data(&self, node: NodeSlot) -> Result<String, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Text {
            return Err(DomError::TypeMismatch);
        }
        self.columns.text[index]
            .clone()
            .ok_or(DomError::InvalidNode)
    }

    /// The collapsing point `deleteContents` leaves after removing the range.
    ///
    /// Spec: WHATWG DOM §5.6, `deleteContents`, the new node and new offset.
    pub(crate) fn deletion_caret(
        &self,
        start_node: NodeSlot,
        start_offset: u32,
        end_node: NodeSlot,
    ) -> Result<(NodeSlot, u32), DomError> {
        if self.inclusive_ancestor(start_node, end_node)? {
            return Ok((start_node, start_offset));
        }
        let mut reference = start_node;
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let index = self.must(reference)?;
            let Some(parent) = self.columns.parent[index] else {
                return Err(DomError::InvalidNode);
            };
            if self.inclusive_ancestor(parent, end_node)? {
                let child_index = index_of_child(self, parent, reference)?;
                return Ok((
                    parent,
                    child_index.checked_add(1).ok_or(DomError::Capacity)?,
                ));
            }
            reference = parent;
        }
        Err(DomError::InvalidNode)
    }

    pub(crate) fn inclusive_ancestor(
        &self,
        ancestor: NodeSlot,
        mut node: NodeSlot,
    ) -> Result<bool, DomError> {
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            if node == ancestor {
                return Ok(true);
            }
            let index = self.must(node)?;
            let Some(parent) = self.columns.parent[index] else {
                return Ok(false);
            };
            node = parent;
        }
        Err(DomError::InvalidNode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MutationKind, ObserveOptions};

    fn character_options(old_value: bool) -> ObserveOptions {
        ObserveOptions {
            subtree: false,
            child_list: false,
            attributes: false,
            attribute_old_value: false,
            attribute_filter: None,
            character_data: true,
            character_data_old_value: old_value,
        }
    }

    #[test]
    fn replace_data_moves_boundaries_and_records_the_previous_text() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let parent = document.create_element("div")?;
        let text = document.create_text("abcdef")?;
        document.append_child(document.root(), parent)?;
        document.append_child(parent, text)?;
        let inside = document.create_range(text, 3, text, 4)?;
        let after = document.create_range(text, 5, text, 6)?;
        let at_start = document.create_range(text, 2, text, 2)?;
        let observer = document.create_observer()?;
        document.observe(observer, text, character_options(true))?;
        let silent = document.create_observer()?;
        document.observe(silent, text, character_options(false))?;
        document.replace_data(text, 2, 2, "Z")?;
        assert_eq!(document.text(text)?, "abZef");
        assert_eq!(document.range(inside)?.start().offset, 2);
        assert_eq!(document.range(inside)?.end().offset, 2);
        assert_eq!(document.range(after)?.start().offset, 4);
        assert_eq!(document.range(at_start)?.start().offset, 2);
        let records = document.take_records(observer)?;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, MutationKind::CharacterData);
        assert_eq!(records[0].old_value.as_deref(), Some("abcdef"));
        assert_eq!(document.take_records(silent)?[0].old_value, None);
        assert_eq!(
            document.replace_data(text, 100, 0, "q"),
            Err(DomError::IndexSize)
        );
        let emoji = document.create_text("a😀b")?;
        assert_eq!(
            document.replace_data(emoji, 2, 1, "q"),
            Err(DomError::IndexSize)
        );
        assert_eq!(document.text(emoji)?, "a😀b");
        Ok(())
    }

    #[test]
    fn delete_contents_removes_the_middle_and_collapses_the_caret() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("ab")?;
        let span = document.create_element("span")?;
        let middle = document.create_text("cd")?;
        let last = document.create_text("ef")?;
        document.append_child(span, middle)?;
        document.append_child(paragraph, first)?;
        document.append_child(paragraph, span)?;
        document.append_child(paragraph, last)?;
        document.append_child(document.root(), paragraph)?;
        document.set_selection(first, 1, last, 1)?;
        document.delete_selection_contents()?;
        assert_eq!(document.text(first)?, "a");
        assert_eq!(document.text(last)?, "f");
        assert!(document.parent(span)?.is_none());
        let caret = document.selection().range().ok_or(DomError::NotFound)?;
        assert!(caret.is_collapsed());
        assert_eq!(caret.start().node, paragraph);
        assert_eq!(caret.start().offset, 1);
        document.set_selection(first, 0, first, 1)?;
        document.delete_selection_contents()?;
        assert_eq!(document.text(first)?, "");
        assert_eq!(
            document
                .selection()
                .range()
                .ok_or(DomError::NotFound)?
                .start()
                .offset,
            0
        );
        Ok(())
    }

    #[test]
    fn split_text_moves_points_after_the_split_and_queues_character_data() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let text = document.create_text("abcdef")?;
        let sibling = document.create_text("z")?;
        document.append_child(paragraph, text)?;
        document.append_child(paragraph, sibling)?;
        document.append_child(document.root(), paragraph)?;
        let inside = document.create_range(text, 4, text, 5)?;
        let before = document.create_range(text, 1, text, 3)?;
        let outer = document.create_range(paragraph, 0, paragraph, 2)?;
        document.set_selection(text, 5, text, 6)?;

        let tail = document.split_text(text, 3)?;
        assert_eq!(document.text(text)?, "abc");
        assert_eq!(document.text(tail)?, "def");
        assert_eq!(document.next_sibling(text)?, Some(tail));
        assert_eq!(document.range(inside)?.start().node, tail);
        assert_eq!(document.range(inside)?.start().offset, 1);
        assert_eq!(document.range(inside)?.end().offset, 2);
        assert_eq!(document.range(before)?.start().node, text);
        assert_eq!(document.range(before)?.end().offset, 3);
        assert_eq!(document.range(outer)?.end().offset, 3);
        let selection = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(selection.start().node, tail);
        assert_eq!(selection.start().offset, 2);

        assert_eq!(document.split_text(text, 4), Err(DomError::IndexSize));
        let detached = document.create_text("lonely")?;
        assert_eq!(
            document.split_text(detached, 1),
            Err(DomError::InvalidState)
        );
        Ok(())
    }

    #[test]
    fn delete_data_trims_the_tail_and_keeps_the_rest() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("abcdef")?;
        document.delete_data(text, 2, 3)?;
        assert_eq!(document.text(text)?, "abf");
        document.delete_data(text, 1, 10)?;
        assert_eq!(document.text(text)?, "a");
        Ok(())
    }
}
