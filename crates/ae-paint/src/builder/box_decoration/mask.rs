use super::super::BuildDiagnostics;
use super::BoxRect;
use super::Corners;
use super::ItemClip;
use super::Radius;
use super::background::emit_gradient_layers;
use super::background::first_url;
use super::background::property_layer_slice;
use super::background::resolve_bg_len_pct;
use super::background::resolve_position_property;
use super::gradient;
use super::rounded_rect_path;
use crate::display::DisplayItem;
use crate::display::DisplayItemKind;
use ae_base::NodeSlot;
use ae_css::ComponentValue;
use ae_css::color::Rgba;
use ae_css::parser::split_top_level_commas;
use ae_css::tokenizer::Token;
use ae_css::values::LengthPercentage;
use ae_css::values::ValueContext;
use ae_raster::FillRule;
use ae_raster::LinearColor;
use ae_raster::PathBuilder;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
/// Paints a `background-color` modulated by a gradient `mask-image` when
/// CSS Masking 1 §7.4 applies. Returns `true` when a gradient mask handled
/// (or skipped as unsupported) painting so solid unmasked fallback does not run.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_gradient_masked_background(
    rect: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    base: LinearColor,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    clips: &mut Vec<ItemClip>,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let gradient::BackgroundGradients::Layers(mut layers) =
        gradient::resolve_mask_gradients(computed, rect)
    else {
        return false;
    };
    if layers.len() != 1 {
        return false;
    }
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let mask_alpha = |stop: LinearColor| -> f32 {
        let factor = if luminance_mode {
            let luma = (0.2126 * stop.r + 0.7152 * stop.g + 0.0722 * stop.b).clamp(0.0, 1.0);
            luma * stop.a
        } else {
            stop.a
        };
        (base.a * factor).clamp(0.0, 1.0)
    };
    let tint = |stop: LinearColor| -> Option<LinearColor> {
        LinearColor::new(base.r, base.g, base.b, mask_alpha(stop)).ok()
    };
    for layer in &mut layers {
        match layer {
            gradient::ResolvedGradient::TwoStopLinear(linear) => {
                let (Some(start), Some(end)) = (tint(linear.start_color), tint(linear.end_color))
                else {
                    return false;
                };
                linear.start_color = start;
                linear.end_color = end;
            }
            gradient::ResolvedGradient::Multi { stops, .. } => {
                for stop in stops {
                    let Some(color) = tint(stop.color) else {
                        return false;
                    };
                    stop.color = color;
                }
            }
        }
    }
    emit_gradient_layers(
        rect,
        corners,
        rect,
        corners,
        layers,
        slot,
        diagnostics,
        clips,
        items,
    );
    true
}

/// First `url()` reference in CSS `mask-image` / `-webkit-mask-image` / `mask` / `-webkit-mask`.
///
/// Spec: CSS Masking Module Level 1 §5.1.
pub(in crate::builder) fn mask_image_url(computed: &ComputedStyle) -> Option<String> {
    for property in ["mask-image", "-webkit-mask-image", "mask", "-webkit-mask"] {
        let Some(value) = computed.get(property) else {
            continue;
        };
        if let PropertyValue::Tokens(tokens) = value
            && let Some(url) = first_url(tokens)
        {
            return Some(url);
        }
    }
    None
}

/// Parsed position, size, and repeat tokens from a single layer of CSS
/// `mask` / `-webkit-mask` shorthand.
///
/// Spec: CSS Masking Module Level 1 §7.9 (`<mask-layer>`).
struct MaskShorthandLayer<'a> {
    position: Vec<&'a ComponentValue>,
    size: Vec<&'a ComponentValue>,
    repeat: Vec<&'a ComponentValue>,
}

fn parse_mask_shorthand_layer(computed: &ComputedStyle) -> Option<MaskShorthandLayer<'_>> {
    let tokens =
        ["mask", "-webkit-mask"]
            .into_iter()
            .find_map(|prop| match computed.get(prop) {
                Some(PropertyValue::Tokens(tokens)) => Some(tokens.as_slice()),
                _ => None,
            })?;
    let parts = split_top_level_commas(tokens);
    let layer = parts.first().copied().unwrap_or(tokens);
    let mut position = Vec::new();
    let mut size = Vec::new();
    let mut repeat = Vec::new();
    let mut in_size = false;
    for comp in layer {
        match comp {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Delim('/')) => {
                in_size = true;
            }
            ComponentValue::PreservedToken(Token::Url(_)) => {
                in_size = false;
            }
            ComponentValue::Function { name, .. } if gradient::is_image_function(name) => {
                in_size = false;
            }
            ComponentValue::PreservedToken(Token::Ident(kw)) => {
                let lower = kw.to_ascii_lowercase();
                match lower.as_str() {
                    "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round" => {
                        in_size = false;
                        repeat.push(comp);
                    }
                    "cover" | "contain" | "auto" if in_size => {
                        size.push(comp);
                    }
                    "left" | "right" | "top" | "bottom" | "center" => {
                        in_size = false;
                        position.push(comp);
                    }
                    _ => {
                        in_size = false;
                    }
                }
            }
            other => {
                if in_size {
                    size.push(other);
                    if size.len() >= 2 {
                        in_size = false;
                    }
                } else {
                    position.push(other);
                }
            }
        }
    }
    Some(MaskShorthandLayer {
        position,
        size,
        repeat,
    })
}

fn mask_size_from_comps(
    comps: &[&ComponentValue],
    area_w: f64,
    area_h: f64,
    img_w: f64,
    img_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let parse_axis = |comp: &ComponentValue, basis: f64| -> Option<Option<f64>> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = comp
            && kw.eq_ignore_ascii_case("auto")
        {
            return Some(None);
        }
        resolve_bg_len_pct(comp, basis, ctx).map(|px| Some(px.max(0.0)))
    };
    match comps {
        [] => Some((img_w, img_h)),
        [ComponentValue::PreservedToken(Token::Ident(kw))] => {
            if kw.eq_ignore_ascii_case("auto") {
                Some((img_w, img_h))
            } else if kw.eq_ignore_ascii_case("cover") {
                let scale = (area_w / img_w).max(area_h / img_h);
                Some((img_w * scale, img_h * scale))
            } else if kw.eq_ignore_ascii_case("contain") {
                let scale = (area_w / img_w).min(area_h / img_h);
                Some((img_w * scale, img_h * scale))
            } else {
                None
            }
        }
        [single] => match parse_axis(single, area_w)? {
            None => Some((img_w, img_h)),
            Some(w) => Some((w, (w * img_h / img_w).max(0.0))),
        },
        [first, second] => match (parse_axis(first, area_w)?, parse_axis(second, area_h)?) {
            (None, None) => Some((img_w, img_h)),
            (Some(w), None) => Some((w, (w * img_h / img_w).max(0.0))),
            (None, Some(h)) => Some(((h * img_w / img_h).max(0.0), h)),
            (Some(w), Some(h)) => Some((w, h)),
        },
        _ => None,
    }
}

fn mask_position_from_comps(
    comps: &[&ComponentValue],
    area_w: f64,
    area_h: f64,
    tile_w: f64,
    tile_h: f64,
    ctx: &ValueContext,
) -> Option<(f64, f64)> {
    let pct_pos = |pct: f64, area: f64, tile: f64| (area - tile) * pct / 100.0;
    let len_or_pct = |cv: &ComponentValue, area: f64, tile: f64| -> Option<f64> {
        match cv {
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                Some(pct_pos(*value, area, tile))
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
                Some(0.0)
            }
            other => {
                let lp = LengthPercentage::parse(std::slice::from_ref(other)).ok()?;
                match lp {
                    LengthPercentage::Percentage(p) => Some(pct_pos(p, area, tile)),
                    _ => resolve_bg_len_pct(other, area - tile, ctx),
                }
            }
        }
    };
    let resolve_kw_x = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("left") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_w, tile_w))
        } else if kw.eq_ignore_ascii_case("right") {
            Some(area_w - tile_w)
        } else {
            None
        }
    };
    let resolve_kw_y = |kw: &str| -> Option<f64> {
        if kw.eq_ignore_ascii_case("top") {
            Some(0.0)
        } else if kw.eq_ignore_ascii_case("center") {
            Some(pct_pos(50.0, area_h, tile_h))
        } else if kw.eq_ignore_ascii_case("bottom") {
            Some(area_h - tile_h)
        } else {
            None
        }
    };
    match comps {
        [] => Some((0.0, 0.0)),
        [single] => {
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = single {
                if let Some(x) = resolve_kw_x(kw) {
                    return Some((x, pct_pos(50.0, area_h, tile_h)));
                }
                if let Some(y) = resolve_kw_y(kw) {
                    return Some((pct_pos(50.0, area_w, tile_w), y));
                }
                return None;
            }
            Some((
                len_or_pct(single, area_w, tile_w)?,
                pct_pos(50.0, area_h, tile_h),
            ))
        }
        [a, b] => {
            if let (
                ComponentValue::PreservedToken(Token::Ident(ka)),
                ComponentValue::PreservedToken(Token::Ident(kb)),
            ) = (a, b)
            {
                if let (Some(x), Some(y)) = (resolve_kw_x(ka), resolve_kw_y(kb)) {
                    return Some((x, y));
                }
                if let (Some(y), Some(x)) = (resolve_kw_y(ka), resolve_kw_x(kb)) {
                    return Some((x, y));
                }
                return None;
            }
            let x = match a {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_x(kw)?,
                other => len_or_pct(other, area_w, tile_w)?,
            };
            let y = match b {
                ComponentValue::PreservedToken(Token::Ident(kw)) => resolve_kw_y(kw)?,
                other => len_or_pct(other, area_h, tile_h)?,
            };
            Some((x, y))
        }
        _ => None,
    }
}

fn mask_repeat_from_comps(comps: &[&ComponentValue]) -> Option<(bool, bool)> {
    let parse_kw = |kw: &str| -> Option<(bool, bool)> {
        match kw.to_ascii_lowercase().as_str() {
            "repeat" | "space" | "round" => Some((true, true)),
            "no-repeat" => Some((false, false)),
            "repeat-x" => Some((true, false)),
            "repeat-y" => Some((false, true)),
            _ => None,
        }
    };
    let parse_axis = |kw: &str| -> Option<bool> {
        match kw.to_ascii_lowercase().as_str() {
            "repeat" | "space" | "round" => Some(true),
            "no-repeat" => Some(false),
            _ => None,
        }
    };
    let idents: Vec<&str> = comps
        .iter()
        .filter_map(|t| match t {
            ComponentValue::PreservedToken(Token::Ident(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    match idents.as_slice() {
        [] => Some((true, true)),
        [single] => parse_kw(single),
        [rx, ry] => Some((parse_axis(rx)?, parse_axis(ry)?)),
        _ => None,
    }
}

fn resolve_mask_placement(
    computed: &ComputedStyle,
    rect: BoxRect,
    img_w: f64,
    img_h: f64,
) -> Option<(f64, f64, f64, f64, bool, bool)> {
    let shorthand = parse_mask_shorthand_layer(computed);
    let has_size_longhand =
        computed.get("mask-size").is_some() || computed.get("-webkit-mask-size").is_some();
    let has_pos_longhand =
        computed.get("mask-position").is_some() || computed.get("-webkit-mask-position").is_some();
    let has_repeat_longhand =
        computed.get("mask-repeat").is_some() || computed.get("-webkit-mask-repeat").is_some();
    let has_shorthand_layout = shorthand
        .as_ref()
        .is_some_and(|s| !s.size.is_empty() || !s.position.is_empty() || !s.repeat.is_empty());
    if !has_size_longhand && !has_pos_longhand && !has_repeat_longhand && !has_shorthand_layout {
        return None;
    }
    let ctx = gradient::gradient_value_context(computed);
    let area_w = rect.width();
    let area_h = rect.height();
    let (tile_w, tile_h) = if let Some(prop) = ["mask-size", "-webkit-mask-size"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        match computed.get(prop) {
            Some(PropertyValue::Keyword(kw)) => {
                let cv = ComponentValue::PreservedToken(Token::Ident(kw.clone()));
                mask_size_from_comps(&[&cv], area_w, area_h, img_w, img_h, &ctx)
                    .unwrap_or((area_w, area_h))
            }
            Some(PropertyValue::Tokens(_)) => {
                let slice = property_layer_slice(computed, prop, 0).unwrap_or(&[]);
                let comps: Vec<&ComponentValue> = slice
                    .iter()
                    .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                    .collect();
                mask_size_from_comps(&comps, area_w, area_h, img_w, img_h, &ctx)
                    .unwrap_or((area_w, area_h))
            }
            _ => (area_w, area_h),
        }
    } else if let Some(ref sh) = shorthand
        && !sh.size.is_empty()
    {
        mask_size_from_comps(&sh.size, area_w, area_h, img_w, img_h, &ctx)
            .unwrap_or((area_w, area_h))
    } else {
        (img_w, img_h)
    };
    let (pos_x, pos_y) = if let Some(prop) = ["mask-position", "-webkit-mask-position"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        resolve_position_property(
            computed,
            prop,
            0,
            (0.0, 0.0),
            area_w,
            area_h,
            tile_w,
            tile_h,
            &ctx,
        )
        .unwrap_or((0.0, 0.0))
    } else if let Some(ref sh) = shorthand
        && !sh.position.is_empty()
    {
        mask_position_from_comps(&sh.position, area_w, area_h, tile_w, tile_h, &ctx)
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };
    let (repeat_x, repeat_y) = if let Some(prop) = ["mask-repeat", "-webkit-mask-repeat"]
        .into_iter()
        .find(|p| computed.get(p).is_some())
    {
        match computed.get(prop) {
            Some(PropertyValue::Keyword(kw)) => {
                let cv = ComponentValue::PreservedToken(Token::Ident(kw.clone()));
                mask_repeat_from_comps(&[&cv]).unwrap_or((true, true))
            }
            Some(PropertyValue::Tokens(_)) => {
                let slice = property_layer_slice(computed, prop, 0).unwrap_or(&[]);
                let comps: Vec<&ComponentValue> = slice
                    .iter()
                    .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                    .collect();
                mask_repeat_from_comps(&comps).unwrap_or((true, true))
            }
            _ => (true, true),
        }
    } else if let Some(ref sh) = shorthand
        && !sh.repeat.is_empty()
    {
        mask_repeat_from_comps(&sh.repeat).unwrap_or((true, true))
    } else {
        (true, true)
    };
    Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y))
}

/// Paints a masked `background-color` by modulating the resolved mask image's
/// alpha (or luminance when `mask-mode: luminance`) with the background color,
/// honoring `mask-size`, `mask-position`, `mask-repeat`, and `mask` shorthand.
///
/// Spec: CSS Masking Module Level 1 §§5, 7.4–7.9.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_masked_background(
    rect: BoxRect,
    computed: &ComputedStyle,
    rgba: Rgba,
    mask_url: &str,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(store) = images else {
        return false;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        return false;
    };
    let Some(key) = resolve(mask_url) else {
        return false;
    };
    let Some(mask) = store.by_url.get(&key) else {
        return false;
    };
    if mask.width == 0 || mask.height == 0 {
        return false;
    }
    let Some(area) = rect.raster() else {
        diagnostics.invalid_rects += 1;
        return true;
    };
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let base_alpha = f64::from(rgba.a.clamp(0.0, 1.0));
    let mut pixels = Vec::with_capacity(mask.pixels.len());
    for px in mask.pixels.as_chunks::<4>().0 {
        let mask_factor = if luminance_mode {
            let a = f64::from(px[3]) / 255.0;
            let luma =
                (0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]))
                    / 255.0;
            luma * a
        } else {
            f64::from(px[3]) / 255.0
        };
        let out_a = ((base_alpha * mask_factor).clamp(0.0, 1.0) * 255.0).round() as u8;
        pixels.extend_from_slice(&[r, g, b, out_a]);
    }
    let Ok(tinted) = ae_raster::Image::new(mask.width, mask.height, pixels) else {
        return false;
    };
    let tinted = std::sync::Arc::new(tinted);
    if let Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y)) = resolve_mask_placement(
        computed,
        rect,
        f64::from(mask.width),
        f64::from(mask.height),
    ) {
        const MAX_MASK_TILES: u32 = 256;
        let origin_x = rect.x0 + pos_x;
        let origin_y = rect.y0 + pos_y;
        if !(tile_w.is_finite()
            && tile_h.is_finite()
            && tile_w > 0.0
            && tile_h > 0.0
            && origin_x.is_finite()
            && origin_y.is_finite())
        {
            return true;
        }
        let start_x = if repeat_x {
            let rem = (origin_x - rect.x0).rem_euclid(tile_w);
            if !rem.is_finite() {
                return true;
            }
            if rem == 0.0 {
                rect.x0
            } else {
                rect.x0 + rem - tile_w
            }
        } else {
            origin_x
        };
        let start_y = if repeat_y {
            let rem = (origin_y - rect.y0).rem_euclid(tile_h);
            if !rem.is_finite() {
                return true;
            }
            if rem == 0.0 {
                rect.y0
            } else {
                rect.y0 + rem - tile_h
            }
        } else {
            origin_y
        };
        let mut emitted = 0_u32;
        let max_rows = if repeat_y { MAX_MASK_TILES } else { 1 };
        let max_cols = if repeat_x { MAX_MASK_TILES } else { 1 };
        'rows: for row in 0..max_rows {
            let y = start_y + f64::from(row) * tile_h;
            if repeat_y && y >= rect.y1 {
                break;
            }
            for col in 0..max_cols {
                if emitted >= MAX_MASK_TILES {
                    break 'rows;
                }
                let x = start_x + f64::from(col) * tile_w;
                if repeat_x && x >= rect.x1 {
                    break;
                }
                let tile_box = BoxRect {
                    x0: x,
                    y0: y,
                    x1: x + tile_w,
                    y1: y + tile_h,
                };
                if tile_box.x1 > rect.x0
                    && tile_box.x0 < rect.x1
                    && tile_box.y1 > rect.y0
                    && tile_box.y0 < rect.y1
                    && let Some(tile_rect) = tile_box.raster()
                {
                    diagnostics.image_items += 1;
                    items.push(DisplayItem {
                        node: slot,
                        kind: DisplayItemKind::Image(crate::display::ImageTile {
                            rect: tile_rect,
                            image: std::sync::Arc::clone(&tinted),
                        }),
                        transform: crate::properties::TransformNodeId::ROOT,
                        clip: None,
                        effect: crate::properties::EffectNodeId::ROOT,
                        scroll: crate::properties::ScrollNodeId::ROOT,
                    });
                    emitted += 1;
                }
            }
        }
        return true;
    }
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: tinted,
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    true
}

const MAX_MASKED_GRAD_DIM: f64 = 1024.0;

/// Paints a CSS gradient background modulated by a `mask-image: url(...)`
/// (honoring `mask-size`, `mask-position`, `mask-repeat`, and `mask-mode`).
///
/// Spec: CSS Masking Module Level 1 §§5, 7.4–7.9.
#[allow(clippy::too_many_arguments)]
pub(in crate::builder) fn emit_masked_gradient_layer(
    grad_box: BoxRect,
    corners: Corners,
    computed: &ComputedStyle,
    resolved: gradient::ResolvedGradient,
    mask_url: &str,
    slot: NodeSlot,
    images: Option<&crate::display::ImagePaintStore>,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) -> bool {
    let Some(store) = images else {
        return false;
    };
    let Some(resolve) = store.resolve_url.as_ref() else {
        return false;
    };
    let Some(key) = resolve(mask_url) else {
        return false;
    };
    let Some(mask) = store.by_url.get(&key) else {
        return false;
    };
    if mask.width == 0 || mask.height == 0 {
        return false;
    }
    let Some(area) = grad_box.raster() else {
        diagnostics.invalid_rects += 1;
        return true;
    };
    let grad_w = grad_box.x1 - grad_box.x0;
    let grad_h = grad_box.y1 - grad_box.y0;
    if !(grad_w.is_finite() && grad_h.is_finite() && grad_w > 0.0 && grad_h > 0.0) {
        return true;
    }
    let scale = (MAX_MASKED_GRAD_DIM / grad_w.max(grad_h)).min(1.0);
    let rw = (grad_w * scale).round().clamp(1.0, MAX_MASKED_GRAD_DIM) as u32;
    let rh = (grad_h * scale).round().clamp(1.0, MAX_MASKED_GRAD_DIM) as u32;
    let sx = f64::from(rw) / grad_w;
    let sy = f64::from(rh) / grad_h;
    let Some(cmd) = local_gradient_command(grad_box, corners, resolved, rw, rh, sx, sy) else {
        return false;
    };
    let Ok(scene) = ae_raster::DisplayScene::new(rw, rh, LinearColor::TRANSPARENT, vec![cmd])
    else {
        return false;
    };
    let Ok(rasterized) = ae_raster::CpuRasterizer::new().rasterize(&scene) else {
        return false;
    };
    let placement = resolve_mask_placement(
        computed,
        grad_box,
        f64::from(mask.width),
        f64::from(mask.height),
    );
    let luminance_mode = matches!(
        computed.get("mask-mode"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("luminance")
    );
    let mut pixels = rasterized.pixels;
    let mask_w = mask.width as usize;
    let mask_h = mask.height as usize;
    for py in 0..rh as usize {
        let by = (py as f64 + 0.5) / sy;
        for px in 0..rw as usize {
            let bx = (px as f64 + 0.5) / sx;
            let factor = sample_mask_factor(
                &mask.pixels,
                mask_w,
                mask_h,
                bx,
                by,
                grad_w,
                grad_h,
                placement,
                luminance_mode,
            );
            let idx = (py * rw as usize + px) * 4;
            if let Some(alpha) = pixels.get_mut(idx + 3) {
                *alpha = (f64::from(*alpha) * factor).clamp(0.0, 255.0).round() as u8;
            }
        }
    }
    let Ok(image) = ae_raster::Image::new(rw, rh, pixels) else {
        return false;
    };
    diagnostics.image_items += 1;
    items.push(DisplayItem {
        node: slot,
        kind: DisplayItemKind::Image(crate::display::ImageTile {
            rect: area,
            image: std::sync::Arc::new(image),
        }),
        transform: crate::properties::TransformNodeId::ROOT,
        clip: None,
        effect: crate::properties::EffectNodeId::ROOT,
        scroll: crate::properties::ScrollNodeId::ROOT,
    });
    true
}

fn local_gradient_command(
    grad_box: BoxRect,
    corners: Corners,
    resolved: gradient::ResolvedGradient,
    rw: u32,
    rh: u32,
    sx: f64,
    sy: f64,
) -> Option<ae_raster::DisplayCommand> {
    let local_box = BoxRect {
        x0: 0.0,
        y0: 0.0,
        x1: f64::from(rw),
        y1: f64::from(rh),
    };
    let scaled_corners = Corners {
        top_left: Radius {
            x: corners.top_left.x * sx,
            y: corners.top_left.y * sy,
        },
        top_right: Radius {
            x: corners.top_right.x * sx,
            y: corners.top_right.y * sy,
        },
        bottom_right: Radius {
            x: corners.bottom_right.x * sx,
            y: corners.bottom_right.y * sy,
        },
        bottom_left: Radius {
            x: corners.bottom_left.x * sx,
            y: corners.bottom_left.y * sy,
        },
    };
    let mut builder = PathBuilder::new();
    if scaled_corners.is_zero() {
        builder.move_to(0.0, 0.0).ok()?;
        builder.line_to(rw as f32, 0.0).ok()?;
        builder.line_to(rw as f32, rh as f32).ok()?;
        builder.line_to(0.0, rh as f32).ok()?;
        builder.close();
    } else {
        rounded_rect_path(&mut builder, local_box, scaled_corners, true).ok()?;
    }
    let path = builder.finish();
    let (raw_kind, stops, repeating, space) = match resolved {
        gradient::ResolvedGradient::TwoStopLinear(linear) => (
            ae_raster::GradientKind::Linear {
                x0: linear.x0,
                y0: linear.y0,
                x1: linear.x1,
                y1: linear.y1,
            },
            vec![
                ae_raster::GradientStop {
                    offset: linear.start_pos,
                    color: linear.start_color,
                },
                ae_raster::GradientStop {
                    offset: linear.end_pos,
                    color: linear.end_color,
                },
            ],
            false,
            match linear.interpolation {
                ae_raster::ColorSpace::Srgb => ae_raster::GradientSpace::Srgb,
                ae_raster::ColorSpace::LinearSrgb | ae_raster::ColorSpace::DisplayP3 => {
                    ae_raster::GradientSpace::LinearSrgb
                }
            },
        ),
        gradient::ResolvedGradient::Multi {
            kind,
            stops,
            repeating,
            space,
        } => (kind, stops, repeating, space),
    };
    let map_x = |x: f32| ((f64::from(x) - grad_box.x0) * sx) as f32;
    let map_y = |y: f32| ((f64::from(y) - grad_box.y0) * sy) as f32;
    let kind = match raw_kind {
        ae_raster::GradientKind::Linear { x0, y0, x1, y1 } => ae_raster::GradientKind::Linear {
            x0: map_x(x0),
            y0: map_y(y0),
            x1: map_x(x1),
            y1: map_y(y1),
        },
        ae_raster::GradientKind::Radial { cx, cy, rx, ry } => ae_raster::GradientKind::Radial {
            cx: map_x(cx),
            cy: map_y(cy),
            rx: (f64::from(rx) * sx) as f32,
            ry: (f64::from(ry) * sy) as f32,
        },
        ae_raster::GradientKind::Conic { cx, cy, angle_rad } => ae_raster::GradientKind::Conic {
            cx: map_x(cx),
            cy: map_y(cy),
            angle_rad,
        },
    };
    Some(ae_raster::DisplayCommand::FillGradient {
        path,
        fill_rule: FillRule::NonZero,
        kind,
        stops,
        repeating,
        space,
        clip: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn sample_mask_factor(
    pixels: &[u8],
    mask_w: usize,
    mask_h: usize,
    bx: f64,
    by: f64,
    grad_w: f64,
    grad_h: f64,
    placement: Option<(f64, f64, f64, f64, bool, bool)>,
    luminance_mode: bool,
) -> f64 {
    let (u, v) = if let Some((tile_w, tile_h, pos_x, pos_y, repeat_x, repeat_y)) = placement {
        if !(tile_w.is_finite() && tile_h.is_finite() && tile_w > 0.0 && tile_h > 0.0) {
            return 0.0;
        }
        let tx = bx - pos_x;
        let ty = by - pos_y;
        let u = if repeat_x {
            tx.rem_euclid(tile_w) / tile_w
        } else if tx < 0.0 || tx >= tile_w {
            return 0.0;
        } else {
            tx / tile_w
        };
        let v = if repeat_y {
            ty.rem_euclid(tile_h) / tile_h
        } else if ty < 0.0 || ty >= tile_h {
            return 0.0;
        } else {
            ty / tile_h
        };
        (u, v)
    } else {
        (bx / grad_w, by / grad_h)
    };
    if !(u.is_finite() && v.is_finite()) {
        return 0.0;
    }
    let mx = (u * mask_w as f64).floor().clamp(0.0, (mask_w - 1) as f64) as usize;
    let my = (v * mask_h as f64).floor().clamp(0.0, (mask_h - 1) as f64) as usize;
    let offset = (my * mask_w + mx) * 4;
    let Some(px) = pixels.get(offset..offset + 4) else {
        return 0.0;
    };
    if luminance_mode {
        let a = f64::from(px[3]) / 255.0;
        let luma =
            (0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]))
                / 255.0;
        (luma * a).clamp(0.0, 1.0)
    } else {
        (f64::from(px[3]) / 255.0).clamp(0.0, 1.0)
    }
}
