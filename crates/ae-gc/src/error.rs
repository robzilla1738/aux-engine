//! Error types across `ae-gc` subsystems.

use std::fmt;
use std::io;

use crate::cage::CompressedPtr;
use crate::external_table::ExternalTypeTag;

/// Errors produced by the 32 GiB virtual heap sandbox cage and [`CompressedPtr`] encoding.
#[derive(Debug)]
pub enum CageError {
    /// Requested reservation size is zero, unaligned to chunk granularity, or exceeds 32 GiB.
    InvalidReservationSize {
        /// Requested byte size.
        requested: usize,
        /// Required chunk alignment.
        chunk_size: usize,
        /// Maximum permitted cage byte size.
        max_size: usize,
    },
    /// Attempted to encode offset `0`, which is permanently reserved for [`CompressedPtr::NULL`].
    NullOffset,
    /// Offset is not 8-byte aligned as required by shift-by-3 pointer compression.
    MisalignedOffset {
        /// Byte offset inside the cage.
        offset: usize,
        /// Required alignment in bytes.
        align: usize,
    },
    /// Byte offset or `[offset, offset + len)` range falls outside the reserved cage or guard page.
    OutOfBounds {
        /// Byte offset inside the cage.
        offset: usize,
        /// Requested access length in bytes.
        len: usize,
        /// Cage boundary limit in bytes.
        limit: usize,
    },
    /// Target cage range is not currently committed (`PROT_READ | PROT_WRITE`).
    UncommittedRange {
        /// Byte offset inside the cage.
        offset: usize,
        /// Access length in bytes.
        len: usize,
    },
    /// Operating system virtual memory syscall (`mmap`, `mprotect`, `madvise`) failed.
    OsError {
        /// Syscall name.
        op: &'static str,
        /// Underlying OS error.
        source: io::Error,
    },
    /// Requested reservation overlaps a range already owned by another cage region.
    RegionOverlap {
        /// Requested range start.
        start: usize,
        /// Requested range end (exclusive).
        end: usize,
        /// Existing overlapping range start.
        existing_start: usize,
        /// Existing overlapping range end (exclusive).
        existing_end: usize,
        /// Existing region owner diagnostic.
        owner: &'static str,
    },
    /// Requested range is not covered by the authoritative cage-region ownership map or
    /// has the wrong ownership state for the requested operation.
    RegionOwnership {
        /// Range start.
        start: usize,
        /// Range length in bytes.
        len: usize,
        /// Operation being validated.
        operation: &'static str,
    },
}

impl fmt::Display for CageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReservationSize {
                requested,
                chunk_size,
                max_size,
            } => write!(
                f,
                "invalid cage reservation size {requested} (must be multiple of {chunk_size}, <= {max_size})"
            ),
            Self::NullOffset => f.write_str("offset 0 is reserved for CompressedPtr::NULL"),
            Self::MisalignedOffset { offset, align } => {
                write!(f, "cage offset {offset:#x} is not aligned to {align} bytes")
            }
            Self::OutOfBounds { offset, len, limit } => write!(
                f,
                "cage access [{offset:#x}, {offset:#x}+{len}) out of bounds (limit {limit:#x})"
            ),
            Self::UncommittedRange { offset, len } => {
                write!(
                    f,
                    "cage range [{offset:#x}, {offset:#x}+{len}) is not committed"
                )
            }
            Self::OsError { op, source } => write!(f, "virtual memory {op} failed: {source}"),
            Self::RegionOverlap {
                start,
                end,
                existing_start,
                existing_end,
                owner,
            } => write!(
                f,
                "cage region [{start:#x}, {end:#x}) overlaps {owner} reservation [{existing_start:#x}, {existing_end:#x})"
            ),
            Self::RegionOwnership {
                start,
                len,
                operation,
            } => write!(
                f,
                "cage region [{start:#x}, {start:#x}+{len}) is not authoritatively owned for {operation}"
            ),
        }
    }
}

impl std::error::Error for CageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::OsError { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Errors produced by the out-of-cage type-tagged External Pointer Table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalPointerError {
    /// Handle is null, out of bounds, already freed, or has a stale generation counter.
    InvalidHandle,
    /// Handle exists and is live, but its [`ExternalTypeTag`] does not match the caller's expected tag.
    TypeMismatch {
        /// Tag requested by the caller.
        expected: ExternalTypeTag,
        /// Tag recorded in the Trusted Space table slot.
        actual: ExternalTypeTag,
    },
    /// Rust concrete `TypeId` stored in the slot does not match the requested `T`.
    RustTypeMismatch,
    /// Table reached its maximum slot capacity.
    TableExhausted,
}

impl fmt::Display for ExternalPointerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHandle => f.write_str("invalid, freed, or stale external pointer handle"),
            Self::TypeMismatch { expected, actual } => write!(
                f,
                "external pointer type tag mismatch: expected {expected:?}, got {actual:?}"
            ),
            Self::RustTypeMismatch => f.write_str("external pointer Rust type mismatch"),
            Self::TableExhausted => f.write_str("external pointer table exhausted"),
        }
    }
}

impl std::error::Error for ExternalPointerError {}

/// Errors produced by cold heap snapshot serialization and restoration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// Snapshot header magic bytes do not match `"AEGCSNAP"`.
    InvalidMagic,
    /// Snapshot binary format version is unsupported.
    UnsupportedVersion(u32),
    /// Snapshot payload was truncated or contained out-of-range lengths.
    Truncated,
    /// Integrity checksum mismatch indicating corruption or tampering.
    ChecksumMismatch {
        /// Checksum recorded in the snapshot header.
        expected: [u8; 32],
        /// Checksum recomputed over the snapshot body.
        actual: [u8; 32],
    },
    /// Referenced type descriptor was not registered in the restoration registry.
    UnknownType(String),
    /// Type size or alignment in the snapshot does not match the registered Rust type.
    LayoutMismatch {
        /// Registered type name.
        type_name: String,
        /// Expected byte size.
        expected_size: usize,
        /// Size stored in snapshot.
        actual_size: usize,
    },
    /// Failed to serialize or deserialize a cell's payload bytes.
    CodecError(String),
    /// Underlying cage or heap error during restore.
    HeapError(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid heap snapshot magic header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported heap snapshot version {v}"),
            Self::Truncated => f.write_str("truncated or malformed heap snapshot"),
            Self::ChecksumMismatch { .. } => {
                f.write_str("heap snapshot integrity checksum mismatch")
            }
            Self::UnknownType(name) => write!(f, "unregistered snapshot type '{name}'"),
            Self::LayoutMismatch {
                type_name,
                expected_size,
                actual_size,
            } => write!(
                f,
                "snapshot layout mismatch for '{type_name}': expected {expected_size} bytes, got {actual_size}"
            ),
            Self::CodecError(msg) => write!(f, "snapshot codec error: {msg}"),
            Self::HeapError(msg) => write!(f, "snapshot restore error: {msg}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// Runtime heap invariant violation detected by [`crate::GcHeap::audit_invariants`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantViolation {
    /// Human-readable description of the violated invariant.
    pub message: String,
}

impl InvariantViolation {
    /// Creates a new invariant violation diagnostic.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for InvariantViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GC heap invariant violation: {}", self.message)
    }
}

impl std::error::Error for InvariantViolation {}

/// Unified error type for [`crate::GcHeap`] and [`crate::GcScope`] operations.
#[derive(Debug)]
pub enum GcError {
    /// Underlying virtual cage allocation, commit, or bounds error.
    Cage(CageError),
    /// Out-of-cage external pointer table error.
    External(ExternalPointerError),
    /// Requested type alignment exceeds the cage's supported maximum alignment (4096 bytes).
    UnsupportedAlignment {
        /// Requested type alignment.
        align: usize,
        /// Maximum supported alignment.
        max_align: usize,
    },
    /// Heap exhausted available blocks within the configured cage reservation.
    OutOfMemory {
        /// Requested allocation size in bytes.
        requested_bytes: usize,
    },
    /// Pointer is null, freed, pending sweep death, or does not address a live object in Trusted Space.
    InvalidPointer(CompressedPtr),
    /// Attempted to publish a second live cell at an already-owned compressed object address.
    DuplicateCell(CompressedPtr),
    /// Live object at `ptr` has a different Rust type than requested.
    TypeMismatch {
        /// Pointer whose Trusted Space descriptor did not match.
        ptr: CompressedPtr,
        /// Expected Rust type name.
        expected: &'static str,
        /// Actual Rust type name recorded in Trusted Space.
        actual: &'static str,
    },
    /// Attempted to unroot a [`crate::Root`] belonging to a different [`crate::GcHeap`].
    ForeignRoot,
    /// Attempted to access an object with a stale or unregistered root slot.
    InvalidRoot,
    /// Internal synchronization lock was poisoned.
    LockPoisoned,
    /// Concurrent marker thread could not be spawned.
    WorkerSpawn(io::Error),
    /// Allocation exceeded the maximum supported object size.
    ObjectTooLarge {
        /// Requested byte size.
        size: usize,
    },
    /// Heap region sizing or collector phase configuration is internally inconsistent.
    InvalidConfiguration(&'static str),
    /// Remembered-set verification found an old-space cell that points into the nursery but was
    /// never recorded, so a scavenge would have freed a reachable object. Nothing was moved.
    MissedWriteBarrier(CompressedPtr),
}

impl fmt::Display for GcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cage(err) => write!(f, "cage error: {err}"),
            Self::External(err) => write!(f, "external pointer error: {err}"),
            Self::UnsupportedAlignment { align, max_align } => {
                write!(f, "unsupported object alignment {align} (max {max_align})")
            }
            Self::OutOfMemory { requested_bytes } => {
                write!(
                    f,
                    "GC heap out of memory requesting {requested_bytes} bytes"
                )
            }
            Self::InvalidPointer(ptr) => {
                write!(f, "invalid, freed, or pending-sweep GC pointer {ptr:?}")
            }
            Self::DuplicateCell(ptr) => {
                write!(f, "duplicate live GC cell insertion at {ptr:?}")
            }
            Self::TypeMismatch {
                ptr,
                expected,
                actual,
            } => write!(
                f,
                "GC type mismatch at {ptr:?}: expected {expected}, found {actual}"
            ),
            Self::ForeignRoot => f.write_str("root handle belongs to a different GcHeap"),
            Self::InvalidRoot => f.write_str("root handle is no longer registered"),
            Self::LockPoisoned => f.write_str("GC internal synchronization lock poisoned"),
            Self::WorkerSpawn(err) => write!(f, "GC marker thread spawn failed: {err}"),
            Self::ObjectTooLarge { size } => {
                write!(f, "GC allocation size {size} exceeds supported bounds")
            }
            Self::InvalidConfiguration(msg) => write!(f, "invalid GC heap configuration: {msg}"),
            Self::MissedWriteBarrier(ptr) => write!(
                f,
                "old-space cell {ptr:?} points into the nursery but is missing from the remembered set"
            ),
        }
    }
}

impl std::error::Error for GcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cage(err) => Some(err),
            Self::External(err) => Some(err),
            _ => None,
        }
    }
}

impl From<CageError> for GcError {
    fn from(err: CageError) -> Self {
        Self::Cage(err)
    }
}

impl From<ExternalPointerError> for GcError {
    fn from(err: ExternalPointerError) -> Self {
        Self::External(err)
    }
}
