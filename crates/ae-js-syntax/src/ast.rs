//! ECMAScript script AST produced by the streaming parser.
//!
//! Spec: ECMA-262 §13 (statements), §14 (functions), §15 (classes), Annex B.

use std::sync::Arc;

/// `[[SourceText]]` of a function or class (ECMA-262 §20.2.3.5).
///
/// Shared by the syntax tree, the compiled function, and every closure made
/// from it, because a bundle's outer functions can span most of the script.
/// The handle is one word wide: every engine object has room for one, and only
/// functions use it.
pub type SourceText = Arc<String>;

/// How a numeric literal was spelled. Strict mode rejects the legacy forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericLegacy {
    /// Modern decimal, hex, binary, octal, or floating literal.
    None,
    /// Annex B legacy octal integer (`0` followed only by `0`–`7`).
    Octal,
    /// Annex B `NonOctalDecimalIntegerLiteral` (`08`, `09`).
    NonOctalDecimal,
}

/// `var` / `let` / `const`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    /// Function-scoped `var` (global object at script top level).
    Var,
    /// Block-scoped `let`.
    Let,
    /// Block-scoped `const`.
    Const,
    /// Block-scoped `using` — explicit resource management, disposed at
    /// scope exit (ECMA-262 §14.3.3).
    Using,
    /// Block-scoped `await using` — asynchronously disposed at scope exit.
    AwaitUsing,
}

/// Binding pattern. Destructuring covers identifiers, arrays, objects, rest, and defaults.
#[derive(Debug, Clone, PartialEq)]
pub enum Binding {
    /// Simple name.
    Ident(String),
    /// `[a, , b = 1, ...rest]`
    Array {
        /// Elements. `None` is a hole.
        elements: Vec<Option<BindingElement>>,
        /// Rest binding, if present.
        rest: Option<Box<Binding>>,
    },
    /// `{a, b: c = 1, ...rest}`
    Object {
        /// Named properties.
        props: Vec<BindingProp>,
        /// Rest binding, if present.
        rest: Option<Box<Binding>>,
    },
}

/// One destructuring element with an optional default.
#[derive(Debug, Clone, PartialEq)]
pub struct BindingElement {
    /// Nested pattern.
    pub binding: Binding,
    /// Initializer used when the value is `undefined`.
    pub default: Option<Expr>,
}

/// One object-pattern property.
#[derive(Debug, Clone, PartialEq)]
pub struct BindingProp {
    /// Property name.
    pub key: PropKey,
    /// Binding to initialize.
    pub binding: Binding,
    /// Initializer used when the value is `undefined`.
    pub default: Option<Expr>,
}

/// Property name in an object literal, class, or pattern.
#[derive(Debug, Clone, PartialEq)]
pub enum PropKey {
    /// Identifier name.
    Ident(String),
    /// `#name` — a private element name, lexically scoped to the class body
    /// (ECMA-262 §15.7.1).
    Private(String),
    /// String literal name.
    String(String),
    /// Numeric literal name.
    Number(f64),
    /// Computed name.
    Computed(Expr),
}

/// Method kind for object and class methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    /// Ordinary method or constructor.
    Method,
    /// Getter.
    Getter,
    /// Setter.
    Setter,
}

/// Function or arrow.
#[derive(Debug, Clone, PartialEq)]
pub struct Func {
    /// Binding name. Absent for anonymous expressions and arrows.
    pub name: Option<String>,
    /// Formal parameters, not including rest.
    pub params: Vec<BindingElement>,
    /// Rest parameter.
    pub rest: Option<Box<Binding>>,
    /// Body statements. Empty when `expression` is set.
    pub body: Vec<Stmt>,
    /// Expression body of an arrow.
    pub expression: Option<Box<Expr>>,
    /// `true` for `=>` functions.
    pub arrow: bool,
    /// `true` for an `async` function, method, or arrow.
    pub is_async: bool,
    /// `true` for a generator function or method (`function*`, `*method`).
    pub is_generator: bool,
    /// Inherited strictness or a `"use strict"` prologue.
    pub strict: bool,
    /// The identifier `arguments` or `eval` occurs somewhere in the parameters
    /// or body, nested functions and property names included. When it does
    /// not, neither a reference nor a direct eval can reach the function's
    /// arguments object, so creating it is unobservable (ECMA-262 §10.2.11
    /// steps 15–22). May also be `true` when the token right after the function
    /// is one of the two, and always is for arrows, which have no such object of
    /// their own; both only cost the allocation.
    pub mentions_arguments: bool,
    /// Exact source text of the production that created this function
    /// (`FunctionDeclaration`, `MethodDefinition`, `ArrowFunction`, ...),
    /// byte-for-byte and with line terminators unnormalised. This is the
    /// `[[SourceText]]` that `Function.prototype.toString` returns for a
    /// user-defined function (ECMA-262 §20.2.3.5). `None` for functions the
    /// engine synthesizes without source text (the `Function` constructor
    /// and eval's parameter/body split), which fall back to the
    /// NativeFunction form.
    pub source: Option<SourceText>,
}

/// Class declaration or expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    /// Binding name.
    pub name: Option<String>,
    /// `extends` expression.
    pub super_class: Option<Box<Expr>>,
    /// Class decorator expressions in source order (`@a @b class C {}`).
    /// Empty without decorators (proposal-decorators `ClassDeclaration`).
    pub decorators: Vec<Expr>,
    /// Methods and fields in source order.
    pub elements: Vec<ClassElement>,
    /// Exact source text of the `ClassDeclaration` / `ClassExpression`,
    /// decorators included. A class constructor's `[[SourceText]]` is the
    /// class itself, not its `constructor` method (ECMA-262 §20.2.3.5).
    pub source: Option<SourceText>,
}

/// One class element.
#[derive(Debug, Clone, PartialEq)]
pub enum ClassElement {
    /// Constructor, method, getter, or setter.
    Method {
        /// Name.
        key: PropKey,
        /// Function value.
        func: Func,
        /// Method kind.
        kind: MethodKind,
        /// `static` method.
        is_static: bool,
        /// Decorator expressions in source order.
        decorators: Vec<Expr>,
    },
    /// Public instance or static field, or an auto-accessor (`accessor x`).
    Field {
        /// Name.
        key: PropKey,
        /// Initializer.
        init: Option<Expr>,
        /// `static` field.
        is_static: bool,
        /// Decorator expressions in source order.
        decorators: Vec<Expr>,
        /// `accessor` field: a getter/setter pair over a private slot
        /// (proposal-decorators `FieldDefinition` `accessor` prefix).
        auto: bool,
    },
    /// Class static initialization block (ECMA-262 §15.7.14).
    StaticBlock {
        /// Block body.
        body: Vec<Stmt>,
    },
}

/// Variable declarator.
#[derive(Debug, Clone, PartialEq)]
pub struct VarDecl {
    /// Binding pattern.
    pub binding: Binding,
    /// Initializer.
    pub init: Option<Expr>,
}

/// `for` loop initializer.
#[derive(Debug, Clone, PartialEq)]
pub enum ForInit {
    /// `var` / `let` / `const` declarations.
    Decl {
        /// Declaration kind.
        kind: VarKind,
        /// Declarators.
        decls: Vec<VarDecl>,
    },
    /// Expression initializer.
    Expr(Expr),
}

/// Left-hand side of `for-in` / `for-of`.
#[derive(Debug, Clone, PartialEq)]
pub enum ForLeft {
    /// Declaration of one binding.
    Decl {
        /// Declaration kind.
        kind: VarKind,
        /// Binding.
        binding: Binding,
        /// Annex B initializer on a sloppy `for (var id = init in ...)`.
        init: Option<Expr>,
    },
    /// Assignment target expression.
    Expr(Expr),
}

/// `catch` clause.
#[derive(Debug, Clone, PartialEq)]
pub struct Catch {
    /// Optional binding (`catch { }` has none).
    pub param: Option<Binding>,
    /// Catch body.
    pub body: Vec<Stmt>,
}

/// One `switch` clause. `test == None` is `default`.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    /// Case expression.
    pub test: Option<Expr>,
    /// Statements in the clause.
    pub body: Vec<Stmt>,
}

/// Statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// Empty statement.
    Empty,
    /// Block.
    Block(Vec<Stmt>),
    /// Expression statement.
    Expr(Expr),
    /// `var` / `let` / `const`.
    Var {
        /// Kind.
        kind: VarKind,
        /// Declarators.
        decls: Vec<VarDecl>,
    },
    /// `if`.
    If {
        /// Test.
        test: Expr,
        /// Then branch.
        consequent: Box<Stmt>,
        /// Else branch.
        alternate: Option<Box<Stmt>>,
    },
    /// `while`.
    While {
        /// Test.
        test: Expr,
        /// Body.
        body: Box<Stmt>,
    },
    /// `do`.
    Do {
        /// Body.
        body: Box<Stmt>,
        /// Test.
        test: Expr,
    },
    /// C-style `for`.
    For {
        /// Initializer.
        init: Option<ForInit>,
        /// Test.
        test: Option<Expr>,
        /// Update.
        update: Option<Expr>,
        /// Body.
        body: Box<Stmt>,
    },
    /// `for (lhs in rhs)`.
    ForIn {
        /// Left-hand side.
        left: ForLeft,
        /// Right-hand side.
        right: Expr,
        /// Body.
        body: Box<Stmt>,
    },
    /// `for (lhs of rhs)`.
    ForOf {
        /// Left-hand side.
        left: ForLeft,
        /// Right-hand side.
        right: Expr,
        /// Body.
        body: Box<Stmt>,
        /// `for await` — async iteration (ECMA-262 §14.7.5).
        is_await: bool,
    },
    /// `continue`.
    Continue(Option<String>),
    /// `break`.
    Break(Option<String>),
    /// `return`.
    Return(Option<Expr>),
    /// `throw`.
    Throw(Expr),
    /// `try`.
    Try {
        /// Protected statements.
        block: Vec<Stmt>,
        /// Catch clause.
        handler: Option<Catch>,
        /// Finally statements.
        finalizer: Option<Vec<Stmt>>,
    },
    /// Function declaration. `annex_b` marks a sloppy block-level function (Annex B.3.3).
    Function {
        /// The function.
        func: Func,
        /// Hoist as a `var` binding updated when the block runs.
        annex_b: bool,
    },
    /// Class declaration.
    Class(Class),
    /// `switch`.
    Switch {
        /// Discriminant.
        discriminant: Expr,
        /// Clauses.
        cases: Vec<SwitchCase>,
    },
    /// Labelled statement.
    Label {
        /// Label.
        name: String,
        /// Statement.
        body: Box<Stmt>,
    },
    /// `with` (sloppy only).
    With {
        /// Object expression.
        object: Expr,
        /// Body.
        body: Box<Stmt>,
    },
    /// `debugger`.
    Debugger,
    /// `import` or `export` (module goal only).
    Module(ModuleItem),
}

/// One module import or export.
///
/// Spec: ECMA-262 §16.2.2 (`ModuleItem`).
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleItem {
    /// `import` declaration. `names` entries are `(imported, local)`.
    Import {
        /// Default binding, if present. Also the local binding of `import source`.
        default_bind: Option<String>,
        /// Named imports.
        names: Vec<(String, String)>,
        /// `import * as` binding.
        namespace: Option<String>,
        /// Module specifier.
        specifier: String,
        /// `with` clause entries, in source order. Keys are decoded strings.
        attributes: Vec<(String, String)>,
        /// `import source` binding (ECMA-262 source-phase import).
        source_phase: bool,
        /// `import defer * as` namespace. The module is not evaluated with the importer.
        deferred: bool,
    },
    /// `export` of a declaration.
    ExportDecl(Box<Stmt>),
    /// `export { ... }` or `export { ... } from`.
    /// Entries are `(local_or_imported, exported)`.
    ExportNames {
        /// Exported pairs.
        names: Vec<(String, String)>,
        /// Source module when this is `export ... from`.
        from: Option<String>,
        /// `with` clause on `export ... from`. Empty when there is no `from`.
        attributes: Vec<(String, String)>,
    },
    /// `export *` or `export * as ns`.
    ExportAll {
        /// Source module.
        specifier: String,
        /// `export * as` name. Absent for a bare star export.
        namespace: Option<String>,
        /// `with` clause entries.
        attributes: Vec<(String, String)>,
    },
    /// `export default`.
    ExportDefault {
        /// Function or class declaration, when the default is one.
        decl: Option<Box<Stmt>>,
        /// Assignment expression, when the default is not a declaration.
        expr: Option<Expr>,
    },
}

/// Unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `!`
    Not,
    /// `~`
    BitNot,
    /// `typeof`
    Typeof,
    /// `void`
    Void,
    /// `delete`
    Delete,
}

/// Update operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    /// `++`
    Inc,
    /// `--`
    Dec,
}

/// Binary operator, including logical and relational operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `**`
    Pow,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `>>>`
    UShr,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `===`
    Seq,
    /// `!==`
    Sne,
    /// `<`
    Lt,
    /// `<=`
    Lte,
    /// `>`
    Gt,
    /// `>=`
    Gte,
    /// `in`
    In,
    /// `instanceof`
    Instanceof,
    /// `&&`
    And,
    /// `||`
    Or,
    /// `??`
    Nullish,
}

/// Assignment operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    /// `=`
    Assign,
    /// `+=`
    Add,
    /// `-=`
    Sub,
    /// `*=`
    Mul,
    /// `/=`
    Div,
    /// `%=`
    Rem,
    /// `**=`
    Pow,
    /// `<<=`
    Shl,
    /// `>>=`
    Shr,
    /// `>>>=`
    UShr,
    /// `&=`
    BitAnd,
    /// `|=`
    BitOr,
    /// `^=`
    BitXor,
    /// `&&=`
    LogicalAnd,
    /// `||=`
    LogicalOr,
    /// `??=`
    LogicalNullish,
}

/// Object literal property.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjProp {
    /// `key: value` or shorthand.
    Value {
        /// Name.
        key: PropKey,
        /// Value.
        value: Expr,
        /// `true` for `{name}` shorthand. `{__proto__: v}` is the prototype form only when this is false.
        shorthand: bool,
    },
    /// Method, getter, or setter.
    Method {
        /// Name.
        key: PropKey,
        /// Function.
        func: Func,
        /// Kind.
        kind: MethodKind,
    },
    /// `...expr`
    Spread(Expr),
}

/// Call argument.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// Ordinary argument.
    Expr(Expr),
    /// Spread argument.
    Spread(Expr),
}

/// Template chunk.
#[derive(Debug, Clone, PartialEq)]
pub enum TemplatePart {
    /// Cooked text, with the verbatim raw chunk alongside for tagged templates.
    Text {
        /// Escape-processed value (ECMA-262 §12.8.6 `TV`). `None` is an
        /// invalid escape: a syntax error in an untagged template, and
        /// `undefined` in a tagged one.
        cooked: Option<String>,
        /// Unprocessed source text (ECMA-262 §12.8.6 `TRV`).
        raw: String,
    },
    /// Interpolation.
    Expr(Expr),
}

/// Expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Identifier reference.
    Ident(String),
    /// `#name` — a private name reference, valid only as a member-access
    /// property or the left operand of `in` (ECMA-262 §15.7.1).
    PrivateName(String),
    /// `this`.
    This,
    /// `super`.
    Super,
    /// `new.target`.
    NewTarget,
    /// `import.meta` (ECMA-262 `ImportMeta`). Only valid in module goal code.
    ImportMeta,
    /// `null`.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// Numeric literal.
    Number {
        /// Value.
        value: f64,
        /// Legacy spelling, if any.
        legacy: NumericLegacy,
    },
    /// `BigInt` literal. The text is the unsigned digit run (decimal, or with a
    /// `0x`/`0o`/`0b` prefix), separators removed.
    /// Spec: ECMA-262 §12.8.3 (`BigIntLiteral`).
    BigInt(String),
    /// String literal.
    String {
        /// Scalar value. Lossy when `units` is present.
        value: String,
        /// Contained a legacy octal escape.
        legacy_octal_escape: bool,
        /// UTF-16 code units when the literal contains an unpaired surrogate.
        units: Option<Vec<u16>>,
        /// The literal spelled at least one escape sequence, so it cannot be
        /// a Directive (ECMA-262 §11.8.4).
        escaped: bool,
    },
    /// Regular expression literal.
    Regex {
        /// Pattern source, lossy when `units` is present.
        pattern: String,
        /// Flags source.
        flags: String,
        /// Exact UTF-16 pattern units when the literal contains an unpaired
        /// surrogate. `RegExp.prototype.source` reports these verbatim.
        units: Option<Vec<u16>>,
    },
    /// Array literal. `None` is a hole. `trailing_comma` distinguishes
    /// `[...x,]` from `[...x]`: the former is a valid literal but an invalid
    /// assignment pattern (ECMA-262 §13.15.5.2), so the cover grammar needs it.
    Array {
        /// Element expressions; `None` is an elision hole.
        elements: Vec<Option<Expr>>,
        /// A comma appeared directly before the closing bracket.
        trailing_comma: bool,
    },
    /// Object literal.
    Object {
        /// Property definitions in source order.
        props: Vec<ObjProp>,
        /// A comma appeared directly before the closing brace.
        trailing_comma: bool,
    },
    /// Parenthesized expression. Preserved so `??` / `&&` / `||` mixing can see real parentheses.
    Paren(Box<Expr>),
    /// Function expression.
    Function(Func),
    /// Class expression.
    Class(Class),
    /// Arrow function.
    Arrow(Func),
    /// `await` in an async function body (ECMA-262 §14.8 / §25.7).
    Await(Box<Expr>),
    /// `import(specifier)` or `import.source(specifier)` (ECMA-262 §13.3.10).
    /// `options` is the second argument when present. Source-phase calls have
    /// no options expression.
    ImportCall {
        /// Module specifier expression.
        specifier: Box<Expr>,
        /// Optional options expression.
        options: Option<Box<Expr>>,
        /// `import.source(...)` rather than `import(...)`.
        source_phase: bool,
        /// `import.defer(...)`.
        defer_phase: bool,
    },
    /// `yield` in a generator body (ECMA-262 §27.3). `delegate` marks `yield*`;
    /// the operand is absent for a bare `yield`.
    Yield {
        /// `true` for `yield*` delegation.
        delegate: bool,
        /// Yielded expression; absent means `undefined`.
        value: Option<Box<Expr>>,
    },
    /// Unary operation. `typeof_ident` is the unparenthesized `typeof` Identifier production.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand.
        argument: Box<Expr>,
    },
    /// `++` / `--`.
    Update {
        /// Operator.
        op: UpdateOp,
        /// Prefix form.
        prefix: bool,
        /// Operand.
        argument: Box<Expr>,
    },
    /// Binary operation.
    Binary {
        /// Operator.
        op: BinOp,
        /// Left operand.
        left: Box<Expr>,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Assignment.
    Assign {
        /// Operator.
        op: AssignOp,
        /// Left-hand side.
        left: Box<Expr>,
        /// Right-hand side.
        right: Box<Expr>,
    },
    /// `?:`
    Conditional {
        /// Test.
        test: Box<Expr>,
        /// Consequent.
        consequent: Box<Expr>,
        /// Alternate.
        alternate: Box<Expr>,
    },
    /// Call.
    Call {
        /// Callee.
        callee: Box<Expr>,
        /// Arguments.
        arguments: Vec<Arg>,
        /// `?.()` short-circuit.
        optional: bool,
    },
    /// `new`.
    New {
        /// Constructor.
        callee: Box<Expr>,
        /// Arguments.
        arguments: Vec<Arg>,
    },
    /// Member access.
    Member {
        /// Object.
        object: Box<Expr>,
        /// Property name or computed key.
        property: Box<Expr>,
        /// Bracket access.
        computed: bool,
        /// `?.` short-circuit.
        optional: bool,
    },
    /// Comma expression.
    Sequence(Vec<Expr>),
    /// Untagged template.
    Template(Vec<TemplatePart>),
    /// Tagged template. Evaluation is a call whose first argument is the
    /// per-site frozen template object (ECMA-262 §13.3.11).
    TaggedTemplate {
        /// Tag reference; may itself be a call or member chain link.
        tag: Box<Expr>,
        /// Cooked/raw text chunks interleaved with substitution expressions.
        parts: Vec<TemplatePart>,
    },
    /// Spread. Valid only inside arrays, objects, calls, and binding covers.
    Spread(Box<Expr>),
}

/// Parsed script or function body.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// Top-level statements.
    pub body: Vec<Stmt>,
    /// `"use strict"` prologue or an inherited strict context.
    pub strict: bool,
    /// Parsed with the Module goal. Always strict. `using` is legal at the
    /// top level and `await` is reserved as a binding name.
    pub module: bool,
    /// Upper bound on how many levels the tree is deep. A pass that walks the
    /// tree by recursion needs stack in proportion.
    pub height: u32,
}
