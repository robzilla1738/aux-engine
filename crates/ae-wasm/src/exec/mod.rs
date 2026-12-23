//! Numeric interpreter.
//!
//! Spec: WebAssembly 3.0 §4 (Execution) and §4.6.5 (Memory Instructions).
//! Operand and control stacks are per call. `memory.grow` failure pushes -1.
//! Signed integer division of `MIN` by -1 traps; the corresponding remainder
//! is 0. Floating-point division by zero yields an IEEE infinity and does not
//! trap. `sqrt` of a negative number is a NaN and does not trap. Load and
//! store addresses are added to their static offsets without wrapping, and
//! every byte of the access must fall inside the selected memory. `memory.fill`,
//! `memory.copy`, and `memory.init` use the same non-wrapping unsigned range
//! arithmetic, and an out-of-range access traps before a write. A copy within
//! one memory uses the overlapping-copy direction rules; a copy between distinct
//! memories cannot overlap. `memory.init` copies from a data segment into the
//! selected memory and does not allocate another buffer. Active data segments
//! use that same `u64` bound, copy into the existing memory, and do not grow it. After that copy,
//! the active segment is dropped. Passive segments are not copied at
//! instantiation. A segment that does not fit traps before it writes.
//! `data.drop` empties one segment and does not write memory. Dropping a
//! segment that is already empty succeeds.
//! `call_indirect` indexes the selected funcref table and traps when the slot is
//! missing, empty, or a different numeric type. `return_call` and
//! `return_call_indirect` replace the current frame. Instructions after the
//! tail call do not run. `call_ref` and `return_call_ref` call the funcref on
//! the stack. A null traps. A signature mismatch traps. Instructions after
//! `return_call_ref` do not run. Neither instruction reads a table slot.
//! `table.get` pushes the reference in one slot. A null
//! slot pushes null and does not trap. `table.set` writes that table's reference
//! into one slot. An index outside the table traps and does not write or grow the
//! table. A negative `i32` index is out of bounds. `ref.null` pushes null.
//! `ref.func` pushes a function index. `ref.is_null` pushes 1 for a null funcref or a null exnref.
//! `ref.as_non_null` pushes the same reference. A null traps and pushes nothing.
//! `br_on_null` branches when that reference is null and keeps the values under
//! it. A non-null reference stays on the stack and the following instruction runs.
//! `br_on_non_null` does the opposite: a non-null reference of the same heap is
//! the label's last branch value, and a null falls through. A funcref does not
//! satisfy an exnref operand. Typed `select` may choose a
//! funcref or an exnref. Untyped `select` rejects one. A funcref local starts null.
//! A nullable exnref local starts null. A non-null funcref local and a non-null
//! exnref local are rejected. A nullable funcref global is
//! `ref.null` or `ref.func`. A non-null funcref global is `ref.func` or an
//! earlier immutable non-null funcref. `ref.null` does not initialize it.
//! A nullable exnref global is `ref.null exn` or an earlier immutable nullable
//! exnref. A non-null exnref global stays rejected.
//! A nullable funcref parameter and result are allowed. A non-null funcref parameter and
//! result are allowed. A null does not satisfy a non-null parameter.
//! `table.size` returns that
//! table's length and does not grow it or write a slot. `table.grow` appends
//! slots of that table's element type and returns the old length. A negative delta, an overflow, a
//! new length above the table maximum, or a failed reservation returns
//! `-1` and writes nothing. An imported table starts as the host slots, and
//! that maximum is the host's. `table.fill` writes a range of that element type and
//! does not grow the table. `table.init` copies
//! element items into a table of the same element type and does not grow
//! it. Both ranges are checked with `u64` addition before any write. `n == 0`
//! at either end writes nothing and succeeds. `n == 0` past either end traps
//! with `OutOfBoundsTable` and writes nothing. Passive element prefix `0x01`
//! is stored and copied only by `table.init`. An active segment is dropped
//! after its instantiation copy. The start function runs once after element
//! and data initialization. A trap during that call fails instantiation.
//! `elem.drop` empties one segment and does not
//! write the table. A later `table.init` of a non-zero length traps and the
//! slots already written stay. Dropping a segment that is already empty
//! succeeds. `table.copy` copies slots within or between tables, including an
//! overlapping range, and does not grow it. Both of its ranges are checked
//! with `u64` addition before any write. `n == 0` at either end writes
//! nothing and succeeds. `n == 0` past either end traps and writes nothing.
//! An overlapping copy moves backward when the destination is above the
//! source, and forward otherwise. An empty slot stays empty. f32 and
//! f64 loads and stores copy IEEE-754 bits in little-endian order and do not
//! canonicalize NaN. Non-trapping conversions and reinterpret are implemented.
//! Reinterpret copies bits and does not canonicalize a NaN. Non-saturating
//! truncating float-to-int conversions trap when the truncated value is NaN,
//! infinite, or out of range. Saturating truncations do not trap.

use crate::error::{Error, Trap};
use crate::module::{
    ConstOp, DataMode, ElemItem, ElemKind, ElemMode, ElemOffset, ExportKind, FuncKind, GlobalInit,
    ImportKind, Module, Table, to_index,
};
use crate::op::{
    Bin, Cmp, Cvt, FloatBin, FloatCmp, FloatUn, FloatWidth, MemOp, Op, SimdBinary, SimdCmp,
    SimdConvert, SimdMemOp, SimdOp, SimdShape, SimdShift, SimdUnary, Un, Width,
};
use crate::types::{
    AbstractHeap, Composite, DefType, FuncType, HeapType, MAX_I32_PAGES, MemType, RefType, ValType,
    null_heap_class,
};
use crate::validate::{Body, Catch, LocalGroup};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};

mod api;
mod dispatch;
mod memory;
mod numeric;
mod simd;
mod tables;

use self::dispatch::*;
use self::memory::*;
use self::numeric::*;
use self::tables::*;

const F32_SIGN: u32 = 0x8000_0000;

const F64_SIGN: u64 = 0x8000_0000_0000_0000;

/// Runtime value. Floats are IEEE-754 bit patterns, not canonicalized.
///
/// A funcref is not a numeric operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    /// i32 bit pattern.
    I32(u32),
    /// i64 bit pattern.
    I64(u64),
    /// f32 bit pattern.
    F32(u32),
    /// f64 bit pattern.
    F64(u64),
    /// v128 bits in little-endian byte order.
    V128([u8; 16]),
    /// Null is `None`. `Some` is a function instance address in this store.
    FuncRef(Option<u32>),
    /// Null is `None`. `Some` is an index in this instance's exception store.
    ExnRef(Option<u32>),
    /// Null is `None`. `Some` is an index in this store's continuation arena.
    ContRef(Option<u32>),
    /// Opaque host identity. The embedder owns the referent and its lifetime.
    /// The guest can carry the identity or test for null, but cannot create one.
    ExternRef(Option<u64>),
    /// Null in an internal or bottom reference hierarchy. The heap preserves
    /// whether this null originated as `any`, `none`, `nofunc`, and so forth.
    NullRef(crate::types::AbstractHeap),
    /// Non-null unboxed 31-bit integer reference, the low bits in the `i31`
    /// hierarchy. Null `i31` values are `NullRef` like other internal nulls.
    I31Ref(u32),
    /// Non-null struct reference: index into the store-wide object arena.
    StructRef(u32),
    /// Non-null array reference: index into the store-wide array arena.
    ArrayRef(u32),
}

/// Host function invoked for one imported function. It cannot re-enter the instance.
pub(crate) type HostFunc = Box<dyn FnMut(&[Value]) -> Result<Vec<Value>, Trap>>;

/// Shared storage for one linked WebAssembly global.
///
/// The value inside the cell is still type-checked by the importing module's
/// validator and runtime. Sharing the cell gives every linked instance the
/// same store object, as required for mutable globals.
#[derive(Clone, Debug)]
pub struct SharedGlobal(Rc<RefCell<Value>>);

impl SharedGlobal {
    fn new(value: Value) -> Self {
        Self(Rc::new(RefCell::new(value)))
    }

    pub(crate) fn get(&self) -> Value {
        *self.0.borrow()
    }

    pub(crate) fn set(&self, value: Value) {
        *self.0.borrow_mut() = value;
    }
}

/// Shared storage for one linked linear memory.
///
/// The memory bytes, current page count, and maximum live in one store object.
/// Every instance importing that memory borrows the same cell only for the
/// duration of one memory operation.
#[derive(Clone, Debug)]
pub struct SharedMemory(Rc<RefCell<LinearMemory>>);

impl SharedMemory {
    fn new(memory: LinearMemory) -> Self {
        Self(Rc::new(RefCell::new(memory)))
    }

    /// Memories are the same object when their cores coincide, even when
    /// distinct wrapper copies exist in different agents.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0) || self.0.borrow().same_core(&other.0.borrow())
    }

    pub(crate) fn borrow(&self) -> std::cell::Ref<'_, LinearMemory> {
        self.0.borrow()
    }

    /// Opaque thread-safe handle to this memory's shared core. Agents in
    /// other threads wrap the handle in their own memory objects; every
    /// wrapper observes one shared byte storage.
    #[must_use]
    pub fn core_handle(&self) -> MemoryCoreHandle {
        MemoryCoreHandle(self.0.borrow().core.clone())
    }

    /// Wrap a shared core handle in a memory object for this agent. The
    /// memory type facts travel inside the core, so linking validation
    /// observes the same type as in the originating agent.
    #[must_use]
    pub fn from_core_handle(handle: &MemoryCoreHandle) -> Self {
        Self(Rc::new(RefCell::new(LinearMemory {
            core: handle.0.clone(),
        })))
    }
}

/// Thread-safe shared core of one linear memory, for linking one memory
/// into instances running in separate agents. Cloning the handle clones
/// the `Arc`; the underlying storage is one object.
#[derive(Clone, Debug)]
pub struct MemoryCoreHandle(std::sync::Arc<MemoryCore>);

#[cfg(test)]
impl MemoryCoreHandle {
    /// Waiters queued on `address`. Test instrumentation for the FIFO queue
    /// assertions; the threads proposal exposes no host-visible waiter count.
    pub(crate) fn waiter_count(&self, address: u64) -> usize {
        self.0
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .waiters
            .len_at(address)
    }
}

/// Shared storage for one linked table.
///
/// Function entries are store-wide function instance addresses, so a table can
/// be shared by instances defined by different modules without losing the
/// function instance that each entry denotes.
#[derive(Clone, Debug)]
pub struct SharedTable {
    inner: Rc<RefCell<TableInstance>>,
    store: u64,
}

impl SharedTable {
    fn new(table: TableInstance, store: u64) -> Self {
        Self {
            inner: Rc::new(RefCell::new(table)),
            store,
        }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    pub(crate) fn borrow(&self) -> std::cell::Ref<'_, TableInstance> {
        self.inner.borrow()
    }

    pub(crate) fn borrow_mut(&self) -> std::cell::RefMut<'_, TableInstance> {
        self.inner.borrow_mut()
    }

    pub(crate) fn store_id(&self) -> u64 {
        self.store
    }
}

/// One instantiation import, in module order.
pub enum ImportValue {
    /// Host function. It cannot re-enter the store while the store is active.
    Func(HostFunc),
    /// Cooperative host-call slot for re-entrant embedders (yields [`CallStep::HostCall`]).
    HostSlot(u64),
    /// Function instance exported by another instance in the same store.
    SharedFunc(u32),
    /// Page-aligned memory image and optional maximum, in pages.
    ///
    /// The declared memory type selects the index width: a memory64 import
    /// keeps 64-bit page counts and limits. `maximum` uses the same page unit
    /// and may therefore exceed the 32-bit page bound.
    Memory {
        /// Initial bytes. The length must be a whole number of pages.
        bytes: Vec<u8>,
        /// Maximum size in pages.
        maximum: Option<u64>,
    },
    /// Shared linear memory exported by another instance.
    SharedMemory(SharedMemory),
    /// Initial global value. This creates a distinct global rather than sharing one.
    Global(Value),
    /// Shared global storage exported by another instance.
    SharedGlobal(SharedGlobal),
    /// One funcref table. `None` is null. `Some` is a function index in this module.
    Table {
        /// Current slots. The length is the table's current size.
        slots: Vec<Option<u32>>,
        /// Host maximum. Instantiation keeps this when it is within the declared limit.
        maximum: Option<u32>,
    },
    /// One externref table. `None` is null. `Some` is a host identity.
    ExternTable {
        /// Current slots. The length is the table's current size.
        slots: Vec<Option<u64>>,
        /// Host maximum. Instantiation keeps this when it is within the declared limit.
        maximum: Option<u32>,
    },
    /// Shared table exported by another instance in the same store.
    SharedTable(SharedTable),
    /// Host provides a fresh imported tag. The module declares its type.
    Tag,
    /// Shared tag identity exported by another instance.
    SharedTag(u32),
}

impl fmt::Debug for ImportValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Func(_) => formatter.write_str("Func(..)"),
            Self::HostSlot(slot) => formatter.debug_tuple("HostSlot").field(slot).finish(),
            Self::SharedFunc(address) => {
                formatter.debug_tuple("SharedFunc").field(address).finish()
            }
            Self::SharedMemory(_) => formatter.write_str("SharedMemory(..)"),
            Self::Memory { bytes, maximum } => formatter
                .debug_struct("Memory")
                .field("bytes", &bytes.len())
                .field("maximum", maximum)
                .finish(),
            Self::Global(value) => formatter.debug_tuple("Global").field(value).finish(),
            Self::SharedGlobal(value) => formatter
                .debug_tuple("SharedGlobal")
                .field(&value.get())
                .finish(),
            Self::Table { slots, maximum } => formatter
                .debug_struct("Table")
                .field("slots", &slots.len())
                .field("maximum", maximum)
                .finish(),
            Self::SharedTable(_) => formatter.write_str("SharedTable(..)"),
            Self::ExternTable { slots, maximum } => formatter
                .debug_struct("ExternTable")
                .field("slots", &slots.len())
                .field("maximum", maximum)
                .finish(),
            Self::Tag => formatter.write_str("Tag"),
            Self::SharedTag(identity) => {
                formatter.debug_tuple("SharedTag").field(identity).finish()
            }
        }
    }
}

static NEXT_TAG_IDENTITY: AtomicU32 = AtomicU32::new(0);

fn fresh_tag_identity() -> u32 {
    NEXT_TAG_IDENTITY.fetch_add(1, AtomicOrdering::Relaxed)
}

struct HostFn(HostFunc);

impl fmt::Debug for HostFn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("HostFn")
    }
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    base: usize,
    branch: u32,
    results: u32,
    end: usize,
    restart: Option<usize>,
    /// `try_table` catch range in the function body, or none.
    catches: Option<(u32, u32)>,
}

/// Documented host guard on simultaneous non-tail WebAssembly activations.
///
/// WebAssembly leaves implementation resource limits outside the core semantic
/// machine. ae-wasm stores frames in host memory rather than on the Rust call
/// stack; this fixed depth makes unbounded guest recursion fail deterministically
/// as exhaustion before host memory pressure. Tail calls replace their frame and
/// therefore do not consume this budget.
const MAX_WASM_ACTIVATIONS: usize = 16384;

#[derive(Clone, Debug)]
struct Activation {
    env: usize,
    func: usize,
    locals: Vec<Value>,
    stack: Vec<Value>,
    ctrls: Vec<Frame>,
    pc: usize,
    loop_hits: BTreeMap<usize, u32>,
}

enum Flow {
    Next,
    Done(Vec<Value>),
    Call(u32, Vec<Value>),
    /// Tail call. The current activation is popped before `link`.
    ReturnCall(u32, Vec<Value>),
    /// `resume`-family: transfer control to a continuation.
    Resume {
        cont: Value,
        args: Vec<Value>,
        handler_start: u32,
        handler_len: u32,
    },
    /// `resume_throw`: resume with an exception injected at the entry point.
    ResumeThrow {
        cont: Value,
        tag: u32,
        args: Vec<Value>,
        handler_start: u32,
        handler_len: u32,
        resolved: bool,
    },
    /// `suspend`: unwind to the nearest resume boundary handling this tag.
    Suspend {
        tag: u32,
        args: Vec<Value>,
    },
    /// `switch`: tail-transfer to a continuation, abandoning the current one.
    Switch {
        cont: Value,
        tag: u32,
        args: Vec<Value>,
    },
}

/// One exception allocated by `catch_ref`. `catch` and `catch_all` do not allocate.
#[derive(Debug)]
struct Exception {
    tag: u32,
    payload: Vec<Value>,
}

static NEXT_STORE_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// One WebAssembly store shared by linked instances.
///
/// Use one store for every instance that may exchange references. Independent
/// uses may create independent stores through [`Instance::instantiate`].
#[derive(Clone, Debug)]
pub struct Store {
    inner: Rc<RefCell<StoreInner>>,
    identity: u64,
}

/// One continuation object in the store arena. Continuations are affine:
/// once resumed, their frames move onto the live activation stack and the
/// object is empty until a later suspension captures frames into a fresh
/// object. Resuming an empty continuation traps.
#[derive(Debug)]
pub(crate) struct Continuation {
    /// Captured activations of a suspended continuation, innermost last.
    /// Empty for a fresh continuation that has never started.
    frames: Vec<Activation>,
    /// Fresh continuations: the function instance address plus arguments
    /// bound by `cont.bind`, applied before the resumption arguments.
    fresh: Option<(u32, Vec<Value>)>,
    /// Arguments bound by `cont.bind` for a suspended continuation. These
    /// are pushed below the resumption arguments at the suspension point.
    bound: Vec<Value>,
    /// Resume boundaries captured inside this continuation, as frame offsets
    /// relative to the first captured frame, with their handler tables.
    boundaries: Vec<(usize, Vec<crate::validate::ResumeHandler>)>,
}

#[derive(Debug, Default)]
pub(crate) struct StoreInner {
    funcs: Vec<FuncInst>,
    instances: Vec<InstanceEnv>,
    exceptions: Vec<Exception>,
    /// Continuation objects, indexed by `Value::ContRef`.
    conts: Vec<Continuation>,
    /// Garbage-collected struct objects, indexed by `Value::StructRef`.
    /// Objects are never collected: collection is unobservable because
    /// references compare by arena identity rather than by reuse.
    structs: Vec<StructObj>,
    /// Garbage-collected array objects, indexed by `Value::ArrayRef`.
    arrays: Vec<ArrayObj>,
    /// Transitive supertype closure for canonical type keys: each key maps
    /// to the keys of every type it is a declared subtype of, including
    /// itself. Entries are structural and therefore valid across modules.
    type_ancestors: BTreeMap<Box<str>, BTreeSet<Box<str>>>,
    /// Internal objects externalized by `extern.convert_any`, in the order
    /// their extern identities were issued. Identity `EXTERN_BASE + index`
    /// refers to entry `index`.
    extern_objects: Vec<InternedObject>,
    /// Reverse interning map so repeated conversions of the same object
    /// yield the same extern identity.
    extern_intern: BTreeMap<InternedObject, u64>,
    /// Exception payload in flight while unwinding across activation frames.
    /// Set when a function boundary is hit with no local handler, consumed by
    /// the caller frame if it catches, cleared when the stack is exhausted.
    pending_exception: Option<(u32, Vec<Value>, Option<u32>)>,
    /// Active native/emulated/interpreted execution policy for compiled leaves.
    jit_mode: crate::jit::WasmJitMode,
}

/// An internal reference externalized through `extern.convert_any`. Copies
/// compare by object identity — arena indices — which is exactly the
/// reference equality the spec requires of round-tripped conversions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InternedObject {
    Struct(u32),
    Array(u32),
    I31(u32),
}

/// Extern identities issued to internalized objects start here and count
/// upward. Host identities are small embedder-chosen values by contract, so
/// the ranges never collide in practice; the reverse map is authoritative,
/// meaning any extern value in this range denotes the interned object.
pub(crate) const EXTERN_BASE: u64 = 1 << 62;

/// Allocated array object. Packed `i8`/`i16` elements hold their low bits
/// in `I32` values, mirroring struct field storage.
#[derive(Debug)]
struct ArrayObj {
    /// Canonical structural key of the object's array type.
    type_key: Box<str>,
    elements: Vec<Value>,
}

/// Allocated struct object. Field storage mirrors validation: packed
/// `i8`/`i16` fields hold their low bits in an `I32` value.
#[derive(Debug)]
struct StructObj {
    /// Canonical structural key of the object's type. Keys are global across
    /// the store, so cross-module type tests compare them directly.
    type_key: Box<str>,
    fields: Vec<Value>,
}

struct FuncInst {
    ty: FuncType,
    /// Canonical key of the function type in the module that declared it.
    /// Indirect-call and import matching compare these structural keys, so
    /// isomorphic types match within and across modules.
    canon_key: Box<str>,
    kind: FuncInstKind,
}

impl fmt::Debug for FuncInst {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FuncInst")
            .field("ty", &self.ty)
            .field("canon_key", &self.canon_key)
            .field("kind", &self.kind)
            .finish()
    }
}

#[derive(Debug)]
enum FuncInstKind {
    Host(HostFn),
    HostSlot(u64),
    Wasm { env: usize, index: usize },
}

/// Abort signal returned when a cooperative host call throws or traps.
#[derive(Clone, Debug)]
pub enum HostAbort {
    /// Immediate WebAssembly trap.
    Trap(Trap),
    /// Exception thrown by the host; Wasm `try_table` handlers may catch it.
    Exception {
        /// Linked tag identity in the store.
        tag: u32,
        /// Exception payload matching the tag's parameter types.
        args: Vec<Value>,
    },
}

/// Opaque suspended Wasm call frame stack yielded across a cooperative host call.
#[derive(Debug)]
pub struct CallSession {
    activations: Vec<Activation>,
    boundaries: Vec<ResumeBoundary>,
}

/// One `resume` handler boundary on the suspended activation stack.
#[derive(Debug)]
struct ResumeBoundary {
    base: usize,
    handlers: Vec<crate::validate::ResumeHandler>,
}

/// Outcome of starting or resuming a stepped Wasm invocation.
#[derive(Debug)]
pub enum CallStep {
    /// Normal return values.
    Done(Vec<Value>),
    /// Uncaught Wasm or host exception that unwound past the entry frame.
    Uncaught {
        /// Linked store tag identity.
        tag: u32,
        /// Exception payload values.
        args: Vec<Value>,
        /// Store exception id if allocated by `throw`/`catch_ref`.
        exn_id: Option<u32>,
    },
    /// Invocation yielded to the host to run `slot` without holding the store borrow.
    HostCall {
        /// Embedder-supplied slot id passed in [`ImportValue::HostSlot`].
        slot: u64,
        /// Arguments converted to Wasm values.
        args: Vec<Value>,
        /// Expected result value types of the imported function.
        results: Vec<ValType>,
        /// Continuation passed back to [`Store::resume_call`].
        session: CallSession,
    },
}

/// Runtime objects indexed by one module instance.
#[derive(Debug)]
pub(crate) struct InstanceEnv {
    module: Module,
    memories: Vec<SharedMemory>,
    globals: Vec<SharedGlobal>,
    /// Module-local function index to store function instance address.
    funcs: Vec<u32>,
    tables: Vec<SharedTable>,
    /// Evaluated reference storage of each element segment, indexed by the
    /// segment's module index. Emptied by `elem.drop` and after active or
    /// declarative segments finish instantiation.
    elements: Vec<SharedElem>,
    /// Linked identity of each module-local tag index.
    tag_identities: Vec<u32>,
    /// Shared `ae-codegen` compiled functions, loop OSR plans, and telemetry.
    jit: crate::jit::InstanceJit,
}

/// Instantiated module in one store.
#[derive(Clone, Debug)]
pub struct Instance {
    store: Store,
    env: usize,
}

impl StoreInner {
    fn env(&self, env: usize) -> Result<&InstanceEnv, Error> {
        self.instances.get(env).ok_or(Error::broken("instance"))
    }

    fn env_mut(&mut self, env: usize) -> Result<&mut InstanceEnv, Error> {
        self.instances.get_mut(env).ok_or(Error::broken("instance"))
    }

    fn store_exception(&mut self, tag: u32, payload: &[Value]) -> Result<u32, Error> {
        let index =
            u32::try_from(self.exceptions.len()).map_err(|_| Error::resource("exception"))?;
        self.exceptions
            .try_reserve(1)
            .map_err(|_| Error::resource("exception"))?;
        self.exceptions.push(Exception {
            tag,
            payload: payload.to_vec(),
        });
        Ok(index)
    }

    fn tag_identity(&self, env: usize, index: u32) -> Result<u32, Error> {
        self.env(env)?
            .tag_identities
            .get(to_index(index)?)
            .copied()
            .ok_or(Error::broken("tag"))
    }

    fn signature(&self, env: usize, index: usize) -> Result<FuncType, Error> {
        let index = u32::try_from(index).map_err(|_| Error::broken("function"))?;
        self.env(env)?.module.func_type(index).cloned()
    }

    /// Extern identity of an internal object, allocating one on first
    /// conversion. Repeated conversions of the same object intern to the
    /// same identity, preserving reference equality through the extern
    /// hierarchy exactly as the spec requires.
    fn intern_extern(&mut self, object: InternedObject) -> Result<u64, Error> {
        if let Some(id) = self.extern_intern.get(&object) {
            return Ok(*id);
        }
        let index =
            u64::try_from(self.extern_objects.len()).map_err(|_| Error::resource("externs"))?;
        let id = EXTERN_BASE
            .checked_add(index)
            .ok_or(Error::resource("externs"))?;
        self.extern_objects.push(object);
        self.extern_intern.insert(object, id);
        Ok(id)
    }

    /// The internal object behind an extern identity, when it interned one.
    fn extern_object(&self, id: u64) -> Option<InternedObject> {
        let index = id.checked_sub(EXTERN_BASE)?;
        self.extern_objects
            .get(usize::try_from(index).ok()?)
            .copied()
    }

    /// Representation-family conformance of a value against a type, with the
    /// instance's type definitions resolving indexed composite kinds.
    fn fits_env(&self, env: usize, value: Value, ty: ValType) -> bool {
        match self.env(env) {
            Ok(instance) => fits(&instance.module.types, value, ty),
            Err(_) => false,
        }
    }

    fn func_type_at(&self, env: usize, index: u32) -> Result<FuncType, Error> {
        match self
            .env(env)?
            .module
            .types
            .get(to_index(index)?)
            .map(|ty| &ty.composite)
        {
            Some(Composite::Func(func)) => Ok(func.clone()),
            _ => Err(Error::broken("call_indirect")),
        }
    }

    fn type_canon_key(&self, env: usize, index: u32) -> Result<Box<str>, Error> {
        self.env(env)?
            .module
            .types
            .get(to_index(index)?)
            .map(|ty| ty.canon_key.clone())
            .ok_or(Error::broken("call_indirect"))
    }

    /// Spec: WebAssembly 3.0 §4.2.5 — `call_indirect` succeeds when the
    /// function's canonical type is a subtype of the target type, which holds
    /// exactly when the target key is the function key or one of its ancestors.
    fn canon_key_subtype(&self, address: u32, env: usize, type_index: u32) -> Result<bool, Error> {
        let key = self.func_canon_key(address)?;
        let target = self.type_canon_key(env, type_index)?;
        if key == target {
            return Ok(true);
        }
        Ok(self
            .type_ancestors
            .get(&key)
            .is_some_and(|ancestors| ancestors.contains(&target)))
    }

    fn func_canon_key(&self, address: u32) -> Result<Box<str>, Error> {
        self.funcs
            .get(to_index(address)?)
            .map(|func| func.canon_key.clone())
            .ok_or(Error::broken("function"))
    }

    /// Pop the funcref, then its numeric arguments. Does not read the table.
    fn resolve_call_ref(
        &self,
        env: usize,
        stack: &mut Vec<Value>,
        type_index: u32,
    ) -> Result<(u32, Vec<Value>), Error> {
        let func = pop_funcref(stack)?;
        let expected = self.func_type_at(env, type_index)?;
        let args = pop_args(stack, expected.params.len())?;
        if args
            .iter()
            .zip(&expected.params)
            .any(|(value, ty)| !self.fits_env(env, *value, *ty))
        {
            return Err(Error::broken("call"));
        }
        let Some(index) = func else {
            return Err(Trap::NullFunctionReference.into());
        };
        let actual_key = self.func_canon_key(index)?;
        let expected_key = self.type_canon_key(env, type_index)?;
        if actual_key != expected_key {
            return Err(Trap::IndirectCallTypeMismatch.into());
        }
        Ok((index, args))
    }

    /// Canonical structural key of one type index in the executing module.
    fn type_key(&self, env: usize, type_index: u32) -> Result<Box<str>, Error> {
        Ok(self
            .env(env)?
            .module
            .types
            .get(to_index(type_index)?)
            .ok_or(Error::broken("type"))?
            .canon_key
            .clone())
    }

    /// Validated field layout of one struct type in the executing module.
    fn struct_field_types(
        &self,
        env: usize,
        type_index: u32,
    ) -> Result<Vec<crate::types::FieldType>, Error> {
        let ty = self
            .env(env)?
            .module
            .types
            .get(to_index(type_index)?)
            .ok_or(Error::broken("struct type"))?;
        match &ty.composite {
            crate::types::Composite::Struct(strukt) => Ok(strukt.fields.clone()),
            _ => Err(Error::broken("struct type")),
        }
    }

    /// Runtime type test: whether `value`'s type is a subtype of `heap`.
    /// Indexed targets compare canonical type keys through the store-wide
    /// transitive supertype closure.
    fn ref_type_matches(
        &self,
        env: usize,
        value: &Value,
        heap: crate::types::HeapType,
    ) -> Result<bool, Error> {
        use crate::types::HeapType;
        let object_key = match value {
            Value::StructRef(index) => Some(
                self.structs
                    .get(to_index(*index)?)
                    .ok_or(Error::broken("struct object"))?
                    .type_key
                    .clone(),
            ),
            Value::ArrayRef(index) => Some(
                self.arrays
                    .get(to_index(*index)?)
                    .ok_or(Error::broken("array object"))?
                    .type_key
                    .clone(),
            ),
            Value::FuncRef(Some(index)) => Some(
                self.funcs
                    .get(to_index(*index)?)
                    .ok_or(Error::broken("function"))?
                    .canon_key
                    .clone(),
            ),
            _ => None,
        };
        match heap {
            HeapType::Abstract(abstract_heap) => Ok(abstract_hierarchy(value, abstract_heap)),
            HeapType::Index(type_index) => {
                let Some(key) = object_key else {
                    return Ok(false);
                };
                let target = self.type_key(env, type_index)?;
                if key == target {
                    return Ok(true);
                }
                Ok(self
                    .type_ancestors
                    .get(&key)
                    .is_some_and(|ancestors| ancestors.contains(&target)))
            }
        }
    }

    /// Element storage type of one array type in the executing module.
    fn array_elem_storage(
        &self,
        env: usize,
        type_index: u32,
    ) -> Result<crate::types::StorageType, Error> {
        let ty = self
            .env(env)?
            .module
            .types
            .get(to_index(type_index)?)
            .ok_or(Error::broken("array type"))?;
        match &ty.composite {
            crate::types::Composite::Array(array) => Ok(array.field.storage),
            _ => Err(Error::broken("array type")),
        }
    }

    /// Read `length` elements of `storage` little-endian from data segment
    /// `data` at byte `offset`, trapping with memory bounds when the range
    /// leaves the segment.
    fn read_data_elements(
        &self,
        env: usize,
        data: u32,
        offset: u32,
        length: u32,
        storage: crate::types::StorageType,
    ) -> Result<Vec<Value>, Error> {
        let bytes = &self
            .env(env)?
            .module
            .data
            .get(to_index(data)?)
            .ok_or(Error::broken("data"))?
            .bytes;
        let width = storage_width(storage);
        let total = u64::from(length) * u64::try_from(width).map_err(|_| Error::broken("data"))?;
        let end = u64::from(offset) + total;
        if end > u64::try_from(bytes.len()).map_err(|_| Error::broken("data"))? {
            return Err(Trap::OutOfBoundsMemory.into());
        }
        let base = usize::try_from(offset).map_err(|_| Error::broken("data"))?;
        let mut values = Vec::with_capacity(to_index(length)?);
        for index in 0..to_index(length)? {
            let at = base + index * width;
            let slice = bytes.get(at..at + width).ok_or(Error::broken("data"))?;
            values.push(decode_storage_value(slice, storage)?);
        }
        Ok(values)
    }

    /// Length in items of one element segment.
    fn elem_segment_len(&self, env: usize, elem: u32) -> Result<usize, Error> {
        Ok(self
            .env(env)?
            .elements
            .get(to_index(elem)?)
            .ok_or(Error::broken("element"))?
            .borrow()
            .len())
    }

    /// Evaluate one item of an element segment to its reference value.
    fn elem_segment_value(&self, env: usize, elem: u32, item: u32) -> Result<Value, Error> {
        // Items evaluate once at instantiation, so reads copy the stored
        // reference — object identity survives repeated `table.init` and
        // `array.new_elem` exactly as the spec requires.
        self.env(env)?
            .elements
            .get(to_index(elem)?)
            .ok_or(Error::broken("element"))?
            .borrow()
            .get(to_index(item)?)
            .copied()
            .ok_or(Error::broken("element"))
    }

    /// Allocate one array object in the store arena.
    fn alloc_array(&mut self, type_key: Box<str>, elements: Vec<Value>) -> Result<u32, Error> {
        let index = u32::try_from(self.arrays.len()).map_err(|_| Error::broken("array arena"))?;
        self.arrays.push(ArrayObj { type_key, elements });
        Ok(index)
    }

    /// Length of an allocated array object.
    fn array_len(&self, index: u32) -> Result<u32, Error> {
        let len = self
            .arrays
            .get(to_index(index)?)
            .ok_or(Error::broken("array object"))?
            .elements
            .len();
        u32::try_from(len).map_err(|_| Error::broken("array object"))
    }

    /// Read one element of an allocated array object.
    fn array_elem(&self, index: u32, elem: usize) -> Result<Value, Error> {
        self.arrays
            .get(to_index(index)?)
            .and_then(|obj| obj.elements.get(elem))
            .copied()
            .ok_or(Error::broken("array object"))
    }

    /// Write one element of an allocated array object.
    fn set_array_elem(&mut self, index: u32, elem: usize, value: Value) -> Result<(), Error> {
        let slot = self
            .arrays
            .get_mut(to_index(index)?)
            .ok_or(Error::broken("array object"))?
            .elements
            .get_mut(elem)
            .ok_or(Error::broken("array element"))?;
        *slot = value;
        Ok(())
    }

    /// Allocate one struct object in the store arena.
    fn alloc_struct(&mut self, type_key: Box<str>, fields: Vec<Value>) -> Result<u32, Error> {
        let index = u32::try_from(self.structs.len()).map_err(|_| Error::broken("struct arena"))?;
        self.structs.push(StructObj { type_key, fields });
        Ok(index)
    }

    /// Read one field of an allocated struct object.
    fn struct_field(&self, index: u32, field: usize) -> Result<Value, Error> {
        self.structs
            .get(to_index(index)?)
            .and_then(|obj| obj.fields.get(field))
            .copied()
            .ok_or(Error::broken("struct object"))
    }

    /// Write one field of an allocated struct object.
    fn set_struct_field(&mut self, index: u32, field: usize, value: Value) -> Result<(), Error> {
        let obj = self
            .structs
            .get_mut(to_index(index)?)
            .ok_or(Error::broken("struct object"))?
            .fields
            .get_mut(field)
            .ok_or(Error::broken("struct field"))?;
        *obj = value;
        Ok(())
    }

    fn body(&self, env: usize, index: usize) -> Result<Body, Error> {
        match &self
            .env(env)?
            .module
            .funcs
            .get(index)
            .ok_or(Error::broken("function"))?
            .kind
        {
            FuncKind::Defined(body) => Ok(body.clone()),
            FuncKind::Import | FuncKind::Pending => Err(Error::broken("function")),
        }
    }

    fn op_at(&self, env: usize, index: usize, pc: usize) -> Result<Op, Error> {
        match &self
            .env(env)?
            .module
            .funcs
            .get(index)
            .ok_or(Error::broken("function"))?
            .kind
        {
            FuncKind::Defined(body) => body.ops.get(pc).copied().ok_or(Error::broken("pc")),
            FuncKind::Import | FuncKind::Pending => Err(Error::broken("function")),
        }
    }
}

fn fits(types: &[DefType], value: Value, ty: ValType) -> bool {
    match value {
        Value::I32(_) => ty == ValType::I32,
        Value::I64(_) => ty == ValType::I64,
        Value::F32(_) => ty == ValType::F32,
        Value::F64(_) => ty == ValType::F64,
        Value::V128(_) => ty == ValType::V128,
        Value::FuncRef(None) => ty.is_nullable_funcref(),
        Value::FuncRef(Some(_)) => ty.is_funcref(),
        Value::ExnRef(None) => ty.is_nullable_exnref(),
        Value::ExnRef(Some(_)) => ty.is_exnref(),
        Value::ContRef(None) => matches!(
            ty,
            ValType::Ref(RefType {
                nullable: true,
                heap: HeapType::Abstract(
                    crate::types::AbstractHeap::Cont | crate::types::AbstractHeap::NoCont
                ) | HeapType::Index(_),
            })
        ),
        Value::ContRef(Some(_)) => matches!(
            ty,
            ValType::Ref(RefType {
                heap: HeapType::Abstract(crate::types::AbstractHeap::Cont) | HeapType::Index(_),
                ..
            })
        ),
        Value::ExternRef(None) => ty.is_nullable_externref(),
        // Host references are members of both the extern hierarchy and, once
        // internalized, the `any` hierarchy — never `eq` or below.
        Value::ExternRef(Some(_)) => {
            ty.is_externref()
                || matches!(
                    ty,
                    ValType::Ref(RefType {
                        heap: HeapType::Abstract(crate::types::AbstractHeap::Any),
                        ..
                    })
                )
        }
        Value::NullRef(heap) => null_fits(heap, ty),
        Value::ArrayRef(_) => {
            let ValType::Ref(ty) = ty else {
                return false;
            };
            match ty.heap {
                crate::types::HeapType::Abstract(
                    crate::types::AbstractHeap::Array
                    | crate::types::AbstractHeap::Eq
                    | crate::types::AbstractHeap::Any,
                ) => true,
                crate::types::HeapType::Index(index) => types
                    .get(crate::module::to_index(index).unwrap_or(usize::MAX))
                    .is_some_and(|ty| matches!(ty.composite, crate::types::Composite::Array(_))),
                _ => false,
            }
        }
        Value::StructRef(_) => {
            let ValType::Ref(ty) = ty else {
                return false;
            };
            // Indexed types check the composite kind: an array object can
            // never inhabit a struct- or function-composite type. Finer
            // identity is validation's job, enforced before values exist.
            match ty.heap {
                crate::types::HeapType::Abstract(
                    crate::types::AbstractHeap::Struct
                    | crate::types::AbstractHeap::Eq
                    | crate::types::AbstractHeap::Any,
                ) => true,
                crate::types::HeapType::Index(index) => types
                    .get(crate::module::to_index(index).unwrap_or(usize::MAX))
                    .is_some_and(|ty| matches!(ty.composite, crate::types::Composite::Struct(_))),
                _ => false,
            }
        }
        Value::I31Ref(_) => matches!(
            ty,
            ValType::Ref(RefType {
                heap: HeapType::Abstract(AbstractHeap::I31 | AbstractHeap::Eq | AbstractHeap::Any),
                ..
            })
        ),
    }
}

fn null_fits(actual: AbstractHeap, ty: ValType) -> bool {
    let ValType::Ref(reference) = ty else {
        return false;
    };
    if !reference.nullable {
        return false;
    }
    use AbstractHeap::{
        Any, Array, Cont, Eq, Exn, Extern, Func, I31, NoCont, NoExn, NoExtern, NoFunc,
        None as Bottom, Struct,
    };
    match actual {
        NoFunc => matches!(
            reference.heap,
            HeapType::Abstract(Func | NoFunc) | HeapType::Index(_)
        ),
        NoExtern => matches!(reference.heap, HeapType::Abstract(Extern | NoExtern)),
        NoExn => matches!(reference.heap, HeapType::Abstract(Exn | NoExn)),
        Bottom => matches!(
            reference.heap,
            HeapType::Abstract(Bottom | Any | Eq | I31 | Struct | Array) | HeapType::Index(_)
        ),
        Any => matches!(reference.heap, HeapType::Abstract(Any)),
        Eq => matches!(reference.heap, HeapType::Abstract(Any | Eq)),
        I31 => matches!(reference.heap, HeapType::Abstract(Any | Eq | I31)),
        Struct => matches!(reference.heap, HeapType::Abstract(Any | Eq | Struct)),
        Array => matches!(reference.heap, HeapType::Abstract(Any | Eq | Array)),
        Func => matches!(
            reference.heap,
            HeapType::Abstract(Func) | HeapType::Index(_)
        ),
        Extern => matches!(reference.heap, HeapType::Abstract(Extern)),
        Exn => matches!(reference.heap, HeapType::Abstract(Exn)),
        // Continuation references inhabit their own hierarchy, disjoint from
        // every other. Indexed continuation types are continuations.
        NoCont => matches!(
            reference.heap,
            HeapType::Abstract(Cont | NoCont) | HeapType::Index(_)
        ),
        Cont => matches!(
            reference.heap,
            HeapType::Abstract(Cont) | HeapType::Index(_)
        ),
    }
}

fn zero_of(ty: ValType) -> Result<Value, Error> {
    match ty {
        ValType::I32 => Ok(Value::I32(0)),
        ValType::I64 => Ok(Value::I64(0)),
        ValType::F32 => Ok(Value::F32(0)),
        ValType::F64 => Ok(Value::F64(0)),
        ValType::V128 => Ok(Value::V128([0; 16])),
        ValType::Ref(reference)
            if reference.nullable
                && matches!(
                    reference.heap,
                    HeapType::Abstract(
                        AbstractHeap::NoFunc
                            | AbstractHeap::NoExtern
                            | AbstractHeap::NoExn
                            | AbstractHeap::None
                            | AbstractHeap::Any
                            | AbstractHeap::Eq
                            | AbstractHeap::I31
                            | AbstractHeap::Struct
                            | AbstractHeap::Array
                    )
                ) =>
        {
            let HeapType::Abstract(heap) = reference.heap else {
                return Err(Error::broken("value type"));
            };
            Ok(Value::NullRef(heap))
        }
        ValType::Ref(reference) if matches!(reference.heap, HeapType::Index(_)) => {
            // Indexed references use internal-hierarchy nulls: validation
            // compiles `ref.null` of an indexed type to `NullRef` of the
            // hierarchy bottom. locals refine the class in local_zero_of.
            Ok(Value::NullRef(crate::types::AbstractHeap::None))
        }
        _ if ty.is_nullable_funcref() => Ok(Value::FuncRef(None)),
        _ if ty.is_nullable_exnref() => Ok(Value::ExnRef(None)),
        _ if ty.is_nullable_externref() => Ok(Value::ExternRef(None)),
        ValType::Ref(reference) if reference.nullable => {
            // Nullable indexed references zero to the internal hierarchy's
            // bottom null, which fits every indexed type. Spec: null is the
            // default value of every nullable reference type.
            Ok(Value::NullRef(crate::types::AbstractHeap::None))
        }
        // Non-null references have no default value. This placeholder only
        // backs non-null globals whose initializer always overwrites it before
        // observation — validation requires the initializer — and non-null
        // locals, which validation rejects outright.
        ValType::Ref(_) => Ok(Value::NullRef(crate::types::AbstractHeap::None)),
    }
}

/// Zero or null default for one field storage class.
fn default_storage_value(storage: crate::types::StorageType) -> Value {
    match storage {
        crate::types::StorageType::I8 | crate::types::StorageType::I16 => Value::I32(0),
        crate::types::StorageType::Val(ValType::I32) => Value::I32(0),
        crate::types::StorageType::Val(ValType::I64) => Value::I64(0),
        crate::types::StorageType::Val(ValType::F32) => Value::F32(0),
        crate::types::StorageType::Val(ValType::F64) => Value::F64(0),
        crate::types::StorageType::Val(ValType::V128) => Value::V128([0; 16]),
        crate::types::StorageType::Val(ValType::Ref(ty)) => null_value(ty.heap),
    }
}

/// Sign- or zero-extend the low `width` bits of a packed field value.
fn unpacked_packed(value: Value, width: u32, signed: bool) -> Result<Value, Error> {
    let Value::I32(bits) = value else {
        return Err(Error::broken("packed field"));
    };
    let shift = 32 - width;
    let out = if signed {
        ((bits << shift).cast_signed() >> shift).cast_unsigned()
    } else {
        (bits << shift) >> shift
    };
    Ok(Value::I32(out))
}

/// Null value of one heap type for `struct.new_default` field initialization.
fn null_value(heap: crate::types::HeapType) -> Value {
    use crate::types::{AbstractHeap, HeapType};
    match heap {
        HeapType::Abstract(AbstractHeap::Func) => Value::FuncRef(None),
        HeapType::Abstract(AbstractHeap::Extern) => Value::ExternRef(None),
        HeapType::Abstract(AbstractHeap::Exn) => Value::ExnRef(None),
        HeapType::Abstract(abstract_heap) => Value::NullRef(abstract_heap),
        HeapType::Index(_) => Value::NullRef(AbstractHeap::Any),
    }
}

/// Hierarchy membership for abstract heap-type test targets. Indexed types
/// are handled by the canonical-key ancestor lookup instead.
fn abstract_hierarchy(value: &Value, heap: crate::types::AbstractHeap) -> bool {
    use crate::types::AbstractHeap as Ah;
    let any_side = matches!(
        value,
        Value::I31Ref(_) | Value::StructRef(_) | Value::ArrayRef(_)
    );
    match heap {
        // Internalized host references stay in their extern representation but
        // are direct members of the `any` hierarchy — not of `eq` or below.
        Ah::Any => any_side || matches!(value, Value::ExternRef(Some(_))),
        Ah::Eq => any_side,
        Ah::I31 => matches!(value, Value::I31Ref(_)),
        Ah::Struct => matches!(value, Value::StructRef(_)),
        Ah::Array => matches!(value, Value::ArrayRef(_)),
        // Null representations never match a non-bottom heap type; nullability
        // is the caller's concern, layered on top of this hierarchy test.
        Ah::Func => matches!(value, Value::FuncRef(Some(_))),
        Ah::Extern => matches!(value, Value::ExternRef(Some(_))),
        Ah::Exn => matches!(value, Value::ExnRef(Some(_))),
        Ah::None | Ah::NoFunc | Ah::NoExtern | Ah::NoExn | Ah::Cont | Ah::NoCont => false,
    }
}

/// Byte width of one array element storage class.
fn storage_width(storage: crate::types::StorageType) -> usize {
    match storage {
        crate::types::StorageType::I8 => 1,
        crate::types::StorageType::I16 => 2,
        crate::types::StorageType::Val(ValType::I32 | ValType::F32) => 4,
        crate::types::StorageType::Val(ValType::I64 | ValType::F64) => 8,
        crate::types::StorageType::Val(ValType::V128) => 16,
        crate::types::StorageType::Val(ValType::Ref(_)) => 0,
    }
}

/// Decode one little-endian element of `storage` from data segment bytes.
fn decode_storage_value(slice: &[u8], storage: crate::types::StorageType) -> Result<Value, Error> {
    use crate::types::StorageType;
    match storage {
        StorageType::I8 => Ok(Value::I32(u32::from(slice[0]))),
        StorageType::I16 => Ok(Value::I32(u32::from(u16::from_le_bytes([
            slice[0], slice[1],
        ])))),
        StorageType::Val(ValType::I32) => Ok(Value::I32(u32::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3],
        ]))),
        StorageType::Val(ValType::F32) => Ok(Value::F32(u32::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3],
        ]))),
        StorageType::Val(ValType::I64) => {
            let mut raw = [0; 8];
            raw.copy_from_slice(slice);
            Ok(Value::I64(u64::from_le_bytes(raw)))
        }
        StorageType::Val(ValType::F64) => {
            let mut raw = [0; 8];
            raw.copy_from_slice(slice);
            Ok(Value::F64(u64::from_le_bytes(raw)))
        }
        StorageType::Val(ValType::V128) => {
            let mut raw = [0; 16];
            raw.copy_from_slice(slice);
            Ok(Value::V128(raw))
        }
        StorageType::Val(ValType::Ref(_)) => Err(Error::broken("data element")),
    }
}
