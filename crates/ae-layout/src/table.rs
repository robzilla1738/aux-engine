//! Fixed and auto table layout for a row and cell grid.
//!
//! Spec: CSS 2.2 §17.3 (columns), §17.4 (captions), §17.5.2, and §17.6.1.
//! Only `border-collapse: separate` is implemented. Each column box is one
//! column. A definite column width sets that column in fixed layout and is a
//! minimum in automatic layout. `visibility: collapse` removes a column or
//! row after those widths are solved: the table shrinks by that track, and
//! the other tracks keep their sizes. Captions are block boxes outside the
//! table grid border. Cells are monolithic.

use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};
use ae_text::FontSet;

use crate::block::{self, BlockContext, BoxEnv, BoxMetrics, FlowState, LaidBox};
use crate::error::LayoutError;
use crate::flow::{self, shift_fragment, unit_px};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    self, Display, Inherited, Role, Specified, SpecifiedPx, UsedStyle, resolve, resolve_specified,
};

pub(crate) fn assign_auto_width(
    element: &ElementNode<'_>,
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    metrics: &mut BoxMetrics,
) -> Result<(), LayoutError> {
    require_separate(element.style)?;
    if width_is_definite(style, ctx) {
        return Ok(());
    }
    let inherited = ctx.inherited.child(style);
    let rows = collect_rows(element, &inherited, &RowPlace::root(), false)?;
    let (gap_x, _) = spacing(element.style, style.font_size, style.root_font_size)?;
    let declared = collect_columns(element, &inherited, None)?;
    let count = column_count(&rows).max(declared.boxes.len());
    let extra = style.border.horizontal() + metrics.padding.horizontal();
    let (cap_min, cap_max) = caption_limits(element, &inherited, ctx.fonts)?;
    let content = if count == 0 && cap_max <= flow::EPS {
        0.0
    } else {
        let (mut min, mut max) = if count == 0 {
            (0.0, 0.0)
        } else {
            let mut prefs = column_prefs(&rows, count, None, ctx.fonts)?;
            apply_column_prefs(&mut prefs, &declared);
            let gaps = gap_x * unit_px(count + 1);
            (
                prefs.iter().map(|pref| pref.min).sum::<f64>() + gaps,
                prefs.iter().map(|pref| pref.max).sum::<f64>() + gaps,
            )
        };
        min = min.max(cap_min);
        max = max.max(cap_max);
        let available = (ctx.constraint.available_inline
            - metrics.solved.margin_left
            - metrics.solved.margin_right
            - extra)
            .max(0.0);
        available.clamp(min, max.max(min))
    };
    metrics.solved.content = content;
    metrics.solved.border_box = content + extra;
    Ok(())
}

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    require_separate(element.style)?;
    let font = env.style.font_size;
    let root = env.style.root_font_size;
    let (gap_x, gap_y) = spacing(element.style, font, root)?;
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
        },
        state,
    )
}

struct ColumnLayout {
    widths: Vec<f64>,
    collapsed: Vec<bool>,
    removed: f64,
}

struct TableGrid {
    columns: Vec<f64>,
    collapsed: Vec<bool>,
    removed: f64,
    gap_x: f64,
    gap_y: f64,
}

fn column_widths(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    gap_x: f64,
) -> Result<ColumnLayout, LayoutError> {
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
    if count == 0 {
        return Ok(ColumnLayout {
            widths: Vec::new(),
            collapsed: Vec::new(),
            removed: 0.0,
        });
    }
    let target = (content - gap_x * unit_px(count + 1)).max(0.0);
    let widths = if fixed {
        fixed_columns(rows.first(), &declared, count, target, basis)?
    } else {
        let mut prefs = column_prefs(rows, count, basis, env.ctx.fonts)?;
        apply_column_prefs(&mut prefs, &declared);
        distribute_auto(&prefs, target)
    };
    Ok(collapse_columns(widths, &declared.boxes))
}

fn collapse_columns(mut widths: Vec<f64>, boxes: &[ColumnBox]) -> ColumnLayout {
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
    }
}

fn row_column_count(rows: &[RowRef<'_>], first_only: bool) -> usize {
    if first_only {
        return rows.first().map_or(0, |row| row.cells.len());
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
    let origin_x = env.style.border.left + env.metrics.padding.left;
    let origin_y = state.cursor;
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
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    let border_box = (env.metrics.solved.border_box - grid.removed).max(0.0);
    let (top_caps, bottom_caps) = lay_captions(env, captions, border_box)?;
    let top_h: f64 = top_caps.iter().map(|caption| caption.rect.height).sum();
    let bottom_h: f64 = bottom_caps.iter().map(|caption| caption.rect.height).sum();
    let mut y = origin_y + top_h + if rows.is_empty() { 0.0 } else { grid.gap_y };
    for (index, row) in rows.iter().enumerate() {
        if row.collapsed {
            y += grid.gap_y;
            continue;
        }
        let height = heights[index] + share;
        let mut row_box = Fragment::new(
            FragmentKind::TableRow,
            PhysicalRect::new(origin_x, y, content, height),
        );
        pack_cells(
            row,
            &mut laid_rows[index],
            &Pack {
                columns: &grid.columns,
                origin_x,
                y,
                gap_x: grid.gap_x,
                share,
            },
            &mut row_box,
            &mut containers,
        );
        if !row.anonymous {
            let mut path = Vec::new();
            if let Some(group) = row.group {
                path.push(group);
            }
            path.push(row.index);
            state.record_row_bound(path, row_box.rect);
        }
        fragments.push(row_box);
        y += height + grid.gap_y;
    }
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
    let mut y_bottom =
        origin_y + top_h + grid_height + env.metrics.padding.bottom + env.style.border.bottom;
    for caption in bottom_caps {
        let mut caption = caption;
        shift_fragment(&mut caption, 0.0, y_bottom);
        y_bottom += caption.rect.height;
        children.push(caption);
    }
    state.children = children;
    state.containers = containers;
    state.cursor = origin_y + top_h + grid_height + bottom_h;
    state.pending = flow::Collapse::zero();
    state.placed_in_flow = !rows.is_empty() || !captions.is_empty();
    state.collapsed_inline = grid.removed;
    Ok(())
}

fn measure_rows(
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    grid: &TableGrid,
) -> Result<(Vec<Vec<PlacedCell>>, Vec<f64>), LayoutError> {
    let mut laid_rows = Vec::new();
    let mut heights = Vec::new();
    for row in rows {
        if row.collapsed {
            laid_rows.push(Vec::new());
            heights.push(0.0);
            continue;
        }
        let (cells, height) = lay_row(env, row, &grid.columns, &grid.collapsed)?;
        laid_rows.push(cells);
        heights.push(height);
    }
    Ok((laid_rows, heights))
}

struct PlacedCell {
    laid: LaidBox,
    margin_left: f64,
    margin_top: f64,
    index: usize,
    column: usize,
}

fn lay_row(
    env: &BoxEnv<'_>,
    row: &RowRef<'_>,
    columns: &[f64],
    collapsed: &[bool],
) -> Result<(Vec<PlacedCell>, f64), LayoutError> {
    let mut cells = Vec::new();
    let mut height = 0.0_f64;
    for (column, (index, element)) in row.cells.iter().enumerate() {
        if column >= columns.len() || collapsed.get(column) == Some(&true) {
            continue;
        }
        let used = resolve(element.style, &row.inherited)?;
        reject_cell(&used)?;
        let basis = env.metrics.solved.content;
        let content = (columns[column] - box_extra(&used, basis)).max(0.0);
        let laid = block::layout_in_context(
            element,
            env,
            &row.inherited,
            Role::TableCell,
            Some(content),
            None,
        )?;
        let margin_top = margin_one(&used, true, true, basis);
        height = height.max(laid.fragment.rect.height + margin_sum(&used, true, basis));
        cells.push(PlacedCell {
            laid,
            margin_left: margin_one(&used, false, true, basis),
            margin_top,
            index: *index,
            column,
        });
    }
    Ok((cells, height))
}

struct Pack<'a> {
    columns: &'a [f64],
    origin_x: f64,
    y: f64,
    gap_x: f64,
    share: f64,
}

fn pack_cells(
    row: &RowRef<'_>,
    cells: &mut Vec<PlacedCell>,
    pack: &Pack<'_>,
    row_box: &mut Fragment,
    containers: &mut Vec<LaidQueryContainer>,
) {
    let mut pending = std::mem::take(cells);
    let mut x = pack.origin_x + pack.gap_x;
    for (column, width) in pack.columns.iter().copied().enumerate() {
        if pending.first().is_some_and(|cell| cell.column == column) {
            place_packed(pending.remove(0), pack, row, x, row_box, containers);
        }
        x += width + pack.gap_x;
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
    cell.laid.fragment.rect.height += pack.share;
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

struct Pref {
    min: f64,
    max: f64,
}

fn column_prefs(
    rows: &[RowRef<'_>],
    count: usize,
    basis: Option<f64>,
    fonts: &FontSet,
) -> Result<Vec<Pref>, LayoutError> {
    let mut prefs = Vec::new();
    prefs.resize_with(count, || Pref { min: 0.0, max: 0.0 });
    for row in rows {
        for (column, (_, element)) in row.cells.iter().enumerate().take(count) {
            let (min, max) = cell_pref(element, &row.inherited, fonts, basis)?;
            prefs[column].min = prefs[column].min.max(min);
            prefs[column].max = prefs[column].max.max(max);
        }
    }
    Ok(prefs)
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

fn fixed_columns(
    row: Option<&RowRef<'_>>,
    columns: &CollectedColumns,
    count: usize,
    target: f64,
    basis: Option<f64>,
) -> Result<Vec<f64>, LayoutError> {
    let mut specified = vec![None; count];
    for (index, column) in columns.boxes.iter().enumerate().take(count) {
        specified[index] = column.width;
    }
    if let Some(row) = row {
        fill_fixed_cells(row, basis, &mut specified)?;
    }
    Ok(distribute_fixed(&specified, target))
}

fn fill_fixed_cells(
    row: &RowRef<'_>,
    basis: Option<f64>,
    specified: &mut [Option<f64>],
) -> Result<(), LayoutError> {
    for (column, (_, element)) in row.cells.iter().enumerate().take(specified.len()) {
        if specified[column].is_some() {
            continue;
        }
        let used = resolve(element.style, &row.inherited)?;
        reject_cell(&used)?;
        if let Some(content) = block::definite_content_width(&used, basis) {
            specified[column] = Some(content + box_extra(&used, basis.unwrap_or(0.0)));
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
    collapse: bool,
}

impl RowPlace {
    fn root() -> Self {
        Self {
            group: None,
            collapse: false,
        }
    }
}

struct RowRef<'a> {
    index: usize,
    group: Option<usize>,
    anonymous: bool,
    collapsed: bool,
    inherited: Inherited,
    cells: Vec<(usize, &'a ElementNode<'a>)>,
}

fn column_count(rows: &[RowRef<'_>]) -> usize {
    rows.iter().map(|row| row.cells.len()).max().unwrap_or(0)
}

struct ColumnBox {
    width: Option<f64>,
    collapsed: bool,
}

struct ColumnGroup {
    start: usize,
    end: usize,
    width: f64,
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
        return Ok(());
    }
    if let Some(width) = column_width(used, basis)? {
        collected.groups.push(ColumnGroup {
            start,
            end: collected.boxes.len(),
            width,
        });
    }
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
    let mut anon = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) if is_blank(text) => {}
            Node::Text(_) => return Err(LayoutError::unsupported("display", "table-text")),
            Node::Element(child) => {
                take_child(child, index, inherited, place, nested, &mut rows, &mut anon)?;
            }
        }
    }
    push_anon(&mut rows, &mut anon, 0, place, *inherited);
    Ok(rows)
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
                anonymous: false,
                collapsed: place.collapse || visibility_collapsed(child.style)?,
                inherited: next,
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
                collapse,
            };
            rows.extend(collect_rows(
                child,
                &inherited.child(&used),
                &nested_place,
                true,
            )?);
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
) -> Result<Vec<(usize, &'a ElementNode<'a>)>, LayoutError> {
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
                    _ => cells.push((index, child)),
                }
            }
        }
    }
    Ok(cells)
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
    rows.push(RowRef {
        index,
        group: place.group,
        anonymous: true,
        collapsed: place.collapse,
        inherited,
        cells: std::mem::take(cells),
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

fn require_separate(style: &ComputedStyle) -> Result<(), LayoutError> {
    let value = used::keyword_of(style, "border-collapse", "separate")?;
    if value == "separate" {
        Ok(())
    } else {
        Err(LayoutError::unsupported("border-collapse", &value))
    }
}

fn spacing(style: &ComputedStyle, font: f64, root: f64) -> Result<(f64, f64), LayoutError> {
    let Some(value) = style.get("border-spacing") else {
        return Ok((2.0, 2.0));
    };
    match value {
        PropertyValue::LengthPercentage(length) => {
            let px = length_px(length, font, root)?;
            Ok((px, px))
        }
        PropertyValue::Number(number) if number.is_finite() && *number >= 0.0 => {
            Ok((*number, *number))
        }
        PropertyValue::Tokens(tokens) => spacing_tokens(tokens, font, root),
        other => Err(LayoutError::unsupported(
            "border-spacing",
            &other.serialize(),
        )),
    }
}

fn spacing_tokens(
    tokens: &[ComponentValue],
    font: f64,
    root: f64,
) -> Result<(f64, f64), LayoutError> {
    let mut lengths = Vec::new();
    for value in tokens {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            continue;
        }
        lengths.push(token_length(value, font, root)?);
    }
    match lengths.as_slice() {
        [axis] => Ok((*axis, *axis)),
        [inline, block] => Ok((*inline, *block)),
        _ => Err(LayoutError::unsupported("border-spacing", "value")),
    }
}

fn token_length(value: &ComponentValue, font: f64, root: f64) -> Result<f64, LayoutError> {
    match value {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            let unit = LengthUnit::from_ident(unit)
                .ok_or_else(|| LayoutError::unsupported("border-spacing", unit))?;
            length_px(&LengthPercentage::Length(*value, unit), font, root)
        }
        ComponentValue::PreservedToken(Token::Number { value, .. })
            if value.abs() <= f64::EPSILON =>
        {
            Ok(0.0)
        }
        _ => Err(LayoutError::unsupported("border-spacing", "value")),
    }
}

fn length_px(length: &LengthPercentage, font: f64, root: f64) -> Result<f64, LayoutError> {
    if matches!(length, LengthPercentage::Percentage(_)) {
        return Err(LayoutError::unsupported("border-spacing", "%"));
    }
    Ok(used::resolve_length(length, font, root, None)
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
