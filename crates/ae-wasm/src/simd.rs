//! Relaxed SIMD lane semantics and NaN quieting.
//!
//! Spec: WebAssembly 3.0 §4.3.3 (NaN propagation), §4.3.4 (Vector numeric
//! operations), and §5.4.6 (Vector instructions); Relaxed SIMD proposal
//! §"Relaxed vector instructions".
//!
//! Relaxed SIMD deliberately leaves a small set of equivalent results per
//! instruction so engines may map them onto native vector units. This module
//! resolves each relaxed corner case the same way as the interpreter in
//! `exec.rs`, so a lane evaluated through this typed API and one evaluated by
//! the interpreter follow the same rules:
//!
//! | Instruction | Resolved behavior |
//! | --- | --- |
//! | `i8x16.relaxed_swizzle` | strict `i8x16.swizzle`: an out-of-range index yields zero |
//! | `i32x4.relaxed_trunc_*` | saturating truncation; NaN becomes zero |
//! | `*.relaxed_madd` / `relaxed_nmadd` | unfused `a * b + c` with intermediate rounding |
//! | `*.relaxed_laneselect` | `v128.bitselect` |
//! | `f32x4` / `f64x2` `relaxed_min` / `relaxed_max` | strict SIMD `min` / `max` lane semantics |
//! | `i16x8.relaxed_q15mulr_s` | `i16x8.q15mulr_sat_s` |
//! | `i16x8.relaxed_dot_i8x16_i7x16_s` | sign-extended byte pairs, wrapping `i16` sums |
//! | `i32x4.relaxed_dot_i8x16_i7x16_add_s` | sign-extended `i16` pair sums, wrapping `i32` sums plus accumulator |
//!
//! Every floating-point lane quiets a signaling NaN and keeps an input
//! payload where the specification permits one. An invalid operation
//! (`inf * 0`, `inf + -inf`) produces the canonical NaN.

/// Canonical quiet `f32` NaN produced by an invalid operation.
pub const CANONICAL_NAN_F32: u32 = 0x7fc0_0000;

/// Canonical quiet `f64` NaN produced by an invalid operation.
pub const CANONICAL_NAN_F64: u64 = 0x7ff8_0000_0000_0000;

/// `f32` sign bit.
const F32_SIGN: u32 = 0x8000_0000;
/// `f64` sign bit.
const F64_SIGN: u64 = 0x8000_0000_0000_0000;
/// `f32` quiet bit inside the mantissa.
const F32_QUIET: u32 = 0x0040_0000;
/// `f64` quiet bit inside the mantissa.
const F64_QUIET: u64 = 0x0008_0000_0000_0000;
/// `f32` payload bits below the quiet bit.
const F32_PAYLOAD: u32 = 0x003f_ffff;
/// `f64` payload bits below the quiet bit.
const F64_PAYLOAD: u64 = 0x0007_ffff_ffff_ffff;

/// Quiet an `f32` NaN bit pattern without changing its payload.
pub const fn quiet_nan_f32(bits: u32) -> u32 {
    bits | F32_QUIET
}

/// Quiet an `f64` NaN bit pattern without changing its payload.
pub const fn quiet_nan_f64(bits: u64) -> u64 {
    bits | F64_QUIET
}

/// Select the arithmetic NaN for a two-operand `f32` operation.
///
/// Spec: WebAssembly 3.0 §4.3.3. When either operand is a NaN the result is
/// an arithmetic NaN. An input carrying a payload is preferred so the payload
/// survives; a NaN without a payload is quieted in place. Two non-NaN
/// operands produce the canonical NaN, which is the invalid-operation result.
pub fn arithmetic_nan_f32(left: u32, right: u32) -> u32 {
    let left_nan = f32::from_bits(left).is_nan();
    let right_nan = f32::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return CANONICAL_NAN_F32;
    }
    if left_nan && (left & F32_PAYLOAD) != 0 {
        return quiet_nan_f32(left);
    }
    if right_nan && (right & F32_PAYLOAD) != 0 {
        return quiet_nan_f32(right);
    }
    if left_nan {
        quiet_nan_f32(left)
    } else {
        quiet_nan_f32(right)
    }
}

/// Select the arithmetic NaN for a two-operand `f64` operation.
///
/// Spec: WebAssembly 3.0 §4.3.3. See [`arithmetic_nan_f32`] for the payload
/// preference and the canonical fallback.
pub fn arithmetic_nan_f64(left: u64, right: u64) -> u64 {
    let left_nan = f64::from_bits(left).is_nan();
    let right_nan = f64::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return CANONICAL_NAN_F64;
    }
    if left_nan && (left & F64_PAYLOAD) != 0 {
        return quiet_nan_f64(left);
    }
    if right_nan && (right & F64_PAYLOAD) != 0 {
        return quiet_nan_f64(right);
    }
    if left_nan {
        quiet_nan_f64(left)
    } else {
        quiet_nan_f64(right)
    }
}

/// A 128-bit SIMD value stored as sixteen little-endian bytes.
///
/// Lane accessors interpret the byte string with the concrete shape named by
/// the method. Integer lanes use two's complement, so `i16x8` and `u16x8`
/// share a byte representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct V128 {
    bytes: [u8; 16],
}

impl V128 {
    /// The all-zero value.
    pub const ZERO: Self = Self { bytes: [0; 16] };

    /// Build a value from its little-endian bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self { bytes }
    }

    /// The value as sixteen little-endian bytes.
    pub const fn bytes(self) -> [u8; 16] {
        self.bytes
    }

    /// Read eight `u16` lanes.
    pub fn u16x8(self) -> [u16; 8] {
        let mut lanes = [0u16; 8];
        for (lane, chunk) in lanes.iter_mut().zip(self.bytes.as_chunks::<2>().0) {
            *lane = u16::from_le_bytes(*chunk);
        }
        lanes
    }

    /// Build a value from eight `u16` lanes.
    pub fn from_u16x8(lanes: [u16; 8]) -> Self {
        let mut bytes = [0u8; 16];
        for (chunk, lane) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(lanes) {
            *chunk = lane.to_le_bytes();
        }
        Self { bytes }
    }

    /// Read eight signed `i16` lanes.
    pub fn i16x8(self) -> [i16; 8] {
        self.u16x8().map(u16::cast_signed)
    }

    /// Build a value from eight signed `i16` lanes.
    pub fn from_i16x8(lanes: [i16; 8]) -> Self {
        Self::from_u16x8(lanes.map(i16::cast_unsigned))
    }

    /// Read sixteen `u8` lanes.
    pub fn u8x16(self) -> [u8; 16] {
        self.bytes
    }

    /// Read sixteen signed `i8` lanes.
    pub fn i8x16(self) -> [i8; 16] {
        self.bytes.map(u8::cast_signed)
    }

    /// Build a value from sixteen signed `i8` lanes.
    pub fn from_i8x16(lanes: [i8; 16]) -> Self {
        Self {
            bytes: lanes.map(i8::cast_unsigned),
        }
    }

    /// Read four `u32` lanes.
    pub fn u32x4(self) -> [u32; 4] {
        let mut lanes = [0u32; 4];
        for (lane, chunk) in lanes.iter_mut().zip(self.bytes.as_chunks::<4>().0) {
            *lane = u32::from_le_bytes(*chunk);
        }
        lanes
    }

    /// Build a value from four `u32` lanes.
    pub fn from_u32x4(lanes: [u32; 4]) -> Self {
        let mut bytes = [0u8; 16];
        for (chunk, lane) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(lanes) {
            *chunk = lane.to_le_bytes();
        }
        Self { bytes }
    }

    /// Read four signed `i32` lanes.
    pub fn i32x4(self) -> [i32; 4] {
        self.u32x4().map(u32::cast_signed)
    }

    /// Build a value from four signed `i32` lanes.
    pub fn from_i32x4(lanes: [i32; 4]) -> Self {
        Self::from_u32x4(lanes.map(i32::cast_unsigned))
    }

    /// Read two `u64` lanes.
    pub fn u64x2(self) -> [u64; 2] {
        let mut lanes = [0u64; 2];
        for (lane, chunk) in lanes.iter_mut().zip(self.bytes.as_chunks::<8>().0) {
            *lane = u64::from_le_bytes(*chunk);
        }
        lanes
    }

    /// Build a value from two `u64` lanes.
    pub fn from_u64x2(lanes: [u64; 2]) -> Self {
        let mut bytes = [0u8; 16];
        for (chunk, lane) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(lanes) {
            *chunk = lane.to_le_bytes();
        }
        Self { bytes }
    }

    /// Read four `f32` lanes by reinterpreting their bits.
    pub fn f32x4(self) -> [f32; 4] {
        self.u32x4().map(f32::from_bits)
    }

    /// Build a value from four `f32` lanes by reinterpreting their bits.
    pub fn from_f32x4(lanes: [f32; 4]) -> Self {
        Self::from_u32x4(lanes.map(f32::to_bits))
    }

    /// Read two `f64` lanes by reinterpreting their bits.
    pub fn f64x2(self) -> [f64; 2] {
        self.u64x2().map(f64::from_bits)
    }

    /// Build a value from two `f64` lanes by reinterpreting their bits.
    pub fn from_f64x2(lanes: [f64; 2]) -> Self {
        Self::from_u64x2(lanes.map(f64::to_bits))
    }

    /// Quiet every NaN `f32` lane, leaving other lanes untouched.
    ///
    /// Spec: WebAssembly 3.0 §4.3.3. Only the quiet bit changes, so a
    /// signaling payload becomes an arithmetic NaN with the same payload.
    #[must_use]
    pub fn quiet_nan_f32x4(self) -> Self {
        Self::from_f32x4(self.f32x4().map(|lane| {
            if lane.is_nan() {
                f32::from_bits(quiet_nan_f32(lane.to_bits()))
            } else {
                lane
            }
        }))
    }

    /// Quiet every NaN `f64` lane, leaving other lanes untouched.
    ///
    /// Spec: WebAssembly 3.0 §4.3.3.
    #[must_use]
    pub fn quiet_nan_f64x2(self) -> Self {
        Self::from_f64x2(self.f64x2().map(|lane| {
            if lane.is_nan() {
                f64::from_bits(quiet_nan_f64(lane.to_bits()))
            } else {
                lane
            }
        }))
    }

    /// `i8x16.relaxed_swizzle`.
    ///
    /// Spec: Relaxed SIMD §"relaxed swizzle". The strict `i8x16.swizzle`
    /// result is one permitted behavior: an index below 16 selects that byte
    /// and any other index yields zero.
    #[must_use]
    pub fn relaxed_swizzle(self, indices: Self) -> Self {
        let source = self.bytes;
        let mut bytes = [0u8; 16];
        for (byte, index) in bytes.iter_mut().zip(indices.bytes) {
            if index < 16 {
                *byte = source[usize::from(index)];
            }
        }
        Self { bytes }
    }

    /// `i32x4.relaxed_trunc_f32x4_s`.
    ///
    /// Spec: Relaxed SIMD §"relaxed truncation". Saturation is one permitted
    /// behavior and matches `i32x4.trunc_sat_f32x4_s`: NaN becomes zero and
    /// out-of-range values clamp to the lane bounds.
    #[must_use]
    pub fn relaxed_trunc_f32x4_s(self) -> Self {
        Self::from_i32x4(self.f32x4().map(trunc_sat_i32_f32))
    }

    /// `i32x4.relaxed_trunc_f32x4_u`.
    ///
    /// Spec: Relaxed SIMD §"relaxed truncation". NaN and negative values
    /// become zero; values above `u32::MAX` clamp to `u32::MAX`.
    #[must_use]
    pub fn relaxed_trunc_f32x4_u(self) -> Self {
        Self::from_u32x4(self.f32x4().map(trunc_sat_u32_f32))
    }

    /// `i32x4.relaxed_trunc_f64x2_s_zero`.
    ///
    /// Spec: Relaxed SIMD §"relaxed truncation". The two signed lanes saturate
    /// and the upper two `i32` lanes are zero.
    #[must_use]
    pub fn relaxed_trunc_f64x2_s_zero(self) -> Self {
        let lanes = self.f64x2();
        Self::from_i32x4([
            trunc_sat_i32_f64(lanes[0]),
            trunc_sat_i32_f64(lanes[1]),
            0,
            0,
        ])
    }

    /// `i32x4.relaxed_trunc_f64x2_u_zero`.
    ///
    /// Spec: Relaxed SIMD §"relaxed truncation". The two unsigned lanes
    /// saturate and the upper two `i32` lanes are zero.
    #[must_use]
    pub fn relaxed_trunc_f64x2_u_zero(self) -> Self {
        let lanes = self.f64x2();
        Self::from_u32x4([
            trunc_sat_u32_f64(lanes[0]),
            trunc_sat_u32_f64(lanes[1]),
            0,
            0,
        ])
    }

    /// `f32x4.relaxed_madd`: unfused `a * b + c`.
    ///
    /// Spec: Relaxed SIMD §"relaxed fused multiply-add". The unfused form with
    /// intermediate rounding is one permitted behavior; an input NaN is
    /// quieted and an invalid operation yields the canonical NaN.
    #[must_use]
    pub fn relaxed_madd_f32x4(self, right: Self, addend: Self) -> Self {
        Self::relaxed_madd_f32x4_with(self, right, addend, false)
    }

    /// `f32x4.relaxed_nmadd`: unfused `-a * b + c`.
    ///
    /// Spec: Relaxed SIMD §"relaxed fused multiply-add". See
    /// [`Self::relaxed_madd_f32x4`].
    #[must_use]
    pub fn relaxed_nmadd_f32x4(self, right: Self, addend: Self) -> Self {
        Self::relaxed_madd_f32x4_with(self, right, addend, true)
    }

    /// `f64x2.relaxed_madd`: unfused `a * b + c`.
    ///
    /// Spec: Relaxed SIMD §"relaxed fused multiply-add".
    #[must_use]
    pub fn relaxed_madd_f64x2(self, right: Self, addend: Self) -> Self {
        Self::relaxed_madd_f64x2_with(self, right, addend, false)
    }

    /// `f64x2.relaxed_nmadd`: unfused `-a * b + c`.
    ///
    /// Spec: Relaxed SIMD §"relaxed fused multiply-add".
    #[must_use]
    pub fn relaxed_nmadd_f64x2(self, right: Self, addend: Self) -> Self {
        Self::relaxed_madd_f64x2_with(self, right, addend, true)
    }

    /// `*.relaxed_laneselect`: bitwise lane select.
    ///
    /// Spec: Relaxed SIMD §"relaxed laneselect". `v128.bitselect` is the
    /// permitted behavior, so the shape does not affect the result: a set mask
    /// bit takes from `self` and a clear mask bit takes from `right`.
    #[must_use]
    pub fn relaxed_laneselect(self, right: Self, mask: Self) -> Self {
        let mut bytes = [0u8; 16];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = (self.bytes[at] & mask.bytes[at]) | (right.bytes[at] & !mask.bytes[at]);
        }
        Self { bytes }
    }

    /// `f32x4.relaxed_min`.
    ///
    /// Spec: Relaxed SIMD §"relaxed min/max". The strict `f32x4.min` lane
    /// semantics are permitted: a NaN operand is quieted, `-0` wins over `+0`,
    /// and otherwise the smaller lane is returned.
    #[must_use]
    pub fn relaxed_min_f32x4(self, right: Self) -> Self {
        let left = self.u32x4();
        let right = right.u32x4();
        Self::from_u32x4([
            min_f32_bits(left[0], right[0]),
            min_f32_bits(left[1], right[1]),
            min_f32_bits(left[2], right[2]),
            min_f32_bits(left[3], right[3]),
        ])
    }

    /// `f32x4.relaxed_max`.
    ///
    /// Spec: Relaxed SIMD §"relaxed min/max". The strict `f32x4.max` lane
    /// semantics are permitted: a NaN operand is quieted, `+0` wins over `-0`,
    /// and otherwise the larger lane is returned.
    #[must_use]
    pub fn relaxed_max_f32x4(self, right: Self) -> Self {
        let left = self.u32x4();
        let right = right.u32x4();
        Self::from_u32x4([
            max_f32_bits(left[0], right[0]),
            max_f32_bits(left[1], right[1]),
            max_f32_bits(left[2], right[2]),
            max_f32_bits(left[3], right[3]),
        ])
    }

    /// `f64x2.relaxed_min`.
    ///
    /// Spec: Relaxed SIMD §"relaxed min/max". See
    /// [`Self::relaxed_min_f32x4`] for the resolved lane semantics.
    #[must_use]
    pub fn relaxed_min_f64x2(self, right: Self) -> Self {
        let left = self.u64x2();
        let right = right.u64x2();
        Self::from_u64x2([
            min_f64_bits(left[0], right[0]),
            min_f64_bits(left[1], right[1]),
        ])
    }

    /// `f64x2.relaxed_max`.
    ///
    /// Spec: Relaxed SIMD §"relaxed min/max". See
    /// [`Self::relaxed_max_f32x4`] for the resolved lane semantics.
    #[must_use]
    pub fn relaxed_max_f64x2(self, right: Self) -> Self {
        let left = self.u64x2();
        let right = right.u64x2();
        Self::from_u64x2([
            max_f64_bits(left[0], right[0]),
            max_f64_bits(left[1], right[1]),
        ])
    }

    /// `i16x8.relaxed_q15mulr_s`.
    ///
    /// Spec: Relaxed SIMD §"relaxed q15mulr". `i16x8.q15mulr_sat_s` is one
    /// permitted behavior: each lane computes `(a * b + 0x4000) >> 15` with
    /// saturating `i16` bounds.
    #[must_use]
    pub fn relaxed_q15mulr_s_i16x8(self, right: Self) -> Self {
        let left = self.i16x8();
        let right = right.i16x8();
        let mut lanes = [0i16; 8];
        for (lane, (a, b)) in lanes.iter_mut().zip(left.into_iter().zip(right)) {
            let product = i32::from(a) * i32::from(b) + 0x4000;
            let shifted = product >> 15;
            let clamped = shifted.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
            *lane = wrapping_i16(clamped);
        }
        Self::from_i16x8(lanes)
    }

    /// `i16x8.relaxed_dot_i8x16_i7x16_s`.
    ///
    /// Spec: Relaxed SIMD §"relaxed dot product". Both operands sign-extend
    /// from bytes, adjacent pairs multiply, and each pair sum wraps into one
    /// `i16` lane.
    #[must_use]
    pub fn relaxed_dot_i8x16_i7x16_s(self, right: Self) -> Self {
        let left = self.i8x16();
        let right = right.i8x16();
        let mut lanes = [0i16; 8];
        for (lane, output) in lanes.iter_mut().enumerate() {
            let first = i32::from(left[lane * 2]) * i32::from(right[lane * 2]);
            let second = i32::from(left[lane * 2 + 1]) * i32::from(right[lane * 2 + 1]);
            *output = wrapping_i16(first.wrapping_add(second));
        }
        Self::from_i16x8(lanes)
    }

    /// `i32x4.relaxed_dot_i8x16_i7x16_add_s`.
    ///
    /// Spec: Relaxed SIMD §"relaxed dot product". The `i16` dot lanes of
    /// [`Self::relaxed_dot_i8x16_i7x16_s`] sign-extend pairwise into `i32`
    /// sums, and the accumulator adds lane-wise with wrapping arithmetic.
    #[must_use]
    pub fn relaxed_dot_i8x16_i7x16_add_s(self, right: Self, accumulator: Self) -> Self {
        let dot = self.relaxed_dot_i8x16_i7x16_s(right).i16x8();
        let accumulator = accumulator.u32x4();
        let mut lanes = [0u32; 4];
        for (lane, output) in lanes.iter_mut().enumerate() {
            let sum = i32::from(dot[lane * 2]).wrapping_add(i32::from(dot[lane * 2 + 1]));
            let addend = i32::from_ne_bytes(accumulator[lane].to_ne_bytes());
            *output = u32::from_ne_bytes(sum.wrapping_add(addend).to_ne_bytes());
        }
        Self::from_u32x4(lanes)
    }

    fn relaxed_madd_f32x4_with(self, right: Self, addend: Self, negated: bool) -> Self {
        let left = self.f32x4();
        let right = right.f32x4();
        let addend = addend.f32x4();
        let mut lanes = [0f32; 4];
        for (lane, ((a, b), c)) in lanes
            .iter_mut()
            .zip(left.into_iter().zip(right).zip(addend))
        {
            *lane = relaxed_madd_f32_lane(a, b, c, negated);
        }
        Self::from_f32x4(lanes)
    }

    fn relaxed_madd_f64x2_with(self, right: Self, addend: Self, negated: bool) -> Self {
        let left = self.f64x2();
        let right = right.f64x2();
        let addend = addend.f64x2();
        let mut lanes = [0f64; 2];
        for (lane, ((a, b), c)) in lanes
            .iter_mut()
            .zip(left.into_iter().zip(right).zip(addend))
        {
            *lane = relaxed_madd_f64_lane(a, b, c, negated);
        }
        Self::from_f64x2(lanes)
    }
}

/// A fused multiply-add that is deliberately evaluated unfused.
fn relaxed_madd_f32_lane(a: f32, b: f32, c: f32, negated: bool) -> f32 {
    if a.is_nan() {
        return f32::from_bits(quiet_nan_f32(a.to_bits()));
    }
    if b.is_nan() {
        return f32::from_bits(quiet_nan_f32(b.to_bits()));
    }
    if c.is_nan() {
        return f32::from_bits(quiet_nan_f32(c.to_bits()));
    }
    let factor = if negated { -a } else { a };
    let product = factor * b;
    if product.is_nan() {
        return f32::from_bits(CANONICAL_NAN_F32);
    }
    let sum = product + c;
    if sum.is_nan() {
        return f32::from_bits(CANONICAL_NAN_F32);
    }
    sum
}

/// A fused multiply-add that is deliberately evaluated unfused.
fn relaxed_madd_f64_lane(a: f64, b: f64, c: f64, negated: bool) -> f64 {
    if a.is_nan() {
        return f64::from_bits(quiet_nan_f64(a.to_bits()));
    }
    if b.is_nan() {
        return f64::from_bits(quiet_nan_f64(b.to_bits()));
    }
    if c.is_nan() {
        return f64::from_bits(quiet_nan_f64(c.to_bits()));
    }
    let factor = if negated { -a } else { a };
    let product = factor * b;
    if product.is_nan() {
        return f64::from_bits(CANONICAL_NAN_F64);
    }
    let sum = product + c;
    if sum.is_nan() {
        return f64::from_bits(CANONICAL_NAN_F64);
    }
    sum
}

#[allow(clippy::float_cmp)]
fn min_f32_bits(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return quiet_nan_f32(left);
    }
    if b.is_nan() {
        return quiet_nan_f32(right);
    }
    if a == b && a == 0.0 {
        return (left | right) & F32_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn max_f32_bits(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return quiet_nan_f32(left);
    }
    if b.is_nan() {
        return quiet_nan_f32(right);
    }
    if a == b && a == 0.0 {
        return (left & right) & F32_SIGN;
    }
    if a > b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn min_f64_bits(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return quiet_nan_f64(left);
    }
    if b.is_nan() {
        return quiet_nan_f64(right);
    }
    if a == b && a == 0.0 {
        return (left | right) & F64_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn max_f64_bits(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return quiet_nan_f64(left);
    }
    if b.is_nan() {
        return quiet_nan_f64(right);
    }
    if a == b && a == 0.0 {
        return (left & right) & F64_SIGN;
    }
    if a > b { left } else { right }
}

/// Truncate toward zero and saturate, mapping NaN to zero.
///
/// Spec: WebAssembly 3.0 §4.3.4 (`i32.trunc_sat_f32_s`). Rust's
/// float-to-integer `as` casts were defined to saturate and map NaN to zero,
/// which is exactly this operation.
#[allow(clippy::cast_possible_truncation)]
fn trunc_sat_i32_f32(value: f32) -> i32 {
    value as i32
}

/// Truncate toward zero and saturate, mapping NaN and negatives to zero.
///
/// Spec: WebAssembly 3.0 §4.3.4 (`i32.trunc_sat_f32_u`).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_sat_u32_f32(value: f32) -> u32 {
    value as u32
}

/// Truncate toward zero and saturate, mapping NaN to zero.
///
/// Spec: WebAssembly 3.0 §4.3.4 (`i32.trunc_sat_f64_s`).
#[allow(clippy::cast_possible_truncation)]
fn trunc_sat_i32_f64(value: f64) -> i32 {
    value as i32
}

/// Truncate toward zero and saturate, mapping NaN and negatives to zero.
///
/// Spec: WebAssembly 3.0 §4.3.4 (`i32.trunc_sat_f64_u`).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_sat_u32_f64(value: f64) -> u32 {
    value as u32
}

/// Reinterpret the low sixteen bits of an `i32` as an `i16`.
fn wrapping_i16(value: i32) -> i16 {
    let bits = value.to_le_bytes();
    i16::from_le_bytes([bits[0], bits[1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_bits(lanes: [f32; 4]) -> [u32; 4] {
        lanes.map(f32::to_bits)
    }

    fn f64_bits(lanes: [f64; 2]) -> [u64; 2] {
        lanes.map(f64::to_bits)
    }

    #[test]
    fn lane_layout_round_trips() {
        let bytes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let value = V128::from_bytes(bytes);
        assert_eq!(value.bytes(), bytes);
        assert_eq!(value.u8x16(), bytes);
        assert_eq!(
            value.i8x16(),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
        );
        assert_eq!(
            value.u16x8(),
            [
                0x0100, 0x0302, 0x0504, 0x0706, 0x0908, 0x0b0a, 0x0d0c, 0x0f0e
            ]
        );
        assert_eq!(
            value.u32x4(),
            [0x0302_0100, 0x0706_0504, 0x0b0a_0908, 0x0f0e_0d0c]
        );
        assert_eq!(
            value.u64x2(),
            [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908]
        );

        let signed = V128::from_i16x8([-1, 2, -3, 4, -5, 6, -7, 8]);
        assert_eq!(signed.i16x8(), [-1, 2, -3, 4, -5, 6, -7, 8]);
        assert_eq!(signed.u16x8(), [0xffff, 2, 0xfffd, 4, 0xfffb, 6, 0xfff9, 8]);

        let signed_bytes =
            V128::from_i8x16([-128, -1, 0, 1, 127, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(signed_bytes.i8x16()[..5], [-128, -1, 0, 1, 127]);
        assert_eq!(
            signed_bytes.bytes(),
            [0x80, 0xff, 0, 1, 0x7f, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );

        let floats = V128::from_f32x4([1.0, -2.5, f32::INFINITY, -0.0]);
        assert_eq!(
            floats.u32x4(),
            [
                1.0f32.to_bits(),
                (-2.5f32).to_bits(),
                f32::INFINITY.to_bits(),
                (-0.0f32).to_bits()
            ]
        );
        assert_eq!(V128::from_f64x2([1.5, -2.5]).u64x2(), f64_bits([1.5, -2.5]));
        assert_eq!(V128::ZERO.bytes(), [0; 16]);
    }

    #[test]
    fn relaxed_swizzle_zeroes_out_of_range_indices() {
        let source = V128::from_i8x16([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        let indices = V128::from_i8x16([15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, -1]);
        assert_eq!(
            source.relaxed_swizzle(indices).i8x16(),
            [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0]
        );

        // Indices 16 and above, including 0x80 and 0xff, are out of range.
        let out_of_range =
            V128::from_i8x16([16, 17, 32, 0x7f, -128, -1, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            source.relaxed_swizzle(out_of_range).i8x16(),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn relaxed_truncation_saturates() {
        let floats = V128::from_f32x4([1.5, -2.5, 3e10, f32::from_bits(0x7fc0_0000)]);
        assert_eq!(floats.relaxed_trunc_f32x4_s().i32x4(), [1, -2, i32::MAX, 0]);
        assert_eq!(floats.relaxed_trunc_f32x4_u().u32x4(), [1, 0, u32::MAX, 0]);

        let extremes = V128::from_f32x4([f32::NEG_INFINITY, f32::INFINITY, -0.5, -0.0]);
        assert_eq!(
            extremes.relaxed_trunc_f32x4_s().i32x4(),
            [i32::MIN, i32::MAX, 0, 0]
        );
        assert_eq!(
            extremes.relaxed_trunc_f32x4_u().u32x4(),
            [0, u32::MAX, 0, 0]
        );

        let doubles = V128::from_f64x2([1.5, -2.5]);
        assert_eq!(doubles.relaxed_trunc_f64x2_s_zero().i32x4(), [1, -2, 0, 0]);
        assert_eq!(doubles.relaxed_trunc_f64x2_u_zero().u32x4(), [1, 0, 0, 0]);

        let double_extremes =
            V128::from_f64x2([f64::NEG_INFINITY, f64::from_bits(0x7ff8_0000_0000_0000)]);
        assert_eq!(
            double_extremes.relaxed_trunc_f64x2_s_zero().i32x4(),
            [i32::MIN, 0, 0, 0]
        );
    }

    #[test]
    fn relaxed_madd_and_nmadd_are_unfused() {
        let left = V128::from_f32x4([2.0, 3.0, 4.0, 5.0]);
        let right = V128::from_f32x4([5.0, 4.0, 3.0, 2.0]);
        let addend = V128::from_f32x4([1.0, 1.0, 1.0, 1.0]);
        assert_eq!(
            left.relaxed_madd_f32x4(right, addend).u32x4(),
            f32_bits([11.0, 13.0, 13.0, 11.0])
        );
        assert_eq!(
            left.relaxed_nmadd_f32x4(right, addend).u32x4(),
            f32_bits([-9.0, -11.0, -11.0, -9.0])
        );

        // (1 + 2^-23)^2 rounds to 1 + 2^-22, so subtracting 1 + 2^-22 is
        // exactly zero when the multiply and add round separately. A fused
        // evaluation would keep the 2^-46 residue and return 0x2880_0000.
        let unit = f32::from_bits(0x3f80_0001);
        let rounded = f32::from_bits(0x3f80_0002);
        let rounding = V128::from_f32x4([unit; 4])
            .relaxed_madd_f32x4(V128::from_f32x4([unit; 4]), V128::from_f32x4([-rounded; 4]));
        assert_eq!(rounding.u32x4(), [0; 4]);

        let left64 = V128::from_f64x2([2.0, 3.0]);
        let right64 = V128::from_f64x2([5.0, 4.0]);
        let addend64 = V128::from_f64x2([1.0, 1.0]);
        assert_eq!(
            left64.relaxed_madd_f64x2(right64, addend64).u64x2(),
            f64_bits([11.0, 13.0])
        );
        assert_eq!(
            left64.relaxed_nmadd_f64x2(right64, addend64).u64x2(),
            f64_bits([-9.0, -11.0])
        );
    }

    #[test]
    fn relaxed_madd_quiets_nan_and_invalid_operations() {
        let signaling = f32::from_bits(0x7f80_0001);
        let left = V128::from_f32x4([signaling, f32::INFINITY, 1.0, -0.0]);
        let right = V128::from_f32x4([2.0, 0.0, 1.0, 1.0]);
        let addend = V128::from_f32x4([1.0, 1.0, f32::from_bits(0x7f80_0002), 1.0]);
        assert_eq!(
            left.relaxed_madd_f32x4(right, addend).u32x4(),
            [
                0x7fc0_0001,
                CANONICAL_NAN_F32,
                0x7fc0_0002,
                1.0f32.to_bits()
            ]
        );

        let signaling64 = f64::from_bits(0x7ff0_0000_0000_0003);
        let result = V128::from_f64x2([signaling64, f64::INFINITY])
            .relaxed_madd_f64x2(V128::from_f64x2([0.0, 0.0]), V128::from_f64x2([0.0, 0.0]));
        assert_eq!(result.u64x2(), [0x7ff8_0000_0000_0003, CANONICAL_NAN_F64]);
    }

    #[test]
    fn relaxed_laneselect_is_bitselect() {
        let first = V128::from_bytes([0xF0; 16]);
        let second = V128::from_bytes([0xCC; 16]);
        let mask = V128::from_bytes([
            0xFF, 0, 0xFF, 0, 0, 0xFF, 0, 0xFF, 0xFF, 0, 0xFF, 0, 0, 0xFF, 0, 0xFF,
        ]);
        assert_eq!(
            first.relaxed_laneselect(second, mask).bytes(),
            [
                0xF0, 0xCC, 0xF0, 0xCC, 0xCC, 0xF0, 0xCC, 0xF0, 0xF0, 0xCC, 0xF0, 0xCC, 0xCC, 0xF0,
                0xCC, 0xF0
            ]
        );
        assert_eq!(
            V128::ZERO
                .relaxed_laneselect(first, V128::from_bytes([0xFF; 16]))
                .bytes(),
            [0; 16]
        );
        assert_eq!(
            first
                .relaxed_laneselect(V128::ZERO, V128::from_bytes([0xFF; 16]))
                .bytes(),
            [0xF0; 16]
        );
    }

    #[test]
    fn relaxed_min_max_handle_zeros_and_nan() {
        let left = V128::from_f32x4([1.0, 5.0, -2.0, f32::from_bits(0x7f80_0001)]);
        let right = V128::from_f32x4([2.0, 3.0, -1.0, 1.0]);
        assert_eq!(
            left.relaxed_min_f32x4(right).u32x4(),
            f32_bits([1.0, 3.0, -2.0, f32::from_bits(0x7fc0_0001)])
        );
        assert_eq!(
            left.relaxed_max_f32x4(right).u32x4(),
            f32_bits([2.0, 5.0, -1.0, f32::from_bits(0x7fc0_0001)])
        );

        let zero = V128::from_f32x4([0.0; 4]);
        let negative_zero = V128::from_f32x4([-0.0; 4]);
        assert_eq!(
            zero.relaxed_min_f32x4(negative_zero).u32x4(),
            [0x8000_0000; 4]
        );
        assert_eq!(zero.relaxed_max_f32x4(negative_zero).u32x4(), [0; 4]);

        let left64 = V128::from_f64x2([f64::from_bits(0x7ff0_0000_0000_0005), 4.0]);
        let right64 = V128::from_f64x2([1.0, 9.0]);
        assert_eq!(
            left64.relaxed_min_f64x2(right64).u64x2(),
            [0x7ff8_0000_0000_0005, 4.0f64.to_bits()]
        );
        assert_eq!(
            left64.relaxed_max_f64x2(right64).u64x2(),
            [0x7ff8_0000_0000_0005, 9.0f64.to_bits()]
        );
    }

    #[test]
    fn relaxed_q15mulr_saturates() {
        let left = V128::from_i16x8([0x4000, 1, -32768, -32768, 32767, -1, 12345, 0]);
        let right = V128::from_i16x8([0x4000, 1, -32768, 32767, 32767, -1, 12345, 0]);
        assert_eq!(
            left.relaxed_q15mulr_s_i16x8(right).i16x8(),
            [0x2000, 0, 32767, -32767, 32766, 0, 4651, 0]
        );
    }

    #[test]
    fn relaxed_dot_products_sign_extend_and_wrap() {
        let left = V128::from_i8x16([1, 2, 3, 4, 5, 6, 7, 8, -128, 127, 100, -100, 1, 1, 2, 2]);
        let right = V128::from_i8x16([2, 3, 4, 5, 6, 7, 8, 9, 2, 3, 4, 5, 1, 2, 3, 4]);
        assert_eq!(
            left.relaxed_dot_i8x16_i7x16_s(right).i16x8(),
            [8, 32, 72, 128, 125, -100, 3, 14]
        );

        // -128 * -128 = 16384; two of them wrap the i16 lane to -32768.
        let extremes = V128::from_i8x16([-128; 16]);
        assert_eq!(
            extremes.relaxed_dot_i8x16_i7x16_s(extremes).i16x8(),
            [-32768; 8]
        );

        let accumulator = V128::from_i32x4([1, 2, 3, -1]);
        assert_eq!(
            left.relaxed_dot_i8x16_i7x16_add_s(right, accumulator)
                .i32x4(),
            [41, 202, 28, 16]
        );
    }

    #[test]
    fn nan_quieting_preserves_payloads() {
        assert_eq!(quiet_nan_f32(0x7f80_0001), 0x7fc0_0001);
        assert_eq!(quiet_nan_f64(0x7ff0_0000_0000_0001), 0x7ff8_0000_0000_0001);
        assert_eq!(CANONICAL_NAN_F32, quiet_nan_f32(CANONICAL_NAN_F32));
        assert_eq!(CANONICAL_NAN_F64, quiet_nan_f64(CANONICAL_NAN_F64));

        // A payload on the left is preferred, then a payload on the right.
        assert_eq!(arithmetic_nan_f32(0x7f80_0002, 0x7fc0_0003), 0x7fc0_0002);
        assert_eq!(arithmetic_nan_f32(0x7fc0_0000, 0x7f80_0004), 0x7fc0_0004);
        // A NaN without a payload is quieted in place.
        assert_eq!(
            arithmetic_nan_f32(0x7fc0_0000, 1.0f32.to_bits()),
            0x7fc0_0000
        );
        // Two non-NaN operands cannot produce a NaN through this helper.
        assert_eq!(
            arithmetic_nan_f32(1.0f32.to_bits(), 2.0f32.to_bits()),
            CANONICAL_NAN_F32
        );

        assert_eq!(
            arithmetic_nan_f64(0x7ff8_0000_0000_0000, 0x7ff0_0000_0000_0009),
            0x7ff8_0000_0000_0009
        );
        assert_eq!(
            arithmetic_nan_f64(1.0f64.to_bits(), 2.0f64.to_bits()),
            CANONICAL_NAN_F64
        );

        let vector = V128::from_f32x4([
            f32::from_bits(0x7f80_0001),
            1.0,
            f32::from_bits(0x7fc0_0002),
            -0.0,
        ]);
        assert_eq!(
            vector.quiet_nan_f32x4().u32x4(),
            f32_bits([
                f32::from_bits(0x7fc0_0001),
                1.0,
                f32::from_bits(0x7fc0_0002),
                -0.0
            ])
        );

        let vector64 = V128::from_f64x2([f64::from_bits(0x7ff0_0000_0000_0003), 2.0]);
        assert_eq!(
            vector64.quiet_nan_f64x2().u64x2(),
            [0x7ff8_0000_0000_0003, 2.0f64.to_bits()]
        );
    }
}
