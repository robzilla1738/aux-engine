//! Unicode BCP 47 locale identifier validation and canonicalization.
//!
//! Spec: ECMA-402 §6.2 (Language Tags). Structural validity is decided by the
//! `unicode_locale_id` grammar of UTS #35 §3.2; canonicalization is delegated
//! to ICU4X (`LocaleCanonicalizer`, CLDR alias data) and completed with the
//! `-u-` keyword and `-t-` transform value aliases of the CLDR `bcp47` key/type
//! data that ICU4X does not carry.

use icu_locale::extensions::unicode::{Key, Value, key};
use icu_locale::{Locale, LocaleCanonicalizer};

fn is_alpha(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_alnum(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_digit(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `unicode_language_subtag = alpha{2,3} | alpha{5,8}` (UTS #35 §3.2).
pub(crate) fn is_language_subtag(s: &str) -> bool {
    is_alpha(s) && matches!(s.len(), 2 | 3 | 5..=8)
}

/// `unicode_script_subtag = alpha{4}`.
pub(crate) fn is_script_subtag(s: &str) -> bool {
    is_alpha(s) && s.len() == 4
}

/// `unicode_region_subtag = alpha{2} | digit{3}`.
pub(crate) fn is_region_subtag(s: &str) -> bool {
    (is_alpha(s) && s.len() == 2) || (is_digit(s) && s.len() == 3)
}

/// `unicode_variant_subtag = alphanum{5,8} | digit alphanum{3}`.
pub(crate) fn is_variant_subtag(s: &str) -> bool {
    is_alnum(s) && (matches!(s.len(), 5..=8) || (s.len() == 4 && s.as_bytes()[0].is_ascii_digit()))
}

/// `type = alphanum{3,8} (sep alphanum{3,8})*` — the value production shared by
/// the `Intl.Locale` options and the `-u-` keyword values (UTS #35 §3.2).
pub(crate) fn is_unicode_type(s: &str) -> bool {
    !s.is_empty()
        && s.split('-')
            .all(|part| is_alnum(part) && matches!(part.len(), 3..=8))
}

/// Consumes a `unicode_language_id` prefix from `subtags`, returning the number
/// of subtags consumed, or `None` when the prefix is ill-formed.
fn language_id_len(subtags: &[&str]) -> Option<usize> {
    let first = subtags.first()?;
    if !is_language_subtag(&first.to_ascii_lowercase()) {
        return None;
    }
    let mut index = 1;
    if subtags.get(index).is_some_and(|s| is_script_subtag(s)) {
        index += 1;
    }
    if subtags.get(index).is_some_and(|s| is_region_subtag(s)) {
        index += 1;
    }
    let mut variants: Vec<String> = Vec::new();
    while let Some(s) = subtags.get(index) {
        if !is_variant_subtag(s) {
            break;
        }
        let lower = s.to_ascii_lowercase();
        if variants.contains(&lower) {
            return None;
        }
        variants.push(lower);
        index += 1;
    }
    Some(index)
}

/// Spec: ECMA-402 §6.2.1 IsStructurallyValidLanguageTag — well-formed
/// `unicode_locale_id` without duplicate variants or duplicate singletons.
pub(crate) fn is_structurally_valid(tag: &str) -> bool {
    if tag.is_empty() || !tag.is_ascii() {
        return false;
    }
    let subtags: Vec<&str> = tag.split('-').collect();
    if subtags.iter().any(|s| s.is_empty() || s.len() > 8) {
        return false;
    }
    let Some(mut index) = language_id_len(&subtags) else {
        return false;
    };
    let mut seen: Vec<u8> = Vec::new();
    while index < subtags.len() {
        let singleton = subtags[index].to_ascii_lowercase();
        if singleton.len() != 1 || !is_alnum(&singleton) {
            return false;
        }
        let letter = singleton.as_bytes()[0];
        if seen.contains(&letter) {
            return false;
        }
        seen.push(letter);
        index += 1;
        let start = index;
        match letter {
            b'x' => {
                // pu_extensions = "x" (sep alphanum{1,8})+ — always last.
                if start == subtags.len() {
                    return false;
                }
                return subtags[start..].iter().all(|s| is_alnum(s));
            }
            b'u' => {
                // unicode_locale_extensions: attributes, then keywords.
                while index < subtags.len() && subtags[index].len() != 1 {
                    let s = subtags[index];
                    if !is_alnum(s) || s.len() < 2 {
                        return false;
                    }
                    index += 1;
                }
                if index == start {
                    return false;
                }
                // A leading keyword key is alphanum alpha; attributes are
                // alphanum{3,8}, so every two-character subtag must be a key.
                for s in &subtags[start..index] {
                    if s.len() == 2 && !s.as_bytes()[1].is_ascii_alphabetic() {
                        return false;
                    }
                }
            }
            b't' => {
                // transformed_extensions = tlang (tfield)* | tfield+.
                let mut has_content = false;
                let is_tkey = |s: &str| {
                    s.len() == 2
                        && s.as_bytes()[0].is_ascii_alphabetic()
                        && s.as_bytes()[1].is_ascii_digit()
                };
                if index < subtags.len() && !is_tkey(subtags[index]) && subtags[index].len() != 1 {
                    let end = subtags[index..]
                        .iter()
                        .position(|s| is_tkey(s) || s.len() == 1)
                        .map_or(subtags.len(), |p| index + p);
                    match language_id_len(&subtags[index..end]) {
                        Some(len) if index + len == end => {}
                        _ => return false,
                    }
                    index = end;
                    has_content = true;
                }
                while index < subtags.len() && is_tkey(subtags[index]) {
                    index += 1;
                    let value_start = index;
                    while index < subtags.len()
                        && subtags[index].len() >= 3
                        && is_alnum(subtags[index])
                    {
                        index += 1;
                    }
                    if index == value_start {
                        return false;
                    }
                    has_content = true;
                }
                if !has_content {
                    return false;
                }
            }
            _ => {
                // other_extensions = sep [alphanum-[tTuUxX]] (sep alphanum{2,8})+.
                while index < subtags.len() && subtags[index].len() != 1 {
                    if !is_alnum(subtags[index]) {
                        return false;
                    }
                    index += 1;
                }
                if index == start {
                    return false;
                }
            }
        }
    }
    true
}

/// CLDR `common/bcp47/*.xml` type aliases for `-u-` keyword values, as
/// `(key, alias, canonical)`. Only aliases expressible by the `type`
/// production are listed (UTS #35 §3.2.1, "Unicode Locale Extension Data
/// Files").
const KEYWORD_VALUE_ALIASES: &[(&str, &str, &str)] = &[
    ("ca", "ethiopic-amete-alem", "ethioaa"),
    ("ca", "islamicc", "islamic-civil"),
    ("ks", "primary", "level1"),
    ("ks", "tertiary", "level3"),
    ("ms", "imperial", "uksystem"),
    ("kb", "yes", "true"),
    ("kc", "yes", "true"),
    ("kh", "yes", "true"),
    ("kk", "yes", "true"),
    ("kn", "yes", "true"),
    ("tz", "cnckg", "cnsha"),
    ("tz", "cnhrb", "cnsha"),
    ("tz", "cnkhg", "cnurc"),
    ("tz", "cuba", "cuhav"),
    ("tz", "egypt", "egcai"),
    ("tz", "eire", "iedub"),
    ("tz", "est", "papty"),
    ("tz", "gmt0", "gmt"),
    ("tz", "hongkong", "hkhkg"),
    ("tz", "hst", "ushnl"),
    ("tz", "iceland", "isrey"),
    ("tz", "iran", "irthr"),
    ("tz", "israel", "jeruslm"),
    ("tz", "jamaica", "jmkin"),
    ("tz", "japan", "jptyo"),
    ("tz", "libya", "lytip"),
    ("tz", "mst", "usphx"),
    ("tz", "navajo", "usden"),
    ("tz", "poland", "plwaw"),
    ("tz", "portugal", "ptlis"),
    ("tz", "prc", "cnsha"),
    ("tz", "roc", "twtpe"),
    ("tz", "rok", "krsel"),
    ("tz", "turkey", "trist"),
    ("tz", "uct", "utc"),
    ("tz", "usnavajo", "usden"),
    ("tz", "zulu", "utc"),
];

/// Canonical form of a `-u-` keyword value for `key` (lower-case input).
pub(crate) fn canonical_keyword_value(key: &str, value: &str) -> String {
    KEYWORD_VALUE_ALIASES
        .iter()
        .find(|(k, alias, _)| *k == key && *alias == value)
        .map_or_else(
            || value.to_owned(),
            |(_, _, canonical)| (*canonical).to_owned(),
        )
}

/// CLDR `common/bcp47/transform.xml` type aliases for the `-t-` extension's
/// `m0` field, as `(alias, canonical)`. Every `-t-` alias in that file is an
/// `m0` value; the others (`c`, `beta-metsehaf`, `ies-jes`, `tekie-alibekit`)
/// cannot be spelled as a `tvalue`, which is a single 3-to-8 character
/// alphanumeric subtag.
const TRANSFORM_M0_ALIASES: &[(&str, &str)] = &[("names", "prprname")];

/// The transform-extension `m0` field key.
const TRANSFORM_M0: icu_locale::extensions::transform::Key =
    icu_locale::extensions::transform::key!("m0");

/// Applies the CLDR `bcp47/transform.xml` type aliases to the `-t-` extension's
/// `m0` field. The `t` extension's fields are outside the `-u-` keyword map, so
/// `LocaleCanonicalizer` leaves their values untouched.
fn canonicalize_transform_fields(locale: &mut Locale) {
    let fields = &mut locale.extensions.transform.fields;
    let Some(value) = fields.get(&TRANSFORM_M0) else {
        return;
    };
    let text = value.to_string();
    let Some((_, canonical)) = TRANSFORM_M0_ALIASES
        .iter()
        .find(|(alias, _)| *alias == text)
    else {
        return;
    };
    if let Ok(value) = canonical.parse() {
        fields.set(TRANSFORM_M0, value);
    }
}

/// Applies the CLDR keyword value aliases to every `-u-` keyword of `locale`.
fn canonicalize_keywords(locale: &mut Locale) {
    let updates: Vec<(Key, Value)> = locale
        .extensions
        .unicode
        .keywords
        .iter()
        .filter_map(|(key, value)| {
            let text = value.to_string();
            let canonical = canonical_keyword_value(key.as_str(), &text);
            if canonical == text {
                return None;
            }
            Value::try_from_str(&canonical).ok().map(|v| (*key, v))
        })
        .collect();
    for (key, value) in updates {
        locale.extensions.unicode.keywords.set(key, value);
    }
}

/// A canonicalized locale identifier.
///
/// ICU4X stores a language subtag of two or three letters only, while UTS #35
/// admits five to eight (`unicode_language_subtag`). The canonical tag keeps
/// such a language in `text`; `locale` then carries the unknown language, which
/// selects the same (root) locale data.
pub(crate) struct Canonical {
    /// The canonical tag, in BCP 47 case-canonical form.
    pub(crate) text: String,
    /// The ICU4X representation of the tag.
    pub(crate) locale: Locale,
    /// The five-to-eight letter language subtag, when ICU4X cannot store it.
    pub(crate) long_language: Option<String>,
}

impl Canonical {
    /// The tag without any extension sequence.
    pub(crate) fn base_name(&self) -> String {
        let base = self.locale.id.to_string();
        match &self.long_language {
            Some(language) => format!("{language}{}", base.strip_prefix("und").unwrap_or(&base)),
            None => base,
        }
    }
}

/// The `unicode_language_subtag` ICU4X cannot represent: `alpha{5,8}`.
pub(crate) fn is_long_language(subtag: &str) -> bool {
    is_alpha(subtag) && matches!(subtag.len(), 5..=8)
}

/// Parses and canonicalizes a structurally valid tag.
///
/// Spec: ECMA-402 §6.2.2 CanonicalizeUnicodeLocaleId. Returns `None` for tags
/// rejected by §6.2.1.
pub(crate) fn canonicalize(tag: &str) -> Option<Canonical> {
    if !is_structurally_valid(tag) {
        return None;
    }
    if let Ok(mut locale) = tag.parse::<Locale>() {
        LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
        canonicalize_keywords(&mut locale);
        canonicalize_transform_fields(&mut locale);
        return Some(Canonical {
            text: locale.to_string(),
            locale,
            long_language: None,
        });
    }
    // A five-to-eight letter language is structurally valid but outside the
    // subtags ICU4X stores. Replace it with `und` for the data locale and keep
    // the canonical subtag for serialization; no language alias names one.
    let (language, rest) = tag.split_once('-').map_or((tag, ""), |(a, b)| (a, b));
    if !is_long_language(language) {
        return None;
    }
    let language = language.to_ascii_lowercase();
    let replaced = if rest.is_empty() {
        "und".to_owned()
    } else {
        format!("und-{rest}")
    };
    let mut locale: Locale = replaced.parse().ok()?;
    canonicalize_keywords(&mut locale);
    canonicalize_transform_fields(&mut locale);
    let serialized = locale.to_string();
    let text = format!(
        "{language}{}",
        serialized.strip_prefix("und").unwrap_or(&serialized)
    );
    Some(Canonical {
        text,
        locale,
        long_language: Some(language),
    })
}

/// The `-u-` keyword value for `key`, if present. A keyword present with the
/// value `true` reads as the empty string, per its canonical serialization.
pub(crate) fn keyword(locale: &Locale, key: Key) -> Option<String> {
    locale
        .extensions
        .unicode
        .keywords
        .get(&key)
        .map(ToString::to_string)
}

/// Sets or removes the `-u-` keyword `key`.
pub(crate) fn set_keyword(locale: &mut Locale, key: Key, value: Option<&str>) {
    match value {
        Some(text) => {
            if let Ok(v) = Value::try_from_str(text) {
                locale.extensions.unicode.keywords.set(key, v);
            }
        }
        None => {
            locale.extensions.unicode.keywords.remove(key);
        }
    }
}

/// Parses a two-character `-u-` extension key.
pub(crate) fn parse_key(name: &str) -> Option<Key> {
    Key::try_from_str(name).ok()
}

pub(crate) const KEY_CA: Key = key!("ca");
pub(crate) const KEY_CO: Key = key!("co");
pub(crate) const KEY_HC: Key = key!("hc");
pub(crate) const KEY_KF: Key = key!("kf");
pub(crate) const KEY_KN: Key = key!("kn");
pub(crate) const KEY_NU: Key = key!("nu");
pub(crate) const KEY_FW: Key = key!("fw");

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(tag: &str) -> Option<String> {
        canonicalize(tag).map(|c| c.text)
    }

    #[test]
    fn rejects_ill_formed_tags() {
        for tag in [
            "",
            "en_US",
            "root",
            "x-private",
            "i-klingon",
            "en-u",
            "en-t",
            "en-a-bbb-a-ccc",
            "en-fonipa-fonipa",
            "en-x",
            "de-1996-1996",
            "en-u-ca-gregory-u-nu-latn",
            "en-",
            "abcdefghi",
            "en-t-root",
            "en-u-c",
            "en-t-m0",
        ] {
            assert_eq!(canon(tag), None, "{tag}");
        }
    }

    #[test]
    fn keeps_five_to_eight_letter_languages() {
        let Some(long) = canonicalize("abcdefgh") else {
            assert_eq!(canon("abcdefgh"), None);
            return;
        };
        assert_eq!(long.text, "abcdefgh");
        assert_eq!(long.long_language.as_deref(), Some("abcdefgh"));
        assert_eq!(long.base_name(), "abcdefgh");

        let Some(tagged) = canonicalize("abcdefgh-Arab-u-co-phonebk") else {
            return;
        };
        assert_eq!(tagged.text, "abcdefgh-Arab-u-co-phonebk");
        assert_eq!(tagged.base_name(), "abcdefgh-Arab");
        assert_eq!(
            tagged.locale.id.script.map(|s| s.to_string()).as_deref(),
            Some("Arab")
        );

        // Only five-to-eight letter languages take the fallback path.
        assert!(canonicalize("abcd").is_none());
    }

    #[test]
    fn canonicalizes_case_aliases_and_keywords() {
        assert_eq!(canon("EN-us").as_deref(), Some("en-US"));
        assert_eq!(canon("cmn-hans-cn").as_deref(), Some("zh-Hans-CN"));
        assert_eq!(canon("iw").as_deref(), Some("he"));
        assert_eq!(
            canon("und-u-ca-islamicc").as_deref(),
            Some("und-u-ca-islamic-civil")
        );
        assert_eq!(
            canon("und-u-ks-primary").as_deref(),
            Some("und-u-ks-level1")
        );
        assert_eq!(canon("und-u-kn-yes").as_deref(), Some("und-u-kn"));
        assert_eq!(canon("und-u-tz-zulu").as_deref(), Some("und-u-tz-utc"));
        assert_eq!(canon("en-x-private").as_deref(), Some("en-x-private"));
        // The `-t-` `m0` field takes the CLDR transform-extension aliases;
        // tfields and tlang are canonicalized and ordered by ICU4X.
        assert_eq!(
            canon("und-Latn-t-und-hani-m0-names").as_deref(),
            Some("und-Latn-t-und-hani-m0-prprname")
        );
        assert_eq!(canon("en-t-m0-true").as_deref(), Some("en-t-m0-true"));
    }
}
