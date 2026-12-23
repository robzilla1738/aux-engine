//! Vector shape, gradient, `<use>`, and XML `.svg` conversion to `ae_layout::SvgDraw`.
//!
//! Spec: SVG 2 §§5.5, 6.1, 8.5, 9.3, 10, 13.4–13.6 and CSS Images 3 §4.3.1.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parser::serialize_component_values;
use ae_css::{Rgba, Stylesheet, parse_declaration_list};
use ae_dom::DomError;
use ae_layout::{ConstraintSpace, SvgDraw, SvgSizing, ViewBox, collect_svg_node_draws};
use ae_style::computed::PropertyValue;
use ae_style::{Element as StyleElement, ElementState, MatchingContext, matches_complex};
use ae_xml::{XmlDocument, XmlParser};

use super::{SVG_NAMESPACE_URI, Viewport};

const MAX_SVG_DEPTH: usize = 33;
const MAX_SVG_NODES: usize = 65_536;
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
}

pub(super) struct SvgArena {
    pub(super) nodes: Vec<ArenaNode>,
}

impl SvgArena {
    pub(super) fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub(super) fn push(&mut self, name: impl Into<String>, attrs: Vec<(String, String)>) -> usize {
        let id = self.nodes.len();
        self.nodes.push(ArenaNode {
            name: name.into(),
            attrs,
            children: Vec::new(),
        });
        id
    }

    pub(super) fn collect_draws(
        &self,
        root_idx: usize,
        width: f64,
        height: f64,
        current_color: Rgba,
    ) -> Vec<SvgDraw> {
        let mut levels: Vec<Vec<(usize, usize, usize)>> = vec![vec![(root_idx, 0, 0)]];
        let mut total = 1usize;
        for depth in 0..MAX_SVG_DEPTH {
            let mut next = Vec::new();
            for row in 0..levels[depth].len() {
                let node_idx = levels[depth][row].0;
                let start = next.len();
                for &child in &self.nodes[node_idx].children {
                    if total >= MAX_SVG_NODES {
                        break;
                    }
                    total += 1;
                    next.push((child, 0, 0));
                }
                let end = next.len();
                levels[depth][row].1 = start;
                levels[depth][row].2 = end;
            }
            if next.is_empty() {
                break;
            }
            levels.push(next);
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

        let mut draws = Vec::new();
        build_layer(
            &levels,
            &self.nodes,
            &borrowed_attrs,
            levels.len() - 1,
            &[],
            &mut |root| {
                draws = collect_svg_node_draws(root, width, height, current_color);
            },
        );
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
            ae_layout::SvgNode::new(nodes[node_idx].name.as_str(), &attrs[node_idx], children)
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
    let root_idx = push_xml_subtree(&doc, root_id, root_id, &stylesheets, &mut arena, 0)?;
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

/// Decodes and converts standalone `.svg` image bytes into target pixel dimensions and [`SvgDraw`]s.
///
/// Spec: SVG 2 §8.6, §8.12 and CSS Images 3 §4.3.1.
#[must_use]
pub fn rasterizable_svg_draws(bytes: &[u8]) -> Option<(u32, u32, Vec<SvgDraw>)> {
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
    let root_idx = push_xml_subtree(&doc, root_id, root_id, &stylesheets, &mut arena, 0)?;
    let (width, height) = resolve_xml_svg_size(&arena.nodes[root_idx].attrs)?;
    let draws = arena.collect_draws(root_idx, f64::from(width), f64::from(height), Rgba::BLACK);
    Some((width, height, draws))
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
) -> Option<Vec<SvgDraw>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = XmlParser::parse_document(text).ok()?;
    let root_id = doc.root_element()?;
    if doc.element(root_id)?.name.local != "svg" {
        return None;
    }
    let stylesheets = collect_xml_stylesheets(&doc, root_id);
    let mut arena = SvgArena::new();
    let root_idx = push_xml_subtree(&doc, root_id, root_id, &stylesheets, &mut arena, 0)?;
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
    Some(arena.collect_draws(viewport, f64::from(width), f64::from(height), current_color))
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
                let entry = (
                    spec,
                    sheet_idx,
                    rule.source_order,
                    decl_idx,
                    decl.name.to_ascii_lowercase(),
                    serialize_component_values(&decl.value),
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
    depth: usize,
) -> Option<usize> {
    if depth > MAX_SVG_DEPTH || arena.nodes.len() >= MAX_SVG_NODES {
        return None;
    }
    let el = doc.element(node_id)?;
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
            let pair = (
                decl.name.to_ascii_lowercase(),
                serialize_component_values(&decl.value),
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
        collect_matched_svg_style_decls(&xml_el, stylesheets)
    };
    attrs.extend(inline_important);
    attrs.extend(sheet_important);
    attrs.extend(inline_normal);
    attrs.extend(sheet_normal);
    for attr in &el.attributes {
        let key = if attr.name.local == "href"
            && (attr.name.namespace.as_deref() == Some("http://www.w3.org/1999/xlink")
                || attr.name.prefix.as_deref() == Some("xlink"))
        {
            "xlink:href".to_owned()
        } else {
            attr.name.local.clone()
        };
        attrs.push((key, attr.value.clone()));
    }
    let arena_idx = arena.push(el.name.local.as_str(), attrs);
    let mut children = Vec::new();
    for &child in doc.children(node_id) {
        if let Some(child_idx) =
            push_xml_subtree(doc, child, root_id, stylesheets, arena, depth + 1)
        {
            children.push(child_idx);
        }
    }
    arena.nodes[arena_idx].children = children;
    Some(arena_idx)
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
}

impl VectorContext {
    pub(super) fn build(view: &Viewport<'_>, root: NodeSlot) -> Result<Self, DomError> {
        let mut arena = SvgArena::new();
        let root_attrs = view.svg_node_attrs(root)?;
        arena.push("svg", root_attrs);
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
            0,
        )?;
        let mut imported = HashSet::new();
        for id in external_refs {
            if !internal_ids.contains(id.as_str())
                && imported.insert(id.clone())
                && let Some(&target) = view.ids.get(&(view.scope, id.as_str()))
                && let Some(idx) = clone_dom_subtree(view, target, &mut arena, 0)?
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
        })
    }

    pub(super) fn emit_element(
        &mut self,
        view: &Viewport<'_>,
        root: NodeSlot,
        node: NodeSlot,
        fills: &mut Vec<SvgDraw>,
    ) -> Result<(), DomError> {
        self.arena.nodes.truncate(self.base_len);
        let mut ancestors = Vec::new();
        let mut cursor = view.document.parent(node)?;
        while let Some(parent) = cursor {
            if parent == root {
                break;
            }
            ancestors.push(parent);
            cursor = view.document.parent(parent)?;
        }
        ancestors.reverse();

        let leaf_idx = self.arena.push(
            view.document.element_local_name(node)?,
            view.svg_node_attrs(node)?,
        );
        let mut child_idx = leaf_idx;
        for anc in ancestors.into_iter().rev() {
            let anc_idx = self.arena.push(
                view.document.element_local_name(anc)?,
                view.svg_node_attrs(anc)?,
            );
            self.arena.nodes[anc_idx].children = vec![child_idx];
            child_idx = anc_idx;
        }
        self.arena.nodes[0].children = vec![self.defs_idx, child_idx];
        let draws =
            self.arena
                .collect_draws(0, view.bounds.width, view.bounds.height, self.current_color);
        fills.extend(draws);
        Ok(())
    }
}

fn collect_local_defs(
    view: &Viewport<'_>,
    node: NodeSlot,
    arena: &mut SvgArena,
    def_children: &mut Vec<usize>,
    internal_ids: &mut HashSet<String>,
    external_refs: &mut Vec<String>,
    depth: usize,
) -> Result<(), DomError> {
    if depth > MAX_SVG_DEPTH || arena.nodes.len() >= MAX_SVG_NODES {
        return Ok(());
    }
    let mut child = view.document.first_child(node)?;
    while let Some(slot) = child {
        child = view.document.next_sibling(slot)?;
        if view.document.node_type(slot)? != 1
            || view.document.element_namespace_uri(slot)? != Some(SVG_NAMESPACE_URI)
        {
            continue;
        }
        let name = view.document.element_local_name(slot)?;
        if let Some(id) = view
            .document
            .attribute(slot, "id")?
            .filter(|s| !s.is_empty())
        {
            internal_ids.insert(id.to_owned());
        }
        collect_node_id_refs(view, slot, external_refs)?;
        let is_def = matches!(
            name,
            "defs" | "symbol" | "linearGradient" | "radialGradient" | "mask" | "clipPath"
        ) || view
            .document
            .attribute(slot, "id")?
            .is_some_and(|s| !s.is_empty());
        if is_def && let Some(idx) = clone_dom_subtree(view, slot, arena, depth + 1)? {
            def_children.push(idx);
        }
        if !is_def {
            collect_local_defs(
                view,
                slot,
                arena,
                def_children,
                internal_ids,
                external_refs,
                depth + 1,
            )?;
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
    for key in ["fill", "stroke", "mask", "clip-path"] {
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
    depth: usize,
) -> Result<Option<usize>, DomError> {
    if depth > MAX_SVG_DEPTH || arena.nodes.len() >= MAX_SVG_NODES {
        return Ok(None);
    }
    if view.document.node_type(node)? != 1
        || view.document.element_namespace_uri(node)? != Some(SVG_NAMESPACE_URI)
    {
        return Ok(None);
    }
    let name = view.document.element_local_name(node)?;
    let attrs = view.svg_node_attrs(node)?;
    let idx = arena.push(name, attrs);
    let mut children = Vec::new();
    let mut child = view.document.first_child(node)?;
    while let Some(slot) = child {
        child = view.document.next_sibling(slot)?;
        if let Some(child_idx) = clone_dom_subtree(view, slot, arena, depth + 1)? {
            children.push(child_idx);
        }
    }
    arena.nodes[idx].children = children;
    Ok(Some(idx))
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

    pub(super) fn svg_node_attrs(&self, node: NodeSlot) -> Result<Vec<(String, String)>, DomError> {
        let mut attrs = Vec::new();
        if let Some(style) = self.styles.style(node) {
            for &prop in SVG_CSS_PROPERTIES {
                if style.specified.contains(prop)
                    && let Some(value) = style.get(prop)
                {
                    attrs.push((prop.to_owned(), value.serialize()));
                }
            }
        }
        for &name in SVG_ATTR_NAMES {
            if let Some(value) = self.value(node, name)? {
                attrs.push((name.to_owned(), value));
            }
        }
        if let Some(href) = self.use_href_attr(node)? {
            attrs.push(("href".to_owned(), href.to_owned()));
        }
        Ok(attrs)
    }

    pub(super) fn has_vector_stroke(&self, node: NodeSlot) -> Result<bool, DomError> {
        let Some(stroke) = self.value(node, "stroke")? else {
            return Ok(false);
        };
        let stroke = stroke.trim();
        if stroke.is_empty() || stroke.eq_ignore_ascii_case("none") {
            return Ok(false);
        }
        if let Some(width) = self.value(node, "stroke-width")?
            && let Ok(n) = width.trim().trim_end_matches("px").parse::<f64>()
            && n <= 0.0
        {
            return Ok(false);
        }
        Ok(true)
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
}
