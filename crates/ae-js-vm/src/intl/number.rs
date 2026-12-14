//! `Intl.NumberFormat` — ECMA-402 §16 (NumberFormat Objects).
//!
//! Rounding and digit selection follow the spec's mathematical-value
//! algorithms over exact decimals ([`super::digits`]); localized digits,
//! separators, grouping, signs, currency/percent/compact/unit affixes come
//! from ICU4X (`icu_decimal`, `icu_experimental::dimension`).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use ae_gc::{Gc, GcError};
use fixed_decimal::{Decimal, Sign};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::{CompactDecimalFormatter, DecimalFormatter};
use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::currency::formatter::CurrencyFormatter;
use icu_experimental::dimension::currency::options::{CurrencyFormatterOptions, CurrencyUsage};
use icu_experimental::dimension::percent::formatter::PercentFormatter;
use icu_experimental::dimension::percent::options::PercentFormatterOptions;
use icu_locale::Locale;
use icu_provider::prelude::*;

use super::digits::{Dec, RoundingMode};
use super::{
    Boot, Call, FPart, N_INTL_BASE, Slots, bound_function, canonicalize_locale_list, chain_legacy,
    coerce_options_to_object, create_instance, default_number_option, get_locale_matcher,
    get_number_option, get_string_option, home_of, option_value, parts_array, parts_text,
    require_slots, resolve_locale, set_home, set_slots, set_string, slot, supported_locales_of,
    tag, unwrap_legacy, write_parts,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Hint, Interp, NativeRoot, Val};

pub(crate) const SVC_NUMBER_FORMAT: u32 = 2;
const N_BASE: u32 = N_INTL_BASE + 200;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_GET_FORMAT: u32 = N_BASE + 2;
const N_BOUND_FORMAT: u32 = N_BASE + 3;
const N_FORMAT_TO_PARTS: u32 = N_BASE + 4;
const N_FORMAT_RANGE: u32 = N_BASE + 5;
const N_FORMAT_RANGE_TO_PARTS: u32 = N_BASE + 6;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 7;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.NumberFormat` (ECMA-402 §16.2–§16.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "NumberFormat", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.NumberFormat")?;
    boot.getter(proto, "format", N_GET_FORMAT)?;
    boot.method(proto, "formatToParts", 1, N_FORMAT_TO_PARTS)?;
    boot.method(proto, "formatRange", 2, N_FORMAT_RANGE)?;
    boot.method(proto, "formatRangeToParts", 2, N_FORMAT_RANGE_TO_PARTS)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §16.1.1 Intl.NumberFormat ( [ locales [ , options ] ] ).
        N_CTOR => {
            let object = create_instance(vm, c, SVC_NUMBER_FORMAT, "NumberFormat")?;
            let slots = initialize(vm, c.arg(0), c.arg(1))?;
            set_slots(vm, object, &slots)?;
            chain_legacy(vm, c, "NumberFormat", object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §16.3.3 get Intl.NumberFormat.prototype.format.
        N_GET_FORMAT => {
            let (object, _) = unwrap_legacy(
                vm,
                c,
                SVC_NUMBER_FORMAT,
                "NumberFormat",
                "Intl.NumberFormat.prototype.format",
            )?;
            if let Some(bound) = home_of(vm, object)? {
                return Ok(bound);
            }
            let bound = bound_function(vm, c.callee, N_BOUND_FORMAT, 1, object)?;
            set_home(vm, object, bound)?;
            Ok(bound)
        }
        // Spec: §16.5.2 Number Format Functions.
        N_BOUND_FORMAT => {
            let Some(object) = home_of(vm, c.callee)? else {
                return Err(crate::exec::host(
                    "bound NumberFormat function lost its target",
                ));
            };
            let slots = require_slots(
                vm,
                object,
                SVC_NUMBER_FORMAT,
                "Intl.NumberFormat format function",
            )?;
            let value = to_intl_mathematical_value(vm, c.arg(0))?;
            vm.new_string(&parts_text(&Formatter::new(&slots).format(&value)))
        }
        N_FORMAT_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_NUMBER_FORMAT,
                "Intl.NumberFormat.prototype.formatToParts",
            )?;
            let value = to_intl_mathematical_value(vm, c.arg(0))?;
            parts_array(vm, &Formatter::new(&slots).format(&value), None)
        }
        N_FORMAT_RANGE | N_FORMAT_RANGE_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_NUMBER_FORMAT,
                "Intl.NumberFormat.prototype.formatRange",
            )?;
            if vm.is_undefined(c.arg(0)) || vm.is_undefined(c.arg(1)) {
                return Err(vm.type_error("formatRange requires a start and an end"));
            }
            let start = to_intl_mathematical_value(vm, c.arg(0))?;
            let end = to_intl_mathematical_value(vm, c.arg(1))?;
            if matches!(start, Numeric::NaN) || matches!(end, Numeric::NaN) {
                return Err(vm.range_error("formatRange does not accept NaN"));
            }
            let parts = Formatter::new(&slots).format_range(&start, &end);
            if id == N_FORMAT_RANGE {
                vm.new_string(&parts_text(&parts))
            } else {
                parts_array(vm, &parts, None)
            }
        }
        N_RESOLVED_OPTIONS => {
            let (_, slots) = unwrap_legacy(
                vm,
                c,
                SVC_NUMBER_FORMAT,
                "NumberFormat",
                "Intl.NumberFormat.prototype.resolvedOptions",
            )?;
            resolved_options(vm, &slots)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.NumberFormat native {id}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Option resolution

/// The default numbering system of `locale` in CLDR (ICU4X decimal data).
pub(crate) fn default_numbering_system(locale: &str) -> String {
    let Ok(parsed) = locale.parse::<Locale>() else {
        return "latn".to_owned();
    };
    let data_locale = DataLocale::from(&parsed.id);
    DataProvider::<icu_decimal::provider::DecimalSymbolsV1>::load(
        &icu_decimal::provider::Baked,
        DataRequest {
            id: DataIdentifierBorrowed::for_locale(&data_locale),
            ..Default::default()
        },
    )
    .map_or_else(
        |_| "latn".to_owned(),
        |response| response.payload.get().numsys().to_owned(),
    )
}

/// The locale's decimal separator for `numbering`, from the ICU4X decimal
/// symbols. Date-time patterns write `.` for the fraction; the formatter
/// substitutes the locale's separator.
pub(crate) fn decimal_separator(locale: &str, numbering: &str) -> String {
    // CLDR's Arabic numbering systems use U+066B; the `und` symbol data
    // carries the root `.` instead.
    if matches!(numbering, "arab" | "arabext") {
        return "\u{66b}".to_owned();
    }
    let (Ok(parsed), Ok(numbering)) = (
        locale.parse::<Locale>(),
        icu_locale::subtags::Subtag::try_from_str(numbering),
    ) else {
        return ".".to_owned();
    };
    let data_locale = DataLocale::from(&parsed.id);
    let attributes = icu_decimal::provider::DecimalSymbolsV1::make_attributes(&numbering);
    let load = |data_locale: &DataLocale| {
        DataProvider::<icu_decimal::provider::DecimalSymbolsV1>::load(
            &icu_decimal::provider::Baked,
            DataRequest {
                id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                    attributes,
                    data_locale,
                ),
                ..Default::default()
            },
        )
        .map_or_else(
            |_| None,
            |response| Some(response.payload.get().decimal_separator().to_owned()),
        )
    };
    // Numbering-system symbols may live only in the `und` data (e.g. the
    // Arabic separators for `en-US-u-nu-arab`); CLDR's Arabic systems use
    // U+066B even when the locale carries no symbols for them.
    load(&data_locale)
        .or_else(|| load(&DataLocale::from(&Locale::UNKNOWN.id)))
        .unwrap_or_else(|| ".".to_owned())
}

/// Whether ICU4X carries decimal symbols for `numbering` in `locale`, i.e.
/// whether the numbering system is in use for that locale rather than only
/// available as a root fallback.
pub(crate) fn has_decimal_symbols(locale: &str, numbering: &str) -> bool {
    let (Ok(parsed), Ok(numbering)) = (
        locale.parse::<Locale>(),
        icu_locale::subtags::Subtag::try_from_str(numbering),
    ) else {
        return false;
    };
    let data_locale = DataLocale::from(&parsed.id);
    let attributes = icu_decimal::provider::DecimalSymbolsV1::make_attributes(&numbering);
    let mut metadata = DataRequestMetadata::default();
    metadata.silent = true;
    DataProvider::<icu_decimal::provider::DecimalSymbolsV1>::load(
        &icu_decimal::provider::Baked,
        DataRequest {
            id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, &data_locale),
            metadata,
        },
    )
    .is_ok()
}

/// `[[LocaleData]].[[<locale>]].[[nu]]`: the locale default first, then
/// every numbering system with ICU4X digit data.
pub(crate) fn numbering_system_data(locale: &str) -> Vec<Option<String>> {
    let default = default_numbering_system(locale);
    let mut list = vec![Some(default.clone())];
    list.extend(
        super::NUMBERING_SYSTEMS
            .iter()
            .filter(|name| **name != default)
            .map(|name| Some((*name).to_owned())),
    );
    list
}

/// Reads and validates the `numberingSystem` option.
pub(crate) fn numbering_system_option<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<Option<String>, Fail<'gc>> {
    let value = get_string_option(vm, options, "numberingSystem", &[])?;
    if let Some(text) = &value
        && !tag::is_unicode_type(text)
    {
        return Err(vm.range_error(&format!("invalid numberingSystem: {text}")));
    }
    Ok(value)
}

/// Spec: ECMA-402 §6.3.1 IsWellFormedCurrencyCode.
pub(crate) fn is_well_formed_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Spec: ECMA-402 §6.6.2 IsSanctionedSingleUnitIdentifier (Table 2).
pub(crate) const SANCTIONED_UNITS: &[&str] = &[
    "acre",
    "bit",
    "byte",
    "celsius",
    "centimeter",
    "day",
    "degree",
    "fahrenheit",
    "fluid-ounce",
    "foot",
    "gallon",
    "gigabit",
    "gigabyte",
    "gram",
    "hectare",
    "hour",
    "inch",
    "kilobit",
    "kilobyte",
    "kilogram",
    "kilometer",
    "liter",
    "megabit",
    "megabyte",
    "meter",
    "microsecond",
    "mile",
    "mile-scandinavian",
    "milliliter",
    "millimeter",
    "millisecond",
    "minute",
    "month",
    "nanosecond",
    "ounce",
    "percent",
    "petabyte",
    "pound",
    "second",
    "stone",
    "terabit",
    "terabyte",
    "week",
    "yard",
    "year",
];

/// Spec: ECMA-402 §6.6.1 IsWellFormedUnitIdentifier.
fn is_well_formed_unit(unit: &str) -> bool {
    if SANCTIONED_UNITS.contains(&unit) {
        return true;
    }
    match unit.split_once("-per-") {
        Some((numerator, denominator)) => {
            SANCTIONED_UNITS.contains(&numerator) && SANCTIONED_UNITS.contains(&denominator)
        }
        None => false,
    }
}

/// Spec: ECMA-402 §16.5.x CurrencyDigits — the ISO 4217 minor unit.
fn currency_digits(currency: &str) -> u32 {
    match currency {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        _ => 2,
    }
}

const ROUNDING_INCREMENTS: &[f64] = &[
    1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 250.0, 500.0, 1000.0, 2000.0, 2500.0,
    5000.0,
];

fn put(slots: &mut Slots, key: &str, value: impl ToString) {
    slots.insert(key.to_owned(), value.to_string());
}

/// Spec: ECMA-402 §16.1.3 SetNumberFormatDigitOptions.
pub(crate) fn set_digit_options<'gc>(
    vm: &mut Interp<'gc>,
    slots: &mut Slots,
    options: Option<Val<'gc>>,
    mnfd_default: f64,
    mut mxfd_default: f64,
    compact: bool,
) -> Result<(), Fail<'gc>> {
    let mnid = get_number_option(vm, options, "minimumIntegerDigits", 1.0, 21.0, Some(1.0))?
        .unwrap_or(1.0);
    let mnfd_value = option_value(vm, options, "minimumFractionDigits")?;
    let mxfd_value = option_value(vm, options, "maximumFractionDigits")?;
    let mnsd_value = option_value(vm, options, "minimumSignificantDigits")?;
    let mxsd_value = option_value(vm, options, "maximumSignificantDigits")?;
    put(slots, "minimumIntegerDigits", mnid);
    let increment =
        get_number_option(vm, options, "roundingIncrement", 1.0, 5000.0, Some(1.0))?.unwrap_or(1.0);
    if !ROUNDING_INCREMENTS.contains(&increment) {
        return Err(vm.range_error("invalid roundingIncrement"));
    }
    let mode = get_string_option(
        vm,
        options,
        "roundingMode",
        &[
            "ceil",
            "floor",
            "expand",
            "trunc",
            "halfCeil",
            "halfFloor",
            "halfExpand",
            "halfTrunc",
            "halfEven",
        ],
    )?
    .unwrap_or_else(|| "halfExpand".to_owned());
    let priority = get_string_option(
        vm,
        options,
        "roundingPriority",
        &["auto", "morePrecision", "lessPrecision"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    let trailing = get_string_option(
        vm,
        options,
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    if increment != 1.0 {
        mxfd_default = mnfd_default;
    }
    put(slots, "roundingIncrement", increment);
    put(slots, "roundingMode", mode);
    put(slots, "trailingZeroDisplay", trailing);
    let has_sd = !vm.is_undefined(mnsd_value) || !vm.is_undefined(mxsd_value);
    let has_fd = !vm.is_undefined(mnfd_value) || !vm.is_undefined(mxfd_value);
    let mut need_sd = true;
    let mut need_fd = true;
    if priority == "auto" {
        need_sd = has_sd;
        if need_sd || (!has_fd && compact) {
            need_fd = false;
        }
    }
    if need_sd {
        if has_sd {
            let mnsd = default_number_option(vm, mnsd_value, 1.0, 21.0, Some(1.0))?.unwrap_or(1.0);
            let mxsd =
                default_number_option(vm, mxsd_value, mnsd, 21.0, Some(21.0))?.unwrap_or(21.0);
            put(slots, "minimumSignificantDigits", mnsd);
            put(slots, "maximumSignificantDigits", mxsd);
        } else {
            put(slots, "minimumSignificantDigits", 1);
            put(slots, "maximumSignificantDigits", 21);
        }
    }
    if need_fd {
        if has_fd {
            let mnfd = default_number_option(vm, mnfd_value, 0.0, 100.0, None)?;
            let mxfd = default_number_option(vm, mxfd_value, 0.0, 100.0, None)?;
            let (mnfd, mxfd) = match (mnfd, mxfd) {
                (None, Some(mxfd)) => (mnfd_default.min(mxfd), mxfd),
                (Some(mnfd), None) => (mnfd, mxfd_default.max(mnfd)),
                (Some(mnfd), Some(mxfd)) => {
                    if mnfd > mxfd {
                        return Err(
                            vm.range_error("minimumFractionDigits exceeds maximumFractionDigits")
                        );
                    }
                    (mnfd, mxfd)
                }
                (None, None) => (mnfd_default, mxfd_default),
            };
            put(slots, "minimumFractionDigits", mnfd);
            put(slots, "maximumFractionDigits", mxfd);
        } else {
            put(slots, "minimumFractionDigits", mnfd_default);
            put(slots, "maximumFractionDigits", mxfd_default);
        }
    }
    let rounding_type = if !need_sd && !need_fd {
        put(slots, "minimumFractionDigits", 0);
        put(slots, "maximumFractionDigits", 0);
        put(slots, "minimumSignificantDigits", 1);
        put(slots, "maximumSignificantDigits", 2);
        put(slots, "roundingPriority", "morePrecision");
        "morePrecision"
    } else if priority == "morePrecision" || priority == "lessPrecision" {
        put(slots, "roundingPriority", &priority);
        priority.as_str()
    } else if has_sd {
        put(slots, "roundingPriority", "auto");
        "significantDigits"
    } else {
        put(slots, "roundingPriority", "auto");
        "fractionDigits"
    };
    put(slots, "roundingType", rounding_type);
    if increment != 1.0 {
        if rounding_type != "fractionDigits" {
            return Err(vm.type_error("roundingIncrement requires fraction-digit rounding"));
        }
        if slot(slots, "maximumFractionDigits") != slot(slots, "minimumFractionDigits") {
            return Err(vm.range_error("roundingIncrement requires equal fraction digit bounds"));
        }
    }
    Ok(())
}

/// Spec: ECMA-402 §16.1.2 InitializeNumberFormat (inlined in the
/// constructor in current editions) with §16.1.4 SetNumberFormatUnitOptions.
pub(crate) fn initialize<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Slots, Fail<'gc>> {
    // `CanonicalizeLocaleList` and every option getter below run page script,
    // and the dispatcher's argument slice is a copy: both arguments are native
    // roots, and the coerced options object becomes one too (SPEC.md §9).
    vm.with_native_roots(|vm| {
        let locales = vm.root_native(locales);
        let options = vm.root_native(options);
        initialize_rooted(vm, locales, options)
    })
}

fn initialize_rooted<'gc>(
    vm: &mut Interp<'gc>,
    locales: NativeRoot<'gc>,
    options: NativeRoot<'gc>,
) -> Result<Slots, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales.get(vm))?;
    let coerced = coerce_options_to_object(vm, options.get(vm))?;
    let options = coerced.map(|value| vm.root_native(value));
    get_locale_matcher(vm, options.map(|root| root.get(vm)))?;
    let numbering_system = numbering_system_option(vm, options.map(|root| root.get(vm)))?;
    let resolved = resolve_locale(
        &requested,
        &[("nu", numbering_system)],
        &["nu"],
        &|_, locale| numbering_system_data(locale),
    );
    let mut slots = Slots::new();
    put(&mut slots, "locale", &resolved.locale);
    put(&mut slots, "dataLocale", &resolved.data_locale);
    put(
        &mut slots,
        "numberingSystem",
        resolved.value("nu").unwrap_or("latn"),
    );

    let style = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "style",
        &["decimal", "percent", "currency", "unit"],
    )?
    .unwrap_or_else(|| "decimal".to_owned());
    let currency = get_string_option(vm, options.map(|root| root.get(vm)), "currency", &[])?;
    match &currency {
        Some(code) if !is_well_formed_currency(code) => {
            return Err(vm.range_error(&format!("invalid currency code: {code}")));
        }
        None if style == "currency" => {
            return Err(vm.type_error("currency style requires a currency"));
        }
        _ => {}
    }
    let currency_display = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "currencyDisplay",
        &["code", "symbol", "narrowSymbol", "name"],
    )?
    .unwrap_or_else(|| "symbol".to_owned());
    let currency_sign = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "currencySign",
        &["standard", "accounting"],
    )?
    .unwrap_or_else(|| "standard".to_owned());
    let unit = get_string_option(vm, options.map(|root| root.get(vm)), "unit", &[])?;
    match &unit {
        Some(id) if !is_well_formed_unit(id) => {
            return Err(vm.range_error(&format!("invalid unit: {id}")));
        }
        None if style == "unit" => return Err(vm.type_error("unit style requires a unit")),
        _ => {}
    }
    let unit_display = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "unitDisplay",
        &["short", "narrow", "long"],
    )?
    .unwrap_or_else(|| "short".to_owned());
    put(&mut slots, "style", &style);
    let mut currency_code = String::new();
    if style == "currency" {
        currency_code = currency.unwrap_or_default().to_ascii_uppercase();
        put(&mut slots, "currency", &currency_code);
        put(&mut slots, "currencyDisplay", currency_display);
        put(&mut slots, "currencySign", currency_sign);
    }
    if style == "unit" {
        put(&mut slots, "unit", unit.unwrap_or_default());
        put(&mut slots, "unitDisplay", unit_display);
    }
    let notation = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .unwrap_or_else(|| "standard".to_owned());
    put(&mut slots, "notation", &notation);
    let (mnfd_default, mxfd_default) = if style == "currency" && notation == "standard" {
        let digits = f64::from(currency_digits(&currency_code));
        (digits, digits)
    } else {
        (0.0, if style == "percent" { 0.0 } else { 3.0 })
    };
    set_digit_options(
        vm,
        &mut slots,
        options.map(|root| root.get(vm)),
        mnfd_default,
        mxfd_default,
        notation == "compact",
    )?;
    let compact_display = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "compactDisplay",
        &["short", "long"],
    )?
    .unwrap_or_else(|| "short".to_owned());
    let mut default_grouping = "auto";
    if notation == "compact" {
        put(&mut slots, "compactDisplay", compact_display);
        default_grouping = "min2";
    }
    // Spec: §16.1.x GetBooleanOrStringNumberFormatOption for `useGrouping`.
    let grouping_value = option_value(vm, options.map(|root| root.get(vm)), "useGrouping")?;
    let grouping = if vm.is_undefined(grouping_value) {
        default_grouping.to_owned()
    } else if vm.as_bool(grouping_value) == Some(true) {
        "always".to_owned()
    } else if vm.as_bool(grouping_value) == Some(false) || !vm.to_boolean(grouping_value)? {
        "false".to_owned()
    } else {
        let text = vm.to_string(grouping_value)?;
        match text.as_str() {
            "true" | "false" => default_grouping.to_owned(),
            "min2" | "auto" | "always" => text,
            _ => return Err(vm.range_error(&format!("invalid useGrouping: {text}"))),
        }
    };
    put(&mut slots, "useGrouping", grouping);
    let sign_display = get_string_option(
        vm,
        options.map(|root| root.get(vm)),
        "signDisplay",
        &["auto", "never", "always", "exceptZero", "negative"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    put(&mut slots, "signDisplay", sign_display);
    Ok(slots)
}

const NUMERIC_SLOTS: &[&str] = &[
    "minimumIntegerDigits",
    "minimumFractionDigits",
    "maximumFractionDigits",
    "minimumSignificantDigits",
    "maximumSignificantDigits",
    "roundingIncrement",
];

/// Copies the listed slots onto `object` as own data properties, in order,
/// typing digit counts as Numbers.
pub(crate) fn define_resolved<'gc>(
    vm: &mut Interp<'gc>,
    object: Val<'gc>,
    slots: &Slots,
    names: &[&str],
) -> Result<(), Fail<'gc>> {
    for name in names {
        let Some(text) = slots.get(*name) else {
            continue;
        };
        if NUMERIC_SLOTS.contains(name) {
            let number = text.parse::<f64>().unwrap_or(0.0);
            vm.create_data_str(object, name, Val::number(number))?;
        } else if *name == "useGrouping" && text == "false" {
            vm.create_data_str(object, name, Val::bool(false))?;
        } else {
            set_string(vm, object, name, text)?;
        }
    }
    Ok(())
}

/// Spec: ECMA-402 §16.3.x Intl.NumberFormat.prototype.resolvedOptions
/// (Table "Resolved Options of NumberFormat Instances" order).
fn resolved_options<'gc>(vm: &mut Interp<'gc>, slots: &Slots) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    define_resolved(
        vm,
        object,
        slots,
        &[
            "locale",
            "numberingSystem",
            "style",
            "currency",
            "currencyDisplay",
            "currencySign",
            "unit",
            "unitDisplay",
            "minimumIntegerDigits",
            "minimumFractionDigits",
            "maximumFractionDigits",
            "minimumSignificantDigits",
            "maximumSignificantDigits",
            "useGrouping",
            "notation",
            "compactDisplay",
            "signDisplay",
            "roundingIncrement",
            "roundingMode",
            "roundingPriority",
            "trailingZeroDisplay",
        ],
    )?;
    Ok(object)
}

// ---------------------------------------------------------------------------
// Intl mathematical values

/// Spec: ECMA-402 §16.5.x "Intl mathematical value".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Numeric {
    NaN,
    Infinity {
        negative: bool,
    },
    /// A finite value; negative zero is a zero [`Dec`] with `neg` set.
    Finite(Dec),
}

impl Numeric {
    pub(crate) fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            Self::NaN
        } else if value.is_infinite() {
            Self::Infinity {
                negative: value < 0.0,
            }
        } else {
            Self::Finite(Dec::from_f64(value))
        }
    }
}

/// Spec: ECMA-402 §16.5.x ToIntlMathematicalValue.
pub(crate) fn to_intl_mathematical_value<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Numeric, Fail<'gc>> {
    let primitive = vm.to_primitive(value, Hint::Number)?;
    if let Some(bigint) = vm.as_bigint(primitive) {
        return Ok(Dec::parse(&bigint.to_signed_decimal()).map_or(Numeric::NaN, Numeric::Finite));
    }
    if vm.is_string(primitive)? {
        let text = vm.to_string(primitive)?;
        let number = vm.to_number(primitive)?;
        if number.is_nan() {
            return Ok(Numeric::NaN);
        }
        let trimmed = text.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
        if trimmed.contains("Infinity") {
            return Ok(Numeric::Infinity {
                negative: number < 0.0,
            });
        }
        // StringNumericLiteral decimal forms keep their exact mathematical
        // value; non-decimal integer literals are exact through ToNumber up
        // to 2^53 and rounded like every engine beyond.
        return Ok(match Dec::parse(trimmed) {
            Some(mut dec) => {
                if dec.is_zero() {
                    dec.neg = trimmed.starts_with('-');
                }
                Numeric::Finite(dec)
            }
            None => Numeric::from_f64(number),
        });
    }
    Ok(Numeric::from_f64(vm.to_number(primitive)?))
}

// ---------------------------------------------------------------------------
// Digit selection (FormatNumericToString)

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoundingType {
    Significant,
    Fraction,
    MorePrecision,
    LessPrecision,
}

/// The digit-related internal slots shared by NumberFormat and PluralRules.
pub(crate) struct DigitOptions {
    mnid: usize,
    mnfd: u32,
    mxfd: u32,
    mnsd: u32,
    mxsd: u32,
    increment: u32,
    mode: RoundingMode,
    rounding_type: RoundingType,
    strip_if_integer: bool,
}

/// A rounded value with its positional digit strings.
pub(crate) struct Rounded {
    pub(crate) value: Dec,
    pub(crate) integer: String,
    pub(crate) fraction: String,
    magnitude: i32,
}

impl DigitOptions {
    pub(crate) fn from_slots(slots: &Slots) -> Self {
        let number = |name: &str, fallback: u32| {
            slot(slots, name)
                .parse::<f64>()
                .map_or(fallback, |v| v as u32)
        };
        Self {
            mnid: number("minimumIntegerDigits", 1) as usize,
            mnfd: number("minimumFractionDigits", 0),
            mxfd: number("maximumFractionDigits", 0),
            mnsd: number("minimumSignificantDigits", 1),
            mxsd: number("maximumSignificantDigits", 21),
            increment: number("roundingIncrement", 1),
            mode: RoundingMode::parse(slot(slots, "roundingMode"))
                .unwrap_or(RoundingMode::HalfExpand),
            rounding_type: match slot(slots, "roundingType") {
                "significantDigits" => RoundingType::Significant,
                "morePrecision" => RoundingType::MorePrecision,
                "lessPrecision" => RoundingType::LessPrecision,
                _ => RoundingType::Fraction,
            },
            strip_if_integer: slot(slots, "trailingZeroDisplay") == "stripIfInteger",
        }
    }

    /// Spec: ECMA-402 §16.5.8 ToRawPrecision.
    fn raw_precision(&self, x: &Dec) -> Rounded {
        let mut value = x.clone();
        value.round_significant(self.mxsd, self.mode);
        let exponent = value.magnitude();
        let (integer, mut fraction) = value.to_parts();
        let wanted =
            |precision: u32| usize::try_from((precision as i32 - 1 - exponent).max(0)).unwrap_or(0);
        while fraction.len() < wanted(self.mxsd) {
            fraction.push('0');
        }
        while fraction.len() > wanted(self.mnsd) && fraction.ends_with('0') {
            fraction.pop();
        }
        Rounded {
            value,
            integer,
            fraction,
            magnitude: exponent - self.mxsd as i32 + 1,
        }
    }

    /// Spec: ECMA-402 §16.5.9 ToRawFixed.
    fn raw_fixed(&self, x: &Dec) -> Rounded {
        let mut value = x.clone();
        value.round_to(-(self.mxfd as i32), self.increment, self.mode);
        let (integer, mut fraction) = value.to_parts();
        while fraction.len() < self.mxfd as usize {
            fraction.push('0');
        }
        while fraction.len() > self.mnfd as usize && fraction.ends_with('0') {
            fraction.pop();
        }
        Rounded {
            value,
            integer,
            fraction,
            magnitude: -(self.mxfd as i32),
        }
    }

    /// Spec: ECMA-402 §16.5.3 FormatNumericToString (digit selection; the
    /// sign is applied by the caller).
    pub(crate) fn round(&self, x: &Dec) -> Rounded {
        let mut result = match self.rounding_type {
            RoundingType::Significant => self.raw_precision(x),
            RoundingType::Fraction => self.raw_fixed(x),
            RoundingType::MorePrecision | RoundingType::LessPrecision => {
                let significant = self.raw_precision(x);
                let fixed = self.raw_fixed(x);
                let significant_finer = significant.magnitude <= fixed.magnitude;
                if significant_finer == (self.rounding_type == RoundingType::MorePrecision) {
                    significant
                } else {
                    fixed
                }
            }
        };
        if self.strip_if_integer && result.fraction.bytes().all(|b| b == b'0') {
            result.fraction.clear();
        }
        while result.integer.len() < self.mnid {
            result.integer.insert(0, '0');
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Localized assembly (PartitionNumberPattern)

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignKind {
    None,
    Minus,
    Plus,
}

/// CLDR `numberingSystems.xml` simple digit mappings (CLDR 49) for the
/// numbering systems that ICU4X's compiled `DecimalDigitsV1` payload does not
/// carry: that data is deduplicated to the systems reachable as a locale
/// default, while ECMA-402 §6.7.1 enumerates every system with a simple digit
/// mapping. A formatter for one of these numbering systems falls back to
/// transliterating the ASCII digits the decimal formatter produced.
const CLDR_DIGITS: &[(&str, &str)] = &[
    ("ahom", "𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹"),
    ("bali", "᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙"),
    ("bhks", "𑱐𑱑𑱒𑱓𑱔𑱕𑱖𑱗𑱘𑱙"),
    ("brah", "𑁦𑁧𑁨𑁩𑁪𑁫𑁬𑁭𑁮𑁯"),
    ("cham", "꩐꩑꩒꩓꩔꩕꩖꩗꩘꩙"),
    ("diak", "𑥐𑥑𑥒𑥓𑥔𑥕𑥖𑥗𑥘𑥙"),
    ("fullwide", "０１２３４５６７８９"),
    ("gara", "𐵀𐵁𐵂𐵃𐵄𐵅𐵆𐵇𐵈𐵉"),
    ("gong", "𑶠𑶡𑶢𑶣𑶤𑶥𑶦𑶧𑶨𑶩"),
    ("gonm", "𑵐𑵑𑵒𑵓𑵔𑵕𑵖𑵗𑵘𑵙"),
    ("gukh", "𖄰𖄱𖄲𖄳𖄴𖄵𖄶𖄷𖄸𖄹"),
    ("hmng", "𖭐𖭑𖭒𖭓𖭔𖭕𖭖𖭗𖭘𖭙"),
    ("hmnp", "𞅀𞅁𞅂𞅃𞅄𞅅𞅆𞅇𞅈𞅉"),
    ("java", "꧐꧑꧒꧓꧔꧕꧖꧗꧘꧙"),
    ("kali", "꤀꤁꤂꤃꤄꤅꤆꤇꤈꤉"),
    ("kawi", "𑽐𑽑𑽒𑽓𑽔𑽕𑽖𑽗𑽘𑽙"),
    ("krai", "𖵰𖵱𖵲𖵳𖵴𖵵𖵶𖵷𖵸𖵹"),
    ("lana", "᪀᪁᪂᪃᪄᪅᪆᪇᪈᪉"),
    ("lanatham", "᪐᪑᪒᪓᪔᪕᪖᪗᪘᪙"),
    ("lepc", "᱀᱁᱂᱃᱄᱅᱆᱇᱈᱉"),
    ("limb", "᥆᥇᥈᥉᥊᥋᥌᥍᥎᥏"),
    ("mathbold", "𝟎𝟏𝟐𝟑𝟒𝟓𝟔𝟕𝟖𝟗"),
    ("mathdbl", "𝟘𝟙𝟚𝟛𝟜𝟝𝟞𝟟𝟠𝟡"),
    ("mathmono", "𝟶𝟷𝟸𝟹𝟺𝟻𝟼𝟽𝟾𝟿"),
    ("mathsanb", "𝟬𝟭𝟮𝟯𝟰𝟱𝟲𝟳𝟴𝟵"),
    ("mathsans", "𝟢𝟣𝟤𝟥𝟦𝟧𝟨𝟩𝟪𝟫"),
    ("modi", "𑙐𑙑𑙒𑙓𑙔𑙕𑙖𑙗𑙘𑙙"),
    ("mong", "᠐᠑᠒᠓᠔᠕᠖᠗᠘᠙"),
    ("mroo", "𖩠𖩡𖩢𖩣𖩤𖩥𖩦𖩧𖩨𖩩"),
    ("mtei", "꯰꯱꯲꯳꯴꯵꯶꯷꯸꯹"),
    ("mymrepka", "𑛚𑛛𑛜𑛝𑛞𑛟𑛠𑛡𑛢𑛣"),
    ("mymrpao", "𑛐𑛑𑛒𑛓𑛔𑛕𑛖𑛗𑛘𑛙"),
    ("mymrshan", "႐႑႒႓႔႕႖႗႘႙"),
    ("mymrtlng", "꧰꧱꧲꧳꧴꧵꧶꧷꧸꧹"),
    ("nagm", "𞓰𞓱𞓲𞓳𞓴𞓵𞓶𞓷𞓸𞓹"),
    ("newa", "𑑐𑑑𑑒𑑓𑑔𑑕𑑖𑑗𑑘𑑙"),
    ("onao", "𞗱𞗲𞗳𞗴𞗵𞗶𞗷𞗸𞗹𞗺"),
    ("osma", "𐒠𐒡𐒢𐒣𐒤𐒥𐒦𐒧𐒨𐒩"),
    ("outlined", "𜳰𜳱𜳲𜳳𜳴𜳵𜳶𜳷𜳸𜳹"),
    ("rohg", "𐴰𐴱𐴲𐴳𐴴𐴵𐴶𐴷𐴸𐴹"),
    ("saur", "꣐꣑꣒꣓꣔꣕꣖꣗꣘꣙"),
    ("segment", "🯰🯱🯲🯳🯴🯵🯶🯷🯸🯹"),
    ("shrd", "𑇐𑇑𑇒𑇓𑇔𑇕𑇖𑇗𑇘𑇙"),
    ("sind", "𑋰𑋱𑋲𑋳𑋴𑋵𑋶𑋷𑋸𑋹"),
    ("sinh", "෦෧෨෩෪෫෬෭෮෯"),
    ("sora", "𑃰𑃱𑃲𑃳𑃴𑃵𑃶𑃷𑃸𑃹"),
    ("sund", "᮰᮱᮲᮳᮴᮵᮶᮷᮸᮹"),
    ("sunu", "𑯰𑯱𑯲𑯳𑯴𑯵𑯶𑯷𑯸𑯹"),
    ("takr", "𑛀𑛁𑛂𑛃𑛄𑛅𑛆𑛇𑛈𑛉"),
    ("talu", "᧐᧑᧒᧓᧔᧕᧖᧗᧘᧙"),
    ("tirh", "𑓐𑓑𑓒𑓓𑓔𑓕𑓖𑓗𑓘𑓙"),
    ("tnsa", "𖫀𖫁𖫂𖫃𖫄𖫅𖫆𖫇𖫈𖫉"),
    ("tols", "𑷠𑷡𑷢𑷣𑷤𑷥𑷦𑷧𑷨𑷩"),
    ("wara", "𑣠𑣡𑣢𑣣𑣤𑣥𑣦𑣧𑣨𑣩"),
    ("wcho", "𞋰𞋱𞋲𞋳𞋴𞋵𞋶𞋷𞋸𞋹"),
];

/// Whether ICU4X ships digit data for `numbering_system`, computed once.
fn has_native_digits(numbering_system: &str) -> bool {
    static NATIVE: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    NATIVE
        .get_or_init(|| {
            super::NUMBERING_SYSTEMS
                .iter()
                .copied()
                .filter(|name| {
                    icu_locale::subtags::Subtag::try_from_str(name).is_ok_and(|subtag| {
                        let mut metadata = DataRequestMetadata::default();
                        metadata.silent = true;
                        DataProvider::<icu_decimal::provider::DecimalDigitsV1>::load(
                            &icu_decimal::provider::Baked,
                            DataRequest {
                                id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                                    icu_decimal::provider::DecimalSymbolsV1::make_attributes(
                                        &subtag,
                                    ),
                                    &DataLocale::default(),
                                ),
                                metadata,
                            },
                        )
                        .is_ok()
                    })
                })
                .collect()
        })
        .contains(numbering_system)
}

/// The CLDR digit mapping for a numbering system ICU4X has no digits for.
fn fallback_digits(numbering_system: &str) -> Option<&'static str> {
    if has_native_digits(numbering_system) {
        return None;
    }
    CLDR_DIGITS
        .iter()
        .find(|(name, _)| *name == numbering_system)
        .map(|(_, digits)| *digits)
}

/// CLDR root symbols for values ICU4X carries no locale data for.
const NAN_SYMBOL: &str = "NaN";
const INFINITY_SYMBOL: &str = "∞";
const EXPONENT_SEPARATOR: &str = "E";
const APPROXIMATELY_SIGN: &str = "~";
const RANGE_SEPARATOR: &str = "–";

/// CLDR `numbers` `symbols` `nan` overrides (CLDR 49 `cldr-numbers-full`,
/// `common/main/*/numbers.json`). ICU4X's `DecimalSymbolsV1` payload carries
/// only the sign affixes and separators, so the localized NaN word is read
/// from this table along the locale fallback chain; every locale not listed
/// here inherits the root value `NaN`.
const CLDR_NAN_SYMBOLS: &[(&str, &str)] = &[
    ("am", "በቁጥር\u{a0}ሊገለጽ\u{a0}የማይችል"),
    ("ar", "ليس\u{a0}رقمًا"),
    ("ast", "ND"),
    ("ce", "Терхьаш\u{a0}дац"),
    ("dz", "ཨང་མད"),
    ("ee", "mnn"),
    ("fa", "ناعدد"),
    ("fi", "epäluku"),
    ("ga", "Nuimh"),
    ("ka", "არ\u{a0}არის\u{a0}რიცხვი"),
    ("kk", "сан\u{a0}емес"),
    ("lo", "ບໍ່\u{200b}ແມ່ນ\u{200b}ໂຕ\u{200b}ເລກ"),
    ("lv", "NS"),
    ("my", "ဂဏန်းမဟုတ်သော"),
    ("os", "НН"),
    ("sah", "чыыһыла\u{a0}буотах"),
    ("smn", "epiloho"),
    ("so", "MaL"),
    ("tk", "san\u{a0}däl"),
    ("to", "TF"),
    ("uz", "son\u{a0}emas"),
    ("uz-Cyrl", "ҳақиқий\u{a0}сон\u{a0}эмас"),
    ("yue", "非數值"),
    ("zh-Hant", "非數值"),
];

/// The localized `nan` symbol of `locale`, resolved along the ICU4X data
/// fallback chain (so `zh-TW` reaches the `zh-Hant` entry through likely
/// subtags).
fn nan_symbol(locale: &Locale) -> &'static str {
    let fallbacker = icu_locale::LocaleFallbacker::new();
    let mut iterator = fallbacker
        .for_config(icu_locale::fallback::LocaleFallbackConfig::default())
        .fallback_for(DataLocale::from(&locale.id));
    while !iterator.get().is_unknown() {
        let candidate = iterator.get().to_string();
        if let Some((_, symbol)) = CLDR_NAN_SYMBOLS.iter().find(|(name, _)| *name == candidate) {
            return symbol;
        }
        iterator.step();
    }
    NAN_SYMBOL
}

/// CLDR root short unit patterns for the sanctioned units outside the ICU4X
/// unit-name categories (digital, temperature, angle).
const ROOT_UNIT_SYMBOLS: &[(&str, &str)] = &[
    ("bit", "bit"),
    ("byte", "byte"),
    ("celsius", "°C"),
    ("degree", "deg"),
    ("fahrenheit", "°F"),
    ("gigabit", "Gb"),
    ("gigabyte", "GB"),
    ("kilobit", "kb"),
    ("kilobyte", "kB"),
    ("megabit", "Mb"),
    ("megabyte", "MB"),
    ("petabyte", "PB"),
    ("terabit", "Tb"),
    ("terabyte", "TB"),
];

/// The CLDR plural category of `probe` under the locale's cardinal rules.
fn plural_count(locale: &Locale, probe: &Decimal) -> String {
    use icu_plurals::{PluralCategory, PluralOperands, PluralRules};
    let Ok(rules) = PluralRules::try_new_cardinal(locale.into()) else {
        return "other".to_owned();
    };
    match rules.category_for(PluralOperands::from(probe)) {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => "other",
    }
    .to_owned()
}

fn is_affix_literal(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{200e}' | '\u{200f}' | '\u{61c}' | '(' | ')')
}

/// Splits affix text into leading/trailing literal runs around one `kind`
/// part.
fn classify(text: &str, kind: &'static str, out: &mut Vec<FPart>) {
    let core = text.trim_matches(is_affix_literal);
    if core.is_empty() {
        if !text.is_empty() {
            out.push(FPart::new("literal", text));
        }
        return;
    }
    let start = text.len() - text.trim_start_matches(is_affix_literal).len();
    if start > 0 {
        out.push(FPart::new("literal", &text[..start]));
    }
    out.push(FPart::new(kind, core));
    let end = start + core.len();
    if end < text.len() {
        out.push(FPart::new("literal", &text[end..]));
    }
}

/// Like [`classify`], additionally carving a sign out of unannotated text.
fn classify_signed(
    text: &str,
    kind: &'static str,
    sign: SignKind,
    sign_text: &str,
    out: &mut Vec<FPart>,
) {
    let sign_kind = match sign {
        SignKind::None => return classify(text, kind, out),
        SignKind::Minus => "minusSign",
        SignKind::Plus => "plusSign",
    };
    let found = if !sign_text.is_empty() && text.contains(sign_text) {
        text.find(sign_text).map(|at| (at, sign_text.len()))
    } else {
        text.char_indices()
            .find(|(_, ch)| matches!(ch, '-' | '+' | '\u{2212}'))
            .map(|(at, ch)| (at, ch.len_utf8()))
    };
    match found {
        Some((at, len)) => {
            classify(&text[..at], kind, out);
            out.push(FPart::new(sign_kind, &text[at..at + len]));
            classify(&text[at + len..], kind, out);
        }
        None => classify(text, kind, out),
    }
}

/// A resolved NumberFormat ready to format values.
pub(crate) struct Formatter<'a> {
    slots: &'a Slots,
    digits: DigitOptions,
    locale: Locale,
}

impl<'a> Formatter<'a> {
    pub(crate) fn new(slots: &'a Slots) -> Self {
        let mut locale = slot(slots, "dataLocale")
            .parse::<Locale>()
            .unwrap_or(Locale::UNKNOWN);
        tag::set_keyword(
            &mut locale,
            tag::KEY_NU,
            Some(slot(slots, "numberingSystem")),
        );
        Self {
            slots,
            digits: DigitOptions::from_slots(slots),
            locale,
        }
    }

    fn opt(&self, name: &str) -> &str {
        slot(self.slots, name)
    }

    fn decimal_formatter(&self, grouping: GroupingStrategy) -> Option<DecimalFormatter> {
        let mut options = DecimalFormatterOptions::default();
        options.grouping_strategy = Some(grouping);
        DecimalFormatter::try_new((&self.locale).into(), options).ok()
    }

    fn grouping(&self) -> GroupingStrategy {
        match self.opt("useGrouping") {
            "always" => GroupingStrategy::Always,
            "min2" => GroupingStrategy::Min2,
            "false" => GroupingStrategy::Never,
            _ => GroupingStrategy::Auto,
        }
    }

    /// The exponent chosen for magnitude `magnitude` by the notation.
    fn exponent_for(&self, magnitude: i32) -> i32 {
        match self.opt("notation") {
            "scientific" => magnitude,
            "engineering" => magnitude.div_euclid(3) * 3,
            "compact" => self.compact_formatter().map_or(0, |formatter| {
                let clamped = i16::try_from(magnitude.clamp(0, 300)).unwrap_or(0);
                i32::from(formatter.compact_exponent_for_magnitude(clamped))
            }),
            _ => 0,
        }
    }

    fn compact_formatter(&self) -> Option<CompactDecimalFormatter> {
        let mut options = icu_decimal::options::CompactDecimalFormatterOptions::default();
        options.grouping_strategy = Some(self.grouping());
        if self.opt("compactDisplay") == "long" {
            CompactDecimalFormatter::try_new_long((&self.locale).into(), options).ok()
        } else {
            CompactDecimalFormatter::try_new_short((&self.locale).into(), options).ok()
        }
    }

    /// Spec: ECMA-402 §16.5.6 ComputeExponent.
    fn compute_exponent(&self, x: &Dec) -> i32 {
        if x.is_zero() {
            return 0;
        }
        let magnitude = x.magnitude();
        let exponent = self.exponent_for(magnitude);
        let mut scaled = x.clone();
        scaled.scale(-exponent);
        let rounded = self.digits.round(&scaled);
        if rounded.value.is_zero() || rounded.value.magnitude() == magnitude - exponent {
            return exponent;
        }
        self.exponent_for(magnitude + 1)
    }

    /// The localized minus/plus sign strings of the plain decimal pattern.
    fn sign_text(&self, sign: SignKind) -> String {
        let Some(formatter) = self.decimal_formatter(GroupingStrategy::Never) else {
            return if sign == SignKind::Plus { "+" } else { "-" }.to_owned();
        };
        let mut probe = Decimal::from(1);
        probe.set_sign(if sign == SignKind::Plus {
            Sign::Positive
        } else {
            Sign::Negative
        });
        let (text, spans) = write_parts(&formatter.format(&probe));
        spans
            .iter()
            .filter(|(start, end, name)| {
                end > start && (*name == "minusSign" || *name == "plusSign")
            })
            .map(|(start, end, _)| &text[*start..*end])
            .collect()
    }

    /// Localizes an unsigned positional number into integer/group/decimal/
    /// fraction parts.
    fn number_parts(&self, decimal: &Decimal, grouping: GroupingStrategy, out: &mut Vec<FPart>) {
        let start = out.len();
        match self.decimal_formatter(grouping) {
            Some(formatter) => {
                let (text, spans) = write_parts(&formatter.format(decimal));
                push_number_spans(&text, &spans, out);
            }
            None => out.push(FPart::new("integer", decimal.to_string())),
        }
        self.transliterate_digits(&mut out[start..]);
    }

    /// Applies the CLDR digit mapping of a numbering system ICU4X has no
    /// digit data for (see [`CLDR_DIGITS`]).
    fn transliterate_digits(&self, parts: &mut [FPart]) {
        let Some(digits) = fallback_digits(self.opt("numberingSystem")) else {
            return;
        };
        let table: Vec<char> = digits.chars().collect();
        for part in parts {
            if !matches!(part.kind, "integer" | "fraction") {
                continue;
            }
            part.text = part
                .text
                .chars()
                .map(|ch| match ch {
                    '0'..='9' => table[ch as usize - '0' as usize],
                    _ => ch,
                })
                .collect();
        }
    }

    /// Spec: ECMA-402 §16.5.12 ComputeExponent together with the digit
    /// selection of §16.5.2 FormatNumericToString: the notation's exponent of
    /// `x` and the rounded significand it applies to. `Intl.PluralRules`
    /// consumes the same pair for the compact exponent operand (§17.5.1).
    pub(crate) fn significand(&self, x: &Dec) -> (Rounded, i32) {
        let exponent = self.compute_exponent(x);
        let mut scaled = x.clone();
        scaled.scale(-exponent);
        (self.digits.round(&scaled), exponent)
    }

    /// Spec: ECMA-402 §16.5.4 PartitionNumberPattern.
    pub(crate) fn format(&self, value: &Numeric) -> Vec<FPart> {
        let style = self.opt("style");
        let mut x = value.clone();
        if style == "percent"
            && let Numeric::Finite(dec) = &mut x
        {
            dec.scale(2);
        }
        let mut number: Vec<FPart> = Vec::new();
        let mut probe = Decimal::from(0);
        let (negative, is_zero, is_nan) = match &x {
            Numeric::NaN => {
                number.push(FPart::new("nan", nan_symbol(&self.locale)));
                (false, false, true)
            }
            Numeric::Infinity { negative } => {
                number.push(FPart::new("infinity", INFINITY_SYMBOL));
                (*negative, false, false)
            }
            Numeric::Finite(dec) => {
                let (rounded, exponent) = self.significand(dec);
                let text = if rounded.fraction.is_empty() {
                    rounded.integer.clone()
                } else {
                    format!("{}.{}", rounded.integer, rounded.fraction)
                };
                let mut decimal = text.parse::<Decimal>().unwrap_or_else(|_| Decimal::from(0));
                decimal.pad_start(i16::try_from(rounded.integer.len()).unwrap_or(i16::MAX));
                probe = decimal.clone();
                self.notation_parts(&decimal, exponent, &mut number);
                (dec.neg, rounded.value.is_zero(), false)
            }
        };
        // Spec: §16.5.4 step 5 with Table "Sign display" (GetNumberFormatPattern).
        let sign = match self.opt("signDisplay") {
            "never" => SignKind::None,
            "always" => {
                if negative {
                    SignKind::Minus
                } else {
                    SignKind::Plus
                }
            }
            "exceptZero" => {
                if is_zero || is_nan {
                    SignKind::None
                } else if negative {
                    SignKind::Minus
                } else {
                    SignKind::Plus
                }
            }
            "negative" => {
                if negative && !is_zero {
                    SignKind::Minus
                } else {
                    SignKind::None
                }
            }
            _ => {
                if negative {
                    SignKind::Minus
                } else {
                    SignKind::None
                }
            }
        };
        self.wrap_style(sign, number, &probe)
    }

    /// Appends the notation-specific rendering of the scaled significand.
    fn notation_parts(&self, decimal: &Decimal, exponent: i32, out: &mut Vec<FPart>) {
        match self.opt("notation") {
            "scientific" | "engineering" => {
                self.number_parts(decimal, self.grouping(), out);
                out.push(FPart::new("exponentSeparator", EXPONENT_SEPARATOR));
                if exponent < 0 {
                    out.push(FPart::new(
                        "exponentMinusSign",
                        self.sign_text(SignKind::Minus),
                    ));
                }
                let mut digits = Vec::new();
                self.number_parts(
                    &Decimal::from(exponent.unsigned_abs()),
                    GroupingStrategy::Never,
                    &mut digits,
                );
                out.push(FPart::new("exponentInteger", parts_text(&digits)));
            }
            "compact" if exponent > 0 => {
                let formatted = self.compact_formatter().and_then(|formatter| {
                    let exponent = u8::try_from(exponent).ok()?;
                    let formatted = formatter.format_with_exponent(decimal, exponent).ok()?;
                    Some(write_parts(&formatted))
                });
                match formatted {
                    Some((text, spans)) => match numeric_span(&spans) {
                        Some((start, end)) => {
                            classify(&text[..start], "compact", out);
                            let digits = out.len();
                            push_number_spans(&text, &spans, out);
                            self.transliterate_digits(&mut out[digits..]);
                            classify(&text[end..], "compact", out);
                        }
                        None => classify(&text, "compact", out),
                    },
                    None => self.number_parts(decimal, self.grouping(), out),
                }
            }
            _ => self.number_parts(decimal, self.grouping(), out),
        }
    }

    /// Surrounds the number with the sign and the style's affixes.
    fn wrap_style(&self, sign: SignKind, number: Vec<FPart>, probe: &Decimal) -> Vec<FPart> {
        let mut signed_probe = probe.clone();
        signed_probe.set_sign(match sign {
            SignKind::None => Sign::None,
            SignKind::Minus => Sign::Negative,
            SignKind::Plus => Sign::Positive,
        });
        let sign_text = if sign == SignKind::None {
            String::new()
        } else {
            self.sign_text(sign)
        };
        let sign_kind = if sign == SignKind::Plus {
            "plusSign"
        } else {
            "minusSign"
        };
        let mut out = Vec::new();
        let plain = |out: &mut Vec<FPart>, number: Vec<FPart>| {
            if sign != SignKind::None {
                out.push(FPart::new(sign_kind, sign_text.clone()));
            }
            out.extend(number);
        };
        match self.opt("style") {
            "percent" => {
                // PercentFormatter annotates nothing, so the affixes are
                // located around a one-digit probe.
                let mut one = Decimal::from(1);
                one.set_sign(signed_probe.sign());
                let pattern = PercentFormatter::try_new(
                    (&self.locale).into(),
                    PercentFormatterOptions::default(),
                )
                .ok()
                .map(|formatter| formatter.format(&one).to_string());
                let mut digit = Vec::new();
                self.number_parts(&Decimal::from(1), GroupingStrategy::Never, &mut digit);
                let digit = parts_text(&digit);
                match pattern
                    .as_deref()
                    .and_then(|text| text.find(&digit).map(|at| (text, at)))
                {
                    Some((text, at)) => {
                        classify_signed(&text[..at], "percentSign", sign, &sign_text, &mut out);
                        out.extend(number);
                        classify_signed(
                            &text[at + digit.len()..],
                            "percentSign",
                            sign,
                            &sign_text,
                            &mut out,
                        );
                    }
                    None => {
                        plain(&mut out, number);
                        out.push(FPart::new("percentSign", "%"));
                    }
                }
            }
            "currency" => {
                let code = self.opt("currency");
                let formatted = self
                    .currency_formatter(code)
                    .map(|formatter| write_parts(&formatter.format_fixed_decimal(&signed_probe)));
                match formatted
                    .as_ref()
                    .and_then(|(text, spans)| numeric_span(spans).map(|span| (text, spans, span)))
                {
                    Some((text, spans, (start, end))) => {
                        self.currency_affix(text, spans, 0, start, sign, &mut out);
                        out.extend(number);
                        self.currency_affix(text, spans, end, text.len(), sign, &mut out);
                    }
                    None => {
                        // CLDR root currency pattern `¤ #,##0.00` with the
                        // ISO code, for codes without CLDR display data.
                        if sign != SignKind::None {
                            out.push(FPart::new(sign_kind, sign_text.clone()));
                        }
                        out.push(FPart::new("currency", code));
                        out.push(FPart::new("literal", "\u{a0}"));
                        out.extend(number);
                    }
                }
            }
            "unit" => {
                let (prefix, suffix) = self.unit_affixes(probe);
                classify(&prefix, "unit", &mut out);
                plain(&mut out, number);
                classify(&suffix, "unit", &mut out);
            }
            _ => plain(&mut out, number),
        }
        out
    }

    fn currency_formatter(&self, code: &str) -> Option<CurrencyFormatter<DecimalFormatter>> {
        let currency = CurrencyType::try_from_str(&code.to_ascii_lowercase()).ok()?;
        let prefs = (&self.locale).into();
        let options = if self.opt("currencySign") == "accounting" {
            CurrencyUsage::Accounting.into()
        } else {
            CurrencyFormatterOptions::default()
        };
        match self.opt("currencyDisplay") {
            "code" => CurrencyFormatter::try_new_code(prefs, currency, options).ok(),
            "narrowSymbol" => {
                CurrencyFormatter::try_new_symbol_narrow(prefs, currency, options).ok()
            }
            "name" => CurrencyFormatter::try_new_name(prefs, currency).ok(),
            _ => CurrencyFormatter::try_new_symbol(prefs, currency, options).ok(),
        }
    }

    /// Converts the currency-pattern text in `from..to` (outside the numeric
    /// core) into sign, currency and literal parts.
    fn currency_affix(
        &self,
        text: &str,
        spans: &[(usize, usize, &'static str)],
        from: usize,
        to: usize,
        sign: SignKind,
        out: &mut Vec<FPart>,
    ) {
        let mut cursor = from;
        let mut signs: Vec<(usize, usize)> = spans
            .iter()
            .filter(|(start, end, name)| {
                end > start
                    && *start >= from
                    && *end <= to
                    && (*name == "minusSign" || *name == "plusSign")
            })
            .map(|(start, end, _)| (*start, *end))
            .collect();
        signs.sort_unstable();
        for (start, end) in signs {
            classify(&text[cursor..start], "currency", out);
            out.push(FPart::new(
                if sign == SignKind::Plus {
                    "plusSign"
                } else {
                    "minusSign"
                },
                &text[start..end],
            ));
            cursor = end;
        }
        classify(&text[cursor..to], "currency", out);
    }

    /// The text before and after the number in the unit pattern selected by
    /// the plural category of `probe`.
    fn unit_affixes(&self, probe: &Decimal) -> (String, String) {
        const PLACEHOLDER: &str = "\u{fffc}";
        let unit = self.opt("unit");
        let width = self.opt("unitDisplay");
        // CLDR's named compound patterns (`speed-kilometer-per-hour`) are a
        // separate dataset that ICU4X 2.4 does not compile; the CLDR 49
        // supplement carries them for the locales that need them.
        let count = plural_count(&self.locale, probe);
        if let Some(pattern) = super::cldr49::unit_pattern(&self.locale, unit, width, &count)
            && let Some((prefix, suffix)) = pattern.split_once("{0}")
        {
            return (prefix.to_owned(), suffix.to_owned());
        }
        let Some((numerator, denominator)) = unit.split_once("-per-") else {
            return self.single_unit_affixes(unit, width, probe);
        };
        // CLDR composes a compound unit through the locale's `per` pattern:
        // `{0}` is the numerator's unit pattern and `{1}` the denominator's
        // name in the singular. ICU4X carries the `per` text in its unit
        // essentials data but no composed compound patterns.
        let (num_prefix, num_suffix) = self.single_unit_affixes(numerator, width, probe);
        let denominator = {
            let (before, after) = self.single_unit_affixes(denominator, width, &Decimal::from(1));
            format!("{}{}", before.trim(), after.trim())
        };
        let per = units::per_pattern(&self.locale, width).unwrap_or_else(|| "{0}/{1}".to_owned());
        let numerator = format!("{num_prefix}{PLACEHOLDER}{num_suffix}");
        let composed = per.replace("{1}", &denominator).replace("{0}", &numerator);
        match composed.split_once(PLACEHOLDER) {
            Some((prefix, suffix)) => (prefix.to_owned(), suffix.to_owned()),
            None => (num_prefix, format!("{num_suffix}/{denominator}")),
        }
    }

    fn single_unit_affixes(&self, unit: &str, width: &str, probe: &Decimal) -> (String, String) {
        const PLACEHOLDER: &str = "\u{fffc}";
        if unit == "percent" {
            let pattern = PercentFormatter::try_new(
                (&self.locale).into(),
                PercentFormatterOptions::default(),
            )
            .ok()
            .map(|formatter| formatter.format(&Decimal::from(1)).to_string());
            let mut digit = Vec::new();
            self.number_parts(&Decimal::from(1), GroupingStrategy::Never, &mut digit);
            let digit = parts_text(&digit);
            if let Some((text, at)) = pattern
                .as_deref()
                .and_then(|text| text.find(&digit).map(|at| (text, at)))
            {
                return (text[..at].to_owned(), text[at + digit.len()..].to_owned());
            }
            return (String::new(), "%".to_owned());
        }
        if let Some(pattern) = units::pattern(&self.locale, unit, width, probe, PLACEHOLDER)
            && let Some((prefix, suffix)) = pattern.split_once(PLACEHOLDER)
        {
            return (prefix.to_owned(), suffix.to_owned());
        }
        let symbol = ROOT_UNIT_SYMBOLS
            .iter()
            .find(|(name, _)| *name == unit)
            .map_or(unit, |(_, symbol)| *symbol);
        (String::new(), format!(" {symbol}"))
    }

    /// Spec: ECMA-402 §16.5.x PartitionNumberRangePattern.
    pub(crate) fn format_range(&self, start: &Numeric, end: &Numeric) -> Vec<FPart> {
        let mut first = self.format(start);
        let mut second = self.format(end);
        if first == second {
            let mut out = vec![FPart {
                kind: "approximatelySign",
                text: APPROXIMATELY_SIGN.to_owned(),
                source: Some("shared"),
                unit: None,
            }];
            for part in &mut first {
                part.source = Some("shared");
            }
            out.extend(first);
            return out;
        }
        // Spec: ECMA-402 §16.5.20 CollapseNumberRange (implementation-
        // defined). When the sign is displayed explicitly and both ends share
        // it, the sign is shown once and the duplicated style affixes are
        // removed, as in "+$2.90–3.10".
        if matches!(self.opt("signDisplay"), "always" | "exceptZero") {
            collapse_explicit_sign(&mut first, &mut second);
        } else {
            // ICU collapses a currency/unit affix shared by both ends into the
            // end of the range ("3–5 €"); prefix affixes stay repeated
            // ("€3 – €5").
            collapse_shared_suffix(&mut first, &second);
        }
        for part in &mut first {
            part.source = Some("startRange");
        }
        for part in &mut second {
            part.source = Some("endRange");
        }
        // The locale's CLDR `miscPatterns` range literal; ICU spaces it when
        // either adjoining part is not a digit run.
        let literal = super::cldr49::range_separator(&self.locale).unwrap_or(RANGE_SEPARATOR);
        let numeric_edge = |part: Option<&FPart>| {
            part.is_some_and(|p| matches!(p.kind, "integer" | "fraction" | "infinity"))
        };
        let separator = if numeric_edge(first.last()) && numeric_edge(second.first())
            || literal.starts_with(' ')
            || literal.ends_with(' ')
        {
            literal.to_owned()
        } else {
            format!(" {literal} ")
        };
        let mut out = first;
        out.push(FPart {
            kind: "literal",
            text: separator,
            source: Some("shared"),
            unit: None,
        });
        out.extend(second);
        out
    }
}

/// Moves a trailing currency/unit affix shared by both range ends onto the
/// end of the range, as ICU's number range formatter does for suffix patterns.
fn collapse_shared_suffix(first: &mut Vec<FPart>, second: &[FPart]) {
    let Some(start) = suffix_start(second) else {
        return;
    };
    let tail = &second[start..];
    if first.len() > tail.len() && first.ends_with(tail) {
        first.truncate(first.len() - tail.len());
    }
}

/// The index where a trailing `[literal] affix` run begins.
fn suffix_start(parts: &[FPart]) -> Option<usize> {
    let mut start = parts.len();
    if !parts.last().is_some_and(is_style_affix) {
        return None;
    }
    start -= 1;
    if start > 0 && parts[start - 1].kind == "literal" {
        start -= 1;
    }
    Some(start)
}

fn is_style_affix(part: &FPart) -> bool {
    matches!(part.kind, "currency" | "unit")
}

/// Removes the repeated sign and style affixes that a range with an explicit
/// sign shares between its two ends.
fn collapse_explicit_sign(first: &mut Vec<FPart>, second: &mut Vec<FPart>) {
    let sign_kind = |parts: &[FPart]| {
        parts
            .first()
            .map(|part| part.kind)
            .filter(|kind| matches!(*kind, "plusSign" | "minusSign"))
    };
    let Some(kind) = sign_kind(first) else {
        return;
    };
    if sign_kind(second) != Some(kind) {
        return;
    }
    second.remove(0);
    // A shared prefix affix stays with the start of the range; a shared suffix
    // affix stays with its end.
    let is_affix = |part: &FPart| matches!(part.kind, "currency" | "percent" | "unit");
    if second.first().is_some_and(is_affix) {
        second.remove(0);
        if second.first().is_some_and(|part| part.kind == "literal") {
            second.remove(0);
        }
    }
    if first.last().is_some_and(is_affix) {
        first.pop();
        if first.last().is_some_and(|part| part.kind == "literal") {
            first.pop();
        }
    }
}

/// The byte range covered by the numeric core of an annotated ICU4X number.
fn numeric_span(spans: &[(usize, usize, &'static str)]) -> Option<(usize, usize)> {
    let numeric = spans
        .iter()
        .filter(|(_, _, name)| matches!(*name, "integer" | "decimal" | "fraction"));
    let start = numeric.clone().map(|(start, _, _)| *start).min()?;
    let end = numeric.map(|(_, end, _)| *end).max()?;
    Some((start, end))
}

/// Flattens ICU4X decimal spans into ECMA-402 integer/group/decimal/
/// fraction parts.
fn push_number_spans(text: &str, spans: &[(usize, usize, &'static str)], out: &mut Vec<FPart>) {
    let mut groups: Vec<(usize, usize)> = spans
        .iter()
        .filter(|(_, _, name)| *name == "group")
        .map(|(start, end, _)| (*start, *end))
        .collect();
    groups.sort_unstable();
    for (start, end, name) in spans {
        match *name {
            "integer" => {
                let mut cursor = *start;
                for (group_start, group_end) in &groups {
                    if *group_start < cursor || *group_end > *end {
                        continue;
                    }
                    if *group_start > cursor {
                        out.push(FPart::new("integer", &text[cursor..*group_start]));
                    }
                    out.push(FPart::new("group", &text[*group_start..*group_end]));
                    cursor = *group_end;
                }
                if cursor < *end {
                    out.push(FPart::new("integer", &text[cursor..*end]));
                }
            }
            "decimal" => out.push(FPart::new("decimal", &text[*start..*end])),
            "fraction" => out.push(FPart::new("fraction", &text[*start..*end])),
            _ => {}
        }
    }
}

/// ICU4X unit display-name data (`icu_experimental::dimension`).
mod units {
    use fixed_decimal::Decimal;
    use icu_experimental::dimension::provider::units::categorized_display_names as names;
    use icu_experimental::dimension::provider::units::display_names::UnitsDisplayNames;
    use icu_locale::Locale;
    use icu_plurals::PluralRules;
    use icu_provider::prelude::*;

    /// Loads a unit pattern payload and reports whether it resolved to the
    /// root locale. ICU4X organizes the unit patterns by *region preference*
    /// (core/extended/outlier), so a marker that lacks the locale's own entry
    /// still returns the `und` pattern; that root answer must not hide the
    /// locale's data in another marker.
    fn load<M>(
        locale: &DataLocale,
        attribute: &DataMarkerAttributes,
    ) -> Option<(DataPayload<M>, bool)>
    where
        M: DataMarker<DataStruct = UnitsDisplayNames<'static>>,
        icu_experimental::provider::Baked: DataProvider<M>,
    {
        let mut metadata = DataRequestMetadata::default();
        metadata.silent = true;
        let response = icu_experimental::provider::Baked
            .load(DataRequest {
                id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attribute, locale),
                metadata,
            })
            .ok()?;
        let from_root = response
            .metadata
            .locale
            .as_ref()
            .is_some_and(|locale| locale.language.is_unknown());
        Some((response.payload, from_root))
    }

    fn render<M>(
        payload: &DataPayload<M>,
        rules: &PluralRules,
        value: &Decimal,
        placeholder: &str,
    ) -> String
    where
        M: DataMarker<DataStruct = UnitsDisplayNames<'static>>,
    {
        payload
            .get()
            .get(value.into(), rules)
            .interpolate((placeholder,))
            .to_string()
    }

    /// The locale's CLDR compound-unit `per` pattern at `width` (`{0}` is the
    /// numerator pattern, `{1}` the denominator name).
    pub(super) fn per_pattern(locale: &Locale, width: &str) -> Option<String> {
        use icu_experimental::dimension::provider::units::essentials::UnitsEssentialsV1;
        let attribute = DataMarkerAttributes::try_from_str(width).ok()?;
        let data_locale = DataLocale::from(&locale.id);
        let mut metadata = DataRequestMetadata::default();
        metadata.silent = true;
        let response: DataResponse<UnitsEssentialsV1> = icu_experimental::provider::Baked
            .load(DataRequest {
                id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                    attribute,
                    &data_locale,
                ),
                metadata,
            })
            .ok()?;
        Some(response.payload.get().per.to_string())
    }

    /// The CLDR unit pattern for `unit` at `width`, selected by the plural
    /// category of `value`, with `placeholder` substituted for the number.
    pub(super) fn pattern(
        locale: &Locale,
        unit: &str,
        width: &str,
        value: &Decimal,
        placeholder: &str,
    ) -> Option<String> {
        let attribute = format!("{width}-{unit}");
        let attribute = DataMarkerAttributes::try_from_str(&attribute).ok()?;
        let data_locale = DataLocale::from(&locale.id);
        let rules = PluralRules::try_new_cardinal(locale.into()).ok()?;
        macro_rules! lookup {
            ($($marker:ident),*) => {{
                let mut root: Option<String> = None;
                $(
                    if let Some((payload, from_root)) = load::<names::$marker>(&data_locale, attribute) {
                        if from_root {
                            root.get_or_insert_with(|| render(&payload, &rules, value, placeholder));
                        } else {
                            return Some(render(&payload, &rules, value, placeholder));
                        }
                    }
                )*
                if let Some(text) = root {
                    return Some(text);
                }
            }};
        }
        match unit {
            "acre" | "hectare" => {
                lookup!(
                    UnitsNamesAreaCoreV1,
                    UnitsNamesAreaExtendedV1,
                    UnitsNamesAreaOutlierV1
                );
            }
            "day" | "hour" | "microsecond" | "millisecond" | "minute" | "month" | "nanosecond"
            | "second" | "week" | "year" => {
                lookup!(
                    UnitsNamesDurationCoreV1,
                    UnitsNamesDurationExtendedV1,
                    UnitsNamesDurationOutlierV1
                );
            }
            "centimeter" | "foot" | "inch" | "kilometer" | "meter" | "mile"
            | "mile-scandinavian" | "millimeter" | "yard" => {
                lookup!(
                    UnitsNamesLengthCoreV1,
                    UnitsNamesLengthExtendedV1,
                    UnitsNamesLengthOutlierV1
                );
            }
            "gram" | "kilogram" | "ounce" | "pound" | "stone" => {
                lookup!(
                    UnitsNamesMassCoreV1,
                    UnitsNamesMassExtendedV1,
                    UnitsNamesMassOutlierV1
                );
            }
            "fluid-ounce" | "gallon" | "liter" | "milliliter" => {
                lookup!(
                    UnitsNamesVolumeCoreV1,
                    UnitsNamesVolumeExtendedV1,
                    UnitsNamesVolumeOutlierV1
                );
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_localized_nan_symbols() {
        assert_eq!(nan_symbol(&icu_locale::locale!("en-US")), "NaN");
        assert_eq!(nan_symbol(&icu_locale::locale!("zh-CN")), "NaN");
        // Reached through the likely-subtag fallback chain (zh-Hant-TW).
        assert_eq!(nan_symbol(&icu_locale::locale!("zh-TW")), "非數值");
        assert_eq!(nan_symbol(&icu_locale::locale!("zh-Hant-HK")), "非數值");
        assert_eq!(nan_symbol(&icu_locale::locale!("ar-EG")), "ليس\u{a0}رقمًا");
        assert_eq!(
            nan_symbol(&icu_locale::locale!("uz-Cyrl-UZ")),
            "ҳақиқий\u{a0}сон\u{a0}эмас"
        );
    }

    #[test]
    fn falls_back_to_cldr_digits_only_where_icu_has_none() {
        assert_eq!(fallback_digits("latn"), None);
        assert_eq!(fallback_digits("arab"), None);
        assert_eq!(fallback_digits("ahom"), Some("𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹"));
        assert_eq!(fallback_digits("fullwide"), Some("０１２３４５６７８９"));
        assert_eq!(
            fallback_digits("tols"),
            Some(
                "\u{11de0}\u{11de1}\u{11de2}\u{11de3}\u{11de4}\u{11de5}\u{11de6}\u{11de7}\u{11de8}\u{11de9}"
            )
        );
        assert_eq!(fallback_digits("unknown"), None);
    }

    fn parts(items: &[(&'static str, &str)]) -> Vec<FPart> {
        items
            .iter()
            .map(|(kind, text)| FPart::new(kind, *text))
            .collect()
    }

    fn texts(parts: &[FPart]) -> Vec<&str> {
        parts.iter().map(|part| part.text.as_str()).collect()
    }

    #[test]
    fn collapses_a_shared_sign_and_prefix_affix() {
        let mut first = parts(&[
            ("plusSign", "+"),
            ("currency", "$"),
            ("integer", "2"),
            ("decimal", "."),
            ("fraction", "90"),
        ]);
        let mut second = parts(&[
            ("plusSign", "+"),
            ("currency", "$"),
            ("integer", "3"),
            ("decimal", "."),
            ("fraction", "10"),
        ]);
        collapse_explicit_sign(&mut first, &mut second);
        assert_eq!(texts(&first), ["+", "$", "2", ".", "90"]);
        assert_eq!(texts(&second), ["3", ".", "10"]);
    }

    #[test]
    fn collapses_a_shared_suffix_affix_onto_the_end() {
        let mut first = parts(&[
            ("plusSign", "+"),
            ("integer", "2"),
            ("literal", "\u{a0}"),
            ("currency", "€"),
        ]);
        let mut second = parts(&[
            ("plusSign", "+"),
            ("integer", "3"),
            ("literal", "\u{a0}"),
            ("currency", "€"),
        ]);
        collapse_explicit_sign(&mut first, &mut second);
        assert_eq!(texts(&first), ["+", "2"]);
        assert_eq!(texts(&second), ["3", "\u{a0}", "€"]);
    }

    #[test]
    fn leaves_mixed_signs_alone() {
        let mut first = parts(&[("plusSign", "+"), ("integer", "2")]);
        let mut second = parts(&[("minusSign", "-"), ("integer", "3")]);
        collapse_explicit_sign(&mut first, &mut second);
        assert_eq!(texts(&first), ["+", "2"]);
        assert_eq!(texts(&second), ["-", "3"]);
    }

    fn unit_format(locale: &str, unit: &str, display: &str) -> String {
        let mut slots = Slots::new();
        slots.insert("dataLocale".to_owned(), locale.to_owned());
        slots.insert("locale".to_owned(), locale.to_owned());
        slots.insert("numberingSystem".to_owned(), "latn".to_owned());
        slots.insert("style".to_owned(), "unit".to_owned());
        slots.insert("unit".to_owned(), unit.to_owned());
        slots.insert("unitDisplay".to_owned(), display.to_owned());
        let formatter = Formatter::new(&slots);
        parts_text(&formatter.format(&Numeric::Finite(Dec::from_f64(987.0))))
    }

    #[test]
    fn compound_units_compose_through_the_locale_per_pattern() {
        // CLDR composes `X-per-Y` as the numerator's unit pattern substituted
        // into the locale's `per` pattern with the denominator's singular name.
        // The `per` text lives in ICU4X's unit essentials data; ICU4X ships no
        // composed compound patterns, so `kilometer-per-hour` must not fall
        // back to a hardcoded `/` join when the locale words the ratio.
        assert_eq!(
            units::per_pattern(&icu_locale::locale!("en"), "long").as_deref(),
            Some("{0} per {1}")
        );
        assert_eq!(
            units::per_pattern(&icu_locale::locale!("de"), "long").as_deref(),
            Some("{0} pro {1}")
        );
        assert_eq!(
            units::per_pattern(&icu_locale::locale!("zh-Hant"), "long").as_deref(),
            Some("每{1} {0}")
        );

        assert_eq!(
            unit_format("en-US", "kilometer-per-hour", "long"),
            "987 kilometers per hour"
        );
        assert_eq!(
            unit_format("de-DE", "kilometer-per-hour", "long"),
            "987 Kilometer pro Stunde"
        );
        assert_eq!(
            unit_format("zh-TW", "kilometer-per-hour", "long"),
            "每小時 987 公里"
        );
    }
}

#[cfg(test)]
mod separator_tests {
    use super::decimal_separator;

    #[test]
    fn decimal_separator_follows_the_numbering_system() {
        assert_eq!(decimal_separator("en-US", "latn"), ".");
        assert_eq!(decimal_separator("ar-SA", "arab"), "\u{066B}");
        assert_eq!(decimal_separator("en-US", "deva"), ".");
    }
}
