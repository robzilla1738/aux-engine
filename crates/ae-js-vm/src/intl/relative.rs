//! `Intl.RelativeTimeFormat` — ECMA-402 §18 (RelativeTimeFormat Objects),
//! backed by the CLDR relative-time patterns in `icu_experimental`.

use std::fmt::Write as _;

use ae_gc::{Gc, GcError};
use icu_experimental::relativetime::provider::{self as rt, RelativeTimePatternData};
use icu_locale::Locale;
use icu_plurals::PluralRules;
use icu_provider::prelude::*;
use writeable::{Part, PartsWrite, Writeable};

use super::number::{self, Formatter, Numeric, numbering_system_data, numbering_system_option};
use super::{
    Boot, Call, FPart, N_INTL_BASE, Slots, canonicalize_locale_list, coerce_options_to_object,
    create_instance, get_locale_matcher, get_string_option, parts_array, parts_text, plural,
    require_slots, resolve_locale, set_slots, set_string, slot, supported_locales_of, write_parts,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

pub(crate) const SVC_RELATIVE_TIME_FORMAT: u32 = 7;
const N_BASE: u32 = N_INTL_BASE + 700;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_FORMAT: u32 = N_BASE + 2;
const N_FORMAT_TO_PARTS: u32 = N_BASE + 3;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 4;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.RelativeTimeFormat` (ECMA-402 §18.2–§18.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "RelativeTimeFormat", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.RelativeTimeFormat")?;
    boot.method(proto, "format", 2, N_FORMAT)?;
    boot.method(proto, "formatToParts", 2, N_FORMAT_TO_PARTS)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

/// Spec: ECMA-402 §18.5.1 SingularRelativeTimeUnit.
pub(crate) fn singular_unit(unit: &str) -> Option<&'static str> {
    Some(match unit {
        "second" | "seconds" => "second",
        "minute" | "minutes" => "minute",
        "hour" | "hours" => "hour",
        "day" | "days" => "day",
        "week" | "weeks" => "week",
        "month" | "months" => "month",
        "quarter" | "quarters" => "quarter",
        "year" | "years" => "year",
        _ => return None,
    })
}

type Payload = DataPayload<icu_provider::marker::ErasedMarker<RelativeTimePatternData<'static>>>;

fn load<M>(locale: &Locale) -> Option<Payload>
where
    M: DataMarker<DataStruct = RelativeTimePatternData<'static>>,
    icu_experimental::provider::Baked: DataProvider<M>,
{
    let data_locale = M::make_locale(locale.into());
    let response: DataResponse<M> = icu_experimental::provider::Baked
        .load(DataRequest {
            id: DataIdentifierBorrowed::for_locale(&data_locale),
            ..Default::default()
        })
        .ok()?;
    Some(response.payload.cast())
}

/// The CLDR `fields/<unit>[-short|-narrow]` relative-time data of `locale`.
fn patterns(locale: &Locale, unit: &str, style: &str) -> Option<Payload> {
    match (unit, style) {
        ("second", "long") => load::<rt::DatetimeRelativeSecondLongV1>(locale),
        ("second", "short") => load::<rt::DatetimeRelativeSecondShortV1>(locale),
        ("second", _) => load::<rt::DatetimeRelativeSecondNarrowV1>(locale),
        ("minute", "long") => load::<rt::DatetimeRelativeMinuteLongV1>(locale),
        ("minute", "short") => load::<rt::DatetimeRelativeMinuteShortV1>(locale),
        ("minute", _) => load::<rt::DatetimeRelativeMinuteNarrowV1>(locale),
        ("hour", "long") => load::<rt::DatetimeRelativeHourLongV1>(locale),
        ("hour", "short") => load::<rt::DatetimeRelativeHourShortV1>(locale),
        ("hour", _) => load::<rt::DatetimeRelativeHourNarrowV1>(locale),
        ("day", "long") => load::<rt::DatetimeRelativeDayLongV1>(locale),
        ("day", "short") => load::<rt::DatetimeRelativeDayShortV1>(locale),
        ("day", _) => load::<rt::DatetimeRelativeDayNarrowV1>(locale),
        ("week", "long") => load::<rt::DatetimeRelativeWeekLongV1>(locale),
        ("week", "short") => load::<rt::DatetimeRelativeWeekShortV1>(locale),
        ("week", _) => load::<rt::DatetimeRelativeWeekNarrowV1>(locale),
        ("month", "long") => load::<rt::DatetimeRelativeMonthLongV1>(locale),
        ("month", "short") => load::<rt::DatetimeRelativeMonthShortV1>(locale),
        ("month", _) => load::<rt::DatetimeRelativeMonthNarrowV1>(locale),
        ("quarter", "long") => load::<rt::DatetimeRelativeQuarterLongV1>(locale),
        ("quarter", "short") => load::<rt::DatetimeRelativeQuarterShortV1>(locale),
        ("quarter", _) => load::<rt::DatetimeRelativeQuarterNarrowV1>(locale),
        ("year", "long") => load::<rt::DatetimeRelativeYearLongV1>(locale),
        ("year", "short") => load::<rt::DatetimeRelativeYearShortV1>(locale),
        ("year", _) => load::<rt::DatetimeRelativeYearNarrowV1>(locale),
        _ => None,
    }
}

/// Marks where the formatted number goes when a pattern is interpolated.
struct NumberSlot;

const NUMBER_SLOT: Part = Part {
    category: "relativetime",
    value: "number",
};

impl Writeable for NumberSlot {
    fn write_to_parts<S: PartsWrite + ?Sized>(&self, sink: &mut S) -> std::fmt::Result {
        sink.with_part(NUMBER_SLOT, |inner| inner.write_char('0'))
    }
}

/// Spec: ECMA-402 §18.5.2 PartitionRelativeTimePattern. `number_slots` are
/// the internal slots of the `[[NumberFormat]]` of the formatter.
pub(crate) fn partition(
    slots: &Slots,
    number_slots: &Slots,
    value: f64,
    unit: &str,
) -> Result<Vec<FPart>, &'static str> {
    let locale = slot(slots, "dataLocale")
        .parse::<Locale>()
        .unwrap_or(Locale::UNKNOWN);
    let Some(payload) = patterns(&locale, unit, slot(slots, "style")) else {
        return Err("relative time data is unavailable");
    };
    let data = payload.get();
    let negative = value < 0.0 || (value == 0.0 && value.is_sign_negative());
    // Steps 10–11: with numeric "auto", an exact integer offset that has a
    // dedicated phrase ("yesterday") uses it.
    if slot(slots, "numeric") == "auto" && value.fract() == 0.0 && value.abs() <= 127.0 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "guarded to the i8 range above"
        )]
        let offset = value as i8;
        // ToString(-0) is "0", so negative zero also selects the phrase.
        if let Some(text) = data.get_relative(offset) {
            return Ok(vec![FPart::new("literal", text)]);
        }
    }
    let magnitude = value.abs();
    let Ok(rules) = PluralRules::try_new_cardinal((&locale).into()) else {
        return Err("plural rules data is unavailable");
    };
    let operand = plural::operand_decimal(number_slots, magnitude);
    let tense = if negative { &data.past } else { &data.future };
    let pattern = tense.get((&operand).into(), &rules);
    let (text, spans) = write_parts(&pattern.interpolate((NumberSlot,)));
    let number = Formatter::new(number_slots).format(&Numeric::from_f64(magnitude));
    let mut parts = Vec::new();
    match spans.iter().find(|(_, _, name)| *name == NUMBER_SLOT.value) {
        Some(&(start, end, _)) => {
            if start > 0 {
                parts.push(FPart::new("literal", &text[..start]));
            }
            parts.extend(number);
            if end < text.len() {
                parts.push(FPart::new("literal", &text[end..]));
            }
        }
        None => parts.push(FPart::new("literal", text)),
    }
    Ok(parts)
}

/// The `[[NumberFormat]]` slots: `Intl.NumberFormat(locale)` with the
/// resolved numbering system (ECMA-402 §18.1.1 steps 19–20).
pub(crate) fn number_slots<'gc>(vm: &mut Interp<'gc>, slots: &Slots) -> Result<Slots, Fail<'gc>> {
    let mut locale = slot(slots, "dataLocale")
        .parse::<Locale>()
        .unwrap_or(Locale::UNKNOWN);
    super::tag::set_keyword(
        &mut locale,
        super::tag::KEY_NU,
        Some(slot(slots, "numberingSystem")),
    );
    let tag = vm.new_string(&locale.to_string())?;
    number::initialize(vm, tag, Val::undef())
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §18.1.1 Intl.RelativeTimeFormat ( [ locales [ , options ] ] ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.RelativeTimeFormat constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_RELATIVE_TIME_FORMAT, "RelativeTimeFormat")?;
            let requested = canonicalize_locale_list(vm, c.arg(0))?;
            let options = coerce_options_to_object(vm, c.arg(1))?;
            get_locale_matcher(vm, options)?;
            let numbering_system = numbering_system_option(vm, options)?;
            let resolved = resolve_locale(
                &requested,
                &[("nu", numbering_system)],
                &["nu"],
                &|_, locale| numbering_system_data(locale),
            );
            let style = get_string_option(vm, options, "style", &["long", "short", "narrow"])?
                .unwrap_or_else(|| "long".to_owned());
            let numeric = get_string_option(vm, options, "numeric", &["always", "auto"])?
                .unwrap_or_else(|| "always".to_owned());
            let mut slots = Slots::new();
            slots.insert(
                "numberingSystem".to_owned(),
                resolved.value("nu").unwrap_or("latn").to_owned(),
            );
            slots.insert("locale".to_owned(), resolved.locale);
            slots.insert("dataLocale".to_owned(), resolved.data_locale);
            slots.insert("style".to_owned(), style);
            slots.insert("numeric".to_owned(), numeric);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §18.3.3 format and §18.3.4 formatToParts.
        N_FORMAT | N_FORMAT_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_RELATIVE_TIME_FORMAT,
                "Intl.RelativeTimeFormat.prototype.format",
            )?;
            let value = vm.to_number(c.arg(0))?;
            let unit = vm.to_string(c.arg(1))?;
            if !value.is_finite() {
                return Err(vm.range_error("relative time value must be finite"));
            }
            let Some(unit) = singular_unit(&unit) else {
                return Err(vm.range_error(&format!("invalid relative time unit: {unit}")));
            };
            let number_slots = number_slots(vm, &slots)?;
            let parts = partition(&slots, &number_slots, value, unit).map_err(crate::exec::host)?;
            if id == N_FORMAT {
                vm.new_string(&parts_text(&parts))
            } else {
                parts_array(vm, &parts, Some(unit))
            }
        }
        // Spec: §18.3.5 Intl.RelativeTimeFormat.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_RELATIVE_TIME_FORMAT,
                "Intl.RelativeTimeFormat.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            for name in ["locale", "style", "numeric", "numberingSystem"] {
                set_string(vm, object, name, slot(&slots, name))?;
            }
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.RelativeTimeFormat native {id}"
        ))),
    }
}
