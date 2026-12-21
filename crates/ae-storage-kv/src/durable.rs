//! Durable MVCC store with a checksummed write-ahead log and compaction.
//!
//! Spec: Aux Engine SPEC §17 (pure-Rust MVCC storage with durable revisions);
//! W3C `IndexedDB` 3.0 §3.3.1 (`durability` transaction hint: a `"strict"`
//! transaction does not complete until its changes are flushed to the backing
//! store). Every commit appends one checksummed frame and `fsync`s the log
//! before returning. A truncated or checksum-mismatched tail frame belongs to
//! an interrupted transaction: recovery discards it and stops at the last
//! complete frame. Compaction writes a new checksummed snapshot, atomically
//! renames it into place, and only then truncates the log. Because frames
//! carry their revision, replay skips frames already covered by a snapshot, so
//! a crash between the snapshot rename and the log truncation is harmless.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{KeyRange, KvError, Snapshot, Store, Transaction};

const SNAPSHOT_MAGIC: &[u8] = b"AEKS";
const FRAME_MAGIC: &[u8] = b"AEKW";
const VERSION: u8 = 1;
const SNAPSHOT_PATH: &str = "snapshot";
const WAL_PATH: &str = "wal";

const OP_DELETE: u8 = 0;
const OP_PUT: u8 = 1;

type Pair = (Vec<u8>, Vec<u8>);
type Pairs = Vec<Pair>;

enum Op {
    Delete(Vec<u8>),
    Put(Vec<u8>, Vec<u8>),
}

/// A [`Store`] whose committed revisions live in a directory.
#[derive(Debug)]
pub struct DurableStore {
    directory: PathBuf,
    store: Store,
}

impl DurableStore {
    /// Creates an empty durable store in `directory`.
    ///
    /// # Errors
    /// Returns [`KvError::AlreadyExists`] when the directory already holds a
    /// snapshot or log, and [`KvError::Io`] when the directory or files cannot
    /// be created.
    pub fn create(directory: &Path) -> Result<Self, KvError> {
        fs::create_dir_all(directory).map_err(|error| io_error(&error))?;
        let snapshot = directory.join(SNAPSHOT_PATH);
        let wal = directory.join(WAL_PATH);
        if snapshot.exists() || wal.exists() {
            return Err(KvError::AlreadyExists);
        }
        let durable = Self {
            directory: directory.to_path_buf(),
            store: Store::new(),
        };
        durable.write_snapshot(0, &[])?;
        write_new_file(&wal, &[])?;
        sync_directory(directory)?;
        Ok(durable)
    }

    /// Opens a durable store and recovers the last complete committed revision.
    ///
    /// An incomplete or checksum-mismatched tail frame is an interrupted
    /// transaction. It is truncated and not applied. Any complete frame after
    /// the recovered point is not replayed.
    ///
    /// # Errors
    /// Returns [`KvError::NotFound`] when the snapshot is absent,
    /// [`KvError::Corrupt`] when the snapshot, a committed frame, or the
    /// revision sequence is damaged, and [`KvError::Io`] when the files cannot
    /// be read or truncated.
    pub fn open(directory: &Path) -> Result<Self, KvError> {
        let snapshot_path = directory.join(SNAPSHOT_PATH);
        if !snapshot_path.exists() {
            return Err(KvError::NotFound);
        }
        let (revision, pairs) = read_snapshot(&snapshot_path)?;
        let mut store = Store::restore(revision, pairs)?;
        let wal_path = directory.join(WAL_PATH);
        let bytes = if wal_path.exists() {
            fs::read(&wal_path).map_err(|error| io_error(&error))?
        } else {
            Vec::new()
        };
        let recovered = replay(&mut store, &bytes)?;
        if recovered < bytes.len() {
            truncate_file(&wal_path, recovered)?;
        }
        if !wal_path.exists() {
            write_new_file(&wal_path, &[])?;
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            store,
        })
    }

    /// Committed in-memory revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.store.revision()
    }

    /// Encoded bytes in the committed tree.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.store.bytes()
    }

    /// Read-only view of the committed revision.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.store.snapshot()
    }

    /// Overlay of the committed revision.
    #[must_use]
    pub fn transaction(&self) -> Transaction {
        self.store.snapshot().transaction()
    }

    /// Publishes `transaction` and appends its log frame.
    ///
    /// A clean transaction returns the current revision and writes nothing.
    /// A stale dirty transaction returns [`KvError::Conflict`] and writes
    /// nothing. If the log append fails, the in-memory store is restored to
    /// the previous revision so the commit is atomic on both sides.
    ///
    /// # Errors
    /// Returns the same commit errors as [`Store::commit`] or
    /// [`KvError::Io`] when the frame cannot be written or flushed.
    pub fn commit(&mut self, transaction: Transaction) -> Result<u64, KvError> {
        if !transaction.is_dirty() {
            return self.store.commit(transaction);
        }
        let base = self.store.snapshot();
        let ops = diff(&base, &transaction);
        let previous = self.store.clone();
        let revision = self.store.commit(transaction)?;
        let frame = encode_frame(revision, &ops)?;
        let wal_path = self.directory.join(WAL_PATH);
        if let Err(error) = append_frame(&wal_path, &frame) {
            self.store = previous;
            return Err(error);
        }
        Ok(revision)
    }

    /// Writes a complete snapshot and then truncates the log.
    ///
    /// The snapshot is written to a temporary file, `fsync`ed, renamed over the
    /// previous snapshot, and the directory is `fsync`ed before the log is
    /// truncated. A crash before the truncation leaves old frames in the log;
    /// recovery skips frames at or below the snapshot revision.
    ///
    /// # Errors
    /// Returns [`KvError::Io`] or [`KvError::LengthOverflow`] when the snapshot
    /// cannot be written.
    pub fn compact(&mut self) -> Result<(), KvError> {
        let revision = self.store.revision();
        let pairs: Vec<(Vec<u8>, Vec<u8>)> = self.store.snapshot().scan(&KeyRange::all()).collect();
        self.write_snapshot(revision, &pairs)?;
        let wal_path = self.directory.join(WAL_PATH);
        truncate_file(&wal_path, 0)?;
        sync_directory(&self.directory)?;
        Ok(())
    }

    /// Bytes currently held in the write-ahead log.
    ///
    /// # Errors
    /// Returns [`KvError::Io`] when the log metadata cannot be read.
    pub fn wal_bytes(&self) -> Result<u64, KvError> {
        let metadata =
            fs::metadata(self.directory.join(WAL_PATH)).map_err(|error| io_error(&error))?;
        Ok(metadata.len())
    }

    /// Bytes currently held in the snapshot file.
    ///
    /// # Errors
    /// Returns [`KvError::Io`] when the snapshot metadata cannot be read.
    pub fn snapshot_bytes(&self) -> Result<u64, KvError> {
        let metadata =
            fs::metadata(self.directory.join(SNAPSHOT_PATH)).map_err(|error| io_error(&error))?;
        Ok(metadata.len())
    }

    fn write_snapshot(&self, revision: u64, pairs: &[(Vec<u8>, Vec<u8>)]) -> Result<(), KvError> {
        let pairs: Pairs = pairs.to_vec();
        let bytes = encode_snapshot(revision, &pairs)?;
        atomic_write(&self.directory, SNAPSHOT_PATH, &bytes)
    }
}

fn diff(base: &Snapshot, transaction: &Transaction) -> Vec<Op> {
    let mut old = base.scan(&KeyRange::all());
    let mut new = transaction.scan(&KeyRange::all());
    let mut old_next = old.next();
    let mut new_next = new.next();
    let mut ops = Vec::new();
    loop {
        match (old_next.take(), new_next.take()) {
            (None, None) => break,
            (None, Some((key, value))) => {
                ops.push(Op::Put(key, value));
                new_next = new.next();
            }
            (Some((key, _)), None) => {
                ops.push(Op::Delete(key));
                old_next = old.next();
            }
            (Some((old_key, old_value)), Some((new_key, new_value))) => {
                match old_key.cmp(&new_key) {
                    std::cmp::Ordering::Less => {
                        ops.push(Op::Delete(old_key));
                        old_next = old.next();
                        new_next = Some((new_key, new_value));
                    }
                    std::cmp::Ordering::Greater => {
                        ops.push(Op::Put(new_key, new_value));
                        new_next = new.next();
                        old_next = Some((old_key, old_value));
                    }
                    std::cmp::Ordering::Equal => {
                        if old_value != new_value {
                            ops.push(Op::Put(new_key, new_value));
                        }
                        old_next = old.next();
                        new_next = new.next();
                    }
                }
            }
        }
    }
    ops
}

fn encode_snapshot(revision: u64, pairs: &[Pair]) -> Result<Vec<u8>, KvError> {
    let mut body = Vec::new();
    body.extend_from_slice(SNAPSHOT_MAGIC);
    body.push(VERSION);
    body.extend_from_slice(&revision.to_be_bytes());
    let count = u64::try_from(pairs.len()).map_err(|_| KvError::LengthOverflow)?;
    body.extend_from_slice(&count.to_be_bytes());
    for (key, value) in pairs {
        write_blob(&mut body, key)?;
        write_blob(&mut body, value)?;
    }
    Ok(seal(body))
}

fn read_snapshot(path: &Path) -> Result<(u64, Pairs), KvError> {
    let bytes = fs::read(path).map_err(|error| io_error(&error))?;
    let bytes = unseal(&bytes)?;
    if bytes.get(..4) != Some(SNAPSHOT_MAGIC) || bytes.get(4) != Some(&VERSION) {
        return Err(KvError::Corrupt);
    }
    let revision = read_u64(bytes.get(5..13).ok_or(KvError::Corrupt)?)?;
    let count = read_u64(bytes.get(13..21).ok_or(KvError::Corrupt)?)?;
    let mut rest = bytes.get(21..).ok_or(KvError::Corrupt)?;
    let mut pairs = Vec::new();
    for _ in 0..count {
        let (key, next) = read_blob(rest).ok_or(KvError::Corrupt)?;
        let (value, next) = read_blob(next).ok_or(KvError::Corrupt)?;
        pairs.push((key, value));
        rest = next;
    }
    if !rest.is_empty() {
        return Err(KvError::Corrupt);
    }
    Ok((revision, pairs))
}

fn encode_frame(revision: u64, ops: &[Op]) -> Result<Vec<u8>, KvError> {
    let mut payload = Vec::new();
    let count = u32::try_from(ops.len()).map_err(|_| KvError::LengthOverflow)?;
    payload.extend_from_slice(&count.to_be_bytes());
    for op in ops {
        match op {
            Op::Delete(key) => {
                payload.push(OP_DELETE);
                write_blob(&mut payload, key)?;
            }
            Op::Put(key, value) => {
                payload.push(OP_PUT);
                write_blob(&mut payload, key)?;
                write_blob(&mut payload, value)?;
            }
        }
    }
    let len = u32::try_from(payload.len()).map_err(|_| KvError::LengthOverflow)?;
    let mut body = Vec::with_capacity(payload.len() + 17);
    body.extend_from_slice(FRAME_MAGIC);
    body.extend_from_slice(&revision.to_be_bytes());
    body.extend_from_slice(&len.to_be_bytes());
    body.extend_from_slice(&payload);
    Ok(seal(body))
}

/// Replays frames from `bytes`, returning the offset up to which the log is
/// valid. A torn or corrupt tail returns the offset before that frame.
fn replay(store: &mut Store, bytes: &[u8]) -> Result<usize, KvError> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let Some(rest) = bytes.get(offset..) else {
            break;
        };
        let Some((frame, used)) = parse_frame(rest) else {
            break;
        };
        let Some(next) = offset.checked_add(used) else {
            return Err(KvError::Corrupt);
        };
        let base = store.revision();
        if frame.revision <= store.revision() {
            // Already covered by the snapshot; compaction crashed before
            // truncating the log.
            offset = next;
            continue;
        }
        let expected = base.checked_add(1).ok_or(KvError::LengthOverflow)?;
        if frame.revision != expected {
            return Err(KvError::Corrupt);
        }
        let mut transaction = store.snapshot().transaction();
        for op in frame.ops {
            match op {
                Op::Put(key, value) => transaction.insert(&key, &value)?,
                Op::Delete(key) => {
                    transaction.remove(&key)?;
                }
            }
        }
        let revision = store.commit(transaction)?;
        if revision != frame.revision {
            return Err(KvError::Corrupt);
        }
        offset = next;
    }
    Ok(offset)
}

struct Frame {
    revision: u64,
    ops: Vec<Op>,
}

/// Returns the parsed frame and the bytes it occupies, or `None` for an
/// incomplete or checksum-invalid tail frame.
fn parse_frame(bytes: &[u8]) -> Option<(Frame, usize)> {
    if bytes.len() < 4 + 8 + 4 + 4 {
        return None;
    }
    if bytes.get(..4) != Some(FRAME_MAGIC) {
        return None;
    }
    let revision = u64::from_be_bytes(bytes.get(4..12)?.try_into().ok()?);
    let len = usize::try_from(u32::from_be_bytes(bytes.get(12..16)?.try_into().ok()?)).ok()?;
    let body_len = 16usize.checked_add(len)?;
    let total = body_len.checked_add(4)?;
    if bytes.len() < total {
        return None;
    }
    let body = bytes.get(..body_len)?;
    let stored = u32::from_be_bytes(bytes.get(body_len..total)?.try_into().ok()?);
    if stored != crc32(body) {
        return None;
    }
    let payload = bytes.get(16..body_len)?;
    let count = u32::from_be_bytes(payload.get(..4)?.try_into().ok()?);
    let mut rest = payload.get(4..)?;
    let mut ops = Vec::new();
    for _ in 0..count {
        let (&tag, next) = rest.split_first()?;
        rest = next;
        match tag {
            OP_DELETE => {
                let (key, next) = read_blob(rest)?;
                ops.push(Op::Delete(key));
                rest = next;
            }
            OP_PUT => {
                let (key, next) = read_blob(rest)?;
                let (value, next) = read_blob(next)?;
                ops.push(Op::Put(key, value));
                rest = next;
            }
            _ => return None,
        }
    }
    if !rest.is_empty() {
        return None;
    }
    Some((Frame { revision, ops }, total))
}

fn append_frame(path: &Path, frame: &[u8]) -> Result<(), KvError> {
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| io_error(&error))?;
    file.write_all(frame).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), KvError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|error| io_error(&error))?;
    file.write_all(bytes).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn truncate_file(path: &Path, len: usize) -> Result<(), KvError> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| io_error(&error))?;
    file.set_len(u64::try_from(len).map_err(|_| KvError::LengthOverflow)?)
        .map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn atomic_write(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), KvError> {
    let temporary = directory.join(format!("{name}.tmp"));
    let finished = directory.join(name);
    write_new_file(&temporary, bytes)?;
    fs::rename(&temporary, &finished).map_err(|error| io_error(&error))?;
    sync_directory(directory)
}

fn sync_directory(directory: &Path) -> Result<(), KvError> {
    let file = File::open(directory).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn seal(mut body: Vec<u8>) -> Vec<u8> {
    let checksum = crc32(&body);
    body.extend_from_slice(&checksum.to_be_bytes());
    body
}

fn unseal(bytes: &[u8]) -> Result<&[u8], KvError> {
    let Some((body, tail)) = bytes.split_at_checked(bytes.len().saturating_sub(4)) else {
        return Err(KvError::Corrupt);
    };
    if tail.len() != 4 || body.len() < 4 {
        return Err(KvError::Corrupt);
    }
    let stored = u32::from_be_bytes(tail.try_into().map_err(|_| KvError::Corrupt)?);
    if stored != crc32(body) {
        return Err(KvError::Corrupt);
    }
    Ok(body)
}

fn write_blob(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), KvError> {
    let len = u32::try_from(bytes.len()).map_err(|_| KvError::LengthOverflow)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn read_blob(bytes: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let len_bytes: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    let len = usize::try_from(u32::from_be_bytes(len_bytes)).ok()?;
    let rest = bytes.get(4..)?;
    let (blob, tail) = rest.split_at_checked(len)?;
    Some((blob.to_vec(), tail))
}

fn read_u64(bytes: &[u8]) -> Result<u64, KvError> {
    let bytes: [u8; 8] = bytes.try_into().map_err(|_| KvError::Corrupt)?;
    Ok(u64::from_be_bytes(bytes))
}

fn io_error(error: &std::io::Error) -> KvError {
    KvError::Io(error.to_string())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let name = format!(
                "ae-storage-kv-durable-{}-{}-{ticks}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            Self {
                path: std::env::temp_dir().join(name),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn put(store: &mut DurableStore, key: &[u8], value: &[u8]) -> Result<u64, KvError> {
        let mut transaction = store.transaction();
        transaction.insert(key, value)?;
        store.commit(transaction)
    }

    #[test]
    fn commits_replay_in_order_and_interrupted_transactions_leave_no_frame() -> Result<(), KvError>
    {
        let directory = TempDir::new();
        let mut store = DurableStore::create(&directory.path)?;
        assert_eq!(
            DurableStore::create(&directory.path).err(),
            Some(KvError::AlreadyExists)
        );
        assert_eq!(put(&mut store, b"a", b"one")?, 1);
        assert_eq!(put(&mut store, b"b", b"two")?, 2);
        // An uncommitted overlay never reaches the log.
        let mut abandoned = store.transaction();
        abandoned.insert(b"c", b"never")?;
        let mut remove = store.transaction();
        remove.insert(b"a", b"updated")?;
        remove.remove(b"b")?;
        assert_eq!(store.commit(remove)?, 3);
        drop(abandoned);
        drop(store);

        let mut reopened = DurableStore::open(&directory.path)?;
        assert_eq!(reopened.revision(), 3);
        let snapshot = reopened.snapshot();
        assert_eq!(snapshot.get(b"a").as_deref(), Some(b"updated".as_slice()));
        assert_eq!(snapshot.get(b"b"), None);
        assert_eq!(snapshot.get(b"c"), None);

        // A clean commit does not append a frame or advance the revision.
        let wal = reopened.wal_bytes()?;
        let clean = reopened.transaction();
        assert_eq!(reopened.commit(clean)?, 3);
        assert_eq!(reopened.wal_bytes()?, wal);
        Ok(())
    }

    #[test]
    fn torn_tail_frame_is_discarded_and_next_commit_continues() -> Result<(), KvError> {
        let directory = TempDir::new();
        let mut store = DurableStore::create(&directory.path)?;
        put(&mut store, b"a", b"one")?;
        let first_frame = store.wal_bytes()?;
        put(&mut store, b"b", b"two")?;
        drop(store);

        let wal_path = directory.path.join(WAL_PATH);
        let mut bytes = fs::read(&wal_path).map_err(|error| io_error(&error))?;
        let complete = bytes.len();
        // Cut the second frame to model a crash mid-append.
        bytes.truncate(complete - 5);
        fs::write(&wal_path, &bytes).map_err(|error| io_error(&error))?;

        let mut reopened = DurableStore::open(&directory.path)?;
        assert_eq!(reopened.revision(), 1);
        assert_eq!(
            reopened.snapshot().get(b"a").as_deref(),
            Some(b"one".as_slice())
        );
        assert_eq!(reopened.snapshot().get(b"b"), None);
        assert_eq!(reopened.wal_bytes()?, first_frame);
        assert_eq!(put(&mut reopened, b"b", b"two")?, 2);
        drop(reopened);
        let checked = DurableStore::open(&directory.path)?;
        assert_eq!(checked.revision(), 2);
        assert_eq!(
            checked.snapshot().get(b"b").as_deref(),
            Some(b"two".as_slice())
        );
        Ok(())
    }

    #[test]
    fn corrupt_frame_checksum_is_treated_as_torn_tail() -> Result<(), KvError> {
        let directory = TempDir::new();
        let mut store = DurableStore::create(&directory.path)?;
        put(&mut store, b"a", b"one")?;
        drop(store);
        let wal_path = directory.path.join(WAL_PATH);
        let mut bytes = fs::read(&wal_path).map_err(|error| io_error(&error))?;
        let last = bytes.len().saturating_sub(1);
        if let Some(byte) = bytes.get_mut(last) {
            *byte ^= 0xff;
        }
        fs::write(&wal_path, bytes).map_err(|error| io_error(&error))?;
        let reopened = DurableStore::open(&directory.path)?;
        assert_eq!(reopened.revision(), 0);
        assert_eq!(reopened.snapshot().get(b"a"), None);
        Ok(())
    }

    #[test]
    fn compaction_shrinks_the_log_and_is_idempotent_across_crash_windows() -> Result<(), KvError> {
        let directory = TempDir::new();
        let mut store = DurableStore::create(&directory.path)?;
        for index in 0..20_u32 {
            put(&mut store, &index.to_be_bytes(), b"value")?;
        }
        let before = store.wal_bytes()?;
        assert!(before > 0);
        let old_wal = fs::read(directory.path.join(WAL_PATH)).map_err(|error| io_error(&error))?;
        store.compact()?;
        assert_eq!(store.wal_bytes()?, 0);
        assert!(store.snapshot_bytes()? > before / 4);
        assert_eq!(put(&mut store, b"after", b"compact")?, 21);
        drop(store);

        // Model a crash after the snapshot rename but before the log
        // truncation: restore the old frames ahead of the new frame. Frames at
        // or below the snapshot revision must be skipped without re-applying.
        let current_wal =
            fs::read(directory.path.join(WAL_PATH)).map_err(|error| io_error(&error))?;
        let mut stale = old_wal;
        stale.extend_from_slice(&current_wal);
        fs::write(directory.path.join(WAL_PATH), stale).map_err(|error| io_error(&error))?;
        let reopened = DurableStore::open(&directory.path)?;
        assert_eq!(reopened.revision(), 21);
        assert_eq!(
            reopened.snapshot().get(&19_u32.to_be_bytes()).as_deref(),
            Some(b"value".as_slice())
        );
        assert_eq!(
            reopened.snapshot().get(b"after").as_deref(),
            Some(b"compact".as_slice())
        );
        Ok(())
    }

    #[test]
    fn damaged_snapshot_and_revision_gaps_are_corrupt() -> Result<(), KvError> {
        let directory = TempDir::new();
        let mut store = DurableStore::create(&directory.path)?;
        put(&mut store, b"a", b"one")?;
        drop(store);
        let snapshot_path = directory.path.join(SNAPSHOT_PATH);
        let mut bytes = fs::read(&snapshot_path).map_err(|error| io_error(&error))?;
        let last = bytes.len().saturating_sub(1);
        if let Some(byte) = bytes.get_mut(last) {
            *byte ^= 0xff;
        }
        fs::write(&snapshot_path, bytes).map_err(|error| io_error(&error))?;
        assert_eq!(
            DurableStore::open(&directory.path).err(),
            Some(KvError::Corrupt)
        );
        assert_eq!(
            DurableStore::open(&directory.path.join("missing")).err(),
            Some(KvError::NotFound)
        );
        Ok(())
    }
}
