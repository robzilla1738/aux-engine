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
//! argument and require the selected memory to be shared; `memory.atomic.fence`
//! names no memory.
//!
//! The interpreter executes the same instruction set over its shared store in
//! `exec`. This module names the encoding and the value semantics, so
//! embedders and tests can decode and exercise them without building a module.
//! Wait and notify are decoded here; suspension remains the shared store's
//! job because a single-agent byte view has no other agent to notify it.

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

    /// Whether the selected memory must be shared.
    ///
    /// Spec: WebAssembly threads proposal (atomic instruction validation).
    #[must_use]
    pub const fn requires_shared_memory(self) -> bool {
        !matches!(self, Self::Fence)
    }

    /// Validate this instruction's memory requirement against `memory`.
    ///
    /// # Errors
    /// The instruction accesses memory and `memory` is not shared.
    pub fn check_memory(self, memory: MemType) -> Result<(), Error> {
        if self.requires_shared_memory() && !memory.shared {
            return Err(Error::invalid("atomic access requires shared memory"));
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
/// Every access must be naturally aligned and in bounds, and the memory must be
/// shared; otherwise the access traps. A single agent observes the same
/// indivisible read-modify-write behavior the interpreter's shared store
/// provides, because each operation reads and writes under one call.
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
    /// zero-extend.
    ///
    /// # Errors
    /// The access is unaligned, out of bounds, or the memory is not shared.
    pub fn load(&self, access: AtomicAccess, address: u64) -> Result<u64, Error> {
        let range = self.range(access.bytes(), address)?;
        let bytes = self.bytes.get(range).ok_or(Error::broken("atomic load"))?;
        Ok(read_bits(bytes))
    }

    /// `i32.atomic.store` and friends: write the low `access` bytes of `value`
    /// little-endian.
    ///
    /// # Errors
    /// The access is unaligned, out of bounds, or the memory is not shared.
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
    /// the result, and return the masked old value.
    ///
    /// # Errors
    /// The access is unaligned, out of bounds, or the memory is not shared.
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
    /// masked `expected`, and always return the masked old value.
    ///
    /// # Errors
    /// The access is unaligned, out of bounds, or the memory is not shared.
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
    /// on this view, so the woken count is zero; alignment, bounds, and the
    /// shared-memory check still apply.
    ///
    /// # Errors
    /// The address is unaligned, out of bounds, or the memory is not shared.
    pub fn notify(&self, address: u64) -> Result<u32, Error> {
        self.range(4, address)?;
        Ok(0)
    }

    /// Execute `instruction` at `address` with its stack operands in push
    /// order. Loads, stores, read-modify-writes, compare-exchange, notify, and
    /// fence run; wait is refused because suspension belongs to the shared
    /// store and this view has no waiter queue.
    ///
    /// # Errors
    /// The instruction traps, its operands are missing, or it is a wait.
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
                Err(Error::unsupported("atomic wait"))
            }
        }
    }

    /// Validate the shared-memory requirement, natural alignment, and bounds.
    fn range(&self, size: u32, address: u64) -> Result<Range<usize>, Error> {
        if !self.shared {
            return Err(Trap::UnsharedMemory.into());
        }
        let width = u64::from(size);
        if width > 1 && !address.is_multiple_of(width) {
            return Err(Trap::UnalignedAtomic.into());
        }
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
    use super::{AtomicAccess, AtomicInstruction, AtomicMemory, RmwOp, SharedMemoryType};
    use crate::error::{Error, Trap};
    use crate::types::MemType;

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
    fn every_decoded_access_uses_its_natural_alignment_and_shared_memory() {
        for subopcode in 0x00..=0x4E_u32 {
            let Some(instruction) = AtomicInstruction::decode(subopcode) else {
                continue;
            };
            if instruction == AtomicInstruction::Fence {
                assert!(!instruction.requires_shared_memory());
                assert_eq!(instruction.access_size(), 0);
                continue;
            }
            assert!(instruction.requires_shared_memory());
            assert_eq!(
                1u32 << instruction.alignment(),
                instruction.access_size(),
                "subopcode {subopcode:#04X}"
            );
            assert!(instruction.check_memory(shared(0, 1, false)).is_ok());
            assert!(matches!(
                instruction.check_memory(MemType {
                    shared: false,
                    ..shared(0, 1, false)
                }),
                Err(Error::Invalid {
                    detail: "atomic access requires shared memory"
                })
            ));
        }
        assert!(
            AtomicInstruction::Fence
                .check_memory(MemType {
                    shared: false,
                    ..shared(0, 1, false)
                })
                .is_ok()
        );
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
    fn atomic_accesses_trap_on_alignment_bounds_and_unshared_memory() -> Result<(), Error> {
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

        let mut unshared = AtomicMemory::new(vec![0; 8], false);
        assert!(!unshared.is_shared());
        assert_eq!(
            unshared.load(AtomicAccess::I32, 0),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        assert_eq!(
            unshared.store(AtomicAccess::I32, 0, 1),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        assert_eq!(
            unshared.rmw(RmwOp::Add, AtomicAccess::I32, 0, 1),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        assert_eq!(
            unshared.compare_exchange(AtomicAccess::I32, 0, 0, 1),
            Err(Error::Trap(Trap::UnsharedMemory))
        );
        assert_eq!(
            unshared.execute(AtomicInstruction::Notify, 0, &[1]),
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
        assert!(matches!(
            memory.execute(AtomicInstruction::Wait32, 0, &[0, 0]),
            Err(Error::Unsupported {
                detail: "atomic wait"
            })
        ));
        assert_eq!(
            memory.execute(AtomicInstruction::Store(AtomicAccess::I32), 0, &[]),
            Err(Error::Broken {
                detail: "atomic operands"
            })
        );
        Ok(())
    }
}
