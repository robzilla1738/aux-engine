//! Element codec for `ArrayBuffer` views.
//!
//! Spec: ECMA-262 §6.2.9 (Data Blocks), §7.1.23 (`CanonicalNumericIndexString`),
//! `ToUint8Clamp`, `ToBigInt64`, and `ToBigUint64`. Typed arrays are little-endian.
//! `DataView` selects endianness per call. `SharedArrayBuffer` is not a kind here.

use crate::value;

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
pub(crate) const ELEMENTS: [ElementKind; 11] = [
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
