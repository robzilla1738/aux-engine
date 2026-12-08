//! Option-bag readers (Temporal §13.2–§13.17). Each reader performs exactly
//! the property reads and coercions its abstract operation specifies, in the
//! specified order, and hands the typed result to `temporal_rs`.

use std::str::FromStr;

use temporal_rs::options::{
    DifferenceSettings, Disambiguation, DisplayCalendar, DisplayOffset, DisplayTimeZone,
    OffsetDisambiguation, Overflow, RoundingIncrement, RoundingMode, RoundingOptions, Unit,
};
use temporal_rs::parsers::Precision;

use super::ok;
use crate::exec::{Fail, Interp, Val};

/// `GetOptionsObject` (Temporal §13.2): `undefined` is an empty bag, any
/// other non-object is a `TypeError`.
pub(crate) fn options_object<'gc>(
    vm: &mut Interp<'gc>,
    options: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    if vm.is_undefined(options) {
        Ok(None)
    } else if vm.is_object(options)? {
        Ok(Some(options))
    } else {
        Err(vm.type_error("Temporal options must be an object or undefined"))
    }
}

/// `GetOption` with type `string` (Temporal §13.3), before value validation.
pub(crate) fn string_option<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    name: &str,
) -> Result<Option<String>, Fail<'gc>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = vm.get_str(options, name)?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    vm.to_string(value).map(Some)
}

/// `GetOption` with an enumerated value list: a string outside the list is a
/// `RangeError` (Temporal §13.3 step 8).
fn enum_option<'gc, T: FromStr>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    name: &str,
) -> Result<Option<T>, Fail<'gc>> {
    match string_option(vm, options, name)? {
        None => Ok(None),
        Some(text) => match T::from_str(&text) {
            Ok(value) => Ok(Some(value)),
            Err(_) => Err(vm.range_error(&format!("invalid value \"{text}\" for option {name}"))),
        },
    }
}

/// `GetTemporalOverflowOption` (Temporal §13.6).
pub(crate) fn overflow<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<Overflow>, Fail<'gc>> {
    enum_option(vm, options, "overflow")
}

/// `GetTemporalDisambiguationOption` (Temporal §13.7).
pub(crate) fn disambiguation<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<Disambiguation>, Fail<'gc>> {
    enum_option(vm, options, "disambiguation")
}

/// `GetTemporalOffsetOption` (Temporal §13.9).
pub(crate) fn offset<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<OffsetDisambiguation>, Fail<'gc>> {
    enum_option(vm, options, "offset")
}

/// `GetRoundingModeOption` (Temporal §13.8).
pub(crate) fn rounding_mode<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<RoundingMode>, Fail<'gc>> {
    enum_option(vm, options, "roundingMode")
}

/// `GetTemporalShowCalendarNameOption` (Temporal §13.10).
pub(crate) fn calendar_name<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<DisplayCalendar, Fail<'gc>> {
    Ok(enum_option(vm, options, "calendarName")?.unwrap_or(DisplayCalendar::Auto))
}

/// `GetTemporalShowTimeZoneNameOption` (Temporal §13.11).
pub(crate) fn time_zone_name<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<DisplayTimeZone, Fail<'gc>> {
    Ok(enum_option(vm, options, "timeZoneName")?.unwrap_or(DisplayTimeZone::Auto))
}

/// `GetTemporalShowOffsetOption` (Temporal §13.12).
pub(crate) fn show_offset<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<DisplayOffset, Fail<'gc>> {
    Ok(enum_option(vm, options, "offset")?.unwrap_or(DisplayOffset::Auto))
}

/// `GetTemporalUnitValuedOption` (Temporal §13.17): singular and plural unit
/// names and `"auto"` parse; group validation belongs to the operation.
pub(crate) fn unit<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    name: &str,
) -> Result<Option<Unit>, Fail<'gc>> {
    enum_option(vm, options, name)
}

/// Parses a bare unit string (the string shorthand of `round` / `total`).
pub(crate) fn unit_from_text<'gc>(vm: &mut Interp<'gc>, text: &str) -> Result<Unit, Fail<'gc>> {
    Unit::from_str(text).map_err(|_| vm.range_error(&format!("invalid Temporal unit \"{text}\"")))
}

/// `GetRoundingIncrementOption` (Temporal §13.13): `ToIntegerWithTruncation`
/// then the `1..=10^9` range check.
pub(crate) fn rounding_increment<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<RoundingIncrement>, Fail<'gc>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = vm.get_str(options, "roundingIncrement")?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return Err(vm.range_error("roundingIncrement must be finite"));
    }
    let increment = RoundingIncrement::try_from(number.trunc());
    ok(vm, increment).map(Some)
}

/// `GetTemporalFractionalSecondDigitsOption` (Temporal §13.15).
pub(crate) fn fractional_second_digits<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Precision, Fail<'gc>> {
    let Some(options) = options else {
        return Ok(Precision::Auto);
    };
    let value = vm.get_str(options, "fractionalSecondDigits")?;
    if vm.is_undefined(value) {
        return Ok(Precision::Auto);
    }
    let Some(number) = vm.as_number(value) else {
        // Step 3: a non-Number must stringify to exactly "auto".
        let text = vm.to_string(value)?;
        if text == "auto" {
            return Ok(Precision::Auto);
        }
        return Err(vm.range_error("fractionalSecondDigits must be \"auto\" or 0 through 9"));
    };
    if !number.is_finite() {
        return Err(vm.range_error("fractionalSecondDigits must be \"auto\" or 0 through 9"));
    }
    let digits = number.floor();
    if !(0.0..=9.0).contains(&digits) {
        return Err(vm.range_error("fractionalSecondDigits must be \"auto\" or 0 through 9"));
    }
    // The range check above makes the conversion exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(Precision::Digit(digits as u8))
}

/// `GetDifferenceSettings` steps 1–5 (Temporal §13.42): the reads happen in
/// alphabetical order; unit-group validation and defaulting are performed by
/// `temporal_rs` against the receiving type.
pub(crate) fn difference_settings<'gc>(
    vm: &mut Interp<'gc>,
    options: Val<'gc>,
) -> Result<DifferenceSettings, Fail<'gc>> {
    let options = options_object(vm, options)?;
    let mut settings = DifferenceSettings::default();
    settings.largest_unit = unit(vm, options, "largestUnit")?;
    settings.increment = rounding_increment(vm, options)?;
    settings.rounding_mode = rounding_mode(vm, options)?;
    settings.smallest_unit = unit(vm, options, "smallestUnit")?;
    Ok(settings)
}

/// The `roundTo` parameter of every `round` method except Duration's
/// (e.g. Temporal §4.3.11 steps 3–9): `undefined` is a `TypeError`, a string
/// is shorthand for `{ smallestUnit }`.
pub(crate) fn rounding_options<'gc>(
    vm: &mut Interp<'gc>,
    round_to: Val<'gc>,
) -> Result<RoundingOptions, Fail<'gc>> {
    let mut result = RoundingOptions::default();
    if vm.is_undefined(round_to) {
        return Err(vm.type_error("round requires a unit string or an options object"));
    }
    if let Some(text) = vm.primitive_string(round_to)? {
        result.smallest_unit = Some(unit_from_text(vm, &text)?);
        return Ok(result);
    }
    let options = options_object(vm, round_to)?;
    result.increment = rounding_increment(vm, options)?;
    result.rounding_mode = rounding_mode(vm, options)?;
    result.smallest_unit = unit(vm, options, "smallestUnit")?;
    Ok(result)
}
