#![no_main]
#![forbid(unsafe_code)]

//! Totality target for durable storage recovery (`ae-storage-kv::DurableStore` and `ae-storage::DurablePartition`).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct ScratchDirs {
    kv: PathBuf,
    partition: PathBuf,
}

impl ScratchDirs {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ae-fuzz-storage-{}-{id}", std::process::id()));
        let kv = root.join("kv");
        let partition = root.join("partition");
        let _ = fs::create_dir_all(&kv);
        let _ = fs::create_dir_all(&partition);
        Self { kv, partition }
    }
}

thread_local! {
    static SCRATCH: RefCell<ScratchDirs> = RefCell::new(ScratchDirs::new());
}

fn split_three(data: &[u8]) -> (&[u8], &[u8], &[u8]) {
    if data.len() < 4 {
        return (data, &[], &[]);
    }
    let a = usize::from(u16::from_le_bytes([data[0], data[1]])) % (data.len() - 4).max(1);
    let rest = &data[4..];
    let a = a.min(rest.len());
    let (first, tail) = rest.split_at(a);
    let b = usize::from(u16::from_le_bytes([data[2], data[3]])) % tail.len().max(1);
    let b = b.min(tail.len());
    let (second, third) = tail.split_at(b);
    (first, second, third)
}

fuzz_target!(|data: &[u8]| {
    let bounded = data.get(..65_536).unwrap_or(data);
    let (a, b, c) = split_three(bounded);
    SCRATCH.with(|cell| {
        let dirs = cell.borrow();
        let _ = fs::write(dirs.kv.join("snapshot"), a);
        let _ = fs::write(dirs.kv.join("wal"), b);
        let _ = ae_storage_kv::DurableStore::open(&dirs.kv);

        let _ = fs::write(dirs.partition.join("meta"), a);
        let _ = fs::write(dirs.partition.join("head"), b);
        let _ = fs::write(dirs.partition.join("rev-0000000000000001"), c);
        let _ = ae_storage::DurablePartition::open(&dirs.partition);
    });
});
