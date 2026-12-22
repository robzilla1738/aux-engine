//! Wasm GC struct and i31 values stored in `ae-gc`.
//!
//! Allocation is [`Engine::alloc_struct`]. Struct reference fields and `i31`
//! reference fields are supported; arrays are decoded and rejected here. Type
//! identity ([`canonical_type`], [`struct_subtype`], [`array_subtype`]) is
//! structural across modules, so host callers can compare recursive types from
//! two separately decoded modules. The interpreter does not execute
//! `struct.new`, array allocation, or any other GC opcode.

use ae_gc::{GcConfig, GcField, GcHeap, PointerUpdater, Root, Trace, Tracer};

use crate::error::Error;
use crate::module::{Module, to_index};
use crate::types::{
    AbstractHeap, Composite, DefType, FieldType, HeapType, StorageType, ValType, struct_fits,
};

/// 31-bit payload mask of an `i31` reference.
///
/// Spec: WebAssembly 3.0 §2.3.4 (Reference Types) and §3.3.4 (Reference
/// Instructions).
pub(crate) const I31_BITS: u32 = 0x7FFF_FFFF;

/// A non-null 31-bit integer reference (`i31ref`).
///
/// The payload keeps only the low 31 bits of the constructed value. Null
/// `i31` values are represented as [`None`] at the field boundary, matching
/// the reference hierarchy's shared null.
///
/// Spec: WebAssembly 3.0 §3.3.4 (Reference Instructions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I31Ref(u32);

impl I31Ref {
    /// `ref.i31`: wrap the low 31 bits of `value`.
    #[must_use]
    pub fn new(value: i32) -> Self {
        Self(value.cast_unsigned() & I31_BITS)
    }

    /// Internalize a payload, dropping bits above 31.
    #[must_use]
    pub fn from_bits(bits: u32) -> Self {
        Self(bits & I31_BITS)
    }

    /// The 31-bit payload.
    #[must_use]
    pub fn bits(self) -> u32 {
        self.0
    }

    /// `i31.get_u`: zero-extend the payload.
    #[must_use]
    pub fn get_u(self) -> u32 {
        self.0
    }

    /// `i31.get_s`: sign-extend the payload from bit 30.
    #[must_use]
    pub fn get_s(self) -> i32 {
        ((self.0 << 1).cast_signed()) >> 1
    }
}

/// Canonical identity of one module type.
///
/// `canonical_index` is module-local and equal for isomorphic recursive groups
/// inside one module. `canonical_key` is structural: references embed the key
/// of the type they name, so equal keys denote equal types in any module.
///
/// Spec: WebAssembly 3.0 §3.2.2 (Type Equivalence) and §2.3.6 (Recursive
/// Types).
#[derive(Clone, Copy, Debug)]
pub struct CanonicalType<'a> {
    index: u32,
    canon: u32,
    key: &'a str,
}

impl<'a> CanonicalType<'a> {
    /// The module-local type index this identity was read from.
    #[must_use]
    pub fn index(self) -> u32 {
        self.index
    }

    /// The module-local canonical index.
    #[must_use]
    pub fn canonical_index(self) -> u32 {
        self.canon
    }

    /// The fully structural canonical key.
    #[must_use]
    pub fn canonical_key(self) -> &'a str {
        self.key
    }

    /// Whether two identities denote the same type, possibly across modules.
    #[must_use]
    pub fn same(self, other: Self) -> bool {
        self.key == other.key
    }
}

impl PartialEq for CanonicalType<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for CanonicalType<'_> {}

/// Canonical identity of module type `index`.
///
/// # Errors
/// The index is outside the module's type index space.
pub fn canonical_type(module: &Module, index: u32) -> Result<CanonicalType<'_>, Error> {
    let ty = def_type(module, index).ok_or(Error::invalid("type index"))?;
    Ok(CanonicalType {
        index,
        canon: ty.canon,
        key: &ty.canon_key,
    })
}

/// Whether the struct at `sub_index` is a subtype of the struct at
/// `sup_index`.
///
/// Concrete Wasm subtyping is nominal: the subtype is the supertype's
/// canonical identity, or reaches it through declared supertypes. Struct
/// fields were already checked for width and covariance/invariance during
/// validation.
///
/// Spec: WebAssembly 3.0 §3.4.4 (Subtyping) and §3.4.5 (type matching).
#[must_use]
pub fn struct_subtype(
    sub_module: &Module,
    sub_index: u32,
    sup_module: &Module,
    sup_index: u32,
) -> bool {
    is_composite(sub_module, sub_index, |composite| {
        matches!(composite, Composite::Struct(_))
    }) && is_composite(sup_module, sup_index, |composite| {
        matches!(composite, Composite::Struct(_))
    }) && composite_subtype(sub_module, sub_index, sup_module, sup_index)
}

/// Whether the array at `sub_index` is a subtype of the array at `sup_index`.
///
/// Array elements are covariant when the supertype element is immutable and
/// invariant when it is mutable; both rules were enforced when the declared
/// subtype was validated.
///
/// Spec: WebAssembly 3.0 §3.4.4 (Subtyping).
#[must_use]
pub fn array_subtype(
    sub_module: &Module,
    sub_index: u32,
    sup_module: &Module,
    sup_index: u32,
) -> bool {
    is_composite(sub_module, sub_index, |composite| {
        matches!(composite, Composite::Array(_))
    }) && is_composite(sup_module, sup_index, |composite| {
        matches!(composite, Composite::Array(_))
    }) && composite_subtype(sub_module, sub_index, sup_module, sup_index)
}

fn composite_subtype(
    sub_module: &Module,
    sub_index: u32,
    sup_module: &Module,
    sup_index: u32,
) -> bool {
    let Some(sub) = def_type(sub_module, sub_index) else {
        return false;
    };
    let Some(sup) = def_type(sup_module, sup_index) else {
        return false;
    };
    if sub.canon_key == sup.canon_key {
        return true;
    }
    // Declared supertypes are earlier indices in the same module, so this walk
    // is finite even for recursive groups.
    let mut pending = sub.supers.clone();
    let mut seen: Vec<u32> = Vec::new();
    while let Some(index) = pending.pop() {
        if seen.contains(&index) {
            continue;
        }
        seen.push(index);
        let Some(ty) = def_type(sub_module, index) else {
            continue;
        };
        if ty.canon_key == sup.canon_key {
            return true;
        }
        pending.extend(ty.supers.iter().copied());
    }
    false
}

fn is_composite(module: &Module, index: u32, predicate: impl FnOnce(&Composite) -> bool) -> bool {
    def_type(module, index).is_some_and(|ty| predicate(&ty.composite))
}

fn def_type(module: &Module, index: u32) -> Option<&DefType> {
    let index = usize::try_from(index).ok()?;
    module.types.get(index)
}

/// Whether a reference heap can store a non-null `i31` value.
fn i31_heap(heap: HeapType) -> bool {
    matches!(
        heap,
        HeapType::Abstract(AbstractHeap::I31 | AbstractHeap::Eq | AbstractHeap::Any)
    )
}

/// Heap that owns Wasm struct objects.
#[derive(Debug)]
pub struct Engine {
    heap: GcHeap,
}

/// Initial value for one struct field.
#[derive(Debug)]
pub enum StructInit<'a> {
    /// i8 bit pattern.
    I8(u8),
    /// i16 bit pattern.
    I16(u16),
    /// i32 bit pattern.
    I32(u32),
    /// i64 bit pattern.
    I64(u64),
    /// Null reference. The field type must be nullable.
    Null,
    /// Non-null `i31` reference. The field type must accept `i31`.
    I31(I31Ref),
    /// Reference to an allocated struct.
    Ref(&'a StructRef),
}

/// Rooted Wasm struct.
#[derive(Debug)]
pub struct StructRef {
    root: Root<WasmStruct>,
    type_index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotKind {
    I8,
    I16,
    I32,
    I64,
    Ref,
    I31,
}

struct Slot {
    bits: u64,
    kind: SlotKind,
    /// Whether this slot is a shared null (only for reference slots).
    is_null: bool,
    edge: GcField<WasmStruct>,
}

struct WasmStruct {
    type_index: u32,
    slots: Vec<Slot>,
    /// Selector fallback so a field read never indexes off the end.
    null_edge: GcField<WasmStruct>,
}

#[derive(Clone, Copy)]
enum Planned {
    I8(u8),
    I16(u16),
    I32(u32),
    I64(u64),
    Null,
    I31(I31Ref),
    I31Null,
    Ref(usize),
}

// SAFETY: every GcField owned by WasmStruct lives in `slots` or `null_edge`
// and is visited here and in update_pointers. Field bits and the type index
// are scalar data, not edges.
#[allow(unsafe_code)]
unsafe impl Trace for WasmStruct {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.null_edge);
        for slot in &self.slots {
            tracer.mark_field(&slot.edge);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.null_edge);
        for slot in &mut self.slots {
            updater.update_field(&mut slot.edge);
        }
    }

    // `slots` and `null_edge` are plain fields, so replacing an edge takes `&mut WasmStruct`
    // from the collector or `write_field`.
    const BARRIERED_EDGES: bool = true;
}

impl WasmStruct {
    fn edge_at(&self, index: usize) -> &GcField<WasmStruct> {
        match self.slots.get(index) {
            Some(slot) => &slot.edge,
            None => &self.null_edge,
        }
    }
}

impl Engine {
    /// Production cage from [`GcConfig::default`].
    ///
    /// # Errors
    /// The operating system refuses the cage reservation.
    pub fn new() -> Result<Self, Error> {
        Self::with_config(GcConfig::default())
    }

    /// # Errors
    /// The operating system refuses the cage reservation.
    pub fn with_config(config: GcConfig) -> Result<Self, Error> {
        Ok(Self {
            heap: GcHeap::with_config(config).map_err(Error::gc)?,
        })
    }

    /// Allocate struct type `type_index` with one initializer per field.
    ///
    /// # Errors
    /// `type_index` is not a struct, a field initializer does not match, or
    /// the collector cannot reserve the object.
    pub fn alloc_struct(
        &mut self,
        module: &Module,
        type_index: u32,
        inits: &[StructInit<'_>],
    ) -> Result<StructRef, Error> {
        let struct_ty = module.struct_type(type_index)?;
        if struct_ty.fields.len() != inits.len() {
            return Err(Error::invalid("field count"));
        }
        let mut children = Vec::new();
        let mut plans = Vec::new();
        plans
            .try_reserve(inits.len())
            .map_err(|_| Error::resource("struct"))?;
        for (field, init) in struct_ty.fields.iter().zip(inits) {
            plans.push(plan_field(module, *field, init, &mut children)?);
        }
        self.heap.mutate(|mut scope| {
            let mut handles = Vec::new();
            handles
                .try_reserve(children.len())
                .map_err(|_| Error::resource("struct"))?;
            for child in &children {
                handles.push(scope.handle_from_root(&child.root).map_err(Error::gc)?);
            }
            for plan in &plans {
                if let Planned::Ref(index) = plan
                    && handles.get(*index).is_none()
                {
                    return Err(Error::broken("struct field"));
                }
            }
            let mut slots = Vec::new();
            slots
                .try_reserve(plans.len())
                .map_err(|_| Error::resource("struct"))?;
            let allocated = scope
                .alloc_with(|token| {
                    for plan in &plans {
                        let (kind, bits, is_null, edge) = match *plan {
                            Planned::I8(bits) => {
                                (SlotKind::I8, u64::from(bits), false, GcField::null())
                            }
                            Planned::I16(bits) => {
                                (SlotKind::I16, u64::from(bits), false, GcField::null())
                            }
                            Planned::I32(bits) => {
                                (SlotKind::I32, u64::from(bits), false, GcField::null())
                            }
                            Planned::I64(bits) => (SlotKind::I64, bits, false, GcField::null()),
                            Planned::Null => (SlotKind::Ref, 0, true, GcField::null()),
                            Planned::I31(value) => (
                                SlotKind::I31,
                                u64::from(value.bits()),
                                false,
                                GcField::null(),
                            ),
                            Planned::I31Null => (SlotKind::I31, 0, true, GcField::null()),
                            Planned::Ref(index) => {
                                let edge = match handles.get(index).copied() {
                                    Some(handle) => token.field(handle),
                                    None => GcField::null(),
                                };
                                (SlotKind::Ref, 0, false, edge)
                            }
                        };
                        slots.push(Slot {
                            bits,
                            kind,
                            is_null,
                            edge,
                        });
                    }
                    WasmStruct {
                        type_index,
                        slots,
                        null_edge: GcField::null(),
                    }
                })
                .map_err(Error::gc)?;
            let root = scope.root(allocated).map_err(Error::gc)?;
            Ok(StructRef { root, type_index })
        })
    }

    /// # Errors
    /// The field is missing or is not an i32.
    pub fn read_i32(&mut self, object: &StructRef, field: u32) -> Result<u32, Error> {
        let bits = self.read_bits(object, field, SlotKind::I32)?;
        u32::try_from(bits & 0xFFFF_FFFF).map_err(|_| Error::broken("field"))
    }

    /// # Errors
    /// The field is missing or is not an i64.
    pub fn read_i64(&mut self, object: &StructRef, field: u32) -> Result<u64, Error> {
        self.read_bits(object, field, SlotKind::I64)
    }

    /// # Errors
    /// The field is missing or is not an i8.
    pub fn read_i8(&mut self, object: &StructRef, field: u32) -> Result<u8, Error> {
        let bits = self.read_bits(object, field, SlotKind::I8)?;
        u8::try_from(bits & 0xFF).map_err(|_| Error::broken("field"))
    }

    /// # Errors
    /// The field is missing or is not an i16.
    pub fn read_i16(&mut self, object: &StructRef, field: u32) -> Result<u16, Error> {
        let bits = self.read_bits(object, field, SlotKind::I16)?;
        u16::try_from(bits & 0xFFFF).map_err(|_| Error::broken("field"))
    }

    /// # Errors
    /// The field is missing or is not a reference.
    pub fn read_ref(&mut self, object: &StructRef, field: u32) -> Result<Option<StructRef>, Error> {
        let index = to_index(field)?;
        self.heap.mutate(|mut scope| {
            let handle = scope.handle_from_root(&object.root).map_err(Error::gc)?;
            let (is_ref, is_null) = {
                let value = scope.get(handle).map_err(Error::gc)?;
                match value.slots.get(index) {
                    Some(slot) => (slot.kind == SlotKind::Ref, slot.is_null),
                    None => return Err(Error::invalid("field")),
                }
            };
            if !is_ref {
                return Err(Error::invalid("field"));
            }
            if is_null {
                return Ok(None);
            }
            let child = scope
                .read_field(handle, |value| value.edge_at(index))
                .map_err(Error::gc)?;
            let Some(child) = child else {
                return Ok(None);
            };
            let type_index = scope.get(child).map_err(Error::gc)?.type_index;
            let root = scope.root(child).map_err(Error::gc)?;
            Ok(Some(StructRef { root, type_index }))
        })
    }

    /// Read an `i31` reference field. Null is `None`.
    ///
    /// # Errors
    /// The field is missing or is not an `i31` reference.
    pub fn read_i31(&mut self, object: &StructRef, field: u32) -> Result<Option<I31Ref>, Error> {
        let index = to_index(field)?;
        self.heap.mutate(|scope| {
            let handle = scope.handle_from_root(&object.root).map_err(Error::gc)?;
            let value = scope.get(handle).map_err(Error::gc)?;
            let slot = value.slots.get(index).ok_or(Error::invalid("field"))?;
            if slot.kind != SlotKind::I31 {
                return Err(Error::invalid("field"));
            }
            if slot.is_null {
                return Ok(None);
            }
            let bits = u32::try_from(slot.bits & u64::from(I31_BITS))
                .map_err(|_| Error::broken("field"))?;
            Ok(Some(I31Ref::from_bits(bits)))
        })
    }

    /// Run one nursery collection.
    ///
    /// # Errors
    /// The collector reports a failure.
    pub fn collect_minor(&mut self) -> Result<(), Error> {
        self.heap.collect_minor().map(|_| ()).map_err(Error::gc)
    }

    fn read_bits(&mut self, object: &StructRef, field: u32, kind: SlotKind) -> Result<u64, Error> {
        let index = to_index(field)?;
        self.heap.mutate(|scope| {
            let handle = scope.handle_from_root(&object.root).map_err(Error::gc)?;
            let value = scope.get(handle).map_err(Error::gc)?;
            let slot = value.slots.get(index).ok_or(Error::invalid("field"))?;
            if slot.kind != kind {
                return Err(Error::invalid("field"));
            }
            Ok(slot.bits)
        })
    }
}

fn plan_field<'a>(
    module: &Module,
    field: FieldType,
    init: &StructInit<'a>,
    children: &mut Vec<&'a StructRef>,
) -> Result<Planned, Error> {
    match (field.storage, init) {
        (StorageType::I8, StructInit::I8(bits)) => Ok(Planned::I8(*bits)),
        (StorageType::I16, StructInit::I16(bits)) => Ok(Planned::I16(*bits)),
        (StorageType::Val(ValType::I32), StructInit::I32(bits)) => Ok(Planned::I32(*bits)),
        (StorageType::Val(ValType::I64), StructInit::I64(bits)) => Ok(Planned::I64(*bits)),
        (StorageType::Val(ValType::Ref(ref_ty)), StructInit::Null) => {
            if ref_ty.nullable {
                if i31_heap(ref_ty.heap) {
                    Ok(Planned::I31Null)
                } else {
                    Ok(Planned::Null)
                }
            } else {
                Err(Error::invalid("null field"))
            }
        }
        (StorageType::Val(ValType::Ref(ref_ty)), StructInit::I31(value)) => {
            if i31_heap(ref_ty.heap) {
                Ok(Planned::I31(*value))
            } else {
                Err(Error::invalid("field type"))
            }
        }
        (StorageType::Val(ValType::Ref(ref_ty)), StructInit::Ref(child)) => {
            if !struct_fits(&module.types, child.type_index, ref_ty.heap) {
                return Err(Error::invalid("field type"));
            }
            let index = children.len();
            children.push(child);
            Ok(Planned::Ref(index))
        }
        (StorageType::Val(ValType::F32 | ValType::F64 | ValType::V128), _) => {
            Err(Error::unsupported("struct field"))
        }
        _ => Err(Error::invalid("field")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_gc::cage::CAGE_CHUNK_SIZE;

    fn test_engine() -> Result<Engine, Error> {
        Engine::with_config(GcConfig {
            reserved_bytes: 16 * CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })
    }

    fn leb(mut value: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let low = value & 0x7F;
            value >>= 7;
            let Ok(mut byte) = u8::try_from(low) else {
                break;
            };
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
        out
    }

    fn section(id: u8, payload: &[u8]) -> Result<Vec<u8>, Error> {
        let len = u32::try_from(payload.len()).map_err(|_| Error::resource("section"))?;
        let mut out = vec![id];
        out.extend(leb(len));
        out.extend_from_slice(payload);
        Ok(out)
    }

    /// A module whose only section is a type section holding `rectypes`.
    fn module(rectypes: &[&[u8]]) -> Result<Module, Error> {
        let count = u32::try_from(rectypes.len()).unwrap_or(0);
        let mut payload = leb(count);
        for rectype in rectypes {
            payload.extend_from_slice(rectype);
        }
        let mut bytes = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        bytes.extend(section(1, &payload)?);
        Module::parse(&bytes)
    }

    // (rec (struct (field (ref null 1))) (struct (field (ref null 0))))
    const MUTUAL: &[u8] = &[
        0x4e, 0x02, 0x5f, 0x01, 0x63, 0x01, 0x00, 0x5f, 0x01, 0x63, 0x00, 0x00,
    ];
    // The same group one index later, so its members reference 2 and 1.
    const MUTUAL_AT_1: &[u8] = &[
        0x4e, 0x02, 0x5f, 0x01, 0x63, 0x02, 0x00, 0x5f, 0x01, 0x63, 0x01, 0x00,
    ];
    // The same group two indices later, so its members reference 3 and 2.
    const MUTUAL_AT_2: &[u8] = &[
        0x4e, 0x02, 0x5f, 0x01, 0x63, 0x03, 0x00, 0x5f, 0x01, 0x63, 0x02, 0x00,
    ];
    // (struct (field (ref null 0))) — a singleton self-recursive group.
    const SELF_REF: &[u8] = &[0x5f, 0x01, 0x63, 0x00, 0x00];
    // The same shape as a singleton at index 1, referencing itself.
    const SELF_REF_AT_1: &[u8] = &[0x5f, 0x01, 0x63, 0x01, 0x00];
    const EMPTY: &[u8] = &[0x5f, 0x00];

    #[test]
    fn recursive_groups_canonicalize_structurally() -> Result<(), Error> {
        let first = module(&[MUTUAL])?;
        let shifted = module(&[EMPTY, MUTUAL_AT_1])?;
        let head = canonical_type(&first, 0)?;
        let shifted_head = canonical_type(&shifted, 1)?;
        assert_eq!(head, shifted_head);
        assert!(head.same(shifted_head));
        assert_ne!(head.index(), shifted_head.index());
        assert!(canonical_type(&first, 1)?.same(canonical_type(&shifted, 2)?));

        // Distinct shape and sibling member are not the same type.
        let lone = module(&[SELF_REF])?;
        assert!(!head.same(canonical_type(&lone, 0)?));
        assert!(!canonical_type(&first, 0)?.same(canonical_type(&first, 1)?));

        // Isomorphic groups inside one module share a canonical index.
        let twice = module(&[MUTUAL, MUTUAL_AT_2])?;
        assert_eq!(
            canonical_type(&twice, 0)?.canonical_index(),
            canonical_type(&twice, 2)?.canonical_index()
        );
        assert_eq!(
            canonical_type(&twice, 1)?.canonical_index(),
            canonical_type(&twice, 3)?.canonical_index()
        );
        assert_ne!(
            canonical_type(&twice, 0)?.canonical_index(),
            canonical_type(&twice, 1)?.canonical_index()
        );

        // A self-recursive singleton keeps the same key wherever it sits.
        let later = module(&[EMPTY, SELF_REF_AT_1])?;
        let base = canonical_type(&lone, 0)?;
        let at_one = canonical_type(&later, 1)?;
        assert_eq!(base, at_one);
        assert_eq!(base.canonical_key(), at_one.canonical_key());

        assert!(matches!(
            canonical_type(&first, 99),
            Err(Error::Invalid {
                detail: "type index"
            })
        ));
        Ok(())
    }

    // (sub (struct (field i32)))
    const STRUCT_BASE: &[u8] = &[0x50, 0x00, 0x5f, 0x01, 0x7f, 0x00];
    // (sub 0 (struct (field i32) (field i64)))
    const STRUCT_MID: &[u8] = &[0x50, 0x01, 0x00, 0x5f, 0x02, 0x7f, 0x00, 0x7e, 0x00];
    // (sub 1 (struct (field i32) (field i64) (field v128)))
    const STRUCT_TOP: &[u8] = &[
        0x50, 0x01, 0x01, 0x5f, 0x03, 0x7f, 0x00, 0x7e, 0x00, 0x7b, 0x00,
    ];
    const STRUCT_I64: &[u8] = &[0x50, 0x00, 0x5f, 0x01, 0x7e, 0x00];

    // (sub (array (ref null any)))
    const ARRAY_ANY: &[u8] = &[0x50, 0x00, 0x5e, 0x6e, 0x00];
    // (sub 0 (array (ref null struct)))
    const ARRAY_STRUCT: &[u8] = &[0x50, 0x01, 0x00, 0x5e, 0x6b, 0x00];
    const ARRAY_MUT_I32: &[u8] = &[0x5e, 0x7f, 0x01];
    const ARRAY_CONST_I32: &[u8] = &[0x5e, 0x7f, 0x00];
    // (sub (array (field (ref null any)) (mut ...)))
    const ARRAY_ANY_MUT: &[u8] = &[0x50, 0x00, 0x5e, 0x6e, 0x01];
    // (sub 0 (array (field (ref null struct)) (mut ...)))
    const ARRAY_STRUCT_MUT: &[u8] = &[0x50, 0x01, 0x00, 0x5e, 0x6b, 0x01];

    #[test]
    fn struct_subtyping_walks_declared_supers_across_modules() -> Result<(), Error> {
        let chain = module(&[STRUCT_BASE, STRUCT_MID, STRUCT_TOP])?;
        assert!(struct_subtype(&chain, 0, &chain, 0));
        assert!(struct_subtype(&chain, 1, &chain, 0));
        assert!(struct_subtype(&chain, 2, &chain, 1));
        assert!(struct_subtype(&chain, 2, &chain, 0));
        assert!(!struct_subtype(&chain, 0, &chain, 1));
        assert!(!struct_subtype(&chain, 1, &chain, 2));
        assert!(!struct_subtype(&chain, 0, &chain, 2));

        // Canonical identity works across modules; the declared chain links a
        // concrete subtype to the same supertype in another module.
        let base = module(&[STRUCT_BASE])?;
        assert_eq!(canonical_type(&base, 0)?, canonical_type(&chain, 0)?);
        assert!(struct_subtype(&base, 0, &chain, 0));
        assert!(struct_subtype(&chain, 2, &base, 0));
        assert!(!struct_subtype(&base, 0, &chain, 2));

        let unrelated = module(&[STRUCT_I64])?;
        assert!(!struct_subtype(&chain, 0, &unrelated, 0));
        assert!(!struct_subtype(&unrelated, 0, &chain, 0));

        // Arrays are not structs, even with matching declared supertypes.
        let arrays = module(&[ARRAY_ANY, ARRAY_STRUCT])?;
        assert!(!struct_subtype(&chain, 0, &arrays, 0));
        assert!(!array_subtype(&chain, 1, &chain, 0));
        assert!(!struct_subtype(&chain, 9, &chain, 0));
        Ok(())
    }

    #[test]
    fn array_subtyping_is_nominal_and_field_variance_is_validated() -> Result<(), Error> {
        let arrays = module(&[ARRAY_ANY, ARRAY_STRUCT, ARRAY_MUT_I32, ARRAY_CONST_I32])?;
        // Immutable array elements are covariant: structref <: anyref.
        assert!(array_subtype(&arrays, 1, &arrays, 0));
        assert!(!array_subtype(&arrays, 0, &arrays, 1));
        assert!(array_subtype(&arrays, 2, &arrays, 2));
        // Identical mutability and element storage are equal; differing
        // mutability is neither direction without a declared subtype edge.
        assert!(!array_subtype(&arrays, 2, &arrays, 3));
        assert!(!array_subtype(&arrays, 3, &arrays, 2));
        assert!(!array_subtype(&arrays, 0, &arrays, 2));
        assert!(!struct_subtype(&arrays, 1, &arrays, 0));

        // Canonical identity is structural across modules.
        let same = module(&[ARRAY_MUT_I32])?;
        assert!(array_subtype(&same, 0, &arrays, 2));
        assert!(!array_subtype(&same, 0, &arrays, 3));

        // Mutable element storage is invariant, so a narrower element type
        // cannot even be declared as a subtype.
        assert!(matches!(
            module(&[ARRAY_ANY_MUT, ARRAY_STRUCT_MUT]),
            Err(Error::InvalidOwned { .. })
        ));
        Ok(())
    }

    #[test]
    fn i31_conversions_wrap_and_extend() {
        assert_eq!(I31Ref::new(0).get_s(), 0);
        assert_eq!(I31Ref::new(0).get_u(), 0);
        assert_eq!(I31Ref::new(1_234).get_s(), 1_234);
        assert_eq!(I31Ref::new(1_234).get_u(), 1_234);
        assert_eq!(I31Ref::new(-1).get_s(), -1);
        assert_eq!(I31Ref::new(-1).get_u(), I31_BITS);
        assert_eq!(I31Ref::new(-1).bits(), I31_BITS);

        // Bit 30 is the sign bit; i31 payloads wrap rather than trap.
        assert_eq!(I31Ref::new(-1_073_741_824).get_s(), -1_073_741_824);
        assert_eq!(I31Ref::new(1_073_741_824).get_s(), -1_073_741_824);
        assert_eq!(I31Ref::new(1_073_741_824).get_u(), 1_073_741_824);
        assert_eq!(I31Ref::new(1_073_741_823).get_s(), 1_073_741_823);

        // `ref.i31` keeps only the low 31 bits.
        assert_eq!(I31Ref::new(i32::MIN).bits(), 0);
        assert_eq!(I31Ref::new(i32::MIN).get_s(), 0);
        assert_eq!(I31Ref::from_bits(0xFFFF_FFFF).bits(), I31_BITS);
        assert_eq!(I31Ref::from_bits(0xFFFF_FFFF).get_s(), -1);
        assert_eq!(I31Ref::from_bits(0x1234_5678).bits(), 0x1234_5678);
        assert_eq!(I31Ref::from_bits(0x1234_5678).get_s(), 0x1234_5678);
    }

    // (struct (field (ref i31)))
    const I31_NON_NULL: &[u8] = &[0x5f, 0x01, 0x64, 0x6c, 0x00];
    // (struct (field (ref null i31)))
    const I31_NULLABLE: &[u8] = &[0x5f, 0x01, 0x63, 0x6c, 0x00];
    // (struct (field (ref null any)))
    const ANY_NULLABLE: &[u8] = &[0x5f, 0x01, 0x63, 0x6e, 0x00];
    // (struct (field (ref null struct)))
    const STRUCT_NULLABLE: &[u8] = &[0x5f, 0x01, 0x63, 0x6b, 0x00];
    // (struct (field i32))
    const I32_FIELD: &[u8] = &[0x5f, 0x01, 0x7f, 0x00];

    #[test]
    fn i31_fields_allocate_and_survive_collection() -> Result<(), Error> {
        let mut engine = test_engine()?;
        let module = module(&[
            I31_NON_NULL,
            I31_NULLABLE,
            ANY_NULLABLE,
            STRUCT_NULLABLE,
            I32_FIELD,
        ])?;

        let object = engine.alloc_struct(&module, 0, &[StructInit::I31(I31Ref::new(-2))])?;
        engine.collect_minor()?;
        let value = engine
            .read_i31(&object, 0)?
            .ok_or(Error::invalid("missing i31"))?;
        assert_eq!(value.get_s(), -2);
        assert!(matches!(
            engine.read_ref(&object, 0),
            Err(Error::Invalid { detail: "field" })
        ));
        assert!(matches!(
            engine.read_i32(&object, 0),
            Err(Error::Invalid { detail: "field" })
        ));

        // A null `i31` is distinct from a non-null payload that happens to be 0.
        assert!(matches!(
            engine.alloc_struct(&module, 0, &[StructInit::Null]),
            Err(Error::Invalid {
                detail: "null field"
            })
        ));
        let nulled = engine.alloc_struct(&module, 1, &[StructInit::Null])?;
        assert!(engine.read_i31(&nulled, 0)?.is_none());
        let signed =
            engine.alloc_struct(&module, 1, &[StructInit::I31(I31Ref::new(0x4000_0000))])?;
        let value = engine
            .read_i31(&signed, 0)?
            .ok_or(Error::invalid("missing i31"))?;
        assert_eq!(value.get_s(), -0x4000_0000);

        // `i31` is a subtype of `eq` and `any`, but not of `struct`.
        let any = engine.alloc_struct(&module, 2, &[StructInit::I31(I31Ref::from_bits(7))])?;
        assert_eq!(engine.read_i31(&any, 0)?.map(I31Ref::get_u), Some(7));
        assert!(matches!(
            engine.alloc_struct(&module, 3, &[StructInit::I31(I31Ref::new(1))]),
            Err(Error::Invalid {
                detail: "field type"
            })
        ));

        let scalar = engine.alloc_struct(&module, 4, &[StructInit::I32(5)])?;
        assert!(matches!(
            engine.alloc_struct(&module, 4, &[StructInit::I31(I31Ref::new(1))]),
            Err(Error::Invalid { detail: "field" })
        ));
        assert!(matches!(
            engine.read_i31(&scalar, 0),
            Err(Error::Invalid { detail: "field" })
        ));
        assert!(matches!(
            engine.read_i31(&scalar, 7),
            Err(Error::Invalid { detail: "field" })
        ));
        Ok(())
    }
}
