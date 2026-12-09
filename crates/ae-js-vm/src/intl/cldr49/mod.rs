//! CLDR 49 supplement over ICU4X 2.4's compiled Intl data.
//!
//! ICU4X's published data omits several CLDR datasets that ECMA-402 requires:
//! composed compound unit patterns, flexible day-period names for locales whose
//! skeletons do not use the `B` field, plural rules for a number of languages,
//! calendar type display names, the ordered region calendar preference lists,
//! and number range patterns. The tables in [`data`] are generated from the
//! official CLDR 49 release by `tools/intl/gen_cldr49_intl.py`; every lookup
//! here walks the locale fallback chain and only answers for the data locales
//! the supplement actually covers, so untouched locales keep their ICU4X
//! behavior.

#[allow(clippy::module_inception)]
mod data;

pub(crate) use data::Operands;

use icu_locale::Locale;
use icu_locale::fallback::{LocaleFallbackConfig, LocaleFallbacker};
use icu_provider::DataLocale;

/// Runs `lookup` over the locale's ICU4X data-locale fallback chain and
/// returns the first answer, e.g. `en-US` -> `en` -> `und`.
fn with_locale_chain<R>(locale: &Locale, mut lookup: impl FnMut(&str) -> Option<R>) -> Option<R> {
    let mut iterator = LocaleFallbacker::new()
        .for_config(LocaleFallbackConfig::default())
        .fallback_for(DataLocale::from(&locale.id));
    loop {
        let tag = iterator.get().to_string();
        if let Some(value) = lookup(&tag) {
            return Some(value);
        }
        if iterator.get().is_unknown() {
            return None;
        }
        iterator.step();
    }
}

/// Whether the supplement supplies plural rules for `language`.
pub(crate) fn has_language(language: &str) -> bool {
    data::SUPPLEMENTED_LANGUAGES.contains(&language)
}

impl Operands {
    /// Builds the CLDR `n,i,v,w,f,t` operands from the formatted integer and
    /// fraction digits (the string `FormatNumericToString` produces).
    pub(crate) fn from_parts(integer: &str, fraction: &str) -> Self {
        let i = integer.parse::<u64>().unwrap_or(0);
        let f = fraction.parse::<u64>().unwrap_or(0);
        let v = fraction.len() as u64;
        let trimmed = fraction.trim_end_matches('0');
        let w = trimmed.len() as u64;
        let t = trimmed.parse::<u64>().unwrap_or(0);
        let n = if v == 0 {
            i as f64
        } else {
            i as f64 + f as f64 / 10f64.powi(i32::try_from(v).unwrap_or(i32::MAX))
        };
        Self { n, i, v, w, f, t }
    }
}

/// A named CLDR compound unit pattern for `unit` at `width`, selected by the
/// plural category `count` (falling back to `other`).
pub(crate) fn unit_pattern(
    locale: &Locale,
    unit: &str,
    width: &str,
    count: &str,
) -> Option<&'static str> {
    with_locale_chain(locale, |tag| {
        let row = |count: &str| {
            data::UNIT_PATTERNS.iter().find(|row| {
                row.locale == tag && row.unit == unit && row.width == width && row.count == count
            })
        };
        row(count).or_else(|| row("other")).map(|row| row.pattern)
    })
}

/// The locale's flexible day-period name for `hour` at the requested UTS #35
/// `B` field length (4 wide, 5 narrow, otherwise abbreviated).
pub(crate) fn day_period(locale: &Locale, width: usize, hour: u8) -> Option<&'static str> {
    let covered = with_locale_chain(locale, |tag| {
        data::DAY_PERIOD_LOCALES.contains(&tag).then_some(())
    });
    covered?;
    let entry = data::DAY_PERIODS.get(*data::DAY_PERIOD_HOURS.get(usize::from(hour).min(23))?)?;
    Some(match width {
        4 => entry.wide,
        5 => entry.narrow,
        _ => entry.abbreviated,
    })
}

/// The plural category of `operands` under the generated cardinal rules.
pub(crate) fn plural_category(locale: &Locale, operands: &data::Operands) -> Option<&'static str> {
    with_locale_chain(locale, |tag| data::plural_category(tag, operands))
}

/// The categories present in the generated cardinal rules.
pub(crate) fn plural_categories(locale: &Locale) -> Option<&'static [&'static str]> {
    with_locale_chain(locale, data::plural_categories)
}

/// The CLDR display name of a calendar type. `calendar` is an ECMA-402
/// canonical `-u-ca-` value.
pub(crate) fn calendar_name(locale: &Locale, calendar: &str) -> Option<&'static str> {
    let cldr = match calendar {
        "gregory" => "gregorian",
        "ethioaa" => "ethiopic-amete-alem",
        "islamicc" => "islamic-civil",
        other => other,
    };
    with_locale_chain(locale, |tag| {
        data::CALENDAR_NAMES
            .iter()
            .find(|row| row.locale == tag && row.calendar == cldr)
            .map(|row| row.name)
    })
}

/// CLDR's ordered calendar preference list for `region`.
pub(crate) fn calendar_preference(region: &str) -> Option<&'static [&'static str]> {
    data::CALENDAR_PREFERENCES
        .iter()
        .find(|row| row.region == region)
        .map(|row| row.calendars)
}

/// The literal between the placeholders of the locale's number range pattern.
pub(crate) fn range_separator(locale: &Locale) -> Option<&'static str> {
    let pattern = with_locale_chain(locale, |tag| {
        data::RANGE_PATTERNS
            .iter()
            .find(|(key, _)| *key == tag)
            .map(|(_, pattern)| *pattern)
    })?;
    let (_, rest) = pattern.split_once("{0}")?;
    let (literal, _) = rest.split_once("{1}")?;
    Some(literal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locale(tag: &str) -> Locale {
        tag.parse().unwrap_or(Locale::UNKNOWN)
    }

    #[test]
    fn compound_units_follow_the_locale_data() {
        // ECMA-402's `kilometer-per-hour` is CLDR's
        // `speed-kilometer-per-hour`; the supplement carries the named pattern
        // because ICU4X 2.4 ships no composed compound patterns.
        assert_eq!(
            unit_pattern(&locale("en-US"), "kilometer-per-hour", "short", "other"),
            Some("{0} km/h")
        );
        assert_eq!(
            unit_pattern(&locale("en-US"), "kilometer-per-hour", "narrow", "other"),
            Some("{0}km/h")
        );
        assert_eq!(
            unit_pattern(&locale("en-US"), "kilometer-per-hour", "long", "other"),
            Some("{0} kilometers per hour")
        );
        // `zh-TW` reaches the `zh-Hant` data through the fallback chain.
        assert_eq!(
            unit_pattern(&locale("zh-TW"), "kilometer-per-hour", "long", "other"),
            Some("每小時 {0} 公里")
        );
        // A locale the supplement does not carry keeps ICU4X's composition.
        assert_eq!(
            unit_pattern(&locale("fr-FR"), "kilometer-per-hour", "short", "other"),
            None
        );
    }

    #[test]
    fn english_flexible_day_periods_match_clrd() {
        let en = locale("en-US");
        assert_eq!(day_period(&en, 4, 0), Some("in the morning"));
        assert_eq!(day_period(&en, 4, 12), Some("noon"));
        assert_eq!(day_period(&en, 4, 15), Some("in the afternoon"));
        assert_eq!(day_period(&en, 4, 19), Some("in the evening"));
        assert_eq!(day_period(&en, 4, 23), Some("at night"));
        assert_eq!(day_period(&en, 5, 12), Some("n"));
        assert_eq!(day_period(&en, 1, 12), Some("noon"));
        // Midnight is suppressed in favour of the containing range.
        assert_eq!(day_period(&en, 4, 0), Some("in the morning"));
        assert_eq!(day_period(&locale("de"), 4, 9), None);
    }

    #[test]
    fn generated_plural_rules_select_clrd_categories() {
        let gv = locale("gv");
        let operands = |i: u64, v: u64, f: u64| data::Operands {
            n: i as f64 + f as f64 / 10f64.powi(i32::try_from(v).unwrap_or(0)),
            i,
            v,
            w: v,
            f,
            t: f,
        };
        assert_eq!(
            plural_categories(&gv),
            Some(&["one", "two", "few", "many", "other"][..])
        );
        assert_eq!(plural_category(&gv, &operands(1, 0, 0)), Some("one"));
        assert_eq!(plural_category(&gv, &operands(11, 0, 0)), Some("one"));
        assert_eq!(plural_category(&gv, &operands(2, 0, 0)), Some("two"));
        assert_eq!(plural_category(&gv, &operands(0, 0, 0)), Some("few"));
        assert_eq!(plural_category(&gv, &operands(20, 0, 0)), Some("few"));
        assert_eq!(plural_category(&gv, &operands(3, 1, 5)), Some("many"));
        assert_eq!(plural_category(&gv, &operands(3, 0, 0)), Some("other"));
        // `kw` exercises `n`-based rules and ranges.
        let kw = locale("kw");
        assert_eq!(plural_category(&kw, &operands(0, 0, 0)), Some("zero"));
        assert_eq!(plural_category(&kw, &operands(2, 0, 0)), Some("two"));
        assert_eq!(plural_category(&kw, &operands(3, 0, 0)), Some("few"));
        assert_eq!(plural_category(&kw, &operands(21, 0, 0)), Some("many"));
        // The supplement does not cover English; ICU4X answers instead.
        assert_eq!(plural_category(&locale("en"), &operands(1, 0, 0)), None);
    }

    #[test]
    fn calendar_names_and_region_preferences() {
        let en = locale("en");
        assert_eq!(calendar_name(&en, "buddhist"), Some("Buddhist Calendar"));
        assert_eq!(calendar_name(&en, "gregory"), Some("Gregorian Calendar"));
        assert_eq!(
            calendar_name(&en, "ethioaa"),
            Some("Ethiopic Amete Alem Calendar")
        );
        assert_eq!(
            calendar_preference("JP"),
            Some(&["gregory", "japanese"][..])
        );
        assert_eq!(calendar_preference("IN"), Some(&["gregory", "indian"][..]));
        assert_eq!(calendar_preference("001"), Some(&["gregory"][..]));
        assert_eq!(calendar_preference("ZZ"), None);
    }

    #[test]
    fn number_range_separators_follow_clrd() {
        assert_eq!(range_separator(&locale("en-US")), Some("–"));
        assert_eq!(range_separator(&locale("pt-PT")), Some(" - "));
        assert_eq!(range_separator(&locale("zh-TW")), Some("-"));
        assert_eq!(range_separator(&locale("ja-JP")), Some("～"));
    }
}
