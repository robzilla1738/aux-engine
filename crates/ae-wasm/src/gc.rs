//! Wasm GC struct values stored in `ae-gc`.
//!
//! Allocation is [`Engine::alloc_struct`]. The interpreter does not execute
//! `struct.new`, array allocation, or any other GC opcode. Array types are
//! decoded and rejected here.

use ae_gc::{GcConfig, GcField, GcHeap, PointerUpdater, Root, Trace, Tracer};

use crate::error::Error;
use crate::module::{Module, to_index};
use crate::types::{FieldType, StorageType, ValType, struct_fits};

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
}

struct Slot {
    bits: u64,
    kind: SlotKind,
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
                        let (kind, bits, edge) = match *plan {
                            Planned::I8(bits) => (SlotKind::I8, u64::from(bits), GcField::null()),
                            Planned::I16(bits) => (SlotKind::I16, u64::from(bits), GcField::null()),
                            Planned::I32(bits) => (SlotKind::I32, u64::from(bits), GcField::null()),
                            Planned::I64(bits) => (SlotKind::I64, bits, GcField::null()),
                            Planned::Null => (SlotKind::Ref, 0, GcField::null()),
                            Planned::Ref(index) => {
                                let edge = match handles.get(index).copied() {
                                    Some(handle) => token.field(handle),
                                    None => GcField::null(),
                                };
                                (SlotKind::Ref, 0, edge)
                            }
                        };
                        slots.push(Slot { bits, kind, edge });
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
            let is_ref = {
                let value = scope.get(handle).map_err(Error::gc)?;
                match value.slots.get(index) {
                    Some(slot) => slot.kind == SlotKind::Ref,
                    None => return Err(Error::invalid("field")),
                }
            };
            if !is_ref {
                return Err(Error::invalid("field"));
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
                Ok(Planned::Null)
            } else {
                Err(Error::invalid("null field"))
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
