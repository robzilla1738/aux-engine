//! Memory64 subset: validated 64-bit limits, growth, and address arithmetic.
//!
//! Spec: WebAssembly 3.0 §2.5.5 (Memories), §3.3 (validation), §5.3.9
//! (Limits), and §4.6.5 (Memory Instructions), extended by the memory64
//! proposal. A
//! memory declared with limits flags `0x04` or `0x05` uses a 64-bit index
//! space: its address operand, `memory.size`, `memory.grow`, and the operand
//! types of the bulk memory instructions are `i64`. Its page count and byte
//! offsets are therefore never narrowed to 32 bits and `addr + offset` is
//! added without wrapping.
//!
//! [`Memory64::new`] and [`Memory64::with_page_size`] are the only ways to
//! build the type, and both reject limits outside the index space, so the
//! arithmetic below runs only on validated types. The interpreter already
//! executes validated memory64 modules; this module names that model for
//! embedders and pins its boundaries with tests.

use crate::error::{Error, Trap};
use crate::types::{MemType, ValType, max_pages as page_bound};

/// Largest page count of a 64-bit memory with the default 64 KiB pages:
/// `2^48` pages, a `2^64`-byte address space.
pub const MAX_MEMORY64_PAGES: u64 = 1 << 48;

/// Bytes in one default WebAssembly page.
pub const MEMORY64_PAGE_SIZE: u32 = 65_536;

/// Validated limits of one 64-bit memory.
///
/// Spec: WebAssembly 3.0 §3.3 (validation of limits) and the memory64
/// proposal's index type rule. The minimum and maximum are page counts in the 64-bit index
/// space; the page size is either the default 64 KiB or the custom-page-sizes
/// proposal's single byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory64 {
    minimum: u64,
    maximum: Option<u64>,
    page_size: u32,
}

impl Memory64 {
    /// Validate limits for a 64 KiB-page memory.
    pub fn new(minimum: u64, maximum: Option<u64>) -> Result<Self, Error> {
        Self::with_page_size(minimum, maximum, MEMORY64_PAGE_SIZE)
    }

    /// Validate limits for a memory with an explicit page size.
    ///
    /// Spec: WebAssembly custom-page-sizes proposal (memory type validation):
    /// the page size is `1` or `65536` bytes, the minimum is at most the
    /// page-count bound of the index space, and a declared maximum is between
    /// the minimum and that bound.
    pub fn with_page_size(
        minimum: u64,
        maximum: Option<u64>,
        page_size: u32,
    ) -> Result<Self, Error> {
        if page_size != 1 && page_size != MEMORY64_PAGE_SIZE {
            return Err(Error::invalid("invalid custom page size"));
        }
        let bound = page_bound(true, page_size);
        if minimum > bound {
            return Err(Error::invalid("memory minimum"));
        }
        let maximum = match maximum {
            None => None,
            Some(maximum) if minimum <= maximum && maximum <= bound => Some(maximum),
            Some(_) => return Err(Error::invalid("memory maximum")),
        };
        Ok(Self {
            minimum,
            maximum,
            page_size,
        })
    }

    /// The declared minimum page count.
    pub const fn minimum(self) -> u64 {
        self.minimum
    }

    /// The declared maximum page count, when the type declares one.
    pub const fn maximum(self) -> Option<u64> {
        self.maximum
    }

    /// Bytes in one page of this memory.
    pub const fn page_size(self) -> u32 {
        self.page_size
    }

    /// Operand type of this memory's address, size, and grow instructions:
    /// always `i64` for a 64-bit memory.
    pub const fn index_type(self) -> ValType {
        ValType::I64
    }

    /// Largest page count this memory may ever reach: the declared maximum,
    /// or the page-count bound of the 64-bit index space.
    pub fn max_pages(self) -> u64 {
        self.maximum
            .unwrap_or_else(|| page_bound(true, self.page_size))
    }

    /// Byte length of `pages` pages, or `None` when the product leaves the
    /// 64-bit index space.
    ///
    /// A memory at the very top of the 64 KiB range (`2^48` pages) has a
    /// `2^64`-byte length, which no `u64` can hold; its addresses are still
    /// valid because they are below `2^64`.
    pub fn byte_len(self, pages: u64) -> Option<u64> {
        pages.checked_mul(u64::from(self.page_size))
    }

    /// Byte length of the declared minimum, when it fits in a `u64`.
    pub fn minimum_byte_len(self) -> Option<u64> {
        self.byte_len(self.minimum)
    }

    /// Page count after growing `current` by `delta`, or `None` when the
    /// growth fails.
    ///
    /// Spec: WebAssembly 3.0 §4.6.5 (`memory.grow`). Growth fails when the
    /// new count exceeds the declared maximum, the page-count bound, or the
    /// 64-bit page space, and a failed growth writes nothing. `current` comes
    /// from a live memory and is checked against the upper bounds only.
    pub fn grow(self, current: u64, delta: u64) -> Option<u64> {
        let limit = self.max_pages();
        if current > limit {
            return None;
        }
        let new = current.checked_add(delta)?;
        (new <= limit).then_some(new)
    }

    /// The crate's decoded memory type for these limits.
    pub const fn memory_type(self) -> MemType {
        MemType {
            minimum: self.minimum,
            maximum: self.maximum,
            memory64: true,
            shared: false,
            pagesize: self.page_size,
        }
    }

    /// Validated 64-bit limits from a decoded memory type, or `None` when the
    /// type describes a 32-bit memory or fails validation.
    pub fn from_memory_type(ty: MemType) -> Option<Self> {
        if !ty.memory64 {
            return None;
        }
        Self::with_page_size(ty.minimum, ty.maximum, ty.pagesize).ok()
    }
}

/// Effective address of one memory access in a 64-bit index space.
///
/// Spec: WebAssembly 3.0 §4.6.5 (Memory Instructions) with the memory64
/// proposal's 64-bit index type: `base` is the validated address operand read
/// as unsigned, `offset` is the static memory-argument offset, and the sum is
/// computed without wrapping. The `access_size` bytes starting at the result
/// must lie entirely inside `memory_bytes`.
///
/// The same arithmetic serves a 32-bit memory, whose address operand is
/// zero-extended from `i32` before the call.
pub fn effective_address(
    base: u64,
    offset: u64,
    access_size: u32,
    memory_bytes: u64,
) -> Result<u64, Trap> {
    let start = base.checked_add(offset).ok_or(Trap::OutOfBoundsMemory)?;
    let end = start
        .checked_add(u64::from(access_size))
        .ok_or(Trap::OutOfBoundsMemory)?;
    if end > memory_bytes {
        Err(Trap::OutOfBoundsMemory)
    } else {
        Ok(start)
    }
}

/// Whether `len` bytes at `offset` fit inside a memory of `memory_bytes`
/// bytes.
///
/// Spec: WebAssembly 3.0 §4.6.5 (`memory.fill`, `memory.copy`,
/// `memory.init`). A zero-length range at the end fits; one byte past the end
/// does not.
pub fn range_fits(offset: u64, len: u64, memory_bytes: u64) -> bool {
    offset
        .checked_add(len)
        .is_some_and(|end| end <= memory_bytes)
}

/// Whether a static memory-argument offset is representable for a memory of
/// this index width.
///
/// Spec: WebAssembly 3.0 §5.4.5 and the memory64 proposal: a 32-bit memory's
/// offset must fit the 32-bit index space, while a 64-bit memory accepts the
/// full encoded `u64`.
pub(crate) const fn offset_fits(memory64: bool, offset: u64) -> bool {
    memory64 || offset <= 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::{MAX_MEMORY64_PAGES, Memory64, effective_address, offset_fits, range_fits};
    use crate::{Error, ImportValue, Instance, MemType, Module, Store, Trap, ValType, Value};

    /// Unsigned LEB128, the encoding of every length, count, and index here.
    fn leb(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let low = u8::try_from(value & 0x7F).unwrap_or(0);
            value >>= 7;
            if value == 0 {
                out.push(low);
                return out;
            }
            out.push(low | 0x80);
        }
    }

    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(leb(u64::try_from(payload.len()).unwrap_or(0)));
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

    /// One memory with explicit limits flags.
    fn memory_section(flags: u8, minimum: u64, maximum: Option<u64>) -> Vec<u8> {
        let mut payload = vec![0x01, flags];
        payload.extend(leb(minimum));
        if let Some(maximum) = maximum {
            payload.extend(leb(maximum));
        }
        section(0x05, &payload)
    }

    /// One exported `() -> i64` function named `run` with `body` plus `end`.
    fn code_one(body: &[u8]) -> Vec<u8> {
        let mut function = vec![0x00];
        function.extend_from_slice(body);
        function.push(0x0B);
        let mut payload = vec![0x01];
        payload.extend(leb(u64::try_from(function.len()).unwrap_or(0)));
        payload.extend(function);
        section(0x0A, &payload)
    }

    fn export_run() -> Vec<u8> {
        let mut payload = vec![0x01, 0x03];
        payload.extend_from_slice(b"run");
        payload.extend([0x00, 0x00]);
        section(0x07, &payload)
    }

    fn i64_const(value: u64) -> Vec<u8> {
        let mut out = vec![0x42];
        out.extend(signed_leb(value.cast_signed()));
        out
    }

    /// Signed LEB128, the encoding of `i32.const` and `i64.const` payloads.
    fn signed_leb(mut value: i64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = u8::try_from(value & 0x7F).unwrap_or(0);
            value >>= 7;
            let sign_set = byte & 0x40 != 0;
            if (value == 0 && !sign_set) || (value == -1 && sign_set) {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    fn i32_const(value: u32) -> Vec<u8> {
        let mut out = vec![0x41];
        out.extend(signed_leb(i64::from(value)));
        out
    }

    fn load_i64(offset: u64) -> Vec<u8> {
        let mut out = vec![0x29, 0x03];
        out.extend(leb(offset));
        out
    }

    fn load_i32(offset: u64) -> Vec<u8> {
        let mut out = vec![0x28, 0x02];
        out.extend(leb(offset));
        out
    }

    /// One active data segment on memory 0 at an `i64` offset.
    fn active_data(bytes: &[u8], offset: u64) -> Vec<u8> {
        let mut payload = vec![0x01, 0x02, 0x00];
        payload.extend(i64_const(offset));
        payload.push(0x0B);
        payload.extend(leb(u64::try_from(bytes.len()).unwrap_or(0)));
        payload.extend_from_slice(bytes);
        section(0x0B, &payload)
    }

    /// One active data segment on `memory` at an `i32` offset, for a 32-bit
    /// memory next to a 64-bit one.
    fn active_data32(memory: u64, bytes: &[u8], offset: u32) -> Vec<u8> {
        let mut payload = vec![0x01, 0x02];
        payload.extend(leb(memory));
        payload.extend(i32_const(offset));
        payload.push(0x0B);
        payload.extend(leb(u64::try_from(bytes.len()).unwrap_or(0)));
        payload.extend_from_slice(bytes);
        section(0x0B, &payload)
    }

    /// One passive data segment, the source of `memory.init`.
    fn passive_data(bytes: &[u8]) -> Vec<u8> {
        let mut payload = vec![0x01, 0x01];
        payload.extend(leb(u64::try_from(bytes.len()).unwrap_or(0)));
        payload.extend_from_slice(bytes);
        section(0x0B, &payload)
    }

    /// A memory section with explicit limits flags per memory.
    fn memories_section(memories: &[(u8, u64, Option<u64>)]) -> Vec<u8> {
        let mut payload = vec![u8::try_from(memories.len()).unwrap_or(0)];
        for &(flags, minimum, maximum) in memories {
            payload.push(flags);
            payload.extend(leb(minimum));
            if let Some(maximum) = maximum {
                payload.extend(leb(maximum));
            }
        }
        section(0x05, &payload)
    }

    /// One memory import `env.mem` with explicit limits flags.
    fn imported_memory_section(flags: u8, minimum: u64, maximum: Option<u64>) -> Vec<u8> {
        let mut payload = vec![0x01, 0x03];
        payload.extend_from_slice(b"env");
        payload.push(0x03);
        payload.extend_from_slice(b"mem");
        payload.push(0x02);
        payload.push(flags);
        payload.extend(leb(minimum));
        if let Some(maximum) = maximum {
            payload.extend(leb(maximum));
        }
        section(0x02, &payload)
    }

    fn run_i64(memory: Vec<u8>, body: &[u8], data: Option<Vec<u8>>) -> Result<Vec<Value>, Error> {
        let mut parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memory,
            export_run(),
            code_one(body),
        ];
        if let Some(data) = data {
            parts.push(data);
        }
        let module = Module::parse(&wasm(&parts))?;
        Instance::instantiate(&module, Vec::new())?.invoke("run", &[])
    }

    /// Like [`run_i64`], but declares a data-count section and one passive
    /// data segment. `memory.init` requires the data count, and the section
    /// precedes the code section in binary order.
    fn run_i64_counted(memory: Vec<u8>, body: &[u8], data: Vec<u8>) -> Result<Vec<Value>, Error> {
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memory,
            export_run(),
            section(0x0C, &leb(1)),
            code_one(body),
            data,
        ];
        let module = Module::parse(&wasm(&parts))?;
        Instance::instantiate(&module, Vec::new())?.invoke("run", &[])
    }

    fn only_i64(values: Vec<Value>) -> Result<u64, Error> {
        match values.as_slice() {
            [Value::I64(bits)] => Ok(*bits),
            _ => Err(Error::invalid("result")),
        }
    }

    #[test]
    fn limits_accept_the_64_bit_page_bounds() -> Result<(), Error> {
        let full = Memory64::new(MAX_MEMORY64_PAGES, Some(MAX_MEMORY64_PAGES))?;
        assert_eq!(full.minimum(), MAX_MEMORY64_PAGES);
        assert_eq!(full.maximum(), Some(MAX_MEMORY64_PAGES));
        assert_eq!(full.max_pages(), MAX_MEMORY64_PAGES);
        assert_eq!(full.byte_len(1), Some(65_536));
        // `2^48` pages of 64 KiB is a `2^64`-byte memory: its addresses are
        // valid but its byte length is not a `u64`.
        assert_eq!(full.minimum_byte_len(), None);

        // A one-byte page size reaches the whole 64-bit page space.
        let byte_pages = Memory64::with_page_size(u64::MAX, Some(u64::MAX), 1)?;
        assert_eq!(byte_pages.max_pages(), u64::MAX);
        assert_eq!(byte_pages.minimum_byte_len(), Some(u64::MAX));

        assert!(matches!(
            Memory64::new(MAX_MEMORY64_PAGES + 1, None),
            Err(Error::Invalid {
                detail: "memory minimum"
            })
        ));
        assert!(matches!(
            Memory64::new(2, Some(1)),
            Err(Error::Invalid {
                detail: "memory maximum"
            })
        ));
        assert!(matches!(
            Memory64::new(0, Some(MAX_MEMORY64_PAGES + 1)),
            Err(Error::Invalid {
                detail: "memory maximum"
            })
        ));
        assert!(matches!(
            Memory64::with_page_size(0, None, 2),
            Err(Error::Invalid {
                detail: "invalid custom page size"
            })
        ));
        Ok(())
    }

    #[test]
    fn limits_round_trip_through_the_decoded_memory_type() -> Result<(), Error> {
        let limits = Memory64::new(1, Some(4))?;
        let ty = limits.memory_type();
        assert!(ty.memory64);
        assert!(!ty.shared);
        assert_eq!(ty.minimum, 1);
        assert_eq!(ty.maximum, Some(4));
        assert_eq!(ty.pagesize, 65_536);
        assert_eq!(limits.index_type(), ValType::I64);
        assert_eq!(Memory64::from_memory_type(ty), Some(limits));
        let memory32 = MemType {
            memory64: false,
            ..ty
        };
        assert_eq!(Memory64::from_memory_type(memory32), None);
        Ok(())
    }

    #[test]
    fn growth_stops_at_the_declared_and_index_limits() -> Result<(), Error> {
        let memory = Memory64::new(2, Some(4))?;
        assert_eq!(memory.grow(2, 2), Some(4));
        assert_eq!(memory.grow(4, 1), None);
        assert_eq!(memory.grow(3, 2), None);
        // A current count above the declared maximum never succeeds, even
        // with a zero delta.
        assert_eq!(memory.grow(5, 0), None);
        assert_eq!(memory.grow(0, 0), Some(0));

        let unbounded = Memory64::new(0, None)?;
        assert_eq!(
            unbounded.grow(MAX_MEMORY64_PAGES, 0),
            Some(MAX_MEMORY64_PAGES)
        );
        assert_eq!(unbounded.grow(MAX_MEMORY64_PAGES, 1), None);
        // `u64` page counts cannot pass `2^64 - 1`; the addition is checked.
        let full = Memory64::with_page_size(u64::MAX, Some(u64::MAX), 1)?;
        assert_eq!(full.grow(u64::MAX, 0), Some(u64::MAX));
        assert_eq!(full.grow(u64::MAX, 1), None);
        assert_eq!(unbounded.grow(u64::MAX, 1), None);
        Ok(())
    }

    #[test]
    fn effective_address_is_checked_in_the_64_bit_space() -> Result<(), Error> {
        assert_eq!(effective_address(0, 0, 4, 4), Ok(0));
        assert_eq!(effective_address(0, 0, 4, 3), Err(Trap::OutOfBoundsMemory));
        assert_eq!(effective_address(1, 2, 1, 4), Ok(3));
        assert_eq!(effective_address(1, 2, 1, 3), Err(Trap::OutOfBoundsMemory));
        // `addr + offset + size` overflows the 64-bit address space.
        assert_eq!(
            effective_address(u64::MAX, 0, 1, u64::MAX),
            Err(Trap::OutOfBoundsMemory)
        );
        assert_eq!(
            effective_address(u64::MAX, 1, 0, u64::MAX),
            Err(Trap::OutOfBoundsMemory)
        );
        // A zero-length access at the end of memory fits.
        assert_eq!(effective_address(5, 0, 0, 5), Ok(5));
        assert_eq!(effective_address(6, 0, 0, 5), Err(Trap::OutOfBoundsMemory));
        assert_eq!(effective_address(u64::MAX, 0, 0, u64::MAX), Ok(u64::MAX));

        // Addresses above the 32-bit space are ordinary here.
        let over_four_gib = u64::from(u32::MAX) + 1;
        assert_eq!(
            effective_address(over_four_gib, 0, 1, 1 << 33),
            Ok(over_four_gib)
        );

        assert!(range_fits(4, 0, 4));
        assert!(!range_fits(5, 0, 4));
        assert!(range_fits(u64::MAX, 0, u64::MAX));
        assert!(!range_fits(u64::MAX, 1, u64::MAX));

        assert!(offset_fits(true, u64::MAX));
        assert!(offset_fits(false, u64::from(u32::MAX)));
        assert!(!offset_fits(false, u64::from(u32::MAX) + 1));
        Ok(())
    }

    #[test]
    fn parser_builds_validated_memory64_limits() -> Result<(), Error> {
        for (flags, minimum, maximum) in [(0x04, 1, None), (0x05, 2, Some(3)), (0x07, 2, Some(3))] {
            let module = Module::parse(&wasm(&[memory_section(flags, minimum, maximum)]))?;
            let ty = module.memories[0].ty;
            assert!(ty.memory64);
            assert_eq!(ty.minimum, minimum);
            assert_eq!(ty.maximum, maximum);
            assert_eq!(ty.pagesize, 65_536);
            // Flag bit 1 is the threads proposal's shared bit.
            assert_eq!(ty.shared, flags & 0x02 != 0);
        }

        let too_large = Module::parse(&wasm(&[memory_section(0x04, MAX_MEMORY64_PAGES + 1, None)]));
        assert!(matches!(
            too_large,
            Err(Error::Invalid {
                detail: "memory minimum"
            })
        ));
        let inverted = Module::parse(&wasm(&[memory_section(0x05, 2, Some(1))]));
        assert!(matches!(
            inverted,
            Err(Error::Invalid {
                detail: "memory maximum"
            })
        ));
        let malformed = Module::parse(&wasm(&[memory_section(0x08, 0, None)]));
        match malformed {
            Err(Error::Malformed { detail, .. }) => {
                assert_eq!(detail, "malformed limits flags");
            }
            _ => return Err(Error::invalid("expected malformed limits flags")),
        }
        Ok(())
    }

    #[test]
    fn memory64_load_store_and_data_use_i64_addresses() -> Result<(), Error> {
        let body = [i64_const(8), load_i64(0)].concat();
        let values = run_i64(
            memory_section(0x04, 1, None),
            &body,
            Some(active_data(&[1, 2, 3, 4, 5, 6, 7, 8], 8)),
        )?;
        assert_eq!(only_i64(values)?, 0x0807_0605_0403_0201);
        Ok(())
    }

    #[test]
    fn memory64_size_and_grow_take_and_return_i64() -> Result<(), Error> {
        // `memory.size` on a one-page 64-bit memory.
        let values = run_i64(memory_section(0x04, 1, None), &[0x3F, 0x00], None)?;
        assert_eq!(only_i64(values)?, 1);

        // Grow by one page, drop the old count, then read the new size.
        let grow = [i64_const(1), vec![0x40, 0x00], vec![0x1A, 0x3F, 0x00]].concat();
        let values = run_i64(memory_section(0x05, 1, Some(4)), &grow, None)?;
        assert_eq!(only_i64(values)?, 2);
        Ok(())
    }

    #[test]
    fn memory64_rejects_a_32_bit_address_operand() -> Result<(), Error> {
        // Spec: the address operand type follows the memory's index type.
        let body = [vec![0x41, 0x00], load_i64(0)].concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memory_section(0x04, 1, None),
            export_run(),
            code_one(&body),
        ];
        assert!(matches!(
            Module::parse(&wasm(&parts)),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
        Ok(())
    }

    #[test]
    fn memory32_rejects_a_64_bit_address_operand() -> Result<(), Error> {
        let body = [i64_const(0), load_i32(0)].concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memory_section(0x00, 1, None),
            export_run(),
            code_one(&body),
        ];
        assert!(matches!(
            Module::parse(&wasm(&parts)),
            Err(Error::Invalid {
                detail: "type mismatch"
            })
        ));
        Ok(())
    }

    #[test]
    fn static_offsets_above_four_gibibytes_follow_the_index_width() -> Result<(), Error> {
        let huge_offset = 1u64 << 32;

        // A 64-bit memory accepts the offset and traps when it leaves memory.
        let body = [i64_const(0), load_i64(huge_offset)].concat();
        match run_i64(memory_section(0x04, 1, None), &body, None) {
            Err(Error::Trap(Trap::OutOfBoundsMemory)) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::invalid("expected trap")),
        }

        // A 32-bit memory rejects the same encoded offset during validation.
        let body = [i64_const(0), load_i32(huge_offset)].concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memory_section(0x00, 1, None),
            export_run(),
            code_one(&body),
        ];
        assert!(matches!(
            Module::parse(&wasm(&parts)),
            Err(Error::Invalid {
                detail: "offset out of range"
            })
        ));
        Ok(())
    }

    #[test]
    fn memory64_bulk_fill_copy_and_init_use_64_bit_addresses() -> Result<(), Error> {
        // `memory.fill`: destination and length are `i64`/`i64`, value `i32`.
        let fill = [
            i64_const(4),
            i32_const(0xAB),
            i64_const(3),
            vec![0xFC, 0x0B, 0x00],
            i64_const(4),
            load_i64(0),
        ]
        .concat();
        let values = run_i64(memory_section(0x04, 1, None), &fill, None)?;
        assert_eq!(only_i64(values)?, 0x00AB_ABAB);

        // `memory.copy` inside one 64-bit memory: dest, source, and length
        // are all `i64`.
        let copy = [
            i64_const(8),
            i64_const(0),
            i64_const(8),
            vec![0xFC, 0x0A, 0x00, 0x00],
            i64_const(8),
            load_i64(0),
        ]
        .concat();
        let values = run_i64(
            memory_section(0x04, 1, None),
            &copy,
            Some(active_data(&[1, 2, 3, 4, 5, 6, 7, 8], 0)),
        )?;
        assert_eq!(only_i64(values)?, 0x0807_0605_0403_0201);

        // `memory.init`: destination is `i64`; the segment offset and length
        // stay `i32` because data segments are 32-bit.
        let init = [
            i64_const(16),
            i32_const(0),
            i32_const(8),
            vec![0xFC, 0x08, 0x00, 0x00],
            i64_const(16),
            load_i64(0),
        ]
        .concat();
        let values = run_i64_counted(
            memory_section(0x04, 1, None),
            &init,
            passive_data(&[1, 2, 3, 4, 5, 6, 7, 8]),
        )?;
        assert_eq!(only_i64(values)?, 0x0807_0605_0403_0201);
        Ok(())
    }

    #[test]
    fn memory64_bulk_operations_check_the_whole_64_bit_range() -> Result<(), Error> {
        // A zero-length fill at `u64::MAX` is past a one-page memory and
        // traps: the address is not narrowed to 32 bits first.
        let fill = [
            i64_const(u64::MAX),
            i32_const(0),
            i64_const(0),
            vec![0xFC, 0x0B, 0x00],
            i64_const(0),
            load_i64(0),
        ]
        .concat();
        match run_i64(memory_section(0x04, 1, None), &fill, None) {
            Err(Error::Trap(Trap::OutOfBoundsMemory)) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::invalid("expected trap")),
        }

        // `memory.init` after `data.drop` sees an empty segment, so a
        // one-byte initialisation traps while a zero-length one succeeds.
        let init = [
            vec![0xFC, 0x09, 0x00],
            i64_const(0),
            i32_const(0),
            i32_const(1),
            vec![0xFC, 0x08, 0x00, 0x00],
            i64_const(0),
            load_i64(0),
        ]
        .concat();
        match run_i64_counted(memory_section(0x04, 1, None), &init, passive_data(&[1])) {
            Err(Error::Trap(Trap::OutOfBoundsMemory)) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::invalid("expected trap")),
        }

        let empty = [
            vec![0xFC, 0x09, 0x00],
            i64_const(0),
            i32_const(0),
            i32_const(0),
            vec![0xFC, 0x08, 0x00, 0x00],
            i64_const(7),
        ]
        .concat();
        let values = run_i64_counted(memory_section(0x04, 1, None), &empty, passive_data(&[1]))?;
        assert_eq!(only_i64(values)?, 7);
        Ok(())
    }

    #[test]
    fn memory64_copy_between_mixed_width_memories_uses_the_narrow_length() -> Result<(), Error> {
        // Memory 0 is 64-bit, memory 1 is 32-bit. The length operand is the
        // narrower `i32`, while each address keeps its memory's index type.
        let body = [
            i64_const(8),
            i32_const(0),
            i32_const(8),
            vec![0xFC, 0x0A, 0x00, 0x01],
            i64_const(8),
            load_i64(0),
        ]
        .concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            section(0x03, &[0x01, 0x00]),
            memories_section(&[(0x04, 1, None), (0x00, 1, None)]),
            export_run(),
            code_one(&body),
            active_data32(1, &[1, 2, 3, 4, 5, 6, 7, 8], 0),
        ];
        let module = Module::parse(&wasm(&parts))?;
        let values = Instance::instantiate(&module, Vec::new())?.invoke("run", &[])?;
        assert_eq!(only_i64(values)?, 0x0807_0605_0403_0201);
        Ok(())
    }

    #[test]
    fn memory64_grow_failure_returns_the_64_bit_sentinel() -> Result<(), Error> {
        // `memory.grow` fails when it would pass the declared maximum, and
        // the failure value is `-1 : i64`, not a truncated `i32`.
        let body = [i64_const(1), vec![0x40, 0x00]].concat();
        let values = run_i64(memory_section(0x05, 1, Some(1)), &body, None)?;
        assert_eq!(only_i64(values)?, u64::MAX);

        // A delta above the 32-bit page space is representable and fails only
        // against the limits, rather than being narrowed.
        let body = [i64_const(1 << 32), vec![0x40, 0x00]].concat();
        let values = run_i64(memory_section(0x05, 1, Some(4)), &body, None)?;
        assert_eq!(only_i64(values)?, u64::MAX);
        Ok(())
    }

    #[test]
    fn memory64_imports_keep_the_64_bit_index_space() -> Result<(), Error> {
        let body = [i64_const(0), load_i64(0)].concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            imported_memory_section(0x05, 1, Some(4)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&body),
        ];
        let module = Module::parse(&wasm(&parts))?;

        let mut image = vec![0u8; 2 * 65_536];
        image
            .get_mut(..8)
            .ok_or(Error::invalid("image"))?
            .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let mut instance = Instance::instantiate(
            &module,
            vec![ImportValue::Memory {
                bytes: image.clone(),
                maximum: Some(4),
            }],
        )?;
        assert_eq!(
            only_i64(instance.invoke("run", &[])?)?,
            0x0807_0605_0403_0201
        );

        // The host maximum and image are checked against the memory64 limits.
        let over_maximum = Instance::instantiate(
            &module,
            vec![ImportValue::Memory {
                bytes: image.clone(),
                maximum: Some(5),
            }],
        );
        assert!(matches!(over_maximum, Err(Error::Link { .. })));
        let short_image = Instance::instantiate(
            &module,
            vec![ImportValue::Memory {
                bytes: vec![0; 100],
                maximum: None,
            }],
        );
        assert!(matches!(short_image, Err(Error::Link { .. })));
        let below_minimum = Instance::instantiate(
            &module,
            vec![ImportValue::Memory {
                bytes: vec![0; 0],
                maximum: None,
            }],
        );
        assert!(matches!(below_minimum, Err(Error::Link { .. })));
        Ok(())
    }

    #[test]
    fn store_memory64_links_into_an_importing_instance() -> Result<(), Error> {
        let body = [i64_const(16), load_i64(0)].concat();
        let parts = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            imported_memory_section(0x05, 1, Some(2)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&body),
        ];
        let module = Module::parse(&wasm(&parts))?;

        let store = Store::new();
        let mut image = vec![0u8; 65_536];
        image
            .get_mut(16..24)
            .ok_or(Error::invalid("image"))?
            .copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let memory = store.new_memory64(image, Some(2))?;
        let mut instance = Instance::instantiate_in_store(
            &module,
            vec![ImportValue::SharedMemory(memory.clone())],
            &store,
        )?;
        assert_eq!(
            only_i64(instance.invoke("run", &[])?)?,
            0x100F_0E0D_0C0B_0A09
        );

        // A 32-bit declaration does not match a 64-bit shared memory.
        let parts32 = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7F]),
            imported_memory_section(0x01, 1, Some(2)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&[i32_const(0), load_i32(0)].concat()),
        ];
        let module32 = Module::parse(&wasm(&parts32))?;
        let mismatch = Instance::instantiate_in_store(
            &module32,
            vec![ImportValue::SharedMemory(memory)],
            &store,
        );
        assert!(matches!(mismatch, Err(Error::Link { .. })));

        assert!(matches!(
            store.new_memory64(vec![0; 100], None),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_memory64(vec![0; 65_536], Some(MAX_MEMORY64_PAGES + 1)),
            Err(Error::Invalid { .. })
        ));
        Ok(())
    }

    #[test]
    fn shared_memory64_atomics_use_64_bit_addresses_and_wait_semantics() -> Result<(), Error> {
        // Limits flags 0x07: has maximum, shared, 64-bit index type.
        let shared = memory_section(0x07, 1, Some(2));

        // i64.atomic.store @8 = 42; i64.atomic.rmw.add @8, 5 -> 42; load @8.
        let atomics = [
            i64_const(8),
            i64_const(42),
            vec![0xFE, 0x18, 0x03, 0x00],
            i64_const(8),
            i64_const(5),
            vec![0xFE, 0x1F, 0x03, 0x00],
            vec![0x1A],
            i64_const(8),
            vec![0xFE, 0x11, 0x03, 0x00],
        ]
        .concat();
        let values = run_i64(shared.clone(), &atomics, None)?;
        assert_eq!(only_i64(values)?, 47);

        // A 64-bit atomic access traps when its 64-bit effective address is
        // not naturally aligned.
        let unaligned = [i64_const(4), vec![0xFE, 0x11, 0x03, 0x00]].concat();
        match run_i64(shared.clone(), &unaligned, None) {
            Err(Error::Trap(Trap::UnalignedAtomic)) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::invalid("expected trap")),
        }

        // memory.atomic.wait64 with a matching value and zero timeout reports
        // 2 ("timed-out"); a mismatch reports 1 ("not-equal"). Both take an
        // i64 address followed by an i64 expected value.
        let wait = |expected: u64, timeout: u64| {
            [
                i64_const(0),
                i64_const(expected),
                i64_const(timeout),
                vec![0xFE, 0x02, 0x03, 0x00],
                vec![0xAD],
            ]
            .concat()
        };
        let values = run_i64(shared.clone(), &wait(0, 0), None)?;
        assert_eq!(only_i64(values)?, 2);
        let values = run_i64(shared.clone(), &wait(1, 0), None)?;
        assert_eq!(only_i64(values)?, 1);

        // Wait traps on unshared memory64; notify returns zero there without
        // trapping.
        let unshared = memory_section(0x05, 1, Some(2));
        match run_i64(unshared.clone(), &wait(0, 0), None) {
            Err(Error::Trap(Trap::UnsharedMemory)) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::invalid("expected trap")),
        }
        let notify = [
            i64_const(0),
            i32_const(1),
            vec![0xFE, 0x00, 0x02, 0x00],
            vec![0xAD],
        ]
        .concat();
        let values = run_i64(shared.clone(), &notify, None)?;
        assert_eq!(only_i64(values)?, 0);
        let values = run_i64(unshared, &notify, None)?;
        assert_eq!(only_i64(values)?, 0);
        Ok(())
    }

    #[test]
    fn host_shared_memory_constructors_link_with_shared_declarations() -> Result<(), Error> {
        let store = Store::new();

        // 32-bit shared memory linked into a shared importing module.
        let mut image32 = vec![0u8; 65_536];
        image32
            .get_mut(16..20)
            .ok_or(Error::invalid("image"))?
            .copy_from_slice(&[1, 2, 3, 4]);
        let memory32 = store.new_shared_memory(image32, 2)?;
        let parts32 = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7F]),
            imported_memory_section(0x03, 1, Some(2)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&[i32_const(16), load_i32(0)].concat()),
        ];
        let module32 = Module::parse(&wasm(&parts32))?;
        let values = Instance::instantiate_in_store(
            &module32,
            vec![ImportValue::SharedMemory(memory32.clone())],
            &store,
        )?
        .invoke("run", &[])?;
        assert_eq!(values, [Value::I32(0x0403_0201)]);

        // An unshared declaration rejects a shared memory object.
        let parts32_unshared = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7F]),
            imported_memory_section(0x01, 1, Some(2)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&[i32_const(16), load_i32(0)].concat()),
        ];
        let unshared_module = Module::parse(&wasm(&parts32_unshared))?;
        assert!(matches!(
            Instance::instantiate_in_store(
                &unshared_module,
                vec![ImportValue::SharedMemory(memory32)],
                &store
            ),
            Err(Error::Link { .. })
        ));

        // 64-bit shared memory linked into a shared memory64 importing module.
        let mut image64 = vec![0u8; 65_536];
        image64
            .get_mut(16..24)
            .ok_or(Error::invalid("image"))?
            .copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let memory64 = store.new_shared_memory64(image64, 2)?;
        let parts64 = vec![
            section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7E]),
            imported_memory_section(0x07, 1, Some(2)),
            section(0x03, &[0x01, 0x00]),
            export_run(),
            code_one(&[i64_const(16), load_i64(0)].concat()),
        ];
        let module64 = Module::parse(&wasm(&parts64))?;
        let values = Instance::instantiate_in_store(
            &module64,
            vec![ImportValue::SharedMemory(memory64)],
            &store,
        )?
        .invoke("run", &[])?;
        assert_eq!(only_i64(values)?, 0x100F_0E0D_0C0B_0A09);

        // Shared constructors validate alignment, page counts, and bounds.
        assert!(matches!(
            store.new_shared_memory(vec![0; 100], 1),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_shared_memory(vec![0; 65_536], 65_537),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_shared_memory(vec![0; 2 * 65_536], 1),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_shared_memory64(vec![0; 100], 1),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_shared_memory64(vec![0; 65_536], MAX_MEMORY64_PAGES + 1),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            store.new_shared_memory64(vec![0; 2 * 65_536], 1),
            Err(Error::Invalid { .. })
        ));
        Ok(())
    }
}
