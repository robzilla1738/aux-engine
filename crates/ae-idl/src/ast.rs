//! Abstract syntax tree for `.aeidl` interface definition files.

/// A parsed `.aeidl` file defining one interface or shared type module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Leading doc comment attached to the interface.
    pub doc: Vec<String>,
    /// Imported module names (lowercased interface names).
    pub imports: Vec<String>,
    /// Interface name in `PascalCase`.
    pub name: String,
    /// Globally unique wire interface identifier.
    pub id: u16,
    /// Interface wire version (`>= 1`).
    pub version: u16,
    /// Declarations contained in the interface body.
    pub items: Vec<Item>,
}

/// Top-level declaration inside an `.aeidl` interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// Named unsigned integer bound constant.
    Const(ConstDecl),
    /// Copyable typed identifier newtype wrapping `u64`.
    Id(IdDecl),
    /// Move-only capability handle transferred out-of-band.
    Handle(HandleDecl),
    /// Tagged enum (plain discriminant enum or single-payload tagged union).
    Enum(EnumDecl),
    /// Named product type (record).
    Struct(StructDecl),
    /// Directional group of wire messages.
    Messages(MessageGroup),
}

/// Named bound constant (`const MAX_ITEMS = 64;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Constant identifier.
    pub name: String,
    /// Constant value (`>= 1`).
    pub value: u64,
}

/// Typed copyable identifier (`id ViewId @nonzero;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Type identifier.
    pub name: String,
    /// Rejects `0` on construction and decoding when `true`.
    pub nonzero: bool,
}

/// Move-only capability handle (`handle SurfaceHandle;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Handle type identifier.
    pub name: String,
}

/// Enum declaration with explicit `u8` wire discriminants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Enum identifier.
    pub name: String,
    /// Ordered variant declarations.
    pub variants: Vec<VariantDecl>,
}

/// One enum variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Variant identifier.
    pub name: String,
    /// Optional single payload type (for tagged unions).
    pub payload: Option<TypeExpr>,
    /// Explicit wire discriminant (`0..=255`).
    pub tag: u8,
}

/// Record type declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Struct identifier.
    pub name: String,
    /// Ordered fields.
    pub fields: Vec<Field>,
}

/// Named field in a struct or message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Field identifier (`snake_case`).
    pub name: String,
    /// Field type expression.
    pub ty: TypeExpr,
}

/// One directional message group (`messages ClientToServer { ... }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageGroup {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Direction enum name (`PascalCase`).
    pub name: String,
    /// Messages sent in this direction.
    pub messages: Vec<MessageDecl>,
}

/// One message variant inside a [`MessageGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDecl {
    /// Doc comment lines.
    pub doc: Vec<String>,
    /// Variant identifier (`PascalCase`).
    pub name: String,
    /// Explicit wire tag (`0..=255`).
    pub tag: u8,
    /// Ordered message fields.
    pub fields: Vec<Field>,
}

/// Bound expression on `string`, `bytes`, or `vec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// Literal positive integer limit.
    Literal(u64),
    /// Reference to a declared `const` name.
    Const(String),
}

/// Primitive wire scalar types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primitive {
    /// Boolean encoded as `0` or `1`.
    Bool,
    /// Unsigned 8-bit integer.
    U8,
    /// Unsigned 16-bit integer (little-endian).
    U16,
    /// Unsigned 32-bit integer (little-endian).
    U32,
    /// Unsigned 64-bit integer (little-endian).
    U64,
    /// Signed 32-bit integer (two's complement little-endian).
    I32,
    /// Signed 64-bit integer (two's complement little-endian).
    I64,
    /// Finite IEEE-754 32-bit float (bits little-endian).
    F32,
    /// Finite IEEE-754 64-bit float (bits little-endian).
    F64,
}

/// Recursive type expression in `.aeidl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExpr {
    /// Fixed-width scalar primitive.
    Prim(Primitive),
    /// Bounded UTF-8 string (`string[N]`).
    String(Bound),
    /// Bounded byte buffer (`bytes[N]`).
    Bytes(Bound),
    /// Bounded vector (`vec<T>[N]`).
    Vec(Box<Self>, Bound),
    /// Optional value (`option<T>`).
    Option(Box<Self>),
    /// Ownership-transferring handle (`owned Handle`).
    Owned(String),
    /// Named `id`, `enum`, or `struct` type.
    Named(String),
}
