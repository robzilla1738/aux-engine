//! `Temporal.Duration` (Temporal §7).

use temporal_rs::Duration;
use temporal_rs::options::{RoundingOptions, ToStringRoundingOptions};
use temporal_rs::provider::COMPILED_TZ_PROVIDER;

use super::convert::{partial_duration, relative_to, string, to_duration};
use super::fields::integer_if_integral;
use super::options::{
    fractional_second_digits, options_object, rounding_increment, rounding_mode, unit,
    unit_from_text,
};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_duration<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Duration, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::Duration(duration)) => Ok(duration),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_duration<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    duration: Duration,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::Duration(duration))
}

/// A constructor argument: `undefined` is zero, otherwise
/// `ToIntegerIfIntegral` (Temporal §7.1.1 steps 2–11).
fn component<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<f64, Fail<'gc>> {
    if vm.is_undefined(value) {
        Ok(0.0)
    } else {
        integer_if_integral(vm, value)
    }
}

/// Narrows an integral component; magnitudes beyond the machine range fail
/// IsValidDuration (Temporal §7.5.16) and are `RangeError`s.
fn narrow<'gc>(vm: &mut Interp<'gc>, integer: f64) -> Result<i64, Fail<'gc>> {
    if integer.abs() < 9.3e18 {
        #[allow(clippy::cast_possible_truncation)]
        Ok(integer as i64)
    } else {
        Err(vm.range_error("duration field is out of range"))
    }
}

/// A Duration component as a Number (the mathematical value's nearest
/// double, as `𝔽(...)` specifies).
#[allow(clippy::cast_precision_loss)]
fn wide_number<'gc>(value: i128) -> Val<'gc> {
    Val::number(value as f64)
}

/// `Temporal.Duration.prototype.toString` (Temporal §7.3.22).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    duration: &Duration,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let precision = fractional_second_digits(vm, options)?;
    let rounding_mode = rounding_mode(vm, options)?;
    let smallest_unit = unit(vm, options, "smallestUnit")?;
    let text = duration.as_temporal_string(ToStringRoundingOptions {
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
        // Temporal §7.1.1 Temporal.Duration ( [ years [ , months ... ] ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "Duration")?;
            let mut parts = [0.0_f64; 10];
            for (index, part) in parts.iter_mut().enumerate() {
                *part = component(vm, call.arg(index))?;
            }
            let mut narrowed = [0_i64; 8];
            for (index, slot) in narrowed.iter_mut().enumerate() {
                *slot = narrow(vm, parts[index])?;
            }
            #[allow(clippy::cast_possible_truncation)]
            let duration = Duration::new(
                narrowed[0],
                narrowed[1],
                narrowed[2],
                narrowed[3],
                narrowed[4],
                narrowed[5],
                narrowed[6],
                narrowed[7],
                parts[8] as i128,
                parts[9] as i128,
            );
            let duration = ok(vm, duration)?;
            create_from_ctor(vm, call, TemporalSlot::Duration(duration))
        }
        (Place::Static, "from") => {
            let duration = to_duration(vm, call.arg(0))?;
            new_duration(vm, call, duration)
        }
        // Temporal §7.2.3 Temporal.Duration.compare ( one, two [ , options ] )
        (Place::Static, "compare") => {
            // Each duration conversion and the options coercion run page
            // script (getters, `valueOf`), and the dispatcher's argument slice
            // is a copy: the three arguments are roots reread before each use
            // (SPEC.md §9).
            vm.with_native_roots(|vm| {
                let one = vm.root_native(call.arg(0));
                let two = vm.root_native(call.arg(1));
                let options = vm.root_native(call.arg(2));
                let one = to_duration(vm, one.get(vm))?;
                let two = to_duration(vm, two.get(vm))?;
                let options = options_object(vm, options.get(vm))?;
                let relative = relative_to(vm, options)?;
                let ordering = one.compare_with_provider(&two, relative, &*COMPILED_TZ_PROVIDER);
                let ordering = ok(vm, ordering)?;
                Ok(Val::number(f64::from(ordering as i8)))
            })
        }
        (Place::Getter, name) => {
            let duration = this_duration(vm, entry, call)?;
            #[allow(clippy::cast_precision_loss)]
            let value = match name {
                "years" => Val::number(duration.years() as f64),
                "months" => Val::number(duration.months() as f64),
                "weeks" => Val::number(duration.weeks() as f64),
                "days" => Val::number(duration.days() as f64),
                "hours" => Val::number(duration.hours() as f64),
                "minutes" => Val::number(duration.minutes() as f64),
                "seconds" => Val::number(duration.seconds() as f64),
                "milliseconds" => Val::number(duration.milliseconds() as f64),
                "microseconds" => wide_number(duration.microseconds()),
                "nanoseconds" => wide_number(duration.nanoseconds()),
                "sign" => Val::number(f64::from(duration.sign() as i8)),
                "blank" => Val::bool(duration.is_zero()),
                _ => return Err(unknown(entry)),
            };
            Ok(value)
        }
        // Temporal §7.3.15 Temporal.Duration.prototype.with ( temporalDurationLike )
        (Place::Method, "with") => {
            let duration = this_duration(vm, entry, call)?;
            let partial = partial_duration(vm, call.arg(0))?;
            let result = Duration::new(
                partial.years.unwrap_or(duration.years()),
                partial.months.unwrap_or(duration.months()),
                partial.weeks.unwrap_or(duration.weeks()),
                partial.days.unwrap_or(duration.days()),
                partial.hours.unwrap_or(duration.hours()),
                partial.minutes.unwrap_or(duration.minutes()),
                partial.seconds.unwrap_or(duration.seconds()),
                partial.milliseconds.unwrap_or(duration.milliseconds()),
                partial.microseconds.unwrap_or(duration.microseconds()),
                partial.nanoseconds.unwrap_or(duration.nanoseconds()),
            );
            let result = ok(vm, result)?;
            new_duration(vm, call, result)
        }
        (Place::Method, "negated") => {
            let duration = this_duration(vm, entry, call)?;
            new_duration(vm, call, duration.negated())
        }
        (Place::Method, "abs") => {
            let duration = this_duration(vm, entry, call)?;
            new_duration(vm, call, duration.abs())
        }
        (Place::Method, "add" | "subtract") => {
            let duration = this_duration(vm, entry, call)?;
            let other = to_duration(vm, call.arg(0))?;
            let result = if entry.name == "add" {
                duration.add(&other)
            } else {
                duration.subtract(&other)
            };
            let result = ok(vm, result)?;
            new_duration(vm, call, result)
        }
        // Temporal §7.3.20 Temporal.Duration.prototype.round ( roundTo )
        (Place::Method, "round") => {
            let duration = this_duration(vm, entry, call)?;
            let round_to = call.arg(0);
            if vm.is_undefined(round_to) {
                return Err(vm.type_error("round requires a unit string or an options object"));
            }
            let mut options = RoundingOptions::default();
            let mut relative = None;
            if let Some(text) = vm.primitive_string(round_to)? {
                options.smallest_unit = Some(unit_from_text(vm, &text)?);
            } else {
                let bag = options_object(vm, round_to)?;
                options.largest_unit = unit(vm, bag, "largestUnit")?;
                relative = relative_to(vm, bag)?;
                options.increment = rounding_increment(vm, bag)?;
                options.rounding_mode = rounding_mode(vm, bag)?;
                options.smallest_unit = unit(vm, bag, "smallestUnit")?;
            }
            let result = duration.round_with_provider(options, relative, &*COMPILED_TZ_PROVIDER);
            let result = ok(vm, result)?;
            new_duration(vm, call, result)
        }
        // Temporal §7.3.21 Temporal.Duration.prototype.total ( totalOf )
        (Place::Method, "total") => {
            let duration = this_duration(vm, entry, call)?;
            let total_of = call.arg(0);
            if vm.is_undefined(total_of) {
                return Err(vm.type_error("total requires a unit string or an options object"));
            }
            let (total_unit, relative) = if let Some(text) = vm.primitive_string(total_of)? {
                (unit_from_text(vm, &text)?, None)
            } else {
                let bag = options_object(vm, total_of)?;
                let relative = relative_to(vm, bag)?;
                let Some(total_unit) = unit(vm, bag, "unit")? else {
                    return Err(vm.range_error("total requires a unit"));
                };
                (total_unit, relative)
            };
            let total = duration.total_with_provider(total_unit, relative, &*COMPILED_TZ_PROVIDER);
            let total = ok(vm, total)?;
            Ok(Val::number(total.as_inner()))
        }
        (Place::Method, "toString") => {
            let duration = this_duration(vm, entry, call)?;
            to_string(vm, &duration, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let duration = this_duration(vm, entry, call)?;
            to_string(vm, &duration, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let duration = this_duration(vm, entry, call)?;
            locale_string(
                vm,
                TemporalSlot::Duration(duration),
                call.arg(0),
                call.arg(1),
            )
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::Duration)),
        _ => Err(unknown(entry)),
    }
}
