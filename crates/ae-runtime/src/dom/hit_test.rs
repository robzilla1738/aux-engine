//! Viewport hit testing over the fragment tree layout already builds.
//!
//! Spec: CSSOM View §5 (`elementFromPoint`) and §6 (`getBoundingClientRect`).
//! Boxes come from [`LayoutArena`], the same projection the renderer lays out.
//! Coordinates are CSS pixels from the viewport origin. There is no scroll
//! offset in this tier, so a fragment's border box is already in that space.
//! An element with `pointer-events: none` in its computed style is not a hit
//! target. A style map that did not compute the property does not invent one.

use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_dom::Document;
use ae_js_vm::{ClientRect, DomHostError};
use ae_layout::{ConstraintSpace, Fragment, FragmentKind, PhysicalRect};
use ae_render_tree::{RenderTree, StyleMap};
use ae_style::PropertyValue;
use ae_text::{FontSet, builtin_face};

use super::dom_host_error;
use super::layout_tree::LayoutArena;
use super::stylesheets::{NoLoader, collect_stylesheets};

/// Layout viewport width, in CSS pixels.
///
/// The same default the headless renderer uses when the caller does not pass a
/// width.
const VIEWPORT_WIDTH: f64 = 1024.0;
/// Layout viewport height, in CSS pixels.
const VIEWPORT_HEIGHT: f64 = 768.0;

struct Laid {
    styles: StyleMap,
    root: Fragment,
}

/// The element whose border box is the topmost hit at `(x, y)`, if any.
///
/// Spec: CSSOM View §5. A point outside the viewport is `None`. This slice
/// returns only an element whose border box contains the point, not the root
/// as a fallback.
///
/// # Errors
/// Returns a host error when styles or layout reject the document.
pub(super) fn element_from_point(
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    if !in_viewport(x, y) {
        return Ok(None);
    }
    let laid = lay_out(document)?;
    let mut hit = None;
    visit(&laid.root, x, y, &laid.styles, &mut hit);
    Ok(hit)
}

/// The border box of `element`, or the empty rect when it generates no box.
///
/// Spec: CSSOM View §6. `display: none` and any other element with no border
/// box return the zero rect. A zero-area box keeps its origin.
///
/// # Errors
/// Returns a host error when styles or layout reject the document.
pub(super) fn bounding_client_rect(
    document: &Document,
    element: NodeSlot,
) -> Result<ClientRect, DomHostError> {
    let laid = lay_out(document)?;
    let mut boxes = Vec::new();
    collect(&laid.root, element, &mut boxes);
    Ok(union_border_boxes(&boxes))
}

fn in_viewport(x: f64, y: f64) -> bool {
    x.is_finite()
        && y.is_finite()
        && x >= 0.0
        && y >= 0.0
        && x <= VIEWPORT_WIDTH
        && y <= VIEWPORT_HEIGHT
}

fn lay_out(document: &Document) -> Result<Laid, DomHostError> {
    let mut loader = NoLoader;
    let collected = collect_stylesheets(document, &mut loader).map_err(dom_host_error)?;
    let media = MediaEnvironment {
        width: VIEWPORT_WIDTH,
        height: VIEWPORT_HEIGHT,
        device_width: VIEWPORT_WIDTH,
        device_height: VIEWPORT_HEIGHT,
        ..MediaEnvironment::default()
    };
    let sheets = collected.sheets_matching(&media);
    let styles = RenderTree::build_with_sheets_and_media(document, &sheets, media);
    let face = builtin_face().map_err(|error| DomHostError::Host(error.to_string()))?;
    let fonts = Arc::new(FontSet::new(vec![face]));
    let arena = LayoutArena::build(document, &styles, fonts)
        .map_err(|error| DomHostError::Host(error.to_string()))?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(VIEWPORT_WIDTH))
        .map_err(|error| DomHostError::Host(error.to_string()))?;
    Ok(Laid {
        styles,
        root: laid.fragment_tree.root,
    })
}

/// Later fragments paint above earlier ones, so the last containing box wins.
fn visit(fragment: &Fragment, x: f64, y: f64, styles: &StyleMap, hit: &mut Option<NodeSlot>) {
    if let Some(node) = border_box(fragment)
        && contains(fragment.rect, x, y)
        && !pointer_events_none(styles, node)
    {
        *hit = Some(node);
    }
    for child in &fragment.children {
        visit(child, x, y, styles, hit);
    }
}

fn collect(fragment: &Fragment, element: NodeSlot, boxes: &mut Vec<PhysicalRect>) {
    if border_box(fragment) == Some(element) {
        boxes.push(fragment.rect);
    }
    for child in &fragment.children {
        collect(child, element, boxes);
    }
}

/// Element border boxes only. Lines, text, anonymous boxes, and effect
/// wrappers are not the border box CSSOM View measures.
fn border_box(fragment: &Fragment) -> Option<NodeSlot> {
    if matches!(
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
    ) {
        fragment.node
    } else {
        None
    }
}

fn contains(rect: PhysicalRect, x: f64, y: f64) -> bool {
    x >= rect.x && y >= rect.y && x < rect.x + rect.width && y < rect.y + rect.height
}

/// `pointer-events: none` drops the element. A missing computed value is not
/// treated as `none`.
fn pointer_events_none(styles: &StyleMap, node: NodeSlot) -> bool {
    let Some(style) = styles.style(node) else {
        return false;
    };
    matches!(
        style.get("pointer-events"),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none")
    )
}

/// CSSOM View §6: no boxes is the zero rect. Every box empty keeps the first.
/// Otherwise the union of the boxes that have area.
fn union_border_boxes(boxes: &[PhysicalRect]) -> ClientRect {
    let Some(first) = boxes.first() else {
        return ClientRect::EMPTY;
    };
    let mut area = boxes.iter().filter(|rect| has_area(rect));
    let Some(start) = area.next() else {
        return client_rect(*first);
    };
    let mut x0 = start.x;
    let mut y0 = start.y;
    let mut x1 = start.x + start.width;
    let mut y1 = start.y + start.height;
    for rect in area {
        x0 = x0.min(rect.x);
        y0 = y0.min(rect.y);
        x1 = x1.max(rect.x + rect.width);
        y1 = y1.max(rect.y + rect.height);
    }
    ClientRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

fn has_area(rect: &PhysicalRect) -> bool {
    rect.width != 0.0 && rect.height != 0.0
}

fn client_rect(rect: PhysicalRect) -> ClientRect {
    ClientRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}
