//! WebAssembly threads proposal: shared memory types and the atomic
//! instruction subset.
//!
//! Spec: WebAssembly threads proposal (shared memory types, atomic memory
//! instructions, and wait/notify). The core rules reused here are WebAssembly
//! 3.0 §2.5.8 (memory types), §3.4.5 (memory instruction validation), and
//! §5.4.5 (memory instruction binary format).
//!
//! A memory is shared when limits flag bit 1 is set. A shared memory must
//! declare a maximum and must use the default 64 KiB page size, because every
//! 64-bit atomic access must be able to observe a naturally aligned cell.
//! Atomic memory instructions carry the natural alignment as their memory
//! argument; `memory.atomic.fence` names no memory. Atomic loads, stores,
//! read-modify-writes, compare-exchange, and notify are valid on both shared
//! and unshared memories; only `memory.atomic.wait32/64` traps when the
//! selected memory is unshared.
//!
//! The interpreter executes the same instruction set over its shared store in
//! `exec`. This module names the encoding, the value semantics, and the
//! [`WaiterQueue`] that orders suspended agents, so embedders and tests can
//! decode and exercise them without building a module. Wait and notify are
//! decoded here; suspension remains the shared store's job because a
//! single-agent byte view has no other agent to notify it.

use std::collections::VecDeque;
use std::ops::Range;

use crate::error::{Error, Trap};
use crate::types::{MemType, max_pages};

/// Page size of every shared memory, in bytes.
const SHARED_PAGE_BYTES: u32 = 65_536;

/// A validated shared memory type.
///
/// Spec: WebAssembly threads proposal (shared memory types). The wrapped
/// [`MemType`] always has `shared` set, a maximum, and the 64 KiB page size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedMemoryType {
    minimum: u64,
    maximum: u64,
    memory64: bool,
}

impl SharedMemoryType {
    /// Validate `memory` as a shared memory type.
    ///
    /// # Errors
    /// The type is not shared, has no maximum, does not use the 64 KiB page
    /// size, or its limits do not satisfy the index-space bounds.
    pub fn new(memory: MemType) -> Result<Self, Error> {
        if !memory.shared {
            return Err(Error::invalid("shared memory required"));
        }
        if memory.pagesize != SHARED_PAGE_BYTES {
            return Err(Error::invalid("shared memory page size"));
        }
        let Some(maximum) = memory.maximum else {
            return Err(Error::invalid("shared memory must have maximum"));
        };
        let bound = max_pages(memory.memory64, SHARED_PAGE_BYTES);
        if memory.minimum > bound {
            return Err(Error::invalid("memory minimum"));
        }
        if maximum < memory.minimum || maximum > bound {
            return Err(Error::invalid("memory maximum"));
        }
        Ok(Self {
            minimum: memory.minimum,
            maximum,
            memory64: memory.memory64,
        })
    }

    /// Declared initial page count.
    #[must_use]
    pub const fn minimum(self) -> u64 {
        self.minimum
    }

    /// Declared maximum page count. Shared memories always have one.
    #[must_use]
    pub const fn maximum(self) -> u64 {
        self.maximum
    }

    /// Whether addresses, sizes, and limits are 64-bit.
    #[must_use]
    pub const fn is_memory64(self) -> bool {
        self.memory64
    }

    /// Byte size of [`Self::maximum`] pages, or `None` when that size does not
    /// fit in 64 bits.
    #[must_use]
    pub fn maximum_bytes(self) -> Option<u64> {
        self.maximum.checked_mul(u64::from(SHARED_PAGE_BYTES))
    }

    /// The underlying type, with `shared` set.
    #[must_use]
    pub const fn mem_type(self) -> MemType {
        MemType {
            minimum: self.minimum,
            maximum: Some(self.maximum),
            memory64: self.memory64,
            shared: true,
            pagesize: SHARED_PAGE_BYTES,
        }
    }
}

/// Identity of one waiter in a [`WaiterQueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WaiterId(u64);

/// One agent suspended by `memory.atomic.wait32/64`.
#[derive(Clone, Copy, Debug)]
struct Waiter {
    id: u64,
    address: u64,
    woken: bool,
}

/// FIFO queue of agents suspended on shared-memory addresses.
///
/// Spec: WebAssembly threads proposal (wait and notify). `notify` marks the
/// oldest unmarked waiters at one effective address, up to its count. A marked
/// waiter stays queued until its own agent resumes, so a later notify never
/// counts it again and waiters behind it keep their arrival order. A waiter
/// whose timeout expires leaves the queue without a wake.
#[derive(Debug, Default)]
pub(crate) struct WaiterQueue {
    waiters: VecDeque<Waiter>,
    next_id: u64,
}

impl WaiterQueue {
    /// An empty queue.
    pub(crate) const fn new() -> Self {
        Self {
            waiters: VecDeque::new(),
            next_id: 0,
        }
    }

    /// Queue a waiter on `address` and return its identity.
    pub(crate) fn enqueue(&mut self, address: u64) -> WaiterId {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.waiters.push_back(Waiter {
            id,
            address,
            woken: false,
        });
        WaiterId(id)
    }

    /// Whether `id` is queued and has been marked by a notify.
    pub(crate) fn is_woken(&self, id: WaiterId) -> bool {
        self.waiters
            .iter()
            .any(|waiter| waiter.id == id.0 && waiter.woken)
    }

    /// Remove `id` and report whether it had been marked by a notify.
    pub(crate) fn remove(&mut self, id: WaiterId) -> bool {
        match self.waiters.iter().position(|waiter| waiter.id == id.0) {
            Some(position) => self
                .waiters
                .remove(position)
                .is_some_and(|waiter| waiter.woken),
            None => false,
        }
    }

    /// Mark up to `count` unmarked waiters at `address` in arrival order and
    /// return how many were marked. A zero count marks nobody.
    pub(crate) fn notify(&mut self, address: u64, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let mut woken = 0u32;
        for waiter in &mut self.waiters {
            if waiter.address == address && !waiter.woken {
                waiter.woken = true;
                woken = woken.wrapping_add(1);
                if woken >= count {
                    break;
                }
            }
        }
        woken
    }

    /// Waiters queued on `address`, including marked ones that have not yet
    /// resumed. Test instrumentation; the proposal exposes no waiter count.
    #[cfg(test)]
    pub(crate) fn len_at(&self, address: u64) -> usize {
        self.waiters
            .iter()
            .filter(|waiter| waiter.address == address)
            .count()
    }
}

/// Atomic access width.
///
/// Sub-width accesses still use the full width's operand type: `i32.atomic.load8_u`
/// pops an `i32` address and pushes a zero-extended `i32`.
///
/// Spec: WebAssembly threads proposal (atomic memory accesses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicAccess {
    I32,
    I64,
    I32x8,
    I32x16,
    I64x8,
    I64x16,
    I64x32,
}

impl AtomicAccess {
    /// Bytes transferred by this access.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Self::I32x8 | Self::I64x8 => 1,
            Self::I32x16 | Self::I64x16 => 2,
            Self::I32 | Self::I64x32 => 4,
            Self::I64 => 8,
        }
    }

    /// Whether the operand and result type is `i64`.
    #[must_use]
    pub const fn is_i64(self) -> bool {
        matches!(self, Self::I64 | Self::I64x8 | Self::I64x16 | Self::I64x32)
    }
}

/// Atomic read-modify-write operator.
///
/// Spec: WebAssembly threads proposal (atomic read-modify-write instructions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RmwOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    /// `rmw.xchg`: store the operand and return the old value.
    Xchg,
}

/// One `0xFE`-prefixed atomic memory instruction.
///
/// `subopcode` is the immediate following the prefix. A `fence` carries one
/// further zero byte that this decoder does not consume.
///
/// Spec: WebAssembly threads proposal (atomic instruction encodings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicInstruction {
    /// `memory.atomic.notify`: pops address and count, pushes the woken count.
    Notify,
    /// `memory.atomic.wait32`: pops address, expected, and timeout, pushes a status.
    Wait32,
    /// `memory.atomic.wait64`: pops address, expected, and timeout, pushes a status.
    Wait64,
    /// `atomic.fence`: no operands and no result.
    Fence,
    Load(AtomicAccess),
    Store(AtomicAccess),
    Rmw(RmwOp, AtomicAccess),
    /// `cmpxchg`: pops address, expected, and replacement, pushes the old value.
    Cmpxchg(AtomicAccess),
}

impl AtomicInstruction {
    /// Decode the sub-opcode after the `0xFE` prefix.
    ///
    /// Returns `None` for the reserved gaps and for any other value.
    #[must_use]
    pub fn decode(subopcode: u32) -> Option<Self> {
        match subopcode {
            0x00 => Some(Self::Notify),
            0x01 => Some(Self::Wait32),
            0x02 => Some(Self::Wait64),
            0x03 => Some(Self::Fence),
            0x10..=0x16 => access_at(subopcode - 0x10).map(Self::Load),
            0x17..=0x1D => access_at(subopcode - 0x17).map(Self::Store),
            0x1E..=0x24 => access_at(subopcode - 0x1E).map(|access| Self::Rmw(RmwOp::Add, access)),
            0x25..=0x2B => access_at(subopcode - 0x25).map(|access| Self::Rmw(RmwOp::Sub, access)),
            0x2C..=0x32 => access_at(subopcode - 0x2C).map(|access| Self::Rmw(RmwOp::And, access)),
            0x33..=0x39 => access_at(subopcode - 0x33).map(|access| Self::Rmw(RmwOp::Or, access)),
            0x3A..=0x40 => access_at(subopcode - 0x3A).map(|access| Self::Rmw(RmwOp::Xor, access)),
            0x41..=0x47 => access_at(subopcode - 0x41).map(|access| Self::Rmw(RmwOp::Xchg, access)),
            0x48..=0x4E => access_at(subopcode - 0x48).map(Self::Cmpxchg),
            _ => None,
        }
    }

    /// The sub-opcode that decodes to this instruction.
    #[must_use]
    pub const fn subopcode(self) -> u32 {
        match self {
            Self::Notify => 0x00,
            Self::Wait32 => 0x01,
            Self::Wait64 => 0x02,
            Self::Fence => 0x03,
            Self::Load(access) => 0x10 + access_order(access),
            Self::Store(access) => 0x17 + access_order(access),
            Self::Rmw(kind, access) => rmw_base(kind) + access_order(access),
            Self::Cmpxchg(access) => 0x48 + access_order(access),
        }
    }

    /// Natural alignment exponent stored in the memory argument.
    ///
    /// The threads proposal requires the declared alignment to equal this
    /// exponent exactly; plain loads and stores may declare less.
    #[must_use]
    pub const fn alignment(self) -> u32 {
        match self {
            Self::Fence => 0,
            Self::Notify | Self::Wait32 => 2,
            Self::Wait64 => 3,
            Self::Load(access)
            | Self::Store(access)
            | Self::Rmw(_, access)
            | Self::Cmpxchg(access) => access_alignment(access),
        }
    }

    /// Bytes touched in linear memory. Zero for `fence`, which names no memory.
    #[must_use]
    pub const fn access_size(self) -> u32 {
        match self {
            Self::Fence => 0,
            Self::Notify | Self::Wait32 => 4,
            Self::Wait64 => 8,
            Self::Load(access)
            | Self::Store(access)
            | Self::Rmw(_, access)
            | Self::Cmpxchg(access) => access.bytes(),
        }
    }

    /// Whether `memory.atomic.wait32/64` requires the selected memory to be
    /// shared. The wait operators trap when used with an unshared memory; all
    /// other atomic memory instructions (including `notify` and `fence`) are
    /// valid on both shared and unshared memories.
    ///
    /// Spec: WebAssembly threads proposal (wait and notify operators).
    #[must_use]
    pub const fn requires_shared_memory(self) -> bool {
        matches!(self, Self::Wait32 | Self::Wait64)
    }

    /// Whether executing this instruction against `memory` traps because a
    /// wait targets unshared memory.
    ///
    /// # Errors
    /// The instruction is a wait and `memory` is not shared.
    pub fn check_memory(self, memory: MemType) -> Result<(), Error> {
        if self.requires_shared_memory() && !memory.shared {
            return Err(Trap::UnsharedMemory.into());
        }
        Ok(())
    }
}

const ACCESS_ORDER: [AtomicAccess; 7] = [
    AtomicAccess::I32,
    AtomicAccess::I64,
    AtomicAccess::I32x8,
    AtomicAccess::I32x16,
    AtomicAccess::I64x8,
    AtomicAccess::I64x16,
    AtomicAccess::I64x32,
];

fn access_at(index: u32) -> Option<AtomicAccess> {
    usize::try_from(index)
        .ok()
        .and_then(|index| ACCESS_ORDER.get(index).copied())
}

const fn access_order(access: AtomicAccess) -> u32 {
    match access {
        AtomicAccess::I32 => 0,
        AtomicAccess::I64 => 1,
        AtomicAccess::I32x8 => 2,
        AtomicAccess::I32x16 => 3,
        AtomicAccess::I64x8 => 4,
        AtomicAccess::I64x16 => 5,
        AtomicAccess::I64x32 => 6,
    }
}

const fn access_alignment(access: AtomicAccess) -> u32 {
    match access {
        AtomicAccess::I32 => 2,
        AtomicAccess::I64 => 3,
        AtomicAccess::I32x8 | AtomicAccess::I64x8 => 0,
        AtomicAccess::I32x16 | AtomicAccess::I64x16 => 1,
        AtomicAccess::I64x32 => 2,
    }
}

const fn rmw_base(kind: RmwOp) -> u32 {
    match kind {
        RmwOp::Add => 0x1E,
        RmwOp::Sub => 0x25,
        RmwOp::And => 0x2C,
        RmwOp::Or => 0x33,
        RmwOp::Xor => 0x3A,
        RmwOp::Xchg => 0x41,
    }
}

/// A byte-addressed memory view with the atomic value semantics of the threads
/// proposal.
///
/// Every atomic access must be naturally aligned and in bounds; otherwise it
/// traps. Loads, stores, read-modify-writes, compare-exchange, and notify are
/// valid on both shared and unshared memories; a wait on unshared memory
/// traps. A single agent observes the same indivisible read-modify-write
/// behavior the interpreter's shared store provides, because each operation
/// reads and writes under one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtomicMemory {
    bytes: Vec<u8>,
    shared: bool,
}

impl AtomicMemory {
    /// Wrap `bytes` as a memory view. `shared` is the memory's limits flag.
    #[must_use]
    pub fn new(bytes: Vec<u8>, shared: bool) -> Self {
        Self { bytes, shared }
    }

    /// Whether this view is backed by a shared memory.
    #[must_use]
    pub const fn is_shared(&self) -> bool {
        self.shared
    }

    /// The underlying bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `i32.atomic.load` and friends: read `access` bytes little-endian and
    /// zero-extend. Allowed on shared and unshared memories.
    ///
    /// # Errors
    /// The access is unaligned or out of bounds.
    pub fn load(&self, access: AtomicAccess, address: u64) -> Result<u64, Error> {
        let range = self.range(access.bytes(), address)?;
        let bytes = self.bytes.get(range).ok_or(Error::broken("atomic load"))?;
        Ok(read_bits(bytes))
    }

    /// `i32.atomic.store` and friends: write the low `access` bytes of `value`
    /// little-endian. Allowed on shared and unshared memories.
    ///
    /// # Errors
    /// The access is unaligned or out of bounds.
    pub fn store(&mut self, access: AtomicAccess, address: u64, value: u64) -> Result<(), Error> {
        let range = self.range(access.bytes(), address)?;
        let mask = width_mask(access.bytes());
        let bytes = self
            .bytes
            .get_mut(range)
            .ok_or(Error::broken("atomic store"))?;
        write_bits(bytes, value & mask);
        Ok(())
    }

    /// One atomic read-modify-write: compute from the masked old value, write
    /// the result, and return the masked old value. Allowed on shared and
    /// unshared memories.
    ///
    /// # Errors
    /// The access is unaligned or out of bounds.
    pub fn rmw(
        &mut self,
        op: RmwOp,
        access: AtomicAccess,
        address: u64,
        operand: u64,
    ) -> Result<u64, Error> {
        let range = self.range(access.bytes(), address)?;
        let mask = width_mask(access.bytes());
        let old = read_bits(
            self.bytes
                .get(range.clone())
                .ok_or(Error::broken("atomic rmw"))?,
        ) & mask;
        let operand = operand & mask;
        let new = match op {
            RmwOp::Add => old.wrapping_add(operand),
            RmwOp::Sub => old.wrapping_sub(operand),
            RmwOp::And => old & operand,
            RmwOp::Or => old | operand,
            RmwOp::Xor => old ^ operand,
            RmwOp::Xchg => operand,
        } & mask;
        let bytes = self
            .bytes
            .get_mut(range)
            .ok_or(Error::broken("atomic rmw"))?;
        write_bits(bytes, new);
        Ok(old)
    }

    /// `cmpxchg`: store `replacement` when the masked memory value equals the
    /// masked `expected`, and always return the masked old value. Allowed on
    /// shared and unshared memories.
    ///
    /// # Errors
    /// The access is unaligned or out of bounds.
    pub fn compare_exchange(
        &mut self,
        access: AtomicAccess,
        address: u64,
        expected: u64,
        replacement: u64,
    ) -> Result<u64, Error> {
        let range = self.range(access.bytes(), address)?;
        let mask = width_mask(access.bytes());
        let old = read_bits(
            self.bytes
                .get(range.clone())
                .ok_or(Error::broken("atomic cmpxchg"))?,
        ) & mask;
        if old == (expected & mask) {
            let bytes = self
                .bytes
                .get_mut(range)
                .ok_or(Error::broken("atomic cmpxchg"))?;
            write_bits(bytes, replacement & mask);
        }
        Ok(old)
    }

    /// `memory.atomic.notify` in a single-agent view. No agent can be waiting
    /// on this view, so the woken count is zero; alignment and bounds still
    /// apply. Allowed on shared and unshared memories.
    ///
    /// # Errors
    /// The address is unaligned or out of bounds.
    pub fn notify(&self, address: u64) -> Result<u32, Error> {
        self.range(4, address)?;
        Ok(0)
    }

    /// Execute `instruction` at `address` with its stack operands in push
    /// order. Loads, stores, read-modify-writes, compare-exchange, notify,
    /// fence, and finite or not-equal waits run. A matching infinite wait is
    /// refused because this single-agent view has no waiter queue that another
    /// agent could notify.
    ///
    /// # Errors
    /// The instruction traps, its operands are missing, or a matching infinite
    /// wait is requested.
    pub fn execute(
        &mut self,
        instruction: AtomicInstruction,
        address: u64,
        operands: &[u64],
    ) -> Result<Option<u64>, Error> {
        match instruction {
            AtomicInstruction::Fence => Ok(None),
            AtomicInstruction::Load(access) => self.load(access, address).map(Some),
            AtomicInstruction::Store(access) => {
                self.store(access, address, operand(operands, 0)?)?;
                Ok(None)
            }
            AtomicInstruction::Rmw(op, access) => self
                .rmw(op, access, address, operand(operands, 0)?)
                .map(Some),
            AtomicInstruction::Cmpxchg(access) => self
                .compare_exchange(
                    access,
                    address,
                    operand(operands, 0)?,
                    operand(operands, 1)?,
                )
                .map(Some),
            AtomicInstruction::Notify => {
                operand(operands, 0)?;
                self.notify(address).map(|woken| Some(u64::from(woken)))
            }
            AtomicInstruction::Wait32 | AtomicInstruction::Wait64 => {
                let wide = matches!(instruction, AtomicInstruction::Wait64);
                let expected = operand(operands, 0)?;
                let timeout = operand(operands, 1)?;
                let size = if wide { 8 } else { 4 };
                self.check_alignment(size, address)?;
                if !self.shared {
                    return Err(Trap::UnsharedMemory.into());
                }
                let range = self.range(size, address)?;
                let mask = width_mask(size);
                let loaded =
                    read_bits(self.bytes.get(range).ok_or(Error::broken("atomic wait"))?) & mask;
                if loaded != (expected & mask) {
                    return Ok(Some(1));
                }
                if timeout.cast_signed() < 0 {
                    return Err(Error::unsupported("atomic wait"));
                }
                Ok(Some(2))
            }
        }
    }

    fn check_alignment(&self, size: u32, address: u64) -> Result<(), Error> {
        let width = u64::from(size);
        if width > 1 && !address.is_multiple_of(width) {
            return Err(Trap::UnalignedAtomic.into());
        }
        Ok(())
    }

    /// Check natural alignment and bounds.
    fn range(&self, size: u32, address: u64) -> Result<Range<usize>, Error> {
        self.check_alignment(size, address)?;
        let width = u64::from(size);
        let end = address
            .checked_add(width)
            .ok_or(Error::Trap(Trap::OutOfBoundsMemory))?;
        let start = usize::try_from(address).map_err(|_| Error::Trap(Trap::OutOfBoundsMemory))?;
        let end = usize::try_from(end).map_err(|_| Error::Trap(Trap::OutOfBoundsMemory))?;
        if end > self.bytes.len() {
            return Err(Error::Trap(Trap::OutOfBoundsMemory));
        }
        Ok(start..end)
    }
}

fn operand(operands: &[u64], index: usize) -> Result<u64, Error> {
    operands
        .get(index)
        .copied()
        .ok_or(Error::broken("atomic operands"))
}

const fn width_mask(size: u32) -> u64 {
    match size {
        1 => 0xFF,
        2 => 0xFFFF,
        4 => 0xFFFF_FFFF,
        _ => u64::MAX,
    }
}

fn read_bits(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0u64, |bits, byte| (bits << 8) | u64::from(*byte))
}

fn write_bits(dst: &mut [u8], bits: u64) {
    let raw = bits.to_le_bytes();
    for (dst_byte, src_byte) in dst.iter_mut().zip(raw) {
        *dst_byte = src_byte;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AtomicAccess, AtomicInstruction, AtomicMemory, RmwOp, SharedMemoryType, WaiterQueue,
    };
    use crate::error::{Error, Trap};
    use crate::types::MemType;
    use crate::{ImportValue, Instance, MemoryCoreHandle, Module, SharedMemory, Value};
    use std::sync::mpsc;
    use std::time::Duration;

    fn shared(minimum: u64, maximum: u64, memory64: bool) -> MemType {
        MemType {
            minimum,
            maximum: Some(maximum),
            memory64,
            shared: true,
            pagesize: 65_536,
        }
    }

    #[test]
    fn decode_round_trips_every_atomic_subopcode() {
        let mut decoded = 0;
        for subopcode in 0x00..=0x4E_u32 {
            let Some(instruction) = AtomicInstruction::decode(subopcode) else {
                assert!(
                    (0x04..=0x0F).contains(&subopcode),
                    "unexpected gap at {subopcode:#04X}"
                );
                continue;
            };
            assert_eq!(instruction.subopcode(), subopcode);
            decoded += 1;
        }
        // 4 wait/notify/fence opcodes and 63 access opcodes.
        assert_eq!(decoded, 67);
        assert!(AtomicInstruction::decode(0x4F).is_none());
        assert!(AtomicInstruction::decode(0xFF).is_none());
    }

    #[test]
    fn decode_names_widths_alignments_and_operands() {
        assert_eq!(
            AtomicInstruction::decode(0x10),
            Some(AtomicInstruction::Load(AtomicAccess::I32))
        );
        assert_eq!(
            AtomicInstruction::decode(0x14),
            Some(AtomicInstruction::Load(AtomicAccess::I64x8))
        );
        assert_eq!(
            AtomicInstruction::decode(0x1F),
            Some(AtomicInstruction::Rmw(RmwOp::Add, AtomicAccess::I64))
        );
        assert_eq!(
            AtomicInstruction::decode(0x47),
            Some(AtomicInstruction::Rmw(RmwOp::Xchg, AtomicAccess::I64x32))
        );
        assert_eq!(
            AtomicInstruction::decode(0x4E),
            Some(AtomicInstruction::Cmpxchg(AtomicAccess::I64x32))
        );
        assert_eq!(
            AtomicInstruction::decode(0x00),
            Some(AtomicInstruction::Notify)
        );
        assert_eq!(
            AtomicInstruction::decode(0x02),
            Some(AtomicInstruction::Wait64)
        );

        let i32_load = AtomicInstruction::Load(AtomicAccess::I32);
        assert_eq!(i32_load.alignment(), 2);
        assert_eq!(i32_load.access_size(), 4);
        let i64x8_load = AtomicInstruction::Load(AtomicAccess::I64x8);
        assert_eq!(i64x8_load.alignment(), 0);
        assert_eq!(i64x8_load.access_size(), 1);
        assert_eq!(AtomicInstruction::Notify.alignment(), 2);
        assert_eq!(AtomicInstruction::Notify.access_size(), 4);
        assert_eq!(AtomicInstruction::Wait64.alignment(), 3);
        assert_eq!(AtomicInstruction::Wait64.access_size(), 8);
        assert_eq!(AtomicInstruction::Fence.alignment(), 0);
        assert_eq!(AtomicInstruction::Fence.access_size(), 0);
    }

    #[test]
    fn every_decoded_access_uses_its_natural_alignment_and_only_waits_need_shared_memory() {
        let shared_mem = shared(0, 1, false);
        let unshared_mem = MemType {
            shared: false,
            ..shared_mem
        };
        for subopcode in 0x00..=0x4E_u32 {
            let Some(instruction) = AtomicInstruction::decode(subopcode) else {
                continue;
            };
            if instruction == AtomicInstruction::Fence {
                assert!(!instruction.requires_shared_memory());
                assert_eq!(instruction.access_size(), 0);
                assert!(instruction.check_memory(unshared_mem).is_ok());
                continue;
            }
            let wait = matches!(
                instruction,
                AtomicInstruction::Wait32 | AtomicInstruction::Wait64
            );
            assert_eq!(instruction.requires_shared_memory(), wait);
            assert_eq!(
                1u32 << instruction.alignment(),
                instruction.access_size(),
                "subopcode {subopcode:#04X}"
            );
            assert!(instruction.check_memory(shared_mem).is_ok());
            if wait {
                assert_eq!(
                    instruction.check_memory(unshared_mem),
                    Err(Error::Trap(Trap::UnsharedMemory))
                );
            } else {
                // The threads proposal allows every atomic operation except
                // wait to run on unshared memory.
                assert!(instruction.check_memory(unshared_mem).is_ok());
            }
        }
    }

    #[test]
    fn shared_memory_type_requires_shared_maximum_and_default_page_size() -> Result<(), Error> {
        let ty = SharedMemoryType::new(shared(1, 2, false))?;
        assert_eq!(ty.minimum(), 1);
        assert_eq!(ty.maximum(), 2);
        assert!(!ty.is_memory64());
        assert_eq!(ty.maximum_bytes(), Some(131_072));
        assert_eq!(ty.mem_type(), shared(1, 2, false));

        assert!(matches!(
            SharedMemoryType::new(MemType {
                shared: false,
                ..shared(0, 1, false)
            }),
            Err(Error::Invalid {
                detail: "shared memory required"
            })
        ));
        assert!(matches!(
            SharedMemoryType::new(MemType {
                maximum: None,
                ..shared(0, 1, false)
            }),
            Err(Error::Invalid {
                detail: "shared memory must have maximum"
            })
        ));
        assert!(matches!(
            SharedMemoryType::new(MemType {
                pagesize: 1,
                ..shared(0, 1, false)
            }),
            Err(Error::Invalid {
                detail: "shared memory page size"
            })
        ));
        assert!(matches!(
            SharedMemoryType::new(shared(2, 1, false)),
            Err(Error::Invalid {
                detail: "memory maximum"
            })
        ));
        assert!(matches!(
            SharedMemoryType::new(shared(0, 65_537, false)),
            Err(Error::Invalid {
                detail: "memory maximum"
            })
        ));
        assert!(matches!(
            SharedMemoryType::new(shared(65_537, 65_537, false)),
            Err(Error::Invalid {
                detail: "memory minimum"
            })
        ));
        // memory64 shared memories reach the 2^48 page bound; a byte size
        // beyond 64 bits is reported rather than wrapped.
        let wide = SharedMemoryType::new(shared(1, 1 << 48, true))?;
        assert!(wide.is_memory64());
        assert_eq!(wide.maximum_bytes(), None);
        Ok(())
    }

    #[test]
    fn atomic_stores_keep_little_endian_bits_and_mask_sub_widths() -> Result<(), Error> {
        let mut memory = AtomicMemory::new(vec![0; 8], true);
        memory.store(AtomicAccess::I32, 0, 0x1122_3344)?;
        assert_eq!(&memory.bytes()[..4], &[0x44, 0x33, 0x22, 0x11]);
        assert_eq!(memory.load(AtomicAccess::I32, 0)?, 0x1122_3344);
        assert_eq!(memory.load(AtomicAccess::I64, 0)?, 0x1122_3344);

        memory.store(AtomicAccess::I32x8, 4, 0x1FF)?;
        assert_eq!(memory.bytes()[4], 0xFF);
        assert_eq!(memory.load(AtomicAccess::I32x8, 4)?, 0xFF);
        memory.store(AtomicAccess::I32x16, 6, 0x1_0001)?;
        assert_eq!(&memory.bytes()[6..], &[0x01, 0x00]);
        assert_eq!(memory.load(AtomicAccess::I32x16, 6)?, 1);
        assert!(!AtomicAccess::I32x16.is_i64());
        assert!(AtomicAccess::I64x16.is_i64());
        Ok(())
    }

    #[test]
    fn atomic_rmw_wraps_and_masks_every_operator() -> Result<(), Error> {
        let mut memory = AtomicMemory::new(vec![0; 8], true);
        memory.store(AtomicAccess::I32x8, 0, 0xFE)?;
        assert_eq!(memory.rmw(RmwOp::Add, AtomicAccess::I32x8, 0, 0x03)?, 0xFE);
        assert_eq!(memory.load(AtomicAccess::I32x8, 0)?, 0x01);
        assert_eq!(memory.rmw(RmwOp::Sub, AtomicAccess::I32x8, 0, 0x02)?, 0x01);
        assert_eq!(memory.load(AtomicAccess::I32x8, 0)?, 0xFF);

        memory.store(AtomicAccess::I32, 4, u64::from(u32::MAX))?;
        assert_eq!(
            memory.rmw(RmwOp::Add, AtomicAccess::I32, 4, 0x1_0000_0002)?,
            0xFFFF_FFFF
        );
        assert_eq!(memory.load(AtomicAccess::I32, 4)?, 1);

        assert_eq!(memory.rmw(RmwOp::And, AtomicAccess::I32, 4, 0x0)?, 1);
        assert_eq!(memory.rmw(RmwOp::Or, AtomicAccess::I32, 4, 0x30)?, 0);
        assert_eq!(memory.rmw(RmwOp::Xor, AtomicAccess::I32, 4, 0x0F)?, 0x30);
        assert_eq!(
            memory.rmw(RmwOp::Xchg, AtomicAccess::I32, 4, 0x1_0000_0042)?,
            0x3F
        );
        assert_eq!(memory.load(AtomicAccess::I32, 4)?, 0x42);
        Ok(())
    }

    #[test]
    fn compare_exchange_masks_expected_and_replacement() -> Result<(), Error> {
        let mut memory = AtomicMemory::new(vec![0; 8], true);
        memory.store(AtomicAccess::I32, 0, 0x1234_5678)?;
        assert_eq!(
            memory.compare_exchange(AtomicAccess::I32, 0, 0xFFFF_0000_1234_5678, 0xAAAA_BBBB)?,
            0x1234_5678
        );
        assert_eq!(memory.load(AtomicAccess::I32, 0)?, 0xAAAA_BBBB);

        assert_eq!(
            memory.compare_exchange(AtomicAccess::I32, 0, 0, 1)?,
            0xAAAA_BBBB
        );
        assert_eq!(memory.load(AtomicAccess::I32, 0)?, 0xAAAA_BBBB);

        memory.store(AtomicAccess::I64, 0, 0x0102_0304_0506_0708)?;
        assert_eq!(
            memory.compare_exchange(AtomicAccess::I64, 0, 0x0102_0304_0506_0708, u64::MAX)?,
            0x0102_0304_0506_0708
        );
        assert_eq!(memory.load(AtomicAccess::I64, 0)?, u64::MAX);
        Ok(())
    }

    #[test]
    fn atomic_accesses_trap_on_alignment_bounds_and_wait_traps_on_unshared_memory()
    -> Result<(), Error> {
        let memory = AtomicMemory::new(vec![0; 8], true);
        assert_eq!(
            memory.load(AtomicAccess::I64, 4),
            Err(Error::Trap(Trap::UnalignedAtomic))
        );
        assert_eq!(
            memory.load(AtomicAccess::I32, 2),
            Err(Error::Trap(Trap::UnalignedAtomic))
        );
        assert_eq!(
            memory.load(AtomicAccess::I32x16, 1),
            Err(Error::Trap(Trap::UnalignedAtomic))
        );
        assert!(memory.load(AtomicAccess::I32x8, 7).is_ok());
        assert_eq!(
            memory.load(AtomicAccess::I32, 8),
            Err(Error::Trap(Trap::OutOfBoundsMemory))
        );
        assert_eq!(
            memory.load(AtomicAccess::I64, u64::MAX - 7),
            Err(Error::Trap(Trap::OutOfBoundsMemory))
        );

        // The threads proposal allows atomic loads, stores, RMWs, cmpxchg,
        // and notify on unshared memory; only wait traps.
        let mut unshared = AtomicMemory::new(vec![0; 8], false);
        assert!(!unshared.is_shared());
        unshared.store(AtomicAccess::I32, 0, 0x1122_3344)?;
        assert_eq!(unshared.load(AtomicAccess::I32, 0)?, 0x1122_3344);
        assert_eq!(
            unshared.rmw(RmwOp::Add, AtomicAccess::I32, 0, 1)?,
            0x1122_3344
        );
        assert_eq!(
            unshared.compare_exchange(AtomicAccess::I32, 0, 0x1122_3345, 7)?,
            0x1122_3345
        );
        assert_eq!(unshared.load(AtomicAccess::I32, 0)?, 7);
        assert_eq!(unshared.notify(0)?, 0);
        assert_eq!(
            unshared.execute(AtomicInstruction::Wait32, 0, &[7, 0]),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        assert_eq!(
            unshared.execute(AtomicInstruction::Wait64, 0, &[7, 0]),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        Ok(())
    }

    #[test]
    fn execute_dispatches_the_supported_atomic_subset() -> Result<(), Error> {
        let mut memory = AtomicMemory::new(vec![0; 8], true);
        assert_eq!(
            memory.execute(
                AtomicInstruction::Store(AtomicAccess::I32),
                0,
                &[0x0102_0304]
            ),
            Ok(None)
        );
        assert_eq!(
            memory.execute(AtomicInstruction::Load(AtomicAccess::I32), 0, &[]),
            Ok(Some(0x0102_0304))
        );
        assert_eq!(
            memory.execute(
                AtomicInstruction::Rmw(RmwOp::Xor, AtomicAccess::I32),
                0,
                &[0xFFFF_FFFF]
            ),
            Ok(Some(0x0102_0304))
        );
        assert_eq!(
            memory.execute(
                AtomicInstruction::Cmpxchg(AtomicAccess::I32),
                0,
                &[0xFEFD_FCFB, 7]
            ),
            Ok(Some(0xFEFD_FCFB))
        );
        assert_eq!(memory.load(AtomicAccess::I32, 0)?, 7);
        assert_eq!(
            memory.execute(AtomicInstruction::Notify, 0, &[1]),
            Ok(Some(0))
        );
        assert_eq!(memory.execute(AtomicInstruction::Fence, 0, &[]), Ok(None));
        // wait32/64 on a single-agent view compare the loaded value first,
        // report not-equal as 1, and report a finite matching wait as a
        // timeout (2); a matching infinite wait has no notifier here.
        assert_eq!(
            memory.execute(AtomicInstruction::Wait32, 0, &[7, 0]),
            Ok(Some(2))
        );
        assert_eq!(
            memory.execute(AtomicInstruction::Wait32, 0, &[0, 0]),
            Ok(Some(1))
        );
        assert_eq!(
            memory.execute(AtomicInstruction::Wait64, 0, &[7, u64::MAX]),
            Err(Error::Unsupported {
                detail: "atomic wait"
            })
        );
        assert_eq!(
            memory.execute(AtomicInstruction::Wait32, 0, &[7]),
            Err(Error::Broken {
                detail: "atomic operands"
            })
        );
        assert_eq!(
            memory.execute(AtomicInstruction::Store(AtomicAccess::I32), 0, &[]),
            Err(Error::Broken {
                detail: "atomic operands"
            })
        );
        Ok(())
    }

    // ------------------------------------------------------------------
    // Wait/notify queues and shared-memory execution across agents.
    // ------------------------------------------------------------------

    #[test]
    fn waiter_queue_marks_fifo_waiters_once_per_notify() {
        let mut queue = WaiterQueue::new();
        let first = queue.enqueue(0);
        let second = queue.enqueue(0);
        let third = queue.enqueue(0);

        assert_eq!(queue.len_at(0), 3);
        assert_eq!(queue.notify(0, 2), 2);
        assert!(queue.is_woken(first));
        assert!(queue.is_woken(second));
        assert!(!queue.is_woken(third));
        // A marked waiter stays queued but is never marked a second time.
        assert_eq!(queue.notify(0, 8), 1);
        assert!(queue.is_woken(third));
        assert_eq!(queue.notify(0, 8), 0);

        assert!(queue.remove(first));
        assert!(queue.remove(second));
        assert!(queue.remove(third));
        assert!(!queue.remove(third));
        assert_eq!(queue.len_at(0), 0);
    }

    #[test]
    fn waiter_queue_scopes_notify_by_address_and_count() {
        let mut queue = WaiterQueue::new();
        let low = queue.enqueue(0);
        let high = queue.enqueue(8);

        assert_eq!(queue.notify(0, 0), 0);
        assert!(!queue.is_woken(low));
        assert_eq!(queue.notify(8, 1), 1);
        assert!(queue.is_woken(high));
        assert!(!queue.is_woken(low));
        assert_eq!(queue.notify(0, 1), 1);
        assert!(queue.is_woken(low));

        assert_eq!(queue.len_at(8), 1);
        queue.remove(high);
        assert_eq!(queue.len_at(8), 0);
        assert_eq!(queue.len_at(0), 1);
    }

    #[test]
    fn waiter_queue_timeout_removal_is_not_a_wake() {
        let mut queue = WaiterQueue::new();
        let timed_out = queue.enqueue(16);
        assert!(!queue.is_woken(timed_out));
        assert!(!queue.remove(timed_out));
        assert_eq!(queue.notify(16, 1), 0);
    }

    const FUNCTIONS: [&str; 9] = [
        "load32", "load8", "store32", "store8", "rmw_add", "cas32", "notify", "wait32", "wait64",
    ];

    const BODIES: [&[u8]; 9] = [
        &[0x00, 0x20, 0x00, 0xFE, 0x10, 0x02, 0x00, 0x0B],
        &[0x00, 0x20, 0x00, 0xFE, 0x12, 0x00, 0x00, 0x0B],
        &[0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x17, 0x02, 0x00, 0x0B],
        &[0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x19, 0x00, 0x00, 0x0B],
        &[0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x1E, 0x02, 0x00, 0x0B],
        &[
            0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFE, 0x48, 0x02, 0x00, 0x0B,
        ],
        &[0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x00, 0x02, 0x00, 0x0B],
        &[
            0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFE, 0x01, 0x02, 0x00, 0x0B,
        ],
        &[
            0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFE, 0x02, 0x03, 0x00, 0x0B,
        ],
    ];

    fn leb(mut value: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = u8::try_from(value & 0x7F).unwrap_or(0);
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(leb(u32::try_from(payload.len()).unwrap_or(0)));
        out.extend_from_slice(payload);
        out
    }

    fn wasm(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        for part in parts {
            out.extend_from_slice(part);
        }
        out
    }

    fn type_section() -> Vec<u8> {
        section(
            1,
            &[
                6, 0x60, 1, 0x7F, 1, 0x7F, // (i32) -> i32
                0x60, 2, 0x7F, 0x7F, 0x00, // (i32, i32) -> ()
                0x60, 3, 0x7F, 0x7F, 0x7F, 1, 0x7F, // (i32, i32, i32) -> i32
                0x60, 2, 0x7F, 0x7F, 1, 0x7F, // (i32, i32) -> i32
                0x60, 3, 0x7F, 0x7F, 0x7E, 1, 0x7F, // (i32, i32, i64) -> i32
                0x60, 3, 0x7F, 0x7E, 0x7E, 1, 0x7F, // (i32, i64, i64) -> i32
            ],
        )
    }

    fn function_section() -> Vec<u8> {
        let mut payload = leb(9);
        payload.extend([0, 0, 1, 1, 3, 2, 3, 4, 5]);
        section(3, &payload)
    }

    fn export_section(with_memory: bool) -> Vec<u8> {
        let mut payload = leb(if with_memory { 10 } else { 9 });
        if with_memory {
            payload.push(3);
            payload.extend_from_slice(b"mem");
            payload.push(0x02);
            payload.push(0);
        }
        for (index, name) in FUNCTIONS.iter().enumerate() {
            payload.push(u8::try_from(name.len()).unwrap_or(0));
            payload.extend_from_slice(name.as_bytes());
            payload.push(0x00);
            payload.push(u8::try_from(index).unwrap_or(0));
        }
        section(7, &payload)
    }

    fn code_section() -> Vec<u8> {
        let mut payload = leb(9);
        for body in BODIES {
            payload.extend(leb(u32::try_from(body.len()).unwrap_or(0)));
            payload.extend_from_slice(body);
        }
        section(10, &payload)
    }

    /// One module that defines its own 64 KiB linear memory, shared or not,
    /// and exports the memory plus the atomic access and wait/notify helpers.
    fn owner_module(shared: bool) -> Vec<u8> {
        let memory = if shared {
            section(5, &[1, 0x03, 1, 1])
        } else {
            section(5, &[1, 0x00, 1])
        };
        wasm(&[
            type_section(),
            function_section(),
            memory,
            export_section(true),
            code_section(),
        ])
    }

    /// The same helpers over an imported memory, with a matching shared or
    /// unshared import declaration.
    fn importer_module(shared: bool) -> Vec<u8> {
        let import = if shared {
            section(
                2,
                &[
                    1, 3, b'e', b'n', b'v', 3, b'm', b'e', b'm', 0x02, 0x03, 1, 1,
                ],
            )
        } else {
            section(
                2,
                &[1, 3, b'e', b'n', b'v', 3, b'm', b'e', b'm', 0x02, 0x00, 1],
            )
        };
        wasm(&[
            type_section(),
            import,
            function_section(),
            export_section(false),
            code_section(),
        ])
    }

    fn bits(value: u32) -> i32 {
        i32::from_ne_bytes(value.to_ne_bytes())
    }

    fn value_i32(value: i32) -> Value {
        Value::I32(u32::from_ne_bytes(value.to_ne_bytes()))
    }

    fn value_i64(value: i64) -> Value {
        Value::I64(u64::from_ne_bytes(value.to_ne_bytes()))
    }

    fn only_i32(values: Vec<Value>) -> Result<i32, Error> {
        match values.as_slice() {
            [Value::I32(raw)] => Ok(i32::from_ne_bytes(raw.to_ne_bytes())),
            _ => Err(Error::invalid("result")),
        }
    }

    fn expect_trap(result: Result<Vec<Value>, Error>, trap: Trap) -> Result<(), Error> {
        match result {
            Err(Error::Trap(actual)) => {
                assert_eq!(actual, trap);
                Ok(())
            }
            Err(other) => Err(other),
            Ok(_) => Err(Error::invalid("expected a trap")),
        }
    }

    fn started() -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        mpsc::channel()
    }

    fn spin_until(mut ready: impl FnMut() -> bool) {
        let mut settled = false;
        for _ in 0..2_000_000 {
            if ready() {
                settled = true;
                break;
            }
            std::thread::yield_now();
        }
        assert!(settled, "cross-agent state did not settle");
    }

    /// Run one exported helper in a fresh agent that imports `handle`'s memory.
    fn spawn_agent(
        handle: MemoryCoreHandle,
        function: &'static str,
        args: Vec<Value>,
        shared: bool,
        started: mpsc::Sender<()>,
        results: mpsc::Sender<Result<Vec<Value>, Error>>,
    ) -> std::thread::JoinHandle<()> {
        let bytes = importer_module(shared);
        std::thread::spawn(move || {
            let result = (|| -> Result<Vec<Value>, Error> {
                let module = Module::parse(&bytes)?;
                let memory = SharedMemory::from_core_handle(&handle);
                let mut instance =
                    Instance::instantiate(&module, vec![ImportValue::SharedMemory(memory)])?;
                started.send(()).map_err(|_| Error::broken("agent start"))?;
                instance.invoke(function, &args)
            })();
            let _ = results.send(result);
        })
    }

    fn await_result(
        results: &mpsc::Receiver<Result<Vec<Value>, Error>>,
    ) -> Result<Vec<Value>, Error> {
        results
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent result"))?
    }

    #[test]
    fn shared_memory_writes_and_read_modify_writes_cross_agents() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut owner = Instance::instantiate(&module, Vec::new())?;
        let handle = owner.shared_memory("mem")?.core_handle();

        let (started_tx, started_rx) = started();
        let (proceed_tx, proceed_rx) = mpsc::channel();
        let (seen_tx, seen_rx) = mpsc::channel();
        let worker_bytes = importer_module(true);
        let worker = std::thread::spawn(move || -> Result<(), Error> {
            let module = Module::parse(&worker_bytes)?;
            let memory = SharedMemory::from_core_handle(&handle);
            let mut instance =
                Instance::instantiate(&module, vec![ImportValue::SharedMemory(memory)])?;
            instance.invoke("store32", &[value_i32(0), value_i32(bits(0x1122_3344))])?;
            instance.invoke("store8", &[value_i32(4), value_i32(0x7F)])?;
            started_tx
                .send(())
                .map_err(|_| Error::broken("agent start"))?;
            proceed_rx
                .recv()
                .map_err(|_| Error::broken("agent resume"))?;
            let seen = only_i32(instance.invoke("load32", &[value_i32(8)])?)?;
            seen_tx
                .send(seen)
                .map_err(|_| Error::broken("agent report"))?;
            Ok(())
        });

        started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        assert_eq!(
            only_i32(owner.invoke("load32", &[value_i32(0)])?)?,
            bits(0x1122_3344)
        );
        assert_eq!(only_i32(owner.invoke("load8", &[value_i32(4)])?)?, 0x7F);
        assert_eq!(
            only_i32(owner.invoke("rmw_add", &[value_i32(0), value_i32(2)])?)?,
            bits(0x1122_3344)
        );
        assert_eq!(
            only_i32(owner.invoke("load32", &[value_i32(0)])?)?,
            bits(0x1122_3346)
        );
        assert_eq!(
            only_i32(owner.invoke(
                "cas32",
                &[
                    value_i32(0),
                    value_i32(bits(0x1122_3346)),
                    value_i32(bits(0x5566_7788)),
                ]
            )?)?,
            bits(0x1122_3346)
        );
        assert_eq!(
            only_i32(owner.invoke("load32", &[value_i32(0)])?)?,
            bits(0x5566_7788)
        );

        owner.invoke("store32", &[value_i32(8), value_i32(bits(0xAABB_CCDD))])?;
        proceed_tx
            .send(())
            .map_err(|_| Error::broken("agent resume"))?;
        assert_eq!(
            seen_rx
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| Error::broken("agent report"))?,
            bits(0xAABB_CCDD)
        );
        worker.join().map_err(|_| Error::broken("agent join"))??;
        Ok(())
    }

    #[test]
    fn atomic_wait_reports_not_equal_and_timeouts_without_suspending() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut owner = Instance::instantiate(&module, Vec::new())?;
        let handle = owner.shared_memory("mem")?.core_handle();

        assert_eq!(
            only_i32(owner.invoke("wait32", &[value_i32(0), value_i32(1), value_i64(-1),])?)?,
            1
        );
        assert_eq!(
            only_i32(owner.invoke("wait64", &[value_i32(8), value_i64(1), value_i64(-1),])?)?,
            1
        );
        owner.invoke("store32", &[value_i32(0), value_i32(7)])?;
        assert_eq!(
            only_i32(owner.invoke("wait32", &[value_i32(0), value_i32(7), value_i64(0),])?)?,
            2
        );
        assert_eq!(
            only_i32(owner.invoke(
                "wait32",
                &[value_i32(0), value_i32(7), value_i64(1_000_000),]
            )?)?,
            2
        );
        assert_eq!(handle.waiter_count(0), 0);
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            0
        );
        Ok(())
    }

    #[test]
    fn notify_wakes_a_waiter_on_another_agent() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut owner = Instance::instantiate(&module, Vec::new())?;
        let handle = owner.shared_memory("mem")?.core_handle();

        let (started_tx, started_rx) = started();
        let (results_tx, results_rx) = mpsc::channel();
        let waiter = spawn_agent(
            handle.clone(),
            "wait32",
            vec![value_i32(0), value_i32(0), value_i64(-1)],
            true,
            started_tx,
            results_tx,
        );
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        spin_until(|| handle.waiter_count(0) == 1);

        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            1
        );
        assert_eq!(only_i32(await_result(&results_rx)?)?, 0);
        spin_until(|| handle.waiter_count(0) == 0);
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            0
        );
        waiter.join().map_err(|_| Error::broken("agent join"))?;
        Ok(())
    }

    #[test]
    fn notify_wakes_waiters_in_arrival_order_and_counts_them() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut owner = Instance::instantiate(&module, Vec::new())?;
        let handle = owner.shared_memory("mem")?.core_handle();

        let (first_started_tx, first_started_rx) = started();
        let (first_tx, first_rx) = mpsc::channel();
        let first = spawn_agent(
            handle.clone(),
            "wait32",
            vec![value_i32(0), value_i32(0), value_i64(-1)],
            true,
            first_started_tx,
            first_tx,
        );
        first_started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        spin_until(|| handle.waiter_count(0) == 1);

        let (second_started_tx, second_started_rx) = started();
        let (second_tx, second_rx) = mpsc::channel();
        let second = spawn_agent(
            handle.clone(),
            "wait32",
            vec![value_i32(0), value_i32(0), value_i64(-1)],
            true,
            second_started_tx,
            second_tx,
        );
        second_started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        spin_until(|| handle.waiter_count(0) == 2);

        // A notify for a different address, or a zero count, wakes nobody.
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(8), value_i32(1)])?)?,
            0
        );
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(0)])?)?,
            0
        );
        assert_eq!(handle.waiter_count(0), 2);

        // The first notify marks only the oldest waiter.
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            1
        );
        assert_eq!(only_i32(await_result(&first_rx)?)?, 0);
        assert_eq!(handle.waiter_count(0), 1);
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            1
        );
        assert_eq!(only_i32(await_result(&second_rx)?)?, 0);
        assert_eq!(handle.waiter_count(0), 0);

        first.join().map_err(|_| Error::broken("agent join"))?;
        second.join().map_err(|_| Error::broken("agent join"))?;
        Ok(())
    }

    #[test]
    fn expired_wait_leaves_the_queue_and_a_wait64_is_woken() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut owner = Instance::instantiate(&module, Vec::new())?;
        let handle = owner.shared_memory("mem")?.core_handle();

        // A finite timeout that expires with no notifier reports 2 and removes
        // the waiter, so a later notify counts nothing.
        let (started_tx, started_rx) = started();
        let (results_tx, results_rx) = mpsc::channel();
        let timed = spawn_agent(
            handle.clone(),
            "wait32",
            vec![value_i32(0), value_i32(0), value_i64(1_000_000)],
            true,
            started_tx,
            results_tx,
        );
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        assert_eq!(only_i32(await_result(&results_rx)?)?, 2);
        spin_until(|| handle.waiter_count(0) == 0);
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            0
        );
        timed.join().map_err(|_| Error::broken("agent join"))?;

        // wait64 suspends on an eight-byte cell and is woken by a notify at
        // the same effective address.
        let (started_tx, started_rx) = started();
        let (results_tx, results_rx) = mpsc::channel();
        let wide = spawn_agent(
            handle.clone(),
            "wait64",
            vec![value_i32(8), value_i64(0), value_i64(-1)],
            true,
            started_tx,
            results_tx,
        );
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::broken("agent start"))?;
        spin_until(|| handle.waiter_count(8) == 1);
        assert_eq!(
            only_i32(owner.invoke("notify", &[value_i32(8), value_i32(1)])?)?,
            1
        );
        assert_eq!(only_i32(await_result(&results_rx)?)?, 0);
        spin_until(|| handle.waiter_count(8) == 0);
        wide.join().map_err(|_| Error::broken("agent join"))?;
        Ok(())
    }

    #[test]
    fn atomic_wait_and_notify_trap_on_alignment_bounds_and_unshared_memory() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let mut shared = Instance::instantiate(&module, Vec::new())?;
        expect_trap(
            shared.invoke("wait32", &[value_i32(2), value_i32(0), value_i64(-1)]),
            Trap::UnalignedAtomic,
        )?;
        expect_trap(
            shared.invoke("wait64", &[value_i32(4), value_i64(0), value_i64(-1)]),
            Trap::UnalignedAtomic,
        )?;
        expect_trap(
            shared.invoke("notify", &[value_i32(2), value_i32(1)]),
            Trap::UnalignedAtomic,
        )?;
        expect_trap(
            shared.invoke("wait32", &[value_i32(65_536), value_i32(0), value_i64(-1)]),
            Trap::OutOfBoundsMemory,
        )?;
        expect_trap(
            shared.invoke("notify", &[value_i32(65_536), value_i32(1)]),
            Trap::OutOfBoundsMemory,
        )?;

        let module = Module::parse(&owner_module(false))?;
        let mut unshared = Instance::instantiate(&module, Vec::new())?;
        expect_trap(
            unshared.invoke("wait32", &[value_i32(0), value_i32(0), value_i64(-1)]),
            Trap::UnsharedMemory,
        )?;
        expect_trap(
            unshared.invoke("wait64", &[value_i32(0), value_i64(0), value_i64(-1)]),
            Trap::UnsharedMemory,
        )?;
        // No wasm agent can be waiting on unshared memory.
        assert_eq!(
            only_i32(unshared.invoke("notify", &[value_i32(0), value_i32(1)])?)?,
            0
        );

        // Every atomic memory operation except wait is valid and executes on
        // unshared memory.
        unshared.invoke("store32", &[value_i32(0), value_i32(bits(123))])?;
        assert_eq!(
            only_i32(unshared.invoke("load32", &[value_i32(0)])?)?,
            bits(123)
        );
        assert_eq!(
            only_i32(unshared.invoke("rmw_add", &[value_i32(0), value_i32(4)])?)?,
            bits(123)
        );
        assert_eq!(
            only_i32(unshared.invoke("load32", &[value_i32(0)])?)?,
            bits(127)
        );
        assert_eq!(
            only_i32(unshared.invoke(
                "cas32",
                &[value_i32(0), value_i32(bits(127)), value_i32(bits(9)),]
            )?)?,
            bits(127)
        );
        assert_eq!(
            only_i32(unshared.invoke("load32", &[value_i32(0)])?)?,
            bits(9)
        );
        Ok(())
    }

    #[test]
    fn shared_memory_imports_require_matching_declarations() -> Result<(), Error> {
        let module = Module::parse(&owner_module(true))?;
        let shared = Instance::instantiate(&module, Vec::new())?.shared_memory("mem")?;
        let unshared_import = Module::parse(&importer_module(false))?;
        assert!(matches!(
            Instance::instantiate(
                &unshared_import,
                vec![ImportValue::SharedMemory(shared.clone())]
            ),
            Err(Error::Link {
                detail: "memory import"
            })
        ));

        let module = Module::parse(&owner_module(false))?;
        let unshared = Instance::instantiate(&module, Vec::new())?.shared_memory("mem")?;
        let shared_import = Module::parse(&importer_module(true))?;
        assert!(matches!(
            Instance::instantiate(&shared_import, vec![ImportValue::SharedMemory(unshared)]),
            Err(Error::Link {
                detail: "memory import"
            })
        ));
        Ok(())
    }
}
