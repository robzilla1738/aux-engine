//! Module types, including Wasm GC struct and array forms.
//!
//! Spec: WebAssembly 3.0 §2.3 (Types) and §3.3 (Type validation). A bare
//! composite type is a final subtype with no supertype. Declared supertypes
//! must be earlier indices, so the hierarchy cannot cycle.

use crate::error::Error;

/// Maximum i32 memory, in pages (`2^(32-16)`).
pub(crate) const MAX_I32_PAGES: u64 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbstractHeap {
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DefType {
    pub is_final: bool,
    pub supers: Vec<u32>,
    pub composite: Composite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalType {
    pub mutable: bool,
    pub ty: ValType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemType {
    pub minimum: u32,
    pub maximum: Option<u32>,
}

impl MemType {
    pub(crate) fn matches_import(self, actual: Self) -> bool {
        if actual.minimum < self.minimum {
            return false;
        }
        match self.maximum {
            None => true,
            Some(max) => matches!(actual.maximum, Some(actual_max) if actual_max <= max),
        }
    }
}

pub(crate) fn check_i32_limits(min: u64, max: Option<u64>) -> Result<MemType, Error> {
    if min > MAX_I32_PAGES {
        return Err(Error::invalid("memory minimum"));
    }
    let minimum = u32::try_from(min).map_err(|_| Error::invalid("memory minimum"))?;
    let maximum = match max {
        None => None,
        Some(max) if min <= max && max <= MAX_I32_PAGES => {
            Some(u32::try_from(max).map_err(|_| Error::invalid("memory maximum"))?)
        }
        Some(_) => return Err(Error::invalid("memory maximum")),
    };
    Ok(MemType { minimum, maximum })
}

/// Spec: WebAssembly 3.0 §3.3. Each declared supertype is an earlier type, is
/// not final, and the composite type matches it.
pub(crate) fn validate_types(types: &[DefType]) -> Result<(), Error> {
    for ty in types {
        check_indices(types, ty)?;
    }
    for ty in types {
        let Some(super_index) = ty.supers.first().copied() else {
            continue;
        };
        let super_at = usize::try_from(super_index).map_err(|_| Error::invalid("supertype"))?;
        let Some(sup) = types.get(super_at) else {
            return Err(Error::invalid("supertype"));
        };
        if sup.is_final {
            return Err(Error::invalid("subtype of a final type"));
        }
        if !composite_matches(types, &ty.composite, &sup.composite) {
            return Err(Error::invalid("subtype does not match its supertype"));
        }
    }
    Ok(())
}

fn check_indices(types: &[DefType], ty: &DefType) -> Result<(), Error> {
    match &ty.composite {
        Composite::Func(func) => {
            for val in func.params.iter().chain(func.results.iter()) {
                check_val(types, *val)?;
            }
        }
        Composite::Struct(struct_ty) => {
            for field in &struct_ty.fields {
                check_storage(types, field.storage)?;
            }
        }
        Composite::Array(array) => check_storage(types, array.field.storage)?,
    }
    Ok(())
}

fn check_val(types: &[DefType], val: ValType) -> Result<(), Error> {
    let ValType::Ref(ref_ty) = val else {
        return Ok(());
    };
    let HeapType::Index(index) = ref_ty.heap else {
        return Ok(());
    };
    if usize::try_from(index)
        .ok()
        .is_some_and(|index| index < types.len())
    {
        Ok(())
    } else {
        Err(Error::invalid("unknown type"))
    }
}

fn check_storage(types: &[DefType], storage: StorageType) -> Result<(), Error> {
    match storage {
        StorageType::Val(val) => check_val(types, val),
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

fn heap_subtype(types: &[DefType], sub: HeapType, sup: HeapType) -> bool {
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
        (HeapType::Abstract(_), HeapType::Index(_)) => false,
    }
}

/// `sub` reaches `sup` by walking declared supertypes, which only point backward.
pub(crate) fn index_subtype(types: &[DefType], sub: u32, sup: u32) -> bool {
    let mut current = sub;
    let mut steps = 0usize;
    while steps <= types.len() {
        if current == sup {
            return true;
        }
        let Some(next) = type_at(types, current).and_then(|ty| ty.supers.first().copied()) else {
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
    )
}

fn abstract_subtype(sub: AbstractHeap, sup: AbstractHeap) -> bool {
    use AbstractHeap::{
        Any, Array, Eq, Extern, Func, I31, NoExn, NoExtern, NoFunc, None as Bottom, Struct,
    };
    matches!(
        (sub, sup),
        (Bottom, Any | Eq | I31 | Struct | Array)
            | (Eq | I31 | Struct | Array, Any)
            | (I31 | Struct | Array, Eq)
            | (NoFunc, Func)
            | (NoExtern, Extern)
            | (NoExn, AbstractHeap::Exn)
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
