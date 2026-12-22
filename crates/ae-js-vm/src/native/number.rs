use super::*;

pub(super) fn number_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    missing: bool,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.1. Absence is +0, while an explicit `undefined`
    // argument converts through ToNumber to NaN. `BigInt` converts through its
    // mathematical value instead of `ToNumber`.
    let n = if missing {
        0.0
    } else if let Some(bigint) = vm.as_bigint(value) {
        bigint.to_f64()
    } else {
        vm.to_number(value)?
    };
    if construct {
        let obj = vm.new_number_box(n)?;
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(Val::number(n))
    }
}

pub(super) fn number_to_fixed<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    digits_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.3.3. Rust's decimal formatting is correctly
    // rounded from the exact binary value; at or above 1e21 the operation
    // delegates to ordinary radix-10 Number-to-String conversion.
    let number = vm.number_of(this)?;
    let digits = vm.to_integer(digits_value)?;
    if !(0.0..=100.0).contains(&digits) {
        return Err(vm.range_error("toFixed digits argument must be between 0 and 100"));
    }
    let digits = usize::try_from(digits as u64).map_err(|_| host("digit conversion"))?;
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    let scaled = number * 10_f64.powi(i32::try_from(digits).map_err(|_| host("digit conversion"))?);
    let text = if number.abs() >= 1e21 {
        value::display_number(number)
    } else if scaled.is_finite() && scaled.fract().abs() == 0.5 {
        // Exact decimal ties choose the larger scaled integer, which is the
        // greater magnitude after the sign is reapplied.
        let mut digits_text = (scaled.abs().floor() + 1.0).to_string();
        if digits_text.ends_with(".0") {
            digits_text.truncate(digits_text.len() - 2);
        }
        while digits_text.len() <= digits {
            digits_text.insert(0, '0');
        }
        let split = digits_text.len().saturating_sub(digits);
        let mut fixed = if number.is_sign_negative() {
            "-".to_owned()
        } else {
            String::new()
        };
        fixed.push_str(&digits_text[..split]);
        if digits != 0 {
            fixed.push('.');
            fixed.push_str(&digits_text[split..]);
        }
        fixed
    } else {
        format!("{number:.digits$}")
    };
    vm.new_string(&text)
}

/// Exponential formatting per ECMA-262 §21.1.3.2/§21.1.3.5: Rust supplies the
/// correctly rounded significand; the exponent gains its mandatory sign.
fn exponential_text(number: f64, digits: usize) -> String {
    // ECMA-262 picks the larger digit sequence on exact ties — round half
    // away from zero — where Rust's formatter rounds half to even. The exact
    // decimal expansion of a double is finite, so one extra digit beyond the
    // rounding position decides the direction exactly; no tie detection is
    // needed because ties and above-halves round the same way.
    // Precision past the longest possible exact expansion (767 significant
    // digits for a double) means the formatter never rounds at all — every
    // digit is the true expansion, zero-padded after its end.
    let wide = format!("{:.*e}", digits + 770, number);
    let Some(pos) = wide.find('e') else {
        return wide;
    };
    let (mantissa, exponent) = wide.split_at(pos);
    let exponent = &exponent[1..];
    let negative = mantissa.starts_with('-');
    let mantissa_digits: String = mantissa.chars().filter(|ch| ch.is_ascii_digit()).collect();
    // Significant positions are digits + 1 for the result plus the extra
    // rounding digit — the count is exact because leading zeros never occur
    // in exponent notation.
    let keep = digits + 1;
    let mut sig: Vec<u8> = mantissa_digits.bytes().take(keep).collect();
    while sig.len() < keep {
        sig.push(b'0');
    }
    let round_digit = mantissa_digits
        .as_bytes()
        .get(keep)
        .copied()
        .unwrap_or(b'0');
    let mut exp_adjust = 0i64;
    if round_digit >= b'5' {
        let mut idx = sig.len();
        loop {
            if idx == 0 {
                sig.insert(0, b'1');
                sig.pop();
                exp_adjust = 1;
                break;
            }
            idx -= 1;
            if sig[idx] == b'9' {
                sig[idx] = b'0';
            } else {
                sig[idx] += 1;
                break;
            }
        }
    }
    let mut rounded = String::new();
    if negative {
        rounded.push('-');
    }
    rounded.push(sig[0] as char);
    if digits > 0 {
        rounded.push('.');
        for ch in &sig[1..] {
            rounded.push(*ch as char);
        }
    }
    let exp_value: i64 = exponent.parse().unwrap_or(0) + exp_adjust;
    if exp_value < 0 {
        format!("{rounded}e{exp_value}")
    } else {
        format!("{rounded}e+{exp_value}")
    }
}

pub(super) fn number_to_exponential<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    digits_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let number = vm.number_of(this)?;
    // ECMA-262 §21.1.3.6: the sign test is `x < 0` — negative zero formats
    // through the positive path, so normalize it away up front.
    let number = if number == 0.0 { 0.0 } else { number };
    if vm.is_undefined(digits_value) {
        // No digit count: NaN and infinity short-circuit through the ordinary
        // string conversion, then the exact-fraction search runs.
        if number.is_nan() {
            return vm.new_string("NaN");
        }
        if !number.is_finite() {
            return vm.new_string(if number.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            });
        }
        let mut digits = 0usize;
        let mut text = exponential_text(number, digits);
        while digits < 100 && text.parse::<f64>().unwrap_or(f64::NAN) != number {
            digits += 1;
            text = exponential_text(number, digits);
        }
        return vm.new_string(&text);
    }
    // ECMA-262 §21.1.3.6 ordering with an argument present: ToInteger first,
    // range validation next, and only then the NaN/infinity shortcuts.
    let digits = vm.to_integer(digits_value)?;
    // NaN short-circuits ahead of the range validation — the conversion is
    // still observable, but an out-of-range count never throws for NaN.
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if !number.is_finite() {
        return vm.new_string(if number.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        });
    }
    if !(0.0..=100.0).contains(&digits) {
        return Err(vm.range_error("toExponential digits argument must be between 0 and 100"));
    }
    let digits = usize::try_from(digits as u64).map_err(|_| host("digit conversion"))?;
    vm.new_string(&exponential_text(number, digits))
}

pub(super) fn number_to_precision<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    precision_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let number = vm.number_of(this)?;
    // Negative zero formats through the positive path — see toExponential.
    let number = if number == 0.0 { 0.0 } else { number };
    if vm.is_undefined(precision_value) {
        return vm.new_string(&value::display_number(number));
    }
    // ECMA-262 §21.1.3.5 ordering: the precision converts through
    // ToIntegerOrInfinity BEFORE the NaN test, the range validation follows
    // it, and the infinity shortcut comes last — every step observable.
    let precision = vm.to_integer(precision_value)?;
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if !number.is_finite() {
        return vm.new_string(if number.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        });
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(vm.range_error("toPrecision argument must be between 1 and 100"));
    }
    let precision = usize::try_from(precision as u64).map_err(|_| host("precision conversion"))?;
    // ECMA-262 §21.1.3.5: decimal notation while the decimal exponent sits in
    // [-6, precision), exponential otherwise.
    let exp = if number == 0.0 {
        0i32
    } else {
        number.abs().log10().floor() as i32
    };
    let text = if exp < -6 || exp >= precision as i32 {
        exponential_text(number, precision.saturating_sub(1))
    } else {
        let fraction = (precision as i32 - 1 - exp).max(0) as usize;
        let mut fixed = format!("{number:.fraction$}");
        if fraction == 0 && precision > 1 && fixed.len() < precision {
            // Significant trailing zeros pad to the precision.
            if !fixed.contains('.') {
                fixed.push('.');
            }
            while fixed.replace('-', "").len() < precision + 1 {
                fixed.push('0');
            }
        }
        fixed
    };
    vm.new_string(&text)
}

pub(super) fn number_to_string_impl<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    radix_value: Val<'gc>,
    missing_radix: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.3.6. The receiver is the Number primitive or
    // wrapper value; only the radix argument is converted.
    let number = vm.number_of(this)?;
    let radix = if missing_radix || vm.is_undefined(radix_value) {
        // Spec: ECMA-262 §21.1.3.6 step 3 — radix undefined means decimal,
        // whether the argument was omitted or passed explicitly.
        10
    } else {
        let converted = vm.to_integer(radix_value)?;
        if !(2.0..=36.0).contains(&converted) {
            return Err(vm.range_error("radix must be between 2 and 36"));
        }
        u32::try_from(converted as u64).map_err(|_| host("radix conversion"))?
    };
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if number == f64::INFINITY {
        return vm.new_string("Infinity");
    }
    if number == f64::NEG_INFINITY {
        return vm.new_string("-Infinity");
    }
    if radix == 10 {
        return vm.new_string(&value::display_number(number));
    }
    if number == 0.0 {
        return vm.new_string("0");
    }
    let negative = number.is_sign_negative();
    let magnitude = number.abs();
    let integer = magnitude.trunc();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if integer != 0.0 {
        let bigint = BigInt::from_number(integer).ok_or_else(|| host("integer conversion"))?;
        out.push_str(&bigint.to_string_radix(radix));
    } else {
        out.push('0');
    }
    let mut fraction = magnitude.fract();
    if fraction != 0.0 {
        out.push('.');
        // Enough significant digits to represent the binary double in the
        // requested radix; terminate early for exactly representable values.
        let digits = (54.0 / f64::from(radix).log2()).ceil() as usize + 1;
        for _ in 0..digits {
            fraction *= f64::from(radix);
            let digit = fraction.floor();
            let digit = u32::try_from(digit as u64).map_err(|_| host("radix digit"))?;
            out.push(char::from_digit(digit, radix).ok_or_else(|| host("radix digit"))?);
            fraction -= f64::from(digit);
            if fraction == 0.0 {
                break;
            }
        }
    }
    vm.new_string(&out)
}
