//! `Intl.DisplayNames` — ECMA-402 §12 (DisplayNames Objects), backed by the
//! CLDR locale display names and currency names in `icu_experimental`.
//!
//! ICU4X ships no CLDR data for calendar names or date-time field names, so
//! `of` reports "no display name" for those types: the code itself under
//! `fallback: "code"` and `undefined` under `fallback: "none"`, exactly as
//! §12.3.3 step 7 specifies for a missing name.

use ae_gc::{Gc, GcError};
use icu_experimental::dimension::provider::currency::displayname::CurrencyDisplaynameV1;
use icu_experimental::displaynames::multi::{
    LanguageDisplayNames, LocaleDisplayNamesFormatter, RegionDisplayNames, ScriptDisplayNames,
};
use icu_experimental::displaynames::{DisplayNamesOptions, Fallback, LanguageDisplay, Style};
use icu_locale::Locale;
use icu_locale::subtags::{Region, Script};
use icu_provider::prelude::*;

use super::number::{self, Formatter, Numeric, is_well_formed_currency};
use super::{
    Boot, Call, N_INTL_BASE, Slots, canonicalize_locale_list, create_instance, get_locale_matcher,
    get_options_object, get_string_option, require_slots, resolve_locale, set_slots, set_string,
    slot, supported_locales_of, tag,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

pub(crate) const SVC_DISPLAY_NAMES: u32 = 8;
const N_BASE: u32 = N_INTL_BASE + 800;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_OF: u32 = N_BASE + 2;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 3;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.DisplayNames` (ECMA-402 §12.2–§12.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "DisplayNames", 2, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.DisplayNames")?;
    boot.method(proto, "of", 1, N_OF)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

fn is_alpha(text: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn is_variant(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().all(u8::is_ascii_alphanumeric)
        && ((5..=8).contains(&bytes.len()) || (bytes.len() == 4 && bytes[0].is_ascii_digit()))
}

fn title_case(text: &str) -> String {
    let mut out = text.to_ascii_lowercase();
    if let Some(first) = out.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    out
}

/// Validates `code` against the `unicode_language_id` production (UTS #35,
/// without the `root` alternative) and returns its case-canonical form.
fn language_id(code: &str) -> Option<String> {
    let mut subtags = code.split('-');
    let language = subtags.next()?;
    if !(is_alpha(language, 2..=3) || is_alpha(language, 5..=8))
        || language.eq_ignore_ascii_case("root")
    {
        return None;
    }
    let mut out = vec![language.to_ascii_lowercase()];
    let mut rest: Vec<&str> = subtags.collect();
    rest.reverse();
    if rest.last().is_some_and(|subtag| is_alpha(subtag, 4..=4)) {
        out.push(title_case(rest.pop()?));
    }
    if rest.last().is_some_and(|subtag| {
        is_alpha(subtag, 2..=2) || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit()))
    }) {
        out.push(rest.pop()?.to_ascii_uppercase());
    }
    let mut variants: Vec<String> = Vec::new();
    while let Some(subtag) = rest.pop() {
        let variant = subtag.to_ascii_lowercase();
        if !is_variant(subtag) || variants.contains(&variant) {
            return None;
        }
        variants.push(variant);
    }
    variants.sort_unstable();
    out.extend(variants);
    Some(out.join("-"))
}

/// Spec: ECMA-402 §12.5.1 CanonicalCodeForDisplayNames. `None` is the
/// RangeError outcome.
fn canonical_code(kind: &str, code: &str) -> Option<String> {
    match kind {
        "language" => {
            let fallback = language_id(code)?;
            // CanonicalizeUnicodeLocaleId applies the CLDR alias data; a
            // well-formed id unknown to that data keeps its case-canonical
            // spelling.
            Some(tag::canonicalize(code).map_or(fallback, |canonical| canonical.text))
        }
        "region" => (is_alpha(code, 2..=2)
            || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit())))
        .then(|| code.to_ascii_uppercase()),
        "script" => is_alpha(code, 4..=4).then(|| title_case(code)),
        "calendar" => tag::is_unicode_type(code).then(|| code.to_ascii_lowercase()),
        "dateTimeField" => matches!(
            code,
            "era"
                | "year"
                | "quarter"
                | "month"
                | "weekOfYear"
                | "weekday"
                | "day"
                | "dayPeriod"
                | "hour"
                | "minute"
                | "second"
                | "timeZoneName"
        )
        .then(|| code.to_owned()),
        _ => is_well_formed_currency(code).then(|| code.to_ascii_uppercase()),
    }
}

fn options(slots: &Slots) -> DisplayNamesOptions {
    let mut options = DisplayNamesOptions::default();
    options.style = Some(match slot(slots, "style") {
        "narrow" => Style::Narrow,
        "short" => Style::Short,
        _ => Style::Long,
    });
    options.fallback = Fallback::None;
    options.language_display = if slot(slots, "languageDisplay") == "standard" {
        LanguageDisplay::Standard
    } else {
        LanguageDisplay::Dialect
    };
    options
}

/// The CLDR display name of `code`, when the locale data has one.
fn display_name<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    code: &str,
) -> Result<Option<String>, Fail<'gc>> {
    let locale = slot(slots, "dataLocale")
        .parse::<Locale>()
        .unwrap_or(Locale::UNKNOWN);
    let prefs = (&locale).into();
    let options = options(slots);
    Ok(match slot(slots, "type") {
        "language" => {
            let Ok(target) = code.parse::<Locale>() else {
                return Ok(None);
            };
            // A name exists only when CLDR names the language subtag; the
            // formatter then composes script/region/variant qualifiers.
            let known = LanguageDisplayNames::try_new(prefs, options)
                .is_ok_and(|names| names.of(target.id.language).is_some());
            if known {
                LocaleDisplayNamesFormatter::try_new(prefs, options)
                    .ok()
                    .map(|formatter| formatter.of(&target).into_owned())
            } else {
                None
            }
        }
        "region" => match (
            code.parse::<Region>(),
            RegionDisplayNames::try_new(prefs, options),
        ) {
            (Ok(region), Ok(names)) => names.of(region).map(str::to_owned),
            _ => None,
        },
        "script" => match (
            code.parse::<Script>(),
            ScriptDisplayNames::try_new(prefs, options),
        ) {
            (Ok(script), Ok(names)) => names.of(script).map(str::to_owned),
            _ => None,
        },
        "currency" => {
            if slot(slots, "style") == "long" {
                let Ok(attributes) = DataMarkerAttributes::try_from_str(code) else {
                    return Ok(None);
                };
                let data_locale = CurrencyDisplaynameV1::make_locale((&locale).into());
                let mut metadata = DataRequestMetadata::default();
                metadata.silent = true;
                DataProvider::<CurrencyDisplaynameV1>::load(
                    &icu_experimental::provider::Baked,
                    DataRequest {
                        id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                            attributes,
                            &data_locale,
                        ),
                        metadata,
                    },
                )
                .ok()
                .map(|response| response.payload.get().to_string())
            } else {
                // Short and narrow names are the currency symbols, taken
                // from the number formatter's currency part.
                let tag = vm.new_string(slot(slots, "dataLocale"))?;
                let mut number_slots = number::initialize(vm, tag, Val::undef())?;
                for (key, value) in [
                    ("style", "currency"),
                    ("currency", code),
                    ("currencySign", "standard"),
                    (
                        "currencyDisplay",
                        if slot(slots, "style") == "narrow" {
                            "narrowSymbol"
                        } else {
                            "symbol"
                        },
                    ),
                ] {
                    number_slots.insert(key.to_owned(), value.to_owned());
                }
                Formatter::new(&number_slots)
                    .format(&Numeric::from_f64(0.0))
                    .into_iter()
                    .find(|part| part.kind == "currency")
                    .map(|part| part.text)
                    .filter(|symbol| symbol != code)
            }
        }
        // ICU4X ships no CLDR calendar (or date-time-field) display names; the
        // CLDR 49 supplement carries the calendar type names.
        "calendar" => super::cldr49::calendar_name(&locale, code).map(str::to_owned),
        _ => None,
    })
}

/// `AvailableCurrencies`: the well-formed currency codes for which CLDR
/// display names exist in the default locale (the same data `of` loads, so
/// `supportedValuesOf("currency")` and `Intl.DisplayNames` agree exactly).
pub(super) fn available_currencies() -> Vec<String> {
    static CURRENCIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    CURRENCIES
        .get_or_init(|| {
            let Ok(locale) = "en".parse::<Locale>() else {
                return Vec::new();
            };
            let data_locale = CurrencyDisplaynameV1::make_locale((&locale).into());
            let displayname = |code: &str| {
                let Ok(attributes) = DataMarkerAttributes::try_from_str(code) else {
                    return false;
                };
                DataProvider::<CurrencyDisplaynameV1>::load(
                    &icu_experimental::provider::Baked,
                    DataRequest {
                        id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                            attributes,
                            &data_locale,
                        ),
                        ..Default::default()
                    },
                )
                .is_ok()
            };
            let mut codes = Vec::new();
            for first in b'A'..=b'Z' {
                for second in b'A'..=b'Z' {
                    for third in b'A'..=b'Z' {
                        let code = String::from_utf8_lossy(&[first, second, third]).into_owned();
                        if displayname(&code) {
                            codes.push(code);
                        }
                    }
                }
            }
            codes
        })
        .clone()
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §12.1.1 Intl.DisplayNames ( locales, options ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.DisplayNames constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_DISPLAY_NAMES, "DisplayNames")?;
            let requested = canonicalize_locale_list(vm, c.arg(0))?;
            let options = get_options_object(vm, c.arg(1))?;
            get_locale_matcher(vm, options)?;
            let resolved = resolve_locale(&requested, &[], &[], &|_, _| Vec::new());
            let style = get_string_option(vm, options, "style", &["narrow", "short", "long"])?
                .unwrap_or_else(|| "long".to_owned());
            let kind = get_string_option(
                vm,
                options,
                "type",
                &[
                    "language",
                    "region",
                    "script",
                    "currency",
                    "calendar",
                    "dateTimeField",
                ],
            )?;
            let Some(kind) = kind else {
                return Err(vm.type_error("Intl.DisplayNames requires a type option"));
            };
            let fallback = get_string_option(vm, options, "fallback", &["code", "none"])?
                .unwrap_or_else(|| "code".to_owned());
            let language_display =
                get_string_option(vm, options, "languageDisplay", &["dialect", "standard"])?
                    .unwrap_or_else(|| "dialect".to_owned());
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), resolved.locale);
            slots.insert("dataLocale".to_owned(), resolved.data_locale);
            slots.insert("style".to_owned(), style);
            if kind == "language" {
                slots.insert("languageDisplay".to_owned(), language_display);
            }
            slots.insert("type".to_owned(), kind);
            slots.insert("fallback".to_owned(), fallback);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §12.3.3 Intl.DisplayNames.prototype.of ( code ).
        N_OF => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DISPLAY_NAMES,
                "Intl.DisplayNames.prototype.of",
            )?;
            let code = vm.to_string(c.arg(0))?;
            let Some(code) = canonical_code(slot(&slots, "type"), &code) else {
                return Err(
                    vm.range_error(&format!("invalid {} code: {code}", slot(&slots, "type")))
                );
            };
            match display_name(vm, &slots, &code)? {
                Some(name) => vm.new_string(&name),
                None if slot(&slots, "fallback") == "code" => vm.new_string(&code),
                None => Ok(Val::undef()),
            }
        }
        // Spec: §12.3.4 Intl.DisplayNames.prototype.resolvedOptions ( ).
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DISPLAY_NAMES,
                "Intl.DisplayNames.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            for name in ["locale", "style", "type", "fallback", "languageDisplay"] {
                if slots.contains_key(name) {
                    set_string(vm, object, name, slot(&slots, name))?;
                }
            }
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.DisplayNames native {id}"
        ))),
    }
}
