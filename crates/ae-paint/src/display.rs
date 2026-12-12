//! Paint display items and hit testing.
//!
//! Spec: Aux Engine SPEC §13 (cached per-box display items); CSS Geometry
//! Interfaces 1 §5 (hit-test coordinate spaces).

use ae_base::NodeSlot;
use ae_raster::cpu::sample_is_filled;
use ae_raster::{FillRule, LinearColor, LinearGradient, Path, Point, Rect};

use crate::PaintError;
use crate::builder::text::GlyphRun;
use crate::properties::{
    ClipNodeId, ClipShape, ClipTree, EffectNodeId, EffectTree, ScrollNodeId, ScrollTree,
    TransformNodeId, TransformTree,
};

/// Geometry and paint payload for one cached display item.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayItemKind {
    /// Solid axis-aligned rectangle in local paint space.
    SolidRect {
        /// Local rectangle.
        rect: Rect,
        /// Straight-alpha linear-light color.
        color: LinearColor,
    },
    /// Linear-gradient axis-aligned rectangle in local paint space.
    LinearGradientRect {
        /// Local rectangle.
        rect: Rect,
        /// Local-space gradient definition.
        gradient: LinearGradient,
    },
    /// Filled arbitrary vector path in local paint space.
    FillPath {
        /// Local path.
        path: Path,
        /// Fill rule.
        fill_rule: FillRule,
        /// Straight-alpha linear-light color.
        color: LinearColor,
    },
    /// One style-uniform run of shaped glyphs in local paint space.
    ///
    /// Spec: CSS Text Decoration 4 §5.1 (underlines and overlines paint below the
    /// glyphs, line-throughs above them).
    GlyphRun(GlyphRun),
    /// One raster image tile in local paint space.
    ///
    /// Spec: CSS Images 3 §5 (replaced content and background tiling).
    Image(ImageTile),
    /// Spec: CSS Backgrounds 3 §2.4. A repeat grid clipped to the
    /// painting area. Its memory cost is independent of the tile count.
    RepeatedImage {
        /// Background painting area.
        rect: Rect,
        /// One positioned tile and shared pixels.
        tile: ImageTile,
    },
}

impl DisplayItemKind {
    /// Conservative local bounding rectangle.
    #[must_use]
    pub fn local_bounds(&self) -> Option<Rect> {
        match self {
            Self::SolidRect { rect, .. }
            | Self::RepeatedImage { rect, .. }
            | Self::LinearGradientRect { rect, .. } => Some(*rect),
            Self::FillPath { path, .. } => path.control_bounds(),
            Self::GlyphRun(run) => Some(run.bounds),
            Self::Image(tile) => Some(tile.rect),
        }
    }
}

/// One raster image tile: a destination rect plus shared source pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageTile {
    /// Destination rectangle in local paint space (the image scales to cover it).
    pub rect: Rect,
    /// Shared source pixels (sRGB-encoded RGBA8).
    pub image: std::sync::Arc<ae_raster::scene::Image>,
}

/// Resolves a raw `url()` reference to an [`ImagePaintStore`] key, or `None`.
///
/// The offline renderer binds this to its file roots; anything else (network
/// hosts, data URLs the decoder rejects) stays unloadable by returning `None`.
pub type UrlResolver = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Raster images available to paint, keyed by resolved URL.
///
/// The offline renderer decodes each referenced file once (applying any ICC
/// profile) and shares the pixels between layout intrinsic sizing and paint.
/// `by_slot` identifies replaced elements by DOM node. `resolve_url` maps a raw
/// `url()` reference (as authored in `background-image`) to a `by_url` key.
/// An empty store paints no images; every miss is a typed diagnostic, never a
/// placeholder color.
#[derive(Clone, Default)]
pub struct ImagePaintStore {
    /// Decoded pixels by resolved URL key.
    pub by_url: std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>>,
    /// DOM slots of `img` and CSS replacement elements to their image URL keys.
    pub by_slot: std::collections::HashMap<ae_base::NodeSlot, String>,
    /// Resolves a raw `url()` reference to a `by_url` key, or `None`.
    pub resolve_url: Option<UrlResolver>,
    /// Native SVG shapes and text runs in paint order, local to the viewport.
    pub svg: std::collections::HashMap<ae_base::NodeSlot, Vec<ae_layout::SvgDraw>>,
    /// Canvas 2D bitmaps keyed by the element's DOM slot.
    ///
    /// Spec: WHATWG HTML, the `canvas` element. Paint scales the bitmap to the
    /// canvas border box. An element with no entry paints no replaced content.
    pub canvas:
        std::collections::HashMap<ae_base::NodeSlot, std::sync::Arc<ae_raster::scene::Image>>,
    /// Nested browsing context viewports (`iframe`, `object`) keyed by host DOM slot.
    ///
    /// Spec: WHATWG HTML §4.8.5, §4.8.7, and §15.4.2. Paint composites the child
    /// viewport bitmap over the host element's content box.
    pub frames:
        std::collections::HashMap<ae_base::NodeSlot, std::sync::Arc<ae_raster::scene::Image>>,
}

impl std::fmt::Debug for ImagePaintStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePaintStore")
            .field("by_url", &self.by_url.keys().collect::<Vec<_>>())
            .field("by_slot", &self.by_slot)
            .field("resolve_url", &self.resolve_url.is_some())
            .field("svg", &self.svg.keys().collect::<Vec<_>>())
            .field("canvas", &self.canvas.keys().collect::<Vec<_>>())
            .field("frames", &self.frames.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Cached per-box display item plus `PaintNG` property-tree references.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayItem {
    /// Generational DOM/layout box handle owning this item.
    pub node: NodeSlot,
    /// Paint payload.
    pub kind: DisplayItemKind,
    /// Transform property node.
    pub transform: TransformNodeId,
    /// Optional clip property node.
    pub clip: Option<ClipNodeId>,
    /// Effect property node.
    pub effect: EffectNodeId,
    /// Scroll property node.
    pub scroll: ScrollNodeId,
}

/// Ordered paint display list. Later items paint above earlier items.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayList {
    /// Paint-order items.
    pub items: Vec<DisplayItem>,
}

/// Complete set of `PaintNG` property trees used for lowering and hit testing.
#[derive(Debug, Clone)]
pub struct PaintPropertyTrees {
    /// Transform tree.
    pub transforms: TransformTree,
    /// Clip tree.
    pub clips: ClipTree,
    /// Effect tree.
    pub effects: EffectTree,
    /// Scroll tree.
    pub scrolls: ScrollTree,
}

impl Default for PaintPropertyTrees {
    fn default() -> Self {
        Self::new()
    }
}

impl PaintPropertyTrees {
    /// Creates identity root property trees.
    #[must_use]
    pub fn new() -> Self {
        Self {
            transforms: TransformTree::new(),
            clips: ClipTree::new(),
            effects: EffectTree::new(),
            scrolls: ScrollTree::new(),
        }
    }

    /// Composes transform and negative scroll translation for an item.
    pub(crate) fn item_transform(
        &self,
        item: &DisplayItem,
    ) -> Result<ae_raster::AffineTransform, PaintError> {
        let transform = self.transforms.to_root(item.transform)?;
        let scroll = self.scrolls.content_transform(item.scroll)?;
        Ok(transform.multiply(scroll))
    }
}

/// Successful hit-test result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTestResult {
    /// Hit node slot.
    pub node: NodeSlot,
    /// Hit point in the item's local paint coordinate space.
    pub local_point: Point,
    /// Paint-order index that was hit.
    pub item_index: usize,
}

/// Performs geometry-accurate hit testing in reverse paint order.
///
/// Spec: CSS Overflow 3 §4 (clip propagation); SVG 2 §9.4.3 (`fill-rule`).
///
/// # Errors
/// Returns property-tree validation or non-invertible-transform errors.
pub fn hit_test(
    point: Point,
    display_list: &DisplayList,
    trees: &PaintPropertyTrees,
) -> Result<Option<HitTestResult>, PaintError> {
    if !point.x.is_finite() || !point.y.is_finite() {
        return Err(PaintError::Validation(
            "hit-test point coordinates must be finite".into(),
        ));
    }
    for (index, item) in display_list.items.iter().enumerate().rev() {
        if trees.effects.opacity_to_root(item.effect)? == 0.0 {
            continue;
        }
        if !clips_contain_point(point, item, trees)? {
            continue;
        }
        let transform = trees.item_transform(item)?;
        let Some(inverse) = transform.inverse() else {
            continue;
        };
        let local = inverse.transform_point(point);
        let hit = match &item.kind {
            DisplayItemKind::SolidRect { rect, .. }
            | DisplayItemKind::RepeatedImage { rect, .. }
            | DisplayItemKind::LinearGradientRect { rect, .. } => rect.contains(local),
            DisplayItemKind::Image(tile) => tile.rect.contains(local),
            DisplayItemKind::FillPath {
                path, fill_rule, ..
            } => {
                let segments = path
                    .flatten(0.0625)
                    .map_err(|err| PaintError::Raster(err.to_string()))?;
                sample_is_filled(local.x, local.y, &segments, *fill_rule)
            }
            // Text-range and glyph-ink hit testing are not part of this phase: a
            // run contributes no pickable area of its own, so box hit testing
            // still resolves the inline or block box behind the text.
            DisplayItemKind::GlyphRun(_) => false,
        };
        if hit {
            return Ok(Some(HitTestResult {
                node: item.node,
                local_point: local,
                item_index: index,
            }));
        }
    }
    Ok(None)
}

fn clips_contain_point(
    point: Point,
    item: &DisplayItem,
    trees: &PaintPropertyTrees,
) -> Result<bool, PaintError> {
    let Some(clip_id) = item.clip else {
        return Ok(true);
    };
    for clip_node in trees.clips.chain(clip_id)? {
        match clip_node.shape {
            ClipShape::Rect(rect) => {
                let transform = trees.transforms.to_root(clip_node.transform)?;
                let Some(inverse) = transform.inverse() else {
                    return Err(PaintError::Unsupported(
                        "clip transform is not invertible, so exact hit testing is impossible"
                            .into(),
                    ));
                };
                if !rect.contains(inverse.transform_point(point)) {
                    return Ok(false);
                }
            }
            ClipShape::RoundedRect { rect, radius } => {
                if radius < 0.0 || !radius.is_finite() {
                    return Err(PaintError::Validation(
                        "rounded clip radius must be finite and non-negative".into(),
                    ));
                }
                // Rounded corner geometry is intentionally not approximated as a
                // rectangle for hit testing. Exact rounded clip hit testing is a
                // declared remaining Tier C geometry gap, so reject rather than
                // silently producing incorrect hit results.
                return Err(PaintError::Unsupported(format!(
                    "exact rounded-rectangle clip hit testing is not implemented (rect={rect:?}, radius={radius})"
                )));
            }
        }
    }
    Ok(true)
}
