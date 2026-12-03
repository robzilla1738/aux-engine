//! Module types, including Wasm GC struct and array forms.
//!
//! Spec: WebAssembly 3.0 §2.3 (Types) and §3.3 (Type validation). A bare
//! composite type is a final subtype with no supertype. Declared supertypes
//! must be earlier indices, so the hierarchy cannot cycle.

use crate::error::Error;
use std::fmt::Write;

/// Maximum i32 memory, in pages (`2^(32-16)`).
pub(crate) const MAX_I32_PAGES: u64 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbstractHeap {
    /// Stack-switching: top of the continuation reference hierarchy.
    Cont,
    /// Stack-switching: bottom of the continuation reference hierarchy.
    NoCont,
    Exn,
    Array,
    Struct,
    I31,
    Eq,
    Any,
    Extern,
    Func,
    None,
    NoExtern,
    NoFunc,
    NoExn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapType {
    Abstract(AbstractHeap),
    Index(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefType {
    pub nullable: bool,
    pub heap: HeapType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref(RefType),
}

impl ValType {
    pub(crate) const fn is_num(self) -> bool {
        matches!(self, Self::I32 | Self::I64 | Self::F32 | Self::F64)
    }

    /// `(ref null func)`. A non-null funcref is not defaultable.
    pub(crate) const fn is_nullable_funcref(self) -> bool {
        matches!(
            self,
            Self::Ref(RefType {
                nullable: true,
                heap: HeapType::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc)
                    | HeapType::Index(_),
            })
        )
    }

    /// `(ref func)`. Null does not satisfy it.
    pub(crate) const fn is_nonnull_funcref(self) -> bool {
        matches!(
            self,
            Self::Ref(RefType {
                nullable: false,
                heap: HeapType::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc)
                    | HeapType::Index(_),
            })
        )
    }

    /// Either funcref form. Not an externref.
    pub(crate) const fn is_funcref(self) -> bool {
        self.is_nullable_funcref() || self.is_nonnull_funcref()
    }

    /// `(ref null exn)`. A non-null exnref is not defaultable.
    pub(crate) const fn is_nullable_exnref(self) -> bool {
        matches!(
            self,
            Self::Ref(RefType {
                nullable: true,
                heap: HeapType::Abstract(AbstractHeap::Exn | AbstractHeap::NoExn),
            })
        )
    }

    /// `(ref exn)`. Null does not satisfy it.
    pub(crate) const fn is_nonnull_exnref(self) -> bool {
        matches!(
            self,
            Self::Ref(RefType {
                nullable: false,
                heap: HeapType::Abstract(AbstractHeap::Exn | AbstractHeap::NoExn),
            })
        )
    }

    /// Either exnref form. Not a funcref.
    pub(crate) const fn is_exnref(self) -> bool {
        self.is_nullable_exnref() || self.is_nonnull_exnref()
    }

    pub(crate) const fn is_externref(self) -> bool {
        matches!(
            self,
            Self::Ref(RefType {
                heap: HeapType::Abstract(AbstractHeap::Extern | AbstractHeap::NoExtern),
                ..
            })
        )
    }

    pub(crate) const fn is_nullable_externref(self) -> bool {
        matches!(self, Self::Ref(RefType { nullable: true, .. })) && self.is_externref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StorageType {
    Val(ValType),
    I8,
    I16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mutability {
    Const,
    Var,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FieldType {
    pub mutability: Mutability,
    pub storage: StorageType,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StructType {
    pub fields: Vec<FieldType>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArrayType {
    pub field: FieldType,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Composite {
    Func(FuncType),
    Struct(StructType),
    Array(ArrayType),
    /// Stack-switching proposal: a continuation type wrapping the index of
    /// the function type it executes.
    Cont(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DefType {
    pub is_final: bool,
    pub supers: Vec<u32>,
    pub composite: Composite,
    /// Module-local canonical index. Equal indices denote equal types even when
    /// the defining indices differ. Assigned by [`canonicalize`]; zero before.
    pub canon: u32,
    /// Fully structural canonical key. Equal keys denote equal types across
    /// modules, because references embed the referenced key rather than an index.
    pub canon_key: Box<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalType {
    pub mutable: bool,
    pub ty: ValType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemType {
    pub minimum: u64,
    pub maximum: Option<u64>,
    /// Memory64: addresses, sizes, and limits for this memory are 64-bit.
    pub memory64: bool,
    /// Threads proposal: this memory is shared between agents.
    pub shared: bool,
    /// Custom-page-sizes proposal: bytes per page. Validated values are
    /// exactly `1` or `65536`; the default is `65536`.
    pub pagesize: u32,
}

impl MemType {
    pub(crate) fn matches_import(self, actual: Self) -> bool {
        if self.memory64 != actual.memory64
            || self.shared != actual.shared
            || self.pagesize != actual.pagesize
            || actual.minimum < self.minimum
        {
            return false;
        }
        match self.maximum {
            None => true,
            Some(max) => matches!(actual.maximum, Some(actual_max) if actual_max <= max),
        }
    }

    /// Index type of memory operands: `i64` for memory64 memories.
    pub(crate) fn index_type(self) -> ValType {
        if self.memory64 {
            ValType::I64
        } else {
            ValType::I32
        }
    }
}

/// Maximum page count for a memory: the page count must be strictly below
/// `2**N` in the `N`-bit index space and no larger than `2**N / pagesize`.
/// Spec: WebAssembly custom-page-sizes proposal (memory type validation).
pub(crate) fn max_pages(memory64: bool, pagesize: u32) -> u64 {
    let shift: u32 = if memory64 { 64 } else { 32 };
    let space = 1u128 << shift;
    let size_bound = space / u128::from(pagesize.max(1));
    let count_bound = space - 1;
    u64::try_from(size_bound.min(count_bound)).unwrap_or(u64::MAX)
}

/// Limits validation with an explicit page size. The page size itself is
/// restricted to `1` or `65536` bytes.
pub(crate) fn check_memory_limits_pagesize(
    min: u64,
    max: Option<u64>,
    memory64: bool,
    pagesize: u32,
) -> Result<MemType, Error> {
    if pagesize != 1 && pagesize != 65_536 {
        return Err(Error::invalid("invalid custom page size"));
    }
    let bound = max_pages(memory64, pagesize);
    if min > bound {
        return Err(Error::invalid("memory minimum"));
    }
    let maximum = match max {
        None => None,
        Some(max) if min <= max && max <= bound => Some(max),
        Some(_) => return Err(Error::invalid("memory maximum")),
    };
    Ok(MemType {
        minimum: min,
        maximum,
        memory64,
        shared: false,
        pagesize,
    })
}

/// Spec: WebAssembly 3.0 §3.3. Each declared supertype is an earlier type, is
/// not final, and the composite type matches it.
/// Canonicalize a module type space in rec-group order.
///
/// Every type definition is a singleton or explicit recursive group. Within a
/// group, references to other members are positional; references to earlier
/// groups embed the referenced canonical key, so the resulting keys are
/// structural and comparable across modules. Isomorphic groups therefore share
/// canonical indices within a module and equal keys everywhere.
///
/// `groups` partitions the type index space in definition order as
/// `(start, len)` pairs and is recorded while parsing the type section.
///
/// Spec: WebAssembly 3.0 §3.2.2 (Type Equivalence) and §2.3.6 (Recursive Types).
pub(crate) fn canonicalize(types: &mut [DefType], groups: &[(u32, u32)]) {
    let mut keys: Vec<Option<Box<str>>> = (0..types.len()).map(|_| None).collect();
    let mut canon_index: Vec<u32> = vec![0; types.len()];
    let mut distinct: Vec<Box<str>> = Vec::new();
    for &(start, len) in groups {
        let base = usize::try_from(start).unwrap_or(usize::MAX);
        let size = usize::try_from(len).unwrap_or(0);
        let mut member_keys = Vec::with_capacity(size);
        for member in 0..size {
            let index = base + member;
            let Some(ty) = types.get(index) else {
                member_keys.push(String::from("!bad"));
                continue;
            };
            member_keys.push(def_key(ty, base, size, &keys));
        }
        let group_key = format!("[{}]", member_keys.join(";"));
        for (member, _) in member_keys.iter().enumerate().take(size) {
            let index = base + member;
            let key: Box<str> = format!("{group_key}.{member}").into();
            let canon = u32::try_from(
                distinct
                    .iter()
                    .position(|existing| **existing == *key)
                    .unwrap_or_else(|| {
                        distinct.push(key.clone());
                        distinct.len() - 1
                    }),
            )
            .unwrap_or(u32::MAX);
            canon_index[index] = canon;
            keys[index] = Some(key);
        }
    }
    for (index, ty) in types.iter_mut().enumerate() {
        if let Some(key) = keys.get(index).and_then(|key| key.clone()) {
            ty.canon_key = key;
        }
        if let Some(canon) = canon_index.get(index) {
            ty.canon = *canon;
        }
    }
}

fn def_key(ty: &DefType, base: usize, size: usize, keys: &[Option<Box<str>>]) -> String {
    let mut out = String::from(if ty.is_final { "F" } else { "f" });
    out.push('(');
    for &sup in &ty.supers {
        index_key(&mut out, sup, base, size, keys);
        out.push(',');
    }
    out.push(')');
    match &ty.composite {
        Composite::Func(func) => {
            out.push_str("f<");
            for val in &func.params {
                val_key(&mut out, *val, base, size, keys);
                out.push(',');
            }
            out.push('>');
            for val in &func.results {
                val_key(&mut out, *val, base, size, keys);
                out.push(',');
            }
        }
        Composite::Struct(struct_ty) => {
            out.push_str("s<");
            for field in &struct_ty.fields {
                out.push_str(if field.mutability == Mutability::Var {
                    "v"
                } else {
                    "c"
                });
                storage_key(&mut out, field.storage, base, size, keys);
                out.push(',');
            }
            out.push('>');
        }
        Composite::Cont(func_type) => {
            out.push_str("c<");
            index_key(&mut out, *func_type, base, size, keys);
            out.push('>');
        }
        Composite::Array(array) => {
            out.push_str("a<");
            out.push_str(if array.field.mutability == Mutability::Var {
                "v"
            } else {
                "c"
            });
            storage_key(&mut out, array.field.storage, base, size, keys);
            out.push('>');
        }
    }
    out
}

fn storage_key(
    out: &mut String,
    storage: StorageType,
    base: usize,
    size: usize,
    keys: &[Option<Box<str>>],
) {
    match storage {
        StorageType::I8 => out.push('8'),
        StorageType::I16 => out.push('6'),
        StorageType::Val(val) => val_key(out, val, base, size, keys),
    }
}

fn val_key(out: &mut String, val: ValType, base: usize, size: usize, keys: &[Option<Box<str>>]) {
    match val {
        ValType::I32 => out.push_str("i32"),
        ValType::I64 => out.push_str("i64"),
        ValType::F32 => out.push_str("f32"),
        ValType::F64 => out.push_str("f64"),
        ValType::V128 => out.push_str("v128"),
        ValType::Ref(reference) => {
            out.push_str(if reference.nullable { "n" } else { "r" });
            match reference.heap {
                HeapType::Abstract(heap) => {
                    let _ = write!(out, "a{}", heap as u32);
                }
                HeapType::Index(index) => index_key(out, index, base, size, keys),
            }
        }
    }
}

fn index_key(out: &mut String, index: u32, base: usize, size: usize, keys: &[Option<Box<str>>]) {
    let at = usize::try_from(index).unwrap_or(usize::MAX);
    if at >= base && at < base + size {
        let _ = write!(out, "#{}", at - base);
    } else if let Some(Some(key)) = keys.get(at) {
        let _ = write!(out, "^{{{key}}}");
    } else {
        out.push_str("!bad");
    }
}

/// The end of the rec group containing `position`: types at or beyond this
/// index are not yet in scope when the group is validated, so references to
/// them are unknown rather than forward.
fn group_end(position: usize, groups: &[(u32, u32)]) -> usize {
    groups
        .iter()
        .find(|(start, len)| {
            let start = usize::try_from(*start).ok().unwrap_or(usize::MAX);
            let len = usize::try_from(*len).ok().unwrap_or(usize::MAX);
            start <= position && position < start + len
        })
        .map(|(start, len)| {
            usize::try_from(*start).ok().unwrap_or(usize::MAX)
                + usize::try_from(*len).ok().unwrap_or(usize::MAX)
        })
        .unwrap_or(position + 1)
}

pub(crate) fn validate_types(types: &[DefType], groups: &[(u32, u32)]) -> Result<(), Error> {
    for (index, ty) in types.iter().enumerate() {
        check_indices(types, ty, index, groups)?;
    }
    // Upstream validates every subtype's supertype reference before any
    // subtype-match check: first existence in the types visible at the
    // group's position, then the backwards-reference requirement.
    // Spec: WebAssembly 3.0 §3.4.4 (recursive types).
    for (index, ty) in types.iter().enumerate() {
        let Some(super_index) = ty.supers.first().copied() else {
            continue;
        };
        let super_at = usize::try_from(super_index).ok().unwrap_or(usize::MAX);
        if super_at >= group_end(index, groups) || super_at >= types.len() {
            return Err(Error::invalid("unknown type"));
        }
        if super_at >= index {
            return Err(Error::invalid("forward use of type"));
        }
    }
    for (index, ty) in types.iter().enumerate() {
        let Some(super_index) = ty.supers.first().copied() else {
            continue;
        };
        let super_at = usize::try_from(super_index).map_err(|_| Error::invalid("unknown type"))?;
        let Some(sup) = types.get(super_at) else {
            return Err(Error::invalid("unknown type"));
        };
        if sup.is_final {
            return Err(Error::invalid("sub type of a final type"));
        }
        if !composite_matches(types, &ty.composite, &sup.composite) {
            return Err(Error::invalid_owned(format!(
                "sub type {index} does not match super type {super_index}"
            )));
        }
    }
    Ok(())
}

fn check_indices(
    types: &[DefType],
    ty: &DefType,
    position: usize,
    groups: &[(u32, u32)],
) -> Result<(), Error> {
    // Type references are backwards or inside the referencing type's own rec
    // group. Groups partition the index space in order, so every reference
    // must be below the end of the group containing `position`.
    let end = groups
        .iter()
        .find(|(start, len)| {
            usize::try_from(*start).ok().unwrap_or(usize::MAX) <= position
                && position
                    < usize::try_from(*start).ok().unwrap_or(usize::MAX)
                        + usize::try_from(*len).ok().unwrap_or(usize::MAX)
        })
        .map(|(start, len)| {
            usize::try_from(*start).ok().unwrap_or(usize::MAX)
                + usize::try_from(*len).ok().unwrap_or(usize::MAX)
        })
        .unwrap_or(position + 1);
    match &ty.composite {
        Composite::Func(func) => {
            for val in func.params.iter().chain(func.results.iter()) {
                check_val(types, *val, end)?;
            }
        }
        Composite::Struct(struct_ty) => {
            for field in &struct_ty.fields {
                check_storage(types, field.storage, end)?;
            }
        }
        Composite::Array(array) => check_storage(types, array.field.storage, end)?,
        Composite::Cont(func_type) => {
            let valid = usize::try_from(*func_type)
                .ok()
                .is_some_and(|index| index < types.len() && index < end);
            if !valid {
                return Err(Error::invalid("unknown type"));
            }
            // Continuation types must wrap function types. Spec: the
            // stack-switching proposal's type well-formedness rule.
            let wrapped = usize::try_from(*func_type)
                .ok()
                .and_then(|index| types.get(index));
            if !matches!(wrapped, Some(ty) if matches!(ty.composite, Composite::Func(_))) {
                return Err(Error::invalid("non-function type"));
            }
        }
    }
    Ok(())
}

fn check_val(types: &[DefType], val: ValType, end: usize) -> Result<(), Error> {
    let ValType::Ref(ref_ty) = val else {
        return Ok(());
    };
    let HeapType::Index(index) = ref_ty.heap else {
        return Ok(());
    };
    if usize::try_from(index)
        .ok()
        .is_some_and(|index| index < types.len() && index < end)
    {
        Ok(())
    } else {
        Err(Error::invalid("unknown type"))
    }
}

fn check_storage(types: &[DefType], storage: StorageType, end: usize) -> Result<(), Error> {
    match storage {
        StorageType::Val(val) => check_val(types, val, end),
        StorageType::I8 | StorageType::I16 => Ok(()),
    }
}

/// Validate that a value type's concrete heap index exists in the module type space.
pub(crate) fn check_valtype_heap(types: &[DefType], val: ValType) -> Result<(), Error> {
    let ValType::Ref(reference) = val else {
        return Ok(());
    };
    let HeapType::Index(index) = reference.heap else {
        return Ok(());
    };
    if type_at(types, index).is_some() {
        Ok(())
    } else {
        Err(Error::invalid("unknown type"))
    }
}

fn composite_matches(types: &[DefType], sub: &Composite, sup: &Composite) -> bool {
    match (sub, sup) {
        (Composite::Struct(sub), Composite::Struct(sup)) => {
            sub.fields.len() >= sup.fields.len()
                && sup
                    .fields
                    .iter()
                    .zip(sub.fields.iter())
                    .all(|(sup_field, sub_field)| field_matches(types, *sub_field, *sup_field))
        }
        (Composite::Array(sub), Composite::Array(sup)) => {
            field_matches(types, sub.field, sup.field)
        }
        (Composite::Func(sub), Composite::Func(sup)) => {
            // Parameters are contravariant and results are covariant.
            sub.params.len() == sup.params.len()
                && sub.results.len() == sup.results.len()
                && sup
                    .params
                    .iter()
                    .zip(sub.params.iter())
                    .all(|(sup_param, sub_param)| val_subtype(types, *sup_param, *sub_param))
                && sub
                    .results
                    .iter()
                    .zip(sup.results.iter())
                    .all(|(sub_result, sup_result)| val_subtype(types, *sub_result, *sup_result))
        }
        (Composite::Cont(sub_func), Composite::Cont(sup_func)) => {
            // Continuation types match when their wrapped function types
            // match as type uses — nominally, through the indexed closure.
            heap_subtype(
                types,
                HeapType::Index(*sub_func),
                HeapType::Index(*sup_func),
            )
        }
        _ => false,
    }
}

/// Mutable fields are invariant. Immutable fields are covariant.
fn field_matches(types: &[DefType], sub: FieldType, sup: FieldType) -> bool {
    match sup.mutability {
        Mutability::Var => sub.mutability == Mutability::Var && sub.storage == sup.storage,
        Mutability::Const => {
            sub.mutability == Mutability::Const && storage_subtype(types, sub.storage, sup.storage)
        }
    }
}

pub(crate) fn storage_subtype_pub(types: &[DefType], sub: StorageType, sup: StorageType) -> bool {
    storage_subtype(types, sub, sup)
}

fn storage_subtype(types: &[DefType], sub: StorageType, sup: StorageType) -> bool {
    match (sub, sup) {
        (StorageType::I8, StorageType::I8) | (StorageType::I16, StorageType::I16) => true,
        (StorageType::Val(sub), StorageType::Val(sup)) => val_subtype(types, sub, sup),
        _ => false,
    }
}

pub(crate) fn val_subtype(types: &[DefType], sub: ValType, sup: ValType) -> bool {
    match (sub, sup) {
        (ValType::Ref(sub), ValType::Ref(sup)) => ref_subtype(types, sub, sup),
        (left, right) => left == right,
    }
}

fn ref_subtype(types: &[DefType], sub: RefType, sup: RefType) -> bool {
    if !sup.nullable && sub.nullable {
        return false;
    }
    heap_subtype(types, sub.heap, sup.heap)
}

pub(crate) fn heap_subtype(types: &[DefType], sub: HeapType, sup: HeapType) -> bool {
    if sub == sup {
        return true;
    }
    match (sub, sup) {
        (HeapType::Index(sub_idx), HeapType::Index(sup_idx)) => {
            index_subtype(types, sub_idx, sup_idx)
        }
        (HeapType::Index(sub_idx), HeapType::Abstract(sup)) => {
            abstract_accepts_index(types, sup, sub_idx)
        }
        (HeapType::Abstract(sub), HeapType::Abstract(sup)) => abstract_subtype(sub, sup),
        (HeapType::Abstract(AbstractHeap::NoFunc), HeapType::Index(index)) => {
            type_at(types, index).is_some_and(|ty| matches!(ty.composite, Composite::Func(_)))
        }
        (HeapType::Abstract(AbstractHeap::NoCont), HeapType::Index(index)) => {
            type_at(types, index).is_some_and(|ty| matches!(ty.composite, Composite::Cont(_)))
        }
        (HeapType::Abstract(_), HeapType::Index(_)) => false,
    }
}

/// `sub` reaches `sup` by walking declared supertypes, which only point backward.
pub(crate) fn index_subtype(types: &[DefType], sub: u32, sup: u32) -> bool {
    let Some(sup_canon) = type_at(types, sup).map(|ty| ty.canon) else {
        return false;
    };
    let mut current = sub;
    let mut steps = 0usize;
    while steps <= types.len() {
        let Some(ty) = type_at(types, current) else {
            return false;
        };
        if ty.canon == sup_canon {
            return true;
        }
        let Some(next) = ty.supers.first().copied() else {
            return false;
        };
        current = next;
        steps += 1;
    }
    false
}

fn type_at(types: &[DefType], index: u32) -> Option<&DefType> {
    types.get(usize::try_from(index).ok()?)
}

fn abstract_accepts_index(types: &[DefType], sup: AbstractHeap, index: u32) -> bool {
    let Some(ty) = type_at(types, index) else {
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
            | (Composite::Cont(_), AbstractHeap::Cont)
    )
}

fn abstract_subtype(sub: AbstractHeap, sup: AbstractHeap) -> bool {
    use AbstractHeap::{
        Any, Array, Cont, Eq, Extern, Func, I31, NoCont, NoExn, NoExtern, NoFunc, None as Bottom,
        Struct,
    };
    matches!(
        (sub, sup),
        (Bottom, Any | Eq | I31 | Struct | Array)
            | (Eq | I31 | Struct | Array, Any)
            | (I31 | Struct | Array, Eq)
            | (NoFunc, Func)
            | (NoExtern, Extern)
            | (NoExn, AbstractHeap::Exn)
            | (NoCont, Cont)
    )
}

/// Coarse runtime hierarchy for a null reference of `heap`.
///
/// Concrete type indices are represented by their composite hierarchy. Nulls
/// carry their originating abstract heap so bottom types such as `nofunc` stay
/// distinguishable from ordinary `func` nulls in host-visible results.
pub(crate) fn null_heap_class(types: &[DefType], heap: HeapType) -> AbstractHeap {
    match heap {
        HeapType::Abstract(heap) => heap,
        HeapType::Index(index) => match type_at(types, index).map(|ty| &ty.composite) {
            Some(Composite::Func(_)) => AbstractHeap::Func,
            Some(Composite::Struct(_)) => AbstractHeap::Struct,
            Some(Composite::Array(_)) => AbstractHeap::Array,
            Some(Composite::Cont(_)) => AbstractHeap::Cont,
            None => AbstractHeap::None,
        },
    }
}

/// Whether `heap` belongs to the function-reference hierarchy in this module.
pub(crate) fn func_heap(types: &[DefType], heap: HeapType) -> bool {
    match heap {
        HeapType::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc) => true,
        HeapType::Index(index) => {
            type_at(types, index).is_some_and(|ty| matches!(ty.composite, Composite::Func(_)))
        }
        _ => false,
    }
}

/// Whether a reference type is inside ae-wasm's executable external value surface.
///
/// All reference hierarchies can carry null values. Non-null internal values
/// additionally require GC construction instructions, but the type itself is
/// executable and must not be rejected merely because its heap is abstract.
pub(crate) fn executable_ref(types: &[DefType], ty: ValType) -> bool {
    let ValType::Ref(ref_ty) = ty else {
        return false;
    };
    match ref_ty.heap {
        HeapType::Abstract(_) => true,
        HeapType::Index(index) => type_at(types, index).is_some(),
    }
}

/// Whether a value type can be executed by ae-wasm in this module.
pub(crate) fn executable_type(types: &[DefType], ty: ValType) -> bool {
    ty.is_num() || matches!(ty, ValType::V128) || executable_ref(types, ty)
}

/// A defined struct or array type is a subtype of `expected`.
pub(crate) fn struct_fits(types: &[DefType], actual: u32, expected: HeapType) -> bool {
    match expected {
        HeapType::Index(sup) => index_subtype(types, actual, sup),
        HeapType::Abstract(heap) => abstract_accepts_index(types, heap, actual),
    }
}
