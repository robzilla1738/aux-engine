use super::ClipPlan;
use super::PropertyDiagnostics;
use super::RADIUS_CORNERS;
use super::RadiusPlan;
use super::finite;
use super::length;
use super::length_percentage_px;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::ValueContext;
use ae_layout::PhysicalRect;
use ae_style::ComputedStyle;
use ae_style::PropertyValue;
/// Resolves the overflow clip of one box.
///
/// A box clips its content when either `overflow` axis is not `visible` (CSS Overflow 3 §3.1:
/// the other axis computes to `auto` and still clips). The clip region is the padding box
/// (CSS 2.2 §11.1.1), which is the border box inset by used border widths. `ae-layout` exposes
/// no border geometry on a fragment, so the clip is only exact when every border is provably
/// zero; otherwise it is counted instead of clipping to the wrong (outer) rectangle.
pub(super) fn clip_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    border: [f64; 4],
    radius: RadiusPlan,
    diagnostics: &mut PropertyDiagnostics,
) -> ClipPlan {
    match overflow_clipping(style) {
        OverflowClipping::Visible => return ClipPlan::None,
        OverflowClipping::Clips => {}
        OverflowClipping::Unknown => {
            diagnostics.unsupported_overflow_clips += 1;
            return ClipPlan::Unsupported;
        }
    }
    let [top_edge, right_edge, bottom_edge, left_edge] = border;
    let padding_rect = PhysicalRect {
        x: fragment_rect.x + left_edge,
        y: fragment_rect.y + top_edge,
        width: (fragment_rect.width - left_edge - right_edge).max(0.0),
        height: (fragment_rect.height - top_edge - bottom_edge).max(0.0),
    };
    let Some(rect) = super::paint_rect(padding_rect) else {
        diagnostics.unsupported_overflow_clips += 1;
        return ClipPlan::Unsupported;
    };
    let bt = finite(top_edge).unwrap_or(0.0);
    let br = finite(right_edge).unwrap_or(0.0);
    let bb = finite(bottom_edge).unwrap_or(0.0);
    let bl = finite(left_edge).unwrap_or(0.0);
    match radius {
        RadiusPlan::Zero => ClipPlan::Rect(rect),
        RadiusPlan::Uniform(r) => {
            if bt == 0.0 && br == 0.0 && bb == 0.0 && bl == 0.0 {
                ClipPlan::Rounded { rect, radius: r }
            } else {
                let radii = [
                    ((r - bl).max(0.0), (r - bt).max(0.0)),
                    ((r - br).max(0.0), (r - bt).max(0.0)),
                    ((r - br).max(0.0), (r - bb).max(0.0)),
                    ((r - bl).max(0.0), (r - bb).max(0.0)),
                ];
                if radii.iter().all(|&(rx, ry)| rx <= 0.0 && ry <= 0.0) {
                    ClipPlan::Rect(rect)
                } else {
                    ClipPlan::Elliptical { rect, radii }
                }
            }
        }
        RadiusPlan::Elliptical(outer) => {
            let radii = [
                ((outer[0].0 - bl).max(0.0), (outer[0].1 - bt).max(0.0)),
                ((outer[1].0 - br).max(0.0), (outer[1].1 - bt).max(0.0)),
                ((outer[2].0 - br).max(0.0), (outer[2].1 - bb).max(0.0)),
                ((outer[3].0 - bl).max(0.0), (outer[3].1 - bb).max(0.0)),
            ];
            if radii.iter().all(|&(rx, ry)| rx <= 0.0 && ry <= 0.0) {
                ClipPlan::Rect(rect)
            } else {
                ClipPlan::Elliptical { rect, radii }
            }
        }
        RadiusPlan::Unresolved => {
            diagnostics.unsupported_border_radii += 1;
            ClipPlan::Unsupported
        }
    }
}

/// Whether a box clips its overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverflowClipping {
    /// Both axes are `visible`.
    Visible,
    /// At least one axis clips.
    Clips,
    /// A computed value is not a keyword this phase understands.
    Unknown,
}

/// Classifies `overflow-x`/`overflow-y`.
fn overflow_clipping(style: &ComputedStyle) -> OverflowClipping {
    let mut clipping = OverflowClipping::Visible;
    for axis in ["overflow-x", "overflow-y"] {
        match style.get(axis) {
            None => {}
            Some(PropertyValue::Keyword(keyword)) => {
                if keyword.eq_ignore_ascii_case("visible") {
                    continue;
                }
                if keyword.eq_ignore_ascii_case("hidden")
                    || keyword.eq_ignore_ascii_case("scroll")
                    || keyword.eq_ignore_ascii_case("auto")
                    || keyword.eq_ignore_ascii_case("clip")
                {
                    clipping = OverflowClipping::Clips;
                } else {
                    return OverflowClipping::Unknown;
                }
            }
            Some(_) => return OverflowClipping::Unknown,
        }
    }
    clipping
}

/// Spec: CSS Masking 1 §8.2; CSS Shapes 1 §§3–4; CSS Shapes 2 (`xywh()`, `rect()`).
///
/// Supports `inset()`, `xywh()`, `rect()`, `circle()`, `ellipse()`, `polygon()`,
/// `path()`, and geometry boxes (`border-box`, `padding-box`, `content-box`,
/// `margin-box`, `fill-box`, `stroke-box`, `view-box`).
pub(super) fn clip_path_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    border: [f64; 4],
    ctx: &ValueContext,
) -> ClipPlan {
    let Some(prop) = style.get("clip-path") else {
        return ClipPlan::None;
    };
    let trimmed: Vec<&ComponentValue> = match prop {
        PropertyValue::Keyword(kw) => {
            if kw.eq_ignore_ascii_case("none") {
                return ClipPlan::None;
            }
            if let Some(ref_box) = resolve_geometry_box(kw, fragment_rect, border, style, ctx) {
                return super::paint_rect(ref_box).map_or(ClipPlan::None, ClipPlan::Rect);
            }
            return ClipPlan::None;
        }
        PropertyValue::Tokens(tokens) => tokens
            .iter()
            .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect(),
        _ => return ClipPlan::None,
    };
    if trimmed.is_empty() {
        return ClipPlan::None;
    }
    let mut ref_rect = fragment_rect;
    let mut shape_fn: Option<(&str, &[ComponentValue])> = None;
    let mut saw_box = false;
    for comp in &trimmed {
        match comp {
            ComponentValue::Function { name, value } if shape_fn.is_none() => {
                shape_fn = Some((name.as_str(), value.as_slice()));
            }
            ComponentValue::PreservedToken(Token::Ident(kw)) if !saw_box => {
                if kw.eq_ignore_ascii_case("none") && trimmed.len() == 1 {
                    return ClipPlan::None;
                }
                let Some(resolved) = resolve_geometry_box(kw, fragment_rect, border, style, ctx)
                else {
                    return ClipPlan::None;
                };
                ref_rect = resolved;
                saw_box = true;
            }
            _ => return ClipPlan::None,
        }
    }
    let Some((name, value)) = shape_fn else {
        return if saw_box {
            super::paint_rect(ref_rect).map_or(ClipPlan::None, ClipPlan::Rect)
        } else {
            ClipPlan::None
        };
    };
    let (Some(width), Some(height)) = (finite(ref_rect.width), finite(ref_rect.height)) else {
        return ClipPlan::None;
    };
    let items: Vec<&ComponentValue> = value
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match name.to_ascii_lowercase().as_str() {
        "inset" => parse_inset_clip(&items, ref_rect, width, height, ctx),
        "xywh" => parse_xywh_clip(&items, ref_rect, width, height, ctx),
        "rect" => parse_rect_clip(&items, ref_rect, width, height, ctx),
        "circle" => parse_circle_clip(&items, ref_rect, width, height, ctx),
        "ellipse" => parse_ellipse_clip(&items, ref_rect, width, height, ctx),
        "polygon" => parse_polygon_clip(&items, ref_rect, width, height, ctx),
        "path" => parse_path_clip(&items, ref_rect),
        _ => ClipPlan::None,
    }
}

pub(crate) fn resolve_geometry_box(
    kw: &str,
    border_box: PhysicalRect,
    border: [f64; 4],
    style: &ComputedStyle,
    ctx: &ValueContext,
) -> Option<PhysicalRect> {
    let inset = |r: PhysicalRect, edges: [f64; 4]| PhysicalRect {
        x: r.x + edges[3],
        y: r.y + edges[0],
        width: (r.width - edges[1] - edges[3]).max(0.0),
        height: (r.height - edges[0] - edges[2]).max(0.0),
    };
    match kw.to_ascii_lowercase().as_str() {
        "border-box" | "fill-box" | "stroke-box" | "view-box" => Some(border_box),
        "padding-box" => Some(inset(border_box, border)),
        "content-box" => {
            let padding_box = inset(border_box, border);
            let pad = resolve_padding_edges(style, border_box.width, ctx);
            Some(inset(padding_box, pad))
        }
        "margin-box" => {
            let margin = resolve_margin_edges(style, border_box.width, ctx);
            Some(PhysicalRect {
                x: border_box.x - margin[3],
                y: border_box.y - margin[0],
                width: (border_box.width + margin[1] + margin[3]).max(0.0),
                height: (border_box.height + margin[0] + margin[2]).max(0.0),
            })
        }
        _ => None,
    }
}

fn resolve_box_edge(style: &ComputedStyle, prop: &str, basis: f64, ctx: &ValueContext) -> f64 {
    let mut local = *ctx;
    local.percentage_basis = Some(basis);
    match style.get(prop) {
        Some(PropertyValue::LengthPercentage(lp)) => {
            lp.resolve(&local).filter(|v| v.is_finite()).unwrap_or(0.0)
        }
        Some(PropertyValue::Percentage(p)) => (basis * p / 100.0).max(0.0),
        Some(PropertyValue::Tokens(tokens)) => ae_css::values::LengthPercentage::parse(tokens)
            .ok()
            .and_then(|lp| lp.resolve(&local))
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

fn resolve_padding_edges(style: &ComputedStyle, basis: f64, ctx: &ValueContext) -> [f64; 4] {
    [
        resolve_box_edge(style, "padding-top", basis, ctx).max(0.0),
        resolve_box_edge(style, "padding-right", basis, ctx).max(0.0),
        resolve_box_edge(style, "padding-bottom", basis, ctx).max(0.0),
        resolve_box_edge(style, "padding-left", basis, ctx).max(0.0),
    ]
}

fn resolve_margin_edges(style: &ComputedStyle, basis: f64, ctx: &ValueContext) -> [f64; 4] {
    [
        resolve_box_edge(style, "margin-top", basis, ctx),
        resolve_box_edge(style, "margin-right", basis, ctx),
        resolve_box_edge(style, "margin-bottom", basis, ctx),
        resolve_box_edge(style, "margin-left", basis, ctx),
    ]
}

fn split_round<'a>(
    items: &'a [&'a ComponentValue],
) -> (&'a [&'a ComponentValue], Option<&'a [&'a ComponentValue]>) {
    let round_pos = items.iter().position(
        |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("round")),
    );
    match round_pos {
        Some(idx) => (&items[..idx], Some(&items[idx + 1..])),
        None => (items, None),
    }
}

fn rect_with_optional_round(
    clipped: PhysicalRect,
    round_tokens: Option<&[&ComponentValue]>,
    ctx: &ValueContext,
) -> ClipPlan {
    let Some(rect) = super::paint_rect(clipped) else {
        return ClipPlan::None;
    };
    let Some(round_tokens) = round_tokens else {
        return ClipPlan::Rect(rect);
    };
    let Some(plan) = parse_inset_round(round_tokens, rect.width(), rect.height(), ctx) else {
        return ClipPlan::None;
    };
    match plan {
        RadiusPlan::Uniform(radius) => ClipPlan::Rounded { rect, radius },
        RadiusPlan::Elliptical(radii) => ClipPlan::Elliptical { rect, radii },
        RadiusPlan::Zero | RadiusPlan::Unresolved => ClipPlan::Rect(rect),
    }
}

fn parse_inset_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let (edge_tokens, round_tokens) = split_round(items);
    let Some([top_edge, right_edge, bottom_edge, left_edge]) =
        expand_four_edges(edge_tokens, width, height, ctx)
    else {
        return ClipPlan::None;
    };
    let clipped = PhysicalRect {
        x: ref_rect.x + f64::from(left_edge),
        y: ref_rect.y + f64::from(top_edge),
        width: (ref_rect.width - f64::from(left_edge) - f64::from(right_edge)).max(0.0),
        height: (ref_rect.height - f64::from(top_edge) - f64::from(bottom_edge)).max(0.0),
    };
    rect_with_optional_round(clipped, round_tokens, ctx)
}

fn parse_xywh_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let (coords, round_tokens) = split_round(items);
    let [x_tok, y_tok, w_tok, h_tok] = coords else {
        return ClipPlan::None;
    };
    let (Some(x), Some(y), Some(w), Some(h)) = (
        length(x_tok, width, ctx),
        length(y_tok, height, ctx),
        length(w_tok, width, ctx),
        length(h_tok, height, ctx),
    ) else {
        return ClipPlan::None;
    };
    if w < 0.0 || h < 0.0 {
        return ClipPlan::None;
    }
    let clipped = PhysicalRect {
        x: ref_rect.x + f64::from(x),
        y: ref_rect.y + f64::from(y),
        width: f64::from(w),
        height: f64::from(h),
    };
    rect_with_optional_round(clipped, round_tokens, ctx)
}

fn parse_rect_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let (coords, round_tokens) = split_round(items);
    let [t_tok, r_tok, b_tok, l_tok] = coords else {
        return ClipPlan::None;
    };
    let edge = |tok: &ComponentValue, basis: f32, auto_val: f32| -> Option<f32> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = tok
            && kw.eq_ignore_ascii_case("auto")
        {
            return Some(auto_val);
        }
        length(tok, basis, ctx)
    };
    let (Some(t), Some(r), Some(b), Some(l)) = (
        edge(t_tok, height, 0.0),
        edge(r_tok, width, width),
        edge(b_tok, height, height),
        edge(l_tok, width, 0.0),
    ) else {
        return ClipPlan::None;
    };
    let clipped = PhysicalRect {
        x: ref_rect.x + f64::from(l),
        y: ref_rect.y + f64::from(t),
        width: f64::from((r - l).max(0.0)),
        height: f64::from((b - t).max(0.0)),
    };
    rect_with_optional_round(clipped, round_tokens, ctx)
}

fn parse_circle_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let at_pos = items.iter().position(
        |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("at")),
    );
    let (rad_tokens, pos_tokens) = match at_pos {
        Some(idx) => (&items[..idx], Some(&items[idx + 1..])),
        None => (items, None),
    };
    if rad_tokens.len() > 1 {
        return ClipPlan::None;
    }
    let (cx, cy) = match pos_tokens {
        Some(pt) => {
            let Some(pos) = parse_shape_position(pt, width, height, ctx) else {
                return ClipPlan::None;
            };
            pos
        }
        None => (width * 0.5, height * 0.5),
    };
    let r = match rad_tokens {
        [] => side_distance(cx, width).min(side_distance(cy, height)),
        [tok] => {
            let ref_len = width.hypot(height) / std::f32::consts::SQRT_2;
            let Some(radius) = resolve_shape_radius(tok, ref_len, cx, cy, width, height, true, ctx)
            else {
                return ClipPlan::None;
            };
            radius
        }
        _ => return ClipPlan::None,
    };
    let ops = ae_layout::ellipse_to_svg_ops(
        ref_rect.x + f64::from(cx),
        ref_rect.y + f64::from(cy),
        f64::from(r.max(0.0)),
        f64::from(r.max(0.0)),
    );
    svg_ops_to_path(&ops, 0.0, 0.0).map_or(ClipPlan::None, |path| ClipPlan::Path {
        path,
        fill_rule: ae_raster::FillRule::NonZero,
    })
}

fn parse_ellipse_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let at_pos = items.iter().position(
        |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("at")),
    );
    let (rad_tokens, pos_tokens) = match at_pos {
        Some(idx) => (&items[..idx], Some(&items[idx + 1..])),
        None => (items, None),
    };
    if !matches!(rad_tokens.len(), 0 | 2) {
        return ClipPlan::None;
    }
    let (cx, cy) = match pos_tokens {
        Some(pt) => {
            let Some(pos) = parse_shape_position(pt, width, height, ctx) else {
                return ClipPlan::None;
            };
            pos
        }
        None => (width * 0.5, height * 0.5),
    };
    let (rx, ry) = match rad_tokens {
        [] => (side_distance(cx, width), side_distance(cy, height)),
        [horiz_tok, vert_tok] => {
            let Some(rx) = resolve_axis_radius(horiz_tok, width, cx, width, ctx) else {
                return ClipPlan::None;
            };
            let Some(ry) = resolve_axis_radius(vert_tok, height, cy, height, ctx) else {
                return ClipPlan::None;
            };
            (rx, ry)
        }
        _ => return ClipPlan::None,
    };
    let ops = ae_layout::ellipse_to_svg_ops(
        ref_rect.x + f64::from(cx),
        ref_rect.y + f64::from(cy),
        f64::from(rx.max(0.0)),
        f64::from(ry.max(0.0)),
    );
    svg_ops_to_path(&ops, 0.0, 0.0).map_or(ClipPlan::None, |path| ClipPlan::Path {
        path,
        fill_rule: ae_raster::FillRule::NonZero,
    })
}

fn side_distance(pos: f32, extent: f32) -> f32 {
    pos.abs().min((extent - pos).abs())
}

fn far_side_distance(pos: f32, extent: f32) -> f32 {
    pos.abs().max((extent - pos).abs())
}

#[allow(clippy::too_many_arguments)]
fn resolve_shape_radius(
    tok: &ComponentValue,
    ref_len: f32,
    cx: f32,
    cy: f32,
    width: f32,
    height: f32,
    is_circle: bool,
    ctx: &ValueContext,
) -> Option<f32> {
    if let ComponentValue::PreservedToken(Token::Ident(kw)) = tok {
        let close_x = side_distance(cx, width);
        let close_y = side_distance(cy, height);
        let far_x = far_side_distance(cx, width);
        let far_y = far_side_distance(cy, height);
        if kw.eq_ignore_ascii_case("closest-side") {
            return Some(if is_circle {
                close_x.min(close_y)
            } else {
                close_x
            });
        }
        if kw.eq_ignore_ascii_case("farthest-side") {
            return Some(if is_circle { far_x.max(far_y) } else { far_x });
        }
        return None;
    }
    let val = length(tok, ref_len, ctx)?;
    (val >= 0.0).then_some(val)
}

fn resolve_axis_radius(
    tok: &ComponentValue,
    basis: f32,
    pos: f32,
    extent: f32,
    ctx: &ValueContext,
) -> Option<f32> {
    if let ComponentValue::PreservedToken(Token::Ident(kw)) = tok {
        if kw.eq_ignore_ascii_case("closest-side") {
            return Some(side_distance(pos, extent));
        }
        if kw.eq_ignore_ascii_case("farthest-side") {
            return Some(far_side_distance(pos, extent));
        }
        return None;
    }
    let val = length(tok, basis, ctx)?;
    (val >= 0.0).then_some(val)
}

fn parse_shape_position(
    tokens: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let kw_x = |kw: &str| -> Option<f32> {
        if kw.eq_ignore_ascii_case("left") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(width * 0.5)
        } else if kw.eq_ignore_ascii_case("right") {
            Some(width)
        } else {
            None
        }
    };
    let kw_y = |kw: &str| -> Option<f32> {
        if kw.eq_ignore_ascii_case("top") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(height * 0.5)
        } else if kw.eq_ignore_ascii_case("bottom") {
            Some(height)
        } else {
            None
        }
    };
    match tokens {
        [single] => {
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = single {
                if let Some(x) = kw_x(kw) {
                    return Some((x, height * 0.5));
                }
                if let Some(y) = kw_y(kw) {
                    return Some((width * 0.5, y));
                }
                return None;
            }
            Some((length(single, width, ctx)?, height * 0.5))
        }
        [a, b] => {
            if let (
                ComponentValue::PreservedToken(Token::Ident(ka)),
                ComponentValue::PreservedToken(Token::Ident(kb)),
            ) = (a, b)
            {
                if let (Some(x), Some(y)) = (kw_x(ka), kw_y(kb)) {
                    return Some((x, y));
                }
                if let (Some(y), Some(x)) = (kw_y(ka), kw_x(kb)) {
                    return Some((x, y));
                }
                return None;
            }
            let x = match a {
                ComponentValue::PreservedToken(Token::Ident(kw)) => kw_x(kw)?,
                other => length(other, width, ctx)?,
            };
            let y = match b {
                ComponentValue::PreservedToken(Token::Ident(kw)) => kw_y(kw)?,
                other => length(other, height, ctx)?,
            };
            Some((x, y))
        }
        _ => None,
    }
}

fn parse_polygon_clip(
    items: &[&ComponentValue],
    ref_rect: PhysicalRect,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> ClipPlan {
    let mut parts: Vec<Vec<&ComponentValue>> = vec![Vec::new()];
    for &item in items {
        if matches!(item, ComponentValue::PreservedToken(Token::Comma)) {
            parts.push(Vec::new());
        } else if let Some(last) = parts.last_mut() {
            last.push(item);
        }
    }
    let mut fill_rule = ae_raster::FillRule::NonZero;
    let mut start_idx = 0_usize;
    if let Some([ComponentValue::PreservedToken(Token::Ident(kw))]) =
        parts.first().map(Vec::as_slice)
    {
        if kw.eq_ignore_ascii_case("nonzero") {
            start_idx = 1;
        } else if kw.eq_ignore_ascii_case("evenodd") {
            fill_rule = ae_raster::FillRule::EvenOdd;
            start_idx = 1;
        } else {
            return ClipPlan::None;
        }
    }
    let verts = &parts[start_idx..];
    if verts.is_empty() {
        return ClipPlan::None;
    }
    let mut builder = ae_raster::PathBuilder::new();
    let (ox, oy) = (
        finite(ref_rect.x).unwrap_or(0.0),
        finite(ref_rect.y).unwrap_or(0.0),
    );
    for (idx, pair) in verts.iter().enumerate() {
        let [x_tok, y_tok] = pair.as_slice() else {
            return ClipPlan::None;
        };
        let (Some(x), Some(y)) = (length(x_tok, width, ctx), length(y_tok, height, ctx)) else {
            return ClipPlan::None;
        };
        let res = if idx == 0 {
            builder.move_to(ox + x, oy + y)
        } else {
            builder.line_to(ox + x, oy + y)
        };
        if res.is_err() {
            return ClipPlan::None;
        }
    }
    builder.close();
    ClipPlan::Path {
        path: builder.finish(),
        fill_rule,
    }
}

fn parse_path_clip(items: &[&ComponentValue], ref_rect: PhysicalRect) -> ClipPlan {
    let (fill_rule, d_str) = match items {
        [ComponentValue::PreservedToken(Token::String(s))] => (ae_raster::FillRule::NonZero, s),
        [
            ComponentValue::PreservedToken(Token::Ident(kw)),
            ComponentValue::PreservedToken(Token::Comma),
            ComponentValue::PreservedToken(Token::String(s)),
        ] => {
            let rule = if kw.eq_ignore_ascii_case("evenodd") {
                ae_raster::FillRule::EvenOdd
            } else if kw.eq_ignore_ascii_case("nonzero") {
                ae_raster::FillRule::NonZero
            } else {
                return ClipPlan::None;
            };
            (rule, s)
        }
        _ => return ClipPlan::None,
    };
    let Some(ops) = ae_layout::parse_svg_path_data(d_str) else {
        return ClipPlan::None;
    };
    svg_ops_to_path(&ops, ref_rect.x, ref_rect.y)
        .map_or(ClipPlan::None, |path| ClipPlan::Path { path, fill_rule })
}

fn svg_ops_to_path(ops: &[ae_layout::SvgPathOp], ox: f64, oy: f64) -> Option<ae_raster::Path> {
    if ops.is_empty() {
        return None;
    }
    let mut builder = ae_raster::PathBuilder::new();
    for op in ops {
        let res = match *op {
            ae_layout::SvgPathOp::MoveTo([x, y]) => {
                builder.move_to(finite(ox + x)?, finite(oy + y)?)
            }
            ae_layout::SvgPathOp::LineTo([x, y]) => {
                builder.line_to(finite(ox + x)?, finite(oy + y)?)
            }
            ae_layout::SvgPathOp::QuadTo { c, end } => builder.quad_to(
                finite(ox + c[0])?,
                finite(oy + c[1])?,
                finite(ox + end[0])?,
                finite(oy + end[1])?,
            ),
            ae_layout::SvgPathOp::CubicTo { c1, c2, end } => builder.cubic_to(
                finite(ox + c1[0])?,
                finite(oy + c1[1])?,
                finite(ox + c2[0])?,
                finite(oy + c2[1])?,
                finite(ox + end[0])?,
                finite(oy + end[1])?,
            ),
            ae_layout::SvgPathOp::Close => {
                builder.close();
                Ok(())
            }
        };
        res.ok()?;
    }
    Some(builder.finish())
}

fn expand_four_edges(
    tokens: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<[f32; 4]> {
    match tokens {
        [t] => {
            let tb = length(t, height, ctx)?;
            let lr = length(t, width, ctx)?;
            Some([tb, lr, tb, lr])
        }
        [t, r] => {
            let tb = length(t, height, ctx)?;
            let lr = length(r, width, ctx)?;
            Some([tb, lr, tb, lr])
        }
        [t, r, b] => Some([
            length(t, height, ctx)?,
            length(r, width, ctx)?,
            length(b, height, ctx)?,
            length(r, width, ctx)?,
        ]),
        [t, r, b, l] => Some([
            length(t, height, ctx)?,
            length(r, width, ctx)?,
            length(b, height, ctx)?,
            length(l, width, ctx)?,
        ]),
        _ => None,
    }
}

fn parse_inset_round(
    tokens: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<RadiusPlan> {
    if tokens.is_empty() {
        return None;
    }
    let slash = tokens
        .iter()
        .position(|v| matches!(v, ComponentValue::PreservedToken(Token::Delim('/'))));
    let (h_tokens, v_tokens) = match slash {
        Some(idx) => (&tokens[..idx], &tokens[idx + 1..]),
        None => (tokens, tokens),
    };
    let h = expand_corner_axis(h_tokens, width, ctx)?;
    let v = expand_corner_axis(v_tokens, height, ctx)?;
    let raw = [
        (h[0].max(0.0), v[0].max(0.0)),
        (h[1].max(0.0), v[1].max(0.0)),
        (h[2].max(0.0), v[2].max(0.0)),
        (h[3].max(0.0), v[3].max(0.0)),
    ];
    Some(scale_radii_plan(raw, width, height))
}

fn expand_corner_axis(
    tokens: &[&ComponentValue],
    basis: f32,
    ctx: &ValueContext,
) -> Option<[f32; 4]> {
    match tokens {
        [all] => {
            let val = length(all, basis, ctx)?;
            Some([val, val, val, val])
        }
        [tl_br, tr_bl] => {
            let first = length(tl_br, basis, ctx)?;
            let second = length(tr_bl, basis, ctx)?;
            Some([first, second, first, second])
        }
        [tl, tr_bl, br] => {
            let top_left = length(tl, basis, ctx)?;
            let cross = length(tr_bl, basis, ctx)?;
            let bottom_right = length(br, basis, ctx)?;
            Some([top_left, cross, bottom_right, cross])
        }
        [tl, tr, br, bl] => Some([
            length(tl, basis, ctx)?,
            length(tr, basis, ctx)?,
            length(br, basis, ctx)?,
            length(bl, basis, ctx)?,
        ]),
        _ => None,
    }
}

#[allow(clippy::float_cmp)]
fn scale_radii_plan(mut raw: [(f32, f32); 4], width: f32, height: f32) -> RadiusPlan {
    if raw.iter().all(|&(x, y)| x == 0.0 && y == 0.0) {
        return RadiusPlan::Zero;
    }
    let mut factor = 1.0_f32;
    let constraints = [
        (raw[0].0 + raw[1].0, width),
        (raw[3].0 + raw[2].0, width),
        (raw[0].1 + raw[3].1, height),
        (raw[1].1 + raw[2].1, height),
    ];
    for (sum, side) in constraints {
        if sum > 1e-6 && side >= 0.0 {
            factor = factor.min(side / sum);
        }
    }
    if factor < 1.0 {
        for (x, y) in &mut raw {
            *x *= factor;
            *y *= factor;
        }
    }
    let first = raw[0].0;
    if raw.iter().all(|&(x, y)| x == first && y == first) {
        if first > 0.0 {
            RadiusPlan::Uniform(first)
        } else {
            RadiusPlan::Zero
        }
    } else {
        RadiusPlan::Elliptical(raw)
    }
}

/// Resolves the four `border-radius` longhands into one uniform circular radius.
///
/// Spec: CSS Backgrounds 3 §5.1 — overlapping corner curves are reduced proportionally, which
/// keeps a uniform radius uniform.
pub(super) fn radius_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> RadiusPlan {
    let (Some(width), Some(height)) = (finite(fragment_rect.width), finite(fragment_rect.height))
    else {
        return RadiusPlan::Unresolved;
    };
    let mut raw = [(0.0_f32, 0.0_f32); 4];
    for (idx, corner) in RADIUS_CORNERS.iter().enumerate() {
        let Some((horizontal, vertical)) = corner_radius(style, corner, width, height, ctx) else {
            return RadiusPlan::Unresolved;
        };
        raw[idx] = (horizontal.max(0.0), vertical.max(0.0));
    }
    scale_radii_plan(raw, width, height)
}

/// Resolves one corner longhand to `(horizontal, vertical)` CSS-pixel radii.
///
/// The longhand accepts one or two `<length-percentage>` values. A percentage resolves against
/// the border-box width for the horizontal radius and its height for the vertical radius
/// (CSS Backgrounds 3 §5.1).
fn corner_radius(
    style: &ComputedStyle,
    corner: &str,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let Some(declared) = style.get(corner) else {
        return Some((0.0, 0.0));
    };
    let values: Vec<&ComponentValue> = match declared {
        PropertyValue::Number(value) if *value == 0.0 => return Some((0.0, 0.0)),
        PropertyValue::Percentage(percent) => {
            let percent = finite(*percent)?;
            let horizontal = width * percent / 100.0;
            let vertical = height * percent / 100.0;
            return Some((horizontal, vertical));
        }
        PropertyValue::LengthPercentage(length_percentage) => {
            return Some((
                length_percentage_px(length_percentage, width, ctx)?,
                length_percentage_px(length_percentage, height, ctx)?,
            ));
        }
        PropertyValue::Tokens(values) => values
            .iter()
            .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect(),
        _ => return None,
    };
    match values[..] {
        [single] => Some((length(single, width, ctx)?, length(single, height, ctx)?)),
        [horizontal, vertical] => Some((
            length(horizontal, width, ctx)?,
            length(vertical, height, ctx)?,
        )),
        _ => None,
    }
}
