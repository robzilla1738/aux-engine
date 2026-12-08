//! `Temporal.PlainDateTime` (Temporal §5).

use temporal_rs::fields::DateTimeFields;
use temporal_rs::options::{Disambiguation, ToStringRoundingOptions};
use temporal_rs::provider::COMPILED_TZ_PROVIDER;
use temporal_rs::{PlainDate, PlainDateTime};

use super::convert::{
    calendar_getter, iso_date_args, number, optional_time, string, to_date_time, to_duration,
};
use super::fields::{
    Want, calendar_from_identifier, exact_i32, exact_u8, read_bag, require_partial_object,
    to_calendar, to_time_zone,
};
use super::options::{
    calendar_name, difference_settings, disambiguation, fractional_second_digits, options_object,
    overflow, rounding_mode, rounding_options, unit,
};
use super::time::{time_from_parts, time_parts};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_date_time<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<PlainDateTime, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::PlainDateTime(date_time)) => Ok(date_time),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_date_time<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    date_time: PlainDateTime,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::PlainDateTime(date_time))
}

/// `Temporal.PlainDateTime.prototype.toString` (Temporal §5.3.34).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    date_time: &PlainDateTime,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let show = calendar_name(vm, options)?;
    let precision = fractional_second_digits(vm, options)?;
    let rounding_mode = rounding_mode(vm, options)?;
    let smallest_unit = unit(vm, options, "smallestUnit")?;
    let text = date_time.to_ixdtf_string(
        ToStringRoundingOptions {
            precision,
            smallest_unit,
            rounding_mode,
        },
        show,
    );
    let text = ok(vm, text)?;
    string(vm, &text)
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §5.1.1 Temporal.PlainDateTime ( isoYear, isoMonth, isoDay [ , hour ... , calendar ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "PlainDateTime")?;
            let (year, month, day) = iso_date_args(vm, call.arg(0), call.arg(1), call.arg(2))?;
            let parts = time_parts(
                vm,
                [
                    call.arg(3),
                    call.arg(4),
                    call.arg(5),
                    call.arg(6),
                    call.arg(7),
                    call.arg(8),
                ],
            )?;
            let calendar = calendar_from_identifier(vm, call.arg(9))?;
            let time = time_from_parts(vm, parts)?;
            let date = PlainDate::try_new(
                exact_i32(vm, year)?,
                exact_u8(vm, month)?,
                exact_u8(vm, day)?,
                calendar,
            );
            let date = ok(vm, date)?;
            let date_time = PlainDateTime::from_date_and_time(date, time);
            let date_time = ok(vm, date_time)?;
            create_from_ctor(vm, call, TemporalSlot::PlainDateTime(date_time))
        }
        (Place::Static, "from") => {
            let date_time = to_date_time(vm, call.arg(0), call.arg(1))?;
            new_date_time(vm, call, date_time)
        }
        (Place::Static, "compare") => {
            let one = to_date_time(vm, call.arg(0), Val::undef())?;
            let two = to_date_time(vm, call.arg(1), Val::undef())?;
            Ok(Val::number(f64::from(one.compare_iso(&two) as i8)))
        }
        (Place::Getter, name) => {
            let date_time = this_date_time(vm, entry, call)?;
            if let Some(value) = calendar_getter!(vm, date_time, name) {
                return Ok(value);
            }
            Ok(match name {
                "hour" => number(date_time.hour()),
                "minute" => number(date_time.minute()),
                "second" => number(date_time.second()),
                "millisecond" => number(date_time.millisecond()),
                "microsecond" => number(date_time.microsecond()),
                "nanosecond" => number(date_time.nanosecond()),
                _ => return Err(unknown(entry)),
            })
        }
        // Temporal §5.3.25 Temporal.PlainDateTime.prototype.with ( temporalDateTimeLike [ , options ] )
        (Place::Method, "with") => {
            let date_time = this_date_time(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_bag(
                vm,
                call.arg(0),
                date_time.calendar(),
                Want::DATE_TIME,
                false,
                true,
            )?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            bag.regulate(vm, overflow)?;
            let fields = DateTimeFields {
                calendar_fields: bag.calendar,
                time: bag.time,
            };
            let result = date_time.with(fields, overflow);
            let result = ok(vm, result)?;
            new_date_time(vm, call, result)
        }
        (Place::Method, "withPlainTime") => {
            let date_time = this_date_time(vm, entry, call)?;
            let time = optional_time(vm, call.arg(0))?;
            let result = date_time.with_time(time);
            let result = ok(vm, result)?;
            new_date_time(vm, call, result)
        }
        (Place::Method, "withCalendar") => {
            let date_time = this_date_time(vm, entry, call)?;
            let calendar = to_calendar(vm, call.arg(0))?;
            new_date_time(vm, call, date_time.with_calendar(calendar))
        }
        (Place::Method, "add" | "subtract") => {
            let date_time = this_date_time(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = if entry.name == "add" {
                date_time.add(&duration, overflow)
            } else {
                date_time.subtract(&duration, overflow)
            };
            let result = ok(vm, result)?;
            new_date_time(vm, call, result)
        }
        (Place::Method, "until" | "since") => {
            let date_time = this_date_time(vm, entry, call)?;
            let other = to_date_time(vm, call.arg(0), Val::undef())?;
            let settings = difference_settings(vm, call.arg(1))?;
            let result = if entry.name == "until" {
                date_time.until(&other, settings)
            } else {
                date_time.since(&other, settings)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "round") => {
            let date_time = this_date_time(vm, entry, call)?;
            let options = rounding_options(vm, call.arg(0))?;
            let result = date_time.round(options);
            let result = ok(vm, result)?;
            new_date_time(vm, call, result)
        }
        (Place::Method, "equals") => {
            let date_time = this_date_time(vm, entry, call)?;
            let other = to_date_time(vm, call.arg(0), Val::undef())?;
            Ok(Val::bool(date_time == other))
        }
        (Place::Method, "toString") => {
            let date_time = this_date_time(vm, entry, call)?;
            to_string(vm, &date_time, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let date_time = this_date_time(vm, entry, call)?;
            to_string(vm, &date_time, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let date_time = this_date_time(vm, entry, call)?;
            locale_string(
                vm,
                TemporalSlot::PlainDateTime(date_time),
                call.arg(0),
                call.arg(1),
            )
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::PlainDateTime)),
        // Temporal §5.3.38 Temporal.PlainDateTime.prototype.toZonedDateTime ( temporalTimeZoneLike [ , options ] )
        (Place::Method, "toZonedDateTime") => {
            let date_time = this_date_time(vm, entry, call)?;
            let zone = to_time_zone(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let disambiguation = disambiguation(vm, options)?.unwrap_or(Disambiguation::Compatible);
            let result = date_time.to_zoned_date_time_with_provider(
                zone,
                disambiguation,
                &*COMPILED_TZ_PROVIDER,
            );
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::ZonedDateTime(Box::new(result)))
        }
        (Place::Method, "toPlainDate") => {
            let date_time = this_date_time(vm, entry, call)?;
            create(vm, call, TemporalSlot::PlainDate(date_time.to_plain_date()))
        }
        (Place::Method, "toPlainTime") => {
            let date_time = this_date_time(vm, entry, call)?;
            create(vm, call, TemporalSlot::PlainTime(date_time.to_plain_time()))
        }
        _ => Err(unknown(entry)),
    }
}
