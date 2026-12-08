//! `Temporal.PlainDate` (Temporal §3).

use temporal_rs::PlainDate;
use temporal_rs::provider::COMPILED_TZ_PROVIDER;

use super::convert::{calendar_getter, iso_date_args, optional_time, string, to_date, to_duration};
use super::fields::{
    Want, calendar_from_identifier, exact_i32, exact_u8, read_bag, require_partial_object,
    to_calendar, to_time_zone,
};
use super::options::{calendar_name, difference_settings, options_object, overflow};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_date<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<PlainDate, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::PlainDate(date)) => Ok(date),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_date<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    date: PlainDate,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::PlainDate(date))
}

/// `Temporal.PlainDate.prototype.toString` (Temporal §3.3.30).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    date: &PlainDate,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let show = calendar_name(vm, options)?;
    string(vm, &date.to_ixdtf_string(show))
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §3.1.1 Temporal.PlainDate ( isoYear, isoMonth, isoDay [ , calendar ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "PlainDate")?;
            let (year, month, day) = iso_date_args(vm, call.arg(0), call.arg(1), call.arg(2))?;
            let calendar = calendar_from_identifier(vm, call.arg(3))?;
            let date = PlainDate::try_new(
                exact_i32(vm, year)?,
                exact_u8(vm, month)?,
                exact_u8(vm, day)?,
                calendar,
            );
            let date = ok(vm, date)?;
            create_from_ctor(vm, call, TemporalSlot::PlainDate(date))
        }
        (Place::Static, "from") => {
            let date = to_date(vm, call.arg(0), call.arg(1))?;
            new_date(vm, call, date)
        }
        (Place::Static, "compare") => {
            let one = to_date(vm, call.arg(0), Val::undef())?;
            let two = to_date(vm, call.arg(1), Val::undef())?;
            Ok(Val::number(f64::from(one.compare_iso(&two) as i8)))
        }
        (Place::Getter, name) => {
            let date = this_date(vm, entry, call)?;
            match calendar_getter!(vm, date, name) {
                Some(value) => Ok(value),
                None => Err(unknown(entry)),
            }
        }
        (Place::Method, "toPlainYearMonth") => {
            let date = this_date(vm, entry, call)?;
            let result = date.to_plain_year_month();
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainYearMonth(result))
        }
        (Place::Method, "toPlainMonthDay") => {
            let date = this_date(vm, entry, call)?;
            let result = date.to_plain_month_day();
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainMonthDay(result))
        }
        (Place::Method, "add" | "subtract") => {
            let date = this_date(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = if entry.name == "add" {
                date.add(&duration, overflow)
            } else {
                date.subtract(&duration, overflow)
            };
            let result = ok(vm, result)?;
            new_date(vm, call, result)
        }
        // Temporal §3.3.24 Temporal.PlainDate.prototype.with ( temporalDateLike [ , options ] )
        (Place::Method, "with") => {
            let date = this_date(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_bag(vm, call.arg(0), date.calendar(), Want::DATE, false, true)?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = date.with(bag.calendar, overflow);
            let result = ok(vm, result)?;
            new_date(vm, call, result)
        }
        (Place::Method, "withCalendar") => {
            let date = this_date(vm, entry, call)?;
            let calendar = to_calendar(vm, call.arg(0))?;
            new_date(vm, call, date.with_calendar(calendar))
        }
        (Place::Method, "until" | "since") => {
            let date = this_date(vm, entry, call)?;
            let other = to_date(vm, call.arg(0), Val::undef())?;
            let settings = difference_settings(vm, call.arg(1))?;
            let result = if entry.name == "until" {
                date.until(&other, settings)
            } else {
                date.since(&other, settings)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "equals") => {
            let date = this_date(vm, entry, call)?;
            let other = to_date(vm, call.arg(0), Val::undef())?;
            Ok(Val::bool(date == other))
        }
        (Place::Method, "toPlainDateTime") => {
            let date = this_date(vm, entry, call)?;
            let time = optional_time(vm, call.arg(0))?;
            let result = date.to_plain_date_time(time);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainDateTime(result))
        }
        // Temporal §3.3.29 Temporal.PlainDate.prototype.toZonedDateTime ( item )
        (Place::Method, "toZonedDateTime") => {
            let date = this_date(vm, entry, call)?;
            let item = call.arg(0);
            let mut time = None;
            let zone = if vm.is_object(item)? {
                let zone_like = vm.get_str(item, "timeZone")?;
                if vm.is_undefined(zone_like) {
                    to_time_zone(vm, item)?
                } else {
                    let zone = to_time_zone(vm, zone_like)?;
                    let plain_time = vm.get_str(item, "plainTime")?;
                    time = optional_time(vm, plain_time)?;
                    zone
                }
            } else {
                to_time_zone(vm, item)?
            };
            let result = date.to_zoned_date_time_with_provider(zone, time, &*COMPILED_TZ_PROVIDER);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::ZonedDateTime(Box::new(result)))
        }
        (Place::Method, "toString") => {
            let date = this_date(vm, entry, call)?;
            to_string(vm, &date, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let date = this_date(vm, entry, call)?;
            to_string(vm, &date, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let date = this_date(vm, entry, call)?;
            locale_string(vm, TemporalSlot::PlainDate(date), call.arg(0), call.arg(1))
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::PlainDate)),
        _ => Err(unknown(entry)),
    }
}
