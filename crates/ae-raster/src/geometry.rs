//! Deterministic two-dimensional geometry primitives.
//!
//! Spec: CSS Transforms Module Level 1 §5 (2D transformation matrices);
//! SVG 2 §8.2 (equivalent affine transform representation).

use crate::RasterError;

/// Two-dimensional point in CSS pixel space.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: f32,
    /// Vertical coordinate.
    pub y: f32,
}

impl Point {
    /// Creates a point after finite validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] for non-finite coordinates.
    pub fn new(x: f32, y: f32) -> Result<Self, RasterError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(RasterError::Validation(
                "point coordinates must be finite".into(),
            ));
        }
        Ok(Self { x, y })
    }
}

/// Two-dimensional size.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Size {
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// Axis-aligned rectangle represented by minimum and maximum edges.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x0: f32,
    /// Top edge.
    pub y0: f32,
    /// Right edge.
    pub x1: f32,
    /// Bottom edge.
    pub y1: f32,
}

impl Rect {
    /// Creates a normalized rectangle after finite validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] for non-finite or inverted edges.
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Result<Self, RasterError> {
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
            return Err(RasterError::Validation("rect edges must be finite".into()));
        }
        if x1 < x0 || y1 < y0 {
            return Err(RasterError::Validation(
                "rect max edges must not precede min edges".into(),
            ));
        }
        Ok(Self { x0, y0, x1, y1 })
    }

    /// Creates a rectangle from origin and size.
    ///
    /// # Errors
    /// Returns validation errors for non-finite or negative values.
    pub fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Result<Self, RasterError> {
        if width < 0.0 || height < 0.0 {
            return Err(RasterError::Validation(
                "rect width/height must be non-negative".into(),
            ));
        }
        Self::new(x, y, x + width, y + height)
    }

    /// Width.
    #[must_use]
    pub fn width(self) -> f32 {
        self.x1 - self.x0
    }

    /// Height.
    #[must_use]
    pub fn height(self) -> f32 {
        self.y1 - self.y0
    }

    /// Returns true when the rectangle has zero area.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// Intersection or `None` if disjoint.
    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1);
        let y1 = self.y1.min(other.y1);
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    /// Returns whether `point` lies inside using CSS/SVG half-open edge semantics.
    #[must_use]
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x0 && point.x < self.x1 && point.y >= self.y0 && point.y < self.y1
    }

    /// Snaps both axes of the rectangle onto the device pixel grid.
    ///
    /// Axis-aligned boxes that carry a flat paint (backgrounds, border and
    /// outline rectangles, gradient boxes) are not antialiased by browsers: the
    /// layout box edges move to the nearest device pixel boundary, halves round
    /// toward the larger coordinate (`floor(edge + 0.5)`), and the box then
    /// covers whole pixels only. That keeps two stacked or abutting boxes from
    /// disagreeing about a shared partial row, and it is what makes a
    /// translucent color paint exactly like its pre-composited opaque
    /// equivalent. Filled vector paths and rounded corners keep the analytic
    /// coverage path instead.
    ///
    /// A non-empty axis never collapses: when both edges round onto the same
    /// boundary the far edge is pushed one pixel past the near edge, so a
    /// sub-pixel border or a squeezed box still paints a pixel row/column
    /// instead of vanishing. Adjacent boxes that share an edge round it
    /// identically, so snapping introduces no seam between them.
    ///
    /// Spec: CSS Backgrounds 3 §2.4 (the background is painted over the
    /// padding box, whose device-pixel edges are snapped); CSS 2.2 §17.5.1
    /// (touching table cell edges tile the table layer).
    #[must_use]
    pub fn pixel_snap(self) -> Self {
        let (x0, x1) = snap_axis(self.x0, self.x1);
        let (y0, y1) = snap_axis(self.y0, self.y1);
        Self { x0, y0, x1, y1 }
    }

    /// Integer pixel bounding box for conservative rasterization.
    #[must_use]
    pub fn pixel_bounds(self, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let scene = Self {
            x0: 0.0,
            y0: 0.0,
            x1: exact_u32_to_f32(width),
            y1: exact_u32_to_f32(height),
        };
        let clipped = self.intersection(scene)?;
        let x0 = clipped_f32_to_u32(clipped.x0.floor().max(0.0));
        let y0 = clipped_f32_to_u32(clipped.y0.floor().max(0.0));
        let x1 = clipped_f32_to_u32(clipped.x1.ceil().min(exact_u32_to_f32(width)));
        let y1 = clipped_f32_to_u32(clipped.y1.ceil().min(exact_u32_to_f32(height)));
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    }
}

/// Converts an exact pixel index to binary32. Raster surfaces are validated below
/// 2^24 pixels per dimension, so every integer in range is exactly representable.
#[inline]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn exact_u32_to_f32(value: u32) -> f32 {
    value as f32
}

/// Snaps one axis of a box onto pixel boundaries. See [`Rect::pixel_snap`].
#[inline]
fn snap_axis(edge0: f32, edge1: f32) -> (f32, f32) {
    let start = (edge0 + 0.5).floor();
    let mut end = (edge1 + 0.5).floor();
    if end <= start && edge1 > edge0 {
        end = start + 1.0;
    }
    (start, end)
}

/// Converts a nonnegative clipped float pixel coordinate to u32. Call sites clamp
/// into validated scene bounds before conversion.
#[inline]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn clipped_f32_to_u32(value: f32) -> u32 {
    value as u32
}

/// Two-dimensional affine transform.
///
/// Points transform as `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
///
/// Spec: CSS Transforms 1 §5.1 (`matrix(a,b,c,d,e,f)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AffineTransform {
    /// X scale/coefficient.
    pub a: f32,
    /// Y shear/coefficient.
    pub b: f32,
    /// X shear/coefficient.
    pub c: f32,
    /// Y scale/coefficient.
    pub d: f32,
    /// X translation.
    pub e: f32,
    /// Y translation.
    pub f: f32,
}

impl AffineTransform {
    /// Identity transform.
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Creates a transform after finite validation.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if any coefficient is non-finite.
    #[allow(clippy::many_single_char_names)]
    pub fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Result<Self, RasterError> {
        if ![a, b, c, d, e, f].iter().all(|v| v.is_finite()) {
            return Err(RasterError::Validation(
                "transform coefficients must be finite".into(),
            ));
        }
        Ok(Self { a, b, c, d, e, f })
    }

    /// Translation transform.
    #[must_use]
    pub const fn translation(x: f32, y: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: x,
            f: y,
        }
    }

    /// Scale transform.
    #[must_use]
    pub const fn scale(x: f32, y: f32) -> Self {
        Self {
            a: x,
            b: 0.0,
            c: 0.0,
            d: y,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Matrix multiplication (`self` applied after `rhs`).
    ///
    /// Spec: CSS Transforms 1 §6 (matrix multiplication/premultiplication).
    #[must_use]
    pub fn multiply(self, rhs: Self) -> Self {
        Self {
            a: (self.a * rhs.a) + (self.c * rhs.b),
            b: (self.b * rhs.a) + (self.d * rhs.b),
            c: (self.a * rhs.c) + (self.c * rhs.d),
            d: (self.b * rhs.c) + (self.d * rhs.d),
            e: ((self.a * rhs.e) + (self.c * rhs.f)) + self.e,
            f: ((self.b * rhs.e) + (self.d * rhs.f)) + self.f,
        }
    }

    /// Transforms one point without fused multiply-add.
    #[must_use]
    pub fn transform_point(self, point: Point) -> Point {
        Point {
            x: ((self.a * point.x) + (self.c * point.y)) + self.e,
            y: ((self.b * point.x) + (self.d * point.y)) + self.f,
        }
    }

    /// Exact inverse when the determinant is non-zero.
    ///
    /// Spec: CSS Transforms 1 §7 (invertible matrices).
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let det = (self.a * self.d) - (self.b * self.c);
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let inv = 1.0 / det;
        let a = self.d * inv;
        let b = -self.b * inv;
        let c = -self.c * inv;
        let d = self.a * inv;
        Some(Self {
            a,
            b,
            c,
            d,
            e: -((a * self.e) + (c * self.f)),
            f: -((b * self.e) + (d * self.f)),
        })
    }

    /// Conservative axis-aligned bounds of a transformed rectangle.
    #[must_use]
    pub fn transform_rect_bounds(self, rect: Rect) -> Rect {
        let p0 = self.transform_point(Point {
            x: rect.x0,
            y: rect.y0,
        });
        let p1 = self.transform_point(Point {
            x: rect.x1,
            y: rect.y0,
        });
        let p2 = self.transform_point(Point {
            x: rect.x0,
            y: rect.y1,
        });
        let p3 = self.transform_point(Point {
            x: rect.x1,
            y: rect.y1,
        });
        let x0 = p0.x.min(p1.x).min(p2.x).min(p3.x);
        let y0 = p0.y.min(p1.y).min(p2.y).min(p3.y);
        let x1 = p0.x.max(p1.x).max(p2.x).max(p3.x);
        let y1 = p0.y.max(p1.y).max(p2.y).max(p3.y);
        Rect { x0, y0, x1, y1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapped(x0: f32, y0: f32, x1: f32, y1: f32) -> (f32, f32, f32, f32) {
        let rect = Rect::new(x0, y0, x1, y1).unwrap_or_default();
        let snapped = rect.pixel_snap();
        (snapped.x0, snapped.y0, snapped.x1, snapped.y1)
    }

    /// Each edge rounds to its nearest pixel boundary; halves round toward the
    /// larger coordinate. Whole-pixel edges are left exactly where they are.
    #[test]
    fn pixel_snap_rounds_every_edge_to_the_nearest_boundary() {
        assert_eq!(snapped(0.4, 0.49, 9.6, 9.51), (0.0, 0.0, 10.0, 10.0));
        assert_eq!(snapped(1.5, 2.5, 7.51, 8.49), (2.0, 3.0, 8.0, 8.0));
        assert_eq!(snapped(3.0, 4.0, 5.0, 6.0), (3.0, 4.0, 5.0, 6.0));
        assert_eq!(snapped(-2.4, -3.6, -1.0, -1.0), (-2.0, -4.0, -1.0, -1.0));
    }

    /// A non-empty axis that rounds onto one boundary still spans one pixel, so
    /// a hairline border never disappears. An empty axis stays empty.
    #[test]
    fn pixel_snap_keeps_one_pixel_and_leaves_empty_axes_alone() {
        assert_eq!(snapped(4.6, 0.0, 4.7, 1.0), (5.0, 0.0, 6.0, 1.0));
        assert_eq!(snapped(4.1, 0.0, 4.4, 1.0), (4.0, 0.0, 5.0, 1.0));
        assert_eq!(snapped(2.0, 0.0, 2.0, 1.0), (2.0, 0.0, 2.0, 1.0));
    }

    /// A shared fractional edge rounds identically from both sides, so snapped
    /// neighbours tile without a gap or an overlap.
    #[test]
    fn pixel_snap_is_stable_across_abutting_boxes() {
        assert_eq!(snapped(0.0, 0.0, 3.3, 1.0).2, snapped(3.3, 0.0, 6.0, 1.0).0);
        assert_eq!(snapped(0.0, 0.0, 3.8, 1.0).2, snapped(3.8, 0.0, 6.0, 1.0).0);
    }
}
