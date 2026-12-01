//! PDF reader failures. These are values, not panics.

use std::fmt;

/// A PDF that cannot be read within this crate's bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfError {
    /// A required header, xref, object, or stream ended early.
    Truncated(&'static str),
    /// The file structure or content stream is inconsistent.
    Invalid(&'static str),
    /// A filter, predictor, or xref form this reader does not implement.
    Unsupported(&'static str),
    /// A count, stream, or nesting depth exceeded a fixed bound.
    Limit(&'static str),
}

impl fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(what) => write!(formatter, "truncated PDF {what}"),
            Self::Invalid(what) => write!(formatter, "invalid PDF {what}"),
            Self::Unsupported(what) => write!(formatter, "unsupported PDF {what}"),
            Self::Limit(what) => write!(formatter, "PDF limit exceeded: {what}"),
        }
    }
}

impl std::error::Error for PdfError {}
