#![forbid(unsafe_code)]

//! W3C `IndexedDB` 3.0 JavaScript runtime wired over `ae-storage`.
//!
//! Spec: W3C `IndexedDB` 3.0 §3.1 (`IDBKeyRange`), §3.2 (`IDBFactory`),
//! §3.3 (`IDBDatabase`), §3.4 (`IDBObjectStore`/`IDBIndex`), §3.5
//! (`IDBTransaction`), §3.6 (`IDBCursor`), §3.7 (`IDBVersionChangeEvent`),
//! §7.1 (key conversion).

use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};

use ae_storage::{
    CursorDirection, DetachedIdbTx, IdbDurability, IdbKey, IdbKeyRange, IdbMode, Partition,
    StorageError,
};

use super::{Fail, Interp, Val, host};

mod convert;
mod install;
mod ops;

pub(crate) use self::install::install;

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

// Internal pump task callback.
const N_IDB_PUMP: u32 = 6749;

/// Whether `id` belongs to the `IndexedDB` native module.
pub(crate) fn owns(id: u32) -> bool {
    (N_IDB_BASE..=N_IDB_END).contains(&id)
}

/// Dispatches all `IndexedDB` native calls.
#[allow(clippy::too_many_lines)]
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_IDB_WINDOW_GETTER => ops::window_indexed_db(vm, this),
        N_IDB_FACTORY_CTOR
        | N_IDB_REQ_CTOR
        | N_IDB_OPEN_REQ_CTOR
        | N_IDB_DB_CTOR
        | N_IDB_TX_CTOR
        | N_IDB_STORE_CTOR
        | N_IDB_INDEX_CTOR
        | N_IDB_CURSOR_CTOR
        | N_IDB_CURSOR_WITH_VALUE_CTOR
        | N_IDB_RANGE_CTOR => Err(vm.type_error("Illegal constructor")),
        N_IDB_FACTORY_OPEN => ops::factory_open(vm, this, arg(0), arg(1), args.len()),
        N_IDB_FACTORY_DELETE_DB => ops::factory_delete_database(vm, this, arg(0)),
        N_IDB_FACTORY_DATABASES => ops::factory_databases(vm, this),
        N_IDB_FACTORY_CMP => ops::factory_cmp(vm, this, arg(0), arg(1)),

        N_IDB_RANGE_ONLY => ops::range_only(vm, arg(0)),
        N_IDB_RANGE_LOWER_BOUND => ops::range_lower_bound(vm, arg(0), arg(1)),
        N_IDB_RANGE_UPPER_BOUND => ops::range_upper_bound(vm, arg(0), arg(1)),
        N_IDB_RANGE_BOUND => ops::range_bound(vm, arg(0), arg(1), arg(2), arg(3)),
        N_IDB_RANGE_LOWER => ops::range_prop(vm, this, "\0idb.lower"),
        N_IDB_RANGE_UPPER => ops::range_prop(vm, this, "\0idb.upper"),
        N_IDB_RANGE_LOWER_OPEN => ops::range_prop(vm, this, "\0idb.lowerOpen"),
        N_IDB_RANGE_UPPER_OPEN => ops::range_prop(vm, this, "\0idb.upperOpen"),
        N_IDB_RANGE_INCLUDES => ops::range_includes(vm, this, arg(0)),

        N_IDB_REQ_RESULT => ops::req_result(vm, this),
        N_IDB_REQ_ERROR => ops::req_error(vm, this),
        N_IDB_REQ_SOURCE => ops::req_prop(vm, this, "\0idb.source"),
        N_IDB_REQ_TX => ops::req_prop(vm, this, "\0idb.tx"),
        N_IDB_REQ_READY_STATE => ops::req_ready_state(vm, this),
        N_IDB_REQ_ONSUCCESS_GET => ops::idb_handler_get(vm, this, "success"),
        N_IDB_REQ_ONSUCCESS_SET => ops::idb_handler_set(vm, this, "success", arg(0)),
        N_IDB_REQ_ONERROR_GET => ops::idb_handler_get(vm, this, "error"),
        N_IDB_REQ_ONERROR_SET => ops::idb_handler_set(vm, this, "error", arg(0)),
        N_IDB_OPEN_REQ_ONBLOCKED_GET => ops::open_req_handler_get(vm, this, "blocked"),
        N_IDB_OPEN_REQ_ONBLOCKED_SET => ops::open_req_handler_set(vm, this, "blocked", arg(0)),
        N_IDB_OPEN_REQ_ONUPGRADE_GET => ops::open_req_handler_get(vm, this, "upgradeneeded"),
        N_IDB_OPEN_REQ_ONUPGRADE_SET => {
            ops::open_req_handler_set(vm, this, "upgradeneeded", arg(0))
        }

        N_IDB_VC_EVENT_CTOR => {
            ops::version_change_event_ctor(vm, arg(0), arg(1), args.len(), new_target, construct)
        }
        N_IDB_VC_EVENT_OLD_VERSION => ops::vc_event_prop(vm, this, "\0idb.oldVersion"),
        N_IDB_VC_EVENT_NEW_VERSION => ops::vc_event_prop(vm, this, "\0idb.newVersion"),

        N_IDB_DB_NAME => ops::db_name(vm, this),
        N_IDB_DB_VERSION => ops::db_version(vm, this),
        N_IDB_DB_STORE_NAMES => ops::db_store_names(vm, this),
        N_IDB_DB_CREATE_STORE => ops::db_create_store(vm, this, arg(0), arg(1)),
        N_IDB_DB_DELETE_STORE => ops::db_delete_store(vm, this, arg(0)),
        N_IDB_DB_TRANSACTION => ops::db_transaction(vm, this, arg(0), arg(1), arg(2)),
        N_IDB_DB_CLOSE => ops::db_close(vm, this),
        N_IDB_DB_ONABORT_GET => ops::db_handler_get(vm, this, "abort"),
        N_IDB_DB_ONABORT_SET => ops::db_handler_set(vm, this, "abort", arg(0)),
        N_IDB_DB_ONCLOSE_GET => ops::db_handler_get(vm, this, "close"),
        N_IDB_DB_ONCLOSE_SET => ops::db_handler_set(vm, this, "close", arg(0)),
        N_IDB_DB_ONERROR_GET => ops::db_handler_get(vm, this, "error"),
        N_IDB_DB_ONERROR_SET => ops::db_handler_set(vm, this, "error", arg(0)),
        N_IDB_DB_ONVERSIONCHANGE_GET => ops::db_handler_get(vm, this, "versionchange"),
        N_IDB_DB_ONVERSIONCHANGE_SET => ops::db_handler_set(vm, this, "versionchange", arg(0)),

        N_IDB_TX_STORE_NAMES => ops::tx_store_names(vm, this),
        N_IDB_TX_MODE => ops::tx_mode(vm, this),
        N_IDB_TX_DURABILITY => ops::tx_durability(vm, this),
        N_IDB_TX_DB => ops::tx_db(vm, this),
        N_IDB_TX_ERROR => ops::tx_error(vm, this),
        N_IDB_TX_OBJECT_STORE => ops::tx_object_store(vm, this, arg(0)),
        N_IDB_TX_COMMIT => ops::tx_commit(vm, this),
        N_IDB_TX_ABORT => ops::tx_abort(vm, this),
        N_IDB_TX_ONABORT_GET => ops::tx_handler_get(vm, this, "abort"),
        N_IDB_TX_ONABORT_SET => ops::tx_handler_set(vm, this, "abort", arg(0)),
        N_IDB_TX_ONCOMPLETE_GET => ops::tx_handler_get(vm, this, "complete"),
        N_IDB_TX_ONCOMPLETE_SET => ops::tx_handler_set(vm, this, "complete", arg(0)),
        N_IDB_TX_ONERROR_GET => ops::tx_handler_get(vm, this, "error"),
        N_IDB_TX_ONERROR_SET => ops::tx_handler_set(vm, this, "error", arg(0)),

        N_IDB_STORE_NAME => ops::store_name(vm, this),
        N_IDB_STORE_KEY_PATH => ops::store_key_path(vm, this),
        N_IDB_STORE_INDEX_NAMES => ops::store_index_names(vm, this),
        N_IDB_STORE_TX => ops::store_tx(vm, this),
        N_IDB_STORE_AUTO_INC => ops::store_auto_inc(vm, this),
        N_IDB_STORE_PUT => ops::store_put(vm, this, arg(0), arg(1), true),
        N_IDB_STORE_ADD => ops::store_put(vm, this, arg(0), arg(1), false),
        N_IDB_STORE_GET => ops::store_get(vm, this, arg(0), false),
        N_IDB_STORE_GET_KEY => ops::store_get(vm, this, arg(0), true),
        N_IDB_STORE_GET_ALL => ops::store_get_all(vm, this, arg(0), arg(1), false),
        N_IDB_STORE_GET_ALL_KEYS => ops::store_get_all(vm, this, arg(0), arg(1), true),
        N_IDB_STORE_DELETE => ops::store_delete(vm, this, arg(0)),
        N_IDB_STORE_CLEAR => ops::store_clear(vm, this),
        N_IDB_STORE_COUNT => ops::store_count(vm, this, arg(0)),
        N_IDB_STORE_OPEN_CURSOR => ops::store_open_cursor(vm, this, arg(0), arg(1), true),
        N_IDB_STORE_OPEN_KEY_CURSOR => ops::store_open_cursor(vm, this, arg(0), arg(1), false),
        N_IDB_STORE_CREATE_INDEX => ops::store_create_index(vm, this, arg(0), arg(1), arg(2)),
        N_IDB_STORE_DELETE_INDEX => ops::store_delete_index(vm, this, arg(0)),
        N_IDB_STORE_INDEX => ops::store_index(vm, this, arg(0)),

        N_IDB_INDEX_NAME => ops::index_name(vm, this),
        N_IDB_INDEX_OBJECT_STORE => ops::index_store(vm, this),
        N_IDB_INDEX_KEY_PATH => ops::index_key_path(vm, this),
        N_IDB_INDEX_MULTI_ENTRY => ops::index_bool_prop(vm, this, true),
        N_IDB_INDEX_UNIQUE => ops::index_bool_prop(vm, this, false),
        N_IDB_INDEX_GET => ops::index_get(vm, this, arg(0), false),
        N_IDB_INDEX_GET_KEY => ops::index_get(vm, this, arg(0), true),
        N_IDB_INDEX_GET_ALL => ops::index_get_all(vm, this, arg(0), arg(1), false),
        N_IDB_INDEX_GET_ALL_KEYS => ops::index_get_all(vm, this, arg(0), arg(1), true),
        N_IDB_INDEX_COUNT => ops::index_count(vm, this, arg(0)),
        N_IDB_INDEX_OPEN_CURSOR => ops::index_open_cursor(vm, this, arg(0), arg(1), true),
        N_IDB_INDEX_OPEN_KEY_CURSOR => ops::index_open_cursor(vm, this, arg(0), arg(1), false),

        N_IDB_CURSOR_SOURCE => ops::cursor_prop(vm, this, "\0idb.source"),
        N_IDB_CURSOR_DIRECTION => ops::cursor_direction(vm, this),
        N_IDB_CURSOR_KEY => ops::cursor_prop(vm, this, "\0idb.key"),
        N_IDB_CURSOR_PRIMARY_KEY => ops::cursor_prop(vm, this, "\0idb.primaryKey"),
        N_IDB_CURSOR_REQUEST => ops::cursor_prop(vm, this, "\0idb.request"),
        N_IDB_CURSOR_VALUE => ops::cursor_value(vm, this),
        N_IDB_CURSOR_ADVANCE => ops::cursor_advance(vm, this, arg(0)),
        N_IDB_CURSOR_CONTINUE => ops::cursor_continue(vm, this, arg(0), false),
        N_IDB_CURSOR_CONTINUE_PK => ops::cursor_continue_primary_key(vm, this, arg(0), arg(1)),
        N_IDB_CURSOR_UPDATE => ops::cursor_update(vm, this, arg(0)),
        N_IDB_CURSOR_DELETE => ops::cursor_delete(vm, this),

        N_IDB_PUMP => ops::pump_queue(vm),
        _ => Err(host("unknown IndexedDB native id")),
    }
}

/// Persistent per-realm `IndexedDB` state carried across evals and event-loop turns.
#[derive(Debug, Default)]
pub(crate) struct IdbState {
    partitions: BTreeMap<String, Partition>,
    next_partition_id: u64,
    next_id: u64,
    dbs: BTreeMap<u64, OpenDb>,
    txs: BTreeMap<u64, LiveTx>,
    cursors: BTreeMap<u64, LiveCursor>,
    queue: VecDeque<PendingOp>,
    pump_scheduled: bool,
}

#[derive(Debug)]
struct OpenDb {
    origin: String,
    name: String,
    version: u64,
    key: String,
    closed: bool,
    versionchange_tx: Option<u64>,
}

#[derive(Debug)]
struct LiveTx {
    origin: String,
    db_id: u64,
    tx: Option<DetachedIdbTx>,
    mode: IdbMode,
    durability: IdbDurability,
    scope: Vec<String>,
    active: bool,
    aborted: bool,
    finished: bool,
    error: Option<IdbDomError>,
    pending_requests: usize,
    tx_key: String,
    db_key: String,
    open_req_key: Option<String>,
}

#[derive(Debug)]
struct LiveCursor {
    tx_id: u64,
    index: Option<String>,
    direction: CursorDirection,
    with_value: bool,
    got_value: bool,
    store_cursor: Option<ae_storage::StoreCursor>,
    index_cursor: Option<ae_storage::IndexCursor>,
    last_key: Option<Vec<u8>>,
    last_primary_key: Option<Vec<u8>>,
    req_key: String,
    cursor_key: String,
}

#[derive(Debug)]
enum PendingOp {
    OpenDb {
        req_key: String,
        origin: String,
        name: String,
        version: Option<u64>,
    },
    DeleteDb {
        req_key: String,
        origin: String,
        name: String,
    },
    Put {
        tx_id: u64,
        req_key: String,
        store: String,
        explicit_key: Option<IdbKey>,
        graph: ae_storage::Graph,
        root: ae_storage::NodeId,
        overwrite: bool,
    },
    Get {
        tx_id: u64,
        req_key: String,
        store: String,
        index: Option<String>,
        range: IdbKeyRange,
        key_only: bool,
    },
    GetAll {
        tx_id: u64,
        req_key: String,
        store: String,
        index: Option<String>,
        range: IdbKeyRange,
        limit: Option<usize>,
        keys_only: bool,
    },
    Delete {
        tx_id: u64,
        req_key: String,
        store: String,
        range: IdbKeyRange,
    },
    Clear {
        tx_id: u64,
        req_key: String,
        store: String,
    },
    Count {
        tx_id: u64,
        req_key: String,
        store: String,
        index: Option<String>,
        range: IdbKeyRange,
    },
    CursorOpen {
        tx_id: u64,
        cursor_id: u64,
        req_key: String,
    },
    CursorStep {
        tx_id: u64,
        cursor_id: u64,
        req_key: String,
        advance_count: Option<u32>,
        continue_key: Option<Vec<u8>>,
        continue_pk: Option<Vec<u8>>,
    },
    CursorUpdate {
        tx_id: u64,
        cursor_id: u64,
        req_key: String,
        graph: ae_storage::Graph,
        root: ae_storage::NodeId,
    },
    CursorDelete {
        tx_id: u64,
        cursor_id: u64,
        req_key: String,
    },
    FinishTx {
        tx_id: u64,
    },
}

/// `DOMException` name produced for a failed `IndexedDB` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdbDomError {
    /// `ConstraintError` (unique collision, duplicate `add`, exhausted key generator).
    Constraint,
    /// `DataError` (invalid key, invalid key path, invalid range).
    Data,
    /// `DataCloneError` (non-cloneable value or invalid key injection target).
    DataClone,
    /// `InvalidStateError` (missing store/index or invalid request state).
    InvalidState,
    /// `NotFoundError` (missing database, object store, index, or cursor entry).
    NotFound,
    /// `ReadOnlyError` (write inside a `readonly` transaction).
    ReadOnly,
    /// `TransactionInactiveError` (request outside an active transaction).
    TransactionInactive,
    /// `VersionError` (requested version lower than existing version).
    Version,
    /// `QuotaExceededError`.
    QuotaExceeded,
    /// `AbortError`.
    Abort,
    /// `TypeError` (invalid argument value such as `advance(0)` or unknown mode).
    Type,
    /// `UnknownError` (backing I/O or corruption failure).
    Unknown,
}

impl IdbDomError {
    /// Exact W3C `DOMException.name` string.
    #[must_use]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Constraint => "ConstraintError",
            Self::Data => "DataError",
            Self::DataClone => "DataCloneError",
            Self::InvalidState => "InvalidStateError",
            Self::NotFound => "NotFoundError",
            Self::ReadOnly => "ReadOnlyError",
            Self::TransactionInactive => "TransactionInactiveError",
            Self::Version => "VersionError",
            Self::QuotaExceeded => "QuotaExceededError",
            Self::Abort => "AbortError",
            Self::Type => "TypeError",
            Self::Unknown => "UnknownError",
        }
    }

    /// Maps an `ae_storage::StorageError` to its W3C `IndexedDB` `DOMException`.
    #[must_use]
    pub(crate) const fn from_storage(err: &StorageError) -> Self {
        match err {
            StorageError::Constraint | StorageError::AlreadyExists => Self::Constraint,
            StorageError::InvalidKeyRange
            | StorageError::InvalidVersion
            | StorageError::InvalidName => Self::Data,
            StorageError::DataClone => Self::DataClone,
            StorageError::InvalidMode | StorageError::OutOfScope => Self::InvalidState,
            StorageError::UnknownDatabase
            | StorageError::UnknownStore
            | StorageError::UnknownIndex
            | StorageError::NotFound => Self::NotFound,
            StorageError::ReadOnly => Self::ReadOnly,
            StorageError::TransactionInactive => Self::TransactionInactive,
            StorageError::VersionError { .. } => Self::Version,
            StorageError::QuotaExceeded { .. } => Self::QuotaExceeded,
            StorageError::InvalidAdvance => Self::Type,
            _ => Self::Unknown,
        }
    }
}

/// Parses `IDBTransactionDurability` (`"default"`, `"strict"`, `"relaxed"`).
///
/// # Errors
/// Returns [`IdbDomError::Type`] for any unknown durability string.
pub(crate) fn parse_durability(raw: Option<&str>) -> Result<IdbDurability, IdbDomError> {
    match raw {
        None | Some("default") => Ok(IdbDurability::Default),
        Some("strict") => Ok(IdbDurability::Strict),
        Some("relaxed") => Ok(IdbDurability::Relaxed),
        Some(_) => Err(IdbDomError::Type),
    }
}

/// Parses `IDBTransactionMode` (`"readonly"`, `"readwrite"`).
///
/// # Errors
/// Returns [`IdbDomError::Type`] for any unknown or disallowed mode.
pub(crate) fn parse_mode(raw: &str) -> Result<IdbMode, IdbDomError> {
    match raw {
        "readonly" => Ok(IdbMode::ReadOnly),
        "readwrite" => Ok(IdbMode::ReadWrite),
        _ => Err(IdbDomError::Type),
    }
}

/// Parses `IDBCursorDirection` (`"next"`, `"nextunique"`, `"prev"`, `"prevunique"`).
///
/// # Errors
/// Returns [`IdbDomError::Type`] for any unknown direction string.
pub(crate) fn parse_cursor_direction(raw: Option<&str>) -> Result<CursorDirection, IdbDomError> {
    match raw {
        None | Some("next") => Ok(CursorDirection::Next),
        Some("nextunique") => Ok(CursorDirection::NextUnique),
        Some("prev") => Ok(CursorDirection::Prev),
        Some("prevunique") => Ok(CursorDirection::PrevUnique),
        Some(_) => Err(IdbDomError::Type),
    }
}

/// Formats `IdbMode` as the W3C `IDBTransactionMode` string.
pub(crate) const fn mode_str(mode: IdbMode) -> &'static str {
    match mode {
        IdbMode::ReadOnly => "readonly",
        IdbMode::ReadWrite => "readwrite",
        IdbMode::VersionChange => "versionchange",
    }
}

/// Formats `IdbDurability` as the W3C `IDBTransactionDurability` string.
pub(crate) const fn durability_str(durability: IdbDurability) -> &'static str {
    match durability {
        IdbDurability::Default => "default",
        IdbDurability::Strict => "strict",
        IdbDurability::Relaxed => "relaxed",
    }
}

/// Formats `CursorDirection` as the W3C `IDBCursorDirection` string.
pub(crate) const fn direction_str(direction: CursorDirection) -> &'static str {
    match direction {
        CursorDirection::Next => "next",
        CursorDirection::NextUnique => "nextunique",
        CursorDirection::Prev => "prev",
        CursorDirection::PrevUnique => "prevunique",
    }
}

/// `IDBFactory.cmp(first, second)` returning `-1`, `0`, or `1`.
///
/// # Errors
/// Returns [`IdbDomError::Data`] if either key fails validation.
pub(crate) fn idb_cmp(first: &IdbKey, second: &IdbKey) -> Result<i32, IdbDomError> {
    first
        .validate()
        .map_err(|e| IdbDomError::from_storage(&e))?;
    second
        .validate()
        .map_err(|e| IdbDomError::from_storage(&e))?;
    Ok(match first.spec_cmp(second) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    })
}

/// Constructs an `IDBKeyRange` from validated JS-side bounds.
///
/// # Errors
/// Returns [`IdbDomError::Data`] if bounds are invalid or inverted.
#[cfg(test)]
pub(crate) fn idb_key_range_bound(
    lower: &IdbKey,
    upper: &IdbKey,
    lower_open: bool,
    upper_open: bool,
) -> Result<IdbKeyRange, IdbDomError> {
    IdbKeyRange::bound_keys(lower, upper, lower_open, upper_open)
        .map_err(|e| IdbDomError::from_storage(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durability_mode_cursor_and_maps_errors() -> Result<(), IdbDomError> {
        assert_eq!(parse_durability(None)?, IdbDurability::Default);
        assert_eq!(parse_durability(Some("strict"))?, IdbDurability::Strict);
        assert_eq!(parse_durability(Some("relaxed"))?, IdbDurability::Relaxed);
        assert_eq!(parse_durability(Some("bogus")), Err(IdbDomError::Type));

        assert_eq!(parse_mode("readonly")?, IdbMode::ReadOnly);
        assert_eq!(parse_mode("readwrite")?, IdbMode::ReadWrite);
        assert_eq!(parse_mode("versionchange"), Err(IdbDomError::Type));

        assert_eq!(parse_cursor_direction(None)?, CursorDirection::Next);
        assert_eq!(
            parse_cursor_direction(Some("prevunique"))?,
            CursorDirection::PrevUnique
        );
        assert_eq!(
            parse_cursor_direction(Some("sideways")),
            Err(IdbDomError::Type)
        );

        assert_eq!(
            IdbDomError::from_storage(&StorageError::Constraint).name(),
            "ConstraintError"
        );
        assert_eq!(
            IdbDomError::from_storage(&StorageError::ReadOnly).name(),
            "ReadOnlyError"
        );
        assert_eq!(
            IdbDomError::from_storage(&StorageError::VersionError {
                requested: 1,
                existing: 2
            })
            .name(),
            "VersionError"
        );
        Ok(())
    }

    #[test]
    fn cmp_and_key_range_enforce_spec_rules() -> Result<(), IdbDomError> {
        let num = IdbKey::number(42.0).map_err(|e| IdbDomError::from_storage(&e))?;
        let date = IdbKey::date(0.0).map_err(|e| IdbDomError::from_storage(&e))?;
        let text = IdbKey::text("hello");
        assert_eq!(idb_cmp(&num, &date)?, -1);
        assert_eq!(idb_cmp(&date, &text)?, -1);
        assert_eq!(idb_cmp(&text, &text)?, 0);

        let range = idb_key_range_bound(&num, &text, false, true)?;
        assert!(!range.lower_open());
        assert!(range.upper_open());
        assert_eq!(
            idb_key_range_bound(&text, &num, false, false),
            Err(IdbDomError::Data)
        );
        Ok(())
    }
}
