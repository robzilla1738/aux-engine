//! Exact signed-area analytic path coverage in fixed point.
//!
//! Replaces 8×8 (64-sample) supersampling in the fast CPU rasterizer with a
//! Green's theorem scanline edge integrator over flattened line segments. Each
//! edge is clipped once per pixel row and split across crossed pixel columns,
//! accumulating signed trapezoid area inside each pixel and carrying signed
//! height to the pixels on its right.
//!
//! Damage repaints, cached sprites, and tiles all draw part of a frame and must
//! match the frame around them bit for bit. Floating-point coverage cannot promise
//! that, because it rounds differently at different positions. So a path is snapped
//! to a 1/1024 pixel grid relative to its own whole-pixel origin, flattened there,
//! and integrated with integers: moving it by whole pixels, or cutting it with
//! another tile, gives the same coverage on every CPU.
//!
//! Spec: SVG 2 §9.4.3 (non-zero and even-odd fill rules).

use super::layer::PixelBounds;
use crate::RasterError;
use crate::geometry::{Point, Rect, exact_u32_to_f32};
use crate::path::{FillRule, LineSegment, Path};

/// Subpixel units per pixel.
const ONE: i64 = 1 << 10;
const ONE_F32: f32 = 1024.0;
/// Coverage of a whole pixel in doubled subpixel area.
const FULL: i64 = 2 * ONE * ONE;

/// A non-horizontal edge in absolute subpixel units with `y0 < y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edge {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    /// `1` when the path runs down this edge, `-1` when it runs up.
    winding: i64,
}

impl Edge {
    /// Horizontal position at `y`, which depends only on the edge and `y`, so
    /// neighbouring rows and tiles agree on where the edge crosses their border.
    fn x_at(self, y: i64) -> i64 {
        if y == self.y0 {
            self.x0
        } else if y == self.y1 {
            self.x1
        } else {
            self.x0 + mul_div_round(y - self.y0, self.x1 - self.x0, self.y1 - self.y0)
        }
    }
}

/// Bounds in absolute subpixel units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FixedRect {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl FixedRect {
    fn from_rect(rect: Rect) -> Self {
        Self {
            x0: to_fixed(rect.x0),
            y0: to_fixed(rect.y0),
            x1: to_fixed(rect.x1),
            y1: to_fixed(rect.y1),
        }
    }
}

/// A path flattened to edges on the subpixel grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct FixedPath {
    edges: Vec<Edge>,
    extent: Option<FixedRect>,
}

impl FixedPath {
    /// Snaps and flattens `path` with at most `tolerance` pixels of deviation.
    ///
    /// # Errors
    /// Returns [`RasterError`] when the path has non-finite or runaway geometry.
    pub(super) fn flatten(path: &Path, tolerance: f32) -> Result<Self, RasterError> {
        let Some(bounds) = path.control_bounds() else {
            return Ok(Self::default());
        };
        let origin = Point {
            x: bounds.x0.floor(),
            y: bounds.y0.floor(),
        };
        let snap = |value: f32| (value * ONE_F32).round() / ONE_F32;
        let local = path.map_points(|point| Point {
            x: snap(point.x - origin.x),
            y: snap(point.y - origin.y),
        });
        let (ox, oy) = (to_fixed(origin.x), to_fixed(origin.y));
        let mut out = Self::default();
        for LineSegment { from, to } in local.flatten(tolerance)? {
            out.push(
                (ox + to_fixed(from.x), oy + to_fixed(from.y)),
                (ox + to_fixed(to.x), oy + to_fixed(to.y)),
            );
        }
        Ok(out)
    }

    fn push(&mut self, from: (i64, i64), to: (i64, i64)) {
        let extent = self.extent.get_or_insert(FixedRect {
            x0: from.0,
            y0: from.1,
            x1: from.0,
            y1: from.1,
        });
        for (x, y) in [from, to] {
            extent.x0 = extent.x0.min(x);
            extent.y0 = extent.y0.min(y);
            extent.x1 = extent.x1.max(x);
            extent.y1 = extent.y1.max(y);
        }
        let (top, bottom, winding) = match from.1.cmp(&to.1) {
            std::cmp::Ordering::Less => (from, to, 1),
            std::cmp::Ordering::Greater => (to, from, -1),
            std::cmp::Ordering::Equal => return,
        };
        self.edges.push(Edge {
            x0: top.0,
            y0: top.1,
            x1: bottom.0,
            y1: bottom.1,
            winding,
        });
    }

    /// Pixels the path can touch inside `clip` and a `width` × `height` canvas.
    pub(super) fn pixel_bounds(
        &self,
        clip: Option<Rect>,
        width: u32,
        height: u32,
    ) -> Option<PixelBounds> {
        let mut extent = self.extent?;
        if let Some(clip) = clip.map(FixedRect::from_rect) {
            extent.x0 = extent.x0.max(clip.x0);
            extent.y0 = extent.y0.max(clip.y0);
            extent.x1 = extent.x1.min(clip.x1);
            extent.y1 = extent.y1.min(clip.y1);
        }
        if extent.x1 <= extent.x0 || extent.y1 <= extent.y0 {
            return None;
        }
        let floor = |value: i64, limit: u32| {
            u32::try_from(value.div_euclid(ONE).clamp(0, i64::from(limit))).ok()
        };
        let ceil = |value: i64, limit: u32| floor(value.saturating_add(ONE - 1), limit);
        PixelBounds::new(
            floor(extent.x0, width)?,
            floor(extent.y0, height)?,
            ceil(extent.x1, width)?,
            ceil(extent.y1, height)?,
        )
    }
}

/// Reusable per-worker scratch buffers sized to one tile row width.
#[derive(Debug, Default)]
pub(super) struct AnalyticScratch {
    cover: Vec<i64>,
    area: Vec<i64>,
    row_cov: Vec<f32>,
    row_buckets: Vec<Vec<usize>>,
}

impl AnalyticScratch {
    fn prepare(&mut self, width: usize, height: usize) {
        self.cover.resize(self.cover.len().max(width + 1), 0);
        self.area.resize(self.area.len().max(width), 0);
        self.row_cov.resize(self.row_cov.len().max(width), 0.0);
        if self.row_buckets.len() < height {
            self.row_buckets.resize_with(height, Vec::new);
        }
        for bucket in &mut self.row_buckets[..height] {
            bucket.clear();
        }
    }
}

/// Computes analytic coverage row by row over the intersection of the path bounds,
/// optional `clip`, canvas dimensions, and `region`.
///
/// Each invocation of `on_row(y, x0, coverages)` delivers a slice of length
/// `x1 - x0` with coverage values in `[0.0, 1.0]`.
#[allow(clippy::too_many_arguments)]
pub(super) fn visit_analytic_rows(
    path: &FixedPath,
    fill_rule: FillRule,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    region: Option<PixelBounds>,
    scratch: &mut AnalyticScratch,
    mut on_row: impl FnMut(u32, u32, &[f32]) -> Result<(), RasterError>,
) -> Result<(), RasterError> {
    let Some(bounds) = path
        .pixel_bounds(clip, width, height)
        .and_then(|bounds| region.map_or(Some(bounds), |region| bounds.intersection(region)))
    else {
        return Ok(());
    };
    let clip = clip.map(FixedRect::from_rect);
    let row_w = (bounds.x1 - bounds.x0) as usize;
    let row_h = (bounds.y1 - bounds.y0) as usize;
    scratch.prepare(row_w, row_h);

    let top = i64::from(bounds.y0) * ONE;
    let bottom = i64::from(bounds.y1) * ONE;
    let clip_y0 = clip.map_or(top, |clip| clip.y0.max(top));
    let clip_y1 = clip.map_or(bottom, |clip| clip.y1.min(bottom));

    // Bin each edge into the pixel rows it vertically overlaps.
    for (index, edge) in path.edges.iter().enumerate() {
        let (y0, y1) = (edge.y0.max(clip_y0), edge.y1.min(clip_y1));
        if y1 <= y0 {
            continue;
        }
        let first = usize::try_from((y0 - top) / ONE).unwrap_or(0);
        let last = usize::try_from((y1 - top + ONE - 1) / ONE).unwrap_or(row_h);
        for bucket in &mut scratch.row_buckets[first..last.min(row_h)] {
            bucket.push(index);
        }
    }

    for (y, bucket) in (bounds.y0..bounds.y1).zip(&scratch.row_buckets) {
        if bucket.is_empty() {
            continue;
        }
        let mut row = RowAccumulator {
            x0: i64::from(bounds.x0) * ONE,
            x1: i64::from(bounds.x1) * ONE,
            cover: &mut scratch.cover[..=row_w],
            area: &mut scratch.area[..row_w],
        };
        row.cover.fill(0);
        row.area.fill(0);
        let row_y0 = (i64::from(y) * ONE).max(clip_y0);
        let row_y1 = (i64::from(y + 1) * ONE).min(clip_y1);
        for &index in bucket {
            row.add_edge(path.edges[index], row_y0, row_y1, clip);
        }
        let row_cov = &mut scratch.row_cov[..row_w];
        row.resolve(fill_rule, row_cov);
        if row_cov.iter().any(|&coverage| coverage > 0.0) {
            on_row(y, bounds.x0, row_cov)?;
        }
    }
    Ok(())
}

/// Signed area and height carried by the edges of one pixel row.
struct RowAccumulator<'a> {
    /// Left and right borders of the visited columns in subpixel units.
    x0: i64,
    x1: i64,
    /// Height entering each column from edges on its left.
    cover: &'a mut [i64],
    /// Doubled area to the right of the edges inside each column.
    area: &'a mut [i64],
}

impl RowAccumulator<'_> {
    /// Adds the part of `edge` between `row_y0` and `row_y1`. What lies outside the
    /// horizontal clip runs along the clip border instead, which keeps the inside
    /// winding right.
    fn add_edge(&mut self, edge: Edge, row_y0: i64, row_y1: i64, clip: Option<FixedRect>) {
        let (ya, yb) = (edge.y0.max(row_y0), edge.y1.min(row_y1));
        if yb <= ya {
            return;
        }
        let (xa, xb) = (edge.x_at(ya), edge.x_at(yb));
        let Some(clip) = clip.filter(|clip| xa.min(xb) < clip.x0 || xa.max(xb) > clip.x1) else {
            self.add_line((xa, ya), (xb, yb), edge.winding);
            return;
        };
        let mut from = (xa.clamp(clip.x0, clip.x1), ya);
        let crossed = if xa <= xb {
            [clip.x0, clip.x1]
        } else {
            [clip.x1, clip.x0]
        };
        for border in crossed {
            if xa.min(xb) < border && border < xa.max(xb) {
                let to = (
                    border,
                    ya + mul_div_round((border - xa).abs(), yb - ya, (xb - xa).abs()),
                );
                self.add_line(from, to, edge.winding);
                from = to;
            }
        }
        self.add_line(from, (xb.clamp(clip.x0, clip.x1), yb), edge.winding);
    }

    /// Adds a line inside one row, split at every pixel column it crosses.
    fn add_line(&mut self, from: (i64, i64), to: (i64, i64), winding: i64) {
        // Walk left to right so that two shapes sharing an edge split it alike.
        let (left, right, sign) = if from.0 <= to.0 {
            (from, to, winding)
        } else {
            (to, from, -winding)
        };
        let height = sign * (right.1 - left.1);
        if height == 0 || left.0 >= self.x1 {
            return;
        }
        if right.0 <= self.x0 {
            self.cover[0] += height;
            return;
        }
        if left.0 == right.0 {
            self.add_cell(left.0.div_euclid(ONE), left.0, right.0, height);
            return;
        }
        let y_at = |x: i64| left.1 + mul_div_round(x - left.0, right.1 - left.1, right.0 - left.0);
        let (mut x, mut y) = left;
        if x < self.x0 {
            let entry = y_at(self.x0);
            self.cover[0] += sign * (entry - y);
            (x, y) = (self.x0, entry);
        }
        while x < right.0.min(self.x1) {
            let column = x.div_euclid(ONE);
            let border = (column + 1) * ONE;
            let (next_x, next_y) = if border < right.0 {
                (border, y_at(border))
            } else {
                right
            };
            self.add_cell(column, x, next_x, sign * (next_y - y));
            (x, y) = (next_x, next_y);
        }
    }

    fn add_cell(&mut self, column: i64, x0: i64, x1: i64, height: i64) {
        let Ok(index) = usize::try_from(column - self.x0 / ONE) else {
            return;
        };
        if let Some(area) = self.area.get_mut(index) {
            *area += height * (2 * ONE - (x0 + x1 - 2 * column * ONE));
            self.cover[index + 1] += height;
        }
    }

    /// Turns winding heights and areas into coverage under `fill_rule`.
    fn resolve(&self, fill_rule: FillRule, out: &mut [f32]) {
        let scale = 1.0 / exact_u32_to_f32(u32::try_from(FULL).unwrap_or(u32::MAX));
        let mut height = 0;
        for ((out, &cover), &area) in out.iter_mut().zip(self.cover.iter()).zip(self.area.iter()) {
            height += cover;
            let winding = (height * 2 * ONE + area).abs();
            let covered = match fill_rule {
                FillRule::NonZero => winding.min(FULL),
                FillRule::EvenOdd => {
                    let folded = winding % (2 * FULL);
                    folded.min(2 * FULL - folded)
                }
            };
            *out = exact_u32_to_f32(u32::try_from(covered).unwrap_or(0)) * scale;
        }
    }
}

/// Nearest subpixel unit. Values beyond any surface saturate far outside it.
#[allow(clippy::cast_possible_truncation)]
fn to_fixed(value: f32) -> i64 {
    const LIMIT: f64 = 1_099_511_627_776.0;
    (f64::from(value) * f64::from(ONE_F32))
        .round()
        .clamp(-LIMIT, LIMIT) as i64
}

/// `a * b / c` rounded half up, for `c > 0`.
fn mul_div_round(a: i64, b: i64, c: i64) -> i64 {
    if let Some(sum) = a
        .checked_mul(b)
        .and_then(|product| product.checked_add(c / 2))
    {
        return sum.div_euclid(c);
    }
    let sum = i128::from(a) * i128::from(b) + i128::from(c / 2);
    i64::try_from(sum.div_euclid(i128::from(c))).unwrap_or(0)
}
