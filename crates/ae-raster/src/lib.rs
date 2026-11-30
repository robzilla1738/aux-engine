#![forbid(unsafe_code)]

//! Clean-room deterministic CPU and hybrid GPU rasterizer for Aux Engine.
//!
//! `ae-raster` owns its vector geometry, color conversion, scanline/sample
//! algorithms, sparse-strip construction, and GPU shader pipelines. No Skia,
//! `WebRender`, `wgpu`, or other raster/GPU wrapper codebase is imported.
//!
//! Spec: Aux Engine SPEC §13 (Paint, Hybrid GPU Raster, and Compositing).

use std::fmt;

pub mod color;
pub mod cpu;
pub mod geometry;
pub mod gpu;
pub mod path;
pub mod scene;

pub use color::{Color, ColorSpace, LinearColor};
pub use cpu::CpuRasterizer;
pub use geometry::{AffineTransform, Point, Rect, Size};
pub use gpu::HybridRasterizer;
pub use path::{FillRule, LineSegment, Path, PathBuilder, PathCommand};
pub use scene::{DisplayCommand, DisplayScene, Image, LinearGradient};

/// Errors returned by validation, path processing, CPU rasterization, or GPU execution.
#[derive(Debug)]
pub enum RasterError {
    /// Invalid geometry, color, dimensions, or memory-size arithmetic.
    Validation(String),
    /// Owned GPU backend error.
    Gpu(ae_gpu::GpuError),
}

impl fmt::Display for RasterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) => write!(f, "raster validation failed: {message}"),
            Self::Gpu(error) => write!(f, "raster GPU execution failed: {error}"),
        }
    }
}

impl std::error::Error for RasterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(_) => None,
            Self::Gpu(error) => Some(error),
        }
    }
}
