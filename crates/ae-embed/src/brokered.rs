//! `IndexedDB` for the documents of a renderer process, whose databases are the
//! browser process's and are reached over the socket it passed with the site
//! assignment.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ae_base::StoragePartitionId;
use ae_kernel::BrokerClient;
use ae_runtime::{DatabaseTransport, WebStorageRuntime};
use ae_storage::{StorageBucketKey, idb};

use crate::database_thread::{DatabaseLink, DatabaseThread};

/// A renderer's channel to the browser's database server.
#[derive(Debug, Clone)]
pub struct BrokeredDatabases {
    socket: Arc<Mutex<BrokerClient>>,
}

impl BrokeredDatabases {
    /// Takes the descriptor that came with the site assignment.
    #[must_use]
    pub fn new(socket: OwnedFd) -> Self {
        Self {
            socket: Arc::new(Mutex::new(BrokerClient::new(socket))),
        }
    }

    /// The storage runtime for a document of `view`: Web Storage as for any
    /// ephemeral runtime, and the browser's databases under the storage key the
    /// browser recorded for that view.
    #[must_use]
    pub fn runtime_for(&self, view: u64) -> WebStorageRuntime {
        let runtime = WebStorageRuntime::in_memory(
            StoragePartitionId::new(0),
            ae_runtime::DEFAULT_STORAGE_QUOTA,
            ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
        );
        runtime.route_databases(Box::new(ViewDatabases {
            thread: DatabaseThread::default(),
            link: Arc::new(Mutex::new(ViewLink {
                socket: Arc::clone(&self.socket),
                view,
                generation: 0,
            })),
        }));
        runtime
    }
}

struct ViewDatabases {
    /// Dropped first, so queued writes reach the server before the link goes.
    thread: DatabaseThread,
    link: Arc<Mutex<ViewLink>>,
}

impl DatabaseTransport for ViewDatabases {
    fn send(&mut self, key: &StorageBucketKey, page: u64, commands: Vec<idb::Command>) {
        self.thread.send(&self.link, key, page, commands);
    }

    fn receive(&mut self, key: &StorageBucketKey, page: u64, wait: Duration) -> Vec<idb::Event> {
        self.thread.receive(&self.link, key, page, wait)
    }

    fn awaiting(&self, page: u64) -> bool {
        self.thread.awaiting(page)
    }
}

struct ViewLink {
    socket: Arc<Mutex<BrokerClient>>,
    view: u64,
    /// The server generation in the last reply.
    generation: u64,
}

impl DatabaseLink for ViewLink {
    /// The browser names the storage key from the view; `_key`, which this
    /// process computed, never leaves it.
    fn exchange(
        &mut self,
        _key: &StorageBucketKey,
        page: u64,
        commands: Vec<u8>,
    ) -> Option<Vec<Vec<u8>>> {
        let (generation, batches) = self
            .socket
            .lock()
            .ok()?
            .exchange(self.view, page, &commands)
            .ok()?;
        self.generation = generation;
        Some(batches)
    }

    fn generation(&self) -> u64 {
        self.generation
    }
}
