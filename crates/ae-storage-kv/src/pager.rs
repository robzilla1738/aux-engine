//! Paged copy-on-write file (`data.db`) with double-buffered meta pages,
//! per-page CRC32C checksums, bounded Clock page cache, and deferred freelist.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::KvError;
use crate::checksum::crc32c;

pub(crate) const PAGE_SIZE: usize = 16_384;
pub(crate) const HEADER_LEN: usize = 24;
pub(crate) const TRAILER_LEN: usize = 4;
pub(crate) const BODY_END: usize = PAGE_SIZE - TRAILER_LEN;

pub(crate) const MAGIC_META: &[u8; 4] = b"AEPM";
pub(crate) const MAGIC_LEAF: &[u8; 4] = b"AEBL";
pub(crate) const MAGIC_BRANCH: &[u8; 4] = b"AEBB";
pub(crate) const MAGIC_FREELIST: &[u8; 4] = b"AEFL";

const FORMAT_VERSION: u32 = 2;
pub(crate) const MAX_USER_META: usize = 256;
const META_HEADER_LEN: usize = 4 + 4 + 4 + 8 + 8 + 8 + 8 + 8 + 8 + 8 + 8 + 8 + 8 + 4;
const FREELIST_HEADER_LEN: usize = HEADER_LEN + 8; // next_page: u64
const FREELIST_ENTRY_LEN: usize = 16; // freed_at_tx: u64 + page_id: u64
const FREELIST_CAP: usize = (BODY_END - FREELIST_HEADER_LEN) / FREELIST_ENTRY_LEN;
const FIRST_DATA_PAGE: u64 = 2;

/// Persistent header stored alternatingly in page 0 and page 1 of `data.db`.
#[derive(Debug, Clone)]
#[allow(clippy::struct_field_names)]
pub(crate) struct Meta {
    pub store_id: u64,
    pub tx_id: u64,
    pub root_page: u64,
    pub page_count: u64,
    pub free_list_head: u64,
    pub next_blob_id: u64,
    pub wal_checkpoint_rev: u64,
    pub wal_min_segment: u64,
    pub entry_count: u64,
    pub logical_bytes: u64,
    pub user_meta: Vec<u8>,
}

impl Meta {
    pub(crate) fn new(store_id: u64, user_meta: Vec<u8>) -> Result<Self, KvError> {
        if user_meta.len() > MAX_USER_META {
            return Err(KvError::LengthOverflow);
        }
        Ok(Self {
            store_id,
            tx_id: 0,
            root_page: 0,
            page_count: FIRST_DATA_PAGE,
            free_list_head: 0,
            next_blob_id: 1,
            wal_checkpoint_rev: 0,
            wal_min_segment: 1,
            entry_count: 0,
            logical_bytes: 0,
            user_meta,
        })
    }

    fn encode(&self) -> Result<[u8; PAGE_SIZE], KvError> {
        if self.user_meta.len() > MAX_USER_META {
            return Err(KvError::LengthOverflow);
        }
        let mut page = [0u8; PAGE_SIZE];
        let page_size_u32 = u32::try_from(PAGE_SIZE).map_err(|_| KvError::LengthOverflow)?;
        let user_meta_len =
            u32::try_from(self.user_meta.len()).map_err(|_| KvError::LengthOverflow)?;
        page[0..4].copy_from_slice(MAGIC_META);
        page[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        page[8..12].copy_from_slice(&page_size_u32.to_le_bytes());
        page[12..20].copy_from_slice(&self.store_id.to_le_bytes());
        page[20..28].copy_from_slice(&self.tx_id.to_le_bytes());
        page[28..36].copy_from_slice(&self.root_page.to_le_bytes());
        page[36..44].copy_from_slice(&self.page_count.to_le_bytes());
        page[44..52].copy_from_slice(&self.free_list_head.to_le_bytes());
        page[52..60].copy_from_slice(&self.next_blob_id.to_le_bytes());
        page[60..68].copy_from_slice(&self.wal_checkpoint_rev.to_le_bytes());
        page[68..76].copy_from_slice(&self.wal_min_segment.to_le_bytes());
        page[76..84].copy_from_slice(&self.entry_count.to_le_bytes());
        page[84..92].copy_from_slice(&self.logical_bytes.to_le_bytes());
        page[92..96].copy_from_slice(&user_meta_len.to_le_bytes());
        page[META_HEADER_LEN..META_HEADER_LEN + self.user_meta.len()]
            .copy_from_slice(&self.user_meta);
        seal_page(&mut page);
        Ok(page)
    }

    fn decode(page: &[u8; PAGE_SIZE]) -> Result<Self, KvError> {
        verify_crc(page)?;
        if page.get(0..4) != Some(MAGIC_META.as_slice()) {
            return Err(KvError::Corrupt);
        }
        let version = read_u32(page, 4)?;
        let page_size = read_u32(page, 8)?;
        if version != FORMAT_VERSION || usize::try_from(page_size).ok() != Some(PAGE_SIZE) {
            return Err(KvError::Corrupt);
        }
        let store_id = read_u64(page, 12)?;
        let tx_id = read_u64(page, 20)?;
        let root_page = read_u64(page, 28)?;
        let page_count = read_u64(page, 36)?;
        let free_list_head = read_u64(page, 44)?;
        let next_blob_id = read_u64(page, 52)?;
        let wal_checkpoint_rev = read_u64(page, 60)?;
        let wal_min_segment = read_u64(page, 68)?;
        let entry_count = read_u64(page, 76)?;
        let logical_bytes = read_u64(page, 84)?;
        let user_meta_len = usize::try_from(read_u32(page, 92)?).map_err(|_| KvError::Corrupt)?;
        if user_meta_len > MAX_USER_META
            || page_count < FIRST_DATA_PAGE
            || root_page >= page_count
            || free_list_head >= page_count
            || next_blob_id == 0
        {
            return Err(KvError::Corrupt);
        }
        let end = META_HEADER_LEN
            .checked_add(user_meta_len)
            .ok_or(KvError::Corrupt)?;
        let user_meta = page
            .get(META_HEADER_LEN..end)
            .ok_or(KvError::Corrupt)?
            .to_vec();
        Ok(Self {
            store_id,
            tx_id,
            root_page,
            page_count,
            free_list_head,
            next_blob_id,
            wal_checkpoint_rev,
            wal_min_segment,
            entry_count,
            logical_bytes,
            user_meta,
        })
    }
}

/// Tracks active MVCC snapshot transaction IDs so freed `CoW` pages are never
/// overwritten while a snapshot can still observe them.
#[derive(Debug, Default)]
pub(crate) struct PinnedTx {
    counts: Mutex<BTreeMap<u64, usize>>,
}

impl PinnedTx {
    pub(crate) fn pin(&self, tx_id: u64) {
        let mut counts = match self.counts.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *counts.entry(tx_id).or_insert(0) += 1;
    }

    pub(crate) fn unpin(&self, tx_id: u64) {
        let mut counts = match self.counts.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(count) = counts.get_mut(&tx_id) {
            if *count <= 1 {
                counts.remove(&tx_id);
            } else {
                *count -= 1;
            }
        }
    }

    pub(crate) fn oldest(&self) -> u64 {
        let counts = match self.counts.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        counts.keys().next().copied().unwrap_or(u64::MAX)
    }
}

/// Non-cryptographic SplitMix64-style hasher for internal `u64` page IDs.
#[derive(Clone, Default)]
struct PageIdBuildHasher;

struct PageIdHasher(u64);

impl BuildHasher for PageIdBuildHasher {
    type Hasher = PageIdHasher;

    fn build_hasher(&self) -> Self::Hasher {
        PageIdHasher(0)
    }
}

impl Hasher for PageIdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        self.0 = z ^ (z >> 31);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct CacheSlot {
    page_id: u64,
    page: Arc<[u8; PAGE_SIZE]>,
    referenced: bool,
}

struct PageCache {
    slots: Vec<Option<CacheSlot>>,
    index: HashMap<u64, usize, PageIdBuildHasher>,
    hand: usize,
    occupied: usize,
    hits: u64,
    misses: u64,
}

impl std::fmt::Debug for PageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageCache")
            .field("capacity", &self.slots.len())
            .field("occupied", &self.occupied)
            .field("hits", &self.hits)
            .field("misses", &self.misses)
            .finish_non_exhaustive()
    }
}

impl PageCache {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(4);
        let mut slots = Vec::with_capacity(cap);
        slots.resize_with(cap, || None);
        Self {
            slots,
            index: HashMap::with_capacity_and_hasher(cap, PageIdBuildHasher),
            hand: 0,
            occupied: 0,
            hits: 0,
            misses: 0,
        }
    }

    fn get(&mut self, page_id: u64) -> Option<Arc<[u8; PAGE_SIZE]>> {
        let &slot_idx = self.index.get(&page_id)?;
        let slot = self.slots.get_mut(slot_idx)?.as_mut()?;
        slot.referenced = true;
        self.hits = self.hits.saturating_add(1);
        Some(Arc::clone(&slot.page))
    }

    fn insert(&mut self, page_id: u64, page: Arc<[u8; PAGE_SIZE]>) {
        if let Some(&slot_idx) = self.index.get(&page_id)
            && let Some(slot) = self.slots.get_mut(slot_idx).and_then(Option::as_mut)
        {
            slot.page = page;
            slot.referenced = true;
            return;
        }
        let cap = self.slots.len();
        loop {
            let idx = self.hand;
            self.hand = (idx + 1) % cap;
            match self.slots.get_mut(idx) {
                Some(Some(existing)) if existing.referenced => {
                    existing.referenced = false;
                }
                Some(entry) => {
                    if let Some(evicted) = entry.take() {
                        self.index.remove(&evicted.page_id);
                        self.occupied = self.occupied.saturating_sub(1);
                    }
                    *entry = Some(CacheSlot {
                        page_id,
                        page,
                        referenced: true,
                    });
                    self.index.insert(page_id, idx);
                    self.occupied = self.occupied.saturating_add(1);
                    return;
                }
                None => return,
            }
        }
    }
}

/// Shared handle to `data.db` and its bounded page cache, safe for concurrent
/// immutable snapshot reads.
#[derive(Debug)]
pub(crate) struct Pager {
    file: File,
    cache: Mutex<PageCache>,
    pub pinned: PinnedTx,
}

impl Pager {
    pub(crate) fn create(path: &Path, meta: &Meta, cache_bytes: usize) -> Result<Self, KvError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|error| io_error(&error))?;
        let encoded = meta.encode()?;
        // Write both meta slots identically on initial create.
        write_at_all(&file, 0, &encoded)?;
        write_at_all(&file, PAGE_SIZE as u64, &encoded)?;
        file.sync_all().map_err(|error| io_error(&error))?;
        Ok(Self {
            file,
            cache: Mutex::new(PageCache::new(cache_bytes / PAGE_SIZE)),
            pinned: PinnedTx::default(),
        })
    }

    pub(crate) fn open(path: &Path, cache_bytes: usize) -> Result<(Self, Meta), KvError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    KvError::NotFound
                } else {
                    io_error(&error)
                }
            })?;
        let file_len = file.metadata().map_err(|error| io_error(&error))?.len();
        let meta = read_best_meta(&file, file_len)?;
        let pager = Self {
            file,
            cache: Mutex::new(PageCache::new(cache_bytes / PAGE_SIZE)),
            pinned: PinnedTx::default(),
        };
        Ok((pager, meta))
    }

    pub(crate) fn read_page(&self, page_id: u64) -> Result<Arc<[u8; PAGE_SIZE]>, KvError> {
        if page_id < FIRST_DATA_PAGE {
            return Err(KvError::Corrupt);
        }
        {
            let mut cache = self.lock_cache();
            if let Some(page) = cache.get(page_id) {
                return Ok(page);
            }
            cache.misses = cache.misses.saturating_add(1);
        }
        let offset = page_id
            .checked_mul(u64::try_from(PAGE_SIZE).map_err(|_| KvError::LengthOverflow)?)
            .ok_or(KvError::Corrupt)?;
        let mut buf = [0u8; PAGE_SIZE];
        read_at_exact(&self.file, offset, &mut buf)?;
        verify_page(&buf, page_id)?;
        let arc = Arc::new(buf);
        self.lock_cache().insert(page_id, Arc::clone(&arc));
        Ok(arc)
    }

    pub(crate) fn write_page_raw(
        &self,
        page_id: u64,
        page: &[u8; PAGE_SIZE],
    ) -> Result<(), KvError> {
        if page_id < FIRST_DATA_PAGE {
            return Err(KvError::Corrupt);
        }
        let offset = page_id
            .checked_mul(u64::try_from(PAGE_SIZE).map_err(|_| KvError::LengthOverflow)?)
            .ok_or(KvError::LengthOverflow)?;
        write_at_all(&self.file, offset, page)
    }

    pub(crate) fn cache_page(&self, page_id: u64, page: Arc<[u8; PAGE_SIZE]>) {
        self.lock_cache().insert(page_id, page);
    }

    pub(crate) fn sync_data(&self) -> Result<(), KvError> {
        self.file.sync_data().map_err(|error| io_error(&error))
    }

    /// The other meta slot when it holds a different valid generation, for
    /// keeping its referenced blobs alive until it is overwritten.
    pub(crate) fn stale_meta(&self, current: &Meta) -> Option<Meta> {
        let slot = current.tx_id.wrapping_add(1) % 2;
        let offset = slot.checked_mul(u64::try_from(PAGE_SIZE).ok()?)?;
        let mut buf = [0u8; PAGE_SIZE];
        read_at_exact(&self.file, offset, &mut buf).ok()?;
        let meta = Meta::decode(&buf).ok()?;
        (meta.store_id == current.store_id && meta.tx_id != current.tx_id).then_some(meta)
    }

    pub(crate) fn write_meta(&self, meta: &Meta) -> Result<(), KvError> {
        let encoded = meta.encode()?;
        let slot = meta.tx_id % 2;
        let offset = slot * u64::try_from(PAGE_SIZE).map_err(|_| KvError::LengthOverflow)?;
        write_at_all(&self.file, offset, &encoded)?;
        self.file.sync_data().map_err(|error| io_error(&error))
    }

    pub(crate) fn file_len(&self) -> Result<u64, KvError> {
        Ok(self
            .file
            .metadata()
            .map_err(|error| io_error(&error))?
            .len())
    }

    pub(crate) fn cache_stats(&self) -> (usize, usize, u64, u64) {
        let cache = self.lock_cache();
        (cache.occupied, cache.slots.len(), cache.hits, cache.misses)
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, PageCache> {
        match self.cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Manages `CoW` page allocation and deferred freelist persistence during a
/// checkpoint commit.
#[derive(Debug)]
pub(crate) struct PageAllocator<'a> {
    pager: &'a Pager,
    pub page_count: u64,
    pub free_list_head: u64,
    tx_id: u64,
    safe_tx: u64,
    loaded_free: Vec<(u64, u64)>,
    reusable: Vec<u64>,
    newly_freed: Vec<u64>,
}

impl<'a> PageAllocator<'a> {
    pub(crate) fn new(pager: &'a Pager, meta: &Meta, new_tx_id: u64) -> Result<Self, KvError> {
        let safe_tx = meta.tx_id.saturating_sub(1).min(pager.pinned.oldest());
        let mut alloc = Self {
            pager,
            page_count: meta.page_count,
            free_list_head: meta.free_list_head,
            tx_id: new_tx_id,
            safe_tx,
            loaded_free: Vec::new(),
            reusable: Vec::new(),
            newly_freed: Vec::new(),
        };
        alloc.load_one_freelist_page()?;
        Ok(alloc)
    }

    pub(crate) fn alloc(&mut self) -> Result<u64, KvError> {
        if let Some(page_id) = self.reusable.pop() {
            return Ok(page_id);
        }
        let id = self.page_count;
        self.page_count = id.checked_add(1).ok_or(KvError::LengthOverflow)?;
        Ok(id)
    }

    pub(crate) fn free_later(&mut self, page_id: u64) {
        if page_id >= FIRST_DATA_PAGE {
            self.newly_freed.push(page_id);
        }
    }

    /// Writes pending freed entries to fresh freelist pages and returns the new
    /// freelist head page ID.
    pub(crate) fn finish(mut self) -> Result<(u64, u64), KvError> {
        // Re-queue any un-reused entries we popped from the old head page.
        let mut entries = self.loaded_free;
        for page_id in self.reusable {
            entries.push((0, page_id));
        }
        for page_id in self.newly_freed {
            entries.push((self.tx_id, page_id));
        }

        let mut head = self.free_list_head;
        let mut offset = 0usize;
        while offset < entries.len() {
            let end = (offset + FREELIST_CAP).min(entries.len());
            let slice = entries.get(offset..end).ok_or(KvError::Corrupt)?;
            let page_id = self.page_count;
            self.page_count = page_id.checked_add(1).ok_or(KvError::LengthOverflow)?;
            let mut page = [0u8; PAGE_SIZE];
            let count = u16::try_from(slice.len()).map_err(|_| KvError::LengthOverflow)?;
            write_header(&mut page, *MAGIC_FREELIST, 0, count, page_id, self.tx_id);
            page[HEADER_LEN..FREELIST_HEADER_LEN].copy_from_slice(&head.to_le_bytes());
            for (i, &(freed_at, free_id)) in slice.iter().enumerate() {
                let pos = FREELIST_HEADER_LEN + i * FREELIST_ENTRY_LEN;
                page[pos..pos + 8].copy_from_slice(&freed_at.to_le_bytes());
                page[pos + 8..pos + 16].copy_from_slice(&free_id.to_le_bytes());
            }
            seal_page(&mut page);
            self.pager.write_page_raw(page_id, &page)?;
            head = page_id;
            offset = end;
        }
        Ok((self.page_count, head))
    }

    fn load_one_freelist_page(&mut self) -> Result<(), KvError> {
        if self.free_list_head == 0 {
            return Ok(());
        }
        let head = self.free_list_head;
        let page = self.pager.read_page(head)?;
        if page.get(0..4) != Some(MAGIC_FREELIST.as_slice()) {
            return Err(KvError::Corrupt);
        }
        let count = usize::from(read_u16(page.as_slice(), 6)?);
        let next = read_u64(page.as_slice(), HEADER_LEN)?;
        if count > FREELIST_CAP || next >= self.page_count {
            return Err(KvError::Corrupt);
        }
        let mut kept = Vec::new();
        for i in 0..count {
            let pos = FREELIST_HEADER_LEN + i * FREELIST_ENTRY_LEN;
            let freed_at = read_u64(page.as_slice(), pos)?;
            let free_id = read_u64(page.as_slice(), pos + 8)?;
            if free_id < FIRST_DATA_PAGE || free_id >= self.page_count {
                return Err(KvError::Corrupt);
            }
            if freed_at <= self.safe_tx {
                self.reusable.push(free_id);
            } else {
                kept.push((freed_at, free_id));
            }
        }
        self.free_list_head = next;
        // Schedule the consumed freelist page itself for deferred reuse.
        self.newly_freed.push(head);
        self.loaded_free = kept;
        Ok(())
    }
}

pub(crate) fn write_header(
    page: &mut [u8; PAGE_SIZE],
    magic: [u8; 4],
    flags: u16,
    count: u16,
    page_id: u64,
    tx_id: u64,
) {
    page[0..4].copy_from_slice(&magic);
    page[4..6].copy_from_slice(&flags.to_le_bytes());
    page[6..8].copy_from_slice(&count.to_le_bytes());
    page[8..16].copy_from_slice(&page_id.to_le_bytes());
    page[16..24].copy_from_slice(&tx_id.to_le_bytes());
}

pub(crate) fn seal_page(page: &mut [u8; PAGE_SIZE]) {
    let crc = crc32c(&page[0..BODY_END]);
    page[BODY_END..PAGE_SIZE].copy_from_slice(&crc.to_le_bytes());
}

fn verify_crc(page: &[u8; PAGE_SIZE]) -> Result<(), KvError> {
    let stored = read_u32(page, BODY_END)?;
    if stored != crc32c(&page[0..BODY_END]) {
        return Err(KvError::Corrupt);
    }
    Ok(())
}

fn verify_page(page: &[u8; PAGE_SIZE], expected_page_id: u64) -> Result<(), KvError> {
    verify_crc(page)?;
    let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
    if magic != MAGIC_LEAF.as_slice()
        && magic != MAGIC_BRANCH.as_slice()
        && magic != MAGIC_FREELIST.as_slice()
    {
        return Err(KvError::Corrupt);
    }
    let stored_id = read_u64(page, 8)?;
    if stored_id != expected_page_id {
        return Err(KvError::Corrupt);
    }
    Ok(())
}

fn read_best_meta(file: &File, file_len: u64) -> Result<Meta, KvError> {
    let page_size_u64 = u64::try_from(PAGE_SIZE).map_err(|_| KvError::LengthOverflow)?;
    if file_len < page_size_u64 * 2 {
        return Err(KvError::Corrupt);
    }
    let mut best: Option<Meta> = None;
    for slot in 0..2u64 {
        let mut buf = [0u8; PAGE_SIZE];
        if read_at_exact(file, slot * page_size_u64, &mut buf).is_err() {
            continue;
        }
        if let Ok(meta) = Meta::decode(&buf) {
            let replace = match &best {
                None => true,
                Some(current) => meta.tx_id > current.tx_id,
            };
            if replace {
                best = Some(meta);
            }
        }
    }
    let meta = best.ok_or(KvError::Corrupt)?;
    let needed = meta
        .page_count
        .checked_mul(page_size_u64)
        .ok_or(KvError::Corrupt)?;
    if file_len < needed {
        return Err(KvError::Corrupt);
    }
    Ok(meta)
}

pub(crate) fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, KvError> {
    let slice = bytes.get(offset..offset + 2).ok_or(KvError::Corrupt)?;
    Ok(u16::from_le_bytes(
        slice.try_into().map_err(|_| KvError::Corrupt)?,
    ))
}

pub(crate) fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, KvError> {
    let slice = bytes.get(offset..offset + 4).ok_or(KvError::Corrupt)?;
    Ok(u32::from_le_bytes(
        slice.try_into().map_err(|_| KvError::Corrupt)?,
    ))
}

pub(crate) fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, KvError> {
    let slice = bytes.get(offset..offset + 8).ok_or(KvError::Corrupt)?;
    Ok(u64::from_le_bytes(
        slice.try_into().map_err(|_| KvError::Corrupt)?,
    ))
}

#[cfg(unix)]
fn read_at_exact(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), KvError> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let read = file
            .read_at(buf, offset)
            .map_err(|error| io_error(&error))?;
        if read == 0 {
            return Err(KvError::Corrupt);
        }
        offset = offset
            .checked_add(u64::try_from(read).map_err(|_| KvError::Corrupt)?)
            .ok_or(KvError::Corrupt)?;
        buf = &mut buf[read..];
    }
    Ok(())
}

#[cfg(unix)]
fn write_at_all(file: &File, mut offset: u64, mut buf: &[u8]) -> Result<(), KvError> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let written = file
            .write_at(buf, offset)
            .map_err(|error| io_error(&error))?;
        if written == 0 {
            return Err(KvError::Io("short write to data.db".to_owned()));
        }
        offset = offset
            .checked_add(u64::try_from(written).map_err(|_| KvError::LengthOverflow)?)
            .ok_or(KvError::LengthOverflow)?;
        buf = &buf[written..];
    }
    Ok(())
}

#[cfg(windows)]
fn read_at_exact(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), KvError> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let read = file
            .seek_read(buf, offset)
            .map_err(|error| io_error(&error))?;
        if read == 0 {
            return Err(KvError::Corrupt);
        }
        offset = offset
            .checked_add(u64::try_from(read).map_err(|_| KvError::Corrupt)?)
            .ok_or(KvError::Corrupt)?;
        buf = &mut buf[read..];
    }
    Ok(())
}

#[cfg(windows)]
fn write_at_all(file: &File, mut offset: u64, mut buf: &[u8]) -> Result<(), KvError> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file
            .seek_write(buf, offset)
            .map_err(|error| io_error(&error))?;
        if written == 0 {
            return Err(KvError::Io("short write to data.db".to_owned()));
        }
        offset = offset
            .checked_add(u64::try_from(written).map_err(|_| KvError::LengthOverflow)?)
            .ok_or(KvError::LengthOverflow)?;
        buf = &buf[written..];
    }
    Ok(())
}

fn io_error(error: &io::Error) -> KvError {
    KvError::Io(error.to_string())
}
