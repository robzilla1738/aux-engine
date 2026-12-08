//! `Intl.PluralRules` — ECMA-402 §17 (PluralRules Objects), backed by the
//! CLDR plural rules in `icu_plurals`.

use ae_gc::{Gc, GcError};
use fixed_decimal::Decimal;
use icu_locale::Locale;
use icu_plurals::{PluralCategory, PluralRuleType, PluralRules, PluralRulesWithRanges};

use super::digits::Dec;
use super::number::{DigitOptions, define_resolved, set_digit_options};
use super::{
    Boot, Call, N_INTL_BASE, Slots, array_from_strings, canonicalize_locale_list,
    coerce_options_to_object, create_instance, get_locale_matcher, get_string_option,
    require_slots, resolve_locale, set_slots, slot, supported_locales_of,
};
use crate::cell::JsCell;
use crate::exec::{Fail, Interp, Val};

pub(crate) const SVC_PLURAL_RULES: u32 = 3;
const N_BASE: u32 = N_INTL_BASE + 300;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_SELECT: u32 = N_BASE + 2;
const N_SELECT_RANGE: u32 = N_BASE + 3;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 4;
pub(super) const N_END: u32 = N_BASE + 100;

/// Installs `Intl.PluralRules` (ECMA-402 §17.2–§17.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "PluralRules", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.PluralRules")?;
    boot.method(proto, "select", 1, N_SELECT)?;
    boot.method(proto, "selectRange", 2, N_SELECT_RANGE)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

fn category_name(category: PluralCategory) -> &'static str {
    match category {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        PluralCategory::Other => "other",
    }
}

fn rule_type(slots: &Slots) -> PluralRuleType {
    if slot(slots, "type") == "ordinal" {
        PluralRuleType::Ordinal
    } else {
        PluralRuleType::Cardinal
    }
}

fn data_locale(slots: &Slots) -> Locale {
    slot(slots, "dataLocale")
        .parse::<Locale>()
        .unwrap_or(Locale::UNKNOWN)
}

/// The formatted digits of `value` as plural operands source.
///
/// Spec: ECMA-402 §17.5.2 ResolvePlural steps 4–6 (FormatNumericToString,
/// then PluralRuleSelect over the formatted string).
pub(crate) fn operand_decimal(slots: &Slots, value: f64) -> Decimal {
    let rounded = DigitOptions::from_slots(slots).round(&Dec::from_f64(value.abs()));
    let text = if rounded.fraction.is_empty() {
        rounded.integer
    } else {
        format!("{}.{}", rounded.integer, rounded.fraction)
    };
    text.parse::<Decimal>().unwrap_or_else(|_| Decimal::from(0))
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §17.1.1 Intl.PluralRules ( [ locales [ , options ] ] ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.PluralRules constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_PLURAL_RULES, "PluralRules")?;
            let requested = canonicalize_locale_list(vm, c.arg(0))?;
            let options = coerce_options_to_object(vm, c.arg(1))?;
            get_locale_matcher(vm, options)?;
            let kind = get_string_option(vm, options, "type", &["cardinal", "ordinal"])?
                .unwrap_or_else(|| "cardinal".to_owned());
            let notation = get_string_option(
                vm,
                options,
                "notation",
                &["standard", "scientific", "engineering", "compact"],
            )?
            .unwrap_or_else(|| "standard".to_owned());
            let compact_display =
                get_string_option(vm, options, "compactDisplay", &["short", "long"])?
                    .unwrap_or_else(|| "short".to_owned());
            let resolved = resolve_locale(&requested, &[], &[], &|_, _| Vec::new());
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), resolved.locale);
            slots.insert("dataLocale".to_owned(), resolved.data_locale);
            slots.insert("type".to_owned(), kind);
            set_digit_options(vm, &mut slots, options, 0.0, 3.0, notation == "compact")?;
            if notation == "compact" {
                slots.insert("compactDisplay".to_owned(), compact_display);
            }
            slots.insert("notation".to_owned(), notation);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §17.3.3 Intl.PluralRules.prototype.select.
        N_SELECT => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_PLURAL_RULES,
                "Intl.PluralRules.prototype.select",
            )?;
            let number = vm.to_number(c.arg(0))?;
            let category = if number.is_finite() {
                let Ok(rules) =
                    PluralRules::try_new((&data_locale(&slots)).into(), rule_type(&slots).into())
                else {
                    return Err(crate::exec::host("plural rules data is unavailable"));
                };
                category_name(rules.category_for(&operand_decimal(&slots, number)))
            } else {
                "other"
            };
            vm.new_string(category)
        }
        // Spec: §17.3.4 Intl.PluralRules.prototype.selectRange with §17.5.4
        // ResolvePluralRange.
        N_SELECT_RANGE => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_PLURAL_RULES,
                "Intl.PluralRules.prototype.selectRange",
            )?;
            if vm.is_undefined(c.arg(0)) || vm.is_undefined(c.arg(1)) {
                return Err(vm.type_error("selectRange requires a start and an end"));
            }
            let start = vm.to_number(c.arg(0))?;
            let end = vm.to_number(c.arg(1))?;
            if start.is_nan() || end.is_nan() {
                return Err(vm.range_error("selectRange does not accept NaN"));
            }
            let Ok(rules) = PluralRulesWithRanges::try_new(
                (&data_locale(&slots)).into(),
                rule_type(&slots).into(),
            ) else {
                return Err(crate::exec::host("plural range data is unavailable"));
            };
            let category = |value: f64| {
                if value.is_finite() {
                    rules.rules().category_for(&operand_decimal(&slots, value))
                } else {
                    PluralCategory::Other
                }
            };
            let (first, second) = (category(start), category(end));
            vm.new_string(category_name(rules.resolve_range(first, second)))
        }
        // Spec: §17.3.5 Intl.PluralRules.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_PLURAL_RULES,
                "Intl.PluralRules.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            define_resolved(
                vm,
                object,
                &slots,
                &[
                    "locale",
                    "type",
                    "notation",
                    "compactDisplay",
                    "minimumIntegerDigits",
                    "minimumFractionDigits",
                    "maximumFractionDigits",
                    "minimumSignificantDigits",
                    "maximumSignificantDigits",
                ],
            )?;
            let Ok(rules) =
                PluralRules::try_new((&data_locale(&slots)).into(), rule_type(&slots).into())
            else {
                return Err(crate::exec::host("plural rules data is unavailable"));
            };
            let present: Vec<PluralCategory> = rules.categories().collect();
            let categories: Vec<String> = [
                PluralCategory::Zero,
                PluralCategory::One,
                PluralCategory::Two,
                PluralCategory::Few,
                PluralCategory::Many,
                PluralCategory::Other,
            ]
            .into_iter()
            .filter(|category| present.contains(category))
            .map(|category| category_name(category).to_owned())
            .collect();
            let array = array_from_strings(vm, &categories)?;
            vm.create_data_str(object, "pluralCategories", array)?;
            define_resolved(
                vm,
                object,
                &slots,
                &[
                    "roundingIncrement",
                    "roundingMode",
                    "roundingPriority",
                    "trailingZeroDisplay",
                ],
            )?;
            Ok(object)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.PluralRules native {id}"
        ))),
    }
}
