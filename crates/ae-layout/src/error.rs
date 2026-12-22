#![forbid(unsafe_code)]

//! Layout failures. Unimplemented layout-affecting values are reported here
//! instead of being dropped.

use std::cell::Cell;
use std::fmt;

use ae_text::TextError;

thread_local! {
    static FALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
    static FALLBACK_COUNT: Cell<usize> = const { Cell::new(0) };
}

/// Scoped opt-in for falling back and counting [`LayoutError::Unsupported`] values.
pub(crate) struct FallbackGuard {
    prev_depth: usize,
    prev_count: usize,
}

impl FallbackGuard {
    pub(crate) fn enter() -> Self {
        let prev_depth = FALLBACK_DEPTH.get();
        let prev_count = FALLBACK_COUNT.get();
        FALLBACK_DEPTH.set(prev_depth.saturating_add(1));
        FALLBACK_COUNT.set(0);
        Self {
            prev_depth,
            prev_count,
        }
    }

    pub(crate) fn count() -> usize {
        FALLBACK_COUNT.get()
    }
}

impl Drop for FallbackGuard {
    fn drop(&mut self) {
        FALLBACK_DEPTH.set(self.prev_depth);
        FALLBACK_COUNT.set(self.prev_count);
    }
}

pub(crate) fn fallback_enabled() -> bool {
    FALLBACK_DEPTH.get() > 0
}

pub(crate) fn record_fallback() {
    FALLBACK_COUNT.set(FALLBACK_COUNT.get().saturating_add(1));
}

pub(crate) fn or_fallback_with<T>(
    result: Result<T, LayoutError>,
    default: impl FnOnce() -> T,
) -> Result<T, LayoutError> {
    match result {
        Err(LayoutError::Unsupported { .. }) if fallback_enabled() => {
            record_fallback();
            Ok(default())
        }
        other => other,
    }
}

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
