//! Lowering `PaintNG` display items to `ae-raster` device-space scenes.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and property trees);
//! CSS Transforms 1 §5 (2D matrices); Compositing and Blending 1 §5.1.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_raster::{
    AffineTransform, DisplayCommand, DisplayScene, FillRule, GlyphMask, GlyphPlacement,
    LayerFilter, LinearColor, LinearGradient, Path, PathCommand, Point, Rect,
};

use crate::PaintError;
use crate::builder::text::{
    FontFaceId, GlyphRun, TextDecoration, TextDecorationLine, TextDecorationStyle,
};
use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};
use crate::properties::{ClipShape, EffectNode, EffectNodeId, FilterEffect};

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

    /// Vector outline for one glyph at `size_px` CSS pixels per em.
    ///
    /// Coordinates are CSS pixels, `y` down, in the glyph origin's frame:
    /// `(0, 0)` is the pen position on the alphabetic baseline. Rotated or
    /// non-uniformly scaled runs are filled from these outlines because a
    /// glyph mask can only be placed upright.
    ///
    /// # Errors
    /// Returns the provider's typed error when the outline cannot be read.
    fn glyph_outline(
        &mut self,
        _face_key: u32,
        _glyph_id: u32,
        _size_px: f32,
    ) -> Result<Option<Path>, PaintError> {
        Ok(None)
    }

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
/// errors for rounded/non-axis-transformed clips, `blur()` filters, or glyph runs.
/// A multi-item opacity group, and an `invert()` that covers several items, are
/// isolated and composited. One `invert()` on a single paint item is a color
/// transfer. One opacity group with a single paint item and no filter stays an
/// alpha scale: isolating it would run the sRGB transfer a second time.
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
    let layers = isolation_layers(display_list, trees)?;
    let mut commands = Vec::with_capacity(display_list.items.len());
    let mut cursor = LayerCursor::default();
    for item in &display_list.items {
        if trees.effects.opacity_to_root(item.effect)? == 0.0 {
            continue;
        }
        sync_layers(&mut cursor, item.effect, trees, &layers, &mut commands)?;
        let opacity = baked_opacity(trees, item.effect, &layers)?;
        push_item(item, opacity, trees, &layers, text, &mut commands)?;
    }
    close_layers(&mut cursor, 0, trees, &mut commands)?;
    DisplayScene::new(width, height, background, commands)
        .map_err(|err| PaintError::Raster(err.to_string()))
}

#[derive(Default)]
struct LayerCursor {
    stack: Vec<EffectNodeId>,
    closed: HashSet<EffectNodeId>,
}

/// Lowers one glyph run: placed masks for upright runs, filled outlines for
/// transformed runs, and rect or quad decorations that follow the transform.
fn lower_glyph_run(
    run: &GlyphRun,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    // A zero used size has no ink and no decoration extent; paint nothing rather
    // than asking the font for a 0 px glyph.
    if !run.face.size_px.is_finite() || run.face.size_px <= 0.0 {
        return Ok(());
    }
    let Some(face_key) = text.face_key(&run.face) else {
        return Err(PaintError::Unsupported(format!(
            "the font set has no face matching {} for a {} px run",
            face_description(&run.face),
            run.face.size_px
        )));
    };

    // Glyph masks are rasterized upright at one size, so only a uniform,
    // axis-aligned, positive scale can place them exactly. Every other
    // transform (rotation, skew, flip, anisotropic scale) fills the face's
    // vector outlines instead. Spec: CSS Transforms 1 §5 and CSS Fonts 4 §4.
    let plain = is_axis_aligned(transform)
        && transform.a > 0.0
        && transform.a.to_bits() == transform.d.to_bits();
    if plain {
        let device_ppem = run.face.size_px * transform.a;
        if !device_ppem.is_finite() || device_ppem <= 0.0 {
            return Ok(());
        }
        let mut placements = Vec::with_capacity(run.glyphs.len());
        for glyph in &run.glyphs {
            // A cluster the face does not cover was kept by layout with the missing
            // sentinel. It draws nothing: substitution is forbidden.
            if glyph.missing || glyph.glyph_id == u32::MAX {
                continue;
            }
            let Some(mask) = text.glyph_mask(face_key, glyph.glyph_id, device_ppem)? else {
                // An outline-less glyph (a space, or a face entry with no ink)
                // draws nothing. Layout already marks clusters the face does not
                // cover with the missing sentinel; a mapped glyph with an empty
                // outline is blank by definition, not a page failure.
                continue;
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
                color: tone(run.color, paint),
                clip,
            });
        }
    } else {
        lower_glyph_outlines(run, face_key, paint, transform, clip, text, commands)?;
    }

    lower_decorations(run, face_key, paint, transform, clip, text, commands)
}

/// Fills one run's glyph outlines in the run's transformed space.
fn lower_glyph_outlines(
    run: &GlyphRun,
    face_key: u32,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let mut builder = Path::builder();
    let mut painted = false;
    for glyph in &run.glyphs {
        if glyph.missing || glyph.glyph_id == u32::MAX {
            continue;
        }
        let Some(outline) = text.glyph_outline(face_key, glyph.glyph_id, run.face.size_px)? else {
            continue;
        };
        let place = |local: Point| {
            let x = glyph.x + local.x;
            let y = glyph.y + local.y;
            Point {
                x: transform.a * x + transform.c * y + transform.e,
                y: transform.b * x + transform.d * y + transform.f,
            }
        };
        for command in outline.commands() {
            let result = match *command {
                PathCommand::MoveTo(target) => {
                    let target = place(target);
                    builder.move_to(target.x, target.y)
                }
                PathCommand::LineTo(target) => {
                    let target = place(target);
                    builder.line_to(target.x, target.y)
                }
                PathCommand::QuadTo { control, end } => {
                    let control = place(control);
                    let end = place(end);
                    builder.quad_to(control.x, control.y, end.x, end.y)
                }
                PathCommand::CubicTo {
                    control1,
                    control2,
                    end,
                } => {
                    let control1 = place(control1);
                    let control2 = place(control2);
                    let end = place(end);
                    builder.cubic_to(control1.x, control1.y, control2.x, control2.y, end.x, end.y)
                }
                PathCommand::Close => {
                    builder.close();
                    Ok(())
                }
            };
            if let Err(error) = result {
                return Err(PaintError::Validation(format!(
                    "transformed glyph outline failed: {error}"
                )));
            }
        }
        painted = true;
    }
    if painted {
        commands.push(DisplayCommand::FillPath {
            path: builder.finish(),
            fill_rule: FillRule::NonZero,
            color: tone(run.color, paint),
            clip,
        });
    }
    Ok(())
}

/// Lowers the run's decoration lines into device rects or transformed quads.
///
/// Spec: CSS Text Decoration 4 §2.4 (thickness floored at one device pixel),
/// §5.1 (underline and overline paint below the glyphs, line-through above).
fn lower_decorations(
    run: &GlyphRun,
    face_key: u32,
    paint: DirectPaint<'_>,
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
        lower_decoration(run, decoration, &metrics, paint, transform, clip, commands)?;
    }
    Ok(())
}

fn lower_decoration(
    run: &GlyphRun,
    decoration: &TextDecoration,
    metrics: &DecorationMetrics,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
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
    // Spec: CSS Text Decoration 4 §2.4 — thickness floors at one device pixel.
    // Patterns derive from the device thickness so dashes and dots stay
    // proportionate at every text size.
    let color = tone(decoration.color, paint);
    // An axis-aligned rect lowers to a device rect exactly; a rotated or
    // skewed run needs the quad itself. Spec: CSS Transforms 1 §5.
    let rotated = !is_axis_aligned(transform);
    let mut rect = |part: Rect| {
        if rotated {
            push_decoration_quad(part, color, transform, clip, commands);
        } else {
            push_decoration_rect(part, color, transform, clip, commands);
        }
    };
    match decoration.style {
        TextDecorationStyle::Solid => {
            rect(local);
        }
        TextDecorationStyle::Double => {
            // Spec: CSS Text Decoration 3 §2.4 — two parallel strokes with a
            // gap; thirds of the thickness each.
            let third = thickness / 3.0;
            rect(Rect {
                y1: local.y0 + third,
                ..local
            });
            rect(Rect {
                y0: local.y1 - third,
                ..local
            });
        }
        TextDecorationStyle::Dotted => {
            // UA-defined dot pattern: square dots with a 1:1 dot:gap ratio.
            if rotated {
                push_rotated_dashes(local, color, transform, clip, commands, 1.0, 1.0);
            } else {
                push_decoration_dashes(local, color, transform, clip, commands, 1.0, 1.0);
            }
        }
        TextDecorationStyle::Dashed => {
            // UA-defined dash pattern: 3:1 dash:gap ratio.
            if rotated {
                push_rotated_dashes(local, color, transform, clip, commands, 3.0, 1.0);
            } else {
                push_decoration_dashes(local, color, transform, clip, commands, 3.0, 1.0);
            }
        }
        TextDecorationStyle::Wavy => {
            push_decoration_wavy(local, color, transform, clip, commands)?;
        }
    }
    Ok(())
}

/// Fills one decoration rectangle as a transformed quad.
fn push_decoration_quad(
    local: Rect,
    color: LinearColor,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    if local.x1 <= local.x0 || local.y1 <= local.y0 {
        return;
    }
    let corners = [
        Point {
            x: local.x0,
            y: local.y0,
        },
        Point {
            x: local.x1,
            y: local.y0,
        },
        Point {
            x: local.x1,
            y: local.y1,
        },
        Point {
            x: local.x0,
            y: local.y1,
        },
    ];
    let mut builder = Path::builder();
    for (index, corner) in corners.into_iter().enumerate() {
        let point = transform.transform_point(corner);
        let result = if index == 0 {
            builder.move_to(point.x, point.y)
        } else {
            builder.line_to(point.x, point.y)
        };
        if result.is_err() {
            return;
        }
    }
    builder.close();
    commands.push(DisplayCommand::FillPath {
        path: builder.finish(),
        fill_rule: FillRule::NonZero,
        color,
        clip,
    });
}

/// Emits a dash pattern along a rotated decoration line, in local space.
fn push_rotated_dashes(
    local: Rect,
    color: LinearColor,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
    dash: f32,
    gap: f32,
) {
    let thickness = local.y1 - local.y0;
    if thickness <= 0.0 || local.x1 <= local.x0 {
        return;
    }
    let dash_len = (dash * thickness).max(f32::MIN_POSITIVE);
    let gap_len = (gap * thickness).max(0.0);
    let mut x = local.x0;
    while x < local.x1 {
        let x1 = (x + dash_len).min(local.x1);
        push_decoration_quad(
            Rect { x0: x, x1, ..local },
            color,
            transform,
            clip,
            commands,
        );
        x += dash_len + gap_len;
    }
}

/// Emits one axis-aligned decoration rect (floored at one device pixel tall).
fn push_decoration_rect(
    local: Rect,
    color: LinearColor,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    let mut device = transform.transform_rect_bounds(local);
    if device.y1 - device.y0 < 1.0 {
        device.y1 = device.y0 + 1.0;
    }
    if device.x1 <= device.x0 {
        return;
    }
    commands.push(DisplayCommand::SolidRect {
        rect: device,
        color,
        clip,
    });
}

/// Emits a run of dash rects along a decoration line.
///
/// `dash` and `gap` are multiples of the device thickness; the pattern starts
/// and ends with a (possibly clipped) dash so short runs still show ink.
fn push_decoration_dashes(
    local: Rect,
    color: LinearColor,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
    dash: f32,
    gap: f32,
) {
    // Device thickness drives the pattern; flooring keeps sub-pixel
    // decorations visible exactly like their solid counterparts.
    let device_thickness = (transform.a * (local.y1 - local.y0)).max(1.0);
    let dash_px = (dash * device_thickness).max(1.0);
    let gap_px = (gap * device_thickness).max(0.0);
    let period = dash_px + gap_px;
    if period <= 0.0 {
        return;
    }
    let scale = transform.a.max(f32::MIN_POSITIVE);
    let mut device = transform.transform_rect_bounds(Rect {
        y0: local.y0,
        y1: local.y0 + device_thickness / scale,
        ..local
    });
    if device.y1 - device.y0 < 1.0 {
        device.y1 = device.y0 + 1.0;
    }
    let mut x = device.x0;
    while x < device.x1 {
        let end = (x + dash_px).min(device.x1);
        if end > x {
            commands.push(DisplayCommand::SolidRect {
                rect: Rect {
                    x0: x,
                    y0: device.y0,
                    x1: end,
                    y1: device.y1,
                },
                color,
                clip,
            });
        }
        x += period;
    }
}

/// Emits a wavy decoration as one filled sine ribbon.
///
/// The wave is UA-defined (CSS Text Decoration 3 §2.4): amplitude one device
/// thickness, wavelength six device thicknesses, sampled every twenty-fourth
/// of a wavelength. The ribbon is built in local space and transformed once,
/// so it follows the run's own transform exactly like the solid rect would.
fn push_decoration_wavy(
    local: Rect,
    color: LinearColor,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    if local.x1 <= local.x0 {
        return Ok(());
    }
    let thickness = (local.y1 - local.y0).max(0.0);
    if thickness <= 0.0 {
        return Ok(());
    }
    let amplitude = thickness;
    let wavelength = 6.0 * thickness;
    let step = (wavelength / 24.0).max(0.25);
    let center = f32::midpoint(local.y0, local.y1);
    let half = thickness * 0.5;
    let phase = |x: f32| (2.0 * std::f32::consts::PI * (x - local.x0) / wavelength).sin();
    let mut builder = Path::builder();
    let mut first = true;
    let mut x = local.x0;
    while x < local.x1 {
        let y = center + amplitude * phase(x);
        let result = if first {
            builder.move_to(x, y - half)
        } else {
            builder.line_to(x, y - half)
        };
        result.map_err(|error| {
            PaintError::Validation(format!("wavy decoration path failed to extend: {error}"))
        })?;
        first = false;
        x += step;
    }
    let mut x = local.x1;
    loop {
        let clamped = x.min(local.x1);
        let y = center + amplitude * phase(clamped);
        builder.line_to(clamped, y + half).map_err(|error| {
            PaintError::Validation(format!("wavy decoration path failed to return: {error}"))
        })?;
        if x <= local.x0 {
            break;
        }
        x -= step;
    }
    builder.close();
    let path = builder.finish().transformed(transform);
    commands.push(DisplayCommand::FillPath {
        path,
        fill_rule: FillRule::NonZero,
        color,
        clip,
    });
    Ok(())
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

fn isolation_layers(
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Result<HashSet<EffectNodeId>, PaintError> {
    let mut counts = HashMap::<EffectNodeId, usize>::new();
    for item in &display_list.items {
        if trees.effects.opacity_to_root(item.effect)? == 0.0 {
            continue;
        }
        for effect_id in trees.effects.chain_ids_to_root(item.effect)? {
            *counts.entry(effect_id).or_insert(0) += 1;
        }
    }
    let mut layers = HashSet::new();
    for (id, count) in counts {
        if isolates(trees.effects.node(id)?, count) {
            layers.insert(id);
        }
    }
    Ok(layers)
}

/// A group is isolated when per-item alpha would composite the children against
/// the backdrop, or when a filter has to see the children already composited.
fn isolates(node: EffectNode, count: usize) -> bool {
    if count == 0 {
        return false;
    }
    match node.filter {
        // A blur must see its children already composited, so it isolates.
        FilterEffect::Blur { .. } => count > 0,
        // One paint item can take `invert()` or `grayscale()` on its own color.
        // Several items must be composited before the transfer, so they need a layer.
        FilterEffect::Invert { .. } | FilterEffect::Grayscale { .. } => count > 1,
        FilterEffect::None => node.opacity < 1.0 && count > 1,
    }
}

fn baked_opacity(
    trees: &PaintPropertyTrees,
    effect: EffectNodeId,
    layers: &HashSet<EffectNodeId>,
) -> Result<f32, PaintError> {
    let mut opacity = 1.0_f32;
    for id in trees.effects.chain_ids_to_root(effect)? {
        if layers.contains(&id) {
            continue;
        }
        opacity *= trees.effects.node(id)?.opacity;
    }
    Ok(opacity)
}

fn sync_layers(
    cursor: &mut LayerCursor,
    effect: EffectNodeId,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let mut wanted = Vec::new();
    for id in trees.effects.chain_ids_to_root(effect)? {
        if layers.contains(&id) {
            wanted.push(id);
        }
    }
    let keep = cursor
        .stack
        .iter()
        .zip(wanted.iter())
        .take_while(|(open, next)| open == next)
        .count();
    close_layers(cursor, keep, trees, commands)?;
    for id in wanted.into_iter().skip(cursor.stack.len()) {
        if cursor.closed.contains(&id) {
            return Err(PaintError::Validation(format!(
                "opacity or filter group {} is not a contiguous paint range",
                id.0
            )));
        }
        commands.push(DisplayCommand::BeginLayer);
        cursor.stack.push(id);
    }
    Ok(())
}

fn close_layers(
    cursor: &mut LayerCursor,
    keep: usize,
    trees: &PaintPropertyTrees,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    while cursor.stack.len() > keep {
        let Some(id) = cursor.stack.pop() else {
            break;
        };
        cursor.closed.insert(id);
        let node = trees.effects.node(id)?;
        commands.push(DisplayCommand::EndLayer {
            opacity: node.opacity,
            filter: raster_filter(node.filter),
        });
    }
    Ok(())
}

fn raster_filter(filter: FilterEffect) -> LayerFilter {
    match filter {
        FilterEffect::None => LayerFilter::None,
        FilterEffect::Invert { amount } => LayerFilter::Invert { amount },
        FilterEffect::Grayscale { amount } => LayerFilter::Grayscale { amount },
        FilterEffect::Blur { radius } => LayerFilter::Blur { radius },
    }
}

#[derive(Clone, Copy)]
enum ColorTransfer {
    Invert(f32),
    Grayscale(f32),
}

/// Opacity and single-item color transfers applied to one item's own color.
#[derive(Clone, Copy)]
struct DirectPaint<'a> {
    opacity: f32,
    transfers: &'a [ColorTransfer],
}

#[allow(clippy::float_cmp)]
fn direct_transfers(
    trees: &PaintPropertyTrees,
    effect: EffectNodeId,
    layers: &HashSet<EffectNodeId>,
) -> Result<Vec<ColorTransfer>, PaintError> {
    let mut transfers = Vec::new();
    // The chain is outermost-first. A child's filter sees the item before an
    // ancestor's filter does, so walk inward-out.
    for id in trees.effects.chain_ids_to_root(effect)?.into_iter().rev() {
        if layers.contains(&id) {
            continue;
        }
        match trees.effects.node(id)?.filter {
            FilterEffect::Invert { amount } if amount != 0.0 => {
                transfers.push(ColorTransfer::Invert(amount));
            }
            FilterEffect::Grayscale { amount } if amount != 0.0 => {
                transfers.push(ColorTransfer::Grayscale(amount));
            }
            _ => {}
        }
    }
    Ok(transfers)
}

fn transfer_color(mut color: LinearColor, transfers: &[ColorTransfer]) -> LinearColor {
    for transfer in transfers {
        match *transfer {
            ColorTransfer::Invert(amount) => {
                color.r = ae_raster::color::invert_channel(color.r, amount);
                color.g = ae_raster::color::invert_channel(color.g, amount);
                color.b = ae_raster::color::invert_channel(color.b, amount);
            }
            ColorTransfer::Grayscale(amount) => {
                let (r, g, b) = ae_raster::color::grayscale_rgb(color.r, color.g, color.b, amount);
                color.r = r;
                color.g = g;
                color.b = b;
            }
        }
    }
    color
}

fn tone(color: LinearColor, paint: DirectPaint<'_>) -> LinearColor {
    scale_opacity(transfer_color(color, paint.transfers), paint.opacity)
}

fn push_item(
    item: &DisplayItem,
    opacity: f32,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let transform = trees.item_transform(item)?;
    let clip = resolve_clip(item, trees)?;
    let transfers = direct_transfers(trees, item.effect, layers)?;
    let paint = DirectPaint {
        opacity,
        transfers: &transfers,
    };
    match &item.kind {
        DisplayItemKind::SolidRect { rect, color } => {
            lower_solid_rect(
                *rect,
                transfer_color(*color, &transfers),
                opacity,
                transform,
                clip,
                commands,
            )?;
        }
        DisplayItemKind::LinearGradientRect { rect, gradient } => {
            let mut gradient = *gradient;
            gradient.start_color = transfer_color(gradient.start_color, &transfers);
            gradient.end_color = transfer_color(gradient.end_color, &transfers);
            lower_gradient_rect(*rect, gradient, opacity, transform, clip, commands)?;
        }
        DisplayItemKind::FillPath {
            path,
            fill_rule,
            color,
        } => {
            commands.push(DisplayCommand::FillPath {
                path: path.transformed(transform),
                fill_rule: *fill_rule,
                color: tone(*color, paint),
                clip,
            });
        }
        DisplayItemKind::GlyphRun(run) => {
            lower_glyph_run(run, paint, transform, clip, text, commands)?;
        }
        DisplayItemKind::RepeatedImage { rect, tile } => {
            if !transfers.is_empty() {
                return Err(PaintError::Unsupported(
                    "color filter on a background image requires a filtered image sample".into(),
                ));
            }
            commands.push(DisplayCommand::RepeatedImage {
                rect: transform.transform_rect_bounds(*rect),
                tile: transform.transform_rect_bounds(tile.rect),
                image: Arc::clone(&tile.image),
                opacity,
                clip,
            });
        }
        DisplayItemKind::Image(tile) => {
            if !transfers.is_empty() {
                return Err(PaintError::Unsupported(
                    "color filter on a replaced image requires a filtered image sample".into(),
                ));
            }
            let rect = if is_axis_aligned(transform) {
                transform.transform_rect_bounds(tile.rect)
            } else {
                // Rotated/skewed images lower through their conservative
                // bounding box; exact rotated sampling needs a textured
                // Tier A quad that does not exist yet.
                let mut bounds = transform.transform_rect_bounds(tile.rect);
                bounds.x0 = bounds.x0.floor();
                bounds.y0 = bounds.y0.floor();
                bounds.x1 = bounds.x1.ceil();
                bounds.y1 = bounds.y1.ceil();
                bounds
            };
            commands.push(DisplayCommand::Image {
                rect,
                image: Arc::clone(&tile.image),
                opacity,
                clip,
            });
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
