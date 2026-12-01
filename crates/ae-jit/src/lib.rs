#![forbid(unsafe_code)]

//! Baseline JIT for one integer add.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline) and §4 (JIT W^X). A bytecode function that
//! adds two integers is lowered into [`ae_codegen`] SSA and emitted as arm64.
//! [`eval`] publishes that leaf with the existing W^X path. Every other function
//! deopts to the Tier 0 interpreter in [`ae_js_vm`].
//!
//! Not in this slice: DOMJIT, loop OSR, floats, value guards, Tier 2, Tier 3 JS
//! lowering, and deopt back into a live frame. A wide immediate that would need a
//! blinding key is refused and interpreted, so this crate never publishes an
//! unblinded constant.

use std::fmt;

use ae_codegen::{CodegenError, CompileOptions, Function, Opcode};
use ae_gc::GcConfig;
use ae_js_bytecode::{BIN_ADD, ByteFunc, Constant, Op, Program, compile_script};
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
    /// Arm64 for an integer add. Argument count is the leaf's `x0` upward count.
    Code(ae_codegen::CompiledCode),
    /// The function is not the integer-add leaf. The interpreter must run it.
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

/// Lowers `func` when it adds two integers and returns that sum.
///
/// Constants must be exact integers whose mathematical sum matches ECMAScript `+`.
/// Arguments are the `ae-codegen` integer ABI, with no value guard. Any other
/// opcode, a second add, or a wide immediate refuses with [`Baseline::Deopt`].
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

#[derive(Clone, Copy)]
enum Cell {
    Value(Operand),
    Sum,
}

#[derive(Clone, Copy)]
enum Operand {
    Imm(i64),
    Arg(u8),
}

struct Shape {
    cells: Vec<Option<Cell>>,
    sum: Option<(Operand, Operand)>,
    completion: bool,
    returned: bool,
}

fn lower(func: &ByteFunc, constants: &[Constant]) -> Option<Function> {
    let registers = usize::try_from(func.registers).ok()?;
    // This slice only publishes a straight-line add, so a large frame is not it.
    if registers > 32 {
        return None;
    }
    let mut shape = Shape {
        cells: vec![None; registers],
        sum: None,
        completion: false,
        returned: false,
    };
    for op in &func.ops {
        if shape.returned || !shape.record(op, constants) {
            return None;
        }
    }
    let (left, right) = shape.sum?;
    if !shape.returned {
        return None;
    }
    build(left, right)
}

impl Shape {
    fn record(&mut self, op: &Op, constants: &[Constant]) -> bool {
        match *op {
            Op::LoadConst { dst, idx } => self.load_const(dst, idx, constants),
            Op::LoadArg { dst, index } => self.load_arg(dst, index),
            Op::Bin {
                dst,
                op,
                left,
                right,
            } => self.add(dst, op, left, right),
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
        self.write(dst, Cell::Value(Operand::Imm(integer)))
    }

    fn load_arg(&mut self, dst: u32, index: u32) -> bool {
        let Ok(index) = u8::try_from(index) else {
            return false;
        };
        self.write(dst, Cell::Value(Operand::Arg(index)))
    }

    fn add(&mut self, dst: u32, op: u8, left: u32, right: u32) -> bool {
        if op != BIN_ADD || self.sum.is_some() {
            return false;
        }
        let Some(Cell::Value(lhs)) = self.read(left) else {
            return false;
        };
        let Some(Cell::Value(rhs)) = self.read(right) else {
            return false;
        };
        if let (Operand::Imm(left_imm), Operand::Imm(right_imm)) = (lhs, rhs)
            && js_sum(left_imm, right_imm).is_none()
        {
            return false;
        }
        self.sum = Some((lhs, rhs));
        self.write(dst, Cell::Sum)
    }

    fn set_completion(&mut self, src: u32) -> bool {
        if self.completion || !matches!(self.read(src), Some(Cell::Sum)) {
            return false;
        }
        self.completion = true;
        true
    }

    fn load_completion(&mut self, dst: u32) -> bool {
        if !self.completion {
            return false;
        }
        self.write(dst, Cell::Sum)
    }

    fn finish(&mut self, src: u32) -> bool {
        if !matches!(self.read(src), Some(Cell::Sum)) {
            return false;
        }
        self.returned = true;
        true
    }

    fn read(&self, reg: u32) -> Option<Cell> {
        let index = usize::try_from(reg).ok()?;
        self.cells.get(index).copied().flatten()
    }

    fn write(&mut self, reg: u32, cell: Cell) -> bool {
        let Some(index) = usize::try_from(reg).ok() else {
            return false;
        };
        let Some(slot) = self.cells.get_mut(index) else {
            return false;
        };
        *slot = Some(cell);
        true
    }
}

fn build(left: Operand, right: Operand) -> Option<Function> {
    let mut func = Function::new(arg_count(left, right)?).ok()?;
    let left = materialize(&mut func, left)?;
    let right = materialize(&mut func, right)?;
    let sum = func.binary(Opcode::Add, left, right).ok()?;
    func.set_return(sum).ok()?;
    Some(func)
}

fn arg_count(left: Operand, right: Operand) -> Option<u8> {
    let mut count = 0_u8;
    for operand in [left, right] {
        if let Operand::Arg(index) = operand {
            count = count.max(index.checked_add(1)?);
        }
    }
    Some(count)
}

fn materialize(func: &mut Function, operand: Operand) -> Option<ae_codegen::Value> {
    match operand {
        Operand::Imm(value) => func.iconst(value).ok(),
        Operand::Arg(index) => func.arg(index).ok(),
    }
}

fn js_sum(left: i64, right: i64) -> Option<i64> {
    let sum = i64_to_f64(left) + i64_to_f64(right);
    let narrow = exact_i64(sum)?;
    if i128::from(narrow) == i128::from(left) + i128::from(right) {
        Some(narrow)
    } else {
        None
    }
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
    use ae_js_bytecode::{BIN_ADD, ByteFunc, Constant, Op};

    fn two_arg_add() -> ByteFunc {
        ByteFunc {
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

    #[test]
    fn emitted_add_of_20_and_22_is_42() -> Result<(), BaselineError> {
        let code = require_code(&two_arg_add(), &[])?;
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
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert_eq!(ae_codegen::execute(&code, &[20, 22])?, 42);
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
    fn unsupported_bytecode_deopts_to_the_interpreter() -> Result<(), BaselineError> {
        let cases = [
            ("1+2*3", "7"),
            ("'x'+1", "x1"),
            ("9007199254740991+2", "9007199254740992"),
            ("100000+100000", "200000"),
        ];
        for (source, expected) in cases {
            let program = bytecode(source)?;
            let func = entry(&program)?;
            assert!(
                matches!(compile(func, &program.constants)?, Baseline::Deopt),
                "{source} compiled"
            );
            match eval(source)? {
                Outcome::Deoptimized { value } => assert_eq!(value, expected),
                Outcome::Emitted { value, .. } => {
                    return Err(BaselineError::Bytecode(format!("{source} emitted {value}")));
                }
            }
        }
        Ok(())
    }
}
