#![forbid(unsafe_code)]

//! Horizontal used widths, collapsed margins, and float positions.
//!
//! Spec: CSS 2.2 §8.3.1 (collapsing margins), §10.3.3 (block widths),
//! §10.3.5 (float widths), §9.5 (float placement), §9.4.3 (relative offsets).

use crate::exclusion::{Clear, ExclusionSpace, FloatSide};
use crate::fragment::{Fragment, translate};
use crate::used::{BoxSizing, Edges, SpecifiedPx, UsedStyle};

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
    if !style.relative {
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
