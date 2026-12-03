//! WebAssembly 3.0 binary module parser.
//!
//! Spec: §5.5 (Modules). Section ids must follow the prescribed order.
//! Custom sections may sit between them. Funcref tables, active element
//! segments (prefix `0x00`, indexed prefix `0x02`, and `ref.func` prefixes
//! `0x04` and `0x06`), passive element segments (prefixes `0x01` and `0x05`),
//! declarative element segments (prefixes `0x03` and `0x07`), active data
//! segments (prefix `0x00`, §5.5.14), passive data segments (prefix `0x01`),
//! and memory-indexed active data (prefix `0x02`) are decoded.
//! Passive element prefix `0x01` is stored and copied only by `table.init`.
//! Element prefix `0x02` selects an existing table. Prefix `0x03` is declarative. It is not copied. `table.init` and
//! `elem.drop` reject it. Prefix `0x04` is active on table 0. Each init
//! expression is `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref. Prefix `0x05` is a passive
//! segment of those expressions or of nullable externref expressions. Prefix `0x06` selects an existing table of the same element type. Prefix `0x07` is declarative. It is not
//! copied. `table.init` and `elem.drop` reject it. `ref.null` writes a null
//! slot. An element offset `ref.null` stays an unsupported constant expression.
//! A nullable funcref global is `ref.null` or an in-range `ref.func`. A
//! non-null funcref global is `ref.func` or an earlier immutable non-null
//! funcref. `ref.null` does not initialize it. A non-null funcref local is
//! rejected. An earlier immutable global of the
//! same type can initialize a later global and an element or data offset. A
//! mutable global cannot. `i32.add`, `i32.sub`, `i32.mul`, and the `i64` forms
//! may combine those constants. The arithmetic wraps. A funcref or externref table
//! may be imported. Host slots are its initial contents, and `table.grow`
//! stops at the host maximum. A non-null table rejects a null host slot.
//! In a function body, `table.get` and `table.set` move that table's reference,
//! `ref.null` pushes null, `ref.func` pushes a function index, and
//! `ref.is_null` returns 1 for null. `call_ref` and `return_call_ref` call
//! the funcref on the stack. A null traps. A signature mismatch traps.
//! Instructions after `return_call_ref` do not run. `table.grow` appends
//! slots of that table's element type and returns the old length. A negative delta, an overflow, a
//! new length above the table maximum, or a failed reservation returns
//! `-1` and writes nothing. `table.fill` writes a range of that element type and
//! does not grow the table. A nullable funcref parameter and result are
//! allowed. A non-null funcref parameter and result are allowed. A null does
//! not satisfy a non-null parameter. Nullable externref tables store host identities.
//! A non-null funcref or externref table starts uninitialized. Constant active
//! elements must cover `0..minimum`, or the module is invalid. Funcref tables may be exported, and
//! `Instance::table` returns its slots (`None` is null, `Some` is a function
//! index). `Instance::extern_table` returns an exported externref table.
//! `Instance::tag` returns an exported tag's index. An imported tag
//! takes the next tag index, and `ImportValue::Tag` links it.
//! An active element segment is dropped after its instantiation copy. The
//! start section (§5.5.11) is one function index. That function runs once
//! after element and data initialization, and its type has no parameters and
//! no results. Prefix `0x02` is active on its explicit memory index, which
//! may be nonzero. The data count section is optional. A present count
//! must equal the number of data segments. A tag section sits after memory and
//! before global. Each tag is attribute `0x00` and a function type with no
//! results. `throw` pops those parameters. A `try_table` catch branches to its
//! label with them. `catch_all` branches with no values. `catch_ref` branches
//! with those parameters and one non-null exnref. Otherwise `throw` traps.
//! `catch_all_ref` branches with one non-null exnref and no payload values.
//! `throw_ref` pops one exnref and rethrows it. A null exnref traps. A
//! `catch_ref` or `catch_all_ref` handler receives that same exnref.
//! A nullable exnref global is `ref.null exn` or an earlier immutable
//! nullable exnref. A non-null exnref global stays rejected.
//! `Instance::tag` returns an exported tag's index. An imported tag takes the
//! next tag index, and `ImportValue::Tag` links it.

use crate::binary::Reader;
use crate::error::Error;
use crate::op::Op;
use crate::types::{
    AbstractHeap, ArrayType, Composite, DefType, FieldType, FuncType, GlobalType, HeapType,
    MemType, Mutability, RefType, StorageType, StructType, ValType, canonicalize,
    check_memory_limits_pagesize, check_valtype_heap, executable_type, func_heap, null_heap_class,
    val_subtype, validate_types,
};
use crate::validate::{Body, check_data_indices, check_elem_indices, compile};
use std::collections::BTreeSet;

/// Decoded module. Instantiate it with [`crate::Instance::instantiate`].
#[derive(Clone, Debug)]
pub struct Module {
    pub(crate) types: Vec<DefType>,
    pub(crate) funcs: Vec<Func>,
    pub(crate) tables: Vec<Table>,
    pub(crate) memories: Vec<Memory>,
    pub(crate) globals: Vec<Global>,
    pub(crate) elements: Vec<ElemSegment>,
    pub(crate) data: Vec<DataSegment>,
    /// Segment count from section 12, or absent when that section is omitted.
    pub(crate) data_count: Option<u32>,
    /// Code entries decoded beyond the declared function count.
    pub(crate) extra_bodies: usize,
    /// Tag section type indices. Each function type has no results.
    pub(crate) tags: Vec<u32>,
    pub(crate) exports: Vec<Export>,
    pub(crate) imports: Vec<Import>,
    /// Runs once after active elements and active data, or absent.
    pub(crate) start: Option<u32>,
    /// `i32`/`i64` add, sub, and mul constant expressions, evaluated at instantiation.
    pub(crate) const_exprs: Vec<Vec<ConstOp>>,
    /// Functions declared as referenceable by exports, element segments, or initializers.
    pub(crate) refs: BTreeSet<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct Func {
    pub type_index: u32,
    pub kind: FuncKind,
}

#[derive(Clone, Debug)]
pub(crate) enum FuncKind {
    Import,
    /// Declared in the function section and still missing a code body.
    Pending,
    Defined(Body),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Memory {
    pub ty: MemType,
    pub imported: bool,
}

/// Nullable reference stored in one homogeneous table or element segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElemKind {
    /// Function index. Null is `None`.
    Func,
    /// Host identity. Null is `None`.
    Extern,
    /// Internal-hierarchy reference value. Null is a hierarchy-tagged null.
    Refs,
}

/// A table declaration. `maximum` is the declared limit.
/// An import records the host maximum at instantiation when that maximum is tighter.
/// `kind` is funcref or externref. `nullable` is false for `(ref func)` and
/// `(ref extern)`. Those tables have no null default.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Table {
    pub minimum: u64,
    pub maximum: Option<u64>,
    /// Memory64-style 64-bit index type: table operands are `i64`.
    pub table64: bool,
    pub imported: bool,
    pub kind: ElemKind,
    pub nullable: bool,
    pub heap: HeapType,
    /// Optional constant initializer applied to every slot at instantiation.
    pub init: Option<GlobalInit>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ElemOffset {
    I32(u32),
    /// Memory64 active data offsets are 64-bit.
    I64(u64),
    /// Imported immutable i32 global.
    Global(u32),
    /// `i32.add`, `i32.sub`, or `i32.mul` of constants and immutable i32 globals.
    Expr(u32),
}

/// One element item. `Func(Some)` is a function index. `Func(None)` is a null
/// funcref from `ref.null`. `ExternNull` is `ref.null extern`. `Global` is an
/// immutable global of the segment's element type, read when the segment is copied.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ElemItem {
    Func(Option<u32>),
    ExternNull,
    Global(u32),
    /// `ref.null` of an internal-hierarchy or bottom heap. The value is the
    /// hierarchy-bottom null; the heap is retained for validation fidelity.
    NullRef(crate::types::AbstractHeap),
    /// Index into `Module::const_exprs`. Extended constant expression items
    /// such as `array.new_default` evaluate once at instantiation.
    Expr(u32),
}

/// One element segment. Index prefixes `0x00`–`0x03` are funcref and store only
/// `Func(Some)`. Prefixes `0x04`–`0x07` carry `kind`. A funcref segment stores
/// `Func` and `Global`. An externref segment stores `ExternNull` and `Global`.
/// Active items, including prefixes `0x04` and `0x06`, are copied at
/// instantiation and then dropped. Passive prefixes `0x01` and `0x05` are
/// stored and copied only by `table.init`. Declarative prefixes `0x03` and
/// `0x07` are not copied.
#[derive(Clone, Debug)]
pub(crate) struct ElemSegment {
    pub mode: ElemMode,
    pub kind: ElemKind,
    /// Element heap type. Legacy function-index segments use abstract `func`.
    pub heap: HeapType,
    /// False for `(ref ht)`. A nullable segment may store null.
    pub nullable: bool,
    pub funcs: Vec<ElemItem>,
}

/// Active on an indexed table, passive, or declarative. Passive and declarative do not
/// require a table.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ElemMode {
    /// Constant i32 offset, copied at instantiation and then dropped.
    Active { table: u32, offset: ElemOffset },
    /// Not copied at instantiation. `table.init` copies these indices.
    Passive,
    /// Prefixes `0x03` and `0x07`. Not copied. `table.init` and `elem.drop` reject it.
    Declarative,
}

/// One data segment. Active bytes are copied at instantiation and then dropped.
/// Passive bytes stay until `memory.init` or `data.drop`. `data.drop` empties
/// one segment and does not write memory.
#[derive(Clone, Debug)]
pub(crate) struct DataSegment {
    pub mode: DataMode,
    pub bytes: Vec<u8>,
}

/// Active on its selected memory, or passive. Passive does not require a memory.
///
/// Spec: WebAssembly 3.0 §2.5.8 (Data Segments). The memory index is explicit
/// in prefix `0x02` and is 0 for prefix `0x00`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DataMode {
    /// Memory index and constant i32 offset. The offset uses the same
    /// expression form as an active element offset.
    Active { memory: u32, offset: ElemOffset },
    /// Not copied at instantiation.
    Passive,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Global {
    pub ty: GlobalType,
    pub imported: bool,
    pub init: GlobalInit,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum GlobalInit {
    Import,
    I32(u32),
    I64(u64),
    F32(u32),
    F64(u64),
    /// v128 bit pattern in little-endian byte order.
    V128([u8; 16]),
    /// Earlier immutable global of the same type, copied at instantiation.
    GlobalGet(u32),
    /// `None` is `ref.null`. `Some` is an in-range `ref.func`.
    FuncRef(Option<u32>),
    /// `ref.null exn`. A constant exnref is null.
    ExnRef,
    /// Null host reference.
    ExternRef,
    /// Null in an internal or bottom reference hierarchy.
    NullRef(AbstractHeap),
    /// Index into `Module::const_exprs`. One `i32` or `i64` result.
    Expr(u32),
}

/// One instruction in an extended numeric constant expression.
///
/// `i32.add`, `i32.sub`, `i32.mul`, and the `i64` forms pop two values and
/// push one. Other opcodes in a constant expression stay a single instruction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ConstOp {
    I32(u32),
    I64(u64),
    F32(u32),
    F64(u64),
    V128([u8; 16]),
    RefNull,
    /// `ref.null exn` when a constant expression continues.
    RefNullExn,
    RefNullExtern,
    /// Null in an internal or bottom reference hierarchy.
    NullRef(AbstractHeap),
    RefFunc(u32),
    GlobalGet(u32),
    I32Add,
    I32Sub,
    I32Mul,
    I64Add,
    I64Sub,
    I64Mul,
    /// `ref.i31`: pop an `i32`, push the internalized reference.
    RefI31,
    /// `struct.new`/`struct.new_default` of the type index. Fields are the
    /// operand values; defaults come from the field types.
    StructNew(u32),
    StructNewDefault(u32),
    /// `array.new`/`array.new_default` of the type index. `array.new` pops
    /// the element and length; `array.new_default` pops the length.
    ArrayNew(u32),
    ArrayNewDefault(u32),
    /// `array.new_fixed` of the type index with `count` element operands.
    ArrayNewFixed(u32, u32),
    /// `extern.convert_any` / `any.convert_extern` identity conversions.
    ExternConvertAny,
    AnyConvertExtern,
}

#[derive(Clone, Debug)]
pub struct Export {
    pub name: String,
    pub kind: ExportKind,
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
    Tag,
}

#[derive(Clone, Debug)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub kind: ImportKind,
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportKind {
    Func,
    Table,
    Memory,
    Global,
    Tag,
}

fn export_kind_for_import(kind: ImportKind) -> ExportKind {
    match kind {
        ImportKind::Func => ExportKind::Func,
        ImportKind::Table => ExportKind::Table,
        ImportKind::Memory => ExportKind::Memory,
        ImportKind::Global => ExportKind::Global,
        ImportKind::Tag => ExportKind::Tag,
    }
}

fn type_func(types: &[DefType], index: u32) -> Option<&FuncType> {
    match types
        .get(usize::try_from(index).ok()?)
        .map(|ty| &ty.composite)
    {
        Some(Composite::Func(func)) => Some(func),
        _ => None,
    }
}

fn val_subtype_cross(
    sub_types: &[DefType],
    sub: ValType,
    sup_types: &[DefType],
    sup: ValType,
    depth: usize,
) -> bool {
    match (sub, sup) {
        (ValType::Ref(sub), ValType::Ref(sup)) => {
            (!sub.nullable || sup.nullable)
                && heap_subtype_cross(sub_types, sub.heap, sup_types, sup.heap, depth)
        }
        (left, right) => left == right,
    }
}

fn heap_subtype_cross(
    sub_types: &[DefType],
    sub: HeapType,
    sup_types: &[DefType],
    sup: HeapType,
    depth: usize,
) -> bool {
    if sub == sup {
        return true;
    }
    match (sub, sup) {
        (HeapType::Index(sub_index), HeapType::Index(sup_index)) => {
            composite_subtype_cross(sub_types, sub_index, sup_types, sup_index, depth)
        }
        (HeapType::Index(index), HeapType::Abstract(sup)) => {
            let Some(ty) = sub_types.get(usize::try_from(index).ok().unwrap_or(usize::MAX)) else {
                return false;
            };
            matches!(
                (&ty.composite, sup),
                (Composite::Func(_), AbstractHeap::Func)
                    | (
                        Composite::Struct(_),
                        AbstractHeap::Struct | AbstractHeap::Eq | AbstractHeap::Any
                    )
                    | (
                        Composite::Array(_),
                        AbstractHeap::Array | AbstractHeap::Eq | AbstractHeap::Any
                    )
            )
        }
        (HeapType::Abstract(sub), HeapType::Abstract(sup)) => abstract_subtype_cross(sub, sup),
        (HeapType::Abstract(AbstractHeap::NoFunc), HeapType::Index(index)) => sup_types
            .get(usize::try_from(index).ok().unwrap_or(usize::MAX))
            .is_some_and(|ty| matches!(ty.composite, Composite::Func(_))),
        (HeapType::Abstract(_), HeapType::Index(_)) => false,
    }
}

fn abstract_subtype_cross(sub: AbstractHeap, sup: AbstractHeap) -> bool {
    use AbstractHeap::{
        Any, Array, Eq, Extern, Func, I31, NoExn, NoExtern, NoFunc, None as Bottom, Struct,
    };
    sub == sup
        || matches!(
            (sub, sup),
            (Bottom, Any | Eq | I31 | Struct | Array)
                | (Eq | I31 | Struct | Array, Any)
                | (I31 | Struct | Array, Eq)
                | (NoFunc, Func)
                | (NoExtern, Extern)
                | (NoExn, AbstractHeap::Exn)
        )
}

fn composite_subtype_cross(
    sub_types: &[DefType],
    sub_index: u32,
    sup_types: &[DefType],
    sup_index: u32,
    depth: usize,
) -> bool {
    if depth > 128 {
        return false;
    }
    let Some(sub) = sub_types
        .get(usize::try_from(sub_index).ok().unwrap_or(usize::MAX))
        .map(|ty| &ty.composite)
    else {
        return false;
    };
    let Some(sup) = sup_types
        .get(usize::try_from(sup_index).ok().unwrap_or(usize::MAX))
        .map(|ty| &ty.composite)
    else {
        return false;
    };
    match (sub, sup) {
        (Composite::Func(sub), Composite::Func(sup)) => {
            sub.params.len() == sup.params.len()
                && sub.results.len() == sup.results.len()
                && sup
                    .params
                    .iter()
                    .zip(sub.params.iter())
                    .all(|(sup_param, sub_param)| {
                        val_subtype_cross(sup_types, *sup_param, sub_types, *sub_param, depth + 1)
                    })
                && sub
                    .results
                    .iter()
                    .zip(sup.results.iter())
                    .all(|(sub_result, sup_result)| {
                        val_subtype_cross(sub_types, *sub_result, sup_types, *sup_result, depth + 1)
                    })
        }
        // Struct and array values are not in the executable surface yet. For
        // linking purposes their null-bearing reference types still need a
        // conservative structural identity check.
        (Composite::Struct(sub), Composite::Struct(sup)) => {
            sub.fields.len() == sup.fields.len()
                && sub.fields.iter().zip(sup.fields.iter()).all(|(sub, sup)| {
                    sub.mutability == sup.mutability
                        && storage_equal_cross(
                            sub_types,
                            sub.storage,
                            sup_types,
                            sup.storage,
                            depth + 1,
                        )
                })
        }
        (Composite::Array(sub), Composite::Array(sup)) => {
            sub.field.mutability == sup.field.mutability
                && storage_equal_cross(
                    sub_types,
                    sub.field.storage,
                    sup_types,
                    sup.field.storage,
                    depth + 1,
                )
        }
        _ => false,
    }
}

fn storage_equal_cross(
    sub_types: &[DefType],
    sub: StorageType,
    sup_types: &[DefType],
    sup: StorageType,
    depth: usize,
) -> bool {
    match (sub, sup) {
        (StorageType::Val(sub), StorageType::Val(sup)) => {
            val_subtype_cross(sub_types, sub, sup_types, sup, depth)
                && val_subtype_cross(sup_types, sup, sub_types, sub, depth)
        }
        (StorageType::I8, StorageType::I8) | (StorageType::I16, StorageType::I16) => true,
        _ => false,
    }
}

/// Canonical nominal matching for function imports: canonical key identity
/// (alpha-equivalence) or the exporter's declared supertype closure, compared
/// in canonical-key space so recursive types terminate. Composite structures
/// are never matched structurally across modules.
/// Spec: WebAssembly 3.0 §3.4.5 (type matching).
fn func_type_matches_nominal(
    import_module: &Module,
    required_index: u32,
    export_module: &Module,
    actual_index: u32,
) -> bool {
    let to_idx = |index: u32| usize::try_from(index).ok().unwrap_or(usize::MAX);
    let Some(required_ty) = import_module.types.get(to_idx(required_index)) else {
        return false;
    };
    let Some(actual_ty) = export_module.types.get(to_idx(actual_index)) else {
        return false;
    };
    if actual_ty.canon_key == required_ty.canon_key {
        return true;
    }
    let mut pending = actual_ty.supers.clone();
    let mut seen = vec![actual_index];
    while let Some(sup) = pending.pop() {
        if seen.contains(&sup) {
            continue;
        }
        seen.push(sup);
        let Some(sup_ty) = export_module.types.get(to_idx(sup)) else {
            continue;
        };
        if sup_ty.canon_key == required_ty.canon_key {
            return true;
        }
        pending.extend(sup_ty.supers.iter().copied());
    }
    false
}

fn val_invariant_cross(
    import_module: &Module,
    required: ValType,
    export_module: &Module,
    actual: ValType,
) -> bool {
    val_subtype_cross(
        &import_module.types,
        required,
        &export_module.types,
        actual,
        0,
    ) && val_subtype_cross(
        &export_module.types,
        actual,
        &import_module.types,
        required,
        0,
    )
}

fn table_matches(
    import_module: &Module,
    required: &Table,
    export_module: &Module,
    actual: &Table,
) -> bool {
    let required_ref = ValType::Ref(RefType {
        nullable: required.nullable,
        heap: required.heap,
    });
    let actual_ref = ValType::Ref(RefType {
        nullable: actual.nullable,
        heap: actual.heap,
    });
    let maximum_fits = match required.maximum {
        None => true,
        Some(max) => matches!(actual.maximum, Some(actual_max) if actual_max <= max),
    };
    required.kind == actual.kind
        && val_invariant_cross(import_module, required_ref, export_module, actual_ref)
        && maximum_fits
        && actual.maximum.is_none_or(|max| max >= required.minimum)
}

fn global_matches(
    import_module: &Module,
    required: &Global,
    export_module: &Module,
    actual: &Global,
) -> bool {
    if required.ty.mutable != actual.ty.mutable {
        return false;
    }
    if required.ty.mutable {
        val_invariant_cross(import_module, required.ty.ty, export_module, actual.ty.ty)
    } else {
        val_subtype_cross(
            &export_module.types,
            actual.ty.ty,
            &import_module.types,
            required.ty.ty,
            0,
        )
    }
}

impl Module {
    /// Decode and validate `bytes`.
    ///
    /// # Errors
    /// Malformed bytes, validation failures, and features this slice does
    /// not execute.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        parse_module(bytes)
    }

    /// Imported entities in binary import-section order.
    #[must_use]
    pub fn import_entries(&self) -> &[Import] {
        &self.imports
    }

    /// Exported entities in binary export-section order.
    #[must_use]
    pub fn export_entries(&self) -> &[Export] {
        &self.exports
    }

    /// Type of an imported function as `(params, results)`.
    #[must_use]
    pub fn imported_func_type(&self, import: &Import) -> Option<(Vec<ValType>, Vec<ValType>)> {
        if import.kind != ImportKind::Func {
            return None;
        }
        let func = self.funcs.get(usize::try_from(import.index).ok()?)?;
        let ty = type_func(&self.types, func.type_index)?;
        Some((ty.params.clone(), ty.results.clone()))
    }

    /// Mutability and value type of an imported global.
    #[must_use]
    pub fn imported_global_type(&self, import: &Import) -> Option<GlobalType> {
        if import.kind != ImportKind::Global {
            return None;
        }
        self.globals
            .get(usize::try_from(import.index).ok()?)
            .map(|global| global.ty)
    }

    /// Declared limits of an imported memory as `(minimum, maximum)` pages.
    #[must_use]
    pub fn imported_memory_limits(&self, import: &Import) -> Option<(u64, Option<u64>)> {
        if import.kind != ImportKind::Memory {
            return None;
        }
        self.memories
            .get(usize::try_from(import.index).ok()?)
            .map(|memory| (memory.ty.minimum, memory.ty.maximum))
    }

    /// Declared limits and element type of an imported table.
    #[must_use]
    pub fn imported_table_type(
        &self,
        import: &Import,
    ) -> Option<(u64, Option<u64>, ValType, bool)> {
        if import.kind != ImportKind::Table {
            return None;
        }
        self.tables
            .get(usize::try_from(import.index).ok()?)
            .map(|table| {
                (
                    table.minimum,
                    table.maximum,
                    ValType::Ref(RefType {
                        nullable: table.nullable,
                        heap: table.heap,
                    }),
                    table.table64,
                )
            })
    }

    /// Declared limits of an exported memory as `(minimum, maximum)` pages.
    #[must_use]
    pub fn exported_memory_limits(&self, name: &str) -> Option<(u64, Option<u64>)> {
        let export = self
            .exports
            .iter()
            .find(|export| export.name == name && export.kind == ExportKind::Memory)?;
        let memory = self.memories.get(usize::try_from(export.index).ok()?)?;
        Some((memory.ty.minimum, memory.ty.maximum))
    }

    /// Declared limits of an exported table as `(minimum, maximum)` elements.
    #[must_use]
    pub fn exported_table_limits(&self, name: &str) -> Option<(u64, Option<u64>)> {
        let export = self
            .exports
            .iter()
            .find(|export| export.name == name && export.kind == ExportKind::Table)?;
        let table = self.tables.get(usize::try_from(export.index).ok()?)?;
        Some((table.minimum, table.maximum))
    }

    /// Whether one export from this module satisfies an import declared by
    /// another module. Indexed type identity across modules is intentionally
    /// conservative here: indexed heap types must use the same type index.
    ///
    /// Spec: WebAssembly 3.0 §3.4.2 (Import matching).
    #[must_use]
    pub fn export_satisfies_import(&self, import_module: &Module, import: &Import) -> bool {
        let Some(export) = self
            .exports
            .iter()
            .find(|export| export.name == import.name)
        else {
            return false;
        };
        if export.kind != export_kind_for_import(import.kind) {
            return false;
        }
        match import.kind {
            ImportKind::Func => {
                let Some(required_index) = import_module
                    .funcs
                    .get(usize::try_from(import.index).ok().unwrap_or(usize::MAX))
                    .map(|func| func.type_index)
                else {
                    return false;
                };
                let Some(actual_index) = self
                    .funcs
                    .get(usize::try_from(export.index).ok().unwrap_or(usize::MAX))
                    .map(|func| func.type_index)
                else {
                    return false;
                };
                if type_func(&import_module.types, required_index).is_none()
                    || type_func(&self.types, actual_index).is_none()
                {
                    return false;
                }
                func_type_matches_nominal(import_module, required_index, self, actual_index)
            }
            ImportKind::Memory => {
                let Some(required) = import_module
                    .memories
                    .get(usize::try_from(import.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                let Some(actual) = self
                    .memories
                    .get(usize::try_from(export.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                {
                    let maximum_fits = match required.ty.maximum {
                        None => true,
                        Some(max) => {
                            matches!(actual.ty.maximum, Some(actual_max) if actual_max <= max)
                        }
                    };
                    maximum_fits
                        && actual
                            .ty
                            .maximum
                            .is_none_or(|max| max >= required.ty.minimum)
                }
            }
            ImportKind::Table => {
                let Some(required) = import_module
                    .tables
                    .get(usize::try_from(import.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                let Some(actual) = self
                    .tables
                    .get(usize::try_from(export.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                table_matches(import_module, required, self, actual)
            }
            ImportKind::Global => {
                let Some(required) = import_module
                    .globals
                    .get(usize::try_from(import.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                let Some(actual) = self
                    .globals
                    .get(usize::try_from(export.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                global_matches(import_module, required, self, actual)
            }
            ImportKind::Tag => {
                let Some(required_index) = import_module
                    .tags
                    .get(usize::try_from(import.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                let Some(actual_index) = self
                    .tags
                    .get(usize::try_from(export.index).ok().unwrap_or(usize::MAX))
                else {
                    return false;
                };
                // Tag types are generative: import compatibility is exact
                // canonical identity, never structural subtyping.
                import_module
                    .types
                    .get(usize::try_from(*required_index).ok().unwrap_or(usize::MAX))
                    .zip(
                        self.types
                            .get(usize::try_from(*actual_index).ok().unwrap_or(usize::MAX)),
                    )
                    .is_some_and(|(required, actual)| required.canon_key == actual.canon_key)
            }
        }
    }

    /// The definition type of a function's type index, carrying canonical identity.
    pub(crate) fn func_def_type(&self, index: u32) -> Option<&DefType> {
        let func = self.funcs.get(to_index(index).ok()?)?;
        self.types.get(to_index(func.type_index).ok()?)
    }

    pub(crate) fn func_type(&self, index: u32) -> Result<&FuncType, Error> {
        let func = self
            .funcs
            .get(to_index(index)?)
            .ok_or(Error::invalid("function index"))?;
        match self
            .types
            .get(to_index(func.type_index)?)
            .map(|ty| &ty.composite)
        {
            Some(Composite::Func(func_ty)) => Ok(func_ty),
            Some(_) => Err(Error::invalid("function type")),
            None => Err(Error::invalid("type index")),
        }
    }

    pub(crate) fn struct_type(&self, index: u32) -> Result<&StructType, Error> {
        match self.types.get(to_index(index)?).map(|ty| &ty.composite) {
            Some(Composite::Struct(struct_ty)) => Ok(struct_ty),
            Some(_) => Err(Error::invalid("struct type")),
            None => Err(Error::invalid("type index")),
        }
    }
}

pub(crate) fn to_index(index: u32) -> Result<usize, Error> {
    usize::try_from(index).map_err(|_| Error::invalid("index"))
}

const SECTION_ORDER: [u8; 13] = [1, 2, 3, 4, 5, 13, 6, 7, 8, 9, 12, 10, 11];

/// Reference-decoder end-of-input diagnostic; see binary.rs.
const END_OF_INPUT: &str = "unexpected end of section or function";

fn parse_module(bytes: &[u8]) -> Result<Module, Error> {
    let mut reader = Reader::new(bytes);
    if bytes.len() < 4 {
        return Err(Error::malformed(0, "unexpected end"));
    }
    let magic = reader
        .take(4)
        .map_err(|_| Error::malformed(0, "unexpected end"))?;
    if magic != b"\0asm" {
        return Err(Error::malformed(0, "magic"));
    }
    let version = reader
        .take(4)
        .map_err(|_| Error::malformed(4, "unexpected end"))?;
    if version != [1, 0, 0, 0] {
        return Err(Error::malformed(4, "version"));
    }

    let mut module = Module {
        types: Vec::new(),
        funcs: Vec::new(),
        tables: Vec::new(),
        memories: Vec::new(),
        globals: Vec::new(),
        elements: Vec::new(),
        data: Vec::new(),
        data_count: None,
        extra_bodies: 0,
        tags: Vec::new(),
        exports: Vec::new(),
        imports: Vec::new(),
        start: None,
        const_exprs: Vec::new(),
        refs: BTreeSet::new(),
    };
    let mut cursor = 0usize;

    // Spec: WebAssembly 3.0 §5.5. Sections are parsed from the whole remaining
    // stream — the declared size bounds nothing while decoding. Only after the
    // content is decoded is the cursor compared against the declared end, so a
    // truncated integer inside an undersized section still overreads into the
    // bytes that follow it, exactly like the reference decoder.
    while !reader.is_empty() {
        let offset = reader.abs();
        let id = reader.u8()?;
        let size = reader.vec_len()?;
        let start = reader.abs();
        let end = start
            .checked_add(size)
            .ok_or(Error::malformed(offset, "section size"))?;
        if id != 0 {
            let Some(pos) = SECTION_ORDER.iter().position(|item| *item == id) else {
                return Err(Error::malformed(offset, "section id"));
            };
            if pos < cursor {
                return Err(Error::malformed(offset, "section order"));
            }
            cursor = pos + 1;
        }
        match id {
            0 => {
                let _name = reader.name()?;
                let consumed = reader.abs() - start;
                if consumed > size {
                    return Err(Error::malformed(start, END_OF_INPUT));
                }
                reader.take(size - consumed)?;
            }
            1 => parse_types(&mut reader, &mut module.types)?,
            2 => parse_imports(&mut reader, &mut module)?,
            3 => parse_functions(&mut reader, &mut module)?,
            4 => parse_tables(&mut reader, &mut module)?,
            5 => parse_memories(&mut reader, &mut module)?,
            13 => parse_tags(&mut reader, &mut module)?,
            6 => parse_globals(&mut reader, &mut module)?,
            7 => parse_exports(&mut reader, &mut module)?,
            8 => parse_start(&mut reader, &mut module)?,
            9 => parse_elements(&mut reader, &mut module)?,
            10 => parse_code(&mut reader, &mut module)?,
            11 => parse_data(&mut reader, &mut module)?,
            12 => parse_data_count(&mut reader, &mut module)?,
            _ => return Err(Error::malformed(offset, "section id")),
        }
        if reader.abs() != end {
            return Err(Error::malformed(start, "section size mismatch"));
        }
    }

    if module.extra_bodies != 0
        || module
            .funcs
            .iter()
            .any(|func| matches!(func.kind, FuncKind::Pending))
    {
        return Err(Error::malformed(0, "function body count"));
    }
    // Section 12 is optional. Compare only a present count, after data is decoded.
    // No data section leaves `data` empty, so a declared 0 matches and 1 does not.
    if let Some(declared) = module.data_count {
        if to_index(declared)? != module.data.len() {
            return Err(Error::malformed(0, "data count"));
        }
    }
    // Spec: WebAssembly 3.0 §5.5.15. Without a data count section no function
    // may reference data segments at all — `memory.init` and `data.drop` are
    // malformed outright, since their indices cannot be checked before use.
    if module.data_count.is_none() {
        for func in &module.funcs {
            let FuncKind::Defined(body) = &func.kind else {
                continue;
            };
            if body
                .ops
                .iter()
                .any(|op| matches!(op, Op::MemoryInit { .. } | Op::DataDrop { .. }))
            {
                return Err(Error::malformed(0, "data count section required"));
            }
        }
    }
    // Code precedes the data section, so `memory.init` indices are checked here.
    // `table.init` element indices are checked after the element section is decoded.
    check_data_indices(&module.funcs, module.data.len())?;
    check_elem_indices(
        &module.types,
        &module.funcs,
        &module.elements,
        &module.tables,
    )?;
    check_nonnull_tables(&module)?;
    Ok(module)
}

/// Spec: WebAssembly 3.0 §5.5.15. The payload is one `u32`, the number of
/// data segments.
///
/// The section is optional. Bytes after that integer are left for `expect_empty`.
fn parse_data_count(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    module.data_count = Some(reader.u32()?);
    Ok(())
}

/// Spec: WebAssembly 3.0 tag section. Each tag is attribute `0x00` and a type
/// index. The type is a function type with no results.
///
/// An empty vector is a valid section. A later section is `"section order"`.
fn parse_tags(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    for _ in 0..count {
        let offset = reader.abs();
        let attribute = reader.u8()?;
        if attribute != 0x00 {
            return Err(Error::malformed(offset, "tag attribute"));
        }
        let type_index = reader.u32()?;
        define_tag(module, type_index)?;
    }
    Ok(())
}

fn define_tag(module: &mut Module, type_index: u32) -> Result<(), Error> {
    let func = match module
        .types
        .get(to_index(type_index)?)
        .map(|ty| &ty.composite)
    {
        Some(Composite::Func(func)) => func,
        Some(_) => return Err(Error::invalid("function type")),
        None => return Err(Error::invalid("type index")),
    };
    // The exception-handling grammar restricts tag result types to empty,
    // but the stack-switching extension uses result types to type the values
    // a resumed continuation receives. Payloads are type-agnostic values at
    // runtime, so both forms execute uniformly.
    let _ = func;
    module.tags.push(type_index);
    Ok(())
}

/// Spec: WebAssembly 3.0 §5.5.11. The payload is one function index.
///
/// The index must name a function whose type has no parameters and no results.
/// Bytes after that index are left for `expect_empty`.
fn parse_start(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let index = reader.u32()?;
    let func = module.func_type(index)?;
    if !func.params.is_empty() || !func.results.is_empty() {
        return Err(Error::invalid("start function"));
    }
    module.start = Some(index);
    Ok(())
}

/// Spec: WebAssembly 3.0 §5.3. Type-form tags are signed 7-bit LEB128
/// integers. Every valid tag is a single byte; a continuation bit means the
/// encoding needs a second byte and is therefore malformed upstream with
/// `"integer representation too long"`.
fn type_tag(reader: &mut Reader<'_>) -> Result<u8, Error> {
    let offset = reader.abs();
    let tag = reader.u8()?;
    if tag & 0x80 != 0 {
        return Err(Error::malformed(offset, "integer representation too long"));
    }
    Ok(tag)
}

fn parse_types(reader: &mut Reader<'_>, types: &mut Vec<DefType>) -> Result<(), Error> {
    let count = reader.vec_len()?;
    let mut groups = Vec::new();
    for _ in 0..count {
        parse_rectype(reader, types, &mut groups)?;
    }
    canonicalize(types, &groups);
    validate_types(types, &groups)
}

fn parse_rectype(
    reader: &mut Reader<'_>,
    types: &mut Vec<DefType>,
    groups: &mut Vec<(u32, u32)>,
) -> Result<(), Error> {
    let offset = reader.abs();
    let tag = type_tag(reader)?;
    let start = u32::try_from(types.len()).map_err(|_| Error::resource("types"))?;
    if tag == 0x4E {
        let count = reader.vec_len()?;
        if count == 0 {
            return Err(Error::malformed(offset, "empty rec group"));
        }
        for _ in 0..count {
            let inner = type_tag(reader)?;
            parse_subtype(reader, types, inner)?;
        }
        groups.push((
            start,
            u32::try_from(count).map_err(|_| Error::resource("types"))?,
        ));
        return Ok(());
    }
    parse_subtype(reader, types, tag)?;
    groups.push((start, 1));
    Ok(())
}

fn parse_subtype(reader: &mut Reader<'_>, types: &mut Vec<DefType>, tag: u8) -> Result<(), Error> {
    match tag {
        0x4F | 0x50 => {
            let is_final = tag == 0x4F;
            let count = reader.vec_len()?;
            if count > 1 {
                return Err(Error::invalid("multiple supertypes"));
            }
            let mut supers = Vec::new();
            if count == 1 {
                let index = reader.u32()?;
                // Forward-use and unknown-type rejection is validation, not
                // parsing: recursive groups name siblings not yet parsed.
                supers.push(index);
            }
            let composite = parse_composite(reader)?;
            types.push(DefType {
                is_final,
                supers,
                composite,
                canon: 0,
                canon_key: Box::from(""),
            });
            Ok(())
        }
        0x5D..=0x60 => {
            let composite = parse_composite_tag(reader, tag)?;
            types.push(DefType {
                is_final: true,
                supers: Vec::new(),
                composite,
                canon: 0,
                canon_key: Box::from(""),
            });
            Ok(())
        }
        _ => Err(Error::malformed(reader.abs(), "type")),
    }
}

fn parse_composite(reader: &mut Reader<'_>) -> Result<Composite, Error> {
    let tag = type_tag(reader)?;
    parse_composite_tag(reader, tag)
}

fn parse_composite_tag(reader: &mut Reader<'_>, tag: u8) -> Result<Composite, Error> {
    match tag {
        0x5E => Ok(Composite::Array(ArrayType {
            field: parse_field(reader)?,
        })),
        0x5F => {
            let count = reader.vec_len()?;
            let mut fields = Vec::new();
            fields
                .try_reserve(count)
                .map_err(|_| Error::resource("struct fields"))?;
            for _ in 0..count {
                fields.push(parse_field(reader)?);
            }
            Ok(Composite::Struct(StructType { fields }))
        }
        0x60 => Ok(Composite::Func(FuncType {
            params: parse_result(reader)?,
            results: parse_result(reader)?,
        })),
        0x5D => Ok(Composite::Cont(reader.u32()?)),
        _ => Err(Error::malformed(reader.abs(), "composite type")),
    }
}

fn parse_field(reader: &mut Reader<'_>) -> Result<FieldType, Error> {
    let storage = parse_storage(reader)?;
    let mutability = parse_mut(reader)?;
    Ok(FieldType {
        mutability,
        storage,
    })
}

fn parse_storage(reader: &mut Reader<'_>) -> Result<StorageType, Error> {
    let offset = reader.abs();
    let tag = reader.u8()?;
    match tag {
        0x77 => Ok(StorageType::I16),
        0x78 => Ok(StorageType::I8),
        _ => {
            let val = parse_valtype_tag(reader, offset, tag)?;
            Ok(StorageType::Val(val))
        }
    }
}

fn parse_mut(reader: &mut Reader<'_>) -> Result<Mutability, Error> {
    match reader.u8()? {
        0x00 => Ok(Mutability::Const),
        0x01 => Ok(Mutability::Var),
        _ => Err(Error::malformed(reader.abs(), "malformed mutability")),
    }
}

fn parse_result(reader: &mut Reader<'_>) -> Result<Vec<ValType>, Error> {
    let count = reader.vec_len()?;
    let mut values = Vec::new();
    values
        .try_reserve(count)
        .map_err(|_| Error::resource("result type"))?;
    for _ in 0..count {
        values.push(parse_valtype(reader)?);
    }
    Ok(values)
}

pub(crate) fn parse_valtype(reader: &mut Reader<'_>) -> Result<ValType, Error> {
    let offset = reader.abs();
    let tag = type_tag(reader)?;
    parse_valtype_tag(reader, offset, tag)
}

fn parse_valtype_tag(reader: &mut Reader<'_>, offset: usize, tag: u8) -> Result<ValType, Error> {
    match tag {
        0x7F => Ok(ValType::I32),
        0x7E => Ok(ValType::I64),
        0x7D => Ok(ValType::F32),
        0x7C => Ok(ValType::F64),
        0x7B => Ok(ValType::V128),
        0x63 => Ok(ValType::Ref(RefType {
            nullable: true,
            heap: parse_heap(reader)?,
        })),
        0x64 => Ok(ValType::Ref(RefType {
            nullable: false,
            heap: parse_heap(reader)?,
        })),
        0x68..=0x75 => Ok(ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Abstract(
                abstract_heap(tag).ok_or(Error::malformed(offset, "valtype"))?,
            ),
        })),
        _ => Err(Error::malformed(offset, "valtype")),
    }
}

pub(crate) fn parse_heap(reader: &mut Reader<'_>) -> Result<HeapType, Error> {
    let offset = reader.abs();
    let value = reader.s33()?;
    if value >= 0 {
        let index = u32::try_from(value).map_err(|_| Error::malformed(offset, "heap type"))?;
        return Ok(HeapType::Index(index));
    }
    if reader.abs() - offset > 1 {
        return Err(Error::malformed(offset, "integer representation too long"));
    }
    let heap = match value {
        -12 => AbstractHeap::NoExn,
        -13 => AbstractHeap::NoFunc,
        -14 => AbstractHeap::NoExtern,
        -15 => AbstractHeap::None,
        -16 => AbstractHeap::Func,
        -17 => AbstractHeap::Extern,
        -18 => AbstractHeap::Any,
        -19 => AbstractHeap::Eq,
        -20 => AbstractHeap::I31,
        -21 => AbstractHeap::Struct,
        -22 => AbstractHeap::Array,
        -23 => AbstractHeap::Exn,
        -24 => AbstractHeap::Cont,
        -11 => AbstractHeap::NoCont,
        _ => return Err(Error::malformed(offset, "heap type")),
    };
    Ok(HeapType::Abstract(heap))
}

fn abstract_heap(tag: u8) -> Option<AbstractHeap> {
    Some(match tag {
        0x69 => AbstractHeap::Exn,
        0x6A => AbstractHeap::Array,
        0x6B => AbstractHeap::Struct,
        0x6C => AbstractHeap::I31,
        0x6D => AbstractHeap::Eq,
        0x6E => AbstractHeap::Any,
        0x6F => AbstractHeap::Extern,
        0x70 => AbstractHeap::Func,
        0x71 => AbstractHeap::None,
        0x72 => AbstractHeap::NoExtern,
        0x73 => AbstractHeap::NoFunc,
        0x74 => AbstractHeap::NoExn,
        0x68 => AbstractHeap::Cont,
        0x75 => AbstractHeap::NoCont,
        _ => return None,
    })
}

/// Parse one memory type.
///
/// Spec: WebAssembly 3.0 §5.3.9 (Limits) and §5.3.12 (Memory Types). Core
/// 3.0 encodes i32 memories with flags `0x00` and `0x01`; flags `0x04` and
/// `0x05` are the memory64 grammar productions and are outside ae-wasm's
/// supported i32-memory subset. All other flags are malformed in core 3.0.
fn parse_memtype(reader: &mut Reader<'_>) -> Result<MemType, Error> {
    let offset = reader.abs();
    let flags = reader.u8()?;
    if flags > 0x0F {
        return Err(Error::malformed(offset, "malformed limits flags"));
    }
    let memory64 = flags & 0x04 != 0;
    let shared = flags & 0x02 != 0;
    let has_max = flags & 0x01 != 0;
    let min = reader.u64()?;
    let max = if has_max { Some(reader.u64()?) } else { None };
    if shared && max.is_none() {
        return Err(Error::invalid("shared memory must have maximum"));
    }
    // Custom-page-sizes proposal: bit 3 encodes a page-size exponent as a
    // u32 LEB; the page size is two to that power.
    let pagesize = if flags & 0x08 != 0 {
        let exponent = reader.u32()?;
        // The grammar bounds the exponent below 64; the `u32` page-size
        // field additionally cannot represent exponents 32 and above.
        let Some(size) = 1u32.checked_shl(exponent) else {
            return Err(Error::malformed(offset, "invalid custom page size"));
        };
        size
    } else {
        65_536
    };
    check_memory_limits_pagesize(min, max, memory64, pagesize).map(|ty| MemType { shared, ..ty })
}

fn parse_globaltype(reader: &mut Reader<'_>, types: &[DefType]) -> Result<GlobalType, Error> {
    let ty = parse_valtype(reader)?;
    check_valtype_heap(types, ty)?;
    let mutable = match parse_mut(reader)? {
        Mutability::Var => true,
        Mutability::Const => false,
    };
    // Non-null exnref globals are outside the supported initializer subset.
    if !executable_type(types, ty) {
        return Err(Error::unsupported("non-integer global"));
    }
    Ok(GlobalType { mutable, ty })
}

fn require_executable_func(types: &[DefType], index: u32) -> Result<(), Error> {
    let ty = types
        .get(to_index(index)?)
        .ok_or(Error::invalid("type index"))?;
    let Composite::Func(func) = &ty.composite else {
        return Err(Error::invalid("function type"));
    };
    if func
        .params
        .iter()
        .chain(func.results.iter())
        .any(|ty| !executable_type(types, *ty))
    {
        return Err(Error::unsupported("non-integer function"));
    }
    Ok(())
}

fn parse_imports(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    for _ in 0..count {
        let module_name = reader.name()?;
        let import_name = reader.name()?;
        let offset = reader.abs();
        match reader.u8()? {
            0x00 => {
                let type_index = reader.u32()?;
                require_executable_func(&module.types, type_index)?;
                let index =
                    u32::try_from(module.funcs.len()).map_err(|_| Error::resource("functions"))?;
                module.funcs.push(Func {
                    type_index,
                    kind: FuncKind::Import,
                });
                module.imports.push(Import {
                    module: module_name.clone(),
                    name: import_name.clone(),
                    kind: ImportKind::Func,
                    index,
                });
            }
            0x01 => parse_table_import(reader, module, &module_name, &import_name)?,
            0x02 => {
                let ty = parse_memtype(reader)?;
                let index = u32::try_from(module.memories.len())
                    .map_err(|_| Error::resource("memories"))?;
                module.memories.push(Memory { ty, imported: true });
                module.imports.push(Import {
                    module: module_name.clone(),
                    name: import_name.clone(),
                    kind: ImportKind::Memory,
                    index,
                });
            }
            0x03 => {
                let ty = parse_globaltype(reader, &module.types)?;
                let index =
                    u32::try_from(module.globals.len()).map_err(|_| Error::resource("globals"))?;
                module.globals.push(Global {
                    ty,
                    imported: true,
                    init: GlobalInit::Import,
                });
                module.imports.push(Import {
                    module: module_name.clone(),
                    name: import_name.clone(),
                    kind: ImportKind::Global,
                    index,
                });
            }
            0x04 => {
                let offset = reader.abs();
                let attribute = reader.u8()?;
                if attribute != 0x00 {
                    return Err(Error::malformed(offset, "tag attribute"));
                }
                let type_index = reader.u32()?;
                let index = u32::try_from(module.tags.len()).map_err(|_| Error::resource("tag"))?;
                define_tag(module, type_index)?;
                module.imports.push(Import {
                    module: module_name.clone(),
                    name: import_name.clone(),
                    kind: ImportKind::Tag,
                    index,
                });
            }
            _ => return Err(Error::malformed(offset, "import kind")),
        }
    }
    Ok(())
}

fn parse_functions(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    for _ in 0..count {
        let type_index = reader.u32()?;
        require_executable_func(&module.types, type_index)?;
        module.funcs.push(Func {
            type_index,
            kind: FuncKind::Pending,
        });
    }
    Ok(())
}

fn parse_tables(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    module
        .tables
        .try_reserve(count)
        .map_err(|_| Error::resource("tables"))?;
    for _ in 0..count {
        let table = parse_table(reader, false, module)?;
        module.tables.push(table);
    }
    Ok(())
}

/// A table type is a reftype, then limits.
///
/// Spec: WebAssembly 3.0 §5.3.6. `0x70` is nullable funcref. `0x6F` is nullable
/// externref. `0x63` then a heap type is `(ref null ht)`. `0x64` then a heap
/// type is `(ref ht)`. Only func (`-16`) and extern (`-17`) are accepted.
/// Eq, struct, array, exn, and type indices stay `"table type"`.
fn parse_table(
    reader: &mut Reader<'_>,
    imported: bool,
    module: &mut Module,
) -> Result<Table, Error> {
    let first = reader.u8()?;
    let with_init = first == 0x40;
    if with_init {
        if imported {
            return Err(Error::unsupported("table type"));
        }
        if reader.u8()? != 0x00 {
            return Err(Error::malformed(reader.abs(), "table type"));
        }
    }
    let reftype_first = if with_init { reader.u8()? } else { first };
    let (kind, nullable, heap) = parse_table_reftype(reftype_first, reader, &module.types)?;
    let flags_at = reader.abs();
    let flags = reader.u8()?;
    if flags & 0xFA != 0 {
        return Err(Error::malformed(flags_at, "malformed limits flags"));
    }
    if flags & 0x02 != 0 {
        return Err(Error::unsupported("shared table"));
    }
    let table64 = flags & 0x04 != 0;
    let minimum = reader.u64()?;
    let maximum = if flags & 0x01 != 0 {
        let maximum = reader.u64()?;
        if minimum > maximum {
            return Err(Error::invalid("table maximum"));
        }
        Some(maximum)
    } else {
        None
    };
    let init = if with_init {
        let ty = GlobalType {
            mutable: false,
            ty: ValType::Ref(RefType { nullable, heap }),
        };
        Some(parse_global_init(reader, module, ty, false)?)
    } else {
        None
    };
    Ok(Table {
        minimum,
        maximum,
        table64,
        imported,
        kind,
        nullable,
        heap,
        init,
    })
}
fn parse_table_reftype(
    first: u8,
    reader: &mut Reader<'_>,
    types: &[DefType],
) -> Result<(ElemKind, bool, HeapType), Error> {
    match first {
        0x70 => Ok((ElemKind::Func, true, HeapType::Abstract(AbstractHeap::Func))),
        0x6F => Ok((
            ElemKind::Extern,
            true,
            HeapType::Abstract(AbstractHeap::Extern),
        )),
        0x63 => parse_table_heap(reader, true, types),
        0x64 => parse_table_heap(reader, false, types),
        // Nullable shorthands for the remaining abstract heaps share the
        // reference-type byte encoding. Each maps to its nullable abstract
        // heap; the storage class follows the heap's hierarchy.
        0x69 | 0x6A | 0x6B | 0x6C | 0x6D | 0x6E | 0x71 | 0x72 | 0x73 | 0x74 => {
            let Some(heap) = abstract_heap(first) else {
                return Err(Error::unsupported("table type"));
            };
            Ok((
                storage_kind(types, HeapType::Abstract(heap)),
                true,
                HeapType::Abstract(heap),
            ))
        }
        _ => Err(Error::unsupported("table type")),
    }
}

fn parse_table_heap(
    reader: &mut Reader<'_>,
    nullable: bool,
    types: &[DefType],
) -> Result<(ElemKind, bool, HeapType), Error> {
    let value = reader.s33()?;
    let heap = if value >= 0 {
        let index = u32::try_from(value).map_err(|_| Error::unsupported("table type"))?;
        HeapType::Index(index)
    } else {
        match value {
            -12 => HeapType::Abstract(AbstractHeap::NoExn),
            -13 => HeapType::Abstract(AbstractHeap::NoFunc),
            -14 => HeapType::Abstract(AbstractHeap::NoExtern),
            -15 => HeapType::Abstract(AbstractHeap::None),
            -16 => HeapType::Abstract(AbstractHeap::Func),
            -17 => HeapType::Abstract(AbstractHeap::Extern),
            -18 => HeapType::Abstract(AbstractHeap::Any),
            -19 => HeapType::Abstract(AbstractHeap::Eq),
            -20 => HeapType::Abstract(AbstractHeap::I31),
            -21 => HeapType::Abstract(AbstractHeap::Struct),
            -22 => HeapType::Abstract(AbstractHeap::Array),
            -23 => HeapType::Abstract(AbstractHeap::Exn),
            _ => return Err(Error::malformed(reader.abs(), "heap type")),
        }
    };
    let ty = ValType::Ref(RefType { nullable, heap });
    check_valtype_heap(types, ty)?;
    // Non-executable heaps are still represented: validation must see the
    // real table type so element and indirect-call mismatches fire before the
    // unsupported-feature rejection, which happens after validation.
    Ok((storage_kind(types, heap), nullable, heap))
}

/// The runtime storage class of a table or segment heap type. Function
/// hierarchies store store-wide function addresses, extern hierarchies store
/// host identities, and every internal or exception heap stores typed values.
fn storage_kind(types: &[DefType], heap: HeapType) -> ElemKind {
    if func_heap(types, heap) {
        ElemKind::Func
    } else if matches!(
        heap,
        HeapType::Abstract(AbstractHeap::Extern | AbstractHeap::NoExtern)
    ) {
        ElemKind::Extern
    } else {
        ElemKind::Refs
    }
}

/// Spec: WebAssembly 3.0 §5.5.5 (Imports). Nullable funcref and externref tables are supported.
fn parse_table_import(
    reader: &mut Reader<'_>,
    module: &mut Module,
    module_name: &str,
    import_name: &str,
) -> Result<(), Error> {
    let table = parse_table(reader, true, module)?;
    let index = u32::try_from(module.tables.len()).map_err(|_| Error::resource("tables"))?;
    module.tables.push(table);
    module.imports.push(Import {
        module: module_name.to_string(),
        name: import_name.to_string(),
        kind: ImportKind::Table,
        index,
    });
    Ok(())
}

/// The indexed table must exist and store `kind`. A missing table uses `missing`.
///
/// A nullable segment can write null, so it does not match a non-null table.
/// A non-null segment may initialize a nullable table.
fn require_table_elem(
    module: &Module,
    index: u32,
    kind: ElemKind,
    heap: HeapType,
    nullable: bool,
    missing: &'static str,
) -> Result<(), Error> {
    let table = module
        .tables
        .get(to_index(index)?)
        .ok_or(Error::invalid(missing))?;
    let segment_ty = ValType::Ref(RefType { nullable, heap });
    let table_ty = ValType::Ref(RefType {
        nullable: table.nullable,
        heap: table.heap,
    });
    if table.kind != kind || !val_subtype(&module.types, segment_ty, table_ty) {
        return Err(Error::invalid("type mismatch"));
    }
    Ok(())
}

/// A defined non-null table has no default value and therefore must carry an
/// explicit initializer. Imported tables are already initialized by their
/// defining instance or host.
fn check_nonnull_tables(module: &Module) -> Result<(), Error> {
    for table in &module.tables {
        if !table.nullable && !table.imported && table.init.is_none() {
            return Err(Error::invalid("type mismatch"));
        }
    }
    Ok(())
}

/// Prefix `0x00` is active on table 0. Prefix `0x01` is passive funcref and
/// does not require a table. It is stored and copied only by `table.init`.
/// Prefix `0x02` selects an existing table.
/// Prefix `0x03` is declarative. It is not copied. `table.init` and `elem.drop`
/// reject it. Prefix `0x04` is active on table 0. Each init expression is
/// `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref. Prefix `0x05` is a passive segment of
/// those expressions or of nullable externref expressions. Prefix `0x06` selects an existing table of the same element type. Prefix `0x07` is declarative. It is not copied.
/// `table.init` and `elem.drop` reject it. `ref.null` writes a null slot. An
/// element offset `ref.null` stays unsupported.
fn parse_elements(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    module
        .elements
        .try_reserve(count)
        .map_err(|_| Error::resource("elements"))?;
    for _ in 0..count {
        let offset = reader.abs();
        match reader.u32()? {
            0x00 => parse_active_elem(reader, module)?,
            0x01 => parse_passive_elem(reader, module)?,
            0x02 => parse_indexed_active_elem(reader, module)?,
            0x03 => parse_declarative_elem(reader, module)?,
            0x04 => parse_expr_active_elem(reader, module)?,
            0x05 => parse_expr_passive_elem(reader, module)?,
            0x06 => parse_expr_indexed_active_elem(reader, module)?,
            0x07 => parse_expr_declarative_elem(reader, module)?,
            _ => return Err(Error::malformed(offset, "element segment")),
        }
        let declared = module
            .elements
            .last()
            .map(|segment| {
                segment
                    .funcs
                    .iter()
                    .filter_map(|item| match item {
                        ElemItem::Func(Some(index)) => Some(*index),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for index in declared {
            module.refs.insert(index);
        }
    }
    Ok(())
}

/// Expected type of an active element segment's offset expression: `i64`
/// when the target table has a 64-bit index type, `i32` otherwise. Unknown
/// tables fall back to `i32` so the existing diagnostic precedence is
/// unchanged.
fn elem_offset_type(module: &Module, table: u32) -> ValType {
    let is64 = module
        .tables
        .get(to_index(table).unwrap_or(usize::MAX))
        .is_some_and(|tab| tab.table64);
    if is64 { ValType::I64 } else { ValType::I32 }
}

fn parse_active_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let offset = parse_elem_offset(reader, module, elem_offset_type(module, 0))?;
    let funcs = read_elem_funcs(reader, module)?;
    require_table_elem(
        module,
        0,
        ElemKind::Func,
        HeapType::Abstract(AbstractHeap::Func),
        false,
        "unknown table",
    )?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Active { table: 0, offset },
        kind: ElemKind::Func,
        heap: HeapType::Abstract(AbstractHeap::Func),
        nullable: false,
        funcs,
    });
    Ok(())
}

fn parse_passive_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let offset = reader.abs();
    if reader.u8()? != 0x00 {
        return Err(Error::malformed(offset, "element kind"));
    }
    let funcs = read_elem_funcs(reader, module)?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Passive,
        kind: ElemKind::Func,
        heap: HeapType::Abstract(AbstractHeap::Func),
        nullable: false,
        funcs,
    });
    Ok(())
}

/// Prefix `0x03`: `elemkind`, then function indices. Not copied into a table.
///
/// Spec: WebAssembly 3.0 element segment `0x03 elemkind:byte funcidx*:vec(funcidx)`.
/// Elemkind `0x00` is funcref. Any other kind is `"element kind"`. The segment
/// does not require a table.
fn parse_declarative_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let offset = reader.abs();
    if reader.u8()? != 0x00 {
        return Err(Error::malformed(offset, "element kind"));
    }
    let funcs = read_elem_funcs(reader, module)?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Declarative,
        kind: ElemKind::Func,
        heap: HeapType::Abstract(AbstractHeap::Func),
        nullable: false,
        funcs,
    });
    Ok(())
}

/// Prefix `0x02`: `tableidx`, then the same offset as prefix `0x00`, then
/// elemkind and function indices.
///
/// Spec: WebAssembly 3.0 §5.5.12. The index must name an existing table.
/// Elemkind other than `0x00` is `"element kind"`.
fn parse_indexed_active_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let index = reader.u32()?;
    let offset = parse_elem_offset(reader, module, elem_offset_type(module, index))?;
    let kind_at = reader.abs();
    if reader.u8()? != 0x00 {
        return Err(Error::malformed(kind_at, "element kind"));
    }
    let funcs = read_elem_funcs(reader, module)?;
    require_table_elem(
        module,
        index,
        ElemKind::Func,
        HeapType::Abstract(AbstractHeap::Func),
        false,
        "unknown table",
    )?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Active {
            table: index,
            offset,
        },
        kind: ElemKind::Func,
        heap: HeapType::Abstract(AbstractHeap::Func),
        nullable: false,
        funcs,
    });
    Ok(())
}

/// Prefix `0x04`: an i32 offset, then one `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref.
///
/// Spec: WebAssembly 3.0 element segment `0x04 offset:expr init*:vec(expr)`.
/// Active on table 0. `ref.func` is opcode `0xD2` and a function index.
/// `ref.null` is opcode `0xD0` and heap type `-16` (byte `0x70`) and stores a
/// null slot. Any other opcode, including `i32.const`, and any other heap is
/// `"constant expression"`. A bad end uses the same error as
/// `parse_elem_offset`. A second instruction in an item is rejected.
/// The offset may be `i32.add`, `i32.sub`, or `i32.mul`.
/// The segment requires a table. An element offset `ref.null` is not an item.
fn parse_expr_active_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let offset = parse_elem_offset(reader, module, elem_offset_type(module, 0))?;
    let funcs = read_elem_ref_funcs(
        reader,
        module,
        ElemKind::Func,
        HeapType::Abstract(AbstractHeap::Func),
        false,
    )?;
    require_table_elem(
        module,
        0,
        ElemKind::Func,
        HeapType::Abstract(AbstractHeap::Func),
        true,
        "unknown table",
    )?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Active { table: 0, offset },
        kind: ElemKind::Func,
        heap: HeapType::Abstract(AbstractHeap::Func),
        nullable: true,
        funcs,
    });
    Ok(())
}

/// Prefix `0x05`: a funcref byte, then `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref.
///
/// Spec: WebAssembly 3.0 element segment `0x05 reftype:byte init*:vec(expr)`.
/// Passive. It is not copied at instantiation. `table.init` copies the items,
/// including a null, and does not drop the segment. The reference type is
/// nullable funcref `0x70` or `0x63 0x70`, non-null `(ref func)` `0x64 0x70`,
/// nullable externref `0x6F` or `0x63 0x6F`, or non-null `(ref extern)`
/// `0x64 0x6F`. `ref.null` does not initialize a non-null type. Any other heap
/// is `"element type"`. The segment does not require a table. `table.init`
/// checks `kind` against the table.
fn parse_expr_passive_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let (kind, nonnull, heap) = parse_elem_reftype(reader, &module.types)?;
    let funcs = read_elem_ref_funcs(reader, module, kind, heap, nonnull)?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Passive,
        kind,
        heap,
        nullable: !nonnull,
        funcs,
    });
    Ok(())
}

/// Prefix `0x06`: table index, i32 offset, funcref, then expression items.
///
/// Spec: WebAssembly 3.0 element segment
/// `0x06 tableidx:u32 offset:expr reftype:byte init*:vec(expr)`.
/// The index must name an existing table of the same element type.
/// The reference type is nullable funcref `0x70` or `0x63 0x70`, non-null
/// `(ref func)` `0x64 0x70`, nullable externref `0x6F` or `0x63 0x6F`, or
/// non-null `(ref extern)` `0x64 0x6F`. `ref.null` does not initialize a
/// non-null type. Any other heap is `"element type"`. A funcref segment on an
/// externref table, or the reverse, is `"type mismatch"`. A nullable segment
/// does not initialize a non-null table. The segment is dropped after its
/// instantiation copy.
fn parse_expr_indexed_active_elem(
    reader: &mut Reader<'_>,
    module: &mut Module,
) -> Result<(), Error> {
    let index = reader.u32()?;
    let offset = parse_elem_offset(reader, module, elem_offset_type(module, index))?;
    let (kind, nonnull, heap) = parse_elem_reftype(reader, &module.types)?;
    let funcs = read_elem_ref_funcs(reader, module, kind, heap, nonnull)?;
    require_table_elem(module, index, kind, heap, !nonnull, "unknown table")?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Active {
            table: index,
            offset,
        },
        kind,
        heap,
        nullable: !nonnull,
        funcs,
    });
    Ok(())
}

/// Prefix `0x07`: a funcref byte, then `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref.
///
/// Spec: WebAssembly 3.0 element segment `0x07 reftype:byte init*:vec(expr)`.
/// Declarative, the expression form of prefix `0x03`. It is not copied at
/// instantiation. `table.init` and `elem.drop` reject it. The reference type
/// is nullable funcref `0x70` or `0x63 0x70`, non-null `(ref func)` `0x64 0x70`,
/// nullable externref `0x6F` or `0x63 0x6F`, or non-null `(ref extern)`
/// `0x64 0x6F`. `ref.null` does not initialize a non-null type. Any other heap
/// is `"element type"`. The segment does not require a table.
fn parse_expr_declarative_elem(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let (kind, nonnull, heap) = parse_elem_reftype(reader, &module.types)?;
    let funcs = read_elem_ref_funcs(reader, module, kind, heap, nonnull)?;
    module.elements.push(ElemSegment {
        mode: ElemMode::Declarative,
        kind,
        heap,
        nullable: !nonnull,
        funcs,
    });
    Ok(())
}

/// `ref.func`, nullable `ref.null`, and `global.get` for prefixes `0x04`,
/// `0x05`, `0x06`, and `0x07`.
///
/// `0xD2` stores `Func(Some(index))` on a funcref segment and is rejected on
/// an externref segment. `0xD0` with heap type `-16` (byte `0x70`) stores
/// `Func(None)` only for a nullable funcref segment. `0xD0` with heap type
/// `-17` (byte `0x6F`) stores `ExternNull` on an externref segment. A non-null
/// segment rejects `ref.null`. `0x23` stores `Global` when that global is
/// immutable and has the segment's exact reference type. A mutable global,
/// the other reference type, a numeric global, and a missing global are
/// `"constant global"`. Any other opcode, and any other heap, is
/// `"constant expression"`. Prefix `0x04` is always nullable funcref. An
/// element offset still uses `parse_elem_offset`, so `ref.null` there stays
/// `"constant expression"`.
fn elem_ref_type(heap: HeapType, nullable: bool) -> ValType {
    ValType::Ref(RefType { nullable, heap })
}

fn read_elem_ref_funcs(
    reader: &mut Reader<'_>,
    module: &mut Module,
    kind: ElemKind,
    heap: HeapType,
    nonnull: bool,
) -> Result<Vec<ElemItem>, Error> {
    let count = reader.vec_len()?;
    let mut funcs = Vec::new();
    funcs
        .try_reserve(count)
        .map_err(|_| Error::resource("elements"))?;
    for _ in 0..count {
        scan_const_expr(reader)?;
        funcs.push(read_elem_item(reader, module, kind, heap, nonnull)?);
    }
    Ok(funcs)
}

/// Parse one element item as a typed constant expression. Items evaluate once
/// at instantiation, so any constant instruction the GC type system admits is
/// valid here — numeric constants, `global.get` of immutable globals,
/// reference constructors, and the extended-const arithmetic operators.
///
/// Spec: WebAssembly 3.0 §2.4.8 (Element Segments) and §3.4.10 (Constant
/// Expressions), plus the GC specification's reference-typed constant
/// instructions.
fn read_elem_item(
    reader: &mut Reader<'_>,
    module: &mut Module,
    kind: ElemKind,
    heap: HeapType,
    nonnull: bool,
) -> Result<ElemItem, Error> {
    let expected = elem_ref_type(heap, !nonnull);
    let mut ops: Vec<ConstOp> = Vec::new();
    let mut stack: Vec<ValType> = Vec::new();
    loop {
        let opcode = reader.u8()?;
        match opcode {
            0x0B => break,
            0xD2 => {
                let index = reader.u32()?;
                let Some(func) = module.funcs.get(to_index(index)?) else {
                    return Err(Error::invalid_indexed("unknown function", index));
                };
                ops.push(ConstOp::RefFunc(index));
                stack.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(func.type_index),
                }));
            }
            0xD0 => {
                let item_heap = const_heap_type(reader.s33()?)?;
                ops.push(elem_null_op(&module.types, item_heap));
                stack.push(ValType::Ref(RefType {
                    nullable: true,
                    heap: item_heap,
                }));
            }
            0x23 => {
                let index = reader.u32()?;
                let global = module
                    .globals
                    .get(to_index(index)?)
                    .ok_or(Error::invalid_indexed("unknown global", index))?;
                if global.ty.mutable {
                    return Err(Error::invalid("constant expression required"));
                }
                ops.push(ConstOp::GlobalGet(index));
                stack.push(global.ty.ty);
            }
            0x41 => {
                let value = reader.s32()?;
                ops.push(ConstOp::I32(u32::from_ne_bytes(value.to_ne_bytes())));
                stack.push(ValType::I32);
            }
            0x42 => {
                let value = reader.s64()?;
                ops.push(ConstOp::I64(u64::from_ne_bytes(value.to_ne_bytes())));
                stack.push(ValType::I64);
            }
            0x43 => {
                ops.push(ConstOp::F32(reader.f32_bits()?));
                stack.push(ValType::F32);
            }
            0x44 => {
                ops.push(ConstOp::F64(reader.f64_bits()?));
                stack.push(ValType::F64);
            }
            0xFD => {
                if reader.u32()? != 12 {
                    return Err(Error::unsupported("extended constant expression"));
                }
                let bytes = <[u8; 16]>::try_from(reader.take(16)?)
                    .map_err(|_| Error::broken("v128 const"))?;
                ops.push(ConstOp::V128(bytes));
                stack.push(ValType::V128);
            }
            0x6A => elem_binop(&mut ops, &mut stack, ConstOp::I32Add, ValType::I32)?,
            0x6B => elem_binop(&mut ops, &mut stack, ConstOp::I32Sub, ValType::I32)?,
            0x6C => elem_binop(&mut ops, &mut stack, ConstOp::I32Mul, ValType::I32)?,
            0x7C => elem_binop(&mut ops, &mut stack, ConstOp::I64Add, ValType::I64)?,
            0x7D => elem_binop(&mut ops, &mut stack, ConstOp::I64Sub, ValType::I64)?,
            0x7E => elem_binop(&mut ops, &mut stack, ConstOp::I64Mul, ValType::I64)?,
            0xFB => read_elem_gc_op(reader, module, &mut ops, &mut stack)?,
            op if op < 0xFC => {
                if ops.is_empty() {
                    return Err(Error::invalid("constant expression required"));
                }
                return Err(Error::invalid("constant expression required"));
            }
            _ => {
                if ops.is_empty() {
                    return Err(Error::unsupported("constant expression"));
                }
                return Err(Error::invalid("constant expression"));
            }
        }
    }
    if stack.len() != 1 || !val_subtype(&module.types, stack[0], expected) {
        return Err(Error::invalid("type mismatch"));
    }
    // Legacy single-instruction items keep their specialized representation so
    // instantiation and tooling see no behavioral difference.
    if ops.len() == 1 {
        match ops[0] {
            ConstOp::RefFunc(index) => return Ok(ElemItem::Func(Some(index))),
            ConstOp::RefNull if kind == ElemKind::Func => return Ok(ElemItem::Func(None)),
            ConstOp::RefNullExtern if kind == ElemKind::Extern => {
                return Ok(ElemItem::ExternNull);
            }
            ConstOp::NullRef(bottom) if kind == ElemKind::Refs => {
                return Ok(ElemItem::NullRef(bottom));
            }
            ConstOp::GlobalGet(index) => return Ok(ElemItem::Global(index)),
            _ => {}
        }
    }
    let index = u32::try_from(module.const_exprs.len()).map_err(|_| Error::resource("elements"))?;
    module
        .const_exprs
        .try_reserve(1)
        .map_err(|_| Error::resource("elements"))?;
    module.const_exprs.push(ops);
    Ok(ElemItem::Expr(index))
}

/// Map a `ref.null` heap type to its constant-operation encoding, mirroring
/// the runtime instruction selection: function-hierarchy nulls use the
/// specialized function/extern/exn slots, everything else is a typed internal
/// null carrying its hierarchy class.
fn elem_null_op(types: &[DefType], heap: HeapType) -> ConstOp {
    match heap {
        HeapType::Abstract(AbstractHeap::Extern) => ConstOp::RefNullExtern,
        HeapType::Abstract(AbstractHeap::Exn) => ConstOp::RefNullExn,
        HeapType::Abstract(AbstractHeap::Func) => ConstOp::RefNull,
        HeapType::Index(index)
            if types
                .get(to_index(index).unwrap_or(usize::MAX))
                .is_some_and(|ty| matches!(ty.composite, Composite::Func(_))) =>
        {
            ConstOp::RefNull
        }
        _ => ConstOp::NullRef(null_heap_class(types, heap)),
    }
}

/// Pop the top of the constant-expression type stack, requiring a subtype of
/// `expected`. Numeric types match exactly because they have no subtypes.
fn elem_pop(types: &[DefType], stack: &mut Vec<ValType>, expected: ValType) -> Result<(), Error> {
    let Some(actual) = stack.pop() else {
        return Err(Error::invalid("type mismatch"));
    };
    if !val_subtype(types, actual, expected) {
        return Err(Error::invalid("type mismatch"));
    }
    Ok(())
}

fn elem_binop(
    ops: &mut Vec<ConstOp>,
    stack: &mut Vec<ValType>,
    op: ConstOp,
    ty: ValType,
) -> Result<(), Error> {
    elem_pop(&[], stack, ty)?;
    elem_pop(&[], stack, ty)?;
    ops.push(op);
    stack.push(ty);
    Ok(())
}

/// Parse one GC-prefixed constant instruction inside an element item. Only
/// the reference constructors are constant; other GC instructions reject as
/// non-constant exactly as upstream validation does.
fn read_elem_gc_op(
    reader: &mut Reader<'_>,
    module: &Module,
    ops: &mut Vec<ConstOp>,
    stack: &mut Vec<ValType>,
) -> Result<(), Error> {
    let sub = reader.u32()?;
    match sub {
        0x00 | 0x01 => {
            let type_index = reader.u32()?;
            let ty = module
                .types
                .get(to_index(type_index)?)
                .ok_or(Error::invalid_indexed("unknown type", type_index))?;
            let Composite::Struct(struct_type) = &ty.composite else {
                return Err(Error::invalid("type mismatch"));
            };
            if sub == 0x00 {
                for field in struct_type.fields.iter().rev() {
                    elem_pop(&module.types, stack, unpacked_storage_ty(field.storage))?;
                }
                ops.push(ConstOp::StructNew(type_index));
            } else {
                if !struct_type
                    .fields
                    .iter()
                    .all(|field| defaultable_storage(field.storage))
                {
                    return Err(Error::invalid("type mismatch"));
                }
                ops.push(ConstOp::StructNewDefault(type_index));
            }
            stack.push(ValType::Ref(RefType {
                nullable: false,
                heap: HeapType::Index(type_index),
            }));
        }
        0x06 | 0x07 => {
            let type_index = reader.u32()?;
            let ty = module
                .types
                .get(to_index(type_index)?)
                .ok_or(Error::invalid_indexed("unknown type", type_index))?;
            let Composite::Array(array_type) = &ty.composite else {
                return Err(Error::invalid("type mismatch"));
            };
            if sub == 0x06 {
                elem_pop(&[], stack, ValType::I32)?;
                elem_pop(
                    &module.types,
                    stack,
                    unpacked_storage_ty(array_type.field.storage),
                )?;
                ops.push(ConstOp::ArrayNew(type_index));
            } else {
                if !defaultable_storage(array_type.field.storage) {
                    return Err(Error::invalid("type mismatch"));
                }
                elem_pop(&[], stack, ValType::I32)?;
                ops.push(ConstOp::ArrayNewDefault(type_index));
            }
            stack.push(ValType::Ref(RefType {
                nullable: false,
                heap: HeapType::Index(type_index),
            }));
        }
        0x08 => {
            let type_index = reader.u32()?;
            let count = reader.u32()?;
            let ty = module
                .types
                .get(to_index(type_index)?)
                .ok_or(Error::invalid_indexed("unknown type", type_index))?;
            let Composite::Array(array_type) = &ty.composite else {
                return Err(Error::invalid("type mismatch"));
            };
            for _ in 0..count {
                elem_pop(
                    &module.types,
                    stack,
                    unpacked_storage_ty(array_type.field.storage),
                )?;
            }
            ops.push(ConstOp::ArrayNewFixed(type_index, count));
            stack.push(ValType::Ref(RefType {
                nullable: false,
                heap: HeapType::Index(type_index),
            }));
        }
        0x1A | 0x1B => {
            let (from, to) = if sub == 0x1A {
                (AbstractHeap::Extern, AbstractHeap::Any)
            } else {
                (AbstractHeap::Any, AbstractHeap::Extern)
            };
            let nullable = elem_pop_nullable_ref(&module.types, stack, from)?;
            ops.push(if sub == 0x1A {
                ConstOp::AnyConvertExtern
            } else {
                ConstOp::ExternConvertAny
            });
            stack.push(ValType::Ref(RefType {
                nullable,
                heap: HeapType::Abstract(to),
            }));
        }
        0x1C => {
            elem_pop(&[], stack, ValType::I32)?;
            ops.push(ConstOp::RefI31);
            stack.push(ValType::Ref(RefType {
                nullable: false,
                heap: HeapType::Abstract(AbstractHeap::I31),
            }));
        }
        _ => return Err(Error::invalid("constant expression required")),
    }
    Ok(())
}

/// Pop a reference type in the abstract hierarchy `from`, returning its
/// nullability, mirroring validation's `pop_nullable_ref`.
fn elem_pop_nullable_ref(
    types: &[DefType],
    stack: &mut Vec<ValType>,
    from: AbstractHeap,
) -> Result<bool, Error> {
    let Some(actual) = stack.pop() else {
        return Err(Error::invalid("type mismatch"));
    };
    let ValType::Ref(reference) = actual else {
        return Err(Error::invalid("type mismatch"));
    };
    let expected = ValType::Ref(RefType {
        nullable: true,
        heap: HeapType::Abstract(from),
    });
    if !val_subtype(types, ValType::Ref(reference), expected) {
        return Err(Error::invalid("type mismatch"));
    }
    Ok(reference.nullable)
}

/// Unpacked value type of a storage type for operand typing, mirroring
/// validation's `unpacked_storage`.
fn unpacked_storage_ty(storage: StorageType) -> ValType {
    match storage {
        StorageType::Val(ty) => ty,
        StorageType::I8 | StorageType::I16 => ValType::I32,
    }
}

/// Whether a storage type admits `struct.new_default`/`array.new_default`,
/// mirroring validation's `defaultable_storage`.
fn defaultable_storage(storage: StorageType) -> bool {
    match storage {
        StorageType::I8 | StorageType::I16 => true,
        StorageType::Val(ValType::Ref(reference)) => reference.nullable,
        StorageType::Val(_) => true,
    }
}

/// Same end byte as `parse_global_init`. `0x0B` closes the expression.
/// Another constant opcode is an extended constant expression. Anything else
/// is an invalid constant expression. A missing byte is truncated.
/// Nullable funcref `0x70` and `(ref null func)` `0x63 0x70` are `(Func, false)`.
/// Non-null `(ref func)` `0x64 0x70` is `(Func, true)`. Nullable externref `0x6F`
/// and `(ref null extern)` `0x63 0x6F` are `(Extern, false)`. Non-null
/// `(ref extern)` `0x64 0x6F` is `(Extern, true)`. Any other heap is `"element type"`.
fn parse_elem_reftype(
    reader: &mut Reader<'_>,
    types: &[DefType],
) -> Result<(ElemKind, bool, HeapType), Error> {
    // The tag is a width-7 signed type form. Bytes outside the reference-type
    // grammar are malformed; valid reference types this slice cannot execute
    // stay unsupported.
    match type_tag(reader)? {
        0x70 => Ok((
            ElemKind::Func,
            false,
            HeapType::Abstract(AbstractHeap::Func),
        )),
        0x6F => Ok((
            ElemKind::Extern,
            false,
            HeapType::Abstract(AbstractHeap::Extern),
        )),
        0x63 => parse_elem_heap(reader, false, types),
        0x64 => parse_elem_heap(reader, true, types),
        byte => {
            let Some(heap) = abstract_heap(byte) else {
                return Err(Error::malformed(reader.abs(), "malformed reference type"));
            };
            let heap = HeapType::Abstract(heap);
            let ty = ValType::Ref(RefType {
                nullable: true,
                heap,
            });
            if !executable_type(types, ty) {
                return Err(Error::unsupported("element type"));
            }
            Ok((storage_kind(types, heap), false, heap))
        }
    }
}

fn parse_elem_heap(
    reader: &mut Reader<'_>,
    nonnull: bool,
    types: &[DefType],
) -> Result<(ElemKind, bool, HeapType), Error> {
    let value = reader.s33()?;
    let heap = if value >= 0 {
        let index = u32::try_from(value).map_err(|_| Error::unsupported("element type"))?;
        HeapType::Index(index)
    } else {
        const_heap_type(value).map_err(|_| Error::unsupported("element type"))?
    };
    let ty = ValType::Ref(RefType {
        nullable: !nonnull,
        heap,
    });
    check_valtype_heap(types, ty)?;
    if !executable_type(types, ty) {
        return Err(Error::unsupported("element type"));
    }
    Ok((storage_kind(types, heap), nonnull, heap))
}

fn read_elem_funcs(reader: &mut Reader<'_>, module: &Module) -> Result<Vec<ElemItem>, Error> {
    let count = reader.vec_len()?;
    let mut funcs = Vec::new();
    funcs
        .try_reserve(count)
        .map_err(|_| Error::resource("elements"))?;
    for _ in 0..count {
        let index = reader.u32()?;
        if to_index(index)? >= module.funcs.len() {
            return Err(Error::invalid_indexed("unknown function", index));
        }
        funcs.push(ElemItem::Func(Some(index)));
    }
    Ok(funcs)
}

/// Spec: WebAssembly 3.0 §5.5.14 (Data Section). Prefix `0x00` is active
/// on memory 0. Prefix `0x01` is passive and does not require a memory.
/// Prefix `0x02` is active on its explicit memory index, which may be
/// nonzero and must exist in the memory index space.
fn parse_data(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    module
        .data
        .try_reserve(count)
        .map_err(|_| Error::resource("data"))?;
    for _ in 0..count {
        let offset = reader.abs();
        match reader.u32()? {
            0x00 => parse_active_data(reader, module)?,
            0x01 => {
                let bytes = read_data_bytes(reader)?;
                module.data.push(DataSegment {
                    mode: DataMode::Passive,
                    bytes,
                });
            }
            0x02 => parse_indexed_active_data(reader, module)?,
            _ => return Err(Error::malformed(offset, "data segment")),
        }
    }
    Ok(())
}

/// Prefix `0x02`: `memidx`, then the same offset and bytes as prefix `0x00`.
///
/// Spec: WebAssembly 3.0 §5.5.14 (Data Section). The memory index may name
/// any imported or defined memory in the module's memory index space. An
/// out-of-range index is invalid.
fn parse_indexed_active_data(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let index = reader.u32()?;
    let ty = data_offset_type(module, index);
    let offset = parse_elem_offset(reader, module, ty)?;
    let bytes = read_data_bytes(reader)?;
    if to_index(index)? >= module.memories.len() {
        return Err(Error::invalid_indexed("unknown memory", index));
    }
    module.data.push(DataSegment {
        mode: DataMode::Active {
            memory: index,
            offset,
        },
        bytes,
    });
    Ok(())
}

/// Expected type of an active data segment's offset expression: `i64` when
/// the target memory is a memory64 memory, `i32` otherwise. Unknown memories
/// fall back to `i32` so the existing unknown-memory diagnostic precedence
/// is unchanged.
fn data_offset_type(module: &Module, memory: u32) -> ValType {
    let is64 = module
        .memories
        .get(to_index(memory).unwrap_or(usize::MAX))
        .is_some_and(|mem| mem.ty.memory64);
    if is64 { ValType::I64 } else { ValType::I32 }
}

fn parse_active_data(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let ty = data_offset_type(module, 0);
    let offset = parse_elem_offset(reader, module, ty)?;
    let bytes = read_data_bytes(reader)?;
    if module.memories.is_empty() {
        return Err(Error::invalid_indexed("unknown memory", 0));
    }
    module.data.push(DataSegment {
        mode: DataMode::Active { memory: 0, offset },
        bytes,
    });
    Ok(())
}

fn read_data_bytes(reader: &mut Reader<'_>) -> Result<Vec<u8>, Error> {
    let count = reader.vec_len()?;
    let raw = reader.take(count)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve(count)
        .map_err(|_| Error::resource("data"))?;
    bytes.extend_from_slice(raw);
    Ok(bytes)
}

fn parse_memories(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    module
        .memories
        .try_reserve(count)
        .map_err(|_| Error::resource("memories"))?;
    for _ in 0..count {
        let ty = parse_memtype(reader)?;
        module.memories.push(Memory {
            ty,
            imported: false,
        });
    }
    Ok(())
}

fn parse_globals(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    for _ in 0..count {
        let ty = parse_globaltype(reader, &module.types)?;
        let init = parse_global_init(reader, module, ty, false)?;
        module.globals.push(Global {
            ty,
            imported: false,
            init,
        });
    }
    Ok(())
}

fn const_heap_type(value: i64) -> Result<HeapType, Error> {
    if value >= 0 {
        let index = u32::try_from(value).map_err(|_| Error::malformed(0, "heap type"))?;
        return Ok(HeapType::Index(index));
    }
    let heap = match value {
        -12 => AbstractHeap::NoExn,
        -13 => AbstractHeap::NoFunc,
        -14 => AbstractHeap::NoExtern,
        -15 => AbstractHeap::None,
        -16 => AbstractHeap::Func,
        -17 => AbstractHeap::Extern,
        -18 => AbstractHeap::Any,
        -19 => AbstractHeap::Eq,
        -20 => AbstractHeap::I31,
        -21 => AbstractHeap::Struct,
        -22 => AbstractHeap::Array,
        -23 => AbstractHeap::Exn,
        _ => return Err(Error::malformed(0, "heap type")),
    };
    Ok(HeapType::Abstract(heap))
}

/// Typeless structural scan of a constant expression's instruction sequence.
///
/// The reference decoder parses every constant expression with the full
/// instruction decoder before validation: truncated streams, illegal opcodes,
/// and block-structure violations are malformed decoding errors that preempt
/// every validation error, including `"constant expression required"` for a
/// non-constant instruction earlier in the sequence. This scan mirrors the
/// engine's own instruction decoder exactly — same opcode space, same
/// immediate shapes, same malformed diagnostics — but tracks only block
/// nesting, never types. It runs on a fork of the reader; the validating
/// parsers then re-read the expression unchanged.
fn scan_const_expr(reader: &Reader<'_>) -> Result<(), Error> {
    let mut scan = reader.fork();
    let mut frames: Vec<ScanFrame> = Vec::new();
    loop {
        let offset = scan.abs();
        let opcode = scan.u8()?;
        match opcode {
            0x0B => {
                if frames.pop().is_none() {
                    return Ok(());
                }
            }
            0x05 => match frames.last_mut() {
                Some(frame @ ScanFrame::IfThen) => *frame = ScanFrame::IfElse,
                _ => return Err(Error::malformed(offset, "END opcode expected")),
            },
            0x02 | 0x03 => {
                scan_blocktype(&mut scan)?;
                frames.push(ScanFrame::Plain);
            }
            0x04 => {
                scan_blocktype(&mut scan)?;
                frames.push(ScanFrame::IfThen);
            }
            0x1F => {
                scan_blocktype(&mut scan)?;
                let count = scan.vec_len()?;
                for _ in 0..count {
                    match scan.u8()? {
                        0x00 | 0x01 => {
                            scan.u32()?;
                            scan.u32()?;
                        }
                        0x02 | 0x03 => {
                            scan.u32()?;
                        }
                        other => {
                            return Err(Error::malformed_owned(
                                scan.abs(),
                                format!("illegal opcode {other:02x}"),
                            ));
                        }
                    }
                }
                frames.push(ScanFrame::Plain);
            }
            0x00 | 0x01 | 0x0A | 0x0F | 0x1A | 0x1B | 0x45..=0xC4 | 0xD1 | 0xD4 => {}
            0x08
            | 0x0C
            | 0x0D
            | 0x10
            | 0x12
            | 0x14
            | 0x15
            | 0x20..=0x26
            | 0x3F
            | 0x40
            | 0xD2
            | 0xD5
            | 0xD6 => {
                scan.u32()?;
            }
            0x11 | 0x13 => {
                scan.u32()?;
                scan.u32()?;
            }
            0x0E => {
                let count = scan.vec_len()?;
                for _ in 0..count {
                    scan.u32()?;
                }
                scan.u32()?;
            }
            0x1C => {
                let count = scan.vec_len()?;
                for _ in 0..count {
                    parse_valtype(&mut scan)?;
                }
            }
            0x28..=0x3E => scan_memarg(&mut scan)?,
            0x41 => {
                scan.s32()?;
            }
            0x42 => {
                scan.s64()?;
            }
            0x43 => {
                scan.f32_bits()?;
            }
            0x44 => {
                scan.f64_bits()?;
            }
            0xD0 => {
                scan.s33()?;
            }
            0xFB => match scan.u32()? {
                0x00 | 0x01 => {
                    scan.u32()?;
                }
                0x02..=0x05 => {
                    scan.u32()?;
                    scan.u32()?;
                }
                0x06 | 0x07 | 0x0B..=0x0E | 0x10 => {
                    scan.u32()?;
                }
                0x08..=0x0A | 0x11..=0x13 => {
                    scan.u32()?;
                    scan.u32()?;
                }
                0x0F => {}
                0x14..=0x17 => {
                    scan.s33()?;
                }
                0x18 | 0x19 => {
                    scan.u8()?;
                    scan.u32()?;
                    scan.s33()?;
                    scan.s33()?;
                }
                0x1A..=0x1E => {}
                _ => return Err(Error::unsupported("instruction")),
            },
            0xFC => match scan.u32()? {
                0x00..=0x07 => {}
                0x08 | 0x0A | 0x0C | 0x0E => {
                    scan.u32()?;
                    scan.u32()?;
                }
                0x09 | 0x0B | 0x0D | 0x0F | 0x10 | 0x11 => {
                    scan.u32()?;
                }
                _ => return Err(Error::unsupported("instruction")),
            },
            0xFD => {
                let at = scan.abs();
                scan_simd(&mut scan, at)?
            }
            0xD3 => {}
            byte => {
                return Err(Error::malformed_owned(
                    offset,
                    format!("illegal opcode {byte:02x}"),
                ));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanFrame {
    Plain,
    IfThen,
    IfElse,
}

/// Same byte consumption as the validating decoder's block types: empty,
/// one inline value type, or a non-negative signed type index.
fn scan_blocktype(scan: &mut Reader<'_>) -> Result<(), Error> {
    let offset = scan.abs();
    match scan.peek()? {
        0x40 => {
            scan.u8()?;
        }
        0x63 | 0x64 | 0x69..=0x74 | 0x7B..=0x7F => {
            parse_valtype(scan)?;
        }
        _ => {
            u32::try_from(scan.s33()?).map_err(|_| Error::malformed(offset, "block type"))?;
        }
    }
    Ok(())
}

/// Memory access immediates: flags, an optional memory index when bit 6 is
/// set, and the offset. Flags at or above 128 are malformed.
fn scan_memarg(scan: &mut Reader<'_>) -> Result<(), Error> {
    let at = scan.abs();
    let flags = scan.u32()?;
    if flags >= 128 {
        return Err(Error::malformed(at, "malformed memop flags"));
    }
    if flags >= 64 {
        scan.u32()?;
    }
    scan.u64()?;
    Ok(())
}

/// SIMD instructions after the `0xFD` prefix: sub-opcode, then memory
/// immediate, lane index, or 16 immediate bytes according to the sub-opcode.
fn scan_simd(scan: &mut Reader<'_>, at: usize) -> Result<(), Error> {
    let sub = scan.u32()?;
    if (256..=275).contains(&sub) {
        return Ok(());
    }
    if (0..=11).contains(&sub) || (84..=93).contains(&sub) {
        scan_memarg(scan)?;
        if (84..=91).contains(&sub) {
            scan.u8()?;
        }
        return Ok(());
    }
    match sub {
        12 | 13 => {
            scan.take(16)?;
        }
        21..=34 => {
            scan.u8()?;
        }
        12..=83
        | 94..=153
        | 155..=161
        | 163
        | 164
        | 167..=174
        | 177
        | 181..=186
        | 188..=193
        | 195
        | 196
        | 199..=206
        | 209
        | 213..=225
        | 227..=237
        | 239..=255 => {}
        _ => return Err(Error::malformed(at, "simd opcode")),
    }
    Ok(())
}

fn parse_global_init(
    reader: &mut Reader<'_>,
    module: &mut Module,
    ty: GlobalType,
    indexed_unknown_global: bool,
) -> Result<GlobalInit, Error> {
    scan_const_expr(reader)?;
    let offset = reader.abs();
    let opcode = reader.u8()?;
    // The first instruction parses without constraining the global type: in a
    // multi-instruction expression only the final result type must match.
    let (init, instr_ty) = match opcode {
        0x41 => {
            let value = reader.s32()?;
            (
                GlobalInit::I32(u32::from_ne_bytes(value.to_ne_bytes())),
                ValType::I32,
            )
        }
        0x42 => {
            let value = reader.s64()?;
            (
                GlobalInit::I64(u64::from_ne_bytes(value.to_ne_bytes())),
                ValType::I64,
            )
        }
        0x43 => (GlobalInit::F32(reader.f32_bits()?), ValType::F32),
        0x44 => (GlobalInit::F64(reader.f64_bits()?), ValType::F64),
        0xFD => {
            if reader.u32()? != 12 {
                return Err(Error::unsupported("constant expression"));
            }
            let bytes =
                <[u8; 16]>::try_from(reader.take(16)?).map_err(|_| Error::broken("v128 const"))?;
            (GlobalInit::V128(bytes), ValType::V128)
        }
        0xD0 => {
            let heap = reader.s33()?;
            let heap = const_heap_type(heap)?;
            let actual = ValType::Ref(RefType {
                nullable: true,
                heap,
            });
            check_valtype_heap(&module.types, actual)?;
            if !executable_type(&module.types, actual) {
                return Err(Error::unsupported("constant expression"));
            }
            let init = match heap {
                HeapType::Abstract(AbstractHeap::Func) => GlobalInit::FuncRef(None),
                HeapType::Abstract(AbstractHeap::Exn) => GlobalInit::ExnRef,
                HeapType::Abstract(AbstractHeap::Extern) => GlobalInit::ExternRef,
                HeapType::Index(index)
                    if matches!(
                        module.types.get(to_index(index)?).map(|ty| &ty.composite),
                        Some(Composite::Func(_))
                    ) =>
                {
                    GlobalInit::FuncRef(None)
                }
                _ => GlobalInit::NullRef(null_heap_class(&module.types, heap)),
            };
            (init, actual)
        }
        0xD2 => {
            let index = reader.u32()?;
            let Some(func) = module.funcs.get(to_index(index)?) else {
                return Err(Error::invalid_indexed("unknown function", index));
            };
            module.refs.insert(index);
            (
                GlobalInit::FuncRef(Some(index)),
                ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(func.type_index),
                }),
            )
        }
        0x23 => {
            let index = reader.u32()?;
            let global = module.globals.get(to_index(index)?).ok_or_else(|| {
                if indexed_unknown_global {
                    Error::invalid_indexed("unknown global", index)
                } else {
                    Error::invalid("unknown global")
                }
            })?;
            if global.ty.mutable {
                return Err(Error::invalid("constant expression required"));
            }
            (GlobalInit::GlobalGet(index), global.ty.ty)
        }
        0xFB => {
            let mut ops = Vec::new();
            let mut stack = Vec::new();
            read_elem_gc_op(reader, module, &mut ops, &mut stack)?;
            let next = reader.u8()?;
            return finish_const_ops(reader, module, ty, &mut ops, &mut stack, next);
        }
        _ if opcode == 0x0B => return Err(Error::invalid("type mismatch")),
        _ if opcode < 0xFC => return Err(Error::invalid("constant expression required")),
        _ => return Err(Error::malformed(offset, "constant expression")),
    };
    let next = reader.u8()?;
    if next == 0x0B {
        if !val_subtype(&module.types, instr_ty, ty.ty) {
            return Err(Error::invalid("type mismatch"));
        }
        return Ok(init);
    }
    let mut ops = Vec::new();
    push_const(&mut ops, const_op(init)?)?;
    let mut stack = vec![instr_ty];
    finish_const_ops(reader, module, ty, &mut ops, &mut stack, next)
}

/// Continue a partially parsed constant expression to its end, validate the
/// result against the declared type, and intern it. `next` is the first
/// unread opcode.
fn finish_const_ops(
    reader: &mut Reader<'_>,
    module: &mut Module,
    ty: GlobalType,
    ops: &mut Vec<ConstOp>,
    stack: &mut Vec<ValType>,
    first: u8,
) -> Result<GlobalInit, Error> {
    let mut next = first;
    loop {
        match next {
            0x0B => break,
            0x43 => {
                ops.push(ConstOp::F32(reader.f32_bits()?));
                stack.push(ValType::F32);
            }
            0x44 => {
                ops.push(ConstOp::F64(reader.f64_bits()?));
                stack.push(ValType::F64);
            }
            0xD0 => {
                let item_heap = const_heap_type(reader.s33()?)?;
                ops.push(elem_null_op(&module.types, item_heap));
                stack.push(ValType::Ref(RefType {
                    nullable: true,
                    heap: item_heap,
                }));
            }
            0xD2 => {
                let index = reader.u32()?;
                let func = module
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::invalid_indexed("unknown function", index))?;
                ops.push(ConstOp::RefFunc(index));
                stack.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Index(func.type_index),
                }));
            }
            0xFB => {
                read_elem_gc_op(reader, module, ops, stack)?;
            }
            0x41 => {
                let value = reader.s32()?;
                push_const(ops, ConstOp::I32(u32::from_ne_bytes(value.to_ne_bytes())))?;
                stack.push(ValType::I32);
            }
            0x42 => {
                let value = reader.s64()?;
                push_const(ops, ConstOp::I64(u64::from_ne_bytes(value.to_ne_bytes())))?;
                stack.push(ValType::I64);
            }
            0xFD => {
                if reader.u32()? != 12 {
                    return Err(Error::unsupported("extended constant expression"));
                }
                let bytes = <[u8; 16]>::try_from(reader.take(16)?)
                    .map_err(|_| Error::broken("v128 const"))?;
                push_const(ops, ConstOp::V128(bytes))?;
                stack.push(ValType::V128);
            }
            0x23 => {
                let index = reader.u32()?;
                let global = module
                    .globals
                    .get(to_index(index)?)
                    .ok_or(Error::invalid_indexed("unknown global", index))?;
                if global.ty.mutable {
                    return Err(Error::invalid("constant expression required"));
                }
                let global_ty = global.ty.ty;
                push_const(ops, ConstOp::GlobalGet(index))?;
                stack.push(global_ty);
            }
            0x6A => push_binop(ops, stack, ConstOp::I32Add, ValType::I32)?,
            0x6B => push_binop(ops, stack, ConstOp::I32Sub, ValType::I32)?,
            0x6C => push_binop(ops, stack, ConstOp::I32Mul, ValType::I32)?,
            0x7C => push_binop(ops, stack, ConstOp::I64Add, ValType::I64)?,
            0x7D => push_binop(ops, stack, ConstOp::I64Sub, ValType::I64)?,
            0x7E => push_binop(ops, stack, ConstOp::I64Mul, ValType::I64)?,
            _ if next < 0xFC => return Err(Error::invalid("constant expression required")),
            _ => return Err(Error::malformed(0, "constant expression")),
        }
        next = reader.u8()?;
    }
    if stack.len() != 1 || !val_subtype(&module.types, stack[0], ty.ty) {
        return Err(Error::invalid("type mismatch"));
    }
    let index = u32::try_from(module.const_exprs.len()).map_err(|_| Error::resource("globals"))?;
    module
        .const_exprs
        .try_reserve(1)
        .map_err(|_| Error::resource("globals"))?;
    module.const_exprs.push(std::mem::take(ops));
    Ok(GlobalInit::Expr(index))
}

fn const_op(init: GlobalInit) -> Result<ConstOp, Error> {
    match init {
        GlobalInit::I32(bits) => Ok(ConstOp::I32(bits)),
        GlobalInit::I64(bits) => Ok(ConstOp::I64(bits)),
        GlobalInit::F32(bits) => Ok(ConstOp::F32(bits)),
        GlobalInit::F64(bits) => Ok(ConstOp::F64(bits)),
        GlobalInit::V128(bits) => Ok(ConstOp::V128(bits)),
        GlobalInit::GlobalGet(index) => Ok(ConstOp::GlobalGet(index)),
        GlobalInit::FuncRef(None) => Ok(ConstOp::RefNull),
        GlobalInit::FuncRef(Some(index)) => Ok(ConstOp::RefFunc(index)),
        GlobalInit::ExnRef => Ok(ConstOp::RefNullExn),
        GlobalInit::ExternRef => Ok(ConstOp::RefNullExtern),
        GlobalInit::NullRef(heap) => Ok(ConstOp::NullRef(heap)),
        GlobalInit::Import | GlobalInit::Expr(_) => Err(Error::broken("constant expression")),
    }
}

fn push_const(ops: &mut Vec<ConstOp>, op: ConstOp) -> Result<(), Error> {
    ops.try_reserve(1).map_err(|_| Error::resource("globals"))?;
    ops.push(op);
    Ok(())
}

fn push_binop(
    ops: &mut Vec<ConstOp>,
    stack: &mut Vec<ValType>,
    op: ConstOp,
    ty: ValType,
) -> Result<(), Error> {
    let right = stack.pop();
    let left = stack.pop();
    if right != Some(ty) || left != Some(ty) {
        return Err(Error::invalid("type mismatch"));
    }
    push_const(ops, op)?;
    stack.push(ty);
    Ok(())
}

fn parse_elem_offset(
    reader: &mut Reader<'_>,
    module: &mut Module,
    ty: ValType,
) -> Result<ElemOffset, Error> {
    match parse_global_init(reader, module, GlobalType { mutable: false, ty }, true)? {
        GlobalInit::I32(value) => Ok(ElemOffset::I32(value)),
        GlobalInit::I64(value) => Ok(ElemOffset::I64(value)),
        GlobalInit::GlobalGet(index) => Ok(ElemOffset::Global(index)),
        GlobalInit::Expr(index) => Ok(ElemOffset::Expr(index)),
        GlobalInit::Import
        | GlobalInit::F32(_)
        | GlobalInit::F64(_)
        | GlobalInit::V128(_)
        | GlobalInit::FuncRef(_)
        | GlobalInit::ExnRef
        | GlobalInit::ExternRef
        | GlobalInit::NullRef(_) => Err(Error::broken("element offset")),
    }
}

fn parse_exports(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    let count = reader.vec_len()?;
    for _ in 0..count {
        let name = reader.name()?;
        if module.exports.iter().any(|export| export.name == name) {
            return Err(Error::invalid("duplicate export"));
        }
        let offset = reader.abs();
        let kind = match reader.u8()? {
            0x00 => ExportKind::Func,
            0x01 => ExportKind::Table,
            0x02 => ExportKind::Memory,
            0x03 => ExportKind::Global,
            0x04 => ExportKind::Tag,
            _ => return Err(Error::malformed(offset, "export kind")),
        };
        let index = reader.u32()?;
        let len = match kind {
            ExportKind::Func => module.funcs.len(),
            ExportKind::Table => module.tables.len(),
            ExportKind::Memory => module.memories.len(),
            ExportKind::Global => module.globals.len(),
            ExportKind::Tag => module.tags.len(),
        };
        if to_index(index)? >= len {
            let detail = match kind {
                ExportKind::Func => "unknown function",
                ExportKind::Table => "unknown table",
                ExportKind::Memory => "unknown memory",
                ExportKind::Global => "unknown global",
                ExportKind::Tag => "unknown tag",
            };
            return Err(Error::invalid(detail));
        }
        if kind == ExportKind::Func {
            module.refs.insert(index);
        }
        module.exports.push(Export { name, kind, index });
    }
    Ok(())
}

fn parse_code(reader: &mut Reader<'_>, module: &mut Module) -> Result<(), Error> {
    // The body count is not compared here: the reference decoder checks it
    // only after the whole module is consumed, so a trailing duplicate or
    // missing section reports trailing content rather than the mismatch.
    let bodies = reader.vec_len()?;
    let imports = module
        .funcs
        .iter()
        .filter(|func| matches!(func.kind, FuncKind::Import))
        .count();
    for slot in 0..bodies {
        // Each code entry is sized like a section: the declared length is
        // checked against the remaining stream, decoding runs unbounded, and
        // the cursor is compared afterwards.
        let size = reader.vec_len()?;
        let start = reader.abs();
        let end = start
            .checked_add(size)
            .ok_or(Error::malformed(start, "function body"))?;
        let index = imports + slot;
        let Some(func) = module.funcs.get(index) else {
            // More bodies than functions. The entries are skipped as blobs;
            // the count comparison after decoding rejects the module.
            module.extra_bodies += 1;
            reader.take(end - reader.abs())?;
            continue;
        };
        let type_index = func.type_index;
        let elem_refs = module
            .elements
            .iter()
            .map(|elem| crate::types::RefType {
                nullable: elem.nullable,
                heap: elem.heap,
            })
            .collect::<Vec<_>>();
        let memory_types = module
            .memories
            .iter()
            .map(|memory| memory.ty)
            .collect::<Vec<_>>();
        let body = compile(
            &module.types,
            &module.funcs,
            &memory_types,
            &module.tables,
            &module.globals,
            &module.tags,
            &module.refs,
            &elem_refs,
            type_index,
            reader,
        )?;
        if reader.abs() != end {
            return Err(Error::malformed(start, "section size mismatch"));
        }
        module.funcs[index].kind = FuncKind::Defined(body);
    }
    Ok(())
}
