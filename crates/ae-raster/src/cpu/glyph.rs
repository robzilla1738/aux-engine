use super::SrgbBlender;
use super::layer::LayerSurface;
use crate::RasterError;
use crate::color::LinearColor;
use crate::color::PremulLinearColor;
use crate::geometry::Rect;
use crate::geometry::exact_u32_to_f32;
use crate::scene::GlyphPlacement;
/// Origin and width of the coverage buffer that holds one glyph run.
struct CoverageSpan {
    column: u32,
    row: u32,
    width: u32,
}

/// One glyph mask placed on the device grid, clipped to the framebuffer.
pub(super) struct PlacedGlyph<'a> {
    mask: &'a crate::glyph::GlyphMask,
    origin_x: f32,
    origin_y: f32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// Composites one placed glyph run over the framebuffer.
///
/// Masks in one run share a uniform color (group opacity is already baked into
/// that color by the painter). Their coverages are source-over combined first,
/// then the color blends once. Blending each glyph on its own would source-over
/// the group opacity at every overlap.
///
/// Each mask is sampled bilinearly at the destination pixel centers, so a
/// fractional pen position keeps its subpixel phase instead of snapping to a whole
/// pixel (see [`crate::glyph`]).
///
/// Spec: Compositing and Blending Level 1 §5.1 (`source-over`); CSS Color 3 §3.2
/// (opacity applies to the element as one group).
pub(super) fn rasterize_glyph_run(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    glyphs: &[GlyphPlacement],
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    let mut placed = Vec::new();
    for glyph in glyphs {
        if let Some(span) = place_glyph(glyph, clip, width, height)? {
            placed.push(span);
        }
    }
    let Some((x0, y0, x1, y1)) = union_span(&placed) else {
        return Ok(());
    };
    let Some((cx0, cy0, cx1, cy1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return Ok(());
    };
    let premultiplied = PremulLinearColor::from_straight(color);
    // A zero-alpha run cannot change a pixel. Non-finite origins were already rejected.
    if premultiplied.a <= 0.0 {
        return Ok(());
    }
    let span_w = x1 - x0;
    let span_h = y1 - y0;
    let len = usize::try_from(span_w)
        .ok()
        .and_then(|w| usize::try_from(span_h).ok()?.checked_mul(w))
        .ok_or_else(|| RasterError::Validation("glyph coverage buffer overflows usize".into()))?;
    let mut coverage = vec![0.0_f32; len];
    let span = CoverageSpan {
        column: x0,
        row: y0,
        width: span_w,
    };
    for glyph in &placed {
        accumulate_glyph_coverage(&mut coverage, &span, glyph, clip)?;
    }
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            let sample = coverage_at(&coverage, x - x0, y - y0, span_w)?;
            if sample == 0.0 {
                continue;
            }
            framebuffer.blend_pixel_with(x, y, premultiplied.scaled_coverage(sample), blender);
        }
    }
    Ok(())
}

/// Resolves one glyph onto the pixels it can touch.
///
/// Empty masks are skipped. A non-finite pen is rejected before any pixel is written.
pub(super) fn place_glyph(
    glyph: &GlyphPlacement,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Result<Option<PlacedGlyph<'_>>, RasterError> {
    let mask = glyph.mask.as_ref();
    if mask.is_empty() {
        return Ok(None);
    }
    let origin_x = glyph.x + mask_offset(mask.left);
    let origin_y = glyph.y + mask_offset(mask.top);
    if !origin_x.is_finite() || !origin_y.is_finite() {
        return Err(RasterError::Validation(
            "glyph placement resolves to a non-finite origin".into(),
        ));
    }
    let mut bounds = Rect {
        x0: origin_x - 1.0,
        y0: origin_y - 1.0,
        x1: origin_x + exact_u32_to_f32(mask.width) + 1.0,
        y1: origin_y + exact_u32_to_f32(mask.height) + 1.0,
    };
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(None);
        };
        bounds = intersection;
    }
    let Some((x0, y0, x1, y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(None);
    };
    Ok(Some(PlacedGlyph {
        mask,
        origin_x,
        origin_y,
        x0,
        y0,
        x1,
        y1,
    }))
}

/// Pixel span covering every placed glyph. `None` when nothing was placed.
pub(super) fn union_span(placed: &[PlacedGlyph<'_>]) -> Option<(u32, u32, u32, u32)> {
    let first = placed.first()?;
    let mut x0 = first.x0;
    let mut y0 = first.y0;
    let mut x1 = first.x1;
    let mut y1 = first.y1;
    for glyph in placed.iter().skip(1) {
        x0 = x0.min(glyph.x0);
        y0 = y0.min(glyph.y0);
        x1 = x1.max(glyph.x1);
        y1 = y1.max(glyph.y1);
    }
    Some((x0, y0, x1, y1))
}

/// Source-over one glyph's mask into the run's coverage buffer.
///
/// `acc = acc + c * (1 - acc)`. Identical ink is commutative, so glyph order does
/// not change the combined coverage of one uniform color.
fn accumulate_glyph_coverage(
    coverage: &mut [f32],
    span: &CoverageSpan,
    glyph: &PlacedGlyph<'_>,
    clip: Option<Rect>,
) -> Result<(), RasterError> {
    for y in glyph.y0..glyph.y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        if clip.is_some_and(|clip| center_y < clip.y0 || center_y >= clip.y1) {
            continue;
        }
        for x in glyph.x0..glyph.x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            if clip.is_some_and(|clip| center_x < clip.x0 || center_x >= clip.x1) {
                continue;
            }
            let sample = glyph
                .mask
                .sample(center_x - glyph.origin_x, center_y - glyph.origin_y);
            if sample == 0.0 {
                continue;
            }
            let slot = coverage_slot(coverage, x - span.column, y - span.row, span.width)?;
            *slot += sample * (1.0 - *slot);
        }
    }
    Ok(())
}

/// Coverage stored for one pixel of the run's union span.
fn coverage_at(
    coverage: &[f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get(index).copied().ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

/// Mutable coverage for one pixel of the run's union span.
fn coverage_slot(
    coverage: &mut [f32],
    local_x: u32,
    local_y: u32,
    span_w: u32,
) -> Result<&mut f32, RasterError> {
    let index = coverage_index(local_x, local_y, span_w)?;
    coverage.get_mut(index).ok_or_else(|| {
        RasterError::Validation("glyph coverage index outside the run buffer".into())
    })
}

fn coverage_index(local_x: u32, local_y: u32, span_w: u32) -> Result<usize, RasterError> {
    let x = usize::try_from(local_x)
        .map_err(|_| RasterError::Validation("glyph coverage x does not fit usize".into()))?;
    let y = usize::try_from(local_y)
        .map_err(|_| RasterError::Validation("glyph coverage y does not fit usize".into()))?;
    let width = usize::try_from(span_w)
        .map_err(|_| RasterError::Validation("glyph coverage width does not fit usize".into()))?;
    y.checked_mul(width)
        .and_then(|row| row.checked_add(x))
        .ok_or_else(|| RasterError::Validation("glyph coverage index overflows usize".into()))
}

/// Converts a mask offset to binary32. Mask edges are bounded by the atlas, so the
/// integer is exactly representable.
#[inline]
fn mask_offset(value: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // bounded by the glyph atlas edge limit
    let converted = value as f32;
    converted
}
