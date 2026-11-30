//! Cold heap snapshots with SHA-256 integrity verification and offset-preserving instant restore.
//!
//! Spec: SPEC.md §9 (Cold Snapshots), §14 (< 2 ms Realm startup from CoW snapshot),
//! §22 (< 10 ms CoW `fork_ephemeral`).
//!
//! Captures live cage objects at their exact [`CompressedPtr`] offsets, Trusted Space type
//! descriptors, inline DOM [`NodeSlot`] metadata, and named roots into a checksummed binary
//! blob. Restoring commits the exact saved cage offsets so all in-heap compressed pointers
//! remain valid immediately with zero pointer fixups.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;

use ae_base::NodeSlot;

use crate::cage::CompressedPtr;
use crate::error::SnapshotError;
use crate::rooting::Trace;
use crate::trusted_space::{TrustedSpace, TypeDescriptorId};

const SNAPSHOT_MAGIC: [u8; 8] = *b"AEGCSNAP";
const SNAPSHOT_VERSION: u32 = 1;

/// Type descriptor record persisted inside a [`HeapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTypeEntry {
    /// Snapshot-local descriptor index.
    pub id: u32,
    /// Stable codec / type identifier string.
    pub name: String,
    /// Byte size of the Rust type.
    pub size: u32,
    /// Byte alignment of the Rust type.
    pub align: u32,
}

/// Live cell payload persisted inside a [`HeapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCell {
    /// Exact shift-by-3 compressed pointer inside the cage.
    pub ptr: CompressedPtr,
    /// Index into [`HeapSnapshot::types`].
    pub type_id: u32,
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
    /// Format version (`1`).
    pub version: u32,
    /// Reserved virtual cage size in bytes.
    pub cage_size: u64,
    /// Type descriptor table captured from Trusted Space.
    pub types: Vec<SnapshotTypeEntry>,
    /// Live heap cells captured at their exact compressed offsets.
    pub cells: Vec<SnapshotCell>,
    /// Named roots to re-register upon restoration.
    pub roots: Vec<SnapshotRootEntry>,
    /// SHA-256 integrity digest covering the serialized snapshot body.
    pub sha256: [u8; 32],
}

impl HeapSnapshot {
    /// Serializes this snapshot into a self-verifying binary representation.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let body = self.encode_body();
        let digest = sha256(&body);
        let mut out = Vec::with_capacity(8 + 4 + 32 + 4 + body.len());
        out.extend_from_slice(&SNAPSHOT_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&digest);
        let body_len = u32::try_from(body.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Parses and verifies a binary snapshot blob, rejecting malformed or tampered data.
    ///
    /// # Errors
    /// Returns [`SnapshotError`] if magic, version, bounds, or SHA-256 digest fail verification.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SnapshotError> {
        let header_len = 8 + 4 + 32 + 4;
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
        let body_len = read_u32(bytes, 44)? as usize;
        let body = bytes
            .get(header_len..header_len.saturating_add(body_len))
            .ok_or(SnapshotError::Truncated)?;
        if header_len + body_len != bytes.len() {
            return Err(SnapshotError::Truncated);
        }

        let actual = sha256(body);
        if actual != expected {
            return Err(SnapshotError::ChecksumMismatch { expected, actual });
        }

        let mut cursor = 0usize;
        let cage_size = read_u64(body, &mut cursor)?;

        let type_count = read_u32_cursor(body, &mut cursor)? as usize;
        let mut types = Vec::with_capacity(type_count.min(4096));
        for _ in 0..type_count {
            let id = read_u32_cursor(body, &mut cursor)?;
            let name = read_string(body, &mut cursor)?;
            let size = read_u32_cursor(body, &mut cursor)?;
            let align = read_u32_cursor(body, &mut cursor)?;
            types.push(SnapshotTypeEntry {
                id,
                name,
                size,
                align,
            });
        }

        let cell_count = read_u32_cursor(body, &mut cursor)? as usize;
        let mut cells = Vec::with_capacity(cell_count.min(65_536));
        for _ in 0..cell_count {
            let raw_ptr = read_u32_cursor(body, &mut cursor)?;
            let type_id = read_u32_cursor(body, &mut cursor)?;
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
            let payload_len = read_u32_cursor(body, &mut cursor)? as usize;
            let payload = read_slice(body, &mut cursor, payload_len)?.to_vec();
            cells.push(SnapshotCell {
                ptr: CompressedPtr::from_raw(raw_ptr),
                type_id,
                dom_slot,
                bytes: payload,
            });
        }

        let root_count = read_u32_cursor(body, &mut cursor)? as usize;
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

        if cursor != body.len() {
            return Err(SnapshotError::Truncated);
        }

        Ok(Self {
            version,
            cage_size,
            types,
            cells,
            roots,
            sha256: actual,
        })
    }

    pub(crate) fn encode_body(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.cage_size.to_le_bytes());

        write_u32(&mut body, self.types.len());
        for ty in &self.types {
            body.extend_from_slice(&ty.id.to_le_bytes());
            write_string(&mut body, &ty.name);
            body.extend_from_slice(&ty.size.to_le_bytes());
            body.extend_from_slice(&ty.align.to_le_bytes());
        }

        write_u32(&mut body, self.cells.len());
        for cell in &self.cells {
            body.extend_from_slice(&cell.ptr.raw().to_le_bytes());
            body.extend_from_slice(&cell.type_id.to_le_bytes());
            if let Some(slot) = cell.dom_slot {
                body.push(1);
                body.extend_from_slice(&slot.raw_index().to_le_bytes());
                body.extend_from_slice(&slot.generation().to_le_bytes());
            } else {
                body.push(0);
            }
            write_u32(&mut body, cell.bytes.len());
            body.extend_from_slice(&cell.bytes);
        }

        write_u32(&mut body, self.roots.len());
        for root in &self.roots {
            write_string(&mut body, &root.name);
            body.extend_from_slice(&root.ptr.raw().to_le_bytes());
            body.extend_from_slice(&root.type_id.to_le_bytes());
        }

        body
    }

    pub(crate) fn compute_digest(&self) -> [u8; 32] {
        sha256(&self.encode_body())
    }
}

type RegisterFn = fn(&mut TrustedSpace) -> TypeDescriptorId;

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
}

impl fmt::Debug for SnapshotTypeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotTypeRegistry")
            .field("registered_types", &self.by_name.len())
            .finish()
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
    pub fn register_sync<T: Trace + Sync + 'static>(&mut self, stable_name: impl Into<String>) {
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
            },
        );
    }

    /// Registers a thread-local (`!Sync`) self-contained GC cell type for snapshot restore.
    pub fn register_local<T: Trace + 'static>(&mut self, stable_name: impl Into<String>) {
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
    ) -> Result<(TypeDescriptorId, TypeId), SnapshotError> {
        let reg = self
            .by_name
            .get(&entry.name)
            .ok_or_else(|| SnapshotError::UnknownType(entry.name.clone()))?;
        if reg.size != entry.size as usize || reg.align != entry.align as usize {
            return Err(SnapshotError::LayoutMismatch {
                type_name: entry.name.clone(),
                expected_size: reg.size,
                actual_size: entry.size as usize,
            });
        }
        let desc_id = (reg.register_fn)(trusted);
        Ok((desc_id, reg.type_id))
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

    pub(crate) fn insert(&mut self, name: String, ptr: CompressedPtr, type_id: TypeId) {
        self.entries.insert(name, (ptr, type_id));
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

fn write_u32(out: &mut Vec<u8>, len: usize) {
    let v = u32::try_from(len).unwrap_or(u32::MAX);
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_u32(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn read_u8(buf: &[u8], cursor: &mut usize) -> Result<u8, SnapshotError> {
    let b = *buf.get(*cursor).ok_or(SnapshotError::Truncated)?;
    *cursor += 1;
    Ok(b)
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

fn read_u64(buf: &[u8], cursor: &mut usize) -> Result<u64, SnapshotError> {
    let slice = buf
        .get(*cursor..cursor.saturating_add(8))
        .ok_or(SnapshotError::Truncated)?;
    let arr: [u8; 8] = slice.try_into().map_err(|_| SnapshotError::Truncated)?;
    *cursor += 8;
    Ok(u64::from_le_bytes(arr))
}

fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], SnapshotError> {
    let end = cursor.checked_add(len).ok_or(SnapshotError::Truncated)?;
    let slice = buf.get(*cursor..end).ok_or(SnapshotError::Truncated)?;
    *cursor = end;
    Ok(slice)
}

fn read_string(buf: &[u8], cursor: &mut usize) -> Result<String, SnapshotError> {
    let len = read_u32_cursor(buf, cursor)? as usize;
    let bytes = read_slice(buf, cursor, len)?;
    std::str::from_utf8(bytes)
        .map(ToOwned::to_owned)
        .map_err(|_| SnapshotError::Truncated)
}

/// Pure-safe-Rust FIPS 180-4 SHA-256 implementation (zero external dependencies).
#[must_use]
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
        0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
        0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
        0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
        0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
        0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
        0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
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

    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let delta = [a, b, c, d, e, f, g, hh];
        for (slot, d_val) in h.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(d_val);
        }
    }

    let mut digest = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}
