//! Vector shape, gradient, `<use>`, and XML `.svg` conversion to `ae_layout::SvgDraw`.
//!
//! Spec: SVG 2 §§5.5, 6.1, 8.5, 9.3, 10, 13.4–13.6 and CSS Images 3 §4.3.1.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parser::{parse_component_values_str, serialize_component_values};
use ae_css::{Rgba, Stylesheet, parse_declaration_list};
use ae_dom::DomError;
use ae_layout::{
    ConstraintSpace, SvgDraw, SvgDrawStats, SvgSizing, ViewBox, collect_svg_node_draws_with_stats,
};
use ae_layout::{
    SVG_CSS_PREFIX, SVG_NATURAL_SIZE, SVG_TRANSFORM_PROPERTIES, SVG_UNREPRODUCIBLE, run_nested,
};
use ae_style::computed::PropertyValue;
use ae_style::properties::validate_declaration_value;
use ae_style::{Element as StyleElement, ElementState, MatchingContext, matches_complex};
use ae_xml::{XmlDocument, XmlParser};

use super::{ImageSize, SVG_NAMESPACE_URI, Viewport};
use crate::dom::layout_tree::LayoutTreeError;

/// Elements the copied tree keeps, which bounds its memory; further ones are
/// counted.
const MAX_SVG_NODES: usize = 1 << 20;
/// Bytes of text, and text nodes, one viewport outlines.
const MAX_OUTLINED_TEXT: usize = 1 << 20;
fn natural_size([(width, height), stored]: [(u32, u32); 2]) -> (String, String) {
    (
        SVG_NATURAL_SIZE.to_owned(),
        format!("{width} {height} {} {}", stored.0, stored.1),
    )
}

/// Copied elements to collect in one pass.
const BATCH_NODES: usize = 4096;
const MAX_RASTER_EDGE: u32 = 2048;

const SVG_CSS_PROPERTIES: &[&str] = &[
    "display",
    "color",
    "fill",
    "fill-rule",
    "fill-opacity",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "opacity",
    "stop-color",
    "stop-opacity",
    "clip-path",
    "clip-rule",
    "color-interpolation",
    "color-interpolation-filters",
    "flood-color",
    "flood-opacity",
    "lighting-color",
    "mask-type",
    "stroke-dasharray",
    "stroke-dashoffset",
    "vector-effect",
    "visibility",
    "marker",
    "marker-start",
    "marker-mid",
    "marker-end",
];

const SVG_ATTR_NAMES: &[&str] = &[
    "id",
    "display",
    "transform",
    "viewBox",
    "preserveAspectRatio",
    "width",
    "height",
    "x",
    "y",
    "rx",
    "ry",
    "cx",
    "cy",
    "r",
    "fx",
    "fy",
    "fr",
    "x1",
    "y1",
    "x2",
    "y2",
    "d",
    "points",
    "color",
    "fill",
    "fill-rule",
    "fill-opacity",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "opacity",
    "offset",
    "stop-color",
    "stop-opacity",
    "mask",
    "mask-type",
    "maskUnits",
    "maskContentUnits",
    "clip-path",
    "clip-rule",
    "clipPathUnits",
    "style",
    "gradientUnits",
    "gradientTransform",
    "spreadMethod",
];

#[derive(Clone)]
pub(super) struct ArenaNode {
    pub(super) name: String,
    pub(super) attrs: Vec<(String, String)>,
    pub(super) children: Vec<usize>,
    /// The DOM element this node copies.
    pub(super) source: Option<NodeSlot>,
}

pub(super) struct SvgArena {
    pub(super) nodes: Vec<ArenaNode>,
    /// Elements left out because of the copy limits, or text that cannot be
    /// outlined.
    omitted: usize,
    /// Characters and text nodes that may still be outlined.
    text_budget: usize,
    /// Rendered `<text>` elements that could not be outlined.
    unoutlined: Vec<NodeSlot>,
}

impl SvgArena {
    pub(super) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            omitted: 0,
            text_budget: MAX_OUTLINED_TEXT,
            unoutlined: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, name: impl Into<String>, attrs: Vec<(String, String)>) -> usize {
        let id = self.nodes.len();
        self.nodes.push(ArenaNode {
            name: name.into(),
            attrs,
            children: Vec::new(),
            source: None,
        });
        id
    }

    /// A `path` standing for the element `source`.
    fn push_shape(&mut self, attrs: Vec<(String, String)>, source: NodeSlot) -> usize {
        let id = self.push("path", attrs);
        self.nodes[id].source = Some(source);
        id
    }

    /// Copies one DOM element without its children.
    fn push_element(&mut self, view: &Viewport<'_>, node: NodeSlot) -> Result<usize, DomError> {
        let id = self.push(
            view.document.element_local_name(node)?,
            view.svg_node_attrs(node)?,
        );
        self.nodes[id].source = Some(node);
        Ok(id)
    }

    /// Whether another element fits; counts it when not.
    fn admits(&mut self) -> bool {
        let fits = self.nodes.len() < MAX_SVG_NODES;
        self.omitted += usize::from(!fits);
        fits
    }

    pub(super) fn collect_draws(
        &mut self,
        root_idx: usize,
        width: f64,
        height: f64,
        current_color: Rgba,
        stats: &mut SvgDrawStats,
    ) -> Vec<SvgDraw> {
        stats.unsupported += std::mem::take(&mut self.omitted);
        // Each level lists `(node, first child, end of children)`, with the
        // children's positions in the level below.
        let mut levels: Vec<Vec<(usize, usize, usize)>> = Vec::new();
        let mut level = vec![(root_idx, 0, 0)];
        while !level.is_empty() {
            let mut next = Vec::new();
            for (node, start, end) in &mut level {
                *start = next.len();
                next.extend(
                    self.nodes[*node]
                        .children
                        .iter()
                        .map(|&child| (child, 0, 0)),
                );
                *end = next.len();
            }
            levels.push(level);
            level = next;
        }

        let borrowed_attrs: Vec<Vec<(&str, &str)>> = self
            .nodes
            .iter()
            .map(|node| {
                node.attrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect()
            })
            .collect();

        let nodes = &self.nodes;
        let mut draws = Vec::new();
        let collect = || {
            build_layer(
                &levels,
                nodes,
                &borrowed_attrs,
                levels.len() - 1,
                &[],
                &mut |root| {
                    draws = collect_svg_node_draws_with_stats(
                        root,
                        width,
                        height,
                        current_color,
                        stats,
                    );
                },
            );
        };
        // The walk recurses through tree levels, and through masks and filters
        // that name one another.
        let references = nodes
            .iter()
            .filter(|node| matches!(node.name.as_str(), "mask" | "filter"))
            .count();
        if !run_nested(levels.len() + references, collect) {
            stats.unsupported += 1;
        }
        draws
    }
}

fn build_layer<'a>(
    levels: &[Vec<(usize, usize, usize)>],
    nodes: &'a [ArenaNode],
    attrs: &'a [Vec<(&'a str, &'a str)>],
    depth: usize,
    below: &[ae_layout::SvgNode<'_>],
    visit: &mut dyn FnMut(&ae_layout::SvgNode<'_>),
) {
    let current: Vec<ae_layout::SvgNode<'_>> = levels[depth]
        .iter()
        .map(|&(node_idx, start, end)| {
            let children = if start < end && end <= below.len() {
                &below[start..end]
            } else {
                &[]
            };
            let node = &nodes[node_idx];
            let copy = ae_layout::SvgNode::new(node.name.as_str(), &attrs[node_idx], children);
            match node.source {
                Some(source) => copy.with_source(source.index() as u64),
                None => copy,
            }
        })
        .collect();
    if depth == 0 {
        if let Some(root) = current.first() {
            visit(root);
        }
    } else {
        build_layer(levels, nodes, attrs, depth - 1, &current, visit);
    }
}

/// Natural dimensions and aspect ratio of a standalone `.svg` image.
///
/// Spec: SVG 2 §8.12 & CSS Images 3 §4.3.1 — an `<svg>` with omitted or
/// percentage `width`/`height` has no natural length on that axis, and derives
/// its natural aspect ratio from `viewBox` (or from both positive definite
/// natural lengths).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgIntrinsicSize {
    /// Definite natural width in CSS pixels (`None` when omitted or percentage).
    pub width: Option<f64>,
    /// Definite natural height in CSS pixels (`None` when omitted or percentage).
    pub height: Option<f64>,
    /// Natural `width / height` aspect ratio from `viewBox` or definite lengths.
    pub aspect_ratio: Option<f64>,
}

/// Extracts the natural dimensions and aspect ratio of a standalone `.svg`
/// image without rasterizing its geometry.
///
/// Spec: SVG 2 §8.12 & CSS Images 3 §4.3.1.
#[must_use]
pub fn svg_intrinsic_size(bytes: &[u8]) -> Option<SvgIntrinsicSize> {
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if !trimmed.starts_with('<') {
        return None;
    }
    let doc = XmlParser::parse_document(text).ok()?;
    let root_id = doc.root_element()?;
    let root_el = doc.element(root_id)?;
    if root_el.name.local != "svg" {
        return None;
    }
    if let Some(ns) = root_el.name.namespace.as_deref()
        && ns != SVG_NAMESPACE_URI
    {
        return None;
    }
    let stylesheets = collect_xml_stylesheets(&doc, root_id);
    let mut arena = SvgArena::new();
    let root_idx = push_xml_subtree(
        &doc,
        root_id,
        root_id,
        &stylesheets,
        &mut arena,
        &ae_style::CustomProperties::new(),
    )?;
    let attr_pairs: Vec<(&str, &str)> = arena.nodes[root_idx]
        .attrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let view_box = attr_pairs
        .iter()
        .find(|(k, _)| *k == "viewBox")
        .and_then(|(_, v)| ViewBox::parse(v));
    let sizing = SvgSizing::from_attributes(&attr_pairs).unwrap_or(SvgSizing::AUTO);
    let natural_len = |length: ae_layout::SvgLength| match length {
        ae_layout::SvgLength::Absolute(px) if px.is_finite() && px > 0.0 => Some(px),
        _ => None,
    };
    let width = natural_len(sizing.width);
    let height = natural_len(sizing.height);
    let aspect_ratio = view_box.and_then(ViewBox::ratio).or_else(|| {
        let (w, h) = (width?, height?);
        (w > 0.0 && h > 0.0).then_some(w / h)
    });
    Some(SvgIntrinsicSize {
        width,
        height,
        aspect_ratio,
    })
}

/// Custom properties `var(--colorN)` for an OpenType `SVG ` glyph's `CPAL`
/// palette entries.
///
/// Spec: OpenType `SVG ` — an SVG glyph document may reference `--color0`,
/// `--color1`, ... which stand for the selected `CPAL` palette colors.
fn palette_variables(palette: &[[u8; 4]]) -> ae_style::CustomProperties {
    palette
        .iter()
        .enumerate()
        .map(|(index, [red, green, blue, alpha])| {
            let value = if *alpha == 255 {
                format!("rgb({red}, {green}, {blue})")
            } else {
                format!(
                    "rgba({red}, {green}, {blue}, {:.6})",
                    f64::from(*alpha) / 255.0
                )
            };
            (
                format!("--color{index}"),
                parse_component_values_str(&value),
            )
        })
        .collect()
}

/// Decodes and converts standalone `.svg` image bytes into target pixel dimensions and [`SvgDraw`]s.
///
/// Spec: SVG 2 §8.6, §8.12 and CSS Images 3 §4.3.1.
#[must_use]
pub fn rasterizable_svg_draws(bytes: &[u8]) -> Option<(u32, u32, Vec<SvgDraw>)> {
    let render =
        rasterizable_svg_image(bytes, None, None, &mut SvgDrawStats::default(), &|_| None)?;
    Some((render.width, render.height, render.draws))
}

/// The rendering plan for one standalone `.svg` image reference.
#[derive(Debug, Clone)]
pub struct SvgImageRender {
    /// Natural raster width in pixels (the crop's width for a spatial fragment).
    pub width: u32,
    /// Natural raster height in pixels.
    pub height: u32,
    /// Vector operations at the uncropped document size.
    pub draws: Vec<SvgDraw>,
    /// Spatial media-fragment crop `[x, y, width, height]` inside the full
    /// raster whose size is [`Self::full_size`].
    pub crop: Option<[u32; 4]>,
    /// The uncropped document raster size.
    pub full_size: (u32, u32),
    /// The document's natural raster size, before any target resizing.
    pub natural: (u32, u32),
}

/// [`rasterizable_svg_draws`] with the reference URL's fragment applied.
///
/// Spec: SVG 2 §8.6 (`svgView(...)` and `<view>` fragments) and Media
/// Fragments URI 1.0 §4.2.1 (`xywh=` spatial fragments). An invalid fragment
/// is ignored and the whole document renders. Images nested in one document
/// pass the same `stats`, so they share its budget.
#[must_use]
pub fn rasterizable_svg_image(
    bytes: &[u8],
    fragment: Option<&str>,
    target: Option<(u32, u32)>,
    stats: &mut SvgDrawStats,
    image_size: ImageSize<'_>,
) -> Option<SvgImageRender> {
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if !trimmed.starts_with('<') {
        return None;
    }
    let doc = XmlParser::parse_document(text).ok()?;
    let root_id = doc.root_element()?;
    let root_el = doc.element(root_id)?;
    if root_el.name.local != "svg" {
        return None;
    }
    if let Some(ns) = root_el.name.namespace.as_deref()
        && ns != SVG_NAMESPACE_URI
    {
        return None;
    }

    let stylesheets = collect_xml_stylesheets(&doc, root_id);
    let mut arena = SvgArena::new();
    let root_idx = push_xml_subtree(
        &doc,
        root_id,
        root_id,
        &stylesheets,
        &mut arena,
        &ae_style::CustomProperties::new(),
    )?;
    for node in arena.nodes.iter_mut().filter(|node| node.name == "image") {
        let size = node
            .attrs
            .iter()
            .find(|(name, _)| name == "href" || name == "xlink:href")
            .and_then(|(_, href)| image_size(href.trim()));
        node.attrs.extend(size.map(natural_size));
    }
    let parsed_fragment = fragment.and_then(parse_svg_fragment);
    if let Some(SvgFragmentView {
        view_box,
        preserve,
        transform,
    }) = resolve_view_fragment(&arena, root_idx, parsed_fragment.as_ref())
    {
        let attrs = &mut arena.nodes[root_idx].attrs;
        if let Some(vb) = view_box {
            attrs.retain(|(k, _)| k != "viewBox");
            attrs.insert(0, ("viewBox".to_owned(), vb));
        }
        if let Some(par) = preserve {
            attrs.retain(|(k, _)| k != "preserveAspectRatio");
            attrs.insert(0, ("preserveAspectRatio".to_owned(), par));
        }
        if let Some(t) = transform {
            attrs.retain(|(k, _)| k != "transform");
            attrs.insert(0, ("transform".to_owned(), t));
        }
    }
    let (natural_w, natural_h) = resolve_xml_svg_size(&arena.nodes[root_idx].attrs)?;
    let crop = match parsed_fragment {
        Some(SvgFragment::Spatial {
            x,
            y,
            w,
            h,
            percent,
        }) => spatial_crop(x, y, w, h, percent, natural_w, natural_h),
        _ => None,
    };
    // Spec: CSS Images 3 §5 — a vector image renders at the size it is used,
    // so a target raster size redraws the geometry instead of scaling pixels.
    // A spatial crop is defined over the natural raster and keeps it.
    let (raster_w, raster_h) = match (crop, target) {
        (None, Some((w, h))) if w > 0 && h > 0 => (w.min(8192), h.min(8192)),
        _ => (natural_w, natural_h),
    };
    let draws = arena.collect_draws(
        root_idx,
        f64::from(raster_w),
        f64::from(raster_h),
        Rgba::BLACK,
        stats,
    );
    let (out_w, out_h) = crop.map_or((raster_w, raster_h), |c| (c[2], c[3]));
    Some(SvgImageRender {
        width: out_w,
        height: out_h,
        draws,
        crop,
        full_size: (raster_w, raster_h),
        natural: crop.map_or((natural_w, natural_h), |c| (c[2], c[3])),
    })
}

/// Natural size of the `.svg` image with its URL fragment applied, for layout.
#[must_use]
pub fn svg_intrinsic_size_for_fragment(
    bytes: &[u8],
    fragment: Option<&str>,
) -> Option<SvgIntrinsicSize> {
    let base = svg_intrinsic_size(bytes)?;
    match fragment.and_then(parse_svg_fragment) {
        Some(SvgFragment::Spatial { .. }) => {
            // The crop of a document with definite dimensions has the crop's
            // pixel size; a dimensionless document stays dimensionless, so a
            // CSS background still stretches it over the painting area.
            if base.width.is_none() && base.height.is_none() {
                return Some(SvgIntrinsicSize {
                    width: None,
                    height: None,
                    aspect_ratio: None,
                });
            }
            let render = rasterizable_svg_image(
                bytes,
                fragment,
                None,
                &mut SvgDrawStats::default(),
                &|_| None,
            )?;
            Some(SvgIntrinsicSize {
                width: Some(f64::from(render.width)),
                height: Some(f64::from(render.height)),
                aspect_ratio: Some(f64::from(render.width) / f64::from(render.height)),
            })
        }
        Some(SvgFragment::View(view)) => {
            let ratio = view
                .view_box
                .as_deref()
                .and_then(ae_layout::ViewBox::parse)
                .and_then(ae_layout::ViewBox::ratio);
            Some(SvgIntrinsicSize {
                aspect_ratio: ratio.or(base.aspect_ratio),
                ..base
            })
        }
        Some(SvgFragment::ViewId(_)) => {
            let render = rasterizable_svg_image(
                bytes,
                fragment,
                None,
                &mut SvgDrawStats::default(),
                &|_| None,
            )?;
            Some(SvgIntrinsicSize {
                aspect_ratio: (render.height > 0)
                    .then(|| f64::from(render.width) / f64::from(render.height))
                    .or(base.aspect_ratio),
                ..base
            })
        }
        None => Some(base),
    }
}

/// One parsed SVG image URL fragment.
#[derive(Debug, Clone)]
enum SvgFragment {
    /// `xywh=` spatial media fragment.
    Spatial {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        percent: bool,
    },
    /// `svgView(...)` parameters.
    View(SvgFragmentView),
    /// A bare `<view>` element id.
    ViewId(String),
}

#[derive(Debug, Clone, Default)]
struct SvgFragmentView {
    view_box: Option<String>,
    preserve: Option<String>,
    transform: Option<String>,
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            #[allow(clippy::cast_possible_truncation)]
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn parse_svg_fragment(raw: &str) -> Option<SvgFragment> {
    let decoded = percent_decode(raw.trim());
    let raw = decoded.trim();
    if raw.is_empty() {
        return None;
    }
    // Media fragments combine with `&`; the last valid spatial value wins.
    if raw.contains('=') && !raw.starts_with("svgView(") {
        let mut spatial = None;
        for param in raw.split('&') {
            if let Some(value) = param.strip_prefix("xywh=") {
                spatial = parse_xywh(value).or(spatial);
            }
        }
        return spatial;
    }
    if let Some(inner) = raw
        .strip_prefix("svgView(")
        .and_then(|s| s.strip_suffix(')'))
    {
        // Spec: SVG 2 linking — spaces are not allowed anywhere in an SVG
        // fragment specification; an invalid one is discarded entirely.
        if inner.chars().any(char::is_whitespace) {
            return None;
        }
        return parse_svg_view(inner).map(SvgFragment::View);
    }
    Some(SvgFragment::ViewId(raw.to_owned()))
}

/// Spec: Media Fragments URI 1.0 §4.2.1.
fn parse_xywh(value: &str) -> Option<SvgFragment> {
    let (percent, rest) = if let Some(rest) = value.strip_prefix("percent:") {
        (true, rest)
    } else if let Some(rest) = value.strip_prefix("pixel:") {
        (false, rest)
    } else {
        (false, value)
    };
    let mut numbers = Vec::new();
    for token in rest.split(',') {
        // Spec: Media Fragments URI 1.0 §4.2.1 — exactly four unsigned
        // integers with no spaces or signs.
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        numbers.push(token.parse::<f64>().ok()?);
    }
    let [x, y, w, h] = numbers.as_slice() else {
        return None;
    };
    (*w > 0.0 && *h > 0.0).then_some(SvgFragment::Spatial {
        x: *x,
        y: *y,
        w: *w,
        h: *h,
        percent,
    })
}

fn parse_svg_view(inner: &str) -> Option<SvgFragmentView> {
    let mut view = SvgFragmentView::default();
    for entry in split_svg_view_entries(inner) {
        let entry = entry.trim();
        if entry.is_empty() {
            return None;
        }
        let (name, args) = entry.split_once('(')?;
        let args = args.strip_suffix(')')?;
        match name {
            "viewBox" => {
                let value = args.replace(',', " ");
                // An unparsable viewBox invalidates the whole specification.
                ae_layout::ViewBox::parse(&value)?;
                view.view_box = Some(value);
            }
            "preserveAspectRatio" => view.preserve = Some(args.to_owned()),
            "transform" => view.transform = Some(args.to_owned()),
            "zoomAndPan" | "viewTarget" => {}
            _ => return None,
        }
    }
    Some(view)
}

/// Splits `svgView` entries on `;` outside parentheses.
fn split_svg_view_entries(inner: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                out.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&inner[start..]);
    out
}

fn resolve_view_fragment(
    arena: &SvgArena,
    root_idx: usize,
    fragment: Option<&SvgFragment>,
) -> Option<SvgFragmentView> {
    match fragment? {
        SvgFragment::View(view) => Some(view.clone()),
        SvgFragment::ViewId(id) => {
            let _ = root_idx;
            let node = arena.nodes.iter().find(|node| {
                node.name == "view" && node.attrs.iter().any(|(k, v)| k == "id" && v == id)
            })?;
            let attr = |name: &str| {
                node.attrs
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            };
            // Spec: SVG 2 linking — a `view` whose viewBox does not parse
            // falls back to the document's own view.
            let view_box = attr("viewBox");
            if let Some(vb) = &view_box
                && ae_layout::ViewBox::parse(vb).is_none()
            {
                return None;
            }
            Some(SvgFragmentView {
                view_box,
                preserve: attr("preserveAspectRatio"),
                transform: None,
            })
        }
        SvgFragment::Spatial { .. } => None,
    }
}

/// Clamped integer crop rectangle inside `width`x`height`, or `None` when the
/// region is invalid so the whole image renders (Media Fragments URI 1.0 §7).
fn spatial_crop(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    percent: bool,
    width: u32,
    height: u32,
) -> Option<[u32; 4]> {
    let (fw, fh) = (f64::from(width), f64::from(height));
    let (mut x, mut y, mut w, mut h) = if percent {
        if x > 100.0 || y > 100.0 || w > 100.0 || h > 100.0 {
            return None;
        }
        (
            x / 100.0 * fw,
            y / 100.0 * fh,
            w / 100.0 * fw,
            h / 100.0 * fh,
        )
    } else {
        (x, y, w, h)
    };
    if x >= fw || y >= fh {
        return None;
    }
    w = w.min(fw - x);
    h = h.min(fh - y);
    x = x.clamp(0.0, fw);
    y = y.clamp(0.0, fh);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rect = [
        x.round() as u32,
        y.round() as u32,
        (w.round() as u32).max(1),
        (h.round() as u32).max(1),
    ];
    (rect[2] > 0 && rect[3] > 0).then_some(rect)
}

/// A rectangle of an OpenType `SVG ` glyph's coordinate system, in font design
/// units with `y` down from the glyph origin, and the pixels it is drawn into.
#[derive(Debug, Clone, Copy)]
pub struct SvgGlyphRegion {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width in font units.
    pub width: f64,
    /// Height in font units.
    pub height: f64,
    /// Width and height of the raster.
    pub pixels: (u32, u32),
}

/// Elements that draw nothing themselves and are drawn through references.
const SVG_RESOURCE_ELEMENTS: &[&str] = &[
    "clipPath",
    "defs",
    "linearGradient",
    "marker",
    "mask",
    "pattern",
    "radialGradient",
    "style",
    "symbol",
];

/// The draws of the element `glyph<glyph_id>` of an OpenType `SVG ` document
/// that fall in `region`, or `None` when the document has no such element.
///
/// Spec: OpenType `SVG ` (glyph identifiers, coordinate systems and glyph
/// metrics): the initial viewport is the em square of `units_per_em` design
/// units with its origin at the glyph origin, a root `viewBox` maps onto it,
/// and only the glyph's own element and what it references are drawn.
#[must_use]
pub fn svg_glyph_draws(
    bytes: &[u8],
    glyph_id: u32,
    units_per_em: u16,
    region: SvgGlyphRegion,
    current_color: Rgba,
    palette: &[[u8; 4]],
) -> Option<Vec<SvgDraw>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = XmlParser::parse_document(text).ok()?;
    let root_id = doc.root_element()?;
    if doc.element(root_id)?.name.local != "svg" {
        return None;
    }
    let stylesheets = collect_xml_stylesheets(&doc, root_id);
    let variables = palette_variables(palette);
    let mut arena = SvgArena::new();
    let root_idx = push_xml_subtree(&doc, root_id, root_id, &stylesheets, &mut arena, &variables)?;
    keep_only_glyph(&mut arena, root_idx, &format!("glyph{glyph_id}"))?;

    // The root becomes a group that maps its `viewBox` onto the em square,
    // inside a viewport that shows `region`.
    let em = f64::from(units_per_em.max(1));
    let root = &mut arena.nodes[root_idx];
    let attr = |name: &str| {
        root.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let to_em = attr("viewBox")
        .and_then(ViewBox::parse)
        .filter(|view| view.width > 0.0 && view.height > 0.0)
        .map(|view| {
            let (mut sx, mut sy) = (em / view.width, em / view.height);
            if attr("preserveAspectRatio").is_none_or(|value| value.trim() != "none") {
                sx = sx.min(sy);
                sy = sx;
            }
            let dx = (em - view.width * sx) / 2.0 - view.min_x * sx;
            let dy = (em - view.height * sy) / 2.0 - view.min_y * sy;
            format!("matrix({sx} 0 0 {sy} {dx} {dy})")
        });
    "g".clone_into(&mut root.name);
    root.attrs.retain(|(key, _)| {
        !matches!(
            key.as_str(),
            "viewBox" | "width" | "height" | "x" | "y" | "preserveAspectRatio" | "transform"
        )
    });
    root.attrs
        .extend(to_em.map(|matrix| ("transform".to_owned(), matrix)));
    let view_box = format!(
        "{} {} {} {}",
        region.x, region.y, region.width, region.height
    );
    let viewport = arena.push(
        "svg",
        vec![
            ("viewBox".to_owned(), view_box),
            ("preserveAspectRatio".to_owned(), "none".to_owned()),
        ],
    );
    arena.nodes[viewport].children = vec![root_idx];
    let (width, height) = region.pixels;
    Some(arena.collect_draws(
        viewport,
        f64::from(width),
        f64::from(height),
        current_color,
        &mut SvgDrawStats::default(),
    ))
}

/// Prunes the tree under `root` to the path down to the element with `id`, that
/// element's subtree, and the resources beside the path.
fn keep_only_glyph(arena: &mut SvgArena, root: usize, id: &str) -> Option<()> {
    let has_id = |node: usize| {
        arena.nodes[node]
            .attrs
            .iter()
            .any(|(key, value)| key == "id" && value == id)
    };
    // Depth-first, keeping the path from the root in `path`.
    let mut path = vec![(root, 0_usize)];
    while let Some(&(node, next)) = path.last() {
        if has_id(node) {
            break;
        }
        match arena.nodes[node].children.get(next) {
            Some(&child) => {
                path.last_mut()?.1 += 1;
                path.push((child, 0));
            }
            None => {
                path.pop();
            }
        }
    }
    if path.is_empty() {
        return None;
    }
    for pair in path.windows(2) {
        let (parent, on_path) = (pair[0].0, pair[1].0);
        let children: Vec<usize> = arena.nodes[parent]
            .children
            .iter()
            .copied()
            .filter(|&child| {
                child == on_path
                    || SVG_RESOURCE_ELEMENTS.contains(&arena.nodes[child].name.as_str())
            })
            .collect();
        arena.nodes[parent].children = children;
    }
    Some(())
}

/// Lightweight [`ae_style::Element`] adapter over an [`XmlDocument`] element so
/// standalone `.svg` `<style>` blocks use the full CSS Selectors 4 matcher.
///
/// Spec: SVG 2 §6.2 & Selectors Level 4.
#[derive(Clone, Copy)]
struct XmlSvgElement<'a> {
    doc: &'a XmlDocument,
    id: usize,
    root_id: usize,
}

impl PartialEq for XmlSvgElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.doc, other.doc)
    }
}

impl StyleElement for XmlSvgElement<'_> {
    fn tag_name(&self) -> String {
        self.doc
            .element(self.id)
            .map(|el| el.name.local.clone())
            .unwrap_or_default()
    }

    fn namespace(&self) -> String {
        self.doc
            .element(self.id)
            .and_then(|el| el.name.namespace.clone())
            .unwrap_or_else(|| SVG_NAMESPACE_URI.to_owned())
    }

    fn id(&self) -> Option<String> {
        self.doc.attribute(self.id, None, "id").map(str::to_owned)
    }

    fn has_class(&self, class: &str) -> bool {
        self.doc
            .attribute(self.id, None, "class")
            .is_some_and(|raw| raw.split_ascii_whitespace().any(|tok| tok == class))
    }

    fn class_attr(&self) -> Option<String> {
        self.doc
            .attribute(self.id, None, "class")
            .map(str::to_owned)
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.doc.attribute(self.id, None, name).map(str::to_owned)
    }

    fn parent_element(&self) -> Option<Self> {
        let mut cursor = self.doc.parent(self.id);
        while let Some(pid) = cursor {
            if self.doc.element(pid).is_some() {
                return Some(Self {
                    doc: self.doc,
                    id: pid,
                    root_id: self.root_id,
                });
            }
            cursor = self.doc.parent(pid);
        }
        None
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let parent = self.doc.parent(self.id)?;
        let siblings = self.doc.children(parent);
        let pos = siblings.iter().position(|&child| child == self.id)?;
        siblings[..pos]
            .iter()
            .rev()
            .copied()
            .find(|&child| self.doc.element(child).is_some())
            .map(|id| Self {
                doc: self.doc,
                id,
                root_id: self.root_id,
            })
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let parent = self.doc.parent(self.id)?;
        let siblings = self.doc.children(parent);
        let pos = siblings.iter().position(|&child| child == self.id)?;
        siblings[pos + 1..]
            .iter()
            .copied()
            .find(|&child| self.doc.element(child).is_some())
            .map(|id| Self {
                doc: self.doc,
                id,
                root_id: self.root_id,
            })
    }

    fn first_child_element(&self) -> Option<Self> {
        self.doc
            .children(self.id)
            .iter()
            .copied()
            .find(|&child| self.doc.element(child).is_some())
            .map(|id| Self {
                doc: self.doc,
                id,
                root_id: self.root_id,
            })
    }

    fn is_empty_element(&self) -> bool {
        self.doc.children(self.id).is_empty()
    }

    fn is_root(&self) -> bool {
        self.id == self.root_id
    }

    fn state(&self) -> ElementState {
        ElementState::default()
    }
}

/// Parses every CSS `<style>` element inside a standalone `.svg` document in
/// tree order (SVG 2 §6.2).
fn collect_xml_stylesheets(doc: &XmlDocument, root_id: usize) -> Vec<Arc<Stylesheet>> {
    let mut sheets = Vec::new();
    for id in doc.descendants(root_id) {
        let Some(el) = doc.element(id) else {
            continue;
        };
        if el.name.local != "style" {
            continue;
        }
        if let Some(ty) = doc.attribute(id, None, "type") {
            let trimmed = ty.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("text/css") {
                continue;
            }
        }
        let css = doc.string_value(id);
        if !css.trim().is_empty() {
            sheets.push(Stylesheet::parse(&css));
        }
    }
    sheets
}

type SvgDeclPairs = Vec<(String, String)>;

/// Collects `<style>` declarations matching `el` split into `(!important, normal)`
/// lists ordered highest-precedence first per CSS Cascade 4 §6.
fn collect_matched_svg_style_decls(
    el: &XmlSvgElement<'_>,
    stylesheets: &[Arc<Stylesheet>],
    variables: &ae_style::CustomProperties,
) -> (SvgDeclPairs, SvgDeclPairs) {
    let mut important = Vec::new();
    let mut normal = Vec::new();
    let empty_ns: HashMap<String, String> = HashMap::new();
    for (sheet_idx, sheet) in stylesheets.iter().enumerate() {
        let ns = if sheet.namespaces.is_empty() {
            &empty_ns
        } else {
            &sheet.namespaces
        };
        let mut ctx = MatchingContext::unscoped(ns);
        ctx.default_namespace = ns.get("").map(String::as_str);
        for rule in &sheet.style_rules {
            if !rule.conditions.is_empty() {
                continue;
            }
            let best_spec = rule
                .selectors
                .selectors
                .iter()
                .filter(|sel| matches_complex(sel, el, &ctx))
                .map(ae_css::ComplexSelector::specificity)
                .max();
            let Some(spec) = best_spec else {
                continue;
            };
            for (decl_idx, decl) in rule.declarations.iter().enumerate() {
                let Ok(value) = ae_style::substitute_var(&decl.value, variables) else {
                    continue;
                };
                if !validate_declaration_value(&decl.name, &value) {
                    continue;
                }
                let entry = (
                    spec,
                    sheet_idx,
                    rule.source_order,
                    decl_idx,
                    decl.name.to_ascii_lowercase(),
                    serialize_component_values(&value),
                );
                if decl.important {
                    important.push(entry);
                } else {
                    normal.push(entry);
                }
            }
        }
    }
    let sort_desc = |list: &mut Vec<(_, usize, u32, usize, String, String)>| {
        list.sort_by_key(|a| std::cmp::Reverse((a.0, a.1, a.2, a.3)));
    };
    sort_desc(&mut important);
    sort_desc(&mut normal);
    (
        important.into_iter().map(|e| (e.4, e.5)).collect(),
        normal.into_iter().map(|e| (e.4, e.5)).collect(),
    )
}

fn push_xml_subtree(
    doc: &XmlDocument,
    node_id: usize,
    root_id: usize,
    stylesheets: &[Arc<Stylesheet>],
    arena: &mut SvgArena,
    variables: &ae_style::CustomProperties,
) -> Option<usize> {
    let root = push_xml_element(doc, node_id, root_id, stylesheets, arena, variables)?;
    // Each entry is a copied element and the children it has left, in order.
    let mut open = vec![(root, doc.children(node_id).iter())];
    while let Some((parent, children)) = open.last_mut() {
        let parent = *parent;
        let Some(&child) = children.next() else {
            open.pop();
            continue;
        };
        if let Some(index) = push_xml_element(doc, child, root_id, stylesheets, arena, variables) {
            arena.nodes[parent].children.push(index);
            open.push((index, doc.children(child).iter()));
        }
    }
    Some(root)
}

/// Copies one XML element without its children.
fn push_xml_element(
    doc: &XmlDocument,
    node_id: usize,
    root_id: usize,
    stylesheets: &[Arc<Stylesheet>],
    arena: &mut SvgArena,
    variables: &ae_style::CustomProperties,
) -> Option<usize> {
    let el = doc.element(node_id)?;
    if !arena.admits() {
        return None;
    }
    let mut attrs = Vec::new();
    // Spec: CSS Cascade 4 §6 & SVG 2 §6.2 — precedence order (first match wins
    // in `ae_layout::SvgNode`): inline `!important` > `<style>` `!important` >
    // inline normal > `<style>` normal > XML presentation attributes.
    let mut inline_important = Vec::new();
    let mut inline_normal = Vec::new();
    if let Some(style_attr) = el
        .attributes
        .iter()
        .find(|attr| attr.name.local == "style" && attr.name.namespace.is_none())
    {
        for decl in parse_declaration_list(&style_attr.value).into_iter().rev() {
            let Ok(value) = ae_style::substitute_var(&decl.value, variables) else {
                continue;
            };
            if !validate_declaration_value(&decl.name, &value) {
                continue;
            }
            let pair = (
                decl.name.to_ascii_lowercase(),
                serialize_component_values(&value),
            );
            if decl.important {
                inline_important.push(pair);
            } else {
                inline_normal.push(pair);
            }
        }
    }
    let (sheet_important, sheet_normal) = if stylesheets.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let xml_el = XmlSvgElement {
            doc,
            id: node_id,
            root_id,
        };
        collect_matched_svg_style_decls(&xml_el, stylesheets, variables)
    };
    let declarations = [
        inline_important,
        sheet_important,
        inline_normal,
        sheet_normal,
    ];
    attrs.extend(declarations.into_iter().flatten().map(|(name, value)| {
        if SVG_TRANSFORM_PROPERTIES.contains(&name.as_str()) {
            (format!("{SVG_CSS_PREFIX}{name}"), value)
        } else {
            (name, value)
        }
    }));
    for attr in &el.attributes {
        let key = if attr.name.local == "href"
            && (attr.name.namespace.as_deref() == Some("http://www.w3.org/1999/xlink")
                || attr.name.prefix.as_deref() == Some("xlink"))
        {
            "xlink:href".to_owned()
        } else {
            attr.name.local.clone()
        };
        let mut value = attr.value.clone();
        let css_attribute =
            attr.name.local == "style" || SVG_CSS_PROPERTIES.contains(&attr.name.local.as_str());
        if css_attribute && value.contains("var(") {
            let tokens = parse_component_values_str(&value);
            if let Ok(substituted) = ae_style::substitute_var(&tokens, variables) {
                value = serialize_component_values(&substituted);
            }
        }
        attrs.push((key, value));
    }
    Some(arena.push(el.name.local.as_str(), attrs))
}

fn resolve_xml_svg_size(attrs: &[(String, String)]) -> Option<(u32, u32)> {
    let attr_pairs: Vec<(&str, &str)> = attrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let view_box = attr_pairs
        .iter()
        .find(|(k, _)| *k == "viewBox")
        .and_then(|(_, v)| ViewBox::parse(v));
    let sizing = SvgSizing::from_attributes(&attr_pairs).unwrap_or(SvgSizing::AUTO);
    let ratio = view_box.and_then(ViewBox::ratio);
    let (mut w, mut h) = if matches!(
        (sizing.width, sizing.height),
        (ae_layout::SvgLength::Auto, ae_layout::SvgLength::Auto)
    ) {
        match view_box {
            Some(vb) if vb.width >= 1.0 && vb.height >= 1.0 => (vb.width, vb.height),
            _ => {
                let used = sizing.used_size(&ConstraintSpace::horizontal(300.0), ratio);
                (used.width, used.height)
            }
        }
    } else {
        let basis_w = view_box.map_or(300.0, |vb| vb.width.max(1.0));
        let basis_h = view_box.map_or(150.0, |vb| vb.height.max(1.0));
        let used = sizing.used_size(
            &ConstraintSpace {
                available_inline: basis_w,
                available_block: Some(basis_h),
                ..ConstraintSpace::horizontal(basis_w)
            },
            ratio,
        );
        (used.width, used.height)
    };
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let max_edge = w.max(h);
    let limit = f64::from(MAX_RASTER_EDGE);
    if max_edge > limit {
        let scale = limit / max_edge;
        w *= scale;
        h *= scale;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let wi = (w.round() as u32).max(1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let hi = (h.round() as u32).max(1);
    Some((wi, hi))
}

pub(super) struct VectorContext {
    arena: SvgArena,
    defs_idx: usize,
    base_len: usize,
    current_color: Rgba,
    /// Copied elements waiting for [`Self::flush`], in paint order.
    pending: Vec<usize>,
}

impl VectorContext {
    pub(super) fn build(view: &Viewport<'_>, root: NodeSlot) -> Result<Self, LayoutTreeError> {
        let mut arena = SvgArena::new();
        let mut root_attrs = view.svg_node_attrs(root)?;
        // The outermost `transform` attribute maps onto the CSS `transform`
        // property of the replaced box (SVG 2, The transform property), so the
        // geometry pass must not apply it a second time inside the viewport.
        root_attrs.retain(|(key, _)| key != "transform" && !key.starts_with(SVG_CSS_PREFIX));
        let root_idx = arena.push("svg", root_attrs);
        arena.nodes[root_idx].source = Some(root);
        let defs_idx = arena.push("defs", Vec::new());

        let mut internal_ids = HashSet::new();
        let mut external_refs = Vec::new();
        let mut def_children = Vec::new();
        collect_local_defs(
            view,
            root,
            &mut arena,
            &mut def_children,
            &mut internal_ids,
            &mut external_refs,
        )?;
        let mut imported = HashSet::new();
        for id in external_refs {
            if !internal_ids.contains(id.as_str())
                && imported.insert(id.clone())
                && let Some(&target) = view.ids.get(&(view.scope, id.as_str()))
                && let Some(idx) = clone_dom_subtree(view, target, &mut arena)?
            {
                def_children.push(idx);
            }
        }
        arena.nodes[defs_idx].children = def_children;
        let base_len = arena.nodes.len();
        let current_color = view
            .styles
            .style(root)
            .and_then(|style| match style.get("color") {
                Some(PropertyValue::Color(color)) => Some(*color),
                _ => None,
            })
            .unwrap_or(Rgba::BLACK);

        Ok(Self {
            arena,
            defs_idx,
            base_len,
            current_color,
            pending: Vec::new(),
        })
    }

    /// Queues `node` alone, inside its ancestors.
    pub(super) fn emit_element(
        &mut self,
        view: &Viewport<'_>,
        root: NodeSlot,
        node: NodeSlot,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), DomError> {
        let leaf_idx = self.arena.push_element(view, node)?;
        self.emit_wrapped(view, root, node, leaf_idx, fills, stats)
    }

    /// Queues `node` with its full subtree, so a group filter, mask, or clip
    /// path composites the group as one paint unit.
    /// The rendered texts the last [`Self::emit_group`] could not outline.
    pub(super) fn take_unoutlined(&mut self) -> Vec<NodeSlot> {
        std::mem::take(&mut self.arena.unoutlined)
    }

    pub(super) fn emit_group(
        &mut self,
        view: &Viewport<'_>,
        root: NodeSlot,
        node: NodeSlot,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), LayoutTreeError> {
        // Definitions copied earlier are not rendered content.
        self.arena.unoutlined.clear();
        let Some(subtree_idx) = clone_dom_subtree(view, node, &mut self.arena)? else {
            return Ok(());
        };
        Ok(self.emit_wrapped(view, root, node, subtree_idx, fills, stats)?)
    }

    fn emit_wrapped(
        &mut self,
        view: &Viewport<'_>,
        root: NodeSlot,
        node: NodeSlot,
        emitted_idx: usize,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), DomError> {
        let mut child_idx = emitted_idx;
        let mut cursor = view.document.parent(node)?;
        while let Some(parent) = cursor.filter(|parent| *parent != root) {
            if !self.arena.admits() {
                return Ok(());
            }
            let parent_idx = self.arena.push_element(view, parent)?;
            self.arena.nodes[parent_idx].children = vec![child_idx];
            child_idx = parent_idx;
            cursor = view.document.parent(parent)?;
        }
        self.pending.push(child_idx);
        if self.arena.nodes.len() - self.base_len >= BATCH_NODES {
            self.flush(view, fills, stats);
        }
        Ok(())
    }

    /// Draws the queued elements. Call it before anything else paints.
    pub(super) fn flush(
        &mut self,
        view: &Viewport<'_>,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) {
        if self.pending.is_empty() {
            stats.unsupported += std::mem::take(&mut self.arena.omitted);
            return;
        }
        let mut children = vec![self.defs_idx];
        children.append(&mut self.pending);
        self.arena.nodes[0].children = children;
        fills.append(&mut self.arena.collect_draws(
            0,
            view.bounds.width,
            view.bounds.height,
            self.current_color,
            stats,
        ));
        self.arena.nodes.truncate(self.base_len);
    }
}

fn collect_local_defs(
    view: &Viewport<'_>,
    root: NodeSlot,
    arena: &mut SvgArena,
    def_children: &mut Vec<usize>,
    internal_ids: &mut HashSet<String>,
    external_refs: &mut Vec<String>,
) -> Result<(), LayoutTreeError> {
    // Tree order: each entry is the next sibling to visit at one level.
    let mut pending = vec![view.document.first_child(root)?];
    while let Some(next) = pending.pop() {
        let Some(slot) = next else { continue };
        pending.push(view.document.next_sibling(slot)?);
        if view.document.node_type(slot)? != 1
            || view.document.element_namespace_uri(slot)? != Some(SVG_NAMESPACE_URI)
        {
            continue;
        }
        let name = view.document.element_local_name(slot)?;
        let id = view
            .document
            .attribute(slot, "id")?
            .filter(|s| !s.is_empty());
        if let Some(id) = id {
            internal_ids.insert(id.to_owned());
        }
        collect_node_id_refs(view, slot, external_refs)?;
        let is_def = id.is_some()
            || matches!(
                name,
                "defs"
                    | "symbol"
                    | "linearGradient"
                    | "radialGradient"
                    | "mask"
                    | "clipPath"
                    | "marker"
                    | "pattern"
                    | "filter"
            );
        if !is_def {
            pending.push(view.document.first_child(slot)?);
        } else if let Some(idx) = clone_dom_subtree(view, slot, arena)? {
            def_children.push(idx);
        }
    }
    Ok(())
}

fn collect_node_id_refs(
    view: &Viewport<'_>,
    node: NodeSlot,
    out: &mut Vec<String>,
) -> Result<(), DomError> {
    if let Some(href) = view.use_href_attr(node)?
        && let Some(id) = href.trim().strip_prefix('#')
        && !id.is_empty()
    {
        out.push(id.to_owned());
    }
    for key in [
        "fill",
        "stroke",
        "mask",
        "clip-path",
        "filter",
        "marker",
        "marker-start",
        "marker-mid",
        "marker-end",
    ] {
        if let Some(raw) = view.value(node, key)?
            && let Some(id) = super::local_fragment(&raw)
        {
            out.push(id);
        }
    }
    Ok(())
}

fn clone_dom_subtree(
    view: &Viewport<'_>,
    node: NodeSlot,
    arena: &mut SvgArena,
) -> Result<Option<usize>, LayoutTreeError> {
    let Some(root) = clone_dom_element(view, node, arena, Context::default())? else {
        return Ok(None);
    };
    // Each entry is a copied element, its next child, and what its children
    // are inside.
    let mut open = Vec::new();
    open.extend(root.walk(view, node)?);
    while let Some((parent, next, context)) = open.pop() {
        let Some(child) = next else { continue };
        open.push((parent, view.document.next_sibling(child)?, context));
        if let Some(copy) = clone_dom_element(view, child, arena, context)? {
            arena.nodes[parent].children.push(copy.index);
            open.extend(copy.walk(view, child)?);
        }
    }
    Ok(Some(root.index))
}

/// The resources a copied element is inside.
#[derive(Clone, Copy, Default)]
struct Context {
    /// Its parent is a `clipPath`.
    clip_child: bool,
    /// The nearest `clipPath` or `mask` around it.
    resource: Option<usize>,
}

/// A copied element and, unless it is a `<text>` copied whole, what its
/// children are inside.
#[derive(Clone, Copy)]
struct Copied {
    index: usize,
    children: Option<Context>,
}

impl Copied {
    /// The traversal entry for the children of `node`.
    fn walk(
        self,
        view: &Viewport<'_>,
        node: NodeSlot,
    ) -> Result<Option<(usize, Option<NodeSlot>, Context)>, DomError> {
        let Some(context) = self.children else {
            return Ok(None);
        };
        Ok(Some((
            self.index,
            view.document.first_child(node)?,
            context,
        )))
    }
}

fn clone_dom_element(
    view: &Viewport<'_>,
    node: NodeSlot,
    arena: &mut SvgArena,
    context: Context,
) -> Result<Option<Copied>, LayoutTreeError> {
    if view.document.node_type(node)? != 1
        || view.document.element_namespace_uri(node)? != Some(SVG_NAMESPACE_URI)
        || !arena.admits()
    {
        return Ok(None);
    }
    let name = view.document.element_local_name(node)?;
    if name == "text" {
        let copy = clone_text(view, node, arena, context.clip_child)?;
        if copy.is_none() {
            match context.resource {
                // A clip or mask missing its text would hide the wrong area,
                // so the walk leaves the whole effect out.
                Some(resource) => arena.nodes[resource]
                    .attrs
                    .push((SVG_UNREPRODUCIBLE.to_owned(), String::new())),
                None => arena.unoutlined.push(node),
            }
        }
        return Ok(copy.map(|index| Copied {
            index,
            children: None,
        }));
    }
    let clip_path = name == "clipPath";
    let index = arena.push_element(view, node)?;
    Ok(Some(Copied {
        index,
        children: Some(Context {
            clip_child: clip_path,
            resource: (clip_path || name == "mask")
                .then_some(index)
                .or(context.resource),
        }),
    }))
}

/// Copies a `<text>` as paths of its glyph outlines, which take paint,
/// transforms, clips, masks, and filters like any shape. A `<clipPath>` reads
/// only direct shapes, so there the whole text is one path.
fn clone_text(
    view: &Viewport<'_>,
    node: NodeSlot,
    arena: &mut SvgArena,
    in_clip_path: bool,
) -> Result<Option<usize>, LayoutTreeError> {
    let Some(mut pieces) = view.text_outlines(node, &mut arena.text_budget, &mut arena.omitted)?
    else {
        return Ok(None);
    };
    if in_clip_path {
        let joined: String = pieces.drain(..).map(|(_, data)| data).collect();
        pieces.push((node, joined));
    }
    if let [(parent, data)] = pieces.as_slice()
        && *parent == node
    {
        let mut attrs = vec![("d".to_owned(), data.clone())];
        attrs.extend(view.svg_node_attrs(node)?);
        return Ok(Some(arena.push_shape(attrs, node)));
    }
    let text = arena.push("g", view.svg_node_attrs(node)?);
    arena.nodes[text].source = Some(node);
    let mut children = Vec::new();
    for (parent, data) in pieces {
        let mut child = arena.push("path", vec![("d".to_owned(), data)]);
        // Each span between the text and its characters keeps its paint.
        let mut span = parent;
        while span != node {
            let mut attrs = view.svg_node_attrs(span)?;
            attrs.retain(|(key, _)| key != "transform" && !key.starts_with(SVG_CSS_PREFIX));
            let group = arena.push("g", attrs);
            arena.nodes[group].children = vec![child];
            child = group;
            let Some(above) = view.document.parent(span)? else {
                break;
            };
            span = above;
        }
        children.push(child);
    }
    arena.nodes[text].children = children;
    Ok(Some(text))
}

impl Viewport<'_> {
    pub(super) fn use_href_attr(&self, node: NodeSlot) -> Result<Option<&str>, DomError> {
        Ok(self
            .document
            .attribute(node, "href")?
            .or(self.document.get_attribute_ns(
                node,
                Some("http://www.w3.org/1999/xlink"),
                "href",
            )?)
            .or(self.document.attribute(node, "xlink:href")?))
    }

    /// The transform properties CSS declares on `node`, which the walk reads
    /// apart from the presentation attributes of the same names.
    fn css_transform_attributes(&self, node: NodeSlot) -> Vec<(String, String)> {
        let Some(style) = self.styles.style(node) else {
            return Vec::new();
        };
        SVG_TRANSFORM_PROPERTIES
            .into_iter()
            .filter(|&name| style.specified.contains(name))
            .filter_map(|name| {
                let value = match style.get(name)? {
                    PropertyValue::Tokens(tokens) => serialize_component_values(
                        &ae_style::substitute_var(tokens, &style.custom_properties).ok()?,
                    ),
                    value => value.serialize(),
                };
                Some((format!("{SVG_CSS_PREFIX}{name}"), value))
            })
            .collect()
    }

    /// The loaded size of the image an `<image>` names, which `auto` sizes
    /// take (SVG 2 §12.3).
    fn natural_size_attribute(&self, node: NodeSlot) -> Result<Option<(String, String)>, DomError> {
        if self.document.element_local_name(node)? != "image" {
            return Ok(None);
        }
        Ok(self
            .use_href_attr(node)?
            .and_then(|href| (self.image_size)(href.trim()))
            .map(natural_size))
    }

    pub(super) fn svg_node_attrs(&self, node: NodeSlot) -> Result<Vec<(String, String)>, DomError> {
        let mut attrs = Vec::new();
        // SMIL overrides outrank the style and attribute values (the SMIL
        // override cascade level, SVG 1.1 §19.2.10 / Web Animations 1 §5.4.4).
        // A SMIL `transform` replaces only the `transform` property: CSS
        // `transform-origin`, `transform-box`, and the individual `translate`/
        // `rotate`/`scale` properties still apply around it.
        let mut smil_transform = false;
        for (name, value) in self.smil.for_node(node) {
            if name == "transform" {
                smil_transform = true;
            }
            attrs.push((name.clone(), value.clone()));
        }
        for (name, value) in self.css_transform_attributes(node) {
            let overridden =
                smil_transform && name.strip_prefix(SVG_CSS_PREFIX) == Some("transform");
            if !overridden {
                attrs.push((name, value));
            }
        }
        attrs.extend(self.natural_size_attribute(node)?);
        let filter = self.used_filter(node)?;
        attrs.push((
            "filter".to_owned(),
            filter.unwrap_or_else(|| "none".to_owned()),
        ));
        if let Some(style) = self.styles.style(node) {
            // Inherited from HTML ancestors too, so the computed value counts.
            if let Some(value) = style.get("image-orientation") {
                attrs.push(("image-orientation".to_owned(), value.serialize()));
            }
            for &prop in SVG_CSS_PROPERTIES {
                if style.specified.contains(prop)
                    && let Some(value) = style.get(prop)
                {
                    attrs.push((prop.to_owned(), value.serialize()));
                }
            }
            // The computed `currentColor` so resources resolve it at their
            // own definition site (CSS Color 4 §7.1).
            attrs.push((
                "color".to_owned(),
                PropertyValue::Color(style.current_color()).serialize(),
            ));
        }
        for &name in SVG_ATTR_NAMES {
            if let Some(value) = self.value(node, name)? {
                attrs.push((name.to_owned(), value));
            }
        }
        // Every remaining raw attribute, so geometry, filter primitive, and
        // resource attributes survive the clone without a hand-kept list. A
        // key already pushed (CSS-cascaded or listed) wins: the borrowed
        // [`ae_layout::SvgNode`] resolves the first match.
        for name in self.document.attribute_names(node)? {
            if attrs.iter().any(|(key, _)| *key == name) {
                continue;
            }
            if let Some(value) = self.document.attribute(node, &name)? {
                attrs.push((name, value.to_owned()));
            }
        }
        if let Some(href) = self.use_href_attr(node)? {
            attrs.push(("href".to_owned(), href.to_owned()));
        }
        Ok(attrs)
    }
}

#[cfg(test)]
mod tests {
    use super::{SvgIntrinsicSize, svg_intrinsic_size};

    #[test]
    fn svg_intrinsic_size_distinguishes_ratio_only_from_fixed_dimensions() {
        // Spec: SVG 2 §8.12 & CSS Images 3 §4.3.1 — `viewBox` without `width`/`height`
        // (or with percentage dimensions) produces a ratio-only natural size.
        let ratio_only =
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 300"><rect width="300" height="300"/></svg>"#;
        assert_eq!(
            svg_intrinsic_size(ratio_only),
            Some(SvgIntrinsicSize {
                width: None,
                height: None,
                aspect_ratio: Some(1.0),
            })
        );

        let percent_sized =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%" viewBox="0 0 300 150"></svg>"#;
        assert_eq!(
            svg_intrinsic_size(percent_sized),
            Some(SvgIntrinsicSize {
                width: None,
                height: None,
                aspect_ratio: Some(2.0),
            })
        );

        let fixed =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12" viewBox="0 0 300 150"></svg>"#;
        assert_eq!(
            svg_intrinsic_size(fixed),
            Some(SvgIntrinsicSize {
                width: Some(24.0),
                height: Some(12.0),
                aspect_ratio: Some(2.0),
            })
        );

        let width_only =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="48" viewBox="0 0 300 150"></svg>"#;
        assert_eq!(
            svg_intrinsic_size(width_only),
            Some(SvgIntrinsicSize {
                width: Some(48.0),
                height: None,
                aspect_ratio: Some(2.0),
            })
        );
    }

    /// Spec: OpenType `SVG ` glyphs — `var(--colorN)` resolves from the
    /// selected `CPAL` palette, with the `var()` fallback when absent.
    #[test]
    fn svg_glyph_palette_variables_resolve_cpal_entries() -> Result<(), Box<dyn std::error::Error>>
    {
        use super::{SvgGlyphRegion, svg_glyph_draws};
        use ae_css::Rgba;
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><g id="glyph34"><rect x="10" y="10" width="20" height="20" fill="var(--color1)"/><rect x="40" y="10" width="20" height="20" fill="var(--color9, #00ff00)"/></g></svg>"#;
        let draws = svg_glyph_draws(
            bytes,
            34,
            100,
            SvgGlyphRegion {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
                pixels: (100, 100),
            },
            Rgba::BLACK,
            &[[255, 0, 0, 255], [0, 0, 255, 255]],
        )
        .ok_or("missing draws")?;
        let colors: Vec<[u8; 4]> = draws
            .iter()
            .filter_map(|draw| match draw {
                ae_layout::SvgDraw::Path(path) => {
                    path.fill.as_ref().map(|(paint, _, _)| match paint {
                        ae_layout::SvgPaint::Solid(color) => color.to_u8_rgba(),
                        ae_layout::SvgPaint::Linear(_) => [0, 0, 0, 0],
                    })
                }
                _ => None,
            })
            .collect();
        assert_eq!(colors, vec![[0, 0, 255, 255], [0, 255, 0, 255]]);
        Ok(())
    }
}
