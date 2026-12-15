//! CSSOM specified-value canonicalization for `<color>` properties (`el.style.color`,
//! `CSSStyleDeclaration.getPropertyValue`, `CSS.supports`).
//!
//! Spec: W3C CSS Color Module Level 4 §15 & Level 5 §3–§6, CSS Values and Units Level 4 §10.10.

use crate::color::{
    CssColor, HueInterpolationMethod, PredefinedColorSpace, RelativeSpace, Rgba,
    deprecated_system_alias, extract_single_cv, format_cssom_float, has_top_level_comma,
    lookup_named_color, lookup_system_color, normalize_hue, parse_color_from_values,
    parse_color_interpolation_method, serialize_cssom_rgba, slice_starts_with_in_keyword,
    split_space_slash_args,
};
use crate::parser::{ComponentValue, split_top_level_commas, trim_whitespace_slice};
use crate::tokenizer::Token;
use crate::values::{AngleUnit, CalcExpr, CalcType};

/// Returns `true` if `property` is a `<color>` longhand whose specified value uses CSS Color 4/5
/// canonical serialization (`fill` allows `none`/`url(...)`, which fall back cleanly when not `<color>`).
#[must_use]
pub fn is_css_color_property(property: &str) -> bool {
    matches!(
        property,
        "color"
            | "background-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "outline-color"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "column-rule-color"
            | "caret-color"
            | "accent-color"
            | "fill"
            | "stroke"
            | "flood-color"
            | "lighting-color"
            | "stop-color"
    )
}

fn contains_var_or_env(values: &[ComponentValue]) -> bool {
    values.iter().any(|cv| match cv {
        ComponentValue::Function { name, value } => {
            name.eq_ignore_ascii_case("var")
                || name.eq_ignore_ascii_case("env")
                || contains_var_or_env(value)
        }
        ComponentValue::SimpleBlock { value, .. } => contains_var_or_env(value),
        ComponentValue::PreservedToken(_) => false,
    })
}

/// Produces the canonical CSSOM specified-value string for a valid `<color>` token stream,
/// or `None` when `values` contains `var()`/`env()` or is not a valid `<color>`.
#[must_use]
pub fn canonical_specified_color_value(values: &[ComponentValue]) -> Option<String> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() || contains_var_or_env(trimmed) {
        return None;
    }
    let parsed = parse_color_from_values(trimmed).ok()?;
    match trimmed {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => {
            let lower = ident.to_ascii_lowercase();
            if lower == "transparent"
                || lower == "currentcolor"
                || lookup_system_color(&lower).is_some()
                || deprecated_system_alias(&lower).is_some()
                || lookup_named_color(&lower).is_some()
            {
                Some(lower)
            } else {
                None
            }
        }
        [ComponentValue::PreservedToken(Token::Hash { .. })] => {
            Some(serialize_cssom_rgba(parsed.resolve(Rgba::BLACK, false)))
        }
        [ComponentValue::Function { name, value }] => {
            serialize_specified_function(&name.to_ascii_lowercase(), value, &parsed)
        }
        _ => None,
    }
}

fn serialize_specified_function(
    lower_name: &str,
    args: &[ComponentValue],
    parsed: &CssColor,
) -> Option<String> {
    match lower_name {
        "alpha" => serialize_specified_alpha_fn(args),
        "rgb" | "rgba" => serialize_specified_rgb_fn(args, parsed),
        "hsl" | "hsla" => serialize_specified_hsl_fn(args, parsed),
        "hwb" => serialize_specified_hwb_fn(args, parsed),
        "lab" => serialize_specified_perceptual_fn("lab", RelativeSpace::Lab, args),
        "oklab" => serialize_specified_perceptual_fn("oklab", RelativeSpace::Oklab, args),
        "lch" => serialize_specified_perceptual_fn("lch", RelativeSpace::Lch, args),
        "oklch" => serialize_specified_perceptual_fn("oklch", RelativeSpace::Oklch, args),
        "color" => serialize_specified_color_space_fn(args),
        "color-mix" => serialize_specified_color_mix_fn(args),
        "light-dark" => serialize_specified_light_dark_fn(args),
        "contrast-color" => serialize_specified_contrast_color_fn(args),
        _ => None,
    }
}

fn is_from_cv(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("from"))
}

fn cv_has_context_dep(cv: &ComponentValue) -> bool {
    match cv {
        ComponentValue::Function { name, value } => {
            CalcExpr::parse_function(name, value).is_ok_and(|expr| expr.has_context_dependency())
        }
        _ => false,
    }
}

fn format_specified_float(v: f64) -> String {
    format_cssom_float(v)
}

fn serialize_specified_alpha_fn(args: &[ComponentValue]) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    if items.len() != 2 || !is_from_cv(items[0]) {
        return None;
    }
    let origin_str = canonical_specified_color_value(std::slice::from_ref(items[1]))?;
    let alpha_str = serialize_relative_specified_token(alpha_cv?, &["alpha"])?;
    Some(format!("alpha(from {origin_str} / {alpha_str})"))
}

fn serialize_specified_relative(
    fn_name: &str,
    space: RelativeSpace,
    args: &[ComponentValue],
) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    let (origin_cv, space_prefix, chan_slice) = if let RelativeSpace::Color(sp) = space {
        if items.len() != 6 || !is_from_cv(items[0]) {
            return None;
        }
        (items[1], Some(sp.css_name()), &items[3..6])
    } else {
        if items.len() != 5 || !is_from_cv(items[0]) {
            return None;
        }
        (items[1], None, &items[2..5])
    };
    let vars = space.allowed_channel_vars();
    let origin_str = canonical_specified_color_value(std::slice::from_ref(origin_cv))?;
    let c0 = serialize_relative_specified_token(chan_slice[0], vars)?;
    let c1 = serialize_relative_specified_token(chan_slice[1], vars)?;
    let c2 = serialize_relative_specified_token(chan_slice[2], vars)?;
    let mut out = if let Some(sp) = space_prefix {
        format!("{fn_name}(from {origin_str} {sp} {c0} {c1} {c2}")
    } else {
        format!("{fn_name}(from {origin_str} {c0} {c1} {c2}")
    };
    if let Some(acv) = alpha_cv {
        let a_str = serialize_relative_specified_token(acv, vars)?;
        out.push_str(" / ");
        out.push_str(&a_str);
    }
    out.push(')');
    Some(out)
}

fn serialize_relative_specified_token(cv: &ComponentValue, vars: &[&str]) -> Option<String> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.to_ascii_lowercase()),
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Some(format_specified_float(*value))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Some(format!("{}%", format_specified_float(*value)))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => Some(format!(
            "{}{}",
            format_specified_float(*value),
            unit.to_ascii_lowercase()
        )),
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function_with_vars(name, value, vars).ok()?;
            Some(expr.serialize_canonical())
        }
        _ => None,
    }
}

fn extract_legacy_or_modern_args(
    args: &[ComponentValue],
) -> Option<(Vec<&ComponentValue>, Option<&ComponentValue>)> {
    if has_top_level_comma(args) {
        let parts = split_top_level_commas(args);
        if parts.len() != 3 && parts.len() != 4 {
            return None;
        }
        let c0 = extract_single_cv(parts[0]).ok()?;
        let c1 = extract_single_cv(parts[1]).ok()?;
        let c2 = extract_single_cv(parts[2]).ok()?;
        let a = if parts.len() == 4 {
            Some(extract_single_cv(parts[3]).ok()?)
        } else {
            None
        };
        Some((vec![c0, c1, c2], a))
    } else {
        split_space_slash_args(args).ok()
    }
}

fn serialize_specified_rgb_fn(args: &[ComponentValue], parsed: &CssColor) -> Option<String> {
    if matches!(parsed, CssColor::Relative { .. }) {
        return serialize_specified_relative("rgb", RelativeSpace::Rgb, args);
    }
    let (chans, alpha_cv) = extract_legacy_or_modern_args(args)?;
    if chans.len() != 3 {
        return None;
    }
    let any_ctx =
        chans.iter().any(|c| cv_has_context_dep(c)) || alpha_cv.is_some_and(cv_has_context_dep);
    if any_ctx {
        let c0 = format_rgb_unresolved_channel(chans[0])?;
        let c1 = format_rgb_unresolved_channel(chans[1])?;
        let c2 = format_rgb_unresolved_channel(chans[2])?;
        return append_unresolved_alpha(format!("rgb({c0} {c1} {c2}"), alpha_cv);
    }
    Some(
        parsed
            .eval_detailed(Rgba::BLACK, false)
            .serialize_computed(),
    )
}

fn format_rgb_unresolved_channel(cv: &ComponentValue) -> Option<String> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Some("none".to_owned())
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Some(format_specified_float(value.clamp(0.0, 255.0)))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Some(format_specified_float((*value * 2.55).clamp(0.0, 255.0)))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value).ok()?;
            if expr.has_context_dependency() {
                Some(expr.serialize_canonical())
            } else if let Some(n) = expr.resolve_number() {
                let c = if n.is_nan() { 0.0 } else { n.clamp(0.0, 255.0) };
                Some(format_specified_float(c))
            } else if let Some(p) = expr.resolve_percentage() {
                let c = if p.is_nan() {
                    0.0
                } else {
                    (p * 2.55).clamp(0.0, 255.0)
                };
                Some(format_specified_float(c))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn serialize_specified_hsl_fn(args: &[ComponentValue], parsed: &CssColor) -> Option<String> {
    if matches!(parsed, CssColor::Relative { .. }) {
        return serialize_specified_relative("hsl", RelativeSpace::Hsl, args);
    }
    let (chans, alpha_cv) = extract_legacy_or_modern_args(args)?;
    if chans.len() != 3 {
        return None;
    }
    let any_ctx =
        chans.iter().any(|c| cv_has_context_dep(c)) || alpha_cv.is_some_and(cv_has_context_dep);
    if any_ctx {
        let h = format_hue_unresolved_channel(chans[0])?;
        let s = format_pct_or_num_unresolved(chans[1], true)?;
        let l = format_pct_or_num_unresolved(chans[2], false)?;
        return append_unresolved_alpha(format!("hsl({h} {s} {l}"), alpha_cv);
    }
    Some(
        parsed
            .eval_detailed(Rgba::BLACK, false)
            .serialize_computed(),
    )
}

fn serialize_specified_hwb_fn(args: &[ComponentValue], parsed: &CssColor) -> Option<String> {
    if matches!(parsed, CssColor::Relative { .. }) {
        return serialize_specified_relative("hwb", RelativeSpace::Hwb, args);
    }
    let (chans, alpha_cv) = split_space_slash_args(args).ok()?;
    if chans.len() != 3 {
        return None;
    }
    let any_ctx =
        chans.iter().any(|c| cv_has_context_dep(c)) || alpha_cv.is_some_and(cv_has_context_dep);
    if any_ctx {
        let h = format_hue_unresolved_channel(chans[0])?;
        let w = format_pct_or_num_unresolved(chans[1], false)?;
        let b = format_pct_or_num_unresolved(chans[2], false)?;
        return append_unresolved_alpha(format!("hwb({h} {w} {b}"), alpha_cv);
    }
    Some(
        parsed
            .eval_detailed(Rgba::BLACK, false)
            .serialize_computed(),
    )
}

fn format_hue_unresolved_channel(cv: &ComponentValue) -> Option<String> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Some("none".to_owned())
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            Some(format_specified_float(normalize_hue(*value)))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let au = AngleUnit::from_ident(unit)?;
            let deg = crate::values::Angle {
                value: *value,
                unit: au,
            }
            .to_degrees();
            Some(format_specified_float(normalize_hue(deg)))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value).ok()?;
            Some(expr.serialize_canonical())
        }
        _ => None,
    }
}

fn format_pct_or_num_unresolved(cv: &ComponentValue, clamp_non_neg: bool) -> Option<String> {
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Some("none".to_owned())
        }
        ComponentValue::PreservedToken(
            Token::Number { value, .. } | Token::Percentage { value, .. },
        ) => {
            let v = if clamp_non_neg {
                value.max(0.0)
            } else {
                *value
            };
            Some(format_specified_float(v))
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value).ok()?;
            Some(expr.serialize_canonical())
        }
        _ => None,
    }
}

fn append_unresolved_alpha(
    mut prefix: String,
    alpha_cv: Option<&ComponentValue>,
) -> Option<String> {
    if let Some(acv) = alpha_cv {
        match acv {
            ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
                prefix.push_str(" / none");
            }
            ComponentValue::PreservedToken(Token::Number { value, .. }) => {
                let a = value.clamp(0.0, 1.0);
                if (a - 1.0).abs() >= 1e-6 {
                    prefix.push_str(" / ");
                    prefix.push_str(&format_specified_float(a));
                }
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                let a = (*value / 100.0).clamp(0.0, 1.0);
                if (a - 1.0).abs() >= 1e-6 {
                    prefix.push_str(" / ");
                    prefix.push_str(&format_specified_float(a));
                }
            }
            ComponentValue::Function { name, value } => {
                let expr = CalcExpr::parse_function(name, value).ok()?;
                prefix.push_str(" / ");
                prefix.push_str(&expr.serialize_canonical());
            }
            _ => return None,
        }
    }
    prefix.push(')');
    Some(prefix)
}

/// Modern perceptual color functions (`lab`, `oklab`, `lch`, `oklch`):
/// literal tokens fold & clamp, whereas `calc(...)` tokens preserve `calc(...)` wrapper!
fn serialize_specified_perceptual_fn(
    fn_name: &str,
    space: RelativeSpace,
    args: &[ComponentValue],
) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    if items.first().is_some_and(|first| is_from_cv(first)) {
        return serialize_specified_relative(fn_name, space, args);
    }
    if items.len() != 3 {
        return None;
    }
    let c0 = format_modern_specified_channel(space, 0, items[0])?;
    let c1 = format_modern_specified_channel(space, 1, items[1])?;
    let c2 = format_modern_specified_channel(space, 2, items[2])?;
    append_unresolved_alpha(format!("{fn_name}({c0} {c1} {c2}"), alpha_cv)
}

fn serialize_specified_color_space_fn(args: &[ComponentValue]) -> Option<String> {
    let (items, alpha_cv) = split_space_slash_args(args).ok()?;
    if items.first().is_some_and(|first| is_from_cv(first)) {
        if items.len() != 6 {
            return None;
        }
        let ComponentValue::PreservedToken(Token::Ident(sp_name)) = items[2] else {
            return None;
        };
        let sp = PredefinedColorSpace::from_ident(sp_name)?;
        return serialize_specified_relative("color", RelativeSpace::Color(sp), args);
    }
    if items.len() != 4 {
        return None;
    }
    let ComponentValue::PreservedToken(Token::Ident(sp_name)) = items[0] else {
        return None;
    };
    let sp = PredefinedColorSpace::from_ident(sp_name)?;
    let rel = RelativeSpace::Color(sp);
    let c0 = format_modern_specified_channel(rel, 0, items[1])?;
    let c1 = format_modern_specified_channel(rel, 1, items[2])?;
    let c2 = format_modern_specified_channel(rel, 2, items[3])?;
    append_unresolved_alpha(format!("color({} {c0} {c1} {c2}", sp.css_name()), alpha_cv)
}

fn format_modern_specified_channel(
    space: RelativeSpace,
    index: usize,
    cv: &ComponentValue,
) -> Option<String> {
    let is_hue = matches!(
        (space, index),
        (RelativeSpace::Lch | RelativeSpace::Oklch, 2)
    );
    match cv {
        ComponentValue::PreservedToken(Token::Ident(s)) if s.eq_ignore_ascii_case("none") => {
            Some("none".to_owned())
        }
        ComponentValue::Function { name, value } => {
            let expr = CalcExpr::parse_function(name, value).ok()?;
            Some(expr.serialize_canonical())
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) if is_hue => {
            let au = AngleUnit::from_ident(unit)?;
            let deg = crate::values::Angle {
                value: *value,
                unit: au,
            }
            .to_degrees();
            Some(format_specified_float(normalize_hue(deg)))
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            let v = if is_hue {
                normalize_hue(*value)
            } else {
                clamp_modern_literal(space, index, *value)
            };
            Some(format_specified_float(v))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) if !is_hue => {
            let scaled = match (space, index) {
                (RelativeSpace::Lab | RelativeSpace::Lch, 0) => *value,
                (RelativeSpace::Lab, _) => *value * 1.25,
                (RelativeSpace::Lch, 1) => *value * 1.5,
                (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) | (RelativeSpace::Color(_), _) => {
                    *value / 100.0
                }
                (RelativeSpace::Oklab | RelativeSpace::Oklch, _) => *value * 0.004,
                _ => *value,
            };
            Some(format_specified_float(clamp_modern_literal(
                space, index, scaled,
            )))
        }
        _ => None,
    }
}

fn clamp_modern_literal(space: RelativeSpace, index: usize, value: f64) -> f64 {
    match (space, index) {
        (RelativeSpace::Lab | RelativeSpace::Lch, 0) => value.clamp(0.0, 100.0),
        (RelativeSpace::Oklab | RelativeSpace::Oklch, 0) => value.clamp(0.0, 1.0),
        (RelativeSpace::Lch | RelativeSpace::Oklch, 1) => value.max(0.0),
        _ => value,
    }
}

fn serialize_specified_light_dark_fn(args: &[ComponentValue]) -> Option<String> {
    let parts = split_top_level_commas(args);
    if parts.len() != 2 {
        return None;
    }
    let light = canonical_specified_color_value(parts[0])?;
    let dark = canonical_specified_color_value(parts[1])?;
    Some(format!("light-dark({light}, {dark})"))
}

fn serialize_specified_contrast_color_fn(args: &[ComponentValue]) -> Option<String> {
    let single = extract_single_cv(args).ok()?;
    let base = canonical_specified_color_value(std::slice::from_ref(single))?;
    Some(format!("contrast-color({base})"))
}

enum SpecifiedMixPct {
    Omitted,
    Literal(f64),
    Calc(String),
}

fn extract_specified_mix_pct(cv: &ComponentValue) -> Option<SpecifiedMixPct> {
    match cv {
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            Some(SpecifiedMixPct::Literal(*value))
        }
        ComponentValue::Function { name, value } if crate::values::is_math_function_name(name) => {
            let expr = CalcExpr::parse_function(name, value).ok()?;
            (expr.calc_type().ok()? == CalcType::Percentage)
                .then(|| SpecifiedMixPct::Calc(expr.serialize_canonical()))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
fn serialize_specified_color_mix_fn(args: &[ComponentValue]) -> Option<String> {
    let parts = split_top_level_commas(args);
    if parts.is_empty() {
        return None;
    }
    let (method_prefix, color_parts) = if slice_starts_with_in_keyword(parts[0]) {
        let (space, hue_method, _) = parse_color_interpolation_method(parts[0]).ok()?;
        let space_name = match space {
            crate::color::InterpolationColorSpace::Srgb => "srgb",
            crate::color::InterpolationColorSpace::SrgbLinear => "srgb-linear",
            crate::color::InterpolationColorSpace::DisplayP3 => "display-p3",
            crate::color::InterpolationColorSpace::DisplayP3Linear => "display-p3-linear",
            crate::color::InterpolationColorSpace::A98Rgb => "a98-rgb",
            crate::color::InterpolationColorSpace::ProphotoRgb => "prophoto-rgb",
            crate::color::InterpolationColorSpace::Rec2020 => "rec2020",
            crate::color::InterpolationColorSpace::Lab => "lab",
            crate::color::InterpolationColorSpace::Oklab => "oklab",
            crate::color::InterpolationColorSpace::XyzD50 => "xyz-d50",
            crate::color::InterpolationColorSpace::XyzD65 => "xyz-d65",
            crate::color::InterpolationColorSpace::Hsl => "hsl",
            crate::color::InterpolationColorSpace::Hwb => "hwb",
            crate::color::InterpolationColorSpace::Lch => "lch",
            crate::color::InterpolationColorSpace::Oklch => "oklch",
        };
        let hue_suffix = match hue_method {
            HueInterpolationMethod::Shorter => "",
            HueInterpolationMethod::Longer => " longer hue",
            HueInterpolationMethod::Increasing => " increasing hue",
            HueInterpolationMethod::Decreasing => " decreasing hue",
        };
        (Some(format!("in {space_name}{hue_suffix}")), &parts[1..])
    } else {
        (None, parts.as_slice())
    };
    if color_parts.is_empty() {
        return None;
    }

    let mut entries: Vec<(String, SpecifiedMixPct)> = Vec::with_capacity(color_parts.len());
    let mut has_calc_pct = false;
    for part in color_parts {
        let toks: Vec<&ComponentValue> = part
            .iter()
            .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect();
        match toks.as_slice() {
            [only] => {
                let c = canonical_specified_color_value(std::slice::from_ref(*only))?;
                entries.push((c, SpecifiedMixPct::Omitted));
            }
            [first, second] => {
                if let Some(p) = extract_specified_mix_pct(first) {
                    if matches!(p, SpecifiedMixPct::Calc(_)) {
                        has_calc_pct = true;
                    }
                    let c = canonical_specified_color_value(std::slice::from_ref(*second))?;
                    entries.push((c, p));
                } else {
                    let p = extract_specified_mix_pct(second)?;
                    if matches!(p, SpecifiedMixPct::Calc(_)) {
                        has_calc_pct = true;
                    }
                    let c = canonical_specified_color_value(std::slice::from_ref(*first))?;
                    entries.push((c, p));
                }
            }
            _ => return None,
        }
    }

    let formatted_items: Vec<String> = if has_calc_pct {
        entries
            .into_iter()
            .map(|(c, p)| match p {
                SpecifiedMixPct::Omitted => c,
                SpecifiedMixPct::Literal(v) => format!("{c} {}%", format_specified_float(v)),
                SpecifiedMixPct::Calc(s) => format!("{c} {s}"),
            })
            .collect()
    } else {
        let n = entries.len();
        let mut explicit_sum = 0.0_f64;
        let mut missing_count = 0_usize;
        for (_, p) in &entries {
            if let SpecifiedMixPct::Literal(v) = p {
                explicit_sum += *v;
            } else {
                missing_count += 1;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let default_pct = if missing_count > 0 {
            ((100.0 - explicit_sum) / (missing_count as f64)).max(0.0)
        } else {
            0.0
        };
        let resolved: Vec<f64> = entries
            .iter()
            .map(|(_, p)| match p {
                SpecifiedMixPct::Literal(v) => *v,
                _ => default_pct,
            })
            .collect();
        #[allow(clippy::cast_precision_loss)]
        let threshold = 100.0 / (n as f64);
        let first_p = resolved[0];
        let all_equal_and_at_least_even =
            resolved.iter().all(|&v| (v - first_p).abs() < 1e-9) && first_p >= threshold - 1e-9;

        if all_equal_and_at_least_even {
            entries.into_iter().map(|(c, _)| c).collect()
        } else {
            entries
                .into_iter()
                .zip(resolved)
                .map(|((c, _), p)| format!("{c} {}%", format_specified_float(p)))
                .collect()
        }
    };

    if let Some(prefix) = method_prefix {
        Some(format!(
            "color-mix({prefix}, {})",
            formatted_items.join(", ")
        ))
    } else {
        Some(format!("color-mix({})", formatted_items.join(", ")))
    }
}
