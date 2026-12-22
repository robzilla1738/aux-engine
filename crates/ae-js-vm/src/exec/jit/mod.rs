//! Loop on-stack replacement (OSR) for the Tier 0 interpreter.
//!
//! Spec: SPEC.md §14 — "Bidirectional OSR & Deopt: Seamless tier-up (including
//! loop OSR) and deoptimization across all 4 tiers with exact frame
//! reconstruction". This module is the Tier 0 half of the Tier 0 → Tier 1
//! loop edge: the interpreter counts a bytecode loop's backedges, and when a
//! loop crosses [`OsrConfig::loop_threshold`] it asks the installed
//! [`LoopCompiler`] for a compiled *loop body*.
//!
//! # What is compiled
//!
//! A backedge is a `Jump`/`JumpIf` whose destination is not after the jump.
//! The loop interval is `[header, backedge]`. The compiled unit is one
//! iteration of the body, not the whole loop: the header test stays inside the
//! interpreter, so the branch that leaves the loop keeps exact ECMAScript
//! `ToBoolean`/relational semantics. When the interpreter's program counter
//! reaches the compiled body's first opcode the driver runs the compiled
//! iteration instead of interpreting the body, then resumes the interpreter at
//! the backedge. The loop exits when the header test takes its exit branch;
//! that branch is recorded as [`OsrReport::exits`].
//!
//! # Frame reconstruction
//!
//! The compiled body is a pure function of the frame's live state, and the
//! state is read from the interpreter at the body entry, never assumed:
//!
//! * [`Input::Register`] is the frame register file, read through
//!   [`Interp::read_reg`](crate::exec::Interp).
//! * [`Input::Name`] is an identifier binding. Its entry guard inspects only
//!   initialized declarative bindings and own global data properties. All
//!   destinations must be writable. A `with` object, an accessor, or an unresolvable name is
//!   rejected with a typed [`DeoptReason`].
//! * Every input must already hold a JavaScript Number ([`value::as_f64`]);
//!   otherwise the loop returns to the interpreter with
//!   [`DeoptReason::InputNotNumber`] *before* the body runs.
//!
//! Values are exchanged as IEEE-754 binary64 bit patterns. The interpreter
//! stores small integers as `TAG_INT` immediates, so [`Interp::jit_try_enter`]
//! converts to `f64` on the way in and [`Val::number`] canonicalizes on the way
//! out — a deopt therefore never observes a half-converted register.
//!
//! # Deopt
//!
//! No deopt is silent. A loop that cannot be compiled is recorded once in
//! [`OsrReport::unsupported`] with an [`Unsupported`] reason and is never
//! retried. A compiled loop that cannot continue is recorded in
//! [`OsrReport::deopts`] with a [`DeoptReason`], is removed from the active
//! set, and resumes interpretation at the exact opcode the interpreter would
//! have executed.
//!
//! # Limits
//!
//! Loops containing other backedges, loops whose body has control flow (an `if`, `break`,
//! `continue`, or a trailing `do … while` test), calls, property access, and
//! non-numeric operators stay interpreted; each is refused once with a typed
//! [`Unsupported`] reason and never retried. A refused loop costs one
//! classification, not one execution.
//!
//! The compiled body is entered on the *next* arrival at its first opcode
//! after the threshold is crossed. Compiling at the backedge and entering
//! there would need the body-entry state, which the backedge does not have:
//! the header test sits between them and may write registers. Entering at the
//! body's own pc keeps every read interpreter-exact.
//!
//! # One gate
//!
//! [`deopt`](crate::exec::jit::deopt) adds the guarded straight-line region.
//! It shares this module's [`JitState`] and is entered by the same
//! [`Interp::jit_try_enter`] call in the interpreter driver: the region is
//! consulted first, and loop OSR second. A region deopt reported there leaves
//! the loop-OSR active set intact, so a loop in the same evaluation can still
//! enter a compiled body.

use std::fmt;
use std::time::Instant;

use ae_js_bytecode::Program;

use crate::cell::{BIND_IMPORT, KIND_ORDINARY, Key};
use crate::exec::exec_run::{ChainSeen, fail_gc};
use crate::exec::{Fail, Interp, Val};
use crate::value;

pub(crate) mod deopt;
pub(crate) mod property_cache;

pub use deopt::{
    Bailout, BailoutReason, Guard, GuardSite, LeafResult, RegionExecutionReport, SnapshotSlot,
    SnapshotValue, StoreSite, Tier1Execution, Tier1Executor, Tier1Options, Tier1Region,
    ValueSource,
};
pub use property_cache::{
    POLYMORPHIC_LIMIT, PropertyCacheReport, PropertyCacheState, PropertySiteKind,
};

/// Per-epoch script-execution telemetry collected while a page trace session
/// is active. Only actual execution of published native code is timed; JIT
/// compilation is measured separately and excluded from interpreted time.
#[derive(Debug, Default)]
pub(crate) struct ScriptTelemetry {
    pub(crate) active: bool,
    pub(crate) depth: u32,
    pub(crate) native_ns: u64,
    pub(crate) native_calls: u64,
    pub(crate) native_loop_calls: u64,
    pub(crate) native_region_calls: u64,
    pub(crate) jit_compile_ns: u64,
    pub(crate) interpreted_steps: u64,
}

impl ScriptTelemetry {
    pub(crate) fn add_native_loop(&mut self, elapsed_ns: u64) {
        self.native_ns = self.native_ns.saturating_add(elapsed_ns);
        self.native_calls = self.native_calls.saturating_add(1);
        self.native_loop_calls = self.native_loop_calls.saturating_add(1);
    }

    pub(crate) fn add_native_region(&mut self, elapsed_ns: u64) {
        self.native_ns = self.native_ns.saturating_add(elapsed_ns);
        self.native_calls = self.native_calls.saturating_add(1);
        self.native_region_calls = self.native_region_calls.saturating_add(1);
    }

    pub(crate) fn add_compile(&mut self, elapsed_ns: u64) {
        self.jit_compile_ns = self.jit_compile_ns.saturating_add(elapsed_ns);
    }

    pub(crate) fn count_interpreted_step(&mut self) {
        if self.active {
            self.interpreted_steps = self.interpreted_steps.saturating_add(1);
        }
    }

    pub(crate) fn reset(&mut self, active: bool) {
        self.active = active;
        self.native_ns = 0;
        self.native_calls = 0;
        self.native_loop_calls = 0;
        self.native_region_calls = 0;
        self.jit_compile_ns = 0;
        self.interpreted_steps = 0;
    }
}

/// Backedges a loop takes before a compiler is consulted.
pub const DEFAULT_LOOP_THRESHOLD: u32 = 8;

/// Loop-OSR tuning knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsrConfig {
    /// Backedge count that triggers compilation. `0` is treated as `1`.
    pub loop_threshold: u32,
}

impl Default for OsrConfig {
    fn default() -> Self {
        Self {
            loop_threshold: DEFAULT_LOOP_THRESHOLD,
        }
    }
}

/// Why a loop body was refused at compile time.
///
/// A refusal is a reported state, never an approximation: the loop keeps
/// running in the interpreter and the reason is kept in
/// [`OsrReport::unsupported`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
    /// The loop body span is empty.
    EmptyBody,
    /// Another loop backedge lies inside this loop.
    NestedLoop,
    /// A branch inside the loop header or body keeps the span non-linear.
    ControlFlow {
        /// Opcode index of the branch.
        pc: u32,
    },
    /// An opcode outside the pure numeric body subset.
    BodyOp {
        /// Opcode index of the rejected opcode.
        pc: u32,
        /// Coarse name of the opcode family.
        op: &'static str,
    },
    /// A memoized reference value is used as a number.
    ReferenceValue {
        /// Opcode index that consumed the reference.
        pc: u32,
    },
    /// The body reads more values than the leaf ABI can pass (8).
    TooManyInputs {
        /// Requested input count.
        count: usize,
    },
    /// The body produces more values than the compile budget allows.
    TooManyValues {
        /// Requested value count.
        count: usize,
    },
    /// A register index is outside the function's frame.
    RegisterOutOfRange {
        /// Rejected register.
        reg: u32,
    },
    /// The backedge or header is not an opcode of the requesting function.
    BadSpan,
    /// `ae-codegen` rejected the leaf.
    Codegen(String),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBody => write!(formatter, "empty loop body"),
            Self::NestedLoop => write!(formatter, "nested loop"),
            Self::ControlFlow { pc } => write!(formatter, "control flow at pc {pc}"),
            Self::BodyOp { pc, op } => write!(formatter, "{op} at pc {pc}"),
            Self::ReferenceValue { pc } => write!(formatter, "reference value at pc {pc}"),
            Self::TooManyInputs { count } => write!(formatter, "{count} inputs (max 8)"),
            Self::TooManyValues { count } => write!(formatter, "{count} values"),
            Self::RegisterOutOfRange { reg } => write!(formatter, "register r{reg} out of range"),
            Self::BadSpan => write!(formatter, "loop span outside the function"),
            Self::Codegen(message) => write!(formatter, "codegen: {message}"),
        }
    }
}

/// Why a compiled loop body returned to the interpreter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeoptReason {
    /// An input register or binding did not hold a Number.
    InputNotNumber {
        /// Register (`rN`) or binding name.
        input: String,
    },
    /// A named input did not resolve to a binding or a global property.
    UnresolvedName {
        /// Identifier text.
        name: String,
    },
    /// A named input resolved to a `with` object or another non-global
    /// object environment, whose property access can run script.
    ObjectEnvironment {
        /// Identifier text.
        name: String,
    },
    /// A named input resolved to a non-writable or accessor global property.
    GlobalProperty {
        /// Identifier text.
        name: String,
    },
    /// A binding was uninitialized, imported, or immutable on a write.
    BindingRead {
        /// Identifier text.
        name: String,
    },
    /// The compiled leaves refused to run.
    LeafFailure {
        /// Underlying codegen failure.
        message: String,
    },
}

impl fmt::Display for DeoptReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputNotNumber { input } => write!(formatter, "{input} is not a number"),
            Self::UnresolvedName { name } => write!(formatter, "{name} is not defined"),
            Self::ObjectEnvironment { name } => {
                write!(formatter, "{name} resolves to an object environment")
            }
            Self::GlobalProperty { name } => {
                write!(formatter, "{name} is not a writable global data property")
            }
            Self::BindingRead { name } => write!(formatter, "binding {name} is unavailable"),
            Self::LeafFailure { message } => write!(formatter, "leaf failed: {message}"),
        }
    }
}

/// One value the compiled body reads when it is entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Frame register.
    Register(u32),
    /// Identifier binding, by constant-pool index.
    Name(u32),
}

/// Where a produced value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueRef {
    /// Value returned by the compiled leaf at this index.
    Produced(u32),
    /// Incoming value at this index.
    Input(u32),
    /// IEEE-754 binary64 bits known at compile time.
    Number(u64),
}

/// One value the compiled iteration writes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Frame register receives `value`.
    Register {
        /// Destination register.
        reg: u32,
        /// Value to store.
        value: ValueRef,
    },
    /// Identifier binding receives `value`.
    Name {
        /// Constant-pool index of the identifier.
        name: u32,
        /// Value to store.
        value: ValueRef,
    },
    /// Frame register receives the memoized reference capsule of `name`
    /// (`ResolveNameRef`).
    Reference {
        /// Destination register.
        reg: u32,
        /// Constant-pool index of the identifier.
        name: u32,
    },
    /// The frame completion value is replaced.
    Completion(ValueRef),
}

/// The header branch that leaves the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitTest {
    /// Opcode index of the branch.
    pub test: u32,
    /// Destination taken when the loop is done.
    pub exit: u32,
}

/// Which engine ran the compiled bytes for the latest iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// The bytes were published with W^X and executed on this thread.
    Machine,
    /// The host cannot publish JIT pages, so the same bytes were decoded in
    /// safe Rust by `ae_codegen::emulate`.
    Emulated,
}

/// One compiled loop body.
///
/// The interpreter owns when it is entered and what its results mean; the
/// compiler owns the bytecode analysis and the emitted leaves.
pub trait CompiledLoop: fmt::Debug {
    /// First opcode of the compiled body. Entry happens exactly here.
    fn body_start(&self) -> u32;

    /// Header branch that leaves the loop, when the loop has one.
    fn exit_test(&self) -> Option<ExitTest>;

    /// Values read at entry, in argument order.
    fn inputs(&self) -> &[Input];

    /// Values written after the iteration, in source order.
    fn outputs(&self) -> &[Output];

    /// Number of compiled leaves.
    fn leaves(&self) -> usize;

    /// Total emitted bytes across every leaf.
    fn code_bytes(&self) -> usize;

    /// Runs one iteration. `arguments` has one entry per [`Self::inputs`]
    /// entry, each an IEEE-754 binary64 bit pattern. The result has one entry
    /// per [`ValueRef::Produced`] the outputs mention.
    ///
    /// # Errors
    /// The compiled bytes could not be executed or decoded.
    fn run(&self, arguments: &[u64]) -> Result<Vec<u64>, String>;

    /// Engine that ran the last [`Self::run`] call.
    fn engine(&self) -> Engine;
}

/// Compiles loop bodies into executable leaves.
///
/// Implemented by `ae_jit`; a realm with no compiler never counts backedges.
pub trait LoopCompiler: fmt::Debug {
    /// Classifies and compiles one loop interval.
    fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile;
}

/// One discovered loop interval.
#[derive(Debug, Clone, Copy)]
pub struct LoopRequest<'a> {
    /// Index of the bytecode function in the realm program.
    pub function: u32,
    /// Backedge destination.
    pub header: u32,
    /// Opcode index of the backedge itself.
    pub backedge: u32,
    /// Opcodes of the whole function.
    pub ops: &'a [ae_js_bytecode::Op],
    /// Constant pool of the whole program.
    pub constants: &'a [ae_js_bytecode::Constant],
}

/// Result of asking a [`LoopCompiler`] about one loop.
#[derive(Debug)]
pub enum LoopCompile {
    /// The body is compiled and ready to enter.
    Compiled(Box<dyn CompiledLoop>),
    /// The body is outside the compiler's subset. The loop stays interpreted.
    Unsupported(Unsupported),
}

/// One compiled loop in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopRecord {
    /// Bytecode function index.
    pub function: u32,
    /// Backedge destination.
    pub header: u32,
    /// First opcode of the compiled body.
    pub body_start: u32,
    /// Opcode index of the backedge.
    pub backedge: u32,
    /// Inputs read at entry.
    pub inputs: usize,
    /// Outputs written after the iteration.
    pub outputs: usize,
    /// Compiled leaves.
    pub leaves: usize,
    /// Emitted bytes.
    pub code_bytes: usize,
    /// Compiled iterations that ran.
    pub iterations: u64,
}

/// One refused loop in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedRecord {
    /// Bytecode function index.
    pub function: u32,
    /// Backedge destination.
    pub header: u32,
    /// Opcode index of the backedge.
    pub backedge: u32,
    /// Why the body was refused.
    pub reason: Unsupported,
}

/// One deopt in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeoptRecord {
    /// Bytecode function index.
    pub function: u32,
    /// Opcode index of the backedge.
    pub backedge: u32,
    /// Why the compiled loop returned to the interpreter.
    pub reason: DeoptReason,
}

/// Everything the Tier 0 OSR machinery observed since the last reset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsrReport {
    /// Compiled loops, in discovery order.
    pub loops: Vec<LoopRecord>,
    /// Refused loops, one per loop.
    pub unsupported: Vec<UnsupportedRecord>,
    /// Runtime deopts, in the order they happened.
    pub deopts: Vec<DeoptRecord>,
    /// Times a compiled body was entered.
    pub entries: u64,
    /// Compiled iterations that ran.
    pub iterations: u64,
    /// Compiled iterations whose bytes were decoded in safe Rust because the
    /// host has no executable JIT page.
    pub emulated_iterations: u64,
    /// Loops whose header exit branch was taken.
    pub exits: u64,
}

/// One compiled loop body that entry can select.
struct Active {
    function: u32,
    body_start: u32,
    backedge: u32,
    exit: Option<ExitTest>,
    compiled: Box<dyn CompiledLoop>,
    header: u32,
    record: Option<usize>,
}

impl Active {
    fn report_index(&mut self, report: &mut OsrReport) -> usize {
        *self.record.get_or_insert_with(|| {
            let index = report.loops.len();
            report.loops.push(LoopRecord {
                function: self.function,
                header: self.header,
                body_start: self.body_start,
                backedge: self.backedge,
                inputs: self.compiled.inputs().len(),
                outputs: self.compiled.outputs().len(),
                leaves: self.compiled.leaves(),
                code_bytes: self.compiled.code_bytes(),
                iterations: 0,
            });
            index
        })
    }
}

/// One loop's backedge counter.
struct Hits {
    function: u32,
    backedge: u32,
    hits: u32,
}

/// A loop has one decision; it is never recompiled or re-refused.
type LoopKey = (u32, u32, u32);

/// Per-realm OSR state. Moved into the interpreter for one evaluation epoch
/// and back out afterwards, so a report survives the epoch.
#[derive(Default)]
pub struct JitState {
    config: OsrConfig,
    compiler: Option<Box<dyn LoopCompiler>>,
    first_function: usize,
    hits: Vec<Hits>,
    decided: Vec<LoopKey>,
    active: Vec<Active>,
    report: OsrReport,
    /// Guarded straight-line regions installed for one evaluation epoch.
    regions: Vec<deopt::RegionState>,
    region_bailouts: Vec<Bailout>,
    region_max_frames: u32,
}

impl fmt::Debug for JitState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JitState")
            .field("config", &self.config)
            .field("compiler", &self.compiler)
            .field("active", &self.active.len())
            .field("regions", &self.regions.len())
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

impl JitState {
    /// Installs the compiler used for every later loop decision.
    pub fn set_compiler(&mut self, compiler: Box<dyn LoopCompiler>) {
        self.set_compiler_from(compiler, 0);
    }

    pub(crate) fn set_compiler_from(&mut self, compiler: Box<dyn LoopCompiler>, first: usize) {
        self.clear_compiler();
        self.first_function = first;
        self.compiler = Some(compiler);
    }

    /// Removes the compiler and every loop decision. Backedge counting stops.
    pub fn clear_compiler(&mut self) {
        self.compiler = None;
        self.hits.clear();
        self.decided.clear();
        self.active.clear();
    }

    /// Replaces the tuning knobs.
    pub fn set_config(&mut self, config: OsrConfig) {
        self.config = config;
    }

    /// Current tuning knobs.
    #[must_use]
    pub fn config(&self) -> OsrConfig {
        self.config
    }

    /// Report so far.
    #[must_use]
    pub fn report(&self) -> &OsrReport {
        &self.report
    }

    /// Takes the report, leaving an empty one in its place.
    pub fn take_report(&mut self) -> OsrReport {
        // After a drain, a previously compiled body earns a fresh record
        // on its next entry. A new loop can safely reuse its former index.
        for active in &mut self.active {
            active.record = None;
        }
        std::mem::take(&mut self.report)
    }

    fn enabled(&self) -> bool {
        self.compiler.is_some()
    }

    fn threshold(&self) -> u32 {
        self.config.loop_threshold.max(1)
    }

    fn is_decided(&self, key: LoopKey) -> bool {
        self.decided.contains(&key)
    }

    fn count_hit(&mut self, function: u32, backedge: u32) -> u32 {
        for entry in &mut self.hits {
            if entry.function == function && entry.backedge == backedge {
                entry.hits = entry.hits.saturating_add(1);
                return entry.hits;
            }
        }
        self.hits.push(Hits {
            function,
            backedge,
            hits: 1,
        });
        1
    }

    /// Records a discovered loop and asks the compiler about it exactly once.
    fn discover(&mut self, function: u32, header: u32, backedge: u32, program: &Program) {
        let key = (function, header, backedge);
        if self.is_decided(key) {
            return;
        }
        let Some(compiler) = self.compiler.as_deref() else {
            return;
        };
        self.decided.push(key);
        let Some(func) = program.functions.get(value::u32_as_usize(function)) else {
            self.report.unsupported.push(UnsupportedRecord {
                function,
                header,
                backedge,
                reason: Unsupported::BadSpan,
            });
            return;
        };
        let request = LoopRequest {
            function,
            header,
            backedge,
            ops: &func.ops,
            constants: &program.constants,
        };
        match compiler.compile(&request) {
            LoopCompile::Compiled(compiled) => {
                let mut active = Active {
                    function,
                    header,
                    body_start: compiled.body_start(),
                    backedge,
                    exit: compiled.exit_test(),
                    compiled,
                    record: None,
                };
                active.report_index(&mut self.report);
                self.active.push(active);
            }
            LoopCompile::Unsupported(reason) => {
                self.report.unsupported.push(UnsupportedRecord {
                    function,
                    header,
                    backedge,
                    reason,
                });
            }
        }
    }

    fn note_backedge(
        &mut self,
        function: u32,
        header: u32,
        backedge: u32,
        program: &Program,
        measure_compile: bool,
    ) -> Option<u64> {
        let key = (function, header, backedge);
        if value::u32_as_usize(function) < self.first_function
            || self.is_decided(key)
            || self
                .active
                .iter()
                .any(|active| active.function == function && active.backedge == backedge)
        {
            return None;
        }
        if self.count_hit(function, backedge) < self.threshold() {
            return None;
        }
        self.compiler.as_ref()?;
        let started = (measure_compile && self.enabled()).then(Instant::now);
        self.discover(function, header, backedge, program);
        started.map(|started| u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX))
    }

    fn note_exit(&mut self, function: u32, test: u32, target: u32) {
        for active in &self.active {
            if active.function != function {
                continue;
            }
            let Some(exit) = active.exit else {
                continue;
            };
            if exit.test == test && exit.exit == target {
                self.report.exits = self.report.exits.saturating_add(1);
                return;
            }
        }
    }

    fn deopt(&mut self, index: usize, reason: DeoptReason) {
        if let Some(active) = self.active.get(index) {
            self.report.deopts.push(DeoptRecord {
                function: active.function,
                backedge: active.backedge,
                reason,
            });
        }
        self.active.remove(index);
    }

    fn count_iteration(&mut self, index: usize, engine: Engine) {
        if let Some(active) = self.active.get_mut(index) {
            let index = active.report_index(&mut self.report);
            if let Some(record) = self.report.loops.get_mut(index) {
                record.iterations = record.iterations.saturating_add(1);
            }
        }
        self.report.entries = self.report.entries.saturating_add(1);
        self.report.iterations = self.report.iterations.saturating_add(1);
        if engine == Engine::Emulated {
            self.report.emulated_iterations = self.report.emulated_iterations.saturating_add(1);
        }
    }
}

/// One resolved identifier slot used by a compiled iteration.
struct Capsule<'gc> {
    name: u32,
    base: Val<'gc>,
    value: Val<'gc>,
}

impl<'gc> Interp<'gc> {
    /// Observes one control transfer. Called by `Interp::jump` after the frame
    /// program counter moved to `target`; `from` is the already-advanced
    /// program counter, so the branch itself sits at `from - 1`.
    pub(crate) fn jit_after_jump(&mut self, from: usize, target: u32) -> Result<(), Fail<'gc>> {
        if !self.jit.enabled() || self.prefix_stop.is_some() {
            return Ok(());
        }
        let Some(op_pc) = u32::try_from(from.saturating_sub(1)).ok() else {
            return Ok(());
        };
        let Some(function) = self.frames.last().map(|frame| frame.func) else {
            return Ok(());
        };
        if target <= op_pc {
            // `header` is the backedge destination. A jump to itself is its
            // own header and is refused by the compiler, not by the counter.
            if let Some(compile_ns) = self.jit.note_backedge(
                function,
                target,
                op_pc,
                &self.program,
                self.script_telemetry.active,
            ) {
                self.script_telemetry.add_compile(compile_ns);
            }
        } else {
            self.jit.note_exit(function, op_pc, target);
        }
        Ok(())
    }

    /// Runs a compiled loop iteration when the program counter sits exactly on
    /// the compiled body's first opcode.
    ///
    /// `Ok(true)` means the body was replaced by compiled code and the frame
    /// program counter now sits on the backedge. `Ok(false)` means the
    /// interpreter must execute the opcode itself — either no compiled loop is
    /// entered here, or the loop deopted and was reported.
    pub(crate) fn jit_try_enter(&mut self) -> Result<bool, Fail<'gc>> {
        if self.prefix_stop.is_some() {
            return Ok(false);
        }
        // The guarded straight-line region is consulted first; `None` means it
        // does not apply at this pc, so the loop-OSR active set gets its turn.
        if let Some(entered) = self.jit_try_region()? {
            return Ok(entered);
        }
        if self.jit.active.is_empty() {
            return Ok(false);
        }
        let (function, pc) = match self.frames.last() {
            Some(frame) => (frame.func, u32::try_from(frame.pc).unwrap_or(u32::MAX)),
            None => return Ok(false),
        };
        let Some(index) = self
            .jit
            .active
            .iter()
            .position(|active| active.function == function && active.body_start == pc)
        else {
            return Ok(false);
        };

        let inputs = self.jit.active[index].compiled.inputs().to_vec();
        let outputs = self.jit.active[index].compiled.outputs().to_vec();
        let backedge = self.jit.active[index].backedge;
        let body_start = self.jit.active[index].body_start;

        // Resolve every named input/output once, then read the inputs. Nothing
        // is written before this phase completes, so a deopt reconstructs the
        // frame state the interpreter already has.
        let mut capsules: Vec<Capsule<'gc>> = Vec::new();
        for name in Self::jit_names(&inputs, &outputs) {
            let writing = outputs
                .iter()
                .any(|output| matches!(output, Output::Name { name: dest, .. } if *dest == name));
            match self.jit_capsule(name, writing)? {
                Ok(capsule) => capsules.push(capsule),
                Err(reason) => {
                    self.jit.deopt(index, reason);
                    return Ok(false);
                }
            }
        }

        let mut arguments: Vec<u64> = Vec::with_capacity(inputs.len());
        for input in &inputs {
            match *input {
                Input::Register(reg) => {
                    let value = self.read_reg(reg)?;
                    let Some(number) = value::as_f64(value.raw_bits()) else {
                        self.jit.deopt(
                            index,
                            DeoptReason::InputNotNumber {
                                input: format!("r{reg}"),
                            },
                        );
                        return Ok(false);
                    };
                    arguments.push(number.to_bits());
                }
                Input::Name(name) => {
                    let text = self.const_str(name)?;
                    let Some(capsule) = capsules.iter().find(|capsule| capsule.name == name) else {
                        self.jit
                            .deopt(index, DeoptReason::UnresolvedName { name: text });
                        return Ok(false);
                    };
                    let Some(number) = value::as_f64(capsule.value.raw_bits()) else {
                        self.jit
                            .deopt(index, DeoptReason::InputNotNumber { input: text });
                        return Ok(false);
                    };
                    arguments.push(number.to_bits());
                }
            }
        }

        let engine = self.jit.active[index].compiled.engine();
        let timed = engine == Engine::Machine && self.script_telemetry.active;
        let started = timed.then(Instant::now);
        let run_result = self.jit.active[index].compiled.run(&arguments);
        let elapsed_ns =
            started.map(|started| u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        let values = match run_result {
            Ok(values) => values,
            Err(message) => {
                self.jit.deopt(index, DeoptReason::LeafFailure { message });
                return Ok(false);
            }
        };
        if let Some(elapsed_ns) = elapsed_ns {
            self.script_telemetry.add_native_loop(elapsed_ns);
        }

        // Materialize every produced value before writing anything: the writes
        // then cannot fail between outputs except for a real script throw.
        let mut materialized: Vec<Val<'gc>> = Vec::with_capacity(outputs.len());
        for output in &outputs {
            let reference = match output {
                Output::Register { value, .. }
                | Output::Name { value, .. }
                | Output::Completion(value) => value,
                Output::Reference { .. } => {
                    materialized.push(Val::undef());
                    continue;
                }
            };
            let Some(number) = Self::jit_value(*reference, &values, &arguments) else {
                self.jit.deopt(
                    index,
                    DeoptReason::LeafFailure {
                        message: "produced value missing".to_owned(),
                    },
                );
                return Ok(false);
            };
            materialized.push(Val::number(number));
        }

        for (output, value) in outputs.iter().zip(materialized) {
            match output {
                Output::Register { reg, .. } => self.write_reg(*reg, value)?,
                Output::Name { name, .. } => {
                    let text = self.const_str(*name)?;
                    let Some(capsule) = capsules.iter().find(|capsule| capsule.name == *name)
                    else {
                        return Err(crate::exec::host("osr binding capsule missing"));
                    };
                    self.set_name_ref(&text, capsule.base, value)?;
                }
                Output::Reference { reg, name } => {
                    let Some(capsule) = capsules.iter().find(|capsule| capsule.name == *name)
                    else {
                        return Err(crate::exec::host("osr reference capsule missing"));
                    };
                    self.write_reg(*reg, capsule.base)?;
                }
                Output::Completion(_) => {
                    let frame = self
                        .frames
                        .last_mut()
                        .ok_or_else(|| crate::exec::host("no frame"))?;
                    frame.completion = value;
                }
            }
        }

        let engine = self.jit.active[index].compiled.engine();
        self.jit.count_iteration(index, engine);
        let frame = self
            .frames
            .last_mut()
            .ok_or_else(|| crate::exec::host("no frame"))?;
        frame.pc = usize::try_from(backedge).unwrap_or(usize::MAX);
        let body_len = u64::from(backedge.saturating_sub(body_start).saturating_add(1));
        self.fuel = self.fuel.saturating_sub(body_len);
        Ok(true)
    }

    /// Identifier pool indices read or written by one compiled iteration.
    fn jit_names(inputs: &[Input], outputs: &[Output]) -> Vec<u32> {
        let mut names = Vec::new();
        for input in inputs {
            if let Input::Name(name) = *input
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        for output in outputs {
            let name = match output {
                Output::Name { name, .. } | Output::Reference { name, .. } => Some(*name),
                Output::Register { .. } | Output::Completion(_) => None,
            };
            if let Some(name) = name
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        names
    }

    /// Spec: ECMA-262 §9.1.2.1 and §9.1.1.4. Probe the lexical chain
    /// without performing HasBinding on a with-object or proxy. The
    /// interpreter will perform any observable lookup once after bailout.
    /// Validate all write permissions before committing a single result.
    fn jit_capsule(
        &mut self,
        name: u32,
        writing: bool,
    ) -> Result<Result<Capsule<'gc>, DeoptReason>, Fail<'gc>> {
        let text = self.const_str(name)?;
        let mut current = self.envs.last().copied();
        let mut seen = ChainSeen::new();
        while let Some(env) = current {
            if seen.visit(env.compressed().raw()) {
                return Ok(Err(DeoptReason::UnresolvedName { name: text }));
            }
            let object = self.scope.get(env).map_err(fail_gc)?;
            if object.with_obj() {
                return Ok(Err(DeoptReason::ObjectEnvironment { name: text }));
            }
            if let Some(binding) = object
                .bindings_slice()
                .iter()
                .find(|binding| binding.name == text)
            {
                if !binding.initialized
                    || binding.kind == BIND_IMPORT
                    || (writing && !binding.mutable)
                {
                    return Ok(Err(DeoptReason::BindingRead { name: text }));
                }
                let value = self
                    .scope
                    .resolve_field(&binding.slot.edge)
                    .map_err(fail_gc)?;
                return Ok(Ok(Capsule {
                    name,
                    base: Val::from_cell(env),
                    value: value.map_or_else(|| Val::bits(binding.slot.imm), Val::from_cell),
                }));
            }
            current = self.scope.resolve_field(object.parent()).map_err(fail_gc)?;
        }
        let global = match self.frames.last().and_then(|frame| frame.callee.cell) {
            Some(callee) => self.realm_global_of(callee)?.unwrap_or(self.global),
            None => self.global,
        };
        let object = self.scope.get(global).map_err(fail_gc)?;
        if object.kind() != KIND_ORDINARY {
            return Ok(Err(DeoptReason::ObjectEnvironment { name: text }));
        }
        let Some(property) = object
            .props()
            .iter()
            .find(|property| matches!(&property.key, Key::Str(key) if *key == text))
        else {
            return Ok(Err(DeoptReason::UnresolvedName { name: text }));
        };
        if property.accessor || (writing && !property.writable) {
            return Ok(Err(DeoptReason::GlobalProperty { name: text }));
        }
        let value = self
            .scope
            .resolve_field(&property.value.edge)
            .map_err(fail_gc)?;
        Ok(Ok(Capsule {
            name,
            base: Val::from_cell(global),
            value: value.map_or_else(|| Val::bits(property.value.imm), Val::from_cell),
        }))
    }

    /// One produced or incoming value as `f64`.
    fn jit_value(value: ValueRef, produced: &[u64], arguments: &[u64]) -> Option<f64> {
        let bits = match value {
            ValueRef::Produced(index) => *produced.get(value::u32_as_usize(index))?,
            ValueRef::Input(index) => *arguments.get(value::u32_as_usize(index))?,
            ValueRef::Number(bits) => bits,
        };
        Some(f64::from_bits(bits))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use ae_js_bytecode::Op;

    use super::{
        CompiledLoop, DeoptReason, Engine, ExitTest, Input, LoopCompile, LoopCompiler, LoopRequest,
        OsrConfig, Output, Unsupported, ValueRef,
    };
    use crate::Realm;

    fn cage() -> ae_gc::GcConfig {
        ae_gc::GcConfig {
            reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        }
    }

    /// Refuses every loop and counts how often it was asked.
    #[derive(Debug, Default)]
    struct Refuser {
        requests: Rc<RefCell<Vec<(u32, u32, u32)>>>,
    }

    impl LoopCompiler for Refuser {
        fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
            self.requests
                .borrow_mut()
                .push((request.function, request.header, request.backedge));
            LoopCompile::Unsupported(Unsupported::NestedLoop)
        }
    }

    #[test]
    fn no_compiler_never_counts_backedges() -> Result<(), crate::VmError> {
        let mut realm = Realm::with_config(cage())?;
        realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(5);")?;
        assert_eq!(realm.osr_report(), &super::OsrReport::default());
        Ok(())
    }

    #[test]
    fn refused_loop_is_reported_once_and_stays_interpreted() -> Result<(), crate::VmError> {
        let requests = Rc::new(RefCell::new(Vec::new()));
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 3 });
        realm.set_loop_compiler(Box::new(Refuser {
            requests: Rc::clone(&requests),
        }));
        let outcome =
            realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(12);")?;
        assert_eq!(outcome.value, "12");
        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 0);
        assert_eq!(report.entries, 0);
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert_eq!(report.unsupported[0].reason, Unsupported::NestedLoop);
        // One decision per loop, no matter how many backedges follow.
        assert_eq!(requests.borrow().len(), 1);
        Ok(())
    }

    /// A hand-built body for `while (i < n) i = i + 1;`. It proves the driver
    /// protocol (entry, binding read, binding write, backedge, exit) without
    /// depending on `ae-codegen`.
    #[derive(Debug)]
    struct IncrementLoop {
        body_start: u32,
        exit: ExitTest,
        inputs: Vec<Input>,
        outputs: Vec<Output>,
    }

    impl CompiledLoop for IncrementLoop {
        fn body_start(&self) -> u32 {
            self.body_start
        }

        fn exit_test(&self) -> Option<ExitTest> {
            Some(self.exit)
        }

        fn inputs(&self) -> &[Input] {
            &self.inputs
        }

        fn outputs(&self) -> &[Output] {
            &self.outputs
        }

        fn leaves(&self) -> usize {
            1
        }

        fn code_bytes(&self) -> usize {
            8
        }

        fn run(&self, arguments: &[u64]) -> Result<Vec<u64>, String> {
            let Some(bits) = arguments.first() else {
                return Err("missing argument".to_owned());
            };
            Ok(vec![(f64::from_bits(*bits) + 1.0).to_bits()])
        }

        fn engine(&self) -> Engine {
            Engine::Machine
        }
    }

    /// Builds [`IncrementLoop`] for the first loop it is asked about.
    #[derive(Debug)]
    struct IncrementCompiler {
        fail: bool,
    }

    fn first_exit(ops: &[Op], header: u32, backedge: u32) -> Option<(u32, ExitTest, u32)> {
        let mut pc = usize::try_from(header).ok()?;
        let backedge = usize::try_from(backedge).ok()?;
        while pc < backedge {
            if let Op::JumpIf { pc: target, .. } | Op::Jump { pc: target } = *ops.get(pc)? {
                if usize::try_from(target).ok()? > backedge {
                    let test = ExitTest {
                        test: u32::try_from(pc).ok()?,
                        exit: target,
                    };
                    return Some((u32::try_from(pc.checked_add(1)?).ok()?, test, target));
                }
            }
            pc = pc.checked_add(1)?;
        }
        None
    }

    fn written_name(ops: &[Op], body_start: u32, backedge: u32) -> Option<u32> {
        let mut pc = usize::try_from(body_start).ok()?;
        let backedge = usize::try_from(backedge).ok()?;
        while pc < backedge {
            if let Op::SetNameRef { name, .. } = *ops.get(pc)? {
                return Some(name);
            }
            pc = pc.checked_add(1)?;
        }
        None
    }

    impl LoopCompiler for IncrementCompiler {
        fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
            let Some((body_start, exit, _)) =
                first_exit(request.ops, request.header, request.backedge)
            else {
                return LoopCompile::Unsupported(Unsupported::EmptyBody);
            };
            let Some(name) = written_name(request.ops, body_start, request.backedge) else {
                return LoopCompile::Unsupported(Unsupported::EmptyBody);
            };
            if self.fail {
                #[derive(Debug)]
                struct Failing {
                    body_start: u32,
                }
                impl CompiledLoop for Failing {
                    fn body_start(&self) -> u32 {
                        self.body_start
                    }
                    fn exit_test(&self) -> Option<ExitTest> {
                        None
                    }
                    fn inputs(&self) -> &[Input] {
                        &[]
                    }
                    fn outputs(&self) -> &[Output] {
                        &[]
                    }
                    fn leaves(&self) -> usize {
                        0
                    }
                    fn code_bytes(&self) -> usize {
                        0
                    }
                    fn run(&self, _arguments: &[u64]) -> Result<Vec<u64>, String> {
                        Err("stub leaf failure".to_owned())
                    }
                    fn engine(&self) -> Engine {
                        Engine::Machine
                    }
                }
                return LoopCompile::Compiled(Box::new(Failing { body_start }));
            }
            LoopCompile::Compiled(Box::new(IncrementLoop {
                body_start,
                exit,
                inputs: vec![Input::Name(name)],
                outputs: vec![Output::Name {
                    name,
                    value: ValueRef::Produced(0),
                }],
            }))
        }
    }

    #[test]
    fn compiled_body_entry_runs_and_exits_cleanly() -> Result<(), crate::VmError> {
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 2 });
        realm.set_loop_compiler(Box::new(IncrementCompiler { fail: false }));
        let outcome =
            realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(7);")?;
        assert_eq!(outcome.value, "7");
        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert!(report.entries >= 4, "{report:?}");
        assert!(report.iterations >= 4, "{report:?}");
        assert_eq!(report.exits, 1, "{report:?}");
        assert!(report.deopts.is_empty(), "{report:?}");
        Ok(())
    }

    #[test]
    fn leaf_failure_deopts_typed_and_resumes() -> Result<(), crate::VmError> {
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 1 });
        realm.set_loop_compiler(Box::new(IncrementCompiler { fail: true }));
        let outcome =
            realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(6);")?;
        assert_eq!(outcome.value, "6");
        let report = realm.osr_report();
        assert_eq!(report.deopts.len(), 1, "{report:?}");
        assert!(
            matches!(report.deopts[0].reason, DeoptReason::LeafFailure { .. }),
            "{report:?}"
        );
        // The body was never meaningfully entered, so the interpreter finished
        // the loop; the exit branch is still observed.
        assert_eq!(report.entries, 0, "{report:?}");
        Ok(())
    }

    #[test]
    fn non_number_input_deopts_before_the_body_runs() -> Result<(), crate::VmError> {
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 1 });
        realm.set_loop_compiler(Box::new(IncrementCompiler { fail: false }));
        // `i` becomes a string in the header test, so the compiled body's
        // numeric input guard fires before any write.
        let outcome = realm.eval(
            "function f(n) { var i = 0, k = 0; while ((i = 'x', k < n)) { i = i + 1; k = k + 1; } return k; } f(4);",
        )?;
        assert_eq!(outcome.value, "4");
        let report = realm.osr_report();
        assert_eq!(report.deopts.len(), 1, "{report:?}");
        assert!(
            matches!(report.deopts[0].reason, DeoptReason::InputNotNumber { .. }),
            "{report:?}"
        );
        assert_eq!(report.entries, 0, "{report:?}");
        Ok(())
    }
}
