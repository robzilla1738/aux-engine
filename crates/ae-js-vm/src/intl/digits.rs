//! Exact decimal arithmetic for `Intl.NumberFormat` and `Intl.PluralRules`.
//!
//! Spec: ECMA-402 §16.5.3 FormatNumericToString, §16.5.8 ToRawPrecision,
//! §16.5.9 ToRawFixed. The spec states rounding over mathematical values;
//! this module realises them as an exact decimal coefficient and exponent so
//! that no binary floating-point rounding leaks into the result.

/// Spec: ECMA-402 Table "Rounding modes in Intl.NumberFormat" (§16.5.x).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl RoundingMode {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "ceil" => Self::Ceil,
            "floor" => Self::Floor,
            "expand" => Self::Expand,
            "trunc" => Self::Trunc,
            "halfCeil" => Self::HalfCeil,
            "halfFloor" => Self::HalfFloor,
            "halfExpand" => Self::HalfExpand,
            "halfTrunc" => Self::HalfTrunc,
            "halfEven" => Self::HalfEven,
            _ => return None,
        })
    }
}

/// A finite decimal: `±coefficient × 10^exp`. `digits` holds the coefficient
/// most-significant digit first without leading zeros; empty means zero.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Dec {
    pub(crate) neg: bool,
    pub(crate) digits: Vec<u8>,
    pub(crate) exp: i32,
}

impl Dec {
    pub(crate) fn zero(neg: bool) -> Self {
        Self {
            neg,
            digits: Vec::new(),
            exp: 0,
        }
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    fn normalize(mut self) -> Self {
        let leading = self.digits.iter().take_while(|d| **d == 0).count();
        self.digits.drain(..leading);
        if self.digits.is_empty() {
            self.exp = 0;
        }
        self
    }

    /// Parses a decimal literal `[+-]digits[.digits][e[+-]digits]`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (neg, body) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(pos) => (&body[..pos], body[pos + 1..].parse::<i32>().ok()?),
            None => (body, 0),
        };
        let (int_part, frac_part) = match mantissa.find('.') {
            Some(pos) => (&mantissa[..pos], &mantissa[pos + 1..]),
            None => (mantissa, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return None;
        }
        let mut digits = Vec::with_capacity(int_part.len() + frac_part.len());
        for byte in int_part.bytes().chain(frac_part.bytes()) {
            if !byte.is_ascii_digit() {
                return None;
            }
            digits.push(byte - b'0');
        }
        let frac_len = i32::try_from(frac_part.len()).ok()?;
        Some(
            Self {
                neg,
                digits,
                exp: exponent.checked_sub(frac_len)?,
            }
            .normalize(),
        )
    }

    /// The shortest decimal that round-trips `value` (Number::toString
    /// digits, ECMA-262 §6.1.6.1.20), which is the digit string every ICU
    /// based engine formats. `value` must be finite.
    pub(crate) fn from_f64(value: f64) -> Self {
        let text = format!("{:e}", value.abs());
        let mut dec = Self::parse(&text).unwrap_or_else(|| Self::zero(false));
        dec.neg = value.is_sign_negative();
        dec
    }

    /// Multiplies by `10^power`.
    pub(crate) fn scale(&mut self, power: i32) {
        if !self.is_zero() {
            self.exp += power;
        }
    }

    /// The decimal exponent of the leading digit: `floor(log10(|x|))`.
    /// Zero reports magnitude 0.
    pub(crate) fn magnitude(&self) -> i32 {
        if self.is_zero() {
            0
        } else {
            self.exp + self.digits.len() as i32 - 1
        }
    }

    /// Rounds to a multiple of `increment × 10^position` under `mode`.
    ///
    /// Spec: ECMA-402 §16.5.8/§16.5.9 with ApplyUnsignedRoundingMode
    /// (§16.5.x GetUnsignedRoundingMode).
    pub(crate) fn round_to(&mut self, position: i32, increment: u32, mode: RoundingMode) {
        if self.is_zero() || (self.exp >= position && increment == 1) {
            return;
        }
        // Split the coefficient at `position`: quotient digits and the
        // discarded tail.
        let drop = position - self.exp;
        let (mut quotient, tail): (Vec<u8>, Vec<u8>) = if drop <= 0 {
            let mut q = self.digits.clone();
            q.extend(std::iter::repeat_n(0, drop.unsigned_abs() as usize));
            (q, Vec::new())
        } else if drop as usize >= self.digits.len() {
            let mut t = vec![0; drop as usize - self.digits.len()];
            t.extend_from_slice(&self.digits);
            (Vec::new(), t)
        } else {
            let keep = self.digits.len() - drop as usize;
            (self.digits[..keep].to_vec(), self.digits[keep..].to_vec())
        };
        // Remainder relative to the increment: r = quotient mod increment,
        // plus the fractional tail. Compare against half an increment.
        let remainder = quotient.iter().fold(0u64, |acc, d| {
            (acc * 10 + u64::from(*d)) % u64::from(increment)
        });
        let tail_nonzero = tail.iter().any(|d| *d != 0);
        if remainder == 0 && !tail_nonzero {
            self.digits = quotient;
            self.exp = position;
            *self = std::mem::replace(self, Self::zero(false)).normalize_keep_sign();
            return;
        }
        // Ordering of (remainder + 0.tail) versus increment / 2.
        let twice = remainder * 2;
        let half_cmp = match twice.cmp(&u64::from(increment)) {
            std::cmp::Ordering::Equal => {
                if tail_nonzero {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            }
            std::cmp::Ordering::Less => {
                // remainder + 0.tail < increment / 2 unless twice + 1 ==
                // increment and the tail reaches one half.
                if twice + 1 == u64::from(increment) {
                    match tail.first() {
                        Some(d) if *d > 5 => std::cmp::Ordering::Greater,
                        Some(5) if tail[1..].iter().any(|d| *d != 0) => std::cmp::Ordering::Greater,
                        Some(5) => std::cmp::Ordering::Equal,
                        _ => std::cmp::Ordering::Less,
                    }
                } else {
                    std::cmp::Ordering::Less
                }
            }
            std::cmp::Ordering::Greater => std::cmp::Ordering::Greater,
        };
        // Parity of the lower multiple, for halfEven.
        sub_small(&mut quotient, remainder);
        let lower_even = div_small(&quotient, increment).is_multiple_of(2);
        let away = match mode {
            RoundingMode::Expand => true,
            RoundingMode::Trunc => false,
            RoundingMode::Ceil => !self.neg,
            RoundingMode::Floor => self.neg,
            _ => match half_cmp {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => match mode {
                    RoundingMode::HalfExpand => true,
                    RoundingMode::HalfTrunc => false,
                    RoundingMode::HalfCeil => !self.neg,
                    RoundingMode::HalfFloor => self.neg,
                    _ => !lower_even,
                },
            },
        };
        if away {
            add_small(&mut quotient, u64::from(increment));
        }
        self.digits = quotient;
        self.exp = position;
        *self = std::mem::replace(self, Self::zero(false)).normalize_keep_sign();
    }

    fn normalize_keep_sign(self) -> Self {
        let neg = self.neg;
        let mut out = self.normalize();
        out.neg = neg;
        out
    }

    /// Rounds to at most `precision` significant digits.
    pub(crate) fn round_significant(&mut self, precision: u32, mode: RoundingMode) {
        if self.is_zero() {
            return;
        }
        let magnitude = self.magnitude();
        self.round_to(magnitude - precision as i32 + 1, 1, mode);
        // A carry into a new leading digit (99.8 → 100) leaves one digit too
        // many; the extra digit is a zero, so dropping it is exact.
        if !self.is_zero() && self.magnitude() > magnitude {
            self.round_to(
                self.magnitude() - precision as i32 + 1,
                1,
                RoundingMode::Trunc,
            );
        }
    }

    /// The integer and fraction digit strings of the plain positional
    /// notation, without sign. The integer part is at least `"0"`; the
    /// fraction part carries exactly the digits implied by the exponent.
    pub(crate) fn to_parts(&self) -> (String, String) {
        let text: String = self.digits.iter().map(|d| char::from(b'0' + *d)).collect();
        if self.is_zero() {
            return ("0".to_owned(), String::new());
        }
        if self.exp >= 0 {
            let mut int = text;
            int.extend(std::iter::repeat_n('0', self.exp as usize));
            return (int, String::new());
        }
        let frac_len = self.exp.unsigned_abs() as usize;
        if frac_len >= text.len() {
            let mut frac = "0".repeat(frac_len - text.len());
            frac.push_str(&text);
            ("0".to_owned(), frac)
        } else {
            let split = text.len() - frac_len;
            (text[..split].to_owned(), text[split..].to_owned())
        }
    }
}

/// Subtracts a small value from a big-endian digit vector (no underflow:
/// callers subtract a remainder of the same number).
fn sub_small(digits: &mut [u8], mut value: u64) {
    let mut index = digits.len();
    let mut borrow = 0u64;
    while (value > 0 || borrow > 0) && index > 0 {
        index -= 1;
        let sub = value % 10 + borrow;
        value /= 10;
        let current = u64::from(digits[index]);
        if current >= sub {
            digits[index] = (current - sub) as u8;
            borrow = 0;
        } else {
            digits[index] = (current + 10 - sub) as u8;
            borrow = 1;
        }
    }
}

/// Adds a small value to a big-endian digit vector.
fn add_small(digits: &mut Vec<u8>, value: u64) {
    let mut carry = value;
    let mut index = digits.len();
    while carry > 0 {
        if index == 0 {
            digits.insert(0, (carry % 10) as u8);
            carry /= 10;
        } else {
            index -= 1;
            let sum = u64::from(digits[index]) + carry;
            digits[index] = (sum % 10) as u8;
            carry = sum / 10;
        }
    }
}

/// The low bits of `digits / divisor` — only the parity is consumed, so the
/// quotient is accumulated modulo 2^32.
fn div_small(digits: &[u8], divisor: u32) -> u64 {
    let mut remainder = 0u64;
    let mut quotient = 0u64;
    for digit in digits {
        let current = remainder * 10 + u64::from(*digit);
        quotient = (quotient * 10 + current / u64::from(divisor)) & 0xFFFF_FFFF;
        remainder = current % u64::from(divisor);
    }
    quotient
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rounded(text: &str, position: i32, increment: u32, mode: RoundingMode) -> String {
        let mut dec = Dec::parse(text).unwrap_or_else(|| Dec::zero(false));
        dec.round_to(position, increment, mode);
        let (int, frac) = dec.to_parts();
        let sign = if dec.neg { "-" } else { "" };
        if frac.is_empty() {
            format!("{sign}{int}")
        } else {
            format!("{sign}{int}.{frac}")
        }
    }

    #[test]
    fn parses_and_prints() {
        assert_eq!(
            Dec::from_f64(1234.5).to_parts(),
            ("1234".to_owned(), "5".to_owned())
        );
        assert_eq!(Dec::from_f64(1e21).to_parts().0.len(), 22);
        assert_eq!(
            Dec::from_f64(0.000_001).to_parts(),
            ("0".to_owned(), "000001".to_owned())
        );
        assert_eq!(Dec::from_f64(1.005).magnitude(), 0);
        assert_eq!(Dec::from_f64(0.05).magnitude(), -2);
    }

    #[test]
    fn rounding_modes() {
        use RoundingMode::*;
        assert_eq!(rounded("1.005", -2, 1, HalfExpand), "1.01");
        assert_eq!(rounded("1.005", -2, 1, HalfEven), "1.00");
        assert_eq!(rounded("1.015", -2, 1, HalfEven), "1.02");
        assert_eq!(rounded("-1.5", 0, 1, HalfCeil), "-1");
        assert_eq!(rounded("-1.5", 0, 1, HalfFloor), "-2");
        assert_eq!(rounded("1.1", 0, 1, Ceil), "2");
        assert_eq!(rounded("-1.1", 0, 1, Ceil), "-1");
        assert_eq!(rounded("-1.1", 0, 1, Floor), "-2");
        assert_eq!(rounded("1.9", 0, 1, Trunc), "1");
        assert_eq!(rounded("1.1", 0, 1, Expand), "2");
        assert_eq!(rounded("0.004", -2, 1, HalfExpand), "0");
        assert_eq!(rounded("999.5", 0, 1, HalfExpand), "1000");
    }

    #[test]
    fn rounding_increments() {
        use RoundingMode::*;
        assert_eq!(rounded("1.22", -2, 5, HalfExpand), "1.20");
        assert_eq!(rounded("1.23", -2, 5, HalfExpand), "1.25");
        assert_eq!(rounded("1.225", -2, 5, HalfExpand), "1.25");
        assert_eq!(rounded("1.225", -2, 5, HalfTrunc), "1.20");
        assert_eq!(rounded("1.375", -2, 25, HalfEven), "1.50");
        assert_eq!(rounded("1.125", -2, 25, HalfEven), "1.00");
        assert_eq!(rounded("7", 0, 5, Ceil), "10");
        assert_eq!(rounded("149", 0, 100, HalfExpand), "100");
        assert_eq!(rounded("150", 0, 100, HalfExpand), "200");
    }

    #[test]
    fn significant_digits() {
        let mut dec = Dec::from_f64(123_456.0);
        dec.round_significant(2, RoundingMode::HalfExpand);
        assert_eq!(dec.to_parts().0, "120000");
        let mut dec = Dec::from_f64(0.000_998);
        dec.round_significant(2, RoundingMode::HalfExpand);
        assert_eq!(dec.to_parts(), ("0".to_owned(), "0010".to_owned()));
    }
}
