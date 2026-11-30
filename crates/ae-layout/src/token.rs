#![forbid(unsafe_code)]

//! Resumption point for a fragmented box.
//!
//! Spec: CSS Fragmentation 3 §4 (fragmentation breaks) and CSS Break 3.

/// Where a later fragment resumes.
///
/// Block formatters store a child index. Inline formatters store the next
/// item and a byte offset inside that item's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreakToken {
    /// Resume a block container at `child_index` in [`crate::ElementNode::children`].
    Block {
        /// Index into the element's child list.
        child_index: usize,
        /// Break inside that child, when the child itself fragmented.
        inner: Option<Box<BreakToken>>,
    },
    /// Resume an inline formatting context.
    Line {
        /// Index into the flattened inline items.
        item_index: usize,
        /// Byte offset inside that item's text. Zero for an atomic.
        char_offset: usize,
    },
}
