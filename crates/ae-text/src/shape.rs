#![forbid(unsafe_code)]

//! `HarfRust` shaping with per-grapheme fallback.
//!
//! Spec: CSS Fonts 4 §5.2 and §8 (fallback must not drop missing clusters);
//! UAX #29 grapheme boundaries; UAX #9 levels from [`crate::resolved_levels`].
//! A cluster the font does not cover stays in the output with `missing` set.
//! Its advance is the `.notdef` advance when the sentinel glyph has none.

use std::str::FromStr;

use harfrust::{Buffer, Direction, Language, Script, ShapeOptions, ShaperFont, shape};
use icu_properties::props::{EnumeratedProperty, NamedEnumeratedProperty, Script as IcuScript};

use crate::bidi::{BidiParams, resolved_levels};
use crate::error::TextError;
use crate::face::{Face, FontQuery, FontSet};
use crate::linebreak::{grapheme_boundaries, is_mandatory_break, line_break_opportunities};

const MISSING_GLYPH: u32 = u32::MAX;

/// One glyph after shaping. Offsets are y-up, in CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyph {
    /// Font glyph id, or [`u32::MAX`] when the character was not in the cmap.
    pub glyph_id: u32,
    /// UTF-8 byte index of the cluster in the original string.
    pub cluster: u32,
    /// Horizontal advance in CSS pixels.
    pub advance: f64,
    /// Horizontal offset from the pen, in CSS pixels.
    pub x_offset: f64,
    /// Vertical offset, positive upward, in CSS pixels.
    pub y_offset: f64,
    /// The font had no glyph for this character. The cluster was not deleted.
    pub missing: bool,
}

/// One grapheme cluster (or a ligature's continuation) in logical order.
///
/// The flags are independent facts (break permission, mandatory break, space,
/// missing glyph, newline), not states of one machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq)]
pub struct Cluster {
    /// Start byte in the original string.
    pub start: usize,
    /// End byte in the original string.
    pub end: usize,
    /// Resolved bidi level.
    pub level: u8,
    /// Index into the [`FontSet`] that shaped this cluster.
    pub face_index: usize,
    /// Glyphs in visual order inside the cluster. Empty for a ligature tail.
    pub glyphs: Vec<ShapedGlyph>,
    /// Advance in CSS pixels.
    pub advance: f64,
    /// Ascender in CSS pixels, positive.
    pub ascent: f64,
    /// Descender in CSS pixels, positive downward distance.
    pub descent: f64,
    /// `hhea`/`typo` line gap in CSS pixels.
    pub line_gap: f64,
    /// UAX #14 allows a break before this cluster.
    pub break_before: bool,
    /// LB4/LB5 or a preserved newline.
    pub mandatory_break: bool,
    /// The cluster is collapsible white space.
    pub is_space: bool,
    /// At least one glyph is missing from its face.
    pub missing: bool,
    /// U+000A / U+000D / U+2028 / U+2029. Layout does not draw these.
    pub is_newline: bool,
}

/// Shaped paragraph content in logical cluster order.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedText {
    /// Logical clusters covering `text`.
    pub clusters: Vec<Cluster>,
}

/// Shapes `text` with `query` against `fonts`.
///
/// # Errors
/// Returns [`TextError::Shape`] when no face is available, and
/// [`TextError::InvalidFont`] when a chosen face cannot be parsed.
pub fn shape_text(text: &str, query: &FontQuery, fonts: &FontSet) -> Result<ShapedText, TextError> {
    if fonts.is_empty() {
        return Err(TextError::Shape("font set is empty".to_owned()));
    }
    let params = BidiParams {
        base: query.direction,
        unicode_bidi: query.unicode_bidi,
    };
    let levels = resolved_levels(text, params);
    let level_of = |byte: usize| -> u8 {
        let chars_before = text[..byte].chars().count();
        levels.get(chars_before).copied().unwrap_or(0)
    };
    let boundaries = grapheme_boundaries(text);
    let opportunities = line_break_opportunities(text);
    let mut pieces = Vec::new();
    for pair in boundaries.windows(2) {
        let start = pair[0];
        let end = pair[1];
        let slice = &text[start..end];
        let (face_index, missing) = fonts
            .face_for_cluster(query, slice)
            .ok_or(TextError::Shape("font set is empty".to_owned()))?;
        let level = level_of(start);
        let script = script_for(slice, pieces.last().and_then(|piece: &Piece| piece.script));
        pieces.push(Piece {
            start,
            end,
            level,
            face_index,
            script,
            missing_face: missing,
        });
    }
    let mut clusters = Vec::new();
    let mut index = 0;
    while index < pieces.len() {
        let end = run_end(&pieces, index);
        shape_piece_run(
            text,
            query,
            fonts,
            &pieces[index..end],
            &opportunities,
            &mut clusters,
        )?;
        index = end;
    }
    Ok(ShapedText { clusters })
}

struct Piece {
    start: usize,
    end: usize,
    level: u8,
    face_index: usize,
    script: Option<Script>,
    missing_face: bool,
}

fn run_end(pieces: &[Piece], start: usize) -> usize {
    let first = &pieces[start];
    let mut end = start + 1;
    while end < pieces.len() {
        let piece = &pieces[end];
        if piece.face_index != first.face_index
            || piece.level != first.level
            || piece.script != first.script
        {
            break;
        }
        end += 1;
    }
    end
}

fn shape_piece_run(
    text: &str,
    query: &FontQuery,
    fonts: &FontSet,
    pieces: &[Piece],
    opportunities: &[usize],
    out: &mut Vec<Cluster>,
) -> Result<(), TextError> {
    let Some(first) = pieces.first() else {
        return Ok(());
    };
    let face = fonts.get(first.face_index).ok_or(TextError::InvalidFont)?;
    let run_text = &text[first.start..pieces.last().map_or(first.end, |piece| piece.end)];
    let glyphs = shape_font_run(
        run_text,
        face,
        query,
        first.level,
        first.script,
        first.start,
    )?;
    let (ascent, descent, line_gap) = pixel_metrics(face, query.size_px);
    let mut glyph_index = 0;
    for (offset, piece) in pieces.iter().enumerate() {
        let slice = &text[piece.start..piece.end];
        let newline = slice.chars().all(is_newline_char) && !slice.is_empty();
        let mut owned = Vec::new();
        while glyph_index < glyphs.len() {
            let cluster = usize::try_from(glyphs[glyph_index].cluster).unwrap_or(piece.start);
            if cluster >= piece.end {
                break;
            }
            if cluster >= piece.start || offset == 0 && cluster < piece.end {
                owned.push(glyphs[glyph_index].clone());
                glyph_index += 1;
            } else {
                break;
            }
        }
        let continuation = owned.is_empty() && !newline && offset > 0;
        let advance = if newline || continuation {
            0.0
        } else {
            owned.iter().map(|glyph| glyph.advance).sum()
        };
        let missing = piece.missing_face || owned.iter().any(|glyph| glyph.missing);
        out.push(Cluster {
            start: piece.start,
            end: piece.end,
            level: piece.level,
            face_index: piece.face_index,
            glyphs: if newline { Vec::new() } else { owned },
            advance,
            ascent,
            descent,
            line_gap,
            break_before: !continuation && opportunities.contains(&piece.start),
            mandatory_break: newline || is_mandatory_break(text, piece.start),
            is_space: !newline && slice.chars().all(is_space_char) && !slice.is_empty(),
            missing,
            is_newline: newline,
        });
    }
    Ok(())
}

fn shape_font_run(
    text: &str,
    face: &Face,
    query: &FontQuery,
    level: u8,
    script: Option<Script>,
    byte_offset: usize,
) -> Result<Vec<ShapedGlyph>, TextError> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let font = face.instantiate(&axis_vars(query));
    let mut shaper = ShaperFont::new(&font);
    shaper.set_scale(i32::from(font.units_per_em()));
    let mut buffer = Buffer::new();
    buffer.push_str(text);
    buffer.set_direction(if level.is_multiple_of(2) {
        Direction::LeftToRight
    } else {
        Direction::RightToLeft
    });
    buffer.set_script(script);
    if let Some(lang) = query
        .lang
        .as_deref()
        .and_then(|tag| Language::from_str(tag).ok())
    {
        buffer.set_language(Some(lang));
    }
    buffer.set_not_found_glyph(Some(MISSING_GLYPH));
    buffer.set_not_found_variation_selector_glyph(Some(MISSING_GLYPH));
    buffer.guess_segment_properties();
    shape(&shaper, &mut buffer, ShapeOptions::default())
        .map_err(|err| TextError::Shape(err.to_string()))?;
    let notdef = face.notdef_advance();
    let upem = f64::from(face.units_per_em().max(1));
    let scale = query.size_px / upem;
    let mut glyphs = Vec::new();
    for (info, pos) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
        let missing = info.glyph_id == MISSING_GLYPH;
        let mut units = f64::from(pos.x_advance);
        if missing && units.abs() <= f64::EPSILON {
            units = notdef;
        }
        let cluster = usize::try_from(info.cluster)
            .unwrap_or(0)
            .saturating_add(byte_offset);
        glyphs.push(ShapedGlyph {
            glyph_id: info.glyph_id,
            cluster: u32::try_from(cluster).unwrap_or(u32::MAX),
            advance: units * scale,
            x_offset: f64::from(pos.x_offset) * scale,
            y_offset: f64::from(pos.y_offset) * scale,
            missing,
        });
    }
    Ok(glyphs)
}

fn axis_vars(query: &FontQuery) -> Vec<(String, f32)> {
    let mut vars = query.variations.clone();
    if !vars.iter().any(|(tag, _)| tag.eq_ignore_ascii_case("wght")) {
        vars.push(("wght".to_owned(), f32::from(query.weight)));
    }
    vars
}

fn pixel_metrics(face: &Face, size_px: f64) -> (f64, f64, f64) {
    let (ascent, descent, gap) = face.line_box();
    (
        face.scale_px(ascent, size_px),
        face.scale_px(descent.abs(), size_px),
        face.scale_px(gap, size_px),
    )
}

fn script_for(slice: &str, previous: Option<Script>) -> Option<Script> {
    let mut script = previous;
    for ch in slice.chars() {
        let name = IcuScript::for_char(ch).short_name();
        if name == "Zyyy" || name == "Zinh" {
            continue;
        }
        if let Ok(parsed) = Script::from_str(name) {
            script = Some(parsed);
            break;
        }
    }
    script
}

fn is_newline_char(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_space_char(ch: char) -> bool {
    ch.is_whitespace() && !is_newline_char(ch)
}
