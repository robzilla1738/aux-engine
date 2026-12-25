//! Register-machine opcodes.
//!
//! Words are little-endian `u32`s. The first word of an instruction is its tag; the
//! rest are operands. [`Program::to_bytes`] / [`Program::from_bytes`] round-trip a
//! whole compiled script, including the constant pool and nested functions.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use ae_js_syntax::SourceText;

/// Number, string, `BigInt`, or no payload. Booleans, null, and undefined are opcodes.
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    /// IEEE-754 value. NaN is canonicalized by the VM, not here.
    Number(f64),
    /// UTF-8 string constant (ECMAScript strings are UTF-16 at runtime).
    String(String),
    /// UTF-16 code units of a string that contains an unpaired surrogate.
    Wtf16(Vec<u16>),
    /// `BigInt` literal body: decimal digits or a `0x`/`0o`/`0b` run.
    /// Spec: ECMA-262 §12.8.3 (`BigIntLiteral`). The VM owns the value domain.
    BigInt(String),
}

/// One compiled function, script, arrow, method, or constructor.
#[derive(Debug, Clone, PartialEq)]
pub struct ByteFunc {
    /// Binding name, when the function has one.
    pub name: Option<String>,
    /// `Function.length` (formals, not counting rest).
    pub length: u32,
    /// Bytecode. Register indices are `u32` with no language-level cap.
    pub ops: Vec<Op>,
    /// Registers touched, including the parameters' scratch space.
    pub registers: u32,
    /// Strict-mode code.
    pub strict: bool,
    /// Arrow function. Captures `this` and `new.target`; not constructable.
    pub arrow: bool,
    /// The body may evaluate `new.target` (ECMA-262 §13.3): true for ordinary
    /// function bodies and class initializers, inherited by arrows, false only
    /// at script/module/eval top level.
    pub new_target: bool,
    /// Async function, method, or arrow (ECMA-262 §25.7).
    pub is_async: bool,
    /// Generator function or method (ECMA-262 §27.3).
    pub is_generator: bool,
    /// Derived class constructor (`extends`).
    pub derived: bool,
    /// Any class constructor — invocation without `new` is a TypeError
    /// (ECMA-262 §15.7.1 — class constructors are never callable).
    pub class_ctor: bool,
    /// `[[Construct]]` is present.
    pub construct: bool,
    /// Top-level script. Completion value is returned.
    pub script: bool,
    /// Instance field initializers, invoked from the constructor (ECMA-262 §15.7.14).
    pub field_inits: Vec<u32>,
    /// Lexically inside a class field initializer or static block, where the
    /// `arguments` object does not exist and eval code inheriting this context
    /// must reject `arguments` as an early error (ECMA-262 §15.7.1).
    pub no_arguments: bool,
    /// Lexically enclosing private-name scope chain at the function's
    /// definition point, outermost first: (textual name, compiled key)
    /// pairs. Direct eval inside the function inherits it so `eval` source
    /// can reference the same private elements (ECMA-262 §19.2.1.1 —
    /// the eval's private environment is the caller's). Shared: every
    /// function defined under the same class body chain holds the same
    /// allocation, so a class with N private fields costs O(N) once, not
    /// O(N) per field initializer.
    pub private_names: Arc<Vec<(String, String)>>,
    /// Sloppy simple-parameter positional names for the mapped arguments
    /// object: empty when the arguments object is unmapped, with an empty
    /// string at positions shadowed by a later duplicate (ECMA-262
    /// §10.4.4.6.1 — only the final occurrence of a name is mapped).
    pub mapped_params: Vec<String>,
    /// The formals carry parameter expressions (defaults, patterns, or a
    /// rest element). FunctionDeclarationInstantiation then binds the
    /// parameters (and the arguments object) in a separate environment that a
    /// direct eval inside an initializer can still see (ECMA-262 §10.2.11
    /// steps 19–22), which EvalDeclarationInstantiation rejects as a var
    /// hoisting conflict (§19.2.1.4 step 3.b).
    pub non_simple_params: bool,
    /// Exact source text of the production that created this function — the
    /// `[[SourceText]]` `Function.prototype.toString` returns for a
    /// user-defined function (ECMA-262 §20.2.3.5). `None` for engine-created
    /// functions that have no source text: the script body, field
    /// initializers, static blocks, private installers, and the function
    /// produced by the `Function` constructor.
    pub source: Option<SourceText>,
}

/// Compiled script and the functions it closes over.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// Constant pool. Indices in [`Op`] point here.
    pub constants: Vec<Constant>,
    /// Function table. Index 0 is the script when produced by [`crate::compile_script`].
    pub functions: Vec<ByteFunc>,
    /// Function to run.
    pub main: u32,
}

/// Failure to decode a bytecode image. Not a script error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// What was wrong with the image.
    pub message: String,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bytecode decode error: {}", self.message)
    }
}

impl std::error::Error for DecodeError {}

/// `+`
pub const BIN_ADD: u8 = 1;
/// `-`
pub const BIN_SUB: u8 = 2;
/// `*`
pub const BIN_MUL: u8 = 3;
/// `/`
pub const BIN_DIV: u8 = 4;
/// `%`
pub const BIN_REM: u8 = 5;
/// `**`
pub const BIN_POW: u8 = 6;
/// `<<`
pub const BIN_SHL: u8 = 7;
/// `>>`
pub const BIN_SHR: u8 = 8;
/// `>>>`
pub const BIN_USHR: u8 = 9;
/// `&`
pub const BIN_BIT_AND: u8 = 10;
/// `|`
pub const BIN_BIT_OR: u8 = 11;
/// `^`
pub const BIN_BIT_XOR: u8 = 12;
/// `==`
pub const BIN_EQ: u8 = 13;
/// `!=`
pub const BIN_NE: u8 = 14;
/// `===`
pub const BIN_SEQ: u8 = 15;
/// `!==`
pub const BIN_SNE: u8 = 16;
/// `<`
pub const BIN_LT: u8 = 17;
/// `<=`
pub const BIN_LTE: u8 = 18;
/// `>`
pub const BIN_GT: u8 = 19;
/// `>=`
pub const BIN_GTE: u8 = 20;
/// `in`
pub const BIN_IN: u8 = 21;
/// `instanceof`
pub const BIN_INSTANCEOF: u8 = 22;
/// `&&`
pub const BIN_AND: u8 = 23;
/// `||`
pub const BIN_OR: u8 = 24;
/// `??`
pub const BIN_NULLISH: u8 = 25;

/// Unary `+` (ToNumber).
pub const UN_PLUS: u8 = 1;
/// Unary `-`.
pub const UN_MINUS: u8 = 2;
/// `!`
pub const UN_NOT: u8 = 3;
/// `~`
pub const UN_BITNOT: u8 = 4;
/// `typeof` on a value, not an unresolved identifier.
pub const UN_TYPEOF: u8 = 5;
/// `void`
pub const UN_VOID: u8 = 6;
/// String-hint `ToString` conversion — template interpolation semantics,
/// distinct from default-hint concatenation (ECMA-262 §13.3.8.1 step 7).
pub const UN_STR: u8 = 9;
/// Increment by one in the operand's numeric type (`ToNumeric`, ECMA-262 §13.4).
/// Lowering `++` to binary `+ 1` would stringify strings and reject `BigInt`s.
pub const UN_INC: u8 = 7;
/// `ToNumeric` identity — the operand value of an update expression
/// (ECMA-262 §13.4 step 3).
pub const UN_NUMERIC: u8 = 10;
/// Decrement by one in the operand's numeric type (ECMA-262 §13.4).
pub const UN_DEC: u8 = 8;

/// Jump when ToBoolean is false.
pub const WHEN_FALSY: u8 = 0;
/// Jump when ToBoolean is true.
pub const WHEN_TRUTHY: u8 = 1;
/// Jump when the value is `null` or `undefined`.
pub const WHEN_NULLISH: u8 = 2;
/// Jump when the value is neither `null` nor `undefined`.
pub const WHEN_NOT_NULLISH: u8 = 3;
/// Jump when the value is `undefined` (destructuring defaults).
pub const WHEN_UNDEF: u8 = 4;
/// Jump when the value is not `undefined`.
pub const WHEN_DEF: u8 = 5;

/// Function-scoped `var`.
pub const DECL_VAR: u8 = 0;
/// `let`
pub const DECL_LET: u8 = 1;
/// `const`
pub const DECL_CONST: u8 = 2;
/// Script-level `var` / function on the global object.
pub const DECL_GLOBAL: u8 = 3;
/// Function-expression self-name: immutable like a `const` but silent on
/// sloppy writes, matching CreateImmutableBinding consensus behavior.
pub const DECL_FNNAME: u8 = 4;
/// Hoisted function declaration. Behaves as [`DECL_VAR`] in declarative
/// environments, but a global target applies `CanDeclareGlobalFunction`
/// (ECMA-262 §9.1.1.4.15) instead of `CanDeclareGlobalVar` (§9.1.1.4.14).
pub const DECL_FUNCTION: u8 = 5;

/// Ordinary call. `this` is `undefined` (strict callee) or the global object.
pub const CALL: u8 = 0;
/// Method call. `this_reg` is the receiver.
pub const CALL_METHOD: u8 = 1;
/// `new`.
pub const CALL_NEW: u8 = 2;
/// Ordinary call whose callee source text is exactly the identifier `eval`.
/// The VM still checks `%eval%` identity before applying direct-eval semantics
/// (ECMA-262 §13.3.6.1 and §19.2.1.1).
pub const CALL_EVAL: u8 = 3;

/// One instruction. Register operands are `u32`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    /// No operation.
    Nop,
    /// Load a constant-pool entry.
    LoadConst {
        /// Destination register.
        dst: u32,
        /// Pool index.
        idx: u32,
    },
    /// `undefined`
    LoadUndef {
        /// Destination register.
        dst: u32,
    },
    /// A private name created for this evaluation of a class.
    ///
    /// Spec: ECMA-262 §9.2 — each evaluation of a class definition allocates
    /// fresh Private Names. The string uses the `\0#…#digits` shape the VM
    /// treats as a private key.
    FreshPrivate {
        /// Destination register.
        dst: u32,
    },
    /// `null`
    LoadNull {
        /// Destination register.
        dst: u32,
    },
    /// Boolean.
    LoadBool {
        /// Destination register.
        dst: u32,
        /// Value.
        value: bool,
    },
    /// Current `this`.
    LoadThis {
        /// Destination register.
        dst: u32,
    },
    /// `new.target`.
    LoadNewTarget {
        /// Destination register.
        dst: u32,
    },
    /// `import.meta` for the active module.
    LoadImportMeta {
        /// Destination register.
        dst: u32,
    },
    /// Formal argument, or `undefined` if missing.
    LoadArg {
        /// Destination register.
        dst: u32,
        /// Zero-based index.
        index: u32,
    },
    /// Array of arguments from `skip` onward.
    ArgsRest {
        /// Destination register.
        dst: u32,
        /// Number of fixed formals to skip.
        skip: u32,
    },
    /// The `arguments` object for the current frame.
    MakeArguments {
        /// Destination register.
        dst: u32,
    },
    /// Pending `catch` exception.
    LoadException {
        /// Destination register.
        dst: u32,
    },
    /// Script completion value (empty completions stay put).
    LoadCompletion {
        /// Destination register.
        dst: u32,
    },
    /// Record a non-empty completion (ECMA-262 §6.2.4).
    SetCompletion {
        /// Source register.
        src: u32,
    },
    /// Copy a register.
    Move {
        /// Destination register.
        dst: u32,
        /// Source register.
        src: u32,
    },
    /// Resolve a name (ECMA-262 §9.1.1 / `GetIdentifierReference` + `GetValue`).
    GetName {
        /// Destination register.
        dst: u32,
        /// Constant-pool string.
        name: u32,
    },
    /// `PutValue` on an identifier.
    SetName {
        /// Constant-pool string.
        name: u32,
        /// Source register.
        src: u32,
    },
    /// Resolve an identifier reference once, memoizing an object-environment
    /// base (ECMA-262 §13.15.2 — the reference of a compound assignment is
    /// created exactly once and must survive the property being deleted by a
    /// getter or the right-hand side). `dst` receives the base object when
    /// resolution lands on an object environment (with-object or global
    /// object), and null when it lands on a declarative binding or is
    /// unresolvable — declarative bindings cannot disappear mid-operation,
    /// so the name paths remain exact for them.
    ResolveNameRef {
        /// Destination register.
        dst: u32,
        /// Constant-pool string.
        name: u32,
    },
    /// Read through a memoized reference: the object base when the `ref`
    /// Build the frozen template object for a tagged-template evaluation
    /// (ECMA-262 §13.3.8 `GetTemplateObject`). Pool entries at
    /// `base..base+count` are the cooked strings and `base+count..base+count*2`
    /// the matching raw strings, appended contiguously by the compiler.
    TemplateObject {
        /// Destination register.
        dst: u32,
        /// Pool index of the first cooked string.
        base: u32,
        /// Number of template segments.
        count: u32,
    },
    /// Validate a class heritage value and extract the prototype parent
    /// (ECMA-262 §15.7.14 steps 5-8): non-constructors and non-object,
    /// non-null `prototype` values are TypeErrors. `extends null` is
    /// handled by the compile-time branch around this op.
    ClassHeritage {
        /// Destination register for the prototype parent.
        dst: u32,
        /// Heritage value register.
        super_reg: u32,
    },
    /// Throw a TypeError when a computed static class element key is the
    /// string `prototype` (ECMA-262 §15.7.14 — the static-semantics ban on
    /// literal keys is a parse error, but computed keys surface only at
    /// evaluation time). Non-string keys pass through.
    CheckStaticKey {
        /// Key register to validate.
        key: u32,
    },
    /// register is non-null, plain `GetName` resolution otherwise.
    GetNameRef {
        /// Destination register.
        dst: u32,
        /// Constant-pool string.
        name: u32,
        /// Memoized base register from `ResolveNameRef`.
        ref_obj: u32,
    },
    /// Write through a memoized reference, mirroring `GetNameRef`.
    SetNameRef {
        /// Constant-pool string.
        name: u32,
        /// Memoized base register from `ResolveNameRef`.
        ref_obj: u32,
        /// Source register.
        src: u32,
    },
    /// Read a member property through a fresh reference, memoizing the
    /// converted key into `ck` for a subsequent write. The null/undefined
    /// base check fires before key conversion, matching GetValue's ordering
    /// (ECMA-262 §6.2.5.4) — a throwing `toString` on the key must not
    /// observe a null base as a conversion error.
    GetPropMemo {
        /// Destination register.
        dst: u32,
        /// Base object register.
        obj: u32,
        /// Raw key register (unevaluated conversion).
        key: u32,
        /// Converted-key output register shared with the write.
        ck: u32,
    },
    /// Convert a value to a property key once, memoizing the conversion of
    /// a computed member key so a compound assignment's read and write share
    /// it (ECMA-262 §6.2.5.4/5 — `[[ReferencedName]]` conversion happens at
    /// first use and is then fixed in the reference).
    ToPropKey {
        /// Destination register.
        dst: u32,
        /// Source register holding the unevaluated-key value.
        src: u32,
    },
    /// Annex-B block-function copy: write the nearest *var* binding of the
    /// name, skipping intervening declarative bindings — a no-op when no var
    /// binding exists because the hoist was suppressed (ECMA-262 §B.3.2).
    SetVarName {
        /// Constant-pool string.
        name: u32,
        /// Source register.
        src: u32,
    },
    /// `typeof` on an identifier, including an unresolvable one.
    TypeofName {
        /// Destination register.
        dst: u32,
        /// Constant-pool string.
        name: u32,
    },
    /// `delete` on an identifier.
    DeleteName {
        /// Destination register.
        dst: u32,
        /// Constant-pool string.
        name: u32,
    },
    /// Create a binding. `let` / `const` start uninitialized (TDZ).
    Declare {
        /// Constant-pool string.
        name: u32,
        /// [`DECL_VAR`], [`DECL_LET`], [`DECL_CONST`], or [`DECL_GLOBAL`].
        kind: u8,
    },
    /// Initialize a lexical or variable binding.
    InitName {
        /// Constant-pool string.
        name: u32,
        /// Source register.
        src: u32,
    },
    /// Binary operation. Short-circuit operators are jumps, not this opcode.
    Bin {
        /// Destination register.
        dst: u32,
        /// `BIN_*` code.
        op: u8,
        /// Left register.
        left: u32,
        /// Right register.
        right: u32,
    },
    /// Unary operation.
    Un {
        /// Destination register.
        dst: u32,
        /// `UN_*` code.
        op: u8,
        /// Source register.
        src: u32,
    },
    /// Unconditional jump.
    Jump {
        /// Absolute instruction index.
        pc: u32,
    },
    /// Conditional jump.
    JumpIf {
        /// Absolute instruction index.
        pc: u32,
        /// Tested register.
        src: u32,
        /// `WHEN_*` code.
        when: u8,
    },
    /// Pop declarative environments down to `depth`, running `finally` blocks
    /// whose span does not contain `pc`, then jump.
    Unwind {
        /// Environment-stack depth to keep, relative to the frame base.
        depth: u32,
        /// Absolute instruction index.
        pc: u32,
    },
    /// Ordinary object.
    Object {
        /// Destination register.
        dst: u32,
    },
    /// Array exotic object.
    Array {
        /// Destination register.
        dst: u32,
    },
    /// `[[SetPrototypeOf]]`.
    SetProto {
        /// Object register.
        obj: u32,
        /// Prototype register (`null` clears it).
        proto: u32,
    },
    /// `GetV`.
    GetProp {
        /// Destination register.
        dst: u32,
        /// Base register.
        obj: u32,
        /// Key register.
        key: u32,
    },
    /// `Set`.
    SetProp {
        /// Base register.
        obj: u32,
        /// Key register.
        key: u32,
        /// Source register.
        src: u32,
    },
    /// `delete`.
    DelProp {
        /// Destination register.
        dst: u32,
        /// Base register.
        obj: u32,
        /// Key register.
        key: u32,
    },
    /// Append a dense element.
    ArrayElem {
        /// Array register.
        arr: u32,
        /// Source register.
        src: u32,
    },
    /// Append a hole.
    ArrayHole {
        /// Array register.
        arr: u32,
    },
    /// Spread into an array.
    SpreadArr {
        /// Array register.
        arr: u32,
        /// Iterable register.
        src: u32,
    },
    /// Copy enumerable properties (ECMA-262 §7.3.25).
    SpreadObj {
        /// Target register.
        obj: u32,
        /// Source register.
        src: u32,
    },
    /// Push one argument.
    Arg {
        /// Source register.
        src: u32,
    },
    /// Spread an iterable onto the argument list.
    SpreadArg {
        /// Iterable register.
        src: u32,
    },
    /// Forward an array's indexed elements without iteration — the default
    /// derived constructor's argument forwarding uses the argument list
    /// directly rather than the spread protocol (ECMA-262 §10.2.3 step 4).
    SpreadDirect {
        /// Array register.
        src: u32,
    },
    /// Mark the argument-list base so nested calls can nest.
    ArgMark,
    /// Call an identifier. `this` is the `with` base when the name resolves
    /// there, otherwise `undefined` (ECMA-262 §13.3.6.1 WithBaseObject).
    CallName {
        /// Destination register.
        dst: u32,
        /// Name constant index.
        name: u32,
    },
    /// Call or construct. Arguments sit above the matching [`Op::ArgMark`].
    Call {
        /// Destination register.
        dst: u32,
        /// Callee register.
        callee: u32,
        /// Receiver register when `mode` is [`CALL_METHOD`].
        this_reg: u32,
        /// [`CALL`], [`CALL_METHOD`], or [`CALL_NEW`].
        mode: u8,
    },
    /// Return from the current function. Runs pending `finally` blocks.
    Return {
        /// Source register.
        src: u32,
    },
    /// Throw. Runs `catch` / `finally`.
    Throw {
        /// Source register.
        src: u32,
    },
    /// Allocate a closure for `func`, capturing the current environment.
    Closure {
        /// Destination register.
        dst: u32,
        /// Function-table index.
        func: u32,
    },
    /// Set `[[HomeObject]]` for `super` (ECMA-262 §10.2.11).
    SetHome {
        /// Function register.
        func: u32,
        /// Home object register.
        home: u32,
    },
    /// Define a getter.
    DefGetter {
        /// Object register.
        obj: u32,
        /// Key register.
        key: u32,
        /// Function register.
        src: u32,
        /// Enumerable flag — object literals are enumerable, class accessors are not.
        enumerable: u32,
    },
    /// Define a setter.
    DefSetter {
        /// Object register.
        obj: u32,
        /// Key register.
        key: u32,
        /// Function register.
        src: u32,
        /// Enumerable flag — object literals are enumerable, class accessors are not.
        enumerable: u32,
    },
    /// Enter a `try`. Zero means "absent" for `catch_pc` / `finally_pc` (pc 0 is the
    /// prologue, never a real handler target; the compiler uses `u32::MAX` for absent).
    Try {
        /// Catch entry, or `u32::MAX`.
        catch_pc: u32,
        /// Finally entry, or `u32::MAX`.
        finally_pc: u32,
        /// First instruction after the try statement.
        end_pc: u32,
    },
    /// Normal completion of the try body.
    TryEnd,
    /// End of a `finally` block. Resume the pending completion.
    FinallyEnd,
    /// Snapshot enumerable string keys (ECMA-262 §14.7.5).
    ForIn {
        /// Iterator register.
        dst: u32,
        /// Object register.
        obj: u32,
    },
    /// Next `for-in` key, or jump to `done_pc`.
    ForInNext {
        /// Destination register.
        dst: u32,
        /// Iterator register.
        iter: u32,
        /// Instruction index when enumeration ends.
        done_pc: u32,
    },
    /// `GetIterator` (ECMA-262 §7.4.4).
    GetIterator {
        /// Iterator-record register.
        dst: u32,
        /// Captured `next` method — the record freezes it at creation exactly
        /// like the spec, so later redefinitions of the method are invisible
        /// to the loop (ECMA-262 §7.4.2 GetIterator step 4).
        next: u32,
        /// Iterable register.
        src: u32,
    },
    /// `IteratorStepValue`, or jump to `done_pc`.
    IterStep {
        /// Value register.
        dst: u32,
        /// Iterator-record register.
        iter: u32,
        /// The frozen `next` method captured by `GetIterator`.
        next: u32,
        /// Instruction index when the iterator is done.
        done_pc: u32,
    },
    /// `IteratorClose` when the iterator is not exhausted.
    IterClose {
        /// Iterator-record register.
        iter: u32,
    },
    /// Validates a `using` resource at acquisition and captures its dispose
    /// method (ECMA-262 §7.4.4 GetDisposeMethod): nullish values capture
    /// undefined, objects capture their @@dispose member — a missing or
    /// non-callable member throws TypeError immediately, as does any
    /// non-object non-nullish resource.
    UsingAcquire {
        /// Captured method destination register.
        dst: u32,
        /// Resource value register.
        src: u32,
    },
    /// Runs a captured dispose method against its resource at scope exit
    /// (ECMA-262 §7.4.6 Dispose): an undefined method register — the nullish
    /// resource case — is a no-op; otherwise the method is called with the
    /// resource as its `this` value and no arguments.
    Dispose {
        /// Captured method register.
        method: u32,
        /// Resource value register.
        value: u32,
    },
    /// `UsingAcquire` with the async hint (ECMA-262 §7.4.4): captures
    /// @@asyncDispose, falling back to @@dispose when it is absent.
    UsingAcquireAsync {
        /// Captured method destination register.
        dst: u32,
        /// Resource value register.
        src: u32,
    },
    /// `Dispose` for `await using` (ECMA-262 §7.4.6 with the async hint):
    /// calls the captured method and awaits its result before the disposal
    /// sequence continues.
    DisposeAsync {
        /// Captured method register.
        method: u32,
        /// Resource value register.
        value: u32,
        /// Scratch register pair base for the call result and await resume.
        scratch: u32,
    },
    /// `RequireObjectCoercible` (ECMA-262 §7.2.1): throw a TypeError when the
    /// register holds `null` or `undefined`; otherwise a no-op. Emitted at the
    /// head of object binding patterns — even empty ones coerce.
    RequireCoercible {
        /// Source register.
        src: u32,
    },
    /// `GetAsyncIterator` (ECMA-262 §7.4.2): acquire the asynchronous
    /// iterator, falling back to the synchronous iterator when no
    /// `Symbol.asyncIterator` method exists (async-from-sync stepping).
    GetAsyncIterator {
        /// Destination register.
        dst: u32,
        /// Iterable source register.
        src: u32,
    },
    /// `super(...args)` using the argument stack.
    SuperCall {
        /// Destination register (`this` after the call).
        dst: u32,
    },
    /// `super.prop`
    GetSuper {
        /// Destination register.
        dst: u32,
        /// Key register.
        key: u32,
    },
    /// `super.prop = value`
    SetSuper {
        /// Key register.
        key: u32,
        /// Source register.
        src: u32,
    },
    /// `super[key]` read with memoized conversion — the super base resolves
    /// BEFORE the key converts, and the conversion memoizes into `ck` so a
    /// compound write shares it (ECMA-262 §13.3.7.1 step ordering).
    GetSuperMemo {
        /// Destination register.
        dst: u32,
        /// Raw key register.
        key: u32,
        /// Converted-key output register shared with the write.
        ck: u32,
    },
    /// `super[key] = value` write with memoized conversion — same ordering
    /// contract as the read.
    SetSuperMemo {
        /// Raw key register.
        key: u32,
        /// Converted-key register shared with the read.
        ck: u32,
        /// Source register.
        src: u32,
    },
    /// `delete super.x` is always a ReferenceError — the key expression has
    /// already run its side effects by the time this emits, but conversion
    /// never happens because the super-reference check fires first
    /// (ECMA-262 §13.5.1.2 step 4.b).
    RaiseSuperDelete,
    /// Sloppy-mode assignment to a non-reference target — a call result,
    /// literal, or any value-shaped expression — throws a ReferenceError
    /// the moment the reference would be validated: after the target's own
    /// side effects, before the right-hand side runs (ECMA-262 §13.15.2
    /// with the IsValidSimpleAssignmentTarget static semantics).
    RaiseAssignTarget,
    /// Push a declarative environment.
    EnterEnv,
    /// Push a declarative environment that becomes the frame's variable
    /// environment — the second tier of a non-simple-parameter function
    /// (ECMA-262 §9.2.12 FunctionDeclarationInstantiation step 28).
    EnterVarEnv,
    /// Pop a declarative environment.
    LeaveEnv,
    /// Push a `with` environment (ECMA-262 §9.1.1.2).
    EnterWith {
        /// Object register.
        obj: u32,
    },
    /// Regular expression literal. A new object each evaluation (§22.2.3.2).
    RegExp {
        /// Destination register.
        dst: u32,
        /// Pattern constant (compilable text; lone surrogate units written as
        /// `\uXXXX`).
        pattern: u32,
        /// Flags constant.
        flags: u32,
        /// Exact UTF-16 pattern units constant when the literal contained an
        /// unpaired surrogate (ECMA-262 §22.2.6.13 `[[OriginalSource]]`).
        units: Option<u32>,
    },
    /// Object-rest destructuring. `keys` is a register holding an array of
    /// the already-evaluated exclusion keys, so computed properties exclude
    /// their runtime key values exactly.
    RestObj {
        /// Destination register.
        dst: u32,
        /// Source register.
        src: u32,
        /// Register holding the exclusion-key array.
        keys: u32,
    },
    /// `debugger`. The host records it and continues.
    Debugger,
    /// `await`: capture the current async frame as a promise reaction continuation.
    /// Execution resumes at the next instruction with `dst` holding the settlement value.
    Await {
        /// Destination register.
        dst: u32,
        /// Awaited value register.
        src: u32,
    },
    /// `import(specifier)` or `import.source(specifier)`.
    /// The result is a promise. `options == u32::MAX` means the options
    /// expression was absent.
    DynamicImport {
        /// Destination register.
        dst: u32,
        /// Specifier value register.
        src: u32,
        /// Options value register, or `u32::MAX` when the expression is absent.
        options: u32,
        /// `1` for `import.source`.
        source: u32,
    },
    /// `yield`: capture the generator frame into its generator object and unwind
    /// to the resumer. Execution resumes at the next instruction with `dst`
    /// holding the value passed to `next` (ECMA-262 §27.3.3).
    Yield {
        /// Destination register.
        dst: u32,
        /// Yielded value register.
        src: u32,
        /// `true` for `yield*` delegation.
        delegate: u32,
    },
    /// Generator-body boundary (ECMA-262 §27.3.1.1 `EvaluateGeneratorBody`).
    /// FunctionDeclarationInstantiation — parameter binding initialization,
    /// the arguments object, and declaration instantiation — executes eagerly
    /// at call time; this op fires when they complete, capturing the frame
    /// into the generator object in the suspended-start state. The body's
    /// first instruction only executes on the first `next`.
    GeneratorStart,
    /// Load the current frame's callee function object (ECMA-262 §9.2.4 —
    /// the immutable self-binding of a named function expression).
    Callee {
        /// Destination register.
        dst: u32,
    },
    /// Define a method as an own data property — writable and configurable,
    /// non-enumerable — using define semantics so it can replace the
    /// non-writable but configurable `name`/`length` inherited attributes of
    /// the class constructor object (ECMA-262 §15.7.10 DefineMethod, §28.x
    /// `CreateMethodProperty`-style non-enumerable installation).
    DefMethod {
        /// Object register.
        obj: u32,
        /// Key register.
        key: u32,
        /// Method function register.
        src: u32,
        /// Attributes: bit0 writable, bit1 enumerable, bit2 configurable.
        attrs: u32,
    },
    /// Run decorator extra initializers collected in an array.
    ///
    /// Spec: proposal-decorators `addInitializer` timing. Each element of `arr`
    /// must be callable; every entry runs with `this` from `this_reg` and no
    /// arguments. Return values are discarded; a throw aborts the sequence.
    RunInitializers {
        /// Register holding the initializer array.
        arr: u32,
        /// Register holding the `this` value for every initializer.
        this_reg: u32,
    },
}

impl Program {
    /// Encodes the program as a portable byte image.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"AEJSBC03");
        write_u32(&mut out, self.main);
        write_u32(&mut out, u32_len(self.constants.len()));
        for constant in &self.constants {
            match constant {
                Constant::Number(value) => {
                    out.push(1);
                    out.extend_from_slice(&value.to_bits().to_le_bytes());
                }
                Constant::String(text) => {
                    out.push(2);
                    write_str(&mut out, text);
                }
                Constant::BigInt(text) => {
                    out.push(3);
                    write_str(&mut out, text);
                }
                Constant::Wtf16(units) => {
                    out.push(4);
                    write_u32(&mut out, u32_len(units.len()));
                    for unit in units {
                        out.extend_from_slice(&unit.to_le_bytes());
                    }
                }
            }
        }
        // Private-name chains are deduplicated by allocation: functions
        // defined under one class body share one chain, and the image keeps
        // that sharing so a class with N private fields serializes its chain
        // once instead of once per field initializer.
        let mut chain_ids: HashMap<*const Vec<(String, String)>, u32> = HashMap::new();
        let mut chains: Vec<&Arc<Vec<(String, String)>>> = Vec::new();
        let mut func_chains = Vec::with_capacity(self.functions.len());
        for func in &self.functions {
            let key = Arc::as_ptr(&func.private_names);
            let id = *chain_ids.entry(key).or_insert_with(|| {
                chains.push(&func.private_names);
                u32_len(chains.len() - 1)
            });
            func_chains.push(id);
        }
        write_u32(&mut out, u32_len(chains.len()));
        for chain in &chains {
            write_u32(&mut out, u32_len(chain.len()));
            for (textual, compiled) in chain.iter() {
                write_str(&mut out, textual);
                write_str(&mut out, compiled);
            }
        }
        write_u32(&mut out, u32_len(self.functions.len()));
        for (func, chain_id) in self.functions.iter().zip(func_chains) {
            write_opt_str(&mut out, func.name.as_deref());
            write_opt_str(&mut out, func.source.as_deref().map(String::as_str));
            write_u32(&mut out, func.length);
            write_u32(&mut out, func.registers);
            out.push(u8::from(func.strict));
            out.push(u8::from(func.arrow));
            out.push(u8::from(func.is_async));
            out.push(u8::from(func.is_generator));
            out.push(u8::from(func.derived));
            out.push(u8::from(func.class_ctor));
            out.push(u8::from(func.construct));
            out.push(u8::from(func.script));
            out.push(u8::from(func.no_arguments));
            out.push(u8::from(func.new_target));
            out.push(u8::from(func.non_simple_params));
            write_u32(&mut out, chain_id);
            write_u32(&mut out, u32_len(func.mapped_params.len()));
            for name in &func.mapped_params {
                write_str(&mut out, name);
            }
            write_u32(&mut out, u32_len(func.field_inits.len()));
            for id in &func.field_inits {
                write_u32(&mut out, *id);
            }
            let words = encode_ops(&func.ops);
            write_u32(&mut out, u32_len(words.len()));
            for word in words {
                write_u32(&mut out, word);
            }
        }
        out
    }

    /// Decodes an image produced by [`Program::to_bytes`].
    ///
    /// # Errors
    /// Returns [`DecodeError`] when the image is truncated or tagged incorrectly.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        // `AEJSBC01` predates per-function source text; its images decode with
        // no `[[SourceText]]` at all, which is exactly how they behaved.
        // `AEJSBC03` adds the deduplicated private-name chain table; older
        // images carry the chain inline in every function.
        let (with_source, with_chain_table) = match bytes.get(..8) {
            Some(b"AEJSBC03") => (true, true),
            Some(b"AEJSBC02") => (true, false),
            Some(b"AEJSBC01") => (false, false),
            _ => {
                return Err(DecodeError {
                    message: "bad bytecode magic".to_owned(),
                });
            }
        };
        let mut i = 8;
        let main = read_u32(bytes, &mut i)?;
        let const_len = read_u32(bytes, &mut i)?;
        let mut constants = Vec::new();
        for _ in 0..const_len {
            let tag = read_u8(bytes, &mut i)?;
            match tag {
                1 => {
                    let bits = read_u64(bytes, &mut i)?;
                    constants.push(Constant::Number(f64::from_bits(bits)));
                }
                2 => constants.push(Constant::String(read_str(bytes, &mut i)?)),
                3 => constants.push(Constant::BigInt(read_str(bytes, &mut i)?)),
                4 => {
                    let len = read_u32(bytes, &mut i)?;
                    let len = usize::try_from(len).map_err(|_| DecodeError {
                        message: "constant length overflows".to_owned(),
                    })?;
                    // A hostile image can name billions of UTF-16 units in four
                    // bytes; preallocate only for units the remaining input could
                    // actually supply.
                    let capacity = len.min(bytes.len().saturating_sub(i) / 2);
                    let mut units = Vec::with_capacity(capacity);
                    for _ in 0..len {
                        let lo = read_u8(bytes, &mut i)?;
                        let hi = read_u8(bytes, &mut i)?;
                        units.push(u16::from_le_bytes([lo, hi]));
                    }
                    constants.push(Constant::Wtf16(units));
                }
                _ => {
                    return Err(DecodeError {
                        message: "bad constant tag".to_owned(),
                    });
                }
            }
        }
        let mut chain_table: Vec<Arc<Vec<(String, String)>>> = Vec::new();
        if with_chain_table {
            let chain_count = read_u32(bytes, &mut i)?;
            for _ in 0..chain_count {
                let len = read_u32(bytes, &mut i)?;
                let mut chain = Vec::new();
                for _ in 0..len {
                    let textual = read_str(bytes, &mut i)?;
                    let compiled = read_str(bytes, &mut i)?;
                    chain.push((textual, compiled));
                }
                chain_table.push(Arc::new(chain));
            }
        }
        let func_len = read_u32(bytes, &mut i)?;
        let mut functions = Vec::new();
        for _ in 0..func_len {
            let name = read_opt_str(bytes, &mut i)?;
            let source = if with_source {
                read_opt_str(bytes, &mut i)?.map(SourceText::new)
            } else {
                None
            };
            let length = read_u32(bytes, &mut i)?;
            let registers = read_u32(bytes, &mut i)?;
            let strict = read_u8(bytes, &mut i)? == 1;
            let arrow = read_u8(bytes, &mut i)? == 1;
            let is_async = read_u8(bytes, &mut i)? == 1;
            let is_generator = read_u8(bytes, &mut i)? == 1;
            let derived = read_u8(bytes, &mut i)? == 1;
            let class_ctor = read_u8(bytes, &mut i)? == 1;
            let construct = read_u8(bytes, &mut i)? == 1;
            let script = read_u8(bytes, &mut i)? == 1;
            let no_arguments = read_u8(bytes, &mut i)? == 1;
            let new_target = read_u8(bytes, &mut i)? == 1;
            let non_simple_params = read_u8(bytes, &mut i)? == 1;
            let private_names = if with_chain_table {
                let id = read_u32(bytes, &mut i)?;
                Arc::clone(
                    chain_table
                        .get(usize::try_from(id).unwrap_or(usize::MAX))
                        .ok_or_else(|| DecodeError {
                            message: "bad private chain index".to_owned(),
                        })?,
                )
            } else {
                let private_len = read_u32(bytes, &mut i)?;
                let mut private_names = Vec::new();
                for _ in 0..private_len {
                    let textual = read_str(bytes, &mut i)?;
                    let compiled = read_str(bytes, &mut i)?;
                    private_names.push((textual, compiled));
                }
                Arc::new(private_names)
            };
            let mapped_len = read_u32(bytes, &mut i)?;
            let mut mapped_params = Vec::new();
            for _ in 0..mapped_len {
                mapped_params.push(read_str(bytes, &mut i)?);
            }
            let init_len = read_u32(bytes, &mut i)?;
            let mut field_inits = Vec::new();
            for _ in 0..init_len {
                field_inits.push(read_u32(bytes, &mut i)?);
            }
            let word_len = read_u32(bytes, &mut i)?;
            let mut words = Vec::new();
            for _ in 0..word_len {
                words.push(read_u32(bytes, &mut i)?);
            }
            functions.push(ByteFunc {
                name,
                length,
                ops: decode_ops(&words)?,
                registers,
                strict,
                arrow,
                new_target,
                is_async,
                is_generator,
                derived,
                class_ctor,
                construct,
                script,
                field_inits,
                no_arguments,
                private_names,
                mapped_params,
                non_simple_params,
                source,
            });
        }
        if i != bytes.len() {
            return Err(DecodeError {
                message: "trailing bytecode bytes".to_owned(),
            });
        }
        Ok(Self {
            constants,
            functions,
            main,
        })
    }
}

fn u32_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_str(out: &mut Vec<u8>, text: &str) {
    write_u32(out, u32_len(text.len()));
    out.extend_from_slice(text.as_bytes());
}

fn write_opt_str(out: &mut Vec<u8>, text: Option<&str>) {
    match text {
        Some(text) => {
            out.push(1);
            write_str(out, text);
        }
        None => out.push(0),
    }
}

fn read_u8(bytes: &[u8], i: &mut usize) -> Result<u8, DecodeError> {
    let value = bytes.get(*i).copied().ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    *i += 1;
    Ok(value)
}

fn read_u32(bytes: &[u8], i: &mut usize) -> Result<u32, DecodeError> {
    let end = i.checked_add(4).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    let slice = bytes.get(*i..end).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    let mut buf = [0; 4];
    buf.copy_from_slice(slice);
    *i = end;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(bytes: &[u8], i: &mut usize) -> Result<u64, DecodeError> {
    let end = i.checked_add(8).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    let slice = bytes.get(*i..end).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    let mut buf = [0; 8];
    buf.copy_from_slice(slice);
    *i = end;
    Ok(u64::from_le_bytes(buf))
}

fn read_str(bytes: &[u8], i: &mut usize) -> Result<String, DecodeError> {
    let len = read_u32(bytes, i)?;
    let len = usize::try_from(len).map_err(|_| DecodeError {
        message: "string length overflows".to_owned(),
    })?;
    let end = i.checked_add(len).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    let slice = bytes.get(*i..end).ok_or_else(|| DecodeError {
        message: "truncated bytecode".to_owned(),
    })?;
    *i = end;
    String::from_utf8(slice.to_vec()).map_err(|_| DecodeError {
        message: "constant is not utf-8".to_owned(),
    })
}

fn read_opt_str(bytes: &[u8], i: &mut usize) -> Result<Option<String>, DecodeError> {
    match read_u8(bytes, i)? {
        0 => Ok(None),
        1 => Ok(Some(read_str(bytes, i)?)),
        _ => Err(DecodeError {
            message: "bad optional string tag".to_owned(),
        }),
    }
}

/// Encodes instructions as `u32` words.
#[must_use]
pub(crate) fn encode_ops(ops: &[Op]) -> Vec<u32> {
    let mut words = Vec::new();
    for op in ops {
        encode_one(&mut words, op);
    }
    words
}

/// Decodes words produced by [`encode_ops`].
///
/// # Errors
/// Returns [`DecodeError`] for a truncated or unknown instruction.
pub(crate) fn decode_ops(words: &[u32]) -> Result<Vec<Op>, DecodeError> {
    let mut i = 0;
    let mut ops = Vec::new();
    while i < words.len() {
        ops.push(decode_one(words, &mut i)?);
    }
    Ok(ops)
}

fn take(words: &[u32], i: &mut usize) -> Result<u32, DecodeError> {
    let value = words.get(*i).copied().ok_or_else(|| DecodeError {
        message: "truncated instruction".to_owned(),
    })?;
    *i += 1;
    Ok(value)
}

fn take_u8(words: &[u32], i: &mut usize) -> Result<u8, DecodeError> {
    let value = take(words, i)?;
    u8::try_from(value).map_err(|_| DecodeError {
        message: "operand does not fit in u8".to_owned(),
    })
}

fn take_bool(words: &[u32], i: &mut usize) -> Result<bool, DecodeError> {
    match take(words, i)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError {
            message: "bad boolean operand".to_owned(),
        }),
    }
}

fn push3(words: &mut Vec<u32>, tag: u32, a: u32, b: u32) {
    words.push(tag);
    words.push(a);
    words.push(b);
}

fn encode_one(words: &mut Vec<u32>, op: &Op) {
    match *op {
        Op::Nop => words.push(0),
        Op::LoadConst { dst, idx } => push3(words, 1, dst, idx),
        Op::LoadUndef { dst } => push3(words, 2, dst, 0),
        Op::FreshPrivate { dst } => push3(words, 88, dst, 0),
        Op::LoadNull { dst } => push3(words, 3, dst, 0),
        Op::LoadBool { dst, value } => push3(words, 4, dst, u32::from(value)),
        Op::LoadThis { dst } => push3(words, 5, dst, 0),
        Op::LoadNewTarget { dst } => push3(words, 6, dst, 0),
        Op::LoadImportMeta { dst } => push3(words, 91, dst, 0),
        Op::LoadArg { dst, index } => push3(words, 7, dst, index),
        Op::ArgsRest { dst, skip } => push3(words, 8, dst, skip),
        Op::MakeArguments { dst } => push3(words, 83, dst, 0),
        Op::LoadException { dst } => push3(words, 9, dst, 0),
        Op::LoadCompletion { dst } => push3(words, 10, dst, 0),
        Op::SetCompletion { src } => push3(words, 11, src, 0),
        Op::Move { dst, src } => push3(words, 12, dst, src),
        Op::GetName { dst, name } => push3(words, 13, dst, name),
        Op::SetName { name, src } => push3(words, 14, name, src),
        Op::SetVarName { name, src } => push3(words, 68, name, src),
        Op::ResolveNameRef { dst, name } => push3(words, 69, dst, name),
        Op::GetNameRef { dst, name, ref_obj } => words.extend([70, dst, name, ref_obj]),
        Op::TemplateObject { dst, base, count } => words.extend([74, dst, base, count]),
        Op::ClassHeritage { dst, super_reg } => words.extend([75, dst, super_reg]),
        Op::CheckStaticKey { key } => words.extend([76, key, 0]),
        Op::SetNameRef { name, ref_obj, src } => words.extend([71, name, ref_obj, src]),
        Op::ToPropKey { dst, src } => push3(words, 72, dst, src),
        Op::GetPropMemo { dst, obj, key, ck } => words.extend([73, dst, obj, key, ck]),
        Op::TypeofName { dst, name } => push3(words, 15, dst, name),
        Op::DeleteName { dst, name } => push3(words, 16, dst, name),
        Op::Declare { name, kind } => push3(words, 17, name, u32::from(kind)),
        Op::InitName { name, src } => push3(words, 18, name, src),
        Op::Bin {
            dst,
            op,
            left,
            right,
        } => {
            words.extend([19, dst, u32::from(op), left, right]);
        }
        Op::Un { dst, op, src } => words.extend([20, dst, u32::from(op), src]),
        Op::Jump { pc } => push3(words, 21, pc, 0),
        Op::JumpIf { pc, src, when } => words.extend([22, pc, src, u32::from(when)]),
        Op::Unwind { depth, pc } => push3(words, 23, depth, pc),
        Op::Object { dst } => push3(words, 24, dst, 0),
        Op::Array { dst } => push3(words, 25, dst, 0),
        Op::SetProto { obj, proto } => push3(words, 26, obj, proto),
        Op::GetProp { dst, obj, key } => words.extend([27, dst, obj, key]),
        Op::SetProp { obj, key, src } => words.extend([28, obj, key, src]),
        Op::DelProp { dst, obj, key } => words.extend([29, dst, obj, key]),
        Op::ArrayElem { arr, src } => push3(words, 30, arr, src),
        Op::ArrayHole { arr } => push3(words, 31, arr, 0),
        Op::SpreadArr { arr, src } => push3(words, 32, arr, src),
        Op::SpreadObj { obj, src } => push3(words, 33, obj, src),
        Op::Arg { src } => push3(words, 34, src, 0),
        Op::SpreadArg { src } => push3(words, 35, src, 0),
        Op::SpreadDirect { src } => push3(words, 82, src, 0),
        Op::ArgMark => words.push(36),
        Op::CallName { dst, name } => push3(words, 89, dst, name),
        Op::Call {
            dst,
            callee,
            this_reg,
            mode,
        } => {
            words.extend([37, dst, callee, this_reg, u32::from(mode)]);
        }
        Op::Return { src } => push3(words, 38, src, 0),
        Op::Throw { src } => push3(words, 39, src, 0),
        Op::Closure { dst, func } => push3(words, 40, dst, func),
        Op::SetHome { func, home } => push3(words, 41, func, home),
        Op::DefGetter {
            obj,
            key,
            src,
            enumerable,
        } => words.extend([42, obj, key, src, enumerable]),
        Op::DefSetter {
            obj,
            key,
            src,
            enumerable,
        } => words.extend([43, obj, key, src, enumerable]),
        Op::Try {
            catch_pc,
            finally_pc,
            end_pc,
        } => {
            words.extend([44, catch_pc, finally_pc, end_pc]);
        }
        Op::TryEnd => words.push(45),
        Op::FinallyEnd => words.push(46),
        Op::ForIn { dst, obj } => push3(words, 47, dst, obj),
        Op::ForInNext { dst, iter, done_pc } => words.extend([48, dst, iter, done_pc]),
        Op::GetIterator { dst, next, src } => words.extend([49, dst, next, src]),
        Op::IterStep {
            dst,
            iter,
            next,
            done_pc,
        } => words.extend([50, dst, iter, next, done_pc]),
        Op::IterClose { iter } => push3(words, 51, iter, 0),
        Op::UsingAcquire { dst, src } => push3(words, 77, dst, src),
        Op::Dispose { method, value } => push3(words, 78, method, value),
        Op::UsingAcquireAsync { dst, src } => push3(words, 79, dst, src),
        Op::DisposeAsync {
            method,
            value,
            scratch,
        } => words.extend([80, method, value, scratch]),
        Op::RequireCoercible { src } => push3(words, 66, src, 0),
        Op::GetAsyncIterator { dst, src } => push3(words, 67, dst, src),
        Op::SuperCall { dst } => push3(words, 52, dst, 0),
        Op::GetSuper { dst, key } => push3(words, 53, dst, key),
        Op::SetSuper { key, src } => push3(words, 54, key, src),
        Op::GetSuperMemo { dst, key, ck } => words.extend([84, dst, key, ck]),
        Op::SetSuperMemo { key, ck, src } => words.extend([85, key, ck, src]),
        Op::RaiseSuperDelete => words.push(86),
        Op::RaiseAssignTarget => words.push(87),
        Op::EnterEnv => words.push(55),
        Op::LeaveEnv => words.push(56),
        Op::EnterVarEnv => words.push(81),
        Op::EnterWith { obj } => push3(words, 57, obj, 0),
        Op::RegExp {
            dst,
            pattern,
            flags,
            units,
        } => words.extend([58, dst, pattern, flags, units.unwrap_or(u32::MAX)]),
        Op::RestObj { dst, src, keys } => words.extend([59, dst, src, keys]),
        Op::Debugger => words.push(60),
        Op::Await { dst, src } => push3(words, 61, dst, src),
        Op::DynamicImport {
            dst,
            src,
            options,
            source,
        } => words.extend([90, dst, src, options, source]),
        Op::Yield { dst, src, delegate } => words.extend([62, dst, src, delegate]),
        Op::GeneratorStart => words.push(63),
        Op::Callee { dst } => {
            words.push(64);
            words.push(dst);
        }
        Op::DefMethod {
            obj,
            key,
            src,
            attrs,
        } => words.extend([65, obj, key, src, attrs]),
        Op::RunInitializers { arr, this_reg } => words.extend([92, arr, this_reg]),
    }
}

fn decode_one(words: &[u32], i: &mut usize) -> Result<Op, DecodeError> {
    let tag = take(words, i)?;
    Ok(match tag {
        0 => Op::Nop,
        1 => Op::LoadConst {
            dst: take(words, i)?,
            idx: take(words, i)?,
        },
        2 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadUndef { dst }
        }
        3 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadNull { dst }
        }
        4 => Op::LoadBool {
            dst: take(words, i)?,
            value: take_bool(words, i)?,
        },
        5 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadThis { dst }
        }
        6 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadNewTarget { dst }
        }
        7 => Op::LoadArg {
            dst: take(words, i)?,
            index: take(words, i)?,
        },
        8 => Op::ArgsRest {
            dst: take(words, i)?,
            skip: take(words, i)?,
        },
        83 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::MakeArguments { dst }
        }
        9 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadException { dst }
        }
        10 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::LoadCompletion { dst }
        }
        11 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::SetCompletion { src }
        }
        12 => Op::Move {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        13 => Op::GetName {
            dst: take(words, i)?,
            name: take(words, i)?,
        },
        14 => Op::SetName {
            name: take(words, i)?,
            src: take(words, i)?,
        },
        68 => Op::SetVarName {
            name: take(words, i)?,
            src: take(words, i)?,
        },
        72 => Op::ToPropKey {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        73 => Op::GetPropMemo {
            dst: take(words, i)?,
            obj: take(words, i)?,
            key: take(words, i)?,
            ck: take(words, i)?,
        },
        74 => Op::TemplateObject {
            dst: take(words, i)?,
            base: take(words, i)?,
            count: take(words, i)?,
        },
        75 => Op::ClassHeritage {
            dst: take(words, i)?,
            super_reg: take(words, i)?,
        },
        76 => Op::CheckStaticKey {
            key: {
                let key = take(words, i)?;
                let _pad = take(words, i)?;
                key
            },
        },
        69 => Op::ResolveNameRef {
            dst: take(words, i)?,
            name: take(words, i)?,
        },
        70 => Op::GetNameRef {
            dst: take(words, i)?,
            name: take(words, i)?,
            ref_obj: take(words, i)?,
        },
        71 => Op::SetNameRef {
            name: take(words, i)?,
            ref_obj: take(words, i)?,
            src: take(words, i)?,
        },
        15 => Op::TypeofName {
            dst: take(words, i)?,
            name: take(words, i)?,
        },
        16 => Op::DeleteName {
            dst: take(words, i)?,
            name: take(words, i)?,
        },
        17 => Op::Declare {
            name: take(words, i)?,
            kind: take_u8(words, i)?,
        },
        18 => Op::InitName {
            name: take(words, i)?,
            src: take(words, i)?,
        },
        19 => Op::Bin {
            dst: take(words, i)?,
            op: take_u8(words, i)?,
            left: take(words, i)?,
            right: take(words, i)?,
        },
        20 => Op::Un {
            dst: take(words, i)?,
            op: take_u8(words, i)?,
            src: take(words, i)?,
        },
        21 => {
            let pc = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Jump { pc }
        }
        22 => Op::JumpIf {
            pc: take(words, i)?,
            src: take(words, i)?,
            when: take_u8(words, i)?,
        },
        23 => Op::Unwind {
            depth: take(words, i)?,
            pc: take(words, i)?,
        },
        24 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Object { dst }
        }
        25 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Array { dst }
        }
        26 => Op::SetProto {
            obj: take(words, i)?,
            proto: take(words, i)?,
        },
        27 => Op::GetProp {
            dst: take(words, i)?,
            obj: take(words, i)?,
            key: take(words, i)?,
        },
        28 => Op::SetProp {
            obj: take(words, i)?,
            key: take(words, i)?,
            src: take(words, i)?,
        },
        29 => Op::DelProp {
            dst: take(words, i)?,
            obj: take(words, i)?,
            key: take(words, i)?,
        },
        30 => Op::ArrayElem {
            arr: take(words, i)?,
            src: take(words, i)?,
        },
        31 => {
            let arr = take(words, i)?;
            let _pad = take(words, i)?;
            Op::ArrayHole { arr }
        }
        32 => Op::SpreadArr {
            arr: take(words, i)?,
            src: take(words, i)?,
        },
        33 => Op::SpreadObj {
            obj: take(words, i)?,
            src: take(words, i)?,
        },
        34 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Arg { src }
        }
        35 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::SpreadArg { src }
        }
        82 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::SpreadDirect { src }
        }
        36 => Op::ArgMark,
        89 => {
            let dst = take(words, i)?;
            let name = take(words, i)?;
            Op::CallName { dst, name }
        }
        37 => Op::Call {
            dst: take(words, i)?,
            callee: take(words, i)?,
            this_reg: take(words, i)?,
            mode: take_u8(words, i)?,
        },
        38 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Return { src }
        }
        39 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::Throw { src }
        }
        40 => Op::Closure {
            dst: take(words, i)?,
            func: take(words, i)?,
        },
        41 => Op::SetHome {
            func: take(words, i)?,
            home: take(words, i)?,
        },
        42 => Op::DefGetter {
            obj: take(words, i)?,
            key: take(words, i)?,
            src: take(words, i)?,
            enumerable: take(words, i)?,
        },
        43 => Op::DefSetter {
            obj: take(words, i)?,
            key: take(words, i)?,
            src: take(words, i)?,
            enumerable: take(words, i)?,
        },
        44 => Op::Try {
            catch_pc: take(words, i)?,
            finally_pc: take(words, i)?,
            end_pc: take(words, i)?,
        },
        45 => Op::TryEnd,
        46 => Op::FinallyEnd,
        47 => Op::ForIn {
            dst: take(words, i)?,
            obj: take(words, i)?,
        },
        48 => Op::ForInNext {
            dst: take(words, i)?,
            iter: take(words, i)?,
            done_pc: take(words, i)?,
        },
        49 => Op::GetIterator {
            dst: take(words, i)?,
            next: take(words, i)?,
            src: take(words, i)?,
        },
        50 => Op::IterStep {
            dst: take(words, i)?,
            iter: take(words, i)?,
            next: take(words, i)?,
            done_pc: take(words, i)?,
        },
        51 => {
            let iter = take(words, i)?;
            let _pad = take(words, i)?;
            Op::IterClose { iter }
        }
        52 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::SuperCall { dst }
        }
        53 => Op::GetSuper {
            dst: take(words, i)?,
            key: take(words, i)?,
        },
        54 => Op::SetSuper {
            key: take(words, i)?,
            src: take(words, i)?,
        },
        84 => Op::GetSuperMemo {
            dst: take(words, i)?,
            key: take(words, i)?,
            ck: take(words, i)?,
        },
        85 => Op::SetSuperMemo {
            key: take(words, i)?,
            ck: take(words, i)?,
            src: take(words, i)?,
        },
        86 => Op::RaiseSuperDelete,
        87 => Op::RaiseAssignTarget,
        55 => Op::EnterEnv,
        56 => Op::LeaveEnv,
        81 => Op::EnterVarEnv,
        57 => {
            let obj = take(words, i)?;
            let _pad = take(words, i)?;
            Op::EnterWith { obj }
        }
        58 => Op::RegExp {
            dst: take(words, i)?,
            pattern: take(words, i)?,
            flags: take(words, i)?,
            units: match take(words, i)? {
                u32::MAX => None,
                units => Some(units),
            },
        },
        59 => Op::RestObj {
            dst: take(words, i)?,
            src: take(words, i)?,
            keys: take(words, i)?,
        },
        60 => Op::Debugger,
        61 => Op::Await {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        91 => Op::LoadImportMeta {
            dst: take(words, i)?,
        },
        90 => Op::DynamicImport {
            dst: take(words, i)?,
            src: take(words, i)?,
            options: take(words, i)?,
            source: take(words, i)?,
        },
        62 => Op::Yield {
            dst: take(words, i)?,
            src: take(words, i)?,
            delegate: take(words, i)?,
        },
        63 => Op::GeneratorStart,
        64 => Op::Callee {
            dst: take(words, i)?,
        },
        65 => Op::DefMethod {
            obj: take(words, i)?,
            key: take(words, i)?,
            src: take(words, i)?,
            attrs: take(words, i)?,
        },
        66 => {
            let src = take(words, i)?;
            let _pad = take(words, i)?;
            Op::RequireCoercible { src }
        }
        67 => Op::GetAsyncIterator {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        77 => Op::UsingAcquire {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        78 => Op::Dispose {
            method: take(words, i)?,
            value: take(words, i)?,
        },
        79 => Op::UsingAcquireAsync {
            dst: take(words, i)?,
            src: take(words, i)?,
        },
        80 => Op::DisposeAsync {
            method: take(words, i)?,
            value: take(words, i)?,
            scratch: take(words, i)?,
        },
        88 => {
            let dst = take(words, i)?;
            let _pad = take(words, i)?;
            Op::FreshPrivate { dst }
        }
        92 => Op::RunInitializers {
            arr: take(words, i)?,
            this_reg: take(words, i)?,
        },
        _ => {
            return Err(DecodeError {
                message: "unknown opcode".to_owned(),
            });
        }
    })
}

/// Adds `const_base` to constant indices and `func_base` to function indices.
///
/// # Errors
/// Returns [`DecodeError`] when an index would overflow `u32`.
pub fn rebase(func: &mut ByteFunc, const_base: u32, func_base: u32) -> Result<(), DecodeError> {
    for id in &mut func.field_inits {
        *id = id.checked_add(func_base).ok_or_else(|| DecodeError {
            message: "function index overflow".to_owned(),
        })?;
    }
    for op in &mut func.ops {
        rebase_op(op, const_base, func_base)?;
    }
    Ok(())
}

fn add(value: u32, base: u32, what: &str) -> Result<u32, DecodeError> {
    value.checked_add(base).ok_or_else(|| DecodeError {
        message: format!("{what} index overflow"),
    })
}

fn rebase_op(op: &mut Op, const_base: u32, func_base: u32) -> Result<(), DecodeError> {
    match op {
        Op::LoadConst { idx, .. } => *idx = add(*idx, const_base, "constant")?,
        Op::GetName { name, .. }
        | Op::SetName { name, .. }
        | Op::ResolveNameRef { name, .. }
        | Op::GetNameRef { name, .. }
        | Op::SetNameRef { name, .. }
        | Op::TypeofName { name, .. }
        | Op::DeleteName { name, .. }
        | Op::Declare { name, .. }
        | Op::SetVarName { name, .. }
        | Op::InitName { name, .. }
        | Op::CallName { name, .. } => *name = add(*name, const_base, "constant")?,
        Op::TemplateObject { base, .. } => *base = add(*base, const_base, "constant")?,
        Op::Closure { func, .. } => *func = add(*func, func_base, "function")?,
        Op::RegExp {
            pattern,
            flags,
            units,
            ..
        } => {
            *pattern = add(*pattern, const_base, "constant")?;
            *flags = add(*flags, const_base, "constant")?;
            if let Some(units) = units {
                *units = add(*units, const_base, "constant")?;
            }
        }
        _ => {}
    }
    Ok(())
}
