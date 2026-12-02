//! NaN-boxing for ECMAScript values (ECMA-262 §6.1).
//!
//! A value is an `f64` when `(bits & TAG_MASK) != TAG_BASE`. Every other bit pattern in
//! that window is a tag: the tag id lives in bits 47–32 and the payload in the low 32.
//! Canonical NaN (`0x7ff8_0000_0000_0000`) is outside the tag window, so every NaN that
//! would collide is rewritten to it. `+0` and `-0` stay real `f64` bits.

/// Quiet NaN that is not in the tag window.
pub(crate) const CANON_NAN: u64 = 0x7ff8_0000_0000_0000;
const TAG_MASK: u64 = 0x7ffc_0000_0000_0000;
const TAG_BASE: u64 = 0x7ffc_0000_0000_0000;

/// `undefined`
pub(crate) const TAG_UNDEF: u32 = 1;
/// `null`
pub(crate) const TAG_NULL: u32 = 2;
/// `false`
pub(crate) const TAG_FALSE: u32 = 3;
/// `true`
pub(crate) const TAG_TRUE: u32 = 4;
/// Temporal dead zone sentinel.
pub(crate) const TAG_UNINIT: u32 = 5;
/// `i32` payload. Other numbers are `f64` bits.
pub(crate) const TAG_INT: u32 = 6;
/// Compressed pointer payload. The VM also keeps a real `Gc` capability beside it.
pub(crate) const TAG_HEAP: u32 = 7;
/// Symbol id payload.
pub(crate) const TAG_SYMBOL: u32 = 8;
/// `BigInt` id payload. The value lives in the realm's `BigInt` table,
/// exactly like [`TAG_SYMBOL`]. Spec: ECMA-262 §6.1.6.2.
pub(crate) const TAG_BIGINT: u32 = 9;

/// `undefined`.
#[must_use]
pub(crate) const fn undef() -> u64 {
    tag(TAG_UNDEF, 0)
}

/// `null`.
#[must_use]
pub(crate) const fn null() -> u64 {
    tag(TAG_NULL, 0)
}

/// Boolean.
#[must_use]
pub(crate) const fn bool_bits(value: bool) -> u64 {
    if value {
        tag(TAG_TRUE, 0)
    } else {
        tag(TAG_FALSE, 0)
    }
}

/// Uninitialized binding.
#[must_use]
pub(crate) const fn uninit() -> u64 {
    tag(TAG_UNINIT, 0)
}

/// Integer immediate.
#[must_use]
pub(crate) fn int_bits(value: i32) -> u64 {
    tag(TAG_INT, value.cast_unsigned())
}

/// Heap pointer immediate. The payload is a compressed address, not a capability.
#[must_use]
pub(crate) const fn heap_bits(raw: u32) -> u64 {
    tag(TAG_HEAP, raw)
}

/// Symbol immediate.
#[must_use]
pub(crate) const fn symbol_bits(id: u32) -> u64 {
    tag(TAG_SYMBOL, id)
}

/// `BigInt` immediate.
#[must_use]
pub(crate) const fn bigint_bits(id: u32) -> u64 {
    tag(TAG_BIGINT, id)
}

const fn tag(id: u32, payload: u32) -> u64 {
    TAG_BASE | (u32_bits(id) << 32) | u32_bits(payload)
}

/// `From<u32> for u64` is not callable from `const` on rustc 1.99.
const fn u32_bits(n: u32) -> u64 {
    let bytes = n.to_le_bytes();
    u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0])
}

/// `From<u32> for usize` is missing on rustc 1.99 (rust-lang/rust#143874).
#[must_use]
pub(crate) fn u32_as_usize(n: u32) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// True when `bits` is an IEEE value rather than a tagged immediate.
#[must_use]
pub(crate) const fn is_float(bits: u64) -> bool {
    (bits & TAG_MASK) != TAG_BASE
}

/// Tag id, or `None` for an IEEE value.
#[must_use]
pub(crate) fn tag_of(bits: u64) -> Option<u32> {
    if is_float(bits) {
        None
    } else {
        u32::try_from((bits >> 32) & 0xffff).ok()
    }
}

/// Low 32 bits of a tagged immediate.
#[must_use]
pub(crate) const fn payload(bits: u64) -> u32 {
    bits as u32
}

/// Canonicalize a number into bits that cannot collide with a tag.
#[must_use]
pub(crate) fn float_bits(value: f64) -> u64 {
    let bits = value.to_bits();
    if value.is_nan() || (bits & TAG_MASK) == TAG_BASE {
        CANON_NAN
    } else {
        bits
    }
}

/// Number payload, if this immediate is numeric.
#[must_use]
pub(crate) fn as_f64(bits: u64) -> Option<f64> {
    if is_float(bits) {
        let value = f64::from_bits(bits);
        if value.is_nan() {
            Some(f64::from_bits(CANON_NAN))
        } else {
            Some(value)
        }
    } else if tag_of(bits) == Some(TAG_INT) {
        Some(f64::from(payload(bits).cast_signed()))
    } else {
        None
    }
}

/// `ToInt32` (ECMA-262 §7.1.6).
#[must_use]
pub(crate) fn to_int32(value: f64) -> i32 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let truncated = value.trunc();
    let modulo = truncated % 4_294_967_296.0;
    let unsigned = if modulo < 0.0 {
        modulo + 4_294_967_296.0
    } else {
        modulo
    };
    if unsigned >= 2_147_483_648.0 {
        f64_to_i32_bits(unsigned - 4_294_967_296.0)
    } else {
        f64_to_i32_bits(unsigned)
    }
}

/// `ToUint32` (ECMA-262 §7.1.7).
#[must_use]
pub(crate) fn to_uint32(value: f64) -> u32 {
    let signed = to_int32(value);
    if signed < 0 {
        let magnitude = signed.unsigned_abs();
        0u32.wrapping_sub(magnitude)
    } else {
        u32::try_from(signed).unwrap_or(0)
    }
}

fn f64_to_i32_bits(value: f64) -> i32 {
    if value < 0.0 {
        let magnitude = f64_to_u32_bits(-value);
        if magnitude == 2_147_483_648 {
            i32::MIN
        } else {
            -i32::try_from(magnitude).unwrap_or(0)
        }
    } else {
        i32::try_from(f64_to_u32_bits(value)).unwrap_or(0)
    }
}

fn f64_to_u32_bits(value: f64) -> u32 {
    if value <= 0.0 {
        return 0;
    }
    let bits = value.to_bits();
    let exp_bits = (bits >> 52) & 0x7ff;
    let exp = i32::try_from(exp_bits).unwrap_or(0) - 1023;
    if exp < 0 {
        return 0;
    }
    if exp >= 32 {
        return u32::MAX;
    }
    let mant = (bits & 0x000f_ffff_ffff_ffff) | 0x0010_0000_0000_0000;
    let shift = 52 - exp;
    let shifted = if shift >= 0 {
        mant >> u32::try_from(shift).unwrap_or(0)
    } else {
        mant << u32::try_from(-shift).unwrap_or(0)
    };
    u32::try_from(shifted).unwrap_or(u32::MAX)
}

/// ECMA-262 §7.1.2 `ToBoolean` for an immediate that is not an object or string.
#[must_use]
pub(crate) fn immediate_truthy(bits: u64) -> bool {
    match tag_of(bits) {
        None => {
            let value = f64::from_bits(bits);
            !(value == 0.0 || value.is_nan())
        }
        // `TAG_BIGINT` truthiness needs the value table (`0n` is falsy);
        // `Interp::to_boolean` answers it before delegating here.
        Some(TAG_TRUE | TAG_HEAP | TAG_SYMBOL | TAG_BIGINT) => true,
        Some(TAG_INT) => payload(bits) != 0,
        _ => false,
    }
}

/// `typeof` for a non-heap immediate (ECMA-262 §13.5.3).
#[must_use]
pub(crate) fn immediate_typeof(bits: u64) -> &'static str {
    match tag_of(bits) {
        None | Some(TAG_INT) => "number",
        Some(TAG_UNDEF | TAG_UNINIT) => "undefined",
        Some(TAG_NULL) => "object",
        Some(TAG_FALSE | TAG_TRUE) => "boolean",
        Some(TAG_SYMBOL) => "symbol",
        Some(TAG_BIGINT) => "bigint",
        Some(_) => "undefined",
    }
}

/// JavaScript display for an immediate number, boolean, null, or undefined.
#[must_use]
pub(crate) fn display_immediate(bits: u64) -> Option<String> {
    match tag_of(bits) {
        None | Some(TAG_INT) => as_f64(bits).map(display_number),
        Some(TAG_UNDEF | TAG_UNINIT) => Some("undefined".to_owned()),
        Some(TAG_NULL) => Some("null".to_owned()),
        Some(TAG_TRUE) => Some("true".to_owned()),
        Some(TAG_FALSE) => Some("false".to_owned()),
        Some(TAG_SYMBOL) => Some(format!("Symbol({})", payload(bits))),
        Some(_) => None,
    }
}

/// `Number::toString` for a finite display. Non-integers use Rust's shortest format,
/// which is not the full ECMA-262 §6.1.6.1.20 algorithm.
#[must_use]
pub(crate) fn display_number(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            "-Infinity".to_owned()
        } else {
            "Infinity".to_owned()
        }
    } else if value == 0.0 {
        "0".to_owned()
    } else {
        let magnitude = value.abs();
        if magnitude >= 1e21 || magnitude < 1e-6 {
            let mut text = format!("{value:e}");
            if let Some((mantissa, exponent)) = text.split_once('e') {
                let exponent = exponent.parse::<i32>().unwrap_or(0);
                text = if exponent >= 0 {
                    format!("{mantissa}e+{exponent}")
                } else {
                    format!("{mantissa}e{exponent}")
                };
            }
            text
        } else {
            format!("{value}")
        }
    }
}

/// `+0 === -0`, `NaN !== NaN` (ECMA-262 §7.2.16), for numeric immediates only.
#[must_use]
pub(crate) fn number_strict_eq(left: f64, right: f64) -> bool {
    if left.is_nan() || right.is_nan() {
        false
    } else {
        left == right
    }
}
