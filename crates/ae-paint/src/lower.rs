//! Lowering `PaintNG` display items to `ae-raster` device-space scenes.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` display lists and property trees);
//! CSS Transforms 1 §5 (2D matrices); Compositing and Blending 1 §5.1.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_raster::{
    AffineTransform, DisplayCommand, DisplayScene, FillRule, GlyphMask, GlyphPlacement,
    GradientKind, LayerFilter, LinearColor, LinearGradient, Path, PathCommand, Point, Rect,
};

use crate::PaintError;
use crate::builder::text::{
    FontFaceId, GlyphRun, TextDecoration, TextDecorationLine, TextDecorationStyle,
};
use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};
use crate::pass::FilterPass;
use crate::properties::{ClipNodeId, ClipShape, EffectNode, EffectNodeId, FilterEffect};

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

    /// Lowers a color glyph (`COLR` v0/v1, `sbix`, `CBDT`, or `SVG `) directly
    /// into `commands` when present. Returns `Ok(true)` when handled.
    ///
    /// # Errors
    /// Returns a paint error if decoding or lowering a present color glyph fails.
    #[allow(clippy::too_many_arguments)]
    fn lower_color_glyph(
        &mut self,
        _face_key: u32,
        _glyph_id: u32,
        _size_px: f32,
        _origin: Point,
        _transform: AffineTransform,
        _foreground: LinearColor,
        _clip: Option<Rect>,
        _commands: &mut Vec<DisplayCommand>,
    ) -> Result<bool, PaintError> {
        Ok(false)
    }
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
    lower_with(
        width,
        height,
        1.0,
        background,
        display_list,
        trees,
        &mut NoText,
    )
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
    lower_with(width, height, 1.0, background, display_list, trees, text)
}

/// Lowers `display_list` with a `device_scale` factor applied across scene
/// dimensions, transforms, clips, blurs, and glyph rasterization (`size_px * device_scale`).
///
/// # Errors
/// Returns [`lower_display_list_with_text`]'s errors, or [`PaintError::Validation`]
/// if `device_scale` is non-finite, non-positive, or overflows scene dimensions.
pub fn lower_display_list_with_text_scaled(
    width: u32,
    height: u32,
    device_scale: f64,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
    text: &mut dyn TextProvider,
) -> Result<DisplayScene, PaintError> {
    if !device_scale.is_finite() || device_scale <= 0.0 {
        return Err(PaintError::Validation(format!(
            "device_scale must be finite and positive, got {device_scale}"
        )));
    }
    lower_with(
        width,
        height,
        device_scale,
        background,
        display_list,
        trees,
        text,
    )
}

/// The device scale as `f32` and the scene's device extent.
fn scaled_scene(width: u32, height: u32, device_scale: f64) -> Result<(f32, u32, u32), PaintError> {
    #[allow(clippy::cast_possible_truncation)]
    let scale = device_scale as f32;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(PaintError::Validation("device_scale overflows f32".into()));
    }
    if (device_scale - 1.0).abs() > f64::EPSILON {
        Ok((
            scale,
            scale_dimension(width, device_scale)?,
            scale_dimension(height, device_scale)?,
        ))
    } else {
        Ok((scale, width, height))
    }
}

fn scale_dimension(dim: u32, scale: f64) -> Result<u32, PaintError> {
    if dim == 0 {
        return Ok(0);
    }
    let scaled = (f64::from(dim) * scale).round();
    if !scaled.is_finite() || scaled < 1.0 || scaled > f64::from(u32::MAX) {
        return Err(PaintError::Validation(
            "scaled scene dimension overflows u32".into(),
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(scaled as u32)
}

struct LowerCaches {
    clips: HashMap<ClipNodeId, Arc<ResolvedClip>>,
    empty_clip: Arc<ResolvedClip>,
    root_opacity: HashMap<EffectNodeId, f32>,
    baked_opacity: HashMap<EffectNodeId, f32>,
}

impl LowerCaches {
    fn new() -> Self {
        Self {
            clips: HashMap::new(),
            empty_clip: Arc::new(ResolvedClip {
                rect: None,
                complex: Vec::new(),
            }),
            root_opacity: HashMap::new(),
            baked_opacity: HashMap::new(),
        }
    }

    fn root_opacity(
        &mut self,
        trees: &PaintPropertyTrees,
        effect: EffectNodeId,
    ) -> Result<f32, PaintError> {
        if let Some(&cached) = self.root_opacity.get(&effect) {
            return Ok(cached);
        }
        let value = trees.effects.opacity_to_root(effect)?;
        self.root_opacity.insert(effect, value);
        Ok(value)
    }

    fn baked_opacity(
        &mut self,
        trees: &PaintPropertyTrees,
        effect: EffectNodeId,
        layers: &HashSet<EffectNodeId>,
    ) -> Result<f32, PaintError> {
        if let Some(&cached) = self.baked_opacity.get(&effect) {
            return Ok(cached);
        }
        let value = baked_opacity(trees, effect, layers)?;
        self.baked_opacity.insert(effect, value);
        Ok(value)
    }

    fn resolved_clip(
        &mut self,
        item: &DisplayItem,
        trees: &PaintPropertyTrees,
        has_scale: bool,
        scale_tx: AffineTransform,
    ) -> Result<Arc<ResolvedClip>, PaintError> {
        let Some(clip_id) = item.clip else {
            return Ok(Arc::clone(&self.empty_clip));
        };
        if let Some(cached) = self.clips.get(&clip_id) {
            return Ok(Arc::clone(cached));
        }
        let mut resolved = resolve_clip(item, trees)?;
        if has_scale {
            resolved.rect = resolved.rect.map(|r| scale_tx.transform_rect_bounds(r));
            for (_, path, _) in &mut resolved.complex {
                *path = path.transformed(scale_tx);
            }
        }
        let shared = Arc::new(resolved);
        self.clips.insert(clip_id, Arc::clone(&shared));
        Ok(shared)
    }
}

fn lower_with(
    width: u32,
    height: u32,
    device_scale: f64,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
    text: &mut dyn TextProvider,
) -> Result<DisplayScene, PaintError> {
    let (_, scene_w, scene_h) = scaled_scene(width, height, device_scale)?;
    lower_surface(
        (width, height),
        device_scale,
        background,
        display_list,
        trees,
        0,
        &mut FilterPass::new(scene_w, scene_h),
        text,
    )
}

/// [`lower_display_list_with_text_scaled`] for a scene `depth` 3D surfaces
/// inside the page's.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_surface(
    (width, height): (u32, u32),
    device_scale: f64,
    background: LinearColor,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
    depth: u32,
    pass: &mut FilterPass,
    text: &mut dyn TextProvider,
) -> Result<DisplayScene, PaintError> {
    let (scale_f32, scene_w, scene_h) = scaled_scene(width, height, device_scale)?;
    let has_scale = (device_scale - 1.0).abs() > f64::EPSILON;
    let scale_tx = AffineTransform::scale(scale_f32, scale_f32);
    let layers = isolation_layers(display_list, trees)?;
    let extent = crate::surface_3d::SceneExtent {
        width: scene_w,
        height: scene_h,
        scale: scale_f32,
        depth,
    };
    let flattened =
        crate::surface_3d::flatten_planes(display_list, trees, &layers, extent, pass, text)?;
    let (display_list, trees, layers) = match &flattened {
        Some(planes) => (&planes.list, &planes.trees, &planes.layers),
        None => (display_list, trees, &layers),
    };
    let mut commands = Vec::with_capacity(display_list.items.len());
    let mut cursor = LayerCursor::default();
    let mut caches = LowerCaches::new();
    let all_2d = trees.transforms.is_all_2d();
    let mut last_scope: Option<(EffectNodeId, Option<ClipNodeId>)> = None;
    let mut idx = 0_usize;
    while idx < display_list.items.len() {
        let item = &display_list.items[idx];
        if caches.root_opacity(trees, item.effect)? == 0.0 {
            idx += 1;
            continue;
        }
        if !all_2d && let Some(ctx_root) = crate::lower_3d::item_context_root(item, trees)? {
            idx = lower_preserve_3d_run(
                display_list,
                idx,
                ctx_root,
                scale_f32,
                has_scale,
                scale_tx,
                scene_w,
                scene_h,
                trees,
                layers,
                &mut caches,
                &mut cursor,
                &mut last_scope,
                text,
                &mut commands,
            )?;
            continue;
        }
        let resolved_clip = sync_item_scope(
            item,
            has_scale,
            scale_tx,
            trees,
            layers,
            &mut caches,
            &mut cursor,
            &mut last_scope,
            &mut commands,
        )?;
        let opacity = caches.baked_opacity(trees, item.effect, layers)?;
        let item_clip = if resolved_clip.complex.is_empty() {
            resolved_clip.rect
        } else {
            None
        };
        if !all_2d && trees.transforms.has_3d(item.transform)? {
            lower_single_3d_item(
                idx,
                item,
                scale_f32,
                opacity,
                item_clip,
                scene_w,
                scene_h,
                trees,
                layers,
                text,
                &mut commands,
            )?;
            idx += 1;
            continue;
        }
        push_item(
            item,
            scale_f32,
            opacity,
            item_clip,
            trees,
            layers,
            text,
            &mut commands,
        )?;
        idx += 1;
    }
    close_scopes(&mut cursor, 0, scale_tx, trees, &mut commands)?;
    if has_scale {
        scale_device_filters(&mut commands, scale_f32);
    }
    DisplayScene::new(scene_w, scene_h, background, commands)
        .map_err(|err| PaintError::Raster(err.to_string()))
}

fn scale_device_filters(commands: &mut [DisplayCommand], scale_f32: f32) {
    for command in commands {
        match command {
            DisplayCommand::EndLayer { filter, .. }
            | DisplayCommand::EndBlendLayer { filter, .. } => {
                scale_layer_filter(filter, scale_f32);
            }
            DisplayCommand::BackdropFilter { filters, .. } => {
                for filter in filters {
                    scale_layer_filter(filter, scale_f32);
                }
            }
            _ => {}
        }
    }
}

fn scale_layer_filter(filter: &mut LayerFilter, scale_f32: f32) {
    match filter {
        LayerFilter::Blur { radius } => *radius *= scale_f32,
        LayerFilter::DropShadow { dx, dy, blur, .. } => {
            *dx *= scale_f32;
            *dy *= scale_f32;
            *blur *= scale_f32;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_single_3d_item(
    orig_idx: usize,
    item: &DisplayItem,
    scale_f32: f32,
    opacity: f32,
    clip: Option<Rect>,
    scene_w: u32,
    scene_h: u32,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let world = trees.transforms.to_root_3d(item.transform)?;
    if crate::lower_3d::is_culled_backface(item, trees) {
        return Ok(());
    }
    let transfers = direct_transfers(trees, item.effect, layers)?;
    let poly = crate::lower_3d::item_local_rect(item)
        .map_or_else(Vec::new, |r| crate::lower_3d::rect_poly_3d(r, world));
    let scene_item = crate::lower_3d::SceneItem3d {
        orig_idx,
        item,
        world,
        scale_f32,
        opacity,
        clip,
        transfers,
        poly,
        split: false,
    };
    crate::lower_3d::lower_item_3d(&scene_item, scene_w, scene_h, text, commands)
}

#[allow(clippy::too_many_arguments)]
fn lower_preserve_3d_run(
    display_list: &DisplayList,
    start: usize,
    ctx_root: crate::properties::TransformNodeId,
    scale_f32: f32,
    has_scale: bool,
    scale_tx: AffineTransform,
    scene_w: u32,
    scene_h: u32,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    caches: &mut LowerCaches,
    cursor: &mut LayerCursor,
    last_scope: &mut Option<(EffectNodeId, Option<ClipNodeId>)>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<usize, PaintError> {
    let mut end = start + 1;
    while end < display_list.items.len() {
        if crate::lower_3d::item_context_root(&display_list.items[end], trees)? == Some(ctx_root) {
            end += 1;
        } else {
            break;
        }
    }
    let mut batch = Vec::with_capacity(end - start);
    for (offset, entry) in display_list.items[start..end].iter().enumerate() {
        if caches.root_opacity(trees, entry.effect)? == 0.0 {
            continue;
        }
        let world = trees.transforms.context_depth_matrix(entry.transform)?;
        if crate::lower_3d::is_culled_backface(entry, trees) {
            continue;
        }
        let resolved_clip = caches.resolved_clip(entry, trees, has_scale, scale_tx)?;
        let item_clip = if resolved_clip.complex.is_empty() {
            resolved_clip.rect
        } else {
            None
        };
        let opacity = caches.baked_opacity(trees, entry.effect, layers)?;
        let transfers = direct_transfers(trees, entry.effect, layers)?;
        let poly = crate::lower_3d::item_local_rect(entry)
            .map_or_else(Vec::new, |r| crate::lower_3d::rect_poly_3d(r, world));
        batch.push(crate::lower_3d::SceneItem3d {
            orig_idx: start + offset,
            item: entry,
            world,
            scale_f32,
            opacity,
            clip: item_clip,
            transfers,
            poly,
            split: false,
        });
    }
    let sorted = crate::lower_3d::sort_and_split_preserve_3d(batch);
    for scene_item in &sorted {
        let _ = sync_item_scope(
            scene_item.item,
            has_scale,
            scale_tx,
            trees,
            layers,
            caches,
            cursor,
            last_scope,
            commands,
        )?;
        crate::lower_3d::lower_item_3d(scene_item, scene_w, scene_h, text, commands)?;
    }
    Ok(end)
}

#[allow(clippy::too_many_arguments)]
fn sync_item_scope(
    item: &DisplayItem,
    has_scale: bool,
    scale_tx: AffineTransform,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    caches: &mut LowerCaches,
    cursor: &mut LayerCursor,
    last_scope: &mut Option<(EffectNodeId, Option<ClipNodeId>)>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<Arc<ResolvedClip>, PaintError> {
    let resolved_clip = caches.resolved_clip(item, trees, has_scale, scale_tx)?;
    let scope_key = (item.effect, item.clip);
    if *last_scope != Some(scope_key) {
        sync_scopes(
            cursor,
            item.effect,
            &resolved_clip.complex,
            resolved_clip.rect,
            scale_tx,
            trees,
            layers,
            commands,
        )?;
        *last_scope = Some(scope_key);
    }
    Ok(resolved_clip)
}

#[derive(Clone, PartialEq)]
enum OpenScope {
    Effect(EffectNodeId),
    Clip {
        id: ClipNodeId,
        path: Path,
        fill_rule: FillRule,
        outer_rect: Option<Rect>,
    },
}

#[derive(Default)]
struct LayerCursor {
    stack: Vec<OpenScope>,
    closed_effects: HashSet<EffectNodeId>,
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

    // Spec: CSS Text Decoration 4 §4 — shadows paint in reverse declaration
    // order behind the glyphs and decorations.
    for shadow in run.shadows.iter().rev() {
        lower_text_shadow(
            run, shadow, face_key, paint, transform, clip, text, commands,
        )?;
    }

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
        let run_color = tone(run.color, paint);
        let mut placements = Vec::with_capacity(run.glyphs.len());
        for glyph in &run.glyphs {
            // A cluster the face does not cover was kept by layout with the missing
            // sentinel. It draws nothing: substitution is forbidden.
            if glyph.missing || glyph.glyph_id == u32::MAX {
                continue;
            }
            let origin = transform.transform_point(Point {
                x: glyph.x,
                y: glyph.y,
            });
            let mut color_cmds = Vec::new();
            if text.lower_color_glyph(
                face_key,
                glyph.glyph_id,
                run.face.size_px,
                origin,
                transform,
                run_color,
                clip,
                &mut color_cmds,
            )? {
                if !placements.is_empty() {
                    commands.push(DisplayCommand::GlyphRun {
                        glyphs: std::mem::take(&mut placements),
                        color: run_color,
                        clip,
                    });
                }
                commands.extend(color_cmds);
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
            placements.push(GlyphPlacement {
                mask,
                x: origin.x,
                y: origin.y,
            });
        }
        if !placements.is_empty() {
            commands.push(DisplayCommand::GlyphRun {
                glyphs: placements,
                color: run_color,
                clip,
            });
        }
    } else {
        lower_glyph_outlines(run, face_key, paint, transform, clip, text, commands)?;
    }

    lower_decorations(run, face_key, paint, transform, clip, text, commands)?;
    if let Some(emphasis) = run.emphasis.as_ref() {
        lower_text_emphasis(run, emphasis, paint, transform, clip, commands);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_plain_glyph_run(
    run: &GlyphRun,
    face_key: u32,
    base_color: LinearColor,
    offset: (f32, f32),
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let device_ppem = run.face.size_px * transform.a;
    if !device_ppem.is_finite() || device_ppem <= 0.0 {
        return Ok(());
    }
    let mut placements = Vec::with_capacity(run.glyphs.len());
    for glyph in &run.glyphs {
        if glyph.missing || glyph.glyph_id == u32::MAX {
            continue;
        }
        let Some(mask) = text.glyph_mask(face_key, glyph.glyph_id, device_ppem)? else {
            continue;
        };
        if mask.is_empty() {
            continue;
        }
        let origin = transform.transform_point(Point {
            x: glyph.x + offset.0,
            y: glyph.y + offset.1,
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
            color: tone(base_color, paint),
            clip,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn lower_text_shadow(
    run: &GlyphRun,
    shadow: &crate::TextShadow,
    face_key: u32,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let plain = is_axis_aligned(transform)
        && transform.a > 0.0
        && transform.a.to_bits() == transform.d.to_bits();
    let scale = (transform.a * transform.a + transform.b * transform.b).sqrt();
    let sigma = (shadow.blur_radius * 0.5 * scale).max(0.0);
    let blurred = sigma >= 0.5;
    if blurred {
        commands.push(DisplayCommand::BeginLayer);
    }
    let shifted_run = GlyphRun {
        bounds: Rect {
            x0: run.bounds.x0 + shadow.offset_x,
            y0: run.bounds.y0 + shadow.offset_y,
            x1: run.bounds.x1 + shadow.offset_x,
            y1: run.bounds.y1 + shadow.offset_y,
        },
        face: run.face.clone(),
        color: shadow.color,
        baseline: run.baseline + shadow.offset_y,
        glyphs: if plain {
            Vec::new()
        } else {
            run.glyphs
                .iter()
                .map(|g| crate::ShapedGlyph {
                    x: g.x + shadow.offset_x,
                    y: g.y + shadow.offset_y,
                    ..*g
                })
                .collect()
        },
        decorations: run
            .decorations
            .iter()
            .filter(|d| !matches!(d.line, TextDecorationLine::LineThrough))
            .map(|d| TextDecoration {
                color: shadow.color,
                ..d.clone()
            })
            .collect(),
        shadows: Vec::new(),
        emphasis: None,
    };
    if plain {
        emit_plain_glyph_run(
            run,
            face_key,
            shadow.color,
            (shadow.offset_x, shadow.offset_y),
            paint,
            transform,
            clip,
            text,
            commands,
        )?;
    } else {
        lower_glyph_outlines(
            &shifted_run,
            face_key,
            paint,
            transform,
            clip,
            text,
            commands,
        )?;
    }
    lower_decorations(
        &shifted_run,
        face_key,
        paint,
        transform,
        clip,
        text,
        commands,
    )?;
    if blurred {
        commands.push(DisplayCommand::EndLayer {
            opacity: 1.0,
            filter: LayerFilter::Blur { radius: sigma },
        });
    }
    Ok(())
}

fn lower_text_emphasis(
    run: &GlyphRun,
    emphasis: &crate::TextEmphasis,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    let crate::TextEmphasisMark::Shape { fill, shape } = emphasis.mark else {
        return;
    };
    let size = (run.face.size_px * 0.5).max(1.0);
    let r = size * 0.5;
    let cy = if emphasis.over {
        emphasis.content_top - r - 1.0
    } else {
        emphasis.content_bottom + r + 1.0
    };
    let color = tone(emphasis.color, paint);
    let open = fill == crate::TextEmphasisFill::Open;
    for &cx in &emphasis.centers_x {
        if !cx.is_finite() || !cy.is_finite() {
            continue;
        }
        let Some(path) = build_emphasis_shape_path(shape, open, cx, cy, r, transform) else {
            continue;
        };
        commands.push(DisplayCommand::FillPath {
            path,
            fill_rule: FillRule::EvenOdd,
            color,
            clip,
        });
    }
}

fn add_emphasis_polygon(builder: &mut ae_raster::PathBuilder, points: &[Point]) -> Option<()> {
    let first = points.first()?;
    builder.move_to(first.x, first.y).ok()?;
    for point in points.iter().skip(1) {
        builder.line_to(point.x, point.y).ok()?;
    }
    builder.close();
    Some(())
}

fn build_emphasis_shape_path(
    shape: crate::TextEmphasisShape,
    open: bool,
    cx: f32,
    cy: f32,
    radius: f32,
    transform: AffineTransform,
) -> Option<Path> {
    let mut builder = Path::builder();
    let pt = |ox: f32, oy: f32| {
        transform.transform_point(Point {
            x: cx + ox,
            y: cy + oy,
        })
    };
    let add_circle = |path_builder: &mut ae_raster::PathBuilder, rad: f32| -> Option<()> {
        let kappa = rad * 0.552_284_8;
        let p0 = pt(rad, 0.0);
        let p1 = pt(0.0, rad);
        let p2 = pt(-rad, 0.0);
        let p3 = pt(0.0, -rad);
        let c0 = pt(rad, kappa);
        let c1 = pt(kappa, rad);
        let c2 = pt(-kappa, rad);
        let c3 = pt(-rad, kappa);
        let c4 = pt(-rad, -kappa);
        let c5 = pt(-kappa, -rad);
        let c6 = pt(kappa, -rad);
        let c7 = pt(rad, -kappa);
        path_builder.move_to(p0.x, p0.y).ok()?;
        path_builder
            .cubic_to(c0.x, c0.y, c1.x, c1.y, p1.x, p1.y)
            .ok()?;
        path_builder
            .cubic_to(c2.x, c2.y, c3.x, c3.y, p2.x, p2.y)
            .ok()?;
        path_builder
            .cubic_to(c4.x, c4.y, c5.x, c5.y, p3.x, p3.y)
            .ok()?;
        path_builder
            .cubic_to(c6.x, c6.y, c7.x, c7.y, p0.x, p0.y)
            .ok()?;
        path_builder.close();
        Some(())
    };
    let stroke = (radius * 0.25).max(0.6);
    match shape {
        crate::TextEmphasisShape::Dot => {
            let dot_r = (radius * 0.5).max(0.75);
            add_circle(&mut builder, dot_r)?;
            if open && dot_r > stroke {
                add_circle(&mut builder, dot_r - stroke)?;
            }
        }
        crate::TextEmphasisShape::Circle => {
            add_circle(&mut builder, radius)?;
            if open && radius > stroke {
                add_circle(&mut builder, radius - stroke)?;
            }
        }
        crate::TextEmphasisShape::DoubleCircle => {
            add_circle(&mut builder, radius)?;
            add_circle(&mut builder, (radius * 0.72).max(0.5))?;
            add_circle(&mut builder, (radius * 0.45).max(0.3))?;
            if open {
                add_circle(&mut builder, (radius * 0.2).max(0.15))?;
            }
        }
        crate::TextEmphasisShape::Triangle => {
            let outer = [
                pt(0.0, -radius),
                pt(radius * 0.9, radius * 0.8),
                pt(-radius * 0.9, radius * 0.8),
            ];
            add_emphasis_polygon(&mut builder, &outer)?;
            if open {
                let inset = 0.58;
                let inner = [
                    pt(0.0, -radius * inset),
                    pt(radius * 0.9 * inset, radius * 0.8 * inset),
                    pt(-radius * 0.9 * inset, radius * 0.8 * inset),
                ];
                add_emphasis_polygon(&mut builder, &inner)?;
            }
        }
        crate::TextEmphasisShape::Sesame => {
            let half_w = radius * 0.45;
            let outer = [
                pt(-half_w, -radius * 0.9),
                pt(half_w * 0.5, -radius * 0.25),
                pt(half_w, radius * 0.9),
                pt(-half_w * 0.5, radius * 0.25),
            ];
            add_emphasis_polygon(&mut builder, &outer)?;
            if open {
                let inset = 0.55;
                let inner = [
                    pt(-half_w * inset, -radius * 0.9 * inset),
                    pt(half_w * 0.5 * inset, -radius * 0.25 * inset),
                    pt(half_w * inset, radius * 0.9 * inset),
                    pt(-half_w * 0.5 * inset, radius * 0.25 * inset),
                ];
                add_emphasis_polygon(&mut builder, &inner)?;
            }
        }
    }
    Some(builder.finish())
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
    let run_color = tone(run.color, paint);
    for glyph in &run.glyphs {
        if glyph.missing || glyph.glyph_id == u32::MAX {
            continue;
        }
        let origin = transform.transform_point(Point {
            x: glyph.x,
            y: glyph.y,
        });
        let mut color_cmds = Vec::new();
        if text.lower_color_glyph(
            face_key,
            glyph.glyph_id,
            run.face.size_px,
            origin,
            transform,
            run_color,
            clip,
            &mut color_cmds,
        )? {
            if painted {
                commands.push(DisplayCommand::FillPath {
                    path: builder.finish(),
                    fill_rule: FillRule::NonZero,
                    color: run_color,
                    clip,
                });
                builder = Path::builder();
                painted = false;
            }
            commands.extend(color_cmds);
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

pub(crate) fn isolation_layers(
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
    if node.blend_mode != ae_raster::BlendMode::Normal || node.mask_id.is_some() {
        return true;
    }
    match node.filter {
        // Blur and drop-shadow must see children already composited.
        FilterEffect::Blur { .. } | FilterEffect::DropShadow { .. } => count > 0,
        // One paint item can take a color transfer on its own color.
        // Several items must be composited before the transfer, so they need a layer.
        FilterEffect::Invert { .. }
        | FilterEffect::Grayscale { .. }
        | FilterEffect::Brightness { .. }
        | FilterEffect::Contrast { .. }
        | FilterEffect::Saturate { .. }
        | FilterEffect::Sepia { .. }
        | FilterEffect::HueRotate { .. }
        | FilterEffect::Opacity { .. } => count > 1,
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

#[allow(clippy::too_many_arguments)]
fn sync_scopes(
    cursor: &mut LayerCursor,
    effect: EffectNodeId,
    complex_clips: &[(ClipNodeId, Path, FillRule)],
    outer_rect: Option<Rect>,
    scale_tx: AffineTransform,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let mut wanted = Vec::new();
    for id in trees.effects.chain_ids_to_root(effect)? {
        if layers.contains(&id) {
            wanted.push(OpenScope::Effect(id));
        }
    }
    for (idx, (clip_id, path, fill_rule)) in complex_clips.iter().enumerate() {
        wanted.push(OpenScope::Clip {
            id: *clip_id,
            path: path.clone(),
            fill_rule: *fill_rule,
            outer_rect: if idx == 0 { outer_rect } else { None },
        });
    }
    let keep = cursor
        .stack
        .iter()
        .zip(wanted.iter())
        .take_while(|(open, next)| open == next)
        .count();
    close_scopes(cursor, keep, scale_tx, trees, commands)?;
    for scope in wanted.into_iter().skip(cursor.stack.len()) {
        match &scope {
            OpenScope::Effect(id) => {
                if cursor.closed_effects.contains(id) {
                    return Err(PaintError::Validation(format!(
                        "opacity or filter group {} is not a contiguous paint range",
                        id.0
                    )));
                }
                commands.push(DisplayCommand::BeginLayer);
            }
            OpenScope::Clip { .. } => {
                commands.push(DisplayCommand::BeginClipLayer);
            }
        }
        cursor.stack.push(scope);
    }
    Ok(())
}

fn close_scopes(
    cursor: &mut LayerCursor,
    keep: usize,
    scale_tx: AffineTransform,
    trees: &PaintPropertyTrees,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    while cursor.stack.len() > keep {
        let Some(scope) = cursor.stack.pop() else {
            break;
        };
        match scope {
            OpenScope::Effect(id) => {
                cursor.closed_effects.insert(id);
                let node = trees.effects.node(id)?;
                if let Some(mask_id) = node.mask_id
                    && let Some(mask) = trees.effects.mask(mask_id)
                {
                    commands.push(DisplayCommand::BeginAlphaMask);
                    commands.push(DisplayCommand::Image {
                        rect: scale_tx.transform_rect_bounds(mask.rect),
                        image: Arc::clone(&mask.image),
                        opacity: 1.0,
                        clip: None,
                    });
                    commands.push(DisplayCommand::EndAlphaMask);
                }
                if node.blend_mode == ae_raster::BlendMode::Normal {
                    commands.push(DisplayCommand::EndLayer {
                        opacity: node.opacity,
                        filter: raster_filter(node.filter),
                    });
                } else {
                    commands.push(DisplayCommand::EndBlendLayer {
                        opacity: node.opacity,
                        filter: raster_filter(node.filter),
                        blend_mode: node.blend_mode,
                    });
                }
            }
            OpenScope::Clip {
                path,
                fill_rule,
                outer_rect,
                ..
            } => {
                commands.push(DisplayCommand::EndClipLayer {
                    path,
                    fill_rule,
                    clip: outer_rect,
                });
            }
        }
    }
    Ok(())
}

fn raster_filter(filter: FilterEffect) -> LayerFilter {
    match filter {
        FilterEffect::None => LayerFilter::None,
        FilterEffect::Invert { amount } => LayerFilter::Invert { amount },
        FilterEffect::Grayscale { amount } => LayerFilter::Grayscale { amount },
        FilterEffect::Blur { radius } => LayerFilter::Blur { radius },
        FilterEffect::Brightness { amount } => LayerFilter::Brightness { amount },
        FilterEffect::Contrast { amount } => LayerFilter::Contrast { amount },
        FilterEffect::Saturate { amount } => LayerFilter::Saturate { amount },
        FilterEffect::Sepia { amount } => LayerFilter::Sepia { amount },
        FilterEffect::HueRotate { degrees } => LayerFilter::HueRotate { degrees },
        FilterEffect::Opacity { amount } => LayerFilter::Opacity { amount },
        FilterEffect::DropShadow {
            dx,
            dy,
            blur,
            color,
        } => LayerFilter::DropShadow {
            dx,
            dy,
            blur,
            color,
        },
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ColorTransfer {
    Invert(f32),
    Grayscale(f32),
    Brightness(f32),
    Contrast(f32),
    Saturate(f32),
    Sepia(f32),
    HueRotate(f32),
    Opacity(f32),
}

impl ColorTransfer {
    fn layer_filter(self) -> LayerFilter {
        match self {
            Self::Invert(amount) => LayerFilter::Invert { amount },
            Self::Grayscale(amount) => LayerFilter::Grayscale { amount },
            Self::Brightness(amount) => LayerFilter::Brightness { amount },
            Self::Contrast(amount) => LayerFilter::Contrast { amount },
            Self::Saturate(amount) => LayerFilter::Saturate { amount },
            Self::Sepia(amount) => LayerFilter::Sepia { amount },
            Self::HueRotate(degrees) => LayerFilter::HueRotate { degrees },
            Self::Opacity(amount) => LayerFilter::Opacity { amount },
        }
    }
}

/// Opacity and single-item color transfers applied to one item's own color.
#[derive(Clone, Copy)]
pub(crate) struct DirectPaint<'a> {
    pub(crate) opacity: f32,
    pub(crate) transfers: &'a [ColorTransfer],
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
            FilterEffect::Brightness { amount } if amount != 1.0 => {
                transfers.push(ColorTransfer::Brightness(amount));
            }
            FilterEffect::Contrast { amount } if amount != 1.0 => {
                transfers.push(ColorTransfer::Contrast(amount));
            }
            FilterEffect::Saturate { amount } if amount != 1.0 => {
                transfers.push(ColorTransfer::Saturate(amount));
            }
            FilterEffect::Sepia { amount } if amount != 0.0 => {
                transfers.push(ColorTransfer::Sepia(amount));
            }
            FilterEffect::HueRotate { degrees } if degrees != 0.0 => {
                transfers.push(ColorTransfer::HueRotate(degrees));
            }
            FilterEffect::Opacity { amount } if amount != 1.0 => {
                transfers.push(ColorTransfer::Opacity(amount));
            }
            _ => {}
        }
    }
    Ok(transfers)
}

pub(crate) fn transfer_color(mut color: LinearColor, transfers: &[ColorTransfer]) -> LinearColor {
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
            ColorTransfer::Brightness(amount) => {
                let (r, g, b) = ae_raster::color::brightness_rgb(color.r, color.g, color.b, amount);
                color.r = r;
                color.g = g;
                color.b = b;
            }
            ColorTransfer::Contrast(amount) => {
                let (r, g, b) = ae_raster::color::contrast_rgb(color.r, color.g, color.b, amount);
                color.r = r;
                color.g = g;
                color.b = b;
            }
            ColorTransfer::Saturate(amount) => {
                let (r, g, b) = ae_raster::color::saturate_rgb(color.r, color.g, color.b, amount);
                color.r = r;
                color.g = g;
                color.b = b;
            }
            ColorTransfer::Sepia(amount) => {
                let (r, g, b) = ae_raster::color::sepia_rgb(color.r, color.g, color.b, amount);
                color.r = r;
                color.g = g;
                color.b = b;
            }
            ColorTransfer::HueRotate(degrees) => {
                let (r, g, b) =
                    ae_raster::color::hue_rotate_rgb(color.r, color.g, color.b, degrees);
                color.r = r;
                color.g = g;
                color.b = b;
            }
            ColorTransfer::Opacity(amount) => {
                color.a *= amount.clamp(0.0, 1.0);
            }
        }
    }
    color
}

fn tone(color: LinearColor, paint: DirectPaint<'_>) -> LinearColor {
    scale_opacity(transfer_color(color, paint.transfers), paint.opacity)
}

#[allow(clippy::too_many_arguments)]
fn push_item(
    item: &DisplayItem,
    device_scale: f32,
    opacity: f32,
    clip: Option<Rect>,
    trees: &PaintPropertyTrees,
    layers: &HashSet<EffectNodeId>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let raw_transform = trees.item_transform(item)?;
    let transform = if (device_scale - 1.0).abs() > f32::EPSILON {
        AffineTransform::new(
            device_scale * raw_transform.a,
            device_scale * raw_transform.b,
            device_scale * raw_transform.c,
            device_scale * raw_transform.d,
            device_scale * raw_transform.e,
            device_scale * raw_transform.f,
        )
        .map_err(|err| PaintError::Raster(err.to_string()))?
    } else {
        raw_transform
    };
    let transfers = direct_transfers(trees, item.effect, layers)?;
    lower_item_kind(
        &item.kind, &transfers, opacity, transform, clip, text, commands,
    )
}

fn lower_item_kind(
    kind: &DisplayItemKind,
    transfers: &[ColorTransfer],
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let paint = DirectPaint { opacity, transfers };
    match kind {
        DisplayItemKind::SolidRect { rect, color } => {
            lower_solid_rect(
                *rect,
                transfer_color(*color, transfers),
                opacity,
                transform,
                clip,
                commands,
            )?;
        }
        DisplayItemKind::LinearGradientRect { rect, gradient } => {
            let mut gradient = *gradient;
            gradient.start_color = transfer_color(gradient.start_color, transfers);
            gradient.end_color = transfer_color(gradient.end_color, transfers);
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
        DisplayItemKind::FillGradient {
            path,
            fill_rule,
            kind,
            stops,
            repeating,
            space,
        } => lower_fill_gradient(
            path, *fill_rule, *kind, stops, *repeating, *space, paint, transform, clip, commands,
        ),
        DisplayItemKind::BackdropFilter {
            rect,
            mask,
            filters,
        } => {
            lower_backdrop_filter(*rect, mask.as_ref(), filters, transform, clip, commands)?;
        }
        DisplayItemKind::GlyphRun(run) => {
            lower_glyph_run(run, paint, transform, clip, text, commands)?;
        }
        DisplayItemKind::RepeatedImage { rect, tile } => {
            lower_repeated_image_item(*rect, tile, transfers, opacity, transform, clip, commands);
        }
        DisplayItemKind::Image(tile) => {
            lower_image_item(tile, transfers, opacity, transform, clip, commands);
        }
        DisplayItemKind::ClippedTextBackground { layers, mask } => {
            lower_clipped_text_background(
                layers, mask, transfers, opacity, transform, clip, text, commands,
            )?;
        }
        DisplayItemKind::AlphaMaskedGroup {
            layers,
            mask_layers,
            ..
        } => {
            lower_alpha_masked_group(
                layers,
                mask_layers,
                transfers,
                opacity,
                transform,
                clip,
                text,
                commands,
            )?;
        }
    }
    Ok(())
}

fn lower_repeated_image_item(
    rect: Rect,
    tile: &crate::display::ImageTile,
    transfers: &[ColorTransfer],
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    let dest = transform.transform_rect_bounds(rect);
    let tile_rect = transform.transform_rect_bounds(tile.rect);
    // Spec: CSS Transforms 1 §2 & CSS Backgrounds 3 §3.9 — a singular
    // transform (e.g. `scale(0)`) or empty painting area / tile draws
    // nothing instead of emitting an invalid zero-sized raster tile.
    if dest.is_empty()
        || tile_rect.is_empty()
        || !tile_rect.width().is_finite()
        || !tile_rect.height().is_finite()
    {
        return;
    }
    for _ in transfers {
        commands.push(DisplayCommand::BeginLayer);
    }
    let item_opacity = if transfers.is_empty() { opacity } else { 1.0 };
    commands.push(DisplayCommand::RepeatedImage {
        rect: dest,
        tile: tile_rect,
        image: Arc::clone(&tile.image),
        opacity: item_opacity,
        clip,
    });
    for (idx, transfer) in transfers.iter().enumerate() {
        let layer_opacity = if idx + 1 == transfers.len() {
            opacity
        } else {
            1.0
        };
        commands.push(DisplayCommand::EndLayer {
            opacity: layer_opacity,
            filter: transfer.layer_filter(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_alpha_masked_group(
    layers: &[DisplayItemKind],
    mask_layers: &[DisplayItemKind],
    transfers: &[ColorTransfer],
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    for _ in transfers {
        commands.push(DisplayCommand::BeginLayer);
    }
    commands.push(DisplayCommand::BeginLayer);
    for layer in layers {
        lower_item_kind(layer, &[], 1.0, transform, clip, text, commands)?;
    }
    commands.push(DisplayCommand::BeginAlphaMask);
    for mask_layer in mask_layers {
        lower_item_kind(mask_layer, &[], 1.0, transform, clip, text, commands)?;
    }
    commands.push(DisplayCommand::EndAlphaMask);
    let inner_opacity = if transfers.is_empty() { opacity } else { 1.0 };
    commands.push(DisplayCommand::EndLayer {
        opacity: inner_opacity,
        filter: LayerFilter::None,
    });
    for (idx, transfer) in transfers.iter().enumerate() {
        let layer_opacity = if idx + 1 == transfers.len() {
            opacity
        } else {
            1.0
        };
        commands.push(DisplayCommand::EndLayer {
            opacity: layer_opacity,
            filter: transfer.layer_filter(),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn lower_clipped_text_background(
    layers: &[DisplayItemKind],
    mask: &GlyphRun,
    transfers: &[ColorTransfer],
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    text: &mut dyn TextProvider,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    for _ in transfers {
        commands.push(DisplayCommand::BeginLayer);
    }
    commands.push(DisplayCommand::BeginLayer);
    for layer in layers {
        lower_item_kind(layer, &[], 1.0, transform, clip, text, commands)?;
    }
    commands.push(DisplayCommand::BeginAlphaMask);
    let mut alpha_mask = mask.clone();
    alpha_mask.color = LinearColor::WHITE;
    alpha_mask.decorations.clear();
    lower_glyph_run(
        &alpha_mask,
        DirectPaint {
            opacity: 1.0,
            transfers: &[],
        },
        transform,
        clip,
        text,
        commands,
    )?;
    commands.push(DisplayCommand::EndAlphaMask);
    let inner_opacity = if transfers.is_empty() { opacity } else { 1.0 };
    commands.push(DisplayCommand::EndLayer {
        opacity: inner_opacity,
        filter: LayerFilter::None,
    });
    for (idx, transfer) in transfers.iter().enumerate() {
        let layer_opacity = if idx + 1 == transfers.len() {
            opacity
        } else {
            1.0
        };
        commands.push(DisplayCommand::EndLayer {
            opacity: layer_opacity,
            filter: transfer.layer_filter(),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn lower_fill_gradient(
    path: &Path,
    fill_rule: FillRule,
    kind: GradientKind,
    stops: &[ae_raster::GradientStop],
    repeating: bool,
    space: ae_raster::GradientSpace,
    paint: DirectPaint<'_>,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    let transformed_kind = match kind {
        GradientKind::Linear { x0, y0, x1, y1 } => {
            let p0 = transform.transform_point(Point { x: x0, y: y0 });
            let p1 = transform.transform_point(Point { x: x1, y: y1 });
            GradientKind::Linear {
                x0: p0.x,
                y0: p0.y,
                x1: p1.x,
                y1: p1.y,
            }
        }
        GradientKind::Radial { cx, cy, rx, ry } => {
            let c = transform.transform_point(Point { x: cx, y: cy });
            let sx = (transform.a * transform.a + transform.b * transform.b).sqrt();
            let sy = (transform.c * transform.c + transform.d * transform.d).sqrt();
            GradientKind::Radial {
                cx: c.x,
                cy: c.y,
                rx: rx * sx,
                ry: ry * sy,
            }
        }
        GradientKind::Conic { cx, cy, angle_rad } => {
            let c = transform.transform_point(Point { x: cx, y: cy });
            GradientKind::Conic {
                cx: c.x,
                cy: c.y,
                angle_rad,
            }
        }
    };
    let transformed_stops = stops
        .iter()
        .map(|stop| ae_raster::GradientStop {
            offset: stop.offset,
            color: tone(stop.color, paint),
        })
        .collect();
    commands.push(DisplayCommand::FillGradient {
        path: path.transformed(transform),
        fill_rule,
        kind: transformed_kind,
        stops: transformed_stops,
        repeating,
        space,
        clip,
    });
}

fn lower_backdrop_filter(
    rect: Rect,
    mask: Option<&Path>,
    filters: &[LayerFilter],
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) -> Result<(), PaintError> {
    let (bounds, transformed_mask) = if let Some(path) = mask {
        let p = path.transformed(transform);
        let bounds = p.control_bounds().unwrap_or(rect);
        (bounds, Some(p))
    } else if is_axis_aligned(transform) {
        (transform.transform_rect_bounds(rect), None)
    } else {
        let quad = rect_quad_path(rect, transform)?;
        let bounds = quad.control_bounds().unwrap_or(rect);
        (bounds, Some(quad))
    };
    commands.push(DisplayCommand::BackdropFilter {
        rect: bounds,
        mask: transformed_mask,
        filters: filters.to_vec(),
        clip,
    });
    Ok(())
}

fn lower_image_item(
    tile: &crate::display::ImageTile,
    transfers: &[ColorTransfer],
    opacity: f32,
    transform: AffineTransform,
    clip: Option<Rect>,
    commands: &mut Vec<DisplayCommand>,
) {
    let rect = if is_axis_aligned(transform) {
        transform.transform_rect_bounds(tile.rect)
    } else {
        let mut bounds = transform.transform_rect_bounds(tile.rect);
        bounds.x0 = bounds.x0.floor();
        bounds.y0 = bounds.y0.floor();
        bounds.x1 = bounds.x1.ceil();
        bounds.y1 = bounds.y1.ceil();
        bounds
    };
    if rect.is_empty() || !rect.width().is_finite() || !rect.height().is_finite() {
        return;
    }
    for _ in transfers {
        commands.push(DisplayCommand::BeginLayer);
    }
    let item_opacity = if transfers.is_empty() { opacity } else { 1.0 };
    commands.push(DisplayCommand::Image {
        rect,
        image: Arc::clone(&tile.image),
        opacity: item_opacity,
        clip,
    });
    for (idx, transfer) in transfers.iter().enumerate() {
        let layer_opacity = if idx + 1 == transfers.len() {
            opacity
        } else {
            1.0
        };
        commands.push(DisplayCommand::EndLayer {
            opacity: layer_opacity,
            filter: transfer.layer_filter(),
        });
    }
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
    let p0 = transform.transform_point(ae_raster::Point {
        x: gradient.x0,
        y: gradient.y0,
    });
    let p1 = transform.transform_point(ae_raster::Point {
        x: gradient.x1,
        y: gradient.y1,
    });
    let start_color = scale_opacity(gradient.start_color, opacity);
    let end_color = scale_opacity(gradient.end_color, opacity);
    if !is_axis_aligned(transform) {
        // Spec: CSS Transforms 1 §5 & CSS Images 3 §3.2 — lower rotated or
        // skewed linear-gradient rectangles as a gradient-filled transformed quad.
        let path = rect_quad_path(rect, transform)?;
        let space = match gradient.interpolation {
            ae_raster::ColorSpace::Srgb => ae_raster::GradientSpace::Srgb,
            ae_raster::ColorSpace::LinearSrgb | ae_raster::ColorSpace::DisplayP3 => {
                ae_raster::GradientSpace::LinearSrgb
            }
        };
        commands.push(DisplayCommand::FillGradient {
            path,
            fill_rule: FillRule::NonZero,
            kind: GradientKind::Linear {
                x0: p0.x,
                y0: p0.y,
                x1: p1.x,
                y1: p1.y,
            },
            stops: vec![
                ae_raster::GradientStop {
                    offset: gradient.start_pos,
                    color: start_color,
                },
                ae_raster::GradientStop {
                    offset: gradient.end_pos,
                    color: end_color,
                },
            ],
            repeating: false,
            space,
            clip,
        });
        return Ok(());
    }
    let mut gradient = gradient;
    gradient.x0 = p0.x;
    gradient.y0 = p0.y;
    gradient.x1 = p1.x;
    gradient.y1 = p1.y;
    gradient.start_color = start_color;
    gradient.end_color = end_color;
    commands.push(DisplayCommand::LinearGradientRect {
        rect: transform.transform_rect_bounds(rect),
        gradient,
        clip,
    });
    Ok(())
}

struct ResolvedClip {
    rect: Option<Rect>,
    complex: Vec<(ClipNodeId, Path, FillRule)>,
}

fn rect_quad_path(rect: Rect, transform: AffineTransform) -> Result<Path, PaintError> {
    let mut builder = Path::builder();
    let points = [
        transform.transform_point(Point {
            x: rect.x0,
            y: rect.y0,
        }),
        transform.transform_point(Point {
            x: rect.x1,
            y: rect.y0,
        }),
        transform.transform_point(Point {
            x: rect.x1,
            y: rect.y1,
        }),
        transform.transform_point(Point {
            x: rect.x0,
            y: rect.y1,
        }),
    ];
    for (idx, pt) in points.iter().enumerate() {
        let res = if idx == 0 {
            builder.move_to(pt.x, pt.y)
        } else {
            builder.line_to(pt.x, pt.y)
        };
        res.map_err(|err| PaintError::Raster(err.to_string()))?;
    }
    builder.close();
    Ok(builder.finish())
}

fn rounded_rect_clip_path(
    rect: Rect,
    radii: [(f32, f32); 4],
    transform: AffineTransform,
) -> Result<Path, PaintError> {
    const KAPPA: f32 = 0.552_284_8;
    let [(tlx, tly), (trx, try_), (brx, bry), (blx, bly)] = radii;
    let mut builder = Path::builder();
    let x0 = rect.x0;
    let y0 = rect.y0;
    let x1 = rect.x1;
    let y1 = rect.y1;
    let pt = |x: f32, y: f32| transform.transform_point(Point { x, y });
    let start = pt(x0 + tlx, y0);
    builder
        .move_to(start.x, start.y)
        .map_err(|e| PaintError::Raster(e.to_string()))?;
    let p1 = pt(x1 - trx, y0);
    builder
        .line_to(p1.x, p1.y)
        .map_err(|e| PaintError::Raster(e.to_string()))?;
    if trx > 0.0 || try_ > 0.0 {
        let c1 = pt(x1 - trx * (1.0 - KAPPA), y0);
        let c2 = pt(x1, y0 + try_ * (1.0 - KAPPA));
        let end = pt(x1, y0 + try_);
        builder
            .cubic_to(c1.x, c1.y, c2.x, c2.y, end.x, end.y)
            .map_err(|e| PaintError::Raster(e.to_string()))?;
    }
    let p2 = pt(x1, y1 - bry);
    builder
        .line_to(p2.x, p2.y)
        .map_err(|e| PaintError::Raster(e.to_string()))?;
    if brx > 0.0 || bry > 0.0 {
        let c1 = pt(x1, y1 - bry * (1.0 - KAPPA));
        let c2 = pt(x1 - brx * (1.0 - KAPPA), y1);
        let end = pt(x1 - brx, y1);
        builder
            .cubic_to(c1.x, c1.y, c2.x, c2.y, end.x, end.y)
            .map_err(|e| PaintError::Raster(e.to_string()))?;
    }
    let p3 = pt(x0 + blx, y1);
    builder
        .line_to(p3.x, p3.y)
        .map_err(|e| PaintError::Raster(e.to_string()))?;
    if blx > 0.0 || bly > 0.0 {
        let c1 = pt(x0 + blx * (1.0 - KAPPA), y1);
        let c2 = pt(x0, y1 - bly * (1.0 - KAPPA));
        let end = pt(x0, y1 - bly);
        builder
            .cubic_to(c1.x, c1.y, c2.x, c2.y, end.x, end.y)
            .map_err(|e| PaintError::Raster(e.to_string()))?;
    }
    let p4 = pt(x0, y0 + tly);
    builder
        .line_to(p4.x, p4.y)
        .map_err(|e| PaintError::Raster(e.to_string()))?;
    if tlx > 0.0 || tly > 0.0 {
        let c1 = pt(x0, y0 + tly * (1.0 - KAPPA));
        let c2 = pt(x0 + tlx * (1.0 - KAPPA), y0);
        builder
            .cubic_to(c1.x, c1.y, c2.x, c2.y, start.x, start.y)
            .map_err(|e| PaintError::Raster(e.to_string()))?;
    }
    builder.close();
    Ok(builder.finish())
}

fn resolve_clip(
    item: &DisplayItem,
    trees: &PaintPropertyTrees,
) -> Result<ResolvedClip, PaintError> {
    let Some(mut clip_id) = item.clip else {
        return Ok(ResolvedClip {
            rect: None,
            complex: Vec::new(),
        });
    };
    let mut nodes = Vec::new();
    loop {
        let node = trees.clips.node(clip_id)?;
        nodes.push((clip_id, node));
        let Some(parent) = node.parent else {
            break;
        };
        if parent == clip_id {
            return Err(PaintError::Validation(
                "clip tree contains a self-cycle".into(),
            ));
        }
        clip_id = parent;
    }
    nodes.reverse();
    let mut intersection: Option<Rect> = None;
    let mut complex = Vec::new();
    for (id, node) in nodes {
        let transform = trees.transforms.to_root(node.transform)?;
        match node.shape {
            ClipShape::Rect(rect) if is_axis_aligned(transform) => {
                let r = transform.transform_rect_bounds(rect);
                intersection = Some(match intersection {
                    None => r,
                    Some(previous) => previous.intersection(r).unwrap_or(Rect {
                        x0: 0.0,
                        y0: 0.0,
                        x1: 0.0,
                        y1: 0.0,
                    }),
                });
            }
            ClipShape::Rect(rect) => {
                complex.push((id, rect_quad_path(rect, transform)?, FillRule::NonZero));
            }
            ClipShape::RoundedRect { rect, radius } => {
                complex.push((
                    id,
                    rounded_rect_clip_path(rect, [(radius, radius); 4], transform)?,
                    FillRule::NonZero,
                ));
            }
            ClipShape::EllipticalRoundedRect { rect, radii } => {
                complex.push((
                    id,
                    rounded_rect_clip_path(rect, radii, transform)?,
                    FillRule::NonZero,
                ));
            }
            ClipShape::Path {
                id: path_id,
                fill_rule,
            } => {
                let Some(path) = trees.clips.path(path_id) else {
                    return Err(PaintError::Validation(format!(
                        "invalid clip path {path_id}"
                    )));
                };
                complex.push((id, path.transformed(transform), fill_rule));
            }
        }
    }
    Ok(ResolvedClip {
        rect: intersection,
        complex,
    })
}

pub(crate) fn scale_opacity(mut color: LinearColor, opacity: f32) -> LinearColor {
    color.a *= opacity;
    color
}

fn is_axis_aligned(transform: AffineTransform) -> bool {
    transform.b == 0.0 && transform.c == 0.0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ae_base::NodeSlot;
    use ae_raster::{AffineTransform, Image, LinearColor, Rect};

    use crate::display::{
        DisplayItem, DisplayItemKind, DisplayList, ImageTile, PaintPropertyTrees,
    };
    use crate::lower::lower_display_list;
    use crate::properties::{EffectNodeId, ScrollNodeId, TransformNodeId};

    #[test]
    fn repeated_image_under_singular_scale_zero_transform_skips_cleanly() -> Result<(), String> {
        // Spec: CSS Transforms 1 §2 & CSS Backgrounds 3 §3.9 — a `scale(0)`
        // transform collapses a `RepeatedImage` tile to 0 width/height; lowering
        // must skip the empty tile instead of failing raster validation.
        let mut trees = PaintPropertyTrees::new();
        let scale_zero = trees
            .transforms
            .insert(
                TransformNodeId::ROOT,
                AffineTransform {
                    a: 0.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: 0.0,
                },
            )
            .map_err(|err| err.to_string())?;
        let image = Arc::new(Image::new(2, 2, vec![255; 16]).map_err(|err| err.to_string())?);
        let rect = Rect::from_xywh(0.0, 0.0, 40.0, 40.0).map_err(|err| err.to_string())?;
        let tile = ImageTile {
            rect: Rect::from_xywh(0.0, 0.0, 8.0, 8.0).map_err(|err| err.to_string())?,
            image,
        };
        let list = DisplayList {
            items: vec![DisplayItem {
                node: NodeSlot::new(1, 0),
                kind: DisplayItemKind::RepeatedImage { rect, tile },
                transform: scale_zero,
                clip: None,
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            }],
        };
        let scene = lower_display_list(100, 100, LinearColor::WHITE, &list, &trees)
            .map_err(|err| err.to_string())?;
        assert_eq!(scene.commands.len(), 0);
        Ok(())
    }
}
