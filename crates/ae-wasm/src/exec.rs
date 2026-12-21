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

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};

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

/// The mutable state of one memory, shared across agents. Byte storage and
/// the page count move together under one lock because `memory.grow`
/// re-sizes both indivisibly; immutable type facts live outside it.
#[derive(Debug)]
struct MemoryState {
    bytes: Vec<u8>,
    pages: u64,
    waiters: crate::threads::WaiterQueue,
}

/// The shareable core of one linear memory. Instances in different agents
/// hold their own thin wrappers around one `Arc` of this, so writes are
/// visible across threads and every access is indivisible at the lock
/// granularity — a strictly stronger ordering than the wasm memory model
/// requires.
#[derive(Debug)]
pub(crate) struct MemoryCore {
    state: std::sync::Mutex<MemoryState>,
    waiters_cv: std::sync::Condvar,
    maximum: Option<u64>,
    memory64: bool,
    shared: bool,
    pagesize: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct LinearMemory {
    core: std::sync::Arc<MemoryCore>,
}

impl LinearMemory {
    fn new(
        bytes: Vec<u8>,
        pages: u64,
        maximum: Option<u64>,
        memory64: bool,
        shared: bool,
        pagesize: u32,
    ) -> Self {
        Self {
            core: std::sync::Arc::new(MemoryCore {
                state: std::sync::Mutex::new(MemoryState {
                    bytes,
                    pages,
                    waiters: crate::threads::WaiterQueue::new(),
                }),
                waiters_cv: std::sync::Condvar::new(),
                maximum,
                memory64,
                shared,
                pagesize,
            }),
        }
    }

    fn pagesize(&self) -> u32 {
        self.core.pagesize
    }

    /// Two memories are the same object when they share one core, regardless
    /// of how many wrapper copies exist across agents.
    fn same_core(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.core, &other.core)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.core
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    fn byte_len(&self) -> usize {
        self.lock().bytes.len()
    }

    fn pages(&self) -> u64 {
        self.lock().pages
    }

    fn maximum(&self) -> Option<u64> {
        self.core.maximum
    }

    fn is_memory64(&self) -> bool {
        self.core.memory64
    }

    fn is_shared(&self) -> bool {
        self.core.shared
    }

    /// Read `size` bytes into a fixed buffer. Loads are at most 16 bytes.
    fn load_bytes(&self, start: usize, size: usize) -> Option<[u8; 16]> {
        let state = self.lock();
        let slice = state.bytes.get(start..start + size)?;
        let mut out = [0u8; 16];
        out.get_mut(..size)?.copy_from_slice(slice);
        Some(out)
    }

    fn store_bytes(&self, start: usize, bytes: &[u8]) -> bool {
        let mut state = self.lock();
        let Some(dest) = state.bytes.get_mut(start..start + bytes.len()) else {
            return false;
        };
        dest.copy_from_slice(bytes);
        true
    }

    fn fill_bytes(&self, start: usize, byte: u8, count: usize) -> bool {
        let mut state = self.lock();
        let Some(end) = start.checked_add(count) else {
            return false;
        };
        let Some(region) = state.bytes.get_mut(start..end) else {
            return false;
        };
        region.fill(byte);
        true
    }

    fn copy_within_bytes(&self, dest: usize, src: usize, count: usize) -> bool {
        let mut state = self.lock();
        let len = state.bytes.len();
        if dest.checked_add(count).is_none_or(|end| end > len)
            || src.checked_add(count).is_none_or(|end| end > len)
        {
            return false;
        }
        state.bytes.copy_within(src..src + count, dest);
        true
    }

    fn write_from_slice(&self, start: usize, src: &[u8]) -> bool {
        self.store_bytes(start, src)
    }

    fn read_into(&self, start: usize, count: usize) -> Option<Vec<u8>> {
        let state = self.lock();
        state.bytes.get(start..start + count).map(Vec::from)
    }

    /// Grow by `delta` pages, returning the previous page count. A failed
    /// growth writes nothing.
    fn grow_pages(&self, delta: u64) -> Option<u64> {
        let mut state = self.lock();
        let old = state.pages;
        let new = old.checked_add(delta)?;
        if let Some(max) = self.core.maximum {
            if new > max {
                return None;
            }
        }
        let bound = crate::types::max_pages(self.core.memory64, self.core.pagesize);
        if new > bound {
            return None;
        }
        let added = usize::try_from(delta.checked_mul(u64::from(self.core.pagesize))?).ok()?;
        state.bytes.try_reserve(added).ok()?;
        let new_len = state.bytes.len() + added;
        state.bytes.resize(new_len, 0);
        state.pages = new;
        Some(old)
    }

    /// Read `size` bytes little-endian and zero-extend to `u64`, atomically.
    fn atomic_load(&self, start: usize, size: usize) -> Option<u64> {
        let state = self.lock();
        let bytes = state.bytes.get(start..start + size)?;
        Some(read_bits(bytes, size))
    }

    /// Write the low `size` bytes of `bits` little-endian, atomically.
    fn atomic_store(&self, start: usize, size: usize, bits: u64) -> bool {
        let mut state = self.lock();
        let Some(dest) = state.bytes.get_mut(start..start + size) else {
            return false;
        };
        let raw = bits.to_le_bytes();
        let Some(src) = raw.get(..size) else {
            return false;
        };
        dest.copy_from_slice(src);
        true
    }

    /// Read-modify-write under one lock: compute the new value from the
    /// masked old value, write it, and return the old value.
    fn atomic_rmw(
        &self,
        start: usize,
        size: usize,
        operand: u64,
        kind: crate::op::RmwKind,
    ) -> Option<u64> {
        use crate::op::RmwKind;
        let mut state = self.lock();
        let bytes = state.bytes.get_mut(start..start + size)?;
        let mask = bits_mask(size);
        let old = read_bits(bytes, size) & mask;
        let operand = operand & mask;
        let new = match kind {
            RmwKind::Add => old.wrapping_add(operand),
            RmwKind::Sub => old.wrapping_sub(operand),
            RmwKind::And => old & operand,
            RmwKind::Or => old | operand,
            RmwKind::Xor => old ^ operand,
            RmwKind::Xchg => operand,
        } & mask;
        let raw = new.to_le_bytes();
        bytes.copy_from_slice(raw.get(..size)?);
        Some(old)
    }

    /// Compare-exchange under one lock: store `replacement` when the masked
    /// memory value equals `expected`; always return the masked old value.
    fn atomic_cmpxchg(
        &self,
        start: usize,
        size: usize,
        expected: u64,
        replacement: u64,
    ) -> Option<u64> {
        let mut state = self.lock();
        let bytes = state.bytes.get_mut(start..start + size)?;
        let mask = bits_mask(size);
        let old = read_bits(bytes, size) & mask;
        if old == (expected & mask) {
            let raw = (replacement & mask).to_le_bytes();
            bytes.copy_from_slice(raw.get(..size)?);
        }
        Some(old)
    }

    /// `memory.atomic.wait32/64` core semantics: enqueue behind earlier
    /// waiters and suspend on the condition variable until a notify marks
    /// this entry or the deadline passes. Returns 1 when the memory value
    /// differs from `expected`, 0 when woken, 2 on timeout; `None` when the
    /// address is out of bounds. A `None` timeout waits indefinitely.
    ///
    /// Timeouts are waited in bounded steps so a large `i64` nanosecond value
    /// cannot overflow the platform's absolute deadline. A `timeout` of zero
    /// reports the timeout immediately, as the proposal requires.
    /// Spec: WebAssembly threads proposal (wait and notify).
    fn atomic_wait(
        &self,
        start: usize,
        size: usize,
        expected: u64,
        timeout_nanos: Option<u64>,
    ) -> Option<u32> {
        let mut state = self.lock();
        let bytes = state.bytes.get(start..start + size)?;
        if read_bits(bytes, size) != expected {
            return Some(1);
        }
        let id = state.waiters.enqueue(start as u64);
        let mut remaining = timeout_nanos.map(std::time::Duration::from_nanos);
        loop {
            if state.waiters.is_woken(id) {
                state.waiters.remove(id);
                return Some(0);
            }
            match remaining {
                None => {
                    state = self
                        .core
                        .waiters_cv
                        .wait(state)
                        .unwrap_or_else(|err| err.into_inner());
                }
                Some(left) => {
                    if left.is_zero() {
                        state.waiters.remove(id);
                        return Some(2);
                    }
                    let step = left.min(MAX_WAIT_STEP);
                    let started = std::time::Instant::now();
                    let (guard, _) = self
                        .core
                        .waiters_cv
                        .wait_timeout(state, step)
                        .unwrap_or_else(|err| err.into_inner());
                    state = guard;
                    remaining = Some(left.saturating_sub(started.elapsed()));
                }
            }
        }
    }

    /// `memory.atomic.notify`: mark up to `count` waiters at `start` in FIFO
    /// order and return how many were marked. A count of zero wakes nobody.
    fn atomic_notify(&self, start: usize, count: u32) -> u32 {
        let mut state = self.lock();
        let woken = state.waiters.notify(start as u64, count);
        if woken > 0 {
            self.core.waiters_cv.notify_all();
        }
        woken
    }
}

/// Upper bound on one condition-variable wait step. Recomputing the remaining
/// time keeps an `i64` nanosecond timeout exact without forming an absolute
/// deadline that could overflow the platform clock.
const MAX_WAIT_STEP: std::time::Duration = std::time::Duration::from_hours(24);

fn bits_mask(size: usize) -> u64 {
    match size {
        1 => 0xFF,
        2 => 0xFFFF,
        4 => 0xFFFF_FFFF,
        _ => u64::MAX,
    }
}

fn read_bits(bytes: &[u8], size: usize) -> u64 {
    match size {
        1 => u64::from(*bytes.first().unwrap_or(&0)),
        2 => u64::from(read_u16(bytes).unwrap_or(0)),
        4 => u64::from(read_u32(bytes).unwrap_or(0)),
        _ => read_u64(bytes).unwrap_or(0),
    }
}

#[derive(Debug)]
enum TableSlots {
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

    fn borrow(&self) -> std::cell::Ref<'_, Vec<Value>> {
        self.inner.borrow()
    }

    fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<Value>> {
        self.inner.borrow_mut()
    }
}

#[derive(Debug)]
pub(crate) struct TableInstance {
    slots: TableSlots,
    maximum: Option<u64>,
    nullable: bool,
    /// Memory64-style 64-bit index type: operands and sizes are `i64`.
    table64: bool,
}

impl TableInstance {
    fn len(&self) -> usize {
        self.slots.len()
    }

    fn kind(&self) -> ElemKind {
        self.slots.kind()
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
    Wasm { env: usize, index: usize },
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

    fn table_instance(&self, env: usize, index: u32) -> Result<SharedTable, Error> {
        self.env(env)?
            .tables
            .get(to_index(index)?)
            .cloned()
            .ok_or(Error::broken("table"))
    }

    fn table_func(&self, env: usize, table: u32, index: u64) -> Result<u32, Error> {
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
    fn table_get(&self, env: usize, table: u32, index: u64) -> Result<Value, Error> {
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

    fn write_func(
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

    fn write_extern(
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
    fn write_refs(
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

    /// Wasm frames live on `activations`, not the Rust call stack, so a deep
    /// guest recursion traps instead of aborting the process.
    fn call(&mut self, index: u32, args: Vec<Value>) -> Result<Vec<Value>, Error> {
        let mut activations = Vec::new();
        if let Some(done) = self.link(&mut activations, index, args)? {
            return Ok(done);
        }
        /// One `resume` boundary: `base` is the activation count below the
        /// continuation's frames, and `handlers` is the resume instruction's
        /// `on` table snapshot.
        struct Boundary {
            base: usize,
            handlers: Vec<crate::validate::ResumeHandler>,
        }
        let mut boundaries: Vec<Boundary> = Vec::new();
        loop {
            if self.try_osr_step(&mut activations) {
                continue;
            }
            let flow = {
                let frame = activations.last_mut().ok_or(Error::broken("call"))?;
                let env = frame.env;
                let func = frame.func;
                let op = self.op_at(env, func, frame.pc)?;
                frame.pc += 1;
                match self.step(
                    env,
                    func,
                    op,
                    &mut frame.pc,
                    &mut frame.stack,
                    &mut frame.ctrls,
                    &mut frame.locals,
                ) {
                    Ok(flow) => flow,
                    Err(error) if matches!(error, Error::Trap(Trap::UncaughtException)) => {
                        let mut uncaught = error;
                        loop {
                            activations.pop();
                            // A continuation whose frames unwind below a
                            // resume boundary is gone; its boundary must not
                            // route later suspensions.
                            if boundaries
                                .last()
                                .is_some_and(|b| b.base == activations.len())
                            {
                                boundaries.pop();
                            }
                            let Some(parent) = activations.last_mut() else {
                                self.pending_exception = None;
                                return Err(uncaught);
                            };
                            let Some((tag, args, exn)) = self.pending_exception.take() else {
                                return Err(uncaught);
                            };
                            let penv = parent.env;
                            let pfunc = parent.func;
                            match self.dispatch_exception(
                                penv,
                                pfunc,
                                tag,
                                args,
                                exn,
                                &mut parent.pc,
                                &mut parent.stack,
                                &mut parent.ctrls,
                            ) {
                                Ok(()) => break Flow::Next,
                                Err(again)
                                    if matches!(again, Error::Trap(Trap::UncaughtException)) =>
                                {
                                    uncaught = again;
                                }
                                Err(other) => {
                                    self.pending_exception = None;
                                    return Err(other);
                                }
                            }
                        }
                    }
                    Err(error) => return Err(error),
                }
            };
            let tail = matches!(flow, Flow::ReturnCall(_, _));
            // For `resume_throw` the tag is module-local and resolves against
            // the resumer instance; for `resume_throw_ref` it is already a
            // store-level identity carried by the exception object.
            let (throw_payload, throw_resolved) = match &flow {
                Flow::ResumeThrow {
                    tag,
                    args,
                    resolved,
                    ..
                } => (Some((*tag, args.clone())), *resolved),
                _ => (None, false),
            };
            match flow {
                Flow::Next => {}
                Flow::Done(values) => {
                    activations.pop();
                    if boundaries
                        .last()
                        .is_some_and(|b| b.base == activations.len())
                    {
                        boundaries.pop();
                    }
                    match activations.last_mut() {
                        None => return Ok(values),
                        Some(parent) => parent.stack.extend(values),
                    }
                }
                Flow::Call(callee, callee_args) | Flow::ReturnCall(callee, callee_args) => {
                    if tail {
                        activations.pop().ok_or(Error::broken("call"))?;
                    }
                    if let Some(done) = self.link(&mut activations, callee, callee_args)? {
                        return Ok(done);
                    }
                }
                Flow::Resume {
                    cont,
                    args: resume_args,
                    handler_start,
                    handler_len,
                }
                | Flow::ResumeThrow {
                    cont,
                    args: resume_args,
                    handler_start,
                    handler_len,
                    ..
                } => {
                    let Value::ContRef(Some(cont_id)) = cont else {
                        return Err(Trap::NullContinuation.into());
                    };
                    let frame_env = activations
                        .last()
                        .map(|a| (a.env, a.func))
                        .ok_or(Error::broken("resume"))?;
                    let body = self.body(frame_env.0, frame_env.1)?;
                    let start = to_index(handler_start)?;
                    let end = start
                        .checked_add(to_index(handler_len)?)
                        .ok_or(Error::broken("resume handlers"))?;
                    let handlers = body
                        .resume_handlers
                        .get(start..end)
                        .ok_or(Error::broken("resume handlers"))?
                        .iter()
                        .map(|handler| {
                            let resolve = |tag| self.tag_identity(frame_env.0, tag);
                            match *handler {
                                crate::validate::ResumeHandler::Tag { tag, label } => {
                                    Ok(crate::validate::ResumeHandler::Tag {
                                        tag: resolve(tag)?,
                                        label,
                                    })
                                }
                                crate::validate::ResumeHandler::Switch { tag } => {
                                    Ok(crate::validate::ResumeHandler::Switch {
                                        tag: resolve(tag)?,
                                    })
                                }
                            }
                        })
                        .collect::<Result<Vec<_>, Error>>()?;
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(cont_id)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    let captured = std::mem::take(&mut cont_obj.frames);
                    let fresh = cont_obj.fresh.take();
                    let bound = std::mem::take(&mut cont_obj.bound);
                    let captured_boundaries = std::mem::take(&mut cont_obj.boundaries);
                    boundaries.push(Boundary {
                        base: activations.len(),
                        handlers,
                    });
                    if let Some((func_addr, _)) = fresh {
                        // For `resume_throw` the operand values form the
                        // exception payload, never function arguments; the
                        // frame's parameters are immaterial because injection
                        // preempts the first instruction.
                        let all_args = if throw_payload.is_some() {
                            Vec::new()
                        } else {
                            let mut all_args = bound;
                            all_args.extend(resume_args);
                            all_args
                        };
                        let depth_before = activations.len();
                        if let Some(done) = self.link(&mut activations, func_addr, all_args)? {
                            return Ok(done);
                        }
                        if activations.len() == depth_before {
                            // A host-function continuation completes
                            // synchronously: it can never suspend, so its
                            // boundary is inert and must not misroute later
                            // suspensions.
                            boundaries.pop();
                        }
                    } else {
                        let frame_base = activations.len();
                        for frame in captured {
                            activations.push(frame);
                        }
                        for (offset, handlers) in captured_boundaries {
                            boundaries.push(Boundary {
                                base: frame_base + offset,
                                handlers,
                            });
                        }
                        boundaries.sort_by_key(|b| b.base);
                        let top = activations.last_mut().ok_or(Error::broken("resume"))?;
                        if throw_payload.is_none() {
                            for value in bound {
                                top.stack.push(value);
                            }
                            top.stack.extend(resume_args);
                        }
                    }
                    if let Some((tag, payload)) = throw_payload {
                        // Inject the exception as though the continuation's
                        // innermost frame threw it, then unwind across frames
                        // and resume boundaries exactly like a natural throw.
                        let tag = if throw_resolved {
                            tag
                        } else {
                            self.tag_identity(frame_env.0, tag)?
                        };
                        let mut caught = false;
                        let innermost = activations
                            .last_mut()
                            .ok_or(Error::broken("resume throw"))?;
                        let env = innermost.env;
                        let func = innermost.func;
                        if self
                            .dispatch_exception(
                                env,
                                func,
                                tag,
                                payload.clone(),
                                None,
                                &mut innermost.pc,
                                &mut innermost.stack,
                                &mut innermost.ctrls,
                            )
                            .is_ok()
                        {
                            caught = true;
                        }
                        while !caught {
                            activations.pop();
                            if boundaries
                                .last()
                                .is_some_and(|b| b.base == activations.len())
                            {
                                boundaries.pop();
                            }
                            let Some(parent) = activations.last_mut() else {
                                self.pending_exception = None;
                                return Err(Trap::UncaughtException.into());
                            };
                            self.pending_exception = Some((tag, payload.clone(), None));
                            let Some((ptag, pargs, pexn)) = self.pending_exception.take() else {
                                return Err(Trap::UncaughtException.into());
                            };
                            let penv = parent.env;
                            let pfunc = parent.func;
                            if self
                                .dispatch_exception(
                                    penv,
                                    pfunc,
                                    ptag,
                                    pargs,
                                    pexn,
                                    &mut parent.pc,
                                    &mut parent.stack,
                                    &mut parent.ctrls,
                                )
                                .is_ok()
                            {
                                caught = true;
                            }
                        }
                        self.pending_exception = None;
                    }
                }
                Flow::Suspend {
                    tag,
                    args: sus_args,
                } => {
                    // Find the innermost boundary handling this tag with an
                    // on-label handler. Switch handlers do not catch plain
                    // suspensions; unmatched boundaries are captured into the
                    // continuation along with their frames.
                    let mut handling = None;
                    for (position, boundary) in boundaries.iter().enumerate().rev() {
                        if boundary
                            .handlers
                            .iter()
                            .any(|h| matches!(h, crate::validate::ResumeHandler::Tag { tag: t, .. } if *t == tag))
                        {
                            handling = Some(position);
                            break;
                        }
                    }
                    let Some(position) = handling else {
                        return Err(Trap::UnhandledSuspension.into());
                    };
                    let base = boundaries[position].base;
                    // Capture every frame above the boundary into a fresh
                    // continuation object.
                    let mut captured = Vec::new();
                    while activations.len() > base {
                        captured.push(activations.pop().ok_or(Error::broken("suspend"))?);
                    }
                    captured.reverse();
                    let inner_boundaries = boundaries[position + 1..]
                        .iter()
                        .map(|b| (b.base - base, b.handlers.clone()))
                        .collect();
                    self.conts.push(Continuation {
                        frames: captured,
                        fresh: None,
                        bound: Vec::new(),
                        boundaries: inner_boundaries,
                    });
                    let new_cont = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                    let handler = boundaries[position]
                        .handlers
                        .iter()
                        .find(|h| matches!(h, crate::validate::ResumeHandler::Tag { tag: t, .. } if *t == tag))
                        .copied()
                        .ok_or(Error::broken("suspend handler"))?;
                    boundaries.truncate(position + 1);
                    boundaries.pop();
                    match handler {
                        crate::validate::ResumeHandler::Tag { label, .. } => {
                            let parent = activations.last_mut().ok_or(Error::broken("suspend"))?;
                            parent.stack.extend(sus_args);
                            parent.stack.push(Value::ContRef(Some(new_cont)));
                            jump(label, &mut parent.stack, &mut parent.ctrls, &mut parent.pc)?;
                        }
                        crate::validate::ResumeHandler::Switch { .. } => {
                            return Err(Trap::UnhandledSuspension.into());
                        }
                    }
                }
                Flow::Switch {
                    cont,
                    tag,
                    args: mut switch_args,
                } => {
                    // Tail-transfer. A switch suspension travels outward like
                    // a plain suspension but is caught only by on-switch
                    // handlers. At the handling boundary the switching
                    // computation's frames are captured and passed to the
                    // target, which resumes under the same prompt — the
                    // boundary is not consumed.
                    let Value::ContRef(Some(target_id)) = cont else {
                        return Err(Trap::NullContinuation.into());
                    };
                    let mut handling = None;
                    for (position, boundary) in boundaries.iter().enumerate().rev() {
                        if boundary
                            .handlers
                            .iter()
                            .any(|h| matches!(h, crate::validate::ResumeHandler::Switch { tag: t } if *t == tag))
                        {
                            handling = Some(position);
                            break;
                        }
                    }
                    let Some(position) = handling else {
                        return Err(Trap::UnhandledSuspension.into());
                    };
                    let base = boundaries[position].base;
                    let mut captured = Vec::new();
                    while activations.len() > base {
                        captured.push(activations.pop().ok_or(Error::broken("switch"))?);
                    }
                    captured.reverse();
                    let inner_boundaries: Vec<(usize, Vec<crate::validate::ResumeHandler>)> =
                        boundaries[position + 1..]
                            .iter()
                            .map(|b| (b.base - base, b.handlers.clone()))
                            .collect();
                    self.conts.push(Continuation {
                        frames: captured,
                        fresh: None,
                        bound: Vec::new(),
                        boundaries: inner_boundaries,
                    });
                    let captured_id = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                    // The captured continuation is the final argument: the
                    // last parameter slot of the target's type.
                    switch_args.push(Value::ContRef(Some(captured_id)));
                    // Boundaries deeper than the handling one leave the live
                    // stack with the captured frames; the handling boundary
                    // itself stays live because the target resumes under the
                    // same prompt.
                    boundaries.truncate(position + 1);
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(target_id)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    let captured_frames = std::mem::take(&mut cont_obj.frames);
                    let fresh = cont_obj.fresh.take();
                    let bound = std::mem::take(&mut cont_obj.bound);
                    let captured_boundaries = std::mem::take(&mut cont_obj.boundaries);
                    if let Some((func_addr, _)) = fresh {
                        let mut all_args = bound;
                        all_args.extend(switch_args);
                        if let Some(done) = self.link(&mut activations, func_addr, all_args)? {
                            return Ok(done);
                        }
                    } else {
                        let frame_base = activations.len();
                        for frame in captured_frames {
                            activations.push(frame);
                        }
                        for (offset, handlers) in captured_boundaries {
                            boundaries.push(Boundary {
                                base: frame_base + offset,
                                handlers,
                            });
                        }
                        boundaries.sort_by_key(|b| b.base);
                        let top = activations.last_mut().ok_or(Error::broken("switch"))?;
                        for value in bound {
                            top.stack.push(value);
                        }
                        top.stack.extend(switch_args);
                    }
                }
            }
        }
    }

    fn link(
        &mut self,
        activations: &mut Vec<Activation>,
        index: u32,
        args: Vec<Value>,
    ) -> Result<Option<Vec<Value>>, Error> {
        if activations.len() >= MAX_WASM_ACTIVATIONS {
            return Err(Error::resource("call depth"));
        }
        let at = to_index(index)?;
        let wasm = match self.funcs.get(at).ok_or(Error::broken("function"))?.kind {
            FuncInstKind::Host(_) => None,
            FuncInstKind::Wasm { env, index } => Some((env, index)),
        };
        if let Some((env, wasm_index)) = wasm {
            let mode = self.jit_mode;
            if let Some(env_entry) = self.instances.get_mut(env)
                && let Some(results) = env_entry.jit.try_call(mode, wasm_index, &args)
            {
                return match activations.last_mut() {
                    Some(frame) => {
                        frame.stack.extend(results);
                        Ok(None)
                    }
                    None => Ok(Some(results)),
                };
            }
            activations.push(self.activation(env, wasm_index, args)?);
            return Ok(None);
        }
        let results = self.call_host(at, &args)?;
        match activations.last_mut() {
            Some(frame) => {
                frame.stack.extend(results);
                Ok(None)
            }
            None => Ok(Some(results)),
        }
    }

    fn activation(&self, env: usize, index: usize, args: Vec<Value>) -> Result<Activation, Error> {
        let sig = self.signature(env, index)?;
        let body = self.body(env, index)?;
        let locals = materialize(&self.env(env)?.module.types, &sig, &body.locals, &args)?;
        let end = body
            .ops
            .len()
            .checked_sub(1)
            .ok_or(Error::broken("function"))?;
        let results = u32::try_from(sig.results.len()).map_err(|_| Error::broken("results"))?;
        Ok(Activation {
            env,
            func: index,
            locals,
            stack: Vec::new(),
            ctrls: vec![Frame {
                base: 0,
                branch: results,
                results,
                end,
                restart: None,
                catches: None,
            }],
            pc: 0,
            loop_hits: BTreeMap::new(),
        })
    }

    fn try_osr_step(&mut self, activations: &mut [Activation]) -> bool {
        if self.jit_mode == crate::jit::WasmJitMode::Interpreted {
            return false;
        }
        let Some(frame) = activations.last_mut() else {
            return false;
        };
        let Some(top_ctrl) = frame.ctrls.last() else {
            return false;
        };
        if top_ctrl.restart != Some(frame.pc) || frame.stack.len() != top_ctrl.base {
            return false;
        }
        let Some(env_entry) = self.instances.get_mut(frame.env) else {
            return false;
        };
        if !env_entry.jit.has_loops_in_func(frame.func)
            || !env_entry.jit.is_loop_entry(frame.func, frame.pc)
        {
            return false;
        }
        let hits = frame.loop_hits.entry(frame.pc).or_insert(0);
        if *hits == u32::MAX {
            return false;
        }
        *hits += 1;
        if *hits <= crate::jit::OSR_WARMUP_ITERATIONS {
            return false;
        }
        match env_entry
            .jit
            .run_loop_osr(self.jit_mode, frame.func, frame.pc, &mut frame.locals)
        {
            crate::jit::LoopOsrOutcome::Completed { end_pc } => {
                frame.pc = end_pc;
                true
            }
            crate::jit::LoopOsrOutcome::GuardExit => {
                *hits = u32::MAX;
                false
            }
            crate::jit::LoopOsrOutcome::NotCompiled
            | crate::jit::LoopOsrOutcome::YieldedToInterpreter => false,
        }
    }

    fn call_host(&mut self, index: usize, args: &[Value]) -> Result<Vec<Value>, Error> {
        let sig = self
            .funcs
            .get(index)
            .ok_or(Error::broken("host"))?
            .ty
            .clone();
        let host = match &mut self.funcs.get_mut(index).ok_or(Error::broken("host"))?.kind {
            FuncInstKind::Host(host) => host,
            FuncInstKind::Wasm { .. } => return Err(Error::broken("host")),
        };
        let results = (host.0)(args)?;
        // Host results have no owning instance whose types could resolve
        // indexed composite kinds, so indexed types stay conservative here.
        if results.len() != sig.results.len()
            || results
                .iter()
                .zip(&sig.results)
                .any(|(value, ty)| !fits(&[], *value, *ty))
        {
            return Err(Trap::HostSignature.into());
        }
        Ok(results)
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

    /// Number of leading arguments `cont.bind` consumes for these types.
    fn cont_bind_arity(&self, env: usize, source: u32, target: u32) -> Result<usize, Error> {
        let module_types = &self.env(env)?.module.types;
        let source_func = module_types
            .get(to_index(source)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))?;
        let target_func = module_types
            .get(to_index(target)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))?;
        Ok(source_func.saturating_sub(target_func))
    }

    /// Parameter count of the function type wrapped by continuation type `cont`.
    fn cont_params_len(&self, env: usize, cont: u32) -> Result<usize, Error> {
        let module_types = &self.env(env)?.module.types;
        module_types
            .get(to_index(cont)?)
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Cont(func) => Some(*func),
                _ => None,
            })
            .and_then(|func| module_types.get(to_index(func).ok()?))
            .and_then(|ty| match &ty.composite {
                crate::types::Composite::Func(func) => Some(func.params.len()),
                _ => None,
            })
            .ok_or(Error::broken("cont type"))
    }

    fn step(
        &mut self,
        env: usize,
        func_index: usize,
        op: Op,
        pc: &mut usize,
        stack: &mut Vec<Value>,
        ctrls: &mut Vec<Frame>,
        locals: &mut [Value],
    ) -> Result<Flow, Error> {
        match op {
            Op::ContNew(type_index) => {
                let func = match pop(stack)? {
                    Value::FuncRef(func) => func,
                    _ => return Err(Error::broken("funcref operand")),
                };
                let Some(func) = func else {
                    return Err(Trap::NullFunctionReference.into());
                };
                let _ = type_index;
                self.conts.push(Continuation {
                    frames: Vec::new(),
                    fresh: Some((func, Vec::new())),
                    bound: Vec::new(),
                    boundaries: Vec::new(),
                });
                let index = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                stack.push(Value::ContRef(Some(index)));
                return Ok(Flow::Next);
            }
            Op::ContBind(source, target) => {
                let params = self.cont_bind_arity(env, source, target)?;
                let cont = pop_contref(stack)?;
                let bind_args = pop_args(stack, params)?;
                let Some(cont) = cont else {
                    return Err(Trap::NullContinuation.into());
                };
                let (frames, fresh, mut prior, prior_boundaries) = {
                    let cont_obj = self
                        .conts
                        .get_mut(to_index(cont)?)
                        .ok_or(Error::broken("continuation"))?;
                    if cont_obj.frames.is_empty() && cont_obj.fresh.is_none() {
                        return Err(Trap::ContinuationConsumed.into());
                    }
                    (
                        std::mem::take(&mut cont_obj.frames),
                        cont_obj.fresh.take(),
                        std::mem::take(&mut cont_obj.bound),
                        std::mem::take(&mut cont_obj.boundaries),
                    )
                };
                prior.extend(bind_args);
                self.conts.push(Continuation {
                    frames,
                    fresh,
                    bound: prior,
                    boundaries: prior_boundaries,
                });
                let index = u32::try_from(self.conts.len() - 1).unwrap_or(u32::MAX);
                stack.push(Value::ContRef(Some(index)));
                return Ok(Flow::Next);
            }
            Op::Suspend(tag) => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(tag)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let args = pop_args(stack, sig.params.len())?;
                let tag = self.tag_identity(env, tag)?;
                return Ok(Flow::Suspend { tag, args });
            }
            Op::Resume {
                cont,
                handler_start,
                handler_len,
            } => {
                let params = self.cont_params_len(env, cont)?;
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, params)?;
                return Ok(Flow::Resume {
                    cont: Value::ContRef(reference),
                    args,
                    handler_start,
                    handler_len,
                });
            }
            Op::ResumeThrow {
                cont,
                tag,
                handler_start,
                handler_len,
            } => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(tag)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, sig.params.len())?;
                let _ = cont;
                return Ok(Flow::ResumeThrow {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                    handler_start,
                    handler_len,
                    resolved: false,
                });
            }
            Op::ResumeThrowRef {
                cont,
                handler_start,
                handler_len,
            } => {
                let reference = pop_contref(stack)?;
                let exn = pop_exnref(stack)?;
                let Some(exn) = exn else {
                    return Err(Trap::NullReference.into());
                };
                let exception =
                    &self.exceptions[to_index(exn).map_err(|_| Error::broken("exnref"))?];
                let tag = exception.tag;
                let args = exception.payload.clone();
                let _ = cont;
                return Ok(Flow::ResumeThrow {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                    handler_start,
                    handler_len,
                    resolved: true,
                });
            }
            Op::Switch(cont, tag) => {
                // The final parameter slot is filled implicitly by the
                // captured current continuation; explicit operands are the
                // leading arguments only.
                let params = self.cont_params_len(env, cont)?.saturating_sub(1);
                let reference = pop_contref(stack)?;
                let args = pop_args(stack, params)?;
                let tag = self.tag_identity(env, tag)?;
                return Ok(Flow::Switch {
                    cont: Value::ContRef(reference),
                    tag,
                    args,
                });
            }
            Op::Unreachable => return Err(Trap::Unreachable.into()),
            Op::Throw(index) => {
                let type_index = self
                    .env(env)?
                    .module
                    .tags
                    .get(to_index(index)?)
                    .copied()
                    .ok_or(Error::broken("tag"))?;
                let sig = self
                    .func_type_at(env, type_index)
                    .map_err(|_| Error::broken("tag"))?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("throw"));
                }
                let tag = self.tag_identity(env, index)?;
                self.dispatch_exception(env, func_index, tag, args, None, pc, stack, ctrls)?;
            }
            Op::ThrowRef => {
                let Some(exn) = pop_exnref(stack)? else {
                    return Err(Trap::NullReference.into());
                };
                let (tag, args) = {
                    let exception = self
                        .exceptions
                        .get(to_index(exn)?)
                        .ok_or(Error::broken("exception"))?;
                    (exception.tag, exception.payload.clone())
                };
                self.dispatch_exception(env, func_index, tag, args, Some(exn), pc, stack, ctrls)?;
            }
            Op::Nop | Op::Else => {
                if matches!(op, Op::Else) {
                    let end = ctrls.last().ok_or(Error::broken("control"))?.end;
                    *pc = end;
                }
            }
            Op::Block {
                params,
                results,
                end,
            } => enter(stack, ctrls, params, results, end, None, None)?,
            Op::Loop {
                params,
                results,
                end,
            } => {
                enter(stack, ctrls, params, results, end, Some(*pc), None)?;
            }
            Op::If {
                params,
                results,
                else_at,
                end,
                has_else,
            } => {
                let cond = pop_i32(stack)?;
                enter(stack, ctrls, params, results, end, None, None)?;
                if cond == 0 {
                    *pc = if has_else {
                        to_index(else_at)?.saturating_add(1)
                    } else {
                        to_index(end)?
                    };
                }
            }
            Op::TryTable {
                params,
                results,
                end,
                catch_start,
                catch_len,
            } => enter(
                stack,
                ctrls,
                params,
                results,
                end,
                None,
                Some((catch_start, catch_len)),
            )?,
            Op::End => {
                return Ok(match end_frame(stack, ctrls)? {
                    Some(values) => Flow::Done(values),
                    None => Flow::Next,
                });
            }
            Op::Br(label) => jump(label, stack, ctrls, pc)?,
            Op::BrIf(label) => {
                if pop_i32(stack)? != 0 {
                    jump(label, stack, ctrls, pc)?;
                }
            }
            Op::BrOnCast {
                label,
                rt2_nullable,
                rt2_heap,
                fail,
            } => {
                // The reference stays on the stack in both outcomes: taken
                // branches carry it as the final label operand, and the
                // fallthrough keeps it for the narrowed continuation.
                let value = *stack.last().ok_or(Error::broken("stack"))?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let matches_target =
                    self.ref_type_matches(env, &value, rt2_heap)? || (rt2_nullable && is_null);
                if matches_target != fail {
                    jump(label, stack, ctrls, pc)?;
                }
            }
            Op::BrOnNull(label) => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => jump(label, stack, ctrls, pc)?,
                other => push_heap_ref(stack, other),
            },
            Op::BrOnNonNull(label) => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => {}
                other => {
                    push_heap_ref(stack, other);
                    jump(label, stack, ctrls, pc)?;
                }
            },
            Op::BrTable {
                start,
                len,
                default,
            } => {
                let index = pop_i32(stack)?;
                let label = self.branch_label(env, func_index, start, len, default, index)?;
                jump(label, stack, ctrls, pc)?;
            }
            Op::Return => {
                let depth = u32::try_from(ctrls.len().saturating_sub(1))
                    .map_err(|_| Error::broken("return"))?;
                jump(depth, stack, ctrls, pc)?;
            }
            Op::Call(index) => {
                let sig = self.signature(env, to_index(index)?)?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCall(index) => {
                let sig = self.signature(env, to_index(index)?)?;
                let args = pop_args(stack, sig.params.len())?;
                if args
                    .iter()
                    .zip(&sig.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::CallIndirect {
                type_index,
                table_index,
            } => {
                let index = pop_addr(stack)?;
                let expected = self.func_type_at(env, type_index)?;
                let args = pop_args(stack, expected.params.len())?;
                if args
                    .iter()
                    .zip(&expected.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = self.table_func(env, table_index, index)?;
                if !self.canon_key_subtype(func, env, type_index)? {
                    return Err(Trap::IndirectCallTypeMismatch.into());
                }
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCallIndirect {
                type_index,
                table_index,
            } => {
                let index = pop_addr(stack)?;
                let expected = self.func_type_at(env, type_index)?;
                let args = pop_args(stack, expected.params.len())?;
                if args
                    .iter()
                    .zip(&expected.params)
                    .any(|(value, ty)| !self.fits_env(env, *value, *ty))
                {
                    return Err(Error::broken("call"));
                }
                let func = self.table_func(env, table_index, index)?;
                if self.func_canon_key(func)? != self.type_canon_key(env, type_index)? {
                    return Err(Trap::IndirectCallTypeMismatch.into());
                }
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::CallRef { type_index } => {
                let (func, args) = self.resolve_call_ref(env, stack, type_index)?;
                return Ok(Flow::Call(func, args));
            }
            Op::ReturnCallRef { type_index } => {
                let (func, args) = self.resolve_call_ref(env, stack, type_index)?;
                return Ok(Flow::ReturnCall(func, args));
            }
            Op::TableSize(table) => {
                let shared = self.table_instance(env, table)?;
                let table_ref = shared.borrow();
                let len = u64::try_from(table_ref.len()).map_err(|_| Error::broken("table"))?;
                if table_ref.table64 {
                    stack.push(Value::I64(len));
                } else {
                    stack.push(Value::I32(
                        u32::try_from(len).map_err(|_| Error::broken("table"))?,
                    ));
                }
            }
            Op::TableInit { elem, table } => self.table_init(env, stack, elem, table)?,
            Op::TableCopy { dst, src } => self.table_copy(env, stack, dst, src)?,
            Op::TableGrow(table) => self.table_grow(env, stack, table)?,
            Op::TableFill(table) => self.table_fill(env, stack, table)?,
            Op::TableGet(table) => {
                let index = pop_addr(stack)?;
                stack.push(self.table_get(env, table, index)?);
            }
            Op::TableSet(table) => {
                let nullable = self.table_nullable(env, table)?;
                let kind = self.table_instance(env, table)?.borrow().kind();
                match kind {
                    ElemKind::Func => {
                        let value = pop_funcref(stack)?;
                        reject_null_write(nullable, value.is_some())?;
                        let index = pop_addr(stack)?;
                        self.write_func(env, table, index, value)?;
                    }
                    ElemKind::Extern => {
                        let value = pop_externref(stack)?;
                        reject_null_write(nullable, value.is_some())?;
                        let index = pop_addr(stack)?;
                        self.write_extern(env, table, index, value)?;
                    }
                    ElemKind::Refs => {
                        let value = pop(stack)?;
                        if !matches!(
                            value,
                            Value::NullRef(_)
                                | Value::I31Ref(_)
                                | Value::StructRef(_)
                                | Value::ArrayRef(_)
                                | Value::ExnRef(_)
                                | Value::ContRef(_)
                                | Value::ExternRef(_)
                                | Value::FuncRef(_)
                        ) {
                            return Err(Error::broken("table"));
                        }
                        reject_null_write(nullable, !ref_is_null(&value))?;
                        let index = pop_addr(stack)?;
                        self.write_refs(env, table, index, value)?;
                    }
                }
            }
            Op::RefNull => stack.push(Value::FuncRef(None)),
            Op::RefNullExn => stack.push(Value::ExnRef(None)),
            Op::RefNullExtern => stack.push(Value::ExternRef(None)),
            Op::RefNullTyped(heap) => stack.push(Value::NullRef(heap)),
            Op::RefIsNull => {
                let null = match pop_heap_ref(stack)? {
                    HeapRef::Func(func) => func.is_none(),
                    HeapRef::Exn(exn) => exn.is_none(),
                    HeapRef::Extern(reference) => reference.is_none(),
                    HeapRef::Null(_) => true,
                    HeapRef::I31(_) | HeapRef::Struct(_) | HeapRef::Array(_) => false,
                };
                stack.push(Value::I32(u32::from(null)));
            }
            Op::RefAsNonNull => match pop_heap_ref(stack)? {
                HeapRef::Func(None)
                | HeapRef::Exn(None)
                | HeapRef::Extern(None)
                | HeapRef::Null(_) => {
                    return Err(Trap::NullReference.into());
                }
                other => push_heap_ref(stack, other),
            },
            Op::RefI31 => {
                let bits = pop_i32(stack)?;
                stack.push(Value::I31Ref(bits & 0x7FFF_FFFF));
            }
            Op::I31Get { signed } => match pop_heap_ref(stack)? {
                HeapRef::I31(bits) => {
                    let value = if signed {
                        ((bits << 1).cast_signed() >> 1).cast_unsigned()
                    } else {
                        bits
                    };
                    stack.push(Value::I32(value));
                }
                HeapRef::Func(_)
                | HeapRef::Exn(_)
                | HeapRef::Extern(_)
                | HeapRef::Struct(_)
                | HeapRef::Array(_) => {
                    return Err(Error::broken("i31 operand"));
                }
                HeapRef::Null(_) => return Err(Trap::NullI31Reference.into()),
            },
            Op::StructNew(type_index) => {
                let fields = self.struct_field_types(env, type_index)?;
                let mut values = Vec::with_capacity(fields.len());
                for _ in &fields {
                    values.push(pop(stack)?);
                }
                values.reverse();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_struct(key, values)?;
                stack.push(Value::StructRef(index));
            }
            Op::StructNewDefault(type_index) => {
                let fields = self.struct_field_types(env, type_index)?;
                let values = fields
                    .iter()
                    .map(|field| default_storage_value(field.storage))
                    .collect();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_struct(key, values)?;
                stack.push(Value::StructRef(index));
            }
            Op::StructGet {
                type_index,
                field,
                sign,
            } => {
                let fields = self.struct_field_types(env, type_index)?;
                let index = match pop_heap_ref(stack)? {
                    HeapRef::Struct(index) => index,
                    HeapRef::Null(_) => return Err(Trap::NullStructReference.into()),
                    _ => return Err(Error::broken("struct operand")),
                };
                let storage = fields
                    .get(to_index(field)?)
                    .ok_or(Error::broken("struct field"))?
                    .storage;
                let value = self.struct_field(index, to_index(field)?)?;
                let value = match (sign, storage) {
                    (Some(true), crate::types::StorageType::I8) => unpacked_packed(value, 8, true)?,
                    (Some(false), crate::types::StorageType::I8) => {
                        unpacked_packed(value, 8, false)?
                    }
                    (Some(true), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, true)?
                    }
                    (Some(false), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, false)?
                    }
                    _ => value,
                };
                stack.push(value);
            }
            Op::StructSet { type_index, field } => {
                let fields = self.struct_field_types(env, type_index)?;
                let storage = fields
                    .get(to_index(field)?)
                    .ok_or(Error::broken("struct field"))?
                    .storage;
                let value = pop(stack)?;
                let _ = storage;
                let index = match pop_heap_ref(stack)? {
                    HeapRef::Struct(index) => index,
                    HeapRef::Null(_) => return Err(Trap::NullStructReference.into()),
                    _ => return Err(Error::broken("struct operand")),
                };
                self.set_struct_field(index, to_index(field)?, value)?;
            }
            Op::ArrayNew(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let init = pop(stack)?;
                let elements = vec![init; to_index(length)?];
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewDefault(type_index) => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let elements = vec![default_storage_value(storage); to_index(length)?];
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewFixed { type_index, count } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let mut elements = Vec::with_capacity(to_index(count)?);
                for _ in 0..count {
                    elements.push(pop(stack)?);
                }
                elements.reverse();
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, elements)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayGet { type_index, sign } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let index = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                if index >= length {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let value = self.array_elem(array, to_index(index)?)?;
                let value = match (sign, storage) {
                    (Some(true), crate::types::StorageType::I8) => unpacked_packed(value, 8, true)?,
                    (Some(false), crate::types::StorageType::I8) => {
                        unpacked_packed(value, 8, false)?
                    }
                    (Some(true), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, true)?
                    }
                    (Some(false), crate::types::StorageType::I16) => {
                        unpacked_packed(value, 16, false)?
                    }
                    _ => value,
                };
                stack.push(value);
            }
            Op::ArraySet(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let value = pop(stack)?;
                let index = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                if index >= length {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                self.set_array_elem(array, to_index(index)?, value)?;
            }
            Op::ArrayLen => {
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let length = self.array_len(array)?;
                stack.push(Value::I32(length));
            }
            Op::ArrayNewData { type_index, data } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let values = self.read_data_elements(env, data, offset, length, storage)?;
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, values)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayNewElem { type_index, elem } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let seg_len = self.elem_segment_len(env, elem)?;
                let end = u64::from(offset) + u64::from(length);
                if end > u64::try_from(seg_len).map_err(|_| Error::broken("element"))? {
                    return Err(Trap::OutOfBoundsTable.into());
                }
                let mut values = Vec::with_capacity(to_index(length)?);
                for item in 0..length {
                    values.push(self.elem_segment_value(env, elem, offset + item)?);
                }
                let key = self.type_key(env, type_index)?;
                let index = self.alloc_array(key, values)?;
                stack.push(Value::ArrayRef(index));
            }
            Op::ArrayFill(type_index) => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let value = pop(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                for slot in start..start + length {
                    self.set_array_elem(array, to_index(slot)?, value)?;
                }
            }
            Op::ArrayCopy { dst, src: _ } => {
                let _ = self.array_elem_storage(env, dst)?;
                let length = pop_i32(stack)?;
                let src_index = pop_i32(stack)?;
                let src_array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let dst_index = pop_i32(stack)?;
                let dst_array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let src_len = self.array_len(src_array)?;
                let dst_len = self.array_len(dst_array)?;
                let src_end = u64::from(src_index) + u64::from(length);
                let dst_end = u64::from(dst_index) + u64::from(length);
                if src_end > u64::from(src_len) || dst_end > u64::from(dst_len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                // Snapshot the source range first so overlapping copies behave
                // exactly like upstream's element-wise ordered copy.
                let mut snapshot = Vec::with_capacity(to_index(length)?);
                for item in 0..length {
                    snapshot.push(self.array_elem(src_array, to_index(src_index + item)?)?);
                }
                for (offset, value) in snapshot.into_iter().enumerate() {
                    self.set_array_elem(dst_array, to_index(dst_index)? + offset, value)?;
                }
            }
            Op::ArrayInitData { type_index, data } => {
                let storage = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let values = self.read_data_elements(env, data, offset, length, storage)?;
                for (slot, value) in values.into_iter().enumerate() {
                    self.set_array_elem(array, to_index(start)? + slot, value)?;
                }
            }
            Op::ArrayInitElem { type_index, elem } => {
                let _ = self.array_elem_storage(env, type_index)?;
                let length = pop_i32(stack)?;
                let offset = pop_i32(stack)?;
                let start = pop_i32(stack)?;
                let array = match pop_heap_ref(stack)? {
                    HeapRef::Array(array) => array,
                    HeapRef::Null(_) => return Err(Trap::NullArrayReference.into()),
                    _ => return Err(Error::broken("array operand")),
                };
                let len = self.array_len(array)?;
                let end = u64::from(start) + u64::from(length);
                if end > u64::from(len) {
                    return Err(Trap::OutOfBoundsArray.into());
                }
                let seg_len = self.elem_segment_len(env, elem)?;
                let seg_end = u64::from(offset) + u64::from(length);
                if seg_end > u64::try_from(seg_len).map_err(|_| Error::broken("element"))? {
                    return Err(Trap::OutOfBoundsTable.into());
                }
                for item in 0..length {
                    let value = self.elem_segment_value(env, elem, offset + item)?;
                    self.set_array_elem(array, to_index(start + item)?, value)?;
                }
            }
            // Non-null values carry one uniform reference representation across
            // the extern and any hierarchies, but nulls are hierarchy-tagged,
            // so the conversions re-tag only null representations.
            Op::AnyConvertExtern => {
                // Interned identities restore their original object, so a
                // round trip through the extern hierarchy preserves identity.
                let restore = match stack.last() {
                    Some(Value::ExternRef(None)) => {
                        Some(Value::NullRef(crate::types::AbstractHeap::None))
                    }
                    Some(Value::ExternRef(Some(id))) => match self.extern_object(*id) {
                        Some(InternedObject::Struct(index)) => Some(Value::StructRef(index)),
                        Some(InternedObject::Array(index)) => Some(Value::ArrayRef(index)),
                        Some(InternedObject::I31(bits)) => Some(Value::I31Ref(bits)),
                        None => None,
                    },
                    _ => None,
                };
                if let Some(value) = restore {
                    *stack.last_mut().ok_or(Error::broken("convert"))? = value;
                }
            }
            Op::ExternConvertAny => {
                let convert = match stack.last() {
                    Some(Value::NullRef(_)) => Some(Value::ExternRef(None)),
                    Some(Value::StructRef(index)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::Struct(*index))?,
                    ))),
                    Some(Value::ArrayRef(index)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::Array(*index))?,
                    ))),
                    Some(Value::I31Ref(bits)) => Some(Value::ExternRef(Some(
                        self.intern_extern(InternedObject::I31(*bits))?,
                    ))),
                    _ => None,
                };
                if let Some(value) = convert {
                    *stack.last_mut().ok_or(Error::broken("convert"))? = value;
                }
            }
            Op::RefTest { nullable, heap } => {
                let value = pop(stack)?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let result = self.ref_type_matches(env, &value, heap)? || (nullable && is_null);
                stack.push(Value::I32(u32::from(result)));
            }
            Op::RefCast { nullable, heap } => {
                let value = pop(stack)?;
                let is_null = matches!(
                    value,
                    Value::NullRef(_)
                        | Value::ExternRef(None)
                        | Value::FuncRef(None)
                        | Value::ExnRef(None)
                );
                let result = self.ref_type_matches(env, &value, heap)? || (nullable && is_null);
                if result {
                    stack.push(value);
                } else {
                    return Err(Trap::CastFailure.into());
                }
            }
            Op::RefEq => {
                let right = pop_heap_ref(stack)?;
                let left = pop_heap_ref(stack)?;
                let nonnull = |reference: &HeapRef| match reference {
                    HeapRef::Func(Some(_))
                    | HeapRef::Exn(Some(_))
                    | HeapRef::Extern(Some(_))
                    | HeapRef::I31(_)
                    | HeapRef::Struct(_)
                    | HeapRef::Array(_) => true,
                    HeapRef::Func(None)
                    | HeapRef::Exn(None)
                    | HeapRef::Extern(None)
                    | HeapRef::Null(_) => false,
                };
                let equal = match (&left, &right) {
                    (HeapRef::I31(a), HeapRef::I31(b)) => a == b,
                    (HeapRef::Struct(a), HeapRef::Struct(b)) => a == b,
                    (HeapRef::Array(a), HeapRef::Array(b)) => a == b,
                    _ => !nonnull(&left) && !nonnull(&right),
                };
                stack.push(Value::I32(u32::from(equal)));
            }
            Op::RefFunc(index) => {
                let func = *self
                    .env(env)?
                    .funcs
                    .get(to_index(index)?)
                    .ok_or(Error::broken("function"))?;
                stack.push(Value::FuncRef(Some(func)));
            }
            Op::Drop => {
                pop(stack)?;
            }
            Op::Select => {
                let cond = pop_i32(stack)?;
                let second = pop(stack)?;
                let first = pop(stack)?;
                stack.push(if cond == 0 { second } else { first });
            }
            Op::LocalGet(index) => {
                stack.push(*locals.get(to_index(index)?).ok_or(Error::broken("local"))?)
            }
            Op::LocalSet(index) => {
                let value = pop(stack)?;
                let slot = locals
                    .get_mut(to_index(index)?)
                    .ok_or(Error::broken("local"))?;
                *slot = value;
            }
            Op::LocalTee(index) => {
                let value = *stack.last().ok_or(Error::broken("local"))?;
                let slot = locals
                    .get_mut(to_index(index)?)
                    .ok_or(Error::broken("local"))?;
                *slot = value;
            }
            Op::GlobalGet(index) => {
                stack.push(
                    self.env(env)?
                        .globals
                        .get(to_index(index)?)
                        .ok_or(Error::broken("global"))?
                        .get(),
                );
            }
            Op::GlobalSet(index) => {
                let value = pop(stack)?;
                self.set_global(env, index, value)?;
            }
            Op::Mem { op, mem, offset } => self.memory_op(env, stack, op, mem, offset)?,
            Op::AtomicMem { op, mem, offset } => {
                self.atomic_memory_op(env, stack, op, mem, offset)?
            }
            Op::AtomicWait32 { mem, offset } => self.atomic_wait(env, stack, mem, offset, false)?,
            Op::AtomicWait64 { mem, offset } => self.atomic_wait(env, stack, mem, offset, true)?,
            Op::AtomicNotify { mem, offset } => self.atomic_notify(env, stack, mem, offset)?,
            Op::AtomicFence => {}
            Op::Wide(op) => Self::wide_op(stack, op)?,
            Op::MemorySize(index) => {
                let memory = self
                    .env(env)?
                    .memories
                    .get(to_index(index)?)
                    .ok_or(Error::broken("memory"))?
                    .borrow()
                    .clone();
                if memory.is_memory64() {
                    stack.push(Value::I64(memory.pages()));
                } else {
                    let pages =
                        u32::try_from(memory.pages()).map_err(|_| Error::broken("memory"))?;
                    stack.push(Value::I32(pages));
                }
            }
            Op::MemoryGrow(index) => {
                let memory = self
                    .env(env)?
                    .memories
                    .get(to_index(index)?)
                    .ok_or(Error::broken("memory"))?;
                let memory = memory.borrow();
                let delta = pop_addr(stack)?;
                let result = memory.grow_pages(delta).unwrap_or(u64::MAX);
                if memory.is_memory64() {
                    stack.push(Value::I64(result));
                } else {
                    // Successful growth of an i32 memory never exceeds the
                    // i32 page bound; the u64::MAX failure sentinel truncates
                    // to the u32::MAX failure sentinel exactly.
                    stack.push(Value::I32(u32::try_from(result).unwrap_or(u32::MAX)));
                }
            }
            Op::MemoryFill(index) => self.memory_fill(env, stack, index)?,
            Op::MemoryCopy { dst, src } => self.memory_copy(env, stack, dst, src)?,
            Op::MemoryInit { data, mem } => self.memory_init(env, stack, data, mem)?,
            Op::DataDrop { data } => self.data_drop(env, data)?,
            Op::ElemDrop { elem } => self.elem_drop(env, elem)?,
            Op::I32Const(bits) => stack.push(Value::I32(bits)),
            Op::I64Const(bits) => stack.push(Value::I64(bits)),
            Op::F32Const(bits) => stack.push(Value::F32(bits)),
            Op::F64Const(bits) => stack.push(Value::F64(bits)),
            Op::Unary(width, op) => {
                let value = pop(stack)?;
                stack.push(unary(width, op, value)?);
            }
            Op::Binary(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(binary(width, op, left, right)?);
            }
            Op::Compare(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(Value::I32(compare(width, op, left, right)?));
            }
            Op::FloatUnary(width, op) => {
                let value = pop(stack)?;
                stack.push(float_unary(width, op, value)?);
            }
            Op::FloatBinary(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(float_binary(width, op, left, right)?);
            }
            Op::FloatCompare(width, op) => {
                let right = pop(stack)?;
                let left = pop(stack)?;
                stack.push(Value::I32(float_compare(width, op, left, right)?));
            }
            Op::Convert(op) => {
                let value = pop(stack)?;
                stack.push(convert(op, value)?);
            }
            Op::Simd(op) => self.simd_op(env, stack, op)?,
        }
        Ok(Flow::Next)
    }

    /// Branch to the first handler for `tag` with payload `args`.
    ///
    /// `exn` is the exception a `throw_ref` rethrows. A `catch_ref` or
    /// `catch_all_ref` handler then receives that same exnref. `throw`
    /// passes `None`, and such a handler allocates one exception instead.
    /// A `catch` or `catch_all` allocates nothing. No handler traps.
    fn dispatch_exception(
        &mut self,
        env: usize,
        func_index: usize,
        tag: u32,
        args: Vec<Value>,
        exn: Option<u32>,
        pc: &mut usize,
        stack: &mut Vec<Value>,
        ctrls: &mut Vec<Frame>,
    ) -> Result<(), Error> {
        match self.catch_depth(env, func_index, tag, ctrls)? {
            Some(Caught::Tag(depth)) => {
                stack.extend(args);
                jump(depth, stack, ctrls, pc)?;
            }
            Some(Caught::Ref(depth)) => {
                let exn = match exn {
                    Some(exn) => exn,
                    None => self.store_exception(tag, &args)?,
                };
                stack.extend(args);
                stack.push(Value::ExnRef(Some(exn)));
                jump(depth, stack, ctrls, pc)?;
            }
            Some(Caught::All(depth)) => jump(depth, stack, ctrls, pc)?,
            Some(Caught::AllRef(depth)) => {
                let exn = match exn {
                    Some(exn) => exn,
                    None => self.store_exception(tag, &args)?,
                };
                stack.push(Value::ExnRef(Some(exn)));
                jump(depth, stack, ctrls, pc)?;
            }
            None => {
                self.pending_exception = Some((tag, args, exn));
                return Err(Trap::UncaughtException.into());
            }
        }
        Ok(())
    }

    /// The first handler that takes `tag`, measured from the top frame.
    ///
    /// Inner frames are searched first. Within one `try_table`, source order
    /// wins. A `catch_all` matches every tag and passes no values. A
    /// `catch_ref` passes the parameters and one exnref. A `catch_all_ref`
    /// matches every tag and passes one exnref. The stored label is relative
    /// to that `try_table`.
    fn catch_depth(
        &self,
        env: usize,
        func: usize,
        tag: u32,
        ctrls: &[Frame],
    ) -> Result<Option<Caught>, Error> {
        let body = self.body(env, func)?;
        for (offset, frame) in ctrls.iter().rev().enumerate() {
            let Some((start, len)) = frame.catches else {
                continue;
            };
            let start = to_index(start)?;
            let len = to_index(len)?;
            let end = start.checked_add(len).ok_or(Error::broken("catch"))?;
            let catches = body.catches.get(start..end).ok_or(Error::broken("catch"))?;
            for catch in catches {
                match *catch {
                    Catch::Tag { tag: wanted, label } if self.tag_identity(env, wanted)? == tag => {
                        return Ok(Some(Caught::Tag(handler_depth(offset, label)?)));
                    }
                    Catch::Ref { tag: wanted, label } if self.tag_identity(env, wanted)? == tag => {
                        return Ok(Some(Caught::Ref(handler_depth(offset, label)?)));
                    }
                    Catch::All { label } => {
                        return Ok(Some(Caught::All(handler_depth(offset, label)?)));
                    }
                    Catch::AllRef { label } => {
                        return Ok(Some(Caught::AllRef(handler_depth(offset, label)?)));
                    }
                    Catch::Tag { .. } | Catch::Ref { .. } => {}
                }
            }
        }
        Ok(None)
    }

    fn branch_label(
        &self,
        env: usize,
        func_index: usize,
        start: u32,
        len: u32,
        default: u32,
        index: u32,
    ) -> Result<u32, Error> {
        let body = self.body(env, func_index)?;
        let start = to_index(start)?;
        let len = to_index(len)?;
        let end = start.checked_add(len).ok_or(Error::broken("br_table"))?;
        let labels = body
            .br_table
            .get(start..end)
            .ok_or(Error::broken("br_table"))?;
        Ok(match to_index(index) {
            Ok(slot) => labels.get(slot).copied().unwrap_or(default),
            Err(_) => default,
        })
    }

    fn set_global(&mut self, env: usize, index: u32, value: Value) -> Result<(), Error> {
        let at = to_index(index)?;
        let ty = self
            .env(env)?
            .module
            .globals
            .get(at)
            .ok_or(Error::broken("global"))?
            .ty;
        if !ty.mutable || !self.fits_env(env, value, ty.ty) {
            return Err(Error::broken("global"));
        }
        let slot = self
            .env(env)?
            .globals
            .get(at)
            .ok_or(Error::broken("global"))?;
        slot.set(value);
        Ok(())
    }

    /// Execute one validated fixed-width SIMD instruction.
    ///
    /// Spec: WebAssembly 3.0 §4.6.6 (Vector Instructions) and §4.3.4 (Vector
    /// Numeric Operations). Integer lanes use little-endian byte order and
    /// wrap unless the operation is explicitly saturating. No SIMD arithmetic
    /// instruction traps. Shift counts are reduced modulo the lane width.
    fn simd_op(&mut self, env: usize, stack: &mut Vec<Value>, op: SimdOp) -> Result<(), Error> {
        match op {
            SimdOp::Mem { op, mem, offset } => self.simd_memory_op(env, stack, op, mem, offset),
            SimdOp::Const(bytes) => {
                stack.push(Value::V128(bytes));
                Ok(())
            }
            SimdOp::Shuffle(lanes) => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                let mut out = [0; 16];
                for (at, lane) in lanes.iter().copied().enumerate() {
                    let source = if lane < 16 { left } else { right };
                    let index = usize::from(lane & 15);
                    out[at] = source.get(index).copied().ok_or(Error::broken("shuffle"))?;
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Swizzle => {
                let indices = pop_v128(stack)?;
                let source = pop_v128(stack)?;
                let mut out = [0; 16];
                for (at, index) in indices.iter().copied().enumerate() {
                    if index < 16 {
                        out[at] = source
                            .get(usize::from(index))
                            .copied()
                            .ok_or(Error::broken("swizzle"))?;
                    }
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Splat(shape) => {
                let out = simd_splat(shape, pop(stack)?)?;
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::ExtractLane {
                shape,
                lane,
                signed,
            } => {
                let vector = pop_v128(stack)?;
                stack.push(simd_extract(shape, lane, signed, &vector)?);
                Ok(())
            }
            SimdOp::ReplaceLane { shape, lane } => {
                let scalar = pop(stack)?;
                let mut vector = pop_v128(stack)?;
                simd_replace(shape, lane, scalar, &mut vector)?;
                stack.push(Value::V128(vector));
                Ok(())
            }
            SimdOp::Compare { shape, op } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_compare(shape, op, &left, &right)?));
                Ok(())
            }
            SimdOp::Not => {
                let mut vector = pop_v128(stack)?;
                for byte in &mut vector {
                    *byte = !*byte;
                }
                stack.push(Value::V128(vector));
                Ok(())
            }
            SimdOp::And | SimdOp::AndNot | SimdOp::Or | SimdOp::Xor => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                let mut out = [0; 16];
                for at in 0..16 {
                    let a = *left.get(at).ok_or(Error::broken("simd boolean"))?;
                    let b = *right.get(at).ok_or(Error::broken("simd boolean"))?;
                    out[at] = match op {
                        SimdOp::And => a & b,
                        SimdOp::AndNot => a & !b,
                        SimdOp::Or => a | b,
                        SimdOp::Xor => a ^ b,
                        _ => return Err(Error::broken("simd boolean")),
                    };
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::Bitselect => {
                let control = pop_v128(stack)?;
                let second = pop_v128(stack)?;
                let first = pop_v128(stack)?;
                let mut out = [0; 16];
                for at in 0..16 {
                    let a = *first.get(at).ok_or(Error::broken("bitselect"))?;
                    let b = *second.get(at).ok_or(Error::broken("bitselect"))?;
                    let c = *control.get(at).ok_or(Error::broken("bitselect"))?;
                    out[at] = (a & c) | (b & !c);
                }
                stack.push(Value::V128(out));
                Ok(())
            }
            SimdOp::AnyTrue => {
                let vector = pop_v128(stack)?;
                stack.push(Value::I32(u32::from(vector.iter().any(|byte| *byte != 0))));
                Ok(())
            }
            SimdOp::AllTrue(shape) => {
                let vector = pop_v128(stack)?;
                let lanes = lane_count(shape.lane_bits());
                let mut all = true;
                for lane in 0..lanes {
                    if get_lane(&vector, shape.lane_bits(), lane)? == 0 {
                        all = false;
                        break;
                    }
                }
                stack.push(Value::I32(u32::from(all)));
                Ok(())
            }
            SimdOp::Bitmask(shape) => {
                let vector = pop_v128(stack)?;
                let lanes = lane_count(shape.lane_bits());
                let mut mask = 0u32;
                for lane in 0..lanes {
                    let raw = get_lane(&vector, shape.lane_bits(), lane)?;
                    if raw & sign_bit(shape.lane_bits()) != 0 {
                        mask |= 1u32 << lane;
                    }
                }
                stack.push(Value::I32(mask));
                Ok(())
            }
            SimdOp::Unary { shape, op } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_unary(shape, op, &vector)?));
                Ok(())
            }
            SimdOp::Binary { shape, op } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_binary(shape, op, &left, &right)?));
                Ok(())
            }
            SimdOp::Shift { shape, op } => {
                let count = pop_i32(stack)?;
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_shift(shape, op, &vector, count)?));
                Ok(())
            }
            SimdOp::Narrow { from_bits, signed } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_narrow(from_bits, signed, &left, &right)?));
                Ok(())
            }
            SimdOp::Extend {
                from_bits,
                high,
                signed,
            } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_extend(from_bits, high, signed, &vector)?));
                Ok(())
            }
            SimdOp::ExtAddPairwise { from_bits, signed } => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_extadd_pairwise(
                    from_bits, signed, &vector,
                )?));
                Ok(())
            }
            SimdOp::ExtMul {
                from_bits,
                high,
                signed,
            } => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_extmul(
                    from_bits, high, signed, &left, &right,
                )?));
                Ok(())
            }
            SimdOp::DotI16x8S => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_dot_i16x8(&left, &right)?));
                Ok(())
            }
            SimdOp::Convert(op) => {
                let vector = pop_v128(stack)?;
                stack.push(Value::V128(simd_convert(op, &vector)?));
                Ok(())
            }
            SimdOp::RelaxedMadd { shape, negated } => {
                let addend = pop_v128(stack)?;
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_madd(
                    shape, negated, &left, &right, &addend,
                )?));
                Ok(())
            }
            SimdOp::RelaxedDotI8x16S => {
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_dot(&left, &right)?));
                Ok(())
            }
            SimdOp::RelaxedDotAddI8x16S => {
                let acc = pop_v128(stack)?;
                let right = pop_v128(stack)?;
                let left = pop_v128(stack)?;
                stack.push(Value::V128(simd_relaxed_dot_add(&left, &right, &acc)?));
                Ok(())
            }
        }
    }

    /// Execute a SIMD memory access. Range checking is identical to scalar
    /// memory instructions, and an out-of-range store writes nothing.
    fn simd_memory_op(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        op: SimdMemOp,
        mem: u32,
        offset: u64,
    ) -> Result<(), Error> {
        let size = usize::try_from(op.access_size()).map_err(|_| Error::broken("simd memory"))?;
        if op.is_store() {
            let vector = pop_v128(stack)?;
            let addr = pop_addr(stack)?;
            let memory = self
                .env(env)?
                .memories
                .get(to_index(mem)?)
                .ok_or(Error::broken("memory"))?;
            let memory = memory.borrow();
            let start = address(addr, offset, size, memory.byte_len())?;
            let stored = match op {
                SimdMemOp::Store => memory.store_bytes(start, &vector),
                SimdMemOp::StoreLane { width, lane } => {
                    let lane_at = usize::from(lane) * usize::from(width);
                    let width = usize::from(width);
                    let src = vector
                        .get(lane_at..lane_at + width)
                        .ok_or(Error::broken("simd lane store"))?;
                    memory.store_bytes(start, src)
                }
                _ => return Err(Error::broken("simd store")),
            };
            if !stored {
                return Err(Error::broken("simd store"));
            }
            return Ok(());
        }

        let input = if op.is_lane() {
            Some(pop_v128(stack)?)
        } else {
            None
        };
        let addr = pop_addr(stack)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        let memory = memory.borrow();
        let start = address(addr, offset, size, memory.byte_len())?;
        let loaded = memory
            .load_bytes(start, size)
            .ok_or(Error::broken("simd load"))?;
        let bytes = loaded.get(..size).ok_or(Error::broken("simd load"))?;
        let out = match op {
            SimdMemOp::Load => {
                <[u8; 16]>::try_from(bytes).map_err(|_| Error::broken("v128 load"))?
            }
            SimdMemOp::Load8x8S => simd_load_extend(bytes, 8, true)?,
            SimdMemOp::Load8x8U => simd_load_extend(bytes, 8, false)?,
            SimdMemOp::Load16x4S => simd_load_extend(bytes, 16, true)?,
            SimdMemOp::Load16x4U => simd_load_extend(bytes, 16, false)?,
            SimdMemOp::Load32x2S => simd_load_extend(bytes, 32, true)?,
            SimdMemOp::Load32x2U => simd_load_extend(bytes, 32, false)?,
            SimdMemOp::Load8Splat => simd_load_splat(bytes, 8)?,
            SimdMemOp::Load16Splat => simd_load_splat(bytes, 16)?,
            SimdMemOp::Load32Splat => simd_load_splat(bytes, 32)?,
            SimdMemOp::Load64Splat => simd_load_splat(bytes, 64)?,
            SimdMemOp::Load32Zero | SimdMemOp::Load64Zero => {
                let mut out = [0; 16];
                out.get_mut(..size)
                    .ok_or(Error::broken("simd zero load"))?
                    .copy_from_slice(bytes);
                out
            }
            SimdMemOp::LoadLane { width, lane } => {
                let mut out = input.ok_or(Error::broken("simd lane load"))?;
                let lane_at = usize::from(lane) * usize::from(width);
                out.get_mut(lane_at..lane_at + usize::from(width))
                    .ok_or(Error::broken("simd lane load"))?
                    .copy_from_slice(bytes);
                out
            }
            SimdMemOp::Store | SimdMemOp::StoreLane { .. } => {
                return Err(Error::broken("simd load"));
            }
        };
        stack.push(Value::V128(out));
        Ok(())
    }

    /// Wide-arithmetic composition: operands and results are `lo, hi` pairs
    /// with the high word on top of the stack.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn wide_op(stack: &mut Vec<Value>, op: crate::op::WideOp) -> Result<(), Error> {
        use crate::op::WideOp;
        let (result_lo, result_hi) = match op {
            WideOp::Add128 | WideOp::Sub128 => {
                let yhi = pop_i64(stack)?;
                let ylo = pop_i64(stack)?;
                let xhi = pop_i64(stack)?;
                let xlo = pop_i64(stack)?;
                let x = (u128::from(xhi) << 64) | u128::from(xlo);
                let y = (u128::from(yhi) << 64) | u128::from(ylo);
                let result = match op {
                    WideOp::Add128 => x.wrapping_add(y),
                    _ => x.wrapping_sub(y),
                };
                (result as u64, (result >> 64) as u64)
            }
            WideOp::MulWideS => {
                let rhs = pop_i64(stack)?.cast_signed();
                let lhs = pop_i64(stack)?.cast_signed();
                let result = i128::from(lhs).wrapping_mul(i128::from(rhs));
                (result as u64, (result >> 64) as u64)
            }
            WideOp::MulWideU => {
                let rhs = pop_i64(stack)?;
                let lhs = pop_i64(stack)?;
                let result = u128::from(lhs).wrapping_mul(u128::from(rhs));
                (result as u64, (result >> 64) as u64)
            }
        };
        stack.push(Value::I64(result_lo));
        stack.push(Value::I64(result_hi));
        Ok(())
    }

    /// Atomic accesses trap when the effective address is not a multiple of
    /// the access size.
    fn check_atomic_aligned(addr: u64, offset: u64, size: usize) -> Result<(), Error> {
        let effective = addr.wrapping_add(offset);
        if size > 1 && !effective.is_multiple_of(size as u64) {
            return Err(Trap::UnalignedAtomic.into());
        }
        Ok(())
    }

    /// Atomic memory accesses execute with the same single-agent semantics
    /// as their plain counterparts plus read-modify-write composition: each
    /// read-modify-write reads, modifies, and writes under one memory-core
    /// lock, so other agents never observe the intermediate value. They are
    /// valid on shared and unshared memories; alignment traps when the
    /// effective address is not a multiple of the access size.
    /// Spec: WebAssembly threads proposal (atomic execution).
    #[allow(clippy::cast_possible_truncation)]
    fn atomic_memory_op(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        op: crate::op::AtomicOp,
        mem: u32,
        offset: u64,
    ) -> Result<(), Error> {
        use crate::op::AtomicOp;
        let access = op.access();
        let size = to_index(access.access_size())?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        match op {
            AtomicOp::Load(_) => {
                let addr = pop_addr(stack)?;
                Self::check_atomic_aligned(addr, offset, size)?;
                let memory = memory.borrow();
                let start = address(addr, offset, size, memory.byte_len())?;
                let bits = memory
                    .atomic_load(start, size)
                    .ok_or(Error::broken("load"))?;
                stack.push(match access.val_type() {
                    crate::op::Width::I32 => Value::I32(bits as u32),
                    crate::op::Width::I64 => Value::I64(bits),
                });
            }
            AtomicOp::Store(_) => {
                let value = pop(stack)?;
                let addr = pop_addr(stack)?;
                Self::check_atomic_aligned(addr, offset, size)?;
                let memory = memory.borrow();
                let start = address(addr, offset, size, memory.byte_len())?;
                let bits = match value {
                    Value::I32(bits) => u64::from(bits),
                    Value::I64(bits) => bits,
                    _ => return Err(Error::broken("store")),
                };
                if !memory.atomic_store(start, size, bits) {
                    return Err(Error::broken("store"));
                }
            }
            AtomicOp::Rmw(kind, _) => {
                let operand = pop(stack)?;
                let addr = pop_addr(stack)?;
                Self::check_atomic_aligned(addr, offset, size)?;
                let memory = memory.borrow();
                let start = address(addr, offset, size, memory.byte_len())?;
                let mask = bits_mask(size);
                let operand_bits = (match operand {
                    Value::I32(bits) => u64::from(bits),
                    Value::I64(bits) => bits,
                    _ => return Err(Error::broken("rmw")),
                }) & mask;
                let old = memory
                    .atomic_rmw(start, size, operand_bits, kind)
                    .ok_or(Error::broken("rmw"))?;
                stack.push(match access.val_type() {
                    crate::op::Width::I32 => Value::I32((old & mask) as u32),
                    crate::op::Width::I64 => Value::I64(old & mask),
                });
            }
            AtomicOp::Cmpxchg(_) => {
                let replacement = pop(stack)?;
                let expected = pop(stack)?;
                let addr = pop_addr(stack)?;
                Self::check_atomic_aligned(addr, offset, size)?;
                let memory = memory.borrow();
                let start = address(addr, offset, size, memory.byte_len())?;
                let expected_bits = match expected {
                    Value::I32(bits) => u64::from(bits),
                    Value::I64(bits) => bits,
                    _ => return Err(Error::broken("cmpxchg")),
                };
                let replacement_bits = match replacement {
                    Value::I32(bits) => u64::from(bits),
                    Value::I64(bits) => bits,
                    _ => return Err(Error::broken("cmpxchg")),
                };
                let mask = bits_mask(size);
                let old = memory
                    .atomic_cmpxchg(start, size, expected_bits, replacement_bits)
                    .ok_or(Error::broken("cmpxchg"))?;
                stack.push(match access.val_type() {
                    crate::op::Width::I32 => Value::I32((old & mask) as u32),
                    crate::op::Width::I64 => Value::I64(old & mask),
                });
            }
        }
        Ok(())
    }

    /// `memory.atomic.wait32/64`: returns 1 when the memory value differs
    /// from the expected operand, 2 when the timeout expires before any
    /// notify, and 0 when woken by a notify. A matching wait suspends this
    /// agent until another agent notifies the same effective address or the
    /// finite timeout elapses; wait traps on unshared memory.
    ///
    /// Spec: WebAssembly threads proposal (wait and notify operators).
    fn atomic_wait(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        mem: u32,
        offset: u64,
        wide: bool,
    ) -> Result<(), Error> {
        let size = if wide { 8 } else { 4 };
        let timeout = pop_i64(stack)?;
        let expected = if wide {
            pop_i64(stack)?
        } else {
            u64::from(pop_i32(stack)?)
        };
        let addr = pop_addr(stack)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        Self::check_atomic_aligned(addr, offset, size)?;
        if !memory.borrow().is_shared() {
            return Err(Trap::UnsharedMemory.into());
        }
        let memory = memory.borrow();
        let start = address(addr, offset, size, memory.byte_len())?;
        let signed_timeout = timeout.cast_signed();
        let timeout_nanos = if signed_timeout < 0 {
            None
        } else {
            Some(timeout)
        };
        let result = memory
            .atomic_wait(start, size, expected, timeout_nanos)
            .ok_or(Error::broken("wait"))?;
        stack.push(Value::I32(result));
        Ok(())
    }

    /// `memory.atomic.notify`: marks up to `count` waiters at the effective
    /// address in FIFO order and returns how many were marked. It is allowed
    /// on shared and unshared memory; an unshared memory has no waiters from
    /// wasm, so the count is zero.
    ///
    /// Spec: WebAssembly threads proposal (notify operator).
    fn atomic_notify(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        mem: u32,
        offset: u64,
    ) -> Result<(), Error> {
        let count = pop_i32(stack)?;
        let addr = pop_addr(stack)?;
        Self::check_atomic_aligned(addr, offset, 4)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        let memory = memory.borrow();
        let start = address(addr, offset, 4, memory.byte_len())?;
        memory
            .atomic_load(start, 4)
            .ok_or(Error::broken("notify"))?;
        let woken = memory.atomic_notify(start, count);
        stack.push(Value::I32(woken));
        Ok(())
    }

    fn memory_op(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        op: MemOp,
        mem: u32,
        offset: u64,
    ) -> Result<(), Error> {
        let size = to_index(op.access_size())?;
        if op.is_store() {
            let value = pop(stack)?;
            let addr = pop_addr(stack)?;
            let memory = self
                .env(env)?
                .memories
                .get(to_index(mem)?)
                .ok_or(Error::broken("memory"))?;
            let memory = memory.borrow();
            let start = address(addr, offset, size, memory.byte_len())?;
            let bits = store_bits(op, value)?;
            let raw = bits.to_le_bytes();
            let src = raw.get(..size).ok_or(Error::broken("store"))?;
            if !memory.store_bytes(start, src) {
                return Err(Error::broken("store"));
            }
            return Ok(());
        }
        let addr = pop_addr(stack)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(mem)?)
            .ok_or(Error::broken("memory"))?;
        let memory = memory.borrow();
        let start = address(addr, offset, size, memory.byte_len())?;
        let loaded = memory
            .load_bytes(start, size)
            .ok_or(Error::broken("load"))?;
        let bytes = loaded.get(..size).ok_or(Error::broken("load"))?;
        stack.push(load_value(op, bytes)?);
        Ok(())
    }

    fn memory_fill(&mut self, env: usize, stack: &mut Vec<Value>, index: u32) -> Result<(), Error> {
        let len = pop_addr(stack)?;
        let value = pop_i32(stack)?;
        let dest = pop_addr(stack)?;
        let memory = self
            .env(env)?
            .memories
            .get(to_index(index)?)
            .ok_or(Error::broken("memory"))?;
        let memory = memory.borrow();
        range_fits(
            dest,
            len,
            memory
                .byte_len()
                .try_into()
                .map_err(|_| Error::broken("memory"))?,
        )?;
        let start = usize::try_from(dest).map_err(|_| Error::broken("memory"))?;
        let count = usize::try_from(len).map_err(|_| Error::broken("memory"))?;
        let [byte, _, _, _] = value.to_le_bytes();
        if !memory.fill_bytes(start, byte, count) {
            return Err(Error::broken("memory"));
        }
        Ok(())
    }

    /// Copy bytes from memory `src` into memory `dst`.
    ///
    /// Spec: WebAssembly 3.0 §4.6.5 (Memory Instructions). Both ranges are
    /// checked before any write. Distinct memories cannot overlap; a copy in
    /// one memory uses the overlapping-copy direction rules.
    fn memory_copy(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        dst: u32,
        src: u32,
    ) -> Result<(), Error> {
        let len = pop_addr(stack)?;
        let src_addr = pop_addr(stack)?;
        let dest_addr = pop_addr(stack)?;
        let dst_at = to_index(dst)?;
        let src_at = to_index(src)?;
        let dst_shared = self
            .env(env)?
            .memories
            .get(dst_at)
            .ok_or(Error::broken("memory"))?;
        let src_shared = self
            .env(env)?
            .memories
            .get(src_at)
            .ok_or(Error::broken("memory"))?;
        let same = dst_shared.same(src_shared);
        let dst_memory = dst_shared.borrow();
        let src_memory = src_shared.borrow();
        let dst_len = dst_memory
            .byte_len()
            .try_into()
            .map_err(|_| Error::broken("memory"))?;
        let src_len = src_memory
            .byte_len()
            .try_into()
            .map_err(|_| Error::broken("memory"))?;
        range_fits(dest_addr, len, dst_len)?;
        range_fits(src_addr, len, src_len)?;
        if same {
            let count = usize::try_from(len).map_err(|_| Error::broken("memory"))?;
            let dest = usize::try_from(dest_addr).map_err(|_| Error::broken("memory"))?;
            let src = usize::try_from(src_addr).map_err(|_| Error::broken("memory"))?;
            if !dst_memory.copy_within_bytes(dest, src, count) {
                return Err(Error::broken("memory"));
            }
            return Ok(());
        }
        // Byte-level copying across distinct memories cannot overlap, so a
        // snapshot read then a write is observationally identical.
        let count = usize::try_from(len).map_err(|_| Error::broken("memory"))?;
        let src = usize::try_from(src_addr).map_err(|_| Error::broken("memory"))?;
        let dest = usize::try_from(dest_addr).map_err(|_| Error::broken("memory"))?;
        let bytes = src_memory
            .read_into(src, count)
            .ok_or(Error::broken("memory"))?;
        if !dst_memory.write_from_slice(dest, &bytes) {
            return Err(Error::broken("memory"));
        }
        Ok(())
    }

    /// Copy `n` bytes from data segment `data` at `src` into memory `mem` at `dest`.
    ///
    /// Both ranges are checked before any write. `n == 0` at either end succeeds.
    /// `n == 0` past either end traps. A dropped segment has length 0.
    fn memory_init(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        data: u32,
        mem: u32,
    ) -> Result<(), Error> {
        let len = pop_i32(stack)?;
        let src = pop_i32(stack)?;
        let dest = pop_addr(stack)?;
        let mem_at = to_index(mem)?;
        let data_at = to_index(data)?;
        let shared = self
            .env(env)?
            .memories
            .get(mem_at)
            .ok_or(Error::broken("memory"))?;
        let mem_len = shared.borrow().byte_len();
        let seg_len = self
            .env(env)?
            .module
            .data
            .get(data_at)
            .ok_or(Error::broken("data"))?
            .bytes
            .len();
        range_fits(dest, u64::from(len), mem_len)?;
        range_fits(u64::from(src), u64::from(len), seg_len)?;
        let start = usize::try_from(dest).map_err(|_| Error::broken("memory"))?;
        let from = usize::try_from(src).map_err(|_| Error::broken("memory"))?;
        let count = usize::try_from(len).map_err(|_| Error::broken("memory"))?;
        let segment = self
            .env(env)?
            .module
            .data
            .get(data_at)
            .ok_or(Error::broken("data"))?
            .bytes
            .as_slice();
        let memory = shared.borrow();
        let bytes = segment
            .get(from..from + count)
            .ok_or(Error::broken("data"))?;
        if !memory.write_from_slice(start, bytes) {
            return Err(Error::broken("memory"));
        }
        Ok(())
    }

    /// Copy `n` slots from element segment `elem` at `src` into the table at
    /// `dest`. A null item writes a null slot. The segment element type matches
    /// the table.
    fn table_init(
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
    fn table_copy(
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
    fn table_grow(&mut self, env: usize, stack: &mut Vec<Value>, table: u32) -> Result<(), Error> {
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
    fn table_fill(&mut self, env: usize, stack: &mut Vec<Value>, table: u32) -> Result<(), Error> {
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

    fn table_nullable(&self, env: usize, index: u32) -> Result<bool, Error> {
        Ok(self.table_instance(env, index)?.borrow().nullable)
    }

    /// Empty one data segment. Memory is not written. A second drop succeeds.
    fn data_drop(&mut self, env: usize, data: u32) -> Result<(), Error> {
        let segment = self
            .env_mut(env)?
            .module
            .data
            .get_mut(to_index(data)?)
            .ok_or(Error::broken("data"))?;
        segment.bytes = Vec::new();
        Ok(())
    }

    /// Empty one element segment. The table is not written. A second drop succeeds.
    fn elem_drop(&mut self, env: usize, elem: u32) -> Result<(), Error> {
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

fn lane_count(bits: u32) -> usize {
    usize::try_from(128 / bits).unwrap_or(0)
}

fn lane_bytes(bits: u32) -> usize {
    usize::try_from(bits / 8).unwrap_or(0)
}

fn lane_mask(bits: u32) -> u64 {
    if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

fn sign_bit(bits: u32) -> u64 {
    1u64 << (bits - 1)
}

fn get_lane(bytes: &[u8; 16], bits: u32, lane: usize) -> Result<u64, Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let slice = bytes
        .get(start..start + width)
        .ok_or(Error::broken("simd lane"))?;
    let mut raw = [0; 8];
    raw.get_mut(..width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(slice);
    Ok(u64::from_le_bytes(raw))
}

fn set_lane(bytes: &mut [u8; 16], bits: u32, lane: usize, value: u64) -> Result<(), Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let raw = value.to_le_bytes();
    let src = raw.get(..width).ok_or(Error::broken("simd lane"))?;
    bytes
        .get_mut(start..start + width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(src);
    Ok(())
}

fn lane_from_slice(bytes: &[u8], bits: u32, lane: usize) -> Result<u64, Error> {
    let width = lane_bytes(bits);
    let start = lane.checked_mul(width).ok_or(Error::broken("simd lane"))?;
    let slice = bytes
        .get(start..start + width)
        .ok_or(Error::broken("simd lane"))?;
    let mut raw = [0; 8];
    raw.get_mut(..width)
        .ok_or(Error::broken("simd lane"))?
        .copy_from_slice(slice);
    Ok(u64::from_le_bytes(raw))
}

/// Sign-extend the low `bits` of `raw` to an `i64` bit pattern value.
fn signed_lane(raw: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    let shifted = raw << shift;
    i64::from_ne_bytes(shifted.to_ne_bytes()) >> shift
}

fn signed_bounds(bits: u32) -> (i128, i128) {
    if bits == 64 {
        (i128::from(i64::MIN), i128::from(i64::MAX))
    } else {
        let magnitude = 1i128 << (bits - 1);
        (-magnitude, magnitude - 1)
    }
}

fn unsigned_max(bits: u32) -> u128 {
    if bits == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << bits) - 1
    }
}

#[allow(clippy::cast_possible_truncation)]
fn clamp_signed(value: i128, bits: u32) -> u64 {
    let (min, max) = signed_bounds(bits);
    let value = value.clamp(min, max);
    let narrow = value as i64;
    u64::from_ne_bytes(narrow.to_ne_bytes()) & lane_mask(bits)
}

fn clamp_unsigned(value: u128, bits: u32) -> u64 {
    let value = value.min(unsigned_max(bits));
    u64::try_from(value).unwrap_or(u64::MAX) & lane_mask(bits)
}

fn pop_v128(stack: &mut Vec<Value>) -> Result<[u8; 16], Error> {
    match pop(stack)? {
        Value::V128(bytes) => Ok(bytes),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("v128 operand")),
    }
}

fn simd_scalar_bits(shape: SimdShape, value: Value) -> Result<u64, Error> {
    match (shape, value) {
        (SimdShape::I8x16 | SimdShape::I16x8 | SimdShape::I32x4, Value::I32(bits)) => {
            Ok(u64::from(bits))
        }
        (SimdShape::I64x2, Value::I64(bits)) => Ok(bits),
        (SimdShape::F32x4, Value::F32(bits)) => Ok(u64::from(bits)),
        (SimdShape::F64x2, Value::F64(bits)) => Ok(bits),
        _ => Err(Error::broken("simd scalar")),
    }
}

fn simd_splat(shape: SimdShape, value: Value) -> Result<[u8; 16], Error> {
    let bits = simd_scalar_bits(shape, value)?;
    let mut out = [0; 16];
    for lane in 0..lane_count(shape.lane_bits()) {
        set_lane(&mut out, shape.lane_bits(), lane, bits)?;
    }
    Ok(out)
}

fn simd_extract(
    shape: SimdShape,
    lane: u8,
    signed: bool,
    vector: &[u8; 16],
) -> Result<Value, Error> {
    let raw = get_lane(vector, shape.lane_bits(), usize::from(lane))?;
    match shape {
        SimdShape::I8x16 | SimdShape::I16x8 => {
            let value = if signed {
                let wide = signed_lane(raw, shape.lane_bits());
                let narrow = i32::try_from(wide).map_err(|_| Error::broken("extract lane"))?;
                u32::from_ne_bytes(narrow.to_ne_bytes())
            } else {
                u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?
            };
            Ok(Value::I32(value))
        }
        SimdShape::I32x4 => Ok(Value::I32(
            u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?,
        )),
        SimdShape::I64x2 => Ok(Value::I64(raw)),
        SimdShape::F32x4 => Ok(Value::F32(
            u32::try_from(raw).map_err(|_| Error::broken("extract lane"))?,
        )),
        SimdShape::F64x2 => Ok(Value::F64(raw)),
    }
}

fn simd_replace(
    shape: SimdShape,
    lane: u8,
    scalar: Value,
    vector: &mut [u8; 16],
) -> Result<(), Error> {
    let raw = simd_scalar_bits(shape, scalar)?;
    set_lane(vector, shape.lane_bits(), usize::from(lane), raw)
}

fn simd_compare(
    shape: SimdShape,
    op: SimdCmp,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let a = get_lane(left, bits, lane)?;
        let b = get_lane(right, bits, lane)?;
        let yes = if shape.is_float() {
            float_cmp_lane(shape, op, a, b)?
        } else {
            int_cmp_lane(bits, op, a, b)?
        };
        set_lane(&mut out, bits, lane, if yes { lane_mask(bits) } else { 0 })?;
    }
    Ok(out)
}

fn int_cmp_lane(bits: u32, op: SimdCmp, left: u64, right: u64) -> Result<bool, Error> {
    let signed_left = signed_lane(left, bits);
    let signed_right = signed_lane(right, bits);
    Ok(match op {
        SimdCmp::Eq => left == right,
        SimdCmp::Ne => left != right,
        SimdCmp::LtS => signed_left < signed_right,
        SimdCmp::LtU => left < right,
        SimdCmp::GtS => signed_left > signed_right,
        SimdCmp::GtU => left > right,
        SimdCmp::LeS => signed_left <= signed_right,
        SimdCmp::LeU => left <= right,
        SimdCmp::GeS => signed_left >= signed_right,
        SimdCmp::GeU => left >= right,
        SimdCmp::Lt | SimdCmp::Gt | SimdCmp::Le | SimdCmp::Ge => {
            return Err(Error::broken("integer compare"));
        }
    })
}

#[allow(clippy::float_cmp)]
fn float_cmp_lane(shape: SimdShape, op: SimdCmp, left: u64, right: u64) -> Result<bool, Error> {
    let yes = match shape {
        SimdShape::F32x4 => {
            let a = f32::from_bits(u32::try_from(left).map_err(|_| Error::broken("f32 lane"))?);
            let b = f32::from_bits(u32::try_from(right).map_err(|_| Error::broken("f32 lane"))?);
            match op {
                SimdCmp::Eq => a == b,
                SimdCmp::Ne => a != b,
                SimdCmp::Lt => a < b,
                SimdCmp::Gt => a > b,
                SimdCmp::Le => a <= b,
                SimdCmp::Ge => a >= b,
                _ => return Err(Error::broken("float compare")),
            }
        }
        SimdShape::F64x2 => {
            let a = f64::from_bits(left);
            let b = f64::from_bits(right);
            match op {
                SimdCmp::Eq => a == b,
                SimdCmp::Ne => a != b,
                SimdCmp::Lt => a < b,
                SimdCmp::Gt => a > b,
                SimdCmp::Le => a <= b,
                SimdCmp::Ge => a >= b,
                _ => return Err(Error::broken("float compare")),
            }
        }
        _ => return Err(Error::broken("float compare")),
    };
    Ok(yes)
}

fn simd_unary(shape: SimdShape, op: SimdUnary, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let raw = get_lane(vector, bits, lane)?;
        let value = if shape.is_float() {
            float_unary_lane(shape, op, raw)?
        } else {
            int_unary_lane(bits, op, raw)?
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn int_unary_lane(bits: u32, op: SimdUnary, raw: u64) -> Result<u64, Error> {
    let mask = lane_mask(bits);
    Ok(match op {
        SimdUnary::Abs => {
            let signed = signed_lane(raw, bits);
            let (min, _) = signed_bounds(bits);
            if i128::from(signed) == min {
                raw & mask
            } else {
                let magnitude = signed.checked_abs().ok_or(Error::broken("simd abs"))?;
                u64::from_ne_bytes(magnitude.to_ne_bytes()) & mask
            }
        }
        SimdUnary::Neg => 0u64.wrapping_sub(raw) & mask,
        SimdUnary::Popcnt => u64::from((raw & mask).count_ones()),
        SimdUnary::Ceil
        | SimdUnary::Floor
        | SimdUnary::Trunc
        | SimdUnary::Nearest
        | SimdUnary::Sqrt => return Err(Error::broken("integer unary")),
    })
}

fn float_unary_lane(shape: SimdShape, op: SimdUnary, raw: u64) -> Result<u64, Error> {
    let un = match op {
        SimdUnary::Abs => FloatUn::Abs,
        SimdUnary::Neg => FloatUn::Neg,
        SimdUnary::Ceil => FloatUn::Ceil,
        SimdUnary::Floor => FloatUn::Floor,
        SimdUnary::Trunc => FloatUn::Trunc,
        SimdUnary::Nearest => FloatUn::Nearest,
        SimdUnary::Sqrt => FloatUn::Sqrt,
        SimdUnary::Popcnt => return Err(Error::broken("float unary")),
    };
    match shape {
        SimdShape::F32x4 => Ok(u64::from(un_f32(
            un,
            u32::try_from(raw).map_err(|_| Error::broken("f32 lane"))?,
        ))),
        SimdShape::F64x2 => Ok(un_f64(un, raw)),
        _ => Err(Error::broken("float unary")),
    }
}

fn simd_binary(
    shape: SimdShape,
    op: SimdBinary,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    let bits = shape.lane_bits();
    for lane in 0..lane_count(bits) {
        let a = get_lane(left, bits, lane)?;
        let b = get_lane(right, bits, lane)?;
        let value = if shape.is_float() {
            float_binary_lane(shape, op, a, b)?
        } else {
            int_binary_lane(bits, op, a, b)?
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn int_binary_lane(bits: u32, op: SimdBinary, left: u64, right: u64) -> Result<u64, Error> {
    let mask = lane_mask(bits);
    let sl = i128::from(signed_lane(left, bits));
    let sr = i128::from(signed_lane(right, bits));
    let ul = u128::from(left & mask);
    let ur = u128::from(right & mask);
    Ok(match op {
        SimdBinary::Add => left.wrapping_add(right) & mask,
        SimdBinary::Sub => left.wrapping_sub(right) & mask,
        SimdBinary::Mul => left.wrapping_mul(right) & mask,
        SimdBinary::AddSatS => clamp_signed(sl + sr, bits),
        SimdBinary::AddSatU => clamp_unsigned(ul + ur, bits),
        SimdBinary::SubSatS => clamp_signed(sl - sr, bits),
        SimdBinary::SubSatU => clamp_unsigned(ul.saturating_sub(ur), bits),
        SimdBinary::MinS => {
            if sl <= sr {
                left
            } else {
                right
            }
        }
        SimdBinary::MinU => {
            if left <= right {
                left
            } else {
                right
            }
        }
        SimdBinary::MaxS => {
            if sl >= sr {
                left
            } else {
                right
            }
        }
        SimdBinary::MaxU => {
            if left >= right {
                left
            } else {
                right
            }
        }
        SimdBinary::AvgrU => {
            let avg = (ul + ur).div_ceil(2);
            u64::try_from(avg).map_err(|_| Error::broken("avgr"))? & mask
        }
        SimdBinary::Q15MulrSatS => {
            let product = sl * sr + 0x4000;
            clamp_signed(product >> 15, bits)
        }
        SimdBinary::Div
        | SimdBinary::Min
        | SimdBinary::Max
        | SimdBinary::PMin
        | SimdBinary::PMax => return Err(Error::broken("integer binary")),
    })
}

fn float_binary_lane(
    shape: SimdShape,
    op: SimdBinary,
    left: u64,
    right: u64,
) -> Result<u64, Error> {
    match shape {
        SimdShape::F32x4 => Ok(u64::from(float_binary32(
            op,
            u32::try_from(left).map_err(|_| Error::broken("f32 lane"))?,
            u32::try_from(right).map_err(|_| Error::broken("f32 lane"))?,
        )?)),
        SimdShape::F64x2 => Ok(float_binary64(op, left, right)?),
        _ => Err(Error::broken("float binary")),
    }
}

fn float_binary32(op: SimdBinary, left: u32, right: u32) -> Result<u32, Error> {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    Ok(match op {
        SimdBinary::Add => (a + b).to_bits(),
        SimdBinary::Sub => (a - b).to_bits(),
        SimdBinary::Mul => (a * b).to_bits(),
        SimdBinary::Div => (a / b).to_bits(),
        SimdBinary::Min => simd_fmin32(left, right),
        SimdBinary::Max => simd_fmax32(left, right),
        SimdBinary::PMin => {
            if b < a {
                right
            } else {
                left
            }
        }
        SimdBinary::PMax => {
            if a < b {
                right
            } else {
                left
            }
        }
        _ => return Err(Error::broken("f32x4 binary")),
    })
}

fn float_binary64(op: SimdBinary, left: u64, right: u64) -> Result<u64, Error> {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    Ok(match op {
        SimdBinary::Add => (a + b).to_bits(),
        SimdBinary::Sub => (a - b).to_bits(),
        SimdBinary::Mul => (a * b).to_bits(),
        SimdBinary::Div => (a / b).to_bits(),
        SimdBinary::Min => simd_fmin64(left, right),
        SimdBinary::Max => simd_fmax64(left, right),
        SimdBinary::PMin => {
            if b < a {
                right
            } else {
                left
            }
        }
        SimdBinary::PMax => {
            if a < b {
                right
            } else {
                left
            }
        }
        _ => return Err(Error::broken("f64x2 binary")),
    })
}

#[allow(clippy::float_cmp)]
fn simd_fmin32(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return left | 0x0040_0000;
    }
    if b.is_nan() {
        return right | 0x0040_0000;
    }
    if a == b && a == 0.0 {
        return (left | right) & F32_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmax32(left: u32, right: u32) -> u32 {
    let a = f32::from_bits(left);
    let b = f32::from_bits(right);
    if a.is_nan() {
        return left | 0x0040_0000;
    }
    if b.is_nan() {
        return right | 0x0040_0000;
    }
    if a == b && a == 0.0 {
        return (left & right) & F32_SIGN;
    }
    if a > b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmin64(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return left | 0x0008_0000_0000_0000;
    }
    if b.is_nan() {
        return right | 0x0008_0000_0000_0000;
    }
    if a == b && a == 0.0 {
        return (left | right) & F64_SIGN;
    }
    if a < b { left } else { right }
}

#[allow(clippy::float_cmp)]
fn simd_fmax64(left: u64, right: u64) -> u64 {
    let a = f64::from_bits(left);
    let b = f64::from_bits(right);
    if a.is_nan() {
        return left | 0x0008_0000_0000_0000;
    }
    if b.is_nan() {
        return right | 0x0008_0000_0000_0000;
    }
    if a == b && a == 0.0 {
        return (left & right) & F64_SIGN;
    }
    if a > b { left } else { right }
}

fn simd_shift(
    shape: SimdShape,
    op: SimdShift,
    vector: &[u8; 16],
    count: u32,
) -> Result<[u8; 16], Error> {
    let bits = shape.lane_bits();
    if shape.is_float() {
        return Err(Error::broken("simd shift"));
    }
    let amount = count % bits;
    let mask = lane_mask(bits);
    let mut out = [0; 16];
    for lane in 0..lane_count(bits) {
        let raw = get_lane(vector, bits, lane)?;
        let value = match op {
            SimdShift::Shl => raw.wrapping_shl(amount) & mask,
            SimdShift::ShrU => (raw & mask).wrapping_shr(amount),
            SimdShift::ShrS => {
                let shifted = signed_lane(raw, bits).wrapping_shr(amount);
                u64::from_ne_bytes(shifted.to_ne_bytes()) & mask
            }
        };
        set_lane(&mut out, bits, lane, value)?;
    }
    Ok(out)
}

fn simd_narrow(
    from_bits: u8,
    signed: bool,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits / 2;
    let source_lanes = lane_count(source_bits);
    let mut out = [0; 16];
    for half in 0..2 {
        let source = if half == 0 { left } else { right };
        for lane in 0..source_lanes {
            let raw = get_lane(source, source_bits, lane)?;
            let signed_value = i128::from(signed_lane(raw, source_bits));
            let narrowed = if signed {
                clamp_signed(signed_value, out_bits)
            } else if signed_value < 0 {
                0
            } else {
                clamp_unsigned(
                    u128::try_from(signed_value).map_err(|_| Error::broken("narrow"))?,
                    out_bits,
                )
            };
            set_lane(&mut out, out_bits, half * source_lanes + lane, narrowed)?;
        }
    }
    Ok(out)
}

fn simd_extend(
    from_bits: u8,
    high: bool,
    signed: bool,
    vector: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let out_lanes = lane_count(out_bits);
    let base = if high { out_lanes } else { 0 };
    let mut out = [0; 16];
    for lane in 0..out_lanes {
        let raw = get_lane(vector, source_bits, base + lane)?;
        let value = if signed {
            let wide = signed_lane(raw, source_bits);
            u64::from_ne_bytes(wide.to_ne_bytes())
        } else {
            raw
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_extadd_pairwise(from_bits: u8, signed: bool, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let mut out = [0; 16];
    for lane in 0..lane_count(out_bits) {
        let a = get_lane(vector, source_bits, lane * 2)?;
        let b = get_lane(vector, source_bits, lane * 2 + 1)?;
        let value = if signed {
            let sum =
                i128::from(signed_lane(a, source_bits)) + i128::from(signed_lane(b, source_bits));
            let narrow = i64::try_from(sum).map_err(|_| Error::broken("extadd pairwise"))?;
            u64::from_ne_bytes(narrow.to_ne_bytes())
        } else {
            a + b
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_extmul(
    from_bits: u8,
    high: bool,
    signed: bool,
    left: &[u8; 16],
    right: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let source_bits = u32::from(from_bits);
    let out_bits = source_bits * 2;
    let out_lanes = lane_count(out_bits);
    let base = if high { out_lanes } else { 0 };
    let mut out = [0; 16];
    for lane in 0..out_lanes {
        let a = get_lane(left, source_bits, base + lane)?;
        let b = get_lane(right, source_bits, base + lane)?;
        let value = if signed {
            let product =
                i128::from(signed_lane(a, source_bits)) * i128::from(signed_lane(b, source_bits));
            let narrow = i64::try_from(product).map_err(|_| Error::broken("extmul"))?;
            u64::from_ne_bytes(narrow.to_ne_bytes())
        } else {
            u64::try_from(u128::from(a) * u128::from(b)).map_err(|_| Error::broken("extmul"))?
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_dot_i16x8(left: &[u8; 16], right: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    for lane in 0..4 {
        let mut sum = 0i64;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            let a = i64::from(signed_lane(get_lane(left, 16, at)?, 16));
            let b = i64::from(signed_lane(get_lane(right, 16, at)?, 16));
            sum = sum.wrapping_add(a.wrapping_mul(b));
        }
        let wrapped = u64::from_ne_bytes(sum.to_ne_bytes()) & 0xffff_ffff;
        set_lane(&mut out, 32, lane, wrapped)?;
    }
    Ok(out)
}

/// Lane-wise relaxed fused multiply-add. The reference interpreter evaluates
/// this unfused - `add (mul x y) z` with intermediate rounding - which is one
/// of the behaviors the relaxed specification permits. NaN propagation then
/// matches the strict floating arithmetic exactly.
fn simd_relaxed_madd(
    shape: SimdShape,
    negated: bool,
    left: &[u8; 16],
    right: &[u8; 16],
    addend: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    match shape {
        SimdShape::F32x4 => {
            for lane in 0..4 {
                let mut a = f32::from_bits(
                    u32::try_from(get_lane(left, 32, lane)?).map_err(|_| Error::broken("lane"))?,
                );
                let b = f32::from_bits(
                    u32::try_from(get_lane(right, 32, lane)?).map_err(|_| Error::broken("lane"))?,
                );
                let c = f32::from_bits(
                    u32::try_from(get_lane(addend, 32, lane)?)
                        .map_err(|_| Error::broken("lane"))?,
                );
                if negated {
                    a = -a;
                }
                let product = a * b;
                set_lane(&mut out, 32, lane, u64::from((product + c).to_bits()))?;
            }
        }
        SimdShape::F64x2 => {
            for lane in 0..2 {
                let mut a = f64::from_bits(get_lane(left, 64, lane)?);
                let b = f64::from_bits(get_lane(right, 64, lane)?);
                let c = f64::from_bits(get_lane(addend, 64, lane)?);
                if negated {
                    a = -a;
                }
                let product = a * b;
                set_lane(&mut out, 64, lane, (product + c).to_bits())?;
            }
        }
        _ => return Err(Error::broken("relaxed madd shape")),
    }
    Ok(out)
}

/// `i16x8.relaxed_dot_i8x16_i7x16_s` per the reference interpreter: both
/// operands sign-extend from bytes, adjacent pairs multiply and add with
/// wrapping 16-bit arithmetic.
fn simd_relaxed_dot(left: &[u8; 16], right: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    for lane in 0..8 {
        let mut sum = 0i32;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            let a = i32::from(left[at].cast_signed());
            let b = i32::from(right[at].cast_signed());
            sum = sum.wrapping_add(a.wrapping_mul(b));
        }
        let wrapped = sum.cast_unsigned() & 0xffff;
        set_lane(&mut out, 16, lane, u64::from(wrapped))?;
    }
    Ok(out)
}

/// `i32x4.relaxed_dot_i8x16_i7x16_add_s` per the reference interpreter: the
/// wrapping `i16` dot lanes sign-extend and add pairwise into `i32`, then the
/// accumulator adds lane-wise.
fn simd_relaxed_dot_add(
    left: &[u8; 16],
    right: &[u8; 16],
    acc: &[u8; 16],
) -> Result<[u8; 16], Error> {
    let dot = simd_relaxed_dot(left, right)?;
    let mut out = [0; 16];
    for lane in 0..4 {
        let mut sum = 0i64;
        for pair in 0..2 {
            let at = lane * 2 + pair;
            sum = sum.wrapping_add(i64::from(signed_lane(get_lane(&dot, 16, at)?, 16)));
        }
        let narrow = u64::from_ne_bytes(sum.to_ne_bytes()) & 0xffff_ffff;
        let acc_lane = get_lane(acc, 32, lane)?;
        set_lane(
            &mut out,
            32,
            lane,
            narrow.wrapping_add(acc_lane) & 0xffff_ffff,
        )?;
    }
    Ok(out)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn simd_convert(op: SimdConvert, vector: &[u8; 16]) -> Result<[u8; 16], Error> {
    let mut out = [0; 16];
    match op {
        SimdConvert::TruncSatF32x4S | SimdConvert::TruncSatF32x4U => {
            let signed = op == SimdConvert::TruncSatF32x4S;
            for lane in 0..4 {
                let raw = get_lane(vector, 32, lane)?;
                let value =
                    f32::from_bits(u32::try_from(raw).map_err(|_| Error::broken("f32 lane"))?);
                let bits = if signed {
                    let converted = value as i32;
                    u32::from_ne_bytes(converted.to_ne_bytes())
                } else {
                    value as u32
                };
                set_lane(&mut out, 32, lane, u64::from(bits))?;
            }
        }
        SimdConvert::ConvertI32x4S | SimdConvert::ConvertI32x4U => {
            let signed = op == SimdConvert::ConvertI32x4S;
            for lane in 0..4 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("i32 lane"))?;
                let value = if signed {
                    i32::from_ne_bytes(raw.to_ne_bytes()) as f32
                } else {
                    raw as f32
                };
                set_lane(&mut out, 32, lane, u64::from(value.to_bits()))?;
            }
        }
        SimdConvert::TruncSatF64x2SZero | SimdConvert::TruncSatF64x2UZero => {
            let signed = op == SimdConvert::TruncSatF64x2SZero;
            for lane in 0..2 {
                let value = f64::from_bits(get_lane(vector, 64, lane)?);
                let bits = if signed {
                    let converted = value as i32;
                    u32::from_ne_bytes(converted.to_ne_bytes())
                } else {
                    value as u32
                };
                set_lane(&mut out, 32, lane, u64::from(bits))?;
            }
        }
        SimdConvert::ConvertLowI32x4S | SimdConvert::ConvertLowI32x4U => {
            let signed = op == SimdConvert::ConvertLowI32x4S;
            for lane in 0..2 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("i32 lane"))?;
                let value = if signed {
                    f64::from(i32::from_ne_bytes(raw.to_ne_bytes()))
                } else {
                    f64::from(raw)
                };
                set_lane(&mut out, 64, lane, value.to_bits())?;
            }
        }
        SimdConvert::DemoteF64x2Zero => {
            for lane in 0..2 {
                let value = f64::from_bits(get_lane(vector, 64, lane)?) as f32;
                set_lane(&mut out, 32, lane, u64::from(value.to_bits()))?;
            }
        }
        SimdConvert::PromoteLowF32x4 => {
            for lane in 0..2 {
                let raw = u32::try_from(get_lane(vector, 32, lane)?)
                    .map_err(|_| Error::broken("f32 lane"))?;
                let value = f64::from(f32::from_bits(raw));
                set_lane(&mut out, 64, lane, value.to_bits())?;
            }
        }
    }
    Ok(out)
}

fn simd_load_extend(bytes: &[u8], from_bits: u32, signed: bool) -> Result<[u8; 16], Error> {
    let out_bits = from_bits * 2;
    let mut out = [0; 16];
    for lane in 0..lane_count(out_bits) {
        let raw = lane_from_slice(bytes, from_bits, lane)?;
        let value = if signed {
            let wide = signed_lane(raw, from_bits);
            u64::from_ne_bytes(wide.to_ne_bytes())
        } else {
            raw
        };
        set_lane(&mut out, out_bits, lane, value)?;
    }
    Ok(out)
}

fn simd_load_splat(bytes: &[u8], bits: u32) -> Result<[u8; 16], Error> {
    let raw = lane_from_slice(bytes, bits, 0)?;
    let mut out = [0; 16];
    for lane in 0..lane_count(bits) {
        set_lane(&mut out, bits, lane, raw)?;
    }
    Ok(out)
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
fn init_table_initializers(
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

fn init_elements(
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
struct GcArenas<'a, 'b> {
    arrays: &'a mut Vec<ArrayObj>,
    structs: &'b mut Vec<StructObj>,
    extern_objects: &'a mut Vec<InternedObject>,
    extern_intern: &'a mut BTreeMap<InternedObject, u64>,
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

/// Copy active data into each segment's selected memory after globals have
/// been evaluated.
///
/// Spec: WebAssembly 3.0 §4.7.2 (Instantiation) and §2.5.8 (Data Segments).
/// Passive segments are skipped. The end offset is `u64` addition, not
/// wrapping `u32` addition and not the load/store address helper. The check
/// runs before the write. `len == 0` at `offset == memory.len()` writes
/// nothing and succeeds. `len == 0` past the end traps. The memory is not
/// grown. After a successful copy, that segment's bytes are dropped so later
/// `memory.init` sees length 0. Bytes already written stay in memory.
fn init_data(
    module: &mut Module,
    globals: &[Value],
    memories: &mut [SharedMemory],
    funcs: &[u32],
) -> Result<(), Error> {
    for index in 0..module.data.len() {
        let DataMode::Active {
            memory: memory_index,
            offset: offset_expr,
        } = module.data[index].mode
        else {
            continue;
        };
        let offset = elem_offset(&module.const_exprs, globals, funcs, offset_expr)?;
        let len =
            u32::try_from(module.data[index].bytes.len()).map_err(|_| Error::broken("data"))?;
        let memory = memories
            .get(to_index(memory_index)?)
            .ok_or(Error::invalid("data memory"))?;
        let memory = memory.borrow();
        let mem_len = memory.byte_len();
        range_fits(offset, u64::from(len), mem_len)?;
        let start = usize::try_from(offset).map_err(|_| Error::broken("memory"))?;
        let segment = module
            .data
            .get(index)
            .ok_or(Error::broken("data"))?
            .bytes
            .clone();
        if !memory.write_from_slice(start, &segment) {
            return Err(Error::broken("memory"));
        }
        module.data[index].bytes = Vec::new();
    }
    Ok(())
}

fn check_table_limits(table: Table) -> Result<(), Error> {
    if table.maximum.is_some_and(|max| table.minimum > max) {
        Err(Error::broken("table limits"))
    } else {
        Ok(())
    }
}

fn eval_global_init(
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

fn elem_offset(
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

fn allocate_memory(ty: MemType) -> Result<LinearMemory, Error> {
    let bytes = pages_to_bytes(ty.minimum, ty.pagesize)?;
    let mut storage = Vec::new();
    storage
        .try_reserve(bytes)
        .map_err(|_| Error::resource("memory"))?;
    storage.resize(bytes, 0);
    Ok(LinearMemory::new(
        storage,
        ty.minimum,
        ty.maximum,
        ty.memory64,
        ty.shared,
        ty.pagesize,
    ))
}

/// The host length must fit in `u32` and be at least the declared minimum.
/// When the host maximum is set, the length must not exceed it. A declared
/// maximum requires a host maximum no larger than that declaration.
/// `kind` must be the table's element type. A funcref import checks each
/// `Some` slot in `check_func_slots`.
fn check_shared_table(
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

fn link_table(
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
fn reject_null_slots<T>(module: &Module, index: u32, slots: &[Option<T>]) -> Result<(), Error> {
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
fn ref_is_null(value: &Value) -> bool {
    match value {
        Value::NullRef(_) => true,
        Value::ExnRef(reference) => reference.is_none(),
        _ => false,
    }
}

fn reject_null_write(nullable: bool, present: bool) -> Result<(), Error> {
    if !nullable && !present {
        Err(Error::broken("table"))
    } else {
        Ok(())
    }
}

/// Each `Some` slot must be a function index in this module.
fn check_func_slots(module: &Module, slots: &[Option<u32>]) -> Result<(), Error> {
    let functions = u32::try_from(module.funcs.len()).map_err(|_| Error::link("table import"))?;
    if slots
        .iter()
        .any(|slot| slot.is_some_and(|func| func >= functions))
    {
        return Err(Error::link("table import"));
    }
    Ok(())
}

fn null_slots(kind: ElemKind, len: usize) -> Result<TableSlots, Error> {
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

fn check_shared_memory(declared: MemType, shared: &SharedMemory) -> Result<(), Error> {
    let memory = shared.borrow();
    let actual = MemType {
        minimum: memory.pages(),
        maximum: memory.maximum(),
        memory64: memory.is_memory64(),
        shared: memory.is_shared(),
        pagesize: memory.pagesize(),
    };
    if !declared.matches_import(actual) {
        return Err(Error::link("memory import"));
    }
    Ok(())
}

/// Validate a host-provided memory image against a declared import.
///
/// Spec: WebAssembly 3.0 §4.7.2 (Instantiation) and §3.3 (limits matching).
/// The image length must be a whole number of declared pages, and the page
/// count and host maximum must stay inside the declared memory's index
/// space: the 32-bit page bound or the memory64 page bound. A memory64
/// declaration therefore accepts limits and images above the 32-bit bound,
/// which the address arithmetic in [`crate::memory64`] already checks.
fn import_memory(
    declared: MemType,
    bytes: Vec<u8>,
    maximum: Option<u64>,
) -> Result<LinearMemory, Error> {
    let pagesize = usize::try_from(declared.pagesize).map_err(|_| Error::link("memory import"))?;
    if pagesize == 0 || !bytes.len().is_multiple_of(pagesize) {
        return Err(Error::link("memory import"));
    }
    let pages = u64::try_from(bytes.len() / pagesize).map_err(|_| Error::link("memory import"))?;
    let bound = crate::types::max_pages(declared.memory64, declared.pagesize);
    if pages > bound || maximum.is_some_and(|max| pages > max || max > bound) {
        return Err(Error::link("memory import"));
    }
    let actual = MemType {
        minimum: pages,
        maximum,
        memory64: declared.memory64,
        shared: false,
        pagesize: declared.pagesize,
    };
    if !declared.matches_import(actual) {
        return Err(Error::link("memory import"));
    }
    Ok(LinearMemory::new(
        bytes,
        pages,
        maximum,
        declared.memory64,
        declared.shared,
        declared.pagesize,
    ))
}

fn pages_to_bytes(pages: u64, pagesize: u32) -> Result<usize, Error> {
    let bytes = pages
        .checked_mul(u64::from(pagesize))
        .ok_or(Error::resource("memory"))?;
    usize::try_from(bytes).map_err(|_| Error::resource("memory"))
}

/// Default local value, or the unreachable null placeholder for a non-null
/// reference local. Validation guarantees that the placeholder is never read:
/// it exists only so initialized slots have a representation before their
/// first validating `local.set` or `local.tee`.
fn local_zero_of(types: &[DefType], ty: ValType) -> Result<Value, Error> {
    if let ValType::Ref(reference) = ty {
        if matches!(reference.heap, HeapType::Index(_)) {
            return Ok(match null_heap_class(types, reference.heap) {
                AbstractHeap::Func | AbstractHeap::NoFunc => Value::FuncRef(None),
                AbstractHeap::Exn | AbstractHeap::NoExn => Value::ExnRef(None),
                AbstractHeap::Extern | AbstractHeap::NoExtern => Value::ExternRef(None),
                heap => Value::NullRef(heap),
            });
        }
    }
    zero_of(ty)
}
fn materialize(
    types: &[DefType],
    sig: &FuncType,
    groups: &[LocalGroup],
    args: &[Value],
) -> Result<Vec<Value>, Error> {
    if args.len() != sig.params.len() {
        return Err(Error::broken("arguments"));
    }
    let mut total = args.len();
    for group in groups {
        total = total
            .checked_add(to_index(group.count)?)
            .ok_or(Error::resource("locals"))?;
    }
    let mut locals = Vec::new();
    locals
        .try_reserve(total)
        .map_err(|_| Error::resource("locals"))?;
    locals.extend_from_slice(args);
    for group in groups {
        let zero = local_zero_of(types, group.ty)?;
        for _ in 0..group.count {
            locals.push(zero);
        }
    }
    Ok(locals)
}

fn enter(
    stack: &[Value],
    ctrls: &mut Vec<Frame>,
    params: u32,
    results: u32,
    end: u32,
    restart: Option<usize>,
    catches: Option<(u32, u32)>,
) -> Result<(), Error> {
    let param_count = to_index(params)?;
    if stack.len() < param_count {
        return Err(Error::broken("block params"));
    }
    ctrls.push(Frame {
        base: stack.len() - param_count,
        branch: if restart.is_some() { params } else { results },
        results,
        end: to_index(end)?,
        restart,
        catches,
    });
    Ok(())
}

enum Caught {
    /// `catch`. The depth's label receives the tag parameters.
    Tag(u32),
    /// `catch_ref`. The depth's label receives the parameters and one exnref.
    Ref(u32),
    /// `catch_all`. The depth's label receives nothing.
    All(u32),
    /// `catch_all_ref`. The depth's label receives one exnref.
    AllRef(u32),
}

fn handler_depth(offset: usize, label: u32) -> Result<u32, Error> {
    let rel = to_index(label)?;
    // Catch labels are encoded in the context outside the `try_table` itself,
    // so the target sits one frame past the handler's own frame.
    let depth = offset
        .checked_add(1)
        .and_then(|base| base.checked_add(rel))
        .ok_or(Error::broken("catch"))?;
    u32::try_from(depth).map_err(|_| Error::broken("catch"))
}

fn jump(
    depth: u32,
    stack: &mut Vec<Value>,
    ctrls: &mut Vec<Frame>,
    pc: &mut usize,
) -> Result<(), Error> {
    let depth = to_index(depth)?;
    if depth >= ctrls.len() {
        return Err(Error::broken("label"));
    }
    let index = ctrls.len() - 1 - depth;
    let frame = ctrls.get(index).ok_or(Error::broken("label"))?;
    let base = frame.base;
    let branch = to_index(frame.branch)?;
    let restart = frame.restart;
    let end = frame.end;
    if stack.len() < branch {
        return Err(Error::broken("branch"));
    }
    let kept = stack.split_off(stack.len() - branch);
    ctrls.truncate(index + 1);
    stack.truncate(base);
    stack.extend(kept);
    *pc = restart.unwrap_or(end);
    Ok(())
}

fn end_frame(stack: &mut Vec<Value>, ctrls: &mut Vec<Frame>) -> Result<Option<Vec<Value>>, Error> {
    let frame = ctrls.pop().ok_or(Error::broken("control"))?;
    let results = to_index(frame.results)?;
    let expected = frame
        .base
        .checked_add(results)
        .ok_or(Error::broken("results"))?;
    if stack.len() != expected {
        return Err(Error::broken("results"));
    }
    let kept = stack.split_off(frame.base);
    if ctrls.is_empty() {
        return Ok(Some(kept));
    }
    stack.extend(kept);
    Ok(None)
}

fn pop(stack: &mut Vec<Value>) -> Result<Value, Error> {
    stack.pop().ok_or(Error::broken("operand stack"))
}

/// Pop a memory address or size operand. Validation keys operand types on
/// the memory's index type, so both widths are sound here: `i32` operands
/// zero-extend and `i64` operands are already full width.
fn pop_addr(stack: &mut Vec<Value>) -> Result<u64, Error> {
    match pop(stack)? {
        Value::I32(bits) => Ok(u64::from(bits)),
        Value::I64(bits) => Ok(bits),
        _ => Err(Error::broken("memory operand")),
    }
}

fn pop_i32(stack: &mut Vec<Value>) -> Result<u32, Error> {
    match pop(stack)? {
        Value::I32(bits) => Ok(bits),
        Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("i32 operand")),
    }
}

fn pop_i64(stack: &mut Vec<Value>) -> Result<u64, Error> {
    match pop(stack)? {
        Value::I64(bits) => Ok(bits),
        Value::I32(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("i64 operand")),
    }
}

enum HeapRef {
    Func(Option<u32>),
    Exn(Option<u32>),
    Extern(Option<u64>),
    Null(crate::types::AbstractHeap),
    I31(u32),
    Struct(u32),
    Array(u32),
}

fn pop_heap_ref(stack: &mut Vec<Value>) -> Result<HeapRef, Error> {
    match pop(stack)? {
        Value::FuncRef(func) => Ok(HeapRef::Func(func)),
        Value::ExnRef(exn) => Ok(HeapRef::Exn(exn)),
        Value::ExternRef(reference) => Ok(HeapRef::Extern(reference)),
        Value::StructRef(index) => Ok(HeapRef::Struct(index)),
        Value::ArrayRef(index) => Ok(HeapRef::Array(index)),
        Value::NullRef(heap) => Ok(HeapRef::Null(heap)),
        Value::I31Ref(bits) => Ok(HeapRef::I31(bits)),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::ContRef(_) => Err(Error::broken("reference operand")),
    }
}

fn push_heap_ref(stack: &mut Vec<Value>, value: HeapRef) {
    match value {
        HeapRef::Func(func) => stack.push(Value::FuncRef(func)),
        HeapRef::Exn(exn) => stack.push(Value::ExnRef(exn)),
        HeapRef::Extern(reference) => stack.push(Value::ExternRef(reference)),
        HeapRef::Null(heap) => stack.push(Value::NullRef(heap)),
        HeapRef::I31(bits) => stack.push(Value::I31Ref(bits)),
        HeapRef::Struct(index) => stack.push(Value::StructRef(index)),
        HeapRef::Array(index) => stack.push(Value::ArrayRef(index)),
    }
}

fn pop_funcref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::FuncRef(func) => Ok(func),
        Value::NullRef(crate::types::AbstractHeap::NoFunc) => Ok(None),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("funcref operand")),
    }
}

fn pop_externref(stack: &mut Vec<Value>) -> Result<Option<u64>, Error> {
    match pop(stack)? {
        Value::ExternRef(value) => Ok(value),
        Value::NullRef(crate::types::AbstractHeap::NoExtern) => Ok(None),
        Value::NullRef(_) => Err(Error::broken("externref operand")),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("externref operand")),
    }
}

/// Pop one continuation reference operand. Indexed-type null continuations
/// carry the `NullRef` representation, abstract ones `ContRef(None)`; both
/// are null and trap uniformly.
fn pop_contref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::ContRef(cont) => Ok(cont),
        Value::NullRef(crate::types::AbstractHeap::Cont | crate::types::AbstractHeap::NoCont) => {
            Ok(None)
        }
        Value::NullRef(_) => Err(Error::broken("contref operand")),
        _ => Err(Error::broken("contref operand")),
    }
}

fn pop_exnref(stack: &mut Vec<Value>) -> Result<Option<u32>, Error> {
    match pop(stack)? {
        Value::ExnRef(exn) => Ok(exn),
        Value::NullRef(crate::types::AbstractHeap::NoExn) => Ok(None),
        Value::NullRef(_) => Err(Error::broken("exnref operand")),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExternRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_)
        | Value::ContRef(_) => Err(Error::broken("exnref operand")),
    }
}

fn pop_args(stack: &mut Vec<Value>, count: usize) -> Result<Vec<Value>, Error> {
    if stack.len() < count {
        return Err(Error::broken("call"));
    }
    Ok(stack.split_off(stack.len() - count))
}

/// Compute the effective address of one memory access.
///
/// Spec: WebAssembly 3.0 §2.4.5 (Memory Instructions), §4.6.5, and the
/// memory64 proposal. The dynamic address (zero-extended from `i32` or full
/// width `i64`), the static offset, and the access size are added without
/// wrapping; any byte outside the current memory traps.
fn address(addr: u64, offset: u64, size: usize, len: usize) -> Result<usize, Trap> {
    let start = addr.checked_add(offset).ok_or(Trap::OutOfBoundsMemory)?;
    let size = u64::try_from(size).map_err(|_| Trap::OutOfBoundsMemory)?;
    let end = start.checked_add(size).ok_or(Trap::OutOfBoundsMemory)?;
    let len = u64::try_from(len).map_err(|_| Trap::OutOfBoundsMemory)?;
    if end > len {
        Err(Trap::OutOfBoundsMemory)
    } else {
        usize::try_from(start).map_err(|_| Trap::OutOfBoundsMemory)
    }
}

/// Traps when `offset + len` does not fit in `memory_len`.
///
/// The sum is `u64` addition, not wrapping `u32` addition. `len == 0` and
/// `offset == memory_len` fits and writes nothing. `len == 0` and
/// `offset > memory_len` traps.
fn range_fits(offset: u64, len: u64, memory_len: usize) -> Result<(), Error> {
    let bytes = u64::try_from(memory_len).map_err(|_| Error::broken("memory"))?;
    let end = offset.checked_add(len).ok_or(Trap::OutOfBoundsMemory)?;
    if end > bytes {
        Err(Trap::OutOfBoundsMemory.into())
    } else {
        Ok(())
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

fn store_bits(op: MemOp, value: Value) -> Result<u64, Error> {
    match (op, value) {
        (MemOp::I32Store | MemOp::I32Store8 | MemOp::I32Store16, Value::I32(bits)) => {
            Ok(u64::from(bits))
        }
        (
            MemOp::I64Store | MemOp::I64Store8 | MemOp::I64Store16 | MemOp::I64Store32,
            Value::I64(bits),
        ) => Ok(bits),
        (MemOp::F32Store, Value::F32(bits)) => Ok(u64::from(bits)),
        (MemOp::F64Store, Value::F64(bits)) => Ok(bits),
        _ => Err(Error::broken("store")),
    }
}

fn load_value(op: MemOp, bytes: &[u8]) -> Result<Value, Error> {
    Ok(match op {
        MemOp::I32Load => Value::I32(read_u32(bytes)?),
        MemOp::I64Load => Value::I64(read_u64(bytes)?),
        MemOp::F32Load => Value::F32(read_u32(bytes)?),
        MemOp::F64Load => Value::F64(read_u64(bytes)?),
        MemOp::I32Load8U => Value::I32(u32::from(*bytes.first().ok_or(Error::broken("load"))?)),
        MemOp::I32Load8S => Value::I32(sign_i8(*bytes.first().ok_or(Error::broken("load"))?)),
        MemOp::I32Load16U => Value::I32(u32::from(read_u16(bytes)?)),
        MemOp::I32Load16S => Value::I32(sign_i16(read_u16(bytes)?)),
        MemOp::I64Load8U => Value::I64(u64::from(*bytes.first().ok_or(Error::broken("load"))?)),
        MemOp::I64Load8S => Value::I64(sign_i8_i64(*bytes.first().ok_or(Error::broken("load"))?)),
        MemOp::I64Load16U => Value::I64(u64::from(read_u16(bytes)?)),
        MemOp::I64Load16S => Value::I64(sign_i16_i64(read_u16(bytes)?)),
        MemOp::I64Load32U => Value::I64(u64::from(read_u32(bytes)?)),
        MemOp::I64Load32S => Value::I64(sign_i32_i64(read_u32(bytes)?)),
        MemOp::I32Store
        | MemOp::I64Store
        | MemOp::F32Store
        | MemOp::F64Store
        | MemOp::I32Store8
        | MemOp::I32Store16
        | MemOp::I64Store8
        | MemOp::I64Store16
        | MemOp::I64Store32 => return Err(Error::broken("load")),
    })
}

fn read_u16(bytes: &[u8]) -> Result<u16, Error> {
    let slice = bytes.get(..2).ok_or(Error::broken("load"))?;
    let mut buf = [0u8; 2];
    buf.copy_from_slice(slice);
    Ok(u16::from_le_bytes(buf))
}

fn read_u32(bytes: &[u8]) -> Result<u32, Error> {
    let slice = bytes.get(..4).ok_or(Error::broken("load"))?;
    let mut buf = [0u8; 4];
    buf.copy_from_slice(slice);
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(bytes: &[u8]) -> Result<u64, Error> {
    let slice = bytes.get(..8).ok_or(Error::broken("load"))?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(slice);
    Ok(u64::from_le_bytes(buf))
}

fn sign_i8(byte: u8) -> u32 {
    let signed = i32::from(i8::from_ne_bytes([byte]));
    u32::from_ne_bytes(signed.to_ne_bytes())
}

fn sign_i16(bits: u16) -> u32 {
    let signed = i32::from(i16::from_ne_bytes(bits.to_ne_bytes()));
    u32::from_ne_bytes(signed.to_ne_bytes())
}

fn sign_i8_i64(byte: u8) -> u64 {
    let signed = i64::from(i8::from_ne_bytes([byte]));
    u64::from_ne_bytes(signed.to_ne_bytes())
}

fn sign_i16_i64(bits: u16) -> u64 {
    let signed = i64::from(i16::from_ne_bytes(bits.to_ne_bytes()));
    u64::from_ne_bytes(signed.to_ne_bytes())
}

fn sign_i32_i64(bits: u32) -> u64 {
    let signed = i64::from(i32::from_ne_bytes(bits.to_ne_bytes()));
    u64::from_ne_bytes(signed.to_ne_bytes())
}

fn unary(width: Width, op: Un, value: Value) -> Result<Value, Error> {
    match (width, value) {
        (Width::I32, Value::I32(bits)) => Ok(Value::I32(match op {
            Un::Clz => bits.leading_zeros(),
            Un::Ctz => bits.trailing_zeros(),
            Un::Popcnt => bits.count_ones(),
            Un::Eqz => u32::from(bits == 0),
        })),
        (Width::I64, Value::I64(bits)) => match op {
            Un::Eqz => Ok(Value::I32(u32::from(bits == 0))),
            Un::Clz => Ok(Value::I64(u64::from(bits.leading_zeros()))),
            Un::Ctz => Ok(Value::I64(u64::from(bits.trailing_zeros()))),
            Un::Popcnt => Ok(Value::I64(u64::from(bits.count_ones()))),
        },
        _ => Err(Error::broken("unary")),
    }
}

fn binary(width: Width, op: Bin, left: Value, right: Value) -> Result<Value, Error> {
    match (width, left, right) {
        (Width::I32, Value::I32(lhs), Value::I32(rhs)) => Ok(Value::I32(bin_i32(op, lhs, rhs)?)),
        (Width::I64, Value::I64(lhs), Value::I64(rhs)) => Ok(Value::I64(bin_i64(op, lhs, rhs)?)),
        _ => Err(Error::broken("binary")),
    }
}

fn bin_i32(op: Bin, left: u32, right: u32) -> Result<u32, Trap> {
    Ok(match op {
        Bin::Add => left.wrapping_add(right),
        Bin::Sub => left.wrapping_sub(right),
        Bin::Mul => left.wrapping_mul(right),
        Bin::DivS => div_s32(left, right)?,
        Bin::DivU => div_u32(left, right)?,
        Bin::RemS => rem_s32(left, right)?,
        Bin::RemU => rem_u32(left, right)?,
        Bin::And => left & right,
        Bin::Or => left | right,
        Bin::Xor => left ^ right,
        Bin::Shl => left.wrapping_shl(right),
        Bin::ShrU => left.wrapping_shr(right),
        Bin::ShrS => shr_s32(left, right),
        Bin::Rotl => left.rotate_left(right),
        Bin::Rotr => left.rotate_right(right),
    })
}

fn bin_i64(op: Bin, left: u64, right: u64) -> Result<u64, Error> {
    let shift = u32::try_from(right & 63).map_err(|_| Error::broken("shift"))?;
    Ok(match op {
        Bin::Add => left.wrapping_add(right),
        Bin::Sub => left.wrapping_sub(right),
        Bin::Mul => left.wrapping_mul(right),
        Bin::DivS => div_s64(left, right)?,
        Bin::DivU => div_u64(left, right)?,
        Bin::RemS => rem_s64(left, right)?,
        Bin::RemU => rem_u64(left, right)?,
        Bin::And => left & right,
        Bin::Or => left | right,
        Bin::Xor => left ^ right,
        Bin::Shl => left.wrapping_shl(shift),
        Bin::ShrU => left.wrapping_shr(shift),
        Bin::ShrS => shr_s64(left, shift),
        Bin::Rotl => left.rotate_left(shift),
        Bin::Rotr => left.rotate_right(shift),
    })
}

fn div_s32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i32::from_ne_bytes(left.to_ne_bytes());
    let divisor = i32::from_ne_bytes(right.to_ne_bytes());
    if dividend == i32::MIN && divisor == -1 {
        return Err(Trap::IntegerOverflow);
    }
    Ok(u32::from_ne_bytes((dividend / divisor).to_ne_bytes()))
}

fn rem_s32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i32::from_ne_bytes(left.to_ne_bytes());
    let divisor = i32::from_ne_bytes(right.to_ne_bytes());
    if dividend == i32::MIN && divisor == -1 {
        return Ok(0);
    }
    Ok(u32::from_ne_bytes((dividend % divisor).to_ne_bytes()))
}

fn div_u32(left: u32, right: u32) -> Result<u32, Trap> {
    left.checked_div(right).ok_or(Trap::IntegerDivideByZero)
}

fn rem_u32(left: u32, right: u32) -> Result<u32, Trap> {
    if right == 0 {
        Err(Trap::IntegerDivideByZero)
    } else {
        Ok(left % right)
    }
}

fn shr_s32(left: u32, right: u32) -> u32 {
    let signed = i32::from_ne_bytes(left.to_ne_bytes());
    u32::from_ne_bytes(signed.wrapping_shr(right).to_ne_bytes())
}

fn div_s64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i64::from_ne_bytes(left.to_ne_bytes());
    let divisor = i64::from_ne_bytes(right.to_ne_bytes());
    if dividend == i64::MIN && divisor == -1 {
        return Err(Trap::IntegerOverflow);
    }
    Ok(u64::from_ne_bytes((dividend / divisor).to_ne_bytes()))
}

fn rem_s64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        return Err(Trap::IntegerDivideByZero);
    }
    let dividend = i64::from_ne_bytes(left.to_ne_bytes());
    let divisor = i64::from_ne_bytes(right.to_ne_bytes());
    if dividend == i64::MIN && divisor == -1 {
        return Ok(0);
    }
    Ok(u64::from_ne_bytes((dividend % divisor).to_ne_bytes()))
}

fn div_u64(left: u64, right: u64) -> Result<u64, Trap> {
    left.checked_div(right).ok_or(Trap::IntegerDivideByZero)
}

fn rem_u64(left: u64, right: u64) -> Result<u64, Trap> {
    if right == 0 {
        Err(Trap::IntegerDivideByZero)
    } else {
        Ok(left % right)
    }
}

fn shr_s64(left: u64, shift: u32) -> u64 {
    let signed = i64::from_ne_bytes(left.to_ne_bytes());
    u64::from_ne_bytes(signed.wrapping_shr(shift).to_ne_bytes())
}

/// Spec: WebAssembly 3.0 §4.3 (`fabs`, `fneg`, `fceil`, `ffloor`, `ftrunc`,
/// `fnearest`, `fsqrt`). `abs` clears the sign bit and `neg` flips it; both
/// keep a NaN payload. `nearest` is `round_ties_even` (IEEE roundTiesToEven).
/// `sqrt` of a negative non-zero number is a NaN and does not trap.
/// `sqrt(-0)` is `-0`.
fn float_unary(width: FloatWidth, op: FloatUn, value: Value) -> Result<Value, Error> {
    match (width, value) {
        (FloatWidth::F32, Value::F32(bits)) => Ok(Value::F32(un_f32(op, bits))),
        (FloatWidth::F64, Value::F64(bits)) => Ok(Value::F64(un_f64(op, bits))),
        _ => Err(Error::broken("float unary")),
    }
}

fn un_f32(op: FloatUn, bits: u32) -> u32 {
    match op {
        FloatUn::Abs => bits & !F32_SIGN,
        FloatUn::Neg => bits ^ F32_SIGN,
        FloatUn::Ceil => unary_float_result32(bits, f32::from_bits(bits).ceil()),
        FloatUn::Floor => unary_float_result32(bits, f32::from_bits(bits).floor()),
        FloatUn::Trunc => unary_float_result32(bits, f32::from_bits(bits).trunc()),
        FloatUn::Nearest => unary_float_result32(bits, f32::from_bits(bits).round_ties_even()),
        FloatUn::Sqrt => unary_float_result32(bits, f32::from_bits(bits).sqrt()),
    }
}

fn un_f64(op: FloatUn, bits: u64) -> u64 {
    match op {
        FloatUn::Abs => bits & !F64_SIGN,
        FloatUn::Neg => bits ^ F64_SIGN,
        FloatUn::Ceil => unary_float_result64(bits, f64::from_bits(bits).ceil()),
        FloatUn::Floor => unary_float_result64(bits, f64::from_bits(bits).floor()),
        FloatUn::Trunc => unary_float_result64(bits, f64::from_bits(bits).trunc()),
        FloatUn::Nearest => unary_float_result64(bits, f64::from_bits(bits).round_ties_even()),
        FloatUn::Sqrt => unary_float_result64(bits, f64::from_bits(bits).sqrt()),
    }
}

/// Spec: WebAssembly 3.0 §4.3 (`fadd`, `fsub`, `fmul`, `fdiv`, `fmin`, `fmax`,
/// `fcopysign`). Division by zero is an IEEE infinity, not a trap. Add, sub,
/// mul, and div propagate an input NaN payload and use the canonical NaN for
/// invalid operations. `min` and `max` propagate NaNs as well; otherwise
/// `min` returns `-0` when the values compare equal and either is `-0`, and
/// `max` returns `+0` when either is `+0`. `copysign` keeps the magnitude
/// bits, including a NaN payload, and copies only the sign bit.
fn float_binary(
    width: FloatWidth,
    op: FloatBin,
    left: Value,
    right: Value,
) -> Result<Value, Error> {
    match (width, left, right) {
        (FloatWidth::F32, Value::F32(lhs), Value::F32(rhs)) => {
            Ok(Value::F32(bin_f32(op, lhs, rhs)))
        }
        (FloatWidth::F64, Value::F64(lhs), Value::F64(rhs)) => {
            Ok(Value::F64(bin_f64(op, lhs, rhs)))
        }
        _ => Err(Error::broken("float binary")),
    }
}

fn unary_float_result32(input_bits: u32, result: f32) -> u32 {
    let input = f32::from_bits(input_bits);
    if input.is_nan() {
        return quiet_nan32(input_bits);
    }
    if result.is_nan() {
        return 0x7fc0_0000;
    }
    result.to_bits()
}

fn unary_float_result64(input_bits: u64, result: f64) -> u64 {
    let input = f64::from_bits(input_bits);
    if input.is_nan() {
        return quiet_nan64(input_bits);
    }
    if result.is_nan() {
        return 0x7ff8_0000_0000_0000;
    }
    result.to_bits()
}

fn quiet_nan32(bits: u32) -> u32 {
    bits | 0x0040_0000
}

fn quiet_nan64(bits: u64) -> u64 {
    bits | 0x0008_0000_0000_0000
}

fn propagated_nan32(left: u32, right: u32) -> u32 {
    let left_nan = f32::from_bits(left).is_nan();
    let right_nan = f32::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return 0x7fc0_0000;
    }
    // Prefer an arithmetic payload when either input carries one. Both signs are permitted by
    // the spec's NaN nondeterminism; retaining the input sign preserves payload information.
    if left_nan && (left & 0x003f_ffff) != 0 {
        return quiet_nan32(left);
    }
    if right_nan && (right & 0x003f_ffff) != 0 {
        return quiet_nan32(right);
    }
    if left_nan {
        quiet_nan32(left)
    } else {
        quiet_nan32(right)
    }
}

fn propagated_nan64(left: u64, right: u64) -> u64 {
    let left_nan = f64::from_bits(left).is_nan();
    let right_nan = f64::from_bits(right).is_nan();
    if !left_nan && !right_nan {
        return 0x7ff8_0000_0000_0000;
    }
    if left_nan && (left & 0x0007_ffff_ffff_ffff) != 0 {
        return quiet_nan64(left);
    }
    if right_nan && (right & 0x0007_ffff_ffff_ffff) != 0 {
        return quiet_nan64(right);
    }
    if left_nan {
        quiet_nan64(left)
    } else {
        quiet_nan64(right)
    }
}

fn bin_f32(op: FloatBin, left: u32, right: u32) -> u32 {
    let lhs = f32::from_bits(left);
    let rhs = f32::from_bits(right);
    if lhs.is_nan() || rhs.is_nan() {
        return match op {
            FloatBin::CopySign => (left & !F32_SIGN) | (right & F32_SIGN),
            _ => propagated_nan32(left, right),
        };
    }
    match op {
        FloatBin::Add => canonicalize_arithmetic32(lhs + rhs),
        FloatBin::Sub => canonicalize_arithmetic32(lhs - rhs),
        FloatBin::Mul => canonicalize_arithmetic32(lhs * rhs),
        FloatBin::Div => canonicalize_arithmetic32(lhs / rhs),
        FloatBin::Min => pick_min(lhs.total_cmp(&rhs), left, right),
        FloatBin::Max => pick_max(lhs.total_cmp(&rhs), left, right),
        FloatBin::CopySign => (left & !F32_SIGN) | (right & F32_SIGN),
    }
}

fn bin_f64(op: FloatBin, left: u64, right: u64) -> u64 {
    let lhs = f64::from_bits(left);
    let rhs = f64::from_bits(right);
    if lhs.is_nan() || rhs.is_nan() {
        return match op {
            FloatBin::CopySign => (left & !F64_SIGN) | (right & F64_SIGN),
            _ => propagated_nan64(left, right),
        };
    }
    match op {
        FloatBin::Add => canonicalize_arithmetic64(lhs + rhs),
        FloatBin::Sub => canonicalize_arithmetic64(lhs - rhs),
        FloatBin::Mul => canonicalize_arithmetic64(lhs * rhs),
        FloatBin::Div => canonicalize_arithmetic64(lhs / rhs),
        FloatBin::Min => pick_min(lhs.total_cmp(&rhs), left, right),
        FloatBin::Max => pick_max(lhs.total_cmp(&rhs), left, right),
        FloatBin::CopySign => (left & !F64_SIGN) | (right & F64_SIGN),
    }
}

fn canonicalize_arithmetic32(value: f32) -> u32 {
    if value.is_nan() {
        0x7fc0_0000
    } else {
        value.to_bits()
    }
}

fn canonicalize_arithmetic64(value: f64) -> u64 {
    if value.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        value.to_bits()
    }
}

/// `-0` sorts before `+0`, so min of those zeros is `-0`.
fn pick_min<T>(order: Ordering, left: T, right: T) -> T {
    if matches!(order, Ordering::Less | Ordering::Equal) {
        return left;
    }
    right
}

/// `+0` sorts after `-0`, so max of those zeros is `+0`.
fn pick_max<T>(order: Ordering, left: T, right: T) -> T {
    if matches!(order, Ordering::Greater | Ordering::Equal) {
        return left;
    }
    right
}

/// Spec: WebAssembly 3.0 §4.3 (`feq`, `fne`, `flt`, `fgt`, `fle`, `fge`).
/// Equality is false when either operand is NaN; inequality is true.
/// `-0` compares equal to `+0`.
fn float_compare(width: FloatWidth, op: FloatCmp, left: Value, right: Value) -> Result<u32, Error> {
    let cond = match (width, left, right) {
        (FloatWidth::F32, Value::F32(lhs), Value::F32(rhs)) => {
            cmp_f32(op, f32::from_bits(lhs), f32::from_bits(rhs))
        }
        (FloatWidth::F64, Value::F64(lhs), Value::F64(rhs)) => {
            cmp_f64(op, f64::from_bits(lhs), f64::from_bits(rhs))
        }
        _ => return Err(Error::broken("float compare")),
    };
    Ok(u32::from(cond))
}

#[allow(clippy::float_cmp)]
fn cmp_f32(op: FloatCmp, left: f32, right: f32) -> bool {
    match op {
        FloatCmp::Eq => left == right,
        FloatCmp::Ne => left != right,
        FloatCmp::Lt => left < right,
        FloatCmp::Gt => left > right,
        FloatCmp::Le => left <= right,
        FloatCmp::Ge => left >= right,
    }
}

#[allow(clippy::float_cmp)]
fn cmp_f64(op: FloatCmp, left: f64, right: f64) -> bool {
    match op {
        FloatCmp::Eq => left == right,
        FloatCmp::Ne => left != right,
        FloatCmp::Lt => left < right,
        FloatCmp::Gt => left > right,
        FloatCmp::Le => left <= right,
        FloatCmp::Ge => left >= right,
    }
}

fn compare(width: Width, op: Cmp, left: Value, right: Value) -> Result<u32, Error> {
    let cond = match (width, left, right) {
        (Width::I32, Value::I32(lhs), Value::I32(rhs)) => cmp_u32(op, lhs, rhs),
        (Width::I64, Value::I64(lhs), Value::I64(rhs)) => cmp_u64(op, lhs, rhs),
        _ => return Err(Error::broken("compare")),
    };
    Ok(u32::from(cond))
}

fn cmp_u32(op: Cmp, left: u32, right: u32) -> bool {
    let signed_l = i32::from_ne_bytes(left.to_ne_bytes());
    let signed_r = i32::from_ne_bytes(right.to_ne_bytes());
    match op {
        Cmp::Eq => left == right,
        Cmp::Ne => left != right,
        Cmp::LtS => signed_l < signed_r,
        Cmp::LtU => left < right,
        Cmp::GtS => signed_l > signed_r,
        Cmp::GtU => left > right,
        Cmp::LeS => signed_l <= signed_r,
        Cmp::LeU => left <= right,
        Cmp::GeS => signed_l >= signed_r,
        Cmp::GeU => left >= right,
    }
}

fn cmp_u64(op: Cmp, left: u64, right: u64) -> bool {
    let signed_l = i64::from_ne_bytes(left.to_ne_bytes());
    let signed_r = i64::from_ne_bytes(right.to_ne_bytes());
    match op {
        Cmp::Eq => left == right,
        Cmp::Ne => left != right,
        Cmp::LtS => signed_l < signed_r,
        Cmp::LtU => left < right,
        Cmp::GtS => signed_l > signed_r,
        Cmp::GtU => left > right,
        Cmp::LeS => signed_l <= signed_r,
        Cmp::LeU => left <= right,
        Cmp::GeS => signed_l >= signed_r,
        Cmp::GeU => left >= right,
    }
}

/// Spec: WebAssembly 3.0 §4.3 (`convert`, `demote`, `promote`, `reinterpret`),
/// numeric `trunc_s` / `trunc_u`, and `trunc_sat_s` / `trunc_sat_u`.
/// Integer-to-float conversion is a Rust `as` cast (IEEE roundTiesToEven) and
/// does not trap. Unsigned conversions read the bits as `u32` or `u64`.
/// Reinterpret copies IEEE-754 bits with `from_bits` and `to_bits` and does
/// not canonicalize a NaN. `trunc_s` and `trunc_u` are partial. `trunc_sat_s`
/// and `trunc_sat_u` use a saturating `as` cast and do not trap.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_lossless,
    clippy::cast_possible_truncation
)]
fn convert(op: Cvt, value: Value) -> Result<Value, Error> {
    match op {
        Cvt::WrapI64 => {
            let Value::I64(bits) = value else {
                return Err(Error::broken("convert"));
            };
            let low = u32::try_from(bits & 0xFFFF_FFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I32(low))
        }
        Cvt::ExtendI32U => {
            let Value::I32(bits) = value else {
                return Err(Error::broken("convert"));
            };
            Ok(Value::I64(u64::from(bits)))
        }
        Cvt::ExtendI32S => Ok(Value::I64(sign_i32_i64(i32_bits(value)?))),
        Cvt::I32Extend8S => {
            let bits = i32_bits(value)?;
            Ok(Value::I32(sign_i8(bits.to_le_bytes()[0])))
        }
        Cvt::I32Extend16S => {
            let bits = i32_bits(value)?;
            let low = u16::try_from(bits & 0xFFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I32(sign_i16(low)))
        }
        Cvt::I64Extend8S => {
            let bits = i64_bits(value)?;
            Ok(Value::I64(sign_i8_i64(bits.to_le_bytes()[0])))
        }
        Cvt::I64Extend16S => {
            let bits = i64_bits(value)?;
            let low = u16::try_from(bits & 0xFFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I64(sign_i16_i64(low)))
        }
        Cvt::I64Extend32S => {
            let bits = i64_bits(value)?;
            let low = u32::try_from(bits & 0xFFFF_FFFF).map_err(|_| Error::broken("convert"))?;
            Ok(Value::I64(sign_i32_i64(low)))
        }
        Cvt::F32ConvertI32S => {
            let signed = i32::from_ne_bytes(i32_bits(value)?.to_ne_bytes());
            Ok(Value::F32((signed as f32).to_bits()))
        }
        Cvt::F32ConvertI32U => Ok(Value::F32((i32_bits(value)? as f32).to_bits())),
        Cvt::F32ConvertI64S => {
            let signed = i64::from_ne_bytes(i64_bits(value)?.to_ne_bytes());
            Ok(Value::F32((signed as f32).to_bits()))
        }
        Cvt::F32ConvertI64U => Ok(Value::F32((i64_bits(value)? as f32).to_bits())),
        Cvt::F32DemoteF64 => Ok(Value::F32(
            (f64::from_bits(f64_bits(value)?) as f32).to_bits(),
        )),
        Cvt::F64ConvertI32S => {
            let signed = i32::from_ne_bytes(i32_bits(value)?.to_ne_bytes());
            Ok(Value::F64((signed as f64).to_bits()))
        }
        Cvt::F64ConvertI32U => Ok(Value::F64((i32_bits(value)? as f64).to_bits())),
        Cvt::F64ConvertI64S => {
            let signed = i64::from_ne_bytes(i64_bits(value)?.to_ne_bytes());
            Ok(Value::F64((signed as f64).to_bits()))
        }
        Cvt::F64ConvertI64U => Ok(Value::F64((i64_bits(value)? as f64).to_bits())),
        Cvt::F64PromoteF32 => Ok(Value::F64(
            (f32::from_bits(f32_bits(value)?) as f64).to_bits(),
        )),
        Cvt::I32TruncF32S => Ok(Value::I32(trunc_i32_s(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF32U => Ok(Value::I32(trunc_i32_u(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF64S => Ok(Value::I32(trunc_i32_s(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncF64U => Ok(Value::I32(trunc_i32_u(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF32S => Ok(Value::I64(trunc_i64_s(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF32U => Ok(Value::I64(trunc_i64_u(finite_trunc_f32(f32_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF64S => Ok(Value::I64(trunc_i64_s(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I64TruncF64U => Ok(Value::I64(trunc_i64_u(finite_trunc_f64(f64_bits(
            value,
        )?)?)?)),
        Cvt::I32TruncSatF32S => Ok(Value::I32(sat_f32_i32_s(f32_bits(value)?))),
        Cvt::I32TruncSatF32U => Ok(Value::I32(sat_f32_i32_u(f32_bits(value)?))),
        Cvt::I32TruncSatF64S => Ok(Value::I32(sat_f64_i32_s(f64_bits(value)?))),
        Cvt::I32TruncSatF64U => Ok(Value::I32(sat_f64_i32_u(f64_bits(value)?))),
        Cvt::I64TruncSatF32S => Ok(Value::I64(sat_f32_i64_s(f32_bits(value)?))),
        Cvt::I64TruncSatF32U => Ok(Value::I64(sat_f32_i64_u(f32_bits(value)?))),
        Cvt::I64TruncSatF64S => Ok(Value::I64(sat_f64_i64_s(f64_bits(value)?))),
        Cvt::I64TruncSatF64U => Ok(Value::I64(sat_f64_i64_u(f64_bits(value)?))),
        Cvt::I32ReinterpretF32 => Ok(Value::I32(f32::from_bits(f32_bits(value)?).to_bits())),
        Cvt::I64ReinterpretF64 => Ok(Value::I64(f64::from_bits(f64_bits(value)?).to_bits())),
        Cvt::F32ReinterpretI32 => Ok(Value::F32(f32::from_bits(i32_bits(value)?).to_bits())),
        Cvt::F64ReinterpretI64 => Ok(Value::F64(f64::from_bits(i64_bits(value)?).to_bits())),
    }
}

fn i32_bits(value: Value) -> Result<u32, Error> {
    match value {
        Value::I32(bits) => Ok(bits),
        Value::I64(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn i64_bits(value: Value) -> Result<u64, Error> {
    match value {
        Value::I64(bits) => Ok(bits),
        Value::I32(_)
        | Value::F32(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn f32_bits(value: Value) -> Result<u32, Error> {
    match value {
        Value::F32(bits) => Ok(bits),
        Value::I32(_)
        | Value::I64(_)
        | Value::F64(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

fn f64_bits(value: Value) -> Result<u64, Error> {
    match value {
        Value::F64(bits) => Ok(bits),
        Value::I32(_)
        | Value::I64(_)
        | Value::F32(_)
        | Value::V128(_)
        | Value::FuncRef(_)
        | Value::ExnRef(_)
        | Value::ContRef(_)
        | Value::ExternRef(_)
        | Value::NullRef(_)
        | Value::I31Ref(_)
        | Value::StructRef(_)
        | Value::ArrayRef(_) => Err(Error::broken("convert")),
    }
}

// Signed bounds are `-2^(N-1)` inclusive and `2^(N-1)` exclusive.
// Unsigned bounds are `0` inclusive and `2^N` exclusive. `-0` compares equal
// to `+0`, so it stays in range and becomes 0. `trunc(z)` is integral, so
// this matches `-2^(N-1) - 1 < trunc(z) < 2^(N-1)` and `-1 < trunc(z) < 2^N`.
// `-2^63 - 1` is not an f32 or f64 value; exactly `-2^63` is in range.
const I32_S_MIN: f64 = -2_147_483_648.0;
const I32_S_MAX: f64 = 2_147_483_648.0;
const I32_U_MAX: f64 = 4_294_967_296.0;
const I64_S_MIN: f64 = -9_223_372_036_854_775_808.0;
const I64_S_MAX: f64 = 9_223_372_036_854_775_808.0;
const I64_U_MAX: f64 = 18_446_744_073_709_551_616.0;

/// Spec: WebAssembly 3.0 numeric `trunc_s` and `trunc_u`. Toward zero.
/// NaN and infinity trap here. The integer conversion traps out of range
/// before `as`, which would otherwise saturate and turn NaN into 0.
/// Saturating trunc must not call this.
fn finite_trunc_f32(bits: u32) -> Result<f64, Trap> {
    let value = f32::from_bits(bits);
    if value.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    Ok(f64::from(value.trunc()))
}

fn finite_trunc_f64(bits: u64) -> Result<f64, Trap> {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    Ok(value.trunc())
}

#[allow(clippy::cast_possible_truncation)]
fn trunc_i32_s(truncated: f64) -> Result<u32, Trap> {
    if !(I32_S_MIN..I32_S_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    let signed = truncated as i32;
    Ok(u32::from_ne_bytes(signed.to_ne_bytes()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_i32_u(truncated: f64) -> Result<u32, Trap> {
    if !(0.0..I32_U_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(truncated as u32)
}

#[allow(clippy::cast_possible_truncation)]
fn trunc_i64_s(truncated: f64) -> Result<u64, Trap> {
    if !(I64_S_MIN..I64_S_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    let signed = truncated as i64;
    Ok(u64::from_ne_bytes(signed.to_ne_bytes()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn trunc_i64_u(truncated: f64) -> Result<u64, Trap> {
    if !(0.0..I64_U_MAX).contains(&truncated) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(truncated as u64)
}

/// Spec: WebAssembly 3.0 `trunc_sat_s` and `trunc_sat_u`. Toward zero.
/// NaN is 0. Out-of-range values, including infinities, saturate. These do
/// not trap. A Rust float-to-int `as` matches this operator and must not be
/// used for non-saturating trunc.
#[allow(clippy::cast_possible_truncation)]
fn sat_f32_i32_s(bits: u32) -> u32 {
    let signed = f32::from_bits(bits) as i32;
    u32::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f32_i32_u(bits: u32) -> u32 {
    f32::from_bits(bits) as u32
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f64_i32_s(bits: u64) -> u32 {
    let signed = f64::from_bits(bits) as i32;
    u32::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f64_i32_u(bits: u64) -> u32 {
    f64::from_bits(bits) as u32
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f32_i64_s(bits: u32) -> u64 {
    let signed = f32::from_bits(bits) as i64;
    u64::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f32_i64_u(bits: u32) -> u64 {
    f32::from_bits(bits) as u64
}

#[allow(clippy::cast_possible_truncation)]
fn sat_f64_i64_s(bits: u64) -> u64 {
    let signed = f64::from_bits(bits) as i64;
    u64::from_ne_bytes(signed.to_ne_bytes())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn sat_f64_i64_u(bits: u64) -> u64 {
    f64::from_bits(bits) as u64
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
}

impl Instance {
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
}
