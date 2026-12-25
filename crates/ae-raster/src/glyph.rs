//! Tier A glyph atlas: outline rasterization into reusable coverage masks.
//!
//! A text run reaches the raster layer as placed glyph ids, not paths. The atlas
//! turns one `(face, size, glyph)` triple into an anti-aliased coverage mask once
//! and hands the same immutable mask to every later placement of that glyph, so a
//! page of repeated letters rasterizes each letter shape exactly once.
//!
//! # Cache identity
//!
//! The key is the face key in the caller's font set, the device size in 26.6
//! fixed point (`px * 64`, so two sizes that differ by less than 1/64 px share a
//! mask), and the font glyph id. The caller supplies the face key; this module
//! never resolves a font, so it owns no font stack. [`OutlineSource`] supplies
//! the outline in device pixels, `y` down, relative to the glyph origin.
//!
//! # Placement
//!
//! A mask is rasterized on the integer device grid anchored at the glyph origin,
//! so it carries an integer `left`/`top` offset. Placement positions are the
//! laid-out glyph origins and are frequently fractional. Compositing therefore
//! samples the mask bilinearly at the placement phase ([`GlyphMask::sample`])
//! rather than quantizing the pen to whole pixels, which would shift glyphs by up
//! to half a pixel. The phase is deliberately not part of the cache key.
//!
//! Spec: CSS 2.2 §15.5 (font fallback), CSS Inline Layout 3 §5 (glyph
//! positioning), Aux Engine SPEC §13 (Tier A glyph atlas).

use std::collections::HashMap;
use std::sync::Arc;

use crate::RasterError;
use crate::cpu::{REFERENCE_FLATTEN_TOLERANCE, REFERENCE_SAMPLES_PER_AXIS};
use crate::geometry::exact_u32_to_f32;
use crate::path::{FillRule, LineSegment, Path};

/// Largest device size the atlas accepts, in pixels per em.
///
/// A 16384 px em is far past any layout this engine produces; the bound keeps the
/// 26.6 key exact and the mask allocation finite for corrupt or hostile input.
pub const MAX_PPEM: f32 = 16384.0;

/// Largest mask edge, in device pixels.
const MAX_MASK_EDGE: u32 = 4096;

/// Largest mask area, in device pixels.
const MAX_MASK_AREA: u64 = 1 << 23;

/// Identifies one face in the caller's font set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceId(pub u32);

/// Atlas cache key: face, device size in 26.6 fixed point, and font glyph id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    /// Face key in the caller's font set.
    pub face: FaceId,
    /// Device size in 26.6 fixed point (pixels per em times 64).
    pub ppem_26_6: i32,
    /// Font glyph id; `u32::MAX` (the missing sentinel) is never a key.
    pub glyph_id: u32,
}

impl GlyphKey {
    /// Validates and quantizes one key.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] for a non-finite or non-positive size,
    /// a size past [`MAX_PPEM`], or the missing-glyph sentinel.
    pub fn new(face: FaceId, size_px: f32, glyph_id: u32) -> Result<Self, RasterError> {
        if glyph_id == u32::MAX {
            return Err(RasterError::Validation(
                "glyph id u32::MAX is the missing-glyph sentinel, not a drawable glyph".into(),
            ));
        }
        if !size_px.is_finite() || size_px <= 0.0 {
            return Err(RasterError::Validation(format!(
                "glyph size must be finite and positive, got {size_px}"
            )));
        }
        if size_px > MAX_PPEM {
            return Err(RasterError::Validation(format!(
                "glyph size {size_px} px/em exceeds the atlas limit of {MAX_PPEM}"
            )));
        }
        let scaled = (size_px * 64.0).round();
        #[allow(clippy::cast_possible_truncation)] // bounded by MAX_PPEM * 64 above
        let ppem_26_6 = scaled as i32;
        Ok(Self {
            face,
            ppem_26_6,
            glyph_id,
        })
    }

    /// Device size in pixels per em.
    #[must_use]
    pub fn ppem(self) -> f32 {
        // `ppem_26_6` is bounded by `MAX_PPEM * 64 = 1_048_576 = 2^20`, well inside
        // the 24-bit range where every integer is exactly representable in `f32`.
        #[allow(clippy::cast_precision_loss)]
        let ppem = self.ppem_26_6 as f32 / 64.0;
        ppem
    }
}

/// One rasterized glyph: coverage bytes plus the integer offset of the mask's
/// top-left pixel from the glyph origin.
///
/// `coverage` holds `width * height` bytes in row-major order, top to bottom, each
/// being the fill fraction of that pixel in `0..=255`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlyphMask {
    /// Left edge of the mask in device pixels, relative to the glyph origin.
    pub left: i32,
    /// Top edge of the mask in device pixels, relative to the glyph origin.
    pub top: i32,
    /// Mask width in device pixels.
    pub width: u32,
    /// Mask height in device pixels.
    pub height: u32,
    /// `width * height` coverage bytes, row-major.
    pub coverage: Vec<u8>,
}

impl GlyphMask {
    /// A mask with no ink (a space, or a glyph the face draws nothing for).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            coverage: Vec::new(),
        }
    }

    /// Whether the mask carries no ink.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.coverage.is_empty()
    }

    /// Reads one coverage byte, or `0` outside the mask.
    #[must_use]
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        self.byte(x, y).unwrap_or(0)
    }

    /// Coverage in `0.0..=1.0` at a continuous mask-space point.
    ///
    /// Mask pixel `i` covers `[i, i + 1)` along an axis and holds its coverage at
    /// `i + 0.5`; the four nearest samples are blended bilinearly. Points outside
    /// the mask contribute zero, so the mask fades out at its own edge rather than
    /// wrapping.
    #[must_use]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        if self.is_empty() || !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        let column = x - 0.5;
        let row = y - 0.5;
        let column_floor = column.floor();
        let row_floor = row.floor();
        let frac_x = column - column_floor;
        let frac_y = row - row_floor;
        let Some(x0) = floor_to_i32(column_floor) else {
            return 0.0;
        };
        let Some(y0) = floor_to_i32(row_floor) else {
            return 0.0;
        };
        let top = lerp(self.tap(x0, y0), self.tap(x0.saturating_add(1), y0), frac_x);
        let bottom = lerp(
            self.tap(x0, y0.saturating_add(1)),
            self.tap(x0.saturating_add(1), y0.saturating_add(1)),
            frac_x,
        );
        lerp(top, bottom, frac_y)
    }

    fn byte(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let row = usize::try_from(y).ok()?;
        let column = usize::try_from(x).ok()?;
        let width = usize::try_from(self.width).ok()?;
        let index = row.checked_mul(width)?.checked_add(column)?;
        self.coverage.get(index).copied()
    }

    fn tap(&self, x: i32, y: i32) -> f32 {
        if x < 0 || y < 0 {
            return 0.0;
        }
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
            return 0.0;
        };
        f32::from(self.coverage_at(x, y)) / 255.0
    }
}

/// Narrows a floored `f32` to the mask's integer grid.
fn floor_to_i32(value: f32) -> Option<i32> {
    if !value.is_finite() || value.abs() > 16_777_216.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)] // bounded to exact integers above
    let narrowed = value as i32;
    Some(narrowed)
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + ((to - from) * t)
}

/// Supplies glyph outlines to an atlas in device pixels.
///
/// Implementors own the font stack. Coordinates are `y` down, relative to the
/// glyph origin on the alphabetic baseline, already scaled to [`GlyphKey::ppem`].
pub trait OutlineSource {
    /// Loads one glyph outline, or `None` when the face has no outline for the id.
    ///
    /// # Errors
    /// Returns a raster error rather than a distorted path when the font yields
    /// non-finite or otherwise unusable geometry.
    fn outline(&self, key: GlyphKey) -> Result<Option<Path>, RasterError>;
}

/// Cached glyph coverage masks.
#[derive(Debug, Clone, Default)]
pub struct GlyphAtlas {
    masks: HashMap<GlyphKey, Arc<GlyphMask>>,
    hits: usize,
    misses: usize,
}

impl GlyphAtlas {
    /// Creates an empty atlas.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached masks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.masks.len()
    }

    /// Whether no mask has been cached yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.masks.is_empty()
    }

    /// Cache hits since construction.
    #[must_use]
    pub fn hits(&self) -> usize {
        self.hits
    }

    /// Cache misses since construction.
    #[must_use]
    pub fn misses(&self) -> usize {
        self.misses
    }

    /// Returns the mask for `key`, rasterizing and caching it on first use.
    ///
    /// A cached mask is shared, never copied: every repeated glyph gets the same
    /// [`Arc`]. `None` means the source has no outline for that glyph; the atlas
    /// does not substitute a glyph and does not cache the negative answer.
    ///
    /// # Errors
    /// Returns the source's error, or a raster error when the outline is invalid.
    pub fn mask(
        &mut self,
        source: &dyn OutlineSource,
        key: GlyphKey,
    ) -> Result<Option<Arc<GlyphMask>>, RasterError> {
        if let Some(mask) = self.masks.get(&key) {
            self.hits = self.hits.saturating_add(1);
            return Ok(Some(Arc::clone(mask)));
        }
        self.misses = self.misses.saturating_add(1);
        let Some(outline) = source.outline(key)? else {
            return Ok(None);
        };
        let mask = Arc::new(rasterize_outline(&outline, FillRule::NonZero)?);
        self.masks.insert(key, Arc::clone(&mask));
        Ok(Some(mask))
    }

    /// Reads a cached mask without rasterizing.
    #[must_use]
    pub fn get(&self, key: GlyphKey) -> Option<&Arc<GlyphMask>> {
        self.masks.get(&key)
    }

    /// Returns the mask for `key` with optional synthetic bold/oblique styling.
    ///
    /// When `style` is [`SyntheticStyle::NONE`], this shares the regular cache
    /// entry directly via [`Self::mask`].
    ///
    /// # Errors
    /// Returns the source's error or a validation error for invalid geometry.
    pub fn mask_styled(
        &mut self,
        source: &dyn OutlineSource,
        key: GlyphKey,
        style: SyntheticStyle,
    ) -> Result<Option<Arc<GlyphMask>>, RasterError> {
        if style.is_none() {
            return self.mask(source, key);
        }
        let Some(outline) = source.outline(key)? else {
            return Ok(None);
        };
        let mask = rasterize_outline_styled(&outline, FillRule::NonZero, style)?;
        Ok(Some(Arc::new(mask)))
    }
}

/// Synthetic bold and oblique adjustments applied when a face lacks native style.
///
/// Spec: CSS Fonts 4 §5.2 and §6.2.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SyntheticStyle {
    /// Horizontal dilation offset in device pixels (`0.0` = none).
    pub bold_offset_px: f32,
    /// Horizontal slant tangent (`tan(angle)`, positive leans top rightward in `y`-down space).
    pub oblique_tan: f32,
}

impl SyntheticStyle {
    /// No synthetic transform.
    pub const NONE: Self = Self {
        bold_offset_px: 0.0,
        oblique_tan: 0.0,
    };

    /// Whether neither synthetic bold nor oblique is active.
    #[must_use]
    pub fn is_none(self) -> bool {
        self.bold_offset_px == 0.0 && self.oblique_tan == 0.0
    }
}

/// Subpixel channel ordering for optional LCD glyph rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubpixelOrder {
    /// Standard grayscale coverage (deterministic default).
    #[default]
    Grayscale,
    /// Horizontal RGB LCD stripe order.
    Rgb,
    /// Horizontal BGR LCD stripe order.
    Bgr,
}

/// Three-channel horizontal subpixel coverage mask for optional LCD text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LcdGlyphMask {
    /// Left edge offset in whole device pixels from glyph origin.
    pub left: i32,
    /// Top edge offset in whole device pixels from glyph origin.
    pub top: i32,
    /// Width in whole device pixels.
    pub width: u32,
    /// Height in whole device pixels.
    pub height: u32,
    /// `width * height` RGB coverage triples (`0..=255` per channel).
    pub coverage_rgb: Vec<[u8; 3]>,
}

/// Rasterizes `outline` with optional synthetic oblique shear and horizontal bold dilation.
///
/// # Errors
/// Returns [`RasterError::Validation`] for non-finite geometry or oversized masks.
pub fn rasterize_outline_styled(
    outline: &Path,
    fill_rule: FillRule,
    style: SyntheticStyle,
) -> Result<GlyphMask, RasterError> {
    if style.is_none() {
        return rasterize_outline(outline, fill_rule);
    }
    if !style.bold_offset_px.is_finite() || !style.oblique_tan.is_finite() {
        return Err(RasterError::Validation(
            "synthetic style parameters must be finite".into(),
        ));
    }
    let transformed = if style.oblique_tan == 0.0 {
        outline.clone()
    } else {
        transform_outline(outline, 1.0, -style.oblique_tan, 1.0)?
    };
    let mask = rasterize_outline(&transformed, fill_rule)?;
    if mask.is_empty() || style.bold_offset_px <= 0.0 {
        return Ok(mask);
    }
    Ok(dilate_mask_horizontal(&mask, style.bold_offset_px))
}

/// Rasterizes `outline` into a 3-channel LCD coverage mask with 3x horizontal
/// oversampling and a balanced `[1/3, 1/3, 1/3]` color-fringe reduction filter.
///
/// # Errors
/// Returns [`RasterError::Validation`] for non-finite geometry or oversized masks.
pub fn rasterize_outline_lcd(
    outline: &Path,
    fill_rule: FillRule,
    order: SubpixelOrder,
) -> Result<LcdGlyphMask, RasterError> {
    if matches!(order, SubpixelOrder::Grayscale) {
        let mask = rasterize_outline(outline, fill_rule)?;
        let coverage_rgb = mask.coverage.into_iter().map(|c| [c, c, c]).collect();
        return Ok(LcdGlyphMask {
            left: mask.left,
            top: mask.top,
            width: mask.width,
            height: mask.height,
            coverage_rgb,
        });
    }
    let wide = transform_outline(outline, 3.0, 0.0, 1.0)?;
    let hi = rasterize_outline(&wide, fill_rule)?;
    if hi.is_empty() {
        return Ok(LcdGlyphMask::default());
    }
    let left_px = hi.left.div_euclid(3);
    let pad_left = usize::try_from(hi.left.rem_euclid(3)).unwrap_or(0);
    let hi_w = usize::try_from(hi.width)
        .map_err(|_| RasterError::Validation("LCD mask width overflows usize".into()))?;
    let width_usize = (pad_left.saturating_add(hi_w))
        .div_ceil(3)
        .saturating_add(1);
    let height_usize = usize::try_from(hi.height)
        .map_err(|_| RasterError::Validation("LCD mask height overflows usize".into()))?;
    let width = u32::try_from(width_usize)
        .map_err(|_| RasterError::Validation("LCD mask width overflows u32".into()))?;
    let mut coverage_rgb = vec![[0u8; 3]; width_usize.saturating_mul(height_usize)];
    let sub_at = |row: usize, sx: isize| -> u32 {
        let shifted = sx - isize::try_from(pad_left).unwrap_or(0);
        if shifted < 0 {
            return 0;
        }
        let Ok(col) = usize::try_from(shifted) else {
            return 0;
        };
        if col >= hi_w {
            return 0;
        }
        hi.coverage
            .get(row.saturating_mul(hi_w).saturating_add(col))
            .map_or(0, |&v| u32::from(v))
    };
    for row in 0..height_usize {
        for x in 0..width_usize {
            let base = isize::try_from(x.saturating_mul(3)).unwrap_or(0);
            let mut ch = [0u8; 3];
            for (i, slot) in ch.iter_mut().enumerate() {
                let s = base + isize::try_from(i).unwrap_or(0);
                let filtered = (sub_at(row, s - 1) + sub_at(row, s) + sub_at(row, s + 1) + 1) / 3;
                *slot = u8::try_from(filtered.min(255)).unwrap_or(255);
            }
            let ordered = match order {
                SubpixelOrder::Bgr => [ch[2], ch[1], ch[0]],
                SubpixelOrder::Rgb | SubpixelOrder::Grayscale => ch,
            };
            if let Some(dst) = coverage_rgb.get_mut(row.saturating_mul(width_usize) + x) {
                *dst = ordered;
            }
        }
    }
    Ok(LcdGlyphMask {
        left: left_px,
        top: hi.top,
        width,
        height: hi.height,
        coverage_rgb,
    })
}

fn transform_outline(
    outline: &Path,
    scale_x: f32,
    shear_x: f32,
    scale_y: f32,
) -> Result<Path, RasterError> {
    let mut builder = Path::builder();
    for cmd in outline.commands() {
        match *cmd {
            crate::path::PathCommand::MoveTo(p) => {
                builder.move_to(p.x * scale_x + p.y * shear_x, p.y * scale_y)?;
            }
            crate::path::PathCommand::LineTo(p) => {
                builder.line_to(p.x * scale_x + p.y * shear_x, p.y * scale_y)?;
            }
            crate::path::PathCommand::QuadTo { control, end } => {
                builder.quad_to(
                    control.x * scale_x + control.y * shear_x,
                    control.y * scale_y,
                    end.x * scale_x + end.y * shear_x,
                    end.y * scale_y,
                )?;
            }
            crate::path::PathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                builder.cubic_to(
                    control1.x * scale_x + control1.y * shear_x,
                    control1.y * scale_y,
                    control2.x * scale_x + control2.y * shear_x,
                    control2.y * scale_y,
                    end.x * scale_x + end.y * shear_x,
                    end.y * scale_y,
                )?;
            }
            crate::path::PathCommand::Close => builder.close(),
        }
    }
    Ok(builder.finish())
}

fn dilate_mask_horizontal(mask: &GlyphMask, offset_px: f32) -> GlyphMask {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let extra = (offset_px.ceil() as u32).min(64);
    let new_w = mask.width.saturating_add(extra);
    let Ok(old_w_us) = usize::try_from(mask.width) else {
        return mask.clone();
    };
    let Ok(new_w_us) = usize::try_from(new_w) else {
        return mask.clone();
    };
    let Ok(h_us) = usize::try_from(mask.height) else {
        return mask.clone();
    };
    let mut out = vec![0u8; new_w_us.saturating_mul(h_us)];
    for row in 0..h_us {
        for x in 0..new_w_us {
            let mut max_cov = 0u8;
            let max_shift = usize::try_from(extra).unwrap_or(0);
            for dx in 0..=max_shift {
                if x >= dx && x - dx < old_w_us {
                    let src = mask.coverage_at(
                        u32::try_from(x - dx).unwrap_or(0),
                        u32::try_from(row).unwrap_or(0),
                    );
                    if src > max_cov {
                        max_cov = src;
                    }
                }
            }
            if let Some(dst) = out.get_mut(row.saturating_mul(new_w_us) + x) {
                *dst = max_cov;
            }
        }
    }
    GlyphMask {
        left: mask.left,
        top: mask.top,
        width: new_w,
        height: mask.height,
        coverage: out,
    }
}

/// Rasterizes one outline into a coverage mask anchored at the glyph origin.
///
/// Coverage uses the reference rasterizer's deterministic 8x8 sample grid, so a
/// mask is bit-identical across runs and platforms. An outline with no flattened
/// segments produces [`GlyphMask::empty`].
///
/// # Errors
/// Returns validation errors for non-finite geometry or a mask larger than the
/// defensive allocation limits.
pub fn rasterize_outline(outline: &Path, fill_rule: FillRule) -> Result<GlyphMask, RasterError> {
    let segments = outline.flatten(REFERENCE_FLATTEN_TOLERANCE)?;
    if segments.is_empty() {
        return Ok(GlyphMask::empty());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for segment in &segments {
        min_x = min_x.min(segment.from.x).min(segment.to.x);
        min_y = min_y.min(segment.from.y).min(segment.to.y);
        max_x = max_x.max(segment.from.x).max(segment.to.x);
        max_y = max_y.max(segment.from.y).max(segment.to.y);
    }
    if ![min_x, min_y, max_x, max_y]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(RasterError::Validation(
            "glyph outline bounds must be finite".into(),
        ));
    }
    // One pixel of slack covers the anti-aliased fringe of an edge that lands
    // exactly on an integer boundary.
    let left = min_x.floor() - 1.0;
    let top = min_y.floor() - 1.0;
    let right = max_x.ceil() + 1.0;
    let bottom = max_y.ceil() + 1.0;
    let width = mask_edge(right - left)?;
    let height = mask_edge(bottom - top)?;
    let area = u64::from(width) * u64::from(height);
    if area > MAX_MASK_AREA {
        return Err(RasterError::Validation(format!(
            "glyph mask area {area} exceeds the atlas limit of {MAX_MASK_AREA} pixels"
        )));
    }
    let pixel_count = usize::try_from(area)
        .map_err(|_| RasterError::Validation("glyph mask area does not fit usize".into()))?;
    let width_usize = usize::try_from(width)
        .map_err(|_| RasterError::Validation("glyph mask width does not fit usize".into()))?;
    let mut coverage = vec![0u8; pixel_count];
    rasterize_scanlines(
        &segments,
        fill_rule,
        left,
        top,
        width_usize,
        height,
        &mut coverage,
    )?;
    #[allow(clippy::cast_possible_truncation)] // bounded by MAX_MASK_EDGE above
    let left_px = left as i32;
    #[allow(clippy::cast_possible_truncation)]
    let top_px = top as i32;
    Ok(GlyphMask {
        left: left_px,
        top: top_px,
        width,
        height,
        coverage,
    })
}

/// Precomputed non-horizontal segment for exact 8x8 scanline evaluation.
#[derive(Clone, Copy)]
struct ScanEdge {
    y_min: f32,
    y_max: f32,
    x0: f32,
    y0: f32,
    slope_x: f32,
    winding: i32,
}

/// Evaluates the deterministic 8x8 sub-sample coverage grid via exact scanline
/// crossings, producing coverage masks equivalent to per-sample winding/parity
/// tests in `O(height * (edges + width))` instead of `O(height * width * 64 * edges)`.
fn rasterize_scanlines(
    segments: &[LineSegment],
    fill_rule: FillRule,
    left: f32,
    top: f32,
    width_usize: usize,
    height: u32,
    coverage: &mut [u8],
) -> Result<(), RasterError> {
    let mut edges = Vec::with_capacity(segments.len());
    for seg in segments {
        let dy = seg.to.y - seg.from.y;
        if dy == 0.0 {
            continue;
        }
        let (y_min, y_max, winding) = if dy > 0.0 {
            (seg.from.y, seg.to.y, 1)
        } else {
            (seg.to.y, seg.from.y, -1)
        };
        edges.push(ScanEdge {
            y_min,
            y_max,
            x0: seg.from.x,
            y0: seg.from.y,
            slope_x: (seg.to.x - seg.from.x) / dy,
            winding,
        });
    }
    let samples = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
    let sub_axis = usize::try_from(REFERENCE_SAMPLES_PER_AXIS)
        .map_err(|_| RasterError::Validation("sample axis does not fit usize".into()))?;
    let max_sub = width_usize
        .checked_mul(sub_axis)
        .ok_or_else(|| RasterError::Validation("glyph sub-sample width overflow".into()))?;
    let sub_scale = exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
    let mut row_edges: Vec<ScanEdge> = Vec::with_capacity(edges.len());
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(16);
    let mut row_counts = vec![0u32; width_usize];

    for row in 0..height {
        let y_base = top + exact_u32_to_f32(row);
        let y_next = y_base + 1.0;
        row_edges.clear();
        for edge in &edges {
            if edge.y_min < y_next && edge.y_max > y_base {
                row_edges.push(*edge);
            }
        }
        if row_edges.is_empty() {
            continue;
        }
        row_counts.fill(0);
        for sample_y in 0..REFERENCE_SAMPLES_PER_AXIS {
            let y = y_base + sample_offset(sample_y);
            crossings.clear();
            for edge in &row_edges {
                if edge.y_min <= y && y < edge.y_max {
                    let x_cross = edge.x0 + (y - edge.y0) * edge.slope_x;
                    crossings.push((x_cross, edge.winding));
                }
            }
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            accumulate_scanline(
                &crossings,
                fill_rule,
                left,
                sub_scale,
                sub_axis,
                max_sub,
                &mut row_counts,
            );
        }
        let row_offset = usize::try_from(row)
            .map_err(|_| RasterError::Validation("glyph mask row does not fit usize".into()))?
            .saturating_mul(width_usize);
        if let Some(dst_row) = coverage.get_mut(row_offset..row_offset.saturating_add(width_usize))
        {
            for (dst, &count) in dst_row.iter_mut().zip(row_counts.iter()) {
                if count != 0 {
                    *dst = coverage_byte(count, samples);
                }
            }
        }
    }
    Ok(())
}

/// Sweeps sorted crossings right-to-left (where `x -> +inf` has zero winding)
/// and adds covered sub-samples into `row_counts`.
fn accumulate_scanline(
    crossings: &[(f32, i32)],
    fill_rule: FillRule,
    left: f32,
    sub_scale: f32,
    sub_axis: usize,
    max_sub: usize,
    row_counts: &mut [u32],
) {
    let mut winding = 0_i32;
    let mut parity = false;
    let mut idx = crossings.len();
    while idx > 0 {
        idx -= 1;
        let (x_right, delta) = crossings[idx];
        winding = winding.saturating_add(delta);
        parity = !parity;
        let filled = match fill_rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => parity,
        };
        if !filled {
            continue;
        }
        let x_left = if idx > 0 {
            crossings[idx - 1].0
        } else {
            f32::NEG_INFINITY
        };
        let m_end = sub_index_strictly_below(x_right, left, sub_scale, max_sub);
        let m_start = if x_left.is_finite() {
            sub_index_strictly_below(x_left, left, sub_scale, max_sub)
        } else {
            0
        };
        if m_start < m_end {
            add_subpixel_span(row_counts, sub_axis, m_start, m_end);
        }
    }
}

/// Count of sub-sample indices `m in 0..max_sub` whose sample coordinate
/// `left + (m + 0.5) / sub_scale` is strictly less than `x_bound`.
fn sub_index_strictly_below(x_bound: f32, left: f32, sub_scale: f32, max_sub: usize) -> usize {
    let raw = (x_bound - left) * sub_scale - 0.5;
    if !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss)]
    let max_f = max_sub as f32;
    if raw >= max_f {
        return max_sub;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut m = (raw.ceil() as usize).min(max_sub);
    while m > 0 {
        let prev = m - 1;
        let Ok(prev_u32) = u32::try_from(prev) else {
            break;
        };
        let sample_x = left + (exact_u32_to_f32(prev_u32) + 0.5) / sub_scale;
        if sample_x >= x_bound {
            m = prev;
        } else {
            break;
        }
    }
    while m < max_sub {
        let Ok(cur_u32) = u32::try_from(m) else {
            break;
        };
        let sample_x = left + (exact_u32_to_f32(cur_u32) + 0.5) / sub_scale;
        if sample_x < x_bound {
            m += 1;
        } else {
            break;
        }
    }
    m
}

fn add_subpixel_span(row_counts: &mut [u32], sub_axis: usize, m_start: usize, m_end: usize) {
    let first_col = m_start / sub_axis;
    let last_col = (m_end - 1) / sub_axis;
    let Ok(full) = u32::try_from(sub_axis) else {
        return;
    };
    if first_col == last_col {
        if let Some(slot) = row_counts.get_mut(first_col)
            && let Ok(delta) = u32::try_from(m_end - m_start)
        {
            *slot = slot.saturating_add(delta);
        }
        return;
    }
    if let Some(slot) = row_counts.get_mut(first_col)
        && let Ok(head) = u32::try_from(sub_axis - (m_start % sub_axis))
    {
        *slot = slot.saturating_add(head);
    }
    if let Some(middle) = row_counts.get_mut((first_col + 1)..last_col) {
        for slot in middle {
            *slot = slot.saturating_add(full);
        }
    }
    let rem = m_end % sub_axis;
    let tail = if rem == 0 {
        full
    } else {
        u32::try_from(rem).unwrap_or(full)
    };
    if let Some(slot) = row_counts.get_mut(last_col) {
        *slot = slot.saturating_add(tail);
    }
}

/// Sub-sample offset `(index + 0.5) / 8` inside one pixel.
fn sample_offset(index: u32) -> f32 {
    (exact_u32_to_f32(index) + 0.5) / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS)
}

/// Rounds `covered / samples` to one coverage byte.
fn coverage_byte(covered: u32, samples: u32) -> u8 {
    let scaled = covered.saturating_mul(255).saturating_add(samples / 2) / samples;
    u8::try_from(scaled.min(255)).unwrap_or(255)
}

/// Converts a mask edge length to whole pixels after the defensive size limits.
fn mask_edge(value: f32) -> Result<u32, RasterError> {
    if !value.is_finite() || value <= 0.0 || value > 1.0e9 {
        return Err(RasterError::Validation(format!(
            "glyph mask edge {value} is not a usable length"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // `value` is finite, positive, and below the bound checked above.
    let edge = value.ceil() as u32;
    if edge == 0 || edge > MAX_MASK_EDGE {
        return Err(RasterError::Validation(format!(
            "glyph mask edge {edge} is outside the atlas limit of {MAX_MASK_EDGE} pixels"
        )));
    }
    Ok(edge)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{FaceId, GlyphAtlas, GlyphKey, GlyphMask, OutlineSource, rasterize_outline};
    use crate::RasterError;
    use crate::path::{FillRule, Path};

    type TestResult = Result<(), RasterError>;

    /// A square outline from `(2, 3)` to `(12, 9)` in device pixels.
    struct Square {
        present: bool,
    }

    impl Default for Square {
        fn default() -> Self {
            Self { present: true }
        }
    }

    impl Square {
        fn path() -> Result<Path, RasterError> {
            let mut builder = Path::builder();
            builder.move_to(2.0, 3.0)?;
            builder.line_to(12.0, 3.0)?;
            builder.line_to(12.0, 9.0)?;
            builder.line_to(2.0, 9.0)?;
            builder.close();
            Ok(builder.finish())
        }
    }

    impl OutlineSource for Square {
        fn outline(&self, _key: GlyphKey) -> Result<Option<Path>, RasterError> {
            if self.present {
                Ok(Some(Self::path()?))
            } else {
                Ok(None)
            }
        }
    }

    fn key(size: f32, glyph: u32) -> Result<GlyphKey, RasterError> {
        GlyphKey::new(FaceId(3), size, glyph)
    }

    #[test]
    fn repeated_glyph_reuses_one_atlas_entry() -> TestResult {
        let source = Square::default();
        let mut atlas = GlyphAtlas::new();
        let key = key(16.0, 42)?;
        let first = atlas.mask(&source, key)?.ok_or_else(|| {
            RasterError::Validation("expected a mask for a present outline".into())
        })?;
        let second = atlas.mask(&source, key)?.ok_or_else(|| {
            RasterError::Validation("expected the cached mask on the second lookup".into())
        })?;
        assert!(
            Arc::ptr_eq(&first, &second),
            "a repeated glyph must share one cached mask, not a copy"
        );
        assert_eq!(atlas.len(), 1, "one entry for one glyph");
        assert_eq!(atlas.hits(), 1);
        assert_eq!(atlas.misses(), 1);
        Ok(())
    }

    #[test]
    fn different_sizes_get_distinct_entries() -> TestResult {
        let source = Square::default();
        let mut atlas = GlyphAtlas::new();
        atlas.mask(&source, key(16.0, 7)?)?;
        atlas.mask(&source, key(17.0, 7)?)?;
        assert_eq!(atlas.len(), 2, "each used size is its own entry");
        // A size difference below 1/64 px quantizes to the same 26.6 key.
        let base = key(16.0, 7)?;
        let near = GlyphKey::new(FaceId(3), 16.0 + 0.001, 7)?;
        assert_eq!(base, near, "26.6 quantization folds sub-1/64 px sizes");
        Ok(())
    }

    #[test]
    fn coverage_is_nonzero_and_confined_to_the_mask() -> TestResult {
        let mask = rasterize_outline(&Square::path()?, FillRule::NonZero)?;
        assert!(!mask.is_empty());
        assert!(mask.coverage.contains(&255), "interior");
        assert!(mask.coverage.contains(&0), "outside ink");
        // The square spans x 2..12, y 3..9; with one pixel of slack the mask
        // covers x 1..13 and y 2..10, anchored at (1, 2).
        assert_eq!((mask.left, mask.top), (1, 2));
        assert_eq!(mask.width, 12);
        assert_eq!(mask.height, 8);
        assert!(mask.sample(7.0, 6.0) > 0.99, "deep interior is opaque");
        assert_eq!(mask.sample(-4.0, -4.0), 0.0);
        assert_eq!(mask.sample(40.0, 40.0), 0.0);
        Ok(())
    }

    #[test]
    fn empty_outline_produces_an_empty_mask() -> TestResult {
        let mask = rasterize_outline(&Path::default(), FillRule::NonZero)?;
        assert!(mask.is_empty());
        assert_eq!(mask.width, 0);
        assert_eq!(mask.height, 0);
        assert_eq!(mask.sample(0.0, 0.0), 0.0);
        Ok(())
    }

    #[test]
    fn source_without_an_outline_yields_no_mask() -> TestResult {
        let source = Square { present: false };
        let mut atlas = GlyphAtlas::new();
        assert!(atlas.mask(&source, key(16.0, 9)?)?.is_none());
        assert_eq!(atlas.len(), 0, "a negative answer is not cached");
        assert_eq!(atlas.misses(), 1);
        Ok(())
    }

    #[test]
    fn integral_mask_offsets_keep_the_placement_phase() -> TestResult {
        let mask = rasterize_outline(&Square::path()?, FillRule::NonZero)?;
        // `left`/`top` are whole pixels, so a placement adds a whole-pixel offset
        // and only the fractional pen phase reaches `sample`.
        assert_eq!((mask.left, mask.top), (1, 2));
        // Ink starts exactly at x = 2. Mask pixel 0 is empty and pixel 1 is full,
        // so a sample on their shared boundary interpolates: the phase is preserved
        // instead of snapping the glyph to a whole pixel.
        assert_eq!(mask.sample(0.5, 4.5), 0.0);
        assert_eq!(mask.sample(1.5, 4.5), 1.0);
        let boundary = mask.sample(1.0, 4.5);
        assert!(
            (boundary - 0.5).abs() <= 0.01,
            "half-pixel phase interpolates, got {boundary}"
        );
        Ok(())
    }

    #[test]
    fn invalid_keys_and_oversized_outlines_are_rejected() -> TestResult {
        assert!(GlyphKey::new(FaceId(0), 0.0, 1).is_err());
        assert!(GlyphKey::new(FaceId(0), -4.0, 1).is_err());
        assert!(GlyphKey::new(FaceId(0), f32::INFINITY, 1).is_err());
        assert!(GlyphKey::new(FaceId(0), 16.0, u32::MAX).is_err());
        assert!(GlyphKey::new(FaceId(0), 20_000.0, 1).is_err());

        let mut builder = Path::builder();
        builder.move_to(0.0, 0.0)?;
        builder.line_to(1.0e6, 0.0)?;
        builder.line_to(1.0e6, 1.0e6)?;
        builder.close();
        assert!(
            rasterize_outline(&builder.finish(), FillRule::NonZero).is_err(),
            "an outline past the mask limit must be a typed error"
        );
        Ok(())
    }

    #[test]
    fn lerp_and_empty_mask_are_safe_at_the_edges() {
        let mask = GlyphMask::empty();
        assert_eq!(mask.sample(0.5, 0.5), 0.0);
        assert_eq!(mask.coverage_at(0, 0), 0);
        let single = GlyphMask {
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            coverage: vec![255],
        };
        assert_eq!(single.sample(0.5, 0.5), 1.0);
        assert!(single.sample(0.0, 0.0) > 0.0);
        assert_eq!(single.sample(5.0, 5.0), 0.0);
    }

    #[test]
    fn synthetic_oblique_and_bold_modify_mask_geometry() -> TestResult {
        use super::{SyntheticStyle, rasterize_outline_styled};
        let mut builder = Path::builder();
        builder.move_to(4.0, -10.0)?;
        builder.line_to(8.0, -10.0)?;
        builder.line_to(8.0, 0.0)?;
        builder.line_to(4.0, 0.0)?;
        builder.close();
        let rect = builder.finish();
        let plain = rasterize_outline(&rect, FillRule::NonZero)?;
        let oblique = rasterize_outline_styled(
            &rect,
            FillRule::NonZero,
            SyntheticStyle {
                bold_offset_px: 0.0,
                oblique_tan: 0.25,
            },
        )?;
        // Top of the glyph (y = -10) shifts rightward by +2.5 px in y-down space.
        assert!(
            oblique.left + i32::try_from(oblique.width).unwrap_or(0)
                > plain.left + i32::try_from(plain.width).unwrap_or(0),
            "oblique must extend rightmost ink edge"
        );
        let bold = rasterize_outline_styled(
            &rect,
            FillRule::NonZero,
            SyntheticStyle {
                bold_offset_px: 2.0,
                oblique_tan: 0.0,
            },
        )?;
        assert_eq!(bold.width, plain.width + 2);
        let plain_ink: u32 = plain.coverage.iter().map(|&c| u32::from(c)).sum();
        let bold_ink: u32 = bold.coverage.iter().map(|&c| u32::from(c)).sum();
        assert!(bold_ink > plain_ink, "bold must add ink coverage");
        Ok(())
    }

    #[test]
    fn lcd_subpixel_orders_mirror_and_grayscale_matches_oracle() -> TestResult {
        use super::{SubpixelOrder, rasterize_outline_lcd};
        let path = Square::path()?;
        let oracle = rasterize_outline(&path, FillRule::NonZero)?;
        let gray = rasterize_outline_lcd(&path, FillRule::NonZero, SubpixelOrder::Grayscale)?;
        assert_eq!((gray.left, gray.top), (oracle.left, oracle.top));
        assert_eq!(
            gray.coverage_rgb,
            oracle
                .coverage
                .iter()
                .map(|&c| [c, c, c])
                .collect::<Vec<_>>()
        );
        let rgb = rasterize_outline_lcd(&path, FillRule::NonZero, SubpixelOrder::Rgb)?;
        let bgr = rasterize_outline_lcd(&path, FillRule::NonZero, SubpixelOrder::Bgr)?;
        assert_eq!(rgb.coverage_rgb.len(), bgr.coverage_rgb.len());
        assert!(
            rgb.coverage_rgb
                .iter()
                .any(|p| p[0] > 0 && p[1] > 0 && p[2] > 0)
        );
        for (p_rgb, p_bgr) in rgb.coverage_rgb.iter().zip(bgr.coverage_rgb.iter()) {
            assert_eq!(*p_bgr, [p_rgb[2], p_rgb[1], p_rgb[0]]);
        }
        Ok(())
    }

    #[test]
    fn scanline_rasterizer_matches_reference_grid_for_curves_and_holes() -> TestResult {
        use crate::cpu::{
            REFERENCE_FLATTEN_TOLERANCE, REFERENCE_SAMPLES_PER_AXIS, sample_is_filled,
        };
        use crate::geometry::exact_u32_to_f32;

        // Build a curved ring ('O'-like shape) with an outer CW contour and inner CCW hole.
        let mut builder = Path::builder();
        builder.move_to(10.0, 1.5)?;
        builder.cubic_to(16.0, 1.5, 19.5, 5.5, 19.5, 11.0)?;
        builder.cubic_to(19.5, 16.5, 16.0, 20.5, 10.0, 20.5)?;
        builder.cubic_to(4.0, 20.5, 0.5, 16.5, 0.5, 11.0)?;
        builder.cubic_to(0.5, 5.5, 4.0, 1.5, 10.0, 1.5)?;
        builder.close();
        builder.move_to(10.0, 5.25)?;
        builder.cubic_to(6.2, 5.25, 4.2, 7.5, 4.2, 11.0)?;
        builder.cubic_to(4.2, 14.5, 6.2, 16.75, 10.0, 16.75)?;
        builder.cubic_to(13.8, 16.75, 15.8, 14.5, 15.8, 11.0)?;
        builder.cubic_to(15.8, 7.5, 13.8, 5.25, 10.0, 5.25)?;
        builder.close();
        let path = builder.finish();
        let segments = path.flatten(REFERENCE_FLATTEN_TOLERANCE)?;

        for fill_rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let mask = rasterize_outline(&path, fill_rule)?;
            let samples = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
            let top_f32 = f32::from(i16::try_from(mask.top).unwrap_or(0));
            let left_f32 = f32::from(i16::try_from(mask.left).unwrap_or(0));
            for row in 0..mask.height {
                let y_base = top_f32 + exact_u32_to_f32(row);
                for col in 0..mask.width {
                    let x_base = left_f32 + exact_u32_to_f32(col);
                    let mut covered = 0u32;
                    for sy in 0..REFERENCE_SAMPLES_PER_AXIS {
                        let y = y_base + super::sample_offset(sy);
                        for sx in 0..REFERENCE_SAMPLES_PER_AXIS {
                            let x = x_base + super::sample_offset(sx);
                            if sample_is_filled(x, y, &segments, fill_rule) {
                                covered += 1;
                            }
                        }
                    }
                    let expected = super::coverage_byte(covered, samples);
                    let got = mask.coverage_at(col, row);
                    assert_eq!(
                        got, expected,
                        "mismatch at ({col}, {row}) for {fill_rule:?}: got {got}, expected {expected}"
                    );
                }
            }
        }
        Ok(())
    }
}
