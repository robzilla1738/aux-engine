//! Typed model and parsing for the CSS `@font-face` descriptors.
//!
//! The stylesheet parser retains the `@font-face` block as raw [`RawDeclaration`] values so the
//! immutable parse tree stays cheap; this module validates those declarations against the
//! descriptor grammars and exposes the result as [`FontFaceDescriptors`] for the font matcher and
//! CSSOM layers.
//!
//! Spec: W3C CSS Fonts Module Level 4 §4 (Font Resources) — §4.1 (the `@font-face` rule),
//! §4.2 (`font-family`), §4.3 and §4.3.1 (`src`), §4.4 (`font-style`/`font-weight`/`font-width`,
//! including the `font-stretch` legacy name alias in §4.4.1), §4.5 (`unicode-range`), and §4.9
//! (`font-display`); §2.1.1 defines `<font-family-name>`, §11.1–§11.2 define the `<font-tech>` and
//! `<font-format>` grammars.

use std::collections::BTreeMap;

use crate::parser::{
    ComponentValue, RawDeclaration, split_top_level_commas, trim_whitespace_slice,
};
use crate::stylesheet::FontFaceRule;
use crate::tokenizer::Token;
use crate::values::{Angle, AngleUnit, parse_angle};

/// Largest Unicode code point, the upper bound of every `unicode-range` interval.
const MAX_UNICODE: u32 = 0x10_FFFF;

/// Default slant of a bare `oblique` keyword, in degrees.
///
/// Spec: CSS Fonts Level 4 §2.4 and §4.4 — "the lack of an `<angle>` represents `14deg`".
const DEFAULT_OBLIQUE_DEGREES: f64 = 14.0;

/// Generic font family keywords, which are not valid unquoted `font-family` descriptor values.
///
/// Spec: CSS Fonts Level 4 §2.1.2 (`<generic-font-family>`), §2.1.1 (reserved names must be
/// quoted to be treated as a family name), and §4.2.
const GENERIC_FAMILIES: [&str; 12] = [
    "serif",
    "sans-serif",
    "system-ui",
    "cursive",
    "fantasy",
    "math",
    "monospace",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "emoji",
];

/// CSS-wide keywords, which are not valid unquoted family or `local()` names.
///
/// Spec: CSS Values and Units Level 4 §3.1.1 and CSS Fonts Level 4 §2.1.1.
const CSS_WIDE_KEYWORDS: [&str; 5] = ["inherit", "initial", "unset", "revert", "revert-layer"];

/// `<font-format>` keywords accepted by `format()`.
///
/// Spec: CSS Fonts Level 4 §4.3.1 and §11.2.
const FONT_FORMAT_KEYWORDS: [&str; 7] = [
    "collection",
    "embedded-opentype",
    "opentype",
    "svg",
    "truetype",
    "woff",
    "woff2",
];

/// `<font-tech>` keywords accepted by `tech()`.
///
/// Spec: CSS Fonts Level 4 §4.3.1 and §11.1.
const FONT_TECH_KEYWORDS: [&str; 11] = [
    "color-CBDT",
    "color-COLRv0",
    "color-COLRv1",
    "color-SVG",
    "color-sbix",
    "features-aat",
    "features-graphite",
    "features-opentype",
    "incremental",
    "palettes",
    "variations",
];

/// One `@font-face` source entry.
///
/// Spec: CSS Fonts Level 4 §4.3.1 (`<font-src>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceSource {
    /// A remote font referenced by `url()`.
    Url {
        /// URL exactly as authored inside `url()`.
        url: String,
        /// `format()` hints in source order; empty when no hint was supplied.
        formats: Vec<String>,
        /// `tech()` hints in source order; empty when no hint was supplied.
        techs: Vec<String>,
    },
    /// A locally installed font face referenced by `local()`.
    Local(String),
}

/// An inclusive numeric range used by the `font-weight` and `font-stretch` descriptors.
///
/// Spec: CSS Fonts Level 4 §4.4 — a single value has an identical start and end point, both
/// endpoints are inclusive, and a decreasing range is normalized by swapping its endpoints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontAxisRange {
    /// Inclusive start point.
    pub start: f64,
    /// Inclusive end point.
    pub end: f64,
}

impl FontAxisRange {
    /// Creates a range from two endpoints, swapping them so `start <= end`.
    ///
    /// Spec: CSS Fonts Level 4 §4.4 ("user agents must swap the computed value of the startpoint
    /// and endpoint of the range in order to forbid decreasing ranges").
    #[must_use]
    pub const fn new(first: f64, second: f64) -> Self {
        if first <= second {
            Self {
                start: first,
                end: second,
            }
        } else {
            Self {
                start: second,
                end: first,
            }
        }
    }

    /// Creates a range whose endpoints are identical.
    #[must_use]
    pub const fn single(value: f64) -> Self {
        Self {
            start: value,
            end: value,
        }
    }
}

/// The `font-weight` descriptor value.
///
/// Spec: CSS Fonts Level 4 §4.4 (`auto | <font-weight-absolute>{1,2}` with
/// `<font-weight-absolute> = normal | bold | <number [1,1000]>`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FontFaceWeight {
    /// `auto`: matching behaves as `normal` and variation axes are not clamped.
    #[default]
    Auto,
    /// Absolute weight range; `normal` is 400 and `bold` is 700.
    Range(FontAxisRange),
}

impl FontFaceWeight {
    /// The `normal` weight range (400..=400).
    pub const NORMAL: Self = Self::Range(FontAxisRange::single(400.0));

    /// Returns the range used for font selection and variation clamping.
    ///
    /// Spec: CSS Fonts Level 4 §4.4 — `auto` is selected as if the appropriate `normal` value
    /// were specified.
    #[must_use]
    pub const fn range(self) -> FontAxisRange {
        match self {
            Self::Auto => match Self::NORMAL {
                Self::Range(range) => range,
                Self::Auto => FontAxisRange::single(400.0),
            },
            Self::Range(range) => range,
        }
    }
}

/// The `font-stretch` (legacy name) / `font-width` descriptor value.
///
/// Spec: CSS Fonts Level 4 §4.4 and §4.4.1 (`auto | <'font-width'>{1,2}`, where the property
/// accepts `normal | <percentage [0,∞]> | ultra-condensed | … | ultra-expanded` per §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FontFaceStretch {
    /// `auto`: matching behaves as `normal` and variation axes are not clamped.
    #[default]
    Auto,
    /// Width range in percentages; 100% is normal.
    Range(FontAxisRange),
}

impl FontFaceStretch {
    /// The `normal` width range (100%..=100%).
    pub const NORMAL: Self = Self::Range(FontAxisRange::single(100.0));

    /// Returns the range used for font selection and variation clamping.
    ///
    /// Spec: CSS Fonts Level 4 §4.4 — `auto` is selected as if `normal` were specified.
    #[must_use]
    pub const fn range(self) -> FontAxisRange {
        match self {
            Self::Auto => match Self::NORMAL {
                Self::Range(range) => range,
                Self::Auto => FontAxisRange::single(100.0),
            },
            Self::Range(range) => range,
        }
    }
}

/// An oblique angle range in degrees.
///
/// Spec: CSS Fonts Level 4 §2.4 and §4.4 — angles must lie within `-90deg..=90deg`, a missing
/// angle is `14deg`, and a decreasing range is normalized by swapping its endpoints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontObliqueRange {
    /// Inclusive start angle in degrees (negative is counter-clockwise).
    pub start_degrees: f64,
    /// Inclusive end angle in degrees (positive is clockwise).
    pub end_degrees: f64,
}

impl FontObliqueRange {
    /// Creates an angle range, swapping the endpoints so `start_degrees <= end_degrees`.
    #[must_use]
    pub const fn new(first: f64, second: f64) -> Self {
        if first <= second {
            Self {
                start_degrees: first,
                end_degrees: second,
            }
        } else {
            Self {
                start_degrees: second,
                end_degrees: first,
            }
        }
    }

    /// Creates a range whose endpoints are identical.
    #[must_use]
    pub const fn single(degrees: f64) -> Self {
        Self {
            start_degrees: degrees,
            end_degrees: degrees,
        }
    }
}

/// The `font-style` descriptor value.
///
/// Spec: CSS Fonts Level 4 §4.4
/// (`auto | normal | italic | left | right | oblique [ <angle [-90deg,90deg]>{1,2} ]?`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FontFaceStyle {
    /// `auto`: matching behaves as `normal` and variation axes are not clamped.
    #[default]
    Auto,
    /// `normal`, an oblique value of 0deg.
    Normal,
    /// `italic`.
    Italic,
    /// `left`, an italic face with clockwise (positive) slant.
    Left,
    /// `right`, an italic face with counter-clockwise (negative) slant.
    Right,
    /// `oblique` with an inclusive angle range.
    Oblique(FontObliqueRange),
}

/// The `font-display` descriptor value.
///
/// Spec: CSS Fonts Level 4 §4.9 (`auto | block | swap | fallback | optional`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontFaceDisplay {
    /// User-agent-defined policy.
    #[default]
    Auto,
    /// Short block period followed by an infinite swap period.
    Block,
    /// Extremely small block period followed by an infinite swap period.
    Swap,
    /// Short block period followed by a short swap period.
    Fallback,
    /// Extremely small block period and no swap period.
    Optional,
}

/// One inclusive `unicode-range` interval.
///
/// Spec: CSS Fonts Level 4 §4.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnicodeRange {
    /// Inclusive first code point.
    pub start: u32,
    /// Inclusive last code point.
    pub end: u32,
}

impl UnicodeRange {
    /// The initial `unicode-range` value, covering the whole Unicode codespace.
    pub const FULL: Self = Self {
        start: 0,
        end: MAX_UNICODE,
    };

    /// Returns whether `code_point` lies in this inclusive interval.
    #[must_use]
    pub const fn contains(self, code_point: u32) -> bool {
        self.start <= code_point && code_point <= self.end
    }

    /// Serializes this interval as a `<urange>` value.
    ///
    /// Spec: CSS Fonts Level 4 §4.5 (`unicode-range` accepts a single code point, `U+416`, or an
    /// inclusive interval, `U+400-4FF`; hexadecimal digits serialize in uppercase).
    #[must_use]
    pub fn to_css(self) -> String {
        if self.start == self.end {
            format!("U+{:X}", self.start)
        } else {
            format!("U+{:X}-{:X}", self.start, self.end)
        }
    }
}

/// A descriptor declaration that failed to parse.
///
/// Per CSS Fonts Level 4 §4, an invalid descriptor is a parse error and does not invalidate the
/// whole rule, except that a rule without a usable `font-family` and `src` is not considered for
/// font matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFaceDiagnostic {
    /// Lowercase descriptor name, e.g. `font-weight` or `src`.
    pub descriptor: String,
    /// Human-readable reason.
    pub message: String,
}

/// Typed `@font-face` descriptors.
///
/// Unknown descriptors are ignored, as required by the forward-compatible parsing rules in CSS
/// Fonts Level 4 §4.1. When a descriptor is declared more than once, only the last declaration is
/// used; earlier declarations are ignored (§4.1), so an invalid last value leaves the descriptor at
/// its initial value instead of resurrecting an earlier declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFaceDescriptors {
    /// `font-family`; required for the rule to participate in font matching.
    pub family: Option<String>,
    /// `src` entries in priority order, with unusable entries removed.
    pub sources: Vec<FontFaceSource>,
    /// `font-style`.
    pub style: FontFaceStyle,
    /// `font-weight`.
    pub weight: FontFaceWeight,
    /// `font-stretch` / `font-width`.
    pub stretch: FontFaceStretch,
    /// `unicode-range` intervals; empty means the whole Unicode codespace.
    pub unicode_ranges: Vec<UnicodeRange>,
    /// `font-display`.
    pub display: FontFaceDisplay,
    /// `font-variation-settings` design-axis defaults, one entry per axis
    /// tag with the last declared value winning (CSS Fonts 4 §4.3). Empty
    /// means `normal`.
    pub variation_settings: Vec<(String, f32)>,
    /// `font-feature-settings`; empty means `normal` (CSS Fonts 4 §4.7).
    pub feature_settings: BTreeMap<[u8; 4], u32>,
    /// `font-language-override` string; `None` means `normal`.
    pub language_override: Option<String>,
    /// `size-adjust` as a factor (CSS Fonts 5 §2.2).
    pub size_adjust: Option<f64>,
    /// `ascent-override` over the used font size (CSS Fonts 5 §2.1).
    pub ascent_override: Option<f64>,
    /// `descent-override` over the used font size.
    pub descent_override: Option<f64>,
    /// `line-gap-override` over the used font size.
    pub line_gap_override: Option<f64>,
    /// Parse errors for invalid descriptor declarations, in parse order.
    pub diagnostics: Vec<FontFaceDiagnostic>,
}

impl Default for FontFaceDescriptors {
    fn default() -> Self {
        Self {
            family: None,
            sources: Vec::new(),
            style: FontFaceStyle::Auto,
            weight: FontFaceWeight::Auto,
            stretch: FontFaceStretch::Auto,
            unicode_ranges: Vec::new(),
            display: FontFaceDisplay::Auto,
            variation_settings: Vec::new(),
            feature_settings: BTreeMap::new(),
            language_override: None,
            size_adjust: None,
            ascent_override: None,
            descent_override: None,
            line_gap_override: None,
            diagnostics: Vec::new(),
        }
    }
}

impl FontFaceDescriptors {
    /// Returns whether the rule has the `font-family` and `src` descriptors required to be
    /// considered for font matching.
    ///
    /// Spec: CSS Fonts Level 4 §4.1.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.family.is_some() && !self.sources.is_empty()
    }

    /// Returns whether the declared `unicode-range` set contains `code_point`.
    ///
    /// An omitted descriptor covers the whole codespace (its initial value, `U+0-10FFFF`).
    ///
    /// Spec: CSS Fonts Level 4 §4.5.
    #[must_use]
    pub fn covers(&self, code_point: u32) -> bool {
        self.unicode_ranges.is_empty()
            || self
                .unicode_ranges
                .iter()
                .any(|range| range.contains(code_point))
    }

    /// Returns whether the declared `unicode-range` set contains `character`.
    #[must_use]
    pub fn covers_char(&self, character: char) -> bool {
        self.covers(u32::from(character))
    }

    fn diagnostic(&mut self, descriptor: &str, message: &str) {
        self.diagnostics.push(FontFaceDiagnostic {
            descriptor: descriptor.to_owned(),
            message: message.to_owned(),
        });
    }
}

impl FontFaceRule {
    /// Parses this rule's raw descriptors into the typed model.
    ///
    /// Spec: CSS Fonts Level 4 §4.1–§4.5 and §4.9.
    #[must_use]
    pub fn parse_descriptors(&self) -> FontFaceDescriptors {
        parse_font_face_descriptors(&self.descriptors)
    }
}

/// Parses the raw descriptor declarations of an `@font-face` block.
///
/// Unsupported descriptors are ignored. The last declaration of each supported descriptor wins;
/// invalid values become [`FontFaceDiagnostic`] entries and leave that descriptor at its initial
/// value.
///
/// Spec: CSS Fonts Level 4 §4.1 and §4.2–§4.5, §4.9.
#[must_use]
pub fn parse_font_face_descriptors(descriptors: &[RawDeclaration]) -> FontFaceDescriptors {
    let mut out = FontFaceDescriptors::default();
    let selected = select_descriptors(descriptors);

    if let Some(declaration) = selected.family {
        match parse_family_descriptor(&declaration.value) {
            Ok(family) => out.family = Some(family),
            Err(message) => out.diagnostic("font-family", message),
        }
    }
    if let Some(declaration) = selected.src {
        match parse_source_list(&declaration.value, &mut out.diagnostics) {
            Ok(sources) => out.sources = sources,
            Err(message) => out.diagnostic("src", message),
        }
    }
    if let Some(declaration) = selected.style {
        match parse_style_descriptor(&declaration.value) {
            Ok(style) => out.style = style,
            Err(message) => out.diagnostic("font-style", message),
        }
    }
    if let Some(declaration) = selected.weight {
        match parse_weight_descriptor(&declaration.value) {
            Ok(weight) => out.weight = weight,
            Err(message) => out.diagnostic("font-weight", message),
        }
    }
    if let Some(declaration) = selected.stretch {
        match parse_stretch_descriptor(&declaration.value) {
            Ok(stretch) => out.stretch = stretch,
            Err(message) => out.diagnostic(&declaration.name.to_ascii_lowercase(), message),
        }
    }
    if let Some(declaration) = selected.unicode_range {
        match parse_unicode_range_descriptor(&declaration.value) {
            Ok(ranges) => out.unicode_ranges = ranges,
            Err(message) => out.diagnostic("unicode-range", message),
        }
    }
    if let Some(declaration) = selected.display {
        match parse_display_descriptor(&declaration.value) {
            Ok(display) => out.display = display,
            Err(message) => out.diagnostic("font-display", message),
        }
    }
    if let Some(declaration) = selected.variation_settings {
        match parse_variation_settings_descriptor(&declaration.value) {
            Ok(variations) => out.variation_settings = variations,
            Err(message) => out.diagnostic("font-variation-settings", message),
        }
    }
    parse_shaping_descriptors(&selected, &mut out);
    out
}

/// Descriptors that change how the face shapes and measures.
fn parse_shaping_descriptors(selected: &SelectedDescriptors<'_>, out: &mut FontFaceDescriptors) {
    if let Some(declaration) = selected.feature_settings {
        match font_feature_settings(&declaration.value) {
            Some(features) => out.feature_settings = features,
            None => out.diagnostic("font-feature-settings", "invalid feature list"),
        }
    }
    if let Some(declaration) = selected.language_override {
        match significant(&declaration.value).as_slice() {
            [ComponentValue::PreservedToken(Token::String(tag))] => {
                out.language_override = Some(tag.clone());
            }
            [value] if ident_of(value).is_some_and(|kw| kw.eq_ignore_ascii_case("normal")) => {}
            _ => out.diagnostic("font-language-override", "expected 'normal' or a string"),
        }
    }
    let ratios = [
        (selected.size_adjust, "size-adjust", &mut out.size_adjust),
        (
            selected.ascent_override,
            "ascent-override",
            &mut out.ascent_override,
        ),
        (
            selected.descent_override,
            "descent-override",
            &mut out.descent_override,
        ),
        (
            selected.line_gap_override,
            "line-gap-override",
            &mut out.line_gap_override,
        ),
    ];
    let mut invalid = Vec::new();
    for (declaration, name, slot) in ratios {
        let Some(declaration) = declaration else {
            continue;
        };
        match significant(&declaration.value).as_slice() {
            // Spec: CSS Fonts 5 §2.1 and §2.2 — `<percentage [0,∞]>`, plus
            // `normal` for the overrides.
            [value] if percentage_of(value).is_some_and(|percent| percent >= 0.0) => {
                *slot = percentage_of(value).map(|percent| percent / 100.0);
            }
            [value]
                if name != "size-adjust"
                    && ident_of(value).is_some_and(|kw| kw.eq_ignore_ascii_case("normal")) => {}
            _ => invalid.push(name),
        }
    }
    for name in invalid {
        out.diagnostic(name, "expected a non-negative percentage");
    }
}

/// Parses a comma-separated list of non-generic family names.
pub(crate) fn parse_family_list(values: &[ComponentValue]) -> Option<Vec<String>> {
    // An empty entry, or an empty list, is not a family name.
    values
        .split(|value| matches!(value, ComponentValue::PreservedToken(Token::Comma)))
        .map(|group| parse_family_name(group, true).ok())
        .collect()
}

/// Spec: CSS Fonts 4 §6.12 and §7.2. Tags are exactly four printable
/// ASCII bytes, case-sensitive. The last setting for each feature wins.
#[must_use]
pub fn font_feature_settings(values: &[ComponentValue]) -> Option<BTreeMap<[u8; 4], u32>> {
    use ComponentValue::PreservedToken as T;
    let mut features = BTreeMap::new();
    if matches!(
        significant(values).as_slice(),
        [value] if ident_of(value).is_some_and(|kw| kw.eq_ignore_ascii_case("normal"))
    ) {
        return Some(features);
    }
    for entry in values.split(|value| matches!(value, T(Token::Comma))) {
        let [T(Token::String(name)), rest @ ..] = trim_whitespace_slice(entry) else {
            return None;
        };
        let tag: [u8; 4] = name.as_bytes().try_into().ok()?;
        if !tag.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
            return None;
        }
        let value = match trim_whitespace_slice(rest) {
            [] => 1,
            [T(Token::Ident(value))] if value.eq_ignore_ascii_case("on") => 1,
            [T(Token::Ident(value))] if value.eq_ignore_ascii_case("off") => 0,
            [
                T(Token::Number {
                    int_value: Some(number),
                    ..
                }),
            ] if *number >= 0 => u32::try_from(*number).unwrap_or(u32::MAX),
            _ => return None,
        };
        features.insert(tag, value);
    }
    Some(features)
}

/// Parses the `font-variation-settings` descriptor.
///
/// Spec: CSS Fonts 4 §4.3 and §8.2 — `normal` or a comma-separated list of
/// `<string> <number>` pairs; each tag is exactly four U+0020–U+007E
/// characters. The whole declaration is invalid when any pair is. The
/// computed list keeps one entry per axis with the last value winning.
fn parse_variation_settings_descriptor(
    values: &[ComponentValue],
) -> Result<Vec<(String, f32)>, &'static str> {
    let items = significant(values);
    if let [single] = items.as_slice()
        && ident_of(single).is_some_and(|kw| kw.eq_ignore_ascii_case("normal"))
    {
        return Ok(Vec::new());
    }
    let mut out: Vec<(String, f32)> = Vec::new();
    let mut index = 0;
    while index < items.len() {
        let Some(ComponentValue::PreservedToken(Token::String(tag))) = items.get(index).copied()
        else {
            return Err("expected a '<string> <number>' axis pair");
        };
        let Some(ComponentValue::PreservedToken(Token::Number { value, .. })) =
            items.get(index + 1).copied()
        else {
            return Err("expected a '<string> <number>' axis pair");
        };
        if tag.len() != 4 || !tag.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
            return Err("an axis tag is four printable ASCII characters");
        }
        if !value.is_finite() {
            return Err("axis values must be finite numbers");
        }
        #[allow(clippy::cast_possible_truncation)]
        let number = *value as f32;
        if let Some(slot) = out.iter_mut().find(|(seen, _)| seen == tag) {
            slot.1 = number;
        } else {
            out.push((tag.clone(), number));
        }
        index += 2;
        match items.get(index).copied() {
            None => return Ok(out),
            Some(ComponentValue::PreservedToken(Token::Comma)) => index += 1,
            Some(_) => return Err("axis pairs are comma-separated"),
        }
    }
    Err("expected a '<string> <number>' axis pair")
}

/// Last declaration of each supported descriptor.
#[derive(Debug, Default)]
struct SelectedDescriptors<'a> {
    family: Option<&'a RawDeclaration>,
    src: Option<&'a RawDeclaration>,
    style: Option<&'a RawDeclaration>,
    weight: Option<&'a RawDeclaration>,
    stretch: Option<&'a RawDeclaration>,
    unicode_range: Option<&'a RawDeclaration>,
    display: Option<&'a RawDeclaration>,
    variation_settings: Option<&'a RawDeclaration>,
    feature_settings: Option<&'a RawDeclaration>,
    language_override: Option<&'a RawDeclaration>,
    size_adjust: Option<&'a RawDeclaration>,
    ascent_override: Option<&'a RawDeclaration>,
    descent_override: Option<&'a RawDeclaration>,
    line_gap_override: Option<&'a RawDeclaration>,
}

/// Selects the last declaration of each supported descriptor.
///
/// Spec: CSS Fonts Level 4 §4.1 — "when a given descriptor occurs multiple times in a given
/// `@font-face` rule, only the last descriptor declaration is used". `font-stretch` and
/// `font-width` share one descriptor slot because the former is a legacy name alias (§4.4.1).
fn select_descriptors(descriptors: &[RawDeclaration]) -> SelectedDescriptors<'_> {
    let mut selected = SelectedDescriptors::default();
    for declaration in descriptors {
        match declaration.name.to_ascii_lowercase().as_str() {
            "font-family" => selected.family = Some(declaration),
            "src" => selected.src = Some(declaration),
            "font-style" => selected.style = Some(declaration),
            "font-weight" => selected.weight = Some(declaration),
            "font-stretch" | "font-width" => selected.stretch = Some(declaration),
            "unicode-range" => selected.unicode_range = Some(declaration),
            "font-display" => selected.display = Some(declaration),
            "font-variation-settings" => selected.variation_settings = Some(declaration),
            "font-feature-settings" => selected.feature_settings = Some(declaration),
            "font-language-override" => selected.language_override = Some(declaration),
            "size-adjust" => selected.size_adjust = Some(declaration),
            "ascent-override" => selected.ascent_override = Some(declaration),
            "descent-override" => selected.descent_override = Some(declaration),
            "line-gap-override" => selected.line_gap_override = Some(declaration),
            _ => {}
        }
    }
    selected
}

/// Parses the `font-family` descriptor.
///
/// Spec: CSS Fonts Level 4 §4.2 — the value is a single `<font-family-name>`; unquoted generic
/// families and CSS-wide keywords are not family names (§2.1.1).
fn parse_family_descriptor(values: &[ComponentValue]) -> Result<String, &'static str> {
    parse_family_name(values, true)
}

/// Parses a `<font-family-name>`: a quoted string or a sequence of custom identifiers joined by
/// single spaces.
///
/// `reject_reserved` rejects unquoted generic family names and CSS-wide keywords; quoted strings
/// are always accepted because quoting turns them into ordinary family names.
///
/// Spec: CSS Fonts Level 4 §2.1.1 and §4.2.
fn parse_family_name(
    values: &[ComponentValue],
    reject_reserved: bool,
) -> Result<String, &'static str> {
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Err("expected a font family name");
    }
    if let [ComponentValue::PreservedToken(Token::String(name))] = trimmed {
        return Ok(name.clone());
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut expect_ident = true;
    for value in trimmed {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => expect_ident = true,
            ComponentValue::PreservedToken(Token::Ident(part)) if expect_ident => {
                parts.push(part);
                expect_ident = false;
            }
            _ => return Err("font family must be a quoted string or an identifier sequence"),
        }
    }
    if parts.is_empty() {
        return Err("expected a font family name");
    }
    if reject_reserved && parts.len() == 1 && is_reserved_family_ident(parts[0]) {
        return Err("generic family names and CSS-wide keywords must be quoted");
    }
    Ok(parts.join(" "))
}

/// Returns whether an unquoted identifier is reserved as a generic family or CSS-wide keyword.
fn is_reserved_family_ident(ident: &str) -> bool {
    GENERIC_FAMILIES
        .iter()
        .chain(CSS_WIDE_KEYWORDS.iter())
        .any(|keyword| ident.eq_ignore_ascii_case(keyword))
}

/// Parses the `src` descriptor.
///
/// Entries that fail to parse are dropped individually; when no usable entry remains the
/// descriptor is a parse error.
///
/// Spec: CSS Fonts Level 4 §4.3.1.
fn parse_source_list(
    values: &[ComponentValue],
    diagnostics: &mut Vec<FontFaceDiagnostic>,
) -> Result<Vec<FontFaceSource>, &'static str> {
    let mut sources = Vec::new();
    for entry in split_top_level_commas(values) {
        let trimmed = trim_whitespace_slice(entry);
        if trimmed.is_empty() {
            diagnostics.push(FontFaceDiagnostic {
                descriptor: "src".to_owned(),
                message: "empty src entry ignored".to_owned(),
            });
            continue;
        }
        match parse_source(trimmed) {
            Ok(source) => sources.push(source),
            Err(message) => diagnostics.push(FontFaceDiagnostic {
                descriptor: "src".to_owned(),
                message: message.to_owned(),
            }),
        }
    }
    if sources.is_empty() {
        return Err("no valid font source");
    }
    Ok(sources)
}

/// Parses one `<font-src>` entry.
///
/// Spec: CSS Fonts Level 4 §4.3.1.
fn parse_source(values: &[ComponentValue]) -> Result<FontFaceSource, &'static str> {
    let mut components = values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)));
    let Some(first) = components.next() else {
        return Err("empty src entry");
    };
    if let ComponentValue::Function { name, value } = first
        && name.eq_ignore_ascii_case("local")
    {
        let local = parse_family_name(value, true)?;
        if components.next().is_some() {
            return Err("unexpected component after local()");
        }
        return Ok(FontFaceSource::Local(local));
    }
    let url = parse_url(first)?;
    let mut formats = Vec::new();
    let mut techs: Vec<String> = Vec::new();
    for component in components {
        match component {
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("format") => {
                for raw_format in parse_format_arguments(value)? {
                    if let Some(base) = normalize_legacy_variation_format(&raw_format) {
                        formats.push(base.to_owned());
                        if !techs
                            .iter()
                            .any(|tech| tech.eq_ignore_ascii_case("variations"))
                        {
                            techs.push("variations".to_owned());
                        }
                    } else {
                        formats.push(raw_format);
                    }
                }
            }
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("tech") => {
                techs.extend(parse_tech_arguments(value)?);
            }
            _ => return Err("expected format() or tech() after url()"),
        }
    }
    Ok(FontFaceSource::Url {
        url,
        formats,
        techs,
    })
}

/// Extracts the URL from a `<url>` component value (unquoted token or quoted `url()` function).
///
/// Spec: CSS Values and Units Level 4 §7.4 and CSS Fonts Level 4 §4.3.1.
fn parse_url(value: &ComponentValue) -> Result<String, &'static str> {
    match value {
        ComponentValue::PreservedToken(Token::Url(url)) => Ok(url.clone()),
        ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
            if let [ComponentValue::PreservedToken(Token::String(url))] =
                trim_whitespace_slice(value)
            {
                return Ok(url.clone());
            }
            Err("url() must contain a single quoted URL")
        }
        _ => Err("expected url() or local()"),
    }
}

/// Normalizes legacy variable-font `<font-format>` strings (such as
/// `format("woff2-variations")`) into their canonical `<font-format>` keyword
/// paired with `tech(variations)` per CSS Fonts Level 4 §4.3.1.
fn normalize_legacy_variation_format(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "woff2-variations" | "woff2-supports-variations" => Some("woff2"),
        "woff-variations" => Some("woff"),
        "truetype-variations" => Some("truetype"),
        "opentype-variations" => Some("opentype"),
        _ => None,
    }
}

/// Parses the comma-separated arguments of `format()`.
///
/// Spec: CSS Fonts Level 4 §4.3.1 and §11.2 — a `<font-format>` is a string or one of the
/// keywords `collection`, `embedded-opentype`, `opentype`, `svg`, `truetype`, `woff`, `woff2`.
fn parse_format_arguments(values: &[ComponentValue]) -> Result<Vec<String>, &'static str> {
    let mut formats = Vec::new();
    for entry in split_top_level_commas(values) {
        match trim_whitespace_slice(entry) {
            [ComponentValue::PreservedToken(Token::String(format))] => formats.push(format.clone()),
            [ComponentValue::PreservedToken(Token::Ident(format))]
                if FONT_FORMAT_KEYWORDS
                    .iter()
                    .any(|keyword| format.eq_ignore_ascii_case(keyword)) =>
            {
                formats.push(format.clone());
            }
            _ => return Err("invalid format() argument"),
        }
    }
    if formats.is_empty() {
        return Err("format() requires a font format");
    }
    Ok(formats)
}

/// Parses the comma-separated arguments of `tech()`.
///
/// Spec: CSS Fonts Level 4 §4.3.1 and §11.1 (`<font-tech>#`).
fn parse_tech_arguments(values: &[ComponentValue]) -> Result<Vec<String>, &'static str> {
    let mut techs = Vec::new();
    for entry in split_top_level_commas(values) {
        match trim_whitespace_slice(entry) {
            [ComponentValue::PreservedToken(Token::Ident(tech))]
                if FONT_TECH_KEYWORDS
                    .iter()
                    .any(|keyword| tech.eq_ignore_ascii_case(keyword)) =>
            {
                techs.push(tech.clone());
            }
            _ => return Err("invalid tech() argument"),
        }
    }
    if techs.is_empty() {
        return Err("tech() requires a font technology");
    }
    Ok(techs)
}

/// Parses the `font-style` descriptor.
///
/// Spec: CSS Fonts Level 4 §4.4.
fn parse_style_descriptor(values: &[ComponentValue]) -> Result<FontFaceStyle, &'static str> {
    let items = significant(values);
    let Some(first) = items.first() else {
        return Err("expected a font-style value");
    };
    let Some(keyword) = ident_of(first) else {
        return Err("expected a font-style keyword");
    };
    match keyword.to_ascii_lowercase().as_str() {
        "auto" => keyword_value(&items, FontFaceStyle::Auto),
        "normal" => keyword_value(&items, FontFaceStyle::Normal),
        "italic" => keyword_value(&items, FontFaceStyle::Italic),
        "left" => keyword_value(&items, FontFaceStyle::Left),
        "right" => keyword_value(&items, FontFaceStyle::Right),
        "oblique" => parse_oblique(&items[1..]),
        _ => Err("unknown font-style keyword"),
    }
}

/// Returns `style` when the descriptor holds exactly the single keyword in `items`.
fn keyword_value<T>(items: &[&ComponentValue], style: T) -> Result<T, &'static str> {
    if items.len() == 1 {
        Ok(style)
    } else {
        Err("unexpected component after keyword")
    }
}

/// Parses the angle list following the `oblique` keyword.
///
/// Spec: CSS Fonts Level 4 §2.4 and §4.4 — zero angles mean `14deg`; one or two angles define an
/// inclusive range and must lie within `-90deg..=90deg`.
fn parse_oblique(angles: &[&ComponentValue]) -> Result<FontFaceStyle, &'static str> {
    if angles.is_empty() {
        return Ok(FontFaceStyle::Oblique(FontObliqueRange::single(
            DEFAULT_OBLIQUE_DEGREES,
        )));
    }
    let mut degrees = Vec::with_capacity(angles.len());
    for angle in angles {
        let degrees_value = angle_of(angle).ok_or("oblique requires <angle> values")?;
        if !(-90.0..=90.0).contains(&degrees_value) {
            return Err("oblique angle must be within -90deg..90deg");
        }
        degrees.push(degrees_value);
    }
    match degrees.as_slice() {
        [single] => Ok(FontFaceStyle::Oblique(FontObliqueRange::single(*single))),
        [start, end] => Ok(FontFaceStyle::Oblique(FontObliqueRange::new(*start, *end))),
        _ => Err("oblique accepts at most two angles"),
    }
}

/// Parses the `font-weight` descriptor.
///
/// Spec: CSS Fonts Level 4 §4.4 and §2.2.
fn parse_weight_descriptor(values: &[ComponentValue]) -> Result<FontFaceWeight, &'static str> {
    let items = significant(values);
    if items.len() == 1 && ident_is(items[0], "auto") {
        return Ok(FontFaceWeight::Auto);
    }
    if items.is_empty() || items.len() > 2 {
        return Err("expected one or two weight values");
    }
    let mut weights = Vec::with_capacity(items.len());
    for item in &items {
        let weight = if let Some(keyword) = ident_of(item) {
            if keyword.eq_ignore_ascii_case("normal") {
                400.0
            } else if keyword.eq_ignore_ascii_case("bold") {
                700.0
            } else {
                return Err("unsupported font-weight keyword");
            }
        } else {
            number_of(item).ok_or("font-weight must be a number between 1 and 1000")?
        };
        if !(1.0..=1000.0).contains(&weight) {
            return Err("font-weight must be between 1 and 1000");
        }
        weights.push(weight);
    }
    match weights.as_slice() {
        [single] => Ok(FontFaceWeight::Range(FontAxisRange::single(*single))),
        [start, end] => Ok(FontFaceWeight::Range(FontAxisRange::new(*start, *end))),
        _ => Err("expected one or two weight values"),
    }
}

/// Parses the `font-stretch` (`font-width`) descriptor.
///
/// Spec: CSS Fonts Level 4 §4.4, §4.4.1, and §2.3.
fn parse_stretch_descriptor(values: &[ComponentValue]) -> Result<FontFaceStretch, &'static str> {
    let items = significant(values);
    if items.len() == 1 && ident_is(items[0], "auto") {
        return Ok(FontFaceStretch::Auto);
    }
    if items.is_empty() || items.len() > 2 {
        return Err("expected one or two width values");
    }
    let mut widths = Vec::with_capacity(items.len());
    for item in &items {
        let width = if let Some(keyword) = ident_of(item) {
            stretch_percentage(keyword).ok_or("unknown font-stretch keyword")?
        } else {
            let percentage =
                percentage_of(item).ok_or("font-stretch must be a percentage or keyword")?;
            if percentage < 0.0 {
                return Err("font-stretch percentage must not be negative");
            }
            percentage
        };
        widths.push(width);
    }
    match widths.as_slice() {
        [single] => Ok(FontFaceStretch::Range(FontAxisRange::single(*single))),
        [start, end] => Ok(FontFaceStretch::Range(FontAxisRange::new(*start, *end))),
        _ => Err("expected one or two width values"),
    }
}

/// Maps a `font-stretch` keyword to its percentage.
///
/// Spec: CSS Fonts Level 4 §2.3 (keyword-to-percentage table).
fn stretch_percentage(keyword: &str) -> Option<f64> {
    match keyword.to_ascii_lowercase().as_str() {
        "ultra-condensed" => Some(50.0),
        "extra-condensed" => Some(62.5),
        "condensed" => Some(75.0),
        "semi-condensed" => Some(87.5),
        "normal" => Some(100.0),
        "semi-expanded" => Some(112.5),
        "expanded" => Some(125.0),
        "extra-expanded" => Some(150.0),
        "ultra-expanded" => Some(200.0),
        _ => None,
    }
}

/// Parses the `unicode-range` descriptor value from component values.
///
/// Returns `None` when the value is not a valid comma-separated list of `<urange>` values. The
/// returned intervals are in source order and are not merged.
///
/// Spec: CSS Fonts Level 4 §4.5 and CSS Syntax Level 3 §8 (`<urange>` production).
#[must_use]
pub fn parse_unicode_range_values(values: &[ComponentValue]) -> Option<Vec<UnicodeRange>> {
    parse_unicode_range_descriptor(values).ok()
}

/// Parses the `unicode-range` descriptor.
///
/// Spec: CSS Fonts Level 4 §4.5 (`<unicode-range-token>#`).
fn parse_unicode_range_descriptor(
    values: &[ComponentValue],
) -> Result<Vec<UnicodeRange>, &'static str> {
    let mut ranges = Vec::new();
    for entry in split_top_level_commas(values) {
        let trimmed = trim_whitespace_slice(entry);
        if trimmed
            .iter()
            .any(|value| matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        {
            return Err("invalid unicode-range");
        }
        let range = parse_unicode_range_entry(trimmed).ok_or("invalid unicode-range")?;
        ranges.push(range);
    }
    Ok(ranges)
}

/// Parses one `<unicode-range-token>` from its component values.
///
/// The tokenizer merges the `+` prefix and the leading hexadecimal digits of a range into a signed
/// `<number-token>`/`<dimension-token>` (for example `U+0-7F` tokenizes as `U`, `+0`, `-7F`), so
/// the range text is reconstructed from the numeric tokens before applying [`parse_unicode_range`].
///
/// Spec: CSS Fonts Level 4 §4.5 and CSS Syntax Level 3 §4.3 (numeric token consumption).
fn parse_unicode_range_entry(values: &[ComponentValue]) -> Option<UnicodeRange> {
    let (first, rest) = values.split_first()?;
    if !ident_is(first, "u") {
        return None;
    }
    // The grammar is `u '+' ...`, or `u <number-token>`/`u <dimension-token>` where the merged
    // leading `+` is the number's sign character. A bare `u 0` (no plus) is not a `<urange>`.
    let mut saw_plus = false;
    if let Some(ComponentValue::PreservedToken(Token::Delim('+'))) = rest.first() {
        saw_plus = true;
    }
    if !saw_plus {
        let merged_plus = matches!(
            rest.first(),
            Some(ComponentValue::PreservedToken(
                Token::Number { has_sign: true, .. } | Token::Dimension { has_sign: true, .. }
            ))
        );
        if !merged_plus {
            return None;
        }
    }
    let mut body = String::new();
    let mut remaining = rest;
    let mut allow_unmerged_plus = saw_plus;
    let mut saw_separator = false;
    let mut is_first = true;
    while let Some(component) = remaining.first() {
        match component {
            ComponentValue::PreservedToken(Token::Delim('+')) if allow_unmerged_plus => {}
            ComponentValue::PreservedToken(Token::Ident(text)) => body.push_str(text),
            ComponentValue::PreservedToken(Token::Delim(separator @ ('?' | '-'))) => {
                if *separator == '-' {
                    // At most one `-` separates the two endpoints.
                    if saw_separator {
                        return None;
                    }
                    saw_separator = true;
                }
                body.push(*separator);
            }
            _ => {
                if has_merged_minus(component) {
                    // A `-` merged into the number is the range separator.
                    if saw_separator {
                        return None;
                    }
                    saw_separator = true;
                    body.push('-');
                } else if !is_first && has_merged_plus(component) {
                    // A second `+` sign can only come from a later numeric token; the grammar
                    // admits exactly one leading `+` after the `u`.
                    return None;
                }
                body.push_str(&numeric_text(component)?);
            }
        }
        allow_unmerged_plus = false;
        is_first = false;
        remaining = &remaining[1..];
    }
    parse_unicode_range(&format!("U+{body}"))
}

/// Returns whether a numeric token absorbed a leading `+`.
fn has_merged_plus(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(
            Token::Number {
                value: number,
                has_sign,
                ..
            }
            | Token::Dimension {
                value: number,
                has_sign,
                ..
            },
        ) => *has_sign && !number.is_sign_negative(),
        _ => false,
    }
}

/// Returns whether a numeric token absorbed a `-` that separates the two range endpoints.
///
/// `U+0-7F` tokenizes as `U`, `+0`, `-7F`: the separator is part of the signed end number.
fn has_merged_minus(value: &ComponentValue) -> bool {
    match value {
        ComponentValue::PreservedToken(
            Token::Number {
                value: number,
                has_sign,
                ..
            }
            | Token::Dimension {
                value: number,
                has_sign,
                ..
            },
        ) => *has_sign && number.is_sign_negative(),
        _ => false,
    }
}

/// Returns the digit text of a numeric component value.
///
/// A numeric token stores the decimal value of the authored hexadecimal digits, so re-encoding
/// the integer reproduces an equivalent hexadecimal digit string (leading zeros are irrelevant).
/// A dimension unit may itself contain the range separator (`U+0-FF` tokenizes as `0` and `-FF`),
/// so the unit is preserved verbatim and validated by [`parse_unicode_range`].
///
/// Numeric tokens whose hexadecimal digits were consumed as a scientific exponent (for example
/// `4E00`, tokenized as the number `4e0`) have no exact integer value, so they are rejected rather
/// than guessed: [`numeric_text`] returns `None` for them.
fn numeric_text(value: &ComponentValue) -> Option<String> {
    match value {
        ComponentValue::PreservedToken(Token::Number {
            int_value: Some(number),
            ..
        }) => Some(integer_text(*number)),
        ComponentValue::PreservedToken(Token::Dimension {
            int_value: Some(number),
            unit,
            ..
        }) => Some(format!("{}{unit}", integer_text(*number))),
        _ => None,
    }
}

/// Re-encodes an integer as its absolute decimal digit string.
fn integer_text(number: i64) -> String {
    number.unsigned_abs().to_string()
}

/// Parses one `<unicode-range-token>`.
///
/// Accepted forms are a single code point (`U+416`), an inclusive interval (`U+400-4ff`), and a
/// trailing-wildcard range (`U+4??`); wildcard ranges without an initial digit are equivalent to a
/// leading zero digit, and ranges that extend past `U+10FFFF` are invalid.
///
/// Spec: CSS Fonts Level 4 §4.5.
#[must_use]
pub fn parse_unicode_range(text: &str) -> Option<UnicodeRange> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("U+")
        .or_else(|| trimmed.strip_prefix("u+"))?;
    if body.is_empty() {
        return None;
    }
    match body.split_once('-') {
        Some((start_text, end_text)) => {
            let start = parse_code_point(start_text)?;
            let end = parse_code_point(end_text)?;
            (start <= end && end <= MAX_UNICODE).then_some(UnicodeRange { start, end })
        }
        None => parse_wildcard_range(body),
    }
}

/// Parses one to six hexadecimal digits as a Unicode code point.
fn parse_code_point(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(text, 16).ok()
}

/// Parses the wildcard form of a `<unicode-range-token>` (`U+4??`, `U+???`).
fn parse_wildcard_range(text: &str) -> Option<UnicodeRange> {
    let digits = text.bytes().take_while(u8::is_ascii_hexdigit).count();
    let rest = &text[digits..];
    let wildcards = rest.len();
    if wildcards > 5 || digits + wildcards > 6 || !rest.bytes().all(|byte| byte == b'?') {
        return None;
    }
    let base = if digits == 0 {
        0
    } else {
        u32::from_str_radix(&text[..digits], 16).ok()?
    };
    let shift = u32::try_from(wildcards).ok()?.checked_mul(4)?;
    let start = base.checked_shl(shift)?;
    let end = start | (1u32.checked_shl(shift)? - 1);
    (end <= MAX_UNICODE).then_some(UnicodeRange { start, end })
}

/// Parses the `font-display` descriptor.
///
/// Spec: CSS Fonts Level 4 §4.9.
fn parse_display_descriptor(values: &[ComponentValue]) -> Result<FontFaceDisplay, &'static str> {
    let items = significant(values);
    if items.len() != 1 {
        return Err("expected one font-display keyword");
    }
    let Some(keyword) = ident_of(items[0]) else {
        return Err("expected a font-display keyword");
    };
    match keyword.to_ascii_lowercase().as_str() {
        "auto" => Ok(FontFaceDisplay::Auto),
        "block" => Ok(FontFaceDisplay::Block),
        "swap" => Ok(FontFaceDisplay::Swap),
        "fallback" => Ok(FontFaceDisplay::Fallback),
        "optional" => Ok(FontFaceDisplay::Optional),
        _ => Err("unknown font-display keyword"),
    }
}

/// Returns the component values that are not whitespace tokens.
fn significant(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values
        .iter()
        .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect()
}

/// Returns the identifier text of an `<ident-token>` component value.
fn ident_of(value: &ComponentValue) -> Option<&str> {
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident),
        _ => None,
    }
}

/// Returns whether a component value is the given keyword (ASCII case-insensitive).
fn ident_is(value: &ComponentValue, keyword: &str) -> bool {
    ident_of(value).is_some_and(|ident| ident.eq_ignore_ascii_case(keyword))
}

/// Returns the numeric value of a `<number-token>` component value.
fn number_of(value: &ComponentValue) -> Option<f64> {
    match value {
        ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
        _ => None,
    }
}

/// Returns the numeric value of a `<percentage-token>` component value.
fn percentage_of(value: &ComponentValue) -> Option<f64> {
    match value {
        ComponentValue::PreservedToken(Token::Percentage { value, .. }) => Some(*value),
        _ => None,
    }
}

/// Parsed `@font-palette-values` descriptors (CSS Fonts 4 §9.2).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FontPaletteValues {
    /// `font-family` names the palette applies to, in declared order and
    /// original case; empty when the descriptor is missing or invalid, which
    /// makes the rule apply to no family.
    pub families: Vec<String>,
    /// `base-palette` choice; the default is `CPAL` palette `0`.
    pub base_palette: PaletteBase,
    /// `override-colors` entries as `(palette_entry_index, srgba)` in
    /// declared order. An index past the palette's entries overrides
    /// nothing but stays valid (CSS Fonts 4 §9.2).
    pub override_colors: Vec<(u32, crate::color::Rgba)>,
}

/// `base-palette` descriptor value (CSS Fonts 4 §9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteBase {
    /// First palette marked usable with a light background.
    Light,
    /// First palette marked usable with a dark background.
    Dark,
    /// Zero-based `CPAL` palette index; the initial value is `0`.
    #[default]
    Index0,
    /// Explicit zero-based `CPAL` palette index.
    Index(u16),
}

/// Parses the descriptors of one `@font-palette-values` rule.
///
/// Spec: CSS Fonts 4 §9.2. Invalid descriptor declarations leave that
/// descriptor at its initial value; within one descriptor the last valid
/// declaration wins.
#[must_use]
pub fn parse_font_palette_values(descriptors: &[RawDeclaration]) -> FontPaletteValues {
    let mut out = FontPaletteValues::default();
    for declaration in descriptors {
        match declaration.name.to_ascii_lowercase().as_str() {
            "font-family" => {
                let mut families = Vec::new();
                let mut valid = true;
                for group in split_on_commas(&declaration.value) {
                    if let Ok(name) = parse_family_name(group, true) {
                        families.push(name);
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid && !families.is_empty() {
                    out.families = families;
                }
            }
            "base-palette" => {
                let items = significant(&declaration.value);
                match items.as_slice() {
                    [single]
                        if ident_of(single).is_some_and(|k| k.eq_ignore_ascii_case("light")) =>
                    {
                        out.base_palette = PaletteBase::Light;
                    }
                    [single]
                        if ident_of(single).is_some_and(|k| k.eq_ignore_ascii_case("dark")) =>
                    {
                        out.base_palette = PaletteBase::Dark;
                    }
                    [single] => {
                        if let Some(index) = palette_entry_index(single)
                            && let Ok(index) = u16::try_from(index)
                        {
                            out.base_palette = PaletteBase::Index(index);
                        }
                    }
                    _ => {}
                }
            }
            "override-colors" => {
                let mut overrides = Vec::new();
                let mut valid = true;
                for group in split_on_commas(&declaration.value) {
                    let items = significant(group);
                    let Some((first, color_values)) = items.split_first() else {
                        valid = false;
                        break;
                    };
                    let Some(index) = palette_entry_index(first) else {
                        valid = false;
                        break;
                    };
                    let Ok(entry) = u32::try_from(index) else {
                        valid = false;
                        break;
                    };
                    let owned: Vec<ComponentValue> =
                        color_values.iter().map(|value| (*value).clone()).collect();
                    let Ok(color) = crate::color::parse_color_from_values(&owned) else {
                        valid = false;
                        break;
                    };
                    overrides.push((
                        entry,
                        color.resolve(crate::color::Rgba::from_u8(0, 0, 0, 255), false),
                    ));
                }
                if valid && !overrides.is_empty() {
                    out.override_colors = overrides;
                }
            }
            _ => {}
        }
    }
    out
}

/// A non-negative integer palette-entry index: a plain `<integer>` or a math
/// function resolved against the initial typographic context (CSS Fonts 4
/// §9.2, CSS Values 4 §10).
fn palette_entry_index(value: &ComponentValue) -> Option<i64> {
    match value {
        ComponentValue::PreservedToken(Token::Number {
            int_value: Some(index),
            has_sign: false,
            ..
        }) => Some(*index),
        ComponentValue::Function { name, value } => {
            let expr = crate::values::CalcExpr::parse_function(name, value).ok()?;
            let number =
                expr.resolve_number_with(&crate::values::ValueContext::default(), &|_| 0.0)?;
            (number.is_finite() && number >= 0.0).then(|| {
                #[allow(clippy::cast_possible_truncation)]
                {
                    number.round() as i64
                }
            })
        }
        _ => None,
    }
}

/// Splits a component-value list on top-level commas, trimming whitespace.
fn split_on_commas(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut groups = Vec::new();
    let mut start = 0;
    for (index, value) in values.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Comma)) {
            groups.push(trim_whitespace_slice(&values[start..index]));
            start = index + 1;
        }
    }
    groups.push(trim_whitespace_slice(&values[start..]));
    groups.retain(|group| !group.is_empty());
    groups
}

/// Returns the angle of a `<dimension-token>` or angle math function in degrees.
fn angle_of(value: &ComponentValue) -> Option<f64> {
    match value {
        ComponentValue::PreservedToken(Token::Dimension { value, unit, .. }) => {
            AngleUnit::from_ident(unit).map(|unit| {
                Angle {
                    value: *value,
                    unit,
                }
                .to_degrees()
            })
        }
        ComponentValue::Function { .. } => parse_angle(std::slice::from_ref(value))
            .ok()
            .map(Angle::to_degrees),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_component_values_str, parse_declaration_list};
    use crate::stylesheet::Stylesheet;

    fn parse(declarations: &str) -> FontFaceDescriptors {
        parse_font_face_descriptors(&parse_declaration_list(declarations))
    }

    fn has_diagnostic(descriptors: &FontFaceDescriptors, descriptor: &str) -> bool {
        descriptors
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.descriptor == descriptor)
    }

    #[test]
    fn parses_all_supported_descriptors_from_a_stylesheet() {
        let sheet = Stylesheet::parse(
            r#"@font-face {
                font-family: "Aux Text";
                src: url(aux-text.woff2) format("woff2") tech(variations),
                     url("aux-text.woff") format(woff),
                     local("Aux Text Fallback");
                font-style: oblique 10deg 20deg;
                font-weight: 350 700;
                font-stretch: 87.5% 125%;
                unicode-range: U+0-7F, U+4??, U+0025-00FF;
                font-display: swap;
            }"#,
        );
        assert_eq!(sheet.font_faces.len(), 1);
        let parsed = sheet.font_faces[0].parse_descriptors();
        assert!(parsed.is_valid());
        assert_eq!(parsed.family.as_deref(), Some("Aux Text"));
        assert_eq!(
            parsed.sources,
            vec![
                FontFaceSource::Url {
                    url: "aux-text.woff2".to_owned(),
                    formats: vec!["woff2".to_owned()],
                    techs: vec!["variations".to_owned()],
                },
                FontFaceSource::Url {
                    url: "aux-text.woff".to_owned(),
                    formats: vec!["woff".to_owned()],
                    techs: Vec::new(),
                },
                FontFaceSource::Local("Aux Text Fallback".to_owned()),
            ]
        );
        assert_eq!(
            parsed.style,
            FontFaceStyle::Oblique(FontObliqueRange::new(10.0, 20.0))
        );
        assert_eq!(
            parsed.weight,
            FontFaceWeight::Range(FontAxisRange::new(350.0, 700.0))
        );
        assert_eq!(
            parsed.stretch,
            FontFaceStretch::Range(FontAxisRange::new(87.5, 125.0))
        );
        assert_eq!(
            parsed.unicode_ranges,
            vec![
                UnicodeRange {
                    start: 0x00,
                    end: 0x7F
                },
                UnicodeRange {
                    start: 0x400,
                    end: 0x4FF
                },
                UnicodeRange {
                    start: 0x25,
                    end: 0xFF
                },
            ]
        );
        assert_eq!(parsed.display, FontFaceDisplay::Swap);
        assert_eq!(parsed.diagnostics, vec![]);
    }

    #[test]
    fn parses_quoted_and_unquoted_urls_and_local_names() {
        let parsed = parse(
            r#"src: local(Gentium), local("Gentium Bold"), url(fonts/a.otf) format(opentype),
               url("fonts/b.woff2") format("woff2") tech(incremental, color-COLRv1)"#,
        );
        assert_eq!(
            parsed.sources,
            vec![
                FontFaceSource::Local("Gentium".to_owned()),
                FontFaceSource::Local("Gentium Bold".to_owned()),
                FontFaceSource::Url {
                    url: "fonts/a.otf".to_owned(),
                    formats: vec!["opentype".to_owned()],
                    techs: Vec::new(),
                },
                FontFaceSource::Url {
                    url: "fonts/b.woff2".to_owned(),
                    formats: vec!["woff2".to_owned()],
                    techs: vec!["incremental".to_owned(), "color-COLRv1".to_owned()],
                },
            ]
        );
        assert_eq!(parsed.diagnostics, vec![]);
    }

    #[test]
    fn skips_unusable_source_entries_but_keeps_the_rest() {
        let parsed = parse(
            "src: url(a.woff2) format(zebra), bogus(), local(serif), url(b.woff2) format(woff2)",
        );
        assert_eq!(
            parsed.sources,
            vec![FontFaceSource::Url {
                url: "b.woff2".to_owned(),
                formats: vec!["woff2".to_owned()],
                techs: Vec::new(),
            }]
        );
        assert_eq!(parsed.diagnostics.len(), 3);
        assert!(has_diagnostic(&parsed, "src"));

        let no_source = parse("src: local(inherit)");
        assert_eq!(no_source.sources, vec![]);
        assert_eq!(no_source.diagnostics.len(), 2);
    }

    #[test]
    fn honors_last_declaration_for_each_descriptor() {
        let parsed = parse(
            "font-family: First; font-family: Second; font-weight: 700; font-weight: 300; \
             font-stretch: expanded; font-width: condensed",
        );
        assert_eq!(parsed.family.as_deref(), Some("Second"));
        assert_eq!(
            parsed.weight,
            FontFaceWeight::Range(FontAxisRange::single(300.0))
        );
        assert_eq!(
            parsed.stretch,
            FontFaceStretch::Range(FontAxisRange::single(75.0))
        );

        // The last declaration is invalid, so the descriptor keeps its initial value rather than
        // falling back to the earlier valid declaration.
        let invalid_last = parse("font-weight: 700; font-weight: 5000");
        assert_eq!(invalid_last.weight, FontFaceWeight::Auto);
        assert!(has_diagnostic(&invalid_last, "font-weight"));
    }

    #[test]
    fn parses_font_weight_keywords_numbers_and_ranges() {
        assert_eq!(
            parse("font-weight: normal").weight,
            FontFaceWeight::Range(FontAxisRange::single(400.0))
        );
        assert_eq!(
            parse("font-weight: bold").weight,
            FontFaceWeight::Range(FontAxisRange::single(700.0))
        );
        assert_eq!(
            parse("font-weight: 650").weight,
            FontFaceWeight::Range(FontAxisRange::single(650.0))
        );
        assert_eq!(
            parse("font-weight: bold 900").weight,
            FontFaceWeight::Range(FontAxisRange::new(700.0, 900.0))
        );
        assert_eq!(
            parse("font-weight: 700 400").weight,
            FontFaceWeight::Range(FontAxisRange::new(400.0, 700.0))
        );
        assert_eq!(parse("font-weight: auto").weight, FontFaceWeight::Auto);
        assert_eq!(
            parse("font-weight: auto").weight.range(),
            FontAxisRange::single(400.0)
        );
    }

    #[test]
    fn rejects_invalid_font_weight_values() {
        for declarations in [
            "font-weight: 0",
            "font-weight: 1001",
            "font-weight: -100",
            "font-weight: bold 700 extra",
            "font-weight: bolder",
            "font-weight: 50%",
        ] {
            let parsed = parse(declarations);
            assert_eq!(
                parsed.weight,
                FontFaceWeight::Auto,
                "expected initial weight for {declarations}"
            );
            assert!(has_diagnostic(&parsed, "font-weight"));
        }
    }

    #[test]
    fn parses_font_stretch_keywords_percentages_and_ranges() {
        for (keyword, expected) in [
            ("ultra-condensed", 50.0),
            ("extra-condensed", 62.5),
            ("condensed", 75.0),
            ("semi-condensed", 87.5),
            ("normal", 100.0),
            ("semi-expanded", 112.5),
            ("expanded", 125.0),
            ("extra-expanded", 150.0),
            ("ultra-expanded", 200.0),
        ] {
            let parsed = parse(&format!("font-stretch: {keyword}"));
            assert_eq!(
                parsed.stretch,
                FontFaceStretch::Range(FontAxisRange::single(expected))
            );
        }
        assert_eq!(
            parse("font-width: 0%").stretch,
            FontFaceStretch::Range(FontAxisRange::single(0.0))
        );
        assert_eq!(
            parse("font-stretch: 150% 75%").stretch,
            FontFaceStretch::Range(FontAxisRange::new(75.0, 150.0))
        );
        assert_eq!(
            parse("font-stretch: condensed expanded").stretch,
            FontFaceStretch::Range(FontAxisRange::new(75.0, 125.0))
        );
        assert_eq!(parse("font-stretch: auto").stretch, FontFaceStretch::Auto);
        assert_eq!(
            parse("font-stretch: auto").stretch.range(),
            FontAxisRange::single(100.0)
        );
    }

    #[test]
    fn rejects_invalid_font_stretch_values() {
        for declarations in [
            "font-stretch: -10%",
            "font-stretch: 50 100",
            "font-stretch: wide",
            "font-stretch: 100% 200% 300%",
        ] {
            let parsed = parse(declarations);
            assert_eq!(
                parsed.stretch,
                FontFaceStretch::Auto,
                "expected initial stretch for {declarations}"
            );
            assert!(has_diagnostic(&parsed, "font-stretch"));
        }
    }

    #[test]
    fn parses_font_style_keywords_oblique_angles_and_ranges() {
        assert_eq!(parse("font-style: auto").style, FontFaceStyle::Auto);
        assert_eq!(parse("font-style: normal").style, FontFaceStyle::Normal);
        assert_eq!(parse("font-style: italic").style, FontFaceStyle::Italic);
        assert_eq!(parse("font-style: left").style, FontFaceStyle::Left);
        assert_eq!(parse("font-style: right").style, FontFaceStyle::Right);
        assert_eq!(
            parse("font-style: oblique").style,
            FontFaceStyle::Oblique(FontObliqueRange::single(14.0))
        );
        assert_eq!(
            parse("font-style: oblique 0.25turn").style,
            FontFaceStyle::Oblique(FontObliqueRange::single(90.0))
        );
        assert_eq!(
            parse("font-style: oblique 20deg 10deg").style,
            FontFaceStyle::Oblique(FontObliqueRange::new(10.0, 20.0))
        );
        assert_eq!(
            parse("font-style: oblique -10deg 0deg").style,
            FontFaceStyle::Oblique(FontObliqueRange::new(-10.0, 0.0))
        );
    }

    #[test]
    fn rejects_invalid_font_style_values() {
        for declarations in [
            "font-style: oblique 120deg",
            "font-style: oblique -91deg",
            "font-style: oblique 10deg 20deg 30deg",
            "font-style: oblique 10",
            "font-style: italic bold",
            "font-style: bolder",
        ] {
            let parsed = parse(declarations);
            assert_eq!(
                parsed.style,
                FontFaceStyle::Auto,
                "expected initial style for {declarations}"
            );
            assert!(has_diagnostic(&parsed, "font-style"));
        }
    }

    #[test]
    fn parses_unicode_range_forms() {
        assert_eq!(
            parse_unicode_range("U+416"),
            Some(UnicodeRange {
                start: 0x416,
                end: 0x416
            })
        );
        assert_eq!(
            parse_unicode_range("u+400-4ff"),
            Some(UnicodeRange {
                start: 0x400,
                end: 0x4FF
            })
        );
        assert_eq!(
            parse_unicode_range("U+4??"),
            Some(UnicodeRange {
                start: 0x400,
                end: 0x4FF
            })
        );
        assert_eq!(
            parse_unicode_range("U+???"),
            Some(UnicodeRange {
                start: 0x000,
                end: 0xFFF
            })
        );
        assert_eq!(
            parse_unicode_range("U+0-10FFFF"),
            Some(UnicodeRange {
                start: 0,
                end: MAX_UNICODE
            })
        );

        let parsed = parse("unicode-range: U+A5, U+3400-4DBF, U+30??, U+FF00-FF9F");
        assert_eq!(
            parsed.unicode_ranges,
            vec![
                UnicodeRange {
                    start: 0xA5,
                    end: 0xA5
                },
                UnicodeRange {
                    start: 0x3400,
                    end: 0x4DBF
                },
                UnicodeRange {
                    start: 0x3000,
                    end: 0x30FF
                },
                UnicodeRange {
                    start: 0xFF00,
                    end: 0xFF9F
                },
            ]
        );
    }

    #[test]
    fn rejects_invalid_unicode_ranges() {
        for text in [
            "U+110000",
            "U+FF-0",
            "U+??????",
            "U+",
            "U+4??-5??",
            "U+0 - 7F",
            "0-7F",
            "U+ZZ",
        ] {
            assert_eq!(parse_unicode_range(text), None, "expected invalid {text}");
        }

        // Five trailing wildcards are permitted and cover U+0-0FFFFF.
        assert_eq!(
            parse_unicode_range("U+?????"),
            Some(UnicodeRange {
                start: 0,
                end: 0xF_FFFF
            })
        );

        let parsed = parse("unicode-range: U+0-7F, U+110000");
        assert_eq!(parsed.unicode_ranges, vec![]);
        assert!(has_diagnostic(&parsed, "unicode-range"));
    }

    #[test]
    fn unicode_range_values_require_the_plus_sign_and_serialize_canonically() {
        let values = parse_component_values_str("u/**/+/**/a/**/?");
        assert_eq!(
            parse_unicode_range_values(&values),
            Some(vec![UnicodeRange {
                start: 0xA0,
                end: 0xAF
            }])
        );
        assert_eq!(
            parse_unicode_range_values(&values).map(|ranges| ranges
                .iter()
                .map(|range| range.to_css())
                .collect::<Vec<_>>()),
            Some(vec!["U+A0-AF".to_owned()])
        );

        // `u 0` has no `+`, so it is not a `<urange>`.
        for invalid in ["u/**/0", "u0", "u+0+1", "u+0-0-1"] {
            let values = parse_component_values_str(invalid);
            assert_eq!(
                parse_unicode_range_values(&values),
                None,
                "expected invalid {invalid}"
            );
        }

        assert_eq!(UnicodeRange { start: 0, end: 0 }.to_css(), "U+0".to_owned());
        assert_eq!(
            UnicodeRange {
                start: 0x10_FFFF,
                end: 0x10_FFFF
            }
            .to_css(),
            "U+10FFFF".to_owned()
        );
    }

    #[test]
    fn exponent_shaped_hex_digits_fall_back_to_the_initial_range() {
        // The crate tokenizer has no `<unicode-range-token>` (CSS Syntax Level 3 §4.3.7), so the
        // hex digits of `U+4E00` are consumed as the scientific number `4e0` and their exact digit
        // string is unrecoverable. Reject the descriptor instead of guessing a range; an omitted
        // `unicode-range` covers the whole codespace.
        let parsed = parse("unicode-range: U+4E00-9FFF");
        assert_eq!(parsed.unicode_ranges, vec![]);
        assert!(has_diagnostic(&parsed, "unicode-range"));
        assert!(parsed.covers_char('字'));
    }

    #[test]
    fn empty_unicode_range_covers_the_whole_codespace() {
        let parsed = parse("font-family: Aux; src: local(Aux)");
        assert_eq!(parsed.unicode_ranges, vec![]);
        assert!(parsed.covers(0));
        assert!(parsed.covers_char('\u{10FFFF}'));
        assert!(parsed.covers_char('字'));

        let restricted = parse("unicode-range: U+0-7F, U+5B00-5BFF");
        assert!(restricted.covers_char('A'));
        assert!(restricted.covers_char('字'));
        assert!(!restricted.covers_char('é'));
        assert!(!restricted.covers(0x1F600));
    }

    #[test]
    fn parses_font_display_keywords_and_rejects_others() {
        assert_eq!(parse("font-display: auto").display, FontFaceDisplay::Auto);
        assert_eq!(parse("font-display: block").display, FontFaceDisplay::Block);
        assert_eq!(parse("font-display: swap").display, FontFaceDisplay::Swap);
        assert_eq!(
            parse("font-display: fallback").display,
            FontFaceDisplay::Fallback
        );
        assert_eq!(
            parse("font-display: optional").display,
            FontFaceDisplay::Optional
        );

        for declarations in ["font-display: immediate", "font-display: swap block"] {
            let parsed = parse(declarations);
            assert_eq!(parsed.display, FontFaceDisplay::Auto);
            assert!(has_diagnostic(&parsed, "font-display"));
        }
    }

    #[test]
    fn parses_font_family_names_and_rejects_reserved_idents() {
        assert_eq!(
            parse("font-family: Aux Text").family.as_deref(),
            Some("Aux Text")
        );
        assert_eq!(
            parse(r#"font-family: "Aux Text""#).family.as_deref(),
            Some("Aux Text")
        );
        assert_eq!(
            parse(r#"font-family: "serif""#).family.as_deref(),
            Some("serif")
        );

        for declarations in [
            "font-family: serif",
            "font-family: sans-serif",
            "font-family: inherit",
            "font-family: Aux, Text",
            "font-family: 21st Century",
        ] {
            let parsed = parse(declarations);
            assert_eq!(parsed.family, None, "expected no family for {declarations}");
            assert!(has_diagnostic(&parsed, "font-family"));
        }
    }

    #[test]
    fn requires_family_and_src_for_font_matching() {
        let missing_src = parse("font-family: Aux");
        assert!(!missing_src.is_valid());
        assert_eq!(missing_src.family.as_deref(), Some("Aux"));

        let missing_family = parse("src: local(Aux)");
        assert!(!missing_family.is_valid());

        let complete = parse("font-family: Aux; src: local(Aux)");
        assert!(complete.is_valid());
        assert_eq!(complete.diagnostics, vec![]);

        let empty = parse("");
        assert!(!empty.is_valid());
        assert_eq!(empty.weight, FontFaceWeight::Auto);
        assert_eq!(empty.stretch, FontFaceStretch::Auto);
        assert_eq!(empty.style, FontFaceStyle::Auto);
        assert_eq!(empty.display, FontFaceDisplay::Auto);
    }

    #[test]
    fn ignores_unknown_descriptors() {
        let parsed = parse(
            "font-family: Aux; src: local(Aux); ascent-override: 90%; font-feature-settings: 'liga'",
        );
        assert!(parsed.is_valid());
        assert_eq!(parsed.diagnostics, vec![]);
    }

    #[test]
    fn normalizes_legacy_variation_format_strings() {
        // Spec: CSS Fonts Level 4 §4.3.1 — legacy `*-variations` format strings
        // normalize to their base format keyword plus `tech(variations)`.
        let parsed = parse(
            r#"font-family: sohne-var;
               src: url(./Sohne.woff2) format("woff2-variations"),
                    url(./Sohne.ttf) format("truetype-variations");
               font-weight: 1 1000"#,
        );
        assert!(parsed.is_valid());
        assert_eq!(
            parsed.sources,
            vec![
                FontFaceSource::Url {
                    url: "./Sohne.woff2".to_owned(),
                    formats: vec!["woff2".to_owned()],
                    techs: vec!["variations".to_owned()],
                },
                FontFaceSource::Url {
                    url: "./Sohne.ttf".to_owned(),
                    formats: vec!["truetype".to_owned()],
                    techs: vec!["variations".to_owned()],
                },
            ]
        );
    }
}
