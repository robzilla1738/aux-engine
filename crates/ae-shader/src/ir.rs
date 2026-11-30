//! Typed Shader Intermediate Representation (IR) and structured diagnostics.
//!
//! Both the `WGSL` frontend and the `GLSL ES 3.00` frontend lower into [`ShaderModule`],
//! which is validated by [`crate::validate`] and emitted to `MSL` or `SPIR-V`.

use std::fmt;

/// Source span (1-based line and column) for structured diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SourceSpan {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
}

impl SourceSpan {
    /// Creates a new source span.
    #[must_use]
    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

impl fmt::Display for SourceSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// Diagnostic kind produced during lexing, parsing, validation, or code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// Lexical syntax error.
    Lex,
    /// Grammar/parser syntax error.
    Parse,
    /// Semantic or type validation error.
    Validation,
    /// Backend code generation error.
    Codegen,
}

/// Structured diagnostic returned by `ae-shader` (never panics on untrusted shaders).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderDiagnostic {
    /// Category of the diagnostic.
    pub kind: DiagnosticKind,
    /// Optional source location.
    pub span: Option<SourceSpan>,
    /// Human-readable diagnostic explanation.
    pub message: String,
}

impl ShaderDiagnostic {
    /// Creates a diagnostic with an explicit source span.
    #[must_use]
    pub fn at(kind: DiagnosticKind, span: SourceSpan, message: impl Into<String>) -> Self {
        Self {
            kind,
            span: Some(span),
            message: message.into(),
        }
    }

    /// Creates a diagnostic without a specific source span.
    #[must_use]
    pub fn new(kind: DiagnosticKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            span: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for ShaderDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(span) = self.span {
            write!(f, "[{:?} @ {span}] {}", self.kind, self.message)
        } else {
            write!(f, "[{:?}] {}", self.kind, self.message)
        }
    }
}

/// Error returned by shader parsing, validation, or emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderError {
    /// Ordered list of diagnostics.
    pub diagnostics: Vec<ShaderDiagnostic>,
}

impl ShaderError {
    /// Constructs a [`ShaderError`] from a single diagnostic.
    #[must_use]
    pub fn single(diag: ShaderDiagnostic) -> Self {
        Self {
            diagnostics: vec![diag],
        }
    }

    /// Constructs a [`ShaderError`] from multiple diagnostics.
    #[must_use]
    pub const fn many(diagnostics: Vec<ShaderDiagnostic>) -> Self {
        Self { diagnostics }
    }
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, diag) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{diag}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ShaderError {}

/// Primitive scalar types supported in Shader IR.
///
/// Spec: W3C WGSL §6.2.1–§6.2.4
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScalarType {
    /// Boolean scalar (`bool`).
    Bool,
    /// Signed 32-bit integer (`i32`).
    I32,
    /// Unsigned 32-bit integer (`u32`).
    U32,
    /// IEEE-754 32-bit float (`f32`).
    F32,
}

impl ScalarType {
    /// Returns `true` if the scalar is an integer type (`i32` or `u32`).
    #[must_use]
    pub const fn is_integer(self) -> bool {
        matches!(self, Self::I32 | Self::U32)
    }

    /// Returns `true` if the scalar is a numeric type (`i32`, `u32`, or `f32`).
    #[must_use]
    pub const fn is_numeric(self) -> bool {
        !matches!(self, Self::Bool)
    }
}

/// Unified shader type representation.
///
/// Spec: W3C WGSL §6
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    /// Void return type.
    Void,
    /// Scalar type.
    Scalar(ScalarType),
    /// Vector type (`size` in `2..=4`).
    Vector {
        /// Component count (2, 3, or 4).
        size: u8,
        /// Component scalar type.
        scalar: ScalarType,
    },
    /// Column-major matrix type (`cols`, `rows` in `2..=4`).
    Matrix {
        /// Number of columns.
        cols: u8,
        /// Number of rows.
        rows: u8,
        /// Component scalar type (always `f32`).
        scalar: ScalarType,
    },
    /// Fixed-size (`Some(n)`) or runtime-sized (`None`) array.
    Array {
        /// Element type.
        elem: Box<Self>,
        /// Optional compile-time element count.
        count: Option<u32>,
    },
    /// Named user-defined struct.
    Struct(String),
    /// Sampled 2D texture (`texture_2d<T>`).
    Texture2d(ScalarType),
    /// Texture sampler (`sampler`).
    Sampler,
}

impl Type {
    /// Helper for `vecN<f32>`.
    #[must_use]
    pub const fn vec_f32(size: u8) -> Self {
        Self::Vector {
            size,
            scalar: ScalarType::F32,
        }
    }

    /// Helper for `vecN<u32>`.
    #[must_use]
    pub const fn vec_u32(size: u8) -> Self {
        Self::Vector {
            size,
            scalar: ScalarType::U32,
        }
    }

    /// Helper for `vecN<i32>`.
    #[must_use]
    pub const fn vec_i32(size: u8) -> Self {
        Self::Vector {
            size,
            scalar: ScalarType::I32,
        }
    }

    /// Returns the component scalar if this is a scalar, vector, or matrix.
    #[must_use]
    pub const fn scalar(&self) -> Option<ScalarType> {
        match self {
            Self::Scalar(s) | Self::Vector { scalar: s, .. } | Self::Matrix { scalar: s, .. } => {
                Some(*s)
            }
            _ => None,
        }
    }

    /// Returns `true` if this type is an opaque resource handle (texture or sampler).
    #[must_use]
    pub const fn is_handle(&self) -> bool {
        matches!(self, Self::Texture2d(_) | Self::Sampler)
    }

    /// Returns `true` if this is a runtime-sized array.
    #[must_use]
    pub const fn is_runtime_array(&self) -> bool {
        matches!(self, Self::Array { count: None, .. })
    }
}

/// Programmable pipeline stage for entry-point functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    /// Vertex stage (`@vertex`).
    Vertex,
    /// Fragment stage (`@fragment`).
    Fragment,
    /// Compute stage (`@compute`).
    Compute,
}

/// Memory address space for module-scope variables.
///
/// Spec: W3C WGSL §5.3
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressSpace {
    /// Uniform buffer (`var<uniform>`).
    Uniform,
    /// Storage buffer (`var<storage, read>` or `var<storage, read_write>`).
    Storage {
        /// `true` if `read_write`, `false` if `read`.
        read_write: bool,
    },
    /// Module-private mutable variable (`var<private>`).
    Private,
    /// Workgroup-shared variable (`var<workgroup>`).
    Workgroup,
    /// Handle space for textures and samplers (`var`).
    Handle,
}

/// Built-in shader stage values.
///
/// Spec: W3C WGSL §12.3.1
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Builtin {
    /// `@builtin(vertex_index)` (`u32`)
    VertexIndex,
    /// `@builtin(instance_index)` (`u32`)
    InstanceIndex,
    /// `@builtin(position)` (`vec4<f32>`)
    Position,
    /// `@builtin(front_facing)` (`bool`)
    FrontFacing,
    /// `@builtin(frag_depth)` (`f32`)
    FragDepth,
    /// `@builtin(local_invocation_id)` (`vec3<u32>`)
    LocalInvocationId,
    /// `@builtin(global_invocation_id)` (`vec3<u32>`)
    GlobalInvocationId,
    /// `@builtin(workgroup_id)` (`vec3<u32>`)
    WorkgroupId,
    /// `@builtin(num_workgroups)` (`vec3<u32>`)
    NumWorkgroups,
    /// `@builtin(local_invocation_index)` (`u32`)
    LocalInvocationIndex,
}

impl Builtin {
    /// Expected WGSL type for this built-in value.
    #[must_use]
    pub const fn expected_type(self) -> Type {
        match self {
            Self::VertexIndex | Self::InstanceIndex | Self::LocalInvocationIndex => {
                Type::Scalar(ScalarType::U32)
            }
            Self::Position => Type::vec_f32(4),
            Self::FrontFacing => Type::Scalar(ScalarType::Bool),
            Self::FragDepth => Type::Scalar(ScalarType::F32),
            Self::LocalInvocationId
            | Self::GlobalInvocationId
            | Self::WorkgroupId
            | Self::NumWorkgroups => Type::vec_u32(3),
        }
    }
}

/// Interpolation mode for inter-stage `@location` varyings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Interpolation {
    /// Perspective-correct interpolation (default for floats).
    Perspective,
    /// Screen-space linear interpolation.
    Linear,
    /// Flat (no interpolation; mandatory for integer varyings).
    Flat,
}

/// Input/output binding annotation on entry parameters, return values, or struct fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IoBinding {
    /// User-defined inter-stage or render-target `@location(index)`.
    Location {
        /// Location index.
        index: u32,
        /// Optional interpolation qualifier.
        interpolation: Option<Interpolation>,
    },
    /// Built-in stage binding.
    Builtin(Builtin),
}

/// Descriptor-set/group and binding slot for a resource global.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResourceBinding {
    /// Bind group / descriptor set index (`@group(n)`).
    pub group: u32,
    /// Binding index within the group (`@binding(n)`).
    pub binding: u32,
}

impl ResourceBinding {
    /// Maps `(group, binding)` deterministically to a flat Metal slot index.
    #[must_use]
    pub const fn flat_slot(self) -> u32 {
        self.group.saturating_mul(8).saturating_add(self.binding)
    }
}

/// Field in a [`StructDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructField {
    /// Field identifier.
    pub name: String,
    /// Field type.
    pub ty: Type,
    /// Optional I/O binding attribute.
    pub binding: Option<IoBinding>,
}

/// User-defined struct definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDef {
    /// Struct name.
    pub name: String,
    /// Ordered list of fields.
    pub fields: Vec<StructField>,
}

/// Module-scope compile-time constant declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    /// Constant identifier.
    pub name: String,
    /// Optional explicit type annotation.
    pub ty: Option<Type>,
    /// Initializer expression.
    pub init: Expr,
    /// Source span.
    pub span: SourceSpan,
}

/// Module-scope variable declaration (uniform, storage, texture, sampler, private, workgroup).
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalVar {
    /// Variable identifier.
    pub name: String,
    /// Variable type.
    pub ty: Type,
    /// Memory address space.
    pub address_space: AddressSpace,
    /// Optional `@group` / `@binding`.
    pub binding: Option<ResourceBinding>,
    /// Optional initializer for `private` globals.
    pub init: Option<Expr>,
    /// Source span.
    pub span: SourceSpan,
}

/// Function parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    /// Parameter name.
    pub name: String,
    /// Parameter type.
    pub ty: Type,
    /// Optional I/O binding for entry-point parameters.
    pub binding: Option<IoBinding>,
}

/// Function or entry-point definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    /// Function identifier.
    pub name: String,
    /// Optional pipeline entry-point stage.
    pub stage: Option<ShaderStage>,
    /// Workgroup size for `@compute` entry points.
    pub workgroup_size: Option<[u32; 3]>,
    /// Formal parameters.
    pub params: Vec<Param>,
    /// Return type (`Type::Void` if omitted).
    pub return_type: Type,
    /// Optional return value I/O binding.
    pub return_binding: Option<IoBinding>,
    /// Function body statements.
    pub body: Vec<Stmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// Complete shader module IR produced by `WGSL` or `GLSL` frontends.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShaderModule {
    /// Struct definitions in declaration order.
    pub structs: Vec<StructDef>,
    /// Module-scope constants.
    pub consts: Vec<ConstDecl>,
    /// Module-scope resource and private variables.
    pub globals: Vec<GlobalVar>,
    /// Helper and entry-point functions.
    pub functions: Vec<Function>,
}

impl ShaderModule {
    /// Looks up a struct definition by name.
    #[must_use]
    pub fn find_struct(&self, name: &str) -> Option<&StructDef> {
        self.structs.iter().find(|s| s.name == name)
    }

    /// Looks up a function by name.
    #[must_use]
    pub fn find_function(&self, name: &str) -> Option<&Function> {
        self.functions.iter().find(|f| f.name == name)
    }

    /// Looks up a global variable by name.
    #[must_use]
    pub fn find_global(&self, name: &str) -> Option<&GlobalVar> {
        self.globals.iter().find(|g| g.name == name)
    }

    /// Iterates over entry-point functions.
    pub fn entry_points(&self) -> impl Iterator<Item = &Function> {
        self.functions.iter().filter(|f| f.stage.is_some())
    }
}

/// Assignment operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    /// `=`
    Assign,
    /// `+=`
    AddAssign,
    /// `-=`
    SubAssign,
    /// `*=`
    MulAssign,
    /// `/=`
    DivAssign,
    /// `%=`
    ModAssign,
    /// `&=`
    BitAndAssign,
    /// `|=`
    BitOrAssign,
    /// `^=`
    BitXorAssign,
    /// `<<=`
    ShlAssign,
    /// `>>=`
    ShrAssign,
}

/// Unary prefix operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// Arithmetic negation (`-x`).
    Neg,
    /// Logical negation (`!x`).
    Not,
    /// Bitwise complement (`~x`).
    BitNot,
}

/// Binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Mod,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `&&`
    And,
    /// `||`
    Or,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
}

/// Statement node in Shader IR.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// Immutable local binding (`let x = ...;`).
    Let {
        /// Local variable name.
        name: String,
        /// Optional explicit type.
        ty: Option<Type>,
        /// Initializer expression.
        init: Expr,
        /// Source span.
        span: SourceSpan,
    },
    /// Mutable local variable (`var x: T = ...;`).
    Var {
        /// Local variable name.
        name: String,
        /// Optional explicit type.
        ty: Option<Type>,
        /// Optional initializer expression.
        init: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// Assignment statement (`lhs op= rhs;`).
    Assign {
        /// Assignable target lvalue.
        target: Expr,
        /// Assignment operator.
        op: AssignOp,
        /// Right-hand value expression.
        value: Expr,
        /// Source span.
        span: SourceSpan,
    },
    /// Expression statement (typically a function call).
    Expr {
        /// Expression.
        expr: Expr,
        /// Source span.
        span: SourceSpan,
    },
    /// Conditional branch (`if cond { ... } else { ... }`).
    If {
        /// Boolean condition expression.
        cond: Expr,
        /// Statements executed when condition is true.
        then_block: Vec<Self>,
        /// Statements executed when condition is false.
        else_block: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// C/WGSL `for (init; cond; update) { body }`.
    For {
        /// Optional initializer statement.
        init: Option<Box<Self>>,
        /// Optional loop condition.
        cond: Option<Expr>,
        /// Optional loop update statement.
        update: Option<Box<Self>>,
        /// Loop body statements.
        body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// `while cond { body }`.
    While {
        /// Loop condition.
        cond: Expr,
        /// Loop body statements.
        body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Infinite `loop { body }`.
    Loop {
        /// Loop body statements.
        body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Loop `break;`.
    Break(SourceSpan),
    /// Loop `continue;`.
    Continue(SourceSpan),
    /// Fragment `discard;`.
    Discard(SourceSpan),
    /// Function `return [expr];`.
    Return {
        /// Optional return expression.
        value: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
}

/// Expression node in Shader IR.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Boolean literal.
    BoolLit(bool),
    /// Signed 32-bit integer literal.
    IntLit(i32),
    /// Unsigned 32-bit integer literal.
    UintLit(u32),
    /// 32-bit floating-point literal.
    FloatLit(f32),
    /// Variable, parameter, constant, or global identifier.
    Ident(String),
    /// Unary prefix operation.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand.
        expr: Box<Self>,
    },
    /// Binary infix operation.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Left operand.
        lhs: Box<Self>,
        /// Right operand.
        rhs: Box<Self>,
    },
    /// Struct field access or vector swizzle (`base.field`).
    Member {
        /// Base expression.
        base: Box<Self>,
        /// Field or swizzle component name.
        field: String,
    },
    /// Array, vector, or matrix element indexing (`base[index]`).
    Index {
        /// Base expression.
        base: Box<Self>,
        /// Index expression.
        index: Box<Self>,
    },
    /// Type constructor or scalar conversion (`vec4<f32>(...)`, `f32(x)`, etc.).
    TypeConstruct {
        /// Target type being constructed.
        ty: Type,
        /// Constructor arguments.
        args: Vec<Self>,
    },
    /// Built-in function, user function, or struct constructor call.
    Call {
        /// Callee identifier.
        callee: String,
        /// Call arguments.
        args: Vec<Self>,
    },
}
