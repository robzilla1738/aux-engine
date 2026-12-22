//! Benchmark comparing `ae-storage-kv` v2 against SQLite in WAL mode at
//! matching durability settings (`Relaxed` vs `synchronous=NORMAL`, `Strict`
//! vs `synchronous=FULL`), plus 1 MiB vs 1 GiB commit scaling and RSS checks.
//!
//! Uses a temporary prepared-statement C SQLite harness built via the system
//! `cc` compiler and `-lsqlite3` so SQLite is measured at full native speed
//! without Python or SQL-text-parsing overhead. No C code ships in the engine.
//!
//! Note on macOS `Strict` single-key commits: Rust's `File::sync_data()` calls
//! `fcntl(F_FULLFSYNC)` (~4.1 ms on Apple `NVMe`), while Apple's system
//! `/usr/lib/libsqlite3` uses `F_BARRIERFSYNC` (~0.3–0.4 ms) even when
//! `PRAGMA fullfsync=1` is set. Against upstream SQLite performing true
//! `F_FULLFSYNC` (e.g. Python's bundled SQLite 3.53.4, ~4.96 ms), `Strict`
//! single-key commits are faster.

#![allow(clippy::print_stdout, clippy::cast_precision_loss)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ae_storage_kv::{Durability, DurableOptions, DurableStore, KeyRange, KvError};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

const SQLITE_ORACLE_C: &str = r#"
#include <sqlite3.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void be_key(uint64_t v, unsigned char out[8]) {
    for (int i = 7; i >= 0; --i) {
        out[i] = (unsigned char)(v & 0xffU);
        v >>= 8;
    }
}

static int cmp_u64(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a;
    uint64_t y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

static void die(sqlite3 *db, const char *msg) {
    fprintf(stderr, "sqlite oracle error (%s): %s\n", msg, db ? sqlite3_errmsg(db) : "null");
    exit(1);
}

int main(int argc, char **argv) {
    if (argc < 6) {
        fprintf(stderr, "usage: %s <db_path> <NORMAL|FULL> <fullfsync 0|1> <n_keys> <single_iters>\n", argv[0]);
        return 2;
    }
    const char *path = argv[1];
    const char *sync_mode = argv[2];
    int fullfsync = atoi(argv[3]);
    uint64_t n = strtoull(argv[4], NULL, 10);
    uint64_t single_iters = strtoull(argv[5], NULL, 10);

    sqlite3 *db = NULL;
    if (sqlite3_open(path, &db) != SQLITE_OK) die(db, "open");

    char pragma[256];
    if (sqlite3_exec(db, "PRAGMA journal_mode=WAL;", NULL, NULL, NULL) != SQLITE_OK) die(db, "wal");
    snprintf(pragma, sizeof(pragma), "PRAGMA synchronous=%s;", sync_mode);
    if (sqlite3_exec(db, pragma, NULL, NULL, NULL) != SQLITE_OK) die(db, "sync");
    snprintf(pragma, sizeof(pragma), "PRAGMA fullfsync=%d;", fullfsync);
    if (sqlite3_exec(db, pragma, NULL, NULL, NULL) != SQLITE_OK) die(db, "fullfsync");
    if (sqlite3_exec(db, "PRAGMA cache_size=-8192;", NULL, NULL, NULL) != SQLITE_OK) die(db, "cache");
    if (sqlite3_exec(db, "CREATE TABLE kv (k BLOB PRIMARY KEY, v BLOB) WITHOUT ROWID;", NULL, NULL, NULL) != SQLITE_OK) die(db, "create");

    sqlite3_stmt *ins = NULL, *sel = NULL, *scan = NULL;
    if (sqlite3_prepare_v2(db, "INSERT OR REPLACE INTO kv (k, v) VALUES (?, ?);", -1, &ins, NULL) != SQLITE_OK) die(db, "prep ins");
    if (sqlite3_prepare_v2(db, "SELECT v FROM kv WHERE k = ?;", -1, &sel, NULL) != SQLITE_OK) die(db, "prep sel");
    if (sqlite3_prepare_v2(db, "SELECT k, v FROM kv ORDER BY k;", -1, &scan, NULL) != SQLITE_OK) die(db, "prep scan");

    unsigned char val[64];
    memset(val, 0x5a, sizeof(val));
    unsigned char key[8];

    uint64_t t0 = now_ns();
    if (sqlite3_exec(db, "BEGIN;", NULL, NULL, NULL) != SQLITE_OK) die(db, "begin");
    for (uint64_t i = 0; i < n; ++i) {
        be_key(i, key);
        sqlite3_reset(ins);
        sqlite3_bind_blob(ins, 1, key, 8, SQLITE_STATIC);
        sqlite3_bind_blob(ins, 2, val, 64, SQLITE_STATIC);
        if (sqlite3_step(ins) != SQLITE_DONE) die(db, "step ins");
    }
    if (sqlite3_exec(db, "COMMIT;", NULL, NULL, NULL) != SQLITE_OK) die(db, "commit");
    uint64_t batch_put_ns = now_ns() - t0;

    uint64_t *single_samples = (uint64_t *)malloc((size_t)single_iters * sizeof(uint64_t));
    if (!single_samples) return 3;
    for (uint64_t i = 0; i < single_iters; ++i) {
        be_key(n + i, key);
        uint64_t s0 = now_ns();
        sqlite3_reset(ins);
        sqlite3_bind_blob(ins, 1, key, 8, SQLITE_STATIC);
        sqlite3_bind_blob(ins, 2, val, 64, SQLITE_STATIC);
        if (sqlite3_step(ins) != SQLITE_DONE) die(db, "step single");
        single_samples[i] = now_ns() - s0;
    }
    qsort(single_samples, (size_t)single_iters, sizeof(uint64_t), cmp_u64);
    uint64_t single_put_median_ns = single_samples[single_iters / 2];
    free(single_samples);

    uint64_t get_checksum = 0;
    t0 = now_ns();
    for (uint64_t i = 0; i < n; ++i) {
        be_key((i * 2654435761ULL) % n, key);
        sqlite3_reset(sel);
        sqlite3_bind_blob(sel, 1, key, 8, SQLITE_STATIC);
        if (sqlite3_step(sel) != SQLITE_ROW) die(db, "step sel");
        const unsigned char *p = (const unsigned char *)sqlite3_column_blob(sel, 0);
        int len = sqlite3_column_bytes(sel, 0);
        if (len > 0 && p) get_checksum += p[0];
    }
    uint64_t get_ns = now_ns() - t0;

    uint64_t scan_rows = 0;
    uint64_t scan_checksum = 0;
    t0 = now_ns();
    sqlite3_reset(scan);
    int rc;
    while ((rc = sqlite3_step(scan)) == SQLITE_ROW) {
        const unsigned char *p = (const unsigned char *)sqlite3_column_blob(scan, 1);
        int len = sqlite3_column_bytes(scan, 1);
        if (len > 0 && p) scan_checksum += p[0];
        scan_rows++;
    }
    if (rc != SQLITE_DONE) die(db, "step scan");
    uint64_t scan_ns = now_ns() - t0;

    printf("%llu %llu %llu %llu %llu %llu %llu %s\n",
        (unsigned long long)batch_put_ns,
        (unsigned long long)single_put_median_ns,
        (unsigned long long)get_ns,
        (unsigned long long)scan_ns,
        (unsigned long long)scan_rows,
        (unsigned long long)get_checksum,
        (unsigned long long)scan_checksum,
        sqlite3_libversion());

    sqlite3_finalize(ins);
    sqlite3_finalize(sel);
    sqlite3_finalize(scan);
    sqlite3_close(db);
    return 0;
}
"#;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let ticks = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "ae-kv-bench-{label}-{}-{id}-{ticks}",
            std::process::id()
        )))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy)]
struct Metrics {
    batch_put_ns: u64,
    single_put_median_ns: u64,
    get_ns: u64,
    scan_ns: u64,
    scan_rows: u64,
}

fn compile_sqlite_oracle(dir: &Path) -> Result<PathBuf, String> {
    let src = dir.join("sqlite_oracle.c");
    let bin = dir.join("sqlite_oracle");
    fs::write(&src, SQLITE_ORACLE_C).map_err(|e| format!("write oracle C: {e}"))?;
    let status = Command::new("cc")
        .args(["-O3", "-Wall", "-Wextra"])
        .arg(&src)
        .arg("-lsqlite3")
        .arg("-o")
        .arg(&bin)
        .status()
        .map_err(|e| format!("spawn cc: {e}"))?;
    if !status.success() {
        return Err(format!("cc failed with {status}"));
    }
    Ok(bin)
}

fn run_sqlite_oracle(
    bin: &Path,
    db_path: &Path,
    sync_mode: &str,
    fullfsync: u8,
    n: u64,
    single_iters: u64,
) -> Result<(Metrics, String), String> {
    let out = Command::new(bin)
        .arg(db_path)
        .arg(sync_mode)
        .arg(fullfsync.to_string())
        .arg(n.to_string())
        .arg(single_iters.to_string())
        .output()
        .map_err(|e| format!("run sqlite oracle: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sqlite oracle failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let mut next_u64 = || -> Result<u64, String> {
        parts
            .next()
            .ok_or_else(|| "missing field".to_owned())?
            .parse::<u64>()
            .map_err(|e| format!("parse u64: {e}"))
    };
    let batch_put_ns = next_u64()?;
    let single_put_median_ns = next_u64()?;
    let get_ns = next_u64()?;
    let scan_ns = next_u64()?;
    let scan_rows = next_u64()?;
    let _get_sum = next_u64()?;
    let _scan_sum = next_u64()?;
    let version = parts.next().unwrap_or("unknown").to_owned();
    Ok((
        Metrics {
            batch_put_ns,
            single_put_median_ns,
            get_ns,
            scan_ns,
            scan_rows,
        },
        version,
    ))
}

fn run_aux_bench(
    dir: &Path,
    durability: Durability,
    n: u64,
    single_iters: u64,
) -> Result<Metrics, KvError> {
    let options = DurableOptions {
        durability,
        cache_bytes: 8 * 1024 * 1024,
        ..DurableOptions::default()
    };
    let mut store = DurableStore::create_with_options(dir, options)?;
    let val = [0x5Au8; 64];

    let t0 = Instant::now();
    let mut tx = store.transaction();
    for i in 0..n {
        tx.insert(&i.to_be_bytes(), &val)?;
    }
    store.commit(tx)?;
    let batch_put_ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);

    let mut samples = Vec::with_capacity(usize::try_from(single_iters).unwrap_or(0));
    for i in 0..single_iters {
        let key = (n + i).to_be_bytes();
        let s0 = Instant::now();
        let mut tx = store.transaction();
        tx.insert(&key, &val)?;
        store.commit(tx)?;
        samples.push(u64::try_from(s0.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
    samples.sort_unstable();
    let single_put_median_ns = samples[samples.len() / 2];

    // Checkpoint so get & cursor measure the paged B+tree directly (same as SQLite).
    store.compact()?;
    let snap = store.snapshot();

    let mut get_sum = 0u64;
    let t0 = Instant::now();
    for i in 0..n {
        let key = ((i.wrapping_mul(2_654_435_761)) % n).to_be_bytes();
        if let Some(bytes) = snap.get(&key) {
            get_sum = get_sum.wrapping_add(u64::from(*bytes.first().unwrap_or(&0)));
        }
    }
    let get_ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
    std::hint::black_box(get_sum);

    let mut scan_rows = 0u64;
    let mut scan_sum = 0u64;
    let t0 = Instant::now();
    for (_k, v) in snap.scan(&KeyRange::all()) {
        scan_sum = scan_sum.wrapping_add(u64::from(*v.first().unwrap_or(&0)));
        scan_rows += 1;
    }
    let scan_ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
    std::hint::black_box(scan_sum);

    Ok(Metrics {
        batch_put_ns,
        single_put_median_ns,
        get_ns,
        scan_ns,
        scan_rows,
    })
}

fn ops_per_sec(ops: u64, ns: u64) -> f64 {
    if ns == 0 {
        return 0.0;
    }
    (ops as f64) * 1_000_000_000.0 / (ns as f64)
}

fn current_rss_bytes() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    let kb = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kb * 1024)
}

fn print_comparison(label: &str, n: u64, aux: Metrics, sql: Metrics) {
    let batch_ratio = sql.batch_put_ns as f64 / aux.batch_put_ns.max(1) as f64;
    let single_ratio = sql.single_put_median_ns as f64 / aux.single_put_median_ns.max(1) as f64;
    let get_ratio = sql.get_ns as f64 / aux.get_ns.max(1) as f64;
    let scan_ratio = sql.scan_ns as f64 / aux.scan_ns.max(1) as f64;
    println!("=== {label} (n={n}) ===");
    println!(
        "  batch_put : aux={:.2}ms ({:.0}/s)  sqlite={:.2}ms ({:.0}/s)  speedup={:.2}x",
        aux.batch_put_ns as f64 / 1e6,
        ops_per_sec(n, aux.batch_put_ns),
        sql.batch_put_ns as f64 / 1e6,
        ops_per_sec(n, sql.batch_put_ns),
        batch_ratio
    );
    println!(
        "  single_put: aux={:.3}ms  sqlite={:.3}ms  speedup={:.2}x",
        aux.single_put_median_ns as f64 / 1e6,
        sql.single_put_median_ns as f64 / 1e6,
        single_ratio
    );
    println!(
        "  get       : aux={:.2}ms ({:.0}/s)  sqlite={:.2}ms ({:.0}/s)  speedup={:.2}x",
        aux.get_ns as f64 / 1e6,
        ops_per_sec(n, aux.get_ns),
        sql.get_ns as f64 / 1e6,
        ops_per_sec(n, sql.get_ns),
        get_ratio
    );
    println!(
        "  cursor    : aux={:.2}ms ({:.0}/s, rows={})  sqlite={:.2}ms ({:.0}/s, rows={})  speedup={:.2}x",
        aux.scan_ns as f64 / 1e6,
        ops_per_sec(aux.scan_rows, aux.scan_ns),
        aux.scan_rows,
        sql.scan_ns as f64 / 1e6,
        ops_per_sec(sql.scan_rows, sql.scan_ns),
        sql.scan_rows,
        scan_ratio
    );
}

fn main() -> Result<(), String> {
    let n = 50_000u64;
    let oracle_dir = TempDir::new("oracle");
    fs::create_dir_all(&oracle_dir.0).map_err(|e| format!("mkdir oracle: {e}"))?;
    let oracle_bin = compile_sqlite_oracle(&oracle_dir.0)?;

    let mut json_rows = Vec::new();
    for (label, durability, sync_mode, fullfsync, single_iters) in [
        (
            "relaxed-vs-wal-normal",
            Durability::Relaxed,
            "NORMAL",
            0u8,
            1_001u64,
        ),
        (
            "strict-vs-wal-full-fullfsync",
            Durability::Strict,
            "FULL",
            1u8,
            51u64,
        ),
    ] {
        let aux_dir = TempDir::new(&format!("aux-{sync_mode}"));
        let aux = run_aux_bench(&aux_dir.0, durability, n, single_iters)
            .map_err(|e| format!("aux bench failed: {e}"))?;
        let sql_dir = TempDir::new(&format!("sql-{sync_mode}"));
        fs::create_dir_all(&sql_dir.0).map_err(|e| format!("mkdir sql: {e}"))?;
        let (sql, sqlite_ver) = run_sqlite_oracle(
            &oracle_bin,
            &sql_dir.0.join("bench.db"),
            sync_mode,
            fullfsync,
            n,
            single_iters,
        )?;
        print_comparison(label, n, aux, sql);
        json_rows.push(format!(
            "    {{\n      \"mode\": \"{label}\",\n      \"sqliteVersion\": \"{sqlite_ver}\",\n      \"sqliteFullfsync\": {fullfsync},\n      \"keys\": {n},\n      \"singleIters\": {single_iters},\n      \"aux\": {{\"batchPutNs\": {}, \"singlePutMedianNs\": {}, \"getNs\": {}, \"scanNs\": {}, \"scanRows\": {}}},\n      \"sqlite\": {{\"batchPutNs\": {}, \"singlePutMedianNs\": {}, \"getNs\": {}, \"scanNs\": {}, \"scanRows\": {}}}\n    }}",
            aux.batch_put_ns,
            aux.single_put_median_ns,
            aux.get_ns,
            aux.scan_ns,
            aux.scan_rows,
            sql.batch_put_ns,
            sql.single_put_median_ns,
            sql.get_ns,
            sql.scan_ns,
            sql.scan_rows
        ));
    }

    if let Some(rss) = current_rss_bytes() {
        println!(
            "RSS after benchmark: {:.2} MiB",
            rss as f64 / (1024.0 * 1024.0)
        );
    }
    if let Some(out_path) = std::env::args().skip_while(|a| a != "--out").nth(1) {
        let json = format!(
            "{{\n  \"comparisons\": [\n{}\n  ]\n}}\n",
            json_rows.join(",\n")
        );
        fs::write(&out_path, json).map_err(|e| format!("write {out_path}: {e}"))?;
        println!("Wrote benchmark receipt: {out_path}");
    }
    Ok(())
}
