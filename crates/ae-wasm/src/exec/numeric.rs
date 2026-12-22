use super::*;

impl StoreInner {
    /// Wide-arithmetic composition: operands and results are `lo, hi` pairs
    /// with the high word on top of the stack.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn wide_op(stack: &mut Vec<Value>, op: crate::op::WideOp) -> Result<(), Error> {
        use crate::op::WideOp;
        let (result_lo, result_hi) = match op {
            WideOp::Add128 | WideOp::Sub128 => {
                let yhi = pop_i64(stack)?;
                let ylo = pop_i64(stack)?;
                let xhi = pop_i64(stack)?;
                let xlo = pop_i64(stack)?;
                let x = (u128::from(xhi) << 64) | u128::from(xlo);
                let y = (u128::from(yhi) << 64) | u128::from(ylo);
                let result = match op {
                    WideOp::Add128 => x.wrapping_add(y),
                    _ => x.wrapping_sub(y),
                };
                (result as u64, (result >> 64) as u64)
            }
            WideOp::MulWideS => {
                let rhs = pop_i64(stack)?.cast_signed();
                let lhs = pop_i64(stack)?.cast_signed();
                let result = i128::from(lhs).wrapping_mul(i128::from(rhs));
                (result as u64, (result >> 64) as u64)
            }
            WideOp::MulWideU => {
                let rhs = pop_i64(stack)?;
                let lhs = pop_i64(stack)?;
                let result = u128::from(lhs).wrapping_mul(u128::from(rhs));
                (result as u64, (result >> 64) as u64)
            }
        };
        stack.push(Value::I64(result_lo));
        stack.push(Value::I64(result_hi));
        Ok(())
    }
}

pub(super) fn unary(width: Width, op: Un, value: Value) -> Result<Value, Error> {
    match (width, value) {
        (Width::I32, Value::I32(bits)) => Ok(Value::I32(match op {
            Un::Clz => bits.leading_zeros(),
            Un::Ctz => bits.trailing_zeros(),
            Un::Popcnt => bits.count_ones(),
            Un::Eqz => u32::from(bits == 0),
        })),
        (Width::I64, Value::I64(bits)) => match op {
            Un::Eqz => Ok(Value::I32(u32::from(bits == 0))),
            Un::Clz => Ok(Value::I64(u64::from(bits.leading_zeros()))),
            Un::Ctz => Ok(Value::I64(u64::from(bits.trailing_zeros()))),
            Un::Popcnt => Ok(Value::I64(u64::from(bits.count_ones()))),
        },
        _ => Err(Error::broken("unary")),
    }
}

pub(super) fn binary(width: Width, op: Bin, left: Value, right: Value) -> Result<Value, Error> {
    match (width, left, right) {
        (Width::I32, Value::I32(lhs), Value::I32(rhs)) => Ok(Value::I32(bin_i32(op, lhs, rhs)?)),
        (Width::I64, Value::I64(lhs), Value::I64(rhs)) => Ok(Value::I64(bin_i64(op, lhs, rhs)?)),
        _ => Err(Error::broken("binary")),
    }
}

fn bin_i32(op: Bin, left: u32, right: u32) -> Result<u32, Trap> {
    Ok(match op {
        Bin::Add => left.wrapping_add(right),
        Bin::Sub => left.wrapping_sub(right),
        Bin::Mul => left.wrapping_mul(right),
        Bin::DivS => div_s32(left, right)?,
        Bin::DivU => div_u32(left, right)?,
        Bin::RemS => rem_s32(left, right)?,
        Bin::RemU => rem_u32(left, right)?,
        Bin::And => left & right,
        Bin::Or => left | right,
        Bin::Xor => left ^ right,
        Bin::Shl => left.wrapping_shl(right),
        Bin::ShrU => left.wrapping_shr(right),
        Bin::ShrS => shr_s32(left, right),
        Bin::Rotl => left.rotate_left(right),
        Bin::Rotr => left.rotate_right(right),
    })
}

fn bin_i64(op: Bin, left: u64, right: u64) -> Result<u64, Error> {
    let shift = u32::try_from(right & 63).map_err(|_| Error::broken("shift"))?;
    Ok(match op {
        Bin::Add => left.wrapping_add(right),
        Bin::Sub => left.wrapping_sub(right),
        Bin::Mul => left.wrapping_mul(right),
        Bin::DivS => div_s64(left, right)?,
        Bin::DivU => div_u64(left, right)?,
        Bin::RemS => rem_s64(left, right)?,
        Bin::RemU => rem_u64(left, right)?,
        Bin::And => left & right,
        Bin::Or => left | right,
        Bin::Xor => left ^ right,
        Bin::Shl => left.wrapping_shl(shift),
        Bin::ShrU => left.wrapping_shr(shift),
        Bin::ShrS => shr_s64(left, shift),
        Bin::Rotl => left.rotate_left(shift),
        Bin::Rotr => left.rotate_right(shift),
    })
}

fn div_s32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i32::from_ne_bytes(left.to_ne_bytes());
    let divisor = i32::from_ne_bytes(right.to_ne_bytes());
    if dividend == i32::MIN && divisor == -1 {
        return Err(Trap::IntegerOverflow);
    }
    Ok(u32::from_ne_bytes((dividend / divisor).to_ne_bytes()))
}

fn rem_s32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i32::from_ne_bytes(left.to_ne_bytes());
    let divisor = i32::from_ne_bytes(right.to_ne_bytes());
    if dividend == i32::MIN && divisor == -1 {
        return Ok(0);
    }
    Ok(u32::from_ne_bytes((dividend % divisor).to_ne_bytes()))
}

fn div_u32(left: u32, right: u32) -> Result<u32, Trap> {
    left.checked_div(right).ok_or(Trap::IntegerDivideByZero)
}

fn rem_u32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        Err(Trap::IntegerDivideByZero)
    } else {
        Ok(left % right)
    }
}

fn shr_s32(left: u32, right: u32) -> u32 {
    let signed = i32::from_ne_bytes(left.to_ne_bytes());
    u32::from_ne_bytes(signed.wrapping_shr(right).to_ne_bytes())
}

fn div_s64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i64::from_ne_bytes(left.to_ne_bytes());
    let divisor = i64::from_ne_bytes(right.to_ne_bytes());
    if dividend == i64::MIN && divisor == -1 {
        return Err(Trap::IntegerOverflow);
    }
    Ok(u64::from_ne_bytes((dividend / divisor).to_ne_bytes()))
}

fn rem_s64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i64::from_ne_bytes(left.to_ne_bytes());
    let divisor = i64::from_ne_bytes(right.to_ne_bytes());
    if dividend == i64::MIN && divisor == -1 {
        return Ok(0);
    }
    Ok(u64::from_ne_bytes((dividend % divisor).to_ne_bytes()))
}

fn div_u64(left: u64, right: u64) -> Result<u64, Trap> {
    left.checked_div(right).ok_or(Trap::IntegerDivideByZero)
}

fn rem_u64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        Err(Trap::IntegerDivideByZero)
    } else {
        Ok(left % right)
    }
}

fn shr_s64(left: u64, shift: u32) -> u64 {
    let signed = i64::from_ne_bytes(left.to_ne_bytes());
    u64::from_ne_bytes(signed.wrapping_shr(shift).to_ne_bytes())
}

/// Spec: WebAssembly 3.0 §4.3 (`fabs`, `fneg`, `fceil`, `ffloor`, `ftrunc`,
/// `fnearest`, `fsqrt`). `abs` clears the sign bit and `neg` flips it; both
/// keep a NaN payload. `nearest` is `round_ties_even` (IEEE roundTiesToEven).
/// `sqrt` of a negative non-zero number is a NaN and does not trap.
/// `sqrt(-0)` is `-0`.
pub(super) fn float_unary(width: FloatWidth, op: FloatUn, value: Value) -> Result<Value, Error> {
    match (width, value) {
        (FloatWidth::F32, Value::F32(bits)) => Ok(Value::F32(un_f32(op, bits))),
        (FloatWidth::F64, Value::F64(bits)) => Ok(Value::F64(un_f64(op, bits))),
        _ => Err(Error::broken("float unary")),
    }
}

pub(super) fn un_f32(op: FloatUn, bits: u32) -> u32 {
    match op {
        FloatUn::Abs => bits & !F32_SIGN,
        FloatUn::Neg => bits ^ F32_SIGN,
        FloatUn::Ceil => unary_float_result32(bits, f32::from_bits(bits).ceil()),
        FloatUn::Floor => unary_float_result32(bits, f32::from_bits(bits).floor()),
        FloatUn::Trunc => unary_float_result32(bits, f32::from_bits(bits).trunc()),
        FloatUn::Nearest => unary_float_result32(bits, f32::from_bits(bits).round_ties_even()),
        FloatUn::Sqrt => unary_float_result32(bits, f32::from_bits(bits).sqrt()),
    }
}

pub(super) fn un_f64(op: FloatUn, bits: u64) -> u64 {
    match op {
        FloatUn::Abs => bits & !F64_SIGN,
        FloatUn::Neg => bits ^ F64_SIGN,
        FloatUn::Ceil => unary_float_result64(bits, f64::from_bits(bits).ceil()),
        FloatUn::Floor => unary_float_result64(bits, f64::from_bits(bits).floor()),
        FloatUn::Trunc => unary_float_result64(bits, f64::from_bits(bits).trunc()),
        FloatUn::Nearest => unary_float_result64(bits, f64::from_bits(bits).round_ties_even()),
        FloatUn::Sqrt => unary_float_result64(bits, f64::from_bits(bits).sqrt()),
    }
}

/// Spec: WebAssembly 3.0 §4.3 (`fadd`, `fsub`, `fmul`, `fdiv`, `fmin`, `fmax`,
/// `fcopysign`). Division by zero is an IEEE infinity, not a trap. Add, sub,
/// mul, and div propagate an input NaN payload and use the canonical NaN for
/// invalid operations. `min` and `max` propagate NaNs as well; otherwise
/// `min` returns `-0` when the values compare equal and either is `-0`, and
/// `max` returns `+0` when either is `+0`. `copysign` keeps the magnitude
/// bits, including a NaN payload, and copies only the sign bit.
pub(super) fn float_binary(
    width: FloatWidth,
    op: FloatBin,
    left: Value,
    right: Value,
) -> Result<Value, Error> {
    match (width, left, right) {
        (FloatWidth::F32, Value::F32(lhs), Value::F32(rhs)) => {
            Ok(Value::F32(bin_f32(op, lhs, rhs)))
        }
        (FloatWidth::F64, Value::F64(lhs), Value::F64(rhs)) => {
            Ok(Value::F64(bin_f64(op, lhs, rhs)))
        }
        _ => Err(Error::broken("float binary")),
    }
}

fn unary_float_result32(input_bits: u32, result: f32) -> u32 {
    let input = f32::from_bits(input_bits);
    if input.is_nan() {
        return quiet_nan32(input_bits);
    }
    if result.is_nan() {
        return 0x7fc0_0000;
    }
    result.to_bits()
}

fn unary_float_result64(input_bits: u64, result: f64) -> u64 {
    let input = f64::from_bits(input_bits);
    if input.is_nan() {
        return quiet_nan64(input_bits);
    }
    if result.is_nan() {
        return 0x7ff8_0000_0000_0000;
    }
    result.to_bits()
}

fn quiet_nan32(bits: u32) -> u32 {
    bits | 0x0040_0000
}

fn quiet_nan64(bits: u64) -> u64 {
    bits | 0x0008_0000_0000_0000
}

fn propagated_nan32(left: u32, right: u32) -> u32 {
    let left_nan = f32::from_bits(left).is_nan();
    let right_nan = f32::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return 0x7fc0_0000;
    }
    // Prefer an arithmetic payload when either input carries one. Both signs are permitted by
    // the spec's NaN nondeterminism; retaining the input sign preserves payload information.
    if left_nan && (left & 0x003f_ffff) != 0 {
        return quiet_nan32(left);
    }
    if right_nan && (right & 0x003f_ffff) != 0 {
        return quiet_nan32(right);
    }
    if left_nan {
        quiet_nan32(left)
    } else {
        quiet_nan32(right)
    }
}

fn propagated_nan64(left: u64, right: u64) -> u64 {
    let left_nan = f64::from_bits(left).is_nan();
    let right_nan = f64::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return 0x7ff8_0000_0000_0000;
    }
    if left_nan && (left & 0x0007_ffff_ffff_ffff) != 0 {
        return quiet_nan64(left);
    }
    if right_nan && (right & 0x0007_ffff_ffff_ffff) != 0 {
        return quiet_nan64(right);
    }
    if left_nan {
        quiet_nan64(left)
    } else {
        quiet_nan64(right)
    }
}

fn bin_f32(op: FloatBin, left: u32, right: u32) -> u32 {
    let lhs = f32::from_bits(left);
    let rhs = f32::from_bits(right);
    if lhs.is_nan() || rhs.is_nan() {
        return match op {
            FloatBin::CopySign => (left & !F32_SIGN) | (right & F32_SIGN),
            _ => propagated_nan32(left, right),
        };
    }
    match op {
        FloatBin::Add => canonicalize_arithmetic32(lhs + rhs),
        FloatBin::Sub => canonicalize_arithmetic32(lhs - rhs),
        FloatBin::Mul => canonicalize_arithmetic32(lhs * rhs),
        FloatBin::Div => canonicalize_arithmetic32(lhs / rhs),
        FloatBin::Min => pick_min(lhs.total_cmp(&rhs), left, right),
        FloatBin::Max => pick_max(lhs.total_cmp(&rhs), left, right),
        FloatBin::CopySign => (left & !F32_SIGN) | (right & F32_SIGN),
    }
}

fn bin_f64(op: FloatBin, left: u64, right: u64) -> u64 {
    let lhs = f64::from_bits(left);
    let rhs = f64::from_bits(right);
    if lhs.is_nan() || rhs.is_nan() {
        return match op {
            FloatBin::CopySign => (left & !F64_SIGN) | (right & F64_SIGN),
            _ => propagated_nan64(left, right),
        };
    }
    match op {
        FloatBin::Add => canonicalize_arithmetic64(lhs + rhs),
        FloatBin::Sub => canonicalize_arithmetic64(lhs - rhs),
        FloatBin::Mul => canonicalize_arithmetic64(lhs * rhs),
        FloatBin::Div => canonicalize_arithmetic64(lhs / rhs),
        FloatBin::Min => pick_min(lhs.total_cmp(&rhs), left, right),
        FloatBin::Max => pick_max(lhs.total_cmp(&rhs), left, right),
        FloatBin::CopySign => (left & !F64_SIGN) | (right & F64_SIGN),
    }
}

fn canonicalize_arithmetic32(value: f32) -> u32 {
    if value.is_nan() {
        0x7fc0_0000
    } else {
        value.to_bits()
    }
}

fn canonicalize_arithmetic64(value: f64) -> u64 {
    if value.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        value.to_bits()
    }
}

/// `-0` sorts before `+0`, so min of those zeros is `-0`.
fn pick_min<T>(order: Ordering, left: T, right: T) -> T {
    if matches!(order, Ordering::Less | Ordering::Equal) {
        return left;
    }
    right
}

/// `+0` sorts after `-0`, so max of those zeros is `+0`.
fn pick_max<T>(order: Ordering, left: T, right: T) -> T {
    if matches!(order, Ordering::Greater | Ordering::Equal) {
        return left;
    }
    right
}

/// Spec: WebAssembly 3.0 §4.3 (`feq`, `fne`, `flt`, `fgt`, `fle`, `fge`).
/// Equality is false when either operand is NaN; inequality is true.
/// `-0` compares equal to `+0`.
pub(super) fn float_compare(
    width: FloatWidth,
    op: FloatCmp,
    left: Value,
    right: Value,
) -> Result<u32, Error> {
    let cond = match (width, left, right) {
        (FloatWidth::F32, Value::F32(lhs), Value::F32(rhs)) => {
            cmp_f32(op, f32::from_bits(lhs), f32::from_bits(rhs))
        }
        (FloatWidth::F64, Value::F64(lhs), Value::F64(rhs)) => {
            cmp_f64(op, f64::from_bits(lhs), f64::from_bits(rhs))
        }
        _ => return Err(Error::broken("float compare")),
    };
    Ok(u32::from(cond))
}

#[allow(clippy::float_cmp)]
fn cmp_f32(op: FloatCmp, left: f32, right: f32) -> bool {
    match op {
        FloatCmp::Eq => left == right,
        FloatCmp::Ne => left != right,
        FloatCmp::Lt => left < right,
        FloatCmp::Gt => left > right,
        FloatCmp::Le => left <= right,
        FloatCmp::Ge => left >= right,
    }
}

#[allow(clippy::float_cmp)]
fn cmp_f64(op: FloatCmp, left: f64, right: f64) -> bool {
    match op {
        FloatCmp::Eq => left == right,
        FloatCmp::Ne => left != right,
        FloatCmp::Lt => left < right,
        FloatCmp::Gt => left > right,
        FloatCmp::Le => left <= right,
        FloatCmp::Ge => left >= right,
    }
}

pub(super) fn compare(width: Width, op: Cmp, left: Value, right: Value) -> Result<u32, Error> {
    let cond = match (width, left, right) {
        (Width::I32, Value::I32(lhs), Value::I32(rhs)) => cmp_u32(op, lhs, rhs),
        (Width::I64, Value::I64(lhs), Value::I64(rhs)) => cmp_u64(op, lhs, rhs),
        _ => return Err(Error::broken("compare")),
    };
    Ok(u32::from(cond))
}

fn cmp_u32(op: Cmp, left: u32, right: u32) -> bool {
    let signed_l = i32::from_ne_bytes(left.to_ne_bytes());
    let signed_r = i32::from_ne_bytes(right.to_ne_bytes());
    match op {
        Cmp::Eq => left == right,
        Cmp::Ne => left != right,
        Cmp::LtS => signed_l < signed_r,
        Cmp::LtU => left < right,
        Cmp::GtS => signed_l > signed_r,
        Cmp::GtU => left > right,
        Cmp::LeS => signed_l <= signed_r,
        Cmp::LeU => left <= right,
        Cmp::GeS => signed_l >= signed_r,
        Cmp::GeU => left >= right,
    }
}

fn cmp_u64(op: Cmp, left: u64, right: u64) -> bool {
    let signed_l = i64::from_ne_bytes(left.to_ne_bytes());
    let signed_r = i64::from_ne_bytes(right.to_ne_bytes());
    match op {
        Cmp::Eq => left == right,
        Cmp::Ne => left != right,
        Cmp::LtS => signed_l < signed_r,
        Cmp::LtU => left < right,
        Cmp::GtS => signed_l > signed_r,
        Cmp::GtU => left > right,
        Cmp::LeS => signed_l <= signed_r,
        Cmp::LeU => left <= right,
        Cmp::GeS => signed_l >= signed_r,
        Cmp::GeU => left >= right,
    }
}

/// Spec: WebAssembly 3.0 §4.3 (`convert`, `demote`, `promote`, `reinterpret`),
/// numeric `trunc_s` / `trunc_u`, and `trunc_sat_s` / `trunc_sat_u`.
/// Integer-to-float conversion is a Rust `as` cast (IEEE roundTiesToEven) and
/// does not trap. Unsigned conversions read the bits as `u32` or `u64`.
/// Reinterpret copies IEEE-754 bits with `from_bits` and `to_bits` and does
/// not canonicalize a NaN. `trunc_s` and `trunc_u` are partial. `trunc_sat_s`
/// and `trunc_sat_u` use a saturating `as` cast and do not trap.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_lossless,
    clippy::cast_possible_truncation
)]
pub(super) fn convert(op: Cvt, value: Value) -> Result<Value, Error> {
    match op {
        Cvt::WrapI64 => {
            let Value::I64(bits) = value else {
                return Err(Error::broken("convert"));
            };
            let low = u32::try_from(bits & 0xFFFF_FFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I32(low))
        }
        Cvt::ExtendI32U => {
            let Value::I32(bits) = value else {
                return Err(Error::broken("convert"));
            };
            Ok(Value::I64(u64::from(bits)))
        }
        Cvt::ExtendI32S => Ok(Value::I64(sign_i32_i64(i32_bits(value)?))),
        Cvt::I32Extend8S => {
            let bits = i32_bits(value)?;
            Ok(Value::I32(sign_i8(bits.to_le_bytes()[0])))
        }
        Cvt::I32Extend16S => {
            let bits = i32_bits(value)?;
            let low = u16::try_from(bits & 0xFFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I32(sign_i16(low)))
        }
        Cvt::I64Extend8S => {
            let bits = i64_bits(value)?;
            Ok(Value::I64(sign_i8_i64(bits.to_le_bytes()[0])))
        }
        Cvt::I64Extend16S => {
            let bits = i64_bits(value)?;
            let low = u16::try_from(bits & 0xFFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I64(sign_i16_i64(low)))
        }
        Cvt::I64Extend32S => {
            let bits = i64_bits(value)?;
            let low = u32::try_from(bits & 0xFFFF_FFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I64(sign_i32_i64(low)))
        }
        Cvt::F32ConvertI32S => {
            let signed = i32::from_ne_bytes(i32_bits(value)?.to_ne_bytes());
            Ok(Value::F32((signed as f32).to_bits()))
        }
        Cvt::F32ConvertI32U => Ok(Value::F32((i32_bits(value)? as f32).to_bits())),
        Cvt::F32ConvertI64S => {
            let signed = i64::from_ne_bytes(i64_bits(value)?.to_ne_bytes());
            Ok(Value::F32((signed as f32).to_bits()))
        }
        Cvt::F32ConvertI64U => Ok(Value::F32((i64_bits(value)? as f32).to_bits())),
        Cvt::F32DemoteF64 => Ok(Value::F32(
            (f64::from_bits(f64_bits(value)?) as f32).to_bits(),
        )),
        Cvt::F64ConvertI32S => {
            let signed = i32::from_ne_bytes(i32_bits(value)?.to_ne_bytes());
            Ok(Value::F64((signed as f64).to_bits()))
        }
        Cvt::F64ConvertI32U => Ok(Value::F64((i32_bits(value)? as f64).to_bits())),
        Cvt::F64ConvertI64S => {
            let signed = i64::from_ne_bytes(i64_bits(value)?.to_ne_bytes());
            Ok(Value::F64((signed as f64).to_bits()))
        }
        Cvt::F64ConvertI64U => Ok(Value::F64((i64_bits(value)? as f64).to_bits())),
        Cvt::F64PromoteF32 => Ok(Value::F64(
            (f32::from_bits(f32_bits(value)?) as f64).to_bits(),
        )),
        Cvt::I32TruncF32S => Ok(Value::I32(trunc_i32_s(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF32U => Ok(Value::I32(trunc_i32_u(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF64S => Ok(Value::I32(trunc_i32_s(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF64U => Ok(Value::I32(trunc_i32_u(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF32S => Ok(Value::I64(trunc_i64_s(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF32U => Ok(Value::I64(trunc_i64_u(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF64S => Ok(Value::I64(trunc_i64_s(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF64U => Ok(Value::I64(trunc_i64_u(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncSatF32S => Ok(Value::I32(sat_f32_i32_s(f32_bits(value)?))),
        Cvt::I32TruncSatF32U => Ok(Value::I32(sat_f32_i32_u(f32_bits(value)?))),
        Cvt::I32TruncSatF64S => Ok(Value::I32(sat_f64_i32_s(f64_bits(value)?))),
        Cvt::I32TruncSatF64U => Ok(Value::I32(sat_f64_i32_u(f64_bits(value)?))),
        Cvt::I64TruncSatF32S => Ok(Value::I64(sat_f32_i64_s(f32_bits(value)?))),
        Cvt::I64TruncSatF32U => Ok(Value::I64(sat_f32_i64_u(f32_bits(value)?))),
        Cvt::I64TruncSatF64S => Ok(Value::I64(sat_f64_i64_s(f64_bits(value)?))),
        Cvt::I64TruncSatF64U => Ok(Value::I64(sat_f64_i64_u(f64_bits(value)?))),
        Cvt::I32ReinterpretF32 => Ok(Value::I32(f32::from_bits(f32_bits(value)?).to_bits())),
        Cvt::I64ReinterpretF64 => Ok(Value::I64(f64::from_bits(f64_bits(value)?).to_bits())),
        Cvt::F32ReinterpretI32 => Ok(Value::F32(f32::from_bits(i32_bits(value)?).to_bits())),
        Cvt::F64ReinterpretI64 => Ok(Value::F64(f64::from_bits(i64_bits(value)?).to_bits())),
    }
}

fn i32_bits(value: Value) -> Result<u32, Error> {
    match value {
        Value::I32(bits) => Ok(bits),
        Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn i64_bits(value: Value) -> Result<u64, Error> {
    match value {
        Value::I64(bits) => Ok(bits),
        Value::I32(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn f32_bits(value: Value) -> Result<u32, Error> {
    match value {
        Value::F32(bits) => Ok(bits),
        Value::I32(_)
        | Value::I64(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn f64_bits(value: Value) -> Result<u64, Error> {
    match value {
        Value::F64(bits) => Ok(bits),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

// Signed bounds are `-2^(N-1)` inclusive and `2^(N-1)` exclusive.
// Unsigned bounds are `0` inclusive and `2^N` exclusive. `-0` compares equal
// to `+0`, so it stays in range and becomes 0. `trunc(z)` is integral, so
// this matches `-2^(N-1) - 1 < trunc(z) < 2^(N-1)` and `-1 < trunc(z) < 2^N`.
// `-2^63 - 1` is not an f32 or f64 value; exactly `-2^63` is in range.
const I32_S_MIN: f64 = -2_147_483_648.0;

const I32_S_MAX: f64 = 2_147_483_648.0;

const I32_U_MAX: f64 = 4_294_967_296.0;

const I64_S_MIN: f64 = -9_223_372_036_854_775_808.0;

const I64_S_MAX: f64 = 9_223_372_036_854_775_808.0;

const I64_U_MAX: f64 = 18_446_744_073_709_551_616.0;

/// Spec: WebAssembly 3.0 numeric `trunc_s` and `trunc_u`. Toward zero.
/// NaN and infinity trap here. The integer conversion traps out of range
/// before `as`, which would otherwise saturate and turn NaN into 0.
/// Saturating trunc must not call this.
fn finite_trunc_f32(bits: u32) -> Result<f64, Trap> {
    let value = f32::from_bits(bits);
    if value.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    Ok(f64::from(value.trunc()))
}

fn finite_trunc_f64(bits: u64) -> Result<f64, Trap> {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    Ok(value.trunc())
}

#[allow(clippy::cast_possible_truncation)]
fn trunc_i32_s(truncated: f64) -> Result<u32, Trap> {
    if !(I32_S_MIN..I32_S_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    let signed = truncated as i32;
    Ok(u32::from_ne_bytes(signed.to_ne_bytes()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_i32_u(truncated: f64) -> Result<u32, Trap> {
    if !(0.0..I32_U_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(truncated as u32)
}

#[allow(clippy::cast_possible_truncation)]
fn trunc_i64_s(truncated: f64) -> Result<u64, Trap> {
    if !(I64_S_MIN..I64_S_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    let signed = truncated as i64;
    Ok(u64::from_ne_bytes(signed.to_ne_bytes()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_i64_u(truncated: f64) -> Result<u64, Trap> {
    if !(0.0..I64_U_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(truncated as u64)
}

/// Spec: WebAssembly 3.0 `trunc_sat_s` and `trunc_sat_u`. Toward zero.
/// NaN is 0. Out-of-range values, including infinities, saturate. These do
/// not trap. A Rust float-to-int `as` matches this operator and must not be
/// used for non-saturating trunc.
#[allow(clippy::cast_possible_truncation)]
fn sat_f32_i32_s(bits: u32) -> u32 {
    let signed = f32::from_bits(bits) as i32;
    u32::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f32_i32_u(bits: u32) -> u32 {
    f32::from_bits(bits) as u32
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f64_i32_s(bits: u64) -> u32 {
    let signed = f64::from_bits(bits) as i32;
    u32::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f64_i32_u(bits: u64) -> u32 {
    f64::from_bits(bits) as u32
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f32_i64_s(bits: u32) -> u64 {
    let signed = f32::from_bits(bits) as i64;
    u64::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f32_i64_u(bits: u32) -> u64 {
    f32::from_bits(bits) as u64
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f64_i64_s(bits: u64) -> u64 {
    let signed = f64::from_bits(bits) as i64;
    u64::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f64_i64_u(bits: u64) -> u64 {
    f64::from_bits(bits) as u64
}
