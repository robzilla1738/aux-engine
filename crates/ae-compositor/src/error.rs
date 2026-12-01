//! Compositor failures. These are values, not panics.

use std::fmt;

use ae_gpu::GpuError;

/// Failure from a compositor operation.
#[derive(Debug)]
pub enum CompositorError {
    /// A size, scale, time, or coordinate is outside the compositor's domain.
    Validation(String),
    /// The existing Metal render path rejected the frame.
    Metal(String),
}

impl fmt::Display for CompositorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) => {
                write!(formatter, "compositor validation failed: {message}")
            }
            Self::Metal(message) => write!(formatter, "Metal frame submission failed: {message}"),
        }
    }
}

impl std::error::Error for CompositorError {}

impl From<GpuError> for CompositorError {
    fn from(error: GpuError) -> Self {
        Self::Metal(error.to_string())
    }
}

pub(crate) fn validation(message: impl Into<String>) -> CompositorError {
    CompositorError::Validation(message.into())
}
