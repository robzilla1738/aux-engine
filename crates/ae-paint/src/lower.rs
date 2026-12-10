//! Lowering `PaintNG` display items to `ae-raster` device-space scenes.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and property trees);
//! CSS Transforms 1 §5 (2D matrices); Compositing and Blending 1 §5.1.

use std::sync::Arc;

use ae_raster::{
    AffineTransform, DisplayCommand, DisplayScene, GlyphMask, GlyphPlacement, LinearColor,
    LinearGradient, Path, Point, Rect,
};

use crate::PaintError;
use crate::builder::text::{
    FontFaceId, GlyphRun, TextDecoration, TextDecorationLine, TextDecorationStyle,
};
use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};
use crate::properties::{ClipShape, FilterEffect};

/// Decoration stroke geometry resolved from one face at one size.
///
/// Offsets are measured from the alphabetic baseline toward the bottom of the
/// page, matching [`crate::TextDecoration`]'s convention; thickness is a positive
/// stroke height. Spec: CSS Text Decoration 4 §2.4.1, §2.5, §2.8.2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationGeometry {
    /// Baseline offset of the stroke's top edge.
    pub offset_px: f32,
    /// Stroke height.
    pub thickness_px: f32,
}

/// Automatic decoration geometry of one face at one size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationMetrics {
    /// The alphabetic underline.
    pub underline: DecorationGeometry,
    /// The overline, placed on the ascent.
    pub overline: DecorationGeometry,
    /// The line-through, from the strikeout metrics.
    pub line_through: DecorationGeometry,
}

impl DecorationMetrics {
    /// Geometry of one decoration line.
    #[must_use]
    pub fn line(&self, line: TextDecorationLine) -> DecorationGeometry {
        match line {
            TextDecorationLine::Underline => self.underline,
            TextDecorationLine::Overline => self.overline,
            TextDecorationLine::LineThrough => self.line_through,
        }
    }
}

/// Face resolution, glyph masks, and decoration metrics supplied by the embedder.
///
/// `ae-paint` owns no font stack: glyph ids in a [`GlyphRun`] are only meaningful
/// together with the face the embedder shaped them from. The embedder resolves
/// the run's [`FontFaceId`] to a face key, rasterizes glyph outlines with
/// `ae-raster`'s atlas, and reads the face's decoration metrics.
///
/// A provider must return `Some(mask)` for every glyph the face maps, including
/// glyphs with no ink (a space). Returning `None` claims the face cannot draw the
/// glyph at all, which lowering reports instead of dropping silently.
pub trait TextProvider {
    /// Face key for `face` in the provider's font set.
    fn face_key(&mut self, face: &FontFaceId) -> Option<u32>;

    /// Coverage mask for one glyph at `device_ppem` device pixels per em.
    ///
    /// `Ok(None)` means the face has no outline for the glyph; `Err` carries the
    /// provider's typed reason (for example an unkeyed variable-font instance).
    ///
    /// # Errors
    /// Returns the provider's typed error when the glyph cannot be rasterized.
    fn glyph_mask(
        &mut self,
        face_key: u32,
        glyph_id: u32,
        device_ppem: f32,
    ) -> Result<Option<Arc<GlyphMask>>, PaintError>;

    /// Automatic decoration geometry for `face_key` at `size_px`.
    fn decoration_metrics(&mut self, face_key: u32, size_px: f32) -> Option<DecorationMetrics>;
}

/// Provider used by the font-free entry point: it resolves nothing.
struct NoText;

impl TextProvider for NoText {
    fn face_key(&mut self, _face: &FontFaceId) -> Option<u32> {
        None
    }

    fn glyph_mask(
        &mut self,
        _face_key: u32,
        _glyph_id: u32,
        _device_ppem: f32,
    ) -> Result<Option<Arc<GlyphMask>>, PaintError> {
        Ok(None)
    }

    fn decoration_metrics(&mut self, _face_key: u32, _size_px: f32) -> Option<DecorationMetrics> {
        None
    }
}

/// Lowers a paint-order display list into a device-space raster scene.
///
/// Transform, clip, effect opacity, and scroll properties are resolved here while
/// item geometry bytes remain reusable in [`crate::DisplayListCache`].
///
/// This entry point has no font stack, so a document that paints text returns
/// [`PaintError::Unsupported`]. Use [`lower_display_list_with_text`] when the
/// caller can resolve faces and glyph masks.
///
/// # Errors
/// Returns validation errors for malformed property trees and explicit unsupported
/// errors for rounded/non-axis-transformed clips, filter effects, or glyph runs.
pub fn lower_display_list(
    width: u32,
    height: u32,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Result<DisplayScene, PaintError> {
    lower_with(width, height, background, display_list, trees, &mut NoText)
}

/// Lowers a display list, rasterizing text through `text`.
///
/// # Errors
/// Returns [`lower_display_list`]'s errors, plus [`PaintError::Unsupported`] when
/// a run's face, a glyph outline, a decoration metric, or a decoration style
/// cannot be resolved exactly.
pub fn lower_display_list_with_text(
    width: u32,
    height: u32,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
    text: &mut dyn TextProvider,
) -> Result<DisplayScene, PaintError> {
    lower_with(width, height, background, display_list, trees, text)
}

fn lower_with(
    width: u32,
    height: u32,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
    text: &mut dyn TextProvider,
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
            DisplayItemKind::GlyphRun(run) => {
                lower_glyph_run(run, opacity, transform, clip, text, &mut commands)?;
            }
        }
    }
    DisplayScene::new(width, height, background, commands)
        .map_err(|err| PaintError::Raster(err.to_string()))
}

/// Lowers one glyph run: placed masks for the glyphs, rects for the decorations.
fn lower_glyph_run(
    run: &GlyphRun,
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let scale = uniform_text_scale(transform)?;
    // A zero used size has no ink and no decoration extent; paint nothing rather
    // than asking the atlas for a 0 px mask.
    let device_ppem = run.face.size_px * scale;
    if device_ppem <= 0.0 || !device_ppem.is_finite() {
        return Ok(());
    }
    let Some(face_key) = text.face_key(&run.face) else {
        return Err(PaintError::Unsupported(format!(
            "the font set has no face matching {} for a {} px run",
            face_description(&run.face),
            run.face.size_px
        )));
    };

    let mut placements = Vec::with_capacity(run.glyphs.len());
    for glyph in &run.glyphs {
        // A cluster the face does not cover was kept by layout with the missing
        // sentinel. It draws nothing: substitution is forbidden.
        if glyph.missing || glyph.glyph_id == u32::MAX {
            continue;
        }
        let Some(mask) = text.glyph_mask(face_key, glyph.glyph_id, device_ppem)? else {
            return Err(PaintError::Unsupported(format!(
                "no glyph outline for glyph {} of {}",
                glyph.glyph_id,
                face_description(&run.face)
            )));
        };
        if mask.is_empty() {
            continue;
        }
        let origin = transform.transform_point(Point {
            x: glyph.x,
            y: glyph.y,
        });
        placements.push(GlyphPlacement {
            mask,
            x: origin.x,
            y: origin.y,
        });
    }
    if !placements.is_empty() {
        commands.push(DisplayCommand::GlyphRun {
            glyphs: placements,
            color: scale_opacity(run.color, opacity),
            clip,
        });
    }

    lower_decorations(run, face_key, opacity, transform, clip, text, commands)
}

/// Lowers the run's decoration lines into axis-aligned device rects.
///
/// Spec: CSS Text Decoration 4 §2.4 (thickness floored at one device pixel),
/// §5.1 (underline and overline paint below the glyphs, line-through above).
fn lower_decorations(
    run: &GlyphRun,
    face_key: u32,
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    if run.decorations.is_empty() {
        return Ok(());
    }
    let Some(metrics) = text.decoration_metrics(face_key, run.face.size_px) else {
        return Err(PaintError::Unsupported(format!(
            "no decoration metrics for {} at {} px",
            face_description(&run.face),
            run.face.size_px
        )));
    };
    for decoration in &run.decorations {
        lower_decoration(
            run, decoration, &metrics, opacity, transform, clip, commands,
        )?;
    }
    Ok(())
}

fn lower_decoration(
    run: &GlyphRun,
    decoration: &TextDecoration,
    metrics: &DecorationMetrics,
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    if decoration.style != TextDecorationStyle::Solid {
        return Err(PaintError::Unsupported(format!(
            "text-decoration-style {:?} requires pattern or multi-stroke decoration rasterization",
            decoration.style
        )));
    }
    let automatic = metrics.line(decoration.line);
    let offset = match decoration.offset {
        crate::DecorationMetric::Px(value) => value,
        crate::DecorationMetric::Auto => automatic.offset_px,
    };
    let thickness = match decoration.thickness {
        crate::DecorationMetric::Px(value) => value,
        crate::DecorationMetric::Auto => automatic.thickness_px,
    };
    if !offset.is_finite() || !thickness.is_finite() || thickness < 0.0 {
        return Err(PaintError::Validation(format!(
            "decoration {:?} geometry is not representable (offset {offset}, thickness {thickness})",
            decoration.line
        )));
    }
    let local = Rect {
        x0: run.bounds.x0,
        y0: run.baseline + offset,
        x1: run.bounds.x1,
        y1: run.baseline + offset + thickness,
    };
    let mut device = transform.transform_rect_bounds(local);
    // CSS Text Decoration 4 §2.4: a decoration is at least one device pixel tall.
    if device.y1 - device.y0 < 1.0 {
        device.y1 = device.y0 + 1.0;
    }
    if device.x1 <= device.x0 {
        return Ok(());
    }
    commands.push(DisplayCommand::SolidRect {
        rect: device,
        color: scale_opacity(decoration.color, opacity),
        clip,
    });
    Ok(())
}

/// Requires an axis-aligned, uniformly scaled text transform.
///
/// Glyph masks are rasterized at one device size and placed upright, so a rotated,
/// skewed, or anisotropically scaled run cannot be lowered exactly.
fn uniform_text_scale(transform: AffineTransform) -> Result<f32, PaintError> {
    if !is_axis_aligned(transform) {
        return Err(PaintError::Unsupported(
            "rotated/skewed text requires per-run glyph outline rasterization".into(),
        ));
    }
    if transform.a <= 0.0 || transform.a.to_bits() != transform.d.to_bits() {
        return Err(PaintError::Unsupported(format!(
            "non-uniform text scale ({}, {}) requires anisotropic glyph rasterization",
            transform.a, transform.d
        )));
    }
    Ok(transform.a)
}

/// Human-readable face identity for typed errors.
fn face_description(face: &FontFaceId) -> String {
    if face.families.is_empty() {
        return format!("the UA default face (weight {})", face.weight);
    }
    format!(
        "font-family {:?} (weight {}, italic {}, stretch {}%)",
        face.families, face.weight, face.italic, face.stretch
    )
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
