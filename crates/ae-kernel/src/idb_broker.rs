//! The browser process's `IndexedDB` server, as its sandboxed renderers reach
//! it.
//!
//! Each renderer gets one socket of its own, served by one thread, so database
//! work never waits for the window's event loop. A renderer names the view a
//! document runs in; the storage key is the one the browser process recorded
//! when it sent that document there. Persistent profiles keep the databases in
//! the sandboxed storage process, the others in the browser process.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use ae_base::{StoragePartitionId, stack};
use ae_ipc::KernelChannel;
use ae_storage::{
    DEFAULT_STORAGE_QUOTA, IdbLimits, StorageBucketKey, StorageService, idb, idb_wire,
};
use ae_url::Url;

use crate::KernelError;
use crate::storage_proc::{StorageProcessClient, StorageScopeHeader};

/// Longest message either side of a renderer's storage socket accepts.
const MAX_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
/// Longest command batch: what still fits in the storage process's envelope.
const MAX_COMMAND_BYTES: usize = MAX_MESSAGE_BYTES - 64 * 1024;
/// View and page numbers ahead of the commands.
const REQUEST_HEADER_BYTES: usize = 16;
/// Status and server generation ahead of an event batch.
const REPLY_HEADER_BYTES: usize = 9;
/// The last reply to a request, and one followed by another.
const DONE: u8 = 0;
const MORE: u8 = 1;
const REFUSED: u8 = 2;
/// Documents of one renderer that may use databases at once: far more than its
/// views and frames can hold.
const MAX_DOCUMENTS: usize = 4096;

/// Where the databases live.
#[derive(Debug)]
enum Store {
    Memory(Box<StorageService>),
    Process(Box<StorageProcessClient>),
    /// The browser is shutting down.
    Closed,
}

/// Encoded event batches, how often their server has been restarted, and
/// whether more wait.
struct Step {
    generation: u64,
    batches: Vec<Vec<u8>>,
    more: bool,
}

/// One profile's database server.
#[derive(Debug)]
pub struct DatabaseBroker {
    store: Mutex<Store>,
    /// Renderers connected so far. The server's page numbers carry the
    /// renderer, which is how it accounts for what each holds.
    renderers: Mutex<u64>,
}

impl DatabaseBroker {
    fn with(store: Store) -> Arc<Self> {
        Arc::new(Self {
            store: Mutex::new(store),
            renderers: Mutex::new(0),
        })
    }

    /// Databases that last as long as the browser process.
    #[must_use]
    pub fn in_memory() -> Arc<Self> {
        Self::with(Store::Memory(Box::new(StorageService::in_memory(
            DEFAULT_STORAGE_QUOTA,
        ))))
    }

    /// Databases kept under `profile_dir` by a sandboxed storage process.
    ///
    /// # Errors
    /// Returns [`KernelError`] when the storage process cannot start.
    pub fn persistent(
        storage_binary: &Path,
        profile_dir: &Path,
        total_quota: u64,
        bottle_quota: u64,
    ) -> Result<Arc<Self>, KernelError> {
        let client = StorageProcessClient::spawn_with_bottle_quota(
            storage_binary,
            profile_dir,
            total_quota,
            bottle_quota,
        )?;
        Ok(Self::with(Store::Process(Box::new(client))))
    }

    /// Ends the storage process, releasing its profile.
    pub(crate) fn close(&self) {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        if let Store::Process(client) = std::mem::replace(&mut *store, Store::Closed) {
            client.shutdown();
        }
    }

    /// Bounds what one renderer can make in-memory databases hold.
    pub(crate) fn limit(&self, limits: IdbLimits) {
        if let Ok(mut store) = self.store.lock()
            && let Store::Memory(service) = &mut *store
        {
            service.set_idb_limits(limits);
        }
    }

    /// A number for the next renderer, from 1: page numbers below it shifted
    /// up are the embedder's own, which are not accounted.
    fn new_renderer(&self) -> u64 {
        let mut renderers = self
            .renderers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *renderers += 1;
        *renderers
    }

    /// Carries out one encoded command batch for `page`; an empty one asks what
    /// is waiting. `None` if it could not be, and the outcome is unknown. The
    /// databases are free again when this returns, so a renderer that does not
    /// read its answer holds nobody else up.
    fn step(&self, key: &StorageBucketKey, page: u64, commands: Vec<u8>) -> Option<Step> {
        match &mut *self.store.lock().ok()? {
            Store::Memory(service) => {
                let commands = if commands.is_empty() {
                    Vec::new()
                } else {
                    idb_wire::decode_commands(&commands).ok()?
                };
                let (mut events, more) = service.idb_step(key, page, commands);
                let mut batches = Vec::new();
                while !events.is_empty() {
                    let (bytes, taken) =
                        idb_wire::encode_events_within(&mut events, MAX_COMMAND_BYTES);
                    batches.push(bytes);
                    events.drain(..taken);
                }
                Some(Step {
                    generation: 0,
                    batches,
                    more,
                })
            }
            Store::Process(client) => {
                let scope = StorageScopeHeader::from_parts(
                    key.partition.raw(),
                    &key.top_level_site,
                    &key.origin,
                    &key.bucket,
                )
                .ok()?;
                let (events, more) = client.idb_step(&scope, page, commands).ok()?;
                Some(Step {
                    generation: client.restart_count(),
                    batches: vec![events],
                    more,
                })
            }
            Store::Closed => None,
        }
    }

    /// Gives a renderer of `partition` its socket, served until the renderer
    /// closes it.
    pub(crate) fn connect(
        self: &Arc<Self>,
        partition: StoragePartitionId,
    ) -> Result<(RendererDocuments, OwnedFd), KernelError> {
        let (ours, theirs) = UnixStream::pair().map_err(ae_ipc::IpcError::from)?;
        let documents = RendererDocuments {
            partition,
            views: Arc::default(),
        };
        let broker = Arc::clone(self);
        let served = documents.clone();
        std::thread::Builder::new()
            .name("ae-idb-broker".to_owned())
            .stack_size(stack::PAGE_THREAD_BYTES)
            .spawn(move || {
                stack::declare_thread(stack::PAGE_THREAD_BYTES);
                Renderer::new(broker, served).serve(KernelChannel::from_stream(ours));
            })
            .map_err(ae_ipc::IpcError::from)?;
        Ok((documents, OwnedFd::from(theirs)))
    }
}

/// What the browser process has sent to one renderer's views.
#[derive(Debug, Clone)]
pub(crate) struct RendererDocuments {
    partition: StoragePartitionId,
    views: Arc<Mutex<HashMap<u64, StorageBucketKey>>>,
}

impl RendererDocuments {
    /// Records that `view` is about to show the document at `url` under the
    /// top-level document at `top_url`. A document with an opaque origin or
    /// site gets no databases.
    pub(crate) fn bind(&self, view: u64, url: &str, top_url: &str) {
        let key = self.key_of(url, top_url);
        let mut views = self.views.lock().unwrap_or_else(PoisonError::into_inner);
        match key {
            Some(key) => views.insert(view, key),
            None => views.remove(&view),
        };
    }

    pub(crate) fn unbind(&self, view: u64) {
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&view);
    }

    #[cfg(test)]
    pub(crate) fn bound_views(&self) -> Vec<u64> {
        self.views
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect()
    }

    fn key_of(&self, url: &str, top_url: &str) -> Option<StorageBucketKey> {
        let origin = Url::parse(url).ok()?.origin();
        if origin.is_opaque() {
            return None;
        }
        let site = Url::parse(top_url).ok()?.origin().to_site_key()?;
        StorageBucketKey::default_bucket(self.partition, &site, &origin.serialize()).ok()
    }

    fn key(&self, view: u64) -> Option<StorageBucketKey> {
        self.views.lock().ok()?.get(&view).cloned()
    }
}

/// One document that has used a database.
#[derive(Debug)]
struct Document {
    view: u64,
    key: StorageBucketKey,
    page: u64,
}

/// The serving side of one renderer's socket.
#[derive(Debug)]
struct Renderer {
    broker: Arc<DatabaseBroker>,
    documents: RendererDocuments,
    /// By the renderer's page number.
    pages: BTreeMap<u64, Document>,
    /// This renderer's number, and how many documents it has had.
    number: u64,
    documents_seen: u64,
}

impl Renderer {
    fn new(broker: Arc<DatabaseBroker>, documents: RendererDocuments) -> Self {
        let number = broker.new_renderer();
        Self {
            broker,
            documents,
            pages: BTreeMap::new(),
            number,
            documents_seen: 0,
        }
    }

    /// Answers requests until the renderer goes, then ends what its documents
    /// held.
    fn serve(mut self, mut channel: KernelChannel) {
        while let Ok(request) = channel.recv_long(MAX_MESSAGE_BYTES, None) {
            if self.answer(&mut channel, request).is_err() {
                break;
            }
        }
        for document in std::mem::take(&mut self.pages).into_values() {
            let gone = idb_wire::encode_commands(&[idb::Command::Disconnect]);
            let _ = self.broker.step(&document.key, document.page, gone);
        }
    }

    /// Sends the replies to one request, one batch of results at a time.
    fn answer(
        &mut self,
        channel: &mut KernelChannel,
        mut request: Vec<u8>,
    ) -> Result<(), ae_ipc::IpcError> {
        let Some((view, page)) = request_header(&request) else {
            return send_reply(channel, REFUSED, 0, &[]);
        };
        request.drain(..REQUEST_HEADER_BYTES);
        // More would not fit the storage process's envelope.
        if request.len() > MAX_COMMAND_BYTES {
            return send_reply(channel, REFUSED, 0, &[]);
        }
        let leaving = request == idb_wire::encode_commands(&[idb::Command::Disconnect]);
        let Some((key, server_page)) = self.document(view, page, &request) else {
            // Nothing is known of a page that has sent no commands.
            let status = if request.is_empty() || leaving {
                DONE
            } else {
                REFUSED
            };
            return send_reply(channel, status, 0, &[]);
        };
        let mut commands = request;
        loop {
            let Some(step) = self
                .broker
                .step(&key, server_page, std::mem::take(&mut commands))
            else {
                return send_reply(channel, REFUSED, 0, &[]);
            };
            if leaving {
                self.pages.remove(&page);
            }
            let last = step.batches.len().saturating_sub(1);
            for (at, batch) in step.batches.iter().enumerate() {
                let status = if step.more || at < last { MORE } else { DONE };
                send_reply(channel, status, step.generation, batch)?;
            }
            if !step.more {
                if step.batches.is_empty() {
                    send_reply(channel, DONE, step.generation, &[])?;
                }
                return Ok(());
            }
        }
    }

    /// The storage key and server page number of the renderer's page `page` in
    /// `view`, known from its first commands on.
    fn document(
        &mut self,
        view: u64,
        page: u64,
        commands: &[u8],
    ) -> Option<(StorageBucketKey, u64)> {
        if let Some(document) = self.pages.get(&page) {
            return (document.view == view).then(|| (document.key.clone(), document.page));
        }
        let leaving = commands == idb_wire::encode_commands(&[idb::Command::Disconnect]);
        if commands.is_empty() || leaving || self.pages.len() >= MAX_DOCUMENTS {
            return None;
        }
        let key = self.documents.key(view)?;
        self.documents_seen += 1;
        let server_page = self.number << 32 | (self.documents_seen & u64::from(u32::MAX));
        self.pages.insert(
            page,
            Document {
                view,
                key: key.clone(),
                page: server_page,
            },
        );
        Some((key, server_page))
    }
}

/// The view and page numbers ahead of a request's commands.
fn request_header(request: &[u8]) -> Option<(u64, u64)> {
    let header: [u8; REQUEST_HEADER_BYTES] =
        request.get(..REQUEST_HEADER_BYTES)?.try_into().ok()?;
    let (view, page) = header.split_at(8);
    Some((
        u64::from_le_bytes(view.try_into().ok()?),
        u64::from_le_bytes(page.try_into().ok()?),
    ))
}

fn send_reply(
    channel: &mut KernelChannel,
    status: u8,
    generation: u64,
    batch: &[u8],
) -> Result<(), ae_ipc::IpcError> {
    let mut reply = Vec::with_capacity(REPLY_HEADER_BYTES + batch.len());
    reply.push(status);
    reply.extend_from_slice(&generation.to_le_bytes());
    reply.extend_from_slice(batch);
    channel.send_long(&reply, MAX_MESSAGE_BYTES)
}

/// The renderer's end of its storage socket.
#[derive(Debug)]
pub struct BrokerClient {
    channel: KernelChannel,
}

impl BrokerClient {
    /// Takes the socket the browser process passed with the site assignment.
    #[must_use]
    pub fn new(socket: OwnedFd) -> Self {
        Self {
            channel: KernelChannel::from_stream(UnixStream::from(socket)),
        }
    }

    /// Sends the commands of page `page` in `view` and returns the server's
    /// generation and the event batches waiting for that page.
    ///
    /// # Errors
    /// Returns [`KernelError`] on transport failure or a refused batch.
    pub fn exchange(
        &mut self,
        view: u64,
        page: u64,
        commands: &[u8],
    ) -> Result<(u64, Vec<Vec<u8>>), KernelError> {
        let mut request = Vec::with_capacity(REQUEST_HEADER_BYTES + commands.len());
        request.extend_from_slice(&view.to_le_bytes());
        request.extend_from_slice(&page.to_le_bytes());
        request.extend_from_slice(commands);
        self.channel.send_long(&request, MAX_COMMAND_BYTES)?;
        let mut batches = Vec::new();
        loop {
            let mut reply = self.channel.recv_long(MAX_MESSAGE_BYTES, None)?;
            let header: Option<[u8; REPLY_HEADER_BYTES]> = reply
                .get(..REPLY_HEADER_BYTES)
                .and_then(|header| header.try_into().ok());
            let Some([status, generation @ ..]) = header else {
                return Err(KernelError::ProtocolViolation("malformed database reply"));
            };
            reply.drain(..REPLY_HEADER_BYTES);
            if !reply.is_empty() {
                batches.push(reply);
            }
            match status {
                MORE => {}
                DONE => return Ok((u64::from_le_bytes(generation), batches)),
                _ => return Err(KernelError::ProtocolViolation("database batch refused")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const URL: &str = "https://app.example/page";

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn renderer(broker: &Arc<DatabaseBroker>) -> TestResult<(RendererDocuments, BrokerClient)> {
        let (documents, socket) = broker.connect(StoragePartitionId::new(1))?;
        Ok((documents, BrokerClient::new(socket)))
    }

    fn open(version: u64) -> Vec<u8> {
        idb_wire::encode_commands(&[idb::Command::Open {
            request: 1,
            connection: 2,
            upgrade: 3,
            name: "db".encode_utf16().collect(),
            version: Some(version),
        }])
    }

    fn events(answer: (u64, Vec<Vec<u8>>)) -> TestResult<Vec<idb::Event>> {
        let mut events = Vec::new();
        for batch in answer.1 {
            events.extend(idb_wire::decode_events(&batch)?);
        }
        Ok(events)
    }

    #[test]
    fn a_renderer_reaches_only_what_the_browser_sent_to_its_views() -> TestResult {
        let broker = DatabaseBroker::in_memory();
        let (documents, mut client) = renderer(&broker)?;
        documents.bind(1, URL, URL);
        documents.bind(2, "https://other.example/", URL);
        let (_elsewhere, mut stranger) = renderer(&broker)?;
        assert!(stranger.exchange(1, 1, &open(1)).is_err());
        assert!(client.exchange(9, 1, &open(1)).is_err());
        let opened = events(client.exchange(1, 1, &open(1))?)?;
        assert!(matches!(opened[..], [idb::Event::UpgradeNeeded { .. }]));
        // A page stays in the view, and so under the key, it started in.
        assert!(client.exchange(2, 1, &open(1)).is_err());
        assert_eq!(events(client.exchange(9, 2, &[])?)?, []);
        Ok(())
    }

    #[test]
    fn what_a_gone_renderer_held_is_released() -> TestResult {
        let broker = DatabaseBroker::in_memory();
        let (documents, mut holder) = renderer(&broker)?;
        documents.bind(1, URL, URL);
        // An upgrade nobody finishes keeps every later open waiting.
        holder.exchange(1, 1, &open(1))?;
        let (documents, mut waiter) = renderer(&broker)?;
        documents.bind(1, URL, URL);
        assert_eq!(events(waiter.exchange(1, 1, &open(1))?)?, []);
        drop(holder);
        let started = Instant::now();
        loop {
            let seen = events(waiter.exchange(1, 1, &[])?)?;
            if matches!(seen[..], [idb::Event::UpgradeNeeded { .. }]) {
                return Ok(());
            }
            assert!(seen.is_empty(), "{seen:?}");
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
