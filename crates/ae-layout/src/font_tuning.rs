//! Computed `font-*` values that shaping resolves against the matched face:
//! OpenType features, `font-variant-*`, `font-size-adjust`, and language.
//!
//! Spec: CSS Fonts 4 §6 (font feature properties), §7.2 (precedence), and §8.4
//! (`font-size-adjust`).

use std::collections::BTreeMap;

use ae_css::{ComponentValue, Token};
use ae_style::computed::{CONTENT_LANGUAGE_PROPERTY, ComputedStyle, PropertyValue};
use ae_text::{
    AdjustMetric, AlternateKind, FontSizeAdjust, FontTuning, FontVariantCaps, FontVariantEmoji,
    FontVariantPosition,
};

use crate::error::LayoutError;
use crate::used::one_keyword;

/// One `font-variant-*` keyword and the features it sets.
type KeywordFeatures = (&'static str, &'static [([u8; 4], u32)]);

/// `font-variant-ligatures` (CSS Fonts 4 §6.4).
const LIGATURES: &[KeywordFeatures] = &[
    (
        "none",
        &[
            (*b"liga", 0),
            (*b"clig", 0),
            (*b"dlig", 0),
            (*b"hlig", 0),
            (*b"calt", 0),
        ],
    ),
    ("common-ligatures", &[(*b"liga", 1), (*b"clig", 1)]),
    ("no-common-ligatures", &[(*b"liga", 0), (*b"clig", 0)]),
    ("discretionary-ligatures", &[(*b"dlig", 1)]),
    ("no-discretionary-ligatures", &[(*b"dlig", 0)]),
    ("historical-ligatures", &[(*b"hlig", 1)]),
    ("no-historical-ligatures", &[(*b"hlig", 0)]),
    ("contextual", &[(*b"calt", 1)]),
    ("no-contextual", &[(*b"calt", 0)]),
];

/// `font-variant-numeric` (CSS Fonts 4 §6.7).
const NUMERIC: &[KeywordFeatures] = &[
    ("lining-nums", &[(*b"lnum", 1)]),
    ("oldstyle-nums", &[(*b"onum", 1)]),
    ("proportional-nums", &[(*b"pnum", 1)]),
    ("tabular-nums", &[(*b"tnum", 1)]),
    ("diagonal-fractions", &[(*b"frac", 1)]),
    ("stacked-fractions", &[(*b"afrc", 1)]),
    ("ordinal", &[(*b"ordn", 1)]),
    ("slashed-zero", &[(*b"zero", 1)]),
];

/// `font-variant-east-asian` (CSS Fonts 4 §6.10).
const EAST_ASIAN: &[KeywordFeatures] = &[
    ("jis78", &[(*b"jp78", 1)]),
    ("jis83", &[(*b"jp83", 1)]),
    ("jis90", &[(*b"jp90", 1)]),
    ("jis04", &[(*b"jp04", 1)]),
    ("simplified", &[(*b"smpl", 1)]),
    ("traditional", &[(*b"trad", 1)]),
    ("full-width", &[(*b"fwid", 1)]),
    ("proportional-width", &[(*b"pwid", 1)]),
    ("ruby", &[(*b"ruby", 1)]),
];

/// The one face-independent `font-variant-alternates` value (CSS Fonts 4 §6.8).
const ALTERNATES: &[KeywordFeatures] = &[("historical-forms", &[(*b"hist", 1)])];

/// OpenType features the element's own properties set, independent of the face.
///
/// Spec: CSS Fonts 4 §7.2 — `font-feature-settings` overrides the
/// `font-variant-*` and `font-kerning` properties.
pub(crate) fn features(style: &ComputedStyle) -> Result<BTreeMap<[u8; 4], u32>, LayoutError> {
    let mut features = BTreeMap::new();
    // Spec: CSS Fonts 3 §6.11 and CSS Writing Modes 4 §5.1 — upright text in a
    // vertical writing mode enables the `vert` feature by default.
    if style
        .custom_properties
        .contains_key(crate::used::VERTICAL_UPRIGHT)
    {
        features.insert(*b"vert", 1);
    }
    for (property, table) in [
        ("font-variant-ligatures", LIGATURES),
        ("font-variant-numeric", NUMERIC),
        ("font-variant-east-asian", EAST_ASIAN),
        ("font-variant-alternates", ALTERNATES),
    ] {
        for keyword in idents(style, property) {
            if let Some((_, settings)) = table
                .iter()
                .find(|(name, _)| keyword.eq_ignore_ascii_case(name))
            {
                features.extend(settings.iter().copied());
            }
        }
    }
    let kerning = one_keyword(style, "font-kerning", "auto", &["auto", "normal", "none"])?;
    if kerning != "auto" {
        features.insert(*b"kern", u32::from(kerning == "normal"));
    }
    match style.get("font-feature-settings") {
        None => {}
        Some(PropertyValue::Keyword(keyword)) if keyword == "normal" => {}
        Some(PropertyValue::Tokens(tokens)) => {
            features.extend(
                ae_style::properties::font_feature_settings(tokens).ok_or_else(|| {
                    LayoutError::unsupported("font-feature-settings", "invalid list")
                })?,
            );
        }
        Some(value) => {
            return Err(LayoutError::unsupported(
                "font-feature-settings",
                &value.serialize(),
            ));
        }
    }
    Ok(features)
}

/// The parts of the font request the matched face resolves.
pub(crate) fn resolve(style: &ComputedStyle) -> FontTuning {
    FontTuning {
        size_adjust: size_adjust(style),
        caps: caps(style),
        no_synthetic_small_caps: is_none(style, "font-synthesis-small-caps"),
        position: match idents(style, "font-variant-position").next() {
            Some(value) if value.eq_ignore_ascii_case("sub") => FontVariantPosition::Sub,
            Some(value) if value.eq_ignore_ascii_case("super") => FontVariantPosition::Super,
            _ => FontVariantPosition::Normal,
        },
        no_synthetic_position: is_none(style, "font-synthesis-position"),
        emoji: match idents(style, "font-variant-emoji").next() {
            Some(value) if value.eq_ignore_ascii_case("text") => FontVariantEmoji::Text,
            Some(value) if value.eq_ignore_ascii_case("emoji") => FontVariantEmoji::Emoji,
            Some(value) if value.eq_ignore_ascii_case("unicode") => FontVariantEmoji::Unicode,
            _ => FontVariantEmoji::Normal,
        },
        alternates: alternates(style),
        language_override: language_override(style),
    }
}

/// The element's content language (WHATWG HTML §3.2.6.2), or `None` when it is
/// unknown.
pub(crate) fn content_language(style: &ComputedStyle) -> Option<String> {
    match style
        .custom_properties
        .get(CONTENT_LANGUAGE_PROPERTY)?
        .first()?
    {
        ComponentValue::PreservedToken(Token::String(lang)) if !lang.is_empty() => {
            Some(lang.clone())
        }
        _ => None,
    }
}

/// Identifiers of a computed value, in order.
fn idents<'a>(style: &'a ComputedStyle, property: &str) -> impl Iterator<Item = &'a str> {
    let (keyword, tokens): (Option<&str>, &[ComponentValue]) = match style.get(property) {
        Some(PropertyValue::Keyword(keyword)) => (Some(keyword), &[]),
        Some(PropertyValue::Tokens(tokens)) => (None, tokens),
        _ => (None, &[]),
    };
    keyword
        .into_iter()
        .chain(tokens.iter().filter_map(|token| match token {
            ComponentValue::PreservedToken(Token::Ident(ident)) => Some(ident.as_str()),
            _ => None,
        }))
}

fn is_none(style: &ComputedStyle, property: &str) -> bool {
    idents(style, property)
        .next()
        .is_some_and(|value| value.eq_ignore_ascii_case("none"))
}

/// Computed `font-size-adjust` (CSS Fonts 4 §8.4).
fn size_adjust(style: &ComputedStyle) -> FontSizeAdjust {
    let (mut metric, mut from_font) = (AdjustMetric::default(), false);
    for ident in idents(style, "font-size-adjust") {
        match ident.to_ascii_lowercase().as_str() {
            "ex-height" => metric = AdjustMetric::ExHeight,
            "cap-height" => metric = AdjustMetric::CapHeight,
            "ch-width" => metric = AdjustMetric::ChWidth,
            "ic-width" => metric = AdjustMetric::IcWidth,
            "ic-height" => metric = AdjustMetric::IcHeight,
            "from-font" => from_font = true,
            _ => {}
        }
    }
    if from_font {
        return FontSizeAdjust::FromFont(metric);
    }
    let number = match style.get("font-size-adjust") {
        Some(PropertyValue::Number(value)) => Some(*value),
        Some(PropertyValue::Tokens(tokens)) => tokens.iter().find_map(|token| match token {
            ComponentValue::PreservedToken(Token::Number { value, .. }) => Some(*value),
            _ => None,
        }),
        _ => None,
    };
    number
        .filter(|value| value.is_finite())
        .map_or(FontSizeAdjust::None, |value| {
            FontSizeAdjust::Number(metric, value.max(0.0))
        })
}

/// Computed `font-variant-caps` (CSS Fonts 4 §6.6).
fn caps(style: &ComputedStyle) -> FontVariantCaps {
    let Some(value) = idents(style, "font-variant-caps").next() else {
        return FontVariantCaps::Normal;
    };
    match value.to_ascii_lowercase().as_str() {
        "small-caps" => FontVariantCaps::SmallCaps,
        "all-small-caps" => FontVariantCaps::AllSmallCaps,
        "petite-caps" => FontVariantCaps::PetiteCaps,
        "all-petite-caps" => FontVariantCaps::AllPetiteCaps,
        "unicase" => FontVariantCaps::Unicase,
        "titling-caps" => FontVariantCaps::TitlingCaps,
        _ => FontVariantCaps::Normal,
    }
}

/// Every name in the functional `font-variant-alternates` values
/// (CSS Fonts 4 §6.8).
fn alternates(style: &ComputedStyle) -> Vec<(AlternateKind, String)> {
    let Some(PropertyValue::Tokens(tokens)) = style.get("font-variant-alternates") else {
        return Vec::new();
    };
    tokens
        .iter()
        .filter_map(|token| match token {
            ComponentValue::Function { name, value } => {
                AlternateKind::parse(name).map(|kind| (kind, value))
            }
            _ => None,
        })
        .flat_map(|(kind, value)| {
            value.iter().filter_map(move |token| match token {
                ComponentValue::PreservedToken(Token::Ident(name)) => Some((kind, name.clone())),
                _ => None,
            })
        })
        .collect()
}

/// Computed `font-language-override` as an OpenType language system tag, padded
/// with spaces (CSS Fonts 4 §6.14).
fn language_override(style: &ComputedStyle) -> Option<[u8; 4]> {
    let Some(PropertyValue::Tokens(tokens)) = style.get("font-language-override") else {
        return None;
    };
    tokens.iter().find_map(|token| match token {
        ComponentValue::PreservedToken(Token::String(tag)) => ae_text::language_system_tag(tag),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::{content_language, features, resolve};
    use ae_css::parser::parse_component_values_str;
    use ae_style::computed::{CONTENT_LANGUAGE_PROPERTY, ComputedStyle, compute_value};
    use ae_text::{AdjustMetric, AlternateKind, FontSizeAdjust, FontVariantCaps};

    fn styled(declarations: &[(&'static str, &str)]) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        for (name, value) in declarations {
            style.properties.insert(
                name,
                compute_value(name, &parse_component_values_str(value)),
            );
        }
        style
    }

    #[test]
    fn feature_settings_override_every_variant_property() -> Result<(), crate::LayoutError> {
        let style = styled(&[
            ("font-variant-ligatures", "no-common-ligatures contextual"),
            ("font-variant-east-asian", "jis78 ruby"),
            ("font-variant-alternates", "historical-forms"),
            ("font-kerning", "none"),
            ("font-feature-settings", "'liga' on, 'jp78' off"),
        ]);
        let found = features(&style)?;
        assert_eq!(found[b"liga"], 1);
        assert_eq!(found[b"clig"], 0);
        assert_eq!(found[b"calt"], 1);
        assert_eq!(found[b"jp78"], 0);
        assert_eq!(found[b"ruby"], 1);
        assert_eq!(found[b"hist"], 1);
        assert_eq!(found[b"kern"], 0);
        Ok(())
    }

    #[test]
    fn upright_vertical_text_enables_vert_unless_the_author_overrides_it()
    -> Result<(), crate::LayoutError> {
        let mut style = styled(&[("font-feature-settings", "normal")]);
        style.custom_properties.insert(
            crate::used::VERTICAL_UPRIGHT.to_owned(),
            parse_component_values_str("1"),
        );
        let found = features(&style)?;
        assert_eq!(found.get(b"vert"), Some(&1));
        let overridden = styled(&[("font-feature-settings", "'vert' 2")]);
        let mut overridden = overridden;
        overridden.custom_properties.insert(
            crate::used::VERTICAL_UPRIGHT.to_owned(),
            parse_component_values_str("1"),
        );
        let found = features(&overridden)?;
        assert_eq!(found.get(b"vert"), Some(&2));
        assert_eq!(
            features(&styled(&[("font-feature-settings", "normal")]))?.get(b"vert"),
            None
        );
        Ok(())
    }

    #[test]
    fn face_dependent_values_reach_the_font_request() {
        let tuning = resolve(&styled(&[
            ("font-variant-caps", "all-small-caps"),
            ("font-variant-alternates", "styleset(one, two) swash(fancy)"),
            ("font-size-adjust", "cap-height 0.7"),
            ("font-language-override", "\"TRK\""),
            ("font-synthesis-small-caps", "none"),
        ]));
        assert_eq!(tuning.caps, FontVariantCaps::AllSmallCaps);
        assert_eq!(
            tuning.alternates,
            [
                (AlternateKind::Styleset, "one".to_owned()),
                (AlternateKind::Styleset, "two".to_owned()),
                (AlternateKind::Swash, "fancy".to_owned()),
            ]
        );
        assert_eq!(
            tuning.size_adjust,
            FontSizeAdjust::Number(AdjustMetric::CapHeight, 0.7)
        );
        assert_eq!(tuning.language_override, Some(*b"TRK "));
        assert!(tuning.no_synthetic_small_caps);
        assert_eq!(
            resolve(&styled(&[("font-size-adjust", "0.5")])).size_adjust,
            FontSizeAdjust::Number(AdjustMetric::ExHeight, 0.5)
        );
    }

    #[test]
    fn an_empty_language_is_unknown() {
        let mut style = ComputedStyle::default();
        assert_eq!(content_language(&style), None);
        for (value, expected) in [("\"tr\"", Some("tr")), ("\"\"", None)] {
            style.custom_properties.insert(
                CONTENT_LANGUAGE_PROPERTY.to_owned(),
                parse_component_values_str(value),
            );
            assert_eq!(content_language(&style).as_deref(), expected);
        }
    }
}
