#![forbid(unsafe_code)]

//! Clean-room deterministic CPU and hybrid GPU rasterizer for Aux Engine.
//!
//! `ae-raster` owns its vector geometry, color conversion, scanline/sample
//! algorithms, sparse-strip construction, and GPU shader pipelines. No Skia,
//! `WebRender`, `wgpu`, or other raster/GPU wrapper codebase is imported.
//!
//! Text rasterizes through the Tier A glyph atlas in [`glyph`]: the caller hands in
//! glyph outlines and the atlas caches one coverage mask per face, device size, and
//! glyph id. This crate never parses font bytes.
//!
//! Spec: Aux Engine SPEC §13 (Paint, Hybrid GPU Raster, and Compositing).

use std::fmt;

pub mod color;
pub mod cpu;
pub mod decoration;
pub mod geometry;
pub mod glyph;
pub mod gpu;
pub mod path;
pub mod scene;

pub use color::{Color, ColorSpace, LinearColor};
pub use cpu::{
    CompactSurface, CpuRasterizer, DEFAULT_TILE_SIZE, FastCpuRasterizer, FastRasterOptions,
    PixelFormat, Rgba8Premul, RgbaF16, SimdBackend, SrgbSpriteSurface,
    composite_srgb_sprite_over_bg,
};
pub use decoration::{
    LineGeometry, LinePaint, LinePosition, LineSet, LineSpan, LineStroke, LineStyle,
};
pub use geometry::{AffineTransform, Point, Rect, Size};
pub use glyph::{
    FaceId, GlyphAtlas, GlyphKey, GlyphMask, LcdGlyphMask, OutlineSource, SubpixelOrder,
    SyntheticStyle, rasterize_outline, rasterize_outline_lcd, rasterize_outline_styled,
};
pub use gpu::HybridRasterizer;
pub use path::{FillRule, LineSegment, Path, PathBuilder, PathCommand};
pub use scene::{
    BlendMode, DisplayCommand, DisplayScene, GlyphPlacement, GradientKind, GradientSpace,
    GradientStop, Image, LayerFilter, LinearGradient, Projection,
};

/// Errors returned by validation, path processing, CPU rasterization, or GPU execution.
#[derive(Debug)]
pub enum RasterError {
    /// Invalid geometry, color, dimensions, or memory-size arithmetic.
    Validation(String),
    /// A valid raster feature that this tier does not implement yet.
    ///
    /// Returned instead of silently substituting different geometry or effects.
    Unsupported(String),
    /// Owned GPU backend error.
    Gpu(ae_gpu::GpuError),
}

impl fmt::Display for RasterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) => write!(f, "raster validation failed: {message}"),
            Self::Unsupported(message) => {
                write!(f, "raster feature not yet implemented: {message}")
            }
            Self::Gpu(error) => write!(f, "raster GPU execution failed: {error}"),
        }
    }
}

impl std::error::Error for RasterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(_) | Self::Unsupported(_) => None,
            Self::Gpu(error) => Some(error),
        }
    }
}
