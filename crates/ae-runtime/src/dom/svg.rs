//! Inline SVG geometry in an already sized CSS viewport.
//!
//! Spec: SVG 2 §8.2, §10.2, §13.4, CSS Masking 1 §5.1 and CSS Scoping 1
//! §3.5. Local references use the original tree of the referencing element,
//! independent of where the viewport appears after slot distribution.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_css::{ComponentValue, Token, parse_component_values_str};
use ae_dom::{Document, DomError};
use ae_layout::{
    ConstraintSpace, FragmentTree, PhysicalRect, SvgDraw, SvgFill, SvgLength, SvgNode, SvgRect,
    SvgSizing, layout_svg_with_sizing,
};
use ae_render_tree::StyleMap;
use ae_style::computed::PropertyValue;

mod effects;
mod text;
use text::Presentation;
pub use text::text_char_positions;

use super::SVG_NAMESPACE_URI;
use super::layout_tree::LayoutTreeError;

/// Vector graphics and glyphs produced by the SVG layout pass.
#[derive(Debug, Default)]
pub struct SvgContent {
    /// Ordered drawing operations keyed by the viewport element.
    pub fills: HashMap<NodeSlot, Vec<SvgDraw>>,
    /// Unsupported drawing elements, including non-rectangular clip sources.
    pub unsupported: usize,
}

type Scope = Option<NodeSlot>;
type Ids<'a> = HashMap<(Scope, &'a str), NodeSlot>;

/// Resolves each rendered inline SVG against its final CSS viewport.
///
/// Spec: CSS Values 4 §4.5.1 and CSS Scoping 1 §3.5. Resolve the first
/// matching ID in tree order, including forward references and definitions
/// in other SVG elements in that same tree.
///
/// # Errors
/// Reports stale DOM links and lengths unsupported by SVG layout.
pub fn layout_viewports(
    document: &Document,
    styles: &StyleMap,
    tree: &FragmentTree,
    fonts: &ae_text::FontSet,
) -> Result<SvgContent, LayoutTreeError> {
    let mut ids = Ids::new();
    let mut roots = HashMap::new();
    document.visit_shadow_including_elements(|node, scope| {
        if let Some(id) = document.attribute(node, "id")?.filter(|id| !id.is_empty()) {
            ids.entry((scope, id)).or_insert(node);
        }
        if is_svg(document, node, "svg")? {
            roots.insert(node, scope);
        }
        Ok(())
    })?;
    let mut content = SvgContent::default();
    if roots.is_empty() {
        return Ok(content);
    }
    let mut pending = vec![&tree.root];
    while let Some(fragment) = pending.pop() {
        pending.extend(&fragment.children);
        let Some(root) = fragment.node else { continue };
        let Some(&scope) = roots.get(&root) else {
            continue;
        };
        let viewport = Viewport {
            document,
            styles,
            fonts,
            scope,
            ids: &ids,
            root: geometry_attributes(document, root)?,
            bounds: PhysicalRect {
                x: 0.0,
                y: 0.0,
                ..fragment.rect
            },
        };
        let fills = viewport.draw(root, &mut content.unsupported)?;
        content.fills.insert(root, fills);
    }
    Ok(content)
}

fn is_svg(document: &Document, node: NodeSlot, local: &str) -> Result<bool, DomError> {
    Ok(document.element_local_name(node)? == local
        && document.element_namespace_uri(node)? == Some(SVG_NAMESPACE_URI))
}

pub(super) fn geometry_attributes(
    document: &Document,
    node: NodeSlot,
) -> Result<Vec<(&'static str, &str)>, DomError> {
    let mut attrs = Vec::new();
    for key in [
        "viewBox",
        "preserveAspectRatio",
        "x",
        "y",
        "width",
        "height",
        "rx",
        "ry",
    ] {
        if let Some(value) = document.attribute(node, key)? {
            attrs.push((key, value));
        }
    }
    Ok(attrs)
}

struct Viewport<'a> {
    document: &'a Document,
    styles: &'a StyleMap,
    fonts: &'a ae_text::FontSet,
    scope: Scope,
    ids: &'a Ids<'a>,
    root: Vec<(&'a str, &'a str)>,
    bounds: PhysicalRect,
}

impl Viewport<'_> {
    fn draw(
        &self,
        root: NodeSlot,
        unsupported: &mut usize,
    ) -> Result<Vec<SvgDraw>, LayoutTreeError> {
        let mut fills = Vec::new();
        // The outer viewport's CSS transform is handled by the paint tree.
        // A presentation attribute still requires SVG transform support.
        if self.has_transform(root, true)? {
            *unsupported += 1;
            return Ok(fills);
        }
        let mut pending = vec![(
            self.document.first_child(root)?,
            self.presentation(root, Presentation::default(), true)?,
        )];
        // Bound adversarial many-to-many references, not just the DOM's size.
        let mut budget = 1_000_000usize;
        while let Some((Some(node), inherited)) = pending.pop() {
            if let Some(next) = self.document.next_sibling(node)? {
                pending.push((Some(next), inherited));
            }
            if self.document.node_type(node)? != 1
                || self.document.element_namespace_uri(node)? != Some(SVG_NAMESPACE_URI)
                || self.hidden(node)
            {
                continue;
            }
            let contents = self.contents(node)?;
            if !contents && self.has_transform(node, false)? {
                *unsupported += 1;
                continue;
            }
            let name = self.document.element_local_name(node)?;
            let context = self.presentation(node, inherited, contents)?;
            match name {
                "g" | "a" | "svg" if name != "svg" || contents => {
                    if let Some(first) = self.document.first_child(node)? {
                        pending.push((Some(first), context));
                    }
                }
                "text" if !contents => self.draw_text(
                    node,
                    context,
                    [0.0; 2],
                    &mut budget,
                    &mut fills,
                    unsupported,
                )?,
                "use" => self.use_text(node, context, &mut budget, &mut fills, unsupported)?,
                "text" | "rect" if contents => {}
                "rect" => {
                    let Some(shape) = self.rect(node)? else {
                        continue;
                    };
                    let Some(operation) = self.paint(node, shape, context.fill, &mut budget)?
                    else {
                        *unsupported += 1;
                        continue;
                    };
                    let Some(output) = operation.shape else {
                        continue;
                    };
                    let Some(regions) = self.clip(node, output, &mut budget)? else {
                        *unsupported += 1;
                        continue;
                    };
                    if !regions.is_empty() {
                        fills.push(SvgDraw::Fill(Box::new(SvgFill {
                            regions,
                            paint: operation.paint,
                            lighting: operation.lighting,
                        })));
                    }
                }
                "defs" | "clipPath" | "symbol" | "title" | "desc" | "style" | "script"
                | "metadata" | "linearGradient" | "radialGradient" | "filter" | "pattern" => {}
                _ => *unsupported += 1,
            }
        }
        Ok(fills)
    }

    /// Spec: SVG 2 §8.5. A transform changes the coordinate system of the
    /// whole subtree. Never draw unsupported geometry in the parent space.
    fn has_transform(&self, node: NodeSlot, viewport: bool) -> Result<bool, DomError> {
        if let Some(style) = self.styles.style(node)
            && style.specified.contains("transform")
            && let Some(transform) = style.get("transform")
        {
            return Ok(
                !viewport && !matches!(transform, PropertyValue::Keyword(key) if key == "none")
            );
        }
        Ok(self
            .document
            .attribute(node, "transform")?
            .is_some_and(|value| {
                let value = value.trim();
                !value.is_empty() && !value.eq_ignore_ascii_case("none")
            }))
    }

    fn hidden(&self, node: NodeSlot) -> bool {
        self.styles.style(node).is_some_and(|style| matches!(style.get("display"), Some(PropertyValue::Keyword(key)) if key == "none"))
    }

    /// Spec: SVG 2 §8.2, §8.9 and §10.2. Clip geometry uses the referencing
    /// viewport's user coordinate system, including its `viewBox` transform.
    fn rect(&self, node: NodeSlot) -> Result<Option<SvgRect>, LayoutTreeError> {
        let attrs = geometry_attributes(self.document, node)?;
        let children = [SvgNode::new("rect", &attrs, &[])];
        let root = SvgNode::new("svg", &self.root, &children);
        let size = SvgSizing {
            width: SvgLength::Absolute(self.bounds.width),
            height: SvgLength::Absolute(self.bounds.height),
        };
        let layout =
            layout_svg_with_sizing(&root, size, &ConstraintSpace::horizontal(self.bounds.width))?;
        Ok(layout.rects.into_iter().next())
    }

    /// Spec: CSS Masking 1 §5.1. Missing or invalid local targets do not
    /// clip. A valid empty `clipPath` clips everything. Child shapes form a union.
    fn clip(
        &self,
        node: NodeSlot,
        shape: SvgRect,
        budget: &mut usize,
    ) -> Result<Option<Vec<SvgRect>>, LayoutTreeError> {
        if intersect(shape.rect, self.bounds).is_none() {
            return Ok(Some(Vec::new()));
        }
        // Preserve the original corner centers. The CSS viewport clips
        // the finished path at paint time, without resizing the shape.
        let default = || Some(vec![shape]);
        let css = self
            .styles
            .style(node)
            .and_then(|style| style.get("clip-path"))
            .map(PropertyValue::serialize);
        let Some(source) = css
            .as_deref()
            .or(self.document.attribute(node, "clip-path")?)
        else {
            return Ok(default());
        };
        let Some(id) = local_fragment(source) else {
            return Ok(default());
        };
        let Some(&target) = self.ids.get(&(self.scope, id.as_str())) else {
            return Ok(default());
        };
        if !is_svg(self.document, target, "clipPath")? {
            return Ok(default());
        }
        if self
            .document
            .attribute(target, "clipPathUnits")?
            .is_some_and(|units| units != "userSpaceOnUse")
            || self.has_transform(target, false)?
        {
            return Ok(None);
        }
        let mut regions = Vec::new();
        let mut child = self.document.first_child(target)?;
        while let Some(slot) = child {
            let Some(remaining) = budget.checked_sub(1) else {
                return Ok(None);
            };
            *budget = remaining;
            child = self.document.next_sibling(slot)?;
            if self.document.node_type(slot)? != 1 || self.hidden(slot) {
                continue;
            }
            if !is_svg(self.document, slot, "rect")? || self.has_transform(slot, false)? {
                return Ok(None);
            }
            let Some(clip) = self.rect(slot)? else {
                continue;
            };
            if let Some(rect) = intersect(shape.rect, clip.rect) {
                let region = if rect == shape.rect && clip.rx == 0.0 && clip.ry == 0.0 {
                    shape
                } else if rect == clip.rect && shape.rx == 0.0 && shape.ry == 0.0 {
                    clip
                } else if [shape.rx, shape.ry, clip.rx, clip.ry]
                    .iter()
                    .all(|&radius| radius == 0.0)
                {
                    SvgRect {
                        rect,
                        rx: 0.0,
                        ry: 0.0,
                    }
                } else {
                    return Ok(None);
                };
                regions.push(region);
            }
        }
        Ok(Some(regions))
    }
}

fn intersect(a: PhysicalRect, b: PhysicalRect) -> Option<PhysicalRect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = (a.x + a.width).min(b.x + b.width) - x;
    let height = (a.y + a.height).min(b.y + b.height) - y;
    (width > 0.0 && height > 0.0).then_some(PhysicalRect {
        x,
        y,
        width,
        height,
    })
}

fn local_fragment(raw: &str) -> Option<String> {
    let tokens = parse_component_values_str(raw.trim());
    let url = match tokens.as_slice() {
        [ComponentValue::PreservedToken(Token::Url(url))] => url,
        [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("url") => {
            let mut args = value.iter().filter(|token| {
                !matches!(token, ComponentValue::PreservedToken(Token::Whitespace))
            });
            let ComponentValue::PreservedToken(Token::String(url)) = args.next()? else {
                return None;
            };
            if args.next().is_some() {
                return None;
            }
            url
        }
        _ => return None,
    };
    url.strip_prefix('#')
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}
