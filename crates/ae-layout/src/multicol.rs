#![forbid(unsafe_code)]

//! CSS Multi-column Layout for continuous and fragmented media.
//!
//! Spec: CSS Multicol 1 §2–§5. A block container with a non-`auto`
//! `column-count` or `column-width` is a multicol container and a BFC.
//! Used column count 1 stays normal block flow. `column-gap: normal` is
//! `1em`. In continuous media an auto height always balances. A definite
//! height honors `column-fill`.
//!
//! `column-span: all` ends the current row of column boxes, places the
//! spanning block across the container's content box, and starts a new row
//! below it (CSS Multicol 1 §5). Every row balances on its own.
//!
//! A multicol container laid out inside a fragmentainer only places the
//! columns that fit in the space it was given (CSS Multicol 1 §4 and CSS
//! Fragmentation 3 §4). Content left over stays for the next fragment, and
//! the container returns a [`BreakToken`] that resumes at that child.
//! A `solid` column rule is painted in the middle of each gap between column
//! boxes and does not take space. `none` and `hidden` paint nothing. Other
//! rule styles, and `column-fill: balance-all`, stay unsupported.

use std::ops::Range;

use ae_css::LengthPercentage;
use ae_style::computed::{ComputedStyle, PropertyValue};

use crate::block::{self, BoxEnv, ColumnRequest, FlowState};
use crate::error::LayoutError;
use crate::flow::{Collapse, EPS};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use crate::token::BreakToken;
use crate::tree::{ElementNode, Node};
use crate::used::{ColumnFill, ColumnSpec, Display, Inherited, UsedStyle, is_block_level, resolve};

const MAX_COLUMNS: u32 = 10_000;

/// Used column geometry for one multicol container.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UsedColumns {
    pub count: usize,
    pub width: f64,
    pub gap: f64,
    pub fill: ColumnFill,
    /// Used width of a solid rule, or `None` when the gap stays empty.
    rule_width: Option<f64>,
}

pub(crate) fn used_columns(
    style: &UsedStyle,
    computed: &ComputedStyle,
    available: f64,
) -> Result<Option<UsedColumns>, LayoutError> {
    if !style.columns.is_container() {
        return Ok(None);
    }
    let available = available.max(0.0);
    let gap = column_gap(computed, style.font_size, style.root_font_size, available)?;
    let (count, width) = solved_count(&style.columns, available, gap);
    if count < 2 {
        return Ok(None);
    }
    let rule_width = column_rule_width(computed, style.font_size, style.root_font_size)?;
    Ok(Some(UsedColumns {
        count,
        width,
        gap,
        fill: style.columns.fill,
        rule_width,
    }))
}

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
    columns: &UsedColumns,
) -> Result<(), LayoutError> {
    let start = state.cursor;
    let limit_end = env
        .ctx
        .constraint
        .fragmentainer_block_size
        .map(|limit| limit.max(start));
    let segments = segments(element, env)?;
    let resume_at = resume_index(env.ctx.resume);
    let hidden = hidden_style();
    let mut cursor = start;
    let mut token = None;
    let mut first = true;
    for segment in &segments {
        if let Some(index) = resume_at
            && segment.end() <= index
        {
            continue;
        }
        if !first
            && let Some(end) = limit_end
            && cursor >= end - EPS
        {
            token = Some(BreakToken::Block {
                child_index: segment.start(),
                inner: None,
            });
            break;
        }
        first = false;
        let placement = Placement {
            cursor,
            limit_end,
            resume: resume_at
                .filter(|index| segment.contains(*index))
                .and(env.ctx.resume),
        };
        match place_segment(element, env, state, columns, segment, &hidden, &placement)? {
            Placed::Fits(consumed) => cursor += consumed,
            Placed::Breaks(consumed) => {
                cursor += consumed;
                token.clone_from(&state.break_token);
                break;
            }
        }
    }
    let content_bottom = (cursor - start).max(0.0);
    let used = env
        .metrics
        .content_height
        .map_or(content_bottom, |height| content_bottom.max(height.max(0.0)));
    state.cursor = start + used;
    state.pending = Collapse::zero();
    state.placed_in_flow = true;
    state.break_token = token;
    Ok(())
}

/// One column row: a run of non-spanning children, or one spanning child.
#[derive(Debug, Clone)]
enum Segment {
    /// Children `start..end` flow into the columns of one row.
    Columns(Range<usize>),
    /// The single child at `index` spans the full content width.
    Span(usize),
}

impl Segment {
    fn start(&self) -> usize {
        match self {
            Self::Columns(range) => range.start,
            Self::Span(index) => *index,
        }
    }

    fn end(&self) -> usize {
        match self {
            Self::Columns(range) => range.end,
            Self::Span(index) => index.saturating_add(1),
        }
    }

    fn contains(&self, index: usize) -> bool {
        match self {
            Self::Columns(range) => range.contains(&index),
            Self::Span(span) => *span == index,
        }
    }
}

/// Splits the container's children at every `column-span: all` box.
///
/// Spec: CSS Multicol 1 §5. A spanning box interrupts the column boxes; the
/// content before and after it forms two independent column rows.
fn segments(element: &ElementNode<'_>, env: &BoxEnv<'_>) -> Result<Vec<Segment>, LayoutError> {
    let inherited = env.ctx.inherited.child(env.style);
    let mut segments = Vec::new();
    let mut run_start = None;
    for (index, child) in element.children.iter().enumerate() {
        if spans_columns(child, &inherited)? {
            if let Some(start) = run_start.take() {
                segments.push(Segment::Columns(start..index));
            }
            segments.push(Segment::Span(index));
        } else if run_start.is_none() {
            run_start = Some(index);
        }
    }
    if let Some(start) = run_start {
        segments.push(Segment::Columns(start..element.children.len()));
    }
    Ok(segments)
}

/// Whether a child starts a spanning box (`column-span: all`).
///
/// Spec: CSS Multicol 1 §5. Only an in-flow block-level child spans; a float
/// or out-of-flow box keeps its own placement and stays in the column row.
fn spans_columns(node: &Node<'_>, inherited: &Inherited) -> Result<bool, LayoutError> {
    let Node::Element(element) = node else {
        return Ok(false);
    };
    let declaring = matches!(
        element.style.get("column-span"),
        Some(PropertyValue::Keyword(keyword)) if keyword == "all"
    );
    if !declaring {
        return Ok(false);
    }
    let used = resolve(element.style, inherited)?;
    Ok(used.display != Display::None
        && used.float_side.is_none()
        && !used.position.is_out_of_flow()
        && is_block_level(used.display))
}

/// Outcome of placing one segment.
enum Placed {
    /// The segment fit in the available fragmentainer.
    Fits(f64),
    /// The segment left a resume token for the next fragment.
    Breaks(f64),
}

/// Where the current segment starts and how much space this fragment has.
struct Placement<'a> {
    /// Container content-box block coordinate where the row starts.
    cursor: f64,
    /// End of the available fragmentainer in the same coordinate space.
    limit_end: Option<f64>,
    /// Resume point when this is the segment the previous fragment broke in.
    resume: Option<&'a BreakToken>,
}

/// Places one segment into `state` and reports the block size it consumed.
///
/// Children outside the segment become empty boxes that are skipped, so the
/// synthetic element keeps the container's child indexes. Break tokens and
/// recorded paths therefore stay relative to the real container.
fn place_segment(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
    columns: &UsedColumns,
    segment: &Segment,
    hidden: &ComputedStyle,
    placement: &Placement<'_>,
) -> Result<Placed, LayoutError> {
    match segment {
        Segment::Columns(range) => {
            let synthetic = synthetic(element, range.clone(), hidden);
            let packed = pack(
                &synthetic,
                env,
                columns,
                placement.cursor,
                placement.resume,
                placement.limit_end,
            )?;
            // The rule sits under this segment's columns. Earlier segments stay
            // before it, and the columns that follow paint over an overlap.
            let gaps = packed.pieces.len().saturating_sub(1);
            insert_column_rules(
                state,
                element,
                env,
                columns,
                placement.cursor,
                packed.block_size,
                gaps,
            );
            for (index, piece) in packed.pieces.into_iter().enumerate() {
                let dx = count_px(index) * (columns.width + columns.gap);
                block::adopt_column(state, piece, dx);
            }
            state.break_token = packed.resume;
            if packed.leftover {
                Ok(Placed::Breaks(packed.block_size))
            } else {
                Ok(Placed::Fits(packed.block_size))
            }
        }
        Segment::Span(index) => {
            let synthetic = synthetic(element, *index..index.saturating_add(1), hidden);
            let cursor = placement.cursor;
            let fragmentainer = placement.limit_end.map(|end| (end - cursor).max(0.0));
            let piece = block::layout_column(
                &synthetic,
                env,
                &ColumnRequest {
                    content_width: env.metrics.solved.content,
                    fragmentainer,
                    resume: placement.resume,
                    content_start: cursor,
                },
            )?;
            let block_size = block::column_block_size(&piece, cursor);
            let token = piece.break_token.clone();
            block::adopt_column(state, piece, 0.0);
            state.break_token = token;
            if state.break_token.is_some() {
                Ok(Placed::Breaks(block_size))
            } else {
                Ok(Placed::Fits(block_size))
            }
        }
    }
}

fn synthetic<'b>(
    element: &ElementNode<'b>,
    range: Range<usize>,
    hidden: &'b ComputedStyle,
) -> ElementNode<'b> {
    let children = element
        .children
        .iter()
        .enumerate()
        .map(|(index, child)| {
            if range.contains(&index) {
                child.clone()
            } else {
                match child {
                    Node::Element(_) => Node::Element(ElementNode {
                        name: "",
                        style: hidden,
                        node: None,
                        first_line: None,
                        marker: None,
                        children: Vec::new(),
                    }),
                    Node::Text(_) => Node::Text(""),
                }
            }
        })
        .collect();
    ElementNode {
        name: element.name,
        style: element.style,
        node: element.node,
        first_line: element.first_line,
        marker: element.marker,
        children,
    }
}

fn hidden_style() -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    properties.insert("display", PropertyValue::Keyword("none".to_owned()));
    ComputedStyle {
        properties,
        had_invalid_var: false,
        ..ComputedStyle::default()
    }
}

/// Used width of a solid column rule, or `None` when the rule paints nothing.
///
/// `medium` is 3px, `thin` 1px, and `thick` 5px, matching border widths.
/// A percentage has no column-rule basis here and is rejected rather than
/// painted at the medium width. Zero width paints nothing.
fn column_rule_width(
    style: &ComputedStyle,
    font_size: f64,
    root_font_size: f64,
) -> Result<Option<f64>, LayoutError> {
    let keyword = match style.get("column-rule-style") {
        None => return Ok(None),
        Some(PropertyValue::Keyword(keyword)) => keyword.as_str(),
        Some(other) => {
            return Err(LayoutError::unsupported(
                "column-rule-style",
                &other.serialize(),
            ));
        }
    };
    if keyword == "none" || keyword == "hidden" {
        return Ok(None);
    }
    if keyword != "solid" {
        return Err(LayoutError::unsupported("column-rule-style", keyword));
    }
    let width = match style.get("column-rule-width") {
        None => 3.0,
        Some(PropertyValue::Keyword(keyword)) if keyword == "thin" => 1.0,
        Some(PropertyValue::Keyword(keyword)) if keyword == "medium" => 3.0,
        Some(PropertyValue::Keyword(keyword)) if keyword == "thick" => 5.0,
        Some(PropertyValue::LengthPercentage(length)) => {
            if let LengthPercentage::Percentage(value) = length {
                return Err(LayoutError::unsupported(
                    "column-rule-width",
                    &format!("{value}%"),
                ));
            }
            let Some(px) =
                crate::used::resolve_length_for(style, length, font_size, root_font_size, None)
            else {
                return Err(LayoutError::unsupported("column-rule-width", "length"));
            };
            px.max(0.0)
        }
        Some(other) => {
            return Err(LayoutError::unsupported(
                "column-rule-width",
                &other.serialize(),
            ));
        }
    };
    Ok((width > 0.0).then_some(width))
}

fn insert_column_rules(
    state: &mut FlowState,
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    y: f64,
    height: f64,
    gaps: usize,
) {
    let Some(width) = columns.rule_width else {
        return;
    };
    if gaps == 0 || width <= 0.0 || height <= 0.0 {
        return;
    }
    let content_x = env.style.border.left + env.metrics.padding.left;
    let mut rules = Vec::with_capacity(gaps);
    for index in 0..gaps {
        let i = count_px(index);
        let gap_start = content_x + (i + 1.0) * columns.width + i * columns.gap;
        let x = gap_start + (columns.gap - width) / 2.0;
        rules.push(Fragment::new(
            FragmentKind::ColumnRule,
            PhysicalRect::new(x, y, width, height),
            element.node,
        ));
    }
    let at = state.children.len();
    state.children.splice(at..at, rules);
}

fn resume_index(token: Option<&BreakToken>) -> Option<usize> {
    match token {
        Some(BreakToken::Block { child_index, .. }) => Some(*child_index),
        _ => None,
    }
}

fn solved_count(spec: &ColumnSpec, available: f64, gap: f64) -> (usize, f64) {
    match (spec.count, spec.width) {
        (None, None) => (1, available),
        (Some(count), None) => {
            let count = count_usize(count).clamp(1, max_columns());
            (count, stretched_width(available, gap, count))
        }
        (count, Some(specified)) => {
            let fit = columns_that_fit(available, gap, specified.max(0.0));
            let count = count.map_or(fit, |wanted| fit.min(count_usize(wanted)).max(1));
            (count, stretched_width(available, gap, count))
        }
    }
}

fn column_gap(
    style: &ComputedStyle,
    font: f64,
    root: f64,
    available: f64,
) -> Result<f64, LayoutError> {
    let Some(value) = style.get("column-gap") else {
        return Ok(font);
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "normal" => Ok(font),
        PropertyValue::LengthPercentage(length) => {
            Ok(
                crate::used::resolve_length_for(style, length, font, root, Some(available))
                    .unwrap_or(0.0)
                    .max(0.0),
            )
        }
        PropertyValue::Percentage(percent) => Ok((available * percent / 100.0).max(0.0)),
        other => Err(LayoutError::unsupported("column-gap", &other.serialize())),
    }
}

struct Pack {
    pieces: Vec<FlowState>,
    block_size: f64,
    leftover: bool,
    resume: Option<BreakToken>,
}

fn pack(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    resume: Option<&BreakToken>,
    limit_end: Option<f64>,
) -> Result<Pack, LayoutError> {
    let available = limit_end.map(|end| (end - start).max(0.0));
    let height = env.metrics.content_height.map(|height| height.max(0.0));
    let cap = match (height, available) {
        (Some(height), Some(available)) => Some(height.min(available)),
        (Some(height), None) => Some(height),
        (None, available) => available,
    };
    match (columns.fill, cap) {
        // Spec: CSS Multicol 1 §4. Without a fragmentainer the last column may
        // overflow; inside one the remaining content waits for the next fragment.
        (ColumnFill::Auto, Some(limit)) => flow_columns(
            element,
            env,
            columns,
            start,
            limit,
            available.is_none(),
            resume,
        ),
        (_, Some(limit)) => balance_within(
            element,
            env,
            columns,
            start,
            limit,
            available.is_none(),
            resume,
        ),
        (_, None) => balance_auto(element, env, columns, start, resume),
    }
}

fn balance_auto(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    resume: Option<&BreakToken>,
) -> Result<Pack, LayoutError> {
    let total = content_span(element, env, columns, start, resume)?;
    if fits(element, env, columns, start, total, resume)? {
        let best = minimal_limit(element, env, columns, start, total, resume)?;
        return flow_columns(element, env, columns, start, best, false, resume);
    }
    flow_columns(element, env, columns, start, total, true, resume)
}

fn balance_within(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    height: f64,
    overflow_last: bool,
    resume: Option<&BreakToken>,
) -> Result<Pack, LayoutError> {
    if fits(element, env, columns, start, height, resume)? {
        let best = minimal_limit(element, env, columns, start, height, resume)?;
        return flow_columns(element, env, columns, start, best, false, resume);
    }
    flow_columns(element, env, columns, start, height, overflow_last, resume)
}

fn content_span(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    resume: Option<&BreakToken>,
) -> Result<f64, LayoutError> {
    let piece = block::layout_column(
        element,
        env,
        &ColumnRequest {
            content_width: columns.width,
            fragmentainer: None,
            resume,
            content_start: start,
        },
    )?;
    Ok(block::column_block_size(&piece, start))
}

fn minimal_limit(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    cap: f64,
    resume: Option<&BreakToken>,
) -> Result<f64, LayoutError> {
    let mut low = 0.0;
    let mut high = cap.max(0.0);
    for _ in 0..32 {
        if high - low <= EPS {
            break;
        }
        let mid = f64::midpoint(low, high);
        if fits(element, env, columns, start, mid, resume)? {
            high = mid;
        } else {
            low = mid;
        }
    }
    Ok(high)
}

fn fits(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    limit: f64,
    resume: Option<&BreakToken>,
) -> Result<bool, LayoutError> {
    let packed = flow_columns(element, env, columns, start, limit, false, resume)?;
    Ok(!packed.leftover && packed.block_size <= limit + EPS)
}

fn flow_columns(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    limit: f64,
    overflow_last: bool,
    first_resume: Option<&BreakToken>,
) -> Result<Pack, LayoutError> {
    let mut resume = first_resume.cloned();
    let mut pieces = Vec::new();
    let mut block_size = 0.0_f64;
    for index in 0..columns.count {
        let last = index + 1 == columns.count;
        let fragmentainer = if last && overflow_last {
            None
        } else {
            Some(limit)
        };
        let mut piece = block::layout_column(
            element,
            env,
            &ColumnRequest {
                content_width: columns.width,
                fragmentainer,
                resume: resume.as_ref(),
                content_start: start,
            },
        )?;
        block_size = block_size.max(block::column_block_size(&piece, start));
        resume = piece.break_token.take();
        pieces.push(piece);
        if resume.is_none() {
            return Ok(Pack {
                pieces,
                block_size,
                leftover: false,
                resume: None,
            });
        }
    }
    Ok(Pack {
        pieces,
        block_size,
        leftover: resume.is_some(),
        resume,
    })
}

fn stretched_width(available: f64, gap: f64, count: usize) -> f64 {
    if count == 0 {
        return 0.0;
    }
    ((available - gap * count_px(count.saturating_sub(1))) / count_px(count)).max(0.0)
}

fn columns_that_fit(available: f64, gap: f64, width: f64) -> usize {
    let denom = width + gap;
    if denom <= EPS {
        return 1;
    }
    let raw = ((available + gap) / denom).floor();
    if !raw.is_finite() || raw < 1.0 {
        return 1;
    }
    parse_usize(raw.min(f64::from(MAX_COLUMNS))).clamp(1, max_columns())
}

fn parse_usize(value: f64) -> usize {
    format!("{value:.0}").parse::<usize>().unwrap_or(1)
}

fn count_usize(count: u32) -> usize {
    usize::try_from(count).unwrap_or(1)
}

fn count_px(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

fn max_columns() -> usize {
    usize::try_from(MAX_COLUMNS).unwrap_or(1)
}
