use super::*;

pub(super) fn math_fold<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    seed: f64,
    fold: fn(f64, f64) -> f64,
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §21.3.2.21-22 steps 2-3: every argument coerces before the
    // fold begins — a NaN anywhere still runs later valueOf side effects.
    let mut coerced = Vec::with_capacity(args.len());
    for arg in args {
        coerced.push(vm.to_number(*arg)?);
    }
    let mut acc = seed;
    for n in coerced {
        if n.is_nan() {
            return Ok(Val::number(f64::NAN));
        }
        acc = fold(acc, n);
    }
    Ok(Val::number(acc))
}

/// ECMA-262 §21.3.2.25 `Math.min` step 4: -0 is smaller than +0. `f64::min`
/// may return either zero, and the choice differs between processors.
pub(super) fn math_min(a: f64, b: f64) -> f64 {
    if a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

/// ECMA-262 §21.3.2.24 `Math.max` step 4: +0 is larger than -0.
pub(super) fn math_max(a: f64, b: f64) -> f64 {
    if a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// ECMA-262 §21.3.2.28 `Math.sign`: NaN and the signed zeros pass through
/// exactly; every other value collapses to ±1.
pub(super) fn math_sign(n: f64) -> f64 {
    if n.is_nan() || n == 0.0 {
        return n;
    }
    if n < 0.0 { -1.0 } else { 1.0 }
}

/// ECMA-262 §21.3.2.16 `Math.hypot`: variadic square root of the sum of
/// squares. Any infinite argument makes the result infinite regardless of
/// NaN siblings; otherwise NaN propagates. Scaling by the maximum magnitude
/// avoids overflow in the intermediate squares.
pub(super) fn math_hypot<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §21.3.2.17 step 2: every argument coerces before any result
    // is computed — an infinite or NaN input never skips later valueOf side
    // effects.
    let mut values = Vec::with_capacity(args.len());
    let mut has_nan = false;
    let mut has_infinity = false;
    for arg in args {
        let n = vm.to_number(*arg)?;
        if n.is_infinite() {
            has_infinity = true;
        } else if n.is_nan() {
            has_nan = true;
        }
        values.push(n.abs());
    }
    if has_infinity {
        return Ok(Val::number(f64::INFINITY));
    }
    if has_nan {
        return Ok(Val::number(f64::NAN));
    }
    let max = values.iter().copied().fold(0.0f64, f64::max);
    if max == 0.0 {
        return Ok(Val::number(0.0));
    }
    let sum: f64 = values.iter().map(|v| (v / max) * (v / max)).sum();
    Ok(Val::number(max * sum.sqrt()))
}

/// Exact mathematical summation of finite nonzero-or-zero `f64` values —
/// the `Math.sumPrecise` core. Each input decomposes into a mantissa and a
/// bit position inside a sign-magnitude fixed-point accumulator whose quantum
/// is the smallest subnormal (2^-1074), so the running total is exact at
/// every step; only the final conversion rounds, once, to nearest-even.
pub(crate) fn exact_sum_f64(values: &[f64]) -> f64 {
    const LIMBS: usize = 36; // 2304 bits — positions 0..2303, quantum 2^-1074
    fn add_at(mag: &mut [u64], idx: usize, v: u64) {
        if idx >= mag.len() {
            return;
        }
        let (sum, mut carry) = mag[idx].overflowing_add(v);
        mag[idx] = sum;
        let mut i = idx + 1;
        while carry && i < mag.len() {
            let (next, c) = mag[i].overflowing_add(1);
            mag[i] = next;
            carry = c;
            i += 1;
        }
    }
    fn add_shifted(mag: &mut [u64], m: u64, low_pos: i32) {
        let limb = (low_pos / 64) as usize;
        let off = (low_pos % 64) as u32;
        add_at(mag, limb, m << off);
        if off != 0 {
            let hi = m >> (64 - off);
            if hi != 0 {
                add_at(mag, limb + 1, hi);
            }
        }
    }
    fn cmp_mag(a: &[u64], b: &[u64]) -> core::cmp::Ordering {
        for i in (0..a.len()).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        core::cmp::Ordering::Equal
    }
    fn sub_mag(a: &mut [u64], b: &[u64]) {
        let mut borrow = false;
        for i in 0..a.len() {
            let (d1, b1) = a[i].overflowing_sub(b[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            a[i] = d2;
            borrow = b1 || b2;
        }
    }
    let mut pos = [0u64; LIMBS];
    let mut neg = [0u64; LIMBS];
    for &v in values {
        if v == 0.0 {
            continue;
        }
        let bits = v.to_bits();
        let raw_e = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & 0xf_ffff_ffff_ffff;
        let (m, low_pos) = if raw_e == 0 {
            // Subnormal: value is exactly `frac` quanta.
            (frac, 0i32)
        } else {
            // Normal: value = m * 2^(raw_e - 1075), so the mantissa's low bit
            // sits at quantum position raw_e - 1.
            ((1u64 << 52) | frac, raw_e - 1)
        };
        if (bits >> 63) != 0 {
            add_shifted(&mut neg, m, low_pos);
        } else {
            add_shifted(&mut pos, m, low_pos);
        }
    }
    let (mut mag, sign) = match cmp_mag(&pos, &neg) {
        core::cmp::Ordering::Greater => {
            let mut m = pos;
            sub_mag(&mut m, &neg);
            (m, false)
        }
        core::cmp::Ordering::Less => {
            let mut m = neg;
            sub_mag(&mut m, &pos);
            (m, true)
        }
        core::cmp::Ordering::Equal => ([0u64; LIMBS], false),
    };
    let _ = &mut mag;
    // Highest set bit across the magnitude.
    let mut top: Option<usize> = None;
    for i in (0..LIMBS).rev() {
        if mag[i] != 0 {
            top = Some(i * 64 + (63 - mag[i].leading_zeros() as usize));
            break;
        }
    }
    let Some(mut h) = top else {
        // Exact zero — the caller decides the sign; positive here means the
        // magnitudes cancelled.
        return if sign { -0.0 } else { 0.0 };
    };
    let bit_at = |mag: &[u64], p: usize| -> bool { (mag[p / 64] >> (p % 64)) & 1 == 1 };
    // Round at ulp position max(h - 52, 0) with round-half-even.
    let ulp = h.saturating_sub(52);
    if ulp > 0 {
        let guard = bit_at(&mag, ulp - 1);
        let mut sticky = false;
        for p in 0..ulp.saturating_sub(1) {
            if bit_at(&mag, p) {
                sticky = true;
                break;
            }
        }
        let even_bit = bit_at(&mag, ulp);
        if guard && (sticky || even_bit) {
            add_at(&mut mag, ulp / 64, 1u64 << (ulp % 64));
            // The increment may carry into a new top bit.
            for i in (0..LIMBS).rev() {
                if mag[i] != 0 {
                    h = i * 64 + (63 - mag[i].leading_zeros() as usize);
                    break;
                }
            }
        }
    }
    let exponent = h as i32 - 1074;
    if exponent > 1023 {
        return if sign {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let negative = sign;
    if exponent >= -1022 {
        // Normal: 53-bit significand with its top bit at position h.
        let mut sig: u64 = 0;
        for p in (h.saturating_sub(52)..=h).rev() {
            sig <<= 1;
            if bit_at(&mag, p) {
                sig |= 1;
            }
        }
        // Rounding may have carried the significand to 54 bits — shift down.
        let (sig, exponent) = if sig >> 53 != 0 {
            (sig >> 1, exponent + 1)
        } else {
            (sig, exponent)
        };
        if exponent > 1023 {
            return if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        let field = ((exponent + 1023) as u64) << 52;
        let bits = ((u64::from(negative)) << 63) | field | (sig & 0xf_ffff_ffff_ffff);
        f64::from_bits(bits)
    } else {
        // Subnormal range: the accumulator integer IS the exact quantum
        // count, and the round position never rises above zero here.
        let mut field: u64 = 0;
        for p in (0..=h.min(51)).rev() {
            field <<= 1;
            if bit_at(&mag, p) {
                field |= 1;
            }
        }
        let bits = ((u64::from(negative)) << 63) | field;
        f64::from_bits(bits)
    }
}

pub(super) fn round_half_up(n: f64) -> f64 {
    if !n.is_finite() {
        return n;
    }
    // ECMA-262 §21.3.2.28: half away from −∞, and every input in
    // [-0.5, -0] rounds to −0 — the exact −0 input included, which IEEE
    // equality would otherwise slip past the range test into +0.
    if (-0.5..0.0).contains(&n) || n == 0.0 && n.is_sign_negative() {
        return -0.0;
    }
    // Above 2^52 the input is already integral.
    if n.abs() >= 4503599627370496.0 {
        return n;
    }
    // floor(x + 0.5) is not the spec operation — the addition itself rounds
    // at values like 0.5 - ε/4 and flips the result. Splitting into integer
    // and fraction keeps every step exact, and the half case breaks toward
    // +∞ as required (ECMA-262 §21.3.2.28 step 3).
    let floor = n.floor();
    let frac = n - floor;
    if frac > 0.5 {
        floor + 1.0
    } else if frac < 0.5 {
        floor
    } else {
        n.ceil()
    }
}

#[cfg(test)]
mod tests {
    use super::{math_max, math_min};

    #[test]
    fn min_and_max_order_the_signed_zeros() {
        for (a, b) in [(-0.0, 0.0), (0.0, -0.0)] {
            assert!(math_min(a, b).is_sign_negative());
            assert!(math_max(a, b).is_sign_positive());
        }
        assert!(math_min(0.0, 0.0).is_sign_positive());
        assert!(math_max(-0.0, -0.0).is_sign_negative());
        assert_eq!(math_min(-1.0, 0.0), -1.0);
        assert_eq!(math_max(-1.0, 0.0), 0.0);
    }
}
