//! Fixed and auto table layout for a row and cell grid.
//!
//! Spec: CSS 2.2 §17.3 (columns), §17.4 (captions), §17.5.1 (spanned cells),
//! §17.5.2.1 (fixed layout), §17.5.2.2 (automatic layout), §17.6.1 (separated
//! borders), and §17.6.2 (collapsing borders).
//!
//! Both border models are implemented. In the separated model each cell keeps
//! its own border and `border-spacing` separates the cells. In the collapsing
//! model the borders are centered on the grid lines, so a cell's border box is
//! the grid cell itself and the inner half of each collapsed border is inset
//! into the cell (CSS 2.2 §17.6.2). The table has no padding in that model, its
//! border box is the grid, and the collapsed border at every edge is chosen by
//! the conflict-resolution rules of §17.6.2.1.
//!
//! Each column box is one column. A definite column width sets that column in
//! fixed layout and is a minimum in automatic layout. `visibility: collapse`
//! removes a column or row after those widths are solved: the table shrinks by
//! that track, and the other tracks keep their sizes. Captions are block boxes
//! outside the table grid border. Cells are monolithic.
//!
//! # Spanned cells
//!
//! WHATWG HTML §4.9.11 gives `td`/`th` the `colspan` and `rowspan` content
//! attributes. Layout never sees attributes, so the style layer carries them on
//! the cell's computed style as the registered custom properties
//! [`COLSPAN_PROPERTY`] and [`ROWSPAN_PROPERTY`] (declare them with
//! `@property { syntax: '<integer>'; inherits: false }` so a nested table does
//! not inherit its ancestor cell's span). Missing or invalid values mean `1`;
//! `colspan` clamps to `1..=1000`, `rowspan` clamps to `0..=65534`, and
//! `rowspan: 0` spans the remaining rows of the cell's row group
//! (HTML §4.9.11.1). Cells are placed left-to-right into the first free grid
//! slot, skipping columns already covered by an earlier rowspan.
//!
//! Automatic layout distributes a spanning cell's min/max contribution over
//! the columns it covers (CSS 2.2 §17.5.2.2); fixed layout divides a definite
//! first-row cell width over its columns (§17.5.2.1). A spanning cell's height
//! is distributed over its rows only after single-row cell heights are known
//! (§17.5.1).

use ae_base::NodeSlot;
use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};
use ae_text::FontSet;

use crate::block::{self, BlockContext, BoxEnv, BoxMetrics, FlowState, LaidBox};
use crate::error::LayoutError;
use crate::flow::{self, shift_fragment, unit_px};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, SideEdges};
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    self, Display, Inherited, Role, Specified, SpecifiedPx, UsedStyle, resolve, resolve_specified,
};

/// Custom property that carries the HTML `colspan` attribute into layout.
///
/// WHATWG HTML §4.9.11: a missing or unparsable value means `1`, and the value
/// is clamped to `1..=1000`. Register it with `inherits: false`.
pub(crate) const COLSPAN_PROPERTY: &str = "--ae-table-colspan";

/// Custom property that carries the HTML `rowspan` attribute into layout.
///
/// WHATWG HTML §4.9.11: a missing or unparsable value means `1`, the value is
/// clamped to `0..=65534`, and `0` means "all remaining rows in the row group".
/// Register it with `inherits: false`.
pub(crate) const ROWSPAN_PROPERTY: &str = "--ae-table-rowspan";

/// Maximum `colspan` value (WHATWG HTML §4.9.11).
const MAX_COLSPAN: i64 = 1000;

/// Maximum `rowspan` value (WHATWG HTML §4.9.11).
const MAX_ROWSPAN: i64 = 65_534;

pub(crate) fn assign_auto_width(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    metrics: &mut BoxMetrics,
) -> Result<(), LayoutError> {
    match border_mode(element.style)? {
        BorderModel::Separate => {
            if width_is_definite(style, ctx) {
                return Ok(());
            }
            assign_separate_width(element, style, ctx, metrics)
        }
        BorderModel::Collapse => assign_collapse_width(element, style, ctx, metrics),
    }
}

/// Computes the `(min, max)` content-box intrinsic inline sizes of a table.
///
/// Spec: W3C CSS Table Module Level 3 §4.7.1 ("Computing Table Width") and
/// CSS 2.2 §17.4 / §17.5.2.2 — a table caption's `min-content` width (`CAPMIN`)
/// acts as a lower bound on the table's border-box width, while its `max-content`
/// width never expands a table that has columns (captions wrap to the solved
/// table width). Only a columnless table sizes to its caption's `max-content`.
pub(crate) fn inline_intrinsic(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<(f64, f64), LayoutError> {
    LayoutError::check_stack()?;
    let extra = style.border.horizontal()
        + used::padding_px(
            &style.padding.left,
            style.font_size,
            style.root_font_size,
            0.0,
        )
        + used::padding_px(
            &style.padding.right,
            style.font_size,
            style.root_font_size,
            0.0,
        );
    match border_mode(element.style)? {
        BorderModel::Separate => separate_content_limits(element, style, inherited, fonts, extra),
        BorderModel::Collapse => {
            let (min, max) = collapse_border_limits(element, style, inherited, fonts)?;
            Ok(((min - extra).max(0.0), (max - extra).max(0.0)))
        }
    }
}

fn separate_content_limits(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    inherited: &Inherited,
    fonts: &FontSet,
    extra: f64,
) -> Result<(f64, f64), LayoutError> {
    let child_inherited = inherited.child(style);
    let rows = collect_rows(element, &child_inherited, &RowPlace::root(), false)?;
    let (gap_x, _) = spacing(element.style, style.font_size, style.root_font_size)?;
    let declared = collect_columns(element, &child_inherited, None)?;
    let count = column_count(&rows).max(declared.boxes.len());
    let (cap_min, cap_max) = caption_limits(element, &child_inherited, fonts)?;
    if count == 0 {
        if cap_max <= flow::EPS {
            return Ok((0.0, 0.0));
        }
        let min = (cap_min - extra).max(0.0);
        let max = (cap_max - extra).max(min);
        return Ok((min, max));
    }
    let mut prefs = column_prefs(&rows, count, None, fonts)?;
    apply_column_prefs(&mut prefs, &declared);
    let gaps = gap_x * unit_px(count + 1);
    let grid_min = prefs.iter().map(|pref| pref.min).sum::<f64>() + gaps;
    let grid_max = prefs.iter().map(|pref| pref.max).sum::<f64>() + gaps;
    // Spec: CSS Table 3 §4.7.1 — `CAPMIN` is a minimum floor on the table's
    // border-box width; caption `max-content` does not widen a table with columns.
    let min = grid_min.max((cap_min - extra).max(0.0));
    let max = grid_max.max(min);
    Ok((min, max))
}

fn collapse_border_limits(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    inherited: &Inherited,
    fonts: &FontSet,
) -> Result<(f64, f64), LayoutError> {
    let child_inherited = inherited.child(style);
    let rows = collect_rows(element, &child_inherited, &RowPlace::root(), false)?;
    let declared = collect_columns(element, &child_inherited, None)?;
    let count = column_count(&rows).max(declared.boxes.len());
    let rtl = style.direction == ae_text::BaseDirection::Rtl;
    let borders = collapse_borders(
        &rows,
        &declared,
        borders_of(element.style, style)?,
        count,
        rtl,
    );
    let (cap_min, cap_max) = caption_limits(element, &child_inherited, fonts)?;
    if count == 0 {
        if cap_max <= flow::EPS {
            return Ok((0.0, 0.0));
        }
        return Ok((cap_min, cap_max.max(cap_min)));
    }
    let mut prefs = collapse_column_prefs(&rows, count, &borders, None, fonts)?;
    apply_column_prefs(&mut prefs, &declared);
    let grid_min = prefs.iter().map(|pref| pref.min).sum::<f64>();
    let grid_max = prefs.iter().map(|pref| pref.max).sum::<f64>();
    let min = grid_min.max(cap_min);
    let max = grid_max.max(min);
    Ok((min, max))
}

fn select_table_width(style: &UsedStyle, min: f64, max: f64, available: f64) -> f64 {
    match style.width {
        Specified::MinContent => min,
        Specified::MaxContent => max.max(min),
        Specified::FitContent | Specified::Auto | Specified::None | Specified::Length(_) => {
            available.clamp(min, max.max(min))
        }
    }
}

fn table_width_bound(
    spec: &Specified,
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    subtract_extra: f64,
) -> Option<f64> {
    resolve_specified(
        spec,
        style.font_size,
        style.root_font_size,
        Some(ctx.constraint.percentage_inline_basis),
    )
    .px()
    .map(|px| (px - subtract_extra).max(0.0))
}

/// Shrink-to-fit width for the separated border model.
fn assign_separate_width(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    metrics: &mut BoxMetrics,
) -> Result<(), LayoutError> {
    let extra = style.border.horizontal() + metrics.padding.horizontal();
    let (min, max) = separate_content_limits(element, style, &ctx.inherited, ctx.fonts, extra)?;
    let available = (ctx.constraint.available_inline
        - metrics.solved.margin_left
        - metrics.solved.margin_right
        - extra)
        .max(0.0);
    let bound_extra = match style.box_sizing {
        used::BoxSizing::BorderBox => extra,
        used::BoxSizing::ContentBox => 0.0,
    };
    let mut target = select_table_width(style, min, max, available);
    if let Some(max_w) = table_width_bound(&style.max_width, style, ctx, bound_extra) {
        target = target.min(max_w);
    }
    if let Some(min_w) = table_width_bound(&style.min_width, style, ctx, bound_extra) {
        target = target.max(min_w);
    }
    let content = target.max(min);
    metrics.solved.content = content;
    metrics.solved.border_box = content + extra;
    Ok(())
}

/// Shrink-to-fit width for the collapsing border model.
///
/// CSS 2.2 §17.6.2: the table has no padding and its border box is the grid,
/// so the grid width is also the table's border-box width. The width property
/// of a table is already a border-box width in this model; a definite value is
/// used as-is instead of having the table's border and padding added.
fn assign_collapse_width(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    metrics: &mut BoxMetrics,
) -> Result<(), LayoutError> {
    let content = if let Some(width) = definite_width(style, ctx) {
        width
    } else {
        let (min, max) = collapse_border_limits(element, style, &ctx.inherited, ctx.fonts)?;
        let available = (ctx.constraint.available_inline
            - metrics.solved.margin_left
            - metrics.solved.margin_right)
            .max(0.0);
        let mut target = select_table_width(style, min, max, available);
        if let Some(max_w) = table_width_bound(&style.max_width, style, ctx, 0.0) {
            target = target.min(max_w);
        }
        if let Some(min_w) = table_width_bound(&style.min_width, style, ctx, 0.0) {
            target = target.max(min_w);
        }
        target.max(min)
    };
    metrics.solved.content = content;
    metrics.solved.border_box = content;
    // The grid is the border box, so the trailing table border and padding must
    // not grow the fragment again. Remove them from the content height that
    // `border_box_height` adds back.
    let chrome = style.border.vertical() + metrics.padding.vertical();
    if let Some(height) = metrics.content_height {
        metrics.content_height = Some((height - chrome).max(0.0));
    }
    Ok(())
}

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    LayoutError::check_stack()?;
    let model = border_mode(element.style)?;
    let (gap_x, gap_y) = match model {
        // CSS 2.2 §17.6.1: `border-spacing` applies to separated borders only.
        BorderModel::Separate => {
            spacing(element.style, env.style.font_size, env.style.root_font_size)?
        }
        BorderModel::Collapse => (0.0, 0.0),
    };
    let inherited = env.ctx.inherited.child(env.style);
    let captions = collect_captions(element, &inherited)?;
    let rows = collect_rows(element, &inherited, &RowPlace::root(), false)?;
    let columns = column_widths(element, env, &rows, gap_x)?;
    place(
        env,
        &rows,
        &captions,
        &TableGrid {
            columns: columns.widths,
            collapsed: columns.collapsed,
            removed: columns.removed,
            gap_x,
            gap_y,
            collapse: columns.borders,
        },
        state,
    )
}

struct ColumnLayout {
    widths: Vec<f64>,
    collapsed: Vec<bool>,
    removed: f64,
    /// Collapsed border halves when `border-collapse: collapse`; `None` for the
    /// separated model.
    borders: Option<CollapseBorders>,
}

struct TableGrid {
    columns: Vec<f64>,
    collapsed: Vec<bool>,
    removed: f64,
    gap_x: f64,
    gap_y: f64,
    collapse: Option<CollapseBorders>,
}

fn column_widths(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    gap_x: f64,
) -> Result<ColumnLayout, LayoutError> {
    let model = border_mode(element.style)?;
    let content = env.metrics.solved.content;
    let basis = if width_is_definite(env.style, env.ctx) {
        Some(content)
    } else {
        None
    };
    let inherited = env.ctx.inherited.child(env.style);
    let declared = collect_columns(element, &inherited, basis)?;
    let fixed =
        used::keyword_of(element.style, "table-layout", "auto")? == "fixed" && basis.is_some();
    let from_rows = row_column_count(rows, fixed && !declared.boxes.is_empty());
    let count = from_rows.max(declared.boxes.len());
    let rtl = env.style.direction == ae_text::BaseDirection::Rtl;
    if count == 0 {
        return Ok(ColumnLayout {
            widths: Vec::new(),
            collapsed: Vec::new(),
            removed: 0.0,
            borders: match model {
                BorderModel::Separate => None,
                BorderModel::Collapse => Some(collapse_borders(
                    rows,
                    &declared,
                    borders_of(element.style, env.style)?,
                    0,
                    rtl,
                )),
            },
        });
    }
    let target = (content - gap_x * unit_px(count + 1)).max(0.0);
    let borders = match model {
        BorderModel::Separate => None,
        BorderModel::Collapse => Some(collapse_borders(
            rows,
            &declared,
            borders_of(element.style, env.style)?,
            count,
            rtl,
        )),
    };
    let widths = if fixed {
        fixed_columns(
            rows.first(),
            &declared,
            count,
            target,
            basis,
            borders.as_ref(),
        )?
    } else {
        let mut prefs = match &borders {
            Some(borders) => collapse_column_prefs(rows, count, borders, basis, env.ctx.fonts)?,
            None => column_prefs(rows, count, basis, env.ctx.fonts)?,
        };
        apply_column_prefs(&mut prefs, &declared);
        distribute_auto(&prefs, target)
    };
    Ok(collapse_columns(widths, &declared.boxes, borders))
}

fn collapse_columns(
    mut widths: Vec<f64>,
    boxes: &[ColumnBox],
    borders: Option<CollapseBorders>,
) -> ColumnLayout {
    let mut removed = 0.0_f64;
    let mut collapsed = Vec::new();
    for (index, column) in boxes.iter().enumerate() {
        collapsed.push(column.collapsed);
        if column.collapsed && index < widths.len() {
            removed += widths[index];
            widths[index] = 0.0;
        }
    }
    ColumnLayout {
        widths,
        collapsed,
        removed,
        borders,
    }
}

fn row_column_count(rows: &[RowRef<'_>], first_only: bool) -> usize {
    if first_only {
        return rows.first().map_or(0, row_extent);
    }
    column_count(rows)
}

fn place(
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    captions: &[CaptionRef<'_>],
    grid: &TableGrid,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    // CSS 2.2 §17.6.2: the table has no padding in the collapsing model, and its
    // border box is the grid. The table's own border and padding therefore do
    // not offset the cells; they only feed the collapsed border choices.
    let (origin_x, origin_y, chrome_bottom) = match grid.collapse {
        Some(_) => (
            0.0,
            0.0,
            env.metrics.padding.bottom + env.style.border.bottom,
        ),
        None => (
            env.style.border.left + env.metrics.padding.left,
            state.cursor,
            0.0,
        ),
    };
    let content = (env.metrics.solved.content - grid.removed).max(0.0);
    let (mut laid_rows, heights) = measure_rows(env, rows, grid)?;
    let gaps = if rows.is_empty() {
        0.0
    } else {
        grid.gap_y * unit_px(rows.len() + 1)
    };
    let natural = heights.iter().sum::<f64>() + gaps;
    let target = env.metrics.content_height.unwrap_or(natural).max(natural);
    let share = if rows.is_empty() {
        0.0
    } else {
        (target - natural) / unit_px(rows.len())
    };
    let final_heights: Vec<f64> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            if row.collapsed {
                0.0
            } else {
                heights[index] + share
            }
        })
        .collect();
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    let border_box = (env.metrics.solved.border_box - grid.removed).max(0.0);
    let (top_caps, bottom_caps) = lay_captions(env, captions, border_box)?;
    let top_h: f64 = top_caps.iter().map(|caption| caption.rect.height).sum();
    let bottom_h: f64 = bottom_caps.iter().map(|caption| caption.rect.height).sum();
    let start_y = origin_y + top_h + if rows.is_empty() { 0.0 } else { grid.gap_y };
    let row_fragments = place_rows(
        rows,
        &mut laid_rows,
        &final_heights,
        &RowFlow {
            grid,
            origin_x,
            content,
            share,
            start_y,
            rtl: env.style.direction == ae_text::BaseDirection::Rtl,
        },
        state,
        &mut containers,
    );
    fragments.extend(row_fragments);
    let grid_height = if rows.is_empty() {
        env.metrics.content_height.unwrap_or(0.0)
    } else {
        target
    };
    let mut y_cap = 0.0;
    let mut children = Vec::new();
    for caption in top_caps {
        let mut caption = caption;
        shift_fragment(&mut caption, 0.0, y_cap);
        y_cap += caption.rect.height;
        children.push(caption);
    }
    children.append(&mut fragments);
    let mut y_bottom = origin_y
        + top_h
        + grid_height
        + if grid.collapse.is_some() {
            0.0
        } else {
            env.metrics.padding.bottom + env.style.border.bottom
        };
    for caption in bottom_caps {
        let mut caption = caption;
        shift_fragment(&mut caption, 0.0, y_bottom);
        y_bottom += caption.rect.height;
        children.push(caption);
    }
    state.children = children;
    state.containers = containers;
    state.cursor = origin_y + top_h + grid_height + bottom_h - chrome_bottom;
    state.pending = flow::Collapse::zero();
    state.placed_in_flow = !rows.is_empty() || !captions.is_empty();
    state.collapsed_inline = grid.removed;
    Ok(())
}

struct RowFlow<'a> {
    grid: &'a TableGrid,
    origin_x: f64,
    content: f64,
    share: f64,
    start_y: f64,
    rtl: bool,
}

/// Lays out and packs every row into its fragment. Returns the row fragments.
fn place_rows(
    rows: &[RowRef<'_>],
    laid_rows: &mut [Vec<PlacedCell>],
    heights: &[f64],
    flow: &RowFlow<'_>,
    state: &mut FlowState,
    containers: &mut Vec<LaidQueryContainer>,
) -> Vec<Fragment> {
    let grid = flow.grid;
    let mut fragments = Vec::new();
    let mut y = flow.start_y;
    let mut open_group: Option<(usize, Fragment)> = None;
    for (index, row) in rows.iter().enumerate() {
        if row.collapsed {
            y += grid.gap_y;
            continue;
        }
        let height = heights[index];
        let mut row_box = Fragment::new(
            FragmentKind::TableRow,
            PhysicalRect::new(flow.origin_x, y, flow.content, height),
            row.element.and_then(|element| element.node),
        );
        pack_cells(
            row,
            &mut laid_rows[index],
            &Pack {
                columns: &grid.columns,
                heights,
                origin_x: flow.origin_x,
                content: flow.content,
                y,
                gap_x: grid.gap_x,
                gap_y: grid.gap_y,
                share: flow.share,
                row: index,
                stretch: grid.collapse.is_some(),
                rtl: flow.rtl,
            },
            &mut row_box,
            containers,
        );
        if !row.anonymous {
            let mut path = Vec::new();
            if let Some(group) = row.group {
                path.push(group);
            }
            path.push(row.index);
            state.record_row_bound(path, row_box.rect);
        }
        if let Some(group) = row.group {
            if open_group.as_ref().is_none_or(|(open, _)| *open != group) {
                if let Some((_, group_box)) = open_group.take() {
                    fragments.push(group_box);
                }
                open_group = Some((
                    group,
                    Fragment::new(
                        FragmentKind::TableRowGroup,
                        PhysicalRect::new(flow.origin_x, y, flow.content, 0.0),
                        row.group_node,
                    ),
                ));
            }
            if let Some((_, group_box)) = &mut open_group {
                let bottom = row_box.rect.y + row_box.rect.height;
                group_box.rect.height = (bottom - group_box.rect.y).max(0.0);
                group_box.children.push(row_box);
            }
        } else {
            if let Some((_, group_box)) = open_group.take() {
                fragments.push(group_box);
            }
            fragments.push(row_box);
        }
        y += height + grid.gap_y;
    }
    if let Some((_, group_box)) = open_group {
        fragments.push(group_box);
    }
    fragments
}

fn measure_rows(
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    grid: &TableGrid,
) -> Result<(Vec<Vec<PlacedCell>>, Vec<f64>), LayoutError> {
    let mut laid_rows = Vec::new();
    let mut heights = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.collapsed {
            laid_rows.push(Vec::new());
            heights.push(0.0);
            continue;
        }
        let (cells, height) = lay_row(
            env,
            row,
            &grid.columns,
            &grid.collapsed,
            grid.gap_x,
            grid.collapse.as_ref(),
            index,
        )?;
        laid_rows.push(cells);
        heights.push(height);
    }
    spread_rowspans(rows, &laid_rows, &mut heights, grid.gap_y);
    Ok((laid_rows, heights))
}

/// Grows spanned rows until each rowspan cell fits (CSS 2.2 §17.5.1).
///
/// Spanning cells are processed by increasing rowspan; a deficit is shared
/// equally by the rows the cell covers.
fn spread_rowspans(
    rows: &[RowRef<'_>],
    laid_rows: &[Vec<PlacedCell>],
    heights: &mut [f64],
    gap_y: f64,
) {
    let mut spanning: Vec<(usize, &PlacedCell)> = laid_rows
        .iter()
        .enumerate()
        .flat_map(|(index, cells)| {
            cells
                .iter()
                .filter(|cell| cell.row_span > 1)
                .map(move |cell| (index, cell))
        })
        .collect();
    spanning.sort_by_key(|(_, cell)| cell.row_span);
    for (row_index, cell) in spanning {
        let end = (row_index + cell.row_span).min(heights.len());
        let span = end - row_index;
        if span <= 1 {
            continue;
        }
        let covered: f64 = heights[row_index..end].iter().sum::<f64>() + gap_y * unit_px(span - 1);
        let need = cell.laid.fragment.rect.height + cell.margin_block;
        let deficit = need - covered;
        if deficit <= flow::EPS {
            continue;
        }
        let targets: Vec<usize> = (row_index..end)
            .filter(|index| !rows[*index].collapsed)
            .collect();
        if targets.is_empty() {
            continue;
        }
        let share = deficit / unit_px(targets.len());
        for index in targets {
            heights[index] += share;
        }
    }
}

/// Vertical alignment of a table cell's content box within the row (CSS 2.2 §17.5.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellAlign {
    Top,
    Middle,
    Bottom,
}

fn cell_vertical_align(style: &ComputedStyle) -> CellAlign {
    match style.get("vertical-align") {
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("middle") => CellAlign::Middle,
        Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("bottom") => CellAlign::Bottom,
        _ => CellAlign::Top,
    }
}

struct PlacedCell {
    laid: LaidBox,
    margin_left: f64,
    margin_top: f64,
    margin_block: f64,
    align: CellAlign,
    index: usize,
    column: usize,
    col_span: usize,
    row_span: usize,
}

/// Minimum height declared directly on a `<tr>` (`height` / `min-height`).
///
/// Spec: CSS 2.2 §17.5.3 — a row's box height is at least its specified
/// `height` (and `min-height`), including for empty rows.
fn row_specified_height(row: &RowRef<'_>, basis: Option<f64>) -> f64 {
    if row.collapsed {
        return 0.0;
    }
    let height = resolve_specified(
        &row.height,
        row.inherited.font_size,
        row.inherited.root_font_size,
        basis,
    )
    .px()
    .unwrap_or(0.0);
    let min_height = resolve_specified(
        &row.min_height,
        row.inherited.font_size,
        row.inherited.root_font_size,
        basis,
    )
    .px()
    .unwrap_or(0.0);
    height.max(min_height).max(0.0)
}

fn lay_row(
    env: &BoxEnv<'_>,
    row: &RowRef<'_>,
    columns: &[f64],
    collapsed: &[bool],
    gap_x: f64,
    borders: Option<&CollapseBorders>,
    row_index: usize,
) -> Result<(Vec<PlacedCell>, f64), LayoutError> {
    let mut cells = Vec::new();
    let mut height = row_specified_height(row, env.metrics.content_height);
    for cell in &row.cells {
        if cell.column >= columns.len() {
            continue;
        }
        let visible = (cell.column..(cell.column + cell.colspan).min(columns.len()))
            .any(|column| !collapsed.get(column).copied().unwrap_or(false));
        if !visible {
            continue;
        }
        let used = resolve(cell.element.style, &row.inherited)?;
        reject_cell(&used)?;
        let basis = env.metrics.solved.content;
        let width = span_width(columns, cell.column, cell.colspan, gap_x);
        let halves = borders.map(|borders| borders.cell_edges(row_index, cell));
        let (content, margin_left, margin_top, margin_block) = match halves {
            // CSS 2.2 §17.6.2: a cell's border box is the grid cell and the inner
            // half of each collapsed border insets its padding box. Internal
            // table boxes have no margins, so they are not added here.
            Some(halves) => (
                (width - padding_inline(&used, basis) - halves.horizontal()).max(0.0),
                0.0,
                0.0,
                0.0,
            ),
            None => (
                (width - box_extra(&used, basis)).max(0.0),
                margin_one(&used, false, true, basis),
                margin_one(&used, true, true, basis),
                margin_sum(&used, true, basis),
            ),
        };
        let mut laid = block::layout_in_context(
            cell.element,
            env,
            &row.inherited,
            Role::TableCell,
            Some(content),
            None,
        )?;
        if let Some(halves) = halves {
            halve_cell_box(&mut laid, &used, halves, content, basis);
        }
        if cell.rowspan == 1 {
            height = height.max(laid.fragment.rect.height + margin_block);
        }
        cells.push(PlacedCell {
            laid,
            margin_left,
            margin_top,
            margin_block,
            align: cell_vertical_align(cell.element.style),
            index: cell.index,
            column: cell.column,
            col_span: cell.colspan,
            row_span: cell.rowspan,
        });
    }
    Ok((cells, height))
}

/// Replaces a laid cell's full border with the inner halves chosen by border
/// conflict resolution (CSS 2.2 §17.6.2).
///
/// `layout_in_context` sizes the cell box from its own border. In the collapsing
/// model the border box is the grid cell, so the fragment is inset by half of
/// each collapsed border and its children move with the padding box.
fn halve_cell_box(
    laid: &mut crate::block::LaidBox,
    used: &UsedStyle,
    halves: HalfEdges,
    content: f64,
    basis: f64,
) {
    let padding = padding_inline(used, basis);
    let dx = halves.left - used.border.left;
    let dy = halves.top - used.border.top;
    shift_fragment(&mut laid.fragment, dx, dy);
    let height = laid.fragment.rect.height
        - (used.border.top - halves.top)
        - (used.border.bottom - halves.bottom);
    laid.fragment.rect = PhysicalRect::new(
        0.0,
        0.0,
        content + padding + halves.left + halves.right,
        height.max(0.0),
    );
    laid.fragment.border = SideEdges {
        top: halves.top,
        right: halves.right,
        bottom: halves.bottom,
        left: halves.left,
    };
}

/// Width covered by `span` columns starting at `start`, including one
/// `border-spacing` gutter between each pair of covered columns (CSS 2.2 §17.6.1).
fn span_width(columns: &[f64], start: usize, span: usize, gap: f64) -> f64 {
    let end = (start + span).min(columns.len());
    if start >= end {
        return 0.0;
    }
    columns[start..end].iter().sum::<f64>() + gap * unit_px(end - start - 1)
}

struct Pack<'a> {
    columns: &'a [f64],
    heights: &'a [f64],
    origin_x: f64,
    content: f64,
    y: f64,
    gap_x: f64,
    gap_y: f64,
    share: f64,
    row: usize,
    /// Collapsing model: every cell stretches to the rows it covers so the
    /// cells and their half borders tile the grid (CSS 2.2 §17.6.2).
    stretch: bool,
    /// Spec: CSS 2.2 §17.2.1 & CSS Writing Modes 3 §2.2 — in `direction: rtl`,
    /// logical column 0 is placed at the inline-start (right) edge.
    rtl: bool,
}

fn pack_cells(
    row: &RowRef<'_>,
    cells: &mut Vec<PlacedCell>,
    pack: &Pack<'_>,
    row_box: &mut Fragment,
    containers: &mut Vec<LaidQueryContainer>,
) {
    let mut pending = std::mem::take(cells);
    let mut offsets = Vec::with_capacity(pack.columns.len());
    if pack.rtl {
        let total = pack.columns.iter().sum::<f64>()
            + pack.gap_x * unit_px(pack.columns.len().saturating_add(1));
        let mut right = pack.origin_x + pack.content.max(total) - pack.gap_x;
        for width in pack.columns {
            let left = right - width;
            offsets.push(left);
            right = left - pack.gap_x;
        }
    } else {
        let mut x = pack.origin_x + pack.gap_x;
        for width in pack.columns {
            offsets.push(x);
            x += width + pack.gap_x;
        }
    }
    pending.sort_by_key(|cell| cell.column);
    for cell in pending {
        let col_index = if pack.rtl {
            let end = (cell.column + cell.col_span.max(1)).min(offsets.len());
            if end == 0 {
                continue;
            }
            end - 1
        } else {
            cell.column
        };
        let Some(&x) = offsets.get(col_index) else {
            continue;
        };
        place_packed(cell, pack, row, x, row_box, containers);
    }
}

fn place_packed(
    mut cell: PlacedCell,
    pack: &Pack<'_>,
    row: &RowRef<'_>,
    x: f64,
    row_box: &mut Fragment,
    containers: &mut Vec<LaidQueryContainer>,
) {
    // Spec: CSS 2.2 §17.5.3 — every cell box spans the height of its row(s),
    // and `vertical-align` positions the cell's inner content within the extra space.
    let old_height = cell.laid.fragment.rect.height;
    let end = (pack.row + cell.row_span).min(pack.heights.len());
    let span = end.saturating_sub(pack.row);
    let covered = if span > 0 {
        pack.heights[pack.row..end].iter().sum::<f64>()
            + pack.gap_y * unit_px(span.saturating_sub(1))
            + if cell.row_span == 1 && !pack.stretch {
                pack.share
            } else {
                0.0
            }
    } else {
        old_height + cell.margin_block
    };
    let target_height = (covered - cell.margin_block).max(old_height);
    cell.laid.fragment.rect.height = target_height;
    let extra = (target_height - old_height).max(0.0);
    if extra > 0.0 {
        let dy = match cell.align {
            CellAlign::Top => 0.0,
            CellAlign::Middle => extra * 0.5,
            CellAlign::Bottom => extra,
        };
        if dy > 0.0 {
            for child in &mut cell.laid.fragment.children {
                shift_fragment(child, 0.0, dy);
            }
        }
    }
    shift_fragment(
        &mut cell.laid.fragment,
        x + cell.margin_left,
        pack.y + cell.margin_top,
    );
    prefix_cell(&mut cell.laid.containers, row, cell.index);
    containers.append(&mut cell.laid.containers);
    row_box.children.push(cell.laid.fragment);
}

fn prefix_cell(containers: &mut [LaidQueryContainer], row: &RowRef<'_>, cell: usize) {
    let mut parts = Vec::new();
    if let Some(group) = row.group {
        parts.push(group);
    }
    if !row.anonymous {
        parts.push(row.index);
    }
    parts.push(cell);
    for container in containers {
        for index in parts.iter().rev() {
            container.path.insert(0, *index);
        }
    }
}

#[derive(Clone, Copy)]
struct Pref {
    min: f64,
    max: f64,
}

/// Column min/max contributions from all cells.
///
/// CSS 2.2 §17.5.2.2: single-column cells contribute directly, then each
/// spanning cell raises the columns it covers until their combined min (and
/// then max) is at least the cell's own preference.
fn column_prefs(
    rows: &[RowRef<'_>],
    count: usize,
    basis: Option<f64>,
    fonts: &FontSet,
) -> Result<Vec<Pref>, LayoutError> {
    let mut prefs = Vec::new();
    prefs.resize_with(count, || Pref { min: 0.0, max: 0.0 });
    for row in rows {
        for cell in row.cells.iter().filter(|cell| cell.colspan == 1) {
            if cell.column >= count {
                continue;
            }
            let (min, max) = cell_pref(cell.element, &row.inherited, fonts, basis)?;
            let pref = &mut prefs[cell.column];
            pref.min = pref.min.max(min);
            pref.max = pref.max.max(max);
        }
    }
    let mut spanning: Vec<(&CellRef<'_>, &Inherited)> = rows
        .iter()
        .flat_map(|row| {
            row.cells
                .iter()
                .filter(|cell| cell.colspan > 1)
                .map(move |cell| (cell, &row.inherited))
        })
        .collect();
    spanning.sort_by_key(|(cell, _)| cell.colspan);
    for (cell, inherited) in spanning {
        let end = (cell.column + cell.colspan).min(count);
        if cell.column >= end {
            continue;
        }
        let (min, max) = cell_pref(cell.element, inherited, fonts, basis)?;
        raise_span_min(&mut prefs, cell.column, end, min);
        raise_span_max(&mut prefs, cell.column, end, max);
        for pref in &mut prefs[cell.column..end] {
            pref.max = pref.max.max(pref.min);
        }
    }
    Ok(prefs)
}

/// Raises the combined minimum of `prefs[start..end]` to `target`, widening
/// every covered column by the same amount (CSS 2.2 §17.5.2.2).
fn raise_span_min(prefs: &mut [Pref], start: usize, end: usize, target: f64) {
    let count = end - start;
    if count == 0 {
        return;
    }
    let sum: f64 = prefs[start..end].iter().map(|pref| pref.min).sum();
    if sum + flow::EPS >= target {
        return;
    }
    let share = (target - sum) / unit_px(count);
    for pref in &mut prefs[start..end] {
        pref.min += share;
    }
}

/// Max-width counterpart of [`raise_span_min`].
fn raise_span_max(prefs: &mut [Pref], start: usize, end: usize, target: f64) {
    let count = end - start;
    if count == 0 {
        return;
    }
    let sum: f64 = prefs[start..end].iter().map(|pref| pref.max).sum();
    if sum + flow::EPS >= target {
        return;
    }
    let share = (target - sum) / unit_px(count);
    for pref in &mut prefs[start..end] {
        pref.max += share;
    }
}

fn cell_pref(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    basis: Option<f64>,
) -> Result<(f64, f64), LayoutError> {
    let used = resolve(element.style, inherited)?;
    reject_cell(&used)?;
    let extra = box_extra(&used, basis.unwrap_or(0.0));
    if let Some(content) = block::definite_content_width(&used, basis) {
        let outer = content + extra;
        return Ok((outer, outer));
    }
    let (min, max) = block::content_intrinsic(element, fonts, inherited)?;
    Ok((min + extra, max + extra))
}

/// Column min/max contributions in the collapsing model.
///
/// A cell contributes its content plus padding plus the inner half of each
/// collapsed border; the rest of a shared border comes from the neighbor
/// (CSS 2.2 §17.6.2). Internal table boxes have no margins.
fn collapse_cell_pref(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
    basis: Option<f64>,
    halves: HalfEdges,
) -> Result<(f64, f64), LayoutError> {
    let used = resolve(element.style, inherited)?;
    reject_cell(&used)?;
    let extra = padding_inline(&used, basis.unwrap_or(0.0)) + halves.horizontal();
    if let Some(content) = block::definite_content_width(&used, basis) {
        let outer = content + extra;
        return Ok((outer, outer));
    }
    let (min, max) = block::content_intrinsic(element, fonts, inherited)?;
    Ok((min + extra, max + extra))
}

/// Single-column min/max preferences for the collapsing model.
fn collapse_column_prefs(
    rows: &[RowRef<'_>],
    count: usize,
    borders: &CollapseBorders,
    basis: Option<f64>,
    fonts: &FontSet,
) -> Result<Vec<Pref>, LayoutError> {
    let mut prefs = vec![Pref { min: 0.0, max: 0.0 }; count];
    for (row_index, row) in rows.iter().enumerate() {
        for cell in row.cells.iter().filter(|cell| cell.colspan == 1) {
            if cell.column >= count {
                continue;
            }
            let halves = borders.cell_edges(row_index, cell);
            let (min, max) =
                collapse_cell_pref(cell.element, &row.inherited, fonts, basis, halves)?;
            let pref = &mut prefs[cell.column];
            pref.min = pref.min.max(min);
            pref.max = pref.max.max(max);
        }
    }
    let mut spanning: Vec<(usize, &CellRef<'_>, &Inherited)> = rows
        .iter()
        .enumerate()
        .flat_map(|(row_index, row)| {
            row.cells
                .iter()
                .filter(|cell| cell.colspan > 1)
                .map(move |cell| (row_index, cell, &row.inherited))
        })
        .collect();
    spanning.sort_by_key(|(_, cell, _)| cell.colspan);
    for (row_index, cell, inherited) in spanning {
        let end = (cell.column + cell.colspan).min(count);
        if cell.column >= end {
            continue;
        }
        let halves = borders.cell_edges(row_index, cell);
        let (min, max) = collapse_cell_pref(cell.element, inherited, fonts, basis, halves)?;
        raise_span_min(&mut prefs, cell.column, end, min);
        raise_span_max(&mut prefs, cell.column, end, max);
        for pref in &mut prefs[cell.column..end] {
            pref.max = pref.max.max(pref.min);
        }
    }
    Ok(prefs)
}

fn fixed_columns(
    row: Option<&RowRef<'_>>,
    columns: &CollectedColumns,
    count: usize,
    target: f64,
    basis: Option<f64>,
    borders: Option<&CollapseBorders>,
) -> Result<Vec<f64>, LayoutError> {
    let mut specified = vec![None; count];
    for (index, column) in columns.boxes.iter().enumerate().take(count) {
        specified[index] = column.width;
    }
    if let Some(row) = row {
        fill_fixed_cells(row, basis, &mut specified, borders)?;
    }
    Ok(distribute_fixed(&specified, target))
}

/// Fixed layout column widths from the first row (CSS 2.2 §17.5.2.1).
///
/// A definite first-row cell width is divided over the columns the cell spans;
/// columns that already have a `table-column` width keep it.
fn fill_fixed_cells(
    row: &RowRef<'_>,
    basis: Option<f64>,
    specified: &mut [Option<f64>],
    borders: Option<&CollapseBorders>,
) -> Result<(), LayoutError> {
    for cell in &row.cells {
        if cell.column >= specified.len() {
            continue;
        }
        let used = resolve(cell.element.style, &row.inherited)?;
        reject_cell(&used)?;
        let Some(content) = block::definite_content_width(&used, basis) else {
            continue;
        };
        let extra = match borders {
            Some(borders) => {
                let halves = borders.cell_edges(0, cell);
                padding_inline(&used, basis.unwrap_or(0.0)) + halves.horizontal()
            }
            None => box_extra(&used, basis.unwrap_or(0.0)),
        };
        let outer = content + extra;
        let share = outer / unit_px(cell.colspan);
        let end = (cell.column + cell.colspan).min(specified.len());
        for slot in &mut specified[cell.column..end] {
            if slot.is_none() {
                *slot = Some(share);
            }
        }
    }
    Ok(())
}

fn distribute_fixed(specified: &[Option<f64>], target: f64) -> Vec<f64> {
    let known: f64 = specified.iter().copied().flatten().sum();
    let autos = specified.iter().filter(|value| value.is_none()).count();
    if known > target + flow::EPS {
        let scale = if known > flow::EPS {
            target.max(0.0) / known
        } else {
            0.0
        };
        return specified
            .iter()
            .map(|value| value.unwrap_or(0.0) * scale)
            .collect();
    }
    let extra = (target - known).max(0.0);
    if autos == 0 {
        let share = if specified.is_empty() {
            0.0
        } else {
            extra / unit_px(specified.len())
        };
        return specified
            .iter()
            .map(|value| value.unwrap_or(0.0) + share)
            .collect();
    }
    let share = extra / unit_px(autos);
    specified
        .iter()
        .map(|value| value.unwrap_or(share))
        .collect()
}

fn distribute_auto(prefs: &[Pref], target: f64) -> Vec<f64> {
    let sum_min: f64 = prefs.iter().map(|pref| pref.min).sum();
    let sum_max: f64 = prefs.iter().map(|pref| pref.max).sum();
    if target <= sum_min + flow::EPS {
        if sum_min <= flow::EPS {
            return vec![0.0; prefs.len()];
        }
        let scale = target.max(0.0) / sum_min;
        return prefs.iter().map(|pref| pref.min * scale).collect();
    }
    if target + flow::EPS >= sum_max {
        return grow_max(prefs, target - sum_max);
    }
    let room: f64 = prefs
        .iter()
        .map(|pref| (pref.max - pref.min).max(0.0))
        .sum();
    if room <= flow::EPS {
        return prefs.iter().map(|pref| pref.min).collect();
    }
    let extra = target - sum_min;
    prefs
        .iter()
        .map(|pref| pref.min + extra * (pref.max - pref.min).max(0.0) / room)
        .collect()
}

fn grow_max(prefs: &[Pref], extra: f64) -> Vec<f64> {
    let flexible = prefs
        .iter()
        .filter(|pref| pref.max > pref.min + flow::EPS)
        .count();
    if flexible == 0 {
        let share = if prefs.is_empty() {
            0.0
        } else {
            extra.max(0.0) / unit_px(prefs.len())
        };
        return prefs.iter().map(|pref| pref.max + share).collect();
    }
    let share = extra.max(0.0) / unit_px(flexible);
    prefs
        .iter()
        .map(|pref| {
            if pref.max > pref.min + flow::EPS {
                pref.max + share
            } else {
                pref.max
            }
        })
        .collect()
}

struct CaptionRef<'a> {
    element: &'a ElementNode<'a>,
    top: bool,
}

fn collect_captions<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
) -> Result<Vec<CaptionRef<'a>>, LayoutError> {
    let mut captions = Vec::new();
    for child in &element.children {
        let Node::Element(child) = child else {
            continue;
        };
        let used = resolve(child.style, inherited)?;
        if used.display != Display::TableCaption || used.position.is_out_of_flow() {
            continue;
        }
        captions.push(CaptionRef {
            element: child,
            top: caption_on_top(child.style)?,
        });
    }
    Ok(captions)
}

fn caption_on_top(style: &ComputedStyle) -> Result<bool, LayoutError> {
    let value = used::keyword_of(style, "caption-side", "top")?;
    match value.as_str() {
        "top" => Ok(true),
        "bottom" => Ok(false),
        _ => Err(LayoutError::unsupported("caption-side", &value)),
    }
}

fn caption_limits(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    fonts: &FontSet,
) -> Result<(f64, f64), LayoutError> {
    let mut min = 0.0_f64;
    let mut max = 0.0_f64;
    for caption in collect_captions(element, inherited)? {
        let used = resolve(caption.element.style, inherited)?;
        let extra = caption_chrome(&used);
        if let Some(content) = block::definite_content_width(&used, None) {
            let outer = content + extra;
            min = min.max(outer);
            max = max.max(outer);
        } else {
            let (content_min, content_max) =
                block::content_intrinsic(caption.element, fonts, inherited)?;
            min = min.max(content_min + extra);
            max = max.max(content_max + extra);
        }
    }
    Ok((min, max))
}

fn caption_chrome(used: &UsedStyle) -> f64 {
    used.border.horizontal()
        + used::padding_px(&used.padding.left, used.font_size, used.root_font_size, 0.0)
        + used::padding_px(
            &used.padding.right,
            used.font_size,
            used.root_font_size,
            0.0,
        )
}

fn lay_captions(
    env: &BoxEnv<'_>,
    captions: &[CaptionRef<'_>],
    target: f64,
) -> Result<(Vec<Fragment>, Vec<Fragment>), LayoutError> {
    let inherited = env.ctx.inherited.child(env.style);
    let mut top = Vec::new();
    let mut bottom = Vec::new();
    for caption in captions {
        let used = resolve(caption.element.style, &inherited)?;
        let content = (target - caption_chrome(&used)).max(0.0);
        let laid = block::layout_in_context(
            caption.element,
            env,
            &inherited,
            Role::Caption,
            Some(content),
            None,
        )?;
        if caption.top {
            top.push(laid.fragment);
        } else {
            bottom.push(laid.fragment);
        }
    }
    Ok((top, bottom))
}

struct RowPlace {
    group: Option<usize>,
    /// The row group element gathering rows, when there is one.
    group_node: Option<NodeSlot>,
    collapse: bool,
    /// Border sides declared on the row group being gathered.
    group_borders: Option<BorderSides>,
}

impl RowPlace {
    fn root() -> Self {
        Self {
            group: None,
            group_node: None,
            collapse: false,
            group_borders: None,
        }
    }
}

struct RowRef<'a> {
    index: usize,
    group: Option<usize>,
    group_node: Option<NodeSlot>,
    anonymous: bool,
    collapsed: bool,
    /// The row element; `None` when the row is generated by an anonymous wrapper.
    element: Option<&'a ElementNode<'a>>,
    inherited: Inherited,
    /// Border sides declared on the row element.
    borders: BorderSides,
    /// Border sides declared on the containing row group.
    group_borders: Option<BorderSides>,
    height: Specified,
    min_height: Specified,
    cells: Vec<CellRef<'a>>,
}

/// One cell with its resolved grid slot.
struct CellRef<'a> {
    /// Index in the row element's child list.
    index: usize,
    element: &'a ElementNode<'a>,
    /// First column the cell covers.
    column: usize,
    /// Columns covered by the cell (`colspan`, at least 1).
    colspan: usize,
    /// Rows covered by the cell (`rowspan` with `0` expanded, at least 1).
    rowspan: usize,
    /// Border sides declared on the cell.
    borders: BorderSides,
}

fn row_extent(row: &RowRef<'_>) -> usize {
    row.cells
        .iter()
        .map(|cell| cell.column + cell.colspan)
        .max()
        .unwrap_or(0)
}

fn column_count(rows: &[RowRef<'_>]) -> usize {
    rows.iter().map(row_extent).max().unwrap_or(0)
}

struct ColumnBox {
    width: Option<f64>,
    collapsed: bool,
    /// Border sides declared on the column element.
    borders: BorderSides,
}

struct ColumnGroup {
    start: usize,
    end: usize,
    width: f64,
    /// Border sides declared on the column group element.
    borders: BorderSides,
}

struct CollectedColumns {
    boxes: Vec<ColumnBox>,
    groups: Vec<ColumnGroup>,
}

fn apply_column_prefs(prefs: &mut [Pref], columns: &CollectedColumns) {
    for (index, column) in columns.boxes.iter().enumerate() {
        let Some(width) = column.width else {
            continue;
        };
        let Some(pref) = prefs.get_mut(index) else {
            continue;
        };
        pref.min = pref.min.max(width);
        pref.max = pref.max.max(width);
    }
    for group in &columns.groups {
        raise_group_min(prefs, group);
    }
}

fn raise_group_min(prefs: &mut [Pref], group: &ColumnGroup) {
    let Some(slice) = prefs.get_mut(group.start..group.end) else {
        return;
    };
    if slice.is_empty() {
        return;
    }
    let sum: f64 = slice.iter().map(|pref| pref.min).sum();
    if sum + flow::EPS >= group.width {
        return;
    }
    let share = (group.width - sum) / unit_px(slice.len());
    for pref in slice {
        pref.min += share;
        if pref.max < pref.min {
            pref.max = pref.min;
        }
    }
}

fn collect_columns(
    element: &ElementNode<'_>,
    inherited: &Inherited,
    basis: Option<f64>,
) -> Result<CollectedColumns, LayoutError> {
    let mut collected = CollectedColumns {
        boxes: Vec::new(),
        groups: Vec::new(),
    };
    for child in &element.children {
        let Node::Element(child) = child else {
            continue;
        };
        let used = resolve(child.style, inherited)?;
        if used.position.is_out_of_flow() || used.display == Display::None {
            continue;
        }
        match used.display {
            Display::TableColumn => {
                collected
                    .boxes
                    .push(column_box(child.style, &used, basis, false)?);
            }
            Display::TableColumnGroup => {
                push_column_group(child, &used, inherited, basis, &mut collected)?;
            }
            _ => {}
        }
    }
    Ok(collected)
}

fn push_column_group(
    group: &ElementNode<'_>,
    used: &UsedStyle,
    inherited: &Inherited,
    basis: Option<f64>,
    collected: &mut CollectedColumns,
) -> Result<(), LayoutError> {
    reject_column_box(used)?;
    let group_collapsed = visibility_collapsed(group.style)?;
    let group_borders = borders_of(group.style, used)?;
    let start = collected.boxes.len();
    let nested = inherited.child(used);
    let mut found = false;
    for child in &group.children {
        let Node::Element(child) = child else {
            continue;
        };
        let child_used = resolve(child.style, &nested)?;
        if child_used.position.is_out_of_flow() || child_used.display != Display::TableColumn {
            continue;
        }
        found = true;
        collected.boxes.push(column_box(
            child.style,
            &child_used,
            basis,
            group_collapsed,
        )?);
    }
    if !found {
        collected
            .boxes
            .push(column_box(group.style, used, basis, group_collapsed)?);
    }
    collected.groups.push(ColumnGroup {
        start,
        end: collected.boxes.len(),
        width: column_width(used, basis)?.unwrap_or(0.0),
        borders: group_borders,
    });
    Ok(())
}

fn column_box(
    style: &ComputedStyle,
    used: &UsedStyle,
    basis: Option<f64>,
    force_collapse: bool,
) -> Result<ColumnBox, LayoutError> {
    reject_column_box(used)?;
    Ok(ColumnBox {
        width: column_width(used, basis)?,
        collapsed: force_collapse || visibility_collapsed(style)?,
        borders: borders_of(style, used)?,
    })
}

fn reject_column_box(used: &UsedStyle) -> Result<(), LayoutError> {
    if used.float_side.is_some() {
        Err(LayoutError::unsupported("float", "table-column"))
    } else {
        Ok(())
    }
}

fn visibility_collapsed(style: &ComputedStyle) -> Result<bool, LayoutError> {
    Ok(used::keyword_of(style, "visibility", "visible")? == "collapse")
}

fn column_width(used: &UsedStyle, basis: Option<f64>) -> Result<Option<f64>, LayoutError> {
    if basis.is_none()
        && matches!(
            used.width,
            Specified::Length(LengthPercentage::Percentage(_))
        )
    {
        return Err(LayoutError::unsupported("width", "%"));
    }
    Ok(
        match resolve_specified(&used.width, used.font_size, used.root_font_size, basis) {
            SpecifiedPx::Px(px) => Some(px.max(0.0)),
            SpecifiedPx::Auto | SpecifiedPx::None => None,
        },
    )
}

fn collect_rows<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    place: &RowPlace,
    nested: bool,
) -> Result<Vec<RowRef<'a>>, LayoutError> {
    let mut rows = Vec::new();
    gather_rows(element, inherited, place, nested, &mut rows)?;
    resolve_grid(&mut rows);
    Ok(rows)
}

fn gather_rows<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    place: &RowPlace,
    nested: bool,
    rows: &mut Vec<RowRef<'a>>,
) -> Result<(), LayoutError> {
    let mut anon = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) if is_blank(text) => {}
            Node::Text(_) => return Err(LayoutError::unsupported("display", "table-text")),
            Node::Element(child) => {
                take_child(child, index, inherited, place, nested, rows, &mut anon)?;
            }
        }
    }
    push_anon(rows, &mut anon, 0, place, *inherited);
    Ok(())
}

fn take_child<'a>(
    child: &'a ElementNode<'a>,
    index: usize,
    inherited: &Inherited,
    place: &RowPlace,
    nested: bool,
    rows: &mut Vec<RowRef<'a>>,
    anon: &mut Vec<(usize, &'a ElementNode<'a>)>,
) -> Result<(), LayoutError> {
    let used = resolve(child.style, inherited)?;
    if used.display == Display::None || used.position.is_out_of_flow() {
        return Ok(());
    }
    match used.display {
        Display::None => Ok(()),
        Display::TableRow => {
            push_anon(rows, anon, index, place, *inherited);
            let next = inherited.child(&used);
            rows.push(RowRef {
                index,
                group: place.group,
                group_node: place.group_node,
                anonymous: false,
                collapsed: place.collapse || visibility_collapsed(child.style)?,
                element: Some(child),
                inherited: next,
                borders: borders_of(child.style, &used)?,
                group_borders: place.group_borders,
                height: used.height,
                min_height: used.min_height,
                cells: cells_of(child, &next)?,
            });
            Ok(())
        }
        Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
            if nested {
                return Err(LayoutError::unsupported("display", "table-row-group"));
            }
            push_anon(rows, anon, index, place, *inherited);
            let collapse = place.collapse || visibility_collapsed(child.style)?;
            let nested_place = RowPlace {
                group: Some(index),
                group_node: child.node,
                collapse,
                group_borders: Some(borders_of(child.style, &used)?),
            };
            gather_rows(child, &inherited.child(&used), &nested_place, true, rows)?;
            Ok(())
        }
        Display::TableCaption => {
            if nested {
                Err(LayoutError::unsupported("display", "table-caption"))
            } else {
                Ok(())
            }
        }
        Display::TableColumn | Display::TableColumnGroup => {
            if nested {
                Err(LayoutError::unsupported("display", "table-column"))
            } else {
                Ok(())
            }
        }
        _ => {
            anon.push((index, child));
            Ok(())
        }
    }
}

fn cells_of<'a>(
    row: &'a ElementNode<'a>,
    inherited: &Inherited,
) -> Result<Vec<CellRef<'a>>, LayoutError> {
    let mut cells = Vec::new();
    for (index, child) in row.children.iter().enumerate() {
        match child {
            Node::Text(text) if is_blank(text) => {}
            Node::Text(_) => return Err(LayoutError::unsupported("display", "table-text")),
            Node::Element(child) => {
                let used = resolve(child.style, inherited)?;
                if used.position.is_out_of_flow() {
                    continue;
                }
                match used.display {
                    Display::None => {}
                    Display::TableCaption
                    | Display::TableColumn
                    | Display::TableColumnGroup
                    | Display::TableRow
                    | Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup => {
                        return Err(LayoutError::unsupported("display", "table-internal"));
                    }
                    _ => {
                        let (colspan, rowspan) = cell_span(child.style);
                        cells.push(CellRef {
                            index,
                            element: child,
                            column: 0,
                            colspan,
                            rowspan,
                            borders: borders_of(child.style, &used)?,
                        });
                    }
                }
            }
        }
    }
    Ok(cells)
}

/// Reads the `colspan`/`rowspan` hint pair from a cell's computed style.
///
/// WHATWG HTML §4.9.11: `colspan` defaults to `1` and clamps to `1..=1000`;
/// `rowspan` defaults to `1`, clamps to `0..=65534`, and `0` means the rest of
/// the row group. Invalid values fall back to the default instead of failing
/// layout, matching the attribute's error handling.
fn cell_span(style: &ComputedStyle) -> (usize, usize) {
    let colspan = integer_hint(style, COLSPAN_PROPERTY).map_or(1, |value| {
        usize::try_from(value.clamp(1, MAX_COLSPAN)).unwrap_or(1)
    });
    let rowspan = integer_hint(style, ROWSPAN_PROPERTY).map_or(1, |value| {
        if value < 0 {
            1
        } else {
            usize::try_from(value.clamp(0, MAX_ROWSPAN)).unwrap_or(1)
        }
    });
    (colspan, rowspan)
}

/// Parses one `<integer>` custom property value.
///
/// Returns `None` for a missing value, a number token without the CSS
/// `"integer"` type flag (CSS Syntax 3 §4.3.3), or any other token sequence.
fn integer_hint(style: &ComputedStyle, property: &str) -> Option<i64> {
    let tokens = style.custom(property)?;
    let mut value = None;
    for token in tokens {
        match token {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Number { int_value, .. }) => {
                if value.is_some() {
                    return None;
                }
                value = Some((*int_value)?);
            }
            _ => return None,
        }
    }
    value
}

/// Assigns each cell its grid column and effective rowspan.
///
/// Cells fill the first free slot left to right; slots covered by an earlier
/// rowspan are skipped (WHATWG HTML §4.9.11.1 table processing model). The
/// grid is resolved once over the flattened row list so `rowspan: 0` can reach
/// the end of the cell's row group.
fn resolve_grid(rows: &mut [RowRef<'_>]) {
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); rows.len()];
    for row_index in 0..rows.len() {
        let mut cursor = 0;
        for cell_index in 0..rows[row_index].cells.len() {
            while occupied[row_index].get(cursor).copied().unwrap_or(false) {
                cursor += 1;
            }
            let colspan = rows[row_index].cells[cell_index].colspan;
            let rowspan = rows[row_index].cells[cell_index].rowspan;
            let span = resolve_rowspan(rows, row_index, rowspan);
            rows[row_index].cells[cell_index].column = cursor;
            rows[row_index].cells[cell_index].rowspan = span;
            for slots in &mut occupied[row_index..row_index + span] {
                if slots.len() < cursor + colspan {
                    slots.resize(cursor + colspan, false);
                }
                for slot in &mut slots[cursor..cursor + colspan] {
                    *slot = true;
                }
            }
            cursor += colspan;
        }
    }
}

/// Expands `rowspan: 0` to the rest of the cell's row group and clamps the
/// span to the rows that exist.
fn resolve_rowspan(rows: &[RowRef<'_>], row_index: usize, rowspan: usize) -> usize {
    let remaining = rows.len() - row_index;
    if rowspan == 0 {
        let group = rows[row_index].group;
        let mut end = row_index;
        while end + 1 < rows.len() && rows[end + 1].group == group {
            end += 1;
        }
        return end - row_index + 1;
    }
    rowspan.min(remaining)
}

fn push_anon<'a>(
    rows: &mut Vec<RowRef<'a>>,
    cells: &mut Vec<(usize, &'a ElementNode<'a>)>,
    index: usize,
    place: &RowPlace,
    inherited: Inherited,
) {
    if cells.is_empty() {
        return;
    }
    let cells = std::mem::take(cells)
        .into_iter()
        .map(|(index, element)| {
            let (colspan, rowspan) = cell_span(element.style);
            CellRef {
                index,
                element,
                column: 0,
                colspan,
                rowspan,
                // Anonymous table boxes have no border of their own (§17.2.1).
                borders: BorderSides::default(),
            }
        })
        .collect();
    rows.push(RowRef {
        index,
        group: place.group,
        group_node: place.group_node,
        anonymous: true,
        collapsed: place.collapse,
        element: None,
        inherited,
        borders: BorderSides::default(),
        group_borders: place.group_borders,
        height: Specified::Auto,
        min_height: Specified::Auto,
        cells,
    });
}

fn is_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

fn width_is_definite(style: &UsedStyle, ctx: &BlockContext<'_>) -> bool {
    matches!(
        resolve_specified(
            &style.width,
            style.font_size,
            style.root_font_size,
            Some(ctx.constraint.percentage_inline_basis),
        ),
        SpecifiedPx::Px(_)
    )
}

/// The table's definite border-box width, when `width` is a length.
fn definite_width(style: &UsedStyle, ctx: &BlockContext<'_>) -> Option<f64> {
    resolve_specified(
        &style.width,
        style.font_size,
        style.root_font_size,
        Some(ctx.constraint.percentage_inline_basis),
    )
    .px()
    .map(|width| width.max(0.0))
}

/// The table's border model (CSS 2.2 §17.6).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BorderModel {
    Separate,
    Collapse,
}

fn border_mode(style: &ComputedStyle) -> Result<BorderModel, LayoutError> {
    let value = used::keyword_of(style, "border-collapse", "separate")?;
    match value.as_str() {
        "separate" => Ok(BorderModel::Separate),
        "collapse" => Ok(BorderModel::Collapse),
        _ => Err(LayoutError::unsupported("border-collapse", &value)),
    }
}

fn spacing(style: &ComputedStyle, font: f64, root: f64) -> Result<(f64, f64), LayoutError> {
    let Some(value) = style.get("border-spacing") else {
        // CSS 2.2 §17.6.1. The HTML table gutter comes from the UA stylesheet.
        return Ok((0.0, 0.0));
    };
    match value {
        PropertyValue::LengthPercentage(length) => {
            let px = length_px(style, length, font, root)?;
            Ok((px, px))
        }
        PropertyValue::Number(number) if number.is_finite() && *number >= 0.0 => {
            Ok((*number, *number))
        }
        PropertyValue::Tokens(tokens) => spacing_tokens(style, tokens, font, root),
        other => Err(LayoutError::unsupported(
            "border-spacing",
            &other.serialize(),
        )),
    }
}

fn spacing_tokens(
    style: &ComputedStyle,
    tokens: &[ComponentValue],
    font: f64,
    root: f64,
) -> Result<(f64, f64), LayoutError> {
    let mut lengths = Vec::new();
    for value in tokens {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            continue;
        }
        lengths.push(token_length(style, value, font, root)?);
    }
    match lengths.as_slice() {
        [axis] => Ok((*axis, *axis)),
        [inline, block] => Ok((*inline, *block)),
        _ => Err(LayoutError::unsupported("border-spacing", "value")),
    }
}

fn token_length(
    style: &ComputedStyle,
    value: &ComponentValue,
    font: f64,
    root: f64,
) -> Result<f64, LayoutError> {
    match value {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let unit = LengthUnit::from_ident(unit)
                .ok_or_else(|| LayoutError::unsupported("border-spacing", unit))?;
            length_px(style, &LengthPercentage::Length(*value, unit), font, root)
        }
        ComponentValue::PreservedToken(Token::Number { value, .. })
            if value.abs() <= f64::EPSILON =>
        {
            Ok(0.0)
        }
        _ => Err(LayoutError::unsupported("border-spacing", "value")),
    }
}

fn length_px(
    style: &ComputedStyle,
    length: &LengthPercentage,
    font: f64,
    root: f64,
) -> Result<f64, LayoutError> {
    if matches!(length, LengthPercentage::Percentage(_)) {
        return Err(LayoutError::unsupported("border-spacing", "%"));
    }
    Ok(used::resolve_length_for(style, length, font, root, None)
        .unwrap_or(0.0)
        .max(0.0))
}

fn reject_cell(used: &UsedStyle) -> Result<(), LayoutError> {
    if used.float_side.is_some() {
        return Err(LayoutError::unsupported("float", "table-cell"));
    }
    let auto = [
        &used.margin.top,
        &used.margin.right,
        &used.margin.bottom,
        &used.margin.left,
    ]
    .into_iter()
    .any(|margin| matches!(margin, crate::used::Specified::Auto));
    if auto {
        Err(LayoutError::unsupported("margin", "auto"))
    } else {
        Ok(())
    }
}

fn box_extra(used: &UsedStyle, basis: f64) -> f64 {
    margin_sum(used, false, basis) + edge_sum(used, basis)
}

fn padding_inline(used: &UsedStyle, basis: f64) -> f64 {
    used::padding_px(
        &used.padding.left,
        used.font_size,
        used.root_font_size,
        basis,
    ) + used::padding_px(
        &used.padding.right,
        used.font_size,
        used.root_font_size,
        basis,
    )
}

fn edge_sum(used: &UsedStyle, basis: f64) -> f64 {
    used.border.horizontal()
        + used::padding_px(
            &used.padding.left,
            used.font_size,
            used.root_font_size,
            basis,
        )
        + used::padding_px(
            &used.padding.right,
            used.font_size,
            used.root_font_size,
            basis,
        )
}

fn margin_sum(used: &UsedStyle, vertical: bool, basis: f64) -> f64 {
    margin_one(used, vertical, true, basis) + margin_one(used, vertical, false, basis)
}

fn margin_one(used: &UsedStyle, vertical: bool, start: bool, basis: f64) -> f64 {
    let spec = match (vertical, start) {
        (false, true) => &used.margin.left,
        (false, false) => &used.margin.right,
        (true, true) => &used.margin.top,
        (true, false) => &used.margin.bottom,
    };
    used::margin_px(spec, used.font_size, used.root_font_size, basis).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Collapsing borders (CSS 2.2 §17.6.2 and §17.6.2.1)
// ---------------------------------------------------------------------------

/// One declared border side: its used width and style class.
#[derive(Clone, Copy, Debug)]
struct BorderValue {
    width: f64,
    class: StyleClass,
}

impl BorderValue {
    fn none() -> Self {
        Self {
            width: 0.0,
            class: StyleClass::None,
        }
    }
}

impl Default for BorderValue {
    fn default() -> Self {
        Self::none()
    }
}

/// Border style classes, ordered by the conflict-resolution preference of
/// CSS 2.2 §17.6.2.1 (higher wins): double, solid, dashed, dotted, ridge,
/// outset, groove, inset. `none` and `hidden` are handled separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum StyleClass {
    Inset,
    Groove,
    Outset,
    Ridge,
    Dotted,
    Dashed,
    Solid,
    Double,
    None,
    Hidden,
}

/// The four declared border sides of one table element.
#[derive(Clone, Copy, Debug, Default)]
struct BorderSides {
    top: BorderValue,
    right: BorderValue,
    bottom: BorderValue,
    left: BorderValue,
}

/// Inner half of each collapsed border around one cell or box edge.
#[derive(Clone, Copy, Debug, Default)]
struct HalfEdges {
    top: f64,
    right: f64,
    bottom: f64,
    left: f64,
}

impl HalfEdges {
    fn horizontal(self) -> f64 {
        self.left + self.right
    }
}

/// Which element declared a border candidate. Higher wins after width and
/// style (CSS 2.2 §17.6.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    Table,
    ColumnGroup,
    Column,
    RowGroup,
    Row,
    Cell,
}

struct Candidate {
    value: BorderValue,
    origin: Origin,
    /// Tie-break: the leftmost column for a vertical border, or the topmost row
    /// and then the leftmost column for a horizontal border.
    position: usize,
}

/// Chooses the winning border at one grid edge (CSS 2.2 §17.6.2.1).
///
/// `hidden` suppresses every conflicting border. Otherwise the wider border
/// wins, then the more preferred style, then the higher-precedence element,
/// then the candidate furthest left or top.
fn pick_border(candidates: &[Candidate]) -> BorderValue {
    if candidates
        .iter()
        .any(|candidate| candidate.value.class == StyleClass::Hidden)
    {
        return BorderValue {
            width: 0.0,
            class: StyleClass::Hidden,
        };
    }
    let mut best: Option<&Candidate> = None;
    for candidate in candidates {
        if candidate.value.class == StyleClass::None {
            continue;
        }
        best = Some(match best {
            Some(current) if !beats(candidate, current) => current,
            _ => candidate,
        });
    }
    best.map_or_else(BorderValue::none, |candidate| candidate.value)
}

fn beats(candidate: &Candidate, current: &Candidate) -> bool {
    if candidate.value.width > current.value.width + flow::EPS {
        return true;
    }
    if current.value.width > candidate.value.width + flow::EPS {
        return false;
    }
    if candidate.value.class != current.value.class {
        return candidate.value.class > current.value.class;
    }
    if candidate.origin != current.origin {
        return candidate.origin > current.origin;
    }
    candidate.position < current.position
}

/// Reads the four declared border sides of an element.
fn borders_of(style: &ComputedStyle, used: &UsedStyle) -> Result<BorderSides, LayoutError> {
    Ok(BorderSides {
        top: border_value(style, "top", used.border.top)?,
        right: border_value(style, "right", used.border.right)?,
        bottom: border_value(style, "bottom", used.border.bottom)?,
        left: border_value(style, "left", used.border.left)?,
    })
}

fn border_value(style: &ComputedStyle, side: &str, width: f64) -> Result<BorderValue, LayoutError> {
    let property = format!("border-{side}-style");
    let keyword = used::keyword_of(style, &property, "none")?;
    let class = match keyword.as_str() {
        "none" => StyleClass::None,
        "hidden" => StyleClass::Hidden,
        "dotted" => StyleClass::Dotted,
        "dashed" => StyleClass::Dashed,
        "solid" => StyleClass::Solid,
        "double" => StyleClass::Double,
        "groove" => StyleClass::Groove,
        "ridge" => StyleClass::Ridge,
        "inset" => StyleClass::Inset,
        "outset" => StyleClass::Outset,
        _ => return Err(LayoutError::unsupported(&property, &keyword)),
    };
    Ok(match class {
        StyleClass::None | StyleClass::Hidden => BorderValue { width: 0.0, class },
        _ => BorderValue { width, class },
    })
}

/// Inner half widths of the collapsed borders at every grid edge.
struct CollapseBorders {
    /// `vertical[row][boundary]`, half the winning border width.
    vertical: Vec<Vec<f64>>,
    /// `horizontal[boundary][column]`, half the winning border width.
    horizontal: Vec<Vec<f64>>,
    columns: usize,
    rows: usize,
    rtl: bool,
}

impl CollapseBorders {
    /// The inner half of each collapsed border around `cell`, which starts at
    /// `row`. A spanning cell uses the widest half over the edges it covers.
    fn cell_edges(&self, row: usize, cell: &CellRef<'_>) -> HalfEdges {
        if self.rows == 0 || self.columns == 0 {
            return HalfEdges::default();
        }
        let end_row = (row + cell.rowspan).clamp(row, self.rows);
        let start_column = cell.column.min(self.columns);
        let end_column = (cell.column + cell.colspan).min(self.columns);
        let mut start = 0.0_f64;
        let mut end = 0.0_f64;
        for boundary in row..end_row.max(row + 1).min(self.rows) {
            start = start.max(self.vertical[boundary][start_column]);
            end = end.max(self.vertical[boundary][end_column]);
        }
        let (left, right) = if self.rtl { (end, start) } else { (start, end) };
        let mut top = 0.0_f64;
        let mut bottom = 0.0_f64;
        for column in start_column..end_column {
            top = top.max(self.horizontal[row][column]);
            bottom = bottom.max(self.horizontal[end_row][column]);
        }
        HalfEdges {
            top,
            right,
            bottom,
            left,
        }
    }
}

/// Resolves the collapsed border choices at every grid edge.
fn collapse_borders(
    rows: &[RowRef<'_>],
    columns: &CollectedColumns,
    table: BorderSides,
    count: usize,
    rtl: bool,
) -> CollapseBorders {
    let row_count = rows.len();
    let mut vertical = vec![vec![0.0_f64; count + 1]; row_count];
    for (row_index, row) in rows.iter().enumerate() {
        for (boundary, slot) in vertical[row_index].iter_mut().enumerate() {
            *slot = vertical_half(row, row_index, columns, table, boundary, count, rtl);
        }
    }
    let groups = row_group_spans(rows);
    let mut horizontal = vec![vec![0.0_f64; count]; row_count + 1];
    for (boundary, slots) in horizontal.iter_mut().enumerate() {
        for (column, slot) in slots.iter_mut().enumerate() {
            *slot = horizontal_half(rows, columns, table, &groups, boundary, column, count);
        }
    }
    CollapseBorders {
        vertical,
        horizontal,
        columns: count,
        rows: row_count,
        rtl,
    }
}

const fn inline_start_border(sides: BorderSides, rtl: bool) -> BorderValue {
    if rtl { sides.right } else { sides.left }
}

const fn inline_end_border(sides: BorderSides, rtl: bool) -> BorderValue {
    if rtl { sides.left } else { sides.right }
}

/// Half of the winning border at one vertical grid line of one row.
fn vertical_half(
    row: &RowRef<'_>,
    row_index: usize,
    columns: &CollectedColumns,
    table: BorderSides,
    boundary: usize,
    count: usize,
    rtl: bool,
) -> f64 {
    let mut candidates = Vec::new();
    if boundary == 0 {
        push_candidate(
            &mut candidates,
            inline_start_border(table, rtl),
            Origin::Table,
            0,
        );
        push_candidate(
            &mut candidates,
            inline_start_border(row.borders, rtl),
            Origin::Row,
            row_index,
        );
        if let Some(group) = row.group_borders {
            push_candidate(
                &mut candidates,
                inline_start_border(group, rtl),
                Origin::RowGroup,
                row_index,
            );
        }
    }
    if boundary == count {
        push_candidate(
            &mut candidates,
            inline_end_border(table, rtl),
            Origin::Table,
            count,
        );
        push_candidate(
            &mut candidates,
            inline_end_border(row.borders, rtl),
            Origin::Row,
            row_index,
        );
        if let Some(group) = row.group_borders {
            push_candidate(
                &mut candidates,
                inline_end_border(group, rtl),
                Origin::RowGroup,
                row_index,
            );
        }
    }
    if boundary < columns.boxes.len() {
        push_candidate(
            &mut candidates,
            inline_start_border(columns.boxes[boundary].borders, rtl),
            Origin::Column,
            boundary,
        );
    }
    if boundary > 0 && boundary - 1 < columns.boxes.len() {
        push_candidate(
            &mut candidates,
            inline_end_border(columns.boxes[boundary - 1].borders, rtl),
            Origin::Column,
            boundary - 1,
        );
    }
    for group in &columns.groups {
        if boundary == group.start {
            push_candidate(
                &mut candidates,
                inline_start_border(group.borders, rtl),
                Origin::ColumnGroup,
                group.start,
            );
        }
        if boundary == group.end {
            push_candidate(
                &mut candidates,
                inline_end_border(group.borders, rtl),
                Origin::ColumnGroup,
                group.start,
            );
        }
    }
    for cell in &row.cells {
        if cell.column == boundary {
            push_candidate(
                &mut candidates,
                inline_start_border(cell.borders, rtl),
                Origin::Cell,
                cell.column,
            );
        }
        if cell.column + cell.colspan == boundary {
            push_candidate(
                &mut candidates,
                inline_end_border(cell.borders, rtl),
                Origin::Cell,
                cell.column,
            );
        }
    }
    pick_border(&candidates).width / 2.0
}

/// Half of the winning border at one horizontal grid line of one column.
fn horizontal_half(
    rows: &[RowRef<'_>],
    columns: &CollectedColumns,
    table: BorderSides,
    groups: &[(usize, usize, BorderSides)],
    boundary: usize,
    column: usize,
    count: usize,
) -> f64 {
    let row_count = rows.len();
    let mut candidates = Vec::new();
    if boundary == 0 {
        push_candidate(&mut candidates, table.top, Origin::Table, 0);
    }
    if boundary == row_count {
        push_candidate(&mut candidates, table.bottom, Origin::Table, row_count);
    }
    if column < columns.boxes.len() {
        if boundary == 0 {
            push_candidate(
                &mut candidates,
                columns.boxes[column].borders.top,
                Origin::Column,
                column,
            );
        }
        if boundary == row_count {
            push_candidate(
                &mut candidates,
                columns.boxes[column].borders.bottom,
                Origin::Column,
                column,
            );
        }
    }
    for group in &columns.groups {
        if column >= group.start && column < group.end {
            if boundary == 0 {
                push_candidate(
                    &mut candidates,
                    group.borders.top,
                    Origin::ColumnGroup,
                    group.start,
                );
            }
            if boundary == row_count {
                push_candidate(
                    &mut candidates,
                    group.borders.bottom,
                    Origin::ColumnGroup,
                    group.start,
                );
            }
        }
    }
    if boundary > 0 {
        push_candidate(
            &mut candidates,
            rows[boundary - 1].borders.bottom,
            Origin::Row,
            boundary - 1,
        );
    }
    if boundary < row_count {
        push_candidate(
            &mut candidates,
            rows[boundary].borders.top,
            Origin::Row,
            boundary,
        );
    }
    for (start, end, borders) in groups {
        if boundary == *start {
            push_candidate(&mut candidates, borders.top, Origin::RowGroup, *start);
        }
        if boundary == *end {
            push_candidate(&mut candidates, borders.bottom, Origin::RowGroup, *start);
        }
    }
    for (row_index, row) in rows.iter().enumerate() {
        // Topmost cell wins a horizontal tie, then the leftmost
        // (CSS 2.2 §17.6.2.1), so the row precedes the column in the key.
        let position = row_index * (count + 1);
        for cell in &row.cells {
            if column < cell.column || column >= cell.column + cell.colspan {
                continue;
            }
            let cell_position = position + cell.column;
            if row_index == boundary {
                push_candidate(
                    &mut candidates,
                    cell.borders.top,
                    Origin::Cell,
                    cell_position,
                );
            }
            if (row_index + cell.rowspan).min(row_count) == boundary {
                push_candidate(
                    &mut candidates,
                    cell.borders.bottom,
                    Origin::Cell,
                    cell_position,
                );
            }
        }
    }
    pick_border(&candidates).width / 2.0
}

fn push_candidate(
    candidates: &mut Vec<Candidate>,
    value: BorderValue,
    origin: Origin,
    position: usize,
) {
    candidates.push(Candidate {
        value,
        origin,
        position,
    });
}

/// Contiguous row-group runs as `(start, end, borders)`.
fn row_group_spans(rows: &[RowRef<'_>]) -> Vec<(usize, usize, BorderSides)> {
    let mut spans = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let group = rows[index].group;
        let borders = rows[index].group_borders;
        let (Some(_), Some(borders)) = (group, borders) else {
            index += 1;
            continue;
        };
        let start = index;
        while index < rows.len() && rows[index].group == group {
            index += 1;
        }
        spans.push((start, index, borders));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::{
        BorderValue, COLSPAN_PROPERTY, Candidate, Origin, ROWSPAN_PROPERTY, StyleClass, beats,
        cell_span, pick_border,
    };
    use ae_css::parse_component_values_str;
    use ae_style::computed::ComputedStyle;

    fn style(property: &str, value: &str) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        style
            .custom_properties
            .insert(property.to_owned(), parse_component_values_str(value));
        style
    }

    fn candidate(width: f64, class: StyleClass, origin: Origin, position: usize) -> Candidate {
        Candidate {
            value: BorderValue { width, class },
            origin,
            position,
        }
    }

    #[test]
    fn span_defaults_to_one_when_absent() {
        assert_eq!(cell_span(&ComputedStyle::default()), (1, 1));
    }

    #[test]
    fn span_reads_integer_custom_properties() {
        let mut style = ComputedStyle::default();
        style.custom_properties.insert(
            COLSPAN_PROPERTY.to_owned(),
            parse_component_values_str(" 3 "),
        );
        style
            .custom_properties
            .insert(ROWSPAN_PROPERTY.to_owned(), parse_component_values_str("2"));
        assert_eq!(cell_span(&style), (3, 2));
    }

    #[test]
    fn colspan_clamps_and_rejects_invalid_values() {
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "0")).0, 1);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "1500")).0, 1000);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "-3")).0, 1);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "2.5")).0, 1);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "2 3")).0, 1);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "wide")).0, 1);
        assert_eq!(cell_span(&style(COLSPAN_PROPERTY, "calc(1 + 1)")).0, 1);
    }

    #[test]
    fn rowspan_allows_zero_and_clamps() {
        assert_eq!(cell_span(&style(ROWSPAN_PROPERTY, "0")).1, 0);
        assert_eq!(cell_span(&style(ROWSPAN_PROPERTY, "70000")).1, 65_534);
        assert_eq!(cell_span(&style(ROWSPAN_PROPERTY, "-1")).1, 1);
        assert_eq!(cell_span(&style(ROWSPAN_PROPERTY, "1.5")).1, 1);
    }

    #[test]
    fn hidden_border_suppresses_every_conflict() {
        let candidates = [
            candidate(0.0, StyleClass::Hidden, Origin::Table, 0),
            candidate(10.0, StyleClass::Solid, Origin::Cell, 0),
        ];
        let border = pick_border(&candidates);
        assert_eq!(border.width, 0.0);
        assert_eq!(border.class, StyleClass::Hidden);
    }

    #[test]
    fn wider_border_wins_before_style() {
        let candidates = [
            candidate(2.0, StyleClass::Double, Origin::Cell, 0),
            candidate(6.0, StyleClass::Inset, Origin::Table, 0),
        ];
        let border = pick_border(&candidates);
        assert_eq!(border.width, 6.0);
        assert_eq!(border.class, StyleClass::Inset);
    }

    #[test]
    fn style_preference_breaks_equal_width_ties() {
        let candidates = [
            candidate(4.0, StyleClass::Solid, Origin::Cell, 0),
            candidate(4.0, StyleClass::Double, Origin::Cell, 1),
        ];
        assert_eq!(pick_border(&candidates).class, StyleClass::Double);
        let candidates = [
            candidate(4.0, StyleClass::Dotted, Origin::Cell, 0),
            candidate(4.0, StyleClass::Dashed, Origin::Cell, 1),
        ];
        assert_eq!(pick_border(&candidates).class, StyleClass::Dashed);
    }

    #[test]
    fn element_precedence_breaks_equal_style_ties() {
        for (winner, loser) in [
            (Origin::Cell, Origin::Row),
            (Origin::Row, Origin::RowGroup),
            (Origin::RowGroup, Origin::Column),
            (Origin::Column, Origin::ColumnGroup),
            (Origin::ColumnGroup, Origin::Table),
        ] {
            let high = candidate(4.0, StyleClass::Solid, winner, 5);
            let low = candidate(4.0, StyleClass::Solid, loser, 0);
            assert!(beats(&high, &low));
            assert!(!beats(&low, &high));
        }
    }

    #[test]
    fn leftmost_candidate_wins_the_final_tie() {
        let left = candidate(4.0, StyleClass::Solid, Origin::Cell, 1);
        let right = candidate(4.0, StyleClass::Solid, Origin::Cell, 3);
        assert!(beats(&left, &right));
        assert!(!beats(&right, &left));
        // Width still outranks the position tie-break.
        let wider = candidate(5.0, StyleClass::Solid, Origin::Cell, 3);
        assert!(beats(&wider, &left));
    }
}
