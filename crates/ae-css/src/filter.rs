//! `<filter-value-list>` parsing and resolution.
//!
//! Spec: Filter Effects Module Level 1 §§5 and 6. The grammar decides which
//! `filter` and `backdrop-filter` declarations survive parsing; the typed list
//! is what box effects and SVG content evaluate.

use std::fmt;

use crate::color::{CssColor, Rgba, parse_color_from_values, serialize_cssom_rgba};
use crate::parser::ComponentValue;
use crate::tokenizer::Token;
use crate::values::{
    AngleUnit, CalcExpr, CalcType, LengthPercentage, LengthUnit, ValueContext,
    is_math_function_name,
};

/// A `<number> | <percentage>` or `<angle>` argument.
///
/// A math function keeps its expression, because it may depend on a font or
/// container size that is only known at computed-value time.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterArgument {
    /// A literal: a plain factor (`50%` is `0.5`) or an angle in degrees.
    Literal(f64),
    /// A type-checked math function.
    Math(CalcExpr),
}

/// One entry of a parsed `<filter-value-list>`.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterFunction {
    /// A `url()` reference to a `<filter>` element.
    Url(String),
    /// `blur()`
    Blur(LengthPercentage),
    /// `brightness()`
    Brightness(FilterArgument),
    /// `contrast()`
    Contrast(FilterArgument),
    /// `grayscale()`
    Grayscale(FilterArgument),
    /// `hue-rotate()`, in degrees
    HueRotate(FilterArgument),
    /// `invert()`
    Invert(FilterArgument),
    /// `opacity()`
    Opacity(FilterArgument),
    /// `saturate()`
    Saturate(FilterArgument),
    /// `sepia()`
    Sepia(FilterArgument),
    /// `drop-shadow()`
    DropShadow {
        /// Horizontal offset.
        dx: LengthPercentage,
        /// Vertical offset.
        dy: LengthPercentage,
        /// Standard deviation of the shadow blur.
        blur: LengthPercentage,
        /// Shadow color; `None` uses `currentColor`.
        color: Option<CssColor>,
    },
}

/// A [`FilterFunction`] with every argument resolved to a used value.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedFilter {
    /// A `url()` reference.
    Url(String),
    /// Standard deviation in CSS px.
    Blur(f64),
    /// Linear multiplier.
    Brightness(f64),
    /// Linear multiplier around mid-gray.
    Contrast(f64),
    /// Amount in `[0, 1]`.
    Grayscale(f64),
    /// Angle in degrees.
    HueRotate(f64),
    /// Amount in `[0, 1]`.
    Invert(f64),
    /// Amount in `[0, 1]`.
    Opacity(f64),
    /// Linear multiplier.
    Saturate(f64),
    /// Amount in `[0, 1]`.
    Sepia(f64),
    /// Offsets and standard deviation in CSS px.
    DropShadow {
        /// Horizontal offset.
        dx: f64,
        /// Vertical offset.
        dy: f64,
        /// Standard deviation of the shadow blur.
        blur: f64,
        /// Used shadow color.
        color: Rgba,
    },
}

/// Parses `none | <filter-value-list>`; `none` is the empty list.
///
/// Returns `None` for anything outside the grammar, so an invalid declaration
/// is dropped and the previous one in the cascade applies.
///
/// Spec: Filter Effects 1 §5.
#[must_use]
pub fn parse_filter_value_list(values: &[ComponentValue]) -> Option<Vec<FilterFunction>> {
    let mut entries = significant(values);
    if let [ComponentValue::PreservedToken(Token::Ident(keyword))] = entries.as_slice() {
        return keyword.eq_ignore_ascii_case("none").then(Vec::new);
    }
    if entries.is_empty() {
        return None;
    }
    entries.drain(..).map(parse_entry).collect()
}

fn significant(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

fn parse_entry(value: &ComponentValue) -> Option<FilterFunction> {
    let (name, args) = match value {
        ComponentValue::PreservedToken(Token::Url(url)) => {
            return Some(FilterFunction::Url(url.clone()));
        }
        ComponentValue::Function { name, value } => (name.to_ascii_lowercase(), significant(value)),
        _ => return None,
    };
    let amount = || parse_amount(&args);
    Some(match name.as_str() {
        "url" => match args.as_slice() {
            [ComponentValue::PreservedToken(Token::String(url))] => {
                FilterFunction::Url(url.clone())
            }
            _ => return None,
        },
        "blur" => FilterFunction::Blur(match args.as_slice() {
            [] => LengthPercentage::Length(0.0, LengthUnit::Px),
            [radius] => parse_length(radius, true)?,
            _ => return None,
        }),
        "brightness" => FilterFunction::Brightness(amount()?),
        "contrast" => FilterFunction::Contrast(amount()?),
        "grayscale" => FilterFunction::Grayscale(amount()?),
        "invert" => FilterFunction::Invert(amount()?),
        "opacity" => FilterFunction::Opacity(amount()?),
        "saturate" => FilterFunction::Saturate(amount()?),
        "sepia" => FilterFunction::Sepia(amount()?),
        "hue-rotate" => FilterFunction::HueRotate(match args.as_slice() {
            [] => FilterArgument::Literal(0.0),
            [angle] => parse_hue(angle)?,
            _ => return None,
        }),
        "drop-shadow" => parse_drop_shadow(&args)?,
        _ => return None,
    })
}

/// `<number> | <percentage>`, omitted meaning `1`. Negative literals are
/// invalid; a math function clamps when it resolves (CSS Values 4 §10.12).
fn parse_amount(args: &[&ComponentValue]) -> Option<FilterArgument> {
    Some(match args {
        [] => FilterArgument::Literal(1.0),
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value >= 0.0 => {
            FilterArgument::Literal(*value)
        }
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] if *value >= 0.0 => {
            FilterArgument::Literal(*value / 100.0)
        }
        [ComponentValue::Function { name, value }] => {
            let expr = parse_math(name, value)?;
            if !matches!(
                expr.calc_type(),
                Ok(CalcType::Number | CalcType::Percentage)
            ) {
                return None;
            }
            FilterArgument::Math(expr)
        }
        _ => return None,
    })
}

/// `<angle> | <zero>`
fn parse_hue(value: &ComponentValue) -> Option<FilterArgument> {
    Some(match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) if *value == 0.0 => {
            FilterArgument::Literal(0.0)
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            FilterArgument::Literal(
                crate::values::Angle {
                    value: *value,
                    unit: AngleUnit::from_ident(unit)?,
                }
                .to_degrees(),
            )
        }
        ComponentValue::Function { name, value } => {
            let expr = parse_math(name, value)?;
            if expr.calc_type() != Ok(CalcType::Angle) {
                return None;
            }
            FilterArgument::Math(expr)
        }
        _ => return None,
    })
}

fn parse_math(name: &str, args: &[ComponentValue]) -> Option<CalcExpr> {
    if !is_math_function_name(name) {
        return None;
    }
    CalcExpr::parse_function(name, args).ok()
}

fn parse_length(value: &ComponentValue, non_negative: bool) -> Option<LengthPercentage> {
    let parsed = LengthPercentage::parse(std::slice::from_ref(value)).ok()?;
    let valid = match &parsed {
        LengthPercentage::Length(length, _) => !non_negative || *length >= 0.0,
        LengthPercentage::Percentage(_) => false,
        LengthPercentage::Calc(expr) => expr.calc_type() == Ok(CalcType::Length),
    };
    valid.then_some(parsed)
}

/// `drop-shadow( [ <color>? && <length>{2,3} ] )`
fn parse_drop_shadow(args: &[&ComponentValue]) -> Option<FilterFunction> {
    let color_of =
        |value: &ComponentValue| parse_color_from_values(std::slice::from_ref(value)).ok();
    let (color, lengths) = match args {
        [first, rest @ ..] if color_of(first).is_some() => (color_of(first), rest),
        [rest @ .., last] if color_of(last).is_some() => (color_of(last), rest),
        _ => (None, args),
    };
    let (dx, dy, blur) = match lengths {
        [dx, dy] => (dx, dy, LengthPercentage::Length(0.0, LengthUnit::Px)),
        [dx, dy, blur] => (dx, dy, parse_length(blur, true)?),
        _ => return None,
    };
    Some(FilterFunction::DropShadow {
        dx: parse_length(dx, false)?,
        dy: parse_length(dy, false)?,
        blur,
        color,
    })
}

impl FilterArgument {
    fn factor(&self, ctx: &ValueContext) -> Option<f64> {
        let value = match self {
            Self::Literal(value) => *value,
            Self::Math(expr) => match expr.calc_type().ok()? {
                CalcType::Percentage => expr.resolve_percentage_with(ctx, &|_| 0.0)? / 100.0,
                _ => expr.resolve_number_with(ctx, &|_| 0.0)?,
            },
        };
        value.is_finite().then(|| value.max(0.0))
    }

    fn unit_factor(&self, ctx: &ValueContext) -> Option<f64> {
        self.factor(ctx).map(|value| value.min(1.0))
    }

    fn degrees(&self, ctx: &ValueContext) -> Option<f64> {
        match self {
            Self::Literal(value) => Some(*value),
            Self::Math(expr) => expr.resolve_angle_deg_with(ctx, &|_| 0.0),
        }
        .filter(|value| value.is_finite())
    }
}

impl FilterFunction {
    /// Resolves lengths, math functions, and `currentColor` to used values.
    ///
    /// Returns `None` when an argument depends on something `ctx` lacks.
    #[must_use]
    pub fn resolve(&self, ctx: &ValueContext, current_color: Rgba) -> Option<ResolvedFilter> {
        let length = |value: &LengthPercentage| value.resolve(ctx).filter(|px| px.is_finite());
        Some(match self {
            Self::Url(url) => ResolvedFilter::Url(url.clone()),
            Self::Blur(radius) => ResolvedFilter::Blur(length(radius)?.max(0.0)),
            Self::Brightness(amount) => ResolvedFilter::Brightness(amount.factor(ctx)?),
            Self::Contrast(amount) => ResolvedFilter::Contrast(amount.factor(ctx)?),
            Self::Grayscale(amount) => ResolvedFilter::Grayscale(amount.unit_factor(ctx)?),
            Self::HueRotate(angle) => ResolvedFilter::HueRotate(angle.degrees(ctx)?),
            Self::Invert(amount) => ResolvedFilter::Invert(amount.unit_factor(ctx)?),
            Self::Opacity(amount) => ResolvedFilter::Opacity(amount.unit_factor(ctx)?),
            Self::Saturate(amount) => ResolvedFilter::Saturate(amount.factor(ctx)?),
            Self::Sepia(amount) => ResolvedFilter::Sepia(amount.unit_factor(ctx)?),
            Self::DropShadow {
                dx,
                dy,
                blur,
                color,
            } => ResolvedFilter::DropShadow {
                dx: length(dx)?,
                dy: length(dy)?,
                blur: length(blur)?.max(0.0),
                color: color
                    .as_ref()
                    .map_or(current_color, |color| color.resolve(current_color, false)),
            },
        })
    }
}

impl fmt::Display for ResolvedFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(url) => {
                let escaped = url.replace('\\', "\\\\").replace('"', "\\\"");
                write!(f, "url(\"{}\")", escaped.replace('\n', "\\a "))
            }
            Self::Blur(px) => write!(f, "blur({px}px)"),
            Self::Brightness(amount) => write!(f, "brightness({amount})"),
            Self::Contrast(amount) => write!(f, "contrast({amount})"),
            Self::Grayscale(amount) => write!(f, "grayscale({amount})"),
            Self::HueRotate(degrees) => write!(f, "hue-rotate({degrees}deg)"),
            Self::Invert(amount) => write!(f, "invert({amount})"),
            Self::Opacity(amount) => write!(f, "opacity({amount})"),
            Self::Saturate(amount) => write!(f, "saturate({amount})"),
            Self::Sepia(amount) => write!(f, "sepia({amount})"),
            Self::DropShadow {
                dx,
                dy,
                blur,
                color,
            } => {
                let color = serialize_cssom_rgba(*color);
                write!(f, "drop-shadow({color} {dx}px {dy}px {blur}px)")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values_str;

    fn parse(text: &str) -> Option<Vec<FilterFunction>> {
        parse_filter_value_list(&parse_component_values_str(text))
    }

    fn resolved(text: &str) -> Option<Vec<ResolvedFilter>> {
        let ctx = ValueContext::default();
        parse(text)?
            .iter()
            .map(|function| function.resolve(&ctx, Rgba::BLACK))
            .collect()
    }

    #[test]
    fn rejects_values_outside_the_grammar() {
        for text in [
            "",
            "auto",
            "none blur(1px)",
            "alpha(opacity=50)",
            "progid:DXImageTransform.Microsoft.gradient()",
            "blur(1)",
            "blur(-1px)",
            "blur(10%)",
            "blur(1px, 1px)",
            "blur(1em,)",
            "brightness(-2)",
            "brightness(0.5 0.5)",
            "grayscale(10px)",
            "hue-rotate(90)",
            "hue-rotate(10deg,)",
            "drop-shadow(1px)",
            "drop-shadow(red)",
            "drop-shadow(red, 1px, 2px)",
            "drop-shadow(1px 2px -3px)",
            "drop-shadow(1px 2px 3px 4px)",
            "url(#a #b)",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn resolves_defaults_math_and_font_relative_lengths() {
        assert_eq!(resolved("none"), Some(Vec::new()));
        assert_eq!(
            resolved("blur() sepia() hue-rotate(0) invert(300%) brightness(calc(-10))"),
            Some(vec![
                ResolvedFilter::Blur(0.0),
                ResolvedFilter::Sepia(1.0),
                ResolvedFilter::HueRotate(0.0),
                ResolvedFilter::Invert(1.0),
                ResolvedFilter::Brightness(0.0),
            ])
        );
        assert_eq!(
            resolved("url('#a') blur(2em) hue-rotate(calc(0.5turn))"),
            Some(vec![
                ResolvedFilter::Url("#a".to_owned()),
                ResolvedFilter::Blur(32.0),
                ResolvedFilter::HueRotate(180.0),
            ])
        );
        assert!(parse("grayscale(calc(101% * sign(2cqw - 10px)))").is_some());
    }

    #[test]
    fn resolved_text_parses_back_to_the_same_filter() {
        let list = resolved("drop-shadow(1px 2px 3px rgb(4, 5, 6)) url(#a\\\"b) blur(1.5px)");
        let text = list
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(list.is_some());
        assert_eq!(resolved(&text), list, "{text}");
    }
}
