#![forbid(unsafe_code)]
#![allow(
    clippy::too_many_arguments,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps,
    clippy::explicit_auto_deref,
    clippy::manual_midpoint,
    clippy::needless_range_loop,
    clippy::match_same_arms
)]

//! CSS Shapes Level 1 geometry for float areas.
//!
//! Spec: CSS Shapes Module Level 1 §§2–6. A float's `shape-outside` defines
//! its float area, clipped to the float's margin box, and `shape-margin`
//! expands the shape outward by the smallest contour at that distance. Line
//! boxes are shortened against horizontal slices of that expanded shape;
//! float positioning itself keeps using the float margin boxes (CSS Shapes 1
//! §2).

use std::f64::consts::{PI, SQRT_2, TAU};

use ae_css::shape::{
    BasicShape, PathCommand, PositionAxis, RadialExtent, RectEdge, ShapeBox, ShapeOutside,
    ShapePosition, ShapeRadius,
};
use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};

use crate::error::LayoutError;
use crate::shape_image::{MaskRow, ShapeAxes, ShapeImage, bitmap_mask, gradient_mask};
use crate::used::{Edges, UsedStyle, padding_px, resolve_length_for};

/// A resolved physical rectangle in BFC coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ShapeRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl ShapeRect {
    fn right(self) -> f64 {
        self.x + self.w
    }

    fn bottom(self) -> f64 {
        self.y + self.h
    }
}

/// A resolved float area, ready for band queries.
#[derive(Debug, Clone)]
pub(crate) struct FloatArea {
    clip: ShapeRect,
    geometry: ShapeGeometry,
    margin: f64,
}

#[derive(Debug, Clone)]
enum ShapeGeometry {
    RoundedRect {
        rect: ShapeRect,
        /// Corner radii in CSS order: top-left, top-right, bottom-right,
        /// bottom-left; each entry is `(rx, ry)`.
        radii: [[f64; 2]; 4],
    },
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
    },
    Polygon {
        vertices: Vec<(f64, f64)>,
    },
    /// Raster alpha mask from `shape-outside: <image>` in layout coordinates.
    Mask {
        rows: Vec<MaskRow>,
        top: f64,
        bottom: f64,
    },
}

impl FloatArea {
    /// Rightmost horizontal extent of the expanded shape clipped to the
    /// margin box within the vertical band `[y0, y1]`, for a left float.
    pub(crate) fn right_extent(&self, y0: f64, y1: f64) -> Option<f64> {
        let (_, max_x) = self.band_projection(y0, y1)?;
        Some(max_x)
    }

    /// Leftmost horizontal extent of the expanded shape clipped to the
    /// margin box within the vertical band `[y0, y1]`, for a right float.
    pub(crate) fn left_extent(&self, y0: f64, y1: f64) -> Option<f64> {
        let (min_x, _) = self.band_projection(y0, y1)?;
        Some(min_x)
    }

    fn band_projection(&self, y0: f64, y1: f64) -> Option<(f64, f64)> {
        // CSS 2.2 §9.5 excludes line boxes that only touch a float's
        // boundary; apply the same open-interval overlap test to the shape's
        // vertical extent (expanded by shape-margin and clipped to the margin
        // box).
        let (shape_top, shape_bottom) = self.geometry.vertical_bounds(self.margin)?;
        let shape_top = shape_top.max(self.clip.y);
        let shape_bottom = shape_bottom.min(self.clip.bottom());
        if !(shape_top < y1 && shape_bottom > y0) {
            return None;
        }
        let mut lo = y0.max(self.clip.y);
        let mut hi = y1.min(self.clip.bottom());
        // A shape boundary coincident with a line-box edge does not intersect
        // the line box itself (CSS 2.2 §9.5); evaluate the open vertical band
        // even when shape-margin produces a tangent rounded boundary.
        let eps = 1e-7;
        lo += eps;
        hi -= eps;
        if !(hi > lo + 1e-9) {
            return None;
        }
        let (min_x, max_x) = self.geometry.extents_x(lo, hi, self.margin)?;
        let clip_left = self.clip.x;
        let clip_right = self.clip.right();
        if max_x < clip_left - 1e-6 || min_x > clip_right + 1e-6 {
            return None;
        }
        Some((min_x.max(clip_left), max_x.min(clip_right)))
    }
}

impl ShapeGeometry {
    /// Returns `(min_x, max_x)` of the shape expanded by `margin` over the
    /// vertical band `[y0, y1]`, or `None` when the shape is empty or does
    /// not reach the expanded band.
    fn extents_x(&self, y0: f64, y1: f64, margin: f64) -> Option<(f64, f64)> {
        let max_x = self.extreme_x(y0, y1, margin, 1.0)?;
        let neg_min_x = self.extreme_x(y0, y1, margin, -1.0)?;
        let min_x = -neg_min_x;
        if max_x.is_finite() && min_x.is_finite() {
            Some((min_x, max_x))
        } else {
            None
        }
    }

    fn vertical_bounds(&self, margin: f64) -> Option<(f64, f64)> {
        let (top, bottom) = match self {
            Self::RoundedRect { rect, .. } => {
                if !(rect.h > 0.0) || !(rect.w > 0.0) {
                    return None;
                }
                (rect.y, rect.bottom())
            }
            Self::Circle { cy, r, .. } => {
                if !(*r > 0.0) {
                    return None;
                }
                (cy - r, cy + r)
            }
            Self::Ellipse { cy, ry, rx, .. } => {
                if !(*rx > 0.0) || !(*ry > 0.0) {
                    return None;
                }
                (cy - ry, cy + ry)
            }
            Self::Polygon { vertices } => {
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for &(_, y) in vertices {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
                if !lo.is_finite() || !hi.is_finite() {
                    return None;
                }
                (lo, hi)
            }
            Self::Mask { rows, top, bottom } => {
                if rows.is_empty() || !top.is_finite() || !bottom.is_finite() {
                    return None;
                }
                (*top, *bottom)
            }
        };
        Some((top - margin, bottom + margin))
    }

    /// Maximizes `sx * x + h(y)` over the shape's boundary, where `h` is the
    /// horizontal reach of a disk of radius `margin` centred on a boundary
    /// point still intersecting the band (CSS Shapes 1 §6.3).
    fn extreme_x(&self, y0: f64, y1: f64, margin: f64, sx: f64) -> Option<f64> {
        match self {
            Self::RoundedRect { rect, radii } => {
                rounded_rect_extreme(*rect, radii, y0, y1, margin, sx)
            }
            Self::Circle { cx, cy, r } => circle_extreme(*cx, *cy, *r, y0, y1, margin, sx),
            Self::Ellipse { cx, cy, rx, ry } => {
                ellipse_extreme(*cx, *cy, *rx, *ry, y0, y1, margin, sx)
            }
            Self::Polygon { vertices } => polygon_extreme(vertices, y0, y1, margin, sx),
            Self::Mask { rows, .. } => mask_extreme(rows, y0, y1, margin, sx),
        }
    }
}

/// Maximizes `sx * x` over the disk-expanded union of mask cell rectangles
/// whose expansion intersects the horizontal band `[y0, y1]`.
fn mask_extreme(rows: &[MaskRow], y0: f64, y1: f64, margin: f64, sx: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for row in rows {
        let gap = if row.y1 <= y0 {
            y0 - row.y1
        } else if row.y0 >= y1 {
            row.y0 - y1
        } else {
            0.0
        };
        if !(gap.is_finite()) || gap > margin + 1e-9 {
            continue;
        }
        let reach = if margin <= 0.0 {
            if gap > 0.0 {
                continue;
            }
            0.0
        } else if gap <= 0.0 {
            margin
        } else {
            (margin * margin - gap * gap).max(0.0).sqrt()
        };
        for &(x0, x1) in &row.spans {
            let value = if sx >= 0.0 { x1 + reach } else { reach - x0 };
            best = Some(match best {
                Some(current) => current.max(value),
                None => value,
            });
        }
    }
    best
}

/// Horizontal reach of a disk of radius `margin` from a shape point at
/// ordinate `y` to the band `[y0, y1]`. `None` when the disk cannot reach the
/// band.
fn band_weight(y: f64, y0: f64, y1: f64, margin: f64) -> Option<f64> {
    let tol = 1e-9;
    if y >= y0 - tol && y <= y1 + tol {
        return Some(if margin > 0.0 { margin } else { 0.0 });
    }
    if margin <= 0.0 {
        return None;
    }
    let d = if y < y0 { y0 - y } else { y - y1 };
    if !d.is_finite() || d > margin + 1e-9 {
        return None;
    }
    if d >= margin {
        return Some(0.0);
    }
    Some(((margin - d) * (margin + d)).max(0.0).sqrt())
}

fn segment_extreme(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    let dy = y1 - y0;
    let lo_y = band0 - margin;
    let hi_y = band1 + margin;
    let (mut t_lo, mut t_hi) = (0.0_f64, 1.0_f64);
    if dy.abs() <= 1e-12 {
        if y0 < lo_y - 1e-9 || y0 > hi_y + 1e-9 {
            return None;
        }
    } else {
        let ta = (lo_y - y0) / dy;
        let tb = (hi_y - y0) / dy;
        let (mn, mx) = if ta <= tb { (ta, tb) } else { (tb, ta) };
        t_lo = t_lo.max(mn);
        t_hi = t_hi.min(mx);
        if t_lo > t_hi + 1e-12 {
            return None;
        }
        if t_lo > t_hi {
            t_lo = t_hi;
        }
    }
    let value = |t: f64| -> Option<f64> {
        let x = x0 + (x1 - x0) * t;
        let y = y0 + dy * t;
        let h = band_weight(y, band0, band1, margin)?;
        Some(sx * x + h)
    };
    let mut best = value(t_lo)?;
    if let Some(v) = value(t_hi)
        && v > best
    {
        best = v;
    }
    // The weighted line function is concave in `t`; ternary search converges
    // to its maximum.
    let mut a = t_lo;
    let mut b = t_hi;
    for _ in 0..48 {
        let m1 = a + (b - a) / 3.0;
        let m2 = b - (b - a) / 3.0;
        match (value(m1), value(m2)) {
            (Some(v1), Some(v2)) => {
                if v1 < v2 {
                    a = m1;
                } else {
                    b = m2;
                }
            }
            (Some(_), None) => b = m2,
            (None, Some(_)) => a = m1,
            (None, None) => break,
        }
    }
    if let Some(v) = value((a + b) * 0.5)
        && v > best
    {
        best = v;
    }
    Some(best)
}

fn arc_extreme(
    theta_start: f64,
    theta_end: f64,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    if rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    let value_theta = |theta: f64| -> Option<f64> {
        let py = cy + ry * theta.sin();
        let h = band_weight(py, band0, band1, margin)?;
        let px = cx + rx * theta.cos();
        Some(sx * px + h)
    };
    let value_xy = |px: f64, py: f64| -> Option<f64> {
        let h = band_weight(py, band0, band1, margin)?;
        Some(sx * px + h)
    };
    let mut best: Option<f64> = None;
    let mut note = |value: Option<f64>| {
        if let Some(v) = value
            && best.is_none_or(|current| v > current)
        {
            best = Some(v);
        }
    };
    let steps = 64usize;
    for i in 0..=steps {
        let theta = theta_start + (theta_end - theta_start) * (i as f64 / steps as f64);
        note(value_theta(theta));
    }
    // Derivative kinks where the boundary meets the band edges.
    for target in [band0, band1] {
        let sin_theta = (target - cy) / ry;
        if sin_theta.abs() <= 1.0 {
            let cos_theta = (1.0 - sin_theta * sin_theta).max(0.0).sqrt();
            for sign in [-1.0, 1.0] {
                let theta = (sign * cos_theta).atan2(sin_theta);
                let mut normalized = theta;
                while normalized < theta_start {
                    normalized += TAU;
                }
                while normalized > theta_start + TAU {
                    normalized -= TAU;
                }
                let mut candidate = normalized;
                if candidate > theta_end {
                    candidate -= TAU;
                }
                if candidate >= theta_start - 1e-9 && candidate <= theta_end + 1e-9 {
                    note(value_theta(candidate.clamp(theta_start, theta_end)));
                }
                // Also try the endpoint x directly, avoiding atan2 wrapping
                // edge cases.
                let px = cx + rx * sign * cos_theta;
                note(value_xy(px, target));
            }
        }
    }
    best
}

fn circle_extreme(
    cx: f64,
    cy: f64,
    r: f64,
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    if !(r > 0.0) || !r.is_finite() {
        return None;
    }
    let radius = r + margin;
    let d = if cy < band0 {
        band0 - cy
    } else if cy > band1 {
        cy - band1
    } else {
        0.0
    };
    if d > radius + 1e-9 {
        return None;
    }
    let half = if margin >= radius || d >= radius {
        0.0
    } else if d == 0.0 {
        radius
    } else {
        ((radius - d) * (radius + d)).max(0.0).sqrt()
    };
    Some(sx * cx + half)
}

fn ellipse_extreme(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    if !(rx > 0.0) || !(ry > 0.0) || !rx.is_finite() || !ry.is_finite() {
        return None;
    }
    let evaluate = |theta: f64| -> Option<f64> {
        let py = cy + ry * theta.sin();
        let h = band_weight(py, band0, band1, margin)?;
        let px = cx + rx * theta.cos();
        Some(sx * px + h)
    };
    let mut best: Option<f64> = None;
    let mut best_theta = 0.0_f64;
    let samples = 256usize;
    let step = TAU / samples as f64;
    for i in 0..samples {
        let theta = i as f64 * step;
        if let Some(v) = evaluate(theta)
            && best.is_none_or(|current| v > current)
        {
            best = Some(v);
            best_theta = theta;
        }
    }
    // Evaluate the kinks where the ellipse crosses the band edges.
    for target in [band0, band1] {
        let sin_theta = (target - cy) / ry;
        if sin_theta.abs() <= 1.0 {
            let cos_theta = (1.0 - sin_theta * sin_theta).max(0.0).sqrt();
            for sign in [-1.0, 1.0] {
                let px = cx + rx * sign * cos_theta;
                if let Some(h) = band_weight(target, band0, band1, margin) {
                    let v = sx * px + h;
                    if best.is_none_or(|current| v > current) {
                        best = Some(v);
                    }
                }
            }
        }
    }
    // Refine around the best sample with a bounded ternary search.
    if best.is_some() {
        let mut a = best_theta - step;
        let mut b = best_theta + step;
        for _ in 0..48 {
            let m1 = a + (b - a) / 3.0;
            let m2 = b - (b - a) / 3.0;
            match (evaluate(m1), evaluate(m2)) {
                (Some(v1), Some(v2)) => {
                    if v1 < v2 {
                        a = m1;
                    } else {
                        b = m2;
                    }
                }
                (Some(_), None) => b = m2,
                (None, Some(_)) => a = m1,
                (None, None) => break,
            }
        }
        if let Some(v) = evaluate((a + b) * 0.5)
            && best.is_none_or(|current| v > current)
        {
            best = Some(v);
        }
    }
    best
}

fn polygon_extreme(
    vertices: &[(f64, f64)],
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    if vertices.is_empty() {
        return None;
    }
    let mut best: Option<f64> = None;
    let mut note = |value: Option<f64>| {
        if let Some(v) = value
            && best.is_none_or(|current| v > current)
        {
            best = Some(v);
        }
    };
    for (index, &(x0, y0)) in vertices.iter().enumerate() {
        let (x1, y1) = vertices[(index + 1) % vertices.len()];
        note(segment_extreme(x0, y0, x1, y1, band0, band1, margin, sx));
    }
    best
}

fn rounded_rect_extreme(
    rect: ShapeRect,
    radii: &[[f64; 2]; 4],
    band0: f64,
    band1: f64,
    margin: f64,
    sx: f64,
) -> Option<f64> {
    if !(rect.w > 0.0) || !(rect.h > 0.0) {
        return None;
    }
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.right();
    let y1 = rect.bottom();
    let [tl, tr, br, bl] = *radii;
    let mut best: Option<f64> = None;
    let mut note = |value: Option<f64>| {
        if let Some(v) = value
            && best.is_none_or(|current| v > current)
        {
            best = Some(v);
        }
    };
    // Edges.
    note(segment_extreme(
        x0 + tl[0],
        y0,
        x1 - tr[0],
        y0,
        band0,
        band1,
        margin,
        sx,
    ));
    note(segment_extreme(
        x1,
        y0 + tr[1],
        x1,
        y1 - br[1],
        band0,
        band1,
        margin,
        sx,
    ));
    note(segment_extreme(
        x1 - br[0],
        y1,
        x0 + bl[0],
        y1,
        band0,
        band1,
        margin,
        sx,
    ));
    note(segment_extreme(
        x0,
        y1 - bl[1],
        x0,
        y0 + tl[1],
        band0,
        band1,
        margin,
        sx,
    ));
    // Corner arcs.
    note(arc_extreme(
        PI,
        1.5 * PI,
        x0 + tl[0],
        y0 + tl[1],
        tl[0],
        tl[1],
        band0,
        band1,
        margin,
        sx,
    ));
    note(arc_extreme(
        1.5 * PI,
        2.0 * PI,
        x1 - tr[0],
        y0 + tr[1],
        tr[0],
        tr[1],
        band0,
        band1,
        margin,
        sx,
    ));
    note(arc_extreme(
        0.0,
        0.5 * PI,
        x1 - br[0],
        y1 - br[1],
        br[0],
        br[1],
        band0,
        band1,
        margin,
        sx,
    ));
    note(arc_extreme(
        0.5 * PI,
        PI,
        x0 + bl[0],
        y1 - bl[1],
        bl[0],
        bl[1],
        band0,
        band1,
        margin,
        sx,
    ));
    best
}

/// Inputs for resolving a float's shape from its computed style and used box.
pub(crate) struct FloatBox<'a> {
    pub style: &'a ComputedStyle,
    pub used: &'a UsedStyle,
    pub shape_image: Option<&'a ShapeImage>,
    pub shape_axes: ShapeAxes,
    pub cb_width: f64,
    pub border_x: f64,
    pub border_y: f64,
    pub border_w: f64,
    pub border_h: f64,
    pub margins: Edges<f64>,
    pub border_edges: Edges<f64>,
}

/// Resolves `shape-outside` and `shape-margin` into a positioned [`FloatArea`].
/// Returns `None` when the float has no shape-outside (its float area stays the
/// margin box) or when the resolved shape is empty.
pub(crate) fn resolve_float_area(box_: &FloatBox<'_>) -> Result<Option<FloatArea>, LayoutError> {
    if matches!(box_.used.shape_outside, ShapeOutside::None) {
        return Ok(None);
    }
    let style = box_.style;
    let used = box_.used;
    let font_size = used.font_size;
    let root_font_size = used.root_font_size;
    let margin = resolve_lp(style, used, &used.shape_margin, box_.cb_width).unwrap_or(0.0);
    let margin = if margin.is_finite() {
        margin.clamp(0.0, 1.0e7)
    } else {
        return Ok(None);
    };
    let padding = Edges {
        top: padding_px(&used.padding.top, font_size, root_font_size, box_.cb_width),
        right: padding_px(
            &used.padding.right,
            font_size,
            root_font_size,
            box_.cb_width,
        ),
        bottom: padding_px(
            &used.padding.bottom,
            font_size,
            root_font_size,
            box_.cb_width,
        ),
        left: padding_px(&used.padding.left, font_size, root_font_size, box_.cb_width),
    };
    let border_rect = ShapeRect {
        x: box_.border_x,
        y: box_.border_y,
        w: box_.border_w.max(0.0),
        h: box_.border_h.max(0.0),
    };
    let margin_rect = ShapeRect {
        x: box_.border_x - box_.margins.left,
        y: box_.border_y - box_.margins.top,
        w: (box_.border_w + box_.margins.left + box_.margins.right).max(0.0),
        h: (box_.border_h + box_.margins.top + box_.margins.bottom).max(0.0),
    };
    let padding_rect = ShapeRect {
        x: border_rect.x + box_.border_edges.left,
        y: border_rect.y + box_.border_edges.top,
        w: (border_rect.w - box_.border_edges.left - box_.border_edges.right).max(0.0),
        h: (border_rect.h - box_.border_edges.top - box_.border_edges.bottom).max(0.0),
    };
    let content_rect = ShapeRect {
        x: padding_rect.x + padding.left,
        y: padding_rect.y + padding.top,
        w: (padding_rect.w - padding.left - padding.right).max(0.0),
        h: (padding_rect.h - padding.top - padding.bottom).max(0.0),
    };
    let half_border_rect = ShapeRect {
        x: border_rect.x + box_.border_edges.left * 0.5,
        y: border_rect.y + box_.border_edges.top * 0.5,
        w: (border_rect.w - (box_.border_edges.left + box_.border_edges.right) * 0.5).max(0.0),
        h: (border_rect.h - (box_.border_edges.top + box_.border_edges.bottom) * 0.5).max(0.0),
    };
    let rect_for = |shape_box: ShapeBox| -> ShapeRect {
        match shape_box {
            ShapeBox::MarginBox => margin_rect,
            ShapeBox::BorderBox => border_rect,
            ShapeBox::PaddingBox => padding_rect,
            ShapeBox::ContentBox => content_rect,
            ShapeBox::HalfBorderBox => half_border_rect,
        }
    };
    let outer_radii = resolve_border_radii(style, used, border_rect);
    let geometry = match &used.shape_outside {
        ShapeOutside::None => return Ok(None),
        ShapeOutside::Box(shape_box) => {
            let rect = rect_for(*shape_box);
            let radii = box_radii(
                *shape_box,
                outer_radii,
                border_rect,
                padding_rect,
                content_rect,
                margin_rect,
                half_border_rect,
                box_,
                padding,
            );
            ShapeGeometry::RoundedRect { rect, radii }
        }
        ShapeOutside::Shape { basic, reference } => {
            let reference_rect = rect_for(*reference);
            match resolve_basic_shape(basic, reference_rect, style, used) {
                Some(geometry) => geometry,
                None => return Ok(None),
            }
        }
        ShapeOutside::Image => {
            let content = (
                content_rect.x,
                content_rect.y,
                content_rect.w,
                content_rect.h,
            );
            let rows = match style.get("shape-outside") {
                Some(PropertyValue::Tokens(tokens)) => {
                    if let Some(rows) = gradient_mask(
                        tokens,
                        style,
                        used,
                        content,
                        used.shape_image_threshold,
                        box_.shape_axes,
                    ) {
                        rows
                    } else if let Some(image) = box_.shape_image {
                        bitmap_mask(image, content, used.shape_image_threshold, box_.shape_axes)
                    } else {
                        // Spec: CSS Shapes 1 §6.1 — a failed image fetch behaves
                        // as `shape-outside: none`.
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            };
            let (top, bottom) = match (rows.first(), rows.last()) {
                (Some(first), Some(last)) => (first.y0, last.y1),
                _ => (0.0, 0.0),
            };
            ShapeGeometry::Mask { rows, top, bottom }
        }
    };
    if !geometry_is_finite(&geometry) {
        return Ok(None);
    }
    // Top-level clip is the float's margin box (CSS Shapes 1 §2).
    let clip = margin_rect;

    Ok(Some(FloatArea {
        clip,
        geometry,
        margin,
    }))
}

fn geometry_is_finite(geometry: &ShapeGeometry) -> bool {
    match geometry {
        ShapeGeometry::RoundedRect { rect, radii } => {
            rect.x.is_finite()
                && rect.y.is_finite()
                && rect.w.is_finite()
                && rect.h.is_finite()
                && radii.iter().flatten().all(|value| value.is_finite())
        }
        ShapeGeometry::Circle { cx, cy, r } => cx.is_finite() && cy.is_finite() && r.is_finite(),
        ShapeGeometry::Ellipse { cx, cy, rx, ry } => {
            cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite()
        }
        ShapeGeometry::Polygon { vertices } => {
            vertices.iter().all(|(x, y)| x.is_finite() && y.is_finite())
        }
        ShapeGeometry::Mask { rows, top, bottom } => {
            top.is_finite()
                && bottom.is_finite()
                && rows.iter().all(|row| {
                    row.y0.is_finite()
                        && row.y1.is_finite()
                        && row
                            .spans
                            .iter()
                            .all(|(x0, x1)| x0.is_finite() && x1.is_finite())
                })
        }
    }
}

fn resolve_lp(
    style: &ComputedStyle,
    used: &UsedStyle,
    lp: &LengthPercentage,
    basis: f64,
) -> Option<f64> {
    let value = resolve_length_for(style, lp, used.font_size, used.root_font_size, Some(basis))?;
    value.is_finite().then_some(value)
}

fn expand_four_lp(values: &[LengthPercentage]) -> Option<[LengthPercentage; 4]> {
    match values {
        [a] => Some([a.clone(), a.clone(), a.clone(), a.clone()]),
        [a, b] => Some([a.clone(), b.clone(), a.clone(), b.clone()]),
        [a, b, c] => Some([a.clone(), b.clone(), c.clone(), b.clone()]),
        [a, b, c, d] => Some([a.clone(), b.clone(), c.clone(), d.clone()]),
        _ => None,
    }
}

fn parse_lp_component(cv: &ComponentValue) -> Option<LengthPercentage> {
    LengthPercentage::parse(std::slice::from_ref(cv)).ok()
}

fn split_radius_items(
    tokens: &[ComponentValue],
) -> Option<(Vec<ComponentValue>, Vec<ComponentValue>)> {
    let items: Vec<ComponentValue> = tokens
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .cloned()
        .collect();
    let mut slash = None;
    for (index, item) in items.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash.is_some() {
                return None;
            }
            slash = Some(index);
        }
    }
    if let Some(index) = slash {
        Some((items[..index].to_vec(), items[index + 1..].to_vec()))
    } else {
        Some((items.clone(), items))
    }
}

fn parse_radius_list(items: &[ComponentValue]) -> Option<[LengthPercentage; 4]> {
    if items.is_empty() || items.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        values.push(parse_lp_component(item)?);
    }
    expand_four_lp(&values)
}

fn radius_pair_from_property(
    value: &PropertyValue,
) -> Option<([LengthPercentage; 4], [LengthPercentage; 4])> {
    let zero = || LengthPercentage::Length(0.0, LengthUnit::Px);
    match value {
        PropertyValue::LengthPercentage(lp) => {
            let list = [lp.clone(), lp.clone(), lp.clone(), lp.clone()];
            Some((list.clone(), list))
        }
        PropertyValue::Percentage(percent) => {
            let lp = LengthPercentage::Percentage(*percent);
            let list = [lp.clone(), lp.clone(), lp.clone(), lp];
            Some((list.clone(), list))
        }
        PropertyValue::Number(number) if number.abs() <= f64::EPSILON => {
            let list = [zero(), zero(), zero(), zero()];
            Some((list.clone(), list))
        }
        PropertyValue::Tokens(tokens) => {
            let (horizontal_items, vertical_items) = split_radius_items(tokens)?;
            Some((
                parse_radius_list(&horizontal_items)?,
                parse_radius_list(&vertical_items)?,
            ))
        }
        _ => None,
    }
}

fn parse_corner_property(value: &PropertyValue) -> Option<(LengthPercentage, LengthPercentage)> {
    match value {
        PropertyValue::LengthPercentage(lp) => Some((lp.clone(), lp.clone())),
        PropertyValue::Percentage(percent) => {
            let lp = LengthPercentage::Percentage(*percent);
            Some((lp.clone(), lp))
        }
        PropertyValue::Number(number) if number.abs() <= f64::EPSILON => {
            let lp = LengthPercentage::Length(0.0, LengthUnit::Px);
            Some((lp.clone(), lp))
        }
        PropertyValue::Tokens(tokens) => {
            let items: Vec<ComponentValue> = tokens
                .iter()
                .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
                .cloned()
                .collect();
            match items.as_slice() {
                [one] => {
                    let lp = parse_lp_component(one)?;
                    Some((lp.clone(), lp))
                }
                [first, second] => Some((parse_lp_component(first)?, parse_lp_component(second)?)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Reads the computed `border-radius` shorthand and corner longhands into
/// four `(horizontal, vertical)` specified radii.
fn border_radius_pairs(style: &ComputedStyle) -> [[LengthPercentage; 2]; 4] {
    let zero = LengthPercentage::Length(0.0, LengthUnit::Px);
    let mut pairs = [
        [zero.clone(), zero.clone()],
        [zero.clone(), zero.clone()],
        [zero.clone(), zero.clone()],
        [zero.clone(), zero.clone()],
    ];
    if let Some(value) = style.get("border-radius")
        && let Some((horizontal, vertical)) = radius_pair_from_property(value)
    {
        for (index, corner) in pairs.iter_mut().enumerate() {
            corner[0] = horizontal[index].clone();
            corner[1] = vertical[index].clone();
        }
    }
    let names = [
        "border-top-left-radius",
        "border-top-right-radius",
        "border-bottom-right-radius",
        "border-bottom-left-radius",
    ];
    for (index, name) in names.iter().enumerate() {
        if let Some(value) = style.get(*name)
            && let Some((rx, ry)) = parse_corner_property(value)
        {
            pairs[index][0] = rx;
            pairs[index][1] = ry;
        }
    }
    pairs
}

fn normalize_radii(radii: &mut [[f64; 2]; 4], w: f64, h: f64) {
    if !(w > 0.0) || !(h > 0.0) {
        *radii = [[0.0, 0.0]; 4];
        return;
    }
    for corner in radii.iter_mut() {
        if !corner[0].is_finite() || !corner[1].is_finite() || corner[0] <= 0.0 || corner[1] <= 0.0
        {
            *corner = [0.0, 0.0];
        }
    }
    let mut factor = 1.0_f64;
    let checks = [
        (radii[0][0] + radii[1][0], w),
        (radii[3][0] + radii[2][0], w),
        (radii[0][1] + radii[3][1], h),
        (radii[1][1] + radii[2][1], h),
    ];
    for (sum, side) in checks {
        if sum > side && sum > 0.0 {
            factor = factor.min(side / sum);
        }
    }
    if factor.is_finite() && factor < 1.0 {
        for corner in radii.iter_mut() {
            corner[0] *= factor;
            corner[1] *= factor;
        }
    }
}

fn resolve_border_radii(
    style: &ComputedStyle,
    used: &UsedStyle,
    border_rect: ShapeRect,
) -> [[f64; 2]; 4] {
    let pairs = border_radius_pairs(style);
    let mut radii = [[0.0_f64; 2]; 4];
    for (index, pair) in pairs.iter().enumerate() {
        let rx = resolve_lp(style, used, &pair[0], border_rect.w)
            .unwrap_or(0.0)
            .max(0.0);
        let ry = resolve_lp(style, used, &pair[1], border_rect.h)
            .unwrap_or(0.0)
            .max(0.0);
        if rx > 0.0 && ry > 0.0 {
            radii[index] = [rx, ry];
        }
    }
    normalize_radii(&mut radii, border_rect.w, border_rect.h);
    radii
}

fn expand_radius(radius: f64, margin: f64) -> f64 {
    if radius <= 0.0 {
        // A square border corner stays square when expanded.
        return 0.0;
    }
    if margin <= 0.0 || radius / margin >= 1.0 {
        (radius + margin).max(0.0)
    } else {
        let ratio = radius / margin;
        let delta = ratio - 1.0;
        (radius + margin * (1.0 + delta * delta * delta)).max(0.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn box_radii(
    shape_box: ShapeBox,
    outer: [[f64; 2]; 4],
    border_rect: ShapeRect,
    padding_rect: ShapeRect,
    content_rect: ShapeRect,
    margin_rect: ShapeRect,
    half_border_rect: ShapeRect,
    box_: &FloatBox<'_>,
    padding: Edges<f64>,
) -> [[f64; 2]; 4] {
    let rx_inset = [
        box_.border_edges.left,
        box_.border_edges.right,
        box_.border_edges.right,
        box_.border_edges.left,
    ];
    let ry_inset = [
        box_.border_edges.top,
        box_.border_edges.top,
        box_.border_edges.bottom,
        box_.border_edges.bottom,
    ];
    let mut radii = match shape_box {
        ShapeBox::BorderBox => outer,
        ShapeBox::PaddingBox => {
            let mut radii = [[0.0_f64; 2]; 4];
            for index in 0..4 {
                let rx = outer[index][0] - rx_inset[index];
                let ry = outer[index][1] - ry_inset[index];
                if rx > 0.0 && ry > 0.0 {
                    radii[index] = [rx, ry];
                }
            }
            normalize_radii(&mut radii, padding_rect.w, padding_rect.h);
            radii
        }
        ShapeBox::ContentBox => {
            let rx_inset = [
                rx_inset[0] + padding.left,
                rx_inset[1] + padding.right,
                rx_inset[2] + padding.right,
                rx_inset[3] + padding.left,
            ];
            let ry_inset = [
                ry_inset[0] + padding.top,
                ry_inset[1] + padding.top,
                ry_inset[2] + padding.bottom,
                ry_inset[3] + padding.bottom,
            ];
            let mut radii = [[0.0_f64; 2]; 4];
            for index in 0..4 {
                let rx = outer[index][0] - rx_inset[index];
                let ry = outer[index][1] - ry_inset[index];
                if rx > 0.0 && ry > 0.0 {
                    radii[index] = [rx, ry];
                }
            }
            normalize_radii(&mut radii, content_rect.w, content_rect.h);
            radii
        }
        ShapeBox::HalfBorderBox => {
            let mut radii = [[0.0_f64; 2]; 4];
            for index in 0..4 {
                let rx = outer[index][0] - rx_inset[index] * 0.5;
                let ry = outer[index][1] - ry_inset[index] * 0.5;
                if rx > 0.0 && ry > 0.0 {
                    radii[index] = [rx, ry];
                }
            }
            normalize_radii(&mut radii, half_border_rect.w, half_border_rect.h);
            radii
        }
        ShapeBox::MarginBox => {
            let h_margin = [
                box_.margins.left,
                box_.margins.right,
                box_.margins.right,
                box_.margins.left,
            ];
            let v_margin = [
                box_.margins.top,
                box_.margins.top,
                box_.margins.bottom,
                box_.margins.bottom,
            ];
            let mut radii = [[0.0_f64; 2]; 4];
            for index in 0..4 {
                let rx = expand_radius(outer[index][0], h_margin[index]);
                let ry = expand_radius(outer[index][1], v_margin[index]);
                if rx > 0.0 && ry > 0.0 {
                    radii[index] = [rx, ry];
                }
            }
            normalize_radii(&mut radii, margin_rect.w, margin_rect.h);
            radii
        }
    };
    if matches!(shape_box, ShapeBox::BorderBox) {
        normalize_radii(&mut radii, border_rect.w, border_rect.h);
    }
    radii
}

fn resolve_position_axis(
    style: &ComputedStyle,
    used: &UsedStyle,
    axis: &PositionAxis,
    origin: f64,
    extent: f64,
) -> Option<f64> {
    let offset = resolve_lp(style, used, &axis.offset, extent)?;
    Some(if axis.from_end {
        origin + extent - offset
    } else {
        origin + offset
    })
}

fn resolve_position(
    style: &ComputedStyle,
    used: &UsedStyle,
    position: &ShapePosition,
    reference: ShapeRect,
) -> Option<(f64, f64)> {
    let x = resolve_position_axis(style, used, &position.x, reference.x, reference.w)?;
    let y = resolve_position_axis(style, used, &position.y, reference.y, reference.h)?;
    Some((x, y))
}

fn circle_extent_radius(extent: RadialExtent, w: f64, h: f64, cx: f64, cy: f64) -> f64 {
    let left = cx;
    let right = w - cx;
    let top = cy;
    let bottom = h - cy;
    let corners = [
        left.hypot(top),
        right.hypot(top),
        left.hypot(bottom),
        right.hypot(bottom),
    ];
    let value = match extent {
        RadialExtent::ClosestSide => left.min(right).min(top).min(bottom),
        RadialExtent::FarthestSide => left.max(right).max(top).max(bottom),
        RadialExtent::ClosestCorner => corners.iter().copied().fold(f64::INFINITY, f64::min),
        RadialExtent::FarthestCorner => corners.iter().copied().fold(0.0, f64::max),
    };
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn ellipse_extent_axis(
    extent: RadialExtent,
    is_x: bool,
    w: f64,
    h: f64,
    cx: f64,
    cy: f64,
) -> Option<f64> {
    let left = cx;
    let right = w - cx;
    let top = cy;
    let bottom = h - cy;
    let value = match extent {
        RadialExtent::ClosestSide => {
            if is_x {
                left.min(right)
            } else {
                top.min(bottom)
            }
        }
        RadialExtent::FarthestSide => {
            if is_x {
                left.max(right)
            } else {
                top.max(bottom)
            }
        }
        RadialExtent::ClosestCorner | RadialExtent::FarthestCorner => {
            let closest = matches!(extent, RadialExtent::ClosestCorner);
            let base_rx = if closest {
                left.min(right).max(0.0)
            } else {
                left.max(right).max(0.0)
            };
            let base_ry = if closest {
                top.min(bottom).max(0.0)
            } else {
                top.max(bottom).max(0.0)
            };
            if base_rx <= 0.0 || base_ry <= 0.0 {
                return Some(0.0);
            }
            let corners = [(cx, cy), (w - cx, cy), (cx, h - cy), (w - cx, h - cy)];
            let mut factor = if closest { f64::INFINITY } else { 0.0 };
            for (dx, dy) in corners {
                let ratio = ((dx / base_rx).powi(2) + (dy / base_ry).powi(2)).sqrt();
                if closest {
                    factor = factor.min(ratio);
                } else {
                    factor = factor.max(ratio);
                }
            }
            let base = if is_x { base_rx } else { base_ry };
            base * factor
        }
    };
    value.is_finite().then_some(value.max(0.0))
}

fn resolve_basic_shape(
    basic: &BasicShape,
    reference: ShapeRect,
    style: &ComputedStyle,
    used: &UsedStyle,
) -> Option<ShapeGeometry> {
    match basic {
        BasicShape::Circle { radius, center } => {
            let (cx, cy) = resolve_position(style, used, center, reference)?;
            let r = match radius {
                ShapeRadius::LengthPercentage(lp) => {
                    let basis =
                        (reference.w * reference.w + reference.h * reference.h).sqrt() / SQRT_2;
                    resolve_lp(style, used, lp, basis)?.max(0.0)
                }
                ShapeRadius::Extent(extent) => circle_extent_radius(
                    *extent,
                    reference.w,
                    reference.h,
                    cx - reference.x,
                    cy - reference.y,
                ),
            };
            Some(ShapeGeometry::Circle { cx, cy, r })
        }
        BasicShape::Ellipse { rx, ry, center } => {
            let (cx, cy) = resolve_position(style, used, center, reference)?;
            let local_cx = cx - reference.x;
            let local_cy = cy - reference.y;
            let rx_value = match rx {
                ShapeRadius::LengthPercentage(lp) => {
                    resolve_lp(style, used, lp, reference.w)?.max(0.0)
                }
                ShapeRadius::Extent(extent) => ellipse_extent_axis(
                    *extent,
                    true,
                    reference.w,
                    reference.h,
                    local_cx,
                    local_cy,
                )?,
            };
            let ry_value = match ry {
                ShapeRadius::LengthPercentage(lp) => {
                    resolve_lp(style, used, lp, reference.h)?.max(0.0)
                }
                ShapeRadius::Extent(extent) => ellipse_extent_axis(
                    *extent,
                    false,
                    reference.w,
                    reference.h,
                    local_cx,
                    local_cy,
                )?,
            };
            Some(ShapeGeometry::Ellipse {
                cx,
                cy,
                rx: rx_value,
                ry: ry_value,
            })
        }
        BasicShape::Polygon { vertices, .. } => {
            let mut points = Vec::with_capacity(vertices.len());
            for (x_lp, y_lp) in vertices {
                let x = resolve_lp(style, used, x_lp, reference.w)?;
                let y = resolve_lp(style, used, y_lp, reference.h)?;
                points.push((reference.x + x, reference.y + y));
            }
            Some(ShapeGeometry::Polygon { vertices: points })
        }
        BasicShape::Inset {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let mut top_px = resolve_lp(style, used, top, reference.h)?;
            let mut bottom_px = resolve_lp(style, used, bottom, reference.h)?;
            (top_px, bottom_px) = reduce_insets(top_px, bottom_px, reference.h);
            let mut right_px = resolve_lp(style, used, right, reference.w)?;
            let mut left_px = resolve_lp(style, used, left, reference.w)?;
            (left_px, right_px) = reduce_insets(left_px, right_px, reference.w);
            let rect = ShapeRect {
                x: reference.x + left_px,
                y: reference.y + top_px,
                w: (reference.w - left_px - right_px).max(0.0),
                h: (reference.h - top_px - bottom_px).max(0.0),
            };
            let radii = resolve_shape_radii(style, used, radius.as_ref(), rect);
            Some(ShapeGeometry::RoundedRect { rect, radii })
        }
        BasicShape::Rect {
            top,
            right,
            bottom,
            left,
            radius,
        } => {
            let left_px = match left {
                RectEdge::Auto => 0.0,
                RectEdge::LengthPercentage(lp) => resolve_lp(style, used, lp, reference.w)?,
            };
            let top_px = match top {
                RectEdge::Auto => 0.0,
                RectEdge::LengthPercentage(lp) => resolve_lp(style, used, lp, reference.h)?,
            };
            let right_px = match right {
                RectEdge::Auto => reference.w,
                RectEdge::LengthPercentage(lp) => resolve_lp(style, used, lp, reference.w)?,
            };
            let bottom_px = match bottom {
                RectEdge::Auto => reference.h,
                RectEdge::LengthPercentage(lp) => resolve_lp(style, used, lp, reference.h)?,
            };
            let right_px = right_px.max(left_px);
            let bottom_px = bottom_px.max(top_px);
            let rect = ShapeRect {
                x: reference.x + left_px,
                y: reference.y + top_px,
                w: (right_px - left_px).max(0.0),
                h: (bottom_px - top_px).max(0.0),
            };
            let radii = resolve_shape_radii(style, used, radius.as_ref(), rect);
            Some(ShapeGeometry::RoundedRect { rect, radii })
        }
        BasicShape::Xywh {
            x,
            y,
            width,
            height,
            radius,
        } => {
            let x_px = resolve_lp(style, used, x, reference.w)?;
            let y_px = resolve_lp(style, used, y, reference.h)?;
            let w_px = resolve_lp(style, used, width, reference.w)?.max(0.0);
            let h_px = resolve_lp(style, used, height, reference.h)?.max(0.0);
            let rect = ShapeRect {
                x: reference.x + x_px,
                y: reference.y + y_px,
                w: w_px,
                h: h_px,
            };
            let radii = resolve_shape_radii(style, used, radius.as_ref(), rect);
            Some(ShapeGeometry::RoundedRect { rect, radii })
        }
        BasicShape::Path { commands, .. } => {
            let vertices = flatten_path_commands(commands, reference, style, used)?;
            Some(ShapeGeometry::Polygon { vertices })
        }
    }
}

fn resolve_coord(
    lp: &LengthPercentage,
    origin: f64,
    basis: f64,
    style: &ComputedStyle,
    used: &UsedStyle,
) -> Option<f64> {
    resolve_lp(style, used, lp, basis).map(|value| origin + value)
}

#[allow(clippy::too_many_arguments)]
fn flatten_cubic(
    p0: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p3: (f64, f64),
    out: &mut Vec<(f64, f64)>,
) {
    const STEPS: usize = 32;
    for index in 1..=STEPS {
        let t = index as f64 / STEPS as f64;
        let mt = 1.0 - t;
        let w0 = mt * mt * mt;
        let w1 = 3.0 * mt * mt * t;
        let w2 = 3.0 * mt * t * t;
        let w3 = t * t * t;
        out.push((
            w0 * p0.0 + w1 * c1.0 + w2 * c2.0 + w3 * p3.0,
            w0 * p0.1 + w1 * c1.1 + w2 * c2.1 + w3 * p3.1,
        ));
    }
}

fn flatten_quad(p0: (f64, f64), c: (f64, f64), p2: (f64, f64), out: &mut Vec<(f64, f64)>) {
    const STEPS: usize = 24;
    for index in 1..=STEPS {
        let t = index as f64 / STEPS as f64;
        let mt = 1.0 - t;
        out.push((
            mt * mt * p0.0 + 2.0 * mt * t * c.0 + t * t * p2.0,
            mt * mt * p0.1 + 2.0 * mt * t * c.1 + t * t * p2.1,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    start: (f64, f64),
    end: (f64, f64),
    rx: f64,
    ry: f64,
    rotation_deg: f64,
    large: bool,
    sweep: bool,
    out: &mut Vec<(f64, f64)>,
) {
    let mut rx = rx.abs();
    let mut ry = ry.abs();
    if rx <= 1e-9
        || ry <= 1e-9
        || (start.0 - end.0).abs() <= 1e-12 && (start.1 - end.1).abs() <= 1e-12
    {
        out.push(end);
        return;
    }
    let phi = rotation_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx = (start.0 - end.0) * 0.5;
    let dy = (start.1 - end.1) * 0.5;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry);
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let numerator = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let denominator = rx2 * y1p2 + ry2 * x1p2;
    let sign = if large == sweep { -1.0 } else { 1.0 };
    let coefficient = if denominator > 0.0 {
        sign * (numerator / denominator).sqrt()
    } else {
        0.0
    };
    let cxp = coefficient * (rx * y1p / ry);
    let cyp = coefficient * (-ry * x1p / rx);
    let cx = cos_phi * cxp - sin_phi * cyp + (start.0 + end.0) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (start.1 + end.1) * 0.5;
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| {
        let cross = ux * vy - uy * vx;
        let dot = ux * vx + uy * vy;
        cross.atan2(dot)
    };
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut delta = angle(ux, uy, vx, vy);
    if !sweep && delta > 0.0 {
        delta -= std::f64::consts::TAU;
    } else if sweep && delta < 0.0 {
        delta += std::f64::consts::TAU;
    }
    let steps = ((delta.abs() / (std::f64::consts::PI / 16.0)).ceil() as usize).max(4);
    for index in 1..=steps {
        let theta = theta1 + delta * (index as f64 / steps as f64);
        let (sin_theta, cos_theta) = theta.sin_cos();
        let x = cos_phi * rx * cos_theta - sin_phi * ry * sin_theta + cx;
        let y = sin_phi * rx * cos_theta + cos_phi * ry * sin_theta + cy;
        out.push((x, y));
    }
}

fn flatten_path_commands(
    commands: &[PathCommand],
    reference: ShapeRect,
    style: &ComputedStyle,
    used: &UsedStyle,
) -> Option<Vec<(f64, f64)>> {
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut current = (0.0_f64, 0.0_f64);
    let mut subpath_start = (0.0_f64, 0.0_f64);
    let mut previous_cubic: Option<(f64, f64)> = None;
    let mut previous_quad: Option<(f64, f64)> = None;
    let resolve_pair = |x: &LengthPercentage,
                        y: &LengthPercentage,
                        relative: bool,
                        current: (f64, f64)|
     -> Option<(f64, f64)> {
        let x = resolve_coord(
            x,
            if relative { 0.0 } else { reference.x },
            reference.w,
            style,
            used,
        )?;
        let y = resolve_coord(
            y,
            if relative { 0.0 } else { reference.y },
            reference.h,
            style,
            used,
        )?;
        Some(if relative {
            (current.0 + x, current.1 + y)
        } else {
            (x, y)
        })
    };
    for command in commands {
        match command {
            PathCommand::MoveTo { x, y, relative } => {
                let point = resolve_pair(x, y, *relative, current)?;
                current = point;
                subpath_start = point;
                points.push(point);
                previous_cubic = None;
                previous_quad = None;
            }
            PathCommand::LineTo { x, y, relative } => {
                let point = resolve_pair(x, y, *relative, current)?;
                current = point;
                points.push(point);
                previous_cubic = None;
                previous_quad = None;
            }
            PathCommand::HLineTo { x, relative } => {
                let value = resolve_coord(
                    x,
                    if *relative { 0.0 } else { reference.x },
                    reference.w,
                    style,
                    used,
                )?;
                current.0 = if *relative { current.0 + value } else { value };
                points.push(current);
                previous_cubic = None;
                previous_quad = None;
            }
            PathCommand::VLineTo { y, relative } => {
                let value = resolve_coord(
                    y,
                    if *relative { 0.0 } else { reference.y },
                    reference.h,
                    style,
                    used,
                )?;
                current.1 = if *relative { current.1 + value } else { value };
                points.push(current);
                previous_cubic = None;
                previous_quad = None;
            }
            PathCommand::CubicTo {
                c1,
                c2,
                x,
                y,
                relative,
            } => {
                let end = resolve_pair(x, y, *relative, current)?;
                let (c1x, c1y) = resolve_pair(&c1.0, &c1.1, false, current)?;
                let (c2x, c2y) = resolve_pair(&c2.0, &c2.1, false, current)?;
                flatten_cubic(current, (c1x, c1y), (c2x, c2y), end, &mut points);
                previous_cubic = Some((c2x, c2y));
                previous_quad = None;
                current = end;
            }
            PathCommand::QuadTo { c, x, y, relative } => {
                let end = resolve_pair(x, y, *relative, current)?;
                let (cx, cy) = resolve_pair(&c.0, &c.1, false, current)?;
                flatten_quad(current, (cx, cy), end, &mut points);
                previous_quad = Some((cx, cy));
                previous_cubic = None;
                current = end;
            }
            PathCommand::ArcTo {
                rx,
                ry,
                rotation_deg,
                large,
                sweep,
                x,
                y,
                relative,
            } => {
                let end = resolve_pair(x, y, *relative, current)?;
                let rx = resolve_lp(style, used, rx, reference.w)?.abs();
                let ry = resolve_lp(style, used, ry, reference.h)?.abs();
                flatten_arc(
                    current,
                    end,
                    rx,
                    ry,
                    *rotation_deg,
                    *large,
                    *sweep,
                    &mut points,
                );
                previous_cubic = None;
                previous_quad = None;
                current = end;
            }
            PathCommand::Close => {
                if (current.0 - subpath_start.0).abs() > 1e-12
                    || (current.1 - subpath_start.1).abs() > 1e-12
                {
                    points.push(subpath_start);
                    current = subpath_start;
                }
                previous_cubic = None;
                previous_quad = None;
            }
        }
    }
    let _ = (previous_cubic, previous_quad);
    (!points.is_empty()).then_some(points)
}

fn reduce_insets(first: f64, second: f64, extent: f64) -> (f64, f64) {
    let sum = first + second;
    if sum > extent && sum > 0.0 {
        let factor = extent / sum;
        (first * factor, second * factor)
    } else {
        (first, second)
    }
}

fn resolve_shape_radii(
    style: &ComputedStyle,
    used: &UsedStyle,
    radius: Option<&ae_css::shape::BorderRadius>,
    rect: ShapeRect,
) -> [[f64; 2]; 4] {
    let Some(radius) = radius else {
        return [[0.0, 0.0]; 4];
    };
    let mut radii = [[0.0_f64; 2]; 4];
    for index in 0..4 {
        let rx = resolve_lp(style, used, &radius.horizontal[index], rect.w)
            .unwrap_or(0.0)
            .max(0.0);
        let ry = resolve_lp(style, used, &radius.vertical[index], rect.h)
            .unwrap_or(0.0)
            .max(0.0);
        if rx > 0.0 && ry > 0.0 {
            radii[index] = [rx, ry];
        }
    }
    normalize_radii(&mut radii, rect.w, rect.h);
    radii
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> ShapeRect {
        ShapeRect { x, y, w, h }
    }

    #[test]
    fn circle_band_projection_matches_circle_equation() {
        let area = FloatArea {
            clip: rect(0.0, 0.0, 100.0, 100.0),
            geometry: ShapeGeometry::Circle {
                cx: 0.0,
                cy: 0.0,
                r: 70.710_678,
            },
            margin: 0.0,
        };
        let right = area.right_extent(50.0, 66.0).unwrap_or(f64::NAN);
        assert!((right - 50.0).abs() < 1e-4, "right extent {right}");
        assert_eq!(area.right_extent(71.0, 90.0), None);
    }

    #[test]
    fn polygon_band_projection_wraps_triangle_and_honours_margin() {
        let area = FloatArea {
            clip: rect(0.0, 0.0, 100.0, 100.0),
            geometry: ShapeGeometry::Polygon {
                vertices: vec![(0.0, 0.0), (100.0, 0.0), (0.0, 100.0)],
            },
            margin: 0.0,
        };
        let right = area.right_extent(20.0, 30.0).unwrap_or(f64::NAN);
        assert!((right - 80.0).abs() < 1e-4, "right extent {right}");
        let area_margin = FloatArea {
            clip: rect(0.0, 0.0, 100.0, 100.0),
            geometry: area.geometry.clone(),
            margin: 10.0,
        };
        let right = area_margin.right_extent(20.0, 30.0).unwrap_or(f64::NAN);
        assert!((right - 94.142).abs() < 0.01, "right extent {right}");
    }

    #[test]
    fn rounded_rect_band_projection_follows_corner_arc() {
        let area = FloatArea {
            clip: rect(0.0, 0.0, 100.0, 100.0),
            geometry: ShapeGeometry::RoundedRect {
                rect: rect(0.0, 0.0, 100.0, 100.0),
                radii: [[0.0, 0.0], [0.0, 0.0], [20.0, 20.0], [0.0, 0.0]],
            },
            margin: 0.0,
        };
        let right = area.right_extent(90.0, 100.0).unwrap_or(f64::NAN);
        assert!((right - 97.3205).abs() < 0.01, "right extent {right}");
    }

    #[test]
    fn shape_margin_tangent_band_uses_only_interior_contour() {
        // The expanded top arm of this concave polygon is tangent to the
        // band's top edge at y = 60. CSS 2.2 §9.5 does not shorten a line box
        // that only touches the float boundary, so the left extent comes from
        // the right column (100 - 20 = 80), not the tangent point (0).
        let area = FloatArea {
            clip: rect(0.0, 0.0, 140.0, 120.0),
            geometry: ShapeGeometry::Polygon {
                vertices: vec![
                    (0.0, 0.0),
                    (140.0, 0.0),
                    (140.0, 120.0),
                    (60.0, 120.0),
                    (60.0, 100.0),
                    (100.0, 100.0),
                    (100.0, 40.0),
                    (0.0, 40.0),
                ],
            },
            margin: 20.0,
        };
        let left = area.left_extent(60.0, 80.0).unwrap_or(f64::NAN);
        assert!((left - 80.0).abs() < 1e-4, "left extent {left}");
    }

    #[test]
    fn zero_radius_ellipse_is_an_empty_float_area() {
        let area = FloatArea {
            clip: rect(0.0, 0.0, 100.0, 100.0),
            geometry: ShapeGeometry::Ellipse {
                cx: 50.0,
                cy: 50.0,
                rx: 0.0,
                ry: 0.0,
            },
            margin: 0.0,
        };
        assert_eq!(area.right_extent(0.0, 20.0), None);
    }
}
