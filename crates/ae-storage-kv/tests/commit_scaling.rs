#![allow(clippy::cast_precision_loss)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ae_storage_kv::{DurableStore, KvError};

/// Commits that warm the allocator and the page cache of a fresh log segment.
const WARM_COMMITS: usize = 64;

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
        let name = format!("ae-kv-scaling-{label}-{}-{id}-{ticks}", std::process::id());
        let path = std::env::temp_dir().join(name);
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fill_inline_db(
    store: &mut DurableStore,
    target_bytes: usize,
    value_size: usize,
    batch_size: usize,
) -> Result<(), KvError> {
    let total_records = target_bytes.div_ceil(value_size);
    let mut payload = vec![0xA5u8; value_size];
    let mut index = 0usize;
    while index < total_records {
        let mut tx = store.transaction();
        let end = (index + batch_size).min(total_records);
        while index < end {
            let key = format!("k/{index:08}");
            let byte = u8::try_from(index & 0xff).unwrap_or(0);
            payload[0] = byte;
            tx.insert(key.as_bytes(), &payload)?;
            index += 1;
        }
        store.commit(tx)?;
    }
    store.compact()?;
    Ok(())
}

fn timed_commit(store: &mut DurableStore, index: usize) -> Result<Duration, KvError> {
    let key = format!("probe/{index:06}");
    let value = format!("val-{index:06}-0123456789abcdef0123456789abcdef");
    let start = Instant::now();
    let mut tx = store.transaction();
    tx.insert(key.as_bytes(), value.as_bytes())?;
    store.commit(tx)?;
    Ok(start.elapsed())
}

/// Median commit time of two stores measured in alternation, so that clock
/// frequency, scheduling, and page cache changes reach both of them alike.
fn paired_median_commit_times(
    first: &mut DurableStore,
    second: &mut DurableStore,
    iterations: usize,
) -> Result<(Duration, Duration), KvError> {
    let mut first_samples = Vec::with_capacity(iterations);
    let mut second_samples = Vec::with_capacity(iterations);
    for index in 0..WARM_COMMITS + iterations {
        let (a, b) = if index % 2 == 0 {
            let a = timed_commit(first, index)?;
            (a, timed_commit(second, index)?)
        } else {
            let b = timed_commit(second, index)?;
            (timed_commit(first, index)?, b)
        };
        if index >= WARM_COMMITS {
            first_samples.push(a);
            second_samples.push(b);
        }
    }
    first_samples.sort();
    second_samples.sort();
    Ok((
        first_samples[iterations / 2],
        second_samples[iterations / 2],
    ))
}

fn current_rss_bytes() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    let kb = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kb * 1024)
}

#[test]
fn commit_cost_does_not_scale_with_db_size_medium() -> Result<(), KvError> {
    let value_size = 3_584;
    let small_dir = TempDir::new("1m");
    let mut small = DurableStore::create(&small_dir.path)?;
    fill_inline_db(&mut small, 1024 * 1024, value_size, 256)?;

    let medium_dir = TempDir::new("32m");
    let mut medium = DurableStore::create(&medium_dir.path)?;
    fill_inline_db(&mut medium, 32 * 1024 * 1024, value_size, 512)?;

    let (small_median, medium_median) = paired_median_commit_times(&mut small, &mut medium, 2_001)?;

    let small_ns = small_median.as_nanos().max(1);
    let medium_ns = medium_median.as_nanos();
    let diff = small_ns.abs_diff(medium_ns) as f64 / (small_ns as f64);
    assert!(
        diff <= 0.10,
        "commit median scaled with DB size: 1 MiB={small_median:?}, 32 MiB={medium_median:?} (diff={:.1}%)",
        diff * 100.0
    );
    Ok(())
}

#[test]
#[ignore = "writes a 1 GiB database; run with --release -- --ignored"]
fn commit_cost_1mib_vs_1gib_within_10_percent() -> Result<(), KvError> {
    let value_size = 3_584;
    let opts = ae_storage_kv::DurableOptions {
        cache_bytes: 4 * 1024 * 1024,
        ..ae_storage_kv::DurableOptions::default()
    };
    let small_dir = TempDir::new("1m-gate");
    let mut small = DurableStore::create_with_options(&small_dir.path, opts.clone())?;
    fill_inline_db(&mut small, 1024 * 1024, value_size, 512)?;

    let large_dir = TempDir::new("1g-gate");
    let mut large = DurableStore::create_with_options(&large_dir.path, opts)?;
    fill_inline_db(&mut large, 1024 * 1024 * 1024, value_size, 2_048)?;
    let disk_bytes = large.snapshot_bytes()?;
    assert!(
        disk_bytes >= 1024 * 1024 * 1024,
        "data.db smaller than 1 GiB: {disk_bytes}"
    );

    // Read across the 1 GiB B+tree with a 4 MiB cache and check RSS stays bounded.
    let snap = large.snapshot();
    for i in (0..20_000usize).step_by(4) {
        let _ = snap.get(format!("k/{i:08}").as_bytes());
    }
    drop(snap);
    let stats = large.stats()?;
    assert!(
        stats.cached_pages <= stats.cache_capacity,
        "page cache exceeded bound: {} > {}",
        stats.cached_pages,
        stats.cache_capacity
    );
    if let Some(rss) = current_rss_bytes() {
        assert!(
            rss <= 96 * 1024 * 1024,
            "RSS exceeded bounded budget on 1 GiB DB: {:.2} MiB",
            rss as f64 / (1024.0 * 1024.0)
        );
    }

    let (small_median, large_median) = paired_median_commit_times(&mut small, &mut large, 2_505)?;

    let small_ns = small_median.as_nanos().max(1);
    let large_ns = large_median.as_nanos();
    let diff = small_ns.abs_diff(large_ns) as f64 / (small_ns as f64);
    assert!(
        diff <= 0.10,
        "1 MiB vs 1 GiB commit median differs by {:.1}%: 1 MiB={small_median:?}, 1 GiB={large_median:?} (data.db={:.1} MiB, cached_pages={}/{})",
        diff * 100.0,
        disk_bytes as f64 / (1024.0 * 1024.0),
        stats.cached_pages,
        stats.cache_capacity
    );
    Ok(())
}
