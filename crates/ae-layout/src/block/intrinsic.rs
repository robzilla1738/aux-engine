use super::BlockContext;
use crate::cache::LayoutCache;
use crate::error::LayoutError;
use crate::flow::EPS;
use crate::flow::SolvedInline;
use crate::flow::content_width_spec;
use crate::inline;
use crate::tree::ElementNode;
use crate::tree::Node;
use crate::used::BoxSizing;
use crate::used::Display;
use crate::used::Edges;
use crate::used::Inherited;
use crate::used::OverflowAxes;
use crate::used::Role;
use crate::used::Specified;
use crate::used::SpecifiedPx;
use crate::used::UsedStyle;
use crate::used::is_block_level;
use crate::used::margin_px;
use crate::used::padding_px;
use crate::used::resolve;
use crate::used::resolve_specified;
use ae_text::BaseDirection;
use ae_text::FontSet;
fn needs_intrinsic_size(spec: &Specified) -> bool {
    matches!(
        spec,
        Specified::MinContent | Specified::MaxContent | Specified::FitContent
    )
}

pub(super) fn solve_box_intrinsics(
    style: &UsedStyle,
    ctx: &BlockContext<'_>,
    element: &ElementNode<'_>,
    shrink: bool,
) -> Result<(f64, f64), LayoutError> {
    if shrink
        || needs_intrinsic_size(&style.width)
        || needs_intrinsic_size(&style.min_width)
        || needs_intrinsic_size(&style.max_width)
    {
        // CSS Sizing 3 §4.1, §5.1 and Flexbox §9.9.1. The solver adds the outer
        // border and padding separately. Count each in-flow item exactly once.
        crate::flex::inline_intrinsic_cached(
            element,
            ctx.fonts,
            &ctx.inherited,
            Some(ctx.cache.as_ref()),
        )
    } else {
        Ok((0.0, 0.0))
    }
}

pub(super) fn resolve_intrinsic_spec(
    spec: &Specified,
    min_content: f64,
    max_content: f64,
    available: f64,
) -> Option<f64> {
    match spec {
        Specified::MinContent => Some(min_content.max(0.0)),
        Specified::MaxContent => Some(max_content.max(0.0)),
        Specified::FitContent => Some(
            min_content
                .max(available)
                .min(max_content.max(min_content))
                .max(0.0),
        ),
        _ => None,
    }
}

pub(super) fn transferred_width_from_height(
    style: &UsedStyle,
    width_spec: SpecifiedPx,
    content_height: Option<f64>,
    min_height: f64,
    max_height: Option<f64>,
    extra: f64,
    vertical_extra: f64,
) -> Option<f64> {
    // Spec: CSS Sizing 4 §5.1 — aspect-ratio transfers when the inline size is automatic
    // (including a percentage resolving as `auto` against an indefinite basis).
    if !matches!(width_spec, SpecifiedPx::Auto) {
        return None;
    }
    let ratio = style.aspect_ratio?;
    let raw_h = content_height?;
    let clamped_h = max_height.map_or(raw_h, |m| raw_h.min(m)).max(min_height);
    let transferred = match style.box_sizing {
        BoxSizing::BorderBox => ((clamped_h + vertical_extra) * ratio - extra).max(0.0),
        BoxSizing::ContentBox => (clamped_h * ratio).max(0.0),
    };
    Some(transferred)
}

pub(super) fn apply_ratio_height(
    style: &UsedStyle,
    height_spec: SpecifiedPx,
    element: &ElementNode<'_>,
    solved: &SolvedInline,
    vertical_extra: f64,
    content_height: &mut Option<f64>,
    min_height: &mut f64,
) {
    // Spec: CSS 2.2 §10.5 & CSS Sizing 4 §5.1 — a percentage height against an indefinite
    // containing block behaves as `auto`, so preferred `aspect-ratio` still transfers
    // from the definite inline size (e.g. `<svg width="100%" height="100%" viewBox="...">`).
    if content_height.is_some() || !matches!(height_spec, SpecifiedPx::Auto) {
        return;
    }
    let Some(ratio) = style.aspect_ratio else {
        return;
    };
    let preferred_h = match style.box_sizing {
        BoxSizing::BorderBox => (solved.border_box / ratio - vertical_extra).max(0.0),
        BoxSizing::ContentBox => (solved.content / ratio).max(0.0),
    };
    if element.children.is_empty() || style.overflow != OverflowAxes::Visible {
        *content_height = Some(preferred_h);
    } else {
        *min_height = min_height.max(preferred_h);
    }
}

/// Spec: CSS 2.2 §10.1 & §10.5 — the root element's containing block is the
/// initial containing block (the viewport), so percentage block sizes on the
/// root resolve against viewport height even when the outer block constraint
/// is indefinite. `height: auto` remains content-sized.
pub(super) fn percentage_block_basis(
    ctx: &BlockContext<'_>,
    element: &ElementNode<'_>,
) -> Option<f64> {
    ctx.constraint.percentage_block_basis.or_else(|| {
        (ctx.role == Role::Root)
            .then_some(element.style.viewport_height)
            .flatten()
            .filter(|h| h.is_finite() && *h > 0.0)
    })
}

pub(super) fn resolve_padding_edges(style: &UsedStyle, basis: f64) -> Edges<f64> {
    let font = style.font_size;
    let root = style.root_font_size;
    Edges {
        top: padding_px(&style.padding.top, font, root, basis),
        right: padding_px(&style.padding.right, font, root, basis),
        bottom: padding_px(&style.padding.bottom, font, root, basis),
        left: padding_px(&style.padding.left, font, root, basis),
    }
}

/// Resolves a CSS sizing bound (`min-*`/`max-*`) into content-box pixels,
/// honoring `box-sizing: border-box` (CSS Box Sizing 3 §3).
pub(super) fn resolve_content_bound(
    spec: &Specified,
    style: &UsedStyle,
    basis: Option<f64>,
    extra: f64,
) -> Option<f64> {
    let px = resolve_specified(spec, style.font_size, style.root_font_size, basis);
    content_width_spec(px, style.box_sizing, extra)
}
/// Accumulates min-content and max-content across consecutive inline runs and
/// non-atomic inline descendants while threading CSS Text 3 §4.1.1 white-space
/// collapsing state.
struct InlineIntrinsicAcc {
    collapse: inline::CollapseState,
    min_content: f64,
    line_max: f64,
    best_max: f64,
    pending_space: f64,
    /// Start and end edges of the open `box-decoration-break: clone` boxes,
    /// which every line inside them repeats (CSS Fragmentation 3 §5.4).
    cloned_start: f64,
    cloned_end: f64,
    block_min: f64,
    block_max: f64,
    saw_block: bool,
}

impl InlineIntrinsicAcc {
    fn new() -> Self {
        Self {
            collapse: inline::CollapseState::new(),
            min_content: 0.0,
            line_max: 0.0,
            best_max: 0.0,
            pending_space: 0.0,
            cloned_start: 0.0,
            cloned_end: 0.0,
            block_min: 0.0,
            block_max: 0.0,
            saw_block: false,
        }
    }

    fn push_text(
        &mut self,
        text: &str,
        style: &UsedStyle,
        fonts: &FontSet,
        cache: Option<&LayoutCache>,
    ) -> Result<(), LayoutError> {
        let measured =
            inline::measure_text_in_context_cached(text, style, fonts, &mut self.collapse, cache)?;
        if !measured.emitted {
            return Ok(());
        }
        let body = (measured.max_content - measured.trailing_space).max(0.0);
        if body <= EPS {
            self.pending_space += measured.trailing_space;
        } else {
            self.line_max += self.pending_space + body;
            self.pending_space = measured.trailing_space;
            self.note_unbreakable(measured.min_content);
        }
        Ok(())
    }

    fn push_atomic(&mut self, min: f64, max: f64) {
        self.line_max += self.pending_space + max;
        self.pending_space = 0.0;
        self.note_unbreakable(min);
        self.collapse.note_content();
    }

    /// A piece that may land on a line of its own, inside every cloned box.
    fn note_unbreakable(&mut self, width: f64) {
        self.min_content = self
            .min_content
            .max(width + self.cloned_start + self.cloned_end);
    }

    /// A forced break ends the line inside the cloned boxes and opens them
    /// again on the next one.
    fn forced_break(&mut self) {
        self.line_max += self.cloned_end;
        self.flush_line();
        self.line_max = self.cloned_start;
    }

    fn push_inline_edge(&mut self, px: f64) {
        if px > EPS {
            self.line_max += self.pending_space + px;
            self.pending_space = 0.0;
            self.collapse.note_content();
        }
    }

    fn note_block(&mut self, min: f64, max: f64) {
        self.saw_block = true;
        self.block_min = self.block_min.max(min);
        self.block_max = self.block_max.max(max);
    }

    fn flush_line(&mut self) {
        self.best_max = self.best_max.max(self.line_max);
        self.line_max = 0.0;
        self.pending_space = 0.0;
        self.collapse.note_break();
    }

    fn finish(mut self) -> (f64, f64) {
        self.flush_line();
        let inline_min = self.min_content;
        let inline_max = self.best_max.max(self.min_content);
        if self.saw_block {
            (
                self.block_min.max(inline_min),
                self.block_max.max(inline_max),
            )
        } else {
            (inline_min, inline_max)
        }
    }
}

fn collect_inline_intrinsic(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
    acc: &mut InlineIntrinsicAcc,
) -> Result<(), LayoutError> {
    let next = inherited.child(used);
    for child in &element.children {
        match child {
            Node::Text(text) => acc.push_text(text, used, fonts, cache)?,
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &next)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                if nested_used.float_side.is_none() && is_block_level(nested_used.display) {
                    acc.flush_line();
                    let (min, max) =
                        margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                    acc.note_block(min, max);
                } else if nested_used.float_side.is_none() && nested_used.display == Display::Inline
                {
                    if nested.name.eq_ignore_ascii_case("br") {
                        acc.forced_break();
                        continue;
                    }
                    // Spec: CSS 2.2 §10.3.2 & §10.3.7. Replaced inline elements
                    // (`<img>`, `<svg>`) honor explicit `width` even when `display: inline`.
                    if (nested.name.eq_ignore_ascii_case("img")
                        || nested.name.eq_ignore_ascii_case("svg"))
                        && definite_content_width(&nested_used, None).is_some()
                    {
                        let (min, max) =
                            margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                        acc.push_atomic(min, max);
                        continue;
                    }
                    let font = nested_used.font_size;
                    let root = nested_used.root_font_size;
                    let lead = nested_used.border.left
                        + padding_px(&nested_used.padding.left, font, root, 0.0)
                        + margin_px(&nested_used.margin.left, font, root, 0.0).unwrap_or(0.0);
                    let tail = nested_used.border.right
                        + padding_px(&nested_used.padding.right, font, root, 0.0)
                        + margin_px(&nested_used.margin.right, font, root, 0.0).unwrap_or(0.0);
                    let (start, end) = if nested_used.direction == BaseDirection::Rtl {
                        (tail, lead)
                    } else {
                        (lead, tail)
                    };
                    let outer = (acc.cloned_start, acc.cloned_end);
                    if inline::clones_decorations(nested.style) {
                        acc.cloned_start += start;
                        acc.cloned_end += end;
                    }
                    acc.push_inline_edge(lead);
                    collect_inline_intrinsic(nested, &nested_used, fonts, &next, cache, acc)?;
                    acc.push_inline_edge(tail);
                    (acc.cloned_start, acc.cloned_end) = outer;
                } else {
                    let (min, max) =
                        margin_box_intrinsic_cached(nested, &nested_used, fonts, &next, cache)?;
                    acc.push_atomic(min, max);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn content_intrinsic(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
) -> Result<(f64, f64), LayoutError> {
    content_intrinsic_cached(element, fonts, inherited, None)
}

pub(crate) fn content_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    if element.children.is_empty() {
        return Ok((0.0, 0.0));
    }
    let used = resolve(element.style, inherited)?;
    content_intrinsic_used(element, &used, fonts, inherited, cache)
}

pub(super) fn content_intrinsic_used(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    LayoutError::check_stack()?;
    if element.children.is_empty() || used.container.is_some() {
        return Ok((0.0, 0.0));
    }
    if matches!(used.display, Display::Flex | Display::InlineFlex) {
        return crate::flex::inline_intrinsic_cached(element, fonts, inherited, cache);
    }
    if matches!(used.display, Display::Grid | Display::InlineGrid) {
        return crate::grid::inline_intrinsic_cached(element, fonts, inherited, cache);
    }
    if matches!(used.display, Display::Table | Display::InlineTable) {
        return crate::table::inline_intrinsic(element, used, fonts, inherited);
    }
    let memo = cache.and_then(|c| {
        c.get_intrinsic(element, 1, inherited)
            .map(Ok)
            .or_else(|| c.node_id(element).map(Err))
    });
    if let Some(Ok((_, size))) = memo {
        return Ok(size);
    }
    let mut acc = InlineIntrinsicAcc::new();
    collect_inline_intrinsic(element, used, fonts, inherited, cache, &mut acc)?;
    let size = acc.finish();
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 1, inherited, size);
    }
    Ok(size)
}

pub(crate) fn flow_content_intrinsic_cached(
    element: &ElementNode<'_>,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    if element.children.is_empty() {
        return Ok((0.0, 0.0));
    }
    let memo = cache.and_then(|c| {
        c.get_intrinsic(element, 1, inherited)
            .map(Ok)
            .or_else(|| c.node_id(element).map(Err))
    });
    if let Some(Ok((_, size))) = memo {
        return Ok(size);
    }
    let used = resolve(element.style, inherited)?;
    // Spec: CSS Conditional 5 §2.1 & CSS Containment 3 §3.2 (`inline-size` / `size`
    // containment treats inner intrinsic inline sizes as zero).
    let size = if used.container.is_some() {
        (0.0, 0.0)
    } else if matches!(used.display, Display::Table | Display::InlineTable) {
        crate::table::inline_intrinsic(element, &used, fonts, inherited)?
    } else {
        let mut acc = InlineIntrinsicAcc::new();
        collect_inline_intrinsic(element, &used, fonts, inherited, cache, &mut acc)?;
        acc.finish()
    };
    if let (Some(cache), Some(Err(node_id))) = (cache, memo) {
        cache.insert_intrinsic(node_id, 1, inherited, size);
    }
    Ok(size)
}

/// Computes `(min, max)` outer margin-box inline intrinsic contributions.
///
/// Spec: CSS Sizing 3 §5.2 & CSS 2.2 §10.4 — applies explicit `width`
/// (definite or intrinsic keyword) and clamps both contributions against
/// `max-width` and `min-width` (`min-width` wins over `max-width`).
pub(crate) fn margin_box_intrinsic_cached(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let extra = horizontal_margin_box_extra(used);
    let (min, max) = content_box_intrinsic_contribution(element, used, fonts, inherited, cache)?;
    Ok(((min + extra).max(0.0), (max + extra).max(0.0)))
}

/// Computes `(min, max)` content-box inline intrinsic contributions after
/// applying `width`, `min-width`, and `max-width`.
///
/// Spec: CSS Sizing 3 §5.2 & CSS 2.2 §10.4.
pub(crate) fn content_box_intrinsic_contribution(
    element: &ElementNode<'_>,
    used: &UsedStyle,
    fonts: &FontSet,
    inherited: &Inherited,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let mut cached_inner = None;
    let mut inner = || -> Result<(f64, f64), LayoutError> {
        if let Some(pair) = cached_inner {
            return Ok(pair);
        }
        let pair = crate::flex::inline_intrinsic_cached(element, fonts, inherited, cache)?;
        cached_inner = Some(pair);
        Ok(pair)
    };
    let (mut min, mut max) = if let Some(content) = definite_content_width(used, None) {
        (content, content)
    } else {
        let (lo, hi) = inner()?;
        match used.width {
            Specified::MinContent => (lo, lo),
            Specified::MaxContent => (hi, hi),
            Specified::Auto | Specified::None | Specified::FitContent | Specified::Length(_) => {
                (lo, hi)
            }
        }
    };
    let (min_bound, max_bound) = resolve_intrinsic_inline_bounds(used, &mut inner)?;
    if let Some(max_w) = max_bound {
        min = min.min(max_w);
        max = max.min(max_w);
    }
    min = min.max(min_bound);
    max = max.max(min_bound).max(min);
    Ok((min.max(0.0), max.max(0.0)))
}

/// Resolves `(min_bound, max_bound)` in content-box pixels for intrinsic sizing.
///
/// Spec: CSS Sizing 3 §5.2.1 — unresolved percentage bounds behave as `0`
/// (`min-width`) or `none` (`max-width`) during intrinsic contribution sizing.
pub(crate) fn resolve_intrinsic_inline_bounds(
    used: &UsedStyle,
    inner: &mut impl FnMut() -> Result<(f64, f64), LayoutError>,
) -> Result<(f64, Option<f64>), LayoutError> {
    let pad_border = horizontal_border_padding(used, 0.0);
    let min_bound = match &used.min_width {
        Specified::MinContent => inner()?.0.max(0.0),
        Specified::MaxContent | Specified::FitContent => inner()?.1.max(0.0),
        Specified::Length(_) => {
            let spec =
                resolve_specified(&used.min_width, used.font_size, used.root_font_size, None);
            content_width_spec(spec, used.box_sizing, pad_border).unwrap_or(0.0)
        }
        Specified::Auto | Specified::None => 0.0,
    };
    let max_bound = match &used.max_width {
        Specified::MinContent => Some(inner()?.0.max(0.0)),
        Specified::MaxContent | Specified::FitContent => Some(inner()?.1.max(0.0)),
        Specified::Length(_) => {
            let spec =
                resolve_specified(&used.max_width, used.font_size, used.root_font_size, None);
            content_width_spec(spec, used.box_sizing, pad_border)
        }
        Specified::Auto | Specified::None => None,
    };
    Ok((min_bound, max_bound))
}

fn horizontal_border_padding(used: &UsedStyle, pad_basis: f64) -> f64 {
    used.border.horizontal()
        + padding_px(
            &used.padding.left,
            used.font_size,
            used.root_font_size,
            pad_basis,
        )
        + padding_px(
            &used.padding.right,
            used.font_size,
            used.root_font_size,
            pad_basis,
        )
}

pub(crate) fn definite_content_width(used: &UsedStyle, basis: Option<f64>) -> Option<f64> {
    let spec = resolve_specified(&used.width, used.font_size, used.root_font_size, basis);
    let pad_basis = basis.unwrap_or(0.0);
    let extra = horizontal_border_padding(used, pad_basis);
    if let Some(width) = content_width_spec(spec, used.box_sizing, extra) {
        return Some(width);
    }
    if matches!(used.width, Specified::Auto)
        && let Some(ratio) = used.aspect_ratio
    {
        let h_spec = resolve_specified(&used.height, used.font_size, used.root_font_size, None);
        let v_extra = used.border.vertical()
            + padding_px(
                &used.padding.top,
                used.font_size,
                used.root_font_size,
                pad_basis,
            )
            + padding_px(
                &used.padding.bottom,
                used.font_size,
                used.root_font_size,
                pad_basis,
            );
        if let Some(raw_h) = content_width_spec(h_spec, used.box_sizing, v_extra) {
            let min_h =
                resolve_specified(&used.min_height, used.font_size, used.root_font_size, None);
            let max_h =
                resolve_specified(&used.max_height, used.font_size, used.root_font_size, None);
            let min_px = content_width_spec(min_h, used.box_sizing, v_extra).unwrap_or(0.0);
            let max_px = content_width_spec(max_h, used.box_sizing, v_extra);
            let h = max_px.map_or(raw_h, |m| raw_h.min(m)).max(min_px);
            let transferred = match used.box_sizing {
                BoxSizing::BorderBox => ((h + v_extra) * ratio - extra).max(0.0),
                BoxSizing::ContentBox => (h * ratio).max(0.0),
            };
            return Some(transferred);
        }
    }
    None
}

pub(crate) fn horizontal_margin_box_extra(used: &UsedStyle) -> f64 {
    let font = used.font_size;
    let root = used.root_font_size;
    used.border.horizontal()
        + padding_px(&used.padding.left, font, root, 0.0)
        + padding_px(&used.padding.right, font, root, 0.0)
        + margin_px(&used.margin.left, font, root, 0.0).unwrap_or(0.0)
        + margin_px(&used.margin.right, font, root, 0.0).unwrap_or(0.0)
}
