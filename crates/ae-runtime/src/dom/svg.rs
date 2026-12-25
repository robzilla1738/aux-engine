//! Inline SVG geometry in an already sized CSS viewport.
//!
//! Spec: SVG 2 §8.2, §10.2, §13.4, CSS Masking 1 §5.1 and CSS Scoping 1
//! §3.5. Local references use the original tree of the referencing element,
//! independent of where the viewport appears after slot distribution.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_css::{ComponentValue, Token, parse_component_values_str};
use ae_dom::{Document, DomError};
use ae_layout::{FragmentTree, PhysicalRect, SvgDraw, SvgDrawStats, parse_svg_transform};
use ae_render_tree::StyleMap;
use ae_style::computed::PropertyValue;

mod effects;
pub(crate) mod smil;
mod text;
mod vector;
use text::Presentation;
pub use text::text_char_positions;
use vector::VectorContext;
pub use vector::{
    SvgGlyphRegion, SvgImageRender, SvgIntrinsicSize, rasterizable_svg_draws,
    rasterizable_svg_image, svg_glyph_draws, svg_intrinsic_size, svg_intrinsic_size_for_fragment,
};

use super::SVG_NAMESPACE_URI;
use super::layout_tree::LayoutTreeError;

/// Nodes the text passes of one document may visit, so many references to one
/// subtree stay bounded.
const MAX_VISITED_NODES: usize = 1_000_000;

/// Vector graphics and glyphs produced by the SVG layout pass.
#[derive(Debug, Default)]
pub struct SvgContent {
    /// Ordered drawing operations keyed by the viewport element.
    pub fills: HashMap<NodeSlot, Vec<SvgDraw>>,
    /// SMIL-animated outer `transform` matrices for root `<svg>` elements.
    pub root_transforms: HashMap<NodeSlot, [f64; 6]>,
    /// Unsupported drawing elements, including non-rectangular clip sources.
    pub unsupported: usize,
}

/// The natural pixel sizes of the image an `href` names, when it is loaded: as
/// shown, and in the arrangement the file stores without its orientation.
pub type ImageSize<'a> = &'a dyn Fn(&str) -> Option<[(u32, u32); 2]>;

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
    image_size: ImageSize<'_>,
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
    // Every viewport of the document draws on the same budgets.
    let mut stats = SvgDrawStats::default();
    let mut budget = MAX_VISITED_NODES;
    // SMIL samples the same document clock CSS animations use, so there is
    // one timeline (SMIL Animation 1.0 and Web Animations 1 §4.4). One scan
    // serves every viewport in the document.
    let smil = smil::sample(document, document.smil_time_ms())?;
    for &root in roots.keys() {
        let nested_svg = document.parent(root)?.is_some_and(|parent| {
            document.node_type(parent).is_ok_and(|kind| kind == 1)
                && document.element_namespace_uri(parent).ok().flatten() == Some(SVG_NAMESPACE_URI)
        });
        if nested_svg {
            continue;
        }
        let Some(raw) = smil.value(root, "transform") else {
            continue;
        };
        let trimmed = raw.trim();
        // Presence of a SMIL transform overrides the static CSS transform even
        // when it samples to identity (`translate(0 0)`, `none`, or identity).
        let matrix = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        } else {
            parse_svg_transform(trimmed).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
        };
        content.root_transforms.insert(root, matrix);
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
            smil: &smil,
            root: geometry_attributes(document, root, &smil)?,
            bounds: PhysicalRect {
                x: 0.0,
                y: 0.0,
                ..fragment.rect
            },
            image_size,
        };
        let fills = viewport.draw(root, &mut stats, &mut budget)?;
        content.fills.insert(root, fills);
    }
    content.unsupported = stats.unsupported;
    Ok(content)
}

/// Whether any SMIL animation in `document` is active or begins after
/// `time_ms`, so a live host must keep sampling the timeline. A paused
/// timeline is frozen, so it needs no new frames until it resumes (which bumps
/// [`Document::smil_revision`]).
///
/// # Errors
/// Reports stale DOM links while scanning the animation elements.
pub fn has_pending_smil_work(document: &Document, time_ms: f64) -> Result<bool, LayoutTreeError> {
    if document.smil_paused() {
        return Ok(false);
    }
    let boundaries = smil::boundaries(document)?;
    Ok(smil::has_pending_work(&boundaries, time_ms, time_ms))
}

/// Whether sampling the SMIL timeline at `now_time_ms` can differ from a
/// retained scene sampled at `prev_time_ms` because an animation was active,
/// began, or ended in the interval. A non-advancing clock (including a paused
/// timeline) leaves the retained sample valid; seek/rewind state changes are
/// tracked separately through [`Document::smil_revision`].
///
/// # Errors
/// Reports stale DOM links while scanning the animation elements.
pub fn smil_sample_changed_since(
    document: &Document,
    prev_time_ms: f64,
    now_time_ms: f64,
) -> Result<bool, LayoutTreeError> {
    if now_time_ms <= prev_time_ms {
        return Ok(false);
    }
    let boundaries = smil::boundaries(document)?;
    Ok(boundaries.iter().any(|boundary| {
        boundary.begin_ms <= now_time_ms && boundary.end_ms.is_none_or(|end| end > prev_time_ms)
    }))
}

fn is_svg(document: &Document, node: NodeSlot, local: &str) -> Result<bool, DomError> {
    Ok(document.element_local_name(node)? == local
        && document.element_namespace_uri(node)? == Some(SVG_NAMESPACE_URI))
}

pub(super) fn geometry_attributes<'a>(
    document: &'a Document,
    node: NodeSlot,
    smil: &'a smil::SmilOverrides,
) -> Result<Vec<(&'static str, &'a str)>, DomError> {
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
        if let Some(value) = smil.value(node, key) {
            attrs.push((key, value));
        } else if let Some(value) = document.attribute(node, key)? {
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
    smil: &'a smil::SmilOverrides,
    root: Vec<(&'static str, &'a str)>,
    bounds: PhysicalRect,
    image_size: ImageSize<'a>,
}

enum TransformCheck {
    None,
    ValidSvg,
    Unsupported,
}

impl Viewport<'_> {
    fn draw(
        &self,
        root: NodeSlot,
        stats: &mut SvgDrawStats,
        budget: &mut usize,
    ) -> Result<Vec<SvgDraw>, LayoutTreeError> {
        let mut fills = Vec::new();
        let root_tx = match self.check_transform(root, true)? {
            TransformCheck::None => false,
            TransformCheck::ValidSvg => true,
            TransformCheck::Unsupported => {
                stats.unsupported += 1;
                return Ok(fills);
            }
        };
        let mut vector_ctx: Option<VectorContext> = None;
        let mut pending = vec![(
            self.document.first_child(root)?,
            self.presentation(root, Presentation::default(), true)?,
            root_tx,
        )];
        while let Some((Some(node), inherited, in_transform)) = pending.pop() {
            if let Some(next) = self.document.next_sibling(node)? {
                pending.push((Some(next), inherited, in_transform));
            }
            self.draw_element(
                root,
                node,
                inherited,
                in_transform,
                &mut pending,
                &mut vector_ctx,
                budget,
                &mut fills,
                stats,
            )?;
        }
        if let Some(ctx) = &mut vector_ctx {
            ctx.flush(self, &mut fills, stats);
        }
        Ok(fills)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_element<'a>(
        &self,
        root: NodeSlot,
        node: NodeSlot,
        inherited: Presentation<'a>,
        in_transform: bool,
        pending: &mut Vec<(Option<NodeSlot>, Presentation<'a>, bool)>,
        vector_ctx: &mut Option<VectorContext>,
        budget: &mut usize,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), LayoutTreeError>
    where
        Self: 'a,
    {
        if self.document.node_type(node)? != 1
            || self.document.element_namespace_uri(node)? != Some(SVG_NAMESPACE_URI)
            || self.hidden(node)
        {
            return Ok(());
        }
        let contents = self.contents(node)?;
        let node_tx = if contents {
            TransformCheck::None
        } else {
            self.check_transform(node, false)?
        };
        if matches!(node_tx, TransformCheck::Unsupported) {
            stats.unsupported += 1;
            return Ok(());
        }
        let branch_tx = in_transform || matches!(node_tx, TransformCheck::ValidSvg);
        let name = self.document.element_local_name(node)?;
        let context = self.presentation(node, inherited, contents)?;
        match name {
            // A group that carries a filter, mask, or clip path is one paint
            // unit (Filter Effects 1 §5): emit its whole subtree together so
            // the effect applies to the group, not each leaf.
            "g" | "a" | "svg" if name != "svg" || contents => {
                if !contents && self.isolates(node)? {
                    self.emit_subtree(root, node, vector_ctx, fills, stats)?;
                } else if let Some(first) = self.document.first_child(node)? {
                    pending.push((Some(first), context, branch_tx));
                }
            }
            // Spec: SVG 2 §8.8 — a nested `svg` establishes a new viewport
            // that clips its content by default.
            "svg" => self.emit_subtree(root, node, vector_ctx, fills, stats)?,
            "text" if !contents => {
                if branch_tx || self.text_needs_outlines(node)? {
                    self.emit_subtree(root, node, vector_ctx, fills, stats)?;
                } else {
                    if let Some(ctx) = vector_ctx {
                        ctx.flush(self, fills, stats);
                    }
                    self.draw_text(
                        node,
                        context,
                        [0.0; 2],
                        budget,
                        &mut text::TextSink::Runs(fills),
                        &mut stats.unsupported,
                    )?;
                }
            }
            "use" => {
                self.draw_use(
                    root, node, context, branch_tx, vector_ctx, budget, fills, stats,
                )?;
            }
            // Spec: SVG 2 §5.8 — `switch` renders its first direct child
            // whose conditional processing attributes evaluate to true.
            "switch" => {
                // Nested `switch` chains resolve in a loop; each step goes one
                // level down, so it ends.
                let mut chosen = self.switch_child(node)?;
                while let Some(target) = chosen
                    && self.document.element_local_name(target)? == "switch"
                {
                    chosen = self.switch_child(target)?;
                }
                if let Some(target) = chosen {
                    self.draw_element(
                        root, target, context, branch_tx, pending, vector_ctx, budget, fills, stats,
                    )?;
                }
            }
            "text" | "rect" if contents => {}
            "path" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "rect" | "image" => {
                let ctx = match vector_ctx.as_mut() {
                    Some(ctx) => ctx,
                    None => vector_ctx.insert(VectorContext::build(self, root)?),
                };
                ctx.emit_element(self, root, node, fills, stats)?;
            }
            "defs" | "clipPath" | "symbol" | "title" | "desc" | "style" | "script" | "metadata"
            | "linearGradient" | "radialGradient" | "filter" | "pattern" | "stop" | "mask"
            | "marker" | "view" | "animate" | "set" | "animateTransform" | "animateMotion"
            | "mpath" | "discard" => {}
            _ => stats.unsupported += 1,
        }
        Ok(())
    }

    /// Draws `node` and its subtree through the vector walk. Text that has no
    /// outlines still shows: it is painted as glyph runs, without the effects
    /// and on top, unless a transform would misplace it.
    fn emit_subtree(
        &self,
        root: NodeSlot,
        node: NodeSlot,
        vector_ctx: &mut Option<VectorContext>,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), LayoutTreeError> {
        let ctx = match vector_ctx.as_mut() {
            Some(ctx) => ctx,
            None => vector_ctx.insert(VectorContext::build(self, root)?),
        };
        ctx.emit_group(self, root, node, fills, stats)?;
        for text in ctx.take_unoutlined() {
            if self.has_transform(text, false)? {
                continue;
            }
            ctx.flush(self, fills, stats);
            let mut budget = MAX_VISITED_NODES;
            self.draw_text(
                text,
                self.inherited_presentation(text)?,
                [0.0; 2],
                &mut budget,
                &mut text::TextSink::Runs(fills),
                &mut stats.unsupported,
            )?;
        }
        Ok(())
    }

    /// Spec: SVG 2 §5.8.2–5.8.5 — the first direct child whose conditional
    /// processing attributes all evaluate to true. `requiredExtensions` and
    /// `requiredFeatures` are false unless empty; `systemLanguage` matches an
    /// `en` prefix, the engine's only configured language today.
    fn switch_child(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let mut child = self.document.first_child(node)?;
        while let Some(slot) = child {
            child = self.document.next_sibling(slot)?;
            if self.document.node_type(slot)? != 1
                || self.document.element_namespace_uri(slot)? != Some(SVG_NAMESPACE_URI)
            {
                continue;
            }
            let failed_required =
                ["requiredExtensions", "requiredFeatures"]
                    .into_iter()
                    .any(|name| {
                        self.document
                            .attribute(slot, name)
                            .ok()
                            .flatten()
                            .is_some_and(|raw| !raw.trim().is_empty())
                    });
            if failed_required {
                continue;
            }
            if let Some(langs) = self.document.attribute(slot, "systemLanguage")? {
                let matches = langs
                    .split(',')
                    .map(str::trim)
                    .any(|lang| lang == "en" || lang.starts_with("en-"));
                if !matches {
                    continue;
                }
            }
            return Ok(Some(slot));
        }
        Ok(None)
    }

    /// Whether the element references a filter, mask, or clip path that makes
    /// its subtree one paint unit.
    fn isolates(&self, node: NodeSlot) -> Result<bool, DomError> {
        if self.used_filter(node)?.is_some() || self.measures_box(node)? {
            return Ok(true);
        }
        for key in ["mask", "clip-path"] {
            if self.value(node, key)?.is_some_and(|raw| {
                !raw.trim().is_empty() && !raw.trim().eq_ignore_ascii_case("none")
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_use<'a>(
        &self,
        root: NodeSlot,
        node: NodeSlot,
        context: Presentation<'a>,
        branch_tx: bool,
        vector_ctx: &mut Option<VectorContext>,
        budget: &mut usize,
        fills: &mut Vec<SvgDraw>,
        stats: &mut SvgDrawStats,
    ) -> Result<(), LayoutTreeError>
    where
        Self: 'a,
    {
        let text_target = self
            .use_href_attr(node)?
            .and_then(|href| href.trim().strip_prefix('#'))
            .and_then(|id| self.ids.get(&(self.scope, id)).copied())
            .filter(|&target| is_svg(self.document, target, "text").unwrap_or(false));
        let outlined = match text_target.as_ref() {
            Some(&target) => {
                branch_tx || self.isolates(node)? || self.text_needs_outlines(target)?
            }
            None => false,
        };
        if text_target.is_some() && !outlined {
            if let Some(ctx) = vector_ctx {
                ctx.flush(self, fills, stats);
            }
            self.use_text(node, context, budget, fills, &mut stats.unsupported)?;
        } else if let Some(href) = self.use_href_attr(node)?
            && !href.trim().starts_with('#')
        {
            stats.unsupported += 1;
        } else {
            let ctx = match vector_ctx.as_mut() {
                Some(ctx) => ctx,
                None => vector_ctx.insert(VectorContext::build(self, root)?),
            };
            ctx.emit_element(self, root, node, fills, stats)?;
        }
        Ok(())
    }

    fn check_transform(&self, node: NodeSlot, viewport: bool) -> Result<TransformCheck, DomError> {
        // The walk applies CSS transforms; the text path cannot, so it only
        // needs to know that the branch is transformed.
        if let Some(raw) = self.smil_value(node, "transform") {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                return Ok(TransformCheck::None);
            }
            return Ok(if parse_svg_transform(trimmed).is_some() {
                if viewport {
                    TransformCheck::None
                } else {
                    TransformCheck::ValidSvg
                }
            } else {
                TransformCheck::Unsupported
            });
        }
        if let Some(css) = self.css_transform(node) {
            return Ok(if css && !viewport {
                TransformCheck::ValidSvg
            } else {
                TransformCheck::None
            });
        }
        if let Some(raw) = self.document.attribute(node, "transform")? {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
                return Ok(if parse_svg_transform(trimmed).is_some() {
                    TransformCheck::ValidSvg
                } else {
                    TransformCheck::Unsupported
                });
            }
        }
        Ok(TransformCheck::None)
    }

    /// Whether CSS transforms `node`: `None` when it declares no transform and
    /// the attribute applies.
    fn css_transform(&self, node: NodeSlot) -> Option<bool> {
        let style = self.styles.style(node)?;
        let declared = |name| style.get(name).filter(|_| style.specified.contains(name));
        let individual = ["translate", "rotate", "scale"].into_iter().any(|name| {
            declared(name)
                .is_some_and(|value| !matches!(value, PropertyValue::Keyword(key) if key == "none"))
        });
        let listed = declared("transform")
            .map(|value| !is_identity_css_transform(value, &style.custom_properties));
        if individual { Some(true) } else { listed }
    }

    /// Spec: SVG 2 §8.5. A transform changes the coordinate system of the
    /// whole subtree. Never draw unsupported geometry in the parent space.
    fn has_transform(&self, node: NodeSlot, viewport: bool) -> Result<bool, DomError> {
        if let Some(value) = self.smil_value(node, "transform") {
            let value = value.trim();
            return Ok(!value.is_empty() && !value.eq_ignore_ascii_case("none") && !viewport);
        }
        if let Some(css) = self.css_transform(node) {
            return Ok(css && !viewport);
        }
        Ok(self
            .document
            .attribute(node, "transform")?
            .is_some_and(|value| {
                let value = value.trim();
                !value.is_empty() && !value.eq_ignore_ascii_case("none")
            }))
    }

    /// Whether `transform-box` measures the element, which needs its whole
    /// subtree.
    fn measures_box(&self, node: NodeSlot) -> Result<bool, DomError> {
        let boxed = self.styles.style(node).is_some_and(|style| {
            style.specified.contains("transform-box")
                && !matches!(style.get("transform-box"), Some(PropertyValue::Keyword(key)) if key == "view-box")
        });
        Ok(boxed && self.has_transform(node, false)?)
    }

    fn hidden(&self, node: NodeSlot) -> bool {
        self.styles.style(node).is_some_and(|style| matches!(style.get("display"), Some(PropertyValue::Keyword(key)) if key == "none"))
    }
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

fn is_identity_css_transform(value: &PropertyValue, custom: &ae_style::CustomProperties) -> bool {
    match value {
        PropertyValue::Keyword(key) => key.eq_ignore_ascii_case("none"),
        PropertyValue::Tokens(tokens) => {
            let substituted = ae_style::substitute_var(tokens, custom).ok();
            let slice = substituted.as_deref().unwrap_or(tokens);
            let mut has_fn = false;
            for item in slice {
                match item {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(id))
                        if !has_fn && id.eq_ignore_ascii_case("none") =>
                    {
                        return true;
                    }
                    ComponentValue::Function { name, value } => {
                        has_fn = true;
                        if !is_identity_transform_fn(name, value) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
            has_fn
        }
        _ => false,
    }
}

fn is_identity_transform_fn(name: &str, args_tokens: &[ComponentValue]) -> bool {
    let args = split_comma_args(args_tokens);
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "translate" | "translatex" | "translatey" => {
            !args.is_empty()
                && args.len() <= 2
                && args.iter().all(|a| eval_zero_token(a) == Some(0.0))
        }
        "scale" | "scalex" | "scaley" => {
            !args.is_empty()
                && args.len() <= 2
                && args
                    .iter()
                    .all(|a| eval_zero_token(a).is_some_and(|v| (v - 1.0).abs() <= 1e-9))
        }
        "rotate" | "skew" | "skewx" | "skewy" => {
            !args.is_empty()
                && args.len() <= 2
                && args.iter().all(|a| eval_zero_token(a) == Some(0.0))
        }
        "matrix" if args.len() == 6 => {
            let expected = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            args.iter()
                .zip(expected)
                .all(|(a, exp)| eval_zero_token(a).is_some_and(|v| (v - exp).abs() <= 1e-9))
        }
        _ => false,
    }
}

fn split_comma_args(tokens: &[ComponentValue]) -> Vec<Vec<&ComponentValue>> {
    let mut groups: Vec<Vec<&ComponentValue>> = vec![Vec::new()];
    for t in tokens {
        match t {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Comma) => groups.push(Vec::new()),
            other => {
                if let Some(last) = groups.last_mut() {
                    last.push(other);
                }
            }
        }
    }
    if groups.len() == 1 && groups[0].is_empty() {
        groups.clear();
    }
    groups
}

fn eval_zero_token(tokens: &[&ComponentValue]) -> Option<f64> {
    let [single] = tokens else {
        return eval_calc_expr(tokens);
    };
    match single {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
        ComponentValue::PreservedToken(
            Token::Dimension { value, .. } | Token::Percentage { value, .. },
        ) => (*value == 0.0).then_some(0.0),
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("calc") => {
            let refs: Vec<&ComponentValue> = value
                .iter()
                .filter(|t| !matches!(t, ComponentValue::PreservedToken(Token::Whitespace)))
                .collect();
            eval_calc_expr(&refs)
        }
        _ => None,
    }
}

fn eval_calc_expr(tokens: &[&ComponentValue]) -> Option<f64> {
    if let [single] = tokens {
        return match single {
            ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
            ComponentValue::PreservedToken(
                Token::Dimension { value, .. } | Token::Percentage { value, .. },
            ) => (*value == 0.0).then_some(0.0),
            _ => None,
        };
    }
    if tokens.len() == 3
        && let ComponentValue::PreservedToken(Token::Delim('*')) = tokens[1]
        && (eval_zero_token(&tokens[0..1]) == Some(0.0)
            || eval_zero_token(&tokens[2..3]) == Some(0.0))
    {
        return Some(0.0);
    }
    None
}
