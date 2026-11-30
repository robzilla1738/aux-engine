#![forbid(unsafe_code)]

//! Errors from font parsing, shaping, and discovery.

use std::fmt;

/// Failure while reading a font, shaping text, or enumerating system faces.
#[derive(Debug)]
pub enum TextError {
    /// The bytes are not a font Skrifa can parse.
    InvalidFont,
    /// A table offset or length in a font we built or read is out of range.
    FontData,
    /// Shaping could not run with the font and text that were supplied.
    Shape(String),
    /// This target has no system font enumerator.
    DiscoveryUnavailable,
    /// Core Text returned no usable face, or a descriptor could not be read.
    DiscoveryFailed,
    /// Reading a font file failed.
    Io(std::io::Error),
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFont => f.write_str("font bytes are not a supported OpenType font"),
            Self::FontData => f.write_str("font table is truncated or inconsistent"),
            Self::Shape(message) => write!(f, "text shaping failed: {message}"),
            Self::DiscoveryUnavailable => {
                f.write_str("system font discovery is not available on this platform")
            }
            Self::DiscoveryFailed => f.write_str("system font enumeration failed"),
            Self::Io(err) => write!(f, "font file could not be read: {err}"),
        }
    }
}

impl std::error::Error for TextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}
