use super::EffectPlan;
use super::PropertyDiagnostics;
use super::finite;
use super::style_value_context;
use crate::properties::FilterEffect;
use ae_css::color::Rgba;
use ae_css::filter::{ResolvedFilter, parse_filter_value_list};
use ae_css::values::ValueContext;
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
/// functions plus a count of the entries this box cannot evaluate: `url()`
/// references, which need a document filter registry, and unresolvable values.
fn filter_list(
    prop: Option<&PropertyValue>,
    ctx: &ValueContext,
    current_color: Rgba,
) -> (Vec<FilterEffect>, usize) {
    let functions = match prop {
        None => return (Vec::new(), 0),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
            return (Vec::new(), 0);
        }
        Some(PropertyValue::Tokens(values)) => parse_filter_value_list(values),
        Some(_) => None,
    };
    let Some(functions) = functions else {
        return (Vec::new(), 1);
    };
    let total = functions.len();
    let effects: Vec<_> = functions
        .iter()
        .filter_map(|function| filter_effect(&function.resolve(ctx, current_color)?))
        .collect();
    let unsupported = total - effects.len();
    (effects, unsupported)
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

/// Narrows one used filter function to the raster effect it runs as.
fn filter_effect(filter: &ResolvedFilter) -> Option<FilterEffect> {
    Some(match *filter {
        ResolvedFilter::Url(_) => return None,
        ResolvedFilter::Blur(radius) => FilterEffect::Blur {
            radius: finite(radius)?,
        },
        ResolvedFilter::Brightness(amount) => FilterEffect::Brightness {
            amount: finite(amount)?,
        },
        ResolvedFilter::Contrast(amount) => FilterEffect::Contrast {
            amount: finite(amount)?,
        },
        ResolvedFilter::Grayscale(amount) => FilterEffect::Grayscale {
            amount: finite(amount)?,
        },
        ResolvedFilter::HueRotate(degrees) => FilterEffect::HueRotate {
            degrees: finite(degrees)?,
        },
        ResolvedFilter::Invert(amount) => FilterEffect::Invert {
            amount: finite(amount)?,
        },
        ResolvedFilter::Opacity(amount) => FilterEffect::Opacity {
            amount: finite(amount)?,
        },
        ResolvedFilter::Saturate(amount) => FilterEffect::Saturate {
            amount: finite(amount)?,
        },
        ResolvedFilter::Sepia(amount) => FilterEffect::Sepia {
            amount: finite(amount)?,
        },
        ResolvedFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => FilterEffect::DropShadow {
            dx: finite(dx)?,
            dy: finite(dy)?,
            blur: finite(blur)?,
            color: LinearColor::new(
                srgb_decode(color.r),
                srgb_decode(color.g),
                srgb_decode(color.b),
                color.a.clamp(0.0, 1.0),
            )
            .ok()?,
        },
    })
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
