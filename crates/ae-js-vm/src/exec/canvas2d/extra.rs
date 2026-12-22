use super::*;

impl<'gc> Interp<'gc> {
    pub(super) fn canvas_measure_text(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(arg(args, 0))?;
        let font = self.c2d_state(element).current.font.clone();
        let font_size = parse_font_size(&font);
        #[allow(clippy::cast_precision_loss)]
        let width = (text.chars().count() as f64) * font_size * 0.6;
        let ascent = font_size * 0.8;
        let descent = font_size * 0.2;
        let actual_ascent = font_size * 0.7;
        let actual_descent = font_size * 0.2;
        let proto = self.canvas_proto(TEXT_METRICS_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_TEXT_METRICS);
            cell.set_proto(token.field(proto));
            cell
        })?;
        let values = [
            ("\0width", width),
            ("\0actualBoundingBoxLeft", 0.0),
            ("\0actualBoundingBoxRight", width),
            ("\0fontBoundingBoxAscent", ascent),
            ("\0fontBoundingBoxDescent", descent),
            ("\0actualBoundingBoxAscent", actual_ascent),
            ("\0actualBoundingBoxDescent", actual_descent),
            ("\0emHeightAscent", ascent),
            ("\0emHeightDescent", descent),
            ("\0hangingBaseline", ascent),
            ("\0alphabeticBaseline", 0.0),
            ("\0ideographicBaseline", -descent),
        ];
        for (key, value) in values {
            self.def_val(
                cell,
                &PKey::Str(key.into()),
                Val::number(value),
                true,
                false,
                true,
            )?;
        }
        Ok(Val::from_cell(cell))
    }

    pub(super) fn is_canvas_style_object(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        Ok(matches!(
            self.kind(cell)?,
            KIND_CANVAS_GRADIENT | KIND_CANVAS_PATTERN
        ))
    }

    pub(super) fn canvas_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self.get_str(Val::from_cell(cache), key)?;
        proto
            .cell
            .ok_or_else(|| host("canvas prototype is not installed"))
    }
}

pub(super) fn transform_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

pub(super) fn mul_affine(lhs: [f64; 6], rhs: [f64; 6]) -> [f64; 6] {
    [
        lhs[0] * rhs[0] + lhs[2] * rhs[1],
        lhs[1] * rhs[0] + lhs[3] * rhs[1],
        lhs[0] * rhs[2] + lhs[2] * rhs[3],
        lhs[1] * rhs[2] + lhs[3] * rhs[3],
        lhs[0] * rhs[4] + lhs[2] * rhs[5] + lhs[4],
        lhs[1] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
    ]
}

pub(super) fn arg<'gc>(args: &[Val<'gc>], index: usize) -> Val<'gc> {
    args.get(index).copied().unwrap_or_else(Val::undef)
}

pub(super) fn checked_image_bytes(width: u32, height: u32) -> Option<usize> {
    let w = u64::from(width);
    let h = u64::from(height);
    if w > MAX_IMAGE_DATA_EDGE || h > MAX_IMAGE_DATA_EDGE {
        return None;
    }
    let bytes = w.checked_mul(h)?.checked_mul(4)?;
    if bytes > MAX_IMAGE_DATA_BYTES {
        return None;
    }
    usize::try_from(bytes).ok()
}

/// Resolves a stored CSS color to straight RGBA8 bytes in the canvas backing
/// color space (`srgb` or `display-p3`), applying CSS Color 4 §13.2 perceptual
/// Oklch chroma gamut mapping.
pub(super) fn resolve_fill(style: &str, display_p3: bool) -> [u8; 4] {
    parse_color(style).map_or([0, 0, 0, 255], |color| {
        if display_p3 {
            color.resolve_gamut_mapped_display_p3(Rgba::BLACK, false)
        } else {
            color.resolve_gamut_mapped_srgb(Rgba::BLACK, false)
        }
    })
}

/// HTML reflection of an unsigned long with `default` when the attribute is
/// missing, not a non-negative integer, or above `2^31 - 1`.
pub(super) fn reflected_unsigned(value: Option<&str>, default: u32) -> u32 {
    let Some(value) = value else {
        return default;
    };
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() && is_html_whitespace(bytes[index]) {
        index += 1;
    }
    if index >= bytes.len() || !bytes[index].is_ascii_digit() {
        return default;
    }
    let mut number: u64 = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        let digit = u64::from(bytes[index] - b'0');
        number = number.saturating_mul(10).saturating_add(digit);
        index += 1;
    }
    if number > 2_147_483_647 {
        return default;
    }
    u32::try_from(number).unwrap_or(default)
}

/// ASCII whitespace from WHATWG Infra.
fn is_html_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

/// Applies affine transform `ctm` to every coordinate in `ops`.
pub(super) fn transform_path_ops(ops: &[CanvasPathOp], ctm: [f64; 6]) -> Vec<CanvasPathOp> {
    if ctm == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] {
        return ops.to_vec();
    }
    ops.iter()
        .map(|op| match *op {
            CanvasPathOp::MoveTo { x, y } => {
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::MoveTo { x: p[0], y: p[1] }
            }
            CanvasPathOp::LineTo { x, y } => {
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::LineTo { x: p[0], y: p[1] }
            }
            CanvasPathOp::QuadTo { cx, cy, x, y } => {
                let c = transform_pt(ctm, cx, cy);
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::QuadTo {
                    cx: c[0],
                    cy: c[1],
                    x: p[0],
                    y: p[1],
                }
            }
            CanvasPathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                let c1 = transform_pt(ctm, c1x, c1y);
                let c2 = transform_pt(ctm, c2x, c2y);
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::CubicTo {
                    c1x: c1[0],
                    c1y: c1[1],
                    c2x: c2[0],
                    c2y: c2[1],
                    x: p[0],
                    y: p[1],
                }
            }
            CanvasPathOp::Close => CanvasPathOp::Close,
        })
        .collect()
}

/// Parses an SVG 2 §9.3 path data string into `CanvasPathOp` commands.
///
/// Spec: SVG 2 §9.3 (path data grammar) and Appendix B.2.4 (elliptical arc
/// conversion from endpoint to center parameterization). Malformed syntax stops
/// parsing at the offending token, preserving preceding valid segments per spec.
#[allow(clippy::too_many_lines)]
pub(super) fn parse_svg_path_data(input: &str, state: &mut Canvas2dState) {
    struct Cursor<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl Cursor<'_> {
        fn skip_ws_comma(&mut self) {
            while self.pos < self.bytes.len()
                && matches!(
                    self.bytes[self.pos],
                    b' ' | b'\t' | b'\r' | b'\n' | b'\x0C' | b','
                )
            {
                self.pos += 1;
            }
        }
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }
        fn next_flag(&mut self) -> Option<bool> {
            self.skip_ws_comma();
            match self.peek()? {
                b'0' => {
                    self.pos += 1;
                    Some(false)
                }
                b'1' => {
                    self.pos += 1;
                    Some(true)
                }
                _ => None,
            }
        }
        fn next_number(&mut self) -> Option<f64> {
            self.skip_ws_comma();
            let start = self.pos;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut has_digits = false;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                has_digits = true;
                self.pos += 1;
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    has_digits = true;
                    self.pos += 1;
                }
            }
            if !has_digits {
                self.pos = start;
                return None;
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                let exp_start = self.pos;
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                let mut exp_digits = false;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    exp_digits = true;
                    self.pos += 1;
                }
                if !exp_digits {
                    self.pos = exp_start;
                }
            }
            std::str::from_utf8(&self.bytes[start..self.pos])
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
        }
    }

    let mut cur = Cursor {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let mut cmd: u8 = 0;
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut last_ctrl: Option<[f64; 2]> = None;
    let mut prev_cmd: u8 = 0;

    loop {
        cur.skip_ws_comma();
        let Some(b) = cur.peek() else {
            break;
        };
        if b.is_ascii_alphabetic() {
            cmd = b;
            cur.pos += 1;
        } else if cmd == 0 {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                sx = cx;
                sy = cy;
                state.path.push(CanvasPathOp::MoveTo { x: cx, y: cy });
                state.subpath_start = Some([sx, sy]);
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
                // Subsequent coordinate pairs after M/m are implicit L/l (SVG 2 §9.3.2).
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'H' => {
                let Some(x) = cur.next_number() else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'V' => {
                let Some(y) = cur.next_number() else {
                    break;
                };
                cy = if rel { cy + y } else { y };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let (c1x, c1y, c2x, c2y, nx, ny) = if rel {
                    (cx + x1, cy + y1, cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x1, y1, x2, y2, x, y)
                };
                state.path.push(CanvasPathOp::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([c2x, c2y]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'S' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let [c1x, c1y] = if matches!(prev_cmd.to_ascii_uppercase(), b'C' | b'S')
                    && let Some([px, py]) = last_ctrl
                {
                    [2.0 * cx - px, 2.0 * cy - py]
                } else {
                    [cx, cy]
                };
                let (c2x, c2y, nx, ny) = if rel {
                    (cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x2, y2, x, y)
                };
                state.path.push(CanvasPathOp::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([c2x, c2y]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'Q' => {
                let (Some(qx), Some(qy), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let (qcx, qcy, nx, ny) = if rel {
                    (cx + qx, cy + qy, cx + x, cy + y)
                } else {
                    (qx, qy, x, y)
                };
                state.path.push(CanvasPathOp::QuadTo {
                    cx: qcx,
                    cy: qcy,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([qcx, qcy]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'T' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                let [qcx, qcy] = if matches!(prev_cmd.to_ascii_uppercase(), b'Q' | b'T')
                    && let Some([px, py]) = last_ctrl
                {
                    [2.0 * cx - px, 2.0 * cy - py]
                } else {
                    [cx, cy]
                };
                let (nx, ny) = if rel { (cx + x, cy + y) } else { (x, y) };
                state.path.push(CanvasPathOp::QuadTo {
                    cx: qcx,
                    cy: qcy,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([qcx, qcy]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'A' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(x_rot_deg),
                    Some(large_arc),
                    Some(sweep),
                    Some(x),
                    Some(y),
                ) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_flag(),
                    cur.next_flag(),
                    cur.next_number(),
                    cur.next_number(),
                )
                else {
                    break;
                };
                let (nx, ny) = if rel { (cx + x, cy + y) } else { (x, y) };
                svg_arc_to_cubics(
                    cx,
                    cy,
                    rx,
                    ry,
                    x_rot_deg,
                    large_arc,
                    sweep,
                    nx,
                    ny,
                    &mut state.path,
                );
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'Z' => {
                state.path.push(CanvasPathOp::Close);
                cx = sx;
                cy = sy;
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
                cmd = 0;
            }
            _ => break,
        }
    }
}

/// Converts an SVG elliptical arc (SVG 2 Appendix B.2.4) into cubic Bezier segments.
#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn svg_arc_to_cubics(
    x1: f64,
    y1: f64,
    rx_in: f64,
    ry_in: f64,
    x_rot_deg: f64,
    large_arc: bool,
    sweep: bool,
    x2: f64,
    y2: f64,
    out: &mut Vec<CanvasPathOp>,
) {
    if (x1 - x2).abs() < 1e-12 && (y1 - y2).abs() < 1e-12 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx < 1e-12 || ry < 1e-12 {
        out.push(CanvasPathOp::LineTo { x: x2, y: y2 });
        return;
    }
    let phi = x_rot_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx = (x1 - x2) * 0.5;
    let dy = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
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
    let denom = rx2 * y1p2 + ry2 * x1p2;
    if denom < 1e-18 {
        out.push(CanvasPathOp::LineTo { x: x2, y: y2 });
        return;
    }
    let num = (rx2 * ry2 - denom).max(0.0);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coeff = sign * (num / denom).sqrt();
    let cxp = coeff * (rx * y1p / ry);
    let cyp = coeff * (-ry * x1p / rx);
    let mid_x = f64::midpoint(x1, x2);
    let mid_y = f64::midpoint(y1, y2);
    let cx = cos_phi * cxp - sin_phi * cyp + mid_x;
    let cy = sin_phi * cxp + cos_phi * cyp + mid_y;
    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        if len < 1e-18 {
            return 0.0;
        }
        let ang = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -ang } else { ang }
    };
    let vx1 = (x1p - cxp) / rx;
    let vy1 = (y1p - cyp) / ry;
    let vx2 = (-x1p - cxp) / rx;
    let vy2 = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, vx1, vy1);
    let mut dtheta = vec_angle(vx1, vy1, vx2, vy2);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }
    let segs = (dtheta.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = dtheta / segs as f64;
    let k = (4.0 / 3.0) * (step * 0.25).tan();
    let map = |ux: f64, uy: f64| -> (f64, f64) {
        let ex = rx * ux;
        let ey = ry * uy;
        (
            cos_phi * ex - sin_phi * ey + cx,
            sin_phi * ex + cos_phi * ey + cy,
        )
    };
    for i in 0..segs {
        let a0 = theta1 + step * i as f64;
        let a1 = a0 + step;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let (c1x, c1y) = map(c0 - k * s0, s0 + k * c0);
        let (c2x, c2y) = map(c1 + k * s1, s1 - k * c1);
        let (ex, ey) = if i + 1 == segs { (x2, y2) } else { map(c1, s1) };
        out.push(CanvasPathOp::CubicTo {
            c1x,
            c1y,
            c2x,
            c2y,
            x: ex,
            y: ey,
        });
    }
}

pub(super) fn call_extra<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_CANVAS_IS_CONTEXT_LOST => {
            let _ = vm.ctx_element_checked(this)?;
            Ok(Val::bool(false))
        }
        N_CANVAS_IMAGE_SMOOTHING_ENABLED => {
            vm.canvas_state_bool(this, |s| s.image_smoothing_enabled)
        }
        N_CANVAS_IMAGE_SMOOTHING_ENABLED_SET => {
            let value = vm.to_boolean(arg(0))?;
            vm.canvas_set_state_bool(this, value, |s, v| s.image_smoothing_enabled = v)
        }
        N_CANVAS_IMAGE_SMOOTHING_QUALITY => {
            vm.canvas_state_string(this, |s| &s.image_smoothing_quality)
        }
        N_CANVAS_IMAGE_SMOOTHING_QUALITY_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.image_smoothing_quality),
            &["low", "medium", "high"],
        ),
        N_CANVAS_CREATE_LINEAR_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 4)?;
            if let Some(values) = values {
                vm.canvas_create_gradient(0, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_RADIAL_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 6)?;
            if let Some(values) = values {
                if values[2] < 0.0 || values[5] < 0.0 {
                    return Err(vm.dom_exception(
                        "IndexSizeError",
                        "createRadialGradient radii must be non-negative",
                    ));
                }
                vm.canvas_create_gradient(1, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_CONIC_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 3)?;
            if let Some(values) = values {
                vm.canvas_create_gradient(2, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_PATTERN => vm.canvas_create_pattern(this, arg(0), arg(1)),
        N_CANVAS_FILTER => vm.canvas_state_string(this, |s| &s.filter),
        N_CANVAS_FILTER_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.filter);
        }),
        N_CANVAS_IS_POINT_IN_PATH => vm.canvas_is_point_in_path(this, args, false),
        N_CANVAS_IS_POINT_IN_STROKE => vm.canvas_is_point_in_path(this, args, true),
        N_CANVAS_DRAW_FOCUS_IF_NEEDED => vm.canvas_draw_focus_if_needed(this, args),
        N_CANVAS_LANG => vm.canvas_state_string(this, |s| &s.lang),
        N_CANVAS_LANG_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.lang);
        }),
        N_CANVAS_TEXT_ALIGN => vm.canvas_state_string(this, |s| &s.text_align),
        N_CANVAS_TEXT_ALIGN_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_align),
            &["start", "end", "left", "right", "center"],
        ),
        N_CANVAS_TEXT_BASELINE => vm.canvas_state_string(this, |s| &s.text_baseline),
        N_CANVAS_TEXT_BASELINE_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_baseline),
            &[
                "top",
                "hanging",
                "middle",
                "alphabetic",
                "ideographic",
                "bottom",
            ],
        ),
        N_CANVAS_DIRECTION => vm.canvas_state_string(this, |s| &s.direction),
        N_CANVAS_DIRECTION_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.direction),
            &["ltr", "rtl", "inherit"],
        ),
        N_CANVAS_LETTER_SPACING => vm.canvas_state_string(this, |s| &s.letter_spacing),
        N_CANVAS_LETTER_SPACING_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.letter_spacing);
        }),
        N_CANVAS_FONT_KERNING => vm.canvas_state_string(this, |s| &s.font_kerning),
        N_CANVAS_FONT_KERNING_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_kerning),
            &["auto", "normal", "none"],
        ),
        N_CANVAS_FONT_STRETCH => vm.canvas_state_string(this, |s| &s.font_stretch),
        N_CANVAS_FONT_STRETCH_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_stretch),
            &[
                "ultra-condensed",
                "extra-condensed",
                "condensed",
                "semi-condensed",
                "normal",
                "semi-expanded",
                "expanded",
                "extra-expanded",
                "ultra-expanded",
            ],
        ),
        N_CANVAS_FONT_VARIANT_CAPS => vm.canvas_state_string(this, |s| &s.font_variant_caps),
        N_CANVAS_FONT_VARIANT_CAPS_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_variant_caps),
            &[
                "normal",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ],
        ),
        N_CANVAS_TEXT_RENDERING => vm.canvas_state_string(this, |s| &s.text_rendering),
        N_CANVAS_TEXT_RENDERING_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_rendering),
            &[
                "auto",
                "optimizeSpeed",
                "optimizeLegibility",
                "geometricPrecision",
            ],
        ),
        N_CANVAS_WORD_SPACING => vm.canvas_state_string(this, |s| &s.word_spacing),
        N_CANVAS_WORD_SPACING_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.word_spacing);
        }),
        N_CANVAS_GRADIENT_ADD_COLOR_STOP => vm.canvas_gradient_add_color_stop(this, arg(0), arg(1)),
        N_CANVAS_PATTERN_SET_TRANSFORM => vm.canvas_pattern_set_transform(this, arg(0)),
        N_TEXT_METRICS_WIDTH..=N_TEXT_METRICS_IDEOGRAPHIC => vm.text_metrics_value(this, id),
        N_IMAGE_DATA_WIDTH..=N_IMAGE_DATA_COLOR_SPACE => vm.image_data_attribute(this, id),
        N_OFFSCREEN_CANVAS_CTOR => vm.offscreen_canvas_constructor(args, new_target, construct),
        N_OFFSCREEN_WIDTH => vm.offscreen_dimension(this, "width"),
        N_OFFSCREEN_WIDTH_SET => vm.offscreen_set_dimension(this, "width", arg(0)),
        N_OFFSCREEN_HEIGHT => vm.offscreen_dimension(this, "height"),
        N_OFFSCREEN_HEIGHT_SET => vm.offscreen_set_dimension(this, "height", arg(0)),
        N_OFFSCREEN_GET_CONTEXT => vm.offscreen_get_context(this, args),
        N_OFFSCREEN_TRANSFER_TO_BITMAP => vm.offscreen_transfer_to_image_bitmap(this),
        N_OFFSCREEN_CONVERT_TO_BLOB => vm.offscreen_convert_to_blob(this, arg(0)),
        N_OFFSCREEN_ON_CONTEXT_LOST => vm.offscreen_event_handler(this, true),
        N_OFFSCREEN_ON_CONTEXT_LOST_SET => vm.offscreen_set_event_handler(this, true, arg(0)),
        N_OFFSCREEN_ON_CONTEXT_RESTORED => vm.offscreen_event_handler(this, false),
        N_OFFSCREEN_ON_CONTEXT_RESTORED_SET => vm.offscreen_set_event_handler(this, false, arg(0)),
        N_IMAGE_BITMAP_WIDTH => vm.image_bitmap_dimension(this, "width"),
        N_IMAGE_BITMAP_HEIGHT => vm.image_bitmap_dimension(this, "height"),
        N_IMAGE_BITMAP_CLOSE => vm.image_bitmap_close(this),
        N_IBR_CANVAS => vm.bitmap_renderer_canvas(this),
        N_IBR_TRANSFER_FROM_IMAGE_BITMAP => {
            vm.bitmap_renderer_transfer_from_image_bitmap(this, arg(0))
        }
        N_CANVAS_TO_DATA_URL => vm.canvas_to_data_url(this, arg(0)),
        N_CANVAS_TO_BLOB => vm.canvas_to_blob(this, args, arg(0)),
        N_CANVAS_TRANSFER_CONTROL => vm.canvas_transfer_control_to_offscreen(this),
        _ => Err(host("unknown canvas extension native id")),
    }
}

impl<'gc> Interp<'gc> {
    fn canvas_state_string(
        &mut self,
        this: Val<'gc>,
        field: CanvasStringField,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = field(&self.c2d_state(element).current).to_owned();
        self.new_string(&text)
    }

    fn canvas_state_bool(
        &mut self,
        this: Val<'gc>,
        field: fn(&CanvasSaved) -> bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        Ok(Val::bool(field(&self.c2d_state(element).current)))
    }

    fn canvas_set_state_bool(
        &mut self,
        this: Val<'gc>,
        value: bool,
        set: fn(&mut CanvasSaved, bool),
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        set(&mut self.c2d_state(element).current, value);
        Ok(Val::undef())
    }

    fn canvas_set_state_string(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        set: CanvasStringSet,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(value)?;
        set(&mut self.c2d_state(element).current, &text);
        Ok(Val::undef())
    }

    fn canvas_set_state_enum(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        set: CanvasStringSet,
        allowed: &[&str],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(value)?;
        if allowed.contains(&text.as_str()) {
            set(&mut self.c2d_state(element).current, &text);
        }
        Ok(Val::undef())
    }

    fn canvas_finite_args(
        &mut self,
        args: &[Val<'gc>],
        count: usize,
    ) -> Result<Option<Vec<f64>>, Fail<'gc>> {
        let mut values = Vec::with_capacity(count);
        for index in 0..count {
            let value = args.get(index).copied().unwrap_or_else(Val::undef);
            let number = self.to_number(value)?;
            if !number.is_finite() {
                return Err(self.type_error("double argument is not finite"));
            }
            values.push(number);
        }
        Ok(Some(values))
    }

    fn canvas_create_gradient(&mut self, kind: u32, params: &[f64]) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(GRADIENT_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_GRADIENT);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(kind);
            cell
        })?;
        let stops = self.new_array()?;
        self.def_val(
            cell,
            &PKey::Str(KEY_GRADIENT_STOPS.into()),
            stops,
            true,
            false,
            true,
        )?;
        let params_array = self.new_array()?;
        for (index, value) in params.iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(params_array, idx, Val::number(*value))?;
        }
        #[allow(clippy::cast_precision_loss)]
        self.set_length(params_array, params.len() as f64)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_GRADIENT_TYPE.into()),
            Val::number(f64::from(kind)),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0params".into()),
            params_array,
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn canvas_gradient_add_color_stop(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        color: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_GRADIENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let offset = self.to_number(offset)?;
        if !offset.is_finite() {
            return Err(self.type_error("CanvasGradient stop offset is not finite"));
        }
        if !(0.0..=1.0).contains(&offset) {
            return Err(self.dom_exception(
                "IndexSizeError",
                "CanvasGradient color stop offset must be in [0, 1]",
            ));
        }
        let color_text = self.to_string(color)?;
        if parse_color(&color_text).is_err() {
            return Err(self.dom_exception(
                "SyntaxError",
                "CanvasGradient color stop is not a valid CSS color",
            ));
        }
        let stops = self.get_str(Val::from_cell(cell), KEY_GRADIENT_STOPS)?;
        let length = self.get_str(stops, "length")?;
        let length = self.as_number(length).unwrap_or(0.0).max(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = length as u32;
        let stop = self.new_object()?;
        let color_v = self.new_string(&color_text)?;
        self.create_data_str(stop, "offset", Val::number(offset))?;
        self.create_data_str(stop, "color", color_v)?;
        self.create_data_index(stops, index, stop)?;
        self.set_length(stops, f64::from(index.saturating_add(1)))?;
        Ok(Val::undef())
    }

    fn canvas_create_pattern(
        &mut self,
        this: Val<'gc>,
        image: Val<'gc>,
        repetition: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.ctx_element_checked(this)?;
        let repetition = if self.is_null(repetition) {
            String::new()
        } else {
            self.to_string(repetition)?
        };
        let repetition = if repetition.is_empty() {
            "repeat".to_owned()
        } else {
            repetition
        };
        if !matches!(
            repetition.as_str(),
            "repeat" | "repeat-x" | "repeat-y" | "no-repeat"
        ) {
            return Ok(Val::null());
        }
        let Some(source_element) = self.canvas_image_source_element(image)? else {
            return Ok(Val::null());
        };
        let width = self.bitmap_axis(source_element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(source_element, "height", DEFAULT_HEIGHT)?;
        if width == 0 || height == 0 {
            return Ok(Val::null());
        }
        let proto = self.canvas_proto(PATTERN_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_PATTERN);
            cell.set_proto(token.field(proto));
            cell.set_text(source_element.to_string());
            cell.set_name(repetition);
            cell
        })?;
        let identity = self.new_array()?;
        for (index, value) in [1.0, 0.0, 0.0, 1.0, 0.0, 0.0].iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(identity, idx, Val::number(*value))?;
        }
        self.set_length(identity, 6.0)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_PATTERN_TRANSFORM.into()),
            identity,
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn canvas_pattern_set_transform(
        &mut self,
        this: Val<'gc>,
        transform: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_PATTERN {
            return Err(self.type_error("Illegal invocation"));
        }
        let mut matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        if !self.is_undefined(transform) && !self.is_null(transform) {
            if !self.is_object(transform)? {
                return Err(self.type_error("DOMMatrix2DInit must be an object"));
            }
            let fields = [
                ("a", 1.0),
                ("b", 0.0),
                ("c", 0.0),
                ("d", 1.0),
                ("e", 0.0),
                ("f", 0.0),
            ];
            for (index, (name, default)) in fields.iter().enumerate() {
                let value = self.get_str(transform, name)?;
                let number = if self.is_undefined(value) {
                    *default
                } else {
                    self.to_number(value)?
                };
                matrix[index] = number;
            }
            if !matrix.iter().all(|v| v.is_finite()) {
                return Ok(Val::undef());
            }
        }
        let array = self.new_array()?;
        for (index, value) in matrix.iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(array, idx, Val::number(*value))?;
        }
        self.set_length(array, 6.0)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_PATTERN_TRANSFORM.into()),
            array,
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    /// Resolves a `CanvasImageSource` union argument to a host canvas element
    /// handle. Returns `Ok(None)` for a source type without canvas pixels.
    pub(super) fn canvas_image_source_element(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<u64>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not a CanvasImageSource"));
        };
        match self.kind(cell)? {
            KIND_DOM_NODE => {
                let handle = self.dom_cell_handle(cell)?;
                let node_type = self.dom_host_call(|host| host.node_type(handle))?;
                if node_type != 1 {
                    return Err(self.type_error("parameter 1 is not a CanvasImageSource"));
                }
                let local = self.dom_host_call(|host| host.local_name(handle))?;
                let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
                if ns.as_deref() == Some(HTML_NAMESPACE) && local == "canvas" {
                    Ok(Some(handle))
                } else if matches!(local.as_str(), "img" | "video") {
                    Ok(None)
                } else {
                    Err(self.type_error("parameter 1 is not a CanvasImageSource"))
                }
            }
            KIND_OFFSCREEN_CANVAS | KIND_IMAGE_BITMAP => {
                let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
                Ok(text.parse::<u64>().ok())
            }
            _ => Err(self.type_error("parameter 1 is not a CanvasImageSource")),
        }
    }

    fn canvas_is_point_in_path(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        stroke: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let first = args.first().copied().unwrap_or_else(Val::undef);
        let path_key = self.path2d_key(first)?;
        if path_key.is_some() && args.len() < 3 {
            return Err(self.type_error(&format!(
                "3 arguments required, but only {} present",
                args.len()
            )));
        }
        let (x_val, y_val, rule_val) = if path_key.is_some() {
            (
                args.get(1).copied().unwrap_or_else(Val::undef),
                args.get(2).copied().unwrap_or_else(Val::undef),
                args.get(3).copied().unwrap_or_else(Val::undef),
            )
        } else {
            (
                first,
                args.get(1).copied().unwrap_or_else(Val::undef),
                args.get(2).copied().unwrap_or_else(Val::undef),
            )
        };
        let x = self.to_number(x_val)?;
        let y = self.to_number(y_val)?;
        if !x.is_finite() || !y.is_finite() {
            return Ok(Val::bool(false));
        }
        let even_odd = if self.is_undefined(rule_val) {
            false
        } else {
            self.to_string(rule_val)? == "evenodd"
        };
        let (ctm, current_path) = {
            let st = self.c2d_state(element);
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
            )
        };
        let commands = match path_key {
            Some(key) => self
                .canvas2d
                .get(&key)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => current_path,
        };
        // The query point is in canvas coordinate space unaffected by the
        // current transform; the current path was transformed when built and a
        // Path2D is transformed by the current matrix here.
        let point = [x, y];
        if commands.is_empty() {
            return Ok(Val::bool(false));
        }
        if stroke {
            let [a, b, c, d, _, _] = ctm;
            let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
            let half = (self.c2d_state(element).current.line_width * scale.max(1e-6)) * 0.5;
            Ok(Val::bool(point_in_stroke(
                point[0], point[1], &commands, half,
            )))
        } else {
            Ok(Val::bool(point_in_path(
                point[0], point[1], &commands, even_odd,
            )))
        }
    }

    fn canvas_draw_focus_if_needed(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let first = args.first().copied().unwrap_or_else(Val::undef);
        let path_key = self.path2d_key(first)?;
        let element_arg = if path_key.is_some() {
            args.get(1).copied().unwrap_or_else(Val::undef)
        } else {
            first
        };
        if self.is_undefined(element_arg) {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.dom_node_argument(element_arg)?;
        let node_type = self.dom_host_call(|host| host.node_type(target))?;
        if node_type != 1 {
            return Err(self.type_error("parameter is not of type 'Element'"));
        }
        let focused = self.dom_host_call(|host| host.focused_element())?;
        let Some(focused) = focused else {
            return Ok(Val::undef());
        };
        let contains = self.dom_host_call(|host| host.contains(target, focused))?;
        if !contains {
            return Ok(Val::undef());
        }
        let (ctm, current_path) = {
            let st = self.c2d_state(element);
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
            )
        };
        let commands = match path_key {
            Some(key) => self
                .canvas2d
                .get(&key)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => current_path,
        };
        if commands.is_empty() {
            return Ok(Val::undef());
        }
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let [a, b, c, d, _, _] = ctm;
        let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
        let stroke = CanvasStroke {
            width: scale.max(1.0),
            cap: CanvasLineCap::Butt,
            join: CanvasLineJoin::Miter,
            miter_limit: 10.0,
        };
        let display_p3 = self.context_is_display_p3(cell)?;
        let color = resolve_fill("black", display_p3);
        self.dom_host_call(|host| {
            host.canvas_stroke_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha: 1.0,
                    blend: CanvasBlend::SourceOver,
                    even_odd: false,
                },
                stroke,
            )
        })?;
        Ok(Val::undef())
    }

    fn text_metrics_value(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_TEXT_METRICS {
            return Err(self.type_error("Illegal invocation"));
        }
        let key = match id {
            N_TEXT_METRICS_WIDTH => "\0width",
            N_TEXT_METRICS_ACTUAL_LEFT => "\0actualBoundingBoxLeft",
            N_TEXT_METRICS_ACTUAL_RIGHT => "\0actualBoundingBoxRight",
            N_TEXT_METRICS_FONT_ASCENT => "\0fontBoundingBoxAscent",
            N_TEXT_METRICS_FONT_DESCENT => "\0fontBoundingBoxDescent",
            N_TEXT_METRICS_ACTUAL_ASCENT => "\0actualBoundingBoxAscent",
            N_TEXT_METRICS_ACTUAL_DESCENT => "\0actualBoundingBoxDescent",
            N_TEXT_METRICS_EM_ASCENT => "\0emHeightAscent",
            N_TEXT_METRICS_EM_DESCENT => "\0emHeightDescent",
            N_TEXT_METRICS_HANGING => "\0hangingBaseline",
            N_TEXT_METRICS_ALPHABETIC => "\0alphabeticBaseline",
            N_TEXT_METRICS_IDEOGRAPHIC => "\0ideographicBaseline",
            _ => return Ok(Val::number(0.0)),
        };
        let value = self.get_str(Val::from_cell(cell), key)?;
        if self.is_undefined(value) {
            Ok(Val::number(0.0))
        } else {
            let number = self.to_number(value)?;
            Ok(Val::number(number))
        }
    }

    fn image_data_attribute(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let proto = self
            .scope
            .read_field(cell, |cell_ref| cell_ref.proto())
            .map_err(fail_gc)?;
        let expected = self.canvas_proto(IMAGE_DATA_PROTO_KEY)?;
        if proto != Some(expected) {
            return Err(self.type_error("Illegal invocation"));
        }
        let key = match id {
            N_IMAGE_DATA_WIDTH => "width",
            N_IMAGE_DATA_HEIGHT => "height",
            N_IMAGE_DATA_DATA => "data",
            N_IMAGE_DATA_PIXEL_FORMAT => "pixelFormat",
            N_IMAGE_DATA_COLOR_SPACE => "colorSpace",
            _ => return Ok(Val::undef()),
        };
        let value = self.get_str(this, key)?;
        if !self.is_undefined(value) {
            return Ok(value);
        }
        match id {
            N_IMAGE_DATA_WIDTH | N_IMAGE_DATA_HEIGHT => Ok(Val::number(0.0)),
            N_IMAGE_DATA_DATA => Ok(Val::undef()),
            N_IMAGE_DATA_PIXEL_FORMAT => self.new_string("rgba-unorm8"),
            N_IMAGE_DATA_COLOR_SPACE => self.new_string("srgb"),
            _ => Ok(Val::undef()),
        }
    }
}

fn parse_font_size(font: &str) -> f64 {
    let lower = font.to_ascii_lowercase();
    let Some(px) = lower.find("px") else {
        return 10.0;
    };
    let bytes = lower.as_bytes();
    let mut end = px;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    let Ok(size) = lower[start..end].parse::<f64>() else {
        return 10.0;
    };
    if size.is_finite() && size > 0.0 {
        size
    } else {
        10.0
    }
}

fn flatten_path(commands: &[CanvasPathOp]) -> Vec<Vec<[f64; 2]>> {
    let mut polygons: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut current: Vec<[f64; 2]> = Vec::new();
    let mut cursor = [0.0, 0.0];
    let mut start = [0.0, 0.0];
    let steps = 16usize;
    for op in commands {
        match *op {
            CanvasPathOp::MoveTo { x, y } => {
                if !current.is_empty() {
                    polygons.push(std::mem::take(&mut current));
                }
                current.push([x, y]);
                cursor = [x, y];
                start = [x, y];
            }
            CanvasPathOp::LineTo { x, y } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                current.push([x, y]);
                cursor = [x, y];
            }
            CanvasPathOp::QuadTo { cx, cy, x, y } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                let p0 = cursor;
                for step in 1..=steps {
                    let t = step as f64 / steps as f64;
                    let u = 1.0 - t;
                    let px = u * u * p0[0] + 2.0 * u * t * cx + t * t * x;
                    let py = u * u * p0[1] + 2.0 * u * t * cy + t * t * y;
                    current.push([px, py]);
                }
                cursor = [x, y];
            }
            CanvasPathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                let p0 = cursor;
                for step in 1..=steps {
                    let t = step as f64 / steps as f64;
                    let u = 1.0 - t;
                    let px = u * u * u * p0[0]
                        + 3.0 * u * u * t * c1x
                        + 3.0 * u * t * t * c2x
                        + t * t * t * x;
                    let py = u * u * u * p0[1]
                        + 3.0 * u * u * t * c1y
                        + 3.0 * u * t * t * c2y
                        + t * t * t * y;
                    current.push([px, py]);
                }
                cursor = [x, y];
            }
            CanvasPathOp::Close => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                if current.last().copied() != Some(start) {
                    current.push(start);
                }
                polygons.push(std::mem::take(&mut current));
                cursor = start;
            }
        }
    }
    if !current.is_empty() {
        polygons.push(current);
    }
    polygons
}

fn point_in_path(x: f64, y: f64, commands: &[CanvasPathOp], even_odd: bool) -> bool {
    let polygons = flatten_path(commands);
    let mut winding = 0i32;
    let mut crossings = 0u32;
    for polygon in polygons {
        let count = polygon.len();
        if count < 2 {
            continue;
        }
        for index in 0..count {
            let a = polygon[index];
            let b = polygon[(index + 1) % count];
            if (a[1] > y) != (b[1] > y) {
                let t = (y - a[1]) / (b[1] - a[1]);
                let cross_x = a[0] + t * (b[0] - a[0]);
                if x < cross_x {
                    crossings = crossings.wrapping_add(1);
                }
            }
            let left = (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]);
            if a[1] <= y {
                if b[1] > y && left > 0.0 {
                    winding += 1;
                }
            } else if b[1] <= y && left < 0.0 {
                winding -= 1;
            }
        }
    }
    if even_odd {
        crossings % 2 == 1
    } else {
        winding != 0
    }
}

fn point_in_stroke(x: f64, y: f64, commands: &[CanvasPathOp], half_width: f64) -> bool {
    let polygons = flatten_path(commands);
    let limit = half_width * half_width;
    for polygon in polygons {
        if polygon.len() == 1 {
            let p = polygon[0];
            let dx = x - p[0];
            let dy = y - p[1];
            if dx * dx + dy * dy <= limit {
                return true;
            }
            continue;
        }
        for pair in polygon.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len2 = dx * dx + dy * dy;
            let t = if len2 <= 1e-18 {
                0.0
            } else {
                (((x - a[0]) * dx + (y - a[1]) * dy) / len2).clamp(0.0, 1.0)
            };
            let px = a[0] + t * dx;
            let py = a[1] + t * dy;
            let ex = x - px;
            let ey = y - py;
            if ex * ex + ey * ey <= limit {
                return true;
            }
        }
    }
    false
}

// --- PNG encoding for canvas.toDataURL / toBlob / OffscreenCanvas.convertToBlob ---

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn png_adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(&crc_data).to_be_bytes());
    out
}

fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(
        usize::try_from(height).unwrap_or(0).saturating_mul(
            usize::try_from(width)
                .unwrap_or(0)
                .saturating_mul(4)
                .saturating_add(1),
        ),
    );
    let stride = usize::try_from(width).unwrap_or(0).saturating_mul(4);
    for row in 0..usize::try_from(height).unwrap_or(0) {
        raw.push(0);
        let start = row.saturating_mul(stride);
        let end = start.saturating_add(stride);
        if let Some(slice) = rgba.get(start..end) {
            raw.extend_from_slice(slice);
        } else {
            raw.resize(raw.len().saturating_add(stride), 0);
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + 7 + raw.len() / 65535 * 5);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    loop {
        let remaining = raw.len().saturating_sub(offset);
        let chunk_len = remaining.min(65_535);
        let last = offset + chunk_len >= raw.len();
        zlib.push(u8::from(last));
        let len = u16::try_from(chunk_len).unwrap_or(u16::MAX);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
        if last {
            break;
        }
    }
    zlib.extend_from_slice(&png_adler32(&raw).to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&png_chunk(b"IDAT", &zlib));
    out.extend_from_slice(&png_chunk(b"IEND", &[]));
    out
}

impl<'gc> Interp<'gc> {
    fn canvas_hidden_element(&mut self) -> Result<u64, Fail<'gc>> {
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        self.dom_host_call(|host| host.create_element_in(document, "canvas"))
    }

    fn encode_canvas_element_png(&mut self, element: u64) -> Result<Option<Vec<u8>>, Fail<'gc>> {
        let width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let (_, rgba) = self.dom_host_call(|host| {
            host.canvas_read_pixels(element, width, height, 0, 0, width, height)
        })?;
        Ok(Some(encode_png_rgba(width, height, &rgba)))
    }

    fn offscreen_element(&mut self, this: Val<'gc>) -> Result<(Gc<'gc, JsCell>, u64), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_OFFSCREEN_CANVAS {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        let element = text
            .parse::<u64>()
            .map_err(|_| host("OffscreenCanvas holds a corrupt canvas handle"))?;
        Ok((cell, element))
    }

    pub(super) fn offscreen_wrapper_for_element(
        &mut self,
        element: u64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let key = format!("osc{element}");
        let cached = self.get_str(cache, &key)?;
        if self.is_undefined(cached) {
            return Err(host("OffscreenCanvas wrapper is missing"));
        }
        Ok(cached)
    }

    fn allocate_offscreen_wrapper(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(OFFSCREEN_CANVAS_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_OFFSCREEN_CANVAS);
            cell.set_proto(token.field(proto));
            cell.set_text(element.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &format!("osc{element}"), value, true)?;
        Ok(value)
    }

    fn allocate_image_bitmap(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(IMAGE_BITMAP_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_IMAGE_BITMAP);
            cell.set_proto(token.field(proto));
            cell.set_text(element.to_string());
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn image_bitmap_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_IMAGE_BITMAP {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("ImageBitmap holds a corrupt canvas handle"))
    }

    fn enforce_range_ull(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() || number < 0.0 || number > 18_446_744_073_709_551_615.0 {
            return Err(self.type_error("Value is outside the 'unsigned long long' range"));
        }
        let truncated = number.trunc();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(truncated as u64)
    }

    fn offscreen_canvas_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor OffscreenCanvas requires 'new'"));
        }
        if args.len() < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let width = self.enforce_range_ull(args[0])?;
        let height = self.enforce_range_ull(args[1])?;
        let element = self.canvas_hidden_element()?;
        self.dom_host_call(|host| host.set_attribute(element, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(element, "height", &height.to_string()))?;
        let value = self.allocate_offscreen_wrapper(element)?;
        apply_new_target(self, value, new_target)
    }

    fn offscreen_dimension(&mut self, this: Val<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        let value = reflected_unsigned(
            raw.as_deref(),
            if name == "width" {
                DEFAULT_WIDTH
            } else {
                DEFAULT_HEIGHT
            },
        );
        Ok(Val::number(f64::from(value)))
    }

    fn offscreen_set_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        let length = self.enforce_range_ull(value)?;
        self.dom_host_call(|host| host.set_attribute(element, name, &length.to_string()))?;
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.reset_fill_style(element)?;
        Ok(Val::undef())
    }

    fn offscreen_get_context(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        if args.is_empty() {
            return Err(self.type_error("getContext requires a context type"));
        }
        let context_type = self.to_string(args[0])?;
        if !matches!(context_type.as_str(), "2d" | "bitmaprenderer") {
            return Ok(Val::null());
        }
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cache_val = Val::from_cell(cache);
        let mode_key = format!("cmode{element}");
        let existing_mode = self.get_str(cache_val, &mode_key)?;
        if !self.is_undefined(existing_mode) {
            let existing = self.to_string(existing_mode)?;
            if existing != context_type {
                return Ok(Val::null());
            }
        }
        let cache_key = format!("c{context_type}{element}");
        let cached = self.get_str(cache_val, &cache_key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        if context_type == "2d" {
            let requested_p3 = self.parse_color_space_settings(args.get(1).copied(), false)?;
            let proto = self.canvas_proto(OFFSCREEN_CONTEXT_PROTO_KEY)?;
            let space_id = if requested_p3 {
                SPACE_DISPLAY_P3
            } else {
                SPACE_SRGB
            };
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(space_id | OFFSCREEN_CONTEXT_FLAG);
                cell.set_text(element.to_string());
                cell.assign_name(DEFAULT_FILL);
                cell
            })?;
            let value = Val::from_cell(cell);
            let mode_val = self.new_string("2d")?;
            self.def_val(
                cache,
                &PKey::Str(mode_key.into()),
                mode_val,
                true,
                false,
                true,
            )?;
            self.def_val(
                cache,
                &PKey::Str(cache_key.into()),
                value,
                true,
                false,
                true,
            )?;
            return Ok(value);
        }
        let proto = self.canvas_proto(BITMAP_RENDERER_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(BITMAP_RENDERER_FLAG | OFFSCREEN_CONTEXT_FLAG);
            cell.set_text(element.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        let mode_val = self.new_string(context_type.as_str())?;
        self.def_val(
            cache,
            &PKey::Str(mode_key.into()),
            mode_val,
            true,
            false,
            true,
        )?;
        self.def_val(
            cache,
            &PKey::Str(cache_key.into()),
            value,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    fn offscreen_transfer_to_image_bitmap(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, source) = self.offscreen_element(this)?;
        let width = self.bitmap_axis(source, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(source, "height", DEFAULT_HEIGHT)?;
        let target = self.canvas_hidden_element()?;
        self.dom_host_call(|host| host.set_attribute(target, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(target, "height", &height.to_string()))?;
        if width > 0 && height > 0 {
            let (space, rgba) = self.dom_host_call(|host| {
                host.canvas_read_pixels(source, width, height, 0, 0, width, height)
            })?;
            let display_p3 = space.unwrap_or(false);
            self.dom_host_call(|host| {
                host.canvas_put_pixels(
                    target,
                    crate::CanvasPut {
                        bitmap_width: width,
                        bitmap_height: height,
                        display_p3,
                        dx: 0,
                        dy: 0,
                        width,
                        height,
                        rgba: &rgba,
                    },
                )
            })?;
        }
        let _ = self.dom_host_call(|host| host.canvas_clear(source));
        self.allocate_image_bitmap(target)
    }

    fn offscreen_convert_to_blob(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        if !self.is_undefined(options) && !self.is_null(options) && !self.is_object(options)? {
            return Err(self.type_error("ImageEncodeOptions must be an object"));
        }
        let bytes: Vec<u8> = self.encode_canvas_element_png(element)?.unwrap_or_default();
        let blob = self.alloc_blob_object(bytes, "image/png")?;
        let promise = self.new_async_promise()?;
        self.async_resolve_result(promise, blob)?;
        Ok(Val::from_cell(promise))
    }

    fn offscreen_event_handler(
        &mut self,
        this: Val<'gc>,
        lost: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, _) = self.offscreen_element(this)?;
        let key = if lost {
            "\0oncontextlost"
        } else {
            "\0oncontextrestored"
        };
        let value = self.get_str(Val::from_cell(cell), key)?;
        if self.is_undefined(value) || !self.is_callable(value)? {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn offscreen_set_event_handler(
        &mut self,
        this: Val<'gc>,
        lost: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, _) = self.offscreen_element(this)?;
        let key = if lost {
            "\0oncontextlost"
        } else {
            "\0oncontextrestored"
        };
        let stored = if self.is_callable(value)? {
            value
        } else {
            Val::null()
        };
        self.def_val(cell, &PKey::Str(key.into()), stored, true, false, true)?;
        Ok(Val::undef())
    }

    fn image_bitmap_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.image_bitmap_element(this)?;
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        let value = reflected_unsigned(raw.as_deref(), 0);
        Ok(Val::number(f64::from(value)))
    }

    fn image_bitmap_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.image_bitmap_element(this)?;
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.dom_host_call(|host| host.set_attribute(element, "width", "0"))?;
        self.dom_host_call(|host| host.set_attribute(element, "height", "0"))?;
        Ok(Val::undef())
    }

    fn bitmap_renderer_context_cell(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_CONTEXT {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() & BITMAP_RENDERER_FLAG == 0 {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn bitmap_renderer_canvas(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.bitmap_renderer_context_cell(this)?;
        let element = self.context_element(cell)?;
        if self.context_is_offscreen(cell)? {
            self.offscreen_wrapper_for_element(element)
        } else {
            self.dom_wrap(element)
        }
    }

    fn bitmap_renderer_transfer_from_image_bitmap(
        &mut self,
        this: Val<'gc>,
        bitmap: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.bitmap_renderer_context_cell(this)?;
        let target = self.context_element(cell)?;
        if self.is_null(bitmap) || self.is_undefined(bitmap) {
            let _ = self.dom_host_call(|host| host.canvas_clear(target));
            return Ok(Val::undef());
        }
        let source = self.image_bitmap_element(bitmap)?;
        let width = self.bitmap_axis(source, "width", 0)?;
        let height = self.bitmap_axis(source, "height", 0)?;
        if width == 0 || height == 0 {
            let _ = self.dom_host_call(|host| host.canvas_clear(target));
            return Ok(Val::undef());
        }
        let (space, rgba) = self.dom_host_call(|host| {
            host.canvas_read_pixels(source, width, height, 0, 0, width, height)
        })?;
        let display_p3 = space.unwrap_or(false);
        self.dom_host_call(|host| host.set_attribute(target, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(target, "height", &height.to_string()))?;
        let _ = self.dom_host_call(|host| host.canvas_clear(target));
        self.dom_host_call(|host| {
            host.canvas_put_pixels(
                target,
                crate::CanvasPut {
                    bitmap_width: width,
                    bitmap_height: height,
                    display_p3,
                    dx: 0,
                    dy: 0,
                    width,
                    height,
                    rgba: &rgba,
                },
            )
        })?;
        let _ = self.dom_host_call(|host| host.canvas_clear(source));
        self.dom_host_call(|host| host.set_attribute(source, "width", "0"))?;
        self.dom_host_call(|host| host.set_attribute(source, "height", "0"))?;
        Ok(Val::undef())
    }

    fn canvas_to_data_url(
        &mut self,
        this: Val<'gc>,
        kind: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let kind = if self.is_undefined(kind) {
            "image/png".to_owned()
        } else {
            self.to_string(kind)?.to_ascii_lowercase()
        };
        if kind != "image/png" {
            return self.new_string("data:,");
        }
        let Some(bytes) = self.encode_canvas_element_png(element)? else {
            return self.new_string("data:,");
        };
        let encoded = self.base64_encode(&bytes, false);
        self.new_string(&format!("data:image/png;base64,{encoded}"))
    }

    fn canvas_to_blob(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        callback: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        if args.is_empty() || !self.is_callable(callback)? {
            return Err(self.type_error("callback is not callable"));
        }
        let kind = if args.len() < 2 || self.is_undefined(args[1]) {
            "image/png".to_owned()
        } else {
            self.to_string(args[1])?.to_ascii_lowercase()
        };
        let result = if kind == "image/png" {
            match self.encode_canvas_element_png(element)? {
                Some(bytes) => Some(self.alloc_blob_object(bytes, "image/png")?),
                None => None,
            }
        } else {
            None
        };
        let value = result.unwrap_or_else(Val::null);
        self.queue_event_loop_task(callback, &[value])?;
        Ok(Val::undef())
    }

    fn canvas_transfer_control_to_offscreen(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let cache = self.dom_cache_value()?;
        let transferred_key = format!("canvasTransferred{element}");
        let already = self.get_str(cache, &transferred_key)?;
        if self.to_boolean(already)? {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the canvas control has already been transferred to an OffscreenCanvas",
            ));
        }
        let mode = self.get_str(cache, &format!("cmode{element}"))?;
        if !self.is_undefined(mode) {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the canvas already has a rendering context",
            ));
        }
        let width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let offscreen_element = self.canvas_hidden_element()?;
        self.dom_host_call(|host| {
            host.set_attribute(offscreen_element, "width", &width.to_string())
        })?;
        self.dom_host_call(|host| {
            host.set_attribute(offscreen_element, "height", &height.to_string())
        })?;
        if width > 0 && height > 0 {
            let (space, rgba) = self.dom_host_call(|host| {
                host.canvas_read_pixels(element, width, height, 0, 0, width, height)
            })?;
            let display_p3 = space.unwrap_or(false);
            self.dom_host_call(|host| {
                host.canvas_put_pixels(
                    offscreen_element,
                    crate::CanvasPut {
                        bitmap_width: width,
                        bitmap_height: height,
                        display_p3,
                        dx: 0,
                        dy: 0,
                        width,
                        height,
                        rgba: &rgba,
                    },
                )
            })?;
        }
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.set_str(cache, &transferred_key, Val::bool(true), true)?;
        self.allocate_offscreen_wrapper(offscreen_element)
    }
}
