//! `Temporal.PlainMonthDay` (Temporal §10).

use temporal_rs::PlainMonthDay;
use temporal_rs::options::Overflow;

use super::convert::{number, string, to_month_day};
use super::fields::{
    Want, calendar_from_identifier, exact_i32, exact_u8, integer_with_truncation, read_bag,
    require_partial_object,
};
use super::options::{calendar_name, options_object, overflow};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_month_day<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<PlainMonthDay, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::PlainMonthDay(month_day)) => Ok(month_day),
        _ => Err(bad_receiver(vm, entry)),
    }
}

/// `Temporal.PlainMonthDay.prototype.toString` (Temporal §10.3.8).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    month_day: &PlainMonthDay,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let show = calendar_name(vm, options)?;
    string(vm, &month_day.to_ixdtf_string(show))
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §10.1.1 Temporal.PlainMonthDay ( isoMonth, isoDay [ , calendar [ , referenceISOYear ] ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "PlainMonthDay")?;
            let month = integer_with_truncation(vm, call.arg(0))?;
            let day = integer_with_truncation(vm, call.arg(1))?;
            let calendar = calendar_from_identifier(vm, call.arg(2))?;
            let reference_year = if vm.is_undefined(call.arg(3)) {
                None
            } else {
                Some(integer_with_truncation(vm, call.arg(3))?)
            };
            let reference_year = match reference_year {
                Some(year) => Some(exact_i32(vm, year)?),
                None => None,
            };
            let month_day = PlainMonthDay::new_with_overflow(
                exact_u8(vm, month)?,
                exact_u8(vm, day)?,
                calendar,
                Overflow::Reject,
                reference_year,
            );
            let month_day = ok(vm, month_day)?;
            create_from_ctor(vm, call, TemporalSlot::PlainMonthDay(month_day))
        }
        (Place::Static, "from") => {
            let month_day = to_month_day(vm, call.arg(0), call.arg(1))?;
            create(vm, call, TemporalSlot::PlainMonthDay(month_day))
        }
        (Place::Getter, name) => {
            let month_day = this_month_day(vm, entry, call)?;
            Ok(match name {
                "calendarId" => string(vm, month_day.calendar().identifier())?,
                "monthCode" => string(vm, month_day.month_code().as_str())?,
                "day" => number(month_day.day()),
                _ => return Err(unknown(entry)),
            })
        }
        // Temporal §10.3.6 Temporal.PlainMonthDay.prototype.with ( temporalMonthDayLike [ , options ] )
        (Place::Method, "with") => {
            let month_day = this_month_day(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_bag(
                vm,
                call.arg(0),
                month_day.calendar(),
                Want::DATE,
                false,
                true,
            )?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = month_day.with(bag.calendar, overflow);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainMonthDay(result))
        }
        (Place::Method, "equals") => {
            let month_day = this_month_day(vm, entry, call)?;
            let other = to_month_day(vm, call.arg(0), Val::undef())?;
            Ok(Val::bool(month_day == other))
        }
        (Place::Method, "toString") => {
            let month_day = this_month_day(vm, entry, call)?;
            to_string(vm, &month_day, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let month_day = this_month_day(vm, entry, call)?;
            to_string(vm, &month_day, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let month_day = this_month_day(vm, entry, call)?;
            locale_string(
                vm,
                TemporalSlot::PlainMonthDay(month_day),
                call.arg(0),
                call.arg(1),
            )
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::PlainMonthDay)),
        // Temporal §10.3.12 Temporal.PlainMonthDay.prototype.toPlainDate ( item )
        (Place::Method, "toPlainDate") => {
            let month_day = this_month_day(vm, entry, call)?;
            let item = call.arg(0);
            if !vm.is_object(item)? {
                return Err(vm.type_error("toPlainDate requires an object with a year property"));
            }
            let bag = read_bag(vm, item, month_day.calendar(), Want::YEAR, false, true)?;
            let result = month_day.to_plain_date(Some(bag.calendar));
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainDate(result))
        }
        _ => Err(unknown(entry)),
    }
}
