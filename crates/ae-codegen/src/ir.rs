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

// ---------------------------------------------------------------------------
// Control-flow SSA IR (JS-20b): blocks, block parameters, branches, loops,
// typed GPR/FPR values, memory, indirect calls, stack maps, and deopt guards.
// ---------------------------------------------------------------------------

const MAX_CFG_BLOCKS: usize = 1024;
const MAX_CFG_INSTS: usize = 8192;
const MAX_CFG_PARAMS: usize = 16;

/// Basic block identifier inside a [`CfgFunction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

impl BlockId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// SSA value identifier inside a [`CfgFunction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CfgVal(pub u32);

impl CfgVal {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// Register class of a [`CfgVal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueType {
    /// 64-bit integer allocated in a general-purpose register (`x*` / `r*`).
    I64,
    /// IEEE-754 binary64 allocated in a floating-point register (`d*` / `xmm*`).
    F64,
}

/// Comparison predicate shared by [`CfgOp::ICmp`] and [`CfgOp::FCmp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CfgCond {
    /// Equal (`==`).
    Eq,
    /// Not equal (`!=`).
    Ne,
    /// Signed less than (or ordered FP `<`).
    Lt,
    /// Signed less than or equal (or ordered FP `<=`).
    Le,
    /// Signed greater than (or ordered FP `>`).
    Gt,
    /// Signed greater than or equal (or ordered FP `>=`).
    Ge,
    /// Unsigned less than.
    Ult,
    /// Unsigned less than or equal.
    Ule,
    /// Unsigned greater than.
    Ugt,
    /// Unsigned greater than or equal.
    Uge,
}

/// Scalar integer memory access width in [`CfgOp::Load`] and [`CfgOp::Store`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CfgMemWidth {
    /// 8-bit integer.
    I8,
    /// 16-bit integer.
    I16,
    /// 32-bit integer.
    I32,
    /// 64-bit integer.
    I64,
}

impl CfgMemWidth {
    pub(crate) const fn byte_len(self) -> usize {
        match self {
            Self::I8 => 1,
            Self::I16 => 2,
            Self::I32 => 4,
            Self::I64 => 8,
        }
    }
}

/// Operation inside a [`CfgBlock`].
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CfgOp {
    IConst(i64),
    FConst(u64),
    Add(CfgVal, CfgVal),
    Sub(CfgVal, CfgVal),
    Mul(CfgVal, CfgVal),
    And(CfgVal, CfgVal),
    Or(CfgVal, CfgVal),
    Xor(CfgVal, CfgVal),
    Shl(CfgVal, CfgVal),
    Lsr(CfgVal, CfgVal),
    FAdd(CfgVal, CfgVal),
    FSub(CfgVal, CfgVal),
    FMul(CfgVal, CfgVal),
    FDiv(CfgVal, CfgVal),
    FNeg(CfgVal),
    FAbs(CfgVal),
    FSqrt(CfgVal),
    /// Saturating toward-zero `f64 -> i64` (`NaN -> 0`), matching `FCVTZS` and Cranelift `fcvt_to_sint_sat`.
    FCvtToS64(CfgVal),
    SCvtToF64(CfgVal),
    BitcastI64ToF64(CfgVal),
    BitcastF64ToI64(CfgVal),
    ICmp(CfgCond, CfgVal, CfgVal),
    FCmp(CfgCond, CfgVal, CfgVal),
    Select {
        cond: CfgVal,
        if_true: CfgVal,
        if_false: CfgVal,
    },
    Load {
        addr: CfgVal,
        offset: i32,
        width: CfgMemWidth,
        signed: bool,
    },
    Store {
        addr: CfgVal,
        offset: i32,
        width: CfgMemWidth,
        value: CfgVal,
    },
    LoadF64 {
        addr: CfgVal,
        offset: i32,
    },
    StoreF64 {
        addr: CfgVal,
        offset: i32,
        value: CfgVal,
    },
    CallIndirect {
        target: CfgVal,
        args: Vec<CfgVal>,
    },
    /// GC safepoint recording physical homes for all `live_roots`.
    Safepoint {
        id: u32,
        live_roots: Vec<CfgVal>,
    },
    /// Speculative guard: if `cond == 0`, exit with `deopt_id` and preserve `live_values` metadata.
    DeoptGuard {
        cond: CfgVal,
        deopt_id: u32,
        live_values: Vec<CfgVal>,
    },
}

impl CfgOp {
    /// Result type produced by this operation, or `None` for side-effect-only ops.
    #[must_use]
    pub const fn result_type(&self, val_types: &[ValueType]) -> Option<ValueType> {
        match self {
            Self::IConst(_)
            | Self::Add(_, _)
            | Self::Sub(_, _)
            | Self::Mul(_, _)
            | Self::And(_, _)
            | Self::Or(_, _)
            | Self::Xor(_, _)
            | Self::Shl(_, _)
            | Self::Lsr(_, _)
            | Self::FCvtToS64(_)
            | Self::BitcastF64ToI64(_)
            | Self::ICmp(_, _, _)
            | Self::FCmp(_, _, _)
            | Self::Load { .. }
            | Self::CallIndirect { .. } => Some(ValueType::I64),
            Self::FConst(_)
            | Self::FAdd(_, _)
            | Self::FSub(_, _)
            | Self::FMul(_, _)
            | Self::FDiv(_, _)
            | Self::FNeg(_)
            | Self::FAbs(_)
            | Self::FSqrt(_)
            | Self::SCvtToF64(_)
            | Self::BitcastI64ToF64(_)
            | Self::LoadF64 { .. } => Some(ValueType::F64),
            Self::Select { if_true, .. } => {
                let idx = if_true.0 as usize;
                if idx < val_types.len() {
                    Some(val_types[idx])
                } else {
                    None
                }
            }
            Self::Store { .. }
            | Self::StoreF64 { .. }
            | Self::Safepoint { .. }
            | Self::DeoptGuard { .. } => None,
        }
    }

    pub(crate) fn for_each_use(&self, mut f: impl FnMut(CfgVal)) {
        match self {
            Self::IConst(_) | Self::FConst(_) => {}
            Self::FNeg(a)
            | Self::FAbs(a)
            | Self::FSqrt(a)
            | Self::FCvtToS64(a)
            | Self::SCvtToF64(a)
            | Self::BitcastI64ToF64(a)
            | Self::BitcastF64ToI64(a)
            | Self::Load { addr: a, .. }
            | Self::LoadF64 { addr: a, .. } => f(*a),
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::And(a, b)
            | Self::Or(a, b)
            | Self::Xor(a, b)
            | Self::Shl(a, b)
            | Self::Lsr(a, b)
            | Self::FAdd(a, b)
            | Self::FSub(a, b)
            | Self::FMul(a, b)
            | Self::FDiv(a, b)
            | Self::ICmp(_, a, b)
            | Self::FCmp(_, a, b)
            | Self::Store {
                addr: a, value: b, ..
            }
            | Self::StoreF64 {
                addr: a, value: b, ..
            } => {
                f(*a);
                f(*b);
            }
            Self::Select {
                cond,
                if_true,
                if_false,
            } => {
                f(*cond);
                f(*if_true);
                f(*if_false);
            }
            Self::CallIndirect { target, args } => {
                f(*target);
                for &arg in args {
                    f(arg);
                }
            }
            Self::Safepoint { live_roots, .. } => {
                for &root in live_roots {
                    f(root);
                }
            }
            Self::DeoptGuard {
                cond, live_values, ..
            } => {
                f(*cond);
                for &val in live_values {
                    f(val);
                }
            }
        }
    }
}

/// One instruction inside a [`CfgBlock`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfgInst {
    /// Defined value, or `None` for side-effect-only instructions.
    pub result: Option<CfgVal>,
    /// Operation executed by this instruction.
    pub op: CfgOp,
}

/// Control-flow terminator closing a [`CfgBlock`].
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminator {
    Jump {
        target: BlockId,
        args: Vec<CfgVal>,
    },
    Branch {
        cond: CfgVal,
        then_block: BlockId,
        then_args: Vec<CfgVal>,
        else_block: BlockId,
        else_args: Vec<CfgVal>,
    },
    Return(CfgVal),
    Trap(u32),
}

impl Terminator {
    pub(crate) fn for_each_use(&self, mut f: impl FnMut(CfgVal)) {
        match self {
            Self::Jump { args, .. } => {
                for &v in args {
                    f(v);
                }
            }
            Self::Branch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                f(*cond);
                for &v in then_args {
                    f(v);
                }
                for &v in else_args {
                    f(v);
                }
            }
            Self::Return(v) => f(*v),
            Self::Trap(_) => {}
        }
    }

    pub(crate) fn successors(&self) -> Vec<BlockId> {
        match self {
            Self::Jump { target, .. } => vec![*target],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => {
                if then_block == else_block {
                    vec![*then_block]
                } else {
                    vec![*then_block, *else_block]
                }
            }
            Self::Return(_) | Self::Trap(_) => Vec::new(),
        }
    }
}

/// Single basic block using block-parameter SSA (no separate phi nodes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfgBlock {
    /// Block parameter values in arrival order.
    pub params: Vec<CfgVal>,
    /// Non-terminator instructions executed sequentially.
    pub insts: Vec<CfgInst>,
    /// Terminating control-flow transfer.
    pub terminator: Option<Terminator>,
}

/// Multi-block SSA function with typed integer and floating-point values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfgFunction {
    param_types: Vec<ValueType>,
    return_type: ValueType,
    val_types: Vec<ValueType>,
    blocks: Vec<CfgBlock>,
    total_insts: usize,
}

impl CfgFunction {
    /// Creates a CFG function with entry block `BlockId(0)` pre-populated with
    /// parameters matching `param_types`.
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyArguments`] if `param_types.len() > 8`.
    pub fn new(param_types: &[ValueType], return_type: ValueType) -> Result<Self, CodegenError> {
        if param_types.len() > usize::from(MAX_ARGS) {
            return Err(CodegenError::TooManyArguments {
                count: u8::try_from(param_types.len()).unwrap_or(u8::MAX),
                max: MAX_ARGS,
            });
        }
        let mut val_types = Vec::with_capacity(param_types.len());
        let mut entry_params = Vec::with_capacity(param_types.len());
        for (i, &ty) in param_types.iter().enumerate() {
            let id = u32::try_from(i).map_err(|_| CodegenError::TooManyValues)?;
            val_types.push(ty);
            entry_params.push(CfgVal(id));
        }
        Ok(Self {
            param_types: param_types.to_vec(),
            return_type,
            val_types,
            blocks: vec![CfgBlock {
                params: entry_params,
                insts: Vec::new(),
                terminator: None,
            }],
            total_insts: 0,
        })
    }

    /// Entry block (`BlockId(0)`).
    #[must_use]
    pub const fn entry_block(&self) -> BlockId {
        BlockId(0)
    }

    /// Declared parameter types of the function.
    #[must_use]
    pub fn param_types(&self) -> &[ValueType] {
        &self.param_types
    }

    /// Declared return type of the function.
    #[must_use]
    pub const fn return_type(&self) -> ValueType {
        self.return_type
    }

    /// Number of SSA values allocated in this function.
    #[must_use]
    pub fn value_count(&self) -> usize {
        self.val_types.len()
    }

    /// Type of `val`, if valid.
    #[must_use]
    pub fn value_type(&self, val: CfgVal) -> Option<ValueType> {
        self.val_types.get(val.index()).copied()
    }

    /// All value types indexed by [`CfgVal`].
    #[must_use]
    pub fn val_types(&self) -> &[ValueType] {
        &self.val_types
    }

    /// All basic blocks indexed by [`BlockId`].
    #[must_use]
    pub fn blocks(&self) -> &[CfgBlock] {
        &self.blocks
    }

    /// Creates a new basic block with typed block parameters.
    ///
    /// # Errors
    /// Returns [`CodegenError::TooManyValues`] if block or parameter limits are exceeded.
    pub fn create_block(&mut self, param_types: &[ValueType]) -> Result<BlockId, CodegenError> {
        if self.blocks.len() >= MAX_CFG_BLOCKS || param_types.len() > MAX_CFG_PARAMS {
            return Err(CodegenError::TooManyValues);
        }
        let id = u32::try_from(self.blocks.len()).map_err(|_| CodegenError::TooManyValues)?;
        let mut params = Vec::with_capacity(param_types.len());
        for &ty in param_types {
            params.push(self.alloc_val(ty)?);
        }
        self.blocks.push(CfgBlock {
            params,
            insts: Vec::new(),
            terminator: None,
        });
        Ok(BlockId(id))
    }

    /// Parameters of `block`.
    ///
    /// # Errors
    /// Returns [`CodegenError::BadValue`] if `block` does not exist.
    pub fn block_params(&self, block: BlockId) -> Result<&[CfgVal], CodegenError> {
        self.blocks
            .get(block.index())
            .map(|b| b.params.as_slice())
            .ok_or(CodegenError::BadValue { raw: block.0 })
    }

    /// Appends `op` to `block`, returning its newly allocated [`CfgVal`] if any.
    ///
    /// # Errors
    /// Returns [`CodegenError`] if the block is unknown, already terminated, or full.
    pub fn emit(&mut self, block: BlockId, op: CfgOp) -> Result<Option<CfgVal>, CodegenError> {
        if self.total_insts >= MAX_CFG_INSTS {
            return Err(CodegenError::TooManyValues);
        }
        let block_ref = self
            .blocks
            .get(block.index())
            .ok_or(CodegenError::BadValue { raw: block.0 })?;
        if block_ref.terminator.is_some() {
            return Err(CodegenError::Internal("emit after block terminator"));
        }
        let result = if let Some(ty) = op.result_type(&self.val_types) {
            Some(self.alloc_val(ty)?)
        } else {
            None
        };
        let block_mut = self
            .blocks
            .get_mut(block.index())
            .ok_or(CodegenError::BadValue { raw: block.0 })?;
        block_mut.insts.push(CfgInst { result, op });
        self.total_insts += 1;
        Ok(result)
    }

    /// Terminates `block` with `term`.
    ///
    /// # Errors
    /// Returns [`CodegenError`] if `block` is unknown or already terminated.
    pub fn terminate(&mut self, block: BlockId, term: Terminator) -> Result<(), CodegenError> {
        let block_mut = self
            .blocks
            .get_mut(block.index())
            .ok_or(CodegenError::BadValue { raw: block.0 })?;
        if block_mut.terminator.is_some() {
            return Err(CodegenError::Internal("duplicate block terminator"));
        }
        block_mut.terminator = Some(term);
        Ok(())
    }

    /// Validates terminators, block-argument arities/types, operand types, and
    /// dominance-respecting SSA definitions.
    ///
    /// # Errors
    /// Returns [`CodegenError`] describing the structural violation.
    #[allow(clippy::too_many_lines)]
    pub fn validate(&self) -> Result<(), CodegenError> {
        if self.blocks.is_empty() {
            return Err(CodegenError::MissingReturn);
        }
        let mut defined_at = vec![None::<usize>; self.val_types.len()];
        for (bi, block) in self.blocks.iter().enumerate() {
            for &p in &block.params {
                defined_at[p.index()] = Some(bi);
            }
            for inst in &block.insts {
                if let Some(res) = inst.result {
                    defined_at[res.index()] = Some(bi);
                }
            }
        }
        let idom = compute_dominators(self);
        for (bi, block) in self.blocks.iter().enumerate() {
            let mut local_def = vec![false; self.val_types.len()];
            for &p in &block.params {
                local_def[p.index()] = true;
            }
            for inst in &block.insts {
                self.validate_op(&inst.op, bi, &defined_at, &local_def, &idom)?;
                if let Some(res) = inst.result {
                    local_def[res.index()] = true;
                }
            }
            let term = block
                .terminator
                .as_ref()
                .ok_or(CodegenError::MissingReturn)?;
            term.for_each_use(|v| {
                let _ = v;
            });
            match term {
                Terminator::Jump { target, args } => {
                    self.validate_edge(bi, *target, args, &defined_at, &local_def, &idom)?;
                }
                Terminator::Branch {
                    cond,
                    then_block,
                    then_args,
                    else_block,
                    else_args,
                } => {
                    ensure_dom_use(*cond, bi, &defined_at, &local_def, &idom)?;
                    self.expect_type(*cond, ValueType::I64)?;
                    self.validate_edge(bi, *then_block, then_args, &defined_at, &local_def, &idom)?;
                    self.validate_edge(bi, *else_block, else_args, &defined_at, &local_def, &idom)?;
                }
                Terminator::Return(val) => {
                    ensure_dom_use(*val, bi, &defined_at, &local_def, &idom)?;
                    self.expect_type(*val, self.return_type)?;
                }
                Terminator::Trap(_) => {}
            }
        }
        Ok(())
    }

    fn validate_op(
        &self,
        op: &CfgOp,
        block_idx: usize,
        defined_at: &[Option<usize>],
        local_def: &[bool],
        idom: &[Option<usize>],
    ) -> Result<(), CodegenError> {
        let mut bad = None;
        op.for_each_use(|v| {
            if bad.is_none()
                && let Err(e) = ensure_dom_use(v, block_idx, defined_at, local_def, idom)
            {
                bad = Some(e);
            }
        });
        if let Some(err) = bad {
            return Err(err);
        }
        match op {
            CfgOp::Add(a, b)
            | CfgOp::Sub(a, b)
            | CfgOp::Mul(a, b)
            | CfgOp::And(a, b)
            | CfgOp::Or(a, b)
            | CfgOp::Xor(a, b)
            | CfgOp::Shl(a, b)
            | CfgOp::Lsr(a, b)
            | CfgOp::ICmp(_, a, b) => {
                self.expect_type(*a, ValueType::I64)?;
                self.expect_type(*b, ValueType::I64)?;
            }
            CfgOp::FAdd(a, b)
            | CfgOp::FSub(a, b)
            | CfgOp::FMul(a, b)
            | CfgOp::FDiv(a, b)
            | CfgOp::FCmp(_, a, b) => {
                self.expect_type(*a, ValueType::F64)?;
                self.expect_type(*b, ValueType::F64)?;
            }
            CfgOp::FNeg(a)
            | CfgOp::FAbs(a)
            | CfgOp::FSqrt(a)
            | CfgOp::FCvtToS64(a)
            | CfgOp::BitcastF64ToI64(a) => self.expect_type(*a, ValueType::F64)?,
            CfgOp::SCvtToF64(a) | CfgOp::BitcastI64ToF64(a) => {
                self.expect_type(*a, ValueType::I64)?;
            }
            CfgOp::Select {
                cond,
                if_true,
                if_false,
            } => {
                self.expect_type(*cond, ValueType::I64)?;
                let t = self
                    .value_type(*if_true)
                    .ok_or(CodegenError::BadValue { raw: if_true.0 })?;
                self.expect_type(*if_false, t)?;
            }
            CfgOp::Load { addr, .. } | CfgOp::LoadF64 { addr, .. } => {
                self.expect_type(*addr, ValueType::I64)?;
            }
            CfgOp::Store { addr, value, .. } => {
                self.expect_type(*addr, ValueType::I64)?;
                self.expect_type(*value, ValueType::I64)?;
            }
            CfgOp::StoreF64 { addr, value, .. } => {
                self.expect_type(*addr, ValueType::I64)?;
                self.expect_type(*value, ValueType::F64)?;
            }
            CfgOp::CallIndirect { target, args } => {
                if args.len() > 4 {
                    return Err(CodegenError::TooManyArguments {
                        count: u8::try_from(args.len()).unwrap_or(u8::MAX),
                        max: 4,
                    });
                }
                self.expect_type(*target, ValueType::I64)?;
                for &a in args {
                    self.expect_type(a, ValueType::I64)?;
                }
            }
            CfgOp::DeoptGuard { cond, .. } => self.expect_type(*cond, ValueType::I64)?,
            CfgOp::IConst(_) | CfgOp::FConst(_) | CfgOp::Safepoint { .. } => {}
        }
        Ok(())
    }

    fn validate_edge(
        &self,
        from_idx: usize,
        target: BlockId,
        args: &[CfgVal],
        defined_at: &[Option<usize>],
        local_def: &[bool],
        idom: &[Option<usize>],
    ) -> Result<(), CodegenError> {
        let tgt = self
            .blocks
            .get(target.index())
            .ok_or(CodegenError::BadValue { raw: target.0 })?;
        if tgt.params.len() != args.len() {
            return Err(CodegenError::BadArity { op: "branch_arg" });
        }
        for (&arg, &param) in args.iter().zip(&tgt.params) {
            ensure_dom_use(arg, from_idx, defined_at, local_def, idom)?;
            let expected = self
                .value_type(param)
                .ok_or(CodegenError::BadValue { raw: param.0 })?;
            self.expect_type(arg, expected)?;
        }
        Ok(())
    }

    fn expect_type(&self, val: CfgVal, expected: ValueType) -> Result<(), CodegenError> {
        let actual = self
            .value_type(val)
            .ok_or(CodegenError::BadValue { raw: val.0 })?;
        if actual != expected {
            return Err(CodegenError::Internal("CFG value type mismatch"));
        }
        Ok(())
    }

    fn alloc_val(&mut self, ty: ValueType) -> Result<CfgVal, CodegenError> {
        let id = u32::try_from(self.val_types.len()).map_err(|_| CodegenError::TooManyValues)?;
        self.val_types.push(ty);
        Ok(CfgVal(id))
    }
}

fn ensure_dom_use(
    val: CfgVal,
    block_idx: usize,
    defined_at: &[Option<usize>],
    local_def: &[bool],
    idom: &[Option<usize>],
) -> Result<(), CodegenError> {
    let Some(def_block) = defined_at.get(val.index()).copied().flatten() else {
        return Err(CodegenError::BadValue { raw: val.0 });
    };
    if def_block == block_idx {
        if local_def.get(val.index()).copied().unwrap_or(false) {
            return Ok(());
        }
        return Err(CodegenError::BadValue { raw: val.0 });
    }
    // Only check strict dominance for reachable blocks.
    if idom.get(block_idx).copied().flatten().is_none() && block_idx != 0 {
        return Ok(());
    }
    if dominates(def_block, block_idx, idom) {
        return Ok(());
    }
    Err(CodegenError::BadValue { raw: val.0 })
}

fn compute_dominators(func: &CfgFunction) -> Vec<Option<usize>> {
    let n = func.blocks.len();
    let mut preds = vec![Vec::<usize>::new(); n];
    for (bi, block) in func.blocks.iter().enumerate() {
        if let Some(term) = &block.terminator {
            for succ in term.successors() {
                if let Some(p) = preds.get_mut(succ.index()) {
                    p.push(bi);
                }
            }
        }
    }
    let mut idom = vec![None::<usize>; n];
    idom[0] = Some(0);
    let mut changed = true;
    while changed {
        changed = false;
        for b in 1..n {
            let mut new_idom: Option<usize> = None;
            for &p in &preds[b] {
                if idom[p].is_none() {
                    continue;
                }
                new_idom = Some(match new_idom {
                    None => p,
                    Some(cur) => intersect_dom(cur, p, &idom),
                });
            }
            if new_idom.is_some() && new_idom != idom[b] {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

fn intersect_dom(mut a: usize, mut b: usize, idom: &[Option<usize>]) -> usize {
    let mut steps = 0_usize;
    while a != b && steps < idom.len() * 2 + 4 {
        steps += 1;
        if a > b {
            a = idom[a].unwrap_or(0);
        } else {
            b = idom[b].unwrap_or(0);
        }
    }
    a
}

fn dominates(def_block: usize, use_block: usize, idom: &[Option<usize>]) -> bool {
    let mut cur = use_block;
    let mut steps = 0_usize;
    while steps < idom.len() + 2 {
        steps += 1;
        if cur == def_block {
            return true;
        }
        let Some(parent) = idom[cur] else {
            return false;
        };
        if parent == cur {
            return false;
        }
        cur = parent;
    }
    false
}

/// Outcome returned by [`interpret_cfg`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CfgOutcome {
    /// Normal return value (`u64` integer or IEEE-754 binary64 bit pattern).
    Return(u64),
    /// Executed a [`CfgOp::DeoptGuard`] whose condition evaluated to `0`.
    Deopt {
        /// Identifier carried by the guard.
        deopt_id: u32,
        /// Exact live values captured at the guard in declaration order.
        live_values: Vec<u64>,
    },
    /// Executed [`Terminator::Trap`].
    Trap(u32),
}

/// Snapshot of live GC roots observed at a [`CfgOp::Safepoint`] in [`interpret_cfg`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafepointSnapshot {
    /// Safepoint identifier.
    pub id: u32,
    /// Root values in declaration order.
    pub roots: Vec<u64>,
}

/// Optional guest memory and callbacks passed to [`interpret_cfg`].
pub struct CfgEnv<'a> {
    /// Guest buffer mapped at [`Self::memory_base`].
    pub memory: Option<&'a mut [u8]>,
    /// Virtual base address of [`Self::memory`].
    pub memory_base: u64,
    /// Synthetic callback targets for [`CfgOp::CallIndirect`].
    pub callbacks: &'a [(u64, crate::EmuCallback)],
    /// Recorded GC root snapshots at every safepoint executed.
    pub safepoints: Vec<SafepointSnapshot>,
    /// Maximum executed instructions before reporting [`CodegenError::EmulateFault`].
    pub max_steps: usize,
}

impl std::fmt::Debug for CfgEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CfgEnv")
            .field("memory_len", &self.memory.as_ref().map(|m| m.len()))
            .field("memory_base", &self.memory_base)
            .field("callbacks", &self.callbacks.len())
            .field("safepoints", &self.safepoints.len())
            .field("max_steps", &self.max_steps)
            .finish()
    }
}

impl Default for CfgEnv<'_> {
    fn default() -> Self {
        Self {
            memory: None,
            memory_base: 0x0040_0000,
            callbacks: &[],
            safepoints: Vec::new(),
            max_steps: 1_000_000,
        }
    }
}

/// Reference interpreter for [`CfgFunction`].
///
/// # Errors
/// Returns [`CodegenError`] on invalid IR, wrong argument count, out-of-bounds
/// memory access, unknown callback target, or step-limit exhaustion.
#[allow(clippy::too_many_lines)]
pub fn interpret_cfg(
    func: &CfgFunction,
    args: &[u64],
    env: &mut CfgEnv<'_>,
) -> Result<CfgOutcome, CodegenError> {
    func.validate()?;
    if args.len() != func.param_types.len() {
        return Err(CodegenError::ArgumentCount {
            expected: u8::try_from(func.param_types.len()).unwrap_or(u8::MAX),
            actual: args.len(),
        });
    }
    let mut vals = vec![0_u64; func.val_types.len()];
    for (&param, &arg) in func.blocks[0].params.iter().zip(args) {
        vals[param.index()] = arg;
    }
    let mut cur_block = BlockId(0);
    let mut steps = 0_usize;
    let limit = if env.max_steps == 0 {
        1_000_000
    } else {
        env.max_steps
    };
    loop {
        let block = func
            .blocks
            .get(cur_block.index())
            .ok_or(CodegenError::BadValue { raw: cur_block.0 })?;
        for inst in &block.insts {
            if steps >= limit {
                return Err(CodegenError::EmulateFault { pc: steps });
            }
            steps += 1;
            match &inst.op {
                CfgOp::Safepoint { id, live_roots } => {
                    let roots = live_roots.iter().map(|v| vals[v.index()]).collect();
                    env.safepoints.push(SafepointSnapshot { id: *id, roots });
                }
                CfgOp::DeoptGuard {
                    cond,
                    deopt_id,
                    live_values,
                } => {
                    if vals[cond.index()] == 0 {
                        let captured = live_values.iter().map(|v| vals[v.index()]).collect();
                        return Ok(CfgOutcome::Deopt {
                            deopt_id: *deopt_id,
                            live_values: captured,
                        });
                    }
                }
                op => {
                    let out = eval_cfg_op(op, &vals, env, steps)?;
                    if let (Some(res), Some(v)) = (inst.result, out) {
                        vals[res.index()] = v;
                    }
                }
            }
        }
        let term = block
            .terminator
            .as_ref()
            .ok_or(CodegenError::MissingReturn)?;
        match term {
            Terminator::Jump { target, args } => {
                let next_vals: Vec<u64> = args.iter().map(|v| vals[v.index()]).collect();
                for (&p, v) in func.blocks[target.index()].params.iter().zip(next_vals) {
                    vals[p.index()] = v;
                }
                cur_block = *target;
            }
            Terminator::Branch {
                cond,
                then_block,
                then_args,
                else_block,
                else_args,
            } => {
                let (target, targs) = if vals[cond.index()] != 0 {
                    (*then_block, then_args)
                } else {
                    (*else_block, else_args)
                };
                let next_vals: Vec<u64> = targs.iter().map(|v| vals[v.index()]).collect();
                for (&p, v) in func.blocks[target.index()].params.iter().zip(next_vals) {
                    vals[p.index()] = v;
                }
                cur_block = target;
            }
            Terminator::Return(v) => return Ok(CfgOutcome::Return(vals[v.index()])),
            Terminator::Trap(code) => return Ok(CfgOutcome::Trap(*code)),
        }
    }
}

fn eval_cfg_op(
    op: &CfgOp,
    vals: &[u64],
    env: &mut CfgEnv<'_>,
    steps: usize,
) -> Result<Option<u64>, CodegenError> {
    let get = |v: CfgVal| vals[v.index()];
    Ok(match *op {
        CfgOp::IConst(imm) => Some(imm.cast_unsigned()),
        CfgOp::FConst(bits) => Some(bits),
        CfgOp::Add(a, b) => Some(get(a).wrapping_add(get(b))),
        CfgOp::Sub(a, b) => Some(get(a).wrapping_sub(get(b))),
        CfgOp::Mul(a, b) => Some(get(a).wrapping_mul(get(b))),
        CfgOp::And(a, b) => Some(get(a) & get(b)),
        CfgOp::Or(a, b) => Some(get(a) | get(b)),
        CfgOp::Xor(a, b) => Some(get(a) ^ get(b)),
        CfgOp::Shl(a, b) => Some(get(a).wrapping_shl(shift_count(get(b)))),
        CfgOp::Lsr(a, b) => Some(get(a).wrapping_shr(shift_count(get(b)))),
        CfgOp::FAdd(a, b) => Some((f64::from_bits(get(a)) + f64::from_bits(get(b))).to_bits()),
        CfgOp::FSub(a, b) => Some((f64::from_bits(get(a)) - f64::from_bits(get(b))).to_bits()),
        CfgOp::FMul(a, b) => Some((f64::from_bits(get(a)) * f64::from_bits(get(b))).to_bits()),
        CfgOp::FDiv(a, b) => Some((f64::from_bits(get(a)) / f64::from_bits(get(b))).to_bits()),
        CfgOp::FNeg(a) => Some(get(a) ^ (1_u64 << 63)),
        CfgOp::FAbs(a) => Some(get(a) & !(1_u64 << 63)),
        CfgOp::FSqrt(a) => Some(f64::from_bits(get(a)).sqrt().to_bits()),
        CfgOp::FCvtToS64(a) => Some(fcvtzs(get(a))),
        CfgOp::SCvtToF64(a) => {
            #[allow(clippy::cast_precision_loss)]
            let f = get(a).cast_signed() as f64;
            Some(f.to_bits())
        }
        CfgOp::BitcastI64ToF64(a) | CfgOp::BitcastF64ToI64(a) => Some(get(a)),
        CfgOp::ICmp(cond, a, b) => Some(u64::from(eval_icmp(cond, get(a), get(b)))),
        CfgOp::FCmp(cond, a, b) => Some(u64::from(eval_fcmp(cond, get(a), get(b)))),
        CfgOp::Select {
            cond,
            if_true,
            if_false,
        } => Some(if get(cond) != 0 {
            get(if_true)
        } else {
            get(if_false)
        }),
        CfgOp::Load {
            addr,
            offset,
            width,
            signed,
        } => {
            let eff = cfg_addr(get(addr), offset, steps)?;
            Some(cfg_load_int(env, eff, width, signed, steps)?)
        }
        CfgOp::Store {
            addr,
            offset,
            width,
            value,
        } => {
            let eff = cfg_addr(get(addr), offset, steps)?;
            cfg_store_int(env, eff, width, get(value), steps)?;
            None
        }
        CfgOp::LoadF64 { addr, offset } => {
            let eff = cfg_addr(get(addr), offset, steps)?;
            Some(cfg_load_int(env, eff, CfgMemWidth::I64, false, steps)?)
        }
        CfgOp::StoreF64 {
            addr,
            offset,
            value,
        } => {
            let eff = cfg_addr(get(addr), offset, steps)?;
            cfg_store_int(env, eff, CfgMemWidth::I64, get(value), steps)?;
            None
        }
        CfgOp::CallIndirect { target, ref args } => {
            let addr = get(target);
            let Some(&(_, cb)) = env.callbacks.iter().find(|&&(a, _)| a == addr) else {
                return Err(CodegenError::EmulateFault { pc: steps });
            };
            let call_args: Vec<u64> = args.iter().map(|&v| get(v)).collect();
            Some(cb(&call_args))
        }
        CfgOp::Safepoint { .. } | CfgOp::DeoptGuard { .. } => None,
    })
}

fn eval_icmp(cond: CfgCond, a: u64, b: u64) -> bool {
    match cond {
        CfgCond::Eq => a == b,
        CfgCond::Ne => a != b,
        CfgCond::Lt => a.cast_signed() < b.cast_signed(),
        CfgCond::Le => a.cast_signed() <= b.cast_signed(),
        CfgCond::Gt => a.cast_signed() > b.cast_signed(),
        CfgCond::Ge => a.cast_signed() >= b.cast_signed(),
        CfgCond::Ult => a < b,
        CfgCond::Ule => a <= b,
        CfgCond::Ugt => a > b,
        CfgCond::Uge => a >= b,
    }
}

fn eval_fcmp(cond: CfgCond, a_bits: u64, b_bits: u64) -> bool {
    let a = f64::from_bits(a_bits);
    let b = f64::from_bits(b_bits);
    #[allow(clippy::float_cmp)]
    match cond {
        CfgCond::Eq => a == b,
        CfgCond::Ne => a != b,
        CfgCond::Lt | CfgCond::Ult => a < b,
        CfgCond::Le | CfgCond::Ule => a <= b,
        CfgCond::Gt | CfgCond::Ugt => a > b,
        CfgCond::Ge | CfgCond::Uge => a >= b,
    }
}

fn cfg_addr(base: u64, offset: i32, steps: usize) -> Result<u64, CodegenError> {
    let delta = i64::from(offset);
    if delta >= 0 {
        base.checked_add(delta.cast_unsigned())
            .ok_or(CodegenError::EmulateFault { pc: steps })
    } else {
        base.checked_sub(delta.unsigned_abs())
            .ok_or(CodegenError::EmulateFault { pc: steps })
    }
}

fn cfg_load_int(
    env: &CfgEnv<'_>,
    addr: u64,
    width: CfgMemWidth,
    signed: bool,
    steps: usize,
) -> Result<u64, CodegenError> {
    let len = width.byte_len();
    let mem = env
        .memory
        .as_deref()
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let off = addr
        .checked_sub(env.memory_base)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let start = usize::try_from(off).map_err(|_| CodegenError::EmulateFault { pc: steps })?;
    let end = start
        .checked_add(len)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let slice = mem
        .get(start..end)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let mut buf = [0_u8; 8];
    buf[..len].copy_from_slice(slice);
    Ok(match (width, signed) {
        (CfgMemWidth::I8, false) => u64::from(buf[0]),
        (CfgMemWidth::I8, true) => i64::from(buf[0].cast_signed()).cast_unsigned(),
        (CfgMemWidth::I16, false) => u64::from(u16::from_le_bytes([buf[0], buf[1]])),
        (CfgMemWidth::I16, true) => i64::from(i16::from_le_bytes([buf[0], buf[1]])).cast_unsigned(),
        (CfgMemWidth::I32, false) => {
            u64::from(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
        }
        (CfgMemWidth::I32, true) => {
            i64::from(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])).cast_unsigned()
        }
        (CfgMemWidth::I64, _) => u64::from_le_bytes(buf),
    })
}

fn cfg_store_int(
    env: &mut CfgEnv<'_>,
    addr: u64,
    width: CfgMemWidth,
    value: u64,
    steps: usize,
) -> Result<(), CodegenError> {
    let len = width.byte_len();
    let base = env.memory_base;
    let mem = env
        .memory
        .as_deref_mut()
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let off = addr
        .checked_sub(base)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let start = usize::try_from(off).map_err(|_| CodegenError::EmulateFault { pc: steps })?;
    let end = start
        .checked_add(len)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let slice = mem
        .get_mut(start..end)
        .ok_or(CodegenError::EmulateFault { pc: steps })?;
    let bytes = value.to_le_bytes();
    slice.copy_from_slice(&bytes[..len]);
    Ok(())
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
