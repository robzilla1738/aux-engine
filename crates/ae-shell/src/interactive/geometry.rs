//! Live layout, DOM hit-testing, accessibility bounding boxes, and frame paint.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ae_a11y::{AccessibleNode, Role};
use ae_base::{FrameId, NodeSlot, ProcessId, StoragePartitionId};
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_net::client::{FetchRequest, HttpClient, Timeouts};
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_paint::{DisplayListBuilder, fragment_slot};
use ae_render_tree::{RenderTree, ScopedBuildOptions, StyleMap};
use ae_runtime::dom::layout_tree::LayoutArena;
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
    /// Frame-local DOM element slot, if an element border box matched.
    pub element: Option<NodeSlot>,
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
}

fn cached_system_font_set() -> Option<Arc<FontSet>> {
    static SET: OnceLock<Option<Arc<FontSet>>> = OnceLock::new();
    SET.get_or_init(|| {
        let builtin = FontSet::builtin().ok()?;
        let faces = ae_text::discover_system_fonts()
            .map(|system| ae_text::load_standard_system_faces(&system))
            .unwrap_or_default();
        if faces.is_empty() {
            return Some(Arc::new(builtin));
        }
        let mut set = FontSet::new(faces);
        for idx in 0..builtin.len() {
            if let Some(face) = builtin.get(idx) {
                set.push(face.clone());
            }
        }
        Some(Arc::new(set))
    })
    .clone()
}

fn cached_builtin_font_set() -> Result<Arc<FontSet>, InteractionError> {
    static SET: OnceLock<Option<Arc<FontSet>>> = OnceLock::new();
    if let Some(set) = SET
        .get_or_init(|| FontSet::builtin().ok().map(Arc::new))
        .clone()
    {
        return Ok(set);
    }
    FontSet::builtin()
        .map(Arc::new)
        .map_err(|err| InteractionError::Render(err.to_string()))
}

fn build_font_set(system_fonts: bool) -> Result<Arc<FontSet>, InteractionError> {
    if system_fonts && let Some(set) = cached_system_font_set() {
        return Ok(set);
    }
    cached_builtin_font_set()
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
    let constraint = ConstraintSpace::horizontal(viewport_width);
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
    Ok(LaidDocument {
        styles,
        tree: laid.fragment_tree,
    })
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

pub(super) fn hit_test_element(
    laid: &LaidDocument,
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, InteractionError> {
    let hit = hit_test_stacking_context(&laid.tree.root, document, x, y, &laid.styles, true);
    hit.map(|slot| document.retarget(slot, document.root()))
        .transpose()
        .map_err(InteractionError::Dom)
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

fn is_ancestor_or_self(
    document: &Document,
    ancestor: NodeSlot,
    mut candidate: NodeSlot,
) -> Result<bool, DomError> {
    for _ in 0..256 {
        if candidate == ancestor {
            return Ok(true);
        }
        let Some(parent) = document.parent(candidate)? else {
            return Ok(false);
        };
        candidate = parent;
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
                node_bounds_in_frame(&laid.tree.root, document, target)?.unwrap_or(A11yBounds::ZERO)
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

    Ok(LivePaintMetrics {
        width: rendered.image.width,
        height: rendered.image.height,
        png_bytes: rendered.image.pixels.len(),
        non_background_pixels,
        display_items: display_list.items.len(),
        selected_fragments: selected_count,
    })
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
    key_paint_fragment(&tree.root, None, cascade, &mut index, &mut out);
    out
}

fn key_paint_fragment(
    fragment: &Fragment,
    inherited: Option<NodeSlot>,
    cascade: &StyleMap,
    index: &mut u32,
    out: &mut ae_paint::StyleMap,
) {
    let slot = fragment_slot(*index);
    *index = index.saturating_add(1);
    let governing = fragment.node.or(inherited);
    if let Some(node) = governing
        && let Some(style) = cascade.style(node)
    {
        out.insert(slot, Arc::clone(style));
    }
    for child in &fragment.children {
        key_paint_fragment(child, governing, cascade, index, out);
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

/// Walks fragments in CSS 2.2 Appendix E stacking-order approximation:
/// skips `pointer-events: none` and `visibility: hidden`/`collapse` nodes, and
/// tracks effective `z-index` so higher-layer fixed/sticky headers win over
/// later normal-flow content (CSS 2.2 §9.9.1, §11.2, CSSOM View §10).
/// Resolves pointer hit-testing within one CSS stacking context rooted at
/// `root`, honoring CSS 2.2 §9.9.1 (local `z-index` stacking contexts),
/// CSS 2.2 §E.2 (painting order: negative-z < background < blocks < floats <
/// inline < positioned/auto < positive-z), CSS Overflow 3 §3.1 (`overflow:
/// hidden | clip`), and CSS UI 4 §5.1 / CSS 2.2 §11.2 (`pointer-events`,
/// `visibility`).
fn hit_test_stacking_context(
    root: &Fragment,
    document: &Document,
    x: f64,
    y: f64,
    styles: &StyleMap,
    is_document_root: bool,
) -> Option<NodeSlot> {
    if !is_document_root
        && let Some(node) = root.node
        && !is_viewport_overflow_element(document, node)
        && clipped_by_overflow(styles, node, root.rect, x, y)
    {
        return None;
    }
    let mut best: Option<((i32, u8), NodeSlot)> = None;
    // The stacking context root's own border box paints at layer (0, 0) —
    // above its negative-z descendants (`z < 0` in CSS 2.2 §E.2 step 2? Wait:
    // step 1 is background of root, step 2 is negative-z children, step 3 is
    // normal blocks — using (-1, 0) for root border box lets negative-z stay
    // behind normal flow while still allowing a non-negative child to beat the
    // root's own box cleanly).
    if let Some(node) = hit_target_node(root)
        && rect_contains(root.rect, x, y)
        && !is_pointer_events_none(styles, node)
        && !is_visibility_hidden(styles, node)
    {
        best = Some(((i32::MIN, 0), node));
    }
    for child in &root.children {
        visit_in_stacking_context(child, document, x, y, styles, 0, &mut best);
    }
    best.map(|(_, slot)| slot)
}

fn visit_in_stacking_context(
    fragment: &Fragment,
    document: &Document,
    x: f64,
    y: f64,
    styles: &StyleMap,
    inherited_rank: u8,
    best: &mut Option<((i32, u8), NodeSlot)>,
) {
    if let Some(node) = fragment.node
        && !is_viewport_overflow_element(document, node)
        && clipped_by_overflow(styles, node, fragment.rect, x, y)
    {
        return;
    }
    if let Some(node) = fragment.node
        && let Some(sc_order) = child_stacking_context_order(styles, node)
    {
        if let Some(hit) = hit_test_stacking_context(fragment, document, x, y, styles, false)
            && best.is_none_or(|(cur, _)| sc_order >= cur)
        {
            *best = Some((sc_order, hit));
        }
        return;
    }
    let own_rank = if fragment
        .node
        .is_some_and(|node| is_positioned(styles, node))
    {
        3
    } else {
        match fragment.kind {
            FragmentKind::Float { .. } => 1,
            FragmentKind::InlineBlock | FragmentKind::Text => 2,
            _ => 0,
        }
    };
    let effective_rank = inherited_rank.max(own_rank);
    if let Some(node) = hit_target_node(fragment)
        && rect_contains(fragment.rect, x, y)
        && !is_pointer_events_none(styles, node)
        && !is_visibility_hidden(styles, node)
    {
        let order = (0, effective_rank);
        if best.is_none_or(|(cur, _)| order >= cur) {
            *best = Some((order, node));
        }
    }
    for child in &fragment.children {
        visit_in_stacking_context(child, document, x, y, styles, effective_rank, best);
    }
}

/// Returns `Some((z_index, layer_rank))` when `node` establishes a CSS
/// stacking context (CSS 2.2 §9.9.1, CSS Compositing 1 §3.1).
fn child_stacking_context_order(styles: &StyleMap, node: NodeSlot) -> Option<(i32, u8)> {
    let positioned = is_positioned(styles, node);
    if positioned && let Some(z) = explicit_z_index(styles, node) {
        return Some((z, 3));
    }
    let style = styles.style(node)?;
    if let Some(PropertyValue::Keyword(kw)) = style.get("isolation")
        && kw.eq_ignore_ascii_case("isolate")
    {
        return Some((0, if positioned { 3 } else { 0 }));
    }
    None
}

fn is_viewport_overflow_element(document: &Document, node: NodeSlot) -> bool {
    document
        .element_local_name(node)
        .is_ok_and(|name| name.eq_ignore_ascii_case("html") || name.eq_ignore_ascii_case("body"))
}

fn is_positioned(styles: &StyleMap, node: NodeSlot) -> bool {
    styles
        .style(node)
        .and_then(|style| style.get("position"))
        .is_some_and(|val| {
            matches!(
                val,
                PropertyValue::Keyword(kw)
                    if kw.eq_ignore_ascii_case("relative")
                        || kw.eq_ignore_ascii_case("absolute")
                        || kw.eq_ignore_ascii_case("fixed")
                        || kw.eq_ignore_ascii_case("sticky")
            )
        })
}

fn is_clip_keyword(val: &PropertyValue) -> bool {
    matches!(
        val,
        PropertyValue::Keyword(kw)
            if kw.eq_ignore_ascii_case("hidden") || kw.eq_ignore_ascii_case("clip")
    )
}

fn clipped_by_overflow(
    styles: &StyleMap,
    node: NodeSlot,
    rect: PhysicalRect,
    x: f64,
    y: f64,
) -> bool {
    let Some(style) = styles.style(node) else {
        return false;
    };
    let clip_all = style.get("overflow").is_some_and(is_clip_keyword);
    let clip_x = clip_all || style.get("overflow-x").is_some_and(is_clip_keyword);
    let clip_y = clip_all || style.get("overflow-y").is_some_and(is_clip_keyword);
    (clip_x && (x < rect.x || x >= rect.x + rect.width))
        || (clip_y && (y < rect.y || y >= rect.y + rect.height))
}

fn explicit_z_index(styles: &StyleMap, node: NodeSlot) -> Option<i32> {
    let style = styles.style(node)?;
    match style.get("z-index")? {
        #[allow(clippy::cast_possible_truncation)]
        PropertyValue::Number(n) if n.is_finite() => {
            Some(n.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
        }
        PropertyValue::Tokens(tokens) => {
            let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
            match trimmed {
                [
                    ae_css::ComponentValue::PreservedToken(ae_css::Token::Number {
                        int_value: Some(value),
                        ..
                    }),
                ] => i32::try_from(*value).ok(),
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_visibility_hidden(styles: &StyleMap, node: NodeSlot) -> bool {
    styles
        .style(node)
        .and_then(|style| style.get("visibility"))
        .is_some_and(|val| {
            matches!(
                val,
                PropertyValue::Keyword(kw)
                    if kw.eq_ignore_ascii_case("hidden") || kw.eq_ignore_ascii_case("collapse")
            )
        })
}

/// Returns the DOM element that owns `fragment` for pointer hit-testing.
///
/// Inline elements (`<a>`, `<span>`, etc.) emit no separate inline border box
/// in `ae-layout`; instead their shaped [`FragmentKind::Text`] runs carry the
/// originating inline element in [`Fragment::node`], so matching text runs here
/// makes inline links and controls hit-testable (CSSOM View §10).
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

fn rect_contains(rect: PhysicalRect, x: f64, y: f64) -> bool {
    x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
}

fn is_pointer_events_none(styles: &StyleMap, node: NodeSlot) -> bool {
    styles
        .style(node)
        .and_then(|style| style.get("pointer-events"))
        .is_some_and(
            |val| matches!(val, PropertyValue::Keyword(kw) if kw.eq_ignore_ascii_case("none")),
        )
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
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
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

fn is_unsafe_journey_href(href_lower: &str) -> bool {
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
        ".dmg",
        ".pkg",
        ".zip",
        ".exe",
        ".msi",
        ".tar.gz",
    ]
    .iter()
    .any(|token| href_lower.contains(token))
}

fn normalized_pathname(raw: &str) -> Option<String> {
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
pub(super) fn find_visible_same_origin_link_point(
    laid: &LaidDocument,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    allowed_origins: &[String],
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let default_origin = url_origin(frame_url);
    let current_no_hash = frame_url.split('#').next().unwrap_or(frame_url);
    let current_path = normalized_pathname(frame_url);
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let sx = f64::from(scroll.0);
    let sy = f64::from(scroll.1);
    let mut fallback_distinct_path: Option<(f32, f32, String, String)> = None;
    let mut fallback_same_path: Option<(f32, f32, String, String)> = None;

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if is_non_rendered_in_layout(document, &laid.styles, slot) {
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
            {
                let text = document.text_content(slot).unwrap_or_default();
                let text_trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let target_path = normalized_pathname(&resolved);
                let distinct_path = current_path.is_some() && target_path != current_path;
                if let Some((vx, vy)) =
                    clickable_slot_point(laid, document, slot, (vw, vh), (sx, sy))?
                {
                    if distinct_path && !text_trimmed.is_empty() {
                        return Ok(Some((vx, vy, resolved, text_trimmed)));
                    }
                    if distinct_path && fallback_distinct_path.is_none() {
                        fallback_distinct_path = Some((vx, vy, resolved, text_trimmed));
                    } else if !distinct_path && fallback_same_path.is_none() {
                        fallback_same_path = Some((vx, vy, resolved, text_trimmed));
                    }
                }
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(fallback_distinct_path.or(fallback_same_path))
}

/// Locates a clickable viewport point `(vx, vy)` for the first visible enabled
/// text/search `<input>` or `<textarea>` control.
pub(super) fn find_visible_text_input_point(
    laid: &LaidDocument,
    document: &Document,
    viewport: (u32, u32),
    scroll: (i32, i32),
) -> Result<Option<(f32, f32, String)>, InteractionError> {
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let sx = f64::from(scroll.0);
    let sy = f64::from(scroll.1);

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if is_non_rendered_in_layout(document, &laid.styles, slot) {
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
                && let Some((vx, vy)) =
                    clickable_slot_point(laid, document, slot, (vw, vh), (sx, sy))?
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

fn clickable_slot_point(
    laid: &LaidDocument,
    document: &Document,
    slot: NodeSlot,
    viewport: (f64, f64),
    scroll: (f64, f64),
) -> Result<Option<(f32, f32)>, InteractionError> {
    let (vw, vh) = viewport;
    let (sx, sy) = scroll;
    let mut rects = Vec::new();
    collect_border_boxes(&laid.tree.root, slot, &mut rects);
    if !rects.iter().any(|r| r.width >= 2.0 && r.height >= 2.0) {
        collect_descendant_boxes(&laid.tree.root, document, slot, &mut rects)?;
    }
    for rect in rects {
        let left = rect.x.max(sx + 2.0);
        let top = rect.y.max(sy + 2.0);
        let right = (rect.x + rect.width).min(sx + vw - 2.0);
        let bottom = (rect.y + rect.height).min(sy + vh - 2.0);
        let vis_w = right - left;
        let vis_h = bottom - top;
        if vis_w < 2.0 || vis_h < 2.0 {
            continue;
        }
        let probes = [
            (left + vis_w * 0.5, top + vis_h * 0.5),
            (left + vis_w * 0.25, top + vis_h * 0.5),
            (
                left + 4.0_f64.min(vis_w * 0.5),
                top + 4.0_f64.min(vis_h * 0.5),
            ),
        ];
        for (cx, cy) in probes {
            if let Some(hit_slot) = hit_test_element(laid, document, cx, cy)?
                && is_ancestor_or_self(document, slot, hit_slot)?
            {
                #[allow(clippy::cast_possible_truncation)]
                return Ok(Some(((cx - sx) as f32, (cy - sy) as f32)));
            }
        }
    }
    Ok(None)
}

fn collect_descendant_boxes(
    fragment: &Fragment,
    document: &Document,
    ancestor: NodeSlot,
    out: &mut Vec<PhysicalRect>,
) -> Result<(), DomError> {
    if let Some(slot) = hit_target_node(fragment)
        && is_ancestor_or_self(document, ancestor, slot)?
        && fragment.rect.width >= 2.0
        && fragment.rect.height >= 2.0
    {
        out.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_descendant_boxes(child, document, ancestor, out)?;
    }
    Ok(())
}

fn push_children_reversed(
    document: &Document,
    slot: NodeSlot,
    stack: &mut Vec<NodeSlot>,
) -> Result<(), DomError> {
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
/// Only returns links whose fragment rects lie inside the current viewport and
/// whose hit-test point actually lands inside that link element.
pub(super) fn find_visible_link_point(
    laid: &LaidDocument,
    document: &Document,
    frame_url: &str,
    viewport: (u32, u32),
    scroll: (i32, i32),
    query: &str,
) -> Result<Option<(f32, f32, String, String)>, InteractionError> {
    let needle = query.trim().to_ascii_lowercase();
    let vw = f64::from(viewport.0);
    let vh = f64::from(viewport.1);
    let sx = f64::from(scroll.0);
    let sy = f64::from(scroll.1);

    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if is_non_rendered_in_layout(document, &laid.styles, slot) {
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
                && let Some((vx, vy)) =
                    clickable_slot_point(laid, document, slot, (vw, vh), (sx, sy))?
            {
                return Ok(Some((vx, vy, resolved, text_trimmed)));
            }
        }
        push_children_reversed(document, slot, &mut stack)?;
    }
    Ok(None)
}
