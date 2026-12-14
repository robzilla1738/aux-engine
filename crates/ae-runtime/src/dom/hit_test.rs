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
use ae_dom::{Document, DomError, Namespace, SlotAssignments};
use ae_js_vm::{ClientRect, DomHostError, ElementOffsets};
use ae_layout::{ConstraintSpace, ElementNode, Fragment, FragmentKind, Node, PhysicalRect};
use ae_render_tree::{RenderTree, ScopedBuildOptions, StyleMap};
use ae_style::PropertyValue;
use ae_style::computed::BoxPseudo;
use ae_text::{Face, FontSet};

use std::collections::HashMap;

use ae_css::stylesheet::{RuleCondition, Stylesheet};

use super::dom_host_error;
use super::layout_tree::LayoutArena;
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

pub trait DocumentView {
    /// CSS viewport size, width then height.
    fn viewport(&self) -> (f64, f64);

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

pub(super) fn unretargeted_element_from_point(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    Ok(
        unretargeted_elements_from_point(view, document, sheet_overrides, adopted_sheets, x, y)?
            .first()
            .copied(),
    )
}

/// All unretargeted elements at the point, topmost first. The fragment walk
/// is bottom-to-top paint order for this layout tree; reversing it preserves
/// the same top element as `elementFromPoint` and exposes the rest of the
/// stack for `elementsFromPoint`.
pub(super) fn unretargeted_elements_from_point(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    x: f64,
    y: f64,
) -> Result<Vec<NodeSlot>, DomHostError> {
    if !in_viewport(view.viewport(), x, y) {
        return Ok(Vec::new());
    }
    let (styles, root) = view.layout_with_cssom(document, sheet_overrides, adopted_sheets)?;
    let mut hits = Vec::new();
    visit(&root, x, y, &styles, &mut hits);
    hits.reverse();
    hits.dedup();
    Ok(hits)
}

pub(super) fn element_from_point(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    x: f64,
    y: f64,
) -> Result<Option<NodeSlot>, DomHostError> {
    let hit =
        unretargeted_element_from_point(view, document, sheet_overrides, adopted_sheets, x, y)?;
    // CSSOM View §5 and WHATWG DOM §2.9. A document hit must never
    // expose a node inside a shadow root, even if the root is open.
    hit.map(|node| document.retarget(node, document.root()))
        .transpose()
        .map_err(dom_host_error)
}

/// CSSOM View §5 `Document.elementsFromPoint(x, y)`. Every hit is retargeted
/// into the document tree before duplicates are removed, so a shadow host and
/// its descendants cannot expose shadow-internal identity through this list.
pub(super) fn elements_from_point(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    x: f64,
    y: f64,
) -> Result<Vec<NodeSlot>, DomHostError> {
    let hits =
        unretargeted_elements_from_point(view, document, sheet_overrides, adopted_sheets, x, y)?;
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

/// CSSOM View §6. Snapshot all fragments in content order before deriving
/// the bounding box. Zero-area fragments belong in the list.
pub(super) fn boxes(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    element: NodeSlot,
) -> Result<Vec<PhysicalRect>, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(Vec::new());
    }
    let (styles, root) = view.layout_with_cssom(document, sheet_overrides, adopted_sheets)?;
    let mut boxes = Vec::new();
    collect_element_boxes(&root, &styles, element, &mut boxes);
    Ok(boxes)
}

/// CSSOM §7.2. Resolve against the latest cascade on each property read.
pub(super) fn display(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    element: NodeSlot,
) -> Result<String, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(String::new());
    }
    let styles = view.styles_with_cssom(document, sheet_overrides, adopted_sheets)?;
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

/// CSSOM View §7. Position uses the first fragment, size uses the bounds
/// of all the principal box's fragments, including zero-width fragments.
pub(super) fn offsets(
    view: &dyn DocumentView,
    document: &Document,
    sheet_overrides: &HashMap<NodeSlot, String>,
    adopted_sheets: &AdoptedSheetMap,
    element: NodeSlot,
) -> Result<ElementOffsets, DomHostError> {
    if !document.is_connected(element).map_err(dom_host_error)? {
        return Ok(ElementOffsets::EMPTY);
    }
    let (styles, root) = view.layout_with_cssom(document, sheet_overrides, adopted_sheets)?;
    let mut boxes = Vec::new();
    collect_element_boxes(&root, &styles, element, &mut boxes);
    let Some(first) = boxes.first() else {
        return Ok(ElementOffsets::EMPTY);
    };
    let mut rect = bounds(*first, boxes.iter().skip(1));
    let body = super::body_of(document).map_err(dom_host_error)?;
    let parent = offset_parent(document, &styles, &root, element, body).map_err(dom_host_error)?;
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
    let mut collected = collect_stylesheets_with_overrides(document, loader, sheet_overrides)
        .map_err(dom_host_error)?;
    if let Some(fetch) = color_profile_fetch {
        collected.apply_color_profiles(fetch);
    }
    let media = media_environment((VIEWPORT_WIDTH, VIEWPORT_HEIGHT));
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
        return Ok(initial);
    }
    let Some(container_boxes) = measure_container_boxes(document, &initial) else {
        return Ok(initial);
    };
    if container_boxes.is_empty() {
        return Ok(initial);
    }
    RenderTree::build_scoped_with_options(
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
    .map_err(dom_host_error)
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
    document: &Document,
    styles: &StyleMap,
) -> Option<HashMap<NodeSlot, ae_style::ContainerBox>> {
    let fonts = Arc::new(FontSet::builtin().ok()?);
    let arena = LayoutArena::build(document, styles, fonts).ok()?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(VIEWPORT_WIDTH))
        .ok()?;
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
    styles: StyleMap,
    document: &Document,
    fonts: FontSet,
) -> Result<(StyleMap, Fragment), DomHostError> {
    let arena = LayoutArena::build(document, &styles, Arc::new(fonts))
        .map_err(|error| DomHostError::Host(error.to_string()))?;
    let laid = arena
        .layout(&ConstraintSpace::horizontal(VIEWPORT_WIDTH))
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
        layout_with_styles(styles, document, fonts)
    }

    fn layout_with_cssom(
        &self,
        document: &Document,
        sheet_overrides: &HashMap<NodeSlot, String>,
        adopted_sheets: &AdoptedSheetMap,
    ) -> Result<(StyleMap, Fragment), DomHostError> {
        let styles = self.styles_with_cssom(document, sheet_overrides, adopted_sheets)?;
        let fonts = FontSet::builtin().map_err(|error| DomHostError::Host(error.to_string()))?;
        layout_with_styles(styles, document, fonts)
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
        let styles = self.styles_with_cssom(document, sheet_overrides, adopted_sheets)?;
        let fonts = self.font_set_with_cssom(document, sheet_overrides, adopted_sheets)?;
        layout_with_styles(styles, document, fonts)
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

/// Later fragments paint above earlier ones, so the last containing box wins.
/// `::before` and `::after` boxes hit-test targeting their originating element.
fn visit(fragment: &Fragment, x: f64, y: f64, styles: &StyleMap, hits: &mut Vec<NodeSlot>) {
    if let Some(node) = hit_box(fragment)
        && contains(fragment.rect, x, y)
        && !pointer_events_none_for_fragment(styles, node, fragment.box_pseudo)
    {
        hits.push(node);
    }
    for child in &fragment.children {
        visit(child, x, y, styles, hits);
    }
}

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

fn hit_box(fragment: &Fragment) -> Option<NodeSlot> {
    if matches!(
        fragment.box_pseudo,
        None | Some(BoxPseudo::Before | BoxPseudo::After)
    ) && matches!(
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

fn pointer_events_none_for_fragment(
    styles: &StyleMap,
    node: NodeSlot,
    pseudo: Option<BoxPseudo>,
) -> bool {
    let pseudo_name = match pseudo {
        Some(BoxPseudo::Before) => Some("::before"),
        Some(BoxPseudo::After) => Some("::after"),
        _ => None,
    };
    if let Some(p_name) = pseudo_name
        && let Some(p_style) = styles.cssom_style(node, Some(p_name))
        && let Some(PropertyValue::Keyword(kw)) = p_style.get("pointer-events")
    {
        return kw.eq_ignore_ascii_case("none");
    }
    pointer_events_none(styles, node)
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
