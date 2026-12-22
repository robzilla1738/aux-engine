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

/// Spec: CSS Masking 1 §8.2 (`clip-path: inset(...)`).
pub(super) fn clip_path_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> ClipPlan {
    let Some(PropertyValue::Tokens(tokens)) = style.get("clip-path") else {
        return ClipPlan::None;
    };
    let trimmed: Vec<&ComponentValue> = tokens
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let [ComponentValue::Function { name, value }] = trimmed.as_slice() else {
        return ClipPlan::None;
    };
    if !name.eq_ignore_ascii_case("inset") {
        return ClipPlan::None;
    }
    let items: Vec<&ComponentValue> = value
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let round_pos = items.iter().position(
        |v| matches!(v, ComponentValue::PreservedToken(Token::Ident(id)) if id.eq_ignore_ascii_case("round")),
    );
    let (edge_tokens, round_tokens) = match round_pos {
        Some(idx) => (&items[..idx], Some(&items[idx + 1..])),
        None => (items.as_slice(), None),
    };
    let (Some(width), Some(height)) = (finite(fragment_rect.width), finite(fragment_rect.height))
    else {
        return ClipPlan::None;
    };
    let Some([top_edge, right_edge, bottom_edge, left_edge]) =
        expand_four_edges(edge_tokens, width, height, ctx)
    else {
        return ClipPlan::None;
    };
    let clipped = PhysicalRect {
        x: fragment_rect.x + f64::from(left_edge),
        y: fragment_rect.y + f64::from(top_edge),
        width: (fragment_rect.width - f64::from(left_edge) - f64::from(right_edge)).max(0.0),
        height: (fragment_rect.height - f64::from(top_edge) - f64::from(bottom_edge)).max(0.0),
    };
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
