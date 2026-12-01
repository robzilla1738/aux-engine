#![forbid(unsafe_code)]

//! Baseline JIT for straight-line integer arithmetic.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline) and §4 (JIT W^X). A bytecode function
//! whose result is a straight-line chain of exact integer add, subtract,
//! multiply, bitwise and/or/xor, or shift is lowered into [`ae_codegen`] SSA
//! and emitted as arm64. [`eval`] publishes that leaf with the existing W^X
//! path. Every other function deopts to the Tier 0 interpreter in [`ae_js_vm`].
//!
//! An operation on known integers is compiled only when its ECMAScript number
//! result is an exact `i64` equal to the mathematical integer operation. Shifts
//! use the codegen mask (six bits) only when that result is the JavaScript
//! result. A wide immediate that would need a blinding key is refused and
//! interpreted, so this crate never publishes an unblinded constant.
//!
//! Not in this slice: DOMJIT, loop OSR, floats, value guards, Tier 2, Tier 3 JS
//! lowering, deopt back into a live frame, and blinding-key publication.

use std::fmt;

use ae_codegen::{CodegenError, CompileOptions, Function, Opcode, Value};
use ae_gc::GcConfig;
use ae_js_bytecode::{
    BIN_ADD, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_MUL, BIN_SHL, BIN_SHR, BIN_SUB, ByteFunc,
    Constant, Op, Program, compile_script,
};
use ae_js_syntax::parse_script;
use ae_js_vm::{Realm, VmError};

/// Bytecode was not published, or the host rejected the leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineError {
    /// The script did not parse.
    Syntax(String),
    /// The bytecode compiler rejected the script, or the program has no entry.
    Bytecode(String),
    /// `ae-codegen` rejected a leaf this crate had already decided to publish.
    Codegen(CodegenError),
    /// The interpreter rejected a script the baseline refused.
    Interpreter(VmError),
}

impl fmt::Display for BaselineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(formatter, "syntax error: {message}"),
            Self::Bytecode(message) => write!(formatter, "bytecode error: {message}"),
            Self::Codegen(error) => write!(formatter, "codegen error: {error}"),
            Self::Interpreter(error) => write!(formatter, "interpreter error: {error}"),
        }
    }
}

impl std::error::Error for BaselineError {}

impl From<CodegenError> for BaselineError {
    fn from(error: CodegenError) -> Self {
        Self::Codegen(error)
    }
}

/// Result of trying to compile one bytecode function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Baseline {
    /// Arm64 for a straight-line integer leaf. Argument count is the leaf's `x0` upward count.
    Code(ae_codegen::CompiledCode),
    /// The function is outside this integer subset. The interpreter must run it.
    Deopt,
}

/// How [`eval`] produced a script result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `value` is `x0` after the published leaf returned. Not an interpreter result.
    Emitted {
        /// Leaf return value.
        value: u64,
        /// Bytes that were published.
        code: ae_codegen::CompiledCode,
    },
    /// The script was not published. `value` is the interpreter's completion text.
    Deoptimized {
        /// Display text from [`Realm::eval`].
        value: String,
    },
}

/// Lowers `func` when it is a straight-line exact integer computation.
///
/// Constants must be exact integers. Each add, subtract, multiply, bitwise
/// and/or/xor, or shift on known integers is compiled only when the ECMAScript
/// result is an exact `i64` equal to the mathematical operation. Shifts follow
/// the codegen count mask (six bits) only when that matches JavaScript.
/// Arguments are the `ae-codegen` integer ABI and are not value-guarded. Any
/// other opcode refuses with [`Baseline::Deopt`].
///
/// # Errors
/// Returns [`BaselineError::Codegen`] when a leaf that should publish is rejected
/// for a reason other than a missing blinding key.
#[must_use = "a deopt must be interpreted"]
pub fn compile(func: &ByteFunc, constants: &[Constant]) -> Result<Baseline, BaselineError> {
    let Some(ssa) = lower(func, constants) else {
        return Ok(Baseline::Deopt);
    };
    match ae_codegen::compile(&ssa, &CompileOptions::default()) {
        Ok(code) => Ok(Baseline::Code(code)),
        Err(CodegenError::BlindingKeyRequired) => Ok(Baseline::Deopt),
        Err(error) => Err(error.into()),
    }
}

/// Evaluates `source` on the baseline, or on the interpreter when it will not compile.
///
/// The emitted path calls [`ae_codegen::execute`] and does not interpret the script.
/// A leaf that needs arguments is interpreted: this entry has no integer arguments
/// to pass. Execute failures are returned, not hidden behind the interpreter.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, publish, or interpreter failure.
pub fn eval(source: &str) -> Result<Outcome, BaselineError> {
    let program = bytecode(source)?;
    let func = entry(&program)?;
    match compile(func, &program.constants)? {
        Baseline::Code(code) if code.arg_count() == 0 => {
            let value = ae_codegen::execute(&code, &[])?;
            Ok(Outcome::Emitted { value, code })
        }
        Baseline::Code(_) | Baseline::Deopt => Ok(Outcome::Deoptimized {
            value: interpret(source)?,
        }),
    }
}

fn bytecode(source: &str) -> Result<Program, BaselineError> {
    let script = parse_script(source).map_err(|error| BaselineError::Syntax(error.to_string()))?;
    compile_script(&script).map_err(|error| BaselineError::Bytecode(error.to_string()))
}

fn entry(program: &Program) -> Result<&ByteFunc, BaselineError> {
    let index = usize::try_from(program.main)
        .map_err(|_| BaselineError::Bytecode("entry index overflows".to_owned()))?;
    program
        .functions
        .get(index)
        .ok_or_else(|| BaselineError::Bytecode("program has no entry function".to_owned()))
}

fn interpret(source: &str) -> Result<String, BaselineError> {
    let mut realm = Realm::with_config(interpreter_cage()).map_err(BaselineError::Interpreter)?;
    let outcome = realm.eval(source).map_err(BaselineError::Interpreter)?;
    Ok(outcome.value)
}

fn interpreter_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 16 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

/// A register holding an exact integer input or a compiled integer op.
#[derive(Clone, Copy)]
enum Sym {
    Imm(i64),
    Arg(u8),
    /// Index into [`Shape::nodes`].
    Bin(u32),
}

/// Compile-time knowledge of an integer symbol.
#[derive(Clone, Copy)]
enum Fact {
    Exact(i64),
    /// Argument, or an op that depends on one. Integer ABI, no value guard.
    Runtime,
}

struct Node {
    op: Opcode,
    left: Sym,
    right: Sym,
    /// Exact result when both inputs are known and the op matches JavaScript.
    /// `None` is an argument-dependent integer-ABI value.
    known: Option<i64>,
}

struct Shape {
    cells: Vec<Option<Sym>>,
    nodes: Vec<Node>,
    completion: Option<Sym>,
    returned: Option<Sym>,
    /// Largest register index that can belong to this opcode stream.
    op_count: usize,
}

fn lower(func: &ByteFunc, constants: &[Constant]) -> Option<Function> {
    let mut shape = Shape {
        cells: Vec::new(),
        nodes: Vec::new(),
        completion: None,
        returned: None,
        op_count: func.ops.len(),
    };
    for op in &func.ops {
        if shape.returned.is_some() || !shape.record(op, constants) {
            return None;
        }
    }
    let ret = shape.returned?;
    if !matches!(ret, Sym::Bin(_)) {
        return None;
    }
    shape.build(ret)
}

impl Shape {
    fn record(&mut self, op: &Op, constants: &[Constant]) -> bool {
        match *op {
            Op::Nop => true,
            Op::LoadConst { dst, idx } => self.load_const(dst, idx, constants),
            Op::LoadArg { dst, index } => self.load_arg(dst, index),
            Op::Move { dst, src } => self.copy(dst, src),
            Op::Bin {
                dst,
                op,
                left,
                right,
            } => self.binary(dst, op, left, right),
            Op::SetCompletion { src } => self.set_completion(src),
            Op::LoadCompletion { dst } => self.load_completion(dst),
            Op::Return { src } => self.finish(src),
            _ => false,
        }
    }

    fn load_const(&mut self, dst: u32, idx: u32, constants: &[Constant]) -> bool {
        let Some(index) = usize::try_from(idx).ok() else {
            return false;
        };
        let Some(Constant::Number(value)) = constants.get(index) else {
            return false;
        };
        let Some(integer) = exact_i64(*value) else {
            return false;
        };
        self.write(dst, Sym::Imm(integer))
    }

    fn load_arg(&mut self, dst: u32, index: u32) -> bool {
        let Ok(index) = u8::try_from(index) else {
            return false;
        };
        self.write(dst, Sym::Arg(index))
    }

    fn copy(&mut self, dst: u32, src: u32) -> bool {
        let Some(sym) = self.read(src) else {
            return false;
        };
        self.write(dst, sym)
    }

    fn binary(&mut self, dst: u32, op: u8, left: u32, right: u32) -> bool {
        let Some(opcode) = integer_opcode(op) else {
            return false;
        };
        let Some(lhs) = self.read(left) else {
            return false;
        };
        let Some(rhs) = self.read(right) else {
            return false;
        };
        let Some(left_known) = self.known(lhs) else {
            return false;
        };
        let Some(right_known) = self.known(rhs) else {
            return false;
        };
        let known = if let (Fact::Exact(left_value), Fact::Exact(right_value)) =
            (left_known, right_known)
        {
            match js_integer_op(opcode, left_value, right_value) {
                Some(value) => Some(value),
                None => return false,
            }
        } else {
            None
        };
        let Some(index) = u32::try_from(self.nodes.len()).ok() else {
            return false;
        };
        self.nodes.push(Node {
            op: opcode,
            left: lhs,
            right: rhs,
            known,
        });
        self.write(dst, Sym::Bin(index))
    }

    fn set_completion(&mut self, src: u32) -> bool {
        // Later expression statements replace the completion. Only pure integer
        // ops reach here, so dropping an earlier result matches JavaScript.
        let Some(sym @ Sym::Bin(_)) = self.read(src) else {
            return false;
        };
        self.completion = Some(sym);
        true
    }

    fn load_completion(&mut self, dst: u32) -> bool {
        let Some(sym) = self.completion else {
            return false;
        };
        self.write(dst, sym)
    }

    fn finish(&mut self, src: u32) -> bool {
        let Some(sym) = self.read(src) else {
            return false;
        };
        self.returned = Some(sym);
        true
    }

    fn read(&self, reg: u32) -> Option<Sym> {
        let index = usize::try_from(reg).ok()?;
        self.cells.get(index).copied().flatten()
    }

    /// `None` means the symbol is not a value this shape built.
    fn known(&self, sym: Sym) -> Option<Fact> {
        match sym {
            Sym::Imm(value) => Some(Fact::Exact(value)),
            Sym::Arg(_) => Some(Fact::Runtime),
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                let known = self.nodes.get(index)?.known;
                Some(match known {
                    Some(value) => Fact::Exact(value),
                    None => Fact::Runtime,
                })
            }
        }
    }

    fn write(&mut self, reg: u32, sym: Sym) -> bool {
        let Some(index) = usize::try_from(reg).ok() else {
            return false;
        };
        // Real frames are dense in the opcode stream. A sparse index is not
        // this subset, and sizing the frame from it would allocate without bound.
        if index >= self.op_count {
            return false;
        }
        let Some(len) = index.checked_add(1) else {
            return false;
        };
        if self.cells.len() < len {
            self.cells.resize(len, None);
        }
        let Some(slot) = self.cells.get_mut(index) else {
            return false;
        };
        *slot = Some(sym);
        true
    }

    fn build(&self, ret: Sym) -> Option<Function> {
        let (arg_count, live) = self.plan(ret)?;
        let mut func = Function::new(arg_count).ok()?;
        let mut values = vec![None; self.nodes.len()];
        for (index, node) in self.nodes.iter().enumerate() {
            if !*live.get(index)? {
                continue;
            }
            let left = Self::materialize(&mut func, node.left, &values)?;
            let right = Self::materialize(&mut func, node.right, &values)?;
            let value = func.binary(node.op, left, right).ok()?;
            *values.get_mut(index)? = Some(value);
        }
        let value = Self::materialize(&mut func, ret, &values)?;
        func.set_return(value).ok()?;
        Some(func)
    }

    fn plan(&self, ret: Sym) -> Option<(u8, Vec<bool>)> {
        let mut live = vec![false; self.nodes.len()];
        let mut count = 0_u8;
        let mut stack = vec![ret];
        while let Some(sym) = stack.pop() {
            match sym {
                Sym::Imm(_) => {}
                Sym::Arg(index) => {
                    count = count.max(index.checked_add(1)?);
                }
                Sym::Bin(index) => {
                    let index = usize::try_from(index).ok()?;
                    if live.get(index).copied()? {
                        continue;
                    }
                    *live.get_mut(index)? = true;
                    let node = self.nodes.get(index)?;
                    stack.push(node.left);
                    stack.push(node.right);
                }
            }
        }
        Some((count, live))
    }

    fn materialize(func: &mut Function, sym: Sym, values: &[Option<Value>]) -> Option<Value> {
        match sym {
            Sym::Imm(immediate) => func.iconst(immediate).ok(),
            Sym::Arg(index) => func.arg(index).ok(),
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                values.get(index).copied().flatten()
            }
        }
    }
}

fn integer_opcode(op: u8) -> Option<Opcode> {
    match op {
        BIN_ADD => Some(Opcode::Add),
        BIN_SUB => Some(Opcode::Sub),
        BIN_MUL => Some(Opcode::Mul),
        BIN_BIT_AND => Some(Opcode::And),
        BIN_BIT_OR => Some(Opcode::Or),
        BIN_BIT_XOR => Some(Opcode::Xor),
        BIN_SHL => Some(Opcode::Shl),
        BIN_SHR => Some(Opcode::Shr),
        _ => None,
    }
}

/// JavaScript result of `op` on two exact integers, when it is that same `i64`.
///
/// Add, subtract, and multiply use the mathematical (non-wrapping) result.
/// Bitwise ops use the 64-bit operation, which matches `ToInt32` only for some
/// inputs. Shifts use the codegen mask of six bits and match JavaScript only
/// when that equals the 32-bit, five-bit-mask result.
fn js_integer_op(op: Opcode, left: i64, right: i64) -> Option<i64> {
    let narrow = exact_i64(js_f64(op, left, right)?)?;
    let math = math_i128(op, left, right)?;
    if i128::from(narrow) != math {
        return None;
    }
    if codegen_i64(op, left, right)? == narrow {
        Some(narrow)
    } else {
        None
    }
}

fn js_f64(op: Opcode, left: i64, right: i64) -> Option<f64> {
    match op {
        Opcode::Add => Some(i64_to_f64(left) + i64_to_f64(right)),
        Opcode::Sub => Some(i64_to_f64(left) - i64_to_f64(right)),
        Opcode::Mul => Some(i64_to_f64(left) * i64_to_f64(right)),
        Opcode::And => Some(i64_to_f64(i64::from(to_int32(left)? & to_int32(right)?))),
        Opcode::Or => Some(i64_to_f64(i64::from(to_int32(left)? | to_int32(right)?))),
        Opcode::Xor => Some(i64_to_f64(i64::from(to_int32(left)? ^ to_int32(right)?))),
        Opcode::Shl => Some(i64_to_f64(i64::from(
            to_int32(left)?.wrapping_shl(js_shift_count(right)?),
        ))),
        Opcode::Shr => Some(i64_to_f64(i64::from(
            to_int32(left)?.wrapping_shr(js_shift_count(right)?),
        ))),
    }
}

fn math_i128(op: Opcode, left: i64, right: i64) -> Option<i128> {
    match op {
        Opcode::Add => i128::from(left).checked_add(i128::from(right)),
        Opcode::Sub => i128::from(left).checked_sub(i128::from(right)),
        Opcode::Mul => i128::from(left).checked_mul(i128::from(right)),
        Opcode::And | Opcode::Or | Opcode::Xor | Opcode::Shl | Opcode::Shr => {
            codegen_i64(op, left, right).map(i128::from)
        }
    }
}

fn codegen_i64(op: Opcode, left: i64, right: i64) -> Option<i64> {
    let left = left.cast_unsigned();
    let right = right.cast_unsigned();
    let bits = match op {
        Opcode::Add => left.wrapping_add(right),
        Opcode::Sub => left.wrapping_sub(right),
        Opcode::Mul => left.wrapping_mul(right),
        Opcode::And => left & right,
        Opcode::Or => left | right,
        Opcode::Xor => left ^ right,
        Opcode::Shl => left.wrapping_shl(masked_shift(right)?),
        Opcode::Shr => left.wrapping_shr(masked_shift(right)?),
    };
    Some(bits.cast_signed())
}

fn masked_shift(amount: u64) -> Option<u32> {
    u32::try_from(amount & 63).ok()
}

/// Low 32 bits of an exact integer. That is `ToInt32` / `ToUint32` for values
/// that round-trip through `f64`.
fn low_u32(value: i64) -> Option<u32> {
    u32::try_from(value.cast_unsigned() & u64::from(u32::MAX)).ok()
}

fn to_int32(value: i64) -> Option<i32> {
    let bits = low_u32(value)?;
    Some(i32::from_ne_bytes(bits.to_ne_bytes()))
}

fn js_shift_count(value: i64) -> Option<u32> {
    Some(low_u32(value)? & 31)
}

#[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
fn exact_i64(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            None
        } else {
            Some(0)
        };
    }
    if value.fract() != 0.0 {
        return None;
    }
    // `as i64` saturates. `2^63` is an exact `f64` and would become `i64::MAX`.
    if value < i64_to_f64(i64::MIN) || value >= i64_to_f64(i64::MAX) {
        return None;
    }
    let integer = value as i64;
    if i64_to_f64(integer) == value {
        Some(integer)
    } else {
        None
    }
}

#[allow(clippy::cast_precision_loss)]
fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::{Baseline, BaselineError, Outcome, bytecode, compile, entry, eval};
    use ae_codegen::{CompileOptions, Function, Opcode};
    use ae_js_bytecode::{
        BIN_ADD, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_MUL, BIN_SHL, BIN_SHR, BIN_SUB,
        ByteFunc, Constant, Op,
    };

    fn two_arg(op: u8) -> ByteFunc {
        ByteFunc {
            name: None,
            length: 2,
            ops: vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op,
                    left: 0,
                    right: 1,
                },
                Op::Return { src: 2 },
            ],
            registers: 3,
            strict: true,
            arrow: true,
            derived: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
        }
    }

    fn require_code(
        func: &ByteFunc,
        constants: &[Constant],
    ) -> Result<ae_codegen::CompiledCode, BaselineError> {
        match compile(func, constants)? {
            Baseline::Code(code) => Ok(code),
            Baseline::Deopt => Err(BaselineError::Bytecode(format!("deopt: {func:?}"))),
        }
    }

    fn run(code: &ae_codegen::CompiledCode, args: &[u64]) -> Result<u64, BaselineError> {
        let emulated = ae_codegen::emulate(code, args)?;
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(ae_codegen::execute(code, args)?, emulated);
        Ok(emulated)
    }

    fn emitted_value(source: &str) -> Result<u64, BaselineError> {
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                assert_eq!(code.arg_count(), 0, "{source}");
                assert_eq!(run(&code, &[])?, value, "{source}");
                Ok(value)
            }
            Outcome::Deoptimized { value } => {
                let program = bytecode(source)?;
                let func = entry(&program)?;
                Err(BaselineError::Bytecode(format!(
                    "{source} interpreted {value}; ops {:?}",
                    func.ops
                )))
            }
        }
    }

    #[test]
    fn emitted_add_of_20_and_22_is_42() -> Result<(), BaselineError> {
        let code = require_code(&two_arg(BIN_ADD), &[])?;
        let mut expected = Function::new(2)?;
        let sum = expected.binary(Opcode::Add, expected.arg(0)?, expected.arg(1)?)?;
        expected.set_return(sum)?;
        let expected = ae_codegen::compile(&expected, &CompileOptions::default())?;
        assert_eq!(code.bytes(), expected.bytes());
        assert_eq!(
            code.bytes(),
            &[0x00, 0x00, 0x01, 0x8B, 0xC0, 0x03, 0x5F, 0xD6]
        );
        assert_eq!(code.arg_count(), 2);
        assert_eq!(run(&code, &[20, 22])?, 42);
        Ok(())
    }

    #[test]
    fn script_constant_add_executes_emitted_code() -> Result<(), BaselineError> {
        let program = bytecode("20+22")?;
        let func = entry(&program)?;
        assert!(
            func.ops
                .iter()
                .any(|op| matches!(op, Op::Bin { op: BIN_ADD, .. }))
        );
        let code = require_code(func, &program.constants)?;
        let mut expected = Function::new(0)?;
        let left = expected.iconst(20)?;
        let right = expected.iconst(22)?;
        let sum = expected.binary(Opcode::Add, left, right)?;
        expected.set_return(sum)?;
        let expected = ae_codegen::compile(&expected, &CompileOptions::default())?;
        assert_eq!(code.bytes(), expected.bytes());
        match eval("20+22")? {
            Outcome::Emitted {
                value,
                code: published,
            } => {
                assert_eq!(value, 42);
                assert_eq!(published.bytes(), code.bytes());
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!("interpreted {value}")));
            }
        }
        Ok(())
    }

    #[test]
    fn emitted_integer_ops_match_codegen_and_run() -> Result<(), BaselineError> {
        let cases = [
            (BIN_SUB, Opcode::Sub, 50_u64, 8_u64, 42_u64),
            (BIN_MUL, Opcode::Mul, 6, 7, 42),
            (BIN_BIT_AND, Opcode::And, 0b1100, 0b1010, 0b1000),
            (BIN_BIT_OR, Opcode::Or, 0b1100, 0b1010, 0b1110),
            (BIN_BIT_XOR, Opcode::Xor, 0b1100, 0b1010, 0b0110),
            (BIN_SHL, Opcode::Shl, 3, 2, 12),
            (BIN_SHR, Opcode::Shr, 32, 3, 4),
        ];
        for (bin, opcode, left, right, expected) in cases {
            let code = require_code(&two_arg(bin), &[])?;
            let mut leaf = Function::new(2)?;
            let value = leaf.binary(opcode, leaf.arg(0)?, leaf.arg(1)?)?;
            leaf.set_return(value)?;
            let leaf = ae_codegen::compile(&leaf, &CompileOptions::default())?;
            assert_eq!(code.bytes(), leaf.bytes(), "{opcode:?}");
            assert_eq!(run(&code, &[left, right])?, expected, "{opcode:?}");
        }
        let sub = require_code(&two_arg(BIN_SUB), &[])?;
        assert_eq!(run(&sub, &[8, 30])?, (-22_i64).cast_unsigned());
        Ok(())
    }

    #[test]
    fn chained_add_mul_sub_executes() -> Result<(), BaselineError> {
        let func = ByteFunc {
            name: None,
            length: 2,
            ops: vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::LoadConst { dst: 3, idx: 0 },
                Op::Bin {
                    dst: 4,
                    op: BIN_MUL,
                    left: 2,
                    right: 3,
                },
                Op::LoadConst { dst: 5, idx: 1 },
                Op::Bin {
                    dst: 6,
                    op: BIN_SUB,
                    left: 4,
                    right: 5,
                },
                Op::Return { src: 6 },
            ],
            registers: 7,
            strict: true,
            arrow: true,
            derived: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
        };
        let constants = [Constant::Number(2.0), Constant::Number(4.0)];
        let code = require_code(&func, &constants)?;
        let mut expected = Function::new(2)?;
        let sum = expected.binary(Opcode::Add, expected.arg(0)?, expected.arg(1)?)?;
        let two = expected.iconst(2)?;
        let product = expected.binary(Opcode::Mul, sum, two)?;
        let four = expected.iconst(4)?;
        let value = expected.binary(Opcode::Sub, product, four)?;
        expected.set_return(value)?;
        let expected = ae_codegen::compile(&expected, &CompileOptions::default())?;
        assert_eq!(code.bytes(), expected.bytes());
        assert_eq!(run(&code, &[20, 22])?, 80);
        Ok(())
    }

    #[test]
    fn script_integer_chains_execute_emitted_code() -> Result<(), BaselineError> {
        let cases = [
            ("30-8", 22_u64),
            ("6*7", 42),
            ("(20 + 22) * 2 - 4", 80),
            ("1+2*3", 7),
            ("7&3", 3),
            ("5|2", 7),
            ("6^3", 5),
            ("1<<4", 16),
            ("32>>3", 4),
            ("(0-1)&7", 7),
        ];
        for (source, expected) in cases {
            assert_eq!(emitted_value(source)?, expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn unsupported_bytecode_deopts_to_the_interpreter() -> Result<(), BaselineError> {
        let cases = [
            ("'x'+1", "x1"),
            ("9007199254740991+2", "9007199254740992"),
            ("(9007199254740991+2)-2", "9007199254740990"),
            ("100000+100000", "200000"),
            ("1/2", "0.5"),
            ("1<<40", "256"),
            ("1<<31", "-2147483648"),
            ("2147483648&2147483648", "-2147483648"),
            ("(0-8)>>1", "-4"),
            ("8-30", "-22"),
            ("9223372036854775808&1", "0"),
            ("(0-1)>>>1", "2147483647"),
        ];
        for (source, expected) in cases {
            let program = bytecode(source)?;
            let func = entry(&program)?;
            assert!(
                matches!(compile(func, &program.constants)?, Baseline::Deopt),
                "{source} compiled"
            );
            match eval(source)? {
                Outcome::Deoptimized { value } => assert_eq!(value, expected, "{source}"),
                Outcome::Emitted { value, .. } => {
                    return Err(BaselineError::Bytecode(format!("{source} emitted {value}")));
                }
            }
        }
        Ok(())
    }
}
