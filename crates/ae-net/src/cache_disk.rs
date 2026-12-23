//! Persistent checksummed disk backing for the partitioned HTTP cache,
//! code-cache side entries, and HSTS host policies.
//!
//! Layout inside the cache directory:
//! - `index.bin`: atomic checksummed metadata index for fast startup and
//!   `No-Vary-Search` lookup without reading every entry body.
//! - `entries/<sha256-hex>.entry`: atomic checksummed entry files carrying
//!   key metadata, response headers, body bytes, and optional code-cache side
//!   entries.
//! - `hsts.bin` (or per-partition `hsts/<id>.bin`): atomic checksummed HSTS
//!   policies.
//!
//! All disk bytes are treated as untrusted: readers enforce magic, version,
//! length caps, and SHA-256 checksums without panicking, and corrupt entries
//! are discarded cleanly. If `index.bin` is missing or corrupt, `DiskCache::open`
//! rebuilds it by scanning `entries/*.entry`.
//!
//! Spec: Aux Engine SPEC §6 (HTTP cache and HSTS persistence), RFC 9111,
//! RFC 6797 §8.1.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ae_base::{SiteKey, StoragePartitionId};
use aws_lc_rs::digest;

use crate::address::AddressSpace;
use crate::cache::{
    CachePartitionKey, CodeCacheEntry, CodeCacheKind, estimate_entry_bytes, uri_matches_origin,
    uri_without_query_or_fragment,
};
use crate::headers::{HeaderName, HeaderValue, Headers};
use crate::security::HstsEntry;

const MAGIC_ENTRY: [u8; 4] = *b"AEDC";
const MAGIC_INDEX: [u8; 4] = *b"AEDI";
const MAGIC_HSTS: [u8; 4] = *b"AEHS";
const FORMAT_VERSION: u16 = 1;
const FRAME_HEADER_LEN: usize = 4 + 2 + 4 + 32;

const MAX_DISK_ENTRY_BYTES: usize = 64 * 1024 * 1024;
const MAX_DISK_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DISK_HSTS_BYTES: usize = 4 * 1024 * 1024;
const MAX_DISK_RECORDS: usize = 100_000;
const MAX_HEADERS_COUNT: usize = 2_048;
const MAX_VARY_COUNT: usize = 64;
const MAX_CODE_CACHE_ITEMS: usize = 8;
const MAX_HSTS_ENTRIES: usize = 65_536;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Canonical cache key persisted with every disk entry so hash collisions or
/// corrupt indexes can never serve the wrong partition, method, URI, or variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCacheKey {
    /// Partition key `(StoragePartitionId, TopLevelSite, FrameSite)`.
    pub partition: CachePartitionKey,
    /// HTTP method token.
    pub method: String,
    /// Exact serialized request URI.
    pub uri: String,
    /// Vary-selected secondary request header pairs.
    pub vary_key: Vec<(String, String)>,
}

/// Lightweight index record kept in memory and persisted in `index.bin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIndexRecord {
    /// 64-char lowercase SHA-256 hex filename stem.
    pub key_hash: String,
    /// Full canonical cache key.
    pub key: DiskCacheKey,
    /// Request URI stripped of query and fragment for `No-Vary-Search` bucketing.
    pub base_uri: String,
    /// Raw `No-Vary-Search` header value, if present.
    pub no_vary_search_header: Option<String>,
    /// Receipt time (Unix seconds).
    pub stored_at_unix: u64,
    /// Computed freshness lifetime (seconds).
    pub freshness_lifetime_secs: u64,
    /// Parsed `Date` header (Unix seconds), if present.
    pub date_unix: Option<u64>,
    /// Accounted size in bytes (body + headers + key + code-cache side entries).
    pub byte_size: usize,
    /// Monotonic LRU sequence number.
    pub lru_seq: u64,
}

/// Complete entry payload persisted in `entries/<hash>.entry`.
#[derive(Debug, Clone)]
pub struct DiskEntryData {
    /// Full canonical cache key.
    pub key: DiskCacheKey,
    /// HTTP response status code.
    pub status: u16,
    /// Stored response headers.
    pub headers: Headers,
    /// Stored response body shared via `Arc`.
    pub body: Arc<[u8]>,
    /// Receipt time (Unix seconds).
    pub stored_at_unix: u64,
    /// Freshness lifetime (seconds).
    pub freshness_lifetime_secs: u64,
    /// Parsed `Date` header (Unix seconds), if present.
    pub date_unix: Option<u64>,
    /// Parsed `Age` header value at receipt (seconds).
    pub age_secs: u64,
    /// Raw `No-Vary-Search` header value, if present.
    pub no_vary_search_header: Option<String>,
    /// Optional compiled bytecode side entries tied to this HTTP resource.
    pub code_cache: Vec<CodeCacheEntry>,
    /// Monotonic LRU sequence number.
    pub lru_seq: u64,
    /// Address space of the server the body came from, when that is known.
    pub address_space: Option<AddressSpace>,
}

impl DiskEntryData {
    /// Estimated total byte size charged against disk/memory budgets.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        estimate_entry_bytes(
            &self.key.method,
            &self.key.uri,
            &self.headers,
            self.body.len(),
            &self.code_cache,
        )
    }
}

/// Computes a safe 64-char lowercase SHA-256 hex key stem for `key`.
///
/// The filename never incorporates raw URL bytes, eliminating path traversal,
/// separator injection, and filesystem length limits.
#[must_use]
pub fn disk_key_hash(key: &DiskCacheKey) -> String {
    let mut w = ByteWriter::new();
    encode_key(&mut w, key);
    let sum = digest::digest(&digest::SHA256, &w.buf);
    hex_encode(sum.as_ref())
}

/// Persistent LRU-bounded disk store backing [`crate::cache::HttpCache`].
#[derive(Debug)]
pub struct DiskCache {
    dir: PathBuf,
    entries_dir: PathBuf,
    max_bytes: usize,
    total_bytes: usize,
    next_lru: u64,
    records: HashMap<String, DiskIndexRecord>,
    index_dirty: bool,
}

impl DiskCache {
    /// Opens or initializes a disk cache under `dir` capped at `max_bytes`.
    ///
    /// Missing or corrupt `index.bin` files trigger a full checksum-verified
    /// rebuild from `entries/*.entry`; corrupt entry files are deleted.
    ///
    /// # Errors
    /// Returns an I/O error if the directory tree cannot be created.
    pub fn open(dir: PathBuf, max_bytes: usize) -> io::Result<Self> {
        let entries_dir = dir.join("entries");
        fs::create_dir_all(&entries_dir)?;
        cleanup_temp_files(&dir);
        cleanup_temp_files(&entries_dir);

        let mut cache = Self {
            dir,
            entries_dir,
            max_bytes,
            total_bytes: 0,
            next_lru: 1,
            records: HashMap::new(),
            index_dirty: false,
        };

        if !cache.try_load_index() {
            cache.rebuild_index();
            let _ = cache.flush_index();
        }
        cache.evict_to_fit(0);
        if cache.index_dirty {
            let _ = cache.flush_index();
        }
        Ok(cache)
    }

    /// Directory root owned by this disk cache.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Accounted bytes currently stored on disk.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Maximum allowed bytes on disk.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Number of indexed disk entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the disk cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Snapshot of all indexed records for populating in-memory lookup indexes.
    #[must_use]
    pub fn index_records(&self) -> Vec<DiskIndexRecord> {
        self.records.values().cloned().collect()
    }

    /// Writes `data` atomically to disk, evicting LRU entries to respect `max_bytes`.
    ///
    /// Returns `Ok(None)` when the entry alone exceeds `max_bytes` (or `max_bytes == 0`),
    /// leaving existing entries untouched.
    ///
    /// # Errors
    /// Returns an I/O error if the entry file or index cannot be persisted.
    pub fn put_entry(&mut self, data: &DiskEntryData) -> io::Result<Option<String>> {
        let byte_size = data.byte_size();
        if self.max_bytes == 0 || byte_size > self.max_bytes || byte_size > MAX_DISK_ENTRY_BYTES {
            return Ok(None);
        }
        let key_hash = disk_key_hash(&data.key);
        let lru_seq = self.bump_lru(data.lru_seq);
        let mut owned = data.clone();
        owned.lru_seq = lru_seq;
        let encoded = encode_entry(&owned);
        if encoded.len() > MAX_DISK_ENTRY_BYTES {
            return Ok(None);
        }

        if let Some(prev) = self.records.remove(&key_hash) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_size);
        }
        self.evict_to_fit(byte_size);

        let entry_path = self.entry_path(&key_hash);
        write_file_atomic(&entry_path, &encoded)?;

        let record = DiskIndexRecord {
            key_hash: key_hash.clone(),
            base_uri: uri_without_query_or_fragment(&data.key.uri).to_owned(),
            key: data.key.clone(),
            no_vary_search_header: data.no_vary_search_header.clone(),
            stored_at_unix: data.stored_at_unix,
            freshness_lifetime_secs: data.freshness_lifetime_secs,
            date_unix: data.date_unix,
            byte_size,
            lru_seq,
        };
        self.records.insert(key_hash.clone(), record);
        self.total_bytes = self.total_bytes.saturating_add(byte_size);
        self.index_dirty = true;
        self.flush_index()?;
        Ok(Some(key_hash))
    }

    /// Reads and checksum-verifies the entry stored under `key_hash`.
    ///
    /// Corrupt or missing files are removed from both disk and index.
    pub fn get_entry(&mut self, key_hash: &str) -> Option<DiskEntryData> {
        if !self.records.contains_key(key_hash) {
            return None;
        }
        let path = self.entry_path(key_hash);
        let raw = read_bounded_entry_file(&path);
        let Some(data) = raw.as_deref().and_then(decode_entry) else {
            let _ = fs::remove_file(&path);
            if let Some(removed) = self.records.remove(key_hash) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
                self.index_dirty = true;
                let _ = self.flush_index();
            }
            return None;
        };
        if disk_key_hash(&data.key) != key_hash {
            let _ = fs::remove_file(&path);
            if let Some(removed) = self.records.remove(key_hash) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
                self.index_dirty = true;
                let _ = self.flush_index();
            }
            return None;
        }
        let lru = self.bump_lru(data.lru_seq);
        if let Some(record) = self.records.get_mut(key_hash) {
            record.lru_seq = lru;
            self.index_dirty = true;
        }
        let mut out = data;
        out.lru_seq = lru;
        Some(out)
    }

    /// Replaces or appends a code-cache side entry on an existing disk entry.
    ///
    /// # Errors
    /// Returns an I/O error if rewriting the entry or index fails.
    pub fn update_code_cache(&mut self, key_hash: &str, side: &CodeCacheEntry) -> io::Result<bool> {
        let Some(mut data) = self.get_entry(key_hash) else {
            return Ok(false);
        };
        data.code_cache
            .retain(|existing| existing.kind != side.kind);
        if data.code_cache.len() >= MAX_CODE_CACHE_ITEMS {
            return Ok(false);
        }
        data.code_cache.push(side.clone());
        Ok(self.put_entry(&data)?.is_some())
    }

    /// Removes one entry file and updates the persisted index.
    ///
    /// # Errors
    /// Returns an I/O error if updating `index.bin` fails.
    pub fn remove(&mut self, key_hash: &str) -> io::Result<()> {
        if let Some(removed) = self.records.remove(key_hash) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
            let _ = fs::remove_file(self.entry_path(key_hash));
            self.index_dirty = true;
            self.flush_index()?;
        }
        Ok(())
    }

    /// Removes all entries belonging to `partition`.
    ///
    /// # Errors
    /// Returns an I/O error if updating `index.bin` fails.
    pub fn clear_partition(&mut self, partition: &CachePartitionKey) -> io::Result<()> {
        self.retain_records(|rec| &rec.key.partition != partition)
    }

    /// Removes all entries in `storage_partition` whose URI matches the given origin.
    ///
    /// # Errors
    /// Returns an I/O error if updating `index.bin` fails.
    pub fn clear_origin(
        &mut self,
        storage_partition: StoragePartitionId,
        scheme: &str,
        host: &str,
        port: Option<u16>,
    ) -> io::Result<()> {
        self.retain_records(|rec| {
            !(rec.key.partition.storage_partition == storage_partition
                && uri_matches_origin(&rec.key.uri, scheme, host, port))
        })
    }

    /// Removes every disk cache entry and persists the empty index.
    ///
    /// # Errors
    /// Returns an I/O error if updating `index.bin` fails.
    pub fn clear_all(&mut self) -> io::Result<()> {
        self.retain_records(|_| false)
    }

    /// Atomically persists `index.bin` when dirty.
    ///
    /// # Errors
    /// Returns an I/O error if the atomic write fails.
    pub fn flush_index(&mut self) -> io::Result<()> {
        if !self.index_dirty && self.index_path().exists() {
            return Ok(());
        }
        let encoded = encode_index(&self.records, self.next_lru);
        write_file_atomic(&self.index_path(), &encoded)?;
        self.index_dirty = false;
        Ok(())
    }

    fn retain_records<F>(&mut self, mut keep: F) -> io::Result<()>
    where
        F: FnMut(&DiskIndexRecord) -> bool,
    {
        let mut removed_hashes = Vec::new();
        self.records.retain(|hash, rec| {
            if keep(rec) {
                true
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(rec.byte_size);
                removed_hashes.push(hash.clone());
                false
            }
        });
        if removed_hashes.is_empty() {
            return Ok(());
        }
        for hash in removed_hashes {
            let _ = fs::remove_file(self.entry_path(&hash));
        }
        self.index_dirty = true;
        self.flush_index()
    }

    fn evict_to_fit(&mut self, incoming_bytes: usize) {
        while self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes {
            let Some(victim) = self
                .records
                .iter()
                .min_by_key(|(_, rec)| rec.lru_seq)
                .map(|(hash, _)| hash.clone())
            else {
                break;
            };
            if let Some(removed) = self.records.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
                let _ = fs::remove_file(self.entry_path(&victim));
                self.index_dirty = true;
            }
        }
    }

    fn bump_lru(&mut self, observed: u64) -> u64 {
        let next = self.next_lru.max(observed.saturating_add(1));
        self.next_lru = next.saturating_add(1);
        next
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("index.bin")
    }

    fn entry_path(&self, key_hash: &str) -> PathBuf {
        self.entries_dir.join(format!("{key_hash}.entry"))
    }

    fn try_load_index(&mut self) -> bool {
        let Ok(raw) = fs::read(self.index_path()) else {
            return false;
        };
        let Some((records, next_lru)) = decode_index(&raw) else {
            return false;
        };
        let mut total = 0usize;
        let mut map = HashMap::with_capacity(records.len());
        let mut max_lru = next_lru;
        for rec in records {
            if !self.entry_path(&rec.key_hash).is_file() {
                continue;
            }
            max_lru = max_lru.max(rec.lru_seq.saturating_add(1));
            total = total.saturating_add(rec.byte_size);
            if let Some(prev) = map.insert(rec.key_hash.clone(), rec) {
                total = total.saturating_sub(prev.byte_size);
            }
        }
        self.records = map;
        self.total_bytes = total;
        self.next_lru = max_lru.max(1);
        self.index_dirty = false;
        true
    }

    fn rebuild_index(&mut self) {
        self.records.clear();
        self.total_bytes = 0;
        self.next_lru = 1;
        let Ok(dir_iter) = fs::read_dir(&self.entries_dir) else {
            return;
        };
        for item in dir_iter.flatten() {
            let path = item.path();
            let is_entry = path.extension().and_then(|e| e.to_str()) == Some("entry");
            if !is_entry {
                continue;
            }
            let raw = read_bounded_entry_file(&path);
            let Some(data) = raw.as_deref().and_then(decode_entry) else {
                let _ = fs::remove_file(&path);
                continue;
            };
            let key_hash = disk_key_hash(&data.key);
            let expected_stem = path.file_stem().and_then(|s| s.to_str());
            if expected_stem != Some(key_hash.as_str()) {
                let _ = fs::remove_file(&path);
                continue;
            }
            let byte_size = data.byte_size();
            self.next_lru = self.next_lru.max(data.lru_seq.saturating_add(1));
            self.total_bytes = self.total_bytes.saturating_add(byte_size);
            self.records.insert(
                key_hash.clone(),
                DiskIndexRecord {
                    key_hash,
                    base_uri: uri_without_query_or_fragment(&data.key.uri).to_owned(),
                    key: data.key,
                    no_vary_search_header: data.no_vary_search_header,
                    stored_at_unix: data.stored_at_unix,
                    freshness_lifetime_secs: data.freshness_lifetime_secs,
                    date_unix: data.date_unix,
                    byte_size,
                    lru_seq: data.lru_seq,
                },
            );
        }
        self.index_dirty = true;
    }
}

impl Drop for DiskCache {
    fn drop(&mut self) {
        if self.index_dirty {
            let _ = self.flush_index();
        }
    }
}

/// Encodes non-expired HSTS entries with magic, version, and SHA-256 checksum.
///
/// Spec: RFC 6797 §8.1 (persistent host cache).
#[must_use]
pub fn encode_hsts_entries(entries: &[HstsEntry], now_unix: u64) -> Vec<u8> {
    let active: Vec<&HstsEntry> = entries
        .iter()
        .filter(|e| e.expires_unix > now_unix && !e.host.is_empty())
        .collect();
    let mut w = ByteWriter::new();
    let count = u32::try_from(active.len().min(MAX_HSTS_ENTRIES)).unwrap_or(u32::MAX);
    w.write_u32(count);
    for entry in active.into_iter().take(MAX_HSTS_ENTRIES) {
        w.write_str(&entry.host);
        w.write_u8(u8::from(entry.include_subdomains));
        w.write_u64(entry.expires_unix);
    }
    wrap_checksummed(MAGIC_HSTS, FORMAT_VERSION, &w.buf)
}

/// Decodes and checksum-verifies persisted HSTS entries, pruning expired ones.
#[must_use]
pub fn decode_hsts_entries(raw: &[u8], now_unix: u64) -> Option<Vec<HstsEntry>> {
    let payload = unwrap_checksummed(MAGIC_HSTS, FORMAT_VERSION, raw, MAX_DISK_HSTS_BYTES)?;
    let mut r = ByteReader::new(payload);
    let count = usize::try_from(r.read_u32()?).ok()?;
    if count > MAX_HSTS_ENTRIES {
        return None;
    }
    let mut out = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        let host = r.read_string()?;
        let include_subdomains = r.read_bool()?;
        let expires_unix = r.read_u64()?;
        if expires_unix > now_unix && !host.is_empty() {
            out.push(HstsEntry {
                host,
                include_subdomains,
                expires_unix,
            });
        }
    }
    if !r.is_eof() {
        return None;
    }
    Some(out)
}

/// Atomically persists HSTS entries to `path`, creating parent directories.
///
/// # Errors
/// Returns an I/O error if directory creation or atomic write fails.
pub fn save_hsts_to_path(path: &Path, entries: &[HstsEntry], now_unix: u64) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let bytes = encode_hsts_entries(entries, now_unix);
    write_file_atomic(path, &bytes)
}

/// Loads persisted HSTS entries from `path`, returning an empty vec when absent.
///
/// # Errors
/// Returns `InvalidData` when the file fails magic, version, or checksum verification,
/// or any underlying non-`NotFound` I/O error.
pub fn load_hsts_from_path(path: &Path, now_unix: u64) -> io::Result<Vec<HstsEntry>> {
    match fs::read(path) {
        Ok(raw) => decode_hsts_entries(&raw, now_unix)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "corrupt HSTS store")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn encode_entry(data: &DiskEntryData) -> Vec<u8> {
    let mut w = ByteWriter::new();
    encode_key(&mut w, &data.key);
    w.write_u16(data.status);
    w.write_u64(data.stored_at_unix);
    w.write_u64(data.freshness_lifetime_secs);
    w.write_opt_u64(data.date_unix);
    w.write_u64(data.age_secs);
    w.write_u64(data.lru_seq);
    w.write_opt_str(data.no_vary_search_header.as_deref());

    let headers: Vec<_> = data.headers.iter().take(MAX_HEADERS_COUNT).collect();
    w.write_u32(u32::try_from(headers.len()).unwrap_or(0));
    for (name, value) in headers {
        w.write_str(name.as_str());
        w.write_bytes(value.as_bytes());
    }

    w.write_bytes(&data.body);

    let sides: Vec<_> = data.code_cache.iter().take(MAX_CODE_CACHE_ITEMS).collect();
    w.write_u32(u32::try_from(sides.len()).unwrap_or(0));
    for side in sides {
        w.write_u8(side.kind.as_byte());
        w.write_u64(side.tag);
        w.write_bytes(&side.bytes);
    }
    // Trailing and optional, so that entries written without it still read.
    if let Some(space) = data.address_space {
        w.write_u8(space.as_byte());
    }
    wrap_checksummed(MAGIC_ENTRY, FORMAT_VERSION, &w.buf)
}

fn decode_entry(raw: &[u8]) -> Option<DiskEntryData> {
    let payload = unwrap_checksummed(MAGIC_ENTRY, FORMAT_VERSION, raw, MAX_DISK_ENTRY_BYTES)?;
    let mut r = ByteReader::new(payload);
    let key = decode_key(&mut r)?;
    let status = r.read_u16()?;
    let stored_at_unix = r.read_u64()?;
    let freshness_lifetime_secs = r.read_u64()?;
    let date_unix = r.read_opt_u64().ok()?;
    let age_secs = r.read_u64()?;
    let lru_seq = r.read_u64()?;
    let no_vary_search_header = r.read_opt_string().ok()?;

    let header_count = usize::try_from(r.read_u32()?).ok()?;
    if header_count > MAX_HEADERS_COUNT {
        return None;
    }
    let mut headers = Headers::new();
    for _ in 0..header_count {
        let name = r.read_string()?;
        let value = r.read_bytes()?;
        let header_name = HeaderName::new(&name).ok()?;
        let header_value = HeaderValue::from_bytes(value).ok()?;
        headers.append(header_name, header_value);
    }

    let body: Arc<[u8]> = Arc::from(r.read_bytes()?);

    let side_count = usize::try_from(r.read_u32()?).ok()?;
    if side_count > MAX_CODE_CACHE_ITEMS {
        return None;
    }
    let mut code_cache = Vec::with_capacity(side_count);
    for _ in 0..side_count {
        let kind = CodeCacheKind::from_byte(r.read_u8()?)?;
        let tag = r.read_u64()?;
        let bytes: Arc<[u8]> = Arc::from(r.read_bytes()?);
        code_cache.push(CodeCacheEntry { kind, tag, bytes });
    }

    let address_space = if r.is_eof() {
        None
    } else {
        Some(AddressSpace::from_byte(r.read_u8()?)?)
    };
    if !r.is_eof() {
        return None;
    }
    Some(DiskEntryData {
        key,
        status,
        headers,
        body,
        stored_at_unix,
        freshness_lifetime_secs,
        date_unix,
        age_secs,
        no_vary_search_header,
        code_cache,
        lru_seq,
        address_space,
    })
}

fn encode_index(records: &HashMap<String, DiskIndexRecord>, next_lru: u64) -> Vec<u8> {
    let mut w = ByteWriter::new();
    w.write_u64(next_lru);
    let list: Vec<_> = records.values().take(MAX_DISK_RECORDS).collect();
    w.write_u32(u32::try_from(list.len()).unwrap_or(0));
    for rec in list {
        w.write_str(&rec.key_hash);
        encode_key(&mut w, &rec.key);
        w.write_str(&rec.base_uri);
        w.write_opt_str(rec.no_vary_search_header.as_deref());
        w.write_u64(rec.stored_at_unix);
        w.write_u64(rec.freshness_lifetime_secs);
        w.write_opt_u64(rec.date_unix);
        w.write_u64(u64::try_from(rec.byte_size).unwrap_or(u64::MAX));
        w.write_u64(rec.lru_seq);
    }
    wrap_checksummed(MAGIC_INDEX, FORMAT_VERSION, &w.buf)
}

fn decode_index(raw: &[u8]) -> Option<(Vec<DiskIndexRecord>, u64)> {
    let payload = unwrap_checksummed(MAGIC_INDEX, FORMAT_VERSION, raw, MAX_DISK_INDEX_BYTES)?;
    let mut r = ByteReader::new(payload);
    let next_lru = r.read_u64()?;
    let count = usize::try_from(r.read_u32()?).ok()?;
    if count > MAX_DISK_RECORDS {
        return None;
    }
    let mut out = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        let key_hash = r.read_string()?;
        if key_hash.len() != 64 || !key_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let key = decode_key(&mut r)?;
        let base_uri = r.read_string()?;
        let no_vary_search_header = r.read_opt_string().ok()?;
        let stored_at_unix = r.read_u64()?;
        let freshness_lifetime_secs = r.read_u64()?;
        let date_unix = r.read_opt_u64().ok()?;
        let byte_size = usize::try_from(r.read_u64()?).ok()?;
        let lru_seq = r.read_u64()?;
        out.push(DiskIndexRecord {
            key_hash,
            key,
            base_uri,
            no_vary_search_header,
            stored_at_unix,
            freshness_lifetime_secs,
            date_unix,
            byte_size,
            lru_seq,
        });
    }
    if !r.is_eof() {
        return None;
    }
    Some((out, next_lru))
}

fn encode_key(w: &mut ByteWriter, key: &DiskCacheKey) {
    w.write_u64(key.partition.storage_partition.raw());
    w.write_str(key.partition.top_level_site.scheme());
    w.write_str(key.partition.top_level_site.host());
    w.write_str(key.partition.frame_site.scheme());
    w.write_str(key.partition.frame_site.host());
    w.write_str(&key.method);
    w.write_str(&key.uri);
    let vary: Vec<_> = key.vary_key.iter().take(MAX_VARY_COUNT).collect();
    w.write_u32(u32::try_from(vary.len()).unwrap_or(0));
    for (name, value) in vary {
        w.write_str(name);
        w.write_str(value);
    }
}

fn decode_key(r: &mut ByteReader<'_>) -> Option<DiskCacheKey> {
    let storage_partition = StoragePartitionId::new(r.read_u64()?);
    let top_scheme = r.read_string()?;
    let top_host = r.read_string()?;
    let frame_scheme = r.read_string()?;
    let frame_host = r.read_string()?;
    let top_level_site = SiteKey::new(&top_scheme, &top_host).ok()?;
    let frame_site = SiteKey::new(&frame_scheme, &frame_host).ok()?;
    let method = r.read_string()?;
    let uri = r.read_string()?;
    let vary_count = usize::try_from(r.read_u32()?).ok()?;
    if vary_count > MAX_VARY_COUNT {
        return None;
    }
    let mut vary_key = Vec::with_capacity(vary_count);
    for _ in 0..vary_count {
        vary_key.push((r.read_string()?, r.read_string()?));
    }
    Some(DiskCacheKey {
        partition: CachePartitionKey {
            storage_partition,
            top_level_site,
            frame_site,
        },
        method,
        uri,
        vary_key,
    })
}

fn wrap_checksummed(magic: [u8; 4], version: u16, payload: &[u8]) -> Vec<u8> {
    let sum = digest::digest(&digest::SHA256, payload);
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.extend_from_slice(&magic);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    out.extend_from_slice(sum.as_ref());
    out.extend_from_slice(payload);
    out
}

fn unwrap_checksummed(
    magic: [u8; 4],
    version: u16,
    raw: &[u8],
    max_payload: usize,
) -> Option<&[u8]> {
    if raw.len() < FRAME_HEADER_LEN {
        return None;
    }
    if raw.get(..4)? != magic {
        return None;
    }
    let ver = u16::from_le_bytes([*raw.get(4)?, *raw.get(5)?]);
    if ver != version {
        return None;
    }
    let len = usize::try_from(u32::from_le_bytes([
        *raw.get(6)?,
        *raw.get(7)?,
        *raw.get(8)?,
        *raw.get(9)?,
    ]))
    .ok()?;
    if len > max_payload || FRAME_HEADER_LEN.checked_add(len)? != raw.len() {
        return None;
    }
    let expected = raw.get(10..42)?;
    let payload = raw.get(FRAME_HEADER_LEN..)?;
    let actual = digest::digest(&digest::SHA256, payload);
    if actual.as_ref() != expected {
        return None;
    }
    Some(payload)
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let pid = std::process::id();
    let (tmp_path, mut file) = loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".tmp-{pid}-{seq}-{stem}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };
    let result = write_and_sync(&mut file, bytes).and_then(|()| {
        drop(file);
        fs::rename(&tmp_path, path)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn write_and_sync(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

fn read_bounded_entry_file(path: &Path) -> Option<Vec<u8>> {
    let max_file_len = u64::try_from(FRAME_HEADER_LEN.saturating_add(MAX_DISK_ENTRY_BYTES)).ok()?;
    let meta = fs::metadata(path).ok()?;
    if meta.len() > max_file_len {
        return None;
    }
    fs::read(path).ok()
}

fn cleanup_temp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str()
            && s.starts_with(".tmp-")
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0F)]));
    }
    out
}

struct ByteWriter {
    buf: Vec<u8>,
}

impl ByteWriter {
    const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn write_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    fn write_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn write_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn write_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn write_opt_u64(&mut self, value: Option<u64>) {
        match value {
            Some(v) => {
                self.write_u8(1);
                self.write_u64(v);
            }
            None => self.write_u8(0),
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.buf.extend_from_slice(bytes);
    }

    fn write_str(&mut self, text: &str) {
        self.write_bytes(text.as_bytes());
    }

    fn write_opt_str(&mut self, text: Option<&str>) {
        match text {
            Some(s) => {
                self.write_u8(1);
                self.write_str(s);
            }
            None => self.write_u8(0),
        }
    }
}

struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    const fn is_eof(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }

    fn read_bool(&mut self) -> Option<bool> {
        match self.read_u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn read_u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_le_bytes([*b.first()?, *b.get(1)?]))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b = self.take(4)?;
        Some(u32::from_le_bytes([
            *b.first()?,
            *b.get(1)?,
            *b.get(2)?,
            *b.get(3)?,
        ]))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let b = self.take(8)?;
        Some(u64::from_le_bytes([
            *b.first()?,
            *b.get(1)?,
            *b.get(2)?,
            *b.get(3)?,
            *b.get(4)?,
            *b.get(5)?,
            *b.get(6)?,
            *b.get(7)?,
        ]))
    }

    fn read_opt_u64(&mut self) -> Result<Option<u64>, ()> {
        match self.read_u8().ok_or(())? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u64().ok_or(())?)),
            _ => Err(()),
        }
    }

    fn read_bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.read_u32()?).ok()?;
        self.take(len)
    }

    fn read_string(&mut self) -> Option<String> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    }

    fn read_opt_string(&mut self) -> Result<Option<String>, ()> {
        match self.read_u8().ok_or(())? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string().ok_or(())?)),
            _ => Err(()),
        }
    }
}
