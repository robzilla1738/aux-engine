//! The `WebAssembly` namespace inside the interpreter.
//!
//! Spec: WebAssembly JS API §2 (`WebAssembly` namespace, `Module`, `Instance`,
//! `Memory`, `Table`, `Global`, `compile`, `instantiate`, `validate`) over the
//! WebAssembly Core spec §4 (execution) and §5 (binary format), executed by
//! [`ae_wasm`]. Decoding and validation run inside [`ae_wasm::Module::parse`],
//! and every instance is one [`ae_wasm::Instance`] in a single realm-wide
//! [`ae_wasm::Store`], so an exported function can be linked into a later
//! instance by identity.
//!
//! Object model. A wrapper is a heap cell whose `text` is
//! `"\u{1}wasm:<brand>:<id>"`. A script cannot write `text`, so the brand
//! cannot be forged; the id names an entry in [`Arena`], the out-of-heap table
//! that owns each compiled module, instance, memory, table, global, tag, and
//! exception. Unreachable `Module`, `Memory`, `Table`, `Global`, `Tag`, and
//! `Exception` wrappers release their arena entries through `buffer_registry`.
//!
//! Memory bridging. Both `ArrayBuffer`/`SharedArrayBuffer` and `ae-wasm`
//! linear memory share a single [`crate::buffer::DataBlock`] backing store, so
//! JS <-> Wasm calls execute with zero memory copy (`O(1)` in memory size).
//! Non-shared `ArrayBuffer` views carry the memory's growth generation and
//! automatically detach whenever `memory.grow` runs from JS or Wasm;
//! `shared: true` memories expose a `SharedArrayBuffer` that stays attached.
//!
//! Host calls & exceptions. Imported JS functions are linked through
//! `ImportValue::HostSlot` and driven via `ae-wasm`'s explicit-frame
//! trampoline (`start_call` / `resume_call`) without holding the arena borrow,
//! allowing arbitrary re-entrant JS <-> Wasm calls and cross-boundary
//! `WebAssembly.Tag` / `WebAssembly.Exception` / `WebAssembly.JSTag` flow.

use std::cell::RefCell;
use std::collections::BTreeMap;

use ae_gc::external_table::ExternalTypeTag;
use ae_gc::{ExternalHandle, Gc, GcError, GcScope};
use ae_wasm::{
    AbstractHeap, CallStep, Error as WasmError, ExportKind, HeapType, HostAbort, ImportKind,
    ImportValue, Instance, Module, RefType, SharedGlobal, SharedMemory, SharedTable, Store,
    ValType, Value as WasmValue,
};

use super::exec_run::{fail_gc, parse_key};
use super::{Fail, Interp, PropertyDesc, Val, host};
use crate::bigint::BigInt;
use crate::cell::{
    JsCell, KIND_ARRAY, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_ORDINARY, KIND_SHARED_ARRAY_BUFFER,
    KIND_TYPED_ARRAY, Key, Prop,
};
use crate::native::{SYM_TO_STRING_TAG, def_gc, def_gc_key, def_str, make_fn};

/// First native id owned by the `WebAssembly` namespace.
pub(crate) const N_WASM_BASE: u32 = 30_000;
/// One past the last native id owned by the `WebAssembly` namespace.
pub(crate) const N_WASM_END: u32 = 30_100;

const N_COMPILE: u32 = N_WASM_BASE;
const N_INSTANTIATE: u32 = N_WASM_BASE + 1;
const N_VALIDATE: u32 = N_WASM_BASE + 2;
const N_MODULE: u32 = N_WASM_BASE + 3;
const N_INSTANCE: u32 = N_WASM_BASE + 4;
const N_MEMORY: u32 = N_WASM_BASE + 5;
const N_TABLE: u32 = N_WASM_BASE + 6;
const N_GLOBAL: u32 = N_WASM_BASE + 7;
const N_COMPILE_ERROR: u32 = N_WASM_BASE + 8;
const N_LINK_ERROR: u32 = N_WASM_BASE + 9;
const N_RUNTIME_ERROR: u32 = N_WASM_BASE + 10;
const N_CUSTOM_SECTIONS: u32 = N_WASM_BASE + 11;
const N_MODULE_EXPORTS: u32 = N_WASM_BASE + 12;
const N_MODULE_IMPORTS: u32 = N_WASM_BASE + 13;
const N_INSTANCE_EXPORTS: u32 = N_WASM_BASE + 14;
const N_MEMORY_BUFFER: u32 = N_WASM_BASE + 15;
const N_MEMORY_GROW: u32 = N_WASM_BASE + 16;
const N_TABLE_LENGTH: u32 = N_WASM_BASE + 17;
const N_TABLE_GET: u32 = N_WASM_BASE + 18;
const N_TABLE_SET: u32 = N_WASM_BASE + 19;
const N_TABLE_GROW: u32 = N_WASM_BASE + 20;
const N_GLOBAL_VALUE: u32 = N_WASM_BASE + 21;
const N_GLOBAL_VALUE_SET: u32 = N_WASM_BASE + 22;
const N_GLOBAL_VALUE_OF: u32 = N_WASM_BASE + 23;
const N_CALL_EXPORT: u32 = N_WASM_BASE + 24;
const N_CALL_ADDRESS: u32 = N_WASM_BASE + 25;
const N_COMPILE_STREAMING: u32 = N_WASM_BASE + 26;
const N_INSTANTIATE_STREAMING: u32 = N_WASM_BASE + 27;
const N_STREAMING_ON_RESPONSE: u32 = N_WASM_BASE + 28;
const N_STREAMING_ON_BYTES: u32 = N_WASM_BASE + 29;
const N_TAG: u32 = N_WASM_BASE + 30;
const N_TAG_TYPE: u32 = N_WASM_BASE + 31;
const N_EXCEPTION: u32 = N_WASM_BASE + 32;
const N_EXCEPTION_IS: u32 = N_WASM_BASE + 33;
const N_EXCEPTION_GET_ARG: u32 = N_WASM_BASE + 34;
const N_EXCEPTION_STACK: u32 = N_WASM_BASE + 35;

/// High-bit tag marking `buffer_registry` finalizations owned by `wasm_api`.
pub(crate) const FINALIZER_TAG: u64 = 1 << 63;

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    (N_WASM_BASE..N_WASM_END).contains(&id)
}

/// Prefix every wrapper's `text` starts with.
const BRAND_PREFIX: &str = "\u{1}wasm:";

/// Hidden own property of the `WebAssembly` namespace holding the table-entry
/// identity records: repeating `(table id, address, function)` triples.
const REF_LIST: &str = "\u{1}refs";

/// Hidden own property rooting imported JS callables indexed by `HostSlot`.
const HOST_FUNCS: &str = "\u{1}hostFuncs";

/// Hidden own property rooting JS values interned as Wasm `externref` handles.
const EXTERN_REFS: &str = "\u{1}externRefs";

/// Releases one finalized arena entry when its JS wrapper is collected.
pub(crate) fn release_dead_entry(id: u64) {
    arena(|table| {
        table.entries.remove(&id);
    });
}

/// The brand of one heap wrapper.
#[derive(Debug, Clone)]
enum Wrapper {
    Module(u64),
    Instance(u64),
    Memory(u64),
    Table(u64),
    Global(u64),
    Tag(u64),
    Exception(u64),
    /// A callable view of one exported function.
    Func {
        instance: u64,
        export: String,
    },
    /// A callable view of one store-wide function address.
    Address {
        instance: u64,
        address: u32,
    },
}

fn brand_text(brand: &str, id: u64) -> String {
    format!("{BRAND_PREFIX}{brand}:{id}")
}

fn func_text(instance: u64, export: &str) -> String {
    format!("{BRAND_PREFIX}func:{instance}\u{1}{export}")
}

fn address_text(instance: u64, address: u32) -> String {
    format!("{BRAND_PREFIX}addr:{instance}\u{1}{address}")
}

fn parse_wrapper(text: &str) -> Option<Wrapper> {
    let rest = text.strip_prefix(BRAND_PREFIX)?;
    let (brand, tail) = rest.split_once(':')?;
    match brand {
        "module" => tail.parse().ok().map(Wrapper::Module),
        "instance" => tail.parse().ok().map(Wrapper::Instance),
        "memory" => tail.parse().ok().map(Wrapper::Memory),
        "table" => tail.parse().ok().map(Wrapper::Table),
        "global" => tail.parse().ok().map(Wrapper::Global),
        "tag" => tail.parse().ok().map(Wrapper::Tag),
        "exception" => tail.parse().ok().map(Wrapper::Exception),
        "func" => {
            let (instance, export) = tail.split_once('\u{1}')?;
            Some(Wrapper::Func {
                instance: instance.parse().ok()?,
                export: export.to_owned(),
            })
        }
        "addr" => {
            let (instance, address) = tail.split_once('\u{1}')?;
            Some(Wrapper::Address {
                instance: instance.parse().ok()?,
                address: address.parse().ok()?,
            })
        }
        _ => None,
    }
}

/// The brand of `val` when it is a wrapper of this namespace.
fn wrapper_of<'gc>(vm: &Interp<'gc>, val: Val<'gc>) -> Result<Option<Wrapper>, Fail<'gc>> {
    let Some(cell) = val.cell() else {
        return Ok(None);
    };
    let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    Ok(parse_wrapper(&text))
}

/// The arena id of the receiver, or a `TypeError` for a bad brand.
fn receiver_id<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, what: &str) -> Result<u64, Fail<'gc>> {
    let Some(cell) = this.cell() else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    match parse_wrapper(&text) {
        Some(wrapper) => {
            let (brand, id) = match wrapper {
                Wrapper::Module(id) => ("Module", id),
                Wrapper::Instance(id) => ("Instance", id),
                Wrapper::Memory(id) => ("Memory", id),
                Wrapper::Table(id) => ("Table", id),
                Wrapper::Global(id) => ("Global", id),
                Wrapper::Tag(id) => ("Tag", id),
                Wrapper::Exception(id) => ("Exception", id),
                Wrapper::Func { .. } | Wrapper::Address { .. } => {
                    return Err(vm.type_error("Illegal invocation"));
                }
            };
            if brand == what {
                Ok(id)
            } else {
                Err(vm.type_error("Illegal invocation"))
            }
        }
        None => Err(vm.type_error("Illegal invocation")),
    }
}

/// One out-of-heap WebAssembly object.
enum Entry {
    Module(Module, Vec<u8>),
    Instance(Instance, Module),
    Memory(SharedMemory),
    Table(SharedTable),
    Global(SharedGlobal, ValType, bool),
    Tag {
        identity: u32,
        parameters: Vec<ValType>,
    },
    Exception {
        tag_identity: u32,
        args: Vec<WasmValue>,
    },
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Module(..) => "Module",
            Self::Instance(..) => "Instance",
            Self::Memory(_) => "Memory",
            Self::Table(_) => "Table",
            Self::Global(..) => "Global",
            Self::Tag { .. } => "Tag",
            Self::Exception { .. } => "Exception",
        })
    }
}

/// Per-thread table of live WebAssembly objects.
struct Arena {
    store: Option<Store>,
    js_tag_identity: Option<u32>,
    entries: BTreeMap<u64, Entry>,
    host_sigs: BTreeMap<u64, (Vec<ValType>, Vec<ValType>)>,
    next: u64,
    next_host_slot: u64,
}

impl Arena {
    fn new() -> Self {
        Self {
            store: None,
            js_tag_identity: None,
            entries: BTreeMap::new(),
            host_sigs: BTreeMap::new(),
            next: 1,
            next_host_slot: 1,
        }
    }

    fn store(&mut self) -> Store {
        self.store.get_or_insert_with(Store::new).clone()
    }

    fn js_tag_identity(&mut self) -> u32 {
        if let Some(id) = self.js_tag_identity {
            return id;
        }
        let store = self.store();
        let id = store.new_tag();
        self.js_tag_identity = Some(id);
        id
    }

    fn insert(&mut self, entry: Entry) -> u64 {
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.entries.insert(id, entry);
        id
    }

    fn alloc_host_slot(&mut self, sig: (Vec<ValType>, Vec<ValType>)) -> u64 {
        let slot = self.next_host_slot;
        self.next_host_slot = self.next_host_slot.saturating_add(1);
        self.host_sigs.insert(slot, sig);
        slot
    }
}

impl std::fmt::Debug for Arena {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Arena")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

thread_local! {
    static ARENA: RefCell<Arena> = RefCell::new(Arena::new());
}

/// Runs `body` with the thread's arena.
fn arena<R>(body: impl FnOnce(&mut Arena) -> R) -> R {
    ARENA.with(|cell| body(&mut cell.borrow_mut()))
}

/// The engine store of this thread's realm.
fn engine_store() -> Store {
    arena(Arena::store)
}

/// Inserts one entry and returns its id.
fn insert_entry(entry: Entry) -> u64 {
    arena(|table| table.insert(entry))
}

/// One native invocation.
pub(crate) struct Call<'a, 'gc> {
    /// Invoked function object.
    pub callee: Val<'gc>,
    /// `this` value.
    pub this: Val<'gc>,
    /// Argument list.
    pub args: &'a [Val<'gc>],
    /// `new.target`.
    pub new_target: Val<'gc>,
    /// Whether the call was a construction.
    pub construct: bool,
}

impl<'gc> Call<'_, 'gc> {
    fn arg(&self, index: usize) -> Val<'gc> {
        self.args.get(index).copied().unwrap_or_else(Val::undef)
    }
}

/// Dispatches one `WebAssembly` native.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_COMPILE => compile(vm, c.arg(0)),
        N_INSTANTIATE => instantiate_static(vm, c.arg(0), c.arg(1)),
        N_VALIDATE => validate(vm, c.arg(0)),
        N_MODULE => module_ctor(vm, c.arg(0), c.construct, c.new_target),
        N_INSTANCE => instance_ctor(vm, c.arg(0), c.arg(1), c.construct, c.new_target),
        N_MEMORY => memory_ctor(vm, c.arg(0), c.construct, c.new_target),
        N_TABLE => table_ctor(vm, c.arg(0), c.arg(1), c.construct, c.new_target),
        N_GLOBAL => global_ctor(vm, c.arg(0), c.arg(1), c.construct, c.new_target),
        N_COMPILE_ERROR => error_ctor(vm, "CompileError", c.arg(0)),
        N_LINK_ERROR => error_ctor(vm, "LinkError", c.arg(0)),
        N_RUNTIME_ERROR => error_ctor(vm, "RuntimeError", c.arg(0)),
        N_CUSTOM_SECTIONS => custom_sections(vm, c.arg(0), c.arg(1)),
        N_MODULE_EXPORTS => module_exports(vm, c.arg(0)),
        N_MODULE_IMPORTS => module_imports(vm, c.arg(0)),
        N_INSTANCE_EXPORTS => instance_exports(vm, c.this),
        N_MEMORY_BUFFER => memory_buffer(vm, c.this),
        N_MEMORY_GROW => memory_grow(vm, c.this, c.arg(0)),
        N_TABLE_LENGTH => table_length(vm, c.this),
        N_TABLE_GET => table_get(vm, c.this, c.arg(0)),
        N_TABLE_SET => table_set(vm, c.this, c.arg(0), c.args.get(1).copied()),
        N_TABLE_GROW => table_grow(vm, c.this, c.arg(0), c.arg(1)),
        N_GLOBAL_VALUE => global_value(vm, c.this),
        N_GLOBAL_VALUE_SET => global_value_set(vm, c.this, c.arg(0)),
        N_GLOBAL_VALUE_OF => global_value(vm, c.this),
        N_CALL_EXPORT => call_export(vm, c.callee, c.args),
        N_CALL_ADDRESS => call_address(vm, c.callee, c.args),
        N_COMPILE_STREAMING => compile_streaming(vm, c.arg(0)),
        N_INSTANTIATE_STREAMING => instantiate_streaming(vm, c.arg(0), c.arg(1)),
        N_STREAMING_ON_RESPONSE => streaming_on_response(vm, c.callee, c.arg(0)),
        N_STREAMING_ON_BYTES => streaming_on_bytes(vm, c.callee, c.arg(0)),
        N_TAG => tag_ctor(vm, c.arg(0), c.construct, c.new_target),
        N_TAG_TYPE => tag_type(vm, c.this),
        N_EXCEPTION => exception_ctor(vm, c.arg(0), c.arg(1), c.arg(2), c.construct, c.new_target),
        N_EXCEPTION_IS => exception_is(vm, c.this, c.arg(0)),
        N_EXCEPTION_GET_ARG => exception_get_arg(vm, c.this, c.arg(0), c.args.get(1).copied()),
        N_EXCEPTION_STACK => exception_stack(vm, c.this),
        _ => Err(host(format!("unknown WebAssembly native {id}"))),
    }
}

// ---------------------------------------------------------------------------
// Install
// ---------------------------------------------------------------------------

/// Installs the `WebAssembly` namespace and returns it.
///
/// Spec: WebAssembly JS API §2.1–§2.7. Every interface object is a Web IDL
/// constructor: `Module`, `Memory`, `Table`, and `Global` accept construction
/// without `new`, `Instance` requires it, and the three `WebAssembly` error
/// classes inherit `%Error%` and `%Error.prototype%`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    error_proto: Gc<'gc, JsCell>,
    error_ctor: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ns = ordinary(scope, object_proto)?;
    for (name, length, id) in [
        ("compile", 1, N_COMPILE),
        ("compileStreaming", 1, N_COMPILE_STREAMING),
        ("instantiate", 1, N_INSTANTIATE),
        ("instantiateStreaming", 1, N_INSTANTIATE_STREAMING),
        ("validate", 1, N_VALIDATE),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, ns, name, func, true, true, true)?;
    }

    // `WebAssembly.Module` (WebAssembly JS API §2.2). `Module()` and
    // `new Module()` both compile synchronously.
    let module_proto = ordinary(scope, object_proto)?;
    let module_ctor = make_fn(scope, "Module", 1, N_MODULE, function_proto, true)?;
    def_gc(
        scope,
        module_ctor,
        "prototype",
        module_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        module_proto,
        "constructor",
        module_ctor,
        true,
        false,
        true,
    )?;
    for (name, length, id) in [
        ("customSections", 2, N_CUSTOM_SECTIONS),
        ("exports", 1, N_MODULE_EXPORTS),
        ("imports", 1, N_MODULE_IMPORTS),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, module_ctor, name, func, true, true, true)?;
    }
    def_tag(scope, module_proto, string_proto, "WebAssembly.Module")?;
    def_gc(scope, ns, "Module", module_ctor, true, false, true)?;

    // `WebAssembly.Instance` (WebAssembly JS API §2.4) — construct-only, with
    // the [SameObject] `exports` attribute.
    let instance_proto = ordinary(scope, object_proto)?;
    let instance_ctor = make_fn(scope, "Instance", 1, N_INSTANCE, function_proto, true)?;
    def_gc(
        scope,
        instance_ctor,
        "prototype",
        instance_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        instance_proto,
        "constructor",
        instance_ctor,
        true,
        false,
        true,
    )?;
    let exports_getter = make_fn(
        scope,
        "get exports",
        0,
        N_INSTANCE_EXPORTS,
        function_proto,
        false,
    )?;
    def_enum_accessor(scope, instance_proto, "exports", Some(exports_getter), None)?;
    def_tag(scope, instance_proto, string_proto, "WebAssembly.Instance")?;
    def_gc(scope, ns, "Instance", instance_ctor, true, false, true)?;

    // `WebAssembly.Memory` (WebAssembly JS API §2.5).
    let memory_proto = ordinary(scope, object_proto)?;
    let memory_ctor = make_fn(scope, "Memory", 1, N_MEMORY, function_proto, true)?;
    def_gc(
        scope,
        memory_ctor,
        "prototype",
        memory_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        memory_proto,
        "constructor",
        memory_ctor,
        true,
        false,
        true,
    )?;
    let buffer_getter = make_fn(
        scope,
        "get buffer",
        0,
        N_MEMORY_BUFFER,
        function_proto,
        false,
    )?;
    def_enum_accessor(scope, memory_proto, "buffer", Some(buffer_getter), None)?;
    let grow = make_fn(scope, "grow", 1, N_MEMORY_GROW, function_proto, false)?;
    def_gc(scope, memory_proto, "grow", grow, true, true, true)?;
    def_tag(scope, memory_proto, string_proto, "WebAssembly.Memory")?;
    def_gc(scope, ns, "Memory", memory_ctor, true, false, true)?;

    // `WebAssembly.Table` (WebAssembly JS API §2.6).
    let table_proto = ordinary(scope, object_proto)?;
    let table_ctor = make_fn(scope, "Table", 1, N_TABLE, function_proto, true)?;
    def_gc(
        scope,
        table_ctor,
        "prototype",
        table_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        table_proto,
        "constructor",
        table_ctor,
        true,
        false,
        true,
    )?;
    let length_getter = make_fn(
        scope,
        "get length",
        0,
        N_TABLE_LENGTH,
        function_proto,
        false,
    )?;
    def_enum_accessor(scope, table_proto, "length", Some(length_getter), None)?;
    for (name, length, id) in [
        ("get", 1, N_TABLE_GET),
        ("grow", 1, N_TABLE_GROW),
        ("set", 1, N_TABLE_SET),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, table_proto, name, func, true, true, true)?;
    }
    def_tag(scope, table_proto, string_proto, "WebAssembly.Table")?;
    def_gc(scope, ns, "Table", table_ctor, true, false, true)?;

    // `WebAssembly.Global` (WebAssembly JS API §2.7).
    let global_proto = ordinary(scope, object_proto)?;
    let global_ctor = make_fn(scope, "Global", 1, N_GLOBAL, function_proto, true)?;
    def_gc(
        scope,
        global_ctor,
        "prototype",
        global_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global_proto,
        "constructor",
        global_ctor,
        true,
        false,
        true,
    )?;
    let value_getter = make_fn(scope, "get value", 0, N_GLOBAL_VALUE, function_proto, false)?;
    let value_setter = make_fn(
        scope,
        "set value",
        1,
        N_GLOBAL_VALUE_SET,
        function_proto,
        false,
    )?;
    def_enum_accessor(
        scope,
        global_proto,
        "value",
        Some(value_getter),
        Some(value_setter),
    )?;
    let value_of = make_fn(
        scope,
        "valueOf",
        0,
        N_GLOBAL_VALUE_OF,
        function_proto,
        false,
    )?;
    def_gc(scope, global_proto, "valueOf", value_of, true, true, true)?;
    def_tag(scope, global_proto, string_proto, "WebAssembly.Global")?;
    def_gc(scope, ns, "Global", global_ctor, true, false, true)?;

    // `WebAssembly.CompileError` / `LinkError` / `RuntimeError`
    // (WebAssembly JS API §2.8): error classes whose prototypes chain to
    // `%Error.prototype%` and whose constructors chain to `%Error%`.
    for (name, id) in [
        ("CompileError", N_COMPILE_ERROR),
        ("LinkError", N_LINK_ERROR),
        ("RuntimeError", N_RUNTIME_ERROR),
    ] {
        let proto = scope.alloc(JsCell::blank(crate::cell::KIND_ERROR))?;
        scope.write_field(proto, |cell| cell.proto(), Some(error_proto))?;
        def_str(scope, proto, string_proto, "name", name, true, false, true)?;
        def_str(scope, proto, string_proto, "message", "", true, false, true)?;
        let ctor = make_fn(scope, name, 1, id, function_proto, true)?;
        scope.write_field(ctor, |cell| cell.proto(), Some(error_ctor))?;
        def_gc(scope, ctor, "prototype", proto, false, false, false)?;
        def_gc(scope, proto, "constructor", ctor, true, false, true)?;
        def_gc(scope, ns, name, ctor, true, false, true)?;
    }

    // `WebAssembly.Tag` (WebAssembly Exception Handling JS API).
    let tag_proto = ordinary(scope, object_proto)?;
    let tag_ctor_fn = make_fn(scope, "Tag", 1, N_TAG, function_proto, true)?;
    def_gc(
        scope,
        tag_ctor_fn,
        "prototype",
        tag_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        tag_proto,
        "constructor",
        tag_ctor_fn,
        true,
        false,
        true,
    )?;
    let tag_type_fn = make_fn(scope, "type", 0, N_TAG_TYPE, function_proto, false)?;
    def_gc(scope, tag_proto, "type", tag_type_fn, true, true, true)?;
    def_tag(scope, tag_proto, string_proto, "WebAssembly.Tag")?;
    def_gc(scope, ns, "Tag", tag_ctor_fn, true, false, true)?;

    // `WebAssembly.Exception` (WebAssembly Exception Handling JS API).
    let exn_proto = ordinary(scope, object_proto)?;
    let exn_ctor_fn = make_fn(scope, "Exception", 2, N_EXCEPTION, function_proto, true)?;
    def_gc(
        scope,
        exn_ctor_fn,
        "prototype",
        exn_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        exn_proto,
        "constructor",
        exn_ctor_fn,
        true,
        false,
        true,
    )?;
    for (name, length, id) in [
        ("is", 1, N_EXCEPTION_IS),
        ("getArg", 2, N_EXCEPTION_GET_ARG),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, exn_proto, name, func, true, true, true)?;
    }
    let stack_getter = make_fn(
        scope,
        "get stack",
        0,
        N_EXCEPTION_STACK,
        function_proto,
        false,
    )?;
    def_enum_accessor(scope, exn_proto, "stack", Some(stack_getter), None)?;
    def_tag(scope, exn_proto, string_proto, "WebAssembly.Exception")?;
    def_gc(scope, ns, "Exception", exn_ctor_fn, true, false, true)?;

    // Singleton `WebAssembly.JSTag` with parameter type `["externref"]`.
    let js_tag_identity = arena(Arena::js_tag_identity);
    let js_tag_id = insert_entry(Entry::Tag {
        identity: js_tag_identity,
        parameters: vec![externref_type()],
    });
    let js_tag_cell = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(tag_proto));
        cell.set_text(brand_text("tag", js_tag_id));
        cell
    })?;
    def_gc(scope, ns, "JSTag", js_tag_cell, false, true, false)?;

    // Rooted arrays for table references, JS host import callables, and
    // externref JS values.
    let refs = scope.alloc(JsCell::blank(KIND_ARRAY))?;
    scope.write_field(refs, |cell| cell.proto(), Some(object_proto))?;
    def_gc(scope, ns, REF_LIST, refs, false, false, false)?;
    let host_funcs = scope.alloc(JsCell::blank(KIND_ARRAY))?;
    scope.write_field(host_funcs, |cell| cell.proto(), Some(object_proto))?;
    def_gc(scope, ns, HOST_FUNCS, host_funcs, false, false, false)?;
    let extern_refs = scope.alloc(JsCell::blank(KIND_ARRAY))?;
    scope.write_field(extern_refs, |cell| cell.proto(), Some(object_proto))?;
    def_gc(scope, ns, EXTERN_REFS, extern_refs, false, false, false)?;
    def_tag(scope, ns, string_proto, "WebAssembly")?;
    Ok(ns)
}

fn ordinary<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let cell = scope.alloc(JsCell::ordinary())?;
    scope.write_field(cell, |value| value.proto(), Some(proto))?;
    Ok(cell)
}

/// An ordinary object with a null prototype, the shape a `WebAssembly.Instance`
/// exports object has (WebAssembly JS API §2.4.1: the exports object is created
/// with `null` as its prototype and is non-extensible).
fn null_object<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = vm.alloc_with(|_| JsCell::blank(KIND_ORDINARY))?;
    Ok(Val::from_cell(cell))
}

/// Defines one non-writable, enumerable, non-configurable export property, the
/// attributes WebAssembly JS API §2.4.1 gives every export of the exports
/// object.
fn define_export<'gc>(
    vm: &mut Interp<'gc>,
    object: Val<'gc>,
    name: &str,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    let defined = vm.define_own_property(
        object,
        &parse_key(name),
        PropertyDesc {
            value: Some(value),
            writable: Some(false),
            enumerable: Some(true),
            configurable: Some(false),
            getter: None,
            setter: None,
        },
    )?;
    if defined {
        Ok(())
    } else {
        Err(host("an export property could not be defined"))
    }
}

/// Adopts `new.target.prototype` as the wrapper prototype.
///
/// WebAssembly JS API §2.2.1 step 4 (and the corresponding steps for the other
/// interfaces) uses `NewTarget.prototype` when it is an object, which is what
/// makes `class M extends WebAssembly.Module {}` construct an `M`.
fn adopt_new_target<'gc>(
    vm: &mut Interp<'gc>,
    wrapper: Val<'gc>,
    new_target: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    if vm.is_undefined(new_target) {
        return Ok(());
    }
    let Some(wrapper_cell) = wrapper.cell() else {
        return Ok(());
    };
    let prototype = vm.get_str(new_target, "prototype")?;
    if !vm.is_object(prototype)? {
        return Ok(());
    }
    let Some(prototype_cell) = prototype.cell() else {
        return Ok(());
    };
    vm.scope
        .mutate_cell(wrapper_cell, |object, token| {
            object.set_proto(token.field(prototype_cell));
        })
        .map_err(fail_gc)
}

/// Defines one enumerable accessor pair.
///
/// Web IDL §3.7.6 gives interface attributes and operations
/// `[[Enumerable]]: true`; `def_accessor_pair` deliberately installs the
/// non-enumerable shape most native call sites want, so the namespace uses this
/// variant.
fn def_enum_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    object: Gc<'gc, JsCell>,
    name: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    scope.mutate_cell(object, |cell, token| {
        let mut prop = Prop::data(Key::Str(name.into()), crate::value::undef());
        prop.accessor = true;
        prop.writable = false;
        prop.enumerable = true;
        prop.configurable = true;
        if let Some(getter) = getter {
            prop.getter = token.field(getter);
        }
        if let Some(setter) = setter {
            prop.setter = token.field(setter);
        }
        cell.push_prop(prop);
    })
}

fn def_tag<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    text: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(text);
        cell.set_proto(token.field(string_proto));
        cell
    })?;
    def_gc_key(
        scope,
        obj,
        crate::cell::Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

// ---------------------------------------------------------------------------
// Namespace lookups
// ---------------------------------------------------------------------------

/// The `WebAssembly` namespace object of this realm.
fn namespace<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.get_str(Val::from_cell(vm.global), "WebAssembly")
}

/// One constructor of the namespace.
fn interface<'gc>(vm: &mut Interp<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let ns = namespace(vm)?;
    vm.get_str(ns, name)
}

/// One prototype of the namespace.
fn interface_proto<'gc>(vm: &mut Interp<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let ctor = interface(vm, name)?;
    vm.get_str(ctor, "prototype")
}

// ---------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------

/// A wrapper cell of `brand` around arena entry `id`, with `proto`.
fn wrap<'gc>(
    vm: &mut Interp<'gc>,
    brand: &str,
    id: u64,
    proto_name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = interface_proto(vm, proto_name)?;
    let Some(proto_cell) = proto.cell() else {
        return Err(host("WebAssembly prototype is not an object"));
    };
    let text = brand_text(brand, id);
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(proto_cell));
        cell.set_text(text);
        cell
    })?;
    if matches!(
        brand,
        "module" | "memory" | "table" | "global" | "tag" | "exception"
    ) {
        vm.scope.finalization_register(
            vm.buffer_registry,
            cell.erase(),
            FINALIZER_TAG | id,
            None,
            None,
        );
    }
    Ok(Val::from_cell(cell))
}

/// A function wrapper invoked by [`N_CALL_EXPORT`].
fn wrap_func<'gc>(
    vm: &mut Interp<'gc>,
    instance: u64,
    export: &str,
    index: u32,
    length: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    let function_proto = vm.function_proto;
    // WebAssembly JS API §2.4.1: an exported function's `name` is the function
    // index in the module's index space, not the export name.
    let name = index.to_string();
    let cell = make_fn(
        &mut vm.scope,
        &name,
        length,
        N_CALL_EXPORT,
        function_proto,
        false,
    )
    .map_err(fail_gc)?;
    let text = func_text(instance, export);
    vm.scope
        .mutate_cell(cell, |object, _| object.set_text(text))
        .map_err(fail_gc)?;
    Ok(Val::from_cell(cell))
}

/// A function wrapper invoked by [`N_CALL_ADDRESS`].
fn wrap_address<'gc>(
    vm: &mut Interp<'gc>,
    instance: u64,
    address: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    let function_proto = vm.function_proto;
    let cell =
        make_fn(&mut vm.scope, "", 0, N_CALL_ADDRESS, function_proto, false).map_err(fail_gc)?;
    let text = address_text(instance, address);
    vm.scope
        .mutate_cell(cell, |object, _| object.set_text(text))
        .map_err(fail_gc)?;
    Ok(Val::from_cell(cell))
}

/// The `ArrayBuffer` or `SharedArrayBuffer` a `Memory` wrapper exposes, or `None`.
fn shadow_buffer<'gc>(
    vm: &Interp<'gc>,
    wrapper: Gc<'gc, JsCell>,
) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
    let target = vm
        .scope
        .read_field(wrapper, |cell| cell.target())
        .map_err(fail_gc)?;
    let Some(target) = target else {
        return Ok(None);
    };
    let kind = vm.scope.get(target).map_err(fail_gc)?.kind();
    Ok(
        if kind == KIND_ARRAY_BUFFER || kind == KIND_SHARED_ARRAY_BUFFER {
            Some(target)
        } else {
            None
        },
    )
}

/// Sets `target` as the backing buffer cell of a `Memory` wrapper.
fn set_shadow<'gc>(
    vm: &mut Interp<'gc>,
    wrapper: Gc<'gc, JsCell>,
    target: Gc<'gc, JsCell>,
) -> Result<(), Fail<'gc>> {
    vm.scope
        .mutate_cell(wrapper, |cell, token| cell.set_target(token.field(target)))
        .map_err(fail_gc)
}

/// Bytes of a real `ArrayBuffer` or `SharedArrayBuffer` cell.
fn array_buffer_bytes<'gc>(vm: &Interp<'gc>, cell: Gc<'gc, JsCell>) -> Result<Vec<u8>, Fail<'gc>> {
    let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
    if handle == 0 {
        return Ok(Vec::new());
    }
    vm.scope
        .external::<crate::buffer::DataBlock>(
            ExternalHandle::from_raw(handle),
            ExternalTypeTag::BACKING_STORE,
        )
        .map(crate::buffer::DataBlock::to_vec)
        .map_err(fail_gc)
}

/// Allocates an `ArrayBuffer` or `SharedArrayBuffer` over `block`.
fn new_data_block_buffer<'gc>(
    vm: &mut Interp<'gc>,
    block: crate::buffer::DataBlock,
    shared: bool,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let len = block.len() as f64;
    let handle = vm.insert_data_block(block)?;
    let (kind, proto) = if shared {
        (KIND_SHARED_ARRAY_BUFFER, vm.shared_array_buffer_proto)
    } else {
        (KIND_ARRAY_BUFFER, vm.array_buffer_proto)
    };
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(kind);
        cell.set_proto(token.field(proto));
        cell.set_primitive_id(handle.raw());
        cell.set_length(len);
        cell.set_extensible(!shared);
        cell
    })?;
    vm.scope.finalization_register(
        vm.buffer_registry,
        cell.erase(),
        u64::from(handle.raw()),
        None,
        Some(u64::from(handle.raw())),
    );
    Ok(cell)
}

/// A new standalone `ArrayBuffer` over `bytes`.
fn new_array_buffer<'gc>(
    vm: &mut Interp<'gc>,
    bytes: Vec<u8>,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    new_data_block_buffer(vm, crate::buffer::DataBlock::owned(bytes), false)
}

/// Detaches an `ArrayBuffer`, as `memory.grow` requires (ECMA-262 §25.1.6.4).
fn detach_array_buffer<'gc>(vm: &mut Interp<'gc>, cell: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
    let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
    if handle == 0 {
        return Ok(());
    }
    vm.scope
        .finalization_unregister(vm.buffer_registry, u64::from(handle));
    vm.scope
        .mutate_cell(cell, |object, _| {
            object.set_primitive_id(0);
            object.set_length(0.0);
        })
        .map_err(fail_gc)
}

/// Replaces the buffer view of a `Memory` wrapper with a fresh zero-copy view
/// over `memory`, detaching the previous non-shared `ArrayBuffer`.
fn install_memory_view<'gc>(
    vm: &mut Interp<'gc>,
    wrapper: Gc<'gc, JsCell>,
    memory: &SharedMemory,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let shared = memory.is_shared();
    let block = if shared {
        crate::buffer::DataBlock::wasm_shared(memory)
    } else {
        crate::buffer::DataBlock::wasm_unshared(memory)
    };
    let fresh = new_data_block_buffer(vm, block, shared)?;
    if !shared && let Some(old) = shadow_buffer(vm, wrapper)? {
        detach_array_buffer(vm, old)?;
    }
    set_shadow(vm, wrapper, fresh)?;
    Ok(fresh)
}

// ---------------------------------------------------------------------------
// Buffer sources and conversions
// ---------------------------------------------------------------------------

/// The bytes of a Web IDL `BufferSource`, or `None` for any other value.
fn buffer_source<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Option<Vec<u8>>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    let kind = vm.kind(cell)?;
    match kind {
        KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER => {
            let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
            if handle == 0 {
                return Err(vm.type_error("Cannot compile from a detached ArrayBuffer"));
            }
            Ok(Some(array_buffer_bytes(vm, cell)?))
        }
        KIND_TYPED_ARRAY | KIND_DATA_VIEW => {
            let target = vm
                .scope
                .read_field(cell, |object| object.target())
                .map_err(fail_gc)?;
            let Some(buffer) = target else {
                return Err(vm.type_error("Cannot compile from a detached view"));
            };
            let handle = vm.scope.get(buffer).map_err(fail_gc)?.primitive_id();
            if handle == 0 {
                return Err(vm.type_error("Cannot compile from a detached view"));
            }
            let bytes = array_buffer_bytes(vm, buffer)?;
            let (offset, length) = if kind == KIND_DATA_VIEW {
                let view = vm.scope.get(cell).map_err(fail_gc)?;
                (view.number(), view.length())
            } else {
                let (offset, element, count) = {
                    let view = vm.scope.get(cell).map_err(fail_gc)?;
                    (view.number(), view.primitive_id(), view.length())
                };
                let size = crate::buffer::element_size(element) as f64;
                let count = if count.is_nan() {
                    (bytes.len() as f64 - offset) / size
                } else {
                    count
                };
                (offset, count * size)
            };
            let start = to_offset(offset);
            let end = to_offset(offset + length);
            if start > end || end > bytes.len() {
                return Err(vm.type_error("Cannot compile from an out-of-range view"));
            }
            Ok(Some(bytes[start..end].to_vec()))
        }
        _ => Ok(None),
    }
}

fn to_offset(value: f64) -> usize {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value as usize
    }
}

/// `AddressValue` argument conversion (ECMA-262 §7.1.22 `ToIndex` shape).
///
/// WebAssembly JS API §2.3.1 converts every `AddressValue` operand with an
/// integral-range check that throws `TypeError`, not the `RangeError` a raw
/// `ToIndex` produces. A valid index that is outside a table stays a
/// `RangeError` at the operation itself.
fn to_index<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>, what: &str) -> Result<u32, Fail<'gc>> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.fract() != 0.0 || number < 0.0 {
        return Err(vm.type_error(&format!("invalid {what}")));
    }
    if number > f64::from(u32::MAX) {
        return Err(vm.type_error(&format!("invalid {what}")));
    }
    Ok(number as u32)
}

/// Reads a descriptor's `initial` (or legacy `minimum`) member.
///
/// The current dictionary spells the required member `initial`; older call sites
/// pass `minimum` instead. Supplying both is a `TypeError`, and one of them is
/// required.
fn descriptor_initial<'gc>(
    vm: &mut Interp<'gc>,
    descriptor: Val<'gc>,
    what: &str,
) -> Result<u32, Fail<'gc>> {
    let initial = vm.get_str(descriptor, "initial")?;
    let minimum = vm.get_str(descriptor, "minimum")?;
    if vm.is_undefined(initial) {
        if vm.is_undefined(minimum) {
            return Err(vm.type_error(&format!("{what} requires 'initial'")));
        }
        return to_index(vm, minimum, "initial size");
    }
    if !vm.is_undefined(minimum) {
        return Err(vm.type_error(&format!(
            "{what} cannot supply both 'initial' and 'minimum'"
        )));
    }
    to_index(vm, initial, "initial size")
}

/// ToUint32 for a WebAssembly `i32` argument (ECMA-262 §7.1.7).
fn wrap_u32(number: f64) -> u32 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let truncated = number.trunc();
    let modulo = truncated % 4_294_967_296.0;
    let modulo = if modulo < 0.0 {
        modulo + 4_294_967_296.0
    } else {
        modulo
    };
    modulo as u32
}

fn externref_type() -> ValType {
    ValType::Ref(RefType {
        nullable: true,
        heap: HeapType::Abstract(AbstractHeap::Extern),
    })
}

fn intern_externref<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let ns = namespace(vm)?;
    let list = vm.get_str(ns, EXTERN_REFS)?;
    let Some(cell) = list.cell() else {
        return Err(host("WebAssembly externref table missing"));
    };
    let idx = to_offset(vm.scope.get(cell).map_err(fail_gc)?.length());
    vm.array_push_val(list, value)?;
    // Offset by 1 so `Some(0)` is never confused with a null sentinel.
    Ok(idx as u64 + 1)
}

fn lookup_externref<'gc>(vm: &mut Interp<'gc>, id: u64) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(raw) = id.checked_sub(1).and_then(|v| u32::try_from(v).ok()) else {
        return Ok(Val::undef());
    };
    let ns = namespace(vm)?;
    let list = vm.get_str(ns, EXTERN_REFS)?;
    vm.read_index(list, raw)
}

fn register_host_func<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    sig: (Vec<ValType>, Vec<ValType>),
) -> Result<u64, Fail<'gc>> {
    let slot = arena(|table| table.alloc_host_slot(sig));
    let ns = namespace(vm)?;
    let list = vm.get_str(ns, HOST_FUNCS)?;
    let key = parse_key(&slot.to_string());
    vm.define_own_property(
        list,
        &key,
        PropertyDesc {
            value: Some(callee),
            writable: Some(true),
            enumerable: Some(false),
            configurable: Some(true),
            getter: None,
            setter: None,
        },
    )?;
    Ok(slot)
}

fn lookup_host_func<'gc>(vm: &mut Interp<'gc>, slot: u64) -> Result<Val<'gc>, Fail<'gc>> {
    let ns = namespace(vm)?;
    let list = vm.get_str(ns, HOST_FUNCS)?;
    vm.get_str(list, &slot.to_string())
}

/// `ToWebAssemblyValue` (WebAssembly JS API §2.3.1) for one parameter type.
fn to_wasm_value<'gc>(
    vm: &mut Interp<'gc>,
    ty: ValType,
    value: Val<'gc>,
) -> Result<WasmValue, Fail<'gc>> {
    Ok(match ty {
        ValType::I32 => WasmValue::I32(wrap_u32(vm.to_number(value)?)),
        ValType::I64 => {
            let big = vm.to_bigint(value)?;
            let wrapped = big.as_uint_n(64).map_err(|_| host("i64 conversion"))?;
            WasmValue::I64(wrapped.to_u64().unwrap_or(0))
        }
        ValType::F32 => {
            let number = vm.to_number(value)?;
            WasmValue::F32((number as f32).to_bits())
        }
        ValType::F64 => WasmValue::F64(vm.to_number(value)?.to_bits()),
        ValType::V128 => return Err(vm.type_error("v128 arguments are not supported")),
        ValType::Ref(ref_ty) => {
            if matches!(ref_ty.heap, HeapType::Abstract(AbstractHeap::Extern)) {
                if vm.is_nullish(value) {
                    if ref_ty.nullable {
                        WasmValue::ExternRef(None)
                    } else {
                        return Err(vm.type_error("non-nullable externref cannot be null"));
                    }
                } else {
                    WasmValue::ExternRef(Some(intern_externref(vm, value)?))
                }
            } else {
                reference_argument(vm, value)?
            }
        }
    })
}

/// A funcref argument: null, an exported-function wrapper, or a table entry
/// wrapper.
fn reference_argument<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<WasmValue, Fail<'gc>> {
    if vm.is_null(value) {
        return Ok(WasmValue::FuncRef(None));
    }
    match wrapper_of(vm, value)? {
        Some(Wrapper::Func { instance, export }) => {
            let address = instance_entry(instance, |entry| match entry {
                Entry::Instance(instance, _) => instance.shared_func(&export).ok(),
                _ => None,
            })
            .flatten();
            match address {
                Some(address) => Ok(WasmValue::FuncRef(Some(address))),
                None => Err(host("exported function has no store address")),
            }
        }
        Some(Wrapper::Address { address, .. }) => Ok(WasmValue::FuncRef(Some(address))),
        _ => Err(vm.type_error("parameter is not of type 'funcref'")),
    }
}

/// Reads an arena entry with `body`.
fn instance_entry<R>(id: u64, body: impl FnOnce(&Entry) -> R) -> Option<R> {
    arena(|table| table.entries.get(&id).map(body))
}

/// `ToJSValue` (WebAssembly JS API §2.3.4) for one result.
fn to_js_value<'gc>(
    vm: &mut Interp<'gc>,
    value: WasmValue,
    instance: u64,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(match value {
        WasmValue::I32(bits) => Val::number(f64::from(bits as i32)),
        WasmValue::I64(bits) => vm.new_bigint(BigInt::from_i64(bits as i64)),
        WasmValue::F32(bits) => Val::number(f64::from(f32::from_bits(bits))),
        WasmValue::F64(bits) => Val::number(f64::from_bits(bits)),
        WasmValue::FuncRef(None) | WasmValue::ExternRef(None) => Val::null(),
        WasmValue::FuncRef(Some(address)) => wrap_address(vm, instance, address)?,
        WasmValue::ExternRef(Some(id)) => lookup_externref(vm, id)?,
        _ => return Err(vm.type_error("unsupported reference result")),
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A `WebAssembly.<name>` error value.
fn wasm_error<'gc>(vm: &mut Interp<'gc>, name: &str, message: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = interface_proto(vm, name)?;
    let Some(cell) = proto.cell() else {
        return Err(host("WebAssembly error prototype is not an object"));
    };
    vm.make_error(cell, name, message)
}

/// A `WebAssembly.LinkError` throw for a missing import.
fn link_fail<'gc>(vm: &mut Interp<'gc>, message: &str) -> Fail<'gc> {
    match wasm_error(vm, "LinkError", message) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}

/// Translates one engine failure into the matching JavaScript error throw.
fn engine_fail<'gc>(vm: &mut Interp<'gc>, error: &WasmError) -> Fail<'gc> {
    let (class, message) = match error {
        WasmError::Malformed { offset, detail } => (
            "CompileError",
            format!("malformed wasm at {offset}: {detail}"),
        ),
        WasmError::Invalid { detail } | WasmError::InvalidIndexed { detail, .. } => {
            ("CompileError", format!("invalid wasm: {detail}"))
        }
        WasmError::InvalidOwned { detail } => ("CompileError", detail.clone()),
        WasmError::Unsupported { detail } => {
            ("CompileError", format!("unsupported feature: {detail}"))
        }
        WasmError::Link { detail } => ("LinkError", format!("link failure: {detail}")),
        WasmError::Resource { detail } => ("RuntimeError", format!("resource limit: {detail}")),
        WasmError::Trap(trap) => ("RuntimeError", format!("wasm trap: {trap}")),
        WasmError::Gc(detail) => ("RuntimeError", format!("heap failure: {detail}")),
        WasmError::Broken { detail } => ("RuntimeError", format!("engine invariant: {detail}")),
    };
    match wasm_error(vm, class, &message) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}

/// `new WebAssembly.<name>(message)`.
fn error_ctor<'gc>(
    vm: &mut Interp<'gc>,
    name: &str,
    message: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = if vm.is_undefined(message) {
        String::new()
    } else {
        vm.to_string(message)?
    };
    wasm_error(vm, name, &text)
}

// ---------------------------------------------------------------------------
// Compilation
// ---------------------------------------------------------------------------

/// Compiles `bytes` into a `Module` wrapper.
fn compile_bytes<'gc>(vm: &mut Interp<'gc>, bytes: &[u8]) -> Result<Val<'gc>, Fail<'gc>> {
    match Module::parse(bytes) {
        Ok(module) => {
            let id = insert_entry(Entry::Module(module, bytes.to_vec()));
            wrap(vm, "module", id, "Module")
        }
        Err(error) => Err(engine_fail(vm, &error)),
    }
}

/// `WebAssembly.compile(bufferSource)` (WebAssembly JS API §2.1.3).
fn compile<'gc>(vm: &mut Interp<'gc>, source: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let bytes = buffer_source(vm, source)?;
    promise_of(vm, move |vm| match bytes {
        Some(bytes) => compile_bytes(vm, &bytes),
        None => Err(vm.type_error("WebAssembly.compile requires a BufferSource")),
    })
}

/// `WebAssembly.compileStreaming(source)` (WebAssembly Web API §3.2.1).
fn compile_streaming<'gc>(vm: &mut Interp<'gc>, source: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    start_streaming(vm, source, None)
}

/// `WebAssembly.instantiateStreaming(source, importObject)` (WebAssembly Web API §3.2.2).
fn instantiate_streaming<'gc>(
    vm: &mut Interp<'gc>,
    source: Val<'gc>,
    import_object: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    start_streaming(vm, source, Some(import_object))
}

fn start_streaming<'gc>(
    vm: &mut Interp<'gc>,
    source: Val<'gc>,
    import_object: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let resolved = vm.promise_static_resolve(Val::from_cell(vm.promise_ctor), source, false)?;
    let function_proto = vm.function_proto;
    let on_resp = make_fn(
        &mut vm.scope,
        "",
        1,
        N_STREAMING_ON_RESPONSE,
        function_proto,
        false,
    )
    .map_err(fail_gc)?;
    let on_resp_val = Val::from_cell(on_resp);
    if let Some(imports) = import_object {
        vm.set_str(on_resp_val, "\u{1}hasImports", Val::bool(true), false)?;
        vm.set_str(on_resp_val, "\u{1}imports", imports, false)?;
    }
    let then_fn = vm.get_str(resolved, "then")?;
    vm.call_value(then_fn, resolved, &[on_resp_val], super::CallMode::Call)
}

fn is_wasm_mime(header: &str) -> bool {
    let essence = header.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/wasm")
}

fn streaming_on_response<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    response: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(response)? {
        return Err(vm.type_error("WebAssembly streaming requires a Response"));
    }
    let ok = vm.get_str(response, "ok")?;
    if !vm.to_boolean(ok)? {
        return Err(vm.type_error("WebAssembly streaming Response is not ok"));
    }
    let used = vm.get_str(response, "bodyUsed")?;
    if vm.to_boolean(used)? {
        return Err(vm.type_error("WebAssembly streaming Response body is already used"));
    }
    let headers = vm.get_str(response, "headers")?;
    if !vm.is_object(headers)? {
        return Err(vm.type_error("WebAssembly streaming Response missing headers"));
    }
    let get_fn = vm.get_str(headers, "get")?;
    let ct_key = vm.new_string("content-type")?;
    let ct_val = vm.call_value(get_fn, headers, &[ct_key], super::CallMode::Call)?;
    if vm.is_nullish(ct_val) {
        return Err(vm.type_error("Response has missing Content-Type for application/wasm"));
    }
    let ct = vm.to_string(ct_val)?;
    if !is_wasm_mime(&ct) {
        return Err(vm.type_error("Response Content-Type must be application/wasm"));
    }
    let ab_fn = vm.get_str(response, "arrayBuffer")?;
    let ab_promise = vm.call_value(ab_fn, response, &[], super::CallMode::Call)?;
    let function_proto = vm.function_proto;
    let on_bytes = make_fn(
        &mut vm.scope,
        "",
        1,
        N_STREAMING_ON_BYTES,
        function_proto,
        false,
    )
    .map_err(fail_gc)?;
    let on_bytes_val = Val::from_cell(on_bytes);
    let has_imports = vm.get_str(callee, "\u{1}hasImports")?;
    if vm.as_bool(has_imports) == Some(true) {
        let imports = vm.get_str(callee, "\u{1}imports")?;
        vm.set_str(on_bytes_val, "\u{1}hasImports", Val::bool(true), false)?;
        vm.set_str(on_bytes_val, "\u{1}imports", imports, false)?;
    }
    let then_fn = vm.get_str(ab_promise, "then")?;
    vm.call_value(then_fn, ab_promise, &[on_bytes_val], super::CallMode::Call)
}

fn streaming_on_bytes<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    ab_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(bytes) = buffer_source(vm, ab_val)? else {
        return Err(vm.type_error("Response arrayBuffer() did not return bytes"));
    };
    let module = compile_bytes(vm, &bytes)?;
    let has_imports = vm.get_str(callee, "\u{1}hasImports")?;
    if vm.as_bool(has_imports) != Some(true) {
        return Ok(module);
    }
    let imports = vm.get_str(callee, "\u{1}imports")?;
    let id = module_id_of(vm, module)?;
    let instance = instantiate(vm, id, imports)?;
    let result = vm.new_object()?;
    vm.create_data_str(result, "module", module)?;
    vm.create_data_str(result, "instance", instance)?;
    Ok(result)
}

/// `WebAssembly.validate(bufferSource)` (WebAssembly JS API §2.1.4).
fn validate<'gc>(vm: &mut Interp<'gc>, source: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    match buffer_source(vm, source)? {
        Some(bytes) => Ok(Val::bool(Module::parse(&bytes).is_ok())),
        None => Err(vm.type_error("WebAssembly.validate requires a BufferSource")),
    }
}

/// `WebAssembly.Module(bufferSource)` (WebAssembly JS API §2.2.1).
fn module_ctor<'gc>(
    vm: &mut Interp<'gc>,
    source: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Module requires 'new'"));
    }
    match buffer_source(vm, source)? {
        Some(bytes) => {
            let wrapper = compile_bytes(vm, &bytes)?;
            adopt_new_target(vm, wrapper, new_target)?;
            Ok(wrapper)
        }
        None => Err(vm.type_error("WebAssembly.Module requires a BufferSource")),
    }
}

/// A settled promise around `work`, as `compile`/`instantiate` return.
fn promise_of<'gc>(
    vm: &mut Interp<'gc>,
    work: impl FnOnce(&mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let promise = vm.new_async_promise()?;
    match work(vm) {
        Ok(value) => vm.resolve_promise(promise, value)?,
        Err(Fail::Throw(reason)) => vm.reject_promise(promise, reason)?,
        Err(Fail::Host(message)) => return Err(Fail::Host(message)),
    }
    Ok(Val::from_cell(promise))
}

// ---------------------------------------------------------------------------
// Instantiation
// ---------------------------------------------------------------------------

/// `WebAssembly.instantiate(source, importObject)` (WebAssembly JS API §2.1.2).
///
/// A `Module` argument resolves to the new `Instance`; a `BufferSource`
/// argument resolves to the `{module, instance}` record (§2.1.2 steps 6-8).
fn instantiate_static<'gc>(
    vm: &mut Interp<'gc>,
    source: Val<'gc>,
    import_object: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if let Some(Wrapper::Module(id)) = wrapper_of(vm, source)? {
        return promise_of(vm, move |vm| instantiate(vm, id, import_object));
    }
    let bytes = buffer_source(vm, source)?;
    promise_of(vm, move |vm| match bytes {
        Some(bytes) => {
            let module = compile_bytes(vm, &bytes)?;
            let id = module_id_of(vm, module)?;
            let instance = instantiate(vm, id, import_object)?;
            let result = vm.new_object()?;
            vm.create_data_str(result, "module", module)?;
            vm.create_data_str(result, "instance", instance)?;
            Ok(result)
        }
        None => Err(vm.type_error("WebAssembly.instantiate requires a BufferSource or Module")),
    })
}

fn module_id_of<'gc>(vm: &mut Interp<'gc>, module: Val<'gc>) -> Result<u64, Fail<'gc>> {
    match wrapper_of(vm, module)? {
        Some(Wrapper::Module(id)) => Ok(id),
        _ => Err(vm.type_error("expected a WebAssembly.Module")),
    }
}

/// `new WebAssembly.Instance(module, importObject)` (WebAssembly JS API §2.4.1).
fn instance_ctor<'gc>(
    vm: &mut Interp<'gc>,
    module: Val<'gc>,
    import_object: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Instance requires 'new'"));
    }
    let id = module_id_of(vm, module)?;
    let wrapper = instantiate(vm, id, import_object)?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

/// Instantiates module `id` with `import_object` and returns the wrapper.
fn instantiate<'gc>(
    vm: &mut Interp<'gc>,
    id: u64,
    import_object: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(Some((module, _bytes))) = instance_entry(id, |entry| match entry {
        Entry::Module(module, bytes) => Some((module.clone(), bytes.clone())),
        _ => None,
    }) else {
        return Err(vm.type_error("expected a WebAssembly.Module"));
    };
    // Web IDL §3.2.21: `optional object importObject` accepts `undefined` but
    // rejects every other non-object value (including null) with a TypeError
    // before linking.
    if !vm.is_undefined(import_object)
        && (vm.is_nullish(import_object) || !vm.is_object(import_object)?)
    {
        return Err(vm.type_error("importObject must be an object"));
    }
    let imports = module.import_entries().to_vec();
    let mut values = Vec::with_capacity(imports.len());
    let mut cells: BTreeMap<(u8, u32), Val<'gc>> = BTreeMap::new();
    for import in &imports {
        let Some(namespace) = import_namespace(vm, import_object, &import.module)? else {
            return Err(vm.type_error("import namespace is missing"));
        };
        let value = vm.get_str(namespace, &import.name)?;
        if vm.is_undefined(value) {
            return Err(link_fail(vm, "import is missing"));
        }
        let global_primitive =
            import.kind == ImportKind::Global && wrapper_of(vm, value)?.is_none();
        let imported = import_value(vm, &module, import, value)?;
        if global_primitive {
            // A primitive global import is materialised as a store global here;
            // a re-export must observe a real `WebAssembly.Global`, not the
            // primitive that crossed the boundary.
            if let ImportValue::SharedGlobal(shared) = &imported {
                let ty = module
                    .imported_global_type(import)
                    .map_or(ValType::I64, |declared| declared.ty);
                let id = insert_entry(Entry::Global(shared.clone(), ty, false));
                let wrapper = wrap(vm, "global", id, "Global")?;
                cells.insert((import_kind_tag(import.kind), import.index), wrapper);
            }
            values.push(imported);
            continue;
        }
        values.push(imported);
        cells.insert((import_kind_tag(import.kind), import.index), value);
    }
    let store = engine_store();
    let (instance, start_addr) =
        match Instance::instantiate_in_store_deferred_start(&module, values, &store) {
            Ok(pair) => pair,
            Err(error) => return Err(engine_fail(vm, &error)),
        };
    let instance_id = insert_entry(Entry::Instance(instance.clone(), module.clone()));
    if let Some(addr) = start_addr {
        let step = match instance.start_call_addr(addr, &[]) {
            Ok(step) => step,
            Err(error) => return Err(engine_fail(vm, &error)),
        };
        let _ = drive_wasm_call(vm, instance_id, &store, step)?;
    }
    // WebAssembly JS API §2.4.1: a fresh exports object with a null prototype,
    // one non-writable, enumerable, non-configurable property per export, then
    // made non-extensible.
    let exports = null_object(vm)?;
    for export in module.export_entries() {
        let value = match export.kind {
            ExportKind::Func => {
                if let Some(existing) =
                    cells.get(&(import_kind_tag(ImportKind::Func), export.index))
                {
                    *existing
                } else {
                    let length = module
                        .exported_func_type(&export.name)
                        .map_or(0, |(params, _)| u32::try_from(params.len()).unwrap_or(0));
                    wrap_func(vm, instance_id, &export.name, export.index, length)?
                }
            }
            ExportKind::Memory => {
                export_memory(vm, &instance, &module, &export.name, &cells, export.index)?
            }
            ExportKind::Table => {
                let Some(table) = instance.shared_table(&export.name).ok() else {
                    return Err(host("exported table is missing"));
                };
                if let Some(existing) =
                    cells.get(&(import_kind_tag(ImportKind::Table), export.index))
                {
                    *existing
                } else {
                    let id = insert_entry(Entry::Table(table));
                    wrap(vm, "table", id, "Table")?
                }
            }
            ExportKind::Global => {
                let Some(global) = instance.shared_global(&export.name).ok() else {
                    return Err(host("exported global is missing"));
                };
                if let Some(existing) =
                    cells.get(&(import_kind_tag(ImportKind::Global), export.index))
                {
                    *existing
                } else {
                    let global_type = module.exported_global_type(&export.name);
                    let (ty, mutable) = match global_type {
                        Some(ty) => (ty.ty, ty.mutable),
                        None => (ValType::I64, false),
                    };
                    let id = insert_entry(Entry::Global(global, ty, mutable));
                    wrap(vm, "global", id, "Global")?
                }
            }
            ExportKind::Tag => {
                let Some(identity) = instance.shared_tag(&export.name).ok() else {
                    return Err(host("exported tag is missing"));
                };
                if let Some(existing) = cells.get(&(import_kind_tag(ImportKind::Tag), export.index))
                {
                    *existing
                } else {
                    let parameters = module.exported_tag_type(&export.name).unwrap_or_default();
                    let id = insert_entry(Entry::Tag {
                        identity,
                        parameters,
                    });
                    let cell = wrap(vm, "tag", id, "Tag")?;
                    cells.insert((import_kind_tag(ImportKind::Tag), export.index), cell);
                    cell
                }
            }
        };
        define_export(vm, exports, &export.name, value)?;
    }
    vm.prevent_extensions(exports)?;
    let wrapper = wrap(vm, "instance", instance_id, "Instance")?;
    let Some(cell) = wrapper.cell() else {
        return Err(host("instance wrapper is not an object"));
    };
    let Some(exports_cell) = exports.cell() else {
        return Err(host("exports object is not an object"));
    };
    vm.scope
        .mutate_cell(cell, |object, token| {
            object.set_target(token.field(exports_cell))
        })
        .map_err(fail_gc)?;
    Ok(wrapper)
}

/// A memory export wrapper, reusing the imported wrapper when the export is
/// the imported memory (WebAssembly JS API §2.4.1 note on identity).
fn export_memory<'gc>(
    vm: &mut Interp<'gc>,
    instance: &Instance,
    module: &Module,
    name: &str,
    cells: &BTreeMap<(u8, u32), Val<'gc>>,
    index: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    if let Some(existing) = cells.get(&(import_kind_tag(ImportKind::Memory), index)) {
        return Ok(*existing);
    }
    let Some(memory) = instance.shared_memory(name).ok() else {
        return Err(host("exported memory is missing"));
    };
    let _ = module;
    let id = insert_entry(Entry::Memory(memory.clone()));
    let wrapper = wrap(vm, "memory", id, "Memory")?;
    let Some(cell) = wrapper.cell() else {
        return Err(host("memory wrapper is not an object"));
    };
    let _ = install_memory_view(vm, cell, &memory)?;
    Ok(wrapper)
}

/// One import's namespace object from `importObject`.
///
/// `None` means the namespace is absent. WebAssembly JS API §2.3.2's import
/// lookup treats a missing namespace (including a missing `importObject`) as a
/// `TypeError`; a present but non-object namespace is the same type error.
fn import_namespace<'gc>(
    vm: &mut Interp<'gc>,
    import_object: Val<'gc>,
    module: &str,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    if vm.is_undefined(import_object) {
        return Ok(None);
    }
    let namespace = vm.get_str(import_object, module)?;
    if vm.is_undefined(namespace) {
        return Ok(None);
    }
    if !vm.is_object(namespace)? {
        return Err(vm.type_error("import namespace is not an object"));
    }
    Ok(Some(namespace))
}

/// The spelling `WebAssembly.Module.exports` reports for an export kind.
fn export_kind_name(kind: ExportKind) -> &'static str {
    match kind {
        ExportKind::Func => "function",
        ExportKind::Table => "table",
        ExportKind::Memory => "memory",
        ExportKind::Global => "global",
        ExportKind::Tag => "tag",
    }
}

/// The spelling `WebAssembly.Module.imports` reports for an import kind.
fn import_kind_name(kind: ImportKind) -> &'static str {
    match kind {
        ImportKind::Func => "function",
        ImportKind::Table => "table",
        ImportKind::Memory => "memory",
        ImportKind::Global => "global",
        ImportKind::Tag => "tag",
    }
}

fn import_kind_tag(kind: ImportKind) -> u8 {
    match kind {
        ImportKind::Func => 0,
        ImportKind::Table => 1,
        ImportKind::Memory => 2,
        ImportKind::Global => 3,
        ImportKind::Tag => 4,
    }
}

/// One `ImportValue` (WebAssembly JS API §2.3.2 `ToWebAssemblyImportValue`).
fn import_value<'gc>(
    vm: &mut Interp<'gc>,
    module: &Module,
    import: &ae_wasm::Import,
    value: Val<'gc>,
) -> Result<ImportValue, Fail<'gc>> {
    match import.kind {
        ImportKind::Memory => {
            let Some(Wrapper::Memory(id)) = wrapper_of(vm, value)? else {
                return Err(link_fail(vm, "import is not a WebAssembly.Memory"));
            };
            let Some(Some(memory)) = instance_entry(id, |entry| match entry {
                Entry::Memory(memory) => Some(memory.clone()),
                _ => None,
            }) else {
                return Err(host("memory import has no engine memory"));
            };
            Ok(ImportValue::SharedMemory(memory))
        }
        ImportKind::Table => {
            let Some(Wrapper::Table(id)) = wrapper_of(vm, value)? else {
                return Err(link_fail(vm, "import is not a WebAssembly.Table"));
            };
            let Some(Some(table)) = instance_entry(id, |entry| match entry {
                Entry::Table(table) => Some(table.clone()),
                _ => None,
            }) else {
                return Err(host("table import has no engine table"));
            };
            Ok(ImportValue::SharedTable(table))
        }
        ImportKind::Global => {
            if let Some(Wrapper::Global(id)) = wrapper_of(vm, value)? {
                let Some(Some((global, _, mutable))) = instance_entry(id, |entry| match entry {
                    Entry::Global(global, ty, mutable) => Some((global.clone(), *ty, *mutable)),
                    _ => None,
                }) else {
                    return Err(host("global import has no engine global"));
                };
                if let Some(declared) = module.imported_global_type(import)
                    && declared.mutable
                    && !mutable
                {
                    return Err(link_fail(
                        vm,
                        "a mutable global import requires a mutable WebAssembly.Global",
                    ));
                }
                return Ok(ImportValue::SharedGlobal(global));
            }
            // WebAssembly JS API §2.3.2: an immutable global import also
            // accepts a Number (or BigInt for i64), converted with
            // ToWebAssemblyValue into a fresh store global. A mutable import
            // requires a `WebAssembly.Global` so writes stay observable.
            let Some(global_type) = module.imported_global_type(import) else {
                return Err(link_fail(vm, "global import has no declared type"));
            };
            if global_type.mutable {
                return Err(link_fail(
                    vm,
                    "a mutable global import requires a WebAssembly.Global",
                ));
            }
            let primitive = match global_type.ty {
                ValType::I64 => vm.bigint_id(value).is_some(),
                _ => vm.as_number(value).is_some(),
            };
            if !primitive {
                return Err(link_fail(
                    vm,
                    "a global import requires a WebAssembly.Global or a primitive value",
                ));
            }
            let stored = to_wasm_value(vm, global_type.ty, value)?;
            let store = engine_store();
            Ok(ImportValue::SharedGlobal(store.new_global(stored)))
        }
        ImportKind::Func => match wrapper_of(vm, value)? {
            Some(Wrapper::Func { instance, export }) => {
                let address = instance_entry(instance, |entry| match entry {
                    Entry::Instance(instance, _) => instance.shared_func(&export).ok(),
                    _ => None,
                })
                .flatten();
                match address {
                    Some(address) => Ok(ImportValue::SharedFunc(address)),
                    None => Err(host("imported function has no store address")),
                }
            }
            _ => {
                if let Some(cell) = value.cell()
                    && vm.kind(cell)? == crate::cell::KIND_FUNCTION
                {
                    let Some(sig) = module.imported_func_type(import) else {
                        return Err(link_fail(vm, "function import has no declared type"));
                    };
                    let slot = register_host_func(vm, value, sig)?;
                    return Ok(ImportValue::HostSlot(slot));
                }
                Err(link_fail(vm, "import is not a function"))
            }
        },
        ImportKind::Tag => {
            let Some(Wrapper::Tag(id)) = wrapper_of(vm, value)? else {
                return Err(link_fail(vm, "import is not a WebAssembly.Tag"));
            };
            let Some(Some((identity, parameters))) = instance_entry(id, |entry| match entry {
                Entry::Tag {
                    identity,
                    parameters,
                } => Some((*identity, parameters.clone())),
                _ => None,
            }) else {
                return Err(host("tag import has no engine identity"));
            };
            if let Some(expected) = module.imported_tag_type(import)
                && expected != parameters
            {
                return Err(link_fail(vm, "imported tag type mismatch"));
            }
            Ok(ImportValue::SharedTag(identity))
        }
    }
}

// ---------------------------------------------------------------------------
// Module reflection
// ---------------------------------------------------------------------------

/// `WebAssembly.Module.exports(module)` (WebAssembly JS API §2.2.2).
fn module_exports<'gc>(vm: &mut Interp<'gc>, module: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = module_id_of(vm, module)?;
    let Some(Some(module)) = instance_entry(id, |entry| match entry {
        Entry::Module(module, _) => Some(module.clone()),
        _ => None,
    }) else {
        return Err(vm.type_error("expected a WebAssembly.Module"));
    };
    let result = vm.new_array()?;
    for export in module.export_entries() {
        let descriptor = vm.new_object()?;
        let name = vm.new_string(&export.name)?;
        vm.create_data_str(descriptor, "name", name)?;
        let kind = vm.new_string(export_kind_name(export.kind))?;
        vm.create_data_str(descriptor, "kind", kind)?;
        vm.array_push_val(result, descriptor)?;
    }
    Ok(result)
}

/// `WebAssembly.Module.imports(module)` (WebAssembly JS API §2.2.3).
fn module_imports<'gc>(vm: &mut Interp<'gc>, module: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = module_id_of(vm, module)?;
    let Some(Some(module)) = instance_entry(id, |entry| match entry {
        Entry::Module(module, _) => Some(module.clone()),
        _ => None,
    }) else {
        return Err(vm.type_error("expected a WebAssembly.Module"));
    };
    let result = vm.new_array()?;
    for import in module.import_entries() {
        let descriptor = vm.new_object()?;
        let names = [
            ("module", import.module.clone()),
            ("name", import.name.clone()),
        ];
        for (key, text) in names {
            let value = vm.new_string(&text)?;
            vm.create_data_str(descriptor, key, value)?;
        }
        let kind = vm.new_string(import_kind_name(import.kind))?;
        vm.create_data_str(descriptor, "kind", kind)?;
        vm.array_push_val(result, descriptor)?;
    }
    Ok(result)
}

/// `WebAssembly.Module.customSections(module, name)` (WebAssembly JS API
/// §2.2.4). Each result is a `copy` of one custom section payload
/// (WebAssembly Core §5.5.1: id `0`, then a name and the contents).
fn custom_sections<'gc>(
    vm: &mut Interp<'gc>,
    module: Val<'gc>,
    name: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_undefined(name) {
        return Err(vm.type_error("WebAssembly.Module.customSections requires a section name"));
    }
    let id = module_id_of(vm, module)?;
    let Some(Some(bytes)) = instance_entry(id, |entry| match entry {
        Entry::Module(_, bytes) => Some(bytes.clone()),
        _ => None,
    }) else {
        return Err(vm.type_error("expected a WebAssembly.Module"));
    };
    // Compare exact UTF-16 code units: a lone surrogate in `name` must not be
    // folded to U+FFFD by a lossy display copy and match a different section.
    let wanted = vm.string_units(name)?;
    let result = vm.new_array()?;
    for payload in scan_custom_sections(&bytes) {
        if payload.0.encode_utf16().eq(wanted.iter().copied()) {
            let buffer = reset_free_buffer(vm, payload.1)?;
            vm.array_push_val(result, Val::from_cell(buffer))?;
        }
    }
    Ok(result)
}

/// A real `ArrayBuffer` not tied to any `Memory` wrapper.
fn reset_free_buffer<'gc>(
    vm: &mut Interp<'gc>,
    bytes: Vec<u8>,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    new_array_buffer(vm, bytes)
}

/// `(name, contents)` of each custom section (WebAssembly Core §5.5.1).
fn scan_custom_sections(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut sections = Vec::new();
    let mut at = 8.min(bytes.len());
    while at < bytes.len() {
        let Some(id) = bytes.get(at).copied() else {
            break;
        };
        at += 1;
        let Some((size, read)) = leb_u32(bytes, at) else {
            break;
        };
        at = read;
        let Some(end) = at.checked_add(size as usize) else {
            break;
        };
        let Some(payload) = bytes.get(at..end) else {
            break;
        };
        at = end;
        if id != 0 {
            continue;
        }
        let Some((name_len, after)) = leb_u32(payload, 0) else {
            continue;
        };
        let Some(name_end) = after.checked_add(name_len as usize) else {
            continue;
        };
        let Some(name) = payload.get(after..name_end) else {
            continue;
        };
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        let contents = payload.get(name_end..).unwrap_or_default();
        sections.push((name.to_owned(), contents.to_vec()));
    }
    sections
}

/// One unsigned LEB128 `u32`, returning the value and the next index.
fn leb_u32(bytes: &[u8], mut at: usize) -> Option<(u32, usize)> {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(at)?;
        at += 1;
        let digit = u32::from(byte & 0x7f);
        value |= digit.checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((value, at));
        }
        shift += 7;
        if shift >= 32 {
            return None;
        }
    }
}

// ---------------------------------------------------------------------------
// Instance accessors
// ---------------------------------------------------------------------------

/// `Instance.prototype.exports` (WebAssembly JS API §2.4.3).
fn instance_exports<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    receiver_id(vm, this, "Instance")?;
    let Some(cell) = this.cell() else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let exports = vm
        .scope
        .read_field(cell, |object| object.target())
        .map_err(fail_gc)?;
    match exports {
        Some(exports) => Ok(Val::from_cell(exports)),
        None => Err(host("instance wrapper has no exports object")),
    }
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

/// Pages a memory with 32-bit addresses can hold.
const MAX_MEMORY32_PAGES: u32 = 1 << 16;

/// `new WebAssembly.Memory({initial, maximum, shared})` (WebAssembly JS API
/// §2.5.1).
fn memory_ctor<'gc>(
    vm: &mut Interp<'gc>,
    descriptor: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Memory requires 'new'"));
    }
    if !vm.is_object(descriptor)? {
        return Err(vm.type_error("WebAssembly.Memory descriptor must be an object"));
    }
    let initial = descriptor_initial(vm, descriptor, "WebAssembly.Memory")?;
    let maximum = vm.get_str(descriptor, "maximum")?;
    let maximum = if vm.is_undefined(maximum) {
        None
    } else {
        Some(to_index(vm, maximum, "memory maximum")?)
    };
    if maximum.is_some_and(|max| max < initial) {
        return Err(vm.range_error("memory maximum is below the initial size"));
    }
    // A 32-bit memory type is valid only within the 4 GiB address space
    // (WebAssembly Core §3.2.4); an invalid type is a RangeError (JS API
    // §5.3).
    if initial > MAX_MEMORY32_PAGES || maximum.is_some_and(|max| max > MAX_MEMORY32_PAGES) {
        return Err(vm.range_error("memory size is above 65536 pages"));
    }
    let shared_val = vm.get_str(descriptor, "shared")?;
    let shared = vm.to_boolean(shared_val)?;
    if shared && maximum.is_none() {
        return Err(vm.type_error("shared WebAssembly.Memory requires 'maximum'"));
    }
    let pages = u64::from(initial);
    let len = usize::try_from(pages.saturating_mul(65_536)).unwrap_or(0);
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(len).is_err() {
        return Err(vm.range_error("memory allocation failed"));
    }
    bytes.resize(len, 0);
    let store = engine_store();
    let memory = if shared {
        match store.new_shared_memory(bytes, maximum.unwrap_or(initial)) {
            Ok(memory) => memory,
            Err(error) => return Err(engine_fail(vm, &error)),
        }
    } else {
        match store.new_memory(bytes, maximum) {
            Ok(memory) => memory,
            Err(error) => return Err(engine_fail(vm, &error)),
        }
    };
    let id = insert_entry(Entry::Memory(memory.clone()));
    let wrapper = wrap(vm, "memory", id, "Memory")?;
    let Some(cell) = wrapper.cell() else {
        return Err(host("memory wrapper is not an object"));
    };
    let _ = install_memory_view(vm, cell, &memory)?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

/// The zero-copy `ArrayBuffer` or `SharedArrayBuffer` backing `this`.
fn memory_buffer<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Memory")?;
    let Some(cell) = this.cell() else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let Some(Some(memory)) = instance_entry(id, |entry| match entry {
        Entry::Memory(memory) => Some(memory.clone()),
        _ => None,
    }) else {
        return Err(host("memory entry is missing"));
    };
    if let Some(buffer) = shadow_buffer(vm, cell)? {
        let cur_len = vm.scope.get(buffer).map_err(fail_gc)?.length();
        let same_len = cur_len == memory.byte_len() as f64;
        if (memory.is_shared() && same_len) || (!memory.is_shared() && !vm.is_detached(buffer)?) {
            return Ok(Val::from_cell(buffer));
        }
    }
    let buffer = install_memory_view(vm, cell, &memory)?;
    Ok(Val::from_cell(buffer))
}

/// `Memory.prototype.grow(delta)` (WebAssembly JS API §2.5.3).
fn memory_grow<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    delta: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Memory")?;
    let delta = to_index(vm, delta, "memory growth")?;
    let Some(Some(memory)) = instance_entry(id, |entry| match entry {
        Entry::Memory(memory) => Some(memory.clone()),
        _ => None,
    }) else {
        return Err(host("memory entry is missing"));
    };
    let Some(previous) = memory.grow(delta) else {
        return Err(vm.range_error("memory grow exceeded the maximum"));
    };
    if let Some(cell) = this.cell() {
        let _ = install_memory_view(vm, cell, &memory)?;
    }
    Ok(Val::number(previous as f64))
}

// ---------------------------------------------------------------------------
// Table
// ---------------------------------------------------------------------------

/// `new WebAssembly.Table({element, initial, maximum})` (WebAssembly JS API
/// §2.6.1).
fn table_ctor<'gc>(
    vm: &mut Interp<'gc>,
    descriptor: Val<'gc>,
    value: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Table requires 'new'"));
    }
    if !vm.is_object(descriptor)? {
        return Err(vm.type_error("WebAssembly.Table descriptor must be an object"));
    }
    let element = vm.get_str(descriptor, "element")?;
    let element = vm.to_string(element)?;
    if !matches!(element.as_str(), "anyfunc" | "funcref") {
        return Err(vm.type_error("unsupported table element type"));
    }
    let initial = descriptor_initial(vm, descriptor, "WebAssembly.Table")?;
    let maximum = vm.get_str(descriptor, "maximum")?;
    let maximum = if vm.is_undefined(maximum) {
        None
    } else {
        Some(to_index(vm, maximum, "table maximum")?)
    };
    if maximum.is_some_and(|max| max < initial) {
        return Err(vm.range_error("table maximum is below the initial size"));
    }
    let store = engine_store();
    let engine_max = maximum;
    let table = match store.new_funcref_table(initial, engine_max) {
        Ok(table) => table,
        Err(error) => return Err(engine_fail(vm, &error)),
    };
    let id = insert_entry(Entry::Table(table));
    if !vm.is_undefined(value) {
        let fill = match reference_argument(vm, value)? {
            WasmValue::FuncRef(address) => address,
            _ => return Err(vm.type_error("table default value is not a function")),
        };
        if let Some(address) = fill {
            let filled = arena(|arena| match arena.entries.get(&id) {
                Some(Entry::Table(table)) => {
                    for index in 0..initial {
                        if !table.funcref_set(index, Some(address)) {
                            return false;
                        }
                    }
                    true
                }
                _ => false,
            });
            if !filled {
                return Err(host("table default value could not be installed"));
            }
            remember_ref(vm, id, address, value)?;
        }
    }
    let wrapper = wrap(vm, "table", id, "Table")?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

/// `Table.prototype.length` (WebAssembly JS API §2.6.3).
fn table_length<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Table")?;
    let length = arena(|table| match table.entries.get(&id) {
        Some(Entry::Table(table)) => Some(table.length()),
        _ => None,
    });
    match length {
        Some(length) => Ok(Val::number(f64::from(length))),
        None => Err(host("table entry is missing")),
    }
}

/// `Table.prototype.get(index)` (WebAssembly JS API §2.6.4).
fn table_get<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Table")?;
    let index = to_index(vm, index, "table index")?;
    let slot = arena(|table| match table.entries.get(&id) {
        Some(Entry::Table(table)) => Some(table.funcref_get(index)),
        _ => None,
    });
    match slot.flatten().flatten() {
        Some(address) => match recall_ref(vm, id, address)? {
            Some(value) => Ok(value),
            None => wrap_address(vm, id, address),
        },
        None => {
            let valid = arena(|table| match table.entries.get(&id) {
                Some(Entry::Table(table)) => Some(index < table.length()),
                _ => None,
            });
            match valid {
                Some(true) => Ok(Val::null()),
                _ => Err(vm.range_error("table index is out of bounds")),
            }
        }
    }
}

/// `Table.prototype.set(index, value)` (WebAssembly JS API §2.6.5).
fn table_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
    value: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Table")?;
    let index = to_index(vm, index, "table index")?;
    // An omitted second argument writes null; an explicit undefined is an
    // invalid `anyfunc` value and `reference_argument` throws a TypeError.
    let slot = match value {
        None => None,
        Some(value) => match reference_argument(vm, value)? {
            WasmValue::FuncRef(Some(address)) => Some(address),
            _ => None,
        },
    };
    let stored = arena(|table| match table.entries.get(&id) {
        Some(Entry::Table(table)) => Some(table.funcref_set(index, slot)),
        _ => None,
    });
    match stored {
        Some(true) => {
            if let (Some(address), Some(value)) = (slot, value) {
                remember_ref(vm, id, address, value)?;
            }
            Ok(Val::undef())
        }
        Some(false) => Err(vm.range_error("table index is out of bounds")),
        None => Err(host("table entry is missing")),
    }
}

/// Records the JavaScript function object for one table entry so
/// `Table.prototype.get` answers the same object (WebAssembly JS API §2.6.4).
fn remember_ref<'gc>(
    vm: &mut Interp<'gc>,
    table: u64,
    address: u32,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    let list = ref_list(vm)?;
    let Some(cell) = list.cell() else {
        return Ok(());
    };
    let length = to_offset(vm.scope.get(cell).map_err(fail_gc)?.length());
    let mut index = 0;
    while index + 2 < length {
        let key = vm.read_index(list, u32::try_from(index).unwrap_or(u32::MAX))?;
        let recorded = vm.read_index(list, u32::try_from(index + 1).unwrap_or(u32::MAX))?;
        if vm.as_number(key) == Some(table as f64)
            && vm.as_number(recorded) == Some(f64::from(address))
        {
            return vm.create_data_index(list, u32::try_from(index + 2).unwrap_or(u32::MAX), value);
        }
        index += 3;
    }
    let table_value = Val::number(table as f64);
    let address_value = Val::number(f64::from(address));
    vm.array_push_val(list, table_value)?;
    vm.array_push_val(list, address_value)?;
    vm.array_push_val(list, value)
}

/// The JavaScript function object recorded for one table entry, if any.
fn recall_ref<'gc>(
    vm: &mut Interp<'gc>,
    table: u64,
    address: u32,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    let list = ref_list(vm)?;
    let Some(cell) = list.cell() else {
        return Ok(None);
    };
    let length = to_offset(vm.scope.get(cell).map_err(fail_gc)?.length());
    let mut index = 0;
    while index + 2 < length {
        let key = vm.read_index(list, u32::try_from(index).unwrap_or(u32::MAX))?;
        let recorded = vm.read_index(list, u32::try_from(index + 1).unwrap_or(u32::MAX))?;
        if vm.as_number(key) == Some(table as f64)
            && vm.as_number(recorded) == Some(f64::from(address))
        {
            return Ok(Some(
                vm.read_index(list, u32::try_from(index + 2).unwrap_or(u32::MAX))?,
            ));
        }
        index += 3;
    }
    Ok(None)
}

/// The hidden table-entry identity list.
fn ref_list<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let ns = namespace(vm)?;
    vm.get_str(ns, REF_LIST)
}

/// `Table.prototype.grow(delta, value)` (WebAssembly JS API §2.6.6).
fn table_grow<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    delta: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Table")?;
    let delta = to_index(vm, delta, "table growth")?;
    let fill = if vm.is_nullish(value) {
        None
    } else {
        match reference_argument(vm, value)? {
            WasmValue::FuncRef(address) => address,
            _ => None,
        }
    };
    let grown = arena(|table| match table.entries.get(&id) {
        Some(Entry::Table(table)) => Some(table.grow_funcref(delta, fill)),
        _ => None,
    });
    match grown {
        Some(Some(previous)) => {
            if let Some(address) = fill {
                remember_ref(vm, id, address, value)?;
            }
            Ok(Val::number(f64::from(previous)))
        }
        Some(None) => Err(vm.range_error("table grow exceeded the maximum")),
        None => Err(host("table entry is missing")),
    }
}

// ---------------------------------------------------------------------------
// Global
// ---------------------------------------------------------------------------

/// The value type named by a `WebAssembly.Global` descriptor.
fn value_type<'gc>(vm: &mut Interp<'gc>, name: &str) -> Result<ValType, Fail<'gc>> {
    Ok(match name {
        "i32" => ValType::I32,
        "i64" => ValType::I64,
        "f32" => ValType::F32,
        "f64" => ValType::F64,
        _ => return Err(vm.type_error("unsupported global value type")),
    })
}

/// `new WebAssembly.Global({value, mutable}, init)` (WebAssembly JS API §2.7.1).
fn global_ctor<'gc>(
    vm: &mut Interp<'gc>,
    descriptor: Val<'gc>,
    init: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Global requires 'new'"));
    }
    if !vm.is_object(descriptor)? {
        return Err(vm.type_error("WebAssembly.Global descriptor must be an object"));
    }
    // Web IDL §3.2.14 converts dictionary members in lexicographic order, so a
    // descriptor with side-effecting getters observes `mutable` before `value`.
    let mutable = vm.get_str(descriptor, "mutable")?;
    let mutable = vm.to_boolean(mutable)?;
    let value = vm.get_str(descriptor, "value")?;
    let value = vm.to_string(value)?;
    let ty = value_type(vm, &value)?;
    let initial = if vm.is_undefined(init) {
        match ty {
            ValType::I64 => vm.new_bigint(BigInt::zero()),
            _ => Val::number(0.0),
        }
    } else {
        init
    };
    let stored = to_wasm_value(vm, ty, initial)?;
    let store = engine_store();
    let global = store.new_global(stored);
    let id = insert_entry(Entry::Global(global, ty, mutable));
    let wrapper = wrap(vm, "global", id, "Global")?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

/// The engine value and declared type of a `Global` wrapper.
fn global_slot(id: u64) -> Option<(WasmValue, ValType, bool)> {
    arena(|table| match table.entries.get(&id) {
        Some(Entry::Global(global, ty, mutable)) => Some((global.value(), *ty, *mutable)),
        _ => None,
    })
}

/// `Global.prototype.value` getter (WebAssembly JS API §2.7.3).
fn global_value<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Global")?;
    let Some((value, _, _)) = global_slot(id) else {
        return Err(host("global entry is missing"));
    };
    to_js_value(vm, value, id)
}

/// `Global.prototype.value` setter (WebAssembly JS API §2.7.4).
fn global_value_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Global")?;
    let Some((_, ty, mutable)) = global_slot(id) else {
        return Err(host("global entry is missing"));
    };
    if !mutable {
        return Err(vm.type_error("global is immutable"));
    }
    let stored = to_wasm_value(vm, ty, value)?;
    arena(|table| {
        if let Some(Entry::Global(global, _, _)) = table.entries.get(&id) {
            global.set_value(stored);
        }
    });
    Ok(Val::undef())
}

// ---------------------------------------------------------------------------
// Tags & Exceptions
// ---------------------------------------------------------------------------

fn val_type_from_str(name: &str) -> Option<ValType> {
    match name {
        "i32" => Some(ValType::I32),
        "i64" => Some(ValType::I64),
        "f32" => Some(ValType::F32),
        "f64" => Some(ValType::F64),
        "v128" => Some(ValType::V128),
        "externref" => Some(externref_type()),
        "anyfunc" | "funcref" => Some(ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Abstract(AbstractHeap::Func),
        })),
        _ => None,
    }
}

fn val_type_name(ty: ValType) -> &'static str {
    match ty {
        ValType::I32 => "i32",
        ValType::I64 => "i64",
        ValType::F32 => "f32",
        ValType::F64 => "f64",
        ValType::V128 => "v128",
        ValType::Ref(r) => match r.heap {
            HeapType::Abstract(AbstractHeap::Extern) => "externref",
            _ => "funcref",
        },
    }
}

fn tag_ctor<'gc>(
    vm: &mut Interp<'gc>,
    descriptor: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Tag requires 'new'"));
    }
    if !vm.is_object(descriptor)? {
        return Err(vm.type_error("WebAssembly.Tag descriptor must be an object"));
    }
    let params_val = vm.get_str(descriptor, "parameters")?;
    if !vm.is_object(params_val)? {
        return Err(vm.type_error("WebAssembly.Tag requires a 'parameters' array"));
    }
    let len_val = vm.get_str(params_val, "length")?;
    let len = to_offset(vm.to_number(len_val)?);
    let mut parameters = Vec::with_capacity(len);
    for i in 0..len {
        let Ok(idx) = u32::try_from(i) else {
            break;
        };
        let item = vm.read_index(params_val, idx)?;
        let name = vm.to_string(item)?;
        let Some(ty) = val_type_from_str(&name) else {
            return Err(vm.type_error(&format!("invalid Tag parameter type '{name}'")));
        };
        parameters.push(ty);
    }
    let identity = engine_store().new_tag();
    let id = insert_entry(Entry::Tag {
        identity,
        parameters,
    });
    let wrapper = wrap(vm, "tag", id, "Tag")?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

fn tag_type<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Tag")?;
    let Some(Some(parameters)) = instance_entry(id, |entry| match entry {
        Entry::Tag { parameters, .. } => Some(parameters.clone()),
        _ => None,
    }) else {
        return Err(host("tag entry is missing"));
    };
    let arr = vm.new_array()?;
    for ty in parameters {
        let name = vm.new_string(val_type_name(ty))?;
        vm.array_push_val(arr, name)?;
    }
    let out = vm.new_object()?;
    vm.create_data_str(out, "parameters", arr)?;
    Ok(out)
}

fn exception_ctor<'gc>(
    vm: &mut Interp<'gc>,
    tag_val: Val<'gc>,
    payload: Val<'gc>,
    _options: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WebAssembly.Exception requires 'new'"));
    }
    let Some(Wrapper::Tag(tag_id)) = wrapper_of(vm, tag_val)? else {
        return Err(vm.type_error("WebAssembly.Exception requires a WebAssembly.Tag"));
    };
    let Some(Some((tag_identity, parameters))) = instance_entry(tag_id, |entry| match entry {
        Entry::Tag {
            identity,
            parameters,
        } => Some((*identity, parameters.clone())),
        _ => None,
    }) else {
        return Err(host("tag entry is missing"));
    };
    let len = if vm.is_undefined(payload) {
        0
    } else if vm.is_object(payload)? {
        let len_val = vm.get_str(payload, "length")?;
        to_offset(vm.to_number(len_val)?)
    } else {
        return Err(vm.type_error("WebAssembly.Exception payload must be iterable"));
    };
    if len != parameters.len() {
        return Err(vm.type_error("WebAssembly.Exception payload length mismatch"));
    }
    let mut args = Vec::with_capacity(len);
    for (i, ty) in parameters.iter().enumerate() {
        let idx = u32::try_from(i).map_err(|_| host("exception arg overflow"))?;
        let item = vm.read_index(payload, idx)?;
        args.push(to_wasm_value(vm, *ty, item)?);
    }
    let id = insert_entry(Entry::Exception { tag_identity, args });
    let wrapper = wrap(vm, "exception", id, "Exception")?;
    adopt_new_target(vm, wrapper, new_target)?;
    Ok(wrapper)
}

fn exception_is<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    tag_val: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Exception")?;
    let Some(Wrapper::Tag(tag_id)) = wrapper_of(vm, tag_val)? else {
        return Err(vm.type_error("Exception.prototype.is requires a WebAssembly.Tag"));
    };
    let exn_tag = instance_entry(id, |entry| match entry {
        Entry::Exception { tag_identity, .. } => Some(*tag_identity),
        _ => None,
    })
    .flatten();
    let target_tag = instance_entry(tag_id, |entry| match entry {
        Entry::Tag { identity, .. } => Some(*identity),
        _ => None,
    })
    .flatten();
    Ok(Val::bool(exn_tag.is_some() && exn_tag == target_tag))
}

fn exception_get_arg<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    tag_val: Val<'gc>,
    index_val: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let id = receiver_id(vm, this, "Exception")?;
    let Some(Wrapper::Tag(tag_id)) = wrapper_of(vm, tag_val)? else {
        return Err(vm.type_error("Exception.prototype.getArg requires a WebAssembly.Tag"));
    };
    let Some(index_val) = index_val else {
        return Err(vm.type_error("Exception.prototype.getArg requires an index argument"));
    };
    let num = vm.to_number(index_val)?;
    if !num.is_finite() || num.fract() != 0.0 || num < 0.0 || num > f64::from(u32::MAX) {
        return Err(vm.range_error("Exception argument index out of range"));
    }
    let index = num as usize;
    let Some(Some((exn_tag, args))) = instance_entry(id, |entry| match entry {
        Entry::Exception {
            tag_identity, args, ..
        } => Some((*tag_identity, args.clone())),
        _ => None,
    }) else {
        return Err(host("exception entry is missing"));
    };
    let Some(Some(target_tag)) = instance_entry(tag_id, |entry| match entry {
        Entry::Tag { identity, .. } => Some(*identity),
        _ => None,
    }) else {
        return Err(host("tag entry is missing"));
    };
    if exn_tag != target_tag {
        return Err(vm.type_error("Exception tag does not match"));
    }
    let Some(arg) = args.get(index) else {
        return Err(vm.range_error("Exception argument index out of range"));
    };
    to_js_value(vm, *arg, 0)
}

fn exception_stack<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let _ = receiver_id(vm, this, "Exception")?;
    Ok(Val::undef())
}

// ---------------------------------------------------------------------------
// Calls (zero-copy, re-entrant JS <-> Wasm trampoline)
// ---------------------------------------------------------------------------

fn fail_to_host_abort<'gc>(vm: &mut Interp<'gc>, fail: Fail<'gc>) -> Result<HostAbort, Fail<'gc>> {
    let Fail::Throw(err) = fail else {
        return Err(fail);
    };
    if let Some(Wrapper::Exception(id)) = wrapper_of(vm, err)?
        && let Some(Some((tag, args))) = instance_entry(id, |entry| match entry {
            Entry::Exception {
                tag_identity, args, ..
            } => Some((*tag_identity, args.clone())),
            _ => None,
        })
    {
        return Ok(HostAbort::Exception { tag, args });
    }
    let ext_id = intern_externref(vm, err)?;
    let js_tag = arena(Arena::js_tag_identity);
    Ok(HostAbort::Exception {
        tag: js_tag,
        args: vec![WasmValue::ExternRef(Some(ext_id))],
    })
}

fn drive_wasm_call<'gc>(
    vm: &mut Interp<'gc>,
    instance_id: u64,
    store: &Store,
    mut step: CallStep,
) -> Result<Vec<WasmValue>, Fail<'gc>> {
    loop {
        match step {
            CallStep::Done(values) => return Ok(values),
            CallStep::Uncaught { tag, args, .. } => {
                let js_tag = arena(Arena::js_tag_identity);
                if tag == js_tag
                    && let Some(WasmValue::ExternRef(Some(ext_id))) = args.first()
                {
                    let original = lookup_externref(vm, *ext_id)?;
                    return Err(Fail::Throw(original));
                }
                let exn_id = insert_entry(Entry::Exception {
                    tag_identity: tag,
                    args,
                });
                let exn_val = wrap(vm, "exception", exn_id, "Exception")?;
                return Err(Fail::Throw(exn_val));
            }
            CallStep::HostCall {
                slot,
                args,
                results,
                session,
            } => {
                let callee = lookup_host_func(vm, slot)?;
                let mut js_args = Vec::with_capacity(args.len());
                for arg in args {
                    js_args.push(to_js_value(vm, arg, instance_id)?);
                }
                let outcome =
                    match vm.call_value(callee, Val::undef(), &js_args, super::CallMode::Call) {
                        Ok(ret) => {
                            let converted = if results.is_empty() {
                                Ok(Vec::new())
                            } else if results.len() == 1 {
                                to_wasm_value(vm, results[0], ret).map(|v| vec![v])
                            } else {
                                let mut out = Vec::with_capacity(results.len());
                                let mut err = None;
                                for (i, ty) in results.iter().enumerate() {
                                    let Ok(idx) = u32::try_from(i) else {
                                        break;
                                    };
                                    match vm
                                        .read_index(ret, idx)
                                        .and_then(|item| to_wasm_value(vm, *ty, item))
                                    {
                                        Ok(v) => out.push(v),
                                        Err(f) => {
                                            err = Some(f);
                                            break;
                                        }
                                    }
                                }
                                match err {
                                    Some(f) => Err(f),
                                    None => Ok(out),
                                }
                            };
                            match converted {
                                Ok(vals) => Ok(vals),
                                Err(fail) => Err(fail_to_host_abort(vm, fail)?),
                            }
                        }
                        Err(fail) => Err(fail_to_host_abort(vm, fail)?),
                    };
                step = match store.resume_call(session, &results, outcome) {
                    Ok(next) => next,
                    Err(error) => return Err(engine_fail(vm, &error)),
                };
            }
        }
    }
}

/// Invokes one exported function wrapper.
fn call_export<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cell) = callee.cell() else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    let Some(Wrapper::Func { instance, export }) = parse_wrapper(&text) else {
        return Err(vm.type_error("Illegal invocation"));
    };
    invoke_export(vm, instance, &export, args)
}

/// Invokes a store-wide function address wrapper.
fn call_address<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cell) = callee.cell() else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
    let Some(Wrapper::Address { instance, address }) = parse_wrapper(&text) else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let signature = address_signature(address);
    let mut wasm_args = Vec::with_capacity(args.len());
    match &signature {
        Some((params, _)) if params.len() == args.len() => {
            for (param, value) in params.iter().zip(args) {
                wasm_args.push(to_wasm_value(vm, *param, *value)?);
            }
        }
        _ => wasm_args = numbers_only(vm, args)?,
    }
    let Some(Some(target)) = instance_entry(instance, |entry| match entry {
        Entry::Instance(target, _) => Some(target.clone()),
        _ => None,
    })
    .or_else(|| {
        arena(|table| {
            table.entries.values().find_map(|entry| match entry {
                Entry::Instance(target, _) => Some(Some(target.clone())),
                _ => None,
            })
        })
    }) else {
        return Err(engine_fail(vm, &WasmError::Broken { detail: "instance" }));
    };
    let store = target.store();
    let step = match target.start_call_addr(address, &wasm_args) {
        Ok(step) => step,
        Err(error) => return Err(engine_fail(vm, &error)),
    };
    let results = drive_wasm_call(vm, instance, &store, step)?;
    match results.first() {
        Some(value) => to_js_value(vm, *value, instance),
        None => Ok(Val::undef()),
    }
}

/// The parameter types of an exported function.
fn export_signature(id: u64, export: &str) -> Option<(Vec<ValType>, Vec<ValType>)> {
    instance_entry(id, |entry| match entry {
        Entry::Instance(_, module) => module.exported_func_type(export),
        _ => None,
    })
    .flatten()
}

/// The signature of a store-wide function address, resolved through the
/// exported functions of every instance in the arena.
fn address_signature(address: u32) -> Option<(Vec<ValType>, Vec<ValType>)> {
    arena(|table| {
        for entry in table.entries.values() {
            let Entry::Instance(instance, module) = entry else {
                continue;
            };
            for export in module.export_entries() {
                if export.kind != ExportKind::Func {
                    continue;
                }
                if instance.shared_func(&export.name).ok() == Some(address) {
                    return module.exported_func_type(&export.name);
                }
            }
        }
        None
    })
}

fn invoke_export<'gc>(
    vm: &mut Interp<'gc>,
    instance: u64,
    export: &str,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some((params, results)) = export_signature(instance, export) else {
        return Err(vm.type_error("unknown WebAssembly export"));
    };
    if args.len() != params.len() {
        return Err(vm.type_error("wrong number of WebAssembly arguments"));
    }
    let mut wasm_args = Vec::with_capacity(params.len());
    for (param, value) in params.iter().zip(args) {
        wasm_args.push(to_wasm_value(vm, *param, *value)?);
    }
    // Clone the Rc-backed `Instance` handle and release the `ARENA` borrow
    // before invoking so JS host imports can re-enter Wasm safely.
    let Some(Some(target)) = instance_entry(instance, |entry| match entry {
        Entry::Instance(target, _) => Some(target.clone()),
        _ => None,
    }) else {
        return Err(engine_fail(vm, &WasmError::Broken { detail: "instance" }));
    };
    let store = target.store();
    let step = match target.start_call(export, &wasm_args) {
        Ok(step) => step,
        Err(error) => return Err(engine_fail(vm, &error)),
    };
    let values = drive_wasm_call(vm, instance, &store, step)?;
    if values.len() != results.len() {
        return Err(host("WebAssembly result arity mismatch"));
    }
    if values.len() > 1 {
        let array = vm.new_array()?;
        for value in values {
            let js = to_js_value(vm, value, instance)?;
            vm.array_push_val(array, js)?;
        }
        return Ok(array);
    }
    match values.first() {
        Some(value) => to_js_value(vm, *value, instance),
        None => Ok(Val::undef()),
    }
}

/// Best-effort numeric conversion, used for addresses whose type is unknown.
fn numbers_only<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Vec<WasmValue>, Fail<'gc>> {
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        let value = if vm.is_undefined(*arg) {
            WasmValue::I32(0)
        } else {
            WasmValue::I32(wrap_u32(vm.to_number(*arg)?))
        };
        values.push(value);
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// One unsigned LEB128 encoding.
    fn leb(mut value: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    /// A section header plus payload (WebAssembly Core §5.5).
    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(leb(payload.len() as u32));
        out.extend_from_slice(payload);
        out
    }

    /// A name as a length-prefixed UTF-8 string.
    fn name(text: &str) -> Vec<u8> {
        let mut out = leb(text.len() as u32);
        out.extend_from_slice(text.as_bytes());
        out
    }

    /// Magic, version, then sections in order.
    fn assemble(sections: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        for section in sections {
            out.extend_from_slice(section);
        }
        out
    }

    /// A decimal byte-list usable inside `new Uint8Array([...])`.
    fn literal(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// `(module (func (export "add") (param i32 i32) (result i32) local.get 0
    /// local.get 1 i32.add))`.
    fn add_module() -> Vec<u8> {
        let types = section(1, &[0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f]);
        let funcs = section(3, &[0x01, 0x00]);
        let mut exports = vec![0x01];
        exports.extend(name("add"));
        exports.extend([0x00, 0x00]);
        let body = [0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b];
        let mut code = vec![0x01];
        code.extend(leb(body.len() as u32));
        code.extend(body);
        assemble(&[types, funcs, section(7, &exports), section(10, &code)])
    }

    /// Memory, a mutable global, and accessors over both.
    fn memory_module() -> Vec<u8> {
        // Types: (i32)->i32, (i32,i32)->(), ()->i32, ()->().
        let types = section(
            1,
            &[
                0x04, 0x60, 0x01, 0x7f, 0x01, 0x7f, 0x60, 0x02, 0x7f, 0x7f, 0x00, 0x60, 0x00, 0x01,
                0x7f, 0x60, 0x00, 0x00,
            ],
        );
        let funcs = section(3, &[0x04, 0x00, 0x01, 0x02, 0x03]);
        // One memory, limits min 1 max 2.
        let memories = section(5, &[0x01, 0x01, 0x01, 0x02]);
        // One mutable i32 global, initial 7.
        let globals = section(6, &[0x01, 0x7f, 0x01, 0x41, 0x07, 0x0b]);
        let mut exports = vec![0x06];
        for (text, kind, index) in [
            ("mem", 0x02u8, 0x00u8),
            ("g", 0x03, 0x00),
            ("load", 0x00, 0x00),
            ("store", 0x00, 0x01),
            ("get", 0x00, 0x02),
            ("bump", 0x00, 0x03),
        ] {
            exports.extend(name(text));
            exports.push(kind);
            exports.push(index);
        }
        let bodies: [&[u8]; 4] = [
            &[0x00, 0x20, 0x00, 0x2d, 0x00, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0x3a, 0x00, 0x00, 0x0b],
            &[0x00, 0x23, 0x00, 0x0b],
            &[0x00, 0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00, 0x0b],
        ];
        let mut code = vec![0x04];
        for body in bodies {
            code.extend(leb(body.len() as u32));
            code.extend_from_slice(body);
        }
        assemble(&[
            types,
            funcs,
            memories,
            globals,
            section(7, &exports),
            section(10, &code),
        ])
    }

    /// A module importing and re-exporting memory from `env.memory`.
    fn memory_importer() -> Vec<u8> {
        let types = section(
            1,
            &[
                0x02, 0x60, 0x02, 0x7f, 0x7f, 0x00, 0x60, 0x01, 0x7f, 0x01, 0x7f,
            ],
        );
        let imports = {
            let mut payload = vec![0x01];
            payload.extend(name("env"));
            payload.extend(name("memory"));
            payload.extend([0x02, 0x01, 0x01, 0x02]);
            section(2, &payload)
        };
        let funcs = section(3, &[0x02, 0x00, 0x01]);
        let mut exports = vec![0x03];
        exports.extend(name("memory"));
        exports.extend([0x02, 0x00]);
        exports.extend(name("store"));
        exports.extend([0x00, 0x00]);
        exports.extend(name("load"));
        exports.extend([0x00, 0x01]);
        let bodies: [&[u8]; 2] = [
            &[0x00, 0x20, 0x00, 0x20, 0x01, 0x3a, 0x00, 0x00, 0x0b],
            &[0x00, 0x20, 0x00, 0x2d, 0x00, 0x00, 0x0b],
        ];
        let mut code = vec![0x02];
        for body in bodies {
            code.extend(leb(body.len() as u32));
            code.extend_from_slice(body);
        }
        assemble(&[
            types,
            imports,
            funcs,
            section(7, &exports),
            section(10, &code),
        ])
    }

    /// A module importing `env.f: (i32, i32) -> i32` and exporting `call`.
    fn function_caller() -> Vec<u8> {
        let types = section(
            1,
            &[
                0x02, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, 0x60, 0x00, 0x01, 0x7f,
            ],
        );
        let imports = {
            let mut payload = vec![0x01];
            payload.extend(name("env"));
            payload.extend(name("f"));
            payload.extend([0x00, 0x00]);
            section(2, &payload)
        };
        let funcs = section(3, &[0x01, 0x01]);
        let mut exports = vec![0x01];
        exports.extend(name("call"));
        exports.extend([0x00, 0x01]);
        let body = [0x00, 0x41, 0x02, 0x41, 0x03, 0x10, 0x00, 0x0b];
        let mut code = vec![0x01];
        code.extend(leb(body.len() as u32));
        code.extend(body);
        assemble(&[
            types,
            imports,
            funcs,
            section(7, &exports),
            section(10, &code),
        ])
    }

    /// A module exporting `double: (f64) -> f64` and `inc64: (i64) -> i64`.
    fn numeric_module() -> Vec<u8> {
        let types = section(
            1,
            &[
                0x02, 0x60, 0x01, 0x7c, 0x01, 0x7c, 0x60, 0x01, 0x7e, 0x01, 0x7e,
            ],
        );
        let funcs = section(3, &[0x02, 0x00, 0x01]);
        let mut exports = vec![0x02];
        exports.extend(name("double"));
        exports.extend([0x00, 0x00]);
        exports.extend(name("inc64"));
        exports.extend([0x00, 0x01]);
        let bodies: [&[u8]; 2] = [
            &[
                0x00, 0x20, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0xa2, 0x0b,
            ],
            &[0x00, 0x20, 0x00, 0x42, 0x01, 0x7c, 0x0b],
        ];
        let mut code = vec![0x02];
        for body in bodies {
            code.extend(leb(body.len() as u32));
            code.extend_from_slice(body);
        }
        assemble(&[types, funcs, section(7, &exports), section(10, &code)])
    }

    /// A module importing the function `env.f` as its only import.
    fn function_importer() -> Vec<u8> {
        let types = section(1, &[0x01, 0x60, 0x00, 0x00]);
        let imports = {
            let mut payload = vec![0x01];
            payload.extend(name("env"));
            payload.extend(name("f"));
            payload.extend([0x00, 0x00]);
            section(2, &payload)
        };
        assemble(&[types, imports])
    }

    #[test]
    fn validate_and_compile_accept_a_well_formed_module() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&add_module());
        let value = eval(
            &mut realm,
            &format!(
                "WebAssembly.validate(new Uint8Array([{bytes}])) + ',' +
                 WebAssembly.validate(new Uint8Array([1,2,3]))"
            ),
        )?;
        assert_eq!(value, "true,false");

        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 module instanceof WebAssembly.Module"
            ),
        )?;
        assert_eq!(value, "true");

        let value = eval(
            &mut realm,
            "var descriptors = WebAssembly.Module.exports(module);
             descriptors.length + ':' + descriptors[0].name + ':' + descriptors[0].kind",
        )?;
        assert_eq!(value, "1:add:function");
        Ok(())
    }

    #[test]
    fn a_memory_larger_than_its_address_space_is_a_range_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "[{initial: 65537}, {initial: 0, maximum: 65537},
              {initial: 1, maximum: 65537, shared: true}].map(function (descriptor) {
                 try { new WebAssembly.Memory(descriptor); return 'created'; }
                 catch (error) { return error.name; }
             }).join() + ',' + new WebAssembly.Memory({initial: 0, maximum: 65536}).buffer.byteLength",
        )?;
        assert_eq!(value, "RangeError,RangeError,RangeError,0");
        Ok(())
    }

    #[test]
    fn exported_function_runs_with_numeric_conversions() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&add_module());
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var instance = new WebAssembly.Instance(module);
                 instance.exports.add(2, 40) + ',' + instance.exports.add(-1, 0) + ',' +
                   instance.exports.add(4294967297, 1)"
            ),
        )?;
        assert_eq!(value, "42,-1,2");
        Ok(())
    }

    #[test]
    fn exported_functions_link_into_later_instances() -> Result<(), VmError> {
        let mut realm = realm()?;
        let provider = literal(&add_module());
        let consumer = literal(&function_caller());
        let value = eval(
            &mut realm,
            &format!(
                "var provider = new WebAssembly.Instance(
                   new WebAssembly.Module(new Uint8Array([{provider}])));
                 var consumer = new WebAssembly.Instance(
                   new WebAssembly.Module(new Uint8Array([{consumer}])),
                   {{env: {{f: provider.exports.add}}}});
                 consumer.exports.call()"
            ),
        )?;
        assert_eq!(value, "5");
        Ok(())
    }

    #[test]
    fn float_and_i64_values_round_trip_through_bigint() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&numeric_module());
        let value = eval(
            &mut realm,
            &format!(
                "var instance = new WebAssembly.Instance(
                   new WebAssembly.Module(new Uint8Array([{bytes}])));
                 var float = instance.exports.double(1.5);
                 var wide = instance.exports.inc64(41n);
                 float + ',' + wide + ',' + (typeof wide)"
            ),
        )?;
        assert_eq!(value, "3,42,bigint");
        Ok(())
    }

    #[test]
    fn memory_buffer_global_and_grow_cross_the_call_boundary() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&memory_module());
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var instance = new WebAssembly.Instance(module);
                 var memory = instance.exports.mem;
                 var view = new Uint8Array(memory.buffer);
                 view[3] = 42;
                 var loaded = instance.exports.load(3);
                 instance.exports.store(5, 9);
                 var stored = new Uint8Array(memory.buffer)[5];
                 var initial = instance.exports.get();
                 instance.exports.bump();
                 var bumped = instance.exports.g.value;
                 instance.exports.g.value = 20;
                 var written = instance.exports.get();
                 [loaded, stored, initial, bumped, written].join(',')"
            ),
        )?;
        assert_eq!(value, "42,9,7,8,20");

        let value = eval(
            &mut realm,
            "var before = memory.buffer.byteLength;
             var previous = memory.grow(1);
             [previous, before, memory.buffer.byteLength].join(',')",
        )?;
        assert_eq!(value, "1,65536,131072");

        let value = eval(&mut realm, "instance.exports.load(3)")?;
        assert_eq!(value, "42");
        Ok(())
    }

    #[test]
    fn imported_memory_keeps_js_identity_and_contents() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&memory_importer());
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var memory = new WebAssembly.Memory({{initial: 1, maximum: 2}});
                 var instance = new WebAssembly.Instance(module, {{env: {{memory: memory}}}});
                 instance.exports.memory === memory"
            ),
        )?;
        assert_eq!(value, "true");

        let value = eval(
            &mut realm,
            "new Uint8Array(memory.buffer)[0] = 11;
             instance.exports.store(1, 12);
             [instance.exports.load(0), new Uint8Array(memory.buffer)[1]].join(',')",
        )?;
        assert_eq!(value, "11,12");
        Ok(())
    }

    #[test]
    fn table_reports_length_and_round_trips_an_exported_function() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&add_module());
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var instance = new WebAssembly.Instance(module);
                 var table = new WebAssembly.Table({{element: 'anyfunc', initial: 2, maximum: 4}});
                 var empty = table.get(0) === null;
                 table.set(0, instance.exports.add);
                 var same = table.get(0) === instance.exports.add;
                 var previous = table.grow(1);
                 var length = table.length;
                 [empty, same, previous, length, table.get(0)(1, 2)].join(',')"
            ),
        )?;
        assert_eq!(value, "true,true,2,3,3");
        Ok(())
    }

    #[test]
    fn compile_and_instantiate_resolve_promises() -> Result<(), VmError> {
        let mut realm = realm()?;
        let bytes = literal(&add_module());
        eval(
            &mut realm,
            &format!(
                "var compiled = null, instantiated = null, shaped = false;
                 WebAssembly.compile(new Uint8Array([{bytes}])).then(function(m) {{
                   compiled = m instanceof WebAssembly.Module;
                   return WebAssembly.instantiate(m, {{}});
                 }}).then(function(instance) {{
                   shaped = instance instanceof WebAssembly.Instance;
                   instantiated = instance.exports.add(1, 1);
                 }});"
            ),
        )?;
        let value = eval(&mut realm, "[compiled, instantiated, shaped].join(',')")?;
        assert_eq!(value, "true,2,true");

        eval(
            &mut realm,
            &format!(
                "var direct = 0;
                 WebAssembly.instantiate(new Uint8Array([{bytes}])).then(function(pair) {{
                   direct = pair.instance.exports.add(20, 22) +
                     (pair.module instanceof WebAssembly.Module ? 0 : 1000) +
                     (pair.instance instanceof WebAssembly.Instance ? 0 : 1000);
                 }});"
            ),
        )?;
        let value = eval(&mut realm, "direct")?;
        assert_eq!(value, "42");
        Ok(())
    }

    #[test]
    fn malformed_and_unlinkable_modules_raise_the_webassembly_error_classes() -> Result<(), VmError>
    {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var name = '';
             try { new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 9, 9])); }
             catch (error) {
               name = error.name + ':' + (error instanceof WebAssembly.CompileError) + ':' +
                 (error instanceof Error);
             }
             name",
        )?;
        assert_eq!(value, "CompileError:true:true");

        let bytes = literal(&function_importer());
        // WebAssembly JS API §2.3.2 splits the two failures: a missing namespace
        // is a TypeError, while a missing field inside a present namespace is a
        // LinkError.
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var missingNamespace = '';
                 try {{ new WebAssembly.Instance(module, {{}}); }}
                 catch (error) {{
                   missingNamespace = error.name + ':' +
                     (error instanceof WebAssembly.LinkError);
                 }}
                 var missingField = '';
                 try {{ new WebAssembly.Instance(module, {{env: {{}}}}); }}
                 catch (error) {{
                   missingField = error.name + ':' +
                     (error instanceof WebAssembly.LinkError);
                 }}
                 [missingNamespace, missingField].join(',')"
            ),
        )?;
        assert_eq!(value, "TypeError:false,LinkError:true");
        Ok(())
    }

    #[test]
    fn custom_sections_are_returned_as_array_buffers() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut payload = name("meta");
        payload.extend([1, 2, 3]);
        let module_bytes = assemble(&[section(0, &payload)]);
        let bytes = literal(&module_bytes);
        let value = eval(
            &mut realm,
            &format!(
                "var module = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var sections = WebAssembly.Module.customSections(module, 'meta');
                 var other = WebAssembly.Module.customSections(module, 'other').length;
                 sections.length + ':' + new Uint8Array(sections[0]).join('') + ':' + other"
            ),
        )?;
        assert_eq!(value, "1:123:0");
        Ok(())
    }

    #[test]
    fn constructors_reject_missing_new_and_unsupported_shapes() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var calls = [];
             for (var fn of [WebAssembly.Memory, WebAssembly.Table, WebAssembly.Global,
                             WebAssembly.Instance]) {
               try { fn({initial: 1, element: 'anyfunc', value: 'i32'}); }
               catch (error) { calls.push(error instanceof TypeError); }
             }
             calls.join(',')",
        )?;
        assert_eq!(value, "true,true,true,true");

        let value = eval(
            &mut realm,
            "var missingMax = false;
             try { new WebAssembly.Memory({initial: 1, shared: true}); }
             catch (error) { missingMax = error instanceof TypeError; }
             var mem = new WebAssembly.Memory({initial: 1, shared: true, maximum: 2});
             var sab = mem.buffer;
             var isSab = sab instanceof SharedArrayBuffer;
             var view = new Uint8Array(sab);
             view[0] = 77;
             var prev = mem.grow(1);
             missingMax + ',' + isSab + ',' + prev + ',' + (mem.buffer === sab) + ',' + sab.byteLength + ',' + view[0]",
        )?;
        assert_eq!(value, "true,true,1,false,65536,77");
        Ok(())
    }

    #[test]
    fn js_function_imports_and_reentrant_calls() -> Result<(), VmError> {
        // (module
        //   (import "env" "cb" (func $cb (param i32) (result i32)))
        //   (func (export "inner") (param i32) (result i32) local.get 0 i32.const 2 i32.mul)
        //   (func (export "entry") (param i32) (result i32) local.get 0 call $cb i32.const 1 i32.add))
        let types = section(
            1,
            &[
                0x01, // 1 shared type: (i32)->i32
                0x60, 0x01, 0x7f, 0x01, 0x7f,
            ],
        );
        let mut imports = vec![0x01];
        imports.extend(name("env"));
        imports.extend(name("cb"));
        imports.extend([0x00, 0x00]); // func, type 0
        let funcs = section(3, &[0x02, 0x00, 0x00]);
        let mut exports = vec![0x02];
        exports.extend(name("inner"));
        exports.extend([0x00, 0x01]);
        exports.extend(name("entry"));
        exports.extend([0x00, 0x02]);
        let inner_body = [0x00, 0x20, 0x00, 0x41, 0x02, 0x6c, 0x0b];
        let entry_body = [0x00, 0x20, 0x00, 0x10, 0x00, 0x41, 0x01, 0x6a, 0x0b];
        let mut code = vec![0x02];
        code.extend(leb(inner_body.len() as u32));
        code.extend(inner_body);
        code.extend(leb(entry_body.len() as u32));
        code.extend(entry_body);
        let bytes = literal(&assemble(&[
            types,
            section(2, &imports),
            funcs,
            section(7, &exports),
            section(10, &code),
        ]));

        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var mod = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var inst;
                 var depth = 0;
                 inst = new WebAssembly.Instance(mod, {{
                   env: {{
                     cb: function(n) {{
                       if (n > 0 && depth < 1) {{
                         depth++;
                         return inst.exports.entry(n - 1) + inst.exports.inner(n);
                       }}
                       return 5;
                     }}
                   }}
                 }});
                 inst.exports.entry(7) + ',' + depth"
            ),
        )?;
        // entry(7) -> cb(7) [depth=1] -> entry(6) + inner(7) = (cb(6)=5)+1 + 14 = 20 -> +1 = 21
        assert_eq!(value, "21,1");
        Ok(())
    }

    #[test]
    fn zero_copy_shared_backing_store_cost_is_independent_of_memory_size() -> Result<(), VmError> {
        // (module
        //   (import "env" "mem" (memory 1))
        //   (func (export "read_byte") (param i32) (result i32) local.get 0 i32.load8_u 0 0)
        //   (func (export "grow_one") (result i32) i32.const 1 memory.grow 0))
        let types = section(
            1,
            &[0x02, 0x60, 0x01, 0x7f, 0x01, 0x7f, 0x60, 0x00, 0x01, 0x7f],
        );
        let mut imports = vec![0x01];
        imports.extend(name("env"));
        imports.extend(name("mem"));
        imports.extend([0x02, 0x00, 0x01]); // memory, min=1, no max
        let funcs = section(3, &[0x02, 0x00, 0x01]);
        let mut exports = vec![0x02];
        exports.extend(name("read_byte"));
        exports.extend([0x00, 0x00]);
        exports.extend(name("grow_one"));
        exports.extend([0x00, 0x01]);
        let read_body = [0x00, 0x20, 0x00, 0x2d, 0x00, 0x00, 0x0b];
        let grow_body = [0x00, 0x41, 0x01, 0x40, 0x00, 0x0b];
        let mut code = vec![0x02];
        code.extend(leb(read_body.len() as u32));
        code.extend(read_body);
        code.extend(leb(grow_body.len() as u32));
        code.extend(grow_body);
        let bytes = literal(&assemble(&[
            types,
            section(2, &imports),
            funcs,
            section(7, &exports),
            section(10, &code),
        ]));

        let mut realm = realm()?;
        let setup = eval(
            &mut realm,
            &format!(
                "var mod = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var smallMem = new WebAssembly.Memory({{initial: 1}});
                 var smallInst = new WebAssembly.Instance(mod, {{ env: {{ mem: smallMem }} }});
                 new Uint8Array(smallMem.buffer)[100] = 42;
                 var bigMem = new WebAssembly.Memory({{initial: 1024}});
                 var bigInst = new WebAssembly.Instance(mod, {{ env: {{ mem: bigMem }} }});
                 new Uint8Array(bigMem.buffer)[100] = 99;
                 smallInst.exports.read_byte(100) + ',' + bigInst.exports.read_byte(100)"
            ),
        )?;
        assert_eq!(setup, "42,99");

        // Measure 200 calls against 64 KiB vs 64 MiB (1024x larger).
        let t_small = std::time::Instant::now();
        eval(
            &mut realm,
            "var s = 0; for (var i = 0; i < 200; i++) { s += smallInst.exports.read_byte(100); } s",
        )?;
        let small_us = t_small.elapsed().as_micros().max(1);

        let t_big = std::time::Instant::now();
        eval(
            &mut realm,
            "var b = 0; for (var i = 0; i < 200; i++) { b += bigInst.exports.read_byte(100); } b",
        )?;
        let big_us = t_big.elapsed().as_micros().max(1);

        // Copying 64 MiB * 200 = 12.8 GiB would be >1000x slower; zero-copy is O(1).
        assert!(
            big_us <= small_us.max(5_000) * 10,
            "call cost grew with memory size: small={small_us}us big={big_us}us"
        );

        // Wasm-initiated memory.grow automatically detaches old non-shared ArrayBuffer.
        let grown = eval(
            &mut realm,
            "var oldBuf = smallMem.buffer;
             var prev = smallInst.exports.grow_one();
             var newBuf = smallMem.buffer;
             prev + ',' + oldBuf.detached + ',' + oldBuf.byteLength + ',' + (newBuf !== oldBuf) + ',' + newBuf.byteLength + ',' + new Uint8Array(newBuf)[100]",
        )?;
        assert_eq!(grown, "1,true,0,true,131072,42");
        Ok(())
    }

    #[test]
    fn tags_exceptions_and_jstag_cross_js_wasm_boundary() -> Result<(), VmError> {
        // Types: 0=(i32)->(), 1=()->(), 2=(externref)->(), 3=()->(externref)
        let types = section(
            1,
            &[
                0x04, // 4 types
                0x60, 0x01, 0x7f, 0x00, // 0: (i32) -> ()
                0x60, 0x00, 0x00, // 1: () -> ()
                0x60, 0x01, 0x6f, 0x00, // 2: (externref) -> ()
                0x60, 0x00, 0x01, 0x6f, // 3: () -> (externref)
            ],
        );
        let mut imports = vec![0x03];
        // import 0: func env.boom () -> ()
        imports.extend(name("env"));
        imports.extend(name("boom"));
        imports.extend([0x00, 0x01]);
        // import 1: tag env.t (i32) -> ()
        imports.extend(name("env"));
        imports.extend(name("t"));
        imports.extend([0x04, 0x00, 0x00]); // kind=tag, attr=0, type=0
        // import 2: tag env.jt (externref) -> ()
        imports.extend(name("env"));
        imports.extend(name("jt"));
        imports.extend([0x04, 0x00, 0x02]); // kind=tag, attr=0, type=2
        let funcs = section(3, &[0x02, 0x00, 0x03]);
        let mut exports = vec![0x03];
        exports.extend(name("t"));
        exports.extend([0x04, 0x00]); // tag 0
        exports.extend(name("throw_wasm"));
        exports.extend([0x00, 0x01]); // func 1
        exports.extend(name("catch_js"));
        exports.extend([0x00, 0x02]); // func 2
        // throw_wasm(v): local.get 0; throw 0
        let throw_body = [0x00, 0x20, 0x00, 0x08, 0x00, 0x0b];
        // catch_js() -> externref:
        //   block (result externref)
        //     try_table (result externref) (catch 1 0)
        //       call 0
        //       unreachable
        //     end
        //   end
        let catch_body = [
            0x00, 0x02, 0x6f, 0x1f, 0x6f, 0x01, 0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x0b, 0x0b,
            0x0b,
        ];
        let mut code = vec![0x02];
        code.extend(leb(throw_body.len() as u32));
        code.extend(throw_body);
        code.extend(leb(catch_body.len() as u32));
        code.extend(catch_body);
        let bytes = literal(&assemble(&[
            types,
            section(2, &imports),
            funcs,
            section(7, &exports),
            section(10, &code),
        ]));

        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var tag = new WebAssembly.Tag({{ parameters: ['i32'] }});
                 var other = new WebAssembly.Tag({{ parameters: ['i32'] }});
                 var direct = new WebAssembly.Exception(tag, [42]);
                 var sentinel = {{ msg: 'boom-js' }};
                 var mod = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 var inst = new WebAssembly.Instance(mod, {{
                   env: {{
                     t: tag,
                     jt: WebAssembly.JSTag,
                     boom: function() {{ throw sentinel; }}
                   }}
                 }});
                 var caughtWasm = null;
                 try {{ inst.exports.throw_wasm(99); }} catch (e) {{ caughtWasm = e; }}
                 var caughtJs = inst.exports.catch_js();
                 var wrongTagErr = false;
                 try {{ direct.getArg(other, 0); }} catch (e) {{ wrongTagErr = e instanceof TypeError; }}
                 [
                   tag.type().parameters.join(','),
                   direct.is(tag),
                   direct.is(other),
                   direct.getArg(tag, 0),
                   wrongTagErr,
                   inst.exports.t === tag,
                   caughtWasm instanceof WebAssembly.Exception,
                   caughtWasm.is(tag),
                   caughtWasm.getArg(tag, 0),
                   caughtJs === sentinel
                 ].join(',')"
            ),
        )?;
        assert_eq!(value, "i32,true,false,42,true,true,true,true,99,true");
        Ok(())
    }

    #[test]
    fn compile_and_instantiate_streaming_validate_mime_and_response() -> Result<(), VmError> {
        let bytes = literal(&add_module());
        let mut realm = realm()?;
        realm.install_dom(Box::new(
            crate::exec::dom_traversal_test_host::TraversalDom::new(),
        ))?;
        let value = eval(
            &mut realm,
            &format!(
                "var raw = new Uint8Array([{bytes}]);
                 var okRes = '';
                 var instRes = '';
                 var badMime = '';
                 var badStatus = '';
                 WebAssembly.compileStreaming(new Response(raw, {{
                   status: 200,
                   headers: {{ 'content-type': 'application/wasm' }}
                 }})).then(function(m) {{ okRes = m instanceof WebAssembly.Module; }});
                 WebAssembly.instantiateStreaming(Promise.resolve(new Response(raw, {{
                   status: 200,
                   headers: {{ 'Content-Type': 'application/wasm; charset=utf-8' }}
                 }})), {{}}).then(function(r) {{
                   instRes = (r.module instanceof WebAssembly.Module) + ':' + r.instance.exports.add(20, 22);
                 }});
                 WebAssembly.compileStreaming(new Response(raw, {{
                   status: 200,
                   headers: {{ 'content-type': 'text/plain' }}
                 }})).catch(function(e) {{ badMime = e instanceof TypeError; }});
                 WebAssembly.compileStreaming(new Response(raw, {{
                   status: 404,
                   headers: {{ 'content-type': 'application/wasm' }}
                 }})).catch(function(e) {{ badStatus = e instanceof TypeError; }});
                 'scheduled'"
            ),
        )?;
        assert_eq!(value, "scheduled");
        let summary = eval(&mut realm, "[okRes, instRes, badMime, badStatus].join('|')")?;
        assert_eq!(summary, "true|true:42|true|true");
        Ok(())
    }

    #[test]
    fn emscripten_and_wasm_bindgen_style_samples_run_cleanly() -> Result<(), VmError> {
        // Shared linear memory + host logger reading UTF-8 via TextDecoder +
        // externref object passthrough + re-entrant malloc call.
        // Types: 0=(i32,i32)->(), 1=(i32)->i32, 2=(externref)->externref, 3=(i32,i32)->i32
        let types = section(
            1,
            &[
                0x04, 0x60, 0x02, 0x7f, 0x7f, 0x00, 0x60, 0x01, 0x7f, 0x01, 0x7f, 0x60, 0x01, 0x6f,
                0x01, 0x6f, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
            ],
        );
        let mut imports = vec![0x02];
        imports.extend(name("env"));
        imports.extend(name("memory"));
        imports.extend([0x02, 0x00, 0x01]);
        imports.extend(name("wbg"));
        imports.extend(name("log"));
        imports.extend([0x00, 0x00]); // func type 0: (i32, i32) -> ()
        let funcs = section(3, &[0x03, 0x01, 0x02, 0x03]);
        let mut exports = vec![0x03];
        exports.extend(name("malloc"));
        exports.extend([0x00, 0x01]);
        exports.extend(name("echo_obj"));
        exports.extend([0x00, 0x02]);
        exports.extend(name("hello"));
        exports.extend([0x00, 0x03]);
        // malloc(n) = n + 16
        let malloc_body = [0x00, 0x20, 0x00, 0x41, 0x10, 0x6a, 0x0b];
        // echo_obj(x) = x
        let echo_body = [0x00, 0x20, 0x00, 0x0b];
        // hello(ptr, len): call log(ptr, len); return len
        let hello_body = [0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x00, 0x20, 0x01, 0x0b];
        let mut code = vec![0x03];
        code.extend(leb(malloc_body.len() as u32));
        code.extend(malloc_body);
        code.extend(leb(echo_body.len() as u32));
        code.extend(echo_body);
        code.extend(leb(hello_body.len() as u32));
        code.extend(hello_body);
        let bytes = literal(&assemble(&[
            types,
            section(2, &imports),
            funcs,
            section(7, &exports),
            section(10, &code),
        ]));

        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var mem = new WebAssembly.Memory({{ initial: 1 }});
                 var logged = '';
                 var allocated = 0;
                 var inst;
                 var mod = new WebAssembly.Module(new Uint8Array([{bytes}]));
                 inst = new WebAssembly.Instance(mod, {{
                   env: {{ memory: mem }},
                   wbg: {{
                     log: function(ptr, len) {{
                       var slice = new Uint8Array(mem.buffer, ptr, len);
                       logged = new TextDecoder().decode(slice);
                       allocated = inst.exports.malloc(len);
                     }}
                   }}
                 }});
                 var msg = new TextEncoder().encode('hello aux wasm');
                 new Uint8Array(mem.buffer).set(msg, 32);
                 var n = inst.exports.hello(32, msg.length);
                 var token = {{ id: 7 }};
                 logged + '|' + n + '|' + allocated + '|' + (inst.exports.echo_obj(token) === token)"
            ),
        )?;
        assert_eq!(value, "hello aux wasm|14|30|true");
        Ok(())
    }

    #[test]
    fn collectable_wasm_modules_release_arena_entries() -> Result<(), VmError> {
        let bytes = literal(&add_module());
        let mut realm = realm()?;
        let before = super::arena(|table| {
            table
                .entries
                .values()
                .filter(|e| matches!(e, super::Entry::Module(..)))
                .count()
        });
        eval(
            &mut realm,
            &format!("var __m = new WebAssembly.Module(new Uint8Array([{bytes}]));"),
        )?;
        let during = super::arena(|table| {
            table
                .entries
                .values()
                .filter(|e| matches!(e, super::Entry::Module(..)))
                .count()
        });
        assert_eq!(during, before + 1);
        eval(&mut realm, "__m = null;")?;
        realm.collect_major()?;
        realm.collect_major()?;
        let after = super::arena(|table| {
            table
                .entries
                .values()
                .filter(|e| matches!(e, super::Entry::Module(..)))
                .count()
        });
        assert_eq!(
            after, before,
            "unreachable Module must be collected from Arena"
        );
        Ok(())
    }
}
