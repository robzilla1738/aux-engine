//! Display scene and image data structures consumed by exact rasterizers.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and hybrid raster tiers).

use std::sync::Arc;

use crate::RasterError;
use crate::color::{ColorSpace, LinearColor};
use crate::decoration::{LineSet, LineSpan};
use crate::geometry::{AffineTransform, Rect};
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

/// Color interpolation space for general multi-stop gradients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GradientSpace {
    /// Gamma-encoded sRGB interpolation.
    Srgb,
    /// Linear-light sRGB interpolation.
    LinearSrgb,
    /// Perceptually uniform Oklab interpolation (CSS Color 4 §12).
    Oklab,
}

/// One stop of a multi-stop gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// Normalized position along the gradient (`0.0`..=`1.0`, monotonic).
    pub offset: f32,
    /// Straight-alpha linear-light stop color.
    pub color: LinearColor,
}

/// Geometry of a CSS gradient in device space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientKind {
    /// Linear gradient from `(x0, y0)` to `(x1, y1)`.
    Linear {
        /// Start X.
        x0: f32,
        /// Start Y.
        y0: f32,
        /// End X.
        x1: f32,
        /// End Y.
        y1: f32,
    },
    /// Elliptical/circular radial gradient centered at `(cx, cy)` with radii `(rx, ry)`.
    Radial {
        /// Center X.
        cx: f32,
        /// Center Y.
        cy: f32,
        /// Horizontal radius.
        rx: f32,
        /// Vertical radius.
        ry: f32,
    },
    /// Gradient whose color line runs between two circles, the one with the
    /// largest parameter that still has a non-negative radius winning.
    ///
    /// Spec: HTML `createRadialGradient()`; OpenType `COLR` `PaintRadialGradient`.
    TwoCircle {
        /// Maps the space of the circles to device pixels.
        transform: AffineTransform,
        /// Center `x`, center `y` and radius at offset 0.
        start: [f32; 3],
        /// Center `x`, center `y` and radius at offset 1.
        end: [f32; 3],
    },
    /// Conic gradient centered at `(cx, cy)` starting at `angle_rad` clockwise from 12 o'clock.
    Conic {
        /// Center X.
        cx: f32,
        /// Center Y.
        cy: f32,
        /// Starting angle in radians (clockwise from up).
        angle_rad: f32,
    },
}

/// Where an image lying on a plane seen in perspective shows.
///
/// Spec: CSS Transforms 2 §10.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projection {
    /// Row-major 3x3 homography from device pixel positions to the plane.
    pub to_plane: [f32; 9],
    /// The homogeneous `w` of the plane point `(x, y)` is
    /// `depth[0] x + depth[1] y + depth[2]`; the plane shows where it is positive.
    pub depth: [f32; 3],
    /// The part of the plane that is painted.
    pub area: Rect,
    /// The plane rectangle one copy of the image covers.
    pub tile: Rect,
    /// Whether copies repeat over `area`.
    pub repeating: bool,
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
    /// The decoration lines across one run of text: one command however many
    /// lines and dashes there are. A rasterizer expands the part it is drawing
    /// with [`LineSet::draw`] and keeps nothing.
    ///
    /// Spec: CSS Text Decoration 4 §5.1.
    TextLines {
        /// The lines, shared by the runs they cross.
        lines: Arc<LineSet>,
        /// Where they lie across this run.
        span: LineSpan,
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
    /// Arbitrary path filled with a multi-stop linear, radial, or conic gradient.
    FillGradient {
        /// Flattenable vector path in device pixels.
        path: Path,
        /// Fill rule.
        fill_rule: FillRule,
        /// Gradient geometry.
        kind: GradientKind,
        /// Sorted color stops.
        stops: Vec<GradientStop>,
        /// Whether stops repeat outside `[0, 1]`.
        repeating: bool,
        /// Interpolation color space.
        space: GradientSpace,
        /// Optional axis-aligned clip rectangle.
        clip: Option<Rect>,
    },
    /// Applies a `backdrop-filter` chain to the already-painted framebuffer
    /// inside `rect` (or `mask` when rounded/transformed).
    ///
    /// Spec: CSS Filter Effects 2 §2.1.
    BackdropFilter {
        /// Bounding rectangle in device pixels.
        rect: Rect,
        /// Optional rounded/transformed boundary mask.
        mask: Option<Path>,
        /// Ordered backdrop filter operations.
        filters: Vec<LayerFilter>,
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
    /// An image on a plane seen in perspective. The source is sampled where
    /// the scene is drawn, so the command costs no pixels of its own.
    ///
    /// Spec: CSS Transforms 2 §10; the source is sampled bilinearly.
    ProjectedImage {
        /// Device pixels the projection can reach.
        rect: Rect,
        /// Source pixels (sRGB-encoded RGBA8).
        image: Arc<Image>,
        /// How device pixels map into the image.
        projection: Projection,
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
    /// Opens an isolated transparent buffer for an analytic path clip.
    BeginClipLayer,
    /// Masks the current layer by `path` (`fill_rule`, `clip`) and composites it onto the parent.
    EndClipLayer {
        /// Clip mask path in device pixels.
        path: Path,
        /// Fill rule for `path`.
        fill_rule: FillRule,
        /// Optional axis-aligned outer clip.
        clip: Option<Rect>,
    },
    /// Opens an isolated transparent buffer whose alpha channel masks the
    /// underlying layer when [`DisplayCommand::EndAlphaMask`] closes it.
    BeginAlphaMask,
    /// Applies the top alpha mask buffer (`DestinationIn`) onto the underlying layer.
    EndAlphaMask,
    /// Filters the current layer, then composites it onto the parent with a CSS
    /// `mix-blend-mode` operator (Compositing and Blending Level 1 §§5, 9–10).
    EndBlendLayer {
        /// Group opacity in `[0, 1]`, applied after `filter`.
        opacity: f32,
        /// Filter applied to the isolated group.
        filter: LayerFilter,
        /// Non-destructive CSS blend mode operator.
        blend_mode: BlendMode,
    },
}

/// CSS Compositing and Blending Level 1 §10 blend modes.
///
/// Spec: Compositing and Blending Level 1 §§9–10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    /// Default source-over compositing with no color blending.
    #[default]
    Normal,
    /// Multiplies backdrop and source channel values.
    Multiply,
    /// Complements, multiplies, and complements back.
    Screen,
    /// Multiply on dark backdrops, screen on light backdrops.
    Overlay,
    /// Selects the darker of backdrop and source.
    Darken,
    /// Selects the lighter of backdrop and source.
    Lighten,
    /// Brightens the backdrop to reflect the source.
    ColorDodge,
    /// Darkens the backdrop to reflect the source.
    ColorBurn,
    /// Overlay with source and backdrop swapped.
    HardLight,
    /// Softened dark/light contrast blend.
    SoftLight,
    /// Absolute difference of backdrop and source.
    Difference,
    /// Lower-contrast difference blend.
    Exclusion,
    /// Source hue with backdrop saturation and luminosity.
    Hue,
    /// Source saturation with backdrop hue and luminosity.
    Saturation,
    /// Source hue and saturation with backdrop luminosity.
    Color,
    /// Source luminosity with backdrop hue and saturation.
    Luminosity,
    /// Porter-Duff `clear`: neither source nor backdrop remains.
    Clear,
    /// Porter-Duff `copy`: the source replaces the backdrop.
    Copy,
    /// Porter-Duff `destination`: the backdrop alone.
    Destination,
    /// Porter-Duff `destination-over`: the source behind the backdrop.
    DestinationOver,
    /// Porter-Duff `source-in`: the source where the backdrop is.
    SourceIn,
    /// Porter-Duff `destination-in`: the backdrop where the source is.
    DestinationIn,
    /// Porter-Duff `source-out`: the source where the backdrop is not.
    SourceOut,
    /// Porter-Duff `destination-out`: the backdrop where the source is not.
    DestinationOut,
    /// Porter-Duff `source-atop`: the source over the backdrop, inside it.
    SourceAtop,
    /// Porter-Duff `destination-atop`: the backdrop over the source, inside it.
    DestinationAtop,
    /// Porter-Duff `xor`: each where the other is not.
    Xor,
    /// Porter-Duff `lighter`: the sum of the two.
    Lighter,
}

impl BlendMode {
    /// The fractions of the source and of the backdrop that a Porter-Duff
    /// operator keeps at a pixel with these alphas, or `None` for a blend mode.
    ///
    /// Spec: Compositing and Blending Level 1 §9.1.
    #[must_use]
    pub fn porter_duff(self, source_alpha: f32, backdrop_alpha: f32) -> Option<(f32, f32)> {
        let (sa, da) = (source_alpha, backdrop_alpha);
        Some(match self {
            Self::Clear => (0.0, 0.0),
            Self::Copy => (1.0, 0.0),
            Self::Destination => (0.0, 1.0),
            Self::DestinationOver => (1.0 - da, 1.0),
            Self::SourceIn => (da, 0.0),
            Self::DestinationIn => (0.0, sa),
            Self::SourceOut => (1.0 - da, 0.0),
            Self::DestinationOut => (0.0, 1.0 - sa),
            Self::SourceAtop => (da, 1.0 - sa),
            Self::DestinationAtop => (1.0 - da, sa),
            Self::Xor => (1.0 - da, 1.0 - sa),
            Self::Lighter => (1.0, 1.0),
            _ => return None,
        })
    }

    /// Whether the operator changes the backdrop where the source is empty, so
    /// the whole backdrop takes part and not only the source's area.
    #[must_use]
    pub const fn erases_uncovered_backdrop(self) -> bool {
        matches!(
            self,
            Self::Clear
                | Self::Copy
                | Self::SourceIn
                | Self::DestinationIn
                | Self::SourceOut
                | Self::DestinationAtop
        )
    }

    /// Parses a CSS `<blend-mode>` keyword (case-insensitive ASCII).
    #[must_use]
    pub fn from_css(keyword: &str) -> Option<Self> {
        Some(match keyword.to_ascii_lowercase().as_str() {
            "normal" => Self::Normal,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => return None,
        })
    }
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
    /// `brightness(amount)`.
    Brightness {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `contrast(amount)`.
    Contrast {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `saturate(amount)`.
    Saturate {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `sepia(amount)` in `[0, 1]`.
    Sepia {
        /// Amount (`0` is identity, `1` is full sepia).
        amount: f32,
    },
    /// `hue-rotate(angle)` in degrees.
    HueRotate {
        /// Angle in degrees.
        degrees: f32,
    },
    /// `opacity(amount)` in `[0, 1]`.
    Opacity {
        /// Opacity multiplier.
        amount: f32,
    },
    /// `drop-shadow(dx dy blur color)` (CSS Filter Effects 1 §9).
    ///
    /// Takes the source alpha, tints with `color`, blurs by standard deviation
    /// `blur`, offsets by `(dx, dy)`, and composites the source over the shadow.
    DropShadow {
        /// Horizontal shadow offset in pixels.
        dx: f32,
        /// Vertical shadow offset in pixels.
        dy: f32,
        /// Gaussian blur standard deviation in pixels (`>= 0`).
        blur: f32,
        /// Straight-alpha linear-light shadow color.
        color: LinearColor,
    },
}

impl DisplayCommand {
    /// Optional clip attached to this command.
    #[must_use]
    pub const fn clip(&self) -> Option<Rect> {
        match self {
            Self::SolidRect { clip, .. }
            | Self::TextLines { clip, .. }
            | Self::LinearGradientRect { clip, .. }
            | Self::FillPath { clip, .. }
            | Self::FillGradient { clip, .. }
            | Self::BackdropFilter { clip, .. }
            | Self::GlyphRun { clip, .. }
            | Self::Image { clip, .. }
            | Self::RepeatedImage { clip, .. }
            | Self::ProjectedImage { clip, .. }
            | Self::EndClipLayer { clip, .. } => *clip,
            Self::BeginLayer
            | Self::EndLayer { .. }
            | Self::EndBlendLayer { .. }
            | Self::BeginClipLayer
            | Self::BeginAlphaMask
            | Self::EndAlphaMask => None,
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
            validate_command(command)?;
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

#[allow(clippy::too_many_lines)]
fn validate_command(command: &DisplayCommand) -> Result<(), RasterError> {
    match command {
        DisplayCommand::SolidRect { rect, clip, .. } => {
            validate_rect(*rect, "solid rect")?;
            if let Some(clip) = clip {
                validate_rect(*clip, "solid rect clip")?;
            }
        }
        DisplayCommand::TextLines { span, clip, .. } => {
            if !span.is_finite() {
                return Err(RasterError::Validation(
                    "decoration line placement must be finite".into(),
                ));
            }
            if let Some(clip) = clip {
                validate_rect(*clip, "decoration line clip")?;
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
        DisplayCommand::FillGradient {
            kind, stops, clip, ..
        } => {
            validate_gradient_kind(*kind)?;
            if stops.is_empty() {
                return Err(RasterError::Validation(
                    "gradient must have at least one stop".into(),
                ));
            }
            let mut prev = f32::NEG_INFINITY;
            for stop in stops {
                if !stop.offset.is_finite() || stop.offset < prev {
                    return Err(RasterError::Validation(
                        "gradient stops must be finite and non-decreasing".into(),
                    ));
                }
                prev = stop.offset;
            }
            if let Some(clip) = clip {
                validate_rect(*clip, "gradient clip")?;
            }
        }
        DisplayCommand::BackdropFilter {
            rect,
            filters,
            clip,
            ..
        } => {
            validate_rect(*rect, "backdrop filter rect")?;
            for filter in filters {
                validate_layer_filter(*filter)?;
            }
            if let Some(clip) = clip {
                validate_rect(*clip, "backdrop filter clip")?;
            }
        }
        DisplayCommand::GlyphRun { glyphs, clip, .. } => {
            validate_glyph_run(glyphs, *clip)?;
        }
        DisplayCommand::Image {
            rect,
            image,
            opacity,
            clip,
        } => validate_image_command(*rect, None, image, *opacity, *clip)?,
        DisplayCommand::RepeatedImage {
            rect,
            tile,
            image,
            opacity,
            clip,
        } => validate_image_command(*rect, Some(*tile), image, *opacity, *clip)?,
        DisplayCommand::ProjectedImage {
            rect,
            image,
            projection,
            opacity,
            clip,
        } => {
            validate_image_command(*rect, Some(projection.tile), image, *opacity, *clip)?;
            validate_projection(projection)?;
        }
        DisplayCommand::BeginLayer
        | DisplayCommand::EndLayer { .. }
        | DisplayCommand::EndBlendLayer { .. }
        | DisplayCommand::BeginClipLayer
        | DisplayCommand::BeginAlphaMask
        | DisplayCommand::EndAlphaMask => {}
        DisplayCommand::EndClipLayer { clip, .. } => {
            if let Some(clip) = clip {
                validate_rect(*clip, "clip layer clip")?;
            }
        }
    }
    Ok(())
}

fn validate_glyph_run(glyphs: &[GlyphPlacement], clip: Option<Rect>) -> Result<(), RasterError> {
    if let Some(clip) = clip {
        validate_rect(clip, "glyph run clip")?;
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
    Ok(())
}

fn validate_image_command(
    rect: Rect,
    tile: Option<Rect>,
    image: &Image,
    opacity: f32,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    validate_rect(rect, "image rect")?;
    if let Some(tile) = tile {
        validate_rect(tile, "image tile")?;
        if tile.is_empty() || !tile.width().is_finite() || !tile.height().is_finite() {
            return Err(RasterError::Validation(
                "image tile dimensions must be positive and finite".into(),
            ));
        }
    }
    if !(0.0..=1.0).contains(&opacity) {
        return Err(RasterError::Validation(
            "image opacity must be in [0, 1]".into(),
        ));
    }
    if let Some(clip) = clip {
        validate_rect(clip, "image clip")?;
    }
    let expected = pixel_byte_len(image.width, image.height)
        .map_err(|_| RasterError::Validation("image dimensions overflow".into()))?;
    if image.pixels.len() != expected {
        return Err(RasterError::Validation(
            "image byte length does not match its dimensions".into(),
        ));
    }
    Ok(())
}

fn validate_projection(projection: &Projection) -> Result<(), RasterError> {
    validate_rect(projection.area, "projected image area")?;
    if !projection
        .to_plane
        .iter()
        .chain(&projection.depth)
        .all(|v| v.is_finite())
    {
        return Err(RasterError::Validation(
            "image projection must be finite".into(),
        ));
    }
    Ok(())
}

fn validate_gradient_kind(kind: GradientKind) -> Result<(), RasterError> {
    match kind {
        GradientKind::Linear { x0, y0, x1, y1 } => {
            if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
                return Err(RasterError::Validation(
                    "linear gradient endpoints must be finite".into(),
                ));
            }
        }
        GradientKind::Radial { cx, cy, rx, ry } => {
            if ![cx, cy, rx, ry].iter().all(|v| v.is_finite()) || rx < 0.0 || ry < 0.0 {
                return Err(RasterError::Validation(
                    "radial gradient geometry must be finite and non-negative".into(),
                ));
            }
        }
        GradientKind::TwoCircle {
            transform: t,
            start,
            end,
        } => {
            let finite = [t.a, t.b, t.c, t.d, t.e, t.f]
                .iter()
                .chain(&start)
                .chain(&end)
                .all(|v| v.is_finite());
            if !finite || start[2] < 0.0 || end[2] < 0.0 {
                return Err(RasterError::Validation(
                    "two-circle gradient geometry must be finite with non-negative radii".into(),
                ));
            }
        }
        GradientKind::Conic { cx, cy, angle_rad } => {
            if ![cx, cy, angle_rad].iter().all(|v| v.is_finite()) {
                return Err(RasterError::Validation(
                    "conic gradient geometry must be finite".into(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_layer_filter(filter: LayerFilter) -> Result<(), RasterError> {
    match filter {
        LayerFilter::None => {}
        LayerFilter::Invert { amount } => {
            if !amount.is_finite() {
                return Err(RasterError::Validation(
                    "invert() amount must be finite".into(),
                ));
            }
        }
        LayerFilter::Grayscale { amount }
        | LayerFilter::Sepia { amount }
        | LayerFilter::Opacity { amount } => {
            if !(0.0..=1.0).contains(&amount) {
                return Err(RasterError::Validation(
                    "filter amount must be finite and in [0, 1]".into(),
                ));
            }
        }
        LayerFilter::Brightness { amount }
        | LayerFilter::Contrast { amount }
        | LayerFilter::Saturate { amount } => {
            if !amount.is_finite() || amount < 0.0 {
                return Err(RasterError::Validation(
                    "filter multiplier must be finite and non-negative".into(),
                ));
            }
        }
        LayerFilter::Blur { radius } => {
            if !radius.is_finite() || radius < 0.0 {
                return Err(RasterError::Validation(
                    "blur() radius must be finite and non-negative".into(),
                ));
            }
        }
        LayerFilter::HueRotate { degrees } => {
            if !degrees.is_finite() {
                return Err(RasterError::Validation(
                    "hue-rotate() angle must be finite".into(),
                ));
            }
        }
        LayerFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => {
            if !dx.is_finite() || !dy.is_finite() || !blur.is_finite() || blur < 0.0 {
                return Err(RasterError::Validation(
                    "drop-shadow() offsets must be finite and blur must be non-negative".into(),
                ));
            }
            LinearColor::new(color.r, color.g, color.b, color.a)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenLayer {
    Effect,
    Clip,
    AlphaMask,
}

fn validate_layer_stack(commands: &[DisplayCommand]) -> Result<(), RasterError> {
    let mut stack: Vec<OpenLayer> = Vec::new();
    for command in commands {
        match command {
            DisplayCommand::BeginLayer => {
                stack.push(OpenLayer::Effect);
            }
            DisplayCommand::EndLayer { opacity, filter }
            | DisplayCommand::EndBlendLayer {
                opacity, filter, ..
            } => {
                if stack.pop() != Some(OpenLayer::Effect) {
                    return Err(RasterError::Validation(
                        "opacity layer ended before it began".into(),
                    ));
                }
                if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                    return Err(RasterError::Validation(
                        "opacity layer opacity must be finite and in [0, 1]".into(),
                    ));
                }
                if !matches!(filter, LayerFilter::Blur { .. }) {
                    validate_layer_filter(*filter)?;
                }
            }
            DisplayCommand::BeginClipLayer => {
                stack.push(OpenLayer::Clip);
            }
            DisplayCommand::EndClipLayer { .. } if stack.pop() != Some(OpenLayer::Clip) => {
                return Err(RasterError::Validation(
                    "clip layer ended before it began".into(),
                ));
            }
            DisplayCommand::BeginAlphaMask => {
                stack.push(OpenLayer::AlphaMask);
            }
            DisplayCommand::EndAlphaMask if stack.pop() != Some(OpenLayer::AlphaMask) => {
                return Err(RasterError::Validation(
                    "alpha mask layer ended before it began".into(),
                ));
            }
            // The guarded arms above matched the unbalanced ends.
            DisplayCommand::EndClipLayer { .. }
            | DisplayCommand::EndAlphaMask
            | DisplayCommand::SolidRect { .. }
            | DisplayCommand::TextLines { .. }
            | DisplayCommand::LinearGradientRect { .. }
            | DisplayCommand::FillPath { .. }
            | DisplayCommand::FillGradient { .. }
            | DisplayCommand::BackdropFilter { .. }
            | DisplayCommand::GlyphRun { .. }
            | DisplayCommand::Image { .. }
            | DisplayCommand::RepeatedImage { .. }
            | DisplayCommand::ProjectedImage { .. } => {}
        }
    }
    if stack.is_empty() {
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
