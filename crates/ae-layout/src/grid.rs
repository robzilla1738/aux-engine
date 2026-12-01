//! Grid layout for explicit tracks in `horizontal-tb`.
//!
//! Spec: CSS Grid 1 §8–§9. Subgrid, `minmax`, `repeat`, named lines, and content
//! tracks are rejected. Items are monolithic. Sparse auto-placement skips occupied
//! cells; explicit areas may overlap.

use crate::block::{self, BoxEnv, FlowState};
use crate::error::LayoutError;
use crate::flow::{self, content_width_spec, shift_fragment, unit_px};
use crate::fragment::Fragment;
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{self, Position, Role, UsedStyle, resolve, resolve_specified};
use ae_css::{ComponentValue, LengthPercentage, LengthUnit, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = GridCtx::new(element, env)?;
    let columns = column_sizes(&ctx);
    let mut row_count = ctx.rows.len();
    let mut placed = place_items(element, &ctx, columns.len(), &mut row_count)?;
    placed.sort_by_key(|item| item.index);
    let measured = measure(&placed, &ctx, &columns, row_count)?;
    let rows = row_sizes(&ctx, row_count, &measured);
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    put_items(
        &ctx,
        &placed,
        &Tracks {
            columns: &columns,
            rows: &rows,
        },
        state.cursor,
        &mut fragments,
        &mut containers,
    )?;
    let block = grid_block_size(&ctx, &rows);
    state.children = fragments;
    state.containers = containers;
    state.cursor += block;
    state.pending = flow::Collapse::zero();
    state.placed_in_flow = !placed.is_empty() || block > flow::EPS;
    Ok(())
}

struct GridCtx<'a> {
    env: &'a BoxEnv<'a>,
    inherited: crate::used::Inherited,
    content_width: f64,
    content_height: Option<f64>,
    columns: Vec<Track>,
    rows: Vec<Track>,
    col_gap: f64,
    row_gap: f64,
    items: StretchAxes,
    tracks: StretchAxes,
}

struct StretchAxes {
    inline: bool,
    block: bool,
}

impl<'a> GridCtx<'a> {
    fn new(element: &ElementNode<'_>, env: &'a BoxEnv<'a>) -> Result<Self, LayoutError> {
        let style = env.style;
        let font = style.font_size;
        let root = style.root_font_size;
        let content_width = env.metrics.solved.content;
        let content_height = env.metrics.content_height;
        Ok(Self {
            inherited: env.ctx.inherited.child(style),
            columns: parse_tracks(
                element.style,
                "grid-template-columns",
                Some(content_width),
                font,
                root,
            )?,
            rows: parse_tracks(
                element.style,
                "grid-template-rows",
                content_height,
                font,
                root,
            )?,
            col_gap: used::gap_px(element.style, "column-gap", font, root, Some(content_width))?,
            row_gap: used::gap_px(element.style, "row-gap", font, root, content_height)?,
            items: StretchAxes {
                inline: axis_stretch(element.style, "justify-items")?,
                block: axis_stretch(element.style, "align-items")?,
            },
            tracks: StretchAxes {
                inline: content_stretch(element.style, "justify-content")?,
                block: content_stretch(element.style, "align-content")?,
            },
            content_width,
            content_height,
            env,
        })
    }
}

#[derive(Clone, Copy)]
enum Track {
    Px(f64),
    Fr(f64),
}

struct Placed<'a> {
    index: usize,
    element: &'a ElementNode<'a>,
    col: usize,
    row: usize,
    col_end: usize,
    row_end: usize,
}

fn column_sizes(ctx: &GridCtx<'_>) -> Vec<f64> {
    let mut sizes = resolve_tracks(&ctx.columns, Some(ctx.content_width), ctx.col_gap);
    grow_tracks(
        &mut sizes,
        Some(ctx.content_width),
        ctx.col_gap,
        ctx.tracks.inline,
    );
    sizes
}

struct Tracks<'a> {
    columns: &'a [f64],
    rows: &'a [f64],
}

fn grid_block_size(ctx: &GridCtx<'_>, rows: &[f64]) -> f64 {
    let spanned = span_size(rows, 0, rows.len(), ctx.row_gap);
    ctx.content_height.unwrap_or(spanned)
}

fn row_sizes(ctx: &GridCtx<'_>, count: usize, bases: &[f64]) -> Vec<f64> {
    let gaps = ctx.row_gap * unit_px(count.saturating_sub(1));
    let implicit: f64 = bases.iter().skip(ctx.rows.len()).copied().sum();
    let budget = ctx
        .content_height
        .map(|height| (height - gaps - implicit).max(0.0));
    let mut sizes = resolve_tracks(&ctx.rows, budget, 0.0);
    sizes.extend(bases.iter().skip(ctx.rows.len()).copied());
    sizes.resize(count, 0.0);
    if ctx.tracks.block && ctx.rows.len() < sizes.len() {
        grow_implicit(&mut sizes, ctx.rows.len(), ctx.content_height, ctx.row_gap);
    } else {
        grow_tracks(
            &mut sizes,
            ctx.content_height,
            ctx.row_gap,
            ctx.tracks.block,
        );
    }
    sizes
}

fn grow_implicit(sizes: &mut [f64], explicit: usize, limit: Option<f64>, gap: f64) {
    let Some(limit) = limit else {
        return;
    };
    let extra = limit - sizes.iter().sum::<f64>() - gap * unit_px(sizes.len().saturating_sub(1));
    let auto = sizes.len().saturating_sub(explicit);
    if extra <= flow::EPS || auto == 0 {
        return;
    }
    let share = extra / unit_px(auto);
    for size in sizes.iter_mut().skip(explicit) {
        *size += share;
    }
}

fn resolve_tracks(tracks: &[Track], limit: Option<f64>, gap: f64) -> Vec<f64> {
    let gaps = gap * unit_px(tracks.len().saturating_sub(1));
    let mut fixed = 0.0;
    let mut fr = 0.0;
    for track in tracks {
        match track {
            Track::Px(px) => fixed += px.max(0.0),
            Track::Fr(share) => fr += share.max(0.0),
        }
    }
    let each = match limit {
        Some(limit) if fr > flow::EPS => (limit - gaps - fixed).max(0.0) / fr,
        _ => 0.0,
    };
    tracks
        .iter()
        .map(|track| match track {
            Track::Px(px) => px.max(0.0),
            Track::Fr(share) => each * share.max(0.0),
        })
        .collect()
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

fn place_items<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Placed<'a>>, LayoutError> {
    let specs = collect(element, ctx, columns, row_count)?;
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    if columns == 0 {
        return Err(LayoutError::unsupported("grid-template-columns", "missing"));
    }
    let mut occupied = Vec::new();
    let mut placed = Vec::new();
    let mut autos = Vec::new();
    for spec in specs {
        let col = spec.col;
        let row = spec.row;
        match (col, row) {
            (AxisPos::Fixed(start, end), AxisPos::Fixed(row, row_end)) => {
                mark(&mut occupied, start, end, row, row_end, columns);
                placed.push(spec.placed(start, end, row, row_end));
            }
            _ => autos.push(spec),
        }
    }
    autos.sort_by_key(|spec| (spec.order, spec.index));
    for spec in autos {
        let (col, col_end, row, row_end) = find_slot(&spec, &occupied, columns)?;
        mark(&mut occupied, col, col_end, row, row_end, columns);
        *row_count = (*row_count).max(row_end);
        placed.push(spec.placed(col, col_end, row, row_end));
    }
    Ok(placed)
}

struct Spec<'a> {
    index: usize,
    order: i32,
    element: &'a ElementNode<'a>,
    col: AxisPos,
    row: AxisPos,
}

impl<'a> Spec<'a> {
    fn placed(self, col: usize, col_end: usize, row: usize, row_end: usize) -> Placed<'a> {
        Placed {
            index: self.index,
            element: self.element,
            col,
            row,
            col_end,
            row_end,
        }
    }
}

fn collect<'a>(
    element: &'a ElementNode<'a>,
    ctx: &GridCtx<'_>,
    columns: usize,
    row_count: &mut usize,
) -> Result<Vec<Spec<'a>>, LayoutError> {
    let mut specs = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(child) = child else {
            return Err(LayoutError::unsupported("display", "grid-text"));
        };
        let used = resolve(child.style, &ctx.inherited)?;
        if used.display == crate::used::Display::None || used.position == Position::Absolute {
            continue;
        }
        if used.float_side.is_some() {
            return Err(LayoutError::unsupported("float", "grid-item"));
        }
        reject_auto_margin(&used)?;
        let (col_start, col_end) = axis_lines(
            child.style,
            "grid-column",
            "grid-column-start",
            "grid-column-end",
        )?;
        let (row_start, row_end) =
            axis_lines(child.style, "grid-row", "grid-row-start", "grid-row-end")?;
        let mut column_limit = columns;
        specs.push(Spec {
            index,
            order: used::integer_of(child.style, "order", 0)?,
            element: child,
            col: resolve_axis(col_start, col_end, columns, false, &mut column_limit)?,
            row: resolve_axis(row_start, row_end, ctx.rows.len(), true, row_count)?,
        });
    }
    Ok(specs)
}

fn find_slot(
    spec: &Spec<'_>,
    occupied: &[Vec<bool>],
    columns: usize,
) -> Result<(usize, usize, usize, usize), LayoutError> {
    let (col_span, col_fixed) = axis_query(&spec.col);
    let (row_span, row_fixed) = axis_query(&spec.row);
    if col_span == 0 || col_span > columns {
        return Err(LayoutError::unsupported("grid-column", "span"));
    }
    let (col, row) = match (col_fixed, row_fixed) {
        (Some(col), Some(row)) => (col, row),
        (Some(col), None) => (col, first_row(occupied, col, col_span, row_span)),
        (None, Some(row)) => (first_col(occupied, row, row_span, col_span, columns)?, row),
        (None, None) => first_cell(occupied, col_span, row_span, columns),
    };
    Ok((col, col + col_span, row, row + row_span))
}

fn axis_query(pos: &AxisPos) -> (usize, Option<usize>) {
    match pos {
        AxisPos::Auto(span) => (*span, None),
        AxisPos::Fixed(start, end) => (end.saturating_sub(*start), Some(*start)),
    }
}

fn first_row(occupied: &[Vec<bool>], col: usize, col_span: usize, row_span: usize) -> usize {
    let last = occupied.len();
    for row in 0..=last {
        if fits(occupied, col, col + col_span, row, row + row_span) {
            return row;
        }
    }
    last
}

fn first_col(
    occupied: &[Vec<bool>],
    row: usize,
    row_span: usize,
    col_span: usize,
    columns: usize,
) -> Result<usize, LayoutError> {
    for col in 0..=columns.saturating_sub(col_span) {
        if fits(occupied, col, col + col_span, row, row + row_span) {
            return Ok(col);
        }
    }
    Err(LayoutError::unsupported("grid-column", "occupied"))
}

fn first_cell(
    occupied: &[Vec<bool>],
    col_span: usize,
    row_span: usize,
    columns: usize,
) -> (usize, usize) {
    let last = occupied.len();
    for row in 0..=last {
        for col in 0..=columns.saturating_sub(col_span) {
            if fits(occupied, col, col + col_span, row, row + row_span) {
                return (col, row);
            }
        }
    }
    (0, last)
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

fn measure(
    items: &[Placed<'_>],
    ctx: &GridCtx<'_>,
    columns: &[f64],
    row_count: usize,
) -> Result<Vec<f64>, LayoutError> {
    let mut bases = vec![0.0; row_count];
    for item in items {
        let area = span_size(columns, item.col, item.col_end, ctx.col_gap);
        let used = resolve(item.element.style, &ctx.inherited)?;
        let stretch = self_stretch(item.element.style, "justify-self", ctx.items.inline)?;
        let width = force_width(item.element, &used, area, stretch, ctx)?;
        let laid = layout_item(item, ctx, width, None)?;
        let outer = laid.fragment.rect.height + margin_sum(&used, true, ctx.content_width);
        add_content(&mut bases, ctx.rows.len(), item.row, item.row_end, outer);
    }
    Ok(bases)
}

fn add_content(bases: &mut [f64], explicit: usize, start: usize, end: usize, outer: f64) {
    let rows: Vec<usize> = (start..end)
        .filter(|row| *row >= explicit && *row < bases.len())
        .collect();
    if rows.is_empty() {
        return;
    }
    let share = outer / unit_px(rows.len());
    for row in rows {
        bases[row] = bases[row].max(share);
    }
}

fn put_items(
    ctx: &GridCtx<'_>,
    items: &[Placed<'_>],
    tracks: &Tracks<'_>,
    origin_y: f64,
    fragments: &mut Vec<Fragment>,
    containers: &mut Vec<LaidQueryContainer>,
) -> Result<(), LayoutError> {
    let origin_x = ctx.env.style.border.left + ctx.env.metrics.padding.left;
    for item in items {
        let used = resolve(item.element.style, &ctx.inherited)?;
        let area_w = span_size(tracks.columns, item.col, item.col_end, ctx.col_gap);
        let area_h = span_size(tracks.rows, item.row, item.row_end, ctx.row_gap);
        let stretch_w = self_stretch(item.element.style, "justify-self", ctx.items.inline)?;
        let stretch_h = self_stretch(item.element.style, "align-self", ctx.items.block)?;
        let width = force_width(item.element, &used, area_w, stretch_w, ctx)?;
        let height = force_height(&used, area_h, stretch_h, ctx);
        let mut laid = layout_item(item, ctx, width, height)?;
        let x = origin_x
            + track_offset(tracks.columns, item.col, ctx.col_gap)
            + margin_start(&used, false, ctx.content_width);
        let y = origin_y
            + track_offset(tracks.rows, item.row, ctx.row_gap)
            + margin_start(&used, true, ctx.content_width);
        shift_fragment(&mut laid.fragment, x, y);
        for container in &mut laid.containers {
            container.path.insert(0, item.index);
        }
        containers.append(&mut laid.containers);
        fragments.push(laid.fragment);
    }
    Ok(())
}

fn layout_item(
    item: &Placed<'_>,
    ctx: &GridCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    block::layout_in_context(
        item.element,
        ctx.env,
        &ctx.inherited,
        Role::GridItem,
        width,
        height,
    )
}

fn force_width(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    area: f64,
    stretch: bool,
    ctx: &GridCtx<'_>,
) -> Result<Option<f64>, LayoutError> {
    if let Some(content) = block::definite_content_width(used, Some(area)) {
        return Ok(Some(content.max(0.0)));
    }
    if stretch {
        return Ok(Some(fill_content(area, used, ctx.content_width, false)));
    }
    let (_, max) = block::content_intrinsic(element, ctx.env.ctx.fonts, &ctx.inherited)?;
    Ok(Some(max.max(0.0)))
}

fn force_height(used: &UsedStyle, area: f64, stretch: bool, ctx: &GridCtx<'_>) -> Option<f64> {
    let spec = resolve_specified(
        &used.height,
        used.font_size,
        used.root_font_size,
        Some(area),
    );
    let extra = edge_sum(used, true, ctx.content_width);
    if let Some(content) = content_width_spec(spec, used.box_sizing, extra) {
        return Some(content.max(0.0));
    }
    if stretch {
        return Some(fill_content(area, used, ctx.content_width, true));
    }
    None
}

fn fill_content(area: f64, used: &UsedStyle, basis: f64, vertical: bool) -> f64 {
    (area - margin_sum(used, vertical, basis) - edge_sum(used, vertical, basis)).max(0.0)
}

fn span_size(tracks: &[f64], start: usize, end: usize, gap: f64) -> f64 {
    if end <= start {
        return 0.0;
    }
    let sum: f64 = tracks.iter().skip(start).take(end - start).sum();
    sum + gap * unit_px((end - start).saturating_sub(1))
}

fn track_offset(tracks: &[f64], index: usize, gap: f64) -> f64 {
    tracks.iter().take(index).sum::<f64>() + gap * unit_px(index)
}

fn margin_sum(used: &UsedStyle, vertical: bool, basis: f64) -> f64 {
    margin_start(used, vertical, basis) + margin_end(used, vertical, basis)
}

fn margin_start(used: &UsedStyle, vertical: bool, basis: f64) -> f64 {
    let spec = if vertical {
        &used.margin.top
    } else {
        &used.margin.left
    };
    used::margin_px(spec, used.font_size, used.root_font_size, basis).unwrap_or(0.0)
}

fn margin_end(used: &UsedStyle, vertical: bool, basis: f64) -> f64 {
    let spec = if vertical {
        &used.margin.bottom
    } else {
        &used.margin.right
    };
    used::margin_px(spec, used.font_size, used.root_font_size, basis).unwrap_or(0.0)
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

fn reject_auto_margin(used: &UsedStyle) -> Result<(), LayoutError> {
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

fn axis_stretch(style: &ComputedStyle, name: &str) -> Result<bool, LayoutError> {
    match used::keyword_of(style, name, "normal")?.as_str() {
        "normal" | "stretch" => Ok(true),
        "start" | "flex-start" | "self-start" | "left" => Ok(false),
        other => Err(LayoutError::unsupported(name, other)),
    }
}

fn content_stretch(style: &ComputedStyle, name: &str) -> Result<bool, LayoutError> {
    match used::keyword_of(style, name, "normal")?.as_str() {
        "normal" | "stretch" => Ok(true),
        "start" | "flex-start" => Ok(false),
        other => Err(LayoutError::unsupported(name, other)),
    }
}

fn self_stretch(style: &ComputedStyle, name: &str, container: bool) -> Result<bool, LayoutError> {
    let keyword = match style.get(name) {
        None => "auto",
        Some(PropertyValue::Keyword(keyword)) => keyword.as_str(),
        Some(other) => return Err(LayoutError::unsupported(name, &other.serialize())),
    };
    if keyword == "auto" {
        return Ok(container);
    }
    match keyword {
        "normal" | "stretch" => Ok(true),
        "start" | "flex-start" | "self-start" | "left" => Ok(false),
        other => Err(LayoutError::unsupported(name, other)),
    }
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
) -> Result<(GridLine, GridLine), LayoutError> {
    if let Some(value) = style.get(shorthand) {
        return parse_axis_value(value, shorthand);
    }
    Ok((
        parse_single(style.get(start), start)?,
        parse_single(style.get(end), end)?,
    ))
}

fn parse_single(value: Option<&PropertyValue>, name: &str) -> Result<GridLine, LayoutError> {
    let Some(value) = value else {
        return Ok(GridLine::Auto);
    };
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => Ok(GridLine::Auto),
        PropertyValue::Number(number) => Ok(GridLine::Index(finite_i32(*number, name)?)),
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

fn parse_axis_value(
    value: &PropertyValue,
    name: &str,
) -> Result<(GridLine, GridLine), LayoutError> {
    match value {
        PropertyValue::Keyword(keyword) if keyword == "auto" => {
            Ok((GridLine::Auto, GridLine::Auto))
        }
        PropertyValue::Number(number) => {
            Ok((GridLine::Index(finite_i32(*number, name)?), GridLine::Auto))
        }
        PropertyValue::Tokens(tokens) => parse_axis_tokens(tokens, name),
        other => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn parse_axis_tokens(
    tokens: &[ComponentValue],
    name: &str,
) -> Result<(GridLine, GridLine), LayoutError> {
    let (first, mut index) = read_line(tokens, 0, name)?;
    index = skip_ws(tokens, index);
    if index == tokens.len() {
        return Ok((first, GridLine::Auto));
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
) -> Result<(GridLine, usize), LayoutError> {
    let index = skip_ws(tokens, index);
    let Some(value) = tokens.get(index) else {
        return Err(LayoutError::unsupported(name, "missing"));
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "auto" => {
            Ok((GridLine::Auto, index + 1))
        }
        ComponentValue::PreservedToken(Token::Ident(ident)) if ident == "span" => {
            let next = skip_ws(tokens, index + 1);
            let Some(ComponentValue::PreservedToken(token)) = tokens.get(next) else {
                return Err(bad(name, tokens));
            };
            let span = number_token(token)
                .and_then(positive_usize)
                .ok_or_else(|| bad(name, tokens))?;
            Ok((GridLine::Span(span), next + 1))
        }
        ComponentValue::PreservedToken(token) => {
            let line = number_token(token)
                .map(|value| finite_i32(value, name))
                .transpose()?
                .ok_or_else(|| bad(name, tokens))?;
            Ok((GridLine::Index(line), index + 1))
        }
        _ => Err(bad(name, tokens)),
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

fn resolve_axis(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
    count: &mut usize,
) -> Result<AxisPos, LayoutError> {
    match (start, end) {
        (GridLine::Auto, GridLine::Auto) => Ok(AxisPos::Auto(1)),
        (GridLine::Span(span), GridLine::Auto) | (GridLine::Auto, GridLine::Span(span)) => {
            if span == 0 {
                return Err(LayoutError::unsupported("grid-line", "span"));
            }
            Ok(AxisPos::Auto(span))
        }
        (GridLine::Span(_), GridLine::Span(_)) => {
            Err(LayoutError::unsupported("grid-line", "span"))
        }
        (start, end) => {
            let (start, end) = definite_span(start, end, explicit, grow, count)?;
            Ok(AxisPos::Fixed(start, end))
        }
    }
}

fn definite_span(
    start: GridLine,
    end: GridLine,
    explicit: usize,
    grow: bool,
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
            (
                end.checked_sub(span)
                    .ok_or_else(|| LayoutError::unsupported("grid-line", "span"))?,
                end,
            )
        }
        (GridLine::Auto, GridLine::Index(end)) => {
            let end = line_index(end, lines)?;
            (
                end.checked_sub(1)
                    .ok_or_else(|| LayoutError::unsupported("grid-line", "span"))?,
                end,
            )
        }
        _ => return Err(LayoutError::unsupported("grid-line", "span")),
    };
    let (start, end) = ordered(start, end)?;
    if end > *count {
        if !grow {
            return Err(LayoutError::unsupported("grid-column", "implicit"));
        }
        *count = end;
    }
    Ok((start, end))
}

fn ordered(start: usize, end: usize) -> Result<(usize, usize), LayoutError> {
    if start == end {
        return Err(LayoutError::unsupported("grid-line", "span"));
    }
    if start < end {
        Ok((start, end))
    } else {
        Ok((end, start))
    }
}

fn line_index(line: i32, line_count: usize) -> Result<usize, LayoutError> {
    if line > 0 {
        return usize_from_i32(line - 1);
    }
    if line < 0 {
        let mag = usize_from_i32(
            line.checked_neg()
                .ok_or_else(|| LayoutError::unsupported("grid-line", "range"))?,
        )?;
        return line_count
            .checked_sub(mag)
            .ok_or_else(|| LayoutError::unsupported("grid-line", "range"));
    }
    Err(LayoutError::unsupported("grid-line", "0"))
}

fn usize_from_i32(value: i32) -> Result<usize, LayoutError> {
    let value = u32::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))?;
    usize::try_from(value).map_err(|_| LayoutError::unsupported("grid-line", "range"))
}

fn parse_tracks(
    style: &ComputedStyle,
    name: &str,
    basis: Option<f64>,
    font: f64,
    root: f64,
) -> Result<Vec<Track>, LayoutError> {
    match style.get(name) {
        None => Ok(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) if keyword == "none" => Ok(Vec::new()),
        Some(PropertyValue::Keyword(keyword)) => Err(LayoutError::unsupported(name, keyword)),
        Some(PropertyValue::LengthPercentage(length)) => {
            Ok(vec![Track::Px(length_px(length, font, root, basis))])
        }
        Some(PropertyValue::Percentage(percent)) => Ok(vec![Track::Px(
            basis.map_or(0.0, |width| width * percent / 100.0).max(0.0),
        )]),
        Some(PropertyValue::Number(value)) if value.abs() <= f64::EPSILON => {
            Ok(vec![Track::Px(0.0)])
        }
        Some(PropertyValue::Tokens(tokens)) => parse_track_tokens(tokens, name, basis, font, root),
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

fn parse_track_tokens(
    tokens: &[ComponentValue],
    name: &str,
    basis: Option<f64>,
    font: f64,
    root: f64,
) -> Result<Vec<Track>, LayoutError> {
    let mut tracks = Vec::new();
    for value in tokens {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Dimension { value, unit, .. })
                if unit.eq_ignore_ascii_case("fr") =>
            {
                tracks.push(Track::Fr(value.max(0.0)));
            }
            ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
                let unit = LengthUnit::from_ident(unit)
                    .ok_or_else(|| LayoutError::unsupported(name, unit))?;
                tracks.push(Track::Px(length_px(
                    &LengthPercentage::Length(*value, unit),
                    font,
                    root,
                    basis,
                )));
            }
            ComponentValue::PreservedToken(Token::Percentage { value, .. }) => {
                tracks.push(Track::Px(
                    basis.map_or(0.0, |width| width * value / 100.0).max(0.0),
                ));
            }
            ComponentValue::PreservedToken(Token::Number { value, .. })
                if value.abs() <= f64::EPSILON =>
            {
                tracks.push(Track::Px(0.0));
            }
            _ => return Err(bad(name, std::slice::from_ref(value))),
        }
    }
    Ok(tracks)
}

fn length_px(length: &LengthPercentage, font: f64, root: f64, basis: Option<f64>) -> f64 {
    match length {
        LengthPercentage::Percentage(percent) => {
            basis.map_or(0.0, |width| width * percent / 100.0).max(0.0)
        }
        _ => used::resolve_length(length, font, root, basis)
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
