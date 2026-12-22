use super::ContentAlign;
use super::GridCtx;
use super::GridSource;
use super::Placed;
use super::Track;
use super::TrackSizing;
use super::placement::Measured;
use super::placement::span_size;
use super::subgrid::ident_list;
use super::subgrid::outer_inline;
use super::subgrid::subgrid_axis;
use super::subgrid::subgrid_column_spans;
use super::tracks_with_implicit;
use crate::block;
use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::flow;
use crate::flow::unit_px;
use crate::tree::ElementNode;
use crate::used;
use crate::used::UsedStyle;
use ae_css::BlockKind;
use ae_css::ComponentValue;
use ae_css::LengthPercentage;
use ae_css::LengthUnit;
use ae_css::Token;
use ae_style::computed::ComputedStyle;
use ae_style::computed::PropertyValue;
pub(super) struct Tracks<'a> {
    pub(super) columns: &'a [f64],
    pub(super) rows: &'a [f64],
    pub(super) col_collapsed: &'a [bool],
    pub(super) row_collapsed: &'a [bool],
}

pub(super) fn grid_block_size(ctx: &GridCtx<'_>, rows: &[f64], collapsed: &[bool]) -> f64 {
    let spanned = span_size(rows, 0, rows.len(), ctx.row_gap, collapsed);
    ctx.content_height.unwrap_or(spanned)
}

pub(super) fn fixed_track_sizes(tracks: &[Track]) -> Vec<f64> {
    tracks
        .iter()
        .map(|track| match *track {
            Track::Px(px) => px.max(0.0),
            Track::Fit { min, .. } => min.max(0.0),
            Track::Fr { min, .. } | Track::Content { min, .. } => fixed_sizing(min).unwrap_or(0.0),
        })
        .collect()
}

pub(super) fn row_sizes(
    ctx: &GridCtx<'_>,
    count: usize,
    measured: &Measured,
) -> Result<Vec<f64>, LayoutError> {
    if ctx.row_sub.lock {
        let mut sizes = fixed_track_sizes(&ctx.rows);
        sizes.resize(count, 0.0);
        return Ok(sizes);
    }
    // Spec: CSS Grid 1 §7.6. Implicit rows cycle the `grid-auto-rows` list.
    let tracks = tracks_with_implicit(&ctx.rows, &ctx.auto_rows, count, "grid-auto-rows")?;
    if tracks
        .iter()
        .any(|track| track.is_content() || (ctx.content_height.is_none() && track.is_flexible()))
    {
        return Ok(row_sizes_content(ctx, &tracks, measured));
    }
    let gaps = ctx.row_gap * unit_px(count.saturating_sub(1));
    let budget = ctx.content_height.map(|height| (height - gaps).max(0.0));
    Ok(resolve_tracks(&tracks, budget, 0.0))
}

fn row_sizes_content(ctx: &GridCtx<'_>, tracks: &[Track], measured: &Measured) -> Vec<f64> {
    let spans = measured
        .blocks
        .iter()
        .map(|span| ItemSpan {
            start: span.start,
            end: span.end,
            min: span.outer,
            max: span.outer,
            auto_min: false,
        })
        .collect::<Vec<_>>();
    size_content_tracks(
        tracks,
        &AxisBudget {
            limit: ctx.content_height,
            gap: ctx.row_gap,
            stretch: ctx.tracks.block == ContentAlign::Stretch,
        },
        &spans,
    )
}

pub(super) fn resolve_tracks(tracks: &[Track], limit: Option<f64>, gap: f64) -> Vec<f64> {
    // Spec: CSS Grid 1 §12.5–§12.7 — Maximize Tracks (§12.6) distributes free
    // space up to finite growth limits (such as `minmax(0, 48rem)`) before
    // Expand Flexible Tracks (§12.7) assigns remaining space to `fr` tracks.
    let mut limits: Vec<TrackLimit> = tracks.iter().copied().map(track_limit).collect();
    for limit in &mut limits {
        if limit.growth.is_none() {
            limit.growth = Some(limit.base);
        }
    }
    let mut sizes: Vec<f64> = limits.iter().map(|limit| limit.base.max(0.0)).collect();
    let Some(space) = limit else {
        return sizes;
    };
    let free = axis_free(&sizes, space, gap);
    grow_finite(&mut sizes, &limits, free);
    expand_flexible(&mut sizes, &limits, space, gap);
    sizes
}

pub(super) fn grow_tracks(sizes: &mut [f64], limit: Option<f64>, gap: f64, stretch: bool) {
    if !stretch || sizes.is_empty() {
        return;
    }
    let Some(limit) = limit else {
        return;
    };
    let extra = limit - sizes.iter().sum::<f64>() - gap * unit_px(sizes.len().saturating_sub(1));
    if extra <= flow::EPS {
        return;
    }
    let share = extra / unit_px(sizes.len());
    for size in sizes {
        *size += share;
    }
}

/// Available space and alignment for one grid axis.
pub(super) struct AxisBudget {
    pub(super) limit: Option<f64>,
    pub(super) gap: f64,
    pub(super) stretch: bool,
}

pub(super) struct ItemSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) min: f64,
    pub(super) max: f64,
    /// Whether this item's minimum contribution comes from an automatic minimum
    /// size (`min-width: auto` with no definite/intrinsic `width`).
    /// Spec: CSS Grid 1 §6.6.
    pub(super) auto_min: bool,
}

pub(super) struct TrackLimit {
    pub(super) base: f64,
    pub(super) growth: Option<f64>,
    min: TrackSizing,
    max: TrackSizing,
    pub(super) share: f64,
}

/// Sizes tracks that depend on item contributions.
///
/// Spec: CSS Grid 1 §11.4–§11.8. Infinite growth limits collapse to the base
/// size, free space fills up to those limits, flexible tracks take what
/// remains, and only an `auto` maximum stretches further.
pub(super) fn size_content_tracks(
    tracks: &[Track],
    budget: &AxisBudget,
    spans: &[ItemSpan],
) -> Vec<f64> {
    let mut limits = tracks.iter().copied().map(track_limit).collect::<Vec<_>>();
    apply_spans(&mut limits, spans, budget.gap);
    finish_sizes(&mut limits, budget, spans)
}

pub(super) fn track_limit(track: Track) -> TrackLimit {
    match track {
        Track::Px(px) => fixed_limit(px, px),
        Track::Fit { min, max } => fixed_limit(min, max.max(min)),
        Track::Fr { min, share } => TrackLimit {
            base: fixed_sizing(min).unwrap_or(0.0),
            // Spec: CSS Grid 1 §11.4. The minimum of a flexible track can be
            // intrinsic, so content contributes to its base size.
            growth: None,
            min,
            max: TrackSizing::Fixed(0.0),
            share: share.max(0.0),
        },
        Track::Content { min, max } => TrackLimit {
            base: fixed_sizing(min).unwrap_or(0.0),
            growth: match max {
                TrackSizing::Limit(_) => None,
                other => fixed_sizing(other),
            },
            min,
            max,
            share: 0.0,
        },
    }
}

fn fixed_limit(min: f64, max: f64) -> TrackLimit {
    let min = min.max(0.0);
    let max = max.max(min);
    TrackLimit {
        base: min,
        growth: Some(max),
        min: TrackSizing::Fixed(min),
        max: TrackSizing::Fixed(max),
        share: 0.0,
    }
}

pub(super) fn apply_spans(limits: &mut [TrackLimit], spans: &[ItemSpan], gap: f64) {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by_key(|index| spans[*index].end.saturating_sub(spans[*index].start));
    for index in order {
        apply_span(limits, &spans[index], gap);
    }
}

fn apply_span(limits: &mut [TrackLimit], span: &ItemSpan, gap: f64) {
    if span.start >= limits.len() || span.end <= span.start {
        return;
    }
    let start = span.start;
    let end = span.end.min(limits.len());
    if end <= start {
        return;
    }
    if end == start + 1 {
        apply_single(&mut limits[start], span.min, span.max);
        return;
    }
    if (start..end).any(|index| limits[index].share > flow::EPS) {
        add_flex_base(limits, start, end, gap, span);
        return;
    }
    add_base(limits, start, end, gap, span.min, false);
    add_base(limits, start, end, gap, span.max, true);
    add_growth(limits, start, end, gap, span.min, false);
    add_growth(limits, start, end, gap, span.max, true);
}

fn apply_single(limit: &mut TrackLimit, min_c: f64, max_c: f64) {
    if let Some(amount) = sizing_amount(limit.max, min_c, max_c, true) {
        let growth = limit.growth.unwrap_or(0.0).max(amount).max(limit.base);
        limit.growth = Some(growth.max(0.0));
    }
    if let Some(amount) = sizing_amount(limit.min, min_c, max_c, false) {
        let cap = limit.growth.unwrap_or(f64::MAX);
        limit.base = cap.min(limit.base.max(amount.max(0.0)));
    }
    if let Some(growth) = limit.growth {
        limit.growth = Some(growth.max(limit.base));
    }
}

fn sizing_amount(sizing: TrackSizing, min_c: f64, max_c: f64, maximum: bool) -> Option<f64> {
    match sizing {
        TrackSizing::Fixed(_) => None,
        TrackSizing::MaxContent | TrackSizing::Limit(_) => Some(max_c),
        TrackSizing::Auto if maximum => Some(max_c),
        TrackSizing::MinContent | TrackSizing::Auto => Some(min_c),
    }
}

fn add_base(
    limits: &mut [TrackLimit],
    start: usize,
    end: usize,
    gap: f64,
    contribution: f64,
    want_max: bool,
) {
    let targets = growth_targets(limits, start, end, want_max, false);
    let mut remaining = span_extra(limits, start, end, gap, contribution, false);
    if remaining <= flow::EPS || targets.is_empty() {
        return;
    }
    // Spec: CSS Grid 1 §11.5.1 — distribute extra space to affected tracks up
    // to their current growth limits first, then distribute any remainder
    // beyond limits to tracks whose max track sizing function is not fixed.
    let mut active = targets.clone();
    while remaining > flow::EPS && !active.is_empty() {
        let share = remaining / unit_px(active.len());
        let mut next_active = Vec::with_capacity(active.len());
        let mut distributed = 0.0;
        for index in active {
            let cap = limits[index].growth.unwrap_or(f64::MAX);
            let room = (cap - limits[index].base).max(0.0);
            if room <= share + flow::EPS {
                limits[index].base += room;
                distributed += room;
            } else {
                limits[index].base += share;
                distributed += share;
                next_active.push(index);
            }
        }
        remaining -= distributed;
        if distributed <= flow::EPS {
            break;
        }
        active = next_active;
    }
    if remaining > flow::EPS {
        let beyond: Vec<usize> = targets
            .into_iter()
            .filter(|&index| !matches!(limits[index].max, TrackSizing::Fixed(_)))
            .collect();
        if !beyond.is_empty() {
            let share = remaining / unit_px(beyond.len());
            for index in beyond {
                limits[index].base += share;
                if let Some(growth) = limits[index].growth {
                    limits[index].growth = Some(growth.max(limits[index].base));
                }
            }
        }
    }
}

fn add_growth(
    limits: &mut [TrackLimit],
    start: usize,
    end: usize,
    gap: f64,
    contribution: f64,
    want_max: bool,
) {
    let targets = growth_targets(limits, start, end, want_max, true);
    if targets.is_empty() {
        return;
    }
    let extra = span_extra(limits, start, end, gap, contribution, true);
    if extra <= flow::EPS {
        for index in targets {
            if limits[index].growth.is_none() {
                limits[index].growth = Some(limits[index].base);
            }
        }
        return;
    }
    let infinite: Vec<usize> = targets
        .iter()
        .copied()
        .filter(|index| limits[*index].growth.is_none())
        .collect();
    let chosen = if infinite.is_empty() {
        targets
    } else {
        infinite
    };
    let share = extra / unit_px(chosen.len());
    for index in chosen {
        let base = limits[index].base;
        let next = limits[index].growth.unwrap_or(base) + share;
        limits[index].growth = Some(next.max(base));
    }
}

fn growth_targets(
    limits: &[TrackLimit],
    start: usize,
    end: usize,
    want_max: bool,
    maximum_side: bool,
) -> Vec<usize> {
    (start..end)
        .filter(|index| {
            let sizing = if maximum_side {
                limits[*index].max
            } else {
                limits[*index].min
            };
            match sizing {
                TrackSizing::Fixed(_) => false,
                TrackSizing::MaxContent | TrackSizing::Limit(_) => want_max,
                TrackSizing::Auto | TrackSizing::MinContent => !want_max,
            }
        })
        .collect()
}

fn span_extra(
    limits: &[TrackLimit],
    start: usize,
    end: usize,
    gap: f64,
    contribution: f64,
    growth: bool,
) -> f64 {
    let gaps = gap * unit_px(end.saturating_sub(start).saturating_sub(1));
    let sum: f64 = (start..end)
        .map(|index| {
            if growth {
                limits[index].growth.unwrap_or(limits[index].base)
            } else {
                limits[index].base
            }
        })
        .sum();
    contribution - sum - gaps
}

fn add_flex_base(limits: &mut [TrackLimit], start: usize, end: usize, gap: f64, span: &ItemSpan) {
    // Spec: CSS Grid 1 §6.6 & §11.5.2 — only flexible tracks with an intrinsic
    // minimum absorb spanning items, and when a multi-track item crossing a
    // flexible track has an automatic minimum size (`min-width: auto` with no
    // definite/intrinsic preferred width), its automatic minimum contribution
    // to `auto`-min flexible tracks is 0 (while `min-content`/`max-content`
    // mins still receive their intrinsic contribution).
    let targets: Vec<usize> = (start..end)
        .filter(|index| {
            limits[*index].share > flow::EPS
                && match limits[*index].min {
                    TrackSizing::Fixed(_) => false,
                    TrackSizing::Auto => !span.auto_min,
                    TrackSizing::MinContent | TrackSizing::MaxContent | TrackSizing::Limit(_) => {
                        true
                    }
                }
        })
        .collect();
    let extra = span_extra(limits, start, end, gap, span.min, false);
    if extra <= flow::EPS || targets.is_empty() {
        return;
    }
    let factor = targets
        .iter()
        .map(|index| limits[*index].share)
        .sum::<f64>()
        .max(flow::EPS);
    for index in targets {
        limits[index].base += extra * (limits[index].share / factor);
    }
}

fn finish_sizes(limits: &mut [TrackLimit], budget: &AxisBudget, spans: &[ItemSpan]) -> Vec<f64> {
    clamp_fit_content(limits);
    for limit in limits.iter_mut() {
        if limit.growth.is_none() {
            limit.growth = Some(limit.base);
        }
    }
    let mut sizes: Vec<f64> = limits.iter().map(|limit| limit.base.max(0.0)).collect();
    let Some(space) = budget.limit else {
        expand_indefinite_flexible(&mut sizes, limits, spans, budget.gap);
        return sizes;
    };
    let free = axis_free(&sizes, space, budget.gap);
    grow_finite(&mut sizes, limits, free);
    expand_flexible(&mut sizes, limits, space, budget.gap);
    if budget.stretch {
        let leftover = axis_free(&sizes, space, budget.gap);
        stretch_auto(&mut sizes, limits, leftover);
    }
    sizes
}

/// Sizes flexible tracks under an indefinite container constraint.
///
/// Spec: CSS Grid 1 §11.7.1 — when free space is indefinite (e.g. `height: auto`
/// with `grid-template-rows: repeat(2, minmax(0, 1fr))`), each flexible track
/// takes `max(base, flex_fraction * fr)` where `flex_fraction` accommodates every
/// flexible track's used base size and every spanning item's max-content size.
fn expand_indefinite_flexible(
    sizes: &mut [f64],
    limits: &[TrackLimit],
    spans: &[ItemSpan],
    gap: f64,
) {
    if !limits.iter().any(|limit| limit.share > flow::EPS) {
        return;
    }
    let mut flex_fraction = 0.0_f64;
    for (index, limit) in limits.iter().enumerate() {
        if limit.share > flow::EPS {
            flex_fraction = flex_fraction.max(sizes[index] / limit.share.max(1.0));
        }
    }
    for span in spans {
        if span.start >= sizes.len() || span.end <= span.start {
            continue;
        }
        let end = span.end.min(sizes.len());
        let mut span_fr = 0.0_f64;
        let mut fixed_sum = 0.0_f64;
        for index in span.start..end {
            if limits[index].share > flow::EPS {
                span_fr += limits[index].share;
            } else {
                fixed_sum += sizes[index];
            }
        }
        if span_fr <= flow::EPS {
            continue;
        }
        let gaps = gap * unit_px(end.saturating_sub(span.start).saturating_sub(1));
        let leftover = (span.max.max(0.0) - gaps - fixed_sum).max(0.0);
        flex_fraction = flex_fraction.max(leftover / span_fr.max(1.0));
    }
    if flex_fraction <= flow::EPS {
        return;
    }
    for (index, limit) in limits.iter().enumerate() {
        if limit.share > flow::EPS {
            sizes[index] = sizes[index].max(flex_fraction * limit.share);
        }
    }
}

/// Caps a `fit-content()` growth limit without pulling the base below it.
///
/// Spec: CSS Grid 1 §7.2.1. The used size is `max(minimum, min(limit, max-content))`.
pub(super) fn clamp_fit_content(limits: &mut [TrackLimit]) {
    for limit in limits.iter_mut() {
        let TrackSizing::Limit(cap) = limit.max else {
            continue;
        };
        let growth = limit
            .growth
            .unwrap_or(limit.base)
            .min(cap.max(0.0))
            .max(limit.base);
        limit.growth = Some(growth);
    }
}

fn axis_free(sizes: &[f64], space: f64, gap: f64) -> f64 {
    let gaps = gap * unit_px(sizes.len().saturating_sub(1));
    (space - gaps - sizes.iter().sum::<f64>()).max(0.0)
}

fn grow_finite(sizes: &mut [f64], limits: &[TrackLimit], mut free: f64) -> f64 {
    if free <= flow::EPS {
        return 0.0;
    }
    let mut open = vec![true; sizes.len()];
    loop {
        let mut count = 0_usize;
        for (index, limit) in limits.iter().enumerate() {
            let cap = limit.growth.unwrap_or(limit.base);
            if sizes[index] + flow::EPS >= cap {
                open[index] = false;
            }
            if open[index] {
                count += 1;
            }
        }
        if count == 0 || free <= flow::EPS {
            return free.max(0.0);
        }
        let share = free / unit_px(count);
        let mut consumed = 0.0;
        let mut frozen = false;
        for (index, limit) in limits.iter().enumerate() {
            if !open[index] {
                continue;
            }
            let cap = limit.growth.unwrap_or(limit.base);
            let add = share.min((cap - sizes[index]).max(0.0));
            sizes[index] += add;
            consumed += add;
            if add + flow::EPS < share {
                frozen = true;
                open[index] = false;
            }
        }
        free -= consumed;
        if consumed <= flow::EPS || !frozen {
            return free.max(0.0);
        }
    }
}

fn expand_flexible(sizes: &mut [f64], limits: &[TrackLimit], space: f64, gap: f64) {
    let mut flexible: Vec<bool> = limits.iter().map(|limit| limit.share > flow::EPS).collect();
    loop {
        if !flexible.iter().any(|open| *open) {
            return;
        }
        let mut leftover = space - gap * unit_px(sizes.len().saturating_sub(1));
        let mut factor = 0.0;
        for (index, limit) in limits.iter().enumerate() {
            if flexible[index] {
                factor += limit.share.max(0.0);
            } else {
                leftover -= sizes[index];
            }
        }
        if factor < 1.0 {
            factor = 1.0;
        }
        let fr = leftover / factor;
        let mut restart = false;
        for (index, limit) in limits.iter().enumerate() {
            if flexible[index] && fr * limit.share.max(0.0) + flow::EPS < sizes[index] {
                flexible[index] = false;
                restart = true;
            }
        }
        if restart {
            continue;
        }
        for (index, limit) in limits.iter().enumerate() {
            if !flexible[index] {
                continue;
            }
            let grown = fr * limit.share.max(0.0);
            if grown > sizes[index] {
                sizes[index] = grown.max(0.0);
            }
        }
        return;
    }
}

fn stretch_auto(sizes: &mut [f64], limits: &[TrackLimit], free: f64) {
    if free <= flow::EPS {
        return;
    }
    let count = limits
        .iter()
        .filter(|limit| matches!(limit.max, TrackSizing::Auto))
        .count();
    if count == 0 {
        return;
    }
    let share = free / unit_px(count);
    for (size, limit) in sizes.iter_mut().zip(limits) {
        if matches!(limit.max, TrackSizing::Auto) {
            *size += share;
        }
    }
}

pub(super) fn inline_spans(
    placed: &[Placed<'_>],
    ctx: &GridCtx<'_>,
) -> Result<Vec<ItemSpan>, LayoutError> {
    let mut spans = Vec::with_capacity(placed.len());
    for item in placed {
        if subgrid_axis(&item.source, "grid-template-columns") {
            spans.extend(subgrid_column_spans(item, ctx)?);
        } else {
            let (min, max, auto_min) =
                source_contribution(&item.source, ctx.env.style, &ctx.inherited, ctx)?;
            spans.push(ItemSpan {
                start: item.col,
                end: item.col_end,
                min,
                max,
                auto_min,
            });
        }
    }
    Ok(spans)
}

/// Whether a grid item uses an automatic inline minimum size (CSS Grid 1 §6.6).
pub(super) fn has_automatic_inline_min(used: &UsedStyle) -> bool {
    matches!(used.min_width, used::Specified::Auto)
        && block::definite_content_width(used, None).is_none()
        && !matches!(
            used.width,
            used::Specified::MinContent | used::Specified::MaxContent
        )
}

/// Min- and max-content contributions of one grid item, plus whether the
/// minimum is automatic (CSS Grid 1 §6.6).
///
/// An anonymous text item has no margin, border, or padding (CSS Grid 1 §6).
pub(super) fn source_contribution(
    source: &GridSource<'_>,
    container: &UsedStyle,
    inherited: &crate::used::Inherited,
    ctx: &GridCtx<'_>,
) -> Result<(f64, f64, bool), LayoutError> {
    match source {
        GridSource::Element(element) => element_contribution(element, inherited, ctx),
        GridSource::Text(text) => {
            let (min, max) = crate::inline::measure_text_cached(
                text,
                container,
                ctx.env.ctx.fonts,
                Some(ctx.env.ctx.cache.as_ref()),
            )?;
            Ok((min.max(0.0), max.max(min).max(0.0), true))
        }
    }
}

fn element_contribution(
    element: &ElementNode<'_>,
    inherited: &crate::used::Inherited,
    ctx: &GridCtx<'_>,
) -> Result<(f64, f64, bool), LayoutError> {
    let used =
        crate::used::resolve_cached(element.style, inherited, Some(ctx.env.ctx.cache.as_ref()))?;
    let (min, max) = grid_item_inline_contribution(
        element,
        &used,
        ctx.env.ctx.fonts,
        inherited,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    Ok((min, max, has_automatic_inline_min(&used)))
}

/// Computes `(min, max)` outer inline-axis contribution of a grid item.
///
/// Spec: CSS Grid 1 §6.6 & §11.5 and CSS Sizing 3 §5.2 — a scroll container
/// (`overflow` `hidden`/`scroll`/`auto`) with `min-width: auto` has automatic
/// minimum contribution 0 instead of content min; explicit `width`,
/// `min-width`, and `max-width` (definite or intrinsic keywords) clamp both
/// contributions in content-box space.
pub(super) fn grid_item_inline_contribution(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &ae_text::FontSet,
    inherited: &crate::used::Inherited,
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
    let (raw_min, raw_max) = if let Some(content) = block::definite_content_width(used, None) {
        (content, content)
    } else {
        let (lo, hi) = inner()?;
        match used.width {
            used::Specified::MinContent => (lo, lo),
            used::Specified::MaxContent => (hi, hi),
            used::Specified::Auto
            | used::Specified::None
            | used::Specified::FitContent
            | used::Specified::Length(_) => (lo, hi),
        }
    };
    let scroll_zero = matches!(used.min_width, used::Specified::Auto)
        && crate::flex::establishes_scroll_container(element.style);
    let (min_bound, max_bound) = block::resolve_intrinsic_inline_bounds(used, &mut inner)?;
    let mut min = if scroll_zero { 0.0 } else { raw_min };
    let mut max = raw_max;
    if let Some(max_w) = max_bound {
        min = min.min(max_w);
        max = max.min(max_w);
    }
    min = min.max(min_bound).max(0.0);
    max = max.max(min_bound).max(min).max(0.0);
    Ok(outer_inline(used, min, max))
}
#[derive(Clone, Copy)]
pub(super) struct TrackParse<'a> {
    pub(super) style: &'a ComputedStyle,
    pub(super) name: &'a str,
    pub(super) basis: Option<f64>,
    pub(super) font: f64,
    pub(super) root: f64,
    pub(super) allow_repeat: bool,
    pub(super) gap: f64,
    pub(super) limit: Option<f64>,
}

pub(super) struct ParsedTracks {
    pub(super) tracks: Vec<Track>,
    pub(super) lines: Vec<Vec<String>>,
    pub(super) fit: Option<std::ops::Range<usize>>,
}

pub(super) fn parse_tracks(parse: &TrackParse<'_>) -> Result<ParsedTracks, LayoutError> {
    match parse.style.get(parse.name) {
        None => Ok(plain_tracks(Vec::new())),
        Some(PropertyValue::Keyword(keyword)) if keyword == "none" => Ok(plain_tracks(Vec::new())),
        Some(PropertyValue::Keyword(keyword)) => match named_sizing(keyword) {
            Some(sizing) => Ok(plain_tracks(vec![content_track(sizing)])),
            None => Err(LayoutError::unsupported(parse.name, keyword)),
        },
        Some(PropertyValue::LengthPercentage(length)) => Ok(plain_tracks(vec![Track::Px(
            length_px(parse.style, length, parse.font, parse.root, parse.basis),
        )])),
        Some(PropertyValue::Percentage(percent)) => Ok(plain_tracks(vec![Track::Px(
            parse
                .basis
                .map_or(0.0, |width| width * percent / 100.0)
                .max(0.0),
        )])),
        Some(PropertyValue::Number(value)) if value.abs() <= f64::EPSILON => {
            Ok(plain_tracks(vec![Track::Px(0.0)]))
        }
        Some(PropertyValue::Tokens(tokens)) => parse_track_list(tokens, parse),
        Some(other) => Err(LayoutError::unsupported(parse.name, &other.serialize())),
    }
}

pub(super) fn plain_tracks(tracks: Vec<Track>) -> ParsedTracks {
    let lines = vec![Vec::new(); tracks.len() + 1];
    ParsedTracks {
        tracks,
        lines,
        fit: None,
    }
}

enum Segment {
    Names(Vec<String>),
    Fixed(Track),
    Repeated {
        count: usize,
        tracks: Vec<Track>,
        lines: Vec<Vec<String>>,
    },
    Auto {
        fit: bool,
        tracks: Vec<Track>,
        lines: Vec<Vec<String>>,
    },
}

fn parse_track_list(
    tokens: &[ComponentValue],
    parse: &TrackParse<'_>,
) -> Result<ParsedTracks, LayoutError> {
    let mut segments = Vec::new();
    for value in tokens {
        push_segment(&mut segments, value, parse)?;
    }
    Ok(expand_segments(&segments, parse))
}

fn push_segment(
    segments: &mut Vec<Segment>,
    value: &ComponentValue,
    parse: &TrackParse<'_>,
) -> Result<(), LayoutError> {
    if let ComponentValue::SimpleBlock { kind, value } = value
        && *kind == BlockKind::Square
    {
        segments.push(Segment::Names(line_names(value, parse)?));
        return Ok(());
    }
    if let ComponentValue::Function { name, value } = value
        && name.eq_ignore_ascii_case("repeat")
    {
        if !parse.allow_repeat {
            return Err(LayoutError::unsupported(parse.name, "repeat"));
        }
        match parse_repeat(value, parse)? {
            Repeat::Fixed {
                count,
                tracks,
                lines,
            } => segments.push(Segment::Repeated {
                count,
                tracks,
                lines,
            }),
            Repeat::Auto { fit, tracks, lines } => {
                if segments
                    .iter()
                    .any(|segment| matches!(segment, Segment::Auto { .. }))
                {
                    return Err(LayoutError::unsupported(parse.name, "auto-fill"));
                }
                segments.push(Segment::Auto { fit, tracks, lines });
            }
        }
        return Ok(());
    }
    let mut tracks = Vec::new();
    push_track(&mut tracks, value, parse)?;
    segments.extend(tracks.into_iter().map(Segment::Fixed));
    Ok(())
}

fn line_names(
    values: &[ComponentValue],
    parse: &TrackParse<'_>,
) -> Result<Vec<String>, LayoutError> {
    ident_list(values, parse.name)
}

fn push_track(
    tracks: &mut Vec<Track>,
    value: &ComponentValue,
    parse: &TrackParse<'_>,
) -> Result<(), LayoutError> {
    match value {
        ComponentValue::PreservedToken(Token::Whitespace) => Ok(()),
        ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("repeat") => {
            Err(LayoutError::unsupported(parse.name, "repeat"))
        }
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("minmax") => {
            tracks.push(parse_minmax(value, parse)?);
            Ok(())
        }
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("fit-content") => {
            tracks.push(parse_fit_content(value, parse)?);
            Ok(())
        }
        ComponentValue::Function { name, .. } if is_math_function(name) => {
            // Spec: CSS Values 4 §10.6 — `min()`, `max()`, `clamp()`, and
            // `calc()` are `<length-percentage>` values, so they are valid
            // track breadths (CSS Grid 1 §7.2.1).
            let length = LengthPercentage::parse(std::slice::from_ref(value))
                .map_err(|_| LayoutError::unsupported(parse.name, name))?;
            tracks.push(Track::Px(length_px(
                parse.style,
                &length,
                parse.font,
                parse.root,
                parse.basis,
            )));
            Ok(())
        }
        ComponentValue::Function { name, .. } => Err(LayoutError::unsupported(parse.name, name)),
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. })
            if unit.eq_ignore_ascii_case("fr") =>
        {
            // Spec: CSS Grid 1 §7.2.4. A bare `<flex>` implies `minmax(auto, <flex>)`.
            tracks.push(Track::Fr {
                min: TrackSizing::Auto,
                share: value.max(0.0),
            });
            Ok(())
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let unit = LengthUnit::from_ident(unit)
                .ok_or_else(|| LayoutError::unsupported(parse.name, unit))?;
            tracks.push(Track::Px(length_px(
                parse.style,
                &LengthPercentage::Length(*value, unit),
                parse.font,
                parse.root,
                parse.basis,
            )));
            Ok(())
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
            tracks.push(Track::Px(
                parse
                    .basis
                    .map_or(0.0, |width| width * value / 100.0)
                    .max(0.0),
            ));
            Ok(())
        }
        ComponentValue::PreservedToken(Token::Number { value, .. })
            if value.abs() <= f64::EPSILON =>
        {
            tracks.push(Track::Px(0.0));
            Ok(())
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            let name = ident.to_ascii_lowercase();
            let sizing =
                named_sizing(&name).ok_or_else(|| LayoutError::unsupported(parse.name, &name))?;
            tracks.push(content_track(sizing));
            Ok(())
        }
        _ => Err(bad(parse.name, std::slice::from_ref(value))),
    }
}

enum Repeat {
    Fixed {
        count: usize,
        tracks: Vec<Track>,
        lines: Vec<Vec<String>>,
    },
    Auto {
        fit: bool,
        tracks: Vec<Track>,
        lines: Vec<Vec<String>>,
    },
}

fn parse_repeat(args: &[ComponentValue], parse: &TrackParse<'_>) -> Result<Repeat, LayoutError> {
    let mut index = 0;
    let head = repeat_head(args, &mut index, parse)?;
    expect_comma(args, &mut index, parse, "repeat")?;
    let nested = TrackParse {
        allow_repeat: false,
        ..*parse
    };
    let pattern = parse_track_list(&args[index..], &nested)?;
    if pattern.tracks.is_empty() {
        return Err(LayoutError::unsupported(parse.name, "repeat"));
    }
    match head {
        RepeatHead::Count(count) => Ok(Repeat::Fixed {
            count,
            tracks: pattern.tracks,
            lines: pattern.lines,
        }),
        RepeatHead::Fill => Ok(Repeat::Auto {
            fit: false,
            tracks: pattern.tracks,
            lines: pattern.lines,
        }),
        RepeatHead::Fit => Ok(Repeat::Auto {
            fit: true,
            tracks: pattern.tracks,
            lines: pattern.lines,
        }),
    }
}

enum RepeatHead {
    Count(usize),
    Fill,
    Fit,
}

fn repeat_head(
    args: &[ComponentValue],
    index: &mut usize,
    parse: &TrackParse<'_>,
) -> Result<RepeatHead, LayoutError> {
    skip_space(args, index);
    let Some(value) = args.get(*index) else {
        return Err(LayoutError::unsupported(parse.name, "repeat"));
    };
    *index += 1;
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident.eq_ignore_ascii_case("auto-fill") =>
        {
            Ok(RepeatHead::Fill)
        }
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident.eq_ignore_ascii_case("auto-fit") =>
        {
            Ok(RepeatHead::Fit)
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => positive_usize(*value)
            .filter(|count| *count <= 10_000)
            .map(RepeatHead::Count)
            .ok_or_else(|| LayoutError::unsupported(parse.name, "repeat")),
        _ => Err(bad(parse.name, std::slice::from_ref(value))),
    }
}

fn expand_segments(segments: &[Segment], parse: &TrackParse<'_>) -> ParsedTracks {
    let mut built = LineBuilder::new();
    let mut fit_range = None;
    for segment in segments {
        match segment {
            Segment::Names(names) => built.add_names(names),
            Segment::Fixed(track) => built.add_track(*track),
            Segment::Repeated {
                count,
                tracks,
                lines,
            } => {
                for _ in 0..*count {
                    built.append_pattern(tracks, lines);
                }
            }
            Segment::Auto { fit, tracks, lines } => {
                let start = built.tracks.len();
                let count = auto_repetitions(segments, tracks, parse);
                for _ in 0..count {
                    built.append_pattern(tracks, lines);
                }
                if *fit {
                    fit_range = Some(start..built.tracks.len());
                }
            }
        }
    }
    let (tracks, lines) = built.finish();
    ParsedTracks {
        tracks,
        lines,
        fit: fit_range,
    }
}

struct LineBuilder {
    tracks: Vec<Track>,
    lines: Vec<Vec<String>>,
    open: Vec<String>,
}

impl LineBuilder {
    fn new() -> Self {
        Self {
            tracks: Vec::new(),
            lines: Vec::new(),
            open: Vec::new(),
        }
    }

    fn add_names(&mut self, names: &[String]) {
        self.open.extend(names.iter().cloned());
    }

    fn add_track(&mut self, track: Track) {
        self.lines.push(std::mem::take(&mut self.open));
        self.tracks.push(track);
    }

    fn append_pattern(&mut self, tracks: &[Track], lines: &[Vec<String>]) {
        if let Some(first) = lines.first() {
            self.open.extend(first.iter().cloned());
        }
        let following = lines.iter().skip(1);
        for (track, names) in tracks.iter().zip(following) {
            self.add_track(*track);
            self.open.extend(names.iter().cloned());
        }
        if lines.len() < tracks.len() + 1 {
            for track in tracks.iter().skip(lines.len().saturating_sub(1)) {
                self.add_track(*track);
            }
        }
    }

    fn finish(mut self) -> (Vec<Track>, Vec<Vec<String>>) {
        self.lines.push(std::mem::take(&mut self.open));
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        (self.tracks, self.lines)
    }
}

fn auto_repetitions(segments: &[Segment], pattern: &[Track], parse: &TrackParse<'_>) -> usize {
    if pattern
        .iter()
        .copied()
        .any(|track| repeat_size(track).is_none())
    {
        return 1;
    }
    let Some(limit) = parse.limit else {
        return 1;
    };
    let mut seen_auto = false;
    let mut before = 0.0;
    let mut after = 0.0;
    let mut before_len = 0_usize;
    let mut after_len = 0_usize;
    for segment in segments {
        match segment {
            Segment::Auto { .. } => seen_auto = true,
            Segment::Names(_) => {}
            Segment::Repeated { count, tracks, .. } => {
                let size = tracks
                    .iter()
                    .copied()
                    .map(definite_repeat_size)
                    .sum::<f64>()
                    * unit_px(*count);
                let len = tracks.len().saturating_mul(*count);
                if seen_auto {
                    after += size;
                    after_len += len;
                } else {
                    before += size;
                    before_len += len;
                }
            }
            Segment::Fixed(track) => {
                let size = definite_repeat_size(*track);
                if seen_auto {
                    after += size;
                    after_len += 1;
                } else {
                    before += size;
                    before_len += 1;
                }
            }
        }
    }
    let pattern_size = repetition_breadth(pattern, parse.gap);
    let step = (pattern_size + parse.gap).max(1.0);
    let inner = parse.gap * unit_px(before_len.saturating_sub(1) + after_len.saturating_sub(1));
    let junction = parse.gap * unit_px(usize::from(before_len > 0) + usize::from(after_len > 0));
    let budget = limit - before - after - inner - junction + parse.gap;
    if budget + flow::EPS < pattern_size {
        return 1;
    }
    let count = (budget / step).floor();
    if count < 1.0 {
        return 1;
    }
    if count >= 10_000.0 {
        return 10_000;
    }
    positive_usize(count).unwrap_or(1)
}

fn repetition_breadth(pattern: &[Track], gap: f64) -> f64 {
    let sum: f64 = pattern.iter().copied().map(definite_repeat_size).sum();
    let gaps = gap * unit_px(pattern.len().saturating_sub(1));
    let breadth = sum + gaps;
    if breadth < 1.0 { 1.0 } else { breadth }
}

fn definite_repeat_size(track: Track) -> f64 {
    repeat_size(track).unwrap_or(0.0)
}

/// Definite size used to count `repeat(auto-fill)` / `repeat(auto-fit)`.
///
/// Spec: CSS Grid 2 §7.2.3.2. A track with neither a definite max nor a
/// definite min does not repeat.
fn repeat_size(track: Track) -> Option<f64> {
    match track {
        Track::Px(px) => Some(px.max(0.0)),
        Track::Fit { max, .. } => Some(max.max(0.0)),
        Track::Fr { min, .. } => fixed_sizing(min),
        Track::Content { min, max } => repeat_bound(max).or_else(|| repeat_bound(min)),
    }
}

fn parse_minmax(args: &[ComponentValue], parse: &TrackParse<'_>) -> Result<Track, LayoutError> {
    let mut index = 0;
    let min = track_sizing(args, &mut index, parse)?;
    expect_comma(args, &mut index, parse, "minmax")?;
    skip_space(args, &mut index);
    if let Some(ComponentValue::PreservedToken(Token::Dimension { value, unit, .. })) =
        args.get(index)
        && unit.eq_ignore_ascii_case("fr")
    {
        // Spec: CSS Grid 1 §7.2.4. A `<flex>` maximum keeps the track's minimum
        // track sizing function, which may be intrinsic (`minmax(auto, 1fr)`).
        return Ok(Track::Fr {
            min,
            share: value.max(0.0),
        });
    }
    let max = track_sizing(args, &mut index, parse)?;
    Ok(content_or_fit(min, max))
}

fn content_or_fit(min: TrackSizing, max: TrackSizing) -> Track {
    match (min, max) {
        (TrackSizing::Fixed(min), TrackSizing::Fixed(max)) => Track::Fit {
            min,
            max: max.max(min),
        },
        _ => Track::Content { min, max },
    }
}

fn parse_fit_content(
    args: &[ComponentValue],
    parse: &TrackParse<'_>,
) -> Result<Track, LayoutError> {
    let mut index = 0;
    let TrackSizing::Fixed(limit) = track_sizing(args, &mut index, parse)? else {
        return Err(LayoutError::unsupported(parse.name, "fit-content"));
    };
    skip_space(args, &mut index);
    if args.get(index).is_some() {
        return Err(LayoutError::unsupported(parse.name, "fit-content"));
    }
    Ok(Track::Content {
        min: TrackSizing::Auto,
        max: TrackSizing::Limit(limit),
    })
}

fn track_sizing(
    args: &[ComponentValue],
    index: &mut usize,
    parse: &TrackParse<'_>,
) -> Result<TrackSizing, LayoutError> {
    skip_space(args, index);
    let Some(value) = args.get(*index) else {
        return Err(LayoutError::unsupported(parse.name, "minmax"));
    };
    *index += 1;
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            let name = ident.to_ascii_lowercase();
            named_sizing(&name).ok_or_else(|| LayoutError::unsupported(parse.name, &name))
        }
        ComponentValue::Function { name, .. } if is_math_function(name) => {
            // Spec: CSS Values 4 §10.6 and CSS Grid 1 §7.2.1 — a math
            // function is a `<length-percentage>` track breadth.
            let length = LengthPercentage::parse(std::slice::from_ref(value))
                .map_err(|_| LayoutError::unsupported(parse.name, name))?;
            Ok(TrackSizing::Fixed(length_px(
                parse.style,
                &length,
                parse.font,
                parse.root,
                parse.basis,
            )))
        }
        ComponentValue::PreservedToken(Token::Dimension { unit, .. })
            if unit.eq_ignore_ascii_case("fr") =>
        {
            Err(LayoutError::unsupported(parse.name, "fr"))
        }
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let unit = LengthUnit::from_ident(unit)
                .ok_or_else(|| LayoutError::unsupported(parse.name, unit))?;
            Ok(TrackSizing::Fixed(length_px(
                parse.style,
                &LengthPercentage::Length(*value, unit),
                parse.font,
                parse.root,
                parse.basis,
            )))
        }
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => Ok(TrackSizing::Fixed(
            parse
                .basis
                .map_or(0.0, |width| width * value / 100.0)
                .max(0.0),
        )),
        ComponentValue::PreservedToken(Token::Number { value, .. })
            if value.abs() <= f64::EPSILON =>
        {
            Ok(TrackSizing::Fixed(0.0))
        }
        _ => Err(bad(parse.name, std::slice::from_ref(value))),
    }
}

/// Whether `name` is one of the CSS math functions (CSS Values 4 §10.6).
fn is_math_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "calc" | "min" | "max" | "clamp"
    )
}

fn named_sizing(keyword: &str) -> Option<TrackSizing> {
    match keyword {
        "auto" => Some(TrackSizing::Auto),
        "min-content" => Some(TrackSizing::MinContent),
        "max-content" => Some(TrackSizing::MaxContent),
        _ => None,
    }
}

pub(super) fn content_track(sizing: TrackSizing) -> Track {
    Track::Content {
        min: sizing,
        max: sizing,
    }
}

pub(super) fn fixed_sizing(sizing: TrackSizing) -> Option<f64> {
    match sizing {
        TrackSizing::Fixed(px) => Some(px.max(0.0)),
        TrackSizing::Limit(_)
        | TrackSizing::Auto
        | TrackSizing::MinContent
        | TrackSizing::MaxContent => None,
    }
}

fn repeat_bound(sizing: TrackSizing) -> Option<f64> {
    match sizing {
        TrackSizing::Fixed(px) | TrackSizing::Limit(px) => Some(px.max(0.0)),
        TrackSizing::Auto | TrackSizing::MinContent | TrackSizing::MaxContent => None,
    }
}

fn expect_comma(
    args: &[ComponentValue],
    index: &mut usize,
    parse: &TrackParse<'_>,
    label: &str,
) -> Result<(), LayoutError> {
    skip_space(args, index);
    match args.get(*index) {
        Some(ComponentValue::PreservedToken(Token::Comma)) => {
            *index += 1;
            Ok(())
        }
        _ => Err(LayoutError::unsupported(parse.name, label)),
    }
}

fn skip_space(args: &[ComponentValue], index: &mut usize) {
    while matches!(
        args.get(*index),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        *index += 1;
    }
}

fn length_px(
    style: &ComputedStyle,
    length: &LengthPercentage,
    font: f64,
    root: f64,
    basis: Option<f64>,
) -> f64 {
    match length {
        LengthPercentage::Percentage(percent) => {
            basis.map_or(0.0, |width| width * percent / 100.0).max(0.0)
        }
        _ => used::resolve_length_for(style, length, font, root, basis)
            .unwrap_or(0.0)
            .max(0.0),
    }
}

pub(super) fn finite_i32(value: f64, name: &str) -> Result<i32, LayoutError> {
    if !value.is_finite() {
        return Err(LayoutError::unsupported(name, "number"));
    }
    let rounded = value.round();
    if (rounded - value).abs() > 0.01
        || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded)
    {
        return Err(LayoutError::unsupported(name, "number"));
    }
    rounded
        .to_string()
        .parse()
        .map_err(|_| LayoutError::unsupported(name, "number"))
}

pub(super) fn positive_usize(value: f64) -> Option<usize> {
    let rounded = value.round();
    if !value.is_finite()
        || rounded <= 0.0
        || (rounded - value).abs() > 0.01
        || rounded > f64::from(u32::MAX)
    {
        return None;
    }
    let parsed = format!("{rounded:.0}").parse::<u32>().ok()?;
    usize::try_from(parsed).ok()
}

pub(super) fn number_token(token: &Token) -> Option<f64> {
    match token {
        Token::Number { value, .. } => Some(*value),
        _ => None,
    }
}

pub(super) fn bad(name: &str, values: &[ComponentValue]) -> LayoutError {
    LayoutError::unsupported(name, &ae_css::parser::serialize_component_values(values))
}
