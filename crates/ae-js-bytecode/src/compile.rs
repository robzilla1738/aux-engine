//! Lowers a script AST to register bytecode.
//!
//! Spec: ECMA-262 §8.1 (environment records), §13.1–§13.15 (statements and
//! expressions), §14 (functions), §15 (classes), Annex B.3.3 (sloppy block functions).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt::{self, Write as _};

use ae_base::stack;
use ae_js_syntax::{
    Arg, AssignOp, BinOp, Binding, Catch, Class, ClassElement, Expr, ForInit, ForLeft, Func,
    MethodKind, ModuleItem, NumericLegacy, ObjProp, PropKey, Script, SourceText, Stmt, SwitchCase,
    TemplatePart, UnaryOp, UpdateOp, VarDecl, VarKind, WALK_BYTES_PER_LEVEL,
};

use crate::op::{
    BIN_ADD, BIN_AND, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE,
    BIN_IN, BIN_INSTANCEOF, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_NULLISH, BIN_OR, BIN_POW,
    BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR, ByteFunc, CALL, CALL_EVAL,
    CALL_METHOD, CALL_NEW, Constant, DECL_CONST, DECL_FNNAME, DECL_FUNCTION, DECL_GLOBAL, DECL_LET,
    DECL_VAR, Op, Program, UN_BITNOT, UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC, UN_PLUS,
    UN_STR, UN_TYPEOF, UN_VOID, WHEN_DEF, WHEN_FALSY, WHEN_NOT_NULLISH, WHEN_TRUTHY,
};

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

/// Hidden `addInitializer` list: a JS Array binding plus a done-flag binding.
///
/// Spec: proposal-decorators `addInitializer`. The array collects one entry
/// per `addInitializer(fn)` call during decorator application; the flag
/// guards re-entrant or late calls once the owning site has run.
struct DecorInitList {
    arr: String,
    done: String,
}

/// Spec: proposal-decorators decorator application context.
///
/// `(kind, name_reg, is_static, is_private, access_reg, init_list, add_fn)`
/// for one decorated element. The list owns the `addInitializer` collection;
/// `add_fn` is the shared implementation instantiated once per decorator.
type DecorCtx<'a> = (
    &'a str,
    u32,
    Option<bool>,
    Option<bool>,
    Option<u32>,
    &'a DecorInitList,
    usize,
);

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
        compiler
            .private_scopes
            .push(private_names.iter().rev().cloned().collect());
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

/// A module evaluation is async when its own body awaits. Nested function
/// bodies are separate async functions and do not make the module itself async.
/// Class field initializers and static blocks do: they run as part of evaluation.
fn module_body_awaits(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_awaits)
}

fn stmt_awaits(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty
        | Stmt::Continue(_)
        | Stmt::Break(_)
        | Stmt::Debugger
        | Stmt::Function { .. } => false,
        Stmt::Block(body) => module_body_awaits(body),
        Stmt::Expr(expr) | Stmt::Throw(expr) => expr_awaits(expr),
        Stmt::Return(expr) => expr.as_ref().is_some_and(expr_awaits),
        Stmt::Var { kind, decls } => *kind == VarKind::AwaitUsing || decls.iter().any(decl_awaits),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_awaits(test)
                || stmt_awaits(consequent)
                || alternate.as_deref().is_some_and(stmt_awaits)
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            expr_awaits(test) || stmt_awaits(body)
        }
        Stmt::With { object, body } => expr_awaits(object) || stmt_awaits(body),
        Stmt::Label { body, .. } => stmt_awaits(body),
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(for_init_awaits)
                || test.as_ref().is_some_and(expr_awaits)
                || update.as_ref().is_some_and(expr_awaits)
                || stmt_awaits(body)
        }
        Stmt::ForIn { left, right, body } => {
            for_left_awaits(left) || expr_awaits(right) || stmt_awaits(body)
        }
        Stmt::ForOf {
            left,
            right,
            body,
            is_await,
        } => *is_await || for_left_awaits(left) || expr_awaits(right) || stmt_awaits(body),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            module_body_awaits(block)
                || handler.as_ref().is_some_and(|catch| {
                    module_body_awaits(&catch.body)
                        || catch.param.as_ref().is_some_and(binding_awaits)
                })
                || finalizer
                    .as_ref()
                    .is_some_and(|body| module_body_awaits(body))
        }
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_awaits(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_awaits) || module_body_awaits(&case.body)
                })
        }
        Stmt::Class(class) => class_awaits(class),
        Stmt::Module(item) => module_item_awaits(item),
    }
}

fn module_item_awaits(item: &ModuleItem) -> bool {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => false,
        ModuleItem::ExportDecl(stmt) => stmt_awaits(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            decl.as_deref().is_some_and(stmt_awaits) || expr.as_ref().is_some_and(expr_awaits)
        }
    }
}

fn decl_awaits(decl: &VarDecl) -> bool {
    binding_awaits(&decl.binding) || decl.init.as_ref().is_some_and(expr_awaits)
}

fn binding_awaits(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_awaits(&element.binding)
                    || element.default.as_ref().is_some_and(expr_awaits)
            }) || rest.as_deref().is_some_and(binding_awaits)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                key_awaits(&prop.key)
                    || binding_awaits(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_awaits)
            }) || rest.as_deref().is_some_and(binding_awaits)
        }
    }
}

fn for_init_awaits(init: &ForInit) -> bool {
    match init {
        ForInit::Decl { kind, decls } => {
            *kind == VarKind::AwaitUsing || decls.iter().any(decl_awaits)
        }
        ForInit::Expr(expr) => expr_awaits(expr),
    }
}

fn for_left_awaits(left: &ForLeft) -> bool {
    match left {
        ForLeft::Decl {
            kind,
            binding,
            init,
        } => {
            *kind == VarKind::AwaitUsing
                || binding_awaits(binding)
                || init.as_ref().is_some_and(expr_awaits)
        }
        ForLeft::Expr(expr) => expr_awaits(expr),
    }
}

fn class_awaits(class: &Class) -> bool {
    class.super_class.as_deref().is_some_and(expr_awaits)
        || class.decorators.iter().any(expr_awaits)
        || class.elements.iter().any(class_element_awaits)
}

fn class_element_awaits(element: &ClassElement) -> bool {
    match element {
        ClassElement::Method {
            key, decorators, ..
        } => key_awaits(key) || decorators.iter().any(expr_awaits),
        ClassElement::Field {
            key,
            init,
            decorators,
            ..
        } => {
            key_awaits(key)
                || init.as_ref().is_some_and(expr_awaits)
                || decorators.iter().any(expr_awaits)
        }
        ClassElement::StaticBlock { body } => module_body_awaits(body),
    }
}

fn expr_awaits(expr: &Expr) -> bool {
    match expr {
        Expr::Await(_) => true,
        Expr::Function(_) | Expr::Arrow(_) => false,
        Expr::Class(class) => class_awaits(class),
        Expr::Paren(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Update {
            argument: inner, ..
        }
        | Expr::Spread(inner) => expr_awaits(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_awaits(left) || expr_awaits(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_awaits(test) || expr_awaits(consequent) || expr_awaits(alternate),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_awaits),
        Expr::Object { props, .. } => props.iter().any(prop_awaits),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => expr_awaits(callee) || arguments.iter().any(arg_awaits),
        Expr::Member {
            object, property, ..
        } => expr_awaits(object) || expr_awaits(property),
        Expr::Sequence(exprs) => exprs.iter().any(expr_awaits),
        Expr::Template(parts) => parts.iter().any(template_awaits),
        Expr::TaggedTemplate { tag, parts } => {
            expr_awaits(tag) || parts.iter().any(template_awaits)
        }
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_awaits),
        Expr::ImportCall {
            specifier, options, ..
        } => expr_awaits(specifier) || options.as_deref().is_some_and(expr_awaits),
        Expr::Ident(_)
        | Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
    }
}

fn prop_awaits(prop: &ObjProp) -> bool {
    match prop {
        ObjProp::Value { key, value, .. } => key_awaits(key) || expr_awaits(value),
        ObjProp::Method { key, .. } => key_awaits(key),
        ObjProp::Spread(expr) => expr_awaits(expr),
    }
}

fn arg_awaits(arg: &Arg) -> bool {
    match arg {
        Arg::Expr(expr) | Arg::Spread(expr) => expr_awaits(expr),
    }
}

fn template_awaits(part: &TemplatePart) -> bool {
    match part {
        TemplatePart::Text { .. } => false,
        TemplatePart::Expr(expr) => expr_awaits(expr),
    }
}

fn key_awaits(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_awaits(expr),
        _ => false,
    }
}

/// True when evaluating `stmt` can retain the surrounding lexical bindings.
///
/// This gates the per-iteration environment elision of ECMA-262 §14.7.4.3: a
/// closure of any kind (function, arrow, class, method shorthand) or a direct
/// `eval` can observe an earlier iteration's binding, and a `with` statement
/// can resolve names dynamically. Anything unrecognized counts as capturing.
fn stmt_captures(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty | Stmt::Debugger | Stmt::Continue(_) | Stmt::Break(_) => false,
        Stmt::Block(body) => body.iter().any(stmt_captures),
        Stmt::Expr(expr) => expr_captures(expr),
        Stmt::Var { decls, .. } => decls.iter().any(decl_captures),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_captures(test)
                || stmt_captures(consequent)
                || alternate.as_deref().is_some_and(stmt_captures)
        }
        Stmt::While { test, body } => expr_captures(test) || stmt_captures(body),
        Stmt::Do { body, test } => stmt_captures(body) || expr_captures(test),
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(for_init_captures)
                || test.as_ref().is_some_and(expr_captures)
                || update.as_ref().is_some_and(expr_captures)
                || stmt_captures(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => for_left_captures(left) || expr_captures(right) || stmt_captures(body),
        Stmt::Return(value) => value.as_ref().is_some_and(expr_captures),
        Stmt::Throw(expr) => expr_captures(expr),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_captures)
                || handler.as_ref().is_some_and(catch_captures)
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_captures))
        }
        Stmt::Function { .. } | Stmt::Class(_) | Stmt::With { .. } | Stmt::Module(_) => true,
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_captures(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_captures)
                        || case.body.iter().any(stmt_captures)
                })
        }
        Stmt::Label { body, .. } => stmt_captures(body),
    }
}

fn for_init_captures(init: &ForInit) -> bool {
    match init {
        ForInit::Decl { decls, .. } => decls.iter().any(decl_captures),
        ForInit::Expr(expr) => expr_captures(expr),
    }
}

fn for_left_captures(left: &ForLeft) -> bool {
    match left {
        ForLeft::Decl { binding, init, .. } => {
            binding_captures(binding) || init.as_ref().is_some_and(expr_captures)
        }
        ForLeft::Expr(expr) => expr_captures(expr),
    }
}

fn catch_captures(catch: &Catch) -> bool {
    catch.param.as_ref().is_some_and(binding_captures) || catch.body.iter().any(stmt_captures)
}

fn decl_captures(decl: &VarDecl) -> bool {
    binding_captures(&decl.binding) || decl.init.as_ref().is_some_and(expr_captures)
}

fn binding_captures(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                binding_captures(&element.binding)
                    || element.default.as_ref().is_some_and(expr_captures)
            }) || rest.as_deref().is_some_and(binding_captures)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                key_captures(&prop.key)
                    || binding_captures(&prop.binding)
                    || prop.default.as_ref().is_some_and(expr_captures)
            }) || rest.as_deref().is_some_and(binding_captures)
        }
    }
}

fn expr_captures(expr: &Expr) -> bool {
    match expr {
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => true,
        // Direct `eval` compiles in the caller's environment and can retain
        // the loop bindings; a bare reference is treated the same way.
        Expr::Ident(name) => name == "eval",
        Expr::Paren(inner)
        | Expr::Spread(inner)
        | Expr::Await(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Update {
            argument: inner, ..
        } => expr_captures(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_captures(left) || expr_captures(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_captures(test) || expr_captures(consequent) || expr_captures(alternate),
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_captures),
        Expr::Object { props, .. } => props.iter().any(obj_prop_captures),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => expr_captures(callee) || arguments.iter().any(arg_captures),
        Expr::Member {
            object,
            property,
            computed,
            ..
        } => expr_captures(object) || (*computed && expr_captures(property)),
        Expr::Sequence(exprs) => exprs.iter().any(expr_captures),
        Expr::Template(parts) => parts.iter().any(template_captures),
        Expr::TaggedTemplate { tag, parts } => {
            expr_captures(tag) || parts.iter().any(template_captures)
        }
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_captures),
        Expr::ImportCall {
            specifier, options, ..
        } => expr_captures(specifier) || options.as_deref().is_some_and(expr_captures),
        Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
    }
}

fn obj_prop_captures(prop: &ObjProp) -> bool {
    match prop {
        ObjProp::Value { key, value, .. } => key_captures(key) || expr_captures(value),
        ObjProp::Method { .. } => true,
        ObjProp::Spread(expr) => expr_captures(expr),
    }
}

fn arg_captures(arg: &Arg) -> bool {
    match arg {
        Arg::Expr(expr) | Arg::Spread(expr) => expr_captures(expr),
    }
}

fn template_captures(part: &TemplatePart) -> bool {
    match part {
        TemplatePart::Text { .. } => false,
        TemplatePart::Expr(expr) => expr_captures(expr),
    }
}

fn key_captures(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_captures(expr),
        _ => false,
    }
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
        // what direct eval inside the function inherits — capture it
        // flattened, outermost first, before the body pushes nested scopes.
        let private_names: Vec<(String, String)> = self
            .private_scopes
            .iter()
            .flatten()
            .map(|(n, k)| (n.clone(), k.clone()))
            .collect();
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

    fn resolve_private(&self, name: &str) -> Option<String> {
        for scope in self.private_scopes.iter().rev() {
            if let Some((_, key)) = scope.iter().find(|(n, _)| n == name) {
                return Some(key.clone());
            }
        }
        None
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

    fn compile_scope(&mut self, stmts: &[Stmt], kind: ScopeKind) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        check_scope(stmts, &[], strict)?;
        if kind == ScopeKind::Module {
            check_module(stmts)?;
            if module_contains_new_target(stmts) {
                return Err(err("new.target is not allowed in module code"));
            }
        }
        if kind == ScopeKind::Block {
            let mut lexicals = Vec::new();
            for stmt in stmts {
                lexical_names(stmt, strict, &mut lexicals);
            }
            let mut names: Vec<String> = lexicals.into_iter().map(|(name, _)| name).collect();
            // Sloppy plain block functions are block-lexical bindings too —
            // lexical_names omits them exactly because they also hoist, but
            // for collision purposes they intervene precisely like a `let`.
            if !strict {
                for stmt in stmts {
                    if let Stmt::Function {
                        func,
                        annex_b: true,
                    } = stmt
                    {
                        if !func.is_generator && !func.is_async {
                            if let Some(name) = &func.name {
                                if !names.iter().any(|found| found == name) {
                                    names.push(name.clone());
                                }
                            }
                        }
                    }
                }
            }
            self.block_lexical_stack.push(names);
            let result = self.compile_scope_inner(stmts, kind);
            self.block_lexical_stack.pop();
            return result;
        }
        self.compile_scope_inner(stmts, kind)
    }

    fn compile_scope_inner(&mut self, stmts: &[Stmt], kind: ScopeKind) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        let saved_skip = self.skip_fn.clone();
        let saved_copy = self.copy_fn.clone();
        self.skip_fn.clear();
        self.copy_fn.clear();
        // Script lexical instantiation is checked before any var binding is
        // created. `let` colliding with an existing global var must throw
        // with no bindings from this script installed (ECMA-262 §16.1.7).
        if kind == ScopeKind::Script || kind == ScopeKind::Module {
            self.declare_lexicals(stmts, strict)?;
        }
        if kind != ScopeKind::Block {
            // ECMA-262 §19.2.1.4 (eval) and §16.1.7 (scripts): function
            // declarations instantiate before var-scoped names, so a
            // non-declarable global function throws before any var binding is
            // created. The global target validates with
            // CanDeclareGlobalFunction; declarative targets treat the name as
            // an ordinary var.
            let mut hoisted = Vec::new();
            for stmt in stmts {
                if let Some(func) = hoistable_func(stmt)
                    && let Some(name) = &func.name
                {
                    hoisted.push((name.clone(), func));
                }
            }
            for (name, func) in hoisted {
                self.declare(&name, DECL_FUNCTION)?;
                let role = Role::Function;
                let value = self.compile_func(func, role, None)?;
                self.init_name(&name, value)?;
                self.skip_fn.push(name);
            }
            let vars = collect_scope_var_names(stmts, strict);
            let mut seen = Vec::new();
            for name in vars {
                if seen.iter().any(|found| found == &name) {
                    continue;
                }
                seen.push(name.clone());
                // Annex B.3.3 does not create a var binding for a block
                // function whose name is already a parameter, including the
                // arguments object. A fresh binding here would be undefined
                // and would hide that parameter in the var environment of a
                // non-simple parameter list (ECMA-262 §B.3.3 with §10.2.11).
                let hides_param = kind == ScopeKind::Function
                    && self
                        .fn_param_names
                        .last()
                        .is_some_and(|params| params.iter().any(|param| param == &name));
                if hides_param {
                    continue;
                }
                let decl_kind = if kind == ScopeKind::Script {
                    DECL_GLOBAL
                } else {
                    DECL_VAR
                };
                self.declare(&name, decl_kind)?;
            }
            if kind == ScopeKind::Module {
                self.link_default_exports(stmts)?;
                self.module_eval_pc = Some(self.here()?);
            }
        }
        if kind != ScopeKind::Script && kind != ScopeKind::Module {
            self.declare_lexicals(stmts, strict)?;
        }
        // ECMA-262 §8.2.2/§14.3.3: a scope carrying using declarations runs
        // its disposal sequence on every exit — normal fall-through exactly
        // as abrupt unwind — so the statement list compiles inside a
        // synthetic try/finally whose finally emits the reverse-order
        // Dispose calls. Register pairs pre-allocate before the region:
        // declarations bypassed by control flow leave their method undefined,
        // which the dispose op reads as the no-op witness.
        let mut using_kinds: Vec<bool> = Vec::new();
        for stmt in stmts {
            if let Stmt::Var { kind, decls } = stmt {
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    let is_async = matches!(kind, VarKind::AwaitUsing);
                    for _ in decls {
                        using_kinds.push(is_async);
                    }
                }
            }
        }
        let using_count = using_kinds.len();
        if using_count == 0 {
            for stmt in stmts {
                self.compile_stmt(stmt)?;
            }
        } else {
            let mut entries = Vec::new();
            for is_async in using_kinds {
                let method = self.reg()?;
                let value = self.reg()?;
                let scratch = self.reg()?;
                self.emit(Op::LoadBool {
                    dst: method,
                    value: false,
                });
                self.emit(Op::LoadUndef { dst: value });
                entries.push(UsingEntry {
                    method,
                    value,
                    scratch,
                    is_async,
                });
            }
            self.using_frames.push(UsingFrame { entries, cursor: 0 });
            let try_at = self.emit(Op::Try {
                catch_pc: u32::MAX,
                finally_pc: u32::MAX,
                end_pc: 0,
            });
            for stmt in stmts {
                self.compile_stmt(stmt)?;
            }
            self.emit(Op::TryEnd);
            let frame = self
                .using_frames
                .pop()
                .ok_or_else(|| err("using frame missing"))?;
            let finally_pc = self.here()?;
            for entry in frame.entries.iter().rev() {
                if entry.is_async {
                    self.emit(Op::DisposeAsync {
                        method: entry.method,
                        value: entry.value,
                        scratch: entry.scratch,
                    });
                } else {
                    self.emit(Op::Dispose {
                        method: entry.method,
                        value: entry.value,
                    });
                }
            }
            self.emit(Op::FinallyEnd);
            let end_pc = self.here()?;
            let op = self.functions[self.current]
                .ops
                .get_mut(try_at)
                .ok_or_else(|| err("missing try"))?;
            if let Op::Try {
                catch_pc,
                finally_pc: finally_slot,
                end_pc: end_slot,
            } = op
            {
                *catch_pc = u32::MAX;
                *finally_slot = finally_pc;
                *end_slot = end_pc;
            }
        }
        self.skip_fn = saved_skip;
        self.copy_fn = saved_copy;
        Ok(())
    }

    fn declare_lexicals(
        &mut self,
        stmts: &[impl Borrow<Stmt>],
        strict: bool,
    ) -> Result<(), CompileError> {
        let mut names = Vec::new();
        for stmt in stmts {
            lexical_names(stmt.borrow(), strict, &mut names);
        }
        for (name, immutable) in &names {
            let kind = if *immutable { DECL_CONST } else { DECL_LET };
            self.declare(name, kind)?;
        }
        // BlockDeclarationInstantiation initializes block-level functions when
        // the block is entered (ECMA-262 §14.2.3): every function in strict
        // mode, plus generators and async functions in every mode — Annex B
        // var-hoisting never applies to them, so they are lexicals even in
        // sloppy code and would otherwise sit in the dead zone.
        for stmt in stmts {
            if let Stmt::Function {
                func,
                annex_b: true,
            } = stmt.borrow()
            {
                if strict || func.is_generator || func.is_async {
                    if let Some(name) = &func.name {
                        let value = self.compile_func(func, Role::Function, None)?;
                        self.init_name(name, value)?;
                        self.skip_fn.push(name.clone());
                    }
                }
            }
        }
        // Sloppy plain block functions are block-scoped bindings instantiated
        // at entry exactly like their strict counterparts (ECMA-262 §B.3.2 —
        // BlockDeclarationInstantiation); the annex-B var hoist is the
        // additional piece, copied across when the declaration itself
        // evaluates. Duplicates share one binding, last wins.
        if !strict {
            let mut declared: Vec<String> = Vec::new();
            for stmt in stmts {
                if let Stmt::Function {
                    func,
                    annex_b: true,
                } = stmt.borrow()
                {
                    if func.is_generator || func.is_async {
                        continue;
                    }
                    if let Some(name) = &func.name {
                        if !declared.iter().any(|found| found == name) {
                            declared.push(name.clone());
                            self.declare(name, DECL_LET)?;
                        }
                        let value = self.compile_func(func, Role::Function, None)?;
                        self.init_name(name, value)?;
                        let is_param = self
                            .fn_param_names
                            .last()
                            .is_some_and(|params| params.iter().any(|param| param == name));
                        let enclosing = self.block_lexical_stack.len().saturating_sub(1);
                        let is_blocked = self.block_lexical_stack[..enclosing]
                            .iter()
                            .any(|scope| scope.iter().any(|blocked| blocked == name));
                        if !is_param
                            && !is_blocked
                            && !self.copy_fn.iter().any(|found| found == name)
                        {
                            self.copy_fn.push(name.clone());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Refuses to compile one level deeper once the native stack is used up.
    fn check_stack(&self) -> Result<(), CompileError> {
        if stack::remaining() <= self.walk_bytes {
            return Err(err(stack::EXHAUSTED_MESSAGE));
        }
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        self.check_stack()?;
        match stmt {
            Stmt::Empty | Stmt::Debugger => {
                if matches!(stmt, Stmt::Debugger) {
                    self.emit(Op::Debugger);
                }
                Ok(())
            }
            Stmt::Block(body) => {
                // A block that declares no lexical binding gets no environment:
                // the one it would create is empty, and an empty declarative
                // environment is unobservable — nothing can name a binding in
                // it, `var` still instantiates in the variable environment, and
                // a nested `eval` declares into its own environment. Skipping
                // the per-entry allocation matters because a block inside a
                // loop would otherwise allocate one cell per iteration.
                if block_declares_lexicals(body) {
                    self.enter();
                    self.compile_scope(body, ScopeKind::Block)?;
                    self.leave();
                } else {
                    self.compile_scope(body, ScopeKind::Block)?;
                }
                Ok(())
            }
            Stmt::Expr(expr) => {
                let value = self.compile_expr(expr)?;
                if self.completing {
                    self.emit(Op::SetCompletion { src: value });
                }
                Ok(())
            }
            Stmt::Var { kind, decls } => self.compile_var(*kind, decls),
            Stmt::If {
                test,
                consequent,
                alternate,
            } => self.compile_if(test, consequent, alternate.as_deref()),
            Stmt::While { test, body } => self.compile_while(test, body, Vec::new()),
            Stmt::Do { body, test } => self.compile_do(body, test, Vec::new()),
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(
                init.as_ref(),
                test.as_ref(),
                update.as_ref(),
                body,
                Vec::new(),
            ),
            Stmt::ForIn { left, right, body } => self.compile_for_in(left, right, body, Vec::new()),
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            } => self.compile_for_of(left, right, body, Vec::new(), *is_await),
            Stmt::Continue(label) => self.jump_loop(label.as_deref(), true),
            Stmt::Break(label) => self.jump_loop(label.as_deref(), false),
            Stmt::Return(expr) => {
                if self.functions[self.current].script {
                    return Err(err("'return' is not allowed at script level"));
                }
                let src = if let Some(expr) = expr {
                    let value = self.compile_expr(expr)?;
                    // ECMA-262 §13.10.1 step 3: an explicit return expression in
                    // an async generator awaits before the completion crosses
                    // the generator boundary. Bare `return;` and implicit
                    // completion carry no await at all.
                    if self.functions[self.current].is_async
                        && self.functions[self.current].is_generator
                    {
                        let dst = self.reg()?;
                        self.emit(Op::Await { dst, src: value });
                        dst
                    } else {
                        value
                    }
                } else {
                    let dst = self.reg()?;
                    self.emit(Op::LoadUndef { dst });
                    dst
                };
                self.emit(Op::Return { src });
                Ok(())
            }
            Stmt::Throw(expr) => {
                let src = self.compile_expr(expr)?;
                self.emit(Op::Throw { src });
                Ok(())
            }
            Stmt::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(block, handler.as_ref(), finalizer.as_ref()),
            Stmt::Function { func, annex_b } => {
                let Some(name) = &func.name else {
                    return Err(err("function declaration requires a name"));
                };
                if self.copy_fn.iter().any(|found| found == name) {
                    // The closure already lives in the block-local binding —
                    // the statement's evaluation copies the binding's current
                    // value across to the variable environment (§B.3.2); when
                    // the hoist was suppressed no var binding exists and the
                    // copy is a no-op.
                    let src = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::GetName {
                        dst: src,
                        name: name_id,
                    });
                    self.emit(Op::SetVarName { name: name_id, src });
                    return Ok(());
                }
                if self.skip_fn.iter().any(|found| found == name) {
                    return Ok(());
                }
                // ECMA-262 §14.1.1 / Annex B.3.3. A strict `if (test) function f` is an early error.
                // Sloppy statement-position functions are vars, initialized when the statement runs.
                if self.functions[self.current].strict && !annex_b {
                    return Err(err(
                        "function declarations in strict mode must be at the top level or inside a block",
                    ));
                }
                let value = self.compile_func(func, Role::Function, None)?;
                self.set_name(name, value)
            }
            Stmt::Class(class) => self.compile_class_stmt(class),
            Stmt::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases, Vec::new()),
            Stmt::Label { name, body } => self.compile_label(name, body),
            Stmt::With { object, body } => {
                if self.functions[self.current].strict {
                    return Err(err("'with' is not allowed in strict mode"));
                }
                // §14.11 step 10: a with body that completes with the empty
                // value still yields `undefined`, so the completion register
                // resets before entry exactly as it does for the other
                // composite statements.
                self.reset_completion()?;
                let obj = self.compile_expr(object)?;
                self.emit(Op::EnterWith { obj });
                self.env_depth += 1;
                self.with_depth += 1;
                let res = self.compile_stmt(body);
                self.with_depth -= 1;
                res?;
                self.leave();
                Ok(())
            }
            Stmt::Module(item) => self.compile_module_item(item),
        }
    }

    fn compile_module_item(&mut self, item: &ModuleItem) -> Result<(), CompileError> {
        match item {
            ModuleItem::Import { .. }
            | ModuleItem::ExportNames { .. }
            | ModuleItem::ExportAll { .. } => Ok(()),
            ModuleItem::ExportDecl(stmt) => {
                if let Stmt::Function { func, .. } = stmt.as_ref()
                    && let Some(name) = &func.name
                    && self.skip_fn.iter().any(|found| found == name)
                {
                    return Ok(());
                }
                self.compile_stmt(stmt)
            }
            ModuleItem::ExportDefault { decl, expr } => {
                if let Some(stmt) = decl {
                    if matches!(stmt.as_ref(), Stmt::Function { .. }) {
                        return Ok(());
                    }
                    if let Stmt::Class(class) = stmt.as_ref() {
                        let hint = class.name.as_deref().or(Some("default"));
                        let value = self.compile_class(class, hint)?;
                        if let Some(name) = &class.name {
                            self.init_name(name, value)?;
                        }
                        return self.init_name("*default*", value);
                    }
                    return self.compile_stmt(stmt);
                }
                let Some(expr) = expr else {
                    return Err(err("export default has no value"));
                };
                let value = self.compile_expr_infer(expr, "default")?;
                self.init_name("*default*", value)
            }
        }
    }

    fn link_default_exports(&mut self, stmts: &[Stmt]) -> Result<(), CompileError> {
        for stmt in stmts {
            let Stmt::Module(ModuleItem::ExportDefault {
                decl: Some(inner), ..
            }) = stmt
            else {
                continue;
            };
            let Stmt::Function { func, .. } = inner.as_ref() else {
                continue;
            };
            let Some(name) = &func.name else {
                continue;
            };
            if name == "*default*" {
                continue;
            }
            let src = self.reg()?;
            let id = self.name_id(name)?;
            self.emit(Op::GetName { dst: src, name: id });
            self.init_name("*default*", src)?;
        }
        Ok(())
    }

    fn compile_var(&mut self, kind: VarKind, decls: &[VarDecl]) -> Result<(), CompileError> {
        for decl in decls {
            let dest = match kind {
                VarKind::Var => Dest::Var,
                VarKind::Let => Dest::Let,
                VarKind::Const | VarKind::Using | VarKind::AwaitUsing => Dest::Const,
            };
            if let Some(init) = &decl.init {
                // ECMA-262 §14.3.2.1: `var` resolves the binding before the
                // initializer runs. Inside `with`, that captures the object
                // binding so a later `delete` cannot retarget the write.
                if matches!(kind, VarKind::Var)
                    && let Binding::Ident(name) = &decl.binding
                {
                    self.declare(name, DECL_VAR)?;
                    let base = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::ResolveNameRef {
                        dst: base,
                        name: name_id,
                    });
                    let value = match Self::binding_hint(&decl.binding) {
                        Some(hint) => self.compile_expr_infer(init, hint)?,
                        None => self.compile_expr(init)?,
                    };
                    self.emit(Op::SetNameRef {
                        name: name_id,
                        ref_obj: base,
                        src: value,
                    });
                    continue;
                }
                let value = match Self::binding_hint(&decl.binding) {
                    Some(hint) => self.compile_expr_infer(init, hint)?,
                    None => self.compile_expr(init)?,
                };
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    // ECMA-262 §14.3.3.1: the resource validates and captures
                    // its dispose method before the binding initializes, so a
                    // non-disposable acquisition throws while the name is
                    // still uninitialized. The value copies into the scope's
                    // pre-allocated pair — the disposal sequence never reads
                    // the binding itself, sidestepping TDZ entirely.
                    let (method_reg, value_reg) = {
                        let frame = self
                            .using_frames
                            .last_mut()
                            .ok_or_else(|| err("using declaration outside a disposal scope"))?;
                        let entry = frame
                            .entries
                            .get(frame.cursor)
                            .ok_or_else(|| err("using declarator without a disposal slot"))?;
                        let pair = (entry.method, entry.value);
                        frame.cursor += 1;
                        pair
                    };
                    if matches!(kind, VarKind::AwaitUsing) {
                        self.emit(Op::UsingAcquireAsync {
                            dst: method_reg,
                            src: value,
                        });
                    } else {
                        self.emit(Op::UsingAcquire {
                            dst: method_reg,
                            src: value,
                        });
                    }
                    self.emit(Op::Move {
                        dst: value_reg,
                        src: value,
                    });
                }
                self.bind(&decl.binding, value, dest)?;
            } else if kind != VarKind::Var {
                // LexicalBinding without an initializer is initialized to
                // undefined (ECMA-262 §14.3.1.2). `const` without an
                // initializer is rejected by the parser before this point.
                let value = self.reg()?;
                self.emit(Op::LoadUndef { dst: value });
                self.bind(&decl.binding, value, dest)?;
            }
        }
        Ok(())
    }

    /// ECMA-262 UpdateEmpty semantics: composite statements complete with
    /// `undefined` — never the empty completion — when their bodies produce
    /// no value, so the completion register resets before the statement runs.
    /// Value-producing statements inside the body overwrite it afterward.
    fn reset_completion(&mut self) -> Result<(), CompileError> {
        if self.completing {
            let reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: reg });
            self.emit(Op::SetCompletion { src: reg });
        }
        Ok(())
    }

    /// If-clause statement positions holding a bare sloppy function compile
    /// as if the function were the sole item of a synthetic block — the
    /// synthetic scope carries its block-local binding while the annex-B
    /// hoist plus copy still apply (ECMA-262 §B.3.3).
    fn compile_if_body(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        let sloppy = !self.functions[self.current].strict;
        if sloppy {
            if let Stmt::Function { func, .. } = stmt {
                if !func.is_generator && !func.is_async && func.name.is_some() {
                    // The parser marks statement positions `annex_b: false`
                    // since the flag tracks block membership — but the
                    // synthetic block *is* the annex-B production (§B.3.3),
                    // so the copy compiled here carries the flag itself.
                    if stack::remaining() / COPY_WALK_FACTOR <= self.walk_bytes {
                        return Err(err(stack::EXHAUSTED_MESSAGE));
                    }
                    let fixed = Stmt::Function {
                        func: func.clone(),
                        annex_b: true,
                    };
                    self.enter();
                    self.compile_scope(std::slice::from_ref(&fixed), ScopeKind::Block)?;
                    self.leave();
                    return Ok(());
                }
            }
        }
        self.compile_stmt(stmt)
    }

    fn compile_if(
        &mut self,
        test: &Expr,
        consequent: &Stmt,
        alternate: Option<&Stmt>,
    ) -> Result<(), CompileError> {
        let strict = self.functions[self.current].strict;
        reject_bare_lexical(consequent, strict, false)?;
        self.reset_completion()?;
        if let Some(alt) = alternate {
            reject_bare_lexical(alt, strict, false)?;
        }
        let test = self.compile_expr(test)?;
        let else_jump = self.jump_if(test, WHEN_FALSY);
        self.compile_if_body(consequent)?;
        if let Some(alt) = alternate {
            let end_jump = self.jump(0);
            let else_pc = self.here()?;
            self.patch(else_jump, else_pc)?;
            self.compile_if_body(alt)?;
            let end_pc = self.here()?;
            self.patch(end_jump, end_pc)?;
        } else {
            let end_pc = self.here()?;
            self.patch(else_jump, end_pc)?;
        }
        Ok(())
    }

    fn compile_while(
        &mut self,
        test: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let loop_pc = self.here()?;
        let test = self.compile_expr(test)?;
        let end_jump = self.jump_if(test, WHEN_FALSY);
        self.push_loop(labels, self.env_depth, self.env_depth, true, None);
        self.compile_stmt(body)?;
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        self.patch(end_jump, end_pc)?;
        self.finish_loop(loop_pc, end_pc)
    }

    fn compile_do(
        &mut self,
        body: &Stmt,
        test: &Expr,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let loop_pc = self.here()?;
        self.push_loop(labels, self.env_depth, self.env_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        let test = self.compile_expr(test)?;
        let again = self.jump_if(test, WHEN_TRUTHY);
        self.patch(again, loop_pc)?;
        let end_pc = self.here()?;
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(end_pc)
    }

    fn compile_for(
        &mut self,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reset_completion()?;
        let lexical = matches!(
            init,
            Some(ForInit::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            })
        );
        if let Some(ForInit::Decl {
            kind: VarKind::Var,
            decls,
        }) = init
        {
            self.compile_var(VarKind::Var, decls)?;
        } else if let Some(ForInit::Expr(expr)) = init {
            let _ = self.compile_expr(expr)?;
        }
        if lexical {
            let ForInit::Decl { kind, decls } =
                init.ok_or_else(|| err("missing for initializer"))?
            else {
                return Err(err("missing for lexical initializer"));
            };
            if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                return self.compile_for_using(*kind, decls, test, update, body, labels);
            }
            self.compile_for_lexical(*kind, decls, test, update, body, labels)
        } else {
            self.compile_for_plain(test, update, body, labels)
        }
    }

    /// C-style `for (using x = …;;)`: the resource acquires once in the
    /// loop's own scope and disposes when the loop completes — exhaustion,
    /// break, return, or throw — so the loop compiles inside a try/finally
    /// whose depth padding comes from the scope the binding lives in
    /// (ECMA-262 §14.7.4.1 with §14.3.3).
    fn compile_for_using(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.enter();
        let is_async = matches!(kind, VarKind::AwaitUsing);
        let mut entries = Vec::new();
        // The region opens before the first acquisition: when a later
        // initializer throws, the resources already acquired must still
        // dispose — and the undefined-method witness in each unacquired
        // register pair keeps the sequence exact (ECMA-262 §14.3.3.1).
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        for decl in decls {
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                return Err(err("using declaration requires an initializer"));
            };
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            self.emit(Op::LoadBool {
                dst: method,
                value: false,
            });
            if is_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
            self.declare_binding(&decl.binding, VarKind::Const)?;
            self.bind(&decl.binding, value, Dest::Const)?;
            entries.push((method, value_reg, scratch));
        }
        self.compile_for_plain(test, update, body, labels)?;
        self.emit(Op::TryEnd);
        let finally_pc = self.here()?;
        for (method, value_reg, scratch) in entries.iter().rev() {
            if is_async {
                self.emit(Op::DisposeAsync {
                    method: *method,
                    value: *value_reg,
                    scratch: *scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: *method,
                    value: *value_reg,
                });
            }
        }
        self.emit(Op::FinallyEnd);
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_pc = u32::MAX;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        self.leave();
        Ok(())
    }

    fn compile_for_plain(
        &mut self,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        let loop_pc = self.here()?;
        let end_jump = if let Some(test) = test {
            let value = self.compile_expr(test)?;
            Some(self.jump_if(value, WHEN_FALSY))
        } else {
            None
        };
        let continue_depth = self.env_depth;
        self.push_loop(labels, self.env_depth, continue_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        if let Some(update) = update {
            let _ = self.compile_expr(update)?;
        }
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        if let Some(index) = end_jump {
            self.patch(index, end_pc)?;
        }
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(end_pc)
    }

    /// Per-iteration environment for `for (let/const ...)`.
    ///
    /// ECMA-262 §14.7.4.3. The body closes over the environment from before the
    /// update; the update runs in a fresh environment whose result feeds the next copy.
    fn compile_for_lexical(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.reject_for_head_var_collisions(decls, body)?;
        // Per-iteration copy semantics are observable only through a closure
        // (or direct `eval`) that retains an earlier iteration's binding.
        // Without one, the loop runs in a single environment exactly as a
        // `var` loop does; the copies could never be distinguished.
        if !decls.iter().any(decl_captures)
            && !test.is_some_and(expr_captures)
            && !update.is_some_and(expr_captures)
            && !stmt_captures(body)
        {
            return self.compile_for_lexical_flat(kind, decls, test, update, body, labels);
        }
        // Per-iteration copy semantics (ECMA-262 §14.7.4.3): the initializer
        // destructures exactly once; every later iteration creates fresh
        // bindings initialized by copying the previous iteration's values by
        // NAME — never by re-destructuring the original source. The carried
        // slots therefore hold one register per bound name rather than the
        // destructuring source.
        type Carried = (Vec<String>, Vec<(String, u32)>);
        let mut carried: Vec<Carried> = Vec::new();
        self.enter();
        for decl in decls {
            let mut names = Vec::new();
            bound_names(&decl.binding, &mut names);
            // A classic for-loop `let` may omit the initializer; the binding
            // starts undefined exactly as a no-initializer lexical declaration
            // does, and the per-iteration copies proceed by name either way
            // (ECMA-262 §14.7.4.3 step 2, §14.3.1.2). `const` without an
            // initializer is a parse error before compilation.
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                if matches!(kind, VarKind::Const) {
                    // `for (const x; ...)` omits the required initializer —
                    // the per-iteration form only forgives `let`
                    // (ECMA-262 §14.7.4.1 early error, §14.3.1).
                    return Err(err("missing initializer in for-loop lexical declaration"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            self.declare_binding(&decl.binding, kind)?;
            self.bind(&decl.binding, value, dest_kind(kind))?;
            let mut slots = Vec::new();
            for name in &names {
                let dst = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName { dst, name: name_id });
                slots.push((name.clone(), dst));
            }
            carried.push((names, slots));
        }
        self.leave();
        let loop_pc = self.here()?;
        let body_depth = self.env_depth + 1;
        self.enter();
        for (names, slots) in &carried {
            for (name, slot) in names.iter().zip(slots.iter()) {
                self.declare(
                    name,
                    if matches!(kind, VarKind::Const) {
                        DECL_CONST
                    } else {
                        DECL_LET
                    },
                )?;
                self.init_name(name, slot.1)?;
            }
        }
        let end_jump = if let Some(test) = test {
            let value = self.compile_expr(test)?;
            Some(self.jump_if(value, WHEN_FALSY))
        } else {
            None
        };
        self.push_loop(labels, self.env_depth - 1, body_depth, true, None);
        self.compile_stmt(body)?;
        let continue_pc = self.here()?;
        // Copy every bound name forward: read the values out of the closing
        // iteration environment, open the next one, and initialize the fresh
        // bindings there before the update expression runs (ECMA-262
        // §14.7.4.4 — the update evaluates in the new iteration's scope).
        let mut temps = Vec::new();
        for (names, _) in &carried {
            let mut regs = Vec::new();
            for name in names {
                let dst = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName { dst, name: name_id });
                regs.push((name.clone(), dst));
            }
            temps.push(regs);
        }
        self.leave();
        self.enter();
        for regs in &temps {
            for (name, reg) in regs {
                self.declare(
                    name,
                    if matches!(kind, VarKind::Const) {
                        DECL_CONST
                    } else {
                        DECL_LET
                    },
                )?;
                self.init_name(name, *reg)?;
            }
        }
        if let Some(update) = update {
            let _ = self.compile_expr(update)?;
        }
        // After the update, capture the values back into the carried slots so
        // the next loop-top copy observes them.
        for (index, (names, _)) in carried.iter().enumerate() {
            for (name, slot) in names.iter().zip(carried[index].1.iter()) {
                let src = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::GetName {
                    dst: src,
                    name: name_id,
                });
                self.emit(Op::Move { dst: slot.1, src });
            }
        }
        self.leave();
        let _ = self.jump(loop_pc);
        if let Some(index) = end_jump {
            // The test-false path is still inside the body environment. The compiler
            // depth is already balanced by the normal-path LeaveEnv.
            let cleanup = self.here()?;
            self.emit(Op::LeaveEnv);
            self.patch(index, cleanup)?;
        }
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(self.here()?)
    }

    /// `for (let …)` whose bindings nothing can capture: one environment for
    /// the whole loop.
    ///
    /// Spec: ECMA-262 §14.7.4.3 — a fresh environment per iteration is
    /// observable only through a closure or direct `eval` that retains an
    /// earlier iteration's binding, and [`Self::compile_for_lexical`] only
    /// takes this path when none can occur. The loop is then exactly a plain
    /// loop over one lexical environment.
    fn compile_for_lexical_flat(
        &mut self,
        kind: VarKind,
        decls: &[VarDecl],
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.enter();
        for decl in decls {
            let value = if let Some(init) = &decl.init {
                self.compile_expr(init)?
            } else {
                if matches!(kind, VarKind::Const) {
                    // `for (const x; ...)` omits the required initializer —
                    // the per-iteration form only forgives `let`
                    // (ECMA-262 §14.7.4.1 early error, §14.3.1).
                    return Err(err("missing initializer in for-loop lexical declaration"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            self.declare_binding(&decl.binding, kind)?;
            self.bind(&decl.binding, value, dest_kind(kind))?;
        }
        let result = self.compile_for_plain(test, update, body, labels);
        self.leave();
        result
    }

    /// ECMA-262 §14.7.5.4/§14.7.5.6 early errors: a lexical loop head's
    /// bound names must not collide with the body's var-declared names.
    /// Genuine vars only — same-named block functions suppress their annex-B
    /// hoist rather than erroring, exactly as the classic-for path handles.
    /// ECMA-262 §14.7.4.1 early error: a classic `for` head's lexical bound
    /// names must not occur in the var-declared names of the body.
    ///
    /// Loop-header lexicals suppress the annex-B hoist of a same-named block
    /// function in the body rather than colliding with it (ECMA-262 §B.3.2),
    /// so only genuine vars count. Both the per-iteration and the flat loop
    /// lowering run this check.
    fn reject_for_head_var_collisions(
        &self,
        decls: &[VarDecl],
        body: &Stmt,
    ) -> Result<(), CompileError> {
        let mut head_names = Vec::new();
        for decl in decls {
            bound_names(&decl.binding, &mut head_names);
        }
        let mut body_vars = Vec::new();
        let strict = self.functions[self.current].strict;
        collect_vars_stmt(body, &mut body_vars, strict, true, &head_names);
        for name in &head_names {
            if body_vars.iter().any(|found| found == name) {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
        Ok(())
    }

    fn reject_head_var_collisions(&self, left: &ForLeft, body: &Stmt) -> Result<(), CompileError> {
        if let ForLeft::Decl {
            kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
            binding,
            ..
        } = left
        {
            let mut head_names = Vec::new();
            bound_names(binding, &mut head_names);
            let mut body_vars = Vec::new();
            let strict = self.functions[self.current].strict;
            collect_vars_stmt(body, &mut body_vars, strict, true, &head_names);
            for name in &head_names {
                if body_vars.iter().any(|found| found == name) {
                    return Err(err(format!(
                        "identifier '{name}' has already been declared"
                    )));
                }
            }
        }
        Ok(())
    }

    fn compile_for_in(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        let lexical = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        // Same head-evaluation TDZ scope as for-of (ECMA-262 §14.7.5.6).
        if lexical {
            self.enter();
            if let ForLeft::Decl { kind, binding, .. } = left {
                self.declare_binding(binding, *kind)?;
            }
        }
        if let ForLeft::Decl {
            kind: VarKind::Var,
            binding: Binding::Ident(name),
            init: Some(init),
        } = left
        {
            // Annex B.3.5: the initializer runs once, before the right-hand
            // side, and the binding keeps that value when the loop is empty.
            if self.functions[self.current].strict {
                return Err(err("for-in initializer is not allowed in strict mode"));
            }
            let value = self.compile_expr(init)?;
            self.set_name(name, value)?;
        }
        let obj = self.compile_expr(right)?;
        let iter = self.reg()?;
        self.emit(Op::ForIn { dst: iter, obj });
        let loop_pc = self.here()?;
        let key = self.reg()?;
        let done = self.emit(Op::ForInNext {
            dst: key,
            iter,
            done_pc: 0,
        });
        let outer = self.env_depth;
        if lexical {
            self.enter();
        }
        self.bind_for_left(left, key)?;
        self.push_loop(labels, outer, outer, true, None);
        self.compile_stmt(body)?;
        if lexical {
            self.leave();
        }
        let _ = self.jump(loop_pc);
        let end_pc = self.here()?;
        self.patch(done, end_pc)?;
        let result = self.finish_loop(loop_pc, end_pc);
        if lexical {
            self.leave();
        }
        result
    }

    fn compile_for_of(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
        is_await: bool,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        if is_await {
            return self.compile_for_await_of(left, right, body, labels);
        }
        let lexical = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        // Spec: ECMA-262 §14.7.5.6 (`ForIn/OfHeadEvaluation`) — a lexical head
        // declaration instantiates its bindings in a fresh environment before
        // the right side evaluates, so a self-referencing expression like
        // `for (const x of [x])` reads the uninitialized binding and throws.
        if lexical {
            self.enter();
            if let ForLeft::Decl { kind, binding, .. } = left {
                self.declare_binding(binding, *kind)?;
            }
        }
        let iterable = self.compile_expr(right)?;
        let iter = self.reg()?;
        let next_fn = self.reg()?;
        self.emit(Op::GetIterator {
            dst: iter,
            next: next_fn,
            src: iterable,
        });
        // ECMA-262 §14.7.5.6/§7.4.8 — IteratorClose runs on every abrupt
        // completion of the loop body: throw, return, break — but never when
        // the iterator exhausts. Routing the whole loop through a synthetic
        // finally region makes the ordering correct by construction: nested
        // finally blocks run first, the close follows as the completion
        // unwinds, and a throwing close supersedes exactly as a user-written
        // ECMA-262 §14.7.5.6/§7.4.8 — IteratorClose runs exactly when the
        // loop BODY completes abruptly: throw, return, break, binding
        // errors. Errors from the iteration machinery itself — next() or
        // result inspection — bypass the close, so the step happens outside
        // the guarded region and the body is guarded per iteration. The
        // body_done flag distinguishes normal completion (iterate on) from
        // abrupt ones in the finally region, whose interception ordering is
        // correct by construction for nested finally blocks. The wrap scope
        // exists purely for depth: the try record's env_len must sit
        // strictly deeper than the break unwind target, or the strict-
        // inequality interception scan never routes exits into the close.
        let pre_depth = self.env_depth;
        self.enter();
        let body_done = self.reg()?;
        // A using head binds one resource per iteration; its disposal hooks
        // the same per-iteration finally region as the iterator close, so
        // normal iterations dispose exactly as abrupt ones do. The register
        // triple is shared across iterations and reset at region entry — an
        // acquisition failure leaves it undefined rather than double-disposing
        // the previous iteration's resource.
        let using_head = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        let using_async = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::AwaitUsing,
                ..
            }
        );
        let using_regs = if using_head {
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            Some((method, value_reg, scratch))
        } else {
            None
        };
        let loop_pc = self.here()?;
        let value = self.reg()?;
        let done = self.emit(Op::IterStep {
            dst: value,
            iter,
            next: next_fn,
            done_pc: 0,
        });
        let inner_depth = self.env_depth;
        // Every iteration enters a fresh scope, lexical head or not: the
        // continue unwind must find the close region strictly deeper than
        // its target so the interception scan retires the record through
        // the finally path — with the iteration's flag preset the close
        // itself stays silent. Uniform depth keeps var- and let-headed
        // loops on one code path.
        self.enter();
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.emit(Op::LoadBool {
            dst: body_done,
            value: false,
        });
        self.bind_for_left(left, value)?;
        if let Some((method_reg, value_reg, _)) = using_regs {
            self.emit(Op::LoadBool {
                dst: method_reg,
                value: false,
            });
            if using_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method_reg,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method_reg,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
        }
        self.push_loop_close(
            labels,
            pre_depth,
            inner_depth,
            true,
            Some(iter),
            true,
            Some(body_done),
        );
        self.compile_stmt(body)?;
        self.emit(Op::LoadBool {
            dst: body_done,
            value: true,
        });
        self.emit(Op::TryEnd);
        let after_try = self.here()?;
        // Normal completion reaches here through the finally region with the
        // iteration environment still active — the close skips and the
        // per-iteration scope exits before stepping again. Abrupt exits
        // unwind past both leaves through the runtime's env restoration.
        self.leave();
        let _ = self.jump(loop_pc);
        let finally_pc = self.here()?;
        if let Some((method_reg, value_reg, scratch)) = using_regs {
            if using_async {
                self.emit(Op::DisposeAsync {
                    method: method_reg,
                    value: value_reg,
                    scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: method_reg,
                    value: value_reg,
                });
            }
        }
        let skip_close = self.jump_if(body_done, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let done_pc = self.here()?;
        self.patch(done, done_pc)?;
        {
            let op = self.functions[self.current]
                .ops
                .get_mut(try_at)
                .ok_or_else(|| err("missing try"))?;
            if let Op::Try {
                catch_pc,
                finally_pc: finally_slot,
                end_pc: end_slot,
            } = op
            {
                *catch_pc = u32::MAX;
                *finally_slot = finally_pc;
                *end_slot = after_try;
            }
        }
        self.leave();
        let after_leave = self.here()?;
        let result = self.finish_loop(loop_pc, after_leave);
        if lexical {
            self.leave();
        }
        result
    }

    /// `for await (… of …)` (ECMA-262 §14.7.5.7): each step calls the
    /// iterator's `next`, awaits the result promise, and reads `done`/`value`
    /// off the resolved object. Iterator acquisition uses the same protocol
    /// walk as sync iteration — async iterators chain `Symbol.iterator` to
    /// `this` through `%IteratorPrototype%`, while sync iterables step through
    /// their own `next` and have their results awaited, which matches the
    /// async-from-sync wrapper's observable stepping order.
    fn compile_for_await_of(
        &mut self,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        reject_bare_lexical(body, self.functions[self.current].strict, true)?;
        self.reject_head_var_collisions(left, body)?;
        self.reset_completion()?;
        let iterable = self.compile_expr(right)?;
        let iter = self.reg()?;
        self.emit(Op::GetAsyncIterator {
            dst: iter,
            src: iterable,
        });
        // Wrap scope and flag live outside the loop cycle — see compile_for_of
        // for the close architecture this mirrors.
        let pre_depth = self.env_depth;
        self.enter();
        let body_done = self.reg()?;
        // The using-head disposal integration mirrors compile_for_of —
        // acquisition per iteration inside the region, disposal ahead of the
        // close gate in its finally.
        let using_head = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::Using | VarKind::AwaitUsing,
                ..
            }
        );
        let using_async = matches!(
            left,
            ForLeft::Decl {
                kind: VarKind::AwaitUsing,
                ..
            }
        );
        let using_regs = if using_head {
            let method = self.reg()?;
            let value_reg = self.reg()?;
            let scratch = self.reg()?;
            Some((method, value_reg, scratch))
        } else {
            None
        };
        let loop_pc = self.here()?;
        // result = await iter.next()
        let next_method = self.reg()?;
        let key_next = self.load_string("next")?;
        self.emit(Op::GetProp {
            dst: next_method,
            obj: iter,
            key: key_next,
        });
        let raw = self.reg()?;
        self.emit(Op::ArgMark);
        self.emit(Op::Call {
            dst: raw,
            callee: next_method,
            this_reg: iter,
            mode: CALL_METHOD,
        });
        let resolved = self.reg()?;
        self.emit(Op::Await {
            dst: resolved,
            src: raw,
        });
        // if resolved.done → exit
        let done_val = self.reg()?;
        let key_done = self.load_string("done")?;
        self.emit(Op::GetProp {
            dst: done_val,
            obj: resolved,
            key: key_done,
        });
        let skip_body = self.emit(Op::JumpIf {
            src: done_val,
            pc: 0,
            when: WHEN_TRUTHY,
        });
        let value = self.reg()?;
        let key_value = self.load_string("value")?;
        self.emit(Op::GetProp {
            dst: value,
            obj: resolved,
            key: key_value,
        });
        // The close architecture mirrors compile_for_of exactly. Async
        // iteration adds no new completion shapes: the await machinery sits
        // in the unguarded step sequence, so protocol errors bypass the
        // close while body completions route through the per-iteration
        // region.
        let inner_depth = self.env_depth;
        self.enter();
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.emit(Op::LoadBool {
            dst: body_done,
            value: false,
        });
        self.bind_for_left(left, value)?;
        if let Some((method_reg, value_reg, _)) = using_regs {
            self.emit(Op::LoadBool {
                dst: method_reg,
                value: false,
            });
            if using_async {
                self.emit(Op::UsingAcquireAsync {
                    dst: method_reg,
                    src: value,
                });
            } else {
                self.emit(Op::UsingAcquire {
                    dst: method_reg,
                    src: value,
                });
            }
            self.emit(Op::Move {
                dst: value_reg,
                src: value,
            });
        }
        self.push_loop_close(
            labels,
            pre_depth,
            inner_depth,
            true,
            Some(iter),
            true,
            Some(body_done),
        );
        self.compile_stmt(body)?;
        self.emit(Op::LoadBool {
            dst: body_done,
            value: true,
        });
        self.emit(Op::TryEnd);
        let after_try = self.here()?;
        self.leave();
        let _ = self.jump(loop_pc);
        let finally_pc = self.here()?;
        if let Some((method_reg, value_reg, scratch)) = using_regs {
            if using_async {
                self.emit(Op::DisposeAsync {
                    method: method_reg,
                    value: value_reg,
                    scratch,
                });
            } else {
                self.emit(Op::Dispose {
                    method: method_reg,
                    value: value_reg,
                });
            }
        }
        let skip_close = self.jump_if(body_done, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let close_pc = self.here()?;
        self.patch(skip_body, close_pc)?;
        {
            let op = self.functions[self.current]
                .ops
                .get_mut(try_at)
                .ok_or_else(|| err("missing try"))?;
            if let Op::Try {
                catch_pc,
                finally_pc: finally_slot,
                end_pc: end_slot,
            } = op
            {
                *catch_pc = u32::MAX;
                *finally_slot = finally_pc;
                *end_slot = after_try;
            }
        }
        self.leave();
        let after_leave = self.here()?;
        self.finish_loop(loop_pc, after_leave)
    }

    fn bind_for_left(&mut self, left: &ForLeft, src: u32) -> Result<(), CompileError> {
        match left {
            ForLeft::Decl { kind, binding, .. } => {
                // Using bindings declare per iteration exactly as let/const
                // do — the fresh-binding closure capture semantics are the
                // same even though acquisition itself is immutable.
                if matches!(
                    kind,
                    VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing
                ) {
                    self.declare_binding(binding, *kind)?;
                }
                self.bind(binding, src, dest_kind(*kind))
            }
            ForLeft::Expr(expr) => self.assign_to(expr, src),
        }
    }

    fn declare_binding(&mut self, binding: &Binding, kind: VarKind) -> Result<(), CompileError> {
        let mut names = Vec::new();
        bound_names(binding, &mut names);
        let decl = match kind {
            VarKind::Var => DECL_VAR,
            VarKind::Using | VarKind::AwaitUsing => DECL_CONST,
            VarKind::Let => DECL_LET,
            VarKind::Const => DECL_CONST,
        };
        for name in names {
            self.declare(&name, decl)?;
        }
        Ok(())
    }

    fn push_loop(
        &mut self,
        labels: Vec<String>,
        break_depth: u32,
        continue_depth: u32,
        can_continue: bool,
        iter: Option<u32>,
    ) {
        self.push_loop_close(
            labels,
            break_depth,
            continue_depth,
            can_continue,
            iter,
            false,
            None,
        );
    }

    fn push_loop_close(
        &mut self,
        labels: Vec<String>,
        break_depth: u32,
        continue_depth: u32,
        can_continue: bool,
        iter: Option<u32>,
        fin_close: bool,
        done_reg: Option<u32>,
    ) {
        self.loops.push(Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            can_continue,
            iter,
            break_depth,
            continue_depth,
            fin_close,
            done_reg,
        });
    }

    fn finish_loop(&mut self, continue_pc: u32, break_pc: u32) -> Result<(), CompileError> {
        self.patch_continues_to(continue_pc)?;
        self.finish_breaks(break_pc)
    }

    fn patch_continues_to(&mut self, pc: u32) -> Result<(), CompileError> {
        let continues = self
            .loops
            .last()
            .map(|frame| frame.continues.clone())
            .ok_or_else(|| err("continue target missing"))?;
        for index in continues {
            self.patch(index, pc)?;
        }
        Ok(())
    }

    fn finish_breaks(&mut self, pc: u32) -> Result<(), CompileError> {
        let frame = self
            .loops
            .pop()
            .ok_or_else(|| err("break target missing"))?;
        for index in frame.breaks {
            self.patch(index, pc)?;
        }
        Ok(())
    }

    fn jump_loop(&mut self, label: Option<&str>, is_continue: bool) -> Result<(), CompileError> {
        let frame = self
            .loops
            .iter()
            .rev()
            .find(|frame| {
                if is_continue && !frame.can_continue {
                    return false;
                }
                match label {
                    Some(name) => frame.labels.iter().any(|found| found == name),
                    None => true,
                }
            })
            .ok_or_else(|| {
                if is_continue {
                    err("'continue' outside of a loop")
                } else {
                    err("'break' has no target")
                }
            })?;
        let depth = if is_continue {
            frame.continue_depth
        } else {
            frame.break_depth
        };
        let iter = if is_continue { None } else { frame.iter };
        if let Some(iter) = iter
            && !frame.fin_close
        {
            self.emit(Op::IterClose { iter });
        }
        // A continue completes the iteration normally even when it exits
        // inner close-guarded loops abruptly: presetting the target loop's
        // body_done flag routes its own region through the no-close path,
        // while inner loops keep their flags false and close exactly as the
        // spec's abrupt-completion rule requires.
        if is_continue {
            let target_done = self
                .loops
                .iter()
                .rev()
                .find(|frame| {
                    if !frame.can_continue {
                        return false;
                    }
                    match label {
                        Some(name) => frame.labels.iter().any(|found| found == name),
                        None => true,
                    }
                })
                .and_then(|frame| frame.done_reg);
            if let Some(done_reg) = target_done {
                self.emit(Op::LoadBool {
                    dst: done_reg,
                    value: true,
                });
            }
        }
        let index = self.unwind(depth, 0);
        if is_continue {
            self.loops
                .iter_mut()
                .rev()
                .find(|frame| {
                    if !frame.can_continue {
                        return false;
                    }
                    match label {
                        Some(name) => frame.labels.iter().any(|found| found == name),
                        None => true,
                    }
                })
                .ok_or_else(|| err("'continue' outside of a loop"))?
                .continues
                .push(index);
        } else {
            self.loops
                .iter_mut()
                .rev()
                .find(|frame| match label {
                    Some(name) => frame.labels.iter().any(|found| found == name),
                    None => true,
                })
                .ok_or_else(|| err("'break' has no target"))?
                .breaks
                .push(index);
        }
        Ok(())
    }

    fn compile_label(&mut self, name: &str, body: &Stmt) -> Result<(), CompileError> {
        // ECMA-262 §14.13.1: a LabelledItem is only ever a Statement or —
        // in sloppy mode, per Annex B.3.2 — a plain function declaration.
        // Generators, async functions, classes, and lexical declarations
        // are early errors in every mode.
        let mut probe = body;
        while let Stmt::Label { body: inner, .. } = probe {
            probe = inner;
        }
        match probe {
            Stmt::Function { func, .. } if func.is_generator || func.is_async => {
                return Err(err(
                    "labelled function declarations must be plain functions",
                ));
            }
            Stmt::Class(_)
            | Stmt::Var {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                ..
            } => {
                return Err(err("lexical declarations cannot appear as labelled items"));
            }
            _ => {}
        }
        let mut labels = vec![name.to_owned()];
        let mut current = body;
        while let Stmt::Label { name, body } = current {
            labels.push(name.clone());
            current = body;
        }
        match current {
            Stmt::While { test, body } => self.compile_while(test, body, labels),
            Stmt::Do { body, test } => self.compile_do(body, test, labels),
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(init.as_ref(), test.as_ref(), update.as_ref(), body, labels),
            Stmt::ForIn { left, right, body } => self.compile_for_in(left, right, body, labels),
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
            } => self.compile_for_of(left, right, body, labels, *is_await),
            Stmt::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases, labels),
            other => {
                self.push_loop(labels, self.env_depth, self.env_depth, false, None);
                self.compile_stmt(other)?;
                let end_pc = self.here()?;
                self.finish_breaks(end_pc)
            }
        }
    }

    fn compile_try(
        &mut self,
        block: &[Stmt],
        handler: Option<&ae_js_syntax::Catch>,
        finalizer: Option<&Vec<Stmt>>,
    ) -> Result<(), CompileError> {
        if handler.is_none() && finalizer.is_none() {
            return Err(err("'try' requires 'catch' or 'finally'"));
        }
        self.reset_completion()?;
        // ECMA-262 §14.15.2 step sequencing: when the finally clause
        // completes normally the statement's completion is the try (or
        // catch) completion — the finally's own normal value is discarded.
        // The capture register preserves the pre-finally completion across
        // the region, and the restore inside the finally tail runs on every
        // entry kind; abrupt entries are unaffected because their pending
        // completion supersedes the register at frame resolution.
        let saved = if finalizer.is_some() {
            Some(self.reg()?)
        } else {
            None
        };
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        self.enter();
        self.compile_scope(block, ScopeKind::Block)?;
        self.leave();
        if let Some(saved) = saved {
            self.emit(Op::LoadCompletion { dst: saved });
        }
        self.emit(Op::TryEnd);
        let catch_pc = if let Some(catch) = handler {
            let pc = self.here()?;
            self.enter();
            if let Some(param) = &catch.param {
                self.declare_binding(param, VarKind::Let)?;
                let exc = self.reg()?;
                self.emit(Op::LoadException { dst: exc });
                self.bind(param, exc, Dest::Let)?;
            }
            // The catch body's block is its own declarative environment
            // nested inside the parameter scope (ECMA-262 §14.15.3) — sharing
            // one environment would conflate block-level bindings with the
            // parameter binding of the same name.
            self.enter();
            self.compile_scope(&catch.body, ScopeKind::Block)?;
            self.leave();
            self.leave();
            if let Some(saved) = saved {
                self.emit(Op::LoadCompletion { dst: saved });
            }
            // The catch-completion path re-enters the ordinary try lifecycle:
            // TryEnd pops the activation's record — or routes into the finally
            // region when one exists — so the frame's try-record stack stays
            // ordered and an enclosing try never observes the stale inner
            // record above its own (ECMA-262 §14.15.2).
            self.emit(Op::TryEnd);
            pc
        } else {
            u32::MAX
        };
        let finally_pc = if finalizer.is_some() {
            self.here()?
        } else {
            u32::MAX
        };
        if let Some(finalizer) = finalizer {
            self.enter();
            // A `break`/`continue` in the finally carries the finally's own
            // completion, not the try value. Reset so a bare `break` is
            // empty (then `undefined`) while `42; break` keeps 42
            // (ECMA-262 §14.15.2, UpdateEmpty).
            self.reset_completion()?;
            self.compile_scope(finalizer, ScopeKind::Block)?;
            self.leave();
            if let Some(saved) = saved {
                self.emit(Op::SetCompletion { src: saved });
            }
            self.emit(Op::FinallyEnd);
        }
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc: catch_slot,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_slot = catch_pc;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        Ok(())
    }

    fn compile_switch(
        &mut self,
        discriminant: &Expr,
        cases: &[SwitchCase],
        labels: Vec<String>,
    ) -> Result<(), CompileError> {
        self.reset_completion()?;
        let value = self.compile_expr(discriminant)?;
        self.enter();
        let flat = case_statements(cases);
        let strict = self.functions[self.current].strict;
        check_scope(&flat, &[], strict)?;
        // ECMA-262 §14.11.1: the annex-B relaxation that lifts sloppy block
        // functions out of the lexical set applies to Blocks, never to the
        // CaseBlock — so a case-level plain function stays lexical for the
        // collision rule and errors against same-named vars. The collector's
        // suppression keeps the function's own legacy hoist from counting as
        // that var; only genuine var declarations collide.
        let mut fn_top = Vec::new();
        for &stmt in &flat {
            if let Stmt::Function {
                func,
                annex_b: true,
            } = stmt
            {
                if !strict && !func.is_generator && !func.is_async {
                    if let Some(name) = &func.name {
                        fn_top.push(name.clone());
                    }
                }
            }
        }
        for name in &fn_top {
            let mut vars = Vec::new();
            for &stmt in &flat {
                collect_vars_stmt(stmt, &mut vars, strict, true, &fn_top);
            }
            if vars.iter().any(|found| found == name) {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
        self.declare_lexicals(&flat, strict)?;
        // Keep the switch's own lexical environment; the trailing LeaveEnv at
        // the end of the switch closes it after any nested case scopes unwind.
        let break_depth = self.env_depth;
        self.push_loop(labels, break_depth, self.env_depth, false, None);
        let mut jumps = Vec::new();
        let mut default_jump = None;
        for (case_index, case) in cases.iter().enumerate() {
            if let Some(test) = &case.test {
                let test = self.compile_expr(test)?;
                let cmp = self.reg()?;
                self.emit(Op::Bin {
                    dst: cmp,
                    op: BIN_SEQ,
                    left: value,
                    right: test,
                });
                jumps.push((case_index, self.jump_if(cmp, WHEN_TRUTHY)));
            }
        }
        // ECMA-262 §14.11.2: every case expression is compared before the
        // default clause fires, regardless of where default appears in source
        // order. The default jump therefore emits only after all comparisons.
        if cases.iter().any(|case| case.test.is_none()) {
            default_jump = Some(self.jump(0));
        }
        let fallthrough_end = self.jump(0);
        let mut body_starts = Vec::new();
        for case in cases {
            body_starts.push(self.here()?);
            for stmt in &case.body {
                self.compile_stmt(stmt)?;
            }
        }
        let end_pc = self.here()?;
        for (case_index, jump) in jumps {
            let Some(pc) = body_starts.get(case_index).copied() else {
                return Err(err("missing switch case"));
            };
            self.patch(jump, pc)?;
        }
        if let Some(jump) = default_jump {
            let default_index = cases.iter().position(|case| case.test.is_none());
            let pc = default_index
                .and_then(|index| body_starts.get(index).copied())
                .unwrap_or(end_pc);
            self.patch(jump, pc)?;
        }
        self.patch(fallthrough_end, end_pc)?;
        self.finish_breaks(end_pc)?;
        self.leave();
        Ok(())
    }

    /// Evaluates decorator expressions left to right.
    ///
    /// Spec: proposal-decorators `DecoratorListEvaluation`. Expressions run in
    /// the enclosing environment, before the decorated element is installed.
    fn eval_decorators(&mut self, decorators: &[Expr]) -> Result<Vec<u32>, CompileError> {
        let mut regs = Vec::with_capacity(decorators.len());
        for decorator in decorators {
            regs.push(self.compile_expr(decorator)?);
        }
        Ok(regs)
    }

    /// Applies already-evaluated decorators from the inside out.
    ///
    /// Spec: proposal-decorators application order. A decorator return of
    /// `undefined` keeps `value`. Any other return replaces it. A
    /// non-callable decorator throws when the call opcode invokes it.
    /// When `ctx` is present, each application calls the decorator as
    /// `(value, context)` with a fresh context object carrying
    /// `addInitializer`; otherwise the legacy single-argument call is emitted.
    ///
    /// Spec: proposal-decorators decorator context objects.
    fn apply_decorators(
        &mut self,
        decorators: &[u32],
        value: u32,
        ctx: Option<DecorCtx<'_>>,
    ) -> Result<u32, CompileError> {
        let mut current = value;
        for &decorator in decorators.iter().rev() {
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: current });
            if let Some((kind, name, is_static, is_private, access, list, add_fn)) = ctx.as_ref() {
                let add_init = self.closure_here(*add_fn)?;
                let context = self.make_decorator_context(
                    kind,
                    *name,
                    *is_static,
                    *is_private,
                    *access,
                    add_init,
                )?;
                let _ = list;
                self.emit(Op::Arg { src: context });
            }
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let undef = self.reg()?;
            self.emit(Op::LoadUndef { dst: undef });
            let unchanged = self.reg()?;
            self.emit(Op::Bin {
                dst: unchanged,
                op: BIN_SEQ,
                left: called,
                right: undef,
            });
            let next = self.reg()?;
            self.emit(Op::Move {
                dst: next,
                src: current,
            });
            let skip = self.jump_if(unchanged, WHEN_TRUTHY);
            // Spec: proposal-decorators decorator return validation. Class and
            // method/getter/setter decorators must return `undefined` or a
            // callable; any other value is a TypeError at class definition.
            if let Some((kind, ..)) = ctx.as_ref() {
                let typed = self.reg()?;
                self.emit(Op::Un {
                    dst: typed,
                    op: UN_TYPEOF,
                    src: called,
                });
                let func_name = self.load_string("function")?;
                let is_fn = self.reg()?;
                self.emit(Op::Bin {
                    dst: is_fn,
                    op: BIN_SEQ,
                    left: typed,
                    right: func_name,
                });
                let ok = self.jump_if(is_fn, WHEN_TRUTHY);
                let message = match *kind {
                    "class" => "class decorator must return undefined or a constructor",
                    _ => "method decorator must return undefined or a function",
                };
                self.throw_type_error(message)?;
                let ok_pc = self.here()?;
                self.patch(ok, ok_pc)?;
            }
            self.emit(Op::Move {
                dst: next,
                src: called,
            });
            let resume = self.here()?;
            self.patch(skip, resume)?;
            current = next;
        }
        Ok(current)
    }

    fn compile_class_stmt(&mut self, class: &Class) -> Result<(), CompileError> {
        let value = self.compile_class(class, None)?;
        if let Some(name) = &class.name {
            self.init_name(name, value)?;
        }
        Ok(())
    }

    fn compile_class(&mut self, class: &Class, hint: Option<&str>) -> Result<u32, CompileError> {
        self.check_stack()?;
        // ECMA-262 §15.7.1 static semantics: neither field initializers nor
        // computed element names may contain `arguments` — the initializer
        // scope chain has no arguments object to resolve it against.
        // ECMA-262 §15.7.1: private names are unique within a class body —
        // the sole exception is one getter paired with one setter of the
        // same static-ness.
        {
            let mut private_uses: Vec<(&str, bool, MethodKind)> = Vec::new();
            for element in &class.elements {
                let entries: Vec<(&PropKey, MethodKind, bool)> = match element {
                    ClassElement::Method {
                        key,
                        kind,
                        is_static,
                        ..
                    } => vec![(key, *kind, *is_static)],
                    // An auto-accessor occupies the private name as both a
                    // getter and a setter, so it conflicts with every other
                    // use of that name (proposal-decorators).
                    ClassElement::Field {
                        key,
                        is_static,
                        auto: true,
                        ..
                    } => vec![
                        (key, MethodKind::Getter, *is_static),
                        (key, MethodKind::Setter, *is_static),
                    ],
                    ClassElement::Field { key, is_static, .. } => {
                        vec![(key, MethodKind::Method, *is_static)]
                    }
                    ClassElement::StaticBlock { .. } => continue,
                };
                for (key, kind, is_static) in entries {
                    let PropKey::Private(name) = key else {
                        continue;
                    };
                    let conflicts = private_uses.iter().any(|(n, st, k)| {
                        *n == name.as_str()
                            && (*st != is_static
                                || *k == MethodKind::Method
                                || kind == MethodKind::Method
                                || *k == kind)
                    });
                    if conflicts {
                        return Err(err("duplicate private name in class body"));
                    }
                    private_uses.push((name.as_str(), is_static, kind));
                }
            }
        }
        for element in &class.elements {
            // ECMA-262 §15.7.1: `arguments` is forbidden in field initializers
            // and static blocks — both evaluate in a scope with no arguments
            // object. Computed keys are unaffected: they evaluate in the
            // ordinary outer scope, where arguments may exist.
            let bad = match element {
                ClassElement::Method { .. } => false,
                ClassElement::Field { init, .. } => {
                    init.as_ref().is_some_and(expr_contains_arguments)
                }
                ClassElement::StaticBlock { body } => body.iter().any(stmt_contains_arguments),
            };
            if bad {
                return Err(err(
                    "'arguments' is not allowed in class field initializers or static blocks",
                ));
            }
        }
        self.enter();
        // ECMA-262 §15.7.1: private names are lexically scoped to the class
        // body. The second string is the binding that will hold the runtime
        // Private Name, not the key itself.
        let mut scope = Vec::new();
        for element in &class.elements {
            let key = match element {
                ClassElement::Method { key, .. } | ClassElement::Field { key, .. } => key,
                _ => continue,
            };
            if let PropKey::Private(name) = key {
                if !scope.iter().any(|(n, _)| n == name) {
                    scope.push((name.clone(), format!("\u{200c}#{name}")));
                }
            }
        }
        let pushed_private = !scope.is_empty();
        if let Some(name) = &class.name {
            self.declare(name, DECL_CONST)?;
        }
        // Class decorator expressions run while the class binding is still
        // uninitialized and before heritage or the class body (proposal-decorators).
        let class_decorators = self.eval_decorators(&class.decorators)?;
        // The heritage expression evaluates in the OUTER private environment:
        // the class's own private names enter scope only for the body
        // (ECMA-262 §15.7.1 — the private scope boundary is the class body,
        // not the heritage clause).
        let super_reg = if let Some(super_class) = &class.super_class {
            Some(self.compile_expr(super_class)?)
        } else {
            None
        };
        if pushed_private {
            self.private_scopes.push(scope.clone());
            for (_, binding) in &scope {
                let dst = self.reg()?;
                self.emit(Op::FreshPrivate { dst });
                self.declare(binding, DECL_LET)?;
                self.init_name(binding, dst)?;
            }
        }
        let derived = super_reg.is_some();
        let mut ctor_func = None;
        let mut ctor_decorators: &[Expr] = &[];
        let mut elements = Vec::new();
        for element in &class.elements {
            match element {
                ClassElement::Method {
                    key,
                    func,
                    kind,
                    is_static,
                    decorators,
                } if is_constructor(key, *kind, *is_static) => {
                    ctor_func = Some(func);
                    ctor_decorators = decorators.as_slice();
                }
                other => elements.push(other),
            }
        }
        let ctor_deco_regs = self.eval_decorators(ctor_decorators)?;
        let mut element_deco_regs = Vec::with_capacity(elements.len());
        for element in &elements {
            let regs = match element {
                ClassElement::Method { decorators, .. }
                | ClassElement::Field { decorators, .. } => self.eval_decorators(decorators)?,
                ClassElement::StaticBlock { .. } => Vec::new(),
            };
            element_deco_regs.push(regs);
        }
        // Spec: proposal-decorators `addInitializer`.
        //
        // One hidden array per initializer site, created in the class
        // definition environment so every decorator closure and every field
        // initializer captures it. Lists are only allocated when a decorator
        // could push into them, keeping undecorated classes byte-identical.
        let class_inits = if class.decorators.is_empty() {
            None
        } else {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        };
        let needs_instance_methods = !ctor_deco_regs.is_empty()
            || elements.iter().enumerate().any(|(i, element)| {
                !element_deco_regs[i].is_empty()
                    && matches!(
                        element,
                        ClassElement::Method {
                            is_static: false,
                            ..
                        }
                    )
            });
        let needs_static_methods = elements.iter().enumerate().any(|(i, element)| {
            !element_deco_regs[i].is_empty()
                && matches!(
                    element,
                    ClassElement::Method {
                        is_static: true,
                        ..
                    }
                )
        });
        let instance_method_inits = if needs_instance_methods {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        } else {
            None
        };
        let static_method_inits = if needs_static_methods {
            let list = self.new_decor_init_list()?;
            let func = self.compile_add_initializer_fn(&list)?;
            Some((list, func))
        } else {
            None
        };
        let ctor_idx = if let Some(func) = ctor_func {
            self.prepare_func(
                func,
                Role::Constructor { derived },
                class.name.as_deref().or(hint),
            )?
        } else {
            self.synthetic_constructor(derived, class.name.as_deref().or(hint))?
        };
        // A class constructor's [[SourceText]] is the whole class production,
        // never its `constructor` method (ECMA-262 §20.2.3.5 — the
        // `ClassDeclaration` / `ClassExpression` text). This also covers the
        // implicit constructor, which has no source of its own.
        self.functions[ctor_idx].source.clone_from(&class.source);
        let ctor = self.reg()?;
        let ctor_id = u32::try_from(ctor_idx).map_err(|_| err("function index overflow"))?;
        self.emit(Op::Closure {
            dst: ctor,
            func: ctor_id,
        });
        // Spec: proposal-decorators constructor decorators run as method
        // decorators (`kind: "method"`, `name: "constructor"`); their
        // initializers join the instance list (construction, before fields).
        let ctor = if ctor_deco_regs.is_empty() {
            self.apply_decorators(&ctor_deco_regs, ctor, None)?
        } else if let Some((list, func)) = instance_method_inits.as_ref() {
            let name_reg = self.load_string("constructor")?;
            self.apply_decorators(
                &ctor_deco_regs,
                ctor,
                Some((
                    "method",
                    name_reg,
                    Some(false),
                    Some(false),
                    None,
                    list,
                    *func,
                )),
            )?
        } else {
            self.apply_decorators(&ctor_deco_regs, ctor, None)?
        };
        if let Some(name) = &class.name {
            self.init_name(name, ctor)?;
        }
        let proto = self.reg()?;
        self.emit(Op::Object { dst: proto });
        if let Some(super_reg) = super_reg {
            // ECMA-262 §15.7.14. `extends null` sets the instance prototype to null and
            // the constructor's [[Prototype]] to Function.prototype.
            let null_reg = self.reg()?;
            self.emit(Op::LoadNull { dst: null_reg });
            let is_null = self.reg()?;
            self.emit(Op::Bin {
                dst: is_null,
                op: BIN_SEQ,
                left: super_reg,
                right: null_reg,
            });
            let null_jump = self.jump_if(is_null, WHEN_TRUTHY);
            // Non-null heritage must be a constructor whose `prototype` is
            // an object or null — the op performs the spec's validation
            // ordering, including the user-visible Get (ECMA-262 §15.7.14).
            let super_proto = self.reg()?;
            self.emit(Op::ClassHeritage {
                dst: super_proto,
                super_reg,
            });
            self.emit(Op::SetProto {
                obj: proto,
                proto: super_proto,
            });
            self.emit(Op::SetProto {
                obj: ctor,
                proto: super_reg,
            });
            let end_jump = self.jump(0);
            let null_pc = self.here()?;
            self.patch(null_jump, null_pc)?;
            self.emit(Op::SetProto {
                obj: proto,
                proto: null_reg,
            });
            let function_name = self.name_id("Function")?;
            let function = self.reg()?;
            self.emit(Op::GetName {
                dst: function,
                name: function_name,
            });
            let proto_key = self.load_string("prototype")?;
            let function_proto = self.reg()?;
            self.emit(Op::GetProp {
                dst: function_proto,
                obj: function,
                key: proto_key,
            });
            self.emit(Op::SetProto {
                obj: ctor,
                proto: function_proto,
            });
            let end_pc = self.here()?;
            self.patch(end_jump, end_pc)?;
        }
        // ECMA-262 §15.7.10/§9.2.5: the constructor's `prototype` property is
        // non-writable, non-enumerable, non-configurable; the prototype's
        // `constructor` property is writable and configurable but
        // non-enumerable — both install with define semantics.
        let key = self.load_string("prototype")?;
        self.emit(Op::DefMethod {
            obj: ctor,
            key,
            src: proto,
            attrs: 0,
        });
        let key = self.load_string("constructor")?;
        self.emit(Op::DefMethod {
            obj: proto,
            key,
            src: ctor,
            attrs: 0b101,
        });
        // ECMA-262 §15.7.10: the constructor is a method definition whose
        // [[HomeObject]] is the class prototype, so `super` property
        // references inside the constructor body resolve against the
        // superclass prototype.
        self.emit(Op::SetHome {
            func: ctor,
            home: proto,
        });
        // ECMA-262 §15.7.10 step 10: every computed element key evaluates
        // once, in source order, during class definition — before any static
        // initializer runs and before construction touches instance field
        // initializers. Each key value is stored in a hidden lexical temp
        // that the initializer closures capture; `compile_key` resolves the
        // hoisted temp instead of re-evaluating the expression.
        let mut key_temps: Vec<Option<String>> = Vec::with_capacity(elements.len());
        let mut temp_index = 0usize;
        for element in &elements {
            let key = match element {
                ClassElement::Method { key, .. } | ClassElement::Field { key, .. } => key,
                ClassElement::StaticBlock { .. } => {
                    key_temps.push(None);
                    continue;
                }
            };
            if let PropKey::Computed(expr) = key {
                let value = self.compile_expr(expr)?;
                // ECMA-262 §15.7.10 step 10 / §13.3.5.1: ClassElementName
                // evaluation includes the ToPropertyKey conversion, so a
                // non-callable Symbol.toPrimitive or a throwing conversion
                // errors at class definition time — before any initializer
                // or static element runs, even if the class never
                // instantiates.
                let converted = self.reg()?;
                self.emit(Op::ToPropKey {
                    dst: converted,
                    src: value,
                });
                let temp = format!("\u{200c}ck{temp_index}");
                temp_index += 1;
                self.declare(&temp, DECL_LET)?;
                self.init_name(&temp, converted)?;
                key_temps.push(Some(temp));
            } else {
                key_temps.push(None);
            }
        }
        let mut field_inits = Vec::new();
        let mut private_installs: Vec<(String, PropKey, MethodKind)> = Vec::new();
        // Spec: proposal-decorators static extra initializers run after static
        // methods are assigned but before any static field or block runs.
        // Methods are applied in their own pass so a static field earlier in
        // source cannot seal that shared list before a later static method
        // decorator calls `addInitializer`. Fields and static blocks keep
        // their source order in the second pass. The flag then fires the list
        // ahead of the first static element; when the class has no static
        // elements the list runs after the element loop instead.
        let mut static_inits_run = false;
        let mut ordered = Vec::with_capacity(elements.len());
        let mut deferred = Vec::new();
        for (element_index, element) in elements.into_iter().enumerate() {
            let key_temp = key_temps.get(element_index).cloned().flatten();
            if matches!(element, ClassElement::Method { .. }) {
                ordered.push((element_index, key_temp, element));
            } else {
                deferred.push((element_index, key_temp, element));
            }
        }
        ordered.append(&mut deferred);
        for (element_index, key_temp, element) in ordered {
            let deco_regs = &element_deco_regs[element_index];
            match element {
                ClassElement::Method {
                    key,
                    func,
                    kind,
                    is_static,
                    decorators: _,
                } => {
                    let home = if *is_static { ctor } else { proto };
                    let method = self.compile_method(func, *kind)?;
                    // Spec: proposal-decorators method/getter/setter decorators.
                    //
                    // Each decorator runs as `(value, context)` with
                    // `context = { kind, name, static, private, access,
                    // addInitializer }`. Instance-element initializers collect
                    // into the class-wide instance list (run at construction
                    // before fields); static-element initializers collect into
                    // the class-wide static list (run at definition before
                    // static fields). `access.get` observes the finished
                    // method via a hidden binding updated after application.
                    let method = if deco_regs.is_empty() {
                        self.apply_decorators(deco_regs, method, None)?
                    } else {
                        let kind_str = match kind {
                            MethodKind::Method => "method",
                            MethodKind::Getter => "getter",
                            MethodKind::Setter => "setter",
                        };
                        let name_reg = self.decorator_name_reg(key, key_temp.as_deref())?;
                        let is_private = matches!(key, PropKey::Private(_));
                        static NEXT_FINAL: std::sync::atomic::AtomicU64 =
                            std::sync::atomic::AtomicU64::new(1);
                        let final_name = format!(
                            "\u{200c}df{}",
                            NEXT_FINAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        );
                        self.declare(&final_name, DECL_LET)?;
                        self.init_name(&final_name, method)?;
                        let access = match kind {
                            MethodKind::Method => {
                                let func = self.compile_access_get_method(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(Some(reg), None)?)
                            }
                            MethodKind::Getter => {
                                let func = self.compile_access_call_getter(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(Some(reg), None)?)
                            }
                            MethodKind::Setter => {
                                let func = self.compile_access_call_setter(&final_name)?;
                                let reg = self.closure_here(func)?;
                                Some(self.make_access_object(None, Some(reg))?)
                            }
                        };
                        let list = if *is_static {
                            static_method_inits.as_ref()
                        } else {
                            instance_method_inits.as_ref()
                        };
                        let method = if let Some((list, func)) = list {
                            self.apply_decorators(
                                deco_regs,
                                method,
                                Some((
                                    kind_str,
                                    name_reg,
                                    Some(*is_static),
                                    Some(is_private),
                                    access,
                                    list,
                                    *func,
                                )),
                            )?
                        } else {
                            self.apply_decorators(deco_regs, method, None)?
                        };
                        self.set_name(&final_name, method)?;
                        method
                    };
                    self.emit(Op::SetHome { func: method, home });
                    // Private methods are immutable bindings (ECMA-262 §15.7.1
                    // PrivateSet step 4): install them non-writable so the
                    // write path can detect assignment attempts exactly.
                    let private_method = matches!(key, PropKey::Private(_));
                    if private_method && !*is_static {
                        // ECMA-262 §9.2.7 InitializeInstanceElements: instance
                        // private methods and accessors install per-instance
                        // during construction — not on the prototype at class
                        // definition time. The closure object itself is created
                        // once here and shared across every instance; the
                        // hidden lexical temp carries it to the per-instance
                        // installer, which runs ahead of the field
                        // initializers.
                        let temp = format!("\u{200c}pm{temp_index}");
                        temp_index += 1;
                        self.declare(&temp, DECL_LET)?;
                        self.init_name(&temp, method)?;
                        private_installs.push((temp, key.clone(), *kind));
                        continue;
                    }
                    let key = self.compile_key_hoisted(key, key_temp.as_deref())?;
                    if *is_static {
                        self.emit(Op::CheckStaticKey { key });
                    }
                    match kind {
                        MethodKind::Getter => {
                            self.emit(Op::DefGetter {
                                obj: home,
                                key,
                                src: method,
                                enumerable: 0,
                            });
                        }
                        MethodKind::Setter => {
                            self.emit(Op::DefSetter {
                                obj: home,
                                key,
                                src: method,
                                enumerable: 0,
                            });
                        }
                        MethodKind::Method => {
                            self.emit(Op::DefMethod {
                                obj: home,
                                key,
                                src: method,
                                attrs: if private_method { 0b1100 } else { 0b1101 },
                            });
                        }
                    }
                }
                ClassElement::Field {
                    key,
                    init,
                    is_static,
                    decorators: _,
                    auto,
                } => {
                    // Spec: proposal-decorators field decorators and extra
                    // initializers.
                    //
                    // Each decorator runs as `(undefined, context)` with
                    // `context = { kind: "field", name, static, private,
                    // addInitializer }`. Returned initializer functions chain
                    // closest-first over the field value; `addInitializer`
                    // functions collect into a per-field list that runs
                    // immediately after this field initializes, with `this`
                    // set to the instance (or the constructor when static).
                    // The list seals right after application so late adds
                    // throw; per-construction runs use the noseal path.
                    let field_inits_list = if deco_regs.is_empty() {
                        None
                    } else {
                        let list = self.new_decor_init_list()?;
                        let func = self.compile_add_initializer_fn(&list)?;
                        Some((list, func))
                    };
                    // Spec: proposal-decorators auto-accessors use the
                    // accessor calling convention (`{ get, set }` in,
                    // `{ get, set, init }` out), never the field convention.
                    if *auto {
                        if let Some((list, func)) = field_inits_list.as_ref() {
                            self.compile_decorated_auto_field(
                                key,
                                init.as_ref(),
                                *is_static,
                                key_temp.as_deref(),
                                ctor,
                                proto,
                                &mut field_inits,
                                deco_regs,
                                list,
                                *func,
                            )?;
                            continue;
                        }
                    }
                    let extras = if let Some((list, func)) = field_inits_list.as_ref() {
                        let name_reg = self.decorator_name_reg(key, key_temp.as_deref())?;
                        let is_private = matches!(key, PropKey::Private(_));
                        // Spec: proposal-decorators field `access` observes the
                        // finished storage directly from the receiver.
                        let get_fn = self.compile_access_get_field(key, key_temp.as_deref())?;
                        let get_reg = self.closure_here(get_fn)?;
                        let set_fn = self.compile_access_set_field(key, key_temp.as_deref())?;
                        let set_reg = self.closure_here(set_fn)?;
                        let access = self.make_access_object(Some(get_reg), Some(set_reg))?;
                        let temps = self.apply_field_decorators(
                            deco_regs,
                            Some((
                                "field",
                                name_reg,
                                Some(*is_static),
                                Some(is_private),
                                Some(access),
                                list,
                                *func,
                            )),
                        )?;
                        self.emit_seal_inits(list)?;
                        temps
                    } else {
                        self.apply_field_decorators(deco_regs, None)?
                    };
                    let field_inits_ref = field_inits_list.as_ref().map(|(list, _)| list);
                    if *auto {
                        self.compile_auto_field(
                            key,
                            init.as_ref(),
                            *is_static,
                            key_temp.as_deref(),
                            ctor,
                            proto,
                            &mut field_inits,
                            &extras,
                            field_inits_ref,
                        )?;
                        continue;
                    }
                    let init_idx = self.compile_field_fn(
                        key,
                        init.as_ref(),
                        key_temp.as_deref(),
                        &extras,
                        field_inits_ref,
                    )?;
                    // Computed static field keys face the same `prototype`
                    // ban as methods — validate the hoisted key before the
                    // initializer runs (ECMA-262 §15.7.14). Literal keys
                    // already error at parse time.
                    if *is_static {
                        if let Some(temp) = key_temp.as_deref() {
                            let key_name = self.name_id(temp)?;
                            let key_reg = self.reg()?;
                            self.emit(Op::GetName {
                                dst: key_reg,
                                name: key_name,
                            });
                            self.emit(Op::CheckStaticKey { key: key_reg });
                        }
                    }
                    if *is_static {
                        if !static_inits_run {
                            if let Some((list, _)) = static_method_inits.as_ref() {
                                self.emit_run_inits(list, ctor)?;
                            }
                            static_inits_run = true;
                        }
                        self.emit(Op::ArgMark);
                        let call = self.reg()?;
                        let func = self.reg()?;
                        let id =
                            u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
                        self.emit(Op::Closure {
                            dst: func,
                            func: id,
                        });
                        // Static field initializers home-bind to the class
                        // constructor itself so `super` resolves against the
                        // superclass static surface (ECMA-262 §15.7.14).
                        self.emit(Op::SetHome { func, home: ctor });
                        self.emit(Op::Call {
                            dst: call,
                            callee: func,
                            this_reg: ctor,
                            mode: CALL_METHOD,
                        });
                    } else {
                        field_inits.push(
                            u32::try_from(init_idx).map_err(|_| err("function index overflow"))?,
                        );
                    }
                }
                ClassElement::StaticBlock { body } => {
                    // Static fields and blocks share one evaluation order —
                    // textual — because both compile to immediate constructor-
                    // receiver calls in element order (ECMA-262 §15.7.14).
                    if !static_inits_run {
                        if let Some((list, _)) = static_method_inits.as_ref() {
                            self.emit_run_inits(list, ctor)?;
                        }
                        static_inits_run = true;
                    }
                    let block_idx = self.compile_static_block_fn(body)?;
                    self.emit(Op::ArgMark);
                    let call = self.reg()?;
                    let func = self.reg()?;
                    let id =
                        u32::try_from(block_idx).map_err(|_| err("function index overflow"))?;
                    self.emit(Op::Closure {
                        dst: func,
                        func: id,
                    });
                    // ECMA-262 §15.7.14: the static block's [[HomeObject]] is
                    // the class constructor itself — `super.x` inside the
                    // block reads the heritage chain exactly as static
                    // methods do.
                    self.emit(Op::SetHome { func, home: ctor });
                    self.emit(Op::Call {
                        dst: call,
                        callee: func,
                        this_reg: ctor,
                        mode: CALL_METHOD,
                    });
                }
            }
        }
        if !private_installs.is_empty() {
            let installer = self.compile_private_installer(&private_installs)?;
            let installer_id =
                u32::try_from(installer).map_err(|_| err("function index overflow"))?;
            // ECMA-262 §9.2.7: every private method installs before any field
            // initializer runs, regardless of interleaving in source order.
            field_inits.insert(0, installer_id);
        }
        // Spec: proposal-decorators instance extra initializers.
        //
        // Method-derived initializers run at construction after private
        // methods install but before any field, so the runner joins
        // `field_inits` immediately behind the private installer. The list
        // seals here at class-definition time; per-construction runs use the
        // noseal path.
        if let Some((list, _)) = instance_method_inits.as_ref() {
            self.emit_seal_inits(list)?;
            let runner = self.compile_inits_runner(list)?;
            let runner_id = u32::try_from(runner).map_err(|_| err("function index overflow"))?;
            let at = usize::from(!private_installs.is_empty());
            let at = at.min(field_inits.len());
            field_inits.insert(at, runner_id);
        }
        if !static_inits_run {
            if let Some((list, _)) = static_method_inits.as_ref() {
                self.emit_run_inits(list, ctor)?;
            }
        }
        self.functions[ctor_idx].field_inits = field_inits;
        // Spec: proposal-decorators class decorators and class initializers.
        //
        // Each class decorator runs as `(value, context)` with
        // `context = { kind: "class", name, addInitializer }`. Initializers
        // collected via `addInitializer` run after the class is finished,
        // with `this` set to the final class value.
        let class_value = if let Some((list, func)) = class_inits.as_ref() {
            let name_reg = if let Some(name) = &class.name {
                self.load_string(name)?
            } else {
                let dst = self.reg()?;
                self.emit(Op::LoadUndef { dst });
                dst
            };
            let applied = self.apply_decorators(
                &class_decorators,
                ctor,
                Some(("class", name_reg, None, None, None, list, *func)),
            )?;
            self.emit_run_inits(list, applied)?;
            applied
        } else {
            self.apply_decorators(&class_decorators, ctor, None)?
        };
        if pushed_private {
            self.private_scopes.pop();
        }
        self.leave();
        Ok(class_value)
    }

    fn compile_method(&mut self, func: &Func, kind: MethodKind) -> Result<u32, CompileError> {
        // Accessors carry the `get `/`set ` prefix in their function name
        // (ECMA-262 §14.3.9/§14.4.10 SetFunctionName with the prefix step).
        if matches!(kind, MethodKind::Getter | MethodKind::Setter) {
            if let Some(name) = &func.name {
                let prefix = if matches!(kind, MethodKind::Getter) {
                    "get "
                } else {
                    "set "
                };
                let prefixed = format!("{prefix}{name}");
                return self.compile_func_with_name(func, Role::Method, None, Some(&prefixed));
            }
        }
        self.compile_func(func, Role::Method, None)
    }

    /// Compiles the per-instance private element installer: a synthetic
    /// zero-argument function that defines each instance private method and
    /// accessor on `this` in definition order. The closures are read from
    /// the hidden lexical temps captured at class evaluation, so every
    /// instance receives the same function objects (ECMA-262 §9.2.7).
    fn compile_private_installer(
        &mut self,
        installs: &[(String, PropKey, MethodKind)],
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        for (temp, key, kind) in installs {
            let temp_id = self.intern_string(temp)?;
            let method = self.reg()?;
            self.emit(Op::GetName {
                dst: method,
                name: temp_id,
            });
            let this_reg = self.reg()?;
            self.emit(Op::LoadThis { dst: this_reg });
            let key_reg = self.compile_key_hoisted(key, None)?;
            match kind {
                MethodKind::Getter => {
                    self.emit(Op::DefGetter {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        enumerable: 0,
                    });
                }
                MethodKind::Setter => {
                    self.emit(Op::DefSetter {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        enumerable: 0,
                    });
                }
                MethodKind::Method => {
                    self.emit(Op::DefMethod {
                        obj: this_reg,
                        key: key_reg,
                        src: method,
                        attrs: 0b1100,
                    });
                }
            }
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Field decorators may return an initializer. `undefined` leaves the
    /// field's own initializer alone. Any other non-function is a TypeError
    /// at class definition. Closest decorator runs first (proposal-decorators).
    ///
    /// Spec: proposal-decorators decorator context objects. When `ctx` is
    /// present each decorator runs as `(undefined, context)` with
    /// `context = { kind: "field", name, static, private, addInitializer }`.
    fn apply_field_decorators(
        &mut self,
        decorators: &[u32],
        ctx: Option<DecorCtx<'_>>,
    ) -> Result<Vec<String>, CompileError> {
        let mut temps = Vec::new();
        for &decorator in decorators.iter().rev() {
            self.emit(Op::ArgMark);
            let arg = self.reg()?;
            self.emit(Op::LoadUndef { dst: arg });
            self.emit(Op::Arg { src: arg });
            if let Some((kind, name, is_static, is_private, access, list, add_fn)) = ctx.as_ref() {
                let add_init = self.closure_here(*add_fn)?;
                let context = self.make_decorator_context(
                    kind,
                    *name,
                    *is_static,
                    *is_private,
                    *access,
                    add_init,
                )?;
                let _ = list;
                self.emit(Op::Arg { src: context });
            }
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: called,
            });
            let undef_name = self.load_string("undefined")?;
            let is_undef = self.reg()?;
            self.emit(Op::Bin {
                dst: is_undef,
                op: BIN_SEQ,
                left: typed,
                right: undef_name,
            });
            let skip = self.jump_if(is_undef, WHEN_TRUTHY);
            let func_name = self.load_string("function")?;
            let is_fn = self.reg()?;
            self.emit(Op::Bin {
                dst: is_fn,
                op: BIN_SEQ,
                left: typed,
                right: func_name,
            });
            let ok = self.jump_if(is_fn, WHEN_TRUTHY);
            self.throw_type_error("field decorator must return undefined or a function")?;
            let resume = self.here()?;
            self.patch(ok, resume)?;
            let end = self.here()?;
            self.patch(skip, end)?;
            // The binding exists for either result. The field initializer
            // calls it only when it is a function; skipping `InitName` on
            // `undefined` left the later lookup unresolved.
            temps.push(self.stash_let(called)?);
        }
        Ok(temps)
    }

    fn stash_let(&mut self, value: u32) -> Result<String, CompileError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let name = format!(
            "\u{200c}fi{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.declare(&name, DECL_LET)?;
        self.init_name(&name, value)?;
        Ok(name)
    }

    /// Spec: proposal-decorators `addInitializer`.
    fn new_decor_init_list(&mut self) -> Result<DecorInitList, CompileError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let arr_name = format!("\u{200c}dia{id}");
        let done_name = format!("\u{200c}did{id}");
        let arr_reg = self.reg()?;
        self.emit(Op::Array { dst: arr_reg });
        self.declare(&arr_name, DECL_LET)?;
        self.init_name(&arr_name, arr_reg)?;
        let done_reg = self.reg()?;
        self.emit(Op::LoadBool {
            dst: done_reg,
            value: false,
        });
        self.declare(&done_name, DECL_LET)?;
        self.init_name(&done_name, done_reg)?;
        Ok(DecorInitList {
            arr: arr_name,
            done: done_name,
        })
    }

    /// Spec: proposal-decorators `addInitializer`.
    ///
    /// Compiles the shared implementation once; each `Closure` of it captures
    /// the owning list's bindings, so every context gets a fresh function
    /// object pushing into the same array. Non-callable arguments and calls
    /// after the owning site ran are TypeErrors.
    fn compile_add_initializer_fn(&mut self, list: &DecorInitList) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("addInitializer".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.reg()?;
        self.emit(Op::LoadArg {
            dst: func,
            index: 0,
        });
        let typed = self.reg()?;
        self.emit(Op::Un {
            dst: typed,
            op: UN_TYPEOF,
            src: func,
        });
        let func_name = self.load_string("function")?;
        let is_fn = self.reg()?;
        self.emit(Op::Bin {
            dst: is_fn,
            op: BIN_SEQ,
            left: typed,
            right: func_name,
        });
        let callable = self.jump_if(is_fn, WHEN_TRUTHY);
        self.throw_type_error("addInitializer must be called with a function")?;
        let callable_pc = self.here()?;
        self.patch(callable, callable_pc)?;
        let done = self.load_binding(&list.done)?;
        let ready = self.jump_if(done, WHEN_FALSY);
        self.throw_type_error("addInitializer cannot be called after decoration")?;
        let ready_pc = self.here()?;
        self.patch(ready, ready_pc)?;
        let arr = self.load_binding(&list.arr)?;
        let push_key = self.load_string("push")?;
        let push = self.reg()?;
        self.emit(Op::GetProp {
            dst: push,
            obj: arr,
            key: push_key,
        });
        self.emit(Op::ArgMark);
        self.emit(Op::Arg { src: func });
        let pushed = self.reg()?;
        self.emit(Op::Call {
            dst: pushed,
            callee: push,
            this_reg: arr,
            mode: CALL_METHOD,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context objects.
    ///
    /// Builds `{ kind, name, [static, private, access,] addInitializer }`
    /// with plain data properties. `is_static`/`is_private`/`access` are
    /// omitted for class contexts and present for class-element contexts.
    #[allow(clippy::too_many_arguments)]
    fn make_decorator_context(
        &mut self,
        kind: &str,
        name: u32,
        is_static: Option<bool>,
        is_private: Option<bool>,
        access: Option<u32>,
        add_init: u32,
    ) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        let kind_key = self.load_string("kind")?;
        let kind_val = self.load_string(kind)?;
        self.emit(Op::DefMethod {
            obj: dst,
            key: kind_key,
            src: kind_val,
            attrs: 7,
        });
        let name_key = self.load_string("name")?;
        self.emit(Op::DefMethod {
            obj: dst,
            key: name_key,
            src: name,
            attrs: 7,
        });
        if let Some(value) = is_static {
            let key = self.load_string("static")?;
            let val = self.reg()?;
            self.emit(Op::LoadBool { dst: val, value });
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: val,
                attrs: 7,
            });
        }
        if let Some(value) = is_private {
            let key = self.load_string("private")?;
            let val = self.reg()?;
            self.emit(Op::LoadBool { dst: val, value });
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: val,
                attrs: 7,
            });
        }
        if let Some(access) = access {
            let key = self.load_string("access")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: access,
                attrs: 7,
            });
        }
        let key = self.load_string("addInitializer")?;
        self.emit(Op::DefMethod {
            obj: dst,
            key,
            src: add_init,
            attrs: 7,
        });
        Ok(dst)
    }

    /// Spec: proposal-decorators `addInitializer` timing.
    ///
    /// Marks the list done before running so re-entrant adds throw, then runs
    /// every collected initializer with the given `this` value.
    fn emit_run_inits(&mut self, list: &DecorInitList, this_reg: u32) -> Result<(), CompileError> {
        self.emit_seal_inits(list)?;
        self.emit_run_inits_noseal(list, this_reg)
    }

    /// Spec: proposal-decorators `addInitializer`.
    ///
    /// Freezes one initializer list without running it. Per-instance lists
    /// seal at class-definition time (right after their decorators apply) and
    /// run later on every construction; the runner itself must not re-seal.
    fn emit_seal_inits(&mut self, list: &DecorInitList) -> Result<(), CompileError> {
        let done_val = self.reg()?;
        self.emit(Op::LoadBool {
            dst: done_val,
            value: true,
        });
        self.set_name(&list.done, done_val)
    }

    /// Spec: proposal-decorators `addInitializer` timing.
    ///
    /// Runs every collected initializer with the given `this` value without
    /// touching the done flag. Used for per-construction runs whose lists
    /// sealed at class-definition time.
    fn emit_run_inits_noseal(
        &mut self,
        list: &DecorInitList,
        this_reg: u32,
    ) -> Result<(), CompileError> {
        let arr = self.load_binding(&list.arr)?;
        self.emit(Op::RunInitializers { arr, this_reg });
        Ok(())
    }

    /// Spec: proposal-decorators decorator context `name`.
    ///
    /// Literal keys use their text (`"x"`); numeric keys use their decimal
    /// spelling (`1` for `accessor 1`); private keys use the description
    /// without `#`; computed keys use the hoisted ToPropertyKey value, which
    /// is already evaluated once in source order before any initializer runs
    /// (ECMA-262 §15.7.10 step 10).
    fn decorator_name_reg(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => self.load_string(&value.to_string()),
            PropKey::Private(name) => self.load_string(name),
            PropKey::Computed(_) => {
                let Some(temp) = hoisted else {
                    return Err(err("computed decorator name is missing"));
                };
                self.load_binding(temp)
            }
        }
    }

    /// Spec: proposal-decorators decorator context `access` key operand.
    ///
    /// Emits the property key for an access closure body. Literals use their
    /// text, numeric keys use a numeric constant, private keys resolve through
    /// the class private scope (ECMA-262 §15.7.1), and computed keys reuse the
    /// hoisted ToPropertyKey value.
    fn emit_access_key(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => {
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            PropKey::Private(name) => self.load_private(name),
            PropKey::Computed(_) => {
                let Some(temp) = hoisted else {
                    return Err(err("computed decorator name is missing"));
                };
                self.load_binding(temp)
            }
        }
    }

    /// Spec: proposal-decorators decorator context `access.get` for methods.
    ///
    /// Returns the final (possibly replaced) method function. The hidden
    /// binding is updated after every decorator applies, so the closure
    /// observes the finished value.
    fn compile_access_get_method(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let value = self.load_binding(final_binding)?;
        self.emit(Op::Return { src: value });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.get` for getters
    /// and auto-accessors. Calls the final getter with the receiver as `this`.
    fn compile_access_call_getter(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.load_binding(final_binding)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        self.emit(Op::ArgMark);
        let dst = self.reg()?;
        self.emit(Op::Call {
            dst,
            callee: func,
            this_reg,
            mode: CALL_METHOD,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.set` for setters
    /// and auto-accessors. Calls the final setter with the receiver as `this`.
    fn compile_access_call_setter(&mut self, final_binding: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessSet".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let func = self.load_binding(final_binding)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        self.emit(Op::ArgMark);
        self.emit(Op::Arg { src: value });
        let dst = self.reg()?;
        self.emit(Op::Call {
            dst,
            callee: func,
            this_reg,
            mode: CALL_METHOD,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.get` for fields.
    /// Reads the finished field value from the receiver.
    fn compile_access_get_field(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessGet".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key_reg = self.emit_access_key(key, hoisted)?;
        let dst = self.reg()?;
        self.emit(Op::GetProp {
            dst,
            obj: this_reg,
            key: key_reg,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access.set` for fields.
    /// Writes the field value on the receiver with Set semantics.
    fn compile_access_set_field(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("accessSet".to_owned()),
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = false;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        let key_reg = self.emit_access_key(key, hoisted)?;
        self.emit(Op::SetProp {
            obj: this_reg,
            key: key_reg,
            src: value,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Spec: proposal-decorators decorator context `access` object.
    /// Builds `{ get?, set? }` with plain data properties.
    fn make_access_object(
        &mut self,
        get: Option<u32>,
        set: Option<u32>,
    ) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        if let Some(get) = get {
            let key = self.load_string("get")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: get,
                attrs: 7,
            });
        }
        if let Some(set) = set {
            let key = self.load_string("set")?;
            self.emit(Op::DefMethod {
                obj: dst,
                key,
                src: set,
                attrs: 7,
            });
        }
        Ok(dst)
    }

    /// Spec: proposal-decorators instance extra initializers.
    ///
    /// Compiles a synthetic instance-field initializer that runs one hidden
    /// `addInitializer` list with `this` set to the instance under
    /// construction. The returned function index joins `field_inits` ahead of
    /// every field, so method-derived initializers run before any field
    /// (ECMA-262 §15.7.14 InitializeInstanceElements ordering).
    fn compile_inits_runner(&mut self, list: &DecorInitList) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: Some("extraInitializer".to_owned()),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        self.emit_run_inits_noseal(list, this_reg)?;
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    fn throw_type_error(&mut self, message: &str) -> Result<(), CompileError> {
        let ctor_id = self.name_id("TypeError")?;
        let ctor = self.reg()?;
        self.emit(Op::GetName {
            dst: ctor,
            name: ctor_id,
        });
        self.emit(Op::ArgMark);
        let msg = self.load_string(message)?;
        self.emit(Op::Arg { src: msg });
        let err = self.reg()?;
        self.emit(Op::Call {
            dst: err,
            callee: ctor,
            this_reg: 0,
            mode: CALL_NEW,
        });
        self.emit(Op::Throw { src: err });
        Ok(())
    }

    /// Calls field-decorator initializers closest-first. `this` is the object
    /// being initialized.
    fn apply_extra_initializers(
        &mut self,
        temps: &[String],
        mut value: u32,
    ) -> Result<u32, CompileError> {
        for temp in temps {
            let func = self.load_binding(temp)?;
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: func,
            });
            let func_name = self.load_string("function")?;
            let is_fn = self.reg()?;
            self.emit(Op::Bin {
                dst: is_fn,
                op: BIN_SEQ,
                left: typed,
                right: func_name,
            });
            let call_it = self.jump_if(is_fn, WHEN_TRUTHY);
            let keep = self.reg()?;
            self.emit(Op::Move {
                dst: keep,
                src: value,
            });
            let after = self.jump(0);
            let call_pc = self.here()?;
            self.patch(call_it, call_pc)?;
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: value });
            let dst = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadThis { dst: this_reg });
            self.emit(Op::Call {
                dst,
                callee: func,
                this_reg,
                mode: CALL_METHOD,
            });
            self.emit(Op::Move {
                dst: keep,
                src: dst,
            });
            let end = self.here()?;
            self.patch(after, end)?;
            value = keep;
        }
        Ok(value)
    }

    /// `accessor name = init` (proposal-decorators).
    ///
    /// The getter and setter live on the prototype, or on the constructor
    /// when the element is static. Instance private auto-accessors are own
    /// elements of each instance, like other private methods. The initializer
    /// writes a distinct private slot, so a subclass override does not share
    /// storage with the base accessor.
    fn compile_auto_field(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        is_static: bool,
        hoisted: Option<&str>,
        ctor: u32,
        proto: u32,
        field_inits: &mut Vec<u32>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<(), CompileError> {
        let label = match key {
            PropKey::Ident(name) | PropKey::String(name) | PropKey::Private(name) => name.as_str(),
            PropKey::Number(_) | PropKey::Computed(_) => "accessor",
        };
        let backing = self.bind_fresh_private(label)?;
        let get_idx = self.compile_auto_get(&backing)?;
        let set_idx = self.compile_auto_set(&backing)?;
        let getter = self.closure_here(get_idx)?;
        let setter = self.closure_here(set_idx)?;
        let home = if is_static { ctor } else { proto };
        self.emit(Op::SetHome { func: getter, home });
        self.emit(Op::SetHome { func: setter, home });
        let private = matches!(key, PropKey::Private(_));
        let install_on_instance = private && !is_static;
        let (getter_temp, setter_temp) = if install_on_instance {
            let getter_temp = format!(
                "\u{200c}ag{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            let setter_temp = format!(
                "\u{200c}as{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            self.declare(&getter_temp, DECL_LET)?;
            self.init_name(&getter_temp, getter)?;
            self.declare(&setter_temp, DECL_LET)?;
            self.init_name(&setter_temp, setter)?;
            (Some(getter_temp), Some(setter_temp))
        } else {
            if is_static {
                if let Some(temp) = hoisted {
                    let key_name = self.name_id(temp)?;
                    let key_reg = self.reg()?;
                    self.emit(Op::GetName {
                        dst: key_reg,
                        name: key_name,
                    });
                    self.emit(Op::CheckStaticKey { key: key_reg });
                }
            }
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: home,
                key: key_reg,
                src: setter,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: home,
                key: key_reg,
                src: getter,
                enumerable: 0,
            });
            (None, None)
        };
        let init_idx = self.compile_auto_storage(
            key,
            init,
            hoisted,
            &backing,
            getter_temp.as_deref(),
            setter_temp.as_deref(),
            extras,
            inits,
        )?;
        let id = u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
        if is_static {
            self.emit(Op::ArgMark);
            let call = self.reg()?;
            let func = self.reg()?;
            self.emit(Op::Closure {
                dst: func,
                func: id,
            });
            self.emit(Op::SetHome { func, home: ctor });
            self.emit(Op::Call {
                dst: call,
                callee: func,
                this_reg: ctor,
                mode: CALL_METHOD,
            });
        } else {
            field_inits.push(id);
        }
        Ok(())
    }

    fn closure_here(&mut self, func: usize) -> Result<u32, CompileError> {
        let id = u32::try_from(func).map_err(|_| err("function index overflow"))?;
        let dst = self.reg()?;
        self.emit(Op::Closure { dst, func: id });
        Ok(dst)
    }

    /// Spec: proposal-decorators auto-accessor decorators.
    ///
    /// Each decorator runs as `({ get, set }, context)` with
    /// `context = { kind: "accessor", name, static, private, access,
    /// addInitializer }`. A return of `undefined` keeps the current pair; any
    /// other return must be an object whose optional `get`/`set` replace the
    /// pair and whose optional `init` chains closest-first over the backing
    /// initial value (like a field initializer). Per-field `addInitializer`
    /// functions run immediately after this accessor initializes.
    #[allow(clippy::too_many_arguments)]
    fn compile_decorated_auto_field(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        is_static: bool,
        hoisted: Option<&str>,
        ctor: u32,
        proto: u32,
        field_inits: &mut Vec<u32>,
        deco_regs: &[u32],
        list: &DecorInitList,
        add_fn: usize,
    ) -> Result<(), CompileError> {
        let label = match key {
            PropKey::Ident(name) | PropKey::String(name) | PropKey::Private(name) => name.as_str(),
            PropKey::Number(_) | PropKey::Computed(_) => "accessor",
        };
        let backing = self.bind_fresh_private(label)?;
        let get_idx = self.compile_auto_get(&backing)?;
        let set_idx = self.compile_auto_set(&backing)?;
        let orig_get = self.closure_here(get_idx)?;
        let orig_set = self.closure_here(set_idx)?;
        let home = if is_static { ctor } else { proto };
        self.emit(Op::SetHome {
            func: orig_get,
            home,
        });
        self.emit(Op::SetHome {
            func: orig_set,
            home,
        });
        static NEXT_AF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let af_id = NEXT_AF.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let final_get_name = format!("\u{200c}dg{af_id}");
        let final_set_name = format!("\u{200c}ds{af_id}");
        self.declare(&final_get_name, DECL_LET)?;
        self.init_name(&final_get_name, orig_get)?;
        self.declare(&final_set_name, DECL_LET)?;
        self.init_name(&final_set_name, orig_set)?;
        let access_get_fn = self.compile_access_call_getter(&final_get_name)?;
        let access_get = self.closure_here(access_get_fn)?;
        let access_set_fn = self.compile_access_call_setter(&final_set_name)?;
        let access_set = self.closure_here(access_set_fn)?;
        let access = self.make_access_object(Some(access_get), Some(access_set))?;
        let name_reg = self.decorator_name_reg(key, hoisted)?;
        let is_private = matches!(key, PropKey::Private(_));
        let mut cur_get = orig_get;
        let mut cur_set = orig_set;
        let mut cur_value = self.reg()?;
        self.emit(Op::Object { dst: cur_value });
        let get_key = self.load_string("get")?;
        self.emit(Op::DefMethod {
            obj: cur_value,
            key: get_key,
            src: cur_get,
            attrs: 7,
        });
        let set_key = self.load_string("set")?;
        self.emit(Op::DefMethod {
            obj: cur_value,
            key: set_key,
            src: cur_set,
            attrs: 7,
        });
        let mut init_temps: Vec<String> = Vec::new();
        for &decorator in deco_regs.iter().rev() {
            let add_init = self.closure_here(add_fn)?;
            let context = self.make_decorator_context(
                "accessor",
                name_reg,
                Some(is_static),
                Some(is_private),
                Some(access),
                add_init,
            )?;
            self.emit(Op::ArgMark);
            self.emit(Op::Arg { src: cur_value });
            self.emit(Op::Arg { src: context });
            let called = self.reg()?;
            let this_reg = self.reg()?;
            self.emit(Op::LoadUndef { dst: this_reg });
            self.emit(Op::Call {
                dst: called,
                callee: decorator,
                this_reg,
                mode: CALL,
            });
            let typed = self.reg()?;
            self.emit(Op::Un {
                dst: typed,
                op: UN_TYPEOF,
                src: called,
            });
            let undef_name = self.load_string("undefined")?;
            let is_undef = self.reg()?;
            self.emit(Op::Bin {
                dst: is_undef,
                op: BIN_SEQ,
                left: typed,
                right: undef_name,
            });
            let keep = self.jump_if(is_undef, WHEN_TRUTHY);
            let obj_name = self.load_string("object")?;
            let is_obj = self.reg()?;
            self.emit(Op::Bin {
                dst: is_obj,
                op: BIN_SEQ,
                left: typed,
                right: obj_name,
            });
            let obj_ok = self.jump_if(is_obj, WHEN_TRUTHY);
            self.throw_type_error("accessor decorator must return undefined or an object")?;
            let obj_pc = self.here()?;
            self.patch(obj_ok, obj_pc)?;
            let null_reg = self.reg()?;
            self.emit(Op::LoadNull { dst: null_reg });
            let not_null = self.reg()?;
            self.emit(Op::Bin {
                dst: not_null,
                op: BIN_SNE,
                left: called,
                right: null_reg,
            });
            let nn_ok = self.jump_if(not_null, WHEN_TRUTHY);
            self.throw_type_error("accessor decorator must return undefined or an object")?;
            let nn_pc = self.here()?;
            self.patch(nn_ok, nn_pc)?;
            for (prop, is_init) in [("get", false), ("set", false), ("init", true)] {
                let prop_key = self.load_string(prop)?;
                let prop_val = self.reg()?;
                self.emit(Op::GetProp {
                    dst: prop_val,
                    obj: called,
                    key: prop_key,
                });
                let prop_typed = self.reg()?;
                self.emit(Op::Un {
                    dst: prop_typed,
                    op: UN_TYPEOF,
                    src: prop_val,
                });
                let prop_undef = self.reg()?;
                self.emit(Op::Bin {
                    dst: prop_undef,
                    op: BIN_SEQ,
                    left: prop_typed,
                    right: undef_name,
                });
                let prop_keep = self.jump_if(prop_undef, WHEN_TRUTHY);
                let func_name = self.load_string("function")?;
                let prop_is_fn = self.reg()?;
                self.emit(Op::Bin {
                    dst: prop_is_fn,
                    op: BIN_SEQ,
                    left: prop_typed,
                    right: func_name,
                });
                let prop_ok = self.jump_if(prop_is_fn, WHEN_TRUTHY);
                self.throw_type_error(
                    "accessor decorator result properties must be undefined or functions",
                )?;
                let prop_pc = self.here()?;
                self.patch(prop_ok, prop_pc)?;
                if is_init {
                    init_temps.push(self.stash_let(prop_val)?);
                } else if prop == "get" {
                    cur_get = prop_val;
                } else {
                    cur_set = prop_val;
                }
                let prop_done = self.here()?;
                self.patch(prop_keep, prop_done)?;
            }
            let next_value = self.reg()?;
            self.emit(Op::Object { dst: next_value });
            let get_key = self.load_string("get")?;
            self.emit(Op::DefMethod {
                obj: next_value,
                key: get_key,
                src: cur_get,
                attrs: 7,
            });
            let set_key = self.load_string("set")?;
            self.emit(Op::DefMethod {
                obj: next_value,
                key: set_key,
                src: cur_set,
                attrs: 7,
            });
            cur_value = next_value;
            let done_pc = self.here()?;
            self.patch(keep, done_pc)?;
        }
        self.set_name(&final_get_name, cur_get)?;
        self.set_name(&final_set_name, cur_set)?;
        self.emit_seal_inits(list)?;
        self.emit(Op::SetHome {
            func: cur_get,
            home,
        });
        self.emit(Op::SetHome {
            func: cur_set,
            home,
        });
        let private = matches!(key, PropKey::Private(_));
        let install_on_instance = private && !is_static;
        let (getter_temp, setter_temp) = if install_on_instance {
            let getter_temp = format!(
                "\u{200c}ag{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            let setter_temp = format!(
                "\u{200c}as{}",
                backing
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            );
            self.declare(&getter_temp, DECL_LET)?;
            self.init_name(&getter_temp, cur_get)?;
            self.declare(&setter_temp, DECL_LET)?;
            self.init_name(&setter_temp, cur_set)?;
            (Some(getter_temp), Some(setter_temp))
        } else {
            if is_static {
                if let Some(temp) = hoisted {
                    let key_name = self.name_id(temp)?;
                    let key_reg = self.reg()?;
                    self.emit(Op::GetName {
                        dst: key_reg,
                        name: key_name,
                    });
                    self.emit(Op::CheckStaticKey { key: key_reg });
                }
            }
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: home,
                key: key_reg,
                src: cur_set,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: home,
                key: key_reg,
                src: cur_get,
                enumerable: 0,
            });
            (None, None)
        };
        let init_idx = self.compile_auto_storage(
            key,
            init,
            hoisted,
            &backing,
            getter_temp.as_deref(),
            setter_temp.as_deref(),
            &init_temps,
            Some(list),
        )?;
        let id = u32::try_from(init_idx).map_err(|_| err("function index overflow"))?;
        if is_static {
            self.emit(Op::ArgMark);
            let call = self.reg()?;
            let func = self.reg()?;
            self.emit(Op::Closure {
                dst: func,
                func: id,
            });
            self.emit(Op::SetHome { func, home: ctor });
            self.emit(Op::Call {
                dst: call,
                callee: func,
                this_reg: ctor,
                mode: CALL_METHOD,
            });
        } else {
            field_inits.push(id);
        }
        Ok(())
    }

    fn compile_auto_get(&mut self, backing: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key = self.load_binding(backing)?;
        let dst = self.reg()?;
        self.emit(Op::GetProp {
            dst,
            obj: this_reg,
            key,
        });
        self.emit(Op::Return { src: dst });
        self.restore(saved);
        Ok(idx)
    }

    fn compile_auto_set(&mut self, backing: &str) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 1,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = false;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let value = self.reg()?;
        self.emit(Op::LoadArg {
            dst: value,
            index: 0,
        });
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key = self.load_binding(backing)?;
        self.emit(Op::SetProp {
            obj: this_reg,
            key,
            src: value,
        });
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Writes the auto-accessor's private slot. When `getter_temp` is set,
    /// this is an instance private accessor: the shared getter and setter
    /// are installed on `this` after the slot exists.
    fn compile_auto_storage(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        hoisted: Option<&str>,
        backing: &str,
        getter_temp: Option<&str>,
        setter_temp: Option<&str>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        let private_hint;
        let hint = match key {
            PropKey::Ident(name) | PropKey::String(name) => Some(name.as_str()),
            PropKey::Private(name) => {
                private_hint = format!("#{name}");
                Some(private_hint.as_str())
            }
            _ => None,
        };
        let value = if let Some(init) = init {
            if let Some(hint) = hint {
                self.compile_expr_infer(init, hint)?
            } else {
                self.compile_expr(init)?
            }
        } else {
            let dst = self.reg()?;
            self.emit(Op::LoadUndef { dst });
            dst
        };
        let value = self.apply_extra_initializers(extras, value)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let slot = self.load_binding(backing)?;
        self.emit(Op::DefMethod {
            obj: this_reg,
            key: slot,
            src: value,
            attrs: 0b101,
        });
        // Spec: proposal-decorators field extra initializers run immediately
        // after the auto-accessor slot initializes, with `this` set to the
        // instance (or the constructor when static). Sealed at class-
        // definition time; this per-construction run uses the noseal path.
        if let Some(list) = inits {
            self.emit_run_inits_noseal(list, this_reg)?;
        }
        if let (Some(getter_temp), Some(setter_temp)) = (getter_temp, setter_temp) {
            let getter = self.reg()?;
            let getter_name = self.intern_string(getter_temp)?;
            self.emit(Op::GetName {
                dst: getter,
                name: getter_name,
            });
            let setter = self.reg()?;
            let setter_name = self.intern_string(setter_temp)?;
            self.emit(Op::GetName {
                dst: setter,
                name: setter_name,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefSetter {
                obj: this_reg,
                key: key_reg,
                src: setter,
                enumerable: 0,
            });
            let key_reg = self.compile_key_hoisted(key, hoisted)?;
            self.emit(Op::DefGetter {
                obj: this_reg,
                key: key_reg,
                src: getter,
                enumerable: 0,
            });
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    fn compile_field_fn(
        &mut self,
        key: &PropKey,
        init: Option<&Expr>,
        hoisted: Option<&str>,
        extras: &[String],
        inits: Option<&DecorInitList>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        // ECMA-262 §15.7.10 — ClassFieldDefinitionEvaluation applies
        // SetFunctionName when the initializer is an anonymous function
        // definition, so literal keys infer into the function's `name`.
        // Private keys infer with the `#` spelling — the same string the
        // parser hands to private methods (ECMA-262 §15.7.10 step 7 —
        // SetFunctionName receives the PrivateIdentifier's own text).
        let private_hint;
        let hint = match key {
            PropKey::Ident(name) | PropKey::String(name) => Some(name.as_str()),
            PropKey::Private(name) => {
                private_hint = format!("#{name}");
                Some(private_hint.as_str())
            }
            _ => None,
        };
        let value = if let Some(init) = init {
            if let Some(hint) = hint {
                self.compile_expr_infer(init, hint)?
            } else {
                self.compile_expr(init)?
            }
        } else {
            let dst = self.reg()?;
            self.emit(Op::LoadUndef { dst });
            dst
        };
        let value = self.apply_extra_initializers(extras, value)?;
        let this_reg = self.reg()?;
        self.emit(Op::LoadThis { dst: this_reg });
        let key_reg = self.compile_key_hoisted(key, hoisted)?;
        // ECMA-262 §15.7.5/§10.1: private fields install with define
        // semantics (writable, non-enumerable, configurable) — a SetProp
        // would trip the brand check because the element does not exist yet.
        if matches!(key, PropKey::Private(_)) {
            self.emit(Op::DefMethod {
                obj: this_reg,
                key: key_reg,
                src: value,
                attrs: 0b101,
            });
        } else {
            // ECMA-262 §15.7.10 — field installation is DefineOwnProperty
            // (CreateDataPropertyOrThrow), never Set: an inherited setter on
            // the superclass prototype chain must not intercept it, and the
            // property lands writable+enumerable+configurable.
            self.emit(Op::DefMethod {
                obj: this_reg,
                key: key_reg,
                src: value,
                attrs: 0b111,
            });
        }
        // Spec: proposal-decorators field extra initializers run immediately
        // after the field initializes, with `this` set to the instance (or
        // the constructor when static). Sealed at class-definition time;
        // this per-construction run uses the noseal path.
        if let Some(list) = inits {
            self.emit_run_inits_noseal(list, this_reg)?;
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
    }

    /// Compiles a class static block body as a synthetic zero-argument
    /// function. The block runs once at class definition time with `this`
    /// bound to the constructor (ECMA-262 §15.7.14); its completion value is
    /// discarded.
    fn compile_static_block_fn(&mut self, body: &[Stmt]) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: None,
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            no_arguments: true,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.no_arguments = true;
        self.loops.clear();
        self.completing = false;
        self.allows_super = true;
        self.enter();
        self.compile_scope(body, ScopeKind::Block)?;
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.leave();
        self.restore(saved);
        Ok(idx)
    }

    fn synthetic_constructor(
        &mut self,
        derived: bool,
        hint: Option<&str>,
    ) -> Result<usize, CompileError> {
        let idx = self.push_func(FuncMeta {
            name: hint.map(std::borrow::ToOwned::to_owned),
            length: 0,
            strict: true,
            arrow: false,
            new_target: true,
            is_async: false,
            is_generator: false,
            derived,
            class_ctor: true,
            construct: true,
            script: false,
            no_arguments: false,
            source: None,
        });
        let saved = self.snapshot();
        self.current = idx;
        self.new_target = self.functions[idx].new_target;
        self.env_depth = 0;
        self.completing = false;
        self.allows_super = derived;
        self.enter();
        if derived {
            self.emit(Op::ArgMark);
            let rest = self.reg()?;
            self.emit(Op::ArgsRest { dst: rest, skip: 0 });
            // ECMA-262 §10.2.3 — the default constructor forwards its
            // argument list to super directly; spreading through the
            // iteration protocol would expose a user-visible
            // Array.prototype[Symbol.iterator] the specification never
            // consults.
            self.emit(Op::SpreadDirect { src: rest });
            let dst = self.reg()?;
            self.emit(Op::SuperCall { dst });
        }
        let ret = self.reg()?;
        self.emit(Op::LoadUndef { dst: ret });
        self.emit(Op::Return { src: ret });
        self.restore(saved);
        Ok(idx)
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

    /// Compile an expression in a name-inferring position: anonymous function,
    /// arrow, and class definitions acquire `hint` as their `name` property
    /// (ECMA-262 §9.2.11, applied through §13.3/§14.3/§15.x inference rules).
    fn compile_expr_infer(&mut self, expr: &Expr, hint: &str) -> Result<u32, CompileError> {
        match expr {
            Expr::Function(func) => self.compile_func_expr(func, Role::Function, Some(hint)),
            Expr::Arrow(func) => self.compile_func(func, Role::Arrow, Some(hint)),
            Expr::Class(class) => self.compile_class(class, Some(hint)),
            // ECMA-262 §8.5.2 IsAnonymousFunctionDefinition: parentheses are
            // transparent — `(function(){})` still infers, `(0, function(){})`
            // does not because the comma expression is not a function.
            Expr::Paren(inner) => self.compile_expr_infer(inner, hint),
            _ => self.compile_expr(expr),
        }
    }

    /// Name hint for a binding target: simple identifiers infer, patterns do not.
    fn binding_hint(binding: &Binding) -> Option<&str> {
        match binding {
            Binding::Ident(name) => Some(name.as_str()),
            _ => None,
        }
    }

    fn apply_default(
        &mut self,
        default: Option<&Expr>,
        src: u32,
        hint: Option<&str>,
    ) -> Result<u32, CompileError> {
        let Some(default) = default else {
            return Ok(src);
        };
        let jump = self.jump_if(src, WHEN_DEF);
        let value = match hint {
            Some(hint) => self.compile_expr_infer(default, hint)?,
            None => self.compile_expr(default)?,
        };
        self.emit(Op::Move {
            dst: src,
            src: value,
        });
        let pc = self.here()?;
        self.patch(jump, pc)?;
        Ok(src)
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        self.check_stack()?;
        match expr {
            Expr::Await(inner) => {
                if !self.functions[self.current].is_async {
                    return Err(err("'await' is only valid inside an async function"));
                }
                let src = self.compile_expr(inner)?;
                let dst = self.reg()?;
                self.emit(Op::Await { dst, src });
                Ok(dst)
            }
            Expr::ImportCall {
                specifier,
                options,
                source_phase,
                defer_phase,
            } => {
                let src = self.compile_expr(specifier)?;
                let options = if let Some(options) = options {
                    self.compile_expr(options)?
                } else {
                    u32::MAX
                };
                let phase = if *defer_phase {
                    2
                } else {
                    u32::from(*source_phase)
                };
                let dst = self.reg()?;
                self.emit(Op::DynamicImport {
                    dst,
                    src,
                    options,
                    source: phase,
                });
                Ok(dst)
            }
            Expr::Yield { delegate, value } => {
                if !self.functions[self.current].is_generator {
                    return Err(err("'yield' is only valid inside a generator function"));
                }
                let src = match value {
                    Some(inner) => self.compile_expr(inner)?,
                    None => {
                        let reg = self.reg()?;
                        self.emit(Op::LoadUndef { dst: reg });
                        reg
                    }
                };
                let dst = self.reg()?;
                self.emit(Op::Yield {
                    dst,
                    src,
                    delegate: u32::from(*delegate),
                });
                Ok(dst)
            }
            Expr::Paren(inner) => self.compile_expr(inner),
            Expr::Ident(name) => {
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::GetName { dst, name });
                Ok(dst)
            }
            Expr::This => {
                let dst = self.reg()?;
                self.emit(Op::LoadThis { dst });
                Ok(dst)
            }
            Expr::Super => Err(err("'super' is only valid in a call or member expression")),
            Expr::NewTarget => {
                // Script early error: `new.target` is only legal where a
                // function body (or an arrow inheriting one) supplies the
                // binding (ECMA-262 §13.3).
                if !self.new_target {
                    return Err(err("new.target is not allowed outside a function body"));
                }
                let dst = self.reg()?;
                self.emit(Op::LoadNewTarget { dst });
                Ok(dst)
            }
            Expr::ImportMeta => {
                let dst = self.reg()?;
                self.emit(Op::LoadImportMeta { dst });
                Ok(dst)
            }
            Expr::Null => {
                let dst = self.reg()?;
                self.emit(Op::LoadNull { dst });
                Ok(dst)
            }
            Expr::Bool(value) => {
                let dst = self.reg()?;
                self.emit(Op::LoadBool { dst, value: *value });
                Ok(dst)
            }
            Expr::Number { value, legacy } => {
                if *legacy != NumericLegacy::None && self.functions[self.current].strict {
                    return Err(err("legacy octal is not allowed in strict mode"));
                }
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            Expr::BigInt(text) => {
                let idx = self.intern_bigint(text)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            Expr::String {
                value,
                legacy_octal_escape,
                units,
                ..
            } => {
                if *legacy_octal_escape && self.functions[self.current].strict {
                    return Err(err("legacy octal escape is not allowed in strict mode"));
                }
                if let Some(units) = units {
                    self.load_units(units)
                } else {
                    self.load_string(value)
                }
            }
            Expr::PrivateName(name) => self.load_private(name),
            Expr::Regex {
                pattern,
                flags,
                units,
            } => {
                // ECMA-262 §22.2.1: the regular expression grammar is validated
                // when the enclosing script or module is parsed — the literal
                // is a SyntaxError at compile time, not a lazy failure at its
                // first execution.
                let (text, exact) = match units {
                    Some(units) => (regexp_pattern_text(units), Some(units)),
                    None => (pattern.clone(), None),
                };
                if let Err(regex_err) = ae_regex::RegExp::compile(&text, flags) {
                    if regex_err.is_stack_exhausted() {
                        return Err(err(regex_err.message));
                    }
                    return Err(err(format!("invalid regular expression: {regex_err}")));
                }
                let units = match exact {
                    Some(units) => Some(self.intern_units(units)?),
                    None => None,
                };
                let pattern = self.intern_string(&text)?;
                let flags = self.intern_string(flags)?;
                let dst = self.reg()?;
                self.emit(Op::RegExp {
                    dst,
                    pattern,
                    flags,
                    units,
                });
                Ok(dst)
            }
            Expr::Array { elements, .. } => self.compile_array(elements),
            Expr::Object { props, .. } => self.compile_object(props),
            Expr::Function(func) => self.compile_func_expr(func, Role::Function, None),
            Expr::Arrow(func) => self.compile_func(func, Role::Arrow, None),
            Expr::Class(class) => self.compile_class(class, None),
            Expr::Unary { op, argument } => self.compile_unary(*op, argument),
            Expr::Update {
                op,
                prefix,
                argument,
            } => self.compile_update(*op, *prefix, argument),
            Expr::Binary { op, left, right } => self.compile_binary(*op, left, right),
            Expr::Assign { op, left, right } => self.compile_assign(*op, left, right),
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let test = self.compile_expr(test)?;
                let dst = self.reg()?;
                let else_jump = self.jump_if(test, WHEN_FALSY);
                let yes = self.compile_expr(consequent)?;
                self.emit(Op::Move { dst, src: yes });
                let end_jump = self.jump(0);
                let else_pc = self.here()?;
                self.patch(else_jump, else_pc)?;
                let no = self.compile_expr(alternate)?;
                self.emit(Op::Move { dst, src: no });
                let end_pc = self.here()?;
                self.patch(end_jump, end_pc)?;
                Ok(dst)
            }
            Expr::Sequence(items) => {
                let mut last = self.reg()?;
                self.emit(Op::LoadUndef { dst: last });
                for item in items {
                    last = self.compile_expr(item)?;
                }
                Ok(last)
            }
            Expr::Template(parts) => self.compile_template(parts),
            Expr::Spread(_) => Err(err("spread is only valid in a call, array, or object")),
            Expr::Call { .. }
            | Expr::Member { .. }
            | Expr::New { .. }
            | Expr::TaggedTemplate { .. } => self.compile_chain(expr),
        }
    }

    fn compile_chain(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        self.pending_receiver = None;
        if let Expr::New { callee, arguments } = expr {
            if matches!(peel(callee), Expr::Super) {
                return Err(err("'new super' is not valid"));
            }
            let callee = self.compile_expr(callee)?;
            self.emit_args(arguments)?;
            let dst = self.reg()?;
            self.emit(Op::Call {
                dst,
                callee,
                this_reg: 0,
                mode: CALL_NEW,
            });
            return Ok(dst);
        }
        let (base, links) = explode(expr);
        if matches!(base, Expr::Super) {
            return self.compile_super(&links);
        }
        // Spec: ECMA-262 §13.3.6.1 (`FunctionCall` evaluation) and §19.2.1.
        // A call whose callee reference is the identifier `eval` is the direct-eval
        // syntactic form. Parentheses preserve the reference; a property access,
        // sequence expression, or any other callee does not. The opcode records only
        // directness candidacy: the VM must still prove the callee is `%eval%`.
        let mut eval_reference = matches!(peel(base), Expr::Ident(name) if name == "eval");
        let mut ident_name = if let Expr::Ident(name) = peel(base) {
            Some(self.name_id(name)?)
        } else {
            None
        };
        // Spec: ECMA-262 §13.3.6.1 (`EvaluateCall`) and §13.3.11 (Tagged
        // Templates): the callee identifier reference and `GetValue(ref)` must
        // be evaluated before arguments or template substitutions, so calls
        // like `e(e = 0)` invoke the pre-assignment callee and side-effectful
        // arguments cannot mutate the callee binding or run before an
        // undeclared-callee `ReferenceError`. `Op::CallName` defers lookup
        // until after `emit_args` (required for `WithBaseObject` and used by
        // JIT leaf inlining), so only defer when an enclosing `with` (or direct
        // `eval`) may exist or every argument/substitution is side-effect-free.
        let may_have_with = self.with_depth > 0 || self.in_eval;
        let has_effectful_pre_call_exprs = match links.first() {
            Some(Link::Call { args, .. }) => !args
                .iter()
                .all(|arg| matches!(arg, ae_js_syntax::Arg::Expr(e) if expr_is_call_arg_pure(e))),
            Some(Link::Template { parts }) => parts.iter().any(|p| match p {
                ae_js_syntax::TemplatePart::Expr(expr) => !expr_is_call_arg_pure(expr),
                ae_js_syntax::TemplatePart::Text { .. } => false,
            }),
            _ => false,
        };
        let defer_name = ident_name.is_some()
            && !eval_reference
            && (may_have_with || !has_effectful_pre_call_exprs)
            && matches!(
                links.first(),
                Some(
                    Link::Call {
                        optional: false,
                        ..
                    } | Link::Template { .. }
                )
            );
        if !defer_name {
            ident_name = None;
        }
        let result = self.reg()?;
        let mut current = if defer_name {
            self.emit(Op::LoadUndef { dst: result });
            result
        } else {
            let current = self.compile_expr(base)?;
            self.emit(Op::Move {
                dst: result,
                src: current,
            });
            current
        };
        let mut end_jumps = Vec::new();
        for link in links {
            match link {
                Link::Call { args, optional } => {
                    if !optional
                        && !eval_reference
                        && self.pending_receiver.is_none()
                        && let Some(name) = ident_name.take()
                    {
                        self.emit_args(args)?;
                        let dst = self.reg()?;
                        self.emit(Op::CallName { dst, name });
                        current = dst;
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                        continue;
                    }
                    ident_name = None;
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else if eval_reference {
                        eval_reference = false;
                        // `eval?.(...)` is never the direct-eval form — the
                        // optional chain breaks the syntactic reference, so
                        // the call evaluates in the global scope exactly like
                        // an indirect invocation (ECMA-262 §13.3.6.1 with
                        // §19.2.1.1 — only `eval(...)` carries candidacy).
                        if optional {
                            (CALL, result)
                        } else {
                            (CALL_EVAL, result)
                        }
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Template { parts } => {
                    // Spec: ECMA-262 §13.3.11. The tag call evaluates with the
                    // reference's receiver exactly like a plain call; the first
                    // argument is the frozen template object, followed by the
                    // substitutions in source order.
                    eval_reference = false;
                    if self.pending_receiver.is_none()
                        && let Some(name) = ident_name.take()
                    {
                        let tmpl = self.compile_template_object(parts)?;
                        self.emit(Op::ArgMark);
                        self.emit(Op::Arg { src: tmpl });
                        for part in parts {
                            if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                                let src = self.compile_expr(expr)?;
                                self.emit(Op::Arg { src });
                            }
                        }
                        let dst = self.reg()?;
                        self.emit(Op::CallName { dst, name });
                        current = dst;
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                        continue;
                    }
                    ident_name = None;
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in parts {
                        if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                            let src = self.compile_expr(expr)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Prop { key, optional } => {
                    eval_reference = false;
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let key = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    self.emit(Op::GetProp {
                        dst,
                        obj: result,
                        key,
                    });
                    self.note_receiver(result)?;
                    current = dst;
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
            }
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        let _ = current;
        self.pending_receiver = None;
        Ok(result)
    }

    fn compile_super(&mut self, links: &[Link<'_>]) -> Result<u32, CompileError> {
        // A super call is any chain whose first link is a non-optional call —
        // `super()["x"]` is still a super call whose result is then accessed,
        // so the derived-constructor requirement applies to the whole chain
        // (ECMA-262 §12.3.5.1).
        let super_call = matches!(
            links.first(),
            Some(Link::Call {
                optional: false,
                ..
            })
        );
        if (super_call && !self.allows_super_call) || (!super_call && !self.allows_super) {
            return Err(err(if super_call {
                "'super()' is only valid inside a derived constructor"
            } else {
                "'super' is only valid inside a method or constructor"
            }));
        }
        let result = self.reg()?;
        let mut rest = links;
        // After a super call the chain continues with ordinary property
        // accesses and calls on the call result — the `saw_prop` state of the
        // loop below is exactly that mode.
        let mut saw_prop = false;
        if super_call {
            if let Some(Link::Call { args, .. }) = links.first() {
                self.emit_args(args)?;
                self.emit(Op::SuperCall { dst: result });
                rest = &links[1..];
                saw_prop = true;
            }
        } else {
            self.emit(Op::LoadUndef { dst: result });
        }
        let mut end_jumps = Vec::new();
        for link in rest {
            match link {
                Link::Prop { key, optional, .. } => {
                    if *optional && !saw_prop {
                        return Err(err("optional 'super' is not valid"));
                    }
                    if *optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    // The superbase this-binding check orders before the
                    // key expression — an uninitialized `this` is a
                    // ReferenceError even when the key itself would throw
                    // (ECMA-262 §13.3.7.1 steps 1-3).
                    if !saw_prop {
                        let probe = self.reg()?;
                        self.emit(Op::LoadThis { dst: probe });
                    }
                    let key = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    if saw_prop {
                        self.emit(Op::GetProp {
                            dst,
                            obj: result,
                            key,
                        });
                        self.note_receiver(result)?;
                    } else {
                        self.emit(Op::GetSuper { dst, key });
                        let this_reg = self.reg()?;
                        self.emit(Op::LoadThis { dst: this_reg });
                        self.note_receiver(this_reg)?;
                        saw_prop = true;
                    }
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Call { args, optional } => {
                    if *optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadUndef { dst: result });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
                Link::Template { parts } => {
                    let (mode, this_reg) = if let Some(receiver) = self.pending_receiver.take() {
                        (CALL_METHOD, receiver)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in *parts {
                        if let ae_js_syntax::TemplatePart::Expr(expr) = part {
                            let src = self.compile_expr(expr)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    self.emit(Op::Move {
                        dst: result,
                        src: dst,
                    });
                }
            }
        }
        if !saw_prop {
            return Err(err("'super' must be a call or a member expression"));
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        self.pending_receiver = None;
        Ok(result)
    }

    fn note_receiver(&mut self, receiver: u32) -> Result<(), CompileError> {
        // The chain reuses `result`, so keep the receiver in its own register.
        let saved = self.reg()?;
        self.emit(Op::Move {
            dst: saved,
            src: receiver,
        });
        self.pending_receiver = Some(saved);
        Ok(())
    }

    fn emit_args(&mut self, args: &[ae_js_syntax::Arg]) -> Result<(), CompileError> {
        self.emit(Op::ArgMark);
        for arg in args {
            match arg {
                ae_js_syntax::Arg::Expr(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::Arg { src });
                }
                ae_js_syntax::Arg::Spread(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::SpreadArg { src });
                }
            }
        }
        Ok(())
    }
}

// The chain helper above referenced fields that need to live on Compiler.
// They are added in the impl continuation below via the struct update.

fn explode(expr: &Expr) -> (&Expr, Vec<Link<'_>>) {
    fn walk<'a>(expr: &'a Expr, links: &mut Vec<Link<'a>>) -> &'a Expr {
        match expr {
            Expr::Call {
                callee,
                arguments,
                optional,
            } => {
                let base = walk(callee, links);
                links.push(Link::Call {
                    args: arguments,
                    optional: *optional,
                });
                base
            }
            Expr::Member {
                object,
                property,
                computed: _,
                optional,
            } => {
                let base = walk(object, links);
                links.push(Link::Prop {
                    key: property,
                    optional: *optional,
                });
                base
            }
            Expr::TaggedTemplate { tag, parts } => {
                let base = walk(tag, links);
                links.push(Link::Template { parts });
                base
            }
            Expr::Paren(inner) => walk(inner, links),
            other => other,
        }
    }
    let mut links = Vec::new();
    let base = walk(expr, &mut links);
    (base, links)
}

/// Returns `true` when `expr` contains an optional chaining link that is NOT
/// terminated by grouping parentheses (`(a?.b)` ends its optional chain,
/// whereas `a?.b.c` keeps short-circuiting per ECMA-262 §13.3.9.1).
fn has_unparenthesized_optional(expr: &Expr) -> bool {
    match expr {
        Expr::Member {
            object, optional, ..
        } => *optional || has_unparenthesized_optional(object),
        Expr::Call {
            callee, optional, ..
        } => *optional || has_unparenthesized_optional(callee),
        Expr::TaggedTemplate { tag, .. } => has_unparenthesized_optional(tag),
        _ => false,
    }
}

/// Like [`explode`], but stops at `Expr::Paren` so parenthesized subchains
/// such as `delete (a?.b).c` do not short-circuit across the closing `)`.
fn explode_unparenthesized(expr: &Expr) -> (&Expr, Vec<Link<'_>>) {
    fn walk<'a>(expr: &'a Expr, links: &mut Vec<Link<'a>>) -> &'a Expr {
        match expr {
            Expr::Call {
                callee,
                arguments,
                optional,
            } => {
                let base = walk(callee, links);
                links.push(Link::Call {
                    args: arguments,
                    optional: *optional,
                });
                base
            }
            Expr::Member {
                object,
                property,
                computed: _,
                optional,
            } => {
                let base = walk(object, links);
                links.push(Link::Prop {
                    key: property,
                    optional: *optional,
                });
                base
            }
            Expr::TaggedTemplate { tag, parts } => {
                let base = walk(tag, links);
                links.push(Link::Template { parts });
                base
            }
            other => other,
        }
    }
    let mut links = Vec::new();
    let base = walk(expr, &mut links);
    (base, links)
}

enum Link<'a> {
    Prop {
        key: &'a Expr,
        optional: bool,
    },
    Call {
        args: &'a [ae_js_syntax::Arg],
        optional: bool,
    },
    Template {
        parts: &'a [ae_js_syntax::TemplatePart],
    },
}

/// True when evaluating `expr` as an argument to a bare-identifier call cannot
/// mutate any binding, invoke user code, or trigger observable side effects
/// before the callee binding is resolved (ECMA-262 §13.3.6.1).
fn expr_is_call_arg_pure(expr: &Expr) -> bool {
    match expr {
        Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Ident(_)
        | Expr::This => true,
        Expr::Paren(inner) => expr_is_call_arg_pure(inner),
        Expr::Unary { op, argument } => {
            !matches!(op, ae_js_syntax::UnaryOp::Delete) && expr_is_call_arg_pure(argument)
        }
        Expr::Binary { left, right, .. } => {
            expr_is_call_arg_pure(left) && expr_is_call_arg_pure(right)
        }
        _ => false,
    }
}

fn peel(expr: &Expr) -> &Expr {
    let mut current = expr;
    while let Expr::Paren(inner) = current {
        current = inner;
    }
    current
}

/// Implements IsAnonymousFunctionDefinition (ECMA-262 §8.5.2): true when the
/// expression syntactically IS a function, arrow, or class definition —
/// parentheses are transparent, but any other operator (including the comma
/// sequence) breaks the definition form even when it evaluates to a function.
fn is_anon_fn_def(expr: &Expr) -> bool {
    match expr {
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => true,
        Expr::Paren(inner) => is_anon_fn_def(inner),
        _ => false,
    }
}

impl Compiler {
    fn snapshot(&self) -> Snap {
        Snap {
            current: self.current,
            env_depth: self.env_depth,
            loops: self.loops.clone(),
            completing: self.completing,
            allows_super: self.allows_super,
            allows_super_call: self.allows_super_call,
            no_arguments: self.no_arguments,
            new_target: self.new_target,
            skip_len: self.skip_fn.len(),
            pending_receiver: self.pending_receiver,
        }
    }

    fn restore(&mut self, snap: Snap) {
        self.current = snap.current;
        self.env_depth = snap.env_depth;
        self.loops = snap.loops;
        self.completing = snap.completing;
        self.allows_super = snap.allows_super;
        self.allows_super_call = snap.allows_super_call;
        self.no_arguments = snap.no_arguments;
        self.new_target = snap.new_target;
        self.skip_fn.truncate(snap.skip_len);
        self.pending_receiver = snap.pending_receiver;
    }

    fn compile_array(&mut self, items: &[Option<Expr>]) -> Result<u32, CompileError> {
        let dst = self.reg()?;
        self.emit(Op::Array { dst });
        for item in items {
            match item {
                None => {
                    self.emit(Op::ArrayHole { arr: dst });
                }
                Some(Expr::Spread(inner)) => {
                    let src = self.compile_expr(inner)?;
                    self.emit(Op::SpreadArr { arr: dst, src });
                }
                Some(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::ArrayElem { arr: dst, src });
                }
            }
        }
        Ok(dst)
    }

    fn compile_object(&mut self, props: &[ObjProp]) -> Result<u32, CompileError> {
        // ECMA-262 §13.15.5.1: the cover-grammar shorthand-with-default form
        // `{a = init}` is only valid when reinterpreted as a destructuring
        // pattern — in a genuine object literal it is an early error.
        for prop in props {
            if let ObjProp::Value {
                value,
                shorthand: true,
                ..
            } = prop
            {
                if matches!(
                    peel(value),
                    Expr::Assign {
                        op: ae_js_syntax::AssignOp::Assign,
                        ..
                    }
                ) {
                    return Err(err("invalid shorthand property initializer"));
                }
            }
        }
        let dst = self.reg()?;
        self.emit(Op::Object { dst });
        let mut proto_seen = false;
        for prop in props {
            match prop {
                ObjProp::Spread(expr) => {
                    let src = self.compile_expr(expr)?;
                    self.emit(Op::SpreadObj { obj: dst, src });
                }
                ObjProp::Value {
                    key,
                    value,
                    shorthand,
                } if is_proto_init(key, *shorthand) => {
                    if proto_seen {
                        return Err(err("duplicate __proto__ property in object literal"));
                    }
                    proto_seen = true;
                    let proto = self.compile_expr(value)?;
                    self.emit(Op::SetProto { obj: dst, proto });
                }
                ObjProp::Value {
                    key,
                    value,
                    shorthand,
                } => {
                    // ECMA-262 §13.2.5.5 PropertyDefinitionEvaluation: the
                    // computed key converts through ToPropertyKey before the
                    // value expression evaluates.
                    let key = self.compile_key(key)?;
                    let src = self.compile_expr(value)?;
                    // Object-literal data properties use define semantics, and
                    // anonymous function values infer the property key as their
                    // name — but only in `key: value` form, never shorthand
                    // (ECMA-262 §13.3.5.5). The inference decision is syntactic
                    // (IsAnonymousFunctionDefinition): bit 8 of attrs enables
                    // the runtime key application only when the value
                    // expression IS an anonymous definition — `(0, function(){})`
                    // must not infer even though it evaluates to a function.
                    let attrs = if !*shorthand && is_anon_fn_def(value) {
                        15
                    } else {
                        7
                    };
                    self.emit(Op::DefMethod {
                        obj: dst,
                        key,
                        src,
                        attrs,
                    });
                }
                ObjProp::Method { key, func, kind } => {
                    let method = self.compile_method(func, *kind)?;
                    self.emit(Op::SetHome {
                        func: method,
                        home: dst,
                    });
                    let key = self.compile_key(key)?;
                    match kind {
                        MethodKind::Getter => {
                            self.emit(Op::DefGetter {
                                obj: dst,
                                key,
                                src: method,
                                enumerable: 1,
                            });
                        }
                        MethodKind::Setter => {
                            self.emit(Op::DefSetter {
                                obj: dst,
                                key,
                                src: method,
                                enumerable: 1,
                            });
                        }
                        MethodKind::Method => {
                            self.emit(Op::DefMethod {
                                obj: dst,
                                key,
                                src: method,
                                attrs: 15,
                            });
                        }
                    }
                }
            }
        }
        Ok(dst)
    }

    fn compile_key(&mut self, key: &PropKey) -> Result<u32, CompileError> {
        self.compile_key_hoisted(key, None)
    }

    /// Compiles a property key; `hoisted` names a hidden lexical temp already
    /// holding the key value for computed class-element keys, which evaluate
    /// once at class-definition time (ECMA-262 §15.7.10 step 10).
    fn compile_key_hoisted(
        &mut self,
        key: &PropKey,
        hoisted: Option<&str>,
    ) -> Result<u32, CompileError> {
        match key {
            PropKey::Ident(name) | PropKey::String(name) => self.load_string(name),
            PropKey::Number(value) => {
                let idx = self.intern_number(*value)?;
                let dst = self.reg()?;
                self.emit(Op::LoadConst { dst, idx });
                Ok(dst)
            }
            PropKey::Computed(expr) => {
                if let Some(temp) = hoisted {
                    let name_id = self.intern_string(temp)?;
                    let dst = self.reg()?;
                    self.emit(Op::GetName { dst, name: name_id });
                    Ok(dst)
                } else {
                    // ECMA-262 §13.2.5.5: ClassElementName and object-literal
                    // keys convert through ToPropertyKey as part of their own
                    // evaluation — user-observable conversion order precedes
                    // the value expressions that follow.
                    let value = self.compile_expr(expr)?;
                    let dst = self.reg()?;
                    self.emit(Op::ToPropKey { dst, src: value });
                    Ok(dst)
                }
            }
            PropKey::Private(name) => self.load_private(name),
        }
    }

    fn compile_template(
        &mut self,
        parts: &[ae_js_syntax::TemplatePart],
    ) -> Result<u32, CompileError> {
        let mut acc = self.load_string("")?;
        for part in parts {
            let piece = match part {
                ae_js_syntax::TemplatePart::Text {
                    cooked: Some(cooked),
                    ..
                } => self.load_string(cooked)?,
                ae_js_syntax::TemplatePart::Text { cooked: None, .. } => {
                    return Err(err("invalid escape in template literal"));
                }
                ae_js_syntax::TemplatePart::Expr(expr) => {
                    // Substitution values convert through string-hint
                    // `ToString` before joining — plain `+` concat would use
                    // default hint and misorder primitive-returning valueOf.
                    let raw = self.compile_expr(expr)?;
                    let dst = self.reg()?;
                    self.emit(Op::Un {
                        dst,
                        op: UN_STR,
                        src: raw,
                    });
                    dst
                }
            };
            let dst = self.reg()?;
            self.emit(Op::Bin {
                dst,
                op: BIN_ADD,
                left: acc,
                right: piece,
            });
            acc = dst;
        }
        Ok(acc)
    }

    /// Spec: ECMA-262 §13.3.8 (`GetTemplateObject`). Pool layout for the
    /// emitted op: `count` cooked strings contiguous from `base`, then the
    /// `count` matching raw strings. Entries append positionally rather than
    /// interning because the op references them as a range.
    fn compile_template_object(
        &mut self,
        parts: &[ae_js_syntax::TemplatePart],
    ) -> Result<u32, CompileError> {
        let texts: Vec<(Option<&str>, &str)> = parts
            .iter()
            .filter_map(|part| match part {
                ae_js_syntax::TemplatePart::Text { cooked, raw } => {
                    Some((cooked.as_deref(), raw.as_str()))
                }
                _ => None,
            })
            .collect();
        let count = u32::try_from(texts.len()).map_err(|_| err("template too large"))?;
        let base =
            u32::try_from(self.constants.len()).map_err(|_| err("constant pool overflow"))?;
        for (cooked, _) in &texts {
            // A non-string pool entry is the cooked `undefined` of an invalid
            // escape in a tagged template (ECMA-262 §12.9.6).
            let constant = match cooked {
                Some(text) => Constant::String((*text).to_owned()),
                None => Constant::Number(f64::NAN),
            };
            self.constants.push(constant);
        }
        for (_, raw) in &texts {
            self.constants.push(Constant::String((*raw).to_owned()));
        }
        let dst = self.reg()?;
        self.emit(Op::TemplateObject { dst, base, count });
        Ok(dst)
    }

    fn compile_unary(&mut self, op: UnaryOp, argument: &Expr) -> Result<u32, CompileError> {
        let argument = peel(argument);
        match op {
            UnaryOp::Typeof => {
                if let Expr::Ident(name) = argument {
                    let dst = self.reg()?;
                    let name = self.name_id(name)?;
                    self.emit(Op::TypeofName { dst, name });
                    return Ok(dst);
                }
            }
            UnaryOp::Delete => {
                return self.compile_delete(argument);
            }
            UnaryOp::Void | UnaryOp::Plus | UnaryOp::Minus | UnaryOp::Not | UnaryOp::BitNot => {}
        }
        let src = self.compile_expr(argument)?;
        let dst = self.reg()?;
        let code = match op {
            UnaryOp::Plus => UN_PLUS,
            UnaryOp::Minus => UN_MINUS,
            UnaryOp::Not => UN_NOT,
            UnaryOp::BitNot => UN_BITNOT,
            UnaryOp::Typeof => UN_TYPEOF,
            UnaryOp::Void => UN_VOID,
            UnaryOp::Delete => return Ok(dst),
        };
        self.emit(Op::Un { dst, op: code, src });
        Ok(dst)
    }

    fn compile_delete(&mut self, argument: &Expr) -> Result<u32, CompileError> {
        match peel(argument) {
            Expr::Ident(name) => {
                if self.functions[self.current].strict {
                    return Err(err(
                        "cannot delete an unqualified identifier in strict mode",
                    ));
                }
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::DeleteName { dst, name });
                Ok(dst)
            }
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if matches!(peel(object), Expr::Super) {
                    // The key expression still evaluates — its side effects
                    // are part of reference formation — but conversion never
                    // happens: the super-reference check throws ReferenceError
                    // first, with the this-binding check ordering ahead of
                    // even the key (ECMA-262 §13.5.1.2 step 4.b).
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let _key = self.compile_expr(property)?;
                    self.emit(Op::RaiseSuperDelete);
                    let dst = self.reg()?;
                    self.emit(Op::LoadBool { dst, value: false });
                    return Ok(dst);
                }
                if *optional || has_unparenthesized_optional(object) {
                    return self.compile_optional_delete(peel(argument));
                }
                let obj = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                let dst = self.reg()?;
                self.emit(Op::DelProp { dst, obj, key });
                Ok(dst)
            }
            other => {
                let _ = self.compile_expr(other)?;
                let dst = self.reg()?;
                self.emit(Op::LoadBool { dst, value: true });
                Ok(dst)
            }
        }
    }

    /// Lowers `delete` applied to an optional chain ending in a property
    /// reference (`delete a?.b`, `delete a?.b.c`, `delete a?.f().x`).
    ///
    /// Spec: ECMA-262 §13.5.1.2 (`delete` UnaryExpression) & §13.3.9.1
    /// (`OptionalExpression` evaluation) — any short-circuited optional step
    /// yields `undefined` (not a Reference Record), so `delete` evaluates to
    /// `true` without evaluating subsequent links or throwing `TypeError`.
    fn compile_optional_delete(&mut self, expr: &Expr) -> Result<u32, CompileError> {
        let (base, links) = explode_unparenthesized(expr);
        let base_reg = self.compile_expr(base)?;
        let result = self.reg()?;
        self.emit(Op::Move {
            dst: result,
            src: base_reg,
        });
        let mut end_jumps = Vec::new();
        let mut pending_receiver: Option<u32> = None;
        let last_idx = links.len().saturating_sub(1);
        for (idx, link) in links.into_iter().enumerate() {
            let is_last = idx == last_idx;
            match link {
                Link::Prop { key, optional } => {
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let key_reg = self.compile_expr(key)?;
                    let dst = self.reg()?;
                    if is_last {
                        self.emit(Op::DelProp {
                            dst,
                            obj: result,
                            key: key_reg,
                        });
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    } else {
                        let recv = self.reg()?;
                        self.emit(Op::Move {
                            dst: recv,
                            src: result,
                        });
                        pending_receiver = Some(recv);
                        self.emit(Op::GetProp {
                            dst,
                            obj: result,
                            key: key_reg,
                        });
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
                Link::Call { args, optional } => {
                    if optional {
                        let skip = self.jump_if(result, WHEN_NOT_NULLISH);
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                        end_jumps.push(self.jump(0));
                        let pc = self.here()?;
                        self.patch(skip, pc)?;
                    }
                    let (mode, this_reg) = if let Some(recv) = pending_receiver.take() {
                        (CALL_METHOD, recv)
                    } else {
                        (CALL, result)
                    };
                    self.emit_args(args)?;
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    if is_last {
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                    } else {
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
                Link::Template { parts } => {
                    let (mode, this_reg) = if let Some(recv) = pending_receiver.take() {
                        (CALL_METHOD, recv)
                    } else {
                        (CALL, result)
                    };
                    let tmpl = self.compile_template_object(parts)?;
                    self.emit(Op::ArgMark);
                    self.emit(Op::Arg { src: tmpl });
                    for part in parts {
                        if let ae_js_syntax::TemplatePart::Expr(e) = part {
                            let src = self.compile_expr(e)?;
                            self.emit(Op::Arg { src });
                        }
                    }
                    let dst = self.reg()?;
                    self.emit(Op::Call {
                        dst,
                        callee: result,
                        this_reg,
                        mode,
                    });
                    if is_last {
                        self.emit(Op::LoadBool {
                            dst: result,
                            value: true,
                        });
                    } else {
                        self.emit(Op::Move {
                            dst: result,
                            src: dst,
                        });
                    }
                }
            }
        }
        let end_pc = self.here()?;
        for jump in end_jumps {
            self.patch(jump, end_pc)?;
        }
        Ok(result)
    }

    fn compile_update(
        &mut self,
        op: UpdateOp,
        prefix: bool,
        argument: &Expr,
    ) -> Result<u32, CompileError> {
        // Sloppy update of a non-reference target — `f()++` — evaluates the
        // operand's side effects, then throws before any conversion or step:
        // the valueOf of the result never runs (ECMA-262 §13.4 with the
        // IsValidSimpleAssignmentTarget validation ordering).
        // Only call-family results defer validation to runtime — every
        // other non-reference shape (`this`, literals, binary expressions)
        // is the static-semantics early error in every mode.
        let non_reference = matches!(peel(argument), Expr::Call { .. });
        if non_reference && !self.functions[self.current].strict {
            let value = self.compile_expr(argument)?;
            let sink = self.reg()?;
            self.emit(Op::Move {
                dst: sink,
                src: value,
            });
            self.emit(Op::RaiseAssignTarget);
            return Ok(sink);
        }
        let place = self.place(peel(argument))?;
        let raw = self.read_place(&place)?;
        // Spec: ECMA-262 §13.4 step 3 — the expression value is the operand
        // after `ToNumeric`, not the raw reference value; postfix forms
        // answer the converted value, and the step computes from it in the
        // operand's numeric type (`BigInt` steps by `1n`).
        let current = self.reg()?;
        self.emit(Op::Un {
            dst: current,
            op: UN_NUMERIC,
            src: raw,
        });
        let updated = self.reg()?;
        self.emit(Op::Un {
            dst: updated,
            op: if op == UpdateOp::Inc { UN_INC } else { UN_DEC },
            src: current,
        });
        self.write_place(&place, updated)?;
        if prefix { Ok(updated) } else { Ok(current) }
    }

    /// Compiles `a + b + c + …` in a loop. The tree leans left, one level per
    /// operator, and generated code joins thousands of operands this way.
    fn compile_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        let mut pending = vec![(op, right)];
        let mut first = left;
        while let Expr::Binary { op, left, right } = first {
            pending.push((*op, right));
            first = left;
        }
        let mut value = self.compile_expr(first)?;
        while let Some((op, right)) = pending.pop() {
            value = self.compile_operator(op, value, right)?;
        }
        Ok(value)
    }

    fn compile_operator(
        &mut self,
        op: BinOp,
        left: u32,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        if matches!(op, BinOp::And | BinOp::Or | BinOp::Nullish) {
            let dst = left;
            let when = match op {
                BinOp::And => WHEN_FALSY,
                BinOp::Or => WHEN_TRUTHY,
                BinOp::Nullish => WHEN_NOT_NULLISH,
                _ => WHEN_FALSY,
            };
            let skip = self.jump_if(dst, when);
            let rhs = self.compile_expr(right)?;
            self.emit(Op::Move { dst, src: rhs });
            let pc = self.here()?;
            self.patch(skip, pc)?;
            return Ok(dst);
        }
        let right = self.compile_expr(right)?;
        let dst = self.reg()?;
        self.emit(Op::Bin {
            dst,
            op: bin_code(op),
            left,
            right,
        });
        Ok(dst)
    }

    fn compile_assign(
        &mut self,
        op: AssignOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<u32, CompileError> {
        if op == AssignOp::Assign {
            // Sloppy-mode targets that are not references at all — call
            // results, literals, binary expressions — still evaluate: the
            // target's side effects run, then the reference validation
            // throws before the right-hand side is ever evaluated
            // (ECMA-262 §13.15.2 — strict mode keeps the early error).
            let non_reference = matches!(peel(left), Expr::Call { .. });
            if non_reference && !self.functions[self.current].strict {
                let value = self.compile_expr(left)?;
                let sink = self.reg()?;
                self.emit(Op::Move {
                    dst: sink,
                    src: value,
                });
                self.emit(Op::RaiseAssignTarget);
                // The right-hand side never runs, but it compiles so every
                // closure and name it carries stays registered.
                let rhs = self.compile_expr(right)?;
                self.emit(Op::Move {
                    dst: sink,
                    src: rhs,
                });
                return Ok(sink);
            }
            // Assignment to a bare identifier reference infers the name of an
            // anonymous function definition (ECMA-262 §13.15.2). The
            // reference itself is created before the right-hand side is
            // evaluated (§13.15.2 step 1) — memoize it so a deleting getter
            // or unscopables mutation on the right cannot re-target the write.
            let memo = match peel(left) {
                Expr::Ident(name) => {
                    let base = self.reg()?;
                    let name_id = self.name_id(name)?;
                    self.emit(Op::ResolveNameRef {
                        dst: base,
                        name: name_id,
                    });
                    Some(base)
                }
                _ => None,
            };
            // ECMA-262 §13.15.2 step 1–2: the member reference — object,
            // key expression, and the ToPropertyKey conversion — completes
            // before the right-hand side evaluates, so a throwing key or a
            // mutating getter cannot observe the value mid-computation.
            let member_memo = match peel(left) {
                Expr::Member {
                    object,
                    property,
                    optional,
                    ..
                } if !*optional && !matches!(peel(object), Expr::Super) => {
                    // The key expression evaluates with the reference but
                    // its ToPropertyKey conversion defers into the write —
                    // after the right-hand side (ECMA-262 §13.3.4/§13.15.2).
                    let obj = self.compile_expr(object)?;
                    let key = self.compile_expr(property)?;
                    Some((obj, key))
                }
                _ => None,
            };
            // `super[k] = v` follows the same left-to-right order: the this
            // binding resolves (TDZ probe), the key expression runs, the
            // right-hand side runs, and only the write converts the key and
            // resolves the super base (ECMA-262 §13.3.3/§13.15.2).
            let super_memo = match peel(left) {
                Expr::Member {
                    object,
                    property,
                    optional,
                    ..
                } if !*optional && matches!(peel(object), Expr::Super) => {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    Some(self.compile_expr(property)?)
                }
                _ => None,
            };
            // NamedEvaluation needs IsIdentifierRef of the LHS itself:
            // `(fn) = function(){}` keeps the anonymous name "" because a
            // parenthesized identifier is not an IdentifierRef
            // (ECMA-262 §13.15.2).
            let value = match left {
                Expr::Ident(name) => self.compile_expr_infer(right, name)?,
                _ => self.compile_expr(right)?,
            };
            if let (Expr::Ident(name), Some(base)) = (peel(left), memo) {
                let name_id = self.name_id(name)?;
                self.emit(Op::SetNameRef {
                    name: name_id,
                    ref_obj: base,
                    src: value,
                });
            } else if let Some((obj, key)) = member_memo {
                self.emit(Op::SetProp {
                    obj,
                    key,
                    src: value,
                });
            } else if let Some(key) = super_memo {
                self.emit(Op::SetSuper { key, src: value });
            } else {
                // Pass the unpeeled target: parenthesized object and array
                // literals are not valid destructuring targets, and the
                // distinction is only visible before peeling.
                self.assign_to(left, value)?;
            }
            return Ok(value);
        }
        // Logical assignment (ECMA-262 §13.15.2): the target reference is
        // evaluated exactly once, and the right-hand side runs only when the
        // current value fails the operator's short-circuit condition.
        // Sloppy compound assignment to a non-reference — `f() += x` — runs
        // the target's side effects then throws before the read and before
        // the right-hand side, exactly like the plain-assignment validation
        // (ECMA-262 §13.15.2).
        let non_reference = matches!(peel(left), Expr::Call { .. });
        if non_reference && !self.functions[self.current].strict {
            let value = self.compile_expr(left)?;
            let sink = self.reg()?;
            self.emit(Op::Move {
                dst: sink,
                src: value,
            });
            self.emit(Op::RaiseAssignTarget);
            let rhs = self.compile_expr(right)?;
            self.emit(Op::Move {
                dst: sink,
                src: rhs,
            });
            return Ok(sink);
        }
        let when = match op {
            AssignOp::LogicalOr => Some(WHEN_TRUTHY),
            AssignOp::LogicalAnd => Some(WHEN_FALSY),
            AssignOp::LogicalNullish => Some(WHEN_NOT_NULLISH),
            _ => None,
        };
        let place = self.place(peel(left))?;
        let current = self.read_place(&place)?;
        if let Some(when) = when {
            let skip = self.jump_if(current, when);
            // Named evaluation applies to logical assignment exactly as it
            // does to plain assignment: an anonymous function or class on the
            // right infers its name from a bare-identifier target.
            let rhs = match left {
                Expr::Ident(name) => self.compile_expr_infer(right, name)?,
                _ => self.compile_expr(right)?,
            };
            self.write_place(&place, rhs)?;
            self.emit(Op::Move {
                dst: current,
                src: rhs,
            });
            let pc = self.here()?;
            self.patch(skip, pc)?;
            return Ok(current);
        }
        let rhs = self.compile_expr(right)?;
        let dst = self.reg()?;
        self.emit(Op::Bin {
            dst,
            op: assign_bin(op)?,
            left: current,
            right: rhs,
        });
        self.write_place(&place, dst)?;
        Ok(dst)
    }

    fn assign_to(&mut self, left: &Expr, src: u32) -> Result<(), CompileError> {
        match peel(left) {
            Expr::Ident(name) => self.set_name(name, src),
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if *optional {
                    return Err(err("cannot assign to an optional chain"));
                }
                if matches!(peel(object), Expr::Super) {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let key = self.compile_expr(property)?;
                    self.emit(Op::SetSuper { key, src });
                    return Ok(());
                }
                let obj = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                self.emit(Op::SetProp { obj, key, src });
                Ok(())
            }
            Expr::Array { .. } | Expr::Object { .. }
                if matches!(left, Expr::Array { .. } | Expr::Object { .. }) =>
            {
                // Destructuring targets must be bare literals: a parenthesized
                // object or array literal is not a valid assignment target,
                // even though parenthesized identifiers and members are.
                self.bind_expr(left, src)
            }
            Expr::Super => Err(err("cannot assign to 'super'")),
            Expr::Call { .. } if !self.functions[self.current].strict => {
                // Sloppy iteration heads validate the target at write time:
                // the enumeration value already sits in `src`, the target's
                // own side effects run now, and the validation throws before
                // the write — the body's first pass never starts
                // (ECMA-262 §14.7.5 with §13.15.2).
                let value = self.compile_expr(left)?;
                let sink = self.reg()?;
                self.emit(Op::Move {
                    dst: sink,
                    src: value,
                });
                self.emit(Op::RaiseAssignTarget);
                Ok(())
            }
            _ => Err(err("invalid assignment target")),
        }
    }

    fn place(&mut self, expr: &Expr) -> Result<Place, CompileError> {
        match peel(expr) {
            Expr::Ident(name) => {
                let base = self.reg()?;
                let name_id = self.name_id(name)?;
                self.emit(Op::ResolveNameRef {
                    dst: base,
                    name: name_id,
                });
                Ok(Place::Name(name.clone(), base))
            }
            Expr::Member {
                object,
                property,
                optional,
                ..
            } => {
                if *optional {
                    return Err(err("cannot update an optional chain"));
                }
                if matches!(peel(object), Expr::Super) {
                    if !self.allows_super {
                        return Err(err(
                            "'super' is only valid inside a method or derived constructor",
                        ));
                    }
                    let probe = self.reg()?;
                    self.emit(Op::LoadThis { dst: probe });
                    let key = self.compile_expr(property)?;
                    let ck = self.reg()?;
                    // Write-only paths (destructuring targets) never run
                    // `read_place`'s conversion — seed the memo register with
                    // the raw key so the write's own conversion fires exactly
                    // once in every shape (ECMA-262 §6.2.5.5 PutValue step
                    // 4.c converts an unconverted `[[ReferencedName]]`).
                    self.emit(Op::Move { dst: ck, src: key });
                    return Ok(Place::Super { key, ck });
                }
                let object = self.compile_expr(object)?;
                let key = self.compile_expr(property)?;
                let ck = self.reg()?;
                self.emit(Op::Move { dst: ck, src: key });
                Ok(Place::Prop { object, key, ck })
            }
            _ => Err(err("invalid update target")),
        }
    }

    fn read_place(&mut self, place: &Place) -> Result<u32, CompileError> {
        match place {
            Place::Name(name, base) => {
                let dst = self.reg()?;
                let name = self.name_id(name)?;
                self.emit(Op::GetNameRef {
                    dst,
                    name,
                    ref_obj: *base,
                });
                Ok(dst)
            }
            Place::Prop { object, key, ck } => {
                let dst = self.reg()?;
                self.emit(Op::GetPropMemo {
                    dst,
                    obj: *object,
                    key: *key,
                    ck: *ck,
                });
                Ok(dst)
            }
            Place::Super { key, ck } => {
                let dst = self.reg()?;
                self.emit(Op::GetSuperMemo {
                    dst,
                    key: *key,
                    ck: *ck,
                });
                Ok(dst)
            }
        }
    }

    fn write_place(&mut self, place: &Place, src: u32) -> Result<(), CompileError> {
        match place {
            Place::Name(name, base) => {
                let name_id = self.name_id(name)?;
                self.emit(Op::SetNameRef {
                    name: name_id,
                    ref_obj: *base,
                    src,
                });
                Ok(())
            }
            Place::Prop { object, ck, .. } => {
                self.emit(Op::SetProp {
                    obj: *object,
                    key: *ck,
                    src,
                });
                Ok(())
            }
            Place::Super { ck, key, .. } => {
                // Conversion is idempotent over already-converted keys, so
                // the memo write shares the read's conversion when one ran
                // and performs its own otherwise — never twice.
                let _ = key;
                self.emit(Op::SetSuperMemo {
                    key: *ck,
                    ck: *ck,
                    src,
                });
                Ok(())
            }
        }
    }

    fn bind_expr(&mut self, expr: &Expr, src: u32) -> Result<(), CompileError> {
        self.bind_assign_target(expr, src)
    }

    /// Assignment destructuring over arbitrary target expressions
    /// (ECMA-262 §13.15.5, `DestructuringAssignmentTarget`). Unlike binding
    /// patterns, assignment targets may be member expressions (`[x.y] = z`),
    /// which the `Binding` tree cannot represent — so this walks the expression
    /// tree directly, mirroring the structure of `bind` for declarations.
    fn bind_assign_target(&mut self, expr: &Expr, src: u32) -> Result<(), CompileError> {
        self.check_stack()?;
        match peel(expr) {
            Expr::Ident(name) => {
                let name = name.clone();
                self.set_name(&name, src)
            }
            Expr::Member { .. } | Expr::Super => {
                let place = self.place(expr)?;
                self.write_place(&place, src)
            }
            Expr::Array {
                elements: items, ..
            } => {
                // Spec: ECMA-262 §13.15.5.3 (`ArrayAssignmentPattern`) — the
                // rest element must be the final element of the pattern;
                // anything after it is an early error when the array
                // expression reparses as an assignment pattern.
                for (position, item) in items.iter().enumerate() {
                    if matches!(item, Some(Expr::Spread(_))) && position + 1 != items.len() {
                        return Err(err(
                            "rest element must be the final element of a destructuring pattern",
                        ));
                    }
                }
                let iter = self.reg()?;
                let next_fn = self.reg()?;
                self.emit(Op::GetIterator {
                    dst: iter,
                    next: next_fn,
                    src,
                });
                let mut rest = None;
                let mut count = 0usize;
                for item in items {
                    match item {
                        Some(Expr::Spread(inner)) => {
                            rest = Some(&**inner);
                        }
                        _ => count += 1,
                    }
                }
                // IteratorClose semantics mirror `bind` for declarations:
                // the close fires exactly when the pattern completes without
                // observing `done: true`.  Hole paths chain directly into the
                // next hole — or past the rest loop — so an exhausted
                // iterator is never stepped again and never closed
                // (ECMA-262 §13.15.5.3).
                let n = items.len();
                let last_consume = items
                    .iter()
                    .rposition(|item| !matches!(item, Some(Expr::Spread(_))));
                let rest_arr = if rest.is_some() {
                    let arr = self.reg()?;
                    self.emit(Op::Array { dst: arr });
                    Some(arr)
                } else {
                    None
                };
                let mut pending_hole_chain: Option<usize> = None;
                let mut seen = 0usize;
                for (idx, item) in items.iter().enumerate() {
                    let last = Some(idx) == last_consume;
                    match item {
                        None => {
                            let value = self.reg()?;
                            let done = self.emit(Op::IterStep {
                                dst: value,
                                iter,
                                next: next_fn,
                                done_pc: 0,
                            });
                            if last && rest.is_none() {
                                self.emit(Op::IterClose { iter });
                            }
                            let next = self.jump(0);
                            let hole_pc = self.here()?;
                            self.patch(done, hole_pc)?;
                            if let Some(chain) = pending_hole_chain.take() {
                                self.patch(chain, hole_pc)?;
                            }
                            if !last || rest.is_some() {
                                pending_hole_chain = Some(self.jump(0));
                            }
                            let join = self.here()?;
                            self.patch(next, join)?;
                        }
                        Some(Expr::Spread(_)) => {}
                        Some(other) => {
                            seen += 1;
                            let (target, default) = split_assign_default(other);
                            // Member-reference targets evaluate ahead of the
                            // element fetch — a computed key throwing before
                            // the first step still closes the never-started
                            // iterator, since the record is not yet exhausted
                            // (ECMA-262 §13.15.5.3 with §7.4.6).
                            let pre_place =
                                if matches!(peel(target), Expr::Member { .. } | Expr::Super) {
                                    let (pre_try, pre_flag) = self.close_region_start()?;
                                    let place = self.place(target)?;
                                    self.close_region_end(pre_try, pre_flag, iter)?;
                                    Some(place)
                                } else {
                                    None
                                };
                            let value = self.reg()?;
                            let done = self.emit(Op::IterStep {
                                dst: value,
                                iter,
                                next: next_fn,
                                done_pc: 0,
                            });
                            // Live path: the iterator produced a value.
                            let (try_at, close_flag) = self.close_region_start()?;
                            let live_value =
                                self.apply_default(default, value, expr_hint(target))?;
                            if let Some(place) = pre_place.clone() {
                                self.write_place(&place, live_value)?;
                            } else {
                                self.bind_assign_target(target, live_value)?;
                            }
                            self.close_region_end(try_at, close_flag, iter)?;
                            if last && rest.is_none() {
                                self.emit(Op::IterClose { iter });
                            }
                            let next = self.jump(0);
                            // Hole path: exhausted iterator — the value is
                            // undefined, then the default applies when present
                            // (ECMA-262 §14.3.3.1).  No close region: errors
                            // after exhaustion propagate without closing.
                            let hole_pc = self.here()?;
                            self.patch(done, hole_pc)?;
                            if let Some(chain) = pending_hole_chain.take() {
                                self.patch(chain, hole_pc)?;
                            }
                            let undef = self.reg()?;
                            self.emit(Op::LoadUndef { dst: undef });
                            let hole_value =
                                self.apply_default(default, undef, expr_hint(target))?;
                            if let Some(place) = pre_place {
                                self.write_place(&place, hole_value)?;
                            } else {
                                self.bind_assign_target(target, hole_value)?;
                            }
                            if !last || rest.is_some() {
                                pending_hole_chain = Some(self.jump(0));
                            }
                            let join = self.here()?;
                            self.patch(next, join)?;
                        }
                    }
                }
                let _ = count;
                let _ = seen;
                if n == 0 && rest.is_none() {
                    self.emit(Op::IterClose { iter });
                }
                if let Some(rest) = rest {
                    let arr = rest_arr.ok_or_else(|| err("missing rest array"))?;
                    // The rest target's reference evaluates ahead of the rest
                    // loop exactly as element references do: a throwing key
                    // closes the iterator while it is still non-exhausted.
                    let pre_place = if matches!(peel(rest), Expr::Member { .. } | Expr::Super) {
                        let (pre_try, pre_flag) = self.close_region_start()?;
                        let place = self.place(rest)?;
                        self.close_region_end(pre_try, pre_flag, iter)?;
                        Some(place)
                    } else {
                        None
                    };
                    let loop_pc = self.here()?;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    self.emit(Op::ArrayElem { arr, src: value });
                    let _ = self.jump(loop_pc);
                    let end_pc = self.here()?;
                    self.patch(done, end_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        self.patch(chain, end_pc)?;
                    }
                    // The rest loop always ends exhausted — no close.
                    if let Some(place) = pre_place {
                        self.write_place(&place, arr)?;
                    } else {
                        self.bind_assign_target(rest, arr)?;
                    }
                }
                Ok(())
            }

            Expr::Object { props, .. } => {
                // Spec: ECMA-262 §13.15.5.1 (`ObjectAssignmentPattern`) — the
                // rest property must be the final property of the pattern.
                for (position, prop) in props.iter().enumerate() {
                    if matches!(prop, ObjProp::Spread(_)) && position + 1 != props.len() {
                        return Err(err(
                            "rest property must be the final property of a destructuring pattern",
                        ));
                    }
                }
                self.emit(Op::RequireCoercible { src });
                let mut excluded = Vec::new();
                let mut rest = None;
                for prop in props {
                    match prop {
                        ObjProp::Spread(inner) => rest = Some(inner),
                        ObjProp::Value { key, value, .. } => {
                            let (target, default) = split_assign_default(value);
                            let key = self.compile_key(key)?;
                            // The exclusion list carries the evaluated key
                            // itself, so computed properties exclude their
                            // runtime value exactly (ECMA-262 §13.15.5.1 —
                            // the rest object copies every own enumerable key
                            // not already destructured).
                            excluded.push(key);
                            // ECMA-262 §13.15.5.5 KeyedDestructuringAssignment-
                            // Evaluation: a member target's reference — object
                            // and key expressions — evaluates before the source
                            // property reads, while the key conversion still
                            // defers into the write itself.
                            let target_memo = match peel(target) {
                                Expr::Member {
                                    object,
                                    property,
                                    optional,
                                    ..
                                } if !*optional && !matches!(peel(object), Expr::Super) => {
                                    let obj = self.compile_expr(object)?;
                                    let mkey = self.compile_expr(property)?;
                                    Some((obj, mkey))
                                }
                                _ => None,
                            };
                            let rval = self.reg()?;
                            self.emit(Op::GetProp {
                                dst: rval,
                                obj: src,
                                key,
                            });
                            let rval = self.apply_default(default, rval, expr_hint(target))?;
                            if let Some((obj, mkey)) = target_memo {
                                self.emit(Op::SetProp {
                                    obj,
                                    key: mkey,
                                    src: rval,
                                });
                            } else {
                                self.bind_assign_target(target, rval)?;
                            }
                        }
                        ObjProp::Method { .. } => {
                            return Err(err("method is not an assignment pattern"));
                        }
                    }
                }
                if let Some(rest) = rest {
                    let keys = self.reg()?;
                    self.emit(Op::Array { dst: keys });
                    for key in &excluded {
                        self.emit(Op::ArrayElem {
                            arr: keys,
                            src: *key,
                        });
                    }
                    let dst = self.reg()?;
                    self.emit(Op::RestObj { dst, src, keys });
                    self.bind_assign_target(rest, dst)?;
                }
                Ok(())
            }
            _ => Err(err("invalid destructuring assignment target")),
        }
    }

    /// Opens the close-on-abrupt region around destructuring binding work.
    /// Exceptions escaping the iterator's own `next` skip the close, but
    /// exceptions from target evaluation, defaults, or nested binding close
    /// the iterator before propagating (ECMA-262 §14.3.3.1, §13.15.5.5 —
    /// the close covers `BindingInitialization`, not `IteratorStep`).
    /// Opens a close-guarded destructuring region: the try intercepts every
    /// abrupt completion — throws exactly as generator return unwinds — and
    /// the finally closes the pattern iterator unless the binding work
    /// finished normally, which the flag register records (ECMA-262
    /// §13.7.5.13 step 5 with §7.4.6).
    fn close_region_start(&mut self) -> Result<(usize, u32), CompileError> {
        let flag = self.reg()?;
        self.emit(Op::LoadBool {
            dst: flag,
            value: false,
        });
        let try_at = self.emit(Op::Try {
            catch_pc: u32::MAX,
            finally_pc: u32::MAX,
            end_pc: 0,
        });
        Ok((try_at, flag))
    }

    /// Closes a region opened by `close_region_start`: the normal path presets
    /// the flag so the finally skips its close, while every abrupt completion
    /// arrives with the flag still clear and closes exactly once.
    fn close_region_end(
        &mut self,
        try_at: usize,
        flag: u32,
        iter: u32,
    ) -> Result<(), CompileError> {
        self.emit(Op::LoadBool {
            dst: flag,
            value: true,
        });
        self.emit(Op::TryEnd);
        let finally_pc = self.here()?;
        let skip_close = self.jump_if(flag, WHEN_TRUTHY);
        self.emit(Op::IterClose { iter });
        let after_close = self.here()?;
        self.patch(skip_close, after_close)?;
        self.emit(Op::FinallyEnd);
        let end_pc = self.here()?;
        let op = self.functions[self.current]
            .ops
            .get_mut(try_at)
            .ok_or_else(|| err("missing try"))?;
        if let Op::Try {
            catch_pc: catch_slot,
            finally_pc: finally_slot,
            end_pc: end_slot,
        } = op
        {
            *catch_slot = u32::MAX;
            *finally_slot = finally_pc;
            *end_slot = end_pc;
        }
        Ok(())
    }

    fn bind(&mut self, binding: &Binding, src: u32, dest: Dest) -> Result<(), CompileError> {
        self.check_stack()?;
        match binding {
            Binding::Ident(name) => match dest {
                Dest::Var => {
                    self.declare(name, DECL_VAR)?;
                    self.init_name(name, src)
                }
                Dest::Let | Dest::Const => self.init_name(name, src),
            },
            Binding::Array { elements, rest } => {
                let iter = self.reg()?;
                let next_fn = self.reg()?;
                self.emit(Op::GetIterator {
                    dst: iter,
                    next: next_fn,
                    src,
                });
                // IteratorClose fires exactly when the pattern completes
                // without observing `done: true` (ECMA-262 §14.3.3.1: close
                // unless the record is exhausted).  The control flow encodes the spec's
                // [[done]] bit precisely: once a step observes exhaustion,
                // control chains directly into the hole path of every later
                // element — no further `next` calls happen, and no close is
                // emitted on those paths.  The only non-exhausted completion
                // is the final element's live path, which closes after its
                // binding work.  Hole-path binding work is not close-guarded:
                // errors there propagate while [[done]] is already true.
                let n = elements.len();
                // The rest array is created up front: creating it runs no
                // user code, and hoisting it lets an exhausted hole path skip
                // the rest loop entirely — stepping an exhausted iterator
                // again would be observable through extra `next` calls.
                let rest_arr = if rest.is_some() {
                    let arr = self.reg()?;
                    self.emit(Op::Array { dst: arr });
                    Some(arr)
                } else {
                    None
                };
                let mut pending_hole_chain: Option<usize> = None;
                for (idx, element) in elements.iter().enumerate() {
                    let last = idx + 1 == n;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    if let Some(element) = element {
                        let (try_at, close_flag) = self.close_region_start()?;
                        let value = self.apply_default(
                            element.default.as_ref(),
                            value,
                            Self::binding_hint(&element.binding),
                        )?;
                        self.bind(&element.binding, value, dest)?;
                        self.close_region_end(try_at, close_flag, iter)?;
                    }
                    if last && rest.is_none() {
                        self.emit(Op::IterClose { iter });
                    }
                    let next = self.jump(0);
                    let hole_pc = self.here()?;
                    self.patch(done, hole_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        self.patch(chain, hole_pc)?;
                    }
                    if let Some(element) = element {
                        // An exhausted iterator still initializes the element
                        // binding — to the default when present, otherwise to
                        // undefined (ECMA-262 §14.3.3.1: if [[done]] is true
                        // the value is undefined, then BindingInitialization
                        // runs unconditionally).  No close region here: the
                        // iterator is already exhausted, so errors propagate
                        // without closing.
                        let undef = self.reg()?;
                        self.emit(Op::LoadUndef { dst: undef });
                        let value = self.apply_default(
                            element.default.as_ref(),
                            undef,
                            Self::binding_hint(&element.binding),
                        )?;
                        self.bind(&element.binding, value, dest)?;
                    }
                    if !last || rest.is_some() {
                        pending_hole_chain = Some(self.jump(0));
                    }
                    let join = self.here()?;
                    self.patch(next, join)?;
                }
                if n == 0 && rest.is_none() {
                    // The empty pattern performs no steps, so the iterator is
                    // never exhausted and the close is unconditional
                    // (ECMA-262 §14.3.3.1).
                    self.emit(Op::IterClose { iter });
                }
                if let Some(rest) = rest {
                    let arr = rest_arr.ok_or_else(|| err("missing rest array"))?;
                    let loop_pc = self.here()?;
                    let value = self.reg()?;
                    let done = self.emit(Op::IterStep {
                        dst: value,
                        iter,
                        next: next_fn,
                        done_pc: 0,
                    });
                    self.emit(Op::ArrayElem { arr, src: value });
                    let _ = self.jump(loop_pc);
                    let end_pc = self.here()?;
                    self.patch(done, end_pc)?;
                    if let Some(chain) = pending_hole_chain.take() {
                        // An already-exhausted iterator skips the rest loop;
                        // the pre-created array is empty, exactly as if the
                        // loop had run zero iterations.
                        self.patch(chain, end_pc)?;
                    }
                    // The rest loop always ends exhausted, so binding errors
                    // after it propagate without a close.
                    self.bind(rest, arr, dest)?;
                }
                Ok(())
            }
            Binding::Object { props, rest } => {
                // Object binding patterns coerce their source before any
                // property read — including the empty pattern, whose coercion
                // is its only observable effect (ECMA-262 §14.3.3).
                self.emit(Op::RequireCoercible { src });
                let mut excluded = Vec::new();
                for prop in props {
                    let key = self.compile_key(&prop.key)?;
                    // Exclusion tracks the evaluated key itself; computed keys
                    // exclude their runtime value exactly.
                    excluded.push(key);
                    // `SingleNameBinding` resolves the target reference before
                    // the property read, so a `with` scope observes the
                    // binding lookup ahead of the getter; the memoized base
                    // keeps that single resolution for the initialization
                    // (ECMA-262 §14.3.3.7 `KeyedBindingInitialization`).
                    // Restricted to `var`: a lexical binding is not yet
                    // initialized here, and its resolution cannot be
                    // intercepted by a `with` object anyway.
                    let memo = match (&prop.binding, dest) {
                        (Binding::Ident(name), Dest::Var) => {
                            let base = self.reg()?;
                            let name_id = self.name_id(name)?;
                            self.emit(Op::ResolveNameRef {
                                dst: base,
                                name: name_id,
                            });
                            Some((name_id, base))
                        }
                        _ => None,
                    };
                    let value = self.reg()?;
                    self.emit(Op::GetProp {
                        dst: value,
                        obj: src,
                        key,
                    });
                    let value = self.apply_default(
                        prop.default.as_ref(),
                        value,
                        Self::binding_hint(&prop.binding),
                    )?;
                    if let Some((name_id, base)) = memo {
                        self.emit(Op::SetNameRef {
                            name: name_id,
                            ref_obj: base,
                            src: value,
                        });
                    } else {
                        self.bind(&prop.binding, value, dest)?;
                    }
                }
                if let Some(rest) = rest {
                    let keys = self.reg()?;
                    self.emit(Op::Array { dst: keys });
                    for key in &excluded {
                        self.emit(Op::ArrayElem {
                            arr: keys,
                            src: *key,
                        });
                    }
                    let dst = self.reg()?;
                    self.emit(Op::RestObj { dst, src, keys });
                    self.bind(rest, dst, dest)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone)]
enum Place {
    /// `(name, memoized object base)` — the base register is produced by
    /// `ResolveNameRef` when the place is created, so a compound or logical
    /// assignment reads and writes through one resolution even when a getter
    /// or the right-hand side deletes the property (ECMA-262 §13.15.2).
    Name(String, u32),
    Prop {
        object: u32,
        key: u32,
        /// Converted-key register: `read_place` fills it with the memoized
        /// property key so the write shares one conversion (ECMA-262
        /// §6.2.5.4 — `[[ReferencedName]]` is converted once per reference).
        ck: u32,
    },
    Super {
        key: u32,
        ck: u32,
    },
}

fn dest_kind(kind: VarKind) -> Dest {
    match kind {
        VarKind::Var => Dest::Var,
        VarKind::Let => Dest::Let,
        // using bindings are immutable exactly as const bindings are
        // (ECMA-262 §14.3.3 — the disposal protocol never reassigns them).
        VarKind::Const | VarKind::Using | VarKind::AwaitUsing => Dest::Const,
    }
}

fn bin_code(op: BinOp) -> u8 {
    match op {
        BinOp::Add => BIN_ADD,
        BinOp::Sub => BIN_SUB,
        BinOp::Mul => BIN_MUL,
        BinOp::Div => BIN_DIV,
        BinOp::Rem => BIN_REM,
        BinOp::Pow => BIN_POW,
        BinOp::Shl => BIN_SHL,
        BinOp::Shr => BIN_SHR,
        BinOp::UShr => BIN_USHR,
        BinOp::BitAnd => BIN_BIT_AND,
        BinOp::BitOr => BIN_BIT_OR,
        BinOp::BitXor => BIN_BIT_XOR,
        BinOp::Eq => BIN_EQ,
        BinOp::Ne => BIN_NE,
        BinOp::Seq => BIN_SEQ,
        BinOp::Sne => BIN_SNE,
        BinOp::Lt => BIN_LT,
        BinOp::Lte => BIN_LTE,
        BinOp::Gt => BIN_GT,
        BinOp::Gte => BIN_GTE,
        BinOp::In => BIN_IN,
        BinOp::Instanceof => BIN_INSTANCEOF,
        BinOp::And => BIN_AND,
        BinOp::Or => BIN_OR,
        BinOp::Nullish => BIN_NULLISH,
    }
}

fn assign_bin(op: AssignOp) -> Result<u8, CompileError> {
    Ok(match op {
        AssignOp::Assign => return Err(err("plain assignment is not a binary operator")),
        AssignOp::LogicalAnd | AssignOp::LogicalOr | AssignOp::LogicalNullish => {
            return Err(err("logical assignment is not a binary operator"));
        }
        AssignOp::Add => BIN_ADD,
        AssignOp::Sub => BIN_SUB,
        AssignOp::Mul => BIN_MUL,
        AssignOp::Div => BIN_DIV,
        AssignOp::Rem => BIN_REM,
        AssignOp::Pow => BIN_POW,
        AssignOp::Shl => BIN_SHL,
        AssignOp::Shr => BIN_SHR,
        AssignOp::UShr => BIN_USHR,
        AssignOp::BitAnd => BIN_BIT_AND,
        AssignOp::BitOr => BIN_BIT_OR,
        AssignOp::BitXor => BIN_BIT_XOR,
    })
}

fn is_proto_init(key: &PropKey, shorthand: bool) -> bool {
    if shorthand {
        return false;
    }
    matches!(key, PropKey::Ident(name) | PropKey::String(name) if name == "__proto__")
}

fn is_constructor(key: &PropKey, kind: MethodKind, is_static: bool) -> bool {
    !is_static
        && kind == MethodKind::Method
        && matches!(key, PropKey::Ident(name) | PropKey::String(name) if name == "constructor")
}

fn is_arguments(binding: &Binding) -> bool {
    matches!(binding, Binding::Ident(name) if name == "arguments")
}

/// Splits an assignment-pattern element of the form `target = default` into
/// its parts. Any other expression is a bare target with no default.
fn split_assign_default(expr: &Expr) -> (&Expr, Option<&Expr>) {
    if let Expr::Assign { left, op, right } = peel(expr) {
        if *op == ae_js_syntax::AssignOp::Assign {
            return (left, Some(right));
        }
    }
    (expr, None)
}

/// Name-inference hint for expression targets: only plain identifiers carry
/// one (ECMA-262 §13.15.5.5 IsIdentifierRef).
fn expr_hint(expr: &Expr) -> Option<&str> {
    match peel(expr) {
        Expr::Ident(name) => Some(name.as_str()),
        _ => None,
    }
}

fn bound_names(binding: &Binding, out: &mut Vec<String>) {
    match binding {
        Binding::Ident(name) => out.push(name.clone()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                bound_names(&element.binding, out);
            }
            if let Some(rest) = rest {
                bound_names(rest, out);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                bound_names(&prop.binding, out);
            }
            if let Some(rest) = rest {
                bound_names(rest, out);
            }
        }
    }
}

fn reject_bare_lexical(stmt: &Stmt, strict: bool, loop_body: bool) -> Result<(), CompileError> {
    // ECMA-262 §14.6.1/§14.7.1.1: IsLabelledFunction is an early error in
    // every single-statement body position regardless of language mode —
    // the sloppy if-clause allowance covers only bare declarations, never
    // label-wrapped ones.
    let mut peeled = stmt;
    let mut labelled = false;
    while let Stmt::Label { body, .. } = peeled {
        labelled = true;
        peeled = body;
    }
    if labelled && matches!(peeled, Stmt::Function { .. }) {
        return Err(err(
            "labelled function declaration is not allowed in a single-statement context",
        ));
    }
    match stmt {
        Stmt::Var {
            kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
            ..
        }
        | Stmt::Class(_) => Err(err(
            "lexical declaration is not allowed in a single-statement context",
        )),
        // ECMA-262 §14.7/§14.6 vs §B.3.4: a function declaration is never a
        // valid loop body, but sloppy mode allows plain functions — never
        // generators or async functions — as if-statement clauses.
        Stmt::Function { func, .. } => {
            let legal_sloppy_if = !loop_body && !strict && !func.is_generator && !func.is_async;
            if legal_sloppy_if {
                Ok(())
            } else {
                Err(err(
                    "function declaration is not allowed in a single-statement context",
                ))
            }
        }
        _ => Ok(()),
    }
}

/// True when entering `body` as a block must create a declarative environment
/// because it introduces a binding there (ECMA-262 §14.2.3
/// `BlockDeclarationInstantiation`): a `let`/`const`/`using`/`class`, or a
/// block-level function declaration in either mode.
///
/// The answer is a conservative superset: a `false` result guarantees that
/// `BlockDeclarationInstantiation` would introduce no binding, so the block's
/// environment would stay empty and unobservable.
fn block_declares_lexicals(body: &[Stmt]) -> bool {
    let mut names = Vec::new();
    for stmt in body {
        if matches!(stmt, Stmt::Function { .. }) {
            return true;
        }
        lexical_names(stmt, false, &mut names);
        if !names.is_empty() {
            return true;
        }
    }
    false
}

fn lexical_names(stmt: &Stmt, strict: bool, out: &mut Vec<(String, bool)>) {
    match stmt {
        Stmt::Var {
            kind: kind @ (VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing),
            decls,
        } => {
            // `const` bindings are immutable for the binding's whole lifetime,
            // including the dead zone — hoisting must preserve the kind or the
            // immutability is lost (ECMA-262 §14.3.1, §9.1.1.1). using
            // bindings share that immutability exactly (§14.3.3).
            let immutable = matches!(kind, VarKind::Const | VarKind::Using | VarKind::AwaitUsing);
            for decl in decls {
                let mut names = Vec::new();
                bound_names(&decl.binding, &mut names);
                out.extend(names.into_iter().map(|name| (name, immutable)));
            }
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                out.push((name.clone(), false));
            }
        }
        Stmt::Function {
            func,
            annex_b: true,
        } if strict || func.is_generator || func.is_async => {
            if let Some(name) = &func.name {
                out.push((name.clone(), false));
            }
        }
        Stmt::Module(item) => lexical_module_item(item, strict, out),
        _ => {}
    }
}

fn module_contains_new_target(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_new_target)
}

fn stmt_new_target(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Function { .. } => false,
        Stmt::Class(_) => false,
        Stmt::Expr(expr) | Stmt::Throw(expr) | Stmt::Return(Some(expr)) => expr_new_target(expr),
        Stmt::Var { decls, .. } => decls
            .iter()
            .any(|decl| decl.init.as_ref().is_some_and(expr_new_target)),
        Stmt::Block(body) => body.iter().any(stmt_new_target),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_new_target(test)
                || stmt_new_target(consequent)
                || alternate.as_deref().is_some_and(stmt_new_target)
        }
        Stmt::While { test, body } | Stmt::Do { body, test } => {
            expr_new_target(test) || stmt_new_target(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            init.as_ref().is_some_and(|item| match item {
                ForInit::Expr(expr) => expr_new_target(expr),
                ForInit::Decl { decls, .. } => decls
                    .iter()
                    .any(|decl| decl.init.as_ref().is_some_and(expr_new_target)),
            }) || test.as_ref().is_some_and(expr_new_target)
                || update.as_ref().is_some_and(expr_new_target)
                || stmt_new_target(body)
        }
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => {
            (match left {
                ForLeft::Expr(expr) => expr_new_target(expr),
                ForLeft::Decl { .. } => false,
            }) || expr_new_target(right)
                || stmt_new_target(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_new_target)
                || handler
                    .as_ref()
                    .is_some_and(|catch| catch.body.iter().any(stmt_new_target))
                || finalizer
                    .as_ref()
                    .is_some_and(|body| body.iter().any(stmt_new_target))
        }
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_new_target(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_new_target)
                        || case.body.iter().any(stmt_new_target)
                })
        }
        Stmt::Label { body, .. } | Stmt::With { body, .. } => stmt_new_target(body),
        Stmt::Module(item) => match item {
            ModuleItem::ExportDecl(stmt) => stmt_new_target(stmt),
            ModuleItem::ExportDefault { decl, expr } => {
                decl.as_deref().is_some_and(stmt_new_target)
                    || expr.as_ref().is_some_and(expr_new_target)
            }
            _ => false,
        },
        _ => false,
    }
}

fn expr_new_target(expr: &Expr) -> bool {
    match expr {
        Expr::NewTarget => true,
        Expr::ImportMeta => false,
        Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) => false,
        Expr::Paren(inner)
        | Expr::Unary {
            argument: inner, ..
        }
        | Expr::Spread(inner) => expr_new_target(inner),
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_new_target(left) || expr_new_target(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => expr_new_target(test) || expr_new_target(consequent) || expr_new_target(alternate),
        _ => false,
    }
}

fn hoistable_func(stmt: &Stmt) -> Option<&Func> {
    match stmt {
        Stmt::Function { func, .. } => Some(func),
        Stmt::Module(ModuleItem::ExportDecl(inner)) => hoistable_func(inner),
        Stmt::Module(ModuleItem::ExportDefault {
            decl: Some(inner), ..
        }) => hoistable_func(inner),
        _ => None,
    }
}

fn check_module(stmts: &[Stmt]) -> Result<(), CompileError> {
    let mut lexical = Vec::new();
    let mut vars = Vec::new();
    let mut exports = Vec::new();
    let mut local_exports = Vec::new();
    for stmt in stmts {
        module_names(
            stmt,
            &mut lexical,
            &mut vars,
            &mut exports,
            &mut local_exports,
        )?;
    }
    for local in &local_exports {
        if !lexical.iter().any(|found| found == local) && !vars.iter().any(|found| found == local) {
            return Err(err(format!("export '{local}' is not declared")));
        }
    }
    let mut seen = Vec::new();
    for name in &lexical {
        if seen.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
        seen.push(name.clone());
    }
    for name in &vars {
        if lexical.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
    }
    let mut seen_exports = Vec::new();
    for name in &exports {
        if seen_exports.iter().any(|found| found == name) {
            return Err(err(format!("duplicate export '{name}'")));
        }
        seen_exports.push(name.clone());
    }
    Ok(())
}

fn module_names(
    stmt: &Stmt,
    lexical: &mut Vec<String>,
    vars: &mut Vec<String>,
    exports: &mut Vec<String>,
    local_exports: &mut Vec<String>,
) -> Result<(), CompileError> {
    match stmt {
        Stmt::Module(ModuleItem::Import {
            default_bind,
            names,
            namespace,
            ..
        }) => {
            if let Some(name) = default_bind {
                lexical.push(name.clone());
            }
            for (_, local) in names {
                lexical.push(local.clone());
            }
            if let Some(name) = namespace {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportDecl(inner)) => {
            export_decl_names(inner, lexical, vars, exports)
        }
        Stmt::Module(ModuleItem::ExportNames { names, from, .. }) => {
            for (local, exported) in names {
                exports.push(exported.clone());
                if from.is_none() {
                    local_exports.push(local.clone());
                }
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportAll { namespace, .. }) => {
            if let Some(name) = namespace {
                exports.push(name.clone());
            }
            Ok(())
        }
        Stmt::Module(ModuleItem::ExportDefault { decl, .. }) => {
            exports.push("default".to_owned());
            if let Some(inner) = decl {
                if let Some(func) = hoistable_func(inner)
                    && let Some(name) = &func.name
                {
                    lexical.push(name.clone());
                    if name != "*default*" {
                        lexical.push("*default*".to_owned());
                    }
                } else if let Stmt::Class(class) = inner.as_ref() {
                    lexical.push("*default*".to_owned());
                    if let Some(name) = &class.name {
                        lexical.push(name.clone());
                    }
                }
            } else {
                lexical.push("*default*".to_owned());
            }
            Ok(())
        }
        Stmt::Function { func, .. } => {
            if let Some(name) = &func.name {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                lexical.push(name.clone());
            }
            Ok(())
        }
        Stmt::Var { kind, decls } => {
            let dest = if matches!(kind, VarKind::Var) {
                &mut *vars
            } else {
                &mut *lexical
            };
            for decl in decls {
                bound_names(&decl.binding, dest);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn export_decl_names(
    stmt: &Stmt,
    lexical: &mut Vec<String>,
    vars: &mut Vec<String>,
    exports: &mut Vec<String>,
) -> Result<(), CompileError> {
    let mut names = Vec::new();
    match stmt {
        Stmt::Function { func, .. } => {
            if let Some(name) = &func.name {
                names.push(name.clone());
                lexical.push(name.clone());
            }
        }
        Stmt::Class(class) => {
            if let Some(name) = &class.name {
                names.push(name.clone());
                lexical.push(name.clone());
            }
        }
        Stmt::Var { kind, decls } => {
            for decl in decls {
                bound_names(&decl.binding, &mut names);
            }
            if matches!(kind, VarKind::Var) {
                vars.extend(names.iter().cloned());
            } else {
                lexical.extend(names.iter().cloned());
            }
        }
        _ => return Err(err("export expects a declaration")),
    }
    exports.extend(names);
    Ok(())
}

fn lexical_module_item(item: &ModuleItem, strict: bool, out: &mut Vec<(String, bool)>) {
    match item {
        ModuleItem::Import {
            default_bind,
            names,
            namespace,
            ..
        } => {
            if let Some(name) = default_bind {
                out.push((name.clone(), true));
            }
            for (_, local) in names {
                out.push((local.clone(), true));
            }
            if let Some(name) = namespace {
                out.push((name.clone(), true));
            }
        }
        ModuleItem::ExportDecl(stmt) => lexical_names(stmt, strict, out),
        ModuleItem::ExportNames { .. } | ModuleItem::ExportAll { .. } => {}
        ModuleItem::ExportDefault { decl, .. } => {
            let anon_fn = matches!(
                decl.as_deref(),
                Some(Stmt::Function { func, .. }) if func.name.as_deref() == Some("*default*")
            );
            if !anon_fn {
                out.push(("*default*".to_owned(), true));
            }
            if let Some(stmt) = decl {
                lexical_names(stmt, strict, out);
            }
        }
    }
}

/// Var collection with the annex-B suppression list (ECMA-262 §B.3.2): a
/// sloppy block or statement-position function only var-hoists when no
/// intervening block, loop, or switch scope lexically declares its name —
/// the suppressed names never reach the variable environment at all. Genuine
/// `var` declarations hoist regardless; the suppression applies only to the
/// function hoists. Catch parameters do not suppress — their interleaving is
/// the separate §B.3.4 mechanism.
/// `VarDeclaredNames` of an eval script body (ECMA-262 §8.2.8): the names
/// EvalDeclarationInstantiation hoists into the variable environment, or
/// rejects when an intervening declarative environment already binds them
/// (§19.2.1.4 step 3.b).
pub fn eval_var_declared_names(body: &[Stmt], strict: bool) -> Vec<String> {
    collect_scope_var_names(body, strict)
}

/// Collect the `var`-declared names a function or script scope instantiates:
/// the same blocked-by-lexical collection compile_scope performs, shared so
/// the parameter-copy pass declares exactly the set the body will.
fn collect_scope_var_names(stmts: &[Stmt], strict: bool) -> Vec<String> {
    // The scope's own lexical declarations intervene between nested block
    // functions and the variable environment exactly as they do in block
    // validation — their suppression belongs in collection.
    let mut own_lexicals = Vec::new();
    for stmt in stmts {
        lexical_names(stmt, strict, &mut own_lexicals);
    }
    let own_names: Vec<String> = own_lexicals.into_iter().map(|(name, _)| name).collect();
    let mut vars = Vec::new();
    collect_vars_blocked(stmts, &mut vars, strict, &own_names);
    vars
}

/// The statements of every clause: a `CaseBlock` is one scope (ECMA-262 §14.12.4).
fn case_statements(cases: &[SwitchCase]) -> Vec<&Stmt> {
    cases.iter().flat_map(|case| &case.body).collect()
}

fn collect_vars_blocked(
    stmts: &[impl Borrow<Stmt>],
    out: &mut Vec<String>,
    strict: bool,
    blocked: &[String],
) {
    for stmt in stmts {
        collect_vars_stmt(stmt.borrow(), out, strict, false, blocked);
    }
}

/// The lexical names a nested scope introduces for suppression purposes.
fn scope_lexicals(stmts: &[impl Borrow<Stmt>], strict: bool) -> Vec<String> {
    let mut pairs = Vec::new();
    for stmt in stmts {
        lexical_names(stmt.borrow(), strict, &mut pairs);
    }
    pairs.into_iter().map(|(name, _)| name).collect()
}

fn push_fn_var(
    func: &Func,
    annex_b: bool,
    strict: bool,
    in_statement: bool,
    out: &mut Vec<String>,
) {
    // Direct source-element functions are vars in both modes (ECMA-262 §14.1.1).
    // Annex B.3.3 hoists sloppy block functions and statement-position functions as vars —
    // but only plain functions: generators and async functions are block-scoped lexicals
    // in every mode (ECMA-262 §B.3.3 restricts the legacy hoist to non-generator functions).
    // Strict block functions are lexicals, handled by `lexical_names`, not here.
    let hoist = if annex_b || in_statement {
        !strict && !func.is_generator && !func.is_async
    } else {
        true
    };
    if hoist {
        if let Some(name) = &func.name {
            out.push(name.clone());
        }
    }
}

fn collect_vars_stmt(
    stmt: &Stmt,
    out: &mut Vec<String>,
    strict: bool,
    in_statement: bool,
    blocked: &[String],
) {
    match stmt {
        Stmt::Var {
            kind: VarKind::Var,
            decls,
        } => {
            for decl in decls {
                bound_names(&decl.binding, out);
            }
        }
        Stmt::Function { func, annex_b } => {
            let suppressed = func
                .name
                .as_ref()
                .is_some_and(|name| blocked.iter().any(|found| found == name));
            if !suppressed {
                push_fn_var(func, *annex_b, strict, in_statement, out);
            }
        }
        Stmt::Block(body) => {
            let mut inner = blocked.to_vec();
            inner.extend(scope_lexicals(body, strict));
            collect_vars_blocked(body, out, strict, &inner);
        }
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            collect_vars_stmt(consequent, out, strict, true, blocked);
            if let Some(alt) = alternate {
                collect_vars_stmt(alt, out, strict, true, blocked);
            }
        }
        Stmt::While { body, .. }
        | Stmt::Do { body, .. }
        | Stmt::Label { body, .. }
        | Stmt::With { body, .. } => {
            collect_vars_stmt(body, out, strict, true, blocked);
        }
        Stmt::For { init, body, .. } => {
            let mut inner = blocked.to_vec();
            if let Some(ForInit::Decl { kind, decls }) = init {
                if matches!(kind, VarKind::Var) {
                    for decl in decls {
                        bound_names(&decl.binding, out);
                    }
                } else {
                    // Loop-header lexicals suppress annex-B hoists anywhere in
                    // the body exactly as a wrapping block's lexicals would.
                    for decl in decls {
                        let mut names = Vec::new();
                        bound_names(&decl.binding, &mut names);
                        inner.extend(names);
                    }
                }
            }
            collect_vars_stmt(body, out, strict, true, &inner);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            let mut inner = blocked.to_vec();
            if let ForLeft::Decl { kind, binding, .. } = left {
                if matches!(kind, VarKind::Var) {
                    bound_names(binding, out);
                } else {
                    let mut names = Vec::new();
                    bound_names(binding, &mut names);
                    inner.extend(names);
                }
            }
            collect_vars_stmt(body, out, strict, true, &inner);
        }
        Stmt::Switch { cases, .. } => {
            // The switch body is one shared block scope across every case:
            // its lexicals suppress hoists in all cases alike.
            let mut inner = blocked.to_vec();
            inner.extend(scope_lexicals(&case_statements(cases), strict));
            for case in cases {
                collect_vars_blocked(&case.body, out, strict, &inner);
            }
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            let mut try_inner = blocked.to_vec();
            try_inner.extend(scope_lexicals(block, strict));
            collect_vars_blocked(block, out, strict, &try_inner);
            if let Some(catch) = handler {
                let mut catch_inner = blocked.to_vec();
                catch_inner.extend(scope_lexicals(&catch.body, strict));
                // A destructuring catch parameter suppresses the annex-B hoist
                // for the names it binds — unlike a simple parameter, which
                // keeps the var binding for the §B.3.4 copy semantics.
                if let Some(param) = &catch.param {
                    if !matches!(param, ae_js_syntax::Binding::Ident(_)) {
                        let mut names = Vec::new();
                        bound_names(param, &mut names);
                        catch_inner.extend(names);
                    }
                }
                collect_vars_blocked(&catch.body, out, strict, &catch_inner);
            }
            if let Some(fin) = finalizer {
                let mut fin_inner = blocked.to_vec();
                fin_inner.extend(scope_lexicals(fin, strict));
                collect_vars_blocked(fin, out, strict, &fin_inner);
            }
        }
        Stmt::Module(ModuleItem::ExportDecl(stmt)) => {
            collect_vars_stmt(stmt, out, strict, in_statement, blocked);
        }
        Stmt::Module(ModuleItem::ExportDefault {
            decl: Some(stmt), ..
        }) => {
            collect_vars_stmt(stmt, out, strict, in_statement, blocked);
        }
        _ => {}
    }
}

fn check_scope(
    stmts: &[impl Borrow<Stmt>],
    extra: &[String],
    strict: bool,
) -> Result<(), CompileError> {
    // Names inherited from the enclosing parameter or catch binding are not
    // LexicallyDeclaredNames of this scope: annex-B sloppy block functions —
    // which are not lexical declarations at all — may share their names
    // (ECMA-262 §B.3.2 lifts the collision rule that strict mode applies).
    let inherited: Vec<String> = extra.to_vec();
    let mut lexicals: Vec<(String, bool)> =
        extra.iter().map(|name| (name.clone(), false)).collect();
    for stmt in stmts {
        lexical_names(stmt.borrow(), strict, &mut lexicals);
    }
    // Annex-B collision rules (ECMA-262 §B.3.2/§B.3.3): plain sloppy block
    // functions are var-hoisted rather than lexical, but a collision between
    // one of them and a true lexical declaration of the same name — including
    // generator and async function declarations, which are lexical in every
    // mode — is still an early error. Plain-function/plain-function duplicate
    // pairs remain legal in sloppy mode.
    let mut plain_fns = Vec::new();
    for stmt in stmts {
        if let Stmt::Function {
            func,
            annex_b: true,
        } = stmt.borrow()
        {
            if !strict && !func.is_generator && !func.is_async {
                if let Some(name) = &func.name {
                    plain_fns.push(name.clone());
                }
            }
        }
    }
    let mut dup: Vec<&str> = Vec::new();
    for (name, _) in &lexicals {
        if dup.iter().any(|found| *found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
        dup.push(name.as_str());
    }
    for (name, _) in &lexicals {
        if inherited.iter().any(|outer| outer == name) {
            continue;
        }
        if plain_fns.iter().any(|found| found == name) {
            return Err(err(format!(
                "identifier '{name}' has already been declared"
            )));
        }
    }
    // Plain block functions colliding with one another stay legal in sloppy
    // mode, but a plain function duplicated against a generator or async
    // function errors through the lexical path above — generators and async
    // functions are lexicals in every mode.
    let mut vars = Vec::new();
    // This scope's own lexicals intervene between nested block functions and
    // the variable environment, so their hoists are suppressed rather than
    // colliding (ECMA-262 §B.3.2) — seed the collection with them.
    let own_lexical_names: Vec<String> = lexicals.iter().map(|(name, _)| name.clone()).collect();
    collect_vars_blocked(stmts, &mut vars, strict, &own_lexical_names);
    for (name, _) in &lexicals {
        if vars.iter().any(|found| found == name) {
            // The sloppy plain-function hoist puts the same name in both
            // lists legitimately; every other lexical/var overlap is an error.
            let self_hoist = plain_fns.iter().any(|found| found == name);
            // A var-hoisted name never errors against an inherited binding
            // in either mode: catch parameters live in their own scope while
            // the var belongs to the variable environment, and function
            // parameters share that environment outright — the collision
            // rule applies only to true lexical declarations of the same
            // scope (ECMA-262 §14.15.1 static semantics with §B.3.5).
            let inherited_var = inherited.iter().any(|outer| outer == name);
            if !self_hoist && !inherited_var {
                return Err(err(format!(
                    "identifier '{name}' has already been declared"
                )));
            }
        }
    }
    for stmt in stmts {
        check_nested(stmt.borrow(), strict)?;
    }
    Ok(())
}

fn check_nested(stmt: &Stmt, strict: bool) -> Result<(), CompileError> {
    if stack::exhausted() {
        return Err(err(stack::EXHAUSTED_MESSAGE));
    }
    match stmt {
        Stmt::Block(body) => check_scope(body, &[], strict),
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            check_nested(consequent, strict)?;
            if let Some(alt) = alternate {
                check_nested(alt, strict)?;
            }
            Ok(())
        }
        Stmt::While { body, .. }
        | Stmt::Do { body, .. }
        | Stmt::Label { body, .. }
        | Stmt::With { body, .. } => check_nested(body, strict),
        Stmt::For { body, .. } | Stmt::ForIn { body, .. } | Stmt::ForOf { body, .. } => {
            check_nested(body, strict)
        }
        Stmt::Switch { cases, .. } => check_scope(&case_statements(cases), &[], strict),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            check_scope(block, &[], strict)?;
            if let Some(catch) = handler {
                let mut extra = Vec::new();
                if let Some(param) = &catch.param {
                    bound_names(param, &mut extra);
                }
                // ECMA-262 §14.15.1: a catch parameter that is also a
                // LexicallyDeclaredName of the catch block is a SyntaxError.
                // That includes a function declaration directly in the block;
                // Annex B does not relax this case.
                for stmt in &catch.body {
                    if let Stmt::Function { func, .. } = stmt
                        && let Some(name) = &func.name
                        && extra.iter().any(|found| found == name)
                    {
                        return Err(err(format!(
                            "identifier '{name}' has already been declared"
                        )));
                    }
                }
                check_scope(&catch.body, &extra, strict)?;
            }
            if let Some(fin) = finalizer {
                check_scope(fin, &[], strict)?;
            }
            Ok(())
        }
        _ => Ok(()),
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

/// `ContainsArguments` (ECMA-262 §15.7.1 static semantics): class field
/// initializers and computed field names may not reference `arguments`.
/// The scan descends into arrows — they have no arguments object of their
/// own — but stops at non-arrow function boundaries, where `arguments`
/// binds to the function's own object.
fn expr_contains_arguments(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(name) => name == "arguments",
        Expr::PrivateName(_)
        | Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. } => false,
        Expr::Array { elements, .. } => elements.iter().flatten().any(expr_contains_arguments),
        Expr::Object { props, .. } => props.iter().any(|prop| match prop {
            ObjProp::Value { key, value, .. } => {
                key_contains_arguments(key) || expr_contains_arguments(value)
            }
            ObjProp::Method { key, .. } => key_contains_arguments(key),
            ObjProp::Spread(inner) => expr_contains_arguments(inner),
        }),
        Expr::Paren(inner) | Expr::Await(inner) | Expr::Spread(inner) => {
            expr_contains_arguments(inner)
        }
        Expr::ImportCall {
            specifier, options, ..
        } => {
            expr_contains_arguments(specifier)
                || options.as_deref().is_some_and(expr_contains_arguments)
        }
        // Non-arrow functions create their own `arguments` binding.
        Expr::Function(_) => false,
        Expr::Class(class) => class_contains_arguments(class),
        Expr::Arrow(func) => func_contains_arguments(func),
        Expr::Yield { value, .. } => value.as_deref().is_some_and(expr_contains_arguments),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            expr_contains_arguments(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            expr_contains_arguments(left) || expr_contains_arguments(right)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => {
            expr_contains_arguments(test)
                || expr_contains_arguments(consequent)
                || expr_contains_arguments(alternate)
        }
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => {
            expr_contains_arguments(callee)
                || arguments.iter().any(|arg| {
                    let inner = match arg {
                        ae_js_syntax::Arg::Expr(inner) | ae_js_syntax::Arg::Spread(inner) => inner,
                    };
                    expr_contains_arguments(inner)
                })
        }
        Expr::Member {
            object,
            property,
            computed,
            ..
        } => expr_contains_arguments(object) || (*computed && expr_contains_arguments(property)),
        Expr::Sequence(items) => items.iter().any(expr_contains_arguments),
        Expr::Template(parts) => parts.iter().any(|part| match part {
            ae_js_syntax::TemplatePart::Text { .. } => false,
            ae_js_syntax::TemplatePart::Expr(inner) => expr_contains_arguments(inner),
        }),
        Expr::TaggedTemplate { tag, parts } => {
            expr_contains_arguments(tag)
                || parts.iter().any(|part| match part {
                    ae_js_syntax::TemplatePart::Text { .. } => false,
                    ae_js_syntax::TemplatePart::Expr(inner) => expr_contains_arguments(inner),
                })
        }
    }
}

fn key_contains_arguments(key: &PropKey) -> bool {
    match key {
        PropKey::Computed(expr) => expr_contains_arguments(expr),
        _ => false,
    }
}

fn func_contains_arguments(func: &Func) -> bool {
    let params = func
        .params
        .iter()
        .any(|param| param.default.as_ref().is_some_and(expr_contains_arguments));
    if params {
        return true;
    }
    if let Some(expression) = &func.expression {
        return expr_contains_arguments(expression);
    }
    func.body.iter().any(stmt_contains_arguments)
}

fn class_contains_arguments(class: &Class) -> bool {
    if let Some(super_class) = &class.super_class {
        if expr_contains_arguments(super_class) {
            return true;
        }
    }
    class.elements.iter().any(|element| match element {
        ClassElement::Method { key, .. } => key_contains_arguments(key),
        ClassElement::Field { key, init, .. } => {
            key_contains_arguments(key) || init.as_ref().is_some_and(expr_contains_arguments)
        }
        ClassElement::StaticBlock { body } => body.iter().any(stmt_contains_arguments),
    })
}

fn binding_contains_arguments(binding: &Binding) -> bool {
    match binding {
        Binding::Ident(_) => false,
        Binding::Array { elements, rest } => {
            elements.iter().flatten().any(|element| {
                element
                    .default
                    .as_ref()
                    .is_some_and(expr_contains_arguments)
                    || binding_contains_arguments(&element.binding)
            }) || rest.as_deref().is_some_and(binding_contains_arguments)
        }
        Binding::Object { props, rest } => {
            props.iter().any(|prop| {
                prop.default.as_ref().is_some_and(expr_contains_arguments)
                    || binding_contains_arguments(&prop.binding)
                    || key_contains_arguments(&prop.key)
            }) || rest.as_deref().is_some_and(binding_contains_arguments)
        }
    }
}

/// Scans eval-parsed statement lists for lexically-visible `arguments`
/// references, honoring the ordinary-function boundary (ECMA-262 §15.7.1).
#[must_use]
pub fn script_contains_arguments(body: &[Stmt]) -> bool {
    body.iter().any(stmt_contains_arguments)
}

fn stmt_contains_arguments(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Empty | Stmt::Continue(_) | Stmt::Break(_) | Stmt::Debugger => false,
        Stmt::Block(body) => body.iter().any(stmt_contains_arguments),
        Stmt::Expr(expr) | Stmt::Throw(expr) => expr_contains_arguments(expr),
        Stmt::Return(expr) => expr.as_ref().is_some_and(expr_contains_arguments),
        Stmt::Var { decls, .. } => decls.iter().any(|decl| {
            decl.init.as_ref().is_some_and(expr_contains_arguments)
                || binding_contains_arguments(&decl.binding)
        }),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => {
            expr_contains_arguments(test)
                || stmt_contains_arguments(consequent)
                || alternate.as_deref().is_some_and(stmt_contains_arguments)
        }
        Stmt::While { test, body } | Stmt::Do { test, body } => {
            expr_contains_arguments(test) || stmt_contains_arguments(body)
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            test.as_ref().is_some_and(expr_contains_arguments)
                || update.as_ref().is_some_and(expr_contains_arguments)
                || stmt_contains_arguments(body)
                || match init {
                    Some(ForInit::Expr(expr)) => expr_contains_arguments(expr),
                    Some(ForInit::Decl { decls, .. }) => decls.iter().any(|decl| {
                        decl.init.as_ref().is_some_and(expr_contains_arguments)
                            || binding_contains_arguments(&decl.binding)
                    }),
                    None => false,
                }
        }
        Stmt::ForIn { right, body, .. } | Stmt::ForOf { right, body, .. } => {
            expr_contains_arguments(right) || stmt_contains_arguments(body)
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            block.iter().any(stmt_contains_arguments)
                || handler
                    .as_ref()
                    .is_some_and(|catch| catch.body.iter().any(stmt_contains_arguments))
                || finalizer
                    .as_ref()
                    .is_some_and(|finally| finally.iter().any(stmt_contains_arguments))
        }
        // Function declarations create their own `arguments` binding.
        Stmt::Function { .. } => false,
        Stmt::Class(class) => class_contains_arguments(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => {
            expr_contains_arguments(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_contains_arguments)
                        || case.body.iter().any(stmt_contains_arguments)
                })
        }
        Stmt::Label { body, .. } => stmt_contains_arguments(body),
        Stmt::With { object, body } => {
            expr_contains_arguments(object) || stmt_contains_arguments(body)
        }
        Stmt::Module(item) => module_contains_arguments(item),
    }
}

fn module_contains_arguments(item: &ModuleItem) -> bool {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => false,
        ModuleItem::ExportDecl(stmt) => stmt_contains_arguments(stmt),
        ModuleItem::ExportDefault { decl, expr } => {
            decl.as_deref().is_some_and(stmt_contains_arguments)
                || expr.as_ref().is_some_and(expr_contains_arguments)
        }
    }
}

/// Names bound anywhere inside a parameter pattern — the pre-declaration
/// pass for non-simple parameter environments (ECMA-262 §9.2.12).
fn param_binding_names(binding: &Binding, out: &mut Vec<String>) {
    match binding {
        Binding::Ident(name) => out.push(name.clone()),
        Binding::Array { elements, rest } => {
            for element in elements.iter().flatten() {
                param_binding_names(&element.binding, out);
            }
            if let Some(rest) = rest {
                param_binding_names(rest, out);
            }
        }
        Binding::Object { props, rest } => {
            for prop in props {
                param_binding_names(&prop.binding, out);
            }
            if let Some(rest) = rest {
                param_binding_names(rest, out);
            }
        }
    }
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
