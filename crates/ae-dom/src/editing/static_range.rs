//! `StaticRange`: a fixed boundary-point pair that ignores tree mutation.
//!
//! Spec: WHATWG DOM §5.5 (`StaticRange`) and §5.2 (boundary points). A
//! `StaticRange` is **not** a live range: the tree-mutation steps in §4.2.3 do
//! not move its boundaries, and it never joins the document's live-range
//! registry. Read the stored points back at any time; they describe the tree as
//! it was when the value was built. Reversed input is normalized like
//! [`crate::Range::set`], so the stored pair is always ordered. (The `WebIDL`
//! constructor can build an invalid reversed `StaticRange`; this checked value
//! cannot.)

use ae_base::NodeSlot;

use crate::DomError;
use crate::document::Document;

use super::{BoundaryPoint, PointOrder, point_order, validate_point};

/// An immutable boundary-point pair that does not update on tree mutation.
///
/// Spec: WHATWG DOM §5.5, `StaticRange`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticRange {
    start: BoundaryPoint,
    end: BoundaryPoint,
}

impl StaticRange {
    /// Builds a static range from two boundary points.
    ///
    /// Spec: WHATWG DOM §5.5, `new StaticRange(init)`. Both points must name the
    /// same tree and sit within their node's length; an offset that would split a
    /// supplementary scalar is rejected like [`crate::Range::set`]. Reversed
    /// input is normalized so the stored start is never after the end.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`], [`DomError::IndexSize`], or
    /// [`DomError::WrongDocument`].
    pub fn new(
        document: &Document,
        start_container: NodeSlot,
        start_offset: u32,
        end_container: NodeSlot,
        end_offset: u32,
    ) -> Result<Self, DomError> {
        let mut start = validate_point(document, start_container, start_offset)?;
        let mut end = validate_point(document, end_container, end_offset)?;
        if point_order(document, start, end)? == PointOrder::After {
            std::mem::swap(&mut start, &mut end);
        }
        Ok(Self { start, end })
    }

    /// The stored start container.
    #[must_use]
    pub const fn start_container(self) -> NodeSlot {
        self.start.node
    }

    /// The stored start offset, in UTF-16 code units or child indexes.
    #[must_use]
    pub const fn start_offset(self) -> u32 {
        self.start.offset
    }

    /// The stored end container.
    #[must_use]
    pub const fn end_container(self) -> NodeSlot {
        self.end.node
    }

    /// The stored end offset, in UTF-16 code units or child indexes.
    #[must_use]
    pub const fn end_offset(self) -> u32 {
        self.end.offset
    }

    /// Whether both stored points are the same, the `collapsed` getter.
    ///
    /// Spec: WHATWG DOM §5.3, `AbstractRange.collapsed`.
    #[must_use]
    pub fn is_collapsed(self) -> bool {
        self.start.node == self.end.node && self.start.offset == self.end.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_range_keeps_its_points_when_the_tree_mutates() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let paragraph = document.create_element("p")?;
        let first = document.create_text("ab")?;
        let second = document.create_text("cd")?;
        document.append_child(paragraph, first)?;
        document.append_child(paragraph, second)?;
        document.append_child(document.root(), paragraph)?;

        let range = StaticRange::new(&document, first, 1, second, 1)?;
        assert_eq!(range.start_container(), first);
        assert_eq!(range.start_offset(), 1);
        assert_eq!(range.end_container(), second);
        assert_eq!(range.end_offset(), 1);
        assert!(!range.is_collapsed());

        document.split_text(first, 1)?;
        document.delete_data(second, 0, 1)?;
        document.remove_child(paragraph, second)?;
        let extra = document.create_text("zz")?;
        document.append_child(paragraph, extra)?;

        assert_eq!(range.start_container(), first);
        assert_eq!(range.start_offset(), 1);
        assert_eq!(range.end_container(), second);
        assert_eq!(range.end_offset(), 1);
        Ok(())
    }

    #[test]
    fn static_range_normalizes_reversed_points_and_collapses() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("abcd")?;
        let reversed = StaticRange::new(&document, text, 3, text, 1)?;
        assert_eq!(reversed.start_offset(), 1);
        assert_eq!(reversed.end_offset(), 3);
        let collapsed = StaticRange::new(&document, text, 2, text, 2)?;
        assert!(collapsed.is_collapsed());
        Ok(())
    }

    #[test]
    fn static_range_rejects_bad_offsets_and_other_trees() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("a😀b")?;
        let other = document.create_element("aside")?;
        assert_eq!(
            StaticRange::new(&document, text, 0, text, 9),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            StaticRange::new(&document, text, 2, text, 3),
            Err(DomError::IndexSize)
        );
        assert_eq!(
            StaticRange::new(&document, text, 0, other, 0),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }
}
