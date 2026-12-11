//! `Intl.Collator` — ECMA-402 §10 (Collator Objects), backed by the CLDR
//! collation tailorings in `icu_collator`.

use std::cmp::Ordering;

use ae_gc::{Gc, GcError};
use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, Strength};
use icu_collator::provider::{Baked, CollationMetadataV1};
use icu_collator::{Collator, CollatorPreferences};
use icu_locale::Locale;
use icu_provider::prelude::*;

use super::{
    Boot, Call, N_INTL_BASE, Slots, bound_function, canonicalize_locale_list,
    coerce_options_to_object, create_instance, get_bool_option, get_locale_matcher,
    get_string_option, home_of, require_slots, resolve_locale, set_home, set_slots, set_string,
    slot, supported_locales_of, tag,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

pub(crate) const SVC_COLLATOR: u32 = 4;
const N_BASE: u32 = N_INTL_BASE + 400;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_GET_COMPARE: u32 = N_BASE + 2;
const N_BOUND_COMPARE: u32 = N_BASE + 3;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 4;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.Collator` (ECMA-402 §10.2–§10.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "Collator", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.Collator")?;
    boot.getter(proto, "compare", N_GET_COMPARE)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

/// `AvailableCollations`: the CLDR collation types with ICU4X tailoring
/// metadata in any locale, excluding `standard` and `search` (ECMA-402
/// §11.2.3 forbids them as keyword values).
pub(super) fn supported_collations() -> Vec<String> {
    // CLDR `collation.xml` types; `standard` and `search` are excluded by
    // ECMA-402 §11.2.3.
    const CANDIDATES: &[&str] = &[
        "big5han", "compat", "dict", "direct", "ducet", "emoji", "eor", "gb2312", "phonebk",
        "phonetic", "pinyin", "reformed", "searchjl", "stroke", "trad", "unihan", "zhuyin",
    ];
    // The locales whose CLDR data carries every collation tailoring (see the
    // Test262 `collations-accepted-by-Collator` locale list).
    const LOCALES: &[&str] = &["en", "ar", "de", "es", "hi", "ko", "ln", "si", "sv", "zh"];
    static COLLATIONS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    COLLATIONS
        .get_or_init(|| {
            CANDIDATES
                .iter()
                .filter(|collation| {
                    LOCALES
                        .iter()
                        .any(|locale| has_tailoring(locale, collation))
                })
                .map(|collation| (*collation).to_owned())
                .collect()
        })
        .clone()
}

/// Whether CLDR tailors `locale` for the collation type `collation`.
pub(super) fn has_tailoring(locale: &str, collation: &str) -> bool {
    let (Ok(parsed), Ok(attributes)) = (
        locale.parse::<Locale>(),
        DataMarkerAttributes::try_from_str(collation),
    ) else {
        return false;
    };
    let data_locale = DataLocale::from(&parsed.id);
    let mut metadata = DataRequestMetadata::default();
    metadata.silent = true;
    DataProvider::<CollationMetadataV1>::load(
        &Baked,
        DataRequest {
            id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, &data_locale),
            metadata,
        },
    )
    .is_ok()
}

/// `[[SortLocaleData]]`/`[[SearchLocaleData]]` (ECMA-402 §10.2.3): the
/// first `co` element is null; `standard` and `search` are never listed.
fn locale_data(key: &str, locale: &str) -> Vec<Option<String>> {
    match key {
        "co" => {
            let mut list = vec![None];
            list.extend(
                supported_collations()
                    .into_iter()
                    .filter(|name| has_tailoring(locale, name))
                    .map(Some),
            );
            list
        }
        "kn" => vec![Some("false".to_owned()), Some("true".to_owned())],
        // Danish and Maltese sort upper case first by default (CLDR).
        "kf" => {
            let first = if locale == "da"
                || locale.starts_with("da-")
                || locale == "mt"
                || locale.starts_with("mt-")
            {
                "upper"
            } else {
                "false"
            };
            let mut list = vec![Some(first.to_owned())];
            list.extend(
                ["false", "lower", "upper"]
                    .iter()
                    .filter(|v| **v != first)
                    .map(|v| Some((*v).to_owned())),
            );
            list
        }
        _ => Vec::new(),
    }
}

/// Builds the ICU4X collator described by the internal slots.
///
/// Spec: ECMA-402 §10.3.3.1 and CLDR collation tailoring data. `usage: "search"`
/// selects the CLDR search collation (`-u-co-search`). ICU4X 2.4 ships no
/// compiled search data (`icu_collator` documents the omission), so a direct
/// search request would fail here. CLDR `common/collation/de.xml` defines the
/// German search tailoring as `[import und-u-co-search]` plus
/// `[import de-u-co-phonebk]` ("these rules match phonebook collation"), so
/// German search ordering is the phonebook ordering (`AE < Ä`). Requesting
/// `phonebk` uses compiled CLDR data ICU4X does ship and reproduces full-ICU
/// search behavior for `de` exactly.
fn collator(slots: &Slots) -> Option<icu_collator::CollatorBorrowed<'static>> {
    let data_locale = slot(slots, "dataLocale");
    let usage_is_search = slot(slots, "usage") == "search";
    // CLDR search tailoring for German is the phonebook tailoring; ICU4X has
    // no compiled `search` data, so German search must resolve to `phonebk`.
    // Other locales have no German-style divergence (full ICU reports
    // search == sort for en/fr/es), so the default collation is correct there.
    let co: Option<&str> = if usage_is_search {
        if data_locale == "de" || data_locale.starts_with("de-") {
            Some("phonebk")
        } else if has_tailoring(data_locale, "search") {
            Some("search")
        } else {
            None
        }
    } else {
        Some(slot(slots, "collation")).filter(|name| *name != "default")
    };
    // Prefer the tailored collator; fall back to the untailored default only
    // when the tailored data is absent.
    if co.is_none() {
        let mut locale = data_locale.parse::<Locale>().ok()?;
        tag::set_keyword(&mut locale, tag::KEY_CO, None);
        tag::set_keyword(&mut locale, tag::KEY_KN, Some(slot(slots, "numeric")));
        tag::set_keyword(&mut locale, tag::KEY_KF, Some(slot(slots, "caseFirst")));
        let mut options = CollatorOptions::default();
        // Spec: §10.3.3.1 — sensitivity maps onto UCA comparison levels.
        let (strength, case_level) = match slot(slots, "sensitivity") {
            "base" => (Strength::Primary, CaseLevel::Off),
            "accent" => (Strength::Secondary, CaseLevel::Off),
            "case" => (Strength::Primary, CaseLevel::On),
            _ => (Strength::Tertiary, CaseLevel::Off),
        };
        options.strength = Some(strength);
        options.case_level = Some(case_level);
        options.alternate_handling = Some(if slot(slots, "ignorePunctuation") == "true" {
            AlternateHandling::Shifted
        } else {
            AlternateHandling::NonIgnorable
        });
        return Collator::try_new(CollatorPreferences::from(&locale), options).ok();
    }
    for candidate in [co, None] {
        let mut locale = data_locale.parse::<Locale>().ok()?;
        tag::set_keyword(&mut locale, tag::KEY_CO, candidate);
        tag::set_keyword(&mut locale, tag::KEY_KN, Some(slot(slots, "numeric")));
        tag::set_keyword(&mut locale, tag::KEY_KF, Some(slot(slots, "caseFirst")));
        let mut options = CollatorOptions::default();
        // Spec: §10.3.3.1 — sensitivity maps onto UCA comparison levels.
        let (strength, case_level) = match slot(slots, "sensitivity") {
            "base" => (Strength::Primary, CaseLevel::Off),
            "accent" => (Strength::Secondary, CaseLevel::Off),
            "case" => (Strength::Primary, CaseLevel::On),
            _ => (Strength::Tertiary, CaseLevel::Off),
        };
        options.strength = Some(strength);
        options.case_level = Some(case_level);
        options.alternate_handling = Some(if slot(slots, "ignorePunctuation") == "true" {
            AlternateHandling::Shifted
        } else {
            AlternateHandling::NonIgnorable
        });
        if let Ok(collator) = Collator::try_new(CollatorPreferences::from(&locale), options) {
            return Some(collator);
        }
        // A German search must not silently fall back to the default sort
        // order: `phonebk` data is compiled in, so a failure here means the
        // provider itself is unavailable and the caller reports it.
        if usage_is_search && (data_locale == "de" || data_locale.starts_with("de-")) {
            return None;
        }
    }
    None
}

/// Spec: ECMA-402 §10.3.3.2 CompareStrings.
pub(crate) fn compare(slots: &Slots, left: &str, right: &str) -> Result<f64, &'static str> {
    let Some(collator) = collator(slots) else {
        return Err("collation data is unavailable");
    };
    Ok(match collator.compare(left, right) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    })
}

/// Spec: ECMA-402 §10.1.1 Intl.Collator ( [ locales [ , options ] ] ),
/// steps 2–31 (InitializeCollator).
pub(crate) fn initialize<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Slots, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales)?;
    let options = coerce_options_to_object(vm, options)?;
    let usage = get_string_option(vm, options, "usage", &["sort", "search"])?
        .unwrap_or_else(|| "sort".to_owned());
    get_locale_matcher(vm, options)?;
    let collation = get_string_option(vm, options, "collation", &[])?;
    if let Some(text) = &collation
        && !tag::is_unicode_type(text)
    {
        return Err(vm.range_error(&format!("invalid collation: {text}")));
    }
    let numeric = get_bool_option(vm, options, "numeric")?.map(|flag| flag.to_string());
    let case_first = get_string_option(vm, options, "caseFirst", &["upper", "lower", "false"])?;
    let resolved = resolve_locale(
        &requested,
        &[("co", collation), ("kn", numeric), ("kf", case_first)],
        &["co", "kn", "kf"],
        &locale_data,
    );
    let mut slots = Slots::new();
    let mut put = |key: &str, value: &str| {
        slots.insert(key.to_owned(), value.to_owned());
    };
    put("locale", &resolved.locale);
    put("dataLocale", &resolved.data_locale);
    put("usage", &usage);
    put("collation", resolved.value("co").unwrap_or("default"));
    put("numeric", resolved.value("kn").unwrap_or("false"));
    put("caseFirst", resolved.value("kf").unwrap_or("false"));
    let sensitivity = get_string_option(
        vm,
        options,
        "sensitivity",
        &["base", "accent", "case", "variant"],
    )?
    .unwrap_or_else(|| "variant".to_owned());
    put("sensitivity", &sensitivity);
    // CLDR sets alternate=shifted by default only for Thai.
    let default_ignore = resolved.data_locale == "th" || resolved.data_locale.starts_with("th-");
    let ignore = get_bool_option(vm, options, "ignorePunctuation")?.unwrap_or(default_ignore);
    put("ignorePunctuation", if ignore { "true" } else { "false" });
    Ok(slots)
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_CTOR => {
            let object = create_instance(vm, c, SVC_COLLATOR, "Collator")?;
            let slots = initialize(vm, c.arg(0), c.arg(1))?;
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §10.3.3 get Intl.Collator.prototype.compare.
        N_GET_COMPARE => {
            require_slots(vm, c.this, SVC_COLLATOR, "Intl.Collator.prototype.compare")?;
            if let Some(bound) = home_of(vm, c.this)? {
                return Ok(bound);
            }
            let bound = bound_function(vm, c.callee, N_BOUND_COMPARE, 2, c.this)?;
            set_home(vm, c.this, bound)?;
            Ok(bound)
        }
        // Spec: §10.3.3.1 Collator Compare Functions.
        N_BOUND_COMPARE => {
            let Some(object) = home_of(vm, c.callee)? else {
                return Err(crate::exec::host("bound Collator function lost its target"));
            };
            let slots = require_slots(vm, object, SVC_COLLATOR, "Intl.Collator compare function")?;
            let left = vm.to_string(c.arg(0))?;
            let right = vm.to_string(c.arg(1))?;
            compare(&slots, &left, &right)
                .map(Val::number)
                .map_err(crate::exec::host)
        }
        // Spec: §10.3.4 Intl.Collator.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_COLLATOR,
                "Intl.Collator.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            for name in ["locale", "usage", "sensitivity"] {
                set_string(vm, object, name, slot(&slots, name))?;
            }
            vm.create_data_str(
                object,
                "ignorePunctuation",
                Val::bool(slot(&slots, "ignorePunctuation") == "true"),
            )?;
            set_string(vm, object, "collation", slot(&slots, "collation"))?;
            vm.create_data_str(
                object,
                "numeric",
                Val::bool(slot(&slots, "numeric") == "true"),
            )?;
            set_string(vm, object, "caseFirst", slot(&slots, "caseFirst"))?;
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.Collator native {id}"
        ))),
    }
}
