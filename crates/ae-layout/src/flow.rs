#![forbid(unsafe_code)]

//! Horizontal used widths, collapsed margins, and float positions.
//!
//! Spec: CSS 2.2 §8.3.1 (collapsing margins), §10.3.3 (block widths),
//! §10.3.5 (float widths), §9.5 (float placement), §9.4.3 (relative offsets),
//! §10.3.7 and §10.6.4 (absolute non-replaced sizes).

use crate::error::LayoutError;
use crate::exclusion::{Clear, ExclusionSpace, FloatSide};
use crate::fragment::{Fragment, translate};
use crate::used::{
    BoxSizing, Edges, Position, Specified, SpecifiedPx, UsedStyle, padding_px, resolve_length,
    resolve_specified,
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

/// Places a float margin box and returns the border-box origin in BFC coordinates.
pub(crate) fn float_origin(exclusions: &mut ExclusionSpace, request: &FloatEnv) -> (f64, f64) {
    let margin_width = request.margin.left + request.border_width + request.margin.right;
    let margin_height = request.margin.top + request.border_height + request.margin.bottom;
    let mut y = request.y0.max(exclusions.clear_limit(request.clear));
    let content_span = (request.content_right - request.content_left).max(0.0);
    let mut guard = exclusions.len().saturating_add(2);
    if margin_width > content_span + EPS {
        y = y.max(exclusions.lowest_bottom());
    } else {
        while guard > 0 {
            let (left, right) = exclusions.band(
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
    let (left, right) = exclusions.band(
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
    exclusions.insert(request.side, margin_x, y, margin_width, margin_height);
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
/// `inline` is static `left` in LTR and static `right` in RTL. `block` is
/// static `top`. Both are distances from the containing block's padding edge.
/// A missing value is not guessed as `0`.
///
/// Spec: CSS 2.2 §10.3.7 and §10.6.4.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AbsStatic {
    pub inline: f64,
    pub block: f64,
}

/// Solves an absolutely positioned non-replaced box.
///
/// `static_pos` fills an axis whose insets are both `auto` when that axis size
/// is definite. Shrink-to-fit stays unsupported. `None` does not place at `0`.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] for a missing static position,
/// shrink-to-fit, an auto margin on a static-position axis, or a non-initial
/// `min-*` / `max-*` constraint.
pub(crate) fn solve_absolute(
    style: &UsedStyle,
    cb: AbsContaining,
    static_pos: Option<AbsStatic>,
) -> Result<AbsUsed, LayoutError> {
    let font = style.font_size;
    let root = style.root_font_size;
    reject_abs_limit(
        &style.min_width,
        &style.max_width,
        font,
        root,
        Some(cb.width),
        "min-width",
        "max-width",
    )?;
    reject_abs_limit(
        &style.min_height,
        &style.max_height,
        font,
        root,
        Some(cb.height),
        "min-height",
        "max-height",
    )?;
    let pad_left = padding_px(&style.padding.left, font, root, cb.width);
    let pad_right = padding_px(&style.padding.right, font, root, cb.width);
    let pad_top = padding_px(&style.padding.top, font, root, cb.width);
    let pad_bottom = padding_px(&style.padding.bottom, font, root, cb.width);
    let extra_x = style.border.horizontal() + pad_left + pad_right;
    let extra_y = style.border.vertical() + pad_top + pad_bottom;
    let width_basis = Some(cb.width);
    let mut left = definite_px(&style.inset.left, style, width_basis, "left")?;
    let mut right = definite_px(&style.inset.right, style, width_basis, "right")?;
    let width = definite_content(&style.width, style, width_basis, extra_x, "width")?;
    let margin_left = definite_px(&style.margin.left, style, width_basis, "margin-left")?;
    let margin_right = definite_px(&style.margin.right, style, width_basis, "margin-right")?;
    let inline_margin = if cb.ltr { margin_left } else { margin_right };
    let inline_margin_name = if cb.ltr {
        "margin-left"
    } else {
        "margin-right"
    };
    fill_static_inset(
        &mut left,
        &mut right,
        width,
        StaticInset {
            value: static_pos.map(|pos| pos.inline),
            prefer_start: cb.ltr,
            margin: inline_margin,
            auto_size: "width",
            margin_name: inline_margin_name,
        },
    )?;
    let (border_x, content_width) = solve_axis(&AbsAxis {
        start: left,
        size: width,
        end: right,
        margin_start: margin_left,
        margin_end: margin_right,
        extra: extra_x,
        containing: cb.width,
        prefer_start: cb.ltr,
        auto_start: "left",
        auto_size: "width",
    })?;
    let mut top = definite_px(&style.inset.top, style, Some(cb.height), "top")?;
    let mut bottom = definite_px(&style.inset.bottom, style, Some(cb.height), "bottom")?;
    let height = definite_content(&style.height, style, Some(cb.height), extra_y, "height")?;
    // Vertical margin percentages resolve against the containing block width.
    let margin_top = definite_px(&style.margin.top, style, width_basis, "margin-top")?;
    let margin_bottom = definite_px(&style.margin.bottom, style, width_basis, "margin-bottom")?;
    fill_static_inset(
        &mut top,
        &mut bottom,
        height,
        StaticInset {
            value: static_pos.map(|pos| pos.block),
            prefer_start: true,
            margin: margin_top,
            auto_size: "height",
            margin_name: "margin-top",
        },
    )?;
    let (border_y, content_height) = solve_axis(&AbsAxis {
        start: top,
        size: height,
        end: bottom,
        margin_start: margin_top,
        margin_end: margin_bottom,
        extra: extra_y,
        containing: cb.height,
        prefer_start: true,
        auto_start: "top",
        auto_size: "height",
    })?;
    Ok(AbsUsed {
        border_x,
        border_y,
        content_width,
        content_height,
    })
}

#[derive(Clone, Copy)]
struct StaticInset {
    value: Option<f64>,
    prefer_start: bool,
    margin: Option<f64>,
    auto_size: &'static str,
    margin_name: &'static str,
}

/// Uses a recorded static inset when both ends are `auto`.
///
/// An auto size stays shrink-to-fit (`width` / `height`). An auto margin on the
/// anchored side stays unsupported. Specified insets are left alone.
fn fill_static_inset(
    start: &mut Option<f64>,
    end: &mut Option<f64>,
    size: Option<f64>,
    fill: StaticInset,
) -> Result<(), LayoutError> {
    let Some(inset) = fill.value else {
        return Ok(());
    };
    if start.is_some() || end.is_some() {
        return Ok(());
    }
    if size.is_none() {
        return Err(LayoutError::unsupported(fill.auto_size, "auto"));
    }
    if fill.margin.is_none() {
        return Err(LayoutError::unsupported(fill.margin_name, "auto"));
    }
    if fill.prefer_start {
        *start = Some(inset);
    } else {
        *end = Some(inset);
    }
    Ok(())
}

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
        Specified::Auto => Ok(None),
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

fn reject_abs_limit(
    min: &Specified,
    max: &Specified,
    font: f64,
    root: f64,
    basis: Option<f64>,
    min_name: &str,
    max_name: &str,
) -> Result<(), LayoutError> {
    match resolve_specified(min, font, root, basis) {
        SpecifiedPx::Px(value) if value.is_finite() && value <= EPS => {}
        SpecifiedPx::Auto | SpecifiedPx::None => {}
        SpecifiedPx::Px(value) => {
            return Err(LayoutError::unsupported(min_name, &value.to_string()));
        }
    }
    match resolve_specified(max, font, root, basis) {
        SpecifiedPx::Auto | SpecifiedPx::None => {}
        SpecifiedPx::Px(value) => {
            return Err(LayoutError::unsupported(max_name, &value.to_string()));
        }
    }
    Ok(())
}
