use super::BlockContext;
use super::BoxMetrics;
use super::FloatPlace;
use super::FlowState;
use super::LaidBox;
use super::LineSplit;
use super::StaticAnchor;
use super::border_box_height;
use super::fragment_kind;
use super::inline_items;
use super::inner_resume;
use super::layout_block;
use super::layout_block_contents;
use super::layout_in_context;
use super::line_resume;
use super::margin_or_zero;
use super::place_floated;
use super::positioned::note_grouped_static;
use super::positioned::note_ifc_static_absolutes;
use super::positioned::place_absolutes;
use super::positioned::static_position_inline_level;
use super::record_query_container;
use super::record_sticky;
use super::resume_index;
use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::Clear;
use crate::exclusion::ExclusionSpace;
use crate::flow::Collapse;
use crate::flow::EPS;
use crate::flow::content_width_spec;
use crate::flow::relative_shift;
use crate::flow::shift_fragment;
use crate::fragment::PhysicalRect;
use crate::fragment::{Fragment, FragmentKind};
use crate::inline;
use crate::inline::InlineBody;
use crate::inline::InlineItem;
use crate::inline::LineContext;
use crate::inline::RelEdge;
use crate::token::BreakToken;
use crate::tree::ElementNode;
use crate::tree::Node;
use crate::used::BreakMode;
use crate::used::Display;
use crate::used::Inherited;
use crate::used::Position;
use crate::used::Role;
use crate::used::UsedStyle;
use crate::used::WhiteSpace;
use crate::used::anonymous_style;
use crate::used::anonymous_table_style;
use crate::used::establishes_bfc;
use crate::used::is_atomic_inline;
use crate::used::is_block_level;
use crate::used::is_table_internal;
use crate::used::margin_px;
use crate::used::padding_px;
use crate::used::resolve;
use crate::used::resolve_cached;
use crate::used::resolve_specified;
use ae_base::NodeSlot;
use ae_style::PropertyValue;
use ae_style::computed::ComputedStyle;
use ae_text::FontSet;
use std::collections::BTreeMap;
use std::rc::Rc;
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

pub(super) fn element_is_ifc(
    element: &ElementNode<'_>,
    inherited: &Inherited,
) -> Result<bool, LayoutError> {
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
    initial_inherited: &Inherited,
) -> Result<bool, LayoutError> {
    let mut stack = vec![(node, *initial_inherited)];
    while let Some((current, inherited)) = stack.pop() {
        for child in current.children.iter().rev() {
            let Node::Element(element) = child else {
                continue;
            };
            let used = resolve(element.style, &inherited)?;
            if used.display == Display::None
                || used.position.is_out_of_flow()
                || used.float_side.is_some()
            {
                continue;
            }
            if is_block_level(used.display) {
                return Ok(true);
            }
            if used.display == Display::Inline {
                stack.push((element, inherited.child(&used)));
            }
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

pub(super) fn layout_as_ifc(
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

pub(super) fn layout_run(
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

pub(super) fn layout_grouped(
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
                            wraps: soft_wraps(element, &ctx.inherited)?,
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

pub(super) struct InlineEmit<'a> {
    pub(super) fonts: &'a FontSet,
    pub(super) basis: f64,
    pub(super) ancestors: &'a [RelEdge],
    /// Grouping inline ancestors already entered, outer to inner.
    pub(super) effect_groups: &'a [NodeSlot],
    /// Whether the containing element's `white-space` allows a break between
    /// its atomic inline children.
    pub(super) wraps: bool,
}

/// Whether `element`'s `white-space` allows soft wraps (CSS Text 3 §5.1).
pub(super) fn soft_wraps(
    element: &ElementNode<'_>,
    inherited: &Inherited,
) -> Result<bool, LayoutError> {
    let used = resolve(element.style, inherited)?;
    Ok(!matches!(
        used.white_space,
        WhiteSpace::Nowrap | WhiteSpace::Pre
    ))
}

/// Whether this inline's opacity or filter must group a descendant float.
///
/// Spec: CSS Color 3 §3.2 and CSS Filter Effects 1 §2. A value paint cannot
/// represent still groups, because paint suppresses the descendants of a box
/// with that value rather than painting them ungrouped.
pub(super) fn inline_effect_group(style: &ComputedStyle) -> bool {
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
pub(super) fn push_inline<'a>(
    element: &'a ElementNode<'a>,
    origin: usize,
    inherited: &Inherited,
    items: &mut Vec<InlineItem<'a>>,
    path: &[usize],
    emit: &InlineEmit<'_>,
) -> Result<(), LayoutError> {
    LayoutError::check_stack()?;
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
        if crate::error::fallback_enabled() {
            crate::error::record_fallback();
        } else {
            return Err(LayoutError::unsupported("position", "sticky"));
        }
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
                wraps: emit.wraps,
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
        let mut edge = rel_edge(path, is_relative, &used, emit.fonts, emit.basis);
        edge.cloned = inline::clones_decorations(element.style);
        edges.push(edge);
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
                        wraps: !matches!(used.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre),
                    },
                )?;
            }
        }
    }
    if track_edges {
        stamp_rel_ends(items, before, origin, path, &edges);
    }
    // The break before an inline's first content belongs to the element around
    // it, not to the inline itself (CSS Text 3 §5.1: nearest common ancestor).
    let first = items[before..]
        .iter_mut()
        .map(|item| &mut item.body)
        .find(|body| matches!(body, InlineBody::Text { .. } | InlineBody::Atomic { .. }));
    if let Some(InlineBody::Atomic { wraps, .. }) = first {
        *wraps = emit.wraps;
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
        wraps: soft_wraps(element, inherited)?,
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
        cloned: false,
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

/// Wraps the block fragments just placed for a split inline in one boundary
/// fragment carrying the inline element's identity and style. Paint installs
/// the inline element's transform context there, so its DOM descendants are
/// flattened at the inline element even though the box tree splits around
/// them (CSS Transforms 2 §4, CSS 2.2 §9.2.1.1).
fn wrap_inline_boundary(state: &mut FlowState, before: usize, node: &ElementNode<'_>) {
    let Some(slot) = node.node else {
        return;
    };
    if state.children.len() <= before {
        return;
    }
    let children = state.children.split_off(before);
    let mut rect = children[0].rect;
    for child in &children[1..] {
        let x = rect.x.min(child.rect.x);
        let y = rect.y.min(child.rect.y);
        let right = (rect.x + rect.width).max(child.rect.x + child.rect.width);
        let bottom = (rect.y + rect.height).max(child.rect.y + child.rect.height);
        rect = PhysicalRect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0));
    }
    let mut wrapper = Fragment::new(FragmentKind::InlineBoundary, rect, Some(slot));
    wrapper.children = children;
    state.children.push(wrapper);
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
    LayoutError::check_stack()?;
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
        wraps: soft_wraps(flow.element, &flow.env.ctx.inherited)?,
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
                    wrap_inline_boundary(flow.state, before, node);
                    record_new_fragments(track_relative, &mut rel_bounds, flow.state, before);
                    if flow.state.break_token.is_some() {
                        break;
                    }
                } else if inline_contains_block(nested, &inherited.child(&used))? {
                    let before = flow.state.children.len();
                    push_mixed_inline(nested, origin, &child_path, flow, &groups)?;
                    wrap_inline_boundary(flow.state, before, node);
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
pub(super) fn layout_anonymous_run(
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

pub(super) fn adopt_child(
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

pub(super) fn apply_forced_inline(
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    metrics: &mut BoxMetrics,
) {
    let Some(content) = ctx.forced_content_width else {
        return;
    };
    let content = content.max(0.0);
    let extra = style.border.horizontal() + metrics.padding.horizontal();
    metrics.solved.content = content;
    metrics.solved.border_box = content + extra;
}

pub(super) fn finish_box(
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
