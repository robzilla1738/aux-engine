//! Failures from the storage partition. Quota and constraint failures leave
//! the caller's overlay unchanged.

use std::fmt;

use ae_storage_kv::KvError;

/// Failure of a partition operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    /// The overlay was read-only.
    ReadOnly,
    /// The name was empty or contained a NUL.
    InvalidName,
    /// A Web Storage area identifier was empty.
    InvalidStorageArea,
    /// The path was empty, absolute in a non-canonical way, or contained `.` or `..`.
    InvalidPath,
    /// A directory operation targeted a file, or a file operation targeted a directory.
    NotAFile,
    /// The parent directory or sync handle does not exist.
    NotFound,
    /// The database, store, directory, or cache entry already exists.
    AlreadyExists,
    /// No database with that name has been created.
    UnknownDatabase,
    /// No object store with that name has been created.
    UnknownStore,
    /// The index is not on the object store.
    UnknownIndex,
    /// A unique index already holds the key for a different record.
    Constraint,
    /// A key range was inverted, or an open bound met an equal key.
    InvalidKeyRange,
    /// The object store is outside the transaction scope.
    OutOfScope,
    /// The transaction already committed or aborted.
    TransactionInactive,
    /// The operation is not allowed in this transaction mode.
    InvalidMode,
    /// An `IndexedDB` cursor advance count was zero.
    InvalidAdvance,
    /// A versionchange or delete request is blocked by open connections.
    UpgradeBlocked {
        /// Connections still open on the database.
        open: u32,
    },
    /// The storage manager does not know that origin.
    UnknownOrigin,
    /// An `IndexedDB` version was 0.
    InvalidVersion,
    /// The requested version was not above the stored version.
    VersionError {
        /// Version the caller asked for.
        requested: u64,
        /// Version already stored for the database.
        existing: u64,
    },
    /// A directory still has entries, so it was not removed.
    NotEmpty,
    /// A sync access handle already has the path.
    Busy,
    /// A length did not fit in the counter we store.
    TooLarge,
    /// Stored bytes could not be decoded.
    Corrupt,
    /// Cache status was outside 100..=599.
    InvalidStatus,
    /// The write would pass the partition quota. Nothing was shortened to fit.
    QuotaExceeded {
        /// Byte count the write would have committed inside the overlay.
        used: u64,
        /// Partition cap.
        quota: u64,
    },
    /// Structured clone rejected the value. The record was not written.
    DataClone,
    /// A durable file could not be read or written. The in-memory commit stands
    /// only when [`crate::DurablePartition::commit`] returns this after publishing
    /// the revision; [`crate::DurablePartition::sync`] retries the disk write.
    Io(String),
    /// Another commit landed before this dirty overlay.
    Conflict {
        /// Revision the overlay read.
        base: u64,
        /// Revision now committed.
        current: u64,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => formatter.write_str("storage transaction is read-only"),
            Self::InvalidName => formatter.write_str("storage name is empty or contains NUL"),
            Self::InvalidStorageArea => formatter.write_str("web storage area identifier is empty"),
            Self::InvalidPath => formatter.write_str("storage path is not canonical"),
            Self::NotAFile => formatter.write_str("storage path is not a file"),
            Self::NotFound => formatter.write_str("storage entry was not found"),
            Self::AlreadyExists => formatter.write_str("storage entry already exists"),
            Self::UnknownDatabase => formatter.write_str("unknown database"),
            Self::UnknownStore => formatter.write_str("unknown object store"),
            Self::UnknownIndex => formatter.write_str("unknown index"),
            Self::Constraint => formatter.write_str("unique index constraint failed"),
            Self::InvalidKeyRange => formatter.write_str("key range is inverted or empty"),
            Self::OutOfScope => {
                formatter.write_str("object store is outside the transaction scope")
            }
            Self::TransactionInactive => formatter.write_str("transaction is no longer active"),
            Self::InvalidMode => {
                formatter.write_str("operation is not allowed in this transaction mode")
            }
            Self::InvalidAdvance => {
                formatter.write_str("IndexedDB cursor advance count must be positive")
            }
            Self::UpgradeBlocked { open } => {
                write!(
                    formatter,
                    "IndexedDB upgrade is blocked by {open} open connection(s)"
                )
            }
            Self::UnknownOrigin => formatter.write_str("unknown storage origin"),
            Self::InvalidVersion => formatter.write_str("IndexedDB version must be at least 1"),
            Self::VersionError {
                requested,
                existing,
            } => write!(
                formatter,
                "requested version {requested} is not above existing version {existing}"
            ),
            Self::NotEmpty => formatter.write_str("directory is not empty"),
            Self::Busy => formatter.write_str("path is locked by a sync access handle"),
            Self::TooLarge => formatter.write_str("storage length overflow"),
            Self::Corrupt => formatter.write_str("stored bytes are corrupt"),
            Self::InvalidStatus => formatter.write_str("cache status must be 100..=599"),
            Self::DataClone => formatter.write_str("structured clone rejected the value"),
            Self::Io(message) => write!(formatter, "storage durability: {message}"),
            Self::QuotaExceeded { used, quota } => {
                write!(
                    formatter,
                    "quota exceeded: {used} bytes would exceed {quota}"
                )
            }
            Self::Conflict { base, current } => {
                write!(
                    formatter,
                    "storage conflict: base {base}, current {current}"
                )
            }
        }
    }
}

impl std::error::Error for StorageError {}

impl From<KvError> for StorageError {
    fn from(error: KvError) -> Self {
        match error {
            KvError::Conflict { base, current } => Self::Conflict { base, current },
            KvError::LengthOverflow => Self::TooLarge,
            KvError::Corrupt => Self::Corrupt,
            KvError::NotFound => Self::NotFound,
            KvError::AlreadyExists => Self::AlreadyExists,
            KvError::Locked => Self::Busy,
            KvError::Io(message) => Self::Io(message),
        }
    }
}
