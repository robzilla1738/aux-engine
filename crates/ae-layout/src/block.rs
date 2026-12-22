#![forbid(unsafe_code)]

//! Block formatting and float placement.
//!
//! Spec: CSS 2.2 §9.4.1 (block formatting), §8.3.1 (collapsing margins),
//! §9.3.1, §9.6, §9.7 (absolute), §9.5 and §9.5.2 (floats and clearance),
//! §10.1.4, §10.3.3, §10.3.5, §10.3.7, §10.6.3, §10.6.4, §10.6.7,
//! §17.2.1 (anonymous table objects); CSS Display 3 §2.7 (blockification);
//! CSS Writing Modes 4 §3.1, §5, and §6.1 (`vertical-rl`/`vertical-lr` block
//! flow and line layout); CSS Fragmentation 3 §3.1–§3.3, §4.1, §4.3–§4.4, and
//! §5.2 (break points, break tokens, `orphans`/`widows`, and margins at breaks).

use std::collections::BTreeMap;
use std::rc::Rc;

use ae_base::NodeSlot;
use ae_css::{ComponentValue, Token};
use ae_style::computed::ComputedStyle;
use ae_style::{ContainerBox, Direction, PropertyValue, WritingMode};
use ae_text::FontSet;

use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::{Clear, ExclusionSpace};
use crate::flow::{
    AbsContaining, AbsStatic, Collapse, EPS, FloatEnv, InlineSolve, SolvedInline,
    content_width_spec, float_origin, relative_shift, shift_fragment, solve_absolute,
    solve_absolute_basis, solve_inline,
};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, SideEdges};
use crate::inline::{self, InlineBody, InlineItem, LineContext, RelEdge};
use crate::token::BreakToken;
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    BoxSizing, BreakMode, ContainerKind, Display, Edges, Inherited, OverflowAxes, Position, Role,
    Specified, SpecifiedPx, UsedStyle, anonymous_style, anonymous_table_style, blockify,
    establishes_bfc, is_atomic_inline, is_block_level, is_table_internal, margin_px, padding_px,
    resolve, resolve_cached, resolve_length, resolve_specified,
};

pub(crate) struct BlockContext<'a> {
    pub fonts: &'a FontSet,
    pub constraint: &'a ConstraintSpace,
    pub role: Role,
    pub resume: Option<&'a BreakToken>,
    pub inherited: Inherited,
    pub forced_content_width: Option<f64>,
    pub forced_content_height: Option<f64>,
    /// Subtracted from fixed descendants so a shifted root does not drag the viewport.
    pub fixed_viewport_adjust: (f64, f64),
    /// Parent tracks adopted by a subgrid item. `None` on every other box.
    pub adopted: Option<AdoptedGrid>,
    /// Per-pass memoization tables shared across the whole layout tree.
    pub cache: Rc<LayoutCache>,
    /// Physical-to-layout axis mapping for shape images in a vertical context.
    pub shape_axes: crate::shape_image::ShapeAxes,
}

/// Tracks a subgrid takes from the parent grid area it spans.
///
/// Spec: CSS Grid 2 §9. Sizes and line names are the parent's; the subgrid
/// does not size those tracks itself.
#[derive(Clone)]
pub(crate) struct AdoptedGrid {
    pub columns: Option<AdoptedAxis>,
    pub rows: Option<AdoptedAxis>,
}

#[derive(Clone)]
pub(crate) struct AdoptedAxis {
    pub sizes: Vec<f64>,
    pub gap: f64,
    pub lines: Vec<Vec<String>>,
}

impl<'a> BlockContext<'a> {
    pub(crate) fn new(
        fonts: &'a FontSet,
        constraint: &'a ConstraintSpace,
        role: Role,
        resume: Option<&'a BreakToken>,
        inherited: Inherited,
    ) -> Self {
        Self::with_cache(
            fonts,
            constraint,
            role,
            resume,
            inherited,
            Rc::new(LayoutCache::default()),
        )
    }

    pub(crate) fn with_cache(
        fonts: &'a FontSet,
        constraint: &'a ConstraintSpace,
        role: Role,
        resume: Option<&'a BreakToken>,
        inherited: Inherited,
        cache: Rc<LayoutCache>,
    ) -> Self {
        Self {
            fonts,
            constraint,
            role,
            resume,
            inherited,
            forced_content_width: None,
            forced_content_height: None,
            fixed_viewport_adjust: (0.0, 0.0),
            adopted: None,
            cache,
            shape_axes: crate::shape_image::ShapeAxes::PHYSICAL,
        }
    }
}

#[derive(Clone)]
pub(crate) struct LaidBox {
    pub fragment: Fragment,
    /// Top-side collapsed margin.
    ///
    /// Spec: CSS 2.2 §8.3.1. For a box that collapses through, this is the box's
    /// own top margin (plus any inner pending margin, which a collapsing-through
    /// box does not have), and [`Self::margin_bottom`] stays separate so the
    /// parent can place clearance and following margins correctly.
    pub margin_top: Collapse,
    /// Bottom-side collapsed margin. Spec: CSS 2.2 §8.3.1.
    pub margin_bottom: Collapse,
    pub margin_left: f64,
    pub margin_right: f64,
    /// Zero-height box whose top and bottom margins are adjoining.
    ///
    /// Spec: CSS 2.2 §8.3.1. Such a box collapses through: its margins join the
    /// margins above and below it, and its border edge is positioned as if it
    /// had a non-zero bottom border. A box that establishes a new block
    /// formatting context never collapses through.
    pub through: bool,
    pub floats: Vec<Fragment>,
    pub break_token: Option<BreakToken>,
    /// Line counts when this box's inline content broke.
    pub line_split: Option<LineSplit>,
    pub containers: Vec<LaidQueryContainer>,
    /// Out-of-flow subtrees this box's subtree could not place and skipped.
    ///
    /// Spec: CSS Position 3 §2 and §3.1. The counter is summed at every
    /// adoption boundary so the layout result reports the whole document.
    pub dropped_out_of_flow: usize,
    pub(crate) static_anchors: BTreeMap<Vec<usize>, StaticAnchor>,
    /// Border box of each explicit table row, keyed by its element path.
    pub(crate) row_bounds: BTreeMap<Vec<usize>, PhysicalRect>,
    /// Padding box of a relative inline, unioned across its line fragments when
    /// it split (CSS Position 3 §2.1).
    pub(crate) inline_bounds: BTreeMap<Vec<usize>, PhysicalRect>,
}

/// How one fragment of a block container's line boxes divided them.
///
/// Fragmentation uses this for `orphans` and `widows`: the fragment placed
/// [`Self::placed`] lines and left [`Self::remaining`] for later fragments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LineSplit {
    /// Line boxes this fragment placed.
    pub placed: usize,
    /// Line boxes after the break, counted without a fragmentainer limit.
    pub remaining: usize,
}

pub(crate) struct FloatPlace<'a> {
    pub fonts: &'a FontSet,
    pub inherited: &'a Inherited,
    pub cb_width: f64,
    pub percentage_block: Option<f64>,
    pub content_left: f64,
    pub content_right: f64,
    pub y0: f64,
    pub cache: Option<Rc<LayoutCache>>,
    pub shape_axes: crate::shape_image::ShapeAxes,
}

pub(crate) fn layout_block(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    exclusions: &mut ExclusionSpace,
) -> Result<LaidBox, LayoutError> {
    layout_block_contents(element, ctx, exclusions, None)
}

/// Spec: CSS 2.2 §9.2.1.1. An anonymous block contains the portion
/// of an inline run between two block boundaries. Its source elements
/// may also contain the blocks that caused the split.
fn layout_block_contents(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    exclusions: &mut ExclusionSpace,
    run: Option<&[InlineItem<'_>]>,
) -> Result<LaidBox, LayoutError> {
    // Spec: CSS Writing Modes 4 §3.1 and §5. A vertical formatting context is
    // formatted in logical coordinates (inline axis down, block axis across)
    // and transposed back once at the boundary, so block flow and line fitting
    // reuse the horizontal formatters unchanged.
    if let Some(mode) = vertical_mode(element.style)? {
        return layout_vertical(element, ctx, mode);
    }
    let mut style = std::sync::Arc::unwrap_or_clone(resolve_cached(
        element.style,
        &ctx.inherited,
        Some(ctx.cache.as_ref()),
    )?);
    style.display = blockify(style.display, ctx.role);
    // Spec: CSS 2.2 §9.7. Absolute and fixed blockify and compute `float` to `none`.
    if style.position.is_out_of_flow() {
        style.display = blockify(style.display, Role::Float);
    }
    if style.display == Display::None {
        return Ok(empty_box());
    }
    // The root's containing block is the initial containing block. Solve its own
    // absolute or fixed insets once, then lay the box out at that size.
    if ctx.role == Role::Root
        && style.position.is_out_of_flow()
        && ctx.forced_content_width.is_none()
    {
        return layout_positioned_root(element, ctx, &style);
    }
    if style.display == Display::Inline {
        return Err(LayoutError::unsupported("display", "inline"));
    }
    if is_table_internal(style.display) {
        return Err(LayoutError::unsupported("display", "table-internal"));
    }
    let is_bfc = establishes_bfc(&style, ctx.role);
    let mut box_metrics = solve_box(&style, ctx, element)?;
    if style.display == Display::Table {
        crate::table::assign_auto_width(element, &style, ctx, &mut box_metrics)?;
    }
    apply_forced_inline(&style, ctx, &mut box_metrics);
    let content_y = top_inset(&style, &box_metrics, ctx.resume.is_none());
    let mut own = ExclusionSpace::new();
    let flow_exclusions = if is_bfc { &mut own } else { exclusions };
    let bfc_origin = if is_bfc {
        (0.0, 0.0)
    } else {
        (
            ctx.constraint.bfc_inline_offset + box_metrics.solved.margin_left,
            ctx.constraint.bfc_block_offset,
        )
    };
    let mut state = FlowState::new(content_y);
    let env = BoxEnv {
        ctx,
        style: &style,
        metrics: &box_metrics,
        bfc_origin,
    };
    match style.display {
        Display::Flex => crate::flex::layout(element, &env, &mut state)?,
        Display::Grid => crate::grid::layout(element, &env, &mut state)?,
        Display::Table => crate::table::layout(element, &env, &mut state)?,
        // Spec: MathML Core §2.2 and §3. The math row is the block's content.
        Display::BlockMath => crate::math::layout_block(element, &env, &mut state)?,
        Display::Block
        | Display::FlowRoot
        | Display::InlineBlock
        | Display::InlineFlex
        | Display::InlineGrid
        | Display::InlineTable
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer => {
            if let Some(items) = run {
                layout_run(
                    items,
                    &env,
                    flow_exclusions,
                    &mut state,
                    element.first_line,
                    element.style,
                )?;
            } else {
                layout_block_container(element, &env, flow_exclusions, &mut state)?;
            }
        }
        Display::None | Display::Inline | Display::Math => {
            return Err(LayoutError::unsupported("display", "inline"));
        }
        Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup => {
            return Err(LayoutError::unsupported("display", "table-internal"));
        }
    }
    finish_box(&env, element, is_bfc, flow_exclusions, state)
}

pub(crate) fn place_floated(
    element: &ElementNode<'_>,
    place: &FloatPlace<'_>,
    exclusions: &mut ExclusionSpace,
) -> Result<Fragment, LayoutError> {
    let constraint = ConstraintSpace {
        available_inline: place.cb_width,
        available_block: None,
        percentage_inline_basis: place.cb_width,
        percentage_block_basis: place.percentage_block,
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let mut ctx = BlockContext::with_cache(
        place.fonts,
        &constraint,
        Role::Float,
        None,
        *place.inherited,
        place
            .cache
            .clone()
            .unwrap_or_else(|| Rc::new(LayoutCache::default())),
    );
    ctx.shape_axes = place.shape_axes;
    let shape_image = ctx.cache.shape_image(element.node);
    let mut inner = ExclusionSpace::new();
    let mut laid = layout_block(element, &ctx, &mut inner)?;
    let used = resolve(element.style, place.inherited)?;
    let request = FloatEnv {
        side: used.float_side.unwrap_or(crate::exclusion::FloatSide::Left),
        clear: used.clear,
        y0: place.y0,
        border_width: laid.fragment.rect.width,
        border_height: laid.fragment.rect.height,
        margin: Edges {
            top: laid.margin_top.size(),
            right: laid.margin_right,
            bottom: laid.margin_bottom.size(),
            left: laid.margin_left,
        },
        content_left: place.content_left,
        content_right: place.content_right,
    };
    let (x, y) = float_origin(exclusions, &request);
    let margin_width = request.margin.left + request.border_width + request.margin.right;
    let margin_height = request.margin.top + request.border_height + request.margin.bottom;
    let margin_x = x - request.margin.left;
    let margin_y = y - request.margin.top;
    let area = crate::shape::resolve_float_area(&crate::shape::FloatBox {
        style: element.style,
        used: &used,
        shape_image,
        shape_axes: place.shape_axes,
        cb_width: place.cb_width,
        border_x: x,
        border_y: y,
        border_w: request.border_width,
        border_h: request.border_height,
        margins: request.margin.clone(),
        border_edges: Edges {
            top: used.border.top,
            right: used.border.right,
            bottom: used.border.bottom,
            left: used.border.left,
        },
    })?;
    exclusions.insert(
        request.side,
        margin_x,
        margin_y,
        margin_width,
        margin_height,
        area,
    );
    shift_fragment(&mut laid.fragment, x, y);
    if !matches!(laid.fragment.kind, FragmentKind::Float { .. }) {
        laid.fragment.kind = FragmentKind::Float { side: request.side };
    }
    Ok(laid.fragment)
}

/// The vertical writing mode of a computed style, if it is not `horizontal-tb`.
///
/// Spec: CSS Writing Modes 4 §3.1. An absent value inherits as `horizontal-tb`.
fn vertical_mode(style: &ComputedStyle) -> Result<Option<WritingMode>, LayoutError> {
    match style.get("writing-mode") {
        None => Ok(None),
        Some(PropertyValue::Keyword(keyword)) => match WritingMode::parse_keyword(keyword) {
            Some(WritingMode::HorizontalTb) => Ok(None),
            Some(mode) => Ok(Some(mode)),
            None => Err(LayoutError::unsupported("writing-mode", keyword)),
        },
        Some(other) => Err(LayoutError::unsupported("writing-mode", &other.serialize())),
    }
}

/// A computed style and its subtree, transposed into logical coordinates.
///
/// Spec: CSS Writing Modes 4 §2 and §6.1. The layout formatters read physical
/// longhands, so entering a vertical formatting context remaps them once:
/// `width` becomes the inline size, `height` the block size, and the four
/// physical sides become the logical start/end sides for this writing mode.
struct OwnedElement {
    name: String,
    style: ComputedStyle,
    node: Option<NodeSlot>,
    children: Vec<OwnedNode>,
}

enum OwnedNode {
    Element(Box<OwnedElement>),
    Text(String),
}

fn materialize(element: &OwnedElement) -> ElementNode<'_> {
    ElementNode {
        name: &element.name,
        style: &element.style,
        node: element.node,
        first_line: None,
        marker: None,
        children: element
            .children
            .iter()
            .map(|child| match child {
                OwnedNode::Element(nested) => Node::Element(materialize(nested)),
                OwnedNode::Text(text) => Node::Text(text),
            })
            .collect(),
    }
}

/// Lays out one vertical block formatting context and transposes it back.
///
/// Spec: CSS Writing Modes 4 §5. Lines fill down the page (inline axis) and
/// line boxes advance across it (block axis): right to left for `vertical-rl`,
/// left to right for `vertical-lr`. `direction: rtl` reverses the inline axis,
/// so a line starts at the bottom edge.
fn layout_vertical(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    mode: WritingMode,
) -> Result<LaidBox, LayoutError> {
    if matches!(
        element.style.get("display"),
        Some(PropertyValue::Keyword(display)) if display == "none"
    ) {
        return Ok(empty_box());
    }
    // Fragmentation runs along the block axis, which the transposed formatter
    // would split on the wrong axis. Vertical fragmentation stays unsupported.
    if ctx.resume.is_some() || ctx.constraint.fragmentainer_block_size.is_some() {
        return Err(LayoutError::unsupported(
            "writing-mode",
            &format!("{} with fragmentation", mode_keyword(mode)),
        ));
    }
    let direction = inherited_direction(element.style, Direction::Ltr)?;
    let owned = logicalize(element, mode, direction)?;
    let root = materialize(&owned);
    // Spec: CSS Writing Modes 4 §7.1 and CSS Sizing 3 §5.1. The inline size of
    // a block-level box in a vertical writing mode stretches to the containing
    // block's block size (the viewport height at the root); when that is
    // indefinite the used inline size is content-based, so the max-content
    // extent stands in for the line length and no wrapping happens.
    let inline_available = match ctx.constraint.available_block {
        Some(block_size) => block_size.max(0.0),
        None => {
            crate::flex::inline_intrinsic_cached(
                &root,
                ctx.fonts,
                &ctx.inherited,
                Some(ctx.cache.as_ref()),
            )?
            .1 + resolve(root.style, &ctx.inherited)?.border.horizontal()
        }
    };
    let constraint = ConstraintSpace {
        available_inline: inline_available,
        available_block: Some(ctx.constraint.available_inline),
        percentage_inline_basis: inline_available,
        percentage_block_basis: Some(ctx.constraint.available_inline),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: ctx.constraint.scroll_block,
        scroll_block: ctx.constraint.scroll_inline,
    };
    let mut inner_ctx = BlockContext::with_cache(
        ctx.fonts,
        &constraint,
        ctx.role,
        None,
        ctx.inherited,
        Rc::clone(&ctx.cache),
    );
    inner_ctx.forced_content_width = ctx.forced_content_height;
    inner_ctx.forced_content_height = ctx.forced_content_width;
    inner_ctx.fixed_viewport_adjust = (ctx.fixed_viewport_adjust.1, ctx.fixed_viewport_adjust.0);
    inner_ctx.shape_axes = crate::shape_image::ShapeAxes::transposed(
        matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl),
        transposed_flip_y(mode, direction),
    );
    let mut inner = ExclusionSpace::new();
    let mut laid = layout_block(&root, &inner_ctx, &mut inner)?;
    let used = resolve(&owned.style, &ctx.inherited)?;
    physical_margins(&mut laid, &used, mode, direction, inline_available);
    let map = AxisMap {
        mode,
        direction,
        block_extent: laid.fragment.rect.height,
        inline_extent: laid.fragment.rect.width,
    };
    physicalize(&mut laid.fragment, &map);
    // Floats placed inside a non-BFC vertical box participate in the enclosing
    // horizontal BFC (CSS 2.2 §9.5; CSS Writing Modes 4 §5). Their fragments
    // are physicalized relative to this box first, then translated into the
    // enclosing BFC's coordinate space, where the caller adopts them without
    // shifting (unlike this box's own fragment, which the caller shifts). A
    // vertical box that establishes its own BFC already keeps its floats in
    // `laid.fragment.children`, so `laid.floats` is empty for it.
    let bfc_x = ctx.constraint.bfc_inline_offset + laid.margin_left;
    let bfc_y = ctx.constraint.bfc_block_offset;
    for float in &mut laid.floats {
        physicalize(float, &map);
        shift_fragment(float, bfc_x, bfc_y);
    }
    physicalize_records(&mut laid, &map);
    Ok(laid)
}

fn mode_keyword(mode: WritingMode) -> &'static str {
    match mode {
        WritingMode::HorizontalTb => "horizontal-tb",
        WritingMode::VerticalRl => "vertical-rl",
        WritingMode::VerticalLr => "vertical-lr",
        WritingMode::SidewaysRl => "sideways-rl",
        WritingMode::SidewaysLr => "sideways-lr",
    }
}

/// `direction` of one computed style, defaulting to the inherited value.
///
/// Spec: CSS Writing Modes 4 §2. The inline base direction is inherited, and
/// the transposed layout reads it from every box, so descendants materialize
/// the inherited value even when the caller's computed style omits it.
fn inherited_direction(
    style: &ComputedStyle,
    inherited: Direction,
) -> Result<Direction, LayoutError> {
    match style.get("direction") {
        None => Ok(inherited),
        Some(PropertyValue::Keyword(keyword)) => Direction::parse_keyword(keyword)
            .ok_or_else(|| LayoutError::unsupported("direction", keyword)),
        Some(other) => Err(LayoutError::unsupported("direction", &other.serialize())),
    }
}

/// Whether the transposed inline axis is reflected when mapped back to
/// physical coordinates.
///
/// Spec: CSS Writing Modes 4 §6.4 (abstract-to-physical mappings). In a
/// horizontal transposition, CSS x advances along the original inline axis:
/// top-to-bottom for `ltr` vertical modes, bottom-to-top for `rtl`, and
/// reversed for `sideways-lr` because its glyphs are rotated
/// counter-clockwise. `sideways-rl` shares vertical-rl's line orientation.
const fn transposed_flip_y(mode: WritingMode, direction: Direction) -> bool {
    let rtl = matches!(direction, Direction::Rtl);
    match mode {
        WritingMode::SidewaysLr => !rtl,
        _ => rtl,
    }
}

fn logicalize(
    element: &ElementNode<'_>,
    mode: WritingMode,
    parent_direction: Direction,
) -> Result<OwnedElement, LayoutError> {
    let own_mode = match element.style.get("writing-mode") {
        None => mode,
        Some(PropertyValue::Keyword(keyword)) => WritingMode::parse_keyword(keyword)
            .ok_or_else(|| LayoutError::unsupported("writing-mode", keyword))?,
        Some(other) => return Err(LayoutError::unsupported("writing-mode", &other.serialize())),
    };
    // A different writing mode below a transposed boundary would need its own
    // transposition inside the logical coordinate space.
    if own_mode != mode {
        return Err(LayoutError::unsupported(
            "writing-mode",
            &format!("{} inside {}", mode_keyword(own_mode), mode_keyword(mode)),
        ));
    }
    reject_vertical_box(element.style)?;
    let direction = inherited_direction(element.style, parent_direction)?;
    let style = transposed_style(element.style, mode, direction);
    let children = element
        .children
        .iter()
        .map(|child| match child {
            Node::Text(text) => Ok(OwnedNode::Text((*text).to_owned())),
            Node::Element(nested) => Ok(OwnedNode::Element(Box::new(logicalize(
                nested, mode, direction,
            )?))),
        })
        .collect::<Result<Vec<_>, LayoutError>>()?;
    Ok(OwnedElement {
        name: element.name.to_owned(),
        style,
        node: element.node,
        children,
    })
}

/// Rejects boxes the transposed formatter does not model.
///
/// Only block and inline formatting is transposed; flex, grid, table, ruby,
/// `MathML`, multicol, and sticky positioning keep horizontal assumptions.
fn reject_vertical_box(style: &ComputedStyle) -> Result<(), LayoutError> {
    if let Some(PropertyValue::Keyword(display)) = style.get("display")
        && !matches!(
            display.as_str(),
            "block" | "flow-root" | "inline" | "inline-block" | "none"
        )
    {
        return Err(LayoutError::unsupported(
            "display",
            &format!("{display} in a vertical writing mode"),
        ));
    }
    if let Some(PropertyValue::Keyword(position)) = style.get("position")
        && position == "sticky"
    {
        return Err(LayoutError::unsupported(
            "position",
            "sticky in a vertical writing mode",
        ));
    }
    for property in ["column-count", "column-width"] {
        if let Some(value) = style.get(property)
            && !matches!(value, PropertyValue::Keyword(keyword) if keyword == "auto")
        {
            return Err(LayoutError::unsupported(
                property,
                &format!("{} in a vertical writing mode", value.serialize()),
            ));
        }
    }
    Ok(())
}

/// The physical side each transposed side reads from.
struct SideMap {
    top: &'static str,
    right: &'static str,
    bottom: &'static str,
    left: &'static str,
}

/// Spec: CSS Writing Modes 4 §6.1. Inline sides map to physical horizontal
/// sides for `horizontal-tb` and to vertical sides for the vertical modes;
/// block sides follow the writing mode's block flow direction.
fn side_map(mode: WritingMode, direction: Direction) -> SideMap {
    let (left, right) = if transposed_flip_y(mode, direction) {
        ("bottom", "top")
    } else {
        ("top", "bottom")
    };
    match mode {
        WritingMode::HorizontalTb => SideMap {
            top: "top",
            right: "right",
            bottom: "bottom",
            left: "left",
        },
        WritingMode::VerticalRl | WritingMode::SidewaysRl => SideMap {
            top: "right",
            right,
            bottom: "left",
            left,
        },
        WritingMode::VerticalLr | WritingMode::SidewaysLr => SideMap {
            top: "left",
            right,
            bottom: "right",
            left,
        },
    }
}

/// The transposed copy of one computed style.
///
/// `width`/`height` swap because the transposed inline axis is the physical
/// vertical axis. Side longhands are remapped by [`side_map`]; logical
/// longhands and inline-only properties (`margin-inline-*`, `text-indent`,
/// `text-align`, `float`, `clear`) already express the transposed axes.
fn transposed_style(
    style: &ComputedStyle,
    mode: WritingMode,
    direction: Direction,
) -> ComputedStyle {
    let mut out = style.clone();
    let sides = side_map(mode, direction);
    for (transposed, physical) in [
        ("top", sides.top),
        ("right", sides.right),
        ("bottom", sides.bottom),
        ("left", sides.left),
    ] {
        for (prefix, suffix) in [
            ("margin-", ""),
            ("padding-", ""),
            ("border-", "-width"),
            ("border-", "-style"),
            ("border-", "-color"),
            ("", ""),
        ] {
            copy_property(
                &mut out,
                style,
                &format!("{prefix}{transposed}{suffix}"),
                &format!("{prefix}{physical}{suffix}"),
            );
        }
    }
    for (transposed, physical) in [
        ("width", "height"),
        ("height", "width"),
        ("min-width", "min-height"),
        ("min-height", "min-width"),
        ("max-width", "max-height"),
        ("max-height", "max-width"),
    ] {
        copy_property(&mut out, style, transposed, physical);
    }
    let reflect_x = matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl);
    let reflect_y = transposed_flip_y(mode, direction);
    if direction == Direction::Rtl {
        // Spec: CSS Writing Modes 4 §7.5 — `float`, `clear`, and `text-align`
        // left/right are line-relative sides of the containing block. The
        // transposed box has its inline axis reversed for rtl, so the
        // line-relative sides swap.
        let line_sides = [
            ("left", "right"),
            ("right", "left"),
            ("inline-start", "inline-end"),
            ("inline-end", "inline-start"),
        ];
        for name in ["float", "clear"] {
            swap_keyword(style, &mut out, name, &line_sides);
        }
        swap_keyword(
            style,
            &mut out,
            "text-align",
            &[("left", "right"), ("right", "left")],
        );
    }
    if let Some(PropertyValue::Tokens(tokens)) = style.get("shape-outside")
        && let Some(transformed) =
            ae_css::shape::transpose_shape_outside(tokens, reflect_x, reflect_y)
    {
        out.properties.insert(
            "shape-outside".to_owned(),
            PropertyValue::Tokens(transformed),
        );
    }
    transpose_corner_radii(style, &mut out, reflect_x, reflect_y);
    out.properties.insert(
        "writing-mode".to_owned(),
        PropertyValue::Keyword("horizontal-tb".to_owned()),
    );
    // The transposed horizontal formatting context always advances along the
    // original inline progression axis: physical coordinates are reflected in
    // `AxisMap` instead, and line-start alignment follows the original
    // inline-start side from the transposed left edge.
    out.properties.insert(
        "direction".to_owned(),
        PropertyValue::Keyword("ltr".to_owned()),
    );
    out
}

/// Maps each physical `border-*-radius` onto its transposed corner.
///
/// Spec: CSS Writing Modes 4 §6.1 and CSS Backgrounds 3 §5.5 — each logical
/// (transposed) corner takes the radius of the physical corner that maps onto
/// it after swapping the axes and applying the block and inline reflections.
fn transpose_corner_radii(
    style: &ComputedStyle,
    out: &mut ComputedStyle,
    reflect_x: bool,
    reflect_y: bool,
) {
    let corner_names = [
        "border-top-left-radius",
        "border-top-right-radius",
        "border-bottom-right-radius",
        "border-bottom-left-radius",
    ];
    for name in corner_names {
        out.properties.remove(name);
    }
    for (internal, name) in corner_names.iter().enumerate() {
        let internal_top = internal < 2;
        let internal_right = matches!(internal, 1 | 2);
        // Spec: CSS Writing Modes 4 §6.1 and CSS Backgrounds 3 §5.5 — each
        // logical (transposed) corner takes the radius of the physical corner
        // that maps onto it after swapping the axes and applying the block and
        // inline reflections.
        let physical_top = !(reflect_y ^ internal_right);
        let physical_right = !(reflect_x ^ internal_top);
        let physical_index = match (physical_top, physical_right) {
            (true, false) => 0,
            (true, true) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        if let Some(value) = style.get(corner_names[physical_index]) {
            let transformed = match value {
                PropertyValue::Tokens(tokens) => {
                    ae_css::shape::transpose_corner_radius_tokens(tokens)
                        .map_or_else(|| value.clone(), PropertyValue::Tokens)
                }
                other => other.clone(),
            };
            out.properties.insert((*name).to_owned(), transformed);
        }
    }
}

/// Replaces one keyword property in `out` with its line-relative swap.
fn swap_keyword(
    style: &ComputedStyle,
    out: &mut ComputedStyle,
    name: &str,
    pairs: &[(&str, &str)],
) {
    let Some(PropertyValue::Keyword(keyword)) = style.get(name) else {
        return;
    };
    let Some((_, swapped)) = pairs.iter().find(|(from, _)| *from == keyword) else {
        return;
    };
    out.properties.insert(
        name.to_owned(),
        PropertyValue::Keyword((*swapped).to_owned()),
    );
}

fn copy_property(out: &mut ComputedStyle, style: &ComputedStyle, target: &str, source: &str) {
    match style.properties.get(source) {
        Some(value) => {
            out.properties.insert(target.to_owned(), value.clone());
        }
        None => {
            out.properties.remove(target);
        }
    }
}

/// Places the vertical box's physical margins for its horizontal parent.
///
/// Physical margins stay physical across the boundary, so the logicalized
/// margins are mapped back to the top/bottom and left/right edges.
fn physical_margins(
    laid: &mut LaidBox,
    used: &UsedStyle,
    mode: WritingMode,
    direction: Direction,
    basis: f64,
) {
    let font = used.font_size;
    let root = used.root_font_size;
    let edge = |spec: &crate::used::Specified| margin_px(spec, font, root, basis).unwrap_or(0.0);
    let (inline_start, inline_end) = (edge(&used.margin.left), edge(&used.margin.right));
    let (block_start, block_end) = (edge(&used.margin.top), edge(&used.margin.bottom));
    let flip_y = transposed_flip_y(mode, direction);
    let (top, bottom) = if flip_y {
        (inline_end, inline_start)
    } else {
        (inline_start, inline_end)
    };
    let (left, right) = if matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl) {
        (block_end, block_start)
    } else {
        (block_start, block_end)
    };
    laid.margin_top = Collapse::from_margin(top);
    laid.margin_bottom = Collapse::from_margin(bottom);
    laid.margin_left = left;
    laid.margin_right = right;
}

/// Maps logical (inline, block) coordinates back to physical ones.
struct AxisMap {
    mode: WritingMode,
    direction: Direction,
    /// Transposed block extent, the right edge for `vertical-rl`.
    block_extent: f64,
    /// Transposed inline extent, the bottom edge for `direction: rtl`.
    inline_extent: f64,
}

impl AxisMap {
    fn x_of(&self, block: f64) -> f64 {
        match self.mode {
            WritingMode::VerticalRl | WritingMode::SidewaysRl => self.block_extent - block,
            WritingMode::VerticalLr | WritingMode::SidewaysLr | WritingMode::HorizontalTb => block,
        }
    }

    fn flip_y(&self) -> bool {
        transposed_flip_y(self.mode, self.direction)
    }

    fn y_of(&self, inline: f64) -> f64 {
        if self.flip_y() {
            self.inline_extent - inline
        } else {
            inline
        }
    }

    fn rect(&self, rect: PhysicalRect) -> PhysicalRect {
        let x = match self.mode {
            WritingMode::VerticalRl | WritingMode::SidewaysRl => {
                self.block_extent - (rect.y + rect.height)
            }
            WritingMode::VerticalLr | WritingMode::SidewaysLr | WritingMode::HorizontalTb => rect.y,
        };
        let y = if self.flip_y() {
            self.inline_extent - (rect.x + rect.width)
        } else {
            rect.x
        };
        PhysicalRect::new(x, y, rect.height, rect.width)
    }

    fn point(&self, inline: f64, block: f64) -> (f64, f64) {
        (self.x_of(block), self.y_of(inline))
    }

    fn edge(&self, sides: SideEdges) -> SideEdges {
        let map = side_map(self.mode, self.direction);
        let mut out = SideEdges::default();
        for (transposed, physical) in [
            (sides.top, map.top),
            (sides.right, map.right),
            (sides.bottom, map.bottom),
            (sides.left, map.left),
        ] {
            match physical {
                "top" => out.top = transposed,
                "right" => out.right = transposed,
                "bottom" => out.bottom = transposed,
                _ => out.left = transposed,
            }
        }
        out
    }
}

fn physicalize(fragment: &mut Fragment, map: &AxisMap) {
    fragment.rect = map.rect(fragment.rect);
    fragment.border = map.edge(fragment.border);
    fragment.inline_content_box = None;
    for glyph in &mut fragment.glyphs {
        // Glyph advances run along the transposed inline axis. When that axis
        // is reflected, the glyph's physical inline origin follows the far
        // edge of its advance box, so the whole advance lands on the correct
        // physical side while the perpendicular baseline is unchanged.
        let inline = if map.flip_y() {
            glyph.x + glyph.advance
        } else {
            glyph.x
        };
        let (x, y) = map.point(inline, glyph.y);
        glyph.x = x;
        glyph.y = y;
    }
    for child in &mut fragment.children {
        physicalize(child, map);
    }
}

/// Converts the box-relative records a parent reads back to physical sides.
fn physicalize_records(laid: &mut LaidBox, map: &AxisMap) {
    for anchor in laid.static_anchors.values_mut() {
        // Partial anchors occur only in horizontal writing, where the inline
        // coordinate does not depend on the unknown block coordinate.
        let (x, y) = map.point(anchor.x, anchor.y.unwrap_or(0.0));
        anchor.x = x;
        anchor.y = anchor.y.map(|_| y);
    }
    for rect in laid.row_bounds.values_mut() {
        *rect = map.rect(*rect);
    }
    for rect in laid.inline_bounds.values_mut() {
        *rect = map.rect(*rect);
    }
}

#[derive(Clone)]
pub(crate) struct BoxMetrics {
    pub solved: SolvedInline,
    pub padding: Edges<f64>,
    pub content_height: Option<f64>,
    pub min_height: f64,
    pub max_height: Option<f64>,
}

pub(crate) struct FlowState {
    legend: Option<Box<PhysicalRect>>,
    /// Definite remaining height for the anonymous fieldset content box.
    fieldset_content_height: Option<f64>,
    pub children: Vec<Fragment>,
    pub floats: Vec<Fragment>,
    pub containers: Vec<LaidQueryContainer>,
    pub cursor: f64,
    pub pending: Collapse,
    pub exported_top: Option<Collapse>,
    pub break_token: Option<BreakToken>,
    pub line_split: Option<LineSplit>,
    pub placed_in_flow: bool,
    pub saw_clearance: bool,
    pub saw_line: bool,
    /// Hypothetical margin edges, relative to this box’s border edge.
    static_anchors: BTreeMap<Vec<usize>, StaticAnchor>,
    /// Explicit table-row border boxes. The path is relative to this box.
    row_bounds: BTreeMap<Vec<usize>, PhysicalRect>,
    /// Padding box of each relative inline, unioned across its line fragments.
    /// The path is relative to this box.
    inline_bounds: BTreeMap<Vec<usize>, PhysicalRect>,
    /// Width removed by `visibility: collapse` on table columns.
    pub collapsed_inline: f64,
    /// Out-of-flow subtrees this box and its descendants skipped.
    pub dropped_out_of_flow: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct StaticAnchor {
    pub(crate) x: f64,
    pub(crate) y: Option<f64>,
    pub(crate) ltr: bool,
    pub(crate) inline_align: f64,
    pub(crate) block_align: f64,
}

impl FlowState {
    fn new(cursor: f64) -> Self {
        Self {
            children: Vec::new(),
            floats: Vec::new(),
            containers: Vec::new(),
            cursor,
            legend: None,
            fieldset_content_height: None,
            pending: Collapse::zero(),
            exported_top: None,
            break_token: None,
            line_split: None,
            placed_in_flow: false,
            saw_clearance: false,
            saw_line: false,
            static_anchors: BTreeMap::new(),
            row_bounds: BTreeMap::new(),
            inline_bounds: BTreeMap::new(),
            collapsed_inline: 0.0,
            dropped_out_of_flow: 0,
        }
    }

    pub(crate) fn record_row_bound(&mut self, path: Vec<usize>, rect: PhysicalRect) {
        self.row_bounds.insert(path, rect);
    }

    pub(crate) fn record_aligned_static_anchor(
        &mut self,
        path: Vec<usize>,
        x: f64,
        y: f64,
        ltr: bool,
        inline_align: f64,
        block_align: f64,
    ) {
        self.static_anchors.insert(
            path,
            StaticAnchor {
                x,
                y: Some(y),
                ltr,
                inline_align,
                block_align,
            },
        );
    }

    /// Adopts a laid-out child's out-of-flow records under `prefix`.
    ///
    /// Static anchors, table-row border boxes, and relative-inline padding
    /// boxes are all relative to the child's border box, so they take the
    /// child's path prefix and the offset the child's box was placed at. The
    /// child's dropped-subtree count joins this box's count.
    pub(crate) fn adopt_laid_flow_records(
        &mut self,
        prefix: &[usize],
        laid: &mut LaidBox,
        dx: f64,
        dy: f64,
    ) {
        let prefix_path = |mut path: Vec<usize>| {
            for index in prefix.iter().rev() {
                path.insert(0, *index);
            }
            path
        };
        for (path, mut anchor) in std::mem::take(&mut laid.static_anchors) {
            anchor.x += dx;
            anchor.y = anchor.y.map(|y| y + dy);
            self.static_anchors.insert(prefix_path(path), anchor);
        }
        for (path, mut rect) in std::mem::take(&mut laid.row_bounds) {
            rect.x += dx;
            rect.y += dy;
            self.row_bounds.insert(prefix_path(path), rect);
        }
        for (path, mut rect) in std::mem::take(&mut laid.inline_bounds) {
            rect.x += dx;
            rect.y += dy;
            self.inline_bounds.insert(prefix_path(path), rect);
        }
        self.dropped_out_of_flow = self
            .dropped_out_of_flow
            .saturating_add(laid.dropped_out_of_flow);
    }
}

fn needs_intrinsic_size(spec: &Specified) -> bool {
    matches!(
        spec,
        Specified::MinContent | Specified::MaxContent | Specified::FitContent
    )
}

fn solve_box_intrinsics(
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    element: &ElementNode<'_>,
    shrink: bool,
) -> Result<(f64, f64), LayoutError> {
    if shrink
        || needs_intrinsic_size(&style.width)
        || needs_intrinsic_size(&style.min_width)
        || needs_intrinsic_size(&style.max_width)
    {
        // CSS Sizing 3 §4.1, §5.1 and Flexbox §9.9.1. The solver adds the outer
        // border and padding separately. Count each in-flow item exactly once.
        crate::flex::inline_intrinsic_cached(
            element,
            ctx.fonts,
            &ctx.inherited,
            Some(ctx.cache.as_ref()),
        )
    } else {
        Ok((0.0, 0.0))
    }
}

fn resolve_intrinsic_spec(
    spec: &Specified,
    min_content: f64,
    max_content: f64,
    available: f64,
) -> Option<f64> {
    match spec {
        Specified::MinContent => Some(min_content.max(0.0)),
        Specified::MaxContent => Some(max_content.max(0.0)),
        Specified::FitContent => Some(
            min_content
                .max(available)
                .min(max_content.max(min_content))
                .max(0.0),
        ),
        _ => None,
    }
}

fn transferred_width_from_height(
    style: &UsedStyle,
    width_spec: SpecifiedPx,
    content_height: Option<f64>,
    min_height: f64,
    max_height: Option<f64>,
    extra: f64,
    vertical_extra: f64,
) -> Option<f64> {
    // Spec: CSS Sizing 4 §5.1 — aspect-ratio transfers when the inline size is automatic
    // (including a percentage resolving as `auto` against an indefinite basis).
    if !matches!(width_spec, SpecifiedPx::Auto) {
        return None;
    }
    let ratio = style.aspect_ratio?;
    let raw_h = content_height?;
    let clamped_h = max_height.map_or(raw_h, |m| raw_h.min(m)).max(min_height);
    let transferred = match style.box_sizing {
        BoxSizing::BorderBox => ((clamped_h + vertical_extra) * ratio - extra).max(0.0),
        BoxSizing::ContentBox => (clamped_h * ratio).max(0.0),
    };
    Some(transferred)
}

fn apply_ratio_height(
    style: &UsedStyle,
    height_spec: SpecifiedPx,
    element: &ElementNode<'_>,
    solved: &SolvedInline,
    vertical_extra: f64,
    content_height: &mut Option<f64>,
    min_height: &mut f64,
) {
    // Spec: CSS 2.2 §10.5 & CSS Sizing 4 §5.1 — a percentage height against an indefinite
    // containing block behaves as `auto`, so preferred `aspect-ratio` still transfers
    // from the definite inline size (e.g. `<svg width="100%" height="100%" viewBox="...">`).
    if content_height.is_some() || !matches!(height_spec, SpecifiedPx::Auto) {
        return;
    }
    let Some(ratio) = style.aspect_ratio else {
        return;
    };
    let preferred_h = match style.box_sizing {
        BoxSizing::BorderBox => (solved.border_box / ratio - vertical_extra).max(0.0),
        BoxSizing::ContentBox => (solved.content / ratio).max(0.0),
    };
    if element.children.is_empty() || style.overflow != OverflowAxes::Visible {
        *content_height = Some(preferred_h);
    } else {
        *min_height = min_height.max(preferred_h);
    }
}

/// Spec: CSS 2.2 §10.1 & §10.5 — the root element's containing block is the
/// initial containing block (the viewport), so percentage block sizes on the
/// root resolve against viewport height even when the outer block constraint
/// is indefinite. `height: auto` remains content-sized.
fn percentage_block_basis(ctx: &BlockContext<'_>, element: &ElementNode<'_>) -> Option<f64> {
    ctx.constraint.percentage_block_basis.or_else(|| {
        (ctx.role == Role::Root)
            .then_some(element.style.viewport_height)
            .flatten()
            .filter(|h| h.is_finite() && *h > 0.0)
    })
}

fn resolve_padding_edges(style: &UsedStyle, basis: f64) -> Edges<f64> {
    let font = style.font_size;
    let root = style.root_font_size;
    Edges {
        top: padding_px(&style.padding.top, font, root, basis),
        right: padding_px(&style.padding.right, font, root, basis),
        bottom: padding_px(&style.padding.bottom, font, root, basis),
        left: padding_px(&style.padding.left, font, root, basis),
    }
}

/// Resolves a CSS sizing bound (`min-*`/`max-*`) into content-box pixels,
/// honoring `box-sizing: border-box` (CSS Box Sizing 3 §3).
fn resolve_content_bound(
    spec: &Specified,
    style: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
) -> Option<f64> {
    let px = resolve_specified(spec, style.font_size, style.root_font_size, basis);
    content_width_spec(px, style.box_sizing, extra)
}

fn solve_box(
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    element: &ElementNode<'_>,
) -> Result<BoxMetrics, LayoutError> {
    let basis = ctx.constraint.percentage_inline_basis;
    let font = style.font_size;
    let root = style.root_font_size;
    let padding = resolve_padding_edges(style, basis);
    let extra = style.border.horizontal() + padding.horizontal();
    let vertical_extra = style.border.vertical() + padding.vertical();
    let block_basis = percentage_block_basis(ctx, element);
    let height_spec = resolve_specified(&style.height, font, root, block_basis);
    let mut content_height = ctx
        .forced_content_height
        .map(|height| height.max(0.0))
        .or_else(|| content_width_spec(height_spec, style.box_sizing, vertical_extra));
    let mut min_height =
        resolve_content_bound(&style.min_height, style, block_basis, vertical_extra).unwrap_or(0.0);
    let max_height = resolve_content_bound(&style.max_height, style, block_basis, vertical_extra);
    let margin_left = margin_px(&style.margin.left, font, root, basis);
    let margin_right = margin_px(&style.margin.right, font, root, basis);
    let specified = resolve_specified(&style.width, font, root, Some(basis));
    let mut width = content_width_spec(specified, style.box_sizing, extra).or_else(|| {
        transferred_width_from_height(
            style,
            specified,
            content_height,
            min_height,
            max_height,
            extra,
            vertical_extra,
        )
    });
    // Table shrink-to-fit is owned by `table::assign_auto_width`, not float intrinsics.
    let shrinks = matches!(ctx.role, Role::Float | Role::Atomic);
    let shrink = shrinks && width.is_none() && style.display != Display::Table;
    let (min_content, max_content) = solve_box_intrinsics(style, ctx, element, shrink)?;
    let available_intrinsic = (ctx.constraint.available_inline
        - margin_left.unwrap_or(0.0)
        - margin_right.unwrap_or(0.0)
        - extra)
        .max(0.0);
    if width.is_none() {
        width = resolve_intrinsic_spec(&style.width, min_content, max_content, available_intrinsic);
    }
    let min_width = resolve_intrinsic_spec(
        &style.min_width,
        min_content,
        max_content,
        available_intrinsic,
    )
    .unwrap_or_else(|| {
        resolve_content_bound(&style.min_width, style, Some(basis), extra).unwrap_or(0.0)
    });
    let max_width = resolve_intrinsic_spec(
        &style.max_width,
        min_content,
        max_content,
        available_intrinsic,
    )
    .or_else(|| resolve_content_bound(&style.max_width, style, Some(basis), extra));
    // Spec: CSS 2.2 §10.3.3 — over-constrained horizontal margins depend on the
    // *containing block's* `direction`, not the element's own `direction`.
    let cb_ltr = if ctx.role == Role::Root {
        style.direction == ae_text::BaseDirection::Ltr
    } else {
        ctx.inherited.direction == ae_text::BaseDirection::Ltr
    };
    let mut solved = solve_inline(&InlineSolve {
        containing: ctx.constraint.available_inline,
        width,
        margin_left,
        margin_right,
        extra,
        min_width,
        max_width,
        min_content,
        max_content,
        shrink,
        float_box: matches!(ctx.role, Role::Float | Role::Atomic),
        ltr: cb_ltr,
    });
    if let Some(content) = ctx.forced_content_width {
        solved.content = content.max(0.0);
        solved.border_box = solved.content + extra;
    }
    apply_ratio_height(
        style,
        height_spec,
        element,
        &solved,
        vertical_extra,
        &mut content_height,
        &mut min_height,
    );
    Ok(BoxMetrics {
        solved,
        padding,
        content_height,
        min_height,
        max_height,
    })
}

fn top_inset(style: &UsedStyle, metrics: &BoxMetrics, first: bool) -> f64 {
    let border = if first { style.border.top } else { 0.0 };
    let padding = if first { metrics.padding.top } else { 0.0 };
    border + padding
}

fn layout_block_container(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if let Some(columns) =
        crate::multicol::used_columns(env.style, element.style, env.metrics.solved.content)?
    {
        return crate::multicol::layout(element, env, state, &columns);
    }
    if element_is_ifc(element, &env.ctx.inherited)? {
        layout_as_ifc(element, env, exclusions, state)
    } else {
        layout_grouped(element, env, exclusions, state)
    }
}

/// One column box inside a multicol container.
///
/// The fragmentainer, when set, is a content-box block size. It is stored in
/// the same border-box coordinate space as [`FlowState::cursor`].
pub(crate) struct ColumnRequest<'a> {
    pub content_width: f64,
    pub fragmentainer: Option<f64>,
    pub resume: Option<&'a BreakToken>,
    pub content_start: f64,
}

pub(crate) fn layout_column(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    request: &ColumnRequest<'_>,
) -> Result<FlowState, LayoutError> {
    let content_width = request.content_width.max(0.0);
    let fragmentainer = request
        .fragmentainer
        .map(|height| request.content_start + height.max(0.0));
    let constraint = ConstraintSpace {
        available_inline: content_width,
        available_block: env.metrics.content_height,
        percentage_inline_basis: content_width,
        percentage_block_basis: env.child_height_basis(),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: fragmentainer,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let ctx = BlockContext {
        fonts: env.ctx.fonts,
        constraint: &constraint,
        role: env.ctx.role,
        resume: request.resume,
        inherited: env.ctx.inherited,
        forced_content_width: None,
        forced_content_height: None,
        fixed_viewport_adjust: env.ctx.fixed_viewport_adjust,
        adopted: env.ctx.adopted.clone(),
        cache: Rc::clone(&env.ctx.cache),
        shape_axes: env.ctx.shape_axes,
    };
    let mut metrics = env.metrics.clone();
    metrics.solved.content = content_width;
    let extra = env.style.border.horizontal() + metrics.padding.horizontal();
    metrics.solved.border_box = metrics.solved.content + extra;
    let column_env = BoxEnv {
        ctx: &ctx,
        style: env.style,
        metrics: &metrics,
        bfc_origin: (0.0, 0.0),
    };
    let mut state = FlowState::new(request.content_start);
    let mut exclusions = ExclusionSpace::new();
    if element_is_ifc(element, &ctx.inherited)? {
        layout_as_ifc(element, &column_env, &mut exclusions, &mut state)?;
    } else {
        layout_grouped(element, &column_env, &mut exclusions, &mut state)?;
    }
    Ok(state)
}

pub(crate) fn column_block_size(state: &FlowState, start: f64) -> f64 {
    let flow = (state.cursor - start + state.pending.size()).max(0.0);
    let floats = state
        .floats
        .iter()
        .map(|fragment| (fragment.rect.y + fragment.rect.height - start).max(0.0))
        .fold(0.0, f64::max);
    flow.max(floats)
}

pub(crate) fn adopt_column(outer: &mut FlowState, mut column: FlowState, dx: f64) {
    for fragment in &mut column.children {
        shift_fragment(fragment, dx, 0.0);
    }
    for fragment in &mut column.floats {
        shift_fragment(fragment, dx, 0.0);
    }
    outer.children.append(&mut column.children);
    outer.floats.append(&mut column.floats);
    outer.containers.append(&mut column.containers);
    outer.placed_in_flow |= column.placed_in_flow;
    outer.saw_line |= column.saw_line;
    outer.saw_clearance |= column.saw_clearance;
    for (path, mut anchor) in column.static_anchors {
        anchor.x += dx;
        outer.static_anchors.insert(path, anchor);
    }
    for (path, mut rect) in column.row_bounds {
        rect.x += dx;
        outer.row_bounds.insert(path, rect);
    }
    for (path, mut rect) in column.inline_bounds {
        rect.x += dx;
        outer.inline_bounds.insert(path, rect);
    }
    outer.dropped_out_of_flow = outer
        .dropped_out_of_flow
        .saturating_add(column.dropped_out_of_flow);
}

fn element_is_ifc(element: &ElementNode<'_>, inherited: &Inherited) -> Result<bool, LayoutError> {
    for child in &element.children {
        if is_in_flow_block(child, inherited)? {
            return Ok(false);
        }
        // Spec: CSS 2.2 §9.2.1.1 — an in-flow block nested inside an inline
        // descendant still forces the split, so the container is not an
        // inline formatting context either. Atomic inlines (and floats and
        // out-of-flow boxes) establish opaque boxes and are not traversed.
        if let Node::Element(inline) = child {
            let used = resolve(inline.style, inherited)?;
            if used.display == Display::Inline
                && inline_contains_block(inline, &inherited.child(&used))?
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether `node` flattens to any in-flow block-level box through inline-level,
/// non-atomic descendants (CSS 2.2 §9.2.1.1 block-in-inline content).
fn inline_contains_block(
    node: &ElementNode<'_>,
    inherited: &Inherited,
) -> Result<bool, LayoutError> {
    for child in &node.children {
        let Node::Element(element) = child else {
            continue;
        };
        let used = resolve(element.style, inherited)?;
        if used.display == Display::None
            || used.position.is_out_of_flow()
            || used.float_side.is_some()
        {
            continue;
        }
        if is_block_level(used.display) {
            return Ok(true);
        }
        if used.display == Display::Inline
            && inline_contains_block(element, &inherited.child(&used))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_in_flow_block(node: &Node<'_>, inherited: &Inherited) -> Result<bool, LayoutError> {
    let Node::Element(element) = node else {
        return Ok(false);
    };
    let used = resolve(element.style, inherited)?;
    if used.display == Display::None || used.position.is_out_of_flow() || used.float_side.is_some()
    {
        return Ok(false);
    }
    Ok(is_block_level(used.display))
}

fn layout_as_ifc(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let items = inline_items(
        element,
        &env.ctx.inherited,
        env.ctx.fonts,
        env.metrics.solved.content,
    )?;
    note_ifc_static_absolutes(element, &items, env, exclusions, state)?;
    layout_run(
        &items,
        env,
        exclusions,
        state,
        element.first_line,
        element.style,
    )
}

fn layout_run(
    items: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
    first_line: Option<&ComputedStyle>,
    first_line_origin: &ComputedStyle,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let line_constraint = ConstraintSpace {
        available_inline: metrics.solved.content,
        available_block: metrics.content_height,
        percentage_inline_basis: metrics.solved.content,
        percentage_block_basis: env.child_height_basis(),
        bfc_inline_offset: env.bfc_origin.0,
        bfc_block_offset: env.bfc_origin.1,
        ..*ctx.constraint
    };
    let line_ctx = LineContext {
        block: style,
        constraint: &line_constraint,
        fonts: ctx.fonts,
        inherited: &ctx.inherited,
        content_width: metrics.solved.content,
        content_x: style.border.left + metrics.padding.left,
        content_y: state.cursor,
        first_line,
        first_line_origin: Some(first_line_origin),
        cache: Some(Rc::clone(&ctx.cache)),
        shape_axes: ctx.shape_axes,
    };
    let lines = inline::layout_lines(items, &line_ctx, exclusions, line_resume(ctx.resume))?;
    if !lines.lines.is_empty() {
        state.saw_line = true;
        state.placed_in_flow = true;
    }
    let placed = lines.lines.len();
    let break_token = lines.break_token;
    state.children.extend(lines.lines);
    state.floats.extend(lines.floats);
    for (path, rect) in lines.inline_bounds {
        state.inline_bounds.insert(path, rect);
    }
    for (path, rect) in lines.row_bounds {
        state.row_bounds.insert(path, rect);
    }
    for (path, anchor) in lines.atomic_static_anchors {
        state.static_anchors.insert(path, anchor);
    }
    state.dropped_out_of_flow = state
        .dropped_out_of_flow
        .saturating_add(lines.dropped_out_of_flow);
    if env.style.direction == ae_text::BaseDirection::Ltr {
        for (path, x, y) in lines.static_marks {
            state.static_anchors.insert(
                path,
                StaticAnchor {
                    x,
                    y: Some(y),
                    ltr: true,
                    inline_align: 0.0,
                    block_align: 0.0,
                },
            );
        }
    }
    state.cursor = lines.end_y;
    if let Some(token) = break_token.as_ref() {
        state.line_split = Some(line_split(items, &line_ctx, exclusions, placed, token)?);
    }
    state.break_token = break_token.map(|token| BreakToken::Block {
        child_index: items.first().map_or(0, |item| item.origin),
        inner: Some(Box::new(token)),
    });
    Ok(())
}

/// Counts the lines a break leaves for later fragments.
///
/// Spec: CSS Fragmentation 3 §3.3. The remainder is laid out with the same
/// inline content and exclusions but without a fragmentainer limit, so the count
/// is the block's own line total after the break.
fn line_split(
    items: &[InlineItem<'_>],
    ctx: &LineContext<'_>,
    exclusions: &ExclusionSpace,
    placed: usize,
    token: &BreakToken,
) -> Result<LineSplit, LayoutError> {
    let unbounded = ConstraintSpace {
        fragmentainer_block_size: None,
        ..*ctx.constraint
    };
    let rest_ctx = LineContext {
        block: ctx.block,
        constraint: &unbounded,
        fonts: ctx.fonts,
        inherited: ctx.inherited,
        content_width: ctx.content_width,
        content_x: ctx.content_x,
        content_y: ctx.content_y,
        first_line: ctx.first_line,
        first_line_origin: ctx.first_line_origin,
        cache: ctx.cache.clone(),
        shape_axes: ctx.shape_axes,
    };
    let mut probe = exclusions.clone();
    let rest = inline::layout_lines(items, &rest_ctx, &mut probe, Some(token))?;
    Ok(LineSplit {
        placed,
        remaining: rest.lines.len(),
    })
}

pub(crate) struct BoxEnv<'a> {
    pub ctx: &'a BlockContext<'a>,
    pub style: &'a UsedStyle,
    pub metrics: &'a BoxMetrics,
    pub bfc_origin: (f64, f64),
}

impl BoxEnv<'_> {
    /// Spec: CSS 2.2 §9.2.1.1, §10.1, §10.5 and §10.7. An in-flow
    /// percentage height uses its containing block's definite content
    /// height. Only anonymous wrappers pass the enclosing basis through.
    pub(crate) fn child_height_basis(&self) -> Option<f64> {
        child_height_basis_of(self.ctx, self.metrics)
    }
}

fn child_height_basis_of(ctx: &BlockContext<'_>, metrics: &BoxMetrics) -> Option<f64> {
    if ctx.role == Role::Anonymous {
        return ctx.constraint.percentage_block_basis;
    }
    let height = metrics.content_height?;
    let capped = metrics.max_height.map_or(height, |max| height.min(max));
    Some(capped.max(metrics.min_height))
}

/// WHATWG HTML §15.3.12. A rendered legend establishes its own formatting
/// context and uses fit-content sizing against the fieldset's inner width.
/// Its margin box and the block-start border share a single allocation.
fn place_rendered_legend(
    legend: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let inherited = env.ctx.inherited.child(env.style);
    let mut laid = layout_in_context(legend, env, &inherited, Role::Atomic, None, None)?;
    let top = laid.margin_top.size();
    let height = top + laid.fragment.rect.height + laid.margin_bottom.size();
    let allocated = height.max(env.style.border.top);
    let used = resolve(legend.style, &inherited)?;
    let inset = legend_inline_inset(legend, &used, env, laid.fragment.rect.width)?;
    let x = env.style.border.left + env.metrics.padding.left + inset;
    let y = top + (allocated - height) * 0.5;
    state.legend = Some(Box::new(PhysicalRect::new(
        x,
        0.0,
        laid.fragment.rect.width,
        allocated,
    )));
    state.cursor += allocated - env.style.border.top;
    state.placed_in_flow = true;
    shift_fragment(&mut laid.fragment, x, y);
    for container in &mut laid.containers {
        container.path.insert(0, 0);
    }
    state.containers.append(&mut laid.containers);
    state.dropped_out_of_flow = state
        .dropped_out_of_flow
        .saturating_add(laid.dropped_out_of_flow);
    state.children.push(laid.fragment);
    Ok(())
}

/// Spec: WHATWG HTML §15.3.12 and CSS 2.2 §10.3.3. Atomic sizing
/// computes the fit-content width. Position that box as a normal block,
/// resolving margins against the fieldset's direction and inline size.
fn legend_inline_inset(
    legend: &ElementNode<'_>,
    used: &UsedStyle,
    env: &BoxEnv<'_>,
    width: f64,
) -> Result<f64, LayoutError> {
    let basis = env.metrics.solved.content;
    let margin = |value| margin_px(value, used.font_size, used.root_font_size, basis);
    let left = margin(&used.margin.left);
    let right = margin(&used.margin.right);
    let start = left.unwrap_or(0.0);
    let free = basis - width - start - right.unwrap_or(0.0);
    let rtl = env.style.direction == ae_text::BaseDirection::Rtl;
    let offset = if free > 0.0 && (left.is_none() || right.is_none()) {
        match (left, right) {
            (None, None) => free * 0.5,
            (None, Some(_)) => free,
            _ => 0.0,
        }
    } else {
        let align_right =
            match crate::used::keyword_of(legend.style, "justify-self", "auto")?.as_str() {
                "center" => return Ok(start + free * 0.5),
                "left" => false,
                "right" => true,
                "end" | "flex-end" => !rtl,
                _ => rtl,
            };
        if align_right { free } else { 0.0 }
    };
    Ok(start + offset)
}

fn layout_grouped(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let mut skip_until = resume_index(ctx.resume);
    let mut run: Vec<InlineItem<'_>> = Vec::new();
    let mut run_has_inline = false;
    for (index, child) in element.children.iter().enumerate() {
        if index < skip_until {
            continue;
        }
        if index == 0
            && element.name == "fieldset"
            && let Node::Element(legend) = child
            && legend.name == "legend"
        {
            place_rendered_legend(legend, env, state)?;
            continue;
        }
        match classify(child, &ctx.inherited, &ctx.cache)? {
            ChildKind::Skip => {
                note_grouped_static(child, index, element, &run, env, exclusions, state)?;
            }
            ChildKind::Float(node) => {
                run.push(InlineItem::new(index, InlineBody::Float(node)));
            }
            ChildKind::Inline(node) => {
                // Spec: CSS 2.2 §9.2.1.1 — an inline that flattens to in-flow
                // blocks splits around them: leading/trailing inline content
                // joins the open line run while each block child flushes the
                // run and places as a block sibling.
                let node_used =
                    resolve_cached(node.style, &ctx.inherited, Some(ctx.cache.as_ref()))?;
                if node_used.display == Display::Inline
                    && inline_contains_block(node, &ctx.inherited.child(&node_used))?
                {
                    let mut flow = MixedInlineFlow {
                        element,
                        env,
                        exclusions,
                        state,
                        run: &mut run,
                        run_has_inline: &mut run_has_inline,
                    };
                    push_mixed_inline(node, index, &[index], &mut flow, &[])?;
                    if state.break_token.is_some() {
                        break;
                    }
                } else {
                    run_has_inline = true;
                    push_inline(
                        node,
                        index,
                        &ctx.inherited,
                        &mut run,
                        &[index],
                        &InlineEmit {
                            fonts: ctx.fonts,
                            basis: env.metrics.solved.content,
                            ancestors: &[],
                            effect_groups: &[],
                        },
                    )?;
                }
            }
            ChildKind::Text(text) => {
                run_has_inline = true;
                run.push(InlineItem::new(
                    index,
                    InlineBody::Text {
                        text,
                        style: element.style,
                        inherited: ctx.inherited,
                        node: element.node,
                    },
                ));
            }
            ChildKind::Block(node) => {
                flush_run(element, env, exclusions, state, &mut run, run_has_inline)?;
                run_has_inline = false;
                if state.break_token.is_some() {
                    break;
                }
                // CSS 2.2 §17.2.1. This parent is a block container, so an in-flow
                // table-internal box and its consecutive siblings share one anonymous
                // table. `display: none` and out-of-flow boxes are not in that
                // sequence. The root, floats, and flex or grid items blockify first.
                if is_misparented_table(node, &ctx.inherited, &ctx.cache)? {
                    skip_until = place_anonymous_table_run(element, index, env, exclusions, state)?;
                } else {
                    // HTML §15.3.12. Only the fieldset content box receives
                    // the remaining block size. Its children then resolve
                    // percentage heights and flex alignment against it.
                    if element.name == "fieldset" && node.node.is_none() && node.name.is_empty() {
                        let spill = state.legend.as_ref().map_or(0.0, |legend| {
                            (legend.height - env.style.border.top).max(0.0)
                        });
                        state.fieldset_content_height = env
                            .child_height_basis()
                            .map(|height| (height - spill).max(0.0));
                    }
                    place_block_child(node, index, Some(index), env, exclusions, state)?;
                    state.fieldset_content_height = None;
                }
                if state.break_token.is_some() {
                    break;
                }
            }
        }
    }
    flush_run(element, env, exclusions, state, &mut run, run_has_inline)
}

struct TableRun<'a> {
    nodes: Vec<&'a ElementNode<'a>>,
    skipped: Vec<usize>,
    end: usize,
}

fn is_misparented_table(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    cache: &LayoutCache,
) -> Result<bool, LayoutError> {
    let used = cache.resolve_fontless(element.style, inherited)?;
    Ok(is_table_internal(used.display))
}

/// Consecutive in-flow table-internal siblings starting at `start`.
///
/// `display: none` and out-of-flow boxes stay out of the anonymous table.
/// A float, text node, or other element ends the run.
fn collect_table_run<'a>(
    element: &'a ElementNode<'a>,
    start: usize,
    inherited: &Inherited,
) -> Result<TableRun<'a>, LayoutError> {
    let mut nodes = Vec::new();
    let mut skipped = Vec::new();
    let mut end = start;
    while end < element.children.len() {
        match &element.children[end] {
            Node::Text(_) => break,
            Node::Element(child) => {
                let used = resolve(child.style, inherited)?;
                if used.display == Display::None {
                    end += 1;
                    continue;
                }
                if used.position.is_out_of_flow() {
                    skipped.push(end);
                    end += 1;
                    continue;
                }
                if used.float_side.is_some() || !is_table_internal(used.display) {
                    break;
                }
                nodes.push(child);
                end += 1;
            }
        }
    }
    Ok(TableRun {
        nodes,
        skipped,
        end,
    })
}

fn place_anonymous_table_run(
    element: &ElementNode<'_>,
    index: usize,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<usize, LayoutError> {
    let run = collect_table_run(element, index, &env.ctx.inherited)?;
    for skipped in &run.skipped {
        note_grouped_static(
            &element.children[*skipped],
            *skipped,
            element,
            &[],
            env,
            exclusions,
            state,
        )?;
    }
    let table_style = anonymous_table_style(element.style);
    let table = ElementNode {
        name: "",
        style: &table_style,
        node: None,
        first_line: None,
        marker: None,
        children: run
            .nodes
            .iter()
            .copied()
            .map(|node| Node::Element(node.clone()))
            .collect(),
    };
    place_block_child(&table, index, None, env, exclusions, state)?;
    Ok(run.end)
}

enum ChildKind<'a> {
    Skip,
    Block(&'a ElementNode<'a>),
    Float(&'a ElementNode<'a>),
    Inline(&'a ElementNode<'a>),
    Text(&'a str),
}

fn classify<'a>(
    node: &'a Node<'a>,
    inherited: &Inherited,
    cache: &LayoutCache,
) -> Result<ChildKind<'a>, LayoutError> {
    match node {
        Node::Text(text) => Ok(ChildKind::Text(text)),
        Node::Element(element) => {
            let used = cache.resolve_fontless(element.style, inherited)?;
            if used.display == Display::None || used.position.is_out_of_flow() {
                return Ok(ChildKind::Skip);
            }
            if used.float_side.is_some() {
                return Ok(ChildKind::Float(element));
            }
            match used.display {
                Display::None => Ok(ChildKind::Skip),
                Display::Block
                | Display::FlowRoot
                | Display::Flex
                | Display::Grid
                | Display::Table
                | Display::BlockMath
                | Display::TableRow
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableCell
                | Display::TableCaption
                | Display::TableColumn
                | Display::TableColumnGroup => Ok(ChildKind::Block(element)),
                Display::Inline
                | Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::InlineTable
                | Display::Math
                | Display::Ruby
                | Display::RubyBase
                | Display::RubyText
                | Display::RubyBaseContainer
                | Display::RubyTextContainer => Ok(ChildKind::Inline(element)),
            }
        }
    }
}

struct InlineEmit<'a> {
    fonts: &'a FontSet,
    basis: f64,
    ancestors: &'a [RelEdge],
    /// Grouping inline ancestors already entered, outer to inner.
    effect_groups: &'a [NodeSlot],
}

/// Whether this inline's opacity or filter must group a descendant float.
///
/// Spec: CSS Color 3 §3.2 and CSS Filter Effects 1 §2. A value paint cannot
/// represent still groups, because paint suppresses the descendants of a box
/// with that value rather than painting them ungrouped.
fn inline_effect_group(style: &ComputedStyle) -> bool {
    opacity_groups(style.get("opacity")) || filter_groups(style.get("filter"))
}

fn opacity_groups(value: Option<&PropertyValue>) -> bool {
    match value {
        Some(PropertyValue::Number(value)) if value.is_finite() => value.clamp(0.0, 1.0) < 1.0,
        Some(PropertyValue::Percentage(value)) if value.is_finite() => {
            (value / 100.0).clamp(0.0, 1.0) < 1.0
        }
        Some(_) => true,
        None => false,
    }
}

fn filter_groups(value: Option<&PropertyValue>) -> bool {
    match value {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("none"),
        Some(_) => true,
    }
}

/// Whether a non-replaced inline declares a visible `background-color` that
/// must paint behind nested inline elements and `::before`/`::after` text
/// (CSS Backgrounds 3 §3.2, CSS Pseudo-Elements 4 §2.2).
fn inline_has_background(style: &ComputedStyle) -> bool {
    match style.get("background-color") {
        Some(PropertyValue::Color(rgba)) => rgba.a > 0.0,
        Some(PropertyValue::DynamicColor(_)) => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("currentcolor"),
        _ => false,
    }
}

fn inline_has_border(used: &UsedStyle) -> bool {
    used.border.top > 0.0
        || used.border.right > 0.0
        || used.border.bottom > 0.0
        || used.border.left > 0.0
}

#[allow(clippy::too_many_lines)]
fn push_inline<'a>(
    element: &'a ElementNode<'a>,
    origin: usize,
    inherited: &Inherited,
    items: &mut Vec<InlineItem<'a>>,
    path: &[usize],
    emit: &InlineEmit<'_>,
) -> Result<(), LayoutError> {
    let used = resolve(element.style, inherited)?;
    if used.display == Display::None {
        return Ok(());
    }
    if used.position.is_out_of_flow() {
        if static_position_inline_level(element.style, used.display) {
            items.push(InlineItem::new(
                origin,
                InlineBody::StaticMark {
                    path: path.to_vec(),
                },
            ));
        }
        return Ok(());
    }
    if used.position == Position::Sticky
        && !is_block_level(used.display)
        && !is_atomic_inline(used.display)
    {
        return Err(LayoutError::unsupported("position", "sticky"));
    }
    if used.float_side.is_some() {
        let mut item = InlineItem::new(origin, InlineBody::Float(element));
        item.effect_groups = emit.effect_groups.to_vec();
        items.push(item);
        return Ok(());
    }
    if used.display == Display::Ruby {
        let mut item = InlineItem::new(
            origin,
            InlineBody::Ruby {
                element,
                inherited: *inherited,
            },
        );
        item.edges.extend_from_slice(emit.ancestors);
        item.effect_groups = emit.effect_groups.to_vec();
        items.push(item);
        return Ok(());
    }
    if is_atomic_inline(used.display) {
        // An out-of-flow descendant whose in-flow ancestors are empty has its
        // hypothetical inline position at this atomic box's position. The atomic
        // is opaque to the inline item stream, so record that position here
        // rather than incorrectly treating the missing anchor as zero.
        let atomic_inherited = inherited.child(&used);
        scan_atomic_static_marks(element, &atomic_inherited, origin, items, path, false)?;
        let mut item = InlineItem::new(
            origin,
            InlineBody::Atomic {
                element,
                inherited: *inherited,
                path: path.to_vec(),
            },
        );
        item.edges.extend_from_slice(emit.ancestors);
        item.effect_groups = emit.effect_groups.to_vec();
        items.push(item);
        return Ok(());
    }
    if is_block_level(used.display) {
        return Err(LayoutError::unsupported("display", "block"));
    }
    let next = inherited.child(&used);
    if element.name.eq_ignore_ascii_case("br") {
        push_forced_break(element, origin, next, items);
        return Ok(());
    }
    let mut edges = emit.ancestors.to_vec();
    let is_relative = used.position == Position::Relative;
    let track_edges = is_relative || has_inline_box_edges(&used, emit.basis);
    if track_edges {
        edges.push(rel_edge(path, is_relative, &used, emit.fonts, emit.basis));
    }
    let mut groups = emit.effect_groups.to_vec();
    let is_effect_group = inline_effect_group(element.style);
    if is_effect_group && let Some(slot) = element.node {
        groups.push(slot);
    }
    let mut nested_groups = groups.clone();
    if !is_effect_group
        && (inline_has_background(element.style) || inline_has_border(&used))
        && let Some(slot) = element.node
    {
        nested_groups.push(slot);
    }
    let before = items.len();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) => {
                let mut item = InlineItem::new(
                    origin,
                    InlineBody::Text {
                        text,
                        style: element.style,
                        inherited: next,
                        node: element.node,
                    },
                );
                item.edges.clone_from(&edges);
                item.effect_groups.clone_from(&groups);
                items.push(item);
            }
            Node::Element(nested) => {
                let mut child_path = path.to_vec();
                child_path.push(index);
                push_inline(
                    nested,
                    origin,
                    &next,
                    items,
                    &child_path,
                    &InlineEmit {
                        fonts: emit.fonts,
                        basis: emit.basis,
                        ancestors: &edges,
                        effect_groups: &nested_groups,
                    },
                )?;
            }
        }
    }
    if track_edges {
        stamp_rel_ends(items, before, origin, path, &edges);
    }
    Ok(())
}

/// Records inline static positions for eligible out-of-flow descendants at the
/// start of an otherwise empty atomic inline subtree.
///
/// Returns whether the scanned subtree has in-flow content. Once preceding
/// content exists, the descendant's hypothetical inline position depends on
/// that content and is left unrecorded rather than approximated. Nested atomic
/// inlines are opaque for the same reason; their own layout is responsible for
/// any positions inside them.
fn scan_atomic_static_marks<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    origin: usize,
    items: &mut Vec<InlineItem<'a>>,
    prefix: &[usize],
    mut blocked: bool,
) -> Result<bool, LayoutError> {
    let mut has_content = false;
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) => {
                if !text.trim().is_empty() {
                    has_content = true;
                    blocked = true;
                }
            }
            Node::Element(nested) => {
                let mut path = prefix.to_vec();
                path.push(index);
                let used = resolve(nested.style, inherited)?;
                if used.display == Display::None {
                    continue;
                }
                if used.position.is_out_of_flow() {
                    if !blocked && static_position_inline_level(nested.style, used.display) {
                        items.push(InlineItem::new(origin, InlineBody::StaticMark { path }));
                    }
                    continue;
                }
                let nested_has_content = if is_atomic_inline(used.display) {
                    true
                } else {
                    let next = inherited.child(&used);
                    scan_atomic_static_marks(nested, &next, origin, items, &path, blocked)?
                };
                if nested_has_content {
                    has_content = true;
                    blocked = true;
                }
            }
        }
    }
    Ok(has_content)
}

/// A `br` is a line break. It is a void element, so its children are not boxes.
///
/// Spec: WHATWG HTML (the `br` element). The caller has already handled
/// `display` values other than a non-atomic inline.
fn push_forced_break<'a>(
    element: &'a ElementNode<'a>,
    origin: usize,
    inherited: Inherited,
    items: &mut Vec<InlineItem<'a>>,
) {
    items.push(InlineItem::new(
        origin,
        InlineBody::Break { element, inherited },
    ));
}

/// Collects the in-flow inline items below one element.
///
/// Used by ruby layout, which lays out its base and annotation subtrees
/// separately before composing them into one box.
pub(crate) fn collect_inline_items<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    items: &mut Vec<InlineItem<'a>>,
    fonts: &FontSet,
    basis: f64,
) -> Result<(), LayoutError> {
    let origin = items.len();
    let emit = InlineEmit {
        fonts,
        basis,
        ancestors: &[],
        effect_groups: &[],
    };
    push_inline(element, origin, inherited, items, &[], &emit)
}

/// Whether a non-replaced inline needs edge tracking for horizontal margins,
/// borders, or padding (CSS 2.2 §8.4, §8.5.1, §8.5.3).
fn has_inline_box_edges(used: &UsedStyle, basis: f64) -> bool {
    let left_m = margin_px(
        &used.margin.left,
        used.font_size,
        used.root_font_size,
        basis,
    )
    .unwrap_or(0.0);
    let right_m = margin_px(
        &used.margin.right,
        used.font_size,
        used.root_font_size,
        basis,
    )
    .unwrap_or(0.0);
    let left_p = padding_px(
        &used.padding.left,
        used.font_size,
        used.root_font_size,
        basis,
    );
    let right_p = padding_px(
        &used.padding.right,
        used.font_size,
        used.root_font_size,
        basis,
    );
    left_m != 0.0
        || right_m != 0.0
        || left_p != 0.0
        || right_p != 0.0
        || used.border.left != 0.0
        || used.border.right != 0.0
}

fn rel_edge(
    path: &[usize],
    relative: bool,
    used: &UsedStyle,
    fonts: &FontSet,
    basis: f64,
) -> RelEdge {
    let (ascent, descent) = inline_font_box(fonts, used);
    let margin_left = margin_px(
        &used.margin.left,
        used.font_size,
        used.root_font_size,
        basis,
    )
    .unwrap_or(0.0);
    let margin_right = margin_px(
        &used.margin.right,
        used.font_size,
        used.root_font_size,
        basis,
    )
    .unwrap_or(0.0);
    let pad_left = padding_px(
        &used.padding.left,
        used.font_size,
        used.root_font_size,
        basis,
    );
    let pad_right = padding_px(
        &used.padding.right,
        used.font_size,
        used.root_font_size,
        basis,
    );
    RelEdge {
        path: path.to_vec(),
        relative,
        left: margin_left + used.border.left + pad_left,
        right: margin_right + used.border.right + pad_right,
        span: inline::EdgeSpan::None,
        rtl: used.direction == ae_text::BaseDirection::Rtl,
        margin_left,
        pad_left,
        pad_right,
        pad_top: padding_px(
            &used.padding.top,
            used.font_size,
            used.root_font_size,
            basis,
        ),
        pad_bottom: padding_px(
            &used.padding.bottom,
            used.font_size,
            used.root_font_size,
            basis,
        ),
        border_left: used.border.left,
        ascent,
        descent,
    }
}

fn stamp_rel_ends(
    items: &mut Vec<InlineItem<'_>>,
    before: usize,
    origin: usize,
    path: &[usize],
    edges: &[RelEdge],
) {
    let only_static_marks = items[before..]
        .iter()
        .all(|item| matches!(item.body, InlineBody::StaticMark { .. }));
    if before >= items.len() || only_static_marks {
        let mut marker_edges = edges.to_vec();
        if let Some(edge) = marker_edges.iter_mut().find(|edge| edge.path == path) {
            edge.span.mark_start();
            edge.span.mark_end();
        }
        items.push(InlineItem {
            origin,
            edges: marker_edges,
            effect_groups: Vec::new(),
            body: InlineBody::Marker,
        });
        return;
    }
    if let Some(edge) = items[before..]
        .iter_mut()
        .find_map(|item| item.edges.iter_mut().find(|edge| edge.path == path))
    {
        edge.span.mark_start();
    }
    if let Some(edge) = items[before..]
        .iter_mut()
        .rev()
        .find_map(|item| item.edges.iter_mut().find(|edge| edge.path == path))
    {
        edge.span.mark_end();
    }
}

fn inline_font_box(fonts: &FontSet, used: &UsedStyle) -> (f64, f64) {
    let index = fonts.match_family(&used.font).unwrap_or(0);
    let Some(face) = fonts.get(index) else {
        return (used.font_size * 0.8, used.font_size * 0.2);
    };
    let (ascent, descent, _) = face.line_box();
    (
        face.scale_px(ascent, used.font_size),
        face.scale_px(descent.abs(), used.font_size),
    )
}

fn union_fragment_rects(acc: &mut Option<PhysicalRect>, frags: &[Fragment]) {
    for frag in frags {
        let rect = frag.rect;
        *acc = Some(match *acc {
            None => rect,
            Some(prev) => {
                let x = prev.x.min(rect.x);
                let y = prev.y.min(rect.y);
                let right = (prev.x + prev.width).max(rect.x + rect.width);
                let bottom = (prev.y + prev.height).max(rect.y + rect.height);
                PhysicalRect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
            }
        });
    }
}

fn record_new_fragments(
    track: bool,
    acc: &mut Option<PhysicalRect>,
    state: &FlowState,
    before: usize,
) {
    if track {
        union_fragment_rects(acc, &state.children[before..]);
    }
}

struct MixedInlineFlow<'a, 'b> {
    element: &'b ElementNode<'b>,
    env: &'b BoxEnv<'b>,
    exclusions: &'b mut ExclusionSpace,
    state: &'b mut FlowState,
    run: &'b mut Vec<InlineItem<'a>>,
    run_has_inline: &'b mut bool,
}

impl MixedInlineFlow<'_, '_> {
    fn flush(
        &mut self,
        track_relative: bool,
        rel_bounds: &mut Option<PhysicalRect>,
    ) -> Result<(), LayoutError> {
        let before = self.state.children.len();
        flush_run(
            self.element,
            self.env,
            self.exclusions,
            self.state,
            self.run,
            *self.run_has_inline,
        )?;
        *self.run_has_inline = false;
        record_new_fragments(track_relative, rel_bounds, self.state, before);
        Ok(())
    }
}

/// Flattens an inline element that contains in-flow block-level boxes.
///
/// Spec: CSS 2.2 §9.2.1.1 — leading and trailing inline content joins the open
/// line run (keeping the inline's own style on every item, like split inline
/// fragments), while each block child flushes the run and places as a block
/// sibling of the surrounding flow. Table-internal boxes inside an inline keep
/// the previous explicit refusal: only plain block-level children split.
fn push_mixed_inline<'a>(
    node: &'a ElementNode<'a>,
    origin: usize,
    path: &[usize],
    flow: &mut MixedInlineFlow<'a, '_>,
    parent_groups: &[NodeSlot],
) -> Result<(), LayoutError> {
    let node_used = resolve_cached(
        node.style,
        &flow.env.ctx.inherited,
        Some(flow.env.ctx.cache.as_ref()),
    )?;
    let inherited = flow.env.ctx.inherited.child(&node_used);
    let mut groups = parent_groups.to_vec();
    if inline_effect_group(node.style)
        && let Some(slot) = node.node
    {
        groups.push(slot);
    }
    let emit = InlineEmit {
        fonts: flow.env.ctx.fonts,
        basis: flow.env.metrics.solved.content,
        ancestors: &[],
        effect_groups: &groups,
    };
    let track_relative = node_used.position == Position::Relative;
    let mut rel_bounds: Option<PhysicalRect> = None;
    for (child_index, child) in node.children.iter().enumerate() {
        let mut child_path = path.to_vec();
        child_path.push(child_index);
        match child {
            Node::Text(text) => {
                *flow.run_has_inline = true;
                let mut item = InlineItem::new(
                    origin,
                    InlineBody::Text {
                        text,
                        style: node.style,
                        inherited,
                        node: node.node,
                    },
                );
                item.effect_groups.clone_from(&groups);
                flow.run.push(item);
            }
            Node::Element(nested) => {
                let used =
                    resolve_cached(nested.style, &inherited, Some(flow.env.ctx.cache.as_ref()))?;
                if used.display == Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                if used.float_side.is_some()
                    || used.display == Display::Ruby
                    || is_atomic_inline(used.display)
                {
                    *flow.run_has_inline = true;
                    push_inline(nested, origin, &inherited, flow.run, &child_path, &emit)?;
                } else if is_block_level(used.display) {
                    if is_table_internal(used.display) {
                        return Err(LayoutError::unsupported("display", "block"));
                    }
                    flow.flush(track_relative, &mut rel_bounds)?;
                    if flow.state.break_token.is_some() {
                        break;
                    }
                    let before = flow.state.children.len();
                    place_block_child(
                        nested,
                        origin,
                        Some(origin),
                        flow.env,
                        flow.exclusions,
                        flow.state,
                    )?;
                    record_new_fragments(track_relative, &mut rel_bounds, flow.state, before);
                    if flow.state.break_token.is_some() {
                        break;
                    }
                } else if inline_contains_block(nested, &inherited.child(&used))? {
                    let before = flow.state.children.len();
                    push_mixed_inline(nested, origin, &child_path, flow, &groups)?;
                    record_new_fragments(track_relative, &mut rel_bounds, flow.state, before);
                    if flow.state.break_token.is_some() {
                        break;
                    }
                } else {
                    *flow.run_has_inline = true;
                    push_inline(nested, origin, &inherited, flow.run, &child_path, &emit)?;
                }
            }
        }
    }
    if track_relative {
        if *flow.run_has_inline {
            flow.flush(true, &mut rel_bounds)?;
        }
        if let Some(rect) = rel_bounds {
            flow.state.inline_bounds.insert(path.to_vec(), rect);
        }
    }
    Ok(())
}

fn flush_run(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
    run: &mut Vec<InlineItem<'_>>,
    has_inline: bool,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let bfc_origin = env.bfc_origin;
    if run.is_empty() || state.break_token.is_some() {
        return Ok(());
    }
    if !has_inline {
        let floats = std::mem::take(run);
        for item in floats {
            let InlineBody::Float(node) = item.body else {
                continue;
            };
            place_float_at(node, ctx, style, metrics, exclusions, bfc_origin, state)?;
        }
        return Ok(());
    }
    let laid = layout_anonymous_run(element, run, env, exclusions, state)?;
    run.clear();
    adopt_child(laid, None, Clear::None, env, exclusions, state);
    Ok(())
}

/// Reuse the flattened run and its original inline paths. Reconstructing
/// children from the origin index would put an entire mixed inline back
/// into the anonymous block and repeat the same split indefinitely.
fn layout_anonymous_run(
    parent: &ElementNode<'_>,
    run: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &FlowState,
) -> Result<LaidBox, LayoutError> {
    let anon_style = anonymous_style(parent.style);
    let anon = ElementNode {
        name: "",
        style: &anon_style,
        node: parent.node,
        first_line: None,
        marker: None,
        children: Vec::new(),
    };
    layout_child(&anon, env, exclusions, state, Some(run), None)
}

fn place_block_child(
    element: &ElementNode<'_>,
    index: usize,
    path_index: Option<usize>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let child_inherited = ctx.inherited.child(env.style);
    let used = resolve_cached(element.style, &child_inherited, Some(ctx.cache.as_ref()))?;
    if should_break_before(element, &child_inherited, state, ctx, &used)? {
        break_before(state, index, None);
        return Ok(());
    }
    let inner = (resume_index(ctx.resume) == index)
        .then(|| inner_resume(ctx.resume))
        .flatten();
    let snapshot = exclusions.clone();
    let (mut laid, bfc_override) =
        layout_block_child_box(element, &used, env, exclusions, state, inner)?;
    let at_start = !state.placed_in_flow && state.children.is_empty();
    if laid.break_token.is_some() {
        match fragmentation_plan(&laid, &used, at_start) {
            // Spec: CSS Fragmentation 3 §3.2, §3.3, and §4.4. The box either keeps
            // itself out of this fragment or leaves a line to the next one.
            Some(Plan::Defer) => {
                *exclusions = snapshot;
                break_before(state, index, inner);
                return Ok(());
            }
            Some(Plan::PullLines(keep)) => {
                let after_original = exclusions.clone();
                *exclusions = snapshot.clone();
                if let Some(limit) = laid.fragment.line_block_end(keep) {
                    let retried =
                        layout_child_in(element, env, exclusions, state, None, inner, Some(limit))?;
                    let pulled = retried.line_split.is_some_and(|split| {
                        split.placed <= keep && split.remaining >= used.widows
                    });
                    if pulled && retried.break_token.is_some() {
                        laid = retried;
                    } else {
                        *exclusions = after_original;
                    }
                } else {
                    *exclusions = after_original;
                }
            }
            None => {}
        }
    }
    if let Some(limit) = ctx.constraint.fragmentainer_block_size {
        let end =
            state.cursor + state.pending.adjoin(laid.margin_top).size() + laid.fragment.rect.height;
        if !at_start && end > limit + EPS && laid.break_token.is_none() {
            *exclusions = snapshot;
            break_before(state, index, inner);
            return Ok(());
        }
    }
    let child_token = laid.break_token.clone();
    // Clearance is ordered in the block formatting context: floats generated
    // inside this child are following boxes, not preceding floats, so they must
    // not introduce clearance for their own containing block. The child still
    // mutates `exclusions` for its later siblings.
    adopt_child_at(
        laid,
        path_index,
        used.clear,
        env,
        &snapshot,
        state,
        bfc_override,
    );
    if let Some(token) = child_token {
        state.break_token = Some(propagate_child_break_token(
            token,
            element.children.len(),
            index,
        ));
    } else if used.break_after == BreakMode::Forced
        && ctx.constraint.fragmentainer_block_size.is_some()
    {
        // CSS Break 3: a forced break-after ends this fragmentainer after the box.
        state.break_token = Some(BreakToken::Block {
            child_index: index.saturating_add(1),
            inner: None,
        });
    }
    Ok(())
}

fn layout_block_child_box(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &FlowState,
    inner: Option<&BreakToken>,
) -> Result<(LaidBox, Option<(f64, f64)>), LayoutError> {
    let (mut laid, bfc_override) = if !exclusions.is_empty()
        && establishes_bfc(used, Role::InFlow)
        && inner.is_none()
        && env.ctx.constraint.fragmentainer_block_size.is_none()
    {
        layout_bfc_avoiding_floats(element, used, env, exclusions, state)?
    } else {
        (
            layout_child(element, env, exclusions, state, None, inner)?,
            None,
        )
    };
    if inner.is_some() {
        // Spec: CSS Fragmentation 3 §5.2 and §5.4. A continuation is sliced at the
        // break: the margin above the break is truncated instead of repeating at
        // the top of the new fragmentainer.
        laid.margin_top = Collapse::zero();
    }
    Ok((laid, bfc_override))
}

/// Spec: CSS Fragmentation 3 §3.1 and §3.1.1 (child to parent propagation).
/// A forced break at the end of the child's own content belongs after the
/// child, so the parent resumes with the child's next sibling.
fn propagate_child_break_token(token: BreakToken, child_count: usize, index: usize) -> BreakToken {
    let at_content_end = matches!(
        &token,
        BreakToken::Block {
            child_index,
            inner: None,
        } if *child_index >= child_count
    );
    if at_content_end {
        BreakToken::Block {
            child_index: index.saturating_add(1),
            inner: None,
        }
    } else {
        BreakToken::Block {
            child_index: index,
            inner: Some(Box::new(token)),
        }
    }
}

/// Spec: CSS 2.2 §9.5. An in-flow box that establishes a new block formatting
/// context must not overlap the margin box of any float in the enclosing BFC.
/// Narrow the box to fit beside floats when space permits, or move it down
/// below floats until its border box fits without overlap.
fn layout_bfc_avoiding_floats(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &FlowState,
) -> Result<(LaidBox, Option<(f64, f64)>), LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let bfc_origin = env.bfc_origin;
    let content_left = bfc_origin.0 + style.border.left + metrics.padding.left;
    let content_right = content_left + metrics.solved.content;
    let own_margin_top = Collapse::from_margin(
        margin_px(
            &used.margin.top,
            used.font_size,
            used.root_font_size,
            metrics.solved.content,
        )
        .unwrap_or(0.0),
    );
    let collapse_top =
        !establishes_bfc(style, ctx.role) && style.border.top <= EPS && metrics.padding.top <= EPS;
    let hypothetical = state.cursor + state.pending.adjoin(own_margin_top).size();
    let clear_limit = exclusions.clear_limit(used.clear);
    let separated = used.clear != Clear::None
        && clear_limit > EPS
        && bfc_origin.1 + hypothetical + EPS < clear_limit;
    let initial_border_y = if !state.placed_in_flow && collapse_top && !separated {
        state.cursor
    } else if separated {
        (state.cursor + state.pending.size() + own_margin_top.size())
            .max(clear_limit - bfc_origin.1)
    } else {
        hypothetical
    };
    let mut y_bfc = bfc_origin.1 + initial_border_y;
    let max_steps = exclusions.len().saturating_add(2);
    for _ in 0..max_steps {
        let (band_left, band_right) =
            exclusions.band_unclamped(y_bfc, 1.0, content_left, content_right);
        if band_left > band_right + EPS {
            if let Some(next) = exclusions.next_bottom(y_bfc) {
                y_bfc = next;
                continue;
            }
            break;
        }
        let avail_inline = (band_right - band_left).max(0.0);
        let constraint = ConstraintSpace {
            available_inline: avail_inline,
            available_block: metrics.content_height,
            percentage_inline_basis: metrics.solved.content,
            percentage_block_basis: env.child_height_basis(),
            bfc_inline_offset: band_left,
            bfc_block_offset: y_bfc,
            fragmentainer_block_size: None,
            scroll_inline: 0.0,
            scroll_block: 0.0,
        };
        let mut child_ctx = BlockContext::with_cache(
            ctx.fonts,
            &constraint,
            Role::InFlow,
            None,
            ctx.inherited.child(style),
            Rc::clone(&ctx.cache),
        );
        child_ctx.forced_content_height = state.fieldset_content_height;
        child_ctx.shape_axes = ctx.shape_axes;
        let mut fresh = ExclusionSpace::new();
        let laid = layout_block(element, &child_ctx, &mut fresh)?;
        let box_w = laid.fragment.rect.width;
        let box_h = laid.fragment.rect.height;
        let (full_left, full_right) =
            exclusions.band_unclamped(y_bfc, box_h.max(1.0), content_left, content_right);
        let fits = full_left <= full_right + EPS && full_right - full_left >= box_w - EPS;
        if fits {
            let x_in_content = (full_left - content_left) + laid.margin_left;
            let y_in_parent = y_bfc - bfc_origin.1;
            return Ok((laid, Some((x_in_content, y_in_parent))));
        }
        if let Some(next) = exclusions.next_bottom(y_bfc) {
            y_bfc = next;
        } else {
            let x_in_content = (full_left - content_left).max(0.0) + laid.margin_left;
            let y_in_parent = y_bfc - bfc_origin.1;
            return Ok((laid, Some((x_in_content, y_in_parent))));
        }
    }
    let mut fresh = ExclusionSpace::new();
    let laid = layout_child(element, env, &mut fresh, state, None, None)?;
    let margin_left = laid.margin_left;
    let y_in_parent = y_bfc - bfc_origin.1;
    Ok((laid, Some((margin_left, y_in_parent))))
}

/// Ends the current fragment before `child_index`.
///
/// `resume` keeps a partially placed child's own resume point, so a deferred box
/// does not restart from its first child.
fn break_before(state: &mut FlowState, child_index: usize, resume: Option<&BreakToken>) {
    state.break_token = Some(BreakToken::Block {
        child_index,
        inner: resume.cloned().map(Box::new),
    });
}

/// What fragmentation does with a child that broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Keep the whole box for the next fragmentainer.
    Defer,
    /// Place at most this many lines before the break.
    PullLines(usize),
}

/// Decides whether `orphans`, `widows`, or `break-inside: avoid` move a break.
///
/// Spec: CSS Fragmentation 3 §3.2 and §4.4 rule 4 (`break-inside: avoid`),
/// §3.3 and §4.4 rule 3 (`orphans`, `widows`). A block with fewer lines than
/// either minimum keeps all its lines together (§3.3). `at_start` is true when
/// nothing was placed in this fragmentainer yet: moving the box then cannot gain
/// space, and §4.4 requires at least some content per fragmentainer, so a break
/// is accepted.
fn fragmentation_plan(laid: &LaidBox, used: &UsedStyle, at_start: bool) -> Option<Plan> {
    if !at_start && used.break_inside == BreakMode::Avoid {
        return Some(Plan::Defer);
    }
    let split = laid.line_split?;
    let total = split.placed + split.remaining;
    if total == 0 {
        return None;
    }
    let orphans = used.orphans.min(total);
    let widows = used.widows.min(total);
    if !at_start && split.placed < orphans {
        return Some(Plan::Defer);
    }
    if split.remaining < widows {
        let keep = total - widows;
        if keep < orphans {
            return (!at_start).then_some(Plan::Defer);
        }
        if keep < split.placed {
            return Some(Plan::PullLines(keep));
        }
    }
    None
}

fn should_break_before(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    state: &FlowState,
    ctx: &BlockContext<'_>,
    used: &UsedStyle,
) -> Result<bool, LayoutError> {
    let Some(limit) = ctx.constraint.fragmentainer_block_size else {
        return Ok(false);
    };
    let at_start = !state.placed_in_flow && state.children.is_empty();
    if at_start {
        return Ok(false);
    }
    if used.break_before == BreakMode::Forced
        || starts_with_forced_break(element, inherited, used, &ctx.cache)?
    {
        return Ok(true);
    }
    let Some(height) = metrics_border_height(used, ctx) else {
        return Ok(false);
    };
    let end = state.cursor + state.pending.size() + height;
    Ok(used.break_inside == BreakMode::Avoid && end > limit + EPS)
}

/// Whether a forced break sits before this box's first in-flow content.
///
/// Spec: CSS Fragmentation 3 §3.1.1 (child to parent break propagation). A forced
/// break before the first child of a block ends the fragmentainer before the block
/// itself, so wrapping boxes do not swallow the break.
fn starts_with_forced_break(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    cache: &LayoutCache,
) -> Result<bool, LayoutError> {
    if used.break_before == BreakMode::Forced {
        return Ok(true);
    }
    let child_inherited = inherited.child(used);
    let Some(first) = first_in_flow_block(element, &child_inherited, cache)? else {
        return Ok(false);
    };
    let first_used = cache.resolve_fontless(first.style, &child_inherited)?;
    starts_with_forced_break(first, &child_inherited, &first_used, cache)
}

/// The first child that starts this box's block content, if any.
///
/// Floats, out-of-flow boxes, and inline content start the content themselves, so
/// a break inside a later block sibling does not propagate through them.
fn first_in_flow_block<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    cache: &LayoutCache,
) -> Result<Option<&'a ElementNode<'a>>, LayoutError> {
    for child in &element.children {
        match classify(child, inherited, cache)? {
            ChildKind::Skip => {}
            ChildKind::Block(node) => return Ok(Some(node)),
            ChildKind::Float(_) | ChildKind::Inline(_) | ChildKind::Text(_) => return Ok(None),
        }
    }
    Ok(None)
}

fn metrics_border_height(used: &UsedStyle, ctx: &BlockContext<'_>) -> Option<f64> {
    let font = used.font_size;
    let root = used.root_font_size;
    let basis = ctx.constraint.percentage_block_basis;
    let spec = resolve_specified(&used.height, font, root, basis);
    let padding = padding_px(
        &used.padding.top,
        font,
        root,
        ctx.constraint.percentage_inline_basis,
    ) + padding_px(
        &used.padding.bottom,
        font,
        root,
        ctx.constraint.percentage_inline_basis,
    );
    content_width_spec(spec, used.box_sizing, used.border.vertical() + padding)
        .map(|content| content + used.border.vertical() + padding)
}

fn place_float_at(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    exclusions: &mut ExclusionSpace,
    bfc_origin: (f64, f64),
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let content_left = bfc_origin.0 + style.border.left + metrics.padding.left;
    let child_inherited = ctx.inherited.child(style);
    let place = FloatPlace {
        fonts: ctx.fonts,
        inherited: &child_inherited,
        cb_width: metrics.solved.content,
        percentage_block: child_height_basis_of(ctx, metrics),
        content_left,
        content_right: content_left + metrics.solved.content,
        y0: bfc_origin.1 + state.cursor,
        cache: Some(Rc::clone(&ctx.cache)),
        shape_axes: ctx.shape_axes,
    };
    state
        .floats
        .push(place_floated(element, &place, exclusions)?);
    Ok(())
}

fn layout_child(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &FlowState,
    run: Option<&[InlineItem<'_>]>,
    resume: Option<&BreakToken>,
) -> Result<LaidBox, LayoutError> {
    let fragmentainer = env
        .ctx
        .constraint
        .fragmentainer_block_size
        .map(|limit| (limit - state.cursor).max(0.0));
    layout_child_in(element, env, exclusions, state, run, resume, fragmentainer)
}

/// Lays out one child with an explicit fragmentainer limit in its own border-box
/// space.
///
/// The `widows` rule re-runs a child with a limit at an earlier line so the next
/// fragmentainer keeps enough lines (CSS Fragmentation 3 §3.3).
fn layout_child_in(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &FlowState,
    run: Option<&[InlineItem<'_>]>,
    resume: Option<&BreakToken>,
    fragmentainer: Option<f64>,
) -> Result<LaidBox, LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let bfc_origin = env.bfc_origin;
    let child_inherited = ctx.inherited.child(style);
    let child_used = if run.is_none() {
        Some(
            ctx.cache
                .resolve_fontless(element.style, &child_inherited)?,
        )
    } else {
        None
    };
    let collapse_top =
        !establishes_bfc(style, ctx.role) && style.border.top <= EPS && metrics.padding.top <= EPS;
    let own_top = child_used.as_ref().map_or(Collapse::zero(), |used| {
        Collapse::from_margin(
            margin_px(
                &used.margin.top,
                used.font_size,
                used.root_font_size,
                metrics.solved.content,
            )
            .unwrap_or(0.0),
        )
    });
    let mut bfc_block_y = if !state.placed_in_flow && collapse_top {
        state.cursor
    } else {
        state.cursor + state.pending.adjoin(own_top).size()
    };
    if let Some(used) = child_used.as_ref() {
        // Line fitting and float placement inside the child use absolute BFC
        // coordinates. Clearance is decided from the floats that precede the
        // child, so apply that final border-edge position before laying out
        // the child rather than letting its lines probe the hypothetical
        // position and then shifting their fragments afterwards.
        let clear_limit = exclusions.clear_limit(used.clear);
        if used.clear != Clear::None
            && clear_limit > EPS
            && bfc_origin.1 + bfc_block_y + EPS < clear_limit
        {
            let mut cleared = state.cursor + state.pending.size() + own_top.size();
            let cleared_bfc = bfc_origin.1 + cleared;
            if cleared_bfc < clear_limit {
                cleared += clear_limit - cleared_bfc;
            }
            bfc_block_y = cleared;
        }
    }
    let constraint = ConstraintSpace {
        available_inline: metrics.solved.content,
        available_block: metrics.content_height,
        percentage_inline_basis: metrics.solved.content,
        percentage_block_basis: env.child_height_basis(),
        bfc_inline_offset: bfc_origin.0 + style.border.left + metrics.padding.left,
        bfc_block_offset: bfc_origin.1 + bfc_block_y,
        fragmentainer_block_size: fragmentainer,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let role = if run.is_some() {
        Role::Anonymous
    } else {
        Role::InFlow
    };
    let mut child_ctx = BlockContext::with_cache(
        ctx.fonts,
        &constraint,
        role,
        resume,
        child_inherited,
        Rc::clone(&ctx.cache),
    );
    child_ctx.forced_content_height = state.fieldset_content_height;
    child_ctx.shape_axes = ctx.shape_axes;
    let Some(used) = child_used else {
        return layout_block_contents(element, &child_ctx, exclusions, run);
    };
    if establishes_bfc(&used, Role::InFlow) {
        let mut fresh = ExclusionSpace::new();
        layout_block(element, &child_ctx, &mut fresh)
    } else {
        layout_non_bfc_child_aligned(
            element,
            &used,
            env,
            exclusions,
            state,
            &constraint,
            role,
            resume,
            collapse_top,
            bfc_block_y,
            &child_ctx,
        )
    }
}

/// Lays out an in-flow non-BFC child and keeps shared-BFC floats and exclusions
/// aligned when descendant top margins collapse out of the child (CSS 2.2 §8.3.1 & §9.5).
#[allow(clippy::too_many_arguments)]
fn layout_non_bfc_child_aligned(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &FlowState,
    constraint: &ConstraintSpace,
    role: Role,
    resume: Option<&BreakToken>,
    collapse_top: bool,
    bfc_block_y: f64,
    child_ctx: &BlockContext<'_>,
) -> Result<LaidBox, LayoutError> {
    let exclusions_before = exclusions.len();
    let clear_limit = exclusions.clear_limit(used.clear);
    let mut laid = layout_block(element, child_ctx, exclusions)?;
    let adjacent = state.pending.adjoin(laid.margin_top);
    let hypothetical = state.cursor + adjacent.size();
    let separated = used.clear != Clear::None
        && clear_limit > EPS
        && env.bfc_origin.1 + hypothetical + EPS < clear_limit;
    let actual_border_y = if laid.through && !separated {
        if !state.placed_in_flow && collapse_top {
            state.cursor
        } else {
            hypothetical
        }
    } else if laid.through {
        clear_limit - env.bfc_origin.1
    } else if !state.placed_in_flow && collapse_top && !separated {
        state.cursor
    } else if separated {
        (state.cursor + state.pending.size() + laid.margin_top.size())
            .max(clear_limit - env.bfc_origin.1)
    } else {
        hypothetical
    };
    let dy = actual_border_y - bfc_block_y;
    if dy.abs() > EPS {
        if exclusions_before == 0 {
            if !laid.floats.is_empty() || exclusions.len() > exclusions_before {
                for float in &mut laid.floats {
                    shift_fragment(float, 0.0, dy);
                }
                exclusions.shift_block_from(exclusions_before, dy);
            }
        } else if !laid.through {
            exclusions.truncate(exclusions_before);
            let retry_constraint = ConstraintSpace {
                bfc_block_offset: env.bfc_origin.1 + actual_border_y,
                ..*constraint
            };
            let mut retry_ctx = BlockContext::with_cache(
                env.ctx.fonts,
                &retry_constraint,
                role,
                resume,
                env.ctx.inherited.child(env.style),
                Rc::clone(&env.ctx.cache),
            );
            retry_ctx.forced_content_height = state.fieldset_content_height;
            retry_ctx.shape_axes = env.ctx.shape_axes;
            laid = layout_block(element, &retry_ctx, exclusions)?;
        }
    }
    Ok(laid)
}

fn adopt_child(
    laid: LaidBox,
    child_index: Option<usize>,
    clear: crate::exclusion::Clear,
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) {
    adopt_child_at(laid, child_index, clear, env, exclusions, state, None);
}

fn adopt_child_at(
    mut laid: LaidBox,
    child_index: Option<usize>,
    clear: crate::exclusion::Clear,
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
    bfc_override: Option<(f64, f64)>,
) {
    if let Some(index) = child_index {
        for container in &mut laid.containers {
            container.path.insert(0, index);
        }
    }
    state.containers.append(&mut laid.containers);
    let style = env.style;
    let metrics = env.metrics;
    let role = env.ctx.role;
    let bfc_y = env.bfc_origin.1;
    let collapse_top =
        !establishes_bfc(style, role) && style.border.top <= EPS && metrics.padding.top <= EPS;
    let mut border_y = flow_border_y(state, &laid, clear, collapse_top, style, bfc_y, exclusions);
    let mut x = style.border.left + metrics.padding.left + laid.margin_left;
    if let Some((x_in_content, min_y)) = bfc_override {
        x = style.border.left + metrics.padding.left + x_in_content;
        if min_y > border_y + EPS {
            border_y = min_y;
            state.cursor = border_y + laid.fragment.rect.height;
        }
    }
    // An anonymous run keeps the flattened items' own paths, which are already
    // relative to this box, so it adopts without a prefix.
    let prefix: &[usize] = match &child_index {
        Some(index) => std::slice::from_ref(index),
        None => &[],
    };
    state.adopt_laid_flow_records(prefix, &mut laid, x, border_y);
    shift_fragment(&mut laid.fragment, x, border_y);
    state.floats.extend(laid.floats);
    state.children.push(laid.fragment);
}

/// Places a child's border edge in the parent's block flow.
///
/// Spec: CSS 2.2 §8.3.1 (adjoining margins, collapse-through boxes, and the
/// position of a collapsing-through box's border edge) and §9.5.2 (clearance).
///
/// A box collapses through when its top and bottom margins are adjoining and it
/// has no border, padding, min-height, or in-flow content, and does not
/// establish a new block formatting context. Its border edge is placed as if it
/// had a non-zero bottom border, while all the adjoining margins still join one
/// collapsed margin for the following content.
fn flow_border_y(
    state: &mut FlowState,
    laid: &LaidBox,
    clear: crate::exclusion::Clear,
    can_top: bool,
    style: &UsedStyle,
    bfc_y: f64,
    exclusions: &ExclusionSpace,
) -> f64 {
    let own_top = Collapse::from_margin(margin_or_zero(&style.margin.top, style));
    let limit = exclusions.clear_limit(clear);
    let adjacent = state.pending.adjoin(laid.margin_top);
    let hypothetical = state.cursor + adjacent.size();
    // Spec: CSS 2.2 §9.5.2. Clearance is introduced when the hypothetical top
    // border edge is not past the floats this box clears. `clear_limit` is zero
    // when no float on that side ends below the BFC origin, so a negative
    // margin alone must not be mistaken for clearance.
    let separated =
        clear != crate::exclusion::Clear::None && limit > EPS && bfc_y + hypothetical + EPS < limit;
    if laid.through && !separated {
        if !state.placed_in_flow && can_top {
            // The whole collapsed margin joins the parent's top margin, so the
            // border edge coincides with the parent's border edge.
            let base = state.exported_top.unwrap_or(own_top);
            state.exported_top = Some(
                base.adjoin(state.pending)
                    .adjoin(laid.margin_top)
                    .adjoin(laid.margin_bottom),
            );
            state.pending = Collapse::zero();
            return state.cursor;
        }
        state.pending = adjacent.adjoin(laid.margin_bottom);
        return hypothetical;
    }
    if laid.through {
        // Spec: CSS 2.2 §8.3.1: with clearance the top and bottom margins are
        // still adjoining, but the resulting margin does not collapse with the
        // box's bottom margin below the border edge. Clearance separates the
        // preceding margins, so the box's own top margin is all that sits above
        // the border edge.
        state.saw_clearance = true;
        state.placed_in_flow = true;
        let border = limit - bfc_y;
        state.cursor = border - laid.margin_top.size();
        state.pending = laid.margin_top.adjoin(laid.margin_bottom);
        return border;
    }
    let border_y = if !state.placed_in_flow && can_top && !separated {
        let base = state.exported_top.unwrap_or(own_top);
        state.exported_top = Some(base.adjoin(state.pending).adjoin(laid.margin_top));
        state.pending = Collapse::zero();
        state.cursor
    } else if separated {
        // Spec: CSS 2.2 §9.5.2. Clearance separates the top margin from the
        // previous margin strut and moves the border edge past the floats.
        state.cursor += state.pending.size();
        state.pending = Collapse::zero();
        let mut border = state.cursor + laid.margin_top.size();
        let bfc_border = bfc_y + border;
        if bfc_border < limit {
            border += limit - bfc_border;
        }
        state.saw_clearance = true;
        border
    } else {
        hypothetical
    };
    state.placed_in_flow = true;
    state.cursor = border_y + laid.fragment.rect.height;
    state.pending = laid.margin_bottom;
    border_y
}

fn apply_forced_inline(style: &UsedStyle, ctx: &BlockContext<'_>, metrics: &mut BoxMetrics) {
    let Some(content) = ctx.forced_content_width else {
        return;
    };
    let content = content.max(0.0);
    let extra = style.border.horizontal() + metrics.padding.horizontal();
    metrics.solved.content = content;
    metrics.solved.border_box = content + extra;
}

fn finish_box(
    env: &BoxEnv<'_>,
    element: &ElementNode<'_>,
    is_bfc: bool,
    exclusions: &ExclusionSpace,
    mut state: FlowState,
) -> Result<LaidBox, LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let (font, root) = (style.font_size, style.root_font_size);
    let basis = ctx.constraint.percentage_inline_basis;
    let margin_top =
        Collapse::from_margin(margin_px(&style.margin.top, font, root, basis).unwrap_or(0.0));
    let margin_bottom =
        Collapse::from_margin(margin_px(&style.margin.bottom, font, root, basis).unwrap_or(0.0));
    let first = ctx.resume.is_none();
    let can_bottom = !is_bfc
        && metrics.content_height.is_none()
        && style.border.bottom <= EPS
        && metrics.padding.bottom <= EPS
        && metrics.min_height <= EPS
        && state.break_token.is_none();
    let (exported_bottom, flow_bottom) = if can_bottom {
        (margin_bottom.adjoin(state.pending), state.cursor)
    } else {
        (margin_bottom, state.cursor + state.pending.size())
    };
    let border_height = border_box_height(
        style,
        metrics,
        exclusions,
        flow_bottom,
        first,
        &state,
        is_bfc,
    );
    // Spec: CSS 2.2 §8.3.1. A box collapses through when its top and bottom
    // margins are adjoining: zero (or auto) computed height, zero min-height, no
    // border or padding, no in-flow content, and no clearance. A box that
    // establishes a new block formatting context is excluded, so its own
    // margins never join.
    let through = !is_bfc
        && !state.placed_in_flow
        && !state.saw_line
        && !state.saw_clearance
        && metrics.content_height.is_none_or(|height| height <= EPS)
        && style.border.vertical() <= EPS
        && metrics.padding.vertical() <= EPS
        && metrics.min_height <= EPS;
    // A collapsing-through box reports its own top and bottom margins
    // separately: the parent needs them apart to place clearance and to join
    // them with the margins of following content.
    let exported_top = if through {
        margin_top.adjoin(state.pending)
    } else {
        state.exported_top.unwrap_or(margin_top)
    };
    let kind = fragment_kind(style, ctx.role);
    if is_bfc {
        state.children.append(&mut state.floats);
    }
    let border_height = if through { 0.0 } else { border_height };
    place_absolutes(element, env, border_height, first, &mut state)?;
    let border_width = (metrics.solved.border_box - state.collapsed_inline).max(0.0);
    // An anonymous block wraps inline content but generates no element box, so
    // it never claims the slot it carries for its text runs' identity.
    let node = (ctx.role != Role::Anonymous)
        .then_some(element.node)
        .flatten();
    let mut fragment = Fragment::new(
        kind,
        PhysicalRect::new(0.0, 0.0, border_width, border_height),
        node,
    );
    if node.is_some() {
        fragment.box_pseudo = element.style.box_pseudo;
    }
    fragment.children = state.children;
    fragment.legend = state.legend;
    record_sticky(&mut fragment, style, ctx);
    let (dx, dy) = relative_shift(
        style,
        ctx.constraint.percentage_inline_basis,
        ctx.constraint.percentage_block_basis,
    );
    shift_fragment(&mut fragment, dx, dy);
    record_query_container(
        env,
        fragment.rect.height,
        first,
        state.break_token.is_some(),
        through,
        &mut state.containers,
    );
    let mut floats = if is_bfc { Vec::new() } else { state.floats };
    claim_float_paint_group(&mut floats, style, is_bfc, element.node);
    Ok(LaidBox {
        fragment,
        margin_top: exported_top,
        margin_bottom: exported_bottom,
        margin_left: metrics.solved.margin_left,
        margin_right: metrics.solved.margin_right,
        through,
        floats,
        break_token: state.break_token,
        line_split: state.line_split,
        containers: state.containers,
        static_anchors: if style.position == Position::Static && ctx.role != Role::Root {
            state.static_anchors
        } else {
            BTreeMap::new()
        },
        row_bounds: state.row_bounds,
        inline_bounds: state.inline_bounds,
        dropped_out_of_flow: state.dropped_out_of_flow,
    })
}

/// Assigns hoisted float fragments to this positioned ancestor's paint layer.
///
/// Spec: CSS 2.2 Appendix E step 8 — a relative or sticky box paints as a
/// positioned layer, so floats that originated inside it and were hoisted out
/// for layout keep painting in that layer rather than in the root float phase.
fn claim_float_paint_group(
    floats: &mut [Fragment],
    style: &UsedStyle,
    is_bfc: bool,
    owner: Option<ae_base::NodeSlot>,
) {
    if is_bfc || !matches!(style.position, Position::Relative | Position::Sticky) {
        return;
    }
    let Some(owner) = owner else {
        return;
    };
    for float in floats {
        if float.paint_group().is_none() {
            float.set_paint_group(Some(owner));
        }
    }
}

/// Places out-of-flow descendants against this box, or fixed ones against the root.
///
/// Spec: CSS 2.2 §10.1.4 (absolute: the padding edge of the nearest non-static
/// ancestor, else the initial containing block) and §9.6.1 with §10.1 (fixed:
/// the viewport). A `transform`, `perspective`, `filter`, or `backdrop-filter`
/// other than `none` is also that containing block, including for fixed boxes
/// (CSS Transforms 1, CSS Filters 1). `will-change` naming one of those
/// properties is too (CSS Will Change 1).
fn place_absolutes(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    border_height: f64,
    first: bool,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let style = env.style;
    let forms_fixed_cb = forms_fixed_containing_block(element.style);
    if env.ctx.role != Role::Root && style.position == Position::Static && !forms_fixed_cb {
        return Ok(());
    }
    let padding_edge_height =
        (border_height - (if first { style.border.top } else { 0.0 }) - style.border.bottom)
            .max(0.0);
    let padding_cb = AbsContaining {
        width: (env.metrics.solved.content + env.metrics.padding.horizontal()).max(0.0),
        height: padding_edge_height,
        ltr: style.direction == ae_text::BaseDirection::Ltr,
    };
    // Spec: CSS 2.2 §9.6.1 & §10.1 — the initial containing block and the
    // viewport containing block for `position: fixed` have the viewport's
    // dimensions unless the root itself establishes a positioned/transformed CB.
    let viewport_cb = (env.ctx.role == Role::Root && !forms_fixed_cb)
        .then(|| {
            let w = element
                .style
                .viewport_width
                .filter(|v| v.is_finite() && *v > 0.0)?;
            let h = element
                .style
                .viewport_height
                .filter(|v| v.is_finite() && *v > 0.0)?;
            Some(AbsContaining {
                width: w,
                height: h,
                ltr: style.direction == ae_text::BaseDirection::Ltr,
            })
        })
        .flatten();
    let cb = if env.ctx.role == Role::Root && style.position == Position::Static && !forms_fixed_cb
    {
        viewport_cb.unwrap_or(padding_cb)
    } else {
        padding_cb
    };
    let origin = (
        style.border.left,
        if first { style.border.top } else { 0.0 },
    );
    let fragmented = env.ctx.resume.is_some() || state.break_token.is_some();
    let mut path = Vec::new();
    let mut groups = Vec::new();
    let inherited = env.ctx.inherited.child(style);
    let mut walk = AbsWalk {
        cb: &cb,
        fixed_cb: viewport_cb,
        origin,
        ctx: env.ctx,
        fragmented,
        path: &mut path,
        state,
        place_fixed: env.ctx.role == Role::Root || forms_fixed_cb,
        row_cb: None,
        groups: &mut groups,
        cb_node: element.node,
        group_here: true,
    };
    for (index, child) in element.children.iter().enumerate() {
        walk.path.push(index);
        place_abs_descendant(child, &inherited, style.display, false, &mut walk)?;
        walk.path.pop();
    }
    Ok(())
}

struct AbsWalk<'a> {
    cb: &'a AbsContaining,
    /// Viewport containing block for `position: fixed` on the root walk (CSS 2.2 §9.6.1).
    fixed_cb: Option<AbsContaining>,
    origin: (f64, f64),
    ctx: &'a BlockContext<'a>,
    fragmented: bool,
    path: &'a mut Vec<usize>,
    state: &'a mut FlowState,
    /// The root walk places fixed boxes, and so does a walk whose box is a
    /// transform, perspective, filter, or backdrop-filter containing block.
    ///
    /// Spec: CSS 2.2 §9.6.1 and §10.1; CSS Transforms 1; CSS Filters 1.
    place_fixed: bool,
    /// Set while descending through a relative table-row or relative inline.
    row_cb: Option<RowCb>,
    /// Opacity or filter ancestors between this containing block and the node
    /// being placed, outer to inner. The placed box is parented under the last
    /// one so the group stays one effect (CSS Color 3 §3.2).
    groups: &'a mut Vec<NodeSlot>,
    /// DOM node of the containing block. Paint uses it to drop clips that sit
    /// between an out-of-flow box and this block (CSS 2.2 §11.1.1).
    cb_node: Option<NodeSlot>,
    /// A table-row or relative-inline containing block has no box fragment to
    /// hang the group on, so those walks leave the box on this containing block.
    group_here: bool,
}

struct RowCb {
    cb: AbsContaining,
    origin: (f64, f64),
}

/// Walks one subtree placing out-of-flow boxes.
///
/// `fixed_only` is set once the walk crosses a positioned ancestor: absolutes
/// below it were placed by that ancestor's own walk, but fixed boxes below it
/// still belong to the root (CSS 2.2 §9.6.1 and §10.1).
fn place_abs_descendant(
    node: &Node<'_>,
    inherited: &Inherited,
    parent_display: Display,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let Node::Element(element) = node else {
        return Ok(());
    };
    let used = walk.ctx.cache.resolve_fontless(element.style, inherited)?;
    if used.display == Display::None {
        return Ok(());
    }
    let fixed_cb = forms_fixed_containing_block(element.style);
    if used.position == Position::Fixed {
        // A walk that is not this box's fixed containing block leaves it alone.
        // Its own layout places descendants when it is one itself.
        if walk.place_fixed {
            place_out_of_flow(element, inherited, "fixed", walk)?;
            if !fixed_cb {
                descend_through(element, inherited, &used, true, walk)?;
            }
        }
        return Ok(());
    }
    if used.position == Position::Absolute {
        if !fixed_only {
            place_out_of_flow(element, inherited, "absolute", walk)?;
        }
        if !fixed_cb && walk.place_fixed {
            descend_through(element, inherited, &used, true, walk)?;
        }
        return Ok(());
    }
    if used.position != Position::Static {
        return place_relative_descendant(
            element,
            inherited,
            &used,
            parent_display,
            fixed_cb,
            fixed_only,
            walk,
        );
    }
    if fixed_cb {
        // A box already ran `place_absolutes` for both absolute and fixed
        // descendants.
        if laid_out_as_box(parent_display, &used) {
            return Ok(());
        }
        // Spec: CSS Transforms 1 §3 — `transform` / `translate` / `rotate` /
        // `scale` / `perspective` do not apply to non-replaced inline boxes,
        // so they do not establish a containing block there; out-of-flow
        // descendants resolve against the nearest ancestor containing block.
        if !forms_inline_fixed_containing_block(element.style) {
            return descend_through(element, inherited, &used, fixed_only, walk);
        }
        let next = inherited.child(&used);
        return drop_out_of_flow(element, &next, used.display, fixed_only, walk);
    }
    descend_through(element, inherited, &used, fixed_only, walk)
}

/// A relative or sticky box. Its own `place_absolutes` already placed absolute
/// descendants. Fixed descendants stay with this walk unless the box is a
/// transform or filter containing block.
fn place_relative_descendant(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    parent_display: Display,
    fixed_cb: bool,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    // A relative table-row uses its border box, and a relative inline the
    // bounding box around its first and last inline boxes (CSS Position 3
    // §2.1). A relative inline split across lines has no single fragment, so
    // the walk reads the union recorded by inline layout.
    let next = inherited.child(used);
    if !laid_out_as_box(parent_display, used) {
        if used.position == Position::Relative
            && let Some(rect) = relative_padding_box(walk)
        {
            return place_against_row(element, inherited, used, rect, walk);
        }
        // The box is positioned but this walk has no box fragment to attach its
        // containing block to. Its out-of-flow descendants cannot be placed
        // without aborting the document, so skip them and count the gap.
        return drop_out_of_flow(element, &next, used.display, fixed_only, walk);
    }
    if fixed_cb || !walk.place_fixed {
        return Ok(());
    }
    descend_through(element, inherited, used, true, walk)
}

fn relative_padding_box(walk: &AbsWalk<'_>) -> Option<PhysicalRect> {
    let path = walk.path.as_slice();
    walk.state
        .row_bounds
        .get(path)
        .or_else(|| walk.state.inline_bounds.get(path))
        .copied()
}

fn place_against_row(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    rect: PhysicalRect,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let saved = walk.row_cb.take();
    let saved_groups = std::mem::take(walk.groups);
    let saved_cb = walk.cb_node;
    let saved_group_here = walk.group_here;
    // This inline or row is the containing block. It has no box fragment, so
    // descendants stay on the outer walk instead of being reparented.
    walk.group_here = false;
    walk.cb_node = element.node;
    walk.row_cb = Some(RowCb {
        cb: AbsContaining {
            width: rect.width,
            height: rect.height,
            ltr: used.direction == ae_text::BaseDirection::Ltr,
        },
        origin: (rect.x, rect.y),
    });
    let placed = descend_abs_children(element, inherited, used, false, walk);
    walk.row_cb = saved;
    *walk.groups = saved_groups;
    walk.cb_node = saved_cb;
    walk.group_here = saved_group_here;
    placed
}

/// Descends through `element`, recording it when it groups opacity or a filter.
fn descend_through(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let group = if walk.group_here && inline_effect_group(element.style) {
        element.node
    } else {
        None
    };
    if let Some(slot) = group {
        walk.groups.push(slot);
    }
    let placed = descend_abs_children(element, inherited, used, fixed_only, walk);
    if group.is_some() {
        walk.groups.pop();
    }
    placed
}

fn descend_abs_children(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    used: &UsedStyle,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let next = inherited.child(used);
    for (index, child) in element.children.iter().enumerate() {
        walk.path.push(index);
        place_abs_descendant(child, &next, used.display, fixed_only, walk)?;
        walk.path.pop();
    }
    Ok(())
}

/// Solves and lays out one out-of-flow box against `walk`'s containing block.
///
/// Absolute and fixed share the solver; only the containing block differs
/// (CSS 2.2 §9.6.1, §10.3.7, and §10.6.4). Static flow boxes pass their
/// descendants’ hypothetical positions up to the positioned ancestor.
fn place_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    value: &str,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    // A fragmented containing block is not the continuous padding edge, and
    // this box tree has no fragmentainer-anchored containing block to attach
    // the box to. Spec: CSS Fragmentation 3 §4. Skip the subtree; the counter
    // keeps the gap visible instead of aborting the document.
    if walk.fragmented {
        walk.state.dropped_out_of_flow = walk.state.dropped_out_of_flow.saturating_add(1);
        return Ok(());
    }
    let row = walk.row_cb.as_ref().filter(|_| value == "absolute");
    let cb = if value == "fixed" {
        walk.fixed_cb.as_ref().unwrap_or(walk.cb)
    } else {
        row.map_or(walk.cb, |row| &row.cb)
    };
    let origin = row.map_or(walk.origin, |row| row.origin);
    // A table-row does not record a static position. Definite insets do not need one.
    let static_pos = if row.is_some() {
        None
    } else {
        walk.state
            .static_anchors
            .get(walk.path.as_slice())
            .map(|anchor| AbsStatic {
                inline: Some(if anchor.ltr {
                    anchor.x - walk.origin.0
                } else {
                    walk.origin.0 + walk.cb.width - anchor.x
                }),
                block: anchor.y.map(|y| y - walk.origin.1),
                ltr: anchor.ltr,
                inline_align: anchor.inline_align,
                block_align: anchor.block_align,
            })
    };
    let mut laid = layout_absolute(element, inherited, cb, origin, walk.ctx, static_pos)?;
    walk.state.dropped_out_of_flow = walk
        .state
        .dropped_out_of_flow
        .saturating_add(laid.dropped_out_of_flow);
    prepend_path(&mut laid.containers, walk.path);
    walk.state.containers.append(&mut laid.containers);
    // The viewport shift belongs to the root walk only. A transform or filter
    // containing block already positions the box on its own padding edge.
    if value == "fixed" && walk.ctx.role == Role::Root {
        let (dx, dy) = walk.ctx.fixed_viewport_adjust;
        shift_fragment(&mut laid.fragment, dx, dy);
    }
    attach_out_of_flow(laid.fragment, walk);
    Ok(())
}

/// Parents an out-of-flow box under the innermost opacity or filter ancestor
/// between its containing block and itself. The box stays a child of the
/// containing block when no such ancestor exists, or when that ancestor's
/// fragment was not laid out.
fn attach_out_of_flow(mut fragment: Fragment, walk: &mut AbsWalk<'_>) {
    let group = walk
        .group_here
        .then_some(())
        .and_then(|()| walk.groups.last().copied());
    let Some(group) = group else {
        walk.state.children.push(fragment);
        return;
    };
    fragment.clip_from = walk.cb_node;
    if let Some(parent) = find_fragment(&mut walk.state.children, group) {
        parent.children.push(fragment);
        return;
    }
    fragment.clip_from = None;
    walk.state.children.push(fragment);
}

fn find_fragment(fragments: &mut [Fragment], node: NodeSlot) -> Option<&mut Fragment> {
    let mut rest = fragments;
    while let Some((first, tail)) = rest.split_first_mut() {
        if first.node == Some(node) {
            return Some(first);
        }
        if let Some(found) = find_fragment(&mut first.children, node) {
            return Some(found);
        }
        rest = tail;
    }
    None
}

/// Skips the out-of-flow boxes this walk owns below `element`, and counts them.
///
/// Spec: CSS Position 3 §2 and §3.1. The containing block of an out-of-flow box
/// is an ancestor box; when the nearest positioned ancestor generates no box
/// this walk can carry a containing block on (a relative inline inside an
/// atomic inline or a table cell, or a boxless `transform` containing block),
/// the box tree cannot represent the placement. The subtree is skipped instead
/// of aborting the document, and the layout result's `dropped_out_of_flow`
/// counter keeps the gap visible.
fn drop_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    display: Display,
    fixed_only: bool,
    walk: &mut AbsWalk<'_>,
) -> Result<(), LayoutError> {
    let dropped = count_owned_out_of_flow(element, inherited, display, fixed_only, walk)?;
    walk.state.dropped_out_of_flow = walk.state.dropped_out_of_flow.saturating_add(dropped);
    Ok(())
}

/// Counts the out-of-flow subtrees this walk owns below `element`.
///
/// A box that laid itself out already placed its own out-of-flow descendants,
/// so only the boxes this walk would have placed are counted, and each counted
/// root drops its whole subtree.
fn count_owned_out_of_flow(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    display: Display,
    fixed_only: bool,
    walk: &AbsWalk<'_>,
) -> Result<usize, LayoutError> {
    let mut count = 0;
    for child in &element.children {
        let Node::Element(child) = child else {
            continue;
        };
        let used = walk.ctx.cache.resolve_fontless(child.style, inherited)?;
        if used.display == Display::None {
            continue;
        }
        match used.position {
            Position::Fixed if walk.place_fixed => {
                count += 1;
                continue;
            }
            Position::Absolute if !fixed_only => {
                count += 1;
                continue;
            }
            _ => {}
        }
        if used.position.is_out_of_flow() {
            // The walk that owns this box, or the box's own layout, places the
            // subtree; this walk leaves it alone.
            continue;
        }
        if laid_out_as_box(display, &used)
            && (used.position != Position::Static || forms_fixed_containing_block(child.style))
        {
            continue;
        }
        count += count_owned_out_of_flow(
            child,
            &inherited.child(&used),
            used.display,
            fixed_only,
            walk,
        )?;
    }
    Ok(count)
}

/// Properties whose specified value other than `none` makes a box the
/// containing block of absolute and fixed descendants.
///
/// Spec: CSS Transforms 1 §2, CSS Transforms 2 §2 (`translate`/`rotate`/`scale`),
/// CSS Filter Effects 1 §2 (`filter`), and Filter Effects 2 (`backdrop-filter`).
const FIXED_CB_PROPERTIES: [&str; 8] = [
    "transform",
    "translate",
    "rotate",
    "scale",
    "perspective",
    "filter",
    "backdrop-filter",
    "-webkit-backdrop-filter",
];

/// Filter properties that still establish a containing block on non-replaced
/// inline boxes (CSS Filter Effects 1 §2 / Filter Effects 2).
const INLINE_FIXED_CB_PROPERTIES: [&str; 3] =
    ["filter", "backdrop-filter", "-webkit-backdrop-filter"];

fn forms_inline_fixed_containing_block(style: &ComputedStyle) -> bool {
    INLINE_FIXED_CB_PROPERTIES
        .iter()
        .any(|property| specified_not_none(style, property))
        || matches!(
            style.get("will-change"),
            Some(PropertyValue::Keyword(kw))
                if INLINE_FIXED_CB_PROPERTIES
                    .iter()
                    .any(|name| kw.eq_ignore_ascii_case(name))
        )
        || matches!(
            style.get("will-change"),
            Some(PropertyValue::Tokens(tokens))
                if tokens.iter().any(|tok| matches!(
                    tok,
                    ComponentValue::PreservedToken(Token::Ident(id))
                        if INLINE_FIXED_CB_PROPERTIES
                            .iter()
                            .any(|name| id.eq_ignore_ascii_case(name))
                ))
        )
}

/// CSS Positioned Layout §2.1. Properties establishing a containing block
/// for fixed descendants, shared by layout and CSSOM View offset queries.
#[must_use]
pub fn forms_fixed_containing_block(style: &ComputedStyle) -> bool {
    FIXED_CB_PROPERTIES
        .iter()
        .any(|property| specified_not_none(style, property))
        || will_change_forms_containing_block(style.get("will-change"))
}

fn specified_not_none(style: &ComputedStyle, property: &str) -> bool {
    match style.get(property) {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("none"),
        Some(_) => true,
    }
}

fn will_change_forms_containing_block(value: Option<&PropertyValue>) -> bool {
    match value {
        Some(PropertyValue::Keyword(keyword)) => names_fixed_containing_block(keyword),
        Some(PropertyValue::Tokens(tokens)) => {
            tokens.iter().any(token_names_fixed_containing_block)
        }
        None | Some(_) => false,
    }
}

fn names_fixed_containing_block(ident: &str) -> bool {
    FIXED_CB_PROPERTIES
        .iter()
        .any(|name| ident.eq_ignore_ascii_case(name))
}

fn token_names_fixed_containing_block(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => names_fixed_containing_block(ident),
        ComponentValue::Function { value, .. } | ComponentValue::SimpleBlock { value, .. } => {
            value.iter().any(token_names_fixed_containing_block)
        }
        ComponentValue::PreservedToken(_) => false,
    }
}

/// True when this element's own layout already placed its absolute descendants.
///
/// Block-level boxes, floats, flex and grid items, and table cells run
/// `layout_block`. An atomic inline does too (`inline-block`, `inline-flex`,
/// `inline-grid`, `inline-table`): its principal box is the containing block
/// for its absolutes (CSS 2.2 §10.1). A non-atomic inline is not a principal
/// box, and `display: math` does not run that placement.
fn laid_out_as_box(parent: Display, used: &UsedStyle) -> bool {
    if used.float_side.is_some() {
        return true;
    }
    if matches!(
        used.display,
        Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
    ) {
        return true;
    }
    match parent {
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
        Display::Table
        | Display::InlineTable
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup => table_lays_out_cell(used.display),
        Display::None
        | Display::Block
        | Display::Inline
        | Display::InlineBlock
        | Display::FlowRoot
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer
        | Display::Math
        | Display::BlockMath => is_block_level(used.display),
    }
}

fn table_lays_out_cell(display: Display) -> bool {
    !matches!(
        display,
        Display::TableCaption
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
    )
}

fn prepend_path(containers: &mut [LaidQueryContainer], path: &[usize]) {
    for container in containers {
        for (offset, index) in path.iter().enumerate() {
            container.path.insert(offset, *index);
        }
    }
}

/// Records the hypothetical static position of each out-of-flow block.
///
/// Spec: CSS 2.2 §9.7 and §10.3.7. Absolute and fixed blockify, then take the
/// margin edge they would have had as `position: static`. Preceding inline
/// content is that hypothetical box's anonymous block. A float, a non-empty
/// exclusion space, or a fragmented measure leaves the position unrecorded.
fn note_ifc_static_absolutes(
    element: &ElementNode<'_>,
    items: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if !state.floats.is_empty() || !exclusions.is_empty() {
        return Ok(());
    }
    let inherited = env.ctx.inherited.child(env.style);
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(node) = child else { continue };
        let used = resolve_cached(node.style, &inherited, Some(env.ctx.cache.as_ref()))?;
        if used.display == Display::None {
            continue;
        }
        if used.float_side.is_some() && !used.position.is_out_of_flow() {
            return Ok(());
        }
        if used.position.is_out_of_flow() && static_block(&used) {
            let end = items.partition_point(|item| item.origin < index);
            record_static_after(index, &used, element, &items[..end], env, exclusions, state)?;
        }
    }
    let horizontal = !matches!(
        element.style.get("writing-mode"),
        Some(PropertyValue::Keyword(mode)) if mode != "horizontal-tb"
    );
    if horizontal {
        note_nested_inline_static_absolutes(
            element,
            element,
            &inherited,
            &[],
            items,
            env,
            exclusions,
            state,
        )?;
    }
    Ok(())
}

/// Records the static position of an out-of-flow block nested in non-atomic
/// inline content.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4. A positioned descendant blockifies, so
/// its hypothetical box breaks out of those inline ancestors: its inline-start
/// edge is the containing block container's content edge, and its block-start
/// edge follows any preceding in-flow content in the block container (including
/// `border-top + padding-top`).
#[allow(clippy::too_many_arguments)]
fn note_nested_inline_static_absolutes(
    root_parent: &ElementNode<'_>,
    element: &ElementNode<'_>,
    inherited: &Inherited,
    prefix: &[usize],
    items: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(child) = child else {
            continue;
        };
        let mut path = prefix.to_vec();
        path.push(index);
        let used = resolve_cached(child.style, inherited, Some(env.ctx.cache.as_ref()))?;
        if used.display == Display::None {
            continue;
        }
        if used.position.is_out_of_flow() {
            if prefix.is_empty() {
                continue;
            }
            if static_block(&used) && !static_position_inline_level(child.style, used.display) {
                let ltr = env.style.direction == ae_text::BaseDirection::Ltr;
                let content_left = env.style.border.left + env.metrics.padding.left;
                let end = items.partition_point(|item| item.origin < path[0]);
                let y = if end == 0 {
                    Some(static_top(&used, env.ctx, env.style, env.metrics, state))
                } else {
                    let probe =
                        flow_after_preceding(root_parent, &items[..end], env, exclusions, state)?;
                    if probe.break_token.is_some() || !probe.floats.is_empty() {
                        Some(state.cursor)
                    } else {
                        Some(static_top(&used, env.ctx, env.style, env.metrics, &probe))
                    }
                };
                state.static_anchors.insert(
                    path,
                    StaticAnchor {
                        x: if ltr {
                            content_left
                        } else {
                            content_left + env.metrics.solved.content
                        },
                        y,
                        ltr,
                        inline_align: 0.0,
                        block_align: 0.0,
                    },
                );
            }
            continue;
        }
        if used.float_side.is_some()
            || is_atomic_inline(used.display)
            || used.display != Display::Inline
        {
            continue;
        }
        note_nested_inline_static_absolutes(
            root_parent,
            child,
            &inherited.child(&used),
            &path,
            items,
            env,
            exclusions,
            state,
        )?;
    }
    Ok(())
}

/// Records an out-of-flow block child seen by the block child loop.
///
/// `run` is the inline content not yet flushed. A float in that run, a float
/// already in this box, or a non-empty exclusion space leaves the position
/// unrecorded. The real cursor and pending margin stay put.
fn note_grouped_static(
    node: &Node<'_>,
    index: usize,
    parent: &ElementNode<'_>,
    run: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if !state.floats.is_empty() || !exclusions.is_empty() || run_contains_float(run) {
        return Ok(());
    }
    let Node::Element(element) = node else {
        return Ok(());
    };
    let used = resolve(element.style, &env.ctx.inherited.child(env.style))?;
    if !used.position.is_out_of_flow() || !static_block(&used) {
        return Ok(());
    }
    record_static_after(index, &used, parent, run, env, exclusions, state)
}

/// Whether the unpositioned box would have been inline-level. Its static
/// position is the logical inline position at which that box would have
/// started, rather than the block container's inline-start edge.
fn static_position_inline_level(style: &ComputedStyle, display: Display) -> bool {
    if let Some(original) = style.pre_blockified_display.as_deref() {
        return matches!(
            original,
            "inline"
                | "inline-block"
                | "inline-flex"
                | "inline-grid"
                | "inline-table"
                | "inline-grid-lanes"
                | "inline grid-lanes"
                | "ruby"
                | "inline math"
                | "math"
        );
    }
    matches!(
        display,
        Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
            | Display::Ruby
            | Display::Math
    )
}

/// `position` is absolute or fixed, so the hypothetical box is block-level.
///
/// Spec: CSS 2.2 §9.7.
fn static_block(used: &UsedStyle) -> bool {
    is_block_level(blockify(used.display, Role::Float))
}

fn run_contains_float(run: &[InlineItem<'_>]) -> bool {
    run.iter()
        .any(|item| matches!(item.body, InlineBody::Float(_)))
}

fn record_static_after(
    index: usize,
    used: &UsedStyle,
    parent: &ElementNode<'_>,
    preceding: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    if preceding.is_empty() {
        push_static_anchor(index, used, env.ctx, env.style, env.metrics, state);
        return Ok(());
    }
    let probe = flow_after_preceding(parent, preceding, env, exclusions, state)?;
    if probe.break_token.is_some() || !probe.floats.is_empty() {
        return Ok(());
    }
    let (path, anchor) = static_anchor(index, used, env.ctx, env.style, env.metrics, &probe);
    state.static_anchors.insert(path, anchor);
    Ok(())
}

/// Lays `preceding` out as the anonymous block a static box would follow.
///
/// The real flow is untouched. A collapsed whitespace run leaves the cursor
/// where it was.
fn flow_after_preceding(
    parent: &ElementNode<'_>,
    preceding: &[InlineItem<'_>],
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &FlowState,
) -> Result<FlowState, LayoutError> {
    let mut probe = FlowState::new(state.cursor);
    probe.pending = state.pending;
    probe.placed_in_flow = state.placed_in_flow;
    probe.saw_line = state.saw_line;
    let mut probe_exclusions = exclusions.clone();
    let laid = layout_anonymous_run(parent, preceding, env, &mut probe_exclusions, &probe)?;
    adopt_child(laid, None, Clear::None, env, &probe_exclusions, &mut probe);
    Ok(probe)
}

fn push_static_anchor(
    index: usize,
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    state: &mut FlowState,
) {
    let (path, anchor) = static_anchor(index, used, ctx, style, metrics, state);
    state.static_anchors.insert(path, anchor);
}

fn static_anchor(
    index: usize,
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    flow: &FlowState,
) -> (Vec<usize>, StaticAnchor) {
    let ltr = style.direction == ae_text::BaseDirection::Ltr;
    let content_left = style.border.left + metrics.padding.left;
    (
        vec![index],
        StaticAnchor {
            x: if ltr {
                content_left
            } else {
                content_left + metrics.solved.content
            },
            y: Some(static_top(used, ctx, style, metrics, flow)),
            ltr,
            inline_align: 0.0,
            block_align: 0.0,
        },
    )
}

/// Hypothetical top margin edge, relative to this box’s border edge.
///
/// Spec: CSS 2.2 §10.6.4. Same adjoining rules as [`flow_border_y`], including
/// collapse through a parent with no border-top, padding-top, or min-height.
/// Nothing is written back onto `state`, so the margin is not exported.
fn static_top(
    used: &UsedStyle,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    state: &FlowState,
) -> f64 {
    let can_top =
        !establishes_bfc(style, ctx.role) && style.border.top <= EPS && metrics.padding.top <= EPS;
    let margin_top = margin_px(
        &used.margin.top,
        used.font_size,
        used.root_font_size,
        metrics.solved.content,
    )
    .unwrap_or(0.0);
    let collapsed = Collapse::from_margin(margin_top);
    let tentative = state.cursor + state.pending.adjoin(collapsed).size();
    let border_y = if !state.placed_in_flow && can_top {
        state.cursor
    } else {
        tentative
    };
    border_y - margin_top
}

fn layout_positioned_root(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
) -> Result<LaidBox, LayoutError> {
    let icb_height = ctx
        .constraint
        .available_block
        .filter(|height| height.is_finite());
    if icb_height.is_none() && both_block_insets_set(style) {
        return Err(LayoutError::unsupported("height", "%"));
    }
    let cb = AbsContaining {
        width: ctx.constraint.available_inline,
        height: icb_height.unwrap_or(1.0e15),
        ltr: style.direction == ae_text::BaseDirection::Ltr,
    };
    let inline_content = absolute_inline_content(
        element,
        style,
        ctx.fonts,
        &ctx.inherited,
        Some(ctx.cache.as_ref()),
    )?;
    let block_content = absolute_block_content(element, style, ctx.fonts, &ctx.inherited)?;
    let solved = solve_absolute_basis(style, cb, None, inline_content, block_content, icb_height)?;
    let constraint = ConstraintSpace {
        available_inline: cb.width,
        available_block: icb_height.or(Some(solved.content_height)),
        percentage_inline_basis: cb.width,
        percentage_block_basis: icb_height.or(Some(solved.content_height)),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: ctx.constraint.fragmentainer_block_size,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let mut inner = BlockContext::with_cache(
        ctx.fonts,
        &constraint,
        Role::Root,
        ctx.resume,
        ctx.inherited,
        Rc::clone(&ctx.cache),
    );
    inner.forced_content_width = Some(solved.content_width);
    inner.forced_content_height = Some(solved.content_height);
    inner.fixed_viewport_adjust = (-solved.border_x, -solved.border_y);
    inner.shape_axes = ctx.shape_axes;
    let mut exclusions = ExclusionSpace::new();
    let mut laid = layout_block(element, &inner, &mut exclusions)?;
    shift_fragment(&mut laid.fragment, solved.border_x, solved.border_y);
    Ok(laid)
}

fn both_block_insets_set(style: &UsedStyle) -> bool {
    !matches!(style.inset.top, crate::used::Specified::Auto)
        && !matches!(style.inset.bottom, crate::used::Specified::Auto)
}

fn layout_absolute(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    cb: &AbsContaining,
    origin: (f64, f64),
    ctx: &BlockContext<'_>,
    static_pos: Option<AbsStatic>,
) -> Result<LaidBox, LayoutError> {
    let used = resolve(element.style, inherited)?;
    let intrinsic = absolute_inline_content(
        element,
        &used,
        ctx.fonts,
        inherited,
        Some(ctx.cache.as_ref()),
    )?;
    let block_intrinsic = absolute_block_content(element, &used, ctx.fonts, inherited)?;
    let constraint = ConstraintSpace {
        available_inline: cb.width,
        available_block: Some(cb.height),
        percentage_inline_basis: cb.width,
        percentage_block_basis: Some(cb.height),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let (solved, mut laid) =
        match solve_absolute(&used, *cb, static_pos, intrinsic, block_intrinsic) {
            Ok(solved) => {
                let mut abs_ctx = BlockContext::with_cache(
                    ctx.fonts,
                    &constraint,
                    Role::InFlow,
                    None,
                    *inherited,
                    Rc::clone(&ctx.cache),
                );
                abs_ctx.forced_content_width = Some(solved.content_width);
                abs_ctx.forced_content_height = Some(solved.content_height);
                abs_ctx.shape_axes = ctx.shape_axes;
                let mut exclusions = ExclusionSpace::new();
                let laid = layout_block(element, &abs_ctx, &mut exclusions)?;
                (solved, laid)
            }
            // Spec: CSS 2.2 §10.6.4 — an `auto` block size is the content
            // height. Flex, grid, table, and replaced boxes have no block
            // intrinsic before layout, so measure the laid-out content once
            // and solve the block axis from it instead of refusing the page.
            Err(err) if auto_height_needs_content(&err) => {
                let provisional = solve_absolute(&used, *cb, static_pos, intrinsic, Some(0.0))?;
                let mut abs_ctx = BlockContext::with_cache(
                    ctx.fonts,
                    &constraint,
                    Role::InFlow,
                    None,
                    *inherited,
                    Rc::clone(&ctx.cache),
                );
                abs_ctx.forced_content_width = Some(provisional.content_width);
                abs_ctx.shape_axes = ctx.shape_axes;
                let mut exclusions = ExclusionSpace::new();
                let laid = layout_block(element, &abs_ctx, &mut exclusions)?;
                let content =
                    (laid.fragment.rect.height - absolute_extra_y(&used, cb.width)).max(0.0);
                let solved = solve_absolute(&used, *cb, static_pos, intrinsic, Some(content))?;
                (solved, laid)
            }
            Err(err) => return Err(err),
        };
    shift_fragment(
        &mut laid.fragment,
        origin.0 + solved.border_x,
        origin.1 + solved.border_y,
    );
    Ok(laid)
}

/// Whether the solver stopped on an `auto` block size that needs the
/// laid-out content (CSS 2.2 §10.6.4).
fn auto_height_needs_content(err: &LayoutError) -> bool {
    matches!(
        err,
        LayoutError::Unsupported { property, value } if property == "height" && value == "auto"
    )
}

/// Border and padding on the block axis, resolving percentage padding against
/// the containing block inline size (CSS 2.2 §8.4).
fn absolute_extra_y(used: &UsedStyle, basis: f64) -> f64 {
    used.border.vertical()
        + padding_px(
            &used.padding.top,
            used.font_size,
            used.root_font_size,
            basis,
        )
        + padding_px(
            &used.padding.bottom,
            used.font_size,
            used.root_font_size,
            basis,
        )
}

/// Min-content and max-content of an absolute's inline content.
///
/// Spec: CSS 2.2 §10.3.7. Reuses the normal inline/flex/grid intrinsic content
/// measurement so replaced, fixed-width, and flex/grid children contribute
/// their shrink-to-fit sizes while keeping this box's border and padding in the
/// absolute solver's `extra`.
fn absolute_inline_content(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    content_intrinsic_used(element, used, fonts, inherited, cache)
}

/// Max-content block size of an absolute's content, when this engine has one.
///
/// Spec: CSS 2.2 §10.6.4. Only a box that blockifies to a plain block
/// container has a block intrinsic here. A flex, grid, or table absolute
/// returns `None`, and the solver keeps its auto block size unsupported
/// instead of sizing it at `0`. This box's border and padding stay in the
/// absolute solver's `extra` and are not added here.
fn absolute_block_content(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    // Out-of-flow boxes blockify as a float does (CSS 2.2 §9.7).
    match blockify(used.display, Role::Float) {
        Display::Block | Display::FlowRoot => block_content_height(element, used, fonts, inherited),
        Display::None
        | Display::Inline
        | Display::InlineBlock
        | Display::Flex
        | Display::InlineFlex
        | Display::Grid
        | Display::InlineGrid
        | Display::Table
        | Display::InlineTable
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer
        | Display::Math
        | Display::BlockMath => Ok(None),
    }
}

/// Content block size of a plain block container.
///
/// Spec: CSS 2.2 §10.6.3 and §10.6.4. In-flow block children stack, and a
/// run of inline content contributes one max-content line. `display: none`
/// and out-of-flow children are skipped. A child kind with no block
/// intrinsic (flex, grid, table, atomic inline, or a float), a cleared
/// child, a percentage that needs a basis, or a nonzero child block margin
/// (margin collapsing is not part of this intrinsic) returns `None`.
fn block_content_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    let child_inherited = inherited.child(used);
    let mut total = 0.0_f64;
    let mut run: Option<f64> = None;
    for child in &element.children {
        match child {
            Node::Text(text) => {
                if !text.trim().is_empty() {
                    run = Some(run.unwrap_or(0.0).max(line_box_height(used, fonts)));
                }
            }
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &child_inherited)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_some() || nested_used.clear != Clear::None {
                    return Ok(None);
                }
                if is_block_level(nested_used.display) {
                    if let Some(height) = run.take() {
                        total += height;
                    }
                    if !matches!(nested_used.display, Display::Block | Display::FlowRoot) {
                        return Ok(None);
                    }
                    let Some(height) =
                        block_child_height(nested, &nested_used, fonts, &child_inherited)?
                    else {
                        return Ok(None);
                    };
                    total += height;
                } else if is_atomic_inline(nested_used.display) {
                    return Ok(None);
                } else {
                    match inline_line_height(nested, &nested_used, fonts, &child_inherited)? {
                        InlineLine::Unsupported => return Ok(None),
                        InlineLine::Empty => {}
                        InlineLine::Height(height) => {
                            run = Some(run.unwrap_or(0.0).max(height));
                        }
                    }
                }
            }
        }
    }
    if let Some(height) = run {
        total += height;
    }
    Ok(Some(total))
}

/// Border-box block size of one in-flow block child in the block intrinsic.
///
/// Spec: CSS 2.2 §10.6.3. A definite height stands; an auto or
/// percentage height (indefinite here) recurses into the content.
/// `min-height` and `max-height` constrain max first, then min, as in
/// §10.7. A nonzero block margin or a percentage padding returns `None`.
fn block_child_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<Option<f64>, LayoutError> {
    for margin in [&used.margin.top, &used.margin.bottom] {
        match definite_intrinsic(margin, used) {
            IntrinsicPx::MissingBasis => return Ok(None),
            IntrinsicPx::Px(px) if px.abs() > EPS => return Ok(None),
            IntrinsicPx::Auto | IntrinsicPx::Px(_) => {}
        }
    }
    let font = used.font_size;
    let root = used.root_font_size;
    let Some(top) = resolve_length(&used.padding.top, font, root, None) else {
        return Ok(None);
    };
    let Some(bottom) = resolve_length(&used.padding.bottom, font, root, None) else {
        return Ok(None);
    };
    let extra = used.border.vertical() + top.max(0.0) + bottom.max(0.0);
    let specified = resolve_specified(&used.height, font, root, None);
    let mut content = if let Some(content) = content_width_spec(specified, used.box_sizing, extra) {
        content
    } else {
        let Some(content) = block_content_height(element, used, fonts, inherited)? else {
            return Ok(None);
        };
        content
    };
    let max = resolve_specified(&used.max_height, font, root, None);
    if let Some(limit) = content_width_spec(max, used.box_sizing, extra) {
        content = content.min(limit);
    }
    let min = resolve_specified(&used.min_height, font, root, None);
    if let Some(limit) = content_width_spec(min, used.box_sizing, extra) {
        content = content.max(limit);
    }
    Ok(Some(content + extra))
}

/// Inline text outcome for the block intrinsic.
enum InlineLine {
    /// A subtree with no block intrinsic (a block-level, atomic-inline,
    /// cleared, or floated descendant).
    Unsupported,
    /// An inline subtree with no text, which opens no line.
    Empty,
    /// One line at this height.
    Height(f64),
}

/// Line height of one inline element's text, for the block intrinsic.
fn inline_line_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<InlineLine, LayoutError> {
    let child_inherited = inherited.child(used);
    let mut height: Option<f64> = None;
    for child in &element.children {
        match child {
            Node::Text(text) => {
                if !text.trim().is_empty() {
                    height = Some(height.unwrap_or(0.0).max(line_box_height(used, fonts)));
                }
            }
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &child_inherited)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_some()
                    || nested_used.clear != Clear::None
                    || is_block_level(nested_used.display)
                    || is_atomic_inline(nested_used.display)
                {
                    return Ok(InlineLine::Unsupported);
                }
                match inline_line_height(nested, &nested_used, fonts, &child_inherited)? {
                    InlineLine::Unsupported => return Ok(InlineLine::Unsupported),
                    InlineLine::Empty => {}
                    InlineLine::Height(line) => {
                        height = Some(height.unwrap_or(0.0).max(line));
                    }
                }
            }
        }
    }
    Ok(match height {
        Some(height) => InlineLine::Height(height),
        None => InlineLine::Empty,
    })
}

/// The strut line-box height for `used`, as in `inline::strut`.
///
/// Spec: CSS 2.2 §10.8.1. A definite `line-height` stands; otherwise the
/// face's ascent, descent, and line gap sum at the used font size.
fn line_box_height(used: &UsedStyle, fonts: &FontSet) -> f64 {
    if let Some(height) = used.line_height {
        return height.max(0.0);
    }
    let index = fonts.match_family(&used.font).unwrap_or(0);
    let Some(face) = fonts.get(index) else {
        return used.font_size;
    };
    let (ascent, descent, gap) = face.line_box();
    let ascent = face.scale_px(ascent, used.font_size);
    let descent = face.scale_px(descent.abs(), used.font_size);
    let gap = face.scale_px(gap, used.font_size);
    (ascent + descent + gap).max(0.0)
}

/// A specified length outcome with no percentage basis, for the intrinsic.
enum IntrinsicPx {
    /// A percentage that needs a basis.
    MissingBasis,
    /// `auto` or `none`.
    Auto,
    /// A definite length in pixels.
    Px(f64),
}

/// A specified length with no percentage basis, for the block intrinsic.
fn definite_intrinsic(spec: &Specified, used: &UsedStyle) -> IntrinsicPx {
    match spec {
        Specified::Auto
        | Specified::None
        | Specified::MinContent
        | Specified::MaxContent
        | Specified::FitContent => IntrinsicPx::Auto,
        Specified::Length(length) => {
            match resolve_length(length, used.font_size, used.root_font_size, None) {
                Some(px) => IntrinsicPx::Px(px),
                None => IntrinsicPx::MissingBasis,
            }
        }
    }
}

fn fragment_kind(style: &UsedStyle, role: Role) -> FragmentKind {
    match style.display {
        Display::Flex => FragmentKind::Flex,
        Display::Grid => FragmentKind::Grid,
        Display::Table => FragmentKind::Table,
        Display::None
        | Display::Block
        | Display::Inline
        | Display::InlineBlock
        | Display::FlowRoot
        | Display::InlineFlex
        | Display::InlineGrid
        | Display::InlineTable
        | Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn
        | Display::TableColumnGroup
        | Display::Ruby
        | Display::RubyBase
        | Display::RubyText
        | Display::RubyBaseContainer
        | Display::RubyTextContainer
        | Display::Math
        | Display::BlockMath => match role {
            Role::Anonymous => FragmentKind::AnonymousBlock,
            Role::Float => FragmentKind::Float {
                side: style
                    .float_side
                    .unwrap_or(crate::exclusion::FloatSide::Left),
            },
            Role::TableCell => FragmentKind::TableCell,
            Role::Atomic => FragmentKind::InlineBlock,
            Role::Root | Role::InFlow | Role::FlexItem | Role::GridItem | Role::Caption => {
                FragmentKind::Block
            }
        },
    }
}

fn record_query_container(
    env: &BoxEnv<'_>,
    fragment_height: f64,
    first: bool,
    open_end: bool,
    through: bool,
    containers: &mut Vec<LaidQueryContainer>,
) {
    let Some(kind) = env.style.container else {
        return;
    };
    let block = if through {
        0.0
    } else {
        let border_top = if first { env.style.border.top } else { 0.0 };
        let border_bottom = if open_end {
            0.0
        } else {
            env.style.border.bottom
        };
        let pad_top = if first { env.metrics.padding.top } else { 0.0 };
        let pad_bottom = if open_end {
            0.0
        } else {
            env.metrics.padding.bottom
        };
        (fragment_height - border_top - border_bottom - pad_top - pad_bottom).max(0.0)
    };
    containers.insert(
        0,
        LaidQueryContainer {
            path: Vec::new(),
            size: ContainerBox {
                names: env.style.container_names.clone(),
                inline_size: env.metrics.solved.content,
                block_size: match kind {
                    ContainerKind::Size => Some(block),
                    ContainerKind::InlineSize => None,
                },
            },
        },
    );
}

fn border_box_height(
    style: &UsedStyle,
    metrics: &BoxMetrics,
    exclusions: &ExclusionSpace,
    flow_bottom: f64,
    first: bool,
    state: &FlowState,
    is_bfc: bool,
) -> f64 {
    let open_end = state.break_token.is_some();
    let border_bottom = if open_end { 0.0 } else { style.border.bottom };
    let padding_bottom = if open_end {
        0.0
    } else {
        metrics.padding.bottom
    };
    let mut height = flow_bottom + padding_bottom + border_bottom;
    if is_bfc && metrics.content_height.is_none() {
        height = height.max(exclusions.lowest_bottom() + border_bottom);
    }
    if let Some(content) = metrics.content_height {
        let edges = (if first { style.border.top } else { 0.0 })
            + border_bottom
            + (if first { metrics.padding.top } else { 0.0 })
            + padding_bottom;
        let specified = content + edges;
        // CSS 2.2 §17.5.3: a table height is a minimum.
        height = if style.display == Display::Table {
            height.max(specified)
        } else {
            specified
        };
    }
    // Spec: CSS 2.2 §10.7. Max applies first, then min, so min wins over max.
    if let Some(max) = metrics.max_height {
        height = height.min(max + style.border.vertical() + metrics.padding.vertical());
    }
    let min_border = metrics.min_height + style.border.vertical() + metrics.padding.vertical();
    // HTML §15.3.12. The legend allocation cannot yield a negative
    // content box even when it exceeds a definite fieldset height.
    if let Some(legend) = &state.legend {
        height = height.max(legend.height + metrics.padding.vertical() + border_bottom);
    }
    height.max(min_border)
}

fn inline_items<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    fonts: &FontSet,
    basis: f64,
) -> Result<Vec<InlineItem<'a>>, LayoutError> {
    let mut items = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) => items.push(InlineItem::new(
                index,
                InlineBody::Text {
                    text,
                    style: element.style,
                    inherited: *inherited,
                    node: element.node,
                },
            )),
            Node::Element(nested) => push_inline(
                nested,
                index,
                inherited,
                &mut items,
                &[index],
                &InlineEmit {
                    fonts,
                    basis,
                    ancestors: &[],
                    effect_groups: &[],
                },
            )?,
        }
    }
    Ok(items)
}

fn resume_index(token: Option<&BreakToken>) -> usize {
    match token {
        Some(BreakToken::Block { child_index, .. }) => *child_index,
        _ => 0,
    }
}

fn inner_resume(token: Option<&BreakToken>) -> Option<&BreakToken> {
    match token {
        Some(BreakToken::Block {
            inner: Some(inner), ..
        }) => Some(inner),
        Some(token @ BreakToken::Line { .. }) => Some(token),
        _ => None,
    }
}

fn line_resume(token: Option<&BreakToken>) -> Option<&BreakToken> {
    match token {
        Some(BreakToken::Line { .. }) => token,
        Some(BreakToken::Block {
            inner: Some(inner), ..
        }) => line_resume(Some(inner)),
        _ => None,
    }
}

fn record_sticky(fragment: &mut Fragment, style: &UsedStyle, ctx: &BlockContext<'_>) {
    fragment.border = SideEdges {
        top: style.border.top,
        right: style.border.right,
        bottom: style.border.bottom,
        left: style.border.left,
    };
    fragment.scrollport =
        ctx.role != Role::Root && style.overflow != crate::used::OverflowAxes::Visible;
    if style.position == Position::Sticky && ctx.role != Role::Root {
        fragment.sticky = Some(crate::flow::sticky_insets(
            style,
            ctx.constraint.percentage_inline_basis,
            ctx.constraint.percentage_block_basis,
        ));
    }
}

fn margin_or_zero(spec: &crate::used::Specified, style: &UsedStyle) -> f64 {
    margin_px(spec, style.font_size, style.root_font_size, 0.0).unwrap_or(0.0)
}

pub(crate) fn fragment_box(fragment: Fragment) -> LaidBox {
    LaidBox {
        fragment,
        margin_top: Collapse::zero(),
        margin_bottom: Collapse::zero(),
        margin_left: 0.0,
        margin_right: 0.0,
        through: false,
        floats: Vec::new(),
        break_token: None,
        line_split: None,
        containers: Vec::new(),
        static_anchors: BTreeMap::new(),
        row_bounds: BTreeMap::new(),
        inline_bounds: BTreeMap::new(),
        dropped_out_of_flow: 0,
    }
}

fn empty_box() -> LaidBox {
    LaidBox {
        fragment: Fragment::new(
            FragmentKind::Block,
            PhysicalRect::new(0.0, 0.0, 0.0, 0.0),
            None,
        ),
        margin_top: Collapse::zero(),
        margin_bottom: Collapse::zero(),
        margin_left: 0.0,
        margin_right: 0.0,
        through: true,
        floats: Vec::new(),
        break_token: None,
        line_split: None,
        containers: Vec::new(),
        static_anchors: BTreeMap::new(),
        row_bounds: BTreeMap::new(),
        inline_bounds: BTreeMap::new(),
        dropped_out_of_flow: 0,
    }
}

pub(crate) fn layout_in_context(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    inherited: &Inherited,
    role: Role,
    forced_width: Option<f64>,
    forced_height: Option<f64>,
) -> Result<LaidBox, LayoutError> {
    layout_in_context_with_inline_basis(
        element,
        env,
        inherited,
        role,
        forced_width,
        forced_height,
        env.metrics.solved.content,
    )
}

pub(crate) struct ItemLayout {
    pub role: Role,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub percentage_inline_basis: f64,
    pub adopted: Option<AdoptedGrid>,
}

pub(crate) fn layout_in_context_with_inline_basis(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    inherited: &Inherited,
    role: Role,
    forced_width: Option<f64>,
    forced_height: Option<f64>,
    percentage_inline_basis: f64,
) -> Result<LaidBox, LayoutError> {
    layout_in_context_adopted(
        element,
        env,
        inherited,
        &ItemLayout {
            role,
            width: forced_width,
            height: forced_height,
            percentage_inline_basis,
            adopted: None,
        },
    )
}

pub(crate) fn layout_in_context_adopted(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    inherited: &Inherited,
    request: &ItemLayout,
) -> Result<LaidBox, LayoutError> {
    let memo_key = env.ctx.cache.layout_key(element, env, inherited, request);
    if let Some(key) = &memo_key
        && let Some(cached) = env.ctx.cache.get_layout(key)
    {
        return Ok(cached);
    }
    let constraint = ConstraintSpace {
        available_inline: env.metrics.solved.content,
        available_block: env.metrics.content_height,
        percentage_inline_basis: request.percentage_inline_basis,
        percentage_block_basis: env.child_height_basis(),
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let mut ctx = BlockContext::with_cache(
        env.ctx.fonts,
        &constraint,
        request.role,
        None,
        *inherited,
        Rc::clone(&env.ctx.cache),
    );
    ctx.forced_content_width = request.width;
    ctx.forced_content_height = request.height;
    ctx.adopted.clone_from(&request.adopted);
    ctx.shape_axes = env.ctx.shape_axes;
    let mut exclusions = ExclusionSpace::new();
    let laid = layout_block(element, &ctx, &mut exclusions)?;
    if let Some(key) = memo_key {
        env.ctx.cache.insert_layout(key, laid.clone());
    }
    Ok(laid)
}

/// Accumulates min-content and max-content across consecutive inline runs and
/// non-atomic inline descendants while threading CSS Text 3 §4.1.1 white-space
/// collapsing state.
struct InlineIntrinsicAcc {
    collapse: inline::CollapseState,
    min_content: f64,
    line_max: f64,
    best_max: f64,
    pending_space: f64,
    block_min: f64,
    block_max: f64,
    saw_block: bool,
}

impl InlineIntrinsicAcc {
    fn new() -> Self {
        Self {
            collapse: inline::CollapseState::new(),
            min_content: 0.0,
            line_max: 0.0,
            best_max: 0.0,
            pending_space: 0.0,
            block_min: 0.0,
            block_max: 0.0,
            saw_block: false,
        }
    }

    fn push_text(
        &mut self,
        text: &str,
        style: &UsedStyle,
        fonts: &FontSet,
        cache: Option<&LayoutCache>,
    ) -> Result<(), LayoutError> {
        let measured =
            inline::measure_text_in_context_cached(text, style, fonts, &mut self.collapse, cache)?;
        if !measured.emitted {
            return Ok(());
        }
        let body = (measured.max_content - measured.trailing_space).max(0.0);
        if body <= EPS {
            self.pending_space += measured.trailing_space;
        } else {
            self.line_max += self.pending_space + body;
            self.pending_space = measured.trailing_space;
            self.min_content = self.min_content.max(measured.min_content);
        }
        Ok(())
    }

    fn push_atomic(&mut self, min: f64, max: f64) {
        self.line_max += self.pending_space + max;
        self.pending_space = 0.0;
        self.min_content = self.min_content.max(min);
        self.collapse.note_content();
    }

    fn push_inline_edge(&mut self, px: f64) {
        if px > EPS {
            self.line_max += self.pending_space + px;
            self.pending_space = 0.0;
            self.collapse.note_content();
        }
    }

    fn note_block(&mut self, min: f64, max: f64) {
        self.saw_block = true;
        self.block_min = self.block_min.max(min);
        self.block_max = self.block_max.max(max);
    }

    fn flush_line(&mut self) {
        self.best_max = self.best_max.max(self.line_max);
        self.line_max = 0.0;
        self.pending_space = 0.0;
        self.collapse.note_break();
    }

    fn finish(mut self) -> (f64, f64) {
        self.flush_line();
        let inline_min = self.min_content;
        let inline_max = self.best_max.max(self.min_content);
        if self.saw_block {
            (
                self.block_min.max(inline_min),
                self.block_max.max(inline_max),
            )
        } else {
            (inline_min, inline_max)
        }
    }
}

fn collect_inline_intrinsic(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
    acc: &mut InlineIntrinsicAcc,
) -> Result<(), LayoutError> {
    let next = inherited.child(used);
    for child in &element.children {
        match child {
            Node::Text(text) => acc.push_text(text, used, fonts, cache)?,
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &next)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_none() && is_block_level(nested_used.display) {
                    acc.flush_line();
                    let (min, max) =
                        margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                    acc.note_block(min, max);
                } else if nested_used.float_side.is_none() && nested_used.display == Display::Inline
                {
                    if nested.name.eq_ignore_ascii_case("br") {
                        acc.flush_line();
                        continue;
                    }
                    // Spec: CSS 2.2 §10.3.2 & §10.3.7. Replaced inline elements
                    // (`<img>`, `<svg>`) honor explicit `width` even when `display: inline`.
                    if (nested.name.eq_ignore_ascii_case("img")
                        || nested.name.eq_ignore_ascii_case("svg"))
                        && definite_content_width(&nested_used, None).is_some()
                    {
                        let (min, max) =
                            margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                        acc.push_atomic(min, max);
                        continue;
                    }
                    let font = nested_used.font_size;
                    let root = nested_used.root_font_size;
                    let lead = nested_used.border.left
                        + padding_px(&nested_used.padding.left, font, root, 0.0)
                        + margin_px(&nested_used.margin.left, font, root, 0.0).unwrap_or(0.0);
                    let tail = nested_used.border.right
                        + padding_px(&nested_used.padding.right, font, root, 0.0)
                        + margin_px(&nested_used.margin.right, font, root, 0.0).unwrap_or(0.0);
                    acc.push_inline_edge(lead);
                    collect_inline_intrinsic(nested, &nested_used, fonts, &next, cache, acc)?;
                    acc.push_inline_edge(tail);
                } else {
                    let (min, max) =
                        margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                    acc.push_atomic(min, max);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn content_intrinsic(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<(f64, f64), LayoutError> {
    content_intrinsic_cached(element, fonts, inherited, None)
}

pub(crate) fn content_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    if element.children.is_empty() {
        return Ok((0.0, 0.0));
    }
    let used = resolve(element.style, inherited)?;
    content_intrinsic_used(element, &used, fonts, inherited, cache)
}

fn content_intrinsic_used(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    if element.children.is_empty() || used.container.is_some() {
        return Ok((0.0, 0.0));
    }
    if matches!(used.display, Display::Flex | Display::InlineFlex) {
        return crate::flex::inline_intrinsic_cached(element, fonts, inherited, cache);
    }
    if matches!(used.display, Display::Grid | Display::InlineGrid) {
        return crate::grid::inline_intrinsic_cached(element, fonts, inherited, cache);
    }
    if matches!(used.display, Display::Table | Display::InlineTable) {
        return crate::table::inline_intrinsic(element, used, fonts, inherited);
    }
    let memo = cache.and_then(|c| {
        c.get_intrinsic(element, 1, inherited)
            .map(Ok)
            .or_else(|| c.node_id(element).map(Err))
    });
    if let Some(Ok((_, size))) = memo {
        return Ok(size);
    }
    let mut acc = InlineIntrinsicAcc::new();
    collect_inline_intrinsic(element, used, fonts, inherited, cache, &mut acc)?;
    let size = acc.finish();
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 1, inherited, size);
    }
    Ok(size)
}

pub(crate) fn flow_content_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    if element.children.is_empty() {
        return Ok((0.0, 0.0));
    }
    let memo = cache.and_then(|c| {
        c.get_intrinsic(element, 1, inherited)
            .map(Ok)
            .or_else(|| c.node_id(element).map(Err))
    });
    if let Some(Ok((_, size))) = memo {
        return Ok(size);
    }
    let used = resolve(element.style, inherited)?;
    // Spec: CSS Conditional 5 §2.1 & CSS Containment 3 §3.2 (`inline-size` / `size`
    // containment treats inner intrinsic inline sizes as zero).
    let size = if used.container.is_some() {
        (0.0, 0.0)
    } else if matches!(used.display, Display::Table | Display::InlineTable) {
        crate::table::inline_intrinsic(element, &used, fonts, inherited)?
    } else {
        let mut acc = InlineIntrinsicAcc::new();
        collect_inline_intrinsic(element, &used, fonts, inherited, cache, &mut acc)?;
        acc.finish()
    };
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 1, inherited, size);
    }
    Ok(size)
}

/// Computes `(min, max)` outer margin-box inline intrinsic contributions.
///
/// Spec: CSS Sizing 3 §5.2 & CSS 2.2 §10.4 — applies explicit `width`
/// (definite or intrinsic keyword) and clamps both contributions against
/// `max-width` and `min-width` (`min-width` wins over `max-width`).
pub(crate) fn margin_box_intrinsic_cached(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let extra = horizontal_margin_box_extra(used);
    let (min, max) = content_box_intrinsic_contribution(element, used, fonts, inherited, cache)?;
    Ok(((min + extra).max(0.0), (max + extra).max(0.0)))
}

/// Computes `(min, max)` content-box inline intrinsic contributions after
/// applying `width`, `min-width`, and `max-width`.
///
/// Spec: CSS Sizing 3 §5.2 & CSS 2.2 §10.4.
pub(crate) fn content_box_intrinsic_contribution(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let mut cached_inner = None;
    let mut inner = || -> Result<(f64, f64), LayoutError> {
        if let Some(pair) = cached_inner {
            return Ok(pair);
        }
        let pair = crate::flex::inline_intrinsic_cached(element, fonts, inherited, cache)?;
        cached_inner = Some(pair);
        Ok(pair)
    };
    let (mut min, mut max) = if let Some(content) = definite_content_width(used, None) {
        (content, content)
    } else {
        let (lo, hi) = inner()?;
        match used.width {
            Specified::MinContent => (lo, lo),
            Specified::MaxContent => (hi, hi),
            Specified::Auto | Specified::None | Specified::FitContent | Specified::Length(_) => {
                (lo, hi)
            }
        }
    };
    let (min_bound, max_bound) = resolve_intrinsic_inline_bounds(used, &mut inner)?;
    if let Some(max_w) = max_bound {
        min = min.min(max_w);
        max = max.min(max_w);
    }
    min = min.max(min_bound);
    max = max.max(min_bound).max(min);
    Ok((min.max(0.0), max.max(0.0)))
}

/// Resolves `(min_bound, max_bound)` in content-box pixels for intrinsic sizing.
///
/// Spec: CSS Sizing 3 §5.2.1 — unresolved percentage bounds behave as `0`
/// (`min-width`) or `none` (`max-width`) during intrinsic contribution sizing.
pub(crate) fn resolve_intrinsic_inline_bounds(
    used: &UsedStyle,
    inner: &mut impl FnMut() -> Result<(f64, f64), LayoutError>,
) -> Result<(f64, Option<f64>), LayoutError> {
    let pad_border = horizontal_border_padding(used, 0.0);
    let min_bound = match &used.min_width {
        Specified::MinContent => inner()?.0.max(0.0),
        Specified::MaxContent | Specified::FitContent => inner()?.1.max(0.0),
        Specified::Length(_) => {
            let spec =
                resolve_specified(&used.min_width, used.font_size, used.root_font_size, None);
            content_width_spec(spec, used.box_sizing, pad_border).unwrap_or(0.0)
        }
        Specified::Auto | Specified::None => 0.0,
    };
    let max_bound = match &used.max_width {
        Specified::MinContent => Some(inner()?.0.max(0.0)),
        Specified::MaxContent | Specified::FitContent => Some(inner()?.1.max(0.0)),
        Specified::Length(_) => {
            let spec =
                resolve_specified(&used.max_width, used.font_size, used.root_font_size, None);
            content_width_spec(spec, used.box_sizing, pad_border)
        }
        Specified::Auto | Specified::None => None,
    };
    Ok((min_bound, max_bound))
}

fn horizontal_border_padding(used: &UsedStyle, pad_basis: f64) -> f64 {
    used.border.horizontal()
        + padding_px(
            &used.padding.left,
            used.font_size,
            used.root_font_size,
            pad_basis,
        )
        + padding_px(
            &used.padding.right,
            used.font_size,
            used.root_font_size,
            pad_basis,
        )
}

pub(crate) fn definite_content_width(used: &UsedStyle, basis: Option<f64>) -> Option<f64> {
    let spec = resolve_specified(&used.width, used.font_size, used.root_font_size, basis);
    let pad_basis = basis.unwrap_or(0.0);
    let extra = horizontal_border_padding(used, pad_basis);
    if let Some(width) = content_width_spec(spec, used.box_sizing, extra) {
        return Some(width);
    }
    if matches!(used.width, Specified::Auto)
        && let Some(ratio) = used.aspect_ratio
    {
        let h_spec = resolve_specified(&used.height, used.font_size, used.root_font_size, None);
        let v_extra = used.border.vertical()
            + padding_px(
                &used.padding.top,
                used.font_size,
                used.root_font_size,
                pad_basis,
            )
            + padding_px(
                &used.padding.bottom,
                used.font_size,
                used.root_font_size,
                pad_basis,
            );
        if let Some(raw_h) = content_width_spec(h_spec, used.box_sizing, v_extra) {
            let min_h =
                resolve_specified(&used.min_height, used.font_size, used.root_font_size, None);
            let max_h =
                resolve_specified(&used.max_height, used.font_size, used.root_font_size, None);
            let min_px = content_width_spec(min_h, used.box_sizing, v_extra).unwrap_or(0.0);
            let max_px = content_width_spec(max_h, used.box_sizing, v_extra);
            let h = max_px.map_or(raw_h, |m| raw_h.min(m)).max(min_px);
            let transferred = match used.box_sizing {
                BoxSizing::BorderBox => ((h + v_extra) * ratio - extra).max(0.0),
                BoxSizing::ContentBox => (h * ratio).max(0.0),
            };
            return Some(transferred);
        }
    }
    None
}

pub(crate) fn horizontal_margin_box_extra(used: &UsedStyle) -> f64 {
    let font = used.font_size;
    let root = used.root_font_size;
    used.border.horizontal()
        + padding_px(&used.padding.left, font, root, 0.0)
        + padding_px(&used.padding.right, font, root, 0.0)
        + margin_px(&used.margin.left, font, root, 0.0).unwrap_or(0.0)
        + margin_px(&used.margin.right, font, root, 0.0).unwrap_or(0.0)
}
