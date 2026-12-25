#![forbid(unsafe_code)]

//! `HarfRust` shaping with per-grapheme fallback.
//!
//! Spec: CSS Fonts 4 §5.2 and §8 (fallback must not drop missing clusters);
//! CSS Fonts 4 §6.3–§6.5 (`font-variant-ligatures` and `font-feature-settings`
//! map to the `liga`, `clig`, `dlig`, `calt`, `kern`, and `locl` features);
//! CSS Fonts 4 §7.2 and §8.2 (`font-variation-settings` and the axes the
//! high-level properties imply are applied to the shaping instance, and `MVAR`
//! moves the line metrics of that instance); UAX #29 grapheme boundaries;
//! UAX #44 general categories (a combining mark attaches to its base with zero
//! advance); UAX #9 levels from [`crate::resolved_levels`].
//!
//! A cluster the font does not cover stays in the output with `missing` set.
//! Its advance is the `.notdef` advance when the sentinel glyph has none, except
//! for a combining mark, which keeps zero advance so it does not open a gap
//! after its base.
//!
//! Glyphs are assigned to the cluster whose byte range contains the glyph's
//! reported cluster index, not by output position. `HarfRust` emits a
//! right-to-left run in visual order, and a ligature glyph carries the cluster
//! of its first component, so positional assignment would drop RTL glyphs and
//! attach ligature glyphs to the wrong grapheme.
//!
//! Vertical text metrics follow CSS Writing Modes 4 §5.1 (`text-orientation`),
//! §5.1.1 (upright typesetting uses vertical metrics, sideways typesetting uses
//! horizontal metrics), §5.1.2 and UAX #50 (per-character orientation), and
//! §4.2 (central and alphabetic baselines).
//!
//! A multi-scalar emoji sequence (ZWJ sequence, flag, modifier, keycap, tag, or
//! variation sequence) is one grapheme, so it is one [`Cluster`] and one
//! fallback decision (UTS #51; UAX #29 GB9/GB11/GB12/GB13). Default-ignorable
//! scalars inside the cluster are invisible: they never decide font coverage
//! and their missing-glyph sentinels are dropped, so a variation selector the
//! face does not map does not turn a rendered base into a missing cluster.

use crate::glyphs::ClusterGlyphs;
use std::str::FromStr;

use harfrust::{
    Buffer, BufferFlags, ClusterLevel, Direction, Feature, Language, Script, ShapeOptions,
    ShaperFont, Tag, shape,
};
use icu_properties::props::{
    DefaultIgnorableCodePoint, Emoji, EmojiPresentation, EnumeratedProperty, GeneralCategory,
    NamedEnumeratedProperty, Script as IcuScript, VerticalOrientation,
};
use icu_properties::{CodePointMapData, CodePointSetData};
use skrifa::GlyphId;

use crate::bidi::{BidiParams, resolved_levels};
use crate::error::TextError;
use crate::face::{Face, FontQuery, FontSet, Variation};
use crate::linebreak::{grapheme_clusters, is_mandatory_break, line_break_opportunities};
use crate::tuning::{
    FeatureSettings, FontVariantEmoji, RunTuning, SYNTHETIC_SMALL_CAP_SCALE, SyntheticCaps,
};

const MISSING_GLYPH: u32 = u32::MAX;

/// OpenType feature switches for one shaping call.
///
/// Spec: CSS Fonts 4 §6.3 `font-variant-ligatures` (`liga`, `clig`, `dlig`),
/// §6.5 `font-feature-settings` (`calt`, `kern`), and §6.5 `locl` for the
/// element language. Script-required features (`rlig` for Arabic, `akhn` for
/// Devanagari, `init`/`medi`/`fina`, and so on) are staged by `HarfRust`'s script
/// shaper and cannot be switched off here.
#[allow(clippy::struct_excessive_bools)] // Independent CSS switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeFeatures {
    /// Standard ligatures, `liga`.
    pub ligatures: bool,
    /// Contextual ligatures, `clig`.
    pub contextual_ligatures: bool,
    /// Discretionary ligatures, `dlig`. Off by default, as in CSS.
    pub discretionary_ligatures: bool,
    /// Contextual alternates, `calt`.
    pub contextual_alternates: bool,
    /// Pair kerning, `kern`.
    pub kerning: bool,
    /// Language-specific forms, `locl`.
    pub localized_forms: bool,
}

impl Default for ShapeFeatures {
    fn default() -> Self {
        Self {
            ligatures: true,
            contextual_ligatures: true,
            discretionary_ligatures: false,
            contextual_alternates: true,
            kerning: true,
            localized_forms: true,
        }
    }
}

impl ShapeFeatures {
    /// Every switch on, including discretionary ligatures.
    #[must_use]
    pub fn all() -> Self {
        Self {
            ligatures: true,
            contextual_ligatures: true,
            discretionary_ligatures: true,
            contextual_alternates: true,
            kerning: true,
            localized_forms: true,
        }
    }

    /// OpenType settings for the switches that differ from the defaults, so a
    /// default request adds none.
    fn settings(self) -> FeatureSettings {
        [
            (*b"liga", self.ligatures, true),
            (*b"clig", self.contextual_ligatures, true),
            (*b"calt", self.contextual_alternates, true),
            (*b"dlig", self.discretionary_ligatures, false),
            (*b"kern", self.kerning, true),
            (*b"locl", self.localized_forms, true),
        ]
        .into_iter()
        .filter(|(_, enabled, default_on)| enabled != default_on)
        .map(|(tag, enabled, _)| (tag, u32::from(enabled)))
        .collect()
    }
}

/// ISO 15924 script tag of a shaping run, such as `Latn` or `Arab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptTag([u8; 4]);

impl ScriptTag {
    /// The four tag bytes.
    #[must_use]
    pub const fn as_bytes(self) -> [u8; 4] {
        self.0
    }

    /// The tag as text, or `Zzzz` when the bytes are not ASCII.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("Zzzz")
    }

    fn from_script(script: Script) -> Self {
        Self(script.tag().to_be_bytes())
    }
}

impl std::fmt::Display for ScriptTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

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
    /// The glyph draws a combining mark (general category Mn or Me).
    ///
    /// A mark does not take the `.notdef` advance when the font is missing it,
    /// and it carries its `GPOS` placement in the offsets above.
    pub mark: bool,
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
    pub glyphs: ClusterGlyphs,
    /// Advance in CSS pixels.
    pub advance: f64,
    /// Used size of this cluster's glyphs over the requested font size. It
    /// differs from `1.0` under `font-size-adjust`, `size-adjust`, and
    /// synthesized small capitals, subscripts, or superscripts.
    pub size_scale: f64,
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
    /// Glyphs that draw a combining mark (Mn/Me), already placed by `GPOS`.
    pub mark_count: usize,
    /// First cluster of a ligature: the following `ligature_continuation`
    /// clusters were absorbed into a glyph in this cluster.
    pub ligature_start: bool,
    /// This grapheme was absorbed into a ligature glyph in an earlier cluster.
    /// Such a cluster has no glyphs and no advance of its own.
    pub ligature_continuation: bool,
    /// The cluster is a multi-scalar emoji sequence: an emoji ZWJ sequence,
    /// regional-indicator flag, emoji modifier sequence, keycap, tag sequence,
    /// or variation sequence (UTS #51; UAX #29 GB9/GB11/GB12/GB13).
    pub emoji_sequence: bool,
    /// Script of the shaping run that produced this cluster.
    pub script: Option<ScriptTag>,
}

/// Shaped paragraph content in logical cluster order.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedText {
    /// The paragraph text the clusters cover, in logical order.
    pub text: String,
    /// Used font size in CSS pixels.
    pub size_px: f64,
    /// Logical clusters covering `text`.
    pub clusters: Vec<Cluster>,
}

/// A CSS `text-orientation` value, used when resolving vertical text metrics.
///
/// Spec: CSS Writing Modes 4 §5.1. The property only has an effect in vertical
/// typographic modes, so it is consulted only by
/// [`ShapedText::vertical_metrics`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TextOrientation {
    /// Vertical scripts stay upright while horizontal-only scripts are rotated
    /// 90° clockwise. This is the initial value.
    #[default]
    Mixed,
    /// Every typographic character unit is typeset upright, in its standard
    /// horizontal orientation.
    Upright,
    /// Every typographic character unit is rotated 90° clockwise, as if a
    /// horizontal layout were turned on its side.
    Sideways,
}

impl TextOrientation {
    /// Parses a CSS `text-orientation` keyword.
    ///
    /// `sideways-right` is accepted as a legacy alias for `sideways`, as
    /// CSS Writing Modes 4 §5.1 permits. The match is ASCII case-insensitive.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("mixed") {
            Some(Self::Mixed)
        } else if value.eq_ignore_ascii_case("upright") {
            Some(Self::Upright)
        } else if value.eq_ignore_ascii_case("sideways")
            || value.eq_ignore_ascii_case("sideways-right")
        {
            Some(Self::Sideways)
        } else {
            None
        }
    }

    /// The canonical CSS keyword.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Upright => "upright",
            Self::Sideways => "sideways",
        }
    }
}

/// The resolved orientation of one typographic character unit in vertical text.
///
/// Spec: CSS Writing Modes 4 §5.1.1: an upright unit keeps its standard
/// orientation and is placed with vertical metrics; a sideways unit is rotated
/// 90° clockwise and keeps its horizontal metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlyphOrientation {
    /// The glyph is typeset as-is, stacked down the line.
    Upright,
    /// The glyph run is rotated 90° clockwise.
    Sideways,
}

impl GlyphOrientation {
    /// Whether the glyph is typeset upright.
    #[must_use]
    pub const fn is_upright(self) -> bool {
        matches!(self, Self::Upright)
    }
}

/// Resolves the orientation of `ch` in a vertical writing mode.
///
/// Spec: CSS Writing Modes 4 §5.1 (`upright` and `sideways` force every
/// character) and §5.1.2 (under `mixed`, the orientation comes from the UAX #50
/// `Vertical_Orientation` property: `U`, `Tu`, and `Tr` upright, `R` sideways).
#[must_use]
pub fn glyph_orientation(ch: char, text_orientation: TextOrientation) -> GlyphOrientation {
    match text_orientation {
        TextOrientation::Upright => GlyphOrientation::Upright,
        TextOrientation::Mixed if upright_in_mixed(ch) => GlyphOrientation::Upright,
        TextOrientation::Sideways | TextOrientation::Mixed => GlyphOrientation::Sideways,
    }
}

/// The `Vertical_Orientation` classification used by `mixed` typesetting.
fn upright_in_mixed(ch: char) -> bool {
    let orientation = CodePointMapData::<VerticalOrientation>::new().get(ch);
    orientation == VerticalOrientation::Upright
        || orientation == VerticalOrientation::TransformedUpright
        || orientation == VerticalOrientation::TransformedRotated
}

/// Metrics for one cluster placed on a vertical line.
///
/// Spec: CSS Writing Modes 4 §5.1.1 and §4.2. Sideways clusters are composed
/// with horizontal metrics, so their vertical advance is the shaped horizontal
/// advance and their line width is the horizontal content box. Upright clusters
/// need vertical metrics; this crate synthesizes them as a one-em square per
/// character, which §5.1.1 permits ("The UA must synthesize vertical font
/// metrics for fonts that lack them").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalCluster {
    /// Index of the source cluster in [`ShapedText::clusters`].
    pub index: usize,
    /// Resolved orientation of the cluster.
    pub orientation: GlyphOrientation,
    /// Advance in the inline base direction, in CSS pixels. Zero for clusters
    /// that shaped to no advance, such as a newline, a ligature continuation,
    /// or a default-ignorable character.
    pub advance: f64,
    /// Width across the line, in CSS pixels, from the line-under (line-left)
    /// edge to the line-over (line-right) edge. Zero when the cluster has no
    /// advance.
    pub width: f64,
    /// Distance from the line-under (line-left) edge to the dominant baseline,
    /// in CSS pixels. Spec: CSS Writing Modes 4 §4.2; the central baseline is
    /// used for upright typesetting and the alphabetic baseline for sideways
    /// typesetting.
    pub baseline_offset: f64,
}

/// Vertical metrics for a whole shaped paragraph.
///
/// The clusters are parallel to [`ShapedText::clusters`]: same length, same
/// order, and [`VerticalCluster::index`] repeats the position. Distances are
/// magnitudes along the inline and line axes; mapping them to physical edges
/// for `vertical-rl` or `vertical-lr` (CSS Writing Modes 4 §3.2) is the
/// caller's job.
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalMetrics {
    /// Per-cluster vertical metrics in logical cluster order.
    pub clusters: Vec<VerticalCluster>,
}

impl VerticalMetrics {
    /// Number of clusters.
    #[must_use]
    pub fn len(&self) -> usize {
        self.clusters.len()
    }

    /// Whether the paragraph has no clusters.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.clusters.is_empty()
    }

    /// Iterates the clusters in logical order.
    pub fn iter(&self) -> std::slice::Iter<'_, VerticalCluster> {
        self.clusters.iter()
    }

    /// Total advance along the inline base direction, in CSS pixels.
    #[must_use]
    pub fn total_advance(&self) -> f64 {
        self.clusters.iter().map(|cluster| cluster.advance).sum()
    }

    /// Widest cluster across the line, in CSS pixels.
    #[must_use]
    pub fn line_extent(&self) -> f64 {
        self.clusters
            .iter()
            .map(|cluster| cluster.width)
            .fold(0.0, f64::max)
    }
}

impl<'a> IntoIterator for &'a VerticalMetrics {
    type Item = &'a VerticalCluster;
    type IntoIter = std::slice::Iter<'a, VerticalCluster>;

    fn into_iter(self) -> Self::IntoIter {
        self.clusters.iter()
    }
}

impl ShapedText {
    /// Resolves vertical metrics for every cluster.
    ///
    /// Spec: CSS Writing Modes 4 §5.1.1. In a vertical typographic mode each
    /// character is typeset either upright, with a synthesized one-em vertical
    /// advance and the central baseline halfway across the em box, or sideways,
    /// keeping the shaped horizontal advance and the rotated alphabetic
    /// baseline. The orientation comes from the first scalar of each cluster,
    /// which is its base character because clusters are graphemes.
    #[must_use]
    pub fn vertical_metrics(&self, text_orientation: TextOrientation) -> VerticalMetrics {
        let clusters = self
            .clusters
            .iter()
            .enumerate()
            .map(|(index, cluster)| {
                let slice = self
                    .text
                    .get(cluster.start..cluster.end)
                    .unwrap_or_default();
                let orientation = slice
                    .chars()
                    .next()
                    .map_or(GlyphOrientation::Sideways, |ch| {
                        glyph_orientation(ch, text_orientation)
                    });
                if cluster.advance.abs() <= f64::EPSILON {
                    return VerticalCluster {
                        index,
                        orientation,
                        advance: 0.0,
                        width: 0.0,
                        baseline_offset: 0.0,
                    };
                }
                let (advance, width, baseline_offset) = match orientation {
                    GlyphOrientation::Upright => (self.size_px, self.size_px, self.size_px / 2.0),
                    GlyphOrientation::Sideways => (
                        cluster.advance,
                        cluster.ascent + cluster.descent,
                        cluster.descent,
                    ),
                };
                VerticalCluster {
                    index,
                    orientation,
                    advance,
                    width,
                    baseline_offset,
                }
            })
            .collect();
        VerticalMetrics { clusters }
    }
}

/// Shapes `text` with the default [`ShapeFeatures`].
///
/// # Errors
/// Returns [`TextError::Shape`] when no face is available, and
/// [`TextError::InvalidFont`] when a chosen face cannot be parsed.
pub fn shape_text(text: &str, query: &FontQuery, fonts: &FontSet) -> Result<ShapedText, TextError> {
    shape_text_with(text, query, fonts, ShapeFeatures::default())
}

/// Shapes `text` with explicit OpenType feature switches.
///
/// # Errors
/// Returns [`TextError::Shape`] when no face is available, and
/// [`TextError::InvalidFont`] when a chosen face cannot be parsed.
pub fn shape_text_with(
    text: &str,
    query: &FontQuery,
    fonts: &FontSet,
    features: ShapeFeatures,
) -> Result<ShapedText, TextError> {
    shape_text_with_settings(text, query, fonts, &features.settings())
}

/// Shape using resolved OpenType tags and values, including numbered alternates.
/// Spec: CSS Fonts 4 §7.2. Feature ranges cover the entire style run.
///
/// # Errors
/// As for [`shape_text`].
pub fn shape_text_with_settings(
    text: &str,
    query: &FontQuery,
    fonts: &FontSet,
    settings: &FeatureSettings,
) -> Result<ShapedText, TextError> {
    if fonts.is_empty() {
        return Err(TextError::Shape("font set is empty".to_owned()));
    }
    let params = BidiParams {
        base: query.direction,
        unicode_bidi: query.unicode_bidi,
    };
    let levels = resolved_levels(text, params);
    let char_starts: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    let level_of = |byte: usize| -> u8 {
        let chars_before = char_starts.partition_point(|start| *start < byte);
        levels.get(chars_before).copied().unwrap_or(0)
    };
    let boundaries = grapheme_clusters(text);
    let opportunities = line_break_opportunities(text);
    let primary = fonts
        .match_family(query)
        .ok_or_else(|| TextError::Shape("font set is empty".to_owned()))?;
    let mut pieces = Vec::new();
    for cluster in &boundaries {
        let slice = &text[cluster.start..cluster.end];
        let (face_index, missing) = face_for_grapheme(fonts, primary, query, slice);
        let level = level_of(cluster.start);
        let script = script_for(slice, pieces.last().and_then(|piece: &Piece| piece.script));
        pieces.push(Piece {
            start: cluster.start,
            end: cluster.end,
            level,
            face_index,
            script,
            missing_face: missing,
            emoji_sequence: cluster.is_emoji_sequence(),
        });
    }
    // One cluster comes of each piece.
    let mut clusters = Vec::with_capacity(pieces.len());
    let mut index = 0;
    while index < pieces.len() {
        let end = run_end(&pieces, index);
        shape_piece_run(
            &ParagraphRun {
                text,
                query,
                fonts,
                opportunities: &opportunities,
                settings,
            },
            &pieces[index..end],
            &mut clusters,
        )?;
        index = end;
    }
    mark_ligatures(&mut clusters);
    Ok(ShapedText {
        text: text.to_owned(),
        size_px: query.size_px,
        clusters,
    })
}

/// What every run of one paragraph is shaped with.
struct ParagraphRun<'a> {
    text: &'a str,
    query: &'a FontQuery,
    fonts: &'a FontSet,
    opportunities: &'a [usize],
    settings: &'a FeatureSettings,
}

struct Piece {
    start: usize,
    end: usize,
    level: u8,
    face_index: usize,
    script: Option<Script>,
    missing_face: bool,
    emoji_sequence: bool,
}

/// Paragraph state that a shaping run inherits from its direction and script.
#[derive(Debug, Clone, Copy)]
struct RunStyle {
    level: u8,
    script: Option<Script>,
    preserve_ignorables: bool,
}

/// Fallback face for one grapheme cluster.
///
/// A variation selector or other default-ignorable scalar draws nothing on its
/// own. A face that covers the visible base therefore owns the cluster even
/// when it has no variation-sequence table entry, so the cluster is probed
/// again without those scalars before an unrelated face is chosen. The
/// original slice is still what gets shaped, so a face with the variation
/// entry keeps using it.
fn face_for_grapheme(
    fonts: &FontSet,
    primary: usize,
    query: &FontQuery,
    slice: &str,
) -> (usize, bool) {
    // Spec: CSS Fonts 4 §6.13 and §5.3 — the property matches the character as
    // if a presentation selector followed it, which picks among faces only.
    if let Some(selector) = presentation_selector(slice, query.tuning.emoji) {
        let probe = format!("{slice}{selector}");
        let (face_index, missing) = fonts.face_for_cluster_with_primary(primary, query, &probe);
        if !missing {
            return (face_index, false);
        }
    }
    if fonts.face_covers(primary, slice) {
        return (primary, false);
    }
    let (face_index, missing) = fonts.face_for_cluster_with_primary(primary, query, slice);
    if !missing {
        return (face_index, false);
    }
    let Some(probe) = ignorable_stripped(slice) else {
        return (face_index, true);
    };
    let (probe_face, probe_missing) = fonts.face_for_cluster_with_primary(primary, query, &probe);
    if probe_missing {
        (face_index, true)
    } else {
        (probe_face, false)
    }
}

/// The variation selector `font-variant-emoji` implies after `slice`, when it
/// is one emoji character without a selector of its own.
///
/// Spec: CSS Fonts 4 §6.13.
fn presentation_selector(slice: &str, emoji: FontVariantEmoji) -> Option<char> {
    const TEXT: char = '\u{FE0E}';
    const EMOJI: char = '\u{FE0F}';
    if emoji == FontVariantEmoji::Normal {
        return None;
    }
    let mut chars = slice.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if !CodePointSetData::new::<Emoji>().contains(ch) {
        return None;
    }
    match emoji {
        FontVariantEmoji::Normal => None,
        FontVariantEmoji::Text => Some(TEXT),
        FontVariantEmoji::Emoji => Some(EMOJI),
        FontVariantEmoji::Unicode => Some(
            if CodePointSetData::new::<EmojiPresentation>().contains(ch) {
                EMOJI
            } else {
                TEXT
            },
        ),
    }
}

/// `slice` without its default-ignorable scalars, or `None` when it has none.
fn ignorable_stripped(slice: &str) -> Option<String> {
    let mut stripped = String::with_capacity(slice.len());
    let mut dropped = false;
    for ch in slice.chars() {
        if is_ignorable_char(ch) {
            dropped = true;
        } else {
            stripped.push(ch);
        }
    }
    dropped.then_some(stripped)
}

/// One face at one design-axis location: the instance shaping and metrics read.
#[derive(Clone, Copy)]
struct Instance<'a> {
    face: &'a Face,
    variations: &'a [Variation],
}

fn run_end(pieces: &[Piece], start: usize) -> usize {
    let first = &pieces[start];
    let mut end = start + 1;
    while end < pieces.len() {
        let piece = &pieces[end];
        if piece.face_index != first.face_index
            || piece.level != first.level
            || shaping_script(piece.script) != shaping_script(first.script)
        {
            break;
        }
        end += 1;
    }
    end
}

/// The script whose OpenType rules shape `script`. Hiragana and Katakana share
/// the `kana` script tag, so pairs across the two still kern.
fn shaping_script(script: Option<Script>) -> Option<Script> {
    if script == Some(Script::HIRAGANA) {
        Some(Script::KATAKANA)
    } else {
        script
    }
}

/// Shapes pieces of one face, level, and script, splitting them where
/// synthesized small capitals start and end.
fn shape_piece_run(
    run: &ParagraphRun<'_>,
    pieces: &[Piece],
    out: &mut Vec<Cluster>,
) -> Result<(), TextError> {
    let Some(first) = pieces.first() else {
        return Ok(());
    };
    let face = run
        .fonts
        .get(first.face_index)
        .ok_or(TextError::InvalidFont)?;
    let tuning = RunTuning::resolve(run.fonts, face, run.query, first.script, run.settings);
    let mut rest = pieces;
    while let Some(piece) = rest.first() {
        let small = is_synthetic_small_cap(run.text, piece, tuning.caps);
        let len = rest
            .iter()
            .position(|piece| is_synthetic_small_cap(run.text, piece, tuning.caps) != small)
            .unwrap_or(rest.len());
        let (segment, tail) = rest.split_at(len);
        shape_segment(run, face, segment, &tuning, small, out)?;
        rest = tail;
    }
    Ok(())
}

/// Whether `piece` is drawn as a scaled-down capital.
///
/// Spec: CSS Fonts 4 §6.6. Only characters whose case mapping changes them are
/// scaled, except that `all-small-caps` also scales capitals.
fn is_synthetic_small_cap(text: &str, piece: &Piece, caps: SyntheticCaps) -> bool {
    let first = text[piece.start..piece.end].chars().next();
    let lower = first.is_some_and(|ch| ch.is_lowercase() && !ch.to_uppercase().eq([ch]));
    let upper = first.is_some_and(char::is_uppercase);
    match caps {
        SyntheticCaps::None => false,
        SyntheticCaps::Lower => lower,
        SyntheticCaps::Upper => upper,
        SyntheticCaps::All => lower || upper,
    }
}

/// The characters one segment feeds the shaper, with the paragraph byte each
/// shaper byte came from when they differ from the source text.
struct ShaperText<'a> {
    text: std::borrow::Cow<'a, str>,
    /// `(shaper byte, paragraph byte)` at every piece start, ascending. Empty
    /// when shaper bytes are paragraph bytes less the segment start.
    origins: Vec<(usize, usize)>,
    start: usize,
}

impl<'a> ShaperText<'a> {
    fn new(text: &'a str, pieces: &[Piece], uppercase: bool) -> Self {
        let start = pieces.first().map_or(0, |piece| piece.start);
        let end = pieces.last().map_or(start, |piece| piece.end);
        if !uppercase {
            return Self {
                text: std::borrow::Cow::Borrowed(&text[start..end]),
                origins: Vec::new(),
                start,
            };
        }
        let mut mapped = String::with_capacity(end - start);
        let mut origins = Vec::with_capacity(pieces.len());
        for piece in pieces {
            origins.push((mapped.len(), piece.start));
            mapped.extend(
                text[piece.start..piece.end]
                    .chars()
                    .flat_map(char::to_uppercase),
            );
        }
        Self {
            text: std::borrow::Cow::Owned(mapped),
            origins,
            start,
        }
    }

    /// The paragraph byte of the grapheme that produced shaper byte `index`.
    fn origin(&self, index: usize) -> usize {
        if self.origins.is_empty() {
            return index.saturating_add(self.start);
        }
        let after = self.origins.partition_point(|(shaper, _)| *shaper <= index);
        self.origins
            .get(after.saturating_sub(1))
            .map_or(self.start, |(_, source)| *source)
    }
}

/// Used sizes of one segment, in CSS pixels.
struct SegmentSize {
    /// The face's size after `font-size-adjust` or `size-adjust`; the line box
    /// is measured at this size.
    face: f64,
    /// The size glyphs are drawn at, smaller for synthesized capitals or scripts.
    glyph: f64,
    /// Upward shift of a synthesized subscript or superscript.
    shift: f64,
}

impl SegmentSize {
    fn new(run: &ParagraphRun<'_>, face_index: usize, tuning: &RunTuning, small: bool) -> Self {
        let face = run.query.size_px * run.fonts.size_scale(face_index, run.query);
        let caps = if small {
            SYNTHETIC_SMALL_CAP_SCALE
        } else {
            1.0
        };
        let (script, raise) = tuning.script.unwrap_or((1.0, 0.0));
        Self {
            face,
            glyph: face * caps * script,
            shift: face * raise,
        }
    }
}

fn shape_segment(
    run: &ParagraphRun<'_>,
    face: &Face,
    pieces: &[Piece],
    tuning: &RunTuning,
    small: bool,
    out: &mut Vec<Cluster>,
) -> Result<(), TextError> {
    let Some(first) = pieces.first() else {
        return Ok(());
    };
    let text = run.text;
    let size = SegmentSize::new(run, first.face_index, tuning, small);
    let sized = FontQuery {
        size_px: size.glyph,
        ..run.query.clone()
    };
    let variations = face.resolve_variations(&sized);
    let instance = Instance {
        face,
        variations: &variations,
    };
    // A default ignorable inside an emoji sequence must reach `GSUB`: a ZWJ is
    // a ligature component of an emoji ZWJ sequence and a VS16 selects an
    // emoji presentation variant (UTS #51 §1.4.4, §2.4). `HarfRust` otherwise
    // hides default ignorables before matching, which turns the ZWJ into a
    // space glyph and prevents the sequence from ligating.
    let preserve_ignorables = pieces.iter().any(|piece| piece.emoji_sequence);
    let features: Vec<Feature> = tuning
        .features
        .iter()
        .map(|(tag, value)| Feature::new(Tag::new(tag), *value, ..))
        .collect();
    let glyphs = shape_font_run(
        &ShaperText::new(text, pieces, small),
        instance,
        run.query,
        RunStyle {
            level: first.level,
            script: shaping_script(first.script),
            preserve_ignorables,
        },
        &size,
        &features,
    )?;
    let (ascent, descent, line_gap) = face.line_metrics_px(size.face, &variations);
    let size_scale = if run.query.size_px > 0.0 {
        size.glyph / run.query.size_px
    } else {
        1.0
    };
    let script = first.script.map(ScriptTag::from_script);
    let mut buckets = distribute_glyphs(glyphs, pieces);
    for (offset, piece) in pieces.iter().enumerate() {
        let slice = &text[piece.start..piece.end];
        let newline = slice.chars().all(is_newline_char) && !slice.is_empty();
        let owned = buckets
            .get_mut(offset)
            .map(std::mem::take)
            .unwrap_or_default();
        // An empty bucket is one of three things: a newline, a grapheme whose
        // glyphs were absorbed by a preceding ligature, or a grapheme made only
        // of default-ignorable characters, which `HarfRust` may drop.
        let removed = owned.is_empty() && !newline && is_ignorable(slice);
        let continuation = owned.is_empty() && !newline && offset > 0 && !removed;
        let advance = if newline || continuation || removed {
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
            mark_count: owned.iter().filter(|glyph| glyph.mark).count(),
            glyphs: if newline { ClusterGlyphs::Empty } else { owned },
            advance,
            size_scale,
            ascent,
            descent,
            line_gap,
            break_before: !continuation && run.opportunities.binary_search(&piece.start).is_ok(),
            mandatory_break: newline || is_mandatory_break(text, piece.start),
            is_space: !newline && slice.chars().all(is_space_char) && !slice.is_empty(),
            missing,
            is_newline: newline,
            ligature_start: false,
            ligature_continuation: continuation,
            emoji_sequence: piece.emoji_sequence,
            script,
        });
    }
    Ok(())
}

/// Puts every glyph in the piece whose byte range contains its cluster.
///
/// The buckets keep `HarfRust`'s glyph order, which is visual. Ligature glyphs
/// carry the lowest component cluster, so the absorbed graphemes end up empty.
/// `glyphs` is consumed; every glyph lands in exactly one bucket.
fn distribute_glyphs(glyphs: Vec<ShapedGlyph>, pieces: &[Piece]) -> Vec<ClusterGlyphs> {
    let mut buckets = vec![ClusterGlyphs::Empty; pieces.len()];
    for glyph in glyphs {
        let cluster = usize::try_from(glyph.cluster).unwrap_or(0);
        let index = pieces
            .partition_point(|piece| piece.start <= cluster)
            .saturating_sub(1)
            .min(pieces.len().saturating_sub(1));
        if let Some(bucket) = buckets.get_mut(index) {
            bucket.push(glyph);
        }
    }
    buckets
}

/// Flags the first cluster of every ligature run.
fn mark_ligatures(clusters: &mut [Cluster]) {
    let mut start: Option<usize> = None;
    for index in 0..clusters.len() {
        if clusters[index].ligature_continuation {
            if let Some(first) = start {
                clusters[first].ligature_start = true;
            }
        } else {
            start = Some(index);
        }
    }
}

/// The language system shaping selects: `font-language-override`, then the
/// `@font-face` descriptor, then the content language.
///
/// Spec: CSS Fonts 4 §6.14 and §7.2 step 2. `HarfRust` spells an explicit
/// OpenType language tag as the private-use subtag `x-hbot-` plus its hex bytes.
fn shaping_language(face: &Face, query: &FontQuery) -> Option<Language> {
    if let Some(tag) = query
        .tuning
        .language_override
        .or_else(|| face.language_override())
    {
        let hex = u32::from_be_bytes(tag);
        return Language::from_str(&format!("x-hbot-{hex:08x}")).ok();
    }
    query
        .lang
        .as_deref()
        .and_then(|tag| Language::from_str(tag).ok())
}

/// Shaper positions per font unit.
const SHAPER_SUBUNITS: i32 = 64;

fn shape_font_run(
    source: &ShaperText<'_>,
    instance: Instance<'_>,
    query: &FontQuery,
    style: RunStyle,
    size: &SegmentSize,
    features: &[Feature],
) -> Result<Vec<ShapedGlyph>, TextError> {
    let text = source.text.as_ref();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let face = instance.face;
    let font = face.instantiate(instance.variations);
    let mut shaper = ShaperFont::new(&font);
    // Variation deltas are fractional. Shaping in subunits keeps them, so two
    // ways of naming one instance (`avar` version 2 or the axes it drives)
    // cannot differ by a whole font unit of rounding.
    shaper.set_scale(i32::from(font.units_per_em()) * SHAPER_SUBUNITS);
    let mut buffer = Buffer::new();
    buffer.push_str(text);
    if style.preserve_ignorables {
        buffer.set_flags(BufferFlags::PRESERVE_DEFAULT_IGNORABLES);
    }
    buffer.set_direction(if style.level.is_multiple_of(2) {
        Direction::LeftToRight
    } else {
        Direction::RightToLeft
    });
    buffer.set_script(style.script);
    if let Some(lang) = shaping_language(face, query) {
        buffer.set_language(Some(lang));
    }
    buffer.set_cluster_level(ClusterLevel::MonotoneCharacters);
    buffer.set_not_found_glyph(Some(MISSING_GLYPH));
    buffer.set_not_found_variation_selector_glyph(Some(MISSING_GLYPH));
    buffer.guess_segment_properties();
    shape(
        &shaper,
        &mut buffer,
        ShapeOptions::default().features(features),
    )
    .map_err(|err| TextError::Shape(err.to_string()))?;
    let subunits = f64::from(SHAPER_SUBUNITS);
    let notdef = f64::from(font.glyph_metrics().h_advance(GlyphId::NOTDEF)) * subunits;
    let upem = f64::from(face.units_per_em().max(1));
    let scale = size.glyph / (upem * subunits);
    let mut glyphs = Vec::new();
    for (info, pos) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
        let missing = info.glyph_id == MISSING_GLYPH;
        let char_index = usize::try_from(info.cluster).unwrap_or(0);
        let scalar = text.get(char_index..).and_then(|rest| rest.chars().next());
        // A variation selector, ZWJ, or other default-ignorable scalar has no
        // visible glyph. Its not-found sentinel is dropped rather than reported
        // as a missing cluster, and it never takes the `.notdef` advance.
        let ignorable = scalar.is_some_and(is_ignorable_char);
        if missing && ignorable {
            continue;
        }
        let mark = scalar.is_some_and(is_combining_mark);
        let mut units = f64::from(pos.x_advance);
        if missing && !mark && !ignorable && units.abs() <= f64::EPSILON {
            units = notdef;
        }
        let cluster = source.origin(char_index);
        glyphs.push(ShapedGlyph {
            glyph_id: info.glyph_id,
            cluster: u32::try_from(cluster).unwrap_or(u32::MAX),
            advance: units * scale,
            x_offset: f64::from(pos.x_offset) * scale,
            y_offset: f64::from(pos.y_offset) * scale + size.shift,
            missing,
            mark,
        });
    }
    Ok(glyphs)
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

/// Spec: CSS Text 3 §4.1 — collapsible white space characters (U+0020 SPACE
/// and U+0009 TAB), excluding segment breaks and U+00A0 NO-BREAK SPACE.
fn is_space_char(ch: char) -> bool {
    matches!(ch, ' ' | '\t')
}

/// Mn and Me attach to the preceding base and carry no advance of their own
/// (UAX #44; CSS Fonts 4 §8). Mc is a spacing mark and keeps its advance.
fn is_combining_mark(ch: char) -> bool {
    let category = GeneralCategory::for_char(ch);
    category == GeneralCategory::NonspacingMark || category == GeneralCategory::EnclosingMark
}

/// True when every scalar in `slice` is `Default_Ignorable_Code_Point` (UAX #44),
/// which `HarfRust` may remove from the glyph stream.
fn is_ignorable(slice: &str) -> bool {
    !slice.is_empty() && slice.chars().all(is_ignorable_char)
}

/// `Default_Ignorable_Code_Point` (UAX #44): variation selectors, ZWJ, tag
/// characters, and the other scalars whose glyph is invisible.
fn is_ignorable_char(ch: char) -> bool {
    CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(ch)
}

#[cfg(test)]
mod tests {
    //! Shaping edges: cluster order, mark attachment, ligatures, features, and
    //! script itemization, over the builtin face and a face assembled here with
    //! `GSUB`/`GPOS`/`GDEF`.

    use super::*;
    use crate::builtin::builtin_mono_font;
    use crate::face::builtin_face;

    // Glyph ids of Aux Mono: U+0020..=U+007E map to 1..=95 (`ch - 31`).
    const GLYPH_A: u16 = 34;
    const GLYPH_B: u16 = 35;
    const GLYPH_GRAVE: u16 = 65;
    const GLYPH_A_LOWER: u16 = 66;
    const GLYPH_F: u16 = 71;
    const GLYPH_I: u16 = 74;
    const GLYPH_X: u16 = 89;
    const GLYPH_Y: u16 = 90;

    /// Fixture table sizes fit `u16`; a saturated value makes the font
    /// unparsable instead of quietly producing a wrong table.
    fn fits(value: usize) -> u16 {
        u16::try_from(value).unwrap_or(u16::MAX)
    }

    fn query(size: f64) -> FontQuery {
        FontQuery {
            families: vec!["Aux Mono".to_owned()],
            size_px: size,
            ..FontQuery::default()
        }
    }

    fn fonts(bytes: &[u8]) -> Result<FontSet, String> {
        let face = Face::from_bytes(bytes, 0).map_err(|err| err.to_string())?;
        Ok(FontSet::new(vec![face]))
    }

    fn builtin() -> Result<FontSet, String> {
        fonts(&builtin_mono_font().map_err(|err| err.to_string())?)
    }

    fn shape(text: &str, fonts: &FontSet) -> Result<Vec<Cluster>, String> {
        Ok(shape_text(text, &query(20.0), fonts)
            .map_err(|err| err.to_string())?
            .clusters)
    }

    fn near(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() <= 0.01
    }

    // ----- SFNT assembly for the layout-feature face -----

    fn push_u16(out: &mut Vec<u8>, value: u16) {
        out.extend(value.to_be_bytes());
    }

    fn push_i16(out: &mut Vec<u8>, value: i16) {
        out.extend(value.to_be_bytes());
    }

    fn push_u32(out: &mut Vec<u8>, value: u32) {
        out.extend(value.to_be_bytes());
    }

    fn read_u16(bytes: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([bytes[at], bytes[at + 1]])
    }

    fn read_u32(bytes: &[u8], at: usize) -> u32 {
        u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    type Table = ([u8; 4], Vec<u8>);

    fn base_tables() -> Result<Vec<Table>, String> {
        let font = builtin_mono_font().map_err(|err| err.to_string())?;
        let count = usize::from(read_u16(&font, 4));
        let mut tables = Vec::new();
        for index in 0..count {
            let record = 12 + index * 16;
            let tag = [
                font[record],
                font[record + 1],
                font[record + 2],
                font[record + 3],
            ];
            let offset = read_u32(&font, record + 8) as usize;
            let length = read_u32(&font, record + 12) as usize;
            tables.push((tag, font[offset..offset + length].to_vec()));
        }
        Ok(tables)
    }

    fn assemble(tables: &[Table]) -> Vec<u8> {
        let mut sorted = tables.to_vec();
        sorted.sort_by_key(|(tag, _)| *tag);
        let count = sorted.len();
        let mut offsets = Vec::with_capacity(count);
        let mut cursor = 12 + count * 16;
        for (_, data) in &sorted {
            cursor = (cursor + 3) & !3;
            offsets.push(cursor);
            cursor += data.len();
        }
        let mut font = Vec::with_capacity(cursor);
        push_u32(&mut font, 0x0001_0000);
        push_u16(&mut font, fits(count));
        push_u16(&mut font, 0);
        push_u16(&mut font, 0);
        push_u16(&mut font, 0);
        for (index, (tag, data)) in sorted.iter().enumerate() {
            font.extend_from_slice(tag);
            // Skrifa does not verify table checksums; the directory keeps zeros.
            push_u32(&mut font, 0);
            push_u32(&mut font, fits(offsets[index]).into());
            push_u32(&mut font, fits(data.len()).into());
        }
        for (index, (_, data)) in sorted.iter().enumerate() {
            while font.len() < offsets[index] {
                font.push(0);
            }
            font.extend_from_slice(data);
        }
        font
    }

    fn coverage(glyph: u16) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 1);
        push_u16(&mut out, glyph);
        out
    }

    /// `LigatureSubst` format 1 for one first glyph and its ligature set.
    fn ligature_subst(first: u16, ligatures: &[(u16, u16)]) -> Vec<u8> {
        let entries: Vec<(&[u16], u16)> = ligatures
            .iter()
            .map(|(second, ligature)| (std::slice::from_ref(second), *ligature))
            .collect();
        ligature_set(first, &entries)
    }

    /// `LigatureSubst` for one first glyph and one multi-component sequence.
    fn ligature_subst_components(first: u16, components: &[u16], ligature: u16) -> Vec<u8> {
        ligature_set(first, &[(components, ligature)])
    }

    /// `LigatureSubst` format 1 covering `first`, with `(components, ligature)`
    /// entries whose components exclude the first glyph.
    fn ligature_set(first: u16, ligatures: &[(&[u16], u16)]) -> Vec<u8> {
        let mut set = Vec::new();
        push_u16(&mut set, fits(ligatures.len()));
        let bodies_start = 2 + 2 * ligatures.len();
        let mut bodies = Vec::new();
        for (components, ligature) in ligatures {
            push_u16(&mut set, fits(bodies_start + bodies.len()));
            push_u16(&mut bodies, *ligature);
            push_u16(&mut bodies, fits(components.len() + 1));
            for component in *components {
                push_u16(&mut bodies, *component);
            }
        }
        set.extend_from_slice(&bodies);

        let coverage = coverage(first);
        // substFormat, coverageOffset, ligatureSetCount, ligatureSetOffsets[1].
        let header = 6 + 2;
        let mut sub = Vec::new();
        push_u16(&mut sub, 1);
        push_u16(&mut sub, fits(header));
        push_u16(&mut sub, 1);
        push_u16(&mut sub, fits(header + coverage.len()));
        sub.extend_from_slice(&coverage);
        sub.extend_from_slice(&set);
        sub
    }

    fn lookup(lookup_type: u16, subtable: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, lookup_type);
        push_u16(&mut out, 0);
        push_u16(&mut out, 1);
        push_u16(&mut out, 8);
        out.extend_from_slice(subtable);
        out
    }

    /// `GSUB`/`GPOS` with one `latn` script whose default language system
    /// references every feature, each feature pointing at one lookup.
    fn layout_table(features: &[([u8; 4], u16)], lookups: &[Vec<u8>]) -> Vec<u8> {
        let mut lang_sys = Vec::new();
        push_u16(&mut lang_sys, 0);
        push_u16(&mut lang_sys, 0xFFFF);
        push_u16(&mut lang_sys, fits(features.len()));
        for index in 0..features.len() {
            push_u16(&mut lang_sys, fits(index));
        }

        let mut script = Vec::new();
        push_u16(&mut script, 4);
        push_u16(&mut script, 0);
        script.extend_from_slice(&lang_sys);

        let mut script_list = Vec::new();
        push_u16(&mut script_list, 1);
        script_list.extend_from_slice(b"latn");
        push_u16(&mut script_list, 8);
        script_list.extend_from_slice(&script);

        let records = 2 + 6 * features.len();
        let mut feature_list = Vec::new();
        push_u16(&mut feature_list, fits(features.len()));
        let mut feature_bodies = Vec::new();
        for (tag, lookup_index) in features {
            feature_list.extend_from_slice(tag);
            push_u16(&mut feature_list, fits(records + feature_bodies.len()));
            push_u16(&mut feature_bodies, 0);
            push_u16(&mut feature_bodies, 1);
            push_u16(&mut feature_bodies, *lookup_index);
        }
        feature_list.extend_from_slice(&feature_bodies);

        let lookup_bodies_start = 2 + 2 * lookups.len();
        let mut lookup_list = Vec::new();
        push_u16(&mut lookup_list, fits(lookups.len()));
        let mut lookup_bodies = Vec::new();
        for entry in lookups {
            push_u16(
                &mut lookup_list,
                fits(lookup_bodies_start + lookup_bodies.len()),
            );
            lookup_bodies.extend_from_slice(entry);
        }
        lookup_list.extend_from_slice(&lookup_bodies);

        let mut table = Vec::new();
        push_u16(&mut table, 1);
        push_u16(&mut table, 0);
        push_u16(&mut table, 10);
        push_u16(&mut table, fits(10 + script_list.len()));
        push_u16(
            &mut table,
            fits(10 + script_list.len() + feature_list.len()),
        );
        table.extend_from_slice(&script_list);
        table.extend_from_slice(&feature_list);
        table.extend_from_slice(&lookup_list);
        table
    }

    /// Mark-to-base subtable with one mark class and anchor format 1.
    fn mark_base_subst(
        mark: u16,
        base: u16,
        mark_anchor: (i16, i16),
        base_anchor: (i16, i16),
    ) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 12);
        push_u16(&mut out, 18);
        push_u16(&mut out, 1);
        push_u16(&mut out, 24);
        push_u16(&mut out, 36);
        out.extend_from_slice(&coverage(mark));
        out.extend_from_slice(&coverage(base));
        // MarkArray: one record whose anchor offset is relative to the array.
        push_u16(&mut out, 1);
        push_u16(&mut out, 0);
        push_u16(&mut out, 6);
        push_u16(&mut out, 1);
        push_i16(&mut out, mark_anchor.0);
        push_i16(&mut out, mark_anchor.1);
        // BaseArray: one base, one class, anchor offset relative to the array.
        push_u16(&mut out, 1);
        push_u16(&mut out, 4);
        push_u16(&mut out, 1);
        push_i16(&mut out, base_anchor.0);
        push_i16(&mut out, base_anchor.1);
        out
    }

    /// `GDEF` glyph classes from `(first, last, class)` ranges.
    fn gdef(classes: &[(u16, u16, u16)]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 0);
        push_u16(&mut out, 12);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 2);
        push_u16(&mut out, fits(classes.len()));
        for (first, last, class) in classes {
            push_u16(&mut out, *first);
            push_u16(&mut out, *last);
            push_u16(&mut out, *class);
        }
        out
    }

    /// Format 4 `cmap` that also maps U+0301 to the mark glyph.
    fn cmap_with_mark() -> Vec<u8> {
        let segments: [(u16, u16, i16); 3] = [
            (0x0020, 0x007E, -31),
            (
                0x0301,
                0x0301,
                i16::try_from(GLYPH_GRAVE).unwrap_or(0) - 0x0301,
            ),
            (0xFFFF, 0xFFFF, 1),
        ];
        let mut sub = Vec::new();
        push_u16(&mut sub, 4);
        push_u16(&mut sub, fits(16 + 8 * segments.len()));
        push_u16(&mut sub, 0);
        push_u16(&mut sub, fits(2 * segments.len()));
        push_u16(&mut sub, 4);
        push_u16(&mut sub, 1);
        push_u16(&mut sub, fits(2 * segments.len() - 4));
        for (_, end, _) in segments {
            push_u16(&mut sub, end);
        }
        push_u16(&mut sub, 0);
        for (start, _, _) in segments {
            push_u16(&mut sub, start);
        }
        for (_, _, delta) in segments {
            push_u16(&mut sub, u16::from_be_bytes(delta.to_be_bytes()));
        }
        for _ in segments {
            push_u16(&mut sub, 0);
        }
        let mut table = Vec::new();
        push_u16(&mut table, 0);
        push_u16(&mut table, 1);
        push_u16(&mut table, 3);
        push_u16(&mut table, 1);
        push_u32(&mut table, 12);
        table.extend_from_slice(&sub);
        table
    }

    /// Format 12 `cmap` (platform 3, encoding 10) mapping whole code point
    /// ranges, so supplementary-plane emoji share a face with ASCII.
    fn cmap_format12(ranges: &[(u32, u32, u16)]) -> Vec<u8> {
        let mut sub = Vec::new();
        push_u16(&mut sub, 12);
        push_u16(&mut sub, 0);
        push_u32(
            &mut sub,
            u32::try_from(16 + 12 * ranges.len()).unwrap_or(u32::MAX),
        );
        push_u32(&mut sub, 0);
        push_u32(&mut sub, u32::try_from(ranges.len()).unwrap_or(u32::MAX));
        for (start, end, glyph) in ranges {
            push_u32(&mut sub, *start);
            push_u32(&mut sub, *end);
            push_u32(&mut sub, u32::from(*glyph));
        }
        let mut table = Vec::new();
        push_u16(&mut table, 0);
        push_u16(&mut table, 1);
        push_u16(&mut table, 3);
        push_u16(&mut table, 10);
        push_u32(&mut table, 12);
        table.extend_from_slice(&sub);
        table
    }

    /// Aux Mono with supplementary emoji scalars and a `liga` lookup that turns
    /// `MAN ZWJ WOMAN` into one glyph. `with_ascii` keeps printable ASCII so a
    /// run can start with a Latin character and inherit the fixture's `latn`
    /// `GSUB` script.
    fn emoji_ligature_font(with_ascii: bool) -> Result<Vec<u8>, String> {
        let gsub = layout_table(
            &[(*b"liga", 0)],
            &[lookup(
                4,
                &ligature_subst_components(GLYPH_X, &[GLYPH_I, GLYPH_Y], GLYPH_B),
            )],
        );
        let mut ranges: Vec<(u32, u32, u16)> = vec![
            (0x200D, 0x200D, GLYPH_I),
            (0x1F468, 0x1F468, GLYPH_X),
            (0x1F469, 0x1F469, GLYPH_Y),
        ];
        if with_ascii {
            ranges.insert(0, (0x0020, 0x007E, 1));
        }
        ranges.sort_by_key(|(start, _, _)| *start);
        let mut tables = base_tables()?;
        tables.retain(|(tag, _)| tag != b"cmap");
        tables.push((*b"cmap", cmap_format12(&ranges)));
        tables.push((*b"GSUB", gsub));
        Ok(assemble(&tables))
    }

    /// Aux Mono plus `liga` (f+i), `dlig` (x+y), `mark` (U+0301 on `a`), and the
    /// glyph classes that make the mark attaching and zero-advance.
    fn layout_font() -> Result<Vec<u8>, String> {
        let gsub = layout_table(
            &[(*b"liga", 0), (*b"dlig", 1)],
            &[
                lookup(4, &ligature_subst(GLYPH_F, &[(GLYPH_I, GLYPH_A)])),
                lookup(4, &ligature_subst(GLYPH_X, &[(GLYPH_Y, GLYPH_B)])),
            ],
        );
        let gpos = layout_table(
            &[(*b"mark", 0)],
            &[lookup(
                4,
                &mark_base_subst(GLYPH_GRAVE, GLYPH_A_LOWER, (0, 0), (500, 700)),
            )],
        );
        let classes = gdef(&[
            (GLYPH_A, GLYPH_B, 1),
            (GLYPH_GRAVE, GLYPH_GRAVE, 3),
            (GLYPH_A_LOWER, GLYPH_A_LOWER, 1),
        ]);
        let mut tables = base_tables()?;
        tables.retain(|(tag, _)| tag != b"cmap");
        tables.push((*b"cmap", cmap_with_mark()));
        tables.push((*b"GSUB", gsub));
        tables.push((*b"GPOS", gpos));
        tables.push((*b"GDEF", classes));
        Ok(assemble(&tables))
    }

    // ----- variable-font assembly -----

    /// `F16Dot16` from a whole number.
    fn fixed(whole: i32) -> i32 {
        whole * 65536
    }

    /// `F2Dot14` for one of the three normalised region values: -1, 0, or 1.
    fn normalized(value: i16) -> i16 {
        value.saturating_mul(16384)
    }

    fn push_i32(out: &mut Vec<u8>, value: i32) {
        out.extend(value.to_be_bytes());
    }

    fn fits32(value: usize) -> u32 {
        u32::try_from(value).unwrap_or(u32::MAX)
    }

    /// `fvar` with whole-number axis ranges: `(tag, minimum, default, maximum)`.
    fn fvar_table(axes: &[([u8; 4], i32, i32, i32)]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 0);
        push_u16(&mut out, 16);
        push_u16(&mut out, 2);
        push_u16(&mut out, fits(axes.len()));
        push_u16(&mut out, 20);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        for (tag, minimum, default, maximum) in axes {
            out.extend_from_slice(tag);
            push_i32(&mut out, fixed(*minimum));
            push_i32(&mut out, fixed(*default));
            push_i32(&mut out, fixed(*maximum));
            push_u16(&mut out, 0);
            push_u16(&mut out, 256);
        }
        out
    }

    /// One format 1 `ItemVariationStore`. `regions` holds a `(start, peak, end)`
    /// triple in `F2Dot14` per axis, and `rows` one 16-bit delta per region for
    /// every item row.
    fn item_variation_store(regions: &[Vec<(i16, i16, i16)>], rows: &[Vec<i16>]) -> Vec<u8> {
        let axis_count = regions.first().map_or(0, Vec::len);
        let mut region_list = Vec::new();
        push_u16(&mut region_list, fits(axis_count));
        push_u16(&mut region_list, fits(regions.len()));
        for region in regions {
            for (start, peak, end) in region {
                push_i16(&mut region_list, *start);
                push_i16(&mut region_list, *peak);
                push_i16(&mut region_list, *end);
            }
        }
        let mut data = Vec::new();
        push_u16(&mut data, fits(rows.len()));
        // Every delta is a 16-bit word, so `wordDeltaCount` counts them all.
        push_u16(&mut data, fits(regions.len()));
        push_u16(&mut data, fits(regions.len()));
        for index in 0..regions.len() {
            push_u16(&mut data, fits(index));
        }
        for row in rows {
            for delta in row {
                push_i16(&mut data, *delta);
            }
        }
        // header: format, region list offset, item data count, one offset.
        let region_offset = 12;
        let data_offset = region_offset + region_list.len();
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u32(&mut out, fits32(region_offset));
        push_u16(&mut out, 1);
        push_u32(&mut out, fits32(data_offset));
        out.extend(region_list);
        out.extend(data);
        out
    }

    /// `HVAR` whose item variation store indexes glyphs directly.
    fn hvar_table(store: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 0);
        push_u32(&mut out, 20);
        push_u32(&mut out, 0);
        push_u32(&mut out, 0);
        push_u32(&mut out, 0);
        out.extend_from_slice(store);
        out
    }

    /// `MVAR` with one record, `hasc`, pointing at the first delta set.
    fn mvar_table(store: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u16(&mut out, 1);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 8);
        push_u16(&mut out, 1);
        push_u16(&mut out, 20);
        out.extend_from_slice(b"hasc");
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        out.extend_from_slice(store);
        out
    }

    /// Aux Mono with `wght` (100..900), `wdth` (50..200), and `opsz` (8..144)
    /// axes, `HVAR` advance deltas for `A` and `.notdef`, and an `MVAR` ascender
    /// delta, so a test can see one location reach both shaping and the line
    /// metrics.
    fn variable_font() -> Result<Vec<u8>, String> {
        // Each region runs from the axis default to its maximum.
        let to_max = (normalized(0), normalized(1), normalized(1));
        let none = (0, 0, 0);
        let regions = vec![
            vec![to_max, none, none],
            vec![none, to_max, none],
            vec![none, none, to_max],
        ];
        // At the maximum of an axis `A` gains 200 units of weight advance, 100 of
        // width advance, and 1000 of optical-size advance; `.notdef` gains 100 of
        // weight advance; no other glyph moves.
        let mut advances = Vec::new();
        for glyph in 0..crate::builtin::GLYPH_COUNT {
            advances.push(match glyph {
                GLYPH_A => vec![200, 100, 1000],
                0 => vec![100, 0, 0],
                _ => vec![0, 0, 0],
            });
        }
        let hvar = hvar_table(&item_variation_store(&regions, &advances));
        let mvar = mvar_table(&item_variation_store(&regions[..1], &[vec![200]]));
        let axes = [
            (*b"wght", 100, 400, 900),
            (*b"wdth", 50, 100, 200),
            (*b"opsz", 8, 14, 144),
        ];
        let mut tables = base_tables()?;
        tables.push((*b"fvar", fvar_table(&axes)));
        tables.push((*b"HVAR", hvar));
        tables.push((*b"MVAR", mvar));
        Ok(assemble(&tables))
    }

    fn weight_query(weight: u16, size: f64) -> FontQuery {
        FontQuery {
            weight,
            ..query(size)
        }
    }

    fn shape_with(text: &str, query: &FontQuery, fonts: &FontSet) -> Result<Vec<Cluster>, String> {
        Ok(shape_text(text, query, fonts)
            .map_err(|err| err.to_string())?
            .clusters)
    }

    // ----- clusters and fallback -----

    #[test]
    fn right_to_left_run_keeps_every_glyph() -> Result<(), String> {
        let clusters = shape("אב", &builtin()?)?;
        assert_eq!(clusters.len(), 2, "{clusters:?}");
        assert_eq!(clusters[0].start, 0);
        assert_eq!(clusters[1].start, 2);
        for cluster in &clusters {
            assert!(cluster.missing);
            assert_eq!(cluster.glyphs.len(), 1, "{cluster:?}");
            assert!(near(cluster.advance, 20.0), "{cluster:?}");
        }
        assert_eq!(clusters[0].glyphs[0].cluster, 0);
        assert_eq!(clusters[1].glyphs[0].cluster, 2);
        Ok(())
    }

    #[test]
    fn ligature_continuation_is_not_a_second_advance() -> Result<(), String> {
        let clusters = shape("fi", &fonts(&layout_font()?)?)?;
        assert_eq!(clusters.len(), 2, "{clusters:?}");
        assert_eq!(clusters[0].glyphs.len(), 1);
        assert_eq!(clusters[0].glyphs[0].glyph_id, u32::from(GLYPH_A));
        assert!(near(clusters[0].advance, 20.0));
        assert!(clusters[0].ligature_start);
        assert!(!clusters[0].ligature_continuation);
        assert!(clusters[1].ligature_continuation);
        assert!(!clusters[1].ligature_start);
        assert_eq!(clusters[1].glyphs.len(), 0);
        assert!(near(clusters[1].advance, 0.0));
        assert!(!clusters[1].missing);
        Ok(())
    }

    #[test]
    fn ligatures_can_be_disabled() -> Result<(), String> {
        let fonts = fonts(&layout_font()?)?;
        let clusters = shape_text_with(
            "fi",
            &query(20.0),
            &fonts,
            ShapeFeatures {
                ligatures: false,
                ..ShapeFeatures::default()
            },
        )
        .map_err(|err| err.to_string())?
        .clusters;
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].glyphs[0].glyph_id, u32::from(GLYPH_F));
        assert_eq!(clusters[1].glyphs[0].glyph_id, u32::from(GLYPH_I));
        assert!(near(clusters[0].advance + clusters[1].advance, 40.0));
        assert!(!clusters[0].ligature_start);
        Ok(())
    }

    #[test]
    fn discretionary_ligatures_are_opt_in() -> Result<(), String> {
        let fonts = fonts(&layout_font()?)?;
        let default = shape("xy", &fonts)?;
        assert_eq!(default.len(), 2);
        assert_eq!(default[0].glyphs[0].glyph_id, u32::from(GLYPH_X));
        let all = shape_text_with("xy", &query(20.0), &fonts, ShapeFeatures::all())
            .map_err(|err| err.to_string())?
            .clusters;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].glyphs.len(), 1);
        assert_eq!(all[0].glyphs[0].glyph_id, u32::from(GLYPH_B));
        assert!(all[0].ligature_start);
        assert!(all[1].ligature_continuation);
        Ok(())
    }

    #[test]
    fn explicit_settings_control_real_glyph_substitution() -> Result<(), String> {
        let fonts = fonts(&layout_font()?)?;
        let settings = std::collections::BTreeMap::from([(*b"dlig", 1), (*b"kern", 0)]);
        let run = shape_text_with_settings("xy", &query(20.0), &fonts, &settings)
            .map_err(|err| err.to_string())?;
        assert_eq!(run.clusters[0].glyphs[0].glyph_id, u32::from(GLYPH_B));
        assert!(run.clusters[1].ligature_continuation);
        Ok(())
    }

    #[test]
    fn feature_switches_follow_opentype_defaults() {
        assert!(ShapeFeatures::default().settings().is_empty());
        let tags: Vec<[u8; 4]> = ShapeFeatures {
            ligatures: false,
            discretionary_ligatures: true,
            kerning: false,
            ..ShapeFeatures::default()
        }
        .settings()
        .into_keys()
        .collect();
        assert_eq!(tags, vec![*b"dlig", *b"kern", *b"liga"]);
    }

    // ----- emoji grapheme clusters -----

    #[test]
    fn zwj_sequence_is_one_cluster_with_one_advance_per_visible_base() -> Result<(), String> {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let clusters = shape(&format!("a{family}b"), &builtin()?)?;
        assert_eq!(clusters.len(), 3, "{clusters:?}");
        assert!(!clusters[0].emoji_sequence);
        assert_eq!((clusters[0].start, clusters[0].end), (0, 1));
        let emoji = &clusters[1];
        assert_eq!((emoji.start, emoji.end), (1, 26));
        assert!(emoji.emoji_sequence);
        assert!(emoji.missing, "the builtin face has no emoji");
        // Four missing bases take one `.notdef` advance each; the three ZWJ
        // scalars are visible glyph id 1 in Aux Mono and carry no advance.
        assert_eq!(emoji.glyphs.iter().filter(|glyph| glyph.missing).count(), 4);
        assert!(near(emoji.advance, 80.0), "{emoji:?}");
        assert!(!clusters[2].emoji_sequence);
        assert_eq!((clusters[2].start, clusters[2].end), (26, 27));
        Ok(())
    }

    #[test]
    fn variation_selector_does_not_mark_a_covered_cluster_missing() -> Result<(), String> {
        for text in ["a\u{FE0F}", "a\u{FE0E}"] {
            let clusters = shape(text, &builtin()?)?;
            assert_eq!(clusters.len(), 1, "{text:?}");
            let cluster = &clusters[0];
            assert_eq!((cluster.start, cluster.end), (0, 4));
            assert!(!cluster.missing, "{cluster:?}");
            assert!(cluster.emoji_sequence);
            // The selector's not-found sentinel is invisible and dropped.
            assert_eq!(cluster.glyphs.len(), 1, "{cluster:?}");
            assert_eq!(cluster.glyphs[0].glyph_id, u32::from(GLYPH_A_LOWER));
            assert!(!cluster.glyphs[0].missing);
            assert!(near(cluster.advance, 20.0), "{cluster:?}");
        }
        Ok(())
    }

    #[test]
    fn variation_selector_keeps_the_requested_family() -> Result<(), String> {
        // An unlisted face that maps ASCII must not take the cluster merely
        // because the requested family has no variation-sequence entry.
        let backup_bytes = builtin_mono_font().map_err(|err| err.to_string())?;
        let backup = Face::from_bytes_named(&backup_bytes, 0, Some("Aux Backup".to_owned()))
            .map_err(|err| err.to_string())?;
        let fonts = FontSet::new(vec![builtin_face().map_err(|err| err.to_string())?, backup]);
        let query = FontQuery {
            families: vec!["Aux Mono".to_owned()],
            size_px: 20.0,
            ..FontQuery::default()
        };
        let clusters = shape_text("a\u{FE0F}", &query, &fonts)
            .map_err(|err| err.to_string())?
            .clusters;
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].face_index, 0);
        assert!(!clusters[0].missing);
        assert_eq!(clusters[0].glyphs.len(), 1);
        Ok(())
    }

    #[test]
    fn lone_variation_selector_is_an_invisible_cluster() -> Result<(), String> {
        let clusters = shape("\u{FE0F}", &builtin()?)?;
        assert_eq!(clusters.len(), 1);
        let cluster = &clusters[0];
        assert_eq!((cluster.start, cluster.end), (0, 3));
        assert!(cluster.emoji_sequence);
        assert!(!cluster.missing);
        assert_eq!(cluster.advance, 0.0);
        assert!(cluster.glyphs.is_empty(), "{cluster:?}");
        assert!(!cluster.ligature_continuation);
        Ok(())
    }

    #[test]
    fn zwj_ligature_lands_on_the_sequence_cluster() -> Result<(), String> {
        let fonts = fonts(&emoji_ligature_font(true)?)?;
        let clusters = shape("A\u{1F468}\u{200D}\u{1F469}b", &fonts)?;
        assert_eq!(clusters.len(), 3, "{clusters:?}");
        assert_eq!((clusters[1].start, clusters[1].end), (1, 12));
        let emoji = &clusters[1];
        assert!(emoji.emoji_sequence);
        assert_eq!(emoji.glyphs.len(), 1, "{emoji:?}");
        assert_eq!(emoji.glyphs[0].glyph_id, u32::from(GLYPH_B));
        // The ligature glyph's cluster is the first scalar of the sequence,
        // i.e. the start of the grapheme, not the following `b`.
        assert_eq!(emoji.glyphs[0].cluster, 1);
        assert!(!emoji.missing);
        assert!(!emoji.ligature_continuation);
        assert!(near(emoji.advance, 20.0), "{emoji:?}");
        assert_eq!((clusters[2].start, clusters[2].end), (12, 13));
        Ok(())
    }

    #[test]
    fn emoji_ligature_requires_the_zwj() -> Result<(), String> {
        let fonts = fonts(&emoji_ligature_font(true)?)?;
        let clusters = shape("A\u{1F468}\u{1F469}", &fonts)?;
        assert_eq!(clusters.len(), 3, "{clusters:?}");
        assert_eq!(clusters[1].glyphs[0].glyph_id, u32::from(GLYPH_X));
        assert_eq!(clusters[2].glyphs[0].glyph_id, u32::from(GLYPH_Y));
        assert!(!clusters[1].emoji_sequence);
        assert!(!clusters[2].emoji_sequence);
        Ok(())
    }

    #[test]
    fn emoji_zwj_sequence_picks_one_fallback_face() -> Result<(), String> {
        let builtin = builtin_face().map_err(|err| err.to_string())?;
        let emoji = Face::from_bytes_named(
            &emoji_ligature_font(false)?,
            0,
            Some("Aux Emoji".to_owned()),
        )
        .map_err(|err| err.to_string())?;
        let fonts = FontSet::new(vec![builtin, emoji]);
        let query = FontQuery {
            families: vec!["Missing".to_owned()],
            size_px: 20.0,
            ..FontQuery::default()
        };
        let clusters = shape_text("A\u{1F468}\u{200D}\u{1F469}", &query, &fonts)
            .map_err(|err| err.to_string())?
            .clusters;
        assert_eq!(clusters.len(), 2, "{clusters:?}");
        assert_eq!(clusters[0].face_index, 0);
        assert_eq!((clusters[0].start, clusters[0].end), (0, 1));
        // The whole ZWJ sequence takes the covering face, not one face per
        // scalar.
        assert_eq!(clusters[1].face_index, 1);
        assert!(clusters[1].emoji_sequence);
        assert!(!clusters[1].missing);
        assert_eq!(clusters[1].glyphs.len(), 1, "{:?}", clusters[1]);
        assert_eq!(clusters[1].glyphs[0].glyph_id, u32::from(GLYPH_B));
        Ok(())
    }

    // ----- mark attachment -----
    #[test]
    fn missing_mark_does_not_add_notdef_advance() -> Result<(), String> {
        let clusters = shape("a\u{0301}", &builtin()?)?;
        assert_eq!(clusters.len(), 1, "{clusters:?}");
        let cluster = &clusters[0];
        assert_eq!(cluster.start, 0);
        assert_eq!(cluster.end, 3);
        assert_eq!(cluster.glyphs.len(), 2, "{cluster:?}");
        assert_eq!(cluster.mark_count, 1);
        assert!(cluster.glyphs[1].mark);
        assert!(near(cluster.glyphs[1].advance, 0.0));
        assert!(near(cluster.advance, 20.0), "{cluster:?}");
        Ok(())
    }

    #[test]
    fn gpos_places_an_attached_mark_at_its_base_anchor() -> Result<(), String> {
        let clusters = shape("a\u{0301}", &fonts(&layout_font()?)?)?;
        assert_eq!(clusters.len(), 1, "{clusters:?}");
        let cluster = &clusters[0];
        assert_eq!(cluster.glyphs.len(), 2, "{cluster:?}");
        assert_eq!(cluster.mark_count, 1);
        let mark = &cluster.glyphs[1];
        assert!(mark.mark);
        assert!(!mark.missing);
        assert_eq!(mark.glyph_id, u32::from(GLYPH_GRAVE));
        // GPOS offsets are relative to the pen after the glyphs before the mark,
        // so the base anchor (500, 700) minus the base's 1000-unit advance gives
        // -500 units, and 700 units up, at 20px over a 1000-unit em.
        assert!(near(mark.x_offset, -10.0), "{mark:?}");
        assert!(near(mark.y_offset, 14.0), "{mark:?}");
        assert!(near(mark.advance, 0.0), "{mark:?}");
        assert!(near(cluster.advance, 20.0), "{cluster:?}");
        Ok(())
    }

    #[test]
    fn spacing_marks_are_not_combining_marks() {
        // U+093F Devanagari vowel sign i is Mc: it is a mark glyph but keeps its
        // own advance, so it must not be classified as an attaching mark.
        assert!(!is_combining_mark('\u{093F}'));
        assert!(is_combining_mark('\u{0301}'));
        assert!(is_combining_mark('\u{20DD}'));
        assert!(!is_combining_mark('a'));
    }

    // ----- zero-advance clusters -----

    #[test]
    fn invisible_cluster_is_not_a_ligature_tail() -> Result<(), String> {
        // U+00AD is Default_Ignorable_Code_Point: HarfRust keeps one invisible,
        // zero-advance glyph. That is not a ligature tail and must not mark the
        // preceding cluster as a ligature start.
        let clusters = shape("a\u{00AD}b", &builtin()?)?;
        assert_eq!(clusters.len(), 3, "{clusters:?}");
        assert_eq!(clusters[1].glyphs.len(), 1, "{clusters:?}");
        assert!(near(clusters[1].advance, 0.0));
        assert!(near(clusters[1].glyphs[0].advance, 0.0));
        assert!(!clusters[1].ligature_continuation);
        assert!(!clusters[0].ligature_start);
        assert!(!clusters[1].ligature_start);
        assert!(is_ignorable("\u{00AD}"));
        assert!(!is_ignorable("a"));
        Ok(())
    }

    // ----- script itemization -----

    #[test]
    fn script_tags_follow_the_run() -> Result<(), String> {
        let clusters = shape("A", &builtin()?)?;
        assert_eq!(
            clusters[0].script.as_ref().map(ScriptTag::as_str),
            Some("Latn")
        );
        let clusters = shape("あ", &builtin()?)?;
        assert_eq!(
            clusters[0].script.as_ref().map(ScriptTag::as_str),
            Some("Hira")
        );
        Ok(())
    }

    #[test]
    fn common_characters_inherit_the_preceding_script() -> Result<(), String> {
        let clusters = shape("ا1", &builtin()?)?;
        assert_eq!(clusters.len(), 2);
        assert_eq!(
            clusters[0].script.as_ref().map(ScriptTag::as_str),
            Some("Arab")
        );
        assert_eq!(
            clusters[1].script.as_ref().map(ScriptTag::as_str),
            Some("Arab")
        );
        let clusters = shape("1א", &builtin()?)?;
        assert_eq!(clusters[0].script, None);
        assert_eq!(
            clusters[1].script.as_ref().map(ScriptTag::as_str),
            Some("Hebr")
        );
        Ok(())
    }

    #[test]
    fn script_tag_renders_as_four_bytes() {
        let tag = ScriptTag(*b"Latn");
        assert_eq!(tag.as_str(), "Latn");
        assert_eq!(tag.as_bytes(), *b"Latn");
        assert_eq!(tag.to_string(), "Latn");
    }

    #[test]
    fn empty_font_set_is_an_error() {
        let empty = FontSet::new(Vec::new());
        assert!(matches!(
            shape_text("A", &query(20.0), &empty),
            Err(TextError::Shape(_))
        ));
    }

    #[test]
    fn builtin_face_is_available_to_the_module() {
        assert!(builtin_face().is_ok());
    }

    // ----- vertical metrics -----

    /// Aux Mono with glyph 34 (`A`) narrowed to half an em, so a vertical
    /// advance synthesized from the em box is distinguishable from the
    /// shaped horizontal advance.
    fn narrow_a_font() -> Result<Vec<u8>, String> {
        let mut tables = base_tables()?;
        let hmtx = tables
            .iter_mut()
            .find(|(tag, _)| tag == b"hmtx")
            .ok_or("missing hmtx")?;
        let at = usize::from(GLYPH_A) * 4;
        hmtx.1
            .get_mut(at..at + 2)
            .ok_or("short hmtx")?
            .copy_from_slice(&500u16.to_be_bytes());
        Ok(assemble(&tables))
    }

    fn vertical(text: &str, orientation: TextOrientation) -> Result<VerticalMetrics, String> {
        let shaped = shape_text(text, &query(20.0), &builtin()?).map_err(|err| err.to_string())?;
        Ok(shaped.vertical_metrics(orientation))
    }

    #[test]
    fn mixed_orientation_stands_cjk_up_and_lays_latin_sideways() -> Result<(), String> {
        let metrics = vertical("日A", TextOrientation::Mixed)?;
        assert_eq!(metrics.len(), 2, "{metrics:?}");
        let cjk = metrics.clusters[0];
        assert_eq!(cjk.index, 0);
        assert_eq!(cjk.orientation, GlyphOrientation::Upright);
        assert!(near(cjk.advance, 20.0), "{cjk:?}");
        assert!(near(cjk.width, 20.0), "{cjk:?}");
        assert!(near(cjk.baseline_offset, 10.0), "{cjk:?}");
        let latin = metrics.clusters[1];
        assert_eq!(latin.index, 1);
        assert_eq!(latin.orientation, GlyphOrientation::Sideways);
        // Sideways text keeps its horizontal advance across the line and its
        // ascent+descent across the line, with the alphabetic baseline.
        assert!(near(latin.advance, 20.0), "{latin:?}");
        assert!(near(latin.width, 20.0), "{latin:?}");
        assert!(near(latin.baseline_offset, 4.0), "{latin:?}");
        assert!(near(metrics.total_advance(), 40.0), "{metrics:?}");
        assert!(near(metrics.line_extent(), 20.0), "{metrics:?}");
        assert_eq!(metrics.iter().count(), 2);
        Ok(())
    }

    // ----- variable fonts -----

    #[test]
    fn variable_fixture_declares_axes() -> Result<(), String> {
        let bytes = variable_font()?;
        let face = Face::from_bytes(&bytes, 0).map_err(|err| err.to_string())?;
        assert!(face.is_variable());
        Ok(())
    }

    #[test]
    fn upright_mode_stands_every_script_up() -> Result<(), String> {
        let metrics = vertical("A日", TextOrientation::Upright)?;
        assert_eq!(metrics.len(), 2, "{metrics:?}");
        for cluster in &metrics.clusters {
            assert_eq!(cluster.orientation, GlyphOrientation::Upright);
            assert!(near(cluster.advance, 20.0), "{cluster:?}");
            assert!(near(cluster.width, 20.0), "{cluster:?}");
            assert!(near(cluster.baseline_offset, 10.0), "{cluster:?}");
        }
        Ok(())
    }

    #[test]
    fn weight_axis_moves_the_advance_and_the_line_metrics() -> Result<(), String> {
        let fonts = fonts(&variable_font()?)?;
        // At 14px the optical size sits at its axis default, so only weight moves.
        // Aux Mono advances 1000 units and ascends 800; the HVAR and MVAR deltas
        // at full weight add 200 units each.
        let light = shape_with("A", &weight_query(400, 14.0), &fonts)?;
        assert!(near(light[0].advance, 14.0), "{light:?}");
        // Line metrics round to whole pixels; advances do not.
        assert!(near(light[0].ascent, 11.0), "{light:?}");
        assert!(near(light[0].descent, 3.0), "{light:?}");
        let heavy = shape_with("A", &weight_query(900, 14.0), &fonts)?;
        assert!(near(heavy[0].advance, 16.8), "{heavy:?}");
        assert!(near(heavy[0].ascent, 14.0), "{heavy:?}");
        assert!(near(heavy[0].descent, 3.0), "{heavy:?}");
        assert_eq!(heavy[0].glyphs[0].glyph_id, u32::from(GLYPH_A));
        // A cluster the face does not cover keeps the instance's `.notdef`
        // advance, which the weight axis moves by 100 units in this fixture.
        let missing = shape_with("\u{05D0}", &weight_query(900, 14.0), &fonts)?;
        assert!(missing[0].missing, "{missing:?}");
        assert!(near(missing[0].advance, 15.4), "{missing:?}");
        Ok(())
    }

    #[test]
    fn sideways_mode_rotates_every_script() -> Result<(), String> {
        let metrics = vertical("日A", TextOrientation::Sideways)?;
        assert_eq!(metrics.len(), 2, "{metrics:?}");
        for cluster in &metrics.clusters {
            assert_eq!(cluster.orientation, GlyphOrientation::Sideways);
            assert!(near(cluster.advance, 20.0), "{cluster:?}");
            assert!(near(cluster.width, 20.0), "{cluster:?}");
            assert!(near(cluster.baseline_offset, 4.0), "{cluster:?}");
        }
        Ok(())
    }

    #[test]
    fn explicit_variation_settings_override_the_property_axis() -> Result<(), String> {
        let fonts = fonts(&variable_font()?)?;
        // §7.2 resolves font-variation-settings last, so it beats font-weight.
        let mut explicit = weight_query(900, 14.0);
        explicit.variations = vec![("wght".to_owned(), 400.0)];
        let clusters = shape_with("A", &explicit, &fonts)?;
        assert!(near(clusters[0].advance, 14.0), "{clusters:?}");
        assert!(near(clusters[0].ascent, 11.0), "{clusters:?}");
        Ok(())
    }

    #[test]
    fn mixed_orientation_uses_the_vertical_orientation_property() {
        // U+65E5 HAN CHARACTER SUN is U; U+0041 LATIN CAPITAL LETTER A is R.
        assert_eq!(
            glyph_orientation('日', TextOrientation::Mixed),
            GlyphOrientation::Upright
        );
        assert_eq!(
            glyph_orientation('A', TextOrientation::Mixed),
            GlyphOrientation::Sideways
        );
        // U+3002 IDEOGRAPHIC FULL STOP is Tu and U+300C LEFT CORNER BRACKET is
        // Tr; CSS Writing Modes 4 §5.1.2 typesets both upright.
        assert_eq!(
            glyph_orientation('。', TextOrientation::Mixed),
            GlyphOrientation::Upright
        );
        assert_eq!(
            glyph_orientation('「', TextOrientation::Mixed),
            GlyphOrientation::Upright
        );
        // U+2014 EM DASH is R and rotates.
        assert_eq!(
            glyph_orientation('—', TextOrientation::Mixed),
            GlyphOrientation::Sideways
        );
        assert!(GlyphOrientation::Upright.is_upright());
        assert!(!GlyphOrientation::Sideways.is_upright());
    }

    #[test]
    fn upright_advance_comes_from_the_em_box_not_the_horizontal_advance() -> Result<(), String> {
        let fonts = fonts(&narrow_a_font()?)?;
        let shaped = shape_text("A", &query(20.0), &fonts).map_err(|err| err.to_string())?;
        assert!(near(shaped.clusters[0].advance, 10.0), "{shaped:?}");
        let upright = shaped.vertical_metrics(TextOrientation::Upright);
        assert!(near(upright.clusters[0].advance, 20.0), "{upright:?}");
        let sideways = shaped.vertical_metrics(TextOrientation::Sideways);
        assert!(near(sideways.clusters[0].advance, 10.0), "{sideways:?}");
        Ok(())
    }

    #[test]
    fn font_stretch_sets_the_width_axis() -> Result<(), String> {
        let fonts = fonts(&variable_font()?)?;
        let mut wide = weight_query(400, 14.0);
        wide.stretch = 200.0;
        let clusters = shape_with("A", &wide, &fonts)?;
        assert!(near(clusters[0].advance, 15.4), "{clusters:?}");
        // The weight and width regions add up at one location.
        let mut wide_and_heavy = wide;
        wide_and_heavy.weight = 900;
        let clusters = shape_with("A", &wide_and_heavy, &fonts)?;
        assert!(near(clusters[0].advance, 18.2), "{clusters:?}");
        Ok(())
    }

    #[test]
    fn zero_advance_clusters_take_no_vertical_space() -> Result<(), String> {
        let fonts = fonts(&layout_font()?)?;
        let shaped = shape_text("fi", &query(20.0), &fonts).map_err(|err| err.to_string())?;
        assert!(near(shaped.clusters[0].advance, 20.0));
        assert!(shaped.clusters[1].ligature_continuation);
        let metrics = shaped.vertical_metrics(TextOrientation::Mixed);
        assert_eq!(metrics.len(), 2);
        let ligature = metrics.clusters[0];
        assert_eq!(ligature.index, 0);
        assert_eq!(ligature.orientation, GlyphOrientation::Sideways);
        assert!(near(ligature.advance, 20.0), "{ligature:?}");
        let tail = metrics.clusters[1];
        assert_eq!(tail.index, 1);
        assert!(near(tail.advance, 0.0), "{tail:?}");
        assert!(near(tail.width, 0.0), "{tail:?}");
        assert!(near(tail.baseline_offset, 0.0), "{tail:?}");
        assert!(near(metrics.total_advance(), 20.0));
        Ok(())
    }

    #[test]
    fn optical_size_follows_the_used_font_size() -> Result<(), String> {
        let fonts = fonts(&variable_font()?)?;
        // `font-optical-sizing: auto` is the initial value: the `opsz` value is
        // the used font size (§8.1), clamped to the axis range. At the axis
        // default of 14px the region adds nothing; at the 144px maximum it adds
        // its 1000 units, so the 2000-unit advance scales to 288px.
        let small = shape_with("A", &weight_query(400, 14.0), &fonts)?;
        assert!(near(small[0].advance, 14.0), "{small:?}");
        let large = shape_with("A", &weight_query(400, 144.0), &fonts)?;
        assert!(near(large[0].advance, 288.0), "{large:?}");
        // An explicit axis value is resolved after the property, so it wins.
        let mut explicit = weight_query(400, 144.0);
        explicit.variations = vec![("opsz".to_owned(), 14.0)];
        let clusters = shape_with("A", &explicit, &fonts)?;
        assert!(near(clusters[0].advance, 144.0), "{clusters:?}");
        Ok(())
    }

    #[test]
    fn newline_cluster_does_not_advance_a_vertical_line() -> Result<(), String> {
        let metrics = vertical("A\nB", TextOrientation::Upright)?;
        assert_eq!(metrics.len(), 3, "{metrics:?}");
        assert!(near(metrics.clusters[1].advance, 0.0), "{metrics:?}");
        assert!(near(metrics.clusters[1].width, 0.0), "{metrics:?}");
        assert!(near(metrics.total_advance(), 40.0), "{metrics:?}");
        Ok(())
    }

    #[test]
    fn unknown_axes_are_ignored_and_out_of_range_values_clamp() -> Result<(), String> {
        let fonts = fonts(&variable_font()?)?;
        // §8.2: a tag the font does not define has no effect.
        let mut unknown = weight_query(400, 14.0);
        unknown.variations = vec![("cstm".to_owned(), 5.0)];
        let clusters = shape_with("A", &unknown, &fonts)?;
        assert!(near(clusters[0].advance, 14.0), "{clusters:?}");
        // §8.2 clamps a value past the axis range, so 5000 behaves like 900.
        let mut high = weight_query(400, 14.0);
        high.variations = vec![("wght".to_owned(), 5000.0)];
        let clusters = shape_with("A", &high, &fonts)?;
        assert!(near(clusters[0].advance, 16.8), "{clusters:?}");
        // Below the minimum behaves like the 100-unit minimum.
        let mut low = weight_query(400, 14.0);
        low.variations = vec![("wght".to_owned(), -50.0)];
        let clusters = shape_with("A", &low, &fonts)?;
        assert!(near(clusters[0].advance, 14.0), "{clusters:?}");
        Ok(())
    }

    #[test]
    fn text_orientation_parses_css_keywords() {
        assert_eq!(
            TextOrientation::parse("mixed"),
            Some(TextOrientation::Mixed)
        );
        assert_eq!(
            TextOrientation::parse("Upright"),
            Some(TextOrientation::Upright)
        );
        assert_eq!(
            TextOrientation::parse("sideways"),
            Some(TextOrientation::Sideways)
        );
        // CSS Writing Modes 4 §5.1 accepts sideways-right as a legacy alias.
        assert_eq!(
            TextOrientation::parse("sideways-right"),
            Some(TextOrientation::Sideways)
        );
        assert_eq!(TextOrientation::parse("vertical"), None);
        assert_eq!(TextOrientation::default(), TextOrientation::Mixed);
        assert_eq!(TextOrientation::Mixed.as_str(), "mixed");
        assert_eq!(TextOrientation::Upright.as_str(), "upright");
        assert_eq!(TextOrientation::Sideways.as_str(), "sideways");
    }

    #[test]
    fn empty_shaped_text_has_no_vertical_metrics() -> Result<(), String> {
        let metrics = vertical("", TextOrientation::Mixed)?;
        assert!(metrics.is_empty());
        assert!(near(metrics.total_advance(), 0.0));
        assert!(near(metrics.line_extent(), 0.0));
        Ok(())
    }

    #[test]
    fn static_faces_ignore_variation_settings() -> Result<(), String> {
        let fonts = builtin()?;
        let mut query = query(20.0);
        query.weight = 900;
        query.stretch = 200.0;
        query.variations = vec![("wght".to_owned(), 300.0), ("opsz".to_owned(), 100.0)];
        let clusters = shape_with("A", &query, &fonts)?;
        assert!(near(clusters[0].advance, 20.0), "{clusters:?}");
        assert!(near(clusters[0].ascent, 16.0), "{clusters:?}");
        Ok(())
    }
}
