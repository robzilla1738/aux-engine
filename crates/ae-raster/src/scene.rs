//! Display scene and image data structures consumed by exact rasterizers.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and hybrid raster tiers).

use std::sync::Arc;

use crate::RasterError;
use crate::color::LinearColor;
use crate::geometry::Rect;
use crate::glyph::GlyphMask;
use crate::path::{FillRule, Path};

/// Tightly packed non-premultiplied RGBA8 image in row-major top-to-bottom order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes in sRGB-encoded RGBA order.
    pub pixels: Vec<u8>,
}

impl Image {
    /// Creates an image after exact size validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] when dimensions or byte length are invalid.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, RasterError> {
        let expected = pixel_byte_len(width, height)?;
        if pixels.len() != expected {
            return Err(RasterError::Validation(format!(
                "image byte length {} does not match expected {expected}",
                pixels.len()
            )));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Reads one pixel or returns `None` outside the image.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ])
    }
}

/// Exact byte count for an RGBA8 surface.
///
/// # Errors
/// Returns validation errors for zero dimensions or arithmetic overflow.
pub fn pixel_byte_len(width: u32, height: u32) -> Result<usize, RasterError> {
    if width == 0 || height == 0 {
        return Err(RasterError::Validation(
            "scene dimensions must be non-zero".into(),
        ));
    }
    if width >= (1 << 24) || height >= (1 << 24) {
        return Err(RasterError::Validation(
            "scene dimensions must remain exactly representable in binary32 pixels".into(),
        ));
    }
    usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| RasterError::Validation("surface byte size overflows usize".into()))
}

/// Two-color linear gradient in device pixel space.
///
/// Spec: CSS Images 4 §3.5 (`linear-gradient()` interpolation line).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearGradient {
    /// Gradient line start point x.
    pub x0: f32,
    /// Gradient line start point y.
    pub y0: f32,
    /// Gradient line end point x.
    pub x1: f32,
    /// Gradient line end point y.
    pub y1: f32,
    /// Color at position 0.
    pub start_color: LinearColor,
    /// Color at position 1.
    pub end_color: LinearColor,
}

impl LinearGradient {
    /// Validates finite endpoints.
    ///
    /// # Errors
    /// Returns validation errors for non-finite or degenerate gradient lines.
    pub fn validate(&self) -> Result<(), RasterError> {
        if ![self.x0, self.y0, self.x1, self.y1]
            .iter()
            .all(|v| v.is_finite())
        {
            return Err(RasterError::Validation(
                "gradient endpoints must be finite".into(),
            ));
        }
        if (self.x0 - self.x1).abs() <= f32::EPSILON && (self.y0 - self.y1).abs() <= f32::EPSILON {
            return Err(RasterError::Validation(
                "gradient line must not be degenerate".into(),
            ));
        }
        Ok(())
    }
}

/// One placed glyph: a cached coverage mask at a device-space pen origin.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphPlacement {
    /// Coverage mask for this glyph at the run's device size.
    pub mask: Arc<GlyphMask>,
    /// Pen origin `x` in device pixels (the glyph origin on the baseline).
    pub x: f32,
    /// Pen origin `y` in device pixels.
    pub y: f32,
}

/// One raster display command in exact paint order.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayCommand {
    /// Axis-aligned solid rectangle fast path.
    SolidRect {
        /// Rectangle in device pixels.
        rect: Rect,
        /// Linear-light straight-alpha color.
        color: LinearColor,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Axis-aligned rectangle filled with a two-color linear gradient.
    LinearGradientRect {
        /// Rectangle in device pixels.
        rect: Rect,
        /// Gradient definition in device pixels.
        gradient: LinearGradient,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Analytic filled vector path.
    FillPath {
        /// Flattenable vector path in device pixels.
        path: Path,
        /// Fill rule.
        fill_rule: FillRule,
        /// Linear-light straight-alpha color.
        color: LinearColor,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Placed glyph masks filled with one run color.
    ///
    /// Spec: CSS Text 3 §4 (glyph positioning), CSS Color 4 §4 (text fill color).
    GlyphRun {
        /// Glyphs in paint order, each with its own cached mask.
        glyphs: Vec<GlyphPlacement>,
        /// Linear-light straight-alpha text color.
        color: LinearColor,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
}

impl DisplayCommand {
    /// Optional clip attached to this command.
    #[must_use]
    pub const fn clip(&self) -> Option<Rect> {
        match *self {
            Self::SolidRect { clip, .. }
            | Self::LinearGradientRect { clip, .. }
            | Self::FillPath { clip, .. }
            | Self::GlyphRun { clip, .. } => clip,
        }
    }
}

/// Complete rasterization scene in device pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayScene {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Opaque or transparent linear-light background.
    pub background: LinearColor,
    /// Exact paint-order commands.
    pub commands: Vec<DisplayCommand>,
}

impl DisplayScene {
    /// Creates a scene after validation.
    ///
    /// # Errors
    /// Returns validation errors for zero dimensions, overflow, or invalid commands.
    pub fn new(
        width: u32,
        height: u32,
        background: LinearColor,
        commands: Vec<DisplayCommand>,
    ) -> Result<Self, RasterError> {
        let _len = pixel_byte_len(width, height)?;
        let scene = Self {
            width,
            height,
            background,
            commands,
        };
        scene.validate()?;
        Ok(scene)
    }

    /// Validates all geometry and gradient input without rasterizing.
    ///
    /// # Errors
    /// Returns the first invalid scene property.
    pub fn validate(&self) -> Result<(), RasterError> {
        let _len = pixel_byte_len(self.width, self.height)?;
        for command in &self.commands {
            match command {
                DisplayCommand::SolidRect { rect, clip, .. } => {
                    validate_rect(*rect, "solid rect")?;
                    if let Some(clip) = clip {
                        validate_rect(*clip, "solid rect clip")?;
                    }
                }
                DisplayCommand::LinearGradientRect {
                    rect,
                    gradient,
                    clip,
                } => {
                    validate_rect(*rect, "gradient rect")?;
                    gradient.validate()?;
                    if let Some(clip) = clip {
                        validate_rect(*clip, "gradient rect clip")?;
                    }
                }
                DisplayCommand::FillPath { clip, .. } => {
                    if let Some(clip) = clip {
                        validate_rect(*clip, "path clip")?;
                    }
                }
                DisplayCommand::GlyphRun { glyphs, clip, .. } => {
                    if let Some(clip) = clip {
                        validate_rect(*clip, "glyph run clip")?;
                    }
                    for glyph in glyphs {
                        if !glyph.x.is_finite() || !glyph.y.is_finite() {
                            return Err(RasterError::Validation(
                                "glyph placement origins must be finite".into(),
                            ));
                        }
                        let expected = usize::try_from(glyph.mask.width).ok().and_then(|width| {
                            usize::try_from(glyph.mask.height)
                                .ok()
                                .and_then(|height| width.checked_mul(height))
                        });
                        if expected != Some(glyph.mask.coverage.len()) {
                            return Err(RasterError::Validation(
                                "glyph mask coverage length does not match its dimensions".into(),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Scene bounds rectangle.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        Rect {
            x0: 0.0,
            y0: 0.0,
            x1: crate::geometry::exact_u32_to_f32(self.width),
            y1: crate::geometry::exact_u32_to_f32(self.height),
        }
    }
}

fn validate_rect(rect: Rect, label: &str) -> Result<(), RasterError> {
    if ![rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .all(|v| v.is_finite())
    {
        return Err(RasterError::Validation(format!(
            "{label} edges must be finite"
        )));
    }
    if rect.x1 < rect.x0 || rect.y1 < rect.y0 {
        return Err(RasterError::Validation(format!(
            "{label} max edges precede min edges"
        )));
    }
    Ok(())
}
