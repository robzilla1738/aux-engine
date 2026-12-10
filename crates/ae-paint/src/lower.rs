//! Lowering `PaintNG` display items to `ae-raster` device-space scenes.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and property trees);
//! CSS Transforms 1 §5 (2D matrices); Compositing and Blending 1 §5.1.

use ae_raster::{
    AffineTransform, DisplayCommand, DisplayScene, LinearColor, LinearGradient, Path, Rect,
};

use crate::PaintError;
use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};
use crate::properties::{ClipShape, FilterEffect};

/// Lowers a paint-order display list into a device-space raster scene.
///
/// Transform, clip, effect opacity, and scroll properties are resolved here while
/// item geometry bytes remain reusable in [`crate::DisplayListCache`].
///
/// # Errors
/// Returns validation errors for malformed property trees and explicit unsupported
/// errors for rounded/non-axis-transformed clips or filter effects rather than
/// silently rasterizing incorrect geometry.
pub fn lower_display_list(
    width: u32,
    height: u32,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Result<DisplayScene, PaintError> {
    validate_opacity_group_atomicity(display_list, trees)?;
    let mut commands = Vec::with_capacity(display_list.items.len());
    for item in &display_list.items {
        let transform = trees.item_transform(item)?;
        let opacity = trees.effects.opacity_to_root(item.effect)?;
        if opacity == 0.0 {
            continue;
        }
        for filter in trees.effects.filters_to_root(item.effect)? {
            if filter != FilterEffect::None {
                return Err(PaintError::Unsupported(format!(
                    "filter effect {filter:?} requires unimplemented Tier C render-graph effects"
                )));
            }
        }
        let clip = resolve_clip(item, trees)?;
        match &item.kind {
            DisplayItemKind::SolidRect { rect, color } => {
                lower_solid_rect(*rect, *color, opacity, transform, clip, &mut commands)?;
            }
            DisplayItemKind::LinearGradientRect { rect, gradient } => {
                lower_gradient_rect(*rect, *gradient, opacity, transform, clip, &mut commands)?;
            }
            DisplayItemKind::FillPath {
                path,
                fill_rule,
                color,
            } => {
                commands.push(DisplayCommand::FillPath {
                    path: path.transformed(transform),
                    fill_rule: *fill_rule,
                    color: scale_opacity(*color, opacity),
                    clip,
                });
            }
            DisplayItemKind::GlyphRun(_) => {
                // SPEC §13: glyph runs rasterize through the Tier A glyph atlas,
                // which ae-raster does not implement yet. Returning text-shaped
                // path approximations here would be a silent paint substitution.
                return Err(PaintError::Unsupported(
                    "glyph run rasterization requires the Tier A glyph atlas".into(),
                ));
            }
        }
    }
    DisplayScene::new(width, height, background, commands)
        .map_err(|err| PaintError::Raster(err.to_string()))
}

fn validate_opacity_group_atomicity(
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Result<(), PaintError> {
    let mut counts = std::collections::HashMap::<crate::properties::EffectNodeId, usize>::new();
    for item in &display_list.items {
        if trees.effects.opacity_to_root(item.effect)? == 0.0 {
            continue;
        }
        // Every opacity-introducing ancestor is an atomic group boundary, not
        // merely the nearest one. Counting only the nearest group lets nested
        // child groups bypass rejection even though they jointly belong to a
        // parent opacity group. Until offscreen group compositing exists, any
        // opacity node containing more than one paint item is unsupported.
        for effect_id in trees.effects.chain_ids_to_root(item.effect)? {
            let opacity = trees.effects.node(effect_id)?.opacity;
            if opacity < 1.0 {
                *counts.entry(effect_id).or_insert(0) += 1;
            }
        }
    }
    for (group, count) in counts {
        if count > 1 {
            return Err(PaintError::Unsupported(format!(
                "group opacity node {} contains {count} items and requires atomic offscreen group compositing",
                group.0
            )));
        }
    }
    Ok(())
}

fn lower_solid_rect(
    rect: Rect,
    color: LinearColor,
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let color = scale_opacity(color, opacity);
    if is_axis_aligned(transform) {
        commands.push(DisplayCommand::SolidRect {
            rect: transform.transform_rect_bounds(rect),
            color,
            clip,
        });
        return Ok(());
    }

    // A rotated/skewed rectangle is still exact geometry: lower it as a closed
    // four-point path rather than incorrectly using its conservative bounding box.
    let mut builder = Path::builder();
    let points = [
        transform.transform_point(ae_raster::Point {
            x: rect.x0,
            y: rect.y0,
        }),
        transform.transform_point(ae_raster::Point {
            x: rect.x1,
            y: rect.y0,
        }),
        transform.transform_point(ae_raster::Point {
            x: rect.x1,
            y: rect.y1,
        }),
        transform.transform_point(ae_raster::Point {
            x: rect.x0,
            y: rect.y1,
        }),
    ];
    for (index, point) in points.iter().enumerate() {
        if index == 0 {
            builder
                .move_to(point.x, point.y)
                .map_err(|err| PaintError::Raster(err.to_string()))?;
        } else {
            builder
                .line_to(point.x, point.y)
                .map_err(|err| PaintError::Raster(err.to_string()))?;
        }
    }
    builder.close();
    commands.push(DisplayCommand::FillPath {
        path: builder.finish(),
        fill_rule: ae_raster::FillRule::NonZero,
        color,
        clip,
    });
    Ok(())
}

fn lower_gradient_rect(
    rect: Rect,
    gradient: LinearGradient,
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    if !is_axis_aligned(transform) {
        return Err(PaintError::Unsupported(
            "rotated/skewed gradient rectangles require gradient-filled path rasterization".into(),
        ));
    }
    let p0 = transform.transform_point(ae_raster::Point {
        x: gradient.x0,
        y: gradient.y0,
    });
    let p1 = transform.transform_point(ae_raster::Point {
        x: gradient.x1,
        y: gradient.y1,
    });
    let mut gradient = gradient;
    gradient.x0 = p0.x;
    gradient.y0 = p0.y;
    gradient.x1 = p1.x;
    gradient.y1 = p1.y;
    gradient.start_color = scale_opacity(gradient.start_color, opacity);
    gradient.end_color = scale_opacity(gradient.end_color, opacity);
    commands.push(DisplayCommand::LinearGradientRect {
        rect: transform.transform_rect_bounds(rect),
        gradient,
        clip,
    });
    Ok(())
}

fn resolve_clip(
    item: &DisplayItem,
    trees: &PaintPropertyTrees,
) -> Result<Option<Rect>, PaintError> {
    let Some(clip_id) = item.clip else {
        return Ok(None);
    };
    let mut intersection: Option<Rect> = None;
    for node in trees.clips.chain(clip_id)? {
        let transform = trees.transforms.to_root(node.transform)?;
        if !is_axis_aligned(transform) {
            return Err(PaintError::Unsupported(
                "rotated/skewed clips require analytic clip path rasterization".into(),
            ));
        }
        let rect = match node.shape {
            ClipShape::Rect(rect) => transform.transform_rect_bounds(rect),
            ClipShape::RoundedRect { radius, .. } => {
                return Err(PaintError::Unsupported(format!(
                    "rounded clip radius {radius} requires analytic rounded-rectangle rasterization"
                )));
            }
        };
        intersection = Some(match intersection {
            None => rect,
            Some(previous) => previous.intersection(rect).unwrap_or(Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 0.0,
                y1: 0.0,
            }),
        });
    }
    Ok(intersection)
}

fn scale_opacity(mut color: LinearColor, opacity: f32) -> LinearColor {
    color.a *= opacity;
    color
}

fn is_axis_aligned(transform: AffineTransform) -> bool {
    transform.b == 0.0 && transform.c == 0.0
}
