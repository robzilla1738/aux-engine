//! Unicode case transformations used by CSS text rendering.
//!
//! Spec: CSS Text 3 §2.1 (`text-transform`). Case mappings are Unicode full
//! mappings; `capitalize` uses UAX #29 word boundaries and leaves the rest of
//! each word unchanged.

use icu_casemap::options::{TitlecaseOptions, TrailingCase};
use icu_casemap::{CaseMapper, TitlecaseMapper};
use icu_locale_core::LanguageIdentifier;
use icu_segmenter::WordSegmenter;
use icu_segmenter::options::WordBreakInvariantOptions;

/// The case-changing forms of CSS `text-transform`.
///
/// Spec: CSS Text 3 §2.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseTransform {
    /// Titlecases the first typographic letter unit of every word.
    Capitalize,
    /// Uppercases all text.
    Uppercase,
    /// Lowercases all text.
    Lowercase,
}

/// Applies a Unicode case transformation to laid-out text.
///
/// The root locale is used until document language propagation reaches this
/// layer. Conditional mappings that do not depend on a language (notably the
/// Greek final sigma) are still honored by ICU's full case mappings.
///
/// Spec: CSS Text 3 §2.1 and Unicode Default Case Conversion.
#[must_use]
pub fn transform_case(text: &str, transform: CaseTransform) -> String {
    let language = LanguageIdentifier::UNKNOWN;
    match transform {
        CaseTransform::Uppercase => CaseMapper::new()
            .uppercase_to_string(text, &language)
            .into_owned(),
        CaseTransform::Lowercase => CaseMapper::new()
            .lowercase_to_string(text, &language)
            .into_owned(),
        CaseTransform::Capitalize => capitalize(text, &language),
    }
}

fn capitalize(text: &str, language: &LanguageIdentifier) -> String {
    let segmenter = WordSegmenter::new_auto(WordBreakInvariantOptions::default());
    let titlecase = TitlecaseMapper::new();
    let mut options = TitlecaseOptions::default();
    options.trailing_case = Some(TrailingCase::Unchanged);

    let mut transformed = String::with_capacity(text.len());
    let mut start = 0;
    for (end, word_type) in segmenter.segment_str(text).iter_with_word_type() {
        let segment = &text[start..end];
        if word_type.is_word_like() {
            transformed
                .push_str(&titlecase.titlecase_segment_to_string(segment, language, options));
        } else {
            transformed.push_str(segment);
        }
        start = end;
    }
    transformed
}

#[cfg(test)]
mod tests {
    use super::{CaseTransform, transform_case};

    #[test]
    fn uppercase_uses_full_unicode_mappings() {
        assert_eq!(
            transform_case("straße", CaseTransform::Uppercase),
            "STRASSE"
        );
    }

    #[test]
    fn lowercase_preserves_contextual_final_sigma() {
        assert_eq!(transform_case("ΟΣ Σ", CaseTransform::Lowercase), "ος σ");
    }

    #[test]
    fn capitalize_starts_each_word_and_preserves_trailing_case() {
        assert_eq!(
            transform_case("hELLO wOrLd", CaseTransform::Capitalize),
            "HELLO WOrLd"
        );
    }

    #[test]
    fn capitalize_adjusts_to_the_first_letter_unit() {
        assert_eq!(
            transform_case("«hello» 'twas", CaseTransform::Capitalize),
            "«Hello» 'Twas"
        );
    }

    #[test]
    fn capitalize_treats_hyphenated_parts_as_words() {
        assert_eq!(
            transform_case("well-known", CaseTransform::Capitalize),
            "Well-Known"
        );
    }
}
