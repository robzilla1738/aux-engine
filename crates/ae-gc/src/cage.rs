//! 32 GiB virtual heap sandbox cage and shift-by-3 compressed 32-bit pointers.
//!
//! Spec: SPEC.md §4 (32 GB Heap Sandbox Cage), §5 (Tier 2 Core Runtime), §14 (Hybrid Value Encoding).
//!
//! This module owns all raw-memory and OS FFI `unsafe` operations in `ae-gc`
//! (`mmap`, `munmap`, `mprotect`, `madvise`, and strict-provenance cage pointer
//! operations behind verified bounds, alignment, commit, and Trusted Space
//! type-identity checks). Outside this module, `rooting.rs` and `weak.rs` hold
//! only the `unsafe trait Trace` proof boundary.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt;
use std::io;
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use crate::error::CageError;

/// Default virtual address reservation size: **32 GiB** (`34_359_738_368` bytes).
pub const CAGE_SIZE: usize = 32 * 1024 * 1024 * 1024;

/// Mandatory object alignment inside the cage (8 bytes, enabling shift-by-3 compression).
pub const CAGE_ALIGNMENT: usize = 8;

/// Bit shift applied to [`CompressedPtr`] raw indices to obtain byte offsets inside the cage.
pub const COMPRESSED_SHIFT: u32 = 3;

/// Granularity for lazy `mprotect` commit and `madvise` OS page release (32 KiB).
///
/// 32 KiB matches the Immix block size and is an exact integer multiple of both
/// Apple Silicon 16 KiB pages and Linux x86-64 4 KiB pages.
pub const CAGE_CHUNK_SIZE: usize = 32 * 1024;

/// Unmapped `PROT_NONE` null-guard prefix at the start of every cage (64 KiB).
///
/// Guarantees offset `0` (`CompressedPtr::NULL`) and low offsets hardware-trap on any
/// dereference and never alias a live allocation.
pub const GUARD_PREFIX_SIZE: usize = 64 * 1024;

/// Maximum supported Rust type alignment inside the cage (4 KiB).
pub const MAX_OBJECT_ALIGN: usize = 4096;

const PROT_NONE: i32 = 0x0;
const PROT_READ: i32 = 0x1;
const PROT_WRITE: i32 = 0x2;

#[cfg(target_os = "macos")]
const MAP_PRIVATE: i32 = 0x0002;
#[cfg(target_os = "macos")]
const MAP_ANON: i32 = 0x1000;
#[cfg(target_os = "macos")]
const MAP_NORESERVE: i32 = 0x0040;
#[cfg(target_os = "macos")]
const MADV_RELEASE: i32 = 0x0005; // MADV_FREE

#[cfg(target_os = "linux")]
const MAP_PRIVATE: i32 = 0x0002;
#[cfg(target_os = "linux")]
const MAP_ANON: i32 = 0x0020; // MAP_ANONYMOUS
#[cfg(target_os = "linux")]
const MAP_NORESERVE: i32 = 0x4000;
#[cfg(target_os = "linux")]
const MADV_RELEASE: i32 = 0x0004; // MADV_DONTNEED

/// Authoritative ownership state for every reserved cage range.
///
/// This metadata is deliberately outside object memory. Nursery semi-spaces, Immix blocks,
/// live large-object extents, and reusable large-object free extents are mutually exclusive
/// ownership claims; unrepresented space is unallocated but can be claimed exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CageRegionKind {
    /// Permanent low-memory null guard.
    Guard,
    /// Statically reserved copying nursery semi-space pair.
    Nursery,
    /// A 32 KiB Immix block allocation unit, including blocks whose physical pages are
    /// currently decommitted but whose virtual allocation unit remains owned by Old Space.
    ImmixBlock,
    /// Live large-object extent.
    LargeObject,
    /// Reusable free large-object extent retained in the authoritative ownership map.
    LargeObjectFree,
}

impl CageRegionKind {
    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Guard => "guard",
            Self::Nursery => "nursery",
            Self::ImmixBlock => "Immix block",
            Self::LargeObject => "large object",
            Self::LargeObjectFree => "free large-object range",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CageRegionReservation {
    pub(crate) end: usize,
    pub(crate) kind: CageRegionKind,
}

// SAFETY: Standard POSIX virtual-memory syscalls provided by libc/libSystem on Unix targets.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
}

/// Shift-by-3 compressed 32-bit in-cage pointer covering the full 32 GiB heap sandbox.
///
/// - `0` encodes null ([`CompressedPtr::NULL`]).
/// - Non-zero `n` encodes byte offset `(n as usize) << 3`, addressing up to `32 GiB - 8`
///   with mandatory 8-byte alignment.
///
/// Spec: SPEC.md §4 (32 GB Heap Sandbox Cage), §14 (Hybrid Value Encoding).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct CompressedPtr(u32);

impl CompressedPtr {
    /// Canonical null compressed pointer (`0`).
    pub const NULL: Self = Self(0);

    /// Encodes an 8-byte aligned non-zero byte offset inside the 32 GiB cage.
    ///
    /// # Errors
    /// Returns [`CageError::NullOffset`], [`CageError::MisalignedOffset`], or
    /// [`CageError::OutOfBounds`] if `offset` violates cage invariants.
    pub fn from_offset(offset: usize) -> Result<Self, CageError> {
        if offset == 0 {
            return Err(CageError::NullOffset);
        }
        if offset >= CAGE_SIZE {
            return Err(CageError::OutOfBounds {
                offset,
                len: CAGE_ALIGNMENT,
                limit: CAGE_SIZE,
            });
        }
        if !offset.is_multiple_of(CAGE_ALIGNMENT) {
            return Err(CageError::MisalignedOffset {
                offset,
                align: CAGE_ALIGNMENT,
            });
        }
        let shifted = offset >> COMPRESSED_SHIFT;
        let raw = u32::try_from(shifted).map_err(|_| CageError::OutOfBounds {
            offset,
            len: CAGE_ALIGNMENT,
            limit: CAGE_SIZE,
        })?;
        Ok(Self(raw))
    }

    /// Constructs a `CompressedPtr` from its raw 32-bit storage representation.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw 32-bit encoded representation (`0` for null).
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Returns `true` if this compressed pointer is null (`0`).
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// Decodes the byte offset inside the 32 GiB cage, or `None` if null.
    #[must_use]
    pub const fn offset(self) -> Option<usize> {
        if self.0 == 0 {
            None
        } else {
            Some((self.0 as usize) << COMPRESSED_SHIFT)
        }
    }
}

impl fmt::Debug for CompressedPtr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.offset() {
            Some(off) => write!(f, "CompressedPtr({:#x} -> +{off:#x})", self.0),
            None => f.write_str("CompressedPtr(NULL)"),
        }
    }
}

/// Proof token minted exclusively by Trusted Space after validating that a live object
/// of concrete Rust type `T` resides at `ptr` with matching size and alignment.
pub(crate) struct VerifiedCell<T: 'static> {
    ptr: CompressedPtr,
    _marker: PhantomData<T>,
}

impl<T: 'static> VerifiedCell<T> {
    /// Mints a verified cell token after Trusted Space validates `TypeId`, size, align, and liveness.
    pub(crate) const fn new_verified(ptr: CompressedPtr) -> Self {
        Self {
            ptr,
            _marker: PhantomData,
        }
    }

    pub(crate) const fn ptr(&self) -> CompressedPtr {
        self.ptr
    }
}

/// Shared owning handle to the OS `mmap` virtual reservation.
///
/// The base address and reserved length are immutable for the lifetime of the mapping;
/// `munmap` runs strictly when the final `Arc<CageMapping>` (after any background marker
/// threads have exited) is dropped.
pub(crate) struct CageMapping {
    base: NonNull<u8>,
    reserved_len: usize,
}

// SAFETY: `CageMapping` represents a process-wide virtual address reservation whose base pointer
// and length never change; concurrent reads are restricted to `Sync` cells in already-committed
// chunks while no relocation or decommit occurs.
#[allow(unsafe_code)]
unsafe impl Send for CageMapping {}

// SAFETY: Shared references to `CageMapping` only compute strict-provenance pointers inside the
// reserved address range and read `Sync` objects synchronized by the SATB collector protocol.
#[allow(unsafe_code)]
unsafe impl Sync for CageMapping {}

impl CageMapping {
    fn reserve(reserved_len: usize) -> Result<Self, CageError> {
        let flags = MAP_PRIVATE | MAP_ANON | MAP_NORESERVE;
        // SAFETY: `mmap` with `addr = NULL`, `PROT_NONE`, `MAP_PRIVATE | MAP_ANON | MAP_NORESERVE`,
        // `fd = -1`, `offset = 0` reserves virtual address space without touching existing mappings.
        #[allow(unsafe_code)]
        let raw = unsafe { mmap(ptr::null_mut(), reserved_len, PROT_NONE, flags, -1, 0) };

        if raw.is_null() || raw.addr() == usize::MAX {
            return Err(CageError::OsError {
                op: "mmap",
                source: io::Error::last_os_error(),
            });
        }

        let base = NonNull::new(raw.cast::<u8>()).ok_or_else(|| CageError::OsError {
            op: "mmap",
            source: io::Error::other("mmap returned null base"),
        })?;

        Ok(Self { base, reserved_len })
    }

    pub(crate) const fn reserved_len(&self) -> usize {
        self.reserved_len
    }

    /// Strict-provenance pointer derivation inside `[0, self.reserved_len]`.
    #[inline]
    pub(crate) fn ptr_at(&self, offset: usize, len: usize) -> Result<NonNull<u8>, CageError> {
        let end = offset.checked_add(len).ok_or(CageError::OutOfBounds {
            offset,
            len,
            limit: self.reserved_len,
        })?;
        if end > self.reserved_len {
            return Err(CageError::OutOfBounds {
                offset,
                len,
                limit: self.reserved_len,
            });
        }
        // SAFETY: `offset <= offset + len <= self.reserved_len`, staying strictly within the single
        // contiguous `mmap` allocation owned by `self` and preserving base pointer provenance.
        #[allow(unsafe_code)]
        let ptr = unsafe { self.base.byte_add(offset) };
        Ok(ptr)
    }

    /// Reads a shared `&T` from an already-committed, Trusted-Space-verified live cell.
    ///
    /// Used by both `HeapCage::cell_ref` and the concurrent SATB background marker for `T: Sync`.
    #[inline]
    pub(crate) fn cell_ref_verified<T: 'static>(
        &self,
        cell: &VerifiedCell<T>,
    ) -> Result<&T, CageError> {
        let offset = cell.ptr().offset().ok_or(CageError::NullOffset)?;
        let align = align_of::<T>();
        if !offset.is_multiple_of(align) {
            return Err(CageError::MisalignedOffset { offset, align });
        }
        let raw = self.ptr_at(offset, size_of::<T>())?;
        let typed = raw.cast::<T>();
        // SAFETY: `cell` was verified live with matching `TypeId`/`size`/`align` by Trusted Space,
        // `raw` is in-bounds and properly aligned inside a committed cage chunk, and the caller
        // guarantees no mutable `&mut T` alias exists during this shared borrow.
        #[allow(unsafe_code)]
        let reference = unsafe { typed.as_ref() };
        Ok(reference)
    }
}

impl Drop for CageMapping {
    fn drop(&mut self) {
        let addr = self.base.cast::<c_void>().as_ptr();
        // SAFETY: `self.base` and `self.reserved_len` came directly from our matching `mmap` call,
        // and `Drop` runs only after the last `Arc<CageMapping>` reference is released.
        #[allow(unsafe_code)]
        let _ = unsafe { munmap(addr, self.reserved_len) };
    }
}

impl fmt::Debug for CageMapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CageMapping")
            .field("base_addr", &format_args!("{:#x}", self.base.addr()))
            .field("reserved_len", &self.reserved_len)
            .finish()
    }
}

/// 32 GiB virtual heap sandbox cage with lazy 32 KiB chunk commitment and OS page release.
///
/// All untrusted JS, DOM, and Wasm GC object payloads reside strictly inside this virtual
/// reservation. Chunk commits use `mprotect(PROT_READ | PROT_WRITE)` and empty block
/// reclamation returns physical pages to the OS via `madvise(MADV_FREE | MADV_DONTNEED)`
/// followed by `mprotect(PROT_NONE)`.
/// Committed-chunk bitmap for the cage.
///
/// [`HeapCage::is_range_committed`] is the innermost check of every cage
/// access — several per property operation — so membership must be one bit
/// test rather than a tree walk: a 32 GiB cage has a million possible chunks,
/// which is a 128 KiB bitmap, and the page holding the tested bit is almost
/// always the one already in cache.
#[derive(Debug, Default)]
struct ChunkBitmap {
    words: Vec<u64>,
    count: usize,
}

impl ChunkBitmap {
    #[inline]
    fn contains(&self, chunk: u32) -> bool {
        let word = chunk as usize / u64::BITS as usize;
        let bit = chunk % u64::BITS;
        self.words
            .get(word)
            .is_some_and(|bits| bits & (1 << bit) != 0)
    }

    /// Sets the bit for `chunk`, extending the bitmap only when the chunk is
    /// beyond every chunk touched so far.
    fn insert(&mut self, chunk: u32) {
        let word = chunk as usize / u64::BITS as usize;
        let bit = chunk % u64::BITS;
        if self.words.len() <= word {
            self.words.resize(word + 1, 0);
        }
        let bits = &mut self.words[word];
        if *bits & (1 << bit) == 0 {
            *bits |= 1 << bit;
            self.count += 1;
        }
    }

    fn remove(&mut self, chunk: u32) {
        let word = chunk as usize / u64::BITS as usize;
        let bit = chunk % u64::BITS;
        if let Some(bits) = self.words.get_mut(word)
            && *bits & (1 << bit) != 0
        {
            *bits &= !(1 << bit);
            self.count -= 1;
        }
    }

    fn count(&self) -> usize {
        self.count
    }
}

#[derive(Debug)]
pub struct HeapCage {
    mapping: Arc<CageMapping>,
    committed_chunks: ChunkBitmap,
    reservations: BTreeMap<usize, CageRegionReservation>,
    pages_released_bytes: u64,
}

impl HeapCage {
    /// Reserves a full **32 GiB** virtual heap sandbox cage (`PROT_NONE`, `MAP_NORESERVE`).
    ///
    /// # Errors
    /// Returns [`CageError::OsError`] if the OS refuses the 32 GiB virtual reservation.
    pub fn new() -> Result<Self, CageError> {
        Self::with_size(CAGE_SIZE)
    }

    /// Reserves a virtual heap sandbox cage of `reserved_size` bytes.
    ///
    /// `reserved_size` must be a non-zero multiple of [`CAGE_CHUNK_SIZE`], strictly larger
    /// than [`GUARD_PREFIX_SIZE`], and at most [`CAGE_SIZE`] (32 GiB).
    ///
    /// # Errors
    /// Returns [`CageError::InvalidReservationSize`] or [`CageError::OsError`].
    pub fn with_size(reserved_size: usize) -> Result<Self, CageError> {
        if reserved_size <= GUARD_PREFIX_SIZE
            || reserved_size > CAGE_SIZE
            || !reserved_size.is_multiple_of(CAGE_CHUNK_SIZE)
        {
            return Err(CageError::InvalidReservationSize {
                requested: reserved_size,
                chunk_size: CAGE_CHUNK_SIZE,
                max_size: CAGE_SIZE,
            });
        }

        let mapping = Arc::new(CageMapping::reserve(reserved_size)?);
        let mut reservations = BTreeMap::new();
        reservations.insert(
            0,
            CageRegionReservation {
                end: GUARD_PREFIX_SIZE,
                kind: CageRegionKind::Guard,
            },
        );
        Ok(Self {
            mapping,
            committed_chunks: ChunkBitmap::default(),
            reservations,
            pages_released_bytes: 0,
        })
    }

    /// Clones the shared underlying mapping handle for concurrent SATB marking threads.
    pub(crate) fn shared_mapping(&self) -> Arc<CageMapping> {
        Arc::clone(&self.mapping)
    }

    /// Total reserved virtual address span in bytes (32 GiB by default).
    #[must_use]
    pub fn reserved_size(&self) -> usize {
        self.mapping.reserved_len()
    }

    /// Total bytes currently committed (`PROT_READ | PROT_WRITE`).
    #[must_use]
    pub fn committed_bytes(&self) -> usize {
        self.committed_chunks.count() * CAGE_CHUNK_SIZE
    }

    /// Number of currently committed 32 KiB chunks.
    #[must_use]
    pub fn committed_chunk_count(&self) -> usize {
        self.committed_chunks.count()
    }

    /// Cumulative physical bytes advised back to the OS via `madvise`.
    #[must_use]
    pub const fn pages_released_bytes(&self) -> u64 {
        self.pages_released_bytes
    }

    /// Reports whether `chunk` is committed.
    #[inline]
    fn chunk_is_committed(&self, chunk: u32) -> bool {
        self.committed_chunks.contains(chunk)
    }

    /// Marks `chunk` committed.
    fn commit_chunk(&mut self, chunk: u32) {
        self.committed_chunks.insert(chunk);
    }

    /// Marks `chunk` uncommitted.
    fn decommit_chunk(&mut self, chunk: u32) {
        self.committed_chunks.remove(chunk);
    }

    /// Returns `true` if every 32 KiB chunk overlapping `[offset, offset + len)` is committed.
    #[inline]
    #[must_use]
    pub fn is_range_committed(&self, offset: usize, len: usize) -> bool {
        if offset < GUARD_PREFIX_SIZE {
            return false;
        }
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        if end > self.mapping.reserved_len() {
            return false;
        }
        let first_chunk = offset / CAGE_CHUNK_SIZE;
        if len == 0 {
            return u32::try_from(first_chunk).is_ok_and(|id| self.chunk_is_committed(id));
        }
        let last_chunk = (end - 1) / CAGE_CHUNK_SIZE;
        if first_chunk == last_chunk {
            return u32::try_from(first_chunk).is_ok_and(|id| self.chunk_is_committed(id));
        }
        self.are_chunks_committed(first_chunk..=last_chunk)
    }

    /// [`Self::is_range_committed`] for a range that spans chunks, which few cells do.
    #[cold]
    #[inline(never)]
    fn are_chunks_committed(&self, mut chunks: std::ops::RangeInclusive<usize>) -> bool {
        chunks.all(|chunk| u32::try_from(chunk).is_ok_and(|id| self.chunk_is_committed(id)))
    }

    /// Reserves `[start, start + len)` for exactly one cage-region owner, rejecting all overlap.
    pub(crate) fn reserve_region(
        &mut self,
        start: usize,
        len: usize,
        kind: CageRegionKind,
    ) -> Result<(), CageError> {
        let end = self.validate_reservation_bounds(start, len)?;
        if let Some((existing_start, existing_end, existing_kind)) =
            self.overlapping_reservation(start, end)
        {
            return Err(CageError::RegionOverlap {
                start,
                end,
                existing_start,
                existing_end,
                owner: existing_kind.diagnostic_name(),
            });
        }
        self.reservations
            .insert(start, CageRegionReservation { end, kind });
        Ok(())
    }

    /// Removes an exactly matching reservation. Used only when a failed allocation transaction
    /// rolls back a newly claimed range before any object bytes were published.
    pub(crate) fn release_region_exact(
        &mut self,
        start: usize,
        len: usize,
        kind: CageRegionKind,
    ) -> Result<(), CageError> {
        let end = self.validate_reservation_bounds(start, len)?;
        let matches = self
            .reservations
            .get(&start)
            .is_some_and(|reservation| reservation.end == end && reservation.kind == kind);
        if !matches {
            return Err(CageError::RegionOwnership {
                start,
                len,
                operation: "exact reservation release",
            });
        }
        self.reservations.remove(&start);
        Ok(())
    }

    /// Converts a suffix (or interior suffix-aligned portion) of a free LOS range into a live
    /// large-object reservation, preserving any unused prefix/suffix as explicitly owned free space.
    pub(crate) fn allocate_large_from_free(
        &mut self,
        free_start: usize,
        free_len: usize,
        object_start: usize,
        object_len: usize,
    ) -> Result<(), CageError> {
        let free_end = self.validate_reservation_bounds(free_start, free_len)?;
        let object_end = self.validate_reservation_bounds(object_start, object_len)?;
        let exact_free = self
            .reservations
            .get(&free_start)
            .is_some_and(|reservation| {
                reservation.end == free_end && reservation.kind == CageRegionKind::LargeObjectFree
            });
        if !exact_free || object_start < free_start || object_end > free_end {
            return Err(CageError::RegionOwnership {
                start: object_start,
                len: object_len,
                operation: "large-object free-range allocation",
            });
        }
        self.reservations.remove(&free_start);
        if object_start > free_start {
            self.reservations.insert(
                free_start,
                CageRegionReservation {
                    end: object_start,
                    kind: CageRegionKind::LargeObjectFree,
                },
            );
        }
        if object_end < free_end {
            self.reservations.insert(
                object_end,
                CageRegionReservation {
                    end: free_end,
                    kind: CageRegionKind::LargeObjectFree,
                },
            );
        }
        self.reservations.insert(
            object_start,
            CageRegionReservation {
                end: object_end,
                kind: CageRegionKind::LargeObject,
            },
        );
        Ok(())
    }

    /// Converts an exactly matching live large-object extent into explicitly owned free LOS space,
    /// coalescing adjacent free extents so future sparse/LOS collisions remain impossible.
    pub(crate) fn release_large_live(&mut self, start: usize, len: usize) -> Result<(), CageError> {
        let end = self.validate_reservation_bounds(start, len)?;
        let exact_live = self.reservations.get(&start).is_some_and(|reservation| {
            reservation.end == end && reservation.kind == CageRegionKind::LargeObject
        });
        if !exact_live {
            return Err(CageError::RegionOwnership {
                start,
                len,
                operation: "large-object release",
            });
        }
        self.reservations.remove(&start);
        self.insert_large_free_coalesced(start, end);
        Ok(())
    }

    /// Returns the ownership kind covering `offset`, if that byte is reserved.
    pub(crate) fn region_kind_at(&self, offset: usize) -> Option<CageRegionKind> {
        let (_, reservation) = self.reservations.range(..=offset).next_back()?;
        (offset < reservation.end).then_some(reservation.kind)
    }

    /// Iterates all authoritative reservations in ascending cage-offset order.
    pub(crate) fn reservations_iter(
        &self,
    ) -> impl Iterator<Item = (usize, usize, CageRegionKind)> + '_ {
        self.reservations
            .iter()
            .map(|(&start, reservation)| (start, reservation.end, reservation.kind))
    }

    /// Returns the first reservation overlapping `[start, end)`.
    pub(crate) fn overlapping_reservation(
        &self,
        start: usize,
        end: usize,
    ) -> Option<(usize, usize, CageRegionKind)> {
        if start >= end {
            return None;
        }
        if let Some((&existing_start, reservation)) = self.reservations.range(..end).next_back()
            && existing_start < end
            && reservation.end > start
        {
            return Some((existing_start, reservation.end, reservation.kind));
        }
        self.reservations
            .range(start..end)
            .next()
            .map(|(&existing_start, reservation)| {
                (existing_start, reservation.end, reservation.kind)
            })
    }

    /// Returns true when `[start, start + len)` is contiguously covered by authoritative
    /// reservations. Committing memory without an owning region is a type-system-level bug.
    pub(crate) fn range_is_owned(&self, start: usize, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        let mut cursor = start;
        while cursor < end {
            let Some((_, reservation)) = self.reservations.range(..=cursor).next_back() else {
                return false;
            };
            if reservation.end <= cursor {
                return false;
            }
            cursor = reservation.end;
        }
        true
    }

    fn validate_reservation_bounds(&self, start: usize, len: usize) -> Result<usize, CageError> {
        let end = start.checked_add(len).ok_or(CageError::OutOfBounds {
            offset: start,
            len,
            limit: self.mapping.reserved_len(),
        })?;
        if len == 0 || start < GUARD_PREFIX_SIZE && start != 0 || end > self.mapping.reserved_len()
        {
            return Err(CageError::OutOfBounds {
                offset: start,
                len,
                limit: self.mapping.reserved_len(),
            });
        }
        Ok(end)
    }

    fn insert_large_free_coalesced(&mut self, mut start: usize, mut end: usize) {
        if let Some((&prev_start, prev)) = self.reservations.range(..start).next_back()
            && prev.kind == CageRegionKind::LargeObjectFree
            && prev.end == start
        {
            self.reservations.remove(&prev_start);
            start = prev_start;
        }
        if let Some((next_start, next)) = self
            .reservations
            .range(end..)
            .next()
            .map(|(&next_start, next)| (next_start, *next))
            && next.kind == CageRegionKind::LargeObjectFree
            && next_start == end
        {
            self.reservations.remove(&next_start);
            end = next.end;
        }
        self.reservations.insert(
            start,
            CageRegionReservation {
                end,
                kind: CageRegionKind::LargeObjectFree,
            },
        );
    }

    /// Commits all 32 KiB chunks overlapping `[offset, offset + len)` via `mprotect(PROT_READ | PROT_WRITE)`.
    ///
    /// Supports sparse commits at arbitrary offsets up to 32 GiB (e.g., 8 GiB or 16 GiB) without
    /// touching intermediate virtual pages.
    ///
    /// # Errors
    /// Returns [`CageError::OutOfBounds`] or [`CageError::OsError`].
    pub fn commit_range(&mut self, offset: usize, len: usize) -> Result<(), CageError> {
        let end = offset.checked_add(len).ok_or(CageError::OutOfBounds {
            offset,
            len,
            limit: self.mapping.reserved_len(),
        })?;
        if offset < GUARD_PREFIX_SIZE || end > self.mapping.reserved_len() {
            return Err(CageError::OutOfBounds {
                offset,
                len,
                limit: self.mapping.reserved_len(),
            });
        }
        if len == 0 {
            return Ok(());
        }
        if !self.range_is_owned(offset, len) {
            return Err(CageError::RegionOwnership {
                start: offset,
                len,
                operation: "commit",
            });
        }

        let first_chunk = offset / CAGE_CHUNK_SIZE;
        let last_chunk = (end - 1) / CAGE_CHUNK_SIZE;

        for chunk in first_chunk..=last_chunk {
            let chunk_id = u32::try_from(chunk).map_err(|_| CageError::OutOfBounds {
                offset,
                len,
                limit: self.mapping.reserved_len(),
            })?;
            if self.chunk_is_committed(chunk_id) {
                continue;
            }
            let chunk_offset = chunk * CAGE_CHUNK_SIZE;
            let chunk_ptr = self.mapping.ptr_at(chunk_offset, CAGE_CHUNK_SIZE)?;
            protect_raw(chunk_ptr, CAGE_CHUNK_SIZE, PROT_READ | PROT_WRITE)?;
            self.commit_chunk(chunk_id);
        }
        Ok(())
    }

    /// Returns physical pages for `[offset, offset + len)` back to the OS via `madvise`
    /// and resets protection to `PROT_NONE` so use-after-decommit traps immediately.
    ///
    /// Both `offset` and `len` must be multiples of [`CAGE_CHUNK_SIZE`].
    ///
    /// # Errors
    /// Returns [`CageError::MisalignedOffset`], [`CageError::OutOfBounds`], or [`CageError::OsError`].
    pub fn decommit_range(&mut self, offset: usize, len: usize) -> Result<(), CageError> {
        if !offset.is_multiple_of(CAGE_CHUNK_SIZE) {
            return Err(CageError::MisalignedOffset {
                offset,
                align: CAGE_CHUNK_SIZE,
            });
        }
        if !len.is_multiple_of(CAGE_CHUNK_SIZE) {
            return Err(CageError::MisalignedOffset {
                offset: len,
                align: CAGE_CHUNK_SIZE,
            });
        }
        let end = offset.checked_add(len).ok_or(CageError::OutOfBounds {
            offset,
            len,
            limit: self.mapping.reserved_len(),
        })?;
        if offset < GUARD_PREFIX_SIZE || end > self.mapping.reserved_len() {
            return Err(CageError::OutOfBounds {
                offset,
                len,
                limit: self.mapping.reserved_len(),
            });
        }
        if len == 0 {
            return Ok(());
        }
        if !self.range_is_owned(offset, len) {
            return Err(CageError::RegionOwnership {
                start: offset,
                len,
                operation: "decommit",
            });
        }

        let first_chunk = offset / CAGE_CHUNK_SIZE;
        let last_chunk = (end - 1) / CAGE_CHUNK_SIZE;

        for chunk in first_chunk..=last_chunk {
            let chunk_id = u32::try_from(chunk).map_err(|_| CageError::OutOfBounds {
                offset,
                len,
                limit: self.mapping.reserved_len(),
            })?;
            if !self.chunk_is_committed(chunk_id) {
                continue;
            }
            let chunk_offset = chunk * CAGE_CHUNK_SIZE;
            let chunk_ptr = self.mapping.ptr_at(chunk_offset, CAGE_CHUNK_SIZE)?;
            advise_free_raw(chunk_ptr, CAGE_CHUNK_SIZE)?;
            protect_raw(chunk_ptr, CAGE_CHUNK_SIZE, PROT_NONE)?;
            self.decommit_chunk(chunk_id);
            self.pages_released_bytes = self
                .pages_released_bytes
                .saturating_add(CAGE_CHUNK_SIZE as u64);
        }
        Ok(())
    }

    /// Resolves a [`CompressedPtr`] into a strict-provenance `NonNull<u8>` pointer inside the cage.
    ///
    /// Verifies non-null, cage bounds, and that every overlapping chunk is committed.
    ///
    /// # Errors
    /// Returns [`CageError::NullOffset`], [`CageError::OutOfBounds`], or
    /// [`CageError::UncommittedRange`].
    pub fn resolve_ptr(&self, cptr: CompressedPtr, len: usize) -> Result<NonNull<u8>, CageError> {
        let offset = cptr.offset().ok_or(CageError::NullOffset)?;
        if !self.is_range_committed(offset, len) {
            let end = offset.checked_add(len);
            if offset < GUARD_PREFIX_SIZE || end.is_none_or(|e| e > self.mapping.reserved_len()) {
                return Err(CageError::OutOfBounds {
                    offset,
                    len,
                    limit: self.mapping.reserved_len(),
                });
            }
            return Err(CageError::UncommittedRange { offset, len });
        }
        self.mapping.ptr_at(offset, len)
    }

    /// Initializes a freshly allocated cage slot with `value`.
    pub(crate) fn init_cell<T: 'static>(
        &mut self,
        cptr: CompressedPtr,
        value: T,
    ) -> Result<(), CageError> {
        let offset = cptr.offset().ok_or(CageError::NullOffset)?;
        let align = align_of::<T>();
        if !offset.is_multiple_of(align) {
            return Err(CageError::MisalignedOffset { offset, align });
        }
        let raw = self.resolve_ptr(cptr, size_of::<T>())?;
        let typed = raw.cast::<T>().as_ptr();
        // SAFETY: `typed` points to committed, properly aligned, uninitialized storage exclusively
        // allocated by the collector for `T` inside the reserved cage.
        #[allow(unsafe_code)]
        unsafe {
            ptr::write(typed, value);
        }
        Ok(())
    }

    /// Returns a shared reference to a Trusted-Space-verified live cell.
    #[inline]
    pub(crate) fn cell_ref<T: 'static>(&self, cell: &VerifiedCell<T>) -> Result<&T, CageError> {
        let offset = cell.ptr().offset().ok_or(CageError::NullOffset)?;
        if !self.is_range_committed(offset, size_of::<T>()) {
            return Err(CageError::UncommittedRange {
                offset,
                len: size_of::<T>(),
            });
        }
        self.mapping.cell_ref_verified(cell)
    }

    /// Returns an exclusive mutable reference to a Trusted-Space-verified live cell.
    pub(crate) fn cell_mut<T: 'static>(
        &mut self,
        cell: &VerifiedCell<T>,
    ) -> Result<&mut T, CageError> {
        let offset = cell.ptr().offset().ok_or(CageError::NullOffset)?;
        let align = align_of::<T>();
        if !offset.is_multiple_of(align) {
            return Err(CageError::MisalignedOffset { offset, align });
        }
        let raw = self.resolve_ptr(cell.ptr(), size_of::<T>())?;
        let mut typed = raw.cast::<T>();
        // SAFETY: `cell` was verified live with matching `TypeId`/`size`/`align` by Trusted Space,
        // and `typed` is in-bounds, committed, and properly aligned for `T`. `&mut self` alone does
        // not quiesce the independent marker mapping; every caller is required to establish that no
        // concurrent trace/shared reference to this cell exists before requesting `&mut T`.
        #[allow(unsafe_code)]
        let reference = unsafe { typed.as_mut() };
        Ok(reference)
    }

    /// Runs `Drop::drop` in place for a swept cell before its cage memory is recycled.
    pub(crate) fn drop_cell<T: 'static>(
        &mut self,
        cell: &VerifiedCell<T>,
    ) -> Result<(), CageError> {
        let offset = cell.ptr().offset().ok_or(CageError::NullOffset)?;
        let align = align_of::<T>();
        if !offset.is_multiple_of(align) {
            return Err(CageError::MisalignedOffset { offset, align });
        }
        let raw = self.resolve_ptr(cell.ptr(), size_of::<T>())?;
        let typed = raw.cast::<T>().as_ptr();
        // SAFETY: `cell` was verified live of concrete type `T`. The caller must run at a quiescent
        // sweep/teardown point with no shared or mutable references, and Trusted Space must already
        // have retired the cell record so this `drop_in_place` path executes exactly once.
        #[allow(unsafe_code)]
        unsafe {
            ptr::drop_in_place(typed);
        }
        Ok(())
    }

    /// Moves raw object bytes between two non-overlapping committed cage slots during copying GC.
    pub(crate) fn relocate_bytes(
        &mut self,
        src_cptr: CompressedPtr,
        dst_cptr: CompressedPtr,
        len: usize,
    ) -> Result<(), CageError> {
        if len == 0 {
            return Ok(());
        }
        let src_off = src_cptr.offset().ok_or(CageError::NullOffset)?;
        let dst_off = dst_cptr.offset().ok_or(CageError::NullOffset)?;
        let src_end = src_off.checked_add(len).ok_or(CageError::OutOfBounds {
            offset: src_off,
            len,
            limit: self.mapping.reserved_len(),
        })?;
        let dst_end = dst_off.checked_add(len).ok_or(CageError::OutOfBounds {
            offset: dst_off,
            len,
            limit: self.mapping.reserved_len(),
        })?;
        // Ensure strictly non-overlapping ranges before bitwise move.
        if src_off < dst_end && dst_off < src_end {
            return Err(CageError::OutOfBounds {
                offset: dst_off,
                len,
                limit: src_off,
            });
        }
        let src = self.resolve_ptr(src_cptr, len)?;
        let dst = self.resolve_ptr(dst_cptr, len)?;
        // SAFETY: Both `src` and `dst` are validated in-bounds, committed, and strictly
        // non-overlapping for `len` bytes. Callers perform relocation only at quiescent collector
        // safepoints, so no racing mutator/marker object access can coexist with the copy.
        #[allow(unsafe_code)]
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), dst.as_ptr(), len);
        }
        Ok(())
    }
}

fn protect_raw(ptr: NonNull<u8>, len: usize, prot: i32) -> Result<(), CageError> {
    let addr = ptr.cast::<c_void>().as_ptr();
    // SAFETY: `ptr` is chunk-aligned (a multiple of the OS page size) and `[ptr, ptr + len)` lies
    // strictly inside the active `mmap` reservation owned by `HeapCage`.
    #[allow(unsafe_code)]
    let rc = unsafe { mprotect(addr, len, prot) };
    if rc != 0 {
        return Err(CageError::OsError {
            op: "mprotect",
            source: io::Error::last_os_error(),
        });
    }
    Ok(())
}

fn advise_free_raw(ptr: NonNull<u8>, len: usize) -> Result<(), CageError> {
    let addr = ptr.cast::<c_void>().as_ptr();
    // SAFETY: `ptr` is chunk-aligned (page-aligned) and `[ptr, ptr + len)` lies strictly inside
    // our private anonymous `mmap` reservation with no live Rust references pointing into it.
    #[allow(unsafe_code)]
    let rc = unsafe { madvise(addr, len, MADV_RELEASE) };
    if rc != 0 {
        return Err(CageError::OsError {
            op: "madvise",
            source: io::Error::last_os_error(),
        });
    }
    Ok(())
}

/// Rounds `value` up to the next multiple of power-of-two `align`.
#[must_use]
pub(crate) const fn align_up(value: usize, align: usize) -> Option<usize> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    match value.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}
