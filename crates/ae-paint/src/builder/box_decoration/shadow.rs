use super::super::BuildDiagnostics;
use super::BoxRect;
use super::Corners;
use super::EPS;
use super::Edges;
use super::Radius;
use super::border::value_groups;
use super::fill_item;
use super::linear_color;
use super::rect_path;
use super::rounded_rect_path;
use crate::display::DisplayItem;
use crate::display::DisplayItemKind;
use crate::properties::EffectNodeId;
use crate::properties::ScrollNodeId;
use crate::properties::TransformNodeId;
use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::Rgba;
use ae_css::color::parse_color_from_values;
use ae_css::tokenizer::Token;
use ae_css::values::LengthPercentage;
use ae_raster::Path;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
/// One resolved CSS `box-shadow` layer (CSS Backgrounds 3 §7.1).
#[derive(Debug, Clone, Copy)]
pub(super) struct BoxShadowSpec {
    pub(super) inset: bool,
    offset_x: f64,
    offset_y: f64,
    blur: f64,
    spread: f64,
    color: Rgba,
}

/// Maximum aggregate raster pixels allocated for blurred/masked box-shadow tiles
/// per display-list build (shared with `diagnostics.svg_surface_pixels`).
const MAX_BOX_SHADOW_PIXELS: usize = 16 * 1024 * 1024;

/// Parses and resolves `computed.get("box-shadow")` into paintable shadow layers.
///
/// Spec: CSS Backgrounds 3 §7.1. Grammar per comma-separated item:
/// `<color>? && [<length>{2} <length [0,∞]>? <length>?] && inset?`.
pub(in crate::builder) fn resolve_box_shadows(computed: &ComputedStyle) -> Vec<BoxShadowSpec> {
    let Some(value) = computed.get("box-shadow") else {
        return Vec::new();
    };
    let tokens = match value {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => return Vec::new(),
        PropertyValue::Tokens(tokens) => tokens,
        _ => return Vec::new(),
    };
    let font_size = computed.font_size_px().unwrap_or(16.0);
    let root_font_size = computed.root_font_size_px.unwrap_or(16.0);
    let ctx = ae_css::ValueContext {
        font_size,
        root_font_size,
        line_height: font_size * 1.2,
        root_line_height: root_font_size * 1.2,
        percentage_basis: None,
        root_metrics: computed.root_metrics().unwrap_or_default(),
        ..ae_css::ValueContext::default()
    };
    let current = computed.current_color();
    let dark = computed.dark_color_scheme;
    let items = ae_css::parser::split_top_level_commas(tokens);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(spec) = parse_box_shadow_item(item, &ctx, current, dark) else {
            return Vec::new();
        };
        if spec.color.a > 0.0 {
            out.push(spec);
        }
    }
    out
}

fn parse_box_shadow_item(
    tokens: &[ComponentValue],
    ctx: &ae_css::ValueContext,
    current: Rgba,
    dark: bool,
) -> Option<BoxShadowSpec> {
    let groups = value_groups(tokens);
    if groups.is_empty() {
        return None;
    }
    let mut inset = false;
    let mut color: Option<Rgba> = None;
    let mut lengths: Option<Vec<f64>> = None;
    let mut idx = 0;
    while idx < groups.len() {
        let group = groups[idx];
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = group
            && ident.eq_ignore_ascii_case("inset")
        {
            if inset {
                return None;
            }
            inset = true;
            idx += 1;
            continue;
        }
        if let Some(px) = box_shadow_length_px(group, ctx) {
            if lengths.is_some() {
                return None;
            }
            let mut run = vec![px];
            idx += 1;
            while idx < groups.len() && run.len() < 4 {
                if let Some(next_px) = box_shadow_length_px(groups[idx], ctx) {
                    run.push(next_px);
                    idx += 1;
                } else {
                    break;
                }
            }
            if run.len() < 2 {
                return None;
            }
            lengths = Some(run);
            continue;
        }
        if color.is_none()
            && let Ok(parsed) = parse_color_from_values(group)
        {
            color = Some(parsed.resolve(current, dark));
            idx += 1;
            continue;
        }
        return None;
    }
    let lengths = lengths?;
    let blur = lengths.get(2).copied().unwrap_or(0.0);
    if blur < 0.0 || !blur.is_finite() {
        return None;
    }
    let spread = lengths.get(3).copied().unwrap_or(0.0);
    if !spread.is_finite() {
        return None;
    }
    Some(BoxShadowSpec {
        inset,
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur,
        spread,
        color: color.unwrap_or(current),
    })
}

fn box_shadow_length_px(group: &[ComponentValue], ctx: &ae_css::ValueContext) -> Option<f64> {
    let lp = LengthPercentage::parse(group).ok()?;
    if matches!(lp, LengthPercentage::Percentage(_)) {
        return None;
    }
    lp.resolve(ctx).filter(|px| px.is_finite())
}

pub(in crate::builder) fn shrink_corners_by_edges(corners: Corners, edges: Edges<f64>) -> Corners {
    Corners {
        top_left: Radius {
            x: (corners.top_left.x - edges.left).max(0.0),
            y: (corners.top_left.y - edges.top).max(0.0),
        },
        top_right: Radius {
            x: (corners.top_right.x - edges.right).max(0.0),
            y: (corners.top_right.y - edges.top).max(0.0),
        },
        bottom_right: Radius {
            x: (corners.bottom_right.x - edges.right).max(0.0),
            y: (corners.bottom_right.y - edges.bottom).max(0.0),
        },
        bottom_left: Radius {
            x: (corners.bottom_left.x - edges.left).max(0.0),
            y: (corners.bottom_left.y - edges.bottom).max(0.0),
        },
    }
}

/// Adjusts one corner radius axis by outward `spread` per CSS Backgrounds 3 §7.1.
fn spread_corner_axis(r: f64, spread: f64) -> f64 {
    if spread >= 0.0 {
        if r <= EPS {
            0.0
        } else if r >= spread || spread <= EPS {
            r + spread
        } else {
            let ratio = r / spread - 1.0;
            r + spread * (1.0 + ratio * ratio * ratio)
        }
    } else {
        (r + spread).max(0.0)
    }
}

fn spread_outer_corners(corners: Corners, spread: f64) -> Corners {
    let map = |radius: Radius| Radius {
        x: spread_corner_axis(radius.x, spread),
        y: spread_corner_axis(radius.y, spread),
    };
    Corners {
        top_left: map(corners.top_left),
        top_right: map(corners.top_right),
        bottom_right: map(corners.bottom_right),
        bottom_left: map(corners.bottom_left),
    }
}

/// Emits one outer `box-shadow` layer behind the box's background.
///
/// Spec: CSS Backgrounds 3 §7.1–§7.3. An outer box-shadow is clipped out inside
/// the element's border-box as if the border-box were opaque.
pub(in crate::builder) fn emit_outer_box_shadow(
    border_box: BoxRect,
    border_corners: Corners,
    shadow: &BoxShadowSpec,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let shadow_rect = BoxRect {
        x0: border_box.x0 + shadow.offset_x - shadow.spread,
        y0: border_box.y0 + shadow.offset_y - shadow.spread,
        x1: border_box.x1 + shadow.offset_x + shadow.spread,
        y1: border_box.y1 + shadow.offset_y + shadow.spread,
    };
    if shadow_rect.is_empty() {
        return;
    }
    let shadow_corners = spread_outer_corners(border_corners, shadow.spread)
        .normalize(shadow_rect.width(), shadow_rect.height());

    if shadow.blur <= 0.05 {
        let Some(color) = linear_color(shadow.color) else {
            return;
        };
        let disjoint = border_box.is_empty()
            || shadow_rect.x1 <= border_box.x0 + EPS
            || shadow_rect.x0 >= border_box.x1 - EPS
            || shadow_rect.y1 <= border_box.y0 + EPS
            || shadow_rect.y0 >= border_box.y1 - EPS;
        if disjoint {
            if shadow_corners.is_zero() {
                if let Some(raster) = shadow_rect.raster() {
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::SolidRect {
                            rect: raster,
                            color,
                        },
                        transform: TransformNodeId::ROOT,
                        clip: None,
                        effect: EffectNodeId::ROOT,
                        scroll: ScrollNodeId::ROOT,
                    });
                }
            } else {
                let mut builder = Path::builder();
                if rounded_rect_path(&mut builder, shadow_rect, shadow_corners, true).is_ok() {
                    items.push(fill_item(slot, builder.finish(), color));
                }
            }
            return;
        }
        if shadow_corners.is_zero() && border_corners.is_zero() {
            for band in subtract_rect(shadow_rect, border_box) {
                if let Some(raster) = band.raster() {
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::SolidRect {
                            rect: raster,
                            color,
                        },
                        transform: TransformNodeId::ROOT,
                        clip: None,
                        effect: EffectNodeId::ROOT,
                        scroll: ScrollNodeId::ROOT,
                    });
                }
            }
            return;
        }
        let encloses = shadow.offset_x.abs() <= shadow.spread + EPS
            && shadow.offset_y.abs() <= shadow.spread + EPS
            && shadow_rect.x0 <= border_box.x0 + EPS
            && shadow_rect.y0 <= border_box.y0 + EPS
            && shadow_rect.x1 >= border_box.x1 - EPS
            && shadow_rect.y1 >= border_box.y1 - EPS;
        if encloses {
            let mut builder = Path::builder();
            let outer_ok = if shadow_corners.is_zero() {
                rect_path(&mut builder, shadow_rect, true)
            } else {
                rounded_rect_path(&mut builder, shadow_rect, shadow_corners, true)
            };
            let inner_ok = if border_corners.is_zero() {
                rect_path(&mut builder, border_box, false)
            } else {
                rounded_rect_path(&mut builder, border_box, border_corners, false)
            };
            if outer_ok.is_ok() && inner_ok.is_ok() {
                items.push(fill_item(slot, builder.finish(), color));
                return;
            }
        }
    }

    if let Some(item) = rasterize_outer_box_shadow(
        border_box,
        border_corners,
        shadow_rect,
        shadow_corners,
        shadow.blur,
        shadow.color,
        slot,
        diagnostics,
    ) {
        items.push(item);
    }
}

/// Emits one `inset` `box-shadow` layer inside the padding box.
pub(in crate::builder) fn emit_inset_box_shadow(
    padding_box: BoxRect,
    padding_corners: Corners,
    shadow: &BoxShadowSpec,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    let hole_rect = BoxRect {
        x0: padding_box.x0 + shadow.offset_x + shadow.spread,
        y0: padding_box.y0 + shadow.offset_y + shadow.spread,
        x1: padding_box.x1 + shadow.offset_x - shadow.spread,
        y1: padding_box.y1 + shadow.offset_y - shadow.spread,
    };
    let hole_corners = if hole_rect.is_empty() {
        Corners::default()
    } else {
        spread_outer_corners(padding_corners, -shadow.spread)
            .normalize(hole_rect.width(), hole_rect.height())
    };
    if shadow.blur <= 0.05 {
        let Some(color) = linear_color(shadow.color) else {
            return;
        };
        if hole_rect.is_empty() {
            if padding_corners.is_zero() {
                if let Some(raster) = padding_box.raster() {
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::SolidRect {
                            rect: raster,
                            color,
                        },
                        transform: TransformNodeId::ROOT,
                        clip: None,
                        effect: EffectNodeId::ROOT,
                        scroll: ScrollNodeId::ROOT,
                    });
                }
            } else {
                let mut builder = Path::builder();
                if rounded_rect_path(&mut builder, padding_box, padding_corners, true).is_ok() {
                    items.push(fill_item(slot, builder.finish(), color));
                }
            }
            return;
        }
        if padding_corners.is_zero() && hole_corners.is_zero() {
            for band in subtract_rect(padding_box, hole_rect) {
                if let Some(raster) = band.raster() {
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::SolidRect {
                            rect: raster,
                            color,
                        },
                        transform: TransformNodeId::ROOT,
                        clip: None,
                        effect: EffectNodeId::ROOT,
                        scroll: ScrollNodeId::ROOT,
                    });
                }
            }
            return;
        }
        let inside = shadow.offset_x.abs() <= shadow.spread + EPS
            && shadow.offset_y.abs() <= shadow.spread + EPS
            && hole_rect.x0 >= padding_box.x0 - EPS
            && hole_rect.y0 >= padding_box.y0 - EPS
            && hole_rect.x1 <= padding_box.x1 + EPS
            && hole_rect.y1 <= padding_box.y1 + EPS;
        if inside {
            let mut builder = Path::builder();
            let outer_ok = if padding_corners.is_zero() {
                rect_path(&mut builder, padding_box, true)
            } else {
                rounded_rect_path(&mut builder, padding_box, padding_corners, true)
            };
            let inner_ok = if hole_corners.is_zero() {
                rect_path(&mut builder, hole_rect, false)
            } else {
                rounded_rect_path(&mut builder, hole_rect, hole_corners, false)
            };
            if outer_ok.is_ok() && inner_ok.is_ok() {
                items.push(fill_item(slot, builder.finish(), color));
                return;
            }
        }
    }

    if let Some(item) = rasterize_inset_box_shadow(
        padding_box,
        padding_corners,
        hole_rect,
        hole_corners,
        shadow.blur,
        shadow.color,
        slot,
        diagnostics,
    ) {
        items.push(item);
    }
}

/// Decomposes `outer \ cutout` into up to four disjoint axis-aligned rectangles.
fn subtract_rect(outer: BoxRect, cutout: BoxRect) -> Vec<BoxRect> {
    let cx0 = cutout.x0.clamp(outer.x0, outer.x1);
    let cy0 = cutout.y0.clamp(outer.y0, outer.y1);
    let cx1 = cutout.x1.clamp(outer.x0, outer.x1);
    let cy1 = cutout.y1.clamp(outer.y0, outer.y1);
    if cx0 >= cx1 || cy0 >= cy1 {
        return vec![outer];
    }
    let mut bands = Vec::with_capacity(4);
    for candidate in [
        BoxRect {
            x0: outer.x0,
            y0: outer.y0,
            x1: outer.x1,
            y1: cy0,
        },
        BoxRect {
            x0: outer.x0,
            y0: cy1,
            x1: outer.x1,
            y1: outer.y1,
        },
        BoxRect {
            x0: outer.x0,
            y0: cy0,
            x1: cx0,
            y1: cy1,
        },
        BoxRect {
            x0: cx1,
            y0: cy0,
            x1: outer.x1,
            y1: cy1,
        },
    ] {
        if !candidate.is_empty() {
            bands.push(candidate);
        }
    }
    bands
}

#[inline]
fn ellipse_dist_sq(x: f64, y: f64, cx: f64, cy: f64, r: Radius) -> f64 {
    let dx = (x - cx) / r.x;
    let dy = (y - cy) / r.y;
    dx * dx + dy * dy
}

/// Subpixel coverage (`[0, 1]`) of pixel `[px, px+1] x [py, py+1]` against `(rect, corners)`.
pub(in crate::builder) fn rounded_rect_pixel_coverage(
    rect: BoxRect,
    corners: Corners,
    px: f64,
    py: f64,
) -> f32 {
    if rect.is_empty()
        || px + 1.0 <= rect.x0
        || px >= rect.x1
        || py + 1.0 <= rect.y0
        || py >= rect.y1
    {
        return 0.0;
    }
    let in_corner = !corners.is_zero()
        && ((px < rect.x0 + corners.top_left.x && py < rect.y0 + corners.top_left.y)
            || (px + 1.0 > rect.x1 - corners.top_right.x && py < rect.y0 + corners.top_right.y)
            || (px + 1.0 > rect.x1 - corners.bottom_right.x
                && py + 1.0 > rect.y1 - corners.bottom_right.y)
            || (px < rect.x0 + corners.bottom_left.x
                && py + 1.0 > rect.y1 - corners.bottom_left.y));
    if !in_corner {
        let ox = (px + 1.0).min(rect.x1) - px.max(rect.x0);
        let oy = (py + 1.0).min(rect.y1) - py.max(rect.y0);
        if ox <= 0.0 || oy <= 0.0 {
            return 0.0;
        }
        return (ox * oy).clamp(0.0, 1.0) as f32;
    }
    // Bit-exact fast accept/reject for corner pixels wholly inside one normalized quadrant:
    // because ellipse distance is monotone in both axes per quadrant, checking only the
    // farthest/closest pixel corners eliminates 16x supersampling away from the 1px arc.
    if px >= rect.x0 && px + 1.0 <= rect.x1 && py >= rect.y0 && py + 1.0 <= rect.y1 {
        if px + 1.0 <= rect.x0 + corners.top_left.x && py + 1.0 <= rect.y0 + corners.top_left.y {
            let r = corners.top_left;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x0 + r.x, rect.y0 + r.y);
            if ellipse_dist_sq(px, py, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px + 1.0, py + 1.0, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px >= rect.x1 - corners.top_right.x && py + 1.0 <= rect.y0 + corners.top_right.y {
            let r = corners.top_right;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x1 - r.x, rect.y0 + r.y);
            if ellipse_dist_sq(px + 1.0, py, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px, py + 1.0, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px >= rect.x1 - corners.bottom_right.x && py >= rect.y1 - corners.bottom_right.y {
            let r = corners.bottom_right;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x1 - r.x, rect.y1 - r.y);
            if ellipse_dist_sq(px + 1.0, py + 1.0, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px, py, cx, cy, r) > 1.0 {
                return 0.0;
            }
        } else if px + 1.0 <= rect.x0 + corners.bottom_left.x
            && py >= rect.y1 - corners.bottom_left.y
        {
            let r = corners.bottom_left;
            if r.x <= EPS || r.y <= EPS {
                return 1.0;
            }
            let (cx, cy) = (rect.x0 + r.x, rect.y1 - r.y);
            if ellipse_dist_sq(px, py + 1.0, cx, cy, r) <= 1.0 {
                return 1.0;
            }
            if ellipse_dist_sq(px + 1.0, py, cx, cy, r) > 1.0 {
                return 0.0;
            }
        }
    }
    let mut hits = 0u32;
    for sy in 0..4 {
        let y = py + (f64::from(sy) + 0.5) * 0.25;
        for sx in 0..4 {
            let x = px + (f64::from(sx) + 0.5) * 0.25;
            if point_in_rounded_rect(rect, corners, x, y) {
                hits += 1;
            }
        }
    }
    hits as f32 / 16.0
}

pub(in crate::builder) fn point_in_rounded_rect(
    rect: BoxRect,
    corners: Corners,
    x: f64,
    y: f64,
) -> bool {
    if x < rect.x0 || x > rect.x1 || y < rect.y0 || y > rect.y1 {
        return false;
    }
    let check = |cx: f64, cy: f64, r: Radius| -> bool {
        if r.x <= EPS || r.y <= EPS {
            return true;
        }
        let dx = (x - cx) / r.x;
        let dy = (y - cy) / r.y;
        dx * dx + dy * dy <= 1.0
    };
    if x < rect.x0 + corners.top_left.x && y < rect.y0 + corners.top_left.y {
        return check(
            rect.x0 + corners.top_left.x,
            rect.y0 + corners.top_left.y,
            corners.top_left,
        );
    }
    if x > rect.x1 - corners.top_right.x && y < rect.y0 + corners.top_right.y {
        return check(
            rect.x1 - corners.top_right.x,
            rect.y0 + corners.top_right.y,
            corners.top_right,
        );
    }
    if x > rect.x1 - corners.bottom_right.x && y > rect.y1 - corners.bottom_right.y {
        return check(
            rect.x1 - corners.bottom_right.x,
            rect.y1 - corners.bottom_right.y,
            corners.bottom_right,
        );
    }
    if x < rect.x0 + corners.bottom_left.x && y > rect.y1 - corners.bottom_left.y {
        return check(
            rect.x0 + corners.bottom_left.x,
            rect.y1 - corners.bottom_left.y,
            corners.bottom_left,
        );
    }
    true
}

// Both masks need exactly the padding sampled by the finite kernel.
fn shadow_blur_radius(blur: f64) -> usize {
    (blur * 1.5).ceil().min(96.0) as usize
}

/// Separable 2D Gaussian blur (`sigma = blur * 0.5`, CSS Backgrounds 3 §7.2).
///
/// Small blurs use exact Gaussian weights; larger blurs use a three-pass
/// sliding-window box blur (`O(W * H)` independent of radius, matching
/// `ae-raster`'s layer blur).
fn gaussian_blur_alpha(alpha: &mut [f32], width: usize, height: usize, blur: f64) {
    let sigma = blur * 0.5;
    if sigma <= 0.1 || width == 0 || height == 0 {
        return;
    }
    if blur > 4.0 {
        let ideal = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
        let mut box_width = (ideal.round() as i64) | 1;
        if box_width < 1 {
            box_width = 1;
        }
        let box_radius = usize::try_from((box_width - 1) / 2)
            .unwrap_or(0)
            .min(shadow_blur_radius(blur));
        if box_radius > 0 {
            let mut scratch = vec![0.0_f32; alpha.len()];
            for _ in 0..3 {
                box_blur_horizontal_alpha(alpha, &mut scratch, width, height, box_radius);
                box_blur_vertical_alpha(&scratch, alpha, width, height, box_radius);
            }
            return;
        }
    }
    let radius = shadow_blur_radius(blur);
    let inv_two_sigma_sq = 1.0 / (2.0 * sigma * sigma);
    let mut weights = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0_f64;
    for offset in -radius.cast_signed()..=radius.cast_signed() {
        let d = offset as f64;
        let w = (-d * d * inv_two_sigma_sq).exp();
        weights.push(w as f32);
        sum += w;
    }
    let inv_sum = (1.0 / sum) as f32;
    for w in &mut weights {
        *w *= inv_sum;
    }
    let mut temp = vec![0.0_f32; alpha.len()];
    let w_isize = width.cast_signed();
    let h_isize = height.cast_signed();
    let r_isize = radius.cast_signed();
    for y in 0..height {
        let row_offset = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            let xi = x.cast_signed();
            for k in -r_isize..=r_isize {
                let sx = xi + k;
                if sx >= 0 && sx < w_isize {
                    acc += alpha[row_offset + sx as usize] * weights[(k + r_isize) as usize];
                }
            }
            temp[row_offset + x] = acc;
        }
    }
    for y in 0..height {
        let yi = y.cast_signed();
        let row_offset = y * width;
        for x in 0..width {
            let mut acc = 0.0_f32;
            for k in -r_isize..=r_isize {
                let sy = yi + k;
                if sy >= 0 && sy < h_isize {
                    acc += temp[sy as usize * width + x] * weights[(k + r_isize) as usize];
                }
            }
            alpha[row_offset + x] = acc;
        }
    }
}

fn box_blur_horizontal_alpha(
    src: &[f32],
    dst: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
) {
    let inv_window = 1.0 / (radius * 2 + 1) as f32;
    for y in 0..height {
        let row = y * width;
        let mut sum = 0.0_f32;
        for sample in 0..=radius.min(width - 1) {
            sum += src[row + sample];
        }
        for x in 0..width {
            dst[row + x] = sum * inv_window;
            if let Some(added) = x.checked_add(radius + 1)
                && added < width
            {
                sum += src[row + added];
            }
            if let Some(removed) = x.checked_sub(radius) {
                sum -= src[row + removed];
            }
        }
    }
}

pub(in crate::builder) fn box_blur_vertical_alpha(
    src: &[f32],
    dst: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let inv_window = 1.0 / (radius * 2 + 1) as f32;
    let mut col_sums = vec![0.0_f32; width];
    let init_end = radius.min(height - 1);
    for sample in 0..=init_end {
        let row = &src[sample * width..(sample + 1) * width];
        for (sum, &val) in col_sums.iter_mut().zip(row) {
            *sum += val;
        }
    }
    for y in 0..height {
        let dst_row = &mut dst[y * width..(y + 1) * width];
        for (out, &sum) in dst_row.iter_mut().zip(&col_sums) {
            *out = sum * inv_window;
        }
        if let Some(added) = y.checked_add(radius + 1)
            && added < height
        {
            let add_row = &src[added * width..(added + 1) * width];
            for (sum, &val) in col_sums.iter_mut().zip(add_row) {
                *sum += val;
            }
        }
        if let Some(removed) = y.checked_sub(radius) {
            let rem_row = &src[removed * width..(removed + 1) * width];
            for (sum, &val) in col_sums.iter_mut().zip(rem_row) {
                *sum -= val;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::builder) enum ShadowKind {
    Outer,
    Inset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::builder) struct BoxRectKey([i64; 4]);

impl BoxRectKey {
    fn from_rect(rect: BoxRect) -> Self {
        Self([
            quantize_coord(rect.x0),
            quantize_coord(rect.y0),
            quantize_coord(rect.x1),
            quantize_coord(rect.y1),
        ])
    }

    pub(super) const ZERO: Self = Self([0; 4]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::builder) struct CornersKey([i64; 8]);

impl CornersKey {
    fn from_corners(c: Corners) -> Self {
        Self([
            quantize_coord(c.top_left.x),
            quantize_coord(c.top_left.y),
            quantize_coord(c.top_right.x),
            quantize_coord(c.top_right.y),
            quantize_coord(c.bottom_right.x),
            quantize_coord(c.bottom_right.y),
            quantize_coord(c.bottom_left.x),
            quantize_coord(c.bottom_left.y),
        ])
    }

    pub(super) const ZERO: Self = Self([0; 8]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::builder) struct ShadowCacheKey {
    pub(super) kind: ShadowKind,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) primary_rect: BoxRectKey,
    pub(super) primary_corners: CornersKey,
    pub(super) secondary_rect: BoxRectKey,
    pub(super) secondary_corners: CornersKey,
    pub(super) blur_bits: u64,
    pub(super) rgb: [u8; 3],
    pub(super) alpha_bits: u32,
}

/// Quantizes relative shadow coordinates to `1/65536` CSS pixel (~1.5e-5 px,
/// far below the 1/4 px supersampling grid) so identical boxes at different
/// document offsets do not miss the cache due to IEEE-754 subtraction ULP noise.
fn quantize_coord(value: f64) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    (value * 65_536.0).round() as i64
}

fn canonical_f64_bits(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn canonical_f32_bits(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn relative_box(rect: BoxRect, origin_x: f64, origin_y: f64) -> BoxRect {
    BoxRect {
        x0: rect.x0 - origin_x,
        y0: rect.y0 - origin_y,
        x1: rect.x1 - origin_x,
        y1: rect.y1 - origin_y,
    }
}

/// Bounded LRU shadow cache sized to match `MAX_BOX_SHADOW_PIXELS * 4` (64 MiB)
/// so a single page's full shadow working set does not self-evict on rebuilds.
const SHADOW_CACHE_MAX_ENTRIES: usize = 512;
const SHADOW_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct ShadowCacheEntry {
    pub(super) image: std::sync::Arc<ae_raster::scene::Image>,
    pub(super) bytes: usize,
    pub(super) last_used: u64,
}

/// Bounded LRU cache of translation-invariant rasterized box-shadow bitmaps.
///
/// Spec: CSS Backgrounds 3 §7.2 (blurred outer and inset shadows depend only
/// on relative box geometry, corner radii, blur sigma, and color).
pub(in crate::builder) struct ShadowImageCache {
    pub(super) entries: std::collections::HashMap<ShadowCacheKey, ShadowCacheEntry>,
    pub(super) total_bytes: usize,
    pub(super) clock: u64,
    pub(super) max_entries: usize,
    pub(super) max_bytes: usize,
}

impl ShadowImageCache {
    pub(super) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            total_bytes: 0,
            clock: 0,
            max_entries,
            max_bytes,
        }
    }

    pub(super) fn get(
        &mut self,
        key: &ShadowCacheKey,
    ) -> Option<std::sync::Arc<ae_raster::scene::Image>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(std::sync::Arc::clone(&entry.image))
    }

    pub(super) fn insert(
        &mut self,
        key: ShadowCacheKey,
        image: std::sync::Arc<ae_raster::scene::Image>,
    ) {
        let bytes = image.pixels.len();
        if self.max_entries == 0 || bytes > self.max_bytes / 2 {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            ShadowCacheEntry {
                image,
                bytes,
                last_used: self.clock,
            },
        );
    }
}

fn shadow_image_cache() -> &'static std::sync::Mutex<ShadowImageCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ShadowImageCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        std::sync::Mutex::new(ShadowImageCache::new(
            SHADOW_CACHE_MAX_ENTRIES,
            SHADOW_CACHE_MAX_BYTES,
        ))
    })
}

fn cached_shadow_image(
    key: ShadowCacheKey,
    build: impl FnOnce() -> Option<std::sync::Arc<ae_raster::scene::Image>>,
) -> Option<std::sync::Arc<ae_raster::scene::Image>> {
    if let Ok(mut cache) = shadow_image_cache().lock()
        && let Some(hit) = cache.get(&key)
    {
        return Some(hit);
    }
    let rendered = build()?;
    if let Ok(mut cache) = shadow_image_cache().lock() {
        cache.insert(key, std::sync::Arc::clone(&rendered));
    }
    Some(rendered)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn rasterize_outer_box_shadow(
    border_box: BoxRect,
    border_corners: Corners,
    shadow_rect: BoxRect,
    shadow_corners: Corners,
    blur: f64,
    color: Rgba,
    node: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
) -> Option<DisplayItem> {
    let pad = shadow_blur_radius(blur) as f64;
    let bounds = BoxRect {
        x0: (shadow_rect.x0 - pad).floor(),
        y0: (shadow_rect.y0 - pad).floor(),
        x1: (shadow_rect.x1 + pad).ceil(),
        y1: (shadow_rect.y1 + pad).ceil(),
    };
    if bounds.is_empty() {
        return None;
    }
    let width = bounds.width() as u32;
    let height = bounds.height() as u32;
    let byte_len = ae_raster::scene::pixel_byte_len(width, height).ok()?;
    let px_count = byte_len / 4;
    let total = diagnostics.svg_surface_pixels.checked_add(px_count)?;
    if total > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let dest = bounds.raster()?;
    let local_shadow = relative_box(shadow_rect, bounds.x0, bounds.y0);
    let local_border = relative_box(border_box, bounds.x0, bounds.y0);
    let [r_u8, g_u8, b_u8, _] = color.to_u8_rgba();
    let key = ShadowCacheKey {
        kind: ShadowKind::Outer,
        width,
        height,
        primary_rect: BoxRectKey::from_rect(local_shadow),
        primary_corners: CornersKey::from_corners(shadow_corners),
        secondary_rect: BoxRectKey::from_rect(local_border),
        secondary_corners: CornersKey::from_corners(border_corners),
        blur_bits: canonical_f64_bits(blur),
        rgb: [r_u8, g_u8, b_u8],
        alpha_bits: canonical_f32_bits(color.a),
    };
    let image = cached_shadow_image(key, || {
        let w_usize = width as usize;
        let h_usize = height as usize;
        let mut alpha = vec![0.0_f32; px_count];
        let row_start = (local_shadow.y0.floor().max(0.0) as usize).min(h_usize);
        let row_end = (local_shadow.y1.ceil().max(0.0) as usize).min(h_usize);
        let col_start = (local_shadow.x0.floor().max(0.0) as usize).min(w_usize);
        let col_end = (local_shadow.x1.ceil().max(0.0) as usize).min(w_usize);
        for row in row_start..row_end {
            let py = row as f64;
            let row_off = row * w_usize;
            for col in col_start..col_end {
                let px = col as f64;
                alpha[row_off + col] =
                    rounded_rect_pixel_coverage(local_shadow, shadow_corners, px, py);
            }
        }
        gaussian_blur_alpha(&mut alpha, w_usize, h_usize, blur);
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(byte_len).ok()?;
        for row in 0..h_usize {
            let py = row as f64;
            let row_off = row * w_usize;
            let row_hits_border = py + 1.0 > local_border.y0 && py < local_border.y1;
            for col in 0..w_usize {
                let blurred = alpha[row_off + col];
                if blurred <= 0.0 {
                    pixels.extend_from_slice(&[r_u8, g_u8, b_u8, 0]);
                    continue;
                }
                let mask = if row_hits_border {
                    let px = col as f64;
                    if px + 1.0 > local_border.x0 && px < local_border.x1 {
                        1.0 - rounded_rect_pixel_coverage(local_border, border_corners, px, py)
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                let a = (blurred * mask * color.a).clamp(0.0, 1.0);
                let a_u8 = (a * 255.0).round() as u8;
                pixels.extend_from_slice(&[r_u8, g_u8, b_u8, a_u8]);
            }
        }
        Some(std::sync::Arc::new(
            ae_raster::scene::Image::new(width, height, pixels).ok()?,
        ))
    })?;
    diagnostics.svg_surface_pixels = total;
    Some(DisplayItem {
        node,
        kind: DisplayItemKind::Image(crate::display::ImageTile { rect: dest, image }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    })
}

#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn rasterize_inset_box_shadow(
    padding_box: BoxRect,
    padding_corners: Corners,
    hole_rect: BoxRect,
    hole_corners: Corners,
    blur: f64,
    color: Rgba,
    node: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
) -> Option<DisplayItem> {
    let bounds = BoxRect {
        x0: padding_box.x0.floor(),
        y0: padding_box.y0.floor(),
        x1: padding_box.x1.ceil(),
        y1: padding_box.y1.ceil(),
    };
    if bounds.is_empty() {
        return None;
    }
    let pad = shadow_blur_radius(blur);
    let width = bounds.width() as u32;
    let height = bounds.height() as u32;
    let byte_len = ae_raster::scene::pixel_byte_len(width, height).ok()?;
    let px_count = byte_len / 4;
    let total = diagnostics.svg_surface_pixels.checked_add(px_count)?;
    if total > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let w_usize = width as usize;
    let h_usize = height as usize;
    let gw = w_usize + pad * 2;
    let gh = h_usize + pad * 2;
    let mask_pixels = gw.checked_mul(gh)?;
    if mask_pixels > MAX_BOX_SHADOW_PIXELS {
        return None;
    }
    let dest = bounds.raster()?;
    let local_padding = relative_box(padding_box, bounds.x0, bounds.y0);
    let local_hole = relative_box(hole_rect, bounds.x0, bounds.y0);
    let hole_empty = hole_rect.is_empty();
    let [r_u8, g_u8, b_u8, _] = color.to_u8_rgba();
    let key = ShadowCacheKey {
        kind: ShadowKind::Inset,
        width,
        height,
        primary_rect: BoxRectKey::from_rect(local_padding),
        primary_corners: CornersKey::from_corners(padding_corners),
        secondary_rect: if hole_empty {
            BoxRectKey::ZERO
        } else {
            BoxRectKey::from_rect(local_hole)
        },
        secondary_corners: if hole_empty {
            CornersKey::ZERO
        } else {
            CornersKey::from_corners(hole_corners)
        },
        blur_bits: canonical_f64_bits(blur),
        rgb: [r_u8, g_u8, b_u8],
        alpha_bits: canonical_f32_bits(color.a),
    };
    let image = cached_shadow_image(key, || {
        let mut alpha = vec![1.0_f32; mask_pixels];
        if !hole_empty {
            let pad_f = pad as f64;
            let row_start = ((local_hole.y0 + pad_f).floor().max(0.0) as usize).min(gh);
            let row_end = ((local_hole.y1 + pad_f).ceil().max(0.0) as usize).min(gh);
            let col_start = ((local_hole.x0 + pad_f).floor().max(0.0) as usize).min(gw);
            let col_end = ((local_hole.x1 + pad_f).ceil().max(0.0) as usize).min(gw);
            for row in row_start..row_end {
                let py = row as f64 - pad_f;
                let row_off = row * gw;
                for col in col_start..col_end {
                    let px = col as f64 - pad_f;
                    alpha[row_off + col] =
                        1.0 - rounded_rect_pixel_coverage(local_hole, hole_corners, px, py);
                }
            }
            gaussian_blur_alpha(&mut alpha, gw, gh, blur);
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(byte_len).ok()?;
        for row in 0..h_usize {
            let py = row as f64;
            let row_off = (row + pad) * gw;
            for col in 0..w_usize {
                let blurred = alpha[row_off + col + pad];
                if blurred <= 0.0 {
                    pixels.extend_from_slice(&[r_u8, g_u8, b_u8, 0]);
                    continue;
                }
                let px = col as f64;
                let clip_cov = rounded_rect_pixel_coverage(local_padding, padding_corners, px, py);
                let a = (blurred * clip_cov * color.a).clamp(0.0, 1.0);
                let a_u8 = (a * 255.0).round() as u8;
                pixels.extend_from_slice(&[r_u8, g_u8, b_u8, a_u8]);
            }
        }
        Some(std::sync::Arc::new(
            ae_raster::scene::Image::new(width, height, pixels).ok()?,
        ))
    })?;
    diagnostics.svg_surface_pixels = total;
    Some(DisplayItem {
        node,
        kind: DisplayItemKind::Image(crate::display::ImageTile { rect: dest, image }),
        transform: TransformNodeId::ROOT,
        clip: None,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    })
}
