//! Reverse seek, merged scans, and the byte count agree with an ordered map
//! across the write overlay, checkpoints, reopening, and the in-memory tree.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ae_storage_kv::{Bound, DurableOptions, DurableStore, KeyRange, KvError, Snapshot, Store};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

static NEXT: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "ae-kv-ordered-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A small deterministic generator, so a failure replays exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

fn key(rng: &mut Rng) -> Vec<u8> {
    format!("k{:05}", rng.next(3_000)).into_bytes()
}

fn bound(rng: &mut Rng) -> Bound {
    match rng.next(3) {
        0 => Bound::Unbounded,
        1 => Bound::Included(key(rng)),
        _ => Bound::Excluded(key(rng)),
    }
}

fn admits(range: &KeyRange, key: &[u8]) -> bool {
    let lower = match &range.lower {
        Bound::Unbounded => true,
        Bound::Included(lo) => key >= lo.as_slice(),
        Bound::Excluded(lo) => key > lo.as_slice(),
    };
    let upper = match &range.upper {
        Bound::Unbounded => true,
        Bound::Included(hi) => key <= hi.as_slice(),
        Bound::Excluded(hi) => key < hi.as_slice(),
    };
    lower && upper
}

fn model_bytes(model: &Model) -> u64 {
    model.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum()
}

fn check(snapshot: &Snapshot, model: &Model, rng: &mut Rng) -> Result<(), KvError> {
    assert_eq!(snapshot.bytes(), model_bytes(model));
    for _ in 0..20 {
        let range = KeyRange {
            lower: bound(rng),
            upper: bound(rng),
        };
        let want: Vec<(Vec<u8>, Vec<u8>)> = model
            .iter()
            .filter(|(k, _)| admits(&range, k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(snapshot.last(&range)?, want.last().cloned(), "{range:?}");
        let got: Vec<(Vec<u8>, Vec<u8>)> = snapshot.scan(&range).take(50).collect();
        assert_eq!(
            got,
            want.iter().take(50).cloned().collect::<Vec<_>>(),
            "{range:?}"
        );
    }
    Ok(())
}

/// One batch of puts and deletes applied to both the model and a write set.
fn mutate(
    rng: &mut Rng,
    model: &mut Model,
    tx: &mut ae_storage_kv::Transaction,
) -> Result<(), KvError> {
    for _ in 0..=rng.next(80) {
        let key = key(rng);
        if rng.next(3) == 0 {
            model.remove(&key);
            tx.remove(&key)?;
        } else {
            // Some values are large enough to live in blob files.
            let len = if rng.next(50) == 0 {
                6_000
            } else {
                rng.next(120)
            };
            let len = usize::try_from(len).unwrap_or(0);
            let value = vec![u8::try_from(rng.next(256)).unwrap_or(0); len];
            tx.insert(&key, &value)?;
            model.insert(key, value);
        }
    }
    Ok(())
}

#[test]
fn paged_store_reads_match_the_model_through_checkpoints_and_reopen() -> Result<(), KvError> {
    let dir = TempDir::new();
    let options = DurableOptions {
        checkpoint_threshold_bytes: 64 * 1024,
        ..DurableOptions::default()
    };
    let mut store = DurableStore::create_with_options(&dir.0, options.clone())?;
    let mut model = Model::new();
    let mut rng = Rng(0x5EED);
    for round in 0..300 {
        let mut tx = store.transaction();
        mutate(&mut rng, &mut model, &mut tx)?;
        store.commit(tx)?;
        assert_eq!(store.bytes(), model_bytes(&model), "round {round}");
        if round % 7 == 0 {
            check(&store.snapshot(), &model, &mut rng)?;
        }
        if round % 101 == 100 {
            drop(store);
            store = DurableStore::open_with_options(&dir.0, options.clone())?;
            check(&store.snapshot(), &model, &mut rng)?;
        }
    }
    assert!(
        store.stats()?.checkpoints > 0,
        "no checkpoint was exercised"
    );
    Ok(())
}

#[test]
fn memory_tree_reads_match_the_model() -> Result<(), KvError> {
    let mut store = Store::new();
    let mut model = Model::new();
    let mut rng = Rng(0xFEED);
    for round in 0..120 {
        let mut tx = store.snapshot().transaction();
        mutate(&mut rng, &mut model, &mut tx)?;
        store.commit(tx)?;
        if round % 5 == 0 {
            check(&store.snapshot(), &model, &mut rng)?;
        }
    }
    Ok(())
}
