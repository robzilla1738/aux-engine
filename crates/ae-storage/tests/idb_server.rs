//! The `IndexedDB` server through its only entry point, `StorageService::idb`:
//! keys and indexes, scheduling, upgrades, rollback, cursors, and durability.

use std::sync::atomic::{AtomicU64, Ordering};

use ae_base::{SiteKey, StoragePartitionId};
use ae_storage::idb::{
    Command, Direction, Durability, ErrorKind, Event, Mode, Name, Op, Output, Record, Seek, Source,
    Want,
};
use ae_storage::{
    ArrayEntry, Graph, IdbKey, IdbKeyPath, IdbKeyRange, IdbLimits, MAX_KEY_GENERATOR_VALUE,
    StorageBucketKey, StorageError, StorageService, ValueNode, deserialize, serialize,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const QUOTA: u64 = 256 * 1024 * 1024;

fn name(text: &str) -> Name {
    text.encode_utf16().collect()
}

fn bucket(origin: &str) -> Result<StorageBucketKey, StorageError> {
    let site = SiteKey::new("https", "idb.example").map_err(|_| StorageError::InvalidName)?;
    StorageBucketKey::default_bucket(StoragePartitionId::new(1), &site, origin)
}

fn number(value: f64) -> Result<Vec<u8>, StorageError> {
    IdbKey::number(value)?.encode()
}

fn text(value: &str) -> Result<Vec<u8>, StorageError> {
    IdbKey::text(value).encode()
}

/// A field of a structured-clone object.
enum Js<'a> {
    Num(f64),
    Str(&'a str),
    Strs(&'a [&'a str]),
}

fn encoded(graph: &Graph, root: ae_storage::NodeId) -> TestResult<Vec<u8>> {
    Ok(serialize(graph, root).map_err(|error| format!("{error:?}"))?)
}

fn object(fields: &[(&str, Js<'_>)]) -> TestResult<Vec<u8>> {
    let mut graph = Graph::new();
    let mut props = Vec::new();
    for (key, value) in fields {
        let node = match value {
            Js::Num(n) => graph.push(ValueNode::Number(n.to_bits())),
            Js::Str(s) => graph.push(ValueNode::String((*s).to_owned())),
            Js::Strs(items) => {
                let ids = items
                    .iter()
                    .map(|s| ArrayEntry::Value(graph.push(ValueNode::String((*s).to_owned()))))
                    .collect();
                graph.push(ValueNode::Array(ids))
            }
        };
        props.push(((*key).to_owned(), node));
    }
    let root = graph.push(ValueNode::Object(props));
    encoded(&graph, root)
}

fn string(value: String) -> TestResult<Vec<u8>> {
    let mut graph = Graph::new();
    let root = graph.push(ValueNode::String(value));
    encoded(&graph, root)
}

static CLIENTS: AtomicU64 = AtomicU64::new(1);

/// One page talking to a service.
struct Page {
    key: StorageBucketKey,
    client: u64,
    next: u64,
    events: Vec<Event>,
}

impl Page {
    fn new(origin: &str) -> TestResult<Self> {
        Ok(Self {
            key: bucket(origin)?,
            client: CLIENTS.fetch_add(1, Ordering::Relaxed),
            next: 1,
            events: Vec::new(),
        })
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn send(&mut self, service: &mut StorageService, commands: Vec<Command>) {
        self.events
            .extend(service.idb(&self.key, self.client, commands));
    }

    fn take(&mut self, service: &mut StorageService) -> Vec<Event> {
        self.send(service, Vec::new());
        std::mem::take(&mut self.events)
    }

    /// Opens `db`, running `schema` in the upgrade if one is needed.
    fn open(
        &mut self,
        service: &mut StorageService,
        db: &str,
        version: u64,
        schema: Vec<Op>,
    ) -> TestResult<u64> {
        let (request, connection, upgrade) = (self.id(), self.id(), self.id());
        self.send(
            service,
            vec![Command::Open {
                request,
                connection,
                upgrade,
                name: name(db),
                version: Some(version),
            }],
        );
        let events = self.take(service);
        if matches!(events.first(), Some(Event::Opened { .. })) {
            return Ok(connection);
        }
        if !matches!(events.first(), Some(Event::UpgradeNeeded { .. })) {
            return Err(format!("open: {events:?}").into());
        }
        let mut commands: Vec<Command> = schema
            .into_iter()
            .map(|op| Command::Request {
                txn: upgrade,
                request: 0,
                op,
            })
            .collect();
        commands.push(Command::Commit { txn: upgrade });
        self.send(service, commands);
        let events = self.take(service);
        match events.as_slice() {
            [Event::Committed { .. }, Event::Opened { .. }] => Ok(connection),
            other => Err(format!("upgrade: {other:?}").into()),
        }
    }

    fn begin(
        &mut self,
        service: &mut StorageService,
        connection: u64,
        stores: &[&str],
        mode: Mode,
    ) -> u64 {
        let txn = self.id();
        self.send(
            service,
            vec![Command::Begin {
                txn,
                connection,
                scope: stores.iter().map(|store| name(store)).collect(),
                mode,
                durability: Durability::Default,
            }],
        );
        txn
    }

    fn request(&mut self, service: &mut StorageService, txn: u64, op: Op) -> u64 {
        let request = self.id();
        self.send(service, vec![Command::Request { txn, request, op }]);
        request
    }

    /// Sends one request and returns its result.
    fn run(
        &mut self,
        service: &mut StorageService,
        txn: u64,
        op: Op,
    ) -> TestResult<Result<Output, ErrorKind>> {
        let wanted = self.request(service, txn, op);
        let at = self
            .events
            .iter()
            .position(|event| matches!(event, Event::Done { request, .. } if *request == wanted))
            .ok_or("request was not answered")?;
        match self.events.remove(at) {
            Event::Done { result, .. } => Ok(result),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn commit(&mut self, service: &mut StorageService, txn: u64) -> TestResult {
        self.send(service, vec![Command::Commit { txn }]);
        let events = self.take(service);
        if events.contains(&Event::Committed { txn }) {
            return Ok(());
        }
        Err(format!("commit: {events:?}").into())
    }
}

fn store(store: &str, path: Option<&str>, auto_increment: bool) -> TestResult<Op> {
    Ok(Op::CreateStore {
        name: name(store),
        key_path: path.map(IdbKeyPath::parse_single).transpose()?,
        auto_increment,
    })
}

fn index(store: &str, index: &str, path: &str, unique: bool, multi: bool) -> TestResult<Op> {
    Ok(Op::CreateIndex {
        store: name(store),
        name: name(index),
        key_path: IdbKeyPath::parse_single(path)?,
        unique,
        multi_entry: multi,
    })
}

fn put(store: &str, value: Vec<u8>, key: Option<Vec<u8>>, overwrite: bool) -> Op {
    Op::Put {
        store: name(store),
        value,
        key,
        overwrite,
    }
}

fn source(store: &str, index: Option<&str>) -> Source {
    Source {
        store: name(store),
        index: index.map(name),
    }
}

fn count(store: &str) -> Op {
    Op::Count {
        source: source(store, None),
        range: IdbKeyRange::all(),
    }
}

fn get(store: &str, key: Vec<u8>) -> Op {
    Op::Get {
        source: source(store, None),
        range: IdbKeyRange::only(key),
        keys_only: false,
    }
}

#[test]
fn keys_indexes_generator_and_rollback() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(
        &mut service,
        "app",
        1,
        vec![
            store("items", Some("meta.id"), true)?,
            index("items", "tags", "tags", false, true)?,
        ],
    )?;
    let tx = page.begin(&mut service, db, &["items"], Mode::ReadWrite);

    // The generator writes 1 into `meta.id`; multiEntry drops duplicates.
    let first = object(&[("tags", Js::Strs(&["beta", "alpha", "alpha"]))])?;
    let key = page.run(&mut service, tx, put("items", first, None, true))?;
    assert_eq!(key, Ok(Output::Key(number(1.0)?)));
    let stored = page.run(&mut service, tx, get("items", number(1.0)?))?;
    let Ok(Output::Value(bytes)) = stored else {
        return Err("no record".into());
    };
    let (graph, root) = deserialize(&bytes).map_err(|error| format!("{error:?}"))?;
    assert_eq!(
        IdbKeyPath::parse_single("meta.id")?.evaluate(&graph, root)?,
        Some(IdbKey::number(1.0)?)
    );
    let alpha = Op::GetAll {
        source: source("items", Some("tags")),
        range: IdbKeyRange::only(text("alpha")?),
        limit: None,
        direction: Direction::Next,
        want: Want::Keys,
    };
    assert_eq!(
        page.run(&mut service, tx, alpha)?,
        Ok(Output::Keys(vec![number(1.0)?]))
    );
    let empty = object(&[])?;
    for want in [2.0, 3.0] {
        assert_eq!(
            page.run(&mut service, tx, put("items", empty.clone(), None, true))?,
            Ok(Output::Key(number(want)?))
        );
    }
    page.commit(&mut service, tx)?;

    // An aborted transaction gives the generator back.
    let tx = page.begin(&mut service, db, &["items"], Mode::ReadWrite);
    let _ = page.run(&mut service, tx, put("items", empty.clone(), None, true))?;
    page.send(&mut service, vec![Command::Abort { txn: tx }]);
    assert_eq!(
        page.take(&mut service),
        vec![Event::Aborted {
            txn: tx,
            error: None
        }]
    );
    let tx = page.begin(&mut service, db, &["items"], Mode::ReadWrite);
    for (want, overwrite) in [(4.0, true), (5.0, false)] {
        assert_eq!(
            page.run(
                &mut service,
                tx,
                put("items", empty.clone(), None, overwrite)
            )?,
            Ok(Output::Key(number(want)?))
        );
    }
    // Clearing keeps the generator.
    let clear = Op::Clear {
        store: name("items"),
    };
    assert_eq!(page.run(&mut service, tx, clear)?, Ok(Output::Nothing));
    assert_eq!(
        page.run(&mut service, tx, put("items", empty, None, true))?,
        Ok(Output::Key(number(6.0)?))
    );
    assert_eq!(
        page.run(&mut service, tx, count("items"))?,
        Ok(Output::Count(1))
    );
    page.commit(&mut service, tx)
}

#[test]
fn constraints_fail_the_request_and_write_nothing() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(
        &mut service,
        "app",
        1,
        vec![
            store("users", None, false)?,
            index("users", "mail", "email", true, false)?,
        ],
    )?;
    let tx = page.begin(&mut service, db, &["users"], Mode::ReadWrite);
    let ann = object(&[("email", Js::Str("a@x")), ("n", Js::Num(1.0))])?;
    let add = put("users", ann.clone(), Some(number(1.0)?), false);
    assert!(page.run(&mut service, tx, add)?.is_ok());
    for (key, overwrite) in [(1.0, false), (2.0, true)] {
        let again = put("users", ann.clone(), Some(number(key)?), overwrite);
        assert_eq!(
            page.run(&mut service, tx, again)?,
            Err(ErrorKind::Constraint)
        );
    }
    // Replacing a record with itself is not a collision.
    let replace = put("users", ann, Some(number(1.0)?), true);
    assert!(page.run(&mut service, tx, replace)?.is_ok());
    assert_eq!(
        page.run(&mut service, tx, count("users"))?,
        Ok(Output::Count(1))
    );
    page.commit(&mut service, tx)?;

    // A unique index over duplicate values aborts the upgrade that asks for it.
    let tx = page.begin(&mut service, db, &["users"], Mode::ReadWrite);
    let same_n = object(&[("email", Js::Str("b@x")), ("n", Js::Num(1.0))])?;
    let second = put("users", same_n, Some(number(2.0)?), true);
    assert!(page.run(&mut service, tx, second)?.is_ok());
    page.commit(&mut service, tx)?;
    page.send(&mut service, vec![Command::Close { connection: db }]);
    let (request, connection, upgrade) = (page.id(), page.id(), page.id());
    page.send(
        &mut service,
        vec![Command::Open {
            request,
            connection,
            upgrade,
            name: name("app"),
            version: Some(2),
        }],
    );
    let _ = page.take(&mut service);
    page.send(
        &mut service,
        vec![Command::Request {
            txn: upgrade,
            request: 0,
            op: index("users", "by_n", "n", true, false)?,
        }],
    );
    assert_eq!(
        page.take(&mut service),
        vec![
            Event::Aborted {
                txn: upgrade,
                error: Some(ErrorKind::Constraint)
            },
            Event::Failed {
                request,
                error: ErrorKind::Abort
            },
        ]
    );
    // Still at version 1, with the records.
    let db = page.open(&mut service, "app", 1, Vec::new())?;
    let tx = page.begin(&mut service, db, &["users"], Mode::ReadOnly);
    assert_eq!(
        page.run(&mut service, tx, count("users"))?,
        Ok(Output::Count(2))
    );
    page.commit(&mut service, tx)
}

#[test]
fn generator_stops_at_two_to_the_fifty_third() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "app", 1, vec![store("s", None, true)?])?;
    let tx = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let max = IdbKey::from_generator(MAX_KEY_GENERATOR_VALUE)?.encode()?;
    let explicit = put("s", object(&[])?, Some(max), true);
    assert!(page.run(&mut service, tx, explicit)?.is_ok());
    assert_eq!(
        page.run(&mut service, tx, put("s", object(&[])?, None, true))?,
        Err(ErrorKind::Constraint)
    );
    page.commit(&mut service, tx)
}

#[test]
fn overlapping_writers_run_one_after_another() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut a = Page::new("https://idb.example")?;
    let mut b = Page::new("https://idb.example")?;
    let db_a = a.open(
        &mut service,
        "app",
        1,
        vec![store("s", None, false)?, store("other", None, false)?],
    )?;
    let db_b = b.open(&mut service, "app", 1, Vec::new())?;

    let first = a.begin(&mut service, db_a, &["s"], Mode::ReadWrite);
    let second = b.begin(&mut service, db_b, &["s"], Mode::ReadWrite);
    let reader = b.begin(&mut service, db_b, &["s"], Mode::ReadOnly);
    let apart = b.begin(&mut service, db_b, &["other"], Mode::ReadWrite);
    let value = object(&[])?;
    let write = b.request(
        &mut service,
        second,
        put("s", value.clone(), Some(number(2.0)?), true),
    );
    let read = b.request(&mut service, reader, count("s"));
    let held = put("s", value, Some(number(1.0)?), true);
    assert!(a.run(&mut service, first, held)?.is_ok());
    // Nothing of b's overlapping transactions has run; the disjoint one does.
    assert_eq!(b.take(&mut service), Vec::new());
    assert_eq!(
        b.run(&mut service, apart, count("other"))?,
        Ok(Output::Count(0))
    );

    a.commit(&mut service, first)?;
    assert_eq!(
        b.take(&mut service),
        vec![Event::Done {
            txn: second,
            request: write,
            result: Ok(Output::Key(number(2.0)?))
        }]
    );
    b.send(&mut service, vec![Command::Commit { txn: second }]);
    assert_eq!(
        b.take(&mut service),
        vec![
            Event::Committed { txn: second },
            Event::Done {
                txn: reader,
                request: read,
                result: Ok(Output::Count(2))
            },
        ]
    );
    b.commit(&mut service, reader)
}

#[test]
fn version_change_blocks_until_other_connections_close() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut a = Page::new("https://idb.example")?;
    let mut b = Page::new("https://idb.example")?;
    let old = a.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
    let (request, connection, upgrade) = (b.id(), b.id(), b.id());
    b.send(
        &mut service,
        vec![Command::Open {
            request,
            connection,
            upgrade,
            name: name("app"),
            version: Some(2),
        }],
    );
    assert_eq!(b.take(&mut service), Vec::new());
    assert_eq!(
        a.take(&mut service),
        vec![Event::VersionChange {
            connection: old,
            old_version: 1,
            new_version: Some(2)
        }]
    );
    // Blocked only once a has handled the event and stayed open.
    a.send(
        &mut service,
        vec![Command::VersionChangeHandled { connection: old }],
    );
    assert_eq!(
        b.take(&mut service),
        vec![Event::Blocked {
            request,
            old_version: 1,
            new_version: Some(2)
        }]
    );
    a.send(&mut service, vec![Command::Close { connection: old }]);
    let events = b.take(&mut service);
    assert!(
        matches!(
            events.as_slice(),
            [Event::UpgradeNeeded { old_version: 1, .. }]
        ),
        "{events:?}"
    );
    Ok(())
}

#[test]
fn a_vanished_page_releases_its_transactions_and_connections() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut a = Page::new("https://idb.example")?;
    let mut b = Page::new("https://idb.example")?;
    let db_a = a.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
    let db_b = b.open(&mut service, "app", 1, Vec::new())?;
    let held = a.begin(&mut service, db_a, &["s"], Mode::ReadWrite);
    let write = put("s", object(&[])?, Some(number(1.0)?), true);
    assert!(a.run(&mut service, held, write)?.is_ok());
    let next = b.begin(&mut service, db_b, &["s"], Mode::ReadWrite);
    let request = b.request(&mut service, next, count("s"));
    a.send(&mut service, vec![Command::Disconnect]);
    assert_eq!(
        b.take(&mut service),
        vec![Event::Done {
            txn: next,
            request,
            result: Ok(Output::Count(0))
        }]
    );
    Ok(())
}

#[test]
fn another_origin_sees_nothing_and_cannot_use_a_handle() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut a = Page::new("https://idb.example")?;
    let db = a.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
    let tx = a.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let write = put("s", object(&[])?, Some(number(1.0)?), true);
    assert!(a.run(&mut service, tx, write)?.is_ok());

    let mut other = Page::new("https://other.example")?;
    other.client = a.client;
    other.next = 100;
    other.send(&mut service, vec![Command::Commit { txn: tx }]);
    assert_eq!(
        other.take(&mut service),
        vec![Event::Aborted {
            txn: tx,
            error: Some(ErrorKind::Unknown)
        }]
    );
    other.send(&mut service, vec![Command::ListDatabases { request: 7 }]);
    assert_eq!(
        other.take(&mut service),
        vec![Event::Databases {
            request: 7,
            databases: Vec::new()
        }]
    );
    a.commit(&mut service, tx)
}

fn walk(
    page: &mut Page,
    service: &mut StorageService,
    tx: u64,
    index: Option<&str>,
    direction: Direction,
) -> TestResult<Vec<(IdbKey, IdbKey)>> {
    let mut seek = Seek {
        count: 1,
        ..Seek::default()
    };
    let mut visited = Vec::new();
    loop {
        let step = Op::Iterate {
            source: source("s", index),
            range: IdbKeyRange::all(),
            direction,
            seek: seek.clone(),
            values: false,
        };
        let Ok(Output::Cursor(found)) = page.run(service, tx, step)? else {
            return Err("not a cursor result".into());
        };
        let Some(Record {
            key, primary_key, ..
        }) = found
        else {
            return Ok(visited);
        };
        visited.push((IdbKey::decode(&key)?, IdbKey::decode(&primary_key)?));
        seek.after = Some((key, primary_key));
    }
}

#[test]
fn cursors_walk_every_direction_and_see_their_own_writes() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(
        &mut service,
        "app",
        1,
        vec![
            store("s", None, false)?,
            index("s", "i", "g", false, false)?,
        ],
    )?;
    let tx = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    for (key, group) in [(1.0, "b"), (2.0, "a"), (3.0, "b")] {
        let value = object(&[("g", Js::Str(group))])?;
        let write = put("s", value, Some(number(key)?), true);
        assert!(page.run(&mut service, tx, write)?.is_ok());
    }
    page.commit(&mut service, tx)?;

    let tx = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let value = object(&[("g", Js::Str("a"))])?;
    let write = put("s", value, Some(number(4.0)?), true);
    assert!(page.run(&mut service, tx, write)?.is_ok());
    let delete = Op::Delete {
        store: name("s"),
        range: IdbKeyRange::only(number(3.0)?),
    };
    assert_eq!(page.run(&mut service, tx, delete)?, Ok(Output::Nothing));
    let pair = |group: &str, key: f64| -> TestResult<(IdbKey, IdbKey)> {
        Ok((IdbKey::text(group), IdbKey::number(key)?))
    };
    let by_key = |keys: &[f64]| -> TestResult<Vec<(IdbKey, IdbKey)>> {
        keys.iter()
            .map(|k| Ok((IdbKey::number(*k)?, IdbKey::number(*k)?)))
            .collect()
    };
    let cases = [
        (None, Direction::Next, by_key(&[1.0, 2.0, 4.0])?),
        (None, Direction::Prev, by_key(&[4.0, 2.0, 1.0])?),
        (
            Some("i"),
            Direction::Next,
            vec![pair("a", 2.0)?, pair("a", 4.0)?, pair("b", 1.0)?],
        ),
        (
            Some("i"),
            Direction::Prev,
            vec![pair("b", 1.0)?, pair("a", 4.0)?, pair("a", 2.0)?],
        ),
        (
            Some("i"),
            Direction::NextUnique,
            vec![pair("a", 2.0)?, pair("b", 1.0)?],
        ),
        (
            Some("i"),
            Direction::PrevUnique,
            vec![pair("b", 1.0)?, pair("a", 2.0)?],
        ),
    ];
    for (index, direction, want) in cases {
        assert_eq!(
            walk(&mut page, &mut service, tx, index, direction)?,
            want,
            "{index:?} {direction:?}"
        );
    }
    page.commit(&mut service, tx)
}

struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "ae-idb-server-{}-{}",
            std::process::id(),
            CLIENTS.fetch_add(1, Ordering::Relaxed)
        )))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn committed_data_survives_reopening_and_uncommitted_data_does_not() -> TestResult {
    let dir = Dir::new();
    let blob: Vec<u8> = (0..=250_u8).cycle().take(16_384).collect();
    let value = string("x".repeat(20_000))?;
    {
        let mut service = StorageService::open(&dir.0, QUOTA)?;
        let mut page = Page::new("https://idb.example")?;
        let db = page.open(&mut service, "media", 3, vec![store("blobs", None, false)?])?;
        let (tx, request) = (page.id(), page.id());
        let key = IdbKey::binary(blob.clone()).encode()?;
        page.send(
            &mut service,
            vec![
                Command::Begin {
                    txn: tx,
                    connection: db,
                    scope: vec![name("blobs")],
                    mode: Mode::ReadWrite,
                    durability: Durability::Strict,
                },
                Command::Request {
                    txn: tx,
                    request,
                    op: put("blobs", value.clone(), Some(key), true),
                },
            ],
        );
        page.commit(&mut service, tx)?;
        let tx = page.begin(&mut service, db, &["blobs"], Mode::ReadWrite);
        let lost = put("blobs", value.clone(), Some(number(9.0)?), true);
        assert!(page.run(&mut service, tx, lost)?.is_ok());
        // Dropped without commit.
    }
    let mut service = StorageService::open(&dir.0, QUOTA)?;
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "media", 3, Vec::new())?;
    let tx = page.begin(&mut service, db, &["blobs"], Mode::ReadOnly);
    assert_eq!(
        page.run(&mut service, tx, count("blobs"))?,
        Ok(Output::Count(1))
    );
    let key = IdbKey::binary(blob).encode()?;
    assert_eq!(
        page.run(&mut service, tx, get("blobs", key))?,
        Ok(Output::Value(value))
    );
    page.commit(&mut service, tx)
}

#[test]
fn a_transaction_over_quota_aborts_and_keeps_nothing() -> TestResult {
    let mut service = StorageService::in_memory(64 * 1024);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
    let tx = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let value = string("y".repeat(10_000))?;
    for key in 0..20 {
        let request = page.id();
        page.send(
            &mut service,
            vec![Command::Request {
                txn: tx,
                request,
                op: put("s", value.clone(), Some(number(f64::from(key))?), true),
            }],
        );
    }
    page.send(&mut service, vec![Command::Commit { txn: tx }]);
    let events = page.take(&mut service);
    assert!(
        events.contains(&Event::Aborted {
            txn: tx,
            error: Some(ErrorKind::QuotaExceeded)
        }),
        "{events:?}"
    );
    assert!(!events.contains(&Event::Committed { txn: tx }));
    let tx = page.begin(&mut service, db, &["s"], Mode::ReadOnly);
    assert_eq!(
        page.run(&mut service, tx, count("s"))?,
        Ok(Output::Count(0))
    );
    page.commit(&mut service, tx)
}

#[test]
fn databases_upgraded_at_the_same_time_keep_their_own_records() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let mut upgrades = Vec::new();
    for db in ["one", "two"] {
        let (request, connection, upgrade) = (page.id(), page.id(), page.id());
        page.send(
            &mut service,
            vec![Command::Open {
                request,
                connection,
                upgrade,
                name: name(db),
                version: Some(1),
            }],
        );
        upgrades.push((connection, upgrade));
    }
    let _ = page.take(&mut service);
    // Both upgrades are live before either commits.
    for (at, (_, upgrade)) in upgrades.iter().enumerate() {
        let create = Command::Request {
            txn: *upgrade,
            request: 0,
            op: store("s", None, false)?,
        };
        page.send(&mut service, vec![create]);
        for key in 0..=at {
            let value = string(format!("database {at}"))?;
            let write = put(
                "s",
                value,
                Some(number(f64::from(u8::try_from(key)?))?),
                true,
            );
            assert!(page.run(&mut service, *upgrade, write)?.is_ok());
        }
    }
    for (_, upgrade) in &upgrades {
        page.commit(&mut service, *upgrade)?;
        let _ = page.take(&mut service);
    }
    for (at, (connection, _)) in upgrades.iter().enumerate() {
        let tx = page.begin(&mut service, *connection, &["s"], Mode::ReadOnly);
        assert_eq!(
            page.run(&mut service, tx, count("s"))?,
            Ok(Output::Count(at as u64 + 1)),
            "database {at}"
        );
        page.commit(&mut service, tx)?;
    }
    Ok(())
}

/// A page of renderer process `process`, numbered as the browser numbers it.
fn page_of(process: u64, origin: &str) -> TestResult<Page> {
    let mut page = Page::new(origin)?;
    page.client |= process << 32;
    Ok(page)
}

#[test]
fn a_process_is_refused_handles_beyond_its_share_and_others_are_not() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    service.set_idb_limits(IdbLimits {
        handles: 4,
        ..IdbLimits::default()
    });
    // Two pages of one process share the account: a connection each, and two
    // transactions that are never committed.
    let mut first = page_of(7, "https://idb.example")?;
    let mut second = page_of(7, "https://idb.example")?;
    let held = first.open(&mut service, "db", 1, vec![store("s", None, false)?])?;
    let other = second.open(&mut service, "db", 1, Vec::new())?;
    let one = first.begin(&mut service, held, &["s"], Mode::ReadOnly);
    let two = second.begin(&mut service, other, &["s"], Mode::ReadOnly);
    let three = first.begin(&mut service, held, &["s"], Mode::ReadOnly);
    assert!(first.take(&mut service).contains(&Event::Aborted {
        txn: three,
        error: Some(ErrorKind::QuotaExceeded),
    }));
    let mut neighbour = page_of(8, "https://idb.example")?;
    neighbour.open(&mut service, "db", 1, Vec::new())?;
    let mut embedder = Page::new("https://idb.example")?;
    embedder.open(&mut service, "db", 1, Vec::new())?;
    // What ends is given back.
    first.commit(&mut service, one)?;
    second.commit(&mut service, two)?;
    let again = first.begin(&mut service, held, &["s"], Mode::ReadOnly);
    first.commit(&mut service, again)
}

#[test]
fn queued_writes_of_a_blocked_process_are_bounded() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    service.set_idb_limits(IdbLimits {
        held_bytes: 64 * 1024,
        ..IdbLimits::default()
    });
    let mut page = page_of(7, "https://idb.example")?;
    let db = page.open(&mut service, "db", 1, vec![store("s", None, false)?])?;
    // Writes queued behind a transaction that never ends.
    let blocker = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let waiting = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    for at in 0..8 {
        let value = string("x".repeat(10_000))?;
        page.request(
            &mut service,
            waiting,
            put("s", value, Some(number(f64::from(at))?), true),
        );
    }
    assert!(page.take(&mut service).contains(&Event::Aborted {
        txn: waiting,
        error: Some(ErrorKind::QuotaExceeded),
    }));
    page.commit(&mut service, blocker)?;
    let after = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let value = string("x".repeat(10_000))?;
    let stored = page.run(
        &mut service,
        after,
        put("s", value, Some(number(1.0)?), true),
    )?;
    assert!(stored.is_ok(), "{stored:?}");
    page.commit(&mut service, after)
}

#[test]
fn results_wait_to_be_taken_instead_of_piling_up() -> TestResult {
    const BACKLOG: usize = 25_000;
    let mut service = StorageService::in_memory(QUOTA);
    service.set_idb_limits(IdbLimits {
        result_backlog: BACKLOG,
        ..IdbLimits::default()
    });
    let mut page = page_of(7, "https://idb.example")?;
    let db = page.open(&mut service, "db", 1, vec![store("s", None, false)?])?;
    let write = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let value = string("x".repeat(10_000))?;
    let record = put("s", value.clone(), Some(number(1.0)?), true);
    page.run(&mut service, write, record)?
        .map_err(ErrorKind::name)?;
    page.commit(&mut service, write)?;

    let read = page.id();
    let mut commands = vec![Command::Begin {
        txn: read,
        connection: db,
        scope: vec![name("s")],
        mode: Mode::ReadOnly,
        durability: Durability::Default,
    }];
    for request in 1..=10 {
        commands.push(Command::Request {
            txn: read,
            request,
            op: get("s", number(1.0)?),
        });
    }
    commands.push(Command::Commit { txn: read });
    let mut batches = Vec::new();
    let (mut events, mut more) = service.idb_step(&page.key, page.client, commands);
    loop {
        batches.push(events.len());
        let held: usize = events.iter().map(result_length).sum();
        assert!(held <= BACKLOG + value.len(), "{held} bytes held");
        if events.contains(&Event::Committed { txn: read }) {
            break;
        }
        assert!(more, "stalled with requests left: {batches:?}");
        (events, more) = service.idb_step(&page.key, page.client, Vec::new());
    }
    assert!(batches.len() > 3, "{batches:?}");
    assert_eq!(batches.iter().sum::<usize>(), 11);
    Ok(())
}

fn result_length(event: &Event) -> usize {
    match event {
        Event::Done {
            result: Ok(Output::Value(bytes)),
            ..
        } => bytes.len(),
        _ => 0,
    }
}

#[test]
fn quota_eviction_keeps_a_bucket_that_a_page_is_using() -> TestResult {
    let mut service = StorageService::in_memory(100_000);
    let mut victim = Page::new("https://victim.example")?;
    let db = victim.open(&mut service, "mail", 1, vec![store("s", None, false)?])?;
    let tx = victim.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let kept = string("v".repeat(40_000))?;
    let _ = victim.run(&mut service, tx, put("s", kept, Some(number(1.0)?), true))?;
    victim.commit(&mut service, tx)?;

    // The victim has a transaction in flight while another origin fills the
    // shared quota.
    let pending = victim.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let _ = victim.run(
        &mut service,
        pending,
        put("s", string("p".to_owned())?, Some(number(2.0)?), true),
    )?;

    let mut other = Page::new("https://other.example")?;
    let other_db = other.open(&mut service, "fill", 1, vec![store("s", None, false)?])?;
    let fill = other.begin(&mut service, other_db, &["s"], Mode::ReadWrite);
    let big = string("x".repeat(80_000))?;
    let _ = other.run(&mut service, fill, put("s", big, Some(number(1.0)?), true))?;
    other.send(&mut service, vec![Command::Commit { txn: fill }]);
    let events = other.take(&mut service);
    assert!(
        events.contains(&Event::Aborted {
            txn: fill,
            error: Some(ErrorKind::QuotaExceeded),
        }),
        "other commit: {events:?}"
    );

    // The victim's open transaction still commits, and its data is intact.
    victim.commit(&mut service, pending)?;
    let check = victim.begin(&mut service, db, &["s"], Mode::ReadOnly);
    assert_eq!(
        victim.run(&mut service, check, count("s"))?,
        Ok(Output::Count(2))
    );
    victim.commit(&mut service, check)?;
    Ok(())
}

#[test]
fn an_embedder_page_is_bounded_by_its_own_share() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    service.set_idb_limits(IdbLimits {
        handles: 2,
        ..IdbLimits::default()
    });
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "db", 1, vec![store("s", None, false)?])?;
    let one = page.begin(&mut service, db, &["s"], Mode::ReadOnly);
    let two = page.begin(&mut service, db, &["s"], Mode::ReadOnly);
    assert!(page.take(&mut service).contains(&Event::Aborted {
        txn: two,
        error: Some(ErrorKind::QuotaExceeded),
    }));
    page.commit(&mut service, one)
}

#[test]
fn many_readonly_transactions_run_and_commit_in_one_batch() -> TestResult {
    const COUNT: u64 = 400;
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "db", 1, vec![store("s", None, false)?])?;
    let write = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
    let _ = page.run(
        &mut service,
        write,
        put("s", object(&[])?, Some(number(1.0)?), true),
    )?;
    page.commit(&mut service, write)?;
    let base = page.id() + 10;
    let mut commands = Vec::new();
    for index in 0..COUNT {
        let txn = base + index;
        commands.push(Command::Begin {
            txn,
            connection: db,
            scope: vec![name("s")],
            mode: Mode::ReadOnly,
            durability: Durability::Default,
        });
        commands.push(Command::Request {
            txn,
            request: 1,
            op: count("s"),
        });
        commands.push(Command::Commit { txn });
    }
    let events = service.idb(&page.key, page.client, commands);
    let committed = events
        .iter()
        .filter(|event| matches!(event, Event::Committed { .. }))
        .count();
    let done = events
        .iter()
        .filter(|event| matches!(event, Event::Done { .. }))
        .count();
    let count = usize::try_from(COUNT)?;
    assert_eq!((committed, done), (count, count));
    Ok(())
}

fn blob_files(dir: &std::path::Path) -> TestResult<usize> {
    fn walk(path: &std::path::Path, count: &mut usize) -> std::io::Result<()> {
        if !path.is_dir() {
            return Ok(());
        }
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                walk(&path, count)?;
            } else if path.extension().is_some_and(|ext| ext == "blob") {
                *count += 1;
            }
        }
        Ok(())
    }
    let mut count = 0;
    walk(dir, &mut count)?;
    Ok(count)
}

#[test]
fn deleting_a_database_reclaims_its_blob_files() -> TestResult {
    let dir = std::env::temp_dir().join(format!(
        "ae-idb-reclaim-{}-{}",
        std::process::id(),
        CLIENTS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let result = (|| -> TestResult {
        let mut service = StorageService::open(&dir, QUOTA)?;
        let mut page = Page::new("https://reclaim.example")?;
        let db = page.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
        let tx = page.begin(&mut service, db, &["s"], Mode::ReadWrite);
        let value = string("x".repeat(20_000))?;
        let _ = page.run(&mut service, tx, put("s", value, Some(number(1.0)?), true))?;
        page.commit(&mut service, tx)?;
        assert!(blob_files(&dir.join("buckets"))? > 0);

        page.send(&mut service, vec![Command::Close { connection: db }]);
        let _ = page.take(&mut service);
        let request = page.id();
        page.send(
            &mut service,
            vec![Command::DeleteDatabase {
                request,
                name: name("app"),
            }],
        );
        let events = page.take(&mut service);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Deleted { .. })),
            "{events:?}"
        );
        // The alternate meta page still points at the deleted database's
        // tree; one further checkpoint overwrites it and reclaims the blob.
        assert!(blob_files(&dir.join("buckets"))? <= 1);
        let next_db = page.open(&mut service, "next", 1, Vec::new())?;
        page.send(
            &mut service,
            vec![Command::Close {
                connection: next_db,
            }],
        );
        let _ = page.take(&mut service);
        let next_delete = page.id();
        page.send(
            &mut service,
            vec![Command::DeleteDatabase {
                request: next_delete,
                name: name("next"),
            }],
        );
        let events = page.take(&mut service);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Deleted { .. }))
        );
        assert_eq!(blob_files(&dir.join("buckets"))?, 0);
        drop(service);

        let reopened = StorageService::open(&dir, QUOTA)?;
        assert!(reopened.total_usage() <= 16);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[test]
fn overwriting_a_record_replaces_its_index_entries() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(
        &mut service,
        "app",
        1,
        vec![
            store("items", None, false)?,
            index("items", "byName", "name", false, false)?,
        ],
    )?;
    let tx = page.begin(&mut service, db, &["items"], Mode::ReadWrite);
    let first = object(&[("name", Js::Str("old"))])?;
    let second = object(&[("name", Js::Str("new"))])?;
    assert!(
        page.run(
            &mut service,
            tx,
            put("items", first, Some(number(1.0)?), true)
        )?
        .is_ok()
    );
    assert!(
        page.run(
            &mut service,
            tx,
            put("items", second, Some(number(1.0)?), true)
        )?
        .is_ok()
    );
    let by_old = Op::GetAll {
        source: source("items", Some("byName")),
        range: IdbKeyRange::only(text("old")?),
        limit: None,
        direction: Direction::Next,
        want: Want::Keys,
    };
    let by_new = Op::GetAll {
        source: source("items", Some("byName")),
        range: IdbKeyRange::only(text("new")?),
        limit: None,
        direction: Direction::Next,
        want: Want::Keys,
    };
    assert_eq!(
        page.run(&mut service, tx, by_old)?,
        Ok(Output::Keys(Vec::new()))
    );
    assert_eq!(
        page.run(&mut service, tx, by_new)?,
        Ok(Output::Keys(vec![number(1.0)?]))
    );
    page.commit(&mut service, tx)
}

#[test]
fn a_readonly_transaction_rejects_writes() -> TestResult {
    let mut service = StorageService::in_memory(QUOTA);
    let mut page = Page::new("https://idb.example")?;
    let db = page.open(&mut service, "app", 1, vec![store("s", None, false)?])?;
    let tx = page.begin(&mut service, db, &["s"], Mode::ReadOnly);
    let result = page.run(
        &mut service,
        tx,
        put("s", object(&[])?, Some(number(1.0)?), true),
    )?;
    assert_eq!(result, Err(ErrorKind::ReadOnly));
    page.send(&mut service, vec![Command::Abort { txn: tx }]);
    Ok(())
}
