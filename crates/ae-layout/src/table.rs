//! Fixed and auto table layout for a row and cell grid.
//!
//! Spec: CSS 2.2 §17.5.2 and §17.6.1. Only `border-collapse: separate` is
//! implemented. Captions and columns are rejected. Cells are monolithic.

use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};
use ae_text::FontSet;

use crate::block::{self, BlockContext, BoxEnv, BoxMetrics, FlowState, LaidBox};
use crate::error::LayoutError;
use crate::flow::{self, shift_fragment, unit_px};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    self, Display, Inherited, Position, Role, SpecifiedPx, UsedStyle, resolve, resolve_specified,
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
    let rows = collect_rows(element, &inherited, None, false)?;
    let (gap_x, _) = spacing(element.style, style.font_size, style.root_font_size)?;
    let columns = column_count(&rows);
    let extra = style.border.horizontal() + metrics.padding.horizontal();
    let content = if columns == 0 {
        0.0
    } else {
        let prefs = column_prefs(&rows, columns, None, ctx.fonts)?;
        let gaps = gap_x * unit_px(columns + 1);
        let min = prefs.iter().map(|pref| pref.min).sum::<f64>() + gaps;
        let max = prefs.iter().map(|pref| pref.max).sum::<f64>() + gaps;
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
    let rows = collect_rows(element, &inherited, None, false)?;
    let columns = column_widths(element, env, &rows, gap_x)?;
    place(env, &rows, &columns, gap_x, gap_y, state)
}

fn column_widths(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    gap_x: f64,
) -> Result<Vec<f64>, LayoutError> {
    let count = column_count(rows);
    if count == 0 {
        return Ok(Vec::new());
    }
    let content = env.metrics.solved.content;
    let target = (content - gap_x * unit_px(count + 1)).max(0.0);
    let basis = if width_is_definite(env.style, env.ctx) {
        Some(content)
    } else {
        None
    };
    let fixed =
        used::keyword_of(element.style, "table-layout", "auto")? == "fixed" && basis.is_some();
    if fixed {
        let Some(first) = rows.first() else {
            return Ok(vec![0.0; count]);
        };
        return fixed_columns(first, count, target, basis);
    }
    let prefs = column_prefs(rows, count, basis, env.ctx.fonts)?;
    Ok(distribute_auto(&prefs, target))
}

fn place(
    env: &BoxEnv<'_>,
    rows: &[RowRef<'_>],
    columns: &[f64],
    gap_x: f64,
    gap_y: f64,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let origin_x = env.style.border.left + env.metrics.padding.left;
    let origin_y = state.cursor;
    let content = env.metrics.solved.content;
    let mut laid_rows = Vec::new();
    let mut heights = Vec::new();
    for row in rows {
        let (cells, height) = lay_row(env, row, columns)?;
        laid_rows.push(cells);
        heights.push(height);
    }
    let gaps = if rows.is_empty() {
        0.0
    } else {
        gap_y * unit_px(rows.len() + 1)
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
    let mut y = origin_y + if rows.is_empty() { 0.0 } else { gap_y };
    for (index, row) in rows.iter().enumerate() {
        let height = heights[index] + share;
        let mut row_box = Fragment::new(
            FragmentKind::TableRow,
            PhysicalRect::new(origin_x, y, content, height),
        );
        pack_cells(
            row,
            &mut laid_rows[index],
            &Pack {
                columns,
                origin_x,
                y,
                gap_x,
                share,
            },
            &mut row_box,
            &mut containers,
        );
        fragments.push(row_box);
        y += height + gap_y;
    }
    state.children = fragments;
    state.containers = containers;
    state.cursor = origin_y
        + if rows.is_empty() {
            env.metrics.content_height.unwrap_or(0.0)
        } else {
            target
        };
    state.pending = flow::Collapse::zero();
    state.placed_in_flow = !rows.is_empty();
    Ok(())
}

struct PlacedCell {
    laid: LaidBox,
    margin_left: f64,
    margin_top: f64,
    index: usize,
}

fn lay_row(
    env: &BoxEnv<'_>,
    row: &RowRef<'_>,
    columns: &[f64],
) -> Result<(Vec<PlacedCell>, f64), LayoutError> {
    let mut cells = Vec::new();
    let mut height = 0.0_f64;
    for (column, (index, element)) in row.cells.iter().enumerate() {
        if column >= columns.len() {
            break;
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
    let mut x = pack.origin_x + pack.gap_x;
    for (column, mut cell) in cells.drain(..).enumerate() {
        cell.laid.fragment.rect.height += pack.share;
        shift_fragment(
            &mut cell.laid.fragment,
            x + cell.margin_left,
            pack.y + cell.margin_top,
        );
        prefix_cell(&mut cell.laid.containers, row, cell.index);
        containers.append(&mut cell.laid.containers);
        row_box.children.push(cell.laid.fragment);
        x += pack.columns.get(column).copied().unwrap_or(0.0) + pack.gap_x;
    }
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
    row: &RowRef<'_>,
    count: usize,
    target: f64,
    basis: Option<f64>,
) -> Result<Vec<f64>, LayoutError> {
    let mut specified = vec![None; count];
    for (column, (_, element)) in row.cells.iter().enumerate().take(count) {
        let used = resolve(element.style, &row.inherited)?;
        reject_cell(&used)?;
        if let Some(content) = block::definite_content_width(&used, basis) {
            specified[column] = Some(content + box_extra(&used, basis.unwrap_or(0.0)));
        }
    }
    Ok(distribute_fixed(&specified, target))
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

struct RowRef<'a> {
    index: usize,
    group: Option<usize>,
    anonymous: bool,
    inherited: Inherited,
    cells: Vec<(usize, &'a ElementNode<'a>)>,
}

fn column_count(rows: &[RowRef<'_>]) -> usize {
    rows.iter().map(|row| row.cells.len()).max().unwrap_or(0)
}

fn collect_rows<'a>(
    element: &'a ElementNode<'a>,
    inherited: &Inherited,
    group: Option<usize>,
    nested: bool,
) -> Result<Vec<RowRef<'a>>, LayoutError> {
    let mut rows = Vec::new();
    let mut anon = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) if is_blank(text) => {}
            Node::Text(_) => return Err(LayoutError::unsupported("display", "table-text")),
            Node::Element(child) => {
                take_child(child, index, inherited, group, nested, &mut rows, &mut anon)?;
            }
        }
    }
    push_anon(&mut rows, &mut anon, 0, group, *inherited);
    Ok(rows)
}

fn take_child<'a>(
    child: &'a ElementNode<'a>,
    index: usize,
    inherited: &Inherited,
    group: Option<usize>,
    nested: bool,
    rows: &mut Vec<RowRef<'a>>,
    anon: &mut Vec<(usize, &'a ElementNode<'a>)>,
) -> Result<(), LayoutError> {
    let used = resolve(child.style, inherited)?;
    if used.display == Display::None || used.position == Position::Absolute {
        return Ok(());
    }
    match used.display {
        Display::None => Ok(()),
        Display::TableRow => {
            push_anon(rows, anon, index, group, *inherited);
            let next = inherited.child(&used);
            rows.push(RowRef {
                index,
                group,
                anonymous: false,
                inherited: next,
                cells: cells_of(child, &next)?,
            });
            Ok(())
        }
        Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
            if nested {
                return Err(LayoutError::unsupported("display", "table-row-group"));
            }
            push_anon(rows, anon, index, group, *inherited);
            rows.extend(collect_rows(
                child,
                &inherited.child(&used),
                Some(index),
                true,
            )?);
            Ok(())
        }
        Display::TableCaption | Display::TableColumn | Display::TableColumnGroup => {
            Err(LayoutError::unsupported("display", "table-column"))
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
                if used.position == Position::Absolute {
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
    group: Option<usize>,
    inherited: Inherited,
) {
    if cells.is_empty() {
        return;
    }
    rows.push(RowRef {
        index,
        group,
        anonymous: true,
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
