#![forbid(unsafe_code)]

//! Inline formatting context.
//!
//! Spec: CSS 2.2 §9.4.2 (inline formatting) and §9.5 (floats shorten line boxes);
//! CSS Text 3 §4.1 (white space) and §5 (line breaking and alignment).
//! Wrapping is greedy over UAX #14 opportunities, plus `word-break: break-all`
//! and `overflow-wrap`. Missing glyphs stay in the line.

use ae_style::ComputedStyle;
use ae_text::{Cluster, FontSet, shape_text};

use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::flow::{EPS, near};
use crate::fragment::{Fragment, FragmentKind, PhysicalRect, PositionedGlyph};
use crate::token::BreakToken;
use crate::tree::ElementNode;
use crate::used::{
    Inherited, OverflowWrap, TextAlign, UsedStyle, WhiteSpace, WordBreak, resolve, resolve_length,
};

pub(crate) struct InlineItem<'a> {
    pub origin: usize,
    pub body: InlineBody<'a>,
}

pub(crate) enum InlineBody<'a> {
    Text {
        text: &'a str,
        style: &'a ComputedStyle,
        inherited: Inherited,
    },
    Float(&'a ElementNode<'a>),
    Atomic(&'a ElementNode<'a>),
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
}

struct ShapedRun {
    clusters: Vec<Cluster>,
    letter_spacing: f64,
    word_spacing: f64,
    word_break: WordBreak,
    overflow_wrap: OverflowWrap,
    wraps: bool,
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
        if runs[cursor.item]
            .shaped
            .as_ref()
            .is_none_or(|run| cursor.cluster >= run.clusters.len())
            && !runs[cursor.item].is_float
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
        let fragment = build_line(&runs, cursor, &fitted, &frame);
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
    })
}

struct Run {
    is_float: bool,
    element: Option<usize>,
    shaped: Option<ShapedRun>,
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
        match &item.body {
            InlineBody::Float(_) => runs.push(Run {
                is_float: true,
                element: Some(index),
                shaped: None,
            }),
            InlineBody::Atomic(_) => {
                return Err(LayoutError::unsupported("display", "inline-block"));
            }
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
                    element: None,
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

fn fit_line(runs: &[Run], start: Cursor, available: f64) -> Fit {
    let mut end = Cursor {
        item: start.item,
        cluster: start.cluster,
    };
    let mut ink = 0.0_f64;
    let mut ascent = 0.0_f64;
    let mut descent = 0.0_f64;
    let mut last_break: Option<(Cursor, f64)> = None;
    let mut progressed = false;
    while let Some(cluster) = cluster_of(runs, &end) {
        let Some(shaped) = runs[end.item].shaped.as_ref() else {
            break;
        };
        let at_start = !progressed;
        if !at_start && (cluster.is_newline || cluster.mandatory_break && cluster.advance <= EPS) {
            break;
        }
        if !at_start && can_break(cluster, shaped) {
            last_break = Some((
                Cursor {
                    item: end.item,
                    cluster: end.cluster,
                },
                ink,
            ));
        }
        let spacing = extra_spacing(cluster, shaped, ink);
        let next = if cluster.is_space || cluster.is_newline {
            ink
        } else {
            ink + cluster.advance + spacing
        };
        if !cluster.is_space && !cluster.is_newline && next > available + EPS && !at_start {
            if let Some((cursor, broken_ink)) = last_break {
                end = cursor;
                ink = broken_ink;
                break;
            }
            if emergency(shaped) {
                break;
            }
        }
        if !cluster.is_newline {
            progressed = true;
            if !cluster.is_space {
                ink = next;
                ascent = ascent.max(cluster.ascent);
                descent = descent.max(cluster.descent);
            }
        }
        end.cluster += 1;
        if cluster.is_newline {
            break;
        }
        if cluster_of(runs, &end).is_none() {
            let next_item = end.item + 1;
            if runs
                .get(next_item)
                .is_some_and(|run| !run.is_float && run.shaped.is_some())
            {
                end = Cursor {
                    item: next_item,
                    cluster: 0,
                };
            } else {
                break;
            }
        }
    }
    if !progressed && cluster_of(runs, &start).is_none() {
        return Fit {
            end: start,
            ink: 0.0,
            ascent: 0.0,
            height: 0.0,
            stuck: true,
        };
    }
    Fit {
        end,
        ink,
        ascent,
        height: ascent + descent,
        stuck: false,
    }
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

fn build_line(runs: &[Run], start: Cursor, fitted: &Fit, frame: &LineFrame<'_>) -> Fragment {
    let free = (frame.band.width - frame.indent - fitted.ink).max(0.0);
    let align = align_offset(frame.ctx.block.text_align, frame.ctx.block, free);
    let mut pen = frame.band.x + frame.indent + align;
    let baseline = frame.y + frame.ascent;
    let mut children = Vec::new();
    let mut cursor = Cursor {
        item: start.item,
        cluster: start.cluster,
    };
    while cursor.item < fitted.end.item
        || (cursor.item == fitted.end.item && cursor.cluster < fitted.end.cluster)
    {
        let Some(shaped) = runs.get(cursor.item).and_then(|run| run.shaped.as_ref()) else {
            break;
        };
        let stop = if cursor.item == fitted.end.item {
            fitted.end.cluster
        } else {
            shaped.clusters.len()
        };
        let (glyphs, advance) = paint_clusters(shaped, cursor.cluster, stop, pen, baseline);
        if !glyphs.is_empty() {
            children.push(text_fragment(pen, frame.y, advance, frame.height, glyphs));
        }
        pen += advance;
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
    line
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
