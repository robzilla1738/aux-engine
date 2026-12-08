//! `Intl.ListFormat` — ECMA-402 §14 (ListFormat Objects), backed by the
//! CLDR list patterns in `icu_list`.

use ae_gc::{Gc, GcError};
use icu_list::ListFormatter;
use icu_list::options::{ListFormatterOptions, ListLength};
use icu_locale::Locale;

use super::{
    Boot, Call, FPart, N_INTL_BASE, Slots, canonicalize_locale_list, create_instance,
    get_locale_matcher, get_options_object, get_string_option, parts_array, parts_text,
    require_slots, resolve_locale, set_slots, set_string, slot, supported_locales_of, write_parts,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

pub(crate) const SVC_LIST_FORMAT: u32 = 5;
const N_BASE: u32 = N_INTL_BASE + 500;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_FORMAT: u32 = N_BASE + 2;
const N_FORMAT_TO_PARTS: u32 = N_BASE + 3;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 4;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.ListFormat` (ECMA-402 §14.2–§14.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "ListFormat", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.ListFormat")?;
    boot.method(proto, "format", 1, N_FORMAT)?;
    boot.method(proto, "formatToParts", 1, N_FORMAT_TO_PARTS)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

/// Spec: ECMA-402 §14.5.2 FormatList / §14.5.1 CreatePartsFromList over
/// the CLDR pattern of the given locale, type and style.
pub(crate) fn format_list(
    locale: &str,
    kind: &str,
    style: &str,
    items: &[String],
) -> Result<Vec<FPart>, String> {
    let locale = locale.parse::<Locale>().unwrap_or(Locale::UNKNOWN);
    let options = ListFormatterOptions::default().with_length(match style {
        "short" => ListLength::Short,
        "narrow" => ListLength::Narrow,
        _ => ListLength::Wide,
    });
    let prefs = (&locale).into();
    let formatter = match kind {
        "disjunction" => ListFormatter::try_new_or(prefs, options),
        "unit" => ListFormatter::try_new_unit(prefs, options),
        _ => ListFormatter::try_new_and(prefs, options),
    };
    let formatter =
        formatter.map_err(|error| format!("list pattern data is unavailable: {error}"))?;
    let (text, mut spans) = write_parts(&formatter.format(items.iter().map(String::as_str)));
    spans.sort_unstable_by_key(|(start, _, _)| *start);
    Ok(spans
        .into_iter()
        .filter(|(start, end, _)| end > start)
        .map(|(start, end, name)| {
            FPart::new(
                if name == "element" {
                    "element"
                } else {
                    "literal"
                },
                &text[start..end],
            )
        })
        .collect())
}

/// Spec: ECMA-402 §14.5.3 StringListFromIterable.
fn string_list<'gc>(vm: &mut Interp<'gc>, iterable: Val<'gc>) -> Result<Vec<String>, Fail<'gc>> {
    let mut list = Vec::new();
    if vm.is_undefined(iterable) {
        return Ok(list);
    }
    let iterator = vm.get_iterator(iterable)?;
    let next = vm.iter_next_method(iterator)?;
    while let Some(value) = vm.iter_step_with(iterator, next)? {
        if !vm.is_string(value)? {
            let error = vm.type_error("Intl.ListFormat elements must be strings");
            // Spec: ECMA-262 §7.4.11 IteratorClose — a throw completion
            // survives whatever the closing sequence itself does.
            let _ = vm.iter_close(iterator);
            return Err(error);
        }
        list.push(vm.to_string(value)?);
    }
    Ok(list)
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §14.1.1 Intl.ListFormat ( [ locales [ , options ] ] ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.ListFormat constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_LIST_FORMAT, "ListFormat")?;
            let requested = canonicalize_locale_list(vm, c.arg(0))?;
            let options = get_options_object(vm, c.arg(1))?;
            get_locale_matcher(vm, options)?;
            let resolved = resolve_locale(&requested, &[], &[], &|_, _| Vec::new());
            let kind =
                get_string_option(vm, options, "type", &["conjunction", "disjunction", "unit"])?
                    .unwrap_or_else(|| "conjunction".to_owned());
            let style = get_string_option(vm, options, "style", &["long", "short", "narrow"])?
                .unwrap_or_else(|| "long".to_owned());
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), resolved.locale);
            slots.insert("dataLocale".to_owned(), resolved.data_locale);
            slots.insert("type".to_owned(), kind);
            slots.insert("style".to_owned(), style);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §14.3.3 format and §14.3.4 formatToParts.
        N_FORMAT | N_FORMAT_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_LIST_FORMAT,
                "Intl.ListFormat.prototype.format",
            )?;
            let items = string_list(vm, c.arg(0))?;
            let parts = format_list(
                slot(&slots, "dataLocale"),
                slot(&slots, "type"),
                slot(&slots, "style"),
                &items,
            )
            .map_err(crate::exec::host)?;
            if id == N_FORMAT {
                vm.new_string(&parts_text(&parts))
            } else {
                parts_array(vm, &parts, None)
            }
        }
        // Spec: §14.3.5 Intl.ListFormat.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_LIST_FORMAT,
                "Intl.ListFormat.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            for name in ["locale", "type", "style"] {
                set_string(vm, object, name, slot(&slots, name))?;
            }
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.ListFormat native {id}"
        ))),
    }
}
