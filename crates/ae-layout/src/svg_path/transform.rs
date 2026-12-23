//! The coordinate system each SVG element establishes.
//!
//! Spec: SVG 2 §8.5, CSS Transforms 1 §§5–8, and CSS Transforms 2 §2.

use ae_css::parse_component_values_str;
use ae_css::values::ValueContext;
use ae_style::PropertyValue;

use super::walk::Extent;
use super::{mul_svg_affine, parse_svg_transform};
use crate::svg::SvgNode;
use crate::transform::{TransformProperties, compose_transform, finite, transform_origin_offset};

/// Prefix of the attributes that carry CSS-declared transform properties.
/// Markup attribute names cannot hold a space, so these cannot collide with
/// authored attributes.
pub const SVG_CSS_PREFIX: &str = "css ";

/// The properties a caller passes under [`SVG_CSS_PREFIX`] when CSS declares
/// them on an element.
pub const SVG_TRANSFORM_PROPERTIES: [&str; 6] = [
    "translate",
    "rotate",
    "scale",
    "transform",
    "transform-origin",
    "transform-box",
];

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// What an element's transform is resolved against.
pub(super) struct TransformContext<'a> {
    /// The nearest viewport's size in user units.
    pub(super) viewport: (f64, f64),
    pub(super) font_size: f64,
    /// The element's own bounding box before its transform, when measurable.
    pub(super) bounding_box: &'a dyn Fn(Extent) -> Option<[f64; 4]>,
}

/// The CSS declaration of `name` the caller passed. The `style` attribute is
/// not read again: callers resolve it, and a root `svg` placed by its CSS box
/// must not transform a second time.
fn declared<'a>(node: &'a SvgNode<'a>, name: &str) -> Option<&'a str> {
    node.attributes
        .iter()
        .find(|(key, _)| key.strip_prefix(SVG_CSS_PREFIX) == Some(name))
        .map(|&(_, value)| value)
}

fn computed(raw: &str) -> PropertyValue {
    if raw.trim().eq_ignore_ascii_case("none") {
        PropertyValue::Keyword("none".to_owned())
    } else {
        PropertyValue::Tokens(parse_component_values_str(raw.trim()))
    }
}

/// Whether any property on `node` may change its coordinate system.
pub(super) fn has_transform(node: &SvgNode<'_>) -> bool {
    node.attribute("transform").is_some()
        || ["translate", "rotate", "scale", "transform"]
            .into_iter()
            .any(|name| declared(node, name).is_some())
}

/// The matrix `node` applies to its parent's coordinate system, or `None` for
/// a value the 2D model cannot express.
///
/// A CSS `transform` overrides the `transform` attribute, which keeps the SVG
/// syntax; an attribute outside that syntax is ignored. The origin of an SVG
/// element is `0 0` unless declared (CSS Transforms 1 §5.1).
pub(super) fn local_transform(
    node: &SvgNode<'_>,
    context: &TransformContext<'_>,
) -> Option<[f64; 6]> {
    if !has_transform(node) {
        return Some(IDENTITY);
    }
    let [translate, rotate, scale, transform] = ["translate", "rotate", "scale", "transform"]
        .map(|name| declared(node, name).map(computed));
    let attribute = transform
        .is_none()
        .then(|| node.attribute("transform").and_then(parse_svg_transform))
        .flatten();
    let properties = TransformProperties {
        translate: translate.as_ref(),
        rotate: rotate.as_ref(),
        scale: scale.as_ref(),
        transform: transform.as_ref(),
    };
    let values = ValueContext {
        font_size: context.font_size,
        ..ValueContext::default()
    };
    let origin = declared(node, "transform-origin")
        .map(computed)
        .or_else(|| {
            node.attribute("transform-origin")
                .map(|raw| computed(&with_pixel_units(raw)))
        });
    let styled = translate.is_some() || rotate.is_some() || scale.is_some() || transform.is_some();
    if !styled && attribute.is_none() {
        return Some(IDENTITY);
    }
    let [x, y, width, height] = reference_box(node, context)?;
    let (width, height) = (finite(width)?, finite(height)?);
    let mut matrix = compose_transform(properties, width, height, &values)?.map(f64::from);
    if let Some(attribute) = attribute {
        matrix = mul_svg_affine(matrix, attribute);
    }
    if matrix == IDENTITY {
        return Some(IDENTITY);
    }
    let (origin_x, origin_y) = transform_origin_offset(origin.as_ref(), width, height, &values)?;
    // An axis a declaration leaves out is `center`.
    let unset = if origin.is_some() { 0.5 } else { 0.0 };
    let about_x = x + f64::from(origin_x.unwrap_or(width * unset));
    let about_y = y + f64::from(origin_y.unwrap_or(height * unset));
    let placed = mul_svg_affine([1.0, 0.0, 0.0, 1.0, about_x, about_y], matrix);
    Some(mul_svg_affine(
        placed,
        [1.0, 0.0, 0.0, 1.0, -about_x, -about_y],
    ))
}

/// The box `transform-box` names.
///
/// Spec: CSS Transforms 1 §8. `view-box` starts at the origin of the nearest
/// viewport's coordinate system.
fn reference_box(node: &SvgNode<'_>, context: &TransformContext<'_>) -> Option<[f64; 4]> {
    let view_box = [0.0, 0.0, context.viewport.0, context.viewport.1];
    let Some(keyword) = declared(node, "transform-box") else {
        return Some(view_box);
    };
    match keyword.trim().to_ascii_lowercase().as_str() {
        "fill-box" | "content-box" => (context.bounding_box)(Extent::Geometry),
        "stroke-box" | "border-box" => (context.bounding_box)(Extent::Paint),
        _ => Some(view_box),
    }
}

/// Presentation-attribute syntax takes unitless user units.
fn with_pixel_units(raw: &str) -> String {
    raw.split_ascii_whitespace()
        .map(|token| {
            if token.parse::<f64>().is_ok() {
                format!("{token}px")
            } else {
                token.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
