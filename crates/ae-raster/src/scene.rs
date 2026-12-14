//! Display scene and image data structures consumed by exact rasterizers.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and hybrid raster tiers).

use std::sync::Arc;

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor};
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
    /// Color at `start_pos`.
    pub start_color: LinearColor,
    /// Color at `end_pos`.
    pub end_color: LinearColor,
    /// First stop position as a fraction of the gradient line (CSS Images 3 §3.2).
    ///
    /// May lie outside `[0, 1]`; pixels before it take `start_color`. Equal to
    /// `end_pos` for a hard stop, where the end color takes over at the position.
    pub start_pos: f32,
    /// Second stop position as a fraction of the gradient line; never before
    /// `start_pos` after stop fixing (CSS Images 3 §3.2).
    pub end_pos: f32,
    /// Space the two colors interpolate in, premultiplied by alpha.
    ///
    /// Spec: CSS Color 4 §12.2 and CSS Images 4 §3.5. Only gamma-encoded sRGB
    /// (`Srgb`, the legacy default) and linear-light sRGB (`LinearSrgb`, the
    /// explicit `in srgb-linear` method) are representable; every other
    /// interpolation space is rejected by [`Self::validate`] instead of being
    /// approximated.
    pub interpolation: ColorSpace,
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
        if !self.start_pos.is_finite() || !self.end_pos.is_finite() {
            return Err(RasterError::Validation(
                "gradient stop positions must be finite".into(),
            ));
        }
        if self.end_pos < self.start_pos {
            return Err(RasterError::Validation(
                "gradient stop positions must be non-decreasing".into(),
            ));
        }
        if !matches!(
            self.interpolation,
            ColorSpace::Srgb | ColorSpace::LinearSrgb
        ) {
            return Err(RasterError::Validation(
                "gradient interpolation space must be sRGB or sRGB-linear".into(),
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
    /// Axis-aligned image blit (replaced elements, background images).
    ///
    /// Spec: CSS Images 3 §5 (the concrete object size). The source is sampled
    /// with nearest-neighbour filtering; `rect` is the destination in device
    /// pixels and the image scales to cover it exactly.
    Image {
        /// Destination rectangle in device pixels.
        rect: Rect,
        /// Source pixels (sRGB-encoded RGBA8).
        image: Arc<Image>,
        /// Effect opacity multiplier (`1.0` when no group fades the image).
        opacity: f32,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Spec: CSS Backgrounds 3 §2.4. Repeat the complete image on both
    /// axes, clipping partial tiles without stretching the source.
    RepeatedImage {
        /// Painting area in device pixels.
        rect: Rect,
        /// Position and size of one full tile in device pixels.
        tile: Rect,
        /// Source pixels (sRGB-encoded RGBA8).
        image: Arc<Image>,
        /// Effect opacity multiplier in `[0, 1]`.
        opacity: f32,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Opens an isolated transparent buffer. Later commands paint into it until
    /// the matching [`DisplayCommand::EndLayer`].
    ///
    /// Spec: CSS Color 3 §3.2 (opacity applies to the element and its
    /// descendants as one group); CSS Filter Effects 1 §6 (a filter applies to
    /// that group before the group is composited).
    BeginLayer,
    /// Filters the current layer, then composites it onto the parent.
    EndLayer {
        /// Group opacity in `[0, 1]`, applied after `filter`.
        opacity: f32,
        /// Filter applied to the isolated group. `None` leaves the samples.
        filter: LayerFilter,
    },
}

/// Filter applied to one isolated layer before its opacity composite.
///
/// Spec: CSS Filter Effects 1 §6 and §9 (`invert()` is a component transfer
/// on gamma-encoded sRGB; alpha is unchanged).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LayerFilter {
    /// No filter.
    None,
    /// `invert(amount)`. `0` is the identity and `1` is a full inversion.
    Invert {
        /// Amount in the CSS filter function (`1` means `100%`).
        amount: f32,
    },
    /// `grayscale(amount)` color-matrix desaturation in `[0, 1]`.
    ///
    /// Spec: CSS Filter Effects 1 §6 and §9.3.
    Grayscale {
        /// Desaturation amount in `[0, 1]`.
        amount: f32,
    },
    /// `blur(radius)`: a Gaussian with the given standard deviation in CSS
    /// pixels (Filter Effects 1 §8.3), applied to the layer before it
    /// composites.
    Blur {
        /// Standard deviation in CSS pixels; `0` is the identity.
        radius: f32,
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
            | Self::GlyphRun { clip, .. }
            | Self::Image { clip, .. }
            | Self::RepeatedImage { clip, .. } => clip,
            Self::BeginLayer | Self::EndLayer { .. } => None,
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
                DisplayCommand::Image {
                    rect,
                    image,
                    opacity,
                    clip,
                }
                | DisplayCommand::RepeatedImage {
                    rect,
                    image,
                    opacity,
                    clip,
                    ..
                } => {
                    validate_rect(*rect, "image rect")?;
                    if let DisplayCommand::RepeatedImage { tile, .. } = command {
                        validate_rect(*tile, "image tile")?;
                        if tile.is_empty()
                            || !tile.width().is_finite()
                            || !tile.height().is_finite()
                        {
                            return Err(RasterError::Validation(
                                "image tile dimensions must be positive and finite".into(),
                            ));
                        }
                    }
                    if !(0.0..=1.0).contains(opacity) {
                        return Err(RasterError::Validation(
                            "image opacity must be in [0, 1]".into(),
                        ));
                    }
                    if let Some(clip) = clip {
                        validate_rect(*clip, "image clip")?;
                    }
                    let expected = pixel_byte_len(image.width, image.height)
                        .map_err(|_| RasterError::Validation("image dimensions overflow".into()))?;
                    if image.pixels.len() != expected {
                        return Err(RasterError::Validation(
                            "image byte length does not match its dimensions".into(),
                        ));
                    }
                }
                DisplayCommand::BeginLayer | DisplayCommand::EndLayer { .. } => {}
            }
        }
        validate_layer_stack(&self.commands)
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

fn validate_layer_stack(commands: &[DisplayCommand]) -> Result<(), RasterError> {
    let mut depth: u32 = 0;
    for command in commands {
        match command {
            DisplayCommand::BeginLayer => {
                depth = depth.checked_add(1).ok_or_else(|| {
                    RasterError::Validation("opacity layer nesting overflows".into())
                })?;
            }
            DisplayCommand::EndLayer { opacity, filter } => {
                if depth == 0 {
                    return Err(RasterError::Validation(
                        "opacity layer ended before it began".into(),
                    ));
                }
                if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                    return Err(RasterError::Validation(
                        "opacity layer opacity must be finite and in [0, 1]".into(),
                    ));
                }
                if let LayerFilter::Invert { amount } = filter
                    && !amount.is_finite()
                {
                    return Err(RasterError::Validation(
                        "invert() amount must be finite".into(),
                    ));
                }
                if let LayerFilter::Grayscale { amount } = filter
                    && !(0.0..=1.0).contains(amount)
                {
                    return Err(RasterError::Validation(
                        "grayscale() amount must be finite and in [0, 1]".into(),
                    ));
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    if depth == 0 {
        Ok(())
    } else {
        Err(RasterError::Validation(
            "opacity layer was not closed".into(),
        ))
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
