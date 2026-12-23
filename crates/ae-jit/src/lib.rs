#![forbid(unsafe_code)]

//! Baseline JIT for straight-line integer and binary64 arithmetic.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline) and §4 (JIT W^X). A bytecode function
//! whose result is a straight-line chain of exact integer add, subtract,
//! multiply, bitwise and/or/xor, or shift is lowered into [`ae_codegen`] SSA
//! and emitted as arm64. A straight-line chain of `f64` add, subtract, multiply,
//! division, remainder, and computed unary minus is emitted the same way.
//! Unary minus flips the IEEE-754 sign bit. Subtracting from zero does not:
//! `-(+0)` must be `-0`. Those operators publish `Infinity` and `NaN`.
//! Unary plus of a known number reuses that number, and any other unary plus deopts.
//! Computed bitwise not of a known integer complements it when that is the
//! JavaScript result, and any other bitwise not deopts.
//! Remainder follows `Number::remainder`. [`eval`]
//! publishes that leaf with the existing W^X path. The baseline `frem`
//! expansion is not exact for every operand pair, so codegen proves the pair;
//! a pair it cannot reproduce is a counted deopt, never a wrong value. On the
//! cusp of a quotient (`1e308 % 3`, `9223372036854775807 % 255`, `1 % 1e-6`)
//! the interpreter runs instead.
//! Every other function deopts to the Tier 0 interpreter in [`ae_js_vm`].
//!
//! An operation on known integers is compiled only when its ECMAScript number
//! result is an exact `i64` equal to the mathematical integer operation. Shifts
//! use the codegen mask (six bits) only when that result is the JavaScript
//! result. Unsigned right shift lowers to the existing logical shift when both
//! operands are known integers and the six-bit result equals the JavaScript
//! five-bit `ToUint32` result. Otherwise it deopts, and there is no new opcode.
//! A wide integer immediate (more than one non-zero 16-bit move-wide lane)
//! is materialized by `ae-codegen` as a `movz`/`movk` sequence, blinded with
//! a fresh non-zero key from [`ae_codegen::random_blinding_key`], so this
//! crate never publishes an unblinded wide constant. Each float compile
//! blinds multi-lane `f64` bit patterns the same way. Integer leaves start
//! with a zero key and recompile once with a fresh key when codegen reports
//! a wide immediate, including one produced by folding or reassociation.
//!
//! [`loop_osr`] implements the Tier 1 and Tier 3 loop edges: the interpreter counts
//! backedges and enters a compiled loop body with the frame's current locals;
//! the header branch stays in the interpreter.
//!
//! [`region`] is the guarded region entry: the longest supported suffix of a
//! function, with live-in registers and own data properties guarded as int32,
//! a safepoint snapshot at every guard, and a Tier 0 resume that rebuilds the
//! interpreter frame at the protected bytecode `pc`. Guarded regions are sound
//! for arbitrary script values: int32 is the only runtime integer the leaf
//! accepts, and every runtime-dependent integer node carries a checked range so
//! an `i64` result can never wrap and an intermediate that is not its own
//! `f64` value is never chained into another operation. [`compile`] keeps its
//! documented raw-integer ABI for hosts that already hold safe values.
//!
//! A guarded region also plans forward conditional branches. A diamond, a
//! one-armed `if`, and an early `Return` are if-converted: both arms are planned
//! from the same entry state and every register whose value differs at the join
//! becomes a branchless select over the branch predicate. A comparison lowers to
//! an internal `0`/`1`. Arithmetic consumes its numeric value. A guarded leaf
//! returning the comparison carries a Boolean result tag into the VM so the
//! JavaScript type survives a return or a property write. Every guard a
//! branch makes control-dependent is anchored at the region's first instruction
//! with an empty safepoint, so a failing guard replays the whole region in
//! Tier 0. A branch region never commits a deferred store: a write is
//! control-dependent, so only the straight-line planner publishes one.
//!
//! `safepoint` is the GC half of a compiled frame: a stack map per safepoint
//! and one persistent root per live tagged slot, so a moving collection sees
//! every tagged value a compiled or OSR frame holds and rewrites it in place.
//! The root set is the heap's own root table (one `Root<GcField<()>>` per live
//! slot), not a second list for the collector to scan.
//! Property guards are inline caches: the first access at a site records the
//! receiver's shape and the property's slot, later accesses with a cached shape
//! read that slot without searching the property list, and a third distinct
//! shape is a typed [`BailoutReason::MegamorphicProperty`] deopt. A region may
//! also replace a trailing `SetProp; Return`: the write is deferred until every
//! guard passed and the leaf produced the value, so a deopt re-executes the
//! whole region in Tier 0 with nothing to undo. A prototype-only property, an
//! accessor, a read-only store target, and a receiver that is not a plain
//! object all bail out typed: nothing is ever substituted for the own property
//! the script asked for.
//!
//! The `inline` module is the frame-elision entry: an ordinary `Call` through a
//! register whose callee is statically a small arrow leaf is replaced by one
//! leaf call. The region starts at the call's `ArgMark`, so the argument
//! expressions, the callee's parameter bindings, and its straight-line body
//! are one leaf; the callee's interpreter frame is never pushed. A guard that
//! fails resumes Tier 0 at the `ArgMark`, which re-evaluates the arguments and
//! pushes the callee frame exactly once. See `inline`'s module docs for the
//! exact subset and for what is deliberately left to Tier 0.
//!
//! Not in this slice: DOMJIT, Tier 2, Tier 3 JS lowering, deopt of a frame
//! that has no routine, and inlining of a callee that observes its environment
//! (`arguments`, `this`, a closure, `eval`) or calls again. Loop OSR and the
//! guarded region share one interpreter entry gate (`jit_try_enter`), so both
//! tiers are chosen by the same driver.

use std::fmt;

mod inline;
mod loop_osr;
mod region;
mod safepoint;
mod script_tier;
pub mod tier3;

#[cfg(test)]
mod cache_tests;

pub use loop_osr::{NumericLoopCompiler, PeakLoopCompiler};
pub use region::UnsupportedReason;
pub use safepoint::{
    CompiledFrame, DeoptFrame, LiveRoot, Publication, SafepointError, SafepointTable, StackMap,
};
pub use script_tier::{ScriptTier, configure_script_tier, eval_script, host_can_publish_native};

use ae_codegen::{
    CodegenError, CompileOptions, Function, Opcode, Value, number_remainder, random_blinding_key,
};
use ae_gc::GcConfig;
use ae_js_bytecode::{
    BIN_ADD, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE, BIN_LT,
    BIN_LTE, BIN_MUL, BIN_NE, BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR,
    ByteFunc, Constant, Op, Program, UN_BITNOT, UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC,
    UN_PLUS, compile_script,
};
use ae_js_syntax::parse_script;
use ae_js_vm::jit::{Engine, Tier1Executor};

pub use ae_js_vm::jit::{
    Bailout, BailoutReason, PropertyCacheReport, PropertyCacheState, PropertySiteKind,
    RegionExecutionReport, Tier1Execution, Tier1Options,
};

/// Typed compile-time refusal for one bytecode function in a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionRefusal<R = UnsupportedReason> {
    /// Program-local bytecode function index.
    pub function: u32,
    /// Source-level function name (`None` for the top-level script or anonymous closures).
    pub function_name: Option<String>,
    /// Why this function had no compiled region at this tier.
    pub reason: R,
}
use ae_js_vm::{EvalOutcome, Realm, VmError};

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
    /// The function is outside the compiled subset, or a `frem` operand pair is
    /// not exactly representable. The interpreter must run it.
    Deopt,
}

/// How [`eval`] produced a script result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `value` is `x0` after the published leaf returned. Not an interpreter result.
    ///
    /// An exact integer, including an `f64` chain whose result is that integer,
    /// is the integer. Any other `f64` result, including `Infinity` and `NaN`,
    /// is the IEEE-754 bit pattern.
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

/// Lowers `func` when it is a straight-line exact integer or `f64` computation.
///
/// Constants that are exact integers stay on the integer opcodes. Each add,
/// subtract, multiply, bitwise and/or/xor, or shift on known integers is compiled
/// only when the ECMAScript result is an exact `i64` equal to the mathematical
/// operation. Shifts follow the codegen count mask (six bits) only when that
/// matches JavaScript. Unsigned right shift lowers to the existing logical shift
/// when both operands are known integers and the six-bit result equals the
/// JavaScript five-bit `ToUint32` result. Otherwise it deopts, and there is no
/// new opcode. Numbers that are not that integer case lower to `fadd`,
/// `fsub`, and `fmul`, including a non-finite result (`Infinity` or `NaN`).
/// Division lowers to `fdiv` for known numeric inputs, including a non-finite
/// result. Remainder lowers to `frem` for the same inputs only when codegen
/// proves the division expansion reproduces the exact remainder; an unproven
/// or inexact pair is a counted deopt, not a value. Computed unary minus
/// xors the sign bit of a known number. A constant minus stays folded, including
/// `-0` and the infinities. A runtime unary minus deopts. Unary plus of a known
/// number reuses that number, and any other unary plus deopts. Computed bitwise
/// not xors a known integer with all ones only when that 64-bit complement is the
/// JavaScript `ToInt32` result; any other bitwise not deopts. `FCVTZS` is used
/// only when the `f64` result is an exact `i64`. Arguments are the `ae-codegen`
/// integer ABI and are not value-guarded, so this entry point does not widen
/// them to binary64: [`tier1`] is the guarded path that does, from an exact int32.
/// Any other opcode refuses with [`Baseline::Deopt`].
///
/// # Errors
/// Returns [`BaselineError::Codegen`] when a leaf cannot read a blinding
/// key from [`random_blinding_key`], or when codegen rejects a leaf for a
/// reason other than a missing blinding key or an inexact `frem` pair. A
/// missing key on a leaf that started with a zero key is retried once with a
/// fresh key, not a deopt.
#[must_use = "a deopt must be interpreted"]
pub fn compile(func: &ByteFunc, constants: &[Constant]) -> Result<Baseline, BaselineError> {
    let Some(leaf) = lower(func, constants) else {
        return Ok(Baseline::Deopt);
    };
    let options = if leaf.blinded {
        CompileOptions {
            blinding_key: random_blinding_key()?,
        }
    } else {
        CompileOptions::default()
    };
    match ae_codegen::compile(&leaf.func, &options) {
        Ok(code) => Ok(Baseline::Code(code)),
        // A remainder pair the `fdiv`/`frintz`/`fmul`/`fsub` expansion cannot
        // reproduce exactly is a typed deopt, not an error and never a
        // published value. The caller counts it and interprets the leaf.
        Err(CodegenError::InexactRemainder { .. }) => Ok(Baseline::Deopt),
        Err(CodegenError::BlindingKeyRequired) => {
            // A wide integer immediate, possibly folded or reassociated from
            // narrow operands in codegen. Recompile with a fresh key so it is
            // materialized blinded (`movz`/`movk` of the blinded value xor the
            // key), never as a plain recognizable constant.
            let options = CompileOptions {
                blinding_key: random_blinding_key()?,
            };
            match ae_codegen::compile(&leaf.func, &options) {
                Ok(code) => Ok(Baseline::Code(code)),
                Err(CodegenError::InexactRemainder { .. }) => Ok(Baseline::Deopt),
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// Publishes a lowered leaf for a guarded region.
///
/// The region caller treats an error as a typed deopt: [`region::compile`]
/// converts an inexact remainder into [`UnsupportedReason::InexactRemainder`],
/// so a value is never published for a pair the expansion cannot reproduce.
pub(crate) fn publish(leaf: &Leaf) -> Result<ae_codegen::CompiledCode, BaselineError> {
    let options = if leaf.blinded {
        CompileOptions {
            blinding_key: random_blinding_key()?,
        }
    } else {
        CompileOptions::default()
    };
    match ae_codegen::compile(&leaf.func, &options) {
        Ok(code) => Ok(code),
        Err(CodegenError::BlindingKeyRequired) => {
            let options = CompileOptions {
                blinding_key: random_blinding_key()?,
            };
            ae_codegen::compile(&leaf.func, &options).map_err(Into::into)
        }
        Err(error) => Err(error.into()),
    }
}

/// A published whole-entry baseline leaf and the value it returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedLeaf {
    /// `x0` after the published leaf returned. Same encoding as [`Outcome::Emitted::value`].
    pub value: u64,
    /// Bytes that were published.
    pub code: ae_codegen::CompiledCode,
}

/// Tries to publish the whole entry script on the baseline, never interpreting.
///
/// `Ok(Some(leaf))` is exactly the condition under which [`eval`] returns
/// [`Outcome::Emitted`]: the entry bytecode function lowered to a single
/// straight-line leaf with no arguments, codegen accepted it, and
/// [`ae_codegen::execute`] returned. Everything [`eval`] would report as
/// [`Outcome::Deoptimized`] — including an entry leaf that needs arguments this
/// entry point cannot supply — is `Ok(None)`.
///
/// The interpreter is never constructed, so this is the cheap classification a
/// conformance harness needs: a declined leaf costs one parse and one bytecode
/// compile, not a Tier 0 execution. [`Baseline::Deopt`] is reported as a state,
/// never as an error.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, publish, or execute failure.
/// [`BaselineError::Interpreter`] cannot happen here.
pub fn emit(source: &str) -> Result<Option<EmittedLeaf>, BaselineError> {
    emit_with_strict(source, false)
}

/// Executes a whole-entry leaf under the requested strictness. Parsing with
/// inherited strictness applies strict early errors without introducing a
/// string-valued instruction before the numeric entry.
///
/// Spec: ECMA-262 §11.2.2 and §19.2.1.1.
///
/// # Errors
/// Returns the same parse, bytecode, or codegen errors as [`emit`].
pub fn emit_with_strict(source: &str, strict: bool) -> Result<Option<EmittedLeaf>, BaselineError> {
    let script = ae_js_syntax::parse_script_with_strict(source, strict)
        .map_err(|error| BaselineError::Syntax(error.to_string()))?;
    let program =
        compile_script(&script).map_err(|error| BaselineError::Bytecode(error.to_string()))?;
    let func = entry(&program)?;
    match compile(func, &program.constants)? {
        Baseline::Code(code) if code.arg_count() == 0 => {
            let value = ae_codegen::execute(&code, &[])?;
            Ok(Some(EmittedLeaf { value, code }))
        }
        Baseline::Code(_) | Baseline::Deopt => Ok(None),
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
    match emit(source)? {
        Some(leaf) => Ok(Outcome::Emitted {
            value: leaf.value,
            code: leaf.code,
        }),
        None => Ok(Outcome::Deoptimized {
            value: interpret(source)?,
        }),
    }
}

/// Publish on the first successful entry and reuse the immutable W^X
/// mapping across callbacks and string words. The mapping is published when
/// the region is installed, outside the script-execution timing window, so
/// page telemetry measures only the native leaf call itself.
struct InstalledLeaf {
    leaves: Result<ae_codegen::PublishedLeaves, String>,
}

fn install(code: &ae_codegen::CompiledCode) -> Box<dyn Tier1Executor> {
    let leaves = ae_codegen::PublishedLeaves::publish(std::slice::from_ref(code))
        .map_err(|error| error.to_string());
    Box::new(InstalledLeaf { leaves })
}

impl Tier1Executor for InstalledLeaf {
    fn execute(&mut self, args: &[u64]) -> Result<u64, String> {
        self.leaves
            .as_ref()
            .map_err(Clone::clone)?
            .execute_first(args)
            .map_err(|error| error.to_string())
    }

    fn engine(&self) -> Engine {
        if self.leaves.is_ok() {
            Engine::Machine
        } else {
            Engine::Emulated
        }
    }
}

/// A guarded baseline region and its machine code.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier1Program {
    plan: ae_js_vm::jit::Tier1Region,
    code: ae_codegen::CompiledCode,
}

impl Tier1Program {
    /// Plans and compiles the entry function's region.
    ///
    /// `Ok(None)` is a typed deopt; use [`tier1`] to read the exact reason.
    ///
    /// # Errors
    /// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
    pub fn compile(source: &str) -> Result<Option<Self>, BaselineError> {
        Ok(tier1(source)?.ok())
    }

    /// Plans and compiles function `function` of `source`, for hosts that
    /// enter a non-entry function (a callee's first instruction).
    ///
    /// # Errors
    /// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
    pub fn compile_function(source: &str, function: u32) -> Result<Option<Self>, BaselineError> {
        Ok(tier1_function(source, function)?.ok())
    }

    /// The region's guard plan.
    #[must_use]
    pub fn plan(&self) -> &ae_js_vm::jit::Tier1Region {
        &self.plan
    }

    /// The region's published machine code.
    #[must_use]
    pub fn code(&self) -> &ae_codegen::CompiledCode {
        &self.code
    }

    /// Installs and runs this region in an already-prepared `realm`.
    ///
    /// The realm's globals (Test262 harness includes, host preludes) are
    /// visible to `source`, while only `source`'s entry function is planned.
    /// `completed > 0` means the compiled region actually ran; a bailout is
    /// reported in the execution, never as an error.
    ///
    /// # Errors
    /// Returns [`BaselineError`] for a host or interpreter failure.
    pub fn eval_in(
        self,
        realm: &mut Realm,
        source: &str,
        options: Tier1Options,
    ) -> Result<Tier1Execution, BaselineError> {
        realm
            .eval_tier1(source, &self.plan, install(&self.code), options)
            .map_err(BaselineError::Interpreter)
    }

    /// Evaluates once and reports native completions and bailouts even
    /// when the script subsequently throws. See [`Realm::eval_tier1_report`].
    #[must_use]
    pub fn eval_in_report(
        self,
        realm: &mut Realm,
        source: &str,
        options: Tier1Options,
    ) -> ae_js_vm::jit::Tier1Execution<Result<ae_js_vm::EvalOutcome, ae_js_vm::VmError>> {
        realm.eval_tier1_report(source, &self.plan, install(&self.code), options)
    }
}

impl Tier1Executor for Tier1Program {
    fn execute(&mut self, args: &[u64]) -> Result<u64, String> {
        ae_codegen::execute(&self.code, args).map_err(|error| error.to_string())
    }

    fn engine(&self) -> Engine {
        Engine::Machine
    }
}

/// Plans the best guarded region anywhere in `source`.
///
/// The entry function is tried first (the common hot path); every other linked
/// function is then tried in bytecode order. This lets a case whose entry body
/// only calls harness functions still contribute a compiled helper region, and
/// the returned program's region targets that function. A case whose functions
/// all refuse reports the entry function's typed refusal.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier2(source: &str) -> Result<Result<Tier1Program, UnsupportedReason>, BaselineError> {
    let program = bytecode(source)?;
    let count = u32::try_from(program.functions.len()).unwrap_or(u32::MAX);
    let mut refusal = None;
    for function in 0..count {
        match plan_function(&program, function) {
            Ok(Ok(program)) => return Ok(Ok(program)),
            Ok(Err(reason)) => {
                refusal.get_or_insert(reason);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Err(refusal.unwrap_or(UnsupportedReason::NoRegion)))
}

/// Plans every eligible Tier 2 region across all linked functions in `source`.
///
/// Dormant helpers never shadow active callbacks, and non-entry functions with
/// an early guarded prefix also receive a trailing baseline-return fallback
/// when its `start_pc` sits after the primary region's entry.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
#[allow(clippy::too_many_lines)]
pub fn tier2_regions(
    source: &str,
) -> Result<(Vec<Tier1Program>, Vec<FunctionRefusal>), BaselineError> {
    const MAX_REGIONS_PER_FUNCTION: usize = 24;
    let program = bytecode(source)?;
    let mut programs = Vec::new();
    let mut refusals = Vec::new();
    for (index, func) in program.functions.iter().enumerate() {
        let function = u32::try_from(index)
            .map_err(|_| BaselineError::Bytecode("function index overflows".to_owned()))?;
        let planned = if function == program.main {
            plan_function(&program, function)?
        } else {
            plan_tier2_helper(&program, function)?
        };
        let mut func_spans: Vec<(u32, u32)> = Vec::new();
        let mut func_starts: Vec<u32> = Vec::new();
        let mut primary_reaches_return = false;
        match planned {
            Ok(primary) => {
                // An `Undefined` or pure-literal primary is an epilogue leaf: it
                // reaches a `Return` syntactically but must not suppress earlier
                // regions below that actually compute values.
                primary_reaches_return = function != program.main
                    && region::plan_has_compute_op_or_store(func, &primary.plan)
                    && usize::try_from(primary.plan.return_pc)
                        .ok()
                        .and_then(|pc| func.ops.get(pc))
                        .is_some_and(|op| {
                            matches!(op, Op::Return { src } if *src == primary.plan.return_register)
                        });
                func_spans.push((primary.plan.start_pc, primary.plan.return_pc));
                func_starts.push(primary.plan.start_pc);
                programs.push(primary);
            }
            Err(reason) => {
                let mut installed_fallback = false;
                if function != program.main {
                    for fallback in region::baseline_returns_all(function, func, &program.constants)
                    {
                        if func_starts.contains(&fallback.region.start_pc) {
                            continue;
                        }
                        if let Ok(code) = region::compile(&fallback) {
                            func_spans.push((fallback.region.start_pc, fallback.region.return_pc));
                            func_starts.push(fallback.region.start_pc);
                            programs.push(Tier1Program {
                                plan: fallback.region,
                                code,
                            });
                            installed_fallback = true;
                            primary_reaches_return = true;
                        }
                    }
                    if !installed_fallback {
                        for fallback in
                            region::helper_literal_returns_all(function, func, &program.constants)
                        {
                            if func_starts.contains(&fallback.region.start_pc) {
                                continue;
                            }
                            if let Ok(code) = region::compile(&fallback) {
                                func_spans
                                    .push((fallback.region.start_pc, fallback.region.return_pc));
                                func_starts.push(fallback.region.start_pc);
                                programs.push(Tier1Program {
                                    plan: fallback.region,
                                    code,
                                });
                                installed_fallback = true;
                            }
                        }
                    }
                }
                if !installed_fallback {
                    refusals.push(FunctionRefusal {
                        function,
                        function_name: func.name.clone(),
                        reason,
                    });
                    continue;
                }
            }
        }
        if !primary_reaches_return {
            for extra in inline::plan_all_for(
                function,
                func,
                &program.functions,
                &program.constants,
                region::Goal::AnyResume,
            )
            .into_iter()
            .chain(region::plan_additional_for(
                function,
                func,
                &program.constants,
                &func_spans,
            )) {
                if func_starts.len() >= MAX_REGIONS_PER_FUNCTION {
                    break;
                }
                let start = extra.region.start_pc;
                let end = extra.region.return_pc;
                if func_starts.contains(&start)
                    || func_spans.iter().any(|&(s, e)| start < e && end > s)
                {
                    continue;
                }
                if let Ok(code) = region::compile(&extra) {
                    func_spans.push((start, end));
                    func_starts.push(start);
                    programs.push(Tier1Program {
                        plan: extra.region,
                        code,
                    });
                }
            }
        }
        if function != program.main {
            for fallback in
                region::suffix_branch_fallbacks(function, func, &program.constants, &func_spans)
                    .into_iter()
                    .chain(region::baseline_returns_all(
                        function,
                        func,
                        &program.constants,
                    ))
            {
                if func_starts.contains(&fallback.region.start_pc) {
                    continue;
                }
                if let Ok(code) = region::compile(&fallback) {
                    func_spans.push((fallback.region.start_pc, fallback.region.return_pc));
                    func_starts.push(fallback.region.start_pc);
                    programs.push(Tier1Program {
                        plan: fallback.region,
                        code,
                    });
                }
            }
            for fallback in region::helper_literal_returns_all(function, func, &program.constants) {
                let start = fallback.region.start_pc;
                let end = fallback.region.return_pc;
                let spans_overlap = fallback.region.guards.is_empty()
                    && func_spans.iter().any(|&(s, e)| start < e && end > s);
                if func_starts.contains(&start) || spans_overlap {
                    continue;
                }
                if let Ok(code) = region::compile(&fallback) {
                    func_spans.push((start, end));
                    func_starts.push(start);
                    programs.push(Tier1Program {
                        plan: fallback.region,
                        code,
                    });
                }
            }
        }
    }
    Ok((programs, refusals))
}

/// Plans the region of `source`'s entry function.
///
/// A call site the frame-elision planner can replace is preferred; otherwise
/// this is the longest straight-line suffix. `Ok(Err(reason))` is a typed
/// deopt: the function is outside the baseline subset and Tier 0 must run it. A
/// reason is never approximated away.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier1(source: &str) -> Result<Result<Tier1Program, UnsupportedReason>, BaselineError> {
    let program = bytecode(source)?;
    plan_function(&program, program.main)
}

/// Finds the first baseline arithmetic or strict comparison return template in a linked function.
///
/// Unlike a whole-entry leaf, this template executes in a real VM frame.
/// All calls, binding and property reads, and branch decisions stay in the
/// interpreter. The leaf guards the live registers at a single unary or
/// binary instruction immediately feeding `Return`. Install it with
/// [`Tier1Program::eval_in_report`] to observe actual completed entries,
/// including calls made by built-ins. `None` leaves the script to Tier 0.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier1_return(source: &str) -> Result<Option<Tier1Program>, BaselineError> {
    let program = bytecode(source)?;
    for (index, func) in program.functions.iter().enumerate() {
        let function = u32::try_from(index)
            .map_err(|_| BaselineError::Bytecode("function index overflows".to_owned()))?;
        if function != program.main
            && let Some(plan) = region::baseline_return(function, func, &program.constants)
        {
            let code = publish(&plan.leaf)?;
            return Ok(Some(Tier1Program {
                plan: plan.region,
                code,
            }));
        }
    }
    Ok(None)
}

/// Plans baseline return templates across all non-entry functions in `source`.
///
/// Every compiled helper template is returned so unused helpers cannot shadow
/// callbacks invoked later in the script.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier1_returns(
    source: &str,
) -> Result<(Vec<Tier1Program>, Vec<FunctionRefusal>), BaselineError> {
    let program = bytecode(source)?;
    let mut programs = Vec::new();
    let mut refusals = Vec::new();
    for (index, func) in program.functions.iter().enumerate() {
        let function = u32::try_from(index)
            .map_err(|_| BaselineError::Bytecode("function index overflows".to_owned()))?;
        if function == program.main {
            continue;
        }
        let templates = region::baseline_returns_all(function, func, &program.constants);
        if templates.is_empty() {
            let reason = region::plan_for(
                function,
                func,
                &program.constants,
                region::Goal::FunctionReturn,
            )
            .err()
            .unwrap_or(UnsupportedReason::NoRegion);
            refusals.push(FunctionRefusal {
                function,
                function_name: func.name.clone(),
                reason,
            });
        } else {
            for plan in templates {
                let code = publish(&plan.leaf)?;
                programs.push(Tier1Program {
                    plan: plan.region,
                    code,
                });
            }
        }
    }
    Ok((programs, refusals))
}

/// Installs and evaluates a set of [`Tier1Program`] regions simultaneously,
/// retaining per-region telemetry across normal or abrupt completion.
#[must_use]
pub fn eval_tier1_programs_report(
    programs: Vec<Tier1Program>,
    realm: &mut Realm,
    source: &str,
    options: Tier1Options,
) -> Tier1Execution<Result<EvalOutcome, VmError>> {
    let installed = programs
        .into_iter()
        .map(|program| (program.plan, install(&program.code)))
        .collect();
    realm.eval_tier1_regions_report(source, installed, options)
}

/// Plans the region of function `function` in `source`.
///
/// This is how a callee's first instruction becomes a Tier 1 entry: the plan
/// indexes the compiled script, and the runtime enters it on the frame that
/// executes that function, at any call depth. A frame-elision region is
/// installed for the function that contains the call, not for the callee.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier1_function(
    source: &str,
    function: u32,
) -> Result<Result<Tier1Program, UnsupportedReason>, BaselineError> {
    let program = bytecode(source)?;
    plan_function(&program, function)
}

fn plan_tier2_helper(
    program: &Program,
    function: u32,
) -> Result<Result<Tier1Program, UnsupportedReason>, BaselineError> {
    let Some(func) = usize::try_from(function)
        .ok()
        .and_then(|index| program.functions.get(index))
    else {
        return Err(BaselineError::Bytecode(format!(
            "program has no function {function}"
        )));
    };
    let planned = match inline::plan(function, func, &program.functions, &program.constants) {
        Ok(plan) => Ok(plan),
        Err(call) => match region::plan_for(
            function,
            func,
            &program.constants,
            region::Goal::FunctionReturn,
        ) {
            Ok(plan) => Ok(plan),
            Err(_) => match region::plan(function, func, &program.constants) {
                Ok(plan) => Ok(plan),
                Err(suffix) => Err(call.reason().unwrap_or(suffix)),
            },
        },
    };
    let plan = match planned {
        Ok(plan) => plan,
        Err(reason) => return Ok(Err(reason)),
    };
    let code = match region::compile(&plan) {
        Ok(code) => code,
        Err(reason) => return Ok(Err(reason)),
    };
    Ok(Ok(Tier1Program {
        plan: plan.region,
        code,
    }))
}

fn plan_function(
    program: &Program,
    function: u32,
) -> Result<Result<Tier1Program, UnsupportedReason>, BaselineError> {
    let Some(func) = usize::try_from(function)
        .ok()
        .and_then(|index| program.functions.get(index))
    else {
        return Err(BaselineError::Bytecode(format!(
            "program has no function {function}"
        )));
    };
    // A call site the frame-elision planner replaces is the more valuable
    // region (a whole interpreter frame instead of a few arithmetic ops), so it
    // is tried first. A call it refuses is reported as the typed reason only
    // when no straight-line suffix of the same function plans.
    let planned = match inline::plan(function, func, &program.functions, &program.constants) {
        Ok(plan) => Ok(plan),
        Err(call) => match region::plan(function, func, &program.constants) {
            Ok(plan) => Ok(plan),
            Err(suffix) => Err(call.reason().unwrap_or(suffix)),
        },
    };
    let plan = match planned {
        Ok(plan) => plan,
        Err(reason) => return Ok(Err(reason)),
    };
    let code = match region::compile(&plan) {
        Ok(code) => code,
        Err(reason) => return Ok(Err(reason)),
    };
    Ok(Ok(Tier1Program {
        plan: plan.region,
        code,
    }))
}

/// How a [`run`] produced its completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier1Path {
    /// A guarded region or native loop body ran to completion at least once.
    Compiled,
    /// Tier 0 produced the completion without a native entry.
    Interpreted,
}

/// Result of [`run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Run {
    /// Completion, identical to [`Realm::eval`] for the same source.
    pub outcome: EvalOutcome,
    /// Whether a guarded region or native loop body ran.
    pub path: Tier1Path,
    /// Loop activity, independent of successful guarded region entries.
    pub osr: ae_js_vm::jit::OsrReport,
    /// Every deopt observed, in order.
    pub bailouts: Vec<Bailout>,
    /// Region entries that ran to completion.
    pub completed: u32,
    /// Per property site of the region, in plan order: what its inline cache
    /// observed. A site that resolved one receiver layout is
    /// [`PropertyCacheState::Monomorphic`], two is
    /// [`PropertyCacheState::Polymorphic`], and a third layout is
    /// [`PropertyCacheState::Megamorphic`] and deopts with
    /// [`BailoutReason::MegamorphicProperty`].
    pub property_caches: Vec<PropertyCacheReport>,
    /// Peak interpreter frame depth while the region was installed. A
    /// frame-elision region leaves this at the caller's depth for every elided
    /// call; Tier 0 pushing a callee frame after a bailout raises it by one.
    pub max_frames: u32,
    /// Why the entry function has no region, when it has none.
    pub unsupported: Option<UnsupportedReason>,
}

/// Evaluates `source` through the guarded baseline and Tier 0.
///
/// A guard failure rebuilds the entry frame from the safepoint snapshot and
/// resumes the interpreter at the protected bytecode `pc`; the completion is
/// exactly [`Realm::eval`]'s for the same source. `options` is the deopt
/// policy (attempt limit and forced-deopt test lever).
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, publish, host, or
/// interpreter failure. A bailout is reported in [`Tier1Run::bailouts`], never
/// as an error.
pub fn run(source: &str, options: Tier1Options) -> Result<Tier1Run, BaselineError> {
    execute(source, tier1(source)?, options)
}

/// Evaluates `source` entering function `function`'s guarded region.
///
/// The region is entered on the frame that runs `function`, so a callee's
/// entry guard can fail before its first instruction. [`run`] targets the
/// script entry function.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, publish, host, or
/// interpreter failure. A bailout is reported in [`Tier1Run::bailouts`].
pub fn run_function(
    source: &str,
    function: u32,
    options: Tier1Options,
) -> Result<Tier1Run, BaselineError> {
    execute(source, tier1_function(source, function)?, options)
}

fn execute(
    source: &str,
    planned: Result<Tier1Program, UnsupportedReason>,
    options: Tier1Options,
) -> Result<Tier1Run, BaselineError> {
    let mut realm = Realm::with_config(interpreter_cage()).map_err(BaselineError::Interpreter)?;
    match planned {
        Ok(program) => {
            let execution = program.eval_in(&mut realm, source, options)?;
            Ok(Tier1Run {
                osr: realm.take_osr_report(),
                outcome: execution.outcome,
                path: if execution.completed > 0 {
                    Tier1Path::Compiled
                } else {
                    Tier1Path::Interpreted
                },
                bailouts: execution.bailouts,
                completed: execution.completed,
                property_caches: execution.property_caches,
                max_frames: execution.max_frames,
                unsupported: None,
            })
        }
        Err(reason) => {
            let outcome = realm.eval(source).map_err(BaselineError::Interpreter)?;
            Ok(Tier1Run {
                osr: realm.take_osr_report(),
                outcome,
                path: Tier1Path::Interpreted,
                bailouts: Vec::new(),
                completed: 0,
                property_caches: Vec::new(),
                max_frames: 0,
                unsupported: Some(reason),
            })
        }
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
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

/// A register holding a known number, an integer argument, or a compiled op.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sym {
    /// Exact integer. Not an `f64` bit pattern.
    Imm(i64),
    /// Boolean literal. Strict equality distinguishes it from integer 0/1.
    Bool(bool),
    /// `f64` that is not an exact `i64`, including `Infinity`, `NaN`, and `-0`.
    /// The payload is IEEE-754 bits, or a signed integer copy of them.
    Num(u64),
    Arg(u8),
    /// Index into [`Shape::nodes`].
    Bin(u32),
    /// A register that holds no number on at least one control-flow path (an
    /// unassigned local after a one-sided branch). Consuming it refuses the
    /// region; it is never materialized.
    Undef,
    /// The JavaScript value `undefined`, loaded by `LoadUndef` or copied by a
    /// `Move` from such a register. This is a real language value with
    /// [`Fact::Undefined`] knowledge, unlike the [`Sym::Undef`] sentinel above,
    /// which marks an unused operand and carries no value at all.
    JsUndef,
}

/// Compile-time knowledge of a symbol.
#[derive(Clone, Copy)]
enum Fact {
    Int(i64),
    /// IEEE-754 bits, including `Infinity` and `NaN`. Not an exact `i64`.
    Num(u64),
    /// JavaScript boolean. `Some` when the value is known.
    ///
    /// The register copy is `0` or `1`, which is exactly the `ToNumber` result,
    /// so a boolean feeds arithmetic without an extra conversion. A leaf
    /// returning it uses the guarded ABI's Boolean result tag.
    Bool(Option<bool>),
    /// Argument, or an op that depends on one. Integer ABI, no value guard.
    /// In a guarded region the argument is an exact int32 ([`Shape::guarded`]).
    Runtime,
    /// Runtime binary64 whose bits are not known at compile time.
    Float,
    /// The JavaScript value `undefined`. It has no integer or binary64
    /// representation in the leaf: only strict/loose equality against a
    /// guard-domain operand (whose result is a known constant) and a
    /// `Move`/return provenance, which publishes
    /// [`ae_js_vm::jit::LeafResult::Undefined`], may consume it. Arithmetic
    /// and every other fold is refused so Tier 0 computes it.
    Undefined,
}

#[derive(Clone, Copy)]
enum Arith {
    Int(Opcode),
    Float(FloatOp),
    /// Sign-bit flip of a computed `f64` in `left`. `right` is not an operand.
    Neg,
    /// Bitwise complement of a computed integer in `left`. `right` is not an operand.
    BitNot,
    /// Relational or equality comparison of two int32s, or equality of
    /// two tagged UTF-16 words. The result is `0` or `1` in an integer register.
    Compare(CmpOp),
    /// `ToNumber` of a boolean. The value already is `0` or `1`; this node only
    /// turns the static type from boolean into number so it may be published.
    ToNumber,
    /// Branchless choice: `left` is the predicate, `right` the taken arm, and
    /// [`Node::third`] the predicate-false arm. The join of an if-converted
    /// branch uses one per register whose value differs between the arms.
    Select,
}

#[derive(Clone, Copy)]
enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

/// A JavaScript comparison whose operands are both numbers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `===` (and `==`, which agrees for two numbers)
    Eq,
    /// `!==` (and `!=`, which agrees for two numbers)
    Ne,
}

impl CmpOp {
    /// Exact ECMAScript result for two number operands, as `ToBoolean` needs it.
    ///
    /// `NaN` compares false against everything, `+0` equals `-0`, and every
    /// other binary64 value orders by its real value. Rust's `f64` comparisons
    /// are IEEE-754, which is exactly the language rule here, so the strict
    /// equality lint is deliberately allowed.
    #[allow(clippy::float_cmp)]
    fn apply(self, left: f64, right: f64) -> bool {
        match self {
            Self::Lt => left < right,
            Self::Le => left <= right,
            Self::Gt => left > right,
            Self::Ge => left >= right,
            Self::Eq => left == right,
            Self::Ne => left != right,
        }
    }
}

struct Node {
    op: Arith,
    left: Sym,
    right: Sym,
    /// Third operand of [`Arith::Select`] (the predicate-false arm). Every
    /// other operator stores [`Sym::Undef`] here.
    third: Sym,
    fact: Fact,
    /// Conservative `[min, max]` of a runtime-dependent integer node in a
    /// *guarded* region, or `None` when the whole-entry path does not track
    /// ranges. The range is what keeps I2L arithmetic from wrapping: a node is
    /// only planned when its exact mathematical result fits an `i64`, so the
    /// leaf's integer equals the value JavaScript rounds.
    range: Option<(i64, i64)>,
}

#[derive(Debug)]
pub(crate) struct Leaf {
    pub(crate) func: Function,
    /// The leaf contains an `f64` operator or a bitwise not, so wide bit
    /// patterns may be blinded.
    pub(crate) blinded: bool,
}

pub(crate) struct Shape {
    cells: Vec<Option<Sym>>,
    nodes: Vec<Node>,
    completion: Option<Sym>,
    returned: Option<Sym>,
    /// Largest register index that can belong to this opcode stream.
    op_count: usize,
    /// Region mode: `GetProp` pcs whose value is a guard argument.
    property_reads: Vec<(usize, u32)>,
    /// Region mode: `LoadArg` pcs whose value is a guard argument.
    argument_reads: Vec<(usize, u32)>,
    /// Region mode: runtime operands are int32-guarded and every integer node
    /// must have a checked range. The whole-entry path passes `false` and keeps
    /// the documented raw-integer ABI.
    guarded: bool,
}

fn lower(func: &ByteFunc, constants: &[Constant]) -> Option<Leaf> {
    let mut shape = Shape {
        cells: Vec::new(),
        nodes: Vec::new(),
        completion: None,
        returned: None,
        op_count: func.ops.len(),
        property_reads: Vec::new(),
        argument_reads: Vec::new(),
        guarded: false,
    };
    for op in &func.ops {
        if shape.returned.is_some() || !shape.record(op, constants) {
            return None;
        }
    }
    let ret = shape.returned?;
    // The unguarded whole-entry ABI has no JavaScript result tag.
    if !matches!(ret, Sym::Bin(_)) || matches!(shape.known(ret), Some(Fact::Bool(_))) {
        return None;
    }
    shape.build(ret)
}

impl Shape {
    /// A lowering stream for a planned region. `cells` is already seeded with
    /// the guard arguments of live-in registers, so a runtime input is
    /// `Sym::Arg` and needs no `LoadArg` opcode.
    pub(crate) fn region(
        op_count: usize,
        cells: Vec<Option<Sym>>,
        property_reads: Vec<(usize, u32)>,
        argument_reads: Vec<(usize, u32)>,
    ) -> Self {
        Self {
            cells,
            nodes: Vec::new(),
            completion: None,
            returned: None,
            op_count,
            property_reads,
            argument_reads,
            guarded: true,
        }
    }

    /// Records one op of a planned region. A guarded `GetProp` or `LoadArg`
    /// writes the guard's leaf argument; everything else is the whole-entry
    /// lowering rule.
    pub(crate) fn record_region(&mut self, pc: usize, op: &Op, constants: &[Constant]) -> bool {
        match op {
            Op::GetProp { dst, .. } => {
                let Some((_, arg)) = self.property_reads.iter().find(|(read, _)| *read == pc)
                else {
                    return false;
                };
                let Ok(arg) = u8::try_from(*arg) else {
                    return false;
                };
                self.write(*dst, Sym::Arg(arg))
            }
            Op::LoadArg { dst, .. } => {
                let Some((_, arg)) = self.argument_reads.iter().find(|(read, _)| *read == pc)
                else {
                    return false;
                };
                let Ok(arg) = u8::try_from(*arg) else {
                    return false;
                };
                self.write(*dst, Sym::Arg(arg))
            }
            _ => self.record(op, constants),
        }
    }

    fn record(&mut self, op: &Op, constants: &[Constant]) -> bool {
        match *op {
            Op::Nop => true,
            Op::LoadConst { dst, idx } => self.load_const(dst, idx, constants),
            Op::LoadArg { dst, index } => self.load_arg(dst, index),
            Op::LoadBool { dst, value } => self.write(dst, Sym::Bool(value)),
            // Spec: ECMA-262 §7.2.15 (`IsStrictlyEqual`) and §7.2.14
            // (`IsLooselyEqual`). `LoadUndef` records the language value
            // `undefined` as [`Sym::JsUndef`]; [`Shape::binary`] folds only
            // equality against it, and the region planners refuse every
            // other consumption with a typed reason.
            Op::LoadUndef { dst } => self.write(dst, Sym::JsUndef),
            Op::Un {
                dst,
                op: UN_NOT,
                src,
            } => self.logical_not(dst, src),
            Op::Move { dst, src } => self.copy(dst, src),
            Op::Un { dst, op, src } => {
                self.plus(dst, op, src)
                    || self.step(dst, op, src)
                    || self.negate(dst, op, src)
                    || self.bit_not(dst, op, src)
            }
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

    pub(crate) fn load_const(&mut self, dst: u32, idx: u32, constants: &[Constant]) -> bool {
        let Some(index) = usize::try_from(idx).ok() else {
            return false;
        };
        let Some(Constant::Number(value)) = constants.get(index) else {
            return false;
        };
        // Every binary64 constant materializes, including `Infinity`, `-0`, and
        // `NaN`. The bits are the payload; a `NaN` payload is not observable in
        // the language (see the crate docs).
        self.write_number(dst, *value)
    }

    fn load_arg(&mut self, dst: u32, index: u32) -> bool {
        let Ok(index) = u8::try_from(index) else {
            return false;
        };
        self.write(dst, Sym::Arg(index))
    }

    pub(crate) fn copy(&mut self, dst: u32, src: u32) -> bool {
        let Some(sym) = self.read(src) else {
            return false;
        };
        self.write(dst, sym)
    }

    /// `ToNumber` of a value this shape already knows. The destination is that
    /// symbol, not a new node, except for a boolean: `ToNumber` maps it to the
    /// number `0`/`1` it already holds. A runtime value, or any other opcode,
    /// returns false.
    pub(crate) fn plus(&mut self, dst: u32, op: u8, src: u32) -> bool {
        if !matches!(op, UN_PLUS | UN_NUMERIC) {
            return false;
        }
        let Some(sym) = self.read(src) else {
            return false;
        };
        match self.known(sym) {
            // A number converts to itself; `Fact::Runtime` is already a number,
            // either an int32 guard in a region or the raw-integer ABI.
            Some(Fact::Int(_) | Fact::Num(_) | Fact::Float | Fact::Runtime) => self.write(dst, sym),
            Some(Fact::Bool(Some(value))) => self.write(dst, Sym::Imm(i64::from(value))),
            Some(Fact::Bool(None)) => self.push_node(
                dst,
                Node {
                    op: Arith::ToNumber,
                    left: sym,
                    right: sym,
                    third: Sym::Undef,
                    fact: Fact::Runtime,
                    range: Some((0, 1)),
                },
            ),
            // ToNumber(undefined) is NaN (ECMA-262 §7.1.4); v1 does not fold
            // arithmetic on `undefined`, so Tier 0 computes it.
            Some(Fact::Undefined) | None => false,
        }
    }

    /// Prefix/postfix step (`UN_INC` / `UN_DEC`) after `ToNumeric` (`UN_NUMERIC`).
    pub(crate) fn step(&mut self, dst: u32, op: u8, src: u32) -> bool {
        let (int_op, fp_op) = match op {
            UN_INC => (Opcode::Add, FloatOp::Add),
            UN_DEC => (Opcode::Sub, FloatOp::Sub),
            _ => return false,
        };
        let Some(lhs) = self.read(src) else {
            return false;
        };
        let Some(left_fact) = self.known(lhs) else {
            return false;
        };
        if matches!(left_fact, Fact::Undefined | Fact::Bool(_)) {
            return false;
        }
        if let Some(node) = self.integer_node(int_op, lhs, Sym::Imm(1), left_fact, Fact::Int(1)) {
            return self.push_node(dst, node);
        }
        if matches!(left_fact, Fact::Int(_) | Fact::Runtime) || !self.widenable(lhs, left_fact) {
            return false;
        }
        self.push_node(
            dst,
            float_node(fp_op, lhs, Sym::Imm(1), left_fact, Fact::Int(1)),
        )
    }

    /// Unary minus.
    ///
    /// A known constant folds (`-0` keeps its sign, `-(Infinity)` is
    /// `-Infinity`). A computed or guarded value flips the IEEE-754 sign bit of
    /// its binary64 form, because subtracting from zero is not negation:
    /// `-(+0)` must be `-0`. A runtime value is only convertible when it is an
    /// exact int32, which is the guarded region's argument contract.
    pub(crate) fn negate(&mut self, dst: u32, op: u8, src: u32) -> bool {
        if op != UN_MINUS {
            return false;
        }
        let Some(sym) = self.read(src) else {
            return false;
        };
        let Some(fact) = self.known(sym) else {
            return false;
        };
        match sym {
            Sym::Imm(_) | Sym::Bool(_) | Sym::Num(_) => {
                let Some(value) = const_f64(sym) else {
                    return false;
                };
                self.write_number(dst, -value)
            }
            Sym::Undef | Sym::JsUndef => false,
            Sym::Arg(_) | Sym::Bin(_) => {
                if matches!(fact, Fact::Runtime) && !self.int32_exact(sym) {
                    return false;
                }
                let fact = negated_fact(fact);
                self.push_node(
                    dst,
                    Node {
                        op: Arith::Neg,
                        left: sym,
                        right: sym,
                        third: Sym::Undef,
                        fact,
                        range: None,
                    },
                )
            }
        }
    }

    /// Complement of a number. JavaScript complements `ToInt32`, so a wider
    /// integer or a binary64 value deopts: `~(2 ** 31)` is not the 64-bit
    /// complement. An exact int32 keeps the identity `!ToInt32(x) == !x`.
    pub(crate) fn bit_not(&mut self, dst: u32, op: u8, src: u32) -> bool {
        if op != UN_BITNOT {
            return false;
        }
        let Some(sym) = self.read(src) else {
            return false;
        };
        // A bare constant is not published: `~42` stays interpreted, and a
        // binary64 complement is not `ToInt32`.
        if matches!(sym, Sym::Imm(_) | Sym::Bool(_) | Sym::Num(_)) {
            return false;
        }
        let Some(fact) = self.known(sym) else {
            return false;
        };
        let (fact, range) = match fact {
            Fact::Int(value) => {
                let Some(fact) = bit_not_fact(Fact::Int(value)) else {
                    return false;
                };
                (fact, None)
            }
            Fact::Bool(_) => (Fact::Runtime, Some((-2, -1))),
            Fact::Runtime if self.int32_exact(sym) => (
                Fact::Runtime,
                Some((i64::from(i32::MIN), i64::from(i32::MAX))),
            ),
            Fact::Runtime | Fact::Num(_) | Fact::Float | Fact::Undefined => return false,
        };
        self.push_node(
            dst,
            Node {
                op: Arith::BitNot,
                left: sym,
                right: sym,
                third: Sym::Undef,
                fact,
                range,
            },
        )
    }

    fn write_number(&mut self, dst: u32, value: f64) -> bool {
        if let Some(integer) = exact_i64(value) {
            return self.write(dst, Sym::Imm(integer));
        }
        self.write(dst, Sym::Num(value.to_bits()))
    }

    pub(crate) fn binary(&mut self, dst: u32, op: u8, left: u32, right: u32) -> bool {
        let Some(lhs) = self.read(left) else {
            return false;
        };
        let Some(rhs) = self.read(right) else {
            return false;
        };
        let Some(left_fact) = self.known(lhs) else {
            return false;
        };
        let Some(right_fact) = self.known(rhs) else {
            return false;
        };
        // Spec: ECMA-262 §7.2.15 (`IsStrictlyEqual`) and §7.2.14
        // (`IsLooselyEqual`). `undefined` is strictly equal only to
        // `undefined`, and loosely equal only to `null`/`undefined`; the
        // other operand here is always a number or boolean fact (there is
        // no null fact), so every other equality against `undefined` is a
        // known `false` (negated for `!==`/`!=`). The known constant folds
        // in [`Shape::comparison`], so the `undefined` operand is never
        // materialized in the leaf. Every non-equality use (arithmetic,
        // relational, bitwise) is refused: Tier 0 computes it rather than
        // folding `ToNumber(undefined)` to NaN here.
        let left_undef = matches!(left_fact, Fact::Undefined);
        let right_undef = matches!(right_fact, Fact::Undefined);
        if left_undef || right_undef {
            if !matches!(op, BIN_SEQ | BIN_SNE | BIN_EQ | BIN_NE) {
                return false;
            }
            let equal = left_undef && right_undef;
            let known = if matches!(op, BIN_SEQ | BIN_EQ) {
                equal
            } else {
                !equal
            };
            let Some(comparison) = cmp_op(op) else {
                return false;
            };
            return self.comparison(dst, comparison, lhs, rhs, Some(known));
        }
        if op == BIN_USHR {
            let Some(node) = unsigned_shift(lhs, rhs, left_fact, right_fact) else {
                return false;
            };
            return self.push_node(dst, node);
        }
        // A guarded product that can sign a zero result must stay in the
        // binary64 domain: `0 * -3` is `-0`, and an `i64` zero is `+0`. The
        // product of two exact int32 values is exact there, so this is a
        // representation choice, not an approximation.
        if op == BIN_MUL && self.guarded && self.signed_zero_product(lhs, rhs) {
            // The widening is part of the node's own materialization, so a
            // runtime operand that cannot be widened refuses the whole region.
            if !self.widenable(lhs, left_fact) || !self.widenable(rhs, right_fact) {
                return false;
            }
            return self.push_node(
                dst,
                float_node(FloatOp::Mul, lhs, rhs, left_fact, right_fact),
            );
        }
        if let Some(opcode) = integer_opcode(op)
            && let Some(node) = self.integer_node(opcode, lhs, rhs, left_fact, right_fact)
        {
            return self.push_node(dst, node);
        }
        if let Some(comparison) = cmp_op(op) {
            // ECMA-262 §7.2.15 IsStrictlyEqual tests types before coercion.
            // The guard domain has exactly two types: numbers and booleans.
            let known = if matches!(op, BIN_SEQ | BIN_SNE)
                && numeric_fact(left_fact) != numeric_fact(right_fact)
            {
                Some(op == BIN_SNE)
            } else {
                float_input(left_fact)
                    .zip(float_input(right_fact))
                    .map(|(a, b)| comparison.apply(a, b))
            };
            return self.comparison(dst, comparison, lhs, rhs, known);
        }
        let floated = float_op(op);
        let integer_pair = matches!(left_fact, Fact::Int(_) | Fact::Runtime)
            && matches!(right_fact, Fact::Int(_) | Fact::Runtime);
        if integer_pair && !matches!(floated, Some(FloatOp::Div | FloatOp::Rem)) {
            return false;
        }
        let Some(float_op) = floated else {
            return false;
        };
        if !self.widenable(lhs, left_fact) || !self.widenable(rhs, right_fact) {
            return false;
        }
        self.push_node(dst, float_node(float_op, lhs, rhs, left_fact, right_fact))
    }

    /// Whether an operand of a binary64 op can be materialized exactly.
    ///
    /// A known number is a constant, a known binary64 is already bits, and a
    /// runtime value must be an exact int32 for the widening.
    fn widenable(&self, sym: Sym, fact: Fact) -> bool {
        match fact {
            Fact::Int(_) | Fact::Num(_) | Fact::Float => true,
            Fact::Bool(_) | Fact::Runtime => self.int32_exact(sym),
            Fact::Undefined => false,
        }
    }

    /// Whether a product of these two operands can be a *negative* zero.
    ///
    /// Only an exact zero operand paired with a strictly negative one signs a
    /// zero result (`0 * -3`), and a signed zero is not representable as an
    /// integer, so the integer opcode cannot publish it. The same symbol on both
    /// sides cannot be zero and negative at once, so `a * a` stays integer.
    fn signed_zero_product(&self, left: Sym, right: Sym) -> bool {
        if left == right {
            return false;
        }
        let (Some((left_min, left_max)), Some((right_min, right_max))) =
            (self.symbol_range(left), self.symbol_range(right))
        else {
            return true;
        };
        let left_zero = left_min <= 0 && left_max >= 0;
        let right_zero = right_min <= 0 && right_max >= 0;
        (left_zero && right_min < 0) || (right_zero && left_min < 0)
    }

    /// Spec: ECMA-262 §13.5.7 and §7.1.2. A runtime int32 or predicate
    /// is falsy exactly when its integer register is zero. Known numeric
    /// operands also admit NaN and both signs of zero.
    fn logical_not(&mut self, dst: u32, src: u32) -> bool {
        let Some(sym) = self.read(src) else {
            return false;
        };
        let known = self
            .known(sym)
            .and_then(float_input)
            .map(|n| n == 0.0 || n.is_nan());
        self.comparison(dst, CmpOp::Eq, sym, Sym::Imm(0), known)
    }

    /// Spec: ECMA-262 §7.2.13–15. A known comparison produces a
    /// boolean constant. Runtime operands must be int32 or a boolean
    /// already represented by its exact 0/1 numeric value.
    fn comparison(&mut self, dst: u32, op: CmpOp, lhs: Sym, rhs: Sym, known: Option<bool>) -> bool {
        if known.is_none() && (!self.guarded || !self.int32_exact(lhs) || !self.int32_exact(rhs)) {
            return false;
        }
        let fact = Fact::Bool(known);
        let range = match fact {
            Fact::Bool(Some(value)) => {
                let value = i64::from(value);
                (value, value)
            }
            _ => (0, 1),
        };
        self.push_node(
            dst,
            Node {
                op: Arith::Compare(op),
                left: lhs,
                right: rhs,
                third: Sym::Undef,
                fact,
                range: Some(range),
            },
        )
    }

    /// Only this comparison may consume the key arguments. Never place them
    /// in the register map, where arithmetic could assume an int32 range.
    pub(crate) fn key_equality(&mut self, dst: u32, left: u8, right: u8, negated: bool) -> bool {
        self.push_node(
            dst,
            Node {
                op: Arith::Compare(if negated { CmpOp::Ne } else { CmpOp::Eq }),
                left: Sym::Arg(left),
                right: Sym::Arg(right),
                third: Sym::Undef,
                fact: Fact::Bool(None),
                range: Some((0, 1)),
            },
        )
    }

    /// Spec: ECMA-262 §13.5.7 (`!`) over an already `ToBoolean`-converted `0`/`1` leaf argument.
    pub(crate) fn boolean_not_arg(&mut self, dst: u32, arg: u8) -> bool {
        self.push_node(
            dst,
            Node {
                op: Arith::Compare(CmpOp::Eq),
                left: Sym::Arg(arg),
                right: Sym::Imm(0),
                third: Sym::Undef,
                fact: Fact::Bool(None),
                range: Some((0, 1)),
            },
        )
    }

    /// Seeds a `ToBoolean`-converted `0`/`1` leaf argument as a Boolean predicate.
    pub(crate) fn boolean_arg(&mut self, dst: u32, arg: u8) -> bool {
        self.push_node(
            dst,
            Node {
                op: Arith::Compare(CmpOp::Ne),
                left: Sym::Arg(arg),
                right: Sym::Imm(0),
                third: Sym::Undef,
                fact: Fact::Bool(None),
                range: Some((0, 1)),
            },
        )
    }

    fn push_node(&mut self, dst: u32, node: Node) -> bool {
        let Some(index) = u32::try_from(self.nodes.len()).ok() else {
            return false;
        };
        self.nodes.push(node);
        self.write(dst, Sym::Bin(index))
    }

    fn push_node_at(&mut self, node: Node) -> Option<Sym> {
        let index = u32::try_from(self.nodes.len()).ok()?;
        self.nodes.push(node);
        Some(Sym::Bin(index))
    }

    /// `select(predicate, taken, other)`: the join of an if-converted branch.
    ///
    /// A known predicate folds to its arm. A numeric predicate must be exactly
    /// `0`/`1` (an internal predicate product). The arms must share one
    /// representation: an integer register (int32, boolean `0`/`1`, or an exact
    /// integer) or a binary64 bit pattern. Mixing the two is refused, because a
    /// bitwise select over an integer and a binary64 pattern is not a number.
    pub(crate) fn select_node(&mut self, predicate: Sym, taken: Sym, other: Sym) -> Option<Sym> {
        match self.known(predicate)? {
            Fact::Bool(Some(value)) => return Some(if value { taken } else { other }),
            Fact::Int(0) => return Some(other),
            Fact::Int(1) => return Some(taken),
            Fact::Bool(None) => {}
            Fact::Int(_) | Fact::Runtime => {
                let (min, max) = self.symbol_range(predicate)?;
                if min < 0 || max > 1 {
                    return None;
                }
            }
            Fact::Num(_) | Fact::Float | Fact::Undefined => return None,
        }
        let taken_fact = self.known(taken)?;
        let other_fact = self.known(other)?;
        let taken_float = matches!(taken_fact, Fact::Num(_) | Fact::Float);
        let other_float = matches!(other_fact, Fact::Num(_) | Fact::Float);
        let (fact, range) = if taken_float || other_float {
            // A bit pattern select. Only values that already materialize as
            // binary64 bits may mix; a runtime integer arm would need the
            // widening here, and a boolean arm would change the language type.
            if !self.float_arm(taken) || !self.float_arm(other) {
                return None;
            }
            (Fact::Float, None)
        } else {
            // A join with one number and one boolean has no single language
            // type. A later strict comparison must still distinguish them.
            if numeric_fact(taken_fact) != numeric_fact(other_fact) {
                return None;
            }
            let (taken_min, taken_max) = self.symbol_range(taken)?;
            let (other_min, other_max) = self.symbol_range(other)?;
            let fact = if numeric_fact(taken_fact) {
                Fact::Runtime
            } else {
                Fact::Bool(None)
            };
            (
                fact,
                Some((taken_min.min(other_min), taken_max.max(other_max))),
            )
        };
        self.push_node_at(Node {
            op: Arith::Select,
            left: predicate,
            right: taken,
            third: other,
            fact,
            range,
        })
    }

    /// `left && right` for two internal `0`/`1` predicates.
    pub(crate) fn and_predicate(&mut self, left: Sym, right: Sym) -> Option<Sym> {
        let lhs = self.known(left)?;
        let rhs = self.known(right)?;
        if !integer_domain(lhs) || !integer_domain(rhs) {
            return None;
        }
        let node = self.integer_node(Opcode::Mul, left, right, lhs, rhs)?;
        self.push_node_at(node)
    }

    /// Truthiness of a value as an internal `0`/`1`.
    ///
    /// Exact for a boolean, for an integer (only `0` is falsy), and for the
    /// exact int32 domain. A binary64 value has no straight-line `ToBoolean`,
    /// so it refuses.
    pub(crate) fn truthiness(&mut self, sym: Sym) -> Option<Sym> {
        match self.known(sym)? {
            Fact::Bool(Some(value)) => Some(Sym::Imm(i64::from(value))),
            Fact::Bool(None) => Some(sym),
            Fact::Int(0) => Some(Sym::Imm(0)),
            Fact::Int(_) => Some(Sym::Imm(1)),
            Fact::Runtime => {
                if !self.int32_exact(sym) {
                    return None;
                }
                self.push_node_at(Node {
                    op: Arith::Compare(CmpOp::Ne),
                    left: sym,
                    right: Sym::Imm(0),
                    third: Sym::Undef,
                    fact: Fact::Bool(None),
                    range: Some((0, 1)),
                })
            }
            Fact::Num(_) | Fact::Float | Fact::Undefined => None,
        }
    }

    /// The negation of [`Shape::truthiness`] for a value it has accepted.
    pub(crate) fn negated_truthiness(&mut self, sym: Sym) -> Option<Sym> {
        match self.known(sym)? {
            Fact::Bool(Some(value)) => Some(Sym::Imm(i64::from(!value))),
            Fact::Bool(None) => {
                let one = Sym::Imm(1);
                let node =
                    self.integer_node(Opcode::Sub, one, sym, Fact::Int(1), Fact::Bool(None))?;
                self.push_node_at(node)
            }
            Fact::Int(0) => Some(Sym::Imm(1)),
            Fact::Int(_) => Some(Sym::Imm(0)),
            Fact::Runtime => {
                if !self.int32_exact(sym) {
                    return None;
                }
                self.push_node_at(Node {
                    op: Arith::Compare(CmpOp::Eq),
                    left: sym,
                    right: Sym::Imm(0),
                    third: Sym::Undef,
                    fact: Fact::Bool(None),
                    range: Some((0, 1)),
                })
            }
            Fact::Num(_) | Fact::Float | Fact::Undefined => None,
        }
    }

    /// Whether the arm materializes as a binary64 bit pattern. A boolean arm
    /// is refused: its JavaScript type would become a number.
    fn float_arm(&self, sym: Sym) -> bool {
        matches!(
            self.known(sym),
            Some(Fact::Int(_) | Fact::Num(_) | Fact::Float)
        )
    }

    /// The path-sensitive register file of an in-progress branch plan.
    pub(crate) fn take_cells(&mut self) -> Vec<Option<Sym>> {
        std::mem::take(&mut self.cells)
    }

    pub(crate) fn put_cells(&mut self, cells: Vec<Option<Sym>>) {
        self.cells = cells;
    }

    pub(crate) fn set_returned(&mut self, sym: Sym) {
        self.returned = Some(sym);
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

    /// Starts a new register file for an inlined callee body. Register indices
    /// are per function, so the caller's cells are dropped; the value graph and
    /// every `Sym` already recorded survive, which is what binds a parameter to
    /// the argument value its caller computed.
    pub(crate) fn switch_stream(&mut self, op_count: usize) {
        self.op_count = op_count;
        self.cells.clear();
    }

    pub(crate) fn read(&self, reg: u32) -> Option<Sym> {
        let index = usize::try_from(reg).ok()?;
        self.cells.get(index).copied().flatten()
    }

    /// `None` means the symbol is not a value this shape built.
    fn known(&self, sym: Sym) -> Option<Fact> {
        match sym {
            Sym::Imm(value) => Some(Fact::Int(value)),
            Sym::Bool(value) => Some(Fact::Bool(Some(value))),
            Sym::Num(bits) => Some(Fact::Num(bits)),
            Sym::Arg(_) => Some(Fact::Runtime),
            Sym::JsUndef => Some(Fact::Undefined),
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                Some(self.nodes.get(index)?.fact)
            }
            Sym::Undef => None,
        }
    }

    pub(crate) fn write(&mut self, reg: u32, sym: Sym) -> bool {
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

    /// How the VM should decode the leaf's return register.
    pub(crate) fn result_kind(&self, ret: Sym) -> ae_js_vm::jit::LeafResult {
        match self.known(ret) {
            Some(Fact::Num(bits)) if exact_i64(f64::from_bits(bits)).is_some() => {
                ae_js_vm::jit::LeafResult::Integer
            }
            Some(Fact::Num(_) | Fact::Float) => ae_js_vm::jit::LeafResult::Float,
            Some(Fact::Bool(_)) => ae_js_vm::jit::LeafResult::Boolean,
            Some(Fact::Undefined) => ae_js_vm::jit::LeafResult::Undefined,
            _ => ae_js_vm::jit::LeafResult::Integer,
        }
    }

    pub(crate) fn build(&self, ret: Sym) -> Option<Leaf> {
        self.build_as(ret, self.result_kind(ret))
    }

    /// Builds the leaf while the caller names the result kind. A guarded value
    /// region is [`ae_js_vm::jit::LeafResult::Guard`]: the guard produced the
    /// language value, so the leaf only has to hand the same argument words
    /// through and the VM ignores `x0`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn build_as(&self, ret: Sym, result: ae_js_vm::jit::LeafResult) -> Option<Leaf> {
        let (arg_count, live) = self.plan(ret)?;
        let mut func = Function::new(arg_count).ok()?;
        let mut values = vec![None; self.nodes.len()];
        let mut blinded = false;
        for (index, node) in self.nodes.iter().enumerate() {
            if !*live.get(index)? {
                continue;
            }
            let value = match node.op {
                Arith::Int(op) => {
                    let left = Self::materialize_int(&mut func, node.left, &values)?;
                    let right = Self::materialize_int(&mut func, node.right, &values)?;
                    func.binary(op, left, right).ok()?
                }
                Arith::Float(FloatOp::Rem)
                    if matches!(node.fact, Fact::Float)
                        && self.int32_exact(node.left)
                        && self.int32_exact(node.right) =>
                {
                    blinded = true;
                    // Known integer expressions have no live producer when
                    // used only by a float operation. Rematerialize them here.
                    let operand = |func: &mut Function, sym| match self.known(sym)? {
                        Fact::Int(integer) => func.iconst(integer).ok(),
                        _ => Self::materialize_int(func, sym, &values),
                    };
                    let left = operand(&mut func, node.left)?;
                    let right = operand(&mut func, node.right)?;
                    int32_remainder(&mut func, left, right).ok()?
                }
                Arith::Float(op) => {
                    blinded = true;
                    let left = self.materialize_float(&mut func, node.left, &values)?;
                    let right = self.materialize_float(&mut func, node.right, &values)?;
                    func.binary(float_opcode(op), left, right).ok()?
                }
                Arith::Neg => {
                    blinded = true;
                    let source = self.materialize_float(&mut func, node.left, &values)?;
                    // One move-wide lane, so this sign bit is not blinded.
                    let sign = func.iconst(i64::MIN).ok()?;
                    func.binary(Opcode::Xor, source, sign).ok()?
                }
                Arith::BitNot => {
                    // All ones is a four-lane pattern, so this leaf is blinded.
                    blinded = true;
                    let source = Self::materialize_int(&mut func, node.left, &values)?;
                    let ones = func.iconst(-1).ok()?;
                    func.binary(Opcode::Xor, source, ones).ok()?
                }
                Arith::Compare(op) => {
                    if let Fact::Bool(Some(value)) = node.fact {
                        func.iconst(i64::from(value)).ok()?
                    } else {
                        let left = Self::materialize_int(&mut func, node.left, &values)?;
                        let right = Self::materialize_int(&mut func, node.right, &values)?;
                        compare_integers(&mut func, op, left, right).ok()?
                    }
                }
                Arith::ToNumber => Self::materialize_int(&mut func, node.left, &values)?,
                Arith::Select => {
                    let predicate = Self::materialize_int(&mut func, node.left, &values)?;
                    // The node's fact names the shared representation the
                    // planner proved; both arms must be built that way.
                    let (taken, other) = match node.fact {
                        Fact::Float => (
                            self.materialize_float(&mut func, node.right, &values)?,
                            self.materialize_float(&mut func, node.third, &values)?,
                        ),
                        Fact::Int(_)
                        | Fact::Num(_)
                        | Fact::Bool(_)
                        | Fact::Runtime
                        | Fact::Undefined => (
                            Self::materialize_int(&mut func, node.right, &values)?,
                            Self::materialize_int(&mut func, node.third, &values)?,
                        ),
                    };
                    emit_select(&mut func, predicate, taken, other).ok()?
                }
            };
            *values.get_mut(index)? = Some(value);
        }
        let value = match result {
            // The VM decodes `Undefined`, `Null`, `ConstantString`, and
            // `Guard` directly and ignores x0; the leaf still returns a word
            // so the ABI holds.
            ae_js_vm::jit::LeafResult::Undefined
            | ae_js_vm::jit::LeafResult::Null
            | ae_js_vm::jit::LeafResult::ConstantString(_)
            // A deferred call is dispatched by the runtime; `x0` is a
            // placeholder there too.
            | ae_js_vm::jit::LeafResult::Deferred(_) => func.iconst(0).ok()?,
            ae_js_vm::jit::LeafResult::Guard(_) | ae_js_vm::jit::LeafResult::NegatedGuard(_) => {
                match ret {
                    Sym::Arg(index) => func.arg(index).ok()?,
                    _ => func.iconst(0).ok()?,
                }
            }
            ae_js_vm::jit::LeafResult::Float => self.materialize_float(&mut func, ret, &values)?,
            ae_js_vm::jit::LeafResult::Boolean => Self::materialize_int(&mut func, ret, &values)?,
            ae_js_vm::jit::LeafResult::Integer => match self.known(ret) {
                Some(Fact::Num(_)) => {
                    let bits = self.materialize_float(&mut func, ret, &values)?;
                    blinded = true;
                    func.float_to_int(bits).ok()?
                }
                _ => Self::materialize_int(&mut func, ret, &values)?,
            },
        };
        func.set_return(value).ok()?;
        Some(Leaf { func, blinded })
    }

    fn plan(&self, ret: Sym) -> Option<(u8, Vec<bool>)> {
        let mut live = vec![false; self.nodes.len()];
        let mut count = 0_u8;
        let mut stack = vec![ret];
        while let Some(sym) = stack.pop() {
            match sym {
                Sym::Imm(_) | Sym::Bool(_) | Sym::Num(_) | Sym::Undef | Sym::JsUndef => {}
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
                    match node.op {
                        Arith::Compare(_) if matches!(node.fact, Fact::Bool(Some(_))) => {}
                        Arith::Int(_) | Arith::Compare(_) => {
                            stack.push(node.left);
                            stack.push(node.right);
                        }
                        Arith::Select => {
                            stack.push(node.left);
                            stack.push(node.right);
                            stack.push(node.third);
                        }
                        Arith::Float(_) => {
                            if !self.float_immediate(node.left) {
                                stack.push(node.left);
                            }
                            if !self.float_immediate(node.right) {
                                stack.push(node.right);
                            }
                        }
                        Arith::Neg => {
                            if !self.float_immediate(node.left) {
                                stack.push(node.left);
                            }
                        }
                        Arith::ToNumber | Arith::BitNot => {
                            stack.push(node.left);
                        }
                    }
                }
            }
        }
        Some((count, live))
    }

    /// An integer-valued input is rematerialized as `f64` bits, so an integer
    /// add used only by unary minus is not kept live.
    fn float_immediate(&self, sym: Sym) -> bool {
        match sym {
            Sym::Imm(_) | Sym::Bool(_) | Sym::Num(_) => true,
            Sym::Arg(_) | Sym::Undef | Sym::JsUndef => false,
            Sym::Bin(index) => {
                let Some(index) = usize::try_from(index).ok() else {
                    return false;
                };
                matches!(
                    self.nodes.get(index).map(|node| node.fact),
                    Some(Fact::Int(_))
                )
            }
        }
    }

    /// Whether `sym` is an exact int32 in an integer register.
    ///
    /// That is the only runtime integer this crate can widen to binary64 without
    /// an `SCVTF` opcode, and it is exactly the domain the region's `Int32`
    /// guard admits. In the whole-entry path arguments are the documented raw
    /// `i64` ABI, so nothing is known about their width and no widening is
    /// emitted.
    fn int32_exact(&self, sym: Sym) -> bool {
        match self.known(sym) {
            Some(Fact::Int(value)) => i32::try_from(value).is_ok(),
            Some(Fact::Bool(_)) => true,
            Some(Fact::Runtime) => {
                self.guarded
                    && self.symbol_range(sym).is_some_and(|(min, max)| {
                        min >= i64::from(i32::MIN) && max <= i64::from(i32::MAX)
                    })
            }
            Some(Fact::Num(_) | Fact::Float | Fact::Undefined) | None => false,
        }
    }

    fn materialize_int(func: &mut Function, sym: Sym, values: &[Option<Value>]) -> Option<Value> {
        match sym {
            Sym::Imm(immediate) => func.iconst(immediate).ok(),
            Sym::Bool(value) => func.iconst(i64::from(value)).ok(),
            Sym::Arg(index) => func.arg(index).ok(),
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                values.get(index).copied().flatten()
            }
            Sym::Num(_) | Sym::Undef | Sym::JsUndef => None,
        }
    }

    /// Materializes `sym` as a binary64 bit pattern in a vector register.
    ///
    /// A known number is a constant. An exact int32 in an integer register is
    /// widened by [`int32_to_float`], bit for bit. Anything else — a wider
    /// runtime integer, or a runtime binary64 in the whole-entry path — is
    /// refused, never approximated.
    fn materialize_float(
        &self,
        func: &mut Function,
        sym: Sym,
        values: &[Option<Value>],
    ) -> Option<Value> {
        match sym {
            Sym::Imm(integer) => func.iconst(f64_bits(i64_to_f64(integer))).ok(),
            Sym::Bool(value) => func.iconst(f64_bits(f64::from(u8::from(value)))).ok(),
            Sym::Num(bits) => func.iconst(bits.cast_signed()).ok(),
            Sym::Arg(_) => {
                if !self.int32_exact(sym) {
                    return None;
                }
                let integer = func.arg(argument_index(sym)?).ok()?;
                int32_to_float(func, integer).ok()
            }
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                match self.nodes.get(index)?.fact {
                    Fact::Num(_) | Fact::Float => values.get(index).copied().flatten(),
                    Fact::Int(integer) => func.iconst(f64_bits(i64_to_f64(integer))).ok(),
                    Fact::Bool(_) | Fact::Runtime => {
                        if !self.int32_exact(sym) {
                            return None;
                        }
                        let integer = values.get(index).copied().flatten()?;
                        int32_to_float(func, integer).ok()
                    }
                    // No node carries `Fact::Undefined`; refuse rather than
                    // materialize a bit pattern for the language value.
                    Fact::Undefined => None,
                }
            }
            Sym::Undef | Sym::JsUndef => None,
        }
    }
}

/// Widens an exact int32 held in an integer register to binary64.
///
/// The leaf has no `SCVTF`, so the value is built from the IEEE-754 structure:
/// `2^52 + (n mod 2^32)` is exact, and subtracting `2^52` (`n >= 0`) or
/// `2^52 + 2^32` (`n < 0`) is the identical real number `n`. Both differences are
/// exactly representable, so the result is bit-exact for every int32, including
/// `0` (which is `+0`, as `ToNumber` of the integer `0` must be).
fn int32_to_float(func: &mut Function, value: Value) -> Result<Value, CodegenError> {
    let low_mask = func.iconst(0xFFFF_FFFF_u64.cast_signed())?;
    let low = func.binary(Opcode::And, value, low_mask)?;
    let scale = func.iconst(0x4330_0000_0000_0000_u64.cast_signed())?;
    let biased = func.binary(Opcode::Or, low, scale)?;
    let sixty_three = func.iconst(63)?;
    let sign = func.binary(Opcode::Shr, value, sixty_three)?;
    let thirty_two = func.iconst(32)?;
    let offset = func.binary(Opcode::Shl, sign, thirty_two)?;
    let offset = func.binary(Opcode::Or, offset, scale)?;
    func.binary(Opcode::FSub, biased, offset)
}

/// Spec: ECMA-262 §6.1.6.1.6, `Number::remainder`, for exact int32 inputs.
///
/// For nonzero d, a nonintegral n/d is at least 1/|d| from an integer.
/// The division error is at most |n|·2⁻⁵³/|d|, strictly smaller even at
/// `i32::MIN`. Integral quotients are exact. Truncation to i64 therefore
/// gives the mathematical quotient, including +2³¹ for `i32::MIN / -1`.
/// The product has magnitude at most |n| and the remainder fits int32.
/// Restore the dividend sign even for zero. Substitute 1 before division
/// by zero and select NaN for that case.
fn int32_remainder(
    func: &mut Function,
    dividend: Value,
    divisor: Value,
) -> Result<Value, CodegenError> {
    let zero = func.iconst(0)?;
    let by_zero = compare_integers(func, CmpOp::Eq, divisor, zero)?;
    let safe_divisor = func.binary(Opcode::Or, divisor, by_zero)?;
    let numerator = int32_to_float(func, dividend)?;
    let denominator = int32_to_float(func, safe_divisor)?;
    let ratio = func.binary(Opcode::FDiv, numerator, denominator)?;
    let quotient = func.float_to_int(ratio)?;
    let product = func.binary(Opcode::Mul, quotient, safe_divisor)?;
    let remainder = func.binary(Opcode::Sub, dividend, product)?;
    let bits = int32_to_float(func, remainder)?;
    let sign_mask = func.iconst(i64::MIN)?;
    let sign = func.binary(Opcode::And, dividend, sign_mask)?;
    let signed = func.binary(Opcode::Or, bits, sign)?;
    let nan = func.iconst(f64_bits(f64::NAN))?;
    emit_select(func, by_zero, nan, signed)
}

/// Compare exact int32s or test arbitrary 64-bit keys for equality.
/// `(d | -d) >> 63` tests nonzero for every bit pattern, including the
/// wrapping negation of the most negative integer. For equality, `d` is
/// the full-width XOR. For ordering, `d = b - a` cannot wrap for int32
/// operands, so the XOR of the nonzero and negative bits gives `d > 0` (`a < b`).
fn compare_integers(
    func: &mut Function,
    op: CmpOp,
    left: Value,
    right: Value,
) -> Result<Value, CodegenError> {
    let (lower, higher) = match op {
        CmpOp::Lt | CmpOp::Ge | CmpOp::Eq | CmpOp::Ne => (left, right),
        CmpOp::Gt | CmpOp::Le => (right, left),
    };
    let difference = match op {
        CmpOp::Eq | CmpOp::Ne => func.binary(Opcode::Xor, higher, lower)?,
        _ => func.binary(Opcode::Sub, higher, lower)?,
    };
    let zero = func.iconst(0)?;
    let negated = func.binary(Opcode::Sub, zero, difference)?;
    let magnitude = func.binary(Opcode::Or, difference, negated)?;
    let sixty_three = func.iconst(63)?;
    let nonzero = func.binary(Opcode::Shr, magnitude, sixty_three)?;
    let result = match op {
        CmpOp::Eq | CmpOp::Ne => nonzero,
        _ => {
            let negative = func.binary(Opcode::Shr, difference, sixty_three)?;
            func.binary(Opcode::Xor, nonzero, negative)?
        }
    };
    if matches!(op, CmpOp::Ge | CmpOp::Le | CmpOp::Eq) {
        let one = func.iconst(1)?;
        func.binary(Opcode::Xor, result, one)
    } else {
        Ok(result)
    }
}

/// `predicate == 0 ? other : taken` by bit selection.
///
/// The predicate is an internal `0`/`1`; `0 - predicate` is `0` or all ones, so
/// the result is a bitwise merge with no overflow and no branch. Both arms are
/// in the same representation (integer register or binary64 bit pattern).
fn emit_select(
    func: &mut Function,
    predicate: Value,
    taken: Value,
    other: Value,
) -> Result<Value, CodegenError> {
    let zero = func.iconst(0)?;
    let mask = func.binary(Opcode::Sub, zero, predicate)?;
    let difference = func.binary(Opcode::Xor, taken, other)?;
    let masked = func.binary(Opcode::And, difference, mask)?;
    func.binary(Opcode::Xor, other, masked)
}

fn argument_index(sym: Sym) -> Option<u8> {
    match sym {
        Sym::Arg(index) => Some(index),
        Sym::Imm(_) | Sym::Bool(_) | Sym::Num(_) | Sym::Bin(_) | Sym::Undef | Sym::JsUndef => None,
    }
}

impl Shape {
    /// An integer node. In a guarded region every runtime-dependent node also
    /// carries the checked `[min, max]` of its exact mathematical result; a
    /// shape whose result could wrap an `i64` or whose bitwise operand is
    /// outside int32 is refused, and the region deopts instead.
    fn integer_node(
        &self,
        op: Opcode,
        left: Sym,
        right: Sym,
        lhs: Fact,
        rhs: Fact,
    ) -> Option<Node> {
        if !integer_domain(lhs) || !integer_domain(rhs) {
            return None;
        }
        let fact = match (lhs, rhs) {
            (Fact::Int(left_value), Fact::Int(right_value)) => {
                Fact::Int(js_integer_op(op, left_value, right_value)?)
            }
            _ => Fact::Runtime,
        };
        let range = if self.guarded && matches!(fact, Fact::Runtime) {
            Some(self.integer_range(op, left, right)?)
        } else {
            None
        };
        Some(Node {
            op: Arith::Int(op),
            left,
            right,
            third: Sym::Undef,
            fact,
            range,
        })
    }

    /// Conservative value range of a runtime-dependent integer node. `None`
    /// refuses the node: a wrap, a `ToInt32` operand outside int32, or a shift
    /// whose mask cannot be proven equal to JavaScript's for the runtime value.
    fn integer_range(&self, op: Opcode, left: Sym, right: Sym) -> Option<(i64, i64)> {
        self.exact_operand(left)?;
        self.exact_operand(right)?;
        let (left_min, left_max) = self.symbol_range(left)?;
        let (right_min, right_max) = self.symbol_range(right)?;
        let i32_min = i64::from(i32::MIN);
        let i32_max = i64::from(i32::MAX);
        match op {
            Opcode::Add => (
                i128::from(left_min).checked_add(i128::from(right_min))?,
                i128::from(left_max).checked_add(i128::from(right_max))?,
            )
                .into_range(),
            Opcode::Sub => (
                i128::from(left_min).checked_sub(i128::from(right_max))?,
                i128::from(left_max).checked_sub(i128::from(right_min))?,
            )
                .into_range(),
            Opcode::Mul => {
                let bounds = [
                    i128::from(left_min).checked_mul(i128::from(right_min))?,
                    i128::from(left_min).checked_mul(i128::from(right_max))?,
                    i128::from(left_max).checked_mul(i128::from(right_min))?,
                    i128::from(left_max).checked_mul(i128::from(right_max))?,
                ];
                let min = *bounds.iter().min()?;
                let max = *bounds.iter().max()?;
                (min, max).into_range()
            }
            // `ToInt32` is the identity on int32, and the sign-extended i64
            // bitwise op equals the sign-extended int32 result. A wider operand
            // or a shift is not provable, so it stays in Tier 0.
            Opcode::And | Opcode::Or | Opcode::Xor => {
                if left_min < i32_min
                    || left_max > i32_max
                    || right_min < i32_min
                    || right_max > i32_max
                {
                    return None;
                }
                Some((i32_min, i32_max))
            }
            Opcode::Shl
            | Opcode::Shr
            | Opcode::FAdd
            | Opcode::FSub
            | Opcode::FMul
            | Opcode::FDiv
            | Opcode::FRem => None,
        }
    }

    /// A computed intermediate may feed another integer node only when its
    /// exact `i64` is also its `f64` value, i.e. it lies in `[-2^53, 2^53]`.
    /// Outside that range JavaScript rounds the intermediate before the next
    /// operation, and exact-`i64` chaining would round once at the end.
    /// Constants and booleans are exact `f64` values; guards are `int32`.
    fn exact_operand(&self, sym: Sym) -> Option<()> {
        match self.known(sym)? {
            Fact::Int(_) | Fact::Bool(_) => Some(()),
            Fact::Runtime => {
                let (min, max) = self.symbol_range(sym)?;
                if min < -EXACT_F64_INTEGER || max > EXACT_F64_INTEGER {
                    return None;
                }
                Some(())
            }
            Fact::Num(_) | Fact::Float | Fact::Undefined => None,
        }
    }

    fn symbol_range(&self, sym: Sym) -> Option<(i64, i64)> {
        match sym {
            Sym::Imm(value) => Some((value, value)),
            Sym::Bool(value) => Some((i64::from(value), i64::from(value))),
            // A guard argument is an exact int32: that is the value guard's
            // contract, so the leaf never sees a wider runtime input.
            Sym::Arg(_) => Some((i64::from(i32::MIN), i64::from(i32::MAX))),
            Sym::Bin(index) => {
                let index = usize::try_from(index).ok()?;
                self.nodes.get(index)?.range
            }
            Sym::Num(_) | Sym::Undef | Sym::JsUndef => None,
        }
    }
}

/// A bytecode operator whose leaf result is an exact `i64` when it is planned.
pub(crate) fn integer_binary(op: u8) -> bool {
    integer_opcode(op).is_some() || op == BIN_USHR
}

/// Largest integer magnitude a binary64 value represents exactly.
const EXACT_F64_INTEGER: i64 = 1 << 53;

trait IntoRange {
    fn into_range(self) -> Option<(i64, i64)>;
}

impl IntoRange for (i128, i128) {
    fn into_range(self) -> Option<(i64, i64)> {
        i64::try_from(self.0).ok().zip(i64::try_from(self.1).ok())
    }
}

/// `>>>` when both facts are known integers and [`Opcode::Shr`] matches.
///
/// The six-bit logical result must equal the JavaScript five-bit `ToUint32`
/// result. A runtime value, a non-integer, or a mismatch is `None`: the caller
/// deopts and does not emit a float op. There is no new opcode.
fn unsigned_shift(left: Sym, right: Sym, lhs: Fact, rhs: Fact) -> Option<Node> {
    let (Fact::Int(left_value), Fact::Int(right_value)) = (lhs, rhs) else {
        return None;
    };
    let js = i64::from(low_u32(left_value)?.wrapping_shr(low_u32(right_value)? & 31));
    if codegen_i64(Opcode::Shr, left_value, right_value)? != js {
        return None;
    }
    Some(Node {
        op: Arith::Int(Opcode::Shr),
        left,
        right,
        third: Sym::Undef,
        fact: Fact::Int(js),
        range: None,
    })
}

/// `Fact::Num` keeps a NaN payload and flips whatever bits the op produced.
/// `Fact::Int(0)` becomes `-0`. A runtime boolean or binary64 stays runtime.
fn negated_fact(fact: Fact) -> Fact {
    let bits = match fact {
        Fact::Num(bits) => bits ^ i64::MIN.cast_unsigned(),
        Fact::Int(value) => (-i64_to_f64(value)).to_bits(),
        Fact::Bool(Some(value)) => (-f64::from(u8::from(value))).to_bits(),
        // `Fact::Undefined` never reaches here: `negate` refuses `JsUndef`
        // before this call and no node carries that fact.
        Fact::Bool(None) | Fact::Float | Fact::Runtime | Fact::Undefined => return Fact::Float,
    };
    Fact::Num(bits)
}

/// JavaScript `~` of a known integer, when the 64-bit complement an `xor`
/// with all ones computes is that result. That holds exactly when the value
/// is the sign extension of its low 32 bits. A float or runtime value deopts.
fn bit_not_fact(fact: Fact) -> Option<Fact> {
    let Fact::Int(value) = fact else {
        return None;
    };
    let js = i64::from(!to_int32(value)?);
    if js == !value {
        Some(Fact::Int(js))
    } else {
        None
    }
}

/// A binary64 or comparison node.
///
/// A pair of known numbers folds to its exact IEEE-754 result, including a
/// `NaN`, an infinity, or a signed zero. A runtime operand keeps the node
/// runtime: it must be an exact int32 for [`int32_to_float`], and binary64
/// remainder uses [`int32_remainder`] for proven integer pairs and the
/// checked binary64 expansion otherwise.
fn float_node(op: FloatOp, left: Sym, right: Sym, lhs: Fact, rhs: Fact) -> Node {
    let fact = match (float_input(lhs), float_input(rhs)) {
        (Some(left_value), Some(right_value)) => Fact::Num(op.apply(left_value, right_value)),
        _ => Fact::Float,
    };
    Node {
        op: Arith::Float(op),
        left,
        right,
        third: Sym::Undef,
        fact,
        range: None,
    }
}

/// Whether a fact is a JavaScript number (as opposed to a boolean).
fn numeric_fact(fact: Fact) -> bool {
    matches!(
        fact,
        Fact::Int(_) | Fact::Num(_) | Fact::Runtime | Fact::Float
    )
}

/// Whether a fact may feed an integer opcode: an exact integer or a runtime
/// integer. A boolean is `0`/`1` in the register, so `ToNumber` of it is already
/// the operand an integer op reads.
fn integer_domain(fact: Fact) -> bool {
    matches!(fact, Fact::Int(_) | Fact::Runtime | Fact::Bool(_))
}

/// Known number for a float op. A runtime value has no compile-time value.
/// Non-finite inputs stay on IEEE-754 for add, subtract, multiply, division,
/// and remainder.
fn float_input(fact: Fact) -> Option<f64> {
    match fact {
        Fact::Int(value) => Some(i64_to_f64(value)),
        Fact::Num(bits) => Some(f64::from_bits(bits)),
        Fact::Bool(Some(value)) => Some(f64::from(u8::from(value))),
        Fact::Bool(None) | Fact::Runtime | Fact::Float | Fact::Undefined => None,
    }
}

fn f64_bits(value: f64) -> i64 {
    value.to_bits().cast_signed()
}

fn const_f64(sym: Sym) -> Option<f64> {
    match sym {
        Sym::Imm(integer) => Some(i64_to_f64(integer)),
        Sym::Bool(value) => Some(f64::from(u8::from(value))),
        Sym::Num(bits) => Some(f64::from_bits(bits)),
        Sym::Arg(_) | Sym::Bin(_) | Sym::Undef | Sym::JsUndef => None,
    }
}

fn float_op(op: u8) -> Option<FloatOp> {
    match op {
        BIN_ADD => Some(FloatOp::Add),
        BIN_SUB => Some(FloatOp::Sub),
        BIN_MUL => Some(FloatOp::Mul),
        BIN_DIV => Some(FloatOp::Div),
        BIN_REM => Some(FloatOp::Rem),
        _ => None,
    }
}

fn float_opcode(op: FloatOp) -> Opcode {
    match op {
        FloatOp::Add => Opcode::FAdd,
        FloatOp::Sub => Opcode::FSub,
        FloatOp::Mul => Opcode::FMul,
        FloatOp::Div => Opcode::FDiv,
        FloatOp::Rem => Opcode::FRem,
    }
}

/// Numeric operation after the caller checks strict equality's type rule.
fn cmp_op(op: u8) -> Option<CmpOp> {
    match op {
        BIN_LT => Some(CmpOp::Lt),
        BIN_LTE => Some(CmpOp::Le),
        BIN_GT => Some(CmpOp::Gt),
        BIN_GTE => Some(CmpOp::Ge),
        BIN_SEQ | BIN_EQ => Some(CmpOp::Eq),
        BIN_SNE | BIN_NE => Some(CmpOp::Ne),
        _ => None,
    }
}

impl FloatOp {
    /// IEEE-754 result bits, including `Infinity` and `NaN`.
    fn apply(self, left: f64, right: f64) -> u64 {
        match self {
            Self::Add => (left + right).to_bits(),
            Self::Sub => (left - right).to_bits(),
            Self::Mul => (left * right).to_bits(),
            Self::Div => (left / right).to_bits(),
            Self::Rem => number_remainder(left.to_bits(), right.to_bits()),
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
        Opcode::FAdd | Opcode::FSub | Opcode::FMul | Opcode::FDiv | Opcode::FRem => None,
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
        Opcode::FAdd | Opcode::FSub | Opcode::FMul | Opcode::FDiv | Opcode::FRem => None,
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
        Opcode::FAdd | Opcode::FSub | Opcode::FMul | Opcode::FDiv | Opcode::FRem => return None,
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
    use super::{
        Baseline, BaselineError, Leaf, Outcome, Tier1Options, bytecode, compile, emit, entry, eval,
    };
    use ae_codegen::{CompileOptions, Function, Opcode};
    use ae_js_bytecode::{
        BIN_ADD, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_MUL, BIN_SHL, BIN_SHR, BIN_SUB,
        BIN_USHR, ByteFunc, Constant, Op, UN_BITNOT, UN_PLUS,
    };

    fn two_arg(op: u8) -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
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
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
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
    fn emit_mirrors_eval_and_never_interprets() -> Result<(), BaselineError> {
        // `emit` is the honest classification primitive: `Some` exactly when
        // `eval` publishes a zero-argument whole-entry leaf, `None` for every
        // deopt — and a deopt is a reported state, never an `Interpreter` error.
        for source in [
            "20+22",
            "(20+22)*2-4",
            "1.5+1.25",
            "1.5/0.5",
            "5%2",
            "8>>>1",
            "+(20+22)",
            "~(20+22)",
            "1000000+1",
            "var x = 1; x + 1;",
            "missing();",
            "'a' + 'b'",
            "1.5 << 1",
        ] {
            let emitted = emit(source)?;
            match eval(source) {
                Ok(Outcome::Emitted { value, code }) => {
                    let leaf = emitted.ok_or_else(|| {
                        BaselineError::Bytecode(format!("{source} emitted in eval only"))
                    })?;
                    assert_eq!(leaf.value, value, "{source}");
                    // Wide immediates are blinded with a fresh key per compile, so
                    // two compilations of the same source need not be byte-equal.
                    // The published shape and the returned value must agree.
                    assert_eq!(leaf.code.arg_count(), code.arg_count(), "{source}");
                    assert_eq!(leaf.code.arg_count(), 0, "{source}");
                }
                Ok(Outcome::Deoptimized { .. }) => {
                    assert!(
                        emitted.is_none(),
                        "{source} deoptimized in eval but emit returned a leaf"
                    );
                }
                Err(BaselineError::Interpreter(_)) => {
                    // The interpreter rejected a deopt: `emit` must still report
                    // the deopt as data instead of running the interpreter.
                    assert!(
                        emitted.is_none(),
                        "{source} did not compile, so emit must not publish"
                    );
                }
                Err(other) => return Err(other),
            }
        }
        Ok(())
    }

    #[test]
    fn emitted_add_of_20_and_22_is_42() -> Result<(), BaselineError> {
        let code = require_code(&two_arg(BIN_ADD), &[])?;
        let mut expected = Function::new(2)?;
        let sum = expected.binary(Opcode::Add, expected.arg(0)?, expected.arg(1)?)?;
        expected.set_return(sum)?;
        let expected = ae_codegen::compile(&expected, &CompileOptions::default())?;
        assert_eq!(code.bytes(), expected.bytes());
        if cfg!(target_arch = "aarch64") {
            assert_eq!(
                code.bytes(),
                &[0x00, 0x00, 0x01, 0x8B, 0xC0, 0x03, 0x5F, 0xD6]
            );
        }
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
    fn unsigned_right_shift_lowers_when_it_matches_lsr() -> Result<(), BaselineError> {
        // Codegen folds a shift of two constants, so these leaves are the
        // result immediate. Byte equality is with that folded `Opcode::Shr`.
        assert_unsigned_leaf("8>>>1", 4, 8, 1)?;
        assert_unsigned_leaf("1>>>40", 0, 1, 40)?;
        let source = "-1>>>0";
        let program = bytecode(source)?;
        let func = entry(&program)?;
        assert!(
            matches!(compile(func, &program.constants)?, Baseline::Deopt),
            "{source} compiled"
        );
        match eval(source)? {
            Outcome::Deoptimized { value } => assert_eq!(value, "4294967295", "{source}"),
            Outcome::Emitted { value, .. } => {
                return Err(BaselineError::Bytecode(format!("{source} emitted {value}")));
            }
        }
        assert!(
            matches!(compile(&two_arg(BIN_USHR), &[])?, Baseline::Deopt),
            "two-arg >>> compiled"
        );
        Ok(())
    }

    fn assert_unsigned_leaf(
        source: &str,
        expected: u64,
        left: i64,
        right: i64,
    ) -> Result<(), BaselineError> {
        let program = bytecode(source)?;
        let func = entry(&program)?;
        let code = require_code(func, &program.constants)?;
        let mut leaf = Function::new(0)?;
        let lhs = leaf.iconst(left)?;
        let rhs = leaf.iconst(right)?;
        let shifted = leaf.binary(Opcode::Shr, lhs, rhs)?;
        leaf.set_return(shifted)?;
        let leaf = ae_codegen::compile(&leaf, &CompileOptions::default())?;
        assert_eq!(code.bytes(), leaf.bytes(), "{source}");
        match eval(source)? {
            Outcome::Emitted {
                value,
                code: published,
            } => {
                assert_eq!(value, expected, "{source}");
                assert_eq!(published.bytes(), code.bytes(), "{source}");
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!(
                    "{source} interpreted {value}"
                )));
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
            source: None,
            new_target: false,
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
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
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
    fn wide_integer_leaves_emit_blinded() -> Result<(), BaselineError> {
        // The old limit was one non-zero 16-bit move-wide lane (`movz`):
        // `65535 + 1` is `65536`, still one lane, while `65535 + 2` is
        // `65537` (`0x1_0001`, two lanes) and used to deopt.
        let cases = [
            ("65535+1", 65_536_u64),
            ("65535+2", 65_537),
            ("1000000+1", 1_000_001),
            ("100000+100000", 200_000),
            ("-1000000+1", (-999_999_i64).cast_unsigned()),
            ("8-30", (-22_i64).cast_unsigned()),
        ];
        for (source, expected) in cases {
            assert_eq!(emitted_value(source)?, expected, "{source}");
        }
        // A runtime argument plus a wide immediate is not folded away, so
        // the wide constant itself must be materialized, blinded.
        let func = ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length: 1,
            ops: vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadConst { dst: 1, idx: 0 },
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
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
        };
        let constants = [Constant::Number(1_000_000.0)];
        let code = require_code(&func, &constants)?;
        assert_eq!(run(&code, &[1])?, 1_000_001);
        assert_eq!(run(&code, &[41])?, 1_000_041);
        assert!(
            !materialized_values(code.bytes()).contains(&1_000_000),
            "wide immediate published plain in {:?}",
            code.bytes()
        );
        let other = require_code(&func, &constants)?;
        assert_ne!(code.bytes(), other.bytes(), "wide leaf was not re-blinded");
        assert_eq!(run(&other, &[1])?, 1_000_001);
        Ok(())
    }

    /// Values built by each `movz`/`movk` in `bytes`, per destination register.
    fn materialized_values(bytes: &[u8]) -> Vec<u64> {
        let mut regs = [0_u64; 32];
        let mut values = Vec::new();
        for chunk in bytes.chunks(4) {
            let word = word_bits(chunk);
            let family = word & 0xFF80_0000;
            if family != 0xD280_0000 && family != 0xF280_0000 {
                continue;
            }
            let dest = (word & 31) as usize;
            let lane = u64::from((word >> 5) & 0xFFFF) << (((word >> 21) & 3) * 16);
            let Some(reg) = regs.get_mut(dest) else {
                continue;
            };
            if family == 0xD280_0000 {
                *reg = lane;
            } else {
                let mask = 0xFFFF_u64 << (((word >> 21) & 3) * 16);
                *reg = (*reg & !mask) | lane;
            }
            values.push(*reg);
        }
        values
    }

    // AArch64 encoding probes. Callers gate these on
    // `target_arch = "aarch64"`; the host-default backend emits x86-64 on
    // x86-64 hosts, whose encoding/value coverage lives in ae-codegen
    // (`compile_for` + `emulate` for both targets).
    fn fp_count(bytes: &[u8], opcode: u32) -> usize {
        bytes
            .chunks(4)
            .filter(|word| word_bits(word) & 0xFFE0_FC00 == opcode)
            .count()
    }

    fn has_fcvtzs(bytes: &[u8]) -> bool {
        bytes
            .chunks(4)
            .any(|word| word_bits(word) & 0xFFFF_FC00 == 0x9E78_0000)
    }

    fn word_bits(word: &[u8]) -> u32 {
        u32::from_le_bytes([
            word.first().copied().unwrap_or(0),
            word.get(1).copied().unwrap_or(0),
            word.get(2).copied().unwrap_or(0),
            word.get(3).copied().unwrap_or(0),
        ])
    }

    #[test]
    fn emitted_f64_add_matches_the_interpreter() -> Result<(), BaselineError> {
        let source = "1.5 + 1.25";
        let interpreted = super::interpret(source)?;
        assert_eq!(interpreted, "2.75");
        let bits = 2.75_f64.to_bits();
        for _ in 0..2 {
            match eval(source)? {
                Outcome::Emitted { value, code } => {
                    assert_eq!(value, bits);
                    if cfg!(target_arch = "aarch64") {
                        assert_eq!(fp_count(code.bytes(), 0x1E60_2800), 1, "fadd missing");
                        assert!(!has_fcvtzs(code.bytes()));
                    }
                    assert_eq!(run(&code, &[])?, bits);
                }
                Outcome::Deoptimized { value } => {
                    return Err(BaselineError::Bytecode(format!("interpreted {value}")));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn emitted_float_chain_returns_integer_80() -> Result<(), BaselineError> {
        let source = "(20.5 + 21.5) * 2 - 4";
        assert_eq!(super::interpret(source)?, "80");
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                assert_eq!(value, 80);
                if cfg!(target_arch = "aarch64") {
                    assert!(fp_count(code.bytes(), 0x1E60_2800) >= 1, "fadd missing");
                    assert!(fp_count(code.bytes(), 0x1E60_0800) >= 1, "fmul missing");
                    assert!(fp_count(code.bytes(), 0x1E60_3800) >= 1, "fsub missing");
                    assert!(has_fcvtzs(code.bytes()), "integer return was not fcvtzs");
                }
                assert_eq!(run(&code, &[])?, 80);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!("interpreted {value}")));
            }
        }
        Ok(())
    }

    #[test]
    fn straight_float_ops_emit_without_a_depth_cap() -> Result<(), BaselineError> {
        let mut source = String::from("1.25");
        for _ in 0..63 {
            source.push_str("+1.25");
        }
        assert_eq!(emitted_value(&source)?, 80);
        let program = bytecode(&source)?;
        let func = entry(&program)?;
        let code = require_code(func, &program.constants)?;
        if cfg!(target_arch = "aarch64") {
            assert!(fp_count(code.bytes(), 0x1E60_2800) >= 63);
            assert!(has_fcvtzs(code.bytes()));
        }
        let wide = "0.1+0.2";
        match eval(wide)? {
            Outcome::Emitted { value, code } => {
                let sum = 0.1_f64 + 0.2_f64;
                assert_eq!(value, sum.to_bits());
                assert_eq!(super::interpret(wide)?, format!("{sum}"));
                if cfg!(target_arch = "aarch64") {
                    assert!(fp_count(code.bytes(), 0x1E60_2800) >= 1);
                }
                assert_eq!(run(&code, &[])?, value);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!(
                    "{wide} interpreted {value}"
                )));
            }
        }
        assert_eq!(emitted_value("3.5-1.25")?, 2.25_f64.to_bits());
        assert_eq!(emitted_value("1.5*2")?, 3);
        Ok(())
    }

    /// Scalar `FADD` (double): `word & 0xFFE0_FC00 == 0x1E60_2800`.
    const FADD: u32 = 0x1E60_2800;
    /// Scalar `FSUB` (double): `word & 0xFFE0_FC00 == 0x1E60_3800`.
    const FSUB: u32 = 0x1E60_3800;
    /// Scalar `FMUL` (double): `word & 0xFFE0_FC00 == 0x1E60_0800`.
    const FMUL: u32 = 0x1E60_0800;
    /// Scalar `FDIV` (double): `word & 0xFFE0_FC00 == 0x1E60_1800`.
    const FDIV: u32 = 0x1E60_1800;
    /// Unshifted `EOR Xd, Xn, Xm`: `word & 0xFFE0_FC00 == 0xCA00_0000`.
    /// `EOR x0, x1, x2` is word `0xCA02_0020`. The immediate form
    /// `EOR x0, x0, #0x8000000000000000` is `0xD241_0000` and is not emitted.
    const EOR: u32 = 0xCA00_0000;

    #[test]
    fn emitted_f64_division_contains_fdiv() -> Result<(), BaselineError> {
        assert_div("1.5 / 0.5", 3, true)?;
        assert_div("1 / 0", f64::INFINITY.to_bits(), false)?;
        assert_div("-1 / 0", f64::NEG_INFINITY.to_bits(), false)?;
        assert_eq!(super::interpret("1 / 0")?, "Infinity");
        assert_eq!(super::interpret("-1 / 0")?, "-Infinity");
        match eval("0 / 0")? {
            Outcome::Emitted { value, code } => {
                assert!(f64::from_bits(value).is_nan(), "0 / 0 was not NaN");
                if cfg!(target_arch = "aarch64") {
                    assert_eq!(fp_count(code.bytes(), FDIV), 1, "fdiv missing");
                    assert!(!has_fcvtzs(code.bytes()));
                }
                assert_eq!(super::interpret("0 / 0")?, "NaN");
                let executed = run(&code, &[])?;
                assert!(f64::from_bits(executed).is_nan());
                assert_eq!(executed, value);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!("0/0 interpreted {value}")));
            }
        }
        assert_div("1/2", 0.5_f64.to_bits(), false)?;
        assert_div("1.5/2", 0.75_f64.to_bits(), false)?;
        assert_div("(1.5/0.5)/0.5", 6, true)?;
        match eval("(1/0)/2")? {
            Outcome::Emitted { value, code } => {
                assert_eq!(value, f64::INFINITY.to_bits());
                if cfg!(target_arch = "aarch64") {
                    assert_eq!(fp_count(code.bytes(), FDIV), 2, "fdiv missing");
                }
                assert_eq!(run(&code, &[])?, value);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!(
                    "(1/0)/2 interpreted {value}"
                )));
            }
        }
        Ok(())
    }

    fn assert_div(source: &str, expected: u64, integer: bool) -> Result<(), BaselineError> {
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                assert_eq!(value, expected, "{source}");
                if cfg!(target_arch = "aarch64") {
                    assert!(
                        fp_count(code.bytes(), FDIV) >= 1,
                        "{source} fdiv missing in {:?}",
                        code.bytes()
                    );
                    assert_eq!(has_fcvtzs(code.bytes()), integer, "{source}");
                }
                assert_eq!(run(&code, &[])?, expected, "{source}");
                Ok(())
            }
            Outcome::Deoptimized { value } => Err(BaselineError::Bytecode(format!(
                "{source} interpreted {value}"
            ))),
        }
    }

    /// Scalar `FRINTZ` (double): `word & 0xFFFF_FC00 == 0x1E65_C000`.
    const FRINTZ: u32 = 0x1E65_C000;

    #[test]
    fn emitted_f64_remainder_contains_fdiv() -> Result<(), BaselineError> {
        assert_rem("5 % 2", 1, true)?;
        assert_rem("5%2", 1, true)?;
        assert_rem("-5 % 2", (-1_i64).cast_unsigned(), true)?;
        match eval("1 % 0")? {
            Outcome::Emitted { value, code } => {
                assert!(f64::from_bits(value).is_nan(), "1 % 0 was not NaN");
                if cfg!(target_arch = "aarch64") {
                    assert!(fp_count(code.bytes(), FDIV) >= 1, "fdiv missing");
                    assert!(has_frintz(code.bytes()), "frintz missing");
                    assert!(!has_fcvtzs(code.bytes()));
                }
                assert_eq!(super::interpret("1 % 0")?, "NaN");
                let executed = run(&code, &[])?;
                assert!(f64::from_bits(executed).is_nan());
                assert_eq!(executed, value);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!(
                    "1 % 0 interpreted {value}"
                )));
            }
        }
        assert_rem("-4 % 2", (-0.0_f64).to_bits(), false)?;
        assert_rem("5%(1/0)", 5, true)?;
        match eval("(1/0)%2")? {
            Outcome::Emitted { value, code } => {
                assert!(f64::from_bits(value).is_nan(), "(1/0)%2 was not NaN");
                if cfg!(target_arch = "aarch64") {
                    assert!(fp_count(code.bytes(), FDIV) >= 1, "fdiv missing");
                }
                assert_eq!(run(&code, &[])?, value);
            }
            Outcome::Deoptimized { value } => {
                return Err(BaselineError::Bytecode(format!(
                    "(1/0)%2 interpreted {value}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn inexact_f64_remainder_is_a_counted_deopt() -> Result<(), BaselineError> {
        // IEEE remainders the `fdiv`/`frintz`/`fmul`/`fsub` expansion cannot
        // reproduce. `emit` must report a deopt so the harness counts it, and
        // `eval` must return the interpreter's value, never a wrong leaf value.
        for source in [
            "1e308 % 3",
            "9223372036854775807 % 255",
            "1e21 % 4294967295",
            "1 % 1e-6",
            "5 % 5e-324",
        ] {
            assert!(emit(source)?.is_none(), "{source} was published");
            assert!(
                matches!(eval(source)?, Outcome::Deoptimized { .. }),
                "{source} did not deopt"
            );
        }
        match eval("1e308 % 3")? {
            Outcome::Deoptimized { value } => assert_eq!(value, "2"),
            Outcome::Emitted { value, .. } => {
                return Err(BaselineError::Bytecode(format!(
                    "1e308 % 3 emitted {value:#x}"
                )));
            }
        }
        Ok(())
    }

    fn assert_rem(source: &str, expected: u64, integer: bool) -> Result<(), BaselineError> {
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                assert_eq!(value, expected, "{source}");
                if cfg!(target_arch = "aarch64") {
                    assert!(
                        fp_count(code.bytes(), FDIV) >= 1,
                        "{source} fdiv missing in {:?}",
                        code.bytes()
                    );
                    assert!(has_frintz(code.bytes()), "{source} frintz missing");
                    assert_eq!(has_fcvtzs(code.bytes()), integer, "{source}");
                }
                assert_eq!(run(&code, &[])?, expected, "{source}");
                Ok(())
            }
            Outcome::Deoptimized { value } => Err(BaselineError::Bytecode(format!(
                "{source} interpreted {value}"
            ))),
        }
    }

    fn has_frintz(bytes: &[u8]) -> bool {
        bytes
            .chunks(4)
            .any(|word| word_bits(word) & 0xFFFF_FC00 == FRINTZ)
    }

    #[test]
    fn emitted_nonfinite_add_sub_mul() -> Result<(), BaselineError> {
        assert_nonfinite(
            "(1/0)+1",
            FADD,
            "Infinity",
            FloatBits::Exact(f64::INFINITY.to_bits()),
        )?;
        assert_nonfinite(
            "(-1/0)+1",
            FADD,
            "-Infinity",
            FloatBits::Exact(f64::NEG_INFINITY.to_bits()),
        )?;
        assert_nonfinite("(1/0)-(1/0)", FSUB, "NaN", FloatBits::Nan)?;
        assert_nonfinite("(1/0)*0", FMUL, "NaN", FloatBits::Nan)?;
        assert_nonfinite(
            "(-1/0)*(-1/0)",
            FMUL,
            "Infinity",
            FloatBits::Exact(f64::INFINITY.to_bits()),
        )?;
        assert_nonfinite(
            "1e308*2",
            FMUL,
            "Infinity",
            FloatBits::Exact(f64::INFINITY.to_bits()),
        )?;
        Ok(())
    }

    #[test]
    fn computed_unary_minus_flips_the_sign_bit() -> Result<(), BaselineError> {
        assert_sign_xor("-(1.5+1.25)", (-2.75_f64).to_bits(), FADD, "-2.75")?;
        assert_sign_xor("-(1/0)", f64::NEG_INFINITY.to_bits(), FDIV, "-Infinity")?;
        let (nan, _) = published("0/0")?;
        let (flipped, code) = published("-(0/0)")?;
        assert!(f64::from_bits(flipped).is_nan(), "-(0/0) was not NaN");
        assert_eq!(
            flipped,
            nan ^ i64::MIN.cast_unsigned(),
            "-(0/0) did not flip the sign of 0/0"
        );
        if cfg!(target_arch = "aarch64") {
            assert!(
                fp_count(code.bytes(), EOR) >= 1,
                "-(0/0) sign-bit xor missing in {:?}",
                code.bytes()
            );
        }
        assert_eq!(super::interpret("-(0/0)")?, "NaN");
        let (negated, code) = published("-(20+22)")?;
        assert_eq!(negated, (-42_i64).cast_unsigned());
        if cfg!(target_arch = "aarch64") {
            assert!(has_fcvtzs(code.bytes()), "-(20+22) was not fcvtzs");
        }
        assert_eq!(super::interpret("-(20+22)")?, "-42");
        assert_sign_xor("-(1/0)+1", f64::NEG_INFINITY.to_bits(), FADD, "-Infinity")?;
        let (folded, code) = published("-(1.5)+1")?;
        assert_eq!(folded, (-0.5_f64).to_bits());
        if cfg!(target_arch = "aarch64") {
            assert_eq!(
                fp_count(code.bytes(), EOR),
                0,
                "-(1.5)+1 folded a constant minus into a xor: {:?}",
                code.bytes()
            );
        }
        assert_eq!(super::interpret("-(1.5)+1")?, "-0.5");
        Ok(())
    }

    fn published(source: &str) -> Result<(u64, ae_codegen::CompiledCode), BaselineError> {
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                assert_eq!(run(&code, &[])?, value, "{source}");
                Ok((value, code))
            }
            Outcome::Deoptimized { value } => Err(BaselineError::Bytecode(format!(
                "{source} interpreted {value}"
            ))),
        }
    }

    fn assert_sign_xor(
        source: &str,
        expected: u64,
        opcode: u32,
        text: &str,
    ) -> Result<(), BaselineError> {
        assert_eq!(super::interpret(source)?, text, "{source}");
        let (value, code) = published(source)?;
        assert_eq!(value, expected, "{source}");
        if cfg!(target_arch = "aarch64") {
            assert!(
                fp_count(code.bytes(), opcode) >= 1,
                "{source} missing {opcode:#x} in {:?}",
                code.bytes()
            );
            assert!(
                fp_count(code.bytes(), EOR) >= 1,
                "{source} sign-bit xor missing in {:?}",
                code.bytes()
            );
            assert!(!has_fcvtzs(code.bytes()), "{source} used fcvtzs");
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum FloatBits {
        Exact(u64),
        Nan,
    }

    fn assert_nonfinite(
        source: &str,
        opcode: u32,
        text: &str,
        expected: FloatBits,
    ) -> Result<(), BaselineError> {
        assert_eq!(super::interpret(source)?, text, "{source}");
        match eval(source)? {
            Outcome::Emitted { value, code } => {
                match expected {
                    FloatBits::Exact(bits) => assert_eq!(value, bits, "{source}"),
                    FloatBits::Nan => assert!(f64::from_bits(value).is_nan(), "{source}"),
                }
                if cfg!(target_arch = "aarch64") {
                    assert!(
                        fp_count(code.bytes(), opcode) >= 1,
                        "{source} missing {opcode:#x} in {:?}",
                        code.bytes()
                    );
                    assert!(!has_fcvtzs(code.bytes()), "{source} used fcvtzs");
                }
                assert_eq!(run(&code, &[])?, value, "{source}");
                Ok(())
            }
            Outcome::Deoptimized { value } => Err(BaselineError::Bytecode(format!(
                "{source} interpreted {value}"
            ))),
        }
    }

    #[test]
    fn unsupported_bytecode_deopts_to_the_interpreter() -> Result<(), BaselineError> {
        let cases = [
            ("'x'+1", "x1"),
            ("9007199254740991+2", "9007199254740992"),
            ("(9007199254740991+2)-2", "9007199254740990"),
            ("1.5+'a'", "1.5a"),
            ("'a'+1.5", "a1.5"),
            ("1.5<<1", "2"),
            ("1<<40", "256"),
            ("1<<31", "-2147483648"),
            ("2147483648&2147483648", "-2147483648"),
            ("(0-8)>>1", "-4"),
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

    #[test]
    fn unary_plus_reuses_a_known_number() -> Result<(), BaselineError> {
        assert_reused_plus("+(20+22)", "20+22", 42)?;
        assert_reused_plus("+(1.5+1.25)", "1.5+1.25", 2.75_f64.to_bits())?;
        let program = bytecode("+(1/0)")?;
        let func = entry(&program)?;
        assert!(has_un_plus(func), "+(1/0) ops {:?}", func.ops);
        let (value, code) = published("+(1/0)")?;
        let (_, divided) = published("1/0")?;
        assert_eq!(value, f64::INFINITY.to_bits());
        assert_eq!(code.bytes(), divided.bytes(), "+(1/0)");
        if cfg!(target_arch = "aarch64") {
            assert!(
                fp_count(code.bytes(), FDIV) >= 1,
                "+(1/0) fdiv missing in {:?}",
                code.bytes()
            );
        }
        assert_interpreted("+42", "42")?;
        assert_interpreted("+'x'", "NaN")?;
        assert!(
            matches!(compile(&unary_plus_arg(), &[])?, Baseline::Deopt),
            "runtime unary plus compiled"
        );
        Ok(())
    }

    fn has_un_plus(func: &ByteFunc) -> bool {
        func.ops
            .iter()
            .any(|op| matches!(op, Op::Un { op: UN_PLUS, .. }))
    }

    fn assert_reused_plus(source: &str, plain: &str, expected: u64) -> Result<(), BaselineError> {
        let program = bytecode(source)?;
        let func = entry(&program)?;
        assert!(has_un_plus(func), "{source} ops {:?}", func.ops);
        let (value, code) = published(source)?;
        let (plain_value, plain_code) = published(plain)?;
        assert_eq!(value, expected, "{source}");
        assert_eq!(plain_value, expected, "{plain}");
        assert_eq!(code.bytes(), plain_code.bytes(), "{source}");
        Ok(())
    }

    fn assert_interpreted(source: &str, expected: &str) -> Result<(), BaselineError> {
        let program = bytecode(source)?;
        let func = entry(&program)?;
        assert!(
            matches!(compile(func, &program.constants)?, Baseline::Deopt),
            "{source} compiled"
        );
        match eval(source)? {
            Outcome::Deoptimized { value } => {
                assert_eq!(value, expected, "{source}");
                Ok(())
            }
            Outcome::Emitted { value, .. } => {
                Err(BaselineError::Bytecode(format!("{source} emitted {value}")))
            }
        }
    }

    #[test]
    fn computed_bitwise_not_complements_a_known_integer() -> Result<(), BaselineError> {
        assert_bit_not("~(20+22)", (-43_i64).cast_unsigned(), "-43")?;
        assert_bit_not("~(1-1)", (-1_i64).cast_unsigned(), "-1")?;
        assert_bit_not("~(0-5)", 4, "4")?;
        assert_bit_not("~(20+22)+1", (-42_i64).cast_unsigned(), "-42")?;
        let (_, code) = published("~(20+22)")?;
        if cfg!(target_arch = "aarch64") {
            assert!(
                fp_count(code.bytes(), EOR) >= 1,
                "~(20+22) xor missing in {:?}",
                code.bytes()
            );
        }
        assert_interpreted("~(0/0)", "-1")?;
        assert_interpreted("~(1/0)", "-1")?;
        assert_interpreted("~(2147483647+1)", "2147483647")?;
        assert_interpreted("~42", "-43")?;
        assert!(
            matches!(compile(&unary_bitnot_arg(), &[])?, Baseline::Deopt),
            "runtime bitwise not compiled"
        );
        Ok(())
    }

    fn has_un_bitnot(func: &ByteFunc) -> bool {
        func.ops
            .iter()
            .any(|op| matches!(op, Op::Un { op: UN_BITNOT, .. }))
    }

    fn assert_bit_not(source: &str, expected: u64, text: &str) -> Result<(), BaselineError> {
        assert_eq!(super::interpret(source)?, text, "{source}");
        let program = bytecode(source)?;
        let func = entry(&program)?;
        assert!(has_un_bitnot(func), "{source} ops {:?}", func.ops);
        let (value, _) = published(source)?;
        assert_eq!(value, expected, "{source}");
        Ok(())
    }

    fn unary_bitnot_arg() -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length: 1,
            ops: vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::Un {
                    dst: 1,
                    op: UN_BITNOT,
                    src: 0,
                },
                Op::Return { src: 1 },
            ],
            registers: 2,
            strict: true,
            arrow: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
        }
    }

    fn unary_plus_arg() -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length: 1,
            ops: vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::Un {
                    dst: 1,
                    op: UN_PLUS,
                    src: 0,
                },
                Op::Return { src: 1 },
            ],
            registers: 2,
            strict: true,
            arrow: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
        }
    }

    // ---- Tier 2 binary64 lowering -------------------------------------

    /// Deterministic sweep of the int32 domain plus its edges.
    fn int32_sweep() -> Vec<i32> {
        let mut cases = vec![
            0,
            1,
            -1,
            2,
            -2,
            3,
            -3,
            42,
            -42,
            i32::MAX,
            i32::MIN,
            i32::MAX - 1,
            i32::MIN + 1,
            1 << 30,
            -(1 << 30),
            (1 << 20) + 7,
            -((1 << 20) + 7),
            0x1234_5678,
            -0x1234_5678,
            0x7FFF_FFFF,
        ];
        for value in -2048..=2048 {
            cases.push(value);
        }
        let mut state = 0x243F_6A88_85A3_08D3_u64;
        for _ in 0..2000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            cases.push(i32::from_ne_bytes(
                u32::try_from(state & 0xFFFF_FFFF)
                    .unwrap_or(0)
                    .to_ne_bytes(),
            ));
        }
        cases
    }

    #[test]
    fn int32_to_binary64_is_exact_over_the_int32_domain() -> Result<(), BaselineError> {
        // The leaf has no `SCVTF`, so the widening is built from integer ops and
        // one `fsub`. It must reproduce `ToNumber` of the int32 for every value.
        let mut func = Function::new(1)?;
        let arg = func.arg(0)?;
        let widened = super::int32_to_float(&mut func, arg)?;
        func.set_return(widened)?;
        let code = super::publish(&Leaf {
            func,
            blinded: true,
        })?;
        let mut checked = 0_usize;
        for value in int32_sweep() {
            let argument = i64::from(value).cast_unsigned();
            let bits = ae_codegen::emulate(&code, &[argument])?;
            assert_eq!(bits, f64::from(value).to_bits(), "int32 {value}");
            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            assert_eq!(
                ae_codegen::execute(&code, &[argument])?,
                bits,
                "int32 {value}"
            );
            checked += 1;
        }
        assert!(checked > 4000, "sweep covered only {checked} values");
        Ok(())
    }

    /// `run_function` must compile the region and agree with Tier 0.
    fn assert_region_matches(source: &str, function: u32) -> Result<(), BaselineError> {
        let expected = super::interpret(source)?;
        let run = super::run_function(source, function, Tier1Options::default())?;
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.path, super::Tier1Path::Compiled, "{source}: {run:?}");
        assert_eq!(run.unsupported, None, "{source}");
        assert!(run.bailouts.is_empty(), "{source}: {:?}", run.bailouts);
        Ok(())
    }

    #[test]
    fn guarded_binary64_arithmetic_matches_the_interpreter() -> Result<(), BaselineError> {
        // Live-in registers reach the region as exact int32 guards, and the leaf
        // widens them to binary64 before the IEEE-754 op. Every case must
        // compile: a deopt would hide the arithmetic.
        for source in [
            "function f(a) { return a + 1.5 } f(3)",
            "function f(a) { return a + 1.25 } f(-1)",
            "function f(a) { return a - 0.25 } f(3)",
            "function f(a) { return a - 0.25 } f(-2147483648)",
            "function f(a) { return a * 0.5 } f(7)",
            "function f(a) { return a * 0.5 } f(-7)",
            "function f(a) { return -a * 0.5 } f(7)",
            "function f(a) { return a / 4 } f(3)",
            "function f(a) { return a / 8 } f(-1)",
            "function f(a) { return -a } f(3)",
            "function f(a) { return -a } f(0)",
            "function f(a) { return -(a + 0.5) } f(3)",
            "function f(a, b) { return a + b } f(1, 2)",
        ] {
            assert_region_matches(source, 1)?;
        }
        Ok(())
    }

    #[test]
    fn division_and_comparison_edges_stay_exact() -> Result<(), BaselineError> {
        for (source, expected) in [
            ("function f(a) { return a / 0 } f(3)", "Infinity"),
            ("function f(a) { return a / 0 } f(-3)", "-Infinity"),
            ("function f(a) { return 0 / a } f(0)", "NaN"),
            ("function f(a) { return a / 1e999 } f(3)", "0"),
            ("function f(a) { return +(a < 22) } f(21)", "1"),
            ("function f(a) { return +(a < 22) } f(22)", "0"),
            ("function f(a) { return +(a <= 22) } f(22)", "1"),
            ("function f(a) { return +(a > 22) } f(22)", "0"),
            ("function f(a) { return +(a >= 22) } f(22)", "1"),
            ("function f(a) { return +(a === 3) } f(3)", "1"),
            ("function f(a) { return +(a === 3) } f(4)", "0"),
            ("function f(a) { return +(a !== 3) } f(3)", "0"),
            ("function f(a) { return (a < 22) + 1 } f(21)", "2"),
            ("function f(a) { return (a > 22) * 2 } f(30)", "2"),
            ("function f(a) { return ~a } f(5)", "-6"),
            ("function f(a) { return ~a } f(-1)", "0"),
            ("function f(a) { return ~a } f(-2147483648)", "2147483647"),
        ] {
            assert_eq!(super::interpret(source)?, expected, "{source}");
            assert_region_matches(source, 1)?;
        }
        Ok(())
    }

    #[test]
    fn signed_zero_products_keep_their_sign() -> Result<(), BaselineError> {
        // `0 * -3` is `-0`; an integer-encoded product would publish `+0`.
        for source in [
            "function f(a, b) { return a * b } 1 / f(0, -3)",
            "function f(a, b) { return a * b } 1 / f(-3, 0)",
            "function f(a, b) { return a * b } 1 / f(0, 3)",
            "function f(a, b) { return a * b } 1 / f(0, 0)",
            "function f(a) { return a * a } 1 / f(0)",
            "function f(a, b) { return a * b } f(7, -3)",
        ] {
            let expected = super::interpret(source)?;
            let run = super::run_function(source, 1, Tier1Options::default())?;
            assert_eq!(run.outcome.value, expected, "{source}");
            assert_eq!(run.path, super::Tier1Path::Compiled, "{source}: {run:?}");
            assert!(run.bailouts.is_empty(), "{source}: {:?}", run.bailouts);
        }
        Ok(())
    }

    #[test]
    fn non_finite_constants_materialize() -> Result<(), BaselineError> {
        // `1e999` is the `Infinity` constant and `-0` keeps its sign bit. Both
        // were refused before the binary64 slice existed.
        assert_eq!(published("1e999 + 1.5")?.0, f64::INFINITY.to_bits());
        assert!(f64::from_bits(published("1e999 * 0")?.0).is_nan());
        assert_eq!(published("0 - 1e999")?.0, f64::NEG_INFINITY.to_bits());
        assert_eq!(published("0.0 + 0.0")?.0, 0.0_f64.to_bits());
        // `+0 * -0` is the signed zero a constant pair *can* publish: the
        // integer opcode refuses it (the JS result is not an exact `i64`) and
        // the binary64 path carries the sign.
        assert_eq!(published("0.0 * -0.0")?.0, (-0.0_f64).to_bits());
        assert_region_matches("function f(a) { return a * 1e999 } f(0)", 1)?;
        assert_region_matches("function f(a) { return a + 1e999 } f(3)", 1)?;
        Ok(())
    }

    #[test]
    fn remainder_regions_require_proven_operand_ranges() -> Result<(), BaselineError> {
        for source in [
            "function f(a) { return a % 2 } f(5)",
            "function f(a, b) { return a % b } f(5, 2)",
            "function f(a, b) { return a % b } f(-2147483648, -1)",
            "function f(a, b) { return a % b } f(12, 0)",
            "function f(a) { return a % (1 + 2) } f(-7)",
            "function f(a) { return 14 % a } f(5)",
        ] {
            assert_region_matches(source, 1)?;
        }
        // Neither a fractional divisor nor a wide dividend falls in the
        // int32 proof domain. Unproven binary64 pairs still decline.
        for source in [
            "function f(a) { return a % 2.5 } f(5)",
            "function f(a) { return a % 1e30 } f(3)",
        ] {
            let Err(reason) = super::tier1_function(source, 1)? else {
                return Err(BaselineError::Bytecode(format!("{source} was planned")));
            };
            assert!(
                matches!(reason, super::UnsupportedReason::InexactRemainder { .. }),
                "{source}: {reason:?}"
            );
            let run = super::run_function(source, 1, Tier1Options::default())?;
            assert_eq!(run.outcome.value, super::interpret(source)?, "{source}");
            assert_eq!(run.path, super::Tier1Path::Interpreted, "{source}");
            assert_eq!(run.unsupported, Some(reason), "{source}");
            assert!(run.bailouts.is_empty(), "{source}");
        }
        // A shorter suffix can take a wide constant as a live-in. The
        // int32 guard must reject it before any approximate math runs.
        let source = "function f(a) { return 1e30 % a } f(3)";
        let run = super::run_function(source, 1, Tier1Options::default())?;
        assert_eq!(run.outcome.value, super::interpret(source)?);
        assert_eq!(run.completed, 0, "{run:?}");
        assert!(!run.bailouts.is_empty(), "{run:?}");
        // A constant pair the expansion *can* reproduce stays published.
        assert_region_matches("function f(a) { return a + 4 % 3 } f(1)", 1)?;
        Ok(())
    }

    #[test]
    fn boolean_completions_keep_their_language_type() -> Result<(), BaselineError> {
        assert!(
            super::emit("1 < 2")?.is_none(),
            "raw integer ABI must refuse Boolean results"
        );
        for source in [
            "function f(a) { return a < 22 } f(20)",
            "function f(a) { return a === 3 } f(3)",
        ] {
            let run = super::run_function(source, 1, Tier1Options::default())?;
            assert_eq!(run.outcome.value, super::interpret(source)?, "{source}");
            assert_eq!(run.outcome.type_of, "boolean", "{source}");
            assert_eq!(run.path, super::Tier1Path::Compiled, "{source}");
            assert_eq!(run.completed, 1, "{source}");
        }
        Ok(())
    }

    #[test]
    fn float_operands_without_an_int32_proof_deopt() -> Result<(), BaselineError> {
        // A live-in wider than int32 has no exact widening, so the region must
        // bail at its guard instead of approximating the value.
        for source in [
            "function f(a) { return a + 1.5 } f(2147483648)",
            "function f(a) { return a * 0.5 } f(1e300)",
            "function f(a) { return a / 4 } f(0.1)",
        ] {
            let run = super::run_function(source, 1, Tier1Options::default())?;
            assert_eq!(run.outcome.value, super::interpret(source)?, "{source}");
            assert_eq!(run.path, super::Tier1Path::Interpreted, "{source}");
            assert!(!run.bailouts.is_empty(), "{source}: {run:?}");
        }
        Ok(())
    }

    /// `true` when two bit patterns are the same observable binary64 value.
    fn same_observable(left: u64, right: u64) -> bool {
        if f64::from_bits(left).is_nan() && f64::from_bits(right).is_nan() {
            return true;
        }
        left == right
    }
    #[test]
    #[allow(clippy::too_many_lines)]
    fn published_constant_pairs_match_ieee754_and_the_exact_remainder() -> Result<(), BaselineError>
    {
        // The straight-line path publishes only operand pairs it can reproduce.
        // Each published leaf is executed and decoded, then compared with the
        // exact binary64 result of the same operation: `%` uses
        // `number_remainder`, the `fmod` semantics Tier 0 runs.
        let mut rng = 0x1234_5678_9ABC_DEF0_u64;
        // (source literal, value). The non-integral and out-of-i64 entries are
        // the ones whose remainder expansion is often inexact.
        let mut pool: Vec<(&str, f64)> = vec![
            ("0", 0.0),
            ("1", 1.0),
            ("2", 2.0),
            ("3", 3.0),
            ("5", 5.0),
            ("7", 7.0),
            ("255", 255.0),
            ("1000", 1000.0),
            ("16777216", 16_777_216.0),
            ("16777217", 16_777_217.0),
            ("2147483647", 2_147_483_647.0),
            ("2147483646", 2_147_483_646.0),
            ("3.5", 3.5),
            ("0.1", 0.1),
            ("1e308", 1e308),
            ("1e21", 1e21),
            ("1e-6", 1e-6),
            ("5e-324", 5e-324),
            ("9007199254740991", 9_007_199_254_740_991.0),
        ];
        for value in 1..=32_i32 {
            pool.push((
                Box::leak(value.to_string().into_boxed_str()),
                f64::from(value),
            ));
        }
        let mut published = [0_u32; 5];
        let mut refused = 0_u32;
        let mut guarded = 0_u32;
        for index in 0..600_usize {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let (left_text, left_value) = pool[index % pool.len()];
            let (right_text, right_value) =
                pool[(index / 5 + usize::try_from(rng % 17).unwrap_or(0)) % pool.len()];
            for (slot, operator) in ["+", "-", "*", "/", "%"].into_iter().enumerate() {
                let source =
                    format!("function f() {{ return {left_text} {operator} ({right_text}) }}");
                let program = match super::tier1_function(&source, 1)? {
                    Ok(program) => program,
                    Err(super::UnsupportedReason::InexactRemainder { .. }) => {
                        assert_eq!(operator, "%", "{source} was refused");
                        refused += 1;
                        continue;
                    }
                    Err(reason) => {
                        return Err(BaselineError::Bytecode(format!(
                            "{source} was refused: {reason}"
                        )));
                    }
                };
                if program.plan().args != 0 {
                    // One operand fell outside the suffix and became an int32
                    // guard, which the region differential measures. Only the
                    // zero-argument leaves are constant-pair evidence here.
                    guarded += 1;
                    continue;
                }
                let bits = ae_codegen::emulate(program.code(), &[])
                    .map_err(|error| BaselineError::Bytecode(format!("{source}: {error}")))?;
                #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
                assert_eq!(ae_codegen::execute(program.code(), &[])?, bits, "{source}");
                let actual = match program.plan().result {
                    ae_js_vm::jit::LeafResult::Boolean => {
                        return Err(BaselineError::Bytecode(format!(
                            "numeric expression returned a Boolean: {source}"
                        )));
                    }
                    // A numeric expression always contains arithmetic, so a
                    // guarded-value result only appears for non-numeric shapes.
                    ae_js_vm::jit::LeafResult::Undefined
                    | ae_js_vm::jit::LeafResult::Null
                    | ae_js_vm::jit::LeafResult::ConstantString(_)
                    | ae_js_vm::jit::LeafResult::Guard(_)
                    | ae_js_vm::jit::LeafResult::NegatedGuard(_)
                    | ae_js_vm::jit::LeafResult::Deferred(_) => {
                        return Err(BaselineError::Bytecode(format!(
                            "numeric expression returned non-numeric value: {source}"
                        )));
                    }
                    ae_js_vm::jit::LeafResult::Float => bits,
                    #[allow(clippy::cast_precision_loss)]
                    ae_js_vm::jit::LeafResult::Integer => (bits.cast_signed() as f64).to_bits(),
                };
                let expected = match operator {
                    "+" => (left_value + right_value).to_bits(),
                    "-" => (left_value - right_value).to_bits(),
                    "*" => (left_value * right_value).to_bits(),
                    "/" => (left_value / right_value).to_bits(),
                    _ => super::number_remainder(left_value.to_bits(), right_value.to_bits()),
                };
                assert!(
                    same_observable(actual, expected),
                    "{source}: {actual:#018x} != {expected:#018x}"
                );
                published[slot] += 1;
            }
        }
        assert!(
            published.iter().all(|count| *count > 10),
            "a published operator is missing: {published:?}"
        );
        assert!(refused > 0, "no remainder pair was refused as inexact");
        assert!(
            guarded > 0,
            "no constant pair fell back to a guarded region"
        );

        // A negative constant operand is a `Un` before the region's guards, so
        // the whole-entry path is the one that can publish it. The sign of a
        // zero remainder is the point: `-4 % 2` is `-0`, not `+0`.
        // `-Infinity * 0` is NaN on both hosts, but x86-64 SSE produces the
        // negative-sign QNaN (0xFFF8...) where AArch64 `fmul` produces the
        // positive canonical NaN; the observable JS value is NaN either way.
        let nan_bits = if cfg!(target_arch = "x86_64") {
            0xFFF8_0000_0000_0000
        } else {
            f64::NAN.to_bits()
        };
        for (source, expected) in [
            ("-4 % 2", (-0.0_f64).to_bits()),
            ("4 % -2", 0.0_f64.to_bits()),
            ("-5 % 2", (-1.0_f64).to_bits()),
            ("5 % -2", 1.0_f64.to_bits()),
            ("-0.0 + 0.0", 0.0_f64.to_bits()),
            ("-0.0 + -0.0", (-0.0_f64).to_bits()),
            ("0.0 - 0.0", 0.0_f64.to_bits()),
            ("-0.0 - 0.0", (-0.0_f64).to_bits()),
            ("-1e999 * 0", nan_bits),
        ] {
            match eval(source)? {
                Outcome::Emitted { value, .. } => {
                    let integer =
                        super::exact_i64(f64::from_bits(expected)).map(i64::cast_unsigned);
                    assert!(
                        value == expected || integer == Some(value),
                        "{source}: {value:#018x} is neither {expected:#018x} nor its integer form"
                    );
                }
                Outcome::Deoptimized { value } => {
                    return Err(BaselineError::Bytecode(format!(
                        "{source} interpreted {value}"
                    )));
                }
            }
        }
        Ok(())
    }
}
