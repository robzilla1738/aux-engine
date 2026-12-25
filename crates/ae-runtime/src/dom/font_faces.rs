//! `@font-face` and `@font-feature-values` rules as `ae-text` font data.
//!
//! Paint and hit testing assemble their font sets separately, because they load
//! resources differently; both turn a rule's descriptors into a face here, so
//! they match and measure text alike.

use std::sync::Arc;

use ae_css::font_face::{FontFaceDescriptors, FontFaceStretch, FontFaceStyle, FontFaceWeight};
use ae_css::stylesheet::Stylesheet;
use ae_css::{FontFaceDisplay, MediaEnvironment, UnicodeRange};
use ae_text::{
    AlternateKind, Face, FaceStyleDescriptor, FontDisplay, FontFeatureValues, MetricOverrides,
};

/// The `font-display` strategy a rule asks for (CSS Fonts 4 §4.9).
#[must_use]
pub const fn font_display(descriptors: &FontFaceDescriptors) -> FontDisplay {
    match descriptors.display {
        FontFaceDisplay::Auto => FontDisplay::Auto,
        FontFaceDisplay::Block => FontDisplay::Block,
        FontFaceDisplay::Swap => FontDisplay::Swap,
        FontFaceDisplay::Fallback => FontDisplay::Fallback,
        FontFaceDisplay::Optional => FontDisplay::Optional,
    }
}

/// Applies an `@font-face` rule's descriptors to the face its `src` loaded.
///
/// Spec: CSS Fonts 4 §4.3–§4.9; CSS Fonts 5 §2.
#[must_use]
pub fn apply_descriptors(face: Face, descriptors: &FontFaceDescriptors) -> Face {
    let mut face = face
        .with_author_origin()
        .with_font_display(font_display(descriptors))
        .with_style_descriptor(match descriptors.style {
            FontFaceStyle::Auto => FaceStyleDescriptor::Auto,
            FontFaceStyle::Normal => FaceStyleDescriptor::Normal,
            FontFaceStyle::Italic | FontFaceStyle::Left | FontFaceStyle::Right => {
                FaceStyleDescriptor::Italic
            }
            FontFaceStyle::Oblique(range) => {
                FaceStyleDescriptor::Oblique(range.start_degrees, range.end_degrees)
            }
        })
        .with_variation_descriptor(descriptors.variation_settings.clone())
        .with_feature_descriptor(descriptors.feature_settings.clone())
        .with_metric_overrides(MetricOverrides {
            size_adjust: descriptors.size_adjust,
            ascent: descriptors.ascent_override,
            descent: descriptors.descent_override,
            line_gap: descriptors.line_gap_override,
        });
    if let FontFaceWeight::Range(range) = descriptors.weight {
        face = face.with_weight_range(css_weight(range.start), css_weight(range.end));
    }
    if let FontFaceStretch::Range(range) = descriptors.stretch {
        face = face.with_stretch_range(range.start, range.end);
    }
    if let Some(tag) = descriptors
        .language_override
        .as_deref()
        .and_then(ae_text::language_system_tag)
    {
        face = face.with_language_override(tag);
    }
    if !covers_whole_codespace(&descriptors.unicode_ranges) {
        face = face.with_unicode_ranges(
            descriptors
                .unicode_ranges
                .iter()
                .map(|range| (range.start, range.end))
                .collect(),
        );
    }
    face
}

/// The document's `@font-feature-values` definitions in cascade order, so a
/// later or higher-layer rule replaces a same-named value.
///
/// Spec: CSS Fonts 4 §6.9.
#[must_use]
pub fn feature_values(sheets: &[Arc<Stylesheet>], media: &MediaEnvironment) -> FontFeatureValues {
    let mut values = FontFeatureValues::default();
    for rule in ae_style::resolver::feature_value_rules(sheets, media) {
        for block in &rule.blocks {
            let Some(kind) = AlternateKind::parse(&block.kind) else {
                continue;
            };
            for family in &rule.families {
                for (name, indexes) in &block.definitions {
                    values.define(family, kind, name, indexes.clone());
                }
            }
        }
    }
    values
}

/// `unicode-range` initial value, or one interval covering every code point.
#[must_use]
pub fn covers_whole_codespace(ranges: &[UnicodeRange]) -> bool {
    ranges.is_empty() || ranges == [UnicodeRange::FULL]
}

/// A descriptor weight, already validated to 1 through 1000, as the nearest
/// whole number.
fn css_weight(value: f64) -> u16 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 1..=1000
    let whole = value.round().clamp(1.0, 1000.0) as u16;
    whole
}
