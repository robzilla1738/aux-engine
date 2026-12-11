#![allow(unsafe_code)]

//! Executable extraction bridge for `proofs/verus/ae_gc_invariants.rs`.
//!
//! Spec: SPEC.md §5 (GC barriers, safepoints, & cage safety: no reachable
//! object is freed; no in-cage write can forge an external pointer).
//!
//! The Verus model proves its lemmas over abstract state; this test binary
//! checks the *same obligations* against the real `ae-gc` implementation, so
//! the proof is anchored to shipped code rather than floating beside it:
//!
//! - `lemma_compressed_roundtrip` → [`compressed_roundtrip_matches_verus_lemma`]:
//!   exhaustive over the low 16 MiB plus full-range strided and boundary
//!   coverage of the 32 GiB cage domain.
//! - `lemma_null_never_aliases_object` → same test: no valid offset encodes
//!   to raw `0`.
//! - `lemma_forged_external_handle_rejected` →
//!   [`forged_external_handles_rejected`]: every forged/stale/mistyped handle
//!   fails validation on the real [`ExternalPointerTable`].
//! - `lemma_reachable_object_not_swept` → [`rooted_objects_survive_major_collection`]:
//!   rooted objects are never swept; unrooted ones are.
//!
//! `cargo xtask verify` runs the bounded suite. The full-domain sweep lives in
//! `extended_compressed_exhaustive`, marked `#[ignore]`: run it explicitly via
//! `cargo test -p ae-gc --release --test verus_model_conformance
//! -- --ignored --nocapture`. Its receipt is archived under
//! `evidence/proofs/` (see `proofs/README.md`).

use std::error::Error;

use ae_gc::cage::{CAGE_ALIGNMENT, CAGE_SIZE, COMPRESSED_SHIFT, CompressedPtr};
use ae_gc::external_table::{ExternalHandle, ExternalPointerTable, ExternalTypeTag};
use ae_gc::{Gc, GcBarrierToken, GcError, GcField, GcHeap, PointerUpdater, Trace, Tracer};

type TestResult = Result<(), Box<dyn Error>>;

const TAG_A: ExternalTypeTag = ExternalTypeTag::new(0xA11C);
const TAG_B: ExternalTypeTag = ExternalTypeTag::new(0xBEEF);

/// Mirrors Verus `valid_object_offset`: nonzero, in-cage, 8-byte aligned.
fn is_valid_object_offset(offset: usize) -> bool {
    offset != 0 && offset < CAGE_SIZE && offset.is_multiple_of(CAGE_ALIGNMENT)
}

fn check_roundtrip(offset: usize) -> Result<(), String> {
    if !is_valid_object_offset(offset) {
        return Err(format!("test bug: checked invalid offset {offset}"));
    }
    let ptr = CompressedPtr::from_offset(offset)
        .map_err(|e| format!("valid offset {offset:#x} rejected: {e:?}"))?;
    if ptr.raw() == 0 {
        return Err(format!("valid offset {offset:#x} aliases null"));
    }
    match ptr.offset() {
        Some(decoded) if decoded == offset => Ok(()),
        other => Err(format!(
            "decode(encode({offset:#x})) = {other:?}, expected {offset:#x}"
        )),
    }
}

/// Bounded-exhaustive mirror of Verus `lemma_compressed_roundtrip` +
/// `lemma_null_never_aliases_object` against the real encoder.
#[test]
fn compressed_roundtrip_matches_verus_lemma() -> TestResult {
    // Exhaustive over the low 16 MiB (2^21 offsets): catches off-by-one and
    // shift errors near zero, the null reservation, and small alignments.
    const LOW_EXHAUSTIVE_END: usize = 16 * 1024 * 1024;
    let mut checked: u64 = 0;
    let mut offset = CAGE_ALIGNMENT;
    while offset < LOW_EXHAUSTIVE_END {
        check_roundtrip(offset).map_err(|e| format!("low region: {e}"))?;
        checked += 1;
        offset += CAGE_ALIGNMENT;
    }
    // Full-range strided sweep: every 4 KiB page base across the 32 GiB cage.
    let mut page_base = CAGE_ALIGNMENT;
    while page_base < CAGE_SIZE {
        check_roundtrip(page_base).map_err(|e| format!("strided: {e}"))?;
        checked += 1;
        page_base += 4096;
    }
    // Boundary and adversarial values (valid and invalid alike).
    let edges: &[usize] = &[
        0,
        1,
        7,
        8,
        9,
        15,
        16,
        CAGE_ALIGNMENT - 1,
        CAGE_SIZE - 16,
        CAGE_SIZE - 8,
        CAGE_SIZE - 1,
        CAGE_SIZE,
        CAGE_SIZE + 8,
        usize::MAX,
        usize::MAX - 7,
        (u32::MAX as usize) << COMPRESSED_SHIFT,
        ((u32::MAX as usize) << COMPRESSED_SHIFT) + 8,
        1 << 35,
        (1 << 35) - 8,
        64 * 1024,     // guard prefix end
        64 * 1024 + 8, // first allocatable offset past the guard
    ];
    for &edge in edges {
        if is_valid_object_offset(edge) {
            check_roundtrip(edge).map_err(|e| format!("edge {edge:#x}: {e}"))?;
            checked += 1;
        } else {
            assert!(
                CompressedPtr::from_offset(edge).is_err(),
                "invalid offset {edge:#x} must be rejected"
            );
        }
    }
    assert!(checked > 9_000_000, "sweep covered {checked} offsets");
    Ok(())
}

/// Raw-space totality: decoding every 16-bit raw value is total, null is the
/// unique raw with no offset, and every decodable in-cage aligned offset
/// re-encodes exactly. (Full 32-bit raw space is covered by the `#[ignore]`
///d extended sweep below.)
#[test]
fn raw_space_decode_is_total_and_null_safe() -> TestResult {
    for raw in 0..=u16::MAX {
        let ptr = CompressedPtr::from_raw(u32::from(raw));
        if raw == 0 {
            assert!(ptr.is_null(), "raw 0 must be null");
            assert!(ptr.offset().is_none(), "null has no offset");
        } else {
            let decoded = ptr.offset().ok_or("nonzero raw must decode")?;
            assert_eq!(decoded, (u32::from(raw) as usize) << COMPRESSED_SHIFT);
            // Re-encode round-trips whenever the decoded offset is cage-valid.
            if is_valid_object_offset(decoded) {
                let back = CompressedPtr::from_offset(decoded)?;
                assert_eq!(back.raw(), u32::from(raw));
            }
        }
    }
    // Top of raw space: raw `u32::MAX` is the densest valid encoding — it
    // decodes to `CAGE_SIZE - 8` and re-encodes exactly. The first offset
    // that never encodes is `CAGE_SIZE` itself (covered in the edge table).
    let top = CompressedPtr::from_raw(u32::MAX);
    assert_eq!(top.offset(), Some(CAGE_SIZE - CAGE_ALIGNMENT));
    assert_eq!(
        CompressedPtr::from_offset(CAGE_SIZE - CAGE_ALIGNMENT)?.raw(),
        u32::MAX
    );
    Ok(())
}

/// Full-domain sweep: every valid offset in the 32 GiB cage round-trips.
/// ~2^29 iterations; run explicitly in release mode (see module docs).
#[test]
#[ignore = "full 32 GiB sweep: run explicitly with --release -- --ignored"]
fn extended_compressed_exhaustive() -> TestResult {
    let mut offset = CAGE_ALIGNMENT;
    let mut checked: u64 = 0;
    while offset < CAGE_SIZE {
        let ptr = CompressedPtr::from_offset(offset)
            .map_err(|e| format!("valid offset {offset:#x} rejected: {e:?}"))?;
        assert_ne!(ptr.raw(), 0, "offset {offset:#x} aliases null");
        assert_eq!(ptr.offset(), Some(offset));
        checked += 1;
        offset += CAGE_ALIGNMENT;
    }
    assert_eq!(checked, (CAGE_SIZE / CAGE_ALIGNMENT - 1) as u64);
    Ok(())
}

/// Executable mirror of Verus `lemma_forged_external_handle_rejected`:
/// the real table rejects forged, stale, mistyped, and null handles, and
/// only the genuine handle resolves.
#[test]
fn forged_external_handles_rejected() -> TestResult {
    let mut table = ExternalPointerTable::new();
    let live = table.insert(TAG_A, 0x5EED_u64)?;

    // The genuine handle validates and resolves under the right tag+type.
    table.validate(live, TAG_A)?;
    assert_eq!(table.get::<u64>(live, TAG_A)?, &0x5EED_u64);

    // Forged generation: same slot, wrong generation must fail everywhere.
    let forged_gen = ExternalHandle::from_raw(live.raw() ^ (1 << 22));
    assert!(table.validate(forged_gen, TAG_A).is_err());
    assert!(table.get::<u64>(forged_gen, TAG_A).is_err());

    // Wrong tag, wrong Rust type, and null handle all fail.
    assert!(table.validate(live, TAG_B).is_err());
    assert!(table.get::<u32>(live, TAG_A).is_err());
    assert!(table.validate(ExternalHandle::NULL, TAG_A).is_err());

    // After removal the slot generation bumps: the stale handle is dead even
    // though its slot index is recycled by the next insert.
    let removed: u64 = table.remove(live, TAG_A)?;
    assert_eq!(removed, 0x5EED_u64);
    assert!(table.validate(live, TAG_A).is_err());
    let recycled = table.insert(TAG_A, 0xBEEF_u64)?;
    assert_ne!(recycled, live, "generation must rotate on recycle");
    assert!(table.validate(live, TAG_A).is_err());
    assert_eq!(table.get::<u64>(recycled, TAG_A)?, &0xBEEF_u64);
    Ok(())
}

#[derive(Debug)]
struct ChainNode {
    next: GcField<ChainNode>,
    value: u64,
}

impl ChainNode {
    fn lone(value: u64) -> Self {
        Self {
            next: GcField::null(),
            value,
        }
    }

    fn linked<'gc>(
        value: u64,
        next: Option<Gc<'gc, ChainNode>>,
        edges: &GcBarrierToken<'gc>,
    ) -> Self {
        Self {
            next: edges.field_option(next),
            value,
        }
    }
}

// SAFETY: traces exactly the single `GcField` edge; no other GC edges exist.
unsafe impl Trace for ChainNode {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.next);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.next);
    }
}

/// Executable mirror of Verus `lemma_reachable_object_not_swept`: objects
/// reachable from roots at the snapshot survive a full major collection with
/// values intact, while unrooted garbage is reclaimed.
#[test]
fn rooted_objects_survive_major_collection() -> TestResult {
    let mut heap = GcHeap::new()?;

    // Build a rooted chain head -> mid -> tail and keep the head alive in a
    // persistent `Root` across the collection.
    let head_root = heap.mutate(|mut scope| -> Result<_, GcError> {
        let tail = scope.alloc(ChainNode::lone(3))?;
        let mid = scope.alloc_with(|edges| ChainNode::linked(2, Some(tail), edges))?;
        let top = scope.alloc_with(|edges| ChainNode::linked(1, Some(mid), edges))?;
        scope.root(top)
    })?;

    // Allocate unrooted garbage to give the sweeper something to reclaim.
    heap.mutate(|mut scope| -> Result<(), GcError> {
        for value in 0..1024_u64 {
            scope.alloc(ChainNode::lone(value))?;
        }
        Ok(())
    })?;

    let live_before = heap.stats().live_cells;
    let (_remark, sweep) = heap.collect_major()?;
    let live_after = heap.stats().live_cells;
    assert!(
        sweep.cells_swept > 0,
        "unrooted garbage must be reclaimed, got {sweep:?}"
    );
    assert!(
        live_after < live_before,
        "sweep must reclaim garbage: {live_before} -> {live_after}"
    );

    // The rooted chain is intact with exact values after the collection.
    heap.mutate(|scope| -> Result<(), GcError> {
        let first: Gc<'_, ChainNode> = scope.handle_from_root(&head_root)?;
        assert_eq!(scope.get(first)?.value, 1);
        let mid: Gc<'_, ChainNode> = scope.handle_from_live(scope.get(first)?.next.raw())?;
        assert_eq!(scope.get(mid)?.value, 2);
        let tail: Gc<'_, ChainNode> = scope.handle_from_live(scope.get(mid)?.next.raw())?;
        assert_eq!(scope.get(tail)?.value, 3);
        Ok(())
    })?;
    heap.audit_invariants().map_err(|v| format!("{v:?}"))?;
    Ok(())
}
