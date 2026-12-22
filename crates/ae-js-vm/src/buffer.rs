//! Element codec for `ArrayBuffer` views.
//!
//! Spec: ECMA-262 §6.2.9 (Data Blocks), §7.1.23 (`CanonicalNumericIndexString`),
//! `ToUint8Clamp`, `ToBigInt64`, and `ToBigUint64`. Typed arrays are little-endian.
//! `DataView` selects endianness per call. `SharedArrayBuffer` is not a kind here.

use crate::value;

/// Single backing store for both standalone `ArrayBuffer`/`SharedArrayBuffer`
/// byte blocks and zero-copy `WebAssembly.Memory` linear memories.
///
/// Spec: ECMA-262 §6.2.9 (Data Blocks) and WebAssembly JS API §2.5 (Memory).
#[derive(Clone, Debug)]
pub(crate) enum DataBlock {
    /// Standalone JS-owned byte storage.
    Owned(Vec<u8>),
    /// Shared thread-safe backing core owned jointly with `ae-wasm` (zero copy per call).
    Wasm {
        memory: ae_wasm::MemoryCoreHandle,
        /// `Some(epoch)` for non-shared `ArrayBuffer` views: any `memory.grow`
        /// bumps `memory.generation()`, detaching this view immediately.
        /// `None` for `shared: true` `SharedArrayBuffer` views (never detaches).
        fixed_gen: Option<u64>,
        /// Exposed byte length snapshot captured when this JS buffer wrapper was
        /// created, so pre-grow `SharedArrayBuffer` wrappers retain their size
        /// (WebAssembly JS API §2.5.2).
        fixed_len: usize,
    },
}

impl DataBlock {
    #[must_use]
    pub(crate) fn owned(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes)
    }

    #[must_use]
    pub(crate) fn wasm_unshared(memory: &ae_wasm::SharedMemory) -> Self {
        let handle = memory.core_handle();
        let fixed_gen = Some(handle.generation());
        let fixed_len = usize::try_from(handle.byte_len()).unwrap_or(0);
        Self::Wasm {
            memory: handle,
            fixed_gen,
            fixed_len,
        }
    }

    #[must_use]
    pub(crate) fn wasm_shared(memory: &ae_wasm::SharedMemory) -> Self {
        let handle = memory.core_handle();
        let fixed_len = usize::try_from(handle.byte_len()).unwrap_or(0);
        Self::Wasm {
            memory: handle,
            fixed_gen: None,
            fixed_len,
        }
    }

    #[must_use]
    pub(crate) fn is_detached(&self) -> bool {
        match self {
            Self::Owned(_) => false,
            Self::Wasm {
                memory, fixed_gen, ..
            } => fixed_gen.is_some_and(|epoch| memory.generation() != epoch),
        }
    }

    #[must_use]
    pub(crate) fn len(&self) -> usize {
        if self.is_detached() {
            return 0;
        }
        match self {
            Self::Owned(bytes) => bytes.len(),
            Self::Wasm {
                memory, fixed_len, ..
            } => usize::try_from(memory.byte_len())
                .unwrap_or(0)
                .min(*fixed_len),
        }
    }

    pub(crate) fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        if self.is_detached() {
            return f(&[]);
        }
        match self {
            Self::Owned(bytes) => f(bytes),
            Self::Wasm {
                memory, fixed_len, ..
            } => memory.with_bytes(|bytes| {
                let end = bytes.len().min(*fixed_len);
                f(&bytes[..end])
            }),
        }
    }

    pub(crate) fn with_bytes_mut<R>(&mut self, f: impl FnOnce(&mut [u8]) -> R) -> R {
        if self.is_detached() {
            return f(&mut []);
        }
        match self {
            Self::Owned(bytes) => f(bytes),
            Self::Wasm {
                memory, fixed_len, ..
            } => memory.with_bytes_mut(|bytes| {
                let end = bytes.len().min(*fixed_len);
                f(&mut bytes[..end])
            }),
        }
    }

    #[must_use]
    pub(crate) fn to_vec(&self) -> Vec<u8> {
        self.with_bytes(<[u8]>::to_vec)
    }

    /// Grows or shrinks an owned backing store; returns `false` if allocation
    /// fails or if the backing store is owned by Wasm linear memory (which
    /// grows only in page units through `Memory.prototype.grow`).
    pub(crate) fn try_resize(&mut self, new_len: usize) -> bool {
        match self {
            Self::Owned(bytes) => {
                if new_len > bytes.len() && bytes.try_reserve_exact(new_len - bytes.len()).is_err()
                {
                    return false;
                }
                bytes.resize(new_len, 0);
                true
            }
            Self::Wasm {
                memory,
                fixed_gen,
                fixed_len,
            } => {
                if fixed_gen.is_some() {
                    return false;
                }
                let cur = usize::try_from(memory.byte_len()).unwrap_or(0);
                if new_len < cur || !new_len.is_multiple_of(65_536) {
                    return false;
                }
                let delta = u32::try_from((new_len - cur) / 65_536).unwrap_or(u32::MAX);
                if delta == 0 || memory.grow(delta).is_some() {
                    *fixed_len = new_len;
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// `Int8Array`.
pub(crate) const EL_INT8: u32 = 0;
/// `Uint8Array`.
pub(crate) const EL_UINT8: u32 = 1;
/// `Uint8ClampedArray`.
pub(crate) const EL_UINT8_CLAMPED: u32 = 2;
/// `Int16Array`.
pub(crate) const EL_INT16: u32 = 3;
/// `Uint16Array`.
pub(crate) const EL_UINT16: u32 = 4;
/// `Int32Array`.
pub(crate) const EL_INT32: u32 = 5;
/// `Uint32Array`.
pub(crate) const EL_UINT32: u32 = 6;
/// `Float32Array`.
pub(crate) const EL_FLOAT32: u32 = 7;
/// `Float64Array`.
pub(crate) const EL_FLOAT64: u32 = 8;
/// `BigInt64Array`.
pub(crate) const EL_BIGINT64: u32 = 9;
/// `BigUint64Array`.
pub(crate) const EL_BIGUINT64: u32 = 10;
/// `Float16Array`.
pub(crate) const EL_FLOAT16: u32 = 11;

/// One concrete typed-array constructor.
pub(crate) struct ElementKind {
    /// Stored on the constructor and on each instance.
    pub kind: u32,
    /// Global name.
    pub name: &'static str,
    /// `BYTES_PER_ELEMENT`.
    pub size: u32,
    /// BigInt content type. Every other kind is Number.
    pub bigint: bool,
    /// Named root for the intrinsic prototype.
    pub proto_root: &'static str,
}

/// The eleven element types, in `kind` order.
pub(crate) const ELEMENTS: [ElementKind; 12] = [
    ElementKind {
        kind: EL_INT8,
        name: "Int8Array",
        size: 1,
        bigint: false,
        proto_root: "int8.array.proto",
    },
    ElementKind {
        kind: EL_UINT8,
        name: "Uint8Array",
        size: 1,
        bigint: false,
        proto_root: "uint8.array.proto",
    },
    ElementKind {
        kind: EL_UINT8_CLAMPED,
        name: "Uint8ClampedArray",
        size: 1,
        bigint: false,
        proto_root: "uint8.clamped.array.proto",
    },
    ElementKind {
        kind: EL_INT16,
        name: "Int16Array",
        size: 2,
        bigint: false,
        proto_root: "int16.array.proto",
    },
    ElementKind {
        kind: EL_UINT16,
        name: "Uint16Array",
        size: 2,
        bigint: false,
        proto_root: "uint16.array.proto",
    },
    ElementKind {
        kind: EL_INT32,
        name: "Int32Array",
        size: 4,
        bigint: false,
        proto_root: "int32.array.proto",
    },
    ElementKind {
        kind: EL_UINT32,
        name: "Uint32Array",
        size: 4,
        bigint: false,
        proto_root: "uint32.array.proto",
    },
    ElementKind {
        kind: EL_FLOAT32,
        name: "Float32Array",
        size: 4,
        bigint: false,
        proto_root: "float32.array.proto",
    },
    ElementKind {
        kind: EL_FLOAT64,
        name: "Float64Array",
        size: 8,
        bigint: false,
        proto_root: "float64.array.proto",
    },
    ElementKind {
        kind: EL_BIGINT64,
        name: "BigInt64Array",
        size: 8,
        bigint: true,
        proto_root: "bigint64.array.proto",
    },
    ElementKind {
        kind: EL_BIGUINT64,
        name: "BigUint64Array",
        size: 8,
        bigint: true,
        proto_root: "biguint64.array.proto",
    },
    ElementKind {
        kind: EL_FLOAT16,
        name: "Float16Array",
        size: 2,
        bigint: false,
        proto_root: "float16.array.proto",
    },
];

/// `[[ArrayLength]]` or `[[ByteLength]]` of `auto` (a resizable view with no fixed length).
#[must_use]
pub(crate) fn is_auto_length(length: f64) -> bool {
    length.is_nan()
}

/// `ToUint8Clamp`: NaN and values at or below 0 become 0, values at or above 255
/// become 255, and other values use round-ties-to-even.
#[must_use]
pub(crate) fn to_uint8_clamp(value: f64) -> u8 {
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= 255.0 {
        255
    } else {
        let rounded = value.round_ties_even();
        if rounded <= 0.0 {
            0
        } else if rounded >= 255.0 {
            255
        } else {
            u8::try_from(rounded as u16).unwrap_or(0)
        }
    }
}

/// IEEE 754 half-precision bits of a Number, rounded to nearest even.
///
/// Spec: ECMA-262 §21.1.2.18 (`Math.f16round`) — the conversion is exact for
/// infinities and NaN (payload pinned), rounds overflow to infinity, and
/// underflows through the subnormal range with correct tie breaking.
#[must_use]
pub(crate) fn f16_bits(value: f64) -> u16 {
    if value.is_nan() {
        return 0x7e00;
    }
    let sign = u16::try_from(value.to_bits() >> 63).unwrap_or(0) << 15;
    let abs = value.abs();
    if abs == f64::INFINITY {
        return sign | 0x7c00;
    }
    if abs == 0.0 {
        return sign;
    }
    let exponent = (abs.to_bits() >> 52) & 0x7ff;
    let mantissa = abs.to_bits() & 0xf_ffff_ffff_ffff;
    // unbiased f64 exponent rebased onto the f16 bias of 15
    let half_exp = i64::from(u32::try_from(exponent).unwrap_or(0)) - 1023 + 15;
    if half_exp >= 31 {
        // overflow — magnitudes at or beyond the midpoint round up to infinity
        return sign | 0x7c00;
    }
    if half_exp >= 1 {
        // normal half — keep the top ten mantissa bits with round-to-nearest-even
        let mut mant = mantissa >> 42;
        let round_bit = (mantissa >> 41) & 1;
        let sticky = mantissa & ((1u64 << 41) - 1);
        if round_bit == 1 && (sticky != 0 || mant & 1 == 1) {
            mant += 1;
        }
        let mut exp_field = u64::try_from(half_exp).unwrap_or(0);
        if mant >> 10 != 0 {
            mant = 0;
            exp_field += 1;
            if exp_field >= 31 {
                return sign | 0x7c00;
            }
        }
        let bits = (exp_field << 10) | (mant & 0x3ff);
        return sign | u16::try_from(bits).unwrap_or(0);
    }
    // subnormal half or zero — the mantissa is right-shifted into position
    let shift = u64::try_from(1 - half_exp).unwrap_or(0);
    let full = mantissa | (1u64 << 52);
    let total_shift = 42 + shift;
    if total_shift > 64 {
        return sign;
    }
    if total_shift == 64 {
        // entirely below half of the smallest subnormal — still nonzero only on ties upward
        return sign;
    }
    let mut mant = full >> total_shift;
    let round_bit = if total_shift > 0 {
        (full >> (total_shift - 1)) & 1
    } else {
        0
    };
    let sticky_mask = if total_shift > 1 {
        (1u64 << (total_shift - 1)) - 1
    } else {
        0
    };
    let sticky = full & sticky_mask;
    if round_bit == 1 && (sticky != 0 || mant & 1 == 1) {
        mant += 1;
    }
    sign | u16::try_from(mant & 0x3ff | if mant >> 10 != 0 { 0x400 } else { 0 }).unwrap_or(0)
}

/// Number value of IEEE 754 half-precision bits. Exact in both directions.
#[must_use]
pub(crate) fn f16_value(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = u32::from(bits >> 10) & 0x1f;
    let mantissa = u32::from(bits) & 0x3ff;
    if exponent == 0x1f {
        return if mantissa == 0 {
            sign * f64::INFINITY
        } else {
            f64::NAN
        };
    }
    if exponent == 0 {
        if mantissa == 0 {
            return sign * 0.0;
        }
        return sign * f64::from(mantissa) * f64::powi(2.0, -24);
    }
    sign * (1.0 + f64::from(mantissa) / 1024.0)
        * f64::powi(2.0, i32::try_from(exponent).unwrap_or(0) - 15)
}

/// Little-endian integer bits of a Number written into `kind`.
#[must_use]
pub(crate) fn bits_from_number(kind: u32, value: f64) -> u64 {
    match kind {
        EL_INT8 => u64::from(value::to_int32(value) as u8),
        EL_UINT8 => u64::from(value::to_uint32(value) as u8),
        EL_UINT8_CLAMPED => u64::from(to_uint8_clamp(value)),
        EL_INT16 => u64::from(value::to_int32(value) as u16),
        EL_UINT16 => u64::from(value::to_uint32(value) as u16),
        EL_INT32 => u64::from(value::to_int32(value) as u32),
        EL_UINT32 => u64::from(value::to_uint32(value)),
        EL_FLOAT32 => u64::from((value as f32).to_bits()),
        EL_FLOAT16 => u64::from(f16_bits(value)),
        _ => value.to_bits(),
    }
}

/// Number read back from little-endian integer bits of `kind`.
#[must_use]
pub(crate) fn number_from_bits(kind: u32, bits: u64) -> f64 {
    match kind {
        EL_INT8 => f64::from(bits as u8 as i8),
        EL_UINT8 | EL_UINT8_CLAMPED => f64::from(bits as u8),
        EL_INT16 => f64::from(bits as u16 as i16),
        EL_UINT16 => f64::from(bits as u16),
        EL_INT32 => f64::from(bits as u32 as i32),
        EL_UINT32 => f64::from(bits as u32),
        EL_FLOAT32 => f64::from(f32::from_bits(bits as u32)),
        EL_FLOAT16 => f16_value(bits as u16),
        _ => f64::from_bits(bits),
    }
}

/// Pack `width` little-endian bytes, reversing them when the caller asked for big-endian.
#[must_use]
pub(crate) fn pack_uint(width: usize, value: u64, little_endian: bool) -> [u8; 8] {
    let mut raw = value.to_le_bytes();
    let width = width.min(8);
    if !little_endian {
        raw[..width].reverse();
    }
    raw
}

/// Unpack `width` bytes into an integer. Big-endian bytes are reversed first.
#[must_use]
pub(crate) fn unpack_uint(bytes: &[u8], little_endian: bool) -> u64 {
    let width = bytes.len().min(8);
    let mut raw = [0u8; 8];
    raw[..width].copy_from_slice(&bytes[..width]);
    if !little_endian {
        raw[..width].reverse();
    }
    u64::from_le_bytes(raw)
}

/// Element width in bytes. An unknown kind is 1 so a corrupt id cannot divide by zero.
#[must_use]
pub(crate) fn element_size(kind: u32) -> usize {
    ELEMENTS
        .get(usize::try_from(kind).unwrap_or(usize::MAX))
        .map(|element| usize::try_from(element.size).unwrap_or(1))
        .unwrap_or(1)
}

/// BigInt content type.
#[must_use]
pub(crate) fn element_is_bigint(kind: u32) -> bool {
    ELEMENTS
        .get(usize::try_from(kind).unwrap_or(usize::MAX))
        .is_some_and(|element| element.bigint)
}

/// Constructor name, or `"TypedArray"` when `kind` is not one of the eleven.
#[must_use]
pub(crate) fn element_name(kind: u32) -> &'static str {
    ELEMENTS
        .get(usize::try_from(kind).unwrap_or(usize::MAX))
        .map(|element| element.name)
        .unwrap_or("TypedArray")
}

#[cfg(test)]
mod tests {
    use super::{
        EL_FLOAT32, EL_INT16, EL_UINT8_CLAMPED, bits_from_number, number_from_bits, pack_uint,
        to_uint8_clamp, unpack_uint,
    };

    #[test]
    fn uint8_clamp_rounds_ties_even() {
        assert_eq!(to_uint8_clamp(f64::NAN), 0);
        assert_eq!(to_uint8_clamp(-5.0), 0);
        assert_eq!(to_uint8_clamp(300.0), 255);
        assert_eq!(to_uint8_clamp(1.5), 2);
        assert_eq!(to_uint8_clamp(2.5), 2);
        assert_eq!(bits_from_number(EL_UINT8_CLAMPED, 1.5), 2);
    }

    #[test]
    fn endian_round_trip_and_float_bits() {
        let packed = pack_uint(4, 0x0403_0201, false);
        assert_eq!(&packed[..4], &[0x04, 0x03, 0x02, 0x01]);
        assert_eq!(unpack_uint(&packed[..4], false), 0x0403_0201);
        let little = pack_uint(2, 0x0201, true);
        assert_eq!(&little[..2], &[0x01, 0x02]);
        let bits = bits_from_number(EL_FLOAT32, -0.0);
        assert!(number_from_bits(EL_FLOAT32, bits).is_sign_negative());
        assert_eq!(
            number_from_bits(EL_INT16, bits_from_number(EL_INT16, -2.0)),
            -2.0
        );
    }
}
