//! Origin-private file map.
//!
//! Spec: File System Standard §3.2 (`FileSystemDirectoryHandle` entries and
//! `getFileHandle`/`getDirectoryHandle`) and §3.3 (`FileSystemSyncAccessHandle`
//! `read`, `write`, `truncate`, `getSize`, `flush`, `close`). The origin
//! private file system is represented by directories, files, and a synchronous
//! access handle that locks one path inside a transaction. A write or truncate
//! that does not fit in the quota fails and leaves the previous bytes in
//! place. A read past the end returns the remaining suffix, which is the
//! read-at-EOF rule, not a shortened write.

use ae_storage_kv::{Snapshot, Transaction};

use crate::codec::{self, TAG_OPFS, prefix_range, prefix_scan};
use crate::error::StorageError;
use crate::{StorageSnapshot, StorageTx};

const FILE_TAG: u8 = b'F';
const DIR_TAG: u8 = b'D';

/// One direct child returned by [`StorageTx::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpfsEntry {
    /// Entry name within its parent directory.
    pub name: String,
    /// Whether the entry is a directory.
    pub is_directory: bool,
    /// File size in bytes, or zero for a directory.
    pub size: u64,
}

/// Metadata for one OPFS path returned by [`StorageTx::stat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpfsStat {
    /// Whether the path is a directory.
    pub is_directory: bool,
    /// File size in bytes, or zero for a directory.
    pub size: u64,
}

/// Lock on one file inside a [`StorageTx`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyncHandle {
    id: u64,
}

impl SyncHandle {
    /// Handle identifier. Zero is never issued.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.id
    }
}

impl StorageTx {
    /// Creates a directory. Parents must already exist. The root does.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidPath`], [`StorageError::NotFound`],
    /// [`StorageError::AlreadyExists`], or a quota or read-only error.
    pub fn create_dir(&mut self, path: &str) -> Result<(), StorageError> {
        let path = canonical(path)?;
        self.mutate(|tx| {
            require_parent(&*tx, &path)?;
            let key = path_key(&path);
            if tx.get(&key).is_some() {
                return Err(StorageError::AlreadyExists);
            }
            tx.insert(&key, &[DIR_TAG])?;
            Ok(())
        })
    }

    /// Writes `data` at `offset`, padding a hole with zeros.
    ///
    /// The padding is stored and counts toward the quota. If the result does
    /// not fit, the file is left unchanged.
    ///
    /// # Errors
    /// Returns path, quota, and type errors. A missing file is created when
    /// its parent exists.
    pub fn write_file(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), StorageError> {
        let path = canonical(path)?;
        self.mutate(|tx| write_at(tx, &path, offset, data))
    }

    /// Reads up to `len` bytes at `offset`.
    ///
    /// # Errors
    /// Returns [`StorageError::NotAFile`] when the path is a directory, and
    /// path errors. A missing file is `Ok(None)`. A read that starts at or
    /// past the end is `Ok(Some(empty))`.
    pub fn read_file(
        &self,
        path: &str,
        offset: u64,
        len: u64,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        read_at(self.read(), path, offset, len)
    }

    /// Removes a file. A locked path stays.
    ///
    /// # Errors
    /// Returns [`StorageError::Busy`], [`StorageError::NotFound`], or
    /// [`StorageError::NotAFile`].
    pub fn remove_file(&mut self, path: &str) -> Result<(), StorageError> {
        let path = canonical(path)?;
        if self.locked(&path) {
            return Err(StorageError::Busy);
        }
        self.mutate(|tx| {
            let key = path_key(&path);
            let value = tx.get(&key).ok_or(StorageError::NotFound)?;
            file_payload(&value)?;
            if !tx.remove(&key)? {
                return Err(StorageError::Corrupt);
            }
            Ok(())
        })
    }

    /// Removes an empty directory.
    ///
    /// # Errors
    /// Returns [`StorageError::NotEmpty`] when a nested path remains, or
    /// [`StorageError::Busy`] when a nested path is locked.
    pub fn remove_dir(&mut self, path: &str) -> Result<(), StorageError> {
        let path = canonical(path)?;
        if self
            .handles
            .values()
            .any(|locked| locked == &path || nested(&path, locked))
        {
            return Err(StorageError::Busy);
        }
        self.mutate(|tx| {
            let value = tx.get(&path_key(&path)).ok_or(StorageError::NotFound)?;
            if value.first() != Some(&DIR_TAG) {
                return Err(StorageError::NotAFile);
            }
            if entries(&*tx)?
                .into_iter()
                .any(|(child, _)| nested(&path, &child))
            {
                return Err(StorageError::NotEmpty);
            }
            if !tx.remove(&path_key(&path))? {
                return Err(StorageError::Corrupt);
            }
            Ok(())
        })
    }

    /// Locks an existing file for synchronous reads and writes.
    ///
    /// # Errors
    /// Returns [`StorageError::Busy`] when the path is already locked, and
    /// [`StorageError::NotFound`] when it is not a file.
    pub fn open_sync(&mut self, path: &str) -> Result<SyncHandle, StorageError> {
        if !self.is_writable() {
            return Err(StorageError::ReadOnly);
        }
        let path = canonical(path)?;
        if self.locked(&path) {
            return Err(StorageError::Busy);
        }
        let value = self
            .read()
            .get(&path_key(&path))
            .ok_or(StorageError::NotFound)?;
        file_payload(&value)?;
        let id = self.next_handle;
        self.next_handle = self
            .next_handle
            .checked_add(1)
            .ok_or(StorageError::TooLarge)?;
        self.handles.insert(id, path);
        Ok(SyncHandle { id })
    }

    /// Drops the lock. The file stays.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle.
    pub fn close_sync(&mut self, handle: SyncHandle) -> Result<(), StorageError> {
        if self.handles.remove(&handle.id).is_none() {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Writes through an open handle.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle, or the same
    /// errors as [`Self::write_file`]. The lock is kept when the write fails.
    pub fn write_sync(
        &mut self,
        handle: SyncHandle,
        offset: u64,
        data: &[u8],
    ) -> Result<(), StorageError> {
        let path = self
            .handles
            .get(&handle.id)
            .ok_or(StorageError::NotFound)?
            .clone();
        self.mutate(|tx| write_at(tx, &path, offset, data))
    }

    /// Reads through an open handle.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle.
    pub fn read_sync(
        &self,
        handle: SyncHandle,
        offset: u64,
        len: u64,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let path = self.handles.get(&handle.id).ok_or(StorageError::NotFound)?;
        read_at(self.read(), path, offset, len)
    }

    /// Current size in bytes of the file behind `handle`
    /// (`FileSystemSyncAccessHandle.getSize`).
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle or missing
    /// file, and [`StorageError::NotAFile`] when the path is not a file.
    pub fn size_sync(&self, handle: SyncHandle) -> Result<u64, StorageError> {
        let path = self.handles.get(&handle.id).ok_or(StorageError::NotFound)?;
        let value = self
            .read()
            .load(&path_key(path))
            .ok_or(StorageError::NotFound)?;
        let data = file_payload(&value)?;
        u64::try_from(data.len()).map_err(|_| StorageError::TooLarge)
    }

    /// Resizes the file behind `handle` to `size` bytes, zero-filling an
    /// extension and discarding bytes past a shrink. The lock is kept on
    /// failure and on success.
    ///
    /// Spec: File System Standard §3.3.3 (`FileSystemSyncAccessHandle.truncate`).
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle,
    /// [`StorageError::QuotaExceeded`] when the resized file does not fit, or
    /// [`StorageError::TooLarge`].
    pub fn truncate_sync(&mut self, handle: SyncHandle, size: u64) -> Result<(), StorageError> {
        let path = self
            .handles
            .get(&handle.id)
            .ok_or(StorageError::NotFound)?
            .clone();
        let target = usize::try_from(size).map_err(|_| StorageError::TooLarge)?;
        self.mutate(|tx| {
            let value = tx.get(&path_key(&path)).ok_or(StorageError::NotFound)?;
            let existing = file_payload(&value)?;
            let mut next = vec![0; target];
            let keep = existing.len().min(target);
            if let (Some(destination), Some(source)) = (next.get_mut(..keep), existing.get(..keep))
            {
                destination.copy_from_slice(source);
            }
            let mut stored = Vec::with_capacity(next.len() + 1);
            stored.push(FILE_TAG);
            stored.extend_from_slice(&next);
            tx.insert(&path_key(&path), &stored)?;
            Ok(())
        })
    }

    /// Flushes pending writes for `handle`. Writes already live in the
    /// transaction overlay; this validates the handle and reserved file and
    /// leaves durability to the partition commit.
    ///
    /// Spec: File System Standard §3.3.3 (`FileSystemSyncAccessHandle.flush`).
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] for an unknown handle or missing
    /// file, and [`StorageError::NotAFile`] when the path is not a file.
    pub fn flush_sync(&mut self, handle: SyncHandle) -> Result<(), StorageError> {
        let path = self.handles.get(&handle.id).ok_or(StorageError::NotFound)?;
        let value = self
            .read()
            .load(&path_key(path))
            .ok_or(StorageError::NotFound)?;
        file_payload(&value)?;
        Ok(())
    }

    /// Lists the direct children of the directory at `path`.
    ///
    /// `"/"` names the root directory, which always exists. Entries are
    /// ordered by name (raw byte order).
    ///
    /// Spec: File System Standard §3.2.5 (`FileSystemDirectoryHandle.entries`).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidPath`], [`StorageError::NotFound`] when
    /// the directory is absent, or [`StorageError::NotAFile`] when the path is
    /// a file.
    pub fn list_dir(&self, path: &str) -> Result<Vec<OpfsEntry>, StorageError> {
        list_dir_in(self.read(), path)
    }

    /// Metadata for `path`, or `None` when it is absent. `"/"` is the root
    /// directory.
    ///
    /// Spec: File System Standard §3.2 (`FileSystemHandle.kind`).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidPath`] or [`StorageError::Corrupt`].
    pub fn stat(&self, path: &str) -> Result<Option<OpfsStat>, StorageError> {
        stat_in(self.read(), path)
    }

    fn locked(&self, path: &str) -> bool {
        self.handles.values().any(|locked| locked == path)
    }
}

impl StorageSnapshot {
    /// Reads a file from this committed revision.
    ///
    /// # Errors
    /// Returns path and type errors. A missing file is `Ok(None)`.
    pub fn read_file(
        &self,
        path: &str,
        offset: u64,
        len: u64,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        read_at(self.read(), path, offset, len)
    }

    /// Lists the direct children of a directory at this committed revision.
    ///
    /// # Errors
    /// Returns the same errors as [`StorageTx::list_dir`].
    pub fn list_dir(&self, path: &str) -> Result<Vec<OpfsEntry>, StorageError> {
        list_dir_in(self.read(), path)
    }

    /// Metadata for a path at this committed revision.
    ///
    /// # Errors
    /// Returns the same errors as [`StorageTx::stat`].
    pub fn stat(&self, path: &str) -> Result<Option<OpfsStat>, StorageError> {
        stat_in(self.read(), path)
    }
}

fn write_at(
    tx: &mut Transaction,
    path: &str,
    offset: u64,
    data: &[u8],
) -> Result<(), StorageError> {
    require_parent(&*tx, path)?;
    let key = path_key(path);
    let existing = match tx.get(&key) {
        Some(value) => file_payload(&value)?.to_vec(),
        None => Vec::new(),
    };
    let next = splice(&existing, offset, data)?;
    let mut stored = Vec::with_capacity(next.len() + 1);
    stored.push(FILE_TAG);
    stored.extend_from_slice(&next);
    tx.insert(&key, &stored)?;
    Ok(())
}

fn read_at(
    reader: &impl KvRead,
    path: &str,
    offset: u64,
    len: u64,
) -> Result<Option<Vec<u8>>, StorageError> {
    let path = canonical(path)?;
    let Some(value) = reader.load(&path_key(&path)) else {
        return Ok(None);
    };
    let data = file_payload(&value)?;
    Ok(Some(slice_at(data, offset, len)))
}

trait KvRead {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>>;
    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)>;
}

impl KvRead for Transaction {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

impl KvRead for Snapshot {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

fn list_dir_in(reader: &impl KvRead, path: &str) -> Result<Vec<OpfsEntry>, StorageError> {
    let dir = canonical_dir(path)?;
    if !dir.is_empty() {
        let value = reader.load(&path_key(&dir)).ok_or(StorageError::NotFound)?;
        if value.first() != Some(&DIR_TAG) {
            return Err(StorageError::NotAFile);
        }
    }
    let mut out = Vec::new();
    for (child, value) in entries(reader)? {
        let name_and_dir = match parent_path(&child) {
            Some(parent) if parent == dir => {
                let name = child
                    .rsplit_once('/')
                    .map_or_else(|| child.clone(), |(_, name)| name.to_owned());
                Some((name, value))
            }
            None if dir.is_empty() => Some((child.clone(), value)),
            _ => None,
        };
        let Some((name, value)) = name_and_dir else {
            continue;
        };
        let (is_directory, size) = match value.first() {
            Some(&DIR_TAG) => (true, 0),
            Some(&FILE_TAG) => (
                false,
                u64::try_from(value.len().saturating_sub(1)).map_err(|_| StorageError::TooLarge)?,
            ),
            _ => return Err(StorageError::Corrupt),
        };
        out.push(OpfsEntry {
            name,
            is_directory,
            size,
        });
    }
    out.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(out)
}

fn stat_in(reader: &impl KvRead, path: &str) -> Result<Option<OpfsStat>, StorageError> {
    if path == "/" {
        return Ok(Some(OpfsStat {
            is_directory: true,
            size: 0,
        }));
    }
    let path = canonical(path)?;
    let Some(value) = reader.load(&path_key(&path)) else {
        return Ok(None);
    };
    match value.first() {
        Some(&DIR_TAG) => Ok(Some(OpfsStat {
            is_directory: true,
            size: 0,
        })),
        Some(&FILE_TAG) => Ok(Some(OpfsStat {
            is_directory: false,
            size: u64::try_from(value.len().saturating_sub(1))
                .map_err(|_| StorageError::TooLarge)?,
        })),
        _ => Err(StorageError::Corrupt),
    }
}

fn splice(existing: &[u8], offset: u64, data: &[u8]) -> Result<Vec<u8>, StorageError> {
    let start = usize::try_from(offset).map_err(|_| StorageError::TooLarge)?;
    let end = start
        .checked_add(data.len())
        .ok_or(StorageError::TooLarge)?;
    let mut next = existing.to_vec();
    if end > next.len() {
        next.resize(end, 0);
    }
    let Some(slot) = next.get_mut(start..end) else {
        return Err(StorageError::TooLarge);
    };
    slot.copy_from_slice(data);
    Ok(next)
}

fn slice_at(data: &[u8], offset: u64, len: u64) -> Vec<u8> {
    let Some(start) = usize::try_from(offset).ok() else {
        return Vec::new();
    };
    if start >= data.len() {
        return Vec::new();
    }
    let wanted = usize::try_from(len).unwrap_or(usize::MAX);
    let end = start.saturating_add(wanted).min(data.len());
    data[start..end].to_vec()
}

fn file_payload(value: &[u8]) -> Result<&[u8], StorageError> {
    match value.split_first() {
        Some((&FILE_TAG, data)) => Ok(data),
        Some((&DIR_TAG, _)) => Err(StorageError::NotAFile),
        _ => Err(StorageError::Corrupt),
    }
}

fn require_parent(reader: &impl KvRead, path: &str) -> Result<(), StorageError> {
    let Some(parent) = parent_path(path) else {
        return Ok(());
    };
    match reader.load(&path_key(parent)) {
        Some(value) if value.first() == Some(&DIR_TAG) => Ok(()),
        Some(_) => Err(StorageError::InvalidPath),
        None => Err(StorageError::NotFound),
    }
}

fn entries(reader: &impl KvRead) -> Result<Vec<(String, Vec<u8>)>, StorageError> {
    let prefix = vec![TAG_OPFS];
    let mut out = Vec::new();
    for (key, value) in reader.prefix(&prefix) {
        let parts = codec::rest_parts(&key, TAG_OPFS).ok_or(StorageError::Corrupt)?;
        let path = parts.first().ok_or(StorageError::Corrupt)?;
        let path = std::str::from_utf8(path)
            .map_err(|_| StorageError::Corrupt)?
            .to_owned();
        out.push((path, value));
    }
    Ok(out)
}

fn path_key(path: &str) -> Vec<u8> {
    codec::key_with(TAG_OPFS, &[path.as_bytes()])
}

fn canonical(path: &str) -> Result<String, StorageError> {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.is_empty() || path.ends_with('/') {
        return Err(StorageError::InvalidPath);
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.as_bytes().contains(&0) {
            return Err(StorageError::InvalidPath);
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn canonical_dir(path: &str) -> Result<String, StorageError> {
    if path == "/" {
        return Ok(String::new());
    }
    canonical(path)
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn nested(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;
    use crate::{Partition, TxMode};

    #[test]
    fn files_pad_holes_and_quota_keeps_the_previous_bytes() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(2), 4_096);
        let mut tx = partition.begin(TxMode::ReadWrite);
        assert!(matches!(
            tx.write_file("../x", 0, b"no"),
            Err(StorageError::InvalidPath)
        ));
        tx.write_file("a.txt", 2, b"xy")?;
        assert_eq!(tx.read_file("a.txt", 0, 10)?, Some(b"\0\0xy".to_vec()));
        assert_eq!(tx.read_file("a.txt", 3, 10)?, Some(b"y".to_vec()));
        assert_eq!(tx.read_file("a.txt", 9, 1)?, Some(Vec::new()));
        tx.create_dir("docs")?;
        tx.write_file("docs/a.txt", 0, b"hi")?;
        let handle = tx.open_sync("docs/a.txt")?;
        assert!(matches!(
            tx.open_sync("docs/a.txt"),
            Err(StorageError::Busy)
        ));
        tx.write_sync(handle, 2, b"!")?;
        assert_eq!(tx.read_sync(handle, 0, 8)?, Some(b"hi!".to_vec()));
        assert!(matches!(
            tx.remove_file("docs/a.txt"),
            Err(StorageError::Busy)
        ));
        tx.close_sync(handle)?;
        assert!(matches!(tx.remove_dir("docs"), Err(StorageError::NotEmpty)));

        let used = tx.used();
        let huge = tx.write_file("docs/a.txt", 0, &vec![1; 8_000]);
        assert!(matches!(huge, Err(StorageError::QuotaExceeded { .. })));
        assert_eq!(tx.used(), used);
        assert_eq!(tx.read_file("docs/a.txt", 0, 8)?, Some(b"hi!".to_vec()));

        tx.remove_file("docs/a.txt")?;
        tx.remove_dir("docs")?;
        assert_eq!(tx.read_file("docs/a.txt", 0, 1)?, None);
        partition.commit(tx)?;
        Ok(())
    }

    #[test]
    fn directory_listing_stat_and_sync_truncate_follow_file_system_rules()
    -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(5), 4_096);
        let mut tx = partition.begin(TxMode::ReadWrite);
        assert_eq!(
            tx.stat("/")?,
            Some(OpfsStat {
                is_directory: true,
                size: 0
            })
        );
        assert_eq!(tx.stat("missing")?, None);
        tx.create_dir("docs")?;
        tx.create_dir("docs/sub")?;
        tx.write_file("docs/a.txt", 0, b"hello")?;
        tx.write_file("root.txt", 0, b"xy")?;
        let root = tx.list_dir("/")?;
        assert_eq!(
            root,
            vec![
                OpfsEntry {
                    name: "docs".to_owned(),
                    is_directory: true,
                    size: 0,
                },
                OpfsEntry {
                    name: "root.txt".to_owned(),
                    is_directory: false,
                    size: 2,
                },
            ]
        );
        let docs = tx.list_dir("docs")?;
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].name, "a.txt");
        assert_eq!(docs[0].size, 5);
        assert_eq!(docs[1].name, "sub");
        assert_eq!(tx.list_dir("docs/sub")?, Vec::new());
        assert_eq!(tx.list_dir("docs/a.txt"), Err(StorageError::NotAFile));
        assert_eq!(tx.list_dir("missing"), Err(StorageError::NotFound));

        let handle = tx.open_sync("docs/a.txt")?;
        assert_eq!(tx.size_sync(handle)?, 5);
        tx.flush_sync(handle)?;
        tx.truncate_sync(handle, 8)?;
        assert_eq!(tx.size_sync(handle)?, 8);
        assert_eq!(tx.read_sync(handle, 0, 16)?, Some(b"hello\0\0\0".to_vec()));
        tx.truncate_sync(handle, 2)?;
        assert_eq!(tx.read_sync(handle, 0, 16)?, Some(b"he".to_vec()));
        // Quota failure keeps the previous bytes and the lock.
        let used = tx.used();
        assert!(matches!(
            tx.truncate_sync(handle, 20_000),
            Err(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(tx.used(), used);
        assert_eq!(tx.size_sync(handle)?, 2);
        tx.close_sync(handle)?;
        assert_eq!(tx.size_sync(handle), Err(StorageError::NotFound));
        partition.commit(tx)?;
        let snapshot = partition.snapshot();
        assert_eq!(snapshot.stat("docs/a.txt")?.map(|stat| stat.size), Some(2));
        assert_eq!(snapshot.list_dir("docs")?.len(), 2);
        Ok(())
    }
}
