//! Straight-line SSA that later tiers lower into `ae-codegen`.
//!
//! Integer opcodes are wrapping `u64` math. Float add, subtract, multiply,
//! division, and remainder carry IEEE-754 binary64 bit patterns in those same
//! integer registers. [`interpret`] is the reference semantics of this IR.
//! `compile` does not call it; it proves each `frem` against
//! [`remainder_sequence`] instead, and refuses a pair the expansion cannot
//! reproduce.

use crate::error::CodegenError;

const MAX_ARGS: u8 = 8;
const MAX_INSTS: usize = 1024;
const ARG_BIT: u32 = 0x8000_0000;

/// Operator supported by the codegen core.
///
/// Integer opcodes use wrapping `u64` math. [`Self::FAdd`], [`Self::FSub`],
/// [`Self::FMul`], [`Self::FDiv`], and [`Self::FRem`] read and write IEEE-754
/// binary64 bit patterns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Opcode {
    /// Wrapping `u64` add.
    Add,
    /// Wrapping `u64` subtract.
    Sub,
    /// Wrapping `u64` multiply.
    Mul,
    /// Bitwise and.
    And,
    /// Bitwise or.
    Or,
    /// Bitwise xor.
    Xor,
    /// Logical left shift. The shift count is masked to six bits, matching `LSLV`.
    Shl,
    /// Logical right shift. The shift count is masked to six bits, matching `LSRV`.
    Shr,
    /// IEEE-754 binary64 add. Operands and the result are `f64` bit patterns.
    FAdd,
    /// IEEE-754 binary64 subtract. Operands and the result are `f64` bit patterns.
    FSub,
    /// IEEE-754 binary64 multiply. Operands and the result are `f64` bit patterns.
    FMul,
    /// IEEE-754 binary64 division. Operands and the result are `f64` bit patterns.
    ///
    /// Division by zero is a result (`Infinity` or `NaN`), not a trap.
    FDiv,
    /// ECMAScript `Number::remainder`. Operands and the result are `f64` bit patterns.
    ///
    /// See [`number_remainder`] for the exact result. Arm64 has no `frem`, so
    /// [`crate::compile`] lowers the finite case through division, a toward-zero
    /// round, multiply, and subtract. That expansion reproduces the exact
    /// remainder for some operand pairs only; a pair it cannot reproduce is
    /// reported as [`crate::CodegenError::InexactRemainder`] and the caller
    /// deopts instead of publishing a wrong result. It does not trap.
    FRem,
}

impl Opcode {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::And => "and",
            Self::Or => "or",
            Self::Xor => "xor",
            Self::Shl => "shl",
            Self::Shr => "shr",
            Self::FAdd => "fadd",
            Self::FSub => "fsub",
            Self::FMul => "fmul",
            Self::FDiv => "fdiv",
            Self::FRem => "frem",
        }
    }

    pub(crate) const fn is_float(self) -> bool {
        matches!(
            self,
            Self::FAdd | Self::FSub | Self::FMul | Self::FDiv | Self::FRem
        )
    }

    pub(crate) fn apply(self, left: u64, right: u64) -> u64 {
        match self {
            Self::Add => left.wrapping_add(right),
            Self::Sub => left.wrapping_sub(right),
            Self::Mul => left.wrapping_mul(right),
            Self::And => left & right,
            Self::Or => left | right,
            Self::Xor => left ^ right,
            Self::Shl => left.wrapping_shl(shift_count(right)),
            Self::Shr => left.wrapping_shr(shift_count(right)),
            Self::FAdd => float_bits(f64::from_bits(left) + f64::from_bits(right)),
            Self::FSub => float_bits(f64::from_bits(left) - f64::from_bits(right)),
            Self::FMul => float_bits(f64::from_bits(left) * f64::from_bits(right)),
            Self::FDiv => float_bits(f64::from_bits(left) / f64::from_bits(right)),
            Self::FRem => number_remainder(left, right),
        }
    }
}

fn float_bits(value: f64) -> u64 {
    value.to_bits()
}

/// ECMAScript `Number::remainder` on IEEE-754 binary64 bit patterns.
///
/// Rust's `%` on `f64` is IEEE-754 `fmod`: it is exact, truncates toward zero,
/// and gives a zero result the dividend's sign. It already implements every
/// special case `Number::remainder` names: NaN for a NaN operand, an infinite
/// dividend, or a zero divisor, and the dividend for a zero dividend or an
/// infinite divisor. `1e308 % 3` is `2`, not the `0` a floating-point
/// `n - d * trunc(n / d)` would produce.
#[must_use]
pub fn number_remainder(dividend: u64, divisor: u64) -> u64 {
    let n = f64::from_bits(dividend);
    let d = f64::from_bits(divisor);
    (n % d).to_bits()
}

/// Bit pattern produced by the `frem` expansion in `regalloc`.
///
/// The expansion is `fdiv`, `frintz` (toward zero), `fmul`, `fsub`, then two
/// selects: an infinite divisor over a finite dividend returns the dividend,
/// and a zero result takes the dividend's sign. This function is the model the
/// compiler checks `frem` against in [`verify_remainders`]; it must stay in
/// lockstep with `regalloc::emit_remainder`.
#[must_use]
pub(crate) fn remainder_sequence(dividend: u64, divisor: u64) -> u64 {
    let n = f64::from_bits(dividend);
    let d = f64::from_bits(divisor);
    let quotient = (n / d).trunc();
    let product = d * quotient;
    let raw = (n - product).to_bits();
    let chosen = if d.is_infinite() && n.is_finite() {
        dividend
    } else {
        raw
    };
    // `±0` is the only pattern whose low 63 bits are clear.
    if chosen.trailing_zeros() >= 63 {
        dividend & 0x8000_0000_0000_0000
    } else {
        chosen
    }
}

/// `true` when [`remainder_sequence`] reproduces [`number_remainder`] exactly.
#[must_use]
pub(crate) fn remainder_sequence_is_exact(dividend: u64, divisor: u64) -> bool {
    remainder_sequence(dividend, divisor) == number_remainder(dividend, divisor)
}

/// Refuses an `frem` whose `fdiv`/`frintz`/`fmul`/`fsub` expansion is not exact.
///
/// The pass propagates every compile-time constant through the same IEEE-754
/// operations the emitted leaf runs, then compares [`remainder_sequence`] with
/// [`number_remainder`] for each `frem` operand pair. A pair that differs, or
/// that no constant reaches (a function argument, for example), is a typed
/// deopt: the caller must interpret the leaf instead of publishing it.
pub(crate) fn verify_remainders(func: &Function) -> Result<(), CodegenError> {
    let mut known: Vec<Option<u64>> = Vec::with_capacity(func.insts.len());
    for inst in &func.insts {
        let value = match inst.kind {
            InstKind::Const => Some(inst.immediate.cast_unsigned()),
            InstKind::Binary(op) => {
                let pair = known_operand(inst.left, &known).zip(known_operand(inst.right, &known));
                match pair {
                    Some((left, right)) => {
                        let result = if op == Opcode::FRem {
                            if !remainder_sequence_is_exact(left, right) {
                                return Err(CodegenError::InexactRemainder {
                                    dividend: Some(left),
                                    divisor: Some(right),
                                });
                            }
                            number_remainder(left, right)
                        } else {
                            op.apply(left, right)
                        };
                        Some(result)
                    }
                    None if op == Opcode::FRem => {
                        return Err(CodegenError::InexactRemainder {
                            dividend: known_operand(inst.left, &known),
                            divisor: known_operand(inst.right, &known),
                        });
                    }
                    None => None,
                }
            }
            InstKind::CheckedIndex => known_operand(inst.left, &known)
                .zip(known_operand(inst.right, &known))
                .map(|(index, length)| masked_index(index, length)),
            InstKind::FloatToInt => known_operand(inst.left, &known).map(fcvtzs),
        };
        known.push(value);
    }
    Ok(())
}

fn known_operand(value: Option<Value>, known: &[Option<u64>]) -> Option<u64> {
    let value = value?;
    if value.argument_index().is_some() {
        return None;
    }
    let index = usize::try_from(value.instruction_index()?).ok()?;
    known.get(index).copied().flatten()
}

/// `FCVTZS Xd, Dn`: round a binary64 value toward zero and saturate to `i64`.
///
/// `NaN` becomes `0`. Infinities and out-of-range values saturate.
#[must_use]
pub(crate) fn fcvtzs(bits: u64) -> u64 {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return 0;
    }
    // `2^63` is the first magnitude `FCVTZS` saturates for a signed 64-bit result.
    let limit = f64::from_bits(0x43E0_0000_0000_0000);
    if value >= limit {
        return i64::MAX.cast_unsigned();
    }
    if value < -limit {
        return i64::MIN.cast_unsigned();
    }
    trunc_toward_zero(value).cast_unsigned()
}

#[allow(clippy::cast_possible_truncation)]
fn trunc_toward_zero(value: f64) -> i64 {
    value as i64
}

fn shift_count(amount: u64) -> u32 {
    u32::try_from(amount & 63).unwrap_or(0)
}

/// SSA value: either a function argument or the result of an earlier instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Value(u32);

impl Value {
    fn argument(index: u8) -> Self {
        Self(ARG_BIT | u32::from(index))
    }

    fn instruction(index: usize) -> Result<Self, CodegenError> {
        let raw = u32::try_from(index).map_err(|_| CodegenError::TooManyValues)?;
        if raw & ARG_BIT != 0 {
            return Err(CodegenError::TooManyValues);
        }
        Ok(Self(raw))
    }

    pub(crate) const fn raw(self) -> u32 {
        self.0
    }

    pub(crate) fn argument_index(self) -> Option<u8> {
        if self.0 & ARG_BIT == 0 {
            None
        } else {
            u8::try_from(self.0 & !ARG_BIT).ok()
        }
    }

    pub(crate) const fn instruction_index(self) -> Option<u32> {
        if self.0 & ARG_BIT == 0 {
            Some(self.0)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inst {
    pub(crate) kind: InstKind,
    pub(crate) left: Option<Value>,
    pub(crate) right: Option<Value>,
    pub(crate) immediate: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstKind {
    Const,
    Binary(Opcode),
    CheckedIndex,
    /// `FCVTZS` of the `f64` bit pattern in [`Inst::left`].
    FloatToInt,
}

/// Single-block integer function.
///
/// Multi-block control flow, phis, calls, and GC safepoints are intentionally absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    arg_count: u8,
    insts: Vec<Inst>,
    ret: Option<Value>,
}

impl Function {
    /// Creates a function with `arg_count` integer arguments in `x0` upward.
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyArguments`] when `arg_count` exceeds 8.
    pub fn new(arg_count: u8) -> Result<Self, CodegenError> {
        if arg_count > MAX_ARGS {
            return Err(CodegenError::TooManyArguments {
                count: arg_count,
                max: MAX_ARGS,
            });
        }
        Ok(Self {
            arg_count,
            insts: Vec::new(),
            ret: None,
        })
    }

    /// Declared argument count.
    #[must_use]
    pub const fn arg_count(&self) -> u8 {
        self.arg_count
    }

    /// Returns the SSA value of argument `index`.
    ///
    /// # Errors
    /// Returns [`CodegenError::UnknownArgument`] when `index` is out of range.
    pub fn arg(&self, index: u8) -> Result<Value, CodegenError> {
        if index >= self.arg_count {
            return Err(CodegenError::UnknownArgument {
                index,
                count: self.arg_count,
            });
        }
        Ok(Value::argument(index))
    }

    /// Appends a 64-bit immediate.
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyValues`] when the function is full.
    pub fn iconst(&mut self, immediate: i64) -> Result<Value, CodegenError> {
        self.push(Inst {
            kind: InstKind::Const,
            left: None,
            right: None,
            immediate,
        })
    }

    /// Appends a binary integer operation.
    ///
    /// # Errors
    /// Returns [`CodegenError::BadValue`] when an operand is not in this function,
    /// or [`CodegenError::TooManyValues`] when the function is full.
    pub fn binary(&mut self, op: Opcode, left: Value, right: Value) -> Result<Value, CodegenError> {
        self.ensure_value(left)?;
        self.ensure_value(right)?;
        self.push(Inst {
            kind: InstKind::Binary(op),
            left: Some(left),
            right: Some(right),
            immediate: 0,
        })
    }

    /// Appends a bounds-checked index.
    ///
    /// The Spectre pass rewrites every checked index to a branchless mask plus `csdb`.
    /// The result is `index` when `index < length` (unsigned) and `0` otherwise.
    ///
    /// # Errors
    /// Returns [`CodegenError::BadValue`] when an operand is not in this function,
    /// or [`CodegenError::TooManyValues`] when the function is full.
    pub fn checked_index(&mut self, index: Value, length: Value) -> Result<Value, CodegenError> {
        self.ensure_value(index)?;
        self.ensure_value(length)?;
        self.push(Inst {
            kind: InstKind::CheckedIndex,
            left: Some(index),
            right: Some(length),
            immediate: 0,
        })
    }

    /// Appends `FCVTZS` of an `f64` bit pattern, returned as a signed integer in `x0`.
    ///
    /// # Errors
    /// Returns [`CodegenError::BadValue`] when `value` is not in this function,
    /// or [`CodegenError::TooManyValues`] when the function is full.
    pub fn float_to_int(&mut self, value: Value) -> Result<Value, CodegenError> {
        self.ensure_value(value)?;
        self.push(Inst {
            kind: InstKind::FloatToInt,
            left: Some(value),
            right: None,
            immediate: 0,
        })
    }

    /// Sets the value returned in `x0`.
    ///
    /// # Errors
    /// Returns [`CodegenError::BadValue`] when `value` is not in this function.
    pub fn set_return(&mut self, value: Value) -> Result<(), CodegenError> {
        self.ensure_value(value)?;
        self.ret = Some(value);
        Ok(())
    }

    pub(crate) const fn return_value(&self) -> Option<Value> {
        self.ret
    }

    pub(crate) fn insts(&self) -> &[Inst] {
        &self.insts
    }

    fn push(&mut self, inst: Inst) -> Result<Value, CodegenError> {
        if self.insts.len() >= MAX_INSTS {
            return Err(CodegenError::TooManyValues);
        }
        let value = Value::instruction(self.insts.len())?;
        self.insts.push(inst);
        Ok(value)
    }

    fn ensure_value(&self, value: Value) -> Result<(), CodegenError> {
        if let Some(index) = value.argument_index() {
            if index >= self.arg_count {
                return Err(CodegenError::BadValue { raw: value.0 });
            }
            return Ok(());
        }
        let Some(index) = value.instruction_index() else {
            return Err(CodegenError::BadValue { raw: value.0 });
        };
        let index = usize::try_from(index).map_err(|_| CodegenError::BadValue { raw: value.0 })?;
        if index >= self.insts.len() {
            return Err(CodegenError::BadValue { raw: value.0 });
        }
        Ok(())
    }
}

/// Evaluates `func` on `args` using IR semantics, not emitted machine code.
///
/// # Errors
/// Returns [`CodegenError`] when the argument count is wrong, the function has no
/// return value, or an operand is out of range.
pub fn interpret(func: &Function, args: &[u64]) -> Result<u64, CodegenError> {
    if args.len() != usize::from(func.arg_count) {
        return Err(CodegenError::ArgumentCount {
            expected: func.arg_count,
            actual: args.len(),
        });
    }
    let ret = func.ret.ok_or(CodegenError::MissingReturn)?;
    let mut defined = Vec::with_capacity(func.insts.len());
    for (index, inst) in func.insts.iter().enumerate() {
        defined.push(eval_inst(func, inst, args, &defined, index)?);
    }
    eval_value(func, ret, args, &defined)
}

fn eval_inst(
    func: &Function,
    inst: &Inst,
    args: &[u64],
    defined: &[u64],
    index: usize,
) -> Result<u64, CodegenError> {
    match inst.kind {
        InstKind::Const => Ok(inst.immediate.cast_unsigned()),
        InstKind::Binary(op) => {
            let left = operand(func, inst.left, args, defined, index)?;
            let right = operand(func, inst.right, args, defined, index)?;
            Ok(op.apply(left, right))
        }
        InstKind::CheckedIndex => {
            let index_value = operand(func, inst.left, args, defined, index)?;
            let length = operand(func, inst.right, args, defined, index)?;
            Ok(masked_index(index_value, length))
        }
        InstKind::FloatToInt => {
            let bits = operand(func, inst.left, args, defined, index)?;
            Ok(fcvtzs(bits))
        }
    }
}

pub(crate) fn masked_index(index: u64, length: u64) -> u64 {
    if index < length { index } else { 0 }
}

fn operand(
    func: &Function,
    value: Option<Value>,
    args: &[u64],
    defined: &[u64],
    user: usize,
) -> Result<u64, CodegenError> {
    let Some(value) = value else {
        return Err(CodegenError::BadArity { op: "operand" });
    };
    eval_defined(func, value, args, defined, user)
}

fn eval_value(
    func: &Function,
    value: Value,
    args: &[u64],
    defined: &[u64],
) -> Result<u64, CodegenError> {
    eval_defined(func, value, args, defined, defined.len())
}

fn eval_defined(
    func: &Function,
    value: Value,
    args: &[u64],
    defined: &[u64],
    user: usize,
) -> Result<u64, CodegenError> {
    if let Some(index) = value.argument_index() {
        return args
            .get(usize::from(index))
            .copied()
            .ok_or(CodegenError::UnknownArgument {
                index,
                count: func.arg_count,
            });
    }
    let Some(raw) = value.instruction_index() else {
        return Err(CodegenError::BadValue { raw: value.0 });
    };
    let index = usize::try_from(raw).map_err(|_| CodegenError::BadValue { raw: value.0 })?;
    if index >= user {
        return Err(CodegenError::BadValue { raw: value.0 });
    }
    defined
        .get(index)
        .copied()
        .ok_or(CodegenError::BadValue { raw: value.0 })
}

#[cfg(test)]
mod tests {
    use super::{number_remainder, remainder_sequence, remainder_sequence_is_exact};

    fn bits(value: f64) -> u64 {
        value.to_bits()
    }

    /// IEEE `%` is the reference: the test never restates the expected number by
    /// hand where Rust can produce it.
    fn assert_exact(dividend: f64, divisor: f64) {
        let expected = (dividend % divisor).to_bits();
        assert_eq!(
            number_remainder(bits(dividend), bits(divisor)),
            expected,
            "{dividend:?} % {divisor:?}"
        );
    }

    #[test]
    fn remainder_matches_ieee_fmod_on_the_reported_repros() {
        assert_exact(1e308, 3.0);
        assert_exact(9_223_372_036_854_775_807.0, 255.0);
        assert_exact(1e21, 4_294_967_295.0);
        assert_exact(1.0, 1e-6);
        assert_exact(5.0, 5e-324);
        assert_eq!(
            number_remainder(bits(1e308), bits(3.0)),
            bits(2.0),
            "1e308 % 3"
        );
        assert_eq!(
            number_remainder(bits(9_223_372_036_854_775_807.0), bits(255.0)),
            bits(128.0),
            "9223372036854775807 % 255"
        );
        assert_eq!(
            number_remainder(bits(1e21), bits(4_294_967_295.0)),
            bits(342_470_140.0),
            "1e21 % 4294967295"
        );
        assert_eq!(
            number_remainder(bits(5.0), bits(5e-324)),
            bits(0.0),
            "5 % 5e-324"
        );
    }

    #[test]
    fn remainder_special_values_follow_the_specification() {
        for (dividend, divisor) in [
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (f64::INFINITY, 2.0),
            (f64::NEG_INFINITY, 2.0),
            (f64::INFINITY, f64::INFINITY),
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 0.0),
        ] {
            let result = number_remainder(bits(dividend), bits(divisor));
            assert!(
                f64::from_bits(result).is_nan(),
                "{dividend:?} % {divisor:?} was not NaN"
            );
        }
        for (dividend, divisor) in [
            (0.0, 2.0),
            (-0.0, 2.0),
            (-0.0, -2.0),
            (1.0, f64::INFINITY),
            (-1.0, f64::NEG_INFINITY),
        ] {
            assert_exact(dividend, divisor);
        }
        // A zero result keeps the dividend's sign.
        assert_eq!(
            number_remainder(bits(-4.0), bits(2.0)),
            bits(-0.0),
            "-4 % 2"
        );
        assert_eq!(number_remainder(bits(4.0), bits(-2.0)), bits(0.0), "4 % -2");
        assert_eq!(number_remainder(bits(-4.0), bits(2.0)) >> 63, 1);
        assert_eq!(number_remainder(bits(4.0), bits(-2.0)) >> 63, 0);
        assert_eq!(number_remainder(bits(5.0), bits(f64::INFINITY)), bits(5.0));
        assert_eq!(
            number_remainder(bits(-0.0), bits(f64::INFINITY)),
            bits(-0.0)
        );
    }

    #[test]
    fn sequence_model_is_exact_only_where_the_lowering_is() {
        for (dividend, divisor) in [
            (5.0, 2.0),
            (-5.0, 2.0),
            (-4.0, 2.0),
            (5.5, 2.0),
            (-5.5, -2.0),
            (1.0, f64::INFINITY),
            (-5.0, f64::NEG_INFINITY),
            (0.0, f64::INFINITY),
            (1.0, 0.0),
            (f64::INFINITY, 2.0),
            (f64::NAN, 2.0),
        ] {
            assert!(
                remainder_sequence_is_exact(bits(dividend), bits(divisor)),
                "{dividend:?} % {divisor:?} should be exact"
            );
            assert_eq!(
                remainder_sequence(bits(dividend), bits(divisor)),
                number_remainder(bits(dividend), bits(divisor))
            );
        }
        for (dividend, divisor) in [
            (1e308, 3.0),
            (9_223_372_036_854_775_807.0, 255.0),
            (1e21, 4_294_967_295.0),
            (1.0, 1e-6),
            (5.0, 5e-324),
            (64.0, std::f64::consts::E),
        ] {
            assert!(
                !remainder_sequence_is_exact(bits(dividend), bits(divisor)),
                "{dividend:?} % {divisor:?} must not be claimed exact"
            );
            assert_ne!(
                remainder_sequence(bits(dividend), bits(divisor)),
                number_remainder(bits(dividend), bits(divisor))
            );
        }
    }
}
