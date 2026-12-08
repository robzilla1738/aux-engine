#![forbid(unsafe_code)]

//! Inline formatting context.
//!
//! Spec: CSS 2.2 §9.2.2 and §9.4.2 (atomic inlines and inline formatting),
//! §10.3.9 (inline-block shrink-to-fit), §9.5 (floats shorten line boxes);
//! CSS Text 3 §4.1 (white space) and §5 (line breaking and alignment).
//! Wrapping is greedy over UAX #14 opportunities, plus `word-break: break-all`
//! and `overflow-wrap`. An atomic inline is one unbreakable margin box.
//! Missing glyphs stay in the line.

use ae_style::ComputedStyle;
use ae_text::{Cluster, FontSet, shape_text};

use crate::block::{BlockContext, collect_inline_items, layout_block};
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::flow::{EPS, near, shift_fragment};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, PositionedGlyph, translate};
use crate::token::BreakToken;
use crate::tree::{ElementNode, Node};
use crate::used::{
    Display, Inherited, OverflowWrap, Role, TextAlign, UsedStyle, WhiteSpace, WordBreak, margin_px,
    resolve, resolve_length,
};

pub(crate) struct InlineItem<'a> {
    pub origin: usize,
    /// Relative inline ancestors, outer to inner. `lead` and `tail` are set on
    /// the first and last in-flow item of that inline.
    pub edges: Vec<RelEdge>,
    pub body: InlineBody<'a>,
}

impl<'a> InlineItem<'a> {
    pub(crate) fn new(origin: usize, body: InlineBody<'a>) -> Self {
        Self {
            origin,
            edges: Vec::new(),
            body,
        }
    }
}

/// One `position: relative` inline ancestor of an in-flow item.
///
/// Spec: CSS 2.2 §10.1.4. The padding edge is the absolute containing block
/// when this inline generates a single box.
#[derive(Clone)]
pub(crate) struct RelEdge {
    pub path: Vec<usize>,
    pub lead: f64,
    pub tail: f64,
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
    },
    Float(&'a ElementNode<'a>),
    Atomic {
        element: &'a ElementNode<'a>,
        inherited: Inherited,
    },
    /// A ruby container: its bases sit on the line and its annotations
    /// are stacked above them.
    Ruby {
        element: &'a ElementNode<'a>,
        inherited: Inherited,
    },
    /// A relative inline with no in-flow content. It still generates a box.
    Marker,
}

pub(crate) struct LineContext<'a> {
    pub block: &'a UsedStyle,
    pub constraint: &'a ConstraintSpace,
    pub fonts: &'a FontSet,
    pub inherited: &'a Inherited,
    pub content_width: f64,
    pub content_x: f64,
    pub content_y: f64,
}

pub(crate) struct LineLayout {
    pub lines: Vec<Fragment>,
    pub floats: Vec<Fragment>,
    pub end_y: f64,
    pub break_token: Option<BreakToken>,
    /// Padding edges of relative inlines that generated one box.
    pub inline_bounds: Vec<(Vec<usize>, PhysicalRect)>,
}

struct ShapedRun {
    clusters: Vec<Cluster>,
    letter_spacing: f64,
    word_spacing: f64,
    word_break: WordBreak,
    overflow_wrap: OverflowWrap,
    wraps: bool,
}

struct AtomicBox {
    fragment: Fragment,
    margin_width: f64,
    margin_left: f64,
    above: f64,
    below: f64,
    baseline: f64,
}

#[derive(Clone, Copy)]
struct Cursor {
    item: usize,
    cluster: usize,
}

pub(crate) fn layout_lines(
    items: &[InlineItem<'_>],
    ctx: &LineContext<'_>,
    exclusions: &mut ExclusionSpace,
    resume: Option<&BreakToken>,
) -> Result<LineLayout, LayoutError> {
    let runs = shape_items(items, ctx)?;
    let (strut_ascent, strut_height) = strut(ctx);
    let mut cursor = resume_cursor(&runs, resume);
    let mut local_y = ctx.content_y;
    let mut lines = Vec::new();
    let mut floats = Vec::new();
    let mut spans = Vec::new();
    let mut first_line = resume.is_none();
    loop {
        if cursor.item >= runs.len() {
            break;
        }
        if runs[cursor.item].is_float {
            let index = runs[cursor.item].element.unwrap_or(cursor.item);
            let fragment = place_item_float(items, index, ctx, exclusions, local_y)?;
            floats.push(fragment);
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        if !runs[cursor.item].is_marker
            && runs[cursor.item].atomic.is_none()
            && runs[cursor.item]
                .shaped
                .as_ref()
                .is_none_or(|run| cursor.cluster >= run.clusters.len())
        {
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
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
        let available = (band.width - indent).max(0.0);
        let fitted = fit_line(&runs, cursor, available);
        if let Some(limit) = ctx.constraint.fragmentainer_block_size
            && !lines.is_empty()
            && local_y + fitted.height.max(strut_height) > limit + EPS
        {
            return Ok(LineLayout {
                lines,
                floats,
                end_y: local_y,
                break_token: Some(token_at(&runs, cursor)),
                inline_bounds: single_line_bounds(spans),
            });
        }
        let height = fitted.height.max(strut_height);
        let ascent = fitted.ascent.max(strut_ascent);
        let frame = LineFrame {
            band: &band,
            indent,
            y: local_y,
            height,
            ascent,
            ctx,
        };
        let (fragment, line_spans) = build_line(&runs, cursor, &fitted, &frame);
        spans.extend(line_spans);
        lines.push(fragment);
        local_y += height;
        cursor = fitted.end;
        first_line = false;
        if fitted.stuck {
            break;
        }
    }
    Ok(LineLayout {
        lines,
        floats,
        end_y: local_y,
        break_token: None,
        inline_bounds: single_line_bounds(spans),
    })
}

fn single_line_bounds(spans: Vec<(Vec<usize>, PhysicalRect)>) -> Vec<(Vec<usize>, PhysicalRect)> {
    let mut counts = std::collections::BTreeMap::<Vec<usize>, (usize, PhysicalRect)>::new();
    for (path, rect) in spans {
        let entry = counts.entry(path).or_insert((0, rect));
        entry.0 += 1;
        entry.1 = rect;
    }
    counts
        .into_iter()
        .filter_map(|(path, (count, rect))| (count == 1).then_some((path, rect)))
        .collect()
}

struct Run {
    is_float: bool,
    is_marker: bool,
    element: Option<usize>,
    shaped: Option<ShapedRun>,
    atomic: Option<AtomicBox>,
    lead: f64,
    tail: f64,
    edges: Vec<RelEdge>,
    marker_ascent: f64,
    marker_descent: f64,
}

struct Band {
    x: f64,
    width: f64,
}

struct Fit {
    end: Cursor,
    ink: f64,
    ascent: f64,
    height: f64,
    stuck: bool,
}

fn shape_items(items: &[InlineItem<'_>], ctx: &LineContext<'_>) -> Result<Vec<Run>, LayoutError> {
    let mut runs = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let (lead, tail) = edge_gaps(&item.edges);
        match &item.body {
            InlineBody::Float(_) => runs.push(Run {
                is_float: true,
                is_marker: false,
                element: Some(index),
                shaped: None,
                atomic: None,
                lead: 0.0,
                tail: 0.0,
                edges: Vec::new(),
                marker_ascent: 0.0,
                marker_descent: 0.0,
            }),
            InlineBody::Marker => {
                let (ascent, descent) = edge_font(&item.edges);
                runs.push(Run {
                    is_float: false,
                    is_marker: true,
                    element: None,
                    shaped: None,
                    atomic: None,
                    lead,
                    tail,
                    edges: item.edges.clone(),
                    marker_ascent: ascent,
                    marker_descent: descent,
                });
            }
            InlineBody::Atomic { element, inherited } => runs.push(Run {
                is_float: false,
                is_marker: false,
                element: Some(index),
                shaped: None,
                atomic: Some(layout_atomic(element, *inherited, ctx)?),
                lead,
                tail,
                edges: item.edges.clone(),
                marker_ascent: 0.0,
                marker_descent: 0.0,
            }),
            InlineBody::Ruby { element, inherited } => runs.push(Run {
                is_float: false,
                is_marker: false,
                element: Some(index),
                shaped: None,
                atomic: Some(layout_ruby(element, *inherited, ctx)?),
                lead,
                tail,
                edges: item.edges.clone(),
                marker_ascent: 0.0,
                marker_descent: 0.0,
            }),
            InlineBody::Text {
                text,
                style,
                inherited,
            } => {
                let used = resolve(style, inherited)?;
                let prepared = prepare_text(text, used.white_space, used.tab_size);
                if prepared.is_empty() {
                    continue;
                }
                let shaped = shape_text(&prepared, &used.font, ctx.fonts)?;
                runs.push(Run {
                    is_float: false,
                    is_marker: false,
                    element: None,
                    atomic: None,
                    lead,
                    tail,
                    edges: item.edges.clone(),
                    marker_ascent: 0.0,
                    marker_descent: 0.0,
                    shaped: Some(ShapedRun {
                        clusters: shaped.clusters,
                        letter_spacing: used.letter_spacing,
                        word_spacing: used.word_spacing,
                        word_break: used.word_break,
                        overflow_wrap: used.overflow_wrap,
                        wraps: wraps(used.white_space),
                    }),
                });
            }
        }
    }
    Ok(runs)
}

fn edge_gaps(edges: &[RelEdge]) -> (f64, f64) {
    let lead = edges.iter().map(|edge| edge.lead).sum();
    let tail = edges.iter().map(|edge| edge.tail).sum();
    (lead, tail)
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
    let Some(InlineBody::Float(element)) = items.get(index).map(|item| &item.body) else {
        return Err(LayoutError::unsupported("float", "missing"));
    };
    let content_left = ctx.constraint.bfc_inline_offset + ctx.content_x;
    let place = crate::block::FloatPlace {
        fonts: ctx.fonts,
        inherited: ctx.inherited,
        cb_width: ctx.content_width,
        percentage_block: ctx.constraint.percentage_block_basis,
        content_left,
        content_right: content_left + ctx.content_width,
        y0: ctx.constraint.bfc_block_offset + local_y,
    };
    crate::block::place_floated(element, &place, exclusions)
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

fn strut(ctx: &LineContext<'_>) -> (f64, f64) {
    let index = ctx.fonts.match_family(&ctx.block.font).unwrap_or(0);
    let Some(face) = ctx.fonts.get(index) else {
        return (ctx.block.font_size * 0.8, ctx.block.font_size);
    };
    let (ascent, descent, gap) = face.line_box();
    let ascent = face.scale_px(ascent, ctx.block.font_size);
    let descent = face.scale_px(descent.abs(), ctx.block.font_size);
    let gap = face.scale_px(gap, ctx.block.font_size);
    let content = ascent + descent;
    match ctx.block.line_height {
        Some(height) => {
            let half = (height - content) / 2.0;
            (ascent + half, height.max(0.0))
        }
        None => (ascent + gap / 2.0, (content + gap).max(0.0)),
    }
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
    ink: f64,
    ascent: f64,
    descent: f64,
    last_break: Option<(Cursor, f64)>,
    progressed: bool,
}

fn fit_line(runs: &[Run], start: Cursor, available: f64) -> Fit {
    let mut line = LineInk {
        end: start,
        ink: 0.0,
        ascent: 0.0,
        descent: 0.0,
        last_break: None,
        progressed: false,
    };
    while line.end.item < runs.len() {
        if runs[line.end.item].is_float {
            break;
        }
        if runs[line.end.item].is_marker {
            let extra = runs[line.end.item].lead + runs[line.end.item].tail;
            if line.progressed && line.ink + extra > available + EPS {
                break;
            }
            line.ink += extra;
            line.progressed = true;
            line.ascent = line.ascent.max(runs[line.end.item].marker_ascent);
            line.descent = line.descent.max(runs[line.end.item].marker_descent);
            line.end.item += 1;
            line.end.cluster = 0;
            continue;
        }
        if let Some(atomic) = runs[line.end.item].atomic.as_ref() {
            let lead = runs[line.end.item].lead;
            let tail = runs[line.end.item].tail;
            let Some(next_ink) = absorb_atomic(
                atomic,
                line.progressed,
                line.ink + lead,
                available,
                &mut line.ascent,
                &mut line.descent,
            ) else {
                break;
            };
            line.ink = next_ink + tail;
            line.progressed = true;
            line.end.item += 1;
            line.end.cluster = 0;
            continue;
        }
        if !consume_text(runs, &mut line, available) {
            break;
        }
    }
    if !line.progressed && cluster_of(runs, &start).is_none() {
        return Fit {
            end: start,
            ink: 0.0,
            ascent: 0.0,
            height: 0.0,
            stuck: true,
        };
    }
    Fit {
        end: line.end,
        ink: line.ink,
        ascent: line.ascent,
        height: line.ascent + line.descent,
        stuck: false,
    }
}

fn consume_text(runs: &[Run], line: &mut LineInk, available: f64) -> bool {
    let Some(cluster) = cluster_of(runs, &line.end) else {
        return false;
    };
    let Some(shaped) = runs[line.end.item].shaped.as_ref() else {
        return false;
    };
    let at_start = !line.progressed;
    if !at_start && (cluster.is_newline || cluster.mandatory_break && cluster.advance <= EPS) {
        return false;
    }
    if !at_start && can_break(cluster, shaped) {
        line.last_break = Some((line.end, line.ink));
    }
    let lead = if line.end.cluster == 0 {
        runs[line.end.item].lead
    } else {
        0.0
    };
    let spacing = extra_spacing(cluster, shaped, line.ink + lead);
    let next = if cluster.is_space || cluster.is_newline {
        line.ink + lead
    } else {
        line.ink + lead + cluster.advance + spacing
    };
    if !cluster.is_space && !cluster.is_newline && next > available + EPS && !at_start {
        if let Some((cursor, broken_ink)) = line.last_break {
            line.end = cursor;
            line.ink = broken_ink;
            return false;
        }
        if emergency(shaped) {
            return false;
        }
    }
    if !cluster.is_newline {
        line.progressed = true;
        if !cluster.is_space {
            line.ink = next;
            line.ascent = line.ascent.max(cluster.ascent);
            line.descent = line.descent.max(cluster.descent);
        } else if lead > 0.0 {
            line.ink += lead;
        }
    }
    line.end.cluster += 1;
    if cluster.is_newline {
        return false;
    }
    if cluster_of(runs, &line.end).is_some() {
        return true;
    }
    line.ink += runs[line.end.item].tail;
    let next_item = line.end.item + 1;
    if runs.get(next_item).is_some_and(|run| {
        !run.is_float && (run.shaped.is_some() || run.atomic.is_some() || run.is_marker)
    }) {
        line.end = Cursor {
            item: next_item,
            cluster: 0,
        };
        return true;
    }
    false
}

fn absorb_atomic(
    atomic: &AtomicBox,
    progressed: bool,
    ink: f64,
    available: f64,
    ascent: &mut f64,
    descent: &mut f64,
) -> Option<f64> {
    if progressed && ink + atomic.margin_width > available + EPS {
        return None;
    }
    *ascent = ascent.max(atomic.above);
    *descent = descent.max(atomic.below);
    Some(ink + atomic.margin_width)
}

fn cluster_of<'a>(runs: &'a [Run], cursor: &Cursor) -> Option<&'a Cluster> {
    runs.get(cursor.item)
        .and_then(|run| run.shaped.as_ref())
        .and_then(|shaped| shaped.clusters.get(cursor.cluster))
}

fn can_break(cluster: &Cluster, run: &ShapedRun) -> bool {
    if cluster.is_newline || cluster.mandatory_break {
        return true;
    }
    if !run.wraps {
        return false;
    }
    match run.word_break {
        WordBreak::BreakAll => true,
        WordBreak::KeepAll => cluster.is_space,
        WordBreak::Normal => match run.overflow_wrap {
            OverflowWrap::Anywhere => true,
            OverflowWrap::Normal | OverflowWrap::BreakWord => {
                cluster.break_before || cluster.is_space
            }
        },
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
}

fn build_line(
    runs: &[Run],
    start: Cursor,
    fitted: &Fit,
    frame: &LineFrame<'_>,
) -> (Fragment, Vec<(Vec<usize>, PhysicalRect)>) {
    let free = (frame.band.width - frame.indent - fitted.ink).max(0.0);
    let align = align_offset(frame.ctx.block.text_align, frame.ctx.block, free);
    let mut pen = frame.band.x + frame.indent + align;
    let baseline = frame.y + frame.ascent;
    let mut children = Vec::new();
    let mut open = std::collections::BTreeMap::<Vec<usize>, OpenInline>::new();
    let mut cursor = Cursor {
        item: start.item,
        cluster: start.cluster,
    };
    while cursor.item < fitted.end.item
        || (cursor.item == fitted.end.item && cursor.cluster < fitted.end.cluster)
    {
        let Some(run) = runs.get(cursor.item) else {
            break;
        };
        if run.is_marker {
            pen = open_edges(pen, &run.edges, &mut open);
            pen = close_edges(pen, &run.edges, &mut open);
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        if let Some(atomic) = run.atomic.as_ref() {
            pen = open_edges(pen, &run.edges, &mut open);
            let mut placed = atomic.fragment.clone();
            shift_fragment(
                &mut placed,
                pen + atomic.margin_left,
                baseline - atomic.baseline,
            );
            children.push(placed);
            pen += atomic.margin_width;
            pen = close_edges(pen, &run.edges, &mut open);
            cursor.item += 1;
            cursor.cluster = 0;
            continue;
        }
        let Some(shaped) = run.shaped.as_ref() else {
            break;
        };
        let stop = if cursor.item == fitted.end.item {
            fitted.end.cluster
        } else {
            shaped.clusters.len()
        };
        let at_item_start = cursor.cluster == 0;
        if at_item_start {
            pen = open_edges(pen, &run.edges, &mut open);
        } else {
            note_open_edges(&run.edges, pen, &mut open);
        }
        let (glyphs, advance) = paint_clusters(shaped, cursor.cluster, stop, pen, baseline);
        if !glyphs.is_empty() {
            children.push(text_fragment(pen, frame.y, advance, frame.height, glyphs));
        }
        pen += advance;
        let finished = cursor.item != fitted.end.item || stop >= shaped.clusters.len();
        if finished {
            pen = close_edges(pen, &run.edges, &mut open);
        }
        if cursor.item == fitted.end.item {
            break;
        }
        cursor.item += 1;
        cursor.cluster = 0;
    }
    let mut line = Fragment::new(
        FragmentKind::Line,
        PhysicalRect::new(frame.band.x, frame.y, frame.band.width, frame.height),
    );
    line.children = children;
    let spans = open
        .into_iter()
        .map(|(path, span)| (path, inline_padding_box(&span, baseline)))
        .collect();
    (line, spans)
}

struct OpenInline {
    start_pen: f64,
    content_end: f64,
    edge: RelEdge,
}

fn note_open_edges(
    edges: &[RelEdge],
    pen: f64,
    open: &mut std::collections::BTreeMap<Vec<usize>, OpenInline>,
) {
    for edge in edges {
        open.entry(edge.path.clone()).or_insert_with(|| OpenInline {
            start_pen: pen,
            content_end: pen,
            edge: edge.clone(),
        });
    }
}

fn open_edges(
    mut pen: f64,
    edges: &[RelEdge],
    open: &mut std::collections::BTreeMap<Vec<usize>, OpenInline>,
) -> f64 {
    for edge in edges {
        if !open.contains_key(&edge.path) {
            open.insert(
                edge.path.clone(),
                OpenInline {
                    start_pen: pen,
                    content_end: pen,
                    edge: edge.clone(),
                },
            );
        }
        pen += edge.lead;
    }
    pen
}

fn close_edges(
    mut pen: f64,
    edges: &[RelEdge],
    open: &mut std::collections::BTreeMap<Vec<usize>, OpenInline>,
) -> f64 {
    for edge in edges.iter().rev() {
        if let Some(span) = open.get_mut(&edge.path) {
            span.content_end = pen;
        }
        pen += edge.tail;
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

fn paint_clusters(
    run: &ShapedRun,
    start: usize,
    stop: usize,
    mut pen: f64,
    baseline: f64,
) -> (Vec<PositionedGlyph>, f64) {
    let origin = pen;
    let mut glyphs = Vec::new();
    for cluster in run.clusters.iter().take(stop).skip(start) {
        if cluster.is_newline || cluster.is_space {
            continue;
        }
        if !glyphs.is_empty() {
            pen += run.letter_spacing;
        }
        for glyph in &cluster.glyphs {
            glyphs.push(PositionedGlyph {
                glyph_id: glyph.glyph_id,
                cluster: glyph.cluster,
                x: pen + glyph.x_offset,
                y: baseline - glyph.y_offset,
                advance: glyph.advance,
                missing: glyph.missing,
            });
            pen += glyph.advance;
        }
    }
    (glyphs, pen - origin)
}

fn text_fragment(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    glyphs: Vec<PositionedGlyph>,
) -> Fragment {
    let mut fragment = Fragment::new(FragmentKind::Text, PhysicalRect::new(x, y, width, height));
    fragment.glyphs = glyphs;
    fragment
}

fn align_offset(align: TextAlign, style: &UsedStyle, free: f64) -> f64 {
    let ltr = style.direction == ae_text::BaseDirection::Ltr;
    match align {
        TextAlign::Center => free / 2.0,
        TextAlign::Start if ltr => 0.0,
        TextAlign::End if ltr => free,
        TextAlign::Left | TextAlign::End => 0.0,
        TextAlign::Right | TextAlign::Start => free,
    }
}

fn wraps(white_space: WhiteSpace) -> bool {
    matches!(
        white_space,
        WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine
    )
}

fn prepare_text(text: &str, white_space: WhiteSpace, tab_size: f64) -> String {
    let normalized = normalize_breaks(text);
    match white_space {
        WhiteSpace::Pre | WhiteSpace::PreWrap => expand_tabs(&normalized, tab_size),
        WhiteSpace::Normal | WhiteSpace::Nowrap => collapse(&normalized, false),
        WhiteSpace::PreLine => collapse(&normalized, true),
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

fn collapse(text: &str, keep_newlines: bool) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut started = false;
    for ch in text.chars() {
        if ch == '\n' {
            if keep_newlines {
                pending_space = false;
                out.push('\n');
                started = true;
            } else if started {
                pending_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if started {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        started = true;
        out.push(ch);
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
    ctx: &LineContext<'_>,
) -> Result<AtomicBox, LayoutError> {
    let used = resolve(element.style, &inherited)?;
    // Spec: MathML Core §2.2 and §3. A `display: math` box is one unbreakable
    // inline whose baseline is the math container baseline.
    if used.display == Display::Math {
        let math = crate::math::layout_inline(element, ctx.fonts, &inherited)?;
        let baseline = math.ascent();
        let below = math.descent();
        let margin_width = math.width();
        return Ok(AtomicBox {
            fragment: math.into_fragment(FragmentKind::Math),
            margin_width,
            margin_left: 0.0,
            above: baseline,
            below,
            baseline,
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
    let block_ctx = BlockContext::new(ctx.fonts, &constraint, Role::Atomic, None, inherited);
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
    let baseline = text_baseline(&laid.fragment).unwrap_or(border_height + margin_bottom);
    Ok(AtomicBox {
        margin_width: laid.margin_left + laid.fragment.rect.width + laid.margin_right,
        margin_left: laid.margin_left,
        above: margin_top + baseline,
        below: margin_bottom + border_height - baseline,
        baseline,
        fragment: laid.fragment,
    })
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
        margin_width: width,
        margin_left: 0.0,
        above: ascent,
        below: height - ascent,
        baseline: ascent,
        fragment,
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

pub(crate) fn measure_text(
    text: &str,
    style: &UsedStyle,
    fonts: &FontSet,
) -> Result<(f64, f64), LayoutError> {
    let prepared = prepare_text(text, style.white_space, style.tab_size);
    if prepared.is_empty() {
        return Ok((0.0, 0.0));
    }
    let shaped = shape_text(&prepared, &style.font, fonts)?;
    let mut max_content = 0.0_f64;
    let mut piece = 0.0_f64;
    let mut min_content = 0.0_f64;
    for cluster in &shaped.clusters {
        if cluster.is_newline {
            min_content = min_content.max(piece);
            piece = 0.0;
            continue;
        }
        let advance = if cluster.is_space {
            0.0
        } else {
            cluster.advance
        };
        max_content += cluster.advance;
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
    min_content = min_content.max(piece);
    Ok((min_content, max_content.max(min_content)))
}
