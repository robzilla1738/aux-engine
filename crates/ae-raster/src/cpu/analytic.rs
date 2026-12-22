//! Exact signed-area trapezoidal analytic path coverage.
//!
//! Replaces 8×8 (64-sample) supersampling in the fast CPU rasterizer with an
//! exact Green's theorem scanline edge integrator over flattened line segments.
//! Each edge is clipped once per pixel row and split across crossed pixel
//! columns, accumulating exact signed trapezoid area inside each pixel and
//! carrying signed vertical height to pixels to the right.
//!
//! Spec: SVG 2 §9.4.3 (non-zero and even-odd fill rules).

use super::layer::PixelBounds;
use super::simd::{SimdBackend, integrate_coverage_row};
use crate::RasterError;
use crate::geometry::{Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment};

/// Reusable per-worker scratch buffers sized to one tile row width.
#[derive(Debug, Default)]
pub(super) struct AnalyticScratch {
    cover: Vec<f32>,
    area: Vec<f32>,
    row_cov: Vec<f32>,
    row_buckets: Vec<Vec<usize>>,
}

impl AnalyticScratch {
    fn prepare(&mut self, width: usize, height: usize) {
        let cover_len = width.saturating_add(1);
        if self.cover.len() < cover_len {
            self.cover.resize(cover_len, 0.0);
        }
        if self.area.len() < width {
            self.area.resize(width, 0.0);
        }
        if self.row_cov.len() < width {
            self.row_cov.resize(width, 0.0);
        }
        if self.row_buckets.len() < height {
            self.row_buckets.resize_with(height, Vec::new);
        }
        for bucket in &mut self.row_buckets[..height] {
            bucket.clear();
        }
    }
}

/// Computes exact analytic coverage row-by-row over the intersection of the
/// path bounds, optional `clip`, canvas dimensions, and `region`.
///
/// Each invocation of `on_row(y, x0, coverages)` delivers a slice of length
/// `x1 - x0` with coverage values in `[0.0, 1.0]`.
#[allow(clippy::too_many_arguments)]
pub(super) fn visit_analytic_rows(
    segments: &[LineSegment],
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: Option<PixelBounds>,
    backend: SimdBackend,
    scratch: &mut AnalyticScratch,
    mut on_row: impl FnMut(u32, u32, &[f32]) -> Result<(), RasterError>,
) -> Result<(), RasterError> {
    if segments.is_empty() {
        return Ok(());
    }
    let Some(bounds) = segments_bounds(segments, clip, width, height, region) else {
        return Ok(());
    };
    let row_w = (bounds.x1 - bounds.x0) as usize;
    let row_h = (bounds.y1 - bounds.y0) as usize;
    if row_w == 0 || row_h == 0 {
        return Ok(());
    }
    scratch.prepare(row_w, row_h);

    let y0_f = exact_u32_to_f32(bounds.y0);
    let y1_f = exact_u32_to_f32(bounds.y1);
    let clip_y0 = clip.map_or(y0_f, |c| c.y0.max(y0_f));
    let clip_y1 = clip.map_or(y1_f, |c| c.y1.min(y1_f));
    if clip_y1 <= clip_y0 {
        return Ok(());
    }
    let clip_left = clip.map(|c| c.x0);
    let clip_right = clip.map(|c| c.x1);

    // Bin each non-horizontal segment into the pixel rows it vertically overlaps.
    for (seg_idx, seg) in segments.iter().enumerate() {
        let sy0 = seg.from.y.min(seg.to.y);
        let sy1 = seg.from.y.max(seg.to.y);
        if sy1 <= sy0 || sy1 <= clip_y0 || sy0 >= clip_y1 {
            continue;
        }
        let oy0 = sy0.max(clip_y0);
        let oy1 = sy1.min(clip_y1);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let r0 =
            ((oy0.floor().max(y0_f) as u32).clamp(bounds.y0, bounds.y1 - 1) - bounds.y0) as usize;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let r1 =
            (((oy1.ceil().min(y1_f) as u32).clamp(bounds.y0 + 1, bounds.y1)) - bounds.y0) as usize;
        for bucket in &mut scratch.row_buckets[r0..r1] {
            bucket.push(seg_idx);
        }
    }

    let x0_f = exact_u32_to_f32(bounds.x0);
    let x1_f = exact_u32_to_f32(bounds.x1);
    for local_y in 0..row_h {
        let bucket = &scratch.row_buckets[local_y];
        if bucket.is_empty() {
            continue;
        }
        let y = bounds.y0 + u32::try_from(local_y).unwrap_or(0);
        let row_y0 = exact_u32_to_f32(y).max(clip_y0);
        let row_y1 = exact_u32_to_f32(y + 1).min(clip_y1);
        if row_y1 <= row_y0 {
            continue;
        }
        let cover = &mut scratch.cover[..=row_w];
        let area = &mut scratch.area[..row_w];
        cover.fill(0.0);
        area.fill(0.0);

        for &seg_idx in bucket {
            let seg = segments[seg_idx];
            accumulate_segment_on_row(
                seg, row_y0, row_y1, x0_f, x1_f, clip_left, clip_right, bounds.x0, row_w, cover,
                area,
            );
        }

        let row_cov = &mut scratch.row_cov[..row_w];
        integrate_coverage_row(&cover[..row_w], area, row_cov, fill_rule, backend);
        if row_cov.iter().any(|&c| c > 0.0) {
            on_row(y, bounds.x0, row_cov)?;
        }
    }
    Ok(())
}

fn segments_bounds(
    segments: &[LineSegment],
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: Option<PixelBounds>,
) -> Option<PixelBounds> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for seg in segments {
        min_x = min_x.min(seg.from.x).min(seg.to.x);
        min_y = min_y.min(seg.from.y).min(seg.to.y);
        max_x = max_x.max(seg.from.x).max(seg.to.x);
        max_y = max_y.max(seg.from.y).max(seg.to.y);
    }
    let mut rect = Rect {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    };
    if let Some(c) = clip {
        rect = rect.intersection(c)?;
    }
    let (x0, y0, x1, y1) = rect.pixel_bounds(width, height)?;
    let bounds = PixelBounds::new(x0, y0, x1, y1)?;
    match region {
        Some(r) => bounds.intersection(r),
        None => Some(bounds),
    }
}

/// Integrates one segment clipped vertically to `[row_y0, row_y1]` and
/// horizontally against optional `[clip_x0, clip_x1]` into `cover`/`area`.
#[allow(clippy::too_many_arguments)]
fn accumulate_segment_on_row(
    seg: LineSegment,
    row_y0: f32,
    row_y1: f32,
    x0_f: f32,
    x1_f: f32,
    clip_x0: Option<f32>,
    clip_x1: Option<f32>,
    bounds_x0: u32,
    row_w: usize,
    cover: &mut [f32],
    area: &mut [f32],
) {
    let (top, bot, dir) = if seg.to.y > seg.from.y {
        (seg.from, seg.to, 1.0_f32)
    } else if seg.from.y > seg.to.y {
        (seg.to, seg.from, -1.0_f32)
    } else {
        return;
    };
    let y_start = top.y.max(row_y0);
    let y_end = bot.y.min(row_y1);
    if y_end <= y_start {
        return;
    }
    let dy = bot.y - top.y;
    let inv_dy = 1.0 / dy;
    let dx = bot.x - top.x;
    let sx0 = top.x + (y_start - top.y) * dx * inv_dy;
    let sx1 = top.x + (y_end - top.y) * dx * inv_dy;
    if !sx0.is_finite() || !sx1.is_finite() {
        return;
    }

    // Clamp horizontally to the clip box by splitting at clip crossings so
    // diagonal edges intersecting fractional clip boundaries stay exact.
    let cx0 = clip_x0.unwrap_or(f32::NEG_INFINITY);
    let cx1 = clip_x1.unwrap_or(f32::INFINITY);
    if cx0 <= f32::NEG_INFINITY && cx1 >= f32::INFINITY {
        integrate_subsegment(
            sx0, y_start, sx1, y_end, dir, x0_f, x1_f, bounds_x0, row_w, cover, area,
        );
        return;
    }
    let mut ts = [0.0_f32, 1.0_f32, 0.0_f32, 0.0_f32];
    let mut t_count = 2_usize;
    let sdx = sx1 - sx0;
    if sdx.abs() > 0.0 {
        for edge in [cx0, cx1] {
            if edge.is_finite() {
                let t = (edge - sx0) / sdx;
                if t > 0.0 && t < 1.0 {
                    ts[t_count] = t;
                    t_count += 1;
                }
            }
        }
    }
    ts[..t_count].sort_by(f32::total_cmp);
    let sdy = y_end - y_start;
    for pair in ts[..t_count].windows(2) {
        let (t0, t1) = (pair[0], pair[1]);
        if t1 <= t0 {
            continue;
        }
        let px0 = (sx0 + sdx * t0).clamp(cx0, cx1);
        let px1 = (sx0 + sdx * t1).clamp(cx0, cx1);
        let py0 = y_start + sdy * t0;
        let py1 = y_start + sdy * t1;
        integrate_subsegment(
            px0, py0, px1, py1, dir, x0_f, x1_f, bounds_x0, row_w, cover, area,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn integrate_subsegment(
    sx0: f32,
    sy0: f32,
    sx1: f32,
    sy1: f32,
    dir: f32,
    x0_f: f32,
    x1_f: f32,
    bounds_x0: u32,
    row_w: usize,
    cover: &mut [f32],
    area: &mut [f32],
) {
    let total_h = dir * (sy1 - sy0);
    if total_h == 0.0 {
        return;
    }
    let min_x = sx0.min(sx1);
    let max_x = sx0.max(sx1);

    // Wholly left of the active region: full signed height carries into column 0.
    if max_x <= x0_f {
        cover[0] += total_h;
        return;
    }
    // Wholly right of the active region: zero effect inside `[x0, x1)`.
    if min_x >= x1_f {
        return;
    }

    let (lx, ly, rx, ry) = if sx0 <= sx1 {
        (sx0, sy0, sx1, sy1)
    } else {
        (sx1, sy1, sx0, sy0)
    };
    let span_x = rx - lx;
    if span_x <= 1e-6 {
        // Vertical (or near-vertical) subsegment within one column.
        let center_x = f32::midpoint(lx, rx);
        if center_x < x0_f {
            cover[0] += total_h;
            return;
        }
        if center_x >= x1_f {
            return;
        }
        let col_f = center_x.floor();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let col = (col_f as u32).saturating_sub(bounds_x0) as usize;
        if col < row_w {
            let local_x = (center_x - col_f).clamp(0.0, 1.0);
            area[col] += total_h * (1.0 - local_x);
            cover[col + 1] += total_h;
        }
        return;
    }

    // Split sloped subsegment at each integer pixel column boundary.
    let inv_span_x = 1.0 / span_x;
    let span_y = ry - ly;
    let mut cur_x = lx;
    let mut cur_y = ly;
    if cur_x < x0_f {
        let next_y = ly + (x0_f - lx) * inv_span_x * span_y;
        cover[0] += dir * (next_y - cur_y).abs();
        cur_x = x0_f;
        cur_y = next_y;
    }
    let end_x = rx.min(x1_f);
    while cur_x < end_x {
        let col_f = cur_x.floor();
        let next_x = (col_f + 1.0).min(end_x);
        if next_x <= cur_x {
            break;
        }
        let next_y = ly + (next_x - lx) * inv_span_x * span_y;
        let sh = dir * (next_y - cur_y).abs();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let col = (col_f as u32).saturating_sub(bounds_x0) as usize;
        if col < row_w {
            let mid_local = f32::midpoint(cur_x - col_f, next_x - col_f);
            area[col] += sh * (1.0 - mid_local.clamp(0.0, 1.0));
            cover[col + 1] += sh;
        }
        cur_x = next_x;
        cur_y = next_y;
    }
}
