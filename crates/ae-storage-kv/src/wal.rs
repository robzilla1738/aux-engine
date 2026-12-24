//! Segmented checksummed write-ahead log (`wal-{segment:016x}.log`).
//!
//! Each frame carries one committed transaction's write set only, tagged with
//! `store_id` and monotonic `revision`, sealed with CRC32C. A truncated or
//! checksum-mismatched tail frame stops replay and is truncated cleanly.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::KvError;
use crate::blob::{BLOB_REF_LEN, BlobRef, verify_blob};
use crate::checksum::crc32c;

const FRAME_MAGIC: &[u8; 4] = b"AEW2";
const FRAME_HEADER_LEN: usize = 4 + 8 + 8 + 4;
const OP_DELETE: u8 = 0;
const OP_PUT_INLINE: u8 = 1;
const OP_PUT_BLOB: u8 = 2;

/// One durable mutation recorded inside a WAL frame.
#[derive(Debug, Clone)]
pub(crate) enum WalOp {
    Delete(Vec<u8>),
    PutInline(Vec<u8>, Vec<u8>),
    PutBlob(Vec<u8>, BlobRef),
}

/// Decoded WAL frame for a single revision.
#[derive(Debug)]
pub(crate) struct WalFrame {
    pub revision: u64,
    pub ops: Vec<WalOp>,
}

/// Append-only segmented WAL writer keeping the active segment file open.
#[derive(Debug)]
pub(crate) struct WalWriter {
    dir: PathBuf,
    store_id: u64,
    segment_id: u64,
    segment_max_bytes: u64,
    file: File,
    len: u64,
    scratch: Vec<u8>,
}

impl WalWriter {
    pub(crate) fn open_segment(
        dir: &Path,
        store_id: u64,
        segment_id: u64,
        segment_max_bytes: u64,
    ) -> Result<Self, KvError> {
        let path = segment_path(dir, segment_id);
        let file = OpenOptions::new()
            .read(true)
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| io_error(&error))?;
        let len = file.metadata().map_err(|error| io_error(&error))?.len();
        Ok(Self {
            dir: dir.to_path_buf(),
            store_id,
            segment_id,
            segment_max_bytes: segment_max_bytes.max(4_096),
            file,
            len,
            scratch: Vec::with_capacity(1_024),
        })
    }

    pub(crate) const fn segment_id(&self) -> u64 {
        self.segment_id
    }

    /// Encodes `ops` as one checksummed frame appended into `self.scratch`.
    pub(crate) fn clear_batch(&mut self) {
        self.scratch.clear();
    }

    pub(crate) fn reserve_batch(&mut self, additional: usize) {
        self.scratch.reserve(additional);
    }

    pub(crate) fn encode_into_batch(
        &mut self,
        revision: u64,
        ops: &[WalOp],
    ) -> Result<(), KvError> {
        encode_frame(&mut self.scratch, self.store_id, revision, ops)
    }

    /// Flushes the encoded batch with a single `write_all` (and optional `sync_data`).
    pub(crate) fn flush_batch(&mut self, strict_sync: bool) -> Result<(), KvError> {
        if self.scratch.is_empty() {
            return Ok(());
        }
        let batch_len = u64::try_from(self.scratch.len()).map_err(|_| KvError::LengthOverflow)?;
        if let Err(error) = self.file.write_all(&self.scratch) {
            // Rewind partial write so future appends stay aligned.
            let _ = self.file.set_len(self.len);
            let _ = self.file.seek(SeekFrom::End(0));
            return Err(io_error(&error));
        }
        self.len = self.len.saturating_add(batch_len);
        if strict_sync {
            self.file.sync_data().map_err(|error| io_error(&error))?;
        }
        self.scratch.clear();
        Ok(())
    }

    /// Rotates to the next segment file when the active segment hits the size cap.
    pub(crate) fn maybe_rotate(&mut self, strict_sync: bool) -> Result<(), KvError> {
        if self.len < self.segment_max_bytes {
            return Ok(());
        }
        self.rotate(strict_sync)
    }

    pub(crate) fn rotate(&mut self, strict_sync: bool) -> Result<(), KvError> {
        if strict_sync {
            self.file.sync_data().map_err(|error| io_error(&error))?;
        }
        let next_id = self
            .segment_id
            .checked_add(1)
            .ok_or(KvError::LengthOverflow)?;
        let path = segment_path(&self.dir, next_id);
        let file = OpenOptions::new()
            .read(true)
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| io_error(&error))?;
        file.set_len(0).map_err(|error| io_error(&error))?;
        if strict_sync {
            file.sync_data().map_err(|error| io_error(&error))?;
            sync_dir(&self.dir)?;
        }
        self.file = file;
        self.segment_id = next_id;
        self.len = 0;
        Ok(())
    }

    /// Resets the current segment to empty after a full checkpoint covered all
    /// revisions, avoiding creating extra files when idle.
    pub(crate) fn reset_empty(&mut self) -> Result<(), KvError> {
        self.file.set_len(0).map_err(|error| io_error(&error))?;
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|error| io_error(&error))?;
        self.file.sync_data().map_err(|error| io_error(&error))?;
        self.len = 0;
        Ok(())
    }

    pub(crate) fn sync(&self) -> Result<(), KvError> {
        self.file.sync_data().map_err(|error| io_error(&error))
    }
}

pub(crate) fn segment_path(dir: &Path, segment_id: u64) -> PathBuf {
    dir.join(format!("wal-{segment_id:016x}.log"))
}

pub(crate) fn list_segments(dir: &Path) -> Result<Vec<u64>, KvError> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| io_error(&error))? {
        let entry = entry.map_err(|error| io_error(&error))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(hex) = name
            .strip_prefix("wal-")
            .and_then(|rest| rest.strip_suffix(".log"))
            && hex.len() == 16
            && let Ok(id) = u64::from_str_radix(hex, 16)
        {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

pub(crate) fn total_wal_bytes(dir: &Path) -> Result<u64, KvError> {
    let mut total = 0u64;
    for id in list_segments(dir)? {
        let len = fs::metadata(segment_path(dir, id))
            .map_err(|error| io_error(&error))?
            .len();
        total = total.saturating_add(len);
    }
    Ok(total)
}

pub(crate) fn remove_segments_before(dir: &Path, keep_from_segment: u64) -> Result<(), KvError> {
    for id in list_segments(dir)? {
        if id < keep_from_segment {
            let path = segment_path(dir, id);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_error(&error)),
            }
        }
    }
    Ok(())
}

/// Streams valid WAL frames after `checkpoint_rev` in ascending segment order,
/// truncating a torn tail frame only in the final non-empty segment (later
/// empty segments are removed). An incomplete or invalid record followed by a
/// non-empty segment is reported as [`KvError::Corrupt`], not silently
/// truncated: rotation only starts a new segment after the previous frame was
/// written in full, so later committed data cannot follow a torn record.
///
/// Returns `(active_segment_id, last_recovered_revision)`.
pub(crate) fn replay_segments(
    dir: &Path,
    store_id: u64,
    checkpoint_rev: u64,
    min_segment: u64,
    strict_sync: bool,
    mut on_frame: impl FnMut(WalFrame) -> Result<(), KvError>,
) -> Result<(u64, u64), KvError> {
    let segments = list_segments(dir)?;
    let mut expected_rev = checkpoint_rev;
    let mut last_segment = min_segment.max(1);
    let mut truncated_at: Option<usize> = None;

    for (seg_idx, &seg_id) in segments.iter().enumerate() {
        last_segment = seg_id;
        let path = segment_path(dir, seg_id);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| io_error(&error))?;
        let file_len = file.metadata().map_err(|error| io_error(&error))?.len();
        let mut offset = 0u64;
        let mut torn = false;

        while offset < file_len {
            let remaining = file_len - offset;
            let Some((frame, consumed)) = read_next_frame(&mut file, remaining, store_id)? else {
                torn = true;
                break;
            };
            if frame.revision <= expected_rev {
                offset = offset.saturating_add(consumed);
                continue;
            }
            let want = expected_rev.checked_add(1).ok_or(KvError::LengthOverflow)?;
            if frame.revision != want {
                return Err(KvError::Corrupt);
            }
            // A valid frame whose external blob is missing or fails its
            // checksum is damage, not a torn tail: report it instead of
            // silently dropping the transaction.
            for op in &frame.ops {
                if let WalOp::PutBlob(_, blob_ref) = op
                    && !verify_blob(dir, *blob_ref)?
                {
                    return Err(KvError::Corrupt);
                }
            }
            expected_rev = frame.revision;
            on_frame(frame)?;
            offset = offset.saturating_add(consumed);
        }

        if torn {
            // A later non-empty segment holds committed history: an
            // incomplete/invalid trailing record here is corruption, not a
            // torn append. Empty later segments come from a clean rotation.
            let mut later_non_empty = false;
            for &later_id in &segments[seg_idx + 1..] {
                let len = fs::metadata(segment_path(dir, later_id))
                    .map_err(|error| io_error(&error))?
                    .len();
                if len > 0 {
                    later_non_empty = true;
                    break;
                }
            }
            if later_non_empty {
                return Err(KvError::Corrupt);
            }
            file.set_len(offset).map_err(|error| io_error(&error))?;
            if strict_sync {
                file.sync_data().map_err(|error| io_error(&error))?;
            }
            truncated_at = Some(seg_idx);
            break;
        }
    }

    if let Some(torn_idx) = truncated_at {
        for &seg_id in segments.iter().skip(torn_idx + 1) {
            match fs::remove_file(segment_path(dir, seg_id)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_error(&error)),
            }
        }
    }

    Ok((last_segment, expected_rev))
}

fn encode_frame(
    out: &mut Vec<u8>,
    store_id: u64,
    revision: u64,
    ops: &[WalOp],
) -> Result<(), KvError> {
    let op_count = u32::try_from(ops.len()).map_err(|_| KvError::LengthOverflow)?;
    let start = out.len();
    out.extend_from_slice(FRAME_MAGIC);
    out.extend_from_slice(&store_id.to_le_bytes());
    out.extend_from_slice(&revision.to_le_bytes());
    let len_pos = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&op_count.to_le_bytes());

    for op in ops {
        match op {
            WalOp::Delete(key) => {
                out.push(OP_DELETE);
                write_bytes(out, key)?;
            }
            WalOp::PutInline(key, value) => {
                out.push(OP_PUT_INLINE);
                write_bytes(out, key)?;
                write_bytes(out, value)?;
            }
            WalOp::PutBlob(key, blob_ref) => {
                out.push(OP_PUT_BLOB);
                write_bytes(out, key)?;
                out.extend_from_slice(&blob_ref.encode());
            }
        }
    }

    let payload_len = out
        .len()
        .checked_sub(start + FRAME_HEADER_LEN)
        .ok_or(KvError::LengthOverflow)?;
    let payload_len_u32 = u32::try_from(payload_len).map_err(|_| KvError::LengthOverflow)?;
    out[len_pos..len_pos + 4].copy_from_slice(&payload_len_u32.to_le_bytes());
    let crc = crc32c(&out[start..]);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(())
}

fn read_next_frame(
    file: &mut File,
    remaining: u64,
    expected_store_id: u64,
) -> Result<Option<(WalFrame, u64)>, KvError> {
    let header_len = u64::try_from(FRAME_HEADER_LEN).map_err(|_| KvError::LengthOverflow)?;
    let min_frame = header_len.checked_add(4).ok_or(KvError::LengthOverflow)?;
    if remaining == 0 {
        return Ok(None);
    }
    if remaining < header_len {
        let prefix_len = usize::try_from(remaining).map_err(|_| KvError::Corrupt)?;
        let mut prefix = vec![0u8; prefix_len];
        file.read_exact(&mut prefix)
            .map_err(|error| io_error(&error))?;
        let magic_len = prefix_len.min(FRAME_MAGIC.len());
        if prefix.get(..magic_len) != Some(&FRAME_MAGIC[..magic_len]) {
            return Err(KvError::Corrupt);
        }
        return Ok(None);
    }
    let mut header = [0u8; FRAME_HEADER_LEN];
    file.read_exact(&mut header)
        .map_err(|error| io_error(&error))?;
    if header.get(0..4) != Some(FRAME_MAGIC.as_slice()) {
        return Err(KvError::Corrupt);
    }
    let store_id = u64::from_le_bytes(
        header
            .get(4..12)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(KvError::Corrupt)?,
    );
    if store_id != expected_store_id {
        return Err(KvError::Corrupt);
    }
    let revision = u64::from_le_bytes(
        header
            .get(12..20)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(KvError::Corrupt)?,
    );
    if revision == 0 {
        return Err(KvError::Corrupt);
    }
    let payload_len_u32 = u32::from_le_bytes(
        header
            .get(20..24)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(KvError::Corrupt)?,
    );
    if payload_len_u32 < 4 {
        return Err(KvError::Corrupt);
    }
    let payload_len = usize::try_from(payload_len_u32).map_err(|_| KvError::Corrupt)?;
    let total_u64 = min_frame
        .checked_add(u64::from(payload_len_u32))
        .ok_or(KvError::LengthOverflow)?;
    if remaining < total_u64 {
        // A record that stops at the end of the segment is a torn trailing
        // write unless complete valid frames follow inside those bytes (which
        // means a damaged length field rather than a short write).
        let tail_len = usize::try_from(remaining - header_len).map_err(|_| KvError::Corrupt)?;
        let mut tail = vec![0u8; tail_len];
        file.read_exact(&mut tail)
            .map_err(|error| io_error(&error))?;
        let mut search = 0usize;
        while let Some(offset) = tail.get(search..).and_then(|rest| {
            rest.windows(FRAME_MAGIC.len())
                .position(|bytes| bytes == FRAME_MAGIC)
        }) {
            let start = search.saturating_add(offset);
            if valid_frame_at(&tail, start, expected_store_id) {
                return Err(KvError::Corrupt);
            }
            search = start.saturating_add(1);
        }
        return Ok(None);
    }

    let mut payload_and_crc = vec![0u8; payload_len + 4];
    file.read_exact(&mut payload_and_crc)
        .map_err(|error| io_error(&error))?;
    let payload = payload_and_crc.get(..payload_len).ok_or(KvError::Corrupt)?;
    let stored_crc = u32::from_le_bytes(
        payload_and_crc
            .get(payload_len..)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(KvError::Corrupt)?,
    );
    let computed_crc = crate::checksum::crc32c_parts(&[&header, payload]);
    if stored_crc != computed_crc {
        return Err(KvError::Corrupt);
    }
    let ops = parse_payload(payload).ok_or(KvError::Corrupt)?;
    Ok(Some((WalFrame { revision, ops }, total_u64)))
}

fn parse_payload(payload: &[u8]) -> Option<Vec<WalOp>> {
    let op_count = u32::from_le_bytes(payload.get(0..4)?.try_into().ok()?);
    let mut rest = payload.get(4..)?;
    let capacity = usize::try_from(op_count).ok()?.min(rest.len());
    let mut ops = Vec::with_capacity(capacity);
    for _ in 0..op_count {
        let (&tag, next) = rest.split_first()?;
        rest = next;
        match tag {
            OP_DELETE => {
                let (key, next) = read_bytes(rest)?;
                ops.push(WalOp::Delete(key));
                rest = next;
            }
            OP_PUT_INLINE => {
                let (key, next) = read_bytes(rest)?;
                let (value, next) = read_bytes(next)?;
                ops.push(WalOp::PutInline(key, value));
                rest = next;
            }
            OP_PUT_BLOB => {
                let (key, next) = read_bytes(rest)?;
                let ref_bytes = next.get(..BLOB_REF_LEN)?;
                let blob_ref = BlobRef::decode(ref_bytes).ok()?;
                ops.push(WalOp::PutBlob(key, blob_ref));
                rest = next.get(BLOB_REF_LEN..)?;
            }
            _ => return None,
        }
    }
    rest.is_empty().then_some(ops)
}

fn valid_frame_at(data: &[u8], start: usize, expected_store_id: u64) -> bool {
    let Some(bytes) = data.get(start..) else {
        return false;
    };
    if bytes.len() < FRAME_HEADER_LEN + 4 {
        return false;
    }
    let Some(header) = bytes.get(..FRAME_HEADER_LEN) else {
        return false;
    };
    if header.get(0..4) != Some(FRAME_MAGIC.as_slice()) {
        return false;
    }
    let Some(store) = header.get(4..12).and_then(|b| b.try_into().ok()) else {
        return false;
    };
    if u64::from_le_bytes(store) != expected_store_id {
        return false;
    }
    let Some(payload_len) = header
        .get(20..24)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
    else {
        return false;
    };
    if payload_len < 4 {
        return false;
    }
    let Ok(payload_len) = usize::try_from(payload_len) else {
        return false;
    };
    let Some(total) = FRAME_HEADER_LEN
        .checked_add(payload_len)
        .and_then(|n| n.checked_add(4))
    else {
        return false;
    };
    let Some(frame) = bytes.get(..total) else {
        return false;
    };
    let Some(payload) = frame.get(FRAME_HEADER_LEN..FRAME_HEADER_LEN + payload_len) else {
        return false;
    };
    let Some(stored_crc) = frame
        .get(FRAME_HEADER_LEN + payload_len..)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
    else {
        return false;
    };
    if stored_crc != crate::checksum::crc32c_parts(&[header, payload]) {
        return false;
    }
    parse_payload(payload).is_some()
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), KvError> {
    let len = u32::try_from(bytes.len()).map_err(|_| KvError::LengthOverflow)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn read_bytes(bytes: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let len_bytes: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
    let len = usize::try_from(u32::from_le_bytes(len_bytes)).ok()?;
    let rest = bytes.get(4..)?;
    let (data, tail) = rest.split_at_checked(len)?;
    Some((data.to_vec(), tail))
}

fn sync_dir(dir: &Path) -> Result<(), KvError> {
    let file = File::open(dir).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn io_error(error: &io::Error) -> KvError {
    KvError::Io(error.to_string())
}
