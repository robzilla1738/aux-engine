//! `Temporal.PlainYearMonth` (Temporal §9).

use temporal_rs::PlainYearMonth;
use temporal_rs::fields::CalendarFields;
use temporal_rs::options::Overflow;

use super::convert::{number, string, to_duration, to_year_month, year_month_fields};
use super::fields::{
    Want, calendar_from_identifier, exact_i32, exact_u8, integer_with_truncation, positive_integer,
    read_bag, require_partial_object, saturate_u8,
};
use super::options::{calendar_name, difference_settings, options_object, overflow};
use super::{
    Call, Class, Entry, Place, TemporalSlot, bad_receiver, create, create_from_ctor, locale_string,
    ok, require_new, slot_of, unknown, value_of,
};
use crate::exec::{Fail, Interp, Val};

fn this_year_month<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<PlainYearMonth, Fail<'gc>> {
    match slot_of(vm, call.this)? {
        Some(TemporalSlot::PlainYearMonth(year_month)) => Ok(year_month),
        _ => Err(bad_receiver(vm, entry)),
    }
}

fn new_year_month<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    year_month: PlainYearMonth,
) -> Result<Val<'gc>, Fail<'gc>> {
    create(vm, call, TemporalSlot::PlainYearMonth(year_month))
}

/// `Temporal.PlainYearMonth.prototype.toString` (Temporal §9.3.19).
fn to_string<'gc>(
    vm: &mut Interp<'gc>,
    year_month: &PlainYearMonth,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let show = calendar_name(vm, options)?;
    string(vm, &year_month.to_ixdtf_string(show))
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match (entry.place, entry.name) {
        // Temporal §9.1.1 Temporal.PlainYearMonth ( isoYear, isoMonth [ , calendar [ , referenceISODay ] ] )
        (Place::Ctor, _) => {
            require_new(vm, call, "PlainYearMonth")?;
            let year = integer_with_truncation(vm, call.arg(0))?;
            let month = integer_with_truncation(vm, call.arg(1))?;
            let calendar = calendar_from_identifier(vm, call.arg(2))?;
            let reference_day = if vm.is_undefined(call.arg(3)) {
                None
            } else {
                Some(integer_with_truncation(vm, call.arg(3))?)
            };
            let reference_day = match reference_day {
                Some(day) => Some(exact_u8(vm, day)?),
                None => None,
            };
            let year_month = PlainYearMonth::try_new(
                exact_i32(vm, year)?,
                exact_u8(vm, month)?,
                reference_day,
                calendar,
            );
            let year_month = ok(vm, year_month)?;
            create_from_ctor(vm, call, TemporalSlot::PlainYearMonth(year_month))
        }
        (Place::Static, "from") => {
            let year_month = to_year_month(vm, call.arg(0), call.arg(1))?;
            new_year_month(vm, call, year_month)
        }
        (Place::Static, "compare") => {
            let one = to_year_month(vm, call.arg(0), Val::undef())?;
            let two = to_year_month(vm, call.arg(1), Val::undef())?;
            Ok(Val::number(f64::from(one.compare_iso(&two) as i8)))
        }
        (Place::Getter, name) => {
            let year_month = this_year_month(vm, entry, call)?;
            Ok(match name {
                "calendarId" => string(vm, year_month.calendar().identifier())?,
                "era" => match year_month.era() {
                    Some(era) => string(vm, era.as_str())?,
                    None => Val::undef(),
                },
                "eraYear" => match year_month.era_year() {
                    Some(year) => number(year),
                    None => Val::undef(),
                },
                "year" => number(year_month.year()),
                "month" => number(year_month.month()),
                "monthCode" => string(vm, year_month.month_code().as_str())?,
                "daysInYear" => number(year_month.days_in_year()),
                "daysInMonth" => number(year_month.days_in_month()),
                "monthsInYear" => number(year_month.months_in_year()),
                "inLeapYear" => Val::bool(year_month.in_leap_year()),
                _ => return Err(unknown(entry)),
            })
        }
        // Temporal §9.3.13 Temporal.PlainYearMonth.prototype.with ( temporalYearMonthLike [ , options ] )
        (Place::Method, "with") => {
            let year_month = this_year_month(vm, entry, call)?;
            require_partial_object(vm, call.arg(0))?;
            let bag = read_bag(
                vm,
                call.arg(0),
                year_month.calendar(),
                Want::YEAR_MONTH,
                false,
                true,
            )?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?;
            let result = year_month.with(year_month_fields(&bag), overflow);
            let result = ok(vm, result)?;
            new_year_month(vm, call, result)
        }
        (Place::Method, "add" | "subtract") => {
            let year_month = this_year_month(vm, entry, call)?;
            let duration = to_duration(vm, call.arg(0))?;
            let options = options_object(vm, call.arg(1))?;
            let overflow = overflow(vm, options)?.unwrap_or(Overflow::Constrain);
            let result = if entry.name == "add" {
                year_month.add(&duration, overflow)
            } else {
                year_month.subtract(&duration, overflow)
            };
            let result = ok(vm, result)?;
            new_year_month(vm, call, result)
        }
        (Place::Method, "until" | "since") => {
            let year_month = this_year_month(vm, entry, call)?;
            let other = to_year_month(vm, call.arg(0), Val::undef())?;
            let settings = difference_settings(vm, call.arg(1))?;
            let result = if entry.name == "until" {
                year_month.until(&other, settings)
            } else {
                year_month.since(&other, settings)
            };
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::Duration(result))
        }
        (Place::Method, "equals") => {
            let year_month = this_year_month(vm, entry, call)?;
            let other = to_year_month(vm, call.arg(0), Val::undef())?;
            Ok(Val::bool(year_month == other))
        }
        (Place::Method, "toString") => {
            let year_month = this_year_month(vm, entry, call)?;
            to_string(vm, &year_month, call.arg(0))
        }
        (Place::Method, "toJSON") => {
            let year_month = this_year_month(vm, entry, call)?;
            to_string(vm, &year_month, Val::undef())
        }
        (Place::Method, "toLocaleString") => {
            let year_month = this_year_month(vm, entry, call)?;
            locale_string(
                vm,
                TemporalSlot::PlainYearMonth(year_month),
                call.arg(0),
                call.arg(1),
            )
        }
        (Place::Method, "valueOf") => Err(value_of(vm, Class::PlainYearMonth)),
        // Temporal §9.3.23 Temporal.PlainYearMonth.prototype.toPlainDate ( item )
        (Place::Method, "toPlainDate") => {
            let year_month = this_year_month(vm, entry, call)?;
            let item = call.arg(0);
            if !vm.is_object(item)? {
                return Err(vm.type_error("toPlainDate requires an object with a day property"));
            }
            let day = vm.get_str(item, "day")?;
            if vm.is_undefined(day) {
                return Err(vm.type_error("required property 'day' is missing"));
            }
            let day = positive_integer(vm, day)?;
            let fields = CalendarFields::new().with_day(saturate_u8(day));
            let result = year_month.to_plain_date(Some(fields));
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainDate(result))
        }
        _ => Err(unknown(entry)),
    }
}
