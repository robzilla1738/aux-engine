//! Character data replacement and `Range.deleteContents`.
//!
//! Spec: WHATWG DOM replace data, and `deleteContents`. `characterData` records
//! carry the previous data. Processing-instruction attribute updates and the
//! children-changed extension point have no implementor here.
//! `normalize()`, `splitText`, and `extractContents` are absent.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

use super::{
    BoundaryPoint, byte_index, contained, index_of_child, is_text, node_length, preorder, unit_len,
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
        if range.is_collapsed() {
            return Ok(());
        }
        let start_node = range.start().node;
        let start_offset = range.start().offset;
        let end_node = range.end().node;
        let end_offset = range.end().offset;
        if start_node == end_node && is_text(self, start_node)? {
            let count = end_offset
                .checked_sub(start_offset)
                .ok_or(DomError::IndexSize)?;
            return self.replace_data(start_node, start_offset, count, "");
        }
        let nodes = self.contained_roots(range.start(), range.end())?;
        let (new_node, new_offset) = self.deletion_caret(start_node, start_offset, end_node)?;
        self.set_selection(new_node, new_offset, new_node, new_offset)?;
        if is_text(self, start_node)? {
            let length = node_length(self, start_node)?;
            let count = length
                .checked_sub(start_offset)
                .ok_or(DomError::IndexSize)?;
            self.replace_data(start_node, start_offset, count, "")?;
        }
        for node in nodes {
            let parent = self.parent(node)?.ok_or(DomError::NotFound)?;
            self.remove_child(parent, node)?;
        }
        if start_node != end_node && is_text(self, end_node)? {
            self.replace_data(end_node, 0, end_offset, "")?;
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

    fn deletion_caret(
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
}
