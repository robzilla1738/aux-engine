#![forbid(unsafe_code)]

//! Block formatting and float placement.
//!
//! Spec: CSS 2.2 §9.4.1 (block formatting), §8.3.1 (collapsing margins),
//! §9.5 and §9.5.2 (floats and clearance), §10.3.3, §10.3.5, §10.6.3, §10.6.7;
//! CSS Display 3 §2.7 (blockification); CSS Fragmentation 3 §4 (break tokens).

use ae_text::FontSet;

use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::{Clear, ExclusionSpace};
use crate::flow::{
    Collapse, EPS, FloatEnv, InlineSolve, SolvedInline, content_width_spec, float_origin,
    relative_shift, shift_fragment, solve_inline,
};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use crate::inline::{self, InlineBody, InlineItem, LineContext};
use crate::token::BreakToken;
use crate::tree::{ElementNode, Node};
use crate::used::{
    BreakMode, Display, Edges, Inherited, Role, SpecifiedPx, UsedStyle, anonymous_style, blockify,
    establishes_bfc, margin_px, padding_px, resolve, resolve_specified,
};

pub(crate) struct BlockContext<'a> {
    pub fonts: &'a FontSet,
    pub constraint: &'a ConstraintSpace,
    pub role: Role,
    pub resume: Option<&'a BreakToken>,
    pub inherited: &'a Inherited,
}

pub(crate) struct LaidBox {
    pub fragment: Fragment,
    pub margin_top: Collapse,
    pub margin_bottom: Collapse,
    pub margin_left: f64,
    pub margin_right: f64,
    pub through: bool,
    pub floats: Vec<Fragment>,
    pub break_token: Option<BreakToken>,
}

pub(crate) struct FloatPlace<'a> {
    pub fonts: &'a FontSet,
    pub inherited: &'a Inherited,
    pub cb_width: f64,
    pub percentage_block: Option<f64>,
    pub content_left: f64,
    pub content_right: f64,
    pub y0: f64,
}

pub(crate) fn layout_block(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    exclusions: &mut ExclusionSpace,
) -> Result<LaidBox, LayoutError> {
    let mut style = resolve(element.style, ctx.inherited)?;
    style.display = blockify(style.display, ctx.role);
    if style.display == Display::None {
        return Ok(empty_box());
    }
    if style.display == Display::Inline {
        return Err(LayoutError::unsupported("display", "inline"));
    }
    let is_bfc = establishes_bfc(&style, ctx.role);
    let box_metrics = solve_box(&style, ctx, element)?;
    let content_y = top_inset(&style, &box_metrics, ctx.resume.is_none());
    let mut own = ExclusionSpace::new();
    let flow_exclusions = if is_bfc { &mut own } else { exclusions };
    let bfc_origin = if is_bfc {
        (0.0, 0.0)
    } else {
        (
            ctx.constraint.bfc_inline_offset,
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
    if element_is_ifc(element, ctx.inherited)? {
        layout_as_ifc(
            element,
            ctx,
            &style,
            &box_metrics,
            flow_exclusions,
            &mut state,
        )?;
    } else {
        layout_grouped(element, &env, flow_exclusions, &mut state)?;
    }
    Ok(finish_box(&env, is_bfc, flow_exclusions, state))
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
    };
    let ctx = BlockContext {
        fonts: place.fonts,
        constraint: &constraint,
        role: Role::Float,
        resume: None,
        inherited: place.inherited,
    };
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
    shift_fragment(&mut laid.fragment, x, y);
    if !matches!(laid.fragment.kind, FragmentKind::Float { .. }) {
        laid.fragment.kind = FragmentKind::Float { side: request.side };
    }
    Ok(laid.fragment)
}

struct BoxMetrics {
    solved: SolvedInline,
    padding: Edges<f64>,
    content_height: Option<f64>,
    min_height: f64,
    max_height: Option<f64>,
}

struct FlowState {
    children: Vec<Fragment>,
    floats: Vec<Fragment>,
    cursor: f64,
    pending: Collapse,
    exported_top: Option<Collapse>,
    break_token: Option<BreakToken>,
    placed_in_flow: bool,
    saw_clearance: bool,
    saw_line: bool,
}

impl FlowState {
    fn new(cursor: f64) -> Self {
        Self {
            children: Vec::new(),
            floats: Vec::new(),
            cursor,
            pending: Collapse::zero(),
            exported_top: None,
            break_token: None,
            placed_in_flow: false,
            saw_clearance: false,
            saw_line: false,
        }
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
    let padding = Edges {
        top: padding_px(&style.padding.top, font, root, basis),
        right: padding_px(&style.padding.right, font, root, basis),
        bottom: padding_px(&style.padding.bottom, font, root, basis),
        left: padding_px(&style.padding.left, font, root, basis),
    };
    let extra = style.border.horizontal() + padding.horizontal();
    let specified = resolve_specified(&style.width, font, root, Some(basis));
    let width = content_width_spec(specified, style.box_sizing, extra);
    let shrink = ctx.role == Role::Float && width.is_none();
    let (min_content, max_content) = if shrink {
        intrinsic_inline(element, ctx.fonts, ctx.inherited)?
    } else {
        (0.0, 0.0)
    };
    let min_width = match resolve_specified(&style.min_width, font, root, Some(basis)) {
        SpecifiedPx::Px(value) => value.max(0.0),
        SpecifiedPx::Auto | SpecifiedPx::None => 0.0,
    };
    let max_width = resolve_specified(&style.max_width, font, root, Some(basis)).px();
    let solved = solve_inline(&InlineSolve {
        containing: ctx.constraint.available_inline,
        width,
        margin_left: margin_px(&style.margin.left, font, root, basis),
        margin_right: margin_px(&style.margin.right, font, root, basis),
        extra,
        min_width,
        max_width,
        min_content,
        max_content,
        shrink,
        float_box: ctx.role == Role::Float,
        ltr: style.direction == ae_text::BaseDirection::Ltr,
    });
    let block_basis = ctx.constraint.percentage_block_basis;
    let height_spec = resolve_specified(&style.height, font, root, block_basis);
    let vertical_extra = style.border.vertical() + padding.vertical();
    let content_height = content_width_spec(height_spec, style.box_sizing, vertical_extra);
    let min_height = match resolve_specified(&style.min_height, font, root, block_basis) {
        SpecifiedPx::Px(value) => value.max(0.0),
        SpecifiedPx::Auto | SpecifiedPx::None => 0.0,
    };
    let max_height = resolve_specified(&style.max_height, font, root, block_basis).px();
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

fn element_is_ifc(element: &ElementNode<'_>, inherited: &Inherited) -> Result<bool, LayoutError> {
    for child in &element.children {
        if is_in_flow_block(child, inherited)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_in_flow_block(node: &Node<'_>, inherited: &Inherited) -> Result<bool, LayoutError> {
    let Node::Element(element) = node else {
        return Ok(false);
    };
    let used = resolve(element.style, inherited)?;
    if used.display == Display::None || used.float_side.is_some() {
        return Ok(false);
    }
    Ok(matches!(used.display, Display::Block | Display::FlowRoot))
}

fn layout_as_ifc(
    element: &ElementNode<'_>,
    ctx: &BlockContext<'_>,
    style: &UsedStyle,
    metrics: &BoxMetrics,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let items = inline_items(element, ctx.inherited)?;
    let line_ctx = LineContext {
        block: style,
        constraint: ctx.constraint,
        fonts: ctx.fonts,
        inherited: ctx.inherited,
        content_width: metrics.solved.content,
        content_x: style.border.left + metrics.padding.left,
        content_y: state.cursor,
    };
    let lines = inline::layout_lines(&items, &line_ctx, exclusions, line_resume(ctx.resume))?;
    if !lines.lines.is_empty() {
        state.saw_line = true;
        state.placed_in_flow = true;
    }
    state.children.extend(lines.lines);
    state.floats.extend(lines.floats);
    state.cursor = lines.end_y;
    state.break_token = lines.break_token.map(|token| BreakToken::Block {
        child_index: items.first().map_or(0, |item| item.origin),
        inner: Some(Box::new(token)),
    });
    Ok(())
}

struct BoxEnv<'a> {
    ctx: &'a BlockContext<'a>,
    style: &'a UsedStyle,
    metrics: &'a BoxMetrics,
    bfc_origin: (f64, f64),
}

fn layout_grouped(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let start = resume_index(ctx.resume);
    let mut run: Vec<InlineItem<'_>> = Vec::new();
    let mut run_has_inline = false;
    for (index, child) in element.children.iter().enumerate() {
        if index < start {
            continue;
        }
        match classify(child, element, ctx.inherited)? {
            ChildKind::Skip => {}
            ChildKind::Float(node) => {
                run.push(InlineItem {
                    origin: index,
                    body: InlineBody::Float(node),
                });
            }
            ChildKind::Inline(node) => {
                run_has_inline = true;
                push_inline(node, index, ctx.inherited, &mut run)?;
            }
            ChildKind::Text(text) => {
                run_has_inline = true;
                run.push(InlineItem {
                    origin: index,
                    body: InlineBody::Text {
                        text,
                        style: element.style,
                        inherited: *ctx.inherited,
                    },
                });
            }
            ChildKind::Block(node) => {
                flush_run(element, env, exclusions, state, &mut run, run_has_inline)?;
                run_has_inline = false;
                if state.break_token.is_some() {
                    break;
                }
                place_block_child(node, index, env, exclusions, state)?;
                if state.break_token.is_some() {
                    break;
                }
            }
        }
    }
    flush_run(element, env, exclusions, state, &mut run, run_has_inline)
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
    _parent: &'a ElementNode<'a>,
    inherited: &Inherited,
) -> Result<ChildKind<'a>, LayoutError> {
    match node {
        Node::Text(text) => Ok(ChildKind::Text(text)),
        Node::Element(element) => {
            let used = resolve(element.style, inherited)?;
            if used.display == Display::None {
                return Ok(ChildKind::Skip);
            }
            if used.float_side.is_some() {
                return Ok(ChildKind::Float(element));
            }
            match used.display {
                Display::None => Ok(ChildKind::Skip),
                Display::Block | Display::FlowRoot => Ok(ChildKind::Block(element)),
                Display::Inline | Display::InlineBlock => Ok(ChildKind::Inline(element)),
            }
        }
    }
}

fn push_inline<'a>(
    element: &'a ElementNode<'a>,
    origin: usize,
    inherited: &Inherited,
    items: &mut Vec<InlineItem<'a>>,
) -> Result<(), LayoutError> {
    let used = resolve(element.style, inherited)?;
    if used.float_side.is_some() {
        items.push(InlineItem {
            origin,
            body: InlineBody::Float(element),
        });
        return Ok(());
    }
    if used.display == Display::InlineBlock {
        items.push(InlineItem {
            origin,
            body: InlineBody::Atomic(element),
        });
        return Ok(());
    }
    if matches!(used.display, Display::Block | Display::FlowRoot) {
        return Err(LayoutError::unsupported("display", "block"));
    }
    let next = inherited.child(&used);
    if element.children.is_empty() {
        return Ok(());
    }
    for child in &element.children {
        match child {
            Node::Text(text) => items.push(InlineItem {
                origin,
                body: InlineBody::Text {
                    text,
                    style: element.style,
                    inherited: next,
                },
            }),
            Node::Element(nested) => push_inline(nested, origin, &next, items)?,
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
    let items = std::mem::take(run);
    let anon_style = anonymous_style(element.style);
    let mut children = Vec::new();
    for item in &items {
        match &item.body {
            InlineBody::Text { text, .. } => children.push(Node::Text(text)),
            InlineBody::Float(node) | InlineBody::Atomic(node) => {
                children.push(Node::Element((*node).clone()));
            }
        }
    }
    let anon = ElementNode {
        style: &anon_style,
        children,
    };
    let laid = layout_child(&anon, env, exclusions, state, Role::Anonymous, None)?;
    adopt_child(laid, Clear::None, env, exclusions, state);
    Ok(())
}

fn place_block_child(
    element: &ElementNode<'_>,
    index: usize,
    env: &BoxEnv<'_>,
    exclusions: &mut ExclusionSpace,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let used = resolve(element.style, &ctx.inherited.child(style))?;
    if should_break_before(state, ctx, &used) {
        state.break_token = Some(BreakToken::Block {
            child_index: index,
            inner: None,
        });
        return Ok(());
    }
    let inner = if resume_index(ctx.resume) == index {
        inner_resume(ctx.resume)
    } else {
        None
    };
    let snapshot = exclusions.clone();
    let laid = layout_child(element, env, exclusions, state, Role::InFlow, inner)?;
    if let Some(limit) = ctx.constraint.fragmentainer_block_size {
        let end =
            state.cursor + state.pending.adjoin(laid.margin_top).size() + laid.fragment.rect.height;
        let at_start = !state.placed_in_flow && state.children.is_empty();
        if !at_start && end > limit + EPS && laid.break_token.is_none() {
            *exclusions = snapshot;
            state.break_token = Some(BreakToken::Block {
                child_index: index,
                inner: None,
            });
            return Ok(());
        }
    }
    if laid.break_token.is_some() {
        let token = laid.break_token.clone();
        adopt_child(laid, used.clear, env, exclusions, state);
        state.break_token = Some(BreakToken::Block {
            child_index: index,
            inner: token.map(Box::new),
        });
        return Ok(());
    }
    adopt_child(laid, used.clear, env, exclusions, state);
    // CSS Break 3: a forced break-after ends this fragmentainer after the box.
    if used.break_after == BreakMode::Forced && ctx.constraint.fragmentainer_block_size.is_some() {
        state.break_token = Some(BreakToken::Block {
            child_index: index.saturating_add(1),
            inner: None,
        });
    }
    Ok(())
}

fn should_break_before(state: &FlowState, ctx: &BlockContext<'_>, used: &UsedStyle) -> bool {
    let Some(limit) = ctx.constraint.fragmentainer_block_size else {
        return false;
    };
    let at_start = !state.placed_in_flow && state.children.is_empty();
    if at_start {
        return false;
    }
    if used.break_before == BreakMode::Forced {
        return true;
    }
    let Some(height) = metrics_border_height(used, ctx) else {
        return false;
    };
    let end = state.cursor + height;
    used.break_inside == BreakMode::Avoid && end > limit + EPS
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
    let place = FloatPlace {
        fonts: ctx.fonts,
        inherited: &ctx.inherited.child(style),
        cb_width: metrics.solved.content,
        percentage_block: ctx.constraint.percentage_block_basis,
        content_left,
        content_right: content_left + metrics.solved.content,
        y0: bfc_origin.1 + state.cursor,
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
    role: Role,
    resume: Option<&BreakToken>,
) -> Result<LaidBox, LayoutError> {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let bfc_origin = env.bfc_origin;
    let constraint = ConstraintSpace {
        available_inline: metrics.solved.content,
        available_block: metrics.content_height,
        percentage_inline_basis: metrics.solved.content,
        percentage_block_basis: metrics
            .content_height
            .or(ctx.constraint.percentage_block_basis),
        bfc_inline_offset: bfc_origin.0 + style.border.left + metrics.padding.left,
        bfc_block_offset: bfc_origin.1 + state.cursor,
        fragmentainer_block_size: ctx
            .constraint
            .fragmentainer_block_size
            .map(|limit| (limit - state.cursor).max(0.0)),
    };
    let child_ctx = BlockContext {
        fonts: ctx.fonts,
        constraint: &constraint,
        role,
        resume,
        inherited: &ctx.inherited.child(style),
    };
    if role == Role::Anonymous {
        return layout_block(element, &child_ctx, exclusions);
    }
    let used = resolve(element.style, child_ctx.inherited)?;
    if establishes_bfc(&used, Role::InFlow) {
        let mut fresh = ExclusionSpace::new();
        layout_block(element, &child_ctx, &mut fresh)
    } else {
        layout_block(element, &child_ctx, exclusions)
    }
}

fn adopt_child(
    mut laid: LaidBox,
    clear: crate::exclusion::Clear,
    env: &BoxEnv<'_>,
    exclusions: &ExclusionSpace,
    state: &mut FlowState,
) {
    let style = env.style;
    let metrics = env.metrics;
    let role = env.ctx.role;
    let bfc_y = env.bfc_origin.1;
    let collapse_top = !establishes_bfc(style, role)
        && style.border.top <= EPS
        && metrics.padding.top <= EPS
        && metrics.min_height <= EPS;
    let border_y = flow_border_y(state, &laid, clear, collapse_top, style, bfc_y, exclusions);
    let x = style.border.left + metrics.padding.left + laid.margin_left;
    shift_fragment(&mut laid.fragment, x, border_y);
    state.floats.extend(laid.floats);
    state.children.push(laid.fragment);
}

fn flow_border_y(
    state: &mut FlowState,
    laid: &LaidBox,
    clear: crate::exclusion::Clear,
    can_top: bool,
    style: &UsedStyle,
    bfc_y: f64,
    exclusions: &ExclusionSpace,
) -> f64 {
    if laid.through && clear == crate::exclusion::Clear::None {
        state.pending = state
            .pending
            .adjoin(laid.margin_top.adjoin(laid.margin_bottom));
        return state.cursor;
    }
    let own_top = Collapse::from_margin(margin_or_zero(&style.margin.top, style));
    let limit = exclusions.clear_limit(clear);
    let tentative = state.cursor + state.pending.adjoin(laid.margin_top).size();
    let separated = clear != crate::exclusion::Clear::None && bfc_y + tentative + EPS < limit;
    let border_y = if !state.placed_in_flow && can_top && !separated {
        state.exported_top = Some(own_top.adjoin(state.pending).adjoin(laid.margin_top));
        state.pending = Collapse::zero();
        state.cursor
    } else if separated {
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
        tentative
    };
    state.placed_in_flow = true;
    state.cursor = border_y + laid.fragment.rect.height;
    state.pending = laid.margin_bottom;
    border_y
}

fn finish_box(
    env: &BoxEnv<'_>,
    is_bfc: bool,
    exclusions: &ExclusionSpace,
    mut state: FlowState,
) -> LaidBox {
    let ctx = env.ctx;
    let style = env.style;
    let metrics = env.metrics;
    let font = style.font_size;
    let root = style.root_font_size;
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
        state.break_token.is_some(),
        is_bfc,
    );
    let through = !state.placed_in_flow
        && !state.saw_line
        && !state.saw_clearance
        && metrics.content_height.is_none()
        && style.border.vertical() <= EPS
        && metrics.padding.vertical() <= EPS
        && metrics.min_height <= EPS;
    let exported_top = if through {
        margin_top.adjoin(state.pending).adjoin(margin_bottom)
    } else {
        state.exported_top.unwrap_or(margin_top)
    };
    let kind = match ctx.role {
        Role::Anonymous => FragmentKind::AnonymousBlock,
        Role::Float => FragmentKind::Float {
            side: style
                .float_side
                .unwrap_or(crate::exclusion::FloatSide::Left),
        },
        Role::Root | Role::InFlow => FragmentKind::Block,
    };
    if is_bfc {
        state.children.append(&mut state.floats);
    }
    let mut fragment = Fragment::new(
        kind,
        PhysicalRect::new(
            0.0,
            0.0,
            metrics.solved.border_box,
            if through { 0.0 } else { border_height },
        ),
    );
    fragment.children = state.children;
    let (dx, dy) = relative_shift(
        style,
        ctx.constraint.percentage_inline_basis,
        ctx.constraint.percentage_block_basis,
    );
    shift_fragment(&mut fragment, dx, dy);
    LaidBox {
        fragment,
        margin_top: exported_top,
        margin_bottom: if through {
            Collapse::zero()
        } else {
            exported_bottom
        },
        margin_left: metrics.solved.margin_left,
        margin_right: metrics.solved.margin_right,
        through,
        floats: if is_bfc { Vec::new() } else { state.floats },
        break_token: state.break_token,
    }
}

fn border_box_height(
    style: &UsedStyle,
    metrics: &BoxMetrics,
    exclusions: &ExclusionSpace,
    flow_bottom: f64,
    first: bool,
    open_end: bool,
    is_bfc: bool,
) -> f64 {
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
        height = content + edges;
    }
    let min_border = metrics.min_height + style.border.vertical() + metrics.padding.vertical();
    height = height.max(min_border);
    if let Some(max) = metrics.max_height {
        height = height.min(max + style.border.vertical() + metrics.padding.vertical());
    }
    height
}

fn inline_items<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
) -> Result<Vec<InlineItem<'a>>, LayoutError> {
    let mut items = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) => items.push(InlineItem {
                origin: index,
                body: InlineBody::Text {
                    text,
                    style: element.style,
                    inherited: *inherited,
                },
            }),
            Node::Element(nested) => push_inline(nested, index, inherited, &mut items)?,
        }
    }
    Ok(items)
}

fn intrinsic_inline(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<(f64, f64), LayoutError> {
    let used = resolve(element.style, inherited)?;
    let mut min_content = 0.0_f64;
    let mut max_content = 0.0_f64;
    for child in &element.children {
        match child {
            Node::Text(text) => {
                let (min, max) = inline::measure_text(text, &used, fonts)?;
                min_content = min_content.max(min);
                max_content += max;
            }
            Node::Element(nested) => {
                let (min, max) = intrinsic_inline(nested, fonts, &inherited.child(&used))?;
                min_content = min_content.max(min);
                max_content = max_content.max(max);
            }
        }
    }
    let extra = used.border.horizontal();
    Ok((min_content + extra, max_content + extra))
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

fn margin_or_zero(spec: &crate::used::Specified, style: &UsedStyle) -> f64 {
    margin_px(spec, style.font_size, style.root_font_size, 0.0).unwrap_or(0.0)
}

fn empty_box() -> LaidBox {
    LaidBox {
        fragment: Fragment::new(FragmentKind::Block, PhysicalRect::new(0.0, 0.0, 0.0, 0.0)),
        margin_top: Collapse::zero(),
        margin_bottom: Collapse::zero(),
        margin_left: 0.0,
        margin_right: 0.0,
        through: true,
        floats: Vec::new(),
        break_token: None,
    }
}
