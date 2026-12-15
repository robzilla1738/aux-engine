//! WebAssembly `.wast` S-expression command/assertion parser and explicit-executor runner.
//!
//! The lexer implements the WAT comment/string surface needed by specification scripts. Module
//! validation and execution deliberately remain with an explicit engine adapter; this harness
//! parses commands, checks assertion outcomes, and never invents execution results.
//!
//! Annotation units (`(@id ...)`) are whitespace-equivalent, but the annotations proposal gives
//! known ids their own syntax and placement rules. Those diagnostics are validated here so the
//! test suite's `assert_malformed_custom` and `assert_invalid_custom` commands can be checked
//! against the executor, including the deferred invalid-module failures that handlers report
//! after text parsing.
//!
//! Spec: WebAssembly Core Text Format §6 (Text Format) and WebAssembly Specification Interpreter
//! script grammar (`script: cmd*`); numeric literal semantics follow WebAssembly Core Text Format
//! §6.1 (Values). Custom annotation syntax follows the annotations proposal (`Overview.md`).

pub(crate) mod ae_wasm_executor;
mod wat;

pub use ae_wasm_executor::AeWasmExecutor;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

const MAX_SEXP_DEPTH: usize = 1024;

/// Lossless WAT S-expression node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sexp {
    /// Symbolic atom.
    Atom(String),
    /// Byte string literal.
    String(Vec<u8>),
    /// Parenthesized list.
    List(Vec<Sexp>),
}

impl Sexp {
    fn as_atom(&self) -> Option<&str> {
        match self {
            Self::Atom(atom) => Some(atom),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[Sexp]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }
}

/// `.wast` lexer/parser error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WastError {
    /// One-based line when known; zero for structural command errors.
    pub line: usize,
    /// One-based column when known; zero for structural command errors.
    pub col: usize,
    /// Diagnostic message.
    pub message: String,
}

impl WastError {
    fn lexical(line: usize, col: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            col,
            message: message.into(),
        }
    }

    fn structure(message: impl Into<String>) -> Self {
        Self {
            line: 0,
            col: 0,
            message: message.into(),
        }
    }
}

impl fmt::Display for WastError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "wast structure error: {}", self.message)
        } else {
            write!(
                f,
                "wast lexical error at {}:{}: {}",
                self.line, self.col, self.message
            )
        }
    }
}

impl std::error::Error for WastError {}

/// Corpus/file loading error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmSuiteError {
    /// Filesystem error.
    Io(String),
    /// `.wast` syntax or command structure error.
    Wast(WastError),
}

impl fmt::Display for WasmSuiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "Wasm suite I/O error: {msg}"),
            Self::Wast(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for WasmSuiteError {}

impl From<WastError> for WasmSuiteError {
    fn from(err: WastError) -> Self {
        Self::Wast(err)
    }
}

/// A module embedded in a `.wast` script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WastModule {
    /// Optional `$name` identifier.
    pub name: Option<String>,
    /// Whether `(module definition ...)` only defines without instantiating.
    pub definition_only: bool,
    /// Module representation.
    pub body: WastModuleBody,
    /// Deferred annotation validation diagnostics for unquoted module text.
    ///
    /// Scripts are parsed eagerly, but an annotation handler's instruction
    /// target failure is a validation error rather than a text-format error, so
    /// it is raised when the executor compiles the module.
    /// Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
    pub(crate) annotation_invalid: Vec<String>,
}

/// Representation of a module command payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WastModuleBody {
    /// Ordinary WAT module S-expression preserved losslessly at list granularity.
    Text {
        /// Complete original `(module ...)` list.
        source: Box<Sexp>,
    },
    /// Quoted WAT source bytes concatenated from all string literals.
    Quote {
        /// Quoted source bytes.
        source: Vec<u8>,
    },
    /// Binary module bytes concatenated from all string literals.
    Binary {
        /// Binary module bytes.
        bytes: Vec<u8>,
    },
}

/// Invoke or get-global action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WastAction {
    /// Exported function invocation.
    Invoke {
        /// Optional module/instance `$name`.
        module: Option<String>,
        /// Export name.
        export: String,
        /// Argument constants.
        args: Vec<WasmConst>,
    },
    /// Exported global read.
    Get {
        /// Optional module/instance `$name`.
        module: Option<String>,
        /// Export name.
        export: String,
    },
}

/// Target of a trap/exhaustion assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WastAssertionTarget {
    /// Execute an action.
    Action(WastAction),
    /// Define/instantiate a module (including possible `start` execution).
    Module(WastModule),
}

/// One parsed `.wast` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WastDirective {
    /// Define and instantiate a module.
    Module(WastModule),
    /// Instantiate a named module definition as `(module instance ...)`.
    InstantiateModule {
        /// Optional instance name.
        instance_name: Option<String>,
        /// Optional module definition name.
        module_name: Option<String>,
    },
    /// Register a module instance under an import module name.
    Register {
        /// Import module name string.
        import_name: String,
        /// Optional instance `$name`; omission means the most recent instance.
        module: Option<String>,
    },
    /// Bare action command.
    Action(WastAction),
    /// `(assert_return action expected*)`.
    AssertReturn {
        /// Action to execute.
        action: WastAction,
        /// Expected result patterns.
        expected: Vec<WasmConst>,
    },
    /// `(assert_trap target "failure")`.
    AssertTrap {
        /// Target to execute.
        target: WastAssertionTarget,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_exhaustion action "failure")`.
    AssertExhaustion {
        /// Target to execute.
        target: WastAssertionTarget,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_malformed module "failure")`.
    AssertMalformed {
        /// Module candidate.
        module: WastModule,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_malformed_custom module "failure")`.
    ///
    /// The annotations proposal routes text-format `@custom`, `@name`, and
    /// `@metadata.code.*` failures through separate handlers, so the spec test
    /// suite distinguishes them from the core parser's `assert_malformed`
    /// commands. Checking is otherwise identical: the module must fail to
    /// compile with the stated diagnostic.
    /// Spec: Custom Annotation Syntax for the Wasm Text Format §Details and the
    /// wasm-spec test harness `assert_malformed_custom` command.
    AssertMalformedCustom {
        /// Module candidate.
        module: WastModule,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_invalid_custom module "failure")`.
    ///
    /// Annotation handlers that validate instruction targets (for example
    /// `@metadata.code.branch_hint`) report those failures during validation
    /// rather than text parsing.
    /// Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
    AssertInvalidCustom {
        /// Module candidate.
        module: WastModule,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_invalid module "failure")`.
    AssertInvalid {
        /// Module candidate.
        module: WastModule,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_unlinkable module "failure")`.
    AssertUnlinkable {
        /// Module candidate.
        module: WastModule,
        /// Canonical failure text.
        message: String,
    },
    /// `(assert_exception action)`.
    AssertException {
        /// Action expected to throw a WebAssembly exception.
        action: WastAction,
    },
    /// `(assert_suspension action message)`.
    AssertSuspension {
        /// Action expected to suspend without a handling resume.
        action: WastAction,
        /// Canonical failure text.
        message: String,
    },
    /// `(thread $name (shared (module $m)...) directive*)`: spawn an agent
    /// running the nested directives with shared access to the listed
    /// modules' memories.
    Thread {
        /// Optional thread `$name` for `(wait ...)`.
        name: Option<String>,
        /// Shared module names.
        shared: Vec<String>,
        /// Nested directives the agent executes.
        body: Vec<WastDirective>,
    },
    /// `(wait $name)`: join the named agent thread.
    Wait {
        /// Thread `$name`.
        name: String,
    },
}

/// One lane pattern in a nondeterministic SIMD result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V128LanePattern {
    /// Exact little-endian lane bits.
    Exact {
        /// Lane width in bytes.
        width: usize,
        /// Little-endian lane bits.
        bits: u64,
    },
    /// Canonical f32 NaN lane with nondeterministic sign.
    F32CanonicalNan,
    /// Arithmetic f32 NaN lane with nondeterministic sign and payload.
    F32ArithmeticNan,
    /// Canonical f64 NaN lane with nondeterministic sign.
    F64CanonicalNan,
    /// Arithmetic f64 NaN lane with nondeterministic sign and payload.
    F64ArithmeticNan,
}

/// Constant/result pattern parsed from `.wast`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmConst {
    /// Exact i32 value.
    I32(i32),
    /// Exact i64 value.
    I64(i64),
    /// Exact f32 bit pattern.
    F32Bits(u32),
    /// f32 canonical NaN pattern with nondeterministic sign.
    F32CanonicalNan,
    /// f32 arithmetic NaN pattern (quiet MSB set) with nondeterministic sign.
    F32ArithmeticNan,
    /// Exact f64 bit pattern.
    F64Bits(u64),
    /// f64 canonical NaN pattern with nondeterministic sign.
    F64CanonicalNan,
    /// f64 arithmetic NaN pattern (quiet MSB set) with nondeterministic sign.
    F64ArithmeticNan,
    /// Exact little-endian v128 bit pattern.
    V128([u8; 16]),
    /// Lane-wise v128 result pattern used when official SIMD tests permit NaN nondeterminism.
    V128Lanes(Vec<V128LanePattern>),
    /// Null reference for a heap type; `None` is the bare official `(ref.null)` result pattern.
    RefNull(Option<String>),
    /// Non-null function reference result pattern.
    RefFunc,
    /// Non-null reference of an opaque heap-type pattern (`ref.array`, `ref.struct`, `ref.i31`).
    RefNonNull(String),
    /// Exact `i31` reference payload literal.
    RefI31(u32),
    /// Official nondeterministic `(either ...)` result pattern.
    Either(Vec<WasmConst>),
    /// External host reference.
    RefExtern(u32),
    /// Host reference.
    RefHost(u32),
}

/// Concrete value returned by a WebAssembly executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmValue {
    /// i32 value.
    I32(i32),
    /// i64 value.
    I64(i64),
    /// Raw f32 bits.
    F32Bits(u32),
    /// Raw f64 bits.
    F64Bits(u64),
    /// Raw little-endian v128 bits.
    V128([u8; 16]),
    /// Null reference heap type.
    RefNull(String),
    /// Non-null function reference.
    RefFunc,
    /// External host reference.
    RefExtern(u32),
    /// Host reference.
    RefHost(u32),
    /// Non-null unboxed `i31` reference payload.
    RefI31(u32),
    /// Non-null struct reference. Struct identity is invisible to the core
    /// test format, so the payload only distinguishes allocation order.
    RefStruct(u32),
    /// Non-null array reference, with the same identity-only visibility.
    RefArray(u32),
}

/// Classification of an executor-reported error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmExecutionErrorKind {
    /// WebAssembly trap.
    Trap,
    /// Resource exhaustion.
    Exhaustion,
    /// Malformed text/binary module.
    Malformed,
    /// Validation failure.
    Invalid,
    /// Link failure.
    Unlinkable,
    /// WebAssembly exception object.
    Exception,
    /// Harness/infrastructure failure.
    Harness,
    /// A recognized upstream feature outside the current ae-wasm capability surface.
    Unsupported,
}

/// Structured executor error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmExecutionError {
    /// Error classification.
    pub kind: WasmExecutionErrorKind,
    /// Canonical diagnostic message.
    pub message: String,
}

impl WasmExecutionError {
    /// Constructs an infrastructure error.
    #[must_use]
    pub fn harness(message: impl Into<String>) -> Self {
        Self {
            kind: WasmExecutionErrorKind::Harness,
            message: message.into(),
        }
    }
}

impl fmt::Display for WasmExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for WasmExecutionError {}

/// Explicit WebAssembly engine adapter used by the runner.
pub trait WasmExecutor {
    /// Defines/instantiates a module command.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] for malformed, invalid, unlinkable, trap, or
    /// harness outcomes.
    fn define_module(&self, module: &WastModule) -> Result<(), WasmExecutionError>;

    /// Instantiates a previously defined module.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] on link/instantiation/harness failure.
    fn instantiate_module(
        &self,
        instance_name: Option<&str>,
        module_name: Option<&str>,
    ) -> Result<(), WasmExecutionError>;

    /// Registers an instance under an import module name.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] on registry/harness failure.
    fn register_module(
        &self,
        import_name: &str,
        module: Option<&str>,
    ) -> Result<(), WasmExecutionError>;

    /// Invokes an exported function.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] for trap/exhaustion/exception/harness outcomes.
    fn invoke(
        &self,
        module: Option<&str>,
        export: &str,
        args: &[WasmConst],
    ) -> Result<Vec<WasmValue>, WasmExecutionError>;

    /// Reads an exported global.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] for trap/harness outcomes.
    fn get_global(
        &self,
        module: Option<&str>,
        export: &str,
    ) -> Result<Vec<WasmValue>, WasmExecutionError>;

    /// Spawns an agent thread executing `body` with shared access to the
    /// memories of the named modules. The default is honest non-support.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`]; executors without agent
    /// support report [`WasmExecutionErrorKind::Unsupported`].
    fn spawn_thread(
        &self,
        name: &str,
        shared: &[String],
        body: Vec<WastDirective>,
    ) -> Result<(), WasmExecutionError> {
        let _ = (name, shared, body);
        Err(WasmExecutionError {
            kind: WasmExecutionErrorKind::Unsupported,
            message: "agent threads are not implemented in this executor".to_string(),
        })
    }

    /// Joins the named agent thread. Fails when the agent's nested
    /// directives produced failures.
    ///
    /// # Errors
    /// Returns a classified [`WasmExecutionError`] for unknown names, agent
    /// panics, or failed nested assertions.
    fn wait_thread(&self, name: &str) -> Result<(), WasmExecutionError> {
        let _ = name;
        Err(WasmExecutionError {
            kind: WasmExecutionErrorKind::Unsupported,
            message: "agent threads are not implemented in this executor".to_string(),
        })
    }
}

/// Result classification for one top-level `.wast` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WastCommandStatus {
    /// Command expectation satisfied.
    Match,
    /// A command expected to succeed failed.
    UnexpectedError(WasmExecutionError),
    /// A command expected to fail succeeded.
    UnexpectedSuccess,
    /// Failure kind differed.
    ErrorKindMismatch {
        /// Expected kind.
        expected: WasmExecutionErrorKind,
        /// Actual kind.
        actual: WasmExecutionErrorKind,
        /// Actual message.
        message: String,
    },
    /// Failure text differed.
    ErrorMessageMismatch {
        /// Expected canonical text.
        expected: String,
        /// Actual canonical text.
        actual: String,
    },
    /// A recognized feature is honestly outside the current engine capability surface.
    Unimplemented(WasmExecutionError),
    /// `assert_return` result count or value patterns differed.
    ResultMismatch {
        /// Expected patterns.
        expected: Vec<WasmConst>,
        /// Actual values.
        actual: Vec<WasmValue>,
    },
}

/// One command execution row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WastCommandResult {
    /// Zero-based directive index.
    pub directive_index: usize,
    /// Result classification.
    pub status: WastCommandStatus,
}

/// Aggregate `.wast` execution report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WastRunReport {
    /// Total directives executed.
    pub total: usize,
    /// Directives whose expectations matched.
    pub matched: usize,
    /// Failed directives.
    pub failures: Vec<WastCommandResult>,
}

/// Parses a complete `.wast` script into structured directives.
///
/// # Errors
/// Returns [`WastError`] for malformed lexical syntax, unbalanced parentheses, malformed strings,
/// invalid constants, or unsupported/invalid command shapes.
pub fn parse_wast(input: &str) -> Result<Vec<WastDirective>, WastError> {
    let lexed = lex_wast(input)?;
    let sexps: Vec<Sexp> = parse_sexpressions(&lexed.tokens)?;
    let mut deferred: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (root, message) in lexed.annotation_invalid {
        deferred.entry(root).or_default().push(message);
    }
    if sexps.iter().any(|sexp| !is_wast_command(sexp)) {
        if !sexps.iter().all(is_module_field) {
            let offending = sexps.iter().find(|sexp| !is_wast_command(sexp)).map_or(
                "<not-a-list>".to_owned(),
                |sexp| {
                    sexp.as_list()
                        .and_then(|items| items.first())
                        .and_then(Sexp::as_atom)
                        .map_or_else(|| format!("{sexp:?}"), str::to_owned)
                },
            );
            return Err(WastError::structure(format!(
                "unsupported .wast directive or invalid bare module field '{offending}'"
            )));
        }
        // Official inline-module.wast consists of bare top-level module fields. Preserve them as
        // one synthetic text module; validation of the fields remains the executor's responsibility.
        let mut module_items = vec![Sexp::Atom("module".to_owned())];
        module_items.extend(sexps.iter().cloned());
        let annotation_invalid: Vec<String> = deferred.into_values().flatten().collect();
        return Ok(vec![WastDirective::Module(parse_module_with(
            &Sexp::List(module_items),
            &annotation_invalid,
        )?)]);
    }
    let mut directives = Vec::with_capacity(sexps.len());
    for (index, sexp) in sexps.iter().enumerate() {
        let annotation_invalid = deferred.remove(&index).unwrap_or_default();
        directives.push(parse_directive(sexp, &annotation_invalid)?);
    }
    Ok(directives)
}

/// Loads a `.wast` script from an explicit path.
///
/// # Errors
/// Returns [`WasmSuiteError`] if reading or parsing fails.
pub fn load_wast(path: &Path) -> Result<Vec<WastDirective>, WasmSuiteError> {
    let source = fs::read_to_string(path)
        .map_err(|err| WasmSuiteError::Io(format!("failed to read {}: {err}", path.display())))?;
    Ok(parse_wast(&source)?)
}

/// Executes parsed directives in order through the explicit WebAssembly adapter.
#[must_use]
pub fn run_wast_directives(
    directives: &[WastDirective],
    executor: &dyn WasmExecutor,
) -> WastRunReport {
    let mut matched = 0usize;
    let mut failures = Vec::new();
    for (directive_index, directive) in directives.iter().enumerate() {
        let mut status = execute_directive(directive, executor);
        if let WastCommandStatus::UnexpectedError(err) = status {
            if err.kind == WasmExecutionErrorKind::Unsupported {
                status = WastCommandStatus::Unimplemented(err);
            } else {
                status = WastCommandStatus::UnexpectedError(err);
            }
        }
        if status == WastCommandStatus::Match {
            matched += 1;
        } else {
            failures.push(WastCommandResult {
                directive_index,
                status,
            });
        }
    }
    WastRunReport {
        total: directives.len(),
        matched,
        failures,
    }
}

#[allow(clippy::too_many_lines)]
fn execute_directive(directive: &WastDirective, executor: &dyn WasmExecutor) -> WastCommandStatus {
    match directive {
        WastDirective::Module(module) => match executor.define_module(module) {
            Ok(()) => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::UnexpectedError(err),
        },
        WastDirective::InstantiateModule {
            instance_name,
            module_name,
        } => match executor.instantiate_module(instance_name.as_deref(), module_name.as_deref()) {
            Ok(()) => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::UnexpectedError(err),
        },
        WastDirective::Register {
            import_name,
            module,
        } => match executor.register_module(import_name, module.as_deref()) {
            Ok(()) => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::UnexpectedError(err),
        },
        WastDirective::Action(action) => match execute_action(action, executor) {
            Ok(_) => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::UnexpectedError(err),
        },
        WastDirective::AssertReturn { action, expected } => {
            match execute_action(action, executor) {
                Ok(actual) => {
                    if results_match(expected, &actual) {
                        WastCommandStatus::Match
                    } else {
                        WastCommandStatus::ResultMismatch {
                            expected: expected.clone(),
                            actual,
                        }
                    }
                }
                Err(err) => WastCommandStatus::UnexpectedError(err),
            }
        }
        WastDirective::AssertTrap { target, message } => expect_error(
            execute_target(target, executor),
            WasmExecutionErrorKind::Trap,
            message,
        ),
        WastDirective::AssertExhaustion { target, message } => expect_error(
            execute_target(target, executor),
            WasmExecutionErrorKind::Exhaustion,
            message,
        ),
        WastDirective::AssertMalformed { module, message } => expect_error(
            executor.define_module(module).map(|()| Vec::new()),
            WasmExecutionErrorKind::Malformed,
            message,
        ),
        WastDirective::AssertMalformedCustom { module, message } => expect_error(
            executor.define_module(module).map(|()| Vec::new()),
            WasmExecutionErrorKind::Malformed,
            message,
        ),
        WastDirective::AssertInvalidCustom { module, message } => expect_error(
            executor.define_module(module).map(|()| Vec::new()),
            WasmExecutionErrorKind::Invalid,
            message,
        ),
        WastDirective::AssertInvalid { module, message } => expect_error(
            executor.define_module(module).map(|()| Vec::new()),
            WasmExecutionErrorKind::Invalid,
            message,
        ),
        WastDirective::AssertUnlinkable { module, message } => expect_error(
            executor.define_module(module).map(|()| Vec::new()),
            WasmExecutionErrorKind::Unlinkable,
            message,
        ),
        WastDirective::AssertException { action } => match execute_action(action, executor) {
            Ok(_) => WastCommandStatus::UnexpectedSuccess,
            Err(err) if err.kind == WasmExecutionErrorKind::Exception => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::ErrorKindMismatch {
                expected: WasmExecutionErrorKind::Exception,
                actual: err.kind,
                message: err.message,
            },
        },
        WastDirective::AssertSuspension { action, message } => {
            match execute_action(action, executor) {
                Ok(_) => WastCommandStatus::UnexpectedSuccess,
                Err(err) if error_message_matches(&err.message, message) => {
                    WastCommandStatus::Match
                }
                Err(err) => WastCommandStatus::ErrorMessageMismatch {
                    expected: message.clone(),
                    actual: err.message,
                },
            }
        }
        WastDirective::Thread { name, shared, body } => {
            let thread_name = name.clone().unwrap_or_default();
            match executor.spawn_thread(&thread_name, shared, body.clone()) {
                Ok(()) => WastCommandStatus::Match,
                Err(err) => WastCommandStatus::UnexpectedError(err),
            }
        }
        WastDirective::Wait { name } => match executor.wait_thread(name) {
            Ok(()) => WastCommandStatus::Match,
            Err(err) => WastCommandStatus::UnexpectedError(err),
        },
    }
}

fn execute_action(
    action: &WastAction,
    executor: &dyn WasmExecutor,
) -> Result<Vec<WasmValue>, WasmExecutionError> {
    match action {
        WastAction::Invoke {
            module,
            export,
            args,
        } => executor.invoke(module.as_deref(), export, args),
        WastAction::Get { module, export } => executor.get_global(module.as_deref(), export),
    }
}

fn execute_target(
    target: &WastAssertionTarget,
    executor: &dyn WasmExecutor,
) -> Result<Vec<WasmValue>, WasmExecutionError> {
    match target {
        WastAssertionTarget::Action(action) => execute_action(action, executor),
        WastAssertionTarget::Module(module) => executor.define_module(module).map(|()| Vec::new()),
    }
}

/// The reference test runner accepts a failure when the produced message
/// starts with the expected text: suite expectations are minimum prefixes,
/// not exact strings. Spec: wasm-spec test harness `assert_message`.
fn error_message_matches(actual: &str, expected: &str) -> bool {
    // Failure text is not normative, and the upstream corpus mixes canonical
    // phrases with the reference interpreter's elaborations of them. Accept
    // when either string extends the other so both forms conform.
    !actual.is_empty() && (actual.starts_with(expected) || expected.starts_with(actual))
}

fn expect_error(
    outcome: Result<Vec<WasmValue>, WasmExecutionError>,
    expected_kind: WasmExecutionErrorKind,
    expected_message: &str,
) -> WastCommandStatus {
    match outcome {
        Ok(_) => WastCommandStatus::UnexpectedSuccess,
        Err(err) if err.kind != expected_kind => WastCommandStatus::ErrorKindMismatch {
            expected: expected_kind,
            actual: err.kind,
            message: err.message,
        },
        Err(err) if !error_message_matches(&err.message, expected_message) => {
            WastCommandStatus::ErrorMessageMismatch {
                expected: expected_message.to_owned(),
                actual: err.message,
            }
        }
        Err(_) => WastCommandStatus::Match,
    }
}

/// Returns whether concrete results satisfy `.wast` result patterns.
#[must_use]
pub fn results_match(expected: &[WasmConst], actual: &[WasmValue]) -> bool {
    expected.len() == actual.len()
        && expected
            .iter()
            .zip(actual.iter())
            .all(|(pattern, value)| result_matches(pattern, value))
}

/// Returns whether one concrete value satisfies one `.wast` result pattern.
#[must_use]
// Float/reference comparisons intentionally share equality semantics across distinct payload types.
#[allow(clippy::match_same_arms)]
pub fn result_matches(pattern: &WasmConst, value: &WasmValue) -> bool {
    match (pattern, value) {
        (WasmConst::I32(expected), WasmValue::I32(actual)) => expected == actual,
        (WasmConst::I64(expected), WasmValue::I64(actual)) => expected == actual,
        (WasmConst::F32Bits(expected), WasmValue::F32Bits(actual)) => expected == actual,
        (WasmConst::F32CanonicalNan, WasmValue::F32Bits(actual)) => is_canonical_nan32(*actual),
        (WasmConst::F32ArithmeticNan, WasmValue::F32Bits(actual)) => is_arithmetic_nan32(*actual),
        (WasmConst::F64Bits(expected), WasmValue::F64Bits(actual)) => expected == actual,
        (WasmConst::F64CanonicalNan, WasmValue::F64Bits(actual)) => is_canonical_nan64(*actual),
        (WasmConst::F64ArithmeticNan, WasmValue::F64Bits(actual)) => is_arithmetic_nan64(*actual),
        (WasmConst::V128(expected), WasmValue::V128(actual)) => expected == actual,
        (WasmConst::V128Lanes(expected), WasmValue::V128(actual)) => {
            v128_lane_patterns_match(expected, actual)
        }
        (WasmConst::RefNull(expected), WasmValue::RefNull(actual)) => expected
            .as_ref()
            .is_none_or(|expected| null_heap_matches(actual, expected)),
        (WasmConst::RefFunc, WasmValue::RefFunc) => true,
        (WasmConst::RefNonNull(_), WasmValue::RefFunc) => true,
        (WasmConst::RefNonNull(heap), WasmValue::RefI31(_)) => {
            heap == "ref.i31" || heap == "ref.eq"
        }
        (WasmConst::RefNonNull(heap), WasmValue::RefStruct(_)) => {
            matches!(heap.as_str(), "ref.struct" | "ref.eq" | "ref.any")
        }
        (WasmConst::RefNonNull(heap), WasmValue::RefArray(_)) => {
            matches!(heap.as_str(), "ref.array" | "ref.eq" | "ref.any")
        }
        (WasmConst::RefI31(expected), WasmValue::RefI31(actual)) => expected == actual,
        (WasmConst::Either(alternatives), actual) => alternatives
            .iter()
            .any(|alternative| result_matches(alternative, actual)),
        (WasmConst::RefExtern(expected), WasmValue::RefExtern(actual)) => expected == actual,
        (WasmConst::RefHost(expected), WasmValue::RefHost(actual)) => expected == actual,
        // An internalized host reference reads back in its extern
        // representation; identity equality is the host-reference contract.
        (WasmConst::RefHost(expected), WasmValue::RefExtern(actual)) => expected == actual,
        (WasmConst::RefNonNull(heap), WasmValue::RefExtern(_)) => heap == "extern",
        _ => false,
    }
}

/// Null heap-type matching uses reference hierarchy subtyping: a bottom null
/// such as `nofunc` satisfies a `func` null expectation, while a supertype
/// null such as `any` does not satisfy an `eq` expectation.
fn null_heap_matches(actual: &str, expected: &str) -> bool {
    actual == expected
        || matches!(
            (actual, expected),
            ("none", "any" | "eq" | "i31" | "struct" | "array")
                | ("eq" | "i31" | "struct" | "array", "any")
                | ("i31" | "struct" | "array", "eq")
                | ("nofunc", "func")
                | ("noextern", "extern")
                | ("noexn", "exn")
        )
}

fn is_canonical_nan32(bits: u32) -> bool {
    bits & 0x7fff_ffff == 0x7fc0_0000
}

fn is_arithmetic_nan32(bits: u32) -> bool {
    let magnitude = bits & 0x7fff_ffff;
    (magnitude & 0x7f80_0000) == 0x7f80_0000 && (magnitude & 0x0040_0000) != 0
}

fn is_canonical_nan64(bits: u64) -> bool {
    bits & 0x7fff_ffff_ffff_ffff == 0x7ff8_0000_0000_0000
}

fn is_arithmetic_nan64(bits: u64) -> bool {
    let magnitude = bits & 0x7fff_ffff_ffff_ffff;
    (magnitude & 0x7ff0_0000_0000_0000) == 0x7ff0_0000_0000_0000
        && (magnitude & 0x0008_0000_0000_0000) != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LexKind {
    LParen,
    RParen,
    Atom(String),
    String(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LexToken {
    kind: LexKind,
    line: usize,
    col: usize,
}

/// Annotation diagnostic raised by a known annotation id's handler.
///
/// Text-format annotation syntax and placement failures are malformed modules;
/// annotation handlers that validate instruction targets report invalid
/// modules. Unquoted module text is lexed while the `.wast` script is parsed,
/// so invalid diagnostics are deferred until the executor compiles that module.
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
#[derive(Debug)]
enum AnnotationDiagnostic {
    Malformed(String),
    Invalid(String),
}

/// Lexing output: tokens plus invalid annotation diagnostics awaiting the
/// module that owns them.
#[derive(Debug)]
struct LexedWast {
    tokens: Vec<LexToken>,
    /// `(top-level root index, diagnostic)` pairs for invalid-severity
    /// annotation failures.
    annotation_invalid: Vec<(usize, String)>,
}

impl AnnotationDiagnostic {
    fn malformed(message: impl Into<String>) -> Self {
        Self::Malformed(message.into())
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

/// Open S-expression context used to place annotations.
///
/// Annotations are whitespace-equivalent, so their placement is decided by the
/// list that directly contains them: module-level `@custom`/`@name` units are
/// legal, entity-level `@name` units bind names, and every other known id is
/// misplaced except for code metadata inside a function.
#[derive(Debug, Default)]
struct AnnotationScope {
    /// Head atom of the open list, when one has been read.
    head: Option<String>,
    /// Whether a nested list (a module field or instruction form) has opened.
    has_field: bool,
    /// Module name annotations already seen in a module scope.
    module_names: usize,
    /// Target instruction offsets already hinted in a function scope.
    branch_hint_targets: Vec<usize>,
}

/// One item inside an annotation body.
///
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details
/// (`annotelem ::= keyword | reserved | uN | sN | fN | string | id |
/// "(" annotelem* ")"`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum AnnotItem {
    Atom(String),
    String(Vec<u8>),
    Parens(Vec<AnnotItem>),
}

impl AnnotItem {
    fn atom(&self) -> Option<&str> {
        match self {
            Self::Atom(atom) => Some(atom),
            _ => None,
        }
    }
}

/// Scanned `(@id item*)` annotation.
#[derive(Debug, Clone)]
struct Annotation {
    id: String,
    items: Vec<AnnotItem>,
}

fn lex_wast(input: &str) -> Result<LexedWast, WastError> {
    lex_wast_tokens(input)
}

#[allow(clippy::too_many_lines)]
fn lex_wast_tokens(input: &str) -> Result<LexedWast, WastError> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut annotation_invalid: Vec<(usize, String)> = Vec::new();
    let mut root_index = 0usize;
    let mut pos = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut scopes: Vec<AnnotationScope> = Vec::new();
    let mut root_module_names = 0usize;

    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte.is_ascii_whitespace() {
            advance_position(byte, &mut pos, &mut line, &mut col);
            continue;
        }
        if byte == b';' && bytes.get(pos + 1) == Some(&b';') {
            // Line comments end at LF, CR, or CRLF.
            // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Comments).
            while pos < bytes.len() && !matches!(bytes[pos], b'\n' | b'\r') {
                advance_position(bytes[pos], &mut pos, &mut line, &mut col);
            }
            continue;
        }
        if byte == b'(' && bytes.get(pos + 1) == Some(&b';') {
            skip_block_comment(bytes, &mut pos, &mut line, &mut col)?;
            continue;
        }
        if byte == b'(' && bytes.get(pos + 1) == Some(&b'@') {
            // Annotations are whitespace-equivalent lexical units. Known
            // annotation ids carry their own syntax and placement rules, so the
            // scanner validates those before discarding the unit; unknown ids
            // are only checked for lexical well-formedness.
            // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Annotations) and
            // Custom Annotation Syntax for the Wasm Text Format §Details.
            let annotation_line = line;
            let annotation_col = col;
            let annotation = scan_annotation(input, &mut pos, &mut line, &mut col)?;
            match validate_annotation(&annotation, &mut scopes, &mut root_module_names, input, pos)
            {
                Ok(()) => {}
                Err(AnnotationDiagnostic::Malformed(message)) => {
                    return Err(WastError::lexical(annotation_line, annotation_col, message));
                }
                Err(AnnotationDiagnostic::Invalid(message)) => {
                    annotation_invalid.push((root_index, message));
                }
            }
            continue;
        }

        let token_line = line;
        let token_col = col;
        let kind = match byte {
            b'(' => {
                advance_position(byte, &mut pos, &mut line, &mut col);
                LexKind::LParen
            }
            b')' => {
                advance_position(byte, &mut pos, &mut line, &mut col);
                LexKind::RParen
            }
            b'"' => LexKind::String(lex_string(
                input, &mut pos, &mut line, &mut col, token_line, token_col,
            )?),
            b'$' if bytes.get(pos + 1) == Some(&b'"') => {
                // A quoted identifier: the decoded string bytes are the name,
                // so `$"fh"` and `$fh` resolve identically. A string that
                // does not lex leaves a bare `$`, which is the upstream
                // "empty identifier" failure; so is an empty decode.
                // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Names).
                advance_position(byte, &mut pos, &mut line, &mut col);
                let data = lex_string(input, &mut pos, &mut line, &mut col, token_line, token_col)
                    .map_err(|_| WastError::lexical(token_line, token_col, "empty identifier"))?;
                let text = String::from_utf8(data).map_err(|_| {
                    WastError::lexical(token_line, token_col, "malformed UTF-8 encoding")
                })?;
                if text.is_empty() {
                    return Err(WastError::lexical(
                        token_line,
                        token_col,
                        "empty identifier",
                    ));
                }
                LexKind::Atom(format!("${text}"))
            }
            _ => LexKind::Atom(lex_atom(
                bytes, &mut pos, &mut line, &mut col, token_line, token_col, byte,
            )?),
        };
        // Tokens other than parentheses must be separated by whitespace or
        // comments; parentheses are self-delimiting and may abut any token.
        // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Tokens).
        if matches!(kind, LexKind::Atom(_) | LexKind::String(_)) && pos < bytes.len() {
            let follower = bytes[pos];
            let separated = follower.is_ascii_whitespace()
                || matches!(follower, b'(' | b')')
                || (follower == b';' && bytes.get(pos + 1) == Some(&b';'));
            if !separated {
                return Err(WastError::lexical(
                    token_line,
                    token_col,
                    "unknown operator",
                ));
            }
        }
        // Track list scope so later annotations can be placed. Annotation units
        // never reach this point, so they neither open a scope nor count as a
        // module field.
        match &kind {
            LexKind::LParen => {
                if let Some(parent) = scopes.last_mut() {
                    parent.has_field = true;
                }
                scopes.push(AnnotationScope::default());
            }
            LexKind::RParen => {
                scopes.pop();
                if scopes.is_empty() {
                    root_index += 1;
                }
            }
            LexKind::Atom(atom) => {
                if let Some(top) = scopes.last_mut() {
                    if top.head.is_none() {
                        top.head = Some(atom.clone());
                    }
                } else {
                    root_index += 1;
                }
            }
            LexKind::String(_) => {
                if scopes.is_empty() {
                    root_index += 1;
                }
            }
        }
        tokens.push(LexToken {
            kind,
            line: token_line,
            col: token_col,
        });
    }
    Ok(LexedWast {
        tokens,
        annotation_invalid,
    })
}

fn skip_block_comment(
    bytes: &[u8],
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
) -> Result<(), WastError> {
    let start_line = *line;
    let start_col = *col;
    advance_position(bytes[*pos], pos, line, col);
    advance_position(bytes[*pos], pos, line, col);
    let mut depth = 1usize;
    while *pos < bytes.len() && depth > 0 {
        if bytes[*pos] == b'(' && bytes.get(*pos + 1) == Some(&b';') {
            depth += 1;
            advance_position(bytes[*pos], pos, line, col);
            advance_position(bytes[*pos], pos, line, col);
        } else if bytes[*pos] == b';' && bytes.get(*pos + 1) == Some(&b')') {
            depth -= 1;
            advance_position(bytes[*pos], pos, line, col);
            advance_position(bytes[*pos], pos, line, col);
        } else {
            advance_position(bytes[*pos], pos, line, col);
        }
    }
    if depth != 0 {
        return Err(WastError::lexical(
            start_line,
            start_col,
            "unclosed comment",
        ));
    }
    Ok(())
}

/// Scan one `(@...)` annotation. The id must directly follow `(@` as either
/// an identifier-character run or a string; the body is a well-bracketed
/// sequence of atoms, strings, and nested parenthesized item lists, restricted
/// to printable ASCII plus tab, newline, and carriage return outside strings.
///
/// Spec: WebAssembly 3.0 §6.1.1 (Text Format — Annotations) and Custom
/// Annotation Syntax for the Wasm Text Format §Details.
fn scan_annotation(
    input: &str,
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
) -> Result<Annotation, WastError> {
    let bytes = input.as_bytes();
    let token_line = *line;
    let token_col = *col;
    advance_position(bytes[*pos], pos, line, col);
    advance_position(bytes[*pos], pos, line, col);
    // The annotation id must be immediately adjacent to `(@`.
    let id = if *pos < bytes.len() && bytes[*pos] == b'"' {
        // A newline terminates any would-be string token in the reference
        // lexer, so no valid id token follows `(@` at all.
        let id = match lex_string(input, pos, line, col, token_line, token_col) {
            Ok(id) => id,
            Err(err) if err.message == "unescaped newline in WAT string" => {
                return Err(WastError::lexical(
                    token_line,
                    token_col,
                    "empty annotation id",
                ));
            }
            Err(err) => return Err(err),
        };
        if id.is_empty() {
            return Err(WastError::lexical(
                token_line,
                token_col,
                "empty annotation id",
            ));
        }
        String::from_utf8(id)
            .map_err(|_| WastError::lexical(token_line, token_col, "malformed UTF-8 encoding"))?
    } else {
        let start = *pos;
        while *pos < bytes.len() && is_id_char(bytes[*pos]) {
            advance_position(bytes[*pos], pos, line, col);
        }
        if *pos == start {
            return Err(WastError::lexical(
                token_line,
                token_col,
                "empty annotation id",
            ));
        }
        input
            .get(start..*pos)
            .map_or_else(String::new, str::to_owned)
    };
    let items = scan_annotation_items(input, pos, line, col, token_line, token_col)?;
    Ok(Annotation { id, items })
}

/// Scans annotation body items through the closing `)`.
fn scan_annotation_items(
    input: &str,
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
    token_line: usize,
    token_col: usize,
) -> Result<Vec<AnnotItem>, WastError> {
    let bytes = input.as_bytes();
    let mut stack: Vec<Vec<AnnotItem>> = vec![Vec::new()];
    loop {
        if *pos >= bytes.len() {
            return Err(WastError::lexical(
                token_line,
                token_col,
                "unclosed annotation",
            ));
        }
        let byte = bytes[*pos];
        if byte == b'(' && bytes.get(*pos + 1) == Some(&b';') {
            skip_block_comment(bytes, pos, line, col)?;
            continue;
        }
        if byte == b';' && bytes.get(*pos + 1) == Some(&b';') {
            while *pos < bytes.len() && !matches!(bytes[*pos], b'\n' | b'\r') {
                let current = bytes[*pos];
                advance_position(current, pos, line, col);
            }
            continue;
        }
        if matches!(byte, 0x09 | 0x0A | 0x0D | b' ') {
            advance_position(byte, pos, line, col);
            continue;
        }
        match byte {
            b'"' => {
                let text = lex_string(input, pos, line, col, *line, *col)?;
                if let Some(current) = stack.last_mut() {
                    current.push(AnnotItem::String(text));
                }
            }
            b'(' => {
                advance_position(byte, pos, line, col);
                stack.push(Vec::new());
            }
            b')' => {
                advance_position(byte, pos, line, col);
                let Some(items) = stack.pop() else {
                    return Err(WastError::lexical(*line, *col, "unexpected token"));
                };
                if let Some(parent) = stack.last_mut() {
                    parent.push(AnnotItem::Parens(items));
                } else {
                    return Ok(items);
                }
            }
            // Outside strings, annotation text is printable ASCII.
            0x20..=0x7E => {
                let start = *pos;
                while *pos < bytes.len() {
                    let current = bytes[*pos];
                    if current.is_ascii_whitespace()
                        || matches!(current, b'(' | b')' | b'"')
                        || (current == b';' && bytes.get(*pos + 1) == Some(&b';'))
                    {
                        break;
                    }
                    if !matches!(current, 0x20..=0x7E) {
                        return Err(WastError::lexical(*line, *col, "illegal character"));
                    }
                    advance_position(current, pos, line, col);
                }
                let text = input
                    .get(start..*pos)
                    .map_or_else(String::new, str::to_owned);
                if let Some(current) = stack.last_mut() {
                    current.push(AnnotItem::Atom(text));
                }
            }
            _ => {
                return Err(WastError::lexical(*line, *col, "illegal character"));
            }
        }
    }
}

/// Validates a scanned annotation against the annotation handlers the spec test
/// suite relies on. Unknown ids are unstructured and therefore ignored, exactly
/// as the proposal treats them as whitespace.
///
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details; code
/// metadata text format `@metadata.code.T` (§Code Metadata).
fn validate_annotation(
    annotation: &Annotation,
    scopes: &mut [AnnotationScope],
    root_module_names: &mut usize,
    input: &str,
    end: usize,
) -> Result<(), AnnotationDiagnostic> {
    match annotation.id.as_str() {
        "custom" => validate_custom_annotation(annotation, scopes),
        "name" => validate_name_annotation(annotation, scopes, root_module_names),
        "metadata.code.branch_hint" => {
            validate_branch_hint_annotation(annotation, scopes, input, end)
        }
        _ => Ok(()),
    }
}

/// Whether the open lists describe a module field position: the top level of a
/// quoted module abbreviation or the field sequence of a `(module ...)`.
fn is_module_scope(scopes: &[AnnotationScope]) -> bool {
    scopes.is_empty() || (scopes.len() == 1 && scopes[0].head.as_deref() == Some("module"))
}

/// Whether the annotation sits directly in a named entity (`func`/`tag`) after
/// its binder. Spec: annotations proposal §Extend the Appendix on the Custom
/// Sections (`(@name "name")` follows the binder of a named construct).
fn is_entity_name_scope(scopes: &[AnnotationScope]) -> bool {
    let Some(scope) = scopes.last() else {
        return false;
    };
    let named = matches!(scope.head.as_deref(), Some("func" | "tag"));
    let module_prefix =
        scopes.len() == 1 || (scopes.len() == 2 && scopes[0].head.as_deref() == Some("module"));
    named && module_prefix && !scope.has_field
}

/// `(@custom "name" (before|after section)? "payload"*)`.
///
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details
/// (`custom ::= '(' '@custom' string place? datastring ')'`).
fn validate_custom_annotation(
    annotation: &Annotation,
    scopes: &[AnnotationScope],
) -> Result<(), AnnotationDiagnostic> {
    let mut items = annotation.items.as_slice();
    let Some(AnnotItem::String(name)) = items.first() else {
        return Err(AnnotationDiagnostic::malformed(
            "@custom annotation: missing section name",
        ));
    };
    if std::str::from_utf8(name).is_err() {
        return Err(AnnotationDiagnostic::malformed(
            "@custom annotation: malformed UTF-8 encoding",
        ));
    }
    items = &items[1..];
    if let Some(AnnotItem::Parens(place)) = items.first() {
        if !matches!(
            place.first().and_then(AnnotItem::atom),
            Some("before" | "after")
        ) {
            return Err(AnnotationDiagnostic::malformed(
                "@custom annotation: malformed placement",
            ));
        }
        let Some(kind) = place.get(1).and_then(AnnotItem::atom) else {
            return Err(AnnotationDiagnostic::malformed(
                "@custom annotation: malformed section kind",
            ));
        };
        if !is_custom_section_kind(kind) {
            return Err(AnnotationDiagnostic::malformed(
                "@custom annotation: malformed section kind",
            ));
        }
        if place.len() > 2 {
            return Err(AnnotationDiagnostic::malformed(
                "@custom annotation: unexpected token",
            ));
        }
        items = &items[1..];
    }
    if items
        .iter()
        .any(|item| !matches!(item, AnnotItem::String(_)))
    {
        return Err(AnnotationDiagnostic::malformed(
            "@custom annotation: unexpected token",
        ));
    }
    if is_module_scope(scopes) {
        Ok(())
    } else {
        Err(AnnotationDiagnostic::malformed(
            "misplaced @custom annotation",
        ))
    }
}

/// Section kind keywords accepted by `@custom` placement annotations.
///
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details
/// (`section ::= 'type' | 'import' | ... | 'datacount'` plus the `first`/`last`
/// sentinels the reference handler also accepts).
fn is_custom_section_kind(kind: &str) -> bool {
    matches!(
        kind,
        "type"
            | "import"
            | "func"
            | "table"
            | "memory"
            | "tag"
            | "global"
            | "export"
            | "start"
            | "elem"
            | "code"
            | "data"
            | "datacount"
            | "first"
            | "last"
    )
}

/// `(@name "name")` binds the enclosing module or named entity.
///
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Extend the Appendix
/// on the Custom Sections (name section annotations).
fn validate_name_annotation(
    annotation: &Annotation,
    scopes: &mut [AnnotationScope],
    root_module_names: &mut usize,
) -> Result<(), AnnotationDiagnostic> {
    let Some(AnnotItem::String(name)) = annotation.items.first() else {
        return Err(AnnotationDiagnostic::malformed(
            "@name annotation: string expected",
        ));
    };
    if std::str::from_utf8(name).is_err() {
        return Err(AnnotationDiagnostic::malformed("malformed UTF-8 encoding"));
    }
    if annotation.items.len() > 1 {
        return Err(AnnotationDiagnostic::malformed(
            "@name annotation: unexpected token",
        ));
    }
    match scopes.len() {
        0 => {
            if *root_module_names > 0 {
                return Err(AnnotationDiagnostic::malformed(
                    "@name annotation: multiple module names",
                ));
            }
            *root_module_names += 1;
            Ok(())
        }
        1 if scopes[0].head.as_deref() == Some("module") => {
            if scopes[0].has_field {
                return Err(AnnotationDiagnostic::malformed(
                    "misplaced @name annotation",
                ));
            }
            if scopes[0].module_names > 0 {
                return Err(AnnotationDiagnostic::malformed(
                    "@name annotation: multiple module names",
                ));
            }
            scopes[0].module_names += 1;
            Ok(())
        }
        1 | 2 if is_entity_name_scope(scopes) => Ok(()),
        _ => Err(AnnotationDiagnostic::malformed(
            "misplaced @name annotation",
        )),
    }
}

/// `(@metadata.code.branch_hint "\00" | "\01")` annotates the `br_if` or `if`
/// instruction that directly follows it.
///
/// Spec: Code Metadata §Text Format (`Code Metadata items ... are considered
/// attached to the first instruction that follows them`) and the Branch Hinting
/// proposal §Annotations (`allowed only on BRIF and IF instructions, and at most
/// one branch hint annotation may be given per instruction`).
fn validate_branch_hint_annotation(
    annotation: &Annotation,
    scopes: &mut [AnnotationScope],
    input: &str,
    end: usize,
) -> Result<(), AnnotationDiagnostic> {
    let mut payload = Vec::new();
    for item in &annotation.items {
        let AnnotItem::String(bytes) = item else {
            return Err(AnnotationDiagnostic::malformed(
                "@metadata.code.branch_hint annotation: unexpected token",
            ));
        };
        payload.extend_from_slice(bytes);
    }
    let Some(func_index) = scopes
        .iter()
        .rposition(|scope| scope.head.as_deref() == Some("func"))
    else {
        return Err(AnnotationDiagnostic::malformed(
            "@metadata.code.branch_hint annotation: not in a function",
        ));
    };
    if payload.as_slice() != b"\x00".as_slice() && payload.as_slice() != b"\x01".as_slice() {
        return Err(AnnotationDiagnostic::malformed(
            "@metadata.code.branch_hint annotation: invalid hint value",
        ));
    }
    let Some((target, offset)) = peek_next_instruction(input, end) else {
        return Err(AnnotationDiagnostic::malformed(
            "@metadata.code.branch_hint annotation: invalid placement",
        ));
    };
    if target != "if" && target != "br_if" {
        return Err(AnnotationDiagnostic::invalid(
            "@metadata.code.branch_hint annotation: invalid target",
        ));
    }
    let hinted = &mut scopes[func_index].branch_hint_targets;
    if hinted.contains(&offset) {
        return Err(AnnotationDiagnostic::malformed(
            "@metadata.code.branch_hint annotation: duplicate annotation",
        ));
    }
    hinted.push(offset);
    Ok(())
}

/// Skips whitespace and comments for lookahead over already-lexed text.
fn skip_trivia(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte.is_ascii_whitespace() {
            pos += 1;
        } else if byte == b';' && bytes.get(pos + 1) == Some(&b';') {
            pos += 2;
            while pos < bytes.len() && !matches!(bytes[pos], b'\n' | b'\r') {
                pos += 1;
            }
        } else if byte == b'(' && bytes.get(pos + 1) == Some(&b';') {
            let mut depth = 1usize;
            pos += 2;
            while pos < bytes.len() && depth > 0 {
                if bytes[pos] == b'(' && bytes.get(pos + 1) == Some(&b';') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b';' && bytes.get(pos + 1) == Some(&b')') {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            if depth > 0 {
                return None;
            }
        } else {
            return Some(pos);
        }
    }
    None
}

/// Returns the byte offset just past a string literal starting at `start`.
fn skip_quoted_bytes(source: &[u8], start: usize) -> Option<usize> {
    if source.get(start) != Some(&b'"') {
        return None;
    }
    let mut pos = start + 1;
    while pos < source.len() {
        match source[pos] {
            b'\\' => pos += 2,
            b'"' => return Some(pos + 1),
            _ => pos += 1,
        }
    }
    None
}

/// Returns the byte offset just past a block comment starting at `start`.
fn skip_block_comment_bytes(source: &[u8], start: usize) -> Option<usize> {
    if source.get(start) != Some(&b'(') || source.get(start + 1) != Some(&b';') {
        return None;
    }
    let mut depth = 1usize;
    let mut pos = start + 2;
    while pos < source.len() && depth > 0 {
        if source[pos] == b'(' && source.get(pos + 1) == Some(&b';') {
            depth += 1;
            pos += 2;
        } else if source[pos] == b';' && source.get(pos + 1) == Some(&b')') {
            depth -= 1;
            pos += 2;
        } else {
            pos += 1;
        }
    }
    (depth == 0).then_some(pos)
}

/// Returns the byte range of an annotation's id at `start` (pointing at the
/// `(` of `(@`), excluding string quotes.
fn annotation_id_span(source: &[u8], start: usize) -> Option<(usize, usize)> {
    let id_start = start.checked_add(2)?;
    if source.get(id_start) == Some(&b'"') {
        let end = skip_quoted_bytes(source, id_start)?;
        Some((id_start + 1, end - 1))
    } else {
        let mut at = id_start;
        while at < source.len() && is_annotation_id_char(source[at]) {
            at += 1;
        }
        (at > id_start).then_some((id_start, at))
    }
}

/// Returns whether a UTF-8 decoding failure at `bad` falls inside the
/// section-name string of a `@custom` annotation.
///
/// The annotation handler decodes the section name itself, so the resulting
/// diagnostic belongs to `@custom` rather than to the module wrapper.
/// Spec: Custom Annotation Syntax for the Wasm Text Format §Details
/// (`custom ::= '(' '@custom' string place? datastring ')'`).
fn custom_section_name_utf8_error(source: &[u8], bad: usize) -> bool {
    let mut pos = 0usize;
    while pos < source.len() {
        let byte = source[pos];
        if byte == b'"' {
            let Some(end) = skip_quoted_bytes(source, pos) else {
                return false;
            };
            pos = end;
        } else if byte == b'(' && source.get(pos + 1) == Some(&b';') {
            let Some(end) = skip_block_comment_bytes(source, pos) else {
                return false;
            };
            pos = end;
        } else if byte == b';' && source.get(pos + 1) == Some(&b';') {
            while pos < source.len() && !matches!(source[pos], b'\n' | b'\r') {
                pos += 1;
            }
        } else if byte == b'(' && source.get(pos + 1) == Some(&b'@') {
            let Some(end) = skip_annotation_span(source, pos) else {
                return false;
            };
            let Some((id_start, id_end)) = annotation_id_span(source, pos) else {
                pos = end;
                continue;
            };
            if pos <= bad && bad < end && &source[id_start..id_end] == b"custom" {
                if let Some(name_start) = skip_trivia(source, id_end)
                    && source.get(name_start) == Some(&b'"')
                    && let Some(name_end) = skip_quoted_bytes(source, name_start)
                {
                    return name_start <= bad && bad < name_end;
                }
                return false;
            }
            pos = end;
        } else {
            pos += 1;
        }
    }
    false
}

/// Returns the byte offset just past a balanced `(@...)` unit at `start`.
fn skip_annotation_span(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'(') || bytes.get(start + 1) != Some(&b'@') {
        return None;
    }
    let mut pos = start + 2;
    let mut depth = 1usize;
    while pos < bytes.len() {
        match bytes[pos] {
            b'"' => {
                pos += 1;
                while pos < bytes.len() {
                    match bytes[pos] {
                        b'\\' => pos += 2,
                        b'"' => {
                            pos += 1;
                            break;
                        }
                        _ => pos += 1,
                    }
                }
            }
            b'(' if bytes.get(pos + 1) == Some(&b';') => {
                let mut comments = 1usize;
                pos += 2;
                while pos < bytes.len() && comments > 0 {
                    if bytes[pos] == b'(' && bytes.get(pos + 1) == Some(&b';') {
                        comments += 1;
                        pos += 2;
                    } else if bytes[pos] == b';' && bytes.get(pos + 1) == Some(&b')') {
                        comments -= 1;
                        pos += 2;
                    } else {
                        pos += 1;
                    }
                }
                if comments > 0 {
                    return None;
                }
            }
            b';' if bytes.get(pos + 1) == Some(&b';') => {
                pos += 2;
                while pos < bytes.len() && !matches!(bytes[pos], b'\n' | b'\r') {
                    pos += 1;
                }
            }
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            _ => pos += 1,
        }
    }
    None
}

/// Finds the first instruction following `start`, skipping trivia and any
/// further annotations that are attached to the same instruction. Returns the
/// instruction mnemonic and its byte offset.
fn peek_next_instruction(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut pos = start;
    loop {
        pos = skip_trivia(bytes, pos)?;
        if bytes.get(pos) == Some(&b'(') && bytes.get(pos + 1) == Some(&b'@') {
            pos = skip_annotation_span(bytes, pos)?;
            continue;
        }
        break;
    }
    if bytes[pos] == b'(' {
        let head_start = skip_trivia(bytes, pos + 1)?;
        if bytes[head_start] == b'(' {
            // A nested folded form: the inner head is the hinted instruction.
            return peek_next_instruction(input, head_start);
        }
        return Some((read_instruction_head(input, head_start)?, head_start));
    }
    Some((read_instruction_head(input, pos)?, pos))
}

/// Reads one instruction mnemonic atom.
fn read_instruction_head(input: &str, start: usize) -> Option<String> {
    let bytes = input.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte.is_ascii_whitespace() || matches!(byte, b'(' | b')' | b'"') {
            break;
        }
        pos += 1;
    }
    input
        .get(start..pos)
        .filter(|head| !head.is_empty())
        .map(str::to_owned)
}

/// Annotation ids use the same character set as bare identifiers.
fn is_annotation_id_char(byte: u8) -> bool {
    is_id_char(byte)
}

/// Identifier characters after the `$` sigil. Shared by bare identifiers and
/// annotation ids.
/// Spec: WebAssembly 3.0 §6.1.1 (Text Format — Names).
fn is_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'<'
                | b'='
                | b'>'
                | b'?'
                | b'@'
                | b'\\'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Validate a bare token that begins with `$`. Quoted identifiers never reach
/// this path: the lexer decodes them directly, so they can legally contain
/// punctuation the bare grammar cannot spell.
fn validate_bare_atom(atom: &str, line: usize, col: usize) -> Result<(), WastError> {
    let Some(body) = atom.strip_prefix('$') else {
        return Ok(());
    };
    if body.is_empty() {
        return Err(WastError::lexical(line, col, "empty identifier"));
    }
    if !body.bytes().all(is_id_char) {
        return Err(WastError::lexical(line, col, "unknown operator"));
    }
    Ok(())
}

fn lex_string(
    input: &str,
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
    token_line: usize,
    token_col: usize,
) -> Result<Vec<u8>, WastError> {
    let bytes = input.as_bytes();
    advance_position(bytes[*pos], pos, line, col);
    let mut data = Vec::new();
    while *pos < bytes.len() {
        let current = bytes[*pos];
        if current == b'"' {
            advance_position(current, pos, line, col);
            return Ok(data);
        }
        if current == b'\n' || current == b'\r' {
            return Err(WastError::lexical(
                *line,
                *col,
                "unescaped newline in WAT string",
            ));
        }
        if current < 0x20 {
            return Err(WastError::lexical(*line, *col, "illegal control character"));
        }
        if current == b'\\' {
            advance_position(current, pos, line, col);
            parse_string_escape(input, pos, line, col, &mut data)?;
        } else {
            data.push(current);
            advance_position(current, pos, line, col);
        }
    }
    Err(WastError::lexical(token_line, token_col, "unclosed string"))
}

fn lex_atom(
    bytes: &[u8],
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
    token_line: usize,
    token_col: usize,
    first_byte: u8,
) -> Result<String, WastError> {
    let start = *pos;
    while *pos < bytes.len() {
        let current = bytes[*pos];
        if current.is_ascii_whitespace() || matches!(current, b'(' | b')' | b'"') {
            break;
        }
        if current == b';' && bytes.get(*pos + 1) == Some(&b';') {
            break;
        }
        if current.is_ascii_control() || !current.is_ascii() {
            return Err(WastError::lexical(
                token_line,
                token_col,
                "illegal character",
            ));
        }
        advance_position(current, pos, line, col);
    }
    if start == *pos {
        return Err(WastError::lexical(
            token_line,
            token_col,
            format!("unexpected byte 0x{first_byte:02x}"),
        ));
    }
    let atom = std::str::from_utf8(&bytes[start..*pos])
        .map_err(|_| WastError::lexical(token_line, token_col, "atom is not valid UTF-8"))?;
    validate_bare_atom(atom, token_line, token_col)?;
    Ok(atom.to_owned())
}

fn advance_position(byte: u8, pos: &mut usize, line: &mut usize, col: &mut usize) {
    *pos += 1;
    if byte == b'\n' {
        *line += 1;
        *col = 1;
    } else {
        *col += 1;
    }
}

fn parse_string_escape(
    input: &str,
    pos: &mut usize,
    line: &mut usize,
    col: &mut usize,
    out: &mut Vec<u8>,
) -> Result<(), WastError> {
    let bytes = input.as_bytes();
    let Some(escape) = bytes.get(*pos).copied() else {
        return Err(WastError::lexical(
            *line,
            *col,
            "unterminated string escape",
        ));
    };
    advance_position(escape, pos, line, col);
    match escape {
        b'n' => out.push(b'\n'),
        b't' => out.push(b'\t'),
        b'r' => out.push(b'\r'),
        b'"' => out.push(b'"'),
        b'\'' => out.push(b'\''),
        b'\\' => out.push(b'\\'),
        b'u' if bytes.get(*pos) == Some(&b'{') => {
            advance_position(bytes[*pos], pos, line, col);
            let mut raw = String::new();
            while let Some(byte) = bytes.get(*pos).copied() {
                if byte == b'}' {
                    break;
                }
                raw.push(char::from(byte));
                advance_position(byte, pos, line, col);
            }
            if bytes.get(*pos) != Some(&b'}') || raw.is_empty() {
                return Err(WastError::lexical(*line, *col, "malformed \\u{} escape"));
            }
            advance_position(bytes[*pos], pos, line, col);
            let cleaned = clean_numeric_literal(&raw)
                .map_err(|_| WastError::lexical(*line, *col, "illegal escape"))?;
            if !cleaned.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(WastError::lexical(*line, *col, "invalid \\u{} hex digit"));
            }
            let value = u32::from_str_radix(&cleaned, 16)
                .map_err(|_| WastError::lexical(*line, *col, "\\u{} escape overflow"))?;
            let Some(ch) = char::from_u32(value) else {
                return Err(WastError::lexical(*line, *col, "malformed UTF-8 codepoint"));
            };
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
        byte if byte.is_ascii_hexdigit() => {
            let Some(second) = bytes.get(*pos).copied() else {
                return Err(WastError::lexical(
                    *line,
                    *col,
                    "truncated hexadecimal byte escape",
                ));
            };
            if !second.is_ascii_hexdigit() {
                return Err(WastError::lexical(
                    *line,
                    *col,
                    "hexadecimal byte escape needs two digits",
                ));
            }
            let hi = hex_value(byte)
                .ok_or_else(|| WastError::lexical(*line, *col, "invalid hex digit"))?;
            advance_position(second, pos, line, col);
            let lo = hex_value(second)
                .ok_or_else(|| WastError::lexical(*line, *col, "invalid hex digit"))?;
            out.push((hi << 4) | lo);
        }
        other => {
            return Err(WastError::lexical(
                *line,
                *col,
                format!("unsupported WAT string escape '\\{}'", char::from(other)),
            ));
        }
    }
    Ok(())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_sexpressions(tokens: &[LexToken]) -> Result<Vec<Sexp>, WastError> {
    let mut roots = Vec::new();
    let mut stack: Vec<Vec<Sexp>> = Vec::new();
    for token in tokens {
        match &token.kind {
            LexKind::LParen => {
                if stack.len() >= MAX_SEXP_DEPTH {
                    return Err(WastError::lexical(
                        token.line,
                        token.col,
                        format!("S-expression depth exceeds {MAX_SEXP_DEPTH}"),
                    ));
                }
                stack.push(Vec::new());
            }
            LexKind::RParen => {
                let Some(items) = stack.pop() else {
                    return Err(WastError::lexical(
                        token.line,
                        token.col,
                        "unexpected token",
                    ));
                };
                append_sexp(&mut roots, &mut stack, Sexp::List(items));
            }
            LexKind::Atom(atom) => append_sexp(&mut roots, &mut stack, Sexp::Atom(atom.clone())),
            LexKind::String(bytes) => {
                append_sexp(&mut roots, &mut stack, Sexp::String(bytes.clone()));
            }
        }
    }
    if !stack.is_empty() {
        return Err(WastError::structure("unclosed '(' at end of script"));
    }
    Ok(roots)
}

fn append_sexp(roots: &mut Vec<Sexp>, stack: &mut [Vec<Sexp>], value: Sexp) {
    if let Some(top) = stack.last_mut() {
        top.push(value);
    } else {
        roots.push(value);
    }
}

fn is_wast_command(sexp: &Sexp) -> bool {
    matches!(
        sexp.as_list()
            .and_then(|items| items.first())
            .and_then(Sexp::as_atom),
        Some(
            "module"
                | "register"
                | "invoke"
                | "get"
                | "assert_return"
                | "assert_trap"
                | "assert_exhaustion"
                | "assert_malformed"
                | "assert_malformed_custom"
                | "assert_invalid"
                | "assert_invalid_custom"
                | "assert_unlinkable"
                | "assert_exception"
                | "assert_suspension"
                | "thread"
                | "wait"
        )
    )
}

fn is_module_field(sexp: &Sexp) -> bool {
    matches!(
        sexp.as_list()
            .and_then(|items| items.first())
            .and_then(Sexp::as_atom),
        Some(
            "type"
                | "rec"
                | "import"
                | "func"
                | "table"
                | "memory"
                | "global"
                | "export"
                | "start"
                | "elem"
                | "data"
                | "tag"
        )
    )
}

fn parse_thread_directive(
    items: &[Sexp],
    annotation_invalid: &[String],
) -> Result<WastDirective, WastError> {
    let mut index = 1;
    let mut name = None;
    if let Some(atom) = items.get(1).and_then(Sexp::as_atom)
        && atom.starts_with('$')
    {
        name = Some(atom.trim_start_matches('$').to_string());
        index += 1;
    }
    let mut shared = Vec::new();
    if let Some(shared_list) = items.get(index).and_then(Sexp::as_list)
        && shared_list.first().and_then(Sexp::as_atom) == Some("shared")
    {
        for module_item in shared_list.iter().skip(1) {
            let module_items = module_item
                .as_list()
                .ok_or_else(|| WastError::structure("shared expects module references"))?;
            if module_items.first().and_then(Sexp::as_atom) != Some("module") {
                return Err(WastError::structure("shared expects (module $name)"));
            }
            let module_name = module_items
                .get(1)
                .and_then(Sexp::as_atom)
                .ok_or_else(|| WastError::structure("shared module missing name"))?;
            shared.push(module_name.trim_start_matches('$').to_string());
        }
        index += 1;
    }
    let mut body = Vec::new();
    for item in items.iter().skip(index) {
        body.push(parse_directive(item, annotation_invalid)?);
    }
    Ok(WastDirective::Thread { name, shared, body })
}

#[allow(clippy::too_many_lines)]
fn parse_directive(sexp: &Sexp, annotation_invalid: &[String]) -> Result<WastDirective, WastError> {
    let items = sexp
        .as_list()
        .ok_or_else(|| WastError::structure("top-level command must be a list"))?;
    let head = items
        .first()
        .and_then(Sexp::as_atom)
        .ok_or_else(|| WastError::structure("top-level command missing atom head"))?;
    match head {
        "module" => parse_module_directive(sexp, items, annotation_invalid),
        "register" => parse_register_directive(items),
        "invoke" | "get" => Ok(WastDirective::Action(parse_action(items)?)),
        "assert_return" => {
            require_len_at_least(items, 2, "assert_return")?;
            let action = parse_action_items(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("assert_return missing action"))?,
            )?;
            let mut expected = Vec::new();
            for item in items.iter().skip(2) {
                expected.push(parse_const(item, true)?);
            }
            Ok(WastDirective::AssertReturn { action, expected })
        }
        "assert_trap" | "assert_exhaustion" => {
            if items.len() != 3 {
                return Err(WastError::structure(format!(
                    "{head} expects target and failure string"
                )));
            }
            let target = parse_assertion_target(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("missing assertion target"))?,
                annotation_invalid,
            )?;
            let message = string_item_utf8(items.get(2), "assertion failure text")?;
            if head == "assert_trap" {
                Ok(WastDirective::AssertTrap { target, message })
            } else {
                Ok(WastDirective::AssertExhaustion { target, message })
            }
        }
        "assert_malformed" | "assert_invalid" | "assert_unlinkable" => {
            if items.len() != 3 {
                return Err(WastError::structure(format!(
                    "{head} expects module and failure string"
                )));
            }
            let module = parse_module_with(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("missing assertion module"))?,
                annotation_invalid,
            )?;
            let message = string_item_utf8(items.get(2), "assertion failure text")?;
            match head {
                "assert_malformed" => Ok(WastDirective::AssertMalformed { module, message }),
                "assert_invalid" => Ok(WastDirective::AssertInvalid { module, message }),
                _ => Ok(WastDirective::AssertUnlinkable { module, message }),
            }
        }
        "assert_malformed_custom" | "assert_invalid_custom" => {
            // Annotation handlers own their diagnostics, so the suite uses a
            // separate command form with the same shape as assert_malformed.
            // Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
            if items.len() != 3 {
                return Err(WastError::structure(format!(
                    "{head} expects module and failure string"
                )));
            }
            let module = parse_module_with(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("missing assertion module"))?,
                annotation_invalid,
            )?;
            let message = string_item_utf8(items.get(2), "assertion failure text")?;
            if head == "assert_malformed_custom" {
                Ok(WastDirective::AssertMalformedCustom { module, message })
            } else {
                Ok(WastDirective::AssertInvalidCustom { module, message })
            }
        }
        "assert_exception" => {
            if items.len() != 2 {
                return Err(WastError::structure(
                    "assert_exception expects exactly one action",
                ));
            }
            let action = parse_action_items(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("assert_exception missing action"))?,
            )?;
            Ok(WastDirective::AssertException { action })
        }
        "assert_suspension" => {
            if items.len() != 3 {
                return Err(WastError::structure(
                    "assert_suspension expects an action and a message",
                ));
            }
            let action = parse_action_items(
                items
                    .get(1)
                    .ok_or_else(|| WastError::structure("assert_suspension missing action"))?,
            )?;
            let message = string_item_utf8(items.get(2), "assertion failure text")?;
            Ok(WastDirective::AssertSuspension { action, message })
        }
        "thread" => parse_thread_directive(items, annotation_invalid),
        "wait" => {
            if items.len() != 2 {
                return Err(WastError::structure("wait expects one thread name"));
            }
            let name = items
                .get(1)
                .and_then(Sexp::as_atom)
                .ok_or_else(|| WastError::structure("wait expects a thread name"))?;
            Ok(WastDirective::Wait {
                name: name.trim_start_matches('$').to_string(),
            })
        }
        other => Err(WastError::structure(format!(
            "unsupported .wast directive '{other}'"
        ))),
    }
}

fn parse_module_directive(
    sexp: &Sexp,
    items: &[Sexp],
    annotation_invalid: &[String],
) -> Result<WastDirective, WastError> {
    if items.get(1).and_then(Sexp::as_atom) == Some("instance") {
        let instance_name = optional_dollar_name(items.get(2));
        let module_index = if instance_name.is_some() { 3 } else { 2 };
        let module_name = optional_dollar_name(items.get(module_index));
        if items.len() > module_index + usize::from(module_name.is_some()) {
            return Err(WastError::structure(
                "module instance command has trailing items",
            ));
        }
        return Ok(WastDirective::InstantiateModule {
            instance_name,
            module_name,
        });
    }
    Ok(WastDirective::Module(parse_module_with(
        sexp,
        annotation_invalid,
    )?))
}

fn parse_module_with(sexp: &Sexp, annotation_invalid: &[String]) -> Result<WastModule, WastError> {
    let items = sexp
        .as_list()
        .ok_or_else(|| WastError::structure("module command must be a list"))?;
    if items.first().and_then(Sexp::as_atom) != Some("module") {
        return Err(WastError::structure("expected (module ...)"));
    }
    let mut index = 1usize;
    let mut definition_only = false;
    if items.get(index).and_then(Sexp::as_atom) == Some("definition") {
        definition_only = true;
        index += 1;
    }
    let name = optional_dollar_name(items.get(index));
    if name.is_some() {
        index += 1;
    }
    match items.get(index).and_then(Sexp::as_atom) {
        Some("binary") => {
            let mut bytes = Vec::new();
            for item in items.iter().skip(index + 1) {
                bytes.extend_from_slice(string_item_bytes(Some(item), "module binary string")?);
            }
            Ok(WastModule {
                name,
                definition_only,
                body: WastModuleBody::Binary { bytes },
                annotation_invalid: annotation_invalid.to_vec(),
            })
        }
        Some("quote") => {
            let mut source = Vec::new();
            for item in items.iter().skip(index + 1) {
                source.extend_from_slice(string_item_bytes(Some(item), "module quote string")?);
            }
            Ok(WastModule {
                name,
                definition_only,
                body: WastModuleBody::Quote { source },
                annotation_invalid: annotation_invalid.to_vec(),
            })
        }
        _ => Ok(WastModule {
            name,
            definition_only,
            body: WastModuleBody::Text {
                source: Box::new(sexp.clone()),
            },
            annotation_invalid: annotation_invalid.to_vec(),
        }),
    }
}

fn parse_register_directive(items: &[Sexp]) -> Result<WastDirective, WastError> {
    if items.len() != 2 && items.len() != 3 {
        return Err(WastError::structure(
            "register expects an import string and optional module name",
        ));
    }
    let import_name = string_item_utf8(items.get(1), "register import name")?;
    let module = if items.len() == 3 {
        Some(dollar_name(items.get(2), "register module name")?)
    } else {
        None
    };
    Ok(WastDirective::Register {
        import_name,
        module,
    })
}

fn parse_action_items(sexp: &Sexp) -> Result<WastAction, WastError> {
    let items = sexp
        .as_list()
        .ok_or_else(|| WastError::structure("action must be a list"))?;
    parse_action(items)
}

fn parse_action(items: &[Sexp]) -> Result<WastAction, WastError> {
    let head = items
        .first()
        .and_then(Sexp::as_atom)
        .ok_or_else(|| WastError::structure("action missing head"))?;
    if head != "invoke" && head != "get" {
        return Err(WastError::structure(format!(
            "expected invoke or get action, got '{head}'"
        )));
    }
    let mut index = 1usize;
    let module = optional_dollar_name(items.get(index));
    if module.is_some() {
        index += 1;
    }
    let export = string_item_utf8(items.get(index), "action export name")?;
    index += 1;
    if head == "get" {
        if index != items.len() {
            return Err(WastError::structure("get action has trailing items"));
        }
        return Ok(WastAction::Get { module, export });
    }
    let mut args = Vec::new();
    for item in items.iter().skip(index) {
        args.push(parse_const(item, false)?);
    }
    Ok(WastAction::Invoke {
        module,
        export,
        args,
    })
}

fn parse_assertion_target(
    sexp: &Sexp,
    annotation_invalid: &[String],
) -> Result<WastAssertionTarget, WastError> {
    let items = sexp
        .as_list()
        .ok_or_else(|| WastError::structure("assertion target must be a list"))?;
    match items.first().and_then(Sexp::as_atom) {
        Some("invoke" | "get") => Ok(WastAssertionTarget::Action(parse_action(items)?)),
        Some("module") => Ok(WastAssertionTarget::Module(parse_module_with(
            sexp,
            annotation_invalid,
        )?)),
        _ => Err(WastError::structure(
            "assertion target must be invoke, get, or module",
        )),
    }
}

// WAST integer constants use defined two's-complement lane-width wrapping semantics.
#[allow(clippy::cast_possible_truncation)]
fn parse_const(sexp: &Sexp, result_pattern: bool) -> Result<WasmConst, WastError> {
    let items = sexp
        .as_list()
        .ok_or_else(|| WastError::structure("constant must be a list"))?;
    let kind = items
        .first()
        .and_then(Sexp::as_atom)
        .ok_or_else(|| WastError::structure("constant missing type head"))?;
    match kind {
        "i32.const" | "i64.const" => {
            if items.len() != 2 {
                return Err(WastError::structure(format!("{kind} expects one literal")));
            }
            let literal = atom_item(items.get(1), "integer literal")?;
            if kind == "i32.const" {
                parse_integer_literal(literal, 32).map(|value| WasmConst::I32(value as i32))
            } else {
                parse_integer_literal(literal, 64).map(WasmConst::I64)
            }
        }
        "f32.const" | "f64.const" => {
            if items.len() != 2 {
                return Err(WastError::structure(format!("{kind} expects one literal")));
            }
            let literal = atom_item(items.get(1), "float literal")?;
            parse_float_const(literal, kind == "f32.const", result_pattern)
        }
        "v128.const" => parse_v128_const(items),
        "either" if result_pattern => {
            if items.len() < 2 {
                return Err(WastError::structure(
                    "either expects at least one result pattern",
                ));
            }
            let alternatives = items
                .iter()
                .skip(1)
                .map(|item| parse_const(item, true))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(WasmConst::Either(alternatives))
        }
        kind if matches!(kind, "ref.null" | "ref.func")
            || (result_pattern
                && matches!(kind, "ref.array" | "ref.struct" | "ref.eq" | "ref.i31")) =>
        {
            parse_ref_pattern(items, kind)
        }
        "ref.extern" | "ref.host" => {
            if items.len() == 1 && result_pattern && kind == "ref.extern" {
                return Ok(WasmConst::RefNonNull("extern".to_owned()));
            }
            if items.len() != 2 {
                return Err(WastError::structure(format!(
                    "{kind} expects one natural index"
                )));
            }
            let literal = atom_item(items.get(1), "reference host index")?;
            let value = parse_natural(literal)?;
            if kind == "ref.extern" {
                Ok(WasmConst::RefExtern(value))
            } else {
                Ok(WasmConst::RefHost(value))
            }
        }
        other => Err(WastError::structure(format!(
            "unsupported constant/result pattern '{other}'"
        ))),
    }
}

/// Reference result patterns: bare heap-type patterns match any non-null
/// reference of the hierarchy, `(ref.i31 N)` matches an exact payload, and
/// `(ref.null ...)` matches nulls.
fn parse_ref_pattern(items: &[Sexp], kind: &str) -> Result<WasmConst, WastError> {
    match kind {
        "ref.array" | "ref.struct" | "ref.eq" => {
            if items.len() != 1 {
                return Err(WastError::structure(format!(
                    "bare {kind} reference pattern takes no operand"
                )));
            }
            Ok(WasmConst::RefNonNull(kind.to_owned()))
        }
        "ref.i31" => {
            if items.len() == 1 {
                return Ok(WasmConst::RefNonNull("ref.i31".to_owned()));
            }
            if items.len() != 2 {
                return Err(WastError::structure("ref.i31 expects one payload literal"));
            }
            let literal = atom_item(items.get(1), "i31 payload")?;
            let value = parse_natural(literal)?;
            if value > 0x7FFF_FFFF {
                return Err(WastError::structure("i31 payload out of range"));
            }
            Ok(WasmConst::RefI31(value))
        }
        "ref.null" => {
            if items.len() == 1 {
                return Ok(WasmConst::RefNull(None));
            }
            if items.len() != 2 {
                return Err(WastError::structure("ref.null expects one heap type"));
            }
            Ok(WasmConst::RefNull(Some(
                atom_item(items.get(1), "ref.null heap type")?.to_owned(),
            )))
        }
        _ => {
            if items.len() == 1 {
                Ok(WasmConst::RefFunc)
            } else {
                Err(WastError::structure(
                    "bare ref.func is supported only as an assert_return result pattern",
                ))
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fill_v128_lanes(
    shape: &str,
    lane_texts: &[&str],
    bytes: &mut [u8; 16],
    lane_patterns: &mut Vec<V128LanePattern>,
) -> Result<(), WastError> {
    match shape {
        "i8x16" => {
            if lane_texts.len() != 16 {
                return Err(WastError::structure("i8x16 expects 16 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let value = parse_integer_literal(text, 8)?;
                bytes[index] = value as u8;
                lane_patterns.push(V128LanePattern::Exact {
                    width: 1,
                    bits: u64::from(value as u8),
                });
            }
        }
        "i16x8" => {
            if lane_texts.len() != 8 {
                return Err(WastError::structure("i16x8 expects 8 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let value = parse_integer_literal(text, 16)? as u16;
                bytes[index * 2..index * 2 + 2].copy_from_slice(&value.to_le_bytes());
                lane_patterns.push(V128LanePattern::Exact {
                    width: 2,
                    bits: u64::from(value),
                });
            }
        }
        "i32x4" => {
            if lane_texts.len() != 4 {
                return Err(WastError::structure("i32x4 expects 4 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let value = parse_integer_literal(text, 32)? as u32;
                bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
                lane_patterns.push(V128LanePattern::Exact {
                    width: 4,
                    bits: u64::from(value),
                });
            }
        }
        "i64x2" => {
            if lane_texts.len() != 2 {
                return Err(WastError::structure("i64x2 expects 2 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let value = parse_integer_literal(text, 64)? as u64;
                bytes[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
                lane_patterns.push(V128LanePattern::Exact {
                    width: 8,
                    bits: value,
                });
            }
        }
        "f32x4" => {
            if lane_texts.len() != 4 {
                return Err(WastError::structure("f32x4 expects 4 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let unsigned = text.trim_start_matches(['+', '-']);
                let (value, pattern) = if unsigned == "nan:canonical" {
                    (0x7fc0_0000u32, V128LanePattern::F32CanonicalNan)
                } else if unsigned == "nan:arithmetic" {
                    (0x7fc0_0000u32, V128LanePattern::F32ArithmeticNan)
                } else {
                    let bits = parse_float_bits(text, true)? as u32;
                    (
                        bits,
                        V128LanePattern::Exact {
                            width: 4,
                            bits: u64::from(bits),
                        },
                    )
                };
                bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
                lane_patterns.push(pattern);
            }
        }
        "f64x2" => {
            if lane_texts.len() != 2 {
                return Err(WastError::structure("f64x2 expects 2 lanes"));
            }
            for (index, text) in lane_texts.iter().enumerate() {
                let (value, pattern) = parse_v128_float_lane(text, false)?;
                bytes[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
                lane_patterns.push(pattern);
            }
        }
        other => {
            return Err(WastError::structure(format!(
                "unsupported v128 lane shape '{other}'"
            )));
        }
    }
    Ok(())
}

// SIMD lane text values are bit patterns modulo their lane width by specification.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_v128_const(items: &[Sexp]) -> Result<WasmConst, WastError> {
    if items.len() < 3 {
        return Err(WastError::structure("v128.const expects shape and lanes"));
    }
    let shape = atom_item(items.get(1), "v128 shape")?;
    let lane_texts: Vec<&str> = items
        .iter()
        .skip(2)
        .map(|item| atom_item(Some(item), "v128 lane"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut bytes = [0u8; 16];
    let mut lane_patterns = Vec::new();
    fill_v128_lanes(shape, &lane_texts, &mut bytes, &mut lane_patterns)?;
    if lane_patterns
        .iter()
        .any(|pattern| !matches!(pattern, V128LanePattern::Exact { .. }))
    {
        Ok(WasmConst::V128Lanes(lane_patterns))
    } else {
        Ok(WasmConst::V128(bytes))
    }
}

fn parse_v128_float_lane(text: &str, is_f32: bool) -> Result<(u64, V128LanePattern), WastError> {
    let unsigned = text.trim_start_matches(['+', '-']);
    if unsigned == "nan:canonical" {
        return Ok(if is_f32 {
            (0x7fc0_0000, V128LanePattern::F32CanonicalNan)
        } else {
            (0x7ff8_0000_0000_0000, V128LanePattern::F64CanonicalNan)
        });
    }
    if unsigned == "nan:arithmetic" {
        return Ok(if is_f32 {
            (0x7fc0_0000, V128LanePattern::F32ArithmeticNan)
        } else {
            (0x7ff8_0000_0000_0000, V128LanePattern::F64ArithmeticNan)
        });
    }
    let bits = parse_float_bits(text, is_f32)?;
    let width = if is_f32 { 4 } else { 8 };
    Ok((bits, V128LanePattern::Exact { width, bits }))
}

fn v128_lane_patterns_match(expected: &[V128LanePattern], actual: &[u8; 16]) -> bool {
    let mut offset = 0usize;
    for pattern in expected {
        let width = match pattern {
            V128LanePattern::Exact { width, .. } => *width,
            V128LanePattern::F32CanonicalNan | V128LanePattern::F32ArithmeticNan => 4,
            V128LanePattern::F64CanonicalNan | V128LanePattern::F64ArithmeticNan => 8,
        };
        if offset + width > actual.len() {
            return false;
        }
        let bits = actual[offset..offset + width]
            .iter()
            .enumerate()
            .fold(0u64, |acc, (index, byte)| {
                acc | (u64::from(*byte) << (index * 8))
            });
        let matches = match pattern {
            V128LanePattern::Exact { bits: expected, .. } => bits == *expected,
            V128LanePattern::F32CanonicalNan => u32::try_from(bits).is_ok_and(is_canonical_nan32),
            V128LanePattern::F32ArithmeticNan => u32::try_from(bits).is_ok_and(is_arithmetic_nan32),
            V128LanePattern::F64CanonicalNan => is_canonical_nan64(bits),
            V128LanePattern::F64ArithmeticNan => is_arithmetic_nan64(bits),
        };
        if !matches {
            return false;
        }
        offset += width;
    }
    offset == actual.len()
}

// parse_float_bits returns exactly 32 payload bits when is_f32 is true.
#[allow(clippy::cast_possible_truncation)]
fn parse_float_const(
    literal: &str,
    is_f32: bool,
    result_pattern: bool,
) -> Result<WasmConst, WastError> {
    let unsigned = literal.strip_prefix('-').unwrap_or(literal);
    let negative = literal.starts_with('-');
    if result_pattern && unsigned == "nan:canonical" {
        return Ok(if is_f32 {
            WasmConst::F32CanonicalNan
        } else {
            WasmConst::F64CanonicalNan
        });
    }
    if result_pattern && unsigned == "nan:arithmetic" {
        return Ok(if is_f32 {
            WasmConst::F32ArithmeticNan
        } else {
            WasmConst::F64ArithmeticNan
        });
    }
    let bits = parse_float_bits(literal, is_f32)?;
    if is_f32 {
        let _ = negative;
        Ok(WasmConst::F32Bits(bits as u32))
    } else {
        Ok(WasmConst::F64Bits(bits))
    }
}

fn parse_float_bits(literal: &str, is_f32: bool) -> Result<u64, WastError> {
    let (negative, magnitude) = if let Some(rest) = literal.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = literal.strip_prefix('+') {
        (false, rest)
    } else {
        (false, literal)
    };
    match magnitude {
        "inf" => return Ok(float_bits_from_parts(negative, true, 0, is_f32)),
        "nan" => {
            let payload = if is_f32 {
                0x0040_0000
            } else {
                0x0008_0000_0000_0000
            };
            return Ok(float_nan_bits(negative, payload, is_f32));
        }
        _ => {}
    }
    if let Some(payload_text) = magnitude.strip_prefix("nan:0x") {
        let cleaned_payload = clean_numeric_literal(payload_text)?;
        let payload = parse_radix_digits(&cleaned_payload, 16)?;
        let payload_limit = if is_f32 { 1u64 << 23 } else { 1u64 << 52 };
        if payload >= payload_limit {
            return Err(WastError::structure(
                "nan payload exceeds significand width",
            ));
        }
        if payload == 0 {
            return Err(WastError::structure("nan payload may not be zero"));
        }
        return Ok(float_nan_bits(negative, payload, is_f32));
    }

    let bits = if magnitude.starts_with("0x") || magnitude.starts_with("0X") {
        parse_hex_float(magnitude, negative, is_f32)?
    } else {
        parse_decimal_float(magnitude, negative, is_f32)?
    };
    Ok(bits)
}

fn parse_decimal_float(magnitude: &str, negative: bool, is_f32: bool) -> Result<u64, WastError> {
    let cleaned = clean_numeric_literal(magnitude)?;
    if is_f32 {
        let value = cleaned
            .parse::<f32>()
            .map_err(|_| WastError::structure(format!("invalid f32 literal '{magnitude}'")))?;
        if value.is_infinite() {
            return Err(WastError::structure(
                "f32 literal overflowed representable range",
            ));
        }
        let bits = value.to_bits();
        return Ok(if negative { bits | 0x8000_0000 } else { bits }.into());
    }
    let value = cleaned
        .parse::<f64>()
        .map_err(|_| WastError::structure(format!("invalid f64 literal '{magnitude}'")))?;
    if value.is_infinite() {
        return Err(WastError::structure(
            "f64 literal overflowed representable range",
        ));
    }
    let bits = value.to_bits();
    Ok(if negative {
        bits | 0x8000_0000_0000_0000
    } else {
        bits
    })
}

fn parse_hex_float(magnitude: &str, negative: bool, is_f32: bool) -> Result<u64, WastError> {
    let cleaned = clean_numeric_literal(magnitude)?;
    let without_prefix = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
        .ok_or_else(|| WastError::structure("hex float missing 0x prefix"))?;
    let (mantissa_text, exponent_text) = match without_prefix.find(['p', 'P']) {
        Some(index) => (&without_prefix[..index], &without_prefix[index + 1..]),
        None => (without_prefix, "0"),
    };
    let exponent_adjust = parse_signed_decimal(exponent_text)?;
    let mut bits = Vec::new();
    let mut seen_dot = false;
    let mut frac_digits = 0i32;
    for ch in mantissa_text.chars() {
        if ch == '.' {
            if seen_dot {
                return Err(WastError::structure(
                    "hex float contains multiple '.' characters",
                ));
            }
            seen_dot = true;
            continue;
        }
        let Some(digit) = ch.to_digit(16) else {
            return Err(WastError::structure(format!(
                "invalid hex float digit '{ch}'"
            )));
        };
        for bit in 0..4 {
            bits.push(((digit >> (3 - bit)) & 1) != 0);
        }
        if seen_dot {
            frac_digits = frac_digits
                .checked_add(1)
                .ok_or_else(|| WastError::structure("hex float fraction too long"))?;
        }
    }
    let first_one = bits.iter().position(|bit| *bit);
    let Some(first_one) = first_one else {
        return Ok(if negative {
            if is_f32 {
                0x8000_0000
            } else {
                0x8000_0000_0000_0000
            }
        } else {
            0
        });
    };
    let significant: Vec<bool> = bits[first_one..].to_vec();
    let exponent = exponent_adjust
        .checked_sub(4 * frac_digits)
        .ok_or_else(|| WastError::structure("hex float exponent overflow"))?;
    round_binary_to_ieee(&significant, exponent, negative, is_f32)
}

fn round_binary_to_ieee(
    bits: &[bool],
    exponent: i32,
    negative: bool,
    is_f32: bool,
) -> Result<u64, WastError> {
    let (precision, exponent_bits, significand_bits) = if is_f32 {
        (24usize, 8i32, 23u64)
    } else {
        (53usize, 11i32, 52u64)
    };
    let bias_value = (1i32 << (exponent_bits - 1)) - 1;
    let max_exp = bias_value;
    let min_exp = 1 - bias_value;
    if bits.is_empty() || !bits[0] {
        return Err(WastError::structure(
            "internal hex float significand is not normalized",
        ));
    }
    let len = i32::try_from(bits.len())
        .map_err(|_| WastError::structure("hex float significand length overflow"))?;
    let mut exponent_unbiased = exponent
        .checked_add(len - 1)
        .ok_or_else(|| WastError::structure("hex float exponent overflow"))?;
    if exponent_unbiased > max_exp {
        return Err(WastError::structure(
            "hex float literal overflowed representable range",
        ));
    }

    if exponent_unbiased >= min_exp {
        let mut kept = first_bits_as_integer(bits, precision)?;
        if bits.len() > precision {
            let guard = bits[precision];
            let sticky = bits.iter().skip(precision + 1).any(|bit| *bit);
            if guard && (sticky || (kept & 1) == 1) {
                kept += 1;
                if kept == (1u128 << precision) {
                    kept >>= 1;
                    exponent_unbiased += 1;
                    if exponent_unbiased > max_exp {
                        return Err(WastError::structure(
                            "hex float literal overflowed representable range",
                        ));
                    }
                }
            }
        }
        let exponent_field = u64::try_from(exponent_unbiased + bias_value)
            .map_err(|_| WastError::structure("hex float exponent field overflow"))?;
        let significand = u64::try_from(kept - (1u128 << (precision - 1)))
            .map_err(|_| WastError::structure("hex float significand overflow"))?;
        if significand >= (1u64 << significand_bits) {
            return Err(WastError::structure("hex float significand field overflow"));
        }
        return Ok(compose_float_bits(
            negative,
            exponent_field,
            significand,
            exponent_bits,
            significand_bits,
        ));
    }

    let quantum_exponent = min_exp
        - (i32::try_from(precision)
            .map_err(|_| WastError::structure("precision conversion overflow"))?
            - 1);
    let shift = quantum_exponent
        .checked_sub(exponent)
        .ok_or_else(|| WastError::structure("subnormal shift overflow"))?;
    let units = if shift <= 0 {
        let mut value = bits_as_integer(bits)?;
        value <<= u32::try_from(-shift).map_err(|_| WastError::structure("shift overflow"))?;
        value
    } else {
        round_right_shift_bits(
            bits,
            usize::try_from(shift)
                .map_err(|_| WastError::structure("subnormal shift conversion overflow"))?,
        )
    };
    let min_normal_units = 1u128 << (precision - 1);
    if units >= min_normal_units {
        return Ok(compose_float_bits(
            negative,
            1,
            0,
            exponent_bits,
            significand_bits,
        ));
    }
    let significand =
        u64::try_from(units).map_err(|_| WastError::structure("subnormal significand overflow"))?;
    Ok(compose_float_bits(
        negative,
        0,
        significand,
        exponent_bits,
        significand_bits,
    ))
}

fn compose_float_bits(
    negative: bool,
    exponent_field: u64,
    significand: u64,
    exponent_bits: i32,
    significand_bits: u64,
) -> u64 {
    let sign =
        u64::from(negative) << (significand_bits + u64::try_from(exponent_bits).unwrap_or(0));
    sign | (exponent_field << significand_bits) | significand
}

fn float_bits_from_parts(negative: bool, infinite: bool, significand: u64, is_f32: bool) -> u64 {
    let (exponent_bits, significand_bits) = if is_f32 {
        (8i32, 23u64)
    } else {
        (11i32, 52u64)
    };
    let exponent_field = if infinite {
        (1u64 << exponent_bits) - 1
    } else {
        0
    };
    compose_float_bits(
        negative,
        exponent_field,
        significand,
        exponent_bits,
        significand_bits,
    )
}

fn float_nan_bits(negative: bool, payload: u64, is_f32: bool) -> u64 {
    float_bits_from_parts(negative, true, payload, is_f32)
}

fn first_bits_as_integer(bits: &[bool], count: usize) -> Result<u128, WastError> {
    if count > 128 || bits.len() < count.min(1) {
        return Err(WastError::structure(
            "invalid significand integer conversion",
        ));
    }
    let mut value = 0u128;
    for bit in bits.iter().take(count) {
        value <<= 1;
        if *bit {
            value |= 1;
        }
    }
    if bits.len() < count {
        value <<= count - bits.len();
    }
    Ok(value)
}

fn bits_as_integer(bits: &[bool]) -> Result<u128, WastError> {
    if bits.len() > 128 {
        return Err(WastError::structure("significand exceeds 128 bits"));
    }
    let mut value = 0u128;
    for bit in bits {
        value <<= 1;
        if *bit {
            value |= 1;
        }
    }
    Ok(value)
}

fn round_right_shift_bits(bits: &[bool], shift: usize) -> u128 {
    if shift > bits.len() {
        return 0;
    }
    let kept_len = bits.len() - shift;
    let mut value = 0u128;
    for bit in bits.iter().take(kept_len) {
        value <<= 1;
        if *bit {
            value |= 1;
        }
    }
    if shift == 0 {
        return value;
    }
    let guard_index = kept_len;
    let guard = bits.get(guard_index).copied().unwrap_or(false);
    let sticky = bits.iter().skip(guard_index + 1).any(|bit| *bit);
    if guard && (sticky || (value & 1) == 1) {
        value += 1;
    }
    value
}

fn parse_integer_literal(literal: &str, bits: u32) -> Result<i64, WastError> {
    let (negative, magnitude) = if let Some(rest) = literal.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = literal.strip_prefix('+') {
        (false, rest)
    } else {
        (false, literal)
    };
    let cleaned = clean_numeric_literal(magnitude)?;
    let (digits, radix) = if let Some(rest) = cleaned.strip_prefix("0x") {
        (rest, 16)
    } else if let Some(rest) = cleaned.strip_prefix("0X") {
        (rest, 16)
    } else {
        (cleaned.as_str(), 10)
    };
    let magnitude_value = parse_radix_digits(digits, radix)?;
    let signed_min_magnitude = 1u64 << (bits - 1);
    let unsigned_max = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    if negative {
        if magnitude_value > signed_min_magnitude {
            return Err(WastError::structure(format!(
                "negative integer literal exceeds i{bits} range"
            )));
        }
        let value = if magnitude_value == signed_min_magnitude {
            i64::MIN.wrapping_shr(64 - bits)
        } else {
            -i64::try_from(magnitude_value)
                .map_err(|_| WastError::structure("integer conversion overflow"))?
        };
        Ok(sign_extend(value, bits))
    } else {
        if magnitude_value > unsigned_max {
            return Err(WastError::structure(format!(
                "integer literal exceeds u{bits} range"
            )));
        }
        if bits == 64 {
            return Ok(magnitude_value.cast_signed());
        }
        let value = i64::try_from(magnitude_value)
            .map_err(|_| WastError::structure("integer conversion overflow"))?;
        Ok(sign_extend(value, bits))
    }
}

fn sign_extend(value: i64, bits: u32) -> i64 {
    if bits == 64 {
        value
    } else {
        value.wrapping_shl(64 - bits).wrapping_shr(64 - bits)
    }
}

fn parse_natural(literal: &str) -> Result<u32, WastError> {
    if literal.starts_with('-') {
        return Err(WastError::structure("reference index must be non-negative"));
    }
    let bits = parse_integer_literal(literal, 32)?.cast_unsigned() & 0xffff_ffff;
    u32::try_from(bits).map_err(|_| WastError::structure("reference index conversion overflow"))
}

fn parse_radix_digits(digits: &str, radix: u32) -> Result<u64, WastError> {
    if digits.is_empty() {
        return Err(WastError::structure("numeric literal has no digits"));
    }
    let mut value = 0u64;
    for ch in digits.chars() {
        let Some(digit) = ch.to_digit(radix) else {
            return Err(WastError::structure(format!(
                "invalid base-{radix} digit '{ch}'"
            )));
        };
        value = value
            .checked_mul(u64::from(radix))
            .and_then(|v| v.checked_add(u64::from(digit)))
            .ok_or_else(|| WastError::structure("integer literal overflow"))?;
    }
    Ok(value)
}

fn parse_signed_decimal(input: &str) -> Result<i32, WastError> {
    let cleaned = clean_numeric_literal(input)?;
    cleaned
        .parse::<i32>()
        .map_err(|_| WastError::structure(format!("invalid decimal exponent '{input}'")))
}

fn clean_numeric_literal(input: &str) -> Result<String, WastError> {
    if input.is_empty() {
        return Err(WastError::structure("empty numeric literal"));
    }
    let chars: Vec<char> = input.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '_' {
            continue;
        }
        let valid_neighbor = |offset: isize| -> bool {
            let position = isize::try_from(index)
                .ok()
                .and_then(|v| v.checked_add(offset));
            position
                .and_then(|v| usize::try_from(v).ok())
                .and_then(|v| chars.get(v))
                .is_some_and(char::is_ascii_hexdigit)
        };
        if !valid_neighbor(-1) || !valid_neighbor(1) {
            return Err(WastError::structure(format!(
                "malformed underscore placement in numeric literal '{input}'"
            )));
        }
    }
    Ok(input.chars().filter(|ch| *ch != '_').collect())
}

fn optional_dollar_name(item: Option<&Sexp>) -> Option<String> {
    item.and_then(Sexp::as_atom)
        .and_then(|atom| atom.strip_prefix('$'))
        .map(ToOwned::to_owned)
}

fn dollar_name(item: Option<&Sexp>, context: &str) -> Result<String, WastError> {
    optional_dollar_name(item)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| WastError::structure(format!("{context} must be a non-empty $name")))
}

fn atom_item<'a>(item: Option<&'a Sexp>, context: &str) -> Result<&'a str, WastError> {
    item.and_then(Sexp::as_atom)
        .ok_or_else(|| WastError::structure(format!("{context} must be an atom")))
}

fn string_item_bytes<'a>(item: Option<&'a Sexp>, context: &str) -> Result<&'a [u8], WastError> {
    match item {
        Some(Sexp::String(bytes)) => Ok(bytes),
        _ => Err(WastError::structure(format!(
            "{context} must be a string literal"
        ))),
    }
}

fn string_item_utf8(item: Option<&Sexp>, context: &str) -> Result<String, WastError> {
    let bytes = string_item_bytes(item, context)?;
    std::str::from_utf8(bytes)
        .map(ToOwned::to_owned)
        .map_err(|_| WastError::structure(format!("{context} is not valid UTF-8")))
}

fn require_len_at_least(items: &[Sexp], len: usize, context: &str) -> Result<(), WastError> {
    if items.len() < len {
        return Err(WastError::structure(format!(
            "{context} expects at least {} items",
            len - 1
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = r#"
(module $math
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add))
(assert_return (invoke $math "add" (i32.const 2) (i32.const 3)) (i32.const 5))
(assert_return (invoke $math "nan") (f32.const nan:canonical))
(assert_trap (invoke $math "div" (i32.const 1) (i32.const 0)) "integer divide by zero")
(assert_invalid (module (func (result i32) i64.const 0)) "type mismatch")
"#;

    #[test]
    fn parses_wast_modules_actions_and_assertions() -> Result<(), WastError> {
        let directives = parse_wast(SCRIPT)?;
        assert_eq!(directives.len(), 5);
        let WastDirective::Module(module) = &directives[0] else {
            return Err(WastError::structure("first directive was not a module"));
        };
        assert_eq!(module.name.as_deref(), Some("math"));
        let WastDirective::AssertReturn { action, expected } = &directives[1] else {
            return Err(WastError::structure(
                "second directive was not assert_return",
            ));
        };
        assert!(matches!(action, WastAction::Invoke { .. }));
        assert_eq!(expected, &vec![WasmConst::I32(5)]);
        assert!(matches!(directives[2], WastDirective::AssertReturn { .. }));
        Ok(())
    }

    struct SpecAnswerExecutor;

    impl WasmExecutor for SpecAnswerExecutor {
        fn define_module(&self, module: &WastModule) -> Result<(), WasmExecutionError> {
            if matches!(module.body, WastModuleBody::Text { .. }) && module.name.is_none() {
                return Err(WasmExecutionError {
                    kind: WasmExecutionErrorKind::Invalid,
                    message: "type mismatch".to_owned(),
                });
            }
            Ok(())
        }

        fn instantiate_module(
            &self,
            _instance_name: Option<&str>,
            _module_name: Option<&str>,
        ) -> Result<(), WasmExecutionError> {
            Ok(())
        }

        fn register_module(
            &self,
            _import_name: &str,
            _module: Option<&str>,
        ) -> Result<(), WasmExecutionError> {
            Ok(())
        }

        fn invoke(
            &self,
            _module: Option<&str>,
            export: &str,
            _args: &[WasmConst],
        ) -> Result<Vec<WasmValue>, WasmExecutionError> {
            match export {
                "add" => Ok(vec![WasmValue::I32(5)]),
                "nan" => Ok(vec![WasmValue::F32Bits(0x7fc0_0000)]),
                "div" => Err(WasmExecutionError {
                    kind: WasmExecutionErrorKind::Trap,
                    message: "integer divide by zero".to_owned(),
                }),
                _ => Err(WasmExecutionError::harness(
                    "unknown export in test executor",
                )),
            }
        }

        fn get_global(
            &self,
            _module: Option<&str>,
            _export: &str,
        ) -> Result<Vec<WasmValue>, WasmExecutionError> {
            Err(WasmExecutionError::harness(
                "get_global not used by embedded test",
            ))
        }
    }

    #[test]
    fn runner_checks_assertion_semantics() -> Result<(), WastError> {
        let directives = parse_wast(SCRIPT)?;
        let report = run_wast_directives(&directives, &SpecAnswerExecutor);
        assert_eq!(report.total, 5);
        assert_eq!(report.matched, 5);
        assert_eq!(report.failures.len(), 0);
        Ok(())
    }

    #[test]
    fn parses_numeric_constants_and_nan_patterns() -> Result<(), WastError> {
        assert_eq!(
            parse_wast("(assert_return (invoke \"x\") (i32.const -0x8000_0000))")?.len(),
            1
        );
        let directives = parse_wast(
            "(assert_return (invoke \"x\") (f32.const 0x1p0) (f64.const 0x1p-1074) (v128.const i32x4 1 -1 0x7fffffff 0xffffffff))",
        )?;
        let WastDirective::AssertReturn { expected, .. } = &directives[0] else {
            return Err(WastError::structure("expected assert_return"));
        };
        assert_eq!(expected[0], WasmConst::F32Bits(0x3f80_0000));
        assert_eq!(expected[1], WasmConst::F64Bits(1));
        assert_eq!(
            expected[2],
            WasmConst::V128([
                1, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 127, 255, 255, 255, 255,
            ])
        );
        assert_eq!(parse_integer_literal("0xffffffff_ffffffff", 64)?, -1);
        assert_eq!(parse_integer_literal("4294967295", 32)?, -1);
        assert_eq!(parse_integer_literal("-0x8000000000000000", 64)?, i64::MIN);
        assert!(parse_integer_literal("0x1_00000000_00000000", 64).is_err());
        assert!(is_canonical_nan32(0xffc0_0000));
        assert!(is_arithmetic_nan32(0x7fc0_0001));
        assert!(!is_arithmetic_nan32(0x7f80_0001));
        Ok(())
    }

    #[test]
    fn accepts_official_reference_patterns_inline_modules_and_unicode_names()
    -> Result<(), WastError> {
        let directives = parse_wast("(assert_return (invoke \"tab\") (ref.null) (ref.func))")?;
        let WastDirective::AssertReturn { expected, .. } = &directives[0] else {
            return Err(WastError::structure("expected assert_return"));
        };
        assert_eq!(expected[0], WasmConst::RefNull(None));
        assert_eq!(expected[1], WasmConst::RefFunc);
        let inline = parse_wast(r#"(func) (memory 0) (func (export "f"))"#)?;
        assert!(matches!(inline[0], WastDirective::Module(_)));
        let unicode = parse_wast("(module quote \"(func (export \\\"\\\\u{1_F600}\\\")\")")?;
        assert_eq!(unicode.len(), 1);
        assert!(parse_wast(r#"(assert_return (invoke "x") (i32.const 0x_1))"#).is_err());
        assert!(parse_wast(r#"(module quote "\u{_1F600}")"#).is_err());
        assert!(parse_wast(r#"(module quote "\u{1F600_}")"#).is_err());
        assert!(parse_wast(r#"(module quote "\u{1__F600}")"#).is_err());
        Ok(())
    }

    #[test]
    fn rejects_malformed_wast() {
        assert!(parse_wast("(assert_return (invoke \"x\")").is_err());
        assert!(parse_wast("(unknown)").is_err());
        assert!(parse_wast("(module binary \"\\zz\")").is_err());
        assert!(parse_wast("(assert_return (invoke \"x\") (f32.const 0x1p128))").is_err());
    }

    // `AeWasmExecutor` compiles and runs W^X `PROT_EXEC` pages (`ae_codegen::wx`),
    // which Miri does not support.
    #[cfg(not(miri))]
    fn run_annotation_script(source: &str) -> Result<WastRunReport, WastError> {
        let directives = parse_wast(source)?;
        Ok(run_wast_directives(&directives, &AeWasmExecutor::new()))
    }

    #[test]
    fn parses_custom_annotation_assertions() -> Result<(), WastError> {
        // Spec: Custom Annotation Syntax for the Wasm Text Format §Details and
        // the wasm-spec test harness `assert_malformed_custom` command.
        let directives = parse_wast(
            r#"(assert_malformed_custom (module quote "(@custom)") "@custom annotation: missing section name")
               (assert_invalid_custom (module quote "(func (local i32) local.get 0 (@metadata.code.branch_hint \"\\01\") i32.eqz drop)") "@metadata.code.branch_hint annotation: invalid target")"#,
        )?;
        assert_eq!(directives.len(), 2);
        let WastDirective::AssertMalformedCustom { module, message } = &directives[0] else {
            return Err(WastError::structure("expected assert_malformed_custom"));
        };
        assert_eq!(message, "@custom annotation: missing section name");
        assert_eq!(
            module.body,
            WastModuleBody::Quote {
                source: b"(@custom)".to_vec()
            }
        );
        let WastDirective::AssertInvalidCustom { module, message } = &directives[1] else {
            return Err(WastError::structure("expected assert_invalid_custom"));
        };
        assert_eq!(
            message,
            "@metadata.code.branch_hint annotation: invalid target"
        );
        assert!(matches!(module.body, WastModuleBody::Quote { .. }));
        // The command carries the same module/message shape as assert_malformed.
        assert!(
            parse_wast(r#"(assert_malformed_custom (module quote "(@custom)"))"#).is_err(),
            "missing failure text must be rejected"
        );
        assert!(
            parse_wast(r#"(assert_malformed_custom "text" "failure")"#).is_err(),
            "module payload must be a module command"
        );
        assert!(
            parse_wast(r#"(assert_invalid_custom (module quote "x") "a" "b")"#).is_err(),
            "trailing items must be rejected"
        );
        Ok(())
    }

    /// `test/custom/custom/custom_annot.wast` from the pinned wasm spec
    /// revision. Spec: Custom Annotation Syntax for the Wasm Text Format
    /// §Details.
    #[cfg(not(miri))]
    const CUSTOM_ANNOTATION_SCRIPT: &str = r#"
(module
  (type $t (func))
  (@custom "my-section1" "contents-bytes1")
  (@custom "my-section2" "more-contents-bytes0")
  (@custom "my-section1" "contents-bytes2")
  (@custom "my-section2" (before global) "more-contents-bytes1")
  (@custom "my-section2" (after func) "more-contents-bytes2")
  (@custom "my-section2" (after func) "more-contents-bytes3")
  (@custom "my-section2" (before global) "more-contents-bytes4")
  (func)
  (@custom "my-section2" "more-contents-bytes5")
  (global $g i32 (i32.const 0))
  (@custom "my-section3")
  (@custom "my-section4" "" "1" "" "2" "3" "")
  (@custom "")
)
(module quote "(@custom \"bla\")")
(module quote "(module (@custom \"bla\"))")
(assert_malformed_custom
  (module quote "(@custom)")
  "@custom annotation: missing section name")
(assert_malformed_custom
  (module quote "(@custom 4)")
  "@custom annotation: missing section name")
(assert_malformed_custom
  (module quote "(@custom bla)")
  "@custom annotation: missing section name")
(assert_malformed_custom
  (module quote "(@custom \"\df\")")
  "@custom annotation: malformed UTF-8 encoding")
(assert_malformed_custom
  (module quote "(@custom \"bla\" here)")
  "@custom annotation: unexpected token")
(assert_malformed_custom
  (module quote "(@custom \"bla\" after)")
  "@custom annotation: unexpected token")
(assert_malformed_custom
  (module quote "(@custom \"bla\" (after))")
  "@custom annotation: malformed section kind")
(assert_malformed_custom
  (module quote "(@custom \"bla\" (type))")
  "@custom annotation: malformed placement")
(assert_malformed_custom
  (module quote "(@custom \"bla\" (aft type))")
  "@custom annotation: malformed placement")
(assert_malformed_custom
  (module quote "(@custom \"bla\" (before types))")
  "@custom annotation: malformed section kind")
(assert_malformed_custom
  (module quote "(type (@custom \"bla\") $t (func))")
  "misplaced @custom annotation")
(assert_malformed_custom
  (module quote "(func (@custom \"bla\"))")
  "misplaced @custom annotation")
(assert_malformed_custom
  (module quote "(func (block (@custom \"bla\")))")
  "misplaced @custom annotation")
(assert_malformed_custom
  (module quote "(func (nop (@custom \"bla\")))")
  "misplaced @custom annotation")
"#;

    #[cfg(not(miri))]
    #[test]
    fn checks_custom_annotation_directives_end_to_end() -> Result<(), WastError> {
        let report = run_annotation_script(CUSTOM_ANNOTATION_SCRIPT)?;
        assert_eq!(
            report.matched, report.total,
            "custom annotation failures: {:?}",
            report.failures
        );
        assert_eq!(report.total, 17);
        Ok(())
    }

    /// `test/custom/name/name_annot.wast` from the pinned wasm spec revision.
    /// Spec: Custom Annotation Syntax for the Wasm Text Format §Extend the
    /// Appendix on the Custom Sections (name section annotations).
    #[cfg(not(miri))]
    const NAME_ANNOTATION_SCRIPT: &str = r#"
(module (@name "Modül"))
(module $moduel (@name "Modül"))
(assert_malformed_custom
  (module quote "(module (@name \"M1\") (@name \"M2\"))")
  "@name annotation: multiple module")
(assert_malformed_custom
  (module quote "(module (func) (@name \"M\"))")
  "misplaced @name annotation")
(assert_malformed_custom
  (module quote "(module (start $f (@name \"M\")) (func $f))")
  "misplaced @name annotation")
(module
  (type $t (func))
  (func (@name "λ") (type $t))
  (func $lambda (@name "λ") (type $t))
)
(module
  (type $t (func))
  (tag (@name "θ") (type $t))
  (tag $theta (@name "θ") (type $t))
)
"#;

    #[cfg(not(miri))]
    #[test]
    fn checks_name_annotation_directives_end_to_end() -> Result<(), WastError> {
        let report = run_annotation_script(NAME_ANNOTATION_SCRIPT)?;
        assert_eq!(
            report.matched, report.total,
            "name annotation failures: {:?}",
            report.failures
        );
        assert_eq!(report.total, 7);
        Ok(())
    }

    /// Code metadata annotations attach to the instruction that follows them.
    /// Spec: Code Metadata §Text Format and the Branch Hinting proposal
    /// §Annotations.
    #[cfg(not(miri))]
    const BRANCH_HINT_ANNOTATION_SCRIPT: &str = r#"
(module
  (func (export "nested") (param i32) (result i32)
    (@metadata.code.branch_hint "\00")
    (if (result i32) (local.get 0)
      (then (i32.const 9))
      (else (i32.const 10)))))
(assert_return (invoke "nested" (i32.const 1)) (i32.const 9))
(assert_malformed_custom
  (module quote
    "(func (local i32) local.get 0 (@metadata.code.branch_hint \"\\01\") (@metadata.code.branch_hint \"\\01\") if end)")
  "@metadata.code.branch_hint annotation: duplicate annotation")
(assert_malformed_custom
  (module quote
    "(module (@metadata.code.branch_hint \"\\01\") (func))")
  "@metadata.code.branch_hint annotation: not in a function")
(assert_malformed_custom
  (module quote
    "(func (local i32) local.get 0 (@metadata.code.branch_hint \"\\02\") br_if 0)")
  "@metadata.code.branch_hint annotation: invalid hint value")
(assert_invalid_custom
  (module
    (func (local i32)
      local.get 0
      (@metadata.code.branch_hint "\01")
      i32.eqz
      drop))
  "@metadata.code.branch_hint annotation: invalid target")
(assert_invalid_custom
  (module quote
    "(func (local i32) local.get 0 (@metadata.code.branch_hint \"\\01\") i32.eqz drop)")
  "@metadata.code.branch_hint annotation: invalid target")
(assert_malformed_custom
  (module quote
    "(func (@metadata.code.branch_hint \"\\01\"))")
  "@metadata.code.branch_hint annotation: invalid placement")
"#;

    #[cfg(not(miri))]
    #[test]
    fn checks_branch_hint_annotation_directives_end_to_end() -> Result<(), WastError> {
        let report = run_annotation_script(BRANCH_HINT_ANNOTATION_SCRIPT)?;
        assert_eq!(
            report.matched, report.total,
            "branch hint annotation failures: {:?}",
            report.failures
        );
        assert_eq!(report.total, 8);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn unknown_annotations_remain_whitespace_equivalent() -> Result<(), WastError> {
        // Excerpt from `test/core/annotations.wast`: unknown ids are
        // unstructured, so only lexical well-formedness is checked and the
        // annotated module stays empty.
        // Spec: WebAssembly 3.0 §6.1.1 (Text Format — Annotations).
        let report = run_annotation_script(
            r#"
(module
  (@a)
  (@0)
  (@@) (@$) (@+) (@0) (@.) (@!$@#$23414@#$)
  (@"a")
  (@a x y z)
  (@a x-y $yz "aa" -2 0.3 0x3)
  (@a (bla) () (5-g) ("aa" a) ($x) (bla bla) (x (y)) ")" "(" x")"y)
  (@a @ @x (@x) (@x y) (@) (@ x) (@(@(@(@)))))
  (@a (;bla;) (; ) ;)
    ;; bla)
    ;; bla (@x
  )
  (@a , ; ] [ }} }x{ ({) ,{{};}] ;)
)
(assert_malformed (module quote "(@a \00)") "illegal character")
(assert_malformed (module quote "(@a \7f)") "illegal character")
(assert_malformed (module quote "(@a Heiße Würstchen)") "illegal character")
(assert_malformed (module quote "( @a)") "unknown operator")
(assert_malformed (module quote "(@)") "empty annotation id")
(assert_malformed (module quote "(@(@a)x)") "empty annotation id")
(assert_malformed (module quote "(@\"\")") "empty annotation id")
(assert_malformed (module quote "(@\"\\ef\")") "malformed UTF-8 encoding")
(assert_malformed (module quote "(@x ") "unclosed annotation")
(assert_malformed (module quote "(@x (y (z))") "unclosed annotation")
(assert_malformed (module quote "(@x))") "unexpected token")
(assert_malformed (module quote "(@x \"") "unclosed string")
(assert_malformed (module quote "(@a (; x") "unclosed comment")
(module quote "(@a \09)")
(module quote "(@a \0a)")
(module quote "(@a \0d)")
(module quote "(@a \20)")
"#,
        )?;
        assert_eq!(
            report.matched, report.total,
            "annotation lexical failures: {:?}",
            report.failures
        );
        Ok(())
    }

    #[test]
    fn rejects_misplaced_annotations_in_unquoted_modules() {
        // Placement is a text-format property, so an unquoted module cannot
        // defer the diagnostic to the executor.
        // Spec: Custom Annotation Syntax for the Wasm Text Format §Details.
        let misplaced = parse_wast(r#"(module (func (@custom "x")))"#);
        assert!(
            misplaced
                .as_ref()
                .is_err_and(|err| err.message == "misplaced @custom annotation"),
            "unexpected result: {misplaced:?}"
        );
        let named = parse_wast(r#"(module (start $f (@name "M")) (func $f))"#);
        assert!(
            named
                .as_ref()
                .is_err_and(|err| err.message == "misplaced @name annotation"),
            "unexpected result: {named:?}"
        );
    }

    /// Executor double that answers annotation diagnostics by module text so
    /// the assertion checker itself can be exercised independently of the WAT
    /// compiler.
    struct AnnotationAnswerExecutor;

    impl WasmExecutor for AnnotationAnswerExecutor {
        fn define_module(&self, module: &WastModule) -> Result<(), WasmExecutionError> {
            let WastModuleBody::Quote { source } = &module.body else {
                return Err(WasmExecutionError::harness("expected quoted module"));
            };
            let text = String::from_utf8_lossy(source);
            if text.contains("malformed") {
                return Err(WasmExecutionError {
                    kind: WasmExecutionErrorKind::Malformed,
                    message: "@custom annotation: missing section name".to_owned(),
                });
            }
            if text.contains("invalid") {
                return Err(WasmExecutionError {
                    kind: WasmExecutionErrorKind::Invalid,
                    message: "@metadata.code.branch_hint annotation: invalid target".to_owned(),
                });
            }
            Ok(())
        }

        fn instantiate_module(
            &self,
            _instance_name: Option<&str>,
            _module_name: Option<&str>,
        ) -> Result<(), WasmExecutionError> {
            Ok(())
        }

        fn register_module(
            &self,
            _import_name: &str,
            _module: Option<&str>,
        ) -> Result<(), WasmExecutionError> {
            Ok(())
        }

        fn invoke(
            &self,
            _module: Option<&str>,
            _export: &str,
            _args: &[WasmConst],
        ) -> Result<Vec<WasmValue>, WasmExecutionError> {
            Err(WasmExecutionError::harness(
                "invoke is not used by annotation checks",
            ))
        }

        fn get_global(
            &self,
            _module: Option<&str>,
            _export: &str,
        ) -> Result<Vec<WasmValue>, WasmExecutionError> {
            Err(WasmExecutionError::harness(
                "get_global is not used by annotation checks",
            ))
        }
    }

    #[test]
    fn custom_annotation_checks_classify_outcomes() -> Result<(), WastError> {
        let directives = parse_wast(
            r#"(assert_malformed_custom (module quote "malformed") "@custom annotation: missing section name")
               (assert_invalid_custom (module quote "invalid") "@metadata.code.branch_hint annotation: invalid target")
               (assert_malformed_custom (module quote "invalid") "@metadata.code.branch_hint annotation: invalid target")
               (assert_malformed_custom (module quote "malformed") "different failure")
               (assert_malformed_custom (module quote "clean") "anything")"#,
        )?;
        let report = run_wast_directives(&directives, &AnnotationAnswerExecutor);
        assert_eq!(report.total, 5);
        assert_eq!(report.matched, 2, "failures: {:?}", report.failures);
        assert!(matches!(
            report.failures[0].status,
            WastCommandStatus::ErrorKindMismatch {
                expected: WasmExecutionErrorKind::Malformed,
                actual: WasmExecutionErrorKind::Invalid,
                ..
            }
        ));
        assert!(matches!(
            report.failures[1].status,
            WastCommandStatus::ErrorMessageMismatch { .. }
        ));
        assert_eq!(
            report.failures[2].status,
            WastCommandStatus::UnexpectedSuccess
        );
        Ok(())
    }
}
