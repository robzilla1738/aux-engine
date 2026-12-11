//! CSS Color Level 5 `color-mix()` interpolation: two-color parsing, percentage
//! normalization, premultiplied-alpha interpolation, and sRGB resolution.
//!
//! Spec: W3C CSS Color Module Level 5 §3 (`color-mix()`), §3.1 (colorspace for
//! mixing), §3.2 (percentage normalization), §3.3 (calculating the result), §3.5
//! (effect of non-unity alpha), and W3C CSS Color Module Level 4 §12 (color
//! interpolation) / §12.4 (hue interpolation).
//!
//! Scope: the two-color form of `color-mix()` is supported. Variadic color lists
//! (`color-mix(in srgb, red, green, blue)`) are not parsed here. Interpolation
//! spaces other than `srgb`, `srgb-linear`, `oklab`, and `oklch` parse
//! successfully but cannot be evaluated; [`ColorMix::interpolate`] and
//! [`ColorMix::resolve`] then return [`ColorMixError::UnsupportedColorSpace`].

use std::fmt;

use crate::color::{
    ColorParseError, CssColor, HueInterpolationMethod, InterpolationColorSpace, Oklab, Oklch, Rgba,
    interpolate_hue, linear_srgb_to_xyz_d65, linear_to_srgb, oklab_to_xyz_d65,
    parse_color_from_values, srgb_to_linear, xyz_d65_to_linear_srgb, xyz_d65_to_oklab,
};
use crate::parser::{
    ComponentValue, parse_component_values_str, split_top_level_commas, trim_whitespace_slice,
};
use crate::tokenizer::Token;
use crate::values::CalcExpr;

/// Interpolated alpha at or below this value is treated as fully transparent, so
/// premultiplied components are divided by zero no longer apply.
const TRANSPARENT_EPSILON: f64 = 1e-9;

/// A `color-mix()` percentage pair after defaulting and normalization.
///
/// The stored percentages are the *resolved* percentages before they are scaled
/// to sum to 100%; the scaled weights are exposed by [`Self::first`] and
/// [`Self::second`], and the scaling factor survives as
/// [`Self::alpha_multiplier`].
///
/// Spec: W3C CSS Color Module Level 5 §3.2 and §3.3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixPercentages {
    /// Percentage assigned to the first color (`0.0..=100.0`).
    pub first_percent: f64,
    /// Percentage assigned to the second color (`0.0..=100.0`).
    pub second_percent: f64,
}

impl MixPercentages {
    /// Resolves optional `color-mix()` percentages into concrete weights.
    ///
    /// Missing percentages default to an even split, or to the complement of the
    /// other percentage; both percentages are then scaled to sum to 100% when
    /// they do not already. A zero sum is legal and yields a fully transparent
    /// result whose components are mixed 50/50.
    ///
    /// Spec: W3C CSS Color Module Level 5 §3.2 (percentage normalization) and
    /// §3.3 (the `alpha mult` step).
    ///
    /// # Errors
    /// Returns [`ColorMixError::InvalidPercentage`] when a percentage is outside
    /// `0%..=100%` or is not a finite number.
    pub fn new(first: Option<f64>, second: Option<f64>) -> Result<Self, ColorMixError> {
        for percentage in [first, second].into_iter().flatten() {
            if !percentage.is_finite() || !(0.0..=100.0).contains(&percentage) {
                return Err(ColorMixError::InvalidPercentage);
            }
        }
        let (first_percent, second_percent) = match (first, second) {
            (None, None) => (50.0, 50.0),
            (Some(percentage), None) => (percentage, 100.0 - percentage),
            (None, Some(percentage)) => (100.0 - percentage, percentage),
            (Some(first), Some(second)) => (first, second),
        };
        Ok(Self {
            first_percent,
            second_percent,
        })
    }

    /// Weight of the first color after percentages are normalized (`0.0..=1.0`).
    #[must_use]
    pub fn first(self) -> f64 {
        let sum = self.first_percent + self.second_percent;
        if sum <= 0.0 {
            0.5
        } else {
            self.first_percent / sum
        }
    }

    /// Weight of the second color after percentages are normalized (`0.0..=1.0`).
    #[must_use]
    pub fn second(self) -> f64 {
        let sum = self.first_percent + self.second_percent;
        if sum <= 0.0 {
            0.5
        } else {
            self.second_percent / sum
        }
    }

    /// Factor applied to the mixed alpha when the percentages sum below 100%.
    ///
    /// Spec: W3C CSS Color Module Level 5 §3.3 (`alpha mult`).
    #[must_use]
    pub fn alpha_multiplier(self) -> f64 {
        ((self.first_percent + self.second_percent) / 100.0).min(1.0)
    }
}

/// A parsed two-color `color-mix()` value.
///
/// Spec: W3C CSS Color Module Level 5 §3.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorMix {
    /// Color space used for interpolation.
    pub space: InterpolationColorSpace,
    /// Hue interpolation method; only meaningful for polar spaces.
    pub hue_method: HueInterpolationMethod,
    /// First color, in source order.
    pub first: CssColor,
    /// Second color, in source order.
    pub second: CssColor,
    /// Normalized mix percentages.
    pub percentages: MixPercentages,
}

impl ColorMix {
    /// Interpolates both colors in this mix's interpolation space.
    ///
    /// Components are interpolated with premultiplied alpha, except for hue in
    /// polar spaces, which is interpolated over the normalized second weight.
    ///
    /// Spec: W3C CSS Color Module Level 5 §3.3, §3.5, and CSS Color Level 4 §12.
    ///
    /// # Errors
    /// Returns [`ColorMixError::UnsupportedColorSpace`] when this subset cannot
    /// interpolate in [`Self::space`].
    pub fn interpolate(
        &self,
        current_color: Rgba,
        is_dark: bool,
    ) -> Result<MixedColor, ColorMixError> {
        let (xyz1, first_alpha) = self.first.to_xyz_d65(current_color, is_dark);
        let (xyz2, second_alpha) = self.second.to_xyz_d65(current_color, is_dark);
        let first_weight = self.percentages.first();
        let second_weight = self.percentages.second();
        let mix_alpha = first_weight.mul_add(first_alpha, second_weight * second_alpha);
        let mix = |value1: f64, value2: f64| {
            if mix_alpha <= TRANSPARENT_EPSILON {
                value1.mul_add(first_weight, value2 * second_weight)
            } else {
                (value1 * first_alpha).mul_add(first_weight, value2 * second_alpha * second_weight)
                    / mix_alpha
            }
        };
        let components = match self.space {
            InterpolationColorSpace::Srgb => {
                let first = srgb_components(xyz1);
                let second = srgb_components(xyz2);
                [
                    mix(first[0], second[0]),
                    mix(first[1], second[1]),
                    mix(first[2], second[2]),
                ]
            }
            InterpolationColorSpace::SrgbLinear => {
                let first = xyz_d65_to_linear_srgb(xyz1);
                let second = xyz_d65_to_linear_srgb(xyz2);
                [
                    mix(first[0], second[0]),
                    mix(first[1], second[1]),
                    mix(first[2], second[2]),
                ]
            }
            InterpolationColorSpace::Oklab => {
                let first = xyz_d65_to_oklab(xyz1);
                let second = xyz_d65_to_oklab(xyz2);
                [
                    mix(first[0], second[0]),
                    mix(first[1], second[1]),
                    mix(first[2], second[2]),
                ]
            }
            InterpolationColorSpace::Oklch => {
                let (first_l, first_c, first_h) = oklch_components(xyz1);
                let (second_l, second_c, second_h) = oklch_components(xyz2);
                [
                    mix(first_l, second_l),
                    mix(first_c, second_c),
                    interpolate_hue(first_h, second_h, second_weight, self.hue_method),
                ]
            }
            space => return Err(ColorMixError::UnsupportedColorSpace(space)),
        };
        Ok(MixedColor {
            space: self.space,
            components,
            alpha: (mix_alpha * self.percentages.alpha_multiplier()).clamp(0.0, 1.0),
        })
    }

    /// Resolves this mix to an sRGB [`Rgba`], gamut mapping when necessary.
    ///
    /// Spec: W3C CSS Color Module Level 5 §10.1 and CSS Color Level 4 §13.
    ///
    /// # Errors
    /// Returns [`ColorMixError::UnsupportedColorSpace`] when this subset cannot
    /// interpolate in [`Self::space`].
    pub fn resolve(&self, current_color: Rgba, is_dark: bool) -> Result<Rgba, ColorMixError> {
        self.interpolate(current_color, is_dark)?.to_srgb()
    }

    /// Converts this mix to [`CssColor::ColorMix`], the crate's canonical color
    /// model, preserving the resolved percentages (and therefore the alpha
    /// multiplier).
    #[must_use]
    pub fn to_css_color(&self) -> CssColor {
        CssColor::ColorMix {
            space: self.space,
            hue_method: self.hue_method,
            c1: Box::new(self.first.clone()),
            p1: Some(self.percentages.first_percent),
            c2: Box::new(self.second.clone()),
            p2: Some(self.percentages.second_percent),
        }
    }
}

/// The result of evaluating a `color-mix()` in its interpolation space.
///
/// Spec: W3C CSS Color Module Level 5 §3.3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixedColor {
    /// Interpolation space that `components` are expressed in.
    pub space: InterpolationColorSpace,
    /// Three components in `space`; the third component of a polar space is a
    /// hue in degrees (`0.0..360.0`).
    pub components: [f64; 3],
    /// Alpha after the §3.3 `alpha mult` step (`0.0..=1.0`).
    pub alpha: f64,
}

impl MixedColor {
    /// Converts the mixed components to an sRGB [`Rgba`], gamut mapping when the
    /// result falls outside the sRGB gamut.
    ///
    /// Spec: W3C CSS Color Module Level 4 §10 and §13.2.
    ///
    /// # Errors
    /// Returns [`ColorMixError::UnsupportedColorSpace`] when [`Self::space`] is
    /// not part of this module's interpolation subset.
    pub fn to_srgb(self) -> Result<Rgba, ColorMixError> {
        let alpha = f64_to_f32(self.alpha.clamp(0.0, 1.0));
        let direct = match self.space {
            InterpolationColorSpace::Srgb => Rgba::new(
                f64_to_f32(self.components[0]),
                f64_to_f32(self.components[1]),
                f64_to_f32(self.components[2]),
                alpha,
            ),
            InterpolationColorSpace::SrgbLinear => Rgba::new(
                f64_to_f32(linear_to_srgb(self.components[0])),
                f64_to_f32(linear_to_srgb(self.components[1])),
                f64_to_f32(linear_to_srgb(self.components[2])),
                alpha,
            ),
            _ => {
                return Ok(xyz_to_srgb(
                    components_to_xyz(self.space, self.components)?,
                    self.alpha,
                ));
            }
        };
        if in_srgb_gamut(direct) {
            return Ok(direct.clamp());
        }
        Ok(xyz_to_srgb(
            components_to_xyz(self.space, self.components)?,
            self.alpha,
        ))
    }
}

/// Errors produced when parsing or evaluating a `color-mix()` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorMixError {
    /// The input is not a `color-mix()` function.
    NotColorMix,
    /// The mix does not have exactly two color arguments.
    InvalidArgumentCount,
    /// The interpolation method is not `in <space> [<hue-method> hue]`.
    InvalidInterpolationMethod,
    /// The interpolation color space is unknown.
    UnknownColorSpace(String),
    /// A hue interpolation method was given for a rectangular color space.
    HueMethodRequiresPolarSpace,
    /// A mix argument is not `<color> || <percentage>?`.
    InvalidMixArgument,
    /// A percentage is outside `0%..=100%`.
    InvalidPercentage,
    /// A mix argument is not a valid CSS color.
    InvalidColor(ColorParseError),
    /// The requested interpolation space is outside this module's subset.
    UnsupportedColorSpace(InterpolationColorSpace),
}

impl fmt::Display for ColorMixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotColorMix => f.write_str("expected a color-mix() function"),
            Self::InvalidArgumentCount => {
                f.write_str("color-mix() requires exactly two color arguments")
            }
            Self::InvalidInterpolationMethod => {
                f.write_str("invalid color-mix() interpolation method")
            }
            Self::UnknownColorSpace(name) => {
                write!(f, "unknown color-mix() interpolation color space `{name}`")
            }
            Self::HueMethodRequiresPolarSpace => {
                f.write_str("color-mix() hue interpolation method requires a polar color space")
            }
            Self::InvalidMixArgument => {
                f.write_str("color-mix() argument is not `<color> <percentage>?`")
            }
            Self::InvalidPercentage => {
                f.write_str("color-mix() percentage must be within 0% and 100%")
            }
            Self::InvalidColor(error) => write!(f, "invalid color-mix() color: {error}"),
            Self::UnsupportedColorSpace(space) => {
                write!(
                    f,
                    "color-mix() interpolation in `{}` is not implemented",
                    space_ident(*space)
                )
            }
        }
    }
}

impl From<ColorParseError> for ColorMixError {
    fn from(error: ColorParseError) -> Self {
        Self::InvalidColor(error)
    }
}

impl std::error::Error for ColorMixError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidColor(error) => Some(error),
            _ => None,
        }
    }
}

/// Parses a `color-mix()` function from a string.
///
/// Spec: W3C CSS Color Module Level 5 §3.
///
/// # Errors
/// Returns [`ColorMixError`] when `input` is not a valid two-color
/// `color-mix()`.
pub fn parse_color_mix(input: &str) -> Result<ColorMix, ColorMixError> {
    parse_color_mix_from_values(&parse_component_values_str(input))
}

/// Parses a `color-mix()` function from a component-value list.
///
/// Spec: W3C CSS Color Module Level 5 §3.
///
/// # Errors
/// Returns [`ColorMixError`] when the component values are not a valid
/// two-color `color-mix()`.
pub fn parse_color_mix_from_values(values: &[ComponentValue]) -> Result<ColorMix, ColorMixError> {
    let trimmed = trim_whitespace_slice(values);
    let [single] = trimmed else {
        return Err(ColorMixError::NotColorMix);
    };
    let ComponentValue::Function { name, value } = single else {
        return Err(ColorMixError::NotColorMix);
    };
    if !name.eq_ignore_ascii_case("color-mix") {
        return Err(ColorMixError::NotColorMix);
    }
    parse_color_mix_args(value)
}

/// Parses the arguments of a `color-mix()` function (the component values
/// between the parentheses).
///
/// Spec: W3C CSS Color Module Level 5 §3.
///
/// # Errors
/// Returns [`ColorMixError`] when the arguments are not a valid two-color
/// `color-mix()`.
pub fn parse_color_mix_args(args: &[ComponentValue]) -> Result<ColorMix, ColorMixError> {
    let parts = split_top_level_commas(args);
    let (space, hue_method, color_parts) = match parts.as_slice() {
        // §3.1: the interpolation method is optional and defaults to Oklab.
        [first, rest @ ..] if starts_with_in_keyword(first) => {
            let (space, hue_method) = parse_interpolation_method(first)?;
            (space, hue_method, rest)
        }
        _ => (
            InterpolationColorSpace::Oklab,
            HueInterpolationMethod::Shorter,
            parts.as_slice(),
        ),
    };
    let [first, second] = color_parts else {
        return Err(ColorMixError::InvalidArgumentCount);
    };
    let (first_color, first_percentage) = parse_mix_argument(first)?;
    let (second_color, second_percentage) = parse_mix_argument(second)?;
    let percentages = MixPercentages::new(first_percentage, second_percentage)?;
    Ok(ColorMix {
        space,
        hue_method,
        first: first_color,
        second: second_color,
        percentages,
    })
}

/// Returns `true` when `slice` starts with the `in` keyword.
fn starts_with_in_keyword(slice: &[ComponentValue]) -> bool {
    matches!(
        trim_whitespace_slice(slice).first(),
        Some(ComponentValue::PreservedToken(Token::Ident(ident)))
            if ident.eq_ignore_ascii_case("in")
    )
}

/// Spec: W3C CSS Color Module Level 5 §3 (grammar) and CSS Color Level 4 §12.4.
fn parse_interpolation_method(
    slice: &[ComponentValue],
) -> Result<(InterpolationColorSpace, HueInterpolationMethod), ColorMixError> {
    let idents: Vec<&str> = slice
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .map(|value| match value {
            ComponentValue::PreservedToken(Token::Ident(ident)) => Ok(ident.as_str()),
            _ => Err(ColorMixError::InvalidInterpolationMethod),
        })
        .collect::<Result<_, _>>()?;
    let [in_keyword, space_name, rest @ ..] = idents.as_slice() else {
        return Err(ColorMixError::InvalidInterpolationMethod);
    };
    if !in_keyword.eq_ignore_ascii_case("in") {
        return Err(ColorMixError::InvalidInterpolationMethod);
    }
    let space = InterpolationColorSpace::from_ident(space_name)
        .ok_or_else(|| ColorMixError::UnknownColorSpace((*space_name).to_owned()))?;
    let hue_method = match rest {
        [] => HueInterpolationMethod::Shorter,
        [method, hue_keyword] => {
            if !space.is_polar() {
                return Err(ColorMixError::HueMethodRequiresPolarSpace);
            }
            if !hue_keyword.eq_ignore_ascii_case("hue") {
                return Err(ColorMixError::InvalidInterpolationMethod);
            }
            parse_hue_method(method)?
        }
        _ => return Err(ColorMixError::InvalidInterpolationMethod),
    };
    Ok((space, hue_method))
}

/// Spec: W3C CSS Color Module Level 4 §12.4 (hue interpolation methods).
fn parse_hue_method(ident: &str) -> Result<HueInterpolationMethod, ColorMixError> {
    match ident.to_ascii_lowercase().as_str() {
        "shorter" => Ok(HueInterpolationMethod::Shorter),
        "longer" => Ok(HueInterpolationMethod::Longer),
        "increasing" => Ok(HueInterpolationMethod::Increasing),
        "decreasing" => Ok(HueInterpolationMethod::Decreasing),
        _ => Err(ColorMixError::InvalidInterpolationMethod),
    }
}

/// Splits `<color> && <percentage>?` into its color and optional percentage.
///
/// Spec: W3C CSS Color Module Level 5 §3 (`color-mix()` grammar).
fn parse_mix_argument(slice: &[ComponentValue]) -> Result<(CssColor, Option<f64>), ColorMixError> {
    let items: Vec<&ComponentValue> = slice
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match items.as_slice() {
        [only] => {
            if mix_percentage(only).is_some() {
                // A percentage without a color is not a mix argument.
                return Err(ColorMixError::InvalidMixArgument);
            }
            Ok((parse_color_item(only)?, None))
        }
        [first, second] => match (mix_percentage(first), mix_percentage(second)) {
            (Some(percentage), None) => Ok((parse_color_item(second)?, Some(percentage))),
            (None, Some(percentage)) => Ok((parse_color_item(first)?, Some(percentage))),
            _ => Err(ColorMixError::InvalidMixArgument),
        },
        _ => Err(ColorMixError::InvalidMixArgument),
    }
}

fn parse_color_item(value: &ComponentValue) -> Result<CssColor, ColorMixError> {
    parse_color_from_values(std::slice::from_ref(value)).map_err(ColorMixError::InvalidColor)
}

/// Returns the percentage carried by `value`, if any.
fn mix_percentage(value: &ComponentValue) -> Option<f64> {
    match value {
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => Some(*value),
        ComponentValue::Function { name, value } => CalcExpr::parse_function(name, value)
            .ok()?
            .resolve_percentage(),
        _ => None,
    }
}

/// Converts XYZ-D65 to gamma-encoded sRGB components.
fn srgb_components(xyz: [f64; 3]) -> [f64; 3] {
    let linear = xyz_d65_to_linear_srgb(xyz);
    [
        linear_to_srgb(linear[0]),
        linear_to_srgb(linear[1]),
        linear_to_srgb(linear[2]),
    ]
}

/// Converts XYZ-D65 to Oklch components, with a powerless hue as `None`.
fn oklch_components(xyz: [f64; 3]) -> (f64, f64, Option<f64>) {
    let [l, a, b] = xyz_d65_to_oklab(xyz);
    let lch = Oklab {
        l,
        a,
        b,
        alpha: 1.0,
    }
    .to_oklch();
    (lch.l, lch.c, lch.h)
}

/// Converts interpolation-space components back to XYZ-D65.
fn components_to_xyz(
    space: InterpolationColorSpace,
    components: [f64; 3],
) -> Result<[f64; 3], ColorMixError> {
    match space {
        InterpolationColorSpace::Srgb => Ok(linear_srgb_to_xyz_d65([
            srgb_to_linear(components[0]),
            srgb_to_linear(components[1]),
            srgb_to_linear(components[2]),
        ])),
        InterpolationColorSpace::SrgbLinear => Ok(linear_srgb_to_xyz_d65(components)),
        InterpolationColorSpace::Oklab => Ok(oklab_to_xyz_d65(components)),
        InterpolationColorSpace::Oklch => {
            let lab = Oklch {
                l: components[0],
                c: components[1],
                h: Some(components[2]),
                alpha: 1.0,
            }
            .to_oklab();
            Ok(oklab_to_xyz_d65([lab.l, lab.a, lab.b]))
        }
        space => Err(ColorMixError::UnsupportedColorSpace(space)),
    }
}

/// Spec: W3C CSS Color Module Level 4 §13.2 (gamut mapping to sRGB).
fn xyz_to_srgb(xyz: [f64; 3], alpha: f64) -> Rgba {
    let linear = xyz_d65_to_linear_srgb(xyz);
    let raw = Rgba::new(
        f64_to_f32(linear_to_srgb(linear[0])),
        f64_to_f32(linear_to_srgb(linear[1])),
        f64_to_f32(linear_to_srgb(linear[2])),
        f64_to_f32(alpha.clamp(0.0, 1.0)),
    );
    if in_srgb_gamut(raw) {
        raw.clamp()
    } else {
        let [l, a, b] = xyz_d65_to_oklab(xyz);
        Oklab { l, a, b, alpha }.to_srgb_gamut_mapped()
    }
}

fn in_srgb_gamut(color: Rgba) -> bool {
    const EPSILON: f32 = 1e-5;
    (-EPSILON..=1.0 + EPSILON).contains(&color.r)
        && (-EPSILON..=1.0 + EPSILON).contains(&color.g)
        && (-EPSILON..=1.0 + EPSILON).contains(&color.b)
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_f32(value: f64) -> f32 {
    value as f32
}

/// Returns the CSS identifier for an interpolation color space.
const fn space_ident(space: InterpolationColorSpace) -> &'static str {
    match space {
        InterpolationColorSpace::Srgb => "srgb",
        InterpolationColorSpace::SrgbLinear => "srgb-linear",
        InterpolationColorSpace::DisplayP3 => "display-p3",
        InterpolationColorSpace::DisplayP3Linear => "display-p3-linear",
        InterpolationColorSpace::A98Rgb => "a98-rgb",
        InterpolationColorSpace::ProphotoRgb => "prophoto-rgb",
        InterpolationColorSpace::Rec2020 => "rec2020",
        InterpolationColorSpace::Lab => "lab",
        InterpolationColorSpace::Oklab => "oklab",
        InterpolationColorSpace::XyzD50 => "xyz-d50",
        InterpolationColorSpace::XyzD65 => "xyz-d65",
        InterpolationColorSpace::Hsl => "hsl",
        InterpolationColorSpace::Hwb => "hwb",
        InterpolationColorSpace::Lch => "lch",
        InterpolationColorSpace::Oklch => "oklch",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<ColorMix, ColorMixError> {
        parse_color_mix(input)
    }

    fn assert_components(actual: [f64; 3], expected: [f64; 3], tolerance: f64) {
        for (index, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
            assert!(
                (actual - expected).abs() <= tolerance,
                "component {index}: {actual} != {expected}"
            );
        }
    }

    fn assert_hue(actual: f64, expected: f64, tolerance: f64) {
        let difference = (actual - expected).abs();
        assert!(
            difference <= tolerance || (difference - 360.0).abs() <= tolerance,
            "hue {actual} != {expected}"
        );
    }

    #[test]
    fn mix_percentages_default_complement_and_scale() -> Result<(), ColorMixError> {
        let even = MixPercentages::new(None, None)?;
        assert_eq!((even.first_percent, even.second_percent), (50.0, 50.0));
        assert!((even.first() - 0.5).abs() < f64::EPSILON);
        assert!((even.second() - 0.5).abs() < f64::EPSILON);
        assert!((even.alpha_multiplier() - 1.0).abs() < f64::EPSILON);

        let complement = MixPercentages::new(Some(25.0), None)?;
        assert_eq!(
            (complement.first_percent, complement.second_percent),
            (25.0, 75.0)
        );
        assert!((complement.first() - 0.25).abs() < f64::EPSILON);
        assert!((complement.second() - 0.75).abs() < f64::EPSILON);

        let reversed = MixPercentages::new(None, Some(25.0))?;
        assert_eq!(
            (reversed.first_percent, reversed.second_percent),
            (75.0, 25.0)
        );

        // Sum below 100%: weights are scaled to 100% and the alpha shrinks by
        // the original sum (CSS Color 5 §3.2–§3.3).
        let below = MixPercentages::new(Some(20.0), Some(20.0))?;
        assert!((below.first() - 0.5).abs() < f64::EPSILON);
        assert!((below.second() - 0.5).abs() < f64::EPSILON);
        assert!((below.alpha_multiplier() - 0.4).abs() < f64::EPSILON);

        // Sum above 100%: weights are scaled to 100% with no alpha change.
        let above = MixPercentages::new(Some(80.0), Some(80.0))?;
        assert!((above.first() - 0.5).abs() < f64::EPSILON);
        assert!((above.alpha_multiplier() - 1.0).abs() < f64::EPSILON);

        // Zero sum: legal, 50/50 components, fully transparent result.
        let zero = MixPercentages::new(Some(0.0), Some(0.0))?;
        assert!((zero.first() - 0.5).abs() < f64::EPSILON);
        assert!((zero.alpha_multiplier() - 0.0).abs() < f64::EPSILON);
        Ok(())
    }

    #[test]
    fn mix_percentages_reject_out_of_range_values() {
        assert_eq!(
            MixPercentages::new(Some(-1.0), None),
            Err(ColorMixError::InvalidPercentage)
        );
        assert_eq!(
            MixPercentages::new(None, Some(100.5)),
            Err(ColorMixError::InvalidPercentage)
        );
        assert_eq!(
            MixPercentages::new(Some(f64::NAN), None),
            Err(ColorMixError::InvalidPercentage)
        );
        assert_eq!(
            MixPercentages::new(Some(f64::INFINITY), Some(10.0)),
            Err(ColorMixError::InvalidPercentage)
        );
    }

    #[test]
    fn parses_srgb_mix_components_and_exact_bytes() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in srgb, red, blue)")?;
        assert_eq!(mix.space, InterpolationColorSpace::Srgb);
        assert_eq!(mix.hue_method, HueInterpolationMethod::Shorter);
        assert_eq!(
            mix.percentages,
            MixPercentages {
                first_percent: 50.0,
                second_percent: 50.0
            }
        );
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        assert_components(mixed.components, [0.5, 0.0, 0.5], 1e-12);
        assert!((mixed.alpha - 1.0).abs() < f64::EPSILON);
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [128, 0, 128, 255]);

        // A single percentage implies the complement, and percentages may come
        // before the color.
        let quarter = parse("color-mix(in srgb, red 25%, blue)")?;
        assert_components(
            quarter.interpolate(Rgba::BLACK, false)?.components,
            [0.25, 0.0, 0.75],
            1e-12,
        );
        assert_eq!(
            quarter.resolve(Rgba::BLACK, false)?.to_u8_rgba(),
            [64, 0, 191, 255]
        );

        let leading = parse("color-mix(in srgb, 25% red, blue)")?;
        assert_eq!(leading.percentages, quarter.percentages);

        // Percentages inside `calc()` are resolved to their percentage value.
        let calculated = parse("color-mix(in srgb, red calc(30%), blue)")?;
        assert_components(
            calculated.interpolate(Rgba::BLACK, false)?.components,
            [0.3, 0.0, 0.7],
            1e-12,
        );

        // Case-insensitive function and space keywords.
        assert_eq!(
            parse("COLOR-MIX(IN SRGB, red, blue)")?,
            parse("color-mix(in srgb, red, blue)")?
        );
        Ok(())
    }

    #[test]
    fn srgb_mix_premultiplies_alpha_per_spec_example() -> Result<(), ColorMixError> {
        // CSS Color 5 §3.5, first example: 25% of rgb(100% 0% 0% / 0.7) and
        // 75% of rgb(0% 100% 0% / 0.2).
        let mix = parse("color-mix(in srgb, rgb(100% 0% 0% / 0.7) 25%, rgb(0% 100% 0% / 0.2))")?;
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        // `Rgba` stores f32 channels, so the spec's exact fractions are only
        // reproduced to f32 precision.
        assert_components(
            mixed.components,
            [0.538_461_538_461_538_5, 0.461_538_461_538_461_6, 0.0],
            1e-6,
        );
        assert!((mixed.alpha - 0.325).abs() < 1e-6);
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [137, 118, 0, 83]);

        // CSS Color 5 §3.5, second example: the same mix written as 20% + 60%,
        // which adds the 0.8 alpha multiplier.
        let scaled =
            parse("color-mix(in srgb, rgb(100% 0% 0% / 0.7) 20%, rgb(0% 100% 0% / 0.2) 60%)")?;
        let scaled_mixed = scaled.interpolate(Rgba::BLACK, false)?;
        assert_components(scaled_mixed.components, mixed.components, 1e-6);
        assert!((scaled_mixed.alpha - 0.26).abs() < 1e-6);
        assert_eq!(scaled_mixed.to_srgb()?.to_u8_rgba(), [137, 118, 0, 66]);
        Ok(())
    }

    #[test]
    fn srgb_mix_transparent_contributes_no_color() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in srgb, transparent, red)")?;
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        assert_components(mixed.components, [1.0, 0.0, 0.0], 1e-12);
        assert!((mixed.alpha - 0.5).abs() < f64::EPSILON);
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [255, 0, 0, 128]);
        Ok(())
    }

    #[test]
    fn alpha_multiplier_scales_result_alpha() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in srgb, red 20%, blue 20%)")?;
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        assert_components(mixed.components, [0.5, 0.0, 0.5], 1e-12);
        assert!((mixed.alpha - 0.4).abs() < 1e-12);
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [128, 0, 128, 102]);

        // 0% + 0% mixes components 50/50 with zero alpha (CSS Color 5 §3.3).
        let fully_transparent = parse("color-mix(in srgb, red 0%, blue 0%)")?;
        let mixed = fully_transparent.interpolate(Rgba::BLACK, false)?;
        assert_components(mixed.components, [0.5, 0.0, 0.5], 1e-12);
        assert!(mixed.alpha.abs() < f64::EPSILON);
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [128, 0, 128, 0]);
        Ok(())
    }

    #[test]
    fn oklab_mix_uses_premultiplied_oklab_components() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in oklab, white, black)")?;
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        let white = Rgba::WHITE.to_oklab();
        assert_components(
            mixed.components,
            [0.5 * white.l, 0.5 * white.a, 0.5 * white.b],
            f64::EPSILON,
        );
        // oklab(0.5 0 0) is the perceptual mid grey.
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [99, 99, 99, 255]);

        // Symmetric endpoint colors cancel to neutral components.
        let neutral = parse("color-mix(in oklab, oklab(0.5 0.1 -0.1), oklab(0.5 -0.1 0.1))")?;
        assert_components(
            neutral.interpolate(Rgba::BLACK, false)?.components,
            [0.5, 0.0, 0.0],
            1e-12,
        );
        Ok(())
    }

    #[test]
    fn oklch_mix_interpolates_hue_by_method() -> Result<(), ColorMixError> {
        let short = parse("color-mix(in oklch, oklch(0.5 0.1 20), oklch(0.5 0.1 60))")?;
        let mixed = short.interpolate(Rgba::BLACK, false)?;
        assert_components(
            [mixed.components[0], mixed.components[1], 0.0],
            [0.5, 0.1, 0.0],
            1e-9,
        );
        assert_hue(mixed.components[2], 40.0, 1e-9);

        let longer = parse("color-mix(in oklch longer hue, oklch(0.5 0.1 20), oklch(0.5 0.1 60))")?;
        assert_hue(
            longer.interpolate(Rgba::BLACK, false)?.components[2],
            220.0,
            1e-9,
        );

        let increasing =
            parse("color-mix(in oklch increasing hue, oklch(0.5 0.1 20), oklch(0.5 0.1 60))")?;
        assert_hue(
            increasing.interpolate(Rgba::BLACK, false)?.components[2],
            40.0,
            1e-9,
        );

        let decreasing =
            parse("color-mix(in oklch decreasing hue, oklch(0.5 0.1 20), oklch(0.5 0.1 60))")?;
        assert_hue(
            decreasing.interpolate(Rgba::BLACK, false)?.components[2],
            220.0,
            1e-9,
        );

        // Shorter hue wraps across 0deg: 350deg -> 10deg interpolates to 0deg.
        let wrapped = parse("color-mix(in oklch, oklch(0.5 0.1 350), oklch(0.5 0.1 10))")?;
        assert_hue(
            wrapped.interpolate(Rgba::BLACK, false)?.components[2],
            0.0,
            1e-9,
        );
        Ok(())
    }

    #[test]
    fn srgb_linear_mix_is_linear_light() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in srgb-linear, white, black)")?;
        let mixed = mix.interpolate(Rgba::BLACK, false)?;
        assert_components(mixed.components, [0.5, 0.5, 0.5], 1e-12);
        // Linear 0.5 is sRGB 0.7354, which is byte 188.
        assert_eq!(mixed.to_srgb()?.to_u8_rgba(), [188, 188, 188, 255]);
        Ok(())
    }

    #[test]
    fn defaults_to_oklab_without_interpolation_method() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(red, blue)")?;
        assert_eq!(mix.space, InterpolationColorSpace::Oklab);
        assert_eq!(mix.percentages.first(), 0.5);
        let resolved = mix.resolve(Rgba::BLACK, false)?;
        assert!((resolved.a - 1.0).abs() < f32::EPSILON);
        // Oklab mixes red and blue through perceptual mid-grey.
        assert_eq!(resolved.to_u8_rgba(), [140, 83, 162, 255]);
        Ok(())
    }

    #[test]
    fn resolves_currentcolor_and_light_dark() -> Result<(), ColorMixError> {
        let mix = parse("color-mix(in srgb, currentcolor, transparent)")?;
        assert!(matches!(mix.first, CssColor::CurrentColor));
        let current = Rgba::from_u8(0, 128, 0, 255);
        assert_eq!(mix.resolve(current, false)?.to_u8_rgba(), [0, 128, 0, 128]);

        let light_dark = parse("color-mix(in srgb, light-dark(white, black), transparent)")?;
        assert_eq!(
            light_dark.resolve(Rgba::BLACK, false)?.to_u8_rgba(),
            [255, 255, 255, 128]
        );
        assert_eq!(
            light_dark.resolve(Rgba::BLACK, true)?.to_u8_rgba(),
            [0, 0, 0, 128]
        );
        Ok(())
    }

    #[test]
    fn rejects_malformed_color_mix_syntax() {
        assert_eq!(parse_color_mix("red"), Err(ColorMixError::NotColorMix));
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red)"),
            Err(ColorMixError::InvalidArgumentCount)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb)"),
            Err(ColorMixError::InvalidArgumentCount)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red, blue, green)"),
            Err(ColorMixError::InvalidArgumentCount)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red,)"),
            Err(ColorMixError::InvalidMixArgument)
        );
        assert_eq!(
            parse_color_mix("color-mix()"),
            Err(ColorMixError::InvalidArgumentCount)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red 50% 50%, blue)"),
            Err(ColorMixError::InvalidMixArgument)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red blue)"),
            Err(ColorMixError::InvalidArgumentCount)
        );
        assert_eq!(
            parse_color_mix("color-mix(red, blue green)"),
            Err(ColorMixError::InvalidMixArgument)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, 50%, blue)"),
            Err(ColorMixError::InvalidMixArgument)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red 120%, blue)"),
            Err(ColorMixError::InvalidPercentage)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, red -10%, blue)"),
            Err(ColorMixError::InvalidPercentage)
        );
        assert_eq!(
            parse_color_mix("color-mix(in bogus, red, blue)"),
            Err(ColorMixError::UnknownColorSpace("bogus".to_owned()))
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb hue, red, blue)"),
            Err(ColorMixError::InvalidInterpolationMethod)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb shorter, red, blue)"),
            Err(ColorMixError::InvalidInterpolationMethod)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb longer hue, red, blue)"),
            Err(ColorMixError::HueMethodRequiresPolarSpace)
        );
        assert_eq!(
            parse_color_mix("color-mix(in srgb, not-a-color, blue)"),
            Err(ColorMixError::InvalidColor(ColorParseError::UnknownColor))
        );
    }

    #[test]
    fn unsupported_spaces_parse_but_do_not_resolve() -> Result<(), ColorMixError> {
        for (input, space) in [
            ("color-mix(in lab, red, blue)", InterpolationColorSpace::Lab),
            ("color-mix(in hsl, red, blue)", InterpolationColorSpace::Hsl),
            (
                "color-mix(in display-p3, red, blue)",
                InterpolationColorSpace::DisplayP3,
            ),
        ] {
            let mix = parse(input)?;
            assert_eq!(mix.space, space);
            assert_eq!(
                mix.resolve(Rgba::BLACK, false),
                Err(ColorMixError::UnsupportedColorSpace(space))
            );
        }
        Ok(())
    }

    #[test]
    fn bridges_to_canonical_css_color_model() -> Result<(), ColorMixError> {
        fn color_mix_parts(
            color: &CssColor,
        ) -> Option<(
            InterpolationColorSpace,
            HueInterpolationMethod,
            Option<f64>,
            Option<f64>,
        )> {
            match color {
                CssColor::ColorMix {
                    space,
                    hue_method,
                    p1,
                    p2,
                    ..
                } => Some((*space, *hue_method, *p1, *p2)),
                _ => None,
            }
        }

        for input in [
            "color-mix(in srgb, red 20%, blue)",
            "color-mix(in oklab, oklch(0.6 0.15 30), oklch(0.5 0.2 250))",
            "color-mix(in oklch longer hue, oklch(0.6 0.15 30), oklch(0.5 0.2 250))",
        ] {
            let ours = parse(input)?;
            assert_eq!(
                color_mix_parts(&ours.to_css_color()),
                Some((
                    ours.space,
                    ours.hue_method,
                    Some(ours.percentages.first_percent),
                    Some(ours.percentages.second_percent),
                ))
            );
            let ours = ours.resolve(Rgba::BLACK, false)?;
            let canonical = crate::color::parse_color(input)?.resolve(Rgba::BLACK, false);
            for (left, right) in [
                (ours.r, canonical.r),
                (ours.g, canonical.g),
                (ours.b, canonical.b),
                (ours.a, canonical.a),
            ] {
                assert!((left - right).abs() < 1e-3, "{left} != {right} for {input}");
            }
        }
        Ok(())
    }
}
