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

use std::rc::Rc;

use ae_base::NodeSlot;

use crate::block::{self, BoxEnv, FlowState};
use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::flex::{self, BaselineGroup};
use crate::flow::{self, content_width_spec, shift_fragment, unit_px};
use crate::fragment::Fragment;
use crate::tree::{ElementNode, LaidQueryContainer};
use crate::used::{self, Role, UsedMargin, UsedStyle, resolve, resolve_specified};
use ae_css::{BlockKind, CalcExpr, ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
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

struct SubgridBuilt {
    gap: Option<f64>,
    frame: SubgridFrame,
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

fn is_grid_box(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(display)) if display == "grid" || display == "inline-grid"
    )
}

fn establishes_subgrid(style: &ComputedStyle, axis: &str) -> bool {
    is_grid_box(style) && subgrid_value(style.get(axis)).is_some()
}

fn subgrid_value(value: Option<&PropertyValue>) -> Option<SubgridValue<'_>> {
    match value? {
        PropertyValue::Keyword(keyword) if keyword == "subgrid" => Some(SubgridValue::Bare),
        PropertyValue::Tokens(tokens) if leading_ident_is(tokens, "subgrid") => {
            Some(SubgridValue::Named(tokens))
        }
        _ => None,
    }
}

enum SubgridValue<'a> {
    Bare,
    Named(&'a [ComponentValue]),
}

fn subgrid_built(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    axis: &str,
    adopted: Option<&block::AdoptedGrid>,
) -> Result<SubgridBuilt, LayoutError> {
    if !establishes_subgrid(element.style, axis) {
        return Ok(SubgridBuilt {
            gap: None,
            frame: SubgridFrame::open(),
        });
    }
    let parent = if axis == "grid-template-rows" {
        adopted.and_then(|grid| grid.rows.as_ref())
    } else {
        adopted.and_then(|grid| grid.columns.as_ref())
    };
    let Some(parent) = parent else {
        return Ok(SubgridBuilt {
            gap: None,
            frame: SubgridFrame::open(),
        });
    };
    let vertical = axis == "grid-template-rows";
    let gap_name = if vertical { "row-gap" } else { "column-gap" };
    Ok(SubgridBuilt {
        gap: Some(parent.gap),
        frame: SubgridFrame {
            lock: true,
            start: edge_extra(style, vertical, true),
            end: edge_extra(style, vertical, false),
            gutter: gutter_adjust(element.style, gap_name, parent.gap, style)?,
        },
    })
}

fn adopted_tracks(
    axis: Option<&block::AdoptedAxis>,
    chunks: &[NameChunk],
) -> Result<ParsedTracks, LayoutError> {
    let Some(axis) = axis else {
        return Ok(plain_tracks(Vec::new()));
    };
    let tracks = axis
        .sizes
        .iter()
        .copied()
        .map(Track::Px)
        .collect::<Vec<_>>();
    let lines = merge_subgrid_names(&axis.lines, chunks, tracks.len() + 1)?;
    Ok(ParsedTracks {
        tracks,
        lines,
        fit: None,
    })
}

enum NameChunk {
    List(Vec<String>),
    Repeat {
        count: usize,
        lists: Vec<Vec<String>>,
    },
    Fill(Vec<Vec<String>>),
}

fn subgrid_chunks(style: &ComputedStyle, axis: &str) -> Result<Vec<NameChunk>, LayoutError> {
    match subgrid_value(style.get(axis)) {
        Some(SubgridValue::Bare) | None => Ok(Vec::new()),
        Some(SubgridValue::Named(tokens)) => parse_subgrid_names(tokens, axis),
    }
}

fn merged_axis_lines(
    style: &ComputedStyle,
    axis: &str,
    parent: &[Vec<String>],
) -> Result<Vec<Vec<String>>, LayoutError> {
    let chunks = subgrid_chunks(style, axis)?;
    merge_subgrid_names(parent, &chunks, parent.len())
}

fn merge_subgrid_names(
    parent: &[Vec<String>],
    chunks: &[NameChunk],
    line_count: usize,
) -> Result<Vec<Vec<String>>, LayoutError> {
    let mut lines = if parent.len() == line_count {
        parent.to_vec()
    } else {
        vec![Vec::new(); line_count]
    };
    for (index, names) in expand_name_chunks(chunks, line_count)?
        .into_iter()
        .enumerate()
    {
        if let Some(line) = lines.get_mut(index) {
            line.extend(names);
        }
    }
    Ok(lines)
}

/// Expands a subgrid line-name list to at most `line_count` entries.
///
/// Spec: CSS Grid 2 §7.2. Excess name lists are ignored. `repeat(auto-fill)`
/// fills only the lines that the fixed lists have not already covered.
fn expand_name_chunks(
    chunks: &[NameChunk],
    line_count: usize,
) -> Result<Vec<Vec<String>>, LayoutError> {
    let mut before = Vec::new();
    let mut pattern: Option<&[Vec<String>]> = None;
    let mut after = Vec::new();
    for chunk in chunks {
        match chunk {
            NameChunk::List(names) if pattern.is_none() => before.push(names.clone()),
            NameChunk::List(names) => after.push(names.clone()),
            NameChunk::Repeat { count, lists } if pattern.is_none() => {
                for _ in 0..*count {
                    before.extend(lists.iter().cloned());
                }
            }
            NameChunk::Repeat { count, lists } => {
                for _ in 0..*count {
                    after.extend(lists.iter().cloned());
                }
            }
            NameChunk::Fill(lists) => {
                if pattern.is_some() {
                    return Err(LayoutError::unsupported(
                        "grid-template-columns",
                        "auto-fill",
                    ));
                }
                pattern = Some(lists);
            }
        }
    }
    let mut names = before;
    if let Some(pattern) = pattern.filter(|lists| !lists.is_empty()) {
        let remaining = line_count.saturating_sub(names.len() + after.len());
        let reps = remaining / pattern.len();
        for _ in 0..reps {
            names.extend(pattern.iter().cloned());
        }
    }
    names.extend(after);
    names.truncate(line_count);
    Ok(names)
}

fn parse_subgrid_names(
    tokens: &[ComponentValue],
    axis: &str,
) -> Result<Vec<NameChunk>, LayoutError> {
    let mut index = skip_ident(tokens, "subgrid")?;
    let mut chunks = Vec::new();
    let mut filled = false;
    while index < tokens.len() {
        index = skip_ws(tokens, index);
        if index >= tokens.len() {
            break;
        }
        match &tokens[index] {
            ComponentValue::SimpleBlock { kind, value } if *kind == BlockKind::Square => {
                chunks.push(NameChunk::List(ident_list(value, axis)?));
                index += 1;
            }
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("repeat") => {
                let chunk = parse_name_repeat(value, axis)?;
                if matches!(chunk, NameChunk::Fill(_)) {
                    if filled {
                        return Err(LayoutError::unsupported(axis, "auto-fill"));
                    }
                    filled = true;
                }
                chunks.push(chunk);
                index += 1;
            }
            _ => return Err(LayoutError::unsupported(axis, "subgrid")),
        }
    }
    Ok(chunks)
}

fn parse_name_repeat(args: &[ComponentValue], axis: &str) -> Result<NameChunk, LayoutError> {
    let mut index = skip_ws(args, 0);
    let Some(head) = args.get(index) else {
        return Err(LayoutError::unsupported(axis, "repeat"));
    };
    index += 1;
    match head {
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident.eq_ignore_ascii_case("auto-fill") =>
        {
            take_comma(args, &mut index, axis)?;
            Ok(NameChunk::Fill(name_lists(args, index, axis)?))
        }
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident.eq_ignore_ascii_case("auto-fit") =>
        {
            Err(LayoutError::unsupported(axis, "auto-fit"))
        }
        ComponentValue::PreservedToken(Token::Number { value, .. }) => {
            let count = positive_usize(*value)
                .filter(|count| *count <= 10_000)
                .ok_or_else(|| LayoutError::unsupported(axis, "repeat"))?;
            take_comma(args, &mut index, axis)?;
            Ok(NameChunk::Repeat {
                count,
                lists: name_lists(args, index, axis)?,
            })
        }
        _ => Err(LayoutError::unsupported(axis, "repeat")),
    }
}

fn name_lists(
    args: &[ComponentValue],
    mut index: usize,
    axis: &str,
) -> Result<Vec<Vec<String>>, LayoutError> {
    let mut lists = Vec::new();
    while index < args.len() {
        index = skip_ws(args, index);
        if index >= args.len() {
            break;
        }
        match &args[index] {
            ComponentValue::SimpleBlock { kind, value } if *kind == BlockKind::Square => {
                lists.push(ident_list(value, axis)?);
                index += 1;
            }
            _ => return Err(LayoutError::unsupported(axis, "repeat")),
        }
    }
    if lists.is_empty() {
        return Err(LayoutError::unsupported(axis, "repeat"));
    }
    Ok(lists)
}

fn take_comma(args: &[ComponentValue], index: &mut usize, axis: &str) -> Result<(), LayoutError> {
    *index = skip_ws(args, *index);
    match args.get(*index) {
        Some(ComponentValue::PreservedToken(Token::Comma)) => {
            *index += 1;
            Ok(())
        }
        _ => Err(LayoutError::unsupported(axis, "repeat")),
    }
}

fn ident_list(values: &[ComponentValue], axis: &str) -> Result<Vec<String>, LayoutError> {
    let mut names = Vec::new();
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(ident))
                if !ident.eq_ignore_ascii_case("span") && !ident.eq_ignore_ascii_case("auto") =>
            {
                names.push(ident.to_ascii_lowercase());
            }
            _ => return Err(LayoutError::unsupported(axis, "line-name")),
        }
    }
    Ok(names)
}

fn leading_ident_is(tokens: &[ComponentValue], ident: &str) -> bool {
    tokens
        .iter()
        .find(|token| !matches!(token, ComponentValue::PreservedToken(Token::Whitespace)))
        .is_some_and(|token| match token {
            ComponentValue::PreservedToken(Token::Ident(name)) => name.eq_ignore_ascii_case(ident),
            _ => false,
        })
}

fn skip_ident(tokens: &[ComponentValue], ident: &str) -> Result<usize, LayoutError> {
    let index = skip_ws(tokens, 0);
    match tokens.get(index) {
        Some(ComponentValue::PreservedToken(Token::Ident(name)))
            if name.eq_ignore_ascii_case(ident) =>
        {
            Ok(index + 1)
        }
        _ => Err(LayoutError::unsupported("grid-template-columns", "subgrid")),
    }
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
        Some(PropertyValue::LengthPercentage(length)) => used::resolve_length(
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

fn subgrid_axis(source: &GridSource<'_>, axis: &str) -> bool {
    source
        .element()
        .is_some_and(|element| establishes_subgrid(element.style, axis))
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

struct Tracks<'a> {
    columns: &'a [f64],
    rows: &'a [f64],
    col_collapsed: &'a [bool],
    row_collapsed: &'a [bool],
}

fn grid_block_size(ctx: &GridCtx<'_>, rows: &[f64], collapsed: &[bool]) -> f64 {
    let spanned = span_size(rows, 0, rows.len(), ctx.row_gap, collapsed);
    ctx.content_height.unwrap_or(spanned)
}

fn fixed_track_sizes(tracks: &[Track]) -> Vec<f64> {
    tracks
        .iter()
        .map(|track| match *track {
            Track::Px(px) => px.max(0.0),
            Track::Fit { min, .. } => min.max(0.0),
            Track::Fr { min, .. } | Track::Content { min, .. } => fixed_sizing(min).unwrap_or(0.0),
        })
        .collect()
}

fn row_sizes(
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

fn resolve_tracks(tracks: &[Track], limit: Option<f64>, gap: f64) -> Vec<f64> {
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

fn grow_tracks(sizes: &mut [f64], limit: Option<f64>, gap: f64, stretch: bool) {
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
struct AxisBudget {
    limit: Option<f64>,
    gap: f64,
    stretch: bool,
}

struct ItemSpan {
    start: usize,
    end: usize,
    min: f64,
    max: f64,
    /// Whether this item's minimum contribution comes from an automatic minimum
    /// size (`min-width: auto` with no definite/intrinsic `width`).
    /// Spec: CSS Grid 1 §6.6.
    auto_min: bool,
}

struct TrackLimit {
    base: f64,
    growth: Option<f64>,
    min: TrackSizing,
    max: TrackSizing,
    share: f64,
}

/// Sizes tracks that depend on item contributions.
///
/// Spec: CSS Grid 1 §11.4–§11.8. Infinite growth limits collapse to the base
/// size, free space fills up to those limits, flexible tracks take what
/// remains, and only an `auto` maximum stretches further.
fn size_content_tracks(tracks: &[Track], budget: &AxisBudget, spans: &[ItemSpan]) -> Vec<f64> {
    let mut limits = tracks.iter().copied().map(track_limit).collect::<Vec<_>>();
    apply_spans(&mut limits, spans, budget.gap);
    finish_sizes(&mut limits, budget, spans)
}

fn track_limit(track: Track) -> TrackLimit {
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

fn apply_spans(limits: &mut [TrackLimit], spans: &[ItemSpan], gap: f64) {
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
fn clamp_fit_content(limits: &mut [TrackLimit]) {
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

fn inline_spans(placed: &[Placed<'_>], ctx: &GridCtx<'_>) -> Result<Vec<ItemSpan>, LayoutError> {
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
fn has_automatic_inline_min(used: &UsedStyle) -> bool {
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
fn source_contribution(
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
fn grid_item_inline_contribution(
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

fn subgrid_column_spans(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
) -> Result<Vec<ItemSpan>, LayoutError> {
    let count = item.col_end.saturating_sub(item.col);
    if count == 0 {
        return Ok(Vec::new());
    }
    let Some(element) = item.source.element() else {
        return Ok(Vec::new());
    };
    let used = crate::used::resolve_cached(
        element.style,
        &ctx.inherited,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    let inherited = ctx.inherited.child(&used);
    let lines = merged_axis_lines(
        element.style,
        "grid-template-columns",
        &slice_lines(&ctx.column_lines, item.col, item.col_end),
    )?;
    let places = place_children(element, &inherited, count, &lines, true)?;
    let gutter = gutter_adjust(element.style, "column-gap", ctx.col_gap, &used)?;
    let mut spans = Vec::new();
    for place in places {
        let lead = if place.col == 0 {
            edge_extra(&used, false, true)
        } else {
            gutter
        };
        let tail = if place.col_end == count {
            edge_extra(&used, false, false)
        } else {
            gutter
        };
        let origin = item.col + place.col;
        let end = item.col + place.col_end;
        if subgrid_axis(&place.source, "grid-template-columns") {
            let nested = Placed {
                index: place.index,
                source: place.source.clone(),
                col: origin,
                row: place.row,
                col_end: end,
                row_end: place.row_end,
            };
            for mut span in subgrid_column_spans(&nested, ctx)? {
                if span.start == item.col {
                    span.min += lead;
                    span.max += lead;
                }
                if span.end == item.col_end {
                    span.min += tail;
                    span.max += tail;
                }
                span.min = span.min.max(0.0);
                span.max = span.max.max(0.0);
                spans.push(span);
            }
        } else {
            let (min, max, auto_min) = source_contribution(&place.source, &used, &inherited, ctx)?;
            spans.push(ItemSpan {
                start: origin,
                end,
                min: (min + lead + tail).max(0.0),
                max: (max + lead + tail).max(0.0),
                auto_min,
            });
        }
    }
    Ok(spans)
}

fn place_children<'a>(
    element: &'a ElementNode<'a>,
    inherited: &crate::used::Inherited,
    columns: usize,
    column_lines: &[Vec<String>],
    lock_columns: bool,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    let mut needed = columns;
    let mut specs = Vec::new();
    for child in crate::anonymous::flow_children(&element.children) {
        match child {
            crate::anonymous::Child::Text(run) => specs.push(Spec {
                index: run.index,
                order: 0,
                source: GridSource::Text(run.source),
                col: AxisPos::Auto(1),
                row: AxisPos::Fixed(0, 1),
            }),
            crate::anonymous::Child::Element {
                index,
                element: child,
            } => {
                let used = resolve(child.style, inherited)?;
                if used.display == crate::used::Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                // Spec: CSS Grid 1 §6 — `float` has no effect on a grid item.
                let (start, end) = bind_lines(
                    axis_lines(
                        child.style,
                        "grid-column",
                        "grid-column-start",
                        "grid-column-end",
                    )?,
                    column_lines,
                )?;
                let col = resolve_axis(
                    start,
                    end,
                    columns,
                    !lock_columns,
                    lock_columns,
                    &mut needed,
                )?;
                specs.push(Spec {
                    index,
                    order: used::integer_of(child.style, "order", 0)?,
                    source: GridSource::Element(child),
                    col,
                    row: AxisPos::Fixed(0, 1),
                });
            }
        }
    }
    let width = if lock_columns {
        columns
    } else {
        needed.max(columns)
    };
    let mut row_count = 1_usize;
    place_specs(specs, width, &mut row_count)
}

fn place_specs<'a>(
    specs: Vec<Spec<'a>>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    if columns == 0 {
        return Err(LayoutError::unsupported("grid-template-columns", "missing"));
    }
    let mut occupied = vec![vec![false; columns]];
    let mut placed = Vec::new();
    let mut autos = Vec::new();
    for spec in specs {
        match spec.col {
            AxisPos::Fixed(start, end) => {
                mark(&mut occupied, start, end, 0, 1, columns);
                placed.push(spec.placed(start, end, 0, 1));
            }
            AxisPos::Auto(_) => autos.push(spec),
        }
    }
    autos.sort_by_key(|spec| (spec.order, spec.index));
    let mut row = 0_usize;
    for spec in autos {
        // Spec: CSS Grid 1 §8.5. A subgrid child occupies one row of the
        // subgrid, so an automatic column takes the first free span. When the
        // current row is full the auto-placement cursor advances to the next
        // row; CSS Grid 2 §9.2 keeps the item inside the subgrid's span
        // instead of refusing the page.
        let (span, _) = axis_query(&spec.col);
        let span = span.clamp(1, columns);
        let col = loop {
            if let Some(col) = first_col(&occupied, row, 1, span, columns) {
                break col;
            }
            row = row.saturating_add(1);
        };
        mark(&mut occupied, col, col + span, row, row + 1, columns);
        *row_count = (*row_count).max(row + 1);
        placed.push(spec.placed(col, col + span, row, row + 1));
    }
    Ok(placed)
}

fn first_col(
    occupied: &[Vec<bool>],
    row: usize,
    row_span: usize,
    col_span: usize,
    columns: usize,
) -> Option<usize> {
    (0..=columns.saturating_sub(col_span))
        .find(|&col| fits(occupied, col, col + col_span, row, row + row_span))
}

fn slice_lines(lines: &[Vec<String>], start: usize, end: usize) -> Vec<Vec<String>> {
    if end >= start && lines.len() > end {
        lines[start..=end].to_vec()
    } else {
        vec![Vec::new(); end.saturating_sub(start).saturating_add(1)]
    }
}

fn axis_insets(frame: &SubgridFrame, start: usize, end: usize, count: usize) -> (f64, f64) {
    if !frame.lock || count == 0 {
        return (0.0, 0.0);
    }
    let lead = if start == 0 {
        frame.start
    } else {
        frame.gutter
    };
    let tail = if end == count {
        frame.end
    } else {
        frame.gutter
    };
    (lead, tail)
}

fn adopted_grid(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    tracks: &Tracks<'_>,
) -> Option<block::AdoptedGrid> {
    let element = item.source.element()?;
    let columns = establishes_subgrid(element.style, "grid-template-columns");
    let rows = establishes_subgrid(element.style, "grid-template-rows");
    if !columns && !rows {
        return None;
    }
    Some(block::AdoptedGrid {
        columns: columns.then(|| {
            adopted_slice(
                tracks.columns,
                &ctx.column_lines,
                item.col,
                item.col_end,
                ctx.col_gap,
            )
        }),
        rows: rows.then(|| {
            adopted_slice(
                tracks.rows,
                &ctx.row_lines,
                item.row,
                item.row_end,
                ctx.row_gap,
            )
        }),
    })
}

fn column_adopted(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    columns: &[f64],
    collapsed: &[bool],
) -> Option<block::AdoptedGrid> {
    let element = item.source.element()?;
    if !establishes_subgrid(element.style, "grid-template-columns") {
        return None;
    }
    let _ = collapsed;
    Some(block::AdoptedGrid {
        columns: Some(adopted_slice(
            columns,
            &ctx.column_lines,
            item.col,
            item.col_end,
            ctx.col_gap,
        )),
        rows: None,
    })
}

fn adopted_slice(
    sizes: &[f64],
    lines: &[Vec<String>],
    start: usize,
    end: usize,
    gap: f64,
) -> block::AdoptedAxis {
    let end = end.min(sizes.len());
    let start = start.min(end);
    block::AdoptedAxis {
        sizes: sizes[start..end].to_vec(),
        gap,
        lines: slice_lines(lines, start, end),
    }
}

fn subgrid_row_blocks(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    columns: &[f64],
    collapsed: &[bool],
) -> Result<Vec<BlockSpan>, LayoutError> {
    let count = item.row_end.saturating_sub(item.row);
    if count == 0 {
        return Ok(Vec::new());
    }
    let Some(element) = item.source.element() else {
        return Ok(Vec::new());
    };
    let used = crate::used::resolve_cached(
        element.style,
        &ctx.inherited,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    let inherited = ctx.inherited.child(&used);
    let local = if establishes_subgrid(element.style, "grid-template-columns") {
        None
    } else {
        Some(parse_tracks(&TrackParse {
            style: element.style,
            name: "grid-template-columns",
            basis: Some(span_size(
                columns,
                item.col,
                item.col_end,
                ctx.col_gap,
                collapsed,
            )),
            font: used.font_size,
            root: used.root_font_size,
            allow_repeat: true,
            gap: 0.0,
            limit: None,
        })?)
    };
    let column_count = local.as_ref().map_or_else(
        || item.col_end.saturating_sub(item.col),
        |parsed| parsed.tracks.len().max(1),
    );
    let parent_lines = slice_lines(&ctx.column_lines, item.col, item.col_end);
    let lines = if local.is_some() {
        local.map_or(parent_lines, |parsed| parsed.lines)
    } else {
        merged_axis_lines(element.style, "grid-template-columns", &parent_lines)?
    };
    let places = place_children(element, &inherited, column_count.max(1), &lines, true)?;
    let gutter = gutter_adjust(element.style, "row-gap", ctx.row_gap, &used)?;
    let mut blocks = Vec::new();
    for place in places {
        let row_lines = merged_axis_lines(
            element.style,
            "grid-template-rows",
            &slice_lines(&ctx.row_lines, item.row, item.row_end),
        )?;
        let (row, row_end) = subgrid_row_span(&place.source, &row_lines)?;
        let lead = if row == 0 {
            edge_extra(&used, true, true)
        } else {
            gutter
        };
        let tail = if row_end == count {
            edge_extra(&used, true, false)
        } else {
            gutter
        };
        let width = subgrid_child_width(item, &place, ctx, columns, collapsed, &used)?;
        let content = match &place.source {
            GridSource::Element(child) => block_outer(child, &inherited, ctx, width)?,
            GridSource::Text(text) => {
                layout_grid_text(text, ctx, &used, &inherited, Some(width), None)?
                    .fragment
                    .rect
                    .height
            }
        };
        let outer = content + lead + tail;
        blocks.push(BlockSpan {
            start: item.row + row,
            end: item.row + row_end,
            outer: outer.max(0.0),
            baseline: None,
        });
    }
    Ok(blocks)
}

/// Row span of one subgrid child. Text is an automatic single-row item.
fn subgrid_row_span(
    source: &GridSource<'_>,
    lines: &[Vec<String>],
) -> Result<(usize, usize), LayoutError> {
    let Some(element) = source.element() else {
        let count = lines.len().saturating_sub(1).max(1);
        return Ok((0, 1.min(count)));
    };
    subgrid_rows(element, lines)
}

fn subgrid_rows(
    element: &ElementNode<'_>,
    lines: &[Vec<String>],
) -> Result<(usize, usize), LayoutError> {
    let count = lines.len().saturating_sub(1);
    let (start, end) = bind_lines(
        axis_lines(element.style, "grid-row", "grid-row-start", "grid-row-end")?,
        lines,
    )?;
    let mut needed = count;
    match resolve_axis(start, end, count, false, true, &mut needed)? {
        AxisPos::Fixed(start, end) => Ok((start, end)),
        AxisPos::Auto(span) => Ok((0, span.min(count.max(1)))),
    }
}

fn subgrid_child_width(
    item: &Placed<'_>,
    place: &Placed<'_>,
    ctx: &GridCtx<'_>,
    columns: &[f64],
    collapsed: &[bool],
    subgrid: &UsedStyle,
) -> Result<f64, LayoutError> {
    let Some(element) = item.source.element() else {
        return Ok(0.0);
    };
    if !establishes_subgrid(element.style, "grid-template-columns") {
        let area = span_size(columns, item.col, item.col_end, ctx.col_gap, collapsed);
        return Ok(area.max(0.0));
    }
    let start = item.col + place.col;
    let end = item.col + place.col_end;
    let span = span_size(columns, start, end, ctx.col_gap, collapsed);
    let gutter = gutter_adjust(element.style, "column-gap", ctx.col_gap, subgrid)?;
    let count = item.col_end.saturating_sub(item.col);
    let lead = if place.col == 0 {
        edge_extra(subgrid, false, true)
    } else {
        gutter
    };
    let tail = if place.col_end == count {
        edge_extra(subgrid, false, false)
    } else {
        gutter
    };
    Ok((span - lead - tail).max(0.0))
}

fn block_outer(
    element: &ElementNode<'_>,
    inherited: &crate::used::Inherited,
    ctx: &GridCtx<'_>,
    width: f64,
) -> Result<f64, LayoutError> {
    let used =
        crate::used::resolve_cached(element.style, inherited, Some(ctx.env.ctx.cache.as_ref()))?;
    let extra = edge_sum(&used, true, width);
    let margins = item_margins(&used, width);
    let margin = margins.top.fixed + margins.bottom.fixed;
    let spec = resolve_specified(&used.height, used.font_size, used.root_font_size, None);
    if let Some(content) = content_width_spec(spec, used.box_sizing, extra) {
        return Ok((content.max(0.0) + extra + margin).max(0.0));
    }
    let laid = block::layout_in_context_adopted(
        element,
        ctx.env,
        inherited,
        &block::ItemLayout {
            role: Role::GridItem,
            width: Some(width),
            height: None,
            percentage_inline_basis: width,
            adopted: None,
        },
    )?;
    Ok((laid.fragment.rect.height + margin).max(0.0))
}

fn outer_inline(used: &UsedStyle, min: f64, max: f64) -> (f64, f64) {
    let margins = item_margins(used, 0.0);
    let frame = edge_sum(used, false, 0.0) + margins.left.fixed + margins.right.fixed;
    ((min + frame).max(0.0), (max + frame).max(0.0))
}

/// `grid-auto-flow` keywords.
///
/// Spec: CSS Grid 1 §7.7. `row` and `column` are mutually exclusive; `dense`
/// may appear before or after the axis keyword. The initial value is `row`.
#[derive(Clone, Copy)]
struct AutoFlow {
    column: bool,
    dense: bool,
}

fn auto_flow(style: &ComputedStyle) -> Result<AutoFlow, LayoutError> {
    const NAME: &str = "grid-auto-flow";
    let mut flow = AutoFlow {
        column: false,
        dense: false,
    };
    let mut seen_axis = false;
    let mut seen_dense = false;
    match style.get(NAME) {
        None => {}
        Some(PropertyValue::Keyword(keyword)) => {
            flow_keyword(&mut flow, &mut seen_axis, &mut seen_dense, keyword)?;
        }
        Some(PropertyValue::Tokens(tokens)) => {
            for token in tokens {
                match token {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        flow_keyword(&mut flow, &mut seen_axis, &mut seen_dense, ident)?;
                    }
                    other => return Err(bad(NAME, std::slice::from_ref(other))),
                }
            }
        }
        Some(other) => return Err(LayoutError::unsupported(NAME, &other.serialize())),
    }
    Ok(flow)
}

fn flow_keyword(
    flow: &mut AutoFlow,
    seen_axis: &mut bool,
    seen_dense: &mut bool,
    keyword: &str,
) -> Result<(), LayoutError> {
    const NAME: &str = "grid-auto-flow";
    match keyword {
        "row" if !*seen_axis => {
            *seen_axis = true;
            flow.column = false;
        }
        "column" if !*seen_axis => {
            *seen_axis = true;
            flow.column = true;
        }
        "dense" if !*seen_dense => {
            *seen_dense = true;
            flow.dense = true;
        }
        other => return Err(LayoutError::unsupported(NAME, other)),
    }
    Ok(())
}

/// Places items using `grid-auto-flow`.
///
/// Spec: CSS Grid 1 §8.5. Definite positions are honored first; the remaining
/// items are auto-placed in order-modified document order. `dense` restarts the
/// placement cursor for every item, while the default sparse packing keeps a
/// forward-only cursor.
fn place_items<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    let (specs, needed) = collect(element, ctx, columns, row_count)?;
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let columns = if !ctx.flow.column && needed > columns {
        if ctx.column_sub.lock {
            columns
        } else if ctx.auto_columns.is_empty() {
            return Err(LayoutError::unsupported("grid-auto-columns", "auto"));
        } else {
            needed
        }
    } else {
        columns
    };
    // Spec: CSS Grid 1 §7.7. In `column` flow the two axes trade roles: items
    // fill each column and implicit columns are added to the end.
    let flows_down = !ctx.flow.column;
    let mut slots = SlotGrid::new(columns);
    let mut placed = Vec::new();
    let mut autos = Vec::new();
    for spec in specs {
        let (major, minor) = flow_axes(&spec, flows_down);
        match (major, minor) {
            (AxisPos::Fixed(major, major_end), AxisPos::Fixed(minor, minor_end)) => {
                let (major, major_end, minor, minor_end) = (*major, *major_end, *minor, *minor_end);
                slots.mark(major, major_end - major, minor, minor_end - minor);
                placed.push(spec.placed_at(flows_down, major, major_end, minor, minor_end));
            }
            _ => autos.push(spec),
        }
    }
    autos.sort_by_key(|spec| (spec.order, spec.index));
    let minor_count = if flows_down {
        columns
    } else {
        (*row_count).max(1)
    };
    let mut cursor = Cursor { major: 0, minor: 0 };
    for spec in autos {
        let (major_pos, minor_pos) = flow_axes(&spec, flows_down);
        let (major_span, major_fixed) = axis_query(major_pos);
        let (minor_span, minor_fixed) = axis_query(minor_pos);
        if major_span == 0 || minor_span == 0 {
            return Err(LayoutError::unsupported("grid-line", "span"));
        }
        let (major, minor) = if ctx.flow.dense {
            let mut origin = Cursor { major: 0, minor: 0 };
            slots.next(
                &mut origin,
                major_span,
                major_fixed,
                minor_span,
                minor_fixed,
                minor_count,
            )
        } else {
            slots.next(
                &mut cursor,
                major_span,
                major_fixed,
                minor_span,
                minor_fixed,
                minor_count,
            )
        };
        slots.mark(major, major_span, minor, minor_span);
        if flows_down {
            *row_count = (*row_count).max(major + major_span);
        } else {
            *row_count = (*row_count).max(minor_count).max(minor + minor_span);
        }
        placed.push(spec.placed_at(
            flows_down,
            major,
            major + major_span,
            minor,
            minor + minor_span,
        ));
    }
    Ok(placed)
}

fn flow_axes<'s>(spec: &'s Spec<'_>, flows_down: bool) -> (&'s AxisPos, &'s AxisPos) {
    if flows_down {
        (&spec.row, &spec.col)
    } else {
        (&spec.col, &spec.row)
    }
}

struct Spec<'a> {
    index: usize,
    order: i32,
    source: GridSource<'a>,
    col: AxisPos,
    row: AxisPos,
}

impl<'a> Spec<'a> {
    fn placed(self, col: usize, col_end: usize, row: usize, row_end: usize) -> Placed<'a> {
        Placed {
            index: self.index,
            source: self.source,
            col,
            row,
            col_end,
            row_end,
        }
    }

    /// Converts flow-axis coordinates back to grid coordinates.
    fn placed_at(
        self,
        flows_down: bool,
        major: usize,
        major_end: usize,
        minor: usize,
        minor_end: usize,
    ) -> Placed<'a> {
        if flows_down {
            self.placed(minor, minor_end, major, major_end)
        } else {
            self.placed(major, major_end, minor, minor_end)
        }
    }
}

/// Auto-placement cursor on the flow axis (`major`) and the other axis.
struct Cursor {
    major: usize,
    minor: usize,
}

/// Occupied cells in flow-axis coordinates.
struct SlotGrid {
    rows: Vec<Vec<bool>>,
    width: usize,
}

impl SlotGrid {
    fn new(width: usize) -> Self {
        Self {
            rows: Vec::new(),
            width,
        }
    }

    fn fits(&self, major: usize, major_span: usize, minor: usize, minor_span: usize) -> bool {
        !self
            .rows
            .iter()
            .skip(major)
            .take(major_span)
            .any(|cells| cells.iter().skip(minor).take(minor_span).any(|cell| *cell))
    }

    fn mark(&mut self, major: usize, major_span: usize, minor: usize, minor_span: usize) {
        let end = minor.saturating_add(minor_span);
        if end > self.width {
            self.width = end;
            for cells in &mut self.rows {
                cells.resize(end, false);
            }
        }
        while self.rows.len() < major.saturating_add(major_span) {
            self.rows.push(vec![false; self.width]);
        }
        for cells in self.rows.iter_mut().skip(major).take(major_span) {
            if minor < cells.len() {
                let stop = end.min(cells.len());
                cells[minor..stop].fill(true);
            }
        }
    }

    /// Places one item at the earliest slot at or after the cursor.
    ///
    /// Spec: CSS Grid 1 §8.5 step 4. A definite major position sets the cursor's
    /// major coordinate; a definite minor position sets its minor coordinate and
    /// only moves the major coordinate forward when the minor coordinate moves
    /// backwards.
    fn next(
        &self,
        cursor: &mut Cursor,
        major_span: usize,
        major_fixed: Option<usize>,
        minor_span: usize,
        minor_fixed: Option<usize>,
        minor_count: usize,
    ) -> (usize, usize) {
        match (major_fixed, minor_fixed) {
            (Some(major), None) => {
                if major < cursor.major {
                    cursor.minor += 1;
                }
                cursor.major = major;
                let mut minor = cursor.minor;
                while !self.fits(major, major_span, minor, minor_span) {
                    minor += 1;
                }
                cursor.minor = minor;
                (major, minor)
            }
            (None, Some(minor)) => {
                if minor < cursor.minor {
                    cursor.major += 1;
                }
                cursor.minor = minor;
                let mut major = cursor.major;
                while !self.fits(major, major_span, minor, minor_span) {
                    major += 1;
                }
                cursor.major = major;
                (major, minor)
            }
            (None, None) => {
                let limit = minor_count.max(minor_span);
                let mut major = cursor.major;
                let mut minor = cursor.minor;
                loop {
                    if minor + minor_span > limit {
                        major += 1;
                        minor = 0;
                        continue;
                    }
                    if self.fits(major, major_span, minor, minor_span) {
                        break;
                    }
                    minor += 1;
                }
                cursor.major = major;
                cursor.minor = minor;
                (major, minor)
            }
            (Some(major), Some(minor)) => (major, minor),
        }
    }
}

fn collect<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<(Vec<Spec<'a>>, usize), LayoutError> {
    let mut specs = Vec::new();
    let mut needed = columns;
    for child in crate::anonymous::flow_children(&element.children) {
        match child {
            crate::anonymous::Child::Text(run) => {
                // Anonymous items are auto-placed. A span of 1 can force the
                // first implicit column when the explicit grid is empty.
                needed = if ctx.column_sub.lock {
                    needed.max(1.min(columns))
                } else {
                    needed.max(1)
                };
                specs.push(Spec {
                    index: run.index,
                    order: 0,
                    source: GridSource::Text(run.source),
                    col: AxisPos::Auto(1),
                    row: AxisPos::Auto(1),
                });
            }
            crate::anonymous::Child::Element {
                index,
                element: child,
            } => {
                let used = crate::used::resolve_cached(
                    child.style,
                    &ctx.inherited,
                    Some(ctx.env.ctx.cache.as_ref()),
                )?;
                if used.display == crate::used::Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                // Spec: CSS Grid 1 §6 — `float` has no effect on a grid item.
                let (col_start, col_end) = bind_lines(
                    axis_lines(
                        child.style,
                        "grid-column",
                        "grid-column-start",
                        "grid-column-end",
                    )?,
                    &ctx.column_lines,
                )?;
                let (row_start, row_end) = bind_lines(
                    axis_lines(child.style, "grid-row", "grid-row-start", "grid-row-end")?,
                    &ctx.row_lines,
                )?;
                let col = resolve_axis(
                    col_start,
                    col_end,
                    columns,
                    !ctx.column_sub.lock,
                    ctx.column_sub.lock,
                    &mut needed,
                )?;
                if let AxisPos::Auto(span) = col {
                    needed = if ctx.column_sub.lock {
                        needed.max(span.min(columns))
                    } else {
                        needed.max(span)
                    };
                }
                specs.push(Spec {
                    index,
                    order: used::integer_of(child.style, "order", 0)?,
                    source: GridSource::Element(child),
                    col,
                    row: resolve_axis(
                        row_start,
                        row_end,
                        ctx.rows.len(),
                        !ctx.row_sub.lock,
                        ctx.row_sub.lock,
                        row_count,
                    )?,
                });
            }
        }
    }
    Ok((specs, needed))
}

fn axis_query(pos: &AxisPos) -> (usize, Option<usize>) {
    match pos {
        AxisPos::Auto(span) => (*span, None),
        AxisPos::Fixed(start, end) => (end.saturating_sub(*start), Some(*start)),
    }
}

fn fits(occupied: &[Vec<bool>], col: usize, col_end: usize, row: usize, row_end: usize) -> bool {
    for cells in occupied.iter().skip(row).take(row_end.saturating_sub(row)) {
        if cells
            .iter()
            .skip(col)
            .take(col_end.saturating_sub(col))
            .any(|cell| *cell)
        {
            return false;
        }
    }
    true
}

fn mark(
    occupied: &mut Vec<Vec<bool>>,
    col: usize,
    col_end: usize,
    row: usize,
    row_end: usize,
    columns: usize,
) {
    while occupied.len() < row_end {
        occupied.push(vec![false; columns]);
    }
    for cells in occupied
        .iter_mut()
        .skip(row)
        .take(row_end.saturating_sub(row))
    {
        for cell in cells.iter_mut().skip(col).take(col_end.saturating_sub(col)) {
            *cell = true;
        }
    }
}

struct Measured {
    blocks: Vec<BlockSpan>,
}

struct BlockSpan {
    start: usize,
    end: usize,
    outer: f64,
    /// Baseline participation of a single-row item (CSS Box Alignment 3 §9.2).
    baseline: Option<RowBaseline>,
}

/// One grid item's baseline preference and offset from its block-start margin edge.
#[derive(Clone, Copy)]
struct RowBaseline {
    /// The item participates in last-baseline alignment instead of first.
    last: bool,
    /// Distance from the block-start margin edge to the chosen baseline.
    offset: f64,
}

fn measure(
    items: &[Placed<'_>],
    ctx: &GridCtx<'_>,
    columns: &[f64],
    col_collapsed: &[bool],
) -> Result<Measured, LayoutError> {
    // Content distribution changes the gap between tracks, so a spanning
    // item's area grows with it (CSS Box Alignment 3 §5.2).
    let inline_place = axis_placement(
        ctx.tracks.inline,
        columns,
        ctx.col_gap,
        col_collapsed,
        Some(ctx.content_width),
        ctx.column_sub.lock,
    );
    let col_gap = ctx.col_gap + inline_place.gap;
    let mut blocks = Vec::with_capacity(items.len());
    for item in items {
        if subgrid_axis(&item.source, "grid-template-rows") {
            blocks.extend(subgrid_row_blocks(item, ctx, columns, col_collapsed)?);
            continue;
        }
        let area = span_size(columns, item.col, item.col_end, col_gap, col_collapsed);
        let (laid, margins, align_h) = match &item.source {
            GridSource::Element(element) => {
                let used = crate::used::resolve_cached(
                    element.style,
                    &ctx.inherited,
                    Some(ctx.env.ctx.cache.as_ref()),
                )?;
                let margins = item_margins(&used, area);
                let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
                let align = self_alignment(element.style, "justify-self", ctx.items.inline, rtl)?;
                let width = force_width(element, &used, area, align, ctx, &margins)?;
                let adopted = column_adopted(item, ctx, columns, col_collapsed);
                let laid = layout_item(element, ctx, width, None, area, adopted)?;
                let align_h = self_alignment(element.style, "align-self", ctx.items.block, false)?;
                (laid, margins, align_h)
            }
            GridSource::Text(text) => {
                let margins = zero_margins();
                let width = text_inline_size(text, area, ctx.items.inline, ctx)?;
                let laid = layout_grid_text(text, ctx, ctx.env.style, &ctx.inherited, width, None)?;
                (laid, margins, ctx.items.block)
            }
        };
        // Spec: CSS Grid 1 §10.2. Auto margins are zero while track sizes
        // are calculated; definite margins still contribute.
        let outer = laid.fragment.rect.height + margins.top.fixed + margins.bottom.fixed;
        let baseline = row_baseline(item, align_h, &laid.fragment, &margins);
        blocks.push(BlockSpan {
            start: item.row,
            end: item.row_end,
            outer,
            baseline,
        });
    }
    apply_row_baselines(&mut blocks);
    Ok(Measured { blocks })
}

/// Resolves one grid item's block-axis baseline metric.
///
/// Spec: CSS Box Alignment 3 §9.1 and §9.2. A block container with no line box
/// synthesizes its baseline from the line-under border edge; only items that
/// occupy a single row join that row's baseline-sharing group.
fn row_baseline(
    item: &Placed<'_>,
    align: ItemAlign,
    fragment: &Fragment,
    margins: &GridMargins,
) -> Option<RowBaseline> {
    if !align.is_baseline() || item.row_end != item.row + 1 {
        return None;
    }
    // A subgrid's own size comes from its adopted tracks; it has no single
    // border-box baseline to contribute here.
    if subgrid_axis(&item.source, "grid-template-rows") {
        return None;
    }
    let top = fragment.rect.y;
    let (first, last) = flex::first_last_baseline(fragment).map_or(
        (fragment.rect.height, fragment.rect.height),
        |(first, last)| (first - top, last - top),
    );
    let last_align = align == ItemAlign::LastBaseline;
    let inside = if last_align { last } else { first };
    Some(RowBaseline {
        last: last_align,
        offset: margins.top.fixed + inside,
    })
}

/// Grows baseline-aligned items to their row's baseline-group extent.
///
/// Spec: CSS Box Alignment 3 §9.3 and CSS Grid 1 §11.5. Baseline alignment can
/// make a row taller than the items' own outer sizes ("baseline shim"), so the
/// group's extent replaces each member's extent while its rows are sized.
fn apply_row_baselines(blocks: &mut [BlockSpan]) {
    let rows = blocks.iter().map(|span| span.end).max().unwrap_or(0);
    let mut first = vec![None::<BaselineGroup>; rows];
    let mut last = vec![None::<BaselineGroup>; rows];
    for span in blocks.iter() {
        let Some(baseline) = span.baseline else {
            continue;
        };
        let slot = if baseline.last { &mut last } else { &mut first };
        if let Some(row) = slot.get_mut(span.start) {
            let group = row.get_or_insert(BaselineGroup::default());
            group.add(baseline.offset, span.outer - baseline.offset);
        }
    }
    for span in blocks.iter_mut() {
        let Some(baseline) = span.baseline else {
            continue;
        };
        let group = if baseline.last {
            last.get(span.start).copied().flatten()
        } else {
            first.get(span.start).copied().flatten()
        };
        if let Some(group) = group {
            span.outer = span.outer.max(group.span());
        }
    }
}

/// A laid-out grid item that still needs its area offset.
struct PendingItem {
    index: usize,
    row: usize,
    laid: crate::block::LaidBox,
    area_x: f64,
    area_y: f64,
    area_w: f64,
    area_h: f64,
    align_w: ItemAlign,
    align_h: ItemAlign,
    margins: GridMargins,
    baseline: Option<RowBaseline>,
}

#[allow(clippy::too_many_arguments)]
fn put_items(
    ctx: &GridCtx<'_>,
    items: &[Placed<'_>],
    tracks: &Tracks<'_>,
    origin_y: f64,
    state: &mut FlowState,
    fragments: &mut Vec<Fragment>,
    containers: &mut Vec<LaidQueryContainer>,
) -> Result<(), LayoutError> {
    let inline_place = axis_placement(
        ctx.tracks.inline,
        tracks.columns,
        ctx.col_gap,
        tracks.col_collapsed,
        Some(ctx.content_width),
        ctx.column_sub.lock,
    );
    let block_place = axis_placement(
        ctx.tracks.block,
        tracks.rows,
        ctx.row_gap,
        tracks.row_collapsed,
        ctx.content_height,
        ctx.row_sub.lock,
    );
    let origin_x = if ctx.column_sub.lock {
        0.0
    } else {
        ctx.env.style.border.left + ctx.env.metrics.padding.left + inline_place.offset
    };
    let origin_y = if ctx.row_sub.lock {
        0.0
    } else {
        origin_y + block_place.offset
    };
    let mut pending = Vec::with_capacity(items.len());
    for item in items {
        pending.push(prepare_item(
            item,
            ctx,
            tracks,
            origin_x,
            origin_y,
            inline_place,
            block_place,
        )?);
    }
    // Spec: CSS Grid 1 §10.4 and CSS Box Alignment 3 §9.3. Items that share a
    // row and a baseline preference form a group; a first-baseline group sits
    // at the row's block-start edge and a last-baseline group at its block-end.
    let first = row_baseline_groups(&pending, false);
    let last = row_baseline_groups(&pending, true);
    let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
    for item in pending {
        let physical_align_w = if rtl {
            flip_item_align(item.align_w)
        } else {
            item.align_w
        };
        let x = item.area_x
            + axis_border_offset(
                item.area_w,
                item.laid.fragment.rect.width,
                item.margins.left,
                item.margins.right,
                physical_align_w,
            );
        let y = item.area_y + block_offset(&item, &first, &last);
        let mut laid = item.laid;
        // The item's inline boxes and out-of-flow records are relative to its
        // own border box, so they join the container's flow state under the
        // item's path index before the box is shifted into place.
        state.adopt_laid_flow_records(&[item.index], &mut laid, x, y);
        shift_fragment(&mut laid.fragment, x, y);
        for container in &mut laid.containers {
            container.path.insert(0, item.index);
        }
        containers.append(&mut laid.containers);
        fragments.push(laid.fragment);
    }
    Ok(())
}

/// Lays out one grid item and records where its grid area starts.
///
/// Spec: CSS Grid 1 §6.2 and §6.4. The grid area is the item's containing
/// block, so its percentage margins and padding resolve against the area's
/// inline size.
fn prepare_item(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    tracks: &Tracks<'_>,
    origin_x: f64,
    origin_y: f64,
    inline_place: AxisPlacement,
    block_place: AxisPlacement,
) -> Result<PendingItem, LayoutError> {
    let col_gap = ctx.col_gap + inline_place.gap;
    let row_gap = ctx.row_gap + block_place.gap;
    let span_w = span_size(
        tracks.columns,
        item.col,
        item.col_end,
        col_gap,
        tracks.col_collapsed,
    );
    let (lead_x, tail_x) = axis_insets(
        &ctx.column_sub,
        item.col,
        item.col_end,
        tracks.columns.len(),
    );
    let area_w = (span_w - lead_x - tail_x).max(0.0);
    let span_h = span_size(
        tracks.rows,
        item.row,
        item.row_end,
        row_gap,
        tracks.row_collapsed,
    );
    let (lead_y, tail_y) = axis_insets(&ctx.row_sub, item.row, item.row_end, tracks.rows.len());
    let area_h = (span_h - lead_y - tail_y).max(0.0);
    let (laid, margins, align_w, align_h) = match &item.source {
        GridSource::Element(element) => {
            let used = crate::used::resolve_cached(
                element.style,
                &ctx.inherited,
                Some(ctx.env.ctx.cache.as_ref()),
            )?;
            let margins = item_margins(&used, area_w);
            let rtl = ctx.env.style.direction == ae_text::BaseDirection::Rtl;
            let align_w = self_alignment(element.style, "justify-self", ctx.items.inline, rtl)?;
            let align_h = self_alignment(element.style, "align-self", ctx.items.block, false)?;
            let width = force_width(element, &used, area_w, align_w, ctx, &margins)?;
            let height = force_height(element, &used, area_h, align_h, &margins, area_w);
            let adopted = adopted_grid(item, ctx, tracks);
            let laid = layout_item(element, ctx, width, height, area_w, adopted)?;
            (laid, margins, align_w, align_h)
        }
        GridSource::Text(text) => {
            // Spec: CSS Grid 1 §6. An anonymous item has no own box properties,
            // so it uses the container's justify-items and align-items.
            let margins = zero_margins();
            let align_w = ctx.items.inline;
            let align_h = ctx.items.block;
            let width = text_inline_size(text, area_w, align_w, ctx)?;
            let height = if align_h == ItemAlign::Stretch {
                Some(area_h.max(0.0))
            } else {
                None
            };
            let laid = layout_grid_text(text, ctx, ctx.env.style, &ctx.inherited, width, height)?;
            (laid, margins, align_w, align_h)
        }
    };
    let track_start =
        track_offset(tracks.columns, item.col, col_gap, tracks.col_collapsed) + lead_x;
    // Spec: CSS Grid 1 §4 & §11 — in `direction: rtl`, column track 1 begins at
    // the inline-start (right) edge of the grid container and advances right-to-left.
    let area_x = if ctx.env.style.direction == ae_text::BaseDirection::Rtl {
        if ctx.column_sub.lock {
            let total = span_size(
                tracks.columns,
                0,
                tracks.columns.len(),
                col_gap,
                tracks.col_collapsed,
            );
            total - (track_start + area_w)
        } else {
            let content_left = ctx.env.style.border.left + ctx.env.metrics.padding.left;
            content_left + ctx.content_width - (inline_place.offset + track_start + area_w)
        }
    } else {
        origin_x + track_start
    };
    let area_y =
        origin_y + track_offset(tracks.rows, item.row, row_gap, tracks.row_collapsed) + lead_y;
    let baseline = row_baseline(item, align_h, &laid.fragment, &margins);
    Ok(PendingItem {
        index: item.index,
        row: item.row,
        laid,
        area_x,
        area_y,
        area_w,
        area_h,
        align_w,
        align_h,
        margins,
        baseline,
    })
}

/// Block-axis offset of an item's border box inside its grid area.
///
/// Spec: CSS Box Alignment 3 §9.3. A baseline-aligned item is shifted so its
/// chosen baseline sits on its row's baseline; otherwise the item self-aligns.
fn block_offset(
    item: &PendingItem,
    first: &[Option<BaselineGroup>],
    last: &[Option<BaselineGroup>],
) -> f64 {
    let height = item.laid.fragment.rect.height;
    let Some(baseline) = item.baseline else {
        return axis_border_offset(
            item.area_h,
            height,
            item.margins.top,
            item.margins.bottom,
            item.align_h,
        );
    };
    let groups = if baseline.last { last } else { first };
    let Some(group) = groups.get(item.row).copied().flatten() else {
        return axis_border_offset(
            item.area_h,
            height,
            item.margins.top,
            item.margins.bottom,
            item.align_h,
        );
    };
    let edge = if baseline.last {
        item.area_h - group.end
    } else {
        group.start
    };
    edge - baseline.offset + item.margins.top.fixed
}

/// Extents of each row's baseline-sharing group for one preference.
///
/// Spec: CSS Box Alignment 3 §9.3. The group's extent is the largest baseline
/// offset plus the largest descent below the baseline among its members.
fn row_baseline_groups(pending: &[PendingItem], last: bool) -> Vec<Option<BaselineGroup>> {
    let rows = pending.iter().map(|item| item.row + 1).max().unwrap_or(0);
    let mut groups = vec![None::<BaselineGroup>; rows];
    for item in pending {
        let Some(baseline) = item.baseline else {
            continue;
        };
        if baseline.last != last {
            continue;
        }
        if let Some(slot) = groups.get_mut(item.row) {
            let outer =
                item.laid.fragment.rect.height + item.margins.top.fixed + item.margins.bottom.fixed;
            slot.get_or_insert(BaselineGroup::default())
                .add(baseline.offset, outer - baseline.offset);
        }
    }
    groups
}

/// Lays out an item with the grid area as its percentage inline-size basis.
///
/// Spec: CSS Grid 1 §6.2 and §6.4. The grid area is the item's containing
/// block, so its margin and padding percentages use the area's inline size.
fn layout_item(
    element: &ElementNode<'_>,
    ctx: &GridCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
    area_width: f64,
    adopted: Option<block::AdoptedGrid>,
) -> Result<crate::block::LaidBox, LayoutError> {
    block::layout_in_context_adopted(
        element,
        ctx.env,
        &ctx.inherited,
        &block::ItemLayout {
            role: Role::GridItem,
            width,
            height,
            percentage_inline_basis: area_width,
            adopted,
        },
    )
}

/// Lays out one anonymous grid item's text.
///
/// Spec: CSS Grid 1 §6. The item is an anonymous block box with the
/// container's inherited font and `white-space`, and zero margin, border,
/// and padding.
fn layout_grid_text(
    text: &str,
    ctx: &GridCtx<'_>,
    used: &UsedStyle,
    inherited: &crate::used::Inherited,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    let fragment = crate::anonymous::layout_text(&crate::anonymous::TextLayout {
        text,
        used,
        inherited,
        fonts: ctx.env.ctx.fonts,
        constraint: ctx.env.ctx.constraint,
        width,
        height,
        node: ctx.node,
        box_pseudo: ctx.box_pseudo,
        cache: Some(Rc::clone(&ctx.env.ctx.cache)),
    })?;
    Ok(block::fragment_box(fragment))
}

fn zero_margins() -> GridMargins {
    let edge = UsedMargin {
        fixed: 0.0,
        auto: false,
    };
    GridMargins {
        top: edge,
        right: edge,
        bottom: edge,
        left: edge,
    }
}

/// Inline size of an anonymous text item inside a grid area.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.1. `stretch` fills the
/// area. Any other alignment uses the fit-content size, since the item has
/// no definite width of its own.
fn text_inline_size(
    text: &str,
    area: f64,
    align: ItemAlign,
    ctx: &GridCtx<'_>,
) -> Result<Option<f64>, LayoutError> {
    if align == ItemAlign::Stretch {
        return Ok(Some(area.max(0.0)));
    }
    let (min, max) = crate::inline::measure_text_cached(
        text,
        ctx.env.style,
        ctx.env.ctx.fonts,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    let available = area.max(0.0);
    let fit = min.max(available).min(max.max(min));
    Ok(Some(fit.max(0.0)))
}

/// Clamps a grid item's used content size against its `min-*`/`max-*` bounds.
///
/// Spec: CSS Grid 1 §6.2 & CSS Box Sizing 3 §4.1.
fn clamp_content_range(
    content: f64,
    min_spec: &used::Specified,
    max_spec: &used::Specified,
    used: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
) -> f64 {
    let min = content_width_spec(
        resolve_specified(min_spec, used.font_size, used.root_font_size, basis),
        used.box_sizing,
        extra,
    )
    .unwrap_or(0.0);
    let clamped = match content_width_spec(
        resolve_specified(max_spec, used.font_size, used.root_font_size, basis),
        used.box_sizing,
        extra,
    ) {
        Some(max) => content.min(max),
        None => content,
    };
    clamped.max(min).max(0.0)
}

/// Resolves the automatic inline size of a grid item.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.1. `stretch` fills the
/// grid area only when neither inline margin is `auto`; otherwise an automatic
/// size uses fit-content sizing. Definite sizes are clamped by `min-width` and
/// `max-width`.
fn force_width(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    area: f64,
    align: ItemAlign,
    ctx: &GridCtx<'_>,
    margins: &GridMargins,
) -> Result<Option<f64>, LayoutError> {
    // Spec: CSS Grid 2 §9. A subgrid is stretched; its width is ignored.
    if establishes_subgrid(element.style, "grid-template-columns") {
        return Ok(Some(fill_content(area, used, area, false, margins)));
    }
    let extra = edge_sum(used, false, area);
    let raw = if let Some(content) = block::definite_content_width(used, Some(area)) {
        content.max(0.0)
    } else if align == ItemAlign::Stretch && !margins.left.auto && !margins.right.auto {
        fill_content(area, used, area, false, margins)
    } else {
        let (min, max) = crate::flex::inline_intrinsic_cached(
            element,
            ctx.env.ctx.fonts,
            &ctx.inherited,
            Some(ctx.env.ctx.cache.as_ref()),
        )?;
        let available = (area - margins.left.fixed - margins.right.fixed - extra).max(0.0);
        min.max(available).min(max.max(min)).max(0.0)
    };
    Ok(Some(clamp_content_range(
        raw,
        &used.min_width,
        &used.max_width,
        used,
        Some(area),
        extra,
    )))
}

/// Resolves the automatic block size of a grid item.
///
/// Spec: CSS Grid 1 §6.2 and CSS Box Alignment 3 §6.2. As in the inline axis,
/// an auto margin disables stretch sizing in this axis.
fn force_height(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    area: f64,
    align: ItemAlign,
    margins: &GridMargins,
    inline_basis: f64,
) -> Option<f64> {
    if establishes_subgrid(element.style, "grid-template-rows") {
        return Some(fill_content(area, used, inline_basis, true, margins));
    }
    let spec = resolve_specified(
        &used.height,
        used.font_size,
        used.root_font_size,
        Some(area),
    );
    let extra = edge_sum(used, true, inline_basis);
    let raw = if let Some(content) = content_width_spec(spec, used.box_sizing, extra) {
        content.max(0.0)
    } else if align == ItemAlign::Stretch && !margins.top.auto && !margins.bottom.auto {
        fill_content(area, used, inline_basis, true, margins)
    } else {
        return None;
    };
    Some(clamp_content_range(
        raw,
        &used.min_height,
        &used.max_height,
        used,
        Some(area),
        extra,
    ))
}

fn fill_content(
    area: f64,
    used: &UsedStyle,
    basis: f64,
    vertical: bool,
    margins: &GridMargins,
) -> f64 {
    let margin = if vertical {
        margins.top.fixed + margins.bottom.fixed
    } else {
        margins.left.fixed + margins.right.fixed
    };
    (area - margin - edge_sum(used, vertical, basis)).max(0.0)
}

/// Offset and extra between-track gap produced by content distribution.
#[derive(Clone, Copy)]
struct AxisPlacement {
    offset: f64,
    gap: f64,
}

impl AxisPlacement {
    const NONE: Self = Self {
        offset: 0.0,
        gap: 0.0,
    };
}

/// Places a track band of `tracks` inside `content` according to `align`.
///
/// Spec: CSS Box Alignment 3 §5.2 and §5.3. `stretch` is handled while track
/// sizes are resolved; every other value leaves the tracks at their natural
/// size and distributes the remaining space here. A locked subgrid axis is
/// placed by its parent grid, so it never adds its own offset.
fn axis_placement(
    align: ContentAlign,
    tracks: &[f64],
    gap: f64,
    collapsed: &[bool],
    content: Option<f64>,
    locked: bool,
) -> AxisPlacement {
    if locked {
        return AxisPlacement::NONE;
    }
    let Some(content) = content else {
        return AxisPlacement::NONE;
    };
    let free = (content - span_size(tracks, 0, tracks.len(), gap, collapsed)).max(0.0);
    if free <= flow::EPS {
        return AxisPlacement::NONE;
    }
    let count = tracks
        .iter()
        .enumerate()
        .filter(|(index, _)| collapsed.get(*index) != Some(&true))
        .count();
    let (offset, extra) = match align {
        ContentAlign::End => (free, 0.0),
        ContentAlign::SpaceBetween if count > 1 => (0.0, free / unit_px(count - 1)),
        ContentAlign::SpaceAround if count > 0 => {
            let step = free / unit_px(count);
            (step / 2.0, step)
        }
        ContentAlign::SpaceEvenly if count > 0 => {
            let step = free / unit_px(count + 1);
            (step, step)
        }
        // `center` always centers the band; `space-around` and `space-evenly`
        // behave as `center` when there is only one track (CSS Box Alignment 3
        // §5.2).
        ContentAlign::Center | ContentAlign::SpaceAround | ContentAlign::SpaceEvenly => {
            (free / 2.0, 0.0)
        }
        // `stretch` and `start` keep the band at the start edge; `space-between`
        // with a single track behaves as `start`.
        ContentAlign::Stretch | ContentAlign::Start | ContentAlign::SpaceBetween => (0.0, 0.0),
    };
    AxisPlacement { offset, gap: extra }
}

fn span_size(tracks: &[f64], start: usize, end: usize, gap: f64, collapsed: &[bool]) -> f64 {
    if end <= start {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut seen = false;
    for (index, size) in tracks.iter().enumerate().take(end).skip(start) {
        if collapsed.get(index) == Some(&true) {
            continue;
        }
        if seen {
            sum += gap;
        }
        sum += size;
        seen = true;
    }
    sum
}

fn track_offset(tracks: &[f64], index: usize, gap: f64, collapsed: &[bool]) -> f64 {
    let before = span_size(tracks, 0, index, gap, collapsed);
    let lead = index < tracks.len()
        && collapsed.get(index) != Some(&true)
        && (0..index).any(|slot| collapsed.get(slot) != Some(&true) && slot < tracks.len());
    if lead { before + gap } else { before }
}

fn fit_mask(
    range: Option<std::ops::Range<usize>>,
    len: usize,
    placed: &[Placed<'_>],
    columns: bool,
) -> Vec<bool> {
    let mut mask = vec![false; len];
    let Some(range) = range else {
        return mask;
    };
    for index in range {
        if index >= len {
            break;
        }
        let occupied = placed.iter().any(|item| {
            if columns {
                item.col <= index && index < item.col_end
            } else {
                item.row <= index && index < item.row_end
            }
        });
        mask[index] = !occupied;
    }
    mask
}

fn zero_collapsed(sizes: &mut [f64], collapsed: &[bool]) {
    for (size, empty) in sizes.iter_mut().zip(collapsed) {
        if *empty {
            *size = 0.0;
        }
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

#[derive(Clone)]
enum RawLine {
    Auto,
    Index(i32),
    Span(usize),
    /// A `<custom-ident>` line reference. `nth` is `None` for the bare form,
    /// which may match a named grid area before a line.
    Name {
        nth: Option<i32>,
        name: String,
    },
    SpanName {
        nth: i32,
        name: String,
    },
}

#[derive(Clone, Copy)]
enum GridLine {
    Auto,
    Index(i32),
    Span(usize),
}

#[derive(Clone, Copy)]
enum AxisPos {
    Fixed(usize, usize),
    Auto(usize),
}

fn axis_lines(
    style: &ComputedStyle,
    shorthand: &str,
    start: &str,
    end: &str,
) -> Result<(RawLine, RawLine), LayoutError> {
    // Spec: CSS Grid 1 §8.4. The `grid-area` shorthand sets row-start,
    // column-start, row-end, and column-end in that order; omitted values
    // duplicate a bare `<custom-ident>` or default to `auto`.
    if let Some(value) = style.get("grid-area") {
        let parts = area_parts(value)?;
        let row_start = parts.first().cloned().unwrap_or(RawLine::Auto);
        let column_start = parts
            .get(1)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&row_start));
        let row_end = parts
            .get(2)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&row_start));
        let column_end = parts
            .get(3)
            .cloned()
            .unwrap_or_else(|| omitted_grid_line(&column_start));
        let (from, to) = if shorthand == "grid-column" {
            (column_start, column_end)
        } else {
            (row_start, row_end)
        };
        return Ok((from, to));
    }
    if let Some(value) = style.get(shorthand) {
        return parse_axis_value(value, shorthand);
    }
    Ok((
        parse_single(style.get(start), start)?,
        parse_single(style.get(end), end)?,
    ))
}

/// Splits a `grid-area` value into one to four line contributions.
fn area_parts(value: &PropertyValue) -> Result<Vec<RawLine>, LayoutError> {
    const NAME: &str = "grid-area";
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok(vec![RawLine::Auto]),
        PropertyValue::Keyword(keyword) => Ok(vec![RawLine::Name {
            nth: None,
            name: keyword.clone(),
        }]),
        PropertyValue::Number(number) => Ok(vec![RawLine::Index(finite_i32(*number, NAME)?)]),
        PropertyValue::Tokens(tokens) => {
            let mut parts = Vec::new();
            let mut index = 0;
            loop {
                let (line, next) = read_line(tokens, index, NAME)?;
                parts.push(line);
                index = skip_ws(tokens, next);
                if index == tokens.len() {
                    break;
                }
                if !matches!(
                    tokens.get(index),
                    Some(ComponentValue::PreservedToken(Token::Delim('/')))
                ) || parts.len() == 4
                {
                    return Err(bad(NAME, tokens));
                }
                index += 1;
            }
            Ok(parts)
        }
        other => Err(LayoutError::unsupported(NAME, &other.serialize())),
    }
}

fn parse_single(value: Option<&PropertyValue>, name: &str) -> Result<RawLine, LayoutError> {
    let Some(value) = value else {
        return Ok(RawLine::Auto);
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok(RawLine::Auto),
        PropertyValue::Keyword(keyword) => Ok(RawLine::Name {
            nth: None,
            name: keyword.clone(),
        }),
        PropertyValue::Number(number) => Ok(RawLine::Index(finite_i32(*number, name)?)),
        PropertyValue::Tokens(tokens) => {
            let (line, next) = read_line(tokens, 0, name)?;
            if skip_ws(tokens, next) != tokens.len() {
                return Err(bad(name, tokens));
            }
            Ok(line)
        }
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

/// Spec: CSS Grid 1 §8.4 — when an end (or `grid-area` secondary) `<grid-line>`
/// is omitted, it copies a bare `<custom-ident>` from its paired start line;
/// otherwise it defaults to `auto`.
fn omitted_grid_line(source: &RawLine) -> RawLine {
    match source {
        RawLine::Name { nth: None, name } => RawLine::Name {
            nth: None,
            name: name.clone(),
        },
        _ => RawLine::Auto,
    }
}

fn parse_axis_value(value: &PropertyValue, name: &str) -> Result<(RawLine, RawLine), LayoutError> {
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok((RawLine::Auto, RawLine::Auto)),
        PropertyValue::Keyword(keyword) => {
            let start = RawLine::Name {
                nth: None,
                name: keyword.clone(),
            };
            let end = omitted_grid_line(&start);
            Ok((start, end))
        }
        PropertyValue::Number(number) => {
            Ok((RawLine::Index(finite_i32(*number, name)?), RawLine::Auto))
        }
        PropertyValue::Tokens(tokens) => parse_axis_tokens(tokens, name),
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn parse_axis_tokens(
    tokens: &[ComponentValue],
    name: &str,
) -> Result<(RawLine, RawLine), LayoutError> {
    let (first, mut index) = read_line(tokens, 0, name)?;
    index = skip_ws(tokens, index);
    if index == tokens.len() {
        let second = omitted_grid_line(&first);
        return Ok((first, second));
    }
    if !matches!(
        tokens.get(index),
        Some(ComponentValue::PreservedToken(Token::Delim('/')))
    ) {
        return Err(bad(name, tokens));
    }
    let (second, index) = read_line(tokens, index + 1, name)?;
    if skip_ws(tokens, index) != tokens.len() {
        return Err(bad(name, tokens));
    }
    Ok((first, second))
}

fn read_line(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(RawLine, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(value) = tokens.get(index) else {
        return Err(LayoutError::unsupported(name, "missing"));
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "auto" => {
            Ok((RawLine::Auto, index + 1))
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "span" => {
            read_span(tokens, index + 1, name)
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            let (nth, next) = trailing_nth(tokens, index + 1, name)?;
            Ok((
                RawLine::Name {
                    nth,
                    name: ident.to_ascii_lowercase(),
                },
                next,
            ))
        }
        _ => {
            let line = line_number_value(value)
                .map(|val| finite_i32(val, name))
                .transpose()?
                .ok_or_else(|| bad(name, tokens))?;
            let next = skip_ws(tokens, index + 1);
            if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = tokens.get(next)
                && ident != "span"
                && ident != "auto"
            {
                return Ok((
                    RawLine::Name {
                        nth: Some(line),
                        name: ident.to_ascii_lowercase(),
                    },
                    next + 1,
                ));
            }
            Ok((RawLine::Index(line), index + 1))
        }
    }
}

fn line_number_value(component: &ComponentValue) -> Option<f64> {
    match component {
        ComponentValue::PreservedToken(token) => number_token(token),
        ComponentValue::Function { name, value } => {
            CalcExpr::parse_function(name, value).ok()?.resolve_number()
        }
        ComponentValue::SimpleBlock { .. } => None,
    }
}

fn skip_ws(tokens: &[ComponentValue], mut index: usize) -> usize {
    while matches!(
        tokens.get(index),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        index += 1;
    }
    index
}

fn read_span(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(RawLine, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(value) = tokens.get(index) else {
        return Err(bad(name, tokens));
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident))
            if ident != "auto" && ident != "span" =>
        {
            let (nth, next) = trailing_nth(tokens, index + 1, name)?;
            Ok((
                RawLine::SpanName {
                    nth: nth.unwrap_or(1),
                    name: ident.to_ascii_lowercase(),
                },
                next,
            ))
        }
        _ => {
            let span = line_number_value(value)
                .and_then(positive_usize)
                .ok_or_else(|| bad(name, tokens))?;
            let next = skip_ws(tokens, index + 1);
            if let Some(ComponentValue::PreservedToken(Token::Ident(ident))) = tokens.get(next)
                && ident != "auto"
                && ident != "span"
            {
                return Ok((
                    RawLine::SpanName {
                        nth: i32::try_from(span)
                            .map_err(|_| LayoutError::unsupported("grid-line", "range"))?,
                        name: ident.to_ascii_lowercase(),
                    },
                    next + 1,
                ));
            }
            Ok((RawLine::Span(span), index + 1))
        }
    }
}

/// Reads an optional trailing `<integer>` after a line name.
///
/// The integer is `None` when absent, which distinguishes the bare
/// `<custom-ident>` form that may name a grid area.
fn trailing_nth(
    tokens: &[ComponentValue],
    index: usize,
    name: &str,
) -> Result<(Option<i32>, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(component) = tokens.get(index) else {
        return Ok((None, index));
    };
    let Some(value) = line_number_value(component) else {
        return Ok((None, index));
    };
    Ok((Some(finite_i32(value, name)?), index + 1))
}

fn bind_lines(
    lines: (RawLine, RawLine),
    names: &[Vec<String>],
) -> Result<(GridLine, GridLine), LayoutError> {
    let start = bind_line(lines.0, names, None, LineSide::Start)?;
    let origin = match start {
        GridLine::Index(index) if index > 0 => Some(usize_from_i32(index - 1)?),
        _ => None,
    };
    let end = bind_line(lines.1, names, origin, LineSide::End)?;
    Ok((start, end))
}

#[derive(Clone, Copy)]
enum LineSide {
    Start,
    End,
}

fn bind_line(
    line: RawLine,
    names: &[Vec<String>],
    after: Option<usize>,
    side: LineSide,
) -> Result<GridLine, LayoutError> {
    match line {
        RawLine::Auto => Ok(GridLine::Auto),
        RawLine::Index(index) => Ok(GridLine::Index(index)),
        RawLine::Span(span) => Ok(GridLine::Span(span)),
        RawLine::Name { nth, name } => css_line(area_or_named_line(names, &name, nth, side)?),
        RawLine::SpanName { nth, name } => {
            if !names
                .iter()
                .any(|line| line.iter().any(|item| item == &name))
            {
                // Spec: CSS Grid 1 §8.3 — when no line carries the name, all
                // implicit lines do, so `span <n> <name>` is an ordinary span.
                let span = usize::try_from(nth)
                    .map_err(|_| LayoutError::unsupported("grid-line", "span"))?;
                if span == 0 {
                    return Err(LayoutError::unsupported("grid-line", "span"));
                }
                return Ok(GridLine::Span(span));
            }
            let Some(after) = after else {
                return Err(LayoutError::unsupported("grid-line", "name"));
            };
            css_line(named_line(names, &name, nth, Some(after))?)
        }
    }
}

/// Resolves a `<custom-ident>` placement against a named grid area first.
///
/// Spec: CSS Grid 1 §8.3. A bare `grid-row-start: foo` prefers the first line
/// named `foo-start` (`foo-end` for an end property), which named grid areas
/// generate implicitly. The numbered form and the fallback count lines named
/// `foo`.
fn area_or_named_line(
    names: &[Vec<String>],
    name: &str,
    nth: Option<i32>,
    side: LineSide,
) -> Result<usize, LayoutError> {
    if nth.is_none() {
        let suffix = match side {
            LineSide::Start => "-start",
            LineSide::End => "-end",
        };
        let prefixed = format!("{name}{suffix}");
        if names
            .iter()
            .any(|line| line.iter().any(|item| item == &prefixed))
        {
            return named_line(names, &prefixed, 1, None);
        }
    }
    named_line(names, name, nth.unwrap_or(1), None)
}

fn css_line(index: usize) -> Result<GridLine, LayoutError> {
    let number = i32::try_from(index.saturating_add(1))
        .map_err(|_| LayoutError::unsupported("grid-line", "range"))?;
    Ok(GridLine::Index(number))
}

fn named_line(
    lines: &[Vec<String>],
    name: &str,
    nth: i32,
    after: Option<usize>,
) -> Result<usize, LayoutError> {
    if nth == 0 {
        return Err(LayoutError::unsupported("grid-line", "0"));
    }
    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(index, names)| {
            after.is_none_or(|start| *index > start) && names.iter().any(|item| item == name)
        })
        .map(|(index, _)| index)
        .collect();
    let chosen = if nth > 0 {
        let slot =
            usize::try_from(nth - 1).map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        hits.get(slot).copied()
    } else {
        let mag = usize::try_from(nth.unsigned_abs())
            .map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        hits.len()
            .checked_sub(mag)
            .and_then(|slot| hits.get(slot).copied())
    };
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    if after.is_some() {
        return Err(LayoutError::unsupported("grid-line", "name"));
    }
    // Spec: CSS Grid 1 §8.3 — "If not enough lines with that name exist, all
    // implicit grid lines are assumed to have that name". The first implicit
    // line on the end side sits one track past the explicit grid; both
    // Chromium and the CSS Grid WPT
    // (`grid-placement-unknown-named-area-001`) place a named start there.
    if nth > 0 {
        let offset =
            usize::try_from(nth - 1).map_err(|_| LayoutError::unsupported("grid-line", "name"))?;
        return Ok(lines.len().saturating_add(offset));
    }
    // Lines before the explicit grid are not modeled; the nearest
    // representable implicit line is the start edge.
    Ok(0)
}

fn resolve_axis(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
    clamp: bool,
    count: &mut usize,
) -> Result<AxisPos, LayoutError> {
    match (start, end) {
        (GridLine::Auto, GridLine::Auto) => Ok(AxisPos::Auto(1)),
        // Spec: CSS Grid 1 §8.3.1 — if the placement contains two spans, the
        // end span is discarded, so `span 2 / span 2` places as `span 2`.
        (GridLine::Span(span), GridLine::Auto | GridLine::Span(_))
        | (GridLine::Auto, GridLine::Span(span)) => {
            if span == 0 {
                return Err(LayoutError::unsupported("grid-line", "span"));
            }
            let span = if clamp {
                span.min(explicit.max(1))
            } else {
                span
            };
            Ok(AxisPos::Auto(span))
        }
        (start, end) => {
            let (start, end) = definite_span(start, end, explicit, grow, clamp, count)?;
            Ok(AxisPos::Fixed(start, end))
        }
    }
}

fn definite_span(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
    clamp: bool,
    count: &mut usize,
) -> Result<(usize, usize), LayoutError> {
    let lines = explicit.saturating_add(1);
    let (start, end) = match (start, end) {
        (GridLine::Index(start), GridLine::Index(end)) => {
            (line_index(start, lines)?, line_index(end, lines)?)
        }
        (GridLine::Index(start), GridLine::Span(span)) => {
            let start = line_index(start, lines)?;
            (start, start.saturating_add(span))
        }
        (GridLine::Index(start), GridLine::Auto) => {
            let start = line_index(start, lines)?;
            (start, start.saturating_add(1))
        }
        (GridLine::Span(span), GridLine::Index(end)) => {
            let end = line_index(end, lines)?;
            // Spec: CSS Grid 1 §8.3.1 — a span that reaches before line 1
            // grows into the implicit grid. This formatter does not model
            // lines before the first explicit line, so it clamps there.
            (end.saturating_sub(span), end)
        }
        (GridLine::Auto, GridLine::Index(end)) => {
            let end = line_index(end, lines)?;
            (end.saturating_sub(1), end)
        }
        _ => return Err(LayoutError::unsupported("grid-line", "span")),
    };
    let (start, end) = ordered(start, end);
    if end > *count {
        if clamp {
            if *count == 0 {
                return Err(LayoutError::unsupported("grid-column", "missing"));
            }
            let end = (*count).min(end);
            let start = start.min(end.saturating_sub(1));
            return Ok((start, end));
        }
        if !grow {
            return Err(LayoutError::unsupported("grid-column", "implicit"));
        }
        *count = end;
    }
    Ok((start, end))
}

fn ordered(start: usize, end: usize) -> (usize, usize) {
    if start == end {
        // Spec: CSS Grid 1 §8.3.1 — a placement that names the same line
        // twice is invalid. Keep a one-track footprint at that line instead
        // of refusing the whole page.
        return (start, start.saturating_add(1));
    }
    if start < end {
        (start, end)
    } else {
        (end, start)
    }
}

fn line_index(line: i32, line_count: usize) -> Result<usize, LayoutError> {
    if line > 0 {
        return usize_from_i32(line - 1);
    }
    if line < 0 {
        // Spec: CSS Grid 1 §8.3.1 — negative integers count backwards from the
        // explicit grid's end edge (`line_count`). A negative line that reaches
        // before line 1 grows into the implicit grid; like `named_line` and
        // `Span / Index`, this formatter clamps lines before the explicit start
        // edge to `0` instead of failing layout.
        let mag = usize::try_from(line.unsigned_abs()).unwrap_or(usize::MAX);
        return Ok(line_count.saturating_sub(mag));
    }
    Err(LayoutError::unsupported("grid-line", "0"))
}

fn usize_from_i32(value: i32) -> Result<usize, LayoutError> {
    let value = u32::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))?;
    usize::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))
}

#[derive(Clone, Copy)]
struct TrackParse<'a> {
    style: &'a ComputedStyle,
    name: &'a str,
    basis: Option<f64>,
    font: f64,
    root: f64,
    allow_repeat: bool,
    gap: f64,
    limit: Option<f64>,
}

struct ParsedTracks {
    tracks: Vec<Track>,
    lines: Vec<Vec<String>>,
    fit: Option<std::ops::Range<usize>>,
}

fn parse_tracks(parse: &TrackParse<'_>) -> Result<ParsedTracks, LayoutError> {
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

fn plain_tracks(tracks: Vec<Track>) -> ParsedTracks {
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

fn content_track(sizing: TrackSizing) -> Track {
    Track::Content {
        min: sizing,
        max: sizing,
    }
}

fn fixed_sizing(sizing: TrackSizing) -> Option<f64> {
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

fn finite_i32(value: f64, name: &str) -> Result<i32, LayoutError> {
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

fn positive_usize(value: f64) -> Option<usize> {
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

fn number_token(token: &Token) -> Option<f64> {
    match token {
        Token::Number { value, .. } => Some(*value),
        _ => None,
    }
}

fn bad(name: &str, values: &[ComponentValue]) -> LayoutError {
    LayoutError::unsupported(name, &ae_css::parser::serialize_component_values(values))
}
