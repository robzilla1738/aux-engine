//! Style cascade, container queries, scroll clamping, and box layout.

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_base::phase_trace::{self, Phase};
use ae_css::Stylesheet;
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, Fragment, PhysicalRect};
use ae_render_tree::{CascadeCache, RenderTree, ScopedBuildOptions, StyleMap};
use ae_runtime::dom::AdoptedSheetMap;
use ae_runtime::dom::layout_tree::LayoutArena;
use ae_runtime::dom::stylesheets::{
    NoLoader, collect_stylesheets, collect_stylesheets_with_overrides,
};
use ae_style::PropertyValue;
use ae_text::FontSet;

use crate::frames::{LoadedFrame, insert_connected_frame_intrinsics};
use crate::load::page_loader::PageLoader;
use crate::load::{PageImages, load_page_images, prefetch_sheets};
use crate::paint::{DocumentCharset, assemble_fonts};
use crate::render::{PageRenderCaches, RenderError, RenderOptions};
use crate::script::HTML_NAMESPACE;

fn collect_page_sheets(
    document: &Document,
    loader: Option<&mut dyn PageLoader>,
    cssom_overrides: &HashMap<NodeSlot, String>,
) -> Result<ae_runtime::dom::stylesheets::CollectedStyles, RenderError> {
    let Some(loader) = loader else {
        return if cssom_overrides.is_empty() {
            collect_stylesheets(document, &mut NoLoader)
        } else {
            collect_stylesheets_with_overrides(document, &mut NoLoader, cssom_overrides)
        }
        .map_err(RenderError::Styles);
    };
    prefetch_sheets(document, loader).map_err(RenderError::Html)?;
    let mut collected = loader
        .collect_sheets_with_overrides(document, cssom_overrides)
        .map_err(RenderError::Styles)?;
    let loader: &dyn PageLoader = loader;
    collected.apply_color_profiles(&|href| loader.read_bytes(href));
    Ok(collected)
}

/// Lays out `document`, clamping the requested scroll offset to the document's
/// scrollable extent and reporting the offset the caller must translate by.
///
/// A clamped value changes what sticky boxes see (CSS Position 3 §3.4), so the
/// rare clamped case re-lays out once with the clamped offset; the common case
/// lays out once.
pub(crate) fn layout_with_clamped_scroll(
    document: &Document,
    base: &RenderOptions,
    mut loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
) -> Result<(PageLayout, Option<(i32, i32)>), RenderError> {
    let layout = layout_page_with_frames(
        document,
        base,
        loader
            .as_mut()
            .map(|loader| &mut **loader as &mut dyn PageLoader),
        frames,
        caches,
        true,
        None,
    )?;
    let requested = base.scroll;
    // Spec: CSS Overflow 3 §2.2 — clamp against the document's scrollable
    // overflow height rather than `root.rect.height` alone so pages with
    // `html, body { height: 100% }` remain scrollable to their full content.
    let scroll_bounds = PhysicalRect {
        height: layout.laid.fragment_tree.scrollable_overflow_height(),
        ..layout.laid.fragment_tree.root.rect
    };
    let clamped = requested.map(|offset| clamp_scroll(offset, scroll_bounds, base));
    if clamped == requested {
        sync_document_animation_visibility(
            document,
            &layout.cascade.styles,
            &layout.laid.fragment_tree.root,
            base.viewport_width,
            base.viewport_height,
        );
        return Ok((layout, clamped));
    }
    let mut clamped_options = base.clone();
    clamped_options.scroll = clamped;
    let layout = layout_page_with_frames(
        document,
        &clamped_options,
        loader
            .as_mut()
            .map(|loader| &mut **loader as &mut dyn PageLoader),
        frames,
        caches,
        true,
        None,
    )?;
    sync_document_animation_visibility(
        document,
        &layout.cascade.styles,
        &layout.laid.fragment_tree.root,
        base.viewport_width,
        base.viewport_height,
    );
    Ok((layout, clamped))
}

/// Records document-space layout bounds for tracked CSS `@keyframes`
/// animations so strictly offscreen infinite animations do not wake the main
/// event loop (Web Animations 1 §4.8). Fixed/sticky subtrees map to `None` and
/// are never throttled.
///
/// Note: `root` is the pre-scroll fragment tree produced by layout, whose
/// `Fragment::rect` coordinates are already in document space.
fn sync_document_animation_visibility(
    document: &Document,
    styles: &ae_render_tree::StyleMap,
    root: &Fragment,
    viewport_width: f64,
    viewport_height: f64,
) {
    if !document.has_any_tracked_animations() {
        return;
    }
    let mut bounds: HashMap<NodeSlot, Option<ae_dom::AnimationBounds>> = HashMap::new();
    collect_animation_doc_bounds(root, styles, false, &mut bounds);
    document.sync_animation_layout_bounds(viewport_width, viewport_height, &bounds);
}

fn collect_animation_doc_bounds(
    root: &Fragment,
    styles: &ae_render_tree::StyleMap,
    root_parent_fixed_or_sticky: bool,
    out: &mut HashMap<NodeSlot, Option<ae_dom::AnimationBounds>>,
) {
    let mut stack = vec![(root, root_parent_fixed_or_sticky)];
    while let Some((fragment, parent_fixed_or_sticky)) = stack.pop() {
        let is_fixed_or_sticky = parent_fixed_or_sticky
            || fragment
                .node
                .and_then(|n| styles.style(n))
                .is_some_and(|s| {
                    matches!(
                        s.get("position").and_then(|v| match v {
                            ae_style::PropertyValue::Keyword(k) => Some(k.as_str()),
                            _ => None,
                        }),
                        Some("fixed" | "sticky")
                    )
                });
        if let Some(node) = fragment.node {
            if is_fixed_or_sticky {
                out.insert(node, None);
            } else {
                let x0 = fragment.rect.x;
                let y0 = fragment.rect.y;
                let x1 = x0 + fragment.rect.width;
                let y1 = y0 + fragment.rect.height;
                out.entry(node)
                    .and_modify(|slot_bounds| {
                        if let Some((bx0, by0, bx1, by1)) = slot_bounds {
                            *bx0 = bx0.min(x0);
                            *by0 = by0.min(y0);
                            *bx1 = bx1.max(x1);
                            *by1 = by1.max(y1);
                        }
                    })
                    .or_insert(Some((x0, y0, x1, y1)));
            }
        }
        for child in fragment.children.iter().rev() {
            stack.push((child, is_fixed_or_sticky));
        }
    }
}

/// Re-anchors `position: fixed` fragments after the viewport-scroll translate.
///
/// Spec: CSS Position 3 §3.5. Layout places a fixed box against the viewport in
/// root border-box coordinates; the scroll translate moves the whole tree, so
/// each fixed subtree shifts back by the same offset. Descendants of a fixed
/// box move with it and are not visited.
pub(crate) fn restore_fixed_fragments(
    root: &mut Fragment,
    styles: &ae_render_tree::StyleMap,
    dx: f64,
    dy: f64,
) {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        let fixed = fragment
            .node
            .and_then(|node| styles.style(node))
            .is_some_and(|style| {
                matches!(
                    style.get("position"),
                    Some(PropertyValue::Keyword(keyword)) if keyword == "fixed"
                )
            });
        if fixed {
            shift_fragment(fragment, dx, dy);
            continue;
        }
        for child in fragment.children.iter_mut().rev() {
            stack.push(child);
        }
    }
}

/// Shifts one fragment subtree by `(dx, dy)` in CSS pixels.
fn shift_fragment(root: &mut Fragment, dx: f64, dy: f64) {
    let mut stack = vec![root];
    while let Some(fragment) = stack.pop() {
        fragment.rect.x += dx;
        fragment.rect.y += dy;
        for glyph in &mut fragment.glyphs {
            glyph.x += dx;
            glyph.y += dy;
        }
        for child in fragment.children.iter_mut().rev() {
            stack.push(child);
        }
    }
}

pub(crate) fn canvas_size(
    root: PhysicalRect,
    scrollable_height: f64,
    base: &RenderOptions,
    scroll: Option<(i32, i32)>,
) -> Result<(u32, u32), RenderError> {
    let (width, height) = if scroll.is_some() {
        // A scrolled presentation is the viewport, never the document: the
        // surface shows what the scroll offset selects.
        (base.viewport_width, base.viewport_height)
    } else if base.canvas_covers_viewport {
        (
            root.width.max(base.viewport_width),
            root.height.max(base.viewport_height),
        )
    } else {
        // Spec: CSS Overflow 3 §2.2 & CSSOM View §6. Full-page capture covers
        // the document's scrollable overflow region, not just the root border
        // box: `html, body { height: 100% }` keeps the root at viewport height
        // while overflowing descendants extend the real document height.
        (root.width, root.height.max(scrollable_height))
    };
    Ok((canvas_edge(width)?, canvas_edge(height)?))
}

/// Clamps a requested viewport scroll to `[0, content - viewport]` on both
/// axes, using the laid-out root border box as the scrollable extent.
///
/// Spec: CSS Overflow 3 §3 (the scrollable overflow region). Non-finite
/// viewport sizes keep the requested offset; a document smaller than the
/// viewport clamps to zero.
fn clamp_scroll(request: (i32, i32), root: PhysicalRect, base: &RenderOptions) -> (i32, i32) {
    #[allow(clippy::cast_possible_truncation)]
    let max_x = (root.width - base.viewport_width).max(0.0).round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let max_y = (root.height - base.viewport_height).max(0.0).round() as i32;
    (request.0.clamp(0, max_x), request.1.clamp(0, max_y))
}

pub(crate) struct Cascade {
    pub(crate) styles: StyleMap,
    pub(crate) sheets: Vec<Arc<Stylesheet>>,
    pub(crate) shadow_sheets: HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
    pub(crate) media: MediaEnvironment,
    pub(crate) sheet_count: usize,
    pub(crate) inert_stylesheets: usize,
    pub(crate) inline_styles: usize,
}

pub(crate) fn resolve_styles(
    document: &Document,
    base: &RenderOptions,
    loader: Option<&mut dyn PageLoader>,
    cssom_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    seeded_container_boxes: &HashMap<NodeSlot, ae_style::ContainerBox>,
    reuse: &mut CascadeCache,
) -> Result<Cascade, RenderError> {
    let _style_span = phase_trace::span(Phase::Style);
    // External stylesheets resolve against the file roots or the document URL
    // when the host supplied one; otherwise every `<link>` stays inert.
    // ICC color profiles (`@color-profile`) resolve the same way.
    let collected = collect_page_sheets(document, loader, cssom_overrides)?;
    let media = media_environment(base);
    let mut sheets = collected.sheets_matching(&media);
    if let Some(adopted) = adopted_sheets.get(&None) {
        sheets.extend(adopted.iter().cloned());
    }
    let mut shadow_sheets = collected.shadow_sheets_matching(&media);
    for (scope, extra) in adopted_sheets {
        if let Some(host) = *scope {
            shadow_sheets
                .entry(host)
                .or_default()
                .extend(extra.iter().cloned());
        }
    }
    let sheet_count = sheets.len() + shadow_sheets.values().map(Vec::len).sum::<usize>();
    // Spec: CSS Animations 1 §4.9. A running animation advances on the document
    // timeline, and this document has exactly one host-driven clock: the event
    // loop's virtual frame clock, which it stores through
    // `Document::set_transition_time_ms` before every rendering opportunity.
    // CSS transitions already sample that same field inside the cascade, so CSS
    // animations reuse it instead of adding a second timeline that could drift;
    // the offline snapshot then paints the state a browser shows after its
    // frames instead of freezing every animation at the first keyframe.
    let options = ScopedBuildOptions {
        container_boxes: seeded_container_boxes.clone(),
        animation_time_ms: document.transition_time_ms(),
        ..ScopedBuildOptions::default()
    };
    let mut styles =
        RenderTree::build_scoped_reusing(document, &sheets, &shadow_sheets, &media, options, reuse)
            .map_err(RenderError::Styles)?;
    apply_widget_presentation(document, &mut styles).map_err(RenderError::Html)?;

    Ok(Cascade {
        styles,
        sheets,
        shadow_sheets,
        media,
        sheet_count,
        inert_stylesheets: collected.inert().len(),
        inline_styles: collected.inline().len(),
    })
}

fn has_container_queries(
    sheets: &[Arc<Stylesheet>],
    shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
) -> bool {
    let check = |sheet: &Stylesheet| {
        sheet.style_rules.iter().any(|rule| {
            rule.conditions
                .iter()
                .any(|c| matches!(c, ae_css::stylesheet::RuleCondition::Container(_)))
        })
    };
    sheets.iter().any(|s| check(s))
        || shadow_sheets
            .values()
            .any(|list| list.iter().any(|s| check(s)))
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

/// Writes the UA presentation of a widget control into its computed style.
///
/// Spec: WHATWG HTML §15.5.1 — the rendering section leaves the native look of
/// checkbox, radio, color, and range controls to the UA. This tier paints
/// widget state as a solid fill instead of a native theme: a checked checkbox
/// or radio fills with the field text color, a color input fills with its
/// value, and a range fills with the track color. Author `background-color`
/// still applies to every other control; these longhands are the UA's for
/// exactly these widgets.
fn apply_widget_presentation(
    document: &Document,
    styles: &mut ae_render_tree::StyleMap,
) -> Result<(), DomError> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot)? == 1 {
            let is_input = document.element_namespace_uri(slot)? == Some(HTML_NAMESPACE)
                && document.element_local_name(slot)? == "input";
            if is_input
                && let Some(presentation) = widget_fill(document, slot)?
                && let Some(base) = styles.style(slot)
            {
                let mut style = (**base).clone();
                style
                    .properties
                    .insert("background-color", PropertyValue::Color(presentation));
                styles.set_style(slot, std::sync::Arc::new(style));
            }
        }
        let mut child = document.first_child(slot)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        stack.extend(children);
    }
    Ok(())
}

/// The fill color a widget's state paints, or `None` for a non-widget input.
fn widget_fill(
    document: &Document,
    slot: NodeSlot,
) -> Result<Option<ae_css::color::Rgba>, DomError> {
    use ae_css::color::Rgba;
    use ae_dom::ControlDisplay;
    Ok(match document.control_display(slot)? {
        Some(ControlDisplay::Checkbox { checked } | ControlDisplay::Radio { checked }) => {
            if checked {
                Some(Rgba::from_u8(0x33, 0x33, 0x33, 255))
            } else {
                None
            }
        }
        Some(ControlDisplay::Color { rgb }) => {
            let (r, g, b) = rgb.unwrap_or((0, 0, 0));
            Some(Rgba::from_u8(r, g, b, 255))
        }
        Some(ControlDisplay::Range { .. }) => Some(Rgba::from_u8(0xd0, 0xd0, 0xd0, 255)),
        _ => None,
    })
}

pub(crate) struct PageLayout {
    pub(crate) cascade: Cascade,
    pub(crate) fonts: Arc<FontSet>,
    pub(crate) font_faces_installed: usize,
    pub(crate) font_faces_skipped: usize,
    pub(crate) image_store: PageImages,
    pub(crate) laid: ae_layout::LayoutResult,
    pub(crate) container_second_pass: bool,
}

fn container_boxes_equal(
    left: &HashMap<NodeSlot, ae_style::ContainerBox>,
    right: &HashMap<NodeSlot, ae_style::ContainerBox>,
) -> bool {
    left.len() == right.len()
        && left.iter().all(|(slot, a)| {
            right.get(slot).is_some_and(|b| {
                a.names == b.names
                    && a.inline_size.to_bits() == b.inline_size.to_bits()
                    && a.block_size.map(f64::to_bits) == b.block_size.map(f64::to_bits)
            })
        })
}
fn measure_query_containers(
    arena: &LayoutArena,
    laid: &ae_layout::LayoutResult,
) -> HashMap<NodeSlot, ae_style::ContainerBox> {
    let root = arena.root();
    let mut measured_boxes = HashMap::with_capacity(laid.query_containers.len());
    for qc in &laid.query_containers {
        if let Some(slot) = resolve_container_slot(&root, &qc.path) {
            measured_boxes.insert(slot, qc.size.clone());
        }
    }
    measured_boxes
}

fn validate_viewport_width(base: &RenderOptions) -> Result<(), RenderError> {
    if !base.viewport_width.is_finite() || base.viewport_width <= 0.0 {
        return Err(RenderError::Encode(format!(
            "viewport width must be finite and positive, got {}",
            base.viewport_width
        )));
    }
    Ok(())
}

/// Cascades and lays out one page. `kept_cascade` replaces the cascade when the
/// caller knows that it still describes this document.
pub(crate) fn layout_page_with_frames(
    document: &Document,
    base: &RenderOptions,
    mut loader: Option<&mut dyn PageLoader>,
    frames: &HashMap<NodeSlot, LoadedFrame>,
    caches: &mut PageRenderCaches,
    evaluate_container_queries: bool,
    kept_cascade: Option<Cascade>,
) -> Result<PageLayout, RenderError> {
    validate_viewport_width(base)?;
    let seeded_snapshot = if evaluate_container_queries {
        caches.container_boxes.clone()
    } else {
        HashMap::new()
    };
    let mut cascade = match kept_cascade {
        Some(cascade) => cascade,
        None => resolve_styles(
            document,
            base,
            loader
                .as_mut()
                .map(|loader| &mut **loader as &mut dyn PageLoader),
            &caches.cssom_overrides,
            &caches.adopted_sheets,
            &seeded_snapshot,
            &mut caches.cascades,
        )?,
    };
    let page_loader = loader.as_deref();
    let charset = DocumentCharset::collect(document, &cascade.sheets, &cascade.shadow_sheets);
    let (fonts, font_faces_installed, font_faces_skipped) = assemble_fonts(
        base.system_fonts,
        caches.brokered_fonts.as_ref(),
        &cascade.sheets,
        &charset,
        page_loader,
        Some(&mut caches.font_set),
    )?;
    let mut image_store = load_page_images(
        document,
        &cascade.styles,
        &cascade.media,
        page_loader,
        Some(&mut caches.decoded_images),
        base.document_url.as_deref(),
    )
    .map_err(RenderError::Html)?;
    insert_connected_frame_intrinsics(document, frames, &mut image_store.intrinsic);
    let _layout_span = phase_trace::span(Phase::Layout);
    let arena = LayoutArena::build_with_resources_tolerant(
        document,
        &cascade.styles,
        Arc::clone(&fonts),
        &image_store.intrinsic,
        image_store.shape_images.clone(),
    )
    .map_err(RenderError::Layout)?;
    let mut constraint = ConstraintSpace::horizontal(base.viewport_width);
    let (scroll_x, scroll_y) = base.scroll.unwrap_or((0, 0));
    constraint.scroll_inline = f64::from(scroll_x);
    constraint.scroll_block = f64::from(scroll_y);
    let mut laid = arena
        .layout_tolerant_reusing(&constraint, &caches.layouts)
        .map_err(RenderError::Layout)?;
    let container_second_pass = if evaluate_container_queries
        && has_container_queries(&cascade.sheets, &cascade.shadow_sheets)
    {
        let measured = measure_query_containers(&arena, &laid);
        if container_boxes_equal(&measured, &seeded_snapshot) {
            false
        } else {
            laid = re_layout_for_container_queries(
                document,
                &mut cascade,
                measured.clone(),
                &fonts,
                &image_store,
                &constraint,
                caches,
            )?;
            caches.container_boxes = measured;
            true
        }
    } else {
        false
    };

    Ok(PageLayout {
        cascade,
        fonts,
        font_faces_installed,
        font_faces_skipped,
        image_store,
        laid,
        container_second_pass,
    })
}

fn re_layout_for_container_queries(
    document: &Document,
    cascade: &mut Cascade,
    container_boxes: HashMap<NodeSlot, ae_style::ContainerBox>,
    fonts: &Arc<FontSet>,
    image_store: &PageImages,
    constraint: &ConstraintSpace,
    caches: &mut PageRenderCaches,
) -> Result<ae_layout::LayoutResult, RenderError> {
    let options = ScopedBuildOptions {
        container_boxes,
        animation_time_ms: document.transition_time_ms(),
        ..ScopedBuildOptions::default()
    };
    let mut styles = RenderTree::build_scoped_reusing(
        document,
        &cascade.sheets,
        &cascade.shadow_sheets,
        &cascade.media,
        options,
        &mut caches.cascades,
    )
    .map_err(RenderError::Styles)?;
    apply_widget_presentation(document, &mut styles).map_err(RenderError::Html)?;
    cascade.styles = styles;
    let second_arena = LayoutArena::build_with_resources_tolerant(
        document,
        &cascade.styles,
        Arc::clone(fonts),
        &image_store.intrinsic,
        image_store.shape_images.clone(),
    )
    .map_err(RenderError::Layout)?;
    second_arena
        .layout_tolerant_reusing(constraint, &caches.layouts)
        .map_err(RenderError::Layout)
}

/// Spec: CSS Backgrounds 3 §2.11.2. Only the first direct body in the
/// HTML namespace may supply the background of an HTML document.
pub(crate) fn first_html_body(
    document: &Document,
    root: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    const HTML: &str = "http://www.w3.org/1999/xhtml";
    if document.element_namespace_uri(root)? != Some(HTML)
        || document.element_local_name(root)? != "html"
    {
        return Ok(None);
    }
    let mut child = document.first_child(root)?;
    while let Some(node) = child {
        if document.node_type(node)? == 1
            && document.element_namespace_uri(node)? == Some(HTML)
            && document.element_local_name(node)? == "body"
        {
            return Ok(Some(node));
        }
        child = document.next_sibling(node)?;
    }
    Ok(None)
}
/// Media features for the viewport this render uses.
pub(crate) fn media_environment(options: &RenderOptions) -> MediaEnvironment {
    MediaEnvironment {
        width: options.viewport_width,
        height: options.viewport_height,
        device_width: options.viewport_width,
        device_height: options.viewport_height,
        ..MediaEnvironment::default()
    }
}

/// Canvas edge in device pixels: the layout root edge rounded up, at least one pixel.
pub(crate) fn canvas_edge(value: f64) -> Result<u32, RenderError> {
    if !value.is_finite() {
        return Err(RenderError::Encode(format!(
            "layout root edge is not finite: {value}"
        )));
    }
    if value > f64::from(u32::MAX) {
        return Err(RenderError::Encode(format!(
            "layout root edge {value} exceeds the device limit"
        )));
    }
    // `ceil` of a finite value in `1..=u32::MAX`; `max` keeps empty roots at one pixel and
    // rules out a negative zero. The cast cannot wrap because of the bound checked above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let edge = value.max(1.0).ceil() as u32;
    Ok(edge)
}
