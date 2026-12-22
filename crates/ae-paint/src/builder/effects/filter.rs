use super::EffectPlan;
use super::PropertyDiagnostics;
use super::absolute_length;
use super::finite;
use super::scale_factor;
use super::style_value_context;
use super::transform::argument_values;
use crate::properties::FilterEffect;
use ae_css::color::CssColor;
use ae_css::color::Rgba;
use ae_css::color::parse_color_from_values;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::ValueContext;
use ae_css::values::parse_angle;
use ae_raster::BlendMode;
use ae_raster::LayerFilter;
use ae_raster::LinearColor;
use ae_raster::color::srgb_decode;
use ae_style::ComputedStyle;
use ae_style::PropertyValue;

/// Resolves `opacity`, `filter`, and `mix-blend-mode` into one group plan.
///
/// Unsupported filter functions (such as unresolvable `url(#svg-filter)`) and
/// unknown blend modes are counted in `diagnostics` and omitted without
/// suppressing the box or its subtree (R15).
///
/// Spec: CSS Color 3 §3.2 (`opacity`), Compositing and Blending 1 §§5, 9–10,
/// CSS Filter Effects 1 §§6, 8–9.
#[allow(clippy::float_cmp)]
pub(super) fn effect_plan(
    style: &ComputedStyle,
    ctx: &ValueContext,
    diagnostics: &mut PropertyDiagnostics,
) -> EffectPlan {
    let opacity = if let Some(val) = opacity_value(style) {
        val
    } else {
        diagnostics.unsupported_opacities += 1;
        1.0
    };
    let current = style.current_color();
    let (filters, unsupported_filter_count) = filter_list(style.get("filter"), ctx, current);
    diagnostics.unsupported_filters += unsupported_filter_count;
    let (blend_mode, blend_unsupported) = parse_blend_mode(style);
    if blend_unsupported {
        diagnostics.unsupported_blend_modes += 1;
    }
    if opacity == 1.0 && filters.is_empty() && blend_mode == BlendMode::Normal {
        EffectPlan::Identity
    } else {
        EffectPlan::Group {
            opacity,
            filters,
            blend_mode,
        }
    }
}

/// Parses `backdrop-filter` (or `-webkit-backdrop-filter`) into ordered
/// `ae-raster` `LayerFilter` operations.
///
/// Spec: CSS Filter Effects 2 §2.1.
pub(crate) fn parse_backdrop_filters(
    style: &ComputedStyle,
) -> Result<Option<Vec<LayerFilter>>, ()> {
    let Some(prop) = style
        .get("backdrop-filter")
        .or_else(|| style.get("-webkit-backdrop-filter"))
    else {
        return Ok(None);
    };
    if let PropertyValue::Keyword(kw) = prop
        && kw.eq_ignore_ascii_case("none")
    {
        return Ok(None);
    }
    let ctx = style_value_context(style, None);
    let (filters, unsupported) = filter_list(Some(prop), &ctx, style.current_color());
    if unsupported > 0 && filters.is_empty() {
        return Err(());
    }
    if filters.is_empty() {
        return Ok(None);
    }
    Ok(Some(filters.into_iter().map(to_layer_filter).collect()))
}

fn to_layer_filter(filter: FilterEffect) -> LayerFilter {
    match filter {
        FilterEffect::None => LayerFilter::None,
        FilterEffect::Invert { amount } => LayerFilter::Invert { amount },
        FilterEffect::Grayscale { amount } => LayerFilter::Grayscale { amount },
        FilterEffect::Blur { radius } => LayerFilter::Blur { radius },
        FilterEffect::Brightness { amount } => LayerFilter::Brightness { amount },
        FilterEffect::Contrast { amount } => LayerFilter::Contrast { amount },
        FilterEffect::Saturate { amount } => LayerFilter::Saturate { amount },
        FilterEffect::Sepia { amount } => LayerFilter::Sepia { amount },
        FilterEffect::HueRotate { degrees } => LayerFilter::HueRotate { degrees },
        FilterEffect::Opacity { amount } => LayerFilter::Opacity { amount },
        FilterEffect::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => LayerFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        },
    }
}

/// Resolves the computed `opacity` multiplier.
fn opacity_value(style: &ComputedStyle) -> Option<f32> {
    match style.get("opacity") {
        None => Some(1.0),
        Some(PropertyValue::Number(value)) => {
            let opacity = finite(*value)?;
            Some(opacity.clamp(0.0, 1.0))
        }
        Some(PropertyValue::Percentage(value)) => {
            let opacity = finite(*value / 100.0)?;
            Some(opacity.clamp(0.0, 1.0))
        }
        Some(_) => None,
    }
}

/// Resolves a computed `filter` / `backdrop-filter` property into ordered
/// functions plus a count of unrecognized/external entries (e.g. `url(#...)`).
fn filter_list(
    prop: Option<&PropertyValue>,
    ctx: &ValueContext,
    current_color: Rgba,
) -> (Vec<FilterEffect>, usize) {
    match prop {
        None => (Vec::new(), 0),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
            (Vec::new(), 0)
        }
        Some(PropertyValue::Tokens(values)) => {
            let mut out = Vec::new();
            let mut unsupported = 0_usize;
            for value in values {
                match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Url(_)) => {
                        // External SVG filter references require a document filter
                        // registry; count honestly without dropping the subtree.
                        unsupported += 1;
                    }
                    ComponentValue::Function { name, value } => {
                        if name.eq_ignore_ascii_case("url") {
                            unsupported += 1;
                        } else if let Some(effect) =
                            parse_filter_fn(name, value, ctx, current_color)
                        {
                            out.push(effect);
                        } else {
                            unsupported += 1;
                        }
                    }
                    _ => {
                        unsupported += 1;
                    }
                }
            }
            (out, unsupported)
        }
        Some(_) => (Vec::new(), 1),
    }
}

#[cfg(test)]
pub(super) fn filter_value(style: &ComputedStyle) -> Option<FilterEffect> {
    let ctx = style_value_context(style, None);
    let (list, unsupported) = filter_list(style.get("filter"), &ctx, style.current_color());
    if unsupported > 0 {
        return None;
    }
    match list.as_slice() {
        [] => Some(FilterEffect::None),
        [single] => Some(*single),
        _ => None,
    }
}

fn parse_filter_fn(
    name: &str,
    values: &[ComponentValue],
    ctx: &ValueContext,
    current_color: Rgba,
) -> Option<FilterEffect> {
    match name.to_ascii_lowercase().as_str() {
        "blur" => parse_blur(values, ctx),
        "invert" => parse_invert(values),
        "grayscale" => parse_grayscale(values),
        "brightness" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Brightness { amount })
        }
        "contrast" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Contrast { amount })
        }
        "saturate" => {
            parse_multiplier_filter(values, 1.0).map(|amount| FilterEffect::Saturate { amount })
        }
        "sepia" => {
            parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Sepia { amount })
        }
        "opacity" => {
            parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Opacity { amount })
        }
        "hue-rotate" => parse_hue_rotate(values),
        "drop-shadow" => parse_drop_shadow(values, ctx, current_color),
        _ => None,
    }
}

/// Spec: CSS Filter Effects 1 §9 — `drop-shadow(<length>{2,3} && <color>?)`.
///
/// The color may appear before or after the lengths (default `currentColor`).
/// Spread radius (a 4th length) is invalid per spec and rejected here.
fn parse_drop_shadow(
    values: &[ComponentValue],
    ctx: &ValueContext,
    current_color: Rgba,
) -> Option<FilterEffect> {
    let trimmed: Vec<&ComponentValue> = values
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    if trimmed.len() < 2 {
        return None;
    }
    let mut color: Option<Rgba> = None;
    let mut start = 0_usize;
    let mut end = trimmed.len();
    if let Ok(parsed) = parse_color_from_values(&[trimmed[0].clone()]) {
        color = Some(resolve_css_color(parsed, current_color));
        start = 1;
    } else if let Ok(parsed) = parse_color_from_values(&[trimmed[end - 1].clone()]) {
        color = Some(resolve_css_color(parsed, current_color));
        end -= 1;
    }
    let len_slice = &trimmed[start..end];
    if !(2..=3).contains(&len_slice.len()) {
        return None;
    }
    let dx = absolute_length(len_slice[0], ctx)?;
    let dy = absolute_length(len_slice[1], ctx)?;
    let blur = if len_slice.len() == 3 {
        let r = absolute_length(len_slice[2], ctx)?;
        if r < 0.0 {
            return None;
        }
        r
    } else {
        0.0
    };
    let rgba = color.unwrap_or(current_color);
    let linear = LinearColor::new(
        srgb_decode(rgba.r),
        srgb_decode(rgba.g),
        srgb_decode(rgba.b),
        rgba.a.clamp(0.0, 1.0),
    )
    .ok()?;
    Some(FilterEffect::DropShadow {
        dx,
        dy,
        blur,
        color: linear,
    })
}

fn resolve_css_color(parsed: CssColor, current: Rgba) -> Rgba {
    match parsed {
        CssColor::CurrentColor => current,
        other => other.resolve(current, false),
    }
}

fn parse_blur(values: &[ComponentValue], ctx: &ValueContext) -> Option<FilterEffect> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(FilterEffect::Blur { radius: 0.0 });
    }
    let arguments = argument_values(values)?;
    let [radius] = arguments[..] else {
        return None;
    };
    let radius = absolute_length(radius, ctx)?;
    (radius >= 0.0).then_some(FilterEffect::Blur { radius })
}

fn parse_invert(values: &[ComponentValue]) -> Option<FilterEffect> {
    parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Invert { amount })
}

fn parse_grayscale(values: &[ComponentValue]) -> Option<FilterEffect> {
    parse_clamped_unit_filter(values, 1.0).map(|amount| FilterEffect::Grayscale { amount })
}

fn parse_multiplier_filter(values: &[ComponentValue], default: f32) -> Option<f32> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(default);
    }
    let arguments = argument_values(values)?;
    let [amount] = arguments[..] else {
        return None;
    };
    let raw = scale_factor(amount)?;
    (raw >= 0.0).then_some(raw)
}

fn parse_clamped_unit_filter(values: &[ComponentValue], default: f32) -> Option<f32> {
    parse_multiplier_filter(values, default).map(|v| v.min(1.0))
}

fn parse_hue_rotate(values: &[ComponentValue]) -> Option<FilterEffect> {
    if values
        .iter()
        .all(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
    {
        return Some(FilterEffect::HueRotate { degrees: 0.0 });
    }
    let arguments = argument_values(values)?;
    let [angle] = arguments[..] else {
        return None;
    };
    if let ComponentValue::PreservedToken(Token::Number { value, .. }) = angle
        && *value == 0.0
    {
        return Some(FilterEffect::HueRotate { degrees: 0.0 });
    }
    let parsed = parse_angle(std::slice::from_ref(angle)).ok()?;
    let degrees = finite(parsed.to_degrees())?;
    Some(FilterEffect::HueRotate { degrees })
}

/// Parses CSS `mix-blend-mode` (Compositing and Blending Level 1 §10).
///
/// Returns `(mode, unsupported)`. Unrecognized values report `true` and fall
/// back to [`BlendMode::Normal`] without dropping the subtree.
pub(super) fn parse_blend_mode(style: &ComputedStyle) -> (BlendMode, bool) {
    match style.get("mix-blend-mode") {
        None => (BlendMode::Normal, false),
        Some(PropertyValue::Keyword(keyword)) => match BlendMode::from_css(keyword) {
            Some(mode) => (mode, false),
            None => (BlendMode::Normal, true),
        },
        Some(_) => (BlendMode::Normal, true),
    }
}
