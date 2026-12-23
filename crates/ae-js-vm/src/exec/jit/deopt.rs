// Diagnostics under construction still print to stderr.
#![allow(clippy::print_stderr)]

//! Guarded Tier 1 region entry, safepoint snapshots, and Tier 0 deopt resume.
//!
//! Spec: SPEC.md §14 (four-tier pipeline, bidirectional OSR/deopt).
//!
//! This is the deopt half of the same per-evaluation [`super::JitState`] that
//! loop OSR uses. The interpreter has one JIT gate, [`Interp::jit_try_enter`]:
//! it asks the installed region first and the loop-OSR active set second. A
//! region never owns interpreter state: before it runs, its guards are
//! evaluated against the live frame; if one fails, the runtime publishes a
//! typed [`BailoutReason`], rebuilds the interpreter frame from the safepoint
//! snapshot, and Tier 0 continues at the bytecode `pc` the guard protects.
//! Resuming at that `pc` — not restarting the function — is what makes a deopt
//! after a completed side effect observable exactly once.
//!
//! # Deopt contract
//!
//! 1. Guards read registers, arguments, declarative bindings and ordinary
//!    own data properties. They validate exact int32 values or linked script
//!    functions. A `with` object, uninitialized binding, module alias, global
//!    accessor or prototype lookup bails before any JavaScript can run.
//! 2. Guard failure produces a [`Bailout`] carrying the protected `pc` and a
//!    typed [`BailoutReason`]; the safepoint's [`SnapshotSlot`]s describe the
//!    register file the interrupted region would have produced.
//! 3. [`FrameImage`] captures the frame at region entry. The bailout consumes
//!    it and builds a fresh [`Frame`]: registers start from the captured entry
//!    file, each safepoint slot overwrites one register, the program counter is
//!    the protected `pc`, and every environment, try record, `this` binding,
//!    and capability is carried unchanged because a deopt inside one function
//!    does not cross a frame boundary.
//! 4. Tier 0 resumes on the rebuilt frame. At most
//!    [`Tier1Options::attempts`] deopts in a row are allowed at one site, so a
//!    guard that always fails cannot spin: after the last attempt the site
//!    stays in Tier 0 for the rest of the evaluation, and the same gate may
//!    still enter a compiled loop body at another pc.
//!
//! # Property sites
//!
//! Property guards are inline caches ([`super::property_cache`]). The first
//! access at a site records the receiver's shape and the property's slot;
//! later accesses with a cached shape read that slot without searching the
//! property list, and a third shape is a typed megamorphic bailout. A hit
//! revalidates the slot's key and attribute bits, and a name with no own slot
//! bails instead of reading a prototype value, so a cache can only ever serve
//! the own property the guard proved.
//!
//! A region may also end `SetProp; Return`. The write is deferred: its guard
//! runs at region entry and proves the target is an own writable data property
//! of a plain object, the leaf computes the value, and only then does the
//! runtime store it into the slot the cache resolved. Because nothing is
//! written before every guard passed, a deopt resumes at the region entry and
//! re-executes the whole region in Tier 0 with no side effect to undo.
//!
//! The interpreter frame is a register machine: [`Frame::regs`] holds both the
//! locals and the expression stack, so the snapshot is a register file plus
//! the program counter. There is no separate operand stack to reconstruct.

use std::fmt;

use ae_base::phase_trace::{self as trace_phase, Phase as TracePhase};
use ae_gc::{Gc, GcField};
use ae_js_bytecode::compile_script;
use ae_js_syntax::parse_script;

use crate::cell::{
    BIND_IMPORT, JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_BOOL, KIND_DATE, KIND_ERROR,
    KIND_FUNCTION, KIND_GENERATOR, KIND_ITER, KIND_MAP, KIND_NUMBER, KIND_ORDINARY, KIND_PROMISE,
    KIND_PROXY, KIND_SET, KIND_STRING, KIND_WEAKMAP, KIND_WEAKSET, Key,
};
use crate::exec::exec_run::{canonical_index, fail_gc, write_slot};
use crate::exec::{
    EvalOutcome, Fail, Frame, Interp, PKey, Pending, Realm, TryRec, Val, VariableEnv, VmError,
    host, link,
};
use crate::frame::Registers;
use crate::native::{N_BOUND, N_FN_HAS_INSTANCE, SYM_HAS_INSTANCE};
use crate::value;

use super::Engine;
use super::JitState;
use super::property_cache::{
    CacheMiss, OwnReceiver, OwnSlot, PropertyCache, PropertyCacheReport, PropertySiteKind,
};

/// Null property-value edge, used when a resolved slot's index is no longer in
/// the receiver (which the guard's own resolution rules out).
static ABSENT_SLOT_EDGE: GcField<JsCell> = GcField::null();

/// Where a guard reads its input without running the interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueSource {
    /// The live frame register with this index at region entry.
    Register(u32),
    /// The function argument at this index.
    Argument(u32),
    /// Constant-pool identifier. Guarded resolution accepts declarative
    /// bindings and own global data properties without running script.
    Name(u32),
}

impl fmt::Display for ValueSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Register(reg) => write!(formatter, "r{reg}"),
            Self::Argument(index) => write!(formatter, "arg{index}"),
            Self::Name(name) => write!(formatter, "name#{name}"),
        }
    }
}

impl ValueSource {
    /// Rebases a program-local constant-pool index into a linked program.
    fn rebase(self, constant_base: u32) -> Result<Self, VmError> {
        match self {
            Self::Register(_) | Self::Argument(_) => Ok(self),
            Self::Name(name) => name
                .checked_add(constant_base)
                .map(Self::Name)
                .ok_or_else(|| VmError::Host("tier-1 name index overflows".to_owned())),
        }
    }
}

/// A check the runtime performs before entering a compiled region.
///
/// Arithmetic guards produce signed 32-bit leaf arguments. Int32 is the
/// baseline's runtime integer type: it is the widest domain on which the
/// guarded integer opcodes are provably identical to JavaScript (no `i64`
/// wrap, `ToInt32` is the identity). A number outside that domain is a
/// bailout, never a coercion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// `source` must be a JavaScript number with an exact signed 32-bit value.
    Int32 {
        /// The value the guard inspects.
        source: ValueSource,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// A returned strict comparison using numeric, string or identity keys.
    /// Its two arguments are private to the comparison. The sole consumers
    /// of that Boolean may be selects whose conditions do not use these keys.
    StrictEquality {
        /// Left operand.
        left: ValueSource,
        /// Right operand.
        right: ValueSource,
        /// First of the two consecutive key arguments.
        first_arg: u32,
        /// True for `!==`, false for `===`.
        negated: bool,
    },
    /// `source` must be a plain object whose own *data* property `key` is a
    /// number with an exact signed 32-bit value. An accessor, an inherited
    /// property, a receiver of another kind, or a wider value bails out;
    /// evaluating this guard never runs a getter and never reads a prototype
    /// value.
    ///
    /// The runtime serves a repeated receiver layout from this site's inline
    /// cache: the first access records the layout and the property's slot, and
    /// a later access with a cached layout reads that slot directly. A third
    /// distinct layout is a megamorphic bailout.
    OwnInt32Property {
        /// The value the guard inspects (it must be an object).
        source: ValueSource,
        /// Property name.
        key: String,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// `source` must be an object whose `[[Get]]` for `key` finds a data
    /// property, and the guard publishes that property's value verbatim: no
    /// numeric requirement, so a function, an object, a string, `undefined`,
    /// or a `BigInt` all pass.
    ///
    /// The lookup is the real one: `[[GetOwnProperty]]` on the receiver, then
    /// the same on each `[[Prototype]]` link in turn, stopping at the first
    /// hit (ECMA-262 §10.1.8.1). The chain is re-walked on every evaluation, so
    /// a mutated prototype, a deleted property, and a re-added accessor are all
    /// observed instead of assumed. An accessor, a primitive receiver, and a
    /// receiver of a kind whose own-property answer is not its property list
    /// (a proxy, a typed array, a boxed primitive, a RegExp, a module
    /// namespace) bail out, and Tier 0 performs the real `[[Get]]` exactly
    /// once. Evaluating this guard never runs a getter.
    ///
    /// The published value carries its GC capability, so the region result is
    /// [`LeafResult::Guard`] rather than a word re-tagged from raw bits.
    OwnProperty {
        /// The value the guard inspects (it must be an object or a callable).
        source: ValueSource,
        /// Property name.
        key: String,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// `source` must be a plain object with an own writable data property named
    /// by `key`, so the region can defer a store to it and commit the write
    /// after its leaf returns.
    ///
    /// `key` is read at region entry and must already be a string primitive;
    /// the guard never converts a key, so it cannot run a `toString` the
    /// interpreter would run later. An accessor, a read-only property, an own
    /// property that is missing (the prototype chain is never consulted), a
    /// receiver of another kind, or an array-index name bails out; Tier 0 then
    /// performs the real `[[Set]]`, including its strict-mode `TypeError`.
    /// Evaluating this guard never writes and never runs a setter. The runtime
    /// serves a repeated receiver layout from the site's inline cache, exactly
    /// like [`Self::OwnInt32Property`].
    WritableOwnProperty {
        /// The value the guard inspects (it must be an object).
        source: ValueSource,
        /// The value's own-string property name.
        key: ValueSource,
    },
    /// `source` must be a plain script function whose linked bytecode function
    /// index is `function`: an ordinary closure, never a builtin
    /// (`native_id == 0`), a bound function, a proxy, or another body. The
    /// guard feeds no leaf argument; it proves that the callee a call region
    /// lowered is the value the interpreter is about to call.
    Function {
        /// The value the guard inspects.
        source: ValueSource,
        /// Program-local bytecode function index, rebased with the region.
        function: u32,
    },
    /// Spec: ECMA-262 §7.1.2 (`ToBoolean`).
    /// Converts `source` to its exact `0`/`1` boolean truthiness without
    /// executing script, running getters, or allocating.
    ToBoolean {
        /// The value the guard inspects.
        source: ValueSource,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// Spec: ECMA-262 §13.10.2 (`InstanceofOperator`), §20.2.3.6
    /// (`Function.prototype[@@hasInstance]`), and §7.3.22 (`OrdinaryHasInstance`).
    /// Verifies `target` is an ordinary non-bound function resolving
    /// `@@hasInstance` to `%Function.prototype[@@hasInstance]%` (or `undefined`),
    /// resolves `target.prototype` without accessors or proxies, and walks
    /// `object`'s non-proxy `[[Prototype]]` chain to supply equal/unequal keys.
    OrdinaryHasInstance {
        /// Left-hand `instanceof` operand.
        object: ValueSource,
        /// Right-hand constructor operand.
        target: ValueSource,
        /// First of two consecutive key arguments fed to the leaf.
        first_arg: u32,
    },
    /// Spec: ECMA-262 §14.2.3 (`BlockDeclarationInstantiation`) creates the
    /// lexical binding a `let`/`const` declaration names in the current
    /// declarative environment record (§9.1.1.1); §9.1.1.1.4
    /// (`InitializeBinding`) then initializes it. The region defers both
    /// steps: this guard proves, by scope reads alone and without running
    /// script, that the current environment is declarative, has no binding
    /// of this name yet, and — at the root lexical environment — has no
    /// non-configurable own global property of this name (§16.1.7). The
    /// runtime commits the declaration and initialization after the leaf
    /// returns (§6.2.5.8 `InitializeReferencedBinding`); any other state
    /// is a typed bailout and Tier 0 performs the real declaration,
    /// including its `SyntaxError`, exactly once. The guard feeds no leaf
    /// argument.
    DeclareBinding {
        /// Constant-pool index of the binding name.
        name: u32,
        /// `DECL_LET` or `DECL_CONST` from `ae-js-bytecode`.
        kind: u8,
    },
    /// `source` must resolve without side effects or getters to the exact
    /// JavaScript value `undefined`.
    IsUndefined {
        /// The value the guard inspects.
        source: ValueSource,
    },
    /// `source` must resolve without side effects or getters to a JavaScript
    /// Number (`f64`, including non-finite `Infinity` and `NaN`), feeding its
    /// IEEE-754 bit pattern into `arg`.
    Float64 {
        /// The value the guard inspects.
        source: ValueSource,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// `source` must resolve without side effects to a JavaScript numeric
    /// primitive: a Number or a BigInt (ECMA-262 §6.1.6 `Numeric`). Its raw
    /// bits feed `arg`, and [`LeafResult::NegatedGuard`] publishes the
    /// negation in the operand's own type.
    ///
    /// The guard proves the value is *already* numeric, so no `ToNumeric`
    /// coercion (and no `valueOf`/`toString`) can run for the region; a
    /// Boolean, String, Symbol, `undefined`, `null`, or object operand bails
    /// to Tier 0, which runs the real coercion exactly once.
    Numeric {
        /// The value the guard inspects.
        source: ValueSource,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
    /// `source` must be an object whose own *data* property `key` holds a
    /// JavaScript Boolean primitive (`false` -> `0`, `true` -> `1`).
    OwnBooleanProperty {
        /// The value the guard inspects (it must be an object).
        source: ValueSource,
        /// Property name.
        key: String,
        /// Leaf argument position fed by this guard.
        arg: u32,
    },
}

/// How a compiled region encodes its result in `x0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafResult {
    /// Signed `i64`.
    Integer,
    /// IEEE-754 binary64 bits.
    Float,
    /// A JavaScript Boolean encoded as exactly zero or one.
    Boolean,
    /// The JavaScript value `undefined`. The leaf's `x0` word is ignored;
    /// the frame register receives `undefined` on completion, exactly as
    /// Tier 0's `LoadUndef` would have written it.
    Undefined,
    /// The JavaScript value `null`. The leaf's `x0` word is ignored.
    Null,
    /// A constant-pool string literal (rebased with `constant_base`).
    ConstantString(u32),
    /// The value produced by guard with this index. The leaf's `x0` word is
    /// ignored: the guard already holds the exact language value with its GC
    /// capability, so nothing has to be re-tagged from bits.
    Guard(u32),
    /// The negation of the value produced by guard with this index, in the
    /// operand's own numeric type (ECMA-262 §13.5.5). A Number negates as
    /// IEEE-754 `-x` (so `-0` and `NaN` are exact); a BigInt negates as
    /// `BigInt::neg`. The leaf's `x0` word is ignored.
    NegatedGuard(u32),
    /// The runtime performs the opcode at [`Tier1Region::start_pc`] instead of
    /// executing a leaf result.
    ///
    /// The opcode has no machine-code lowering. A call's pending argument list
    /// and an environment op both live on the frame, so the interpreter's own
    /// dispatch of that single opcode reproduces it exactly — including any
    /// exception, any frame a callee pushes, and the scope an `EnterEnv` pushes.
    /// The leaf only has to exist. The flag says whether completion still writes
    /// [`Tier1Region::return_register`]: a call does, an environment op does not.
    Deferred(bool),
}

/// One register value at a safepoint.
#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotValue {
    /// The value produced by guard with this index in [`Tier1Region::guards`].
    Guard(u32),
    /// A numeric constant the region materializes before the safepoint.
    Number(f64),
    /// A Boolean literal the region materializes before the safepoint.
    Boolean(bool),
    /// A string constant the region materializes before the safepoint.
    String(String),
    /// No value: the register holds `undefined`.
    Undefined,
}

/// One register of a safepoint register file.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotSlot {
    /// Register index.
    pub register: u32,
    /// Value the register must hold when Tier 0 resumes.
    pub value: SnapshotValue,
}

/// One guard and the safepoint it protects.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardSite {
    /// Bytecode `pc` Tier 0 resumes at when this guard fails. The region's
    /// operations before this `pc` are represented by `slots`.
    pub pc: u32,
    /// The check to evaluate.
    pub guard: Guard,
    /// Registers the region wrote before `pc`.
    pub slots: Vec<SnapshotSlot>,
}

/// A compiled region offered to the interpreter.
///
/// `function`, `start_pc`, and `return_pc` index the bytecode function the
/// region was planned for. `start_pc` is the first bytecode `pc` the region
/// replaces; `return_pc` is the `pc` the interpreter continues at when the
/// region completes, and it writes [`Self::return_register`] first.
///
/// A region that ends `SetProp; Return` defers the write: the guards prove the
/// target slot, the leaf computes the value, and the runtime commits the write
/// before it hands the frame back. `stores` lists those writes.
///
/// A straight-line suffix ends at its `Return`, so `return_pc` is that
/// `Return` and Tier 0 executes it itself. A frame-elision region instead ends
/// at a `Call` and sets `return_pc` to the instruction after it: the callee's
/// frame is never pushed, the leaf computes the call's result, and the
/// interpreter continues as if the call had returned. If only copies forward
/// the call result to a `Return`, the peak tier writes its operand directly
/// and resumes on that `Return`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier1Region {
    /// Function index inside the compiled script that produced the plan.
    pub function: u32,
    /// First bytecode `pc` the region replaces.
    pub start_pc: u32,
    /// Bytecode `pc` of the region's terminating `Return`.
    pub return_pc: u32,
    /// Register `Return` reads.
    pub return_register: u32,
    /// Encoding of the leaf's `x0`.
    pub result: LeafResult,
    /// Number of integer arguments the leaf reads.
    pub args: u32,
    /// Guards, in evaluation order. Every `pc` is inside the region.
    pub guards: Vec<GuardSite>,
    /// Indices in [`Self::guards`] of the deferred writes the region commits
    /// after its leaf returns, in execution order: own-property stores,
    /// whose value written is the leaf's result and whose slot is that
    /// guard's resolved cache entry, and binding declarations
    /// ([`Guard::DeclareBinding`]), whose leaf result initializes the new
    /// binding. A store's guard is evaluated at region entry — its site
    /// `pc` is [`Self::start_pc`] with no safepoint slots — because the
    /// write itself is deferred, so a failing or forced deopt re-executes
    /// the whole region in Tier 0 with nothing to undo.
    pub stores: Vec<StoreSite>,
}

impl Tier1Region {
    /// Whether completion writes [`Self::return_register`].
    #[must_use]
    pub fn writes_result(&self) -> bool {
        match self.result {
            LeafResult::Deferred(writes) => writes,
            _ => true,
        }
    }
}

/// One deferred write a region commits after its leaf returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreSite {
    /// Index in [`Tier1Region::guards`] of the write's guard.
    pub guard: u32,
    /// Bytecode `pc` of the deferred write (`SetProp` or `InitName`) this
    /// store replaces. The guard resumes at [`Tier1Region::start_pc`], never
    /// here, but the deopt test lever ([`Tier1Options::force_deopt_at`])
    /// compares against it.
    pub pc: u32,
}

/// Test lever for forced deoptimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tier1Options {
    /// Consecutive deopts allowed at one region site before it stays in Tier 0
    /// for the rest of the evaluation. `1` attempts it once; a larger value
    /// exercises repeated deopt without ever looping forever. A completed
    /// entry resets the count.
    pub attempts: u32,
    /// When set, the first safepoint (the region entry or a guard `pc`) at or
    /// after this `pc` bails out with [`BailoutReason::Forced`]. This is the
    /// deopt-everywhere test lever, not a production policy. A deferred store
    /// is compared by the pc of its `SetProp`, and its safepoint is the region
    /// entry, so forcing it rebuilds the frame before the region.
    pub force_deopt_at: Option<u32>,
}

impl Default for Tier1Options {
    fn default() -> Self {
        Self {
            attempts: 1,
            force_deopt_at: None,
        }
    }
}

/// Why a guarded region handed control back to the interpreter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BailoutReason {
    /// A value source was not available in the frame (for example an argument
    /// guard on a script frame, which has no arguments).
    SourceUnavailable,
    /// A returned strict comparison encountered a value outside its key domain.
    UnsupportedEqualityOperand {
        /// The value that requires full interpreter semantics.
        source: ValueSource,
    },
    /// An `instanceof` check encountered a non-ordinary target, proxy, bound
    /// function, custom `@@hasInstance`, accessor, or invalid `prototype`.
    UnsupportedInstanceof {
        /// The constructor operand that requires full interpreter semantics.
        target: ValueSource,
    },
    /// A live-in register was not an exact int32.
    RegisterNotInt32 {
        /// Frame register.
        register: u32,
    },
    /// A function argument was not an exact int32.
    ArgumentNotInt32 {
        /// Argument index.
        index: u32,
    },
    /// A named guard source was not an exact int32.
    NameNotInt32 {
        /// Identifier text.
        name: String,
    },
    /// An own-property guard's base was not an object.
    NotAnObject,
    /// The object had no own property with the guarded name.
    MissingOwnProperty {
        /// Property name.
        key: String,
    },
    /// The own property was an accessor. The guard never runs it; Tier 0 will
    /// invoke it exactly once after the resume.
    AccessorProperty {
        /// Property name.
        key: String,
    },
    /// The own data property was not an exact int32.
    PropertyNotInt32 {
        /// Property name.
        key: String,
    },
    /// A compiled store's own data property was read-only. Tier 0 performs the
    /// assignment, including its strict-mode `TypeError`.
    PropertyNotWritable {
        /// Property name.
        key: String,
    },
    /// A compiled store's target was outside the store subset: an exotic
    /// receiver, or a name that resolves as an array index before the property
    /// list. Tier 0 performs the real `[[Set]]`.
    StoreUnsupported {
        /// Property name.
        key: String,
    },
    /// The receiver of a compiled property site was not a plain object, so its
    /// `[[Get]]` / `[[Set]]` may consult something before the property list.
    /// Tier 0 runs the real operation.
    NotPlainObject {
        /// Property name.
        key: String,
    },
    /// A compiled store's key was not already a string primitive. Tier 0
    /// converts it, running any user `toString` exactly once.
    StoreKeyNotString,
    /// One property site saw a third receiver layout. The site stays out of the
    /// compiled region for the rest of the evaluation.
    MegamorphicProperty {
        /// Property name.
        key: String,
    },
    /// A callee identity guard did not see the expected script function.
    CalleeMismatch {
        /// The value source that held the wrong callee.
        source: ValueSource,
    },
    /// A named guard found no readable binding or own global data property.
    /// Tier 0 performs the full lookup including any observable operations.
    UnresolvedName {
        /// Identifier text.
        name: String,
    },
    /// A named guard source crossed a `with` object, whose `HasBinding` can run
    /// script. Nothing ran, so Tier 0 resolves the name exactly once.
    ObjectEnvironment {
        /// Identifier text.
        name: String,
    },
    /// A named guard source found a binding this tier cannot read without
    /// observable effects: one before initialization (a TDZ read throws), or a
    /// module alias. Tier 0 performs the real read.
    BindingUnavailable {
        /// Identifier text.
        name: String,
    },
    /// A binding-declaration guard found the name already declared in the
    /// current environment, or — at the root lexical environment — a
    /// non-configurable own global property of the same name. Tier 0
    /// performs the real declaration, including its `SyntaxError`, exactly
    /// once.
    BindingAlreadyDeclared {
        /// Identifier text.
        name: String,
    },
    /// An `IsUndefined` guard saw a value other than `undefined`.
    NotUndefined {
        /// The value source.
        source: ValueSource,
    },
    /// A `Float64` guard saw a non-Number value.
    NotNumber {
        /// The value source.
        source: ValueSource,
    },
    /// A `Numeric` guard saw a value that is neither a Number nor a BigInt.
    /// Tier 0 runs the real `ToNumeric` coercion (ECMA-262 §7.1.4).
    NotNumeric {
        /// The value source.
        source: ValueSource,
    },
    /// An `OwnBooleanProperty` guard saw a non-Boolean own data property.
    PropertyNotBoolean {
        /// Property name.
        key: String,
    },
    /// A test forced the safepoint (see [`Tier1Options::force_deopt_at`]).
    Forced,
}

impl fmt::Display for BailoutReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceUnavailable => write!(formatter, "source unavailable"),
            Self::UnsupportedEqualityOperand { source } => {
                write!(formatter, "unsupported strict-equality operand ({source})")
            }
            Self::UnsupportedInstanceof { target } => {
                write!(formatter, "unsupported instanceof target ({target})")
            }
            Self::RegisterNotInt32 { register } => {
                write!(formatter, "r{register} is not an int32")
            }
            Self::ArgumentNotInt32 { index } => write!(formatter, "arg{index} is not an int32"),
            Self::NameNotInt32 { name } => write!(formatter, "{name} is not an int32"),
            Self::NotAnObject => write!(formatter, "receiver is not an object"),
            Self::MissingOwnProperty { key } => {
                write!(formatter, "missing own property {key:?}")
            }
            Self::AccessorProperty { key } => write!(formatter, "accessor property {key:?}"),
            Self::PropertyNotInt32 { key } => {
                write!(formatter, "property {key:?} is not an int32")
            }
            Self::PropertyNotBoolean { key } => {
                write!(formatter, "property {key:?} is not a boolean")
            }
            Self::PropertyNotWritable { key } => {
                write!(formatter, "property {key:?} is not writable")
            }
            Self::StoreUnsupported { key } => {
                write!(formatter, "unsupported store target {key:?}")
            }
            Self::NotPlainObject { key } => {
                write!(formatter, "non-plain receiver for property {key:?}")
            }
            Self::StoreKeyNotString => write!(formatter, "store key is not a string"),
            Self::MegamorphicProperty { key } => {
                write!(formatter, "megamorphic property {key:?}")
            }
            Self::CalleeMismatch { source } => write!(formatter, "callee mismatch ({source})"),
            Self::UnresolvedName { name } => write!(formatter, "unresolved name {name:?}"),
            Self::ObjectEnvironment { name } => {
                write!(formatter, "object environment lookup {name:?}")
            }
            Self::BindingUnavailable { name } => {
                write!(formatter, "binding {name:?} unavailable")
            }
            Self::BindingAlreadyDeclared { name } => {
                write!(formatter, "binding {name:?} already declared")
            }
            Self::NotUndefined { source } => write!(formatter, "{source} is not undefined"),
            Self::NotNumber { source } => write!(formatter, "{source} is not a number"),
            Self::NotNumeric { source } => write!(formatter, "{source} is not numeric"),
            Self::Forced => write!(formatter, "forced safepoint bailout"),
        }
    }
}

/// One observed deopt, in execution order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bailout {
    /// Linked function index whose frame was rebuilt.
    pub function: u32,
    /// Bytecode `pc` Tier 0 resumed at.
    pub pc: u32,
    /// Typed reason.
    pub reason: BailoutReason,
}

impl fmt::Display for Bailout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "fn#{}@pc {}: {}",
            self.function, self.pc, self.reason
        )
    }
}

/// Per-region execution telemetry from one guarded evaluation epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionExecutionReport {
    /// Program-local function index inside the compiled script.
    pub local_function: u32,
    /// Linked function index inside the realm program.
    pub linked_function: u32,
    /// Source-level function name (`None` for the top-level script or anonymous closures).
    pub function_name: Option<String>,
    /// First bytecode `pc` replaced by this region.
    pub start_pc: u32,
    /// Bytecode `pc` resumed upon region completion.
    pub return_pc: u32,
    /// Times execution arrived at `(linked_function, start_pc)` while this region was active.
    pub entries: u32,
    /// Entries that passed all guards and ran the compiled leaf to completion.
    pub completed: u32,
    /// Guard bailouts observed on this region, in execution order.
    pub bailouts: Vec<Bailout>,
}

/// A compiled region the interpreter may call.
///
/// The runtime evaluates guards, converts their results to the leaf's integer
/// ABI, and calls this only when every guard passed. `args` has exactly
/// [`Tier1Region::args`] entries; the return value is `x0`, encoded per
/// [`Tier1Region::result`].
pub trait Tier1Executor {
    /// Runs the leaf. A failure is a host failure, not a deopt.
    fn execute(&mut self, args: &[u64]) -> Result<u64, String>;

    /// Whether [`Self::execute`] runs published native machine code. The
    /// default is [`Engine::Emulated`] so hand-written Rust test executors are
    /// never counted as native script time.
    fn engine(&self) -> Engine {
        Engine::Emulated
    }
}

/// One guarded evaluation. [`Realm::eval_tier1`] returns the normal
/// completion directly. [`Realm::eval_tier1_report`] keeps its `Result`
/// alongside the counters, including when JavaScript throws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Execution<T = EvalOutcome> {
    /// Completion or result from this evaluation only.
    pub outcome: T,
    /// Every deopt observed across installed regions, in execution order.
    pub bailouts: Vec<Bailout>,
    /// Total region entry attempts across all installed regions.
    pub entries: u32,
    /// Number of region entries that ran to completion.
    pub completed: u32,
    /// Per-region execution telemetry, in installation order.
    pub regions: Vec<RegionExecutionReport>,
    /// Per property site, in plan order: what its inline cache observed.
    pub property_caches: Vec<PropertyCacheReport>,
    /// Peak interpreter frame depth observed while any region was installed.
    ///
    /// This is the frame-growth observable: a frame-elision region replaces a
    /// `Call` with a leaf call, so the depth stays at the caller's while elided
    /// calls run, and rises by one when Tier 0 pushes the callee frame after a
    /// bailout or for a call the region did not replace.
    pub max_frames: u32,
}

/// Frame state captured at region entry and consumed by a bailout.
///
/// Only the register file and the program counter are deopt-modifiable. Every
/// other field is a capability or a continuation record that a deopt inside
/// one function carries unchanged, which is why the rebuilt frame is exact
/// without re-running the function prefix. The captured register file is the
/// base a safepoint overlay edits, so registers the region did not touch keep
/// their entry values.
///
/// A safepoint walk does not see an image. It exists only inside
/// [`Interp::bail_region`], where nothing collects.
struct FrameImage<'gc> {
    func: u32,
    regs: Registers<'gc>,
    env_base: usize,
    entry_envs: usize,
    this_bits: u64,
    this_cell: Option<Gc<'gc, JsCell>>,
    this_uninit: bool,
    new_target: Val<'gc>,
    callee: Val<'gc>,
    captured_env: Option<Gc<'gc, JsCell>>,
    first_env_done: bool,
    return_dst: u32,
    tries: Vec<TryRec>,
    pending: Pending<'gc>,
    completion: Val<'gc>,
    strict: bool,
    derived: bool,
    constructing: bool,
    args: Vec<Val<'gc>>,
    var_env: VariableEnv<'gc>,
    param_phase: bool,
    eval_frame: bool,
    classic_script: bool,
    this_owner: Option<usize>,
    in_function: bool,
    super_property: bool,
    super_call: bool,
    async_promise: Option<Gc<'gc, JsCell>>,
    generator: Option<Gc<'gc, JsCell>>,
    async_suspended: bool,
    arg_base: usize,
    mark_base: usize,
    native_depth: usize,
    slots_below: usize,
}

impl<'gc> FrameImage<'gc> {
    /// Moves `frame`'s continuation state into an image, including the entry
    /// register file a safepoint overlay starts from.
    fn capture(frame: Frame<'gc>) -> Self {
        Self {
            func: frame.func,
            regs: frame.regs,
            env_base: frame.env_base,
            entry_envs: frame.entry_envs,
            this_bits: frame.this_bits,
            this_cell: frame.this_cell,
            this_uninit: frame.this_uninit,
            new_target: frame.new_target,
            callee: frame.callee,
            captured_env: frame.captured_env,
            first_env_done: frame.first_env_done,
            return_dst: frame.return_dst,
            tries: frame.tries,
            pending: frame.pending,
            completion: frame.completion,
            strict: frame.strict,
            derived: frame.derived,
            constructing: frame.constructing,
            args: frame.args,
            var_env: frame.var_env,
            param_phase: frame.param_phase,
            eval_frame: frame.eval_frame,
            classic_script: frame.classic_script,
            this_owner: frame.this_owner,
            in_function: frame.in_function,
            super_property: frame.super_property,
            super_call: frame.super_call,
            async_promise: frame.async_promise,
            generator: frame.generator,
            async_suspended: frame.async_suspended,
            arg_base: frame.arg_base,
            mark_base: frame.mark_base,
            native_depth: frame.native_depth,
            slots_below: frame.slots_below,
        }
    }

    /// Rebuilds a fresh frame whose register file is exactly `regs` and whose
    /// program counter is `pc`. Everything else comes from the image.
    fn into_frame(self, regs: Registers<'gc>, pc: usize) -> Frame<'gc> {
        Frame {
            func: self.func,
            pc,
            regs,
            env_base: self.env_base,
            entry_envs: self.entry_envs,
            this_bits: self.this_bits,
            this_cell: self.this_cell,
            this_uninit: self.this_uninit,
            new_target: self.new_target,
            callee: self.callee,
            captured_env: self.captured_env,
            first_env_done: self.first_env_done,
            return_dst: self.return_dst,
            tries: self.tries,
            pending: self.pending,
            completion: self.completion,
            strict: self.strict,
            derived: self.derived,
            constructing: self.constructing,
            args: self.args,
            var_env: self.var_env,
            param_phase: self.param_phase,
            eval_frame: self.eval_frame,
            classic_script: self.classic_script,
            this_owner: self.this_owner,
            in_function: self.in_function,
            super_property: self.super_property,
            super_call: self.super_call,
            async_promise: self.async_promise,
            generator: self.generator,
            async_suspended: self.async_suspended,
            arg_base: self.arg_base,
            mark_base: self.mark_base,
            native_depth: self.native_depth,
            slots_below: self.slots_below,
        }
    }
}

/// Exact signed 32-bit value of a JavaScript number. Finite, integral, inside
/// `i32`, and a round-trip through `f64`; `-0` is not an integer here.
#[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
fn exact_i32(value: f64) -> Option<i32> {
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
    if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return None;
    }
    let integer = value as i32;
    if f64::from(integer) == value {
        Some(integer)
    } else {
        None
    }
}

enum EqualityOperand<'gc> {
    Number(f64),
    Identity(u64),
    String(Gc<'gc, JsCell>),
}

impl<'gc> EqualityOperand<'gc> {
    /// Spec: ECMA-262 §6.1.4 and §6.1.6.1.13 (Number::equal). Compare
    /// binary64 bits after canonicalizing both signs of zero. A NaN on
    /// either side gets a distinct positive NaN key, so even NaN === NaN
    /// fails. Identity keys keep the VM's positive tagged NaNs, outside
    /// both numeric NaN keys. Strings use disjoint negative NaN patterns.
    /// Their payload packs three exact UTF-16 units, length + 1 (never
    /// zero), and a continuation bit. All keys travel in integer registers.
    fn keys(
        self,
        interp: &Interp<'gc>,
        nan_key: u64,
    ) -> Result<impl Iterator<Item = u64>, Fail<'gc>> {
        let (mut scalar, units, text) = match self {
            Self::Identity(key) => (Some(key), &[][..], ""),
            Self::Number(value) => {
                let bits = if value.is_nan() {
                    nan_key
                } else if value == 0.0 {
                    0
                } else {
                    value.to_bits()
                };
                (Some(bits), &[][..], "")
            }
            Self::String(cell) => {
                let object = interp.scope.get(cell).map_err(fail_gc)?;
                let units = object.code_units_slice();
                if units.is_empty() {
                    (None, &[][..], object.text())
                } else {
                    (None, units, "")
                }
            }
        };
        let mut units = units.iter().copied().chain(text.encode_utf16()).peekable();
        let mut done = false;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            if let Some(value) = scalar.take() {
                done = true;
                return Some(value);
            }
            let mut key = 0;
            let mut count = 0_u64;
            for unit in units.by_ref().take(3) {
                key |= u64::from(unit) << (16 * count);
                count += 1;
            }
            done = units.peek().is_none();
            Some(f64::NEG_INFINITY.to_bits() | key | ((count + 1) << 48) | (u64::from(!done) << 51))
        }))
    }
}

struct GuardedEquality<'gc> {
    left: EqualityOperand<'gc>,
    right: EqualityOperand<'gc>,
    first_arg: u32,
    negated: bool,
}

impl<'gc> GuardedEquality<'gc> {
    /// The leaf compares the words and selects the returned Boolean. A
    /// mismatch decides the result immediately. If a different branch was
    /// selected its result is independent of both words on every iteration.
    /// Only integers cross the ABI. The borrowed strings stay in this GC
    /// epoch and no frame value is committed until the last invocation.
    fn execute(
        self,
        interp: &mut Interp<'gc>,
        executor: &mut dyn Tier1Executor,
        args: &mut [u64],
    ) -> Result<u64, Fail<'gc>> {
        let first = usize::try_from(self.first_arg).map_err(|_| host("invalid key argument"))?;
        // Materialize the key pairs before calling back into the interpreter:
        // the key iterators borrow the string cells, while a native leaf
        // execution needs mutable access to record its measured timing.
        let words: Vec<(u64, u64)> = self
            .left
            .keys(interp, value::CANON_NAN)?
            .zip(self.right.keys(interp, value::CANON_NAN | 1)?)
            .collect();
        let mut result = None;
        for (a, b) in words {
            let Some([left, right, ..]) = args.get_mut(first..) else {
                return Err(host("missing strict comparison arguments"));
            };
            *left = a;
            *right = b;
            let value = interp.execute_compiled_leaf(executor, args)?;
            result = Some(value);
            if value == u64::from(self.negated) {
                break;
            }
        }
        result.ok_or_else(|| host("missing strict comparison operands"))
    }
}

/// One installed guarded region and its report inside an epoch's [`JitState`].
pub(crate) struct RegionState {
    local_function: u32,
    function_name: Option<String>,
    /// Linked function index whose frame may enter the region.
    function: u32,
    plan: Tier1Region,
    /// Taken out while guards and the leaf run, so a host callback cannot
    /// re-enter the region.
    executor: Option<Box<dyn Tier1Executor>>,
    options: Tier1Options,
    /// One inline cache per guard site, indexed like [`Tier1Region::guards`];
    /// only property guards use theirs.
    caches: Vec<PropertyCache>,
    /// Consecutive deopts at this site.
    attempts: u32,
    entries: u32,
    completed: u32,
    bailouts: Vec<Bailout>,
    disabled: bool,
}

pub(crate) type InstalledRegion = (u32, Option<String>, Tier1Region, Box<dyn Tier1Executor>);

impl JitState {
    /// Installs guarded regions for the next evaluation epoch.
    pub(crate) fn install_regions(
        &mut self,
        installed: Vec<InstalledRegion>,
        options: Tier1Options,
    ) {
        self.regions.clear();
        self.region_bailouts.clear();
        self.region_max_frames = 0;
        for (local_function, function_name, plan, executor) in installed {
            // The caches live for one epoch: a new evaluation starts with empty
            // sites, so a shape recorded for one realm's objects is never reused.
            let caches = vec![PropertyCache::new(); plan.guards.len()];
            let function = plan.function;
            self.regions.push(RegionState {
                local_function,
                function_name,
                function,
                plan,
                executor: Some(executor),
                options,
                caches,
                attempts: 0,
                entries: 0,
                completed: 0,
                bailouts: Vec::new(),
                disabled: false,
            });
        }
    }

    /// Removes every installed region and returns what the epoch observed.
    fn take_region_report<T>(&mut self, outcome: T) -> Tier1Execution<T> {
        if self.regions.is_empty() {
            self.region_bailouts.clear();
            self.region_max_frames = 0;
            return Tier1Execution {
                outcome,
                bailouts: Vec::new(),
                entries: 0,
                completed: 0,
                regions: Vec::new(),
                property_caches: Vec::new(),
                max_frames: 0,
            };
        }
        let installed = std::mem::take(&mut self.regions);
        let bailouts = std::mem::take(&mut self.region_bailouts);
        let max_frames = std::mem::take(&mut self.region_max_frames);
        let mut entries = 0_u32;
        let mut completed = 0_u32;
        let mut regions = Vec::with_capacity(installed.len());
        let mut property_caches = Vec::new();
        for region in installed {
            entries = entries.saturating_add(region.entries);
            completed = completed.saturating_add(region.completed);
            for (index, site) in region.plan.guards.iter().enumerate() {
                if let Some((kind, name)) = property_site(&site.guard)
                    && let Some(cache) = region.caches.get(index)
                {
                    property_caches.push(cache.report(site.pc, kind, name));
                }
            }
            regions.push(RegionExecutionReport {
                local_function: region.local_function,
                linked_function: region.function,
                function_name: region.function_name,
                start_pc: region.plan.start_pc,
                return_pc: region.plan.return_pc,
                entries: region.entries,
                completed: region.completed,
                bailouts: region.bailouts,
            });
        }
        Tier1Execution {
            outcome,
            bailouts,
            entries,
            completed,
            regions,
            property_caches,
            max_frames,
        }
    }
}

/// Outcome of one guarded-region entry attempt.
enum RegionEntry {
    /// The leaf ran; the frame now sits on `return_pc`.
    Completed,
    /// Tier 0 was resumed at `pc` on a rebuilt frame.
    Bailed { pc: u32, reason: BailoutReason },
}

impl Realm {
    /// Evaluates `source`, entering `region` wherever its function is active.
    ///
    /// `region.function` indexes the compile of `source`; the driver rebases
    /// it, the callee index of every [`Guard::Function`], and the constant-pool
    /// index of every [`ValueSource::Name`] to the linked program. The plan is
    /// only meaningful for a compile of the same source text: function indices
    /// and `pc`s are stable for one compile, and the executor is the caller's
    /// promise that the machine code matches the plan. A guard failure rebuilds
    /// that frame from the safepoint snapshot and resumes Tier 0 at the
    /// protected `pc`, so the completion is exactly what [`Realm::eval`]
    /// reports for the same source.
    ///
    /// The region is installed in the epoch's [`JitState`] and entered by the
    /// same [`Interp::jit_try_enter`] gate as loop OSR, so a loop may be
    /// compiled in this evaluation while the guarded region deopts or
    /// completes.
    ///
    /// # Errors
    /// Returns [`VmError`] for a parse, compile, link, host, or interpreter
    /// failure. A bailout is reported in [`Tier1Execution::bailouts`], never
    /// as an error.
    pub fn eval_tier1(
        &mut self,
        source: &str,
        region: &Tier1Region,
        executor: Box<dyn Tier1Executor>,
        options: Tier1Options,
    ) -> Result<Tier1Execution, VmError> {
        self.eval_tier1_regions(source, vec![(region.clone(), executor)], options)
    }

    /// Runs the same region as [`Realm::eval_tier1`] and retains its counters
    /// across abrupt script completion. An error before installation has zero
    /// completions and no observed guards. A thrown exception after a helper
    /// returns leaves that helper's completed entries in this report.
    #[must_use]
    pub fn eval_tier1_report(
        &mut self,
        source: &str,
        region: &Tier1Region,
        executor: Box<dyn Tier1Executor>,
        options: Tier1Options,
    ) -> Tier1Execution<Result<EvalOutcome, VmError>> {
        self.eval_tier1_regions_report(source, vec![(region.clone(), executor)], options)
    }

    /// Evaluates `source` with multiple guarded regions installed simultaneously.
    ///
    /// Each `(region, executor)` pair targets a `(function, start_pc)` site in
    /// `source`. Dormant helpers and bailed prefixes never shadow other
    /// functions or later fallback return regions.
    ///
    /// # Errors
    /// Returns [`VmError`] for a parse, compile, link, host, or interpreter
    /// failure.
    pub fn eval_tier1_regions(
        &mut self,
        source: &str,
        regions: Vec<(Tier1Region, Box<dyn Tier1Executor>)>,
        options: Tier1Options,
    ) -> Result<Tier1Execution, VmError> {
        let report = self.eval_tier1_regions_report(source, regions, options);
        Ok(Tier1Execution {
            outcome: report.outcome?,
            bailouts: report.bailouts,
            entries: report.entries,
            completed: report.completed,
            regions: report.regions,
            property_caches: report.property_caches,
            max_frames: report.max_frames,
        })
    }

    /// Evaluates `source` with multiple guarded regions installed and retains
    /// per-region telemetry even if script execution completes abruptly.
    #[must_use]
    pub fn eval_tier1_regions_report(
        &mut self,
        source: &str,
        regions: Vec<(Tier1Region, Box<dyn Tier1Executor>)>,
        options: Tier1Options,
    ) -> Tier1Execution<Result<EvalOutcome, VmError>> {
        let outcome = self.run_tier1_regions(source, regions, options);
        // with_interp restores the epoch's JIT state even on a VM error.
        // Always consume installed regions before the next evaluation.
        self.jit.take_region_report(outcome)
    }

    fn run_tier1_regions(
        &mut self,
        source: &str,
        regions: Vec<(Tier1Region, Box<dyn Tier1Executor>)>,
        options: Tier1Options,
    ) -> Result<EvalOutcome, VmError> {
        let compile_span = trace_phase::span(TracePhase::ScriptCompile);
        let script = parse_script(source).map_err(|err| VmError::Syntax(err.to_string()))?;
        let compiled = compile_script(&script).map_err(|err| VmError::Compile(err.to_string()))?;
        let mut metadata = Vec::with_capacity(regions.len());
        for (region, _) in &regions {
            let Some(func) = usize::try_from(region.function)
                .ok()
                .and_then(|index| compiled.functions.get(index))
            else {
                return Err(VmError::Host(format!(
                    "tier-1 region targets function {} of {}",
                    region.function,
                    compiled.functions.len()
                )));
            };
            metadata.push((region.function, func.name.clone()));
        }
        let compiled_main = compiled.main;
        let constant_base = u32::try_from(self.program.constants.len())
            .map_err(|_| VmError::Host("constant pool length exceeds u32".to_owned()))?;
        let entry = link(&mut self.program, compiled)?;
        let base = entry
            .checked_sub(compiled_main)
            .ok_or_else(|| VmError::Host("linked function base underflow".to_owned()))?;
        let mut installed = Vec::with_capacity(regions.len());
        for ((mut plan, executor), (local_function, function_name)) in
            regions.into_iter().zip(metadata)
        {
            plan.rebase(base, constant_base)?;
            installed.push((local_function, function_name, plan, executor));
        }
        drop(compile_span);
        let _run_span = trace_phase::span(TracePhase::ScriptRun);
        self.with_interp(move |vm| {
            vm.jit.install_regions(installed, options);
            vm.run(entry)
        })
    }
}

impl Tier1Region {
    /// Rebases the program-local indices this plan carries into the linked
    /// program `eval_tier1` installs it in: the function index, the callee
    /// index of every [`Guard::Function`], and the constant-pool index of every
    /// [`ValueSource::Name`] and [`Guard::DeclareBinding`] name. `pc` and
    /// register indices are function-local and need no rebasing.
    fn rebase(&mut self, function_base: u32, constant_base: u32) -> Result<(), VmError> {
        self.function = self
            .function
            .checked_add(function_base)
            .ok_or_else(|| VmError::Host("tier-1 function index overflows".to_owned()))?;
        if let LeafResult::ConstantString(idx) = &mut self.result {
            *idx = idx.checked_add(constant_base).ok_or_else(|| {
                VmError::Host("tier-1 string constant index overflows".to_owned())
            })?;
        }
        for site in &mut self.guards {
            let source = match &mut site.guard {
                Guard::DeclareBinding { name, .. } => {
                    *name = name.checked_add(constant_base).ok_or_else(|| {
                        VmError::Host("tier-1 binding name index overflows".to_owned())
                    })?;
                    continue;
                }
                Guard::Int32 { source, .. }
                | Guard::Numeric { source, .. }
                | Guard::OwnInt32Property { source, .. }
                | Guard::OwnProperty { source, .. }
                | Guard::OwnBooleanProperty { source, .. }
                | Guard::IsUndefined { source }
                | Guard::Float64 { source, .. }
                | Guard::Function { source, .. }
                | Guard::ToBoolean { source, .. } => source,
                Guard::StrictEquality { left, right, .. } => {
                    *right = right.rebase(constant_base)?;
                    left
                }
                Guard::OrdinaryHasInstance { object, target, .. } => {
                    *target = target.rebase(constant_base)?;
                    object
                }
                Guard::WritableOwnProperty { source, key } => {
                    *key = key.rebase(constant_base)?;
                    source
                }
            };
            *source = source.rebase(constant_base)?;
            if let Guard::Function { function, .. } = &mut site.guard {
                *function = function
                    .checked_add(function_base)
                    .ok_or_else(|| VmError::Host("tier-1 callee index overflows".to_owned()))?;
            }
        }
        Ok(())
    }
}

impl<'gc> Interp<'gc> {
    /// Runs one guarded-region leaf and records measured native time only when
    /// the executor reports published machine code and the leaf completed.
    fn execute_compiled_leaf(
        &mut self,
        executor: &mut dyn Tier1Executor,
        args: &[u64],
    ) -> Result<u64, Fail<'gc>> {
        let timed = self.script_telemetry.active && executor.engine() == Engine::Machine;
        let started = timed.then(std::time::Instant::now);
        let result = executor.execute(args).map_err(host);
        if let Some(started) = started
            && result.is_ok()
        {
            let elapsed_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.script_telemetry.add_native_region(elapsed_ns);
        }
        result
    }

    /// The guarded-region half of the one interpreter JIT gate.
    ///
    /// `Ok(None)` means no installed region is applicable here (no region, a
    /// different function or `pc`, or the site is disabled), so
    /// [`Interp::jit_try_enter`] may try loop OSR. `Ok(Some(true))` means the
    /// leaf completed and the frame sits on its `return_pc`; `Ok(Some(false))`
    /// means the frame was rebuilt and Tier 0 resumes at the protected `pc`.
    pub(crate) fn jit_try_region(&mut self) -> Result<Option<bool>, Fail<'gc>> {
        if self.jit.regions.is_empty() {
            return Ok(None);
        }
        let depth = u32::try_from(self.frames.len()).unwrap_or(u32::MAX);
        // Sampled before any region runs, on every step of the evaluation,
        // so the peak depth is the frame growth the caller can observe.
        self.jit.region_max_frames = self.jit.region_max_frames.max(depth);
        let (function, pc) = match self.frames.last() {
            Some(frame) => (frame.func, u32::try_from(frame.pc).unwrap_or(u32::MAX)),
            None => return Ok(None),
        };
        let Some(region_index) = self.jit.regions.iter().position(|region| {
            !region.disabled
                && region.function == function
                && region.plan.start_pc == pc
                && region.attempts < region.options.attempts
                && region.executor.is_some()
        }) else {
            return Ok(None);
        };
        let (plan, options, mut executor, mut caches) = {
            let region = &mut self.jit.regions[region_index];
            let Some(executor) = region.executor.take() else {
                return Ok(None);
            };
            region.attempts = region.attempts.saturating_add(1);
            region.entries = region.entries.saturating_add(1);
            (
                region.plan.clone(),
                region.options,
                executor,
                // Taken out for the same reason as the executor: the caches
                // must not be borrowed from `self` while the guards read the
                // frame and the heap.
                std::mem::take(&mut region.caches),
            )
        };
        let entered = self.jit_enter_region(&plan, options, executor.as_mut(), &mut caches);
        if let Some(region) = self.jit.regions.get_mut(region_index) {
            region.executor = Some(executor);
            region.caches = caches;
        }
        match entered {
            Ok(RegionEntry::Completed) => {
                if let Some(region) = self.jit.regions.get_mut(region_index) {
                    region.completed = region.completed.saturating_add(1);
                    region.attempts = 0;
                }
                Ok(Some(true))
            }
            Ok(RegionEntry::Bailed { pc, reason }) => {
                let bailout = Bailout {
                    function,
                    pc,
                    reason,
                };
                if let Some(region) = self.jit.regions.get_mut(region_index) {
                    region.bailouts.push(bailout.clone());
                    if region.attempts >= region.options.attempts {
                        region.disabled = true;
                    }
                }
                self.jit.region_bailouts.push(bailout);
                Ok(Some(false))
            }
            Err(fail) => Err(fail),
        }
    }

    /// Evaluates guards and either runs the leaf or rebuilds the frame.
    #[allow(clippy::print_stderr)]
    fn jit_enter_region(
        &mut self,
        plan: &Tier1Region,
        options: Tier1Options,
        executor: &mut dyn Tier1Executor,
        caches: &mut [PropertyCache],
    ) -> Result<RegionEntry, Fail<'gc>> {
        let forced = options.force_deopt_at;
        if forced.is_some_and(|pc| pc <= plan.start_pc) {
            return self.bail_region(plan.start_pc, BailoutReason::Forced, &[], &[]);
        }
        let mut results: Vec<Val<'gc>> = Vec::new();
        let mut equality = None;
        let mut args = vec![0_u64; usize::try_from(plan.args).unwrap_or(0)];
        for (index, site) in plan.guards.iter().enumerate() {
            // A deferred store's guard runs at the region entry, so the pc the
            // test lever compares against is the store's own bytecode pc while
            // the safepoint it resumes at stays the entry.
            let forced_pc = plan
                .stores
                .iter()
                .find(|store| u32::try_from(index).ok() == Some(store.guard))
                .map_or(site.pc, |store| store.pc);
            if forced.is_some_and(|pc| pc <= forced_pc) {
                return self.bail_region(site.pc, BailoutReason::Forced, &site.slots, &results);
            }
            let Some(cache) = caches.get_mut(index) else {
                return Err(host("tier-1 property site has no inline cache"));
            };
            let (value, written) = match self.evaluate_guard(&site.guard, cache, &mut equality) {
                Ok(Ok(guarded)) => guarded,
                Ok(Err(reason)) => {
                    return self.bail_region(site.pc, reason, &site.slots, &results);
                }
                Err(fail) => return Err(fail),
            };
            match written {
                GuardArgs::None => {}
                GuardArgs::One(index, word) => {
                    if let Some(slot) = args.get_mut(usize::try_from(index).unwrap_or(usize::MAX)) {
                        *slot = word;
                    }
                }
                GuardArgs::Pair(first, left, right) => {
                    let first = usize::try_from(first).unwrap_or(usize::MAX);
                    if let Some(slot) = args.get_mut(first) {
                        *slot = left;
                    }
                    if let Some(slot) = args.get_mut(first.saturating_add(1)) {
                        *slot = right;
                    }
                }
            }
            results.push(value);
        }
        let value = match equality {
            Some(pair) => pair.execute(self, executor, &mut args)?,
            None => self.execute_compiled_leaf(executor, &args)?,
        };
        // A deferred call executes here, at the opcode the region stands for.
        // Its own dispatch writes the destination (a native callee) or a return
        // writes it later (a script callee), and it advances the frame past the
        // call, so the region result written below is only a placeholder.
        let caller = self.frames.len().saturating_sub(1);
        let deferred = matches!(plan.result, LeafResult::Deferred(_));
        if deferred {
            let frame = self
                .frames
                .get_mut(caller)
                .ok_or_else(|| host("tier-1 call region without a frame"))?;
            frame.pc = usize::try_from(plan.start_pc).unwrap_or(usize::MAX);
            // The placeholder goes in *before* the dispatch: a native callee
            // writes the real value into the same register, and a script callee
            // writes it on return. An environment op writes no register, so it
            // must not clobber one either.
            let writes_result = plan.writes_result();
            if writes_result && let Some(slot) = frame.regs.get_mut(plan.return_register) {
                *slot = Val::undef();
            }
            // A script callee leaves its new frame on top, so the completion
            // below returns to the frame index recorded above rather than to
            // whatever is current.
            //
            // The dispatch may scavenge, which leaves the guard values stale.
            // No deferred result reads one, and none may.
            results.clear();
            self.step()?;
        }
        // Decode once, before any observable write. A predicate must carry
        // the same language type into the frame and a deferred property store.
        let result = match plan.result {
            LeafResult::Integer => Val::number(value.cast_signed() as f64),
            LeafResult::Float => Val::number(f64::from_bits(value)),
            LeafResult::Boolean => match value {
                0 => Val::bool(false),
                1 => Val::bool(true),
                _ => return Err(host("compiled Boolean result is outside 0..=1")),
            },
            LeafResult::Undefined => Val::undef(),
            LeafResult::Null => Val::null(),
            LeafResult::ConstantString(idx) => {
                let constant = self
                    .program
                    .constants
                    .get(value::u32_as_usize(idx))
                    .cloned()
                    .ok_or_else(|| host("bad tier-1 string constant"))?;
                match constant {
                    ae_js_bytecode::Constant::String(text) => self.new_string(&text)?,
                    ae_js_bytecode::Constant::Wtf16(units) => self.new_string_units(&units)?,
                    _ => return Err(host("tier-1 ConstantString does not index a string")),
                }
            }
            LeafResult::Guard(index) => *results
                .get(value::u32_as_usize(index))
                .ok_or_else(|| host("tier-1 result guard is out of range"))?,
            LeafResult::Deferred(_) => Val::undef(),
            LeafResult::NegatedGuard(index) => {
                let operand = *results
                    .get(value::u32_as_usize(index))
                    .ok_or_else(|| host("tier-1 negated guard is out of range"))?;
                // Spec: ECMA-262 §13.5.5 — negate in the operand's own type.
                match self.as_bigint(operand) {
                    Some(bigint) => self.new_bigint(bigint.neg()),
                    None => match self.as_number(operand) {
                        Some(number) => Val::number(-number),
                        None => return Err(host("negated guard is not numeric")),
                    },
                }
            }
        };
        for site in &plan.stores {
            let index = usize::try_from(site.guard).unwrap_or(usize::MAX);
            let binding_declared = matches!(
                plan.guards.get(index).map(|site| &site.guard),
                Some(Guard::DeclareBinding { .. })
            );
            if binding_declared {
                // A declaration that stopped being provable between the
                // guard and the commit (nothing ran in between, but the
                // commit re-derives the environment rather than trusting
                // the guard's word) replays the whole region in Tier 0 at
                // the entry, frame registers untouched by the leaf, so the
                // real declaration — and any `SyntaxError` — happens
                // exactly once there. It is never a script-visible failure
                // from this path.
                match self.commit_binding_store(plan, site.guard, result)? {
                    Ok(()) => {}
                    Err(reason) => {
                        return self.bail_region(plan.start_pc, reason, &[], &results);
                    }
                }
            } else {
                self.commit_store(plan, site.guard, result, caches)?;
            }
        }
        let frame = if deferred {
            self.frames.get_mut(caller)
        } else {
            self.frames.last_mut()
        }
        .ok_or_else(|| host("tier-1 completion without a frame"))?;
        // A deferred region already placed its placeholder (or has none), and
        // the dispatch owns the register from then on.
        if !deferred {
            let register = plan.return_register;
            let Some(slot) = frame.regs.get_mut(register) else {
                return Err(host("tier-1 return register is outside the frame"));
            };
            *slot = result;
        }
        frame.pc = usize::try_from(plan.return_pc).unwrap_or(usize::MAX);
        Ok(RegionEntry::Completed)
    }

    /// Commits one deferred own-property store.
    ///
    /// The store's guard already proved the receiver, the name, and the slot
    /// before the leaf ran; nothing between then and now can touch the object
    /// (the leaf is integer or `f64` arithmetic with no allocation, no call, and
    /// no frame access). The write is therefore the `[[Set]]` the interpreter
    /// would have performed for an own writable data property of a plain
    /// object, and it is performed exactly once.
    fn commit_store(
        &mut self,
        plan: &Tier1Region,
        site: u32,
        value: Val<'gc>,
        caches: &[PropertyCache],
    ) -> Result<(), Fail<'gc>> {
        let index = usize::try_from(site).map_err(|_| host("tier-1 store site overflows"))?;
        let Some(guard) = plan.guards.get(index) else {
            return Err(host("tier-1 store site is not a guard"));
        };
        let Guard::WritableOwnProperty { source, .. } = &guard.guard else {
            return Err(host("tier-1 store site is not a writable-property guard"));
        };
        let Some(cache) = caches.get(index) else {
            return Err(host("tier-1 store site has no inline cache"));
        };
        let Some(slot) = cache.resolved_slot() else {
            return Err(host("tier-1 store site has no resolved slot"));
        };
        let Some(object) = self.source_value(*source) else {
            return Err(host("tier-1 store receiver is not in the frame"));
        };
        let Some(cell) = object.cell else {
            return Err(host("tier-1 store receiver is not an object"));
        };
        let Some(slot) = usize::try_from(slot).ok() else {
            return Err(host("tier-1 store slot overflows"));
        };
        let mut stored = false;
        self.scope
            .mutate_cell(cell, |object, token| {
                let Some(prop) = object.props_mut().get_mut(slot) else {
                    return;
                };
                // The guard resolved this slot for this name in this entry and
                // nothing ran since: only the attribute bits are re-read, so a
                // hit can never write a slot the guard did not prove.
                if prop.accessor || !prop.writable || !cache.proves_key(&prop.key) {
                    return;
                }
                write_slot(token, &mut prop.value, value);
                stored = true;
            })
            .map_err(fail_gc)?;
        if !stored {
            // The guard and the commit disagree on the slot, which no script
            // can cause: the region would be writing the wrong property.
            return Err(host("tier-1 store site no longer matches its guard"));
        }
        Ok(())
    }

    /// Commits one deferred binding declaration.
    ///
    /// Spec: ECMA-262 §14.2.3 (`BlockDeclarationInstantiation`) creates the
    /// binding in the current declarative environment record (§9.1.1.1),
    /// and §6.2.5.8 (`InitializeReferencedBinding`) initializes it
    /// (§9.1.1.1.4 `InitializeBinding`). The environment is re-derived from
    /// the live frame and every guard condition re-validated here, after
    /// the leaf: the leaf is arithmetic with no allocation and no call, so
    /// nothing can have changed, and any disagreement is a typed bailout
    /// that replays the whole region in Tier 0 — never a script-visible
    /// failure. Only then are `declare` and `init_name` each performed
    /// exactly once, so a `const` binding is born immutable exactly as
    /// Tier 0 would create it.
    fn commit_binding_store(
        &mut self,
        plan: &Tier1Region,
        site: u32,
        value: Val<'gc>,
    ) -> Result<Result<(), BailoutReason>, Fail<'gc>> {
        let index = usize::try_from(site).map_err(|_| host("tier-1 store site overflows"))?;
        let Some(guard) = plan.guards.get(index) else {
            return Err(host("tier-1 store site is not a guard"));
        };
        let Guard::DeclareBinding { name, kind } = guard.guard else {
            return Err(host("tier-1 store site is not a binding-declaration guard"));
        };
        match self.declare_binding_ready(name, kind)? {
            Ok(()) => {}
            Err(reason) => return Ok(Err(reason)),
        }
        let text = self.const_str(name)?;
        self.declare(&text, kind)?;
        self.init_name(&text, value)?;
        Ok(Ok(()))
    }

    /// Consumes the frame at region entry, rebuilds it from the safepoint
    /// register file, and resumes Tier 0 at `pc`.
    fn bail_region(
        &mut self,
        pc: u32,
        reason: BailoutReason,
        slots: &[SnapshotSlot],
        results: &[Val<'gc>],
    ) -> Result<RegionEntry, Fail<'gc>> {
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| host("tier-1 bailout without a frame"))?;
        let image = FrameImage::capture(frame);
        let rebuilt = self.rebuild_frame(image, pc, slots, results)?;
        self.frames.push(rebuilt);
        Ok(RegionEntry::Bailed { pc, reason })
    }

    /// Rebuilds the interpreter frame from the captured image and the
    /// safepoint description. The entry registers are the base; each slot
    /// overwrites one register with a captured value, a guard result, a
    /// constant, or `undefined`.
    fn rebuild_frame(
        &mut self,
        image: FrameImage<'gc>,
        pc: u32,
        slots: &[SnapshotSlot],
        results: &[Val<'gc>],
    ) -> Result<Frame<'gc>, Fail<'gc>> {
        let mut regs = image.regs.clone();
        for slot in slots {
            let value = match &slot.value {
                SnapshotValue::Guard(index) => {
                    let index = usize::try_from(*index).map_err(|_| host("bad snapshot guard"))?;
                    *results
                        .get(index)
                        .ok_or_else(|| host("snapshot guard result is missing"))?
                }
                SnapshotValue::Number(number) => Val::number(*number),
                SnapshotValue::Boolean(value) => Val::bool(*value),
                SnapshotValue::String(text) => self.new_string(text)?,
                SnapshotValue::Undefined => Val::undef(),
            };
            let Some(destination) = regs.get_mut(slot.register) else {
                return Err(host("snapshot register outside the frame"));
            };
            *destination = value;
        }
        let pc = usize::try_from(pc).map_err(|_| host("snapshot pc overflows"))?;
        Ok(image.into_frame(regs, pc))
    }

    /// Evaluates one guard. `Ok(Err(reason))` is a typed bailout; `Err(fail)`
    /// is a host failure.
    fn evaluate_guard(
        &mut self,
        guard: &Guard,
        cache: &mut PropertyCache,
        equality: &mut Option<GuardedEquality<'gc>>,
    ) -> Result<Result<(Val<'gc>, GuardArgs), BailoutReason>, Fail<'gc>> {
        match guard {
            Guard::StrictEquality {
                left,
                right,
                first_arg,
                negated,
            } => {
                if equality.is_some() {
                    return Err(host("multiple streaming comparisons in one leaf"));
                }
                let (value, left) = match self.equality_operand(*left)? {
                    Ok(operand) => operand,
                    Err(reason) => return Ok(Err(reason)),
                };
                let (_, right) = match self.equality_operand(*right)? {
                    Ok(operand) => operand,
                    Err(reason) => return Ok(Err(reason)),
                };
                *equality = Some(GuardedEquality {
                    left,
                    right,
                    first_arg: *first_arg,
                    negated: *negated,
                });
                Ok(Ok((value, GuardArgs::None)))
            }
            Guard::ToBoolean { source, arg } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                if value.cell.is_none()
                    && value::tag_of(value.raw_bits()) == Some(value::TAG_UNINIT)
                {
                    return Ok(Err(BailoutReason::SourceUnavailable));
                }
                let bit = self.to_boolean(value)?;
                Ok(Ok((value, GuardArgs::One(*arg, u64::from(bit)))))
            }
            Guard::OrdinaryHasInstance {
                object,
                target,
                first_arg,
            } => self.evaluate_ordinary_has_instance(*object, *target, *first_arg),
            Guard::Int32 { source, arg } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let not_integer = match *source {
                    ValueSource::Register(register) => BailoutReason::RegisterNotInt32 { register },
                    ValueSource::Argument(index) => BailoutReason::ArgumentNotInt32 { index },
                    ValueSource::Name(name) => BailoutReason::NameNotInt32 {
                        name: self.const_str(name)?,
                    },
                };
                let Some(number) = self.as_number(value) else {
                    return Ok(Err(not_integer));
                };
                let Some(integer) = exact_i32(number) else {
                    return Ok(Err(not_integer));
                };
                Ok(Ok((
                    value,
                    GuardArgs::One(*arg, i64::from(integer).cast_unsigned()),
                )))
            }
            Guard::OwnInt32Property { source, key, arg } => {
                let object = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let Some(cell) = self.receiver(object)? else {
                    return Ok(Err(BailoutReason::NotAnObject));
                };
                let kind = self.kind(cell)?;
                let value = match self.probe_exotic_own_property(cell, kind, key)? {
                    Some(Ok(value)) => value,
                    Some(Err(reason)) => return Ok(Err(reason)),
                    None => match self.probe_property(
                        cache,
                        cell,
                        key,
                        PropertySiteKind::Load,
                        OwnReceiver::Ordinary,
                    ) {
                        Ok(Ok((_, value))) => value,
                        Ok(Err(reason)) => return Ok(Err(reason)),
                        Err(fail) => return Err(fail),
                    },
                };
                let Some(number) = self.as_number(value) else {
                    return Ok(Err(BailoutReason::PropertyNotInt32 { key: key.clone() }));
                };
                let Some(integer) = exact_i32(number) else {
                    return Ok(Err(BailoutReason::PropertyNotInt32 { key: key.clone() }));
                };
                Ok(Ok((
                    value,
                    GuardArgs::One(*arg, i64::from(integer).cast_unsigned()),
                )))
            }
            Guard::OwnProperty { source, key, arg } => {
                let object = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let Some(cell) = self.receiver(object)? else {
                    return Ok(Err(BailoutReason::NotAnObject));
                };
                let value = match self.probe_prototype_chain(cache, cell, key) {
                    Ok(Ok(value)) => value,
                    Ok(Err(reason)) => return Ok(Err(reason)),
                    Err(fail) => return Err(fail),
                };
                // The guard's value is the language value itself, so the leaf
                // argument only has to carry the same identity.
                Ok(Ok((value, GuardArgs::One(*arg, value.raw_bits()))))
            }
            Guard::IsUndefined { source } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                if !self.is_undefined(value) {
                    return Ok(Err(BailoutReason::NotUndefined { source: *source }));
                }
                Ok(Ok((value, GuardArgs::None)))
            }
            Guard::Float64 { source, arg } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let Some(number) = self.as_number(value) else {
                    return Ok(Err(BailoutReason::NotNumber { source: *source }));
                };
                Ok(Ok((value, GuardArgs::One(*arg, number.to_bits()))))
            }
            Guard::Numeric { source, arg } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                if self.as_number(value).is_none() && self.as_bigint(value).is_none() {
                    return Ok(Err(BailoutReason::NotNumeric { source: *source }));
                }
                Ok(Ok((value, GuardArgs::One(*arg, value.raw_bits()))))
            }
            Guard::OwnBooleanProperty { source, key, arg } => {
                let object = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let Some(cell) = self.receiver(object)? else {
                    return Ok(Err(BailoutReason::NotAnObject));
                };
                let kind = self.kind(cell)?;
                let value = match self.probe_exotic_own_property(cell, kind, key)? {
                    Some(Ok(value)) => value,
                    Some(Err(reason)) => return Ok(Err(reason)),
                    None => match self.probe_property(
                        cache,
                        cell,
                        key,
                        PropertySiteKind::Load,
                        OwnReceiver::Ordinary,
                    ) {
                        Ok(Ok((_, value))) => value,
                        Ok(Err(reason)) => return Ok(Err(reason)),
                        Err(fail) => return Err(fail),
                    },
                };
                let bit = if value.cell.is_none() {
                    match value::tag_of(value.raw_bits()) {
                        Some(value::TAG_FALSE) => 0_u64,
                        Some(value::TAG_TRUE) => 1_u64,
                        _ => {
                            return Ok(Err(BailoutReason::PropertyNotBoolean { key: key.clone() }));
                        }
                    }
                } else {
                    return Ok(Err(BailoutReason::PropertyNotBoolean { key: key.clone() }));
                };
                Ok(Ok((value, GuardArgs::One(*arg, bit))))
            }
            Guard::WritableOwnProperty { source, key } => {
                let Some(object) = self.source_value(*source) else {
                    return Ok(Err(BailoutReason::SourceUnavailable));
                };
                let Some(cell) = self.receiver(object)? else {
                    return Ok(Err(BailoutReason::NotAnObject));
                };
                let Some(key_value) = self.source_value(*key) else {
                    return Ok(Err(BailoutReason::SourceUnavailable));
                };
                // The interpreter would convert this key at the `SetProp`; the
                // guard must not run that conversion twice, so only a key that
                // already is a string primitive is acceptable.
                let Some(text) = self.primitive_string(key_value)? else {
                    return Ok(Err(BailoutReason::StoreKeyNotString));
                };
                match self.probe_property(
                    cache,
                    cell,
                    &text,
                    PropertySiteKind::Store,
                    OwnReceiver::Ordinary,
                ) {
                    // A store guard feeds no leaf argument; the value it returns
                    // is the receiver, which no safepoint slot references.
                    Ok(Ok(_)) => Ok(Ok((object, GuardArgs::None))),
                    Ok(Err(reason)) => Ok(Err(reason)),
                    Err(fail) => Err(fail),
                }
            }
            Guard::Function { source, function } => {
                let value = match self.guard_value(*source)? {
                    Ok(value) => value,
                    Err(reason) => return Ok(Err(reason)),
                };
                let Some(cell) = value.cell else {
                    return Ok(Err(BailoutReason::CalleeMismatch { source: *source }));
                };
                let view = self.scope.get(cell).map_err(fail_gc)?;
                if view.kind() != KIND_FUNCTION
                    || view.native_id() != 0
                    || view.func_id() != *function
                {
                    return Ok(Err(BailoutReason::CalleeMismatch { source: *source }));
                }
                Ok(Ok((value, GuardArgs::None)))
            }
            Guard::DeclareBinding { name, kind } => {
                match self.declare_binding_ready(*name, *kind)? {
                    Ok(()) => Ok(Ok((Val::undef(), GuardArgs::None))),
                    Err(reason) => Ok(Err(reason)),
                }
            }
        }
    }

    /// Spec: ECMA-262 §13.10.2 (`InstanceofOperator`), §20.2.3.6
    /// (`Function.prototype[@@hasInstance]`), and §7.3.22 (`OrdinaryHasInstance`).
    /// Evaluates ordinary `instanceof` without running getters, proxies, or script.
    fn evaluate_ordinary_has_instance(
        &mut self,
        object: ValueSource,
        target: ValueSource,
        first_arg: u32,
    ) -> Result<Result<(Val<'gc>, GuardArgs), BailoutReason>, Fail<'gc>> {
        let object_val = match self.guard_value(object)? {
            Ok(value) => value,
            Err(reason) => return Ok(Err(reason)),
        };
        if object_val.cell.is_none()
            && value::tag_of(object_val.raw_bits()) == Some(value::TAG_UNINIT)
        {
            return Ok(Err(BailoutReason::SourceUnavailable));
        }
        let target_val = match self.guard_value(target)? {
            Ok(value) => value,
            Err(reason) => return Ok(Err(reason)),
        };
        if target_val.cell.is_none()
            && value::tag_of(target_val.raw_bits()) == Some(value::TAG_UNINIT)
        {
            return Ok(Err(BailoutReason::SourceUnavailable));
        }
        if !self.is_object(target_val)? {
            return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
        }
        let Some(target_cell) = target_val.cell else {
            return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
        };
        {
            let view = self.scope.get(target_cell).map_err(fail_gc)?;
            if view.kind() != KIND_FUNCTION || view.native_id() == N_BOUND {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
        }
        let mut seen = Vec::new();
        let mut cursor = Some(target_cell);
        while let Some(at) = cursor {
            let raw = at.compressed().raw();
            if seen.contains(&raw) || seen.len() >= 128 {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
            seen.push(raw);
            let (kind, sym_hit) = {
                let view = self.scope.get(at).map_err(fail_gc)?;
                let hit = view
                    .props()
                    .iter()
                    .enumerate()
                    .find(|(_, prop)| matches!(prop.key, Key::Sym(id) if id == SYM_HAS_INSTANCE))
                    .map(|(idx, prop)| {
                        (
                            idx,
                            prop.accessor,
                            prop.value.imm,
                            prop.value.edge.raw().raw(),
                        )
                    });
                (view.kind(), hit)
            };
            if kind == KIND_PROXY {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
            if let Some((idx, accessor, imm, edge)) = sym_hit {
                if accessor {
                    return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
                }
                let method_val = self.prop_slot_value(at, idx, imm, edge)?;
                if !self.is_undefined(method_val) {
                    let Some(method_cell) = method_val.cell else {
                        return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
                    };
                    let mview = self.scope.get(method_cell).map_err(fail_gc)?;
                    if mview.kind() != KIND_FUNCTION || mview.native_id() != N_FN_HAS_INSTANCE {
                        return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
                    }
                }
                break;
            }
            cursor = self.proto_of(at)?;
        }
        // ECMA-262 §7.3.22 step 3: non-object left-hand operands return false
        // before reading `target.prototype`.
        if !self.is_object(object_val)? {
            return Ok(Ok((object_val, GuardArgs::Pair(first_arg, 0, 1))));
        }
        let Some(obj_cell) = object_val.cell else {
            return Ok(Ok((object_val, GuardArgs::Pair(first_arg, 0, 1))));
        };
        seen.clear();
        let mut proto_cell = None;
        cursor = Some(target_cell);
        while let Some(at) = cursor {
            let raw = at.compressed().raw();
            if seen.contains(&raw) || seen.len() >= 128 {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
            seen.push(raw);
            let (kind, prop_hit) = {
                let view = self.scope.get(at).map_err(fail_gc)?;
                let hit = view
                    .props()
                    .iter()
                    .enumerate()
                    .find(|(_, prop)| matches!(&prop.key, Key::Str(text) if text == "prototype"))
                    .map(|(idx, prop)| {
                        (
                            idx,
                            prop.accessor,
                            prop.value.imm,
                            prop.value.edge.raw().raw(),
                        )
                    });
                (view.kind(), hit)
            };
            if !matches!(kind, KIND_FUNCTION | KIND_ORDINARY) {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
            if let Some((idx, accessor, imm, edge)) = prop_hit {
                if accessor {
                    return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
                }
                let proto_val = self.prop_slot_value(at, idx, imm, edge)?;
                if !self.is_object(proto_val)? {
                    return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
                }
                proto_cell = proto_val.cell;
                break;
            }
            cursor = self.proto_of(at)?;
        }
        let Some(proto_cell) = proto_cell else {
            return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
        };
        let proto_raw = proto_cell.compressed().raw();
        let proto_key = value::heap_bits(proto_raw);
        seen.clear();
        cursor = Some(obj_cell);
        while let Some(at) = cursor {
            let raw = at.compressed().raw();
            if seen.contains(&raw) || seen.len() >= 128 {
                return Ok(Ok((object_val, GuardArgs::Pair(first_arg, 0, proto_key))));
            }
            seen.push(raw);
            if self.kind(at)? == KIND_PROXY {
                return Ok(Err(BailoutReason::UnsupportedInstanceof { target }));
            }
            let Some(parent) = self.proto_of(at)? else {
                return Ok(Ok((object_val, GuardArgs::Pair(first_arg, 0, proto_key))));
            };
            if parent.compressed().raw() == proto_raw {
                return Ok(Ok((
                    object_val,
                    GuardArgs::Pair(first_arg, proto_key, proto_key),
                )));
            }
            cursor = Some(parent);
        }
        Ok(Ok((object_val, GuardArgs::Pair(first_arg, 0, proto_key))))
    }

    /// Spec: ECMA-262 §7.2.15, IsStrictlyEqual. No coercion, wrapper
    /// unboxing, property access, or comparison takes place in the guard.
    fn equality_operand(
        &mut self,
        source: ValueSource,
    ) -> Result<Result<(Val<'gc>, EqualityOperand<'gc>), BailoutReason>, Fail<'gc>> {
        let value = match self.guard_value(source)? {
            Ok(value) => value,
            Err(reason) => return Ok(Err(reason)),
        };
        let operand = if let Some(number) = self.as_number(value) {
            EqualityOperand::Number(number)
        } else if let Some(cell) = value.cell {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.kind() == KIND_STRING && !object.derived() && !object.extensible() {
                EqualityOperand::String(cell)
            } else {
                // Same identity as Interp::strict_eq. Rebuild from the live
                // capability after any moving collection. The leaf compares
                // integers in this epoch and never dereferences a heap key.
                EqualityOperand::Identity(value::heap_bits(cell.compressed().raw()))
            }
        } else if matches!(
            value::tag_of(value.raw_bits()),
            Some(
                value::TAG_UNDEF
                    | value::TAG_NULL
                    | value::TAG_FALSE
                    | value::TAG_TRUE
                    | value::TAG_SYMBOL
            )
        ) {
            EqualityOperand::Identity(value.raw_bits())
        } else {
            // BigInt table IDs are not mathematical values. An uninitialized
            // binding must also stay on the interpreter's exception path.
            return Ok(Err(BailoutReason::UnsupportedEqualityOperand { source }));
        };
        Ok(Ok((value, operand)))
    }

    /// The object cell behind a guard's receiver value, or `None` when the value
    /// is not an object.
    fn receiver(&mut self, object: Val<'gc>) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = object.cell else {
            return Ok(None);
        };
        Ok(if self.is_object(object)? {
            Some(cell)
        } else {
            None
        })
    }

    /// Resolves one own property through the site's inline cache and rebuilds
    /// its value. `Ok(Err(reason))` is a typed bailout.
    fn probe_property(
        &mut self,
        cache: &mut PropertyCache,
        cell: Gc<'gc, JsCell>,
        key: &str,
        kind: PropertySiteKind,
        receiver: OwnReceiver,
    ) -> Result<Result<(OwnSlot, Val<'gc>), BailoutReason>, Fail<'gc>> {
        let outcome = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            cache.resolve(view, key, kind, receiver)
        };
        let slot = match outcome {
            Ok(slot) => slot,
            Err(miss) => return Ok(Err(property_bailout(miss, key))),
        };
        let value = self.slot_value(cell, slot)?;
        Ok(Ok((slot, value)))
    }

    /// The value of a resolved own property slot. The slot's bits are read
    /// again so a hit never returns a value the property no longer holds; a
    /// non-zero edge is re-verified against the heap before it becomes a
    /// capability.
    fn slot_value(&self, cell: Gc<'gc, JsCell>, slot: OwnSlot) -> Result<Val<'gc>, Fail<'gc>> {
        let index = usize::try_from(slot.index).unwrap_or(usize::MAX);
        self.prop_slot_value(cell, index, slot.imm, slot.edge)
    }

    fn prop_slot_value(
        &self,
        cell: Gc<'gc, JsCell>,
        index: usize,
        imm: u64,
        edge: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if edge == 0 {
            return Ok(Val::bits(imm));
        }
        let field = self
            .scope
            .read_field(cell, move |object| {
                object
                    .props()
                    .get(index)
                    .map_or(&ABSENT_SLOT_EDGE, |prop| &prop.value.edge)
            })
            .map_err(fail_gc)?;
        Ok(field.map_or_else(|| Val::bits(imm), Val::from_cell))
    }

    fn element_slot_value(
        &self,
        cell: Gc<'gc, JsCell>,
        index: u32,
        imm: u64,
        edge: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if edge == 0 {
            return Ok(Val::bits(imm));
        }
        let field = self
            .scope
            .read_field(cell, move |object| {
                object
                    .elements_map()
                    .and_then(|map| map.get(index))
                    .map_or(&ABSENT_SLOT_EDGE, |elem| &elem.slot.edge)
            })
            .map_err(fail_gc)?;
        Ok(field.map_or_else(|| Val::bits(imm), Val::from_cell))
    }

    /// Resolves `key` for a load by walking `[[Get]]`'s prototype chain
    /// (ECMA-262 §10.1.8.1, which succeeds through `[[GetOwnProperty]]`
    /// §10.1.8.1 and stops at the first hit).
    ///
    /// The chain is re-walked on every evaluation, so a mutated `[[Prototype]]`,
    /// a deleted property, and a re-added accessor are all observed rather than
    /// assumed. A link may be an ordinary object, a callable, an array, or an
    /// `arguments` object — kinds whose own-property answer is the exotic step
    /// below plus the property list. Any other kind (a proxy, a typed array, a
    /// boxed primitive, a RegExp, a module namespace) bails to Tier 0, as does
    /// an accessor: no getter ever runs here.
    fn probe_prototype_chain(
        &mut self,
        cache: &mut PropertyCache,
        cell: Gc<'gc, JsCell>,
        key: &str,
    ) -> Result<Result<Val<'gc>, BailoutReason>, Fail<'gc>> {
        let mut current = cell;
        let mut receiver = true;
        loop {
            let kind = self.kind(current)?;
            match self.probe_exotic_own_property(current, kind, key)? {
                Some(Ok(value)) => return Ok(Ok(value)),
                Some(Err(reason)) => return Ok(Err(reason)),
                None => {}
            }
            if receiver {
                // The receiver keeps the site's inline cache.
                match self.probe_property(
                    cache,
                    current,
                    key,
                    PropertySiteKind::Load,
                    OwnReceiver::IndexedLoad,
                ) {
                    Ok(Ok((_, value))) => return Ok(Ok(value)),
                    Ok(Err(BailoutReason::MissingOwnProperty { .. })) => {}
                    Ok(Err(reason)) => return Ok(Err(reason)),
                    Err(fail) => return Err(fail),
                }
            } else {
                match self.probe_list(current, key)? {
                    Ok(value) => return Ok(Ok(value)),
                    // A link without the name continues up the chain; an
                    // accessor anywhere on it needs Tier 0's getter call.
                    Err(BailoutReason::MissingOwnProperty { .. }) => {}
                    Err(reason) => return Ok(Err(reason)),
                }
            }
            let next = self
                .scope
                .read_field(current, |object| object.proto())
                .map_err(fail_gc)?;
            let Some(next) = next else {
                return Ok(Err(BailoutReason::MissingOwnProperty {
                    key: key.to_owned(),
                }));
            };
            current = next;
            receiver = false;
        }
    }

    /// The first own data property named `key` in `cell`'s property list,
    /// without the inline cache. Used for the links above the receiver.
    fn probe_list(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &str,
    ) -> Result<Result<Val<'gc>, BailoutReason>, Fail<'gc>> {
        if !Self::own_property_is_list_exact(self.kind(cell)?) {
            return Ok(Err(BailoutReason::NotPlainObject {
                key: key.to_owned(),
            }));
        }
        let found = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            object
                .props()
                .iter()
                .enumerate()
                .find(|(_, prop)| matches!(&prop.key, Key::Str(text) if text == key))
                .map(|(index, prop)| {
                    (
                        index,
                        prop.accessor,
                        prop.value.imm,
                        prop.value.edge.raw().raw(),
                    )
                })
        };
        let Some((index, accessor, imm, edge)) = found else {
            return Ok(Err(BailoutReason::MissingOwnProperty {
                key: key.to_owned(),
            }));
        };
        if accessor {
            return Ok(Err(BailoutReason::AccessorProperty {
                key: key.to_owned(),
            }));
        }
        Ok(Ok(self.prop_slot_value(cell, index, imm, edge)?))
    }

    /// Spec: ECMA-262 §10.4.2 (Array exotic own `length` and indexed elements) and
    /// §10.4.4.1 / §10.4.4.3 (Arguments exotic parameter map and own data properties).
    /// Reads own data properties without running getters, coercions, or prototype walks.
    fn probe_exotic_own_property(
        &self,
        cell: Gc<'gc, JsCell>,
        kind: u8,
        key: &str,
    ) -> Result<Option<Result<Val<'gc>, BailoutReason>>, Fail<'gc>> {
        if kind == KIND_ARRAY {
            if key == "length" {
                let len = self.scope.get(cell).map_err(fail_gc)?.length();
                return Ok(Some(Ok(Val::number(len))));
            }
            let Some(index) = canonical_index(key) else {
                return Ok(None);
            };
            let (prop_hit, elem_hit) = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                let prop_hit = object
                    .props()
                    .iter()
                    .enumerate()
                    .find(|(_, prop)| matches!(&prop.key, Key::Str(text) if text == key))
                    .map(|(idx, prop)| {
                        (
                            idx,
                            prop.accessor,
                            prop.value.imm,
                            prop.value.edge.raw().raw(),
                        )
                    });
                let elem_hit = object
                    .elements_map()
                    .and_then(|map| map.get(index))
                    .map(|elem| (elem.slot.imm, elem.slot.edge.raw().raw()));
                (prop_hit, elem_hit)
            };
            if let Some((idx, accessor, imm, edge)) = prop_hit {
                if accessor {
                    return Ok(Some(Err(BailoutReason::AccessorProperty {
                        key: key.to_owned(),
                    })));
                }
                return Ok(Some(Ok(self.prop_slot_value(cell, idx, imm, edge)?)));
            }
            if let Some((imm, edge)) = elem_hit {
                return Ok(Some(Ok(self.element_slot_value(cell, index, imm, edge)?)));
            }
            return Ok(Some(Err(BailoutReason::MissingOwnProperty {
                key: key.to_owned(),
            })));
        }
        if kind == KIND_ARGUMENTS {
            let index = canonical_index(key);
            if let Some(index) = index {
                let env = self
                    .scope
                    .read_field(cell, |object| object.target())
                    .map_err(fail_gc)?;
                let mapped_name = self
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .keys_slice()
                    .get(value::u32_as_usize(index))
                    .cloned()
                    .unwrap_or_default();
                if let Some(env) = env
                    && !mapped_name.is_empty()
                {
                    let env_view = self.scope.get(env).map_err(fail_gc)?;
                    if let Some(binding) = env_view
                        .bindings_slice()
                        .iter()
                        .find(|binding| binding.name == mapped_name)
                    {
                        if !binding.initialized || binding.kind == BIND_IMPORT {
                            return Ok(Some(Err(BailoutReason::BindingUnavailable {
                                name: mapped_name,
                            })));
                        }
                        let resolved = self
                            .scope
                            .resolve_field(&binding.slot.edge)
                            .map_err(fail_gc)?;
                        let val =
                            resolved.map_or_else(|| Val::bits(binding.slot.imm), Val::from_cell);
                        return Ok(Some(Ok(val)));
                    }
                }
            }
            let (prop_hit, elem_hit) = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                let prop_hit = object
                    .props()
                    .iter()
                    .enumerate()
                    .find(|(_, prop)| matches!(&prop.key, Key::Str(text) if text == key))
                    .map(|(idx, prop)| {
                        (
                            idx,
                            prop.accessor,
                            prop.value.imm,
                            prop.value.edge.raw().raw(),
                        )
                    });
                let elem_hit = index.and_then(|idx| {
                    object
                        .elements_map()
                        .and_then(|map| map.get(idx))
                        .map(|elem| (idx, elem.slot.imm, elem.slot.edge.raw().raw()))
                });
                (prop_hit, elem_hit)
            };
            if let Some((idx, accessor, imm, edge)) = prop_hit {
                if accessor {
                    return Ok(Some(Err(BailoutReason::AccessorProperty {
                        key: key.to_owned(),
                    })));
                }
                return Ok(Some(Ok(self.prop_slot_value(cell, idx, imm, edge)?)));
            }
            if let Some((idx, imm, edge)) = elem_hit {
                return Ok(Some(Ok(self.element_slot_value(cell, idx, imm, edge)?)));
            }
            return Ok(Some(Err(BailoutReason::MissingOwnProperty {
                key: key.to_owned(),
            })));
        }
        if kind == KIND_FUNCTION && key == "name" {
            // ECMA-262 §10.2.4 (`SetFunctionName`): a function's own `name`
            // stays virtualized in the cell until a define or delete
            // materializes it, so a property-list miss is not absence. The
            // value is a string Tier 0 materializes; the probe reports the
            // typed bailout instead of letting the chain walk past the
            // function to an inherited `name`.
            let (materialized, deleted) = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                (
                    object
                        .props()
                        .iter()
                        .any(|prop| matches!(&prop.key, Key::Str(text) if text == "name")),
                    object.fn_name_deleted(),
                )
            };
            if !materialized && !deleted {
                return Ok(Some(Err(BailoutReason::NotPlainObject {
                    key: key.to_owned(),
                })));
            }
        }
        Ok(None)
    }

    /// Whether `kind`'s `[[GetOwnProperty]]` is exactly its property list for
    /// every key the exotic step above did not already answer. A proxy
    /// consults its trap, a module namespace its exports, a boxed string its
    /// `length` and indices, a RegExp its virtualized `lastIndex`, a typed
    /// array its elements, a DOM interface its named properties — none of
    /// those may be read as a plain list.
    fn own_property_is_list_exact(kind: u8) -> bool {
        matches!(
            kind,
            KIND_ORDINARY
                | KIND_FUNCTION
                | KIND_ARRAY
                | KIND_ARGUMENTS
                | KIND_ERROR
                | KIND_DATE
                | KIND_MAP
                | KIND_SET
                | KIND_WEAKMAP
                | KIND_WEAKSET
                | KIND_PROMISE
                | KIND_ITER
                | KIND_NUMBER
                | KIND_BOOL
                | KIND_GENERATOR
        )
    }

    /// The live value a guard inspects, or `None` when the frame does not have
    /// that slot (a script frame has no arguments, for example).
    fn source_value(&self, source: ValueSource) -> Option<Val<'gc>> {
        let frame = self.frames.last()?;
        match source {
            ValueSource::Register(register) => frame.regs.get(register),
            ValueSource::Argument(index) => frame.args.get(usize::try_from(index).ok()?).copied(),
            ValueSource::Name(_) => None,
        }
    }

    /// The live value a guard inspects. `Err` is a typed bailout: the source
    /// did not hold a value this tier may read without running script.
    fn guard_value(
        &mut self,
        source: ValueSource,
    ) -> Result<Result<Val<'gc>, BailoutReason>, Fail<'gc>> {
        let Some(frame) = self.frames.last() else {
            return Ok(Err(BailoutReason::SourceUnavailable));
        };
        match source {
            ValueSource::Register(register) => Ok(match frame.regs.get(register) {
                Some(value) => Ok(value),
                None => Err(BailoutReason::SourceUnavailable),
            }),
            ValueSource::Argument(index) => {
                let value = usize::try_from(index)
                    .ok()
                    .and_then(|index| frame.args.get(index))
                    .copied();
                Ok(match value {
                    Some(value) => Ok(value),
                    None => Err(BailoutReason::SourceUnavailable),
                })
            }
            ValueSource::Name(name) => self.guard_binding(name),
        }
    }

    /// Spec: ECMA-262 §14.2.3 (`BlockDeclarationInstantiation`) over
    /// §9.1.1.1 (declarative environment records): the binding a
    /// `let`/`const` declaration will create must not exist yet in the
    /// current environment, the current environment must not be a `with`
    /// object environment (its `HasBinding` can run script), and at the
    /// root lexical environment no non-configurable own global property
    /// may carry the name (§16.1.7) — exactly the conditions under which
    /// the interpreter's `declare` creates the binding without a
    /// `SyntaxError`. Proved with scope reads only; any other state is a
    /// typed bailout, and Tier 0 performs the real declaration once.
    fn declare_binding_ready(
        &self,
        name: u32,
        kind: u8,
    ) -> Result<Result<(), BailoutReason>, Fail<'gc>> {
        if kind != ae_js_bytecode::DECL_LET && kind != ae_js_bytecode::DECL_CONST {
            return Ok(Err(BailoutReason::SourceUnavailable));
        }
        let text = self.const_str(name)?;
        let Some(env) = self.envs.last().copied() else {
            return Ok(Err(BailoutReason::SourceUnavailable));
        };
        let view = self.scope.get(env).map_err(fail_gc)?;
        if view.with_obj() {
            return Ok(Err(BailoutReason::ObjectEnvironment { name: text }));
        }
        if view
            .bindings_slice()
            .iter()
            .any(|binding| binding.name == text)
        {
            return Ok(Err(BailoutReason::BindingAlreadyDeclared { name: text }));
        }
        if view.parent().is_null()
            && let Some(prop) = self.prop_at(self.global, &PKey::Str(text.as_str().into()))?
            && !prop.configurable
        {
            return Ok(Err(BailoutReason::BindingAlreadyDeclared { name: text }));
        }
        Ok(Ok(()))
    }

    /// Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`) and §9.1.1.4
    /// (global environment records). Follow lexical parents, never the caller's
    /// dynamic stack. Stop before any lookup that could execute JavaScript.
    fn guard_binding(&mut self, name: u32) -> Result<Result<Val<'gc>, BailoutReason>, Fail<'gc>> {
        use super::DeoptReason;
        let reason = match self.jit_capsule(name, false)? {
            Ok(capsule) => return Ok(Ok(capsule.value)),
            Err(reason) => reason,
        };
        let text = self.const_str(name)?;
        Ok(Err(match reason {
            DeoptReason::ObjectEnvironment { .. } => {
                BailoutReason::ObjectEnvironment { name: text }
            }
            DeoptReason::BindingRead { .. } => BailoutReason::BindingUnavailable { name: text },
            _ => BailoutReason::UnresolvedName { name: text },
        }))
    }
}

enum GuardArgs {
    None,
    One(u32, u64),
    Pair(u32, u64, u64),
}

/// The site kind of a property guard, and its statically known name when the
/// plan has one.
fn property_site(guard: &Guard) -> Option<(PropertySiteKind, Option<&str>)> {
    match guard {
        Guard::OwnInt32Property { key, .. }
        | Guard::OwnBooleanProperty { key, .. }
        | Guard::OwnProperty { key, .. } => Some((PropertySiteKind::Load, Some(key.as_str()))),
        Guard::WritableOwnProperty { .. } => Some((PropertySiteKind::Store, None)),
        Guard::Int32 { .. }
        | Guard::Numeric { .. }
        | Guard::IsUndefined { .. }
        | Guard::Float64 { .. }
        | Guard::StrictEquality { .. }
        | Guard::Function { .. }
        | Guard::ToBoolean { .. }
        | Guard::DeclareBinding { .. }
        | Guard::OrdinaryHasInstance { .. } => None,
    }
}

/// Typed bailout for one inline-cache miss.
fn property_bailout(miss: CacheMiss, key: &str) -> BailoutReason {
    let key = key.to_owned();
    match miss {
        CacheMiss::Missing => BailoutReason::MissingOwnProperty { key },
        CacheMiss::Accessor => BailoutReason::AccessorProperty { key },
        CacheMiss::ReadOnly => BailoutReason::PropertyNotWritable { key },
        CacheMiss::StoreUnsupported => BailoutReason::StoreUnsupported { key },
        CacheMiss::NotPlainObject => BailoutReason::NotPlainObject { key },
        CacheMiss::Megamorphic => BailoutReason::MegamorphicProperty { key },
    }
}

#[cfg(test)]
mod tests {
    //! `DeclareBinding` region execution over hand-built bytecode.
    //!
    //! The compiler never emits an admissible pair slice (every return
    //! operand is produced by a fresh op after the `InitName`, and
    //! `return x` reads `x` through a same-name `GetName`), so the planner
    //! tests in `ae-jit` prove admission on synthetic bytecode while these
    //! tests splice synthetic ops into a compiled skeleton function and run
    //! the real guard/commit/bailout machinery against a Tier 0 evaluation
    //! of the same spliced program.
    use super::*;
    use ae_js_bytecode::{BIN_ADD, ByteFunc, Constant, DECL_CONST, DECL_LET, Op, Program};

    type Test = Result<(), Box<dyn std::error::Error>>;

    fn hand_func(ops: Vec<Op>, registers: u32, strict: bool) -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length: 0,
            ops,
            registers,
            strict,
            arrow: false,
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

    struct ConstLeaf(u64);

    impl Tier1Executor for ConstLeaf {
        fn execute(&mut self, _args: &[u64]) -> Result<u64, String> {
            Ok(self.0)
        }
    }

    struct AddOneLeaf;

    impl Tier1Executor for AddOneLeaf {
        fn execute(&mut self, args: &[u64]) -> Result<u64, String> {
            let first = args.first().copied().unwrap_or(0);
            Ok(first.cast_signed().wrapping_add(1).cast_unsigned())
        }
    }

    struct HandSplice {
        ops: Vec<Op>,
        registers: u32,
        strict: bool,
        region: Option<(Tier1Region, Box<dyn Tier1Executor>)>,
    }

    fn err_text(err: impl std::fmt::Debug) -> String {
        format!("{err:?}")
    }

    /// Links `skeleton` into a fresh realm, links `extra_funcs`, appends
    /// `hand_consts`, replaces the target function's ops (the named
    /// function, or the script entry when `target` is `None`) with the
    /// splice the closure builds from the linked-pool bases, and evaluates
    /// with the splice's region installed (or bare Tier 0 when it is
    /// `None`).
    #[allow(clippy::too_many_arguments)]
    fn hand_eval(
        skeleton: &str,
        hand_consts: Vec<Constant>,
        extra_consts: Vec<Constant>,
        extra_funcs: Vec<ByteFunc>,
        target: Option<&str>,
        splice: impl FnOnce(u32, u32, u32) -> HandSplice,
        options: Tier1Options,
    ) -> Result<Tier1Execution<Result<EvalOutcome, VmError>>, String> {
        let mut realm = Realm::new().map_err(err_text)?;
        let script = parse_script(skeleton).map_err(err_text)?;
        let compiled = compile_script(&script).map_err(err_text)?;
        let entry = link(&mut realm.program, compiled).map_err(err_text)?;
        let extra_base = u32::try_from(realm.program.functions.len()).map_err(err_text)?;
        if !extra_funcs.is_empty() {
            link(
                &mut realm.program,
                Program {
                    constants: extra_consts,
                    functions: extra_funcs,
                    main: 0,
                },
            )
            .map_err(err_text)?;
        }
        let const_base = u32::try_from(realm.program.constants.len()).map_err(err_text)?;
        realm.program.constants.extend(hand_consts);
        let target_idx = match target {
            Some(name) => realm
                .program
                .functions
                .iter()
                .position(|func| func.name.as_deref() == Some(name))
                .and_then(|index| u32::try_from(index).ok())
                .ok_or_else(|| format!("skeleton function {name} missing"))?,
            None => entry,
        };
        let built = splice(const_base, extra_base, target_idx);
        {
            let func = realm
                .program
                .functions
                .get_mut(usize::try_from(target_idx).map_err(err_text)?)
                .ok_or_else(|| "splice target outside the program".to_owned())?;
            func.ops = built.ops;
            func.registers = built.registers;
            func.strict = built.strict;
        }
        let outcome = realm.with_interp(|vm| {
            if let Some((plan, executor)) = built.region {
                vm.jit
                    .install_regions(vec![(target_idx, None, plan, executor)], options);
            }
            vm.run(entry)
        });
        Ok(realm.jit.take_region_report(outcome))
    }

    fn outcome_key(outcome: &Result<EvalOutcome, VmError>) -> String {
        format!("{outcome:?}")
    }

    fn completed(report: &Tier1Execution<Result<EvalOutcome, VmError>>) -> u32 {
        report.completed
    }

    /// The closure-observe splice shared by the completion tests: `f`
    /// stores a closure reading `x` into `holder.h` in Tier 0, then the
    /// hand region replaces `Declare`/`InitName`/`Return`. The closure
    /// call after `f` returns observes exactly the binding the commit
    /// created.
    fn closure_splice(
        const_base: u32,
        extra_base: u32,
        target_idx: u32,
        kind: u8,
        strict: bool,
        region: bool,
    ) -> HandSplice {
        let holder = const_base;
        let h = const_base + 1;
        let x = const_base + 2;
        let n20 = const_base + 3;
        let n22 = const_base + 4;
        let ops = vec![
            Op::EnterEnv,
            Op::Closure {
                dst: 0,
                func: extra_base,
            },
            Op::GetName {
                dst: 1,
                name: holder,
            },
            Op::LoadConst { dst: 2, idx: h },
            Op::SetProp {
                obj: 1,
                key: 2,
                src: 0,
            },
            Op::Declare { name: x, kind },
            Op::LoadConst { dst: 1, idx: n20 },
            Op::LoadConst { dst: 2, idx: n22 },
            Op::Bin {
                dst: 3,
                op: BIN_ADD,
                left: 1,
                right: 2,
            },
            Op::InitName { name: x, src: 3 },
            Op::Return { src: 3 },
        ];
        let region = region.then(|| {
            (
                Tier1Region {
                    function: target_idx,
                    start_pc: 5,
                    return_pc: 10,
                    return_register: 3,
                    result: LeafResult::Integer,
                    args: 0,
                    guards: vec![GuardSite {
                        pc: 5,
                        guard: Guard::DeclareBinding { name: x, kind },
                        slots: Vec::new(),
                    }],
                    stores: vec![StoreSite { guard: 0, pc: 9 }],
                },
                Box::new(ConstLeaf(42)) as Box<dyn Tier1Executor>,
            )
        });
        HandSplice {
            ops,
            registers: 4,
            strict,
            region,
        }
    }

    fn closure_consts() -> Vec<Constant> {
        vec![
            Constant::String("holder".to_owned()),
            Constant::String("h".to_owned()),
            Constant::String("x".to_owned()),
            Constant::Number(20.0),
            Constant::Number(22.0),
        ]
    }

    #[test]
    fn let_pair_completes_and_the_commit_is_observable() -> Test {
        let skeleton = "var holder = {}; function f() { return 0; } f(); holder.h();";
        let read_x = hand_func(
            vec![
                Op::EnterEnv,
                Op::GetName { dst: 0, name: 0 },
                Op::Return { src: 0 },
            ],
            1,
            false,
        );
        for strict in [false, true] {
            let tier0 = hand_eval(
                skeleton,
                closure_consts(),
                vec![Constant::String("x".to_owned())],
                vec![read_x.clone()],
                Some("f"),
                |base, extra, target| closure_splice(base, extra, target, DECL_LET, strict, false),
                Tier1Options::default(),
            )?;
            let run = hand_eval(
                skeleton,
                closure_consts(),
                vec![Constant::String("x".to_owned())],
                vec![read_x.clone()],
                Some("f"),
                |base, extra, target| closure_splice(base, extra, target, DECL_LET, strict, true),
                Tier1Options::default(),
            )?;
            assert_eq!(completed(&run), 1, "strict={strict}: {run:?}");
            assert!(
                run.bailouts.is_empty(),
                "strict={strict}: {:?}",
                run.bailouts
            );
            assert_eq!(
                outcome_key(&run.outcome),
                outcome_key(&tier0.outcome),
                "strict={strict}"
            );
            match &run.outcome {
                Ok(outcome) => assert_eq!(outcome.value, "42", "strict={strict}"),
                Err(err) => return Err(format!("strict={strict}: tier1 failed: {err:?}").into()),
            }
        }
        Ok(())
    }

    #[test]
    fn const_pair_commits_an_immutable_binding() -> Test {
        let skeleton = "var holder = {}; function f() { return 0; } f(); holder.h();";
        let assign_x = hand_func(
            vec![
                Op::EnterEnv,
                Op::LoadConst { dst: 0, idx: 0 },
                Op::SetName { name: 1, src: 0 },
                Op::GetName { dst: 1, name: 1 },
                Op::Return { src: 1 },
            ],
            2,
            false,
        );
        let extra_consts = || vec![Constant::Number(1.0), Constant::String("x".to_owned())];
        let tier0 = hand_eval(
            skeleton,
            closure_consts(),
            extra_consts(),
            vec![assign_x.clone()],
            Some("f"),
            |base, extra, target| closure_splice(base, extra, target, DECL_CONST, false, false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            closure_consts(),
            extra_consts(),
            vec![assign_x.clone()],
            Some("f"),
            |base, extra, target| closure_splice(base, extra, target, DECL_CONST, false, true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 1, "{run:?}");
        assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => {
                return Err(format!(
                    "const assignment must throw, completed with {}",
                    outcome.value
                )
                .into());
            }
            Err(err) => assert!(format!("{err:?}").contains("TypeError"), "{err:?}"),
        }
        Ok(())
    }

    #[test]
    fn already_declared_bails_out_and_tier0_reraises() -> Test {
        let skeleton = "function f() { return 0; } f();";
        let splice = |with_region: bool| {
            move |const_base: u32, _extra: u32, target_idx: u32| {
                let x = const_base;
                let one = const_base + 1;
                let ops = vec![
                    Op::EnterEnv,
                    Op::Declare {
                        name: x,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: one },
                    Op::InitName { name: x, src: 0 },
                    Op::Declare {
                        name: x,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: one },
                    Op::InitName { name: x, src: 0 },
                    Op::Return { src: 0 },
                ];
                let region = with_region.then(|| {
                    (
                        Tier1Region {
                            function: target_idx,
                            start_pc: 4,
                            return_pc: 7,
                            return_register: 0,
                            result: LeafResult::Integer,
                            args: 0,
                            guards: vec![GuardSite {
                                pc: 4,
                                guard: Guard::DeclareBinding {
                                    name: x,
                                    kind: DECL_LET,
                                },
                                slots: Vec::new(),
                            }],
                            stores: vec![StoreSite { guard: 0, pc: 6 }],
                        },
                        Box::new(ConstLeaf(1)) as Box<dyn Tier1Executor>,
                    )
                });
                HandSplice {
                    ops,
                    registers: 1,
                    strict: false,
                    region,
                }
            }
        };
        let consts = || vec![Constant::String("x".to_owned()), Constant::Number(1.0)];
        let tier0 = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 0, "{run:?}");
        assert_eq!(run.bailouts.len(), 1, "{:?}", run.bailouts);
        assert_eq!(run.bailouts[0].pc, 4);
        assert_eq!(
            run.bailouts[0].reason,
            BailoutReason::BindingAlreadyDeclared {
                name: "x".to_owned()
            }
        );
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => {
                return Err(format!("duplicate declare must throw, got {}", outcome.value).into());
            }
            Err(err) => assert!(format!("{err:?}").contains("Syntax"), "{err:?}"),
        }
        Ok(())
    }

    #[test]
    fn root_lexical_conflict_bails_out_and_configurable_shadowing_completes() -> Test {
        // The splice itself defines the global `x` property first (in Tier
        // 0, before the region entry), then declares the root lexical `x`:
        // ECMA-262 §16.1.7 conflicts only with a non-configurable own
        // global property, so the restricted property bails out to a Tier 0
        // `SyntaxError` while the configurable one is shadowed and the
        // region completes.
        let splice = |configurable: bool, with_region: bool| {
            move |const_base: u32, _extra: u32, target_idx: u32| {
                let obj = const_base;
                let define = const_base + 1;
                let global_this = const_base + 2;
                let x = const_base + 3;
                let value_key = const_base + 4;
                let one = const_base + 5;
                let writable_key = const_base + 6;
                let configurable_key = const_base + 7;
                let n42 = const_base + 8;
                let ops = vec![
                    Op::LoadConst {
                        dst: 2,
                        idx: define,
                    },
                    Op::GetName { dst: 0, name: obj },
                    Op::GetProp {
                        dst: 0,
                        obj: 0,
                        key: 2,
                    },
                    Op::GetName {
                        dst: 1,
                        name: global_this,
                    },
                    Op::LoadConst { dst: 2, idx: x },
                    Op::Object { dst: 3 },
                    Op::LoadConst { dst: 4, idx: one },
                    Op::LoadConst {
                        dst: 5,
                        idx: value_key,
                    },
                    Op::SetProp {
                        obj: 3,
                        key: 5,
                        src: 4,
                    },
                    Op::LoadBool {
                        dst: 4,
                        value: true,
                    },
                    Op::LoadConst {
                        dst: 5,
                        idx: writable_key,
                    },
                    Op::SetProp {
                        obj: 3,
                        key: 5,
                        src: 4,
                    },
                    Op::LoadBool {
                        dst: 4,
                        value: configurable,
                    },
                    Op::LoadConst {
                        dst: 5,
                        idx: configurable_key,
                    },
                    Op::SetProp {
                        obj: 3,
                        key: 5,
                        src: 4,
                    },
                    Op::ArgMark,
                    Op::Arg { src: 1 },
                    Op::Arg { src: 2 },
                    Op::Arg { src: 3 },
                    Op::Call {
                        dst: 0,
                        callee: 0,
                        this_reg: 1,
                        mode: 0,
                    },
                    Op::Declare {
                        name: x,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: n42 },
                    Op::InitName { name: x, src: 0 },
                    Op::Return { src: 0 },
                ];
                let region = with_region.then(|| {
                    (
                        Tier1Region {
                            function: target_idx,
                            start_pc: 20,
                            return_pc: 23,
                            return_register: 0,
                            result: LeafResult::Integer,
                            args: 0,
                            guards: vec![GuardSite {
                                pc: 20,
                                guard: Guard::DeclareBinding {
                                    name: x,
                                    kind: DECL_LET,
                                },
                                slots: Vec::new(),
                            }],
                            stores: vec![StoreSite { guard: 0, pc: 22 }],
                        },
                        Box::new(ConstLeaf(42)) as Box<dyn Tier1Executor>,
                    )
                });
                HandSplice {
                    ops,
                    registers: 6,
                    strict: false,
                    region,
                }
            }
        };
        let consts = || {
            vec![
                Constant::String("Object".to_owned()),
                Constant::String("defineProperty".to_owned()),
                Constant::String("globalThis".to_owned()),
                Constant::String("x".to_owned()),
                Constant::String("value".to_owned()),
                Constant::Number(1.0),
                Constant::String("writable".to_owned()),
                Constant::String("configurable".to_owned()),
                Constant::Number(42.0),
            ]
        };
        let skeleton = "0;";
        let tier0 = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            None,
            splice(false, false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            None,
            splice(false, true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 0, "{run:?}");
        assert_eq!(run.bailouts.len(), 1, "{:?}", run.bailouts);
        assert_eq!(run.bailouts[0].pc, 20);
        assert_eq!(
            run.bailouts[0].reason,
            BailoutReason::BindingAlreadyDeclared {
                name: "x".to_owned()
            }
        );
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => {
                return Err(format!("root conflict must throw, got {}", outcome.value).into());
            }
            Err(err) => assert!(format!("{err:?}").contains("Syntax"), "{err:?}"),
        }

        let tier0 = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            None,
            splice(true, false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            None,
            splice(true, true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 1, "{run:?}");
        assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => assert_eq!(outcome.value, "42"),
            Err(err) => return Err(format!("configurable shadow must complete: {err:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn with_object_environment_bails_out_to_tier0() -> Test {
        let skeleton = "var holder = {}; function f() { return 0; } f();";
        let splice = |with_region: bool| {
            move |const_base: u32, _extra: u32, target_idx: u32| {
                let holder = const_base;
                let x = const_base + 1;
                let n20 = const_base + 2;
                let n22 = const_base + 3;
                let ops = vec![
                    Op::EnterEnv,
                    Op::GetName {
                        dst: 0,
                        name: holder,
                    },
                    Op::EnterWith { obj: 0 },
                    Op::Declare {
                        name: x,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 1, idx: n20 },
                    Op::LoadConst { dst: 2, idx: n22 },
                    Op::Bin {
                        dst: 3,
                        op: BIN_ADD,
                        left: 1,
                        right: 2,
                    },
                    Op::InitName { name: x, src: 3 },
                    Op::Return { src: 3 },
                ];
                let region = with_region.then(|| {
                    (
                        Tier1Region {
                            function: target_idx,
                            start_pc: 3,
                            return_pc: 8,
                            return_register: 3,
                            result: LeafResult::Integer,
                            args: 0,
                            guards: vec![GuardSite {
                                pc: 3,
                                guard: Guard::DeclareBinding {
                                    name: x,
                                    kind: DECL_LET,
                                },
                                slots: Vec::new(),
                            }],
                            stores: vec![StoreSite { guard: 0, pc: 7 }],
                        },
                        Box::new(ConstLeaf(42)) as Box<dyn Tier1Executor>,
                    )
                });
                HandSplice {
                    ops,
                    registers: 4,
                    strict: false,
                    region,
                }
            }
        };
        let consts = || {
            vec![
                Constant::String("holder".to_owned()),
                Constant::String("x".to_owned()),
                Constant::Number(20.0),
                Constant::Number(22.0),
            ]
        };
        let tier0 = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 0, "{run:?}");
        assert_eq!(run.bailouts.len(), 1, "{:?}", run.bailouts);
        assert_eq!(run.bailouts[0].pc, 3);
        assert_eq!(
            run.bailouts[0].reason,
            BailoutReason::ObjectEnvironment {
                name: "x".to_owned()
            }
        );
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => assert_eq!(outcome.value, "42"),
            Err(err) => return Err(format!("with replay must complete: {err:?}").into()),
        }
        Ok(())
    }

    // A later guard failure replays the whole region at its entry: the
    // initializer's call runs in Tier 0 exactly once per replayed entry
    // (the leaf never ran it), so the counter matches the bare Tier 0 run.
    #[test]
    fn anchored_bailout_replays_the_initializer_exactly_once() -> Test {
        let skeleton = "var count = 0; function tick() { count = count + 1; return 1; } function f(a) { return 0; } f(\"a\"); f(\"b\"); count;";
        let splice = |with_region: bool| {
            move |const_base: u32, _extra: u32, target_idx: u32| {
                let x = const_base;
                let tick = const_base + 1;
                let ops = vec![
                    Op::EnterEnv,
                    Op::Declare {
                        name: x,
                        kind: DECL_LET,
                    },
                    Op::ArgMark,
                    Op::CallName { dst: 0, name: tick },
                    Op::LoadArg { dst: 1, index: 0 },
                    Op::Bin {
                        dst: 2,
                        op: BIN_ADD,
                        left: 0,
                        right: 1,
                    },
                    Op::InitName { name: x, src: 2 },
                    Op::Return { src: 2 },
                ];
                let region = with_region.then(|| {
                    (
                        Tier1Region {
                            function: target_idx,
                            start_pc: 1,
                            return_pc: 7,
                            return_register: 2,
                            result: LeafResult::Integer,
                            args: 1,
                            guards: vec![
                                GuardSite {
                                    pc: 1,
                                    guard: Guard::DeclareBinding {
                                        name: x,
                                        kind: DECL_LET,
                                    },
                                    slots: Vec::new(),
                                },
                                GuardSite {
                                    pc: 1,
                                    guard: Guard::Int32 {
                                        source: ValueSource::Argument(0),
                                        arg: 0,
                                    },
                                    slots: Vec::new(),
                                },
                            ],
                            stores: vec![StoreSite { guard: 0, pc: 6 }],
                        },
                        Box::new(AddOneLeaf) as Box<dyn Tier1Executor>,
                    )
                });
                HandSplice {
                    ops,
                    registers: 3,
                    strict: false,
                    region,
                }
            }
        };
        let consts = || {
            vec![
                Constant::String("x".to_owned()),
                Constant::String("tick".to_owned()),
            ]
        };
        let tier0 = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            consts(),
            Vec::new(),
            Vec::new(),
            Some("f"),
            splice(true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 0, "{run:?}");
        assert_eq!(run.bailouts.len(), 1, "{:?}", run.bailouts);
        assert_eq!(run.bailouts[0].pc, 1);
        assert_eq!(
            run.bailouts[0].reason,
            BailoutReason::ArgumentNotInt32 { index: 0 }
        );
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => assert_eq!(outcome.value, "2"),
            Err(err) => return Err(format!("anchored replay must complete: {err:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn gc_pressure_around_the_region_keeps_the_environment_stable() -> Test {
        let skeleton = "var junk = []; for (var i = 0; i < 5000; i++) { junk.push({a: i}); } var holder = {}; function f() { return 0; } f(); holder.h();";
        let read_x = hand_func(
            vec![
                Op::EnterEnv,
                Op::GetName { dst: 0, name: 0 },
                Op::Return { src: 0 },
            ],
            1,
            false,
        );
        let tier0 = hand_eval(
            skeleton,
            closure_consts(),
            vec![Constant::String("x".to_owned())],
            vec![read_x.clone()],
            Some("f"),
            |base, extra, target| closure_splice(base, extra, target, DECL_LET, false, false),
            Tier1Options::default(),
        )?;
        let run = hand_eval(
            skeleton,
            closure_consts(),
            vec![Constant::String("x".to_owned())],
            vec![read_x.clone()],
            Some("f"),
            |base, extra, target| closure_splice(base, extra, target, DECL_LET, false, true),
            Tier1Options::default(),
        )?;
        assert_eq!(completed(&run), 1, "{run:?}");
        assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
        assert_eq!(outcome_key(&run.outcome), outcome_key(&tier0.outcome));
        match &run.outcome {
            Ok(outcome) => assert_eq!(outcome.value, "42"),
            Err(err) => return Err(format!("gc-pressure run must complete: {err:?}").into()),
        }
        Ok(())
    }

    /// Probes one chain from inside an interpreter epoch and reports the
    /// guard-level outcome as text the asserts can match on.
    fn probe_chain(realm: &mut Realm, name: &str, key: &str) -> Result<String, String> {
        realm
            .with_interp(|vm| {
                let base = vm
                    .get_str(Val::from_cell(vm.global), name)
                    .map_err(|fail| vm.fail_to_vm(fail))?;
                let Some(cell) = base.cell else {
                    return Err(VmError::Host(format!("{name} is not an object")));
                };
                let mut cache = PropertyCache::new();
                let probed = vm
                    .probe_prototype_chain(&mut cache, cell, key)
                    .map_err(|fail| vm.fail_to_vm(fail))?;
                Ok(match probed {
                    Ok(value) => match vm.primitive_string(value) {
                        Ok(Some(text)) => format!("value:{text}"),
                        _ => "value:<non-string>".to_owned(),
                    },
                    Err(reason) => format!("bailout:{reason}"),
                })
            })
            .map_err(err_text)
    }

    /// `Function.name` stays virtualized in the cell until materialized: the
    /// Tier 2 probe must bail out instead of reading the list miss as
    /// absence and walking to an inherited `name` (the `tier2-fast`
    /// `e.constructor.name == ""` miscompile).
    #[test]
    fn virtualized_function_name_bails_out_instead_of_walking_the_chain() -> Test {
        let mut realm = Realm::new().map_err(err_text)?;
        realm.eval("function userFn(){}").map_err(err_text)?;
        // `Error`'s own `name` is still virtualized: the probe must bail, not
        // read the list miss as absence (it walked on to an inherited empty
        // `name` before the fix).
        let outcome = probe_chain(&mut realm, "Error", "name")?;
        assert!(
            outcome.starts_with("bailout:"),
            "Error.name must bail to Tier 0, got {outcome}"
        );
        // A function declaration materializes its `name`, so the list is
        // exact and the probe serves the true value.
        assert_eq!(probe_chain(&mut realm, "userFn", "name")?, "value:userFn");
        // Deleted: the walk continues and the inherited materialized
        // `%Function.prototype%.name` ("") is the correct answer — this very
        // property is what the pre-fix probe returned for `Error.name`.
        realm.eval("delete userFn.name;").map_err(err_text)?;
        assert_eq!(probe_chain(&mut realm, "userFn", "name")?, "value:");
        Ok(())
    }

    /// A prototype-chain link whose `[[GetOwnProperty]]` is not its property
    /// list (a boxed String's `length` and indices here) must bail out, not
    /// be scanned as a plain list and treated as missing.
    #[test]
    fn exotic_chain_links_bail_out_instead_of_list_scans() -> Test {
        let mut realm = Realm::new().map_err(err_text)?;
        // The decoy above the wrapper makes a wrong walk observable: a list
        // scan misses the wrapper's virtualized "0" and "length" and would
        // return the decoy instead of the wrapper's own unit.
        realm
            .eval(
                "var viaString = Object.create(new String('ab'));
                 Object.prototype[0] = 'decoy';
                 Object.defineProperty(Object.prototype, 'length', { value: 'decoy-len', configurable: true });",
            )
            .map_err(err_text)?;
        for key in ["length", "0"] {
            let outcome = probe_chain(&mut realm, "viaString", key)?;
            assert!(
                outcome.starts_with("bailout:"),
                "boxed-string link must bail for {key}, got {outcome}"
            );
        }
        Ok(())
    }
}
