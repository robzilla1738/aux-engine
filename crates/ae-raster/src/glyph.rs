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
use crate::cpu::{REFERENCE_FLATTEN_TOLERANCE, REFERENCE_SAMPLES_PER_AXIS, sample_is_filled};
use crate::geometry::exact_u32_to_f32;
use crate::path::{FillRule, Path};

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
    let samples = REFERENCE_SAMPLES_PER_AXIS * REFERENCE_SAMPLES_PER_AXIS;
    for row in 0..height {
        let row_offset = usize::try_from(row)
            .map_err(|_| RasterError::Validation("glyph mask row does not fit usize".into()))?
            .saturating_mul(width_usize);
        let y_base = top + exact_u32_to_f32(row);
        for column in 0..width {
            let column_usize = usize::try_from(column).map_err(|_| {
                RasterError::Validation("glyph mask column does not fit usize".into())
            })?;
            let x_base = left + exact_u32_to_f32(column);
            let mut covered = 0u32;
            for sample_y in 0..REFERENCE_SAMPLES_PER_AXIS {
                let y = y_base + sample_offset(sample_y);
                for sample_x in 0..REFERENCE_SAMPLES_PER_AXIS {
                    let x = x_base + sample_offset(sample_x);
                    if sample_is_filled(x, y, &segments, fill_rule) {
                        covered = covered.saturating_add(1);
                    }
                }
            }
            let index = row_offset.saturating_add(column_usize);
            if let Some(slot) = coverage.get_mut(index) {
                *slot = coverage_byte(covered, samples);
            }
        }
    }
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
}
