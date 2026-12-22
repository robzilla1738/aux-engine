#![forbid(unsafe_code)]

//! Layout failures. Unimplemented layout-affecting values are reported here
//! instead of being dropped.

use std::fmt;

use ae_text::TextError;

/// A layout input this engine does not format, or a text failure.
#[derive(Debug)]
pub enum LayoutError {
    /// The property is set to a value this formatter does not implement.
    Unsupported {
        /// Longhand name.
        property: String,
        /// Serialized computed value.
        value: String,
    },
    /// Shaping or font selection failed.
    Text(TextError),
}

impl LayoutError {
    pub(crate) fn unsupported(property: &str, value: &str) -> Self {
        Self::Unsupported {
            property: property.to_owned(),
            value: value.to_owned(),
        }
    }

    pub(crate) fn check_stack() -> Result<(), Self> {
        if ae_base::stack::exhausted() {
            return Err(Self::unsupported(
                "layout",
                "nesting depth exceeded stack budget",
            ));
        }
        Ok(())
    }
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { property, value } => {
                write!(f, "unsupported layout value {property}: {value}")
            }
            Self::Text(err) => write!(f, "text layout failed: {err}"),
        }
    }
}

impl std::error::Error for LayoutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Text(err) => Some(err),
            Self::Unsupported { .. } => None,
        }
    }
}

impl From<TextError> for LayoutError {
    fn from(err: TextError) -> Self {
        Self::Text(err)
    }
}
