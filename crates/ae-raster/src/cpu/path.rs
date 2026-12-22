use super::REFERENCE_SAMPLES_PER_AXIS;
use super::SrgbBlender;
use super::layer::LayerSurface;
use super::layer::PixelBounds;
use crate::RasterError;
use crate::color::LinearColor;
use crate::color::PremulLinearColor;
use crate::geometry::Rect;
use crate::geometry::exact_u32_to_f32;
use crate::path::FillRule;
use crate::path::LineSegment;
pub(super) fn draw_solid_rect(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) {
    if rect.is_empty() || color.a <= 0.0 {
        return;
    }
    // A solid box is a browser background/border rectangle: snap it to the
    // device pixel grid so its edges are hard instead of blended (see
    // [`Rect::pixel_snap`]). Clips stay analytic, so `effective` still carries
    // fractional edges when a fractional clip cuts the box.
    let rect = rect.pixel_snap();
    let effective = if let Some(clip) = clip {
        let Some(intersection) = rect.intersection(clip) else {
            return;
        };
        intersection
    } else {
        rect
    };
    let Some((x0, y0, x1, y1)) = effective.pixel_bounds(width, height) else {
        return;
    };
    let Some((x0, y0, x1, y1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return;
    };
    let premul = PremulLinearColor::from_straight(color);
    let opaque_clamped = (color.a >= 1.0).then_some(PremulLinearColor {
        r: premul.r.clamp(0.0, 1.0),
        g: premul.g.clamp(0.0, 1.0),
        b: premul.b.clamp(0.0, 1.0),
        a: 1.0,
    });
    let fb_w = framebuffer.width as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x0 = (effective.x0.ceil().max(0.0) as u32).clamp(x0, x1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let inner_x1 = (effective.x1.floor().max(0.0) as u32).clamp(inner_x0, x1);
    for y in y0..y1 {
        let center_y = exact_u32_to_f32(y) + 0.5;
        let oy = axis_coverage(effective.y0, effective.y1, center_y);
        if oy <= 0.0 {
            continue;
        }
        let row_start = ((y - framebuffer.oy) as usize) * fb_w;
        let dst_row = &mut framebuffer.pixels[row_start..row_start + fb_w];
        let full_y = (oy - 1.0).abs() == 0.0;
        if full_y && inner_x0 < inner_x1 {
            for x in x0..inner_x0 {
                let cov = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
            let lx0 = (inner_x0 - framebuffer.ox) as usize;
            let lx1 = (inner_x1 - framebuffer.ox) as usize;
            if let Some(fill) = opaque_clamped {
                dst_row[lx0..lx1].fill(fill);
            } else {
                for dst in &mut dst_row[lx0..lx1] {
                    *dst = blender.blend(premul, *dst);
                }
            }
            for x in inner_x1..x1 {
                let cov = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
        } else {
            for x in x0..x1 {
                let ox = axis_coverage(effective.x0, effective.x1, exact_u32_to_f32(x) + 0.5);
                let cov = ox * oy;
                if cov > 0.0 {
                    let lx = (x - framebuffer.ox) as usize;
                    dst_row[lx] = blender.blend(premul.scaled_coverage(cov), dst_row[lx]);
                }
            }
        }
    }
}

/// Draws one axis-aligned solid or gradient box.
///
/// The box snaps to the device pixel grid first ([`Rect::pixel_snap`]), so the
/// coverage test below only ever returns `0.0` or `1.0` for the box edges and a
/// flat box paints hard-edged pixels exactly like a browser background. Clips
/// stay analytic so a fractional overflow clip keeps its sub-pixel edge.
pub(super) fn rasterize_rect(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    rect: Rect,
    clip: Option<Rect>,
    color_at: impl Fn(f32, f32) -> LinearColor,
) {
    if rect.is_empty() {
        return;
    }
    let snapped = rect.pixel_snap();
    let effective = if let Some(clip) = clip {
        let Some(intersection) = snapped.intersection(clip) else {
            return;
        };
        intersection
    } else {
        snapped
    };
    let Some((x0, y0, x1, y1)) = effective.pixel_bounds(width, height) else {
        return;
    };
    let Some((x0, y0, x1, y1)) = framebuffer.clamp_region(x0, y0, x1, y1) else {
        return;
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let center_x = exact_u32_to_f32(x) + 0.5;
            let center_y = exact_u32_to_f32(y) + 0.5;
            let coverage = rect_coverage(effective, center_x, center_y);
            if coverage == 0.0 {
                continue;
            }
            let color = PremulLinearColor::from_straight(color_at(center_x, center_y))
                .scaled_coverage(coverage);
            framebuffer.blend_pixel(x, y, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_path(
    framebuffer: &mut LayerSurface,
    width: u32,
    height: u32,
    segments: &[LineSegment],
    fill_rule: FillRule,
    color: LinearColor,
    clip: Option<Rect>,
    blender: &mut SrgbBlender,
) -> Result<(), RasterError> {
    let region = framebuffer.bounds();
    if region.is_none() {
        return Ok(());
    }
    let premul = PremulLinearColor::from_straight(color);
    visit_path_coverage(
        segments,
        fill_rule,
        clip,
        width,
        height,
        region,
        |x, y, coverage| {
            framebuffer.blend_pixel_with(x, y, premul.scaled_coverage(coverage), blender);
            Ok(())
        },
    )
}

pub(super) fn visit_path_coverage(
    segments: &[LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: Option<PixelBounds>,
    mut on_pixel: impl FnMut(u32, u32, f32) -> Result<(), RasterError>,
) -> Result<(), RasterError> {
    if segments.is_empty() {
        return Ok(());
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for segment in segments {
        min_x = min_x.min(segment.from.x).min(segment.to.x);
        min_y = min_y.min(segment.from.y).min(segment.to.y);
        max_x = max_x.max(segment.from.x).max(segment.to.x);
        max_y = max_y.max(segment.from.y).max(segment.to.y);
    }
    let mut bounds = Rect {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    };
    if let Some(clip) = clip {
        let Some(intersection) = bounds.intersection(clip) else {
            return Ok(());
        };
        bounds = intersection;
    }
    let Some((mut x0, mut y0, mut x1, mut y1)) = bounds.pixel_bounds(width, height) else {
        return Ok(());
    };
    if let Some(region) = region {
        let Some(clamped) = region.intersection(PixelBounds { x0, y0, x1, y1 }) else {
            return Ok(());
        };
        x0 = clamped.x0;
        y0 = clamped.y0;
        x1 = clamped.x1;
        y1 = clamped.y1;
    }

    // Per-scanline active edge filtering + exact scanline-gap interior fill:
    // On each sub-scanline `py`, every segment crossing `x_cross` and any clip
    // edge marks a tiny `[floor(e - eps)..=floor(e + eps)]` boundary interval
    // evaluated per subpixel via `sample_is_filled_refs`. Every strictly
    // interior gap between boundary intervals has constant winding and clip
    // state across all 8 subpixels per pixel, so one midpoint evaluation fills
    // the entire span bit-identically to evaluating every subpixel.
    let samples = usize::try_from(REFERENCE_SAMPLES_PER_AXIS)
        .unwrap_or(1)
        .max(1);
    let mut active: Vec<Vec<&LineSegment>> = vec![Vec::new(); samples];
    let sample_count = REFERENCE_SAMPLES_PER_AXIS.saturating_mul(REFERENCE_SAMPLES_PER_AXIS);
    let row_len = usize::try_from(x1.saturating_sub(x0)).unwrap_or(0);
    if row_len == 0 {
        return Ok(());
    }
    let mut row_cov = vec![0_u32; row_len];
    let mut special: Vec<(u32, u32)> = Vec::new();
    let inv_samples = 1.0 / exact_u32_to_f32(REFERENCE_SAMPLES_PER_AXIS);
    let inv_sample_count = 1.0 / exact_u32_to_f32(sample_count);

    for y in y0..y1 {
        row_cov.fill(0);
        for (sample_y, bucket) in active.iter_mut().enumerate() {
            let sample_y_u32 = u32::try_from(sample_y).unwrap_or(0);
            let py = exact_u32_to_f32(y) + (exact_u32_to_f32(sample_y_u32) + 0.5) * inv_samples;
            bucket.clear();
            if clip.is_some_and(|c| py < c.y0 || py >= c.y1) {
                continue;
            }
            for segment in segments {
                let crosses = match fill_rule {
                    FillRule::NonZero => {
                        let (edge_y0, edge_y1) = (segment.from.y, segment.to.y);
                        (edge_y0 <= py && edge_y1 > py) || (edge_y1 <= py && edge_y0 > py)
                    }
                    FillRule::EvenOdd => (segment.from.y <= py) != (segment.to.y <= py),
                };
                if crosses {
                    bucket.push(segment);
                }
            }
            if !bucket.is_empty() {
                accumulate_subscanline(
                    py,
                    x0,
                    x1,
                    inv_samples,
                    bucket,
                    fill_rule,
                    clip,
                    &mut special,
                    &mut row_cov,
                );
            }
        }
        for (col, &covered) in row_cov.iter().enumerate() {
            if covered == 0 {
                continue;
            }
            let coverage = exact_u32_to_f32(covered) * inv_sample_count;
            let x = x0 + u32::try_from(col).unwrap_or(0);
            on_pixel(x, y, coverage)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn accumulate_subscanline(
    py: f32,
    x0: u32,
    x1: u32,
    inv_samples: f32,
    bucket: &[&LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    special: &mut Vec<(u32, u32)>,
    row_cov: &mut [u32],
) {
    special.clear();
    let x0_f = exact_u32_to_f32(x0);
    let x1_f = exact_u32_to_f32(x1);
    let push_event = |e: f32, out: &mut Vec<(u32, u32)>| {
        if !e.is_finite() {
            return;
        }
        let lo_f = (e - 1e-3).floor();
        let hi_f = (e + 1e-3).floor();
        if hi_f < x0_f || lo_f >= x1_f {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lo = if lo_f <= x0_f {
            x0
        } else {
            (lo_f as u32).clamp(x0, x1)
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let hi = if hi_f + 1.0 >= x1_f {
            x1
        } else {
            ((hi_f as u32).saturating_add(1)).clamp(lo, x1)
        };
        if lo < hi {
            out.push((lo, hi));
        }
    };
    for segment in bucket {
        let dy = segment.to.y - segment.from.y;
        if dy != 0.0 {
            let x_cross =
                segment.from.x + ((py - segment.from.y) * (segment.to.x - segment.from.x)) / dy;
            push_event(x_cross, special);
        }
    }
    if let Some(c) = clip {
        push_event(c.x0, special);
        push_event(c.x1, special);
    }
    special.sort_unstable_by_key(|&(lo, _)| lo);

    let mut cursor = x0;
    let mut idx = 0usize;
    while idx < special.len() {
        let (lo, mut hi) = special[idx];
        idx += 1;
        while idx < special.len() && special[idx].0 <= hi {
            hi = hi.max(special[idx].1);
            idx += 1;
        }
        if cursor < lo {
            let mid_x = exact_u32_to_f32(cursor) + 0.5;
            let in_clip = clip.is_none_or(|c| mid_x >= c.x0 && mid_x < c.x1);
            if in_clip && sample_is_filled_refs(mid_x, py, bucket, fill_rule) {
                let start = (cursor - x0) as usize;
                let end = (lo - x0) as usize;
                for cov in &mut row_cov[start..end] {
                    *cov += REFERENCE_SAMPLES_PER_AXIS;
                }
            }
        }
        let sp_lo = lo.max(cursor);
        for x in sp_lo..hi {
            let mut hits = 0_u32;
            for sample_x in 0..REFERENCE_SAMPLES_PER_AXIS {
                let px = exact_u32_to_f32(x) + (exact_u32_to_f32(sample_x) + 0.5) * inv_samples;
                let in_clip = clip.is_none_or(|c| px >= c.x0 && px < c.x1);
                if in_clip && sample_is_filled_refs(px, py, bucket, fill_rule) {
                    hits += 1;
                }
            }
            row_cov[(x - x0) as usize] += hits;
        }
        cursor = hi.max(cursor);
    }
    if cursor < x1 {
        let mid_x = exact_u32_to_f32(cursor) + 0.5;
        let in_clip = clip.is_none_or(|c| mid_x >= c.x0 && mid_x < c.x1);
        if in_clip && sample_is_filled_refs(mid_x, py, bucket, fill_rule) {
            let start = (cursor - x0) as usize;
            for cov in &mut row_cov[start..] {
                *cov += REFERENCE_SAMPLES_PER_AXIS;
            }
        }
    }
}
/// Conservative pixel footprint overlap for an axis-aligned rectangle.
///
/// `center_x`/`center_y` are the center coordinates of a unit square pixel.
/// This is the analytic area test: box edges are snapped to whole pixels before
/// it runs ([`Rect::pixel_snap`]), so it returns `1.0` or `0.0` for them, while
/// a fractional clip edge or a transformed rectangle still gets real coverage.
#[must_use]
pub fn rect_coverage(rect: Rect, center_x: f32, center_y: f32) -> f32 {
    let overlap_x = axis_coverage(rect.x0, rect.x1, center_x);
    let overlap_y = axis_coverage(rect.y0, rect.y1, center_y);
    overlap_x * overlap_y
}

pub(super) fn axis_coverage(edge0: f32, edge1: f32, center: f32) -> f32 {
    let lo = center - 0.5;
    let hi = center + 0.5;
    (edge1.min(hi) - edge0.max(lo)).clamp(0.0, 1.0)
}
/// Returns whether one point is inside the flattened path under `fill_rule`.
///
/// This exact crossing/winding evaluation is mirrored by the Tier B GPU shader.
#[must_use]
pub fn sample_is_filled(x: f32, y: f32, segments: &[LineSegment], fill_rule: FillRule) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter()),
    }
}

/// [`sample_is_filled`] over references, so a filtered scanline bucket needs no
/// copy.
pub(super) fn sample_is_filled_refs(
    x: f32,
    y: f32,
    segments: &[&LineSegment],
    fill_rule: FillRule,
) -> bool {
    match fill_rule {
        FillRule::NonZero => winding_number(x, y, segments.iter().copied()) != 0,
        FillRule::EvenOdd => crossing_parity(x, y, segments.iter().copied()),
    }
}

fn winding_number<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> i32 {
    let mut winding = 0_i32;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        let is_left = ((x1 - x0) * (y - y0)) - ((x - x0) * (y1 - y0));
        if y0 <= y {
            if y1 > y && is_left > 0.0 {
                winding += 1;
            }
        } else if y1 <= y && is_left < 0.0 {
            winding -= 1;
        }
    }
    winding
}

fn crossing_parity<'a>(x: f32, y: f32, segments: impl Iterator<Item = &'a LineSegment>) -> bool {
    let mut inside = false;
    for segment in segments {
        let x0 = segment.from.x;
        let y0 = segment.from.y;
        let x1 = segment.to.x;
        let y1 = segment.to.y;
        if (y0 <= y) != (y1 <= y) {
            let x_intersection = x0 + (((y - y0) * (x1 - x0)) / (y1 - y0));
            if x_intersection > x {
                inside = !inside;
            }
        }
    }
    inside
}
