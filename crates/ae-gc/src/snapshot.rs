//! Cold heap snapshots with SHA-256 integrity verification and offset-preserving instant restore.
//!
//! Spec: SPEC.md §9 (Cold Snapshots), §14 (< 2 ms Realm startup from `CoW` snapshot),
//! §22 (< 10 ms `CoW` `fork_ephemeral`).
//!
//! Captures live cage objects at their exact [`CompressedPtr`] offsets, Trusted Space type
//! descriptors, inline DOM [`NodeSlot`] metadata, and named roots into a checksummed binary
//! blob. Restoring commits the exact saved cage offsets so all in-heap compressed pointers
//! remain valid immediately with zero pointer fixups.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;

use ae_base::NodeSlot;

use crate::cage::{CompressedPtr, HeapCage, VerifiedCell};
use crate::error::SnapshotError;
use crate::rooting::{GcField, Trace};
use crate::trusted_space::{TrustedSpace, TypeDescriptorId};

const SNAPSHOT_MAGIC: [u8; 8] = *b"AEGCSNAP";
const SNAPSHOT_VERSION: u32 = 3;

/// Unforgeable decode-time edge constructor available only while restoring a snapshot cell.
///
/// Codecs use this type to reconstruct direct [`GcField<T>`] edges from the snapshot's stable
/// compressed-offset edge encoding. It cannot be constructed outside snapshot restore, so ordinary
/// mutator code cannot mint an edge from a guessed compressed integer. Restored object graphs are
/// additionally validated for closure over live snapshot cells before the heap is returned.
#[derive(Debug)]
pub struct SnapshotEdgeBuilder {
    _private: (),
}

impl SnapshotEdgeBuilder {
    pub(crate) const fn new() -> Self {
        Self { _private: () }
    }

    /// Reconstructs a direct typed GC field edge for this snapshot object.
    #[must_use]
    pub fn field<T: ?Sized>(&self, ptr: CompressedPtr) -> GcField<T> {
        GcField::from_snapshot_compressed(ptr)
    }

    /// Reconstructs a direct optional typed GC field edge.
    #[must_use]
    pub fn field_option<T: ?Sized>(&self, ptr: CompressedPtr) -> GcField<T> {
        self.field(ptr)
    }
}

/// Explicit portable serialization contract for snapshot-capable GC objects.
///
/// Raw `repr(Rust)` object bytes are never snapshot payloads. Implementations encode only stable,
/// self-contained logical fields and decode them into freshly owned Rust values. `GcField` payloads
/// may be represented as their exact compressed offsets because restoration preserves the object
/// graph's cage offsets.
pub trait SnapshotCodec: Trace + Sized {
    /// Encodes this object's stable logical payload.
    ///
    /// # Errors
    /// Returns [`SnapshotError::CodecError`] when the object cannot be represented in the format.
    fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError>;

    /// Decodes a fresh, independently owned object from stable logical payload bytes.
    ///
    /// # Errors
    /// Returns [`SnapshotError::CodecError`] for malformed bytes, invalid lengths, or invalid values.
    fn decode_snapshot(bytes: &[u8]) -> Result<Self, SnapshotError>;

    /// Decodes with access to the unforgeable snapshot edge builder.
    ///
    /// Implementations containing direct `GcField` edges should override this method. The default
    /// preserves compatibility for leaf/self-contained codecs.
    ///
    /// # Errors
    /// Same contract as [`SnapshotCodec::decode_snapshot`].
    fn decode_snapshot_with_edges(
        bytes: &[u8],
        _edges: &SnapshotEdgeBuilder,
    ) -> Result<Self, SnapshotError> {
        Self::decode_snapshot(bytes)
    }
}

pub(crate) type SnapshotEncodeFn = fn(&HeapCage, CompressedPtr) -> Result<Vec<u8>, SnapshotError>;
pub(crate) type SnapshotInitFn =
    fn(&mut HeapCage, CompressedPtr, &[u8]) -> Result<(), SnapshotError>;

fn encode_trampoline<T: SnapshotCodec>(
    cage: &HeapCage,
    ptr: CompressedPtr,
) -> Result<Vec<u8>, SnapshotError> {
    let verified = VerifiedCell::<T>::new_verified(ptr);
    let object = cage
        .cell_ref(&verified)
        .map_err(|err| SnapshotError::HeapError(err.to_string()))?;
    object.encode_snapshot()
}

fn decode_init_trampoline<T: SnapshotCodec>(
    cage: &mut HeapCage,
    ptr: CompressedPtr,
    bytes: &[u8],
) -> Result<(), SnapshotError> {
    let edges = SnapshotEdgeBuilder::new();
    let value = T::decode_snapshot_with_edges(bytes, &edges)?;
    cage.init_cell(ptr, value)
        .map_err(|err| SnapshotError::HeapError(err.to_string()))
}

/// Collector region metadata required to reconstruct an object at its exact compressed offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotRegion {
    /// Nursery object with its generational survival age.
    Nursery {
        /// Number of minor scavenges survived before snapshot capture.
        age: u8,
    },
    /// Immix old-space object and its exact line span.
    Immix {
        /// Starting 128-byte line within the containing 32 KiB block.
        start_line: u16,
        /// Number of occupied 128-byte lines.
        line_count: u16,
    },
    /// Chunk-aligned large object allocation.
    LargeObject {
        /// Committed byte length of the large-object reservation.
        committed_len: u64,
    },
}

/// Type descriptor record persisted inside a [`HeapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTypeEntry {
    /// Snapshot-local descriptor index.
    pub id: u32,
    /// Stable codec / type identifier string.
    pub name: String,
    /// Byte size of the Rust type.
    pub size: usize,
    /// Byte alignment of the Rust type.
    pub align: usize,
}

/// Live cell payload persisted inside a [`HeapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCell {
    /// Exact shift-by-3 compressed pointer inside the cage.
    pub ptr: CompressedPtr,
    /// Index into [`HeapSnapshot::types`].
    pub type_id: u32,
    /// Collector region and generational/line metadata at capture time.
    pub region: SnapshotRegion,
    /// Optional inline DOM [`NodeSlot`] attached to this cell.
    pub dom_slot: Option<NodeSlot>,
    /// Raw object bytes (verbatim in-cage representation for offset-preserving restore).
    pub bytes: Vec<u8>,
}

/// Named persistent root exported in a [`HeapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRootEntry {
    /// Logical root name (e.g., `"globalThis"`, `"ObjectPrototype"`, `"document"`).
    pub name: String,
    /// Target [`CompressedPtr`] inside the cage.
    pub ptr: CompressedPtr,
    /// Snapshot type index of the root target.
    pub type_id: u32,
}

/// Serializable cold heap snapshot verified by a SHA-256 digest over its binary body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeapSnapshot {
    /// Format version (`3`). Version 3 images may end after the named roots.
    /// Images written by this revision append the ephemeron table there.
    pub version: u32,
    /// Reserved virtual cage size in bytes.
    pub cage_size: u64,
    /// Byte capacity of each nursery semi-space.
    pub nursery_semi_space_bytes: u64,
    /// Generational tenuring threshold in minor scavenges.
    pub tenure_age: u32,
    /// Type descriptor table captured from Trusted Space.
    pub types: Vec<SnapshotTypeEntry>,
    /// Live heap cells captured at their exact compressed offsets.
    pub cells: Vec<SnapshotCell>,
    /// Named roots to re-register upon restoration.
    pub roots: Vec<SnapshotRootEntry>,
    /// Next [`crate::EphemeronMapId`] raw value. `1` when the image has no ephemeron tail.
    pub ephemeron_next_id: u64,
    /// Ephemeron `(map, key, value)` entries. Offsets match the restored cells.
    pub ephemerons: Vec<SnapshotEphemeron>,
    /// SHA-256 integrity digest covering the serialized snapshot body.
    pub sha256: [u8; 32],
}

/// One ephemeron entry inside a [`HeapSnapshot`].
///
/// Spec: SPEC.md §9 (ephemeron fixpoint) and ECMA-262 §24.3 (`WeakMap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotEphemeron {
    /// [`crate::EphemeronMapId`] raw value.
    pub map_id: u64,
    /// Key cell at its snapshot compressed offset.
    pub key: CompressedPtr,
    /// Value cell at its snapshot compressed offset.
    pub value: CompressedPtr,
}

impl HeapSnapshot {
    /// Serializes this snapshot into a self-verifying binary representation.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let body = self.encode_body();
        let digest = sha256(&body);
        let mut out = Vec::with_capacity(8 + 4 + 32 + 8 + body.len());
        out.extend_from_slice(&SNAPSHOT_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&digest);
        let body_len = body.len() as u64;
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Parses and verifies a binary snapshot blob, rejecting malformed or tampered data.
    ///
    /// # Errors
    /// Returns [`SnapshotError`] if magic, version, bounds, or SHA-256 digest fail verification.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SnapshotError> {
        let header_len = 8 + 4 + 32 + 8;
        if bytes.len() < header_len {
            return Err(SnapshotError::Truncated);
        }
        if bytes[0..8] != SNAPSHOT_MAGIC {
            return Err(SnapshotError::InvalidMagic);
        }
        let version = read_u32(bytes, 8)?;
        if version != SNAPSHOT_VERSION {
            return Err(SnapshotError::UnsupportedVersion(version));
        }
        let mut expected = [0u8; 32];
        expected.copy_from_slice(&bytes[12..44]);
        let body_len_u64 = read_u64_at(bytes, 44)?;
        let body_len = usize::try_from(body_len_u64).map_err(|_| SnapshotError::Truncated)?;
        let body_end = header_len
            .checked_add(body_len)
            .ok_or(SnapshotError::Truncated)?;
        let body = bytes
            .get(header_len..body_end)
            .ok_or(SnapshotError::Truncated)?;
        if body_end != bytes.len() {
            return Err(SnapshotError::Truncated);
        }

        let actual = sha256(body);
        if actual != expected {
            return Err(SnapshotError::ChecksumMismatch { expected, actual });
        }

        let mut cursor = 0usize;
        let cage_size = read_u64(body, &mut cursor)?;
        let nursery_semi_space_bytes = read_u64(body, &mut cursor)?;
        let tenure_age = read_u32_cursor(body, &mut cursor)?;

        let type_count = read_len(body, &mut cursor)?;
        let mut types = Vec::with_capacity(type_count.min(4096));
        for _ in 0..type_count {
            let id = read_u32_cursor(body, &mut cursor)?;
            let name = read_string(body, &mut cursor)?;
            let size = read_len(body, &mut cursor)?;
            let align = read_len(body, &mut cursor)?;
            types.push(SnapshotTypeEntry {
                id,
                name,
                size,
                align,
            });
        }

        let cell_count = read_len(body, &mut cursor)?;
        let mut cells = Vec::with_capacity(cell_count.min(65_536));
        for _ in 0..cell_count {
            let raw_ptr = read_u32_cursor(body, &mut cursor)?;
            let type_id = read_u32_cursor(body, &mut cursor)?;
            let region = read_region(body, &mut cursor)?;
            let has_slot = read_u8(body, &mut cursor)?;
            let dom_slot = if has_slot == 1 {
                let slot_idx = read_u32_cursor(body, &mut cursor)?;
                let slot_gen = read_u32_cursor(body, &mut cursor)?;
                Some(NodeSlot::new(slot_idx, slot_gen))
            } else if has_slot == 0 {
                None
            } else {
                return Err(SnapshotError::Truncated);
            };
            let payload_len = read_len(body, &mut cursor)?;
            let payload = read_slice(body, &mut cursor, payload_len)?.to_vec();
            cells.push(SnapshotCell {
                ptr: CompressedPtr::from_raw(raw_ptr),
                type_id,
                region,
                dom_slot,
                bytes: payload,
            });
        }

        let root_count = read_len(body, &mut cursor)?;
        let mut roots = Vec::with_capacity(root_count.min(4096));
        for _ in 0..root_count {
            let name = read_string(body, &mut cursor)?;
            let raw_ptr = read_u32_cursor(body, &mut cursor)?;
            let type_id = read_u32_cursor(body, &mut cursor)?;
            roots.push(SnapshotRootEntry {
                name,
                ptr: CompressedPtr::from_raw(raw_ptr),
                type_id,
            });
        }

        let (ephemeron_next_id, ephemerons) = read_ephemeron_tail(body, &mut cursor)?;

        Ok(Self {
            version,
            cage_size,
            nursery_semi_space_bytes,
            tenure_age,
            types,
            cells,
            roots,
            ephemeron_next_id,
            ephemerons,
            sha256: actual,
        })
    }

    pub(crate) fn encode_body(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.cage_size.to_le_bytes());
        body.extend_from_slice(&self.nursery_semi_space_bytes.to_le_bytes());
        body.extend_from_slice(&self.tenure_age.to_le_bytes());

        write_len(&mut body, self.types.len());
        for ty in &self.types {
            body.extend_from_slice(&ty.id.to_le_bytes());
            write_string(&mut body, &ty.name);
            write_len(&mut body, ty.size);
            write_len(&mut body, ty.align);
        }

        write_len(&mut body, self.cells.len());
        for cell in &self.cells {
            body.extend_from_slice(&cell.ptr.raw().to_le_bytes());
            body.extend_from_slice(&cell.type_id.to_le_bytes());
            write_region(&mut body, cell.region);
            if let Some(slot) = cell.dom_slot {
                body.push(1);
                body.extend_from_slice(&slot.raw_index().to_le_bytes());
                body.extend_from_slice(&slot.generation().to_le_bytes());
            } else {
                body.push(0);
            }
            write_len(&mut body, cell.bytes.len());
            body.extend_from_slice(&cell.bytes);
        }

        write_len(&mut body, self.roots.len());
        for root in &self.roots {
            write_string(&mut body, &root.name);
            body.extend_from_slice(&root.ptr.raw().to_le_bytes());
            body.extend_from_slice(&root.type_id.to_le_bytes());
        }

        body.extend_from_slice(&self.ephemeron_next_id.to_le_bytes());
        write_len(&mut body, self.ephemerons.len());
        for entry in &self.ephemerons {
            body.extend_from_slice(&entry.map_id.to_le_bytes());
            body.extend_from_slice(&entry.key.raw().to_le_bytes());
            body.extend_from_slice(&entry.value.raw().to_le_bytes());
        }

        body
    }

    pub(crate) fn compute_digest(&self) -> [u8; 32] {
        sha256(&self.encode_body())
    }
}

type RegisterFn = fn(&mut TrustedSpace) -> Result<TypeDescriptorId, crate::error::GcError>;

/// Registered snapshot type mapping Rust types to snapshot descriptors for instant restore.
pub struct SnapshotTypeRegistry {
    by_name: HashMap<String, RegisteredSnapshotType>,
    by_type_id: HashMap<TypeId, String>,
}

struct RegisteredSnapshotType {
    type_id: TypeId,
    size: usize,
    align: usize,
    register_fn: RegisterFn,
    encode_fn: SnapshotEncodeFn,
    init_fn: SnapshotInitFn,
}

impl fmt::Debug for SnapshotTypeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotTypeRegistry")
            .field("registered_types", &self.by_name.len())
            .finish_non_exhaustive()
    }
}

impl Default for SnapshotTypeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotTypeRegistry {
    /// Creates an empty snapshot type registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            by_name: HashMap::new(),
            by_type_id: HashMap::new(),
        }
    }

    /// Registers a `Trace + Sync` plain-data GC cell type for snapshot serialization & restore.
    ///
    /// Note: Snapshotted types must be self-contained inside the 32 GiB cage (only POD fields,
    /// `GcField`, `NodeSlot`, `ExternalHandle`, etc. — no heap-owned Rust `String`/`Vec` pointers
    /// into process memory).
    pub fn register_sync<T: SnapshotCodec + Sync + Send + 'static>(
        &mut self,
        stable_name: impl Into<String>,
    ) {
        let name = stable_name.into();
        let tid = TypeId::of::<T>();
        self.by_type_id.insert(tid, name.clone());
        self.by_name.insert(
            name,
            RegisteredSnapshotType {
                type_id: tid,
                size: size_of::<T>(),
                align: align_of::<T>(),
                register_fn: |trusted| trusted.register_sync_type::<T>(),
                encode_fn: encode_trampoline::<T>,
                init_fn: decode_init_trampoline::<T>,
            },
        );
    }

    /// Registers a thread-local (`!Sync`) self-contained GC cell type for snapshot restore.
    pub fn register_local<T: SnapshotCodec + Send + 'static>(
        &mut self,
        stable_name: impl Into<String>,
    ) {
        let name = stable_name.into();
        let tid = TypeId::of::<T>();
        self.by_type_id.insert(tid, name.clone());
        self.by_name.insert(
            name,
            RegisteredSnapshotType {
                type_id: tid,
                size: size_of::<T>(),
                align: align_of::<T>(),
                register_fn: |trusted| trusted.register_local_type::<T>(),
                encode_fn: encode_trampoline::<T>,
                init_fn: decode_init_trampoline::<T>,
            },
        );
    }

    pub(crate) fn name_for_type_id(&self, tid: TypeId) -> Option<&str> {
        self.by_type_id.get(&tid).map(String::as_str)
    }

    pub(crate) fn resolve_and_register(
        &self,
        entry: &SnapshotTypeEntry,
        trusted: &mut TrustedSpace,
    ) -> Result<(TypeDescriptorId, TypeId, SnapshotInitFn), SnapshotError> {
        let reg = self
            .by_name
            .get(&entry.name)
            .ok_or_else(|| SnapshotError::UnknownType(entry.name.clone()))?;
        if reg.size != entry.size || reg.align != entry.align {
            return Err(SnapshotError::LayoutMismatch {
                type_name: entry.name.clone(),
                expected_size: reg.size,
                actual_size: entry.size,
            });
        }
        let desc_id =
            (reg.register_fn)(trusted).map_err(|err| SnapshotError::HeapError(err.to_string()))?;
        Ok((desc_id, reg.type_id, reg.init_fn))
    }
}

impl SnapshotTypeRegistry {
    pub(crate) fn encode_cell(
        &self,
        type_id: TypeId,
        cage: &HeapCage,
        ptr: CompressedPtr,
    ) -> Result<Vec<u8>, SnapshotError> {
        let name = self
            .by_type_id
            .get(&type_id)
            .ok_or(SnapshotError::UnknownType(
                "unregistered snapshot type".to_owned(),
            ))?;
        let reg = self
            .by_name
            .get(name)
            .ok_or(SnapshotError::UnknownType(name.clone()))?;
        (reg.encode_fn)(cage, ptr)
    }
}

/// Named roots recovered after restoring a [`HeapSnapshot`] into a fresh [`crate::GcHeap`].
#[derive(Debug, Default)]
pub struct RestoredRoots {
    entries: HashMap<String, (CompressedPtr, TypeId)>,
}

impl RestoredRoots {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub(crate) fn insert_unique(
        &mut self,
        name: String,
        ptr: CompressedPtr,
        type_id: TypeId,
    ) -> Result<(), SnapshotError> {
        if self.entries.insert(name, (ptr, type_id)).is_some() {
            return Err(SnapshotError::HeapError(
                "duplicate restored root name".to_owned(),
            ));
        }
        Ok(())
    }

    /// Looks up the restored [`CompressedPtr`] of a named root if its concrete type matches `T`.
    #[must_use]
    pub fn get_compressed<T: 'static>(&self, name: &str) -> Option<CompressedPtr> {
        let &(ptr, tid) = self.entries.get(name)?;
        if tid == TypeId::of::<T>() {
            Some(ptr)
        } else {
            None
        }
    }

    /// Total number of named roots restored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no named roots were restored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn write_region(out: &mut Vec<u8>, region: SnapshotRegion) {
    match region {
        SnapshotRegion::Nursery { age } => {
            out.push(1);
            out.push(age);
        }
        SnapshotRegion::Immix {
            start_line,
            line_count,
        } => {
            out.push(2);
            out.extend_from_slice(&u32::from(start_line).to_le_bytes());
            out.extend_from_slice(&u32::from(line_count).to_le_bytes());
        }
        SnapshotRegion::LargeObject { committed_len } => {
            out.push(3);
            out.extend_from_slice(&committed_len.to_le_bytes());
        }
    }
}

fn read_region(buf: &[u8], cursor: &mut usize) -> Result<SnapshotRegion, SnapshotError> {
    match read_u8(buf, cursor)? {
        1 => {
            let age = read_u8(buf, cursor)?;
            Ok(SnapshotRegion::Nursery { age })
        }
        2 => {
            let start_line = u16::try_from(read_u32_cursor(buf, cursor)?)
                .map_err(|_| SnapshotError::Truncated)?;
            let line_count = u16::try_from(read_u32_cursor(buf, cursor)?)
                .map_err(|_| SnapshotError::Truncated)?;
            Ok(SnapshotRegion::Immix {
                start_line,
                line_count,
            })
        }
        3 => {
            let committed_len = read_u64(buf, cursor)?;
            Ok(SnapshotRegion::LargeObject { committed_len })
        }
        _ => Err(SnapshotError::Truncated),
    }
}

fn write_len(out: &mut Vec<u8>, len: usize) {
    // ae-gc requires a 64-bit virtual address space for its 32 GiB reservation; on all supported
    // targets usize-to-u64 is widening or exact. Keeping lengths 64-bit avoids truncating multi-GiB
    // snapshot payloads or heap object counts.
    out.extend_from_slice(&(len as u64).to_le_bytes());
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_len(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn read_u8(buf: &[u8], cursor: &mut usize) -> Result<u8, SnapshotError> {
    let b = *buf.get(*cursor).ok_or(SnapshotError::Truncated)?;
    *cursor += 1;
    Ok(b)
}

/// Older version-3 images end after named roots. A tail is the ephemeron table.
fn read_ephemeron_tail(
    body: &[u8],
    cursor: &mut usize,
) -> Result<(u64, Vec<SnapshotEphemeron>), SnapshotError> {
    if *cursor == body.len() {
        return Ok((1, Vec::new()));
    }
    let ephemeron_next_id = read_u64(body, cursor)?;
    let ephemeron_count = read_len(body, cursor)?;
    let mut ephemerons = Vec::with_capacity(ephemeron_count.min(65_536));
    for _ in 0..ephemeron_count {
        let map_id = read_u64(body, cursor)?;
        let key = read_u32_cursor(body, cursor)?;
        let value = read_u32_cursor(body, cursor)?;
        ephemerons.push(SnapshotEphemeron {
            map_id,
            key: CompressedPtr::from_raw(key),
            value: CompressedPtr::from_raw(value),
        });
    }
    if *cursor != body.len() {
        return Err(SnapshotError::Truncated);
    }
    Ok((ephemeron_next_id, ephemerons))
}

fn read_u32(buf: &[u8], offset: usize) -> Result<u32, SnapshotError> {
    let slice = buf
        .get(offset..offset.saturating_add(4))
        .ok_or(SnapshotError::Truncated)?;
    let arr: [u8; 4] = slice.try_into().map_err(|_| SnapshotError::Truncated)?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u32_cursor(buf: &[u8], cursor: &mut usize) -> Result<u32, SnapshotError> {
    let val = read_u32(buf, *cursor)?;
    *cursor += 4;
    Ok(val)
}

fn read_u64_at(buf: &[u8], offset: usize) -> Result<u64, SnapshotError> {
    let slice = buf
        .get(offset..offset.saturating_add(8))
        .ok_or(SnapshotError::Truncated)?;
    let arr: [u8; 8] = slice.try_into().map_err(|_| SnapshotError::Truncated)?;
    Ok(u64::from_le_bytes(arr))
}

fn read_u64(buf: &[u8], cursor: &mut usize) -> Result<u64, SnapshotError> {
    let value = read_u64_at(buf, *cursor)?;
    *cursor += 8;
    Ok(value)
}

fn read_len(buf: &[u8], cursor: &mut usize) -> Result<usize, SnapshotError> {
    let len = read_u64(buf, cursor)?;
    usize::try_from(len).map_err(|_| SnapshotError::Truncated)
}

fn read_slice<'a>(
    buf: &'a [u8],
    cursor: &mut usize,
    len: usize,
) -> Result<&'a [u8], SnapshotError> {
    let end = cursor.checked_add(len).ok_or(SnapshotError::Truncated)?;
    let slice = buf.get(*cursor..end).ok_or(SnapshotError::Truncated)?;
    *cursor = end;
    Ok(slice)
}

fn read_string(buf: &[u8], cursor: &mut usize) -> Result<String, SnapshotError> {
    let len = read_len(buf, cursor)?;
    let bytes = read_slice(buf, cursor, len)?;
    std::str::from_utf8(bytes)
        .map(ToOwned::to_owned)
        .map_err(|_| SnapshotError::Truncated)
}

const SHA256_ROUND_CONSTANTS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Pure-safe-Rust FIPS 180-4 SHA-256 implementation (zero external dependencies).
#[must_use]
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        sha256_compress(&mut state, block);
    }

    let mut digest = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
        schedule[index] = u32::from_be_bytes(*word);
    }
    for index in 16..64 {
        let sigma0 = schedule[index - 15].rotate_right(7)
            ^ schedule[index - 15].rotate_right(18)
            ^ (schedule[index - 15] >> 3);
        let sigma1 = schedule[index - 2].rotate_right(17)
            ^ schedule[index - 2].rotate_right(19)
            ^ (schedule[index - 2] >> 10);
        schedule[index] = schedule[index - 16]
            .wrapping_add(sigma0)
            .wrapping_add(schedule[index - 7])
            .wrapping_add(sigma1);
    }

    let [
        mut work_a,
        mut work_b,
        mut work_c,
        mut work_d,
        mut work_e,
        mut work_f,
        mut work_g,
        mut work_h,
    ] = *state;
    for index in 0..64 {
        let big_sigma1 = work_e.rotate_right(6) ^ work_e.rotate_right(11) ^ work_e.rotate_right(25);
        let choose = (work_e & work_f) ^ ((!work_e) & work_g);
        let temp1 = work_h
            .wrapping_add(big_sigma1)
            .wrapping_add(choose)
            .wrapping_add(SHA256_ROUND_CONSTANTS[index])
            .wrapping_add(schedule[index]);
        let big_sigma0 = work_a.rotate_right(2) ^ work_a.rotate_right(13) ^ work_a.rotate_right(22);
        let majority = (work_a & work_b) ^ (work_a & work_c) ^ (work_b & work_c);
        let temp2 = big_sigma0.wrapping_add(majority);

        work_h = work_g;
        work_g = work_f;
        work_f = work_e;
        work_e = work_d.wrapping_add(temp1);
        work_d = work_c;
        work_c = work_b;
        work_b = work_a;
        work_a = temp1.wrapping_add(temp2);
    }

    let delta = [
        work_a, work_b, work_c, work_d, work_e, work_f, work_g, work_h,
    ];
    for (slot, delta_value) in state.iter_mut().zip(delta) {
        *slot = slot.wrapping_add(delta_value);
    }
}
