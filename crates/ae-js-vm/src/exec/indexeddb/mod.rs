#![forbid(unsafe_code)]

//! The page's side of `IndexedDB`: the script objects, their requests and
//! transactions, and event delivery. The database itself is
//! [`ae_storage::IdbServer`], reached through an [`IdbHost`] that the embedder
//! binds to the document's storage key.
//!
//! Spec: W3C `IndexedDB` 3.0 §3–§5.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use ae_storage::idb::{Command, Durability, Event, IndexSchema, Mode, Name, Source, StoreSchema};

use super::{Fail, Interp, Val, host};

mod convert;
mod cursor;
mod database;
mod events;
mod factory;
mod install;
mod pump;
mod registry;

pub(crate) use self::registry::{is_request_key, pending as pending_request};
mod store;

pub(crate) use self::install::install;

/// The page's connection to the database server.
///
/// Every call is made on the page's thread and none may block it beyond the
/// `wait` given to [`IdbHost::receive`].
pub trait IdbHost {
    /// Identifies the storage key the host is bound to, so reinstalling the
    /// same key keeps the document's connections.
    fn storage_key(&self) -> String;

    /// Sends commands, in order.
    fn send(&mut self, commands: Vec<Command>);

    /// Events that have arrived, waiting up to `wait` for the reply to
    /// commands already sent when none has.
    fn receive(&mut self, wait: Duration) -> Vec<Event>;

    /// Whether commands already sent still await their reply.
    fn awaiting_reply(&self) -> bool;
}

/// Native ID range reserved for `IndexedDB` (`6600..=6749`).
pub(crate) const N_IDB_BASE: u32 = 6600;
pub(crate) const N_IDB_END: u32 = 6749;

// Window / IDBFactory
const N_IDB_WINDOW_GETTER: u32 = 6600;
const N_IDB_FACTORY_CTOR: u32 = 6601;
const N_IDB_FACTORY_OPEN: u32 = 6602;
const N_IDB_FACTORY_DELETE_DB: u32 = 6603;
const N_IDB_FACTORY_DATABASES: u32 = 6604;
const N_IDB_FACTORY_CMP: u32 = 6605;

// IDBKeyRange
const N_IDB_RANGE_CTOR: u32 = 6610;
const N_IDB_RANGE_ONLY: u32 = 6611;
const N_IDB_RANGE_LOWER_BOUND: u32 = 6612;
const N_IDB_RANGE_UPPER_BOUND: u32 = 6613;
const N_IDB_RANGE_BOUND: u32 = 6614;
const N_IDB_RANGE_LOWER: u32 = 6615;
const N_IDB_RANGE_UPPER: u32 = 6616;
const N_IDB_RANGE_LOWER_OPEN: u32 = 6617;
const N_IDB_RANGE_UPPER_OPEN: u32 = 6618;
const N_IDB_RANGE_INCLUDES: u32 = 6619;

// IDBRequest / IDBOpenDBRequest
const N_IDB_REQ_CTOR: u32 = 6620;
const N_IDB_REQ_RESULT: u32 = 6621;
const N_IDB_REQ_ERROR: u32 = 6622;
const N_IDB_REQ_SOURCE: u32 = 6623;
const N_IDB_REQ_TX: u32 = 6624;
const N_IDB_REQ_READY_STATE: u32 = 6625;
const N_IDB_REQ_ONSUCCESS_GET: u32 = 6626;
const N_IDB_REQ_ONSUCCESS_SET: u32 = 6627;
const N_IDB_REQ_ONERROR_GET: u32 = 6628;
const N_IDB_REQ_ONERROR_SET: u32 = 6629;
const N_IDB_OPEN_REQ_CTOR: u32 = 6630;
const N_IDB_OPEN_REQ_ONBLOCKED_GET: u32 = 6631;
const N_IDB_OPEN_REQ_ONBLOCKED_SET: u32 = 6632;
const N_IDB_OPEN_REQ_ONUPGRADE_GET: u32 = 6633;
const N_IDB_OPEN_REQ_ONUPGRADE_SET: u32 = 6634;

// IDBVersionChangeEvent
const N_IDB_VC_EVENT_CTOR: u32 = 6640;
const N_IDB_VC_EVENT_OLD_VERSION: u32 = 6641;
const N_IDB_VC_EVENT_NEW_VERSION: u32 = 6642;

// IDBDatabase
const N_IDB_DB_CTOR: u32 = 6650;
const N_IDB_DB_NAME: u32 = 6651;
const N_IDB_DB_VERSION: u32 = 6652;
const N_IDB_DB_STORE_NAMES: u32 = 6653;
const N_IDB_DB_CREATE_STORE: u32 = 6654;
const N_IDB_DB_DELETE_STORE: u32 = 6655;
const N_IDB_DB_TRANSACTION: u32 = 6656;
const N_IDB_DB_CLOSE: u32 = 6657;
const N_IDB_DB_ONABORT_GET: u32 = 6658;
const N_IDB_DB_ONABORT_SET: u32 = 6659;
const N_IDB_DB_ONCLOSE_GET: u32 = 6660;
const N_IDB_DB_ONCLOSE_SET: u32 = 6661;
const N_IDB_DB_ONERROR_GET: u32 = 6662;
const N_IDB_DB_ONERROR_SET: u32 = 6663;
const N_IDB_DB_ONVERSIONCHANGE_GET: u32 = 6664;
const N_IDB_DB_ONVERSIONCHANGE_SET: u32 = 6665;

// IDBTransaction
const N_IDB_TX_CTOR: u32 = 6670;
const N_IDB_TX_STORE_NAMES: u32 = 6671;
const N_IDB_TX_MODE: u32 = 6672;
const N_IDB_TX_DURABILITY: u32 = 6673;
const N_IDB_TX_DB: u32 = 6674;
const N_IDB_TX_ERROR: u32 = 6675;
const N_IDB_TX_OBJECT_STORE: u32 = 6676;
const N_IDB_TX_COMMIT: u32 = 6677;
const N_IDB_TX_ABORT: u32 = 6678;
const N_IDB_TX_ONABORT_GET: u32 = 6679;
const N_IDB_TX_ONABORT_SET: u32 = 6680;
const N_IDB_TX_ONCOMPLETE_GET: u32 = 6681;
const N_IDB_TX_ONCOMPLETE_SET: u32 = 6682;
const N_IDB_TX_ONERROR_GET: u32 = 6683;
const N_IDB_TX_ONERROR_SET: u32 = 6684;

// IDBObjectStore
const N_IDB_STORE_CTOR: u32 = 6690;
const N_IDB_STORE_NAME: u32 = 6691;
const N_IDB_STORE_KEY_PATH: u32 = 6692;
const N_IDB_STORE_INDEX_NAMES: u32 = 6693;
const N_IDB_STORE_TX: u32 = 6694;
const N_IDB_STORE_AUTO_INC: u32 = 6695;
const N_IDB_STORE_PUT: u32 = 6696;
const N_IDB_STORE_ADD: u32 = 6697;
const N_IDB_STORE_GET: u32 = 6698;
const N_IDB_STORE_GET_KEY: u32 = 6699;
const N_IDB_STORE_GET_ALL: u32 = 6700;
const N_IDB_STORE_GET_ALL_KEYS: u32 = 6701;
const N_IDB_STORE_DELETE: u32 = 6702;
const N_IDB_STORE_CLEAR: u32 = 6703;
const N_IDB_STORE_COUNT: u32 = 6704;
const N_IDB_STORE_OPEN_CURSOR: u32 = 6705;
const N_IDB_STORE_OPEN_KEY_CURSOR: u32 = 6706;
const N_IDB_STORE_CREATE_INDEX: u32 = 6707;
const N_IDB_STORE_DELETE_INDEX: u32 = 6708;
const N_IDB_STORE_INDEX: u32 = 6709;

// IDBIndex
const N_IDB_INDEX_CTOR: u32 = 6710;
const N_IDB_INDEX_NAME: u32 = 6711;
const N_IDB_INDEX_OBJECT_STORE: u32 = 6712;
const N_IDB_INDEX_KEY_PATH: u32 = 6713;
const N_IDB_INDEX_MULTI_ENTRY: u32 = 6714;
const N_IDB_INDEX_UNIQUE: u32 = 6715;
const N_IDB_INDEX_GET: u32 = 6716;
const N_IDB_INDEX_GET_KEY: u32 = 6717;
const N_IDB_INDEX_GET_ALL: u32 = 6718;
const N_IDB_INDEX_GET_ALL_KEYS: u32 = 6719;
const N_IDB_INDEX_COUNT: u32 = 6720;
const N_IDB_INDEX_OPEN_CURSOR: u32 = 6721;
const N_IDB_INDEX_OPEN_KEY_CURSOR: u32 = 6722;

// IDBCursor / IDBCursorWithValue
const N_IDB_CURSOR_CTOR: u32 = 6730;
const N_IDB_CURSOR_WITH_VALUE_CTOR: u32 = 6731;
const N_IDB_CURSOR_SOURCE: u32 = 6732;
const N_IDB_CURSOR_DIRECTION: u32 = 6733;
const N_IDB_CURSOR_KEY: u32 = 6734;
const N_IDB_CURSOR_PRIMARY_KEY: u32 = 6735;
const N_IDB_CURSOR_REQUEST: u32 = 6736;
const N_IDB_CURSOR_VALUE: u32 = 6737;
const N_IDB_CURSOR_ADVANCE: u32 = 6738;
const N_IDB_CURSOR_CONTINUE: u32 = 6739;
const N_IDB_CURSOR_CONTINUE_PK: u32 = 6740;
const N_IDB_CURSOR_UPDATE: u32 = 6741;
const N_IDB_CURSOR_DELETE: u32 = 6742;

const N_IDB_STORE_GET_ALL_RECORDS: u32 = 6743;
const N_IDB_INDEX_GET_ALL_RECORDS: u32 = 6744;
const N_IDB_STORE_SET_NAME: u32 = 6745;
const N_IDB_INDEX_SET_NAME: u32 = 6746;
const N_IDB_RECORD_CTOR: u32 = 6723;
const N_IDB_RECORD_KEY: u32 = 6724;
const N_IDB_RECORD_PRIMARY_KEY: u32 = 6725;
const N_IDB_RECORD_VALUE: u32 = 6726;

// Internal pump task callback.
const N_IDB_PUMP: u32 = 6749;

/// Whether `id` belongs to the `IndexedDB` native module.
pub(crate) fn owns(id: u32) -> bool {
    (N_IDB_BASE..=N_IDB_END).contains(&id)
}

/// Dispatches all `IndexedDB` native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_IDB_FACTORY_CTOR
        | N_IDB_REQ_CTOR
        | N_IDB_OPEN_REQ_CTOR
        | N_IDB_DB_CTOR
        | N_IDB_TX_CTOR
        | N_IDB_STORE_CTOR
        | N_IDB_INDEX_CTOR
        | N_IDB_CURSOR_CTOR
        | N_IDB_CURSOR_WITH_VALUE_CTOR
        | N_IDB_RECORD_CTOR
        | N_IDB_RANGE_CTOR => Err(vm.type_error("Illegal constructor")),
        N_IDB_WINDOW_GETTER..=N_IDB_RANGE_INCLUDES => factory::call(vm, id, this, args),
        N_IDB_REQ_CTOR..=N_IDB_VC_EVENT_NEW_VERSION => {
            events::call(vm, id, this, args, new_target, construct)
        }
        N_IDB_DB_CTOR..=N_IDB_TX_ONERROR_SET => database::call(vm, id, this, args),
        N_IDB_STORE_CTOR..=N_IDB_INDEX_OPEN_KEY_CURSOR => store::call(vm, id, this, args),
        N_IDB_STORE_GET_ALL_RECORDS..=N_IDB_INDEX_SET_NAME => store::call(vm, id, this, args),
        N_IDB_RECORD_KEY..=N_IDB_RECORD_VALUE => store::record_getter(vm, id, this),
        N_IDB_CURSOR_CTOR..=N_IDB_CURSOR_DELETE => cursor::call(vm, id, this, args),
        N_IDB_PUMP => pump::run(vm),
        _ => Err(host("unknown IndexedDB native id")),
    }
}

/// Commands and bytes buffered before they are sent during a long script.
const OUTBOX_COMMANDS: usize = 1_000;
const OUTBOX_BYTES: usize = 1 << 20;

/// Something for the event loop to deliver.
#[derive(Debug)]
enum Incoming {
    /// From the server.
    Server(Event),
    /// A transaction the page aborted, whose events are due.
    Aborted(u64),
}

/// A request that has not been settled.
#[derive(Debug)]
struct Request {
    /// Registry key of the script object.
    key: String,
    kind: RequestKind,
}

#[derive(Debug)]
enum RequestKind {
    Open {
        connection: u64,
        upgrade: u64,
        name: Name,
    },
    Delete,
    /// Registry key of the capability settled by `databases()`.
    Databases,
    Data,
    Cursor {
        cursor: u64,
    },
}

/// An index as one connection knows it.
#[derive(Debug, Clone)]
struct Index {
    /// Stays with the index across renames.
    uid: u64,
    schema: IndexSchema,
}

/// An object store as one connection knows it.
#[derive(Debug, Clone)]
struct Store {
    uid: u64,
    schema: StoreSchema,
    indexes: Vec<Index>,
}

#[derive(Debug)]
struct Connection {
    /// Registry key of the `IDBDatabase`.
    key: String,
    name: Name,
    version: u64,
    stores: Vec<Store>,
    close_pending: bool,
    /// The running upgrade transaction.
    upgrade: Option<u64>,
}

/// State restored when an upgrade is rolled back.
#[derive(Debug)]
struct Upgrade {
    old_version: u64,
    old_stores: Vec<Store>,
    /// The open request the upgrade belongs to.
    request: u64,
}

#[derive(Debug)]
struct Transaction {
    /// Registry key of the `IDBTransaction`.
    key: String,
    connection: u64,
    mode: Mode,
    scope: Vec<Name>,
    /// Whether requests may be placed now.
    active: bool,
    aborted: bool,
    /// `complete` is being delivered; aborted transactions are finished too.
    completed: bool,
    /// `Commit` has been sent, or `commit()` called.
    committing: bool,
    commit_sent: bool,
    /// Unsettled requests, oldest first.
    requests: VecDeque<u64>,
    /// `DOMException` name and message of the abort.
    error: Option<(&'static str, String)>,
    upgrade: Option<Upgrade>,
}

impl Transaction {
    const fn is_finished(&self) -> bool {
        self.aborted || self.completed
    }
}

/// A cursor's place; the server keeps none.
#[derive(Debug)]
struct Cursor {
    txn: u64,
    request: u64,
    request_key: String,
    source: store::Handle,
    range: ae_storage::IdbKeyRange,
    direction: ae_storage::idb::Direction,
    with_value: bool,
    /// Encoded key and primary key of the current record.
    position: Option<(Vec<u8>, Vec<u8>)>,
    got_value: bool,
}

/// Per-realm `IndexedDB` state carried across evals and event-loop turns. It
/// holds no script values: objects are found through the realm's registry.
#[derive(Default)]
pub(crate) struct IdbState {
    host: Option<Box<dyn IdbHost>>,
    next_id: u64,
    outbox: Vec<Command>,
    outbox_bytes: usize,
    inbox: VecDeque<Incoming>,
    requests: BTreeMap<u64, Request>,
    connections: BTreeMap<u64, Connection>,
    transactions: BTreeMap<u64, Transaction>,
    cursors: BTreeMap<u64, Cursor>,
    /// Transactions created by the running task, still active.
    fresh: Vec<u64>,
    pump_scheduled: bool,
    /// The delivery task is running; it schedules its own continuation.
    delivering: bool,
    /// The task that just ended was cut short; its transactions abort.
    pub(crate) cut: bool,
    /// Requests placed and events delivered since a task last ended with a
    /// collection.
    uncollected: usize,
    registry: registry::RequestRegistry,
}

impl std::fmt::Debug for IdbState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("IdbState")
            .field("connections", &self.connections.len())
            .field("transactions", &self.transactions.len())
            .field("requests", &self.requests.len())
            .finish_non_exhaustive()
    }
}

impl IdbState {
    /// Binds the realm to a database host. A host for the same storage key
    /// keeps the document's connections; another key starts over.
    pub(crate) fn install_host(&mut self, host: Box<dyn IdbHost>) {
        let same = self
            .host
            .as_ref()
            .is_some_and(|old| old.storage_key() == host.storage_key());
        if same {
            return;
        }
        *self = Self {
            host: Some(host),
            next_id: self.next_id,
            ..Self::default()
        };
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Queues a command and sends the queue once it is large.
    fn command(&mut self, command: Command, bytes: usize) {
        self.uncollected += 1;
        self.outbox.push(command);
        self.outbox_bytes = self.outbox_bytes.saturating_add(bytes);
        if self.outbox.len() >= OUTBOX_COMMANDS || self.outbox_bytes >= OUTBOX_BYTES {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.outbox.is_empty() {
            return;
        }
        self.outbox_bytes = 0;
        let commands = std::mem::take(&mut self.outbox);
        if let Some(host) = self.host.as_mut() {
            host.send(commands);
        }
    }

    /// Moves arrived events into the inbox.
    fn receive(&mut self, wait: Duration) {
        if let Some(host) = self.host.as_mut() {
            self.inbox
                .extend(host.receive(wait).into_iter().map(Incoming::Server));
        }
    }

    fn awaiting_reply(&self) -> bool {
        self.host.as_ref().is_some_and(|host| host.awaiting_reply())
    }

    /// Whether another page's action could still produce an event here.
    fn listening(&self) -> bool {
        !self.requests.is_empty()
            || self.connections.values().any(|one| !one.close_pending)
            || self.transactions.values().any(|one| one.commit_sent)
    }
}
