//! Live layout, DOM hit-testing, accessibility bounding boxes, and frame paint.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use ae_a11y::{AccessibleNode, Role};
use ae_base::{FrameId, NodeSlot, ProcessId};
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, FragmentTree, PhysicalRect};
use ae_paint::{DisplayListBuilder, fragment_slot};
use ae_render_tree::{RenderTree, ScopedBuildOptions, StyleMap};
use ae_runtime::dom::layout_tree::LayoutArena;
use ae_runtime::dom::stylesheets::{NoLoader, collect_stylesheets};
use ae_shell_headless::render::{RenderOptions, render_html};
use ae_style::PropertyValue;
use ae_text::FontSet;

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

pub(super) struct LaidDocument {
    pub styles: StyleMap,
    pub tree: FragmentTree,
}

pub(super) fn layout_live_document(
    document: &Document,
    viewport_width: f64,
    viewport_height: f64,
) -> Result<LaidDocument, InteractionError> {
    let mut loader = NoLoader;
    let collected = collect_stylesheets(document, &mut loader)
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
    let styles =
        RenderTree::build_scoped_with_options(document, &sheets, &shadow_sheets, &media, options)
            .map_err(|err| InteractionError::Render(err.to_string()))?;
    let fonts =
        Arc::new(FontSet::builtin().map_err(|err| InteractionError::Render(err.to_string()))?);
    let arena = LayoutArena::build(document, &styles, fonts)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(viewport_width))
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    Ok(LaidDocument {
        styles,
        tree: laid.fragment_tree,
    })
}

pub(super) fn hit_test_element(
    laid: &LaidDocument,
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, InteractionError> {
    let mut hit = None;
    visit_hit(&laid.tree.root, x, y, &laid.styles, &mut hit);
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
    }
    Ok(union_rects(&rects))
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

    let html = serialize_live_html(document)?;
    let mut options = RenderOptions::new(f64::from(viewport_width));
    options.viewport_height = f64::from(viewport_height);
    options.canvas_covers_viewport = true;
    let rendered =
        render_html(&html, &options).map_err(|err| InteractionError::Render(err.to_string()))?;
    let decoded = ae_codec::decode_png(&rendered.png)
        .map_err(|err| InteractionError::Render(err.to_string()))?;
    let non_background_pixels = count_non_white_pixels(decoded.rgba());

    Ok(LivePaintMetrics {
        width: rendered.width,
        height: rendered.height,
        png_bytes: rendered.png.len(),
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
    if document.selection_contains_node(owner)? {
        return Ok(true);
    }
    let start_parent = document.parent(range.start().node)?;
    let end_parent = document.parent(range.end().node)?;
    Ok(start_parent == Some(owner) || end_parent == Some(owner))
}

fn visit_hit(fragment: &Fragment, x: f64, y: f64, styles: &StyleMap, hit: &mut Option<NodeSlot>) {
    if let Some(node) = element_border_box(fragment)
        && rect_contains(fragment.rect, x, y)
        && !is_pointer_events_none(styles, node)
    {
        *hit = Some(node);
    }
    for child in &fragment.children {
        visit_hit(child, x, y, styles, hit);
    }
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
