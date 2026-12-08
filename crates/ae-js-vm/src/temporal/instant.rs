//! `Temporal.Instant` (Temporal §8).

use temporal_rs::Instant;
use temporal_rs::options::ToStringRoundingOptions;
use temporal_rs::provider::COMPILED_TZ_PROVIDER;

use super::convert::{string, to_duration, to_instant};
use super::fields::{bigint_to_i128, i128_to_bigint, to_time_zone};
use super::options::{
    difference_settings, fractional_second_digits, options_object, rounding_mode, rounding_options,
    unit,
};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_instant<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Instant, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::Instant(instant)) => Ok(instant),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_instant<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    instant: Instant,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::Instant(instant))
}

/// `Date.prototype.toTemporalInstant` (Temporal §14.9.1).
pub(crate) fn from_date<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.cell_kind_is(call.this, crate::cell::KIND_DATE)? {
        return Err(vm.type_error("Date.prototype.toTemporalInstant requires a Date receiver"));
    }
    let time = vm.cell_number(call.this)?;
    if !time.is_finite() {
        return Err(vm.range_error("invalid Date has no Temporal.Instant"));
    }
    // A valid time value is an integer within ±8.64e15 (ECMA-262 §21.4.1.1).
    #[allow(clippy::cast_possible_truncation)]
    let instant = Instant::from_epoch_milliseconds(time as i64);
    let instant = ok(vm, instant)?;
    new_instant(vm, call, instant)
}

/// `TemporalInstantToString` with the `toString` options (Temporal §8.3.11).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    instant: &Instant,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let precision = fractional_second_digits(vm, options)?;
    let rounding_mode = rounding_mode(vm, options)?;
    let smallest_unit = unit(vm, options, "smallestUnit")?;
    let time_zone = match options {
        Some(options) => {
            let value = vm.get_str(options, "timeZone")?;
            if vm.is_undefined(value) {
                None
            } else {
                Some(to_time_zone(vm, value)?)
            }
        }
        None => None,
    };
    let text = instant.to_ixdtf_string_with_provider(
        time_zone,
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

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §8.1.1 Temporal.Instant ( epochNanoseconds )
        (Place::Ctor, _) => {
            require_new(vm, call, "Instant")?;
            let big = vm.to_bigint(call.arg(0))?;
            let nanos = bigint_to_i128(vm, &big)?;
            let instant = Instant::try_new(nanos);
            let instant = ok(vm, instant)?;
            create_from_ctor(vm, call, TemporalSlot::Instant(instant))
        }
        (Place::Static, "from") => {
            let instant = to_instant(vm, call.arg(0))?;
            new_instant(vm, call, instant)
        }
        // Temporal §8.2.3: ToNumber, then NumberToBigInt (non-integers are RangeErrors).
        (Place::Static, "fromEpochMilliseconds") => {
            let number = vm.to_number(call.arg(0))?;
            if !number.is_finite() || number.trunc() != number || number.abs() > 8.64e15 {
                return Err(vm.range_error("epoch milliseconds must be an integer in range"));
            }
            #[allow(clippy::cast_possible_truncation)]
            let instant = Instant::from_epoch_milliseconds(number as i64);
            let instant = ok(vm, instant)?;
            new_instant(vm, call, instant)
        }
        (Place::Static, "fromEpochNanoseconds") => {
            let big = vm.to_bigint(call.arg(0))?;
            let nanos = bigint_to_i128(vm, &big)?;
            let instant = Instant::try_new(nanos);
            let instant = ok(vm, instant)?;
            new_instant(vm, call, instant)
        }
        (Place::Static, "compare") => {
            let one = to_instant(vm, call.arg(0))?;
            let two = to_instant(vm, call.arg(1))?;
            Ok(Val::number(f64::from(one.cmp(&two) as i8)))
        }
        (Place::Getter, "epochMilliseconds") => {
            let instant = this_instant(vm, entry, call)?;
            // Within ±8.64e15, exactly representable.
            #[allow(clippy::cast_precision_loss)]
            Ok(Val::number(instant.epoch_milliseconds() as f64))
        }
        (Place::Getter, "epochNanoseconds") => {
            let instant = this_instant(vm, entry, call)?;
            i128_to_bigint(vm, instant.as_i128())
        }
        (Place::Method, "add" | "subtract") => {
            let instant = this_instant(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let result = if entry.name == "add" {
                instant.add(&duration)
            } else {
                instant.subtract(&duration)
            };
            let result = ok(vm, result)?;
            new_instant(vm, call, result)
        }
        (Place::Method, "until" | "since") => {
            let instant = this_instant(vm, entry, call)?;
            let other = to_instant(vm, call.arg(0))?;
            let settings = difference_settings(vm, call.arg(1))?;
            let result = if entry.name == "until" {
                instant.until(&other, settings)
            } else {
                instant.since(&other, settings)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "round") => {
            let instant = this_instant(vm, entry, call)?;
            let options = rounding_options(vm, call.arg(0))?;
            let result = instant.round(options);
            let result = ok(vm, result)?;
            new_instant(vm, call, result)
        }
        (Place::Method, "equals") => {
            let instant = this_instant(vm, entry, call)?;
            let other = to_instant(vm, call.arg(0))?;
            Ok(Val::bool(instant == other))
        }
        (Place::Method, "toString") => {
            let instant = this_instant(vm, entry, call)?;
            to_string(vm, &instant, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let instant = this_instant(vm, entry, call)?;
            to_string(vm, &instant, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let instant = this_instant(vm, entry, call)?;
            locale_string(vm, TemporalSlot::Instant(instant), call.arg(0), call.arg(1))
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::Instant)),
        (Place::Method, "toZonedDateTimeISO") => {
            let instant = this_instant(vm, entry, call)?;
            let zone = to_time_zone(vm, call.arg(0))?;
            let zoned = instant.to_zoned_date_time_iso_with_provider(zone, &*COMPILED_TZ_PROVIDER);
            let zoned = ok(vm, zoned)?;
            create(vm, call, TemporalSlot::ZonedDateTime(Box::new(zoned)))
        }
        _ => Err(unknown(entry)),
    }
}
