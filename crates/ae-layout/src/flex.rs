//! Flex layout for `horizontal-tb`.
//!
//! Spec: CSS Flexbox Level 1 §4.2, §7.2.3, §8.1, §8.4, §9, and §9.9.1.
//! `order` sorts items before line packing, `flex-wrap: wrap-reverse` flips the
//! cross-start edge, and `align-content` distributes free space across lines.
//! The automatic minimum size is the content minimum and `flex-basis` accepts
//! the intrinsic keywords. A contiguous text sequence is an anonymous flex
//! item (CSS Flexbox 1 §4); a sequence of only document white space is not
//! rendered. Items are monolithic. Cross-axis `align-self:
//! baseline` (first or last) aligns text baselines within each line and grows
//! the line for the baseline offsets (CSS Box Alignment 3 §9).

use std::rc::Rc;

use ae_base::NodeSlot;
use ae_css::{ComponentValue, Token};
use ae_style::computed::{ComputedStyle, PropertyValue};
use ae_text::{BaseDirection, FontSet};

use crate::block::{self, BoxEnv, FlowState};
use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::flow::{self, EPS, shift_fragment, unit_px};
use crate::fragment::Fragment;
use crate::tree::{ElementNode, LaidQueryContainer};
use crate::used::{
    self, BoxSizing, Display, Inherited, Role, Specified, SpecifiedPx, UsedMargin, UsedStyle,
    resolve_specified,
};

pub(crate) fn layout(
    element: &ElementNode<'_>,
    env: &BoxEnv<'_>,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    LayoutError::check_stack()?;
    let mut ctx = FlexCtx::new(element, env)?;
    let mut items = collect(element, &ctx)?;
    items.sort_by_key(|item| (item.order, item.index));
    let pack_limit = ctx.main_limit.or(if ctx.direction.row {
        None
    } else {
        ctx.env.metrics.max_height
    });
    let lines = pack(&items, pack_limit, ctx.wrap.wrap, ctx.main_gap);
    // Spec: CSS Flexbox Level 1 §9.3 step 6 & §9.7 — when a column flex container
    // has an indefinite main size (`height: auto`) but a definite `min-height` or
    // `max-height`, clamp the container's inner main size against those bounds
    // before resolving flexible lengths, auto margins, and `justify-content`.
    if ctx.main_limit.is_none()
        && !ctx.direction.row
        && (ctx.env.metrics.min_height > EPS || ctx.env.metrics.max_height.is_some())
    {
        let hyp_main = lines
            .iter()
            .map(|line| {
                let items_sum: f64 = line.iter().map(|idx| outer_main(&items[*idx])).sum();
                let gaps = ctx.main_gap * unit_px(line.len().saturating_sub(1));
                items_sum + gaps
            })
            .fold(0.0_f64, f64::max);
        let clamped = clamp_size(
            hyp_main,
            ctx.env.metrics.min_height,
            ctx.env.metrics.max_height,
        );
        if (clamped - hyp_main).abs() > EPS {
            ctx.main_limit = Some(clamped);
        }
    }
    let flexed: Vec<Vec<f64>> = lines
        .iter()
        .map(|line| flex_line(&items, line, ctx.main_limit, ctx.main_gap))
        .collect();
    let line_cross = line_cross_sizes(&items, &lines, &flexed, &ctx)?;
    let packed = Packed {
        items: &items,
        lines: &lines,
        flexed: &flexed,
        line_cross: &line_cross.sizes,
        line_baselines: &line_cross.baselines,
    };
    let origin_y = state.cursor;
    let mut fragments = Vec::new();
    let mut containers = Vec::new();
    place_lines(
        &ctx,
        &packed,
        origin_y,
        &mut FlexOut {
            fragments: &mut fragments,
            containers: &mut containers,
            state,
        },
    )?;
    let block_size = block_size(&ctx, &items, &lines, &flexed, &line_cross.sizes);
    record_out_of_flow_static_positions(element, &ctx, origin_y, block_size, state)?;
    state.children = fragments;
    state.containers = containers;
    state.cursor += block_size;
    state.placed_in_flow = !items.is_empty();
    state.pending = flow::Collapse::zero();
    Ok(())
}

/// Records the hypothetical static position of each out-of-flow child of a flex container.
///
/// Spec: CSS Flexbox Level 1 §4.1 (Absolutely-Positioned Flex Children). The static position
/// aligns the child as if it were the sole flex item in the container, sized to its used
/// border-box dimensions, positioned by `justify-content` and `align-self`/`align-items`.
fn record_out_of_flow_static_positions(
    element: &ElementNode<'_>,
    ctx: &FlexCtx<'_>,
    origin_y: f64,
    block_size: f64,
    state: &mut FlowState,
) -> Result<(), LayoutError> {
    let origin_x = ctx.env.style.border.left + ctx.env.metrics.padding.left;
    let (main_extent, cross_extent) = if ctx.direction.row {
        (ctx.env.metrics.solved.content, block_size)
    } else {
        (block_size, ctx.env.metrics.solved.content)
    };
    let eval_main = |child_main: f64| {
        let (logical, _) = ctx.justify.distribute(main_extent - child_main, 1);
        ctx.main_axis.physical(main_extent, logical, child_main)
    };
    let main_at = eval_main(0.0);
    let main_align = main_at - eval_main(1.0);
    let ltr = ctx.env.style.direction == BaseDirection::Ltr;
    for (index, child) in element.children.iter().enumerate() {
        let crate::tree::Node::Element(node) = child else {
            continue;
        };
        let used = crate::used::resolve_cached(
            node.style,
            &ctx.inherited,
            Some(ctx.env.ctx.cache.as_ref()),
        )?;
        if used.display == Display::None || !used.position.is_out_of_flow() {
            continue;
        }
        let align = self_align(node.style, ctx)?.in_direction(ctx.direction.row);
        let eval_cross = |child_cross: f64| {
            let free = cross_extent - child_cross;
            let logical = match align {
                Align::Start | Align::Stretch | Align::FirstBaseline => 0.0,
                Align::End | Align::LastBaseline => free,
                Align::Center => free / 2.0,
            };
            ctx.cross_axis.physical(cross_extent, logical, child_cross)
        };
        let cross_at = eval_cross(0.0);
        let cross_align = cross_at - eval_cross(1.0);
        let (x, y, align_x, align_y) = if ctx.direction.row {
            (
                origin_x + main_at,
                origin_y + cross_at,
                main_align,
                cross_align,
            )
        } else {
            (
                origin_x + cross_at,
                origin_y + main_at,
                cross_align,
                main_align,
            )
        };
        let inline_align = if ltr { align_x } else { 1.0 - align_x };
        state.record_aligned_static_anchor(vec![index], x, y, ltr, inline_align, align_y);
    }
    Ok(())
}

struct FlexCtx<'a> {
    env: &'a BoxEnv<'a>,
    inherited: Inherited,
    direction: Direction,
    wrap: WrapMode,
    align: Align,
    justify: ContentAlign,
    align_content: ContentAlign,
    main_axis: Axis,
    cross_axis: Axis,
    main_gap: f64,
    cross_gap: f64,
    main_limit: Option<f64>,
    cross_limit: Option<f64>,
    /// Container slot copied onto anonymous text fragments.
    node: Option<NodeSlot>,
    /// Owning pseudo-element tag copied onto anonymous text fragments.
    box_pseudo: Option<ae_style::computed::BoxPseudo>,
}

impl<'a> FlexCtx<'a> {
    fn new(element: &ElementNode<'_>, env: &'a BoxEnv<'a>) -> Result<Self, LayoutError> {
        let direction = flex_direction(element.style)?;
        let wrap = flex_wrap(element.style)?;
        let style = env.style;
        let metrics = env.metrics;
        let definite_height = metrics
            .content_height
            .map(|h| clamp_size(h, metrics.min_height, metrics.max_height));
        let main_basis = if direction.row {
            Some(metrics.solved.content)
        } else {
            definite_height
        };
        let cross_basis = if direction.row {
            definite_height
        } else {
            Some(metrics.solved.content)
        };
        let ltr = style.direction == BaseDirection::Ltr;
        let main_positive = if direction.row {
            if direction.reverse { !ltr } else { ltr }
        } else {
            !direction.reverse
        };
        let cross_positive = if direction.row {
            !wrap.reverse
        } else if wrap.reverse {
            !ltr
        } else {
            ltr
        };
        let align_cross_horizontal = !direction.row;
        let align_cross_positive = cross_positive;
        Ok(Self {
            inherited: env.ctx.inherited.child(style),
            direction,
            wrap,
            align: item_align(
                element.style,
                "align-items",
                align_cross_horizontal,
                align_cross_positive,
            )?
            .in_direction(direction.row),
            justify: content_align(
                element.style,
                "justify-content",
                direction.row,
                main_positive,
            )?,
            align_content: content_align(
                element.style,
                "align-content",
                align_cross_horizontal,
                align_cross_positive,
            )?,
            main_axis: Axis {
                vertical: !direction.row,
                positive: main_positive,
            },
            cross_axis: Axis {
                vertical: direction.row,
                positive: cross_positive,
            },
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
            node: element.node,
            box_pseudo: element.style.box_pseudo,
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
    FirstBaseline,
    LastBaseline,
}

impl Align {
    /// Resolves a cross-axis keyword for a flex direction.
    ///
    /// Spec: CSS Box Alignment 3 §9.2. Baseline groups only exist along an
    /// axis parallel to the inline axis. A column flex container's cross axis
    /// is the inline axis, where the engine has no baseline sets to share, so
    /// baseline alignment falls back to `start`.
    fn in_direction(self, row: bool) -> Self {
        match self {
            Self::FirstBaseline | Self::LastBaseline if !row => Self::Start,
            other => other,
        }
    }

    fn is_baseline(self) -> bool {
        matches!(self, Self::FirstBaseline | Self::LastBaseline)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentAlign {
    Stretch,
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

impl ContentAlign {
    /// Logical start offset and inter-item or inter-line spacing for `free` space.
    ///
    /// Spec: CSS Box Alignment Level 3 §5.2. `stretch` never reaches this
    /// point on the cross axis because [`stretch_lines`] resizes the lines
    /// first. On the main axis flex growth consumes free space before this
    /// step, and stretch behaves as start. Negative free space uses the
    /// distribution fallbacks for the alignment keyword.
    fn distribute(self, free: f64, lines: usize) -> (f64, f64) {
        let count = unit_px(lines);
        if lines <= 1 || free <= EPS {
            return match self {
                Self::End => (free, 0.0),
                Self::Center | Self::SpaceAround | Self::SpaceEvenly => (free / 2.0, 0.0),
                Self::Stretch | Self::Start | Self::SpaceBetween => (0.0, 0.0),
            };
        }
        match self {
            Self::Stretch | Self::Start => (0.0, 0.0),
            Self::End => (free, 0.0),
            Self::Center => (free / 2.0, 0.0),
            Self::SpaceBetween => (0.0, free / (count - 1.0)),
            Self::SpaceAround => {
                let share = free / count;
                (share / 2.0, share)
            }
            Self::SpaceEvenly => {
                let share = free / (count + 1.0);
                (share, share)
            }
        }
    }
}

/// Physical axis direction for a logical flex axis in `horizontal-tb`.
///
/// `positive` means the logical start-to-end direction is left-to-right or
/// top-to-bottom. Otherwise it is right-to-left or bottom-to-top.
///
/// Spec: CSS Flexbox Level 1 Appendix A.
#[derive(Clone, Copy)]
struct Axis {
    vertical: bool,
    positive: bool,
}

impl Axis {
    /// Converts a border edge's logical axis position into physical
    /// coordinates relative to the physical minimum edge of `extent`.
    fn physical(self, extent: f64, logical: f64, size: f64) -> f64 {
        if self.positive {
            logical
        } else {
            extent - logical - size
        }
    }
}

enum ItemContent<'a> {
    Element(&'a ElementNode<'a>),
    Text(String),
}

struct FlexItem<'a> {
    index: usize,
    order: i32,
    content: ItemContent<'a>,
    align: Align,
    grow: f64,
    shrink: f64,
    base: f64,
    min: f64,
    max: Option<f64>,
    hypothetical: f64,
    margin_main_start: UsedMargin,
    margin_main_end: UsedMargin,
    margin_cross_start: UsedMargin,
    margin_cross_end: UsedMargin,
    border_padding_main: f64,
    border_padding_cross: f64,
    cross_content: Option<f64>,
    cross_min: f64,
    cross_max: Option<f64>,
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

fn item_align(
    style: &ComputedStyle,
    name: &str,
    horizontal_axis: bool,
    axis_positive: bool,
) -> Result<Align, LayoutError> {
    let keyword = align_value(style, name)?;
    align_keyword(name, &keyword, horizontal_axis, axis_positive)
}

/// Reads an alignment property, joining multi-keyword baseline values.
///
/// Spec: CSS Box Alignment 3 §4.2. `first baseline` and `last baseline` are
/// `<baseline-position>` values made of two identifiers, so a computed style
/// carries them as raw tokens rather than a single keyword.
pub(crate) fn align_value(style: &ComputedStyle, name: &str) -> Result<String, LayoutError> {
    match style.get(name) {
        None => Ok("normal".to_owned()),
        Some(PropertyValue::Keyword(keyword)) => Ok(keyword.clone()),
        Some(PropertyValue::Tokens(tokens)) => {
            let mut value = String::new();
            for token in tokens {
                match token {
                    ComponentValue::PreservedToken(Token::Whitespace) => {}
                    ComponentValue::PreservedToken(Token::Ident(ident)) => {
                        if !value.is_empty() {
                            value.push(' ');
                        }
                        value.push_str(&ident.to_ascii_lowercase());
                    }
                    other => {
                        return Err(LayoutError::unsupported(
                            name,
                            &ae_css::parser::serialize_component_values(std::slice::from_ref(
                                other,
                            )),
                        ));
                    }
                }
            }
            Ok(value)
        }
        Some(other) => Err(LayoutError::unsupported(name, &other.serialize())),
    }
}

/// Spec: CSS Box Alignment 3 §§4.2, 4.4, 5.1.
fn align_keyword(
    name: &str,
    keyword: &str,
    horizontal_axis: bool,
    axis_positive: bool,
) -> Result<Align, LayoutError> {
    // `safe` / `unsafe` only choose an overflow fallback; alignment stays unchanged.
    let keyword = keyword
        .strip_prefix("safe ")
        .or_else(|| keyword.strip_prefix("unsafe "))
        .unwrap_or(keyword);
    Ok(match keyword {
        "normal" | "stretch" => Align::Stretch,
        "flex-start" | "start" | "self-start" => Align::Start,
        "flex-end" | "end" | "self-end" => Align::End,
        "left" => {
            if horizontal_axis && !axis_positive {
                Align::End
            } else {
                Align::Start
            }
        }
        "right" => {
            if horizontal_axis {
                if axis_positive {
                    Align::End
                } else {
                    Align::Start
                }
            } else {
                Align::Start
            }
        }
        "center" => Align::Center,
        // Spec: CSS Box Alignment 3 §4.2. `baseline` computes to `first baseline`.
        "baseline" | "first baseline" => Align::FirstBaseline,
        "last baseline" => Align::LastBaseline,
        other => return Err(LayoutError::unsupported(name, other)),
    })
}

/// Resolves one item's cross-axis self-alignment.
///
/// Spec: CSS Flexbox Level 1 §8.3. `align-self: auto` uses the container's
/// `align-items` value.
fn self_align(style: &ComputedStyle, ctx: &FlexCtx<'_>) -> Result<Align, LayoutError> {
    if style.get("align-self").is_none() {
        return Ok(ctx.align);
    }
    let keyword = align_value(style, "align-self")?;
    if keyword == "auto" {
        return Ok(ctx.align);
    }
    align_keyword(
        "align-self",
        &keyword,
        !ctx.direction.row,
        ctx.cross_axis.positive,
    )
}

/// Spec: CSS Flexbox §8.2 and §8.4, Box Alignment 3 §§4.4, 5.1–5.3.
fn content_align(
    style: &ComputedStyle,
    name: &str,
    horizontal_axis: bool,
    axis_positive: bool,
) -> Result<ContentAlign, LayoutError> {
    let value = align_value(style, name)?;
    let value = value
        .strip_prefix("safe ")
        .or_else(|| value.strip_prefix("unsafe "))
        .unwrap_or(&value);
    Ok(match value {
        "normal" | "stretch" => ContentAlign::Stretch,
        "flex-start" | "start" | "baseline" | "first baseline" | "last baseline" => {
            ContentAlign::Start
        }
        "left" => {
            if horizontal_axis && !axis_positive {
                ContentAlign::End
            } else {
                ContentAlign::Start
            }
        }
        "flex-end" | "end" => ContentAlign::End,
        "right" => {
            if horizontal_axis {
                if axis_positive {
                    ContentAlign::End
                } else {
                    ContentAlign::Start
                }
            } else {
                ContentAlign::Start
            }
        }
        "center" => ContentAlign::Center,
        "space-between" => ContentAlign::SpaceBetween,
        "space-around" => ContentAlign::SpaceAround,
        "space-evenly" => ContentAlign::SpaceEvenly,
        other => return Err(LayoutError::unsupported(name, other)),
    })
}

fn collect<'a>(
    element: &'a ElementNode<'a>,
    ctx: &FlexCtx<'_>,
) -> Result<Vec<FlexItem<'a>>, LayoutError> {
    let mut items = Vec::new();
    for child in crate::anonymous::flow_children(&element.children) {
        match child {
            crate::anonymous::Child::Text(run) => items.push(flex_text_item(run, ctx)?),
            crate::anonymous::Child::Element {
                index,
                element: child,
            } => {
                let used = crate::used::resolve_cached(
                    child.style,
                    &ctx.inherited,
                    Some(ctx.env.ctx.cache.as_ref()),
                )?;
                if used.display == Display::None || used.position.is_out_of_flow() {
                    continue;
                }
                // Spec: CSS Flexbox 1 §4 — `float` does not apply to a flex
                // item and does not take it out-of-flow. A float inherited
                // from a float-based layout is ignored, not refused.
                items.push(flex_item(index, child, &used, ctx)?);
            }
        }
    }
    Ok(items)
}

/// Anonymous flex item for one text sequence.
///
/// Spec: CSS Flexbox 1 §4 and §9.2. The item's margins, borders, and padding
/// are the initial zeros. `flex` is the initial `0 1 auto`, so a row item's
/// base is its max-content size and its minimum is its min-content size. A
/// column item's base is the block size of that text at the available cross
/// size.
fn flex_text_item<'a>(
    run: crate::anonymous::TextRun,
    ctx: &FlexCtx<'_>,
) -> Result<FlexItem<'a>, LayoutError> {
    let (min_content, max_content) = crate::inline::measure_text_cached(
        &run.source,
        ctx.env.style,
        ctx.env.ctx.fonts,
        Some(ctx.env.ctx.cache.as_ref()),
    )?;
    let base = if ctx.direction.row {
        max_content
    } else {
        layout_text_item(&run.source, ctx, ctx.cross_limit, None)?
            .fragment
            .rect
            .height
    };
    let min = if ctx.direction.row { min_content } else { base };
    Ok(FlexItem {
        index: run.index,
        order: 0,
        content: ItemContent::Text(run.source),
        align: ctx.align,
        grow: 0.0,
        shrink: 1.0,
        base,
        min,
        max: None,
        hypothetical: clamp_size(base, min, None),
        margin_main_start: zero_margin(),
        margin_main_end: zero_margin(),
        margin_cross_start: zero_margin(),
        margin_cross_end: zero_margin(),
        border_padding_main: 0.0,
        border_padding_cross: 0.0,
        cross_content: None,
        cross_min: 0.0,
        cross_max: None,
    })
}

fn zero_margin() -> UsedMargin {
    UsedMargin {
        fixed: 0.0,
        auto: false,
    }
}

fn layout_text_item(
    text: &str,
    ctx: &FlexCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    let fragment = crate::anonymous::layout_text(&crate::anonymous::TextLayout {
        text,
        used: ctx.env.style,
        inherited: &ctx.inherited,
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

struct FlexItemAxes<'a> {
    main_spec: &'a Specified,
    cross_spec: &'a Specified,
    main_extra: f64,
    cross_extra: f64,
    ratio_main: Option<f64>,
}

fn flex_item_base_and_min<'a>(
    element: &'a ElementNode<'a>,
    used: &UsedStyle,
    ctx: &FlexCtx<'_>,
    axes: &FlexItemAxes<'_>,
) -> Result<(f64, f64, Option<f64>), LayoutError> {
    let FlexItemAxes {
        main_spec,
        cross_spec,
        main_extra,
        cross_extra,
        ratio_main,
    } = *axes;
    let row = ctx.direction.row;
    let main_basis = if row {
        Some(ctx.env.metrics.solved.content)
    } else {
        ctx.main_limit
    };
    let intrinsic = flex_basis_intrinsic(element.style).or_else(|| specified_intrinsic(main_spec));
    let definite_main = definite_content(main_spec, used, main_extra, main_basis);
    let mut measured_inline_intrinsic = None;
    let mut inline_intrinsic = || -> Result<(f64, f64), LayoutError> {
        if let Some(pair) = measured_inline_intrinsic {
            return Ok(pair);
        }
        let pair = content_inline_intrinsic(element, ctx)?;
        measured_inline_intrinsic = Some(pair);
        Ok(pair)
    };
    let mut measured_block_height = None;
    let base = match intrinsic {
        Some(kind) => intrinsic_main(element, used, kind, ctx, row, cross_extra, cross_spec)?,
        None => match definite_main {
            Some(value) => value,
            None if row => {
                // Spec: CSS Flexbox Level 1 §9.2 step 3B — when the item has an
                // intrinsic/preferred `aspect-ratio`, a `content`/`auto` flex
                // basis, and a definite cross size, compute the flex base size
                // from the used cross size and aspect ratio.
                if let Some(transferred) = ratio_main {
                    transferred
                } else {
                    inline_intrinsic()?.1
                }
            }
            None => {
                if let Some(transferred) = ratio_main
                    && (element.children.is_empty()
                        || used.overflow != crate::used::OverflowAxes::Visible)
                {
                    measured_block_height = Some(transferred);
                    transferred
                } else {
                    let h = measure_block_main(element, used, ctx, cross_extra, cross_spec)?;
                    measured_block_height = Some(h);
                    h
                }
            }
        },
    };
    let (minimum, maximum) = if row {
        (&used.min_width, &used.max_width)
    } else {
        (&used.min_height, &used.max_height)
    };
    // Spec: CSS Sizing 3 §4.1 & CSS Flexbox Level 1 §4.5 — resolve intrinsic
    // keywords (`min-content` / `max-content` / `fit-content`) on row-axis
    // `min-width` and `max-width` bounds as well as definite lengths.
    let max = resolve_main_bound(
        maximum,
        row,
        used,
        main_extra,
        main_basis,
        &mut inline_intrinsic,
    )?;
    let explicit_min = resolve_main_bound(
        minimum,
        row,
        used,
        main_extra,
        main_basis,
        &mut inline_intrinsic,
    )?;
    // Spec: CSS Flexbox Level 1 §4.5 (Automatic Minimum Size of Flex Items).
    // A scroll container has automatic minimum size 0; otherwise an `auto`
    // minimum size resolves along the main axis (inline for row, block height
    // for column), using the transferred size suggestion for aspect-ratio items
    // and capping by the item's specified main size and max size.
    let min = match explicit_min {
        Some(value) => value,
        None if establishes_scroll_container(element.style) => 0.0,
        None => {
            let content_min = if row {
                match ratio_main {
                    Some(transferred) if element.children.is_empty() => transferred,
                    Some(transferred) => inline_intrinsic()?.0.min(transferred),
                    None => inline_intrinsic()?.0,
                }
            } else if let Some(h) = measured_block_height {
                h
            } else {
                measure_block_main(element, used, ctx, cross_extra, cross_spec)?
            };
            let size_spec = if row { &used.width } else { &used.height };
            let specified_cap = definite_content(size_spec, used, main_extra, main_basis);
            let mut auto_min = specified_cap.map_or(content_min, |s| content_min.min(s));
            if let Some(max_cap) = max {
                auto_min = auto_min.min(max_cap);
            }
            auto_min
        }
    };
    Ok((base, min, max))
}

/// Spec: CSS Flexbox Level 1 §9.2 step 3B & CSS Sizing 4 §5.1 — transfers a
/// clamped definite (or stretched) cross content size across `aspect-ratio`
/// into the item's main content size, honoring `box-sizing`.
fn transferred_main_from_cross(
    used: &UsedStyle,
    cross_content: Option<f64>,
    main_extra: f64,
    cross_extra: f64,
    row: bool,
) -> Option<f64> {
    let ratio = used.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0)?;
    let clamped_cross = cross_content?;
    let transferred = match used.box_sizing {
        crate::used::BoxSizing::BorderBox => {
            let outer = clamped_cross + cross_extra;
            if row {
                outer * ratio - main_extra
            } else {
                outer / ratio - main_extra
            }
        }
        crate::used::BoxSizing::ContentBox => {
            if row {
                clamped_cross * ratio
            } else {
                clamped_cross / ratio
            }
        }
    };
    Some(transferred.max(0.0))
}

fn specified_intrinsic(spec: &Specified) -> Option<Intrinsic> {
    match spec {
        Specified::MinContent => Some(Intrinsic::MinContent),
        Specified::MaxContent => Some(Intrinsic::MaxContent),
        Specified::FitContent => Some(Intrinsic::FitContent),
        Specified::Auto | Specified::None | Specified::Length(_) => None,
    }
}

fn resolve_main_bound(
    spec: &Specified,
    row: bool,
    used: &UsedStyle,
    main_extra: f64,
    main_basis: Option<f64>,
    inline_intrinsic: &mut impl FnMut() -> Result<(f64, f64), LayoutError>,
) -> Result<Option<f64>, LayoutError> {
    if row {
        match spec {
            Specified::MinContent => return Ok(Some(inline_intrinsic()?.0.max(0.0))),
            Specified::MaxContent => return Ok(Some(inline_intrinsic()?.1.max(0.0))),
            Specified::FitContent => {
                let (lo, hi) = inline_intrinsic()?;
                let avail = main_basis.map_or(hi, |basis| (basis - main_extra).max(0.0));
                return Ok(Some(lo.max(avail.min(hi.max(lo))).max(0.0)));
            }
            Specified::Auto | Specified::None | Specified::Length(_) => {}
        }
    }
    Ok(definite_content(spec, used, main_extra, main_basis))
}

fn flex_item<'a>(
    index: usize,
    element: &'a ElementNode<'a>,
    used: &UsedStyle,
    ctx: &FlexCtx<'_>,
) -> Result<FlexItem<'a>, LayoutError> {
    let row = ctx.direction.row;
    let intrinsic = flex_basis_intrinsic(element.style);
    let basis = match (intrinsic, element.style.get("flex-basis")) {
        (None, Some(value)) => used::absolutize_specified(
            element.style,
            used::specified_from(value, false, "flex-basis")?,
        ),
        _ => Specified::Auto,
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
    let cross_basis = if row {
        ctx.cross_limit
    } else {
        Some(ctx.env.metrics.solved.content)
    };
    let main_extra = axis_padding_border(used, ctx, row);
    let cross_extra = axis_padding_border(used, ctx, !row);
    let (margin_main_start, margin_main_end) = axis_margins(used, ctx, ctx.main_axis);
    let (margin_cross_start, margin_cross_end) = axis_margins(used, ctx, ctx.cross_axis);
    let align = self_align(element.style, ctx)?.in_direction(ctx.direction.row);
    let (cross_min_spec, cross_max_spec) = if row {
        (&used.min_height, &used.max_height)
    } else {
        (&used.min_width, &used.max_width)
    };
    let cross_min = definite_content(cross_min_spec, used, cross_extra, cross_basis).unwrap_or(0.0);
    let cross_max = definite_content(cross_max_spec, used, cross_extra, cross_basis);
    // Spec: CSS Flexbox Level 1 §9.4 step 7 — clamp a definite cross size to
    // the item's min/max cross-size properties before line cross sizing and
    // cross-axis auto margin distribution.
    let cross_content = definite_content(&cross_spec, used, cross_extra, cross_basis)
        .map(|size| clamp_size(size, cross_min, cross_max));
    let stretched_cross = if cross_content.is_none()
        && matches!(cross_spec, Specified::Auto)
        && align == Align::Stretch
        && !margin_cross_start.auto
        && !margin_cross_end.auto
        && !ctx.wrap.wrap
    {
        ctx.cross_limit.map(|limit| {
            let avail =
                (limit - cross_extra - margin_cross_start.fixed - margin_cross_end.fixed).max(0.0);
            clamp_size(avail, cross_min, cross_max)
        })
    } else {
        None
    };
    let ratio_main = transferred_main_from_cross(
        used,
        cross_content.or(stretched_cross),
        main_extra,
        cross_extra,
        row,
    );
    let (base, min, max) = flex_item_base_and_min(
        element,
        used,
        ctx,
        &FlexItemAxes {
            main_spec: &main_spec,
            cross_spec: &cross_spec,
            main_extra,
            cross_extra,
            ratio_main,
        },
    )?;
    Ok(FlexItem {
        index,
        order: used::integer_of(element.style, "order", 0)?,
        align,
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
        cross_content,
        cross_min,
        cross_max,
        content: ItemContent::Element(element),
    })
}

pub(crate) fn establishes_scroll_container(style: &ComputedStyle) -> bool {
    // Spec: CSS Flexbox Level 1 §4.5 & CSS Overflow 3 §2.1 (`hidden`/`scroll`/`auto`
    // form a scroll container whose automatic minimum size defaults to 0).
    for prop in ["overflow-x", "overflow-y"] {
        if let Some(PropertyValue::Keyword(kw)) = style.get(prop)
            && matches!(kw.as_str(), "hidden" | "scroll" | "auto")
        {
            return true;
        }
    }
    false
}

fn measure_block_main(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    ctx: &FlexCtx<'_>,
    cross_extra: f64,
    cross_spec: &Specified,
) -> Result<f64, LayoutError> {
    let cross_basis = Some(ctx.env.metrics.solved.content);
    let (cross_start, cross_end) = axis_margins(used, ctx, ctx.cross_axis);
    let fixed_cross_margins = cross_start.fixed + cross_end.fixed;
    let cross_min =
        definite_content(&used.min_width, used, cross_extra, cross_basis).unwrap_or(0.0);
    let cross_max = definite_content(&used.max_width, used, cross_extra, cross_basis);
    let forced_cross = definite_content(cross_spec, used, cross_extra, cross_basis)
        .or_else(|| {
            ctx.cross_limit
                .map(|limit| (limit - cross_extra - fixed_cross_margins).max(0.0))
        })
        .map(|width| clamp_size(width, cross_min, cross_max));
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
    pad(used, false, ctx.env.metrics.solved.content)
}

/// Returns border plus padding on one physical axis.
///
/// Spec: CSS Flexbox Level 1 §4.2. In horizontal writing modes, even vertical
/// percentage padding on a flex item resolves against the containing block's
/// inline size.
fn axis_padding_border(used: &UsedStyle, ctx: &FlexCtx<'_>, inline: bool) -> f64 {
    let border = if inline {
        used.border.horizontal()
    } else {
        used.border.vertical()
    };
    border + pad(used, inline, ctx.env.metrics.solved.content)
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

/// Maps physical margin longhands onto a logical flex axis.
///
/// Spec: CSS Flexbox Level 1 §4.2 and Appendix A. Percentages use the
/// containing block's inline size in horizontal writing modes. `auto` stays
/// marked as `auto`; it is treated as zero only while flex bases, flexible
/// lengths, and line sizes are calculated (CSS Flexbox Level 1 §8.1).
fn axis_margins(used: &UsedStyle, ctx: &FlexCtx<'_>, axis: Axis) -> (UsedMargin, UsedMargin) {
    let basis = ctx.env.metrics.solved.content;
    let font = used.font_size;
    let root = used.root_font_size;
    let top = used::margin_edge(&used.margin.top, font, root, basis);
    let right = used::margin_edge(&used.margin.right, font, root, basis);
    let bottom = used::margin_edge(&used.margin.bottom, font, root, basis);
    let left = used::margin_edge(&used.margin.left, font, root, basis);
    match (axis.vertical, axis.positive) {
        (true, true) => (top, bottom),
        (true, false) => (bottom, top),
        (false, true) => (left, right),
        (false, false) => (right, left),
    }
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

fn clamp_size(value: f64, min: f64, max: Option<f64>) -> f64 {
    match max {
        Some(max) => value.clamp(min, max.max(min)),
        None => value.max(min),
    }
}

/// Intrinsic keywords accepted by `flex-basis`.
///
/// Spec: CSS Flexbox Level 1 §7.2.3.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Intrinsic {
    MinContent,
    MaxContent,
    FitContent,
    Content,
}

fn flex_basis_intrinsic(style: &ComputedStyle) -> Option<Intrinsic> {
    let PropertyValue::Keyword(keyword) = style.get("flex-basis")? else {
        return None;
    };
    match keyword.as_str() {
        "content" => Some(Intrinsic::Content),
        "min-content" => Some(Intrinsic::MinContent),
        "max-content" => Some(Intrinsic::MaxContent),
        "fit-content" => Some(Intrinsic::FitContent),
        _ => None,
    }
}

/// Resolves an intrinsic `flex-basis` keyword to a content-box main size.
///
/// Spec: CSS Flexbox Level 1 §7.2.3 and §9.9.1. `content` sizes from the
/// item's own content, `min-content` and `max-content` pick the matching
/// inline-axis contribution, and `fit-content` uses the max-content size
/// because the available space is not known while bases are resolved. In the
/// block axis the item is measured with the same content pass used for an
/// automatic basis: the engine does not track block-axis min/max-content sizes
/// separately.
fn intrinsic_main(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    kind: Intrinsic,
    ctx: &FlexCtx<'_>,
    row: bool,
    cross_extra: f64,
    cross_spec: &Specified,
) -> Result<f64, LayoutError> {
    if !row {
        return measure_block_main(element, used, ctx, cross_extra, cross_spec);
    }
    let (min, max) = content_inline_intrinsic(element, ctx)?;
    Ok(match kind {
        Intrinsic::MinContent => min,
        Intrinsic::MaxContent | Intrinsic::FitContent | Intrinsic::Content => max,
    })
}

fn content_inline_intrinsic(
    element: &ElementNode<'_>,
    ctx: &FlexCtx<'_>,
) -> Result<(f64, f64), LayoutError> {
    inline_intrinsic_cached(
        element,
        ctx.env.ctx.fonts,
        &ctx.inherited,
        Some(ctx.env.ctx.cache.as_ref()),
    )
}

pub(crate) fn inline_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    LayoutError::check_stack()?;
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
    } else if matches!(used.display, Display::Grid | Display::InlineGrid) {
        crate::grid::inline_intrinsic_cached(element, fonts, inherited, cache)?
    } else if !matches!(used.display, Display::Flex | Display::InlineFlex) {
        block::flow_content_intrinsic_cached(element, fonts, inherited, cache)?
    } else {
        let next = inherited.child(&used);
        let row = flex_direction(element.style)?.row;
        let wrap = flex_wrap(element.style)?.wrap;
        let gap = used::gap_px(
            element.style,
            if row { "column-gap" } else { "row-gap" },
            used.font_size,
            used.root_font_size,
            None,
        )?;
        let mut largest_min = 0.0_f64;
        let mut sum_min = 0.0_f64;
        let mut total_max = 0.0_f64;
        let mut count = 0usize;
        for child in crate::anonymous::flow_children(&element.children) {
            let (min, max) = match child {
                crate::anonymous::Child::Text(run) => {
                    crate::inline::measure_text_cached(&run.source, &used, fonts, cache)?
                }
                crate::anonymous::Child::Element { element: child, .. } => {
                    let child_used = crate::used::resolve_cached(child.style, &next, cache)?;
                    if child_used.display == Display::None || child_used.position.is_out_of_flow() {
                        continue;
                    }
                    // Spec: CSS Flexbox 1 §4 & §4.5 — a flex item's `float` has no effect,
                    // and a scroll container with `min-width: auto` has content min size 0.
                    let (mut min, max) = block::margin_box_intrinsic_cached(
                        child,
                        &child_used,
                        fonts,
                        &next,
                        cache,
                    )?;
                    if row
                        && matches!(child_used.min_width, Specified::Auto)
                        && establishes_scroll_container(child.style)
                    {
                        min = block::horizontal_margin_box_extra(&child_used);
                    }
                    (min, max)
                }
            };
            largest_min = largest_min.max(min);
            sum_min += min;
            total_max = if row {
                total_max + max
            } else {
                total_max.max(max)
            };
            count += 1;
        }
        let gap_total = if count > 1 {
            gap * unit_px(count - 1)
        } else {
            0.0
        };
        let min = if row && !wrap {
            sum_min + gap_total
        } else {
            largest_min
        };
        let max = if row {
            total_max + gap_total
        } else {
            total_max
        };
        (min, max)
    };
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 0, inherited, size);
    }
    Ok(size)
}

fn outer_main(item: &FlexItem<'_>) -> f64 {
    item.hypothetical
        + item.border_padding_main
        + item.margin_main_start.fixed
        + item.margin_main_end.fixed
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
            item.border_padding_main + item.margin_main_start.fixed + item.margin_main_end.fixed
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

/// Cross-axis size of every flex line, with each line's baseline groups.
struct LineCross {
    sizes: Vec<f64>,
    baselines: Vec<LineBaselines>,
}

/// Extents of one baseline-sharing group.
#[derive(Clone, Copy, Default)]
pub(crate) struct BaselineGroup {
    /// Largest distance from an item's cross-start margin edge to its baseline.
    pub(crate) start: f64,
    /// Largest distance from the baseline to the item's cross-end margin edge.
    pub(crate) end: f64,
}

impl BaselineGroup {
    pub(crate) fn add(&mut self, start: f64, end: f64) {
        self.start = self.start.max(start);
        self.end = self.end.max(end);
    }

    /// Distance the group occupies along the cross axis.
    pub(crate) fn span(self) -> f64 {
        self.start + self.end
    }
}

/// Baseline groups of one flex line, in line-local cross-axis coordinates.
#[derive(Clone, Copy, Default)]
struct LineBaselines {
    /// The line's first-baseline group, when some item participates in one.
    first: Option<BaselineGroup>,
    /// The line's last-baseline group, when some item participates in one.
    last: Option<BaselineGroup>,
}

/// Sizes each flex line's cross axis.
///
/// Spec: CSS Flexbox Level 1 §9.4. A single-line container with a definite
/// cross size gives its only line the container's inner cross size. A
/// multi-line container sizes lines from their items, then `align-content:
/// stretch` grows them to fill the container. Baseline-aligned items
/// contribute the extent of their baseline-sharing group instead of their own
/// outer size (CSS Box Alignment 3 §9.3).
fn line_cross_sizes(
    items: &[FlexItem<'_>],
    lines: &[Vec<usize>],
    flexed: &[Vec<f64>],
    ctx: &FlexCtx<'_>,
) -> Result<LineCross, LayoutError> {
    let single_definite = lines.len() == 1 && !ctx.wrap.wrap;
    let limit = single_definite.then_some(ctx.cross_limit).flatten();
    if let Some(limit) = limit
        && !items.iter().any(|item| item.align.is_baseline())
    {
        return Ok(LineCross {
            sizes: vec![limit],
            baselines: vec![LineBaselines::default()],
        });
    }
    let mut sizes = Vec::with_capacity(lines.len());
    let mut baselines = Vec::with_capacity(lines.len());
    for (line, contents) in lines.iter().zip(flexed) {
        let mut cross = 0.0_f64;
        let mut line_baselines = LineBaselines::default();
        for (offset, index) in line.iter().enumerate() {
            let item = &items[*index];
            let outer = item_outer_cross(item, contents[offset], ctx)?;
            cross = cross.max(outer);
            if !item.align.is_baseline() {
                continue;
            }
            let Some(span) = item_baseline_span(item, contents[offset], ctx)? else {
                continue;
            };
            let group = if item.align == Align::LastBaseline {
                line_baselines.last.get_or_insert(BaselineGroup::default())
            } else {
                line_baselines.first.get_or_insert(BaselineGroup::default())
            };
            let start = if item.align == Align::LastBaseline {
                span.last
            } else {
                span.first
            };
            group.add(start, span.outer - start);
        }
        if let Some(group) = line_baselines.first {
            cross = cross.max(group.span());
        }
        if let Some(group) = line_baselines.last {
            cross = cross.max(group.span());
        }
        sizes.push(cross);
        baselines.push(line_baselines);
    }
    if let Some(limit) = limit {
        sizes[0] = limit;
    } else if single_definite
        && !sizes.is_empty()
        && ctx.direction.row
        && (ctx.env.metrics.min_height > EPS || ctx.env.metrics.max_height.is_some())
    {
        // Spec: CSS Flexbox Level 1 §9.4 step 10 — a single-line flex container
        // with an indefinite cross size clamps its sole line's cross size to the
        // container's computed min/max cross-size properties.
        sizes[0] = clamp_size(
            sizes[0],
            ctx.env.metrics.min_height,
            ctx.env.metrics.max_height,
        );
    }
    let stretch_target = ctx.cross_limit.or_else(|| {
        if ctx.direction.row
            && (ctx.env.metrics.min_height > EPS || ctx.env.metrics.max_height.is_some())
        {
            let content_cross = cross_span(&sizes, ctx.cross_gap);
            Some(clamp_size(
                content_cross,
                ctx.env.metrics.min_height,
                ctx.env.metrics.max_height,
            ))
        } else {
            None
        }
    });
    if ctx.wrap.wrap
        && ctx.align_content == ContentAlign::Stretch
        && let Some(limit) = stretch_target
    {
        stretch_lines(&mut sizes, limit, ctx.cross_gap);
    }
    Ok(LineCross { sizes, baselines })
}

/// One item's first and last baseline offsets plus outer cross size.
struct BaselineSpan {
    /// Distance from the item's cross-start margin edge to its first baseline.
    first: f64,
    /// Distance from the item's cross-start margin edge to its last baseline.
    last: f64,
    /// Margin-box cross size.
    outer: f64,
}

/// Measures a flex item's baselines along the cross axis.
///
/// Spec: CSS Box Alignment 3 §9.1. The first/last baseline set of a block
/// container is taken from its first/last line box; a flex item with no line
/// box synthesizes its baseline from the line-under (block-end) border edge.
fn item_baseline_span(
    item: &FlexItem<'_>,
    main_content: f64,
    ctx: &FlexCtx<'_>,
) -> Result<Option<BaselineSpan>, LayoutError> {
    if !ctx.direction.row {
        return Ok(None);
    }
    let laid = layout_item(item, ctx, Some(main_content), item.cross_content)?;
    let border_cross = laid.fragment.rect.height;
    let top = laid.fragment.rect.y;
    let (first, last) = first_last_baseline(&laid.fragment)
        .map_or((border_cross, border_cross), |(first, last)| {
            (first - top, last - top)
        });
    let margin_start = item.margin_cross_start.fixed;
    let outer = border_cross + margin_start + item.margin_cross_end.fixed;
    let (first, last) = if ctx.cross_axis.positive {
        (first, last)
    } else {
        (border_cross - first, border_cross - last)
    };
    Ok(Some(BaselineSpan {
        first: margin_start + first,
        last: margin_start + last,
        outer,
    }))
}

/// First and last alphabetic baselines of a laid-out fragment.
///
/// Spec: CSS Box Alignment 3 §9.1. The values are in the fragment's own
/// coordinate space, so a gap to `fragment.rect.y` gives the distance from the
/// border-box top. Shared by flex and grid baseline alignment.
pub(crate) fn first_last_baseline(fragment: &Fragment) -> Option<(f64, f64)> {
    fn walk(fragment: &Fragment, first: &mut Option<f64>, last: &mut Option<f64>) {
        for glyph in &fragment.glyphs {
            first.get_or_insert(glyph.y);
            *last = Some(glyph.y);
        }
        for child in &fragment.children {
            walk(child, first, last);
        }
    }
    let mut first = None;
    let mut last = None;
    walk(fragment, &mut first, &mut last);
    first.map(|first| (first, last.unwrap_or(first)))
}

fn item_outer_cross(
    item: &FlexItem<'_>,
    main_content: f64,
    ctx: &FlexCtx<'_>,
) -> Result<f64, LayoutError> {
    let margin = item.margin_cross_start.fixed + item.margin_cross_end.fixed;
    if let Some(content) = item.cross_content {
        return Ok(content + item.border_padding_cross + margin);
    }
    if ctx.direction.row {
        let laid = layout_item(item, ctx, Some(main_content), None)?;
        let content = clamp_size(
            (laid.fragment.rect.height - item.border_padding_cross).max(0.0),
            item.cross_min,
            item.cross_max,
        );
        return Ok(content + item.border_padding_cross + margin);
    }
    let (min, max) = match &item.content {
        ItemContent::Element(element) => content_inline_intrinsic(element, ctx)?,
        ItemContent::Text(text) => crate::inline::measure_text_cached(
            text,
            ctx.env.style,
            ctx.env.ctx.fonts,
            Some(ctx.env.ctx.cache.as_ref()),
        )?,
    };
    // Spec: CSS Flexbox Level 1 §9.4. The hypothetical cross size is
    // fit-content for an automatic cross size in a column container, clamped
    // by the item's min/max cross-size properties.
    let content = match ctx.cross_limit {
        Some(limit) => {
            let available = (limit - item.border_padding_cross - margin).max(0.0);
            min.max(available).min(max.max(min))
        }
        None => max,
    };
    let content = clamp_size(content, item.cross_min, item.cross_max);
    Ok(content + item.border_padding_cross + margin)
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
                + item.margin_main_start.fixed
                + item.margin_main_end.fixed;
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
    line_baselines: &'a [LineBaselines],
}

struct FlexOut<'a> {
    fragments: &'a mut Vec<Fragment>,
    containers: &'a mut Vec<LaidQueryContainer>,
    state: &'a mut FlowState,
}

fn place_lines(
    ctx: &FlexCtx<'_>,
    packed: &Packed<'_>,
    origin_y: f64,
    out: &mut FlexOut<'_>,
) -> Result<(), LayoutError> {
    let content_cross = cross_span(packed.line_cross, ctx.cross_gap);
    let cross_box = ctx.cross_limit.unwrap_or_else(|| {
        if ctx.direction.row {
            clamp_size(
                content_cross,
                ctx.env.metrics.min_height,
                ctx.env.metrics.max_height,
            )
        } else {
            content_cross
        }
    });
    let free = cross_box - content_cross;
    let (offset, spacing) = ctx.align_content.distribute(free, packed.lines.len());
    let origin_x = ctx.env.style.border.left + ctx.env.metrics.padding.left;
    let mut cursor = offset;
    for slot in 0..packed.lines.len() {
        let line_cross = packed.line_cross[slot];
        let line_at = ctx.cross_axis.physical(cross_box, cursor, line_cross);
        place_line(ctx, packed, slot, origin_x, origin_y, line_at, out)?;
        cursor += line_cross;
        if slot + 1 != packed.lines.len() {
            cursor += ctx.cross_gap + spacing;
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
    line_at: f64,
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
    let gaps = ctx.main_gap * unit_px(indexes.len().saturating_sub(1));
    let inflexible_main: f64 = indexes
        .iter()
        .enumerate()
        .map(|(offset, index)| {
            let item = &packed.items[*index];
            contents[offset]
                + item.border_padding_main
                + item.margin_main_start.fixed
                + item.margin_main_end.fixed
        })
        .sum();
    let free = main_extent - gaps - inflexible_main;
    let auto_count = indexes
        .iter()
        .map(|index| &packed.items[*index])
        .filter(|item| item.margin_main_start.auto || item.margin_main_end.auto)
        .map(|item| {
            usize::from(item.margin_main_start.auto) + usize::from(item.margin_main_end.auto)
        })
        .sum::<usize>();
    let auto_share = if free > EPS && auto_count != 0 {
        free / unit_px(auto_count)
    } else {
        0.0
    };
    // Spec: CSS Flexbox Level 1 §9.5. Positive remaining free space is
    // distributed equally to main-axis auto margins before justify-content.
    // Only space left after that distribution participates in packing.
    let packing_free = if auto_share > 0.0 { 0.0 } else { free };
    let (mut main_cursor, distributed_gap) = ctx.justify.distribute(packing_free, indexes.len());
    for (offset, index) in indexes.iter().enumerate() {
        let item = &packed.items[*index];
        let content_main = contents[offset];
        let margin_main_start = item.margin_main_start.with_auto_share(auto_share);
        let margin_main_end = item.margin_main_end.with_auto_share(auto_share);
        let border_main = content_main + item.border_padding_main;
        let outer = border_main + margin_main_start + margin_main_end;
        let (logical_border_cross, border_cross) = cross_geometry(
            item,
            content_main,
            line_cross,
            ctx,
            &packed.line_baselines[slot],
        )?;
        let logical_border_main = main_cursor + margin_main_start;
        let main_at = ctx
            .main_axis
            .physical(main_extent, logical_border_main, border_main);
        let cross_in_line = ctx
            .cross_axis
            .physical(line_cross, logical_border_cross, border_cross);
        let cross_at = line_at + cross_in_line;
        let cross_content = (border_cross - item.border_padding_cross).max(0.0);
        let (x, y, forced_width, forced_height) = if ctx.direction.row {
            (
                origin_x + main_at,
                origin_y + cross_at,
                Some(content_main),
                Some(cross_content),
            )
        } else {
            (
                origin_x + cross_at,
                origin_y + main_at,
                Some(cross_content),
                Some(content_main),
            )
        };
        let mut laid = layout_item(item, ctx, forced_width, forced_height)?;
        // The item's inline boxes and out-of-flow records are relative to its
        // own border box, so they join the container's flow state under the
        // item's path index before the box is shifted into place.
        out.state
            .adopt_laid_flow_records(&[item.index], &mut laid, x, y);
        shift_fragment(&mut laid.fragment, x, y);
        for container in &mut laid.containers {
            container.path.insert(0, item.index);
        }
        out.containers.append(&mut laid.containers);
        out.fragments.push(laid.fragment);
        main_cursor += outer + ctx.main_gap + distributed_gap;
    }
    Ok(())
}

/// Returns the logical cross position and border-box cross size of one item.
fn cross_geometry(
    item: &FlexItem<'_>,
    main_content: f64,
    line_cross: f64,
    ctx: &FlexCtx<'_>,
    baselines: &LineBaselines,
) -> Result<(f64, f64), LayoutError> {
    let margin_box = margin_box_cross(item, main_content, line_cross, ctx)?;
    let fixed_cross = item.margin_cross_start.fixed + item.margin_cross_end.fixed;
    let border_cross = (margin_box - fixed_cross).max(0.0);
    let (margin_cross_start, margin_cross_end) =
        resolve_cross_margins(item, border_cross, line_cross);
    if has_cross_auto(item) {
        return Ok((margin_cross_start, border_cross));
    }
    let margin_box_cross = border_cross + margin_cross_start + margin_cross_end;
    let cross_free = line_cross - margin_box_cross;
    let cross_offset = match item.align {
        Align::Start | Align::Stretch => 0.0,
        Align::End => cross_free,
        Align::Center => cross_free / 2.0,
        Align::FirstBaseline | Align::LastBaseline => {
            baseline_offset(item, main_content, line_cross, ctx, baselines)?
        }
    };
    Ok((cross_offset + margin_cross_start, border_cross))
}

/// Places one item so its baseline matches its baseline-sharing group's.
///
/// Spec: CSS Box Alignment 3 §9.3. First-baseline groups sit at the line's
/// cross-start edge; last-baseline groups sit at its cross-end edge. An
/// overflowing group keeps that fallback alignment, so the shift may be
/// negative at either edge.
fn baseline_offset(
    item: &FlexItem<'_>,
    main_content: f64,
    line_cross: f64,
    ctx: &FlexCtx<'_>,
    baselines: &LineBaselines,
) -> Result<f64, LayoutError> {
    let Some(span) = item_baseline_span(item, main_content, ctx)? else {
        return Ok(0.0);
    };
    let last = item.align == Align::LastBaseline;
    let group = if last {
        baselines.last
    } else {
        baselines.first
    };
    let Some(group) = group else {
        return Ok(0.0);
    };
    if last {
        Ok((line_cross - group.end) - span.last)
    } else {
        Ok(group.start - span.first)
    }
}

fn has_cross_auto(item: &FlexItem<'_>) -> bool {
    item.margin_cross_start.auto || item.margin_cross_end.auto
}

/// Resolves cross-axis auto margins for one item.
///
/// Spec: CSS Flexbox Level 1 §9.6. Positive slack in the line is distributed
/// equally to the auto margins. Otherwise the cross-start auto margin is zero;
/// when the cross-end margin is auto, it is adjusted so the outer cross size
/// equals the line, which makes an overflowing item spill toward cross-end.
fn resolve_cross_margins(item: &FlexItem<'_>, border_cross: f64, line_cross: f64) -> (f64, f64) {
    if !has_cross_auto(item) {
        return (item.margin_cross_start.fixed, item.margin_cross_end.fixed);
    }
    let fixed = item.margin_cross_start.fixed + item.margin_cross_end.fixed;
    let free = line_cross - border_cross - fixed;
    if free > EPS {
        let count =
            usize::from(item.margin_cross_start.auto) + usize::from(item.margin_cross_end.auto);
        let share = free / unit_px(count);
        return (
            item.margin_cross_start.with_auto_share(share),
            item.margin_cross_end.with_auto_share(share),
        );
    }
    let start = item.margin_cross_start.fixed;
    let end = if item.margin_cross_end.auto {
        line_cross - border_cross - start
    } else {
        item.margin_cross_end.fixed
    };
    (start, end)
}

fn margin_box_cross(
    item: &FlexItem<'_>,
    main_content: f64,
    line_cross: f64,
    ctx: &FlexCtx<'_>,
) -> Result<f64, LayoutError> {
    let margin = item.margin_cross_start.fixed + item.margin_cross_end.fixed;
    if let Some(content) = item.cross_content {
        return Ok(content + item.border_padding_cross + margin);
    }
    // Spec: CSS Flexbox Level 1 §9.4 step 11. Stretch applies to an auto cross
    // size only when neither cross-axis margin is auto, and the stretched size
    // is still clamped by the item's min/max cross-size properties.
    if item.align == Align::Stretch && !has_cross_auto(item) {
        let stretched = (line_cross - item.border_padding_cross - margin).max(0.0);
        let clamped = clamp_size(stretched, item.cross_min, item.cross_max);
        return Ok(clamped + item.border_padding_cross + margin);
    }
    item_outer_cross(item, main_content, ctx)
}

fn layout_item(
    item: &FlexItem<'_>,
    ctx: &FlexCtx<'_>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<crate::block::LaidBox, LayoutError> {
    match &item.content {
        ItemContent::Element(element) => block::layout_in_context(
            element,
            ctx.env,
            &ctx.inherited,
            Role::FlexItem,
            width,
            height,
        ),
        ItemContent::Text(text) => layout_text_item(text, ctx, width, height),
    }
}
