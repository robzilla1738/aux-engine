use super::*;

impl Store {
    /// Create an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(StoreInner::default())),
            identity: NEXT_STORE_IDENTITY.fetch_add(1, AtomicOrdering::Relaxed),
        }
    }

    /// Create host-owned linear memory in this store.
    ///
    /// This is intended for host-defined modules whose memory must be shared
    /// by several WebAssembly instances. `bytes.len()` must be page-aligned
    /// and within `maximum`, when one is supplied.
    ///
    /// # Errors
    /// The image is not page-aligned, exceeds its maximum, or uses an invalid
    /// memory maximum.
    pub fn new_memory(&self, bytes: Vec<u8>, maximum: Option<u32>) -> Result<SharedMemory, Error> {
        if !bytes.len().is_multiple_of(65_536) {
            return Err(Error::invalid("memory maximum"));
        }
        let pages = u64::try_from(bytes.len() / 65_536).map_err(|_| Error::resource("memory"))?;
        if maximum.is_some_and(|max| pages > u64::from(max) || u64::from(max) > MAX_I32_PAGES) {
            return Err(Error::invalid("memory maximum"));
        }
        Ok(SharedMemory::new(LinearMemory::new(
            bytes,
            pages,
            maximum.map(u64::from),
            false,
            false,
            65_536,
        )))
    }

    /// Create host-owned 32-bit shared linear memory in this store.
    ///
    /// A shared memory requires a declared maximum. The image length and
    /// `maximum` are page counts in the 32-bit index space.
    ///
    /// # Errors
    /// The image is not page-aligned, the declared maximum is below the
    /// image's page count, or the maximum exceeds the 32-bit page bound.
    pub fn new_shared_memory(&self, bytes: Vec<u8>, maximum: u32) -> Result<SharedMemory, Error> {
        if !bytes.len().is_multiple_of(65_536) {
            return Err(Error::invalid("memory maximum"));
        }
        let pages = u64::try_from(bytes.len() / 65_536).map_err(|_| Error::resource("memory"))?;
        let maximum = u64::from(maximum);
        if pages > maximum || maximum > MAX_I32_PAGES {
            return Err(Error::invalid("memory maximum"));
        }
        Ok(SharedMemory::new(LinearMemory::new(
            bytes,
            pages,
            Some(maximum),
            false,
            true,
            65_536,
        )))
    }

    /// Create host-owned 64-bit linear memory in this store.
    ///
    /// The memory uses the memory64 index type: 64-bit addresses and page
    /// counts. `bytes.len()` must be a whole number of 64 KiB pages and
    /// `maximum` is a page count in the 64-bit page space.
    ///
    /// # Errors
    /// The image is not page-aligned or the page count or maximum exceeds
    /// the memory64 page bound.
    pub fn new_memory64(
        &self,
        bytes: Vec<u8>,
        maximum: Option<u64>,
    ) -> Result<SharedMemory, Error> {
        let pagesize = usize::try_from(crate::memory64::MEMORY64_PAGE_SIZE)
            .map_err(|_| Error::invalid("memory maximum"))?;
        if !bytes.len().is_multiple_of(pagesize) {
            return Err(Error::invalid("memory maximum"));
        }
        let pages = u64::try_from(bytes.len() / pagesize).map_err(|_| Error::resource("memory"))?;
        let bound = crate::types::max_pages(true, crate::memory64::MEMORY64_PAGE_SIZE);
        if pages > bound || maximum.is_some_and(|max| pages > max || max > bound) {
            return Err(Error::invalid("memory maximum"));
        }
        Ok(SharedMemory::new(LinearMemory::new(
            bytes,
            pages,
            maximum,
            true,
            false,
            crate::memory64::MEMORY64_PAGE_SIZE,
        )))
    }

    /// Create host-owned 64-bit shared linear memory in this store.
    ///
    /// A shared memory requires a declared maximum. The image length and
    /// `maximum` are page counts in the 64-bit index space.
    ///
    /// # Errors
    /// The image is not page-aligned, the declared maximum is below the
    /// image's page count, or the maximum exceeds the 64-bit page bound.
    pub fn new_shared_memory64(&self, bytes: Vec<u8>, maximum: u64) -> Result<SharedMemory, Error> {
        let pagesize = usize::try_from(crate::memory64::MEMORY64_PAGE_SIZE)
            .map_err(|_| Error::invalid("memory maximum"))?;
        if !bytes.len().is_multiple_of(pagesize) {
            return Err(Error::invalid("memory maximum"));
        }
        let pages = u64::try_from(bytes.len() / pagesize).map_err(|_| Error::resource("memory"))?;
        let bound = crate::types::max_pages(true, crate::memory64::MEMORY64_PAGE_SIZE);
        if pages > maximum || maximum > bound {
            return Err(Error::invalid("memory maximum"));
        }
        Ok(SharedMemory::new(LinearMemory::new(
            bytes,
            pages,
            Some(maximum),
            true,
            true,
            crate::memory64::MEMORY64_PAGE_SIZE,
        )))
    }

    /// Create an empty nullable funcref table owned by this store.
    ///
    /// # Errors
    /// The length exceeds the maximum or cannot fit in memory.
    pub fn new_funcref_table(&self, len: u32, maximum: Option<u32>) -> Result<SharedTable, Error> {
        if maximum.is_some_and(|max| len > max) {
            return Err(Error::invalid("table maximum"));
        }
        let slots = null_slots(ElemKind::Func, to_index(len)?)?;
        Ok(SharedTable::new(
            TableInstance {
                slots,
                maximum: maximum.map(u64::from),
                nullable: true,
                table64: false,
            },
            self.identity,
        ))
    }

    /// Allocate a host funcref table with a 64-bit index type: operands and
    /// `table.size`/`table.grow` results are `i64` in importing modules.
    ///
    /// # Errors
    /// The length exceeds the maximum or cannot fit in memory.
    pub fn new_funcref_table64(
        &self,
        len: u64,
        maximum: Option<u64>,
    ) -> Result<SharedTable, Error> {
        if maximum.is_some_and(|max| len > max) {
            return Err(Error::invalid("table maximum"));
        }
        let len32 = u32::try_from(len).map_err(|_| Error::resource("table"))?;
        let slots = null_slots(ElemKind::Func, to_index(len32)?)?;
        Ok(SharedTable::new(
            TableInstance {
                slots,
                maximum,
                nullable: true,
                table64: true,
            },
            self.identity,
        ))
    }

    pub(crate) fn borrow(&self) -> std::cell::Ref<'_, StoreInner> {
        self.inner.borrow()
    }

    pub(crate) fn borrow_mut(&self) -> std::cell::RefMut<'_, StoreInner> {
        self.inner.borrow_mut()
    }

    pub(crate) fn identity(&self) -> u64 {
        self.identity
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Instance {
    /// Instantiate in a fresh store.
    ///
    /// Use [`Self::instantiate_in_store`] when several modules must exchange
    /// function or table references by identity.
    ///
    /// # Errors
    /// The import vector does not match the module, a memory or table cannot
    /// be reserved, an active element does not fit in the table, an active
    /// data segment does not fit in memory, or the start function traps.
    pub fn instantiate(module: &Module, imports: Vec<ImportValue>) -> Result<Self, Error> {
        let store = Store::new();
        Self::instantiate_in_store(module, imports, &store)
    }

    /// Instantiate in `store`, linking mutable objects and references by identity.
    ///
    /// Function instance allocation and writes to shared objects are store
    /// mutations. As required by instantiation semantics, writes completed
    /// before a later element, data, or start-function failure remain in the
    /// store even though no instance is returned.
    ///
    /// # Errors
    /// The import vector does not match the module, an import belongs to a
    /// different store or has an incompatible shape, allocation fails, an
    /// active segment is out of range, or the start function traps.
    pub fn instantiate_in_store(
        module: &Module,
        imports: Vec<ImportValue>,
        store: &Store,
    ) -> Result<Self, Error> {
        if imports.len() != module.imports.len() {
            return Err(Error::link("import count"));
        }
        let mut import_values = imports.into_iter().map(Some).collect::<Vec<_>>();
        let env_index = store.borrow().instances.len();
        let mut funcs_map = vec![u32::MAX; module.funcs.len()];

        {
            let mut inner = store.borrow_mut();

            // Register the transitive supertype closure of every module type
            // so runtime type tests resolve canonical keys across modules.
            for (index, ty) in module.types.iter().enumerate() {
                let mut ancestors = BTreeSet::new();
                ancestors.insert(ty.canon_key.clone());
                let mut pending = ty.supers.clone();
                let mut seen = vec![u32::try_from(index).unwrap_or(u32::MAX)];
                while let Some(sup) = pending.pop() {
                    if seen.contains(&sup) {
                        continue;
                    }
                    seen.push(sup);
                    if let Some(super_ty) = module.types.get(to_index(sup).unwrap_or(usize::MAX)) {
                        ancestors.insert(super_ty.canon_key.clone());
                        pending.extend(super_ty.supers.iter().copied());
                    }
                }
                inner
                    .type_ancestors
                    .entry(ty.canon_key.clone())
                    .or_default()
                    .extend(ancestors);
            }

            // Allocate function imports in function-index order, followed by
            // defined functions. This preserves the module's function index
            // space as a view over stable store addresses.
            let mut func_imports = module
                .imports
                .iter()
                .enumerate()
                .filter(|(_, import)| import.kind == ImportKind::Func)
                .collect::<Vec<_>>();
            func_imports.sort_by_key(|(_, import)| import.index);
            for (position, import) in func_imports {
                let local = to_index(import.index)?;
                let ty = module
                    .func_type(import.index)
                    .map_err(|_| Error::link("function import"))?
                    .clone();
                let value = import_values
                    .get_mut(position)
                    .and_then(Option::take)
                    .ok_or(Error::link("function import"))?;
                let address = match value {
                    ImportValue::Func(func) => allocate_func(
                        &mut inner,
                        FuncInst {
                            ty,
                            canon_key: module
                                .func_def_type(import.index)
                                .map(|ty| ty.canon_key.clone())
                                .unwrap_or_default(),
                            kind: FuncInstKind::Host(HostFn(func)),
                        },
                    )?,
                    ImportValue::HostSlot(slot) => allocate_func(
                        &mut inner,
                        FuncInst {
                            ty,
                            canon_key: module
                                .func_def_type(import.index)
                                .map(|ty| ty.canon_key.clone())
                                .unwrap_or_default(),
                            kind: FuncInstKind::HostSlot(slot),
                        },
                    )?,
                    ImportValue::SharedFunc(address) => {
                        let actual = inner
                            .funcs
                            .get(to_index(address)?)
                            .ok_or(Error::link("function import"))?;
                        let want = module
                            .func_def_type(import.index)
                            .map(|ty| ty.canon_key.clone())
                            .unwrap_or_default();
                        // Import compatibility is nominal subtyping over
                        // canonical types: key identity (alpha-equivalence) or
                        // the declared supertype closure. Composite structures
                        // are never compared structurally across modules.
                        // Spec: WebAssembly 3.0 §3.4.5 (type matching).
                        if actual.canon_key != want
                            && !inner
                                .type_ancestors
                                .get(&actual.canon_key)
                                .is_some_and(|ancestors| ancestors.contains(&want))
                        {
                            return Err(Error::link("function type"));
                        }
                        address
                    }
                    ImportValue::Memory { .. }
                    | ImportValue::SharedMemory(_)
                    | ImportValue::Global(_)
                    | ImportValue::SharedGlobal(_)
                    | ImportValue::Table { .. }
                    | ImportValue::ExternTable { .. }
                    | ImportValue::SharedTable(_)
                    | ImportValue::Tag
                    | ImportValue::SharedTag(_) => return Err(Error::link("import kind")),
                };
                *funcs_map
                    .get_mut(local)
                    .ok_or(Error::link("function import"))? = address;
            }

            for (index, func) in module.funcs.iter().enumerate() {
                if matches!(func.kind, FuncKind::Import) {
                    continue;
                }
                let raw = u32::try_from(index).map_err(|_| Error::resource("functions"))?;
                let ty = module.func_type(raw)?.clone();
                let canon_key = module
                    .func_def_type(raw)
                    .map(|ty| ty.canon_key.clone())
                    .unwrap_or_default();
                let address = allocate_func(
                    &mut inner,
                    FuncInst {
                        ty,
                        canon_key,
                        kind: FuncInstKind::Wasm {
                            env: env_index,
                            index,
                        },
                    },
                )?;
                funcs_map[index] = address;
            }

            let mut memories = Vec::new();
            memories
                .try_reserve(module.memories.len())
                .map_err(|_| Error::resource("memory"))?;
            for memory in &module.memories {
                memories.push(SharedMemory::new(LinearMemory::new(
                    Vec::new(),
                    0,
                    None,
                    memory.ty.memory64,
                    memory.ty.shared,
                    memory.ty.pagesize,
                )));
                if !memory.imported {
                    let index = memories.len() - 1;
                    memories[index] = SharedMemory::new(allocate_memory(memory.ty)?);
                }
            }

            let mut globals = Vec::new();
            globals
                .try_reserve(module.globals.len())
                .map_err(|_| Error::resource("globals"))?;
            for global in &module.globals {
                let value = if global.ty.ty.is_nonnull_funcref() {
                    Value::FuncRef(None)
                } else if global.ty.ty.is_externref() && !global.ty.ty.is_nullable_externref() {
                    Value::ExternRef(None)
                } else {
                    zero_of(global.ty.ty)?
                };
                globals.push(SharedGlobal::new(value));
            }

            let mut tables = Vec::new();
            tables
                .try_reserve(module.tables.len())
                .map_err(|_| Error::resource("tables"))?;
            for declared in &module.tables {
                check_table_limits(*declared)?;
                let len = if declared.imported {
                    0
                } else {
                    usize::try_from(declared.minimum).map_err(|_| Error::resource("table"))?
                };
                tables.push(SharedTable::new(
                    TableInstance {
                        slots: null_slots(declared.kind, len)?,
                        maximum: declared.maximum,
                        nullable: declared.nullable,
                        table64: declared.table64,
                    },
                    store.identity(),
                ));
            }

            let mut tag_identities = module
                .tags
                .iter()
                .map(|_| fresh_tag_identity())
                .collect::<Vec<_>>();

            for (position, import) in module.imports.iter().enumerate() {
                if import.kind == ImportKind::Func {
                    continue;
                }
                let value = import_values
                    .get_mut(position)
                    .and_then(Option::take)
                    .ok_or(Error::link("import kind"))?;
                match (import.kind, value) {
                    (ImportKind::Memory, ImportValue::Memory { bytes, maximum }) => {
                        let declared = module
                            .memories
                            .get(to_index(import.index)?)
                            .ok_or(Error::link("memory import"))?
                            .ty;
                        let memory = import_memory(declared, bytes, maximum)?;
                        let slot = memories
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("memory import"))?;
                        *slot = SharedMemory::new(memory);
                    }
                    (ImportKind::Memory, ImportValue::SharedMemory(shared)) => {
                        let declared = module
                            .memories
                            .get(to_index(import.index)?)
                            .ok_or(Error::link("memory import"))?
                            .ty;
                        check_shared_memory(declared, &shared)?;
                        let slot = memories
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("memory import"))?;
                        *slot = shared;
                    }
                    (ImportKind::Table, ImportValue::Table { slots, maximum }) => {
                        link_table(module, import.index, ElemKind::Func, slots.len(), maximum)?;
                        check_func_slots(module, &slots)?;
                        reject_null_slots(module, import.index, &slots)?;
                        let slots = translate_func_slots(module, &funcs_map, &slots)?;
                        let declared = module
                            .tables
                            .get(to_index(import.index)?)
                            .copied()
                            .ok_or(Error::link("table import"))?;
                        let table = tables
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("table import"))?;
                        *table = SharedTable::new(
                            TableInstance {
                                slots: TableSlots::Func(slots),
                                maximum: maximum.map(u64::from),
                                nullable: declared.nullable,
                                table64: false,
                            },
                            store.identity(),
                        );
                    }
                    (ImportKind::Table, ImportValue::ExternTable { slots, maximum }) => {
                        link_table(module, import.index, ElemKind::Extern, slots.len(), maximum)?;
                        reject_null_slots(module, import.index, &slots)?;
                        let declared = module
                            .tables
                            .get(to_index(import.index)?)
                            .copied()
                            .ok_or(Error::link("table import"))?;
                        let table = tables
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("table import"))?;
                        *table = SharedTable::new(
                            TableInstance {
                                slots: TableSlots::Extern(slots),
                                maximum: maximum.map(u64::from),
                                nullable: declared.nullable,
                                table64: false,
                            },
                            store.identity(),
                        );
                    }
                    (ImportKind::Table, ImportValue::SharedTable(shared)) => {
                        check_shared_table(module, import.index, &shared, store.identity())?;
                        let table = tables
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("table import"))?;
                        *table = shared;
                    }
                    (ImportKind::Tag, ImportValue::Tag) => {
                        if to_index(import.index)? >= module.tags.len() {
                            return Err(Error::link("tag import"));
                        }
                    }
                    (ImportKind::Tag, ImportValue::SharedTag(identity)) => {
                        let slot = tag_identities
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("tag import"))?;
                        *slot = identity;
                    }
                    (ImportKind::Global, ImportValue::Global(value)) => {
                        let declared = module
                            .globals
                            .get(to_index(import.index)?)
                            .ok_or(Error::link("global import"))?
                            .ty;
                        if !fits(&module.types, value, declared.ty) {
                            return Err(Error::link("global import"));
                        }
                        let slot = globals
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("global import"))?;
                        *slot = SharedGlobal::new(value);
                    }
                    (ImportKind::Global, ImportValue::SharedGlobal(shared)) => {
                        let declared = module
                            .globals
                            .get(to_index(import.index)?)
                            .ok_or(Error::link("global import"))?
                            .ty;
                        if !fits(&module.types, shared.get(), declared.ty) {
                            return Err(Error::link("global import"));
                        }
                        let slot = globals
                            .get_mut(to_index(import.index)?)
                            .ok_or(Error::link("global import"))?;
                        *slot = shared;
                    }
                    (ImportKind::Func, _) => return Err(Error::link("import kind")),
                    _ => return Err(Error::link("import kind")),
                }
            }
            if import_values.iter().any(Option::is_some) {
                return Err(Error::link("import kind"));
            }

            inner.instances.push(InstanceEnv {
                module: module.clone(),
                memories,
                globals,
                funcs: funcs_map.clone(),
                tables,
                elements: Vec::new(),
                tag_identities,
                jit: crate::jit::InstanceJit::compile_module(module),
            });

            // Global initializers may construct references, so evaluation
            // allocates in the store arenas exactly as element items do. The
            // arenas and instance list borrow as disjoint fields.
            for index in 0..module.globals.len() {
                if module.globals[index].imported {
                    continue;
                }
                let init = module.globals[index].init;
                let ty = module.globals[index].ty.ty;
                let StoreInner {
                    instances,
                    arrays,
                    structs,
                    extern_objects,
                    extern_intern,
                    ..
                } = &mut *inner;
                let mut arenas = GcArenas {
                    arrays,
                    structs,
                    extern_objects,
                    extern_intern,
                };
                let env = instances.get(env_index).ok_or(Error::broken("instance"))?;
                let values = env
                    .globals
                    .iter()
                    .map(SharedGlobal::get)
                    .collect::<Vec<_>>();
                let value = eval_global_init(
                    &module.const_exprs,
                    init,
                    &values,
                    &funcs_map,
                    module,
                    &mut arenas,
                )?;
                if !fits(&module.types, value, ty) {
                    return Err(Error::broken("global initializer"));
                }
                let slot = env
                    .globals
                    .get(index)
                    .ok_or(Error::broken("global initializer"))?;
                slot.set(value);
            }
            {
                let env = inner
                    .instances
                    .get(env_index)
                    .ok_or(Error::broken("instance"))?;
                for (global, value) in module.globals.iter().zip(&env.globals) {
                    if !fits(&module.types, value.get(), global.ty.ty) {
                        return Err(Error::broken("global initializer"));
                    }
                }
            }

            let values = {
                let env = inner
                    .instances
                    .get(env_index)
                    .ok_or(Error::broken("instance"))?;
                env.globals
                    .iter()
                    .map(SharedGlobal::get)
                    .collect::<Vec<_>>()
            };
            {
                // Element items allocate in the store's GC arenas while the
                // instance is still assembling, so the arenas and the
                // instance list borrow as disjoint fields.
                let StoreInner {
                    instances,
                    arrays,
                    structs,
                    extern_objects,
                    extern_intern,
                    ..
                } = &mut *inner;
                let env = instances
                    .get_mut(env_index)
                    .ok_or(Error::broken("instance"))?;
                let mut arenas = GcArenas {
                    arrays,
                    structs,
                    extern_objects,
                    extern_intern,
                };
                init_table_initializers(
                    &env.module,
                    &values,
                    &env.tables,
                    &env.funcs,
                    &mut arenas,
                )?;
                init_elements(
                    &mut env.module,
                    &values,
                    &mut env.tables,
                    &env.funcs,
                    &mut env.elements,
                    &mut arenas,
                )?;
                init_data(&mut env.module, &values, &mut env.memories, &env.funcs)?;
            }
        }

        let instance = Self {
            store: store.clone(),
            env: env_index,
        };
        if let Some(index) = module.start {
            let func = {
                let inner = store.borrow();
                let env = inner
                    .instances
                    .get(env_index)
                    .ok_or(Error::broken("instance"))?;
                *env.funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("start"))?
            };
            store.borrow_mut().call(func, Vec::new())?;
        }
        Ok(instance)
    }

    /// Store containing this instance.
    #[must_use]
    pub fn store(&self) -> Store {
        self.store.clone()
    }

    /// Call an exported function.
    ///
    /// # Errors
    /// The export is missing, the arguments do not match, or the call traps.
    pub fn invoke(&mut self, name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
        self.invoke_with_mode(name, args, crate::jit::WasmJitMode::Native)
    }

    /// Snapshot of shared `ae-codegen` compilation, W^X publication, native
    /// execution, emulation, guard-exit, OSR, and proof telemetry for this instance.
    ///
    /// # Errors
    /// Returns an error if the instance slot is missing from the store.
    pub fn jit_report(&self) -> Result<crate::jit::WasmJitReport, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        Ok(env.jit.report)
    }

    /// Call an exported function using safe byte-stream emulation of compiled
    /// `Arm64` or `X86_64` machine code (`ae_codegen::emulate`), falling back
    /// to the interpreter on guard exits or uncompiled operations.
    ///
    /// # Errors
    /// The export is missing, the arguments do not match, or the call traps.
    pub fn invoke_emulated(
        &mut self,
        name: &str,
        args: &[Value],
        target: ae_codegen::TargetArch,
    ) -> Result<Vec<Value>, Error> {
        self.invoke_with_mode(name, args, crate::jit::WasmJitMode::Emulated(target))
    }

    /// Call an exported function exclusively on the Wasm bytecode interpreter,
    /// bypassing compiled native and emulated leaves.
    ///
    /// # Errors
    /// The export is missing, the arguments do not match, or the call traps.
    pub fn invoke_interpreted(&mut self, name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
        self.invoke_with_mode(name, args, crate::jit::WasmJitMode::Interpreted)
    }

    fn invoke_with_mode(
        &mut self,
        name: &str,
        args: &[Value],
        mode: crate::jit::WasmJitMode,
    ) -> Result<Vec<Value>, Error> {
        let mut inner = self.store.borrow_mut();
        let (func, sig) = {
            let env = inner
                .instances
                .get(self.env)
                .ok_or(Error::broken("instance"))?;
            let index = export_index(&env.module, name, ExportKind::Func)?;
            let sig = env.module.func_type(index)?.clone();
            let func = *env
                .funcs
                .get(to_index(index)?)
                .ok_or(Error::broken("function"))?;
            (func, sig)
        };
        if args.len() != sig.params.len() {
            return Err(Error::invalid("argument count"));
        }
        let args_fit = {
            let env = inner
                .instances
                .get(self.env)
                .ok_or(Error::broken("instance"))?;
            args.iter()
                .zip(&sig.params)
                .all(|(arg, ty)| fits(&env.module.types, *arg, *ty))
        };
        if !args_fit {
            return Err(Error::invalid("argument type"));
        }
        let prev = inner.jit_mode;
        inner.jit_mode = mode;
        let result = inner.call(func, args.to_vec());
        inner.jit_mode = prev;
        result
    }

    /// Bytes of an exported memory, copied atomically from the shared store.
    ///
    /// Use [`Self::shared_memory`] when linking; the copy returned here is a
    /// snapshot and writes to it cannot affect the instance.
    ///
    /// # Errors
    /// No memory is exported under `name`.
    pub fn memory(&self, name: &str) -> Result<Vec<u8>, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Memory)?;
        env.memories
            .get(to_index(index)?)
            .map(|memory| {
                memory
                    .0
                    .borrow()
                    .read_into(0, memory.0.borrow().byte_len())
                    .unwrap_or_default()
            })
            .ok_or(Error::invalid("memory export"))
    }

    /// Shared storage of an exported memory for linking into another instance.
    ///
    /// # Errors
    /// No memory is exported under `name`.
    pub fn shared_memory(&self, name: &str) -> Result<SharedMemory, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Memory)?;
        env.memories
            .get(to_index(index)?)
            .cloned()
            .ok_or(Error::invalid("memory export"))
    }

    /// Snapshot of an exported funcref table.
    ///
    /// `None` is null. `Some` is a store-wide function instance address.
    ///
    /// # Errors
    /// No funcref table is exported under `name`.
    pub fn table(&self, name: &str) -> Result<Vec<Option<u32>>, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Table)?;
        let table = env
            .tables
            .get(to_index(index)?)
            .ok_or(Error::invalid("table export"))?;
        match &table.borrow().slots {
            TableSlots::Func(slots) => Ok(slots.clone()),
            TableSlots::Extern(_) | TableSlots::Refs(_) => Err(Error::invalid("table export")),
        }
    }

    /// Shared storage of an exported table for linking into another instance.
    ///
    /// # Errors
    /// No table is exported under `name`.
    pub fn shared_table(&self, name: &str) -> Result<SharedTable, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Table)?;
        env.tables
            .get(to_index(index)?)
            .cloned()
            .ok_or(Error::invalid("table export"))
    }

    /// Snapshot of an exported externref table. `None` is null. `Some` is a host identity.
    ///
    /// # Errors
    /// No externref table is exported under `name`.
    pub fn extern_table(&self, name: &str) -> Result<Vec<Option<u64>>, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Table)?;
        let table = env
            .tables
            .get(to_index(index)?)
            .ok_or(Error::invalid("table export"))?;
        match &table.borrow().slots {
            TableSlots::Extern(slots) => Ok(slots.clone()),
            TableSlots::Func(_) | TableSlots::Refs(_) => Err(Error::invalid("table export")),
        }
    }

    /// Store function instance address of an exported function.
    ///
    /// # Errors
    /// No function is exported under `name`.
    pub fn shared_func(&self, name: &str) -> Result<u32, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Func)?;
        env.funcs
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid("function export"))
    }

    /// Tag and payload of one allocated exception.
    ///
    /// The index is the store's allocation order. The returned tag is translated
    /// to this instance's module-local tag index when that tag is visible here;
    /// otherwise it is the linked identity.
    ///
    /// # Errors
    /// `index` does not name an allocated exception.
    pub fn exception(&self, index: u32) -> Result<(u32, Vec<Value>), Error> {
        let inner = self.store.borrow();
        let exception = inner
            .exceptions
            .get(to_index(index)?)
            .ok_or(Error::invalid("exception"))?;
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let tag = env
            .tag_identities
            .iter()
            .position(|identity| *identity == exception.tag)
            .and_then(|index| u32::try_from(index).ok())
            .unwrap_or(exception.tag);
        Ok((tag, exception.payload.clone()))
    }

    /// Linked identity of an allocated exception's tag.
    ///
    /// This identity is stable when the exception crosses module boundaries.
    ///
    /// # Errors
    /// No exception object exists at `index`.
    pub fn exception_identity(&self, index: u32) -> Result<u32, Error> {
        let inner = self.store.borrow();
        inner
            .exceptions
            .get(to_index(index)?)
            .map(|exception| exception.tag)
            .ok_or(Error::invalid("exception"))
    }

    /// Index of an exported tag.
    ///
    /// Two tags with the same type have different indices. The index is the
    /// tag's position in the tag section.
    ///
    /// # Errors
    /// No tag is exported under `name`.
    pub fn tag(&self, name: &str) -> Result<u32, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Tag)?;
        if to_index(index)? >= env.module.tags.len() {
            return Err(Error::broken("tag"));
        }
        Ok(index)
    }

    /// Linked identity of an exported tag for linking into another instance.
    ///
    /// Unlike [`Self::tag`], which exposes the module-local index for
    /// diagnostics, this identity is shared across instances and is the value
    /// compared when exceptions cross module boundaries.
    ///
    /// # Errors
    /// No tag is exported under `name`.
    pub fn shared_tag(&self, name: &str) -> Result<u32, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Tag)?;
        env.tag_identities
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::invalid("tag export"))
    }

    /// Current value of an exported global.
    ///
    /// # Errors
    /// No global is exported under `name`.
    pub fn global(&self, name: &str) -> Result<Value, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Global)?;
        env.globals
            .get(to_index(index)?)
            .map(SharedGlobal::get)
            .ok_or(Error::invalid("global export"))
    }

    /// Shared storage of an exported global for linking into another instance.
    ///
    /// # Errors
    /// No global is exported under `name`.
    pub fn shared_global(&self, name: &str) -> Result<SharedGlobal, Error> {
        let inner = self.store.borrow();
        let env = inner
            .instances
            .get(self.env)
            .ok_or(Error::broken("instance"))?;
        let index = export_index(&env.module, name, ExportKind::Global)?;
        env.globals
            .get(to_index(index)?)
            .cloned()
            .ok_or(Error::invalid("global export"))
    }
}

fn export_index(module: &Module, name: &str, kind: ExportKind) -> Result<u32, Error> {
    module
        .exports
        .iter()
        .find(|export| export.name == name && export.kind == kind)
        .map(|export| export.index)
        .ok_or(Error::invalid("export"))
}

fn allocate_func(inner: &mut StoreInner, func: FuncInst) -> Result<u32, Error> {
    let address = u32::try_from(inner.funcs.len()).map_err(|_| Error::resource("functions"))?;
    inner
        .funcs
        .try_reserve(1)
        .map_err(|_| Error::resource("functions"))?;
    inner.funcs.push(func);
    Ok(address)
}

fn translate_func_slots(
    module: &Module,
    funcs: &[u32],
    slots: &[Option<u32>],
) -> Result<Vec<Option<u32>>, Error> {
    let mut out = Vec::new();
    out.try_reserve(slots.len())
        .map_err(|_| Error::resource("table"))?;
    for slot in slots {
        out.push(match slot {
            Some(local) => {
                if to_index(*local)? >= module.funcs.len() {
                    return Err(Error::link("table import"));
                }
                Some(
                    *funcs
                        .get(to_index(*local)?)
                        .ok_or(Error::link("table import"))?,
                )
            }
            None => None,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Host accessors for the WebAssembly JS API
// ---------------------------------------------------------------------------

impl SharedMemory {
    /// Current size in pages.
    #[must_use]
    pub fn size_pages(&self) -> u64 {
        self.0.borrow().pages()
    }

    /// Current size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> u64 {
        let len = self.0.borrow().byte_len();
        u64::try_from(len).unwrap_or(u64::MAX)
    }

    /// Copies the whole memory image.
    #[must_use]
    pub fn snapshot(&self) -> Vec<u8> {
        let borrowed = self.0.borrow();
        let len = borrowed.byte_len();
        borrowed.read_into(0, len).unwrap_or_default()
    }

    /// Replaces the memory image from byte zero. Returns `false` when the
    /// source does not fit the current memory.
    pub fn write_all(&self, bytes: &[u8]) -> bool {
        self.0.borrow().write_from_slice(0, bytes)
    }

    /// Grows by `delta` pages, returning the previous size in pages.
    ///
    /// Spec: WebAssembly 3.0 §4.2.8 (`memory.grow`).
    pub fn grow(&self, delta: u32) -> Option<u64> {
        self.0.borrow().grow_pages(u64::from(delta))
    }

    /// Monotonic generation bumped on every successful `memory.grow`.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.0.borrow().generation()
    }

    /// Whether this memory was constructed with `shared: true`.
    #[must_use]
    pub fn is_shared(&self) -> bool {
        self.0.borrow().is_shared()
    }

    /// Borrows the linear memory bytes directly under its lock (zero copy).
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        self.0.borrow().with_bytes(f)
    }

    /// Mutably borrows the linear memory bytes directly under its lock (zero copy).
    pub fn with_bytes_mut<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> R {
        self.0.borrow().with_bytes_mut(f)
    }
}

impl MemoryCoreHandle {
    /// Current size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> u64 {
        let len = LinearMemory {
            core: self.0.clone(),
        }
        .byte_len();
        u64::try_from(len).unwrap_or(u64::MAX)
    }

    /// Monotonic generation bumped on every successful `memory.grow`.
    #[must_use]
    pub fn generation(&self) -> u64 {
        LinearMemory {
            core: self.0.clone(),
        }
        .generation()
    }

    /// Borrows the linear memory bytes directly under its lock (zero copy).
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        LinearMemory {
            core: self.0.clone(),
        }
        .with_bytes(f)
    }

    /// Mutably borrows the linear memory bytes directly under its lock (zero copy).
    pub fn with_bytes_mut<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> R {
        LinearMemory {
            core: self.0.clone(),
        }
        .with_bytes_mut(f)
    }

    /// Grows by `delta` pages, returning the previous size in pages.
    pub fn grow(&self, delta: u32) -> Option<u64> {
        LinearMemory {
            core: self.0.clone(),
        }
        .grow_pages(u64::from(delta))
    }
}

impl SharedGlobal {
    /// Current value.
    #[must_use]
    pub fn value(&self) -> Value {
        self.get()
    }

    /// Writes the value without a mutability check.
    pub fn set_value(&self, value: Value) {
        self.set(value);
    }
}

impl SharedTable {
    /// Current number of slots.
    #[must_use]
    pub fn length(&self) -> u32 {
        u32::try_from(self.borrow().len()).unwrap_or(u32::MAX)
    }

    /// Whether the table stores funcrefs.
    #[must_use]
    pub fn is_funcref(&self) -> bool {
        matches!(self.borrow().slots, TableSlots::Func(_))
    }

    /// Reads one funcref slot. The outer `None` means "not a funcref table or
    /// index out of bounds"; the inner `None` is a null slot.
    #[must_use]
    pub fn funcref_get(&self, index: u32) -> Option<Option<u32>> {
        let table = self.borrow();
        let TableSlots::Func(slots) = &table.slots else {
            return None;
        };
        usize::try_from(index)
            .ok()
            .and_then(|at| slots.get(at).copied())
    }

    /// Writes one funcref slot, returning `false` when the index or kind does
    /// not fit.
    pub fn funcref_set(&self, index: u32, value: Option<u32>) -> bool {
        let mut table = self.borrow_mut();
        if !table.nullable && value.is_none() {
            return false;
        }
        let TableSlots::Func(slots) = &mut table.slots else {
            return false;
        };
        match usize::try_from(index).ok().and_then(|at| slots.get_mut(at)) {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    /// Grows a funcref table by `delta` slots filled with `init`, returning the
    /// previous length in slots.
    ///
    /// Spec: WebAssembly 3.0 §4.4.6 (`table.grow`).
    pub fn grow_funcref(&self, delta: u32, init: Option<u32>) -> Option<u32> {
        let mut table = self.borrow_mut();
        if !table.nullable && init.is_none() {
            return None;
        }
        let old = u64::try_from(table.len()).ok()?;
        let maximum = if table.table64 {
            table.maximum
        } else {
            Some(
                table
                    .maximum
                    .map_or(u64::from(u32::MAX), |max| max.min(u64::from(u32::MAX))),
            )
        };
        let new = old.checked_add(u64::from(delta))?;
        if new > maximum.unwrap_or(u64::MAX) {
            return None;
        }
        let TableSlots::Func(slots) = &mut table.slots else {
            return None;
        };
        let add = usize::try_from(delta).ok()?;
        slots.try_reserve(add).ok()?;
        slots.resize(usize::try_from(new).ok()?, init);
        u32::try_from(old).ok()
    }
}

impl Store {
    /// Creates a shared global outside any module, for `WebAssembly.Global`.
    #[must_use]
    pub fn new_global(&self, value: Value) -> SharedGlobal {
        SharedGlobal::new(value)
    }

    /// Allocates a fresh store-wide tag identity for `WebAssembly.Tag` / `JSTag`.
    #[must_use]
    pub fn new_tag(&self) -> u32 {
        fresh_tag_identity()
    }

    /// Resumes a suspended Wasm invocation after completing a cooperative host call.
    ///
    /// # Errors
    /// Traps on signature mismatch, host trap, or invalid continuation state.
    pub fn resume_call(
        &self,
        session: CallSession,
        expected_results: &[ValType],
        outcome: Result<Vec<Value>, HostAbort>,
    ) -> Result<CallStep, Error> {
        self.borrow_mut()
            .resume_session(session, expected_results, outcome)
    }
}

impl Instance {
    /// Instantiates a module in `store` without invoking its `(start $fn)`
    /// function, returning `(instance, start_func_addr)`.
    ///
    /// # Errors
    /// Fails on import, memory, table, global, element, or data link errors.
    pub fn instantiate_in_store_deferred_start(
        module: &Module,
        import_values: Vec<ImportValue>,
        store: &Store,
    ) -> Result<(Self, Option<u32>), Error> {
        let mut copy = module.clone();
        copy.start = None;
        let instance = Self::instantiate_in_store(&copy, import_values, store)?;
        let start_addr = match module.start {
            Some(index) => {
                let inner = store.borrow();
                let env = inner
                    .instances
                    .get(instance.env)
                    .ok_or(Error::broken("instance"))?;
                Some(
                    *env.funcs
                        .get(to_index(index)?)
                        .ok_or(Error::broken("start"))?,
                )
            }
            None => None,
        };
        Ok((instance, start_addr))
    }

    /// Starts a stepped call to exported function `name` without holding the
    /// store borrow across host calls.
    ///
    /// # Errors
    /// The export is missing, arguments mismatch, or execution traps.
    pub fn start_call(&self, name: &str, args: &[Value]) -> Result<CallStep, Error> {
        let (func, sig) = {
            let inner = self.store.borrow();
            let env = inner
                .instances
                .get(self.env)
                .ok_or(Error::broken("instance"))?;
            let index = export_index(&env.module, name, ExportKind::Func)?;
            let sig = env.module.func_type(index)?.clone();
            let func = *env
                .funcs
                .get(to_index(index)?)
                .ok_or(Error::broken("function"))?;
            (func, sig)
        };
        if args.len() != sig.params.len() {
            return Err(Error::invalid("argument count"));
        }
        let mut inner = self.store.borrow_mut();
        inner.start_session(func, args.to_vec())
    }

    /// Starts a stepped call to a store-wide function address.
    ///
    /// # Errors
    /// The address is invalid or execution traps.
    pub fn start_call_addr(&self, address: u32, args: &[Value]) -> Result<CallStep, Error> {
        let mut inner = self.store.borrow_mut();
        inner.start_session(address, args.to_vec())
    }

    /// Calls a store-wide function address. Table entries and `SharedFunc`
    /// imports carry this identity.
    ///
    /// # Errors
    /// The address is not a function of this store, the arguments do not match
    /// its type, or the call traps.
    pub fn invoke_addr(&mut self, address: u32, args: &[Value]) -> Result<Vec<Value>, Error> {
        let mut inner = self.store.borrow_mut();
        inner.call(address, args.to_vec())
    }
}

impl Module {
    /// Type of an exported function as `(params, results)`.
    #[must_use]
    pub fn exported_func_type(&self, name: &str) -> Option<(Vec<ValType>, Vec<ValType>)> {
        let export = self
            .exports
            .iter()
            .find(|export| export.name == name && export.kind == ExportKind::Func)?;
        let func_ty = self.func_type(export.index).ok()?;
        Some((func_ty.params.clone(), func_ty.results.clone()))
    }

    /// Mutability and value type of an exported global.
    #[must_use]
    pub fn exported_global_type(&self, name: &str) -> Option<crate::types::GlobalType> {
        let export = self
            .exports
            .iter()
            .find(|export| export.name == name && export.kind == ExportKind::Global)?;
        self.globals
            .get(usize::try_from(export.index).ok()?)
            .map(|global| global.ty)
    }

    /// Parameter types of an imported tag.
    #[must_use]
    pub fn imported_tag_type(&self, import: &crate::Import) -> Option<Vec<ValType>> {
        if import.kind != ImportKind::Tag {
            return None;
        }
        let type_idx = *self.tags.get(usize::try_from(import.index).ok()?)?;
        let def = self.types.get(usize::try_from(type_idx).ok()?)?;
        match &def.composite {
            crate::types::Composite::Func(func) => Some(func.params.clone()),
            _ => None,
        }
    }

    /// Parameter types of an exported tag.
    #[must_use]
    pub fn exported_tag_type(&self, name: &str) -> Option<Vec<ValType>> {
        let export = self
            .exports
            .iter()
            .find(|export| export.name == name && export.kind == ExportKind::Tag)?;
        let type_idx = *self.tags.get(usize::try_from(export.index).ok()?)?;
        let def = self.types.get(usize::try_from(type_idx).ok()?)?;
        match &def.composite {
            crate::types::Composite::Func(func) => Some(func.params.clone()),
            _ => None,
        }
    }
}
