//! Paint display items and hit testing.
//!
//! Spec: Aux Engine SPEC §13 (cached per-box display items); CSS Geometry
//! Interfaces 1 §5 (hit-test coordinate spaces).

use std::collections::HashMap;
use std::ops::ControlFlow;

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
    /// Arbitrary vector path filled with a multi-stop linear, radial, or conic gradient.
    FillGradient {
        /// Local path.
        path: Path,
        /// Fill rule.
        fill_rule: FillRule,
        /// Gradient geometry in local space.
        kind: ae_raster::GradientKind,
        /// Sorted color stops.
        stops: Vec<ae_raster::GradientStop>,
        /// Whether stops repeat outside `[0, 1]`.
        repeating: bool,
        /// Interpolation color space.
        space: ae_raster::GradientSpace,
    },
    /// CSS `backdrop-filter` applied to the active framebuffer behind this box.
    BackdropFilter {
        /// Border-box bounds in local space.
        rect: Rect,
        /// Optional rounded border-box path when corner radii are non-zero.
        mask: Option<Path>,
        /// Ordered backdrop filter operations.
        filters: Vec<ae_raster::LayerFilter>,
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
    /// Box background items clipped to a text glyph run (`background-clip: text`).
    ///
    /// Spec: CSS Backgrounds 4 §2.
    ClippedTextBackground {
        /// Resolved background items painted behind the glyph alpha mask.
        layers: Vec<DisplayItemKind>,
        /// Glyph run providing the alpha mask.
        mask: GlyphRun,
    },
    /// Group of display items modulated by an alpha mask (`mask="url(#id)"`).
    ///
    /// Spec: CSS Masking 1 §7 (SVG `<mask>`).
    /// Content that a filter processes at the resolution it is shown.
    ///
    /// Spec: Filter Effects 1 §5.
    Filtered(std::sync::Arc<crate::FilteredContent>),
    AlphaMaskedGroup {
        /// Content items rendered into an isolated layer.
        layers: Vec<DisplayItemKind>,
        /// Mask items whose rasterized alpha channel modulates `layers`.
        mask_layers: Vec<DisplayItemKind>,
        /// Conservative local bounding rectangle.
        bounds: Rect,
    },
}

impl DisplayItemKind {
    /// Conservative local bounding rectangle.
    #[must_use]
    pub fn local_bounds(&self) -> Option<Rect> {
        match self {
            Self::SolidRect { rect, .. }
            | Self::RepeatedImage { rect, .. }
            | Self::LinearGradientRect { rect, .. }
            | Self::BackdropFilter { rect, .. } => Some(*rect),
            Self::FillPath { path, .. } | Self::FillGradient { path, .. } => path.control_bounds(),
            Self::GlyphRun(run) | Self::ClippedTextBackground { mask: run, .. } => Some(run.bounds),
            Self::AlphaMaskedGroup { bounds, .. } => Some(*bounds),
            Self::Filtered(content) => content.bounds(),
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

/// Natural (intrinsic) width, height, and ratio of one image asset. A `None`
/// axis is an absent intrinsic dimension; a `None` ratio an absent ratio.
///
/// Spec: CSS Images 3 §4.3.1.
pub type ImageNaturalSize = (Option<f64>, Option<f64>, Option<f64>);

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
    /// Pixels in the arrangement the file stores them in, for the keys an
    /// `image-orientation: none` element uses.
    ///
    /// Spec: CSS Images 3 §5.3.
    pub stored: std::collections::HashMap<String, std::sync::Arc<ae_raster::scene::Image>>,
    /// DOM slots of `img` and CSS replacement elements to their image URL keys.
    pub by_slot: std::collections::HashMap<ae_base::NodeSlot, String>,
    /// Natural (intrinsic) CSS-pixel dimensions of `by_url` assets whose
    /// intrinsic size is not their raster size, by the same resolved key.
    ///
    /// A `None` axis is an image with no intrinsic dimension on that axis and a
    /// `None` ratio an image with no intrinsic ratio; `background-size: auto`
    /// resolves a missing axis with the ratio, then with the positioning area,
    /// instead of using the decoded fallback bitmap size.
    ///
    /// Spec: CSS Images 3 §4.3.1, CSS Backgrounds 3 §3.9.
    pub natural: std::collections::HashMap<String, ImageNaturalSize>,
    /// Resolves a raw `url()` reference to a `by_url` key, or `None`.
    pub resolve_url: Option<UrlResolver>,
    /// Native SVG shapes and text runs in paint order, local to the viewport.
    pub svg: std::collections::HashMap<ae_base::NodeSlot, Vec<ae_layout::SvgDraw>>,
    /// SMIL-animated outer `transform` matrices for root `<svg>` elements.
    pub svg_root_transforms: std::collections::HashMap<ae_base::NodeSlot, [f64; 6]>,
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

impl ImagePaintStore {
    /// The natural sizes of the image an SVG `<image href>` names: as shown,
    /// and as the file stores it.
    #[must_use]
    pub fn svg_image_sizes(&self, href: &str) -> Option<[(u32, u32); 2]> {
        let size = |stored| {
            let image = self.svg_image(href, stored)?;
            Some((image.width, image.height))
        };
        Some([size(false)?, size(true)?])
    }

    /// The pixels an SVG `<image href>` shows; `stored` asks for the
    /// arrangement the file stores (CSS Images 3 §5.3).
    #[must_use]
    pub fn svg_image(
        &self,
        href: &str,
        stored: bool,
    ) -> Option<&std::sync::Arc<ae_raster::scene::Image>> {
        let key = self
            .resolve_url
            .as_ref()
            .and_then(|resolve| resolve(href))
            .unwrap_or_else(|| href.to_owned());
        let unrotated = stored.then(|| self.stored.get(&key)).flatten();
        unrotated.or_else(|| self.by_url.get(&key))
    }

    /// The pixels an element styled by `style` shows for `key`.
    #[must_use]
    pub fn pixels(
        &self,
        key: &str,
        style: &ae_style::ComputedStyle,
    ) -> Option<&std::sync::Arc<ae_raster::scene::Image>> {
        let stored = ignores_image_orientation(style)
            .then(|| self.stored.get(key))
            .flatten();
        stored.or_else(|| self.by_url.get(key))
    }
}

/// Whether `image-orientation` is `none` on an element.
#[must_use]
pub fn ignores_image_orientation(style: &ae_style::ComputedStyle) -> bool {
    style
        .get("image-orientation")
        .is_some_and(|value| value.serialize().eq_ignore_ascii_case("none"))
}

impl std::fmt::Debug for ImagePaintStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePaintStore")
            .field("by_url", &self.by_url.keys().collect::<Vec<_>>())
            .field("stored", &self.stored.keys().collect::<Vec<_>>())
            .field("by_slot", &self.by_slot)
            .field("resolve_url", &self.resolve_url.is_some())
            .field("natural", &self.natural)
            .field("svg", &self.svg.keys().collect::<Vec<_>>())
            .field("svg_root_transforms", &self.svg_root_transforms)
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
    /// The transform node of the element that owns each group effect, the
    /// plane its filters and masks apply in.
    pub group_spaces: HashMap<EffectNodeId, TransformNodeId>,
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
            group_spaces: HashMap::new(),
        }
    }

    /// Composes transform and negative scroll translation for an item.
    pub(crate) fn item_transform(
        &self,
        item: &DisplayItem,
    ) -> Result<ae_raster::AffineTransform, PaintError> {
        self.region_transform(item.transform, item.scroll)
    }

    /// Composes transform and negative scroll translation for a property pair.
    ///
    /// # Errors
    /// Returns property-tree validation errors when node ids are out of range.
    pub fn region_transform(
        &self,
        transform_id: TransformNodeId,
        scroll_id: ScrollNodeId,
    ) -> Result<ae_raster::AffineTransform, PaintError> {
        let transform = self.transforms.to_root(transform_id)?;
        let scroll = self.scrolls.content_transform(scroll_id)?;
        Ok(transform.multiply(scroll))
    }
}

/// One CSS-space interactive hit-test box recorded in exact CSS 2.2 Appendix E
/// paint order alongside [`DisplayList`], sharing the same
/// [`PaintPropertyTrees`] (transforms, overflow/rounded/clip-path clips, and
/// nested scroll offsets).
///
/// Spec: CSS 2.2 Appendix E; CSS Transforms 1 §5; CSS Overflow 3 §3–§4;
/// CSS UI 4 §5.1 (`pointer-events`); CSS 2.2 §11.2 (`visibility`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTestRegion {
    /// Originating DOM element slot (`Fragment::node`, excluding pseudo-elements).
    pub dom_node: NodeSlot,
    /// Local document-space border box (or text-run ink box) in CSS pixels.
    pub rect: Rect,
    /// Transform property node (from local paint space to document root space).
    pub transform: TransformNodeId,
    /// Active clip chain (overflow, rounded border-radius, `clip-path`, `clip_from`).
    pub clip: Option<ClipNodeId>,
    /// Scroll container node.
    pub scroll: ScrollNodeId,
    /// Nearest enclosing scrollable overflow ancestor (`overflow: auto | scroll`)
    /// with positive scrollable overflow, if any.
    pub scroll_container: Option<NodeSlot>,
    /// True when this region came from a [`ae_layout::FragmentKind::Text`] run.
    pub is_text: bool,
    /// True when computed `pointer-events: none` applies to this node.
    pub pointer_events_none: bool,
    /// True when computed `visibility: hidden` or `visibility: collapse`.
    pub visibility_hidden: bool,
}

/// Geometry of one nested scrollable container (`overflow: auto | scroll`)
/// recorded in document-space CSS pixels alongside [`HitTestScene`].
///
/// Spec: CSS Overflow 3 §3; CSSOM View §7.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollContainerInfo {
    /// DOM element slot owning this scroll container.
    pub dom_node: NodeSlot,
    /// Container padding box in its local coordinate space.
    pub padding_box: Rect,
    /// Maximum horizontal scroll offset in CSS pixels (`>= 0.0`).
    pub max_scroll_x: f32,
    /// Maximum vertical scroll offset in CSS pixels (`>= 0.0`).
    pub max_scroll_y: f32,
    /// Transform node of the container box itself.
    pub transform: TransformNodeId,
    /// Clip chain enclosing the container box itself.
    pub clip: Option<ClipNodeId>,
    /// Scroll node enclosing the container box itself.
    pub scroll: ScrollNodeId,
}

/// Unified paint-order hit-test scene sharing the exact [`PaintPropertyTrees`]
/// produced by [`crate::DisplayListBuilder`].
#[derive(Debug, Clone)]
pub struct HitTestScene {
    /// Hit-test regions ordered back-to-front in exact CSS 2.2 Appendix E paint order.
    pub regions: Vec<HitTestRegion>,
    /// Nested scrollable containers (`overflow: auto | scroll`) with max scroll extents.
    pub scroll_containers: Vec<ScrollContainerInfo>,
    /// Shared property trees (`transforms`, `clips`, `effects`, `scrolls`).
    pub properties: PaintPropertyTrees,
}

impl HitTestScene {
    /// Performs pointer hit-testing in reverse CSS 2.2 Appendix E paint order
    /// using `self.properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on non-finite coordinates or invalid property ids.
    pub fn hit_test_point(&self, point: Point) -> Result<Option<HitTestRegion>, PaintError> {
        self.hit_test_point_with(point, &self.properties)
    }

    /// Performs pointer hit-testing against an externally updated
    /// [`PaintPropertyTrees`] (for example live compositor animation transforms).
    ///
    /// # Errors
    /// Returns [`PaintError`] on non-finite coordinates or invalid property ids.
    pub fn hit_test_point_with(
        &self,
        point: Point,
        properties: &PaintPropertyTrees,
    ) -> Result<Option<HitTestRegion>, PaintError> {
        let mut front = None;
        self.visit_hits(point, properties, &mut |region| {
            front = Some(*region);
            ControlFlow::Break(())
        })?;
        Ok(front)
    }

    /// Every region under `point`, front-most first.
    ///
    /// Spec: CSSOM View §5 (`elementsFromPoint`).
    ///
    /// # Errors
    /// Returns [`PaintError`] on non-finite coordinates or invalid property ids.
    pub fn hit_test_all(&self, point: Point) -> Result<Vec<HitTestRegion>, PaintError> {
        let mut hits = Vec::new();
        self.visit_hits(point, &self.properties, &mut |region| {
            hits.push(*region);
            ControlFlow::Continue(())
        })?;
        Ok(hits)
    }

    /// Calls `visit` for each region under `point`, front to back: reverse
    /// paint order, except that the boxes of one 3D rendering context are
    /// ordered by their depth at the point.
    ///
    /// Spec: CSS Transforms 2 §4.1; CSS 2.2 Appendix E.
    fn visit_hits(
        &self,
        point: Point,
        properties: &PaintPropertyTrees,
        visit: &mut dyn FnMut(&HitTestRegion) -> ControlFlow<()>,
    ) -> Result<(), PaintError> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err(PaintError::Validation(
                "hit-test point coordinates must be finite".into(),
            ));
        }
        let mut context = None;
        let mut planes: Vec<(f32, &HitTestRegion)> = Vec::new();
        for region in self.regions.iter().rev() {
            let next = properties
                .transforms
                .preserve_3d_context_root(region.transform)?;
            if next != context {
                for (_, plane) in planes.drain(..) {
                    if visit(plane).is_break() {
                        return Ok(());
                    }
                }
                context = next;
            }
            let Some(depth) = region_depth_at(point, region, properties)? else {
                continue;
            };
            if context.is_some() {
                // Coplanar boxes keep reverse paint order.
                let behind = planes
                    .iter()
                    .position(|(other, _)| *other < depth - COPLANAR_DEPTH)
                    .unwrap_or(planes.len());
                planes.insert(behind, (depth, region));
            } else if visit(region).is_break() {
                return Ok(());
            }
        }
        for (_, plane) in planes {
            if visit(plane).is_break() {
                break;
            }
        }
        Ok(())
    }

    /// Returns the transformed, clip-intersected document-space visual
    /// rectangles for `dom_node` using `self.properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on invalid property ids.
    pub fn visual_rects_of(&self, dom_node: NodeSlot) -> Result<Vec<Rect>, PaintError> {
        self.visual_rects_of_with(dom_node, &self.properties)
    }

    /// Returns the transformed, clip-intersected document-space visual
    /// rectangles for `dom_node` using `properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on invalid property ids.
    pub fn visual_rects_of_with(
        &self,
        dom_node: NodeSlot,
        properties: &PaintPropertyTrees,
    ) -> Result<Vec<Rect>, PaintError> {
        let mut out = Vec::new();
        for region in &self.regions {
            if region.dom_node != dom_node || region.visibility_hidden {
                continue;
            }
            if let Some(rect) = region_visual_rect(region, properties)? {
                out.push(rect);
            }
        }
        Ok(out)
    }

    /// Returns the union of all visible transformed & clipped rectangles for
    /// `dom_node` using `self.properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on invalid property ids.
    pub fn bounds_of(&self, dom_node: NodeSlot) -> Result<Option<Rect>, PaintError> {
        self.bounds_of_with(dom_node, &self.properties)
    }

    /// Returns the union of all visible transformed & clipped rectangles for
    /// `dom_node` using `properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on invalid property ids.
    pub fn bounds_of_with(
        &self,
        dom_node: NodeSlot,
        properties: &PaintPropertyTrees,
    ) -> Result<Option<Rect>, PaintError> {
        let mut combined: Option<Rect> = None;
        for rect in self.visual_rects_of_with(dom_node, properties)? {
            combined = Some(match combined {
                Some(existing) => Rect {
                    x0: existing.x0.min(rect.x0),
                    y0: existing.y0.min(rect.y0),
                    x1: existing.x1.max(rect.x1),
                    y1: existing.y1.max(rect.y1),
                },
                None => rect,
            });
        }
        Ok(combined)
    }

    /// Returns the innermost scrollable nested container (`overflow: auto |
    /// scroll` with non-zero scrollable overflow) containing `point`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on non-finite coordinates or invalid property ids.
    pub fn scroll_container_at(
        &self,
        point: Point,
    ) -> Result<Option<ScrollContainerInfo>, PaintError> {
        self.scroll_container_at_with(point, &self.properties)
    }

    /// Returns the innermost scrollable nested container containing `point`
    /// evaluated against `properties`.
    ///
    /// # Errors
    /// Returns [`PaintError`] on non-finite coordinates or invalid property ids.
    pub fn scroll_container_at_with(
        &self,
        point: Point,
        properties: &PaintPropertyTrees,
    ) -> Result<Option<ScrollContainerInfo>, PaintError> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err(PaintError::Validation(
                "scroll-container point coordinates must be finite".into(),
            ));
        }
        if let Some(hit) = self.hit_test_point_with(point, properties)? {
            let Some(target) = hit.scroll_container else {
                return Ok(None);
            };
            if let Some(info) =
                self.scroll_containers.iter().rev().find(|c| {
                    c.dom_node == target && (c.max_scroll_x > 0.0 || c.max_scroll_y > 0.0)
                })
            {
                return Ok(Some(*info));
            }
            return Ok(None);
        }
        Ok(None)
    }
}

/// Depth differences below this many CSS pixels count as one plane.
const COPLANAR_DEPTH: f32 = 1.0e-2;

/// The depth of `region` under `point`, or `None` when the point misses it.
///
/// A region under a 3D transform is unprojected onto its plane, so what is
/// behind the viewer or shows a hidden back face is missed.
fn region_depth_at(
    point: Point,
    region: &HitTestRegion,
    trees: &PaintPropertyTrees,
) -> Result<Option<f32>, PaintError> {
    if region.pointer_events_none
        || region.visibility_hidden
        || !clips_contain_point_id(point, region.clip, trees)?
    {
        return Ok(None);
    }
    if !trees.transforms.has_3d(region.transform)? {
        let transform = trees.region_transform(region.transform, region.scroll)?;
        let hit = transform
            .inverse()
            .is_some_and(|inverse| region.rect.contains(inverse.transform_point(point)));
        return Ok(hit.then_some(0.0));
    }
    let world = trees.transforms.context_depth_matrix(region.transform)?;
    let Some(plane) = world.unproject_point(point) else {
        return Ok(None);
    };
    let Some(scroll) = trees.scrolls.content_transform(region.scroll)?.inverse() else {
        return Ok(None);
    };
    if !region.rect.contains(scroll.transform_point(plane))
        || trees
            .transforms
            .is_hidden_backface_at(region.transform, plane.x, plane.y)?
    {
        return Ok(None);
    }
    Ok(world.project_point(plane.x, plane.y).map(|(_, _, z)| z))
}

/// `point` mapped into the local space of transform node `id`, or `None` when
/// that plane cannot be hit there (singular, edge-on, or behind the viewer).
fn local_point(
    point: Point,
    id: TransformNodeId,
    trees: &PaintPropertyTrees,
) -> Result<Option<Point>, PaintError> {
    if trees.transforms.has_3d(id)? {
        return Ok(trees.transforms.to_root_3d(id)?.unproject_point(point));
    }
    let transform = trees.transforms.to_root(id)?;
    Ok(transform
        .inverse()
        .map(|inverse| inverse.transform_point(point)))
}

/// Computes the transformed and ancestor-clipped document-space AABB for one
/// [`HitTestRegion`].
///
/// # Errors
/// Returns [`PaintError`] on invalid property ids.
pub fn region_visual_rect(
    region: &HitTestRegion,
    properties: &PaintPropertyTrees,
) -> Result<Option<Rect>, PaintError> {
    let transform = properties.region_transform(region.transform, region.scroll)?;
    let Some(mut rect) = transform_rect_aabb(region.rect, transform) else {
        return Ok(None);
    };
    if let Some(clip_id) = region.clip {
        for clip_node in properties.clips.chain(clip_id)? {
            let clip_local = match clip_node.shape {
                ClipShape::Rect(r)
                | ClipShape::RoundedRect { rect: r, .. }
                | ClipShape::EllipticalRoundedRect { rect: r, .. } => r,
                ClipShape::Path { id, .. } => {
                    let Some(bounds) = properties
                        .clips
                        .path(id)
                        .and_then(ae_raster::Path::control_bounds)
                    else {
                        return Ok(None);
                    };
                    bounds
                }
            };
            let clip_tx = properties.transforms.to_root(clip_node.transform)?;
            let Some(clip_aabb) = transform_rect_aabb(clip_local, clip_tx) else {
                return Ok(None);
            };
            let Some(clipped) = rect.intersection(clip_aabb) else {
                return Ok(None);
            };
            rect = clipped;
        }
    }
    Ok((!rect.is_empty()).then_some(rect))
}

fn transform_rect_aabb(rect: Rect, tx: ae_raster::AffineTransform) -> Option<Rect> {
    if rect.is_empty() {
        return None;
    }
    let corners = [
        tx.transform_point(Point {
            x: rect.x0,
            y: rect.y0,
        }),
        tx.transform_point(Point {
            x: rect.x1,
            y: rect.y0,
        }),
        tx.transform_point(Point {
            x: rect.x1,
            y: rect.y1,
        }),
        tx.transform_point(Point {
            x: rect.x0,
            y: rect.y1,
        }),
    ];
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for p in corners {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    let out = Rect { x0, y0, x1, y1 };
    (!out.is_empty()).then_some(out)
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
        let (local, hit_check) = if trees.transforms.has_3d(item.transform)? {
            let world = trees.transforms.to_root_3d(item.transform)?;
            let Some(unproj) = world.unproject_point(point) else {
                continue;
            };
            let scroll = trees.scrolls.content_transform(item.scroll)?;
            let Some(scroll_inv) = scroll.inverse() else {
                continue;
            };
            let pt = scroll_inv.transform_point(unproj);
            let skip = trees
                .transforms
                .is_hidden_backface_at(item.transform, pt.x, pt.y)?;
            (pt, !skip)
        } else {
            let transform = trees.item_transform(item)?;
            let Some(inverse) = transform.inverse() else {
                continue;
            };
            (inverse.transform_point(point), true)
        };
        if !hit_check {
            continue;
        }
        let hit = match &item.kind {
            DisplayItemKind::SolidRect { rect, .. }
            | DisplayItemKind::RepeatedImage { rect, .. }
            | DisplayItemKind::LinearGradientRect { rect, .. } => rect.contains(local),
            DisplayItemKind::Image(tile) => tile.rect.contains(local),
            DisplayItemKind::FillPath {
                path, fill_rule, ..
            }
            | DisplayItemKind::FillGradient {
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
            // BackdropFilter filters the backdrop and is not painted ink of its own.
            DisplayItemKind::GlyphRun(_)
            | DisplayItemKind::ClippedTextBackground { .. }
            | DisplayItemKind::AlphaMaskedGroup { .. }
            | DisplayItemKind::BackdropFilter { .. } => false,
            DisplayItemKind::Filtered(content) => {
                content.bounds().is_some_and(|rect| rect.contains(local))
            }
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
    clips_contain_point_id(point, item.clip, trees)
}

fn clips_contain_point_id(
    point: Point,
    clip: Option<ClipNodeId>,
    trees: &PaintPropertyTrees,
) -> Result<bool, PaintError> {
    let Some(clip_id) = clip else {
        return Ok(true);
    };
    for clip_node in trees.clips.chain(clip_id)? {
        // Nothing shows through a degenerate clip, so nothing is hit there.
        let Some(local) = local_point(point, clip_node.transform, trees)? else {
            return Ok(false);
        };
        let inside = match clip_node.shape {
            ClipShape::Rect(rect) => rect.contains(local),
            ClipShape::RoundedRect { rect, radius } => {
                if radius < 0.0 || !radius.is_finite() {
                    return Err(PaintError::Validation(
                        "rounded clip radius must be finite and non-negative".into(),
                    ));
                }
                rounded_rect_contains(rect, [(radius, radius); 4], local)
            }
            ClipShape::EllipticalRoundedRect { rect, radii } => {
                rounded_rect_contains(rect, radii, local)
            }
            ClipShape::Path { id, fill_rule } => {
                let Some(path) = trees.clips.path(id) else {
                    return Err(PaintError::Validation(format!("invalid clip path {id}")));
                };
                let segments = path
                    .flatten(ae_raster::cpu::REFERENCE_FLATTEN_TOLERANCE)
                    .map_err(|e| PaintError::Raster(e.to_string()))?;
                ae_raster::cpu::sample_is_filled(local.x, local.y, &segments, fill_rule)
            }
        };
        if !inside {
            return Ok(false);
        }
    }
    Ok(true)
}

fn rounded_rect_contains(rect: Rect, radii: [(f32, f32); 4], p: Point) -> bool {
    if !rect.contains(p) {
        return false;
    }
    let check = |cx: f32, cy: f32, rx: f32, ry: f32| -> bool {
        if rx <= 0.0 || ry <= 0.0 {
            return true;
        }
        let dx = (p.x - cx) / rx;
        let dy = (p.y - cy) / ry;
        dx * dx + dy * dy <= 1.0
    };
    let [(tlx, tly), (trx, try_), (brx, bry), (blx, bly)] = radii;
    if p.x < rect.x0 + tlx && p.y < rect.y0 + tly {
        return check(rect.x0 + tlx, rect.y0 + tly, tlx, tly);
    }
    if p.x > rect.x1 - trx && p.y < rect.y0 + try_ {
        return check(rect.x1 - trx, rect.y0 + try_, trx, try_);
    }
    if p.x > rect.x1 - brx && p.y > rect.y1 - bry {
        return check(rect.x1 - brx, rect.y1 - bry, brx, bry);
    }
    if p.x < rect.x0 + blx && p.y > rect.y1 - bly {
        return check(rect.x0 + blx, rect.y1 - bly, blx, bly);
    }
    true
}
