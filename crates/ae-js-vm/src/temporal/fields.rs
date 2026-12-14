//! Scalar coercions and property-bag field readers (Temporal §12.2
//! `PrepareCalendarFields`, §13.33–§13.36 integer conversions, calendar and
//! time-zone identifier conversions).

use temporal_rs::fields::CalendarFields;
use temporal_rs::options::Overflow;
use temporal_rs::partial::PartialTime;
use temporal_rs::provider::COMPILED_TZ_PROVIDER;
use temporal_rs::{Calendar, MonthCode, TimeZone, TinyAsciiStr, UtcOffset};

use super::{TemporalSlot, ok, slot_of};
use crate::bigint::BigInt;
use crate::exec::{Fail, Hint, Interp, Val};

/// `ToIntegerWithTruncation` (Temporal §13.34): NaN and the infinities are
/// `RangeError`s.
pub(crate) fn integer_with_truncation<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<f64, Fail<'gc>> {
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return Err(vm.range_error("Temporal field must be a finite number"));
    }
    // `+ 0.0` normalizes a negative zero produced by truncation.
    Ok(number.trunc() + 0.0)
}

/// `ToPositiveIntegerWithTruncation` (Temporal §13.35).
pub(crate) fn positive_integer<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<f64, Fail<'gc>> {
    let integer = integer_with_truncation(vm, value)?;
    if integer <= 0.0 {
        return Err(vm.range_error("Temporal field must be a positive integer"));
    }
    Ok(integer)
}

/// `ToIntegerIfIntegral` (Temporal §13.36): a fractional or non-finite number
/// is a `RangeError`.
pub(crate) fn integer_if_integral<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<f64, Fail<'gc>> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.trunc() != number {
        return Err(vm.range_error("Temporal duration field must be an integer"));
    }
    Ok(number + 0.0)
}

/// Saturating conversions for property-bag fields. `constrain` clamps an
/// out-of-range field to the nearest valid value and `reject` throws for it,
/// and both outcomes are preserved when the integer is first clamped into the
/// machine type `temporal_rs` takes: the clamped value is still out of range
/// whenever the original was.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn saturate_u8(integer: f64) -> u8 {
    integer.clamp(0.0, f64::from(u8::MAX)) as u8
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn saturate_u16(integer: f64) -> u16 {
    integer.clamp(0.0, f64::from(u16::MAX)) as u16
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn saturate_i32(integer: f64) -> i32 {
    integer.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Saturates a calendar year. Years beyond the machine type are far outside
/// every representable date, but `PlainMonthDay` still consults the year's
/// leap status when applying `overflow` (Temporal §10.5.1), so the clamp
/// keeps the year's position in the 400-year Gregorian cycle.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn saturate_year(integer: f64) -> i32 {
    const CYCLE_ALIGNED_BOUND: i32 = 2_000_000_000;
    if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&integer) {
        return integer as i32;
    }
    let phase = integer.rem_euclid(400.0) as i32;
    if integer > 0.0 {
        CYCLE_ALIGNED_BOUND + phase
    } else {
        phase - CYCLE_ALIGNED_BOUND
    }
}

/// Exact conversions for constructor arguments, which are always validated
/// in `reject` mode: a value outside the machine type is outside every valid
/// field range, hence a `RangeError`.
pub(crate) fn exact_u8<'gc>(vm: &mut Interp<'gc>, integer: f64) -> Result<u8, Fail<'gc>> {
    if (0.0..=f64::from(u8::MAX)).contains(&integer) {
        Ok(saturate_u8(integer))
    } else {
        Err(vm.range_error("Temporal field is out of range"))
    }
}

pub(crate) fn exact_u16<'gc>(vm: &mut Interp<'gc>, integer: f64) -> Result<u16, Fail<'gc>> {
    if (0.0..=f64::from(u16::MAX)).contains(&integer) {
        Ok(saturate_u16(integer))
    } else {
        Err(vm.range_error("Temporal field is out of range"))
    }
}

pub(crate) fn exact_i32<'gc>(vm: &mut Interp<'gc>, integer: f64) -> Result<i32, Fail<'gc>> {
    if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&integer) {
        Ok(saturate_i32(integer))
    } else {
        Err(vm.range_error("Temporal field is out of range"))
    }
}

/// A BigInt as epoch nanoseconds. Anything beyond `i128` is far outside
/// `nsMinInstant..=nsMaxInstant` (Temporal §8.5.1), hence a `RangeError`.
pub(crate) fn bigint_to_i128<'gc>(vm: &mut Interp<'gc>, value: &BigInt) -> Result<i128, Fail<'gc>> {
    value
        .to_signed_decimal()
        .parse::<i128>()
        .map_err(|_| vm.range_error("epoch nanoseconds are out of range"))
}

/// Epoch nanoseconds as a BigInt value.
pub(crate) fn i128_to_bigint<'gc>(
    vm: &mut Interp<'gc>,
    value: i128,
) -> Result<Val<'gc>, Fail<'gc>> {
    match BigInt::parse_string(&value.to_string()) {
        Some(big) => Ok(vm.new_bigint(big)),
        None => Err(crate::exec::host(
            "i128 decimal text failed to parse as BigInt",
        )),
    }
}

/// The `[[Calendar]]` slot of a Temporal object that has one.
pub(crate) fn slot_calendar(slot: &TemporalSlot) -> Option<Calendar> {
    match slot {
        TemporalSlot::PlainDate(date) => Some(date.calendar().clone()),
        TemporalSlot::PlainDateTime(date_time) => Some(date_time.calendar().clone()),
        TemporalSlot::PlainYearMonth(year_month) => Some(year_month.calendar().clone()),
        TemporalSlot::PlainMonthDay(month_day) => Some(month_day.calendar().clone()),
        TemporalSlot::ZonedDateTime(zoned) => Some(zoned.calendar().clone()),
        TemporalSlot::Instant(_) | TemporalSlot::Duration(_) | TemporalSlot::PlainTime(_) => None,
    }
}

/// The calendar argument of a constructor: `undefined` is `"iso8601"`, a
/// non-String is a `TypeError`, and only a bare identifier is accepted
/// (`CanonicalizeCalendar`, Temporal §12.1.1).
pub(crate) fn calendar_from_identifier<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Calendar, Fail<'gc>> {
    if vm.is_undefined(value) {
        return Ok(Calendar::ISO);
    }
    let Some(text) = vm.primitive_string(value)? else {
        return Err(vm.type_error("calendar must be a string"));
    };
    canonicalize_calendar(vm, text.as_bytes())
}

/// `CanonicalizeCalendar` (Temporal §12.1.1): the ASCII-lowercased identifier
/// must be a member of `AvailableCalendars`. The Intl era and monthCode
/// proposal's `AvailableCalendars` excludes the bare `"islamic"` identifier
/// (and `"islamic-rgsa"`): both name a region-dependent Hijri variant that
/// only `Intl.DateTimeFormat` may resolve through its fallback. `temporal_rs`
/// already rejects `"islamic-rgsa"` but resolves `"islamic"` to the tabular
/// Friday-epoch calendar, so that identifier is rejected here.
pub(crate) fn canonicalize_calendar<'gc>(
    vm: &mut Interp<'gc>,
    identifier: &[u8],
) -> Result<Calendar, Fail<'gc>> {
    if identifier.eq_ignore_ascii_case(b"islamic") {
        return Err(vm.range_error("unknown calendar \"islamic\""));
    }
    let calendar = Calendar::try_from_utf8(identifier);
    ok(vm, calendar)
}

/// Applies the `AvailableCalendars` membership test of
/// [`canonicalize_calendar`] to the calendar annotation of an RFC 9557
/// string that `temporal_rs` is about to parse and canonicalize itself. A
/// string without a parsable annotation is left to the parser's own errors.
pub(crate) fn check_calendar_annotation<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
) -> Result<(), Fail<'gc>> {
    match temporal_rs::parsers::parse_allowed_calendar_formats(text.as_bytes()) {
        Some(annotation) if !annotation.is_empty() => {
            canonicalize_calendar(vm, annotation).map(|_| ())
        }
        _ => Ok(()),
    }
}

/// `ToTemporalCalendarIdentifier` (Temporal §12.1.4): a calendar-carrying
/// Temporal object contributes its calendar; a String is either an RFC 9557
/// string whose annotation names the calendar or a bare identifier.
pub(crate) fn to_calendar<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Calendar, Fail<'gc>> {
    if let Some(slot) = slot_of(vm, value)? {
        if let Some(calendar) = slot_calendar(&slot) {
            return Ok(calendar);
        }
    }
    let Some(text) = vm.primitive_string(value)? else {
        return Err(vm.type_error("calendar must be a string or a Temporal object with a calendar"));
    };
    match temporal_rs::parsers::parse_allowed_calendar_formats(text.as_bytes()) {
        Some([]) => Ok(Calendar::ISO),
        Some(annotation) => canonicalize_calendar(vm, annotation),
        None => canonicalize_calendar(vm, text.as_bytes()),
    }
}

/// `GetTemporalCalendarIdentifierWithISODefault` (Temporal §12.1.5).
pub(crate) fn calendar_of_bag<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
) -> Result<Calendar, Fail<'gc>> {
    if let Some(slot) = slot_of(vm, item)? {
        if let Some(calendar) = slot_calendar(&slot) {
            return Ok(calendar);
        }
    }
    let calendar_like = vm.get_str(item, "calendar")?;
    if vm.is_undefined(calendar_like) {
        return Ok(Calendar::ISO);
    }
    to_calendar(vm, calendar_like)
}

/// `ToTemporalTimeZoneIdentifier` (Temporal §11.1.8).
pub(crate) fn to_time_zone<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<TimeZone, Fail<'gc>> {
    if let Some(TemporalSlot::ZonedDateTime(zoned)) = slot_of(vm, value)? {
        return Ok(*zoned.time_zone());
    }
    let Some(text) = vm.primitive_string(value)? else {
        return Err(vm.type_error("time zone must be a string or a Temporal.ZonedDateTime"));
    };
    let zone = TimeZone::try_from_str_with_provider(&text, &*COMPILED_TZ_PROVIDER);
    ok(vm, zone)
}

/// The time-zone argument of the ZonedDateTime constructor: a String holding
/// a bare identifier or UTC offset (`ParseTimeZoneIdentifier`, Temporal §11.1.9).
pub(crate) fn time_zone_from_identifier<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<TimeZone, Fail<'gc>> {
    let Some(text) = vm.primitive_string(value)? else {
        return Err(vm.type_error("time zone must be a string"));
    };
    let zone = TimeZone::try_from_identifier_str_with_provider(&text, &*COMPILED_TZ_PROVIDER);
    ok(vm, zone)
}

/// The time-zone identifier string of `zone`.
pub(crate) fn time_zone_id<'gc>(
    vm: &mut Interp<'gc>,
    zone: &TimeZone,
) -> Result<String, Fail<'gc>> {
    let identifier = zone.identifier_with_provider(&*COMPILED_TZ_PROVIDER);
    ok(vm, identifier)
}

/// Which fields `PrepareCalendarFields` reads for a conversion.
#[derive(Clone, Copy)]
pub(crate) struct Want {
    pub year: bool,
    pub month: bool,
    pub day: bool,
    pub time: bool,
    pub zone: bool,
    /// `timeZone` is a required field (ZonedDateTime `from`).
    pub zone_required: bool,
}

impl Want {
    pub(crate) const DATE: Self = Self {
        year: true,
        month: true,
        day: true,
        time: false,
        zone: false,
        zone_required: false,
    };
    pub(crate) const YEAR_MONTH: Self = Self {
        day: false,
        ..Self::DATE
    };
    pub(crate) const DATE_TIME: Self = Self {
        time: true,
        ..Self::DATE
    };
    pub(crate) const ZONED: Self = Self {
        time: true,
        zone: true,
        zone_required: true,
        ..Self::DATE
    };
    /// `PlainMonthDay.prototype.toPlainDate` reads only the year fields.
    pub(crate) const YEAR: Self = Self {
        month: false,
        day: false,
        ..Self::DATE
    };
    /// `with()` on a ZonedDateTime reads `offset` but never `timeZone`.
    pub(crate) const ZONED_WITH: Self = Self {
        time: true,
        zone: true,
        zone_required: false,
        ..Self::DATE
    };
    /// `relativeTo` property bags: every field, `timeZone` optional.
    pub(crate) const RELATIVE: Self = Self::ZONED_WITH;
}

/// The fields read from a property bag.
#[derive(Default)]
pub(crate) struct Bag {
    pub calendar: CalendarFields,
    pub time: PartialTime,
    pub offset: Option<UtcOffset>,
    pub time_zone: Option<TimeZone>,
    /// At least one field was present (the `partial` requirement).
    pub any: bool,
    /// A time field was negative: `constrain` clamps it to zero (already
    /// done by the saturating conversion) and `reject` must throw.
    negative_time: bool,
}

impl Bag {
    /// Converts and stores one time field (`ToIntegerWithTruncation`).
    pub(crate) fn set_time_field<'gc>(
        &mut self,
        vm: &mut Interp<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let integer = integer_with_truncation(vm, value)?;
        if integer < 0.0 {
            self.negative_time = true;
        }
        match name {
            "hour" => self.time.hour = Some(saturate_u8(integer)),
            "minute" => self.time.minute = Some(saturate_u8(integer)),
            "second" => self.time.second = Some(saturate_u8(integer)),
            "millisecond" => self.time.millisecond = Some(saturate_u16(integer)),
            "microsecond" => self.time.microsecond = Some(saturate_u16(integer)),
            _ => self.time.nanosecond = Some(saturate_u16(integer)),
        }
        Ok(())
    }

    /// Applies the `reject` half of `RegulateTime` (Temporal §4.5.7) for the
    /// one case saturation cannot express.
    pub(crate) fn regulate<'gc>(
        &self,
        vm: &mut Interp<'gc>,
        overflow: Option<Overflow>,
    ) -> Result<(), Fail<'gc>> {
        if self.negative_time && overflow == Some(Overflow::Reject) {
            return Err(vm.range_error("time field is out of range"));
        }
        Ok(())
    }
}

/// `ToMonthCode` / `ToOffsetString` input step: `ToPrimitive(value, string)`
/// must produce a String (Temporal §13.37, §13.38).
fn primitive_string_field<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    name: &str,
) -> Result<String, Fail<'gc>> {
    let primitive = vm.to_primitive(value, Hint::String)?;
    match vm.primitive_string(primitive)? {
        Some(text) => Ok(text),
        None => Err(vm.type_error(&format!("{name} must be a string"))),
    }
}

/// `PrepareCalendarFields` (Temporal §12.2.3): reads the wanted fields in
/// alphabetical order, converting each as its table row specifies. With
/// `partial` set, a bag with none of the fields is a `TypeError`.
pub(crate) fn read_bag<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    calendar: &Calendar,
    want: Want,
    with_time_zone_field: bool,
    partial: bool,
) -> Result<Bag, Fail<'gc>> {
    // Every field read is a getter, and every conversion after it can run
    // page script, so the bag is a native root that each iteration rereads
    // through the pin (SPEC.md §9).
    vm.with_native_roots(|vm| {
        read_bag_rooted(vm, item, calendar, want, with_time_zone_field, partial)
    })
}

fn read_bag_rooted<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    calendar: &Calendar,
    want: Want,
    with_time_zone_field: bool,
    partial: bool,
) -> Result<Bag, Fail<'gc>> {
    let item = vm.root_native(item);
    // `CalendarExtraFields` (Temporal §12.2.2): era-bearing calendars add
    // `era` and `eraYear` to every field list that contains `year`.
    let eras = want.year && !matches!(calendar.identifier(), "iso8601" | "chinese" | "dangi");
    let mut bag = Bag::default();
    let names: [(&str, bool); 14] = [
        ("day", want.day),
        ("era", eras),
        ("eraYear", eras),
        ("hour", want.time),
        ("microsecond", want.time),
        ("millisecond", want.time),
        ("minute", want.time),
        ("month", want.month),
        ("monthCode", want.month),
        ("nanosecond", want.time),
        ("offset", want.zone),
        ("second", want.time),
        ("timeZone", want.zone && with_time_zone_field),
        ("year", want.year),
    ];
    for (name, wanted) in names {
        if !wanted {
            continue;
        }
        let value = vm.get_str(item.get(vm), name)?;
        if vm.is_undefined(value) {
            if name == "timeZone" && want.zone_required && !partial {
                return Err(vm.type_error("required property 'timeZone' is missing"));
            }
            continue;
        }
        bag.any = true;
        match name {
            "day" => {
                let day = positive_integer(vm, value)?;
                bag.calendar = bag.calendar.with_day(saturate_u8(day));
            }
            "month" => {
                let month = positive_integer(vm, value)?;
                bag.calendar = bag.calendar.with_month(saturate_u8(month));
            }
            "year" => {
                let year = integer_with_truncation(vm, value)?;
                bag.calendar = bag.calendar.with_year(saturate_year(year));
            }
            "eraYear" => {
                let era_year = integer_with_truncation(vm, value)?;
                bag.calendar = bag.calendar.with_era_year(Some(saturate_i32(era_year)));
            }
            "era" => {
                let text = vm.to_string(value)?;
                let Ok(era) = TinyAsciiStr::<19>::try_from_str(&text) else {
                    return Err(vm.range_error("unknown era"));
                };
                bag.calendar = bag.calendar.with_era(Some(era));
            }
            "monthCode" => {
                let text = primitive_string_field(vm, value, name)?;
                let code = MonthCode::try_from_utf8(text.as_bytes());
                bag.calendar = bag.calendar.with_month_code(ok(vm, code)?);
            }
            "offset" => {
                let text = primitive_string_field(vm, value, name)?;
                let offset = UtcOffset::from_utf8(text.as_bytes());
                bag.offset = Some(ok(vm, offset)?);
            }
            "timeZone" => bag.time_zone = Some(to_time_zone(vm, value)?),
            _ => bag.set_time_field(vm, name, value)?,
        }
    }
    if partial && !bag.any {
        return Err(vm.type_error("Temporal property bag has no recognized fields"));
    }
    Ok(bag)
}

/// `IsPartialTemporalObject` (Temporal §13.41): the argument of `with()` must
/// be a plain object with neither a `calendar` nor a `timeZone` property.
pub(crate) fn require_partial_object<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    if !vm.is_object(value)? {
        return Err(vm.type_error("with() requires an object argument"));
    }
    if slot_of(vm, value)?.is_some() {
        return Err(vm.type_error("with() does not accept a Temporal object"));
    }
    let calendar = vm.get_str(value, "calendar")?;
    if !vm.is_undefined(calendar) {
        return Err(vm.type_error("with() does not accept a calendar property"));
    }
    let time_zone = vm.get_str(value, "timeZone")?;
    if !vm.is_undefined(time_zone) {
        return Err(vm.type_error("with() does not accept a timeZone property"));
    }
    Ok(())
}
