use super::*;

/// The mutable state of one memory, shared across agents. Byte storage and
/// the page count move together under one lock because `memory.grow`
/// re-sizes both indivisibly; immutable type facts live outside it.
#[derive(Debug)]
pub(super) struct MemoryState {
    bytes: Vec<u8>,
    pages: u64,
    generation: u64,
    pub(super) waiters: crate::threads::WaiterQueue,
}

/// The shareable core of one linear memory. Instances in different agents
/// hold their own thin wrappers around one `Arc` of this, so writes are
/// visible across threads and every access is indivisible at the lock
/// granularity — a strictly stronger ordering than the wasm memory model
/// requires.
#[derive(Debug)]
pub(crate) struct MemoryCore {
    pub(super) state: std::sync::Mutex<MemoryState>,
    waiters_cv: std::sync::Condvar,
    maximum: Option<u64>,
    memory64: bool,
    shared: bool,
    pagesize: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct LinearMemory {
    pub(super) core: std::sync::Arc<MemoryCore>,
}

impl LinearMemory {
    pub(super) fn new(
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
                    generation: 0,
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
    pub(super) fn same_core(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.core, &other.core)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.core
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    pub(super) fn byte_len(&self) -> usize {
        self.lock().bytes.len()
    }

    pub(super) fn pages(&self) -> u64 {
        self.lock().pages
    }

    pub(super) fn generation(&self) -> u64 {
        self.lock().generation
    }

    pub(super) fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        let state = self.lock();
        f(&state.bytes)
    }

    pub(super) fn with_bytes_mut<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> R {
        let mut state = self.lock();
        f(&mut state.bytes)
    }

    fn maximum(&self) -> Option<u64> {
        self.core.maximum
    }

    pub(super) fn is_memory64(&self) -> bool {
        self.core.memory64
    }

    pub(super) fn is_shared(&self) -> bool {
        self.core.shared
    }

    /// Read `size` bytes into a fixed buffer. Loads are at most 16 bytes.
    pub(super) fn load_bytes(&self, start: usize, size: usize) -> Option<[u8; 16]> {
        let state = self.lock();
        let slice = state.bytes.get(start..start + size)?;
        let mut out = [0u8; 16];
        out.get_mut(..size)?.copy_from_slice(slice);
        Some(out)
    }

    pub(super) fn store_bytes(&self, start: usize, bytes: &[u8]) -> bool {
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

    pub(super) fn write_from_slice(&self, start: usize, src: &[u8]) -> bool {
        self.store_bytes(start, src)
    }

    pub(super) fn read_into(&self, start: usize, count: usize) -> Option<Vec<u8>> {
        let state = self.lock();
        state.bytes.get(start..start + count).map(Vec::from)
    }

    /// Grow by `delta` pages, returning the previous page count. A failed
    /// growth writes nothing.
    pub(super) fn grow_pages(&self, delta: u64) -> Option<u64> {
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
        state.generation = state.generation.saturating_add(1);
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

impl StoreInner {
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
    pub(super) fn atomic_memory_op(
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
    pub(super) fn atomic_wait(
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
    pub(super) fn atomic_notify(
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

    pub(super) fn memory_op(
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

    pub(super) fn memory_fill(
        &mut self,
        env: usize,
        stack: &mut Vec<Value>,
        index: u32,
    ) -> Result<(), Error> {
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
    pub(super) fn memory_copy(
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
    pub(super) fn memory_init(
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

    /// Empty one data segment. Memory is not written. A second drop succeeds.
    pub(super) fn data_drop(&mut self, env: usize, data: u32) -> Result<(), Error> {
        let segment = self
            .env_mut(env)?
            .module
            .data
            .get_mut(to_index(data)?)
            .ok_or(Error::broken("data"))?;
        segment.bytes = Vec::new();
        Ok(())
    }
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
pub(super) fn init_data(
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

pub(super) fn allocate_memory(ty: MemType) -> Result<LinearMemory, Error> {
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

pub(super) fn check_shared_memory(declared: MemType, shared: &SharedMemory) -> Result<(), Error> {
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
pub(super) fn import_memory(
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

/// Compute the effective address of one memory access.
///
/// Spec: WebAssembly 3.0 §2.4.5 (Memory Instructions), §4.6.5, and the
/// memory64 proposal. The dynamic address (zero-extended from `i32` or full
/// width `i64`), the static offset, and the access size are added without
/// wrapping; any byte outside the current memory traps.
pub(super) fn address(addr: u64, offset: u64, size: usize, len: usize) -> Result<usize, Trap> {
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

pub(super) fn sign_i8(byte: u8) -> u32 {
    let signed = i32::from(i8::from_ne_bytes([byte]));
    u32::from_ne_bytes(signed.to_ne_bytes())
}

pub(super) fn sign_i16(bits: u16) -> u32 {
    let signed = i32::from(i16::from_ne_bytes(bits.to_ne_bytes()));
    u32::from_ne_bytes(signed.to_ne_bytes())
}

pub(super) fn sign_i8_i64(byte: u8) -> u64 {
    let signed = i64::from(i8::from_ne_bytes([byte]));
    u64::from_ne_bytes(signed.to_ne_bytes())
}

pub(super) fn sign_i16_i64(bits: u16) -> u64 {
    let signed = i64::from(i16::from_ne_bytes(bits.to_ne_bytes()));
    u64::from_ne_bytes(signed.to_ne_bytes())
}

pub(super) fn sign_i32_i64(bits: u32) -> u64 {
    let signed = i64::from(i32::from_ne_bytes(bits.to_ne_bytes()));
    u64::from_ne_bytes(signed.to_ne_bytes())
}
