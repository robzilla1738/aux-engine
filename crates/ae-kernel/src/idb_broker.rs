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
use ae_storage::{DEFAULT_STORAGE_QUOTA, StorageBucketKey, StorageService, idb, idb_wire};
use ae_url::Url;

use crate::KernelError;
use crate::storage_proc::{StorageProcessClient, StorageScopeHeader};

/// Longest message either side of a renderer's storage socket accepts.
const MAX_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
/// Longest command batch: what still fits in the storage process's envelope.
const MAX_COMMAND_BYTES: usize = MAX_MESSAGE_BYTES - 64 * 1024;
/// View and page numbers ahead of the commands.
const REQUEST_HEADER_BYTES: usize = 16;
/// Status, server generation and number of event batches.
const REPLY_HEADER_BYTES: usize = 13;
const CARRIED_OUT: u8 = 0;
const REFUSED: u8 = 1;

/// Where the databases live.
#[derive(Debug)]
enum Store {
    Memory(Box<StorageService>),
    Process(Box<StorageProcessClient>),
    /// The browser is shutting down.
    Closed,
}

/// Encoded event batches, and how often their server has been restarted.
type Answer = (u64, Vec<Vec<u8>>);

/// One profile's database server.
#[derive(Debug)]
pub struct DatabaseBroker {
    store: Mutex<Store>,
    /// Page numbers as the server knows them; renderers number their own.
    next_page: Mutex<u64>,
}

impl DatabaseBroker {
    fn with(store: Store) -> Arc<Self> {
        Arc::new(Self {
            store: Mutex::new(store),
            next_page: Mutex::new(0),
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

    fn new_page(&self) -> u64 {
        let mut next = self
            .next_page
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *next += 1;
        *next
    }

    /// Carries out one encoded command batch for `page`; an empty one asks what
    /// is waiting. `None` if it could not be, and the outcome is unknown.
    fn exchange(&self, key: &StorageBucketKey, page: u64, commands: Vec<u8>) -> Option<Answer> {
        match &mut *self.store.lock().ok()? {
            Store::Memory(service) => {
                let commands = if commands.is_empty() {
                    Vec::new()
                } else {
                    idb_wire::decode_commands(&commands).ok()?
                };
                let mut events = service.idb(key, page, commands);
                let mut batches = Vec::new();
                while !events.is_empty() {
                    let (bytes, taken) =
                        idb_wire::encode_events_within(&mut events, MAX_MESSAGE_BYTES);
                    batches.push(bytes);
                    events.drain(..taken);
                }
                Some((0, batches))
            }
            Store::Process(client) => {
                let scope = StorageScopeHeader::from_parts(
                    key.partition.raw(),
                    &key.top_level_site,
                    &key.origin,
                    &key.bucket,
                )
                .ok()?;
                let batches = client.idb_exchange(&scope, page, commands).ok()?;
                Some((client.restart_count(), batches))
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
}

impl Renderer {
    fn new(broker: Arc<DatabaseBroker>, documents: RendererDocuments) -> Self {
        Self {
            broker,
            documents,
            pages: BTreeMap::new(),
        }
    }

    /// Answers requests until the renderer goes, then ends what its documents
    /// held.
    fn serve(mut self, mut channel: KernelChannel) {
        while let Ok(request) = channel.recv_long(MAX_MESSAGE_BYTES, None) {
            let answer = self.answer(request);
            if send_answer(&mut channel, answer).is_err() {
                break;
            }
        }
        for document in std::mem::take(&mut self.pages).into_values() {
            let gone = idb_wire::encode_commands(&[idb::Command::Disconnect]);
            let _ = self.broker.exchange(&document.key, document.page, gone);
        }
    }

    fn answer(&mut self, mut request: Vec<u8>) -> Option<Answer> {
        let header: [u8; REQUEST_HEADER_BYTES] =
            request.get(..REQUEST_HEADER_BYTES)?.try_into().ok()?;
        let (view, page) = header.split_at(8);
        let view = u64::from_le_bytes(view.try_into().ok()?);
        let renderer_page = u64::from_le_bytes(page.try_into().ok()?);
        request.drain(..REQUEST_HEADER_BYTES);
        if request.len() > MAX_COMMAND_BYTES {
            return None;
        }
        let leaving = !request.is_empty()
            && idb_wire::decode_commands(&request)
                .ok()?
                .contains(&idb::Command::Disconnect);
        if !self.pages.contains_key(&renderer_page) {
            if leaving {
                return Some((0, Vec::new()));
            }
            let document = Document {
                view,
                key: self.documents.key(view)?,
                page: self.broker.new_page(),
            };
            self.pages.insert(renderer_page, document);
        }
        let document = self
            .pages
            .get(&renderer_page)
            .filter(|document| document.view == view)?;
        let answer = self.broker.exchange(&document.key, document.page, request);
        if leaving {
            self.pages.remove(&renderer_page);
        }
        answer
    }
}

fn send_answer(
    channel: &mut KernelChannel,
    answer: Option<Answer>,
) -> Result<(), ae_ipc::IpcError> {
    let (status, generation, batches) = match answer {
        Some((generation, batches)) => (CARRIED_OUT, generation, batches),
        None => (REFUSED, 0, Vec::new()),
    };
    let count = u32::try_from(batches.len()).unwrap_or(u32::MAX);
    let mut header = vec![status];
    header.extend_from_slice(&generation.to_le_bytes());
    header.extend_from_slice(&count.to_le_bytes());
    channel.send_long(&header, MAX_MESSAGE_BYTES)?;
    for batch in &batches {
        channel.send_long(batch, MAX_MESSAGE_BYTES)?;
    }
    Ok(())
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
        self.channel.send_long(&request, MAX_MESSAGE_BYTES)?;
        let header: [u8; REPLY_HEADER_BYTES] = self
            .channel
            .recv_long(MAX_MESSAGE_BYTES, None)?
            .try_into()
            .map_err(|_| KernelError::ProtocolViolation("malformed database reply"))?;
        let malformed = KernelError::ProtocolViolation("malformed database reply");
        let [status, rest @ ..] = header;
        let (generation, count) = rest.split_at(8);
        let (Ok(generation), Ok(count)) = (generation.try_into(), count.try_into()) else {
            return Err(malformed);
        };
        let mut batches = Vec::new();
        for _ in 0..u32::from_le_bytes(count) {
            batches.push(self.channel.recv_long(MAX_MESSAGE_BYTES, None)?);
        }
        if status != CARRIED_OUT {
            return Err(KernelError::ProtocolViolation("database batch refused"));
        }
        Ok((u64::from_le_bytes(generation), batches))
    }
}
