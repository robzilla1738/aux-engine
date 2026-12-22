#![forbid(unsafe_code)]

//! Horizontal used widths, collapsed margins, and float positions.
//!
//! Spec: CSS 2.2 §8.3.1 (collapsing margins), §10.3.3 (block widths),
//! §10.3.5 (float widths), §9.5 (float placement), §9.4.3 (relative offsets),
//! §10.3.7 and §10.6.4 (absolute non-replaced sizes), §10.4 and §10.7
//! (min and max on a solved absolute).

use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::{Clear, ExclusionSpace, FloatSide};
use crate::fragment::{Fragment, PhysicalRect, StickyInsets, translate};
use crate::used::{
    BoxSizing, Edges, OverflowAxes, Position, Specified, SpecifiedPx, UsedStyle, padding_px,
    resolve_length,
};

pub(crate) const EPS: f64 = 0.01;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Collapse {
    pos: f64,
    neg: f64,
}

impl Collapse {
    pub(crate) fn zero() -> Self {
        Self { pos: 0.0, neg: 0.0 }
    }

    pub(crate) fn from_margin(value: f64) -> Self {
        if value >= 0.0 {
            Self {
                pos: value,
                neg: 0.0,
            }
        } else {
            Self {
                pos: 0.0,
                neg: value,
            }
        }
    }

    pub(crate) fn adjoin(self, other: Self) -> Self {
        Self {
            pos: self.pos.max(other.pos),
            neg: self.neg.min(other.neg),
        }
    }

    pub(crate) fn size(self) -> f64 {
        self.pos + self.neg
    }
}

pub(crate) fn near(left: f64, right: f64) -> bool {
    (left - right).abs() <= EPS
}

pub(crate) fn unit_px(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SolvedInline {
    pub margin_left: f64,
    pub content: f64,
    pub margin_right: f64,
    pub border_box: f64,
}

pub(crate) struct InlineSolve {
    pub containing: f64,
    pub width: Option<f64>,
    pub margin_left: Option<f64>,
    pub margin_right: Option<f64>,
    pub extra: f64,
    pub min_width: f64,
    pub max_width: Option<f64>,
    pub min_content: f64,
    pub max_content: f64,
    pub shrink: bool,
    pub float_box: bool,
    pub ltr: bool,
}

pub(crate) fn solve_inline(input: &InlineSolve) -> SolvedInline {
    let mut margin_left = input.margin_left;
    let mut margin_right = input.margin_right;
    let mut width = input.width;
    if input.float_box {
        margin_left = Some(margin_left.unwrap_or(0.0));
        margin_right = Some(margin_right.unwrap_or(0.0));
        if input.shrink && width.is_none() {
            let available = (input.containing
                - margin_left.unwrap_or(0.0)
                - margin_right.unwrap_or(0.0)
                - input.extra)
                .max(0.0);
            let fit = input
                .min_content
                .max(available)
                .min(input.max_content.max(input.min_content));
            width = Some(fit.max(0.0));
        }
        let content = clamp_width(width.unwrap_or(0.0), input.min_width, input.max_width);
        return SolvedInline {
            margin_left: margin_left.unwrap_or(0.0),
            content,
            margin_right: margin_right.unwrap_or(0.0),
            border_box: content + input.extra,
        };
    }
    if input.shrink && width.is_none() {
        let available = (input.containing
            - margin_left.unwrap_or(0.0)
            - margin_right.unwrap_or(0.0)
            - input.extra)
            .max(0.0);
        let fit = input
            .min_content
            .max(available)
            .min(input.max_content.max(input.min_content));
        width = Some(fit.max(0.0));
        margin_left = Some(margin_left.unwrap_or(0.0));
        margin_right = Some(margin_right.unwrap_or(0.0));
    }
    distribute(
        &mut margin_left,
        &mut margin_right,
        &mut width,
        input.containing,
        input.extra,
        input.ltr,
    );
    let unclamped = width.unwrap_or(0.0).max(0.0);
    let clamped = match input.max_width {
        Some(max) => unclamped.clamp(input.min_width, max.max(input.min_width)),
        None => unclamped.max(input.min_width),
    };
    if !near(clamped, unclamped) {
        width = Some(clamped);
        if input.float_box {
            margin_left = Some(input.margin_left.unwrap_or(0.0));
            margin_right = Some(input.margin_right.unwrap_or(0.0));
        } else {
            margin_left = input.margin_left;
            margin_right = input.margin_right;
        }
        distribute(
            &mut margin_left,
            &mut margin_right,
            &mut width,
            input.containing,
            input.extra,
            input.ltr,
        );
    }
    let content = width.unwrap_or(clamped).max(0.0);
    let margin_left = margin_left.unwrap_or(0.0);
    let margin_right = margin_right.unwrap_or(0.0);
    SolvedInline {
        margin_left,
        content,
        margin_right,
        border_box: content + input.extra,
    }
}

fn clamp_width(width: f64, min_width: f64, max_width: Option<f64>) -> f64 {
    match max_width {
        Some(max) => width.max(0.0).clamp(min_width, max.max(min_width)),
        None => width.max(0.0).max(min_width),
    }
}

fn distribute(
    margin_left: &mut Option<f64>,
    margin_right: &mut Option<f64>,
    width: &mut Option<f64>,
    containing: f64,
    extra: f64,
    ltr: bool,
) {
    if width.is_none() {
        *margin_left = Some(margin_left.unwrap_or(0.0));
        *margin_right = Some(margin_right.unwrap_or(0.0));
        let used = containing - margin_left.unwrap_or(0.0) - margin_right.unwrap_or(0.0) - extra;
        *width = Some(used.max(0.0));
        return;
    }
    let content = width.unwrap_or(0.0);
    match (*margin_left, *margin_right) {
        (None, None) => {
            let leftover = containing - content - extra;
            let half = leftover / 2.0;
            *margin_left = Some(half);
            *margin_right = Some(leftover - half);
        }
        (Some(left), None) => *margin_right = Some(containing - content - extra - left),
        (Some(left), Some(_)) if ltr => *margin_right = Some(containing - content - extra - left),
        (None | Some(_), Some(right)) => *margin_left = Some(containing - content - extra - right),
    }
}

pub(crate) fn content_width_spec(spec: SpecifiedPx, sizing: BoxSizing, extra: f64) -> Option<f64> {
    match (sizing, spec) {
        (_, SpecifiedPx::Auto | SpecifiedPx::None) => None,
        (BoxSizing::BorderBox, SpecifiedPx::Px(px)) => Some((px - extra).max(0.0)),
        (BoxSizing::ContentBox, SpecifiedPx::Px(px)) => Some(px.max(0.0)),
    }
}

pub(crate) struct FloatEnv {
    pub side: FloatSide,
    pub clear: Clear,
    pub y0: f64,
    pub border_width: f64,
    pub border_height: f64,
    pub margin: Edges<f64>,
    pub content_left: f64,
    pub content_right: f64,
}

/// Places a float margin box against existing float margin boxes and returns
/// the border-box origin in BFC coordinates. The caller records the exclusion
/// once the float's resolved shape area is known.
pub(crate) fn float_origin(exclusions: &ExclusionSpace, request: &FloatEnv) -> (f64, f64) {
    let margin_width = request.margin.left + request.border_width + request.margin.right;
    let margin_height = request.margin.top + request.border_height + request.margin.bottom;
    let mut y = request.y0.max(exclusions.clear_limit(request.clear));
    let content_span = (request.content_right - request.content_left).max(0.0);
    let mut guard = exclusions.len().saturating_add(2);
    if margin_width > content_span + EPS {
        y = y.max(exclusions.lowest_bottom());
    } else {
        while guard > 0 {
            let (left, right) = exclusions.band_margin_boxes(
                y,
                margin_height.max(EPS),
                request.content_left,
                request.content_right,
            );
            if right - left + EPS >= margin_width {
                break;
            }
            guard -= 1;
            match exclusions.next_bottom(y) {
                Some(next) => y = next,
                None => break,
            }
        }
    }
    let (left, right) = exclusions.band_margin_boxes(
        y,
        margin_height.max(EPS),
        request.content_left,
        request.content_right,
    );
    let margin_x = match request.side {
        FloatSide::Left => left,
        FloatSide::Right => right - margin_width,
    };
    let border_x = margin_x + request.margin.left;
    let border_y = y + request.margin.top;
    (border_x, border_y)
}

pub(crate) fn relative_shift(
    style: &UsedStyle,
    inline_basis: f64,
    block_basis: Option<f64>,
) -> (f64, f64) {
    if style.position != Position::Relative {
        return (0.0, 0.0);
    }
    let top = inset_px(&style.inset.top, style, block_basis);
    let bottom = inset_px(&style.inset.bottom, style, block_basis);
    let left = inset_px(&style.inset.left, style, Some(inline_basis));
    let right = inset_px(&style.inset.right, style, Some(inline_basis));
    let dy = match (top, bottom) {
        (Some(value), _) => value,
        (None, Some(value)) => -value,
        (None, None) => 0.0,
    };
    let prefer_left = style.direction == ae_text::BaseDirection::Ltr;
    let dx = match (left, right, prefer_left) {
        (Some(value), _, true) | (Some(value), None, false) => value,
        (_, Some(value), false) | (None, Some(value), true) => -value,
        _ => 0.0,
    };
    (dx, dy)
}

fn inset_px(spec: &crate::used::Specified, style: &UsedStyle, basis: Option<f64>) -> Option<f64> {
    crate::used::resolve_specified(spec, style.font_size, style.root_font_size, basis).px()
}

pub(crate) fn sticky_insets(
    style: &UsedStyle,
    inline_basis: f64,
    block_basis: Option<f64>,
) -> StickyInsets {
    let margin = |spec: &Specified| {
        crate::used::margin_px(spec, style.font_size, style.root_font_size, inline_basis)
            .unwrap_or(0.0)
    };
    StickyInsets {
        top: inset_px(&style.inset.top, style, block_basis),
        right: inset_px(&style.inset.right, style, Some(inline_basis)),
        bottom: inset_px(&style.inset.bottom, style, block_basis),
        left: inset_px(&style.inset.left, style, Some(inline_basis)),
        margin_top: margin(&style.margin.top),
        margin_right: margin(&style.margin.right),
        margin_bottom: margin(&style.margin.bottom),
        margin_left: margin(&style.margin.left),
    }
}

#[derive(Clone, Copy)]
struct StickyPort {
    x: f64,
    y: f64,
    width: f64,
    height: Option<f64>,
}

/// Shifts sticky boxes against the viewport scroll, then against nested scrollports.
///
/// Spec: CSS Position 3 sticky positioning. A sticky box stays in flow. Its
/// margin box is pulled to the scrollport inset and clamped inside the
/// containing block's padding edge. A non-visible `overflow` ancestor is that
/// scrollport at scroll 0. An indefinite viewport block size ignores `bottom`.
pub(crate) fn apply_sticky(fragment: &mut Fragment, constraint: &ConstraintSpace) {
    let port = StickyPort {
        x: constraint.scroll_inline,
        y: constraint.scroll_block,
        width: constraint.available_inline,
        height: constraint.available_block,
    };
    apply_sticky_node(fragment, &port, None);
}

fn apply_sticky_node(
    root: &mut Fragment,
    initial_port: &StickyPort,
    initial_cb: Option<PhysicalRect>,
) {
    let mut stack = vec![(root, *initial_port, initial_cb)];
    while let Some((fragment, port, cb)) = stack.pop() {
        if let Some(cb) = cb
            && let Some(insets) = fragment.sticky
        {
            let (dx, dy) = sticky_delta(fragment.rect, insets, cb, &port);
            shift_fragment(fragment, dx, dy);
        }
        let child_cb = padding_rect(fragment);
        let child_port = if fragment.scrollport {
            StickyPort {
                x: child_cb.x,
                y: child_cb.y,
                width: child_cb.width,
                height: Some(child_cb.height),
            }
        } else {
            port
        };
        for child in fragment.children.iter_mut().rev() {
            stack.push((child, child_port, Some(child_cb)));
        }
    }
}

fn padding_rect(fragment: &Fragment) -> PhysicalRect {
    let border = fragment.border;
    PhysicalRect::new(
        fragment.rect.x + border.left,
        fragment.rect.y + border.top,
        (fragment.rect.width - border.left - border.right).max(0.0),
        (fragment.rect.height - border.top - border.bottom).max(0.0),
    )
}

fn sticky_delta(
    rect: PhysicalRect,
    insets: StickyInsets,
    cb: PhysicalRect,
    port: &StickyPort,
) -> (f64, f64) {
    let x = sticky_axis(&AxisSticky {
        start: rect.x,
        size: rect.width,
        start_inset: insets.left,
        end_inset: insets.right,
        margin_start: insets.margin_left,
        margin_end: insets.margin_right,
        cb_start: cb.x,
        cb_size: cb.width,
        port_start: port.x,
        port_size: Some(port.width),
    });
    let y = sticky_axis(&AxisSticky {
        start: rect.y,
        size: rect.height,
        start_inset: insets.top,
        end_inset: insets.bottom,
        margin_start: insets.margin_top,
        margin_end: insets.margin_bottom,
        cb_start: cb.y,
        cb_size: cb.height,
        port_start: port.y,
        port_size: port.height,
    });
    (x - rect.x, y - rect.y)
}

struct AxisSticky {
    start: f64,
    size: f64,
    start_inset: Option<f64>,
    end_inset: Option<f64>,
    margin_start: f64,
    margin_end: f64,
    cb_start: f64,
    cb_size: f64,
    port_start: f64,
    port_size: Option<f64>,
}

fn sticky_axis(axis: &AxisSticky) -> f64 {
    let mut next = axis.start;
    if let Some(inset) = axis.start_inset {
        next = next.max(axis.port_start + inset);
    }
    if let (Some(end), Some(visible)) = (axis.end_inset, axis.port_size) {
        next = next.min(axis.port_start + visible - end - axis.size);
        if let Some(inset) = axis.start_inset {
            next = next.max(axis.port_start + inset);
        }
    }
    let min = axis.cb_start + axis.margin_start;
    let max = axis.cb_start + axis.cb_size - axis.margin_end - axis.size;
    if max >= min {
        next.clamp(min, max)
    } else {
        min
    }
}

pub(crate) fn shift_fragment(fragment: &mut Fragment, dx: f64, dy: f64) {
    translate(fragment, dx, dy);
}

/// Padding-edge containing block for an absolutely positioned box.
///
/// Spec: CSS 2.2 §10.1.4. `ltr` is the containing block's `direction`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AbsContaining {
    pub width: f64,
    pub height: f64,
    pub ltr: bool,
}

/// Border-box origin, relative to the containing block's padding edge, and content size.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AbsUsed {
    pub border_x: f64,
    pub border_y: f64,
    pub content_width: f64,
    pub content_height: f64,
}

/// Hypothetical static position recorded for one absolutely positioned box.
///
/// `inline` is static `left` in LTR and static `right` in RTL according to the
/// direction of the hypothetical box’s containing block. `block` is
/// static `top`. Both are distances from the containing block's padding edge.
/// Either distance may be unknown when the box is nested inside inline content;
/// a missing value is not guessed as `0`.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AbsStatic {
    pub inline: Option<f64>,
    pub block: Option<f64>,
    pub ltr: bool,
    pub inline_align: f64,
    pub block_align: f64,
}

/// Solves an absolutely positioned non-replaced box.
///
/// `static_pos` fills an axis whose insets are both `auto` when that axis size
/// is definite. Auto margins on that axis become `0`; a specified margin stays
/// (CSS 2.2 §10.3.7 and §10.6.4). An auto inline size shrink-to-fits from
/// `inline_content` (CSS 2.2 §10.3.7), and an auto block size shrink-to-fits
/// from `block_content` (CSS 2.2 §10.6.4). `block_content` is the max-content
/// block size, or `None` for a box kind with no block intrinsic; that kind
/// stays unsupported rather than sized at `0`. A missing static position
/// leaves the axis with no inset (CSS Position 3 §3.1): the box starts at the
/// containing block's start edge. After the tentative size, a definite
/// `min-*` / `max-*` constrains it (CSS 2.2 §10.4 and §10.7). `min` wins when
/// it is greater than `max`. The stored margin `0` is not solved again as an
/// equal-margin split.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] for an auto block size with no block
/// intrinsic that is not a stretch, or a percentage size or limit that has no
/// basis.
pub(crate) fn solve_absolute(
    style: &UsedStyle,
    cb: AbsContaining,
    static_pos: Option<AbsStatic>,
    inline_content: (f64, f64),
    block_content: Option<f64>,
) -> Result<AbsUsed, LayoutError> {
    solve_absolute_basis(
        style,
        cb,
        static_pos,
        inline_content,
        block_content,
        Some(cb.height),
    )
}

pub(crate) fn solve_absolute_basis(
    style: &UsedStyle,
    cb: AbsContaining,
    static_pos: Option<AbsStatic>,
    inline_content: (f64, f64),
    block_content: Option<f64>,
    height_basis: Option<f64>,
) -> Result<AbsUsed, LayoutError> {
    let font = style.font_size;
    let root = style.root_font_size;
    let width_basis = Some(cb.width);
    let extra_x = style.border.horizontal()
        + padding_px(&style.padding.left, font, root, cb.width)
        + padding_px(&style.padding.right, font, root, cb.width);
    let extra_y = style.border.vertical()
        + padding_px(&style.padding.top, font, root, cb.width)
        + padding_px(&style.padding.bottom, font, root, cb.width);
    let ratio = style.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);

    // Spec: CSS Sizing 4 §5.1 & CSS 2.2 §10.3.8 — when inline size is `auto`
    // (not inset-stretched) and block size is definite or inset-stretched,
    // transfer `aspect-ratio` from the solved block size before solving inline.
    let width_auto_unstrained = matches!(style.width, Specified::Auto)
        && (matches!(style.inset.left, Specified::Auto)
            || matches!(style.inset.right, Specified::Auto));
    let height_definite_or_stretched = !matches!(style.height, Specified::Auto)
        || (!matches!(style.inset.top, Specified::Auto)
            && !matches!(style.inset.bottom, Specified::Auto));
    if let Some(ratio) = ratio
        && width_auto_unstrained
        && height_definite_or_stretched
    {
        let block_spec = abs_block_spec(
            style,
            cb,
            static_pos,
            height_basis,
            width_basis,
            extra_y,
            block_content.map(|max| (0.0, max)),
        );
        if let Ok((border_y, content_height)) = solve_abs_axis(style, &block_spec) {
            let transferred_w = match style.box_sizing {
                BoxSizing::BorderBox => ((content_height + extra_y) * ratio - extra_x).max(0.0),
                BoxSizing::ContentBox => (content_height * ratio).max(0.0),
            };
            let w = transferred_w.max(inline_content.0);
            let inline_spec =
                abs_inline_spec(style, cb, static_pos, width_basis, extra_x, Some((w, w)));
            let (border_x, content_width) = solve_abs_axis(style, &inline_spec)?;
            return Ok(AbsUsed {
                border_x,
                border_y,
                content_width,
                content_height,
            });
        }
    }

    let inline_spec = abs_inline_spec(
        style,
        cb,
        static_pos,
        width_basis,
        extra_x,
        Some(inline_content),
    );
    let (border_x, content_width) = solve_abs_axis(style, &inline_spec)?;

    // Spec: CSS Sizing 4 §5.1 & CSS 2.2 §10.6.5 — when block size is `auto`
    // and `aspect-ratio` is present, transfer the preferred block size from
    // the solved inline size instead of collapsing an empty/replaced box to 0.
    let block_shrink = match (block_content, ratio) {
        (Some(max), Some(ratio)) => {
            let transferred_h = match style.box_sizing {
                BoxSizing::BorderBox => ((content_width + extra_x) / ratio - extra_y).max(0.0),
                BoxSizing::ContentBox => (content_width / ratio).max(0.0),
            };
            let hi = if style.overflow == OverflowAxes::Visible {
                max.max(transferred_h)
            } else {
                transferred_h
            };
            Some((transferred_h, hi))
        }
        (Some(max), None) => Some((0.0, max)),
        (None, _) => None,
    };
    let block_spec = abs_block_spec(
        style,
        cb,
        static_pos,
        height_basis,
        width_basis,
        extra_y,
        block_shrink,
    );
    let (border_y, content_height) = solve_abs_axis(style, &block_spec)?;
    Ok(AbsUsed {
        border_x,
        border_y,
        content_width,
        content_height,
    })
}

fn abs_inline_spec(
    style: &UsedStyle,
    cb: AbsContaining,
    static_pos: Option<AbsStatic>,
    width_basis: Option<f64>,
    extra: f64,
    shrink: Option<(f64, f64)>,
) -> AbsAxisSpec<'_> {
    AbsAxisSpec {
        start: &style.inset.left,
        end: &style.inset.right,
        size: &style.width,
        margin_start: &style.margin.left,
        margin_end: &style.margin.right,
        min: &style.min_width,
        max: &style.max_width,
        names: AbsNames {
            start: "left",
            end: "right",
            size: "width",
            margin_start: "margin-left",
            margin_end: "margin-right",
            min: "min-width",
            max: "max-width",
        },
        static_inset: static_pos.and_then(|pos| pos.inline),
        static_start: static_pos.map_or(cb.ltr, |pos| pos.ltr),
        static_align: static_pos.map_or(0.0, |pos| pos.inline_align),
        prefer_start: cb.ltr,
        size_basis: width_basis,
        margin_basis: width_basis,
        extra,
        containing: cb.width,
        shrink,
    }
}

fn abs_block_spec(
    style: &UsedStyle,
    cb: AbsContaining,
    static_pos: Option<AbsStatic>,
    height_basis: Option<f64>,
    width_basis: Option<f64>,
    extra: f64,
    shrink: Option<(f64, f64)>,
) -> AbsAxisSpec<'_> {
    AbsAxisSpec {
        start: &style.inset.top,
        end: &style.inset.bottom,
        size: &style.height,
        margin_start: &style.margin.top,
        margin_end: &style.margin.bottom,
        min: &style.min_height,
        max: &style.max_height,
        names: AbsNames {
            start: "top",
            end: "bottom",
            size: "height",
            margin_start: "margin-top",
            margin_end: "margin-bottom",
            min: "min-height",
            max: "max-height",
        },
        static_inset: static_pos.and_then(|pos| pos.block),
        static_start: true,
        static_align: static_pos.map_or(0.0, |pos| pos.block_align),
        prefer_start: true,
        size_basis: height_basis,
        // Vertical margin percentages resolve against the containing block width.
        margin_basis: width_basis,
        extra,
        containing: cb.height,
        shrink,
    }
}

struct AbsNames {
    start: &'static str,
    end: &'static str,
    size: &'static str,
    margin_start: &'static str,
    margin_end: &'static str,
    min: &'static str,
    max: &'static str,
}

struct AbsAxisSpec<'a> {
    start: &'a Specified,
    end: &'a Specified,
    size: &'a Specified,
    margin_start: &'a Specified,
    margin_end: &'a Specified,
    min: &'a Specified,
    max: &'a Specified,
    names: AbsNames,
    static_inset: Option<f64>,
    static_start: bool,
    static_align: f64,
    prefer_start: bool,
    size_basis: Option<f64>,
    margin_basis: Option<f64>,
    extra: f64,
    containing: f64,
    /// Preferred minimum and maximum content sizes on this axis.
    ///
    /// The inline axis carries its min-content and max-content widths. The
    /// block axis carries `(0, max-content block size)`, or `None` when the
    /// box kind has no block intrinsic.
    shrink: Option<(f64, f64)>,
}

fn solve_abs_axis(style: &UsedStyle, spec: &AbsAxisSpec<'_>) -> Result<(f64, f64), LayoutError> {
    let mut start = definite_px(spec.start, style, spec.size_basis, spec.names.start)?;
    let mut end = definite_px(spec.end, style, spec.size_basis, spec.names.end)?;
    let mut size = definite_content(
        spec.size,
        style,
        spec.size_basis,
        spec.extra,
        spec.names.size,
    )?;
    let mut margin_start = definite_px(
        spec.margin_start,
        style,
        spec.margin_basis,
        spec.names.margin_start,
    )?;
    let mut margin_end = definite_px(
        spec.margin_end,
        style,
        spec.margin_basis,
        spec.names.margin_end,
    )?;
    let both_insets_auto = start.is_none() && end.is_none();
    fill_static_inset(
        &mut start,
        &mut end,
        size,
        StaticInset {
            value: spec.static_inset,
            prefer_start: spec.static_start,
            margin_start: &mut margin_start,
            margin_end: &mut margin_end,
            auto_size: spec.names.size,
        },
        spec.shrink.is_some(),
    )?;
    if let Some(content) = spec.shrink {
        shrink_auto_axis(
            &mut start,
            &mut end,
            &mut size,
            &mut margin_start,
            &mut margin_end,
            spec,
            content,
        );
    }
    // Spec: CSS Position 3 §3.1. `auto` is the initial value of every inset
    // and means no inset. A definite size with both insets `auto` uses the
    // recorded static position; when none was recorded (a grid or table
    // container does not record one) the box takes the containing block's
    // start edge instead of aborting the render.
    if start.is_none() && end.is_none() {
        if spec.static_start {
            start = Some(0.0);
        } else {
            end = Some(0.0);
        }
    }
    let axis = AbsAxis {
        start,
        size,
        end,
        margin_start,
        margin_end,
        extra: spec.extra,
        containing: spec.containing,
        prefer_start: spec.prefer_start,
        auto_start: spec.names.start,
        auto_size: spec.names.size,
    };
    // Tentative size ignores min and max. An unsolved axis stays unsupported.
    let (border, content) = solve_axis(&axis)?;
    let max = axis_limit(
        spec.max,
        style,
        spec.size_basis,
        spec.extra,
        spec.names.max,
        AxisBound::Maximum,
    )?;
    let min = axis_limit(
        spec.min,
        style,
        spec.size_basis,
        spec.extra,
        spec.names.min,
        AxisBound::Minimum,
    )?;
    let (mut border, content) = constrain_solved_axis(&axis, border, content, min, max)?;
    if both_insets_auto && spec.static_inset.is_some() && spec.static_align.abs() > EPS {
        let outer = content + spec.extra;
        if spec.static_start {
            border -= outer * spec.static_align;
        } else {
            border += outer * spec.static_align;
        }
    }
    Ok((border, content))
}

struct StaticInset<'a> {
    value: Option<f64>,
    prefer_start: bool,
    margin_start: &'a mut Option<f64>,
    margin_end: &'a mut Option<f64>,
    auto_size: &'static str,
}

/// Uses a recorded static inset when both ends are `auto` and the size is definite.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4. An auto size with a shrink-to-fit
/// intrinsic is left for shrink-to-fit. An auto block size with no block
/// intrinsic stays unsupported. Auto margins become `0` and that used value is
/// stored; a specified margin stays. A later min or max re-solve must not
/// split those zeros while one inset is still the unknown. A missing static
/// position is not filled. Specified insets are left alone.
fn fill_static_inset(
    start: &mut Option<f64>,
    end: &mut Option<f64>,
    size: Option<f64>,
    fill: StaticInset<'_>,
    defer_auto_size: bool,
) -> Result<(), LayoutError> {
    let StaticInset {
        value,
        prefer_start,
        margin_start,
        margin_end,
        auto_size,
    } = fill;
    let Some(inset) = value else {
        return Ok(());
    };
    if start.is_some() || end.is_some() {
        return Ok(());
    }
    if size.is_none() && defer_auto_size {
        return Ok(());
    }
    if size.is_none() {
        return Err(LayoutError::unsupported(auto_size, "auto"));
    }
    if margin_start.is_none() {
        *margin_start = Some(0.0);
    }
    if margin_end.is_none() {
        *margin_end = Some(0.0);
    }
    if prefer_start {
        *start = Some(inset);
    } else {
        *end = Some(inset);
    }
    Ok(())
}

/// Shrink-to-fit for an auto axis size that is not the stretch case.
///
/// Spec: CSS 2.2 §10.3.7 on the inline axis and §10.6.4 on the block axis.
/// Both definite insets stay a stretch. A definite size is left alone. Auto
/// margins become `0`. Both insets `auto` use the static position when it
/// was recorded; a missing static position is not `0`.
fn shrink_auto_axis(
    start: &mut Option<f64>,
    end: &mut Option<f64>,
    size: &mut Option<f64>,
    margin_start: &mut Option<f64>,
    margin_end: &mut Option<f64>,
    spec: &AbsAxisSpec<'_>,
    content: (f64, f64),
) {
    if size.is_some() || (start.is_some() && end.is_some()) {
        return;
    }
    let used_margin_start = margin_start.unwrap_or(0.0);
    let used_margin_end = margin_end.unwrap_or(0.0);
    let unpositioned = start.is_none() && end.is_none();
    if unpositioned {
        // Spec: CSS 2.2 §10.3.7 and §10.6.4 use the hypothetical static
        // position when one was recorded. CSS Position 3 §3.1 makes `auto`
        // the initial inset value, meaning no inset: without a recorded
        // static position the box starts at the containing block's
        // inline-start (or block-start) edge. Grid and table containers do
        // not record one.
        let inset = spec.static_inset.unwrap_or(0.0);
        if spec.static_start {
            *start = Some(inset);
        } else {
            *end = Some(inset);
        }
    }
    *margin_start = Some(used_margin_start);
    *margin_end = Some(used_margin_end);
    let available = if unpositioned && spec.static_align.abs() > EPS {
        (spec.containing - used_margin_start - used_margin_end - spec.extra).max(0.0)
    } else {
        (spec.containing
            - start.unwrap_or(0.0)
            - end.unwrap_or(0.0)
            - used_margin_start
            - used_margin_end
            - spec.extra)
            .max(0.0)
    };
    *size = Some(fit_shrink(content.0, content.1, available));
}

/// Content size: `min(max(min-content, available), max(max-content, min-content))`.
fn fit_shrink(min_content: f64, max_content: f64, available: f64) -> f64 {
    min_content
        .max(available)
        .min(max_content.max(min_content))
        .max(0.0)
}

#[derive(Clone, Copy)]
struct AbsAxis {
    start: Option<f64>,
    size: Option<f64>,
    end: Option<f64>,
    margin_start: Option<f64>,
    margin_end: Option<f64>,
    extra: f64,
    containing: f64,
    prefer_start: bool,
    auto_start: &'static str,
    auto_size: &'static str,
}

fn solve_axis(axis: &AbsAxis) -> Result<(f64, f64), LayoutError> {
    let margin_start = axis.margin_start.unwrap_or(0.0);
    let margin_end = axis.margin_end.unwrap_or(0.0);
    match (axis.start, axis.size, axis.end) {
        (Some(start), Some(size), Some(end)) => Ok(over_constrained(axis, start, size, end)),
        (Some(start), None, Some(end)) => {
            let content =
                (axis.containing - start - margin_start - axis.extra - margin_end - end).max(0.0);
            Ok((start + margin_start, content))
        }
        (Some(start), Some(size), None) => Ok((start + margin_start, size)),
        (None, Some(size), Some(end)) => {
            let start = axis.containing - end - margin_end - (size + axis.extra) - margin_start;
            Ok((start + margin_start, size))
        }
        (None, None | Some(_), None) => Err(LayoutError::unsupported(axis.auto_start, "auto")),
        (_, None, _) => Err(LayoutError::unsupported(axis.auto_size, "auto")),
    }
}

fn over_constrained(axis: &AbsAxis, start: f64, size: f64, end: f64) -> (f64, f64) {
    let border_box = size + axis.extra;
    let slack = axis.containing - start - end - border_box;
    match (axis.margin_start, axis.margin_end, axis.prefer_start) {
        (None, None, _) => {
            let margin_start = split_auto_margins(slack, axis.prefer_start).0;
            (start + margin_start, size)
        }
        (None, Some(margin_end), _) => (start + (slack - margin_end), size),
        (Some(margin_start), _, true) | (Some(margin_start), None, false) => {
            (start + margin_start, size)
        }
        // Spec: CSS 2.2 §10.3.7. RTL drops `start`; margin-start cancels.
        (Some(_), Some(margin_end), false) => {
            (axis.containing - end - margin_end - border_box, size)
        }
    }
}

fn split_auto_margins(slack: f64, prefer_start: bool) -> (f64, f64) {
    if slack >= 0.0 {
        let half = slack / 2.0;
        (half, slack - half)
    } else if prefer_start {
        (0.0, slack)
    } else {
        (slack, 0.0)
    }
}

fn definite_content(
    spec: &Specified,
    style: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
    name: &str,
) -> Result<Option<f64>, LayoutError> {
    let Some(px) = definite_px(spec, style, basis, name)? else {
        return Ok(None);
    };
    Ok(Some(match style.box_sizing {
        BoxSizing::BorderBox => (px - extra).max(0.0),
        BoxSizing::ContentBox => px.max(0.0),
    }))
}

fn definite_px(
    spec: &Specified,
    style: &UsedStyle,
    basis: Option<f64>,
    name: &str,
) -> Result<Option<f64>, LayoutError> {
    match spec {
        Specified::Auto | Specified::MinContent | Specified::MaxContent | Specified::FitContent => {
            Ok(None)
        }
        Specified::None => Err(LayoutError::unsupported(name, "none")),
        Specified::Length(length) => {
            let px = resolve_length(length, style.font_size, style.root_font_size, basis)
                .ok_or_else(|| LayoutError::unsupported(name, "%"))?;
            if px.is_finite() {
                Ok(Some(px))
            } else {
                Err(LayoutError::unsupported(name, "length"))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum AxisBound {
    Minimum,
    Maximum,
}

/// Re-solves one axis after the tentative used content size is known.
///
/// Spec: CSS 2.2 §10.4 and §10.7. Start, end, and margins stay as they were
/// after the static-position fill. A definite-size static position has already
/// stored auto margins as `0` (CSS 2.2 §10.3.7 and §10.6.4), so min and max do
/// not split them while one inset is still unknown. An over-constrained axis
/// leaves auto margins as `None` and solves them again. Max is applied first.
/// Min then replaces that result, and wins when it is greater than max.
fn constrain_solved_axis(
    axis: &AbsAxis,
    mut border: f64,
    mut size: f64,
    min: Option<f64>,
    max: Option<f64>,
) -> Result<(f64, f64), LayoutError> {
    if let Some(limit) = max
        && size > limit
    {
        (border, size) = solve_axis(&AbsAxis {
            size: Some(limit),
            ..*axis
        })?;
    }
    if let Some(limit) = min
        && size < limit
    {
        (border, size) = solve_axis(&AbsAxis {
            size: Some(limit),
            ..*axis
        })?;
    }
    Ok((border, size))
}

/// Content-size min or max, or `None` when that limit does not constrain.
///
/// Spec: CSS 2.2 §10.4 and §10.7. `none` and `auto` do not constrain. A min
/// that resolves to `<= EPS` does not constrain. A max below 0 is content size
/// 0. The percentage basis and border-box subtraction match the axis size.
fn axis_limit(
    spec: &Specified,
    style: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
    name: &str,
    bound: AxisBound,
) -> Result<Option<f64>, LayoutError> {
    if matches!(spec, Specified::Auto | Specified::None) {
        return Ok(None);
    }
    let Some(content) = definite_content(spec, style, basis, extra, name)? else {
        return Ok(None);
    };
    if matches!(bound, AxisBound::Minimum) && content <= EPS {
        Ok(None)
    } else {
        Ok(Some(content))
    }
}
