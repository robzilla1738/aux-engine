use super::PropertyDiagnostics;
use super::TransformPlan;
use super::angle_radians;
use super::finite;
use super::is_identity;
use super::is_zero_length;
use super::length;
use super::number;
use super::scale_factor;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::ValueContext;
use ae_layout::PhysicalRect;
use ae_raster::AffineTransform;
use ae_style::ComputedStyle;
use ae_style::PropertyValue;
/// Resolves `translate`, `rotate`, `scale`, `transform`, and `transform-origin`.
///
/// Spec: CSS Transforms 1 §5 (`transform`, `transform-origin`) and
/// CSS Transforms 2 §2.1 (individual transform properties compose in the order
/// `translate` -> `rotate` -> `scale` -> `transform`).
pub(super) fn transform_plan(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
    diagnostics: &mut PropertyDiagnostics,
) -> TransformPlan {
    let has_translate = style.get("translate").is_some();
    let has_rotate = style.get("rotate").is_some();
    let has_scale = style.get("scale").is_some();
    let has_transform = style.get("transform").is_some();
    if !(has_translate || has_rotate || has_scale || has_transform) {
        return TransformPlan::Identity;
    }
    let Some(width) = finite(fragment_rect.width) else {
        diagnostics.unsupported_transforms += 1;
        return TransformPlan::Unsupported;
    };
    let Some(height) = finite(fragment_rect.height) else {
        diagnostics.unsupported_transforms += 1;
        return TransformPlan::Unsupported;
    };
    let mut matrix = AffineTransform::IDENTITY;
    if let Some(declared) = style.get("translate") {
        let Some(m) = individual_translate_matrix(declared, width, height, ctx) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("rotate") {
        let Some(m) = individual_rotate_matrix(declared) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("scale") {
        let Some(m) = individual_scale_matrix(declared) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        matrix = matrix.multiply(m);
    }
    if let Some(declared) = style.get("transform") {
        let m = match declared {
            PropertyValue::Keyword(keyword) if keyword.eq_ignore_ascii_case("none") => {
                AffineTransform::IDENTITY
            }
            PropertyValue::Tokens(values) => {
                let Some(m) = transform_matrix(values, fragment_rect, ctx) else {
                    diagnostics.unsupported_transforms += 1;
                    return TransformPlan::Unsupported;
                };
                m
            }
            _ => {
                diagnostics.unsupported_transforms += 1;
                return TransformPlan::Unsupported;
            }
        };
        matrix = matrix.multiply(m);
    }
    if is_identity(matrix) {
        return TransformPlan::Identity;
    }
    let Some((origin_x, origin_y)) = transform_origin(style, fragment_rect, ctx) else {
        diagnostics.unsupported_transform_origins += 1;
        return TransformPlan::Unsupported;
    };
    let local = AffineTransform::translation(origin_x, origin_y)
        .multiply(matrix)
        .multiply(AffineTransform::translation(-origin_x, -origin_y));
    TransformPlan::Local(local)
}

/// Parses the individual `translate` property (CSS Transforms 2 §2.2).
fn individual_translate_matrix(
    declared: &PropertyValue,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
        }
        PropertyValue::LengthPercentage(lp) => {
            let local = ValueContext {
                percentage_basis: Some(f64::from(width)),
                ..*ctx
            };
            let tx = finite(lp.resolve(&local)?)?;
            Some(AffineTransform::translation(tx, 0.0))
        }
        PropertyValue::Percentage(p) => {
            let tx = finite(f64::from(width) * (*p) / 100.0)?;
            Some(AffineTransform::translation(tx, 0.0))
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
                    Some(AffineTransform::IDENTITY)
                }
                [x] => Some(AffineTransform::translation(length(x, width, ctx)?, 0.0)),
                [x, y] => Some(AffineTransform::translation(
                    length(x, width, ctx)?,
                    length(y, height, ctx)?,
                )),
                [x, y, z] => {
                    let _ = length(z, width, ctx)?;
                    Some(AffineTransform::translation(
                        length(x, width, ctx)?,
                        length(y, height, ctx)?,
                    ))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `rotate` property (CSS Transforms 2 §2.3).
fn individual_rotate_matrix(declared: &PropertyValue) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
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
                    Some(AffineTransform::IDENTITY)
                }
                [angle] => rotate_z_matrix(angle_radians(angle)?),
                [ComponentValue::PreservedToken(Token::Ident(axis)), angle]
                | [angle, ComponentValue::PreservedToken(Token::Ident(axis))] => {
                    let rad = angle_radians(angle)?;
                    if axis.eq_ignore_ascii_case("x") {
                        Some(AffineTransform::scale(1.0, rad.cos()))
                    } else if axis.eq_ignore_ascii_case("y") {
                        Some(AffineTransform::scale(rad.cos(), 1.0))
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
fn individual_scale_matrix(declared: &PropertyValue) -> Option<AffineTransform> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => {
            Some(AffineTransform::IDENTITY)
        }
        PropertyValue::Number(n) => {
            let s = finite(*n)?;
            Some(AffineTransform::scale(s, s))
        }
        PropertyValue::Percentage(p) => {
            let s = finite(*p / 100.0)?;
            Some(AffineTransform::scale(s, s))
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
                    Some(AffineTransform::IDENTITY)
                }
                [s] => {
                    let f = scale_factor(s)?;
                    Some(AffineTransform::scale(f, f))
                }
                [sx, sy] => Some(AffineTransform::scale(scale_factor(sx)?, scale_factor(sy)?)),
                [sx, sy, sz] => {
                    let _ = scale_factor(sz)?;
                    Some(AffineTransform::scale(scale_factor(sx)?, scale_factor(sy)?))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn rotate_z_matrix(radians: f32) -> Option<AffineTransform> {
    let (sin, cos) = radians.sin_cos();
    AffineTransform::new(cos, sin, -sin, cos, 0.0, 0.0).ok()
}

/// Composes a `<transform-list>` left to right into one matrix.
///
/// Spec: CSS Transforms 1 §5 — the list is post-multiplied, so the rightmost function is the
/// first applied to a point.
fn transform_matrix(
    values: &[ComponentValue],
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<AffineTransform> {
    let width = finite(fragment_rect.width)?;
    let height = finite(fragment_rect.height)?;
    let mut matrix = AffineTransform::IDENTITY;
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::Function { name, value } => {
                matrix = matrix.multiply(transform_function(name, value, width, height, ctx)?);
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
) -> Option<AffineTransform> {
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
            Some(AffineTransform::IDENTITY)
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

fn parse_matrix_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    if name.eq_ignore_ascii_case("matrix") {
        let [m0, m1, m2, m3, m4, m5] = arguments[..] else {
            return None;
        };
        return AffineTransform::new(
            number(m0)?,
            number(m1)?,
            number(m2)?,
            number(m3)?,
            number(m4)?,
            number(m5)?,
        )
        .ok();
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
        AffineTransform::new(m[0], m[1], m[4], m[5], m[12], m[13]).ok()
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
) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("translate" | "translatex", [x]) => {
            Some(AffineTransform::translation(length(x, width, ctx)?, 0.0))
        }
        ("translate", [x, y]) => Some(AffineTransform::translation(
            length(x, width, ctx)?,
            length(y, height, ctx)?,
        )),
        ("translate3d", [x, y, z]) => {
            let _ = length(z, width, ctx)?;
            Some(AffineTransform::translation(
                length(x, width, ctx)?,
                length(y, height, ctx)?,
            ))
        }
        ("translatey", [y]) => Some(AffineTransform::translation(0.0, length(y, height, ctx)?)),
        _ => None,
    }
}

fn parse_scale_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("scale", [x]) => {
            let factor = scale_factor(x)?;
            Some(AffineTransform::scale(factor, factor))
        }
        ("scale", [x, y]) => Some(AffineTransform::scale(scale_factor(x)?, scale_factor(y)?)),
        ("scale3d", [x, y, z]) => {
            let _ = scale_factor(z)?;
            Some(AffineTransform::scale(scale_factor(x)?, scale_factor(y)?))
        }
        ("scalex", [x]) => Some(AffineTransform::scale(scale_factor(x)?, 1.0)),
        ("scaley", [y]) => Some(AffineTransform::scale(1.0, scale_factor(y)?)),
        ("scalez", [z]) => {
            let _ = scale_factor(z)?;
            Some(AffineTransform::IDENTITY)
        }
        _ => None,
    }
}

fn parse_rotate_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    if name.eq_ignore_ascii_case("rotate3d") {
        let [x, y, z, angle] = arguments[..] else {
            return None;
        };
        let (nx, ny, nz) = (number(x)?, number(y)?, number(z)?);
        let radians = angle_radians(angle)?;
        if radians == 0.0 {
            return Some(AffineTransform::IDENTITY);
        }
        if nx == 0.0 && ny == 0.0 && nz != 0.0 {
            let signed = if nz < 0.0 { -radians } else { radians };
            return rotate_z_matrix(signed);
        }
        if ny == 0.0 && nz == 0.0 && nx != 0.0 {
            return Some(AffineTransform::scale(1.0, radians.cos()));
        }
        if nx == 0.0 && nz == 0.0 && ny != 0.0 {
            return Some(AffineTransform::scale(radians.cos(), 1.0));
        }
        return None;
    }
    let [angle] = arguments[..] else {
        return None;
    };
    let radians = angle_radians(angle)?;
    if name.eq_ignore_ascii_case("rotatex") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of X-axis rotation.
        return Some(AffineTransform::scale(1.0, radians.cos()));
    }
    if name.eq_ignore_ascii_case("rotatey") {
        // Spec: CSS Transforms 2 §6 — orthographic 2D projection of Y-axis rotation.
        return Some(AffineTransform::scale(radians.cos(), 1.0));
    }
    rotate_z_matrix(radians)
}

fn parse_skew_transform(name: &str, arguments: &[&ComponentValue]) -> Option<AffineTransform> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("skew" | "skewx", [ax]) => {
            let tx = angle_radians(ax)?.tan();
            AffineTransform::new(1.0, 0.0, tx, 1.0, 0.0, 0.0).ok()
        }
        ("skew", [ax, ay]) => {
            let tx = angle_radians(ax)?.tan();
            let ty = angle_radians(ay)?.tan();
            AffineTransform::new(1.0, ty, tx, 1.0, 0.0, 0.0).ok()
        }
        ("skewy", [ay]) => {
            let ty = angle_radians(ay)?.tan();
            AffineTransform::new(1.0, ty, 0.0, 1.0, 0.0, 0.0).ok()
        }
        _ => None,
    }
}

/// Flattens a function's argument component values.
///
/// Whitespace and commas are separators in both the legacy comma-separated and the current
/// space-separated syntax; an empty argument list or an empty comma-separated group is invalid.
pub(super) fn argument_values(values: &[ComponentValue]) -> Option<Vec<&ComponentValue>> {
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

/// Border-box dimensions and offset used to resolve `transform-origin`.
#[derive(Debug, Clone, Copy)]
struct OriginBox {
    /// Border-box width.
    width: f32,
    /// Border-box height.
    height: f32,
    /// Border-box left edge in document space.
    left: f32,
    /// Border-box top edge in document space.
    top: f32,
}

/// Resolves `transform-origin` to a document-space point.
///
/// The initial value is `50% 50%` (CSS Transforms 1 §5.1). Percentages resolve against the border
/// box, keywords fill their own axis, and a third (z) value must be zero because the property
/// tree is 2D.
fn transform_origin(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let origin_box = OriginBox {
        width: finite(fragment_rect.width)?,
        height: finite(fragment_rect.height)?,
        left: finite(fragment_rect.x)?,
        top: finite(fragment_rect.y)?,
    };
    let tokens = origin_tokens(style.get("transform-origin"))?;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    for token in &tokens {
        match token {
            OriginToken::Keyword(keyword) => {
                assign_origin_keyword(keyword, &mut x, &mut y, origin_box)?;
            }
            OriginToken::Value(value) => {
                if x.is_none() {
                    set_once(&mut x, origin_length(value, origin_box.width, ctx)?)?;
                } else if y.is_none() {
                    set_once(&mut y, origin_length(value, origin_box.height, ctx)?)?;
                } else if !origin_is_zero(value) {
                    return None;
                }
            }
        }
    }
    let origin_x = origin_box.left + x.unwrap_or(origin_box.width * 0.5);
    let origin_y = origin_box.top + y.unwrap_or(origin_box.height * 0.5);
    Some((origin_x, origin_y))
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
    origin_box: OriginBox,
) -> Option<()> {
    if keyword.eq_ignore_ascii_case("left") {
        set_once(x, 0.0)
    } else if keyword.eq_ignore_ascii_case("right") {
        set_once(x, origin_box.width)
    } else if keyword.eq_ignore_ascii_case("top") {
        set_once(y, 0.0)
    } else if keyword.eq_ignore_ascii_case("bottom") {
        set_once(y, origin_box.height)
    } else if keyword.eq_ignore_ascii_case("center") {
        // `center` is ambiguous, so it fills the first free axis in x-then-y order. That is the
        // `<position>` grammar's keyword pairing. Spec: CSS Values 4 §9.1.
        if x.is_none() {
            set_once(x, origin_box.width * 0.5)
        } else if y.is_none() {
            set_once(y, origin_box.height * 0.5)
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
