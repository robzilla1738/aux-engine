//! Vector path representation and deterministic curve flattening.
//!
//! Spec: SVG 2 §9 (paths); HTML Canvas 2D Context §10 (path construction and
//! fill rules); PDF 32000-1:2008 §8.5.2 (Bezier curve geometry).

use crate::RasterError;
use crate::geometry::{AffineTransform, Point, Rect};

const MAX_FLATTEN_DEPTH: u32 = 24;
const MAX_FLATTENED_SEGMENTS: usize = 1_048_576;

/// Fill rule used for closed vector paths.
///
/// Spec: SVG 2 §9.4.3 (`fill-rule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FillRule {
    /// Non-zero winding number fill.
    NonZero,
    /// Even-odd crossing parity fill.
    EvenOdd,
}

/// One path command in device-independent user space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCommand {
    /// Begin a new subpath.
    MoveTo(Point),
    /// Straight line to an endpoint.
    LineTo(Point),
    /// Quadratic Bezier with one control point and an endpoint.
    QuadTo {
        /// Quadratic control point.
        control: Point,
        /// Segment endpoint.
        end: Point,
    },
    /// Cubic Bezier with two control points and an endpoint.
    CubicTo {
        /// First cubic control point.
        control1: Point,
        /// Second cubic control point.
        control2: Point,
        /// Segment endpoint.
        end: Point,
    },
    /// Close current subpath with a straight line back to its start.
    Close,
}

/// Immutable vector path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    commands: Vec<PathCommand>,
}

impl Path {
    /// Starts building an empty path.
    #[must_use]
    pub fn builder() -> PathBuilder {
        PathBuilder::new()
    }

    /// Ordered path commands.
    #[must_use]
    pub fn commands(&self) -> &[PathCommand] {
        &self.commands
    }

    /// Returns true if no drawing commands exist.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Applies an affine transform to every coordinate.
    #[must_use]
    pub fn transformed(&self, transform: AffineTransform) -> Self {
        self.map_points(|point| transform.transform_point(point))
    }

    /// Applies `map_point` to every coordinate.
    pub(crate) fn map_points(&self, map_point: impl Fn(Point) -> Point) -> Self {
        let commands = self
            .commands
            .iter()
            .map(|command| match *command {
                PathCommand::MoveTo(p) => PathCommand::MoveTo(map_point(p)),
                PathCommand::LineTo(p) => PathCommand::LineTo(map_point(p)),
                PathCommand::QuadTo { control, end } => PathCommand::QuadTo {
                    control: map_point(control),
                    end: map_point(end),
                },
                PathCommand::CubicTo {
                    control1,
                    control2,
                    end,
                } => PathCommand::CubicTo {
                    control1: map_point(control1),
                    control2: map_point(control2),
                    end: map_point(end),
                },
                PathCommand::Close => PathCommand::Close,
            })
            .collect();
        Self { commands }
    }

    /// Deterministically flattens all curves into line segments.
    ///
    /// The subdivision order is fixed and uses ordinary binary32 operations without
    /// fused multiply-add, making output bit-identical across supported CPUs.
    ///
    /// # Errors
    /// Returns [`RasterError::Validation`] if flattening exceeds the defensive
    /// bounded-allocation limit for untrusted content.
    pub fn flatten(&self, tolerance: f32) -> Result<Vec<LineSegment>, RasterError> {
        if !tolerance.is_finite() || tolerance <= 0.0 {
            return Err(RasterError::Validation(
                "path flattening tolerance must be finite and positive".into(),
            ));
        }
        let mut out = Vec::new();
        let mut current = Point::default();
        let mut subpath_start = Point::default();
        let mut has_current = false;
        for command in &self.commands {
            match *command {
                PathCommand::MoveTo(point) => {
                    if has_current && !same_point(current, subpath_start) {
                        push_segment(&mut out, current, subpath_start)?;
                    }
                    current = point;
                    subpath_start = point;
                    has_current = true;
                }
                PathCommand::LineTo(end) => {
                    if has_current {
                        push_segment(&mut out, current, end)?;
                        current = end;
                    }
                }
                PathCommand::QuadTo { control, end } => {
                    if has_current {
                        flatten_quad(current, control, end, tolerance, 0, &mut out)?;
                        current = end;
                    }
                }
                PathCommand::CubicTo {
                    control1,
                    control2,
                    end,
                } => {
                    if has_current {
                        flatten_cubic(current, control1, control2, end, tolerance, 0, &mut out)?;
                        current = end;
                    }
                }
                PathCommand::Close => {
                    if has_current && !same_point(current, subpath_start) {
                        push_segment(&mut out, current, subpath_start)?;
                        current = subpath_start;
                    }
                }
            }
        }
        if has_current && !same_point(current, subpath_start) {
            push_segment(&mut out, current, subpath_start)?;
        }
        Ok(out)
    }

    /// Conservative bounds of all control and endpoint coordinates.
    #[must_use]
    pub fn control_bounds(&self) -> Option<Rect> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any = false;
        let mut include = |p: Point| {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
            any = true;
        };
        for command in &self.commands {
            match *command {
                PathCommand::MoveTo(p) | PathCommand::LineTo(p) => include(p),
                PathCommand::QuadTo { control, end } => {
                    include(control);
                    include(end);
                }
                PathCommand::CubicTo {
                    control1,
                    control2,
                    end,
                } => {
                    include(control1);
                    include(control2);
                    include(end);
                }
                PathCommand::Close => {}
            }
        }
        any.then_some(Rect {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        })
    }
}

/// Mutable validated path builder.
#[derive(Debug, Default)]
pub struct PathBuilder {
    commands: Vec<PathCommand>,
}

impl PathBuilder {
    /// Creates an empty builder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    /// Adds a move command.
    ///
    /// # Errors
    /// Returns validation errors for non-finite coordinates.
    pub fn move_to(&mut self, x: f32, y: f32) -> Result<(), RasterError> {
        self.commands.push(PathCommand::MoveTo(Point::new(x, y)?));
        Ok(())
    }

    /// Adds a line command.
    ///
    /// # Errors
    /// Returns validation errors for non-finite coordinates.
    pub fn line_to(&mut self, x: f32, y: f32) -> Result<(), RasterError> {
        self.commands.push(PathCommand::LineTo(Point::new(x, y)?));
        Ok(())
    }

    /// Adds a quadratic Bezier command.
    ///
    /// # Errors
    /// Returns validation errors for non-finite coordinates.
    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) -> Result<(), RasterError> {
        self.commands.push(PathCommand::QuadTo {
            control: Point::new(cx, cy)?,
            end: Point::new(x, y)?,
        });
        Ok(())
    }

    /// Adds a cubic Bezier command.
    ///
    /// # Errors
    /// Returns validation errors for non-finite coordinates.
    pub fn cubic_to(
        &mut self,
        c1x: f32,
        c1y: f32,
        c2x: f32,
        c2y: f32,
        x: f32,
        y: f32,
    ) -> Result<(), RasterError> {
        self.commands.push(PathCommand::CubicTo {
            control1: Point::new(c1x, c1y)?,
            control2: Point::new(c2x, c2y)?,
            end: Point::new(x, y)?,
        });
        Ok(())
    }

    /// Closes the current subpath.
    pub fn close(&mut self) {
        self.commands.push(PathCommand::Close);
    }

    /// Finishes the immutable path.
    #[must_use]
    pub fn finish(self) -> Path {
        Path {
            commands: self.commands,
        }
    }
}

/// Deterministic flattened line segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineSegment {
    /// Start point.
    pub from: Point,
    /// End point.
    pub to: Point,
}

fn same_point(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= f32::EPSILON && (a.y - b.y).abs() <= f32::EPSILON
}

fn push_segment(out: &mut Vec<LineSegment>, from: Point, to: Point) -> Result<(), RasterError> {
    if same_point(from, to) {
        return Ok(());
    }
    if out.len() >= MAX_FLATTENED_SEGMENTS {
        return Err(RasterError::Validation(
            "path flattening exceeded bounded segment budget".into(),
        ));
    }
    out.push(LineSegment { from, to });
    Ok(())
}

fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: a.x.midpoint(b.x),
        y: a.y.midpoint(b.y),
    }
}

fn distance_sq(point: Point, line_from: Point, line_to: Point) -> f32 {
    let dx = line_to.x - line_from.x;
    let dy = line_to.y - line_from.y;
    let len_sq = (dx * dx) + (dy * dy);
    if len_sq == 0.0 {
        let px = point.x - line_from.x;
        let py = point.y - line_from.y;
        return (px * px) + (py * py);
    }
    let cross = ((point.x - line_from.x) * dy) - ((point.y - line_from.y) * dx);
    (cross * cross) / len_sq
}

#[allow(clippy::similar_names)]
fn flatten_quad(
    p0: Point,
    p1: Point,
    p2: Point,
    tolerance: f32,
    depth: u32,
    out: &mut Vec<LineSegment>,
) -> Result<(), RasterError> {
    let flat = distance_sq(p1, p0, p2) <= tolerance * tolerance;
    if flat || depth >= MAX_FLATTEN_DEPTH {
        return push_segment(out, p0, p2);
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let p012 = midpoint(p01, p12);
    flatten_quad(p0, p01, p012, tolerance, depth + 1, out)?;
    flatten_quad(p012, p12, p2, tolerance, depth + 1, out)
}

#[allow(clippy::similar_names)]
fn flatten_cubic(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tolerance: f32,
    depth: u32,
    out: &mut Vec<LineSegment>,
) -> Result<(), RasterError> {
    let flat = distance_sq(p1, p0, p3).max(distance_sq(p2, p0, p3)) <= tolerance * tolerance;
    if flat || depth >= MAX_FLATTEN_DEPTH {
        return push_segment(out, p0, p3);
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let p23 = midpoint(p2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let p0123 = midpoint(p012, p123);
    flatten_cubic(p0, p01, p012, p0123, tolerance, depth + 1, out)?;
    flatten_cubic(p0123, p123, p23, p3, tolerance, depth + 1, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_cubic_deterministically() -> Result<(), RasterError> {
        let mut builder = Path::builder();
        builder.move_to(0.0, 0.0)?;
        builder.cubic_to(10.0, 0.0, 10.0, 10.0, 20.0, 10.0)?;
        let path = builder.finish();
        let first = path.flatten(0.125)?;
        let second = path.flatten(0.125)?;
        assert_eq!(first, second);
        assert!(first.len() > 2);
        assert_eq!(
            first.first().map(|s| s.from),
            Some(Point { x: 0.0, y: 0.0 })
        );
        Ok(())
    }
}
