use super::EffectPlan;
use super::PropertyDiagnostics;
use super::absolute_length;
use super::finite;
use super::scale_factor;
use super::style_value_context;
use super::transform::argument_values;
use crate::properties::FilterEffect;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::ValueContext;
use ae_css::values::parse_angle;
use ae_raster::LayerFilter;
use ae_style::ComputedStyle;
use ae_style::PropertyValue;
/// Resolves `opacity` and `filter` into one group plan.
///
/// Spec: CSS Color 3 §3.2 (`opacity`, clamped to `[0, 1]`), Compositing and Blending 1 §5
/// (element opacity applies to the group), CSS Filter Effects 1 §6 (`invert()`) and §8
/// (`blur()`).
#[allow(clippy::float_cmp)]
pub(super) fn effect_plan(
    style: &ComputedStyle,
    ctx: &ValueContext,
    diagnostics: &mut PropertyDiagnostics,
) -> EffectPlan {
    let Some(opacity) = opacity_value(style) else {
        diagnostics.unsupported_opacities += 1;
        return EffectPlan::Unsupported;
    };
    let Some(filters) = filter_list(style.get("filter"), ctx) else {
        diagnostics.unsupported_filters += 1;
        return EffectPlan::Unsupported;
    };
    if opacity == 1.0 && filters.is_empty() {
        EffectPlan::Identity
    } else {
        EffectPlan::Group { opacity, filters }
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
    let Some(filters) = filter_list(Some(prop), &ctx) else {
        return Err(());
    };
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

/// Resolves a computed `filter` / `backdrop-filter` property into ordered functions.
fn filter_list(prop: Option<&PropertyValue>, ctx: &ValueContext) -> Option<Vec<FilterEffect>> {
    match prop {
        None => Some(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
            Some(Vec::new())
        }
        Some(PropertyValue::Tokens(values)) => {
            let mut out = Vec::new();
            for value in values {
                match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::Function { name, value } => {
                        out.push(parse_filter_fn(name, value, ctx)?);
                    }
                    _ => return None,
                }
            }
            if out.is_empty() { None } else { Some(out) }
        }
        Some(_) => None,
    }
}

#[cfg(test)]
pub(super) fn filter_value(style: &ComputedStyle) -> Option<FilterEffect> {
    let ctx = style_value_context(style, None);
    let list = filter_list(style.get("filter"), &ctx)?;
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
        _ => None,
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

/// Whether a non-`normal` `mix-blend-mode` is present.
///
/// The effect tree has no blend slot. `ae-style` does not register the property yet, so a
/// declaration is currently dropped by the cascade and never reaches paint; this gate keeps the
/// builder honest for the day the registry accepts it.
pub(super) fn blend_mode_unsupported(style: &ComputedStyle) -> bool {
    match style.get("mix-blend-mode") {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("normal"),
        Some(_) => true,
    }
}
