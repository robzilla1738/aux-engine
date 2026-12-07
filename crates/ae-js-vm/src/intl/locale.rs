//! `Intl.Locale` — ECMA-402 §15 (Locale Objects).

use ae_gc::{Gc, GcError};
use icu_locale::subtags::{Language, Region, Script, Variant, Variants};
use icu_locale::{Locale, LocaleExpander};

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

/// Installs `Intl.Locale` (ECMA-402 §15.2–§15.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (_, proto) = boot.service(intl, "Locale", 1, N_CTOR)?;
    boot.tag(proto, "Intl.Locale")?;
    boot.method(proto, "maximize", 0, N_MAXIMIZE)?;
    boot.method(proto, "minimize", 0, N_MINIMIZE)?;
    boot.method(proto, "toString", 0, N_TO_STRING)?;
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

pub(super) fn call<'gc>(vm: &mut Interp<'gc>, id: u32, c: &Call<'_, 'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if id == N_CTOR {
        return construct(vm, c);
    }
    let slots = require_slots(vm, c.this, SVC_LOCALE, "Intl.Locale.prototype method")?;
    let text = slot(&slots, "locale");
    let Ok(locale) = text.parse::<Locale>() else {
        return Err(crate::exec::host("Intl.Locale holds a non-canonical tag"));
    };
    let keyword = |vm: &mut Interp<'gc>, key| match tag::keyword(&locale, key) {
        Some(value) => vm.new_string(&value),
        None => Ok(Val::undef()),
    };
    match id {
        // Spec: ECMA-402 §15.3.3 Intl.Locale.prototype.maximize (UTS #35
        // "Add Likely Subtags") and §15.3.4 minimize ("Remove Likely Subtags").
        N_MAXIMIZE | N_MINIMIZE => {
            let expander = LocaleExpander::new_extended();
            let mut updated = locale.clone();
            if id == N_MAXIMIZE {
                expander.maximize(&mut updated.id);
            } else {
                expander.minimize(&mut updated.id);
            }
            let proto = super::intrinsic(vm, c.callee, "Locale.prototype")?;
            let Some(proto_cell) = proto.cell() else {
                return Err(crate::exec::host("Intl.Locale prototype intrinsic is missing"));
            };
            let cell = vm.alloc_with(|token| {
                let mut cell = JsCell::blank(crate::cell::KIND_INTL);
                cell.proto = token.field(proto_cell);
                cell.primitive_id = SVC_LOCALE;
                cell
            })?;
            let object = Val::from_cell(cell);
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), updated.to_string());
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_TO_STRING => vm.new_string(text),
        N_GET_BASE_NAME => vm.new_string(&tag::base_name(&locale)),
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
        N_GET_LANGUAGE => vm.new_string(locale.id.language.as_str()),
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
        _ => Err(crate::exec::host(format!("unknown Intl.Locale native {id}"))),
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
    let Some(mut locale) = tag::canonicalize(&text) else {
        return Err(vm.range_error(&format!("invalid language tag: {text}")));
    };

    // Spec: §15.1.2 UpdateLanguageId.
    let language = get_string_option(vm, options, "language", &[])?;
    if let Some(language) = &language {
        match Language::try_from_str(language) {
            Ok(parsed) if tag::is_language_subtag(language) => locale.id.language = parsed,
            _ => return Err(vm.range_error(&format!("invalid language subtag: {language}"))),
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
    let Some(mut locale) = tag::canonicalize(&locale.to_string()) else {
        return Err(vm.range_error("options produce an invalid language tag"));
    };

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
    if let Some(value) = get_string_option(vm, options, "hourCycle", &["h11", "h12", "h23", "h24"])? {
        keywords.push((tag::KEY_HC, value));
    }
    if let Some(value) = get_string_option(vm, options, "caseFirst", &["upper", "lower", "false"])? {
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
    slots.insert("locale".to_owned(), locale.to_string());
    set_slots(vm, object, &slots)?;
    Ok(object)
}
