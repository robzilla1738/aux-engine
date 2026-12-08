//! Disk image of one committed storage partition.
//!
//! A commit returns only after the new revision file and the head file have
//! been `fsync`ed and renamed into place. The previous revision file stays
//! until that head update finishes, so a crash keeps the last durable revision.
//! A leftover `*.tmp` file is not a revision. A head that points at a truncated
//! or checksum-mismatched file is corrupt, not an empty partition.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use ae_base::StoragePartitionId;

use crate::{Partition, StorageError, StorageTx, TxMode};

const META_MAGIC: &[u8] = b"AEPM";
const HEAD_MAGIC: &[u8] = b"AEHD";
const REV_MAGIC: &[u8] = b"AEKV";
const VERSION: u8 = 1;

type Pairs = Vec<(Vec<u8>, Vec<u8>)>;

/// A partition whose committed revisions survive process exit.
#[derive(Debug)]
pub struct DurablePartition {
    directory: PathBuf,
    partition: Partition,
    persisted: u64,
}

impl DurablePartition {
    /// Creates an empty durable partition. Fails when `directory` already has a meta file.
    ///
    /// # Errors
    /// Returns [`StorageError::AlreadyExists`], [`StorageError::Io`], or a meta encode error.
    pub fn create(
        directory: &Path,
        id: StoragePartitionId,
        quota: u64,
    ) -> Result<Self, StorageError> {
        fs::create_dir_all(directory).map_err(|error| io_error(&error))?;
        let meta = directory.join("meta");
        if meta.exists() {
            return Err(StorageError::AlreadyExists);
        }
        let partition = Partition::new(id, quota);
        let durable = Self {
            directory: directory.to_path_buf(),
            partition,
            persisted: 0,
        };
        durable.write_meta()?;
        durable.write_head(0)?;
        Ok(durable)
    }

    /// Loads the durable head revision.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] when the directory has no meta file,
    /// [`StorageError::Corrupt`] when the head or revision image is damaged,
    /// and [`StorageError::Io`] when the directory cannot be read.
    pub fn open(directory: &Path) -> Result<Self, StorageError> {
        let (id, quota) = read_meta(directory)?;
        let revision = read_head(directory)?;
        let pairs = if revision == 0 {
            Vec::new()
        } else {
            read_revision(directory, revision)?
        };
        let partition = Partition::restore(id, quota, revision, pairs)?;
        remove_temporaries(directory)?;
        Ok(Self {
            directory: directory.to_path_buf(),
            partition,
            persisted: revision,
        })
    }

    /// Partition identifier stored in the meta file.
    #[must_use]
    pub const fn id(&self) -> StoragePartitionId {
        self.partition.id()
    }

    /// Hard cap stored in the meta file.
    #[must_use]
    pub const fn quota(&self) -> u64 {
        self.partition.quota()
    }

    /// Committed revision, including a commit whose disk write has not finished.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.partition.revision()
    }

    /// Encoded bytes in the committed revision.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.partition.used()
    }

    /// Overlay of the committed revision.
    #[must_use]
    pub fn begin(&self, mode: TxMode) -> StorageTx {
        self.partition.begin(mode)
    }

    /// Publishes `transaction`, then makes that revision durable.
    ///
    /// A disk error leaves the revision visible in this process. [`Self::sync`]
    /// writes it again. The previous head remains on disk until the new head
    /// is renamed into place.
    ///
    /// # Errors
    /// Returns the commit error, or [`StorageError::Io`] when the image cannot
    /// be made durable.
    pub fn commit(&mut self, transaction: StorageTx) -> Result<u64, StorageError> {
        let revision = self.partition.commit(transaction)?;
        if revision != self.persisted {
            self.write_current(revision)?;
        }
        Ok(revision)
    }

    /// Retries the durable write of the current revision.
    ///
    /// # Errors
    /// Returns [`StorageError::Io`] or [`StorageError::Corrupt`].
    pub fn sync(&mut self) -> Result<(), StorageError> {
        if self.partition.revision() != self.persisted {
            self.write_current(self.partition.revision())?;
        }
        Ok(())
    }

    fn write_current(&mut self, revision: u64) -> Result<(), StorageError> {
        if revision > 0 {
            write_revision(
                &self.directory,
                revision,
                &self.partition.snapshot().pairs(),
            )?;
        }
        self.write_head(revision)?;
        remove_other_revisions(&self.directory, revision)?;
        self.persisted = revision;
        Ok(())
    }

    fn write_meta(&self) -> Result<(), StorageError> {
        let mut body = Vec::new();
        body.extend_from_slice(META_MAGIC);
        body.push(VERSION);
        body.extend_from_slice(&self.partition.id().raw().to_be_bytes());
        body.extend_from_slice(&self.partition.quota().to_be_bytes());
        atomic_write(&self.directory, "meta", &seal(body))
    }

    fn write_head(&self, revision: u64) -> Result<(), StorageError> {
        let mut body = Vec::new();
        body.extend_from_slice(HEAD_MAGIC);
        body.push(VERSION);
        body.extend_from_slice(&revision.to_be_bytes());
        atomic_write(&self.directory, "head", &seal(body))
    }
}

fn read_meta(directory: &Path) -> Result<(StoragePartitionId, u64), StorageError> {
    let bytes = unseal(&read_file(&directory.join("meta"))?)?;
    if bytes.first_chunk::<4>() != Some(b"AEPM") || bytes.get(4) != Some(&VERSION) {
        return Err(StorageError::Corrupt);
    }
    let id = read_u64(bytes.get(5..13).ok_or(StorageError::Corrupt)?)?;
    let quota = read_u64(bytes.get(13..21).ok_or(StorageError::Corrupt)?)?;
    if bytes.len() != 21 {
        return Err(StorageError::Corrupt);
    }
    Ok((StoragePartitionId::new(id), quota))
}

fn read_head(directory: &Path) -> Result<u64, StorageError> {
    let bytes = unseal(&read_file(&directory.join("head"))?)?;
    if bytes.first_chunk::<4>() != Some(b"AEHD") || bytes.get(4) != Some(&VERSION) {
        return Err(StorageError::Corrupt);
    }
    let revision = read_u64(bytes.get(5..13).ok_or(StorageError::Corrupt)?)?;
    if bytes.len() != 13 {
        return Err(StorageError::Corrupt);
    }
    Ok(revision)
}

fn read_revision(directory: &Path, revision: u64) -> Result<Pairs, StorageError> {
    let bytes = unseal(&read_file(&directory.join(revision_name(revision)))?)?;
    if bytes.first_chunk::<4>() != Some(b"AEKV") || bytes.get(4) != Some(&VERSION) {
        return Err(StorageError::Corrupt);
    }
    let stored = read_u64(bytes.get(5..13).ok_or(StorageError::Corrupt)?)?;
    if stored != revision {
        return Err(StorageError::Corrupt);
    }
    let count = read_u64(bytes.get(13..21).ok_or(StorageError::Corrupt)?)?;
    let mut rest = bytes.get(21..).ok_or(StorageError::Corrupt)?;
    let mut pairs = Vec::new();
    for _ in 0..count {
        let (key, next) = read_blob(rest)?;
        let (value, next) = read_blob(next)?;
        pairs.push((key, value));
        rest = next;
    }
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(pairs)
}

fn write_revision(directory: &Path, revision: u64, pairs: &Pairs) -> Result<(), StorageError> {
    let mut body = Vec::new();
    body.extend_from_slice(REV_MAGIC);
    body.push(VERSION);
    body.extend_from_slice(&revision.to_be_bytes());
    let count = u64::try_from(pairs.len()).map_err(|_| StorageError::TooLarge)?;
    body.extend_from_slice(&count.to_be_bytes());
    for (key, value) in pairs {
        write_blob(&mut body, key)?;
        write_blob(&mut body, value)?;
    }
    atomic_write(directory, &revision_name(revision), &seal(body))
}

fn atomic_write(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    let temporary = directory.join(format!("{name}.tmp"));
    let finished = directory.join(name);
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)
            .map_err(|error| io_error(&error))?;
        file.write_all(bytes).map_err(|error| io_error(&error))?;
        file.sync_all().map_err(|error| io_error(&error))?;
    }
    fs::rename(&temporary, &finished).map_err(|error| io_error(&error))?;
    sync_directory(directory)
}

fn sync_directory(directory: &Path) -> Result<(), StorageError> {
    let file = File::open(directory).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn remove_temporaries(directory: &Path) -> Result<(), StorageError> {
    for name in file_names(directory)? {
        if is_temporary(&name) {
            fs::remove_file(directory.join(name)).map_err(|error| io_error(&error))?;
        }
    }
    Ok(())
}

fn remove_other_revisions(directory: &Path, revision: u64) -> Result<(), StorageError> {
    let current = revision_name(revision);
    for name in file_names(directory)? {
        if name.starts_with("rev-") && name != current && !is_temporary(&name) {
            fs::remove_file(directory.join(name)).map_err(|error| io_error(&error))?;
        }
    }
    Ok(())
}

fn file_names(directory: &Path) -> Result<Vec<String>, StorageError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory).map_err(|error| io_error(&error))? {
        let entry = entry.map_err(|error| io_error(&error))?;
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn is_temporary(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("tmp"))
}

fn revision_name(revision: u64) -> String {
    format!("rev-{revision:016x}")
}

fn seal(mut body: Vec<u8>) -> Vec<u8> {
    let checksum = crc32(&body);
    body.extend_from_slice(&checksum.to_be_bytes());
    body
}

fn unseal(bytes: &[u8]) -> Result<Vec<u8>, StorageError> {
    let Some((body, tail)) = bytes.split_at_checked(bytes.len().saturating_sub(4)) else {
        return Err(StorageError::Corrupt);
    };
    if tail.len() != 4 || body.len() < 4 {
        return Err(StorageError::Corrupt);
    }
    let stored = u32::from_be_bytes(tail.try_into().map_err(|_| StorageError::Corrupt)?);
    if stored != crc32(body) {
        return Err(StorageError::Corrupt);
    }
    Ok(body.to_vec())
}

fn read_file(path: &Path) -> Result<Vec<u8>, StorageError> {
    fs::read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            StorageError::NotFound
        } else {
            io_error(&error)
        }
    })
}

fn read_u64(bytes: &[u8]) -> Result<u64, StorageError> {
    let bytes: [u8; 8] = bytes.try_into().map_err(|_| StorageError::Corrupt)?;
    Ok(u64::from_be_bytes(bytes))
}

fn read_blob(bytes: &[u8]) -> Result<(Vec<u8>, &[u8]), StorageError> {
    let len_bytes: [u8; 4] = bytes
        .get(..4)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    let len = usize::try_from(u32::from_be_bytes(len_bytes)).map_err(|_| StorageError::Corrupt)?;
    let rest = bytes.get(4..).ok_or(StorageError::Corrupt)?;
    let (blob, tail) = rest.split_at_checked(len).ok_or(StorageError::Corrupt)?;
    Ok((blob.to_vec(), tail))
}

fn write_blob(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), StorageError> {
    let len = u32::try_from(bytes.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn io_error(error: &std::io::Error) -> StorageError {
    StorageError::Io(error.to_string())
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

    use ae_base::StoragePartitionId;

    use super::DurablePartition;
    use crate::{StorageError, TxMode};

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
                "ae-storage-durable-{}-{}-{ticks}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn committed_records_survive_reopen_and_uncommitted_ones_do_not() -> Result<(), StorageError> {
        let directory = TempDir::new();
        let durable = DurablePartition::create(&directory.path, StoragePartitionId::new(7), 8_192)?;
        let mut transaction = durable.begin(TxMode::ReadWrite);
        transaction.create_database("books")?;
        transaction.create_store("books", "shelf", &[])?;
        transaction.put_record("books", "shelf", b"a", b"first", &[])?;
        drop(transaction);
        drop(durable);
        let reopened = DurablePartition::open(&directory.path)?;
        assert_eq!(reopened.revision(), 0);
        assert_eq!(reopened.id().raw(), 7);

        let mut durable = DurablePartition::create(
            &directory.path.join("kept"),
            StoragePartitionId::new(7),
            8_192,
        )?;
        let mut transaction = durable.begin(TxMode::ReadWrite);
        transaction.create_database("books")?;
        transaction.create_store("books", "shelf", &[])?;
        transaction.put_record("books", "shelf", b"a", b"first", &[])?;
        durable.commit(transaction)?;
        let mut transaction = durable.begin(TxMode::ReadWrite);
        transaction.put_record("books", "shelf", b"a", b"second", &[])?;
        transaction.put_record("books", "shelf", b"b", b"", &[])?;
        let revision = durable.commit(transaction)?;
        drop(durable);

        let opened = DurablePartition::open(&directory.path.join("kept"))?;
        assert_eq!(opened.revision(), revision);
        assert_eq!(opened.quota(), 8_192);
        let transaction = opened.begin(TxMode::ReadOnly);
        assert_eq!(
            transaction.get_record("books", "shelf", b"a")?,
            Some(b"second".to_vec())
        );
        assert_eq!(
            transaction.get_record("books", "shelf", b"b")?,
            Some(Vec::new())
        );
        fs::write(opened_tmp(&directory.path.join("kept")), b"torn")
            .map_err(|error| StorageError::Io(error.to_string()))?;
        let still = DurablePartition::open(&directory.path.join("kept"))?;
        assert_eq!(
            still
                .begin(TxMode::ReadOnly)
                .get_record("books", "shelf", b"a")?,
            Some(b"second".to_vec())
        );
        let image = directory
            .path
            .join("kept")
            .join(format!("rev-{revision:016x}"));
        let mut bytes = fs::read(&image).map_err(|error| StorageError::Io(error.to_string()))?;
        if let Some(byte) = bytes.last_mut() {
            *byte ^= 0xff;
        }
        fs::write(&image, bytes).map_err(|error| StorageError::Io(error.to_string()))?;
        assert!(matches!(
            DurablePartition::open(&directory.path.join("kept")),
            Err(StorageError::Corrupt)
        ));
        Ok(())
    }

    fn opened_tmp(directory: &std::path::Path) -> PathBuf {
        directory.join("rev-0000000000000099.tmp")
    }
}
