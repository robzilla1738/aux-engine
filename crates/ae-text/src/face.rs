#![forbid(unsafe_code)]

//! Parsed face, CSS font matching, and the builtin test face.
//!
//! Spec: CSS Fonts 4 §5.2 (font matching algorithm). Weight, stretch, and style
//! come from Skrifa's OS/2-backed `Attributes`. Variable locations are applied
//! with `instance_builder` at shape time.

use skrifa::font::attribute::Style;
use skrifa::font::name::NameId;
use skrifa::{Font, GlyphId};

use crate::bidi::{BaseDirection, UnicodeBidi};
use crate::builtin::builtin_mono_font;
use crate::error::TextError;

/// One design-axis location, in the font's axis units (`wght` 700, `wdth` 100).
pub type Variation = (String, f32);

/// A face selected for one shaping call.
///
/// Spec: CSS Fonts 4 §2–§5 and CSS Writing Modes 4 §2. The query is input to
/// matching and shaping. It is not a computed-style object.
#[derive(Debug, Clone)]
pub struct FontQuery {
    /// CSS `font-family` list, in priority order.
    pub families: Vec<String>,
    /// CSS weight in 1..=1000.
    pub weight: u16,
    /// `font-style` italic or oblique.
    pub italic: bool,
    /// CSS `font-stretch` as a percentage (`100` is normal).
    pub stretch: f64,
    /// Used font size in CSS pixels.
    pub size_px: f64,
    /// Paragraph base direction from CSS `direction`.
    pub direction: BaseDirection,
    /// `unicode-bidi` for this run.
    pub unicode_bidi: UnicodeBidi,
    /// BCP 47 language tag, when the style provides one.
    pub lang: Option<String>,
    /// Explicit variation settings. `wght` is added from `weight` when absent.
    pub variations: Vec<Variation>,
}

impl Default for FontQuery {
    fn default() -> Self {
        Self {
            families: Vec::new(),
            weight: 400,
            italic: false,
            stretch: 100.0,
            size_px: 16.0,
            direction: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Normal,
            lang: None,
            variations: Vec::new(),
        }
    }
}

/// One OpenType face. Bytes are owned; Skrifa reparses them per call.
#[derive(Clone)]
pub struct Face {
    font: Font,
    family: String,
    postscript: String,
    weight: u16,
    stretch: f64,
    italic: bool,
    upem: u16,
    ascent: f64,
    descent: f64,
    line_gap: f64,
}

impl std::fmt::Debug for Face {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Face")
            .field("family", &self.family)
            .field("postscript", &self.postscript)
            .field("weight", &self.weight)
            .field("stretch", &self.stretch)
            .field("italic", &self.italic)
            .field("upem", &self.upem)
            .finish_non_exhaustive()
    }
}

impl Face {
    /// Parses `bytes` as font `index` in a collection (`0` for a single SFNT).
    ///
    /// # Errors
    /// Returns [`TextError::InvalidFont`] when Skrifa cannot read the face.
    pub fn from_bytes(bytes: &[u8], index: u32) -> Result<Self, TextError> {
        Self::from_bytes_named(bytes, index, None)
    }

    /// Like [`from_bytes`](Self::from_bytes), replacing the name-table family when
    /// Core Text reported one.
    ///
    /// # Errors
    /// Returns [`TextError::InvalidFont`] when Skrifa cannot read the face.
    pub fn from_bytes_named(
        bytes: &[u8],
        index: u32,
        family_override: Option<String>,
    ) -> Result<Self, TextError> {
        let font = Font::new(bytes.to_vec(), index).ok_or(TextError::InvalidFont)?;
        let attrs = font.default_attributes();
        let (ascent, descent, line_gap) = line_metrics(&font);
        let family = family_override
            .filter(|name| !name.is_empty())
            .or_else(|| font_name(&font, NameId::TYPOGRAPHIC_FAMILY_NAME))
            .or_else(|| font_name(&font, NameId::FAMILY_NAME))
            .unwrap_or_default();
        let postscript = font_name(&font, NameId::POSTSCRIPT_NAME).unwrap_or_default();
        let upem = font.units_per_em();
        Ok(Self {
            font,
            family,
            postscript,
            weight: css_weight(attrs.weight.value()),
            stretch: f64::from(attrs.width.percentage()),
            italic: matches!(attrs.style, Style::Italic | Style::Oblique(_)),
            upem,
            ascent,
            descent,
            line_gap,
        })
    }

    /// Aux Mono, the geometry face: 1 em advance, 0.8 em ascent, −0.2 em descent.
    ///
    /// # Errors
    /// Returns [`TextError`] if the assembled SFNT does not parse.
    pub fn builtin() -> Result<Self, TextError> {
        Self::from_bytes(&builtin_mono_font()?, 0)
    }

    #[must_use]
    pub fn family(&self) -> &str {
        &self.family
    }

    #[must_use]
    pub fn postscript(&self) -> &str {
        &self.postscript
    }

    #[must_use]
    pub fn weight(&self) -> u16 {
        self.weight
    }

    #[must_use]
    pub fn stretch(&self) -> f64 {
        self.stretch
    }

    #[must_use]
    pub fn italic(&self) -> bool {
        self.italic
    }

    #[must_use]
    pub fn units_per_em(&self) -> u16 {
        self.upem
    }

    /// Horizontal line metrics in font units. Descent is negative or zero.
    #[must_use]
    pub fn line_box(&self) -> (f64, f64, f64) {
        (self.ascent, self.descent, self.line_gap)
    }

    /// Scales a font-unit distance to CSS pixels at `size_px`.
    #[must_use]
    pub fn scale_px(&self, font_units: f64, size_px: f64) -> f64 {
        let upem = f64::from(self.upem.max(1));
        font_units * size_px / upem
    }

    /// Whether every non-ignorable scalar in `text` has a cmap entry.
    ///
    /// A variation sequence is covered only when the font maps that sequence.
    /// Glyph 0 is unmapped, matching Skrifa.
    ///
    #[must_use]
    pub fn covers(&self, text: &str) -> bool {
        font_covers(&self.font, text)
    }

    /// Advance of glyph 0 in font units, used when a missing-glyph sentinel has no width.
    #[must_use]
    pub fn notdef_advance(&self) -> f64 {
        f64::from(self.font.glyph_metrics().h_advance(GlyphId::NOTDEF))
    }

    /// The face at `variations`, or the default instance when the list is empty.
    #[must_use]
    pub fn instantiate(&self, variations: &[Variation]) -> Font {
        if variations.is_empty() {
            return self.font.clone();
        }
        self.font
            .instance_builder()
            .variations(variations.iter().map(|(tag, value)| (tag.as_str(), *value)))
            .build()
    }
}

/// The Aux Mono face used by layout geometry tests.
///
/// # Errors
/// Returns [`TextError`] if the assembled font does not parse.
pub fn builtin_face() -> Result<Face, TextError> {
    Face::builtin()
}

/// Faces available to matching and per-cluster fallback.
#[derive(Debug, Clone)]
pub struct FontSet {
    faces: Vec<Face>,
}

impl FontSet {
    #[must_use]
    pub fn new(faces: Vec<Face>) -> Self {
        Self { faces }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.faces.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Face> {
        self.faces.get(index)
    }

    /// CSS Fonts 4 §5.2: walk requested families, then the rest of the set.
    ///
    /// Within a family, italic is preferred when requested and present, then the
    /// CSS weight distance, then the closest stretch percentage.
    #[must_use]
    pub fn match_family(&self, query: &FontQuery) -> Option<usize> {
        if self.faces.is_empty() {
            return None;
        }
        for family in &query.families {
            if let Some(index) = self.best_in_family(family, query) {
                return Some(index);
            }
        }
        Some(0)
    }

    /// Face index for `grapheme`: the first listed family that covers it, then any
    /// other face that covers it, otherwise the primary match with `missing`.
    ///
    #[must_use]
    pub fn face_for_cluster(&self, query: &FontQuery, grapheme: &str) -> Option<(usize, bool)> {
        let primary = self.match_family(query)?;
        if let Some(index) = self.first_covering(&query.families, query, grapheme, true) {
            return Some((index, false));
        }
        if let Some(index) = self.first_covering(&query.families, query, grapheme, false) {
            return Some((index, false));
        }
        Some((primary, !self.faces[primary].covers(grapheme)))
    }

    fn best_in_family(&self, family: &str, query: &FontQuery) -> Option<usize> {
        let mut matches = Vec::new();
        for (index, face) in self.faces.iter().enumerate() {
            if face.family.eq_ignore_ascii_case(family) {
                matches.push(index);
            }
        }
        best_match(&self.faces, &matches, query)
    }

    fn first_covering(
        &self,
        families: &[String],
        query: &FontQuery,
        grapheme: &str,
        listed_only: bool,
    ) -> Option<usize> {
        if listed_only {
            for family in families {
                if let Some(index) = self.best_in_family(family, query)
                    && self.faces[index].covers(grapheme)
                {
                    return Some(index);
                }
            }
            return None;
        }
        for (index, face) in self.faces.iter().enumerate() {
            let listed = families
                .iter()
                .any(|family| face.family.eq_ignore_ascii_case(family));
            if !listed && face.covers(grapheme) {
                return Some(index);
            }
        }
        None
    }
}

fn best_match(faces: &[Face], indexes: &[usize], query: &FontQuery) -> Option<usize> {
    if indexes.is_empty() {
        return None;
    }
    let want_italic = query.italic;
    let italic_exists = indexes
        .iter()
        .any(|index| faces[*index].italic == want_italic);
    let mut best: Option<(usize, (u8, u16), f64)> = None;
    for index in indexes {
        let face = &faces[*index];
        if italic_exists && face.italic != want_italic {
            continue;
        }
        let rank = weight_rank(query.weight, face.weight);
        let replace = match best {
            None => true,
            Some((_, best_rank, best_stretch)) => {
                rank < best_rank
                    || (rank == best_rank
                        && stretch_prefer(query.stretch, face.stretch, best_stretch))
            }
        };
        if replace {
            best = Some((*index, rank, face.stretch));
        }
    }
    best.map(|(index, _, _)| index)
}

/// CSS Fonts 4 §5.2: preferred side first, then the other side. Lower rank wins.
fn weight_rank(target: u16, candidate: u16) -> (u8, u16) {
    let gap = target.abs_diff(candidate);
    if (400..=500).contains(&target) {
        if candidate >= target {
            (0, gap)
        } else {
            (1, gap)
        }
    } else if target < 400 {
        if candidate <= target {
            (0, gap)
        } else {
            (1, gap)
        }
    } else if candidate >= target {
        (0, gap)
    } else {
        (1, gap)
    }
}

/// Equidistant stretch prefers the face at or above the target (CSS Fonts 4 §5.2).
fn stretch_prefer(target: f64, candidate: f64, current: f64) -> bool {
    let cand = (candidate - target).abs();
    let curr = (current - target).abs();
    if cand + 0.01 < curr {
        return true;
    }
    (cand - curr).abs() <= 0.01 && candidate >= target && current < target
}

fn line_metrics(font: &Font) -> (f64, f64, f64) {
    let Some(line) = font.metrics().h_line() else {
        return (f64::from(font.units_per_em()) * 0.8, -200.0, 0.0);
    };
    (
        line.ascender.to_f64(),
        line.descender.to_f64(),
        line.line_gap.to_f64(),
    )
}

fn font_name(font: &Font, id: NameId) -> Option<String> {
    let text: String = font
        .names()
        .get(id)?
        .english_or_first()?
        .name()
        .chars()
        .collect();
    if text.is_empty() { None } else { Some(text) }
}

fn font_covers(font: &Font, text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return true;
    }
    let cmap = font.charmap();
    if chars.len() >= 2 && is_variation_selector(chars[1]) {
        return cmap
            .map_unicode_variant(u32::from(chars[0]), u32::from(chars[1]))
            .is_some();
    }
    chars
        .iter()
        .all(|ch| is_default_ignorable(*ch) || cmap.map_unicode(u32::from(*ch)).is_some())
}

fn is_variation_selector(ch: char) -> bool {
    matches!(ch, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

fn is_default_ignorable(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn css_weight(value: f32) -> u16 {
    let mut weight = f64::from(value);
    weight = weight.clamp(1.0, 1000.0);
    let mut whole = 0u16;
    let mut rest = weight;
    while rest >= 1.0 {
        rest -= 1.0;
        whole = whole.saturating_add(1);
    }
    if rest >= 0.5 {
        whole = whole.saturating_add(1);
    }
    whole.clamp(1, 1000)
}
