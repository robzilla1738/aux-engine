#![forbid(unsafe_code)]

//! End-to-end W3C `IndexedDB` 3.0 integration tests and 100k bulk-insert
//! responsiveness gate for STO-03.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ae_base::StoragePartitionId;
use ae_storage::{
    ArrayEntry, BulkRecord, CursorDirection, Graph, IdbBulkWriter, IdbDurability, IdbKey,
    IdbKeyPath, IdbKeyRange, IdbMode, IndexOptions, MAX_KEY_GENERATOR_VALUE, Partition,
    StorageError, StorageService, StoreOptions, TxMode, ValueNode, deserialize,
};

#[test]
fn key_path_auto_increment_rollback_clear_and_multi_entry_backfill() -> Result<(), StorageError> {
    let mut part = Partition::new(StoragePartitionId::new(10), 16 * 1024 * 1024);
    let mut up = part.upgrade("app", 1)?;
    up.create_store_with_options(
        "items",
        &StoreOptions {
            key_path: Some(IdbKeyPath::parse_single("meta.id")?),
            auto_increment: true,
            indexes: vec![IndexOptions {
                name: "tags".to_owned(),
                key_path: Some(IdbKeyPath::parse_single("tags")?),
                unique: false,
                multi_entry: true,
            }],
        },
    )?;
    up.commit()?;

    // Auto-increment generates 1 and injects `meta.id = 1`; multiEntry skips invalid elements.
    let mut tx = part.transaction_with_durability(
        "app",
        IdbMode::ReadWrite,
        &["items"],
        IdbDurability::Relaxed,
    )?;
    assert_eq!(tx.durability(), IdbDurability::Relaxed);
    let mut g1 = Graph::new();
    let tag_a = g1.push(ValueNode::String("alpha".to_owned()));
    let tag_bad = g1.push(ValueNode::Object(Vec::new()));
    let tag_b = g1.push(ValueNode::String("beta".to_owned()));
    let tag_dup = g1.push(ValueNode::String("alpha".to_owned()));
    let tags = g1.push(ValueNode::Array(vec![
        ArrayEntry::Value(tag_b),
        ArrayEntry::Value(tag_bad),
        ArrayEntry::Value(tag_a),
        ArrayEntry::Value(tag_dup),
    ]));
    let r1 = g1.push(ValueNode::Object(vec![("tags".to_owned(), tags)]));
    let k1 = tx.put_value("items", None, &mut g1, r1, true)?;
    assert_eq!(k1, IdbKey::number(1.0)?);

    // Explicit key 10 advances generator to 11.
    let mut g2 = Graph::new();
    let ten = g2.push(ValueNode::Number(10.0_f64.to_bits()));
    let meta = g2.push(ValueNode::Object(vec![("id".to_owned(), ten)]));
    let email2 = g2.push(ValueNode::String("bob@example".to_owned()));
    let r2 = g2.push(ValueNode::Object(vec![
        ("meta".to_owned(), meta),
        ("email".to_owned(), email2),
    ]));
    let k2 = tx.put_value("items", None, &mut g2, r2, false)?;
    assert_eq!(k2, IdbKey::number(10.0)?);
    // Duplicate `add` (`overwrite = false`) rejects with Constraint.
    assert_eq!(
        tx.put_value("items", None, &mut g2, r2, false),
        Err(StorageError::Constraint)
    );
    // Next auto-generated key is 11.
    let mut g3 = Graph::new();
    let r3 = g3.push(ValueNode::Object(Vec::new()));
    let k3 = tx.put_value("items", None, &mut g3, r3, true)?;
    assert_eq!(k3, IdbKey::number(11.0)?);
    tx.commit()?;

    // Verify multiEntry index rows are deduplicated and ordered.
    let ro = part.transaction("app", IdbMode::ReadOnly, &["items"])?;
    let alpha_rows = ro.index_entries(
        "items",
        "tags",
        &IdbKeyRange::only_key(&IdbKey::text("alpha"))?,
    )?;
    assert_eq!(alpha_rows.len(), 1);
    assert_eq!(alpha_rows[0].primary_key, k1.encode()?);
    let raw_k1 = ro
        .get("items", &k1.encode()?)?
        .ok_or(StorageError::NotFound)?;
    let (decoded_g, decoded_root) = deserialize(&raw_k1).map_err(|_| StorageError::Corrupt)?;
    assert_eq!(
        IdbKeyPath::parse_single("meta.id")?.evaluate(&decoded_g, decoded_root)?,
        Some(IdbKey::number(1.0)?)
    );
    ro.abort();

    // Aborted transaction rolls back generator bump cleanly.
    let mut aborted = part.transaction("app", IdbMode::ReadWrite, &["items"])?;
    let mut g_abort = Graph::new();
    let big = g_abort.push(ValueNode::Number(500.0_f64.to_bits()));
    let meta_a = g_abort.push(ValueNode::Object(vec![("id".to_owned(), big)]));
    let r_abort = g_abort.push(ValueNode::Object(vec![("meta".to_owned(), meta_a)]));
    aborted.put_value("items", None, &mut g_abort, r_abort, true)?;
    aborted.abort();

    let mut next_tx = part.transaction("app", IdbMode::ReadWrite, &["items"])?;
    let mut g4 = Graph::new();
    let email4 = g4.push(ValueNode::String("bob@example".to_owned()));
    let r4 = g4.push(ValueNode::Object(vec![("email".to_owned(), email4)]));
    let k4 = next_tx.put_value("items", None, &mut g4, r4, true)?;
    assert_eq!(k4, IdbKey::number(12.0)?);
    next_tx.commit()?;

    // Backfilling a unique index over duplicate `email` values fails with Constraint & rolls back.
    let mut bad_up = part.upgrade("app", 2)?;
    let err = bad_up.create_index_with_options(
        "items",
        &IndexOptions {
            name: "by_email".to_owned(),
            key_path: Some(IdbKeyPath::parse_single("email")?),
            unique: true,
            multi_entry: false,
        },
    );
    assert_eq!(err, Err(StorageError::Constraint));
    bad_up.abort();
    assert!(
        part.snapshot()
            .get_record("app", "items", &k4.encode()?)?
            .is_some()
    );

    // Clearing the store preserves the key generator (W3C IndexedDB §2.13).
    let mut clr = part.transaction("app", IdbMode::ReadWrite, &["items"])?;
    assert_eq!(clr.clear("items")?, 4);
    let mut g5 = Graph::new();
    let r5 = g5.push(ValueNode::Object(Vec::new()));
    assert_eq!(
        clr.put_value("items", None, &mut g5, r5, true)?,
        IdbKey::number(13.0)?
    );
    // Setting explicit key at MAX_KEY_GENERATOR_VALUE exhausts subsequent generation.
    let mut g6 = Graph::new();
    let max_num = match IdbKey::from_generator(MAX_KEY_GENERATOR_VALUE)? {
        IdbKey::Number(v) => v,
        _ => return Err(StorageError::Corrupt),
    };
    let max_n = g6.push(ValueNode::Number(max_num.to_bits()));
    let meta6 = g6.push(ValueNode::Object(vec![("id".to_owned(), max_n)]));
    let r6 = g6.push(ValueNode::Object(vec![("meta".to_owned(), meta6)]));
    clr.put_value("items", None, &mut g6, r6, true)?;
    let mut g7 = Graph::new();
    let r7 = g7.push(ValueNode::Object(Vec::new()));
    assert_eq!(
        clr.put_value("items", None, &mut g7, r7, true),
        Err(StorageError::Constraint)
    );
    clr.commit()?;
    Ok(())
}

#[test]
fn durable_blob_record_survives_reopen_with_strict_sync() -> Result<(), StorageError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("ae-idb-blob-{}-{nanos}", std::process::id()));
    let site =
        ae_base::SiteKey::new("https", "idb.example").map_err(|_| StorageError::InvalidName)?;
    let bucket = ae_storage::StorageBucketKey::default_bucket(
        StoragePartitionId::new(0),
        &site,
        "https://idb.example",
    )?;
    let blob_payload: Vec<u8> = (0..16_384_usize).map(|i| (i % 251) as u8).collect();
    let key = IdbKey::binary(b"large-blob").encode()?;

    {
        let mut svc = StorageService::open(&dir, 4 * 1024 * 1024)?;
        let mut tx = svc.begin(&bucket, TxMode::ReadWrite, 4 * 1024 * 1024)?;
        tx.create_database("media")?;
        tx.create_store("media", "blobs", &[])?;
        tx.put_record("media", "blobs", &key, &blob_payload, &[])?;
        svc.commit(&bucket, tx)?;
        svc.sync_all()?;
    }

    let mut reopened = StorageService::open(&dir, 4 * 1024 * 1024)?;
    let snap = reopened
        .try_snapshot(&bucket)?
        .ok_or(StorageError::NotFound)?;
    assert_eq!(snap.get_record("media", "blobs", &key)?, Some(blob_payload));
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn bulk_insert_100k_records_never_blocks_frame_over_4ms() -> Result<(), StorageError> {
    const TOTAL: usize = 100_000;
    let mut part = Partition::new(StoragePartitionId::new(99), 64 * 1024 * 1024);
    let mut up = part.upgrade("bench", 1)?;
    up.create_store("kv", &[])?;
    up.commit()?;

    let mut records = Vec::with_capacity(TOTAL);
    for i in 0..u32::try_from(TOTAL).map_err(|_| StorageError::TooLarge)? {
        records.push(BulkRecord {
            key: IdbKey::number(f64::from(i))?.encode()?,
            value: i.to_le_bytes().to_vec(),
            indexes: Vec::new(),
        });
    }

    let mut writer =
        IdbBulkWriter::spawn(part, "bench".to_owned(), "kv".to_owned(), records, 1_024)?;
    let mut max_poll = Duration::ZERO;
    loop {
        let t0 = Instant::now();
        let progress = writer.poll(Duration::from_millis(2))?;
        let elapsed = t0.elapsed();
        if elapsed > max_poll {
            max_poll = elapsed;
        }
        if progress.done {
            assert_eq!(progress.committed, TOTAL);
            break;
        }
        std::thread::yield_now();
    }
    assert!(
        max_poll <= Duration::from_millis(4),
        "main-thread poll exceeded 4ms budget: {max_poll:?}"
    );
    let mut part = writer.finish()?;

    let ro = part.transaction("bench", IdbMode::ReadOnly, &["kv"])?;
    assert_eq!(ro.count("kv", &IdbKeyRange::all())?, TOTAL);
    let mid_range = IdbKeyRange::bound_keys(
        &IdbKey::number(50_000.0)?,
        &IdbKey::number(50_009.0)?,
        false,
        false,
    )?;
    let mut cursor = ro.store_cursor("kv", mid_range, CursorDirection::Next)?;
    let mut seen = 0_usize;
    while ro.step(&mut cursor)?.is_some() {
        seen += 1;
    }
    assert_eq!(seen, 10);
    Ok(())
}

#[test]
fn bulk_writer_propagates_missing_store_error_instead_of_hanging() -> Result<(), StorageError> {
    let mut part = Partition::new(StoragePartitionId::new(100), 1024 * 1024);
    let up = part.upgrade("bench", 1)?;
    up.commit()?;

    let records = vec![BulkRecord {
        key: IdbKey::number(1.0)?.encode()?,
        value: b"x".to_vec(),
        indexes: Vec::new(),
    }];
    let mut writer =
        IdbBulkWriter::spawn(part, "bench".to_owned(), "missing".to_owned(), records, 16)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let err = loop {
        match writer.poll(Duration::from_millis(2)) {
            Ok(_) => {
                assert!(
                    Instant::now() < deadline,
                    "bulk writer hung on missing store"
                );
                std::thread::yield_now();
            }
            Err(err) => break err,
        }
    };
    assert_eq!(err, StorageError::UnknownStore);
    assert_eq!(writer.finish().err(), Some(StorageError::UnknownStore));
    Ok(())
}
