//! `ToTemporal*` conversions (Temporal §2–§10 abstract operations) and the
//! value constructors shared by every class.

use temporal_rs::options::{Disambiguation, OffsetDisambiguation, Overflow, RelativeTo};
use temporal_rs::parsed_intermediates::{ParsedDate, ParsedDateTime, ParsedZonedDateTime};
use temporal_rs::partial::{
    PartialDate, PartialDateTime, PartialDuration, PartialYearMonth, PartialZonedDateTime,
};
use temporal_rs::provider::COMPILED_TZ_PROVIDER;
use temporal_rs::{
    Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay, PlainTime, PlainYearMonth,
    ZonedDateTime,
};

use super::fields::{
    Bag, Want, calendar_of_bag, check_calendar_annotation, integer_if_integral, read_bag,
};
use super::options::{disambiguation, offset, options_object, overflow};
use super::{TemporalSlot, ok, slot_of};
use crate::exec::{Fail, Hint, Interp, Val};

/// A JavaScript String value.
pub(crate) fn string<'gc>(vm: &mut Interp<'gc>, text: &str) -> Result<Val<'gc>, Fail<'gc>> {
    vm.new_string(text)
}

/// A Number value from any lossless-to-`f64` integer field.
pub(crate) fn number<'gc>(value: impl Into<f64>) -> Val<'gc> {
    Val::number(value.into())
}

/// The String a non-object argument must be; any other primitive is a
/// `TypeError` (e.g. Temporal §3.5.3 `ToTemporalDate` step 3).
fn require_string<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    what: &str,
) -> Result<String, Fail<'gc>> {
    match vm.primitive_string(item)? {
        Some(text) => Ok(text),
        None => Err(vm.type_error(&format!("{what} must be a string or an object"))),
    }
}

/// `ToTemporalPartialDurationRecord` (Temporal §7.5.19): reads the ten
/// components in alphabetical order.
pub(crate) fn partial_duration<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
) -> Result<PartialDuration, Fail<'gc>> {
    if !vm.is_object(item)? {
        return Err(vm.type_error("duration-like value must be an object"));
    }
    // Each field read is a getter and the conversions between them run page
    // script, so the bag is a native root that every iteration rereads
    // (SPEC.md §9).
    vm.with_native_roots(|vm| partial_duration_rooted(vm, item))
}

fn partial_duration_rooted<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
) -> Result<PartialDuration, Fail<'gc>> {
    let item = vm.root_native(item);
    let mut partial = PartialDuration::empty();
    for name in [
        "days",
        "hours",
        "microseconds",
        "milliseconds",
        "minutes",
        "months",
        "nanoseconds",
        "seconds",
        "weeks",
        "years",
    ] {
        let value = vm.get_str(item.get(vm), name)?;
        if vm.is_undefined(value) {
            continue;
        }
        let integer = integer_if_integral(vm, value)?;
        // The two sub-millisecond components are wide; the rest must fit
        // the machine range, beyond which IsValidDuration (Temporal §7.5.16)
        // fails anyway.
        let is_wide = matches!(name, "microseconds" | "nanoseconds");
        if !is_wide && integer.abs() >= 9.3e18 {
            return Err(vm.range_error("duration field is out of range"));
        }
        #[allow(clippy::cast_possible_truncation)]
        let narrow = integer as i64;
        #[allow(clippy::cast_possible_truncation)]
        let wide = integer as i128;
        partial = match name {
            "days" => partial.with_days(narrow),
            "hours" => partial.with_hours(narrow),
            "microseconds" => partial.with_microseconds(wide),
            "milliseconds" => partial.with_milliseconds(narrow),
            "minutes" => partial.with_minutes(narrow),
            "months" => partial.with_months(narrow),
            "nanoseconds" => partial.with_nanoseconds(wide),
            "seconds" => partial.with_seconds(narrow),
            "weeks" => partial.with_weeks(narrow),
            _ => partial.with_years(narrow),
        };
    }
    if partial.is_empty() {
        return Err(vm.type_error("duration-like object has no duration fields"));
    }
    Ok(partial)
}

/// `ToTemporalDuration` (Temporal §7.5.12).
pub(crate) fn to_duration<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
) -> Result<Duration, Fail<'gc>> {
    if let Some(TemporalSlot::Duration(duration)) = slot_of(vm, item)? {
        return Ok(duration);
    }
    if !vm.is_object(item)? {
        let text = require_string(vm, item, "duration")?;
        let duration = Duration::from_utf8(text.as_bytes());
        return ok(vm, duration);
    }
    let partial = partial_duration(vm, item)?;
    let duration = Duration::from_partial_duration(partial);
    ok(vm, duration)
}

/// `ToTemporalInstant` (Temporal §8.5.3).
pub(crate) fn to_instant<'gc>(vm: &mut Interp<'gc>, item: Val<'gc>) -> Result<Instant, Fail<'gc>> {
    let mut item = item;
    if vm.is_object(item)? {
        match slot_of(vm, item)? {
            Some(TemporalSlot::Instant(instant)) => return Ok(instant),
            Some(TemporalSlot::ZonedDateTime(zoned)) => return Ok(zoned.to_instant()),
            _ => item = vm.to_primitive(item, Hint::String)?,
        }
    }
    let text = require_string(vm, item, "instant")?;
    let instant = Instant::from_utf8(text.as_bytes());
    ok(vm, instant)
}

/// `ToTemporalTime` (Temporal §4.5.6).
pub(crate) fn to_time<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<PlainTime, Fail<'gc>> {
    if vm.is_object(item)? {
        let converted = match slot_of(vm, item)? {
            Some(TemporalSlot::PlainTime(time)) => Some(time),
            Some(TemporalSlot::PlainDateTime(date_time)) => Some(date_time.to_plain_time()),
            Some(TemporalSlot::ZonedDateTime(zoned)) => Some(zoned.to_plain_time()),
            _ => None,
        };
        if let Some(time) = converted {
            let options = options_object(vm, options)?;
            overflow(vm, options)?;
            return Ok(time);
        }
        let bag = read_time_bag(vm, item)?;
        let options = options_object(vm, options)?;
        let overflow = overflow(vm, options)?;
        bag.regulate(vm, overflow)?;
        let time = PlainTime::from_partial(bag.time, overflow);
        return ok(vm, time);
    }
    let text = require_string(vm, item, "time")?;
    let time = PlainTime::from_utf8(text.as_bytes());
    let time = ok(vm, time)?;
    let options = options_object(vm, options)?;
    overflow(vm, options)?;
    Ok(time)
}

/// `ToTemporalTimeRecord` (Temporal §4.5.9): the six time fields in
/// alphabetical order, at least one required.
pub(crate) fn read_time_bag<'gc>(vm: &mut Interp<'gc>, item: Val<'gc>) -> Result<Bag, Fail<'gc>> {
    let mut bag = Bag::default();
    let mut any = false;
    for name in [
        "hour",
        "microsecond",
        "millisecond",
        "minute",
        "nanosecond",
        "second",
    ] {
        let value = vm.get_str(item, name)?;
        if vm.is_undefined(value) {
            continue;
        }
        any = true;
        bag.set_time_field(vm, name, value)?;
    }
    if !any {
        return Err(vm.type_error("time-like object has no time fields"));
    }
    bag.any = true;
    Ok(bag)
}

/// `ToTemporalDate` (Temporal §3.5.3).
pub(crate) fn to_date<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<PlainDate, Fail<'gc>> {
    if vm.is_object(item)? {
        let converted = match slot_of(vm, item)? {
            Some(TemporalSlot::PlainDate(date)) => Some(date),
            Some(TemporalSlot::PlainDateTime(date_time)) => Some(date_time.to_plain_date()),
            Some(TemporalSlot::ZonedDateTime(zoned)) => Some(zoned.to_plain_date()),
            _ => None,
        };
        if let Some(date) = converted {
            let options = options_object(vm, options)?;
            overflow(vm, options)?;
            return Ok(date);
        }
        let calendar = calendar_of_bag(vm, item)?;
        let bag = read_bag(vm, item, &calendar, Want::DATE, false, false)?;
        let options = options_object(vm, options)?;
        let overflow = overflow(vm, options)?;
        let partial = PartialDate {
            calendar_fields: bag.calendar,
            calendar,
        };
        let date = PlainDate::from_partial(partial, overflow);
        return ok(vm, date);
    }
    let text = require_string(vm, item, "date")?;
    check_calendar_annotation(vm, &text)?;
    let parsed = ParsedDate::from_utf8(text.as_bytes());
    let parsed = ok(vm, parsed)?;
    let options = options_object(vm, options)?;
    overflow(vm, options)?;
    let date = PlainDate::from_parsed(parsed);
    ok(vm, date)
}

/// `ToTemporalDateTime` (Temporal §5.5.6).
pub(crate) fn to_date_time<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<PlainDateTime, Fail<'gc>> {
    if vm.is_object(item)? {
        let converted = match slot_of(vm, item)? {
            Some(TemporalSlot::PlainDateTime(date_time)) => Some(Ok(date_time)),
            Some(TemporalSlot::ZonedDateTime(zoned)) => Some(Ok(zoned.to_plain_date_time())),
            Some(TemporalSlot::PlainDate(date)) => Some(date.to_plain_date_time(None)),
            _ => None,
        };
        if let Some(date_time) = converted {
            let options = options_object(vm, options)?;
            overflow(vm, options)?;
            return ok(vm, date_time);
        }
        let calendar = calendar_of_bag(vm, item)?;
        let bag = read_bag(vm, item, &calendar, Want::DATE_TIME, false, false)?;
        let options = options_object(vm, options)?;
        let overflow = overflow(vm, options)?;
        bag.regulate(vm, overflow)?;
        let mut partial = PartialDateTime::default();
        partial.fields.calendar_fields = bag.calendar;
        partial.fields.time = bag.time;
        partial.calendar = calendar;
        let date_time = PlainDateTime::from_partial(partial, overflow);
        return ok(vm, date_time);
    }
    let text = require_string(vm, item, "date-time")?;
    check_calendar_annotation(vm, &text)?;
    let parsed = ParsedDateTime::from_utf8(text.as_bytes());
    let parsed = ok(vm, parsed)?;
    let options = options_object(vm, options)?;
    overflow(vm, options)?;
    let date_time = PlainDateTime::from_parsed(parsed);
    ok(vm, date_time)
}

/// `ToTemporalYearMonth` (Temporal §9.5.2).
pub(crate) fn to_year_month<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<PlainYearMonth, Fail<'gc>> {
    if vm.is_object(item)? {
        if let Some(TemporalSlot::PlainYearMonth(year_month)) = slot_of(vm, item)? {
            let options = options_object(vm, options)?;
            overflow(vm, options)?;
            return Ok(year_month);
        }
        let calendar = calendar_of_bag(vm, item)?;
        let bag = read_bag(vm, item, &calendar, Want::YEAR_MONTH, false, false)?;
        let options = options_object(vm, options)?;
        let overflow = overflow(vm, options)?;
        let partial = PartialYearMonth {
            calendar_fields: year_month_fields(&bag),
            calendar,
        };
        let year_month = PlainYearMonth::from_partial(partial, overflow);
        return ok(vm, year_month);
    }
    let text = require_string(vm, item, "year-month")?;
    check_calendar_annotation(vm, &text)?;
    let parsed = ParsedDate::year_month_from_utf8(text.as_bytes());
    let parsed = ok(vm, parsed)?;
    let options = options_object(vm, options)?;
    overflow(vm, options)?;
    let year_month = PlainYearMonth::from_parsed(parsed);
    ok(vm, year_month)
}

/// The year-month projection of a bag's calendar fields.
pub(crate) fn year_month_fields(bag: &Bag) -> temporal_rs::fields::YearMonthCalendarFields {
    temporal_rs::fields::YearMonthCalendarFields::new()
        .with_era(bag.calendar.era)
        .with_era_year(bag.calendar.era_year)
        .with_optional_year(bag.calendar.year)
        .with_optional_month(bag.calendar.month)
        .with_optional_month_code(bag.calendar.month_code)
}

/// `ToTemporalMonthDay` (Temporal §10.5.1).
pub(crate) fn to_month_day<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<PlainMonthDay, Fail<'gc>> {
    if vm.is_object(item)? {
        if let Some(TemporalSlot::PlainMonthDay(month_day)) = slot_of(vm, item)? {
            let options = options_object(vm, options)?;
            overflow(vm, options)?;
            return Ok(month_day);
        }
        let calendar = calendar_of_bag(vm, item)?;
        let bag = read_bag(vm, item, &calendar, Want::DATE, false, false)?;
        let options = options_object(vm, options)?;
        let overflow = overflow(vm, options)?;
        let partial = PartialDate {
            calendar_fields: bag.calendar,
            calendar,
        };
        let month_day = PlainMonthDay::from_partial(partial, overflow);
        return ok(vm, month_day);
    }
    let text = require_string(vm, item, "month-day")?;
    check_calendar_annotation(vm, &text)?;
    let parsed = ParsedDate::month_day_from_utf8(text.as_bytes());
    let parsed = ok(vm, parsed)?;
    let options = options_object(vm, options)?;
    overflow(vm, options)?;
    let month_day = PlainMonthDay::from_parsed(parsed);
    ok(vm, month_day)
}

/// The zoned projection of a bag (`InterpretISODateTimeOffset` inputs,
/// Temporal §6.5.1).
pub(crate) fn partial_zoned(bag: &Bag, calendar: temporal_rs::Calendar) -> PartialZonedDateTime {
    let mut partial = PartialZonedDateTime::new();
    partial.fields.calendar_fields = bag.calendar.clone();
    partial.fields.time = bag.time;
    partial.fields.offset = bag.offset;
    partial.timezone = bag.time_zone;
    partial.calendar = calendar;
    partial
}

/// `ToTemporalZonedDateTime` (Temporal §6.5.2).
pub(crate) fn to_zoned<'gc>(
    vm: &mut Interp<'gc>,
    item: Val<'gc>,
    options: Val<'gc>,
) -> Result<ZonedDateTime, Fail<'gc>> {
    if vm.is_object(item)? {
        if let Some(TemporalSlot::ZonedDateTime(zoned)) = slot_of(vm, item)? {
            let options = options_object(vm, options)?;
            disambiguation(vm, options)?;
            offset(vm, options)?;
            overflow(vm, options)?;
            return Ok(*zoned);
        }
        let calendar = calendar_of_bag(vm, item)?;
        let bag = read_bag(vm, item, &calendar, Want::ZONED, true, false)?;
        let options = options_object(vm, options)?;
        let disambiguation = disambiguation(vm, options)?;
        let offset_option = offset(vm, options)?;
        let overflow = overflow(vm, options)?;
        bag.regulate(vm, overflow)?;
        let zoned = ZonedDateTime::from_partial_with_provider(
            partial_zoned(&bag, calendar),
            overflow,
            disambiguation,
            offset_option,
            &*COMPILED_TZ_PROVIDER,
        );
        return ok(vm, zoned);
    }
    let text = require_string(vm, item, "zoned date-time")?;
    check_calendar_annotation(vm, &text)?;
    let parsed =
        ParsedZonedDateTime::from_utf8_with_provider(text.as_bytes(), &*COMPILED_TZ_PROVIDER);
    let parsed = ok(vm, parsed)?;
    let options = options_object(vm, options)?;
    let disambiguation = disambiguation(vm, options)?.unwrap_or(Disambiguation::Compatible);
    let offset_option = offset(vm, options)?.unwrap_or(OffsetDisambiguation::Reject);
    overflow(vm, options)?;
    let zoned = ZonedDateTime::from_parsed_with_provider(
        parsed,
        disambiguation,
        offset_option,
        &*COMPILED_TZ_PROVIDER,
    );
    ok(vm, zoned)
}

/// `GetTemporalRelativeToOption` (Temporal §13.21).
pub(crate) fn relative_to<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<RelativeTo>, Fail<'gc>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = vm.get_str(options, "relativeTo")?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    if vm.is_object(value)? {
        // The slot lookup, the calendar read and every field getter can run
        // page script, so the bag is a native root across the whole branch
        // (SPEC.md §9).
        return vm.with_native_roots(|vm| {
            let value = vm.root_native(value);
            match slot_of(vm, value.get(vm))? {
                Some(TemporalSlot::ZonedDateTime(zoned)) => {
                    return Ok(Some(RelativeTo::ZonedDateTime(*zoned)));
                }
                Some(TemporalSlot::PlainDate(date)) => {
                    return Ok(Some(RelativeTo::PlainDate(date)));
                }
                Some(TemporalSlot::PlainDateTime(date_time)) => {
                    return Ok(Some(RelativeTo::PlainDate(date_time.to_plain_date())));
                }
                _ => {}
            }
            let calendar = calendar_of_bag(vm, value.get(vm))?;
            let bag = read_bag(vm, value.get(vm), &calendar, Want::RELATIVE, true, false)?;
            if bag.time_zone.is_none() {
                let partial = PartialDate {
                    calendar_fields: bag.calendar,
                    calendar,
                };
                let date = PlainDate::from_partial(partial, Some(Overflow::Constrain));
                return ok(vm, date).map(|date| Some(RelativeTo::PlainDate(date)));
            }
            let zoned = ZonedDateTime::from_partial_with_provider(
                partial_zoned(&bag, calendar),
                Some(Overflow::Constrain),
                Some(Disambiguation::Compatible),
                Some(OffsetDisambiguation::Reject),
                &*COMPILED_TZ_PROVIDER,
            );
            ok(vm, zoned).map(|zoned| Some(RelativeTo::ZonedDateTime(zoned)))
        });
    }
    let text = require_string(vm, value, "relativeTo")?;
    check_calendar_annotation(vm, &text)?;
    let relative = RelativeTo::try_from_str_with_provider(&text, &*COMPILED_TZ_PROVIDER);
    ok(vm, relative).map(Some)
}

/// The calendar-derived getters shared by PlainDate, PlainDateTime and
/// ZonedDateTime (Temporal §3.3.3–§3.3.18 and their counterparts). Evaluates
/// to `Some(value)` for a getter name it knows.
macro_rules! calendar_getter {
    ($vm:expr, $value:expr, $name:expr) => {
        match $name {
            "calendarId" => Some($crate::temporal::convert::string(
                $vm,
                $value.calendar().identifier(),
            )?),
            "era" => Some(match $value.era() {
                Some(era) => $crate::temporal::convert::string($vm, era.as_str())?,
                None => $crate::exec::Val::undef(),
            }),
            "eraYear" => Some(match $value.era_year() {
                Some(year) => $crate::temporal::convert::number(year),
                None => $crate::exec::Val::undef(),
            }),
            "year" => Some($crate::temporal::convert::number($value.year())),
            "month" => Some($crate::temporal::convert::number($value.month())),
            "monthCode" => Some($crate::temporal::convert::string(
                $vm,
                $value.month_code().as_str(),
            )?),
            "day" => Some($crate::temporal::convert::number($value.day())),
            "dayOfWeek" => Some($crate::temporal::convert::number($value.day_of_week())),
            "dayOfYear" => Some($crate::temporal::convert::number($value.day_of_year())),
            "weekOfYear" => Some(match $value.week_of_year() {
                Some(week) => $crate::temporal::convert::number(week),
                None => $crate::exec::Val::undef(),
            }),
            "yearOfWeek" => Some(match $value.year_of_week() {
                Some(year) => $crate::temporal::convert::number(year),
                None => $crate::exec::Val::undef(),
            }),
            "daysInWeek" => Some($crate::temporal::convert::number($value.days_in_week())),
            "daysInMonth" => Some($crate::temporal::convert::number($value.days_in_month())),
            "daysInYear" => Some($crate::temporal::convert::number($value.days_in_year())),
            "monthsInYear" => Some($crate::temporal::convert::number($value.months_in_year())),
            "inLeapYear" => Some($crate::exec::Val::bool($value.in_leap_year())),
            _ => None,
        }
    };
}
pub(crate) use calendar_getter;

/// The optional `plainTime` argument of `withPlainTime` / `toPlainDateTime`:
/// `undefined` means midnight, anything else goes through `ToTemporalTime`.
pub(crate) fn optional_time<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Option<PlainTime>, Fail<'gc>> {
    if vm.is_undefined(value) {
        Ok(None)
    } else {
        to_time(vm, value, Val::undef()).map(Some)
    }
}

/// The ISO date arguments of a constructor (`ToIntegerWithTruncation`, then
/// exact narrowing: anything outside the machine type is out of range).
pub(crate) fn iso_date_args<'gc>(
    vm: &mut Interp<'gc>,
    year: Val<'gc>,
    month: Val<'gc>,
    day: Val<'gc>,
) -> Result<(f64, f64, f64), Fail<'gc>> {
    let year = super::fields::integer_with_truncation(vm, year)?;
    let month = super::fields::integer_with_truncation(vm, month)?;
    let day = super::fields::integer_with_truncation(vm, day)?;
    Ok((year, month, day))
}
