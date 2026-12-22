//! Checksummed external blob files for values over 4 KiB (and oversized keys).
//!
//! Blobs live under `blobs/{bucket:02x}/{id:016x}.blob` so no single directory
//! grows unboundedly. Writes land in a `.tmp` sibling and are atomically renamed
//! into place, so a crash never leaves a torn blob at its final name.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::KvError;
use crate::checksum::{crc32c, crc32c_parts};

pub(crate) const BLOB_THRESHOLD: usize = 4_096;
pub(crate) const MAX_INLINE_KEY_BYTES: usize = 1_024;
pub(crate) const BLOB_REF_LEN: usize = 20;

const BLOB_DIR: &str = "blobs";
const BLOB_MAGIC: &[u8; 4] = b"AEBF";
const BLOB_HEADER_LEN: usize = 4 + 8 + 8;

/// Reference to an immutable external blob file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlobRef {
    pub id: u64,
    pub len: u64,
    pub crc32c: u32,
}

impl BlobRef {
    pub(crate) fn encode(self) -> [u8; BLOB_REF_LEN] {
        let mut out = [0u8; BLOB_REF_LEN];
        out[0..8].copy_from_slice(&self.id.to_le_bytes());
        out[8..16].copy_from_slice(&self.len.to_le_bytes());
        out[16..20].copy_from_slice(&self.crc32c.to_le_bytes());
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, KvError> {
        if bytes.len() != BLOB_REF_LEN {
            return Err(KvError::Corrupt);
        }
        let id = u64::from_le_bytes(
            bytes
                .get(0..8)
                .ok_or(KvError::Corrupt)?
                .try_into()
                .map_err(|_| KvError::Corrupt)?,
        );
        let len = u64::from_le_bytes(
            bytes
                .get(8..16)
                .ok_or(KvError::Corrupt)?
                .try_into()
                .map_err(|_| KvError::Corrupt)?,
        );
        let crc = u32::from_le_bytes(
            bytes
                .get(16..20)
                .ok_or(KvError::Corrupt)?
                .try_into()
                .map_err(|_| KvError::Corrupt)?,
        );
        if id == 0 {
            return Err(KvError::Corrupt);
        }
        Ok(Self {
            id,
            len,
            crc32c: crc,
        })
    }
}

pub(crate) fn blob_bucket_dir(store_dir: &Path, id: u64) -> PathBuf {
    store_dir.join(BLOB_DIR).join(format!("{:02x}", id & 0xff))
}

pub(crate) fn blob_path(store_dir: &Path, id: u64) -> PathBuf {
    blob_bucket_dir(store_dir, id).join(format!("{id:016x}.blob"))
}

pub(crate) fn write_blob(
    store_dir: &Path,
    id: u64,
    bytes: &[u8],
    strict_sync: bool,
) -> Result<BlobRef, KvError> {
    let len = u64::try_from(bytes.len()).map_err(|_| KvError::LengthOverflow)?;
    let bucket_dir = blob_bucket_dir(store_dir, id);
    let created_bucket = !bucket_dir.exists();
    if created_bucket {
        fs::create_dir_all(&bucket_dir).map_err(|error| io_error(&error))?;
    }

    let final_path = bucket_dir.join(format!("{id:016x}.blob"));
    let tmp_path = bucket_dir.join(format!("{id:016x}.blob.tmp"));

    let mut header = [0u8; BLOB_HEADER_LEN];
    header[0..4].copy_from_slice(BLOB_MAGIC);
    header[4..12].copy_from_slice(&id.to_le_bytes());
    header[12..20].copy_from_slice(&len.to_le_bytes());
    let file_crc = crc32c_parts(&[&header, bytes]);
    let data_crc = crc32c(bytes);

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|error| io_error(&error))?;
    file.write_all(&header).map_err(|error| io_error(&error))?;
    file.write_all(bytes).map_err(|error| io_error(&error))?;
    file.write_all(&file_crc.to_le_bytes())
        .map_err(|error| io_error(&error))?;
    if strict_sync {
        file.sync_data().map_err(|error| io_error(&error))?;
    }
    drop(file);

    fs::rename(&tmp_path, &final_path).map_err(|error| io_error(&error))?;
    if strict_sync {
        sync_dir(&bucket_dir)?;
        if created_bucket {
            let blobs_root = store_dir.join(BLOB_DIR);
            sync_dir(&blobs_root)?;
        }
    }
    Ok(BlobRef {
        id,
        len,
        crc32c: data_crc,
    })
}

pub(crate) fn read_blob(store_dir: &Path, blob_ref: BlobRef) -> Result<Vec<u8>, KvError> {
    let path = blob_path(store_dir, blob_ref.id);
    let raw = fs::read(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            KvError::Corrupt
        } else {
            io_error(&error)
        }
    })?;
    let expected_data_len = usize::try_from(blob_ref.len).map_err(|_| KvError::Corrupt)?;
    let expected_total = BLOB_HEADER_LEN
        .checked_add(expected_data_len)
        .and_then(|n| n.checked_add(4))
        .ok_or(KvError::Corrupt)?;
    if raw.len() != expected_total {
        return Err(KvError::Corrupt);
    }
    let header = raw.get(0..BLOB_HEADER_LEN).ok_or(KvError::Corrupt)?;
    let data = raw
        .get(BLOB_HEADER_LEN..BLOB_HEADER_LEN + expected_data_len)
        .ok_or(KvError::Corrupt)?;
    let tail = raw
        .get(BLOB_HEADER_LEN + expected_data_len..expected_total)
        .ok_or(KvError::Corrupt)?;
    if header.get(0..4) != Some(BLOB_MAGIC.as_slice()) {
        return Err(KvError::Corrupt);
    }
    let stored_id = u64::from_le_bytes(
        header
            .get(4..12)
            .ok_or(KvError::Corrupt)?
            .try_into()
            .map_err(|_| KvError::Corrupt)?,
    );
    let stored_len = u64::from_le_bytes(
        header
            .get(12..20)
            .ok_or(KvError::Corrupt)?
            .try_into()
            .map_err(|_| KvError::Corrupt)?,
    );
    let stored_crc = u32::from_le_bytes(tail.try_into().map_err(|_| KvError::Corrupt)?);
    if stored_id != blob_ref.id || stored_len != blob_ref.len {
        return Err(KvError::Corrupt);
    }
    if stored_crc != crc32c_parts(&[header, data]) {
        return Err(KvError::Corrupt);
    }
    if crc32c(data) != blob_ref.crc32c {
        return Err(KvError::Corrupt);
    }
    Ok(data.to_vec())
}

pub(crate) fn verify_blob(store_dir: &Path, blob_ref: BlobRef) -> Result<bool, KvError> {
    match read_blob(store_dir, blob_ref) {
        Ok(_) => Ok(true),
        Err(KvError::Corrupt) => Ok(false),
        Err(other) => Err(other),
    }
}

pub(crate) fn remove_blob(store_dir: &Path, id: u64) -> Result<(), KvError> {
    let path = blob_path(store_dir, id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(&error)),
    }
}

pub(crate) fn sync_blob_files(store_dir: &Path, ids: &[u64]) -> Result<(), KvError> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut synced_buckets = [false; 256];
    for &id in ids {
        let path = blob_path(store_dir, id);
        let file = File::open(&path).map_err(|error| io_error(&error))?;
        file.sync_data().map_err(|error| io_error(&error))?;
        let bucket = usize::try_from(id & 0xff).unwrap_or(0);
        if !synced_buckets[bucket] {
            let bucket_dir = blob_bucket_dir(store_dir, id);
            if bucket_dir.is_dir() {
                sync_dir(&bucket_dir)?;
            }
            synced_buckets[bucket] = true;
        }
    }
    let blobs_root = store_dir.join(BLOB_DIR);
    if blobs_root.is_dir() {
        sync_dir(&blobs_root)?;
    }
    Ok(())
}

pub(crate) fn cleanup_temp_blobs(store_dir: &Path) -> Result<(), KvError> {
    let root = store_dir.join(BLOB_DIR);
    if !root.is_dir() {
        return Ok(());
    }
    for bucket_entry in fs::read_dir(&root).map_err(|error| io_error(&error))? {
        let bucket_entry = bucket_entry.map_err(|error| io_error(&error))?;
        let bucket_path = bucket_entry.path();
        if !bucket_path.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&bucket_path).map_err(|error| io_error(&error))? {
            let entry = entry.map_err(|error| io_error(&error))?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<(), KvError> {
    let file = File::open(dir).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn io_error(error: &io::Error) -> KvError {
    KvError::Io(error.to_string())
}
