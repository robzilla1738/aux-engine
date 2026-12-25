//! Copy-on-write slotted-page B+tree stored in `data.db`.
//!
//! Leaf pages hold inline values up to 4 KiB and 20-byte `BlobRef` descriptors
//! for larger values. Keys over 1 KiB are also spilled to blob files so branch
//! fanout stays high for arbitrary keys. Every page read goes through the
//! bounded [`Pager`] cache with CRC32C verification.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Arc;

use crate::KvError;
use crate::blob::{self, BLOB_REF_LEN, BlobRef, MAX_INLINE_KEY_BYTES};
use crate::pager::{
    BODY_END, HEADER_LEN, MAGIC_BRANCH, MAGIC_LEAF, PAGE_SIZE, PageAllocator, Pager, read_u16,
    read_u64, seal_page, write_header,
};
use crate::tree::Bound;

const LEAF_SLOT_LEN: usize = 8; // key_off u16, key_len u16, val_off u16, val_meta u16
const LEAF_VAL_BLOB_BIT: u16 = 0x8000;
const LEAF_KEY_BLOB_BIT: u16 = 0x4000;
const LEAF_VAL_LEN_MASK: u16 = 0x3fff;
const LEAF_USABLE: usize = BODY_END - HEADER_LEN;

const BRANCH_HEADER_LEN: usize = HEADER_LEN + 8; // child_0: u64
const BRANCH_SLOT_LEN: usize = 12; // key_off u16, key_meta u16, right_child u64
const BRANCH_KEY_BLOB_BIT: u16 = 0x8000;
const BRANCH_KEY_LEN_MASK: u16 = 0x7fff;
const BRANCH_USABLE: usize = BODY_END - BRANCH_HEADER_LEN;

/// Value representation persisted in leaf pages and WAL overlay layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoredValue {
    Inline(Vec<u8>),
    Blob(BlobRef),
}

impl StoredValue {
    pub(crate) fn len_u64(&self) -> u64 {
        match self {
            Self::Inline(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            Self::Blob(blob_ref) => blob_ref.len,
        }
    }

    pub(crate) fn materialize(&self, dir: &Path) -> Result<Vec<u8>, KvError> {
        match self {
            Self::Inline(bytes) => Ok(bytes.clone()),
            Self::Blob(blob_ref) => blob::read_blob(dir, *blob_ref),
        }
    }
}

type KvPair = (Vec<u8>, Vec<u8>);

/// Mutation applied to the paged B+tree in sorted key order.
#[derive(Debug, Clone)]
pub(crate) enum BatchOp {
    Delete,
    Put(StoredValue),
}

/// Outcome of applying a sorted batch to the paged B+tree.
#[derive(Debug)]
pub(crate) struct BatchResult {
    pub root_page: u64,
    pub freed_pages: Vec<u64>,
    pub freed_blobs: Vec<u64>,
    pub entry_delta: i64,
    pub byte_delta: i64,
}

#[derive(Clone)]
struct EncodedKey {
    bytes: Vec<u8>,
    is_blob: bool,
}

#[derive(Clone)]
struct LeafEntry {
    key: EncodedKey,
    val_bytes: Vec<u8>,
    is_val_blob: bool,
}

#[derive(Clone)]
struct BranchChild {
    /// Minimum separator key for this child (required for every child after
    /// index 0; `None` only for an untouched leftmost child).
    sep: Option<EncodedKey>,
    page_id: u64,
}

/// Collects every external blob id reachable from the tree at `page_id`,
/// including value blobs and separator/key blobs.
pub(crate) fn collect_blob_ids(
    pager: &Pager,
    page_id: u64,
    out: &mut std::collections::BTreeSet<u64>,
) -> Result<(), KvError> {
    if page_id == 0 {
        return Ok(());
    }
    let page = pager.read_page(page_id)?;
    let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
    if magic == MAGIC_LEAF.as_slice() {
        let count = usize::from(read_u16(page.as_slice(), 6)?);
        for index in 0..count {
            let entry = leaf_read_raw_entry(&page, index)?;
            if entry.is_val_blob {
                out.insert(BlobRef::decode(&entry.val_bytes)?.id);
            }
            if entry.key.is_blob {
                out.insert(BlobRef::decode(&entry.key.bytes)?.id);
            }
        }
        return Ok(());
    }
    if magic != MAGIC_BRANCH.as_slice() {
        return Err(KvError::Corrupt);
    }
    let count = usize::from(read_u16(page.as_slice(), 6)?);
    for index in 0..count {
        let sep = branch_read_raw_sep(&page, index)?;
        if sep.is_blob {
            out.insert(BlobRef::decode(&sep.bytes)?.id);
        }
    }
    for child in 0..=count {
        collect_blob_ids(pager, branch_child(&page, child)?, out)?;
    }
    Ok(())
}

/// Point lookup through the bounded page cache.
pub(crate) fn get(
    pager: &Pager,
    dir: &Path,
    mut page_id: u64,
    target: &[u8],
) -> Result<Option<Vec<u8>>, KvError> {
    if page_id == 0 {
        return Ok(None);
    }
    loop {
        let page = pager.read_page(page_id)?;
        let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
        if magic == MAGIC_LEAF.as_slice() {
            let Some(slot_idx) = leaf_find(&page, dir, target)? else {
                return Ok(None);
            };
            return leaf_read_value_bytes(&page, dir, slot_idx).map(Some);
        }
        if magic == MAGIC_BRANCH.as_slice() {
            let child_idx = branch_child_index(&page, dir, target)?;
            page_id = branch_child(&page, child_idx)?;
            continue;
        }
        return Err(KvError::Corrupt);
    }
}

/// Point lookup returning only the stored value length without reading blobs.
pub(crate) fn get_value_len(
    pager: &Pager,
    dir: &Path,
    mut page_id: u64,
    target: &[u8],
) -> Result<Option<u64>, KvError> {
    if page_id == 0 {
        return Ok(None);
    }
    loop {
        let page = pager.read_page(page_id)?;
        let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
        if magic == MAGIC_LEAF.as_slice() {
            let Some(slot_idx) = leaf_find(&page, dir, target)? else {
                return Ok(None);
            };
            return Ok(Some(leaf_read_value_len(&page, slot_idx)?));
        }
        if magic == MAGIC_BRANCH.as_slice() {
            let child_idx = branch_child_index(&page, dir, target)?;
            page_id = branch_child(&page, child_idx)?;
            continue;
        }
        return Err(KvError::Corrupt);
    }
}

/// The greatest key in the subtree at `page_id` that `upper` admits.
pub(crate) fn last_key(
    pager: &Pager,
    dir: &Path,
    page_id: u64,
    upper: &Bound,
) -> Result<Option<Vec<u8>>, KvError> {
    if page_id == 0 {
        return Ok(None);
    }
    let page = pager.read_page(page_id)?;
    let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
    if magic == MAGIC_LEAF.as_slice() {
        let end = match upper {
            Bound::Unbounded => usize::from(read_u16(page.as_slice(), 6)?),
            Bound::Included(key) => leaf_lower_index(&page, dir, &Bound::Excluded(key.clone()))?,
            Bound::Excluded(key) => leaf_lower_index(&page, dir, &Bound::Included(key.clone()))?,
        };
        return match end.checked_sub(1) {
            Some(index) => leaf_read_key_bytes(&page, dir, index).map(Some),
            None => Ok(None),
        };
    }
    if magic != MAGIC_BRANCH.as_slice() {
        return Err(KvError::Corrupt);
    }
    let start = match upper {
        Bound::Unbounded => usize::from(read_u16(page.as_slice(), 6)?),
        Bound::Included(key) | Bound::Excluded(key) => branch_child_index(&page, dir, key)?,
    };
    // Usually the first child answers; the one before it does when every key
    // here is at or past the bound.
    for index in (0..=start).rev() {
        if let Some(key) = last_key(pager, dir, branch_child(&page, index)?, upper)? {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// Cursor streaming keys straight out of cached leaf pages.
pub(crate) struct PagedCursor {
    pager: Arc<Pager>,
    dir: std::path::PathBuf,
    stack: Vec<(Arc<[u8; PAGE_SIZE]>, usize)>,
    upper: Bound,
    error: Option<KvError>,
}

impl std::fmt::Debug for PagedCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedCursor")
            .field("depth", &self.stack.len())
            .field("has_error", &self.error.is_some())
            .finish_non_exhaustive()
    }
}

impl PagedCursor {
    pub(crate) fn new(
        pager: Arc<Pager>,
        dir: std::path::PathBuf,
        root_page: u64,
        lower: &Bound,
        upper: Bound,
    ) -> Self {
        let mut cursor = Self {
            pager,
            dir,
            stack: Vec::new(),
            upper,
            error: None,
        };
        if root_page != 0
            && let Err(error) = cursor.descend(root_page, lower)
        {
            cursor.error = Some(error);
            cursor.stack.clear();
        }
        cursor
    }

    pub(crate) fn error(&self) -> Option<&KvError> {
        self.error.as_ref()
    }

    fn descend(&mut self, mut page_id: u64, lower: &Bound) -> Result<(), KvError> {
        loop {
            let page = self.pager.read_page(page_id)?;
            let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
            if magic == MAGIC_LEAF.as_slice() {
                let start = leaf_lower_index(&page, &self.dir, lower)?;
                self.stack.push((page, start));
                return Ok(());
            }
            if magic == MAGIC_BRANCH.as_slice() {
                let child_idx = match lower {
                    Bound::Unbounded => 0,
                    Bound::Included(key) | Bound::Excluded(key) => {
                        branch_child_index(&page, &self.dir, key)?
                    }
                };
                let child_page = branch_child(&page, child_idx)?;
                self.stack.push((page, child_idx + 1));
                page_id = child_page;
                continue;
            }
            return Err(KvError::Corrupt);
        }
    }

    fn next_entry(&mut self) -> Result<Option<KvPair>, KvError> {
        loop {
            let Some((page, next_idx)) = self.stack.last() else {
                return Ok(None);
            };
            let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
            let count = usize::from(read_u16(page.as_slice(), 6)?);
            let idx = *next_idx;

            if magic == MAGIC_LEAF.as_slice() {
                if idx >= count {
                    self.stack.pop();
                    continue;
                }
                let key = leaf_read_key_bytes(page, &self.dir, idx)?;
                if !matches!(self.upper, Bound::Unbounded) && !within_upper(&key, &self.upper) {
                    self.stack.clear();
                    return Ok(None);
                }
                let value = leaf_read_value_bytes(page, &self.dir, idx)?;
                if let Some((_, pos)) = self.stack.last_mut() {
                    *pos = idx + 1;
                }
                return Ok(Some((key, value)));
            }

            if magic == MAGIC_BRANCH.as_slice() {
                if idx > count {
                    self.stack.pop();
                    continue;
                }
                let child_page = branch_child(page, idx)?;
                if let Some((_, pos)) = self.stack.last_mut() {
                    *pos = idx + 1;
                }
                let child = self.pager.read_page(child_page)?;
                self.stack.push((child, 0));
                continue;
            }

            return Err(KvError::Corrupt);
        }
    }
}

impl Iterator for PagedCursor {
    type Item = (Vec<u8>, Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        match self.next_entry() {
            Ok(item) => item,
            Err(error) => {
                self.error = Some(error);
                self.stack.clear();
                None
            }
        }
    }
}

/// Applies a sorted slice of mutations to `root_page` via copy-on-write pages.
pub(crate) fn apply_batch(
    pager: &Pager,
    dir: &Path,
    alloc: &mut PageAllocator<'_>,
    root_page: u64,
    tx_id: u64,
    next_blob_id: &mut u64,
    ops: &[(Vec<u8>, BatchOp)],
) -> Result<BatchResult, KvError> {
    if ops.is_empty() {
        return Ok(BatchResult {
            root_page,
            freed_pages: Vec::new(),
            freed_blobs: Vec::new(),
            entry_delta: 0,
            byte_delta: 0,
        });
    }
    let mut ctx = ApplyCtx {
        pager,
        dir,
        alloc,
        tx_id,
        next_blob_id,
        freed_pages: Vec::new(),
        freed_blobs: Vec::new(),
        entry_delta: 0,
        byte_delta: 0,
    };

    let mut children = if root_page == 0 {
        let mut entries = Vec::new();
        for (key, op) in ops {
            if let BatchOp::Put(val) = op {
                let encoded_key = encode_key(ctx.dir, ctx.next_blob_id, key)?;
                let (val_bytes, is_val_blob) = encode_val(val);
                ctx.entry_delta += 1;
                ctx.byte_delta += i64_len(key.len())? + i64_u64(val.len_u64())?;
                entries.push(LeafEntry {
                    key: encoded_key,
                    val_bytes,
                    is_val_blob,
                });
            }
        }
        write_leaves(&mut ctx, &entries)?
    } else {
        apply_node(&mut ctx, root_page, ops)?
    };

    let new_root = if children.is_empty() {
        0
    } else {
        while children.len() > 1 {
            children = write_branches(&mut ctx, children)?;
        }
        children[0].page_id
    };

    Ok(BatchResult {
        root_page: new_root,
        freed_pages: ctx.freed_pages,
        freed_blobs: ctx.freed_blobs,
        entry_delta: ctx.entry_delta,
        byte_delta: ctx.byte_delta,
    })
}

struct ApplyCtx<'a, 'b> {
    pager: &'a Pager,
    dir: &'a Path,
    alloc: &'a mut PageAllocator<'b>,
    tx_id: u64,
    next_blob_id: &'a mut u64,
    freed_pages: Vec<u64>,
    freed_blobs: Vec<u64>,
    entry_delta: i64,
    byte_delta: i64,
}

fn apply_node(
    ctx: &mut ApplyCtx<'_, '_>,
    page_id: u64,
    ops: &[(Vec<u8>, BatchOp)],
) -> Result<Vec<BranchChild>, KvError> {
    let page = ctx.pager.read_page(page_id)?;
    let magic = page.get(0..4).ok_or(KvError::Corrupt)?;
    ctx.freed_pages.push(page_id);
    if magic == MAGIC_LEAF.as_slice() {
        apply_leaf(ctx, &page, ops)
    } else if magic == MAGIC_BRANCH.as_slice() {
        apply_branch(ctx, &page, ops)
    } else {
        Err(KvError::Corrupt)
    }
}

fn apply_leaf(
    ctx: &mut ApplyCtx<'_, '_>,
    page: &[u8; PAGE_SIZE],
    ops: &[(Vec<u8>, BatchOp)],
) -> Result<Vec<BranchChild>, KvError> {
    let count = usize::from(read_u16(page, 6)?);
    let mut merged = Vec::with_capacity(count + ops.len());
    let mut leaf_idx = 0usize;
    let mut op_idx = 0usize;

    while leaf_idx < count || op_idx < ops.len() {
        match (leaf_idx < count, op_idx < ops.len()) {
            (true, false) => {
                merged.push(leaf_read_raw_entry(page, leaf_idx)?);
                leaf_idx += 1;
            }
            (false, true) => {
                let (key, op) = &ops[op_idx];
                if let BatchOp::Put(val) = op {
                    let encoded_key = encode_key(ctx.dir, ctx.next_blob_id, key)?;
                    let (val_bytes, is_val_blob) = encode_val(val);
                    ctx.entry_delta += 1;
                    ctx.byte_delta += i64_len(key.len())? + i64_u64(val.len_u64())?;
                    merged.push(LeafEntry {
                        key: encoded_key,
                        val_bytes,
                        is_val_blob,
                    });
                }
                op_idx += 1;
            }
            (true, true) => {
                let (op_key, op) = &ops[op_idx];
                let ordering = leaf_compare_key(page, ctx.dir, leaf_idx, op_key)?;
                match ordering {
                    Ordering::Less => {
                        merged.push(leaf_read_raw_entry(page, leaf_idx)?);
                        leaf_idx += 1;
                    }
                    Ordering::Greater => {
                        if let BatchOp::Put(val) = op {
                            let encoded_key = encode_key(ctx.dir, ctx.next_blob_id, op_key)?;
                            let (val_bytes, is_val_blob) = encode_val(val);
                            ctx.entry_delta += 1;
                            ctx.byte_delta += i64_len(op_key.len())? + i64_u64(val.len_u64())?;
                            merged.push(LeafEntry {
                                key: encoded_key,
                                val_bytes,
                                is_val_blob,
                            });
                        }
                        op_idx += 1;
                    }
                    Ordering::Equal => {
                        let old_entry = leaf_read_raw_entry(page, leaf_idx)?;
                        let old_val_len = leaf_read_value_len(page, leaf_idx)?;
                        if old_entry.is_val_blob
                            && let Ok(old_ref) = BlobRef::decode(&old_entry.val_bytes)
                        {
                            ctx.freed_blobs.push(old_ref.id);
                        }
                        match op {
                            BatchOp::Delete => {
                                if old_entry.key.is_blob
                                    && let Ok(key_ref) = BlobRef::decode(&old_entry.key.bytes)
                                {
                                    ctx.freed_blobs.push(key_ref.id);
                                }
                                ctx.entry_delta -= 1;
                                ctx.byte_delta -= i64_len(op_key.len())? + i64_u64(old_val_len)?;
                            }
                            BatchOp::Put(val) => {
                                let (val_bytes, is_val_blob) = encode_val(val);
                                ctx.byte_delta += i64_u64(val.len_u64())? - i64_u64(old_val_len)?;
                                merged.push(LeafEntry {
                                    key: old_entry.key,
                                    val_bytes,
                                    is_val_blob,
                                });
                            }
                        }
                        leaf_idx += 1;
                        op_idx += 1;
                    }
                }
            }
            (false, false) => break,
        }
    }

    write_leaves(ctx, &merged)
}

fn apply_branch(
    ctx: &mut ApplyCtx<'_, '_>,
    page: &[u8; PAGE_SIZE],
    ops: &[(Vec<u8>, BatchOp)],
) -> Result<Vec<BranchChild>, KvError> {
    let count = usize::from(read_u16(page, 6)?);
    let mut new_children = Vec::with_capacity(count + 2);
    let mut op_start = 0usize;

    for child_idx in 0..=count {
        let child_page = branch_child(page, child_idx)?;
        let op_end = if child_idx < count {
            let mut idx = op_start;
            while idx < ops.len()
                && branch_compare_sep(page, ctx.dir, child_idx, &ops[idx].0)? == Ordering::Greater
            {
                idx += 1;
            }
            idx
        } else {
            ops.len()
        };

        let left_sep = if child_idx == 0 {
            None
        } else {
            Some(branch_read_raw_sep(page, child_idx - 1)?)
        };

        let slice = ops.get(op_start..op_end).ok_or(KvError::Corrupt)?;
        if slice.is_empty() {
            new_children.push(BranchChild {
                sep: left_sep,
                page_id: child_page,
            });
        } else {
            let updated = apply_node(ctx, child_page, slice)?;
            for (pos, mut child) in updated.into_iter().enumerate() {
                if pos == 0 && child_idx > 0 && child.sep.is_none() {
                    child.sep.clone_from(&left_sep);
                }
                new_children.push(child);
            }
        }
        op_start = op_end;
    }

    if new_children.is_empty() {
        return Ok(Vec::new());
    }
    if new_children.len() == 1 {
        return Ok(new_children);
    }
    write_branches(ctx, new_children)
}

fn write_leaves(
    ctx: &mut ApplyCtx<'_, '_>,
    entries: &[LeafEntry],
) -> Result<Vec<BranchChild>, KvError> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let total_bytes: usize = entries
        .iter()
        .map(|entry| LEAF_SLOT_LEN + entry.key.bytes.len() + entry.val_bytes.len())
        .sum();
    let chunks = partition_by_bytes(entries, LEAF_USABLE, total_bytes, |entry| {
        LEAF_SLOT_LEN + entry.key.bytes.len() + entry.val_bytes.len()
    })?;

    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let page_id = ctx.alloc.alloc()?;
        let mut page = [0u8; PAGE_SIZE];
        let count = u16::try_from(chunk.len()).map_err(|_| KvError::LengthOverflow)?;
        write_header(&mut page, *MAGIC_LEAF, 0, count, page_id, ctx.tx_id);

        let mut cell_end = BODY_END;
        let mut slot_pos = HEADER_LEN;
        for entry in chunk {
            let key_len = entry.key.bytes.len();
            let val_len = entry.val_bytes.len();
            let key_start = cell_end.checked_sub(key_len).ok_or(KvError::Corrupt)?;
            page[key_start..cell_end].copy_from_slice(&entry.key.bytes);
            cell_end = key_start;

            let val_start = cell_end.checked_sub(val_len).ok_or(KvError::Corrupt)?;
            page[val_start..cell_end].copy_from_slice(&entry.val_bytes);
            cell_end = val_start;

            let mut val_meta = u16::try_from(val_len).map_err(|_| KvError::LengthOverflow)?;
            if entry.is_val_blob {
                val_meta |= LEAF_VAL_BLOB_BIT;
            }
            if entry.key.is_blob {
                val_meta |= LEAF_KEY_BLOB_BIT;
            }
            page[slot_pos..slot_pos + 2].copy_from_slice(
                &u16::try_from(key_start)
                    .map_err(|_| KvError::LengthOverflow)?
                    .to_le_bytes(),
            );
            page[slot_pos + 2..slot_pos + 4].copy_from_slice(
                &u16::try_from(key_len)
                    .map_err(|_| KvError::LengthOverflow)?
                    .to_le_bytes(),
            );
            page[slot_pos + 4..slot_pos + 6].copy_from_slice(
                &u16::try_from(val_start)
                    .map_err(|_| KvError::LengthOverflow)?
                    .to_le_bytes(),
            );
            page[slot_pos + 6..slot_pos + 8].copy_from_slice(&val_meta.to_le_bytes());
            slot_pos += LEAF_SLOT_LEN;
        }
        if slot_pos > cell_end {
            return Err(KvError::Corrupt);
        }
        seal_page(&mut page);
        ctx.pager.write_page_raw(page_id, &page)?;
        ctx.pager.cache_page(page_id, Arc::new(page));
        out.push(BranchChild {
            sep: Some(chunk[0].key.clone()),
            page_id,
        });
    }
    Ok(out)
}

fn write_branches(
    ctx: &mut ApplyCtx<'_, '_>,
    children: Vec<BranchChild>,
) -> Result<Vec<BranchChild>, KvError> {
    if children.len() <= 1 {
        return Ok(children);
    }
    // Every child after index 0 must carry a separator key.
    let mut seps_cost = 0usize;
    for child in children.iter().skip(1) {
        let sep = child.sep.as_ref().ok_or(KvError::Corrupt)?;
        seps_cost += BRANCH_SLOT_LEN + sep.bytes.len();
    }
    let chunks = split_branch_children(&children, seps_cost)?;
    let mut out = Vec::with_capacity(chunks.len());

    for chunk in chunks {
        let page_id = ctx.alloc.alloc()?;
        let mut page = [0u8; PAGE_SIZE];
        let sep_count = u16::try_from(chunk.len() - 1).map_err(|_| KvError::LengthOverflow)?;
        write_header(&mut page, *MAGIC_BRANCH, 0, sep_count, page_id, ctx.tx_id);
        page[HEADER_LEN..BRANCH_HEADER_LEN].copy_from_slice(&chunk[0].page_id.to_le_bytes());

        let mut cell_end = BODY_END;
        let mut slot_pos = BRANCH_HEADER_LEN;
        for child in chunk.iter().skip(1) {
            let sep = child.sep.as_ref().ok_or(KvError::Corrupt)?;
            let key_len = sep.bytes.len();
            let key_start = cell_end.checked_sub(key_len).ok_or(KvError::Corrupt)?;
            page[key_start..cell_end].copy_from_slice(&sep.bytes);
            cell_end = key_start;

            let mut key_meta = u16::try_from(key_len).map_err(|_| KvError::LengthOverflow)?;
            if sep.is_blob {
                key_meta |= BRANCH_KEY_BLOB_BIT;
            }
            page[slot_pos..slot_pos + 2].copy_from_slice(
                &u16::try_from(key_start)
                    .map_err(|_| KvError::LengthOverflow)?
                    .to_le_bytes(),
            );
            page[slot_pos + 2..slot_pos + 4].copy_from_slice(&key_meta.to_le_bytes());
            page[slot_pos + 4..slot_pos + 12].copy_from_slice(&child.page_id.to_le_bytes());
            slot_pos += BRANCH_SLOT_LEN;
        }
        if slot_pos > cell_end {
            return Err(KvError::Corrupt);
        }
        seal_page(&mut page);
        ctx.pager.write_page_raw(page_id, &page)?;
        ctx.pager.cache_page(page_id, Arc::new(page));
        out.push(BranchChild {
            sep: chunk[0].sep.clone(),
            page_id,
        });
    }
    Ok(out)
}

fn partition_by_bytes<T>(
    items: &[T],
    max_bytes: usize,
    total_bytes: usize,
    size_of: impl Fn(&T) -> usize,
) -> Result<Vec<&[T]>, KvError> {
    if total_bytes <= max_bytes {
        return Ok(vec![items]);
    }
    let min_pages = total_bytes.div_ceil(max_bytes).max(2);
    let target = total_bytes.div_ceil(min_pages);
    let mut chunks = Vec::with_capacity(min_pages);
    let mut start = 0usize;
    let mut acc = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let cost = size_of(item);
        if cost > max_bytes {
            return Err(KvError::LengthOverflow);
        }
        if idx > start && (acc + cost > max_bytes || acc >= target) {
            chunks.push(&items[start..idx]);
            start = idx;
            acc = 0;
        }
        acc += cost;
    }
    if start < items.len() {
        chunks.push(&items[start..]);
    }
    Ok(chunks)
}

fn split_branch_children(
    children: &[BranchChild],
    total_sep_bytes: usize,
) -> Result<Vec<&[BranchChild]>, KvError> {
    if total_sep_bytes <= BRANCH_USABLE {
        return Ok(vec![children]);
    }
    let min_pages = total_sep_bytes.div_ceil(BRANCH_USABLE).max(2);
    let target = total_sep_bytes.div_ceil(min_pages);
    let mut chunks = Vec::with_capacity(min_pages);
    let mut start = 0usize;
    let mut acc = 0usize;
    for idx in 1..children.len() {
        let sep = children[idx].sep.as_ref().ok_or(KvError::Corrupt)?;
        let cost = BRANCH_SLOT_LEN + sep.bytes.len();
        let remaining = children.len() - idx;
        if idx - start >= 2 && (acc + cost > BRANCH_USABLE || (acc >= target && remaining >= 2)) {
            chunks.push(&children[start..idx]);
            start = idx;
            acc = 0;
            continue;
        }
        acc += cost;
    }
    if start < children.len() {
        // Ensure final chunk never has a lone child when we can borrow one from previous.
        if children.len() - start == 1
            && let Some(prev) = chunks.pop()
            && prev.len() >= 3
        {
            let split_at = prev.len() - 1;
            chunks.push(&prev[..split_at]);
            chunks.push(&children[start - 1..]);
        } else {
            chunks.push(&children[start..]);
        }
    }
    Ok(chunks)
}

fn encode_key(dir: &Path, next_blob_id: &mut u64, key: &[u8]) -> Result<EncodedKey, KvError> {
    if key.len() <= MAX_INLINE_KEY_BYTES {
        return Ok(EncodedKey {
            bytes: key.to_vec(),
            is_blob: false,
        });
    }
    let id = *next_blob_id;
    *next_blob_id = id.checked_add(1).ok_or(KvError::LengthOverflow)?;
    let blob_ref = blob::write_blob(dir, id, key, true)?;
    Ok(EncodedKey {
        bytes: blob_ref.encode().to_vec(),
        is_blob: true,
    })
}

fn encode_val(val: &StoredValue) -> (Vec<u8>, bool) {
    match val {
        StoredValue::Inline(bytes) => (bytes.clone(), false),
        StoredValue::Blob(blob_ref) => (blob_ref.encode().to_vec(), true),
    }
}

fn leaf_find(page: &[u8; PAGE_SIZE], dir: &Path, target: &[u8]) -> Result<Option<usize>, KvError> {
    let count = usize::from(read_u16(page, 6)?);
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match leaf_compare_key(page, dir, mid, target)? {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Ok(Some(mid)),
        }
    }
    Ok(None)
}

fn leaf_lower_index(page: &[u8; PAGE_SIZE], dir: &Path, lower: &Bound) -> Result<usize, KvError> {
    let target = match lower {
        Bound::Unbounded => return Ok(0),
        Bound::Included(key) | Bound::Excluded(key) => key.as_slice(),
    };
    let count = usize::from(read_u16(page, 6)?);
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match leaf_compare_key(page, dir, mid, target)? {
            Ordering::Less => lo = mid + 1,
            Ordering::Equal if matches!(lower, Bound::Excluded(_)) => lo = mid + 1,
            Ordering::Greater | Ordering::Equal => hi = mid,
        }
    }
    Ok(lo)
}

fn branch_child_index(page: &[u8; PAGE_SIZE], dir: &Path, target: &[u8]) -> Result<usize, KvError> {
    let count = usize::from(read_u16(page, 6)?);
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match branch_compare_sep(page, dir, mid, target)? {
            Ordering::Less | Ordering::Equal => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    Ok(lo)
}

fn branch_child(page: &[u8; PAGE_SIZE], index: usize) -> Result<u64, KvError> {
    if index == 0 {
        return read_u64(page, HEADER_LEN);
    }
    let slot_pos = BRANCH_HEADER_LEN + (index - 1) * BRANCH_SLOT_LEN;
    read_u64(page, slot_pos + 4)
}

fn branch_compare_sep(
    page: &[u8; PAGE_SIZE],
    dir: &Path,
    index: usize,
    target: &[u8],
) -> Result<Ordering, KvError> {
    let slot_pos = BRANCH_HEADER_LEN + index * BRANCH_SLOT_LEN;
    let key_off = usize::from(read_u16(page, slot_pos)?);
    let key_meta = read_u16(page, slot_pos + 2)?;
    let is_blob = (key_meta & BRANCH_KEY_BLOB_BIT) != 0;
    let key_len = usize::from(key_meta & BRANCH_KEY_LEN_MASK);
    let raw = slice_checked(page, key_off, key_len)?;
    compare_raw_key(dir, raw, is_blob, target)
}

fn branch_read_raw_sep(page: &[u8; PAGE_SIZE], index: usize) -> Result<EncodedKey, KvError> {
    let slot_pos = BRANCH_HEADER_LEN + index * BRANCH_SLOT_LEN;
    let key_off = usize::from(read_u16(page, slot_pos)?);
    let key_meta = read_u16(page, slot_pos + 2)?;
    let is_blob = (key_meta & BRANCH_KEY_BLOB_BIT) != 0;
    let key_len = usize::from(key_meta & BRANCH_KEY_LEN_MASK);
    let raw = slice_checked(page, key_off, key_len)?;
    Ok(EncodedKey {
        bytes: raw.to_vec(),
        is_blob,
    })
}

fn leaf_compare_key(
    page: &[u8; PAGE_SIZE],
    dir: &Path,
    index: usize,
    target: &[u8],
) -> Result<Ordering, KvError> {
    let slot_pos = HEADER_LEN + index * LEAF_SLOT_LEN;
    let key_off = usize::from(read_u16(page, slot_pos)?);
    let key_len = usize::from(read_u16(page, slot_pos + 2)?);
    let val_meta = read_u16(page, slot_pos + 6)?;
    let is_blob = (val_meta & LEAF_KEY_BLOB_BIT) != 0;
    let raw = slice_checked(page, key_off, key_len)?;
    compare_raw_key(dir, raw, is_blob, target)
}

fn leaf_read_key_bytes(
    page: &[u8; PAGE_SIZE],
    dir: &Path,
    index: usize,
) -> Result<Vec<u8>, KvError> {
    let slot_pos = HEADER_LEN + index * LEAF_SLOT_LEN;
    let key_off = usize::from(read_u16(page, slot_pos)?);
    let key_len = usize::from(read_u16(page, slot_pos + 2)?);
    let val_meta = read_u16(page, slot_pos + 6)?;
    let is_blob = (val_meta & LEAF_KEY_BLOB_BIT) != 0;
    let raw = slice_checked(page, key_off, key_len)?;
    if is_blob {
        let blob_ref = BlobRef::decode(raw)?;
        blob::read_blob(dir, blob_ref)
    } else {
        Ok(raw.to_vec())
    }
}

fn leaf_read_value_bytes(
    page: &[u8; PAGE_SIZE],
    dir: &Path,
    index: usize,
) -> Result<Vec<u8>, KvError> {
    let slot_pos = HEADER_LEN + index * LEAF_SLOT_LEN;
    let val_off = usize::from(read_u16(page, slot_pos + 4)?);
    let val_meta = read_u16(page, slot_pos + 6)?;
    let is_blob = (val_meta & LEAF_VAL_BLOB_BIT) != 0;
    let val_len = usize::from(val_meta & LEAF_VAL_LEN_MASK);
    let raw = slice_checked(page, val_off, val_len)?;
    if is_blob {
        if raw.len() != BLOB_REF_LEN {
            return Err(KvError::Corrupt);
        }
        blob::read_blob(dir, BlobRef::decode(raw)?)
    } else {
        Ok(raw.to_vec())
    }
}

fn leaf_read_value_len(page: &[u8; PAGE_SIZE], index: usize) -> Result<u64, KvError> {
    let slot_pos = HEADER_LEN + index * LEAF_SLOT_LEN;
    let val_off = usize::from(read_u16(page, slot_pos + 4)?);
    let val_meta = read_u16(page, slot_pos + 6)?;
    let is_blob = (val_meta & LEAF_VAL_BLOB_BIT) != 0;
    let val_len = usize::from(val_meta & LEAF_VAL_LEN_MASK);
    if is_blob {
        let raw = slice_checked(page, val_off, val_len)?;
        Ok(BlobRef::decode(raw)?.len)
    } else {
        u64::try_from(val_len).map_err(|_| KvError::Corrupt)
    }
}

fn leaf_read_raw_entry(page: &[u8; PAGE_SIZE], index: usize) -> Result<LeafEntry, KvError> {
    let slot_pos = HEADER_LEN + index * LEAF_SLOT_LEN;
    let key_off = usize::from(read_u16(page, slot_pos)?);
    let key_len = usize::from(read_u16(page, slot_pos + 2)?);
    let val_off = usize::from(read_u16(page, slot_pos + 4)?);
    let val_meta = read_u16(page, slot_pos + 6)?;
    let is_val_blob = (val_meta & LEAF_VAL_BLOB_BIT) != 0;
    let is_key_blob = (val_meta & LEAF_KEY_BLOB_BIT) != 0;
    let val_len = usize::from(val_meta & LEAF_VAL_LEN_MASK);
    let key_raw = slice_checked(page, key_off, key_len)?;
    let val_raw = slice_checked(page, val_off, val_len)?;
    if is_val_blob && val_raw.len() != BLOB_REF_LEN {
        return Err(KvError::Corrupt);
    }
    if is_key_blob && key_raw.len() != BLOB_REF_LEN {
        return Err(KvError::Corrupt);
    }
    Ok(LeafEntry {
        key: EncodedKey {
            bytes: key_raw.to_vec(),
            is_blob: is_key_blob,
        },
        val_bytes: val_raw.to_vec(),
        is_val_blob,
    })
}

fn compare_raw_key(
    dir: &Path,
    raw: &[u8],
    is_blob: bool,
    target: &[u8],
) -> Result<Ordering, KvError> {
    if !is_blob {
        return Ok(raw.cmp(target));
    }
    let blob_ref = BlobRef::decode(raw)?;
    let full = blob::read_blob(dir, blob_ref)?;
    Ok(full.as_slice().cmp(target))
}

fn slice_checked(page: &[u8; PAGE_SIZE], off: usize, len: usize) -> Result<&[u8], KvError> {
    let end = off.checked_add(len).ok_or(KvError::Corrupt)?;
    if end > BODY_END {
        return Err(KvError::Corrupt);
    }
    page.get(off..end).ok_or(KvError::Corrupt)
}

fn within_upper(key: &[u8], upper: &Bound) -> bool {
    match upper {
        Bound::Unbounded => true,
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
    }
}

fn i64_len(value: usize) -> Result<i64, KvError> {
    i64::try_from(value).map_err(|_| KvError::LengthOverflow)
}

fn i64_u64(value: u64) -> Result<i64, KvError> {
    i64::try_from(value).map_err(|_| KvError::LengthOverflow)
}
