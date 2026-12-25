//! Grid layout for explicit tracks in `horizontal-tb`.
//!
//! Spec: CSS Grid 1 §6.2, §6.4, §7.1–§7.3, §7.6–§7.7, §8.3–§8.5, §9, §10.2,
//! and §11.4–§11.8. A column span that passes the explicit grid adds implicit
//! columns from `grid-auto-columns` (the initial value is `auto`). A fixed
//! `repeat()` count, a definite `minmax()`, `repeat(auto-fill)` /
//! `repeat(auto-fit)`, named lines, and content-sized `auto`, `min-content`,
//! `max-content`, `minmax()`, and `fit-content()` arguments are implemented;
//! a flexible maximum keeps an intrinsic minimum for `minmax(auto, 1fr)`.
//! `grid-template-areas` contributes explicit tracks, named rectangles, and
//! implicit `-start`/`-end` line names, which `grid-area` and the placement
//! shorthands resolve before explicit line names. A grid item with `subgrid`
//! adopts the parent tracks it spans and passes its items into that sizing.
//! A `subgrid` line list adds local names on those lines; parent names remain.
//! `subgrid` on a box that is not a grid item computes to `none`. A text run
//! becomes an anonymous grid item and is auto-placed (CSS Grid 1 §6 and §8.5);
//! a run of only document white space is not rendered. Items are
//! monolithic. `grid-auto-flow` packs sparsely by default and `dense` backfills
//! holes; `column` flow adds implicit columns instead of rows. Implicit tracks
//! cycle the `grid-auto-rows`/`grid-auto-columns` list. Explicit areas may
//! overlap.

mod placement;
mod sizing;
mod subgrid;

use ae_base::NodeSlot;

use crate::block::{self, BoxEnv, FlowState};
use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::flex;
use crate::flow::{self, unit_px};
use crate::tree::ElementNode;
use crate::used::{self, UsedMargin, UsedStyle};
use ae_css::{ComponentValue, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};
use placement::AutoFlow;
use placement::auto_flow;
use placement::fit_mask;
use placement::measure;
use placement::place_children;
use placement::place_items;
use placement::put_items;
use placement::zero_collapsed;
use sizing::AxisBudget;
use sizing::ItemSpan;
use sizing::ParsedTracks;
use sizing::TrackParse;
use sizing::Tracks;
use sizing::apply_spans;
use sizing::bad;
use sizing::clamp_fit_content;
use sizing::content_track;
use sizing::fixed_sizing;
use sizing::fixed_track_sizes;
use sizing::grid_block_size;
use sizing::grid_item_inline_contribution;
use sizing::grow_tracks;
use sizing::has_automatic_inline_min;
use sizing::inline_spans;
use sizing::parse_tracks;
use sizing::resolve_tracks;
use sizing::row_sizes;
use sizing::size_content_tracks;
use sizing::track_limit;
use subgrid::adopted_tracks;
use subgrid::establishes_subgrid;
use subgrid::subgrid_built;
use subgrid::subgrid_chunks;

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    LayoutError::check_stack()?;
    let ctx = GridCtx::new(element, env)?;
    let explicit = ctx.columns.len();
    let mut row_count = ctx.rows.len();
    let mut placed = place_items(element, &ctx, explicit, &mut row_count)?;
    placed.sort_by_key(|item| item.index);
    let column_count = placed
        .iter()
        .fold(explicit, |count, item| count.max(item.col_end));
    let mut columns = column_sizes(&ctx, column_count, &placed)?;
    let col_collapsed = fit_mask(ctx.column_fit.clone(), columns.len(), &placed, true);
    zero_collapsed(&mut columns, &col_collapsed);
    let measured = measure(&placed, &ctx, &columns, &col_collapsed)?;
    let mut rows = row_sizes(&ctx, row_count, &measured)?;
    let row_collapsed = fit_mask(ctx.row_fit.clone(), rows.len(), &placed, false);
    zero_collapsed(&mut rows, &row_collapsed);
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    let origin_y = state.cursor;
    put_items(
        &ctx,
        &placed,
        &Tracks {
            columns: &columns,
            rows: &rows,
            col_collapsed: &col_collapsed,
            row_collapsed: &row_collapsed,
        },
        origin_y,
        state,
        &mut fragments,
        &mut containers,
    )?;
    let block = grid_block_size(&ctx, &rows, &row_collapsed);
    record_out_of_flow_static_positions(element, &ctx, origin_y, block, state)?;
    state.children = fragments;
    state.containers = containers;
    state.cursor += block;
    state.pending = flow::Collapse::zero();
    state.placed_in_flow = !placed.is_empty() || block > flow::EPS;
    Ok(())
}

/// Records the hypothetical static position of each out-of-flow child of a grid container.
///
/// Spec: CSS Grid Layout Module Level 1 §9.2 (Static Position). An absolutely-positioned
/// child of a grid container aligns within the container's content area according to
/// `justify-self`/`justify-items` and `align-self`/`align-items`.
fn record_out_of_flow_static_positions(
    element: &ElementNode<'_>,
    ctx: &GridCtx<'_>,
    origin_y: f64,
    block_size: f64,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let origin_x = ctx.env.style.border.left + ctx.env.metrics.padding.left;
    let inline_extent = ctx.content_width;
    let mut block_extent = block_size.max(ctx.env.metrics.min_height);
    if let Some(max_h) = ctx.env.metrics.max_height {
        block_extent = block_extent.min(max_h).max(ctx.env.metrics.min_height);
    }
    let ltr = ctx.env.style.direction == ae_text::BaseDirection::Ltr;
    let rtl = !ltr;
    for (index, child) in element.children.iter().enumerate() {
        let crate::tree::Node::Element(node) = child else {
            continue;
        };
        let used = crate::used::resolve_cached(
            node.style,
            &ctx.inherited,
            Some(ctx.env.ctx.cache.as_ref()),
        )?;
        if used.display == crate::used::Display::None || !used.position.is_out_of_flow() {
            continue;
        }
        let align_w = self_alignment(node.style, "justify-self", ctx.items.inline, rtl)?;
        let align_h = self_alignment(node.style, "align-self", ctx.items.block, false)?;
        let (inline_at, inline_align) = match align_w {
            ItemAlign::Start | ItemAlign::Stretch | ItemAlign::FirstBaseline => (0.0, 0.0),
            ItemAlign::Center => (inline_extent / 2.0, 0.5),
            ItemAlign::End | ItemAlign::LastBaseline => (inline_extent, 1.0),
        };
        let x = if ltr {
            origin_x + inline_at
        } else {
            origin_x + inline_extent - inline_at
        };
        let (block_at, block_align) = match align_h {
            ItemAlign::Start | ItemAlign::Stretch | ItemAlign::FirstBaseline => (0.0, 0.0),
            ItemAlign::Center => (block_extent / 2.0, 0.5),
            ItemAlign::End | ItemAlign::LastBaseline => (block_extent, 1.0),
        };
        state.record_aligned_static_anchor(
            vec![index],
            x,
            origin_y + block_at,
            ltr,
            inline_align,
            block_align,
        );
    }
    Ok(())
}

/// Intrinsic min-content and max-content inline widths of a CSS Grid container.
///
/// Spec: CSS Grid 1 §11.1 & §11.4. Sums resolved track min-content and
/// max-content contributions plus `column-gap`.
fn solve_grid_intrinsic_columns(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &ae_text::FontSet,
    inherited: &crate::used::Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let font = used.font_size;
    let root = used.root_font_size;
    let col_gap = used::gap_px(element.style, "column-gap", font, root, None)?;
    let mut columns = template_tracks(
        element,
        None,
        "grid-template-columns",
        None,
        col_gap,
        font,
        root,
    )?;
    let auto_columns = auto_tracks(element.style, "grid-auto-columns", None, font, root)?;
    let areas = named_areas(element.style)?;
    grow_explicit(&mut columns, &auto_columns, area_extent(&areas, false));
    area_line_names(&areas, &mut columns.lines, false);
    let child_inherited = inherited.child(used);
    let initial_cols = columns.tracks.len().max(1);
    grow_explicit(&mut columns, &auto_columns, initial_cols);
    let placed = place_children(
        element,
        &child_inherited,
        initial_cols,
        &columns.lines,
        false,
    )?;
    let col_count = placed
        .iter()
        .fold(columns.tracks.len(), |count, item| count.max(item.col_end));
    grow_explicit(&mut columns, &auto_columns, col_count);
    let tracks = &columns.tracks;
    if tracks.is_empty() {
        return Ok((0.0, 0.0));
    }
    let mut spans = Vec::with_capacity(placed.len());
    let mut fr_max = vec![0.0_f64; tracks.len()];
    for item in &placed {
        let (min, max, auto_min) = match &item.source {
            GridSource::Element(child) => {
                let child_used = crate::used::resolve_cached(child.style, &child_inherited, cache)?;
                let (lo, hi) = grid_item_inline_contribution(
                    child,
                    &child_used,
                    fonts,
                    &child_inherited,
                    cache,
                )?;
                (lo, hi, has_automatic_inline_min(&child_used))
            }
            GridSource::Text(text) => {
                let (tmin, tmax) = crate::inline::measure_text_cached(text, used, fonts, cache)?;
                (tmin.max(0.0), tmax.max(tmin).max(0.0), true)
            }
        };
        if item.col_end == item.col + 1 && item.col < fr_max.len() {
            fr_max[item.col] = fr_max[item.col].max(max);
        }
        spans.push(ItemSpan {
            start: item.col,
            end: item.col_end,
            min,
            max,
            auto_min,
        });
    }
    let mut limits = tracks.iter().copied().map(track_limit).collect::<Vec<_>>();
    apply_spans(&mut limits, &spans, col_gap);
    clamp_fit_content(&mut limits);
    let min_sum: f64 = limits.iter().map(|limit| limit.base.max(0.0)).sum();
    let max_sum: f64 = limits
        .iter()
        .enumerate()
        .map(|(idx, limit)| {
            let growth = limit.growth.unwrap_or(limit.base).max(limit.base);
            let with_fr = if limit.share > flow::EPS {
                growth.max(fr_max[idx])
            } else {
                growth
            };
            with_fr.max(0.0)
        })
        .sum();
    let gaps = col_gap * unit_px(tracks.len().saturating_sub(1));
    Ok((min_sum + gaps, (max_sum + gaps).max(min_sum + gaps)))
}

pub(crate) fn inline_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &ae_text::FontSet,
    inherited: &crate::used::Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    LayoutError::check_stack()?;
    if establishes_subgrid(element.style, "grid-template-columns") {
        return block::flow_content_intrinsic_cached(element, fonts, inherited, cache);
    }
    let memo = cache.and_then(|c| {
        c.get_intrinsic(element, 0, inherited)
            .map(Ok)
            .or_else(|| c.node_id(element).map(Err))
    });
    if let Some(Ok((_, size))) = memo {
        return Ok(size);
    }
    let used = crate::used::resolve_cached(element.style, inherited, cache)?;
    // Spec: CSS Conditional 5 §2.1 & CSS Containment 3 §3.2 (`inline-size` / `size`).
    let size = if used.container.is_some() {
        (0.0, 0.0)
    } else {
        solve_grid_intrinsic_columns(element, &used, fonts, inherited, cache)?
    };
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 0, inherited, size);
    }
    Ok(size)
}

struct GridCtx<'a> {
    env: &'a BoxEnv<'a>,
    /// Container slot copied onto anonymous text fragments.
    node: Option<NodeSlot>,
    /// Owning pseudo-element tag copied onto anonymous text fragments.
    box_pseudo: Option<ae_style::computed::BoxPseudo>,
    inherited: crate::used::Inherited,
    content_width: f64,
    content_height: Option<f64>,
    columns: Vec<Track>,
    auto_columns: Vec<Track>,
    rows: Vec<Track>,
    auto_rows: Vec<Track>,
    /// Columns created by `repeat(auto-fit)` that collapse when empty.
    column_fit: Option<std::ops::Range<usize>>,
    /// Rows created by `repeat(auto-fit)` that collapse when empty.
    row_fit: Option<std::ops::Range<usize>>,
    /// Names on each column line, including the line after the last track.
    column_lines: Vec<Vec<String>>,
    /// Names on each row line, including the line after the last track.
    row_lines: Vec<Vec<String>>,
    col_gap: f64,
    row_gap: f64,
    items: ItemAxes,
    tracks: StretchAxes,
    flow: AutoFlow,
    /// Set when this axis is a subgrid adopted from the parent.
    column_sub: SubgridFrame,
    row_sub: SubgridFrame,
}

struct SubgridFrame {
    lock: bool,
    start: f64,
    end: f64,
    gutter: f64,
}

impl SubgridFrame {
    fn open() -> Self {
        Self {
            lock: false,
            start: 0.0,
            end: 0.0,
            gutter: 0.0,
        }
    }
}

struct ItemAxes {
    inline: ItemAlign,
    block: ItemAlign,
}

/// Content distribution of the tracks on one axis.
///
/// Spec: CSS Box Alignment 3 §5.2 (`justify-content`, `align-content`) and
/// §5.3. `stretch` grows `auto`-sized tracks to fill the content box; the other
/// values place the natural track band inside it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentAlign {
    Stretch,
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

struct StretchAxes {
    inline: ContentAlign,
    block: ContentAlign,
}

impl<'a> GridCtx<'a> {
    fn new(element: &ElementNode<'_>, env: &'a BoxEnv<'a>) -> Result<Self, LayoutError> {
        let style = env.style;
        let font = style.font_size;
        let root = style.root_font_size;
        let content_width = env.metrics.solved.content;
        let content_height = env.metrics.content_height;
        let adopted = env.ctx.adopted.as_ref();
        let column_sub = subgrid_built(element, style, "grid-template-columns", adopted)?;
        let row_sub = subgrid_built(element, style, "grid-template-rows", adopted)?;
        let col_gap = column_sub.gap.unwrap_or(used::gap_px(
            element.style,
            "column-gap",
            font,
            root,
            Some(content_width),
        )?);
        let row_gap = row_sub.gap.unwrap_or(used::gap_px(
            element.style,
            "row-gap",
            font,
            root,
            content_height,
        )?);
        let mut columns = template_tracks(
            element,
            adopted,
            "grid-template-columns",
            Some(content_width),
            col_gap,
            font,
            root,
        )?;
        let mut rows = template_tracks(
            element,
            adopted,
            "grid-template-rows",
            content_height,
            row_gap,
            font,
            root,
        )?;
        let auto_columns = if column_sub.frame.lock {
            Vec::new()
        } else {
            auto_tracks(
                element.style,
                "grid-auto-columns",
                Some(content_width),
                font,
                root,
            )?
        };
        let auto_rows = if row_sub.frame.lock {
            Vec::new()
        } else {
            auto_tracks(element.style, "grid-auto-rows", content_height, font, root)?
        };
        // Spec: CSS Grid 1 §7.1 and §7.3.2. `grid-template-areas` contributes
        // explicit tracks and implicitly-assigned line names.
        let areas = named_areas(element.style)?;
        if !column_sub.frame.lock {
            grow_explicit(&mut columns, &auto_columns, area_extent(&areas, false));
            area_line_names(&areas, &mut columns.lines, false);
        }
        if !row_sub.frame.lock {
            grow_explicit(&mut rows, &auto_rows, area_extent(&areas, true));
            area_line_names(&areas, &mut rows.lines, true);
        }
        let rtl = style.direction == ae_text::BaseDirection::Rtl;
        Ok(Self {
            node: element.node,
            box_pseudo: element.style.box_pseudo,
            inherited: env.ctx.inherited.child(style),
            columns: columns.tracks,
            auto_columns,
            rows: rows.tracks,
            auto_rows,
            column_fit: columns.fit,
            row_fit: rows.fit,
            column_lines: columns.lines,
            row_lines: rows.lines,
            col_gap,
            row_gap,
            flow: auto_flow(element.style)?,
            column_sub: column_sub.frame,
            row_sub: row_sub.frame,
            items: ItemAxes {
                inline: axis_alignment(element.style, "justify-items", rtl)?,
                block: axis_alignment(element.style, "align-items", false)?,
            },
            tracks: StretchAxes {
                inline: content_align(element.style, "justify-content", rtl)?,
                block: content_align(element.style, "align-content", false)?,
            },
            content_width,
            content_height,
            env,
        })
    }
}
/// Parses one explicit track list, adopting parent tracks for a subgrid axis.
///
/// Spec: CSS Grid 1 §7.2 and CSS Grid 2 §7.2.
fn template_tracks(
    element: &ElementNode<'_>,
    adopted: Option<&block::AdoptedGrid>,
    axis: &str,
    basis: Option<f64>,
    gap: f64,
    font: f64,
    root: f64,
) -> Result<ParsedTracks, LayoutError> {
    if establishes_subgrid(element.style, axis) {
        let chunks = subgrid_chunks(element.style, axis)?;
        let parent = if axis == "grid-template-rows" {
            adopted.and_then(|grid| grid.rows.as_ref())
        } else {
            adopted.and_then(|grid| grid.columns.as_ref())
        };
        return adopted_tracks(parent, &chunks);
    }
    parse_tracks(&TrackParse {
        style: element.style,
        name: axis,
        basis,
        font,
        root,
        allow_repeat: true,
        gap,
        limit: basis,
    })
}
fn edge_extra(style: &UsedStyle, vertical: bool, start: bool) -> f64 {
    let border = match (vertical, start) {
        (false, true) => style.border.left,
        (false, false) => style.border.right,
        (true, true) => style.border.top,
        (true, false) => style.border.bottom,
    };
    let padding = match (vertical, start) {
        (false, true) => &style.padding.left,
        (false, false) => &style.padding.right,
        (true, true) => &style.padding.top,
        (true, false) => &style.padding.bottom,
    };
    let margin = match (vertical, start) {
        (false, true) => &style.margin.left,
        (false, false) => &style.margin.right,
        (true, true) => &style.margin.top,
        (true, false) => &style.margin.bottom,
    };
    let pad = used::padding_px(padding, style.font_size, style.root_font_size, 0.0);
    let margin = used::margin_px(margin, style.font_size, style.root_font_size, 0.0).unwrap_or(0.0);
    border + pad + margin.max(0.0)
}

fn gutter_adjust(
    style: &ComputedStyle,
    name: &str,
    parent_gap: f64,
    used: &UsedStyle,
) -> Result<f64, LayoutError> {
    let own = match style.get(name) {
        None => return Ok(0.0),
        Some(PropertyValue::Keyword(keyword)) if keyword == "normal" => return Ok(0.0),
        Some(PropertyValue::LengthPercentage(length)) => used::resolve_length_for(
            style,
            length,
            used.font_size,
            used.root_font_size,
            Some(parent_gap),
        )
        .unwrap_or(0.0)
        .max(0.0),
        Some(PropertyValue::Percentage(percent)) => (parent_gap * percent / 100.0).max(0.0),
        Some(other) => return Err(LayoutError::unsupported(name, &other.serialize())),
    };
    Ok((own - parent_gap) / 2.0)
}

#[derive(Clone, Copy)]
enum TrackSizing {
    Fixed(f64),
    /// `fit-content()` argument. Caps a max-content growth limit.
    Limit(f64),
    Auto,
    MinContent,
    MaxContent,
}

#[derive(Clone, Copy)]
enum Track {
    Px(f64),
    /// A flexible track. `min` is the minimum track sizing function, `auto` for
    /// a bare `fr` and possibly content-sized in `minmax()`.
    Fr {
        min: TrackSizing,
        share: f64,
    },
    /// A definite `minmax()`. `max` is at least `min`.
    Fit {
        min: f64,
        max: f64,
    },
    /// A track with a content-sized min, max, or both.
    Content {
        min: TrackSizing,
        max: TrackSizing,
    },
}

impl Track {
    fn is_content(self) -> bool {
        match self {
            Track::Content { .. } => true,
            // Spec: CSS Grid 1 §7.2.4 and §11.4. A flexible track with an
            // intrinsic minimum takes its base size from item contributions.
            Track::Fr { min, .. } => fixed_sizing(min).is_none(),
            Track::Px(_) | Track::Fit { .. } => false,
        }
    }

    fn is_flexible(self) -> bool {
        matches!(self, Track::Fr { share, .. } if share > flow::EPS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemAlign {
    Stretch,
    Start,
    Center,
    End,
    FirstBaseline,
    LastBaseline,
}

impl ItemAlign {
    fn is_baseline(self) -> bool {
        matches!(self, Self::FirstBaseline | Self::LastBaseline)
    }
}

#[derive(Clone, Copy)]
struct GridMargins {
    top: UsedMargin,
    right: UsedMargin,
    bottom: UsedMargin,
    left: UsedMargin,
}

#[derive(Clone)]
enum GridSource<'a> {
    Element(&'a ElementNode<'a>),
    Text(String),
}

impl<'a> GridSource<'a> {
    fn element(&self) -> Option<&'a ElementNode<'a>> {
        match self {
            Self::Element(element) => Some(element),
            Self::Text(_) => None,
        }
    }
}
struct Placed<'a> {
    index: usize,
    source: GridSource<'a>,
    col: usize,
    row: usize,
    col_end: usize,
    row_end: usize,
}

fn column_sizes(
    ctx: &GridCtx<'_>,
    count: usize,
    placed: &[Placed<'_>],
) -> Result<Vec<f64>, LayoutError> {
    if ctx.column_sub.lock {
        let mut sizes = fixed_track_sizes(&ctx.columns);
        sizes.resize(count, 0.0);
        return Ok(sizes);
    }
    let tracks = tracks_with_implicit(&ctx.columns, &ctx.auto_columns, count, "grid-auto-columns")?;
    let budget = AxisBudget {
        limit: Some(ctx.content_width),
        gap: ctx.col_gap,
        stretch: ctx.tracks.inline == ContentAlign::Stretch,
    };
    if tracks.iter().any(|track| track.is_content()) {
        let spans = inline_spans(placed, ctx)?;
        return Ok(size_content_tracks(&tracks, &budget, &spans));
    }
    let mut sizes = resolve_tracks(&tracks, budget.limit, budget.gap);
    grow_tracks(&mut sizes, budget.limit, budget.gap, budget.stretch);
    Ok(sizes)
}

/// Appends `grid-auto-*` tracks until the implicit grid holds `count` tracks.
///
/// Spec: CSS Grid 1 §7.6. The auto track list repeats across implicit tracks.
fn tracks_with_implicit(
    explicit: &[Track],
    pattern: &[Track],
    count: usize,
    name: &str,
) -> Result<Vec<Track>, LayoutError> {
    let mut tracks = explicit.to_vec();
    if tracks.len() >= count {
        return Ok(tracks);
    }
    if pattern.is_empty() {
        return Err(LayoutError::unsupported(name, "auto"));
    }
    let explicit_len = tracks.len();
    while tracks.len() < count {
        let index = tracks.len() - explicit_len;
        tracks.push(pattern[index % pattern.len()]);
    }
    Ok(tracks)
}

/// Parses a `grid-auto-rows` or `grid-auto-columns` track list.
///
/// Spec: CSS Grid 1 §7.6. The initial value is `auto`, and the list cycles
/// across implicit tracks.
fn auto_tracks(
    style: &ComputedStyle,
    name: &str,
    basis: Option<f64>,
    font: f64,
    root: f64,
) -> Result<Vec<Track>, LayoutError> {
    match style.get(name) {
        None => Ok(vec![content_track(TrackSizing::Auto)]),
        Some(PropertyValue::Keyword(keyword)) if keyword == "auto" => {
            Ok(vec![content_track(TrackSizing::Auto)])
        }
        _ => Ok(parse_tracks(&TrackParse {
            style,
            name,
            basis,
            font,
            root,
            allow_repeat: false,
            gap: 0.0,
            limit: basis,
        })?
        .tracks),
    }
}

/// A named grid area from `grid-template-areas`.
struct NamedArea {
    name: String,
    row: usize,
    row_end: usize,
    col: usize,
    col_end: usize,
}

/// Parses `grid-template-areas` into named rectangles.
///
/// Spec: CSS Grid 2 §7.3. Every string is one row of cell tokens; all rows have
/// the same cell count, and a name's cells must form a filled rectangle.
fn named_areas(style: &ComputedStyle) -> Result<Vec<NamedArea>, LayoutError> {
    const NAME: &str = "grid-template-areas";
    match style.get(NAME) {
        None => Ok(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => {
            Ok(Vec::new())
        }
        Some(PropertyValue::Tokens(tokens)) => parse_area_templates(tokens),
        Some(other) => Err(LayoutError::unsupported(NAME, &other.serialize())),
    }
}

fn parse_area_templates(tokens: &[ComponentValue]) -> Result<Vec<NamedArea>, LayoutError> {
    const NAME: &str = "grid-template-areas";
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::String(text)) => {
                if rows.len() >= 10_000 {
                    return Err(LayoutError::unsupported(NAME, "rows"));
                }
                rows.push(area_cells(text)?);
            }
            other => return Err(bad(NAME, std::slice::from_ref(other))),
        }
    }
    parse_area_rows(&rows)
}

fn parse_area_rows(rows: &[Vec<Option<String>>]) -> Result<Vec<NamedArea>, LayoutError> {
    const NAME: &str = "grid-template-areas";
    if rows.is_empty() {
        return Err(LayoutError::unsupported(NAME, "cell-count"));
    }
    let width = rows[0].len();
    if rows.iter().any(|row| row.len() != width) {
        return Err(LayoutError::unsupported(NAME, "cell-count"));
    }
    let mut areas: Vec<NamedArea> = Vec::new();
    let mut grid: Vec<Vec<Option<usize>>> = vec![vec![None; width]; rows.len()];
    for (row, cells) in rows.iter().enumerate() {
        for (col, cell) in cells.iter().enumerate() {
            let Some(name) = cell else {
                continue;
            };
            let index = if let Some(index) = areas.iter().position(|area| &area.name == name) {
                index
            } else {
                areas.push(NamedArea {
                    name: name.clone(),
                    row,
                    row_end: row + 1,
                    col,
                    col_end: col + 1,
                });
                areas.len() - 1
            };
            let area = &mut areas[index];
            area.row = area.row.min(row);
            area.row_end = area.row_end.max(row + 1);
            area.col = area.col.min(col);
            area.col_end = area.col_end.max(col + 1);
            grid[row][col] = Some(index);
        }
    }
    for (index, area) in areas.iter().enumerate() {
        for cells in &grid[area.row..area.row_end] {
            if cells[area.col..area.col_end]
                .iter()
                .any(|cell| *cell != Some(index))
            {
                return Err(LayoutError::unsupported(NAME, "area-shape"));
            }
        }
    }
    Ok(areas)
}

/// Tokenizes one `grid-template-areas` row string using longest-match rules.
///
/// Spec: CSS Grid 2 §7.3 — whitespace separates tokens, one or more `.` form a
/// null cell token, one or more name code points form a named cell token (even
/// when adjacent to `.` without whitespace, e.g. `".media"`), and any other
/// character is a trash token.
fn area_cells(text: &str) -> Result<Vec<Option<String>>, LayoutError> {
    const NAME: &str = "grid-template-areas";
    let mut cells = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            let _ = chars.next();
        } else if ch == '.' {
            while chars.peek() == Some(&'.') {
                let _ = chars.next();
            }
            cells.push(None);
        } else if is_ident_code_point(ch) {
            let mut ident = String::new();
            while let Some(&c) = chars.peek() {
                if is_ident_code_point(c) {
                    ident.push(c.to_ascii_lowercase());
                    let _ = chars.next();
                } else {
                    break;
                }
            }
            cells.push(Some(ident));
        } else {
            return Err(LayoutError::unsupported(NAME, "trash"));
        }
    }
    if cells.is_empty() {
        return Err(LayoutError::unsupported(NAME, "cell-count"));
    }
    Ok(cells)
}

fn is_ident_code_point(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || character == '-'
        || character == '_'
        || (!character.is_ascii() && !character.is_control())
}

/// Largest line index reached by the named areas on one axis.
fn area_extent(areas: &[NamedArea], vertical: bool) -> usize {
    areas
        .iter()
        .map(|area| if vertical { area.row_end } else { area.col_end })
        .max()
        .unwrap_or(0)
}

/// Extends the explicit grid with `grid-auto-*` tracks for area-only rows/columns.
///
/// Spec: CSS Grid 1 §7.1. Rows and columns defined by `grid-template-areas` but
/// not sized by the template take their size from `grid-auto-rows`/`-columns`.
fn grow_explicit(parsed: &mut ParsedTracks, pattern: &[Track], count: usize) {
    if pattern.is_empty() || parsed.tracks.len() >= count {
        return;
    }
    let mut index = 0;
    while parsed.tracks.len() < count {
        parsed.tracks.push(pattern[index % pattern.len()]);
        parsed.lines.push(Vec::new());
        index += 1;
    }
}

/// Adds the implicitly-assigned `<area>-start`/`<area>-end` line names.
///
/// Spec: CSS Grid 1 §7.3.2.
fn area_line_names(areas: &[NamedArea], lines: &mut [Vec<String>], vertical: bool) {
    for area in areas {
        let (start, end) = if vertical {
            (area.row, area.row_end)
        } else {
            (area.col, area.col_end)
        };
        push_unique(lines, start, format!("{}-start", area.name));
        push_unique(lines, end, format!("{}-end", area.name));
    }
}

fn push_unique(lines: &mut [Vec<String>], index: usize, name: String) {
    if let Some(line) = lines.get_mut(index)
        && !line.contains(&name)
    {
        line.push(name);
    }
}
/// Resolves item margins against the grid area's inline size.
///
/// Spec: CSS Grid 1 §6.4. In horizontal writing modes all percentage margins,
/// including top and bottom margins, use the containing block's inline size.
fn item_margins(used: &UsedStyle, basis: f64) -> GridMargins {
    let font = used.font_size;
    let root = used.root_font_size;
    GridMargins {
        top: used::margin_edge(&used.margin.top, font, root, basis),
        right: used::margin_edge(&used.margin.right, font, root, basis),
        bottom: used::margin_edge(&used.margin.bottom, font, root, basis),
        left: used::margin_edge(&used.margin.left, font, root, basis),
    }
}

/// Returns a border-box offset inside a grid area on one axis.
///
/// Spec: CSS Grid 1 §10.2. Positive free space is distributed equally to auto
/// margins before self-alignment, so any distributed margin disables the
/// alignment property in that axis. If the free space is zero or negative,
/// auto margins are zero and the item overflows according to its alignment.
fn axis_border_offset(
    area: f64,
    border_box: f64,
    start: UsedMargin,
    end: UsedMargin,
    align: ItemAlign,
) -> f64 {
    let free = area - border_box - start.fixed - end.fixed;
    let auto_count = usize::from(start.auto) + usize::from(end.auto);
    if free > flow::EPS && auto_count != 0 {
        return start.with_auto_share(free / unit_px(auto_count));
    }
    // Spec: CSS Box Alignment 3 §9.3. Baseline alignment is resolved by the
    // caller; anywhere else the group's fallback is start.
    let alignment_offset = match align {
        ItemAlign::Stretch
        | ItemAlign::Start
        | ItemAlign::FirstBaseline
        | ItemAlign::LastBaseline => 0.0,
        ItemAlign::Center => free / 2.0,
        ItemAlign::End => free,
    };
    start.fixed + alignment_offset
}

fn edge_sum(used: &UsedStyle, vertical: bool, basis: f64) -> f64 {
    let border = if vertical {
        used.border.vertical()
    } else {
        used.border.horizontal()
    };
    let (start, end) = if vertical {
        (&used.padding.top, &used.padding.bottom)
    } else {
        (&used.padding.left, &used.padding.right)
    };
    border
        + used::padding_px(start, used.font_size, used.root_font_size, basis)
        + used::padding_px(end, used.font_size, used.root_font_size, basis)
}

fn flip_item_align(align: ItemAlign) -> ItemAlign {
    match align {
        ItemAlign::Stretch
        | ItemAlign::Start
        | ItemAlign::FirstBaseline
        | ItemAlign::LastBaseline => ItemAlign::End,
        ItemAlign::Center => ItemAlign::Center,
        ItemAlign::End => ItemAlign::Start,
    }
}

fn axis_alignment(
    style: &ComputedStyle,
    name: &str,
    rtl_inline: bool,
) -> Result<ItemAlign, LayoutError> {
    let keyword = flex::align_value(style, name)?;
    // Spec: CSS Box Alignment 3 §9.2. Only the block axis (align-*) forms
    // baseline groups; inline-axis baseline alignment is not implemented.
    item_align_keyword(name, &keyword, name == "align-items", rtl_inline)
}

fn item_align_keyword(
    name: &str,
    keyword: &str,
    block_axis: bool,
    rtl_inline: bool,
) -> Result<ItemAlign, LayoutError> {
    match keyword {
        "normal" | "stretch" => Ok(ItemAlign::Stretch),
        "start" | "flex-start" | "self-start" => Ok(ItemAlign::Start),
        "left" => Ok(if rtl_inline {
            ItemAlign::End
        } else {
            ItemAlign::Start
        }),
        "center" => Ok(ItemAlign::Center),
        "end" | "flex-end" | "self-end" => Ok(ItemAlign::End),
        "right" => Ok(if rtl_inline {
            ItemAlign::Start
        } else {
            ItemAlign::End
        }),
        // Spec: CSS Box Alignment 3 §4.2. `baseline` computes to `first baseline`.
        "baseline" | "first baseline" if block_axis => Ok(ItemAlign::FirstBaseline),
        "last baseline" if block_axis => Ok(ItemAlign::LastBaseline),
        other => Err(LayoutError::unsupported(name, other)),
    }
}

fn content_align(
    style: &ComputedStyle,
    name: &str,
    rtl_inline: bool,
) -> Result<ContentAlign, LayoutError> {
    let value = flex::align_value(style, name)?;
    // `safe` / `unsafe` only choose an overflow fallback; the distribution
    // itself is unchanged.
    let value = value
        .strip_prefix("safe ")
        .or_else(|| value.strip_prefix("unsafe "))
        .unwrap_or(&value);
    Ok(match value {
        "normal" | "stretch" => ContentAlign::Stretch,
        // `safe` / `unsafe` overflow fallbacks do not change the distribution;
        // baseline content distribution is not implemented, so it keeps the
        // band at its start edge instead of aborting the page (CSS Box
        // Alignment 3 §5.2 and §5.3).
        "start" | "flex-start" | "baseline" | "first baseline" | "last baseline" => {
            ContentAlign::Start
        }
        "left" => {
            if rtl_inline {
                ContentAlign::End
            } else {
                ContentAlign::Start
            }
        }
        "center" => ContentAlign::Center,
        "end" | "flex-end" => ContentAlign::End,
        "right" => {
            if rtl_inline {
                ContentAlign::Start
            } else {
                ContentAlign::End
            }
        }
        "space-between" => ContentAlign::SpaceBetween,
        "space-around" => ContentAlign::SpaceAround,
        "space-evenly" => ContentAlign::SpaceEvenly,
        other => return Err(LayoutError::unsupported(name, other)),
    })
}

/// Resolves `justify-self` or `align-self` against the container default.
///
/// Spec: CSS Box Alignment 3 §6.1.5 and §6.2.5. `auto` uses the corresponding
/// `justify-items` or `align-items` value.
fn self_alignment(
    style: &ComputedStyle,
    name: &str,
    container: ItemAlign,
    rtl_inline: bool,
) -> Result<ItemAlign, LayoutError> {
    let keyword = match style.get(name) {
        None => "auto".to_owned(),
        Some(PropertyValue::Keyword(keyword)) => keyword.clone(),
        Some(_) => flex::align_value(style, name)?,
    };
    if keyword == "auto" {
        return Ok(container);
    }
    item_align_keyword(name, &keyword, name == "align-self", rtl_inline)
}
