//! `Intl.DurationFormat` — ECMA-402 §13 (DurationFormat Objects). Unit
//! values format through `Intl.NumberFormat`, the pieces join through the
//! CLDR unit list patterns, and the digital separator is CLDR
//! `durationUnits` data from `icu_experimental`.

use ae_gc::{Gc, GcError};
use icu_experimental::duration::provider::UnitsDurationDigitalV1;
use icu_locale::Locale;
use icu_provider::prelude::*;

use super::digits::Dec;
use super::list::format_list;
use super::number::{self, Formatter, Numeric, numbering_system_data, numbering_system_option};
use super::{
    Boot, Call, FPart, N_INTL_BASE, Slots, canonicalize_locale_list, create_instance,
    get_locale_matcher, get_number_option, get_options_object, get_string_option, parts_array,
    parts_text, require_slots, resolve_locale, set_slots, set_string, slot, supported_locales_of,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val, host};

pub(crate) const SVC_DURATION_FORMAT: u32 = 10;
const N_BASE: u32 = N_INTL_BASE + 1000;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_FORMAT: u32 = N_BASE + 2;
const N_FORMAT_TO_PARTS: u32 = N_BASE + 3;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 4;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.DurationFormat` (ECMA-402 §13.2–§13.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "DurationFormat", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.DurationFormat")?;
    boot.method(proto, "format", 1, N_FORMAT)?;
    boot.method(proto, "formatToParts", 1, N_FORMAT_TO_PARTS)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

/// One row of ECMA-402 Table 20 (Components of Duration Instances): the
/// plural unit name, its `NumberFormat` unit, whether the numeric styles
/// are permitted, and the style a "digital" formatter gives it.
struct Unit {
    name: &'static str,
    display: &'static str,
    singular: &'static str,
    digital: &'static str,
}

const UNITS: [Unit; 10] = [
    Unit {
        name: "years",
        display: "yearsDisplay",
        singular: "year",
        digital: "short",
    },
    Unit {
        name: "months",
        display: "monthsDisplay",
        singular: "month",
        digital: "short",
    },
    Unit {
        name: "weeks",
        display: "weeksDisplay",
        singular: "week",
        digital: "short",
    },
    Unit {
        name: "days",
        display: "daysDisplay",
        singular: "day",
        digital: "short",
    },
    Unit {
        name: "hours",
        display: "hoursDisplay",
        singular: "hour",
        digital: "numeric",
    },
    Unit {
        name: "minutes",
        display: "minutesDisplay",
        singular: "minute",
        digital: "numeric",
    },
    Unit {
        name: "seconds",
        display: "secondsDisplay",
        singular: "second",
        digital: "numeric",
    },
    Unit {
        name: "milliseconds",
        display: "millisecondsDisplay",
        singular: "millisecond",
        digital: "numeric",
    },
    Unit {
        name: "microseconds",
        display: "microsecondsDisplay",
        singular: "microsecond",
        digital: "numeric",
    },
    Unit {
        name: "nanoseconds",
        display: "nanosecondsDisplay",
        singular: "nanosecond",
        digital: "numeric",
    },
];

const HOURS: usize = 4;
const MINUTES: usize = 5;
const SECONDS: usize = 6;
const MILLISECONDS: usize = 7;

/// The values `GetOption` accepts for the style of the unit at `index`.
fn unit_styles(index: usize) -> &'static [&'static str] {
    match index {
        0..HOURS => &["long", "short", "narrow"],
        HOURS..MILLISECONDS => &["long", "short", "narrow", "numeric", "2-digit"],
        _ => &["long", "short", "narrow", "numeric"],
    }
}

/// Spec: ECMA-402 §13.5.6 GetDurationUnitOptions, including §13.5.5
/// ValidateDurationUnitStyle. Returns `(style, display)`.
fn unit_options<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    index: usize,
    base_style: &str,
    previous: &str,
) -> Result<(String, String), Fail<'gc>> {
    let unit = &UNITS[index];
    let mut display_default = "always";
    let mut style = match get_string_option(vm, options, unit.name, unit_styles(index))? {
        Some(style) => style,
        None if base_style == "digital" => {
            if !(HOURS..=SECONDS).contains(&index) {
                display_default = "auto";
            }
            unit.digital.to_owned()
        }
        None if matches!(previous, "fractional" | "numeric" | "2-digit") => {
            if index != MINUTES && index != SECONDS {
                display_default = "auto";
            }
            "numeric".to_owned()
        }
        None => {
            display_default = "auto";
            base_style.to_owned()
        }
    };
    if style == "numeric" && index >= MILLISECONDS {
        "fractional".clone_into(&mut style);
        display_default = "auto";
    }
    let display = get_string_option(vm, options, unit.display, &["auto", "always"])?
        .unwrap_or_else(|| display_default.to_owned());
    // ValidateDurationUnitStyle.
    if display == "always" && style == "fractional" {
        return Err(vm.range_error(&format!(
            "{} cannot always display in a fractional style",
            unit.name
        )));
    }
    if previous == "fractional" && style != "fractional" {
        return Err(vm.range_error(&format!(
            "{} must be numeric after a fractional unit",
            unit.name
        )));
    }
    if matches!(previous, "numeric" | "2-digit")
        && !matches!(style.as_str(), "fractional" | "numeric" | "2-digit")
    {
        return Err(vm.range_error(&format!(
            "{} must be numeric after a numeric unit",
            unit.name
        )));
    }
    if (index == MINUTES || index == SECONDS) && matches!(previous, "numeric" | "2-digit") {
        "2-digit".clone_into(&mut style);
    }
    Ok((style, display))
}

/// A Duration Record (ECMA-402 §13.5.1) whose ten integral fields are in
/// Table 20 order.
struct Duration([f64; 10]);

impl Duration {
    /// Spec: ECMA-402 §13.5.2 DurationSign, as "is negative".
    fn negative(&self) -> bool {
        self.0.iter().any(|value| *value < 0.0)
    }

    /// The field at `index` as an exact integer.
    fn integer(&self, index: usize) -> i128 {
        // IsValidDuration bounds every field far inside the i128 range.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "validated integral and bounded"
        )]
        let value = self.0[index] as i128;
        value
    }
}

/// Spec: ECMA-402 §13.5.3 IsValidDuration.
fn is_valid_duration(fields: &[f64; 10]) -> bool {
    let positive = fields.iter().any(|value| *value > 0.0);
    let negative = fields.iter().any(|value| *value < 0.0);
    if (positive && negative) || fields.iter().any(|value| !value.is_finite()) {
        return false;
    }
    const TWO_32: f64 = 4_294_967_296.0;
    if fields[..3].iter().any(|value| value.abs() >= TWO_32) {
        return false;
    }
    // Every time field shares one sign, so a field that alone reaches 2^53
    // seconds already makes the total invalid; below that bound the exact
    // nanosecond total fits an i128.
    const LIMIT_NANOS: i128 = (1_i128 << 53) * 1_000_000_000;
    const NANOS_PER: [i128; 7] = [
        86_400_000_000_000,
        3_600_000_000_000,
        60_000_000_000,
        1_000_000_000,
        1_000_000,
        1_000,
        1,
    ];
    let mut total: i128 = 0;
    for (value, per) in fields[3..].iter().zip(NANOS_PER) {
        #[expect(clippy::cast_precision_loss, reason = "a conservative magnitude bound")]
        if value.abs() >= LIMIT_NANOS as f64 / per as f64 * 2.0 {
            return false;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "integral and bounded above"
        )]
        let integer = *value as i128;
        total += integer.abs() * per;
    }
    total < LIMIT_NANOS
}

/// Spec: ECMA-402 §13.5.3 ToDurationRecord, with the Temporal integration of
/// the current draft: a `Temporal.Duration` is read through its internal
/// slots (never through the prototype getters), a String is parsed as an ISO
/// 8601 duration, and any other object contributes its ten component
/// properties in alphabetical order.
fn to_duration_record<'gc>(vm: &mut Interp<'gc>, input: Val<'gc>) -> Result<Duration, Fail<'gc>> {
    let duration = crate::temporal::to_duration(vm, input)?;
    duration_record(vm, &duration)
}

/// The ECMA-402 record of a `Temporal.Duration`, re-checked against the
/// format's bounds.
fn duration_record<'gc>(
    vm: &mut Interp<'gc>,
    duration: &temporal_rs::Duration,
) -> Result<Duration, Fail<'gc>> {
    // Every component is integral and within the Temporal bounds that
    // `is_valid_duration` re-checks against the ECMA-402 limits.
    #[expect(
        clippy::cast_precision_loss,
        reason = "components are bounded by IsValidDuration"
    )]
    let fields = [
        duration.years() as f64,
        duration.months() as f64,
        duration.weeks() as f64,
        duration.days() as f64,
        duration.hours() as f64,
        duration.minutes() as f64,
        duration.seconds() as f64,
        duration.milliseconds() as f64,
        duration.microseconds() as f64,
        duration.nanoseconds() as f64,
    ];
    if !is_valid_duration(&fields) {
        return Err(vm.range_error("invalid duration"));
    }
    Ok(Duration(fields))
}

/// An option value of an internally constructed `Intl.NumberFormat`.
enum Opt<'a> {
    Text(&'a str),
    Number(f64),
    Flag(bool),
}

/// `Construct(%Intl.NumberFormat%, « locale, nfOpts »)` where `nfOpts` is
/// `OrdinaryObjectCreate(null)` carrying `options`; yields the internal
/// slots of the formatter.
fn number_format<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    options: &[(&str, Opt<'_>)],
) -> Result<Slots, Fail<'gc>> {
    let bag = vm.new_object()?;
    vm.set_prototype(bag, Val::null(), true)?;
    let numbering_system = vm.new_string(slot(slots, "numberingSystem"))?;
    vm.create_data_str(bag, "numberingSystem", numbering_system)?;
    for (name, option) in options {
        let value = match option {
            Opt::Text(text) => vm.new_string(text)?,
            Opt::Number(number) => Val::number(*number),
            Opt::Flag(flag) => Val::bool(*flag),
        };
        vm.create_data_str(bag, name, value)?;
    }
    let locale = vm.new_string(slot(slots, "locale"))?;
    number::initialize(vm, locale, bag)
}

/// `value / 10^scale` as an Intl mathematical value; a zero is negative
/// when `negative_zero` is set.
fn numeric(value: i128, scale: usize, negative_zero: bool) -> Numeric {
    if value == 0 {
        return Numeric::Finite(Dec::zero(negative_zero));
    }
    let digits = format!("{:0>width$}", value.unsigned_abs(), width = scale + 1);
    let (integer, fraction) = digits.split_at(digits.len() - scale);
    let sign = if value < 0 { "-" } else { "" };
    let text = if scale == 0 {
        format!("{sign}{integer}")
    } else {
        format!("{sign}{integer}.{fraction}")
    };
    Dec::parse(&text).map_or(Numeric::NaN, Numeric::Finite)
}

/// The value of the unit at `index` with every following "fractional"
/// sub-second unit folded in (ECMA-402 §13.5.8 ComputeFractionalDigits),
/// as `(value, scale)` meaning `value / 10^scale`.
fn with_fraction(slots: &Slots, duration: &Duration, index: usize) -> (i128, usize) {
    let mut value = duration.integer(index);
    let mut scale = 0;
    for next in index.max(SECONDS) + 1..UNITS.len() {
        if slot(slots, UNITS[next].name) != "fractional" {
            break;
        }
        value = value * 1000 + duration.integer(next);
        scale += 3;
    }
    (value, scale)
}

/// The fraction-digit and rounding options shared by every value that
/// carries fractional sub-second units.
fn fraction_options(slots: &Slots) -> [(&'static str, Opt<'static>); 3] {
    let (minimum, maximum) = match slots
        .get("fractionalDigits")
        .and_then(|digits| digits.parse::<f64>().ok())
    {
        Some(digits) => (digits, digits),
        None => (0.0, 9.0),
    };
    [
        ("minimumFractionDigits", Opt::Number(minimum)),
        ("maximumFractionDigits", Opt::Number(maximum)),
        ("roundingMode", Opt::Text("trunc")),
    ]
}

/// The CLDR digital-duration separator (`durationUnits` `hms` pattern) of
/// the formatter's locale.
fn digital_separator(slots: &Slots) -> Result<String, String> {
    let locale = slot(slots, "dataLocale")
        .parse::<Locale>()
        .map_err(|error| error.to_string())?;
    let data_locale = UnitsDurationDigitalV1::make_locale((&locale).into());
    let response: DataResponse<UnitsDurationDigitalV1> = icu_experimental::provider::Baked
        .load(DataRequest {
            id: DataIdentifierBorrowed::for_locale(&data_locale),
            ..Default::default()
        })
        .map_err(|error| format!("digital duration data is unavailable: {error}"))?;
    Ok(response.payload.get().separator.to_string())
}

fn tagged(parts: Vec<FPart>, unit: &'static str) -> Vec<FPart> {
    parts
        .into_iter()
        .map(|mut part| {
            part.unit = Some(unit);
            part
        })
        .collect()
}

/// Spec: ECMA-402 §13.5.13 FormatNumericUnits with §13.5.10–§13.5.12
/// FormatNumericHours / Minutes / Seconds. `first` is the index of the
/// first numeric unit; `sign_displayed` is whether the sign is still owed.
fn format_numeric_units<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    duration: &Duration,
    first: usize,
    mut sign_displayed: bool,
) -> Result<Vec<FPart>, Fail<'gc>> {
    let always = |index: usize| slot(slots, UNITS[index].display) == "always";
    let hours = duration.integer(HOURS);
    let minutes = duration.integer(MINUTES);
    let (seconds, seconds_scale) = with_fraction(slots, duration, SECONDS);
    let hours_formatted = first == HOURS && (hours != 0 || always(HOURS));
    let seconds_formatted = seconds != 0 || always(SECONDS);
    let minutes_formatted = first <= MINUTES
        && ((hours_formatted && seconds_formatted) || minutes != 0 || always(MINUTES));
    let negative = duration.negative();
    let mut out = Vec::new();
    let mut separator = None;
    let mut emit = |vm: &mut Interp<'gc>,
                    index: usize,
                    value: Numeric,
                    extra: &[(&'static str, Opt<'static>)],
                    out: &mut Vec<FPart>,
                    sign_displayed: bool,
                    separated: bool|
     -> Result<(), Fail<'gc>> {
        if separated {
            if separator.is_none() {
                separator = Some(digital_separator(slots).map_err(host)?);
            }
            out.push(FPart::new("literal", separator.clone().unwrap_or_default()));
        }
        let mut options = vec![("useGrouping", Opt::Flag(false))];
        if slot(slots, UNITS[index].name) == "2-digit" {
            options.push(("minimumIntegerDigits", Opt::Number(2.0)));
        }
        if !sign_displayed {
            options.push(("signDisplay", Opt::Text("never")));
        }
        for (name, option) in extra {
            options.push((
                name,
                match option {
                    Opt::Text(text) => Opt::Text(text),
                    Opt::Number(number) => Opt::Number(*number),
                    Opt::Flag(flag) => Opt::Flag(*flag),
                },
            ));
        }
        let number_slots = number_format(vm, slots, &options)?;
        out.extend(tagged(
            Formatter::new(&number_slots).format(&value),
            UNITS[index].singular,
        ));
        Ok(())
    };
    if hours_formatted {
        emit(
            vm,
            HOURS,
            numeric(hours, 0, sign_displayed && negative),
            &[],
            &mut out,
            sign_displayed,
            false,
        )?;
        sign_displayed = false;
    }
    if minutes_formatted {
        let value = numeric(minutes, 0, sign_displayed && negative);
        emit(
            vm,
            MINUTES,
            value,
            &[],
            &mut out,
            sign_displayed,
            hours_formatted,
        )?;
        sign_displayed = false;
    }
    if seconds_formatted {
        let value = numeric(seconds, seconds_scale, false);
        emit(
            vm,
            SECONDS,
            value,
            &fraction_options(slots),
            &mut out,
            sign_displayed,
            minutes_formatted,
        )?;
    }
    Ok(out)
}

/// Spec: ECMA-402 §13.5.15 PartitionDurationFormatPattern, ending with
/// §13.5.14 ListFormatParts.
fn partition<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    duration: &Duration,
) -> Result<Vec<FPart>, Fail<'gc>> {
    let mut groups: Vec<Vec<FPart>> = Vec::new();
    let mut sign_displayed = true;
    let negative = duration.negative();
    for (index, unit) in UNITS.iter().enumerate() {
        let style = slot(slots, unit.name);
        if matches!(style, "numeric" | "2-digit") {
            let parts = format_numeric_units(vm, slots, duration, index, sign_displayed)?;
            if !parts.is_empty() {
                groups.push(parts);
            }
            break;
        }
        // NextUnitFractional: this unit absorbs the fractional units after it.
        let fractional = index >= SECONDS
            && UNITS
                .get(index + 1)
                .is_some_and(|next| slot(slots, next.name) == "fractional");
        let (value, scale) = if fractional {
            with_fraction(slots, duration, index)
        } else {
            (duration.integer(index), 0)
        };
        if value != 0 || slot(slots, unit.display) != "auto" {
            let mut options = vec![
                ("style", Opt::Text("unit")),
                ("unit", Opt::Text(unit.singular)),
                ("unitDisplay", Opt::Text(style)),
            ];
            if fractional {
                options.extend(fraction_options(slots));
            }
            let negative_zero = sign_displayed && negative;
            if sign_displayed {
                sign_displayed = false;
            } else {
                options.push(("signDisplay", Opt::Text("never")));
            }
            let number_slots = number_format(vm, slots, &options)?;
            let parts = Formatter::new(&number_slots).format(&numeric(value, scale, negative_zero));
            groups.push(tagged(parts, unit.singular));
        }
        if fractional {
            break;
        }
    }
    // ListFormatParts: a "unit" list whose elements are the groups.
    let list_style = match slot(slots, "style") {
        "digital" => "short",
        style => style,
    };
    let strings: Vec<String> = groups.iter().map(|group| parts_text(group)).collect();
    let list =
        format_list(slot(slots, "dataLocale"), "unit", list_style, &strings).map_err(host)?;
    let mut groups = groups.into_iter();
    let mut out = Vec::new();
    for part in list {
        if part.kind == "element" {
            out.extend(
                groups
                    .next()
                    .ok_or_else(|| host("list pattern produced an extra element"))?,
            );
        } else {
            out.push(part);
        }
    }
    Ok(out)
}

/// Spec: ECMA-402 §13.1.2 InitializeDurationFormat (the object is allocated
/// by the caller).
fn initialize<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Slots, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales)?;
    let options = get_options_object(vm, options)?;
    get_locale_matcher(vm, options)?;
    let numbering_system = numbering_system_option(vm, options)?;
    let resolved = resolve_locale(
        &requested,
        &[("nu", numbering_system)],
        &["nu"],
        &|_, locale| numbering_system_data(locale),
    );
    let style = get_string_option(
        vm,
        options,
        "style",
        &["long", "short", "narrow", "digital"],
    )?
    .unwrap_or_else(|| "short".to_owned());
    let mut slots = Slots::new();
    slots.insert(
        "numberingSystem".to_owned(),
        resolved.value("nu").unwrap_or("latn").to_owned(),
    );
    slots.insert("locale".to_owned(), resolved.locale);
    slots.insert("dataLocale".to_owned(), resolved.data_locale);
    let mut previous = String::new();
    for (index, unit) in UNITS.iter().enumerate() {
        let (unit_style, display) = unit_options(vm, options, index, &style, &previous)?;
        if (HOURS..UNITS.len() - 1).contains(&index) {
            previous.clone_from(&unit_style);
        }
        slots.insert(unit.name.to_owned(), unit_style);
        slots.insert(unit.display.to_owned(), display);
    }
    slots.insert("style".to_owned(), style);
    if let Some(digits) = get_number_option(vm, options, "fractionalDigits", 0.0, 9.0, None)? {
        slots.insert("fractionalDigits".to_owned(), digits.to_string());
    }
    Ok(slots)
}

/// Spec: `Temporal.Duration.prototype.toLocaleString` (ECMA-402 Temporal
/// integration): the value formats as an `Intl.DurationFormat` of the given
/// locale and options, over its own record.
pub(super) fn duration_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    duration: &temporal_rs::Duration,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slots = initialize(vm, locales, options)?;
    let record = duration_record(vm, duration)?;
    let parts = partition(vm, &slots, &record)?;
    vm.new_string(&parts_text(&parts))
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §13.1.1 Intl.DurationFormat ( [ locales [ , options ] ] ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.DurationFormat constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_DURATION_FORMAT, "DurationFormat")?;
            let slots = initialize(vm, c.arg(0), c.arg(1))?;
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §13.3.3 format and §13.3.4 formatToParts.
        N_FORMAT | N_FORMAT_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DURATION_FORMAT,
                "Intl.DurationFormat.prototype.format",
            )?;
            let duration = to_duration_record(vm, c.arg(0))?;
            let parts = partition(vm, &slots, &duration)?;
            if id == N_FORMAT {
                vm.new_string(&parts_text(&parts))
            } else {
                parts_array(vm, &parts, None)
            }
        }
        // Spec: §13.3.5 Intl.DurationFormat.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DURATION_FORMAT,
                "Intl.DurationFormat.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            for name in ["locale", "numberingSystem", "style"] {
                set_string(vm, object, name, slot(&slots, name))?;
            }
            for unit in &UNITS {
                // The internal "fractional" style is reported as "numeric".
                let style = match slot(&slots, unit.name) {
                    "fractional" => "numeric",
                    style => style,
                };
                set_string(vm, object, unit.name, style)?;
                set_string(vm, object, unit.display, slot(&slots, unit.display))?;
            }
            if let Some(digits) = slots
                .get("fractionalDigits")
                .and_then(|digits| digits.parse::<f64>().ok())
            {
                vm.create_data_str(object, "fractionalDigits", Val::number(digits))?;
            }
            Ok(object)
        }
        _ => Err(host(format!("unknown Intl.DurationFormat native {id}"))),
    }
}
