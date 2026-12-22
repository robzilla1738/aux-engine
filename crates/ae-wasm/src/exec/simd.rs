use super::*;

impl StoreInner {
    /// Execute one validated fixed-width SIMD instruction.
    ///
    /// Spec: WebAssembly 3.0 §4.6.6 (Vector Instructions) and §4.3.4 (Vector
    /// Numeric Operations). Integer lanes use little-endian byte order and
    /// wrap unless the operation is explicitly saturating. No SIMD arithmetic
    /// instruction traps. Shift counts are reduced modulo the lane width.
    pub(super) fn simd_op(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        op: SimdOp,
    ) -> Result<(), Error> {
        match op {
            SimdOp::Mem { op, mem, offset } => self.simd_memory_op(env, stack, op, mem, offset),
            SimdOp::Const(bytes) => {
                stack.push(Value::V128(bytes));
                Ok(())
            }
            SimdOp::Shuffle(lanes) => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                let mut out = [0; 16];
                for (at, lane) in lanes.iter().copied().enumerate() {
                    let source = if lane < 16 { left } else { right };
                    let index = usize::from(lane & 15);
                    out[at] = source.get(index).copied().ok_or(Error::broken("shuffle"))?;
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Swizzle => {
                let indices = pop_v128(stack)?;
                let source = pop_v128(stack)?;
                let mut out = [0; 16];
                for (at, index) in indices.iter().copied().enumerate() {
                    if index < 16 {
                        out[at] = source
                            .get(usize::from(index))
                            .copied()
                            .ok_or(Error::broken("swizzle"))?;
                    }
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Splat(shape) => {
                let out = simd_splat(shape, pop(stack)?)?;
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::ExtractLane {
                shape,
                lane,
                signed,
            } => {
                let vector = pop_v128(stack)?;
                stack.push(simd_extract(shape, lane, signed, &vector)?);
                Ok(())
            }
            SimdOp::ReplaceLane { shape, lane } => {
                let scalar = pop(stack)?;
                let mut vector = pop_v128(stack)?;
                simd_replace(shape, lane, scalar, &mut vector)?;
                stack.push(Value::V128(vector));
                Ok(())
            }
            SimdOp::Compare { shape, op } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_compare(shape, op, &left, &right)?));
                Ok(())
            }
            SimdOp::Not => {
                let mut vector = pop_v128(stack)?;
                for byte in &mut vector {
                    *byte = !*byte;
                }
                stack.push(Value::V128(vector));
                Ok(())
            }
            SimdOp::And | SimdOp::AndNot | SimdOp::Or | SimdOp::Xor => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                let mut out = [0; 16];
                for at in 0..16 {
                    let a = *left.get(at).ok_or(Error::broken("simd boolean"))?;
                    let b = *right.get(at).ok_or(Error::broken("simd boolean"))?;
                    out[at] = match op {
                        SimdOp::And => a & b,
                        SimdOp::AndNot => a & !b,
                        SimdOp::Or => a | b,
                        SimdOp::Xor => a ^ b,
                        _ => return Err(Error::broken("simd boolean")),
                    };
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Bitselect => {
                let control = pop_v128(stack)?;
                let second = pop_v128(stack)?;
                let first = pop_v128(stack)?;
                let mut out = [0; 16];
                for at in 0..16 {
                    let a = *first.get(at).ok_or(Error::broken("bitselect"))?;
                    let b = *second.get(at).ok_or(Error::broken("bitselect"))?;
                    let c = *control.get(at).ok_or(Error::broken("bitselect"))?;
                    out[at] = (a & c) | (b & !c);
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::AnyTrue => {
                let vector = pop_v128(stack)?;
                stack.push(Value::I32(u32::from(vector.iter().any(|byte| *byte != 0))));
                Ok(())
            }
            SimdOp::AllTrue(shape) => {
                let vector = pop_v128(stack)?;
                let lanes = lane_count(shape.lane_bits());
                let mut all = true;
                for lane in 0..lanes {
                    if get_lane(&vector, shape.lane_bits(), lane)? == 0 {
                        all = false;
                        break;
                    }
                }
                stack.push(Value::I32(u32::from(all)));
                Ok(())
            }
            SimdOp::Bitmask(shape) => {
                let vector = pop_v128(stack)?;
                let lanes = lane_count(shape.lane_bits());
                let mut mask = 0u32;
                for lane in 0..lanes {
                    let raw = get_lane(&vector, shape.lane_bits(), lane)?;
                    if raw & sign_bit(shape.lane_bits()) != 0 {
                        mask |= 1u32 << lane;
                    }
                }
                stack.push(Value::I32(mask));
                Ok(())
            }
            SimdOp::Unary { shape, op } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_unary(shape, op, &vector)?));
                Ok(())
            }
            SimdOp::Binary { shape, op } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_binary(shape, op, &left, &right)?));
                Ok(())
            }
            SimdOp::Shift { shape, op } => {
                let count = pop_i32(stack)?;
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_shift(shape, op, &vector, count)?));
                Ok(())
            }
            SimdOp::Narrow { from_bits, signed } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_narrow(from_bits, signed, &left, &right)?));
                Ok(())
            }
            SimdOp::Extend {
                from_bits,
                high,
                signed,
            } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_extend(from_bits, high, signed, &vector)?));
                Ok(())
            }
            SimdOp::ExtAddPairwise { from_bits, signed } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_extadd_pairwise(
                    from_bits, signed, &vector,
                )?));
                Ok(())
            }
            SimdOp::ExtMul {
                from_bits,
                high,
                signed,
            } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_extmul(
                    from_bits, high, signed, &left, &right,
                )?));
                Ok(())
            }
            SimdOp::DotI16x8S => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_dot_i16x8(&left, &right)?));
                Ok(())
            }
            SimdOp::Convert(op) => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_convert(op, &vector)?));
                Ok(())
            }
            SimdOp::RelaxedMadd { shape, negated } => {
                let addend = pop_v128(stack)?;
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_madd(
                    shape, negated, &left, &right, &addend,
                )?));
                Ok(())
            }
            SimdOp::RelaxedDotI8x16S => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_dot(&left, &right)?));
                Ok(())
            }
            SimdOp::RelaxedDotAddI8x16S => {
                let acc = pop_v128(stack)?;
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_dot_add(&left, &right, &acc)?));
                Ok(())
            }
        }
    }

    /// Execute a SIMD memory access. Range checking is identical to scalar
    /// memory instructions, and an out-of-range store writes nothing.
    fn simd_memory_op(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        op: SimdMemOp,
        mem: u32,
        offset: u64,
    ) -> Result<(), Error> {
        let size = usize::try_from(op.access_size()).map_err(|_| Error::broken("simd memory"))?;
        if op.is_store() {
            let vector = pop_v128(stack)?;
            let addr = pop_addr(stack)?;
            let memory = self
                .env(env)?
                .memories
                .get(to_index(mem)?)
                .ok_or(Error::broken("memory"))?;
            let memory = memory.borrow();
            let start = address(addr, offset, size, memory.byte_len())?;
            let stored = match op {
                SimdMemOp::Store => memory.store_bytes(start, &vector),
                SimdMemOp::StoreLane { width, lane } => {
                    let lane_at = usize::from(lane) * usize::from(width);
                    let width = usize::from(width);
                    let src = vector
                        .get(lane_at..lane_at + width)
                        .ok_or(Error::broken("simd lane store"))?;
                    memory.store_bytes(start, src)
                }
                _ => return Err(Error::broken("simd store")),
            };
            if !stored {
                return Err(Error::broken("simd store"));
            }
            return Ok(());
        }

        let input = if op.is_lane() {
            Some(pop_v128(stack)?)
        } else {
            None
        };
        let addr = pop_addr(stack)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        let memory = memory.borrow();
        let start = address(addr, offset, size, memory.byte_len())?;
        let loaded = memory
            .load_bytes(start, size)
            .ok_or(Error::broken("simd load"))?;
        let bytes = loaded.get(..size).ok_or(Error::broken("simd load"))?;
        let out = match op {
            SimdMemOp::Load => {
                <[u8; 16]>::try_from(bytes).map_err(|_| Error::broken("v128 load"))?
            }
            SimdMemOp::Load8x8S => simd_load_extend(bytes, 8, true)?,
            SimdMemOp::Load8x8U => simd_load_extend(bytes, 8, false)?,
            SimdMemOp::Load16x4S => simd_load_extend(bytes, 16, true)?,
            SimdMemOp::Load16x4U => simd_load_extend(bytes, 16, false)?,
            SimdMemOp::Load32x2S => simd_load_extend(bytes, 32, true)?,
            SimdMemOp::Load32x2U => simd_load_extend(bytes, 32, false)?,
            SimdMemOp::Load8Splat => simd_load_splat(bytes, 8)?,
            SimdMemOp::Load16Splat => simd_load_splat(bytes, 16)?,
            SimdMemOp::Load32Splat => simd_load_splat(bytes, 32)?,
            SimdMemOp::Load64Splat => simd_load_splat(bytes, 64)?,
            SimdMemOp::Load32Zero | SimdMemOp::Load64Zero => {
                let mut out = [0; 16];
                out.get_mut(..size)
                    .ok_or(Error::broken("simd zero load"))?
                    .copy_from_slice(bytes);
                out
            }
            SimdMemOp::LoadLane { width, lane } => {
                let mut out = input.ok_or(Error::broken("simd lane load"))?;
                let lane_at = usize::from(lane) * usize::from(width);
                out.get_mut(lane_at..lane_at + usize::from(width))
                    .ok_or(Error::broken("simd lane load"))?
                    .copy_from_slice(bytes);
                out
            }
            SimdMemOp::Store | SimdMemOp::StoreLane { .. } => {
                return Err(Error::broken("simd load"));
            }
        };
        stack.push(Value::V128(out));
        Ok(())
    }
}

fn lane_count(bits: u32) -> usize {
    usize::try_from(128 / bits).unwrap_or(0)
}

fn lane_bytes(bits: u32) -> usize {
    usize::try_from(bits / 8).unwrap_or(0)
}

fn lane_mask(bits: u32) -> u64 {
    if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

pub(super) fn sign_bit(bits: u32) -> u64 {
    1u64 << (bits - 1)
}

fn get_lane(bytes: &[u8; 16], bits: u32, lane: usize) -> Result<u64, Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let slice = bytes
        .get(start..start + width)
        .ok_or(Error::broken("simd lane"))?;
    let mut raw = [0; 8];
    raw.get_mut(..width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(slice);
    Ok(u64::from_le_bytes(raw))
}

fn set_lane(bytes: &mut [u8; 16], bits: u32, lane: usize, value: u64) -> Result<(), Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let raw = value.to_le_bytes();
    let src = raw.get(..width).ok_or(Error::broken("simd lane"))?;
    bytes
        .get_mut(start..start + width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(src);
    Ok(())
}

fn lane_from_slice(bytes: &[u8], bits: u32, lane: usize) -> Result<u64, Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let slice = bytes
        .get(start..start + width)
        .ok_or(Error::broken("simd lane"))?;
    let mut raw = [0; 8];
    raw.get_mut(..width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(slice);
    Ok(u64::from_le_bytes(raw))
}

/// Sign-extend the low `bits` of `raw` to an `i64` bit pattern value.
fn signed_lane(raw: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    let shifted = raw << shift;
    i64::from_ne_bytes(shifted.to_ne_bytes()) >> shift
}

fn signed_bounds(bits: u32) -> (i128, i128) {
    if bits == 64 {
        (i128::from(i64::MIN), i128::from(i64::MAX))
    } else {
        let magnitude = 1i128 << (bits - 1);
        (-magnitude, magnitude - 1)
    }
}

fn unsigned_max(bits: u32) -> u128 {
    if bits == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << bits) - 1
    }
}

#[allow(clippy::cast_possible_truncation)]
fn clamp_signed(value: i128, bits: u32) -> u64 {
    let (min, max) = signed_bounds(bits);
    let value = value.clamp(min, max);
    let narrow = value as i64;
    u64::from_ne_bytes(narrow.to_ne_bytes()) & lane_mask(bits)
}

fn clamp_unsigned(value: u128, bits: u32) -> u64 {
    let value = value.min(unsigned_max(bits));
    u64::try_from(value).unwrap_or(u64::MAX) & lane_mask(bits)
}

fn pop_v128(stack: &mut Vec<Value>) -> Result<[u8; 16], Error> {
    match pop(stack)? {
        Value::V128(bytes) => Ok(bytes),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("v128 operand")),
    }
}

fn simd_scalar_bits(shape: SimdShape, value: Value) -> Result<u64, Error> {
    match (shape, value) {
        (SimdShape::I8x16 | SimdShape::I16x8 | SimdShape::I32x4, Value::I32(bits)) => {
            Ok(u64::from(bits))
        }
        (SimdShape::I64x2, Value::I64(bits)) => Ok(bits),
        (SimdShape::F32x4, Value::F32(bits)) => Ok(u64::from(bits)),
        (SimdShape::F64x2, Value::F64(bits)) => Ok(bits),
        _ => Err(Error::broken("simd scalar")),
    }
}

fn simd_splat(shape: SimdShape, value: Value) -> Result<[u8; 16], Error> {
    let bits = simd_scalar_bits(shape, value)?;
    let mut out = [0; 16];
    for lane in 0..lane_count(shape.lane_bits()) {
        set_lane(&mut out, shape.lane_bits(), lane, bits)?;
    }
    Ok(out)
}

fn simd_extract(
    shape: SimdShape,
    lane: u8,
    signed: bool,
    vector: &[u8; 16],
) -> Result<Value, Error> {
    let raw = get_lane(vector, shape.lane_bits(), usize::from(lane))?;
    match shape {
        SimdShape::I8x16 | SimdShape::I16x8 => {
            let value = if signed {
                let wide = signed_lane(raw, shape.lane_bits());
                let narrow = i32::try_from(wide).map_err(|_| Error::broken("extract lane"))?;
                u32::from_ne_bytes(narrow.to_ne_bytes())
            } else {
                u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?
            };
            Ok(Value::I32(value))
        }
        SimdShape::I32x4 => Ok(Value::I32(
            u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?,
        )),
        SimdShape::I64x2 => Ok(Value::I64(raw)),
        SimdShape::F32x4 => Ok(Value::F32(
            u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?,
        )),
        SimdShape::F64x2 => Ok(Value::F64(raw)),
    }
}

fn simd_replace(
    shape: SimdShape,
    lane: u8,
    scalar: Value,
    vector: &mut [u8; 16],
) -> Result<(), Error> {
    let raw = simd_scalar_bits(shape, scalar)?;
    set_lane(vector, shape.lane_bits(), usize::from(lane), raw)
}

fn simd_compare(
    shape: SimdShape,
    op: SimdCmp,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let a = get_lane(left, bits, lane)?;
        let b = get_lane(right, bits, lane)?;
        let yes = if shape.is_float() {
            float_cmp_lane(shape, op, a, b)?
        } else {
            int_cmp_lane(bits, op, a, b)?
        };
        set_lane(&mut out, bits, lane, if yes { lane_mask(bits) } else { 0 })?;
    }
    Ok(out)
}

fn int_cmp_lane(bits: u32, op: SimdCmp, left: u64, right: u64) -> Result<bool, Error> {
    let signed_left = signed_lane(left, bits);
    let signed_right = signed_lane(right, bits);
    Ok(match op {
        SimdCmp::Eq => left == right,
        SimdCmp::Ne => left != right,
        SimdCmp::LtS => signed_left < signed_right,
        SimdCmp::LtU => left < right,
        SimdCmp::GtS => signed_left > signed_right,
        SimdCmp::GtU => left > right,
        SimdCmp::LeS => signed_left <= signed_right,
        SimdCmp::LeU => left <= right,
        SimdCmp::GeS => signed_left >= signed_right,
        SimdCmp::GeU => left >= right,
        SimdCmp::Lt | SimdCmp::Gt | SimdCmp::Le | SimdCmp::Ge => {
            return Err(Error::broken("integer compare"));
        }
    })
}

#[allow(clippy::float_cmp)]
fn float_cmp_lane(shape: SimdShape, op: SimdCmp, left: u64, right: u64) -> Result<bool, Error> {
    let yes = match shape {
        SimdShape::F32x4 => {
            let a = f32::from_bits(u32::try_from(left).map_err(|_| Error::broken("f32 lane"))?);
            let b = f32::from_bits(u32::try_from(right).map_err(|_| Error::broken("f32 lane"))?);
            match op {
                SimdCmp::Eq => a == b,
                SimdCmp::Ne => a != b,
                SimdCmp::Lt => a < b,
                SimdCmp::Gt => a > b,
                SimdCmp::Le => a <= b,
                SimdCmp::Ge => a >= b,
                _ => return Err(Error::broken("float compare")),
            }
        }
        SimdShape::F64x2 => {
            let a = f64::from_bits(left);
            let b = f64::from_bits(right);
            match op {
                SimdCmp::Eq => a == b,
                SimdCmp::Ne => a != b,
                SimdCmp::Lt => a < b,
                SimdCmp::Gt => a > b,
                SimdCmp::Le => a <= b,
                SimdCmp::Ge => a >= b,
                _ => return Err(Error::broken("float compare")),
            }
        }
        _ => return Err(Error::broken("float compare")),
    };
    Ok(yes)
}

fn simd_unary(shape: SimdShape, op: SimdUnary, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let raw = get_lane(vector, bits, lane)?;
        let value = if shape.is_float() {
            float_unary_lane(shape, op, raw)?
        } else {
            int_unary_lane(bits, op, raw)?
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn int_unary_lane(bits: u32, op: SimdUnary, raw: u64) -> Result<u64, Error> {
    let mask = lane_mask(bits);
    Ok(match op {
        SimdUnary::Abs => {
            let signed = signed_lane(raw, bits);
            let (min, _) = signed_bounds(bits);
            if i128::from(signed) == min {
                raw & mask
            } else {
                let magnitude = signed.checked_abs().ok_or(Error::broken("simd abs"))?;
                u64::from_ne_bytes(magnitude.to_ne_bytes()) & mask
            }
        }
        SimdUnary::Neg => 0u64.wrapping_sub(raw) & mask,
        SimdUnary::Popcnt => u64::from((raw & mask).count_ones()),
        SimdUnary::Ceil
        | SimdUnary::Floor
        | SimdUnary::Trunc
        | SimdUnary::Nearest
        | SimdUnary::Sqrt => return Err(Error::broken("integer unary")),
    })
}

fn float_unary_lane(shape: SimdShape, op: SimdUnary, raw: u64) -> Result<u64, Error> {
    let un = match op {
        SimdUnary::Abs => FloatUn::Abs,
        SimdUnary::Neg => FloatUn::Neg,
        SimdUnary::Ceil => FloatUn::Ceil,
        SimdUnary::Floor => FloatUn::Floor,
        SimdUnary::Trunc => FloatUn::Trunc,
        SimdUnary::Nearest => FloatUn::Nearest,
        SimdUnary::Sqrt => FloatUn::Sqrt,
        SimdUnary::Popcnt => return Err(Error::broken("float unary")),
    };
    match shape {
        SimdShape::F32x4 => Ok(u64::from(un_f32(
            un,
            u32::try_from(raw).map_err(|_| Error::broken("f32 lane"))?,
        ))),
        SimdShape::F64x2 => Ok(un_f64(un, raw)),
        _ => Err(Error::broken("float unary")),
    }
}

fn simd_binary(
    shape: SimdShape,
    op: SimdBinary,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let a = get_lane(left, bits, lane)?;
        let b = get_lane(right, bits, lane)?;
        let value = if shape.is_float() {
            float_binary_lane(shape, op, a, b)?
        } else {
            int_binary_lane(bits, op, a, b)?
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn int_binary_lane(bits: u32, op: SimdBinary, left: u64, right: u64) -> Result<u64, Error> {
    let mask = lane_mask(bits);
    let sl = i128::from(signed_lane(left, bits));
    let sr = i128::from(signed_lane(right, bits));
    let ul = u128::from(left & mask);
    let ur = u128::from(right & mask);
    Ok(match op {
        SimdBinary::Add => left.wrapping_add(right) & mask,
        SimdBinary::Sub => left.wrapping_sub(right) & mask,
        SimdBinary::Mul => left.wrapping_mul(right) & mask,
        SimdBinary::AddSatS => clamp_signed(sl + sr, bits),
        SimdBinary::AddSatU => clamp_unsigned(ul + ur, bits),
        SimdBinary::SubSatS => clamp_signed(sl - sr, bits),
        SimdBinary::SubSatU => clamp_unsigned(ul.saturating_sub(ur), bits),
        SimdBinary::MinS => {
            if sl <= sr {
                left
            } else {
                right
            }
        }
        SimdBinary::MinU => {
            if left <= right {
                left
            } else {
                right
            }
        }
        SimdBinary::MaxS => {
            if sl >= sr {
                left
            } else {
                right
            }
        }
        SimdBinary::MaxU => {
            if left >= right {
                left
            } else {
                right
            }
        }
        SimdBinary::AvgrU => {
            let avg = (ul + ur).div_ceil(2);
            u64::try_from(avg).map_err(|_| Error::broken("avgr"))? & mask
        }
        SimdBinary::Q15MulrSatS => {
            let product = sl * sr + 0x4000;
            clamp_signed(product >> 15, bits)
        }
        SimdBinary::Div
        | SimdBinary::Min
        | SimdBinary::Max
        | SimdBinary::PMin
        | SimdBinary::PMax => return Err(Error::broken("integer binary")),
    })
}

fn float_binary_lane(
    shape: SimdShape,
    op: SimdBinary,
    left: u64,
    right: u64,
) -> Result<u64, Error> {
    match shape {
        SimdShape::F32x4 => Ok(u64::from(float_binary32(
            op,
            u32::try_from(left).map_err(|_| Error::broken("f32 lane"))?,
            u32::try_from(right).map_err(|_| Error::broken("f32 lane"))?,
        )?)),
        SimdShape::F64x2 => Ok(float_binary64(op, left, right)?),
        _ => Err(Error::broken("float binary")),
    }
}

fn float_binary32(op: SimdBinary, left: u32, right: u32) -> Result<u32, Error> {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    Ok(match op {
        SimdBinary::Add => (a + b).to_bits(),
        SimdBinary::Sub => (a - b).to_bits(),
        SimdBinary::Mul => (a * b).to_bits(),
        SimdBinary::Div => (a / b).to_bits(),
        SimdBinary::Min => simd_fmin32(left, right),
        SimdBinary::Max => simd_fmax32(left, right),
        SimdBinary::PMin => {
            if b < a {
                right
            } else {
                left
            }
        }
        SimdBinary::PMax => {
            if a < b {
                right
            } else {
                left
            }
        }
        _ => return Err(Error::broken("f32x4 binary")),
    })
}

fn float_binary64(op: SimdBinary, left: u64, right: u64) -> Result<u64, Error> {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    Ok(match op {
        SimdBinary::Add => (a + b).to_bits(),
        SimdBinary::Sub => (a - b).to_bits(),
        SimdBinary::Mul => (a * b).to_bits(),
        SimdBinary::Div => (a / b).to_bits(),
        SimdBinary::Min => simd_fmin64(left, right),
        SimdBinary::Max => simd_fmax64(left, right),
        SimdBinary::PMin => {
            if b < a {
                right
            } else {
                left
            }
        }
        SimdBinary::PMax => {
            if a < b {
                right
            } else {
                left
            }
        }
        _ => return Err(Error::broken("f64x2 binary")),
    })
}

#[allow(clippy::float_cmp)]
fn simd_fmin32(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return left | 0x0040_0000;
    }
    if b.is_nan() {
        return right | 0x0040_0000;
    }
    if a == b && a == 0.0 {
        return (left | right) & F32_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmax32(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return left | 0x0040_0000;
    }
    if b.is_nan() {
        return right | 0x0040_0000;
    }
    if a == b && a == 0.0 {
        return (left & right) & F32_SIGN;
    }
    if a > b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmin64(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return left | 0x0008_0000_0000_0000;
    }
    if b.is_nan() {
        return right | 0x0008_0000_0000_0000;
    }
    if a == b && a == 0.0 {
        return (left | right) & F64_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmax64(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return left | 0x0008_0000_0000_0000;
    }
    if b.is_nan() {
        return right | 0x0008_0000_0000_0000;
    }
    if a == b && a == 0.0 {
        return (left & right) & F64_SIGN;
    }
    if a > b { left } else { right }
}

fn simd_shift(
    shape: SimdShape,
    op: SimdShift,
    vector: &[u8; 16],
    count: u32,
) -> Result<[u8; 16], Error> {
    let bits = shape.lane_bits();
    if shape.is_float() {
        return Err(Error::broken("simd shift"));
    }
    let amount = count % bits;
    let mask = lane_mask(bits);
    let mut out = [0; 16];
    for lane in 0..lane_count(bits) {
        let raw = get_lane(vector, bits, lane)?;
        let value = match op {
            SimdShift::Shl => raw.wrapping_shl(amount) & mask,
            SimdShift::ShrU => (raw & mask).wrapping_shr(amount),
            SimdShift::ShrS => {
                let shifted = signed_lane(raw, bits).wrapping_shr(amount);
                u64::from_ne_bytes(shifted.to_ne_bytes()) & mask
            }
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn simd_narrow(
    from_bits: u8,
    signed: bool,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits / 2;
    let source_lanes = lane_count(source_bits);
    let mut out = [0; 16];
    for half in 0..2 {
        let source = if half == 0 { left } else { right };
        for lane in 0..source_lanes {
            let raw = get_lane(source, source_bits, lane)?;
            let signed_value = i128::from(signed_lane(raw, source_bits));
            let narrowed = if signed {
                clamp_signed(signed_value, out_bits)
            } else if signed_value < 0 {
                0
            } else {
                clamp_unsigned(
                    u128::try_from(signed_value).map_err(|_| Error::broken("narrow"))?,
                    out_bits,
                )
            };
            set_lane(&mut out, out_bits, half * source_lanes + lane, narrowed)?;
        }
    }
    Ok(out)
}

fn simd_extend(
    from_bits: u8,
    high: bool,
    signed: bool,
    vector: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let out_lanes = lane_count(out_bits);
    let base = if high { out_lanes } else { 0 };
    let mut out = [0; 16];
    for lane in 0..out_lanes {
        let raw = get_lane(vector, source_bits, base + lane)?;
        let value = if signed {
            let wide = signed_lane(raw, source_bits);
            u64::from_ne_bytes(wide.to_ne_bytes())
        } else {
            raw
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_extadd_pairwise(from_bits: u8, signed: bool, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let mut out = [0; 16];
    for lane in 0..lane_count(out_bits) {
        let a = get_lane(vector, source_bits, lane * 2)?;
        let b = get_lane(vector, source_bits, lane * 2 + 1)?;
        let value = if signed {
            let sum =
                i128::from(signed_lane(a, source_bits)) + i128::from(signed_lane(b, source_bits));
            let narrow = i64::try_from(sum).map_err(|_| Error::broken("extadd pairwise"))?;
            u64::from_ne_bytes(narrow.to_ne_bytes())
        } else {
            a + b
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_extmul(
    from_bits: u8,
    high: bool,
    signed: bool,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let out_lanes = lane_count(out_bits);
    let base = if high { out_lanes } else { 0 };
    let mut out = [0; 16];
    for lane in 0..out_lanes {
        let a = get_lane(left, source_bits, base + lane)?;
        let b = get_lane(right, source_bits, base + lane)?;
        let value = if signed {
            let product =
                i128::from(signed_lane(a, source_bits)) * i128::from(signed_lane(b, source_bits));
            let narrow = i64::try_from(product).map_err(|_| Error::broken("extmul"))?;
            u64::from_ne_bytes(narrow.to_ne_bytes())
        } else {
            u64::try_from(u128::from(a) * u128::from(b)).map_err(|_| Error::broken("extmul"))?
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_dot_i16x8(left: &[u8; 16], right: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    for lane in 0..4 {
        let mut sum = 0i64;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            let a = i64::from(signed_lane(get_lane(left, 16, at)?, 16));
            let b = i64::from(signed_lane(get_lane(right, 16, at)?, 16));
            sum = sum.wrapping_add(a.wrapping_mul(b));
        }
        let wrapped = u64::from_ne_bytes(sum.to_ne_bytes()) & 0xffff_ffff;
        set_lane(&mut out, 32, lane, wrapped)?;
    }
    Ok(out)
}

/// Lane-wise relaxed fused multiply-add. The reference interpreter evaluates
/// this unfused - `add (mul x y) z` with intermediate rounding - which is one
/// of the behaviors the relaxed specification permits. NaN propagation then
/// matches the strict floating arithmetic exactly.
fn simd_relaxed_madd(
    shape: SimdShape,
    negated: bool,
    left: &[u8; 16],
    right: &[u8; 16],
    addend: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    match shape {
        SimdShape::F32x4 => {
            for lane in 0..4 {
                let mut a = f32::from_bits(
                    u32::try_from(get_lane(left, 32, lane)?).map_err(|_| Error::broken("lane"))?,
                );
                let b = f32::from_bits(
                    u32::try_from(get_lane(right, 32, lane)?).map_err(|_| Error::broken("lane"))?,
                );
                let c = f32::from_bits(
                    u32::try_from(get_lane(addend, 32, lane)?)
                        .map_err(|_| Error::broken("lane"))?,
                );
                if negated {
                    a = -a;
                }
                let product = a * b;
                set_lane(&mut out, 32, lane, u64::from((product + c).to_bits()))?;
            }
        }
        SimdShape::F64x2 => {
            for lane in 0..2 {
                let mut a = f64::from_bits(get_lane(left, 64, lane)?);
                let b = f64::from_bits(get_lane(right, 64, lane)?);
                let c = f64::from_bits(get_lane(addend, 64, lane)?);
                if negated {
                    a = -a;
                }
                let product = a * b;
                set_lane(&mut out, 64, lane, (product + c).to_bits())?;
            }
        }
        _ => return Err(Error::broken("relaxed madd shape")),
    }
    Ok(out)
}

/// `i16x8.relaxed_dot_i8x16_i7x16_s` per the reference interpreter: both
/// operands sign-extend from bytes, adjacent pairs multiply and add with
/// wrapping 16-bit arithmetic.
fn simd_relaxed_dot(left: &[u8; 16], right: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    for lane in 0..8 {
        let mut sum = 0i32;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            let a = i32::from(left[at].cast_signed());
            let b = i32::from(right[at].cast_signed());
            sum = sum.wrapping_add(a.wrapping_mul(b));
        }
        let wrapped = sum.cast_unsigned() & 0xffff;
        set_lane(&mut out, 16, lane, u64::from(wrapped))?;
    }
    Ok(out)
}

/// `i32x4.relaxed_dot_i8x16_i7x16_add_s` per the reference interpreter: the
/// wrapping `i16` dot lanes sign-extend and add pairwise into `i32`, then the
/// accumulator adds lane-wise.
fn simd_relaxed_dot_add(
    left: &[u8; 16],
    right: &[u8; 16],
    acc: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let dot = simd_relaxed_dot(left, right)?;
    let mut out = [0; 16];
    for lane in 0..4 {
        let mut sum = 0i64;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            sum = sum.wrapping_add(i64::from(signed_lane(get_lane(&dot, 16, at)?, 16)));
        }
        let narrow = u64::from_ne_bytes(sum.to_ne_bytes()) & 0xffff_ffff;
        let acc_lane = get_lane(acc, 32, lane)?;
        set_lane(
            &mut out,
            32,
            lane,
            narrow.wrapping_add(acc_lane) & 0xffff_ffff,
        )?;
    }
    Ok(out)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn simd_convert(op: SimdConvert, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    match op {
        SimdConvert::TruncSatF32x4S | SimdConvert::TruncSatF32x4U => {
            let signed = op == SimdConvert::TruncSatF32x4S;
            for lane in 0..4 {
                let raw = get_lane(vector, 32, lane)?;
                let value =
                    f32::from_bits(u32::try_from(raw).map_err(|_| Error::broken("f32 lane"))?);
                let bits = if signed {
                    let converted = value as i32;
                    u32::from_ne_bytes(converted.to_ne_bytes())
                } else {
                    value as u32
                };
                set_lane(&mut out, 32, lane, u64::from(bits))?;
            }
        }
        SimdConvert::ConvertI32x4S | SimdConvert::ConvertI32x4U => {
            let signed = op == SimdConvert::ConvertI32x4S;
            for lane in 0..4 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("i32 lane"))?;
                let value = if signed {
                    i32::from_ne_bytes(raw.to_ne_bytes()) as f32
                } else {
                    raw as f32
                };
                set_lane(&mut out, 32, lane, u64::from(value.to_bits()))?;
            }
        }
        SimdConvert::TruncSatF64x2SZero | SimdConvert::TruncSatF64x2UZero => {
            let signed = op == SimdConvert::TruncSatF64x2SZero;
            for lane in 0..2 {
                let value = f64::from_bits(get_lane(vector, 64, lane)?);
                let bits = if signed {
                    let converted = value as i32;
                    u32::from_ne_bytes(converted.to_ne_bytes())
                } else {
                    value as u32
                };
                set_lane(&mut out, 32, lane, u64::from(bits))?;
            }
        }
        SimdConvert::ConvertLowI32x4S | SimdConvert::ConvertLowI32x4U => {
            let signed = op == SimdConvert::ConvertLowI32x4S;
            for lane in 0..2 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("i32 lane"))?;
                let value = if signed {
                    f64::from(i32::from_ne_bytes(raw.to_ne_bytes()))
                } else {
                    f64::from(raw)
                };
                set_lane(&mut out, 64, lane, value.to_bits())?;
            }
        }
        SimdConvert::DemoteF64x2Zero => {
            for lane in 0..2 {
                let value = f64::from_bits(get_lane(vector, 64, lane)?) as f32;
                set_lane(&mut out, 32, lane, u64::from(value.to_bits()))?;
            }
        }
        SimdConvert::PromoteLowF32x4 => {
            for lane in 0..2 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("f32 lane"))?;
                let value = f64::from(f32::from_bits(raw));
                set_lane(&mut out, 64, lane, value.to_bits())?;
            }
        }
    }
    Ok(out)
}

fn simd_load_extend(bytes: &[u8], from_bits: u32, signed: bool) -> Result<[u8; 16], Error> {
    let out_bits = from_bits * 2;
    let mut out = [0; 16];
    for lane in 0..lane_count(out_bits) {
        let raw = lane_from_slice(bytes, from_bits, lane)?;
        let value = if signed {
            let wide = signed_lane(raw, from_bits);
            u64::from_ne_bytes(wide.to_ne_bytes())
        } else {
            raw
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_load_splat(bytes: &[u8], bits: u32) -> Result<[u8; 16], Error> {
    let raw = lane_from_slice(bytes, bits, 0)?;
    let mut out = [0; 16];
    for lane in 0..lane_count(bits) {
        set_lane(&mut out, bits, lane, raw)?;
    }
    Ok(out)
}
