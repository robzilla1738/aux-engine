//! SVG 2 vector path data, basic shapes, and affine transform parsing.
//!
//! Spec: SVG 2 §8.5 (coordinate system transformations), §9.3 (path data
//! grammar), §10 (basic shapes), and Appendix F.6.5 (elliptical arc
//! parameterization and cubic Bezier conversion).

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::sync::Arc;

use ae_css::color::{Rgba, parse_color_from_values};
use ae_css::parse_component_values_str;

use crate::svg::{
    SvgDraw, SvgLinearGradient, SvgNode, SvgPaint, SvgPreserveAspectRatio, SvgSpread, ViewBox,
    ViewportTransform,
};
use crate::{ConstraintSpace, PhysicalRect, SvgSizing};

const KAPPA: f64 = 0.552_284_749_830_793_6;

/// One cubic-capable path segment in SVG user coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgPathOp {
    /// Start a new subpath at `[x, y]`.
    MoveTo([f64; 2]),
    /// Straight line to `[x, y]`.
    LineTo([f64; 2]),
    /// Quadratic Bezier with control `c` and endpoint `end`.
    QuadTo {
        /// Control point.
        c: [f64; 2],
        /// Endpoint.
        end: [f64; 2],
    },
    /// Cubic Bezier with controls `c1`, `c2` and endpoint `end`.
    CubicTo {
        /// First control point.
        c1: [f64; 2],
        /// Second control point.
        c2: [f64; 2],
        /// Endpoint.
        end: [f64; 2],
    },
    /// Close current subpath back to its start.
    Close,
}

/// SVG `fill-rule` property (SVG 2 §13.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SvgFillRule {
    /// Non-zero winding rule.
    #[default]
    NonZero,
    /// Even-odd parity rule.
    EvenOdd,
}

/// SVG `stroke-linecap` property (SVG 2 §13.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SvgLineCap {
    /// Flat cap flush with endpoint.
    #[default]
    Butt,
    /// Semicircular cap of radius `width / 2`.
    Round,
    /// Rectangular cap extending by `width / 2`.
    Square,
}

/// SVG `stroke-linejoin` property (SVG 2 §13.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SvgLineJoin {
    /// Sharp corner clipped at `miter_limit`.
    #[default]
    Miter,
    /// Circular corner join.
    Round,
    /// Flat beveled corner join.
    Bevel,
}

/// Resolved SVG radial gradient in viewport pixel coordinates.
///
/// Spec: SVG 2 §13.2.3 (`radialGradient`).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgRadialGradient {
    /// Center X in viewport CSS pixels.
    pub cx: f64,
    /// Center Y in viewport CSS pixels.
    pub cy: f64,
    /// Horizontal radius in viewport CSS pixels.
    pub rx: f64,
    /// Vertical radius in viewport CSS pixels.
    pub ry: f64,
    /// Ordered `(offset, sRGB RGBA)` stops.
    pub stops: Vec<(f64, Rgba)>,
    /// Spread method (`pad`, `repeat`, `reflect`).
    pub spread: SvgSpread,
}

/// Internal resolved paint for SVG path fills and strokes.
#[derive(Debug, Clone, PartialEq)]
enum ResolvedPathPaint {
    Standard(SvgPaint),
    Radial(SvgRadialGradient),
}

/// Resolved SVG stroke style (SVG 2 §13.5–§13.7).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgStroke {
    /// Stroke paint (solid or linear gradient; ignored when `radial` is `Some`).
    pub paint: SvgPaint,
    /// Optional radial-gradient stroke paint (SVG 2 §13.2.3).
    pub radial: Option<SvgRadialGradient>,
    /// Stroke width in SVG user units.
    pub width: f64,
    /// Endpoint cap style.
    pub line_cap: SvgLineCap,
    /// Corner join style.
    pub line_join: SvgLineJoin,
    /// Miter ratio limit (`stroke-miterlimit`, initial 4.0).
    pub miter_limit: f64,
    /// Stroke opacity in `0.0..=1.0`.
    pub opacity: f64,
}

/// One filled and/or stroked vector path inside an SVG viewport.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgPathDraw {
    /// Path geometry in the element's local user coordinate system.
    pub ops: Vec<SvgPathOp>,
    /// Optional fill `(paint, fill_rule, fill_opacity)` for solid or linear gradients.
    pub fill: Option<(SvgPaint, SvgFillRule, f64)>,
    /// Optional radial-gradient fill `(gradient, fill_rule, fill_opacity)` (SVG 2 §13.2.3).
    pub radial_fill: Option<(SvgRadialGradient, SvgFillRule, f64)>,
    /// Optional stroke style.
    pub stroke: Option<SvgStroke>,
    /// Cumulative affine matrix `[a, b, c, d, e, f]` mapping local user coords
    /// into CSS-pixel viewport coords (`x' = a*x + c*y + e, y' = b*x + d*y + f`).
    pub transform: [f64; 6],
    /// Optional shared alpha-mask shapes from an ancestor or self SVG `<mask>`
    /// reference (`mask="url(#id)"`, CSS Masking 1 §7). Consecutive draws
    /// sharing the same `Arc` pointer are composited as one masked group.
    pub mask: Option<Arc<[SvgPathDraw]>>,
}

/// Converts a [`ViewportTransform`] into `[a, b, c, d, e, f]`.
#[must_use]
pub const fn svg_viewport_affine(vt: ViewportTransform) -> [f64; 6] {
    [
        vt.scale_x,
        0.0,
        0.0,
        vt.scale_y,
        vt.translate_x,
        vt.translate_y,
    ]
}

/// Multiplies two 2D affine matrices `left * right`.
#[must_use]
pub fn mul_svg_affine(left: [f64; 6], right: [f64; 6]) -> [f64; 6] {
    [
        left[0] * right[0] + left[2] * right[1],
        left[1] * right[0] + left[3] * right[1],
        left[0] * right[2] + left[2] * right[3],
        left[1] * right[2] + left[3] * right[3],
        left[0] * right[4] + left[2] * right[5] + left[4],
        left[1] * right[4] + left[3] * right[5] + left[5],
    ]
}

/// Parses an SVG `transform` attribute list (SVG 2 §8.5).
#[must_use]
pub fn parse_svg_transform(raw: &str) -> Option<[f64; 6]> {
    let mut matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = raw.trim();
    if rest.is_empty() {
        return Some(matrix);
    }
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let after_open = &rest[open + 1..];
        let close = after_open.find(')')?;
        let args = parse_number_list(&after_open[..close])?;
        let next = match name {
            "matrix" if args.len() == 6 => [args[0], args[1], args[2], args[3], args[4], args[5]],
            "translate" if args.len() == 1 => [1.0, 0.0, 0.0, 1.0, args[0], 0.0],
            "translate" if args.len() == 2 => [1.0, 0.0, 0.0, 1.0, args[0], args[1]],
            "scale" if args.len() == 1 => [args[0], 0.0, 0.0, args[0], 0.0, 0.0],
            "scale" if args.len() == 2 => [args[0], 0.0, 0.0, args[1], 0.0, 0.0],
            "rotate" if args.len() == 1 => {
                let (sin, cos) = args[0].to_radians().sin_cos();
                [cos, sin, -sin, cos, 0.0, 0.0]
            }
            "rotate" if args.len() == 3 => {
                let (sin, cos) = args[0].to_radians().sin_cos();
                let (cx, cy) = (args[1], args[2]);
                let tx = cx - cos * cx + sin * cy;
                let ty = cy - sin * cx - cos * cy;
                [cos, sin, -sin, cos, tx, ty]
            }
            "skewX" if args.len() == 1 => [1.0, 0.0, args[0].to_radians().tan(), 1.0, 0.0, 0.0],
            "skewY" if args.len() == 1 => [1.0, args[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            _ => return None,
        };
        matrix = mul_svg_affine(matrix, next);
        rest = after_open[close + 1..].trim_start_matches([',', ' ', '\t', '\r', '\n']);
    }
    Some(matrix)
}

/// Converts a `<circle cx cy r>` into SVG path operations (SVG 2 §10.3).
#[must_use]
pub fn circle_to_svg_ops(cx: f64, cy: f64, r: f64) -> Vec<SvgPathOp> {
    ellipse_to_svg_ops(cx, cy, r, r)
}

/// Converts an `<ellipse cx cy rx ry>` into SVG path operations (SVG 2 §10.4).
#[must_use]
pub fn ellipse_to_svg_ops(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<SvgPathOp> {
    if !(rx > 0.0 && ry > 0.0 && cx.is_finite() && cy.is_finite()) {
        return Vec::new();
    }
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    vec![
        SvgPathOp::MoveTo([cx + rx, cy]),
        SvgPathOp::CubicTo {
            c1: [cx + rx, cy + ky],
            c2: [cx + kx, cy + ry],
            end: [cx, cy + ry],
        },
        SvgPathOp::CubicTo {
            c1: [cx - kx, cy + ry],
            c2: [cx - rx, cy + ky],
            end: [cx - rx, cy],
        },
        SvgPathOp::CubicTo {
            c1: [cx - rx, cy - ky],
            c2: [cx - kx, cy - ry],
            end: [cx, cy - ry],
        },
        SvgPathOp::CubicTo {
            c1: [cx + kx, cy - ry],
            c2: [cx + rx, cy - ky],
            end: [cx + rx, cy],
        },
        SvgPathOp::Close,
    ]
}

/// Converts a `<line x1 y1 x2 y2>` into SVG path operations (SVG 2 §10.5).
#[must_use]
pub fn line_to_svg_ops(x1: f64, y1: f64, x2: f64, y2: f64) -> Vec<SvgPathOp> {
    if ![x1, y1, x2, y2].iter().all(|v| v.is_finite()) {
        return Vec::new();
    }
    vec![SvgPathOp::MoveTo([x1, y1]), SvgPathOp::LineTo([x2, y2])]
}

/// Converts `<polyline>` or `<polygon>` `points` attribute into path operations (SVG 2 §10.6–§10.7).
#[must_use]
pub fn poly_to_svg_ops(points: &str, close: bool) -> Option<Vec<SvgPathOp>> {
    let nums = parse_number_list(points)?;
    if nums.len() < 2 || nums.len() % 2 != 0 {
        return None;
    }
    let mut ops = Vec::with_capacity(nums.len() / 2 + usize::from(close));
    for (idx, &pt) in nums.as_chunks::<2>().0.iter().enumerate() {
        if idx == 0 {
            ops.push(SvgPathOp::MoveTo(pt));
        } else {
            ops.push(SvgPathOp::LineTo(pt));
        }
    }
    if close {
        ops.push(SvgPathOp::Close);
    }
    Some(ops)
}

/// Converts a `<rect x y width height rx ry>` into SVG path operations (SVG 2 §10.2).
#[must_use]
pub fn rect_to_svg_ops(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> Vec<SvgPathOp> {
    if !(w > 0.0 && h > 0.0) {
        return Vec::new();
    }
    let rx = rx.clamp(0.0, w * 0.5);
    let ry = ry.clamp(0.0, h * 0.5);
    if rx == 0.0 && ry == 0.0 {
        return vec![
            SvgPathOp::MoveTo([x, y]),
            SvgPathOp::LineTo([x + w, y]),
            SvgPathOp::LineTo([x + w, y + h]),
            SvgPathOp::LineTo([x, y + h]),
            SvgPathOp::Close,
        ];
    }
    let kx = rx * (1.0 - KAPPA);
    let ky = ry * (1.0 - KAPPA);
    vec![
        SvgPathOp::MoveTo([x + rx, y]),
        SvgPathOp::LineTo([x + w - rx, y]),
        SvgPathOp::CubicTo {
            c1: [x + w - kx, y],
            c2: [x + w, y + ky],
            end: [x + w, y + ry],
        },
        SvgPathOp::LineTo([x + w, y + h - ry]),
        SvgPathOp::CubicTo {
            c1: [x + w, y + h - ky],
            c2: [x + w - kx, y + h],
            end: [x + w - rx, y + h],
        },
        SvgPathOp::LineTo([x + rx, y + h]),
        SvgPathOp::CubicTo {
            c1: [x + kx, y + h],
            c2: [x, y + h - ky],
            end: [x, y + h - ry],
        },
        SvgPathOp::LineTo([x, y + ry]),
        SvgPathOp::CubicTo {
            c1: [x, y + ky],
            c2: [x + kx, y],
            end: [x + rx, y],
        },
        SvgPathOp::Close,
    ]
}

/// Parses an SVG 2 §9.3 `d` path data string into absolute path operations.
#[must_use]
pub fn parse_svg_path_data(d: &str) -> Option<Vec<SvgPathOp>> {
    let mut parser = PathParser::new(d);
    parser.parse_all()
}

struct PathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    cur: [f64; 2],
    subpath_start: [f64; 2],
    last_cubic_ctrl: Option<[f64; 2]>,
    last_quad_ctrl: Option<[f64; 2]>,
}

impl<'a> PathParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            cur: [0.0, 0.0],
            subpath_start: [0.0, 0.0],
            last_cubic_ctrl: None,
            last_quad_ctrl: None,
        }
    }

    fn skip_wsp_comma(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn next_number(&mut self) -> Option<f64> {
        self.skip_wsp_comma();
        let start = self.pos;
        if self.pos >= self.bytes.len() {
            return None;
        }
        if matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            saw_digit = true;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            }
        }
        if !saw_digit {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                self.pos = exp_start;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let val: f64 = s.parse().ok()?;
        val.is_finite().then_some(val)
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_wsp_comma();
        match self.bytes.get(self.pos) {
            Some(b'0') => {
                self.pos += 1;
                Some(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn has_more_args(&mut self) -> bool {
        self.skip_wsp_comma();
        matches!(
            self.bytes.get(self.pos),
            Some(b'0'..=b'9' | b'+' | b'-' | b'.')
        )
    }

    fn parse_all(&mut self) -> Option<Vec<SvgPathOp>> {
        let mut ops = Vec::new();
        let mut cmd: Option<u8> = None;
        loop {
            self.skip_wsp_comma();
            if self.pos >= self.bytes.len() {
                break;
            }
            let b = self.bytes[self.pos];
            if b.is_ascii_alphabetic() {
                cmd = Some(b);
                self.pos += 1;
            } else {
                cmd?;
            }
            let active = cmd?;
            self.exec_command(active, &mut ops)?;
            if matches!(active, b'z' | b'Z') {
                // Spec: SVG 2 §9.3.3 — closepath takes no arguments and cannot
                // be implicitly repeated; a following number needs a command
                // letter, and without one parsing must fail instead of spinning.
                cmd = None;
            }
        }
        Some(ops)
    }

    fn exec_command(&mut self, mut cmd: u8, ops: &mut Vec<SvgPathOp>) -> Option<()> {
        if matches!(cmd, b'z' | b'Z') {
            self.cur = self.subpath_start;
            self.last_cubic_ctrl = None;
            self.last_quad_ctrl = None;
            ops.push(SvgPathOp::Close);
            return Some(());
        }
        loop {
            self.exec_segment(cmd, ops)?;
            if cmd == b'M' {
                cmd = b'L';
            } else if cmd == b'm' {
                cmd = b'l';
            }
            if !self.has_more_args() {
                break;
            }
        }
        Some(())
    }

    fn exec_segment(&mut self, cmd: u8, ops: &mut Vec<SvgPathOp>) -> Option<()> {
        let rel = cmd.is_ascii_lowercase();
        let pt = |x: f64, y: f64, cur: [f64; 2]| {
            if rel {
                [cur[0] + x, cur[1] + y]
            } else {
                [x, y]
            }
        };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.subpath_start = end;
                self.last_cubic_ctrl = None;
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::MoveTo(end));
            }
            b'L' => {
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.last_cubic_ctrl = None;
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::LineTo(end));
            }
            b'H' => {
                let x = self.next_number()?;
                let end = [if rel { self.cur[0] + x } else { x }, self.cur[1]];
                self.cur = end;
                self.last_cubic_ctrl = None;
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::LineTo(end));
            }
            b'V' => {
                let y = self.next_number()?;
                let end = [self.cur[0], if rel { self.cur[1] + y } else { y }];
                self.cur = end;
                self.last_cubic_ctrl = None;
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::LineTo(end));
            }
            b'C' => {
                let c1 = pt(self.next_number()?, self.next_number()?, self.cur);
                let c2 = pt(self.next_number()?, self.next_number()?, self.cur);
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.last_cubic_ctrl = Some(c2);
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::CubicTo { c1, c2, end });
            }
            b'S' => {
                let c1 = self.last_cubic_ctrl.map_or(self.cur, |prev| {
                    [2.0 * self.cur[0] - prev[0], 2.0 * self.cur[1] - prev[1]]
                });
                let c2 = pt(self.next_number()?, self.next_number()?, self.cur);
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.last_cubic_ctrl = Some(c2);
                self.last_quad_ctrl = None;
                ops.push(SvgPathOp::CubicTo { c1, c2, end });
            }
            b'Q' => {
                let c = pt(self.next_number()?, self.next_number()?, self.cur);
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.last_quad_ctrl = Some(c);
                self.last_cubic_ctrl = None;
                ops.push(SvgPathOp::QuadTo { c, end });
            }
            b'T' => {
                let c = self.last_quad_ctrl.map_or(self.cur, |prev| {
                    [2.0 * self.cur[0] - prev[0], 2.0 * self.cur[1] - prev[1]]
                });
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                self.cur = end;
                self.last_quad_ctrl = Some(c);
                self.last_cubic_ctrl = None;
                ops.push(SvgPathOp::QuadTo { c, end });
            }
            b'A' => {
                let rx = self.next_number()?;
                let ry = self.next_number()?;
                let x_rot = self.next_number()?;
                let large_arc = self.next_flag()?;
                let sweep = self.next_flag()?;
                let end = pt(self.next_number()?, self.next_number()?, self.cur);
                arc_to_cubics(self.cur, rx, ry, x_rot, large_arc, sweep, end, ops);
                self.cur = end;
                self.last_cubic_ctrl = None;
                self.last_quad_ctrl = None;
            }
            _ => return None,
        }
        Some(())
    }
}

/// Converts an SVG elliptical arc to cubic Bezier segments (SVG 2 Appendix F.6.5).
#[allow(
    clippy::too_many_arguments,
    clippy::similar_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn arc_to_cubics(
    start: [f64; 2],
    radius_x: f64,
    radius_y: f64,
    phi_deg: f64,
    large_arc: bool,
    sweep: bool,
    end: [f64; 2],
    ops: &mut Vec<SvgPathOp>,
) {
    if (start[0] - end[0]).abs() < 1e-9 && (start[1] - end[1]).abs() < 1e-9 {
        return;
    }
    let (mut rx, mut ry) = (radius_x.abs(), radius_y.abs());
    if rx <= 1e-9 || ry <= 1e-9 {
        ops.push(SvgPathOp::LineTo(end));
        return;
    }
    let phi = phi_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (start[0] - end[0]) * 0.5;
    let dy2 = (start[1] - end[1]) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-18);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * ((rx * y1p) / ry);
    let cyp = coef * -((ry * x1p) / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + f64::midpoint(start[0], end[0]);
    let cy = sin_phi * cxp + cos_phi * cyp + f64::midpoint(start[1], end[1]);

    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        let ratio = if len > 0.0 {
            (dot / len).clamp(-1.0, 1.0)
        } else {
            1.0
        };
        let ang = ratio.acos();
        if ux * vy - uy * vx < 0.0 { -ang } else { ang }
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }

    let segments = ((dtheta.abs() / (std::f64::consts::FRAC_PI_2)).ceil() as usize).max(1);
    let delta = dtheta / (segments as f64);
    let t = (4.0 / 3.0) * (delta * 0.25).tan();
    for seg in 0..segments {
        let a0 = theta1 + (seg as f64) * delta;
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let ep1 = [c0 - t * s0, s0 + t * c0];
        let ep2 = [c1 + t * s1, s1 - t * c1];
        let ep_end = [c1, s1];
        let map = |p: [f64; 2]| {
            let ex = p[0] * rx;
            let ey = p[1] * ry;
            [
                cos_phi * ex - sin_phi * ey + cx,
                sin_phi * ex + cos_phi * ey + cy,
            ]
        };
        ops.push(SvgPathOp::CubicTo {
            c1: map(ep1),
            c2: map(ep2),
            end: if seg + 1 == segments {
                end
            } else {
                map(ep_end)
            },
        });
    }
}

fn parse_number_list(raw: &str) -> Option<Vec<f64>> {
    let mut p = PathParser::new(raw);
    let mut out = Vec::new();
    while let Some(n) = p.next_number() {
        out.push(n);
    }
    p.skip_wsp_comma();
    if p.pos < p.bytes.len() {
        return None;
    }
    Some(out)
}

#[derive(Clone)]
struct DrawState {
    fill_raw: Option<String>,
    fill_rule: SvgFillRule,
    fill_opacity: f64,
    stroke_raw: Option<String>,
    stroke_width: f64,
    stroke_linecap: SvgLineCap,
    stroke_linejoin: SvgLineJoin,
    stroke_miterlimit: f64,
    stroke_opacity: f64,
    opacity: f64,
    current_color: Rgba,
}

impl DrawState {
    fn root(current_color: Rgba) -> Self {
        Self {
            fill_raw: None,
            fill_rule: SvgFillRule::NonZero,
            fill_opacity: 1.0,
            stroke_raw: None,
            stroke_width: 1.0,
            stroke_linecap: SvgLineCap::Butt,
            stroke_linejoin: SvgLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            current_color,
        }
    }

    fn child(&self, node: &SvgNode<'_>) -> Self {
        let mut next = self.clone();
        if let Some(v) = svg_prop(node, "color")
            && let Some(c) = parse_svg_color(v, next.current_color)
        {
            next.current_color = c;
        }
        if let Some(v) = svg_prop(node, "fill") {
            next.fill_raw = Some(v.to_owned());
        }
        if let Some(v) = svg_prop(node, "fill-rule") {
            next.fill_rule = if v.trim().eq_ignore_ascii_case("evenodd") {
                SvgFillRule::EvenOdd
            } else {
                SvgFillRule::NonZero
            };
        }
        if let Some(v) = svg_prop(node, "fill-opacity").and_then(|s| s.trim().parse::<f64>().ok()) {
            next.fill_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = svg_prop(node, "stroke") {
            next.stroke_raw = Some(v.to_owned());
        }
        if let Some(v) = svg_prop(node, "stroke-width")
            .and_then(|s| s.trim().trim_end_matches("px").parse::<f64>().ok())
        {
            next.stroke_width = v.max(0.0);
        }
        if let Some(v) = svg_prop(node, "stroke-linecap") {
            next.stroke_linecap = match v.trim().to_ascii_lowercase().as_str() {
                "round" => SvgLineCap::Round,
                "square" => SvgLineCap::Square,
                _ => SvgLineCap::Butt,
            };
        }
        if let Some(v) = svg_prop(node, "stroke-linejoin") {
            next.stroke_linejoin = match v.trim().to_ascii_lowercase().as_str() {
                "round" => SvgLineJoin::Round,
                "bevel" => SvgLineJoin::Bevel,
                _ => SvgLineJoin::Miter,
            };
        }
        if let Some(v) =
            svg_prop(node, "stroke-miterlimit").and_then(|s| s.trim().parse::<f64>().ok())
        {
            next.stroke_miterlimit = v.max(1.0);
        }
        if let Some(v) = svg_prop(node, "stroke-opacity").and_then(|s| s.trim().parse::<f64>().ok())
        {
            next.stroke_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = svg_prop(node, "opacity").and_then(|s| s.trim().parse::<f64>().ok()) {
            next.opacity *= v.clamp(0.0, 1.0);
        }
        next
    }
}

/// Reads an SVG style property from the element's presentation attribute first
/// (so callers that already ran CSS `<style>` + `!important` cascade and wrote
/// the cascaded winner onto attributes are never overwritten by raw `style="..."`),
/// falling back to inline `style="..."` when the presentation attribute is absent.
fn svg_prop<'a>(node: &'a SvgNode<'a>, name: &str) -> Option<&'a str> {
    if let Some(attr) = node.attribute(name) {
        return Some(attr);
    }
    let style_attr = node.attribute("style")?;
    let mut found = None;
    for decl in style_attr.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        if prop.trim().eq_ignore_ascii_case(name) {
            let val = val.trim();
            let val = val.strip_suffix("!important").map_or(val, str::trim);
            if !val.is_empty() {
                found = Some(val);
            }
        }
    }
    found
}

#[derive(Debug, Clone)]
enum GradientDef {
    Linear(LinearGradDef),
    Radial(RadialGradDef),
}

#[derive(Debug, Clone)]
struct RawStop {
    offset: f64,
    color_raw: Option<String>,
    opacity: f64,
}

#[derive(Debug, Clone)]
struct LinearGradDef {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    user_space: bool,
    spread: SvgSpread,
    transform: [f64; 6],
    stops: Vec<RawStop>,
}

#[derive(Debug, Clone)]
struct RadialGradDef {
    cx: f64,
    cy: f64,
    r: f64,
    user_space: bool,
    spread: SvgSpread,
    transform: [f64; 6],
    stops: Vec<RawStop>,
}

/// Converts a full standalone `<svg>` node tree (including `<path>`, basic
/// shapes, `<g>`, `<use>`, `<defs>`, `<linearGradient>`, `transform`, `viewBox`,
/// `stroke`, and `fill`) into [`SvgDraw::Path`] commands sized to `(width, height)`.
#[must_use]
pub fn collect_svg_node_draws(
    root: &SvgNode<'_>,
    viewport_w: f64,
    viewport_h: f64,
    current_color: Rgba,
) -> Vec<SvgDraw> {
    let view_box = root.attribute("viewBox").and_then(ViewBox::parse);
    let preserve = root
        .attribute("preserveAspectRatio")
        .and_then(SvgPreserveAspectRatio::parse)
        .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
    let mut width = viewport_w;
    let mut height = viewport_h;
    if !(width > 0.0 && height > 0.0) {
        let sizing = SvgSizing::from_attributes(root.attributes).unwrap_or(SvgSizing {
            width: crate::svg::SvgLength::Auto,
            height: crate::svg::SvgLength::Auto,
        });
        let used = sizing.used_size(
            &ConstraintSpace::horizontal(1280.0),
            view_box.and_then(ViewBox::ratio),
        );
        width = used.width;
        height = used.height;
    }
    let vt = match view_box {
        Some(vb) if vb.width > 0.0 && vb.height > 0.0 => ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, width, height),
            vb,
            preserve,
        ),
        _ => ViewportTransform::IDENTITY,
    };
    let mut base_tx = svg_viewport_affine(vt);
    if let Some(t) = root.attribute("transform").and_then(parse_svg_transform) {
        base_tx = mul_svg_affine(base_tx, t);
    }
    let mut defs = HashMap::new();
    index_svg_ids(root, &mut defs);
    let mut grads = HashMap::new();
    for (&id, &node) in &defs {
        if node.name == "linearGradient"
            && let Some(grad) = parse_linear_grad_def(node, &defs, 0)
        {
            grads.insert(id, GradientDef::Linear(grad));
        } else if node.name == "radialGradient"
            && let Some(grad) = parse_radial_grad_def(node, &defs, 0)
        {
            grads.insert(id, GradientDef::Radial(grad));
        }
    }
    let coord_viewport = match view_box {
        Some(vb) if vb.width > 0.0 && vb.height > 0.0 => (vb.width, vb.height),
        _ => (width.max(0.0), height.max(0.0)),
    };
    let mut out = Vec::new();
    let state = DrawState::root(current_color).child(root);
    let mut depth = 0_usize;
    walk_svg_children(
        root,
        &state,
        base_tx,
        coord_viewport,
        &defs,
        &grads,
        &mut depth,
        &mut out,
    );
    out
}

fn index_svg_ids<'a>(node: &'a SvgNode<'a>, defs: &mut HashMap<&'a str, &'a SvgNode<'a>>) {
    if let Some(id) = node.attribute("id") {
        defs.insert(id, node);
    }
    for child in node.children {
        index_svg_ids(child, defs);
    }
}

fn parse_grad_stops(node: &SvgNode<'_>) -> Vec<RawStop> {
    let mut stops = Vec::new();
    for child in node.children {
        if child.name != "stop" {
            continue;
        }
        let offset = child
            .attribute("offset")
            .and_then(|s| {
                let s = s.trim();
                if let Some(pct) = s.strip_suffix('%') {
                    pct.trim().parse::<f64>().ok().map(|v| v / 100.0)
                } else {
                    s.parse::<f64>().ok()
                }
            })
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let color_raw = svg_prop(child, "stop-color").map(str::to_owned);
        let opacity = svg_prop(child, "stop-opacity")
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map_or(1.0, |v| v.clamp(0.0, 1.0));
        stops.push(RawStop {
            offset,
            color_raw,
            opacity,
        });
    }
    stops
}

fn parse_spread_method(node: &SvgNode<'_>, default: SvgSpread) -> SvgSpread {
    match node
        .attribute("spreadMethod")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("repeat") => SvgSpread::Repeat,
        Some("reflect") => SvgSpread::Reflect,
        Some("pad") => SvgSpread::Pad,
        _ => default,
    }
}

fn gradient_template<'a>(
    node: &'a SvgNode<'a>,
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
) -> Option<&'a SvgNode<'a>> {
    node.attribute("href")
        .or_else(|| node.attribute("xlink:href"))
        .and_then(|s| s.trim().strip_prefix('#'))
        .and_then(|id| defs.get(id).copied())
        .filter(|target| target.name == "linearGradient" || target.name == "radialGradient")
}

/// Parses an SVG `<linearGradient>` with `href`/`xlink:href` template inheritance.
///
/// Spec: SVG 2 §13.2.2 (linear gradients, `gradientUnits`, and `href` inheritance).
fn parse_linear_grad_def<'a>(
    node: &'a SvgNode<'a>,
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    depth: usize,
) -> Option<LinearGradDef> {
    if depth > 8 {
        return None;
    }
    let inherited = gradient_template(node, defs)
        .and_then(|target| parse_linear_grad_def(target, defs, depth + 1));
    let (bx1, by1, bx2, by2, base_user_space, base_spread, base_tx) = inherited.as_ref().map_or(
        (
            0.0,
            0.0,
            1.0,
            0.0,
            false,
            SvgSpread::Pad,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        ),
        |g| (g.x1, g.y1, g.x2, g.y2, g.user_space, g.spread, g.transform),
    );
    let user_space = node
        .attribute("gradientUnits")
        .map_or(base_user_space, |u| {
            u.trim().eq_ignore_ascii_case("userSpaceOnUse")
        });
    let x1 = parse_grad_coord(node.attribute("x1"), bx1);
    let y1 = parse_grad_coord(node.attribute("y1"), by1);
    let x2 = parse_grad_coord(node.attribute("x2"), bx2);
    let y2 = parse_grad_coord(node.attribute("y2"), by2);
    let spread = parse_spread_method(node, base_spread);
    let transform = node
        .attribute("gradientTransform")
        .and_then(parse_svg_transform)
        .unwrap_or(base_tx);
    let mut stops = parse_grad_stops(node);
    if stops.is_empty() {
        stops = inherited.map(|g| g.stops).unwrap_or_default();
    }
    if stops.is_empty() {
        return None;
    }
    Some(LinearGradDef {
        x1,
        y1,
        x2,
        y2,
        user_space,
        spread,
        transform,
        stops,
    })
}

/// Parses an SVG `<radialGradient>` with `href`/`xlink:href` template inheritance.
///
/// Spec: SVG 2 §13.2.3 (radial gradients, `gradientUnits`, and `href` inheritance).
fn parse_radial_grad_def<'a>(
    node: &'a SvgNode<'a>,
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    depth: usize,
) -> Option<RadialGradDef> {
    if depth > 8 {
        return None;
    }
    let template = gradient_template(node, defs);
    let inherited_radial = template
        .filter(|t| t.name == "radialGradient")
        .and_then(|target| parse_radial_grad_def(target, defs, depth + 1));
    let inherited_stops = inherited_radial
        .as_ref()
        .map(|g| g.stops.clone())
        .or_else(|| {
            template
                .and_then(|target| parse_linear_grad_def(target, defs, depth + 1))
                .map(|g| g.stops)
        });
    let (bcx, bcy, br, base_user_space, base_spread, base_tx) = inherited_radial.as_ref().map_or(
        (
            0.5,
            0.5,
            0.5,
            false,
            SvgSpread::Pad,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        ),
        |g| (g.cx, g.cy, g.r, g.user_space, g.spread, g.transform),
    );
    let user_space = node
        .attribute("gradientUnits")
        .map_or(base_user_space, |u| {
            u.trim().eq_ignore_ascii_case("userSpaceOnUse")
        });
    let cx = parse_grad_coord(node.attribute("cx"), bcx);
    let cy = parse_grad_coord(node.attribute("cy"), bcy);
    let r = parse_grad_coord(node.attribute("r"), br).max(0.0);
    let spread = parse_spread_method(node, base_spread);
    let transform = node
        .attribute("gradientTransform")
        .and_then(parse_svg_transform)
        .unwrap_or(base_tx);
    let mut stops = parse_grad_stops(node);
    if stops.is_empty() {
        stops = inherited_stops.unwrap_or_default();
    }
    if stops.is_empty() {
        return None;
    }
    Some(RadialGradDef {
        cx,
        cy,
        r,
        user_space,
        spread,
        transform,
        stops,
    })
}

fn parse_grad_coord(raw: Option<&str>, default: f64) -> f64 {
    let Some(s) = raw.map(str::trim) else {
        return default;
    };
    if let Some(pct) = s.strip_suffix('%') {
        pct.trim().parse::<f64>().map_or(default, |v| v / 100.0)
    } else {
        s.parse::<f64>().unwrap_or(default)
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_svg_children<'a>(
    parent: &SvgNode<'a>,
    state: &DrawState,
    transform: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    grads: &HashMap<&'a str, GradientDef>,
    depth: &mut usize,
    out: &mut Vec<SvgDraw>,
) {
    if *depth > 32 {
        return;
    }
    for child in parent.children {
        walk_svg_node(child, state, transform, viewport, defs, grads, depth, out);
    }
}

/// Applies `target`'s `viewBox` + `preserveAspectRatio` into a `(width, height)`
/// viewport box, returning `(combined_tx, inner_coord_viewport)`.
///
/// Spec: SVG 2 §5.1, §5.6, and §8.2.
fn apply_viewport_box(
    target: &SvgNode<'_>,
    base_tx: [f64; 6],
    width: f64,
    height: f64,
) -> ([f64; 6], (f64, f64)) {
    if let Some(vb) = target.attribute("viewBox").and_then(ViewBox::parse)
        && vb.width > 0.0
        && vb.height > 0.0
        && width > 0.0
        && height > 0.0
    {
        let preserve = target
            .attribute("preserveAspectRatio")
            .and_then(SvgPreserveAspectRatio::parse)
            .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
        let vt = ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, width, height),
            vb,
            preserve,
        );
        return (
            mul_svg_affine(base_tx, svg_viewport_affine(vt)),
            (vb.width, vb.height),
        );
    }
    (base_tx, (width, height))
}

#[allow(clippy::too_many_arguments)]
fn walk_svg_use<'a>(
    node: &SvgNode<'a>,
    state: &DrawState,
    tx: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    grads: &HashMap<&'a str, GradientDef>,
    depth: &mut usize,
    out: &mut Vec<SvgDraw>,
) {
    let x = attr_len(node, "x", viewport.0).unwrap_or(0.0);
    let y = attr_len(node, "y", viewport.1).unwrap_or(0.0);
    let base_use_tx = mul_svg_affine(tx, [1.0, 0.0, 0.0, 1.0, x, y]);
    let href = node
        .attribute("href")
        .or_else(|| node.attribute("xlink:href"))
        .and_then(|s| s.trim().strip_prefix('#'));
    let Some(id) = href else {
        return;
    };
    let Some(&target) = defs.get(id) else {
        return;
    };
    *depth += 1;
    if target.name == "symbol" {
        let sym_state = state.child(target);
        let w = attr_len(node, "width", viewport.0)
            .or_else(|| attr_len(target, "width", viewport.0))
            .unwrap_or(viewport.0);
        let h = attr_len(node, "height", viewport.1)
            .or_else(|| attr_len(target, "height", viewport.1))
            .unwrap_or(viewport.1);
        let (use_tx, sym_viewport) = apply_viewport_box(target, base_use_tx, w, h);
        walk_svg_children(
            target,
            &sym_state,
            use_tx,
            sym_viewport,
            defs,
            grads,
            depth,
            out,
        );
    } else if target.name == "g" {
        let g_state = state.child(target);
        walk_svg_children(
            target,
            &g_state,
            base_use_tx,
            viewport,
            defs,
            grads,
            depth,
            out,
        );
    } else {
        walk_svg_node(
            target,
            state,
            base_use_tx,
            viewport,
            defs,
            grads,
            depth,
            out,
        );
    }
    *depth -= 1;
}

#[allow(clippy::too_many_arguments)]
fn walk_svg_node<'a>(
    node: &SvgNode<'a>,
    parent_state: &DrawState,
    parent_tx: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    grads: &HashMap<&'a str, GradientDef>,
    depth: &mut usize,
    out: &mut Vec<SvgDraw>,
) {
    if svg_prop(node, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("none")) {
        return;
    }
    if matches!(
        node.name,
        "defs"
            | "symbol"
            | "clipPath"
            | "mask"
            | "linearGradient"
            | "radialGradient"
            | "title"
            | "desc"
            | "metadata"
            | "style"
            | "script"
    ) {
        return;
    }
    let state = parent_state.child(node);
    let mut tx = parent_tx;
    if let Some(local) = node.attribute("transform").and_then(parse_svg_transform) {
        tx = mul_svg_affine(tx, local);
    }
    // Spec: CSS Masking 1 §7 — `mask="url(#id)"` composites the element's
    // subtree through the referenced `<mask>` definition's alpha (or luminance).
    let mask_arc = match svg_prop(node, "mask").and_then(extract_url_fragment_id) {
        Some(mask_id) => {
            match resolve_svg_mask(mask_id, &state, tx, viewport, defs, grads, depth) {
                Some(arc) if arc.is_empty() => return,
                other => other,
            }
        }
        None => None,
    };
    // Spec: CSS Masking 1 §5.1 — `clip-path="url(#id)"` clips the element's
    // subtree to the union of shapes inside the referenced `<clipPath>`.
    let clip_arc = match svg_prop(node, "clip-path").and_then(extract_url_fragment_id) {
        Some(clip_id) => match resolve_svg_clip_path(clip_id, tx, viewport, defs, depth) {
            Some(arc) if arc.is_empty() => return,
            other => other,
        },
        None => None,
    };
    let effective_mask = mask_arc.or(clip_arc);
    let mut masked_buf = Vec::new();
    let target_out: &mut Vec<SvgDraw> = if effective_mask.is_some() {
        &mut masked_buf
    } else {
        &mut *out
    };
    match node.name {
        "g" | "a" => {
            *depth += 1;
            walk_svg_children(node, &state, tx, viewport, defs, grads, depth, target_out);
            *depth -= 1;
        }
        "svg" => {
            let x = attr_len(node, "x", viewport.0).unwrap_or(0.0);
            let y = attr_len(node, "y", viewport.1).unwrap_or(0.0);
            let w = attr_len(node, "width", viewport.0).unwrap_or(viewport.0);
            let h = attr_len(node, "height", viewport.1).unwrap_or(viewport.1);
            let (nested_tx, inner_viewport) =
                apply_viewport_box(node, mul_svg_affine(tx, [1.0, 0.0, 0.0, 1.0, x, y]), w, h);
            *depth += 1;
            walk_svg_children(
                node,
                &state,
                nested_tx,
                inner_viewport,
                defs,
                grads,
                depth,
                target_out,
            );
            *depth -= 1;
        }
        "use" => walk_svg_use(node, &state, tx, viewport, defs, grads, depth, target_out),
        _ => push_svg_shape_draw(node, &state, tx, viewport, grads, target_out),
    }
    if let Some(mask) = effective_mask {
        for mut draw in masked_buf {
            if let SvgDraw::Path(ref mut path) = draw
                && path.mask.is_none()
            {
                path.mask = Some(Arc::clone(&mask));
            }
            out.push(draw);
        }
    }
}

fn push_svg_shape_draw(
    node: &SvgNode<'_>,
    state: &DrawState,
    tx: [f64; 6],
    viewport: (f64, f64),
    grads: &HashMap<&str, GradientDef>,
    out: &mut Vec<SvgDraw>,
) {
    let Some(ops) = shape_ops(node, viewport) else {
        return;
    };
    let bbox = ops_transformed_bounds(&ops, tx);
    let fill_opacity = state.fill_opacity * state.opacity;
    let (fill, radial_fill) =
        match resolve_paint(state.fill_raw.as_deref(), true, state, grads, tx, bbox) {
            Some(ResolvedPathPaint::Standard(p)) => {
                (Some((p, state.fill_rule, fill_opacity)), None)
            }
            Some(ResolvedPathPaint::Radial(r)) => (None, Some((r, state.fill_rule, fill_opacity))),
            None => (None, None),
        };
    let stroke = if state.stroke_width > 0.0 {
        resolve_paint(state.stroke_raw.as_deref(), false, state, grads, tx, bbox).map(|resolved| {
            let (paint, radial) = match resolved {
                ResolvedPathPaint::Standard(p) => (p, None),
                ResolvedPathPaint::Radial(r) => (SvgPaint::Solid(Rgba::TRANSPARENT), Some(r)),
            };
            SvgStroke {
                paint,
                radial,
                width: state.stroke_width,
                line_cap: state.stroke_linecap,
                line_join: state.stroke_linejoin,
                miter_limit: state.stroke_miterlimit,
                opacity: state.stroke_opacity * state.opacity,
            }
        })
    } else {
        None
    };
    if fill.is_some() || radial_fill.is_some() || stroke.is_some() {
        out.push(SvgDraw::Path(Box::new(SvgPathDraw {
            ops,
            fill,
            radial_fill,
            stroke,
            transform: tx,
            mask: None,
        })));
    }
}

fn extract_url_fragment_id(raw: &str) -> Option<&str> {
    let inner = raw
        .trim()
        .strip_prefix("url(")
        .and_then(|s| s.strip_suffix(')'))?
        .trim()
        .trim_matches(['"', '\'']);
    inner.strip_prefix('#').filter(|id| !id.is_empty())
}

fn parse_clip_rule(node: &SvgNode<'_>, inherited: SvgFillRule) -> SvgFillRule {
    match svg_prop(node, "clip-rule").map(|r| r.trim().to_ascii_lowercase()) {
        Some(ref r) if r == "evenodd" => SvgFillRule::EvenOdd,
        Some(ref r) if r == "nonzero" => SvgFillRule::NonZero,
        _ => inherited,
    }
}

/// Walks `<clipPath>` descendants collecting pure clip geometry (CSS Masking 1 §5.1),
/// ignoring `fill`/`stroke`/`opacity` on clip shapes while honoring `display: none`,
/// `transform`, `<use>`, and `clip-rule`.
fn collect_clip_path_shapes<'a>(
    parent: &SvgNode<'a>,
    parent_tx: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    inherited_rule: SvgFillRule,
    depth: &mut usize,
    out: &mut Vec<SvgPathDraw>,
) {
    if *depth > 28 {
        return;
    }
    for child in parent.children {
        if svg_prop(child, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("none")) {
            continue;
        }
        let mut tx = parent_tx;
        if let Some(local) = child.attribute("transform").and_then(parse_svg_transform) {
            tx = mul_svg_affine(tx, local);
        }
        let rule = parse_clip_rule(child, inherited_rule);
        match child.name {
            "use" => {
                if let Some(id) = child
                    .attribute("href")
                    .or_else(|| child.attribute("xlink:href"))
                    .and_then(|raw| raw.trim().strip_prefix('#'))
                    && let Some(&target) = defs.get(id)
                {
                    let dx = attr_len(child, "x", viewport.0).unwrap_or(0.0);
                    let dy = attr_len(child, "y", viewport.1).unwrap_or(0.0);
                    let use_tx = mul_svg_affine(tx, [1.0, 0.0, 0.0, 1.0, dx, dy]);
                    let mut target_tx = use_tx;
                    if let Some(local) = target.attribute("transform").and_then(parse_svg_transform)
                    {
                        target_tx = mul_svg_affine(target_tx, local);
                    }
                    if let Some(ops) = shape_ops(target, viewport) {
                        out.push(SvgPathDraw {
                            ops,
                            fill: Some((
                                SvgPaint::Solid(Rgba::WHITE),
                                parse_clip_rule(target, rule),
                                1.0,
                            )),
                            radial_fill: None,
                            stroke: None,
                            transform: target_tx,
                            mask: None,
                        });
                    }
                }
            }
            "g" => {
                *depth += 1;
                collect_clip_path_shapes(child, tx, viewport, defs, rule, depth, out);
                *depth -= 1;
            }
            _ => {
                if let Some(ops) = shape_ops(child, viewport) {
                    out.push(SvgPathDraw {
                        ops,
                        fill: Some((SvgPaint::Solid(Rgba::WHITE), rule, 1.0)),
                        radial_fill: None,
                        stroke: None,
                        transform: tx,
                        mask: None,
                    });
                }
            }
        }
    }
}

/// Resolves an SVG `<clipPath id="...">` element into solid-white alpha-mask
/// [`SvgPathDraw`]s representing the union of its child shapes.
///
/// Spec: CSS Masking 1 §5.1 — `clipPath` geometry is the union of all child
/// shapes filled opaquely (ignoring fill/stroke/opacity on the clip shapes,
/// honoring `clip-rule` and transforms). An empty `<clipPath>` returns an empty
/// slice so the caller clips the target completely.
fn resolve_svg_clip_path<'a>(
    clip_id: &str,
    tx: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    depth: &mut usize,
) -> Option<Arc<[SvgPathDraw]>> {
    if *depth > 28 {
        return None;
    }
    let &clip_node = defs.get(clip_id)?;
    if clip_node.name != "clipPath" {
        return None;
    }
    if clip_node
        .attribute("clipPathUnits")
        .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"))
    {
        return None;
    }
    let mut clip_tx = tx;
    if let Some(local) = clip_node
        .attribute("transform")
        .and_then(parse_svg_transform)
    {
        clip_tx = mul_svg_affine(clip_tx, local);
    }
    let root_rule = parse_clip_rule(clip_node, SvgFillRule::NonZero);
    let mut paths = Vec::new();
    *depth += 1;
    collect_clip_path_shapes(
        clip_node, clip_tx, viewport, defs, root_rule, depth, &mut paths,
    );
    *depth -= 1;
    Some(Arc::from(paths))
}

/// Flattened polyline representation of an SVG `<path>` for arc-length sampling
/// (used by SVG 2 §11.6 `<textPath>`).
#[derive(Debug, Clone)]
pub struct SampledSvgPath {
    segments: Vec<([f64; 2], [f64; 2], f64, f64)>,
    total_length: f64,
}

impl SampledSvgPath {
    /// Parses `d` and flattens curves into linear segments with cumulative arc length.
    ///
    /// Spec: SVG 2 §9.3 & §11.6.1.
    #[must_use]
    pub fn from_path_data(d: &str) -> Self {
        let ops = parse_svg_path_data(d).unwrap_or_default();
        let mut segments = Vec::new();
        let mut total = 0.0_f64;
        let mut cur = [0.0_f64; 2];
        let mut sub_start = [0.0_f64; 2];
        let mut push_seg = |a: [f64; 2], b: [f64; 2]| {
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            if len > 1e-6 && len.is_finite() {
                let start_d = total;
                total += len;
                segments.push((a, b, start_d, total));
            }
        };
        for op in ops {
            match op {
                SvgPathOp::MoveTo(p) => {
                    cur = p;
                    sub_start = p;
                }
                SvgPathOp::LineTo(p) => {
                    push_seg(cur, p);
                    cur = p;
                }
                SvgPathOp::QuadTo { c, end } => {
                    let steps = 16_u32;
                    let mut prev = cur;
                    for i in 1..=steps {
                        let t = f64::from(i) / f64::from(steps);
                        let mt = 1.0 - t;
                        let pt = [
                            mt * mt * cur[0] + 2.0 * mt * t * c[0] + t * t * end[0],
                            mt * mt * cur[1] + 2.0 * mt * t * c[1] + t * t * end[1],
                        ];
                        push_seg(prev, pt);
                        prev = pt;
                    }
                    cur = end;
                }
                SvgPathOp::CubicTo { c1, c2, end } => {
                    let steps = 24_u32;
                    let mut prev = cur;
                    for i in 1..=steps {
                        let t = f64::from(i) / f64::from(steps);
                        let mt = 1.0 - t;
                        let pt = [
                            mt * mt * mt * cur[0]
                                + 3.0 * mt * mt * t * c1[0]
                                + 3.0 * mt * t * t * c2[0]
                                + t * t * t * end[0],
                            mt * mt * mt * cur[1]
                                + 3.0 * mt * mt * t * c1[1]
                                + 3.0 * mt * t * t * c2[1]
                                + t * t * t * end[1],
                        ];
                        push_seg(prev, pt);
                        prev = pt;
                    }
                    cur = end;
                }
                SvgPathOp::Close => {
                    push_seg(cur, sub_start);
                    cur = sub_start;
                }
            }
        }
        Self {
            segments,
            total_length: total,
        }
    }

    /// Total user-space arc length of the flattened path.
    #[must_use]
    pub fn total_length(&self) -> f64 {
        self.total_length
    }

    /// Samples `(point, tangent_angle_radians)` at `distance` along the path.
    ///
    /// Returns `None` when `distance` lies outside `[0, total_length]` (SVG 2 §11.6.1).
    #[must_use]
    pub fn sample(&self, distance: f64) -> Option<([f64; 2], f64)> {
        if self.segments.is_empty() || distance < 0.0 || distance > self.total_length {
            return None;
        }
        let idx = self
            .segments
            .partition_point(|(_, _, _, end_d)| *end_d < distance)
            .min(self.segments.len() - 1);
        let (a, b, start_d, end_d) = self.segments[idx];
        let seg_len = (end_d - start_d).max(1e-9);
        let t = ((distance - start_d) / seg_len).clamp(0.0, 1.0);
        let point = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let angle = (b[1] - a[1]).atan2(b[0] - a[0]);
        Some((point, angle))
    }
}

/// Resolves an SVG `<mask id="...">` element into alpha-mask [`SvgPathDraw`]s.
///
/// Spec: CSS Masking 1 §7.1 & §7.4 (`mask-type: luminance | alpha`).
#[allow(clippy::too_many_arguments)]
fn resolve_svg_mask<'a>(
    mask_id: &str,
    state: &DrawState,
    tx: [f64; 6],
    viewport: (f64, f64),
    defs: &HashMap<&'a str, &'a SvgNode<'a>>,
    grads: &HashMap<&'a str, GradientDef>,
    depth: &mut usize,
) -> Option<Arc<[SvgPathDraw]>> {
    if *depth > 28 {
        return None;
    }
    let &mask_node = defs.get(mask_id)?;
    if mask_node.name != "mask" {
        return None;
    }
    let alpha_mode =
        svg_prop(mask_node, "mask-type").is_some_and(|v| v.trim().eq_ignore_ascii_case("alpha"));
    let mask_state = DrawState::root(state.current_color).child(mask_node);
    let mut raw_draws = Vec::new();
    *depth += 1;
    walk_svg_children(
        mask_node,
        &mask_state,
        tx,
        viewport,
        defs,
        grads,
        depth,
        &mut raw_draws,
    );
    *depth -= 1;
    let paths: Vec<SvgPathDraw> = raw_draws
        .into_iter()
        .filter_map(|draw| match draw {
            SvgDraw::Path(mut path) => {
                if !alpha_mode {
                    convert_mask_draw_to_luminance_alpha(&mut path);
                }
                Some(*path)
            }
            SvgDraw::Fill(_) | SvgDraw::Text(_) => None,
        })
        .collect();
    Some(Arc::from(paths))
}

fn rgba_to_luminance_alpha(rgba: Rgba) -> Rgba {
    // Spec: CSS Masking 1 §7.1 — Rec.709 luminance weight multiplied by alpha.
    let lum = (0.2126 * rgba.r + 0.7152 * rgba.g + 0.0722 * rgba.b).clamp(0.0, 1.0);
    Rgba::new(1.0, 1.0, 1.0, (lum * rgba.a).clamp(0.0, 1.0))
}

fn convert_paint_to_luminance_alpha(paint: &mut SvgPaint) {
    match paint {
        SvgPaint::Solid(rgba) => *rgba = rgba_to_luminance_alpha(*rgba),
        SvgPaint::Linear(grad) => {
            for (_, rgba) in &mut grad.stops {
                *rgba = rgba_to_luminance_alpha(*rgba);
            }
        }
    }
}

fn convert_mask_draw_to_luminance_alpha(draw: &mut SvgPathDraw) {
    if let Some((ref mut paint, _, _)) = draw.fill {
        convert_paint_to_luminance_alpha(paint);
    }
    if let Some((ref mut radial, _, _)) = draw.radial_fill {
        for (_, rgba) in &mut radial.stops {
            *rgba = rgba_to_luminance_alpha(*rgba);
        }
    }
    if let Some(ref mut stroke) = draw.stroke {
        convert_paint_to_luminance_alpha(&mut stroke.paint);
        if let Some(ref mut radial) = stroke.radial {
            for (_, rgba) in &mut radial.stops {
                *rgba = rgba_to_luminance_alpha(*rgba);
            }
        }
    }
}

fn shape_ops(node: &SvgNode<'_>, viewport: (f64, f64)) -> Option<Vec<SvgPathOp>> {
    let (vp_w, vp_h) = viewport;
    match node.name {
        "path" => node.attribute("d").and_then(parse_svg_path_data),
        "rect" => {
            let x = attr_len(node, "x", vp_w).unwrap_or(0.0);
            let y = attr_len(node, "y", vp_h).unwrap_or(0.0);
            let w = attr_len(node, "width", vp_w).unwrap_or(0.0);
            let h = attr_len(node, "height", vp_h).unwrap_or(0.0);
            let (rx, ry) = match (attr_len(node, "rx", vp_w), attr_len(node, "ry", vp_h)) {
                (Some(rx), Some(ry)) => (rx, ry),
                (Some(rx), None) => (rx, rx),
                (None, Some(ry)) => (ry, ry),
                (None, None) => (0.0, 0.0),
            };
            Some(rect_to_svg_ops(x, y, w, h, rx, ry))
        }
        "circle" => {
            let cx = attr_len(node, "cx", vp_w).unwrap_or(0.0);
            let cy = attr_len(node, "cy", vp_h).unwrap_or(0.0);
            // Spec: SVG 2 §7.10 — normalized diagonal `sqrt((w^2 + h^2) / 2)`.
            let diag = f64::midpoint(vp_w * vp_w, vp_h * vp_h).sqrt();
            let r = attr_len(node, "r", diag).unwrap_or(0.0);
            Some(circle_to_svg_ops(cx, cy, r))
        }
        "ellipse" => {
            let cx = attr_len(node, "cx", vp_w).unwrap_or(0.0);
            let cy = attr_len(node, "cy", vp_h).unwrap_or(0.0);
            let rx = attr_len(node, "rx", vp_w).unwrap_or(0.0);
            let ry = attr_len(node, "ry", vp_h).unwrap_or(0.0);
            Some(ellipse_to_svg_ops(cx, cy, rx, ry))
        }
        "line" => {
            let x1 = attr_len(node, "x1", vp_w).unwrap_or(0.0);
            let y1 = attr_len(node, "y1", vp_h).unwrap_or(0.0);
            let x2 = attr_len(node, "x2", vp_w).unwrap_or(0.0);
            let y2 = attr_len(node, "y2", vp_h).unwrap_or(0.0);
            Some(line_to_svg_ops(x1, y1, x2, y2))
        }
        "polyline" => node
            .attribute("points")
            .and_then(|p| poly_to_svg_ops(p, false)),
        "polygon" => node
            .attribute("points")
            .and_then(|p| poly_to_svg_ops(p, true)),
        _ => None,
    }
}

/// Parses an SVG coordinate/length attribute, resolving `%` against `basis`.
///
/// Spec: SVG 2 §7.10.
fn attr_len(node: &SvgNode<'_>, name: &str, basis: f64) -> Option<f64> {
    let raw = node.attribute(name)?.trim();
    if let Some(pct) = raw.strip_suffix('%') {
        let value = pct.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
        return Some((value / 100.0) * basis);
    }
    raw.trim_end_matches("px")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn apply_affine(tx: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [tx[0] * x + tx[2] * y + tx[4], tx[1] * x + tx[3] * y + tx[5]]
}

fn ops_transformed_bounds(ops: &[SvgPathOp], tx: [f64; 6]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut include = |pt: [f64; 2]| {
        let [px, py] = apply_affine(tx, pt[0], pt[1]);
        if px.is_finite() && py.is_finite() {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
    };
    for op in ops {
        match *op {
            SvgPathOp::MoveTo(p) | SvgPathOp::LineTo(p) => include(p),
            SvgPathOp::QuadTo { c, end } => {
                include(c);
                include(end);
            }
            SvgPathOp::CubicTo { c1, c2, end } => {
                include(c1);
                include(c2);
                include(end);
            }
            SvgPathOp::Close => {}
        }
    }
    (min_x.is_finite() && min_y.is_finite() && max_x >= min_x && max_y >= min_y).then_some((
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    ))
}

fn resolve_raw_stops(raw: &[RawStop], current: Rgba) -> Vec<(f64, Rgba)> {
    raw.iter()
        .map(|s| {
            let mut color = s
                .color_raw
                .as_deref()
                .and_then(|c| parse_svg_color(c, current))
                .unwrap_or(Rgba::BLACK);
            #[allow(clippy::cast_possible_truncation)]
            {
                color.a *= s.opacity as f32;
            }
            (s.offset, color)
        })
        .collect()
}

fn resolve_gradient_def(
    def: &GradientDef,
    current: Rgba,
    tx: [f64; 6],
    bbox: Option<(f64, f64, f64, f64)>,
) -> ResolvedPathPaint {
    match def {
        GradientDef::Linear(g) => {
            let stops = resolve_raw_stops(&g.stops, current);
            if g.user_space {
                let m = mul_svg_affine(tx, g.transform);
                ResolvedPathPaint::Standard(SvgPaint::Linear(SvgLinearGradient {
                    units: ViewportTransform::IDENTITY,
                    start: apply_affine(m, g.x1, g.y1),
                    end: apply_affine(m, g.x2, g.y2),
                    stops,
                    linear_rgb: false,
                    spread: g.spread,
                }))
            } else {
                let (bx, by, bw, bh) = bbox.unwrap_or((0.0, 0.0, 1.0, 1.0));
                let p0 = apply_affine(g.transform, g.x1, g.y1);
                let p1 = apply_affine(g.transform, g.x2, g.y2);
                ResolvedPathPaint::Standard(SvgPaint::Linear(SvgLinearGradient {
                    units: ViewportTransform {
                        scale_x: bw,
                        scale_y: bh,
                        translate_x: bx,
                        translate_y: by,
                    },
                    start: p0,
                    end: p1,
                    stops,
                    linear_rgb: false,
                    spread: g.spread,
                }))
            }
        }
        GradientDef::Radial(g) => {
            let stops = resolve_raw_stops(&g.stops, current);
            let (cx, cy, rx, ry) = if g.user_space {
                let m = mul_svg_affine(tx, g.transform);
                let [cx, cy] = apply_affine(m, g.cx, g.cy);
                // Spec: SVG 2 §13.2.3 — horizontal/vertical bounding radii of the
                // transformed unit circle are the row norms `hypot(a, c)` and `hypot(b, d)`.
                let rx = g.r * m[0].hypot(m[2]);
                let ry = g.r * m[1].hypot(m[3]);
                (cx, cy, rx, ry)
            } else {
                let (bx, by, bw, bh) = bbox.unwrap_or((0.0, 0.0, 1.0, 1.0));
                let [ux, uy] = apply_affine(g.transform, g.cx, g.cy);
                let rx = g.r * g.transform[0].hypot(g.transform[2]) * bw;
                let ry = g.r * g.transform[1].hypot(g.transform[3]) * bh;
                (bx + ux * bw, by + uy * bh, rx, ry)
            };
            ResolvedPathPaint::Radial(SvgRadialGradient {
                cx,
                cy,
                rx,
                ry,
                stops,
                spread: g.spread,
            })
        }
    }
}

fn resolve_paint(
    raw: Option<&str>,
    is_fill: bool,
    state: &DrawState,
    grads: &HashMap<&str, GradientDef>,
    tx: [f64; 6],
    bbox: Option<(f64, f64, f64, f64)>,
) -> Option<ResolvedPathPaint> {
    let val = match raw {
        None => {
            return is_fill.then_some(ResolvedPathPaint::Standard(SvgPaint::Solid(Rgba::BLACK)));
        }
        Some(v) => v.trim(),
    };
    if val.eq_ignore_ascii_case("none") || val.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Some(rest) = val.strip_prefix("url(").and_then(|s| s.strip_suffix(')')) {
        let id = rest.trim().trim_matches(['"', '\'']).strip_prefix('#')?;
        return grads
            .get(id)
            .map(|def| resolve_gradient_def(def, state.current_color, tx, bbox));
    }
    parse_svg_color(val, state.current_color)
        .map(SvgPaint::Solid)
        .map(ResolvedPathPaint::Standard)
}

fn parse_svg_color(raw: &str, current: Rgba) -> Option<Rgba> {
    let values = parse_component_values_str(raw.trim());
    let color = parse_color_from_values(&values).ok()?;
    Some(color.resolve(current, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_relative_cubic_arc_and_close_path_commands() -> Result<(), String> {
        let ops = parse_svg_path_data("M 0,0 l 10 0 a 5 5 0 0 1 5 5 c 0 3 -2 5 -5 5 z")
            .ok_or("path ops")?;
        assert!(matches!(
            ops.first(),
            Some(SvgPathOp::MoveTo([x, y])) if x.abs() < 1e-6 && y.abs() < 1e-6
        ));
        assert!(ops.iter().any(|op| matches!(
            op,
            SvgPathOp::LineTo([x, y]) if (*x - 10.0).abs() < 1e-6 && y.abs() < 1e-6
        )));
        assert!(ops.iter().any(|op| matches!(op, SvgPathOp::CubicTo { .. })));
        assert!(matches!(ops.last(), Some(SvgPathOp::Close)));
        Ok(())
    }

    #[test]
    fn numbers_after_closepath_are_invalid_path_data() {
        for d in ["z0", "M 0 0 M-0 0z 2 Z", "m1 1z.5"] {
            assert!(
                parse_svg_path_data(d).is_none(),
                "accepted path data with an implicit segment after closepath: {d:?}"
            );
        }
        assert!(parse_svg_path_data("M0 0z M1 1z").is_some());
    }

    #[test]
    fn parses_transform_and_multiplies_affines() -> Result<(), String> {
        let tr = parse_svg_transform("translate(10 20) scale(2)").ok_or("transform")?;
        assert!((tr[0] - 2.0).abs() < 1e-6);
        assert!((tr[3] - 2.0).abs() < 1e-6);
        assert!((tr[4] - 10.0).abs() < 1e-6);
        assert!((tr[5] - 20.0).abs() < 1e-6);
        let rot = parse_svg_transform("rotate(90)").ok_or("rotate")?;
        assert!(rot[0].abs() < 1e-6);
        assert!((rot[1] - 1.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn collects_defs_use_gradient_and_stroke_draws() -> Result<(), String> {
        let stop_a = SvgNode::new("stop", &[("offset", "0%"), ("stop-color", "#ff0000")], &[]);
        let stop_b = SvgNode::new(
            "stop",
            &[("offset", "100%"), ("stop-color", "#0000ff")],
            &[],
        );
        let grad_children = [stop_a, stop_b];
        let grad = SvgNode::new("linearGradient", &[("id", "g")], &grad_children);
        let sym_path = SvgNode::new("circle", &[("cx", "12"), ("cy", "12"), ("r", "8")], &[]);
        let sym_children = [sym_path];
        let symbol = SvgNode::new(
            "symbol",
            &[("id", "dot"), ("viewBox", "0 0 24 24")],
            &sym_children,
        );
        let def_children = [grad, symbol];
        let defs = SvgNode::new("defs", &[], &def_children);
        let used = SvgNode::new(
            "use",
            &[
                ("href", "#dot"),
                ("x", "0"),
                ("y", "0"),
                ("width", "24"),
                ("height", "24"),
                ("fill", "url(#g)"),
                ("stroke", "currentColor"),
                ("stroke-width", "2"),
            ],
            &[],
        );
        let root_children = [defs, used];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 24 24")], &root_children);
        let draws = collect_svg_node_draws(&svg, 24.0, 24.0, Rgba::new(0.0, 1.0, 0.0, 1.0));
        assert_eq!(draws.len(), 1);
        let SvgDraw::Path(path_draw) = &draws[0] else {
            return Err("expected SvgDraw::Path".to_owned());
        };
        assert!(matches!(
            path_draw.fill,
            Some((SvgPaint::Linear(_), crate::SvgFillRule::NonZero, _))
        ));
        let stroke = path_draw.stroke.as_ref().ok_or("expected stroke")?;
        assert!((stroke.width - 2.0).abs() < 1e-6);
        assert!(matches!(stroke.paint, SvgPaint::Solid(_)));
        Ok(())
    }

    #[test]
    fn use_symbol_scales_viewbox_and_inherits_gradient_href_and_percent_rect() -> Result<(), String>
    {
        // Spec: SVG 2 §5.6 (`<use>` -> `<symbol viewBox>`), §13.2.2 (gradient `href`), §7.10 (`%`).
        let stop_a = SvgNode::new("stop", &[("offset", "0%"), ("stop-color", "#112233")], &[]);
        let stop_b = SvgNode::new(
            "stop",
            &[("offset", "100%"), ("stop-color", "#445566")],
            &[],
        );
        let base_stops = [stop_a, stop_b];
        let base_grad = SvgNode::new("linearGradient", &[("id", "baseGrad")], &base_stops);
        let child_grad = SvgNode::new(
            "linearGradient",
            &[("id", "childGrad"), ("href", "#baseGrad"), ("y2", "100%")],
            &[],
        );
        let sym_rect = SvgNode::new(
            "rect",
            &[
                ("x", "0"),
                ("y", "0"),
                ("width", "100%"),
                ("height", "100%"),
            ],
            &[],
        );
        let sym_children = [sym_rect];
        let symbol = SvgNode::new(
            "symbol",
            &[("id", "icon"), ("viewBox", "0 0 100 100")],
            &sym_children,
        );
        let def_children = [child_grad, base_grad, symbol];
        let defs = SvgNode::new("defs", &[], &def_children);
        let used = SvgNode::new(
            "use",
            &[
                ("href", "#icon"),
                ("x", "10"),
                ("y", "20"),
                ("width", "50"),
                ("height", "50"),
                ("fill", "url(#childGrad)"),
            ],
            &[],
        );
        let root_children = [defs, used];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 200 200")], &root_children);
        let draws = collect_svg_node_draws(&svg, 200.0, 200.0, Rgba::BLACK);
        assert_eq!(draws.len(), 1);
        let SvgDraw::Path(path_draw) = &draws[0] else {
            return Err("expected SvgDraw::Path".to_owned());
        };
        // Symbol viewBox 0..100 mapped into use 50x50 at (10,20) => scale 0.5, translate (10, 20).
        assert!((path_draw.transform[0] - 0.5).abs() < 1e-6);
        assert!((path_draw.transform[3] - 0.5).abs() < 1e-6);
        assert!((path_draw.transform[4] - 10.0).abs() < 1e-6);
        assert!((path_draw.transform[5] - 20.0).abs() < 1e-6);
        // Inherited stops from #baseGrad + overridden y2=1.0 on #childGrad.
        let Some((SvgPaint::Linear(grad), _, _)) = &path_draw.fill else {
            return Err("expected inherited linear gradient fill".to_owned());
        };
        assert_eq!(grad.stops.len(), 2);
        assert!((grad.end[1] - 1.0).abs() < 1e-6);
        // Default `gradientUnits="objectBoundingBox"` scales across the 50x50 shape at (10,20).
        assert!((grad.units.translate_x - 10.0).abs() < 1e-6);
        assert!((grad.units.translate_y - 20.0).abs() < 1e-6);
        assert!((grad.units.scale_x - 50.0).abs() < 1e-6);
        assert!((grad.units.scale_y - 50.0).abs() < 1e-6);
        // `width="100%"` inside 100x100 symbol viewBox => rect extends to 100.0.
        assert!(path_draw.ops.iter().any(|op| matches!(
            op,
            SvgPathOp::LineTo([x, y]) if (*x - 100.0).abs() < 1e-6 && (*y - 100.0).abs() < 1e-6
        )));
        Ok(())
    }

    #[test]
    fn radial_gradient_currentcolor_and_inline_style_resolve_in_viewport_coords()
    -> Result<(), String> {
        // Spec: SVG 2 §6 (inline `style`), §13.2.2–§13.2.3 (`radialGradient`, `currentColor`, `userSpaceOnUse`).
        let stop0 = SvgNode::new(
            "stop",
            &[
                ("offset", "0%"),
                ("style", "stop-color: currentColor; stop-opacity: 0.5"),
            ],
            &[],
        );
        let stop1 = SvgNode::new(
            "stop",
            &[("offset", "100%"), ("stop-color", "#0000ff")],
            &[],
        );
        let r_stops = [stop0, stop1];
        let rad = SvgNode::new(
            "radialGradient",
            &[("id", "rg"), ("cx", "50%"), ("cy", "50%"), ("r", "50%")],
            &r_stops,
        );
        let def_children = [rad];
        let defs = SvgNode::new("defs", &[], &def_children);
        let rect = SvgNode::new(
            "rect",
            &[
                ("x", "10"),
                ("y", "20"),
                ("width", "100"),
                ("height", "60"),
                ("style", "fill: url(#rg); opacity: 0.8"),
            ],
            &[],
        );
        let root_children = [defs, rect];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 200 100")], &root_children);
        let draws = collect_svg_node_draws(&svg, 200.0, 100.0, Rgba::new(0.0, 1.0, 0.0, 1.0));
        assert_eq!(draws.len(), 1);
        let SvgDraw::Path(path_draw) = &draws[0] else {
            return Err("expected SvgDraw::Path".to_owned());
        };
        let Some((rg, _, opacity)) = &path_draw.radial_fill else {
            return Err("expected radial gradient fill".to_owned());
        };
        assert!((*opacity - 0.8).abs() < 1e-6);
        assert!((rg.cx - 60.0).abs() < 1e-6);
        assert!((rg.cy - 50.0).abs() < 1e-6);
        assert!((rg.rx - 50.0).abs() < 1e-6);
        assert!((rg.ry - 30.0).abs() < 1e-6);
        assert!((rg.stops[0].1.g - 1.0).abs() < 1e-6);
        assert!((rg.stops[0].1.a - 0.5).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn rotated_radial_gradient_and_alpha_mask_preserve_radii_and_shared_mask() -> Result<(), String>
    {
        // Spec: SVG 2 §13.2.3 & CSS Masking 1 §7 — `rotate(90) scale(40 80)` maps
        // the unit circle to rx=80, ry=40, and `<g mask="url(#m)">` shares one mask Arc.
        let s0 = SvgNode::new(
            "stop",
            &[("stop-color", "#d9d9d9"), ("stop-opacity", "0.1")],
            &[],
        );
        let s1 = SvgNode::new(
            "stop",
            &[
                ("offset", "0.8"),
                ("stop-color", "#d9d9d9"),
                ("stop-opacity", "0"),
            ],
            &[],
        );
        let stops = [s0, s1];
        let rg = SvgNode::new(
            "radialGradient",
            &[
                ("id", "rg"),
                ("cx", "0"),
                ("cy", "0"),
                ("r", "1"),
                ("gradientUnits", "userSpaceOnUse"),
                (
                    "gradientTransform",
                    "translate(100 50) rotate(90) scale(40 80)",
                ),
            ],
            &stops,
        );
        let defs_children = [rg];
        let defs = SvgNode::new("defs", &[], &defs_children);
        let mask_rect = SvgNode::new(
            "rect",
            &[("width", "200"), ("height", "100"), ("fill", "url(#rg)")],
            &[],
        );
        let mask_children = [mask_rect];
        let mask = SvgNode::new(
            "mask",
            &[("id", "m"), ("style", "mask-type:alpha")],
            &mask_children,
        );
        let p1 = SvgNode::new(
            "path",
            &[
                ("d", "M0 0 L100 100"),
                ("stroke", "#000000"),
                ("stroke-width", "2"),
            ],
            &[],
        );
        let p2 = SvgNode::new(
            "path",
            &[
                ("d", "M100 0 L0 100"),
                ("stroke", "#000000"),
                ("stroke-width", "2"),
            ],
            &[],
        );
        let g_children = [p1, p2];
        let group = SvgNode::new("g", &[("mask", "url(#m)")], &g_children);
        let root_children = [mask, group, defs];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 200 100")], &root_children);

        let draws = collect_svg_node_draws(&svg, 200.0, 100.0, Rgba::BLACK);
        assert_eq!(draws.len(), 2);
        let (SvgDraw::Path(d0), SvgDraw::Path(d1)) = (&draws[0], &draws[1]) else {
            return Err("expected two SvgDraw::Path items".to_owned());
        };
        let m0 = d0.mask.as_ref().ok_or("expected mask on first path")?;
        let m1 = d1.mask.as_ref().ok_or("expected mask on second path")?;
        assert!(
            Arc::ptr_eq(m0, m1),
            "siblings in masked group share one Arc"
        );
        assert_eq!(m0.len(), 1);
        let (rad, _, _) = m0[0]
            .radial_fill
            .as_ref()
            .ok_or("expected radial gradient in mask")?;
        assert!((rad.rx - 80.0).abs() < 1e-6, "got rx={}", rad.rx);
        assert!((rad.ry - 40.0).abs() < 1e-6, "got ry={}", rad.ry);
        assert!((rad.stops[0].1.a - 0.1).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn svg_clip_path_attaches_solid_white_mask_and_empty_clip_drops_target() -> Result<(), String> {
        // Spec: CSS Masking 1 §5.1 — `<clipPath>` clips its target group to
        // solid-white union geometry, and an empty `<clipPath>` clips everything.
        let clip_circle = SvgNode::new(
            "circle",
            &[("cx", "50"), ("cy", "50"), ("r", "25"), ("fill", "none")],
            &[],
        );
        let clip_children = [clip_circle];
        let clip = SvgNode::new(
            "clipPath",
            &[("id", "c"), ("clip-rule", "evenodd")],
            &clip_children,
        );
        let empty_clip = SvgNode::new("clipPath", &[("id", "empty")], &[]);
        let defs_children = [clip, empty_clip];
        let defs = SvgNode::new("defs", &[], &defs_children);

        let rect1 = SvgNode::new(
            "rect",
            &[("width", "100"), ("height", "100"), ("fill", "#ff0000")],
            &[],
        );
        let g1_children = [rect1];
        let g1 = SvgNode::new("g", &[("clip-path", "url(#c)")], &g1_children);

        let rect2 = SvgNode::new(
            "rect",
            &[("width", "100"), ("height", "100"), ("fill", "#00ff00")],
            &[],
        );
        let g2_children = [rect2];
        let g2 = SvgNode::new("g", &[("clip-path", "url(#empty)")], &g2_children);

        let root_children = [defs, g1, g2];
        let svg = SvgNode::new("svg", &[("viewBox", "0 0 100 100")], &root_children);
        let draws = collect_svg_node_draws(&svg, 100.0, 100.0, Rgba::BLACK);
        assert_eq!(draws.len(), 1, "empty clipPath must drop its target");
        let SvgDraw::Path(path) = &draws[0] else {
            return Err("expected SvgDraw::Path".to_owned());
        };
        let mask = path.mask.as_ref().ok_or("expected clipPath mask")?;
        assert_eq!(mask.len(), 1);
        let Some((SvgPaint::Solid(color), rule, opacity)) = &mask[0].fill else {
            return Err("expected solid white clip fill".to_owned());
        };
        assert_eq!(*color, Rgba::WHITE);
        assert_eq!(*rule, SvgFillRule::EvenOdd);
        assert!((*opacity - 1.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn sampled_svg_path_computes_length_midpoint_and_tangent() -> Result<(), String> {
        // Spec: SVG 2 §9.3 & §11.6.1 — arc-length sampling returns points and
        // tangent angles inside `[0, total_length]` and `None` outside.
        let line = SampledSvgPath::from_path_data("M 0 0 L 30 40");
        assert!((line.total_length() - 50.0).abs() < 1e-6);
        let (pt, angle) = line.sample(25.0).ok_or("expected midpoint sample")?;
        assert!((pt[0] - 15.0).abs() < 1e-6);
        assert!((pt[1] - 20.0).abs() < 1e-6);
        assert!((angle - 40.0_f64.atan2(30.0)).abs() < 1e-6);
        assert!(line.sample(-1.0).is_none());
        assert!(line.sample(51.0).is_none());

        // Full circle radius 100 centered at (100, 100): circumference ~ 2*pi*100.
        let circle = SampledSvgPath::from_path_data(
            "M100,100 m-100,0 a100,100 0 1,1 200,0 a100,100 0 1,1 -200,0",
        );
        let expected_len = std::f64::consts::TAU * 100.0;
        assert!(
            (circle.total_length() - expected_len).abs() < 1.0,
            "got len={}",
            circle.total_length()
        );
        // Quarter circumference from left (0,100) clockwise reaches top (100,0) with tangent angle ~0.
        let (top, top_angle) = circle
            .sample(circle.total_length() * 0.25)
            .ok_or("expected top sample")?;
        assert!((top[0] - 100.0).abs() < 1.0, "got top_x={}", top[0]);
        assert!(top[1].abs() < 1.0, "got top_y={}", top[1]);
        assert!(top_angle.abs() < 0.05, "got top_angle={top_angle}");
        Ok(())
    }
}
