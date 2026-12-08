#![forbid(unsafe_code)]

//! CSS Multi-column Layout for continuous media.
//!
//! Spec: CSS Multicol 1 §2–§4. A block container with a non-`auto`
//! `column-count` or `column-width` is a multicol container and a BFC.
//! Used column count 1 stays normal block flow. `column-gap: normal` is
//! `1em`. In continuous media an auto height always balances. A definite
//! height honors `column-fill`. `column-span`, `column-rule`, and
//! `balance-all` are rejected while resolving style.

use ae_style::computed::{ComputedStyle, PropertyValue};

use crate::block::{self, BoxEnv, ColumnRequest, FlowState};
use crate::error::LayoutError;
use crate::flow::{Collapse, EPS};
use crate::tree::ElementNode;
use crate::used::{ColumnFill, ColumnSpec, UsedStyle, resolve_length};

const MAX_COLUMNS: u32 = 10_000;

/// Used column geometry for one multicol container.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UsedColumns {
    pub count: usize,
    pub width: f64,
    pub gap: f64,
    pub fill: ColumnFill,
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
    Ok(Some(UsedColumns {
        count,
        width,
        gap,
        fill: style.columns.fill,
    }))
}

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
    columns: &UsedColumns,
) -> Result<(), LayoutError> {
    let start = state.cursor;
    let packed = pack(element, env, columns, start)?;
    let block_size = packed.block_size;
    for (index, piece) in packed.pieces.into_iter().enumerate() {
        let dx = count_px(index) * (columns.width + columns.gap);
        block::adopt_column(state, piece, dx);
    }
    let used = env
        .metrics
        .content_height
        .map_or(block_size, |height| height.max(0.0));
    state.cursor = start + used;
    state.pending = Collapse::zero();
    state.placed_in_flow = true;
    state.break_token = None;
    Ok(())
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
            Ok(resolve_length(length, font, root, Some(available))
                .unwrap_or(0.0)
                .max(0.0))
        }
        PropertyValue::Percentage(percent) => Ok((available * percent / 100.0).max(0.0)),
        other => Err(LayoutError::unsupported("column-gap", &other.serialize())),
    }
}

struct Pack {
    pieces: Vec<FlowState>,
    block_size: f64,
    leftover: bool,
}

fn pack(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
) -> Result<Pack, LayoutError> {
    match (columns.fill, env.metrics.content_height) {
        (ColumnFill::Auto, Some(height)) => {
            flow_columns(element, env, columns, start, height.max(0.0), true)
        }
        (_, Some(height)) => balance_within(element, env, columns, start, height.max(0.0)),
        (_, None) => balance_auto(element, env, columns, start),
    }
}

fn balance_auto(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
) -> Result<Pack, LayoutError> {
    let total = content_span(element, env, columns, start)?;
    if fits(element, env, columns, start, total)? {
        let best = minimal_limit(element, env, columns, start, total)?;
        return flow_columns(element, env, columns, start, best, false);
    }
    flow_columns(element, env, columns, start, total, true)
}

fn balance_within(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    height: f64,
) -> Result<Pack, LayoutError> {
    if fits(element, env, columns, start, height)? {
        let best = minimal_limit(element, env, columns, start, height)?;
        return flow_columns(element, env, columns, start, best, false);
    }
    flow_columns(element, env, columns, start, height, true)
}

fn content_span(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
) -> Result<f64, LayoutError> {
    let piece = block::layout_column(
        element,
        env,
        &ColumnRequest {
            content_width: columns.width,
            fragmentainer: None,
            resume: None,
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
) -> Result<f64, LayoutError> {
    let mut low = 0.0;
    let mut high = cap.max(0.0);
    for _ in 0..32 {
        if high - low <= EPS {
            break;
        }
        let mid = f64::midpoint(low, high);
        if fits(element, env, columns, start, mid)? {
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
) -> Result<bool, LayoutError> {
    let packed = flow_columns(element, env, columns, start, limit, false)?;
    Ok(!packed.leftover && packed.block_size <= limit + EPS)
}

fn flow_columns(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    columns: &UsedColumns,
    start: f64,
    limit: f64,
    overflow_last: bool,
) -> Result<Pack, LayoutError> {
    let mut resume = None;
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
            });
        }
    }
    Ok(Pack {
        pieces,
        block_size,
        leftover: resume.is_some(),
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
