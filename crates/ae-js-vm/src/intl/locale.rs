//! `Intl.Locale` — ECMA-402 §15 (Locale Objects).

use ae_gc::{Gc, GcError};
use icu_calendar::types::Weekday;
use icu_calendar::week::WeekInformation;
use icu_locale::subtags::{Language, Region, Script, Variant, Variants};
use icu_locale::{Direction, LanguageIdentifier, Locale, LocaleDirectionality, LocaleExpander};

use super::{
    Boot, Call, N_LOCALE_BASE, SVC_LOCALE, Slots, coerce_options_to_object, create_instance,
    get_bool_option, get_string_option, require_slots, set_slots, slot, slots_of, tag,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

const N_CTOR: u32 = N_LOCALE_BASE;
const N_MAXIMIZE: u32 = N_LOCALE_BASE + 1;
const N_MINIMIZE: u32 = N_LOCALE_BASE + 2;
const N_TO_STRING: u32 = N_LOCALE_BASE + 3;
const N_GET_BASE_NAME: u32 = N_LOCALE_BASE + 10;
const N_GET_CALENDAR: u32 = N_LOCALE_BASE + 11;
const N_GET_CASE_FIRST: u32 = N_LOCALE_BASE + 12;
const N_GET_COLLATION: u32 = N_LOCALE_BASE + 13;
const N_GET_FIRST_DAY: u32 = N_LOCALE_BASE + 14;
const N_GET_HOUR_CYCLE: u32 = N_LOCALE_BASE + 15;
const N_GET_LANGUAGE: u32 = N_LOCALE_BASE + 16;
const N_GET_NUMBERING_SYSTEM: u32 = N_LOCALE_BASE + 17;
const N_GET_NUMERIC: u32 = N_LOCALE_BASE + 18;
const N_GET_REGION: u32 = N_LOCALE_BASE + 19;
const N_GET_SCRIPT: u32 = N_LOCALE_BASE + 20;
const N_GET_VARIANTS: u32 = N_LOCALE_BASE + 21;
const N_GET_CALENDARS: u32 = N_LOCALE_BASE + 30;
const N_GET_COLLATIONS: u32 = N_LOCALE_BASE + 31;
const N_GET_HOUR_CYCLES: u32 = N_LOCALE_BASE + 32;
const N_GET_NUMBERING_SYSTEMS: u32 = N_LOCALE_BASE + 33;
const N_GET_TEXT_INFO: u32 = N_LOCALE_BASE + 34;
const N_GET_TIME_ZONES: u32 = N_LOCALE_BASE + 35;
const N_GET_WEEK_INFO: u32 = N_LOCALE_BASE + 36;

/// Installs `Intl.Locale` (ECMA-402 §15.2–§15.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (_, proto) = boot.service(intl, "Locale", 1, N_CTOR)?;
    boot.tag(proto, "Intl.Locale")?;
    boot.method(proto, "maximize", 0, N_MAXIMIZE)?;
    boot.method(proto, "minimize", 0, N_MINIMIZE)?;
    boot.method(proto, "toString", 0, N_TO_STRING)?;
    for (name, id) in [
        ("getCalendars", N_GET_CALENDARS),
        ("getCollations", N_GET_COLLATIONS),
        ("getHourCycles", N_GET_HOUR_CYCLES),
        ("getNumberingSystems", N_GET_NUMBERING_SYSTEMS),
        ("getTextInfo", N_GET_TEXT_INFO),
        ("getTimeZones", N_GET_TIME_ZONES),
        ("getWeekInfo", N_GET_WEEK_INFO),
    ] {
        boot.method(proto, name, 0, id)?;
    }
    for (name, id) in [
        ("baseName", N_GET_BASE_NAME),
        ("calendar", N_GET_CALENDAR),
        ("caseFirst", N_GET_CASE_FIRST),
        ("collation", N_GET_COLLATION),
        ("firstDayOfWeek", N_GET_FIRST_DAY),
        ("hourCycle", N_GET_HOUR_CYCLE),
        ("language", N_GET_LANGUAGE),
        ("numberingSystem", N_GET_NUMBERING_SYSTEM),
        ("numeric", N_GET_NUMERIC),
        ("region", N_GET_REGION),
        ("script", N_GET_SCRIPT),
        ("variants", N_GET_VARIANTS),
    ] {
        boot.getter(proto, name, id)?;
    }
    Ok(())
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if id == N_CTOR {
        return construct(vm, c);
    }
    let slots = require_slots(vm, c.this, SVC_LOCALE, "Intl.Locale.prototype method")?;
    let text = slot(&slots, "locale");
    let Some(canonical) = tag::canonicalize(text) else {
        return Err(crate::exec::host("Intl.Locale holds a non-canonical tag"));
    };
    let locale = canonical.locale.clone();
    let keyword = |vm: &mut Interp<'gc>, key| match tag::keyword(&locale, key) {
        Some(value) => vm.new_string(&value),
        None => Ok(Val::undef()),
    };
    match id {
        // Spec: ECMA-402 §15.3.3 Intl.Locale.prototype.maximize (UTS #35
        // "Add Likely Subtags") and §15.3.4 minimize ("Remove Likely Subtags").
        N_MAXIMIZE | N_MINIMIZE => {
            // No language alias or likely-subtags data names a five-to-eight
            // letter language, so the tag is already minimal and maximal.
            let updated = if canonical.long_language.is_some() {
                canonical.text.clone()
            } else {
                let expander = LocaleExpander::new_extended();
                let mut updated = locale.clone();
                add_likely_subtags(&expander, &mut updated.id);
                if id == N_MINIMIZE {
                    expander.minimize(&mut updated.id);
                }
                updated.to_string()
            };
            let proto = super::intrinsic(vm, c.callee, "Locale.prototype")?;
            let Some(proto_cell) = proto.cell() else {
                return Err(crate::exec::host(
                    "Intl.Locale prototype intrinsic is missing",
                ));
            };
            let cell = vm.alloc_with(|token| {
                let mut cell = JsCell::blank(crate::cell::KIND_INTL);
                cell.set_proto(token.field(proto_cell));
                cell.set_primitive_id(SVC_LOCALE);
                cell
            })?;
            let object = Val::from_cell(cell);
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), updated);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_TO_STRING => vm.new_string(&canonical.text),
        N_GET_BASE_NAME => vm.new_string(&canonical.base_name()),
        N_GET_CALENDAR => keyword(vm, tag::KEY_CA),
        N_GET_CASE_FIRST => keyword(vm, tag::KEY_KF),
        N_GET_COLLATION => keyword(vm, tag::KEY_CO),
        N_GET_FIRST_DAY => keyword(vm, tag::KEY_FW),
        N_GET_HOUR_CYCLE => keyword(vm, tag::KEY_HC),
        N_GET_NUMBERING_SYSTEM => keyword(vm, tag::KEY_NU),
        // Spec: §15.3.17 get numeric — `kn` present with the value `true`.
        N_GET_NUMERIC => Ok(Val::bool(
            tag::keyword(&locale, tag::KEY_KN).is_some_and(|v| v.is_empty() || v == "true"),
        )),
        N_GET_LANGUAGE => vm.new_string(
            canonical
                .long_language
                .as_deref()
                .unwrap_or(locale.id.language.as_str()),
        ),
        N_GET_SCRIPT => match locale.id.script {
            Some(script) => vm.new_string(script.as_str()),
            None => Ok(Val::undef()),
        },
        N_GET_REGION => match locale.id.region {
            Some(region) => vm.new_string(region.as_str()),
            None => Ok(Val::undef()),
        },
        N_GET_VARIANTS => {
            if locale.id.variants.is_empty() {
                Ok(Val::undef())
            } else {
                vm.new_string(&locale.id.variants.to_string())
            }
        }
        // Spec: ECMA-402 §15.3.x Intl.Locale.prototype.getCalendars —
        // the `ca` keyword, else the region's ordered CLDR calendar
        // preference list.
        N_GET_CALENDARS => {
            let list = match tag::keyword(&locale, tag::KEY_CA) {
                Some(calendar) => vec![calendar],
                None => {
                    let info = info_locale(&locale);
                    let region = info
                        .id
                        .region
                        .map_or_else(|| "001".to_owned(), |region| region.to_string());
                    match super::cldr49::calendar_preference(&region) {
                        Some(calendars) => {
                            calendars.iter().map(|name| (*name).to_owned()).collect()
                        }
                        // Without preference data, report the preferred
                        // calendar followed by the Gregorian one.
                        None => {
                            let preferred = super::datetime::default_calendar(&info.to_string());
                            let mut list = vec![preferred.to_owned()];
                            if preferred != "gregory" {
                                list.push("gregory".to_owned());
                            }
                            list
                        }
                    }
                }
            };
            super::array_from_strings(vm, &list)
        }
        // Spec: §15.3.x getCollations — the `co` keyword, else the CLDR
        // collation types of the locale without "standard" and "search".
        N_GET_COLLATIONS => {
            let list = match tag::keyword(&locale, tag::KEY_CO) {
                Some(collation) => vec![collation],
                None => {
                    // An unavailable locale (including a five-to-eight letter
                    // language) uses the default locale's data.
                    let data_locale = super::best_available(&locale.id.to_string())
                        .unwrap_or_else(|| super::DEFAULT_LOCALE.to_owned());
                    let mut list: Vec<String> = super::collator::supported_collations()
                        .into_iter()
                        .filter(|name| super::collator::has_tailoring(&data_locale, name))
                        .collect();
                    list.sort();
                    list
                }
            };
            super::array_from_strings(vm, &list)
        }
        // Spec: §15.3.x getHourCycles.
        N_GET_HOUR_CYCLES => {
            let cycle = tag::keyword(&locale, tag::KEY_HC).unwrap_or_else(|| {
                let info = info_locale(&locale);
                // Region "001" is served only by the world's region data; the
                // language's own time pattern must not substitute for it.
                let data_locale = if info
                    .id
                    .region
                    .is_some_and(|region| region.as_str() == "001")
                {
                    "und-001".to_owned()
                } else {
                    info.to_string()
                };
                super::datetime::default_hour_cycle(&data_locale).to_owned()
            });
            super::array_from_strings(vm, &[cycle])
        }
        // Spec: §15.3.x getNumberingSystems.
        N_GET_NUMBERING_SYSTEMS => {
            let list = match tag::keyword(&locale, tag::KEY_NU) {
                Some(system) => vec![system],
                None => {
                    let Some(available) = super::best_available(&locale.id.to_string()) else {
                        return super::array_from_strings(vm, &["latn".to_owned()]);
                    };
                    let default = super::number::default_numbering_system(&available);
                    let mut list = vec![default.clone()];
                    // CLDR's `otherNumberingSystems` are the systems with
                    // locale data of their own; `latn` is only listed when it
                    // is the default.
                    list.extend(
                        super::NUMBERING_SYSTEMS
                            .iter()
                            .filter(|name| **name != default && **name != "latn")
                            .filter(|name| super::number::has_decimal_symbols(&available, name))
                            .map(|name| (*name).to_owned()),
                    );
                    list
                }
            };
            super::array_from_strings(vm, &list)
        }
        // Spec: §15.3.x getTextInfo — the character order of the locale's
        // (likely) script, undefined when the script has no known order.
        N_GET_TEXT_INFO => {
            let object = vm.new_object()?;
            // An explicit unknown script (`Zzzz`) has no character order.
            let unknown_script = locale
                .id
                .script
                .is_some_and(|script| script.as_str() == "Zzzz");
            let mut maximal = locale.id.clone();
            add_likely_subtags(&LocaleExpander::new_extended(), &mut maximal);
            // A five-to-eight letter language is not registered, so it has no
            // likely script; an explicit script still fixes the direction.
            let unregistered = canonical.long_language.is_some() && locale.id.script.is_none();
            let known = if unknown_script || unregistered {
                None
            } else {
                LocaleDirectionality::new_extended().get(&maximal)
            };
            let direction = match known {
                Some(Direction::RightToLeft) => vm.new_string("rtl")?,
                Some(Direction::LeftToRight) => vm.new_string("ltr")?,
                _ => Val::undef(),
            };
            vm.create_data_str(object, "direction", direction)?;
            Ok(object)
        }
        // Spec: §15.3.x getTimeZones — undefined without a region subtag,
        // else the sorted IANA zones the host tz database lists for it.
        N_GET_TIME_ZONES => {
            let Some(region) = locale.id.region else {
                return Ok(Val::undef());
            };
            let zones =
                super::datetime::region_time_zones(region.as_str()).map_err(crate::exec::host)?;
            super::array_from_strings(vm, &zones)
        }
        // Spec: §15.3.x getWeekInfo — CLDR `weekData` of the region; an
        // `fw` keyword naming a weekday overrides the first day.
        N_GET_WEEK_INFO => {
            let info = WeekInformation::try_new((&info_locale(&locale)).into())
                .map_err(|error| crate::exec::host(format!("week data is unavailable: {error}")))?;
            let number = |day: Weekday| f64::from(day as u8);
            let first = match tag::keyword(&locale, tag::KEY_FW).as_deref() {
                Some("mon") => 1.0,
                Some("tue") => 2.0,
                Some("wed") => 3.0,
                Some("thu") => 4.0,
                Some("fri") => 5.0,
                Some("sat") => 6.0,
                Some("sun") => 7.0,
                _ => number(info.first_weekday),
            };
            let mut days: Vec<f64> = info.weekend().map(number).collect();
            days.sort_by(f64::total_cmp);
            let weekend = vm.new_array()?;
            for (index, day) in days.iter().enumerate() {
                vm.create_data_index(weekend, index as u32, Val::number(*day))?;
            }
            let object = vm.new_object()?;
            vm.create_data_str(object, "firstDay", Val::number(first))?;
            vm.create_data_str(object, "weekend", weekend)?;
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.Locale native {id}"
        ))),
    }
}

/// Spec: UTS #35 "Add Likely Subtags". CLDR resolves an undetermined
/// language without a script match through the `und` entry; ICU4X reaches
/// that entry only through its script, so it is retried with that script.
fn add_likely_subtags(expander: &LocaleExpander, id: &mut LanguageIdentifier) {
    expander.maximize(id);
    if id.language.is_unknown() && id.script.is_none() {
        let mut seeded = id.clone();
        seeded.script = Script::try_from_str("Latn").ok();
        expander.maximize(&mut seeded);
        if !seeded.language.is_unknown() {
            *id = seeded;
        }
    }
}

/// The locale whose region drives region-keyed CLDR data, in UTS #35
/// order: the `rg` override, the region subtag, the `sd` subdivision's
/// region, the Add Likely Subtags region, then the world (`001`).
fn info_locale(locale: &Locale) -> Locale {
    let from_keyword = |name: &str, whole: bool| {
        let value = tag::keyword(locale, tag::parse_key(name)?)?;
        let region = value.get(..2)?;
        if whole && value.get(2..) != Some("zzzz") {
            return None;
        }
        Region::try_from_str(&region.to_ascii_uppercase()).ok()
    };
    let mut result = Locale::from(locale.id.clone());
    result.id.region = from_keyword("rg", true)
        .or(locale.id.region)
        .or_else(|| from_keyword("sd", false))
        .or_else(|| {
            let mut maximal = locale.id.clone();
            add_likely_subtags(&LocaleExpander::new_extended(), &mut maximal);
            maximal.region
        });
    if result.id.region.is_none() {
        result.id.region = Region::try_from_str("001").ok();
    }
    result
}

/// The canonical serialization of a tag, restoring a five-to-eight letter
/// language subtag ICU4X stored as `und`.
fn serialize(locale: &Locale, long_language: Option<&str>) -> String {
    let text = locale.to_string();
    match long_language {
        Some(language) => {
            let rest = text.strip_prefix("und").unwrap_or(&text);
            format!("{language}{rest}")
        }
        None => text,
    }
}

/// Spec: ECMA-402 §15.1.1 Intl.Locale ( tag [ , options ] ).
fn construct<'gc>(vm: &mut Interp<'gc>, c: &Call<'_, 'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !c.construct {
        return Err(vm.type_error("Intl.Locale constructor requires 'new'"));
    }
    let object = create_instance(vm, c, SVC_LOCALE, "Locale")?;
    let tag_arg = c.arg(0);
    if !vm.is_string(tag_arg)? && !vm.is_object(tag_arg)? {
        return Err(vm.type_error("Intl.Locale tag must be a string or an object"));
    }
    let text = match slots_of(vm, tag_arg, SVC_LOCALE)? {
        Some(slots) => slot(&slots, "locale").to_owned(),
        None => vm.to_string(tag_arg)?,
    };
    let options = coerce_options_to_object(vm, c.arg(1))?;
    let Some(canonical) = tag::canonicalize(&text) else {
        return Err(vm.range_error(&format!("invalid language tag: {text}")));
    };
    let mut locale = canonical.locale;
    let mut long_language = canonical.long_language;

    // Spec: §15.1.2 UpdateLanguageId.
    let language = get_string_option(vm, options, "language", &[])?;
    if let Some(language) = &language {
        let lower = language.to_ascii_lowercase();
        if let Ok(parsed) = Language::try_from_str(&lower) {
            if !tag::is_language_subtag(&lower) {
                return Err(vm.range_error(&format!("invalid language subtag: {language}")));
            }
            locale.id.language = parsed;
            long_language = None;
        } else if tag::is_long_language(&lower) {
            locale.id.language = Language::UNKNOWN;
            long_language = Some(lower);
        } else {
            return Err(vm.range_error(&format!("invalid language subtag: {language}")));
        }
    }
    let script = get_string_option(vm, options, "script", &[])?;
    if let Some(script) = &script {
        match Script::try_from_str(script) {
            Ok(parsed) if tag::is_script_subtag(script) => locale.id.script = Some(parsed),
            _ => return Err(vm.range_error(&format!("invalid script subtag: {script}"))),
        }
    }
    let region = get_string_option(vm, options, "region", &[])?;
    if let Some(region) = &region {
        match Region::try_from_str(region) {
            Ok(parsed) if tag::is_region_subtag(region) => locale.id.region = Some(parsed),
            _ => return Err(vm.range_error(&format!("invalid region subtag: {region}"))),
        }
    }
    let variants = get_string_option(vm, options, "variants", &[])?;
    if let Some(variants) = &variants {
        let mut parsed: Vec<Variant> = Vec::new();
        for part in variants.split('-') {
            match Variant::try_from_str(part) {
                Ok(variant) if tag::is_variant_subtag(part) && !parsed.contains(&variant) => {
                    parsed.push(variant);
                }
                _ => return Err(vm.range_error(&format!("invalid variants: {variants}"))),
            }
        }
        parsed.sort();
        locale.id.variants = Variants::from_vec_unchecked(parsed);
    }
    // The updated identifier is canonicalized again (alias replacement can
    // depend on the new subtag combination).
    let Some(canonical) = tag::canonicalize(&serialize(&locale, long_language.as_deref())) else {
        return Err(vm.range_error("options produce an invalid language tag"));
    };
    let mut locale = canonical.locale;
    let long_language = canonical.long_language;

    // Steps 13–29: the `-u-` keyword options, in specified property order.
    let mut keywords: Vec<(icu_locale::extensions::unicode::Key, String)> = Vec::new();
    for (property, key) in [("calendar", tag::KEY_CA), ("collation", tag::KEY_CO)] {
        if let Some(value) = get_string_option(vm, options, property, &[])? {
            if !tag::is_unicode_type(&value) {
                return Err(vm.range_error(&format!("invalid {property}: {value}")));
            }
            keywords.push((key, value));
        }
    }
    if let Some(value) = get_string_option(vm, options, "firstDayOfWeek", &[])? {
        // Spec: Intl Locale Info §1.1.1 WeekdayToUValue.
        let value = match value.as_str() {
            "0" | "7" => "sun",
            "1" => "mon",
            "2" => "tue",
            "3" => "wed",
            "4" => "thu",
            "5" => "fri",
            "6" => "sat",
            other => other,
        }
        .to_owned();
        if !tag::is_unicode_type(&value) {
            return Err(vm.range_error(&format!("invalid firstDayOfWeek: {value}")));
        }
        keywords.push((tag::KEY_FW, value));
    }
    if let Some(value) = get_string_option(vm, options, "hourCycle", &["h11", "h12", "h23", "h24"])?
    {
        keywords.push((tag::KEY_HC, value));
    }
    if let Some(value) = get_string_option(vm, options, "caseFirst", &["upper", "lower", "false"])?
    {
        keywords.push((tag::KEY_KF, value));
    }
    if let Some(value) = get_bool_option(vm, options, "numeric")? {
        keywords.push((tag::KEY_KN, value.to_string()));
    }
    if let Some(value) = get_string_option(vm, options, "numberingSystem", &[])? {
        if !tag::is_unicode_type(&value) {
            return Err(vm.range_error(&format!("invalid numberingSystem: {value}")));
        }
        keywords.push((tag::KEY_NU, value));
    }
    // Spec: §15.1.3 MakeLocaleRecord — option values replace keyword values.
    for (key, value) in keywords {
        let canonical = tag::canonical_keyword_value(key.as_str(), &value.to_ascii_lowercase());
        tag::set_keyword(&mut locale, key, Some(&canonical));
    }
    let mut slots = Slots::new();
    slots.insert(
        "locale".to_owned(),
        serialize(&locale, long_language.as_deref()),
    );
    set_slots(vm, object, &slots)?;
    Ok(object)
}
