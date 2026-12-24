use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ae_storage_kv::{DurableStore, KeyRange, KvError};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let ticks = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!("ae-kv-crash-{label}-{}-{id}-{ticks}", std::process::id());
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

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        usize::try_from(self.next_u64() % u64::try_from(upper).unwrap_or(1)).unwrap_or(0)
    }
}

fn read_all_pairs(store: &DurableStore) -> BTreeMap<Vec<u8>, Vec<u8>> {
    store.snapshot().scan(&KeyRange::all()).collect()
}

fn snapshot_files(dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, KvError> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn collect_files(
    root: &Path,
    current: &Path,
    out: &mut Vec<(PathBuf, Vec<u8>)>,
) -> Result<(), KvError> {
    for entry in fs::read_dir(current).map_err(|e| KvError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| KvError::Io(e.to_string()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| KvError::Io(e.to_string()))?
                .to_path_buf();
            let bytes = fs::read(&path).map_err(|e| KvError::Io(e.to_string()))?;
            out.push((rel, bytes));
        }
    }
    Ok(())
}

fn find_wal_files(files: &[(PathBuf, Vec<u8>)]) -> Vec<usize> {
    files
        .iter()
        .enumerate()
        .filter(|(_, (rel, _))| {
            let name = rel.to_string_lossy();
            name == "wal" || (name.starts_with("wal-") && name.ends_with(".log"))
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn is_committed_prefix(
    history: &[BTreeMap<Vec<u8>, Vec<u8>>],
    recovered: &BTreeMap<Vec<u8>, Vec<u8>>,
) -> bool {
    history.iter().any(|state| state == recovered)
}

fn run_wal_crash_sweep(iterations: usize) -> Result<(), KvError> {
    let dir = TempDir::new("wal-sweep");
    let mut store = DurableStore::create(&dir.path)?;
    let mut expected = BTreeMap::new();
    let mut history = vec![expected.clone()];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    // Mix puts, overwrites, deletes, and a > 4 KiB blob.
    for step in 0..24usize {
        let mut tx = store.transaction();
        let ops = 1 + rng.range(4);
        for op in 0..ops {
            let key = format!("k/{:02}", rng.range(16)).into_bytes();
            if rng.range(5) == 0 {
                tx.remove(&key)?;
                expected.remove(&key);
            } else {
                let len = if step == 10 && op == 0 {
                    6_000
                } else {
                    8 + rng.range(120)
                };
                let val = vec![u8::try_from((step * 7 + op) & 0xff).unwrap_or(0); len];
                tx.insert(&key, &val)?;
                expected.insert(key, val);
            }
        }
        store.commit(tx)?;
        history.push(expected.clone());
    }
    drop(store);

    let baseline = snapshot_files(&dir.path)?;
    let wal_indices = find_wal_files(&baseline);
    assert!(
        !wal_indices.is_empty(),
        "expected at least one WAL file in baseline store"
    );

    let work_dir = TempDir::new("wal-work");
    for (rel, bytes) in &baseline {
        let dest = work_dir.path.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| KvError::Io(e.to_string()))?;
        }
        fs::write(&dest, bytes).map_err(|e| KvError::Io(e.to_string()))?;
    }

    for iter in 0..iterations {
        let wal_idx = wal_indices[rng.range(wal_indices.len())];
        let (rel, orig_bytes) = &baseline[wal_idx];
        let target = work_dir.path.join(rel);

        let mut mutated = orig_bytes.clone();
        let mutation = rng.range(4);
        match mutation {
            0 => {
                // Truncate at arbitrary byte offset.
                let cut = rng.range(mutated.len().saturating_add(1));
                mutated.truncate(cut);
            }
            1 => {
                // Single-byte flip at arbitrary offset.
                if !mutated.is_empty() {
                    let pos = rng.range(mutated.len());
                    let mask = u8::try_from(1 + rng.range(255)).unwrap_or(1);
                    mutated[pos] ^= mask;
                }
            }
            2 => {
                // Trailing garbage bytes simulating torn subsequent write.
                let extra = 1 + rng.range(32);
                mutated.extend((0..extra).map(|b| u8::try_from(b & 0xff).unwrap_or(0)));
            }
            _ => {
                // Truncate plus trailing random bytes.
                let cut = rng.range(mutated.len().saturating_add(1));
                mutated.truncate(cut);
                mutated.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
            }
        }
        fs::write(&target, &mutated).map_err(|e| KvError::Io(e.to_string()))?;

        match DurableStore::open(&work_dir.path) {
            Ok(reopened) => {
                let state = read_all_pairs(&reopened);
                assert!(
                    is_committed_prefix(&history, &state),
                    "crash iter {iter} recovered invalid non-prefix state (rev={})",
                    reopened.revision()
                );
            }
            Err(KvError::Corrupt) if mutation != 0 => {
                // A bit flip or invalid trailing bytes are reported, not
                // silently truncated into a shorter history. Pure truncation
                // at a trailing frame boundary must still recover the prefix.
            }
            Err(err) => {
                return Err(KvError::Io(format!(
                    "crash iter {iter} failed to recover cleanly: {err}"
                )));
            }
        }

        // Restore original WAL file for next crash point.
        fs::write(&target, orig_bytes).map_err(|e| KvError::Io(e.to_string()))?;
    }
    Ok(())
}

#[test]
fn meta_and_blob_crash_points_recover_or_report_corrupt() -> Result<(), KvError> {
    let dir = TempDir::new("meta-blob");
    let mut store = DurableStore::create(&dir.path)?;
    let big = vec![0x42u8; 8_192];
    let mut tx = store.transaction();
    tx.insert(b"k1", b"v1")?;
    tx.insert(b"blob", &big)?;
    store.commit(tx)?;
    store.compact()?;
    let mut tx = store.transaction();
    tx.insert(b"k2", b"v2")?;
    store.commit(tx)?;
    store.compact()?;
    drop(store);

    // Leave a torn `.tmp` blob file behind; open must ignore and remove it.
    let tmp_dir = dir.path.join("blobs").join("01");
    fs::create_dir_all(&tmp_dir).map_err(|e| KvError::Io(e.to_string()))?;
    let tmp_blob = tmp_dir.join("0000000000000099.blob.tmp");
    fs::write(&tmp_blob, b"partial-blob-write").map_err(|e| KvError::Io(e.to_string()))?;

    let reopened = DurableStore::open(&dir.path)?;
    assert!(
        !tmp_blob.exists(),
        "torn .tmp blob should be removed on open"
    );
    assert_eq!(reopened.snapshot().get(b"blob"), Some(big.clone()));
    assert_eq!(
        reopened.snapshot().get(b"k2").as_deref(),
        Some(b"v2".as_slice())
    );
    drop(reopened);

    // Torn single meta slot recovers cleanly to the surviving valid meta slot.
    let data_path = dir.path.join("data.db");
    let orig = fs::read(&data_path).map_err(|e| KvError::Io(e.to_string()))?;
    let mut slot0_bad = orig.clone();
    slot0_bad[10] ^= 0xff;
    fs::write(&data_path, &slot0_bad).map_err(|e| KvError::Io(e.to_string()))?;
    let recovered = DurableStore::open(&dir.path)?;
    assert_eq!(
        recovered.snapshot().get(b"k1").as_deref(),
        Some(b"v1".as_slice())
    );
    drop(recovered);

    // Corrupting BOTH meta slots fails closed with Corrupt (never silent empty).
    let mut both_bad = orig;
    both_bad[10] ^= 0xff;
    both_bad[16_384 + 10] ^= 0xff;
    fs::write(&data_path, &both_bad).map_err(|e| KvError::Io(e.to_string()))?;
    assert_eq!(DurableStore::open(&dir.path).err(), Some(KvError::Corrupt));
    Ok(())
}

#[test]
fn wal_crash_recovery_smoke_200_points() -> Result<(), KvError> {
    run_wal_crash_sweep(200)
}

#[test]
#[ignore = "100,000 crash points gate; run with --release -- --ignored"]
fn wal_crash_recovery_100k_points() -> Result<(), KvError> {
    run_wal_crash_sweep(100_000)
}
