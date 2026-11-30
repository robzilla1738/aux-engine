#![forbid(unsafe_code)]

//! UAX #14 line breaks and UAX #29 grapheme clusters via ICU4X.
//!
//! `LineSegmenter` reports both mandatory breaks (LB3–LB5) and opportunities.
//! Index 0 is always present and is not an opportunity. Callers that need the
//! distinction read `Line_Break` of the preceding scalar.

use icu_properties::props::{EnumeratedProperty, LineBreak};
use icu_segmenter::options::LineBreakOptions;
use icu_segmenter::{GraphemeClusterSegmenter, LineSegmenter};

/// Byte offsets where UAX #14 allows a break, excluding the leading 0.
///
/// The end of the string is included. "Hello World" includes offset 6.
#[must_use]
pub fn line_break_opportunities(text: &str) -> Vec<usize> {
    let segmenter = LineSegmenter::new_auto(LineBreakOptions::default());
    segmenter
        .segment_str(text)
        .filter(|index| *index != 0)
        .collect()
}

/// LB4/LB5 classes, plus the end of text (LB3), make the break at `index` mandatory.
#[must_use]
pub(crate) fn is_mandatory_break(text: &str, index: usize) -> bool {
    if index == 0 || index > text.len() {
        return false;
    }
    if index == text.len() {
        return true;
    }
    let Some(previous) = text[..index].chars().next_back() else {
        return false;
    };
    matches!(
        LineBreak::for_char(previous),
        LineBreak::MandatoryBreak
            | LineBreak::CarriageReturn
            | LineBreak::LineFeed
            | LineBreak::NextLine
    )
}

/// Grapheme cluster boundaries as byte offsets, including 0 and `text.len()`.
#[must_use]
pub(crate) fn grapheme_boundaries(text: &str) -> Vec<usize> {
    let segmenter = GraphemeClusterSegmenter::new();
    segmenter.segment_str(text).collect()
}
