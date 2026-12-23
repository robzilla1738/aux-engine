#![forbid(unsafe_code)]

//! Per-face adjustments a text run carries into shaping: size adjustment,
//! `font-variant-*` values that depend on the matched face, and the
//! `@font-face` descriptors and `@font-feature-values` rules they combine with.
//!
//! Spec: CSS Fonts 4 §6 (font feature properties), §7.2 (feature precedence),
//! §8.4 (`font-size-adjust`), and CSS Fonts 5 §2.1–§2.2 (`size-adjust` and the
//! metric override descriptors).

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use harfrust::Script;
use skrifa::raw::TableProvider;
use skrifa::raw::types::{F48Dot16, Tag};

use crate::face::{Face, FontQuery, FontSet, Variation};

/// OpenType features by tag, as one shaping call receives them.
pub type FeatureSettings = BTreeMap<[u8; 4], u32>;

/// Scale of a synthesized small capital relative to the run's font size.
///
/// CSS Fonts 4 §6.6 asks for uppercase glyphs "scaled down" without fixing the
/// ratio; the OS/2 metrics have no small-cap height either.
pub const SYNTHETIC_SMALL_CAP_SCALE: f64 = 0.7;

/// Scale of a synthesized subscript or superscript when the face carries no
/// OS/2 script metrics (CSS Fonts 4 §6.5).
const SYNTHETIC_SCRIPT_SCALE: f64 = 2.0 / 3.0;

/// The font metric `font-size-adjust` normalizes (CSS Fonts 4 §8.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AdjustMetric {
    /// `ex-height`: x-height over font size (the initial metric).
    #[default]
    ExHeight,
    /// `cap-height`: cap height over font size.
    CapHeight,
    /// `ch-width`: advance width of U+0030 over font size.
    ChWidth,
    /// `ic-width`: advance width of U+6C34 over font size.
    IcWidth,
    /// `ic-height`: advance height of U+6C34 over font size.
    IcHeight,
}

/// Computed `font-size-adjust` (CSS Fonts 4 §8.4).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum FontSizeAdjust {
    /// `none`.
    #[default]
    None,
    /// `<metric>? <number>`.
    Number(AdjustMetric, f64),
    /// `<metric>? from-font`: the first available font's own aspect value.
    FromFont(AdjustMetric),
}

/// Computed `font-variant-caps` (CSS Fonts 4 §6.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FontVariantCaps {
    /// `normal`.
    #[default]
    Normal,
    /// `small-caps`.
    SmallCaps,
    /// `all-small-caps`.
    AllSmallCaps,
    /// `petite-caps`.
    PetiteCaps,
    /// `all-petite-caps`.
    AllPetiteCaps,
    /// `unicase`.
    Unicase,
    /// `titling-caps`.
    TitlingCaps,
}

/// Which letters a run draws as synthesized small capitals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum SyntheticCaps {
    /// None: the face has the feature, or synthesis is off.
    #[default]
    None,
    /// Lowercase letters only.
    Lower,
    /// Lowercase and uppercase letters.
    All,
    /// Uppercase letters only (`unicase`).
    Upper,
}

/// Computed `font-variant-position` (CSS Fonts 4 §6.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FontVariantPosition {
    /// `normal`.
    #[default]
    Normal,
    /// `sub`.
    Sub,
    /// `super`.
    Super,
}

/// Computed `font-variant-emoji` (CSS Fonts 4 §6.13).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FontVariantEmoji {
    /// `normal`: the user agent chooses the presentation.
    #[default]
    Normal,
    /// `text`: as if U+FE0E followed.
    Text,
    /// `emoji`: as if U+FE0F followed.
    Emoji,
    /// `unicode`: the character's Unicode default presentation.
    Unicode,
}

/// The functional values of `font-variant-alternates`, which double as the
/// feature-type blocks of `@font-feature-values` (CSS Fonts 4 §6.8, §6.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AlternateKind {
    /// `stylistic()` / `@stylistic`.
    Stylistic,
    /// `styleset()` / `@styleset`.
    Styleset,
    /// `character-variant()` / `@character-variant`.
    CharacterVariant,
    /// `swash()` / `@swash`.
    Swash,
    /// `ornaments()` / `@ornaments`.
    Ornaments,
    /// `annotation()` / `@annotation`.
    Annotation,
}

impl AlternateKind {
    /// The kind a functional notation or at-rule name selects.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [
            ("stylistic", Self::Stylistic),
            ("styleset", Self::Styleset),
            ("character-variant", Self::CharacterVariant),
            ("swash", Self::Swash),
            ("ornaments", Self::Ornaments),
            ("annotation", Self::Annotation),
        ]
        .into_iter()
        .find_map(|(keyword, kind)| name.eq_ignore_ascii_case(keyword).then_some(kind))
    }
}

/// The parts of a font request that only the matched face can resolve.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FontTuning {
    /// `font-size-adjust`.
    pub size_adjust: FontSizeAdjust,
    /// `font-variant-caps`.
    pub caps: FontVariantCaps,
    /// `font-synthesis-small-caps: none`.
    pub no_synthetic_small_caps: bool,
    /// `font-variant-position`.
    pub position: FontVariantPosition,
    /// `font-synthesis-position: none`.
    pub no_synthetic_position: bool,
    /// `font-variant-emoji`.
    pub emoji: FontVariantEmoji,
    /// Named `font-variant-alternates` values in the order written.
    pub alternates: Vec<(AlternateKind, String)>,
    /// `font-language-override`: an OpenType language system tag.
    pub language_override: Option<[u8; 4]>,
}

impl Hash for FontTuning {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.size_adjust {
            FontSizeAdjust::None => 0u8.hash(state),
            FontSizeAdjust::Number(metric, value) => (1u8, metric, value.to_bits()).hash(state),
            FontSizeAdjust::FromFont(metric) => (2u8, metric).hash(state),
        }
        self.caps.hash(state);
        self.no_synthetic_small_caps.hash(state);
        self.position.hash(state);
        self.no_synthetic_position.hash(state);
        self.emoji.hash(state);
        self.alternates.hash(state);
        self.language_override.hash(state);
    }
}

/// An OpenType language system tag from a CSS `font-language-override` string.
///
/// Spec: CSS Fonts 4 §6.14 — up to four ASCII characters, padded with spaces.
#[must_use]
pub fn language_system_tag(tag: &str) -> Option<[u8; 4]> {
    let bytes = tag.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 || !bytes.iter().all(|byte| (0x20..0x7F).contains(byte))
    {
        return None;
    }
    let mut padded = [b' '; 4];
    padded[..bytes.len()].copy_from_slice(bytes);
    Some(padded)
}

/// `@font-face` metric descriptors as fractions of the used font size.
///
/// Spec: CSS Fonts 5 §2.1 (`ascent-override`, `descent-override`,
/// `line-gap-override`) and §2.2 (`size-adjust`). `None` keeps the font's value.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MetricOverrides {
    /// `size-adjust`; `1.0` when absent.
    pub size_adjust: Option<f64>,
    /// `ascent-override`.
    pub ascent: Option<f64>,
    /// `descent-override`.
    pub descent: Option<f64>,
    /// `line-gap-override`.
    pub line_gap: Option<f64>,
}

/// Feature indexes by family, feature type, and author-defined name.
///
/// Spec: CSS Fonts 4 §6.9. Family names match case-insensitively; value names
/// are case-sensitive identifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontFeatureValues {
    families: HashMap<String, HashMap<(AlternateKind, String), Vec<u32>>>,
}

impl FontFeatureValues {
    /// Whether no rule defined a value.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
    }

    /// Defines `name` for `family`, replacing an earlier definition.
    pub fn define(&mut self, family: &str, kind: AlternateKind, name: &str, values: Vec<u32>) {
        self.families
            .entry(family.to_lowercase())
            .or_default()
            .insert((kind, name.to_owned()), values);
    }

    fn get(&self, family: &str, kind: AlternateKind, name: &str) -> Option<&[u32]> {
        self.families
            .get(&family.to_lowercase())?
            .get(&(kind, name.to_owned()))
            .map(Vec::as_slice)
    }
}

/// How one run of a face is shaped once its request has met the face.
pub(crate) struct RunTuning {
    /// Features in effect, lowest precedence already overridden.
    pub features: FeatureSettings,
    /// Letters drawn as synthesized small capitals.
    pub caps: SyntheticCaps,
    /// Glyph scale and baseline shift (up, in ems of the run size) of a
    /// synthesized subscript or superscript.
    pub script: Option<(f64, f64)>,
}

impl RunTuning {
    /// Combines `query`, the property-level `settings`, and `face`.
    ///
    /// Spec: CSS Fonts 4 §7.2. The `@font-face` descriptor is overridden by the
    /// `font-variant-*` properties, which `font-feature-settings` (already in
    /// `settings`) overrides.
    pub(crate) fn resolve(
        fonts: &FontSet,
        face: &Face,
        query: &FontQuery,
        script: Option<Script>,
        settings: &FeatureSettings,
    ) -> Self {
        let tuning = &query.tuning;
        let mut features = face.feature_descriptor().clone();
        for (kind, name) in &tuning.alternates {
            if let Some(values) = fonts.feature_values().get(face.family(), *kind, name) {
                alternate_features(*kind, values, &mut features);
            }
        }
        let has = |tag: &[u8; 4]| face.has_substitution(*tag, script);
        let (caps_tags, mut caps) = caps_features(tuning.caps, has);
        for tag in caps_tags {
            features.insert(*tag, 1);
        }
        if tuning.no_synthetic_small_caps {
            caps = SyntheticCaps::None;
        }
        let position = match tuning.position {
            FontVariantPosition::Normal => None,
            FontVariantPosition::Sub => Some(*b"subs"),
            FontVariantPosition::Super => Some(*b"sups"),
        };
        let mut synthetic_script = None;
        if let Some(tag) = position {
            if has(&tag) {
                features.insert(tag, 1);
            } else if !tuning.no_synthetic_position {
                synthetic_script = Some(face.synthetic_script(tuning.position));
            }
        }
        features.extend(settings.iter().map(|(tag, value)| (*tag, *value)));
        Self {
            features,
            caps,
            script: synthetic_script,
        }
    }
}

/// Features and fallback synthesis for one caps value on a face.
///
/// Spec: CSS Fonts 4 §6.6 — petite capitals fall back to small capitals before
/// anything is synthesized, and `titling-caps` is never synthesized.
fn caps_features(
    caps: FontVariantCaps,
    has: impl Fn(&[u8; 4]) -> bool,
) -> (&'static [[u8; 4]], SyntheticCaps) {
    const SMALL: &[[u8; 4]] = &[*b"smcp"];
    const ALL_SMALL: &[[u8; 4]] = &[*b"smcp", *b"c2sc"];
    const PETITE: &[[u8; 4]] = &[*b"pcap"];
    const ALL_PETITE: &[[u8; 4]] = &[*b"pcap", *b"c2pc"];
    const UNICASE: &[[u8; 4]] = &[*b"unic"];
    const TITLING: &[[u8; 4]] = &[*b"titl"];
    let small = |all: bool| {
        if all && has(b"smcp") && has(b"c2sc") {
            (ALL_SMALL, SyntheticCaps::None)
        } else if !all && has(b"smcp") {
            (SMALL, SyntheticCaps::None)
        } else if all {
            (&[][..], SyntheticCaps::All)
        } else {
            (&[][..], SyntheticCaps::Lower)
        }
    };
    match caps {
        FontVariantCaps::Normal => (&[], SyntheticCaps::None),
        FontVariantCaps::PetiteCaps if has(b"pcap") => (PETITE, SyntheticCaps::None),
        FontVariantCaps::SmallCaps | FontVariantCaps::PetiteCaps => small(false),
        FontVariantCaps::AllPetiteCaps if has(b"pcap") && has(b"c2pc") => {
            (ALL_PETITE, SyntheticCaps::None)
        }
        FontVariantCaps::AllSmallCaps | FontVariantCaps::AllPetiteCaps => small(true),
        FontVariantCaps::Unicase if has(b"unic") => (UNICASE, SyntheticCaps::None),
        FontVariantCaps::Unicase => (&[], SyntheticCaps::Upper),
        FontVariantCaps::TitlingCaps => (TITLING, SyntheticCaps::None),
    }
}

/// Adds the features one `@font-feature-values` definition enables.
///
/// Spec: CSS Fonts 4 §6.8. `styleset` turns on every listed set (1 to 20),
/// `character-variant` takes an index (1 to 99) with an optional value, and the
/// single-valued types feed their value to the feature.
fn alternate_features(kind: AlternateKind, values: &[u32], features: &mut FeatureSettings) {
    let numbered = |prefix: [u8; 2], index: u32| {
        let tens = u8::try_from(index / 10).ok()?;
        let ones = u8::try_from(index % 10).ok()?;
        Some([prefix[0], prefix[1], b'0' + tens, b'0' + ones])
    };
    let mut single = |tags: &[[u8; 4]]| {
        if let [value] = values {
            for tag in tags {
                features.insert(*tag, *value);
            }
        }
    };
    match kind {
        AlternateKind::Stylistic => single(&[*b"salt"]),
        AlternateKind::Swash => single(&[*b"swsh", *b"cswh"]),
        AlternateKind::Ornaments => single(&[*b"ornm"]),
        AlternateKind::Annotation => single(&[*b"nalt"]),
        AlternateKind::Styleset => {
            for index in values.iter().filter(|index| (1..=20).contains(*index)) {
                if let Some(tag) = numbered(*b"ss", *index) {
                    features.insert(tag, 1);
                }
            }
        }
        AlternateKind::CharacterVariant => {
            if let [index @ 1..=99, rest @ ..] = values
                && rest.len() <= 1
                && let Some(tag) = numbered(*b"cv", *index)
            {
                features.insert(tag, rest.first().copied().unwrap_or(1));
            }
        }
    }
}

impl Face {
    /// Whether the face's `GSUB` offers `tag` for `script`'s default language.
    pub(crate) fn has_substitution(&self, tag: [u8; 4], script: Option<Script>) -> bool {
        let Ok(gsub) = self.font_ref().tables().gsub() else {
            return false;
        };
        let (Ok(scripts), Ok(features)) = (gsub.script_list(), gsub.feature_list()) else {
            return false;
        };
        let mut wanted: Vec<Tag> = script
            .map(|script| script.tags().as_slice().to_vec())
            .unwrap_or_default();
        wanted.extend([Tag::new(b"DFLT"), Tag::new(b"latn")]);
        let record = wanted.iter().find_map(|wanted| {
            scripts
                .script_records()
                .iter()
                .find(|record| record.script_tag() == *wanted)
        });
        let Some(Ok(table)) = record.map(|record| record.script(scripts.offset_data())) else {
            return false;
        };
        let Some(Ok(language)) = table.default_lang_sys() else {
            return false;
        };
        language.feature_indices().iter().any(|index| {
            features
                .feature_records()
                .get(usize::from(index.get()))
                .is_some_and(|record| record.feature_tag() == Tag::new(&tag))
        })
    }

    /// Glyph scale and upward baseline shift for a synthesized script position.
    fn synthetic_script(&self, position: FontVariantPosition) -> (f64, f64) {
        let style = self.font_ref().style_metrics();
        let upem = f64::from(self.units_per_em().max(1));
        let (metrics, sign, fallback) = match position {
            FontVariantPosition::Sub => (style.subscript.as_ref(), -1.0, 0.2),
            _ => (style.superscript.as_ref(), 1.0, 0.34),
        };
        metrics
            .map(|metrics| {
                (
                    metrics.y_size.to_f64() / upem,
                    sign * metrics.y_offset.to_f64() / upem,
                )
            })
            .filter(|(scale, _)| (0.2..=1.0).contains(scale))
            .unwrap_or((SYNTHETIC_SCRIPT_SCALE, sign * fallback))
    }

    /// The face's aspect value: `metric` over font size, before any
    /// `size-adjust`. `None` when the font cannot measure it.
    ///
    /// Spec: CSS Fonts 4 §8.4; CSS Values 4 §6.1.1 for how each metric is
    /// measured and its fallbacks.
    #[must_use]
    pub fn aspect_value(&self, metric: AdjustMetric, variations: &[Variation]) -> Option<f64> {
        let font = self.instantiate(variations);
        let upem = f64::from(self.units_per_em().max(1));
        let glyph = |ch: char| font.charmap().map_unicode(u32::from(ch));
        let units = match metric {
            AdjustMetric::ExHeight => font
                .metrics()
                .x_height
                .map(F48Dot16::to_f64)
                .filter(|height| *height > 0.0)
                .or_else(|| self.ink_height('x', variations)),
            AdjustMetric::CapHeight => font
                .metrics()
                .cap_height
                .map(F48Dot16::to_f64)
                .filter(|height| *height > 0.0)
                .or_else(|| self.ink_height('H', variations)),
            // CSS Values 4 §6.1.1: a face without the reference glyph measures
            // `0` as half an em and the ideograph as one em.
            AdjustMetric::ChWidth => Some(glyph('0').map_or(upem * 0.5, |id| {
                f64::from(font.glyph_metrics().h_advance(id))
            })),
            AdjustMetric::IcWidth => Some(
                glyph('\u{6C34}').map_or(upem, |id| f64::from(font.glyph_metrics().h_advance(id))),
            ),
            AdjustMetric::IcHeight => {
                if font.metrics().vhea_line.is_some() {
                    Some(glyph('\u{6C34}').map_or(upem, |id| {
                        f64::from(font.glyph_metrics().v_advance(id)).abs()
                    }))
                } else {
                    // Without vertical metrics upright text advances one em
                    // (CSS Writing Modes 4 §5.1.1).
                    Some(upem)
                }
            }
        }?;
        (units.is_finite() && units > 0.0).then_some(units / upem)
    }

    /// Height of `ch`'s ink above the baseline, in font units.
    fn ink_height(&self, ch: char, variations: &[Variation]) -> Option<f64> {
        let glyph = self.font_ref().charmap().map_unicode(u32::from(ch))?;
        let mut outline = crate::face::GlyphOutline::default();
        let upem = f64::from(self.units_per_em().max(1));
        if !self.write_glyph_outline(glyph.to_u32(), upem, variations, &mut outline) {
            return None;
        }
        outline.top().map(|top| -top)
    }
}

impl FontSet {
    /// The number `font-size-adjust` scales every face to, or `None` when the
    /// property is `none` or `from-font` finds no usable metric.
    ///
    /// Spec: CSS Fonts 4 §8.4. `from-font` reads the first available font, whose
    /// `size-adjust` descriptor is part of its aspect value (CSS Fonts 5 §2.2).
    pub(crate) fn adjusted_aspect(
        &self,
        primary: usize,
        query: &FontQuery,
    ) -> Option<(AdjustMetric, f64)> {
        match query.tuning.size_adjust {
            FontSizeAdjust::None => None,
            FontSizeAdjust::Number(metric, value) => Some((metric, value)),
            FontSizeAdjust::FromFont(metric) => {
                let face = self.get(primary)?;
                let aspect = face.aspect_value(metric, &face.resolve_variations(query))?;
                Some((metric, aspect * face.size_adjust()))
            }
        }
    }

    /// Ratio of the used size of `face_index` to the computed `font-size`.
    ///
    /// Spec: CSS Fonts 4 §8.4 and CSS Fonts 5 §2.2. `font-size-adjust` already
    /// normalizes the metric, so it replaces a `size-adjust` descriptor.
    #[must_use]
    pub fn size_scale(&self, face_index: usize, query: &FontQuery) -> f64 {
        let Some(face) = self.get(face_index) else {
            return 1.0;
        };
        if query.tuning.size_adjust == FontSizeAdjust::None {
            return face.size_adjust();
        }
        let primary = self.first_available(query).unwrap_or(face_index);
        self.adjusted_aspect(primary, query)
            .and_then(|(metric, wanted)| {
                let own = face.aspect_value(metric, &face.resolve_variations(query))?;
                Some(wanted.max(0.0) / own)
            })
            .unwrap_or_else(|| face.size_adjust())
    }
}
