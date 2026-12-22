use super::*;

#[derive(Debug)]
pub(super) enum TableSlots {
    Func(Vec<Option<u32>>),
    Extern(Vec<Option<u64>>),
    /// Internal-hierarchy or exception reference values. Nulls carry their
    /// hierarchy bottom tag, so slots are fully typed values.
    Refs(Vec<Value>),
}

impl TableSlots {
    fn len(&self) -> usize {
        match self {
            Self::Func(slots) => slots.len(),
            Self::Extern(slots) => slots.len(),
            Self::Refs(slots) => slots.len(),
        }
    }

    fn kind(&self) -> ElemKind {
        match self {
            Self::Func(_) => ElemKind::Func,
            Self::Extern(_) => ElemKind::Extern,
            Self::Refs(_) => ElemKind::Refs,
        }
    }
}

/// Shared storage for one element segment's evaluated references.
///
/// Element items evaluate once at instantiation into references. `table.init`
/// copies those references and `elem.drop` empties the segment, so the same
/// object identity is observed by every copy.
#[derive(Clone, Debug)]
pub(crate) struct SharedElem {
    inner: Rc<RefCell<Vec<Value>>>,
}

impl SharedElem {
    fn new(values: Vec<Value>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(values)),
        }
    }

    pub(super) fn borrow(&self) -> std::cell::Ref<'_, Vec<Value>> {
        self.inner.borrow()
    }

    fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<Value>> {
        self.inner.borrow_mut()
    }
}

#[derive(Debug)]
pub(crate) struct TableInstance {
    pub(super) slots: TableSlots,
    pub(super) maximum: Option<u64>,
    pub(super) nullable: bool,
    /// Memory64-style 64-bit index type: operands and sizes are `i64`.
    pub(super) table64: bool,
}

impl TableInstance {
    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn kind(&self) -> ElemKind {
        self.slots.kind()
    }
}

impl StoreInner {
    pub(super) fn table_instance(&self, env: usize, index: u32) -> Result<SharedTable, Error> {
        self.env(env)?
            .tables
            .get(to_index(index)?)
            .cloned()
            .ok_or(Error::broken("table"))
    }

    pub(super) fn table_func(&self, env: usize, table: u32, index: u64) -> Result<u32, Error> {
        let shared = self.table_instance(env, table)?;
        let len = shared.borrow().len();
        if usize::try_from(index).unwrap_or(usize::MAX) >= len {
            return Err(Trap::UndefinedElement.into());
        }
        match self.table_get(env, table, index)? {
            Value::FuncRef(Some(func)) => Ok(func),
            Value::FuncRef(None) => Err(Trap::UninitializedElement.into()),
            Value::ExternRef(_)
            | Value::NullRef(_)
            | Value::I32(_)
            | Value::I64(_)
            | Value::F32(_)
            | Value::F64(_)
            | Value::V128(_)
            | Value::ExnRef(_)
            | Value::ContRef(_)
            | Value::I31Ref(_)
            | Value::StructRef(_)
            | Value::ArrayRef(_) => Err(Error::broken("table")),
        }
    }

    /// Spec: WebAssembly 3.0 §4.4.6 (`table.get`).
    pub(super) fn table_get(&self, env: usize, table: u32, index: u64) -> Result<Value, Error> {
        let at = usize::try_from(index).unwrap_or(usize::MAX);
        let shared = self.table_instance(env, table)?;
        match &shared.borrow().slots {
            TableSlots::Func(slots) => slots
                .get(at)
                .copied()
                .map(Value::FuncRef)
                .ok_or(Trap::OutOfBoundsTable.into()),
            TableSlots::Extern(slots) => slots
                .get(at)
                .copied()
                .map(Value::ExternRef)
                .ok_or(Trap::OutOfBoundsTable.into()),
            TableSlots::Refs(slots) => slots.get(at).cloned().ok_or(Trap::OutOfBoundsTable.into()),
        }
    }

    pub(super) fn write_func(
        &mut self,
        env: usize,
        table: u32,
        index: u64,
        value: Option<u32>,
    ) -> Result<(), Error> {
        let shared = self.table_instance(env, table)?;
        let mut table = shared.borrow_mut();
        let TableSlots::Func(slots) = &mut table.slots else {
            return Err(Error::broken("table"));
        };
        let slot = slots
            .get_mut(usize::try_from(index).map_err(|_| Trap::OutOfBoundsTable)?)
            .ok_or(Trap::OutOfBoundsTable)?;
        *slot = value;
        Ok(())
    }

    pub(super) fn write_extern(
        &mut self,
        env: usize,
        table: u32,
        index: u64,
        value: Option<u64>,
    ) -> Result<(), Error> {
        let shared = self.table_instance(env, table)?;
        let mut table = shared.borrow_mut();
        let TableSlots::Extern(slots) = &mut table.slots else {
            return Err(Error::broken("table"));
        };
        let slot = slots
            .get_mut(usize::try_from(index).map_err(|_| Trap::OutOfBoundsTable)?)
            .ok_or(Trap::OutOfBoundsTable)?;
        *slot = value;
        Ok(())
    }

    pub(super) fn write_refs(
        &mut self,
        env: usize,
        table: u32,
        index: u64,
        value: Value,
    ) -> Result<(), Error> {
        let shared = self.table_instance(env, table)?;
        let mut table = shared.borrow_mut();
        let TableSlots::Refs(slots) = &mut table.slots else {
            return Err(Error::broken("table"));
        };
        let slot = slots
            .get_mut(usize::try_from(index).map_err(|_| Trap::OutOfBoundsTable)?)
            .ok_or(Trap::OutOfBoundsTable)?;
        *slot = value;
        Ok(())
    }

    /// Copy `n` slots from element segment `elem` at `src` into the table at
    /// `dest`. A null item writes a null slot. The segment element type matches
    /// the table.
    pub(super) fn table_init(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        elem: u32,
        table: u32,
    ) -> Result<(), Error> {
        let len = pop_i32(stack)?;
        let src = pop_i32(stack)?;
        let dest = pop_addr(stack)?;
        let elem_at = to_index(elem)?;
        let shared = self.table_instance(env, table)?;
        let (table_len, table_kind, table_nullable) = {
            let table = shared.borrow();
            (table.len(), table.kind(), table.nullable)
        };
        let env_ref = self.env(env)?;
        let segment = env_ref
            .module
            .elements
            .get(elem_at)
            .ok_or(Error::broken("element"))?;
        if table_kind != segment.kind || (!table_nullable && segment.nullable) {
            return Err(Error::broken("element"));
        }
        let storage = env_ref
            .elements
            .get(elem_at)
            .cloned()
            .ok_or(Error::broken("element"))?;
        let items = storage.borrow();
        let seg_len = items.len();
        table_range_fits(dest, u64::from(len), table_len)?;
        table_range_fits(u64::from(src), u64::from(len), seg_len)?;
        let start = usize::try_from(dest).map_err(|_| Error::broken("table"))?;
        let from = usize::try_from(src).map_err(|_| Error::broken("table"))?;
        let count = usize::try_from(len).map_err(|_| Error::broken("table"))?;
        let (start, from, count) = (start, from, count);
        let mut table = shared.borrow_mut();
        copy_values(&mut table.slots, &items, start, from, count)
    }

    /// Copy `n` slots from `src` to `dest` within or between matching tables.
    pub(super) fn table_copy(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        dst: u32,
        src: u32,
    ) -> Result<(), Error> {
        let len = pop_addr(stack)?;
        let src_index = pop_addr(stack)?;
        let dest_index = pop_addr(stack)?;
        let dst_shared = self.table_instance(env, dst)?;
        let src_shared = self.table_instance(env, src)?;
        let (dst_len, dst_kind, dst_nullable) = {
            let table = dst_shared.borrow();
            (table.len(), table.kind(), table.nullable)
        };
        let (src_len, src_kind) = {
            let table = src_shared.borrow();
            (table.len(), table.kind())
        };
        table_range_fits(dest_index, len, dst_len)?;
        table_range_fits(src_index, len, src_len)?;
        if dst_kind != src_kind || (!dst_nullable && src_shared.borrow().nullable) {
            return Err(Error::broken("table"));
        }
        if dst_shared.same(&src_shared) {
            let mut table = dst_shared.borrow_mut();
            return match &mut table.slots {
                TableSlots::Func(slots) => {
                    copy_within_slots(slots.as_mut_slice(), dest_index, src_index, len)
                }
                TableSlots::Extern(slots) => {
                    copy_within_slots(slots.as_mut_slice(), dest_index, src_index, len)
                }
                TableSlots::Refs(slots) => {
                    copy_within_slots(slots.as_mut_slice(), dest_index, src_index, len)
                }
            };
        }
        let dest_index = usize::try_from(dest_index).map_err(|_| Error::broken("table"))?;
        let src_index = usize::try_from(src_index).map_err(|_| Error::broken("table"))?;
        let len = usize::try_from(len).map_err(|_| Error::broken("table"))?;
        let dest_end = dest_index.checked_add(len).ok_or(Error::broken("table"))?;
        let src_end = src_index.checked_add(len).ok_or(Error::broken("table"))?;
        let mut dst_table = dst_shared.borrow_mut();
        let src_table = src_shared.borrow();
        match (&mut dst_table.slots, &src_table.slots) {
            (TableSlots::Func(dest), TableSlots::Func(source)) => {
                let to = dest
                    .get_mut(dest_index..dest_end)
                    .ok_or(Error::broken("table"))?;
                let from = source
                    .get(src_index..src_end)
                    .ok_or(Error::broken("table"))?;
                if to.len() != from.len() {
                    return Err(Error::broken("table"));
                }
                to.copy_from_slice(from);
            }
            (TableSlots::Extern(dest), TableSlots::Extern(source)) => {
                let to = dest
                    .get_mut(dest_index..dest_end)
                    .ok_or(Error::broken("table"))?;
                let from = source
                    .get(src_index..src_end)
                    .ok_or(Error::broken("table"))?;
                if to.len() != from.len() {
                    return Err(Error::broken("table"));
                }
                to.copy_from_slice(from);
            }
            (TableSlots::Refs(dest), TableSlots::Refs(source)) => {
                let to = dest
                    .get_mut(dest_index..dest_end)
                    .ok_or(Error::broken("table"))?;
                let from = source
                    .get(src_index..src_end)
                    .ok_or(Error::broken("table"))?;
                if to.len() != from.len() {
                    return Err(Error::broken("table"));
                }
                to.clone_from_slice(from);
            }
            _ => {
                return Err(Error::broken("table"));
            }
        }
        Ok(())
    }

    /// Spec: WebAssembly 3.0 §4.4.6 (`table.grow`).
    pub(super) fn table_grow(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        table: u32,
    ) -> Result<(), Error> {
        let delta = pop_addr(stack)?;
        let shared = self.table_instance(env, table)?;
        let (nullable, kind, old, maximum) = {
            let table = shared.borrow();
            let old = u64::try_from(table.len()).map_err(|_| Error::broken("table"))?;
            // A 32-bit table can never exceed u32::MAX slots even without a
            // declared maximum: fold that width cap into the growth bound.
            let maximum = if table.table64 {
                table.maximum
            } else {
                Some(
                    table
                        .maximum
                        .map_or(u64::from(u32::MAX), |max| max.min(u64::from(u32::MAX))),
                )
            };
            (table.nullable, table.kind(), old, maximum)
        };
        let wide = shared.borrow().table64;
        let grown = match kind {
            ElemKind::Func => {
                let filler = pop_funcref(stack)?;
                reject_null_write(nullable, filler.is_some())?;
                let mut table = shared.borrow_mut();
                let TableSlots::Func(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                grow_into(slots, old, delta, maximum, filler, wide)
            }
            ElemKind::Extern => {
                let filler = pop_externref(stack)?;
                reject_null_write(nullable, filler.is_some())?;
                let mut table = shared.borrow_mut();
                let TableSlots::Extern(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                grow_into(slots, old, delta, maximum, filler, wide)
            }
            ElemKind::Refs => {
                let filler = pop(stack)?;
                if !matches!(
                    filler,
                    Value::NullRef(_)
                        | Value::I31Ref(_)
                        | Value::StructRef(_)
                        | Value::ArrayRef(_)
                        | Value::ExnRef(_)
                        | Value::ContRef(_)
                ) {
                    return Err(Error::broken("table"));
                }
                reject_null_write(nullable, !ref_is_null(&filler))?;
                let mut table = shared.borrow_mut();
                let TableSlots::Refs(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                grow_into(slots, old, delta, maximum, filler, wide)
            }
        };
        if shared.borrow().table64 {
            stack.push(Value::I64(grown));
        } else {
            stack.push(Value::I32(u32::try_from(grown).unwrap_or(u32::MAX)));
        }
        Ok(())
    }

    /// Spec: WebAssembly 3.0 §4.4.6 (`table.fill`).
    pub(super) fn table_fill(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        table: u32,
    ) -> Result<(), Error> {
        let len = pop_addr(stack)?;
        let shared = self.table_instance(env, table)?;
        let (nullable, kind) = {
            let table = shared.borrow();
            (table.nullable, table.kind())
        };
        match kind {
            ElemKind::Func => {
                let filler = pop_funcref(stack)?;
                reject_null_write(nullable, filler.is_some())?;
                let dest = pop_addr(stack)?;
                let mut table = shared.borrow_mut();
                let TableSlots::Func(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                fill_range(slots, dest, len, filler)
            }
            ElemKind::Extern => {
                let filler = pop_externref(stack)?;
                reject_null_write(nullable, filler.is_some())?;
                let dest = pop_addr(stack)?;
                let mut table = shared.borrow_mut();
                let TableSlots::Extern(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                fill_range(slots, dest, len, filler)
            }
            ElemKind::Refs => {
                let filler = pop(stack)?;
                if !matches!(
                    filler,
                    Value::NullRef(_)
                        | Value::I31Ref(_)
                        | Value::StructRef(_)
                        | Value::ArrayRef(_)
                        | Value::ExnRef(_)
                        | Value::ContRef(_)
                ) {
                    return Err(Error::broken("table"));
                }
                reject_null_write(nullable, !ref_is_null(&filler))?;
                let dest = pop_addr(stack)?;
                let mut table = shared.borrow_mut();
                let TableSlots::Refs(slots) = &mut table.slots else {
                    return Err(Error::broken("table"));
                };
                fill_range(slots, dest, len, filler)
            }
        }
    }

    pub(super) fn table_nullable(&self, env: usize, index: u32) -> Result<bool, Error> {
        Ok(self.table_instance(env, index)?.borrow().nullable)
    }

    /// Empty one element segment. The table is not written. A second drop succeeds.
    pub(super) fn elem_drop(&mut self, env: usize, elem: u32) -> Result<(), Error> {
        let storage = self
            .env(env)?
            .elements
            .get(to_index(elem)?)
            .cloned()
            .ok_or(Error::broken("element"))?;
        storage.borrow_mut().clear();
        Ok(())
    }
}

/// Copy active element segments into their tables.
///
/// Spec: WebAssembly 3.0 §4.5.4 (Instantiation).
///
/// A defined table starts as `minimum` nulls. An imported table starts as the
/// host slots, and its maximum becomes the host maximum. Passive and
/// declarative segments are skipped and do not require a table.
/// Declarative indices are not cleared. An active segment with no table is
/// invalid. The end offset is `u64` addition, checked before any write.
/// `len == 0` at `offset == table.len()` writes nothing and succeeds. Out of
/// range is `Trap::OutOfBoundsTable` and that segment writes nothing. A null
/// item writes `None` and does not trap. A `global.get` item writes that
/// global's reference. After a successful copy,
/// `segment.funcs` is emptied. The table is not grown. A later failure drops
/// this table and returns no instance.
pub(super) fn init_table_initializers(
    module: &Module,
    globals: &[Value],
    tables: &[SharedTable],
    funcs: &[u32],
    arenas: &mut GcArenas<'_, '_>,
) -> Result<(), Error> {
    for (index, declared) in module.tables.iter().enumerate() {
        let Some(init) = declared.init else {
            continue;
        };
        let value = eval_global_init(&module.const_exprs, init, globals, funcs, module, arenas)?;
        let shared = tables
            .get(index)
            .ok_or(Error::broken("table initializer"))?;
        let mut table = shared.borrow_mut();
        match (&mut table.slots, value) {
            (TableSlots::Func(slots), Value::FuncRef(func)) => slots.fill(func),
            (TableSlots::Extern(slots), Value::ExternRef(reference)) => slots.fill(reference),
            (TableSlots::Refs(slots), value)
                if matches!(
                    value,
                    Value::NullRef(_)
                        | Value::I31Ref(_)
                        | Value::StructRef(_)
                        | Value::ArrayRef(_)
                        | Value::ExnRef(_)
                        | Value::ContRef(_)
                ) =>
            {
                slots.fill(value);
            }
            (TableSlots::Func(_) | TableSlots::Extern(_) | TableSlots::Refs(_), _) => {
                return Err(Error::broken("table initializer"));
            }
        }
    }
    Ok(())
}

pub(super) fn init_elements(
    module: &mut Module,
    globals: &[Value],
    tables: &mut [SharedTable],
    funcs: &[u32],
    elements: &mut Vec<SharedElem>,
    arenas: &mut GcArenas<'_, '_>,
) -> Result<(), Error> {
    // Evaluate every segment's items once. References in passive segments keep
    // their identity across later `table.init` copies, as instantiation
    // semantics require.
    for segment in &module.elements {
        let mut values = Vec::new();
        values
            .try_reserve(segment.funcs.len())
            .map_err(|_| Error::resource("elements"))?;
        for item in &segment.funcs {
            values.push(eval_elem_item(module, globals, funcs, *item, arenas)?);
        }
        elements.push(SharedElem::new(values));
    }
    for index in 0..module.elements.len() {
        let ElemMode::Active {
            table,
            offset: offset_expr,
        } = module.elements[index].mode
        else {
            continue;
        };
        let table_index = to_index(table)?;
        let declared_nullable = module
            .tables
            .get(table_index)
            .ok_or(Error::invalid("element table"))?
            .nullable;
        let kind = module.elements[index].kind;
        let segment_nullable = module.elements[index].nullable;
        let shared = tables
            .get(table_index)
            .ok_or(Error::invalid("element table"))?;
        let mut table_instance = shared.borrow_mut();
        let slots = &mut table_instance.slots;
        if slots.kind() != kind || (!declared_nullable && segment_nullable) {
            return Err(Error::broken("element"));
        }
        let offset = elem_offset(&module.const_exprs, globals, funcs, offset_expr)?;
        let storage = elements
            .get(index)
            .ok_or(Error::broken("element"))?
            .borrow();
        let count = u64::try_from(storage.len()).map_err(|_| Error::resource("elements"))?;
        let end = u64::from(offset)
            .checked_add(count)
            .ok_or(Error::Trap(Trap::OutOfBoundsTable))?;
        let table_len = u64::try_from(slots.len()).map_err(|_| Error::resource("table"))?;
        // A zero-length segment may end exactly at the table length.
        if end > table_len {
            return Err(Error::Trap(Trap::OutOfBoundsTable));
        }
        let start = usize::try_from(offset).map_err(|_| Error::Trap(Trap::OutOfBoundsTable))?;
        for delta in 0..storage.len() {
            let value = storage[delta];
            let slot = start.checked_add(delta).ok_or(Error::broken("table"))?;
            match slots {
                TableSlots::Func(table) => {
                    let Value::FuncRef(func) = value else {
                        return Err(Error::broken("element item"));
                    };
                    let entry = table.get_mut(slot).ok_or(Error::broken("table"))?;
                    *entry = func;
                }
                TableSlots::Extern(table) => {
                    let Value::ExternRef(reference) = value else {
                        return Err(Error::broken("element item"));
                    };
                    let entry = table.get_mut(slot).ok_or(Error::broken("table"))?;
                    *entry = reference;
                }
                TableSlots::Refs(table) => {
                    if !matches!(
                        value,
                        Value::NullRef(_)
                            | Value::I31Ref(_)
                            | Value::StructRef(_)
                            | Value::ArrayRef(_)
                            | Value::ExnRef(_)
                            | Value::ContRef(_)
                    ) {
                        return Err(Error::broken("element item"));
                    }
                    let entry = table.get_mut(slot).ok_or(Error::broken("table"))?;
                    *entry = value;
                }
            }
        }
        drop(storage);
        drop(table_instance);
        elements
            .get(index)
            .ok_or(Error::broken("element"))?
            .borrow_mut()
            .clear();
        module.elements[index].funcs = Vec::new();
    }
    for (index, segment) in module.elements.iter_mut().enumerate() {
        if matches!(segment.mode, ElemMode::Declarative) {
            segment.funcs = Vec::new();
            if let Some(storage) = elements.get(index) {
                storage.borrow_mut().clear();
            }
        }
    }
    ensure_nonnull_slots(module, tables)
}

/// Evaluate one element item at instantiation. Expression items are not yet
/// constructed by the parser, so reaching one here is a broken invariant.
fn eval_elem_item(
    module: &Module,
    globals: &[Value],
    funcs: &[u32],
    item: ElemItem,
    arenas: &mut GcArenas<'_, '_>,
) -> Result<Value, Error> {
    match item {
        ElemItem::Func(func) => Ok(Value::FuncRef(match func {
            Some(local) => Some(
                *funcs
                    .get(to_index(local)?)
                    .ok_or(Error::broken("element item"))?,
            ),
            None => None,
        })),
        ElemItem::ExternNull => Ok(Value::ExternRef(None)),
        ElemItem::Global(index) => {
            let value = globals
                .get(to_index(index)?)
                .copied()
                .ok_or(Error::broken("element item"))?;
            if !matches!(
                value,
                Value::FuncRef(_)
                    | Value::ExternRef(_)
                    | Value::ExnRef(_)
                    | Value::ContRef(_)
                    | Value::NullRef(_)
                    | Value::I31Ref(_)
                    | Value::StructRef(_)
                    | Value::ArrayRef(_)
            ) {
                return Err(Error::broken("element item"));
            }
            Ok(value)
        }
        ElemItem::NullRef(heap) => Ok(Value::NullRef(heap)),
        ElemItem::Expr(expr) => {
            let ops = module
                .const_exprs
                .get(to_index(expr)?)
                .ok_or(Error::broken("element item"))?;
            eval_elem_const(module, ops, globals, funcs, arenas)
        }
    }
}

/// Mutable access to the store's GC object arenas while an instance is still
/// being assembled. Element constant expressions allocate before the instance
/// exists, so the arenas pass separately from the instance list.
pub(super) struct GcArenas<'a, 'b> {
    pub(super) arrays: &'a mut Vec<ArrayObj>,
    pub(super) structs: &'b mut Vec<StructObj>,
    pub(super) extern_objects: &'a mut Vec<InternedObject>,
    pub(super) extern_intern: &'a mut BTreeMap<InternedObject, u64>,
}

/// Intern an object during instantiation-time constant evaluation, mirroring
/// `StoreInner::intern_extern`.
fn intern_extern_in(arenas: &mut GcArenas<'_, '_>, object: InternedObject) -> Result<u64, Error> {
    if let Some(id) = arenas.extern_intern.get(&object) {
        return Ok(*id);
    }
    let index =
        u64::try_from(arenas.extern_objects.len()).map_err(|_| Error::resource("externs"))?;
    let id = EXTERN_BASE
        .checked_add(index)
        .ok_or(Error::resource("externs"))?;
    arenas.extern_objects.push(object);
    arenas.extern_intern.insert(object, id);
    Ok(id)
}

/// Evaluate an element segment's constant expression. Unlike numeric extended
/// constant expressions, element items may construct references, so this
/// evaluator allocates in the store arenas exactly as the runtime GC
/// instructions do. Type-key resolution uses the module's canonical keys,
/// which are structural and therefore identical to the executing instance's.
fn eval_elem_const(
    module: &Module,
    ops: &[crate::module::ConstOp],
    globals: &[Value],
    funcs: &[u32],
    arenas: &mut GcArenas<'_, '_>,
) -> Result<Value, Error> {
    use crate::module::ConstOp;
    let mut stack = Vec::new();
    for op in ops {
        match *op {
            ConstOp::I32(bits) => stack.push(Value::I32(bits)),
            ConstOp::I64(bits) => stack.push(Value::I64(bits)),
            ConstOp::F32(bits) => stack.push(Value::F32(bits)),
            ConstOp::F64(bits) => stack.push(Value::F64(bits)),
            ConstOp::V128(bits) => stack.push(Value::V128(bits)),
            ConstOp::RefNull => stack.push(Value::FuncRef(None)),
            ConstOp::RefNullExn => stack.push(Value::ExnRef(None)),
            ConstOp::RefNullExtern => stack.push(Value::ExternRef(None)),
            ConstOp::NullRef(heap) => stack.push(Value::NullRef(heap)),
            ConstOp::RefFunc(func) => stack.push(Value::FuncRef(Some(
                *funcs
                    .get(to_index(func)?)
                    .ok_or(Error::broken("element item"))?,
            ))),
            ConstOp::GlobalGet(index) => stack.push(
                globals
                    .get(to_index(index)?)
                    .copied()
                    .ok_or(Error::broken("element item"))?,
            ),
            ConstOp::I32Add => const_binop(&mut stack, u32::wrapping_add)?,
            ConstOp::I32Sub => const_binop(&mut stack, u32::wrapping_sub)?,
            ConstOp::I32Mul => const_binop(&mut stack, u32::wrapping_mul)?,
            ConstOp::I64Add => const_binop64(&mut stack, u64::wrapping_add)?,
            ConstOp::I64Sub => const_binop64(&mut stack, u64::wrapping_sub)?,
            ConstOp::I64Mul => const_binop64(&mut stack, u64::wrapping_mul)?,
            ConstOp::RefI31 => {
                let Some(Value::I32(bits)) = stack.pop() else {
                    return Err(Error::broken("element item"));
                };
                stack.push(Value::I31Ref(bits & 0x7FFF_FFFF));
            }
            ConstOp::StructNew(type_index) | ConstOp::StructNewDefault(type_index) => {
                let ty = module
                    .types
                    .get(to_index(type_index)?)
                    .ok_or(Error::broken("element item"))?;
                let crate::types::Composite::Struct(struct_type) = &ty.composite else {
                    return Err(Error::broken("element item"));
                };
                let fields = if matches!(op, ConstOp::StructNewDefault(_)) {
                    struct_type
                        .fields
                        .iter()
                        .map(|field| default_storage_value(field.storage))
                        .collect()
                } else {
                    let count = struct_type.fields.len();
                    if stack.len() < count {
                        return Err(Error::broken("element item"));
                    }
                    stack.split_off(stack.len() - count)
                };
                let key = ty.canon_key.clone();
                let index =
                    u32::try_from(arenas.structs.len()).map_err(|_| Error::resource("structs"))?;
                arenas.structs.push(StructObj {
                    type_key: key,
                    fields,
                });
                stack.push(Value::StructRef(index));
            }
            ConstOp::ArrayNew(type_index) => {
                let Some(Value::I32(len)) = stack.pop() else {
                    return Err(Error::broken("element item"));
                };
                let Some(element) = stack.pop() else {
                    return Err(Error::broken("element item"));
                };
                let ty = module
                    .types
                    .get(to_index(type_index)?)
                    .ok_or(Error::broken("element item"))?;
                let count = to_index(len)?;
                let mut elements = Vec::new();
                elements
                    .try_reserve(count)
                    .map_err(|_| Error::resource("array"))?;
                elements.resize(count, element);
                let key = ty.canon_key.clone();
                let index =
                    u32::try_from(arenas.arrays.len()).map_err(|_| Error::resource("arrays"))?;
                arenas.arrays.push(ArrayObj {
                    type_key: key,
                    elements,
                });
                stack.push(Value::ArrayRef(index));
            }
            ConstOp::ArrayNewDefault(type_index) => {
                let Some(Value::I32(len)) = stack.pop() else {
                    return Err(Error::broken("element item"));
                };
                let ty = module
                    .types
                    .get(to_index(type_index)?)
                    .ok_or(Error::broken("element item"))?;
                let crate::types::Composite::Array(array_type) = &ty.composite else {
                    return Err(Error::broken("element item"));
                };
                let count = to_index(len)?;
                let mut elements = Vec::new();
                elements
                    .try_reserve(count)
                    .map_err(|_| Error::resource("array"))?;
                elements.resize(count, default_storage_value(array_type.field.storage));
                let key = ty.canon_key.clone();
                let index =
                    u32::try_from(arenas.arrays.len()).map_err(|_| Error::resource("arrays"))?;
                arenas.arrays.push(ArrayObj {
                    type_key: key,
                    elements,
                });
                stack.push(Value::ArrayRef(index));
            }
            ConstOp::ArrayNewFixed(type_index, count) => {
                let ty = module
                    .types
                    .get(to_index(type_index)?)
                    .ok_or(Error::broken("element item"))?;
                let count = to_index(count)?;
                if stack.len() < count {
                    return Err(Error::broken("element item"));
                }
                let elements = stack.split_off(stack.len() - count);
                let key = ty.canon_key.clone();
                let index =
                    u32::try_from(arenas.arrays.len()).map_err(|_| Error::resource("arrays"))?;
                arenas.arrays.push(ArrayObj {
                    type_key: key,
                    elements,
                });
                stack.push(Value::ArrayRef(index));
            }
            ConstOp::ExternConvertAny => {
                let convert =
                    match stack.last() {
                        Some(Value::NullRef(_)) => Some(Value::ExternRef(None)),
                        Some(Value::StructRef(index)) => Some(Value::ExternRef(Some(
                            intern_extern_in(arenas, InternedObject::Struct(*index))?,
                        ))),
                        Some(Value::ArrayRef(index)) => Some(Value::ExternRef(Some(
                            intern_extern_in(arenas, InternedObject::Array(*index))?,
                        ))),
                        Some(Value::I31Ref(bits)) => Some(Value::ExternRef(Some(
                            intern_extern_in(arenas, InternedObject::I31(*bits))?,
                        ))),
                        _ => None,
                    };
                if let Some(value) = convert {
                    *stack.last_mut().ok_or(Error::broken("element item"))? = value;
                }
            }
            ConstOp::AnyConvertExtern => {
                let restore = match stack.last() {
                    Some(Value::ExternRef(None)) => {
                        Some(Value::NullRef(crate::types::AbstractHeap::None))
                    }
                    Some(Value::ExternRef(Some(id))) => {
                        let index = id.checked_sub(EXTERN_BASE);
                        match index.and_then(|i| {
                            arenas.extern_objects.get(usize::try_from(i).ok()?).copied()
                        }) {
                            Some(InternedObject::Struct(index)) => Some(Value::StructRef(index)),
                            Some(InternedObject::Array(index)) => Some(Value::ArrayRef(index)),
                            Some(InternedObject::I31(bits)) => Some(Value::I31Ref(bits)),
                            None => None,
                        }
                    }
                    _ => None,
                };
                if let Some(value) = restore {
                    *stack.last_mut().ok_or(Error::broken("element item"))? = value;
                }
            }
        }
    }
    if stack.len() != 1 {
        return Err(Error::broken("element item"));
    }
    stack.pop().ok_or(Error::broken("element item"))
}

fn const_binop(stack: &mut Vec<Value>, op: impl FnOnce(u32, u32) -> u32) -> Result<(), Error> {
    let (Some(Value::I32(rhs)), Some(Value::I32(lhs))) = (stack.pop(), stack.pop()) else {
        return Err(Error::broken("constant expression"));
    };
    stack.push(Value::I32(op(lhs, rhs)));
    Ok(())
}

fn const_binop64(stack: &mut Vec<Value>, op: impl FnOnce(u64, u64) -> u64) -> Result<(), Error> {
    let (Some(Value::I64(rhs)), Some(Value::I64(lhs))) = (stack.pop(), stack.pop()) else {
        return Err(Error::broken("constant expression"));
    };
    stack.push(Value::I64(op(lhs, rhs)));
    Ok(())
}

/// A non-null table has no null default. Any slot in `0..minimum` that is still
/// empty fails instantiation. Overlapping segments may fill the same index.
fn ensure_nonnull_slots(module: &Module, tables: &[SharedTable]) -> Result<(), Error> {
    for (index, declared) in module.tables.iter().enumerate() {
        if declared.nullable {
            continue;
        }
        let shared = tables.get(index).ok_or(Error::broken("table"))?;
        let table = shared.borrow();
        let slots = &table.slots;
        let minimum = usize::try_from(declared.minimum).map_err(|_| Error::broken("table"))?;
        let missing = match slots {
            TableSlots::Func(values) => prefix_has_null(values, minimum)?,
            TableSlots::Extern(values) => prefix_has_null(values, minimum)?,
            TableSlots::Refs(values) => {
                let Some(prefix) = values.get(..minimum) else {
                    return Err(Trap::UninitializedElement.into());
                };
                prefix.iter().any(ref_is_null)
            }
        };
        if missing {
            return Err(Trap::UninitializedElement.into());
        }
    }
    Ok(())
}

fn prefix_has_null<T>(values: &[Option<T>], minimum: usize) -> Result<bool, Error> {
    let Some(prefix) = values.get(..minimum) else {
        return Err(Trap::UninitializedElement.into());
    };
    Ok(prefix.iter().any(Option::is_none))
}

pub(super) fn check_table_limits(table: Table) -> Result<(), Error> {
    if table.maximum.is_some_and(|max| table.minimum > max) {
        Err(Error::broken("table limits"))
    } else {
        Ok(())
    }
}

pub(super) fn eval_global_init(
    exprs: &[Vec<ConstOp>],
    init: GlobalInit,
    globals: &[Value],
    funcs: &[u32],
    module: &Module,
    arenas: &mut GcArenas<'_, '_>,
) -> Result<Value, Error> {
    match init {
        GlobalInit::I32(bits) => Ok(Value::I32(bits)),
        GlobalInit::I64(bits) => Ok(Value::I64(bits)),
        GlobalInit::F32(bits) => Ok(Value::F32(bits)),
        GlobalInit::F64(bits) => Ok(Value::F64(bits)),
        GlobalInit::V128(bits) => Ok(Value::V128(bits)),
        GlobalInit::GlobalGet(src) => globals
            .get(to_index(src)?)
            .copied()
            .ok_or(Error::broken("global initializer")),
        GlobalInit::FuncRef(func) => Ok(Value::FuncRef(match func {
            Some(local) => Some(
                *funcs
                    .get(to_index(local)?)
                    .ok_or(Error::broken("function"))?,
            ),
            None => None,
        })),
        GlobalInit::ExnRef => Ok(Value::ExnRef(None)),
        GlobalInit::ExternRef => Ok(Value::ExternRef(None)),
        GlobalInit::NullRef(heap) => Ok(Value::NullRef(heap)),
        GlobalInit::Expr(index) => {
            let ops = exprs
                .get(to_index(index)?)
                .ok_or(Error::broken("global initializer"))?;
            eval_elem_const(module, ops, globals, funcs, arenas)
        }
        GlobalInit::Import => Err(Error::broken("global initializer")),
    }
}

/// Evaluate `i32`/`i64` add, sub, and mul. Operands are wrapping.
/// A stack underflow is a broken constant expression because parse rejected it.
fn eval_const(ops: &[ConstOp], globals: &[Value], funcs: &[u32]) -> Result<Value, Error> {
    let mut stack = Vec::new();
    for op in ops {
        match *op {
            ConstOp::I32(bits) => stack.push(Value::I32(bits)),
            ConstOp::I64(bits) => stack.push(Value::I64(bits)),
            ConstOp::F32(bits) => stack.push(Value::F32(bits)),
            ConstOp::F64(bits) => stack.push(Value::F64(bits)),
            ConstOp::V128(bits) => stack.push(Value::V128(bits)),
            ConstOp::RefNull => stack.push(Value::FuncRef(None)),
            ConstOp::RefNullExn => stack.push(Value::ExnRef(None)),
            ConstOp::RefNullExtern => stack.push(Value::ExternRef(None)),
            ConstOp::NullRef(heap) => stack.push(Value::NullRef(heap)),
            ConstOp::RefFunc(index) => {
                let func = *funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("constant expression"))?;
                stack.push(Value::FuncRef(Some(func)));
            }
            ConstOp::GlobalGet(index) => {
                let value = globals
                    .get(to_index(index)?)
                    .copied()
                    .ok_or(Error::broken("constant expression"))?;
                stack.push(value);
            }
            ConstOp::I32Add => push_i32(&mut stack, u32::wrapping_add)?,
            ConstOp::I32Sub => push_i32(&mut stack, u32::wrapping_sub)?,
            ConstOp::I32Mul => push_i32(&mut stack, u32::wrapping_mul)?,
            ConstOp::I64Add => push_i64(&mut stack, u64::wrapping_add)?,
            ConstOp::I64Sub => push_i64(&mut stack, u64::wrapping_sub)?,
            ConstOp::I64Mul => push_i64(&mut stack, u64::wrapping_mul)?,
            // Reference-constructing operations parse only inside element
            // segment items, which evaluate through `eval_elem_const` with
            // store access. A global initializer can never contain one.
            ConstOp::RefI31
            | ConstOp::StructNew(_)
            | ConstOp::StructNewDefault(_)
            | ConstOp::ArrayNew(_)
            | ConstOp::ArrayNewDefault(_)
            | ConstOp::ArrayNewFixed(..)
            | ConstOp::ExternConvertAny
            | ConstOp::AnyConvertExtern => {
                return Err(Error::broken("constant expression"));
            }
        }
    }
    if stack.len() != 1 {
        return Err(Error::broken("constant expression"));
    }
    stack.pop().ok_or(Error::broken("constant expression"))
}

fn push_i32(stack: &mut Vec<Value>, op: fn(u32, u32) -> u32) -> Result<(), Error> {
    let Some(Value::I32(right)) = stack.pop() else {
        return Err(Error::broken("constant expression"));
    };
    let Some(Value::I32(left)) = stack.pop() else {
        return Err(Error::broken("constant expression"));
    };
    stack.push(Value::I32(op(left, right)));
    Ok(())
}

fn push_i64(stack: &mut Vec<Value>, op: fn(u64, u64) -> u64) -> Result<(), Error> {
    let Some(Value::I64(right)) = stack.pop() else {
        return Err(Error::broken("constant expression"));
    };
    let Some(Value::I64(left)) = stack.pop() else {
        return Err(Error::broken("constant expression"));
    };
    stack.push(Value::I64(op(left, right)));
    Ok(())
}

pub(super) fn elem_offset(
    exprs: &[Vec<ConstOp>],
    globals: &[Value],
    funcs: &[u32],
    offset: ElemOffset,
) -> Result<u64, Error> {
    match offset {
        ElemOffset::I32(bits) => Ok(u64::from(bits)),
        ElemOffset::I64(bits) => Ok(bits),
        ElemOffset::Global(index) => match globals.get(to_index(index)?) {
            Some(Value::I32(bits)) => Ok(u64::from(*bits)),
            Some(Value::I64(bits)) => Ok(*bits),
            Some(
                Value::F32(_)
                | Value::F64(_)
                | Value::V128(_)
                | Value::FuncRef(_)
                | Value::ExnRef(_)
                | Value::ContRef(_)
                | Value::ExternRef(_)
                | Value::NullRef(_)
                | Value::I31Ref(_)
                | Value::StructRef(_)
                | Value::ArrayRef(_),
            )
            | None => Err(Error::broken("element offset")),
        },
        ElemOffset::Expr(index) => {
            let ops = exprs
                .get(to_index(index)?)
                .ok_or(Error::broken("element offset"))?;
            match eval_const(ops, globals, funcs)? {
                Value::I32(bits) => Ok(u64::from(bits)),
                Value::I64(bits) => Ok(bits),
                Value::F32(_)
                | Value::F64(_)
                | Value::V128(_)
                | Value::FuncRef(_)
                | Value::ExnRef(_)
                | Value::ContRef(_)
                | Value::ExternRef(_)
                | Value::NullRef(_)
                | Value::I31Ref(_)
                | Value::StructRef(_)
                | Value::ArrayRef(_) => Err(Error::broken("element offset")),
            }
        }
    }
}

/// The host length must fit in `u32` and be at least the declared minimum.
/// When the host maximum is set, the length must not exceed it. A declared
/// maximum requires a host maximum no larger than that declaration.
/// `kind` must be the table's element type. A funcref import checks each
/// `Some` slot in `check_func_slots`.
pub(super) fn check_shared_table(
    module: &Module,
    index: u32,
    shared: &SharedTable,
    store: u64,
) -> Result<(), Error> {
    if shared.store_id() != store {
        return Err(Error::link("table import"));
    }
    let declared = module
        .tables
        .get(to_index(index)?)
        .copied()
        .ok_or(Error::link("table import"))?;
    if !declared.imported {
        return Err(Error::link("table import"));
    }
    let table = shared.borrow();
    if table.kind() != declared.kind
        || (!declared.nullable && table.nullable)
        || table.table64 != declared.table64
    {
        return Err(Error::link("table import"));
    }
    if u64::try_from(table.len()).unwrap_or(0) < declared.minimum {
        return Err(Error::link("table import"));
    }
    let maximum_fits = match declared.maximum {
        None => true,
        Some(max) => matches!(table.maximum, Some(host) if host <= max),
    };
    if !maximum_fits {
        return Err(Error::link("table import"));
    }
    Ok(())
}

pub(super) fn link_table(
    module: &Module,
    index: u32,
    kind: ElemKind,
    len: usize,
    maximum: Option<u32>,
) -> Result<(), Error> {
    let declared = module
        .tables
        .get(to_index(index)?)
        .copied()
        .ok_or(Error::link("table import"))?;
    if !declared.imported {
        return Err(Error::link("table import"));
    }
    if declared.kind != kind {
        return Err(Error::link("import kind"));
    }
    if declared.table64 {
        return Err(Error::link("table import"));
    }
    let len = u64::try_from(len).map_err(|_| Error::link("table import"))?;
    if maximum.is_some_and(|max| len > u64::from(max)) || len < declared.minimum {
        return Err(Error::link("table import"));
    }
    let maximum_fits = match declared.maximum {
        None => true,
        Some(max) => matches!(maximum, Some(host) if u64::from(host) <= max),
    };
    if !maximum_fits {
        return Err(Error::link("table import"));
    }
    Ok(())
}

/// A non-null import has no null default. Nullable imports may contain null.
pub(super) fn reject_null_slots<T>(
    module: &Module,
    index: u32,
    slots: &[Option<T>],
) -> Result<(), Error> {
    let nullable = module
        .tables
        .get(to_index(index)?)
        .ok_or(Error::link("table import"))?
        .nullable;
    if !nullable && slots.iter().any(Option::is_none) {
        return Err(Error::link("table import"));
    }
    Ok(())
}

/// Validation rejects a null operand on a non-null table. Reaching one is broken
/// and must not write.
/// Whether a reference value stored in an internal-hierarchy table is null.
/// `I31Ref`, `StructRef`, and `ArrayRef` are never null.
pub(super) fn ref_is_null(value: &Value) -> bool {
    match value {
        Value::NullRef(_) => true,
        Value::ExnRef(reference) => reference.is_none(),
        _ => false,
    }
}

pub(super) fn reject_null_write(nullable: bool, present: bool) -> Result<(), Error> {
    if !nullable && !present {
        Err(Error::broken("table"))
    } else {
        Ok(())
    }
}

/// Each `Some` slot must be a function index in this module.
pub(super) fn check_func_slots(module: &Module, slots: &[Option<u32>]) -> Result<(), Error> {
    let functions = u32::try_from(module.funcs.len()).map_err(|_| Error::link("table import"))?;
    if slots
        .iter()
        .any(|slot| slot.is_some_and(|func| func >= functions))
    {
        return Err(Error::link("table import"));
    }
    Ok(())
}

pub(super) fn null_slots(kind: ElemKind, len: usize) -> Result<TableSlots, Error> {
    match kind {
        ElemKind::Func => {
            let mut slots = Vec::new();
            slots
                .try_reserve(len)
                .map_err(|_| Error::resource("table"))?;
            slots.resize(len, None);
            Ok(TableSlots::Func(slots))
        }
        ElemKind::Extern => {
            let mut slots = Vec::new();
            slots
                .try_reserve(len)
                .map_err(|_| Error::resource("table"))?;
            slots.resize(len, None);
            Ok(TableSlots::Extern(slots))
        }
        ElemKind::Refs => {
            let mut slots = Vec::new();
            slots
                .try_reserve(len)
                .map_err(|_| Error::resource("table"))?;
            slots.resize(len, Value::NullRef(crate::types::AbstractHeap::None));
            Ok(TableSlots::Refs(slots))
        }
    }
}

fn grow_into<T: Copy>(
    slots: &mut Vec<T>,
    old: u64,
    delta: u64,
    maximum: Option<u64>,
    filler: T,
    wide: bool,
) -> u64 {
    // Growth failure is implementation-defined: a single-step demand whose
    // index-width sign bit is set exceeds any memory-resident table, so it
    // fails deterministically before the overcommit-prone reservation.
    let sign_bit = if wide { 1u64 << 63 } else { 1u64 << 31 };
    if delta & sign_bit != 0 {
        return u64::MAX;
    }
    let Some(new_len) = old.checked_add(delta) else {
        return u64::MAX;
    };
    if maximum.is_some_and(|max| new_len > max) {
        return u64::MAX;
    }
    if delta == 0 {
        return old;
    }
    let Ok(extra) = usize::try_from(delta) else {
        return u64::MAX;
    };
    let Ok(len) = usize::try_from(new_len) else {
        return u64::MAX;
    };
    if slots.try_reserve(extra).is_err() {
        return u64::MAX;
    }
    slots.resize(len, filler);
    old
}

fn fill_range<T: Copy>(slots: &mut [T], dest: u64, len: u64, filler: T) -> Result<(), Error> {
    table_range_fits(dest, len, slots.len())?;
    let start = usize::try_from(dest).map_err(|_| Error::broken("table"))?;
    let count = usize::try_from(len).map_err(|_| Error::broken("table"))?;
    let end = start.checked_add(count).ok_or(Error::broken("table"))?;
    let region = slots.get_mut(start..end).ok_or(Error::broken("table"))?;
    region.fill(filler);
    Ok(())
}

fn table_range_fits(offset: u64, len: u64, slots: usize) -> Result<(), Error> {
    let slots = u64::try_from(slots).map_err(|_| Error::broken("table"))?;
    let end = offset.checked_add(len).ok_or(Trap::OutOfBoundsTable)?;
    if end > slots {
        Err(Trap::OutOfBoundsTable.into())
    } else {
        Ok(())
    }
}

fn copy_values(
    slots: &mut TableSlots,
    items: &[Value],
    dest: usize,
    src: usize,
    len: usize,
) -> Result<(), Error> {
    let dest_end = dest.checked_add(len).ok_or(Error::broken("table"))?;
    let src_end = src.checked_add(len).ok_or(Error::broken("table"))?;
    let from = items.get(src..src_end).ok_or(Error::broken("element"))?;
    match slots {
        TableSlots::Func(table) => {
            let to = table
                .get_mut(dest..dest_end)
                .ok_or(Error::broken("table"))?;
            if to.len() != from.len() {
                return Err(Error::broken("table"));
            }
            for (slot, value) in to.iter_mut().zip(from) {
                let Value::FuncRef(func) = value else {
                    return Err(Error::broken("element item"));
                };
                *slot = *func;
            }
        }
        TableSlots::Extern(table) => {
            let to = table
                .get_mut(dest..dest_end)
                .ok_or(Error::broken("table"))?;
            if to.len() != from.len() {
                return Err(Error::broken("table"));
            }
            for (slot, value) in to.iter_mut().zip(from) {
                let Value::ExternRef(reference) = value else {
                    return Err(Error::broken("element item"));
                };
                *slot = *reference;
            }
        }
        TableSlots::Refs(table) => {
            let to = table
                .get_mut(dest..dest_end)
                .ok_or(Error::broken("table"))?;
            if to.len() != from.len() {
                return Err(Error::broken("table"));
            }
            for (slot, value) in to.iter_mut().zip(from) {
                if !matches!(
                    value,
                    Value::NullRef(_)
                        | Value::I31Ref(_)
                        | Value::StructRef(_)
                        | Value::ArrayRef(_)
                        | Value::ExnRef(_)
                        | Value::ContRef(_)
                ) {
                    return Err(Error::broken("element item"));
                }
                *slot = *value;
            }
        }
    }
    Ok(())
}

/// Move `len` slots inside one table, like `memmove`.
///
/// Copy forward when `dest <= src` and backward when `dest > src`. An empty
/// slot stays empty. Callers reject an out-of-range access before this runs,
/// so a trap writes nothing. The table length does not change and no second
/// table is allocated.
fn copy_within_slots<T: Clone>(
    slots: &mut [T],
    dest: u64,
    src: u64,
    len: u64,
) -> Result<(), Error> {
    let dest = usize::try_from(dest).map_err(|_| Error::broken("table"))?;
    let src = usize::try_from(src).map_err(|_| Error::broken("table"))?;
    let len = usize::try_from(len).map_err(|_| Error::broken("table"))?;
    if dest <= src {
        let mut index = 0usize;
        while index < len {
            let from = src.checked_add(index).ok_or(Error::broken("table"))?;
            let to = dest.checked_add(index).ok_or(Error::broken("table"))?;
            let slot = slots.get(from).ok_or(Error::broken("table"))?.clone();
            *slots.get_mut(to).ok_or(Error::broken("table"))? = slot;
            index = index.checked_add(1).ok_or(Error::broken("table"))?;
        }
    } else {
        let mut index = len;
        while index > 0 {
            index = index.checked_sub(1).ok_or(Error::broken("table"))?;
            let from = src.checked_add(index).ok_or(Error::broken("table"))?;
            let to = dest.checked_add(index).ok_or(Error::broken("table"))?;
            let slot = slots.get(from).ok_or(Error::broken("table"))?.clone();
            *slots.get_mut(to).ok_or(Error::broken("table"))? = slot;
        }
    }
    Ok(())
}
