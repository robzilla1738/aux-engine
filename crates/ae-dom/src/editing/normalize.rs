//! `Node.normalize()` (WHATWG DOM §4.4).
//!
//! Spec: WHATWG DOM §4.4. `normalize()` walks the exclusive `Text` descendants
//! of a node in tree order, removes the empty ones, and appends each run of
//! contiguous `Text` siblings to the first node of the run, rewriting live
//! range and selection points as it goes (§4.4 steps 5–6). Only `Text` nodes
//! participate: a `Comment` is `CharacterData` but not text, and this tree
//! stores no `CDATASection` or `ProcessingInstruction`.
//!
//! The character-data and tree mutations reuse [`Document::replace_data`] and
//! [`Document::remove_node`], so mutation records are queued exactly as a
//! script-visible `replaceData` plus `removeChild` would queue them.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

use super::{node_length, preorder};

impl Document {
    /// Merges each run of contiguous `Text` descendants of `node` and removes
    /// empty ones.
    ///
    /// Spec: WHATWG DOM §4.4, `normalize()`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `node` is stale, or a character
    /// data and tree mutation error from the merge and removal steps.
    pub fn normalize(&mut self, node: NodeSlot) -> Result<(), DomError> {
        // Spec: WHATWG DOM §4.4 step 2. The descendant list is captured before
        // any mutation; a node a previous merge already detached is skipped.
        let mut text_nodes = Vec::new();
        for candidate in preorder(self, node)? {
            if candidate == node {
                continue;
            }
            let index = self.must(candidate)?;
            // Spec: WHATWG DOM §4.4 step 2 — only exclusive `Text` nodes merge; a
            // `CDATASection` is a separate node type and keeps its identity.
            if self.columns.kind[index] == NodeKind::Text && !self.is_cdata(index) {
                text_nodes.push(candidate);
            }
        }
        for text in text_nodes {
            if self.parent(text)?.is_none() {
                continue;
            }
            let length = node_length(self, text)?;
            if length == 0 {
                // Spec: §4.4 step 2.1. The ordinary remove steps collapse live
                // range points inside the node onto its parent.
                self.remove_node(text, false)?;
                continue;
            }
            let mut merged = String::new();
            let mut following = Vec::new();
            let mut cursor = self.next_sibling(text)?;
            while let Some(current) = cursor {
                let index = self.must(current)?;
                if self.columns.kind[index] != NodeKind::Text || self.is_cdata(index) {
                    break;
                }
                merged.push_str(self.character_data(current)?);
                following.push(current);
                cursor = self.next_sibling(current)?;
            }
            // Spec: §4.4 steps 3–4. `length` is the offset at which the first
            // following node's data begins in the merged data, so the live range
            // rewrites below use it, not the grown length.
            self.replace_data(text, length, 0, &merged)?;
            let mut offset = length;
            for current in &following {
                // Spec: §4.4 steps 6.1–6.4.
                self.live_range_merge_text(text, *current, offset)?;
                offset = offset
                    .checked_add(node_length(self, *current)?)
                    .ok_or(DomError::Capacity)?;
            }
            // Spec: §4.4 step 7, in tree order.
            for current in following {
                self.remove_node(current, false)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::BoundaryPoint;
    use crate::types::{MutationKind, ObserveOptions};

    fn text_children(document: &Document, parent: NodeSlot) -> Result<Vec<String>, DomError> {
        let mut values = Vec::new();
        for child in document.children(parent) {
            values.push(match document.node_type(child)? {
                3 | 8 => document.character_data(child)?.to_owned(),
                1 => document.element_local_name(child)?.to_owned(),
                _ => document.node_name(child)?,
            });
        }
        Ok(values)
    }

    fn child_options() -> ObserveOptions {
        ObserveOptions {
            subtree: false,
            child_list: true,
            attributes: false,
            attribute_old_value: false,
            attribute_filter: None,
            character_data: false,
            character_data_old_value: false,
        }
    }

    fn character_options() -> ObserveOptions {
        ObserveOptions {
            subtree: false,
            child_list: false,
            attributes: false,
            attribute_old_value: false,
            attribute_filter: None,
            character_data: true,
            character_data_old_value: true,
        }
    }

    fn append(document: &mut Document, parent: NodeSlot, child: NodeSlot) -> Result<(), DomError> {
        document.append_child(parent, child)?;
        Ok(())
    }

    /// The four WPT `Range-mutations-normalize.html` live range cases.
    #[test]
    fn normalize_moves_live_ranges_that_span_or_sit_inside_merged_text() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let parent = document.create_element("div")?;
        let root = document.root();
        append(&mut document, root, parent)?;
        let leading = document.create_element("span")?;
        append(&mut document, parent, leading)?;
        let first = document.create_text("A")?;
        let second = document.create_text("BB")?;
        let third = document.create_text("CCC")?;
        let fourth = document.create_text("DDDD")?;
        for text in [first, second, third, fourth] {
            append(&mut document, parent, text)?;
        }
        let trailing = document.create_element("span")?;
        append(&mut document, parent, trailing)?;

        let spanning = document.create_range(first, 0, fourth, 4)?;
        let collapsed = document.create_range(third, 2, third, 2)?;
        let parent_points = document.create_range(parent, 3, parent, 4)?;

        document.normalize(parent)?;

        assert_eq!(
            text_children(&document, parent)?,
            ["span", "ABBCCCDDDD", "span"]
        );
        let merged = document
            .children(parent)
            .get(1)
            .copied()
            .ok_or(DomError::NotFound)?;
        let spanning = document.range(spanning)?;
        assert_eq!(
            spanning.start(),
            BoundaryPoint {
                node: merged,
                offset: 0
            }
        );
        assert_eq!(
            spanning.end(),
            BoundaryPoint {
                node: merged,
                offset: 10
            }
        );
        let collapsed = document.range(collapsed)?;
        assert_eq!(
            collapsed.start(),
            BoundaryPoint {
                node: merged,
                offset: 5
            }
        );
        assert_eq!(
            collapsed.end(),
            BoundaryPoint {
                node: merged,
                offset: 5
            }
        );
        // A point on the parent at a merged node's index becomes the start of
        // that node's data inside the merged text.
        let parent_points = document.range(parent_points)?;
        assert_eq!(
            parent_points.start(),
            BoundaryPoint {
                node: merged,
                offset: 3
            }
        );
        assert_eq!(
            parent_points.end(),
            BoundaryPoint {
                node: merged,
                offset: 6
            }
        );
        Ok(())
    }

    #[test]
    fn normalize_removes_empty_text_and_collapses_points_onto_the_parent() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let parent = document.create_element("div")?;
        let root = document.root();
        append(&mut document, root, parent)?;
        // The empty node leads the child list, so §4.4 step 2.1 removes it
        // instead of the merge steps absorbing it as the tail of a text run.
        let empty = document.create_text("")?;
        let text = document.create_text("ab")?;
        append(&mut document, parent, empty)?;
        append(&mut document, parent, text)?;
        let inside_empty = document.create_range(empty, 0, empty, 0)?;

        document.normalize(parent)?;

        assert_eq!(text_children(&document, parent)?, ["ab"]);
        assert_eq!(document.parent(empty)?, None);
        // The empty node's only offset collapses to its former parent index.
        let inside_empty = document.range(inside_empty)?;
        assert_eq!(inside_empty.start().node, parent);
        assert_eq!(inside_empty.start().offset, 0);
        Ok(())
    }

    #[test]
    fn normalize_stops_runs_at_comments_and_elements_and_spans_the_whole_subtree()
    -> Result<(), DomError> {
        let mut document = Document::new()?;
        let root_element = document.create_element("div")?;
        let nested = document.create_element("p")?;
        let document_root = document.root();
        append(&mut document, document_root, root_element)?;
        let a = document.create_text("a")?;
        let b = document.create_text("b")?;
        let comment = document.create_comment("-")?;
        let c = document.create_text("c")?;
        for child in [a, b, comment, c] {
            append(&mut document, root_element, child)?;
        }
        append(&mut document, root_element, nested)?;
        for value in ["a", "b", "c"] {
            let text = document.create_text(value)?;
            append(&mut document, nested, text)?;
        }
        let br = document.create_element("br")?;
        append(&mut document, nested, br)?;
        let d = document.create_text("d")?;
        append(&mut document, nested, d)?;

        document.normalize(root_element)?;

        assert_eq!(
            text_children(&document, root_element)?,
            ["ab", "-", "c", "p"],
            "a comment and an element break contiguity"
        );
        assert_eq!(
            text_children(&document, nested)?,
            ["abc", "br", "d"],
            "the walk reaches nested text runs"
        );
        Ok(())
    }

    #[test]
    fn normalize_queues_character_data_and_child_list_records() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let parent = document.create_element("div")?;
        let root = document.root();
        append(&mut document, root, parent)?;
        let first = document.create_text("ab")?;
        let second = document.create_text("cd")?;
        append(&mut document, parent, first)?;
        append(&mut document, parent, second)?;
        let observer = document.create_observer()?;
        document.observe(observer, parent, child_options())?;
        let characters = document.create_observer()?;
        document.observe(characters, first, character_options())?;

        document.normalize(parent)?;

        let records = document.take_records(observer)?;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, MutationKind::ChildList);
        assert_eq!(records[0].removed.len(), 1);
        let records = document.take_records(characters)?;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, MutationKind::CharacterData);
        assert_eq!(records[0].old_value.as_deref(), Some("ab"));
        assert_eq!(document.text(first)?, "abcd");
        Ok(())
    }

    #[test]
    fn normalize_of_a_text_node_or_detached_tree_is_a_no_op() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("ab")?;
        document.normalize(text)?;
        assert_eq!(document.text(text)?, "ab");

        let detached = document.create_element("div")?;
        let lone = document.create_text("x")?;
        document.append_child(detached, lone)?;
        document.normalize(detached)?;
        assert_eq!(text_children(&document, detached)?, ["x"]);
        assert_eq!(document.text(lone)?, "x");
        Ok(())
    }

    #[test]
    fn normalize_shifts_parent_points_that_follow_a_merged_run() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let parent = document.create_element("div")?;
        let root = document.root();
        append(&mut document, root, parent)?;
        for value in ["ab", "cd"] {
            let text = document.create_text(value)?;
            append(&mut document, parent, text)?;
        }
        let tail = document.create_element("span")?;
        append(&mut document, parent, tail)?;
        // Two text children and one element child: offset 2 is the boundary
        // before the element, offset 3 is the end of the child list.
        let range = document.create_range(parent, 2, parent, 3)?;
        document.normalize(parent)?;
        assert_eq!(document.children(parent).len(), 2);
        let range = document.range(range)?;
        assert_eq!(
            range.start(),
            BoundaryPoint {
                node: parent,
                offset: 1
            }
        );
        assert_eq!(
            range.end(),
            BoundaryPoint {
                node: parent,
                offset: 2
            }
        );
        Ok(())
    }
}
