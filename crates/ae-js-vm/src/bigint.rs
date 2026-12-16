//! Arbitrary-precision signed integers for the ECMAScript `BigInt` type.
//!
//! Spec: ECMA-262 §6.1.6.2 (the BigInt value domain and its arithmetic:
//! `BigInt::add`, `subtract`, `multiply`, `divide`, `remainder`, `exponentiate`,
//! `leftShift`, `signedRightShift`, `bitwiseAND`/`OR`/`XOR`, `lessThan`, `equal`,
//! and `toString`). Values are a sign plus a little-endian magnitude of `u64`
//! limbs with no trailing zero limbs; zero is the empty magnitude and is never
//! negative, so `-0n` is just `0n`.

use std::cmp::Ordering;
use std::fmt::Write as _;

/// Largest retained magnitude, in bits. Operations past this raise `RangeError`
/// in the VM instead of growing a value without bound from script input.
const MAX_BITS: usize = 1 << 20;

/// One `BigInt` mathematical value (ECMA-262 §6.1.6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BigInt {
    negative: bool,
    mag: Vec<u64>,
}

/// A `BigInt` exponent or shift count has no usable machine value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BigIntError {
    /// `**` with a negative exponent (ECMA-262 §6.1.6.2.11 step 3).
    NegativeExponent,
    /// The result would exceed [`MAX_BITS`].
    TooLarge,
}

impl BigInt {
    /// `0n`
    #[must_use]
    pub(crate) fn zero() -> Self {
        Self {
            negative: false,
            mag: Vec::new(),
        }
    }

    /// `1n`
    #[must_use]
    pub(crate) fn one() -> Self {
        Self {
            negative: false,
            mag: vec![1],
        }
    }

    /// Stable FNV-1a hash of the normalized `(sign, magnitude)` representation.
    #[must_use]
    pub(crate) fn fnv_hash(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h = (FNV_OFFSET ^ u64::from(self.negative)).wrapping_mul(FNV_PRIME);
        for limb in &self.mag {
            for byte in limb.to_le_bytes() {
                h = (h ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
        }
        h
    }

    fn from_mag(negative: bool, mut mag: Vec<u64>) -> Self {
        while mag.last() == Some(&0) {
            mag.pop();
        }
        Self {
            negative: negative && !mag.is_empty(),
            mag,
        }
    }

    /// Unsigned 64-bit residue, including `2^63`.
    #[must_use]
    pub(crate) fn from_u64(value: u64) -> Self {
        if value == 0 {
            Self::zero()
        } else {
            Self::from_mag(false, vec![value])
        }
    }

    /// Two's-complement `i64`. `i64::MIN` is `-(2^63)`.
    #[must_use]
    pub(crate) fn from_i64(value: i64) -> Self {
        if value < 0 {
            let magnitude = if value == i64::MIN {
                1_u64 << 63
            } else {
                value.unsigned_abs()
            };
            Self::from_mag(true, vec![magnitude])
        } else {
            Self::from_u64(u64::try_from(value).unwrap_or(0))
        }
    }

    #[must_use]
    pub(crate) fn is_zero(&self) -> bool {
        self.mag.is_empty()
    }

    /// Parse a `BigInt` literal body: decimal digits, or a `0x`/`0o`/`0b` run
    /// (either case), with `_` already removed by the lexer. Literals carry no
    /// sign. Spec: ECMA-262 §12.8.3.2 (`NumericValue` of a `BigIntLiteral`).
    #[must_use]
    pub(crate) fn parse_literal(text: &str) -> Option<Self> {
        let (radix, digits) = radix_digits(text)?;
        Self::from_digits(radix, digits)
    }

    /// `StringToBigInt` (ECMA-262 §7.1.14): trim, an empty string is `0n`, a
    /// sign is decimal-only, and any non digit fails. `None` is the spec's
    /// NaN-like failure result.
    #[must_use]
    pub(crate) fn parse_string(text: &str) -> Option<Self> {
        let trimmed = text.trim_matches(|c: char| {
            c.is_whitespace() || c == '\u{feff}' || c == '\u{2028}' || c == '\u{2029}'
        });
        if trimmed.is_empty() {
            return Some(Self::zero());
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            return Self::from_digits(10, rest).map(|v| v.neg());
        }
        let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
        if trimmed.starts_with('+') && !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Self::parse_literal(digits)
    }

    fn from_digits(radix: u64, digits: &str) -> Option<Self> {
        if digits.is_empty() {
            return None;
        }
        let mut mag: Vec<u64> = Vec::new();
        for ch in digits.chars() {
            let digit = u64::from(ch.to_digit(16)?);
            if digit >= radix {
                return None;
            }
            mag = mag_mul_small(&mag, radix);
            mag = mag_add_small(&mag, digit);
            if mag.len() * 64 > MAX_BITS {
                return None;
            }
        }
        Some(Self::from_mag(false, mag))
    }

    /// Signed decimal used by the realm snapshot. Not a script surface.
    #[must_use]
    pub(crate) fn to_signed_decimal(&self) -> String {
        self.to_string_radix10()
    }

    /// `BigInt::toString` at radix 10 (ECMA-262 §6.1.6.2.26).
    #[must_use]
    pub(crate) fn to_string_radix10(&self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        let mut mag = self.mag.clone();
        let mut chunks: Vec<u64> = Vec::new();
        while !mag.is_empty() {
            chunks.push(mag_div_small(&mut mag, 1_000_000_000));
        }
        let mut out = if self.negative {
            "-".to_owned()
        } else {
            String::new()
        };
        let mut first = true;
        for chunk in chunks.iter().rev() {
            if first {
                out.push_str(&chunk.to_string());
                first = false;
            } else {
                let _ = write!(out, "{chunk:09}");
            }
        }
        out
    }

    /// Spec: ECMA-262 §6.1.6.2.26 (BigInt::toString), for radices 2 through 36.
    pub(crate) fn to_string_radix(&self, radix: u32) -> String {
        if radix == 10 {
            return self.to_string_radix10();
        }
        if self.is_zero() {
            return "0".to_owned();
        }

        let mut digits = if radix.is_power_of_two() {
            self.power_of_two_digits(radix)
        } else {
            let radix = u64::from(radix);
            let mut divisor = radix;
            let mut width = 1;
            // Take as many digits as a single word-sized division yields.
            while let Some(next) = divisor.checked_mul(radix) {
                divisor = next;
                width += 1;
            }
            let mut mag = self.mag.clone();
            let mut digits = Vec::new();
            while !mag.is_empty() {
                let mut chunk = mag_div_small(&mut mag, divisor);
                for _ in 0..width {
                    digits.push(radix_digit(chunk % radix));
                    chunk /= radix;
                    if chunk == 0 && mag.is_empty() {
                        break;
                    }
                }
            }
            digits
        };
        if self.negative {
            digits.push(b'-');
        }
        digits.into_iter().rev().map(char::from).collect()
    }

    fn power_of_two_digits(&self, radix: u32) -> Vec<u8> {
        let width = radix.trailing_zeros();
        let mask = u128::from(radix - 1);
        let mut bits = 0;
        let mut pending = 0;
        let mut digits = Vec::new();
        for word in &self.mag {
            pending |= u128::from(*word) << bits;
            bits += u64::BITS;
            while bits >= width {
                digits.push(radix_digit(low_u64(pending & mask)));
                pending >>= width;
                bits -= width;
            }
        }
        if pending != 0 {
            digits.push(radix_digit(low_u64(pending)));
        }
        while digits.last() == Some(&b'0') {
            digits.pop();
        }
        digits
    }

    /// Display, `Number::toString`-style, without the literal `n` suffix.
    #[must_use]
    pub(crate) fn display(&self) -> String {
        self.to_string_radix10()
    }

    #[must_use]
    pub(crate) fn neg(&self) -> Self {
        Self::from_mag(!self.negative, self.mag.clone())
    }

    /// Mathematical comparison (ECMA-262 §6.1.6.2.12 `lessThan`).
    #[must_use]
    pub(crate) fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => cmp_mag(&self.mag, &other.mag),
            (true, true) => cmp_mag(&other.mag, &self.mag),
        }
    }

    /// `BigInt::add` (ECMA-262 §6.1.6.2.2).
    #[must_use]
    pub(crate) fn add(&self, other: &Self) -> Self {
        if self.negative == other.negative {
            Self::from_mag(self.negative, add_mag(&self.mag, &other.mag))
        } else {
            match cmp_mag(&self.mag, &other.mag) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => Self::from_mag(self.negative, sub_mag(&self.mag, &other.mag)),
                Ordering::Less => Self::from_mag(other.negative, sub_mag(&other.mag, &self.mag)),
            }
        }
    }

    /// `BigInt::subtract` (ECMA-262 §6.1.6.2.3).
    #[must_use]
    pub(crate) fn sub(&self, other: &Self) -> Self {
        self.add(&other.neg())
    }

    /// `BigInt::multiply` (ECMA-262 §6.1.6.2.4).
    #[must_use]
    pub(crate) fn mul(&self, other: &Self) -> Self {
        Self::from_mag(
            self.negative != other.negative,
            mul_mag(&self.mag, &other.mag),
        )
    }

    /// Truncating quotient and remainder (`BigInt::divide` / `remainder`,
    /// ECMA-262 §6.1.6.2.5–6). `None` when the divisor is `0n`; the caller
    /// turns that into the spec `RangeError`. The remainder takes the
    /// dividend's sign.
    #[must_use]
    pub(crate) fn divmod(&self, other: &Self) -> Option<(Self, Self)> {
        if other.is_zero() {
            return None;
        }
        let (quotient, remainder) = divmod_mag(&self.mag, &other.mag);
        Some((
            Self::from_mag(self.negative != other.negative, quotient),
            Self::from_mag(self.negative, remainder),
        ))
    }

    /// `BigInt::exponentiate` (ECMA-262 §6.1.6.2.11).
    ///
    /// # Errors
    /// [`BigIntError::NegativeExponent`] for a negative exponent, matching the
    /// spec `RangeError`, and [`BigIntError::TooLarge`] past [`MAX_BITS`].
    pub(crate) fn pow(&self, exponent: &Self) -> Result<Self, BigIntError> {
        if exponent.negative {
            return Err(BigIntError::NegativeExponent);
        }
        let Some(mut exp) = exponent.to_u64() else {
            return Err(BigIntError::TooLarge);
        };
        let bits = exp.saturating_mul(u64::try_from(bit_len(&self.mag).max(1)).unwrap_or(u64::MAX));
        if bits > MAX_BITS as u64 && self.mag.len() > 1 {
            return Err(BigIntError::TooLarge);
        }
        let mut result = Self::one();
        let mut base = self.clone();
        while exp > 0 {
            if exp & 1 == 1 {
                result = result.mul(&base);
            }
            exp >>= 1;
            if exp > 0 {
                base = base.mul(&base);
            }
            if bit_len(&result.mag) > MAX_BITS || bit_len(&base.mag) > MAX_BITS {
                return Err(BigIntError::TooLarge);
            }
        }
        Ok(result)
    }

    /// `BigInt::leftShift` (ECMA-262 §6.1.6.2.8). A negative count shifts right.
    ///
    /// # Errors
    /// [`BigIntError::TooLarge`] when the result would exceed [`MAX_BITS`].
    pub(crate) fn shl(&self, count: &Self) -> Result<Self, BigIntError> {
        if count.negative {
            return self.shr(&count.neg());
        }
        let amount = count.to_usize().ok_or(BigIntError::TooLarge)?;
        if bit_len(&self.mag).saturating_add(amount) > MAX_BITS && !self.is_zero() {
            return Err(BigIntError::TooLarge);
        }
        Ok(Self::from_mag(self.negative, shl_mag(&self.mag, amount)))
    }

    /// `BigInt::signedRightShift` (ECMA-262 §6.1.6.2.10), flooring toward
    /// negative infinity so `-1n >> 100n` is `-1n`.
    ///
    /// # Errors
    /// [`BigIntError::TooLarge`] when a negative count would shift left past
    /// [`MAX_BITS`].
    pub(crate) fn shr(&self, count: &Self) -> Result<Self, BigIntError> {
        if count.negative {
            return self.shl(&count.neg());
        }
        let amount = count.to_usize().unwrap_or(usize::MAX);
        if !self.negative {
            let amount = amount.min(bit_len(&self.mag));
            return Ok(Self::from_mag(false, shr_mag(&self.mag, amount)));
        }
        let capped = amount.min(bit_len(&self.mag));
        let shifted = shr_mag(&self.mag, capped);
        let lost = amount > capped && !self.is_zero() || (0..capped).any(|i| mag_bit(&self.mag, i));
        if lost {
            Ok(Self::from_mag(true, mag_add_small(&shifted, 1)))
        } else {
            Ok(Self::from_mag(true, shifted))
        }
    }

    /// `~x` is `-x - 1n` (`BigInt::bitwiseNOT`, ECMA-262 §6.1.6.2.21).
    #[must_use]
    pub(crate) fn bit_not(&self) -> Self {
        self.neg().sub(&Self::one())
    }

    /// `BigInt::bitwiseAND` (ECMA-262 §6.1.6.2.22).
    #[must_use]
    pub(crate) fn bit_and(&self, other: &Self) -> Self {
        self.bitwise(other, |a, b| a && b)
    }

    /// `BigInt::bitwiseOR` (ECMA-262 §6.1.6.2.23).
    #[must_use]
    pub(crate) fn bit_or(&self, other: &Self) -> Self {
        self.bitwise(other, |a, b| a || b)
    }

    /// `BigInt::bitwiseXOR` (ECMA-262 §6.1.6.2.24).
    #[must_use]
    pub(crate) fn bit_xor(&self, other: &Self) -> Self {
        self.bitwise(other, |a, b| a != b)
    }

    fn bitwise(&self, other: &Self, f: impl Fn(bool, bool) -> bool) -> Self {
        let width = bit_len(&self.mag).max(bit_len(&other.mag)) + 2;
        let a_minus = pre_minus_one(self);
        let b_minus = pre_minus_one(other);
        let mut bits = vec![false; width];
        for (i, slot) in bits.iter_mut().enumerate() {
            *slot = f(twos_bit(self, &a_minus, i), twos_bit(other, &b_minus, i));
        }
        from_twos_bits(&bits)
    }

    /// `NumberToBigInt` (ECMA-262 §21.2.1.1 via `BigInt(value)`): the exact
    /// integer of a finite integral Number. `None` for NaN, an infinity, or a
    /// fraction; the caller turns that into the spec `RangeError`.
    #[must_use]
    pub(crate) fn from_number(value: f64) -> Option<Self> {
        if !value.is_finite() || value.fract() != 0.0 {
            return None;
        }
        Some(Self::from_f64_trunc(value))
    }

    /// `BigInt.asUintN` wrapping (ECMA-262 §21.2.2.2): the value modulo
    /// 2^`bits`, always in `0 .. 2^bits`.
    ///
    /// # Errors
    /// [`BigIntError::TooLarge`] when a negative value wrapped at a width
    /// past [`MAX_BITS`] would need that many bits to represent.
    pub(crate) fn as_uint_n(&self, bits: u64) -> Result<Self, BigIntError> {
        if bits == 0 {
            return Ok(Self::zero());
        }
        let width = bit_len(&self.mag);
        if !self.negative && u64::try_from(width).unwrap_or(u64::MAX) <= bits {
            return Ok(self.clone());
        }
        let bits = checked_bits(bits, width)?;
        let low = truncate_mag(&self.mag, bits);
        if !self.negative || low.is_empty() {
            return Ok(Self::from_mag(false, low));
        }
        Ok(Self::from_mag(false, sub_mag(&pow2_mag(bits), &low)))
    }

    /// `BigInt.asIntN` wrapping (ECMA-262 §21.2.2.1): the value modulo
    /// 2^`bits`, then shifted into `-2^(bits-1) .. 2^(bits-1)` when the
    /// sign bit of the residue is set.
    ///
    /// # Errors
    /// [`BigIntError::TooLarge`] only through the same bound as
    /// [`Self::as_uint_n`]; a value that already fits the signed width is
    /// returned unchanged at any width.
    pub(crate) fn as_int_n(&self, bits: u64) -> Result<Self, BigIntError> {
        if bits == 0 {
            return Ok(Self::zero());
        }
        // Fits the signed width unchanged: magnitude bit length below `bits`
        // means `|value| < 2^(bits-1)` for either sign.
        if u64::try_from(bit_len(&self.mag)).unwrap_or(u64::MAX) < bits {
            return Ok(self.clone());
        }
        let modulo = self.as_uint_n(bits)?;
        let bits = usize::try_from(bits).map_err(|_| BigIntError::TooLarge)?;
        if bits > 0 && mag_bit(&modulo.mag, bits - 1) {
            Ok(Self::from_mag(true, sub_mag(&pow2_mag(bits), &modulo.mag)))
        } else {
            Ok(modulo)
        }
    }

    pub(crate) fn to_u64(&self) -> Option<u64> {
        if self.negative || self.mag.len() > 1 {
            return None;
        }
        Some(self.mag.first().copied().unwrap_or(0))
    }

    fn to_usize(&self) -> Option<usize> {
        self.to_u64().and_then(|v| usize::try_from(v).ok())
    }

    /// The mathematical value as `f64`, rounded like `Number(bigint)`
    /// (ECMA-262 §6.1.6.2.20's conversion through the mathematical value).
    #[must_use]
    pub(crate) fn to_f64(&self) -> f64 {
        let Some(top_index) = self.mag.iter().rposition(|limb| *limb != 0) else {
            return 0.0;
        };
        let top_limb = self.mag[top_index];
        #[allow(clippy::cast_precision_loss)]
        let magnitude = if top_index == 0 {
            // A single limb converts with one correctly rounded step.
            top_limb as f64
        } else {
            // Round once, from the exact value: the leading 64 bits plus a
            // sticky bit for everything below them determine the nearest
            // double (ties to even); accumulating limb by limb rounds twice.
            let lead = top_limb.leading_zeros();
            let next = self.mag[top_index - 1];
            let (mut window, next_rest) = if lead == 0 {
                (top_limb, next)
            } else {
                ((top_limb << lead) | (next >> (64 - lead)), next << lead)
            };
            let sticky = next_rest != 0 || self.mag[..top_index - 1].iter().any(|limb| *limb != 0);
            if sticky {
                window |= 1;
            }
            let mut value = window as f64;
            // `window` holds the bits from 2^exponent upward.
            let mut exponent = (top_index as u64)
                .saturating_mul(64)
                .saturating_sub(u64::from(lead));
            while exponent > 0 && value.is_finite() {
                let step = exponent.min(512);
                // `step` is at most 512, so the conversion is exact.
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                let factor = 2.0_f64.powi(step as i32);
                value *= factor;
                exponent -= step;
            }
            value
        };
        if self.negative { -magnitude } else { magnitude }
    }

    /// Mathematical comparison with an IEEE-754 value (ECMA-262 §6.1.6.2.12
    /// cross-type and §7.2.14 step "BigInt vs Number"). `None` is the spec's
    /// *undefined* result for NaN.
    #[must_use]
    pub(crate) fn cmp_f64(&self, other: f64) -> Option<Ordering> {
        if other.is_nan() {
            return None;
        }
        if other == f64::INFINITY {
            return Some(Ordering::Less);
        }
        if other == f64::NEG_INFINITY {
            return Some(Ordering::Greater);
        }
        let truncated = Self::from_f64_trunc(other);
        match self.cmp(&truncated) {
            Ordering::Equal => {
                if other.fract() == 0.0 {
                    Some(Ordering::Equal)
                } else if other > 0.0 {
                    Some(Ordering::Less)
                } else {
                    Some(Ordering::Greater)
                }
            }
            order => Some(order),
        }
    }

    /// Exact `trunc(value)` as a `BigInt` for finite `value`.
    fn from_f64_trunc(value: f64) -> Self {
        let bits = value.to_bits();
        let negative = bits >> 63 == 1;
        let exp = i64::try_from((bits >> 52) & 0x7ff).unwrap_or(0) - 1023;
        let mantissa = (bits & 0x000f_ffff_ffff_ffff) | 0x0010_0000_0000_0000;
        if exp < 0 || value == 0.0 {
            return Self::zero();
        }
        let mag = if exp >= 52 {
            let shift = usize::try_from(exp - 52).unwrap_or(0);
            shl_mag(&[mantissa], shift)
        } else {
            let shift = usize::try_from(52 - exp).unwrap_or(0);
            shr_mag(&[mantissa], shift)
        };
        Self::from_mag(negative, mag)
    }
}

fn radix_digits(text: &str) -> Option<(u64, &str)> {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => return Some((10, text)),
        };
        return Some((radix, text.get(2..)?));
    }
    Some((10, text))
}

fn pre_minus_one(value: &BigInt) -> Vec<u64> {
    if value.negative {
        sub_mag(&value.mag, &[1])
    } else {
        Vec::new()
    }
}

/// Bit `i` of the infinite two's-complement form; for `-m` that is `~(m - 1)`.
fn twos_bit(value: &BigInt, minus_one: &[u64], i: usize) -> bool {
    if value.negative {
        !mag_bit(minus_one, i)
    } else {
        mag_bit(&value.mag, i)
    }
}

fn from_twos_bits(bits: &[bool]) -> BigInt {
    let negative = bits.last().copied().unwrap_or(false);
    let mut mag = vec![0u64; bits.len().div_ceil(64)];
    if negative {
        let mut carry = 1u64;
        for (i, limb) in mag.iter_mut().enumerate() {
            let mut word = 0u64;
            for j in 0..64 {
                let idx = i * 64 + j;
                let bit = idx < bits.len() && !bits[idx];
                if bit {
                    word |= 1u64 << j;
                }
            }
            let (sum, overflow) = word.overflowing_add(carry);
            *limb = sum;
            carry = u64::from(overflow);
        }
        BigInt::from_mag(true, mag)
    } else {
        for (i, set) in bits.iter().enumerate() {
            if *set {
                mag[i / 64] |= 1u64 << (i % 64);
            }
        }
        BigInt::from_mag(false, mag)
    }
}

/// A wrap width is materialized only up to [`MAX_BITS`], or up to the
/// width of a magnitude that already exists at that size.
fn checked_bits(bits: u64, width: usize) -> Result<usize, BigIntError> {
    if bits > MAX_BITS as u64 && bits > u64::try_from(width).unwrap_or(u64::MAX) {
        return Err(BigIntError::TooLarge);
    }
    usize::try_from(bits).map_err(|_| BigIntError::TooLarge)
}

/// The low `bits` bits of a magnitude: the magnitude modulo 2^`bits`.
fn truncate_mag(mag: &[u64], bits: usize) -> Vec<u64> {
    let limbs = bits / 64;
    let rem = bits % 64;
    let mut out: Vec<u64> = mag.iter().take(limbs).copied().collect();
    if rem > 0 {
        if let Some(limb) = mag.get(limbs) {
            out.push(limb & ((1u64 << rem) - 1));
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// The magnitude of 2^`bits`.
fn pow2_mag(bits: usize) -> Vec<u64> {
    let mut out = vec![0u64; bits / 64 + 1];
    out[bits / 64] = 1u64 << (bits % 64);
    out
}

fn bit_len(mag: &[u64]) -> usize {
    match mag.last() {
        None => 0,
        Some(top) => (mag.len() - 1) * 64 + (64 - top.leading_zeros() as usize),
    }
}

fn mag_bit(mag: &[u64], i: usize) -> bool {
    mag.get(i / 64)
        .is_some_and(|limb| (limb >> (i % 64)) & 1 == 1)
}

fn cmp_mag(a: &[u64], b: &[u64]) -> Ordering {
    let a_len = trimmed_len(a);
    let b_len = trimmed_len(b);
    if a_len != b_len {
        return a_len.cmp(&b_len);
    }
    for i in (0..a_len).rev() {
        let order = a[i].cmp(&b[i]);
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

fn trimmed_len(mag: &[u64]) -> usize {
    let mut len = mag.len();
    while len > 0 && mag[len - 1] == 0 {
        len -= 1;
    }
    len
}

fn add_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
    let len = a.len().max(b.len());
    let mut out = Vec::with_capacity(len + 1);
    let mut carry = 0u64;
    for i in 0..len {
        let (s1, c1) = a
            .get(i)
            .copied()
            .unwrap_or(0)
            .overflowing_add(b.get(i).copied().unwrap_or(0));
        let (s2, c2) = s1.overflowing_add(carry);
        out.push(s2);
        carry = u64::from(c1 || c2);
    }
    if carry != 0 {
        out.push(carry);
    }
    out
}

/// `a - b`; the caller has shown `a >= b` (or accepts wrap in `pre_minus_one`
/// for a nonzero magnitude).
fn sub_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0u64;
    for (i, limb) in a.iter().enumerate() {
        let (d1, br1) = limb.overflowing_sub(b.get(i).copied().unwrap_or(0));
        let (d2, br2) = d1.overflowing_sub(borrow);
        out.push(d2);
        borrow = u64::from(br1 || br2);
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

fn mul_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u64; a.len() + b.len()];
    for (i, x) in a.iter().enumerate() {
        let mut carry: u128 = 0;
        for (j, y) in b.iter().enumerate() {
            let slot = i + j;
            let acc = u128::from(out[slot]) + u128::from(*x) * u128::from(*y) + carry;
            out[slot] = low_u64(acc);
            carry = acc >> 64;
        }
        let mut slot = i + b.len();
        while carry != 0 && slot < out.len() {
            let acc = u128::from(out[slot]) + carry;
            out[slot] = low_u64(acc);
            carry = acc >> 64;
            slot += 1;
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

fn low_u64(value: u128) -> u64 {
    u64::try_from(value & u128::from(u64::MAX)).unwrap_or(0)
}

fn mag_mul_small(mag: &[u64], factor: u64) -> Vec<u64> {
    let mut out = Vec::with_capacity(mag.len() + 1);
    let mut carry: u128 = 0;
    for limb in mag {
        let acc = u128::from(*limb) * u128::from(factor) + carry;
        out.push(low_u64(acc));
        carry = acc >> 64;
    }
    if carry != 0 {
        out.push(low_u64(carry));
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

fn mag_add_small(mag: &[u64], addend: u64) -> Vec<u64> {
    let mut out = mag.to_vec();
    let mut carry = addend;
    let mut i = 0;
    while carry != 0 {
        if i == out.len() {
            out.push(carry);
            break;
        }
        let (sum, overflow) = out[i].overflowing_add(carry);
        out[i] = sum;
        carry = u64::from(overflow);
        i += 1;
    }
    out
}

fn radix_digit(digit: u64) -> u8 {
    let digit = digit.to_le_bytes()[0];
    if digit < 10 {
        b'0' + digit
    } else {
        b'a' + digit - 10
    }
}

fn mag_div_small(mag: &mut Vec<u64>, divisor: u64) -> u64 {
    let mut rem = 0;
    for word in mag.iter_mut().rev() {
        let cur = (rem << 64) | u128::from(*word);
        *word = low_u64(cur / u128::from(divisor));
        rem = cur % u128::from(divisor);
    }
    while mag.last() == Some(&0) {
        mag.pop();
    }
    low_u64(rem)
}

/// Binary long division on magnitudes; `divisor` is nonzero.
fn divmod_mag(dividend: &[u64], divisor: &[u64]) -> (Vec<u64>, Vec<u64>) {
    if cmp_mag(dividend, divisor) == Ordering::Less {
        return (Vec::new(), dividend.to_vec());
    }
    let mut quotient = vec![0u64; dividend.len()];
    let mut remainder: Vec<u64> = Vec::new();
    for i in (0..bit_len(dividend)).rev() {
        remainder = shl_mag(&remainder, 1);
        if mag_bit(dividend, i) {
            remainder = mag_add_small(&remainder, 1);
        }
        if cmp_mag(&remainder, divisor) != Ordering::Less {
            remainder = sub_mag(&remainder, divisor);
            quotient[i / 64] |= 1u64 << (i % 64);
        }
    }
    while quotient.last() == Some(&0) {
        quotient.pop();
    }
    (quotient, remainder)
}

fn shl_mag(mag: &[u64], shift: usize) -> Vec<u64> {
    if mag.is_empty() {
        return Vec::new();
    }
    let limbs = shift / 64;
    let bits = shift % 64;
    let mut out = vec![0u64; limbs];
    if bits == 0 {
        out.extend_from_slice(mag);
        return out;
    }
    let mut carry = 0u64;
    for limb in mag {
        out.push((limb << bits) | carry);
        carry = limb >> (64 - bits);
    }
    if carry != 0 {
        out.push(carry);
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

fn shr_mag(mag: &[u64], shift: usize) -> Vec<u64> {
    let limbs = shift / 64;
    let bits = shift % 64;
    if limbs >= mag.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(mag.len() - limbs);
    for i in limbs..mag.len() {
        let mut limb = mag[i] >> bits;
        if bits != 0 {
            if let Some(next) = mag.get(i + 1) {
                limb |= next << (64 - bits);
            }
        }
        out.push(limb);
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{BigInt, BigIntError};

    fn bi(text: &str) -> Option<BigInt> {
        BigInt::parse_string(text)
    }

    #[test]
    fn arithmetic_round_trips() {
        assert_eq!(
            bi("0xFFFFFFFFFFFFFFFFF").map(|v| v.display()),
            Some("295147905179352825855".to_owned())
        );
        let a = bi("123456789012345678901234567890");
        let b = bi("-98765432109876543210");
        if let (Some(a), Some(b)) = (a, b) {
            assert_eq!(a.add(&b).display(), "123456788913580246791358024680");
            assert_eq!(
                a.mul(&bi("3").unwrap_or_else(BigInt::zero)).display(),
                "370370367037037036703703703670"
            );
            if let Some((q, r)) = a.divmod(&bi("1000000000000").unwrap_or_else(BigInt::zero)) {
                assert_eq!(q.display(), "123456789012345678");
                assert_eq!(r.display(), "901234567890");
            }
            assert_eq!(
                b.shr(&BigInt::one()).map(|v| v.display()),
                Ok("-49382716054938271605".to_owned())
            );
            assert_eq!(
                bi("-1").map(|v| v
                    .shr(&bi("100").unwrap_or_else(BigInt::zero))
                    .map(|s| s.display())),
                Some(Ok("-1".to_owned()))
            );
            assert_eq!(
                bi("2").map(|v| v
                    .pow(&bi("64").unwrap_or_else(BigInt::zero))
                    .map(|p| p.display())),
                Some(Ok("18446744073709551616".to_owned()))
            );
            assert_eq!(
                bi("-8").map(|v| v.bit_and(&bi("255").unwrap_or_else(BigInt::zero)).display()),
                Some("248".to_owned())
            );
            assert_eq!(
                bi("-8").map(|v| v.bit_not().display()),
                Some("7".to_owned())
            );
            assert_eq!(
                bi("2").map(|v| v.pow(&bi("-1").unwrap_or_else(BigInt::zero))),
                Some(Err(BigIntError::NegativeExponent))
            );
        }
    }

    #[test]
    fn number_conversion_and_fixed_width_wrapping() {
        // Spec: ECMA-262 §21.2.1.1 (`NumberToBigInt`), §21.2.2.1–2.
        assert_eq!(
            BigInt::from_number(42.0).map(|v| v.display()),
            Some("42".to_owned())
        );
        assert_eq!(
            BigInt::from_number(-0.0).map(|v| v.display()),
            Some("0".to_owned())
        );
        assert_eq!(
            BigInt::from_number(1.5).map(|v| v.display()),
            Option::<String>::None
        );
        assert_eq!(
            BigInt::from_number(f64::INFINITY).map(|v| v.display()),
            Option::<String>::None
        );
        let cases = [
            ("255", 8, "-1", "255"),
            ("-1", 8, "-1", "255"),
            ("128", 8, "-128", "128"),
            ("-129", 8, "127", "127"),
            ("5", 0, "0", "0"),
            ("-5", 0, "0", "0"),
            ("-1", 64, "-1", "18446744073709551615"),
        ];
        for (text, bits, signed, unsigned) in cases {
            if let Some(value) = bi(text) {
                assert_eq!(
                    value.as_int_n(bits).map(|v| v.display()),
                    Ok(signed.to_owned())
                );
                assert_eq!(
                    value.as_uint_n(bits).map(|v| v.display()),
                    Ok(unsigned.to_owned())
                );
            }
        }
        if let Some(value) = bi("-5") {
            // A width far past the magnitude leaves `asIntN` unchanged and
            // is refused for `asUintN`, whose result needs that many bits.
            assert_eq!(
                value.as_int_n(u64::MAX).map(|v| v.display()),
                Ok("-5".to_owned())
            );
            assert_eq!(value.as_uint_n(u64::MAX), Err(BigIntError::TooLarge));
        }
    }
}
