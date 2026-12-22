use super::GridCtx;
use super::GridSource;
use super::Placed;
use super::SubgridFrame;
use super::Track;
use super::edge_extra;
use super::edge_sum;
use super::gutter_adjust;
use super::item_margins;
use super::placement::AxisPos;
use super::placement::BlockSpan;
use super::placement::axis_lines;
use super::placement::bind_lines;
use super::placement::layout_grid_text;
use super::placement::place_children;
use super::placement::resolve_axis;
use super::placement::skip_ws;
use super::placement::span_size;
use super::sizing::ItemSpan;
use super::sizing::ParsedTracks;
use super::sizing::TrackParse;
use super::sizing::Tracks;
use super::sizing::parse_tracks;
use super::sizing::plain_tracks;
use super::sizing::positive_usize;
use super::sizing::source_contribution;
use crate::block;
use crate::error::LayoutError;
use crate::flow::content_width_spec;
use crate::tree::ElementNode;
use crate::used::Role;
use crate::used::UsedStyle;
use crate::used::resolve_specified;
use ae_css::BlockKind;
use ae_css::ComponentValue;
use ae_css::Token;
use ae_style::computed::ComputedStyle;
use ae_style::computed::PropertyValue;
pub(super) struct SubgridBuilt {
    pub(super) gap: Option<f64>,
    pub(super) frame: SubgridFrame,
}
fn is_grid_box(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(display)) if display == "grid" || display == "inline-grid"
    )
}

pub(super) fn establishes_subgrid(style: &ComputedStyle, axis: &str) -> bool {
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

pub(super) fn subgrid_built(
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

pub(super) fn adopted_tracks(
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

pub(super) enum NameChunk {
    List(Vec<String>),
    Repeat {
        count: usize,
        lists: Vec<Vec<String>>,
    },
    Fill(Vec<Vec<String>>),
}

pub(super) fn subgrid_chunks(
    style: &ComputedStyle,
    axis: &str,
) -> Result<Vec<NameChunk>, LayoutError> {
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

pub(super) fn ident_list(
    values: &[ComponentValue],
    axis: &str,
) -> Result<Vec<String>, LayoutError> {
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
pub(super) fn subgrid_axis(source: &GridSource<'_>, axis: &str) -> bool {
    source
        .element()
        .is_some_and(|element| establishes_subgrid(element.style, axis))
}
pub(super) fn subgrid_column_spans(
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
fn slice_lines(lines: &[Vec<String>], start: usize, end: usize) -> Vec<Vec<String>> {
    if end >= start && lines.len() > end {
        lines[start..=end].to_vec()
    } else {
        vec![Vec::new(); end.saturating_sub(start).saturating_add(1)]
    }
}

pub(super) fn axis_insets(
    frame: &SubgridFrame,
    start: usize,
    end: usize,
    count: usize,
) -> (f64, f64) {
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

pub(super) fn adopted_grid(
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

pub(super) fn column_adopted(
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

pub(super) fn subgrid_row_blocks(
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

pub(super) fn outer_inline(used: &UsedStyle, min: f64, max: f64) -> (f64, f64) {
    let margins = item_margins(used, 0.0);
    let frame = edge_sum(used, false, 0.0) + margins.left.fixed + margins.right.fixed;
    ((min + frame).max(0.0), (max + frame).max(0.0))
}
