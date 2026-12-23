//! The `IndexedDB` database server and the messages a page exchanges with it.
//!
//! Spec: W3C `IndexedDB` 3.0 §2 (concepts) and §5–§6 (algorithms). The server
//! lives with the data: in the sandboxed storage process for a persistent
//! profile, in the page's process for an ephemeral one. Pages reach it only
//! through [`crate::StorageService::idb`], which fixes the storage key.

mod bounds;
mod catalog;
mod limits;
pub mod proto;
mod read;
mod records;
mod server;
mod transaction;
mod view;
pub mod wire;

pub use limits::IdbLimits;
pub use server::IdbServer;
