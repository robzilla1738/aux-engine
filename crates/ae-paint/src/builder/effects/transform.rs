use super::PropertyDiagnostics;
use super::TransformPlan;
use super::angle_radians;
use super::finite;
use super::is_zero_length;
use super::length;
use super::number;
use super::scale_factor;
use crate::properties::Matrix4;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::ValueContext;
use ae_layout::PhysicalRect;
use ae_style::ComputedStyle;
use ae_style::PropertyValue;

/// Resolves `translate`, `rotate`, `scale`, `transform`, `transform-origin`,
/// `perspective`, `perspective-origin`, `transform-style`, and
/// `backface-visibility`.
///
/// Spec: CSS Transforms 1 §5 (`transform`, `transform-origin`) and
/// CSS Transforms 2 §§2–4 (individual properties, `perspective`, `preserve-3d`,
/// `backface-visibility`).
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
    let perspective = parse_perspective(style, fragment_rect, ctx);
    // Spec: CSS Transforms 2, "Grouping property values" — a grouping
    // property forces the used transform-style to flat, so the element's
    // children never extend an outer 3D rendering context through it.
    let preserve_3d = matches!(
        style.get("transform-style"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("preserve-3d")
    ) && !has_grouping_property(style);
    let backface_hidden = matches!(
        style.get("backface-visibility"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("hidden")
    );

    let has_any_transform = has_translate || has_rotate || has_scale || has_transform;
    let matrix = if has_any_transform {
        let Some(width) = finite(fragment_rect.width) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        let Some(height) = finite(fragment_rect.height) else {
            diagnostics.unsupported_transforms += 1;
            return TransformPlan::Unsupported;
        };
        let mut matrix = Matrix4::IDENTITY;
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
                    Matrix4::IDENTITY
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
        matrix
    } else {
        Matrix4::IDENTITY
    };

    let local = if matrix.is_identity() {
        Matrix4::IDENTITY
    } else {
        let Some((origin_x, origin_y, origin_z)) = transform_origin(style, fragment_rect, ctx)
        else {
            diagnostics.unsupported_transform_origins += 1;
            return TransformPlan::Unsupported;
        };
        Matrix4::translation(origin_x, origin_y, origin_z)
            .multiply(matrix)
            .multiply(Matrix4::translation(-origin_x, -origin_y, -origin_z))
    };

    if local.is_identity() && perspective.is_none() && !preserve_3d && !backface_hidden {
        return TransformPlan::Identity;
    }
    if perspective.is_none()
        && !preserve_3d
        && !backface_hidden
        && local.is_affine_2d()
        && let Some(affine) = local.to_affine_2d()
    {
        return TransformPlan::Local(affine);
    }
    TransformPlan::Local3d {
        matrix: local,
        perspective,
        preserve_3d,
        backface_hidden,
    }
}

/// Parses `perspective` + `perspective-origin` into a container projection matrix.
///
/// Spec: CSS Transforms 2 §3.1.
fn parse_perspective(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<Matrix4> {
    let raw = style.get("perspective")?;
    let d = match raw {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => return None,
        PropertyValue::LengthPercentage(lp) => finite(lp.resolve(ctx)?)?,
        PropertyValue::Tokens(tokens) => {
            let args = argument_values(tokens)?;
            let [tok] = args[..] else {
                return None;
            };
            if let ComponentValue::PreservedToken(Token::Ident(kw)) = tok
                && kw.eq_ignore_ascii_case("none")
            {
                return None;
            }
            length(tok, finite(fragment_rect.width)?, ctx)?
        }
        _ => return None,
    };
    if !d.is_finite() || d <= 0.0 {
        return None;
    }
    let width = finite(fragment_rect.width)?;
    let height = finite(fragment_rect.height)?;
    let left = finite(fragment_rect.x)?;
    let top = finite(fragment_rect.y)?;
    let (ox, oy) = perspective_origin(style, width, height, ctx);
    let px = left + ox;
    let py = top + oy;
    Some(
        Matrix4::translation(px, py, 0.0)
            .multiply(Matrix4::perspective(d))
            .multiply(Matrix4::translation(-px, -py, 0.0)),
    )
}

fn perspective_origin(
    style: &ComputedStyle,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> (f32, f32) {
    let Some(tokens) = origin_tokens(style.get("perspective-origin")) else {
        return (width * 0.5, height * 0.5);
    };
    let origin_box = OriginBox {
        width,
        height,
        left: 0.0,
        top: 0.0,
    };
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    for token in &tokens {
        match token {
            OriginToken::Keyword(keyword) => {
                if assign_origin_keyword(keyword, &mut x, &mut y, origin_box).is_none() {
                    return (width * 0.5, height * 0.5);
                }
            }
            OriginToken::Value(value) => {
                if x.is_none() {
                    let Some(val) = origin_length(value, width, ctx) else {
                        return (width * 0.5, height * 0.5);
                    };
                    let _ = set_once(&mut x, val);
                } else if y.is_none() {
                    let Some(val) = origin_length(value, height, ctx) else {
                        return (width * 0.5, height * 0.5);
                    };
                    let _ = set_once(&mut y, val);
                } else {
                    return (width * 0.5, height * 0.5);
                }
            }
        }
    }
    (x.unwrap_or(width * 0.5), y.unwrap_or(height * 0.5))
}

/// Parses the individual `translate` property (CSS Transforms 2 §2.2).
fn individual_translate_matrix(
    declared: &PropertyValue,
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<Matrix4> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(Matrix4::IDENTITY),
        PropertyValue::LengthPercentage(lp) => {
            let local = ValueContext {
                percentage_basis: Some(f64::from(width)),
                ..*ctx
            };
            let tx = finite(lp.resolve(&local)?)?;
            Some(Matrix4::translation(tx, 0.0, 0.0))
        }
        PropertyValue::Percentage(p) => {
            let tx = finite(f64::from(width) * (*p) / 100.0)?;
            Some(Matrix4::translation(tx, 0.0, 0.0))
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
                    Some(Matrix4::IDENTITY)
                }
                [x] => Some(Matrix4::translation(length(x, width, ctx)?, 0.0, 0.0)),
                [x, y] => Some(Matrix4::translation(
                    length(x, width, ctx)?,
                    length(y, height, ctx)?,
                    0.0,
                )),
                [x, y, z] => Some(Matrix4::translation(
                    length(x, width, ctx)?,
                    length(y, height, ctx)?,
                    length(z, width, ctx)?,
                )),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parses the individual `rotate` property (CSS Transforms 2 §2.3).
fn individual_rotate_matrix(declared: &PropertyValue) -> Option<Matrix4> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(Matrix4::IDENTITY),
        PropertyValue::Tokens(values) => {
            let args: Vec<&ComponentValue> = values
                .iter()
                .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            match args.as_slice() {
                [ComponentValue::PreservedToken(Token::Ident(kw))]
                    if kw.eq_ignore_ascii_case("none") =>
                {
                    Some(Matrix4::IDENTITY)
                }
                [angle] => Some(Matrix4::rotation_z(angle_radians(angle)?)),
                [ComponentValue::PreservedToken(Token::Ident(axis)), angle]
                | [angle, ComponentValue::PreservedToken(Token::Ident(axis))] => {
                    let rad = angle_radians(angle)?;
                    if axis.eq_ignore_ascii_case("x") {
                        Some(Matrix4::rotation_x(rad))
                    } else if axis.eq_ignore_ascii_case("y") {
                        Some(Matrix4::rotation_y(rad))
                    } else if axis.eq_ignore_ascii_case("z") {
                        Some(Matrix4::rotation_z(rad))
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
fn individual_scale_matrix(declared: &PropertyValue) -> Option<Matrix4> {
    match declared {
        PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none") => Some(Matrix4::IDENTITY),
        PropertyValue::Number(n) => {
            let s = finite(*n)?;
            Some(Matrix4::scale(s, s, 1.0))
        }
        PropertyValue::Percentage(p) => {
            let s = finite(*p / 100.0)?;
            Some(Matrix4::scale(s, s, 1.0))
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
                    Some(Matrix4::IDENTITY)
                }
                [s] => {
                    let f = scale_factor(s)?;
                    Some(Matrix4::scale(f, f, 1.0))
                }
                [sx, sy] => Some(Matrix4::scale(scale_factor(sx)?, scale_factor(sy)?, 1.0)),
                [sx, sy, sz] => Some(Matrix4::scale(
                    scale_factor(sx)?,
                    scale_factor(sy)?,
                    scale_factor(sz)?,
                )),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Composes a `<transform-list>` left to right into one 4x4 matrix.
///
/// Spec: CSS Transforms 1 §5 — the list is post-multiplied, so the rightmost
/// function is the first applied to a point.
fn transform_matrix(
    values: &[ComponentValue],
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<Matrix4> {
    let width = finite(fragment_rect.width)?;
    let height = finite(fragment_rect.height)?;
    let mut matrix = Matrix4::IDENTITY;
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

/// Builds the 4x4 matrix of one `<transform-function>`.
///
/// Spec: CSS Transforms 1 §6; CSS Transforms 2 §§6, 10.
fn transform_function(
    name: &str,
    values: &[ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<Matrix4> {
    let arguments = argument_values(values)?;
    match name.to_ascii_lowercase().as_str() {
        "matrix" | "matrix3d" => parse_matrix_transform(name, &arguments),
        "translate" | "translate3d" | "translatex" | "translatey" | "translatez" => {
            parse_translate_transform(name, &arguments, width, height, ctx)
        }
        "perspective" => {
            let [z] = arguments[..] else {
                return None;
            };
            let d = length(z, width, ctx)?;
            if !d.is_finite() || d <= 0.0 {
                return None;
            }
            Some(Matrix4::perspective(d))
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

fn parse_matrix_transform(name: &str, arguments: &[&ComponentValue]) -> Option<Matrix4> {
    if name.eq_ignore_ascii_case("matrix") {
        let [m0, m1, m2, m3, m4, m5] = arguments[..] else {
            return None;
        };
        let affine = ae_raster::AffineTransform::new(
            number(m0)?,
            number(m1)?,
            number(m2)?,
            number(m3)?,
            number(m4)?,
            number(m5)?,
        )
        .ok()?;
        return Some(Matrix4::from_affine(affine));
    }
    if arguments.len() != 16 {
        return None;
    }
    let mut m = [0.0_f32; 16];
    for (slot, arg) in m.iter_mut().zip(arguments) {
        *slot = number(arg)?;
    }
    Matrix4::from_cols(m).ok()
}

fn parse_translate_transform(
    name: &str,
    arguments: &[&ComponentValue],
    width: f32,
    height: f32,
    ctx: &ValueContext,
) -> Option<Matrix4> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("translate" | "translatex", [x]) => {
            Some(Matrix4::translation(length(x, width, ctx)?, 0.0, 0.0))
        }
        ("translate", [x, y]) => Some(Matrix4::translation(
            length(x, width, ctx)?,
            length(y, height, ctx)?,
            0.0,
        )),
        ("translate3d", [x, y, z]) => Some(Matrix4::translation(
            length(x, width, ctx)?,
            length(y, height, ctx)?,
            length(z, width, ctx)?,
        )),
        ("translatey", [y]) => Some(Matrix4::translation(0.0, length(y, height, ctx)?, 0.0)),
        ("translatez", [z]) => Some(Matrix4::translation(0.0, 0.0, length(z, width, ctx)?)),
        _ => None,
    }
}

fn parse_scale_transform(name: &str, arguments: &[&ComponentValue]) -> Option<Matrix4> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("scale", [x]) => {
            let factor = scale_factor(x)?;
            Some(Matrix4::scale(factor, factor, 1.0))
        }
        ("scale", [x, y]) => Some(Matrix4::scale(scale_factor(x)?, scale_factor(y)?, 1.0)),
        ("scale3d", [x, y, z]) => Some(Matrix4::scale(
            scale_factor(x)?,
            scale_factor(y)?,
            scale_factor(z)?,
        )),
        ("scalex", [x]) => Some(Matrix4::scale(scale_factor(x)?, 1.0, 1.0)),
        ("scaley", [y]) => Some(Matrix4::scale(1.0, scale_factor(y)?, 1.0)),
        ("scalez", [z]) => Some(Matrix4::scale(1.0, 1.0, scale_factor(z)?)),
        _ => None,
    }
}

fn parse_rotate_transform(name: &str, arguments: &[&ComponentValue]) -> Option<Matrix4> {
    if name.eq_ignore_ascii_case("rotate3d") {
        let [x, y, z, angle] = arguments[..] else {
            return None;
        };
        let (nx, ny, nz) = (number(x)?, number(y)?, number(z)?);
        let radians = angle_radians(angle)?;
        if radians == 0.0 {
            return Some(Matrix4::IDENTITY);
        }
        return Some(Matrix4::rotation_3d(nx, ny, nz, radians));
    }
    let [angle] = arguments[..] else {
        return None;
    };
    let radians = angle_radians(angle)?;
    if name.eq_ignore_ascii_case("rotatex") {
        return Some(Matrix4::rotation_x(radians));
    }
    if name.eq_ignore_ascii_case("rotatey") {
        return Some(Matrix4::rotation_y(radians));
    }
    Some(Matrix4::rotation_z(radians))
}

fn parse_skew_transform(name: &str, arguments: &[&ComponentValue]) -> Option<Matrix4> {
    match (name.to_ascii_lowercase().as_str(), arguments) {
        ("skew" | "skewx", [ax]) => Some(Matrix4::skew(angle_radians(ax)?, 0.0)),
        ("skew", [ax, ay]) => Some(Matrix4::skew(angle_radians(ax)?, angle_radians(ay)?)),
        ("skewy", [ay]) => Some(Matrix4::skew(0.0, angle_radians(ay)?)),
        _ => None,
    }
}

/// Flattens a function's argument component values.
///
/// Whitespace and commas are separators in both the legacy comma-separated and
/// the current space-separated syntax; an empty argument list or an empty
/// comma-separated group is invalid.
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
    width: f32,
    height: f32,
    left: f32,
    top: f32,
}

/// Resolves `transform-origin` to a 3D document-space point `(x, y, z)`.
///
/// Spec: CSS Transforms 1 §5.1; CSS Transforms 2 §3.2.
fn transform_origin(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<(f32, f32, f32)> {
    let origin_box = OriginBox {
        width: finite(fragment_rect.width)?,
        height: finite(fragment_rect.height)?,
        left: finite(fragment_rect.x)?,
        top: finite(fragment_rect.y)?,
    };
    let tokens = origin_tokens(style.get("transform-origin"))?;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    let mut z: Option<f32> = None;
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
                } else if z.is_none() {
                    let zv = if origin_is_zero(value) {
                        0.0
                    } else {
                        origin_length(value, origin_box.width, ctx)?
                    };
                    set_once(&mut z, zv)?;
                } else {
                    return None;
                }
            }
        }
    }
    let origin_x = origin_box.left + x.unwrap_or(origin_box.width * 0.5);
    let origin_y = origin_box.top + y.unwrap_or(origin_box.height * 0.5);
    let origin_z = z.unwrap_or(0.0);
    Some((origin_x, origin_y, origin_z))
}

#[derive(Debug, Clone, Copy)]
enum OriginToken<'a> {
    Keyword(&'a str),
    Value(OriginValue<'a>),
}

#[derive(Debug, Clone, Copy)]
enum OriginValue<'a> {
    Component(&'a ComponentValue),
    Percentage(f32),
    Zero,
}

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
        Some(PropertyValue::Percentage(percent)) => Some(vec![OriginToken::Value(
            OriginValue::Percentage(finite(*percent)?),
        )]),
        Some(PropertyValue::Number(value)) if *value == 0.0 => {
            Some(vec![OriginToken::Value(OriginValue::Zero)])
        }
        Some(_) => None,
    }
}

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

#[allow(clippy::float_cmp)]
fn origin_is_zero(value: &OriginValue<'_>) -> bool {
    match value {
        OriginValue::Component(component) => is_zero_length(component),
        OriginValue::Percentage(percent) => *percent == 0.0,
        OriginValue::Zero => true,
    }
}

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

fn set_once(slot: &mut Option<f32>, value: f32) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value);
    Some(())
}

/// Whether a grouping property value forces `transform-style: flat`.
///
/// Spec: CSS Transforms 2, "Grouping property values": `opacity` below 1,
/// `filter` and `backdrop-filter` other than `none`, `clip-path` and `mask` /
/// `mask-image` / `mask-border` other than `none`, `clip` other than `auto`,
/// `overflow` other than `visible` or `clip`, `isolation: isolate`,
/// `mix-blend-mode` other than `normal`, `contain: paint` (and the shorthands
/// implying it), and `will-change` naming any such property.
fn has_grouping_property(style: &ComputedStyle) -> bool {
    if let Some(PropertyValue::Number(opacity)) = style.get("opacity")
        && *opacity < 1.0
    {
        return true;
    }
    if let Some(PropertyValue::Percentage(opacity)) = style.get("opacity")
        && *opacity < 100.0
    {
        return true;
    }
    let not_keyword = |name: &str, initial: &str| {
        style.get(name).is_some_and(|value| {
            !matches!(value, PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case(initial))
        })
    };
    if not_keyword("filter", "none")
        || not_keyword("backdrop-filter", "none")
        || not_keyword("clip-path", "none")
        || not_keyword("mask", "none")
        || not_keyword("mask-image", "none")
        || not_keyword("mask-border", "none")
        || not_keyword("mask-border-source", "none")
        || not_keyword("clip", "auto")
    {
        return true;
    }
    for overflow in ["overflow-x", "overflow-y"] {
        if let Some(PropertyValue::Keyword(kw)) = style.get(overflow)
            && !kw.eq_ignore_ascii_case("visible")
            && !kw.eq_ignore_ascii_case("clip")
        {
            return true;
        }
    }
    if matches!(
        style.get("isolation"),
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("isolate")
    ) {
        return true;
    }
    if style.get("mix-blend-mode").is_some_and(
        |value| !matches!(value, PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("normal")),
    ) {
        return true;
    }
    if let Some(contain) = style.get("contain") {
        let serialized = contain.serialize().to_ascii_lowercase();
        // `strict` and `content` include paint containment. Layout containment
        // alone is not a grouping property value.
        if ["paint", "strict", "content"].iter().any(|token| {
            serialized
                .split_ascii_whitespace()
                .any(|word| word == *token)
        }) {
            return true;
        }
    }
    if let Some(will_change) = style.get("will-change") {
        let serialized = will_change.serialize().to_ascii_lowercase();
        if [
            "opacity",
            "filter",
            "backdrop-filter",
            "clip-path",
            "mask",
            "mask-image",
            "mask-border",
            "isolation",
            "mix-blend-mode",
            "contain",
        ]
        .iter()
        .any(|name| {
            serialized
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .any(|word| word == *name)
        }) {
            return true;
        }
    }
    false
}
