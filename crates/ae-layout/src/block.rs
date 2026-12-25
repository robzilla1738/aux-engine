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

mod flow;
mod intrinsic;
mod positioned;
mod vertical;

use std::collections::BTreeMap;
use std::rc::Rc;

use ae_style::ContainerBox;
use ae_text::FontSet;

use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::flow::{
    Collapse, FloatEnv, InlineSolve, SolvedInline, content_width_spec, float_origin,
    shift_fragment, solve_inline,
};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, SideEdges};
use crate::inline::{InlineBody, InlineItem};
use crate::token::BreakToken;
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    ContainerKind, Display, Edges, Inherited, Position, Role, UsedStyle, blockify, establishes_bfc,
    is_table_internal, margin_px, resolve, resolve_cached, resolve_specified,
};
pub(crate) use flow::BoxEnv;
pub(crate) use flow::ColumnRequest;
use flow::InlineEmit;
pub(crate) use flow::adopt_column;
use flow::apply_forced_inline;
pub(crate) use flow::collect_inline_items;
pub(crate) use flow::column_block_size;
use flow::element_is_ifc;
use flow::finish_box;
use flow::layout_as_ifc;
pub(crate) use flow::layout_column;
use flow::layout_grouped;
use flow::layout_run;
use flow::push_inline;
use intrinsic::apply_ratio_height;
pub(crate) use intrinsic::content_intrinsic;
pub(crate) use intrinsic::definite_content_width;
pub(crate) use intrinsic::flow_content_intrinsic_cached;
pub(crate) use intrinsic::horizontal_margin_box_extra;
pub(crate) use intrinsic::margin_box_intrinsic_cached;
use intrinsic::percentage_block_basis;
use intrinsic::resolve_content_bound;
pub(crate) use intrinsic::resolve_intrinsic_inline_bounds;
use intrinsic::resolve_intrinsic_spec;
use intrinsic::resolve_padding_edges;
use intrinsic::solve_box_intrinsics;
use intrinsic::transferred_width_from_height;
pub use positioned::forms_fixed_containing_block;
use positioned::layout_positioned_root;
use vertical::layout_vertical;
use vertical::vertical_mode;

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
    match layout_block_contents(element, ctx, exclusions, None) {
        Err(LayoutError::Unsupported { .. }) if crate::error::fallback_enabled() => {
            crate::error::record_fallback();
            Ok(empty_box())
        }
        other => other,
    }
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
    LayoutError::check_stack()?;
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
                    wraps: flow::soft_wraps(element, inherited)?,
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

pub(crate) fn empty_box() -> LaidBox {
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
