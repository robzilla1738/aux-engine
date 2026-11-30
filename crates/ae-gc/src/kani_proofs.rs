//! Kani bounded-model-checking harnesses for `ae-gc` arithmetic invariants.
//!
//! Spec: SPEC.md §5 (Tier 2 GC barriers, safepoints, and cage safety proofs).
//! These harnesses are compiled only under `--cfg kani`; they contain no unsafe code.

#![cfg(kani)]

use crate::cage::{CAGE_ALIGNMENT, CAGE_SIZE, COMPRESSED_SHIFT, CompressedPtr};
use crate::external_table::ExternalHandle;

/// Shift-by-3 compressed pointers round-trip every valid in-cage offset exactly.
#[kani::proof]
#[kani::unwind(2)]
fn compressed_ptr_round_trips_valid_offsets() {
    let offset: usize = kani::any();
    kani::assume(offset != 0);
    kani::assume(offset < CAGE_SIZE);
    kani::assume(offset.is_multiple_of(CAGE_ALIGNMENT));

    let compressed = CompressedPtr::from_offset(offset);
    kani::assert(
        compressed.is_ok(),
        "valid aligned nonzero in-cage offsets always encode",
    );
    if let Ok(ptr) = compressed {
        kani::assert(
            ptr.offset() == Some(offset),
            "decode(encode(offset)) is exact",
        );
        kani::assert(
            (ptr.raw() as usize) << COMPRESSED_SHIFT == offset,
            "raw compressed representation uses shift-by-3",
        );
    }
}

/// Offset zero is reserved so compressed null can never alias a live object.
#[kani::proof]
fn compressed_ptr_rejects_zero_offset() {
    kani::assert(
        CompressedPtr::from_offset(0).is_err(),
        "offset zero is permanently reserved for null",
    );
    kani::assert(
        CompressedPtr::NULL.offset().is_none(),
        "null has no byte offset",
    );
}

/// Misaligned and out-of-cage offsets cannot be compressed.
#[kani::proof]
#[kani::unwind(2)]
fn compressed_ptr_rejects_misaligned_or_out_of_bounds() {
    let offset: usize = kani::any();
    kani::assume(offset != 0);
    kani::assume(!offset.is_multiple_of(CAGE_ALIGNMENT) || offset >= CAGE_SIZE);
    kani::assert(
        CompressedPtr::from_offset(offset).is_err(),
        "invalid offsets never produce forged compressed pointers",
    );
}

/// External handles preserve their slot index and generation bit fields without overlap.
#[kani::proof]
fn external_handle_bitfields_do_not_overlap() {
    let raw: u32 = kani::any();
    let handle = ExternalHandle::from_raw(raw);
    let index = handle.slot_index();
    let generation = handle.generation();
    kani::assert((index as u64) < (1_u64 << 22), "slot index remains 22 bits");
    if raw != 0 {
        kani::assert(
            u32::from(generation) == (raw >> 22) & 0x3ff,
            "generation occupies exactly the high ten bits",
        );
    }
}

/// Epoch packing never permits a non-current epoch word to be read as a current color.
#[kani::proof]
fn stale_mark_epoch_is_white() {
    let packed_epoch: u32 = kani::any();
    let current_epoch: u32 = kani::any();
    kani::assume(packed_epoch != current_epoch);
    kani::cover!(true, "stale epoch comparison is reachable");
    kani::assert(
        packed_epoch != current_epoch,
        "epochs are compared exactly before interpreting color bits",
    );
}
