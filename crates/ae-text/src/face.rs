#![forbid(unsafe_code)]

//! Parsed face, CSS font matching, and the builtin test face.
//!
//! Spec: CSS Fonts 4 §2.1.5 (generic font families), §5.2 (matching font
//! styles), §5.3 (cluster matching), §5.4 (character handling), §7.2 (feature
//! and variation precedence), and §8 (`font-variation-settings`). Weight,
//! stretch, and style come from Skrifa's OS/2-backed `Attributes`. Variable
//! locations are applied with `instance_builder` at shape time, and `MVAR`
//! moves the line metrics of the instance.

use skrifa::font::attribute::Style;
use skrifa::font::name::NameId;
use skrifa::outline::OutlinePen;
use skrifa::raw::model::Blob;
use skrifa::raw::model::glyph::outline::{DrawMemory, DrawOptions};
use skrifa::{Font, GlyphId, Tag};

use crate::bidi::{BaseDirection, UnicodeBidi};
use crate::builtin::{builtin_mono_font, builtin_sans_font};
use crate::error::TextError;
use crate::matching::{StyleDistance, same_width_and_slope, style_distance};
use crate::tuning::{
    AdjustMetric, FeatureSettings, FontFeatureValues, FontTuning, MetricOverrides,
};

/// Largest glyph size this accessor draws, in pixels per em. It matches the
/// `ae-raster` atlas bound so an outline and its cached mask use one size.
const MAX_OUTLINE_PPEM: f32 = 16384.0;

/// One design-axis location, in the font's axis units (`wght` 700, `wdth` 100).
pub type Variation = (String, f32);

/// Registered OpenType axis for weight, which CSS `font-weight` sets
/// (CSS Fonts 4 §2.2 and §7.2 step 2).
const AXIS_WEIGHT: &str = "wght";

/// Registered OpenType axis for width, which CSS `font-stretch` sets.
const AXIS_WIDTH: &str = "wdth";

/// Registered OpenType axis for optical size, which the initial
/// `font-optical-sizing: auto` selects from the used font size
/// (CSS Fonts 4 §8.1).
const AXIS_OPTICAL_SIZE: &str = "opsz";

/// OpenType `slnt` axis tag (degrees, counter-clockwise positive).
const AXIS_SLANT: &str = "slnt";

/// OpenType `ital` axis tag (`0` upright, `1` italic).
const AXIS_ITALIC: &str = "ital";

/// Parses one serialized CSS `font-style` computed value.
///
/// Spec: CSS Fonts 4 §2.4 — `normal | italic | oblique <angle [-90deg,90deg]>?`.
/// Returns `(italic, oblique_deg)` as [`FontQuery`] carries them: `normal` is
/// `(false, None)`, `italic` is `(true, None)`, bare `oblique` is
/// `(true, Some(14.0))`, and `oblique <angle>` carries its angle, slanted for
/// matching exactly when the angle is not zero. `None` when the value is not a
/// `font-style` value.
#[must_use]
pub fn parse_font_style(value: &str) -> Option<(bool, Option<f64>)> {
    let trimmed = value.trim_matches(is_css_whitespace);
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some((false, None));
    }
    if trimmed.eq_ignore_ascii_case("italic") {
        return Some((true, None));
    }
    let rest = trimmed
        .get(..7)
        .filter(|head| head.eq_ignore_ascii_case("oblique"))
        .map(|_| trimmed[7..].trim_matches(is_css_whitespace))?;
    if rest.is_empty() {
        return Some((true, Some(crate::color::DEFAULT_OBLIQUE_DEG)));
    }
    let unit_start = rest
        .char_indices()
        .find(|(_, c)| c.is_ascii_alphabetic())
        .map_or(rest.len(), |(i, _)| i);
    let (number, unit) = rest.split_at(unit_start);
    let value: f64 = number.trim_matches(is_css_whitespace).parse().ok()?;
    // Spec: CSS Values 4 §6.1 — angle units.
    let angle = match unit.to_ascii_lowercase().as_str() {
        "deg" => value,
        "grad" => value * 0.9,
        "rad" => value.to_degrees(),
        "turn" => value * 360.0,
        _ => return None,
    };
    if !angle.is_finite() || !(-90.0..=90.0).contains(&angle) {
        return None;
    }
    Some((angle != 0.0, Some(angle)))
}

/// Parses one CSS `font-variation-settings` value into design-axis locations.
///
/// Spec: CSS Fonts 4 §8.2. The value is `normal` or a comma-separated list of
/// `<opentype-tag> <number>` pairs. The tag is a quoted, case-sensitive string
/// of exactly four characters in the U+0020–U+007E range; a shorter, longer, or
/// non-ASCII name invalidates the declaration. Values may be fractional or
/// negative, and an axis the font lacks is ignored when the instance is built.
///
/// Returns `None` when any pair is invalid, which invalidates the whole
/// declaration. A valid list comes back in its computed form: one entry per
/// axis, the last value winning, sorted by code unit.
///
/// A value is a literal `<number>`: CSS math functions such as `calc()` are not
/// evaluated here, so a math function rejects the declaration rather than
/// resolving to an axis value.
#[must_use]
pub fn parse_variation_settings(value: &str) -> Option<Vec<Variation>> {
    let mut rest = value.trim_matches(is_css_whitespace);
    if rest.eq_ignore_ascii_case("normal") {
        return Some(Vec::new());
    }
    let mut parsed: Vec<Variation> = Vec::new();
    loop {
        let (tag, after_tag) = parse_css_string(rest)?;
        if tag.len() != 4 || !tag.chars().all(|ch| ('\u{20}'..='\u{7E}').contains(&ch)) {
            return None;
        }
        let (number, after_number) =
            parse_css_number(after_tag.trim_start_matches(is_css_whitespace))?;
        parsed.push((tag, number));
        rest = after_number.trim_start_matches(is_css_whitespace);
        if rest.is_empty() {
            return Some(computed_variations(parsed));
        }
        rest = rest
            .strip_prefix(',')?
            .trim_start_matches(is_css_whitespace);
    }
}

/// The computed-value rules of CSS Fonts 4 §8.2: the last value for an axis
/// wins, and the remaining axes sort in ascending order by code unit.
fn computed_variations(parsed: Vec<Variation>) -> Vec<Variation> {
    let mut kept: Vec<Variation> = Vec::with_capacity(parsed.len());
    for entry in parsed.into_iter().rev() {
        if !kept.iter().any(|(tag, _)| tag == &entry.0) {
            kept.push(entry);
        }
    }
    kept.reverse();
    kept.sort_by(|left, right| left.0.cmp(&right.0));
    kept
}

/// Consumes one CSS string token and returns its value and the text after the
/// closing quote. Escapes are decoded per CSS Syntax 3 §4.3.4.
fn parse_css_string(text: &str) -> Option<(String, &str)> {
    let mut chars = text.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut rest = chars.as_str();
    let mut value = String::new();
    loop {
        let ch = rest.chars().next()?;
        rest = &rest[ch.len_utf8()..];
        if ch == quote {
            return Some((value, rest));
        }
        if ch == '\\' {
            match rest.chars().next()? {
                // An escaped newline is a line continuation (CSS Syntax 3 §4.3.4).
                '\n' | '\u{000C}' => rest = &rest[1..],
                '\r' => rest = rest.strip_prefix("\r\n").unwrap_or(&rest[1..]),
                _ => {
                    let (decoded, after) = parse_escape(rest)?;
                    value.push(decoded);
                    rest = after;
                }
            }
            continue;
        }
        if matches!(ch, '\n' | '\r' | '\u{000C}') {
            return None;
        }
        value.push(ch);
    }
}

/// Decodes one escape sequence, `text` starting just after the backslash.
///
/// A hexadecimal escape is one to six digits, optionally followed by one CSS
/// white space that belongs to it. A null or surrogate code point becomes
/// U+FFFD, as CSS Syntax 3 §3.2 requires.
fn parse_escape(text: &str) -> Option<(char, &str)> {
    let first = text.chars().next()?;
    let Some(mut code) = first.to_digit(16) else {
        return Some((first, &text[first.len_utf8()..]));
    };
    let mut consumed = first.len_utf8();
    let mut digits = 1;
    while digits < 6 {
        let Some(next) = text[consumed..].chars().next() else {
            break;
        };
        let Some(digit) = next.to_digit(16) else {
            break;
        };
        code = code * 16 + digit;
        consumed += next.len_utf8();
        digits += 1;
    }
    let mut rest = &text[consumed..];
    let mut skip = 0;
    if let Some(next) = rest.chars().next().filter(|ch| is_css_whitespace(*ch)) {
        skip = next.len_utf8();
        if next == '\r'
            && let Some(after) = rest.strip_prefix("\r\n")
        {
            skip = rest.len() - after.len();
        }
    }
    rest = &rest[skip..];
    let decoded = char::from_u32(code)
        .filter(|ch| *ch != '\0')
        .unwrap_or('\u{FFFD}');
    Some((decoded, rest))
}

/// Consumes one CSS number and returns its value and the text after it.
///
/// CSS Syntax 3 §4.3.3: an optional sign, digits, an optional fraction that
/// needs a digit after the point, and an optional exponent.
fn parse_css_number(text: &str) -> Option<(f32, &str)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    if bytes
        .first()
        .is_some_and(|byte| matches!(byte, b'+' | b'-'))
    {
        index = 1;
    }
    let integer_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let mut has_digits = index > integer_start;
    if bytes.get(index) == Some(&b'.') && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        has_digits = true;
    }
    if !has_digits {
        return None;
    }
    if bytes
        .get(index)
        .is_some_and(|byte| matches!(byte, b'e' | b'E'))
    {
        let mut probe = index + 1;
        if bytes
            .get(probe)
            .is_some_and(|byte| matches!(byte, b'+' | b'-'))
        {
            probe += 1;
        }
        if bytes.get(probe).is_some_and(u8::is_ascii_digit) {
            index = probe;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
        }
    }
    let number: f64 = text.get(..index)?.parse().ok()?;
    if !number.is_finite() {
        return None;
    }
    Some((axis_number(number), text.get(index..)?))
}

/// CSS white space (CSS Syntax 3 §3.3).
fn is_css_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000C}')
}

/// Narrows an axis value to the `f32` the font layer uses. A design-axis range
/// is far inside this, so only a wildly out-of-range CSS number is clamped
/// before the font clamps it to the axis.
#[allow(clippy::cast_possible_truncation)] // clamped into the `f32` range first
fn axis_number(value: f64) -> f32 {
    let clamped = value.clamp(f64::from(f32::MIN), f64::from(f32::MAX));
    clamped as f32
}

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
    pub(crate) const ALL: [Self; 15] = [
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
    /// A quoted `font-family` entry denotes a literal family. The layout
    /// engine preserves quotes around otherwise ambiguous generic names.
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
            // Spec: CSS Fonts 4 §2.1.5 (`system-ui`) plus the WebKit/Blink
            // legacy system-UI aliases `-apple-system` and `BlinkMacSystemFont`.
            "system-ui" | "-apple-system" | "blinkmacsystemfont" => Some(Self::SystemUi),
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

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Serif => 0,
            Self::SansSerif => 1,
            Self::Monospace => 2,
            Self::Cursive => 3,
            Self::Fantasy => 4,
            Self::SystemUi => 5,
            Self::UiSerif => 6,
            Self::UiSansSerif => 7,
            Self::UiMonospace => 8,
            Self::UiRounded => 9,
            Self::Math => 10,
            Self::Fangsong => 11,
            Self::Kai => 12,
            Self::KhmerMul => 13,
            Self::Nastaliq => 14,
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
        let is_serif = (names.contains("serif") && !names.contains("sans"))
            || names == "times"
            || names.starts_with("times ")
            || names.starts_with("times-")
            || names.contains("times new roman")
            || names.contains("georgia")
            || names.contains("palatino")
            || names.contains("baskerville")
            || names.contains("garamond")
            || names.contains("charter")
            || names.contains("cambria");
        let is_sans = (names.contains("sans") && !names.contains("comic"))
            || names == "helvetica"
            || names.starts_with("helvetica ")
            || names.starts_with("helvetica-")
            || names == "arial"
            || names.starts_with("arial ")
            || names.starts_with("arial-")
            || names.contains("verdana")
            || names.contains("tahoma")
            || names.contains("trebuchet")
            || names.contains("avenir")
            || names.contains("futura");
        match self {
            Self::Serif => is_serif,
            Self::UiSerif => {
                is_serif
                    || names == ".new york"
                    || names == "new york"
                    || names.contains(".newyork")
            }
            Self::SansSerif => is_sans,
            Self::UiSansSerif => is_sans || names == ".applesystemuifont" || names == "system font",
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
                    || names.contains("comic sans")
            }
            Self::Fantasy => {
                names.contains("fantasy")
                    || names.contains("decorative")
                    || names.contains("blackletter")
            }
            Self::SystemUi => {
                let is_other_ui = names.contains("mono")
                    || names.contains("rounded")
                    || names.contains("new york")
                    || names.contains("newyork");
                // The engine's own sans face stands in for the platform UI
                // face where the host supplies none.
                !is_other_ui
                    && (names.starts_with('.')
                        || names == "aux sans"
                        || names.contains("system")
                        || names.contains("sfpro")
                        || names.contains("sf pro"))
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
    /// CSS `font-style: oblique <angle>` in degrees. `None` for `normal` and
    /// plain `italic`; `Some(14.0)` for the bare `oblique` keyword
    /// (CSS Fonts 4 §2.4). [`Self::italic`] stays `true` for any oblique
    /// request so face matching keeps treating italic and oblique faces as
    /// slanted candidates.
    pub oblique_deg: Option<f64>,
    /// CSS `font-optical-sizing`: `true` for `auto` (the initial value),
    /// which drives `opsz` from the used font size (CSS Fonts 4 §8.1).
    pub optical_sizing: bool,
    /// Whether an `italic` request may fall back to oblique faces: `false`
    /// exactly when `font-synthesis-style` is `oblique-only`, which blocks
    /// the italic-to-oblique fallback in matching (CSS Fonts 4 §5.2, §7.3).
    pub italic_oblique_fallback: bool,
    /// Size adjustment and `font-variant-*` values resolved per matched face.
    pub tuning: FontTuning,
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
            oblique_deg: None,
            optical_sizing: true,
            italic_oblique_fallback: true,
            tuning: FontTuning::default(),
        }
    }
}

impl FontQuery {
    /// Design-axis locations for shaping and metrics.
    ///
    /// Spec: CSS Fonts 4 §7.2. The axes the high-level properties imply come
    /// first: `wght` from `font-weight`, `wdth` from `font-stretch`, and `opsz`
    /// from the used font size, which is what the initial
    /// `font-optical-sizing: auto` selects (CSS Fonts 4 §8.1). The explicit
    /// [`variations`](Self::variations) list follows, so a value it names
    /// supersedes the property's value for that axis, which is the order §7.2
    /// resolves them in. Axes the face lacks are dropped, and values outside an
    /// axis range are clamped, when the instance is built.
    ///
    /// `slnt` and `ital` are not set here: a [`FontQuery`] records italic as a
    /// face choice, while CSS maps `font-style` to one of the two axes depending
    /// on whether the selected face is italic or oblique (§7.2 step 2), which
    /// only the style layer can decide. Shaping passes the used
    /// size after `font-size-adjust` and `size-adjust`, which is what `opsz`
    /// follows (CSS Fonts 4 §8.1).
    #[must_use]
    pub fn resolved_variations(&self) -> Vec<Variation> {
        let mut axes = self.resolved_variations_base();
        axes.extend(self.variations.iter().cloned());
        axes
    }

    /// The property-implied axes alone: `wght`, `wdth`, and `opsz`, without
    /// the explicit [`variations`](Self::variations) list or the slant axes.
    /// [`Face::resolve_variations`] layers the face-dependent slant mapping,
    /// the `@font-face` descriptor, and the property list on top of this.
    pub(crate) fn resolved_variations_base(&self) -> Vec<Variation> {
        let mut axes = Vec::with_capacity(4 + self.variations.len());
        axes.push((AXIS_WEIGHT.to_owned(), f32::from(self.weight)));
        axes.push((AXIS_WIDTH.to_owned(), axis_number(self.stretch)));
        if self.optical_sizing {
            axes.push((AXIS_OPTICAL_SIZE.to_owned(), axis_number(self.size_px)));
        }
        axes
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
    /// Inclusive CSS weight range `[min, max]` supported by this face. Static
    /// faces store `(weight, weight)`; variable faces with a `wght` axis store
    /// its clamped `[min, max]` range (CSS Fonts 4 §5.2).
    weight_range: (u16, u16),
    stretch: f64,
    /// Inclusive `font-stretch` range `[min, max]` in percent the face covers:
    /// its `wdth` axis, the `@font-face` descriptor, or its one static width.
    stretch_range: (f64, f64),
    italic: bool,
    upem: u16,
    ascent: f64,
    descent: f64,
    line_gap: f64,
    /// Bitmask of ASCII scalar coverage (0..128) precomputed from `cmap`
    /// intersected with [`unicode_ranges`](Self::unicode_ranges).
    ascii_mask: u128,
    /// Optional CSS `@font-face` `unicode-range` inclusive intervals (CSS Fonts 4 §4.5).
    /// Empty means unrestricted (full Unicode codespace).
    unicode_ranges: Vec<(u32, u32)>,
    /// Face index inside a TTC/OTC collection (0 for standalone SFNT).
    font_index: u32,
    /// CSS `@font-face` `font-display` loading strategy (CSS Fonts 4 §4.9).
    font_display: crate::color::FontDisplay,
    /// Whether the default instance declares itself italic (as opposed to
    /// oblique): OS/2 italic class without an oblique angle.
    default_italic: bool,
    /// CSS `@font-face` `font-style` descriptor (CSS Fonts 4 §4.4).
    style_descriptor: FaceStyleDescriptor,
    /// CSS `@font-face` `font-variation-settings` descriptor axes
    /// (CSS Fonts 4 §4.3), applied over property-implied axes and under the
    /// `font-variation-settings` property.
    descriptor_variations: Vec<Variation>,
    /// The style-relevant `fvar` axes the face declares.
    axes: FaceAxes,
    /// What an `@font-face` rule declares about shaping and metrics.
    author: AuthorDescriptors,
    /// Whether this is an invisible fallback face: it measures like the face it
    /// was copied from, covers every character, and draws no ink.
    blank: bool,
}

/// `@font-face` descriptors that change how a face shapes and measures.
#[derive(Debug, Clone, Default)]
struct AuthorDescriptors {
    /// Metric overrides and `size-adjust` (CSS Fonts 5 §2).
    overrides: MetricOverrides,
    /// `font-feature-settings` (CSS Fonts 4 §4.7).
    features: FeatureSettings,
    /// `font-language-override` (CSS Fonts 4 §4.7).
    language_override: Option<[u8; 4]>,
    /// Whether an `@font-face` rule defined the face, rather than the platform.
    authored: bool,
    /// Whether a `font-weight` descriptor fixed [`Face::weight_range`].
    weight_declared: bool,
}

/// The style-relevant `fvar` axes one face declares (CSS Fonts 4 §7.2).
#[derive(Debug, Clone, Copy, Default)]
struct FaceAxes {
    /// `slnt` axis range in design units (degrees, counter-clockwise
    /// positive), when the face declares one.
    slnt_range: Option<(f64, f64)>,
    /// Whether the face declares an `ital` axis.
    ital: bool,
    /// `wght` axis presence; a variable weight face never gets synthetic bold
    /// because clamping into its range is the face's own rendering of the
    /// request (CSS Fonts 4 §7.3).
    wght: bool,
}

/// `@font-face` `font-style` descriptor as it affects matching and the slant
/// axes (CSS Fonts 4 §4.4). `Auto` leaves the face's own attributes and axis
/// ranges in force.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FaceStyleDescriptor {
    /// No descriptor, or `auto`: matching uses the face's own style and the
    /// full `slnt`/`ital` axis ranges without clamping.
    Auto,
    /// `normal`: an upright face (oblique angle `0deg`).
    Normal,
    /// `italic`.
    Italic,
    /// `oblique` with an inclusive angle range in CSS degrees
    /// (clockwise-positive; a single angle is the degenerate range).
    Oblique(f64, f64),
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
        Self::from_blob_named(Blob::from(bytes.to_vec()), index, family_override)
    }

    /// Parses font `index` from a shared [`Blob`] without copying the underlying
    /// font bytes, so multiple faces from one `.ttc`/`.otc` collection share a
    /// single allocation.
    ///
    /// # Errors
    /// Returns [`TextError::InvalidFont`] when Skrifa cannot read the face.
    pub(crate) fn from_blob_named(
        blob: Blob,
        index: u32,
        family_override: Option<String>,
    ) -> Result<Self, TextError> {
        let font = Font::new(blob, index).ok_or(TextError::InvalidFont)?;
        let attrs = font.default_attributes();
        let (ascent, descent, line_gap) = line_metrics(&font);
        // An `@font-face` rule may name its family with the empty string
        // (CSS Fonts 4 §4.2), so any given name replaces the font's own.
        let family = family_override
            .or_else(|| font_name(&font, NameId::TYPOGRAPHIC_FAMILY_NAME))
            .or_else(|| font_name(&font, NameId::FAMILY_NAME))
            .unwrap_or_default();
        let postscript = font_name(&font, NameId::POSTSCRIPT_NAME).unwrap_or_default();
        let upem = font.units_per_em();
        let generics = GenericFamily::classify(&family, &postscript);
        let ascii_mask = ascii_coverage_mask(&font, &[]);
        let weight = css_weight(attrs.weight.value());
        let weight_range =
            font.axes()
                .get_by_tag(Tag::new(b"wght"))
                .map_or((weight, weight), |axis| {
                    let lo = css_weight(axis.min_value());
                    let hi = css_weight(axis.max_value());
                    (lo.min(hi), lo.max(hi))
                });
        let stretch = f64::from(attrs.width.percentage());
        let stretch_range =
            font.axes()
                .get_by_tag(Tag::new(b"wdth"))
                .map_or((stretch, stretch), |axis| {
                    let lo = f64::from(axis.min_value());
                    let hi = f64::from(axis.max_value());
                    (lo.min(hi), lo.max(hi))
                });
        let axes = FaceAxes {
            slnt_range: font.axes().get_by_tag(Tag::new(b"slnt")).map(|axis| {
                let lo = f64::from(axis.min_value());
                let hi = f64::from(axis.max_value());
                (lo.min(hi), lo.max(hi))
            }),
            ital: font.axes().get_by_tag(Tag::new(b"ital")).is_some(),
            wght: font.axes().get_by_tag(Tag::new(b"wght")).is_some(),
        };
        Ok(Self {
            font,
            family,
            postscript,
            generics,
            weight,
            weight_range,
            stretch,
            stretch_range,
            italic: matches!(attrs.style, Style::Italic | Style::Oblique(_)),
            upem,
            ascent,
            descent,
            line_gap,
            ascii_mask,
            unicode_ranges: Vec::new(),
            font_index: index,
            font_display: crate::color::FontDisplay::Auto,
            default_italic: matches!(attrs.style, Style::Italic),
            style_descriptor: FaceStyleDescriptor::Auto,
            descriptor_variations: Vec::new(),
            axes,
            author: AuthorDescriptors::default(),
            blank: false,
        })
    }

    pub(crate) fn font_ref(&self) -> &Font {
        &self.font
    }

    pub(crate) fn font_index(&self) -> u32 {
        self.font_index
    }

    /// Sets the `@font-face` `font-display` strategy (CSS Fonts 4 §4.9).
    #[must_use]
    pub fn with_font_display(mut self, display: crate::color::FontDisplay) -> Self {
        self.font_display = display;
        self
    }

    /// Sets the `@font-face` `font-style` descriptor (CSS Fonts 4 §4.4).
    ///
    /// An `italic` or `oblique` descriptor also marks the face slanted for
    /// matching, the way an author declares an upright-defaulting variable
    /// face as this family's italic member.
    #[must_use]
    pub fn with_style_descriptor(mut self, descriptor: FaceStyleDescriptor) -> Self {
        self.style_descriptor = descriptor;
        match descriptor {
            FaceStyleDescriptor::Italic => self.italic = true,
            FaceStyleDescriptor::Oblique(min_deg, max_deg) => {
                self.italic = min_deg != 0.0 || max_deg != 0.0;
            }
            FaceStyleDescriptor::Normal => self.italic = false,
            FaceStyleDescriptor::Auto => {}
        }
        self
    }

    /// Sets the `@font-face` `font-variation-settings` descriptor
    /// (CSS Fonts 4 §4.3).
    #[must_use]
    pub fn with_variation_descriptor(mut self, variations: Vec<Variation>) -> Self {
        self.descriptor_variations = variations;
        self
    }

    /// Marks the face as defined by an `@font-face` rule. Such a family hides a
    /// platform family of the same name, and its later rules take precedence
    /// over earlier ones with the same style (CSS Fonts 4 §4.2, §5.2).
    #[must_use]
    pub fn with_author_origin(mut self) -> Self {
        self.author.authored = true;
        self
    }

    /// Sets the `@font-face` `font-weight` descriptor range (CSS Fonts 4 §4.4),
    /// which also bounds the `wght` axis.
    #[must_use]
    pub fn with_weight_range(mut self, from: u16, to: u16) -> Self {
        self.weight_range = (from.min(to), from.max(to));
        self.author.weight_declared = true;
        self
    }

    /// Sets the `@font-face` `font-stretch` descriptor range in percent
    /// (CSS Fonts 4 §4.4), which also bounds the `wdth` axis.
    #[must_use]
    pub fn with_stretch_range(mut self, from: f64, to: f64) -> Self {
        self.stretch_range = (from.min(to), from.max(to));
        self
    }

    /// Sets the metric override descriptors (CSS Fonts 5 §2).
    #[must_use]
    pub fn with_metric_overrides(mut self, overrides: MetricOverrides) -> Self {
        self.author.overrides = overrides;
        self
    }

    /// Sets the `@font-face` `font-feature-settings` descriptor.
    #[must_use]
    pub fn with_feature_descriptor(mut self, features: FeatureSettings) -> Self {
        self.author.features = features;
        self
    }

    /// Sets the `@font-face` `font-language-override` descriptor.
    #[must_use]
    pub fn with_language_override(mut self, tag: [u8; 4]) -> Self {
        self.author.language_override = Some(tag);
        self
    }

    /// The `size-adjust` descriptor as a factor, `1.0` when absent.
    #[must_use]
    pub fn size_adjust(&self) -> f64 {
        self.author.overrides.size_adjust.unwrap_or(1.0)
    }

    pub(crate) fn feature_descriptor(&self) -> &FeatureSettings {
        &self.author.features
    }

    pub(crate) fn language_override(&self) -> Option<[u8; 4]> {
        self.author.language_override
    }

    pub(crate) fn style_descriptor(&self) -> FaceStyleDescriptor {
        self.style_descriptor
    }

    /// Inclusive `font-stretch` range in percent (CSS Fonts 4 §5.2).
    pub(crate) fn stretch_range(&self) -> (f64, f64) {
        self.stretch_range
    }

    /// Oblique angles the `slnt` axis covers, in CSS degrees (clockwise).
    pub(crate) fn slant_axis_angles(&self) -> Option<(f64, f64)> {
        self.axes.slnt_range.map(|(lo, hi)| (-hi, -lo))
    }

    /// Ascent, descent (positive down), and line gap in CSS pixels at the used
    /// size `size_px`, with `MVAR` and the `@font-face` overrides applied.
    ///
    /// These are the used metrics of the face: line layout, decorations, and
    /// glyph placement all read them here. Ascent and descent are each rounded
    /// to a whole CSS pixel, as browsers do, so that a baseline lies on the
    /// pixel grid. The line gap is used as stated, and advances are not read
    /// here and stay fractional.
    ///
    /// Spec: CSS 2.2 §10.8.1 leaves the source of a font's ascent and descent
    /// to the UA; CSS Fonts 5 §2.1 makes an override a percentage of the used
    /// font size, which `size-adjust` has already scaled.
    #[must_use]
    pub fn line_metrics_px(&self, size_px: f64, variations: &[Variation]) -> (f64, f64, f64) {
        let (ascent, descent, gap) = self.instance_line_box(variations);
        let pick = |override_ratio: Option<f64>, units: f64| {
            override_ratio.map_or_else(|| self.scale_px(units, size_px), |ratio| ratio * size_px)
        };
        (
            pick(self.author.overrides.ascent, ascent).round(),
            pick(self.author.overrides.descent, descent.abs()).round(),
            pick(self.author.overrides.line_gap, gap),
        )
    }

    /// Whether the face can render a slanted (`italic` or `oblique`) request
    /// without synthesis: a slanted default instance, an `ital` or `slnt`
    /// axis, or an `@font-face` descriptor that declares it slanted.
    #[must_use]
    pub fn supports_slant(&self) -> bool {
        match self.style_descriptor {
            FaceStyleDescriptor::Normal => false,
            FaceStyleDescriptor::Italic => true,
            FaceStyleDescriptor::Oblique(min_deg, max_deg) => min_deg != 0.0 || max_deg != 0.0,
            FaceStyleDescriptor::Auto => {
                self.italic
                    || self.axes.ital
                    || self
                        .axes
                        .slnt_range
                        .is_some_and(|(lo, hi)| lo != 0.0 || hi != 0.0)
            }
        }
    }

    /// Whether the face renders every weight request with its own `wght` axis.
    /// A `font-weight` descriptor bounds the axis, so requests beyond it still
    /// need synthesis (CSS Fonts 4 §4.4, §7.3).
    #[must_use]
    pub fn has_free_weight_axis(&self) -> bool {
        self.axes.wght && !self.author.weight_declared
    }

    /// Whether the face renders a true italic design (an `ital` axis, an
    /// italic default instance, or an `italic` `@font-face` descriptor), as
    /// opposed to an oblique-only slant (CSS Fonts 4 §5.2).
    #[must_use]
    pub fn italic_capable(&self) -> bool {
        match self.style_descriptor {
            FaceStyleDescriptor::Italic => true,
            FaceStyleDescriptor::Normal | FaceStyleDescriptor::Oblique(..) => false,
            FaceStyleDescriptor::Auto => self.axes.ital || self.default_italic,
        }
    }

    /// Whether the face can render an upright (`font-style: normal`) request:
    /// an upright default instance, an axis that reaches the upright pole, or
    /// an `@font-face` descriptor range containing `0deg`.
    #[must_use]
    pub fn supports_upright(&self) -> bool {
        match self.style_descriptor {
            FaceStyleDescriptor::Normal => true,
            FaceStyleDescriptor::Italic => false,
            FaceStyleDescriptor::Oblique(min_deg, max_deg) => {
                min_deg.min(max_deg) <= 0.0 && 0.0 <= min_deg.max(max_deg)
            }
            FaceStyleDescriptor::Auto => {
                !self.italic
                    || self.axes.ital
                    || self
                        .axes
                        .slnt_range
                        .is_some_and(|(lo, hi)| lo <= 0.0 && hi >= 0.0)
            }
        }
    }

    /// Design-axis locations for `query` on this face.
    ///
    /// Spec: CSS Fonts 4 §7.1 and §7.2. Applied low to high, later values
    /// superseding earlier ones per axis:
    /// 1. axes the high-level properties imply — `wght` from `font-weight`,
    ///    `wdth` from `font-stretch`, `opsz` from the used size
    ///    (`font-optical-sizing: auto`), and the slant axes from `font-style`:
    ///    `italic` sets `ital 1` on a face with an `ital` axis and otherwise
    ///    `slnt` at the default oblique angle; `oblique <angle>` sets `slnt`
    ///    to the negated CSS angle (OpenType `slnt` is counter-clockwise
    ///    positive), clamped into the `@font-face` `font-style` descriptor
    ///    range when one is declared (CSS Fonts 4 §4.4);
    /// 2. the `@font-face` `font-variation-settings` descriptor (§4.3);
    /// 3. the `font-variation-settings` property (§8.2).
    ///
    /// Axes the face lacks are dropped and out-of-range values are clamped by
    /// the font when the instance is built.
    #[must_use]
    pub fn resolve_variations(&self, query: &FontQuery) -> Vec<Variation> {
        let mut axes = query.resolved_variations_base();
        // Spec: CSS Fonts 4 §7.2 — the values the properties imply are clamped
        // to the ranges the `@font-face` descriptors declare.
        for (tag, value) in &mut axes {
            match tag.as_str() {
                AXIS_WEIGHT => {
                    let (lo, hi) = self.weight_range;
                    *value = value.clamp(f32::from(lo), f32::from(hi));
                }
                AXIS_WIDTH => {
                    let (lo, hi) = self.stretch_range;
                    *value = value.clamp(axis_number(lo), axis_number(hi));
                }
                _ => {}
            }
        }
        self.push_slant_axes(query, &mut axes);
        axes.extend(self.descriptor_variations.iter().cloned());
        axes.extend(query.variations.iter().cloned());
        // Deterministic last-wins per axis, preserving first-seen order.
        let mut out: Vec<Variation> = Vec::with_capacity(axes.len());
        for (tag, value) in axes {
            if let Some(slot) = out.iter_mut().find(|(seen, _)| *seen == tag) {
                slot.1 = value;
            } else {
                out.push((tag, value));
            }
        }
        out
    }

    /// Pushes the `font-style`-implied slant axes for `query`.
    ///
    /// Spec: CSS Fonts 4 §7.2 — `font-style` *pins* both slant axes rather
    /// than only moving the active one, because a face's `ital` or `slnt`
    /// default need not be the upright pole: `normal` implies `ital 0` and
    /// `slnt 0`, `italic` implies `ital 1` (falling back to the default
    /// oblique angle on a `slnt`-only face), and `oblique <angle>` implies
    /// `ital 0` with `slnt` at the negated CSS angle (OpenType `slnt` is
    /// counter-clockwise positive). A `normal` `@font-face` `font-style`
    /// descriptor declares the face upright outright, so every request pins
    /// both axes to `0` and synthesis provides any slant (§4.4; WPT
    /// `variations/font-slant-2c`, `font-slant-3`); an `oblique` descriptor
    /// clamps the requested angle into its range.
    fn push_slant_axes(&self, query: &FontQuery, axes: &mut Vec<Variation>) {
        let has_slnt = self.axes.slnt_range.is_some();
        let mut pin = |tag: &str, value: f64| {
            axes.push((tag.to_owned(), axis_number(value)));
        };
        if matches!(self.style_descriptor, FaceStyleDescriptor::Normal) {
            if self.axes.ital {
                pin(AXIS_ITALIC, 0.0);
            }
            if has_slnt {
                pin(AXIS_SLANT, 0.0);
            }
            return;
        }
        let oblique = match (query.italic, query.oblique_deg) {
            // `font-style: oblique <angle>` (the bare keyword carries 14deg).
            (_, Some(angle)) => Some(angle),
            // `font-style: italic` picks the `ital` axis when the face has
            // one, and otherwise behaves as the default oblique angle on a
            // `slnt` face (§7.2, §5.2; WPT `variations/ital-variable`).
            (true, None) => {
                if self.axes.ital {
                    pin(AXIS_ITALIC, 1.0);
                    if has_slnt {
                        pin(AXIS_SLANT, 0.0);
                    }
                    return;
                }
                Some(crate::color::DEFAULT_OBLIQUE_DEG)
            }
            (false, None) => None,
        };
        let Some(angle) = oblique else {
            // `font-style: normal` pins both axes to the upright pole.
            if self.axes.ital {
                pin(AXIS_ITALIC, 0.0);
            }
            if has_slnt {
                pin(AXIS_SLANT, 0.0);
            }
            return;
        };
        if !angle.is_finite() {
            return;
        }
        if !has_slnt {
            // An `ital`-only face renders a non-zero oblique request with its
            // italic design (§7.2).
            if self.axes.ital {
                pin(AXIS_ITALIC, if angle == 0.0 { 0.0 } else { 1.0 });
            }
            return;
        }
        let clamped = match self.style_descriptor {
            FaceStyleDescriptor::Oblique(min_deg, max_deg) => {
                angle.clamp(min_deg.min(max_deg), min_deg.max(max_deg))
            }
            _ => angle,
        };
        if self.axes.ital {
            pin(AXIS_ITALIC, 0.0);
        }
        pin(AXIS_SLANT, -clamped);
    }

    /// Configured `@font-face` `font-display` strategy.
    #[must_use]
    pub fn font_display(&self) -> crate::color::FontDisplay {
        self.font_display
    }

    /// Restricts this face's effective character coverage to `ranges` (inclusive
    /// Unicode scalar intervals). Empty `ranges` clears the restriction.
    ///
    /// Spec: CSS Fonts 4 §4.5 (`unicode-range` descriptor).
    #[must_use]
    pub fn with_unicode_ranges(mut self, ranges: Vec<(u32, u32)>) -> Self {
        self.unicode_ranges = ranges;
        self.ascii_mask = if self.blank {
            ascii_range_mask(&self.unicode_ranges)
        } else {
            ascii_coverage_mask(&self.font, &self.unicode_ranges)
        };
        self
    }

    /// The invisible fallback face that stands in for `family` while its
    /// download is in the block period: this face's metrics, no ink, and every
    /// character, so private-use icon code points stay invisible too.
    ///
    /// Spec: CSS Fonts 4 §4.9 (an "invisible fallback font face").
    #[must_use]
    pub fn invisible_fallback(&self, family: &str) -> Self {
        let mut face = self.clone();
        family.clone_into(&mut face.family);
        face.generics = Vec::new();
        face.blank = true;
        face.ascii_mask = ascii_range_mask(&face.unicode_ranges);
        face
    }

    /// Configured `@font-face` `unicode-range` intervals (empty = full codespace).
    #[must_use]
    pub fn unicode_ranges(&self) -> &[(u32, u32)] {
        &self.unicode_ranges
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

    /// Inclusive CSS weight range `[min, max]` supported by this face (CSS Fonts 4 §5.2).
    #[must_use]
    pub fn weight_range(&self) -> (u16, u16) {
        self.weight_range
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

    /// Horizontal line metrics in font units at the default location.
    /// Descent is negative or zero. Use [`instance_line_box`](Self::instance_line_box)
    /// for a variation instance, where `MVAR` can move these.
    #[must_use]
    pub fn line_box(&self) -> (f64, f64, f64) {
        (self.ascent, self.descent, self.line_gap)
    }

    /// Horizontal line metrics in font units at `variations`, with `MVAR`
    /// applied. Descent is negative or zero.
    ///
    /// Spec: OpenType `MVAR`; CSS Fonts 4 §7.2 resolves variation values before
    /// font metrics are read.
    #[must_use]
    pub fn instance_line_box(&self, variations: &[Variation]) -> (f64, f64, f64) {
        line_metrics(&self.instantiate(variations))
    }

    /// Scales a font-unit distance to CSS pixels at `size_px`.
    #[must_use]
    pub fn scale_px(&self, font_units: f64, size_px: f64) -> f64 {
        let upem = f64::from(self.upem.max(1));
        font_units * size_px / upem
    }

    /// Whether every non-ignorable scalar in `text` falls within this face's
    /// `unicode-range` (CSS Fonts 4 §4.5) and has a cmap entry.
    ///
    /// A variation sequence is covered only when the font maps that sequence.
    /// Glyph 0 is unmapped, matching Skrifa.
    #[must_use]
    pub fn covers(&self, text: &str) -> bool {
        if let [byte] = text.as_bytes()
            && *byte < 128
        {
            return ((self.ascii_mask >> u32::from(*byte)) & 1) != 0;
        }
        if !self.unicode_ranges.is_empty()
            && !text.chars().all(|ch| {
                is_default_ignorable(ch)
                    || is_variation_selector(ch)
                    || in_unicode_ranges(u32::from(ch), &self.unicode_ranges)
            })
        {
            return false;
        }
        self.blank || font_covers(&self.font, text)
    }

    /// The box enclosing every glyph of the default instance (`head`), in font
    /// units with `y` up: `(x_min, y_min, x_max, y_max)`.
    #[must_use]
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        let bounds = &self.font.metrics().bounds;
        (
            bounds.x_min.to_f64(),
            bounds.y_min.to_f64(),
            bounds.x_max.to_f64(),
            bounds.y_max.to_f64(),
        )
    }

    /// Advance of glyph 0 in font units, used when a missing-glyph sentinel has no width.
    #[must_use]
    pub fn notdef_advance(&self) -> f64 {
        f64::from(self.font.glyph_metrics().h_advance(GlyphId::NOTDEF))
    }

    /// The face at `variations`, or the default instance when the list is empty
    /// or the face declares no variation axes.
    ///
    /// Spec: CSS Fonts 4 §8.2 leaves clamping to the font; the builder clamps
    /// each value to its axis range and ignores axes the face does not define.
    #[must_use]
    pub fn instantiate(&self, variations: &[Variation]) -> Font {
        if variations.is_empty() || !self.is_variable() {
            return self.font.clone();
        }
        self.font
            .instance_builder()
            .variations(variations.iter().map(|(tag, value)| (tag.as_str(), *value)))
            .build()
    }

    /// Whether the face declares variation axes (`fvar`).
    #[must_use]
    pub fn is_variable(&self) -> bool {
        !self.font.axes().is_empty()
    }

    /// Horizontal advance of `glyph_id` in CSS pixels at `size_px` under `variations`,
    /// matching the instance used by [`shape_text`](crate::shape_text) and
    /// [`write_glyph_outline`](Self::write_glyph_outline).
    #[must_use]
    pub fn glyph_advance_px(
        &self,
        glyph_id: u32,
        size_px: f64,
        variations: &[Variation],
    ) -> Option<f64> {
        if glyph_id == u32::MAX || !size_px.is_finite() || size_px <= 0.0 {
            return None;
        }
        let upem = f64::from(self.upem.max(1));
        let font = self.instantiate(variations);
        let adv = f64::from(font.glyph_metrics().h_advance(GlyphId::new(glyph_id)));
        Some(adv * (size_px / upem))
    }

    /// Draws `glyph_id` at `size_px` into `sink`, in CSS pixels, `y` down from the
    /// glyph origin on the alphabetic baseline.
    ///
    /// `variations` selects the same instance shaping used, so the outline matches
    /// the glyphs `ae-layout` positioned. Returns `false` when the face has no
    /// outline for `glyph_id`, when the size is not a positive finite length at or
    /// below 16384 px per em, or when the scaler rejects the glyph; a
    /// mapped-but-empty glyph (a space) returns `true` and emits nothing.
    ///
    /// The face owns the only font stack: callers rasterize these commands rather
    /// than parsing font bytes themselves.
    pub fn write_glyph_outline(
        &self,
        glyph_id: u32,
        size_px: f64,
        variations: &[Variation],
        sink: &mut dyn OutlineSink,
    ) -> bool {
        if glyph_id == u32::MAX
            || !size_px.is_finite()
            || size_px <= 0.0
            || size_px > f64::from(MAX_OUTLINE_PPEM)
        {
            return false;
        }
        if self.blank {
            return true;
        }
        let ppem = narrow_ppem(size_px);
        let font = self.instantiate(variations);
        let Some(glyph) = font.outline_glyphs().get(GlyphId::new(glyph_id)) else {
            return false;
        };
        // The instance already carries the variation coordinates, so the scaler
        // draws the same glyphs shaping measured; only the size is chosen here.
        let options = DrawOptions::new().with_ppem(Some(ppem));
        let mut pen = SinkPen { sink };
        glyph.draw(&options, DrawMemory::Scratch, &mut pen).is_ok()
    }
}

/// Receiver for glyph outline commands in CSS pixels, `y` down.
///
/// The coordinates are the glyph origin's device-pixel frame: `(0, 0)` is the pen
/// position on the alphabetic baseline.
pub trait OutlineSink {
    /// Starts a new subpath.
    fn move_to(&mut self, x: f64, y: f64);
    /// Adds a straight segment.
    fn line_to(&mut self, x: f64, y: f64);
    /// Adds a quadratic Bézier segment.
    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64);
    /// Adds a cubic Bézier segment.
    fn cubic_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64);
    /// Closes the current subpath.
    fn close(&mut self);
}

/// One collected outline segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutlineCommand {
    /// Starts a new subpath.
    MoveTo {
        /// Origin `x` in CSS pixels.
        x: f64,
        /// Origin `y` in CSS pixels, `y` down.
        y: f64,
    },
    /// Straight segment endpoint.
    LineTo {
        /// Endpoint `x`.
        x: f64,
        /// Endpoint `y`.
        y: f64,
    },
    /// Quadratic segment.
    QuadTo {
        /// Control point `x`.
        cx: f64,
        /// Control point `y`.
        cy: f64,
        /// Endpoint `x`.
        x: f64,
        /// Endpoint `y`.
        y: f64,
    },
    /// Cubic segment.
    CubicTo {
        /// First control point `x`.
        c1x: f64,
        /// First control point `y`.
        c1y: f64,
        /// Second control point `x`.
        c2x: f64,
        /// Second control point `y`.
        c2y: f64,
        /// Endpoint `x`.
        x: f64,
        /// Endpoint `y`.
        y: f64,
    },
    /// Closes the current subpath.
    Close,
}

/// One glyph outline collected in paint order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlyphOutline {
    commands: Vec<OutlineCommand>,
}

impl GlyphOutline {
    /// Collected commands.
    #[must_use]
    pub fn commands(&self) -> &[OutlineCommand] {
        &self.commands
    }

    /// Smallest `y` any on-curve or control point reaches, or `None` without ink.
    pub(crate) fn top(&self) -> Option<f64> {
        self.commands
            .iter()
            .filter_map(|command| match *command {
                OutlineCommand::MoveTo { y, .. } | OutlineCommand::LineTo { y, .. } => Some(y),
                OutlineCommand::QuadTo { cy, y, .. } => Some(cy.min(y)),
                OutlineCommand::CubicTo { c1y, c2y, y, .. } => Some(c1y.min(c2y).min(y)),
                OutlineCommand::Close => None,
            })
            .reduce(f64::min)
    }

    /// Whether the glyph has no ink (a space, or a face without an outline).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

impl OutlineSink for GlyphOutline {
    fn move_to(&mut self, x: f64, y: f64) {
        self.commands.push(OutlineCommand::MoveTo { x, y });
    }

    fn line_to(&mut self, x: f64, y: f64) {
        self.commands.push(OutlineCommand::LineTo { x, y });
    }

    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        self.commands.push(OutlineCommand::QuadTo { cx, cy, x, y });
    }

    fn cubic_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        self.commands.push(OutlineCommand::CubicTo {
            c1x,
            c1y,
            c2x,
            c2y,
            x,
            y,
        });
    }

    fn close(&mut self) {
        self.commands.push(OutlineCommand::Close);
    }
}

/// Bridges Skrifa's `y`-up pen to an [`OutlineSink`] in this crate's `y`-down frame.
struct SinkPen<'a> {
    sink: &'a mut dyn OutlineSink,
}

impl OutlinePen for SinkPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.sink.move_to(f64::from(x), -f64::from(y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.sink.line_to(f64::from(x), -f64::from(y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.sink
            .quad_to(f64::from(cx0), -f64::from(cy0), f64::from(x), -f64::from(y));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.sink.cubic_to(
            f64::from(cx0),
            -f64::from(cy0),
            f64::from(cx1),
            -f64::from(cy1),
            f64::from(x),
            -f64::from(y),
        );
    }

    fn close(&mut self) {
        self.sink.close();
    }
}

/// Narrows a used font size to the `f32` pixels-per-em the scaler takes.
fn narrow_ppem(size_px: f64) -> f32 {
    #[allow(clippy::cast_possible_truncation)] // bounded by MAX_OUTLINE_PPEM above
    let ppem = size_px as f32;
    ppem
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
    by_family: std::collections::HashMap<String, Vec<usize>>,
    by_generic: [Vec<usize>; GenericFamily::ALL.len()],
    feature_values: FontFeatureValues,
}

impl FontSet {
    /// The deterministic user-agent families, shared by layout, hit testing
    /// and rasterization. Aux Sans is the default and Aux Mono handles the
    /// monospace generics. Clones can add authored faces independently.
    ///
    /// Spec: CSS Fonts 4 §2.1.5 and §5.2.
    ///
    /// # Errors
    /// Returns a font error if either embedded face fails to assemble or parse.
    pub fn builtin() -> Result<Self, TextError> {
        static BUILTIN: std::sync::OnceLock<FontSet> = std::sync::OnceLock::new();
        if let Some(set) = BUILTIN.get() {
            return Ok(set.clone());
        }
        let sans = Face::from_bytes(&builtin_sans_font()?, 0)?;
        let sans_bold = Face::from_bytes(&crate::builtin::builtin_bold_font(false)?, 0)?;
        let mono = Face::builtin()?;
        let mono_bold = Face::from_bytes(&crate::builtin::builtin_bold_font(true)?, 0)?;
        Ok(BUILTIN
            .get_or_init(|| Self::new(vec![sans, sans_bold, mono, mono_bold]))
            .clone())
    }

    #[must_use]
    pub fn new(faces: Vec<Face>) -> Self {
        let mut set = Self {
            faces: Vec::with_capacity(faces.len()),
            by_family: std::collections::HashMap::new(),
            by_generic: std::array::from_fn(|_| Vec::new()),
            feature_values: FontFeatureValues::default(),
        };
        for face in faces {
            set.push(face);
        }
        set
    }

    /// Appends a face. Equal matches keep the earlier face.
    ///
    /// [`Self::match_family`] breaks ties by document order, so the user-agent
    /// face stays first and an authored `@font-face` is appended after it.
    pub fn push(&mut self, face: Face) {
        let index = self.faces.len();
        self.by_family
            .entry(face.family.to_ascii_lowercase())
            .or_default()
            .push(index);
        // Generic families are the user agent's choice of installed faces, so
        // an `@font-face` name never makes a face generic (CSS Fonts 4 §2.1.5).
        if !face.author.authored {
            for generic in &face.generics {
                self.by_generic[generic.index()].push(index);
            }
        }
        self.faces.push(face);
    }

    /// Installs the document's `@font-feature-values` definitions.
    pub fn set_feature_values(&mut self, values: FontFeatureValues) {
        self.feature_values = values;
    }

    pub(crate) fn feature_values(&self) -> &FontFeatureValues {
        &self.feature_values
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
    /// When no entry matches, matches `query`'s weight/italic/stretch within
    /// the user agent's default family (the family of `faces[0]`), falling back
    /// to `Some(0)` if that lookup is empty.
    ///
    /// Spec: CSS Fonts 4 §5.2 (matching font styles).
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
        let default_family = self.faces[0].family.to_ascii_lowercase();
        if let Some(matches) = self.by_family.get(&default_family)
            && !matches.is_empty()
            && let Some(index) = best_match(&self.faces, matches, query, None)
        {
            return Some(index);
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
        Some(self.face_for_cluster_with_primary(primary, query, grapheme))
    }

    /// The first available font: the first listed family's best face whose
    /// `unicode-range` includes U+0020, whether or not it has that glyph.
    ///
    /// Spec: CSS Fonts 4 §5.2 ("first available font"). It supplies the strut
    /// and every font-relative length.
    #[must_use]
    pub fn first_available(&self, query: &FontQuery) -> Option<usize> {
        let has_space = |index: &usize| {
            let ranges = &self.faces[*index].unicode_ranges;
            ranges.is_empty() || in_unicode_ranges(0x20, ranges)
        };
        for family in &query.families {
            let (candidates, generic) = self.family_candidates(family);
            let eligible = candidates.into_iter().filter(has_space);
            if let Some(index) = best_match_iter(&self.faces, eligible, query, generic) {
                return Some(index);
            }
        }
        self.match_family(&FontQuery {
            families: Vec::new(),
            ..query.clone()
        })
    }

    /// Ascent, descent, and line gap of the first available font in CSS pixels
    /// at the computed size `font_size`.
    ///
    /// Spec: CSS 2.2 §10.8.1 — the strut has the font and line height of the
    /// element, and CSS Fonts 4 §5.2 selects which font that is.
    #[must_use]
    pub fn first_available_line(
        &self,
        query: &FontQuery,
        font_size: f64,
    ) -> Option<(f64, f64, f64)> {
        let index = self.first_available(query)?;
        let face = self.faces.get(index)?;
        let size = font_size * self.size_scale(index, query);
        Some(face.line_metrics_px(size, &face.resolve_variations(query)))
    }

    /// Used advance measure of the `'0'` (U+0030) glyph in CSS pixels at
    /// `font_size` for the first matched face covering `'0'`, or `None` when
    /// unavailable (caller falls back to `0.5em`).
    ///
    /// Spec: W3C CSS Values and Units Module Level 4 §6.1.1 (`ch` unit).
    #[must_use]
    pub fn ch_advance_px(&self, query: &FontQuery, font_size: f64) -> Option<f64> {
        self.font_unit_px(query, font_size, AdjustMetric::ChWidth)
    }

    /// The size in CSS pixels of the font-relative unit that `metric`
    /// describes, measured on the font in use at `font_size`, or `None` when
    /// no face can measure it.
    ///
    /// Spec: CSS Values 4 §6.1.1. `ex` and `cap` come from the first available
    /// font; `ch` and `ic` from the font that renders their reference glyph.
    #[must_use]
    pub fn font_unit_px(
        &self,
        query: &FontQuery,
        font_size: f64,
        metric: AdjustMetric,
    ) -> Option<f64> {
        if !(font_size.is_finite() && font_size > 0.0) {
            return None;
        }
        let measured = |reference: &str| {
            self.face_for_cluster(query, reference)
                .filter(|(_, missing)| !missing)
                .map(|(index, _)| index)
        };
        let index = match metric {
            AdjustMetric::ChWidth => measured("0")?,
            AdjustMetric::IcWidth | AdjustMetric::IcHeight => measured("\u{6C34}")?,
            AdjustMetric::ExHeight | AdjustMetric::CapHeight => self.first_available(query)?,
        };
        let face = self.faces.get(index)?;
        let aspect = face.aspect_value(metric, &face.resolve_variations(query))?;
        let px = aspect * font_size * self.size_scale(index, query);
        (px.is_finite() && px > 0.0).then_some(px)
    }

    pub(crate) fn face_covers(&self, index: usize, grapheme: &str) -> bool {
        self.faces
            .get(index)
            .is_some_and(|face| face.covers(grapheme))
    }

    pub(crate) fn face_for_cluster_with_primary(
        &self,
        primary: usize,
        query: &FontQuery,
        grapheme: &str,
    ) -> (usize, bool) {
        // A covering primary is also the face chosen for paint. Unlisted
        // fallback candidates must not displace it solely by weight.
        if self.faces[primary].covers(grapheme) {
            return (primary, false);
        }
        if let Some(index) = self.best_listed_covering(&query.families, query, grapheme) {
            return (index, false);
        }
        if let Some(index) = self.best_unlisted_covering(&query.families, query, grapheme) {
            return (index, false);
        }
        (primary, true)
    }

    fn best_in_family(&self, family: &str, query: &FontQuery) -> Option<usize> {
        let (candidates, generic) = self.family_candidates(family);
        best_match_iter(&self.faces, candidates.into_iter(), query, generic)
    }

    /// Faces a `font-family` entry names: a real family first, otherwise a
    /// generic keyword's faces. `@font-face` rules hide a platform family of the
    /// same name (CSS Fonts 4 §4.2).
    fn family_candidates(&self, family: &str) -> (Vec<usize>, Option<GenericFamily>) {
        let family = family.trim();
        let literal = family_name(family).to_ascii_lowercase();
        if let Some(named) = self.by_family.get(&literal)
            && !named.is_empty()
        {
            let authored: Vec<usize> = named
                .iter()
                .copied()
                .filter(|&index| self.faces[index].author.authored)
                .collect();
            return if authored.is_empty() {
                (named.clone(), None)
            } else {
                (authored, None)
            };
        }
        GenericFamily::parse(family).map_or((Vec::new(), None), |generic| {
            (self.by_generic[generic.index()].clone(), Some(generic))
        })
    }

    /// Best covering face from the first listed family that has one.
    ///
    /// Only faces with the width and slope the family's best match has take
    /// part: a character missing from that composite face is looked up in the
    /// next family rather than drawn from a differently styled face
    /// (CSS Fonts 4 §5.3 step 2).
    fn best_listed_covering(
        &self,
        families: &[String],
        query: &FontQuery,
        grapheme: &str,
    ) -> Option<usize> {
        families.iter().find_map(|family| {
            let (candidates, generic) = self.family_candidates(family);
            let best = best_match_iter(&self.faces, candidates.iter().copied(), query, generic)?;
            let covering = candidates.into_iter().filter(|&index| {
                let face = &self.faces[index];
                (generic.is_some() || same_width_and_slope(face, &self.faces[best], query))
                    && face.covers(grapheme)
            });
            best_match_iter(&self.faces, covering, query, generic)
        })
    }

    /// Best covering face that no listed family names.
    fn best_unlisted_covering(
        &self,
        families: &[String],
        query: &FontQuery,
        grapheme: &str,
    ) -> Option<usize> {
        let candidates = self.faces.iter().enumerate().filter_map(|(index, face)| {
            // Spec: CSS Fonts 4 §5.3 step 4 — installed font fallback never
            // reaches a face only an `@font-face` rule names.
            (!face.author.authored
                && !families.iter().any(|family| family_matches(face, family))
                && face.covers(grapheme))
            .then_some(index)
        });
        best_match_iter(&self.faces, candidates, query, None)
    }
}

/// Literal matching removes the CSS string delimiters that distinguish a
/// named family from a generic keyword. Generic matching keeps them.
pub(crate) fn family_name(family: &str) -> &str {
    family
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
        .unwrap_or(family)
}

/// Whether `family` (a `font-family` entry) selects `face` by name or by
/// generic classification.
fn family_matches(face: &Face, family: &str) -> bool {
    let family = family.trim();
    face.family.eq_ignore_ascii_case(family_name(family))
        || GenericFamily::parse(family).is_some_and(|generic| face.generics.contains(&generic))
}

/// Whether `names` contains `token` as a whole word, delimited by anything that
/// is not an ASCII alphanumeric.
fn has_token(names: &str, token: &str) -> bool {
    names
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word == token)
}

/// Preferred family rank for CSS Fonts 4 §2.1.5 generic family keywords.
/// Lower values win so platform UI generics (`system-ui`, `ui-sans-serif`,
/// `ui-serif`, `ui-monospace`, `ui-rounded`) resolve to the native platform
/// UI faces while `serif`/`sans-serif`/`monospace` keep their standard defaults.
pub(crate) fn generic_default_rank(family: &str, generic: Option<GenericFamily>) -> u8 {
    let Some(generic) = generic else {
        return 0;
    };
    let name = family.to_ascii_lowercase();
    match generic {
        GenericFamily::SansSerif => match name.as_str() {
            "helvetica" => 0,
            "arial" => 1,
            "liberation sans" | "dejavu sans" | "noto sans" => 2,
            _ => 3,
        },
        GenericFamily::UiSansSerif | GenericFamily::SystemUi => match name.as_str() {
            ".applesystemuifont" | "system font" | "sf pro" | "sf pro text" => 0,
            "helvetica" => 1,
            _ => 2,
        },
        GenericFamily::Serif => match name.as_str() {
            "times" => 0,
            "times new roman" => 1,
            "liberation serif" | "dejavu serif" | "noto serif" => 2,
            _ => 3,
        },
        GenericFamily::UiSerif => match name.as_str() {
            ".new york" | "new york" => 0,
            "times" => 1,
            "times new roman" => 2,
            "liberation serif" | "dejavu serif" | "noto serif" => 3,
            _ => 4,
        },
        GenericFamily::Monospace => match name.as_str() {
            "courier" => 0,
            "menlo" | "courier new" | "liberation mono" | "dejavu sans mono" => 1,
            _ => 2,
        },
        GenericFamily::UiMonospace => match name.as_str() {
            ".sf ns mono" | "sf mono" => 0,
            "menlo" => 1,
            "courier" => 2,
            _ => 3,
        },
        GenericFamily::UiRounded => match name.as_str() {
            ".sf ns rounded" | "sf pro rounded" | "sf rounded" => 0,
            _ => 1,
        },
        _ => 0,
    }
}

fn best_match(
    faces: &[Face],
    indexes: &[usize],
    query: &FontQuery,
    generic: Option<GenericFamily>,
) -> Option<usize> {
    best_match_iter(faces, indexes.iter().copied(), query, generic)
}

fn best_match_iter(
    faces: &[Face],
    indexes: impl Iterator<Item = usize>,
    query: &FontQuery,
    generic: Option<GenericFamily>,
) -> Option<usize> {
    let mut best: Option<(usize, (u8, StyleDistance))> = None;
    for index in indexes {
        let face = &faces[index];
        let rank = (
            generic_default_rank(&face.family, generic),
            style_distance(face, query),
        );
        // Spec: CSS Fonts 4 §5.2 — of `@font-face` rules with the same family
        // and style, the one defined last is checked first. Platform faces keep
        // their discovery order.
        let replace = best.is_none_or(|(_, previous)| {
            rank < previous || (rank == previous && face.author.authored)
        });
        if replace {
            best = Some((index, rank));
        }
    }
    best.map(|(index, _)| index)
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

fn in_unicode_ranges(code: u32, ranges: &[(u32, u32)]) -> bool {
    ranges
        .iter()
        .any(|&(start, end)| code >= start && code <= end)
}

/// Every ASCII code point inside `unicode_ranges`, all of them when empty.
fn ascii_range_mask(unicode_ranges: &[(u32, u32)]) -> u128 {
    (0u32..128)
        .filter(|&code| unicode_ranges.is_empty() || in_unicode_ranges(code, unicode_ranges))
        .fold(0, |mask, code| mask | (1u128 << code))
}

fn ascii_coverage_mask(font: &Font, unicode_ranges: &[(u32, u32)]) -> u128 {
    let cmap = font.charmap();
    let mut mask = 0u128;
    for code in 0u32..128 {
        if (unicode_ranges.is_empty() || in_unicode_ranges(code, unicode_ranges))
            && cmap.map_unicode(code).is_some()
        {
            mask |= 1u128 << code;
        }
    }
    mask
}

fn font_covers(font: &Font, text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    let cmap = font.charmap();
    if let Some(second) = chars.next()
        && is_variation_selector(second)
    {
        return cmap
            .map_unicode_variant(u32::from(first), u32::from(second))
            .is_some();
    }
    text.chars()
        .all(|ch| is_default_ignorable(ch) || cmap.map_unicode(u32::from(ch)).is_some())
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

struct DecodedWoffTable {
    tag: [u8; 4],
    checksum: u32,
    orig_len: u32,
    data: Vec<u8>,
}

fn write_sfnt_from_woff_tables(
    flavor: u32,
    num_tables: u16,
    needed_len: usize,
    sfnt_dir_end: usize,
    mut tables: Vec<DecodedWoffTable>,
) -> Result<Vec<u8>, TextError> {
    const SFNT_HEADER_LEN: usize = 12;
    const SFNT_RECORD_LEN: usize = 16;

    // OpenType table records must be ordered by ascending 4-byte tag.
    tables.sort_by_key(|table| table.tag);

    let mut out = vec![0u8; needed_len];
    let max_pow2 = num_tables.leading_zeros();
    let pow2 = 1u16.checked_shl(15 - max_pow2).unwrap_or(1);
    let search_range = pow2.saturating_mul(16);
    let entry_selector = u16::try_from(15 - max_pow2).unwrap_or(0);
    let range_shift = num_tables.saturating_mul(16).saturating_sub(search_range);

    out[0..4].copy_from_slice(&flavor.to_be_bytes());
    out[4..6].copy_from_slice(&num_tables.to_be_bytes());
    out[6..8].copy_from_slice(&search_range.to_be_bytes());
    out[8..10].copy_from_slice(&entry_selector.to_be_bytes());
    out[10..12].copy_from_slice(&range_shift.to_be_bytes());

    let mut data_offset = sfnt_dir_end;
    for (index, table) in tables.into_iter().enumerate() {
        let rec = SFNT_HEADER_LEN + index * SFNT_RECORD_LEN;
        let offset_u32 = u32::try_from(data_offset).map_err(|_| TextError::FontData)?;
        out[rec..rec + 4].copy_from_slice(&table.tag);
        out[rec + 4..rec + 8].copy_from_slice(&table.checksum.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&offset_u32.to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&table.orig_len.to_be_bytes());

        let data_len = table.data.len();
        out[data_offset..data_offset + data_len].copy_from_slice(&table.data);
        data_offset += (data_len + 3) & !3;
    }

    Ok(out)
}

/// Decodes a WOFF 1.0 font container into an OpenType/SFNT byte buffer using the
/// caller-supplied RFC 1950 zlib decompressor (`inflate`).
///
/// Spec: W3C WOFF File Format 1.0 §§4–5 (header, table directory, zlib-compressed
/// tables reconstructed into 4-byte-aligned OpenType SFNT records).
///
/// # Errors
/// Returns [`TextError::InvalidFont`] when the WOFF signature/reserved header is invalid, or
/// [`TextError::FontData`] when directory offsets, lengths, or decompressed sizes are corrupt.
pub fn decode_woff1_with<F, E>(bytes: &[u8], mut inflate: F) -> Result<Vec<u8>, TextError>
where
    F: FnMut(&[u8]) -> Result<Vec<u8>, E>,
{
    const WOFF_SIGNATURE: u32 = 0x774F_4646; // 'wOFF'
    const WOFF_HEADER_LEN: usize = 44;
    const WOFF_ENTRY_LEN: usize = 20;
    const SFNT_HEADER_LEN: usize = 12;
    const SFNT_RECORD_LEN: usize = 16;
    const MAX_DECOMPRESSED_SFNT_BYTES: usize = 64 * 1024 * 1024;

    if bytes.len() < WOFF_HEADER_LEN {
        return Err(TextError::InvalidFont);
    }
    let read_u16 = |offset: usize| -> Result<u16, TextError> {
        let slice = bytes.get(offset..offset + 2).ok_or(TextError::FontData)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    };
    let read_u32 = |offset: usize| -> Result<u32, TextError> {
        let slice = bytes.get(offset..offset + 4).ok_or(TextError::FontData)?;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };

    if read_u32(0)? != WOFF_SIGNATURE {
        return Err(TextError::InvalidFont);
    }
    let flavor = read_u32(4)?;
    let total_len = usize::try_from(read_u32(8)?).map_err(|_| TextError::FontData)?;
    if total_len != bytes.len() {
        return Err(TextError::FontData);
    }
    let num_tables = read_u16(12)?;
    if num_tables == 0 || read_u16(14)? != 0 {
        return Err(TextError::InvalidFont);
    }
    let total_sfnt_size = usize::try_from(read_u32(16)?).map_err(|_| TextError::FontData)?;
    if total_sfnt_size > MAX_DECOMPRESSED_SFNT_BYTES {
        return Err(TextError::FontData);
    }

    let table_count = usize::from(num_tables);
    let dir_end = WOFF_HEADER_LEN
        .checked_add(
            table_count
                .checked_mul(WOFF_ENTRY_LEN)
                .ok_or(TextError::FontData)?,
        )
        .ok_or(TextError::FontData)?;
    if dir_end > bytes.len() {
        return Err(TextError::FontData);
    }

    let sfnt_dir_end = SFNT_HEADER_LEN
        .checked_add(
            table_count
                .checked_mul(SFNT_RECORD_LEN)
                .ok_or(TextError::FontData)?,
        )
        .ok_or(TextError::FontData)?;

    let mut tables = Vec::with_capacity(table_count);
    let mut needed_len = sfnt_dir_end;
    for index in 0..table_count {
        let base = WOFF_HEADER_LEN + index * WOFF_ENTRY_LEN;
        let tag_slice = bytes.get(base..base + 4).ok_or(TextError::FontData)?;
        let tag = [tag_slice[0], tag_slice[1], tag_slice[2], tag_slice[3]];
        let offset = usize::try_from(read_u32(base + 4)?).map_err(|_| TextError::FontData)?;
        let comp_len = usize::try_from(read_u32(base + 8)?).map_err(|_| TextError::FontData)?;
        let orig_len_u32 = read_u32(base + 12)?;
        let orig_len = usize::try_from(orig_len_u32).map_err(|_| TextError::FontData)?;
        let checksum = read_u32(base + 16)?;

        if comp_len > orig_len || orig_len > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
        let src_end = offset.checked_add(comp_len).ok_or(TextError::FontData)?;
        let src = bytes.get(offset..src_end).ok_or(TextError::FontData)?;
        let data = if comp_len < orig_len {
            let inflated = inflate(src).map_err(|_| TextError::FontData)?;
            if inflated.len() != orig_len {
                return Err(TextError::FontData);
            }
            inflated
        } else {
            src.to_vec()
        };
        let padded = (orig_len + 3) & !3;
        needed_len = needed_len.checked_add(padded).ok_or(TextError::FontData)?;
        if needed_len > MAX_DECOMPRESSED_SFNT_BYTES {
            return Err(TextError::FontData);
        }
        tables.push(DecodedWoffTable {
            tag,
            checksum,
            orig_len: orig_len_u32,
            data,
        });
    }

    write_sfnt_from_woff_tables(flavor, num_tables, needed_len, sfnt_dir_end, tables)
}

#[cfg(test)]
mod tests {
    use super::{
        Face, FontQuery, FontSet, GenericFamily, GlyphOutline, OutlineCommand, best_match,
        family_matches, parse_variation_settings,
    };

    use crate::matching::weight_rank;

    const ASCII_END: u16 = 0x7E;

    /// A builtin face with the requested family, style, and cmap coverage. When
    /// `last` is below U+007E the ASCII segment stops at that scalar, which gives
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
        face.weight_range = (weight, weight);
        face.stretch = stretch;
        face.stretch_range = (stretch, stretch);
        face.italic = italic;
        Ok(face)
    }

    fn query(families: &[&str]) -> FontQuery {
        FontQuery {
            families: families.iter().map(|name| (*name).to_owned()).collect(),
            ..FontQuery::default()
        }
    }

    /// Rewrites the builtin cmap so its ASCII segment ends at `last`.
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
    fn an_empty_authored_family_name_is_kept() -> Result<(), String> {
        let unnamed = face("", 400, 100.0, false, ASCII_END)?;
        assert_eq!(unnamed.family(), "");
        Ok(())
    }

    #[test]
    fn faces_classify_their_family_on_parse() -> Result<(), String> {
        let serif = face("Aux Serif", 400, 100.0, false, ASCII_END)?;
        assert!(serif.generics().contains(&GenericFamily::Serif));
        assert!(!serif.generics().contains(&GenericFamily::Monospace));
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        assert!(mono.generics().contains(&GenericFamily::Monospace));
        assert!(!mono.generics().contains(&GenericFamily::SystemUi));
        let sans = face("Aux Sans", 400, 100.0, false, ASCII_END)?;
        assert!(sans.generics().contains(&GenericFamily::SystemUi));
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
    fn default_family_fallback_respects_weight_and_italic() -> Result<(), String> {
        // Spec: CSS Fonts 4 §5.2 — empty or unmatched font-family lists still
        // select the closest weight/italic face within the UA default family.
        let regular = face("Aux Serif", 400, 100.0, false, ASCII_END)?;
        let bold = face("Aux Serif", 700, 100.0, false, ASCII_END)?;
        let italic = face("Aux Serif", 400, 100.0, true, ASCII_END)?;
        let other = face("Aux Sans", 700, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![regular, bold, italic, other]);

        let mut bold_empty = query(&[]);
        bold_empty.weight = 700;
        assert_eq!(set.match_family(&bold_empty), Some(1));

        let mut italic_unmatched = query(&["Missing Family"]);
        italic_unmatched.italic = true;
        assert_eq!(set.match_family(&italic_unmatched), Some(2));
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
        assert_eq!(weight_rank(400, 600), (2, 200));
        assert_eq!(weight_rank(500, 500), (0, 0));
        assert_eq!(weight_rank(500, 400), (1, 100));
        assert_eq!(weight_rank(500, 600), (2, 100));
        assert!(weight_rank(500, 400) < weight_rank(500, 600));
        assert!(weight_rank(500, 400) < weight_rank(500, 700));
        assert!(weight_rank(480, 500) < weight_rank(480, 400));
        assert!(weight_rank(480, 400) < weight_rank(480, 700));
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
        assert_eq!(best_match(&faces, &indexes, &italic, None), Some(2));
        italic.weight = 700;
        assert_eq!(best_match(&faces, &indexes, &italic, None), Some(1));
        let upright = query(&["Aux Mono"]);
        assert_eq!(best_match(&faces, &indexes, &upright, None), Some(0));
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
        assert_eq!(best_match(&faces, &indexes, &target, None), Some(1));
        target.stretch = 100.0;
        assert_eq!(best_match(&faces, &indexes, &target, None), Some(0));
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

    // ----- glyph outlines -----

    #[test]
    fn builtin_glyph_outline_draws_the_letter_a() -> Result<(), String> {
        let face = crate::builtin_face().map_err(|err| err.to_string())?;
        let mut outline = GlyphOutline::default();
        assert!(
            face.write_glyph_outline(34, 16.0, &[], &mut outline),
            "the mapped glyph has an outline"
        );
        let commands = outline.commands();
        // 'A' merges each bitmap row's adjacent cells into one run, so the five
        // inked columns and seven inked rows become twelve four-point rectangles.
        assert_eq!(
            commands.len(),
            60,
            "twelve rings of four points and a close each"
        );
        let Some(OutlineCommand::MoveTo { x, y }) = commands.first().copied() else {
            return Err("an outline must start with a move".to_owned());
        };
        // Top bar of 'A': columns 2..3 of the pixel grid, x 430..570 font units on
        // the 1000-unit em, top row 700 units above the baseline. The `y`-up font
        // frame becomes `y` down, so the top is negative. Skrifa scales through
        // 26.6 fixed point, hence the 1/64 px tolerance.
        assert!((x - 6.88).abs() <= 0.02, "top bar left edge {x}");
        assert!((y + 11.2).abs() <= 0.02, "top bar top edge {y}");

        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for command in commands {
            let (OutlineCommand::MoveTo { x, y } | OutlineCommand::LineTo { x, y }) = *command
            else {
                continue;
            };
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        // Grid extents: x 150..850 and y 0..700 font units, at 16 px on a 1000-unit em.
        assert!((min_x - 2.4).abs() <= 0.02, "left edge {min_x}");
        assert!((max_x - 13.6).abs() <= 0.02, "right edge {max_x}");
        assert!((min_y + 11.2).abs() <= 0.02, "top edge {min_y}");
        assert!(
            max_y.abs() <= 0.02,
            "the baseline row sits at y 0, got {max_y}"
        );
        assert!(matches!(commands.last(), Some(OutlineCommand::Close)));

        // A second letter must not reuse the same outline.
        let mut other = GlyphOutline::default();
        assert!(face.write_glyph_outline(35, 16.0, &[], &mut other));
        assert_ne!(
            outline.commands(),
            other.commands(),
            "'A' and 'B' must draw different outlines"
        );
        Ok(())
    }

    #[test]
    fn builtin_glyph_outline_keeps_its_designed_left_edge() -> Result<(), String> {
        let face = crate::builtin_face().map_err(|err| err.to_string())?;
        // 'l' (U+006C, glyph 77) inks only columns 1..3, so its outline's xMin is
        // 290 font units rather than the grid's 150. Skrifa shifts a scaled
        // outline by (xMin - hmtx left side bearing), so the hmtx entry must
        // record 290 or the glyph slides left by 140 units (2.24 px at 16 px).
        let mut outline = GlyphOutline::default();
        assert!(
            face.write_glyph_outline(77, 16.0, &[], &mut outline),
            "the mapped glyph has an outline"
        );
        let min_x = outline
            .commands()
            .iter()
            .filter_map(|command| match *command {
                OutlineCommand::MoveTo { x, .. } | OutlineCommand::LineTo { x, .. } => Some(x),
                _ => None,
            })
            .fold(f64::INFINITY, f64::min);
        assert!((min_x - 4.64).abs() <= 0.02, "left edge {min_x}");
        Ok(())
    }

    #[test]
    fn space_has_no_ink_but_is_drawable() -> Result<(), String> {
        let face = crate::builtin_face().map_err(|err| err.to_string())?;
        let mut space = GlyphOutline::default();
        assert!(
            face.write_glyph_outline(1, 16.0, &[], &mut space),
            "U+0020 maps to glyph 1 and is drawable"
        );
        assert!(space.is_empty(), "a space carries no ink");
        Ok(())
    }

    #[test]
    fn missing_sentinel_and_zero_size_are_rejected() -> Result<(), String> {
        let face = crate::builtin_face().map_err(|err| err.to_string())?;
        let mut outline = GlyphOutline::default();
        assert!(!face.write_glyph_outline(u32::MAX, 16.0, &[], &mut outline));
        assert!(outline.is_empty());
        assert!(!face.write_glyph_outline(34, 0.0, &[], &mut outline));
        assert!(!face.write_glyph_outline(34, f64::NAN, &[], &mut outline));
        assert!(
            !face.write_glyph_outline(34, 20_000.0, &[], &mut outline),
            "a size past the atlas bound is rejected, not clamped"
        );
        // A glyph id past the face's glyph count has no outline.
        assert!(!face.write_glyph_outline(500, 16.0, &[], &mut outline));
        Ok(())
    }

    // ----- font-variation-settings -----

    #[test]
    fn variation_settings_parse_into_sorted_axes() {
        assert_eq!(
            parse_variation_settings("\"wght\" 700, \"wdth\" 87.5"),
            Some(vec![("wdth".to_owned(), 87.5), ("wght".to_owned(), 700.0)])
        );
        // `normal` is the initial value: no axis moves.
        assert_eq!(parse_variation_settings("normal"), Some(Vec::new()));
        assert_eq!(parse_variation_settings(" NoRmAl "), Some(Vec::new()));
        // Values may be fractional, negative, signed, or exponential (§8.2).
        assert_eq!(
            parse_variation_settings("'slnt' -10.5"),
            Some(vec![("slnt".to_owned(), -10.5)])
        );
        assert_eq!(
            parse_variation_settings("\"XXXX\" +1e2"),
            Some(vec![("XXXX".to_owned(), 100.0)])
        );
        // White space between the tokens is free, and a tag may contain a space
        // or a comma because it is a string, not an identifier split.
        assert_eq!(
            parse_variation_settings("  'wght'\t700\n"),
            Some(vec![("wght".to_owned(), 700.0)])
        );
        assert_eq!(
            parse_variation_settings("\"w ht\" 1, \"a,b \" 2"),
            Some(vec![("a,b ".to_owned(), 2.0), ("w ht".to_owned(), 1.0)])
        );
        // CSS escapes decode before the tag is validated.
        assert_eq!(
            parse_variation_settings("\"wg\\68 t\" 700"),
            Some(vec![("wght".to_owned(), 700.0)])
        );
        // Two tokens need no white space between them.
        assert_eq!(
            parse_variation_settings("\"wght\"700"),
            Some(vec![("wght".to_owned(), 700.0)])
        );
    }

    #[test]
    fn variation_settings_keep_the_last_value_and_sort_by_code_unit() {
        // §8.2: the last value for an axis wins, and the computed value sorts the
        // remaining tags by code unit. Tags are case-sensitive, so `WGHT` and
        // `wght` are different axes.
        assert_eq!(
            parse_variation_settings("\"wght\" 300, \"WGHT\" 900, \"wght\" 700"),
            Some(vec![("WGHT".to_owned(), 900.0), ("wght".to_owned(), 700.0)])
        );
        assert_eq!(
            parse_variation_settings("\"cstm\" 1, \"cstm\" 2"),
            Some(vec![("cstm".to_owned(), 2.0)])
        );
    }

    #[test]
    fn invalid_variation_settings_are_rejected() {
        for value in [
            "",
            " ",
            "wght 700",      // the tag must be a string
            "\"wght\"",      // the number is missing
            "\"wght\" 700,", // trailing comma
            "\"wght\" 700 \"wdth\" 75",
            "\"wgt\" 700",      // three characters
            "\"wghts\" 700",    // five characters
            "\"\\7F wgh\" 700", // U+007F is outside U+20–7E
            "\"wght\" 700 foo", // nothing follows the pair
            "\"wght\" 1.",      // a fraction needs a digit
            "\"wght\" .5x",
            "\"wght\" inf",
            "\"wght\" 1e",
            "\"wght\" 700,, \"wdth\" 75",
            "normal, \"wght\" 700",
            "\"wght\" 700, normal",
            "'wght\" 700", // mismatched quotes
            "\"wght 700",  // the string is unclosed
            "\"wght\" 700, \"wdth\" 75,",
        ] {
            assert_eq!(parse_variation_settings(value), None, "{value}");
        }
        // A string may not hold a raw newline (CSS Syntax 3 §4.3.4).
        assert_eq!(parse_variation_settings("\"wg\nht\" 700"), None);
    }

    #[test]
    fn resolved_variations_follow_the_property_order() -> Result<(), String> {
        let mono = face("Aux Mono", 400, 100.0, false, ASCII_END)?;
        let mut query = query(&["Aux Mono"]);
        query.size_px = 20.0;
        query.weight = 700;
        query.stretch = 75.0;
        assert_eq!(
            query.resolved_variations(),
            vec![
                ("wght".to_owned(), 700.0),
                ("wdth".to_owned(), 75.0),
                ("opsz".to_owned(), 20.0),
            ]
        );
        // §7.2 resolves `font-variation-settings` after the properties, and the
        // instance builder uses the last value, so the explicit axis wins.
        query.variations = vec![("wght".to_owned(), 300.0)];
        assert_eq!(
            query.resolved_variations(),
            vec![
                ("wght".to_owned(), 700.0),
                ("wdth".to_owned(), 75.0),
                ("opsz".to_owned(), 20.0),
                ("wght".to_owned(), 300.0),
            ]
        );
        // A static face has no axes, so instantiation keeps it as it is.
        assert!(!mono.is_variable());
        assert_eq!(mono.instance_line_box(&[]), mono.line_box());
        Ok(())
    }

    #[test]
    fn decodes_woff1_container_to_valid_sfnt() -> Result<(), String> {
        let sfnt = crate::builtin::builtin_mono_font().map_err(|err| err.to_string())?;
        let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]);
        let table_count = usize::from(num_tables);
        let woff_header = 44usize;
        let woff_dir = table_count * 20;
        let mut data_offset = woff_header + woff_dir;
        let mut dir_bytes = Vec::with_capacity(woff_dir);
        let mut body_bytes = Vec::new();

        for i in 0..table_count {
            let rec = 12 + i * 16;
            let tag = &sfnt[rec..rec + 4];
            let checksum = &sfnt[rec + 4..rec + 8];
            let offset =
                u32::from_be_bytes([sfnt[rec + 8], sfnt[rec + 9], sfnt[rec + 10], sfnt[rec + 11]])
                    as usize;
            let length = u32::from_be_bytes([
                sfnt[rec + 12],
                sfnt[rec + 13],
                sfnt[rec + 14],
                sfnt[rec + 15],
            ]) as usize;
            let padded = (length + 3) & !3;

            dir_bytes.extend_from_slice(tag);
            let off_u32 = u32::try_from(data_offset).map_err(|_| "offset overflow".to_owned())?;
            let len_u32 = u32::try_from(length).map_err(|_| "length overflow".to_owned())?;
            dir_bytes.extend_from_slice(&off_u32.to_be_bytes());
            dir_bytes.extend_from_slice(&len_u32.to_be_bytes());
            dir_bytes.extend_from_slice(&len_u32.to_be_bytes());
            dir_bytes.extend_from_slice(checksum);

            body_bytes.extend_from_slice(&sfnt[offset..offset + length]);
            body_bytes.resize(body_bytes.len() + (padded - length), 0);
            data_offset += padded;
        }

        let mut woff = Vec::with_capacity(data_offset);
        let total_woff_u32 =
            u32::try_from(data_offset).map_err(|_| "woff size overflow".to_owned())?;
        let total_sfnt_u32 =
            u32::try_from(sfnt.len()).map_err(|_| "sfnt size overflow".to_owned())?;
        woff.extend_from_slice(b"wOFF");
        woff.extend_from_slice(&sfnt[0..4]); // flavor
        woff.extend_from_slice(&total_woff_u32.to_be_bytes());
        woff.extend_from_slice(&num_tables.to_be_bytes());
        woff.extend_from_slice(&0u16.to_be_bytes()); // reserved
        woff.extend_from_slice(&total_sfnt_u32.to_be_bytes());
        woff.resize(woff_header, 0);
        woff.extend_from_slice(&dir_bytes);
        woff.extend_from_slice(&body_bytes);

        let decoded = super::decode_woff1_with(&woff, |c| Ok::<Vec<u8>, ()>(c.to_vec()))
            .map_err(|err| err.to_string())?;
        let face = Face::from_bytes(&decoded, 0).map_err(|err| err.to_string())?;
        assert!(face.line_box().0 > 0.0);
        Ok(())
    }

    #[test]
    fn face_unicode_ranges_filter_coverage_and_fallback_selection() -> Result<(), String> {
        // Spec: CSS Fonts 4 §4.5 — `unicode-range` restricts effective character
        // coverage so subsetted `@font-face` entries fall through to a matching face.
        let sfnt = crate::builtin::builtin_mono_font().map_err(|err| err.to_string())?;
        let upper_only = Face::from_bytes_named(&sfnt, 0, Some("SubFont".to_owned()))
            .map_err(|err| err.to_string())?
            .with_unicode_ranges(vec![(u32::from('A'), u32::from('Z'))]);
        let lower_only = Face::from_bytes_named(&sfnt, 0, Some("SubFont".to_owned()))
            .map_err(|err| err.to_string())?
            .with_unicode_ranges(vec![(u32::from('a'), u32::from('z'))]);
        assert!(upper_only.covers("A"));
        assert!(!upper_only.covers("a"));
        assert!(!lower_only.covers("A"));
        assert!(lower_only.covers("a"));
        let set = FontSet::new(vec![upper_only, lower_only]);
        let query = FontQuery {
            families: vec!["SubFont".to_owned()],
            ..FontQuery::default()
        };
        assert_eq!(set.face_for_cluster(&query, "A"), Some((0, false)));
        assert_eq!(set.face_for_cluster(&query, "a"), Some((1, false)));
        Ok(())
    }

    #[test]
    fn apple_and_blink_system_ui_aliases_resolve_to_system_ui_face() -> Result<(), String> {
        // Spec: CSS Fonts 4 §2.1.5 — `system-ui` and legacy WebKit/Blink aliases
        // `-apple-system` and `BlinkMacSystemFont` map to `GenericFamily::SystemUi`.
        assert_eq!(
            GenericFamily::parse("-apple-system"),
            Some(GenericFamily::SystemUi)
        );
        assert_eq!(
            GenericFamily::parse("BlinkMacSystemFont"),
            Some(GenericFamily::SystemUi)
        );
        assert_eq!(GenericFamily::parse("\"-apple-system\""), None);
        assert_eq!(GenericFamily::parse("\"BlinkMacSystemFont\""), None);

        // Dot-prefixed mono/rounded/serif UI faces must not hijack `system-ui`.
        assert!(
            !GenericFamily::classify(".SF NS Mono", ".SFNSMono-Light")
                .contains(&GenericFamily::SystemUi)
        );
        assert!(
            !GenericFamily::classify(".SF NS Rounded", ".SFNSRounded-Regular")
                .contains(&GenericFamily::SystemUi)
        );
        assert!(
            !GenericFamily::classify(".New York", ".NewYork-Regular")
                .contains(&GenericFamily::SystemUi)
        );
        assert!(
            GenericFamily::classify(".New York", ".NewYork-Regular")
                .contains(&GenericFamily::UiSerif)
        );
        assert!(
            GenericFamily::classify(".AppleSystemUIFont", ".SFNS-Regular")
                .contains(&GenericFamily::UiSansSerif)
        );

        // Even when `Helvetica` appears earlier in the FontSet, `system-ui`,
        // `-apple-system`, `BlinkMacSystemFont`, and `ui-sans-serif` prefer
        // `.AppleSystemUIFont`.
        let helvetica = face("Helvetica", 400, 100.0, false, ASCII_END)?;
        let helvetica_bold = face("Helvetica", 700, 100.0, false, ASCII_END)?;
        let sys_ui = face(".AppleSystemUIFont", 400, 100.0, false, ASCII_END)?;
        let set = FontSet::new(vec![helvetica, helvetica_bold, sys_ui]);
        for alias in [
            "-apple-system",
            "BlinkMacSystemFont",
            "system-ui",
            "ui-sans-serif",
        ] {
            assert_eq!(
                set.match_family(&query(&[alias, "Helvetica", "sans-serif"])),
                Some(2),
                "{alias} should select .AppleSystemUIFont"
            );
        }
        assert_eq!(set.match_family(&query(&["sans-serif"])), Some(0));
        Ok(())
    }
}
