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
use ae_css::font_face::{FontFaceSource, UnicodeRange};
use ae_css::media::MediaEnvironment;
use ae_css::parser::ComponentValue;
use ae_css::stylesheet::{KeyframesRule, NamedDefinition, RuleCondition, Stylesheet};
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, ValueContext, parse_angle};
use ae_dom::{Document, DomError, Namespace, SlotAssignments};
use ae_js_vm::{ClientRect, DomHostError, ElementOffsets, LayoutBoxMetrics};
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentKind, Node, PhysicalRect};
use ae_paint::HitTestScene;
use ae_raster::Point;
use ae_render_tree::{RenderTree, ScopedBuildOptions, StyleMap};
use ae_style::PropertyValue;
use ae_style::computed::ComputedStyle;
use ae_text::{Face, FontSet};

use std::collections::HashMap;

use super::dom_host_error;
use super::layout_tree::{LayoutArena, viewport_overflow_source};
use super::paint_scene;
use super::stylesheets::{
    FileLoader, NoLoader, StylesheetLoader, collect_stylesheets_with_overrides,
    effective_sheet_text,
};

/// Layout viewport width, in CSS pixels.
///
/// The same default the headless renderer uses when the caller does not pass a
/// width.
const VIEWPORT_WIDTH: f64 = 1024.0;
/// Layout viewport height, in CSS pixels.
const VIEWPORT_HEIGHT: f64 = 768.0;

/// Supplies the current rendering environment for synchronous CSSOM reads.
/// Embedders can share stylesheets, fonts, and replaced content with paint.
/// Per-tree-scope adopted stylesheet map (`None` for the `Document`, `Some(host)` for a shadow root).
pub type AdoptedSheetMap = HashMap<Option<NodeSlot>, Vec<Arc<Stylesheet>>>;

/// Layout and bounding-geometry impact of active CSS `@keyframes` animations
/// in a resolved [`StyleMap`].
///
/// Spec: CSS Animations 1 §3 / CSSOM View §5 / Intersection Observer §2.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationLayoutImpact {
    /// Every active `@keyframes` animation only touches strictly
    /// geometry-invariant paint properties (`opacity`, colors, shadows,
    /// filters, `clip-path`, `mask-*`). Neither layout nor observer bounding
    /// rects depend on the document timeline clock.
    None,
    /// At least one active `@keyframes` animation touches `transform` /
    /// `translate` / `scale` / `rotate`, and every such element is classified
    /// as [`ae_style::AnimationFastKind::CompositorOnly`] so the fragment tree
    /// stays valid and `hit_test` resamples live transforms in O(1).
    CompositorTransformOnly,
    /// At least one active `@keyframes` animation affects layout or combines
    /// `transform` with non-compositor paint properties, requiring full
    /// cascade + layout rebuilds when the animation clock advances.
    FullRebuild,
}

fn keyframes_declares_transform(rule: &KeyframesRule) -> bool {
    rule.keyframes.iter().any(|block| {
        block.declarations.iter().any(|raw| {
            ae_style::expand_shorthands(std::slice::from_ref(raw))
                .iter()
                .any(|decl| {
                    matches!(
                        decl.name.as_str(),
                        "transform" | "translate" | "scale" | "rotate"
                    )
                })
        })
    })
}

/// Classifies how active `@keyframes` animations in `styles` affect layout and
/// visual bounding geometry across the resolved stylesheets.
///
/// Spec: CSS Animations 1 §3 / CSSOM View §5 / Intersection Observer §2.4.
#[must_use]
pub fn classify_animation_layout_impact<S: std::hash::BuildHasher>(
    styles: &StyleMap,
    sheets: &[Arc<Stylesheet>],
    shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>, S>,
) -> AnimationLayoutImpact {
    let mut has_any_active = false;
    for node in styles.style_nodes() {
        let Some(style) = styles.style(node) else {
            continue;
        };
        if style.active_animations.is_empty() {
            continue;
        }
        if style.fast_animations.is_none() {
            return AnimationLayoutImpact::FullRebuild;
        }
        has_any_active = true;
    }
    if !has_any_active {
        return AnimationLayoutImpact::None;
    }

    let mut anim_has_transform: HashMap<&str, bool> = HashMap::new();
    for sheet in sheets.iter().chain(shadow_sheets.values().flatten()) {
        for scoped in &sheet.scoped_definitions {
            if let NamedDefinition::Animation(kf) = &scoped.definition {
                let tf = keyframes_declares_transform(kf);
                anim_has_transform
                    .entry(kf.name.as_str())
                    .and_modify(|existing| *existing |= tf)
                    .or_insert(tf);
            }
        }
        for (name, kf) in &sheet.keyframes {
            let tf = keyframes_declares_transform(kf);
            anim_has_transform
                .entry(name.as_str())
                .and_modify(|existing| *existing |= tf)
                .or_insert(tf);
        }
    }

    let mut impact = AnimationLayoutImpact::None;
    for node in styles.style_nodes() {
        let Some(style) = styles.style(node) else {
            continue;
        };
        if style.active_animations.is_empty() {
            continue;
        }
        let Some(fast) = &style.fast_animations else {
            return AnimationLayoutImpact::FullRebuild;
        };
        let touches_transform = style
            .active_animations
            .iter()
            .any(|name| anim_has_transform.get(name.as_str()) != Some(&false));
        if touches_transform {
            if fast.kind() == ae_style::AnimationFastKind::CompositorOnly {
                impact = AnimationLayoutImpact::CompositorTransformOnly;
            } else {
                return AnimationLayoutImpact::FullRebuild;
            }
        }
    }
    impact
}

pub trait DocumentView {
    /// CSS viewport size, width then height.
    fn viewport(&self) -> (f64, f64);

    /// Whether [`Self::styles_with_cssom`] and [`Self::layout_with_cssom`]
    /// sample CSS `@keyframes` animations at [`Document::transition_time_ms`]
    /// rather than freezing them at the timeline origin (`0.0`).
    fn samples_live_animation_clock(&self) -> bool {
        false
    }

    /// Whether the style map [`Self::layout_with_cssom`] returns is the one both
    /// [`Self::styles_with_cssom`] and [`Self::styles_for_cssom`] would compute
    /// for the same document state and clock. The host bindings then answer
    /// `getComputedStyle` after `offsetWidth` without a second cascade.
    ///
    /// Spec: CSSOM View 1 §5 and CSSOM 1 §9 read one and the same up-to-date
    /// style; how often the engine computes it is not observable.
    fn layout_styles_answer_cssom(&self) -> bool {
        false
    }

    /// Recompute style from the current DOM without forcing layout.
    ///
    /// # Errors
    /// Returns the host's resource or cascade failure.
    fn styles(&self, document: &Document) -> Result<StyleMap, DomHostError>;

    /// Recompute style including CSSOM rule overrides and `adoptedStyleSheets`.
    ///
    /// # Errors
    /// Returns the host's resource or cascade failure.
    fn styles_with_cssom(
        &self,
        document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        self.styles(document)
    }

    /// Recompute style for CSSOM (`getComputedStyle` / `computedStyleMap`),
    /// suppressing `:visited` link matching per CSS Selectors 4 §8.2.
    ///
    /// # Errors
    /// Returns the host's resource or cascade failure.
    fn styles_for_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        self.styles_with_cssom(document, sheet_overrides, adopted_sheets)
    }

    /// Effective CSS source text of a DOM-owned `<style>` or `<link rel=stylesheet>` node.
    ///
    /// # Errors
    /// Returns a DOM host error if the node cannot be inspected.
    fn sheet_css_text(
        &self,
        document: &Document,
        owner: NodeSlot,
        sheet_overrides: &HashMap<NodeSlot, String>,
    ) -> Result<Option<String>, DomHostError> {
        let mut loader = NoLoader;
        effective_sheet_text(document, owner, &mut loader, sheet_overrides).map_err(dom_host_error)
    }

    /// Fetches and validates a connected `<link rel="stylesheet">` element.
    ///
    /// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`"). Returns
    /// `Ok(Some(true))` on load success, `Ok(Some(false))` on HTTP/network
    /// failure, or `Ok(None)` when this view has no external resource loader.
    ///
    /// # Errors
    /// Returns a DOM host error if the node cannot be inspected.
    fn load_linked_stylesheet(
        &self,
        _document: &Document,
        _owner: NodeSlot,
    ) -> Result<Option<bool>, DomHostError> {
        Ok(None)
    }

    /// Lay out the current DOM, retaining the cascade used to build the boxes.
    ///
    /// # Errors
    /// Returns the host's resource, cascade or layout failure.
    fn layout(&self, document: &Document) -> Result<(StyleMap, Fragment), DomHostError>;

    /// Lay out the current DOM including CSSOM rule overrides and `adoptedStyleSheets`.
    ///
    /// # Errors
    /// Returns the host's resource, cascade or layout failure.
    fn layout_with_cssom(
        &self,
        document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout(document)
    }

    /// Lay out the current DOM including CSSOM rule overrides and
    /// `adoptedStyleSheets`, also classifying how active `@keyframes`
    /// animations affect layout and bounding geometry.
    ///
    /// # Errors
    /// Returns the host's resource, cascade or layout failure.
    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, AnimationLayoutImpact), DomHostError> {
        let (styles, fragment) =
            self.layout_with_cssom(document, sheet_overrides, adopted_sheets)?;
        let impact = if styles.has_active_animations() {
            AnimationLayoutImpact::FullRebuild
        } else {
            AnimationLayoutImpact::None
        };
        Ok((styles, fragment, impact))
    }

    /// [`Self::layout_with_cssom_classified`] for a document whose style the
    /// last [`Self::styles_with_cssom`] or [`Self::styles_for_cssom`] call
    /// already computed: nothing it depends on has changed since. A view that
    /// kept that cascade lays it out instead of repeating it.
    ///
    /// # Errors
    /// Returns the host's cascade or layout failure.
    fn layout_after_styles(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, AnimationLayoutImpact), DomHostError> {
        self.layout_with_cssom_classified(document, sheet_overrides, adopted_sheets)
    }

    /// [`Self::layout_with_cssom`] for a nested document (`iframe`, `object`)
    /// whose browsing context is `viewport` CSS pixels.
    ///
    /// Spec: CSS Values 4 §6.1.2 and Media Queries 4 §2 — viewport units and
    /// media features of a nested document see its own viewport.
    ///
    /// # Errors
    /// Returns the host's cascade or layout failure.
    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError>;

    /// Build the active [`FontSet`] including `@font-face` rules for `document`.
    ///
    /// # Errors
    /// Returns a host error if built-in fonts fail to initialize.
    fn font_set_with_cssom(
        &self,
        _document: &Document,
        _sheet_overrides: &HashMap<NodeSlot, String>,
        _adopted_sheets: &AdoptedSheetMap,
    ) -> Result<FontSet, DomHostError> {
        FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))
    }
}

impl std::fmt::Debug for dyn DocumentView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DocumentView")
            .field("viewport", &self.viewport())
            .finish_non_exhaustive()
    }
}

/// The default runtime has no external resource loader.
#[derive(Debug)]
pub struct OfflineView;

/// Offline [`DocumentView`] backed by a sandboxed [`FileLoader`] so
/// `<link rel="stylesheet">`, `@import`, and `@color-profile` resolve within
/// the configured document and server roots.
#[derive(Debug, Clone)]
pub struct FileDocumentView {
    /// Filesystem loader bounded by the document directory and corpus root.
    pub loader: FileLoader,
}

impl FileDocumentView {
    /// Creates a filesystem-backed view with optional document and server roots.
    #[must_use]
    pub fn new(
        document_dir: Option<std::path::PathBuf>,
        server_root: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            loader: FileLoader::new(document_dir, server_root),
        }
    }
}

/// The element whose border box is the topmost hit at `(x, y)`, if any.
///
/// Spec: CSSOM View §5. A point outside the viewport is `None`. This slice
/// returns only an element whose border box contains the point, not the root
/// as a fallback.
///
/// # Errors
/// Returns a host error when styles or layout reject the document.
pub(super) fn media_environment((width, height): (f64, f64)) -> MediaEnvironment {
    MediaEnvironment {
        width,
        height,
        device_width: width,
        device_height: height,
        ..MediaEnvironment::default()
    }
}

/// The element at the viewport point `(x, y)` of a laid-out document, before
/// shadow retargeting: the one native input is dispatched to. `None` outside
/// the viewport. `elementFromPoint` answers with the same hit test.
///
/// Spec: CSSOM View §5.
///
/// # Errors
/// Returns a host error when the fragment tree cannot be hit tested.
pub fn element_at_point(
    document: &Document,
    styles: &StyleMap,
    root: &Fragment,
    viewport: (f64, f64),
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    let scene = paint_scene::hit_test_scene(document, styles, root).map_err(dom_host_error)?;
    unretargeted_element_from_point_in(&scene, viewport, document, x, y)
}

/// The element at a viewport point in an already-built hit-test scene.
///
/// Spec: CSSOM View §5.
///
/// # Errors
/// Returns a host error when the scene query or document root lookup fails.
pub fn element_from_hit_scene(
    scene: &HitTestScene,
    viewport: (f64, f64),
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    unretargeted_element_from_point_in(scene, viewport, document, x, y)
}

/// The elements under a viewport point, front-most first, ending with the root
/// element.
///
/// Spec: CSSOM View §5 (`elementsFromPoint`). Boxes are hit where the paint
/// scene draws them, 3D transforms included.
pub(super) fn unretargeted_elements_from_point_in(
    scene: &HitTestScene,
    viewport: (f64, f64),
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Vec<NodeSlot>, DomHostError> {
    if !in_viewport(viewport, x, y) {
        return Ok(Vec::new());
    }
    let mut hits: Vec<NodeSlot> = scene
        .hit_test_all(viewport_point(x, y))
        .map_err(|error| paint_host_error(&error))?
        .into_iter()
        .map(|region| region.dom_node)
        .collect();
    hits.dedup();
    if let Some(root) = root_element(document)?
        && hits.last() != Some(&root)
    {
        hits.push(root);
    }
    Ok(hits)
}

pub(super) fn unretargeted_element_from_point_in(
    scene: &HitTestScene,
    viewport: (f64, f64),
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    if !in_viewport(viewport, x, y) {
        return Ok(None);
    }
    match scene
        .hit_test_point(viewport_point(x, y))
        .map_err(|error| paint_host_error(&error))?
    {
        Some(region) => Ok(Some(region.dom_node)),
        None => root_element(document),
    }
}

pub(super) fn element_from_point_in(
    scene: &HitTestScene,
    viewport: (f64, f64),
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    let hit = unretargeted_element_from_point_in(scene, viewport, document, x, y)?;
    // CSSOM View §5 and WHATWG DOM §2.9. A document hit must never
    // expose a node inside a shadow root, even if the root is open.
    hit.map(|node| document.retarget(node, document.root()))
        .transpose()
        .map_err(dom_host_error)
}

pub(super) fn elements_from_point_in(
    scene: &HitTestScene,
    viewport: (f64, f64),
    document: &Document,
    x: f64,
    y: f64,
) -> Result<Vec<NodeSlot>, DomHostError> {
    let hits = unretargeted_elements_from_point_in(scene, viewport, document, x, y)?;
    let mut out = Vec::new();
    for hit in hits {
        let retargeted = document
            .retarget(hit, document.root())
            .map_err(dom_host_error)?;
        if !out.contains(&retargeted) {
            out.push(retargeted);
        }
    }
    Ok(out)
}

fn viewport_point(x: f64, y: f64) -> Point {
    #[allow(clippy::cast_possible_truncation)] // bounded by the viewport
    Point {
        x: x as f32,
        y: y as f32,
    }
}

fn paint_host_error(error: &ae_paint::PaintError) -> DomHostError {
    DomHostError::Host(error.to_string())
}

fn root_element(document: &Document) -> Result<Option<NodeSlot>, DomHostError> {
    let mut child = document
        .first_child(document.root())
        .map_err(dom_host_error)?;
    while let Some(slot) = child {
        if document.node_type(slot).map_err(dom_host_error)? == 1 {
            return Ok(Some(slot));
        }
        child = document.next_sibling(slot).map_err(dom_host_error)?;
    }
    Ok(None)
}

pub(super) fn boxes_in(
    styles: &StyleMap,
    root: &Fragment,
    viewport: (f64, f64),
    document: &Document,
    element: NodeSlot,
    resample_time_ms: Option<f64>,
) -> Result<Vec<PhysicalRect>, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(Vec::new());
    }
    let root_font_px = root_font_size_px(document, styles, viewport);
    let mut boxes = Vec::new();
    collect_element_boxes_transformed(
        root,
        styles,
        element,
        viewport,
        root_font_px,
        resample_time_ms,
        document.element_scroll_offsets(),
        &mut boxes,
    );
    Ok(boxes)
}

pub(super) fn box_metrics_in(
    styles: &StyleMap,
    root: &Fragment,
    viewport: (f64, f64),
    document: &Document,
    element: NodeSlot,
) -> Result<LayoutBoxMetrics, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(LayoutBoxMetrics::EMPTY);
    }
    let is_root_element =
        document.parent(element).map_err(dom_host_error)? == Some(document.root());
    let is_svg = document
        .element_namespace(element)
        .map_err(dom_host_error)?
        == Namespace::Svg;
    let Some(style) = styles.style(element) else {
        return Ok(LayoutBoxMetrics {
            is_root_element,
            is_svg,
            ..LayoutBoxMetrics::EMPTY
        });
    };
    if is_boxless_display(style) || has_display_none_ancestor(document, styles, element) {
        return Ok(LayoutBoxMetrics {
            is_root_element,
            is_svg,
            ..LayoutBoxMetrics::EMPTY
        });
    }
    let mut metrics = compute_box_metrics(
        document,
        styles,
        root,
        element,
        style,
        is_root_element,
        is_svg,
        viewport,
    );
    // Spec: CSS Overflow 3 §3.3. The viewport takes this element's `overflow`,
    // so the element itself has no scroll container.
    if viewport_overflow_source(document, styles) == Some(element) {
        metrics.clips_overflow = false;
    }
    Ok(metrics)
}

pub(super) fn intersection_clip_rect_in(
    styles: &StyleMap,
    frag_root: &Fragment,
    viewport: (f64, f64),
    document: &Document,
    root_opt: Option<NodeSlot>,
    target: NodeSlot,
    resample_time_ms: Option<f64>,
) -> Result<Option<ClientRect>, DomHostError> {
    if !document.is_connected(target).map_err(dom_host_error)? {
        return Ok(None);
    }
    if styles.style(target).is_none_or(|s| is_boxless_display(s))
        || has_display_none_ancestor(document, styles, target)
    {
        return Ok(None);
    }
    let stop_root = match root_opt {
        None => None,
        Some(slot) if slot == document.root() => None,
        Some(slot) => {
            if !document.is_connected(slot).map_err(dom_host_error)?
                || styles.style(slot).is_none_or(|s| is_boxless_display(s))
                || has_display_none_ancestor(document, styles, slot)
            {
                return Ok(None);
            }
            Some(slot)
        }
    };
    let root_font_px = root_font_size_px(document, styles, viewport);
    walk_intersection_clip(
        document,
        styles,
        frag_root,
        target,
        stop_root,
        viewport,
        root_font_px,
        resample_time_ms,
    )
    .map_err(dom_host_error)
}

pub(super) fn display_in(
    styles: &StyleMap,
    document: &Document,
    element: NodeSlot,
) -> Result<String, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(String::new());
    }
    let Some(style) = styles.style(element) else {
        return Ok(String::new());
    };
    match style.get("display") {
        Some(PropertyValue::Keyword(value)) => Ok(value.clone()),
        None => Ok("inline".to_owned()),
        Some(_) => Err(DomHostError::NotSupported(
            "unserializable computed display".to_owned(),
        )),
    }
}

pub(super) fn offsets_in(
    styles: &StyleMap,
    root: &Fragment,
    document: &Document,
    element: NodeSlot,
) -> Result<ElementOffsets, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(ElementOffsets::EMPTY);
    }
    let mut boxes = Vec::new();
    collect_element_boxes(root, styles, element, &mut boxes);
    let Some(first) = boxes.first() else {
        return Ok(ElementOffsets::EMPTY);
    };
    let mut rect = bounds(*first, boxes.iter().skip(1));
    let body = super::body_of(document).map_err(dom_host_error)?;
    let parent = offset_parent(document, styles, root, element, body).map_err(dom_host_error)?;
    let (left, top) = parent.map_or((0.0, 0.0), Fragment::padding_origin);
    rect.x = if Some(element) == body {
        0.0
    } else {
        first.x - left
    };
    rect.y = if Some(element) == body {
        0.0
    } else {
        first.y - top
    };
    Ok(ElementOffsets {
        parent: parent.and_then(border_box).map(super::node_handle),
        rect,
    })
}

/// CSSOM View §7 and WHATWG DOM §4.8. Walk the flat tree including
/// distributed children, without exposing closed-shadow-hidden ancestors.
fn offset_parent<'a>(
    document: &Document,
    styles: &StyleMap,
    root: &'a Fragment,
    element: NodeSlot,
    body: Option<NodeSlot>,
) -> Result<Option<&'a Fragment>, DomError> {
    if Some(element) == body || document.parent(element)? == Some(document.root()) {
        return Ok(None);
    }
    let slots = SlotAssignments::collect(document, element)?;
    let position = |node| match styles.style(node).and_then(|style| style.get("position")) {
        Some(PropertyValue::Keyword(value)) => value.as_str(),
        _ => "static",
    };
    let fixed = position(element) == "fixed";
    let mut node = element;
    while let Some(parent) = slots.assigned_slot(node).or(document.parent(node)?) {
        if parent == document.root() {
            break;
        }
        node = document.shadow_host(parent)?.unwrap_or(parent);
        if document.closed_shadow_hidden(node, element)? {
            if position(node) == "fixed" {
                break;
            }
            continue;
        }
        let establishes = styles
            .style(node)
            .is_some_and(|style| ae_layout::forms_fixed_containing_block(style));
        let table = position(element) == "static"
            && document.element_namespace(node)? == Namespace::Html
            && matches!(document.element_local_name(node)?, "td" | "th" | "table");
        if (establishes || (!fixed && (Some(node) == body || position(node) != "static" || table)))
            && let Some(fragment) = first_box(root, node)
        {
            return Ok(Some(fragment));
        }
    }
    Ok(None)
}

fn first_box(root: &Fragment, node: NodeSlot) -> Option<&Fragment> {
    if border_box(root) == Some(node) {
        return Some(root);
    }
    root.children
        .iter()
        .find_map(|child| first_box(child, node))
}

fn in_viewport((width, height): (f64, f64), x: f64, y: f64) -> bool {
    x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 && x <= width && y <= height
}

type ColorProfileFetch<'a> = &'a dyn Fn(&str) -> Option<Vec<u8>>;

fn styles_with_loader(
    document: &Document,
    loader: &mut dyn StylesheetLoader,
    color_profile_fetch: Option<ColorProfileFetch<'_>>,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    suppress_visited: bool,
) -> Result<StyleMap, DomHostError> {
    styles_with_loader_classified(
        (VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
        document,
        loader,
        color_profile_fetch,
        sheet_overrides,
        adopted_sheets,
        suppress_visited,
    )
    .map(|(styles, _)| styles)
}

fn styles_with_loader_classified(
    viewport: (f64, f64),
    document: &Document,
    loader: &mut dyn StylesheetLoader,
    color_profile_fetch: Option<ColorProfileFetch<'_>>,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    suppress_visited: bool,
) -> Result<(StyleMap, AnimationLayoutImpact), DomHostError> {
    let mut collected = collect_stylesheets_with_overrides(document, loader, sheet_overrides)
        .map_err(dom_host_error)?;
    if let Some(fetch) = color_profile_fetch {
        collected.apply_color_profiles(fetch);
    }
    let media = media_environment(viewport);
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
    // When external `<link rel="stylesheet">` sheets were left inert (e.g.
    // `OfflineView` with `NoLoader` running geometry queries on an HTTP page),
    // suppress writes to `Document.transition_states` so this partial cascade
    // cannot trigger spurious transitions or cancel real external-CSS
    // animations populated by the renderer.
    let _transition_guard =
        (!collected.inert().is_empty()).then(|| document.suppress_transition_state_updates());
    let initial = RenderTree::build_scoped_with_options(
        document,
        &sheets,
        &shadow_sheets,
        &media,
        ScopedBuildOptions {
            suppress_visited,
            container_boxes: HashMap::new(),
            // A CSSOM or embedder style read samples CSS animations at the
            // timeline origin; only a host-driven paint advances the clock.
            animation_time_ms: 0.0,
        },
    )
    .map_err(dom_host_error)?;
    if !has_container_queries(&sheets, &shadow_sheets) {
        let impact = classify_animation_layout_impact(&initial, &sheets, &shadow_sheets);
        return Ok((initial, impact));
    }
    let Some(container_boxes) = measure_container_boxes(viewport.0, document, &initial) else {
        let impact = classify_animation_layout_impact(&initial, &sheets, &shadow_sheets);
        return Ok((initial, impact));
    };
    if container_boxes.is_empty() {
        let impact = classify_animation_layout_impact(&initial, &sheets, &shadow_sheets);
        return Ok((initial, impact));
    }
    let styles = RenderTree::build_scoped_with_options(
        document,
        &sheets,
        &shadow_sheets,
        &media,
        ScopedBuildOptions {
            suppress_visited,
            container_boxes,
            animation_time_ms: 0.0,
        },
    )
    .map_err(dom_host_error)?;
    let impact = classify_animation_layout_impact(&styles, &sheets, &shadow_sheets);
    Ok((styles, impact))
}

fn has_container_queries(
    sheets: &[Arc<Stylesheet>],
    shadow_sheets: &HashMap<NodeSlot, Vec<Arc<Stylesheet>>>,
) -> bool {
    let check = |sheet: &Stylesheet| {
        sheet.style_rules.iter().any(|rule| {
            rule.conditions
                .iter()
                .any(|c| matches!(c, RuleCondition::Container(_)))
        })
    };
    sheets.iter().any(|s| check(s))
        || shadow_sheets
            .values()
            .any(|list| list.iter().any(|s| check(s)))
}

fn measure_container_boxes(
    width: f64,
    document: &Document,
    styles: &StyleMap,
) -> Option<HashMap<NodeSlot, ae_style::ContainerBox>> {
    let fonts = Arc::new(FontSet::builtin().ok()?);
    let arena = LayoutArena::build(document, styles, fonts).ok()?;
    let laid = arena.layout(&ConstraintSpace::horizontal(width)).ok()?;
    if laid.query_containers.is_empty() {
        return Some(HashMap::new());
    }
    let root = arena.root();
    let mut out = HashMap::with_capacity(laid.query_containers.len());
    for qc in laid.query_containers {
        if let Some(slot) = resolve_container_slot(&root, &qc.path) {
            out.insert(slot, qc.size);
        }
    }
    Some(out)
}

fn resolve_container_slot(root: &ElementNode<'_>, path: &[usize]) -> Option<NodeSlot> {
    let mut current = root;
    for &idx in path {
        match current.children.get(idx)? {
            Node::Element(el) => current = el,
            Node::Text(_) => return None,
        }
    }
    current.node
}

fn layout_with_styles(
    width: f64,
    styles: StyleMap,
    document: &Document,
    fonts: FontSet,
) -> Result<(StyleMap, Fragment), DomHostError> {
    let arena = LayoutArena::build(document, &styles, Arc::new(fonts))
        .map_err(|error| DomHostError::Host(error.to_string()))?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(width))
        .map_err(|error| DomHostError::Host(error.to_string()))?;
    Ok((styles, laid.fragment_tree.root))
}

fn build_scoped_font_set(
    document: &Document,
    loader: &mut FileLoader,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
) -> Result<FontSet, DomHostError> {
    let mut fonts = FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))?;
    let collected = collect_stylesheets_with_overrides(document, loader, sheet_overrides)
        .map_err(dom_host_error)?;
    let media = media_environment((VIEWPORT_WIDTH, VIEWPORT_HEIGHT));
    let mut sheets = collected.sheets_matching(&media);
    if let Some(adopted) = adopted_sheets.get(&None) {
        sheets.extend(adopted.iter().cloned());
    }
    install_scoped_faces(&mut fonts, &sheets, None, loader);
    let mut shadow_sheets = collected.shadow_sheets_matching(&media);
    for (scope, extra) in adopted_sheets {
        if let Some(host) = *scope {
            shadow_sheets
                .entry(host)
                .or_default()
                .extend(extra.iter().cloned());
        }
    }
    for (host, list) in &shadow_sheets {
        let prefix = format!("__ae_ff_{}_", host.index());
        install_scoped_faces(&mut fonts, list, Some(&prefix), loader);
    }
    Ok(fonts)
}

fn install_scoped_faces(
    fonts: &mut FontSet,
    sheets: &[Arc<Stylesheet>],
    prefix: Option<&str>,
    loader: &FileLoader,
) {
    for sheet in sheets {
        for rule in &sheet.font_faces {
            let descriptors = rule.parse_descriptors();
            if !descriptors.is_valid() {
                continue;
            }
            let covers_all = descriptors.unicode_ranges.is_empty()
                || (descriptors.unicode_ranges.len() == 1
                    && descriptors.unicode_ranges[0] == UnicodeRange::FULL);
            if !covers_all {
                continue;
            }
            let Some(raw_family) = descriptors.family else {
                continue;
            };
            let family = match prefix {
                Some(p) => format!("{p}{raw_family}"),
                None => raw_family,
            };
            let mut font_bytes = None;
            for src in &descriptors.sources {
                let FontFaceSource::Url { url, formats, .. } = src else {
                    continue;
                };
                if !formats.is_empty()
                    && !formats.iter().any(|f| {
                        matches!(
                            f.to_ascii_lowercase().as_str(),
                            "truetype" | "opentype" | "ttf" | "otf" | "woff"
                        )
                    })
                {
                    continue;
                }
                if let Some(bytes) = loader.read_bytes(url) {
                    font_bytes = Some(bytes);
                    break;
                }
            }
            if let Some(bytes) = font_bytes
                && let Ok(face) = Face::from_bytes_named(&bytes, 0, Some(family))
            {
                fonts.push(face);
            }
        }
    }
}

impl DocumentView for OfflineView {
    fn viewport(&self) -> (f64, f64) {
        (VIEWPORT_WIDTH, VIEWPORT_HEIGHT)
    }

    fn styles(&self, document: &Document) -> Result<StyleMap, DomHostError> {
        self.styles_with_cssom(document, &HashMap::new(), &HashMap::new())
    }

    fn styles_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut loader = NoLoader;
        styles_with_loader(
            document,
            &mut loader,
            None,
            sheet_overrides,
            adopted_sheets,
            false,
        )
    }

    fn styles_for_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut loader = NoLoader;
        styles_with_loader(
            document,
            &mut loader,
            None,
            sheet_overrides,
            adopted_sheets,
            true,
        )
    }

    fn layout(&self, document: &Document) -> Result<(StyleMap, Fragment), DomHostError> {
        let styles = self.styles(document)?;
        let fonts = FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))?;
        layout_with_styles(VIEWPORT_WIDTH, styles, document, fonts)
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout_with_cssom_classified(document, sheet_overrides, adopted_sheets)
            .map(|(styles, fragment, _)| (styles, fragment))
    }

    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        let (styles, _) = styles_with_loader_classified(
            viewport,
            document,
            &mut NoLoader,
            None,
            sheet_overrides,
            adopted_sheets,
            false,
        )?;
        let fonts = FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))?;
        layout_with_styles(viewport.0, styles, document, fonts)
    }

    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, AnimationLayoutImpact), DomHostError> {
        let mut loader = NoLoader;
        let (styles, impact) = styles_with_loader_classified(
            (VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            document,
            &mut loader,
            None,
            sheet_overrides,
            adopted_sheets,
            false,
        )?;
        let fonts = FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))?;
        let (styles, fragment) = layout_with_styles(VIEWPORT_WIDTH, styles, document, fonts)?;
        Ok((styles, fragment, impact))
    }
}

impl DocumentView for FileDocumentView {
    fn viewport(&self) -> (f64, f64) {
        (VIEWPORT_WIDTH, VIEWPORT_HEIGHT)
    }

    fn styles(&self, document: &Document) -> Result<StyleMap, DomHostError> {
        self.styles_with_cssom(document, &HashMap::new(), &HashMap::new())
    }

    fn styles_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut loader = self.loader.clone();
        let profile_loader = self.loader.clone();
        styles_with_loader(
            document,
            &mut loader,
            Some(&|href| profile_loader.read_bytes(href)),
            sheet_overrides,
            adopted_sheets,
            false,
        )
    }

    fn styles_for_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<StyleMap, DomHostError> {
        let mut loader = self.loader.clone();
        let profile_loader = self.loader.clone();
        styles_with_loader(
            document,
            &mut loader,
            Some(&|href| profile_loader.read_bytes(href)),
            sheet_overrides,
            adopted_sheets,
            true,
        )
    }

    fn sheet_css_text(
        &self,
        document: &Document,
        owner: NodeSlot,
        sheet_overrides: &HashMap<NodeSlot, String>,
    ) -> Result<Option<String>, DomHostError> {
        let mut loader = self.loader.clone();
        effective_sheet_text(document, owner, &mut loader, sheet_overrides).map_err(dom_host_error)
    }

    fn layout(&self, document: &Document) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout_with_cssom(document, &HashMap::new(), &HashMap::new())
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        self.layout_with_cssom_classified(document, sheet_overrides, adopted_sheets)
            .map(|(styles, fragment, _)| (styles, fragment))
    }

    fn layout_with_cssom_classified(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment, AnimationLayoutImpact), DomHostError> {
        let mut loader = self.loader.clone();
        let profile_loader = self.loader.clone();
        let (styles, impact) = styles_with_loader_classified(
            (VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            document,
            &mut loader,
            Some(&|href| profile_loader.read_bytes(href)),
            sheet_overrides,
            adopted_sheets,
            false,
        )?;
        let fonts = self.font_set_with_cssom(document, sheet_overrides, adopted_sheets)?;
        let (styles, fragment) = layout_with_styles(VIEWPORT_WIDTH, styles, document, fonts)?;
        Ok((styles, fragment, impact))
    }

    fn layout_in_viewport(
        &self,
        document: &Document,
        viewport: (f64, f64),
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        let mut loader = self.loader.clone();
        let profile_loader = self.loader.clone();
        let (styles, _) = styles_with_loader_classified(
            viewport,
            document,
            &mut loader,
            Some(&|href| profile_loader.read_bytes(href)),
            sheet_overrides,
            adopted_sheets,
            false,
        )?;
        let fonts = self.font_set_with_cssom(document, sheet_overrides, adopted_sheets)?;
        layout_with_styles(viewport.0, styles, document, fonts)
    }

    fn font_set_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<FontSet, DomHostError> {
        let mut loader = self.loader.clone();
        build_scoped_font_set(document, &mut loader, sheet_overrides, adopted_sheets)
    }
}

/// Immutable point-in-fragment inputs shared by the recursive hit walk.
fn collect_element_boxes(
    root: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    boxes: &mut Vec<PhysicalRect>,
) {
    collect(root, element, boxes);
    if boxes.is_empty() {
        let boxless = styles.style(element).is_some_and(|s| {
            matches!(
                s.get("display"),
                Some(PropertyValue::Keyword(kw))
                    if kw.eq_ignore_ascii_case("none") || kw.eq_ignore_ascii_case("contents")
            )
        });
        if !boxless {
            collect_inline_text(root, element, boxes);
        }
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

fn collect_inline_text(fragment: &Fragment, element: NodeSlot, boxes: &mut Vec<PhysicalRect>) {
    if fragment.kind == FragmentKind::Text
        && fragment.box_pseudo.is_none()
        && fragment.node == Some(element)
    {
        boxes.push(fragment.rect);
    }
    for child in &fragment.children {
        collect_inline_text(child, element, boxes);
    }
}

/// Element border boxes only. Lines, text, anonymous boxes, and effect
/// wrappers are not the border box CSSOM View measures.
fn border_box(fragment: &Fragment) -> Option<NodeSlot> {
    if fragment.box_pseudo.is_none()
        && matches!(
            fragment.kind,
            FragmentKind::Block
                | FragmentKind::Float { .. }
                | FragmentKind::InlineBlock
                | FragmentKind::Flex
                | FragmentKind::Grid
                | FragmentKind::Table
                | FragmentKind::TableRowGroup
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

/// CSSOM View §6: no boxes is the zero rect. Every box empty keeps the first.
/// Otherwise the union of the boxes that have area.
pub(super) fn union_border_boxes(boxes: &[PhysicalRect]) -> ClientRect {
    let Some(first) = boxes.first() else {
        return ClientRect::EMPTY;
    };
    let mut area = boxes.iter().filter(|rect| has_area(rect));
    let Some(start) = area.next() else {
        return client_rect(*first);
    };
    bounds(*start, area)
}

fn bounds<'a>(start: PhysicalRect, area: impl Iterator<Item = &'a PhysicalRect>) -> ClientRect {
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

pub(super) fn client_rect(rect: PhysicalRect) -> ClientRect {
    ClientRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

fn root_font_size_px(document: &Document, styles: &StyleMap, viewport: (f64, f64)) -> f64 {
    super::element_child(document, document.root())
        .ok()
        .flatten()
        .and_then(|root_el| styles.style(root_el))
        .map_or(16.0, |rs| rs.computed_font_size_px(16.0, viewport))
}

fn is_boxless_display(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(kw))
            if kw.eq_ignore_ascii_case("none") || kw.eq_ignore_ascii_case("contents")
    )
}

fn has_display_none_ancestor(document: &Document, styles: &StyleMap, element: NodeSlot) -> bool {
    let Ok(slots) = SlotAssignments::collect(document, element) else {
        return false;
    };
    let mut cursor = element;
    let mut guard = 0usize;
    while let Some(parent) = slots
        .assigned_slot(cursor)
        .or_else(|| document.parent(cursor).ok().flatten())
    {
        guard += 1;
        if guard > 512 || parent == document.root() {
            break;
        }
        let anc = document
            .shadow_host(parent)
            .ok()
            .flatten()
            .unwrap_or(parent);
        cursor = anc;
        let Some(anc_style) = styles.style(anc) else {
            return true;
        };
        if matches!(
            anc_style.get("display"),
            Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("none")
        ) {
            return true;
        }
    }
    false
}

/// Spec: CSS Overflow 3 §3.1. A visible axis stays visible alongside
/// clip, but computes to auto alongside scrollable overflow.
fn overflow_clip_axes(style: &ComputedStyle) -> (bool, bool) {
    let axis = |prop| match style.get(prop).or_else(|| style.get("overflow")) {
        Some(PropertyValue::Keyword(kw)) => kw.as_str(),
        _ => "visible",
    };
    let x = axis("overflow-x");
    let y = axis("overflow-y");
    let clips =
        |value: &str, other: &str| value != "visible" || !matches!(other, "visible" | "clip");
    (clips(x, y), clips(y, x))
}

fn style_clips_overflow(style: &ComputedStyle) -> bool {
    overflow_clip_axes(style) != (false, false)
}

fn style_vertical_writing_mode(style: &ComputedStyle) -> bool {
    matches!(
        style.get("writing-mode"),
        Some(PropertyValue::Keyword(kw))
            if matches!(
                kw.to_ascii_lowercase().as_str(),
                "vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr"
            )
    )
}

fn resolve_padding_side(style: &ComputedStyle, name: &str, ctx: &ValueContext) -> f64 {
    match style.get(name) {
        Some(PropertyValue::LengthPercentage(lp)) => lp.resolve(ctx).unwrap_or(0.0).max(0.0),
        _ => 0.0,
    }
}

fn parent_content_width(
    root: &Fragment,
    element: NodeSlot,
    styles: &StyleMap,
    viewport: (f64, f64),
    root_font_px: f64,
) -> f64 {
    let Some(parent_frag) = find_parent_box(root, element) else {
        return viewport.0;
    };
    let mut w =
        (parent_frag.rect.width - parent_frag.border.left - parent_frag.border.right).max(0.0);
    if let Some(p_node) = parent_frag.node
        && let Some(p_style) = styles.style(p_node)
    {
        let mut p_ctx = ValueContext::with_viewport(viewport.0, viewport.1);
        p_ctx.root_font_size = root_font_px;
        p_ctx.font_size = p_style.computed_font_size_px(root_font_px, viewport);
        p_ctx.percentage_basis = Some(viewport.0);
        let pl = resolve_padding_side(p_style, "padding-left", &p_ctx);
        let pr = resolve_padding_side(p_style, "padding-right", &p_ctx);
        w = (w - pl - pr).max(0.0);
    }
    w
}

fn find_parent_box(fragment: &Fragment, target: NodeSlot) -> Option<&Fragment> {
    for child in &fragment.children {
        if border_box(child) == Some(target) {
            return border_box(fragment).map(|_| fragment);
        }
        if let Some(found) = find_parent_box(child, target) {
            return Some(found);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn compute_box_metrics(
    document: &Document,
    styles: &StyleMap,
    root: &Fragment,
    element: NodeSlot,
    style: &ComputedStyle,
    is_root_element: bool,
    is_svg: bool,
    viewport: (f64, f64),
) -> LayoutBoxMetrics {
    let root_font_px = root_font_size_px(document, styles, viewport);
    let mut raw_boxes = Vec::new();
    collect_element_boxes(root, styles, element, &mut raw_boxes);
    let principal = first_box(root, element);
    let clips_overflow = style_clips_overflow(style);
    let vertical_writing_mode = style_vertical_writing_mode(style);
    let Some(frag) = principal else {
        let rect = union_border_boxes(&raw_boxes);
        return LayoutBoxMetrics {
            has_box: true,
            is_inline: !is_svg,
            is_root_element,
            is_svg,
            clips_overflow,
            vertical_writing_mode,
            border_box: rect,
            scroll_width: if is_svg { rect.width } else { 0.0 },
            scroll_height: if is_svg { rect.height } else { 0.0 },
            ..LayoutBoxMetrics::EMPTY
        };
    };
    let rect = union_border_boxes(&raw_boxes);
    let basis = parent_content_width(root, element, styles, viewport, root_font_px);
    let mut ctx = ValueContext::with_viewport(viewport.0, viewport.1);
    ctx.root_font_size = root_font_px;
    ctx.font_size = style.computed_font_size_px(root_font_px, viewport);
    ctx.percentage_basis = Some(basis);
    ctx.is_vertical_writing_mode = vertical_writing_mode;
    let padding_top = resolve_padding_side(style, "padding-top", &ctx);
    let padding_right = resolve_padding_side(style, "padding-right", &ctx);
    let padding_bottom = resolve_padding_side(style, "padding-bottom", &ctx);
    let padding_left = resolve_padding_side(style, "padding-left", &ctx);
    let pad_w = (rect.width - frag.border.left - frag.border.right).max(0.0);
    let pad_h = (rect.height - frag.border.top - frag.border.bottom).max(0.0);
    let (pad_x, pad_y) = frag.padding_origin();
    let (mut scroll_w, mut scroll_h) = (pad_w, pad_h);
    accumulate_scroll_overflow(frag, styles, pad_x, pad_y, &mut scroll_w, &mut scroll_h);
    LayoutBoxMetrics {
        has_box: true,
        is_inline: false,
        is_root_element,
        is_svg,
        clips_overflow,
        vertical_writing_mode,
        border_box: rect,
        border_top: frag.border.top,
        border_right: frag.border.right,
        border_bottom: frag.border.bottom,
        border_left: frag.border.left,
        padding_top,
        padding_right,
        padding_bottom,
        padding_left,
        scroll_width: scroll_w,
        scroll_height: scroll_h,
    }
}

fn accumulate_scroll_overflow(
    frag: &Fragment,
    styles: &StyleMap,
    pad_x: f64,
    pad_y: f64,
    max_w: &mut f64,
    max_h: &mut f64,
) {
    for child in &frag.children {
        if child.rect.width > 0.0 || child.rect.height > 0.0 {
            *max_w = max_w.max(child.rect.x + child.rect.width - pad_x);
            *max_h = max_h.max(child.rect.y + child.rect.height - pad_y);
        }
        let child_clips = child
            .node
            .and_then(|n| styles.style(n))
            .is_some_and(|s| style_clips_overflow(s));
        if !child_clips {
            accumulate_scroll_overflow(child, styles, pad_x, pad_y, max_w, max_h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_intersection_clip(
    document: &Document,
    styles: &StyleMap,
    frag_root: &Fragment,
    target: NodeSlot,
    stop_root: Option<NodeSlot>,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
) -> Result<Option<ClientRect>, DomError> {
    let mut clip = ClientRect {
        x: -1.0e18,
        y: -1.0e18,
        width: 2.0e18,
        height: 2.0e18,
    };
    let slots = SlotAssignments::collect(document, target)?;
    let mut cur = target;
    let mut reached_stop = stop_root.is_none();
    let mut guard = 0usize;
    while let Some(cb) = next_containing_block(document, styles, &slots, cur)? {
        guard += 1;
        if guard > 512 {
            break;
        }
        if Some(cb) == stop_root {
            reached_stop = true;
            break;
        }
        let is_doc_root_el = document.parent(cb)? == Some(document.root());
        if !is_doc_root_el
            && let Some(style) = styles.style(cb)
            && style_clips_overflow(style)
            && let Some(mut pad_rect) = transformed_padding_rect(
                frag_root,
                styles,
                cb,
                viewport,
                root_font_px,
                resample_time_ms,
            )
        {
            let (clip_x, clip_y) = overflow_clip_axes(style);
            if !clip_x {
                pad_rect.x = clip.x;
                pad_rect.width = clip.width;
            }
            if !clip_y {
                pad_rect.y = clip.y;
                pad_rect.height = clip.height;
            }
            let Some(next_clip) = intersect_client_rects(clip, pad_rect) else {
                return Ok(None);
            };
            clip = next_clip;
        }
        cur = cb;
    }
    if !reached_stop {
        return Ok(None);
    }
    Ok(Some(clip))
}

fn intersect_client_rects(a: ClientRect, b: ClientRect) -> Option<ClientRect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 < x0 || y1 < y0 {
        None
    } else {
        Some(ClientRect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        })
    }
}

fn next_containing_block(
    document: &Document,
    styles: &StyleMap,
    slots: &SlotAssignments,
    element: NodeSlot,
) -> Result<Option<NodeSlot>, DomError> {
    let pos = styles
        .style(element)
        .and_then(|s| match s.get("position") {
            Some(PropertyValue::Keyword(k)) => Some(k.as_str()),
            _ => None,
        })
        .unwrap_or("static");
    let is_fixed = pos.eq_ignore_ascii_case("fixed");
    let is_abs = pos.eq_ignore_ascii_case("absolute");
    let mut cursor = element;
    while let Some(parent) = slots.assigned_slot(cursor).or(document.parent(cursor)?) {
        if parent == document.root() {
            return Ok(None);
        }
        let anc = document.shadow_host(parent)?.unwrap_or(parent);
        cursor = anc;
        let Some(anc_style) = styles.style(anc) else {
            continue;
        };
        if matches!(
            anc_style.get("display"),
            Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("contents")
        ) {
            continue;
        }
        let forms_fixed = ae_layout::forms_fixed_containing_block(anc_style);
        if is_fixed {
            if forms_fixed {
                return Ok(Some(anc));
            }
        } else if is_abs {
            let anc_pos = match anc_style.get("position") {
                Some(PropertyValue::Keyword(k)) => k.as_str(),
                _ => "static",
            };
            if !anc_pos.eq_ignore_ascii_case("static") || forms_fixed {
                return Ok(Some(anc));
            }
        } else {
            return Ok(Some(anc));
        }
    }
    Ok(None)
}

type ElementScrolls = HashMap<NodeSlot, (f32, f32)>;

#[derive(Debug, Clone, Copy)]
struct Affine2D {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Affine2D {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translation(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    fn scale(sx: f64, sy: f64) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    fn multiply(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    fn map_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn map_rect(self, rect: PhysicalRect) -> PhysicalRect {
        let corners = [
            self.map_point(rect.x, rect.y),
            self.map_point(rect.x + rect.width, rect.y),
            self.map_point(rect.x, rect.y + rect.height),
            self.map_point(rect.x + rect.width, rect.y + rect.height),
        ];
        let mut min_x = corners[0].0;
        let mut max_x = corners[0].0;
        let mut min_y = corners[0].1;
        let mut max_y = corners[0].1;
        for &(cx, cy) in &corners[1..] {
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_y = min_y.min(cy);
            max_y = max_y.max(cy);
        }
        PhysicalRect {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_element_boxes_transformed(
    root: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
    scrolls: &ElementScrolls,
    boxes: &mut Vec<PhysicalRect>,
) {
    collect_transformed(
        root,
        styles,
        element,
        viewport,
        root_font_px,
        resample_time_ms,
        Affine2D::IDENTITY,
        scrolls,
        boxes,
    );
    if boxes.is_empty() && !styles.style(element).is_some_and(|s| is_boxless_display(s)) {
        collect_inline_text_transformed(
            root,
            styles,
            element,
            viewport,
            root_font_px,
            resample_time_ms,
            Affine2D::IDENTITY,
            scrolls,
            boxes,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_transformed(
    fragment: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
    parent_affine: Affine2D,
    scrolls: &ElementScrolls,
    boxes: &mut Vec<PhysicalRect>,
) {
    let own_affine = if let Some(node) = border_box(fragment) {
        parent_affine.multiply(fragment_local_affine(
            styles,
            node,
            fragment.rect,
            viewport,
            root_font_px,
            resample_time_ms,
        ))
    } else {
        parent_affine
    };
    if border_box(fragment) == Some(element) {
        boxes.push(own_affine.map_rect(fragment.rect));
    }
    let content_affine = scrolled_content(fragment, own_affine, scrolls);
    for child in &fragment.children {
        collect_transformed(
            child,
            styles,
            element,
            viewport,
            root_font_px,
            resample_time_ms,
            content_affine,
            scrolls,
            boxes,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_text_transformed(
    fragment: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
    parent_affine: Affine2D,
    scrolls: &ElementScrolls,
    boxes: &mut Vec<PhysicalRect>,
) {
    let own_affine = if let Some(node) = border_box(fragment) {
        parent_affine.multiply(fragment_local_affine(
            styles,
            node,
            fragment.rect,
            viewport,
            root_font_px,
            resample_time_ms,
        ))
    } else {
        parent_affine
    };
    if fragment.kind == FragmentKind::Text
        && fragment.box_pseudo.is_none()
        && fragment.node == Some(element)
    {
        boxes.push(own_affine.map_rect(fragment.rect));
    }
    let content_affine = scrolled_content(fragment, own_affine, scrolls);
    for child in &fragment.children {
        collect_inline_text_transformed(
            child,
            styles,
            element,
            viewport,
            root_font_px,
            resample_time_ms,
            content_affine,
            scrolls,
            boxes,
        );
    }
}

/// The space of `fragment`'s content: its own, moved by its element's scroll
/// offset.
///
/// Spec: CSSOM View §6 (`getClientRects` reports scrolled positions).
fn scrolled_content(fragment: &Fragment, own: Affine2D, scrolls: &ElementScrolls) -> Affine2D {
    match border_box(fragment).and_then(|node| scrolls.get(&node)) {
        Some(&(x, y)) => own.multiply(Affine2D::translation(-f64::from(x), -f64::from(y))),
        None => own,
    }
}

fn transformed_padding_rect(
    root: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
) -> Option<ClientRect> {
    find_transformed_padding(
        root,
        styles,
        element,
        viewport,
        root_font_px,
        resample_time_ms,
        Affine2D::IDENTITY,
    )
}

#[allow(clippy::too_many_arguments)]
fn find_transformed_padding(
    fragment: &Fragment,
    styles: &StyleMap,
    element: NodeSlot,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
    parent_affine: Affine2D,
) -> Option<ClientRect> {
    let own_affine = if let Some(node) = border_box(fragment) {
        parent_affine.multiply(fragment_local_affine(
            styles,
            node,
            fragment.rect,
            viewport,
            root_font_px,
            resample_time_ms,
        ))
    } else {
        parent_affine
    };
    if border_box(fragment) == Some(element) {
        let pad = PhysicalRect {
            x: fragment.rect.x + fragment.border.left,
            y: fragment.rect.y + fragment.border.top,
            width: (fragment.rect.width - fragment.border.left - fragment.border.right).max(0.0),
            height: (fragment.rect.height - fragment.border.top - fragment.border.bottom).max(0.0),
        };
        return Some(client_rect(own_affine.map_rect(pad)));
    }
    for child in &fragment.children {
        if let Some(found) = find_transformed_padding(
            child,
            styles,
            element,
            viewport,
            root_font_px,
            resample_time_ms,
            own_affine,
        ) {
            return Some(found);
        }
    }
    None
}

fn fragment_local_affine(
    styles: &StyleMap,
    node: NodeSlot,
    rect: PhysicalRect,
    viewport: (f64, f64),
    root_font_px: f64,
    resample_time_ms: Option<f64>,
) -> Affine2D {
    let Some(base_style) = styles.style(node) else {
        return Affine2D::IDENTITY;
    };
    let resampled = resample_time_ms.and_then(|time_ms| {
        base_style
            .fast_animations
            .as_ref()
            .and_then(|fast| fast.resample_compositor(base_style, time_ms))
            .map(|(updated, _)| updated)
    });
    let style: &ComputedStyle = resampled.as_ref().unwrap_or(base_style);
    let Some(PropertyValue::Tokens(tokens)) = style.get("transform") else {
        return Affine2D::IDENTITY;
    };
    let mut ctx = ValueContext::with_viewport(viewport.0, viewport.1);
    ctx.root_font_size = root_font_px;
    ctx.font_size = style.computed_font_size_px(root_font_px, viewport);
    let Some(matrix) = parse_transform_list(tokens, rect, &ctx) else {
        return Affine2D::IDENTITY;
    };
    let (ox, oy) = resolve_transform_origin(style, rect, &ctx);
    Affine2D::translation(ox, oy)
        .multiply(matrix)
        .multiply(Affine2D::translation(-ox, -oy))
}

fn resolve_transform_origin(
    style: &ComputedStyle,
    rect: PhysicalRect,
    ctx: &ValueContext,
) -> (f64, f64) {
    let default_origin = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
    let Some(PropertyValue::Tokens(tokens)) = style.get("transform-origin") else {
        return default_origin;
    };
    let parts: Vec<&ComponentValue> = tokens
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    if parts.is_empty() {
        return default_origin;
    }
    let resolve_axis = |cv: &ComponentValue, size: f64, is_y: bool| -> Option<f64> {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = cv {
            return match kw.to_ascii_lowercase().as_str() {
                "left" if !is_y => Some(0.0),
                "right" if !is_y => Some(size),
                "top" if is_y => Some(0.0),
                "bottom" if is_y => Some(size),
                "center" => Some(size * 0.5),
                _ => None,
            };
        }
        let mut axis_ctx = *ctx;
        axis_ctx.percentage_basis = Some(size);
        LengthPercentage::parse(std::slice::from_ref(cv))
            .ok()
            .and_then(|lp| lp.resolve(&axis_ctx))
    };
    if parts.len() == 1 {
        if let ComponentValue::PreservedToken(Token::Ident(kw)) = parts[0] {
            match kw.to_ascii_lowercase().as_str() {
                "top" => return (rect.x + rect.width * 0.5, rect.y),
                "bottom" => return (rect.x + rect.width * 0.5, rect.y + rect.height),
                _ => {}
            }
        }
        let dx = resolve_axis(parts[0], rect.width, false).unwrap_or(rect.width * 0.5);
        return (rect.x + dx, rect.y + rect.height * 0.5);
    }
    let dx = resolve_axis(parts[0], rect.width, false).unwrap_or(rect.width * 0.5);
    let dy = resolve_axis(parts[1], rect.height, true).unwrap_or(rect.height * 0.5);
    (rect.x + dx, rect.y + dy)
}

fn parse_transform_list(
    tokens: &[ComponentValue],
    rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<Affine2D> {
    let mut mat = Affine2D::IDENTITY;
    for cv in tokens {
        match cv {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::Function { name, value } => {
                mat = mat.multiply(eval_transform_fn(name, value, rect, ctx)?);
            }
            _ => return None,
        }
    }
    Some(mat)
}

fn split_fn_args(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let has_comma = values
        .iter()
        .any(|v| matches!(v, ComponentValue::PreservedToken(Token::Comma)));
    let mut out = Vec::new();
    if has_comma {
        let mut start = 0usize;
        for (idx, v) in values.iter().enumerate() {
            if matches!(v, ComponentValue::PreservedToken(Token::Comma)) {
                out.push(&values[start..idx]);
                start = idx + 1;
            }
        }
        if start <= values.len() {
            out.push(&values[start..]);
        }
    } else {
        for (idx, v) in values.iter().enumerate() {
            if !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)) {
                out.push(&values[idx..=idx]);
            }
        }
    }
    out
}

fn parse_tf_num(arg: &[ComponentValue]) -> Option<f64> {
    let trimmed: Vec<&ComponentValue> = arg
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match trimmed.as_slice() {
        [ComponentValue::PreservedToken(Token::Number { value, .. })] => Some(*value),
        _ => None,
    }
}

fn parse_tf_scale(arg: &[ComponentValue]) -> Option<f64> {
    if let Some(n) = parse_tf_num(arg) {
        return Some(n);
    }
    let trimmed: Vec<&ComponentValue> = arg
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    match trimmed.as_slice() {
        [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => Some(*value / 100.0),
        _ => None,
    }
}

fn parse_tf_len(arg: &[ComponentValue], basis: f64, ctx: &ValueContext) -> Option<f64> {
    let mut lctx = *ctx;
    lctx.percentage_basis = Some(basis);
    LengthPercentage::parse(arg)
        .ok()
        .and_then(|lp| lp.resolve(&lctx))
}

fn parse_tf_angle_rad(arg: &[ComponentValue]) -> Option<f64> {
    if parse_tf_num(arg) == Some(0.0) {
        return Some(0.0);
    }
    parse_angle(arg)
        .ok()
        .map(|ang| ang.to_degrees().to_radians())
}

fn eval_transform_fn(
    name: &str,
    values: &[ComponentValue],
    rect: PhysicalRect,
    ctx: &ValueContext,
) -> Option<Affine2D> {
    let args = split_fn_args(values);
    match name.to_ascii_lowercase().as_str() {
        "matrix" if args.len() == 6 => Some(Affine2D {
            a: parse_tf_num(args[0])?,
            b: parse_tf_num(args[1])?,
            c: parse_tf_num(args[2])?,
            d: parse_tf_num(args[3])?,
            e: parse_tf_num(args[4])?,
            f: parse_tf_num(args[5])?,
        }),
        "translate" | "translatex" if args.len() == 1 => Some(Affine2D::translation(
            parse_tf_len(args[0], rect.width, ctx)?,
            0.0,
        )),
        "translate" if args.len() == 2 => Some(Affine2D::translation(
            parse_tf_len(args[0], rect.width, ctx)?,
            parse_tf_len(args[1], rect.height, ctx)?,
        )),
        "translate3d" if args.len() == 3 => {
            let tz = parse_tf_len(args[2], 0.0, ctx)?;
            (tz.abs() <= 1e-9).then_some(Affine2D::translation(
                parse_tf_len(args[0], rect.width, ctx)?,
                parse_tf_len(args[1], rect.height, ctx)?,
            ))
        }
        "translatey" if args.len() == 1 => Some(Affine2D::translation(
            0.0,
            parse_tf_len(args[0], rect.height, ctx)?,
        )),
        "scale" if args.len() == 1 => {
            let s = parse_tf_scale(args[0])?;
            Some(Affine2D::scale(s, s))
        }
        "scale" if args.len() == 2 => Some(Affine2D::scale(
            parse_tf_scale(args[0])?,
            parse_tf_scale(args[1])?,
        )),
        "scalex" if args.len() == 1 => Some(Affine2D::scale(parse_tf_scale(args[0])?, 1.0)),
        "scaley" if args.len() == 1 => Some(Affine2D::scale(1.0, parse_tf_scale(args[0])?)),
        "rotate" | "rotatez" if args.len() == 1 => {
            let (sin, cos) = parse_tf_angle_rad(args[0])?.sin_cos();
            Some(Affine2D {
                a: cos,
                b: sin,
                c: -sin,
                d: cos,
                e: 0.0,
                f: 0.0,
            })
        }
        "skew" | "skewx" if args.len() == 1 => Some(Affine2D {
            a: 1.0,
            b: 0.0,
            c: parse_tf_angle_rad(args[0])?.tan(),
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }),
        "skew" if args.len() == 2 => Some(Affine2D {
            a: 1.0,
            b: parse_tf_angle_rad(args[1])?.tan(),
            c: parse_tf_angle_rad(args[0])?.tan(),
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }),
        "skewy" if args.len() == 1 => Some(Affine2D {
            a: 1.0,
            b: parse_tf_angle_rad(args[0])?.tan(),
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }),
        _ => None,
    }
}
