//! CSS transform values as 2D matrices, shared by box painting and SVG.
//!
//! Spec: CSS Transforms 1 §§5, 6, and 15, and CSS Transforms 2 §2.

use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::{
    LengthPercentage, ValueContext, parse_angle, resolve_math_number_or_percentage,
};
use ae_style::PropertyValue;

/// A 2D affine matrix `[a, b, c, d, e, f]`, as in CSS `matrix()`.
pub type TransformMatrix = [f32; 6];

/// The identity [`TransformMatrix`].
pub const IDENTITY_TRANSFORM: TransformMatrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// The computed values of the four transform properties of one element.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransformProperties<'a> {
    /// `translate`.
    pub translate: Option<&'a PropertyValue>,
    /// `rotate`.
    pub rotate: Option<&'a PropertyValue>,
    /// `scale`.
    pub scale: Option<&'a PropertyValue>,
    /// `transform`.
    pub transform: Option<&'a PropertyValue>,
}

/// Composes `translate`, `rotate`, `scale`, and `transform` in that order,
/// with percentages against a `width` by `height` reference box. `None` when
/// a value has no 2D matrix.
///
/// Spec: CSS Transforms 1 §5 and CSS Transforms 2 §2.1.
#[must_use]
pub fn compose_transform(
    properties: TransformProperties<'_>,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<TransformMatrix> {
    let mut matrix = IDENTITY_TRANSFORM;
    if let Some(declared) = properties.translate {
        matrix = multiply(
            matrix,
            individual_translate_matrix(declared, width, height, ctx)?,
        );
    }
    if let Some(declared) = properties.rotate {
        matrix = multiply(matrix, individual_rotate_matrix(declared)?);
    }
    if let Some(declared) = properties.scale {
        matrix = multiply(matrix, individual_scale_matrix(declared)?);
    }
    match properties.transform {
        None => {}
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {}
        Some(PropertyValue::Tokens(values)) => {
            matrix = multiply(matrix, transform_matrix(values, width, height, ctx)?);
        }
        Some(_) => return None,
    }
    Some(matrix)
}

/// `outer` applied after `inner`.
#[must_use]
pub fn multiply(outer: TransformMatrix, inner: TransformMatrix) -> TransformMatrix {
    let (o, i) = (outer, inner);
    [
        (o[0] * i[0]) + (o[2] * i[1]),
        (o[1] * i[0]) + (o[3] * i[1]),
        (o[0] * i[2]) + (o[2] * i[3]),
        (o[1] * i[2]) + (o[3] * i[3]),
        ((o[0] * i[4]) + (o[2] * i[5])) + o[4],
        ((o[1] * i[4]) + (o[3] * i[5])) + o[5],
    ]
}

fn translation(x: f32, y: f32) -> TransformMatrix {
    [1.0, 0.0, 0.0, 1.0, x, y]
}

fn scaling(x: f32, y: f32) -> TransformMatrix {
    [x, 0.0, 0.0, y, 0.0, 0.0]
}

/// The matrix, when every coefficient is finite.
fn checked(matrix: TransformMatrix) -> Option<TransformMatrix> {
    matrix
        .iter()
        .all(|value| value.is_finite())
        .then_some(matrix)
}

/// Parses the individual `translate` property (CSS Transforms 2 §2.2).
fn individual_translate_matrix(
    declared: &PropertyValue,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<TransformMatrix> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(IDENTITY_TRANSFORM),
        PropertyValue::LengthPercentage(lp) => {
            let local = ValueContext {
                percentage_basis: Some(f64::from(width)),
                ..*ctx
            };
            let tx = finite(lp.resolve(&local)?)?;
            Some(translation(tx, 0.0))
        }
        PropertyValue::Percentage(p) => {
            let tx = finite(f64::from(width) * (*p) / 100.0)?;
            Some(translation(tx, 0.0))
        }
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(IDENTITY_TRANSFORM)
                }
                [x] => Some(translation(length(x, width, ctx)?, 0.0)),
                [x, y] => Some(translation(length(x, width, ctx)?, length(y, height, ctx)?)),
                [x, y, z] => {
                    let _ = length(z, width, ctx)?;
                    Some(translation(length(x, width, ctx)?, length(y, height, ctx)?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `rotate` property (CSS Transforms 2 §2.3).
fn individual_rotate_matrix(declared: &PropertyValue) -> Option<TransformMatrix> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(IDENTITY_TRANSFORM),
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(IDENTITY_TRANSFORM)
                }
                [angle] => rotate_z_matrix(angle_radians(angle)?),
                [ComponentValue::PreservedToken(Token::Ident(axis)), angle]
                | [angle, ComponentValue::PreservedToken(Token::Ident(axis))] => {
                    let rad = angle_radians(angle)?;
                    if axis.eq_ignore_ascii_case("x") {
                        Some(scaling(1.0, rad.cos()))
                    } else if axis.eq_ignore_ascii_case("y") {
                        Some(scaling(rad.cos(), 1.0))
                    } else if axis.eq_ignore_ascii_case("z") {
                        rotate_z_matrix(rad)
                    } else {
                        None
                    }
                }
                [x, y, z, angle] => parse_rotate_transform("rotate3d", &[*x, *y, *z, *angle]),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `scale` property (CSS Transforms 2 §2.4).
fn individual_scale_matrix(declared: &PropertyValue) -> Option<TransformMatrix> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(IDENTITY_TRANSFORM),
        PropertyValue::Number(n) => {
            let s = finite(*n)?;
            Some(scaling(s, s))
        }
        PropertyValue::Percentage(p) => {
            let s = finite(*p / 100.0)?;
            Some(scaling(s, s))
        }
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(IDENTITY_TRANSFORM)
                }
                [s] => {
                    let f = scale_factor(s)?;
                    Some(scaling(f, f))
                }
                [sx, sy] => Some(scaling(scale_factor(sx)?, scale_factor(sy)?)),
                [sx, sy, sz] => {
                    let _ = scale_factor(sz)?;
                    Some(scaling(scale_factor(sx)?, scale_factor(sy)?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn rotate_z_matrix(radians: f32) -> Option<TransformMatrix> {
    let (sin, cos) = radians.sin_cos();
    checked([cos, sin, -sin, cos, 0.0, 0.0])
}

/// Composes a `<transform-list>` left to right into one matrix.
///
/// Spec: CSS Transforms 1 §5 — the list is post-multiplied, so the rightmost function is the
/// first applied to a point.
fn transform_matrix(
    values: &[ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<TransformMatrix> {
    let mut matrix = IDENTITY_TRANSFORM;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::Function { name, value } => {
                matrix = multiply(matrix, transform_function(name, value, width, height, ctx)?);
            }
            _ => return None,
        }
    }
    Some(matrix)
}

/// Builds the matrix of one `<transform-function>`.
///
/// Spec: CSS Transforms 1 §6 (`matrix()`, `translate()`, `scale()`, `rotate()`, `skew()`).
/// CSS Transforms 2 §6 allows space-separated arguments, percentage `translate()`/`scale()`,
/// and 2D-planar 3D equivalents (`translate3d`, `translateZ`, `scale3d`, `scaleZ`, `rotateZ`,
/// `perspective`, and affine `matrix3d`).
#[allow(clippy::many_single_char_names)]
fn transform_function(
    name: &str,
    values: &[ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<TransformMatrix> {
    let arguments = argument_values(values)?;
    match name.to_ascii_lowercase().as_str() {
        "matrix" | "matrix3d" => parse_matrix_transform(name, &arguments),
        "translate" | "translate3d" | "translatex" | "translatey" => {
            parse_translate_transform(name, &arguments, width, height, ctx)
        }
        "translatez" | "perspective" => {
            let [z] = arguments[..] else {
                return None;
            };
            let _ = length(z, width, ctx)?;
            Some(IDENTITY_TRANSFORM)
        }
        "scale" | "scale3d" | "scalex" | "scaley" | "scalez" => {
            parse_scale_transform(name, &arguments)
        }
        "rotate" | "rotatex" | "rotatey" | "rotatez" | "rotate3d" => {
            parse_rotate_transform(name, &arguments)
        }
        "skew" | "skewx" | "skewy" => parse_skew_transform(name, &arguments),
        _ => None,
    }
}

fn parse_matrix_transform(name: &str, arguments: &[&ComponentValue]) -> Option<TransformMatrix> {
    if name.eq_ignore_ascii_case("matrix") {
        let [m0, m1, m2, m3, m4, m5] = arguments[..] else {
            return None;
        };
        return checked([
            number(m0)?,
            number(m1)?,
            number(m2)?,
            number(m3)?,
            number(m4)?,
            number(m5)?,
        ]);
    }
    if arguments.len() != 16 {
        return None;
    }
    let mut m = [0.0_f32; 16];
    for (slot, arg) in m.iter_mut().zip(arguments) {
        *slot = number(arg)?;
    }
    // Only orthographic 2D-planar matrix3d (no perspective/Z shear) maps exactly to 2D affine.
    if m[2] == 0.0 && m[3] == 0.0 && m[6] == 0.0 && m[7] == 0.0 && (m[15] - 1.0).abs() <= 1e-6 {
        checked([m[0], m[1], m[4], m[5], m[12], m[13]])
    } else {
        None
    }
}

fn parse_translate_transform(
    name: &str,
    arguments: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<TransformMatrix> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("translate" | "translatex", [x]) => Some(translation(length(x, width, ctx)?, 0.0)),
        ("translate", [x, y]) => Some(translation(length(x, width, ctx)?, length(y, height, ctx)?)),
        ("translate3d", [x, y, z]) => {
            let _ = length(z, width, ctx)?;
            Some(translation(length(x, width, ctx)?, length(y, height, ctx)?))
        }
        ("translatey", [y]) => Some(translation(0.0, length(y, height, ctx)?)),
        _ => None,
    }
}

fn parse_scale_transform(name: &str, arguments: &[&ComponentValue]) -> Option<TransformMatrix> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("scale", [x]) => {
            let factor = scale_factor(x)?;
            Some(scaling(factor, factor))
        }
        ("scale", [x, y]) => Some(scaling(scale_factor(x)?, scale_factor(y)?)),
        ("scale3d", [x, y, z]) => {
            let _ = scale_factor(z)?;
            Some(scaling(scale_factor(x)?, scale_factor(y)?))
        }
        ("scalex", [x]) => Some(scaling(scale_factor(x)?, 1.0)),
        ("scaley", [y]) => Some(scaling(1.0, scale_factor(y)?)),
        ("scalez", [z]) => {
            let _ = scale_factor(z)?;
            Some(IDENTITY_TRANSFORM)
        }
        _ => None,
    }
}

fn parse_rotate_transform(name: &str, arguments: &[&ComponentValue]) -> Option<TransformMatrix> {
    if name.eq_ignore_ascii_case("rotate3d") {
        let [x, y, z, angle] = arguments[..] else {
            return None;
        };
        let (nx, ny, nz) = (number(x)?, number(y)?, number(z)?);
        let radians = angle_radians(angle)?;
        if radians == 0.0 {
            return Some(IDENTITY_TRANSFORM);
        }
        if nx == 0.0 && ny == 0.0 && nz != 0.0 {
            let signed = if nz < 0.0 { -radians } else { radians };
            return rotate_z_matrix(signed);
        }
        if ny == 0.0 && nz == 0.0 && nx != 0.0 {
            return Some(scaling(1.0, radians.cos()));
        }
        if nx == 0.0 && nz == 0.0 && ny != 0.0 {
            return Some(scaling(radians.cos(), 1.0));
        }
        return None;
    }
    let [angle] = arguments[..] else {
        return None;
    };
    let radians = angle_radians(angle)?;
    if name.eq_ignore_ascii_case("rotatex") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of X-axis rotation.
        return Some(scaling(1.0, radians.cos()));
    }
    if name.eq_ignore_ascii_case("rotatey") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of Y-axis rotation.
        return Some(scaling(radians.cos(), 1.0));
    }
    rotate_z_matrix(radians)
}

fn parse_skew_transform(name: &str, arguments: &[&ComponentValue]) -> Option<TransformMatrix> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("skew" | "skewx", [ax]) => {
            let tx = angle_radians(ax)?.tan();
            checked([1.0, 0.0, tx, 1.0, 0.0, 0.0])
        }
        ("skew", [ax, ay]) => {
            let tx = angle_radians(ax)?.tan();
            let ty = angle_radians(ay)?.tan();
            checked([1.0, ty, tx, 1.0, 0.0, 0.0])
        }
        ("skewy", [ay]) => {
            let ty = angle_radians(ay)?.tan();
            checked([1.0, ty, 0.0, 1.0, 0.0, 0.0])
        }
        _ => None,
    }
}

/// Flattens a function's argument component values.
///
/// Whitespace and commas are separators in both the legacy comma-separated and the current
/// space-separated syntax; an empty argument list or an empty comma-separated group is invalid.
fn argument_values(values: &[ComponentValue]) -> Option<Vec<&ComponentValue>> {
    let mut arguments = Vec::new();
    let mut group_is_empty = true;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Comma) => {
                if group_is_empty {
                    return None;
                }
                group_is_empty = true;
            }
            other => {
                arguments.push(other);
                group_is_empty = false;
            }
        }
    }
    (!arguments.is_empty() && !group_is_empty).then_some(arguments)
}

/// The `transform-origin` offset from the reference box's top left corner, per
/// axis; an axis is `None` when the value leaves it to the initial value. A
/// third (z) value must be zero because the property tree is 2D.
///
/// Spec: CSS Transforms 1 §5.1.
#[must_use]
pub fn transform_origin_offset(
    value: Option<&PropertyValue>,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<(Option<f32>, Option<f32>)> {
    let tokens = origin_tokens(value)?;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    for token in &tokens {
        match token {
            OriginToken::Keyword(keyword) => {
                assign_origin_keyword(keyword, &mut x, &mut y, [width, height])?;
            }
            OriginToken::Value(value) => {
                if x.is_none() {
                    set_once(&mut x, origin_length(value, width, ctx)?)?;
                } else if y.is_none() {
                    set_once(&mut y, origin_length(value, height, ctx)?)?;
                } else if !origin_is_zero(value) {
                    return None;
                }
            }
        }
    }
    Some((x, y))
}

/// One component of a computed `transform-origin`.
#[derive(Debug, Clone, Copy)]
enum OriginToken<'a> {
    /// A bare keyword (`left`, `center`, `top`, …).
    Keyword(&'a str),
    /// A length, percentage, or function value.
    Value(OriginValue<'a>),
}

/// One typed `transform-origin` value.
#[derive(Debug, Clone, Copy)]
enum OriginValue<'a> {
    /// A token inside a computed token stream.
    Component(&'a ComponentValue),
    /// A computed percentage, which [`ae_style`] types instead of leaving it as a token.
    Percentage(f32),
    /// A computed unitless zero, which is a valid zero length.
    Zero,
}

/// Splits a computed `transform-origin` into keyword and value tokens.
///
/// Returns `None` when the computed value is neither absent (initial `50% 50%`), a single
/// keyword, nor a token stream.
fn origin_tokens(value: Option<&PropertyValue>) -> Option<Vec<OriginToken<'_>>> {
    match value {
        None => Some(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) => Some(vec![OriginToken::Keyword(keyword)]),
        Some(PropertyValue::Tokens(values)) => Some(
            values
                .iter()
                .filter_map(|value| match value {
                    ComponentValue::PreservedToken(Token::Whitespace) => None,
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        Some(OriginToken::Keyword(ident))
                    }
                    other => Some(OriginToken::Value(OriginValue::Component(other))),
                })
                .collect(),
        ),
        // A single typed percentage or zero computes to a typed value rather than a token
        // stream (see `ae_style::computed::compute_value`).
        Some(PropertyValue::Percentage(percent)) => Some(vec![OriginToken::Value(
            OriginValue::Percentage(finite(*percent)?),
        )]),
        Some(PropertyValue::Number(value)) if *value == 0.0 => {
            Some(vec![OriginToken::Value(OriginValue::Zero)])
        }
        Some(_) => None,
    }
}

/// Resolves one `transform-origin` value against `reference`.
fn origin_length(value: &OriginValue<'_>, reference: f32, ctx: &ValueContext) -> Option<f32> {
    match value {
        OriginValue::Component(component) => length(component, reference, ctx),
        OriginValue::Percentage(percent) => {
            let resolved = reference * percent / 100.0;
            resolved.is_finite().then_some(resolved)
        }
        OriginValue::Zero => Some(0.0),
    }
}

/// Whether one `transform-origin` value is an exactly-zero length.
#[allow(clippy::float_cmp)]
fn origin_is_zero(value: &OriginValue<'_>) -> bool {
    match value {
        OriginValue::Component(component) => is_zero_length(component),
        OriginValue::Percentage(percent) => *percent == 0.0,
        OriginValue::Zero => true,
    }
}

/// Applies one `transform-origin` keyword to the free axis.
fn assign_origin_keyword(
    keyword: &str,
    x: &mut Option<f32>,
    y: &mut Option<f32>,
    [width, height]: [f32; 2],
) -> Option<()> {
    if keyword.eq_ignore_ascii_case("left") {
        set_once(x, 0.0)
    } else if keyword.eq_ignore_ascii_case("right") {
        set_once(x, width)
    } else if keyword.eq_ignore_ascii_case("top") {
        set_once(y, 0.0)
    } else if keyword.eq_ignore_ascii_case("bottom") {
        set_once(y, height)
    } else if keyword.eq_ignore_ascii_case("center") {
        // `center` is ambiguous, so it fills the first free axis in x-then-y order. That is the
        // `<position>` grammar's keyword pairing. Spec: CSS Values 4 §9.1.
        if x.is_none() {
            set_once(x, width * 0.5)
        } else if y.is_none() {
            set_once(y, height * 0.5)
        } else {
            None
        }
    } else {
        None
    }
}

/// Stores `value` in a free axis slot.
fn set_once(slot: &mut Option<f32>, value: f32) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value);
    Some(())
}

/// Narrows to `f32`, when the result is finite.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn finite(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

/// Resolves a length, percentage, or unitless zero against `reference`.
#[must_use]
pub fn length(value: &ComponentValue, reference: f32, ctx: &ValueContext) -> Option<f32> {
    let parsed = LengthPercentage::parse(std::slice::from_ref(value)).ok()?;
    length_percentage_px(&parsed, reference, ctx)
}

/// Resolves a parsed `<length-percentage>` against `reference`.
#[must_use]
pub fn length_percentage_px(
    value: &LengthPercentage,
    reference: f32,
    ctx: &ValueContext,
) -> Option<f32> {
    let mut local_ctx = *ctx;
    local_ctx.percentage_basis = Some(f64::from(reference));
    finite(value.resolve(&local_ctx)?)
}

/// Whether a component value is an exactly-zero `<length>`.
fn is_zero_length(value: &ComponentValue) -> bool {
    matches!(
        LengthPercentage::parse(std::slice::from_ref(value)),
        Ok(LengthPercentage::Length(amount, _)) if amount == 0.0
    )
}

/// Resolves a unitless `<number>`, including math functions (`calc()`, `min()`, `max()`, `clamp()`).
fn number(value: &ComponentValue) -> Option<f32> {
    match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => finite(*value),
        ComponentValue::Function { .. } => {
            let (resolved, is_pct) =
                resolve_math_number_or_percentage(std::slice::from_ref(value))?;
            (!is_pct).then(|| finite(resolved)).flatten()
        }
        _ => None,
    }
}

/// Resolves a `<number>` or `<percentage>` scale factor (`50%` is `0.5`),
/// including math functions (`calc()`, `min()`, `max()`, `clamp()`).
fn scale_factor(value: &ComponentValue) -> Option<f32> {
    match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => finite(*value),
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => finite(*value / 100.0),
        ComponentValue::Function { .. } => {
            let (resolved, is_pct) =
                resolve_math_number_or_percentage(std::slice::from_ref(value))?;
            finite(if is_pct { resolved / 100.0 } else { resolved })
        }
        _ => None,
    }
}

/// Resolves an `<angle>` to radians.
/// Parses a CSS transform `<angle> | <zero>` into radians.
///
/// Spec: CSS Transforms 1 §15 — `rotate()`, `skew()`, `skewX()`, `skewY()`,
/// and `rotate3d()` explicitly accept unitless `0` alongside `<angle>`.
fn angle_radians(value: &ComponentValue) -> Option<f32> {
    if let ComponentValue::PreservedToken(Token::Number { value: n, .. }) = value
        && *n == 0.0
    {
        return Some(0.0);
    }
    finite(parse_angle(std::slice::from_ref(value)).ok()?.to_radians())
}
