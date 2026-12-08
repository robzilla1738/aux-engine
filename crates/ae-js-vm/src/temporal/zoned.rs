//! `Temporal.ZonedDateTime` (Temporal §6).

use std::str::FromStr;

use temporal_rs::ZonedDateTime;
use temporal_rs::fields::ZonedDateTimeFields;
use temporal_rs::options::{OffsetDisambiguation, ToStringRoundingOptions};
use temporal_rs::provider::{COMPILED_TZ_PROVIDER, TransitionDirection};

use super::convert::{calendar_getter, number, optional_time, string, to_duration, to_zoned};
use super::fields::{
    Want, bigint_to_i128, calendar_from_identifier, i128_to_bigint, read_bag,
    require_partial_object, time_zone_from_identifier, time_zone_id, to_calendar, to_time_zone,
};
use super::options::{
    calendar_name, difference_settings, disambiguation, fractional_second_digits, offset,
    options_object, overflow, rounding_mode, rounding_options, show_offset, string_option,
    time_zone_name, unit,
};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_zoned<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<ZonedDateTime, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::ZonedDateTime(zoned)) => Ok(*zoned),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_zoned<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    zoned: ZonedDateTime,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::ZonedDateTime(Box::new(zoned)))
}

/// `Temporal.ZonedDateTime.prototype.toString` (Temporal §6.3.41): the
/// options are read in alphabetical order.
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    zoned: &ZonedDateTime,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let show_calendar = calendar_name(vm, options)?;
    let precision = fractional_second_digits(vm, options)?;
    let show_offset = show_offset(vm, options)?;
    let rounding_mode = rounding_mode(vm, options)?;
    let smallest_unit = unit(vm, options, "smallestUnit")?;
    let show_time_zone = time_zone_name(vm, options)?;
    let text = zoned.to_ixdtf_string_with_provider(
        show_offset,
        show_time_zone,
        show_calendar,
        ToStringRoundingOptions {
            precision,
            smallest_unit,
            rounding_mode,
        },
        &*COMPILED_TZ_PROVIDER,
    );
    let text = ok(vm, text)?;
    string(vm, &text)
}

/// The `directionParam` of `getTimeZoneTransition` (Temporal §6.3.47 steps 3–7).
fn transition_direction<'gc>(
    vm: &mut Interp<'gc>,
    param: Val<'gc>,
) -> Result<TransitionDirection, Fail<'gc>> {
    if vm.is_undefined(param) {
        return Err(vm.type_error("getTimeZoneTransition requires a direction"));
    }
    let text = if let Some(text) = vm.primitive_string(param)? {
        text
    } else {
        let options = options_object(vm, param)?;
        match string_option(vm, options, "direction")? {
            Some(text) => text,
            None => return Err(vm.range_error("direction is required")),
        }
    };
    TransitionDirection::from_str(&text)
        .map_err(|_| vm.range_error("direction must be \"next\" or \"previous\""))
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let provider = &*COMPILED_TZ_PROVIDER;
    match (entry.place, entry.name) {
        // Temporal §6.1.1 Temporal.ZonedDateTime ( epochNanoseconds, timeZone [ , calendar ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "ZonedDateTime")?;
            let big = vm.to_bigint(call.arg(0))?;
            let nanos = bigint_to_i128(vm, &big)?;
            // IsValidEpochNanoseconds precedes the time-zone coercion (step 3).
            let instant = temporal_rs::Instant::try_new(nanos);
            ok(vm, instant)?;
            let zone = time_zone_from_identifier(vm, call.arg(1))?;
            let calendar = calendar_from_identifier(vm, call.arg(2))?;
            let zoned = ZonedDateTime::try_new_with_provider(nanos, zone, calendar, provider);
            let zoned = ok(vm, zoned)?;
            create_from_ctor(vm, call, TemporalSlot::ZonedDateTime(Box::new(zoned)))
        }
        (Place::Static, "from") => {
            let zoned = to_zoned(vm, call.arg(0), call.arg(1))?;
            new_zoned(vm, call, zoned)
        }
        (Place::Static, "compare") => {
            let one = to_zoned(vm, call.arg(0), Val::undef())?;
            let two = to_zoned(vm, call.arg(1), Val::undef())?;
            Ok(Val::number(f64::from(one.compare_instant(&two) as i8)))
        }
        (Place::Getter, name) => {
            let zoned = this_zoned(vm, entry, call)?;
            if let Some(value) = calendar_getter!(vm, zoned, name) {
                return Ok(value);
            }
            Ok(match name {
                "timeZoneId" => {
                    let identifier = time_zone_id(vm, zoned.time_zone())?;
                    string(vm, &identifier)?
                }
                "hour" => number(zoned.hour()),
                "minute" => number(zoned.minute()),
                "second" => number(zoned.second()),
                "millisecond" => number(zoned.millisecond()),
                "microsecond" => number(zoned.microsecond()),
                "nanosecond" => number(zoned.nanosecond()),
                // Epoch milliseconds lie within ±8.64e15: exact in a double.
                #[allow(clippy::cast_precision_loss)]
                "epochMilliseconds" => Val::number(zoned.epoch_milliseconds() as f64),
                "epochNanoseconds" => i128_to_bigint(vm, zoned.epoch_nanoseconds().as_i128())?,
                "hoursInDay" => {
                    let hours = zoned.hours_in_day_with_provider(provider);
                    Val::number(ok(vm, hours)?)
                }
                // Offsets are below 24 h in nanoseconds: exact in a double.
                #[allow(clippy::cast_precision_loss)]
                "offsetNanoseconds" => Val::number(zoned.offset_nanoseconds() as f64),
                "offset" => string(vm, &zoned.offset())?,
                _ => return Err(unknown(entry)),
            })
        }
        // Temporal §6.3.31 Temporal.ZonedDateTime.prototype.with ( temporalZonedDateTimeLike [ , options ] )
        (Place::Method, "with") => {
            let zoned = this_zoned(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_bag(
                vm,
                call.arg(0),
                zoned.calendar(),
                Want::ZONED_WITH,
                false,
                true,
            )?;
            let options = options_object(vm, call.arg(1))?;
            let disambiguation = disambiguation(vm, options)?;
            // GetTemporalOffsetOption(resolvedOptions, ~prefer~). The
            // fallback is applied here because `temporal_rs` treats an absent
            // offset option as ~reject~, which is the default of
            // ZonedDateTime.from, not of `with`.
            let offset_option = offset(vm, options)?.unwrap_or(OffsetDisambiguation::Prefer);
            let overflow = overflow(vm, options)?;
            bag.regulate(vm, overflow)?;
            let mut fields = ZonedDateTimeFields::new();
            fields.calendar_fields = bag.calendar;
            fields.time = bag.time;
            fields.offset = bag.offset;
            let result = zoned.with_with_provider(
                fields,
                disambiguation,
                Some(offset_option),
                overflow,
                provider,
            );
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "withPlainTime") => {
            let zoned = this_zoned(vm, entry, call)?;
            let time = optional_time(vm, call.arg(0))?;
            let result = zoned.with_plain_time_and_provider(time, provider);
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "withTimeZone") => {
            let zoned = this_zoned(vm, entry, call)?;
            let zone = to_time_zone(vm, call.arg(0))?;
            let result = zoned.with_time_zone_with_provider(zone, provider);
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "withCalendar") => {
            let zoned = this_zoned(vm, entry, call)?;
            let calendar = to_calendar(vm, call.arg(0))?;
            new_zoned(vm, call, zoned.with_calendar(calendar))
        }
        (Place::Method, "add" | "subtract") => {
            let zoned = this_zoned(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = if entry.name == "add" {
                zoned.add_with_provider(&duration, overflow, provider)
            } else {
                zoned.subtract_with_provider(&duration, overflow, provider)
            };
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "until" | "since") => {
            let zoned = this_zoned(vm, entry, call)?;
            let other = to_zoned(vm, call.arg(0), Val::undef())?;
            let settings = difference_settings(vm, call.arg(1))?;
            // Equal time zones must produce the same duration for the same
            // instants; the two zones are unified so divergent offset rules
            // of a former link cannot leak into the result.
            let relocated = ok(
                vm,
                zoned.with_time_zone_with_provider(*other.time_zone(), provider),
            )?;
            let same_zone = ok(vm, zoned.equals_with_provider(&relocated, provider))?;
            let zoned = if same_zone { relocated } else { zoned };
            let result = if entry.name == "until" {
                zoned.until_with_provider(&other, settings, provider)
            } else {
                zoned.since_with_provider(&other, settings, provider)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "round") => {
            let zoned = this_zoned(vm, entry, call)?;
            let options = rounding_options(vm, call.arg(0))?;
            let result = zoned.round_with_provider(options, provider);
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "equals") => {
            let zoned = this_zoned(vm, entry, call)?;
            let other = to_zoned(vm, call.arg(0), Val::undef())?;
            let equal = zoned.equals_with_provider(&other, provider);
            // The compiled time-zone data can resolve two identifiers to one
            // primary zone while carrying different offset rules for the
            // tzdata era that reintroduced them as zones; identifiers only
            // compare equal when their offsets agree at the compared instant.
            let equal = ok(vm, equal)? && zoned.offset_nanoseconds() == other.offset_nanoseconds();
            Ok(Val::bool(equal))
        }
        (Place::Method, "toString") => {
            let zoned = this_zoned(vm, entry, call)?;
            to_string(vm, &zoned, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let zoned = this_zoned(vm, entry, call)?;
            to_string(vm, &zoned, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let zoned = this_zoned(vm, entry, call)?;
            locale_string(
                vm,
                TemporalSlot::ZonedDateTime(Box::new(zoned)),
                call.arg(0),
                call.arg(1),
            )
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::ZonedDateTime)),
        (Place::Method, "startOfDay") => {
            let zoned = this_zoned(vm, entry, call)?;
            let result = zoned.start_of_day_with_provider(provider);
            let result = ok(vm, result)?;
            new_zoned(vm, call, result)
        }
        (Place::Method, "getTimeZoneTransition") => {
            let zoned = this_zoned(vm, entry, call)?;
            let direction = transition_direction(vm, call.arg(0))?;
            let result = zoned.get_time_zone_transition_with_provider(direction, provider);
            match ok(vm, result)? {
                Some(transition) => new_zoned(vm, call, transition),
                None => Ok(Val::null()),
            }
        }
        (Place::Method, "toInstant") => {
            let zoned = this_zoned(vm, entry, call)?;
            create(vm, call, TemporalSlot::Instant(zoned.to_instant()))
        }
        (Place::Method, "toPlainDate") => {
            let zoned = this_zoned(vm, entry, call)?;
            create(vm, call, TemporalSlot::PlainDate(zoned.to_plain_date()))
        }
        (Place::Method, "toPlainTime") => {
            let zoned = this_zoned(vm, entry, call)?;
            create(vm, call, TemporalSlot::PlainTime(zoned.to_plain_time()))
        }
        (Place::Method, "toPlainDateTime") => {
            let zoned = this_zoned(vm, entry, call)?;
            create(
                vm,
                call,
                TemporalSlot::PlainDateTime(zoned.to_plain_date_time()),
            )
        }
        _ => Err(unknown(entry)),
    }
}
