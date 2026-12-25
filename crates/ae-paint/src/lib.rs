#![forbid(unsafe_code)]

//! `PaintNG` property trees, cached display lists, hit testing, and scene lowering.
//!
//! `ae-paint` records cacheable per-box paint geometry while keeping transforms,
//! clips, effects, and scroll offsets in independent property trees so compositor
//! updates do not force repaint. Lowering produces device-space
//! `ae_raster::DisplayScene` values.
//!
//! Spec: Aux Engine SPEC §13 (`PaintNG` Display Lists & Property Trees).

use std::fmt;

pub mod builder;
pub mod cache;
pub mod display;
pub mod lower;
mod lower_3d;
mod pass;
pub mod properties;
mod surface_3d;

pub use builder::FilteredContent;
pub use builder::decorators::{DecoratedRun, TextDecorators};
pub use builder::effects::{
    AnimatedLocalTransform, AnimatedPropertyHandles, resolve_animated_property_values,
};
pub use builder::text::{
    DecorationMetric, FontFaceId, FontPaletteMode, FontSynthesisFlags, GlyphRun, LineOrientation,
    PropagatedDecorations, ShapedGlyph, TextDecoration, TextDecorationLine, TextDecorationStyle,
    TextDiagnostics, TextEmphasis, TextEmphasisFill, TextEmphasisMark, TextEmphasisShape,
    TextShadow,
};
pub use builder::{
    BuildDiagnostics, DisplayListBuilder, StyleMap, build_display_list, fragment_slot,
    rasterize_svg_draws, rasterize_svg_draws_with_images,
};
pub use cache::{CacheVersion, CachedBoxDisplayItems, DisplayListCache};
pub use display::{
    DisplayItem, DisplayItemKind, DisplayList, HitTestRegion, HitTestResult, HitTestScene,
    ImagePaintStore, ImageTile, PaintPropertyTrees, ScrollContainerInfo, UrlResolver, hit_test,
    ignores_image_orientation, region_visual_rect,
};
pub use lower::{
    DecorationCache, DecorationGeometry, DecorationMetrics, TextProvider, lower_display_list,
    lower_display_list_sharing_lines, lower_display_list_with_text,
    lower_display_list_with_text_scaled,
};
pub use properties::{
    ClipNode, ClipNodeId, ClipShape, ClipTree, EffectNode, EffectNodeId, EffectTree, FilterEffect,
    Matrix4, ScrollNode, ScrollNodeId, ScrollTree, TransformNode, TransformNodeId, TransformTree,
};

/// Errors returned by paint validation, hit testing, and lowering.
#[derive(Debug)]
pub enum PaintError {
    /// Invalid property id, geometry, opacity, or arithmetic.
    Validation(String),
    /// A valid web/paint feature requires a later raster tier; never silently approximated.
    Unsupported(String),
    /// Raster scene validation error.
    Raster(String),
}

impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) => write!(f, "paint validation failed: {message}"),
            Self::Unsupported(message) => write!(f, "paint feature not yet implemented: {message}"),
            Self::Raster(message) => write!(f, "paint raster lowering failed: {message}"),
        }
    }
}

impl std::error::Error for PaintError {}

#[cfg(test)]
mod tests {
    use ae_base::SlotAllocator;
    use ae_raster::{Color, CpuRasterizer, DisplayCommand, DisplayScene, LinearColor, Point, Rect};

    use super::*;

    #[test]
    fn property_trees_compose_transform_effect_and_scroll() -> Result<(), PaintError> {
        let mut transforms = TransformTree::new();
        let parent = transforms.insert(
            TransformNodeId::ROOT,
            ae_raster::AffineTransform::translation(10.0, 2.0),
        )?;
        let child = transforms.insert(parent, ae_raster::AffineTransform::scale(2.0, 2.0))?;
        let world = transforms.to_root(child)?;
        let point = world.transform_point(Point { x: 3.0, y: 4.0 });
        assert_eq!(point, Point { x: 16.0, y: 10.0 });

        let mut effects = EffectTree::new();
        let half = effects.insert(EffectNodeId::ROOT, 0.5, FilterEffect::None)?;
        let quarter = effects.insert(half, 0.5, FilterEffect::None)?;
        assert_eq!(effects.opacity_to_root(quarter)?, 0.25);

        let mut scrolls = ScrollTree::new();
        let scrolled = scrolls.insert(ScrollNodeId::ROOT, Point { x: 4.0, y: 8.0 })?;
        let transform = scrolls.content_transform(scrolled)?;
        assert_eq!(transform.e, -4.0);
        assert_eq!(transform.f, -8.0);
        Ok(())
    }

    #[test]
    fn cache_reuses_node_slot_entries_and_removes_stale_generations() -> Result<(), PaintError> {
        let mut allocator = SlotAllocator::new();
        let slot = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let item = DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0)
                    .map_err(|err| PaintError::Raster(err.to_string()))?,
                color: LinearColor::BLACK,
            },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: EffectNodeId::ROOT,
            scroll: ScrollNodeId::ROOT,
        };
        let mut cache = DisplayListCache::new();
        let first_version = cache.insert(slot, vec![item]);
        assert_eq!(
            cache.get(slot).map(|entry| entry.version),
            Some(first_version)
        );
        assert_eq!(cache.build_display_list(&[slot]).items.len(), 1);
        assert!(cache.invalidate(slot));
        assert!(!cache.invalidate(slot));
        Ok(())
    }

    #[test]
    fn lowering_and_hit_testing_apply_transform_clip_scroll() -> Result<(), PaintError> {
        let mut allocator = SlotAllocator::new();
        let slot = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let mut trees = PaintPropertyTrees::new();
        let transform_id = trees.transforms.insert(
            TransformNodeId::ROOT,
            ae_raster::AffineTransform::translation(10.0, 0.0),
        )?;
        let clip_id = trees.clips.insert(
            None,
            transform_id,
            ClipShape::Rect(
                Rect::new(0.0, 0.0, 10.0, 10.0)
                    .map_err(|err| PaintError::Raster(err.to_string()))?,
            ),
        )?;
        let scroll_id = trees
            .scrolls
            .insert(ScrollNodeId::ROOT, Point { x: 2.0, y: 0.0 })?;
        let color = Color::srgb(1.0, 0.0, 0.0, 1.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?
            .to_linear_srgb();
        let item = DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect {
                rect: Rect::new(0.0, 0.0, 8.0, 8.0)
                    .map_err(|err| PaintError::Raster(err.to_string()))?,
                color,
            },
            transform: transform_id,
            clip: Some(clip_id),
            effect: EffectNodeId::ROOT,
            scroll: scroll_id,
        };
        let list = DisplayList { items: vec![item] };
        let scene = lower_display_list(32, 32, LinearColor::TRANSPARENT, &list, &trees)?;
        assert_eq!(scene.commands.len(), 1);
        let image = CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        assert_eq!(image.pixel(11, 4), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel(17, 4), Some([0, 0, 0, 0]));

        let hit = hit_test(Point { x: 11.0, y: 4.0 }, &list, &trees)?;
        assert_eq!(hit.map(|result| result.node), Some(slot));
        assert_eq!(hit.map(|result| result.item_index), Some(0));
        Ok(())
    }

    #[test]
    fn blur_lowers_to_a_filter_and_other_gaps_stay_explicit() -> Result<(), PaintError> {
        let mut trees = PaintPropertyTrees::new();
        let blur =
            trees
                .effects
                .insert(EffectNodeId::ROOT, 1.0, FilterEffect::Blur { radius: 2.0 })?;
        let mut allocator = SlotAllocator::new();
        let slot = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let item = DisplayItem {
            node: slot,
            kind: DisplayItemKind::SolidRect {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0)
                    .map_err(|err| PaintError::Raster(err.to_string()))?,
                color: LinearColor::BLACK,
            },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect: blur,
            scroll: ScrollNodeId::ROOT,
        };
        let list = DisplayList { items: vec![item] };
        let scene = lower_display_list(8, 8, LinearColor::TRANSPARENT, &list, &trees)?;
        assert!(
            scene.commands.iter().any(|command| matches!(
                command,
                ae_raster::DisplayCommand::EndLayer {
                    filter: ae_raster::LayerFilter::Blur { .. },
                    ..
                }
            )),
            "a blur is a layer filter, not a refusal"
        );
        Ok(())
    }

    fn solid(
        node: ae_base::NodeSlot,
        rect: Rect,
        color: LinearColor,
        effect: EffectNodeId,
    ) -> DisplayItem {
        DisplayItem {
            node,
            kind: DisplayItemKind::SolidRect { rect, color },
            transform: TransformNodeId::ROOT,
            clip: None,
            effect,
            scroll: ScrollNodeId::ROOT,
        }
    }

    fn raster(scene: &DisplayScene) -> Result<ae_raster::Image, PaintError> {
        CpuRasterizer::new()
            .rasterize(scene)
            .map_err(|err| PaintError::Raster(err.to_string()))
    }

    #[test]
    fn overlapping_opacity_group_matches_one_translucent_rect() -> Result<(), PaintError> {
        let mut trees = PaintPropertyTrees::new();
        let group = trees
            .effects
            .insert(EffectNodeId::ROOT, 0.5, FilterEffect::None)?;
        let mut allocator = SlotAllocator::new();
        let slot_a = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let slot_b = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 1.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let left =
            Rect::new(0.0, 0.0, 10.0, 10.0).map_err(|err| PaintError::Raster(err.to_string()))?;
        let right =
            Rect::new(5.0, 0.0, 15.0, 10.0).map_err(|err| PaintError::Raster(err.to_string()))?;
        let list = DisplayList {
            items: vec![
                solid(slot_a, left, blue, group),
                solid(slot_b, right, blue, group),
            ],
        };
        let image = raster(&lower_display_list(
            20,
            10,
            LinearColor::WHITE,
            &list,
            &trees,
        )?)?;
        let half = LinearColor::new(0.0, 0.0, 1.0, 0.5)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let reference = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![DisplayCommand::SolidRect {
                rect: left,
                color: half,
                clip: None,
            }],
        )
        .map_err(|err| PaintError::Raster(err.to_string()))?;
        let sample = raster(&reference)?.pixel(2, 2);
        assert_eq!(image.pixel(2, 2), sample);
        assert_eq!(image.pixel(7, 2), sample);
        assert_eq!(image.pixel(12, 2), sample);
        Ok(())
    }

    #[test]
    fn singleton_opacity_stays_an_alpha_scale() -> Result<(), PaintError> {
        let mut trees = PaintPropertyTrees::new();
        let parent = trees
            .effects
            .insert(EffectNodeId::ROOT, 0.5, FilterEffect::None)?;
        let child = trees.effects.insert(parent, 0.8, FilterEffect::None)?;
        let mut allocator = SlotAllocator::new();
        let slot = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let rect =
            Rect::new(0.0, 0.0, 8.0, 8.0).map_err(|err| PaintError::Raster(err.to_string()))?;
        let list = DisplayList {
            items: vec![solid(slot, rect, LinearColor::BLACK, child)],
        };
        let scene = lower_display_list(8, 8, LinearColor::TRANSPARENT, &list, &trees)?;
        assert_eq!(scene.commands.len(), 1);
        let DisplayCommand::SolidRect { color, .. } = &scene.commands[0] else {
            return Err(PaintError::Validation(
                "a singleton opacity group must not open a layer".into(),
            ));
        };
        let scaled = LinearColor::new(0.0, 0.0, 0.0, 0.4)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        if color.a.to_bits() != scaled.a.to_bits() {
            return Err(PaintError::Validation(format!(
                "composed opacity {} is not 0.4",
                color.a
            )));
        }
        Ok(())
    }

    #[test]
    fn invert_under_group_opacity_paints_translucent_blue() -> Result<(), PaintError> {
        let mut trees = PaintPropertyTrees::new();
        let parent = trees
            .effects
            .insert(EffectNodeId::ROOT, 0.5, FilterEffect::None)?;
        let invert = FilterEffect::Invert { amount: 1.0 };
        let child_a = trees.effects.insert(parent, 1.0, invert)?;
        let child_b = trees.effects.insert(parent, 1.0, invert)?;
        let mut allocator = SlotAllocator::new();
        let slot_a = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let slot_b = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let yellow = LinearColor::new(1.0, 1.0, 0.0, 1.0)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let left =
            Rect::new(0.0, 0.0, 10.0, 10.0).map_err(|err| PaintError::Raster(err.to_string()))?;
        let right =
            Rect::new(5.0, 0.0, 15.0, 10.0).map_err(|err| PaintError::Raster(err.to_string()))?;
        let list = DisplayList {
            items: vec![
                solid(slot_a, left, yellow, child_a),
                solid(slot_b, right, yellow, child_b),
            ],
        };
        let image = raster(&lower_display_list(
            20,
            10,
            LinearColor::WHITE,
            &list,
            &trees,
        )?)?;
        let blue = LinearColor::new(0.0, 0.0, 1.0, 0.5)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let reference = DisplayScene::new(
            20,
            10,
            LinearColor::WHITE,
            vec![DisplayCommand::SolidRect {
                rect: left,
                color: blue,
                clip: None,
            }],
        )
        .map_err(|err| PaintError::Raster(err.to_string()))?;
        let sample = raster(&reference)?.pixel(2, 2);
        assert_eq!(image.pixel(2, 2), sample);
        assert_eq!(image.pixel(7, 2), sample);
        assert_eq!(image.pixel(12, 2), sample);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn disjoint_nested_clips_render_zero_pixels_on_cpu_and_gpu() -> Result<(), PaintError> {
        let mut allocator = SlotAllocator::new();
        let slot = allocator
            .allocate()
            .map_err(|err| PaintError::Validation(err.to_string()))?;
        let mut trees = PaintPropertyTrees::new();
        let clip_a = trees.clips.insert(
            None,
            TransformNodeId::ROOT,
            ClipShape::Rect(
                Rect::new(0.0, 0.0, 5.0, 5.0).map_err(|err| PaintError::Raster(err.to_string()))?,
            ),
        )?;
        let clip_b = trees.clips.insert(
            Some(clip_a),
            TransformNodeId::ROOT,
            ClipShape::Rect(
                Rect::new(10.0, 10.0, 15.0, 15.0)
                    .map_err(|err| PaintError::Raster(err.to_string()))?,
            ),
        )?;
        let list = DisplayList {
            items: vec![DisplayItem {
                node: slot,
                kind: DisplayItemKind::SolidRect {
                    rect: Rect::new(0.0, 0.0, 16.0, 16.0)
                        .map_err(|err| PaintError::Raster(err.to_string()))?,
                    color: LinearColor::new(1.0, 0.0, 0.0, 1.0)
                        .map_err(|err| PaintError::Raster(err.to_string()))?,
                },
                transform: TransformNodeId::ROOT,
                clip: Some(clip_b),
                effect: EffectNodeId::ROOT,
                scroll: ScrollNodeId::ROOT,
            }],
        };
        let scene = lower_display_list(16, 16, LinearColor::TRANSPARENT, &list, &trees)?;
        let cpu = CpuRasterizer::new()
            .rasterize(&scene)
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        let gpu = ae_raster::HybridRasterizer::new()
            .and_then(|rasterizer| rasterizer.rasterize(&scene))
            .map_err(|err| PaintError::Raster(err.to_string()))?;
        assert_eq!(cpu.pixels, gpu.pixels);
        assert!(gpu.pixels.iter().all(|&b| b == 0));
        Ok(())
    }
}
