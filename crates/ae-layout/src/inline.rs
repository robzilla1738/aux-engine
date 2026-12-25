#![forbid(unsafe_code)]

//! Inline formatting context.
//!
//! Spec: CSS 2.2 §9.2.2 and §9.4.2 (atomic inlines and inline formatting),
//! §10.3.9 (inline-block shrink-to-fit), §9.5 (floats shorten line boxes),
//! §9.10 (bidi reordering of a line), §10.8 (line height and `vertical-align`);
//! CSS Text 3 §4.1 (white space) and §5 (line breaking and alignment);
//! CSS Writing Modes 4 §5 (L1/L2 applied per line box).
//! Wrapping is greedy over UAX #14 opportunities, plus `word-break: break-all`
//! and `overflow-wrap`. An atomic inline is one unbreakable margin box.
//! Missing glyphs stay in the line. A `br` element is a zero-width forced
//! break: it ends the line it sits on and contributes its own line box
//! (WHATWG HTML, the `br` element; CSS 2.2 §10.8).
//!
//! A line is fitted in logical order and painted in visual order: units are
//! shaped clusters (their UAX #9 level comes from shaping) and atomic inline
//! boxes (a neutral U+FFFC object at the level of their own `direction`).
//! Line-end white space and the terminating newline take the paragraph level
//! (rule L1); the painted sequence applies rule L2.

use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::LengthPercentage;
use ae_style::ComputedStyle;
use ae_style::computed::{PropertyValue, is_inherited_property};
use ae_text::{
    BaseDirection, BidiParams, Cluster, FontQuery, FontSet, resolved_levels,
    shape_text_with_settings, transform_case,
};

use crate::block::{BlockContext, collect_inline_items, layout_block};
use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::{Clear, ExclusionSpace, FloatSide};
use crate::flow::{EPS, near, shift_fragment};
use crate::fragment::{
    FaceIndex, Fragment, FragmentKind, PhysicalRect, PositionedGlyph, translate,
};
use crate::token::BreakToken;
use crate::tree::{ElementNode, Node};
use crate::used::{
    BlockEllipsis, Display, Hyphens, Inherited, InitialLetter, OverflowAxes, OverflowWrap, Role,
    TextAlign, TextWrapStyle, UsedStyle, WhiteSpace, WordBreak, margin_px, resolve, resolve_length,
    resolve_length_for,
};

pub(crate) struct InlineItem<'a> {
    pub origin: usize,
    /// Relative inline ancestors, outer to inner. `lead` and `tail` are set on
    /// the first and last in-flow item of that inline.
    pub edges: Vec<RelEdge>,
    /// Inline ancestors, outer to inner, that establish an opacity or filter
    /// group. A float keeps these after it leaves the inline.
    pub effect_groups: Vec<NodeSlot>,
    pub body: InlineBody<'a>,
}

impl<'a> InlineItem<'a> {
    pub(crate) fn new(origin: usize, body: InlineBody<'a>) -> Self {
        Self {
            origin,
            edges: Vec::new(),
            effect_groups: Vec::new(),
            body,
        }
    }
}

/// Which logical ends of an inline box an item owns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EdgeSpan {
    None,
    Start,
    End,
    Both,
}

impl EdgeSpan {
    pub(crate) fn starts(self) -> bool {
        matches!(self, Self::Start | Self::Both)
    }

    pub(crate) fn ends(self) -> bool {
        matches!(self, Self::End | Self::Both)
    }

    pub(crate) fn mark_start(&mut self) {
        *self = match *self {
            Self::None => Self::Start,
            Self::End => Self::Both,
            current => current,
        };
    }

    pub(crate) fn mark_end(&mut self) {
        *self = match *self {
            Self::None => Self::End,
            Self::Start => Self::Both,
            current => current,
        };
    }
}

/// One inline ancestor of an in-flow item that contributes horizontal edges.
///
/// Spec: CSS 2.2 §§8.4, 8.5.1, 8.5.3, 10.1.4. `left` and `right` are the
/// physical horizontal margin, border, and padding totals. `span` marks the
/// first and last in-flow item of the inline so fragmented edges are applied
/// once across line breaks. `rtl` selects which physical side is the
/// inline-start/end edge. `cloned` marks `box-decoration-break: clone`, whose
/// edges wrap every line fragment (CSS Fragmentation 3 §5.4).
#[derive(Clone)]
pub(crate) struct RelEdge {
    pub path: Vec<usize>,
    pub relative: bool,
    pub left: f64,
    pub right: f64,
    pub span: EdgeSpan,
    pub rtl: bool,
    pub cloned: bool,
    pub margin_left: f64,
    pub pad_left: f64,
    pub pad_right: f64,
    pub pad_top: f64,
    pub pad_bottom: f64,
    pub border_left: f64,
    pub ascent: f64,
    pub descent: f64,
}

pub(crate) enum InlineBody<'a> {
    Text {
        text: &'a str,
        style: &'a ComputedStyle,
        inherited: Inherited,
        /// The element whose character data this run is, or `None` when the
        /// element is itself anonymous. Its slot becomes the run's identity.
        node: Option<NodeSlot>,
    },
    Float(&'a ElementNode<'a>),
    Atomic {
        element: &'a ElementNode<'a>,
        inherited: Inherited,
        /// Element path of this atomic inline box inside its enclosing flow.
        path: Vec<usize>,
        /// Whether a line may break before this box.
        wraps: bool,
    },
    /// A ruby container: its bases sit on the line and its annotations
    /// are stacked above them.
    Ruby {
        element: &'a ElementNode<'a>,
        inherited: Inherited,
    },
    /// A relative inline with no in-flow content. It still generates a box.
    Marker,
    /// Zero-width logical position an inline-level out-of-flow box would have
    /// occupied. It never paints and never contributes inline size.
    StaticMark {
        /// Element path used to match the position when the absolute box is placed.
        path: Vec<usize>,
    },
    /// A `br` element. Zero width. Ends the line it sits on.
    Break {
        element: &'a ElementNode<'a>,
        inherited: Inherited,
    },
    /// Text whose used style is already the anonymous item's inherited style.
    Prepared {
        text: &'a str,
        used: &'a UsedStyle,
        node: Option<NodeSlot>,
        box_pseudo: Option<ae_style::computed::BoxPseudo>,
    },
}

pub(crate) struct LineContext<'a> {
    pub block: &'a UsedStyle,
    pub constraint: &'a ConstraintSpace,
    pub fonts: &'a FontSet,
    pub inherited: &'a Inherited,
    pub content_width: f64,
    pub content_x: f64,
    pub content_y: f64,
    /// Computed `::first-line` style of the block container, when one applies.
    pub first_line: Option<&'a ComputedStyle>,
    /// Style object of the block container that owns `first_line`. Direct
    /// character data must use the pseudo style as-is; only descendants merge
    /// their own declarations over it.
    pub first_line_origin: Option<&'a ComputedStyle>,
    /// Shared pass-local cache, when available.
    pub cache: Option<Rc<LayoutCache>>,
    /// Physical-to-layout axis mapping for shape images in a vertical context.
    pub shape_axes: crate::shape_image::ShapeAxes,
}

pub(crate) struct LineLayout {
    pub lines: Vec<Fragment>,
    pub floats: Vec<Fragment>,
    pub end_y: f64,
    pub break_token: Option<BreakToken>,
    /// Padding boxes of relative inlines, unioned when the inline split, plus
    /// any relative-inline boxes adopted from nested static atomic inline boxes.
    pub inline_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    /// Table-row border boxes adopted from nested static atomic inline boxes.
    pub row_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    /// Static anchors adopted from nested static atomic inline boxes.
    pub atomic_static_anchors: Vec<(Vec<usize>, crate::block::StaticAnchor)>,
    /// Out-of-flow subtrees dropped inside nested atomic inline boxes.
    pub dropped_out_of_flow: usize,
    /// Inline-start and block-start positions of inline-level out-of-flow boxes in this IFC.
    ///
    /// Spec: CSS 2.2 §10.3.7 and §10.6.4.
    pub static_marks: Vec<(Vec<usize>, f64, f64)>,
}

struct ShapedRun {
    clusters: Vec<Cluster>,
    /// Content ascent and descent of the run's first available font, which
    /// alone sizes the inline box under a definite `line-height`.
    primary_content: (f64, f64),
    letter_spacing: f64,
    word_spacing: f64,
    word_break: WordBreak,
    overflow_wrap: OverflowWrap,
    wraps: bool,
    /// `white-space: pre` and `pre-wrap` keep every space. Other values collapse
    /// a space that does not fit, instead of carrying it onto the next line.
    preserve_spaces: bool,
    /// Extra `text-autospace` spacing (CSS px) before each cluster.
    autospace_before: Vec<f64>,
    /// Whether each cluster receives a `text-emphasis` mark.
    emphasis_ok: Vec<bool>,
    /// Whether a hyphenated break is permitted immediately before each cluster.
    hyphen_break_before: Vec<bool>,
    /// Shaped glyphs and advance for `hyphenate-character` when a hyphen break fires.
    hyphen_glyphs: Vec<ae_text::ShapedGlyph>,
    hyphen_advance: f64,
    hyphen_face_index: usize,
    /// [`ae_text::Cluster::size_scale`] of the hyphenation string.
    hyphen_size_scale: f64,
    hyphen_limit_lines: Option<usize>,
}

struct AtomicBox {
    /// Whether a line may break before this box.
    wraps: bool,
    fragment: Fragment,
    margin_width: f64,
    margin_left: f64,
    above: f64,
    below: f64,
    baseline: f64,
    align: VerticalAlign,
    /// Used `clear` value; clearance applies to the line box holding the box.
    clear: Clear,
    /// Font size of the box, the basis for `sub` and `super`.
    font_size: f64,
    /// UAX #9 level of the neutral object the box contributes to the line.
    level: u8,
    /// Path of this atomic box inside its enclosing flow, for adopting records.
    path: Vec<usize>,
    inline_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    row_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    static_anchors: Vec<(Vec<usize>, crate::block::StaticAnchor)>,
    dropped_out_of_flow: usize,
}

/// `vertical-align` of one inline-level box.
///
/// Spec: CSS 2.2 §10.8.1. `sub` and `super` offsets are UA-defined; this
/// implementation uses the CSS 2.1 recommendation (−0.2em and +1/3em).
/// `middle` needs half the parent's x-height, which the face API does not
/// expose, so this UA uses half of 0.5em (`0.25em`). `top` and `bottom`
/// resolve against the finished line box and therefore do not change it.
#[derive(Clone, Copy)]
enum VerticalAlign {
    Baseline,
    Sub,
    Super,
    TextTop,
    TextBottom,
    Middle,
    Top,
    Bottom,
    /// `<length>` or `<percentage>` raise; positive is up.
    Raise(f64),
}

/// Parent metrics `vertical-align` resolves against.
#[derive(Clone, Copy)]
struct AlignBasis {
    /// Font size of the aligned box, the basis for `sub` and `super`.
    font_size: f64,
    /// Parent content-area top, as a distance above the baseline.
    parent_ascent: f64,
    /// Parent content-area bottom, as a distance below the baseline.
    parent_descent: f64,
    /// Parent font size, the basis for the `middle` x-height.
    parent_font_size: f64,
    /// Line box ascent, used only by `top` and `bottom`.
    line_ascent: f64,
    /// Line box height, used only by `top` and `bottom`.
    line_height: f64,
}

impl VerticalAlign {
    /// Distance the box is raised above the baseline; negative lowers.
    fn shift(self, box_ascent: f64, box_descent: f64, basis: &AlignBasis) -> f64 {
        match self {
            Self::Baseline => 0.0,
            Self::Raise(px) => px,
            Self::Sub => -0.2 * basis.font_size,
            Self::Super => basis.font_size / 3.0,
            Self::TextTop => basis.parent_ascent - box_ascent,
            Self::TextBottom => box_descent - basis.parent_descent,
            // Spec: CSS 2.2 §10.8.1 — align the vertical midpoint of the box with
            // the parent's baseline plus half the parent's x-height (above the
            // baseline, so positive upward shift).
            Self::Middle => 0.25 * basis.parent_font_size - (box_ascent - box_descent) / 2.0,
            Self::Top => basis.line_ascent - box_ascent,
            Self::Bottom => box_descent - (basis.line_height - basis.line_ascent),
        }
    }

    /// `top` and `bottom` align to the finished line box, so they cannot
    /// contribute to it while it is being fitted.
    fn detached(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Metrics and shaped text the same run has when `::first-line` applies.
///
/// The first formatted line is known only after fitting, so shaping keeps a
/// parallel form rather than destructively restyling the run. Cluster indexes
/// may differ between the two shapes; the first line's end is converted back
/// through byte offsets before later lines are fitted.
struct FirstLineRun {
    shaped: ShapedRun,
    font_size: f64,
    line_height: Option<f64>,
    align: VerticalAlign,
}

struct InitialLetterRun {
    spec: InitialLetter,
    text: String,
    font: FontQuery,
    features: std::collections::BTreeMap<[u8; 4], u32>,
    node: Option<NodeSlot>,
    box_pseudo: Option<ae_style::computed::BoxPseudo>,
    direction: BaseDirection,
}

struct Run {
    is_float: bool,
    is_marker: bool,
    /// A `br` forced break. Contributes [`Self::box_ascent`] and ends the line.
    is_break: bool,
    element: Option<usize>,
    /// Element a text run belongs to; its slot identifies the text fragment.
    node: Option<NodeSlot>,
    box_pseudo: Option<ae_style::computed::BoxPseudo>,
    text_box: ae_style::computed::TextBoxOrigin,
    shaped: Option<ShapedRun>,
    first_line: Option<FirstLineRun>,
    atomic: Option<AtomicBox>,
    initial_letter: Option<Box<InitialLetterRun>>,
    lead: f64,
    tail: f64,
    edges: Vec<RelEdge>,
    /// Grouping inline ancestors (opacity/filter), outer to inner.
    effect_groups: Vec<NodeSlot>,
    /// Ascent and descent of a zero-width inline box: a relative marker, or
    /// the line box a forced break contributes to the line it ends.
    box_ascent: f64,
    box_descent: f64,
    align: VerticalAlign,
    /// Font size of the box, for `sub`, `super`, and `middle`.
    font_size: f64,
    /// Used `line-height` of the box; `None` is `normal`.
    line_height: Option<f64>,
    /// Element path when this run is only the logical position of an
    /// inline-level out-of-flow box.
    static_mark: Option<Vec<usize>>,
    /// UAX #9 level for a non-text unit (atomic box or marker).
    level: u8,
}

impl Run {
    fn new(is_float: bool, is_marker: bool, element: Option<usize>) -> Self {
        Self {
            is_float,
            is_marker,
            is_break: false,
            element,
            node: None,
            box_pseudo: None,
            text_box: ae_style::computed::TextBoxOrigin::Principal,
            shaped: None,
            first_line: None,
            atomic: None,
            initial_letter: None,
            lead: 0.0,
            tail: 0.0,
            edges: Vec::new(),
            effect_groups: Vec::new(),
            box_ascent: 0.0,
            box_descent: 0.0,
            align: VerticalAlign::Baseline,
            font_size: 0.0,
            line_height: None,
            static_mark: None,
            level: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cursor {
    item: usize,
    cluster: usize,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn layout_lines(
    items: &[InlineItem<'_>],
    ctx: &LineContext<'_>,
    exclusions: &mut ExclusionSpace,
    resume: Option<&BreakToken>,
) -> Result<LineLayout, LayoutError> {
    LayoutError::check_stack()?;
    let runs = shape_items(items, ctx)?;
    let strut = strut(ctx);
    let strut_ascent = strut.ascent;
    let strut_height = strut.height;
    let mut cursor = resume_cursor(&runs, resume);
    let mut local_y = ctx.content_y;
    let mut lines = Vec::new();
    let mut floats = Vec::new();
    let mut spans = Vec::new();
    let mut atomic_inline_bounds = Vec::new();
    let mut atomic_row_bounds = Vec::new();
    let mut atomic_static_anchors = Vec::new();
    let mut dropped_out_of_flow = 0usize;
    let mut static_marks = Vec::new();
    let mut placed_floats = std::collections::BTreeSet::new();
    let mut first_line = resume.is_none();
    let mut consecutive_hyphens = 0usize;
    let mut max_wrap_width: Option<f64> = None;

    // Spec: CSS Inline 3 §2 (`initial-letter`) — place a leading `::first-letter`
    // initial letter sized to `size` lines and sunk by `sink` lines, adding an
    // exclusion so lines 1..=sink wrap beside it.
    if resume.is_none()
        && let Some(il_idx) = runs.iter().position(|r| r.initial_letter.is_some())
        && runs[..il_idx]
            .iter()
            .all(|r| r.is_float || r.static_mark.is_some())
        && let Some(il) = runs[il_idx].initial_letter.as_ref()
    {
        let (il_fragment, exc_side, exc_x, exc_w, exc_h) =
            place_initial_letter(il, &strut, ctx, local_y)?;
        exclusions.insert(
            exc_side,
            ctx.constraint.bfc_inline_offset + exc_x,
            ctx.constraint.bfc_block_offset + local_y,
            exc_w,
            exc_h,
            None,
        );
        floats.push(il_fragment);
        cursor = Cursor {
            item: il_idx + 1,
            cluster: 0,
        };
    }

    // Spec: CSS Text 4 §5.2 (`text-wrap-style: balance | pretty`) — when no
    // floats or fragmentation apply, adjust the wrap target width to balance
    // lines (<= 6 lines) or reduce short orphan last lines.
    if resume.is_none()
        && ctx.constraint.fragmentainer_block_size.is_none()
        && !runs
            .iter()
            .any(|r| r.is_float || r.initial_letter.is_some())
        && matches!(
            ctx.block.text_wrap_style,
            TextWrapStyle::Balance | TextWrapStyle::Pretty
        )
        && ctx.content_width > EPS
    {
        max_wrap_width = choose_wrap_width(
            &runs,
            cursor,
            ctx.content_width,
            &strut,
            ctx.first_line.is_some(),
            ctx.block.text_wrap_style,
        );
    }
    let line_clamp = ctx.block.line_clamp;
    let mut clamped = false;
    loop {
        let mut line_exclusions: Option<ExclusionSpace> = None;
        if cursor.item >= runs.len() {
            break;
        }
        if runs[cursor.item].is_float {
            let index = runs[cursor.item].element.unwrap_or(cursor.item);
            if placed_floats.insert(cursor.item) {
                let fragment = place_item_float(items, index, ctx, exclusions, local_y)?;
                floats.push(fragment);
            }
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        if !runs[cursor.item].is_marker
            && !runs[cursor.item].is_break
            && runs[cursor.item].atomic.is_none()
            && runs[cursor.item]
                .shaped
                .as_ref()
                .is_none_or(|run| cursor.cluster >= run.clusters.len())
        {
            // Spec: CSS 2.2 §10.3.7 & §10.6.4 — a leading static-position mark
            // with no preceding inline content anchors at the current line's
            // inline-start content edge and block-start `local_y` (preserving
            // container `padding-top` and preceding blocks/lines).
            if let Some(path) = runs[cursor.item].static_mark.as_ref() {
                let x = if ctx.block.direction == BaseDirection::Ltr {
                    ctx.content_x
                } else {
                    ctx.content_x + ctx.content_width
                };
                static_marks.push((path.clone(), x, local_y));
            }
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        if let Some(atomic) = runs[cursor.item].atomic.as_ref()
            && atomic.clear != Clear::None
        {
            let limit = exclusions.clear_limit(atomic.clear) - ctx.constraint.bfc_block_offset;
            if limit > local_y + EPS {
                local_y = limit;
            }
        }
        let probe = strut_height.max(EPS);
        let band = line_band(ctx, exclusions, local_y, probe);
        let indent = if first_line {
            resolve_length(
                &ctx.block.text_indent,
                ctx.block.font_size,
                ctx.block.root_font_size,
                Some(ctx.content_width),
            )
            .unwrap_or(0.0)
        } else {
            0.0
        };
        let band_available = (band.width - indent).max(0.0);
        let available = max_wrap_width.map_or(band_available, |w| {
            (w - indent).max(0.0).min(band_available)
        });
        let use_first_line = first_line && ctx.first_line.is_some();
        let mut band = band;
        let mut fitted = fit_line_with_hyphens(
            &runs,
            cursor,
            available,
            &strut,
            use_first_line,
            consecutive_hyphens,
        );
        // A float is out of flow, but the point where its marker occurs does
        // not split the inline formatting context. Fit once, place floats the
        // line reaches, then refit against their exclusions. Iterating also
        // reaches floats that become visible to the narrower or wider retry.
        for _ in 0..runs.len() {
            let pending: Vec<usize> = (cursor.item..fitted.end.item)
                .filter(|index| runs[*index].is_float && !placed_floats.contains(index))
                .collect();
            if pending.is_empty() {
                break;
            }
            let first_pending = pending[0];
            // A float that comes after all the content of the line does not
            // shorten that line: the content was laid out before it. Keep the
            // exclusions as they stood before those floats for this line.
            let trailing = !has_content_after(&runs, first_pending, fitted.end, first_line);
            if trailing {
                line_exclusions = Some(exclusions.clone());
            }
            for item in pending {
                placed_floats.insert(item);
                let index = runs[item].element.unwrap_or(item);
                let fragment = place_item_float(items, index, ctx, exclusions, local_y)?;
                floats.push(fragment);
            }
            if trailing {
                break;
            }
            band = line_band(ctx, exclusions, local_y, probe);
            let band_available = (band.width - indent).max(0.0);
            let available = max_wrap_width.map_or(band_available, |w| {
                (w - indent).max(0.0).min(band_available)
            });
            fitted = fit_line_with_hyphens(
                &runs,
                cursor,
                available,
                &strut,
                use_first_line,
                consecutive_hyphens,
            );
        }
        // The strut probe approximates line height before content is fitted;
        // an inline-block or tall atomic box makes the actual line box taller,
        // so re-evaluate the shaped band against the fitted line height.
        let mut band_height = probe;
        for _ in 0..3 {
            let next_height = fitted.height.max(strut_height).max(EPS);
            if (next_height - band_height).abs() <= 1e-9 {
                break;
            }
            band_height = next_height;
            band = line_band(
                ctx,
                line_exclusions.as_ref().unwrap_or(exclusions),
                local_y,
                band_height,
            );
            let band_available = (band.width - indent).max(0.0);
            let available = max_wrap_width.map_or(band_available, |w| {
                (w - indent).max(0.0).min(band_available)
            });
            fitted = fit_line_with_hyphens(
                &runs,
                cursor,
                available,
                &strut,
                use_first_line,
                consecutive_hyphens,
            );
        }
        // Spec: CSS 2.2 §9.5 — if a shortened line box is too small to
        // contain any content, shift it downward until it fits beside the
        // floats or no floats remain. This applies to an unbreakable text run
        // as well as an atomic inline: a word wider than the remaining band
        // moves below the float instead of overflowing through it. Shape-outside
        // contours vary with y, so the first fitting position can be anywhere
        // along the float.
        let available = (band.width - indent).max(0.0);
        if exclusions.has_shaped_float()
            && !fitted.stuck
            && fitted.ink > available + EPS
            && let Some(shifted_y) =
                find_line_shift(ctx, exclusions, local_y, band_height, indent, fitted.ink)
        {
            local_y = shifted_y;
            continue;
        }
        if let Some(limit) = ctx.constraint.fragmentainer_block_size
            && !lines.is_empty()
            && local_y + fitted.height.max(strut_height) > limit + EPS
        {
            let mut inline_bounds = relative_inline_blocks(spans);
            inline_bounds.extend(atomic_inline_bounds);
            return Ok(LineLayout {
                lines,
                floats,
                end_y: local_y,
                break_token: Some(token_at(&runs, cursor)),
                inline_bounds,
                row_bounds: atomic_row_bounds,
                atomic_static_anchors,
                dropped_out_of_flow,
                static_marks,
            });
        }
        let height = fitted.height.max(strut_height);
        let ascent = fitted.ascent.max(strut_ascent);
        let justify = ctx.block.text_align == TextAlign::Justify
            && !fitted.stuck
            && !ends_at_forced_break(&runs, fitted.end)
            && has_remaining_content(&runs, fitted.end);
        let frame = LineFrame {
            band: &band,
            indent,
            y: local_y,
            height,
            ascent,
            ctx,
            first_line: use_first_line,
            justify,
        };
        let (mut fragment, line_spans, line_static_marks, adopted) =
            build_line(&runs, cursor, &fitted, &frame);
        spans.extend(line_spans);
        static_marks.extend(line_static_marks);
        atomic_inline_bounds.extend(adopted.inline_bounds);
        atomic_row_bounds.extend(adopted.row_bounds);
        atomic_static_anchors.extend(adopted.static_anchors);
        dropped_out_of_flow = dropped_out_of_flow.saturating_add(adopted.dropped_out_of_flow);
        let next_cursor = if use_first_line {
            normal_cursor_after_first_line(&runs, fitted.end)
        } else {
            fitted.end
        };
        if let Some(limit) = line_clamp
            && lines.len() + 1 == limit
            && has_remaining_content(&runs, next_cursor)
        {
            if let Some(ellipsis) = ellipsis_text(&ctx.block.block_ellipsis) {
                apply_line_ellipsis(&mut fragment, ellipsis, (band.width - indent).max(0.0), ctx);
            }
            lines.push(fragment);
            local_y += height;
            clamped = true;
            break;
        }
        lines.push(fragment);
        local_y += height;
        consecutive_hyphens = if fitted.is_hyphen {
            consecutive_hyphens.saturating_add(1)
        } else {
            0
        };
        cursor = next_cursor;
        first_line = false;
        if fitted.stuck {
            break;
        }
    }
    let _ = clamped;
    let mut inline_bounds = relative_inline_blocks(spans);
    inline_bounds.extend(atomic_inline_bounds);
    Ok(LineLayout {
        lines,
        floats,
        end_y: local_y,
        break_token: None,
        inline_bounds,
        row_bounds: atomic_row_bounds,
        atomic_static_anchors,
        dropped_out_of_flow,
        static_marks,
    })
}

/// Containing blocks of relative inlines, one per box path.
///
/// Spec: CSS Position 3 §2.1 — for an inline box the containing block is the
/// bounding box around the padding boxes of the first and last inline boxes the
/// element generated, so an inline split across lines keeps a containing block
/// rather than losing one. A single-fragment inline reports that fragment.
fn relative_inline_blocks(
    spans: Vec<(Vec<usize>, PhysicalRect)>,
) -> Vec<(Vec<usize>, PhysicalRect)> {
    let mut first = std::collections::BTreeMap::<Vec<usize>, PhysicalRect>::new();
    let mut last = std::collections::BTreeMap::<Vec<usize>, PhysicalRect>::new();
    for (path, rect) in spans {
        first.entry(path.clone()).or_insert(rect);
        last.insert(path, rect);
    }
    first
        .into_iter()
        .filter_map(|(path, first)| {
            let last = last.get(&path)?;
            Some((path, bounding_box(first, *last)))
        })
        .collect()
}

/// Smallest rectangle covering both inline padding boxes.
fn bounding_box(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    PhysicalRect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
}

struct Band {
    x: f64,
    width: f64,
}

struct Fit {
    /// Where the next line starts.
    end: Cursor,
    /// Exclusive end of the units painted on this line.
    content_end: Cursor,
    ink: f64,
    ascent: f64,
    height: f64,
    stuck: bool,
    /// Whether this line broke at a hyphenation opportunity and must draw `hyphenate-character`.
    is_hyphen: bool,
    hyphen_run: usize,
}

/// Cross-run white space collapsing state for an inline formatting context.
///
/// Spec: CSS Text 3 §4.1.1 (Phase I: Collapsing and Transformation).
pub(crate) struct CollapseState {
    at_line_start: bool,
    prev_was_space: bool,
}

impl CollapseState {
    pub(crate) fn new() -> Self {
        Self {
            at_line_start: true,
            prev_was_space: false,
        }
    }

    pub(crate) fn note_break(&mut self) {
        self.at_line_start = true;
        self.prev_was_space = false;
    }

    pub(crate) fn note_content(&mut self) {
        self.at_line_start = false;
        self.prev_was_space = false;
    }
}

#[allow(clippy::too_many_lines)]
fn shape_items(items: &[InlineItem<'_>], ctx: &LineContext<'_>) -> Result<Vec<Run>, LayoutError> {
    let mut runs = Vec::new();
    let mut collapse_state = CollapseState::new();
    let mut prev_char: Option<char> = None;
    for (index, item) in items.iter().enumerate() {
        let lead = edge_start_width(&item.edges);
        let tail = edge_end_width(&item.edges);
        match &item.body {
            InlineBody::Float(_) => {
                let mut run = Run::new(true, false, Some(index));
                run.edges = Vec::new();
                runs.push(run);
            }
            InlineBody::StaticMark { path } => {
                let mut run = Run::new(false, false, Some(index));
                run.edges.clone_from(&item.edges);
                run.static_mark = Some(path.clone());
                runs.push(run);
            }
            InlineBody::Marker => {
                let (ascent, descent) = edge_font(&item.edges);
                let mut run = Run::new(false, true, None);
                run.lead = lead;
                run.tail = tail;
                run.edges.clone_from(&item.edges);
                run.box_ascent = ascent;
                run.box_descent = descent;
                runs.push(run);
            }
            InlineBody::Break { element, inherited } => {
                push_break_run(&mut runs, index, element, inherited, ctx)?;
                collapse_state.note_break();
                prev_char = None;
            }
            InlineBody::Atomic {
                element,
                inherited,
                path,
                wraps,
            } => {
                let mut atomic = layout_atomic(element, *inherited, path, ctx)?;
                atomic.wraps = *wraps;
                let mut run = Run::new(false, false, Some(index));
                run.lead = lead;
                run.tail = tail;
                run.edges.clone_from(&item.edges);
                run.effect_groups.clone_from(&item.effect_groups);
                run.align = atomic.align;
                run.level = atomic.level;
                run.font_size = atomic.font_size;
                run.atomic = Some(atomic);
                runs.push(run);
                collapse_state.note_content();
                prev_char = None;
            }
            InlineBody::Ruby { element, inherited } => {
                let atomic = layout_ruby(element, *inherited, ctx)?;
                let mut run = Run::new(false, false, Some(index));
                run.lead = lead;
                run.tail = tail;
                run.edges.clone_from(&item.edges);
                run.effect_groups.clone_from(&item.effect_groups);
                run.align = atomic.align;
                run.level = atomic.level;
                run.font_size = atomic.font_size;
                run.atomic = Some(atomic);
                runs.push(run);
                collapse_state.note_content();
                prev_char = None;
            }
            InlineBody::Text {
                text,
                style,
                inherited,
                node,
            } => {
                let used = crate::used::resolve_cached(style, inherited, ctx.cache.as_deref())?;
                let align = inline_align(style, &used)?;
                let first_line = ctx
                    .first_line
                    .map(|first_line| {
                        let merged;
                        let pseudo_style = if ctx
                            .first_line_origin
                            .is_some_and(|origin| std::ptr::eq(origin, *style))
                        {
                            first_line
                        } else {
                            merged = merged_first_line_style(style, first_line);
                            &merged
                        };
                        let used = resolve(pseudo_style, inherited)?;
                        let align = inline_align(pseudo_style, &used)?;
                        Ok::<_, LayoutError>((used, align))
                    })
                    .transpose()?;
                push_shaped_text(
                    &mut runs,
                    ctx.fonts,
                    ctx.cache.as_deref(),
                    &ShapedText {
                        text,
                        used: &used,
                        first_line: first_line.as_ref().map(|(used, align)| FirstLineText {
                            used,
                            align: *align,
                        }),
                        box_pseudo: style.box_pseudo,
                        text_box: style.text_box,
                        node: *node,
                        align,
                        lead,
                        tail,
                        edges: &item.edges,
                        effect_groups: &item.effect_groups,
                    },
                    &mut collapse_state,
                    &mut prev_char,
                )?;
            }
            InlineBody::Prepared {
                text,
                used,
                node,
                box_pseudo,
            } => {
                push_shaped_text(
                    &mut runs,
                    ctx.fonts,
                    ctx.cache.as_deref(),
                    &ShapedText {
                        text,
                        used,
                        first_line: None,
                        box_pseudo: *box_pseudo,
                        text_box: ae_style::computed::TextBoxOrigin::Principal,
                        node: *node,
                        align: VerticalAlign::Baseline,
                        lead,
                        tail,
                        edges: &item.edges,
                        effect_groups: &item.effect_groups,
                    },
                    &mut collapse_state,
                    &mut prev_char,
                )?;
            }
        }
    }
    Ok(runs)
}

struct FirstLineText<'a> {
    used: &'a UsedStyle,
    align: VerticalAlign,
}

struct ShapedText<'a> {
    box_pseudo: Option<ae_style::computed::BoxPseudo>,
    text_box: ae_style::computed::TextBoxOrigin,
    text: &'a str,
    used: &'a UsedStyle,
    first_line: Option<FirstLineText<'a>>,
    node: Option<NodeSlot>,
    align: VerticalAlign,
    lead: f64,
    tail: f64,
    edges: &'a [RelEdge],
    effect_groups: &'a [NodeSlot],
}

/// Composes an inline element's style over the block container's `::first-line`
/// style. Inherited properties win only when the inline element actually declared
/// them; non-inherited properties always belong to the inline box itself.
///
/// Spec: CSS Pseudo-Elements 4 §2.1 — `::first-line` behaves like a pseudo-element
/// wrapped around the first formatted line's inline content.
fn merged_first_line_style(style: &ComputedStyle, first_line: &ComputedStyle) -> ComputedStyle {
    let mut merged = first_line.clone();
    for (name, value) in &style.properties {
        if style.specified.contains(name) || !is_inherited_property(name) {
            merged.properties.insert(name, value.clone());
        }
    }
    merged
}

fn shape_cached(
    text: &str,
    query: &FontQuery,
    fonts: &FontSet,
    features: &std::collections::BTreeMap<[u8; 4], u32>,
    cache: Option<&LayoutCache>,
) -> Result<Arc<ae_text::ShapedText>, LayoutError> {
    if let Some(cache) = cache {
        cache.shape_text(text, query, fonts, features)
    } else {
        Ok(Arc::new(shape_text_with_settings(
            text, query, fonts, features,
        )?))
    }
}

fn push_shaped_text(
    runs: &mut Vec<Run>,
    fonts: &FontSet,
    cache: Option<&LayoutCache>,
    text: &ShapedText<'_>,
    collapse_state: &mut CollapseState,
    prev_char: &mut Option<char>,
) -> Result<(), LayoutError> {
    if text
        .first_line
        .as_ref()
        .is_some_and(|first_line| first_line.used.text_transform != text.used.text_transform)
    {
        return Err(LayoutError::unsupported(
            "text-transform",
            "different first-line value",
        ));
    }
    let prepared = prepare_text_in_context(
        text.text,
        text.used.white_space,
        text.used.tab_size,
        text.used.text_transform,
        collapse_state,
    );
    if prepared.is_empty() {
        return Ok(());
    }
    let shaped = shape_cached(
        &prepared,
        &text.used.font,
        fonts,
        &text.used.features,
        cache,
    )?;
    let main_shaped = build_shaped_run(&prepared, shaped, text.used, fonts, cache, *prev_char);
    *prev_char = prepared.chars().last();
    let mut run = Run::new(false, false, None);
    run.node = text.node;
    run.box_pseudo = text.box_pseudo;
    run.text_box = text.text_box;
    run.lead = text.lead;
    run.tail = text.tail;
    run.edges = text.edges.to_vec();
    run.effect_groups = text.effect_groups.to_vec();
    run.align = text.align;
    run.font_size = text.used.font_size;
    run.line_height = text.used.line_height;
    if text.box_pseudo == Some(ae_style::computed::BoxPseudo::FirstLetter)
        && let Some(spec) = text.used.initial_letter
    {
        run.initial_letter = Some(Box::new(InitialLetterRun {
            spec,
            text: prepared.clone(),
            font: text.used.font.clone(),
            features: text.used.features.clone(),
            node: text.node,
            box_pseudo: text.box_pseudo,
            direction: text.used.direction,
        }));
    }
    run.shaped = Some(main_shaped);
    if let Some(first_line) = &text.first_line {
        let fl_shaped = shape_cached(
            &prepared,
            &first_line.used.font,
            fonts,
            &first_line.used.features,
            cache,
        )?;
        run.first_line = Some(FirstLineRun {
            shaped: build_shaped_run(&prepared, fl_shaped, first_line.used, fonts, cache, None),
            font_size: first_line.used.font_size,
            line_height: first_line.used.line_height,
            align: first_line.align,
        });
    }
    runs.push(run);
    Ok(())
}

fn build_shaped_run(
    prepared: &str,
    shaped: Arc<ae_text::ShapedText>,
    used: &UsedStyle,
    fonts: &FontSet,
    cache: Option<&LayoutCache>,
    prev_run_char: Option<char>,
) -> ShapedRun {
    // A cache hit unpacks its own copy, which becomes the run's.
    let mut clusters = Arc::unwrap_or_clone(shaped).clusters;
    let n = clusters.len();
    let mut autospace_before = vec![0.0; n];
    // Empty unless emphasis marks are asked for.
    let mut emphasis_ok = Vec::new();
    let mut hyphen_break_before = vec![false; n];
    let skip_opts =
        used.emphasis_skip.map(
            |(spaces, punctuation, symbols, narrow)| ae_text::EmphasisSkip {
                spaces,
                punctuation,
                symbols,
                narrow,
            },
        );
    let mut prev_ch = prev_run_char;
    let mut prev_was_soft_hyphen = false;
    for (i, cluster) in clusters.iter_mut().enumerate() {
        let slice = prepared.get(cluster.start..cluster.end).unwrap_or("");
        if let Some(skip) = skip_opts {
            emphasis_ok.push(!cluster.is_newline && !ae_text::should_skip_emphasis(slice, skip));
        }
        let cur_ch = slice.chars().next();
        if let (Some(p), Some(c)) = (prev_ch, cur_ch)
            && !cluster.is_newline
            && !used.is_vertical
        {
            autospace_before[i] =
                ae_text::autospace_between_em(p, c, used.text_autospace) * used.font_size;
        }
        // UAX #14 emits a plain break_before after U+00AD; clear it so `hyphens: none`
        // suppresses the break and `manual`/`auto` classify it as a hyphenated break
        // that renders `hyphenate-character`.
        if prev_was_soft_hyphen {
            cluster.break_before = false;
            prev_was_soft_hyphen = false;
        }
        // Soft hyphen (U+00AD): always invisible when unbroken; permits hyphenated
        // break immediately after when `hyphens` is `manual` or `auto`.
        if slice.chars().any(ae_text::is_soft_hyphen) {
            cluster.advance = 0.0;
            cluster.glyphs.clear();
            prev_was_soft_hyphen = true;
            if used.hyphens != Hyphens::None && i + 1 < n {
                hyphen_break_before[i + 1] = true;
            }
        }
        if let Some(last) = slice.chars().last() {
            prev_ch = Some(last);
        }
    }
    // Spec: CSS Text 3 §5.4 — automatic hyphenation requires a language tag.
    if used.hyphens == Hyphens::Auto && used.font.lang.is_some() {
        mark_auto_hyphen_points(
            prepared,
            &clusters,
            used.hyphenate_limit_chars,
            &mut hyphen_break_before,
        );
    }
    let has_hyphen = hyphen_break_before.iter().any(|&h| h);
    let (hyphen_glyphs, hyphen_advance, hyphen_face_index, hyphen_size_scale) = if has_hyphen
        && !used.hyphenate_character.is_empty()
        && let Ok(hshaped) = shape_cached(
            &used.hyphenate_character,
            &used.font,
            fonts,
            &used.features,
            cache,
        ) {
        let mut gs = Vec::new();
        let mut adv = 0.0;
        let mut fi = 0;
        let mut scale = 1.0;
        for c in &hshaped.clusters {
            fi = c.face_index;
            scale = c.size_scale;
            adv += c.advance;
            gs.extend_from_slice(&c.glyphs);
        }
        (gs, adv, fi, scale)
    } else {
        (Vec::new(), 0.0, 0, 1.0)
    };
    let (primary_ascent, primary_descent, _) = font_line(fonts, &used.font, used.font_size);
    ShapedRun {
        clusters,
        primary_content: (primary_ascent, primary_descent),
        letter_spacing: used.letter_spacing,
        word_spacing: used.word_spacing,
        word_break: used.word_break,
        overflow_wrap: used.overflow_wrap,
        wraps: wraps(used.white_space),
        preserve_spaces: preserves_spaces(used.white_space),
        autospace_before,
        emphasis_ok,
        hyphen_break_before,
        hyphen_glyphs,
        hyphen_advance,
        hyphen_face_index,
        hyphen_size_scale,
        hyphen_limit_lines: used.hyphenate_limit_lines,
    }
}

fn mark_auto_hyphen_points(
    prepared: &str,
    clusters: &[Cluster],
    lim: crate::used::HyphenateLimitChars,
    hyphen_break_before: &mut [bool],
) {
    let ends_word = |c: char| !(c.is_alphabetic() || c == '\u{AD}');
    let mut start = 0;
    for part in prepared.split_inclusive(|c: char| !c.is_ascii_alphabetic()) {
        let letters = part.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
        // Spec: CSS Text 3 §5.4 — a word holding a soft hyphen breaks only
        // there, never at an automatic opportunity.
        let before = prepared[..start].rsplit(ends_word).next();
        let after = prepared[start..].split(ends_word).next();
        let conditional = [before, after]
            .into_iter()
            .flatten()
            .any(|piece| piece.contains('\u{AD}'));
        if !letters.is_empty() && !conditional {
            for rel in ae_text::auto_hyphenate_points(letters, lim.word, lim.before, lim.after) {
                let abs = start + rel;
                if let Some(ci) = clusters.iter().position(|c| c.start == abs) {
                    hyphen_break_before[ci] = true;
                }
            }
        }
        start += part.len();
    }
}

/// `vertical-align` of the inline box an element's own text belongs to.
///
/// Spec: CSS 2.2 §10.8. The property applies to inline-level boxes, so the
/// containing element must itself be inline-level; a value on a block box is
/// ignored, as in the spec's definition of the property.
fn inline_align(style: &ComputedStyle, used: &UsedStyle) -> Result<VerticalAlign, LayoutError> {
    if used.display != Display::Inline {
        return Ok(VerticalAlign::Baseline);
    }
    vertical_align(style, used)
}

fn vertical_align(style: &ComputedStyle, used: &UsedStyle) -> Result<VerticalAlign, LayoutError> {
    let Some(value) = style.get("vertical-align") else {
        return Ok(VerticalAlign::Baseline);
    };
    // Spec: CSS 2.2 §10.8.1. A percentage raises by that share of the
    // element's used `line-height`; `normal` has no used length, so the
    // conventional 1.2em fallback stands in for it.
    let line_height = used.line_height.unwrap_or(used.font_size * 1.2);
    match value {
        PropertyValue::Keyword(keyword) => Ok(match keyword.as_str() {
            "baseline" => VerticalAlign::Baseline,
            "sub" => VerticalAlign::Sub,
            "super" => VerticalAlign::Super,
            "text-top" => VerticalAlign::TextTop,
            "text-bottom" => VerticalAlign::TextBottom,
            "middle" => VerticalAlign::Middle,
            "top" => VerticalAlign::Top,
            "bottom" => VerticalAlign::Bottom,
            other => return Err(LayoutError::unsupported("vertical-align", other)),
        }),
        PropertyValue::Percentage(percent) => {
            Ok(VerticalAlign::Raise(line_height * percent / 100.0))
        }
        PropertyValue::LengthPercentage(length) => Ok(VerticalAlign::Raise(
            resolve_length_for(
                style,
                length,
                used.font_size,
                used.root_font_size,
                Some(line_height),
            )
            .unwrap_or(0.0),
        )),
        // `vertical-align` is not in the length-property table, so a raw length
        // arrives as tokens.
        PropertyValue::Tokens(tokens) => match LengthPercentage::parse(tokens) {
            Ok(length) => Ok(VerticalAlign::Raise(
                resolve_length_for(
                    style,
                    &length,
                    used.font_size,
                    used.root_font_size,
                    Some(line_height),
                )
                .unwrap_or(0.0),
            )),
            Err(_) => Err(LayoutError::unsupported(
                "vertical-align",
                &value.serialize(),
            )),
        },
        other => Err(LayoutError::unsupported(
            "vertical-align",
            &other.serialize(),
        )),
    }
}

/// Logical inline-start edge width for a fragment beginning at this item.
fn edge_start_width(edges: &[RelEdge]) -> f64 {
    edges
        .iter()
        .filter(|edge| edge.span.starts())
        .map(|edge| if edge.rtl { edge.right } else { edge.left })
        .sum()
}

/// Logical inline-end edge width for a fragment ending at this item.
fn edge_end_width(edges: &[RelEdge]) -> f64 {
    edges
        .iter()
        .filter(|edge| edge.span.ends())
        .map(|edge| if edge.rtl { edge.left } else { edge.right })
        .sum()
}

/// Whether `style` is `box-decoration-break: clone`.
pub(crate) fn clones_decorations(style: &ComputedStyle) -> bool {
    matches!(
        style.get("box-decoration-break"),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case("clone")
    )
}

/// Inline-start room a line needs for cloned boxes it continues: those that did
/// not start at `cursor`, whose start edge the run's `lead` does not hold.
///
/// Spec: CSS Fragmentation 3 §5.4 — with `box-decoration-break: clone` each box
/// fragment is wrapped with its own margin, border, and padding.
fn continued_start_width(run: &Run, cursor_cluster: usize) -> f64 {
    run.edges
        .iter()
        .filter(|edge| edge.cloned && !(cursor_cluster == 0 && edge.span.starts()))
        .map(|edge| if edge.rtl { edge.right } else { edge.left })
        .sum()
}

/// Inline-end widths of the cloned boxes around `run`. With `finished` set,
/// only of those that continue past it, because `tail` already holds the rest.
fn cloned_end_width(run: &Run, finished: bool) -> f64 {
    run.edges
        .iter()
        .filter(|edge| edge.cloned && !(finished && edge.span.ends()))
        .map(|edge| if edge.rtl { edge.left } else { edge.right })
        .sum()
}

/// Inline-end room taken by the cloned boxes still open where a line ends.
fn open_clone_width(runs: &[Run], end: Cursor, first_line: bool) -> f64 {
    if end.cluster > 0 {
        return runs.get(end.item).map_or(0.0, |run| {
            let total = shaped_for(run, first_line).map_or(0, |shaped| shaped.clusters.len());
            cloned_end_width(run, end.cluster >= total)
        });
    }
    runs.iter()
        .take(end.item)
        .rev()
        .find(|run| !run.is_float && !run.is_break && run.static_mark.is_none())
        .map_or(0.0, |run| cloned_end_width(run, true))
}

fn edge_font(edges: &[RelEdge]) -> (f64, f64) {
    let ascent = edges.iter().map(|edge| edge.ascent).fold(0.0, f64::max);
    let descent = edges.iter().map(|edge| edge.descent).fold(0.0, f64::max);
    (ascent, descent)
}

fn place_item_float(
    items: &[InlineItem<'_>],
    index: usize,
    ctx: &LineContext<'_>,
    exclusions: &mut ExclusionSpace,
    local_y: f64,
) -> Result<Fragment, LayoutError> {
    let Some(item) = items.get(index) else {
        return Err(LayoutError::unsupported("float", "missing"));
    };
    let InlineBody::Float(element) = &item.body else {
        return Err(LayoutError::unsupported("float", "missing"));
    };
    let groups = item.effect_groups.clone();
    let content_left = ctx.constraint.bfc_inline_offset + ctx.content_x;
    let place = crate::block::FloatPlace {
        fonts: ctx.fonts,
        inherited: ctx.inherited,
        cb_width: ctx.content_width,
        percentage_block: ctx.constraint.percentage_block_basis,
        content_left,
        content_right: content_left + ctx.content_width,
        y0: ctx.constraint.bfc_block_offset + local_y,
        cache: ctx.cache.clone(),
        shape_axes: ctx.shape_axes,
    };
    let fragment = crate::block::place_floated(element, &place, exclusions)?;
    Ok(wrap_effect_groups(fragment, &groups))
}

/// Nests `fragment` inside one effect fragment per grouping ancestor, outer first.
fn wrap_effect_groups(mut fragment: Fragment, groups: &[NodeSlot]) -> Fragment {
    let content_box = fragment.inline_content_box;
    for slot in groups.iter().rev() {
        let mut wrapper = Fragment::new(FragmentKind::Effect, fragment.rect, Some(*slot));
        wrapper.inline_content_box = content_box;
        wrapper.children.push(fragment);
        fragment = wrapper;
    }
    fragment
}

fn resume_cursor(runs: &[Run], resume: Option<&BreakToken>) -> Cursor {
    let Some(BreakToken::Line {
        item_index,
        char_offset,
    }) = resume
    else {
        return Cursor {
            item: 0,
            cluster: 0,
        };
    };
    let cluster = runs
        .get(*item_index)
        .and_then(|run| run.shaped.as_ref())
        .map_or(0, |shaped| {
            shaped
                .clusters
                .iter()
                .position(|cluster| cluster.start >= *char_offset)
                .unwrap_or(shaped.clusters.len())
        });
    Cursor {
        item: *item_index,
        cluster,
    }
}

fn token_at(runs: &[Run], cursor: Cursor) -> BreakToken {
    let char_offset = runs
        .get(cursor.item)
        .and_then(|run| run.shaped.as_ref())
        .and_then(|shaped| shaped.clusters.get(cursor.cluster))
        .map_or(0, |cluster| cluster.start);
    BreakToken::Line {
        item_index: cursor.item,
        char_offset,
    }
}

/// The line box's strut: the block container's font and `line-height`.
#[derive(Clone, Copy)]
struct Strut {
    ascent: f64,
    descent: f64,
    height: f64,
    font_size: f64,
    fixed_line_height: bool,
    central_baseline: bool,
}

fn strut(ctx: &LineContext<'_>) -> Strut {
    let (content_ascent, content_descent, gap) =
        font_line(ctx.fonts, &ctx.block.font, ctx.block.font_size);
    let (ascent, descent) = line_strut(content_ascent, content_descent, gap, ctx.block.line_height);
    let height = match ctx.block.line_height {
        Some(height) => height.max(0.0),
        None => (ascent + descent).max(0.0),
    };
    Strut {
        ascent,
        descent,
        height,
        font_size: ctx.block.font_size,
        fixed_line_height: ctx.block.line_height.is_some(),
        central_baseline: ctx.block.central_baseline,
    }
}

/// Font content ascent, descent, and line gap at `size`, in pixels.
fn font_line(fonts: &FontSet, font: &FontQuery, size: f64) -> (f64, f64, f64) {
    fonts.first_available_line(font, size).unwrap_or_else(|| {
        let ascent = size * 0.8;
        (ascent, size - ascent, 0.0)
    })
}

/// Ascent and descent of an inline strut.
///
/// Spec: CSS 2.2 §10.8.1. A definite `line-height` centers the font's content
/// area in that height. `normal` uses the font's content area plus its line gap.
fn line_strut(ascent: f64, descent: f64, gap: f64, line_height: Option<f64>) -> (f64, f64) {
    match line_height {
        Some(height) => split_leading(ascent, descent, height),
        None => (ascent + gap / 2.0, descent + gap / 2.0),
    }
}

/// Splits CSS 2.2 §10.8.1 half-leading around a font's content area, keeping
/// the upper half on the pixel grid.
///
/// The spec distributes leading equally above and below, but an odd difference
/// between `line-height` and the font content height leaves a half-pixel
/// baseline. Snapping the upper half down keeps glyph ink aligned to the same
/// pixel rows as box references without changing the total line height.
fn split_leading(ascent: f64, descent: f64, height: f64) -> (f64, f64) {
    let mut extra = height - (ascent + descent);
    // Unit conversions and rounded metrics can differ from the exact sum by a
    // few ulps. Treat that as no leading: flooring a tiny negative half would
    // otherwise move the baseline a whole pixel.
    let tolerance = 64.0 * f64::EPSILON * (height.abs() + ascent.abs() + descent.abs()).max(1.0);
    if extra.abs() <= tolerance {
        extra = 0.0;
    }
    let upper = (extra / 2.0).floor();
    (ascent + upper, descent + (extra - upper))
}

/// Shapes a `br` as a zero-width run that ends its line.
fn push_break_run(
    runs: &mut Vec<Run>,
    index: usize,
    element: &ElementNode<'_>,
    inherited: &Inherited,
    ctx: &LineContext<'_>,
) -> Result<(), LayoutError> {
    let used = resolve(element.style, inherited)?;
    let (content_ascent, content_descent, gap) = font_line(ctx.fonts, &used.font, used.font_size);
    let (ascent, descent) = line_strut(content_ascent, content_descent, gap, used.line_height);
    let mut run = Run::new(false, false, Some(index));
    run.is_break = true;
    run.box_ascent = ascent;
    run.box_descent = descent;
    runs.push(run);
    Ok(())
}

/// Finds the next block position at which a line with `ink` inline content
/// fits in the band left by floats (CSS 2.2 §9.5). The band can widen below a
/// shaped float's top edge, so crossing positions are found by scanning and
/// then refined by bisection.
fn find_line_shift(
    ctx: &LineContext<'_>,
    exclusions: &ExclusionSpace,
    local_y: f64,
    probe: f64,
    indent: f64,
    ink: f64,
) -> Option<f64> {
    let fits = |y: f64| -> bool {
        let band = line_band(ctx, exclusions, y, probe);
        let available = (band.width - indent).max(0.0);
        available >= ink - EPS
    };
    if fits(local_y) {
        return None;
    }
    let max_bottom = exclusions.lowest_bottom() - ctx.constraint.bfc_block_offset;
    if max_bottom <= local_y + EPS {
        return None;
    }
    let step = 1.0_f64;
    let mut prev = local_y;
    let mut y = local_y + step;
    let mut found = None;
    while y <= max_bottom + step {
        if fits(y.min(max_bottom)) {
            found = Some(y.min(max_bottom));
            break;
        }
        prev = y;
        y += step;
    }
    let mut high = found?;
    let mut low = prev;
    for _ in 0..60 {
        let mid = f64::midpoint(low, high);
        if fits(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    (high > local_y + 1e-4).then_some(high)
}

fn line_band(
    ctx: &LineContext<'_>,
    exclusions: &ExclusionSpace,
    local_y: f64,
    height: f64,
) -> Band {
    let left = ctx.constraint.bfc_inline_offset + ctx.content_x;
    let right = left + ctx.content_width;
    let bfc_y = ctx.constraint.bfc_block_offset + local_y;
    let (start, end) = exclusions.band(bfc_y, height, left, right);
    Band {
        x: start - ctx.constraint.bfc_inline_offset,
        width: (end - start).max(0.0),
    }
}

struct LineInk {
    end: Cursor,
    /// Exclusive end of the units this line paints. A trimmed collapsible space
    /// sits between `content_end` and `end`: it belongs to neither line.
    content_end: Cursor,
    ink: f64,
    ascent: f64,
    descent: f64,
    /// Minimum line-box height required by `vertical-align: top`/`bottom` boxes (CSS 2.2 §10.8.1).
    detached_height: f64,
    last_break: Option<LineBreak>,
    /// Collapsible spaces at the end of this line, not yet followed by content.
    pending_trim: Option<LineBreak>,
    progressed: bool,
}

/// A wrap opportunity.
///
/// `content_end` is the exclusive end of this line and `resume` is where the
/// next line starts. They differ when a collapsible space is trimmed: the
/// space is in neither line (CSS Text 3 §4.1.2).
#[derive(Clone, Copy)]
struct LineBreak {
    resume: Cursor,
    content_end: Cursor,
    ink: f64,
    is_hyphen: bool,
    hyphen_run: usize,
}

#[cfg(test)]
#[allow(dead_code)]
fn fit_line(runs: &[Run], start: Cursor, available: f64, strut: &Strut, first_line: bool) -> Fit {
    fit_line_with_hyphens(runs, start, available, strut, first_line, 0)
}

#[allow(clippy::too_many_lines)]
fn fit_line_with_hyphens(
    runs: &[Run],
    start: Cursor,
    available: f64,
    strut: &Strut,
    first_line: bool,
    consecutive_hyphens: usize,
) -> Fit {
    let mut line = LineInk {
        end: start,
        content_end: start,
        ink: 0.0,
        // Nothing yet: with negative half-leading a box can end above the
        // baseline, so zero is not "no box".
        ascent: f64::NEG_INFINITY,
        descent: f64::NEG_INFINITY,
        detached_height: 0.0,
        last_break: None,
        pending_trim: None,
        progressed: false,
    };
    while line.end.item < runs.len() {
        if runs[line.end.item].is_float {
            line.end.item += 1;
            line.end.cluster = 0;
            if line.progressed {
                line.content_end = line.end;
            }
            continue;
        }
        if runs[line.end.item].static_mark.is_some() {
            line.end.item += 1;
            line.end.cluster = 0;
            if line.progressed {
                line.content_end = line.end;
            }
            // A static mark paints nothing and commits no collapsible space
            // (CSS Text 3 §4.1.2): keep a pending trim alive past the mark so
            // the space still trims at the line end. `build_line` records
            // marks trimmed off the line end at the trimmed pen.
            if let Some(trim) = line.pending_trim.as_mut() {
                trim.resume = line.end;
            }
            continue;
        }
        if runs[line.end.item].is_break {
            let ascent = runs[line.end.item].box_ascent;
            let descent = runs[line.end.item].box_descent;
            line.ascent = line.ascent.max(ascent);
            line.descent = line.descent.max(descent);
            line.progressed = true;
            line.end.item += 1;
            line.end.cluster = 0;
            // A collapsible space before the break is trailing on this line.
            if let Some(trim) = line.pending_trim.as_mut() {
                trim.resume = line.end;
            }
            line.content_end = line.end;
            break;
        }
        if runs[line.end.item].is_marker {
            let run = &runs[line.end.item];
            let mut extra = run.lead + run.tail;
            if !line.progressed {
                extra += continued_start_width(run, 0);
            }
            if line.progressed && line.ink + extra + cloned_end_width(run, false) > available + EPS
            {
                break;
            }
            line.ink += extra;
            line.progressed = true;
            // A marker box is painted content: it commits a preceding
            // collapsible space (CSS Text 3 §4.1.2), as an absorbed atomic
            // box does. A static mark paints nothing and commits nothing.
            line.pending_trim = None;
            line.ascent = line.ascent.max(runs[line.end.item].box_ascent);
            line.descent = line.descent.max(runs[line.end.item].box_descent);
            line.end.item += 1;
            line.end.cluster = 0;
            line.content_end = line.end;
            continue;
        }
        if let Some(atomic) = runs[line.end.item].atomic.as_ref() {
            let run = &runs[line.end.item];
            let mut lead = run.lead;
            let tail = run.tail;
            if !line.progressed {
                lead += continued_start_width(run, 0);
            }
            let room = available - cloned_end_width(run, false);
            let Some(next_ink) =
                absorb_atomic(atomic, run, line.ink + lead, room, strut, &mut line)
            else {
                break;
            };
            line.ink = next_ink + tail;
            line.progressed = true;
            // Spec: CSS Text 3 §4.1.2 and CSS Display 3 §2. The atomic box is
            // content, so a collapsible space before it is no longer trailing:
            // commit it by clearing the pending trim. Otherwise a later
            // trailing space merges into the stale trim and the trim cuts
            // this box (painted up to `content_end`) out of the line.
            line.pending_trim = None;
            line.end.item += 1;
            line.end.cluster = 0;
            line.content_end = line.end;
            continue;
        }
        if !consume_text(
            runs,
            &mut line,
            available,
            strut,
            first_line,
            consecutive_hyphens,
        ) {
            break;
        }
    }
    if !line.progressed && cluster_of_styled(runs, &start, first_line).is_none() {
        return Fit {
            end: start,
            content_end: start,
            ink: 0.0,
            ascent: 0.0,
            height: 0.0,
            stuck: true,
            is_hyphen: false,
            hyphen_run: 0,
        };
    }
    trim_trailing_collapsible_spaces(&mut line);
    line.ink += open_clone_width(runs, line.content_end, first_line);
    let broke_hyphen = line
        .last_break
        .filter(|b| b.is_hyphen && b.content_end == line.content_end);
    // Spec: CSS 2.2 §10.8 — the line box runs from the highest inline box top
    // to the lowest bottom, and the strut is one of those boxes.
    let ascent = line.ascent.max(strut.ascent);
    let descent = line.descent.max(strut.descent);
    // On a central baseline every box is centred on it (CSS Writing Modes 3
    // §4.1), so the line is as deep as the deepest box, however its ascent and
    // descent divide the box when drawn sideways.
    let height = if strut.central_baseline {
        (line.ascent + line.descent).max(strut.height)
    } else {
        ascent + descent
    };
    Fit {
        end: line.end,
        content_end: line.content_end,
        ink: line.ink,
        ascent,
        height: height.max(line.detached_height),
        stuck: false,
        is_hyphen: broke_hyphen.is_some(),
        hyphen_run: broke_hyphen.map_or(0, |b| b.hyphen_run),
    }
}

/// Whether the line holds paintable content in a run after `item`.
fn has_content_after(runs: &[Run], item: usize, end: Cursor, first_line: bool) -> bool {
    let end = end
        .item
        .saturating_add(usize::from(end.cluster > 0))
        .min(runs.len());
    runs.iter()
        .take(end)
        .skip(item.saturating_add(1))
        .any(|run| {
            if run.is_float || run.is_break || run.static_mark.is_some() {
                return false;
            }
            if run.atomic.is_some() || run.is_marker {
                return true;
            }
            shaped_for(run, first_line).is_some_and(|shaped| {
                shaped
                    .clusters
                    .iter()
                    .any(|cluster| !cluster.is_space && !cluster.is_newline)
            })
        })
}

#[allow(clippy::too_many_lines)]
fn consume_text(
    runs: &[Run],
    line: &mut LineInk,
    available: f64,
    strut: &Strut,
    first_line: bool,
    consecutive_hyphens: usize,
) -> bool {
    let Some(cluster) = cluster_of_styled(runs, &line.end, first_line) else {
        return false;
    };
    let Some(shaped) = shaped_for(&runs[line.end.item], first_line) else {
        return false;
    };
    let at_start = !line.progressed;
    // Spec: CSS Text 3 §4.1.2 — a preserved segment break terminates the
    // current line and is consumed so the next line starts immediately after it.
    if !at_start && cluster.is_newline {
        line.end.cluster += 1;
        if let Some(trim) = line.pending_trim.as_mut() {
            trim.resume = line.end;
        }
        return false;
    }
    if !at_start && cluster.mandatory_break && cluster.advance <= EPS {
        return false;
    }
    record_soft_break(line, cluster, shaped, consecutive_hyphens);
    let mut lead = if line.end.cluster == 0 {
        runs[line.end.item].lead
    } else {
        0.0
    };
    if at_start {
        lead += continued_start_width(&runs[line.end.item], line.end.cluster);
    }
    let reserved = cloned_end_width(&runs[line.end.item], false);
    let autospace = shaped
        .autospace_before
        .get(line.end.cluster)
        .copied()
        .unwrap_or(0.0);
    let spacing = extra_spacing(cluster, shaped, line.ink + lead) + autospace;
    // A space that stays on the line keeps its glyph advance (CSS Text 3 §4.1
    // and §7.1). Only a newline contributes no width.
    let next = if cluster.is_newline {
        line.ink + lead
    } else {
        line.ink + lead + cluster.advance + spacing
    };
    if !cluster.is_newline && next + reserved > available + EPS && !at_start {
        if let Some(point) = line.last_break {
            line.end = point.resume;
            line.content_end = point.content_end;
            line.ink = point.ink;
            return false;
        }
        if emergency(shaped) {
            return false;
        }
    }
    let at = line.end;
    let ink_before = line.ink;
    if !cluster.is_newline {
        line.progressed = true;
        line.ink = next;
        let run = &runs[line.end.item];
        let boxless = run.text_box == ae_style::computed::TextBoxOrigin::BoxlessContents;
        // Spec: CSS 2.2 §10.8.1. `top` and `bottom` align to the finished
        // line box, so those boxes do not contribute to it.
        if !(boxless && strut.fixed_line_height) {
            let lh = if boxless {
                None
            } else {
                run_line_height(run, first_line)
            };
            let (ascent, descent) = cluster_extent(cluster, shaped.primary_content, lh);
            let align = run_align(run, first_line);
            if align.detached() {
                line.detached_height = line.detached_height.max(ascent + descent);
            } else {
                let shift = align.shift(
                    ascent,
                    descent,
                    &align_basis_for_font(run_font_size(run, first_line), strut),
                );
                line.ascent = line.ascent.max(ascent + shift);
                line.descent = line.descent.max(descent - shift);
            }
        }
    }
    line.end.cluster += 1;
    if cluster.is_newline {
        line.content_end = line.end;
        return false;
    }
    let mut tail = 0.0;
    let continued = if cluster_of_styled(runs, &line.end, first_line).is_some() {
        true
    } else {
        tail = runs[line.end.item].tail;
        line.ink += tail;
        let next_item = line.end.item + 1;
        if runs.get(next_item).is_some() {
            line.end = Cursor {
                item: next_item,
                cluster: 0,
            };
            true
        } else {
            false
        }
    };
    note_collapsible_space(line, cluster, shaped.preserve_spaces, at, ink_before, tail);
    // A preserved space stays on this line. The break is after it, so the
    // next word wraps and the space's advance remains (CSS Text 3 §4.1.3).
    if cluster.is_space && shaped.preserve_spaces && shaped.wraps {
        line.last_break = Some(LineBreak {
            resume: line.end,
            content_end: line.end,
            ink: line.ink,
            is_hyphen: false,
            hyphen_run: 0,
        });
    }
    line.content_end = line.end;
    continued
}

/// Records a wrap opportunity before `cluster` is placed.
///
/// A collapsible space is removed at that break: this line stops before it
/// and the next line starts after it (CSS Text 3 §4.1.2). A preserved space
/// is not an opportunity here; the break is recorded after it stays.
fn record_soft_break(
    line: &mut LineInk,
    cluster: &Cluster,
    shaped: &ShapedRun,
    consecutive_hyphens: usize,
) {
    if !line.progressed {
        return;
    }
    let hyphen_allowed = shaped.wraps
        && shaped
            .hyphen_break_before
            .get(line.end.cluster)
            .copied()
            .unwrap_or(false)
        && shaped
            .hyphen_limit_lines
            .is_none_or(|max| consecutive_hyphens < max);
    if !can_break(cluster, shaped) && !hyphen_allowed {
        return;
    }
    if cluster.is_space && shaped.preserve_spaces {
        return;
    }
    let content_end = line.end;
    let resume = if cluster.is_space {
        Cursor {
            item: line.end.item,
            cluster: line.end.cluster + 1,
        }
    } else {
        line.end
    };
    let is_hyphen = !can_break(cluster, shaped) && hyphen_allowed;
    let extra_ink = if is_hyphen {
        shaped.hyphen_advance
    } else {
        0.0
    };
    line.last_break = Some(LineBreak {
        resume,
        content_end,
        ink: line.ink + extra_ink,
        is_hyphen,
        hyphen_run: line.end.item,
    });
}

/// Remembers a collapsible space that is still the end of the line.
///
/// A later non-space on the same line commits it. Otherwise the line ends
/// between words and the space is removed (CSS Text 3 §4.1.2).
fn note_collapsible_space(
    line: &mut LineInk,
    cluster: &Cluster,
    preserve: bool,
    at: Cursor,
    ink_before: f64,
    tail: f64,
) {
    if !cluster.is_space || preserve {
        line.pending_trim = None;
        return;
    }
    if let Some(trim) = line.pending_trim.as_mut() {
        trim.resume = line.end;
        trim.ink += tail;
        return;
    }
    let resume = line.end;
    line.pending_trim = Some(LineBreak {
        resume,
        content_end: at,
        ink: ink_before + tail,
        is_hyphen: false,
        hyphen_run: 0,
    });
}

fn trim_trailing_collapsible_spaces(line: &mut LineInk) {
    let Some(trim) = line.pending_trim else {
        return;
    };
    if line.end == trim.resume {
        line.content_end = trim.content_end;
        line.ink = trim.ink;
    }
}

/// Line box ascent and descent a text cluster contributes.
///
/// Spec: CSS 2.2 §10.8.1 and CSS Inline 3 §5. When the inline box has a used
/// `line-height`, the content area of its first available font is centered in
/// it, so a glyph drawn from another face does not grow the line;
/// `line-height: normal` contributes each glyph's own content area plus its
/// line gap.
fn cluster_extent(
    cluster: &Cluster,
    primary_content: (f64, f64),
    line_height: Option<f64>,
) -> (f64, f64) {
    match line_height {
        None => (
            cluster.ascent + cluster.line_gap / 2.0,
            cluster.descent + cluster.line_gap / 2.0,
        ),
        Some(height) => split_leading(primary_content.0, primary_content.1, height),
    }
}

fn align_basis_for_font(font_size: f64, strut: &Strut) -> AlignBasis {
    AlignBasis {
        font_size,
        parent_ascent: strut.ascent,
        parent_descent: strut.descent,
        parent_font_size: strut.font_size,
        line_ascent: 0.0,
        line_height: 0.0,
    }
}

fn align_basis(run: &Run, strut: &Strut) -> AlignBasis {
    align_basis_for_font(run.font_size, strut)
}

/// Alignment basis for painting, where the finished line box is known.
fn painted_basis_for_font(
    font_size: f64,
    strut: &Strut,
    line_ascent: f64,
    line_height: f64,
) -> AlignBasis {
    AlignBasis {
        line_ascent,
        line_height,
        ..align_basis_for_font(font_size, strut)
    }
}

fn absorb_atomic(
    atomic: &AtomicBox,
    run: &Run,
    ink: f64,
    available: f64,
    strut: &Strut,
    line: &mut LineInk,
) -> Option<f64> {
    // Spec: CSS Text 3 §5.1 — `nowrap` and `pre` allow no break around an
    // atomic inline either.
    if atomic.wraps && line.progressed && ink + atomic.margin_width > available + EPS {
        return None;
    }
    if run.align.detached() {
        line.detached_height = line.detached_height.max(atomic.above + atomic.below);
    } else {
        let shift = run
            .align
            .shift(atomic.above, atomic.below, &align_basis(run, strut));
        line.ascent = line.ascent.max(atomic.above + shift);
        line.descent = line.descent.max(atomic.below - shift);
    }
    Some(ink + atomic.margin_width)
}

fn shaped_for(run: &Run, first_line: bool) -> Option<&ShapedRun> {
    if first_line && let Some(alternate) = &run.first_line {
        return Some(&alternate.shaped);
    }
    run.shaped.as_ref()
}

fn cluster_of_styled<'a>(
    runs: &'a [Run],
    cursor: &Cursor,
    first_line: bool,
) -> Option<&'a Cluster> {
    runs.get(cursor.item)
        .and_then(|run| shaped_for(run, first_line))
        .and_then(|shaped| shaped.clusters.get(cursor.cluster))
}

fn run_line_height(run: &Run, first_line: bool) -> Option<f64> {
    if first_line && let Some(alternate) = &run.first_line {
        return alternate.line_height;
    }
    run.line_height
}

fn run_font_size(run: &Run, first_line: bool) -> f64 {
    if first_line && let Some(alternate) = &run.first_line {
        return alternate.font_size;
    }
    run.font_size
}

fn run_align(run: &Run, first_line: bool) -> VerticalAlign {
    if first_line && let Some(alternate) = &run.first_line {
        return alternate.align;
    }
    run.align
}

/// Converts a cursor in the parallel first-line shaping back to the normal
/// shaping for subsequent lines. Byte boundaries are stable even when a font
/// change forms different ligatures; if a boundary falls inside one normal
/// cluster, that indivisible cluster moves to the next line.
fn normal_cursor_after_first_line(runs: &[Run], cursor: Cursor) -> Cursor {
    if cursor.cluster == 0 {
        return cursor;
    }
    let Some(run) = runs.get(cursor.item) else {
        return cursor;
    };
    let Some(alternate) = run.first_line.as_ref() else {
        return cursor;
    };
    let Some(normal) = run.shaped.as_ref() else {
        return cursor;
    };
    let byte = if cursor.cluster >= alternate.shaped.clusters.len() {
        alternate
            .shaped
            .clusters
            .last()
            .map_or(0, |cluster| cluster.end)
    } else {
        alternate.shaped.clusters[cursor.cluster].start
    };
    let cluster = if byte == 0 {
        0
    } else {
        normal
            .clusters
            .iter()
            .position(|cluster| cluster.start >= byte)
            .unwrap_or(normal.clusters.len())
    };
    Cursor {
        item: cursor.item,
        cluster,
    }
}

fn can_break(cluster: &Cluster, run: &ShapedRun) -> bool {
    if cluster.is_newline || cluster.mandatory_break {
        return true;
    }
    if !run.wraps {
        return false;
    }
    // Spec: CSS Text 3 §5.2 & §5.5 — `overflow-wrap: anywhere` and
    // `word-break: break-word` differ from `overflow-wrap: break-word` only in
    // min-content sizing; during line breaking they prefer normal soft-wrap
    // opportunities and only break mid-word via `emergency()` when an
    // unbreakable run overflows the entire line.
    match run.word_break {
        WordBreak::BreakAll => true,
        WordBreak::KeepAll => cluster.is_space,
        WordBreak::Normal => cluster.break_before || cluster.is_space,
    }
}

fn emergency(run: &ShapedRun) -> bool {
    run.wraps
        && (run.word_break == WordBreak::BreakAll
            || run.overflow_wrap == OverflowWrap::Anywhere
            || run.overflow_wrap == OverflowWrap::BreakWord)
}

fn extra_spacing(cluster: &Cluster, run: &ShapedRun, ink: f64) -> f64 {
    let mut spacing = if ink > EPS { run.letter_spacing } else { 0.0 };
    if cluster.is_space {
        spacing += run.word_spacing;
    }
    spacing
}

struct LineFrame<'a> {
    band: &'a Band,
    indent: f64,
    y: f64,
    height: f64,
    ascent: f64,
    ctx: &'a LineContext<'a>,
    first_line: bool,
    /// Expand this line's spaces (or clusters) to the line box.
    justify: bool,
}

/// One painted unit of a line, in logical order.
///
/// A shaped cluster or an inline-level box (atomic inline, ruby, or a marker
/// that only generates a zero-width box).
#[derive(Clone, Copy)]
struct Unit {
    run: usize,
    cluster: Option<usize>,
}

/// Inline-box padding spans painted on one line: flat box paths to their rects.
type LineSpans = Vec<(Vec<usize>, PhysicalRect)>;
/// Static-position marks `(path, x, y)` for absolutely positioned descendants of one line.
type StaticMarks = Vec<(Vec<usize>, f64, f64)>;

/// Flow records adopted from static atomic inline boxes painted on one line.
#[derive(Default)]
struct AdoptedLineRecords {
    inline_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    row_bounds: Vec<(Vec<usize>, PhysicalRect)>,
    static_anchors: Vec<(Vec<usize>, crate::block::StaticAnchor)>,
    dropped_out_of_flow: usize,
}

fn build_line(
    runs: &[Run],
    start: Cursor,
    fitted: &Fit,
    frame: &LineFrame<'_>,
) -> (Fragment, LineSpans, StaticMarks, AdoptedLineRecords) {
    let units = line_units(runs, start, fitted.content_end, frame.first_line);
    let levels = unit_levels(runs, &units, frame.ctx.block.direction, frame.first_line);
    // A trailing collapsible space is trimmed off the painted line but still
    // separates words: its presence means the line is word-separated even
    // though the painted portion has no space left to expand.
    let full = line_units(runs, start, fitted.end, frame.first_line);
    let word_separated = full.iter().any(|unit| {
        unit.cluster.is_some_and(|index| {
            shaped_for(&runs[unit.run], frame.first_line)
                .and_then(|shaped| shaped.clusters.get(index))
                .is_some_and(|cluster| cluster.is_space)
        })
    });
    let mut painter = Painter::new(
        runs,
        units,
        visual_order(&levels),
        frame,
        fitted.ink,
        word_separated,
        fitted.is_hyphen,
        fitted.hyphen_run,
    );
    painter.paint();
    // Static marks past `content_end` were trimmed off the line end with a
    // trailing collapsible space; they still anchor at the trimmed pen.
    for run in runs
        .iter()
        .take(fitted.end.item)
        .skip(fitted.content_end.item)
    {
        if let Some(path) = run.static_mark.as_ref() {
            painter
                .static_marks
                .push((path.clone(), painter.pen, frame.y));
        }
    }
    let mut line = Fragment::new(
        FragmentKind::Line,
        PhysicalRect::new(frame.band.x, frame.y, frame.band.width, frame.height),
        None,
    );
    line.line_ascent = frame.ascent;
    line.children = painter.children;
    let spans = painter
        .open
        .into_iter()
        .filter(|(_, span)| span.edge.relative)
        .map(|(path, span)| (path, inline_padding_box(&span, painter.baseline)))
        .collect();
    (line, spans, painter.static_marks, painter.adopted)
}

/// Paints one line's units in visual order.
///
/// Spec: CSS 2.2 §9.10 and CSS Writing Modes 4 §5. Logical order decides
/// where a line breaks; the painted order is the UAX #9 L2 reordering.
struct Painter<'a, 'b> {
    runs: &'a [Run],
    units: Vec<Unit>,
    order: Vec<usize>,
    /// First and last visual slot of each run, so edge padding lands once.
    first: Vec<usize>,
    last: Vec<usize>,
    /// Whether the line carries a run's first and last unit.
    extents: Vec<(bool, bool)>,
    frame: &'a LineFrame<'b>,
    strut: Strut,
    pen: f64,
    baseline: f64,
    /// Extra space after each word separator on a justified line.
    space_extra: f64,
    /// Extra space between clusters when a justified line has no spaces.
    cluster_extra: f64,
    /// No cluster has been painted yet on this line.
    first_cluster: bool,
    children: Vec<Fragment>,
    static_marks: Vec<(Vec<usize>, f64, f64)>,
    adopted: AdoptedLineRecords,
    open: std::collections::BTreeMap<Vec<usize>, OpenInline>,
    /// Inline paths whose logical start or end falls on this line.
    edge_starts: std::collections::BTreeMap<Vec<usize>, bool>,
    edge_ends: std::collections::BTreeMap<Vec<usize>, bool>,
    /// Number of closing fragments left for each path on this line.
    edge_remaining: std::collections::BTreeMap<Vec<usize>, usize>,
    is_hyphen: bool,
    hyphen_run: usize,
    hyphen_emitted: bool,
}

impl<'a, 'b> Painter<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        runs: &'a [Run],
        units: Vec<Unit>,
        order: Vec<usize>,
        frame: &'a LineFrame<'b>,
        ink: f64,
        word_separated: bool,
        is_hyphen: bool,
        hyphen_run: usize,
    ) -> Self {
        let mut first = vec![usize::MAX; runs.len()];
        let mut last = vec![usize::MAX; runs.len()];
        for (slot, index) in order.iter().enumerate() {
            let run = units[*index].run;
            if first[run] == usize::MAX {
                first[run] = slot;
            }
            last[run] = slot;
        }
        let extents = run_extents(runs, &units, frame.first_line);
        let mut edge_starts = std::collections::BTreeMap::new();
        let mut edge_ends = std::collections::BTreeMap::new();
        let mut edge_remaining = std::collections::BTreeMap::new();
        let mut visible = vec![false; runs.len()];
        for unit in &units {
            visible[unit.run] = true;
        }
        for (index, run) in runs.iter().enumerate() {
            if !visible[index] {
                continue;
            }
            let (starts_here, ends_here) = extents[index];
            for edge in &run.edges {
                // Every line fragment of a cloned box has both of its edges.
                if edge.cloned || starts_here && edge.span.starts() {
                    edge_starts.insert(edge.path.clone(), true);
                }
                if edge.cloned || ends_here && edge.span.ends() {
                    edge_ends.insert(edge.path.clone(), true);
                }
                if ends_here {
                    *edge_remaining.entry(edge.path.clone()).or_insert(0) += 1;
                }
            }
        }
        let free = (frame.band.width - frame.indent - ink).max(0.0);
        let align = align_offset(frame.ctx.block.text_align, frame.ctx.block, free);
        // Spec: CSS Text 3 §7.3 — justification adds space at expansion
        // opportunities. Inter-word (spaces) is preferred; a line with no
        // spaces uses inter-character spacing, which is what `auto` means for
        // scripts written without word separators.
        let (space_extra, cluster_extra) = if frame.justify {
            let (spaces, clusters) = expansion_opportunities(runs, &units, frame.first_line);
            if spaces > 0 {
                (free / count_as_f64(spaces), 0.0)
            } else if !word_separated && clusters > 1 {
                (0.0, free / count_as_f64(clusters - 1))
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        Self {
            runs,
            units,
            order,
            first,
            last,
            extents,
            frame,
            strut: strut(frame.ctx),
            pen: frame.band.x + frame.indent + align,
            baseline: frame.y + frame.ascent,
            space_extra,
            cluster_extra,
            first_cluster: true,
            children: Vec::new(),
            static_marks: Vec::new(),
            adopted: AdoptedLineRecords::default(),
            open: std::collections::BTreeMap::new(),
            edge_starts,
            edge_ends,
            edge_remaining,
            is_hyphen,
            hyphen_run,
            hyphen_emitted: false,
        }
    }

    fn paint(&mut self) {
        let mut slot = 0;
        while slot < self.order.len() {
            let unit = self.units[self.order[slot]];
            if slot == self.first[unit.run] {
                self.enter(unit.run);
            }
            if unit.cluster.is_some() {
                self.paint_text(unit.run, &mut slot);
            } else {
                self.place_box(unit.run);
                slot += 1;
            }
            if slot == self.last[unit.run] + 1 && self.extents[unit.run].1 {
                let edges = &self.runs[unit.run].edges;
                self.pen = close_edges(
                    self.pen,
                    edges,
                    &self.edge_starts,
                    &self.edge_ends,
                    &mut self.edge_remaining,
                    &mut self.open,
                );
            }
        }
    }

    /// Opens the run's relative-inline edges, adding padding lead once.
    fn enter(&mut self, run: usize) {
        let edges = &self.runs[run].edges;
        self.pen = open_edges(
            self.pen,
            edges,
            &self.edge_starts,
            &self.edge_ends,
            &mut self.open,
        );
    }

    fn place_box(&mut self, run: usize) {
        if let Some(path) = self.runs[run].static_mark.as_ref() {
            self.static_marks
                .push((path.clone(), self.pen, self.frame.y));
            return;
        }
        let Some(atomic) = self.runs[run].atomic.as_ref() else {
            // A marker only generates a zero-width inline box.
            return;
        };
        let basis = painted_basis_for_font(
            self.runs[run].font_size,
            &self.strut,
            self.frame.ascent,
            self.frame.height,
        );
        let shift = self.runs[run]
            .align
            .shift(atomic.above, atomic.below, &basis);
        let dx = self.pen + atomic.margin_left;
        let dy = self.baseline - shift - atomic.baseline;
        let mut placed = atomic.fragment.clone();
        shift_fragment(&mut placed, dx, dy);
        if !atomic.path.is_empty() {
            let prefix_path = |inner: &[usize]| {
                let mut full = Vec::with_capacity(atomic.path.len() + inner.len());
                full.extend_from_slice(&atomic.path);
                full.extend_from_slice(inner);
                full
            };
            for (path, rect) in &atomic.inline_bounds {
                let mut shifted = *rect;
                shifted.x += dx;
                shifted.y += dy;
                self.adopted
                    .inline_bounds
                    .push((prefix_path(path), shifted));
            }
            for (path, rect) in &atomic.row_bounds {
                let mut shifted = *rect;
                shifted.x += dx;
                shifted.y += dy;
                self.adopted.row_bounds.push((prefix_path(path), shifted));
            }
            for (path, anchor) in &atomic.static_anchors {
                let mut shifted = *anchor;
                shifted.x += dx;
                shifted.y = shifted.y.map(|y| y + dy);
                self.adopted
                    .static_anchors
                    .push((prefix_path(path), shifted));
            }
        }
        self.adopted.dropped_out_of_flow = self
            .adopted
            .dropped_out_of_flow
            .saturating_add(atomic.dropped_out_of_flow);
        self.children
            .push(wrap_effect_groups(placed, &self.runs[run].effect_groups));
        self.pen += atomic.margin_width;
    }

    /// Paints successive visual units of one text run as one fragment.
    #[allow(clippy::too_many_lines)]
    fn paint_text(&mut self, run: usize, slot: &mut usize) {
        let Some(shaped) = shaped_for(&self.runs[run], self.frame.first_line) else {
            *slot += 1;
            return;
        };
        let origin = self.pen;
        let mut glyphs = Vec::new();
        let mut emphasis_marks = Vec::new();
        let first_line = self.frame.first_line;
        let basis = painted_basis_for_font(
            run_font_size(&self.runs[run], first_line),
            &self.strut,
            self.frame.ascent,
            self.frame.height,
        );
        let line_height = run_line_height(&self.runs[run], first_line);
        let align = run_align(&self.runs[run], first_line);
        let mut content_top = f64::INFINITY;
        let mut content_bottom = f64::NEG_INFINITY;
        while *slot < self.order.len() {
            let next = self.units[self.order[*slot]];
            if next.run != run {
                break;
            }
            let Some(index) = next.cluster else {
                break;
            };
            let Some(cluster) = shaped.clusters.get(index) else {
                *slot += 1;
                continue;
            };
            let (ascent, descent) = cluster_extent(cluster, shaped.primary_content, line_height);
            let shift = align.shift(ascent, descent, &basis);
            let autospace = shaped.autospace_before.get(index).copied().unwrap_or(0.0);
            if !cluster.is_newline {
                if !self.first_cluster {
                    self.pen += self.cluster_extra;
                }
                self.pen += autospace;
                self.first_cluster = false;
                let cluster_baseline = self.baseline - shift;
                content_top = content_top.min(cluster_baseline - shaped.primary_content.0);
                content_bottom = content_bottom.max(cluster_baseline + shaped.primary_content.1);
            }
            let cluster_start_x = self.pen;
            paint_cluster(
                cluster,
                &mut self.pen,
                self.baseline - shift,
                shaped.letter_spacing,
                shaped.word_spacing,
                &mut glyphs,
            );
            if shaped.emphasis_ok.get(index).copied().unwrap_or(false) && cluster.advance > 0.0 {
                emphasis_marks.push(cluster_start_x + (self.pen - cluster_start_x) * 0.5);
            }
            if cluster.is_space {
                self.pen += self.space_extra;
            }
            *slot += 1;
        }
        // Emit `hyphenate-character` once at the trailing edge of the broken run.
        if self.is_hyphen
            && !self.hyphen_emitted
            && self.hyphen_run == run
            && !shaped.hyphen_glyphs.is_empty()
            && (*slot >= self.order.len() || self.units[self.order[*slot]].run != run)
        {
            self.hyphen_emitted = true;
            for hg in &shaped.hyphen_glyphs {
                glyphs.push(PositionedGlyph::new(
                    hg.glyph_id,
                    hg.cluster,
                    self.pen + hg.x_offset,
                    self.baseline - hg.y_offset,
                    hg.advance,
                    hg.missing,
                    FaceIndex::new(shaped.hyphen_face_index),
                    shaped.hyphen_size_scale,
                ));
                self.pen += hg.advance;
            }
        }
        if !glyphs.is_empty() {
            // The fragment keeps these as long as the page does.
            glyphs.shrink_to_fit();
            emphasis_marks.shrink_to_fit();
            let mut fragment = text_fragment(
                origin,
                self.frame.y,
                self.pen - origin,
                self.frame.height,
                glyphs,
                &self.runs[run],
            );
            fragment.line_ascent = self.frame.ascent;
            fragment.emphasis_marks = emphasis_marks;
            // Spec: CSS 2.2 §10.6.1 — the content area of a non-replaced inline box is
            // determined by its font metrics, independent of the enclosing `line-height`.
            if content_top.is_finite() && content_bottom.is_finite() {
                fragment.inline_content_box =
                    Some((content_top, (content_bottom - content_top).max(0.0)));
            }
            self.children
                .push(wrap_effect_groups(fragment, &self.runs[run].effect_groups));
        }
    }
}

/// Logical units of the line between `start` and `end`.
fn line_units(runs: &[Run], start: Cursor, end: Cursor, first_line: bool) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut cursor = start;
    while cursor.item < end.item || (cursor.item == end.item && cursor.cluster < end.cluster) {
        let Some(run) = runs.get(cursor.item) else {
            break;
        };
        if run.is_float {
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        if run.is_marker || run.static_mark.is_some() || run.atomic.is_some() {
            units.push(Unit {
                run: cursor.item,
                cluster: None,
            });
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        let Some(shaped) = shaped_for(run, first_line) else {
            break;
        };
        let stop = if cursor.item == end.item {
            end.cluster
        } else {
            shaped.clusters.len()
        };
        for cluster in cursor.cluster..stop {
            units.push(Unit {
                run: cursor.item,
                cluster: Some(cluster),
            });
        }
        cursor.item += 1;
        cursor.cluster = 0;
    }
    units
}

/// `(starts_here, ends_here)` per run: whether the line carries the run's
/// first and last unit, so edge padding is added once per fragment.
fn run_extents(runs: &[Run], units: &[Unit], first_line: bool) -> Vec<(bool, bool)> {
    let mut min = vec![usize::MAX; runs.len()];
    let mut max = vec![0usize; runs.len()];
    let mut solid = vec![false; runs.len()];
    for unit in units {
        match unit.cluster {
            None => solid[unit.run] = true,
            Some(index) => {
                min[unit.run] = min[unit.run].min(index);
                max[unit.run] = max[unit.run].max(index);
            }
        }
    }
    (0..runs.len())
        .map(|run| {
            if solid[run] {
                return (true, true);
            }
            if min[run] == usize::MAX {
                return (false, false);
            }
            let total =
                shaped_for(&runs[run], first_line).map_or(0, |shaped| shaped.clusters.len());
            (min[run] == 0, max[run] + 1 >= total)
        })
        .collect()
}

/// UAX #9 levels of the line's units.
///
/// Spec: CSS Writing Modes 4 §5 and UAX #9. Text keeps the level shaping
/// resolved. An inline-level box is a neutral object at its own level. Rule
/// L1 then resets line-end white space and the terminating newline to the
/// paragraph level so they do not drag the line's direction with them.
fn unit_levels(
    runs: &[Run],
    units: &[Unit],
    direction: BaseDirection,
    first_line: bool,
) -> Vec<u8> {
    let base = u8::from(direction == BaseDirection::Rtl);
    let mut levels: Vec<u8> = units
        .iter()
        .map(|unit| match unit.cluster {
            Some(index) => shaped_for(&runs[unit.run], first_line)
                .and_then(|shaped| shaped.clusters.get(index))
                .map_or(base, |cluster| cluster.level),
            None if runs[unit.run].is_marker => base,
            None => runs[unit.run].level,
        })
        .collect();
    for (slot, unit) in units.iter().enumerate().rev() {
        let trailing = unit.cluster.is_some_and(|index| {
            shaped_for(&runs[unit.run], first_line)
                .and_then(|shaped| shaped.clusters.get(index))
                .is_some_and(|cluster| cluster.is_space || cluster.is_newline)
        });
        if !trailing {
            break;
        }
        levels[slot] = base;
    }
    levels
}

/// UAX #9 rule L2: the visual order of a line's units.
///
/// From the highest level down to the lowest odd level, every contiguous
/// sequence at that level or higher is reversed. Without an odd level the
/// line paints in logical order.
pub(crate) fn visual_order(levels: &[u8]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..levels.len()).collect();
    let Some(lowest) = levels.iter().copied().filter(|level| level % 2 == 1).min() else {
        return order;
    };
    let highest = levels.iter().copied().max().unwrap_or(0);
    for level in (lowest..=highest).rev() {
        let mut index = 0;
        while index < order.len() {
            if levels[order[index]] < level {
                index += 1;
                continue;
            }
            let start = index;
            while index < order.len() && levels[order[index]] >= level {
                index += 1;
            }
            order[start..index].reverse();
        }
    }
    order
}

struct OpenInline {
    start_pen: f64,
    content_end: f64,
    edge: RelEdge,
}

fn open_edges(
    mut pen: f64,
    edges: &[RelEdge],
    edge_starts: &std::collections::BTreeMap<Vec<usize>, bool>,
    edge_ends: &std::collections::BTreeMap<Vec<usize>, bool>,
    open: &mut std::collections::BTreeMap<Vec<usize>, OpenInline>,
) -> f64 {
    for edge in edges {
        if open.contains_key(&edge.path) {
            continue;
        }
        open.insert(
            edge.path.clone(),
            OpenInline {
                start_pen: pen,
                content_end: pen,
                edge: edge.clone(),
            },
        );
        let has_left = if edge.rtl {
            edge_ends.get(&edge.path).copied().unwrap_or(false)
        } else {
            edge_starts.get(&edge.path).copied().unwrap_or(false)
        };
        if has_left {
            pen += edge.left;
        }
    }
    pen
}

fn close_edges(
    mut pen: f64,
    edges: &[RelEdge],
    edge_starts: &std::collections::BTreeMap<Vec<usize>, bool>,
    edge_ends: &std::collections::BTreeMap<Vec<usize>, bool>,
    edge_remaining: &mut std::collections::BTreeMap<Vec<usize>, usize>,
    open: &mut std::collections::BTreeMap<Vec<usize>, OpenInline>,
) -> f64 {
    for edge in edges.iter().rev() {
        if let Some(span) = open.get_mut(&edge.path) {
            span.content_end = pen;
        }
        let remaining = edge_remaining.entry(edge.path.clone()).or_insert(0);
        let last_on_line = *remaining <= 1;
        *remaining = remaining.saturating_sub(1);
        if !last_on_line {
            continue;
        }
        let has_right = if edge.rtl {
            edge_starts.get(&edge.path).copied().unwrap_or(false)
        } else {
            edge_ends.get(&edge.path).copied().unwrap_or(false)
        };
        if has_right {
            pen += edge.right;
        }
    }
    pen
}

fn inline_padding_box(span: &OpenInline, baseline: f64) -> PhysicalRect {
    let edge = &span.edge;
    let left = span.start_pen + edge.margin_left + edge.border_left;
    let content = (span.content_end - (left + edge.pad_left)).max(0.0);
    PhysicalRect::new(
        left,
        baseline - edge.ascent - edge.pad_top,
        edge.pad_left + content + edge.pad_right,
        (edge.pad_top + edge.ascent + edge.descent + edge.pad_bottom).max(0.0),
    )
}

/// Spec: CSS Lists 3 §3.2, CSS 2.2 §10.8 and UAX #9 L1–L2.
/// Preserve the counter suffix (including its separating space) and
/// use exactly the same shaping and glyph positioning as ordinary text.
pub(crate) fn marker_run(
    text: &str,
    style: &UsedStyle,
    fonts: &FontSet,
    item: &Fragment,
    first_baseline: Option<f64>,
) -> Result<Fragment, LayoutError> {
    let shaped = shape_text_with_settings(text, &style.font, fonts, &style.features)?;
    let rtl = style.direction == BaseDirection::Rtl;
    let mut levels: Vec<_> = shaped.clusters.iter().map(|c| c.level).collect();
    for (level, cluster) in levels.iter_mut().zip(&shaped.clusters).rev() {
        if !cluster.is_space && !cluster.is_newline {
            break;
        }
        *level = u8::from(rtl);
    }
    let (a, d, gap) = font_line(fonts, &style.font, style.font_size);
    let (ascent, descent) = line_strut(a, d, gap, style.line_height);
    let baseline = first_baseline.unwrap_or(item.padding_origin().1 + ascent);
    let mut pen = 0.0;
    let mut glyphs = Vec::new();
    for index in visual_order(&levels) {
        paint_cluster(
            &shaped.clusters[index],
            &mut pen,
            baseline,
            style.letter_spacing,
            style.word_spacing,
            &mut glyphs,
        );
    }
    let x = if rtl {
        item.rect.x + item.rect.width
    } else {
        item.rect.x - pen
    };
    for glyph in &mut glyphs {
        glyph.x += x;
    }
    let mut marker = Fragment::new(
        FragmentKind::Text,
        PhysicalRect::new(x, baseline - ascent, pen, ascent + descent),
        None,
    );
    marker.glyphs = glyphs;
    marker.outside_marker = true;
    Ok(marker)
}

/// A shaped cross-axis glyph offset on the quarter-pixel grid glyph masks are
/// positioned on, so offsets that differ only by rounding in a font's
/// variation arithmetic draw the same pixels.
fn snap_offset(offset: f64) -> f64 {
    (offset * 4.0).round() / 4.0
}

pub(crate) fn paint_cluster(
    cluster: &Cluster,
    pen: &mut f64,
    baseline: f64,
    letter_spacing: f64,
    word_spacing: f64,
    glyphs: &mut Vec<PositionedGlyph>,
) {
    if cluster.is_newline {
        return;
    }
    if !glyphs.is_empty() {
        *pen += letter_spacing;
    }
    if cluster.is_space {
        *pen += word_spacing;
    }
    for glyph in &cluster.glyphs {
        glyphs.push(PositionedGlyph::new(
            glyph.glyph_id,
            glyph.cluster,
            *pen + glyph.x_offset,
            baseline - snap_offset(glyph.y_offset),
            glyph.advance,
            glyph.missing,
            FaceIndex::new(cluster.face_index),
            cluster.size_scale,
        ));
        *pen += glyph.advance;
    }
}

fn text_fragment(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    glyphs: Vec<PositionedGlyph>,
    run: &Run,
) -> Fragment {
    let mut fragment = Fragment::new(
        FragmentKind::Text,
        PhysicalRect::new(x, y, width, height),
        run.node,
    );
    fragment.box_pseudo = run.box_pseudo;
    fragment.glyphs = glyphs;
    fragment
}

/// Unit counts as binary64. A line cannot approach `u32::MAX` clusters, so the
/// narrowing never changes a real count.
fn count_as_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Whether the cursor sits after a forced break (`<br>` or a preserved newline).
fn ends_at_forced_break(runs: &[Run], end: Cursor) -> bool {
    end.item
        .checked_sub(1)
        .and_then(|index| runs.get(index))
        .is_some_and(|run| run.is_break)
}

/// Whether paintable content remains at `cursor`, ignoring out-of-flow runs.
fn has_remaining_content(runs: &[Run], cursor: Cursor) -> bool {
    for (index, run) in runs.iter().enumerate().skip(cursor.item) {
        if run.is_float || run.static_mark.is_some() {
            continue;
        }
        if run.is_break || run.is_marker || run.atomic.is_some() {
            return true;
        }
        if let Some(shaped) = run.shaped.as_ref() {
            let start = if index == cursor.item {
                cursor.cluster
            } else {
                0
            };
            if shaped.clusters.len() > start {
                return true;
            }
        }
    }
    false
}

/// Counts word separators and typographic clusters on one line.
///
/// Spec: CSS Text 3 §7.3 — inter-word justification expands spaces; when the
/// line has none, `text-justify: auto` expands between characters instead.
fn expansion_opportunities(runs: &[Run], units: &[Unit], first_line: bool) -> (usize, usize) {
    let mut spaces = 0;
    let mut clusters = 0;
    for unit in units {
        let Some(index) = unit.cluster else {
            continue;
        };
        let Some(shaped) = shaped_for(&runs[unit.run], first_line) else {
            continue;
        };
        let Some(cluster) = shaped.clusters.get(index) else {
            continue;
        };
        if cluster.is_newline {
            continue;
        }
        clusters += 1;
        if cluster.is_space {
            spaces += 1;
        }
    }
    (spaces, clusters)
}

fn align_offset(align: TextAlign, style: &UsedStyle, free: f64) -> f64 {
    let ltr = style.direction == ae_text::BaseDirection::Ltr;
    match align {
        TextAlign::Center => free / 2.0,
        TextAlign::Start if ltr => 0.0,
        TextAlign::End if ltr => free,
        TextAlign::Left | TextAlign::End | TextAlign::Justify => 0.0,
        TextAlign::Right | TextAlign::Start => free,
    }
}

fn wraps(white_space: WhiteSpace) -> bool {
    matches!(
        white_space,
        WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine | WhiteSpace::BreakSpaces
    )
}

/// Spaces that stay even when they would wrap.
///
/// Spec: CSS Text 3 §4.1. `pre`, `pre-wrap`, and `break-spaces` preserve spaces.
/// A collapsible space at the end of a line is removed.
fn preserves_spaces(white_space: WhiteSpace) -> bool {
    matches!(
        white_space,
        WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
    )
}

fn prepare_text_in_context(
    text: &str,
    white_space: WhiteSpace,
    tab_size: f64,
    transform: Option<ae_text::CaseTransform>,
    state: &mut CollapseState,
) -> String {
    let normalized = normalize_breaks(text);
    let prepared = match white_space {
        WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces => {
            let expanded = expand_tabs(&normalized, tab_size);
            if let Some(last) = expanded.chars().last() {
                if last == '\n' {
                    state.note_break();
                } else {
                    state.note_content();
                }
            }
            expanded
        }
        WhiteSpace::Normal | WhiteSpace::Nowrap => collapse_in_context(&normalized, false, state),
        WhiteSpace::PreLine => collapse_in_context(&normalized, true, state),
    };
    if let Some(kind) = transform {
        transform_case(&prepared, kind)
    } else {
        prepared
    }
}

fn normalize_breaks(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else if ch == '\u{2028}' || ch == '\u{2029}' {
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Spec: CSS Text 3 §4.1.1 — collapses white space across consecutive inline
/// runs within the same inline formatting context.
fn collapse_in_context(text: &str, keep_newlines: bool, state: &mut CollapseState) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch == '\n' && keep_newlines {
            if out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
            state.note_break();
            continue;
        }
        // Spec: CSS Text 3 §4.1.1 — collapsible CSS white space is strictly
        // U+0020 (SPACE), U+0009 (TAB), and segment breaks (U+000A), never
        // U+00A0 (NO-BREAK SPACE) or other Unicode whitespace.
        if matches!(ch, ' ' | '\t' | '\n') {
            if !state.at_line_start && !state.prev_was_space {
                out.push(' ');
                state.prev_was_space = true;
            }
            continue;
        }
        out.push(ch);
        state.note_content();
    }
    out
}

fn expand_tabs(text: &str, tab_size: f64) -> String {
    let stops = finite_stops(tab_size);
    let mut out = String::new();
    let mut column = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            let count = if stops == 0 {
                0
            } else {
                stops - (column % stops)
            };
            for _ in 0..count {
                out.push(' ');
            }
            column = column.saturating_add(count);
        } else if ch == '\n' {
            out.push('\n');
            column = 0;
        } else {
            out.push(ch);
            column = column.saturating_add(1);
        }
    }
    out
}

fn finite_stops(tab_size: f64) -> usize {
    if !tab_size.is_finite() || tab_size <= 0.0 {
        return 0;
    }
    format!("{:.0}", tab_size.round()).parse().unwrap_or(8)
}

fn layout_atomic(
    element: &ElementNode<'_>,
    inherited: Inherited,
    path: &[usize],
    ctx: &LineContext<'_>,
) -> Result<AtomicBox, LayoutError> {
    let used = resolve(element.style, &inherited)?;
    let align = vertical_align(element.style, &used)?;
    let level = inline_level(&used, ctx.block.direction);
    let font_size = used.font_size;
    // Spec: MathML Core §2.2 and §3. A `display: math` box is one unbreakable
    // inline whose baseline is the math container baseline.
    if used.display == Display::Math {
        let math = crate::math::layout_inline(element, ctx.fonts, &inherited)?;
        let baseline = math.ascent();
        let below = math.descent();
        let margin_width = math.width();
        let mut fragment = math.into_fragment(FragmentKind::Math);
        fragment.node = element.node;
        return Ok(AtomicBox {
            wraps: true,
            fragment,
            margin_width,
            margin_left: 0.0,
            above: baseline,
            below,
            baseline,
            align,
            clear: used.clear,
            font_size,
            level,
            path: Vec::new(),
            inline_bounds: Vec::new(),
            row_bounds: Vec::new(),
            static_anchors: Vec::new(),
            dropped_out_of_flow: 0,
        });
    }
    let constraint = ConstraintSpace {
        available_inline: ctx.content_width,
        available_block: None,
        percentage_inline_basis: ctx.content_width,
        percentage_block_basis: ctx.constraint.percentage_block_basis,
        bfc_inline_offset: 0.0,
        bfc_block_offset: 0.0,
        fragmentainer_block_size: None,
        scroll_inline: 0.0,
        scroll_block: 0.0,
    };
    let mut block_ctx = if let Some(cache) = &ctx.cache {
        BlockContext::with_cache(
            ctx.fonts,
            &constraint,
            Role::Atomic,
            None,
            inherited,
            Rc::clone(cache),
        )
    } else {
        BlockContext::new(ctx.fonts, &constraint, Role::Atomic, None, inherited)
    };
    block_ctx.shape_axes = ctx.shape_axes;
    let mut exclusions = ExclusionSpace::new();
    let laid = layout_block(element, &block_ctx, &mut exclusions)?;
    let basis = ctx.content_width;
    let margin_top =
        margin_px(&used.margin.top, used.font_size, used.root_font_size, basis).unwrap_or(0.0);
    let margin_bottom = margin_px(
        &used.margin.bottom,
        used.font_size,
        used.root_font_size,
        basis,
    )
    .unwrap_or(0.0);
    let border_height = laid.fragment.rect.height;
    // Spec: CSS 2.2 §10.8.1. The baseline of an `inline-block` is the baseline
    // of its last line box unless it has no in-flow line box or its `overflow`
    // is not `visible`; then it is the bottom margin edge.
    let baseline = if used.display == Display::InlineTable {
        // Spec: CSS 2.2 §17.5.3 — an inline-table's baseline is the baseline of
        // its first row: the first in-flow line box of its first cell, or the
        // cell bottom when it has none. A columnless table (for example a
        // floating caption wrapped in an anonymous inline-table) has no row to
        // supply that baseline, so its own text baseline is used.
        table_baseline(&laid.fragment).unwrap_or_else(|| {
            text_baseline(&laid.fragment).unwrap_or(border_height + margin_bottom)
        })
    } else if used.overflow == OverflowAxes::NotVisible {
        border_height + margin_bottom
    } else {
        text_baseline(&laid.fragment).unwrap_or(border_height + margin_bottom)
    };
    Ok(AtomicBox {
        wraps: true,
        margin_width: laid.margin_left + laid.fragment.rect.width + laid.margin_right,
        margin_left: laid.margin_left,
        above: margin_top + baseline,
        below: margin_bottom + border_height - baseline,
        baseline,
        fragment: laid.fragment,
        align,
        clear: used.clear,
        font_size,
        level,
        path: path.to_vec(),
        inline_bounds: laid.inline_bounds.into_iter().collect(),
        row_bounds: laid.row_bounds.into_iter().collect(),
        static_anchors: laid.static_anchors.into_iter().collect(),
        dropped_out_of_flow: laid.dropped_out_of_flow,
    })
}

/// UAX #9 level of the neutral object an inline-level box contributes.
///
/// Spec: CSS 2.2 §9.10 — an inline-level box is a U+FFFC object replacement
/// character, a neutral that takes the paragraph level unless its own
/// `unicode-bidi` opens an embedding or an isolate. A `unicode-bidi: normal`
/// box therefore sits at the paragraph embedding level; a neutral that is
/// surrounded by a deeper-level run is approximated by that level.
fn inline_level(used: &UsedStyle, paragraph: BaseDirection) -> u8 {
    match used.font.unicode_bidi {
        ae_text::UnicodeBidi::Normal => u8::from(paragraph == BaseDirection::Rtl),
        unicode_bidi => resolved_levels(
            "\u{FFFC}",
            BidiParams {
                base: used.font.direction,
                unicode_bidi,
            },
        )
        .first()
        .copied()
        .unwrap_or(0),
    }
}

/// Lays out a ruby container as one box: bases on the line, annotations
/// stacked above them.
///
/// Basic CSS Ruby: each annotation set is centered over the base run and
/// the box baseline is the base baseline. Ruby bases do not wrap inside
/// the box, so the whole container is one unbreakable inline. Line names,
/// inter-character ruby alignment, and `ruby-position` stay unsupported.
fn layout_ruby(
    element: &ElementNode<'_>,
    inherited: Inherited,
    ctx: &LineContext<'_>,
) -> Result<AtomicBox, LayoutError> {
    let used = resolve(element.style, &inherited)?;
    let child_inherited = inherited.child(&used);
    let mut base_items = Vec::new();
    let mut annotation_items = Vec::new();
    let mut annotation_style: Option<UsedStyle> = None;
    for (index, child) in element.children.iter().enumerate() {
        match child {
            Node::Text(text) => base_items.push(InlineItem::new(
                index,
                InlineBody::Text {
                    text,
                    style: element.style,
                    inherited: child_inherited,
                    node: element.node,
                },
            )),
            Node::Element(nested) => {
                let nested_used = resolve(nested.style, &child_inherited)?;
                if nested_used.display == Display::None || nested_used.position.is_out_of_flow() {
                    continue;
                }
                match nested_used.display {
                    Display::RubyText | Display::RubyTextContainer => {
                        if annotation_style.is_none() {
                            annotation_style = Some(resolve(nested.style, &child_inherited)?);
                        }
                        collect_inline_items(
                            nested,
                            &child_inherited,
                            &mut annotation_items,
                            ctx.fonts,
                            ctx.content_width,
                        )?;
                    }
                    _ => collect_inline_items(
                        nested,
                        &child_inherited,
                        &mut base_items,
                        ctx.fonts,
                        ctx.content_width,
                    )?,
                }
            }
        }
    }
    let base = layout_ruby_part(&base_items, &used, ctx)?;
    let annotation = layout_ruby_part(
        &annotation_items,
        annotation_style.as_ref().unwrap_or(&used),
        ctx,
    )?;
    let (base_min, base_width, base_height, base_ascent) = ruby_ink(&base.lines);
    let (annotation_min, annotation_width, annotation_height, _) = ruby_ink(&annotation.lines);
    let width = base_width.max(annotation_width);
    let height = annotation_height + base_height;
    let ascent = annotation_height
        + if base_ascent > 0.0 {
            base_ascent
        } else {
            base_height
        };
    let mut fragment = Fragment::new(
        FragmentKind::InlineBlock,
        PhysicalRect::new(0.0, 0.0, width, height),
        element.node,
    );
    for mut line in annotation.lines {
        translate(
            &mut line,
            (width - annotation_width) / 2.0 - annotation_min,
            0.0,
        );
        fragment.children.push(line);
    }
    for mut line in base.lines {
        translate(
            &mut line,
            (width - base_width) / 2.0 - base_min,
            annotation_height,
        );
        fragment.children.push(line);
    }
    Ok(AtomicBox {
        wraps: true,
        margin_width: width,
        margin_left: 0.0,
        above: ascent,
        below: height - ascent,
        baseline: ascent,
        fragment,
        align: vertical_align(element.style, &used)?,
        clear: used.clear,
        font_size: used.font_size,
        level: inline_level(&used, ctx.block.direction),
        path: Vec::new(),
        inline_bounds: Vec::new(),
        row_bounds: Vec::new(),
        static_anchors: Vec::new(),
        dropped_out_of_flow: 0,
    })
}

fn layout_ruby_part(
    items: &[InlineItem<'_>],
    used: &UsedStyle,
    ctx: &LineContext<'_>,
) -> Result<LineLayout, LayoutError> {
    // 1e6 px removes wrapping inside the ruby box; the composed box reports
    // its ink width, not the probe width.
    let part = LineContext {
        block: used,
        constraint: ctx.constraint,
        fonts: ctx.fonts,
        inherited: ctx.inherited,
        content_width: 1_000_000.0,
        content_x: 0.0,
        content_y: 0.0,
        // Ruby base/annotation interiors are separate inline formatting
        // contexts; the containing block's ::first-line does not reach them.
        first_line: None,
        first_line_origin: None,
        cache: ctx.cache.clone(),
        shape_axes: ctx.shape_axes,
    };
    layout_lines(items, &part, &mut ExclusionSpace::new(), None)
}

/// Ink origin, width, height, and first baseline of a laid-out part.
fn ruby_ink(lines: &[Fragment]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut height = 0.0_f64;
    let mut ascent = 0.0_f64;
    for line in lines {
        for child in &line.children {
            min_x = min_x.min(child.rect.x);
            max_x = max_x.max(child.rect.x + child.rect.width);
            height = height.max(child.rect.y + child.rect.height - line.rect.y);
            if let Some(glyph) = child.glyphs.last() {
                ascent = ascent.max(glyph.y - line.rect.y);
            }
        }
    }
    if !min_x.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (min_x, (max_x - min_x).max(0.0), height, ascent)
}

fn text_baseline(fragment: &Fragment) -> Option<f64> {
    let mut baseline = None;
    note_baseline(fragment, &mut baseline);
    baseline
}

fn note_baseline(fragment: &Fragment, baseline: &mut Option<f64>) {
    if let Some(glyph) = fragment.glyphs.last() {
        *baseline = Some(glyph.y);
    }
    for child in &fragment.children {
        note_baseline(child, baseline);
    }
}

/// Baseline of an inline-table's first row, relative to its border-box top.
///
/// Spec: CSS 2.2 §17.5.3 and §10.8.1.
fn table_baseline(table: &Fragment) -> Option<f64> {
    fn first_row(fragment: &Fragment) -> Option<&Fragment> {
        for child in &fragment.children {
            match child.kind {
                FragmentKind::TableRow => return Some(child),
                FragmentKind::TableRowGroup => {
                    if let Some(row) = first_row(child) {
                        return Some(row);
                    }
                }
                _ => {}
            }
        }
        None
    }
    fn cell_baseline(cell: &Fragment) -> Option<f64> {
        fn first_line(fragment: &Fragment) -> Option<f64> {
            if fragment.kind == FragmentKind::Line {
                return Some(fragment.rect.y + fragment.line_ascent);
            }
            for child in &fragment.children {
                if let Some(baseline) = first_line(child) {
                    return Some(baseline);
                }
            }
            None
        }
        first_line(cell).or_else(|| {
            let row = first_row(cell)?;
            row.children
                .iter()
                .find(|child| child.kind == FragmentKind::TableCell)
                .and_then(cell_baseline)
        })
    }
    let row = first_row(table)?;
    let top = table.rect.y;
    if let Some(cell) = row
        .children
        .iter()
        .find(|child| child.kind == FragmentKind::TableCell)
    {
        let baseline = cell_baseline(cell).unwrap_or(cell.rect.y + cell.rect.height);
        return Some(baseline - top);
    }
    Some(row.rect.y + row.rect.height - top)
}

/// Result of measuring one text run in an inline formatting context.
pub(crate) struct TextMeasure {
    pub min_content: f64,
    pub max_content: f64,
    /// Whether this run contributed any non-empty shaped content.
    pub emitted: bool,
    /// Advance of a trailing collapsible space at the end of this run, if any.
    pub trailing_space: f64,
}

pub(crate) fn measure_text_in_context_cached(
    text: &str,
    style: &UsedStyle,
    fonts: &FontSet,
    state: &mut CollapseState,
    cache: Option<&LayoutCache>,
) -> Result<TextMeasure, LayoutError> {
    let prepared = prepare_text_in_context(
        text,
        style.white_space,
        style.tab_size,
        style.text_transform,
        state,
    );
    if prepared.is_empty() {
        return Ok(TextMeasure {
            min_content: 0.0,
            max_content: 0.0,
            emitted: false,
            trailing_space: 0.0,
        });
    }
    let shaped = shape_cached(&prepared, &style.font, fonts, &style.features, cache)?;
    let preserve = preserves_spaces(style.white_space);
    let allow_wrap = wraps(style.white_space);
    let letter_spacing = style.letter_spacing;
    let word_spacing = style.word_spacing;
    let mut max_content = 0.0_f64;
    let mut piece = 0.0_f64;
    let mut piece_trailing_space = 0.0_f64;
    let mut min_content = 0.0_f64;
    let mut trailing_space = 0.0_f64;
    let mut prev_had_glyphs = false;
    for cluster in &shaped.clusters {
        if cluster.is_newline {
            min_content = min_content.max((piece - piece_trailing_space).max(0.0));
            piece = 0.0;
            piece_trailing_space = 0.0;
            trailing_space = 0.0;
            prev_had_glyphs = false;
            continue;
        }
        let cluster_gap = if prev_had_glyphs && !cluster.glyphs.is_empty() {
            letter_spacing
        } else {
            0.0
        };
        let space_extra = if cluster.is_space { word_spacing } else { 0.0 };
        if !cluster.glyphs.is_empty() {
            prev_had_glyphs = true;
        }
        let cluster_advance = cluster.advance + cluster_gap + space_extra;
        max_content += cluster_advance;
        if cluster.is_space && !preserve {
            trailing_space += cluster_advance;
        } else {
            trailing_space = 0.0;
        }
        // Spec: CSS Text 3 §4.1 & §5 — `nowrap` and `pre` suppress soft wrap
        // opportunities, so non-trailing spaces stay inside the unbreakable
        // min-content run.
        if !allow_wrap {
            piece += cluster_advance;
            if cluster.is_space && !preserve {
                piece_trailing_space += cluster_advance;
            } else {
                piece_trailing_space = 0.0;
            }
            continue;
        }
        let advance = if cluster.is_space {
            0.0
        } else {
            cluster.advance + cluster_gap
        };
        let breakable = match style.word_break {
            WordBreak::BreakAll => true,
            WordBreak::KeepAll => cluster.is_space,
            WordBreak::Normal => {
                cluster.break_before || style.overflow_wrap == OverflowWrap::Anywhere
            }
        };
        if breakable && !near(piece, 0.0) {
            min_content = min_content.max(piece);
            piece = advance;
        } else {
            piece += advance;
        }
    }
    min_content = min_content.max((piece - piece_trailing_space).max(0.0));
    Ok(TextMeasure {
        min_content,
        max_content,
        emitted: true,
        trailing_space,
    })
}

pub(crate) fn measure_text_cached(
    text: &str,
    style: &UsedStyle,
    fonts: &FontSet,
    cache: Option<&LayoutCache>,
) -> Result<(f64, f64), LayoutError> {
    let mut state = CollapseState::new();
    let measured = measure_text_in_context_cached(text, style, fonts, &mut state, cache)?;
    let max_content = (measured.max_content - measured.trailing_space).max(0.0);
    Ok((measured.min_content, max_content.max(measured.min_content)))
}

/// Shapes and places an `initial-letter` `::first-letter` box spanning `spec.size`
/// lines and sinking `spec.sink` lines, returning the fragment and its float exclusion.
///
/// Spec: CSS Inline 3 §2.
fn place_initial_letter(
    il: &InitialLetterRun,
    strut: &Strut,
    ctx: &LineContext<'_>,
    local_y: f64,
) -> Result<(Fragment, FloatSide, f64, f64, f64), LayoutError> {
    let line_h = strut.height.max(EPS);
    // Approximate cap-height ratio of 0.8em (matches Ahem exact and typical sans/serif faces).
    let cap_ratio = 0.8_f64;
    let scaled_size =
        (((il.spec.size - 1.0) * line_h + ctx.block.font_size * cap_ratio) / cap_ratio).max(line_h);
    let mut font = il.font.clone();
    font.size_px = scaled_size;
    let shaped = shape_cached(
        &il.text,
        &font,
        ctx.fonts,
        &il.features,
        ctx.cache.as_deref(),
    )?;
    let mut width = 0.0;
    let mut ascent = scaled_size * cap_ratio;
    let mut descent = scaled_size * (1.0 - cap_ratio);
    for c in &shaped.clusters {
        width += c.advance;
        ascent = ascent.max(c.ascent);
        descent = descent.max(c.descent);
    }
    let sink_lines = il.spec.sink.max(1);
    let sink_f = f64::from(u32::try_from(sink_lines).unwrap_or(u32::MAX));
    let baseline = local_y + (sink_f - 1.0) * line_h + strut.ascent;
    let rtl = il.direction == BaseDirection::Rtl;
    let x = if rtl {
        ctx.content_x + ctx.content_width - width
    } else {
        ctx.content_x
    };
    let mut pen = x;
    let mut glyphs = Vec::new();
    for c in &shaped.clusters {
        paint_cluster(c, &mut pen, baseline, 0.0, 0.0, &mut glyphs);
    }
    let box_h = (ascent + descent).max(sink_f * line_h);
    let mut fragment = Fragment::new(
        FragmentKind::Text,
        PhysicalRect::new(x, local_y, width, box_h),
        il.node,
    );
    fragment.box_pseudo = il.box_pseudo;
    fragment.glyphs = glyphs;
    fragment.line_ascent = ascent;
    fragment.initial_letter_font_size = Some(scaled_size);
    let side = if rtl {
        FloatSide::Right
    } else {
        FloatSide::Left
    };
    Ok((fragment, side, x, width, sink_f * line_h))
}

/// Counts greedy lines and tracks minimum last-line ink for a candidate wrap width.
fn simulate_wrap(
    runs: &[Run],
    start: Cursor,
    width: f64,
    strut: &Strut,
    has_first_line: bool,
) -> (usize, f64) {
    let mut cursor = start;
    let mut lines = 0usize;
    let mut last_ink = 0.0;
    let mut consecutive_hyphens = 0usize;
    let mut first_line = has_first_line;
    // Cap iterations defensively so malformed zero-progress runs never loop forever.
    for _ in 0..10_000 {
        if cursor.item >= runs.len() {
            break;
        }
        let fitted =
            fit_line_with_hyphens(runs, cursor, width, strut, first_line, consecutive_hyphens);
        if fitted.stuck && fitted.end == cursor {
            break;
        }
        lines += 1;
        last_ink = fitted.ink;
        consecutive_hyphens = if fitted.is_hyphen {
            consecutive_hyphens.saturating_add(1)
        } else {
            0
        };
        let next = if first_line {
            normal_cursor_after_first_line(runs, fitted.end)
        } else {
            fitted.end
        };
        if next == cursor {
            break;
        }
        cursor = next;
        first_line = false;
    }
    (lines, last_ink)
}

/// Selects a narrowed wrap width for `text-wrap-style: balance | pretty`.
///
/// Spec: CSS Text 4 §5.2.
fn choose_wrap_width(
    runs: &[Run],
    start: Cursor,
    content_width: f64,
    strut: &Strut,
    has_first_line: bool,
    mode: TextWrapStyle,
) -> Option<f64> {
    let (target_lines, greedy_last) =
        simulate_wrap(runs, start, content_width, strut, has_first_line);
    if target_lines < 2 {
        return None;
    }
    match mode {
        TextWrapStyle::Balance if target_lines <= 6 => {
            let mut lo = content_width * 0.25;
            let mut hi = content_width;
            for _ in 0..12 {
                let mid = f64::midpoint(lo, hi);
                let (count, _) = simulate_wrap(runs, start, mid, strut, has_first_line);
                if count <= target_lines {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            Some((hi + 0.5).min(content_width))
        }
        TextWrapStyle::Pretty if greedy_last < content_width * 0.25 => {
            let mut best = None;
            let mut best_last = greedy_last;
            for pct in [0.96, 0.92, 0.88, 0.84, 0.80] {
                let cand = content_width * pct;
                let (count, last) = simulate_wrap(runs, start, cand, strut, has_first_line);
                if count <= target_lines && last > best_last {
                    best_last = last;
                    best = Some(cand);
                    if last >= content_width * 0.25 {
                        break;
                    }
                }
            }
            best
        }
        _ => None,
    }
}

fn ellipsis_text(mode: &BlockEllipsis) -> Option<&str> {
    match mode {
        BlockEllipsis::Ellipsis => Some("\u{2026}"),
        BlockEllipsis::String(s) if !s.is_empty() => Some(s.as_str()),
        BlockEllipsis::None | BlockEllipsis::String(_) => None,
    }
}

/// Truncates `line` to fit `ellipsis` within `available`, preferring the last
/// space boundary when one fits (CSS Overflow 4 §4 `block-ellipsis`).
fn apply_line_ellipsis(line: &mut Fragment, ellipsis: &str, available: f64, ctx: &LineContext<'_>) {
    let Ok(shaped) = shape_cached(
        ellipsis,
        &ctx.block.font,
        ctx.fonts,
        &std::collections::BTreeMap::new(),
        ctx.cache.as_deref(),
    ) else {
        return;
    };
    let mut ell_w = 0.0;
    for c in &shaped.clusters {
        ell_w += c.advance;
    }
    let max_end_x = line.rect.x + available - ell_w;
    let mut pen = line.rect.x;
    for child in &mut line.children {
        if child.kind != FragmentKind::Text {
            continue;
        }
        let child_end = child.rect.x + child.rect.width;
        if child_end <= max_end_x + EPS {
            pen = pen.max(child_end);
            continue;
        }
        // Trim trailing glyphs that exceed `max_end_x`.
        let mut keep = child.glyphs.len();
        while keep > 0 {
            let g = &child.glyphs[keep - 1];
            if g.x + g.advance <= max_end_x + EPS {
                break;
            }
            keep -= 1;
        }
        child.glyphs.truncate(keep);
        if let Some(last) = child.glyphs.last() {
            let end_x = last.x + last.advance;
            child.rect.width = (end_x - child.rect.x).max(0.0);
            pen = end_x;
        } else {
            child.rect.width = 0.0;
            pen = child.rect.x.min(max_end_x.max(line.rect.x));
        }
    }
    line.children
        .retain(|c| c.kind != FragmentKind::Text || !c.glyphs.is_empty());
    let baseline = line.rect.y + line.line_ascent;
    let mut ell_pen = pen;
    let mut ell_glyphs = Vec::new();
    for c in &shaped.clusters {
        paint_cluster(c, &mut ell_pen, baseline, 0.0, 0.0, &mut ell_glyphs);
    }
    if !ell_glyphs.is_empty() {
        let mut ell_frag = Fragment::new(
            FragmentKind::Text,
            PhysicalRect::new(pen, line.rect.y, (ell_pen - pen).max(0.0), line.rect.height),
            None,
        );
        ell_frag.glyphs = ell_glyphs;
        ell_frag.line_ascent = line.line_ascent;
        line.children.push(ell_frag);
    }
}

#[cfg(test)]
mod tests {
    use super::{mark_auto_hyphen_points, split_leading, visual_order};

    #[test]
    fn a_soft_hyphen_suppresses_automatic_opportunities_in_its_word() -> Result<(), String> {
        let face = ae_text::builtin_face().map_err(|err| err.to_string())?;
        let fonts = ae_text::FontSet::new(vec![face]);
        let marks = |text: &str| -> Result<usize, String> {
            let shaped = ae_text::shape_text(text, &ae_text::FontQuery::default(), &fonts)
                .map_err(|err| err.to_string())?;
            let mut breaks = vec![false; shaped.clusters.len()];
            mark_auto_hyphen_points(
                text,
                &shaped.clusters,
                crate::used::HyphenateLimitChars::default(),
                &mut breaks,
            );
            Ok(breaks.into_iter().filter(|marked| *marked).count())
        };
        assert!(marks("fragilistic")? > 0);
        assert_eq!(marks("fragilistic\u{AD}expiali")?, 0);
        assert_eq!(marks("fragilistic ex\u{AD}piali")?, marks("fragilistic")?);
        Ok(())
    }

    #[test]
    fn split_leading_keeps_upper_half_on_the_pixel_grid() {
        // 30px line-height around a 15px content box leaves 15px of leading:
        // 7px above (floored) and 8px below, preserving the 30px total.
        let (ascent, descent) = split_leading(12.0, 3.0, 30.0);
        assert_eq!((ascent, descent), (19.0, 11.0));
        let (ascent, descent) = split_leading(12.0, 3.0, 34.0);
        assert_eq!((ascent, descent), (21.0, 13.0));
        // A unit conversion such as 1.5875cm can land an ulp below 60px.
        // That tiny deficit is no leading, not a whole pixel of upward shift.
        let (ascent, descent) = split_leading(48.0, 12.0, 60.0 - f64::EPSILON * 32.0);
        assert_eq!((ascent, descent), (48.0, 12.0));
    }

    // The line's visual order is exercised end-to-end through atomic inline
    // boxes in `tests/geometry.rs`. Shaped RTL-script runs currently lose
    // glyphs inside `ae_text::shape`, so the rule itself is pinned here.

    #[test]
    fn an_all_even_line_keeps_logical_order() {
        assert_eq!(visual_order(&[0, 0, 0, 2, 2]), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn an_odd_run_is_reversed() {
        assert_eq!(visual_order(&[0, 1, 1, 1, 0]), vec![0, 3, 2, 1, 4]);
    }

    #[test]
    fn a_nested_even_run_inside_an_odd_run_stays_ltr() {
        // UAX #9 L2: level 2 is reversed first, then the whole level-1 run,
        // which restores the embedded run's left-to-right order.
        assert_eq!(visual_order(&[1, 1, 2, 2, 1, 1]), vec![5, 4, 2, 3, 1, 0]);
        assert_eq!(visual_order(&[0, 1, 2, 1, 0]), vec![0, 3, 2, 1, 4]);
    }
}
