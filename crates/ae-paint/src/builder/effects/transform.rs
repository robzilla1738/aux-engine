use super::PropertyDiagnostics;
use super::TransformPlan;
use super::is_identity;
use ae_css::values::ValueContext;
use ae_layout::{
    PhysicalRect, TransformProperties, compose_transform, finite, transform_origin_offset,
};
use ae_raster::AffineTransform;
use ae_style::ComputedStyle;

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
    let properties = TransformProperties {
        translate: style.get("translate"),
        rotate: style.get("rotate"),
        scale: style.get("scale"),
        transform: style.get("transform"),
    };
    if properties.translate.is_none()
        && properties.rotate.is_none()
        && properties.scale.is_none()
        && properties.transform.is_none()
    {
        return TransformPlan::Identity;
    }
    let matrix = finite(fragment_rect.width)
        .zip(finite(fragment_rect.height))
        .and_then(|(width, height)| compose_transform(properties, width, height, ctx))
        .and_then(|[a, b, c, d, e, f]| AffineTransform::new(a, b, c, d, e, f).ok());
    let Some(matrix) = matrix else {
        diagnostics.unsupported_transforms += 1;
        return TransformPlan::Unsupported;
    };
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

/// Resolves `transform-origin` to a document-space point. The initial value is
/// `50% 50%` of the border box (CSS Transforms 1 §5.1).
fn transform_origin(
    style: &ComputedStyle,
    fragment_rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<(f32, f32)> {
    let (width, height) = (finite(fragment_rect.width)?, finite(fragment_rect.height)?);
    let (x, y) = transform_origin_offset(style.get("transform-origin"), width, height, ctx)?;
    Some((
        finite(fragment_rect.x)? + x.unwrap_or(width * 0.5),
        finite(fragment_rect.y)? + y.unwrap_or(height * 0.5),
    ))
}
