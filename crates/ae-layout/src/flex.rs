//! Flex layout for `horizontal-tb`.
//!
//! Spec: CSS Flexbox Level 1 §9. `justify-content` other than start packing, and
//! `align-content` other than stretch or start, are rejected. The automatic
//! minimum size is the content minimum. Items are monolithic.

use ae_style::computed::ComputedStyle;

use crate::block::{self, BoxEnv, FlowState};
use crate::error::LayoutError;
use crate::flow::{self, EPS, shift_fragment, unit_px};
use crate::fragment::Fragment;
use crate::tree::{ElementNode, LaidQueryContainer, Node};
use crate::used::{
    self, BoxSizing, Display, Inherited, Position, Role, Specified, SpecifiedPx, UsedStyle,
    resolve, resolve_specified,
};

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let ctx = FlexCtx::new(element, env)?;
    let mut items = collect(element, &ctx)?;
    items.sort_by_key(|item| (item.order, item.index));
    let lines = pack(&items, ctx.main_limit, ctx.wrap.wrap, ctx.main_gap);
    let flexed: Vec<Vec<f64>> = lines
        .iter()
        .map(|line| flex_line(&items, line, ctx.main_limit, ctx.main_gap))
        .collect();
    let line_cross = line_cross_sizes(&items, &lines, &flexed, &ctx)?;
    let packed = Packed {
        items: &items,
        lines: &lines,
        flexed: &flexed,
        line_cross: &line_cross,
    };
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    place_lines(
        &ctx,
        &packed,
        state.cursor,
        &mut FlexOut {
            fragments: &mut fragments,
            containers: &mut containers,
        },
    )?;
    let block_size = block_size(&ctx, &items, &lines, &flexed, &line_cross);
    state.children = fragments;
    state.containers = containers;
    state.cursor += block_size;
    state.placed_in_flow = !items.is_empty();
    state.pending = flow::Collapse::zero();
    Ok(())
}

struct FlexCtx<'a> {
    env: &'a BoxEnv<'a>,
    inherited: Inherited,
    direction: Direction,
    wrap: WrapMode,
    align: Align,
    align_content: ContentAlign,
    main_gap: f64,
    cross_gap: f64,
    main_limit: Option<f64>,
    cross_limit: Option<f64>,
}

impl<'a> FlexCtx<'a> {
    fn new(element: &ElementNode<'_>, env: &'a BoxEnv<'a>) -> Result<Self, LayoutError> {
        let direction = flex_direction(element.style)?;
        let style = env.style;
        let metrics = env.metrics;
        let main_basis = if direction.row {
            Some(metrics.solved.content)
        } else {
            metrics.content_height
        };
        let cross_basis = if direction.row {
            metrics.content_height
        } else {
            Some(metrics.solved.content)
        };
        Ok(Self {
            inherited: env.ctx.inherited.child(style),
            direction,
            wrap: flex_wrap(element.style)?,
            align: item_align(element.style, "align-items")?,
            align_content: content_align(element.style)?,
            main_gap: used::gap_px(
                element.style,
                if direction.row {
                    "column-gap"
                } else {
                    "row-gap"
                },
                style.font_size,
                style.root_font_size,
                main_basis,
            )?,
            cross_gap: used::gap_px(
                element.style,
                if direction.row {
                    "row-gap"
                } else {
                    "column-gap"
                },
                style.font_size,
                style.root_font_size,
                cross_basis,
            )?,
            main_limit: main_basis,
            cross_limit: cross_basis,
            env,
        })
    }
}

#[derive(Clone, Copy)]
struct Direction {
    row: bool,
    reverse: bool,
}

struct WrapMode {
    wrap: bool,
    reverse: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Start,
    End,
    Center,
    Stretch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentAlign {
    Stretch,
    Start,
}

struct FlexItem<'a> {
    index: usize,
    order: i32,
    element: &'a ElementNode<'a>,
    grow: f64,
    shrink: f64,
    base: f64,
    min: f64,
    max: Option<f64>,
    hypothetical: f64,
    margin_main_start: f64,
    margin_main_end: f64,
    margin_cross_start: f64,
    margin_cross_end: f64,
    border_padding_main: f64,
    border_padding_cross: f64,
    cross_content: Option<f64>,
}

fn flex_direction(style: &ComputedStyle) -> Result<Direction, LayoutError> {
    Ok(
        match used::keyword_of(style, "flex-direction", "row")?.as_str() {
            "row" => Direction {
                row: true,
                reverse: false,
            },
            "row-reverse" => Direction {
                row: true,
                reverse: true,
            },
            "column" => Direction {
                row: false,
                reverse: false,
            },
            "column-reverse" => Direction {
                row: false,
                reverse: true,
            },
            other => return Err(LayoutError::unsupported("flex-direction", other)),
        },
    )
}

fn flex_wrap(style: &ComputedStyle) -> Result<WrapMode, LayoutError> {
    Ok(
        match used::keyword_of(style, "flex-wrap", "nowrap")?.as_str() {
            "nowrap" => WrapMode {
                wrap: false,
                reverse: false,
            },
            "wrap" => WrapMode {
                wrap: true,
                reverse: false,
            },
            "wrap-reverse" => WrapMode {
                wrap: true,
                reverse: true,
            },
            other => return Err(LayoutError::unsupported("flex-wrap", other)),
        },
    )
}

fn item_align(style: &ComputedStyle, name: &str) -> Result<Align, LayoutError> {
    Ok(match used::keyword_of(style, name, "normal")?.as_str() {
        "normal" | "stretch" => Align::Stretch,
        "flex-start" | "start" | "self-start" => Align::Start,
        "flex-end" | "end" | "self-end" => Align::End,
        "center" => Align::Center,
        other => return Err(LayoutError::unsupported(name, other)),
    })
}

fn content_align(style: &ComputedStyle) -> Result<ContentAlign, LayoutError> {
    let justify = used::keyword_of(style, "justify-content", "normal")?;
    if !matches!(justify.as_str(), "normal" | "flex-start" | "start" | "left") {
        return Err(LayoutError::unsupported("justify-content", &justify));
    }
    Ok(
        match used::keyword_of(style, "align-content", "normal")?.as_str() {
            "normal" | "stretch" => ContentAlign::Stretch,
            "flex-start" | "start" => ContentAlign::Start,
            other => return Err(LayoutError::unsupported("align-content", other)),
        },
    )
}

fn collect<'a>(
    element: &'a ElementNode<'a>,
    ctx: &FlexCtx<'_>,
) -> Result<Vec<FlexItem<'a>>, LayoutError> {
    let mut items = Vec::new();
    for (index, child) in element.children.iter().enumerate() {
        let Node::Element(child) = child else {
            return Err(LayoutError::unsupported("display", "flex-text"));
        };
        let used = resolve(child.style, &ctx.inherited)?;
        if used.display == Display::None || used.position == Position::Absolute {
            continue;
        }
        if used.float_side.is_some() {
            return Err(LayoutError::unsupported("float", "flex-item"));
        }
        items.push(flex_item(index, child, &used, ctx)?);
    }
    Ok(items)
}

fn flex_item<'a>(
    index: usize,
    element: &'a ElementNode<'a>,
    used: &UsedStyle,
    ctx: &FlexCtx<'_>,
) -> Result<FlexItem<'a>, LayoutError> {
    reject_auto_margin(used)?;
    let row = ctx.direction.row;
    let basis = match element.style.get("flex-basis") {
        None => Specified::Auto,
        Some(value) => used::specified_from(value, false, "flex-basis")?,
    };
    let main_spec = if matches!(basis, Specified::Auto) {
        if row {
            used.width.clone()
        } else {
            used.height.clone()
        }
    } else {
        basis
    };
    let cross_spec = if row {
        used.height.clone()
    } else {
        used.width.clone()
    };
    let main_basis = if row {
        Some(ctx.env.metrics.solved.content)
    } else {
        ctx.main_limit
    };
    let cross_basis = if row {
        ctx.cross_limit
    } else {
        Some(ctx.env.metrics.solved.content)
    };
    let main_extra = axis_padding_border(used, ctx, row);
    let cross_extra = axis_padding_border(used, ctx, !row);
    let (margin_main_start, margin_main_end) = axis_margins(used, ctx, row);
    let (margin_cross_start, margin_cross_end) = axis_margins(used, ctx, !row);
    let base = match definite_content(&main_spec, used, main_extra, main_basis) {
        Some(value) => value,
        None if row => block::content_intrinsic(element, ctx.env.ctx.fonts, &ctx.inherited)?.1,
        None => measure_block_main(element, used, ctx, cross_extra, &cross_spec)?,
    };
    let minimum = if row {
        &used.min_width
    } else {
        &used.min_height
    };
    let maximum = if row {
        &used.max_width
    } else {
        &used.max_height
    };
    let min = match definite_content(minimum, used, main_extra, main_basis) {
        Some(value) => value,
        None => block::content_intrinsic(element, ctx.env.ctx.fonts, &ctx.inherited)?.0,
    };
    let max = definite_content(maximum, used, main_extra, main_basis);
    Ok(FlexItem {
        index,
        order: used::integer_of(element.style, "order", 0)?,
        element,
        grow: used::number_of(element.style, "flex-grow", 0.0)?,
        shrink: used::number_of(element.style, "flex-shrink", 1.0)?,
        base,
        min,
        max,
        hypothetical: clamp_size(base, min, max),
        margin_main_start,
        margin_main_end,
        margin_cross_start,
        margin_cross_end,
        border_padding_main: main_extra,
        border_padding_cross: cross_extra,
        cross_content: definite_content(&cross_spec, used, cross_extra, cross_basis),
    })
}

fn measure_block_main(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    ctx: &FlexCtx<'_>,
    cross_extra: f64,
    cross_spec: &Specified,
) -> Result<f64, LayoutError> {
    let cross_basis = Some(ctx.env.metrics.solved.content);
    let (cross_start, cross_end) = axis_margins(used, ctx, true);
    let forced_cross = definite_content(cross_spec, used, cross_extra, cross_basis).or_else(|| {
        ctx.cross_limit
            .map(|limit| (limit - cross_extra - cross_start - cross_end).max(0.0))
    });
    let laid = block::layout_in_context(
        element,
        ctx.env,
        &ctx.inherited,
        Role::FlexItem,
        forced_cross,
        None,
    )?;
    let padding = vertical_padding(used, ctx);
    Ok((laid.fragment.rect.height - used.border.vertical() - padding).max(0.0))
}

fn vertical_padding(used: &UsedStyle, ctx: &FlexCtx<'_>) -> f64 {
    pad(used, false, ctx.env.metrics.content_height.unwrap_or(0.0))
}

fn axis_padding_border(used: &UsedStyle, ctx: &FlexCtx<'_>, inline: bool) -> f64 {
    let border = if inline {
        used.border.horizontal()
    } else {
        used.border.vertical()
    };
    let basis = if inline {
        ctx.env.metrics.solved.content
    } else {
        ctx.env.metrics.content_height.unwrap_or(0.0)
    };
    border + pad(used, inline, basis)
}

fn pad(used: &UsedStyle, inline: bool, basis: f64) -> f64 {
    let font = used.font_size;
    let root = used.root_font_size;
    if inline {
        used::padding_px(&used.padding.left, font, root, basis)
            + used::padding_px(&used.padding.right, font, root, basis)
    } else {
        used::padding_px(&used.padding.top, font, root, basis)
            + used::padding_px(&used.padding.bottom, font, root, basis)
    }
}

fn axis_margins(used: &UsedStyle, ctx: &FlexCtx<'_>, inline: bool) -> (f64, f64) {
    let basis = if inline {
        ctx.env.metrics.solved.content
    } else {
        ctx.env.metrics.content_height.unwrap_or(0.0)
    };
    let (start, end) = if inline {
        (&used.margin.left, &used.margin.right)
    } else {
        (&used.margin.top, &used.margin.bottom)
    };
    (
        used::margin_px(start, used.font_size, used.root_font_size, basis).unwrap_or(0.0),
        used::margin_px(end, used.font_size, used.root_font_size, basis).unwrap_or(0.0),
    )
}

fn definite_content(
    spec: &Specified,
    used: &UsedStyle,
    extra: f64,
    basis: Option<f64>,
) -> Option<f64> {
    match resolve_specified(spec, used.font_size, used.root_font_size, basis) {
        SpecifiedPx::Px(value) => Some(match used.box_sizing {
            BoxSizing::BorderBox => (value - extra).max(0.0),
            BoxSizing::ContentBox => value.max(0.0),
        }),
        SpecifiedPx::Auto | SpecifiedPx::None => None,
    }
}

fn reject_auto_margin(used: &UsedStyle) -> Result<(), LayoutError> {
    let auto = [
        &used.margin.top,
        &used.margin.right,
        &used.margin.bottom,
        &used.margin.left,
    ]
    .into_iter()
    .any(|margin| matches!(margin, Specified::Auto));
    if auto {
        Err(LayoutError::unsupported("margin", "auto"))
    } else {
        Ok(())
    }
}

fn clamp_size(value: f64, min: f64, max: Option<f64>) -> f64 {
    match max {
        Some(max) => value.clamp(min, max.max(min)),
        None => value.max(min),
    }
}

fn outer_main(item: &FlexItem<'_>) -> f64 {
    item.hypothetical + item.border_padding_main + item.margin_main_start + item.margin_main_end
}

fn pack(items: &[FlexItem<'_>], main_limit: Option<f64>, wrap: bool, gap: f64) -> Vec<Vec<usize>> {
    if !wrap {
        return vec![(0..items.len()).collect()];
    }
    let Some(limit) = main_limit else {
        return vec![(0..items.len()).collect()];
    };
    let mut lines = Vec::new();
    let mut current = Vec::new();
    let mut used = 0.0;
    for (index, item) in items.iter().enumerate() {
        let gap_before = if current.is_empty() { 0.0 } else { gap };
        if !current.is_empty() && used + gap_before + outer_main(item) > limit + EPS {
            lines.push(std::mem::take(&mut current));
            used = 0.0;
        }
        let gap_before = if current.is_empty() { 0.0 } else { gap };
        used += gap_before + outer_main(item);
        current.push(index);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(Vec::new());
    }
    lines
}

fn flex_line(
    items: &[FlexItem<'_>],
    indexes: &[usize],
    main_limit: Option<f64>,
    gap: f64,
) -> Vec<f64> {
    let Some(limit) = main_limit else {
        return indexes
            .iter()
            .map(|index| items[*index].hypothetical)
            .collect();
    };
    let extras: f64 = indexes
        .iter()
        .map(|index| {
            let item = &items[*index];
            item.border_padding_main + item.margin_main_start + item.margin_main_end
        })
        .sum();
    let gaps = gap * unit_px(indexes.len().saturating_sub(1));
    let available = (limit - gaps - extras).max(0.0);
    let bases: Vec<f64> = indexes.iter().map(|index| items[*index].base).collect();
    let grows: Vec<f64> = indexes.iter().map(|index| items[*index].grow).collect();
    let shrinks: Vec<f64> = indexes.iter().map(|index| items[*index].shrink).collect();
    let mins: Vec<f64> = indexes.iter().map(|index| items[*index].min).collect();
    let maxs: Vec<Option<f64>> = indexes.iter().map(|index| items[*index].max).collect();
    resolve_flexible(&bases, &grows, &shrinks, &mins, &maxs, available)
}

fn resolve_flexible(
    bases: &[f64],
    grows: &[f64],
    shrinks: &[f64],
    mins: &[f64],
    maxs: &[Option<f64>],
    available: f64,
) -> Vec<f64> {
    let count = bases.len();
    let hypothetical: Vec<f64> = (0..count)
        .map(|index| clamp_size(bases[index], mins[index], maxs[index]))
        .collect();
    if (hypothetical.iter().copied().sum::<f64>() - available).abs() <= EPS {
        return hypothetical;
    }
    let growing = hypothetical.iter().copied().sum::<f64>() < available;
    let mut frozen = vec![false; count];
    let mut target = hypothetical.clone();
    for index in 0..count {
        let factor = if growing {
            grows[index]
        } else {
            shrinks[index]
        };
        let violated = if growing {
            bases[index] > hypothetical[index] + EPS
        } else {
            bases[index] + EPS < hypothetical[index]
        };
        if factor <= EPS || violated {
            frozen[index] = true;
            target[index] = hypothetical[index];
        }
    }
    for _ in 0..=count {
        if frozen.iter().all(|item| *item) {
            break;
        }
        let used: f64 = (0..count)
            .map(|index| {
                if frozen[index] {
                    target[index]
                } else {
                    bases[index]
                }
            })
            .sum();
        let free = available - used;
        let weight: f64 = (0..count)
            .filter(|index| !frozen[*index])
            .map(|index| {
                if growing {
                    grows[index]
                } else {
                    shrinks[index] * bases[index]
                }
            })
            .sum();
        if weight <= EPS {
            for index in 0..count {
                if !frozen[index] {
                    target[index] = hypothetical[index];
                    frozen[index] = true;
                }
            }
            break;
        }
        let mut violation = 0.0;
        let mut hit_min = vec![false; count];
        let mut hit_max = vec![false; count];
        for index in 0..count {
            if frozen[index] {
                continue;
            }
            let share = if growing {
                free * grows[index] / weight
            } else {
                free * shrinks[index] * bases[index] / weight
            };
            let unclamped = bases[index] + share;
            let clamped = clamp_size(unclamped, mins[index], maxs[index]);
            let delta = clamped - unclamped;
            if delta > EPS {
                hit_min[index] = true;
            } else if delta < -EPS {
                hit_max[index] = true;
            }
            violation += delta;
            target[index] = clamped;
        }
        if violation.abs() <= EPS {
            break;
        }
        let freeze_min = violation > 0.0;
        for index in 0..count {
            if !frozen[index] && ((freeze_min && hit_min[index]) || (!freeze_min && hit_max[index]))
            {
                frozen[index] = true;
            }
        }
    }
    target
}

fn line_cross_sizes(
    items: &[FlexItem<'_>],
    lines: &[Vec<usize>],
    flexed: &[Vec<f64>],
    ctx: &FlexCtx<'_>,
) -> Result<Vec<f64>, LayoutError> {
    if lines.len() == 1
        && let Some(limit) = ctx.cross_limit
    {
        return Ok(vec![limit]);
    }
    let mut sizes = Vec::with_capacity(lines.len());
    for (line, contents) in lines.iter().zip(flexed) {
        let mut cross = 0.0_f64;
        for (offset, index) in line.iter().enumerate() {
            cross = cross.max(item_outer_cross(&items[*index], contents[offset], ctx)?);
        }
        sizes.push(cross);
    }
    if sizes.len() > 1
        && ctx.align_content == ContentAlign::Stretch
        && let Some(limit) = ctx.cross_limit
    {
        stretch_lines(&mut sizes, limit, ctx.cross_gap);
    }
    Ok(sizes)
}

fn item_outer_cross(
    item: &FlexItem<'_>,
    main_content: f64,
    ctx: &FlexCtx<'_>,
) -> Result<f64, LayoutError> {
    let margin = item.margin_cross_start + item.margin_cross_end;
    if let Some(content) = item.cross_content {
        return Ok(content + item.border_padding_cross + margin);
    }
    if ctx.direction.row {
        let laid = layout_item(item, ctx, Some(main_content), None)?;
        return Ok(laid.fragment.rect.height + margin);
    }
    let (_, max) = block::content_intrinsic(item.element, ctx.env.ctx.fonts, &ctx.inherited)?;
    Ok(max + item.border_padding_cross + margin)
}

fn stretch_lines(sizes: &mut [f64], limit: f64, gap: f64) {
    let gaps = gap * unit_px(sizes.len().saturating_sub(1));
    let used: f64 = sizes.iter().sum();
    let extra = limit - gaps - used;
    if extra > EPS && !sizes.is_empty() {
        let share = extra / unit_px(sizes.len());
        for size in sizes.iter_mut() {
            *size += share;
        }
    }
}

fn block_size(
    ctx: &FlexCtx<'_>,
    items: &[FlexItem<'_>],
    lines: &[Vec<usize>],
    flexed: &[Vec<f64>],
    line_cross: &[f64],
) -> f64 {
    if ctx.direction.row {
        ctx.env
            .metrics
            .content_height
            .unwrap_or_else(|| cross_span(line_cross, ctx.cross_gap))
    } else {
        ctx.env
            .metrics
            .content_height
            .unwrap_or_else(|| main_span(items, lines, flexed, ctx.main_gap))
    }
}

fn cross_span(sizes: &[f64], gap: f64) -> f64 {
    sizes.iter().sum::<f64>() + gap * unit_px(sizes.len().saturating_sub(1))
}

fn main_span(items: &[FlexItem<'_>], lines: &[Vec<usize>], flexed: &[Vec<f64>], gap: f64) -> f64 {
    let mut max_line = 0.0_f64;
    for (line, sizes) in lines.iter().zip(flexed) {
        let mut total = 0.0;
        for (offset, index) in line.iter().enumerate() {
            if offset > 0 {
                total += gap;
            }
            let item = &items[*index];
            total += sizes[offset]
                + item.border_padding_main
                + item.margin_main_start
                + item.margin_main_end;
        }
        max_line = max_line.max(total);
    }
    max_line
}

struct Packed<'a> {
    items: &'a [FlexItem<'a>],
    lines: &'a [Vec<usize>],
    flexed: &'a [Vec<f64>],
    line_cross: &'a [f64],
}

struct FlexOut<'a> {
    fragments: &'a mut Vec<Fragment>,
    containers: &'a mut Vec<LaidQueryContainer>,
}

fn place_lines(
    ctx: &FlexCtx<'_>,
    packed: &Packed<'_>,
    origin_y: f64,
    out: &mut FlexOut<'_>,
) -> Result<(), LayoutError> {
    let content_cross = cross_span(packed.line_cross, ctx.cross_gap);
    let cross_box = ctx.cross_limit.unwrap_or(content_cross);
    let mut cursor = if ctx.wrap.reverse {
        cross_box - content_cross
    } else {
        0.0
    };
    let origin_x = ctx.env.style.border.left + ctx.env.metrics.padding.left;
    for slot in 0..packed.lines.len() {
        if ctx.wrap.reverse {
            cursor += packed.line_cross[slot];
        }
        let cross_at = if ctx.wrap.reverse {
            cursor - packed.line_cross[slot]
        } else {
            cursor
        };
        place_line(ctx, packed, slot, origin_x, origin_y + cross_at, out)?;
        if ctx.wrap.reverse {
            if slot + 1 != packed.lines.len() {
                cursor -= ctx.cross_gap;
            }
        } else {
            cursor += packed.line_cross[slot];
            if slot + 1 != packed.lines.len() {
                cursor += ctx.cross_gap;
            }
        }
    }
    Ok(())
}

fn place_line(
    ctx: &FlexCtx<'_>,
    packed: &Packed<'_>,
    slot: usize,
    origin_x: f64,
    origin_y: f64,
    out: &mut FlexOut<'_>,
) -> Result<(), LayoutError> {
    let indexes = &packed.lines[slot];
    let contents = &packed.flexed[slot];
    let line_cross = packed.line_cross[slot];
    let main_extent = ctx.main_limit.unwrap_or_else(|| {
        main_span(
            packed.items,
            std::slice::from_ref(indexes),
            std::slice::from_ref(contents),
            ctx.main_gap,
        )
    });
    let mut main_cursor = if ctx.direction.reverse {
        main_extent
    } else {
        0.0
    };
    for (offset, index) in indexes.iter().enumerate() {
        let item = &packed.items[*index];
        let content_main = contents[offset];
        let outer =
            content_main + item.border_padding_main + item.margin_main_start + item.margin_main_end;
        if ctx.direction.reverse {
            main_cursor -= outer;
        }
        let margin_cross = item.margin_cross_start + item.margin_cross_end;
        let margin_box = margin_box_cross(item, content_main, line_cross, ctx)?;
        let cross_offset = match ctx.align {
            Align::Start | Align::Stretch => 0.0,
            Align::End => line_cross - margin_box,
            Align::Center => (line_cross - margin_box) / 2.0,
        };
        let border_main = main_cursor + item.margin_main_start;
        let border_cross = cross_offset + item.margin_cross_start;
        let cross_content =
            ((margin_box - margin_cross).max(0.0) - item.border_padding_cross).max(0.0);
        let (x, y, forced_width, forced_height) = if ctx.direction.row {
            (
                origin_x + border_main,
                origin_y + border_cross,
                Some(content_main),
                Some(cross_content),
            )
        } else {
            (
                origin_x + border_cross,
                origin_y + border_main,
                Some(cross_content),
                Some(content_main),
            )
        };
        let mut laid = layout_item(item, ctx, forced_width, forced_height)?;
        shift_fragment(&mut laid.fragment, x, y);
        for container in &mut laid.containers {
            container.path.insert(0, item.index);
        }
        out.containers.append(&mut laid.containers);
        out.fragments.push(laid.fragment);
        if ctx.direction.reverse {
            main_cursor -= ctx.main_gap;
        } else {
            main_cursor += outer + ctx.main_gap;
        }
    }
    Ok(())
}

fn margin_box_cross(
    item: &FlexItem<'_>,
    main_content: f64,
    line_cross: f64,
    ctx: &FlexCtx<'_>,
) -> Result<f64, LayoutError> {
    let margin = item.margin_cross_start + item.margin_cross_end;
    if let Some(content) = item.cross_content {
        return Ok(content + item.border_padding_cross + margin);
    }
    if ctx.align == Align::Stretch {
        return Ok(line_cross);
    }
    item_outer_cross(item, main_content, ctx)
}

fn layout_item(
    item: &FlexItem<'_>,
    ctx: &FlexCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    block::layout_in_context(
        item.element,
        ctx.env,
        &ctx.inherited,
        Role::FlexItem,
        width,
        height,
    )
}
