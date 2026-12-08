//! `Temporal.PlainTime` (Temporal §4).

use temporal_rs::PlainTime;
use temporal_rs::options::ToStringRoundingOptions;

use super::convert::{number, read_time_bag, string, to_duration, to_time};
use super::fields::{exact_u8, exact_u16, integer_with_truncation, require_partial_object};
use super::options::{
    difference_settings, fractional_second_digits, options_object, overflow, rounding_mode,
    rounding_options, unit,
};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_time<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<PlainTime, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::PlainTime(time)) => Ok(time),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_time<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    time: PlainTime,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::PlainTime(time))
}

/// Constructor time arguments (shared with PlainDateTime): `undefined` is
/// zero, otherwise `ToIntegerWithTruncation` (Temporal §4.1.1 steps 2–7).
pub(crate) fn time_parts<'gc>(
    vm: &mut Interp<'gc>,
    args: [Val<'gc>; 6],
) -> Result<[f64; 6], Fail<'gc>> {
    let mut parts = [0.0_f64; 6];
    for (part, value) in parts.iter_mut().zip(args) {
        if !vm.is_undefined(value) {
            *part = integer_with_truncation(vm, value)?;
        }
    }
    Ok(parts)
}

/// `IsValidTime` then `CreateTemporalTime` over coerced constructor
/// arguments (Temporal §4.1.1 steps 8–9).
pub(crate) fn time_from_parts<'gc>(
    vm: &mut Interp<'gc>,
    parts: [f64; 6],
) -> Result<PlainTime, Fail<'gc>> {
    let time = PlainTime::try_new(
        exact_u8(vm, parts[0])?,
        exact_u8(vm, parts[1])?,
        exact_u8(vm, parts[2])?,
        exact_u16(vm, parts[3])?,
        exact_u16(vm, parts[4])?,
        exact_u16(vm, parts[5])?,
    );
    ok(vm, time)
}

/// `Temporal.PlainTime.prototype.toString` (Temporal §4.3.16).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    time: &PlainTime,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let precision = fractional_second_digits(vm, options)?;
    let rounding_mode = rounding_mode(vm, options)?;
    let smallest_unit = unit(vm, options, "smallestUnit")?;
    let text = time.to_ixdtf_string(ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    });
    let text = ok(vm, text)?;
    string(vm, &text)
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §4.1.1 Temporal.PlainTime ( [ hour [ , minute ... ] ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "PlainTime")?;
            let args = [
                call.arg(0),
                call.arg(1),
                call.arg(2),
                call.arg(3),
                call.arg(4),
                call.arg(5),
            ];
            let parts = time_parts(vm, args)?;
            let time = time_from_parts(vm, parts)?;
            create_from_ctor(vm, call, TemporalSlot::PlainTime(time))
        }
        (Place::Static, "from") => {
            let time = to_time(vm, call.arg(0), call.arg(1))?;
            new_time(vm, call, time)
        }
        (Place::Static, "compare") => {
            let one = to_time(vm, call.arg(0), Val::undef())?;
            let two = to_time(vm, call.arg(1), Val::undef())?;
            Ok(Val::number(f64::from(one.cmp(&two) as i8)))
        }
        (Place::Getter, name) => {
            let time = this_time(vm, entry, call)?;
            Ok(match name {
                "hour" => number(time.hour()),
                "minute" => number(time.minute()),
                "second" => number(time.second()),
                "millisecond" => number(time.millisecond()),
                "microsecond" => number(time.microsecond()),
                "nanosecond" => number(time.nanosecond()),
                _ => return Err(unknown(entry)),
            })
        }
        (Place::Method, "add" | "subtract") => {
            let time = this_time(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let result = if entry.name == "add" {
                time.add(&duration)
            } else {
                time.subtract(&duration)
            };
            let result = ok(vm, result)?;
            new_time(vm, call, result)
        }
        // Temporal §4.3.11 Temporal.PlainTime.prototype.with ( temporalTimeLike [ , options ] )
        (Place::Method, "with") => {
            let time = this_time(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_time_bag(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            bag.regulate(vm, overflow)?;
            let result = time.with(bag.time, overflow);
            let result = ok(vm, result)?;
            new_time(vm, call, result)
        }
        (Place::Method, "until" | "since") => {
            let time = this_time(vm, entry, call)?;
            let other = to_time(vm, call.arg(0), Val::undef())?;
            let settings = difference_settings(vm, call.arg(1))?;
            let result = if entry.name == "until" {
                time.until(&other, settings)
            } else {
                time.since(&other, settings)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "round") => {
            let time = this_time(vm, entry, call)?;
            let options = rounding_options(vm, call.arg(0))?;
            let result = time.round(options);
            let result = ok(vm, result)?;
            new_time(vm, call, result)
        }
        (Place::Method, "equals") => {
            let time = this_time(vm, entry, call)?;
            let other = to_time(vm, call.arg(0), Val::undef())?;
            Ok(Val::bool(time == other))
        }
        (Place::Method, "toString") => {
            let time = this_time(vm, entry, call)?;
            to_string(vm, &time, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let time = this_time(vm, entry, call)?;
            to_string(vm, &time, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let time = this_time(vm, entry, call)?;
            locale_string(vm, TemporalSlot::PlainTime(time), call.arg(0), call.arg(1))
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::PlainTime)),
        _ => Err(unknown(entry)),
    }
}
