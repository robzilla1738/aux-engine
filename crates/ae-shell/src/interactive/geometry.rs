//! Live layout, DOM hit-testing, accessibility bounding boxes, and frame paint.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ae_a11y::{AccessibleNode, Role};
use ae_base::{FrameId, NodeSlot, ProcessId, StoragePartitionId};
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_net::client::{FetchRequest, HttpClient, Timeouts};
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_paint::{DisplayListBuilder, HitTestScene, PaintPropertyTrees, fragment_slot};
use ae_raster::{Point, Rect};
use ae_render_tree::{RenderTree, ScopedBuildOptions, StyleMap};
use ae_runtime::dom::layout_tree::{LayoutArena, viewport_overflow_source};
use ae_runtime::dom::stylesheets::{
    FileLoader, LinkRequest, NoLoader, StylesheetLoader, collect_stylesheets,
};
use ae_shell_headless::render::{RenderOptions, render_live_document_view};
use ae_style::PropertyValue;
use ae_text::FontSet;
use ae_url::Url;

use super::InteractionError;

const TEXT_NODE: u16 = 3;

/// Axis-aligned CSS-pixel bounding rectangle in viewport coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct A11yBounds {
    /// Left edge in CSS pixels.
    pub x: f32,
    /// Top edge in CSS pixels.
    pub y: f32,
    /// Width in CSS pixels.
    pub width: f32,
    /// Height in CSS pixels.
    pub height: f32,
}

impl A11yBounds {
    /// Empty zero-origin rectangle.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    /// Whether `(px, py)` falls inside the half-open rectangle.
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.width && py < self.y + self.height
    }

    /// Area in square CSS pixels.
    #[must_use]
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[must_use]
    pub fn offset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }
}

/// One node in the OOPIF-stitched accessibility tree with root-viewport bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct StitchedA11yNode {
    /// Frame owning this accessible object.
    pub frame_id: FrameId,
    /// Sandboxed renderer process owning `frame_id`.
    pub process_id: ProcessId,
    /// Frame-local accessible node id.
    pub node_id: u32,
    /// Computed WAI-ARIA / HTML-AAM role.
    pub role: Role,
    /// Computed `AccName` accessible name.
    pub name: String,
    /// Computed accessible description.
    pub description: String,
    /// Whether this node is the active keyboard focus target.
    pub focused: bool,
    /// Bounding box converted into root-viewport CSS pixels.
    pub bounds_in_root: A11yBounds,
}

/// Result of hit-testing a root-viewport coordinate down to a frame's DOM element.
#[derive(Debug, Clone, PartialEq)]
pub struct DomHit {
    /// Frame containing the hit element.
    pub frame_id: FrameId,
    /// Renderer process owning `frame_id`.
    pub process_id: ProcessId,
    /// Frame-local DOM element slot when the shadow document still has the
    /// element (the child reports ids, the host resolves them for its own
    /// selection model).
    pub element: Option<NodeSlot>,
    /// Child-reported element `id`, when it has one.
    pub dom_id: Option<String>,
    /// Nearest enclosing link `href`, when the hit is inside a link.
    pub href: Option<String>,
    /// Matched element local tag name (for example `"input"` or `"button"`).
    pub tag_name: Option<String>,
    /// Matched element `id` attribute, if present.
    pub element_id: Option<String>,
    /// Matched element bounding box in root-viewport CSS pixels.
    pub bounds_in_root: Option<A11yBounds>,
    /// Content-space point inside `frame_id`.
    pub frame_content_x: f32,
    /// Content-space point inside `frame_id`.
    pub frame_content_y: f32,
}

/// Rasterized live frame plus paint metrics, from
/// [`InteractiveBrowser::frame_raster`](super::InteractiveBrowser::frame_raster).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRaster {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Pixels differing from the white canvas background.
    pub non_background_pixels: usize,
    /// Text fragments marked with active selection highlight in the display list.
    pub selected_fragments: usize,
    /// Tightly packed RGBA8 pixels.
    pub pixels: Vec<u8>,
}

/// A navigation requested by an activation (click or implicit submission).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickNavigation {
    /// Load this URL: a followed link, or a form `GET` whose query the
    /// submission already wrote into the URL.
    Load(String),
    /// Same-document `#fragment` navigation (scroll without full document reload).
    Fragment(String),
    /// Open this URL in a new browsing context (`target="_blank"`).
    NewTab(String),
    /// Submit a form entity body: a form `POST`.
    Post {
        /// Resolved action URL, with any query it already had.
        url: String,
        /// Encoded entry list.
        body: Vec<u8>,
        /// `application/x-www-form-urlencoded` or `text/plain`.
        content_type: String,
    },
}

/// Result of clicking a root-viewport coordinate on a live document.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickOutcome {
    /// The element the click hit, with its frame and process.
    pub hit: DomHit,
    /// The navigation an activation requests. `None` when no element activated
    /// or a listener canceled the click.
    pub navigation: Option<ClickNavigation>,
    /// Whether the click's default action ran (no listener canceled it).
    pub activated: bool,
    /// Whether the child reported any observable change. A `false` answer is
    /// an ignored click (nothing changed, nothing activated).
    pub applied: bool,
}

/// Output of painting and compositing one frame's live document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRenderReceipt {
    /// Frame rendered.
    pub frame_id: FrameId,
    /// Process owning `frame_id`.
    pub process_id: ProcessId,
    /// Rasterized canvas width in device pixels.
    pub width: u32,
    /// Rasterized canvas height in device pixels.
    pub height: u32,
    /// Encoded PNG byte length.
    pub png_bytes: usize,
    /// Pixels differing from the white canvas background.
    pub non_background_pixels: usize,
    /// Display-list items recorded from the live document.
    pub display_items: usize,
    /// Text fragments marked with active selection highlight in the display list.
    pub selected_fragments: usize,
    /// Compositor tiles covering the frame viewport and marked ready.
    pub ready_tiles: usize,
    /// Whether an offscreen GPU frame pass ran for this composite step.
    pub gpu_presented: bool,
    /// Wall-clock render + composite time in microseconds.
    pub render_us: u64,
}

pub(super) type StylesheetCache = Arc<Mutex<HashMap<String, Option<String>>>>;

pub(super) struct LayoutContext<'a> {
    pub document_url: Option<&'a str>,
    pub base_dir: Option<&'a Path>,
    pub system_fonts: bool,
    pub stylesheets: Option<&'a StylesheetCache>,
}

pub(super) struct LaidDocument {
    pub styles: StyleMap,
    pub tree: FragmentTree,
    pub hit_test: HitTestScene,
}

fn build_font_set(system_fonts: bool) -> Result<Arc<FontSet>, InteractionError> {
    crate::viewport_renderer::shared_font_set(system_fonts).map_err(InteractionError::Render)
}

struct ShellStylesheetLoader<'a> {
    base: Url,
    cache: &'a StylesheetCache,
    client: Option<HttpClient>,
}

impl<'a> ShellStylesheetLoader<'a> {
    fn new(base: Url, cache: &'a StylesheetCache) -> Self {
        let platform = if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Linux
        };
        let client = HttpClient::new(UserAgent::chromium_compatible(platform, 131))
            .ok()
            .map(|mut c| {
                c.timeouts = Timeouts {
                    connect: Duration::from_secs(6),
                    read: Duration::from_secs(6),
                    write: Duration::from_secs(6),
                    total: Some(Duration::from_secs(8)),
                };
                c
            });
        Self {
            base,
            cache,
            client,
        }
    }

    fn resolve(&self, parent: Option<&str>, href: &str) -> Option<String> {
        let base = match parent {
            Some(url) => Url::parse_with_base(url, Some(&self.base)).ok()?,
            None => self.base.clone(),
        };
        let resolved = Url::parse_with_base(href.trim(), Some(&base)).ok()?;
        matches!(resolved.protocol().as_str(), "http:" | "https:").then(|| resolved.serialize(true))
    }
}

impl StylesheetLoader for ShellStylesheetLoader<'_> {
    fn resolve_import(&self, parent: Option<&str>, href: &str) -> Option<String> {
        self.resolve(parent, href)
    }

    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        let resolved = self.resolve(None, &request.href)?;
        if let Ok(guard) = self.cache.lock()
            && let Some(cached) = guard.get(&resolved)
        {
            return cached.clone();
        }
        let target_url = Url::parse(&resolved).ok()?;
        let partition =
            NetworkPartitionKey::from_urls(StoragePartitionId::new(1), &self.base, &target_url)?;
        let fetched = self.client.as_mut().and_then(|client| {
            let mut req = FetchRequest::get(&resolved, partition);
            let _ = req.headers.set_str("accept", "text/css,*/*;q=0.1");
            let resp = client.fetch(&req).ok()?;
            if !(200..300).contains(&resp.status) {
                return None;
            }
            Some(String::from_utf8_lossy(&resp.body).into_owned())
        });
        if let Ok(mut guard) = self.cache.lock()
            && guard.len() < 256
        {
            guard.insert(resolved, fetched.clone());
        }
        fetched
    }
}

pub(super) fn layout_live_document(
    document: &Document,
    viewport_width: f64,
    viewport_height: f64,
    context: &LayoutContext<'_>,
) -> Result<LaidDocument, InteractionError> {
    let collected = match (
        context.document_url.and_then(|u| Url::parse(u).ok()),
        context.stylesheets,
    ) {
        (Some(base), Some(cache)) if matches!(base.protocol().as_str(), "http:" | "https:") => {
            let mut loader = ShellStylesheetLoader::new(base, cache);
            collect_stylesheets(document, &mut loader)
        }
        _ if context.base_dir.is_some() => {
            let mut loader = FileLoader::new(context.base_dir.map(Path::to_path_buf), None);
            collect_stylesheets(document, &mut loader)
        }
        _ => {
            let mut loader = NoLoader;
            collect_stylesheets(document, &mut loader)
        }
    }
    .map_err(|err| InteractionError::Render(err.to_string()))?;
    let media = MediaEnvironment {
        width: viewport_width,
        height: viewport_height,
        device_width: viewport_width,
        device_height: viewport_height,
        ..MediaEnvironment::default()
    };
    let sheets = collected.sheets_matching(&media);
    let shadow_sheets = collected.shadow_sheets_matching(&media);
    // Spec: CSS Animations 1 §4.9. CSS animations advance on the document
    // timeline, which the live event loop sets to its virtual frame clock at
    // every rendering opportunity — so each re-render shows the state the
    // previous frame advanced to instead of freezing at the first keyframe.
    let options = ScopedBuildOptions {
        animation_time_ms: document.transition_time_ms(),
        ..ScopedBuildOptions::default()
    };
    let mut styles =
        RenderTree::build_scoped_with_options(document, &sheets, &shadow_sheets, &media, options)
            .map_err(|err| InteractionError::Render(err.to_string()))?;
    let fonts = build_font_set(context.system_fonts)?;
    let arena = LayoutArena::build(document, &styles, Arc::clone(&fonts))
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    let scroll = document.scroll_offset();
    let mut constraint = ConstraintSpace::horizontal(viewport_width);
    constraint.scroll_inline = f64::from(scroll.0);
    constraint.scroll_block = f64::from(scroll.1);
    let mut laid = arena
        .layout(&constraint)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    // Spec: CSS Conditional Rules 5 §5 — when layout establishes query
    // containers, re-cascade with measured container boxes so `@container`
    // visibility/layout matches the painted frame during hit-testing.
    if !laid.query_containers.is_empty() {
        let root = arena.root();
        let mut container_boxes = HashMap::with_capacity(laid.query_containers.len());
        for qc in &laid.query_containers {
            if let Some(slot) = resolve_container_slot(&root, &qc.path) {
                container_boxes.insert(slot, qc.size.clone());
            }
        }
        if !container_boxes.is_empty() {
            let cq_options = ScopedBuildOptions {
                container_boxes,
                animation_time_ms: document.transition_time_ms(),
                ..ScopedBuildOptions::default()
            };
            styles = RenderTree::build_scoped_with_options(
                document,
                &sheets,
                &shadow_sheets,
                &media,
                cq_options,
            )
            .map_err(|err| InteractionError::Render(err.to_string()))?;
            let second_arena = LayoutArena::build(document, &styles, fonts)
                .map_err(|err| InteractionError::Render(err.to_string()))?;
            laid = second_arena
                .layout(&constraint)
                .map_err(|err| InteractionError::Render(err.to_string()))?;
        }
    }
    let mut tree = laid.fragment_tree;
    // Spec: CSS Position 3 §3.5 — anchor `position: fixed` subtrees at the
    // scrolled viewport origin in document space so hit-testing matches the
    // painted viewport frame after scrolling.
    if scroll != (0, 0) {
        restore_fixed_fragments(
            &mut tree.root,
            &styles,
            f64::from(scroll.0),
            f64::from(scroll.1),
        );
    }
    let hit_test = build_hit_test_scene(document, &tree, &styles)?;
    Ok(LaidDocument {
        styles,
        tree,
        hit_test,
    })
}

fn restore_fixed_fragments(fragment: &mut Fragment, styles: &StyleMap, dx: f64, dy: f64) {
    let fixed = fragment
        .node
        .and_then(|node| styles.style(node))
        .is_some_and(|style| {
            matches!(
                style.get("position"),
                Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("fixed")
            )
        });
    if fixed {
        shift_fragment(fragment, dx, dy);
        return;
    }
    for child in &mut fragment.children {
        restore_fixed_fragments(child, styles, dx, dy);
    }
}

fn shift_fragment(fragment: &mut Fragment, dx: f64, dy: f64) {
    fragment.rect.x += dx;
    fragment.rect.y += dy;
    for glyph in &mut fragment.glyphs {
        glyph.x += dx;
        glyph.y += dy;
    }
    for child in &mut fragment.children {
        shift_fragment(child, dx, dy);
    }
}

fn build_hit_test_scene(
    document: &Document,
    tree: &FragmentTree,
    styles: &StyleMap,
) -> Result<HitTestScene, InteractionError> {
    let paint_styles = build_paint_styles_for_document(tree, styles, document);
    let mut builder = DisplayListBuilder::new(tree, &paint_styles);
    builder.set_tree_order(document_tree_order(document, styles)?);
    if !document.element_scroll_offsets().is_empty() {
        let offsets = document
            .element_scroll_offsets()
            .iter()
            .map(|(&slot, &(x, y))| (slot, Point { x, y }))
            .collect();
        builder.set_element_scroll_offsets(offsets);
    }
    let _ = builder.build();
    Ok(builder.hit_test_scene())
}

fn document_tree_order(
    document: &Document,
    styles: &StyleMap,
) -> Result<HashMap<NodeSlot, u32>, DomError> {
    let mut order = HashMap::new();
    let mut next = 0_u32;
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 {
            order.insert(slot, next);
            next = next.saturating_add(1);
            if let Some(shadow) = document.shadow_root_for_rendering(slot)? {
                stack.push(shadow);
            }
        }
        let mut child = document.last_child(slot)?;
        while let Some(c) = child {
            if styles.style(c).is_some() || document.node_type(c)? == 1 {
                stack.push(c);
            }
            child = document.previous_sibling(c)?;
        }
    }
    Ok(order)
}

fn resolve_container_slot(root: &ae_layout::ElementNode<'_>, path: &[usize]) -> Option<NodeSlot> {
    let mut current = root;
    for &idx in path {
        match current.children.get(idx)? {
            ae_layout::Node::Element(el) => current = el,
            ae_layout::Node::Text(_) => return None,
        }
    }
    current.node
}

#[allow(dead_code)]
pub(super) fn hit_test_element(
    laid: &LaidDocument,
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, InteractionError> {
    #[allow(clippy::cast_possible_truncation)]
    hit_test_element_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        document,
        x as f32,
        y as f32,
    )
}

/// Hit-tests document-space CSS coordinate `(doc_x, doc_y)` against a shared
/// paint-order [`HitTestScene`] and [`PaintPropertyTrees`], returning the
/// actual flat-tree hit element (including elements inside Shadow DOM so user
/// clicks focus/activate shadow controls while DOM event dispatch handles
/// listener retargeting per WHATWG DOM §2.9).
pub(super) fn hit_test_element_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    _document: &Document,
    doc_x: f32,
    doc_y: f32,
) -> Result<Option<NodeSlot>, InteractionError> {
    Ok(scene
        .hit_test_point_with(Point { x: doc_x, y: doc_y }, properties)
        .map_err(|err| InteractionError::Render(err.to_string()))?
        .map(|region| region.dom_node))
}

/// Computes transformed, clip-intersected document-space bounds for `slot`
/// directly from a shared [`HitTestScene`] (falling back to descendant visual
/// rects for inline containers such as `<a>` wrapping spans or images).
pub(super) fn node_bounds_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<A11yBounds>, InteractionError> {
    if !document.is_connected(slot)? {
        return Ok(None);
    }
    let query_slot = if document.node_type(slot)? == TEXT_NODE {
        let Some(parent) = document.parent(slot)? else {
            return Ok(None);
        };
        parent
    } else {
        slot
    };
    let mut rects = scene
        .visual_rects_of_with(query_slot, properties)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    if rects.is_empty() {
        for region in &scene.regions {
            if region.visibility_hidden {
                continue;
            }
            if is_ancestor_or_self(document, query_slot, region.dom_node)?
                && let Some(r) = ae_paint::region_visual_rect(region, properties)
                    .map_err(|err| InteractionError::Render(err.to_string()))?
            {
                rects.push(r);
            }
        }
    }
    Ok(union_paint_rects(&rects))
}

fn union_paint_rects(rects: &[Rect]) -> Option<A11yBounds> {
    let first = rects.first()?;
    let mut x0 = first.x0;
    let mut y0 = first.y0;
    let mut x1 = first.x1;
    let mut y1 = first.y1;
    for rect in rects.iter().skip(1) {
        x0 = x0.min(rect.x0);
        y0 = y0.min(rect.y0);
        x1 = x1.max(rect.x1);
        y1 = y1.max(rect.y1);
    }
    Some(A11yBounds {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    })
}

pub(super) fn node_bounds_in_frame(
    root: &Fragment,
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<A11yBounds>, InteractionError> {
    if !document.is_connected(slot)? {
        return Ok(None);
    }
    let mut rects = Vec::new();
    if document.node_type(slot)? == TEXT_NODE {
        if let Some(parent) = document.parent(slot)? {
            collect_text_boxes(root, parent, &mut rects);
            if rects.is_empty() {
                collect_border_boxes(root, parent, &mut rects);
            }
        }
    } else {
        collect_border_boxes(root, slot, &mut rects);
        if rects.is_empty() {
            collect_inline_descendant_boxes(root, document, slot, &mut rects)?;
        }
    }
    Ok(union_rects(&rects))
}

/// Returns `true` when `ancestor` is `candidate` or an inclusive flat-tree
/// ancestor of `candidate` (climbing across `ShadowRoot` boundaries via
/// `shadow_host`).
///
/// Spec: WHATWG DOM §4.2.2 (shadow-including / flat tree).
fn is_ancestor_or_self(
    document: &Document,
    ancestor: NodeSlot,
    mut candidate: NodeSlot,
) -> Result<bool, DomError> {
    for _ in 0..256 {
        if candidate == ancestor {
            return Ok(true);
        }
        if let Some(parent) = document.parent(candidate)? {
            candidate = parent;
        } else if let Some(host) = document.shadow_host(candidate)? {
            candidate = host;
        } else {
            return Ok(false);
        }
    }
    Ok(false)
}

fn collect_inline_descendant_boxes(
    fragment: &Fragment,
    document: &Document,
    target: NodeSlot,
    out: &mut Vec<PhysicalRect>,
) -> Result<(), DomError> {
    if let Some(node) = hit_target_node(fragment)
        && fragment.rect.width > 0.0
        && fragment.rect.height > 0.0
        && is_ancestor_or_self(document, target, node)?
    {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_inline_descendant_boxes(child, document, target, out)?;
    }
    Ok(())
}

pub(super) fn flatten_frame_a11y(
    frame_id: FrameId,
    process_id: ProcessId,
    roots: &[AccessibleNode],
    slots: &BTreeMap<u32, NodeSlot>,
    laid: &LaidDocument,
    document: &Document,
    origin_in_root: (f32, f32),
) -> Result<Vec<StitchedA11yNode>, InteractionError> {
    let focused_slot = document.focused_element();
    let mut out = Vec::new();
    let mut stack: Vec<&AccessibleNode> = roots.iter().rev().collect();
    while let Some(node) = stack.pop() {
        let slot = slots.get(&node.id).copied();
        let local_bounds = match slot {
            Some(target) => {
                node_bounds_with_scene(&laid.hit_test, &laid.hit_test.properties, document, target)?
                    .unwrap_or(A11yBounds::ZERO)
            }
            None => A11yBounds::ZERO,
        };
        out.push(StitchedA11yNode {
            frame_id,
            process_id,
            node_id: node.id,
            role: node.role,
            name: node.name.clone(),
            description: node.description.clone(),
            focused: slot.is_some() && slot == focused_slot,
            bounds_in_root: local_bounds.offset(origin_in_root.0, origin_in_root.1),
        });
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    Ok(out)
}

pub(super) struct LivePaintMetrics {
    pub width: u32,
    pub height: u32,
    pub png_bytes: usize,
    pub non_background_pixels: usize,
    pub display_items: usize,
    pub selected_fragments: usize,
}

pub(super) fn paint_live_document(
    document: &Document,
    laid: &LaidDocument,
    viewport_width: u32,
    viewport_height: u32,
) -> Result<LivePaintMetrics, InteractionError> {
    Ok(paint_live_document_raster(document, laid, viewport_width, viewport_height)?.1)
}

/// [`paint_live_document`] keeping the rasterized pixels.
pub(super) fn paint_live_document_raster(
    document: &Document,
    laid: &LaidDocument,
    viewport_width: u32,
    viewport_height: u32,
) -> Result<(Vec<u8>, LivePaintMetrics), InteractionError> {
    let paint_styles = build_paint_styles(&laid.tree, &laid.styles);
    let selected = collect_selected_slots(&laid.tree.root, document)?;
    let selected_count = selected.len();
    let mut builder = DisplayListBuilder::new(&laid.tree, &paint_styles);
    builder.set_selected_fragments(selected);
    let display_list = builder.build();

    let mut options = RenderOptions::new(f64::from(viewport_width));
    options.viewport_height = f64::from(viewport_height);
    options.canvas_covers_viewport = true;
    options.scroll = Some(document.scroll_offset());
    let rendered = render_live_document_view(document, &options)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    let non_background_pixels = count_non_white_pixels(&rendered.image.pixels);

    let png_bytes = rendered.image.pixels.len();
    Ok((
        rendered.image.pixels,
        LivePaintMetrics {
            width: rendered.image.width,
            height: rendered.image.height,
            png_bytes,
            non_background_pixels,
            display_items: display_list.items.len(),
            selected_fragments: selected_count,
        },
    ))
}

pub(super) fn serialize_live_html(document: &Document) -> Result<String, DomError> {
    let mut child = document.first_child(document.root())?;
    while let Some(slot) = child {
        if document.node_type(slot)? == 1 {
            let mut out = String::from("<!doctype html>");
            out.push_str(&document.outer_html(slot)?);
            return Ok(out);
        }
        child = document.next_sibling(slot)?;
    }
    Ok("<!doctype html><html><body></body></html>".to_owned())
}

fn count_non_white_pixels(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count()
}

fn build_paint_styles(tree: &FragmentTree, cascade: &StyleMap) -> ae_paint::StyleMap {
    let mut out = ae_paint::StyleMap::new();
    let mut index = 0_u32;
    key_paint_fragment(&tree.root, None, cascade, None, &mut index, &mut out);
    out
}

fn build_paint_styles_for_document(
    tree: &FragmentTree,
    cascade: &StyleMap,
    document: &Document,
) -> ae_paint::StyleMap {
    let mut out = ae_paint::StyleMap::new();
    let mut index = 0_u32;
    let propagated_overflow = viewport_overflow_source(document, cascade);
    key_paint_fragment(
        &tree.root,
        None,
        cascade,
        propagated_overflow,
        &mut index,
        &mut out,
    );
    out
}

fn key_paint_fragment(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    cascade: &StyleMap,
    propagated_overflow: Option<NodeSlot>,
    index: &mut u32,
    out: &mut ae_paint::StyleMap,
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    let governing = fragment.node.or(inherited);
    if let Some(node) = governing
        && let Some(style) = cascade.style(node)
    {
        if propagated_overflow == Some(node) {
            let mut stripped = (**style).clone();
            let _ = stripped.properties.remove("overflow");
            let _ = stripped.properties.remove("overflow-x");
            let _ = stripped.properties.remove("overflow-y");
            out.insert(slot, Arc::new(stripped));
        } else {
            out.insert(slot, Arc::clone(style));
        }
    }
    for child in &fragment.children {
        key_paint_fragment(child, governing, cascade, propagated_overflow, index, out);
    }
}

fn collect_selected_slots(
    root: &Fragment,
    document: &Document,
) -> Result<HashSet<NodeSlot>, DomError> {
    let mut selected = HashSet::new();
    let mut index = 0_u32;
    walk_selected(root, document, &mut index, &mut selected)?;
    Ok(selected)
}

fn walk_selected(
    fragment: &Fragment,
    document: &Document,
    index: &mut u32,
    selected: &mut HashSet<NodeSlot>,
) -> Result<(), DomError> {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    if matches!(fragment.kind, FragmentKind::Text)
        && let Some(node) = fragment.node
        && text_owner_overlaps_selection(document, node)?
    {
        let _ = selected.insert(slot);
    }
    for child in &fragment.children {
        walk_selected(child, document, index, selected)?;
    }
    Ok(())
}

fn text_owner_overlaps_selection(document: &Document, owner: NodeSlot) -> Result<bool, DomError> {
    let Some(range) = document.selection().range() else {
        return Ok(false);
    };
    if range.is_collapsed() {
        return Ok(false);
    }
    match document.selection_contains_node(owner) {
        Ok(true) => return Ok(true),
        Ok(false) | Err(DomError::WrongDocument) => {}
        Err(other) => return Err(other),
    }
    let start_parent = document.parent(range.start().node)?;
    let end_parent = document.parent(range.end().node)?;
    Ok(start_parent == Some(owner) || end_parent == Some(owner))
}

/// Returns the DOM element that owns `fragment` for legacy fragment-tree bounds
/// lookup (`node_bounds_in_frame`).
fn hit_target_node(fragment: &Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_some() {
        return None;
    }
    if matches!(fragment.kind, FragmentKind::Text) {
        return fragment.node;
    }
    element_border_box(fragment)
}

fn collect_border_boxes(fragment: &Fragment, target: NodeSlot, out: &mut Vec<PhysicalRect>) {
    if element_border_box(fragment) == Some(target) {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_border_boxes(child, target, out);
    }
}

fn collect_text_boxes(fragment: &Fragment, owner: NodeSlot, out: &mut Vec<PhysicalRect>) {
    if matches!(fragment.kind, FragmentKind::Text) && fragment.node == Some(owner) {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_text_boxes(child, owner, out);
    }
}

fn element_border_box(fragment: &Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_none()
        && matches!(
            fragment.kind,
            FragmentKind::Block
                | FragmentKind::Float { .. }
                | FragmentKind::InlineBlock
                | FragmentKind::Flex
                | FragmentKind::Grid
                | FragmentKind::Table
                | FragmentKind::TableRow
                | FragmentKind::TableCell
                | FragmentKind::Math
        )
    {
        fragment.node
    } else {
        None
    }
}

#[allow(clippy::cast_possible_truncation)]
fn union_rects(rects: &[PhysicalRect]) -> Option<A11yBounds> {
    let first = rects.first()?;
    let mut x0 = first.x;
    let mut y0 = first.y;
    let mut x1 = first.x + first.width;
    let mut y1 = first.y + first.height;
    for rect in rects.iter().skip(1) {
        x0 = x0.min(rect.x);
        y0 = y0.min(rect.y);
        x1 = x1.max(rect.x + rect.width);
        y1 = y1.max(rect.y + rect.height);
    }
    Some(A11yBounds {
        x: x0 as f32,
        y: y0 as f32,
        width: (x1 - x0) as f32,
        height: (y1 - y0) as f32,
    })
}

/// Returns `true` for HTML tags whose text is never rendered to the user.
fn is_non_rendered_tag(document: &Document, slot: NodeSlot) -> bool {
    let Ok(1) = document.node_type(slot) else {
        return false;
    };
    let Ok(name) = document.element_local_name(slot) else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "head" | "title" | "script" | "style" | "noscript" | "template"
    )
}

/// Returns `true` when `slot` is non-rendered in the live cascade.
///
/// Spec: WHATWG HTML §15.3.1 & CSS Display 3 §2.6 — the `[hidden]` attribute
/// maps to a UA-origin `display: none` rule, which author `display` rules
/// (such as `.d-flex` / `.d-block` / custom elements) may override. Checking
/// computed `display: none` when styles are available skips truly hidden
/// subtrees while preserving rendered elements whose author CSS overrides
/// `[hidden]`.
fn is_non_rendered_in_layout(document: &Document, styles: &StyleMap, slot: NodeSlot) -> bool {
    if is_non_rendered_tag(document, slot) {
        return true;
    }
    let Ok(1) = document.node_type(slot) else {
        return false;
    };
    if let Some(style) = styles.style(slot) {
        if let Some(PropertyValue::Keyword(kw)) = style.get("display") {
            return kw.eq_ignore_ascii_case("none");
        }
        return false;
    }
    document.attribute(slot, "hidden").ok().flatten().is_some()
}

/// Collects visible text from `document`, skipping non-rendered subtrees
/// (`head`, `script`, `style`, `noscript`, `template`, `title`, and computed
/// `display: none` / `[hidden]` elements).
#[allow(dead_code)]
pub(super) fn collect_visible_text(
    document: &Document,
    styles: Option<&StyleMap>,
) -> Result<String, DomError> {
    let mut out = String::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let skipped = match styles {
            Some(map) => is_non_rendered_in_layout(document, map, slot),
            None => {
                is_non_rendered_tag(document, slot)
                    || (document.node_type(slot).ok() == Some(1)
                        && document.attribute(slot, "hidden").ok().flatten().is_some())
            }
        };
        if skipped {
            continue;
        }
        if document.node_type(slot)? == TEXT_NODE {
            let trimmed = document.character_data(slot)?.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(trimmed);
            }
            continue;
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(out)
}

/// Returns the normalized origin (`scheme://host[:port]`) of an HTTP(S) URL.
pub(super) fn url_origin(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    let proto = parsed.protocol();
    if !matches!(proto.as_str(), "http:" | "https:") {
        return None;
    }
    let host = parsed.hostname();
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{proto}//{host}:{port}")),
        None => Some(format!("{proto}//{host}")),
    }
}

pub(super) fn is_unsafe_journey_href(href_lower: &str) -> bool {
    let path_lower = href_lower.split(['?', '#']).next().unwrap_or(href_lower);
    let has_binary_extension = [
        ".pdf", ".dmg", ".pkg", ".zip", ".exe", ".msi", ".tar.gz", ".tar", ".gz", ".bz2", ".xz",
        ".7z", ".rar", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".csv", ".iso", ".apk",
        ".deb", ".rpm", ".mp4", ".mp3", ".wav", ".mov", ".avi", ".png", ".jpg", ".jpeg", ".gif",
        ".webp", ".svg",
    ]
    .iter()
    .any(|ext| path_lower.ends_with(ext));
    if has_binary_extension {
        return true;
    }
    [
        "/download",
        "/logout",
        "/signout",
        "/sign-out",
        "/login",
        "/signin",
        "/sign-in",
        "/signup",
        "/sign-up",
        "/register",
        "/onboarding",
        "/checkout",
        "/auth",
        "/account/",
        "/accounts/",
        "createaccount",
        "create-account",
        "create_account",
        "userlogin",
        "userlogout",
        "action=edit",
        "action=submit",
        "returnto=",
        "/pong/click",
        "/adclick",
        "/ad-click",
        "/ads/click",
        "/ad/click",
        "/sponsored/",
        "/track/click",
        "doubleclick",
    ]
    .iter()
    .any(|token| href_lower.contains(token))
}

/// Whether an `<a>` element is marked as a paid/ad link (`rel="sponsored"`,
/// WHATWG HTML §4.6.7.15) or as pointing to the active page itself
/// (`aria-current="page"`, WAI-ARIA 1.2 §6.6).
fn is_non_navigational_journey_anchor(
    document: &Document,
    slot: NodeSlot,
) -> Result<bool, DomError> {
    if let Some(rel) = document.attribute(slot, "rel")?
        && rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("sponsored"))
    {
        return Ok(true);
    }
    if let Some(current) = document.attribute(slot, "aria-current")?
        && current.trim().eq_ignore_ascii_case("page")
    {
        return Ok(true);
    }
    Ok(false)
}

/// Whether an `<a>` element carries an active/current-page navigation class
/// (common in documentation sidebars such as mdBook, Sphinx, and Bootstrap where
/// a link like `title-page.html` aliases the current index URL). Such links are
/// deprioritized behind non-active distinct-path links rather than skipped outright.
fn is_active_navigation_anchor(document: &Document, slot: NodeSlot) -> Result<bool, DomError> {
    if let Some(classes) = document.attribute(slot, "class")?
        && classes.split_ascii_whitespace().any(|token| {
            token.eq_ignore_ascii_case("active")
                || token.eq_ignore_ascii_case("current")
                || token.eq_ignore_ascii_case("is-active")
        })
    {
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn normalized_pathname(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    let pathname = parsed.pathname();
    let trimmed = pathname.trim_end_matches('/');
    Some(if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    })
}

/// Locates a clickable viewport point `(vx, vy)` for a visible safe `<a href>`
/// navigating to a different URL within `allowed_origins` (or the current
/// document's origin when `allowed_origins` is empty), preferring links with
/// a distinct pathname and readable label over same-path query/logo links.
#[allow(dead_code)]
pub(super) fn find_visible_same_origin_link_point(
    laid: &LaidDocument,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    allowed_origins: &[String],
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    find_visible_same_origin_link_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        document,
        frame_url,
        viewport,
        scroll,
        false,
        allowed_origins,
    )
}

/// Shared-scene counterpart to [`find_visible_same_origin_link_point`] allowing
/// callers to reuse [`crate::ViewportRenderer::cached_hit_test_scene`] with
/// zero duplicate layout.
#[allow(clippy::too_many_arguments)]
pub(super) fn find_visible_same_origin_link_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
    allowed_origins: &[String],
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let default_origin = url_origin(frame_url);
    let current_no_hash = frame_url.split('#').next().unwrap_or(frame_url);
    let current_path = normalized_pathname(frame_url);
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };
    let mut fallback_distinct_path: Option<(f32, f32, String, String)> = None;
    let mut fallback_new_tab: Option<(f32, f32, String, String)> = None;
    let mut fallback_same_path: Option<(f32, f32, String, String)> = None;

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && let Some(raw_href) = document.attribute(slot, "href")?
            && let Some(nav) = super::resolve_click_navigation(
                frame_url,
                raw_href,
                document.attribute(slot, "target")?,
            )
        {
            let opens_new_tab = matches!(nav, ClickNavigation::NewTab(_));
            let resolved = match nav {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            let target_no_hash = resolved.split('#').next().unwrap_or(&resolved);
            let target_lower = resolved.to_ascii_lowercase();
            let origin_ok = url_origin(&resolved).is_some_and(|origin| {
                if allowed_origins.is_empty() {
                    default_origin
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(&origin))
                } else {
                    allowed_origins
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
                }
            });
            if origin_ok
                && target_no_hash != current_no_hash
                && !is_unsafe_journey_href(&target_lower)
                && !is_non_navigational_journey_anchor(document, slot)?
            {
                let text = document.text_content(slot).unwrap_or_default();
                let text_trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let target_path = normalized_pathname(&resolved);
                let distinct_path = current_path.is_some() && target_path != current_path;
                if let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )? {
                    let is_active_nav = is_active_navigation_anchor(document, slot)?;
                    if distinct_path && !text_trimmed.is_empty() && !is_active_nav && !opens_new_tab
                    {
                        return Ok(Some((vx, vy, resolved, text_trimmed)));
                    }
                    if distinct_path && !opens_new_tab && fallback_distinct_path.is_none() {
                        fallback_distinct_path = Some((vx, vy, resolved, text_trimmed));
                    } else if distinct_path && opens_new_tab && fallback_new_tab.is_none() {
                        fallback_new_tab = Some((vx, vy, resolved, text_trimmed));
                    } else if !distinct_path && fallback_same_path.is_none() {
                        fallback_same_path = Some((vx, vy, resolved, text_trimmed));
                    }
                }
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(fallback_distinct_path
        .or(fallback_new_tab)
        .or(fallback_same_path))
}

/// Locates a clickable viewport point `(vx, vy)` for the first visible enabled
/// text/search `<input>` or `<textarea>` control.
#[allow(dead_code)]
pub(super) fn find_visible_text_input_point(
    laid: &LaidDocument,
    document: &Document,
    viewport: (u32, u32),
    scroll: (i32, i32),
) -> Result<Option<(f32, f32, String)>, InteractionError> {
    find_visible_text_input_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        document,
        viewport,
        scroll,
        false,
    )
}

/// Shared-scene counterpart to [`find_visible_text_input_point`].
#[allow(clippy::too_many_arguments)]
pub(super) fn find_visible_text_input_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
) -> Result<Option<(f32, f32, String)>, InteractionError> {
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1 && document.attribute(slot, "disabled")?.is_none() {
            let name = document.element_local_name(slot)?;
            let is_text_input = name == "textarea"
                || (name == "input"
                    && matches!(
                        document
                            .attribute(slot, "type")?
                            .map_or("text", |t| t)
                            .to_ascii_lowercase()
                            .as_str(),
                        "" | "text" | "search" | "url" | "email" | "tel"
                    ));
            if is_text_input
                && let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )?
            {
                let label = document
                    .attribute(slot, "id")?
                    .or(document.attribute(slot, "name")?)
                    .unwrap_or(name)
                    .to_owned();
                return Ok(Some((vx, vy, label)));
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(None)
}

fn clickable_slot_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    document: &Document,
    slot: NodeSlot,
    viewport: (f64, f64),
    scroll: (f64, f64),
) -> Result<Option<(f32, f32)>, InteractionError> {
    let (vw, vh) = viewport;
    let (sx, sy) = scroll;
    let mut rects = scene
        .visual_rects_of_with(slot, properties)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    if !rects
        .iter()
        .any(|r| (r.x1 - r.x0) >= 2.0 && (r.y1 - r.y0) >= 2.0)
    {
        for region in &scene.regions {
            if region.visibility_hidden || region.pointer_events_none {
                continue;
            }
            if is_ancestor_or_self(document, slot, region.dom_node)?
                && let Some(r) = ae_paint::region_visual_rect(region, properties)
                    .map_err(|err| InteractionError::Render(err.to_string()))?
                && (r.x1 - r.x0) >= 2.0
                && (r.y1 - r.y0) >= 2.0
            {
                rects.push(r);
            }
        }
    }
    for rect in rects {
        let left = f64::from(rect.x0).max(sx + 2.0);
        let top = f64::from(rect.y0).max(sy + 2.0);
        let right = f64::from(rect.x1).min(sx + vw - 2.0);
        let bottom = f64::from(rect.y1).min(sy + vh - 2.0);
        let vis_w = right - left;
        let vis_h = bottom - top;
        if vis_w < 2.0 || vis_h < 2.0 {
            continue;
        }
        let probes = [
            (left + vis_w * 0.5, top + vis_h * 0.5),
            (left + vis_w * 0.25, top + vis_h * 0.5),
            (left + vis_w * 0.75, top + vis_h * 0.5),
            (left + vis_w * 0.5, top + vis_h * 0.25),
            (left + vis_w * 0.5, top + vis_h * 0.75),
            (
                left + 4.0_f64.min(vis_w * 0.5),
                top + 4.0_f64.min(vis_h * 0.5),
            ),
        ];
        for (cx, cy) in probes {
            #[allow(clippy::cast_possible_truncation)]
            if let Some(hit_slot) =
                hit_test_element_with_scene(scene, properties, document, cx as f32, cy as f32)?
                && is_ancestor_or_self(document, slot, hit_slot)?
            {
                #[allow(clippy::cast_possible_truncation)]
                return Ok(Some(((cx - sx) as f32, (cy - sy) as f32)));
            }
        }
    }
    Ok(None)
}

/// Pushes the flat-tree children of `slot` onto `stack` in reverse order so
/// DFS visits them in rendered document order (including attached Shadow DOM
/// subtrees and `<slot>` projections).
///
/// Spec: WHATWG DOM §4.2.2 (flat tree / slot assignment).
fn push_children_reversed(
    document: &Document,
    slot: NodeSlot,
    stack: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
    if document.node_type(slot)? == 1 {
        if let Some(shadow) = document.shadow_root_for_rendering(slot)? {
            stack.push(shadow);
            return Ok(());
        }
        if document.element_local_name(slot)? == "slot" {
            let assigned = document.slot_assigned_nodes(slot, false)?;
            if !assigned.is_empty() {
                for node in assigned.into_iter().rev() {
                    stack.push(node);
                }
                return Ok(());
            }
        }
    }
    let mut child = document.first_child(slot)?;
    let mut children = Vec::new();
    while let Some(node) = child {
        children.push(node);
        child = document.next_sibling(node)?;
    }
    for node in children.into_iter().rev() {
        stack.push(node);
    }
    Ok(())
}

/// Locates a clickable viewport coordinate `(vx, vy)` for the first visible
/// `<a href>` matching `query` (by link text or resolved href, case-insensitive).
///
/// Only returns links whose transformed, clipped fragment rects lie inside the
/// current viewport and whose hit-test point actually lands inside that link.
#[allow(dead_code)]
pub(super) fn find_visible_link_point(
    laid: &LaidDocument,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    query: &str,
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    find_visible_link_point_with_scene(
        &laid.hit_test,
        &laid.hit_test.properties,
        Some(&laid.styles),
        document,
        frame_url,
        viewport,
        scroll,
        false,
        query,
    )
}

/// Shared-scene counterpart to [`find_visible_link_point`].
#[allow(clippy::too_many_arguments)]
pub(super) fn find_visible_link_point_with_scene(
    scene: &HitTestScene,
    properties: &PaintPropertyTrees,
    styles: Option<&StyleMap>,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    scroll_baked: bool,
    query: &str,
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let needle = query.trim().to_ascii_lowercase();
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let (sx, sy) = if scroll_baked {
        (0.0, 0.0)
    } else {
        (f64::from(scroll.0), f64::from(scroll.1))
    };

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if styles.map_or_else(
            || is_non_rendered_tag(document, slot),
            |map| is_non_rendered_in_layout(document, map, slot),
        ) {
            continue;
        }
        if document.node_type(slot)? == 1
            && document.element_local_name(slot)? == "a"
            && let Some(raw_href) = document.attribute(slot, "href")?
            && let Some(nav) = super::resolve_click_navigation(frame_url, raw_href, None)
        {
            let resolved = match nav {
                ClickNavigation::Load(url)
                | ClickNavigation::Fragment(url)
                | ClickNavigation::NewTab(url)
                | ClickNavigation::Post { url, .. } => url,
            };
            let text = document.text_content(slot).unwrap_or_default();
            let text_trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let matches = needle.is_empty()
                || text_trimmed.to_ascii_lowercase().contains(&needle)
                || resolved.to_ascii_lowercase().contains(&needle);
            if matches
                && let Some((vx, vy)) = clickable_slot_point_with_scene(
                    scene,
                    properties,
                    document,
                    slot,
                    (vw, vh),
                    (sx, sy),
                )?
            {
                return Ok(Some((vx, vy, resolved, text_trimmed)));
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_visible_link_tracks_transform_and_skips_overflow_clipped_link()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            #clipbox { width: 120px; height: 30px; overflow: hidden; }
            .spacer { height: 60px; }
            #hidden-link { display: block; width: 100px; height: 24px; }
            #shifted-link {
                display: block;
                position: absolute;
                left: 10px;
                top: 40px;
                width: 80px;
                height: 24px;
                transform: translate(110px, 30px);
            }
        </style></head><body>
            <div id="clipbox">
                <div class="spacer"></div>
                <a id="hidden-link" href="/clipped">Clipped</a>
            </div>
            <a id="shifted-link" href="/moved">Moved</a>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let ctx = LayoutContext {
            document_url: Some("https://example.test/"),
            base_dir: None,
            stylesheets: None,
            system_fonts: false,
        };
        let laid = layout_live_document(&doc, 320.0, 200.0, &ctx)?;

        // Clipped link lies outside `#clipbox` height=30px and must NOT be clickable.
        let clipped = find_visible_link_point(
            &laid,
            &doc,
            "https://example.test/",
            (320, 200),
            (0, 0),
            "clipped",
        )?;
        assert!(clipped.is_none(), "clipped link should not be reported");

        // Transformed link moves from (10,40)..(90,64) to (120,70)..(200,94).
        let (vx, vy, href, _) = find_visible_link_point(
            &laid,
            &doc,
            "https://example.test/",
            (320, 200),
            (0, 0),
            "moved",
        )?
        .ok_or("transformed link not found")?;
        assert_eq!(href, "https://example.test/moved");
        assert!(
            (120.0..=200.0).contains(&vx) && (70.0..=94.0).contains(&vy),
            "expected transformed click point in [120,200]x[70,94], got ({vx}, {vy})"
        );
        Ok(())
    }

    #[test]
    fn shadow_dom_text_input_link_and_visible_text_are_discoverable_and_clickable()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            #host { display: block; width: 320px; }
        </style></head><body>
            <div id="host">
                <template shadowrootmode="open">
                    <style>
                        input { display: block; width: 200px; height: 28px; }
                        a { display: block; width: 180px; height: 24px; }
                    </style>
                    <input id="shadow-search" type="search" placeholder="Search">
                    <a id="shadow-link" href="/watch?v=1">Watch Video</a>
                    <slot></slot>
                </template>
                <p>Slotted Light Text</p>
            </div>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let ctx = LayoutContext {
            document_url: Some("https://example.test/"),
            base_dir: None,
            stylesheets: None,
            system_fonts: false,
        };
        let laid = layout_live_document(&doc, 360.0, 240.0, &ctx)?;

        let visible = collect_visible_text(&doc, Some(&laid.styles))?;
        assert!(
            visible.contains("Watch Video") && visible.contains("Slotted Light Text"),
            "flat-tree visible text missing shadow/slotted content: {visible:?}"
        );

        let (ix, iy, label) = find_visible_text_input_point(&laid, &doc, (360, 240), (0, 0))?
            .ok_or("shadow DOM <input> not found")?;
        assert_eq!(label, "shadow-search");
        let hit_input = hit_test_element(&laid, &doc, f64::from(ix), f64::from(iy))?
            .ok_or("hit-test missed shadow DOM <input>")?;
        assert_eq!(doc.element_local_name(hit_input)?, "input");

        let (lx, ly, href, link_text) = find_visible_same_origin_link_point(
            &laid,
            &doc,
            "https://example.test/",
            (360, 240),
            (0, 0),
            &[],
        )?
        .ok_or("shadow DOM <a> not found")?;
        assert_eq!(href, "https://example.test/watch?v=1");
        assert_eq!(link_text, "Watch Video");
        let hit_link = hit_test_element(&laid, &doc, f64::from(lx), f64::from(ly))?
            .ok_or("hit-test missed shadow DOM <a>")?;
        assert_eq!(doc.element_local_name(hit_link)?, "a");
        Ok(())
    }

    #[test]
    fn same_origin_link_skips_account_login_and_edit_utility_urls()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            a { display: block; width: 200px; height: 24px; }
        </style></head><body>
            <a href="/w/index.php?title=Special:CreateAccount&amp;returnto=Web_browser">Create account</a>
            <a href="/w/index.php?title=Special:UserLogin&amp;returnto=Web_browser">Log in</a>
            <a href="/w/index.php?title=Web_browser&amp;action=edit">Edit</a>
            <a href="/wiki/World_Wide_Web">World Wide Web</a>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let ctx = LayoutContext {
            document_url: Some("https://en.example.test/wiki/Web_browser"),
            base_dir: None,
            stylesheets: None,
            system_fonts: false,
        };
        let laid = layout_live_document(&doc, 360.0, 240.0, &ctx)?;
        let (_, _, href, label) = find_visible_same_origin_link_point(
            &laid,
            &doc,
            "https://en.example.test/wiki/Web_browser",
            (360, 240),
            (0, 0),
            &[],
        )?
        .ok_or("content link not found")?;
        assert_eq!(href, "https://en.example.test/wiki/World_Wide_Web");
        assert_eq!(label, "World Wide Web");
        Ok(())
    }

    #[test]
    fn same_origin_link_skips_binary_and_pdf_downloads() -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            a { display: block; width: 200px; height: 24px; }
        </style></head><body>
            <a href="/reports/annual.pdf">Annual Report PDF</a>
            <a href="/reports/letter.pdf?v=2">Letter PDF</a>
            <a href="/files/archive.tar.gz">Archive</a>
            <a href="/docs/pdf-viewer">PDF Viewer Guide</a>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let ctx = LayoutContext {
            document_url: Some("https://example.test/"),
            base_dir: None,
            stylesheets: None,
            system_fonts: false,
        };
        let laid = layout_live_document(&doc, 360.0, 240.0, &ctx)?;
        let (_, _, href, label) = find_visible_same_origin_link_point(
            &laid,
            &doc,
            "https://example.test/",
            (360, 240),
            (0, 0),
            &[],
        )?
        .ok_or("HTML content link not found")?;
        assert_eq!(href, "https://example.test/docs/pdf-viewer");
        assert_eq!(label, "PDF Viewer Guide");
        Ok(())
    }

    #[test]
    fn same_origin_link_skips_sponsored_ad_clicks_and_aria_current_page()
    -> Result<(), Box<dyn std::error::Error>> {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            a { display: block; width: 200px; height: 24px; }
        </style></head><body>
            <a href="/pong/click?code=abc123">Sponsor Banner</a>
            <a href="/partner-offer" rel="noopener sponsored">Sponsored Offer</a>
            <a href="/book/title-page.html" aria-current="page">Title Page</a>
            <a href="/book/intro.html" class="active">Active Chapter</a>
            <a href="/en-US/advertising" target="_blank">Ad Info</a>
            <a href="/docs/css">CSS Reference</a>
        </body></html>"#;

        let mut doc = Document::new()?;
        doc.set_document_html(html)?;
        let ctx = LayoutContext {
            document_url: Some("https://example.test/book/"),
            base_dir: None,
            stylesheets: None,
            system_fonts: false,
        };
        let laid = layout_live_document(&doc, 360.0, 240.0, &ctx)?;
        let (_, _, href, label) = find_visible_same_origin_link_point(
            &laid,
            &doc,
            "https://example.test/book/",
            (360, 240),
            (0, 0),
            &[],
        )?
        .ok_or("real navigation link not found")?;
        assert_eq!(href, "https://example.test/docs/css");
        assert_eq!(label, "CSS Reference");
        Ok(())
    }
}
