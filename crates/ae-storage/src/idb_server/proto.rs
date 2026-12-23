//! Messages between a page's `IndexedDB` objects and the database server.
//!
//! Spec: W3C `IndexedDB` 3.0 §5 (algorithms). The page holds requests,
//! transactions, and events; the server holds connections, scheduling, and
//! data. A message never names an origin: the storage key is fixed by whoever
//! carries the message.

use crate::idb_key::IdbKeyPath;
use crate::idb_range::IdbKeyRange;

/// A database, store, or index name. Names are `DOMString`s, so lone
/// surrogates and NUL are legal.
pub type Name = Vec<u16>;

/// `IDBTransaction.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `"readonly"`.
    ReadOnly,
    /// `"readwrite"`.
    ReadWrite,
    /// `"versionchange"`; only the server starts one.
    VersionChange,
}

/// `IDBTransaction.durability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// `"default"`, treated as relaxed.
    #[default]
    Default,
    /// `"strict"`: on disk before `complete`.
    Strict,
    /// `"relaxed"`.
    Relaxed,
}

/// `IDBCursorDirection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// `"next"`.
    #[default]
    Next,
    /// `"nextunique"`.
    NextUnique,
    /// `"prev"`.
    Prev,
    /// `"prevunique"`.
    PrevUnique,
}

impl Direction {
    /// Whether keys are visited from high to low.
    #[must_use]
    pub const fn is_reverse(self) -> bool {
        matches!(self, Self::Prev | Self::PrevUnique)
    }

    /// Whether each index key is visited once.
    #[must_use]
    pub const fn is_unique(self) -> bool {
        matches!(self, Self::NextUnique | Self::PrevUnique)
    }
}

/// The records a request reads: an object store, or one of its indexes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Object store name.
    pub store: Name,
    /// Index name when the request is made on an index.
    pub index: Option<Name>,
}

/// What `getAll`, `getAllKeys`, and `getAllRecords` return for each match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Record values.
    Values,
    /// Primary keys.
    Keys,
    /// Key, primary key, and value.
    Records,
}

/// Where a cursor looks for its next record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Seek {
    /// Encoded key and primary key of the current position, if any.
    pub after: Option<(Vec<u8>, Vec<u8>)>,
    /// `continue(key)` target.
    pub key: Option<Vec<u8>>,
    /// `continuePrimaryKey` target; requires `key`.
    pub primary_key: Option<Vec<u8>>,
    /// Records to move forward; `1` for `continue`.
    pub count: u32,
}

/// One record reached by a cursor or `getAllRecords`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Encoded index key, or the primary key for a store.
    pub key: Vec<u8>,
    /// Encoded primary key.
    pub primary_key: Vec<u8>,
    /// Structured-clone bytes; empty for a key-only read.
    pub value: Vec<u8>,
}

/// One operation inside a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// `createObjectStore`.
    CreateStore {
        /// Store name.
        name: Name,
        /// In-line key path.
        key_path: Option<IdbKeyPath>,
        /// Key generator.
        auto_increment: bool,
    },
    /// `deleteObjectStore`.
    DeleteStore {
        /// Store name.
        name: Name,
    },
    /// Setting `IDBObjectStore.name`.
    RenameStore {
        /// Current name.
        from: Name,
        /// New name.
        to: Name,
    },
    /// `createIndex`.
    CreateIndex {
        /// Store name.
        store: Name,
        /// Index name.
        name: Name,
        /// Path the index keys are read from.
        key_path: IdbKeyPath,
        /// One record per index key.
        unique: bool,
        /// One entry per element of an array value.
        multi_entry: bool,
    },
    /// `deleteIndex`.
    DeleteIndex {
        /// Store name.
        store: Name,
        /// Index name.
        name: Name,
    },
    /// Setting `IDBIndex.name`.
    RenameIndex {
        /// Store name.
        store: Name,
        /// Current name.
        from: Name,
        /// New name.
        to: Name,
    },
    /// `put` and `add`.
    Put {
        /// Store name.
        store: Name,
        /// Structured-clone bytes.
        value: Vec<u8>,
        /// Encoded out-of-line key.
        key: Option<Vec<u8>>,
        /// `false` for `add`.
        overwrite: bool,
    },
    /// `delete`.
    Delete {
        /// Store name.
        store: Name,
        /// Primary keys to remove.
        range: IdbKeyRange,
    },
    /// `clear`.
    Clear {
        /// Store name.
        store: Name,
    },
    /// `get` and `getKey`.
    Get {
        /// Records to read.
        source: Source,
        /// Keys to match.
        range: IdbKeyRange,
        /// `getKey`.
        keys_only: bool,
    },
    /// `getAll`, `getAllKeys`, `getAllRecords`.
    GetAll {
        /// Records to read.
        source: Source,
        /// Keys to match.
        range: IdbKeyRange,
        /// Maximum results; `None` for all.
        limit: Option<u32>,
        /// Visit order.
        direction: Direction,
        /// Result shape.
        want: Want,
    },
    /// `count`.
    Count {
        /// Records to count.
        source: Source,
        /// Keys to match.
        range: IdbKeyRange,
    },
    /// `openCursor`, `continue`, `continuePrimaryKey`, `advance`.
    Iterate {
        /// Records to walk.
        source: Source,
        /// Keys to match.
        range: IdbKeyRange,
        /// Visit order.
        direction: Direction,
        /// Where to continue from.
        seek: Seek,
        /// Whether to return the value.
        values: bool,
    },
}

/// A message from a page to the server. Every identifier is chosen by the page
/// and scoped to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `IDBFactory.open`.
    Open {
        /// Request id.
        request: u64,
        /// Id the connection will have.
        connection: u64,
        /// Id the upgrade transaction will have, if one is needed.
        upgrade: u64,
        /// Database name.
        name: Name,
        /// Requested version.
        version: Option<u64>,
    },
    /// `IDBFactory.deleteDatabase`.
    DeleteDatabase {
        /// Request id.
        request: u64,
        /// Database name.
        name: Name,
    },
    /// `IDBFactory.databases`.
    ListDatabases {
        /// Request id.
        request: u64,
    },
    /// The page finished dispatching `versionchange` on a connection.
    VersionChangeHandled {
        /// Connection id.
        connection: u64,
    },
    /// `IDBDatabase.close`.
    Close {
        /// Connection id.
        connection: u64,
    },
    /// `IDBDatabase.transaction`.
    Begin {
        /// Transaction id.
        txn: u64,
        /// Connection id.
        connection: u64,
        /// Object stores in scope.
        scope: Vec<Name>,
        /// Access mode.
        mode: Mode,
        /// Durability hint.
        durability: Durability,
    },
    /// An operation in a transaction, in the order the page placed it.
    Request {
        /// Transaction id.
        txn: u64,
        /// Request id, or `0` for an operation without a request object,
        /// whose failure aborts the transaction.
        request: u64,
        /// The operation.
        op: Op,
    },
    /// Every request has been answered and handled.
    Commit {
        /// Transaction id.
        txn: u64,
    },
    /// Roll the transaction back.
    Abort {
        /// Transaction id.
        txn: u64,
    },
    /// The page is gone: abort its transactions and close its connections.
    Disconnect,
}

/// `DOMException` name of a failed operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// `ConstraintError`.
    Constraint,
    /// `DataError`.
    Data,
    /// `DataCloneError`.
    DataClone,
    /// `InvalidStateError`.
    InvalidState,
    /// `NotFoundError`.
    NotFound,
    /// `ReadOnlyError`.
    ReadOnly,
    /// `VersionError`.
    Version,
    /// `QuotaExceededError`.
    QuotaExceeded,
    /// `AbortError`.
    Abort,
    /// `UnknownError`: the storage backend failed.
    Unknown,
}

impl ErrorKind {
    /// The `DOMException.name` string.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Constraint => "ConstraintError",
            Self::Data => "DataError",
            Self::DataClone => "DataCloneError",
            Self::InvalidState => "InvalidStateError",
            Self::NotFound => "NotFoundError",
            Self::ReadOnly => "ReadOnlyError",
            Self::Version => "VersionError",
            Self::QuotaExceeded => "QuotaExceededError",
            Self::Abort => "AbortError",
            Self::Unknown => "UnknownError",
        }
    }
}

/// Result of a successful operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// `undefined`.
    Nothing,
    /// An encoded key.
    Key(Vec<u8>),
    /// Structured-clone bytes.
    Value(Vec<u8>),
    /// `getAll`.
    Values(Vec<Vec<u8>>),
    /// `getAllKeys`.
    Keys(Vec<Vec<u8>>),
    /// `getAllRecords`.
    Records(Vec<Record>),
    /// `count`.
    Count(u64),
    /// Cursor position, or `None` when it ran off the end.
    Cursor(Option<Record>),
}

/// Index definition as the page sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSchema {
    /// Index name.
    pub name: Name,
    /// Path the keys are read from.
    pub key_path: IdbKeyPath,
    /// One record per index key.
    pub unique: bool,
    /// One entry per array element.
    pub multi_entry: bool,
}

/// Object store definition as the page sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreSchema {
    /// Store name.
    pub name: Name,
    /// In-line key path.
    pub key_path: Option<IdbKeyPath>,
    /// Key generator.
    pub auto_increment: bool,
    /// Indexes in creation order.
    pub indexes: Vec<IndexSchema>,
}

/// A database's version and object stores.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Schema {
    /// Version.
    pub version: u64,
    /// Object stores in creation order.
    pub stores: Vec<StoreSchema>,
}

/// A message from the server to one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Run `upgradeneeded`; the upgrade transaction has started.
    UpgradeNeeded {
        /// Open request id.
        request: u64,
        /// Version before the upgrade.
        old_version: u64,
        /// Stores before the upgrade, at the new version.
        schema: Schema,
    },
    /// The open request succeeded.
    Opened {
        /// Open request id.
        request: u64,
        /// The database as the connection sees it.
        schema: Schema,
    },
    /// The database was deleted.
    Deleted {
        /// Delete request id.
        request: u64,
        /// Version it had, `0` if it did not exist.
        old_version: u64,
    },
    /// `databases()` result.
    Databases {
        /// Request id.
        request: u64,
        /// Names and versions.
        databases: Vec<(Name, u64)>,
    },
    /// An open or delete request failed.
    Failed {
        /// Request id.
        request: u64,
        /// Why.
        error: ErrorKind,
    },
    /// Another page wants to upgrade or delete this connection's database.
    VersionChange {
        /// Connection id.
        connection: u64,
        /// Current version.
        old_version: u64,
        /// Requested version; `None` for deletion.
        new_version: Option<u64>,
    },
    /// Other connections stayed open after `versionchange`.
    Blocked {
        /// Request id.
        request: u64,
        /// Current version.
        old_version: u64,
        /// Requested version; `None` for deletion.
        new_version: Option<u64>,
    },
    /// An operation finished.
    Done {
        /// Transaction id.
        txn: u64,
        /// Request id.
        request: u64,
        /// Its result.
        result: Result<Output, ErrorKind>,
    },
    /// The transaction's writes are stored.
    Committed {
        /// Transaction id.
        txn: u64,
    },
    /// The server this page was talking to is gone, with everything it held for
    /// the page: connections, transactions, and queued requests. Raised by the
    /// transport; the server itself never sends it.
    Lost,
    /// The transaction was rolled back.
    Aborted {
        /// Transaction id.
        txn: u64,
        /// Why, or `None` when the page asked.
        error: Option<ErrorKind>,
    },
}
