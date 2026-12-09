#![forbid(unsafe_code)]

//! Parsed face, CSS font matching, and the builtin test face.
//!
//! Spec: CSS Fonts 4 §2.1.5 (generic font families), §5.2 (matching font
//! styles), §5.3 (cluster matching), and §5.4 (character handling). Weight,
//! stretch, and style come from Skrifa's OS/2-backed `Attributes`. Variable
//! locations are applied with `instance_builder` at shape time.

use skrifa::font::attribute::Style;
use skrifa::font::name::NameId;
use skrifa::{Font, GlyphId};

use crate::bidi::{BaseDirection, UnicodeBidi};
use crate::builtin::builtin_mono_font;
use crate::error::TextError;

/// One design-axis location, in the font's axis units (`wght` 700, `wdth` 100).
pub type Variation = (String, f32);

/// CSS Fonts 4 §2.1.2 and §2.1.5 generic family keywords.
///
/// The `ui-*` keywords resolve to the same faces as their base glyph style:
/// user agents point them at the platform UI stack, which for matching is the
/// ordinary serif, sans-serif, or monospace classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GenericFamily {
    /// `serif`.
    Serif,
    /// `sans-serif`.
    SansSerif,
    /// `monospace`.
    Monospace,
    /// `cursive`.
    Cursive,
    /// `fantasy`.
    Fantasy,
    /// `system-ui`.
    SystemUi,
    /// `ui-serif`.
    UiSerif,
    /// `ui-sans-serif`.
    UiSansSerif,
    /// `ui-monospace`.
    UiMonospace,
    /// `ui-rounded`.
    UiRounded,
    /// `math`.
    Math,
    /// `generic(fangsong)`.
    Fangsong,
    /// `generic(kai)`.
    Kai,
    /// `generic(khmer-mul)`.
    KhmerMul,
    /// `generic(nastaliq)`.
    Nastaliq,
}

impl GenericFamily {
    /// Every keyword, in the order CSS lists them. `classify` reports matches
    /// in this order so the result is deterministic.
    const ALL: [Self; 15] = [
        Self::Serif,
        Self::SansSerif,
        Self::Monospace,
        Self::Cursive,
        Self::Fantasy,
        Self::SystemUi,
        Self::UiSerif,
        Self::UiSansSerif,
        Self::UiMonospace,
        Self::UiRounded,
        Self::Math,
        Self::Fangsong,
        Self::Kai,
        Self::KhmerMul,
        Self::Nastaliq,
    ];

    /// Parses one generic family keyword. ASCII case-insensitive; surrounding
    /// white space is ignored.
    ///
    /// CSS Fonts 4 spells the script-specific generics as functions:
    /// `generic(fangsong)`, `generic(kai)`, `generic(khmer-mul)`, and
    /// `generic(nastaliq)`. Whitespace inside the parentheses is allowed, and
    /// the functional form is the only accepted spelling: a bare `fangsong` is a
    /// family name. The complete and incomplete keywords take no function form.
    ///
    /// A quoted `font-family` entry is a real family name, not a keyword, and
    /// the CSS parser strips the quotes before the family list reaches this
    /// crate. A value that still carries quotes is therefore not a keyword.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let lowered = name.trim().to_ascii_lowercase();
        if let Some(inner) = lowered
            .strip_prefix("generic(")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return match inner.trim() {
                "fangsong" => Some(Self::Fangsong),
                "kai" => Some(Self::Kai),
                "khmer-mul" => Some(Self::KhmerMul),
                "nastaliq" => Some(Self::Nastaliq),
                _ => None,
            };
        }
        match lowered.as_str() {
            "serif" => Some(Self::Serif),
            "sans-serif" => Some(Self::SansSerif),
            "monospace" => Some(Self::Monospace),
            "cursive" => Some(Self::Cursive),
            "fantasy" => Some(Self::Fantasy),
            "system-ui" => Some(Self::SystemUi),
            "ui-serif" => Some(Self::UiSerif),
            "ui-sans-serif" => Some(Self::UiSansSerif),
            "ui-monospace" => Some(Self::UiMonospace),
            "ui-rounded" => Some(Self::UiRounded),
            "math" => Some(Self::Math),
            _ => None,
        }
    }

    /// The keyword spelling CSS uses, including the `generic(...)` wrapper for
    /// the script-specific families.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Serif => "serif",
            Self::SansSerif => "sans-serif",
            Self::Monospace => "monospace",
            Self::Cursive => "cursive",
            Self::Fantasy => "fantasy",
            Self::SystemUi => "system-ui",
            Self::UiSerif => "ui-serif",
            Self::UiSansSerif => "ui-sans-serif",
            Self::UiMonospace => "ui-monospace",
            Self::UiRounded => "ui-rounded",
            Self::Math => "math",
            Self::Fangsong => "generic(fangsong)",
            Self::Kai => "generic(kai)",
            Self::KhmerMul => "generic(khmer-mul)",
            Self::Nastaliq => "generic(nastaliq)",
        }
    }

    /// Categories a face can stand in for, inferred from its family and
    /// PostScript names.
    ///
    /// CSS Fonts 4 §2.1.5 leaves the concrete mapping to the user agent, so this
    /// is a name heuristic rather than a table lookup: `mono`, `courier`,
    /// `consol`, `typewriter`, and `code` read as monospace; `sans` reads as
    /// sans-serif and beats `serif` (so `DejaVu Sans` never resolves `serif`);
    /// `script`, `hand`, and `brush` read as cursive; a leading `.` on the
    /// family marks a system UI face. The `ui-*` keywords classify with their
    /// base glyph style.
    ///
    /// The family name is authoritative: when it yields a classification the
    /// PostScript name is ignored, so a Core Text family override never picks up
    /// a stale PostScript hint. PostScript is consulted only when the family
    /// name says nothing.
    #[must_use]
    pub fn classify(family: &str, postscript: &str) -> Vec<Self> {
        let family = family.to_ascii_lowercase();
        let mut found: Vec<Self> = Self::ALL
            .into_iter()
            .filter(|generic| generic.matches_names(&family))
            .collect();
        if found.is_empty() {
            let postscript = postscript.to_ascii_lowercase();
            found = Self::ALL
                .into_iter()
                .filter(|generic| generic.matches_names(&postscript))
                .collect();
        }
        found
    }

    fn matches_names(self, names: &str) -> bool {
        match self {
            Self::Serif | Self::UiSerif => names.contains("serif") && !names.contains("sans"),
            Self::SansSerif | Self::UiSansSerif => names.contains("sans"),
            Self::Monospace | Self::UiMonospace => {
                names.contains("mono")
                    || names.contains("courier")
                    || names.contains("consol")
                    || names.contains("typewriter")
                    || names.contains("code")
                    || names.contains("menlo")
                    || names.contains("monaco")
                    || names.contains("lucida console")
            }
            Self::Cursive => {
                names.contains("cursive")
                    || names.contains("script")
                    || names.contains("hand")
                    || names.contains("brush")
            }
            Self::Fantasy => {
                names.contains("fantasy")
                    || names.contains("decorative")
                    || names.contains("blackletter")
            }
            Self::SystemUi => {
                names.starts_with('.')
                    || names.contains("system")
                    || names.contains("sfpro")
                    || names.contains("sf pro")
                    || names.contains("sfmono")
            }
            Self::UiRounded => names.contains("rounded"),
            Self::Math => names.contains("math"),
            Self::Fangsong => names.contains("fangsong") || names.contains("fang song"),
            Self::Kai => has_token(names, "kai"),
            Self::KhmerMul => {
                names.contains("khmer") && (has_token(names, "mul") || names.contains("moul"))
            }
            Self::Nastaliq => names.contains("nastaliq"),
        }
    }
}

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
    generics: Vec<GenericFamily>,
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
        let generics = GenericFamily::classify(&family, &postscript);
        Ok(Self {
            font,
            family,
            postscript,
            generics,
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

    /// Generic keywords this face can resolve, per [`GenericFamily::classify`].
    #[must_use]
    pub fn generics(&self) -> &[GenericFamily] {
        &self.generics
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
    /// A family entry matches by name first, so a real family called `monospace`
    /// wins over the generic keyword. Otherwise a generic keyword selects faces
    /// whose [`GenericFamily::classify`] includes it. Within a family, italic is
    /// preferred when requested and present, then the CSS weight distance, then
    /// the closest stretch percentage.
    ///
    /// When no entry matches, the first face stands in for the user agent's
    /// default font.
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

    /// Face index for `grapheme`: the first listed family with a covering face,
    /// then any other face that covers it, otherwise the primary match with
    /// `missing`.
    ///
    /// Spec: CSS Fonts 4 §5.3 (cluster matching) and §5.4 (character handling
    /// issues). A listed family is never skipped just because its closest weight
    /// lacks the glyph: the closest *covering* face in that family is used
    /// before the next family is tried. A cluster no face covers still maps to a
    /// face with `missing` set so text is never dropped.
    #[must_use]
    pub fn face_for_cluster(&self, query: &FontQuery, grapheme: &str) -> Option<(usize, bool)> {
        let primary = self.match_family(query)?;
        if let Some(index) = self.best_listed_covering(&query.families, query, grapheme) {
            return Some((index, false));
        }
        if let Some(index) = self.best_unlisted_covering(&query.families, query, grapheme) {
            return Some((index, false));
        }
        Some((primary, !self.faces[primary].covers(grapheme)))
    }

    fn best_in_family(&self, family: &str, query: &FontQuery) -> Option<usize> {
        let family = family.trim();
        let mut matches: Vec<usize> = self
            .faces
            .iter()
            .enumerate()
            .filter(|(_, face)| face.family.eq_ignore_ascii_case(family))
            .map(|(index, _)| index)
            .collect();
        if matches.is_empty() {
            let generic = GenericFamily::parse(family)?;
            matches = self
                .faces
                .iter()
                .enumerate()
                .filter(|(_, face)| face.generics.contains(&generic))
                .map(|(index, _)| index)
                .collect();
        }
        best_match(&self.faces, &matches, query)
    }

    /// Best covering face from the first listed family that has one.
    fn best_listed_covering(
        &self,
        families: &[String],
        query: &FontQuery,
        grapheme: &str,
    ) -> Option<usize> {
        for family in families {
            let matches: Vec<usize> = self
                .faces
                .iter()
                .enumerate()
                .filter(|(_, face)| family_matches(face, family) && face.covers(grapheme))
                .map(|(index, _)| index)
                .collect();
            if let Some(index) = best_match(&self.faces, &matches, query) {
                return Some(index);
            }
        }
        None
    }

    /// Best covering face that no listed family names.
    fn best_unlisted_covering(
        &self,
        families: &[String],
        query: &FontQuery,
        grapheme: &str,
    ) -> Option<usize> {
        let matches: Vec<usize> = self
            .faces
            .iter()
            .enumerate()
            .filter(|(_, face)| {
                !families.iter().any(|family| family_matches(face, family)) && face.covers(grapheme)
            })
            .map(|(index, _)| index)
            .collect();
        best_match(&self.faces, &matches, query)
    }
}

/// Whether `family` (a `font-family` entry) selects `face` by name or by
/// generic classification.
fn family_matches(face: &Face, family: &str) -> bool {
    let family = family.trim();
    face.family.eq_ignore_ascii_case(family)
        || GenericFamily::parse(family).is_some_and(|generic| face.generics.contains(&generic))
}

/// Whether `names` contains `token` as a whole word, delimited by anything that
/// is not an ASCII alphanumeric.
fn has_token(names: &str, token: &str) -> bool {
    names
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word == token)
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
pub(crate) fn weight_rank(target: u16, candidate: u16) -> (u8, u16) {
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

#[cfg(test)]
mod tests {
    use super::{
        Face, FontQuery, FontSet, GenericFamily, best_match, family_matches, stretch_prefer,
        weight_rank,
    };

    const ASCII_END: u16 = 0x7E;

    /// A builtin face with the requested family, style, and cmap coverage. When
    /// `last` is below U+007E the face stops mapping at that scalar, which gives
    /// tests real partial coverage.
    fn face(
        family: &str,
        weight: u16,
        stretch: f64,
        italic: bool,
        last: u16,
    ) -> Result<Face, String> {
        let mut bytes = crate::builtin::builtin_mono_font().map_err(|err| err.to_string())?;
        if last != ASCII_END {
            cap_cmap(&mut bytes, last)?;
        }
        let mut face = Face::from_bytes_named(&bytes, 0, Some(family.to_owned()))
            .map_err(|err| err.to_string())?;
        face.weight = weight;
        face.stretch = stretch;
        face.italic = italic;
        Ok(face)
    }

    fn query(families: &[&str]) -> FontQuery {
        FontQuery {
            families: families.iter().map(|name| (*name).to_owned()).collect(),
            ..FontQuery::default()
        }
    }

    /// Rewrites the builtin cmap so its one non-sentinel segment ends at `last`.
    fn cap_cmap(bytes: &mut [u8], last: u16) -> Result<(), String> {
        let offset = table_offset(bytes, *b"cmap").ok_or("cmap table missing")?;
        let subtable = offset.checked_add(12).ok_or("cmap offset overflow")?;
        let end_code = subtable.checked_add(14).ok_or("cmap offset overflow")?;
        let range = end_code..end_code.checked_add(2).ok_or("cmap offset overflow")?;
        let slot = bytes.get_mut(range).ok_or("cmap segment out of range")?;
        slot.copy_from_slice(&last.to_be_bytes());
        Ok(())
    }

    fn table_offset(bytes: &[u8], tag: [u8; 4]) -> Option<usize> {
        let count = bytes.get(4..6)?;
        let count = u16::from_be_bytes([*count.first()?, *count.get(1)?]);
        for index in 0..usize::from(count) {
            let entry = 12usize.checked_add(index.checked_mul(16)?)?;
            let record = bytes.get(entry..entry.checked_add(16)?)?;
            if record.get(..4)? == tag.as_slice() {
                let offset = record.get(8..12)?;
                let offset = u32::from_be_bytes([offset[0], offset[1], offset[2], offset[3]]);
                return usize::try_from(offset).ok();
            }
        }
        None
    }

    #[test]
    fn generic_keywords_parse() {
        for generic in GenericFamily::ALL {
            assert_eq!(GenericFamily::parse(generic.as_str()), Some(generic));
            assert_eq!(
                GenericFamily::parse(&generic.as_str().to_ascii_uppercase()),
                Some(generic)
            );
        }
        assert_eq!(
            GenericFamily::parse(" sans-serif "),
            Some(GenericFamily::SansSerif)
        );
        assert_eq!(
            GenericFamily::parse("generic( KAI )"),
            Some(GenericFamily::Kai)
        );
        // A bare script-specific name is a family name, not a keyword.
        assert_eq!(GenericFamily::parse("fangsong"), None);
        // The function form is only for the script-specific generics.
        assert_eq!(GenericFamily::parse("generic(serif)"), None);
        assert_eq!(GenericFamily::parse("generic(kai"), None);
        assert_eq!(GenericFamily::parse("emoji"), None);
        assert_eq!(GenericFamily::parse("monospaced"), None);
        assert_eq!(GenericFamily::parse("\"monospace\""), None);
        assert_eq!(GenericFamily::parse("generic()"), None);
        assert_eq!(GenericFamily::parse(""), None);
    }

    #[test]
    fn generic_classification_prefers_the_family_name() {
        assert_eq!(
            GenericFamily::classify("Aux Mono", "AuxMono"),
            vec![GenericFamily::Monospace, GenericFamily::UiMonospace]
        );
        assert_eq!(
            GenericFamily::classify("Aux Serif", "AuxMono"),
            vec![GenericFamily::Serif, GenericFamily::UiSerif]
        );
        let sans = GenericFamily::classify("DejaVu Sans", "DejaVuSans");
        assert!(sans.contains(&GenericFamily::SansSerif));
        assert!(!sans.contains(&GenericFamily::Serif));
        assert_eq!(
            GenericFamily::classify("Fangsong", ""),
            vec![GenericFamily::Fangsong]
        );
        assert_eq!(
            GenericFamily::classify("Noto Nastaliq Urdu", ""),
            vec![GenericFamily::Nastaliq]
        );
        assert_eq!(
            GenericFamily::classify("Khmer OS Moul", ""),
            vec![GenericFamily::KhmerMul]
        );
        assert_eq!(GenericFamily::classify("KaiTi", ""), Vec::new());
        // A name with no signal falls through to the PostScript name.
        assert_eq!(
            GenericFamily::classify("Untitled", "SFPro-Regular"),
            vec![GenericFamily::SystemUi]
        );
        assert!(
            GenericFamily::classify("Menlo", "Menlo-Regular").contains(&GenericFamily::Monospace)
        );
        assert!(GenericFamily::classify("Brush Script MT", "").contains(&GenericFamily::Cursive));
        assert!(GenericFamily::classify("XITS Math", "").contains(&GenericFamily::Math));
        assert!(GenericFamily::classify("SF Rounded", "").contains(&GenericFamily::UiRounded));
        assert_eq!(GenericFamily::classify("", ""), Vec::new());
    }

    #[test]
    fn faces_classify_their_family_on_parse() -> Result<(), String> {
        let serif = face("Aux Serif", 400, 100.0, false, ASCII_END)?;
        assert!(serif.generics().contains(&GenericFamily::Serif));
        assert!(!serif.generics().contains(&GenericFamily::Monospace));
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        assert!(mono.generics().contains(&GenericFamily::Monospace));
        Ok(())
    }

    #[test]
    fn generic_keyword_selects_a_classified_face() -> Result<(), String> {
        let serif = face("Aux Serif", 400, 100.0, false, ASCII_END)?;
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![serif, mono]);
        assert_eq!(set.match_family(&query(&["serif"])), Some(0));
        assert_eq!(set.match_family(&query(&["monospace"])), Some(1));
        assert_eq!(set.match_family(&query(&["ui-monospace"])), Some(1));
        // A generic no face classified falls through to the UA default.
        assert_eq!(set.match_family(&query(&["sans-serif"])), Some(0));
        Ok(())
    }

    #[test]
    fn exact_family_name_beats_the_generic_keyword() -> Result<(), String> {
        let literal = face("monospace", 400, 100.0, false, ASCII_END)?;
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![literal, mono]);
        assert_eq!(set.match_family(&query(&["monospace"])), Some(0));
        assert!(family_matches(&set.faces[0], " monospace "));
        Ok(())
    }

    #[test]
    fn listed_family_uses_its_covering_face() -> Result<(), String> {
        // The exact weight match lacks `a`; the heavier face in the same family
        // has it. §5.2.2 tries the family's covering faces before moving on.
        let full = face("Aux Mono", 700, 100.0, false, ASCII_END)?;
        let narrow = face("Aux Mono", 400, 100.0, false, 0x40)?;
        let set = FontSet::new(vec![full, narrow]);
        let query = query(&["Aux Mono"]);
        assert_eq!(set.match_family(&query), Some(1));
        assert_eq!(set.face_for_cluster(&query, "a"), Some((0, false)));
        assert_eq!(set.face_for_cluster(&query, "0"), Some((1, false)));
        assert_eq!(set.face_for_cluster(&query, "\u{05D0}"), Some((1, true)));
        Ok(())
    }

    #[test]
    fn unlisted_face_covers_when_the_family_does_not() -> Result<(), String> {
        let narrow = face("Aux Mono", 400, 100.0, false, 0x40)?;
        let backup = face("Aux Backup", 400, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![narrow, backup]);
        let query = query(&["Aux Mono"]);
        assert_eq!(set.face_for_cluster(&query, "a"), Some((1, false)));
        assert_eq!(set.face_for_cluster(&query, "0"), Some((0, false)));
        Ok(())
    }

    #[test]
    fn missing_glyph_keeps_the_primary_face() -> Result<(), String> {
        let primary = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![primary]);
        let query = query(&["Aux Mono"]);
        assert_eq!(set.face_for_cluster(&query, "\u{05D0}"), Some((0, true)));
        assert_eq!(set.face_for_cluster(&query, "A"), Some((0, false)));
        Ok(())
    }

    #[test]
    fn default_ignorables_need_no_glyph_but_variation_sequences_do() -> Result<(), String> {
        let face = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        assert!(face.covers(""));
        assert!(face.covers("\u{200B}"));
        assert!(face.covers("\u{00AD}\u{200D}\u{FEFF}"));
        assert!(face.covers("A"));
        // The builtin cmap has no format 14 subtable, so a variation sequence
        // is not covered even though the base scalar is.
        assert!(!face.covers("A\u{FE0F}"));
        assert!(!face.covers("\u{05D0}"));
        Ok(())
    }

    #[test]
    fn weight_rank_prefers_the_css_side() {
        assert_eq!(weight_rank(400, 400), (0, 0));
        assert_eq!(weight_rank(400, 500), (0, 100));
        assert_eq!(weight_rank(400, 300), (1, 100));
        assert_eq!(weight_rank(500, 600), (0, 100));
        assert_eq!(weight_rank(500, 400), (1, 100));
        assert_eq!(weight_rank(300, 200), (0, 100));
        assert_eq!(weight_rank(300, 400), (1, 100));
        assert!(weight_rank(300, 200) < weight_rank(300, 400));
        assert!(weight_rank(700, 800) < weight_rank(700, 600));
        assert!(weight_rank(400, 300) < weight_rank(400, 200));
    }

    #[test]
    fn best_match_prefers_italic_then_weight() -> Result<(), String> {
        let faces = [
            face("Aux Mono", 400, 100.0, false, ASCII_END)?,
            face("Aux Mono", 700, 100.0, true, ASCII_END)?,
            face("Aux Mono", 400, 100.0, true, ASCII_END)?,
        ];
        let indexes = [0, 1, 2];
        let mut italic = query(&["Aux Mono"]);
        italic.italic = true;
        italic.weight = 400;
        assert_eq!(best_match(&faces, &indexes, &italic), Some(2));
        italic.weight = 700;
        assert_eq!(best_match(&faces, &indexes, &italic), Some(1));
        let upright = query(&["Aux Mono"]);
        assert_eq!(best_match(&faces, &indexes, &upright), Some(0));
        Ok(())
    }

    #[test]
    fn best_match_breaks_weight_ties_on_stretch() -> Result<(), String> {
        let faces = [
            face("Aux Mono", 400, 100.0, false, ASCII_END)?,
            face("Aux Mono", 400, 75.0, false, ASCII_END)?,
        ];
        let indexes = [0, 1];
        let mut target = query(&["Aux Mono"]);
        target.stretch = 75.0;
        assert_eq!(best_match(&faces, &indexes, &target), Some(1));
        target.stretch = 100.0;
        assert_eq!(best_match(&faces, &indexes, &target), Some(0));
        // Equidistant stretch prefers the face at or above the target.
        assert!(stretch_prefer(100.0, 110.0, 90.0));
        assert!(!stretch_prefer(100.0, 90.0, 110.0));
        Ok(())
    }

    #[test]
    fn family_matches_trims_and_resolves_generics() -> Result<(), String> {
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        assert!(family_matches(&mono, " aux mono "));
        assert!(family_matches(&mono, "Monospace"));
        assert!(family_matches(&mono, "ui-monospace"));
        assert!(!family_matches(&mono, "serif"));
        assert!(!family_matches(&mono, "Aux Serif"));
        Ok(())
    }

    #[test]
    fn empty_font_set_matches_nothing() {
        let set = FontSet::new(Vec::new());
        assert_eq!(set.match_family(&query(&["Aux Mono"])), None);
        assert_eq!(set.face_for_cluster(&query(&["Aux Mono"]), "A"), None);
    }
}
