//! The SVG element walk: turns a borrowed node tree into paint-order draws.
//!
//! Spec: SVG 2 §§5, 8, 12, and 13, CSS Masking 1, and Filter Effects 1 §5.
//! The walk keeps its own step stack, so element and reference nesting do not
//! grow the native stack. Referenced content is charged to a budget the whole
//! document shares, and an element inside its own reference renders nothing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::rc::Rc;
use std::sync::Arc;

use ae_css::color::Rgba;
use ae_css::filter::{FilterFunction, ResolvedFilter, parse_filter_value_list};
use ae_css::parse_component_values_str;
use ae_css::values::{LengthPercentage, ValueContext};

use super::transform::{TransformContext, local_transform};
use super::{
    GradientDef, ResolvedPathPaint, SvgFillRule, SvgGroupDraw, SvgImageDraw, SvgLineCap,
    SvgLineJoin, SvgPathDraw, SvgPathOp, SvgStops, SvgStroke, apply_affine, attr_len,
    extract_url_fragment_id, mul_svg_affine, ops_transformed_bounds, parse_dash_array,
    parse_dash_length, parse_linear_grad_def, parse_radial_grad_def, parse_svg_color,
    percent_decode_fragment, rect_to_svg_ops, resolve_paint, shape_ops, svg_prop,
    svg_viewport_affine,
};
use crate::svg::{SvgDraw, SvgNode, SvgPaint, SvgPreserveAspectRatio, ViewBox, ViewportTransform};
use crate::svg_filter::{
    SvgFilterContent, SvgFilterGraph, filter_function_graph, luminance_mask_graph,
    parse_filter_graph,
};
use crate::{ConstraintSpace, PhysicalRect, SvgSizing};

/// The attribute a caller adds to an `<image>` with the referenced image's
/// natural `width height` as shown and then as the file stores it. Markup
/// attribute names cannot hold a space.
pub const SVG_NATURAL_SIZE: &str = "natural size";

/// The attribute a caller adds to a `clipPath` or `mask` whose content it could
/// not copy whole; the effect is then left out.
pub const SVG_UNREPRODUCIBLE: &str = "not reproducible";

// The limits bound work and memory, not nesting: they sit above what Chrome
// finishes rendering.

/// Elements one document may instantiate through `use`, markers, masks, and
/// clip paths. Directly authored elements are not charged. Chrome finishes a
/// quarter million instances in seconds and not a million in ninety.
const MAX_EXPANSIONS: usize = 1 << 20;
/// Path commands of instantiated shapes, which bounds the work of placing them;
/// the geometry itself is shared and the painter bounds what it emits.
const MAX_EXPANDED_COMMANDS: usize = 1 << 25;
/// Open filter, mask, clip, and viewport groups, and masks or `feImage`
/// references inside one another. Both recurse in the painter, which runs deep
/// trees on their own stack; this bounds that stack.
const MAX_OPEN_GROUPS: usize = 8192;
/// `fill-box` transforms measured inside the measurement of another, each a
/// recursion of the walk.
const MAX_OPEN_MEASURES: usize = 64;

/// Counters and the shared budget of one document's draw collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SvgDrawStats {
    /// Elements skipped because a referenced resource or value is not
    /// supported; per anti-approximation policy they are never drawn wrong.
    pub unsupported: usize,
    /// Referenced elements this document may still instantiate. Pass the same
    /// value to every collection of one document.
    pub expansions: usize,
    /// Path commands those instances may still add.
    pub commands: usize,
}

impl Default for SvgDrawStats {
    fn default() -> Self {
        Self {
            unsupported: 0,
            expansions: MAX_EXPANSIONS,
            commands: MAX_EXPANDED_COMMANDS,
        }
    }
}

/// Shared per-document context for one draw-collection walk.
struct WalkCtx<'a> {
    /// First `id` in tree order wins (SVG 2 references resolve in tree order).
    defs: HashMap<&'a str, &'a SvgNode<'a>>,
    /// Inherited `currentColor` at each definition site, keyed like `defs`.
    def_colors: HashMap<&'a str, Rgba>,
    /// Pre-parsed gradient definitions.
    grads: HashMap<&'a str, GradientDef>,
    /// Elements refused rather than approximated.
    unsupported: Cell<usize>,
    /// Remaining [`SvgDrawStats::expansions`].
    expansions: Cell<usize>,
    /// Remaining [`SvgDrawStats::commands`].
    commands: Cell<usize>,
    /// Ancestors of the current element, through references.
    open: RefCell<OpenElements>,
    open_groups: Cell<usize>,
    /// Open groups whose effects measure their content's geometry.
    open_effects: Cell<usize>,
    open_masks: Cell<usize>,
    /// Measured bounding boxes, by node, viewport, and [`Extent`].
    boxes: RefCell<HashMap<BoxKey, Option<[f64; 4]>>>,
    open_measures: Cell<usize>,
    /// Shape geometry by node and viewport, shared by every instance.
    shapes: RefCell<HashMap<ShapeKey, Arc<[SvgPathOp]>>>,
    /// Dash lengths by declaration and viewport.
    dashes: RefCell<HashMap<DashKey, Arc<[f64]>>>,
}

type ShapeKey = (usize, [u64; 2]);
type DashKey = (usize, usize, [u64; 2]);

type BoxKey = (usize, [u64; 2], bool);

impl<'a> WalkCtx<'a> {
    fn refuse(&self) {
        self.unsupported.set(self.unsupported.get() + 1);
    }

    /// Takes one referenced element from the budget.
    fn charge(&self) -> bool {
        let Some(left) = self.expansions.get().checked_sub(1) else {
            self.refuse();
            return false;
        };
        self.expansions.set(left);
        true
    }

    /// Takes the geometry of one instantiated shape from the budget.
    fn charge_commands(&self, commands: usize) -> bool {
        let Some(left) = self.commands.get().checked_sub(commands) else {
            self.refuse();
            return false;
        };
        self.commands.set(left);
        true
    }

    /// Whether `target` is the current element or one of its ancestors, which
    /// makes a reference to it circular (SVG 2 §5.5).
    fn is_open(&self, target: &SvgNode<'a>) -> bool {
        self.open.borrow().contains(target)
    }

    /// The referenced definition, unless the reference is circular.
    fn definition(&self, id: &str, name: &str) -> Option<&'a SvgNode<'a>> {
        let target = *self.defs.get(id)?;
        (target.name == name && !self.is_open(target)).then_some(target)
    }
}

/// The elements on the current path, findable without scanning it.
#[derive(Default)]
struct OpenElements {
    path: Vec<ElementKey>,
    counts: HashMap<ElementKey, u32>,
}

/// One document element, however many copies of it exist.
type ElementKey = (bool, u64);

fn element_key(node: &SvgNode<'_>) -> ElementKey {
    match node.source {
        Some(source) => (true, source),
        None => (false, std::ptr::from_ref(node).addr() as u64),
    }
}

impl OpenElements {
    fn push(&mut self, node: &SvgNode<'_>) {
        let key = element_key(node);
        self.path.push(key);
        *self.counts.entry(key).or_default() += 1;
    }

    fn pop(&mut self) {
        let Some(key) = self.path.pop() else { return };
        if let Some(count) = self.counts.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                self.counts.remove(&key);
            }
        }
    }

    fn contains(&self, node: &SvgNode<'_>) -> bool {
        self.counts.contains_key(&element_key(node))
    }
}

#[derive(Clone)]
struct DrawState {
    fill_raw: Option<Rc<str>>,
    fill_rule: SvgFillRule,
    fill_opacity: f64,
    stroke_raw: Option<Rc<str>>,
    stroke_width: f64,
    stroke_linecap: SvgLineCap,
    stroke_linejoin: SvgLineJoin,
    stroke_miterlimit: f64,
    stroke_opacity: f64,
    opacity: f64,
    current_color: Rgba,
    dash_raw: Option<Rc<str>>,
    /// Where `dash_raw` was declared, so that its lengths are parsed once.
    dash_key: (usize, usize),
    dash_offset_raw: Option<Rc<str>>,
    non_scaling_stroke: bool,
    visible: bool,
    stored_arrangement: bool,
    marker_start_raw: Option<Rc<str>>,
    marker_mid_raw: Option<Rc<str>>,
    marker_end_raw: Option<Rc<str>>,
    font_size: f64,
}

impl DrawState {
    fn root(current_color: Rgba) -> Self {
        Self {
            fill_raw: None,
            fill_rule: SvgFillRule::NonZero,
            fill_opacity: 1.0,
            stroke_raw: None,
            stroke_width: 1.0,
            stroke_linecap: SvgLineCap::Butt,
            stroke_linejoin: SvgLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            current_color,
            dash_raw: None,
            dash_key: (0, 0),
            dash_offset_raw: None,
            non_scaling_stroke: false,
            visible: true,
            stored_arrangement: false,
            marker_start_raw: None,
            marker_mid_raw: None,
            marker_end_raw: None,
            font_size: 16.0,
        }
    }

    fn apply_markers(&mut self, node: &SvgNode<'_>) {
        // Spec: SVG 2 §13.7 — `marker` is a shorthand for all three positions.
        if let Some(v) = svg_prop(node, "marker") {
            self.marker_start_raw = Some(Rc::from(v));
            self.marker_mid_raw = Some(Rc::from(v));
            self.marker_end_raw = Some(Rc::from(v));
        }
        if let Some(v) = svg_prop(node, "marker-start") {
            self.marker_start_raw = Some(Rc::from(v));
        }
        if let Some(v) = svg_prop(node, "marker-mid") {
            self.marker_mid_raw = Some(Rc::from(v));
        }
        if let Some(v) = svg_prop(node, "marker-end") {
            self.marker_end_raw = Some(Rc::from(v));
        }
    }

    fn child(&self, node: &SvgNode<'_>) -> Self {
        let mut next = self.clone();
        if let Some(v) = svg_prop(node, "color")
            && let Some(c) = parse_svg_color(v, next.current_color)
        {
            next.current_color = c;
        }
        if let Some(v) = svg_prop(node, "fill") {
            next.fill_raw = Some(Rc::from(v));
        }
        if let Some(v) = svg_prop(node, "fill-rule") {
            next.fill_rule = if v.trim().eq_ignore_ascii_case("evenodd") {
                SvgFillRule::EvenOdd
            } else {
                SvgFillRule::NonZero
            };
        }
        if let Some(v) = svg_prop(node, "fill-opacity").and_then(|s| s.trim().parse::<f64>().ok()) {
            next.fill_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = svg_prop(node, "stroke") {
            next.stroke_raw = Some(Rc::from(v));
        }
        if let Some(v) = svg_prop(node, "stroke-width")
            .and_then(|s| s.trim().trim_end_matches("px").parse::<f64>().ok())
        {
            next.stroke_width = v.max(0.0);
        }
        if let Some(v) = svg_prop(node, "stroke-linecap") {
            next.stroke_linecap = match v.trim().to_ascii_lowercase().as_str() {
                "round" => SvgLineCap::Round,
                "square" => SvgLineCap::Square,
                _ => SvgLineCap::Butt,
            };
        }
        if let Some(v) = svg_prop(node, "stroke-linejoin") {
            next.stroke_linejoin = match v.trim().to_ascii_lowercase().as_str() {
                "round" => SvgLineJoin::Round,
                "bevel" => SvgLineJoin::Bevel,
                _ => SvgLineJoin::Miter,
            };
        }
        if let Some(v) =
            svg_prop(node, "stroke-miterlimit").and_then(|s| s.trim().parse::<f64>().ok())
        {
            next.stroke_miterlimit = v.max(1.0);
        }
        if let Some(v) = svg_prop(node, "stroke-opacity").and_then(|s| s.trim().parse::<f64>().ok())
        {
            next.stroke_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = svg_prop(node, "opacity").and_then(|s| s.trim().parse::<f64>().ok()) {
            next.opacity *= v.clamp(0.0, 1.0);
        }
        if let Some(v) = svg_prop(node, "stroke-dasharray") {
            next.dash_raw = Some(Rc::from(v));
            next.dash_key = (v.as_ptr().addr(), v.len());
        }
        if let Some(v) = svg_prop(node, "stroke-dashoffset") {
            next.dash_offset_raw = Some(Rc::from(v));
        }
        // Spec: CSS 2.2 §11.2 — `visibility` inherits and a child can turn it
        // back on.
        if let Some(v) = svg_prop(node, "visibility").map(|v| v.trim().to_ascii_lowercase()) {
            match v.as_str() {
                "visible" => next.visible = true,
                "hidden" | "collapse" => next.visible = false,
                _ => {}
            }
        }
        // Spec: CSS Images 3 §5.3 — `image-orientation` inherits.
        match svg_prop(node, "image-orientation").map(str::trim) {
            Some("none") => next.stored_arrangement = true,
            Some("from-image" | "initial") => next.stored_arrangement = false,
            _ => {}
        }
        // Spec: SVG 2 §13.6 — `vector-effect` is not inherited; it resets on
        // every element.
        next.non_scaling_stroke = svg_prop(node, "vector-effect")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("non-scaling-stroke"));
        next.apply_markers(node);
        if let Some(px) = svg_prop(node, "font-size")
            .and_then(|v| LengthPercentage::parse(&parse_component_values_str(v)).ok())
            .and_then(|size| {
                size.resolve(&ValueContext {
                    font_size: self.font_size,
                    percentage_basis: Some(self.font_size),
                    ..ValueContext::default()
                })
            })
            .filter(|px| px.is_finite() && *px >= 0.0)
        {
            next.font_size = px;
        }
        next
    }
}

/// Converts a full standalone `<svg>` node tree (including `<path>`, basic
/// shapes, `<g>`, `<use>`, `<defs>`, gradients, masks, clip paths, filters,
/// `transform`, and `viewBox`) into [`SvgDraw`] commands sized to
/// `(width, height)`.
#[must_use]
pub fn collect_svg_node_draws(
    root: &SvgNode<'_>,
    viewport_w: f64,
    viewport_h: f64,
    current_color: Rgba,
) -> Vec<SvgDraw> {
    collect_svg_node_draws_with_stats(
        root,
        viewport_w,
        viewport_h,
        current_color,
        &mut SvgDrawStats::default(),
    )
}

/// [`collect_svg_node_draws`] that also reports refused elements in `stats`.
#[must_use]
pub fn collect_svg_node_draws_with_stats(
    root: &SvgNode<'_>,
    viewport_w: f64,
    viewport_h: f64,
    current_color: Rgba,
    stats: &mut SvgDrawStats,
) -> Vec<SvgDraw> {
    let view_box = root.attribute("viewBox").and_then(ViewBox::parse);
    // Spec: SVG 2 §8.6 — a `viewBox` width or height of zero disables
    // rendering of the element; a negative value is invalid and is ignored.
    if view_box.is_some_and(|vb| vb.width == 0.0 || vb.height == 0.0) {
        return Vec::new();
    }
    let preserve = root
        .attribute("preserveAspectRatio")
        .and_then(SvgPreserveAspectRatio::parse)
        .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
    let mut width = viewport_w;
    let mut height = viewport_h;
    if !(width > 0.0 && height > 0.0) {
        let sizing = SvgSizing::from_attributes(root.attributes).unwrap_or(SvgSizing {
            width: crate::svg::SvgLength::Auto,
            height: crate::svg::SvgLength::Auto,
        });
        let used = sizing.used_size(
            &ConstraintSpace::horizontal(1280.0),
            view_box.and_then(ViewBox::ratio),
        );
        width = used.width;
        height = used.height;
    }
    let vt = match view_box {
        Some(vb) if vb.width > 0.0 && vb.height > 0.0 => ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, width, height),
            vb,
            preserve,
        ),
        _ => ViewportTransform::IDENTITY,
    };
    let root_box = TransformContext {
        viewport: (width.max(0.0), height.max(0.0)),
        font_size: 16.0,
        bounding_box: &|_| None,
    };
    let Some(root_transform) = local_transform(root, &root_box) else {
        stats.unsupported += 1;
        return Vec::new();
    };
    let base_tx = mul_svg_affine(svg_viewport_affine(vt), root_transform);
    let root_state = DrawState::root(current_color).child(root);
    let coord_viewport = match view_box {
        Some(vb) if vb.width > 0.0 && vb.height > 0.0 => (vb.width, vb.height),
        _ => (width.max(0.0), height.max(0.0)),
    };
    let mut defs = HashMap::new();
    let mut def_colors = HashMap::new();
    index_svg_defs(root, root_state.current_color, &mut defs, &mut def_colors);
    let mut grads = HashMap::new();
    for (&id, &node) in &defs {
        let color = def_colors
            .get(id)
            .copied()
            .unwrap_or(root_state.current_color);
        if node.name == "linearGradient"
            && let Some(grad) =
                parse_linear_grad_def(node, &defs, &def_colors, color, coord_viewport, 0)
        {
            grads.insert(id, GradientDef::Linear(grad));
        } else if node.name == "radialGradient"
            && let Some(grad) =
                parse_radial_grad_def(node, &defs, &def_colors, color, coord_viewport, 0)
        {
            grads.insert(id, GradientDef::Radial(grad));
        }
    }
    let ctx = WalkCtx {
        defs,
        def_colors,
        grads,
        unsupported: Cell::new(0),
        expansions: Cell::new(stats.expansions),
        commands: Cell::new(stats.commands),
        open: RefCell::new(OpenElements::default()),
        open_groups: Cell::new(0),
        open_effects: Cell::new(0),
        open_masks: Cell::new(0),
        boxes: RefCell::new(HashMap::new()),
        open_measures: Cell::new(0),
        shapes: RefCell::new(HashMap::new()),
        dashes: RefCell::new(HashMap::new()),
    };
    ctx.open.borrow_mut().push(root);
    let draws = Walker::collect(
        &ctx,
        root,
        &Site {
            state: Rc::new(root_state),
            tx: base_tx,
            viewport: coord_viewport,
            referenced: false,
            size: None,
        },
    );
    stats.unsupported += ctx.unsupported.get();
    stats.expansions = ctx.expansions.get();
    stats.commands = ctx.commands.get();
    draws
}

/// Indexes every `id` (first in tree order wins, SVG 2 §14.3) together with
/// the inherited `currentColor` at the definition site (CSS Color 4 §7.1).
fn index_svg_defs<'a>(
    root: &'a SvgNode<'a>,
    root_color: Rgba,
    defs: &mut HashMap<&'a str, &'a SvgNode<'a>>,
    def_colors: &mut HashMap<&'a str, Rgba>,
) {
    let mut pending = vec![(root, root_color)];
    while let Some((node, inherited_color)) = pending.pop() {
        let color = svg_prop(node, "color")
            .and_then(|raw| parse_svg_color(raw, inherited_color))
            .unwrap_or(inherited_color);
        if let Some(id) = node.attribute("id")
            && !defs.contains_key(id)
        {
            defs.insert(id, node);
            def_colors.insert(id, color);
        }
        // Reversed, so that elements leave the stack in tree order.
        pending.extend(node.children.iter().rev().map(|child| (child, color)));
    }
}

/// Where an element is placed: what it inherits and its coordinate system.
#[derive(Clone)]
struct Site {
    state: Rc<DrawState>,
    tx: [f64; 6],
    viewport: (f64, f64),
    /// Whether a reference instantiated this element.
    referenced: bool,
    /// `width` and `height` of the `use` that instantiated a viewport element.
    size: Option<[Option<f64>; 2]>,
}

enum Step<'a> {
    Visit(&'a SvgNode<'a>, Site),
    Marker(Box<MarkerInstance<'a>>),
    /// Ends the innermost open element.
    CloseElement,
    /// Ends the innermost open group.
    CloseGroup(Box<GroupEffects<'a>>),
}

/// Effects that composite one element's content as a unit.
struct GroupEffects<'a> {
    filter: Vec<FilterFunction>,
    clip: Option<&'a SvgNode<'a>>,
    mask: Option<&'a SvgNode<'a>>,
    /// The clip of a nested viewport.
    viewport: Option<Arc<[SvgDraw]>>,
    /// The element's own `opacity`, which applies to the composited result.
    opacity: f64,
    site: Site,
}

impl GroupEffects<'_> {
    fn viewport_clip(clip: Arc<[SvgDraw]>, site: Site) -> Self {
        Self {
            filter: Vec::new(),
            clip: None,
            mask: None,
            viewport: Some(clip),
            opacity: 1.0,
            site,
        }
    }

    /// Whether resolving the effects reads the content's bounding box.
    fn measures_content(&self) -> bool {
        !self.filter.is_empty() || self.clip.is_some() || self.mask.is_some()
    }
}

/// How a filter list resolved against the collected draws.
enum FilterResolution {
    /// A reference does not name a `<filter>`: the source stays visible.
    Ignored,
    Graphs(Vec<SvgFilterGraph>),
    /// The filter cannot be evaluated: refuse the element.
    Refused,
    /// The filter region is empty: the element renders nothing.
    Empty,
}

/// Resolves a `<clipPath>` or `<mask>` against the content it applies to;
/// `None` when the content cannot be reproduced.
type ResolveMask<'a> =
    fn(&'a SvgNode<'a>, &[SvgDraw], &Site, &WalkCtx<'a>) -> Option<Arc<[SvgDraw]>>;

struct Walker<'c, 'a> {
    ctx: &'c WalkCtx<'a>,
    steps: Vec<Step<'a>>,
    /// Draws of each open group, innermost last. The first is the result.
    layers: Vec<Vec<SvgDraw>>,
    /// The element whose bounding box this walk measures: it is collected
    /// without its own transform and effects.
    measuring: Option<&'a SvgNode<'a>>,
}

impl<'a> Walker<'_, 'a> {
    /// Collects the children of `parent` in paint order.
    fn collect(ctx: &WalkCtx<'a>, parent: &SvgNode<'a>, site: &Site) -> Vec<SvgDraw> {
        let mut walker = Walker {
            ctx,
            steps: Vec::new(),
            layers: vec![Vec::new()],
            measuring: None,
        };
        walker.push_children(parent, site);
        walker.run()
    }

    fn run(mut self) -> Vec<SvgDraw> {
        while let Some(step) = self.steps.pop() {
            match step {
                Step::Visit(node, site) => self.visit(node, &site),
                Step::Marker(instance) => self.open_marker(*instance),
                Step::CloseElement => {
                    self.ctx.open.borrow_mut().pop();
                }
                Step::CloseGroup(effects) => self.close_group(*effects),
            }
        }
        self.layers.pop().unwrap_or_default()
    }

    fn push_children(&mut self, parent: &SvgNode<'a>, site: &Site) {
        for child in parent.children.iter().rev() {
            self.steps.push(Step::Visit(child, site.clone()));
        }
    }

    fn emit(&mut self, draw: SvgDraw) {
        if let Some(layer) = self.layers.last_mut() {
            layer.push(draw);
        }
    }

    /// Enters `node`; [`Step::CloseElement`] leaves it after the steps pushed
    /// on top of it.
    fn open_element(&mut self, node: &'a SvgNode<'a>) {
        self.ctx.open.borrow_mut().push(node);
        self.steps.push(Step::CloseElement);
    }

    /// Starts collecting into a group that [`Step::CloseGroup`] composites.
    /// `false`, counted, past the nesting the painter can hold; the content is
    /// then drawn without the effects.
    fn open_group(&mut self, effects: GroupEffects<'a>) -> bool {
        if self.ctx.open_groups.get() >= MAX_OPEN_GROUPS {
            self.ctx.refuse();
            return false;
        }
        self.ctx.open_groups.set(self.ctx.open_groups.get() + 1);
        if effects.measures_content() {
            self.ctx.open_effects.set(self.ctx.open_effects.get() + 1);
        }
        self.layers.push(Vec::new());
        self.steps.push(Step::CloseGroup(Box::new(effects)));
        true
    }

    fn close_group(&mut self, effects: GroupEffects<'a>) {
        self.ctx.open_groups.set(self.ctx.open_groups.get() - 1);
        let mut draws = self.layers.pop().unwrap_or_default();
        if effects.measures_content() {
            self.ctx.open_effects.set(self.ctx.open_effects.get() - 1);
        }
        let GroupEffects {
            filter,
            clip,
            mask,
            viewport,
            opacity,
            site,
        } = effects;
        let mut masks: Vec<Arc<[SvgDraw]>> = viewport.into_iter().collect();
        for (node, resolve) in [
            (clip, resolve_svg_clip_path as ResolveMask<'a>),
            (mask, resolve_svg_mask),
        ] {
            let Some(node) = node else { continue };
            match resolve(node, &draws, &site, self.ctx) {
                Some(shapes) if shapes.is_empty() => return,
                Some(shapes) => masks.push(shapes),
                // An effect that cannot be reproduced is left out, so the
                // content stays visible.
                None => self.ctx.refuse(),
            }
        }
        let mut graphs = Vec::new();
        if !filter.is_empty() {
            match resolve_filter(&filter, &draws, &site, self.ctx) {
                FilterResolution::Ignored => {}
                FilterResolution::Graphs(resolved) => graphs = resolved,
                FilterResolution::Refused => self.ctx.refuse(),
                FilterResolution::Empty => return,
            }
        }
        if graphs.is_empty() {
            if draws.is_empty() {
                return;
            }
            if masks.is_empty() && opacity >= 1.0 {
                if let Some(layer) = self.layers.last_mut() {
                    layer.append(&mut draws);
                }
                return;
            }
            // Masks of directly nested groups multiply, so one layer holds them.
            if draws.len() == 1
                && let Some(SvgDraw::Group(inner)) = draws.first_mut()
                && inner.filter.is_empty()
            {
                inner.masks.append(&mut masks);
                inner.opacity *= opacity;
                self.emit(draws.remove(0));
                return;
            }
        }
        self.emit(SvgDraw::Group(Box::new(SvgGroupDraw {
            draws,
            filter: graphs,
            masks,
            opacity,
        })));
    }

    fn visit(&mut self, node: &'a SvgNode<'a>, parent: &Site) {
        if svg_prop(node, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
            || is_never_rendered(node.name)
            || parent.referenced && !self.ctx.charge()
        {
            return;
        }
        let state = Rc::new(parent.state.child(node));
        let measured = self.measuring.is_some_and(|root| std::ptr::eq(root, node));
        let mut tx = parent.tx;
        if !measured {
            let Some(local) = place_element(self.ctx, node, parent, state.font_size) else {
                self.ctx.refuse();
                return;
            };
            tx = mul_svg_affine(tx, local);
        }
        let mut site = Site {
            state,
            tx,
            viewport: parent.viewport,
            referenced: parent.referenced,
            size: None,
        };
        // Spec: SVG 2 §§10 and 12.3 — a graphics element with nothing to draw
        // is not rendered, so its filter does not run either.
        let Some(graphic) = graphic(self.ctx, node, &site) else {
            return;
        };
        self.open_element(node);
        if !measured {
            self.open_effects(node, &mut site, parent.state.opacity);
        }
        match graphic {
            Graphic::Shape(ops) => self.visit_shape(node, ops, &site),
            Graphic::Image(draw) => {
                if site.state.visible || self.ctx.open_effects.get() > 0 {
                    self.emit(SvgDraw::Image(draw));
                }
            }
            Graphic::Other => self.visit_structure(node, parent.size, site),
        }
    }

    /// Visits a container, a reference, or a conditional element.
    fn visit_structure(
        &mut self,
        node: &'a SvgNode<'a>,
        used_dimensions: Option<[Option<f64>; 2]>,
        site: Site,
    ) {
        match node.name {
            "g" | "a" => self.push_children(node, &site),
            "svg" => {
                let [width, height] = used_dimensions.unwrap_or_default();
                let x = attr_len(node, "x", site.viewport.0).unwrap_or(0.0);
                let y = attr_len(node, "y", site.viewport.1).unwrap_or(0.0);
                let width = width.or_else(|| attr_len(node, "width", site.viewport.0));
                let height = height.or_else(|| attr_len(node, "height", site.viewport.1));
                self.open_viewport(node, &site, [x, y], [width, height]);
            }
            "use" => self.visit_use(node, &site),
            // Spec: SVG 2 §5.8 — `switch` renders the first direct child whose
            // conditional processing attributes all evaluate to true.
            "switch" => {
                if let Some(child) = node.children.iter().find(|c| switch_child_passes(c)) {
                    self.steps.push(Step::Visit(child, site));
                }
            }
            _ => {}
        }
    }

    /// Opens the group for `filter`, `mask`, and `clip-path`. A reference
    /// that names nothing is ignored.
    ///
    /// Spec: Filter Effects 1 §5 and CSS Masking 1 §2 — the filter applies
    /// first, then clipping, then masking, then `opacity`, which the content
    /// therefore does not inherit.
    fn open_effects(&mut self, node: &'a SvgNode<'a>, site: &mut Site, outer_opacity: f64) {
        // A value outside the grammar is an invalid declaration: no filter.
        let filter = svg_prop(node, "filter")
            .and_then(|raw| parse_filter_value_list(&parse_component_values_str(raw)))
            .unwrap_or_default();
        let resource = |property, name| {
            svg_prop(node, property)
                .and_then(extract_url_fragment_id)
                .and_then(|id| self.ctx.definition(&id, name))
        };
        let mut effects = GroupEffects {
            filter,
            clip: resource("clip-path", "clipPath"),
            mask: resource("mask", "mask"),
            viewport: None,
            opacity: svg_prop(node, "opacity")
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .map_or(1.0, |opacity| opacity.clamp(0.0, 1.0)),
            site: site.clone(),
        };
        if !effects.measures_content() {
            return;
        }
        let inner = Rc::new(DrawState {
            opacity: outer_opacity,
            ..(*site.state).clone()
        });
        effects.site.state = Rc::clone(&inner);
        if self.open_group(effects) {
            site.state = inner;
        }
    }

    /// Opens the viewport an `svg` or `symbol` establishes and pushes its
    /// children.
    ///
    /// Spec: SVG 2 §§8.2 and 8.8 — `auto` sizes are `100%`, and the viewport
    /// clips unless `overflow` lets content out.
    fn open_viewport(
        &mut self,
        node: &'a SvgNode<'a>,
        site: &Site,
        [x, y]: [f64; 2],
        [width, height]: [Option<f64>; 2],
    ) {
        let width = width.unwrap_or(site.viewport.0);
        let height = height.unwrap_or(site.viewport.1);
        if !(width > 0.0 && height > 0.0) {
            return;
        }
        let positioned = mul_svg_affine(site.tx, [1.0, 0.0, 0.0, 1.0, x, y]);
        if clips_overflow(node) {
            self.open_group(GroupEffects::viewport_clip(
                viewport_clip_mask(positioned, width, height),
                site.clone(),
            ));
        }
        let (tx, viewport) = apply_viewport_box(node, positioned, width, height);
        self.push_children(
            node,
            &Site {
                tx,
                viewport,
                ..site.clone()
            },
        );
    }

    /// Spec: SVG 2 §5.5 — `use` instantiates its target as a child at
    /// `(x, y)`. A reference to the element itself or an ancestor is an error
    /// and renders nothing.
    fn visit_use(&mut self, node: &'a SvgNode<'a>, site: &Site) {
        let Some(id) = node
            .attribute("href")
            .or_else(|| node.attribute("xlink:href"))
            .and_then(|href| href.trim().strip_prefix('#'))
        else {
            return;
        };
        let Some(&target) = self
            .ctx
            .defs
            .get(id)
            .or_else(|| self.ctx.defs.get(percent_decode_fragment(id).as_str()))
        else {
            return;
        };
        if self.ctx.is_open(target) {
            return;
        }
        let x = attr_len(node, "x", site.viewport.0).unwrap_or(0.0);
        let y = attr_len(node, "y", site.viewport.1).unwrap_or(0.0);
        let dimensions = [
            attr_len(node, "width", site.viewport.0),
            attr_len(node, "height", site.viewport.1),
        ];
        let placed = Site {
            tx: mul_svg_affine(site.tx, [1.0, 0.0, 0.0, 1.0, x, y]),
            referenced: true,
            size: Some(dimensions),
            ..site.clone()
        };
        self.instantiate(target, placed);
    }

    /// Draws `target` as a `use` instance at `placed`; a `symbol` opens its
    /// viewport with the instance's size.
    fn instantiate(&mut self, target: &'a SvgNode<'a>, placed: Site) {
        if target.name != "symbol" {
            self.steps.push(Step::Visit(target, placed));
            return;
        }
        if !self.ctx.charge() {
            return;
        }
        self.open_element(target);
        let [width, height] = placed.size.unwrap_or_default();
        let viewport = placed.viewport;
        let symbol = Site {
            state: Rc::new(placed.state.child(target)),
            size: None,
            ..placed
        };
        self.open_viewport(
            target,
            &symbol,
            [0.0, 0.0],
            [
                width.or_else(|| attr_len(target, "width", viewport.0)),
                height.or_else(|| attr_len(target, "height", viewport.1)),
            ],
        );
    }

    /// Draws one basic shape or path and its markers.
    fn visit_shape(&mut self, node: &'a SvgNode<'a>, ops: Arc<[SvgPathOp]>, site: &Site) {
        let state = &site.state;
        let markers =
            if state.visible && matches!(node.name, "path" | "line" | "polyline" | "polygon") {
                self.marker_steps(&ops, site)
            } else {
                Vec::new()
            };
        if site.referenced && !self.ctx.charge_commands(ops.len()) {
            return;
        }
        let draw = svg_shape_draw(node, ops, site, self.ctx);
        // Spec: Filter Effects 1 §8.1 — the bounding box counts geometry that
        // is hidden or has no paint.
        if draw.fill.is_some()
            || draw.radial_fill.is_some()
            || draw.stroke.is_some()
            || self.ctx.open_effects.get() > 0
        {
            self.emit(SvgDraw::Path(Box::new(draw)));
        }
        self.steps.extend(markers.into_iter().rev());
    }

    /// Spec: SVG 2 §13.7 — marker instances in vertex order.
    fn marker_steps(&self, ops: &[SvgPathOp], site: &Site) -> Vec<Step<'a>> {
        let state = &site.state;
        let find = |raw: &Option<Rc<str>>| {
            raw.as_deref()
                .and_then(extract_url_fragment_id)
                .and_then(|id| self.ctx.definition(&id, "marker"))
        };
        let [start, mid, end] = [
            find(&state.marker_start_raw),
            find(&state.marker_mid_raw),
            find(&state.marker_end_raw),
        ];
        if start.is_none() && mid.is_none() && end.is_none() {
            return Vec::new();
        }
        let vertices = marker_vertices(ops);
        let last = vertices.len().saturating_sub(1);
        vertices
            .into_iter()
            .enumerate()
            .filter_map(|(index, vertex)| {
                let marker = if index == 0 {
                    start
                } else if index == last {
                    end
                } else {
                    mid
                }?;
                Some(Step::Marker(Box::new(MarkerInstance {
                    marker,
                    vertex,
                    is_start: index == 0,
                    site: site.clone(),
                })))
            })
            .collect()
    }
}

/// The matrix `node` applies under `parent`, or `None` when it cannot be
/// reproduced.
fn place_element<'a>(
    ctx: &WalkCtx<'a>,
    node: &'a SvgNode<'a>,
    parent: &Site,
    font_size: f64,
) -> Option<[f64; 6]> {
    let bounding_box = |extent| measure(ctx, node, parent, extent);
    local_transform(
        node,
        &TransformContext {
            viewport: parent.viewport,
            font_size,
            bounding_box: &bounding_box,
        },
    )
}

/// The bounding box of `node` in its own coordinate system, for
/// `transform-box`. Boxes are measured once; every element the measurement
/// visits is charged to the document's budget.
fn measure<'a>(
    ctx: &WalkCtx<'a>,
    node: &'a SvgNode<'a>,
    parent: &Site,
    extent: Extent,
) -> Option<[f64; 4]> {
    let key = (
        std::ptr::from_ref(node).addr(),
        [parent.viewport.0.to_bits(), parent.viewport.1.to_bits()],
        extent == Extent::Paint,
    );
    if let Some(&known) = ctx.boxes.borrow().get(&key) {
        return known;
    }
    if ctx.open_measures.get() >= MAX_OPEN_MEASURES {
        return None;
    }
    let refused = ctx.unsupported.get();
    ctx.open_measures.set(ctx.open_measures.get() + 1);
    // Hidden geometry counts, as it does for an effect's bounding box.
    ctx.open_effects.set(ctx.open_effects.get() + 1);
    let site = Site {
        tx: IDENTITY,
        referenced: true,
        ..parent.clone()
    };
    let draws = Walker {
        ctx,
        steps: vec![Step::Visit(node, site)],
        layers: vec![Vec::new()],
        measuring: Some(node),
    }
    .run();
    ctx.open_effects.set(ctx.open_effects.get() - 1);
    ctx.open_measures.set(ctx.open_measures.get() - 1);
    ctx.unsupported.set(refused);
    let measured = bounds(&draws, extent, IDENTITY).ok().flatten();
    ctx.boxes.borrow_mut().insert(key, measured);
    measured
}

/// The dash lengths of `state`, parsed once for each declaration.
fn shared_dashes(ctx: &WalkCtx<'_>, state: &DrawState, viewport: (f64, f64)) -> Arc<[f64]> {
    let Some(raw) = state.dash_raw.as_deref() else {
        return Arc::default();
    };
    let key = (
        state.dash_key.0,
        state.dash_key.1,
        [viewport.0.to_bits(), viewport.1.to_bits()],
    );
    if let Some(shared) = ctx.dashes.borrow().get(&key) {
        return Arc::clone(shared);
    }
    let parsed: Arc<[f64]> = parse_dash_array(raw, viewport).into();
    ctx.dashes.borrow_mut().insert(key, Arc::clone(&parsed));
    parsed
}

/// The geometry of a shape, shared by every instance of the element; `None`
/// when it has nothing to draw.
fn shared_shape(
    ctx: &WalkCtx<'_>,
    node: &SvgNode<'_>,
    viewport: (f64, f64),
) -> Option<Arc<[SvgPathOp]>> {
    let key = (
        std::ptr::from_ref(node).addr(),
        [viewport.0.to_bits(), viewport.1.to_bits()],
    );
    if let Some(shared) = ctx.shapes.borrow().get(&key) {
        return Some(Arc::clone(shared));
    }
    let ops: Arc<[SvgPathOp]> = shape_ops(node, viewport)
        .filter(|ops| !ops.is_empty())?
        .into();
    ctx.shapes.borrow_mut().insert(key, Arc::clone(&ops));
    Some(ops)
}

/// What an element draws itself.
enum Graphic {
    Shape(Arc<[SvgPathOp]>),
    Image(Box<SvgImageDraw>),
    /// A container, a reference, or an element this walk does not draw.
    Other,
}

/// `None` when a shape or image has nothing to draw.
fn graphic(ctx: &WalkCtx<'_>, node: &SvgNode<'_>, site: &Site) -> Option<Graphic> {
    match node.name {
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" => {
            shared_shape(ctx, node, site.viewport).map(Graphic::Shape)
        }
        "image" => svg_image_draw(node, site).map(|draw| Graphic::Image(Box::new(draw))),
        _ => Some(Graphic::Other),
    }
}

/// Whether an element only defines resources or metadata.
fn is_never_rendered(name: &str) -> bool {
    matches!(
        name,
        "defs"
            | "symbol"
            | "clipPath"
            | "mask"
            | "filter"
            | "linearGradient"
            | "radialGradient"
            | "marker"
            | "pattern"
            | "view"
            | "title"
            | "desc"
            | "metadata"
            | "style"
            | "script"
    )
}

/// Spec: SVG 2 §8.8 — viewport elements hide overflow by default.
fn clips_overflow(node: &SvgNode<'_>) -> bool {
    !svg_prop(node, "overflow").is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("visible") || value.eq_ignore_ascii_case("auto")
    })
}

/// Applies `target`'s `viewBox` + `preserveAspectRatio` into a `(width, height)`
/// viewport box, returning `(combined_tx, inner_coord_viewport)`.
///
/// Spec: SVG 2 §5.1, §5.6, and §8.2.
fn apply_viewport_box(
    target: &SvgNode<'_>,
    base_tx: [f64; 6],
    width: f64,
    height: f64,
) -> ([f64; 6], (f64, f64)) {
    if let Some(vb) = target.attribute("viewBox").and_then(ViewBox::parse)
        && vb.width > 0.0
        && vb.height > 0.0
        && width > 0.0
        && height > 0.0
    {
        let preserve = target
            .attribute("preserveAspectRatio")
            .and_then(SvgPreserveAspectRatio::parse)
            .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
        let vt = ViewportTransform::for_viewport(
            PhysicalRect::new(0.0, 0.0, width, height),
            vb,
            preserve,
        );
        return (
            mul_svg_affine(base_tx, svg_viewport_affine(vt)),
            (vb.width, vb.height),
        );
    }
    (base_tx, (width, height))
}

/// A white rectangle mask clipping content to a nested viewport
/// (SVG 2 §8.8: a nested `svg` or `symbol` viewport clips by default).
fn viewport_clip_mask(tx: [f64; 6], w: f64, h: f64) -> Arc<[SvgDraw]> {
    Arc::from(vec![solid_mask_shape(
        rect_to_svg_ops(0.0, 0.0, w, h, 0.0, 0.0),
        SvgFillRule::NonZero,
        tx,
    )])
}

/// One opaque shape of a clip.
fn solid_mask_shape(
    ops: impl Into<Arc<[SvgPathOp]>>,
    rule: SvgFillRule,
    transform: [f64; 6],
) -> SvgDraw {
    SvgDraw::Path(Box::new(SvgPathDraw {
        ops: ops.into(),
        fill: Some((SvgPaint::Solid(Rgba::WHITE), rule, 1.0)),
        radial_fill: None,
        stroke: None,
        transform,
    }))
}

/// Spec: SVG 2 §12.3 — collect an `<image>` placement; the painter resolves
/// the referenced pixels and applies `preserveAspectRatio`.
///
/// A hidden image keeps its geometry and draws with zero opacity.
fn svg_image_draw(node: &SvgNode<'_>, site: &Site) -> Option<SvgImageDraw> {
    let viewport = site.viewport;
    let href = node
        .attribute("href")
        .or_else(|| node.attribute("xlink:href"))
        .map(str::trim)
        .filter(|href| !href.is_empty())?;
    let width = attr_len(node, "width", viewport.0).filter(|w| *w > 0.0);
    let height = attr_len(node, "height", viewport.1).filter(|h| *h > 0.0);
    if node.attribute("width").is_some() && width.is_none()
        || node.attribute("height").is_some() && height.is_none()
    {
        // An explicit zero or negative size disables rendering (SVG 2 §12.3).
        return None;
    }
    let preserve = node
        .attribute("preserveAspectRatio")
        .and_then(SvgPreserveAspectRatio::parse)
        .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
    let stored = site.state.stored_arrangement;
    let (width, height) = used_image_size(node, width, height, stored);
    Some(SvgImageDraw {
        href: href.to_owned(),
        x: attr_len(node, "x", viewport.0).unwrap_or(0.0),
        y: attr_len(node, "y", viewport.1).unwrap_or(0.0),
        width,
        height,
        preserve,
        transform: site.tx,
        opacity: if site.state.visible {
            site.state.opacity
        } else {
            0.0
        },
        stored_arrangement: site.state.stored_arrangement,
    })
}

/// `auto` sizes from the referenced image's natural size and ratio.
///
/// Spec: SVG 2 §12.3 and CSS Images 3 §4.2.
fn used_image_size(
    node: &SvgNode<'_>,
    width: Option<f64>,
    height: Option<f64>,
    stored: bool,
) -> (Option<f64>, Option<f64>) {
    let natural = node.attribute(SVG_NATURAL_SIZE).and_then(|raw| {
        let mut sizes = raw.split(' ').skip(if stored { 2 } else { 0 });
        let width = sizes.next()?.parse::<f64>().ok()?;
        let height = sizes.next()?.parse::<f64>().ok()?;
        (width > 0.0 && height > 0.0).then_some((width, height))
    });
    let Some((natural_width, natural_height)) = natural else {
        return (width, height);
    };
    match (width, height) {
        (Some(width), None) => (Some(width), Some(width * natural_height / natural_width)),
        (None, Some(height)) => (Some(height * natural_width / natural_height), Some(height)),
        (None, None) => (Some(natural_width), Some(natural_height)),
        both => both,
    }
}

/// Spec: SVG 2 §5.8.2–5.8.5. `requiredExtensions` and `requiredFeatures`
/// evaluate to false unless empty; `systemLanguage` matches an `en` prefix,
/// the engine's only configured language today.
fn switch_child_passes(child: &SvgNode<'_>) -> bool {
    if let Some(req) = child.attribute("requiredExtensions")
        && !req.trim().is_empty()
    {
        return false;
    }
    if let Some(req) = child.attribute("requiredFeatures")
        && !req.trim().is_empty()
    {
        return false;
    }
    if let Some(langs) = child.attribute("systemLanguage") {
        return langs
            .split(',')
            .map(str::trim)
            .any(|lang| lang == "en" || lang.starts_with("en-"));
    }
    true
}

/// The draw of one shape; a hidden shape keeps its geometry without paint.
fn svg_shape_draw(
    node: &SvgNode<'_>,
    ops: Arc<[SvgPathOp]>,
    site: &Site,
    ctx: &WalkCtx<'_>,
) -> SvgPathDraw {
    let (state, tx, viewport) = (&site.state, site.tx, site.viewport);
    let color = state.current_color;
    let bbox = ops_transformed_bounds(&ops, tx);
    let fill_opacity = state.fill_opacity * state.opacity;
    let (fill, radial_fill) = match state
        .visible
        .then(|| resolve_paint(state.fill_raw.as_deref(), true, color, &ctx.grads, tx, bbox))
        .flatten()
    {
        Some(ResolvedPathPaint::Standard(p)) => (Some((p, state.fill_rule, fill_opacity)), None),
        Some(ResolvedPathPaint::Radial(r)) => (None, Some((r, state.fill_rule, fill_opacity))),
        None => (None, None),
    };
    let stroke = if state.visible && state.stroke_width > 0.0 {
        resolve_paint(
            state.stroke_raw.as_deref(),
            false,
            color,
            &ctx.grads,
            tx,
            bbox,
        )
        .map(|resolved| {
            let (paint, radial) = match resolved {
                ResolvedPathPaint::Standard(p) => (p, None),
                ResolvedPathPaint::Radial(r) => (SvgPaint::Solid(Rgba::TRANSPARENT), Some(r)),
            };
            let dash_array = shared_dashes(ctx, state, viewport);
            let diag = f64::midpoint(viewport.0 * viewport.0, viewport.1 * viewport.1).sqrt();
            let dash_offset = state
                .dash_offset_raw
                .as_deref()
                .and_then(|raw| parse_dash_length(raw.trim(), diag))
                .unwrap_or(0.0);
            SvgStroke {
                paint,
                radial,
                width: state.stroke_width,
                line_cap: state.stroke_linecap,
                line_join: state.stroke_linejoin,
                miter_limit: state.stroke_miterlimit,
                opacity: state.stroke_opacity * state.opacity,
                dash_array,
                dash_offset,
                non_scaling: state.non_scaling_stroke,
                path_length: node
                    .attribute("pathLength")
                    .and_then(|raw| raw.trim().parse::<f64>().ok())
                    .filter(|value| value.is_finite() && *value > 0.0),
            }
        })
    } else {
        None
    };
    SvgPathDraw {
        ops,
        fill,
        radial_fill,
        stroke,
        transform: tx,
    }
}

/// Resolves a `<filter-value-list>` into graphs that run one after another.
///
/// Spec: Filter Effects 1 §§5 and 8.
fn resolve_filter(
    list: &[FilterFunction],
    draws: &[SvgDraw],
    site: &Site,
    ctx: &WalkCtx<'_>,
) -> FilterResolution {
    let state = &site.state;
    let values = ValueContext {
        font_size: state.font_size,
        ..ValueContext::default()
    };
    let Ok(bbox) = bounds(draws, Extent::Geometry, IDENTITY) else {
        return FilterResolution::Refused;
    };
    let mut painted = bounds(draws, Extent::Paint, IDENTITY).ok().flatten();
    let mut graphs = Vec::with_capacity(list.len());
    for function in list {
        let Some(resolved) = function.resolve(&values, state.current_color) else {
            return FilterResolution::Refused;
        };
        let graph = if let ResolvedFilter::Url(url) = &resolved {
            let Some(id) = url.strip_prefix('#').map(percent_decode_fragment) else {
                return FilterResolution::Refused;
            };
            let Some(&node) = ctx
                .defs
                .get(id.as_str())
                .filter(|node| node.name == "filter")
            else {
                return FilterResolution::Ignored;
            };
            let color = ctx
                .def_colors
                .get(id.as_str())
                .copied()
                .unwrap_or(state.current_color);
            let bbox = bbox.unwrap_or([0.0; 4]);
            let image = |primitive: &SvgNode<'_>, area| filter_image(ctx, primitive, area, site);
            let Some(graph) = parse_filter_graph(node, bbox, site.tx, site.viewport, color, &image)
            else {
                return FilterResolution::Refused;
            };
            graph
        } else {
            let Some(source) = painted else {
                return FilterResolution::Empty;
            };
            filter_function_graph(&resolved, source, site.tx)
        };
        if !(graph.region[2] > 0.0 && graph.region[3] > 0.0) {
            return FilterResolution::Empty;
        }
        painted = Some(graph.region);
        graphs.push(graph);
    }
    FilterResolution::Graphs(graphs)
}

/// What an `feImage` draws into `area`: an element reference as a `use` of it
/// at the area's origin, an image reference fitted into the area.
///
/// Spec: Filter Effects 1 §9 (`feImage`) and SVG 2 §12.3.
fn filter_image(
    ctx: &WalkCtx<'_>,
    primitive: &SvgNode<'_>,
    area: [f64; 4],
    site: &Site,
) -> Option<SvgFilterContent> {
    let content = |draws: Vec<SvgDraw>| Some(SvgFilterContent(Arc::from(draws)));
    let href = primitive
        .attribute("href")
        .or_else(|| primitive.attribute("xlink:href"))
        .map_or("", str::trim);
    if href.is_empty() {
        return content(Vec::new());
    }
    let [left, top, width, height] = area;
    let Some(id) = href.strip_prefix('#') else {
        return content(vec![SvgDraw::Image(Box::new(SvgImageDraw {
            href: href.to_owned(),
            x: left,
            y: top,
            width: Some(width),
            height: Some(height),
            preserve: primitive
                .attribute("preserveAspectRatio")
                .and_then(SvgPreserveAspectRatio::parse)
                .unwrap_or(SvgPreserveAspectRatio::DEFAULT),
            transform: IDENTITY,
            opacity: 1.0,
            stored_arrangement: site.state.stored_arrangement,
        }))]);
    };
    // A missing or circular reference draws nothing.
    let Some(&target) = ctx
        .defs
        .get(percent_decode_fragment(id).as_str())
        .filter(|&&target| !ctx.is_open(target))
    else {
        return content(Vec::new());
    };
    if ctx.open_masks.get() >= MAX_OPEN_GROUPS {
        return None;
    }
    let mut tx = site.tx;
    tx[4] = left;
    tx[5] = top;
    let placed = Site {
        state: Rc::new(DrawState::root(site.state.current_color)),
        tx,
        referenced: true,
        size: None,
        ..site.clone()
    };
    let refused = ctx.unsupported.get();
    ctx.open_masks.set(ctx.open_masks.get() + 1);
    let mut walker = Walker {
        ctx,
        steps: Vec::new(),
        layers: vec![Vec::new()],
        measuring: None,
    };
    walker.instantiate(target, placed);
    let draws = walker.run();
    ctx.open_masks.set(ctx.open_masks.get() - 1);
    if ctx.unsupported.get() > refused {
        return None;
    }
    content(draws)
}

/// Which box [`bounds`] measures.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Extent {
    /// The object bounding box: fill geometry only.
    Geometry,
    /// Everything that can be painted, strokes and filter output included.
    Paint,
}

/// An image without a size, whose extent only the painter knows.
struct UnknownExtent;

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// Bounding box `[x, y, width, height]` of `draws` after `space`, which maps
/// device coordinates.
fn bounds(
    draws: &[SvgDraw],
    extent: Extent,
    space: [f64; 6],
) -> Result<Option<[f64; 4]>, UnknownExtent> {
    let mut corners: Option<[f64; 4]> = None;
    let mut include = |[x, y, w, h]: [f64; 4]| {
        let [x0, y0, x1, y1] = corners.unwrap_or([x, y, x + w, y + h]);
        corners = Some([x0.min(x), y0.min(y), x1.max(x + w), y1.max(y + h)]);
    };
    for draw in draws {
        match draw {
            SvgDraw::Path(path) => {
                if let Some((x, y, w, h)) =
                    ops_transformed_bounds(&path.ops, mul_svg_affine(space, path.transform))
                {
                    let reach = match &path.stroke {
                        Some(stroke) if extent == Extent::Paint => stroke_reach(path, stroke),
                        _ => 0.0,
                    };
                    include([x - reach, y - reach, w + 2.0 * reach, h + 2.0 * reach]);
                }
            }
            SvgDraw::Image(image) => {
                let (Some(w), Some(h)) = (image.width, image.height) else {
                    return Err(UnknownExtent);
                };
                let ops = rect_to_svg_ops(image.x, image.y, w, h, 0.0, 0.0);
                if let Some((x, y, w, h)) =
                    ops_transformed_bounds(&ops, mul_svg_affine(space, image.transform))
                {
                    include([x, y, w, h]);
                }
            }
            SvgDraw::Group(group) => {
                if extent == Extent::Paint && !group.filter.is_empty() {
                    if let Some(graph) = group.filter.last() {
                        include(graph.region);
                    }
                } else if let Some(inner) = bounds(&group.draws, extent, space)? {
                    include(inner);
                }
            }
            SvgDraw::Text(_) => {}
        }
    }
    Ok(corners.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0]))
}

/// How far a stroke, its joins, and its caps reach past the geometry.
fn stroke_reach(path: &SvgPathDraw, stroke: &SvgStroke) -> f64 {
    let [a, b, c, d, ..] = path.transform;
    let scale = if stroke.non_scaling {
        1.0
    } else {
        a.hypot(b).max(c.hypot(d))
    };
    let join = if stroke.line_join == SvgLineJoin::Miter {
        stroke.miter_limit
    } else {
        1.0
    };
    0.5 * stroke.width * scale * join.max(std::f64::consts::SQRT_2)
}

/// One marker position on a path (SVG 2 §13.7.1).
struct MarkerVertex {
    point: [f64; 2],
    /// Incoming tangent angle in radians, when a segment ends here.
    angle_in: Option<f64>,
    /// Outgoing tangent angle in radians, when a segment starts here.
    angle_out: Option<f64>,
}

fn segment_angles(from: [f64; 2], to: [f64; 2]) -> Option<f64> {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    (dx != 0.0 || dy != 0.0).then(|| dy.atan2(dx))
}

/// Collects marker vertices with incoming/outgoing tangents from path ops.
fn marker_vertices(ops: &[SvgPathOp]) -> Vec<MarkerVertex> {
    let mut vertices: Vec<MarkerVertex> = Vec::new();
    let mut current: Option<[f64; 2]> = None;
    let mut subpath_start: Option<[f64; 2]> = None;
    for op in ops {
        match *op {
            SvgPathOp::MoveTo(p) => {
                vertices.push(MarkerVertex {
                    point: p,
                    angle_in: None,
                    angle_out: None,
                });
                current = Some(p);
                subpath_start = Some(p);
            }
            SvgPathOp::LineTo(p) => {
                let from = current.unwrap_or(p);
                let angle = segment_angles(from, p);
                if let Some(last) = vertices.last_mut() {
                    last.angle_out = last.angle_out.or(angle);
                }
                vertices.push(MarkerVertex {
                    point: p,
                    angle_in: angle,
                    angle_out: None,
                });
                current = Some(p);
            }
            SvgPathOp::QuadTo { c, end } => {
                let from = current.unwrap_or(end);
                let out_angle = segment_angles(from, c).or_else(|| segment_angles(from, end));
                let in_angle = segment_angles(c, end).or_else(|| segment_angles(from, end));
                if let Some(last) = vertices.last_mut() {
                    last.angle_out = last.angle_out.or(out_angle);
                }
                vertices.push(MarkerVertex {
                    point: end,
                    angle_in: in_angle,
                    angle_out: None,
                });
                current = Some(end);
            }
            SvgPathOp::CubicTo { c1, c2, end } => {
                let from = current.unwrap_or(end);
                let out_angle = segment_angles(from, c1).or_else(|| segment_angles(from, end));
                let in_angle = segment_angles(c2, end).or_else(|| segment_angles(from, end));
                if let Some(last) = vertices.last_mut() {
                    last.angle_out = last.angle_out.or(out_angle);
                }
                vertices.push(MarkerVertex {
                    point: end,
                    angle_in: in_angle,
                    angle_out: None,
                });
                current = Some(end);
            }
            SvgPathOp::Close => {
                if let (Some(from), Some(start)) = (current, subpath_start) {
                    let angle = segment_angles(from, start);
                    if let Some(last) = vertices.last_mut() {
                        last.angle_out = last.angle_out.or(angle);
                    }
                    vertices.push(MarkerVertex {
                        point: start,
                        angle_in: angle,
                        angle_out: None,
                    });
                    current = Some(start);
                }
            }
        }
    }
    vertices
}
/// One marker placement, ready to instantiate.
struct MarkerInstance<'a> {
    marker: &'a SvgNode<'a>,
    vertex: MarkerVertex,
    is_start: bool,
    site: Site,
}

impl<'a> Walker<'_, 'a> {
    fn open_marker(&mut self, instance: MarkerInstance<'a>) {
        let MarkerInstance {
            marker,
            vertex,
            is_start,
            site,
        } = instance;
        let (state, tx, viewport) = (&site.state, site.tx, site.viewport);
        let width = attr_len(marker, "markerWidth", viewport.0).unwrap_or(3.0);
        let height = attr_len(marker, "markerHeight", viewport.1).unwrap_or(3.0);
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        // markerUnits defaults to strokeWidth (SVG 2 §13.7.2).
        let units_scale = if marker
            .attribute("markerUnits")
            .is_some_and(|u| u.trim() == "userSpaceOnUse")
        {
            1.0
        } else {
            state.stroke_width
        };
        if units_scale <= 0.0 {
            return;
        }
        let angle = match marker.attribute("orient").map(str::trim) {
            None => 0.0,
            Some("auto") => vertex_angle(&vertex),
            Some("auto-start-reverse") => {
                let base = vertex_angle(&vertex);
                if is_start {
                    base + std::f64::consts::PI
                } else {
                    base
                }
            }
            Some(value) => value
                .trim_end_matches("deg")
                .trim()
                .parse::<f64>()
                .map_or(0.0, f64::to_radians),
        };
        let (sin, cos) = angle.sin_cos();
        let mut marker_tx =
            mul_svg_affine(tx, [1.0, 0.0, 0.0, 1.0, vertex.point[0], vertex.point[1]]);
        marker_tx = mul_svg_affine(marker_tx, [cos, sin, -sin, cos, 0.0, 0.0]);
        marker_tx = mul_svg_affine(marker_tx, [units_scale, 0.0, 0.0, units_scale, 0.0, 0.0]);
        let (content_tx, marker_viewport) = apply_viewport_box(marker, marker_tx, width, height);
        // refX/refY are in the marker's viewBox coordinate system and move the
        // marker so the reference point lands on the vertex (SVG 2 §13.7.2).
        let ref_x = attr_len(marker, "refX", marker_viewport.0).unwrap_or(0.0);
        let ref_y = attr_len(marker, "refY", marker_viewport.1).unwrap_or(0.0);
        let origin = apply_affine(content_tx, ref_x, ref_y);
        let anchor = apply_affine(marker_tx, 0.0, 0.0);
        let shift = [anchor[0] - origin[0], anchor[1] - origin[1]];
        let content_tx = [
            content_tx[0],
            content_tx[1],
            content_tx[2],
            content_tx[3],
            content_tx[4] + shift[0],
            content_tx[5] + shift[1],
        ];
        let clip_tx = [
            marker_tx[0],
            marker_tx[1],
            marker_tx[2],
            marker_tx[3],
            marker_tx[4] + shift[0],
            marker_tx[5] + shift[1],
        ];
        if !self.ctx.charge() {
            return;
        }
        self.open_element(marker);
        // Marker content never inherits from the path (SVG 2 §13.7.2).
        let marker_state = DrawState::root(state.current_color).child(marker);
        let content = Site {
            state: Rc::new(marker_state),
            tx: content_tx,
            viewport: marker_viewport,
            referenced: true,
            size: None,
        };
        if clips_overflow(marker)
            && !self.open_group(GroupEffects::viewport_clip(
                viewport_clip_mask(clip_tx, width, height),
                content.clone(),
            ))
        {
            return;
        }
        self.push_children(marker, &content);
    }
}

fn vertex_angle(vertex: &MarkerVertex) -> f64 {
    match (vertex.angle_in, vertex.angle_out) {
        (Some(a), Some(b)) => {
            // Spec: SVG 2 §13.7.2 — the bisector of the in and out tangents.
            let diff = (b - a).rem_euclid(TAU);
            a + diff / 2.0
        }
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 0.0,
    }
}

fn parse_clip_rule(node: &SvgNode<'_>, inherited: SvgFillRule) -> SvgFillRule {
    match svg_prop(node, "clip-rule").map(|r| r.trim().to_ascii_lowercase()) {
        Some(ref r) if r == "evenodd" => SvgFillRule::EvenOdd,
        Some(ref r) if r == "nonzero" => SvgFillRule::NonZero,
        _ => inherited,
    }
}

/// The object bounding box in the element's user space.
fn object_bounding_box(draws: &[SvgDraw], site: &Site) -> Result<Option<[f64; 4]>, UnknownExtent> {
    match invert_affine(site.tx) {
        Some(to_user) => bounds(draws, Extent::Geometry, to_user),
        None => Ok(None),
    }
}

fn invert_affine(tx: [f64; 6]) -> Option<[f64; 6]> {
    let det = tx[0] * tx[3] - tx[1] * tx[2];
    if !det.is_normal() {
        return None;
    }
    let linear = [tx[3] / det, -tx[1] / det, -tx[2] / det, tx[0] / det];
    Some([
        linear[0],
        linear[1],
        linear[2],
        linear[3],
        -(linear[0] * tx[4] + linear[2] * tx[5]),
        -(linear[1] * tx[4] + linear[3] * tx[5]),
    ])
}

/// Maps the unit square onto `[x, y, width, height]`.
const fn unit_square_affine([x, y, width, height]: [f64; 4]) -> [f64; 6] {
    [width, 0.0, 0.0, height, x, y]
}

/// Resolves a `<clipPath>` into opaque shapes whose union is the clip.
///
/// Spec: CSS Masking 1 §5.1 — only shapes and `use` elements that reference
/// one directly contribute; `fill`, `stroke`, and `opacity` do not. An empty
/// `<clipPath>` clips the element away.
fn resolve_svg_clip_path<'a>(
    clip: &'a SvgNode<'a>,
    draws: &[SvgDraw],
    site: &Site,
    ctx: &WalkCtx<'a>,
) -> Option<Arc<[SvgDraw]>> {
    if clip.attribute(SVG_UNREPRODUCIBLE).is_some() {
        return None;
    }
    let viewport = site.viewport;
    let place = |node: &SvgNode<'_>, tx: [f64; 6]| {
        let bounding_box = |_| {
            shape_ops(node, viewport)
                .and_then(|ops| ops_transformed_bounds(&ops, IDENTITY))
                .map(|(x, y, width, height)| [x, y, width, height])
        };
        let context = TransformContext {
            viewport,
            font_size: site.state.font_size,
            bounding_box: &bounding_box,
        };
        local_transform(node, &context).map(|local| mul_svg_affine(tx, local))
    };
    let units = if clip.attribute("clipPathUnits").map(str::trim) == Some("objectBoundingBox") {
        let Some(bbox) = object_bounding_box(draws, site).ok()? else {
            return Some(Arc::default());
        };
        mul_svg_affine(site.tx, unit_square_affine(bbox))
    } else {
        site.tx
    };
    let clip_tx = place(clip, units)?;
    let clip_rule = parse_clip_rule(clip, SvgFillRule::NonZero);
    let mut shapes = Vec::new();
    for child in clip.children {
        if !ctx.charge() {
            return None;
        }
        let mut shape = child;
        let mut tx = place(child, clip_tx)?;
        let mut rule = parse_clip_rule(child, clip_rule);
        if is_clip_shape_hidden(child) {
            continue;
        }
        if child.name == "use" {
            let Some(&target) = child
                .attribute("href")
                .or_else(|| child.attribute("xlink:href"))
                .and_then(|raw| raw.trim().strip_prefix('#'))
                .and_then(|id| ctx.defs.get(id))
            else {
                continue;
            };
            if is_clip_shape_hidden(target) {
                continue;
            }
            let dx = attr_len(child, "x", viewport.0).unwrap_or(0.0);
            let dy = attr_len(child, "y", viewport.1).unwrap_or(0.0);
            tx = place(target, mul_svg_affine(tx, [1.0, 0.0, 0.0, 1.0, dx, dy]))?;
            rule = parse_clip_rule(target, rule);
            shape = target;
        }
        if let Some(ops) = shape_ops(shape, viewport) {
            shapes.push(solid_mask_shape(ops, rule, tx));
        }
    }
    Some(Arc::from(shapes))
}

/// Spec: CSS Masking 1 §5.1 — `display: none` and `visibility: hidden` shapes
/// do not contribute to the clip.
fn is_clip_shape_hidden(node: &SvgNode<'_>) -> bool {
    svg_prop(node, "display").is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
        || svg_prop(node, "visibility").is_some_and(|v| {
            let v = v.trim();
            v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")
        })
}

/// Resolves a `<mask>` into draws whose alpha is the mask value.
///
/// Spec: CSS Masking 1 §§7.1 and 7.4 (`mask-type: luminance | alpha`).
fn resolve_svg_mask<'a>(
    mask: &'a SvgNode<'a>,
    draws: &[SvgDraw],
    site: &Site,
    ctx: &WalkCtx<'a>,
) -> Option<Arc<[SvgDraw]>> {
    if ctx.open_masks.get() >= MAX_OPEN_GROUPS || mask.attribute(SVG_UNREPRODUCIBLE).is_some() {
        return None;
    }
    let Some(bbox) = object_bounding_box(draws, site).ok()? else {
        return Some(Arc::default());
    };
    let on_box = |name: &str, default: &str| {
        mask.attribute(name).map_or(default, str::trim) == "objectBoundingBox"
    };
    let content_tx = if on_box("maskContentUnits", "userSpaceOnUse") {
        mul_svg_affine(site.tx, unit_square_affine(bbox))
    } else {
        site.tx
    };
    let content = Site {
        state: Rc::new(DrawState::root(site.state.current_color).child(mask)),
        tx: content_tx,
        referenced: true,
        size: None,
        ..site.clone()
    };
    let refused = ctx.unsupported.get();
    ctx.open.borrow_mut().push(mask);
    ctx.open_masks.set(ctx.open_masks.get() + 1);
    let mut shapes = Walker::collect(ctx, mask, &content);
    ctx.open_masks.set(ctx.open_masks.get() - 1);
    ctx.open.borrow_mut().pop();
    let alpha = svg_prop(mask, "mask-type").is_some_and(|v| v.trim().eq_ignore_ascii_case("alpha"));
    if ctx.unsupported.get() > refused {
        // A mask missing part of its content would show or hide the wrong area.
        ctx.unsupported.set(refused);
        return None;
    }
    // Spec: CSS Masking 1 §7.3 — the mask region clips the mask content.
    let (region_tx, region) = if on_box("maskUnits", "objectBoundingBox") {
        let part = |name, default| attr_len(mask, name, 1.0).unwrap_or(default);
        (
            mul_svg_affine(site.tx, unit_square_affine(bbox)),
            [
                part("x", -0.1),
                part("y", -0.1),
                part("width", 1.2),
                part("height", 1.2),
            ],
        )
    } else {
        let (width, height) = site.viewport;
        let part =
            |name, basis, default: f64| attr_len(mask, name, basis).unwrap_or(default * basis);
        (
            site.tx,
            [
                part("x", width, -0.1),
                part("y", height, -0.1),
                part("width", width, 1.2),
                part("height", height, 1.2),
            ],
        )
    };
    let [x, y, width, height] = region;
    if shapes.is_empty() || !(width > 0.0 && height > 0.0) {
        return Some(Arc::default());
    }
    let region_ops = rect_to_svg_ops(x, y, width, height, 0.0, 0.0);
    if !alpha {
        if paints_only(&shapes) {
            convert_to_luminance(&mut shapes);
        } else {
            // Pixels are converted after they are drawn.
            let (rx, ry, rw, rh) = ops_transformed_bounds(&region_ops, region_tx)?;
            shapes = vec![SvgDraw::Group(Box::new(SvgGroupDraw {
                draws: shapes,
                filter: vec![luminance_mask_graph([rx, ry, rw, rh])],
                masks: Vec::new(),
                opacity: 1.0,
            }))];
        }
    }
    let clip = solid_mask_shape(region_ops, SvgFillRule::NonZero, region_tx);
    if region_tx[1] == 0.0
        && region_tx[2] == 0.0
        && let Ok(Some([bx, by, bw, bh])) = bounds(&shapes, Extent::Paint, IDENTITY)
        && let Some((rx, ry, rw, rh)) =
            ops_transformed_bounds(&rect_to_svg_ops(x, y, width, height, 0.0, 0.0), region_tx)
        && bx >= rx
        && by >= ry
        && bx + bw <= rx + rw
        && by + bh <= ry + rh
    {
        return Some(Arc::from(shapes));
    }
    Some(Arc::from(vec![SvgDraw::Group(Box::new(SvgGroupDraw {
        draws: shapes,
        filter: Vec::new(),
        masks: vec![Arc::from(vec![clip])],
        opacity: 1.0,
    }))]))
}

/// Whether every draw is a shape or an unfiltered group, so that rewriting the
/// paint gives each pixel its luminance.
fn paints_only(draws: &[SvgDraw]) -> bool {
    draws.iter().all(|draw| match draw {
        SvgDraw::Path(_) => true,
        SvgDraw::Group(group) => group.filter.is_empty() && paints_only(&group.draws),
        SvgDraw::Text(_) | SvgDraw::Image(_) => false,
    })
}

/// Rewrites mask content so its alpha is luminance times alpha.
fn convert_to_luminance(draws: &mut [SvgDraw]) {
    for draw in draws {
        match draw {
            SvgDraw::Path(path) => convert_mask_draw_to_luminance_alpha(path),
            SvgDraw::Group(group) => convert_to_luminance(&mut group.draws),
            SvgDraw::Text(_) | SvgDraw::Image(_) => {}
        }
    }
}

fn rgba_to_luminance_alpha(rgba: Rgba) -> Rgba {
    // Spec: CSS Masking 1 §7.1 — Rec.709 luminance weight multiplied by alpha.
    let lum = (0.2126 * rgba.r + 0.7152 * rgba.g + 0.0722 * rgba.b).clamp(0.0, 1.0);
    Rgba::new(1.0, 1.0, 1.0, (lum * rgba.a).clamp(0.0, 1.0))
}

fn luminance_stops(stops: &SvgStops) -> SvgStops {
    stops
        .iter()
        .map(|&(offset, rgba)| (offset, rgba_to_luminance_alpha(rgba)))
        .collect()
}

fn convert_paint_to_luminance_alpha(paint: &mut SvgPaint) {
    match paint {
        SvgPaint::Solid(rgba) => *rgba = rgba_to_luminance_alpha(*rgba),
        SvgPaint::Linear(grad) => grad.stops = luminance_stops(&grad.stops),
    }
}

fn convert_mask_draw_to_luminance_alpha(draw: &mut SvgPathDraw) {
    if let Some((ref mut paint, _, _)) = draw.fill {
        convert_paint_to_luminance_alpha(paint);
    }
    if let Some((ref mut radial, _, _)) = draw.radial_fill {
        radial.stops = luminance_stops(&radial.stops);
    }
    if let Some(ref mut stroke) = draw.stroke {
        convert_paint_to_luminance_alpha(&mut stroke.paint);
        if let Some(ref mut radial) = stroke.radial {
            radial.stops = luminance_stops(&radial.stops);
        }
    }
}
