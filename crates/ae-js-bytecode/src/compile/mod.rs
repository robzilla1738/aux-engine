//! Lowers a script AST to register bytecode.
//!
//! Spec: ECMA-262 §8.1 (environment records), §13.1–§13.15 (statements and
//! expressions), §14 (functions), §15 (classes), Annex B.3.3 (sloppy block functions).

use crate::op::{
    BIN_ADD, BIN_AND, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE,
    BIN_IN, BIN_INSTANCEOF, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_NULLISH, BIN_OR, BIN_POW,
    BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR, ByteFunc, CALL, CALL_EVAL,
    CALL_METHOD, CALL_NEW, Constant, DECL_CONST, DECL_FNNAME, DECL_FUNCTION, DECL_GLOBAL, DECL_LET,
    DECL_VAR, Op, Program, UN_BITNOT, UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC, UN_PLUS,
    UN_STR, UN_TYPEOF, UN_VOID, WHEN_DEF, WHEN_FALSY, WHEN_NOT_NULLISH, WHEN_TRUTHY,
};
use ae_base::stack;
use ae_js_syntax::{
    Arg, AssignOp, BinOp, Binding, Catch, Class, ClassElement, Expr, ForInit, ForLeft, Func,
    MethodKind, ModuleItem, NumericLegacy, ObjProp, PropKey, Script, SourceText, Stmt, SwitchCase,
    TemplatePart, UnaryOp, UpdateOp, VarDecl, VarKind, WALK_BYTES_PER_LEVEL,
};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::sync::Arc;

mod classes;
mod expressions;
mod patterns;
mod scope;
mod statements;

use self::expressions::*;
use self::patterns::*;
pub use self::scope::*;

/// The script cannot be lowered. The message names the construct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    /// Human-readable reason.
    pub message: String,
}

impl CompileError {
    /// Whether the script was refused because it nests deeper than the native
    /// stack allows, which script observes as a `RangeError`, rather than for an
    /// early error.
    #[must_use]
    pub fn is_stack_exhausted(&self) -> bool {
        self.message == stack::EXHAUSTED_MESSAGE
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "compile error: {}", self.message)
    }
}

impl std::error::Error for CompileError {}

/// Copying a tree needs this many times the stack of the other walks.
const COPY_WALK_FACTOR: usize = 8;

fn err(message: impl Into<String>) -> CompileError {
    CompileError {
        message: message.into(),
    }
}

/// Compiles `script` to a register program. Index 0 is the script body.
///
/// # Errors
/// Returns [`CompileError`] for a statement or expression that cannot be lowered.
/// The compiler does not skip statements.
pub fn compile_script(script: &Script) -> Result<Program, CompileError> {
    Ok(compile_script_parts(script, false, false, false, false, &[], false)?.0)
}

/// Compiles eval source with the direct caller's `super` availability.
///
/// Spec: ECMA-262 §19.2.1.1 steps 11.5–11.7. `allow_super_property` is true only
/// when the direct caller's this-environment has a super binding, and
/// `allow_super_call` is true only in a derived constructor. These permissions
/// apply to the eval script itself and to arrows inside it; nested ordinary
/// functions and methods receive their own bindings during compilation.
///
/// # Errors
/// Returns [`CompileError`] for a statement or expression that cannot be lowered.
pub fn compile_script_with_super(
    script: &Script,
    allow_super_property: bool,
    allow_super_call: bool,
    no_arguments: bool,
    new_target_allowed: bool,
) -> Result<Program, CompileError> {
    compile_script_eval(
        script,
        allow_super_property,
        allow_super_call,
        no_arguments,
        new_target_allowed,
        &[],
    )
}

/// Compiles eval source with the caller's lexical capabilities. `private_names`
/// is the flattened chain of private scopes visible in the caller (outermost
/// first), which direct eval inherits verbatim (ECMA-262 §19.2.1.1 — the
/// PrivateEnvironment of the eval is the running execution context's).
pub fn compile_script_eval(
    script: &Script,
    allow_super_property: bool,
    allow_super_call: bool,
    no_arguments: bool,
    new_target_allowed: bool,
    private_names: &[(String, String)],
) -> Result<Program, CompileError> {
    Ok(compile_script_parts(
        script,
        allow_super_property,
        allow_super_call,
        no_arguments,
        new_target_allowed,
        private_names,
        true,
    )?
    .0)
}

fn compile_script_parts(
    script: &Script,
    allow_super_property: bool,
    allow_super_call: bool,
    no_arguments: bool,
    new_target_allowed: bool,
    private_names: &[(String, String)],
    in_eval: bool,
) -> Result<(Program, u32), CompileError> {
    // ECMA-262 §14.3.3 early error: using declarations require an enclosing
    // Block, loop, or function body — the bare Script statement list is not
    // a valid container, whether reached directly or through eval.
    for stmt in &script.body {
        if !script.module
            && matches!(
                stmt,
                Stmt::Var {
                    kind: VarKind::Using | VarKind::AwaitUsing,
                    ..
                }
            )
        {
            return Err(err(
                "using declarations are not allowed at the top level of a script",
            ));
        }
    }
    let mut compiler = Compiler {
        allows_super: allow_super_property,
        allows_super_call: allow_super_call,
        no_arguments,
        in_eval,
        walk_bytes: (script.height as usize).saturating_mul(WALK_BYTES_PER_LEVEL),
        ..Compiler::default()
    };
    if !private_names.is_empty() {
        // The chain is captured outermost-first as one flat list; shadowing
        // requires innermost-first lookup, and resolve_private scans entries
        // forward within a scope, so seed the scope in reverse order. Names
        // never repeat within a single class scope, so the intra-scope
        // reversal is unobservable.
        compiler.push_private_scope(private_names.iter().rev().cloned().collect());
    }
    compiler.push_func(FuncMeta {
        name: None,
        length: 0,
        strict: script.strict,
        arrow: false,
        new_target: new_target_allowed,
        is_async: script.module && module_body_awaits(&script.body),
        is_generator: false,
        derived: false,
        class_ctor: false,
        construct: false,
        script: true,
        no_arguments,
        // The script body is not a function production and has no
        // `[[SourceText]]`.
        source: None,
    });
    compiler.current = 0;
    compiler.env_depth = 1;
    compiler.completing = true;
    compiler.new_target = new_target_allowed;
    let kind = if script.module {
        ScopeKind::Module
    } else {
        ScopeKind::Script
    };
    // The first walks below cannot report an error, so a tree too tall for
    // what is left of this stack is refused before they start.
    compiler.check_stack()?;
    compiler.compile_scope(&script.body, kind)?;
    let dst = compiler.reg()?;
    compiler.emit(Op::LoadCompletion { dst });
    compiler.emit(Op::Return { src: dst });
    Ok((
        Program {
            constants: compiler.constants,
            functions: compiler.functions,
            main: 0,
        },
        compiler.module_eval_pc.unwrap_or(0),
    ))
}

/// A compiled module and the program counter where evaluation starts.
///
/// Ops before `eval_pc` are ModuleDeclarationInstantiation: lexical and var
/// declarations plus hoisted function objects. The module linker runs that
/// prefix for every module in the graph before any body.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledModule {
    /// Bytecode, including nested functions.
    pub program: Program,
    /// First evaluation opcode.
    pub eval_pc: u32,
}

/// Compiles a parsed module.
///
/// # Errors
/// Returns [`CompileError`] for a statement that cannot be lowered or for a
/// module early error (duplicate bindings, duplicate exports).
pub fn compile_module(script: &Script) -> Result<CompiledModule, CompileError> {
    if !script.module {
        return Err(err("compile_module requires a module goal script"));
    }
    let (program, eval_pc) = compile_script_parts(script, false, false, false, false, &[], false)?;
    Ok(CompiledModule { program, eval_pc })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Script,
    /// Module environment. Bindings stay off the global object.
    Module,
    Function,
    Block,
}

#[derive(Clone, Copy)]
enum Role {
    Function,
    Arrow,
    Method,
    Constructor { derived: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dest {
    Var,
    Let,
    Const,
}

#[derive(Clone)]
struct Loop {
    labels: Vec<String>,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    can_continue: bool,
    iter: Option<u32>,
    break_depth: u32,
    continue_depth: u32,
    /// The loop body is wrapped in a synthetic finally region that closes the
    /// iterator on every abrupt exit, so break compiles must not close inline
    /// — the unwind through the region performs the close in spec order.
    fin_close: bool,
    /// The per-iteration body_done flag register for close-guarded loops.
    /// Continues preset it so the region completes normally without closing.
    done_reg: Option<u32>,
}

struct FuncMeta {
    name: Option<String>,
    length: u32,
    strict: bool,
    arrow: bool,
    /// The function body may evaluate `new.target`: true for every ordinary
    /// function, method, or constructor body and for class field initializers
    /// and static blocks (where it is `undefined`), inherited by arrows, and
    /// false only at script/module/eval top level (ECMA-262 §13.3, Script
    /// early errors).
    new_target: bool,
    is_async: bool,
    is_generator: bool,
    derived: bool,
    class_ctor: bool,
    construct: bool,
    script: bool,
    no_arguments: bool,
    /// [[SourceText]] of the function's grammar production, when it has one.
    source: Option<SourceText>,
}

#[derive(Default)]
struct Compiler {
    constants: Vec<Constant>,
    string_pool: HashMap<String, u32>,
    units_pool: HashMap<Vec<u16>, u32>,
    number_pool: HashMap<u64, u32>,
    bigint_pool: HashMap<String, u32>,
    functions: Vec<ByteFunc>,
    current: usize,
    env_depth: u32,
    loops: Vec<Loop>,
    completing: bool,
    allows_super: bool,
    allows_super_call: bool,
    no_arguments: bool,
    /// `new.target` is in scope in the function body currently compiled.
    new_target: bool,
    /// Function names already initialized for the active body.
    skip_fn: Vec<String>,
    /// Sloppy annex-B block functions instantiated at block entry — their
    /// statements emit only the var-copy rather than re-creating the closure
    /// (ECMA-262 §B.3.2).
    copy_fn: Vec<String>,
    /// Receiver of the member access that produced the current callee.
    pending_receiver: Option<u32>,
    /// Lexical private-name scopes: innermost class bodies last. Each entry
    /// maps `#name` to the unguessable compile-time property key the private
    /// element compiles to (ECMA-262 §15.7.1 — private names are lexically
    /// scoped to the class body).
    private_scopes: Vec<Vec<(String, String)>>,
    /// The bindings each private name has in `private_scopes`, innermost
    /// last, so a reference is one lookup however many names are in scope.
    private_index: HashMap<String, Vec<String>>,
    /// The flattened chain [`push_func`](Compiler::push_func) captures,
    /// outermost first — rebuilt only when `private_scopes` changes (class
    /// body entry and exit), and shared by every function defined under the
    /// same chain so capture is O(1) per function, not O(chain).
    private_chain: Arc<Vec<(String, String)>>,
    /// Block-lexical binding names of every block scope enclosing the
    /// compile point, innermost last — reset at function boundaries. An
    /// annex-B block function whose name collides with any of these would
    /// produce an early error if written as the variable statement the
    /// hoist models, so the copy is suppressed exactly as the parameter
    /// collision suppresses it (ECMA-262 §B.3.3.1 step ii).
    block_lexical_stack: Vec<Vec<String>>,
    /// Formal parameter names of the function whose body is compiling —
    /// innermost last across nested functions. An annex-B block function
    /// sharing any of these names skips the var-environment copy entirely:
    /// the binding already exists as the parameter, and FunctionDeclaration-
    /// Instantiation suppresses the interleave exactly so the argument value
    /// survives (ECMA-262 §B.3.3.1 step ii).
    fn_param_names: Vec<Vec<String>>,
    /// Open `using` scopes, innermost last. Each frame tracks the acquisition
    /// counter register plus the ordered (name, captured-method register)
    /// pairs the scope disposes in reverse at exit (ECMA-262 §7.4.7).
    using_frames: Vec<UsingFrame>,
    /// Bytecode index where module evaluation begins. Instantiation
    /// (declarations and hoisted functions) is everything before it.
    module_eval_pc: Option<u32>,
    /// Number of enclosing `with` statements around the current compile point.
    with_depth: u32,
    /// True when compiling `eval` code that may execute inside a caller's `with`.
    in_eval: bool,
    /// Stack that the scans which cannot report an error may need to walk the
    /// whole tree. Compilation starts them from any level, so it never lets the
    /// remaining stack drop below this.
    walk_bytes: usize,
}

struct UsingFrame {
    /// One entry per using declarator, pre-allocated in declaration order
    /// and initialized undefined at scope entry. The undefined method doubles
    /// as the not-yet-acquired witness, so skipped declarations dispose as
    /// no-ops without any counter or TDZ hazard. `await using` entries carry
    /// their await scratch register and disposal kind.
    entries: Vec<UsingEntry>,
    cursor: usize,
}

struct UsingEntry {
    method: u32,
    value: u32,
    scratch: u32,
    is_async: bool,
}

impl Compiler {
    fn push_func(&mut self, meta: FuncMeta) -> usize {
        // The private scope chain visible at the definition point is exactly
        // what direct eval inside the function inherits — capture the shared
        // flattened chain, outermost first, maintained by
        // `push_private_scope` / `pop_private_scope`.
        let private_names = Arc::clone(&self.private_chain);
        self.functions.push(ByteFunc {
            name: meta.name,
            length: meta.length,
            ops: Vec::new(),
            registers: 0,
            strict: meta.strict,
            arrow: meta.arrow,
            new_target: meta.new_target,
            is_async: meta.is_async,
            is_generator: meta.is_generator,
            derived: meta.derived,
            class_ctor: meta.class_ctor,
            construct: meta.construct,
            script: meta.script,
            field_inits: Vec::new(),
            no_arguments: meta.no_arguments,
            private_names,
            mapped_params: Vec::new(),
            non_simple_params: false,
            source: meta.source,
        });
        self.functions.len() - 1
    }

    fn emit(&mut self, op: Op) -> usize {
        let ops = &mut self.functions[self.current].ops;
        let index = ops.len();
        ops.push(op);
        index
    }

    fn here(&self) -> Result<u32, CompileError> {
        u32::try_from(self.functions[self.current].ops.len())
            .map_err(|_| err("bytecode exceeds u32"))
    }

    fn reg(&mut self) -> Result<u32, CompileError> {
        let func = &mut self.functions[self.current];
        let register = func.registers;
        func.registers = register
            .checked_add(1)
            .ok_or_else(|| err("register index overflow"))?;
        Ok(register)
    }

    fn patch(&mut self, index: usize, pc: u32) -> Result<(), CompileError> {
        let op = self.functions[self.current]
            .ops
            .get_mut(index)
            .ok_or_else(|| err("bad jump patch"))?;
        match op {
            Op::Jump { pc: slot }
            | Op::JumpIf { pc: slot, .. }
            | Op::Unwind { pc: slot, .. }
            | Op::ForInNext { done_pc: slot, .. }
            | Op::IterStep { done_pc: slot, .. } => {
                *slot = pc;
                Ok(())
            }
            _ => Err(err("patched instruction has no jump target")),
        }
    }

    fn intern_string(&mut self, text: &str) -> Result<u32, CompileError> {
        if let Some(&index) = self.string_pool.get(text) {
            return Ok(index);
        }
        let index =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        let owned = text.to_owned();
        self.constants.push(Constant::String(owned.clone()));
        self.string_pool.insert(owned, index);
        Ok(index)
    }

    fn load_units(&mut self, units: &[u16]) -> Result<u32, CompileError> {
        let idx = self.intern_units(units)?;
        let dst = self.reg()?;
        self.emit(Op::LoadConst { dst, idx });
        Ok(dst)
    }

    fn intern_units(&mut self, units: &[u16]) -> Result<u32, CompileError> {
        if let Some(&index) = self.units_pool.get(units) {
            return Ok(index);
        }
        let index =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        let owned = units.to_vec();
        self.constants.push(Constant::Wtf16(owned.clone()));
        self.units_pool.insert(owned, index);
        Ok(index)
    }

    fn intern_number(&mut self, value: f64) -> Result<u32, CompileError> {
        let bits = value.to_bits();
        if let Some(&index) = self.number_pool.get(&bits) {
            return Ok(index);
        }
        let index =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        self.constants.push(Constant::Number(value));
        self.number_pool.insert(bits, index);
        Ok(index)
    }

    fn intern_bigint(&mut self, text: &str) -> Result<u32, CompileError> {
        if let Some(&index) = self.bigint_pool.get(text) {
            return Ok(index);
        }
        let index =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        let owned = text.to_owned();
        self.constants.push(Constant::BigInt(owned.clone()));
        self.bigint_pool.insert(owned, index);
        Ok(index)
    }

    fn load_string(&mut self, text: &str) -> Result<u32, CompileError> {
        let idx = self.intern_string(text)?;
        let dst = self.reg()?;
        self.emit(Op::LoadConst { dst, idx });
        Ok(dst)
    }

    fn name_id(&mut self, text: &str) -> Result<u32, CompileError> {
        self.intern_string(text)
    }

    fn declare(&mut self, name: &str, kind: u8) -> Result<(), CompileError> {
        let name = self.name_id(name)?;
        self.emit(Op::Declare { name, kind });
        Ok(())
    }

    fn init_name(&mut self, name: &str, src: u32) -> Result<(), CompileError> {
        let name = self.name_id(name)?;
        self.emit(Op::InitName { name, src });
        Ok(())
    }

    fn set_name(&mut self, name: &str, src: u32) -> Result<(), CompileError> {
        // Spec: ECMA-262 §13.15.1 static semantics — in strict mode every
        // assignment to an `eval`/`arguments` identifier reference is an
        // early error, whatever the assignment form (simple, compound,
        // destructuring, or update).
        if self.functions[self.current].strict && (name == "eval" || name == "arguments") {
            return Err(err("cannot assign to 'eval' or 'arguments' in strict mode"));
        }
        let name = self.name_id(name)?;
        self.emit(Op::SetName { name, src });
        Ok(())
    }

    /// Enters a class body's private-name scope and rebuilds the shared
    /// flattened chain once, so the per-function capture stays O(1).
    fn push_private_scope(&mut self, scope: Vec<(String, String)>) {
        // Within one scope the first entry for a name wins, so it goes last.
        for (name, binding) in scope.iter().rev() {
            self.private_index
                .entry(name.clone())
                .or_default()
                .push(binding.clone());
        }
        self.private_scopes.push(scope);
        self.rebuild_private_chain();
    }

    /// Leaves the innermost class body's private-name scope.
    fn pop_private_scope(&mut self) {
        for (name, _) in self.private_scopes.pop().into_iter().flatten() {
            if let Some(bindings) = self.private_index.get_mut(&name) {
                bindings.pop();
            }
        }
        self.rebuild_private_chain();
    }

    fn rebuild_private_chain(&mut self) {
        self.private_chain = Arc::new(
            self.private_scopes
                .iter()
                .flatten()
                .map(|(n, k)| (n.clone(), k.clone()))
                .collect(),
        );
    }

    fn resolve_private(&self, name: &str) -> Option<String> {
        self.private_index.get(name)?.last().cloned()
    }

    /// Binding that holds the runtime Private Name for `name`. The key itself
    /// is allocated by [`Op::FreshPrivate`] when the class evaluates, so two
    /// evaluations of one class expression do not share brands.
    fn load_private(&mut self, name: &str) -> Result<u32, CompileError> {
        let binding = self
            .resolve_private(name)
            .ok_or_else(|| err("private name referenced outside its class scope"))?;
        self.load_binding(&binding)
    }

    fn load_binding(&mut self, binding: &str) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        let name = self.name_id(binding)?;
        self.emit(Op::GetName { dst, name });
        Ok(dst)
    }

    /// Allocates a fresh private key into a class-scope binding. Call this
    /// while emitting the class body, before any closure that reads the slot.
    fn bind_fresh_private(&mut self, label: &str) -> Result<String, CompileError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let binding = format!("\u{200c}#{label}#{id}");
        let dst = self.reg()?;
        self.emit(Op::FreshPrivate { dst });
        self.declare(&binding, DECL_LET)?;
        self.init_name(&binding, dst)?;
        Ok(binding)
    }

    fn enter(&mut self) {
        self.emit(Op::EnterEnv);
        self.env_depth += 1;
    }

    fn enter_var_env(&mut self) {
        self.emit(Op::EnterVarEnv);
        self.env_depth += 1;
    }

    fn leave(&mut self) {
        self.emit(Op::LeaveEnv);
        self.env_depth -= 1;
    }

    fn jump(&mut self, pc: u32) -> usize {
        self.emit(Op::Jump { pc })
    }

    fn jump_if(&mut self, src: u32, when: u8) -> usize {
        self.emit(Op::JumpIf { pc: 0, src, when })
    }

    fn unwind(&mut self, depth: u32, pc: u32) -> usize {
        self.emit(Op::Unwind { depth, pc })
    }

    /// Refuses to compile one level deeper once the native stack is used up.
    fn check_stack(&self) -> Result<(), CompileError> {
        if stack::remaining() <= self.walk_bytes {
            return Err(err(stack::EXHAUSTED_MESSAGE));
        }
        Ok(())
    }

    fn closure_here(&mut self, func: usize) -> Result<u32, CompileError> {
        let id = u32::try_from(func).map_err(|_| err("function index overflow"))?;
        let dst = self.reg()?;
        self.emit(Op::Closure { dst, func: id });
        Ok(dst)
    }

    fn prepare_func(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.function_index(func, role, hint)?;
        Ok(idx)
    }

    fn compile_func(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
    ) -> Result<u32, CompileError> {
        self.compile_func_mode(func, role, hint, None, false)
    }

    fn compile_func_with_name(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
        name_override: Option<&str>,
    ) -> Result<u32, CompileError> {
        self.compile_func_mode(func, role, hint, name_override, false)
    }

    fn compile_func_expr(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
    ) -> Result<u32, CompileError> {
        self.compile_func_mode(func, role, hint, None, true)
    }

    fn compile_func_mode(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
        name_override: Option<&str>,
        expression: bool,
    ) -> Result<u32, CompileError> {
        let idx = self.function_index_with_name(func, role, hint, name_override)?;
        let func_id = u32::try_from(idx).map_err(|_| err("function index overflow"))?;
        // The name of a function expression lives in its own environment
        // outside the parameter and body environment (ECMA-262 §15.2.5).
        // `function n() { let n }` and `function n() { var n }` are legal.
        if expression
            && matches!(role, Role::Function)
            && let Some(name) = func.name.clone()
        {
            self.enter();
            self.declare(&name, DECL_FNNAME)?;
            let dst = self.reg()?;
            self.emit(Op::Closure { dst, func: func_id });
            self.init_name(&name, dst)?;
            self.leave();
            return Ok(dst);
        }
        let dst = self.reg()?;
        self.emit(Op::Closure { dst, func: func_id });
        Ok(dst)
    }

    fn function_index(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
    ) -> Result<usize, CompileError> {
        self.function_index_with_name(func, role, hint, None)
    }

    fn function_index_with_name(
        &mut self,
        func: &Func,
        role: Role,
        hint: Option<&str>,
        name_override: Option<&str>,
    ) -> Result<usize, CompileError> {
        let (arrow, derived, construct, class_ctor) = match role {
            Role::Function => (false, false, true, false),
            Role::Arrow => (true, false, false, false),
            Role::Method => (false, false, false, false),
            Role::Constructor { derived } => (false, derived, true, true),
        };
        let required = func
            .params
            .iter()
            .position(|param| param.default.is_some())
            .unwrap_or(func.params.len());
        let length = u32::try_from(required).map_err(|_| err("parameter count overflow"))?;
        // Anonymous function definitions in name-inferring positions take the
        // binding identifier as their name (ECMA-262 §9.2.11 SetFunctionName);
        // each evaluation instantiates a fresh closure, so compile-time
        // metadata is observationally exact.
        let inferred = if let Some(explicit) = name_override {
            Some(explicit.to_owned())
        } else if matches!(role, Role::Constructor { .. }) {
            // ECMA-262 §15.7.1 step 15.d: the class constructor is never
            // exposed under its method name — SetFunctionName applies the
            // class binding identifier unconditionally, so the hint takes
            // precedence over the syntactic `constructor` spelling.
            hint.map(std::borrow::ToOwned::to_owned)
        } else {
            if func.name.as_deref() == Some("*default*") {
                Some("default".to_owned())
            } else {
                func.name
                    .clone()
                    .or_else(|| hint.map(std::borrow::ToOwned::to_owned))
            }
        };
        // ECMA-262 §15.7.1 — the arguments-less context of field initializers
        // propagates lexically into nested arrows but stops at ordinary
        // functions, which bind an arguments object of their own.
        let no_arguments = arrow && self.no_arguments;
        // ECMA-262 §10.2.1 — strictness is inherited: a function nested in
        // strict code is strict even without its own directive. This matters
        // most for arrows in sloppy scripts inside strict function bodies,
        // since arrows never carry a directive of their own unless their
        // body literally opens with one.
        let inherited_strict = self
            .functions
            .get(self.current)
            .is_some_and(|parent| parent.strict);
        let idx = self.push_func(FuncMeta {
            name: inferred,
            length,
            strict: func.strict || inherited_strict,
            arrow,
            new_target: if arrow { self.new_target } else { true },
            is_async: func.is_async,
            is_generator: func.is_generator,
            derived,
            class_ctor,
            construct: construct && !func.is_async && !func.is_generator,
            script: false,
            no_arguments,
            // The exact production text the parser sliced (ECMA-262
            // §20.2.3.5 [[SourceText]]).
            source: func.source.clone(),
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.loops.clear();
        self.completing = false;
        self.no_arguments = no_arguments;
        self.allows_super = matches!(role, Role::Method | Role::Constructor { .. })
            || (arrow && saved.allows_super);
        self.allows_super_call = matches!(role, Role::Constructor { derived: true })
            || (arrow && saved.allows_super_call);
        self.enter();
        if !arrow {
            let shadowed = func.params.iter().any(|param| is_arguments(&param.binding))
                || func.rest.as_deref().is_some_and(is_arguments);
            // Without a mention nothing can observe the object, and building
            // one costs a cell, its elements and three properties per call.
            if !shadowed && func.mentions_arguments {
                // ECMA-262 §9.2.12 ordering: the arguments object exists
                // before any formal initializes, so parameter defaults read
                // it exactly as body code does.
                let args = self.reg()?;
                self.emit(Op::MakeArguments { dst: args });
                self.declare("arguments", DECL_VAR)?;
                self.init_name("arguments", args)?;
            }
        }
        self.bind_params(func)?;
        // ECMA-262 §9.2.12 FunctionDeclarationInstantiation step 28: with a
        // non-simple parameter list the body's var bindings instantiate in a
        // fresh variable environment BELOW the parameter environment, so
        // closures created by parameter initializers do not observe them.
        // Var names colliding with parameter names initialize with the
        // parameter's value — a copy, since the binding is distinct.
        let non_simple = func.rest.is_some()
            || func.params.iter().any(|param| {
                param.default.is_some() || !matches!(param.binding, Binding::Ident(_))
            });
        if non_simple && !func.body.is_empty() {
            let strict = self.functions[self.current].strict;
            let vars = collect_scope_var_names(&func.body, strict);
            let mut param_names = Vec::new();
            for param in &func.params {
                param_binding_names(&param.binding, &mut param_names);
            }
            if let Some(rest) = &func.rest {
                param_binding_names(rest, &mut param_names);
            }
            self.enter_var_env();
            let mut copied: Vec<String> = Vec::new();
            for name in vars {
                if copied.iter().any(|done| done == &name) {
                    continue;
                }
                if param_names.iter().any(|param| param == &name) {
                    copied.push(name.clone());
                    // The read must precede the declaration: once the variable
                    // environment carries its own binding the name resolves
                    // there instead of the parameter environment, and the copy
                    // would read its own uninitialized slot.
                    let value = self.compile_expr(&Expr::Ident(name.clone()))?;
                    self.declare(&name, DECL_VAR)?;
                    self.init_name(&name, value)?;
                }
            }
        }
        if func.is_generator {
            // Spec: ECMA-262 §27.3.1.1 — parameter binding initialization and
            // declaration instantiation complete eagerly at call time; the
            // boundary op captures the frame into the suspended-start
            // generator object before any body instruction executes.
            self.emit(Op::GeneratorStart);
        }
        let mut param_names = Vec::new();
        for param in &func.params {
            param_binding_names(&param.binding, &mut param_names);
        }
        if let Some(rest) = &func.rest {
            param_binding_names(rest, &mut param_names);
        }
        // The arguments object binds through FunctionDeclarationInstantiation
        // exactly like a parameter for annex-B purposes: a block-level
        // `function arguments` must not overwrite it either (ECMA-262
        // §B.3.3.1 with §10.2.11 — arrows never bind arguments at all).
        let shadowed = func.params.iter().any(|param| is_arguments(&param.binding))
            || func.rest.as_deref().is_some_and(is_arguments);
        if !shadowed && !matches!(role, Role::Arrow) {
            param_names.push("arguments".to_owned());
        }
        self.fn_param_names.push(param_names);
        let saved_block_lexicals = std::mem::take(&mut self.block_lexical_stack);
        let body_result = self.compile_scope(&func.body, ScopeKind::Function);
        self.block_lexical_stack = saved_block_lexicals;
        self.fn_param_names.pop();
        body_result?;
        if let Some(expr) = &func.expression {
            let value = self.compile_expr(expr)?;
            self.emit(Op::Return { src: value });
        } else {
            let value = self.reg()?;
            self.emit(Op::LoadUndef { dst: value });
            self.emit(Op::Return { src: value });
        }
        self.restore(saved);
        Ok(idx)
    }

    fn bind_params(&mut self, func: &Func) -> Result<(), CompileError> {
        // ECMA-262 §9.2.12 FunctionDeclarationInstantiation: a non-simple
        // parameter list — any default, pattern, or rest — binds in a fresh
        // parameter environment whose names are lexical and uninitialized
        // until each element initializes, so a default that reads its own or
        // a later parameter hits the temporal dead zone. Simple lists keep
        // var semantics in the shared environment instead.
        let non_simple = func.rest.is_some()
            || func.params.iter().any(|param| {
                param.default.is_some() || !matches!(param.binding, Binding::Ident(_))
            });
        if let Some(byte) = self.functions.get_mut(self.current) {
            // Recorded on the compiled function so the runtime can tell that a
            // direct eval is still executing inside the parameter environment
            // (ECMA-262 §19.2.1.4 step 3.b walks from it to the variable env).
            byte.non_simple_params = non_simple;
        }
        // ECMA-262 §10.4.4.6: the mapped arguments object exists only for a
        // sloppy function with a simple parameter list. Positions shadowed by
        // a later duplicate stay unmapped — only the final occurrence links.
        if !non_simple && !func.strict {
            let names: Vec<&str> = func
                .params
                .iter()
                .filter_map(|param| match &param.binding {
                    Binding::Ident(name) => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            if names.len() == func.params.len() {
                let mapped: Vec<String> = names
                    .iter()
                    .enumerate()
                    .map(|(index, name)| {
                        if names[index + 1..].contains(name) {
                            String::new()
                        } else {
                            (*name).to_owned()
                        }
                    })
                    .collect();
                if let Some(byte) = self.functions.get_mut(self.current) {
                    byte.mapped_params = mapped;
                }
            }
        }
        if non_simple {
            let mut names = Vec::new();
            for param in &func.params {
                param_binding_names(&param.binding, &mut names);
            }
            if let Some(rest) = &func.rest {
                param_binding_names(rest, &mut names);
            }
            names.sort();
            names.dedup();
            for name in names {
                self.declare(&name, DECL_LET)?;
            }
        }
        for (index, param) in func.params.iter().enumerate() {
            let src = self.reg()?;
            let arg_index = u32::try_from(index).map_err(|_| err("parameter index overflow"))?;
            self.emit(Op::LoadArg {
                dst: src,
                index: arg_index,
            });
            let src = self.apply_default(
                param.default.as_ref(),
                src,
                Self::binding_hint(&param.binding),
            )?;
            if non_simple {
                self.bind(&param.binding, src, Dest::Let)?;
            } else if let Binding::Ident(name) = &param.binding {
                self.declare(name, DECL_VAR)?;
                self.init_name(name, src)?;
            } else {
                self.bind(&param.binding, src, Dest::Var)?;
            }
        }
        if let Some(rest) = &func.rest {
            let src = self.reg()?;
            let skip =
                u32::try_from(func.params.len()).map_err(|_| err("parameter count overflow"))?;
            self.emit(Op::ArgsRest { dst: src, skip });
            let dest = if non_simple { Dest::Let } else { Dest::Var };
            self.bind(rest, src, dest)?;
        }
        Ok(())
    }
}

struct Snap {
    no_arguments: bool,
    new_target: bool,
    current: usize,
    env_depth: u32,
    loops: Vec<Loop>,
    completing: bool,
    allows_super: bool,
    allows_super_call: bool,
    skip_len: usize,
    pending_receiver: Option<u32>,
}

/// Renders exact UTF-16 regular expression pattern units as compilable
/// pattern text. Every unpaired surrogate becomes its `\uXXXX` escape, which
/// matches the same single code unit regardless of the `u`/`v` flags; when the
/// surrogate is the operand of a backslash, that backslash becomes the escape
/// introducer so the atom stays the surrogate rather than the letters after it.
fn regexp_pattern_text(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len());
    let mut escaped = false;
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        if (0xD800..=0xDBFF).contains(&unit)
            && let Some(pair) = units
                .get(index + 1)
                .copied()
                .filter(|pair| (0xDC00..=0xDFFF).contains(pair))
        {
            let code = 0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(pair) - 0xDC00);
            if let Some(ch) = char::from_u32(code) {
                out.push(ch);
            }
            escaped = false;
            index += 2;
            continue;
        }
        match char::from_u32(u32::from(unit)) {
            Some(ch) => {
                out.push(ch);
                escaped = ch == '\\' && !escaped;
            }
            None => {
                if escaped {
                    out.pop();
                }
                let _ = write!(out, "\\u{unit:04x}");
                escaped = false;
            }
        }
        index += 1;
    }
    out
}
