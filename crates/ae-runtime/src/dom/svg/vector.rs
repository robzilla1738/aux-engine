//! Vector shape, gradient, `<use>`, and XML `.svg` conversion to `ae_layout::SvgDraw`.
//!
//! Spec: SVG 2 §§5.5, 6.1, 8.5, 9.3, 10, 13.4–13.6 and CSS Images 3 §4.3.1.

use std::collections::HashSet;

use ae_base::NodeSlot;
use ae_css::parser::serialize_component_values;
use ae_css::{Rgba, parse_declaration_list};
use ae_dom::DomError;
use ae_layout::{ConstraintSpace, SvgDraw, SvgSizing, ViewBox, collect_svg_node_draws};
use ae_style::computed::PropertyValue;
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

    let mut arena = SvgArena::new();
    let root_idx = push_xml_subtree(&doc, root_id, &mut arena, 0)?;
    let (width, height) = resolve_xml_svg_size(&arena.nodes[root_idx].attrs)?;
    let draws = arena.collect_draws(root_idx, f64::from(width), f64::from(height), Rgba::BLACK);
    Some((width, height, draws))
}

fn push_xml_subtree(
    doc: &XmlDocument,
    node_id: usize,
    arena: &mut SvgArena,
    depth: usize,
) -> Option<usize> {
    if depth > MAX_SVG_DEPTH || arena.nodes.len() >= MAX_SVG_NODES {
        return None;
    }
    let el = doc.element(node_id)?;
    let mut attrs = Vec::new();
    if let Some(style_attr) = el
        .attributes
        .iter()
        .find(|attr| attr.name.local == "style" && attr.name.namespace.is_none())
    {
        for decl in parse_declaration_list(&style_attr.value) {
            attrs.push((
                decl.name.to_ascii_lowercase(),
                serialize_component_values(&decl.value),
            ));
        }
    }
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
        if let Some(child_idx) = push_xml_subtree(doc, child, arena, depth + 1) {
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
        let is_def = matches!(name, "defs" | "symbol" | "linearGradient")
            || view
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
    for key in ["fill", "stroke"] {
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
            if let Some(value) = self.document.attribute(node, name)? {
                attrs.push((name.to_owned(), value.to_owned()));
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
