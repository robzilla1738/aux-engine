//! The event loop of one endpoint. It takes what the renderer says and what the
//! network says, in turn, and is the only writer to the renderer. A load that is
//! waiting for anything costs no thread.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::Duration;

use ae_ipc::KernelChannel;
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_net::address::AddressSpace;
use ae_net::client::ClientError;
use ae_net::document_policy::DocumentPolicy;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{LoadEvent, LoadId, NetworkService, RequestDescriptor, RequestPriority};

use super::budget::{Held, RendererBudget, Resource};
use super::drive::{Flow, Load};
use super::load::{Asked, Stop};

/// The load id of no load. The network never hands it out, so an event that
/// names it only wakes the loop to read what the renderer said.
pub(super) const WAKE: LoadId = LoadId::from_raw(0);
/// Response bytes of a redirect or preflight read before giving its connection
/// up instead, and how many may be read off at once.
const MAX_DRAIN_BYTES: usize = 64 * 1024;
const MAX_DRAINING: usize = 32;
/// URLs remembered as audio or video.
const MAX_MEDIA_URLS: usize = 512;
/// How soon a pipe is looked at again after it gave something, and the longest
/// a quiet one is left.
const BODY_POLL_MIN: Duration = Duration::from_micros(100);
const BODY_POLL_MAX: Duration = Duration::from_millis(50);
/// How often a load waiting for another document's to end looks for room.
const QUEUE_POLL: Duration = Duration::from_millis(10);

/// What a renderer's message brought with it.
pub(super) type Command = (wire::ClientToNetwork, Option<OwnedFd>);

/// What the loads of one endpoint share.
pub(super) struct Shared {
    pub(super) network: Arc<NetworkService>,
    /// The document's origin, sites and storage partition.
    pub(super) key: NetworkPartitionKey,
    /// Where on the network the document came from.
    pub(super) space: AddressSpace,
    /// The document's Content Security Policy, which its redirects meet here:
    /// the renderer is not told where all of them go.
    pub(super) policy: Option<Arc<DocumentPolicy>>,
    pub(super) writer: KernelChannel,
    /// The renderer can no longer be written to.
    pub(super) gone: bool,
    /// Where the network sends the events of every load of this endpoint.
    pub(super) events: Sender<LoadEvent>,
    /// The renderer's id of the load each network load belongs to.
    routes: HashMap<LoadId, u64>,
    /// Network loads being read off, with what each has given.
    draining: VecDeque<(LoadId, usize)>,
    /// URLs handed over as audio or video, whose later ranges may follow.
    media: VecDeque<String>,
}

impl Shared {
    pub(super) fn new(
        network: Arc<NetworkService>,
        key: NetworkPartitionKey,
        document: (AddressSpace, Option<Arc<DocumentPolicy>>),
        writer: KernelChannel,
        events: Sender<LoadEvent>,
    ) -> Self {
        let (space, policy) = document;
        Self {
            network,
            key,
            space,
            policy,
            writer,
            gone: false,
            events,
            routes: HashMap::new(),
            draining: VecDeque::new(),
            media: VecDeque::new(),
        }
    }

    pub(super) fn send(&mut self, message: wire::NetworkToClient) {
        if self.gone {
            return;
        }
        let sent = wire::encode_network_to_client(message)
            .is_ok_and(|encoded| self.writer.send_raw(&encoded.bytes).is_ok());
        self.gone = !sent;
    }

    pub(super) fn send_head(&mut self, load_id: WireLoadId, head: wire::ResponseHead) {
        self.send(wire::NetworkToClient::Head {
            load_id,
            head,
            body_pipe: None,
        });
    }

    pub(super) fn send_data(&mut self, load_id: WireLoadId, bytes: &[u8]) {
        for part in bytes.chunks(wire::MAX_INLINE_CHUNK_BYTES) {
            self.send(wire::NetworkToClient::Data {
                load_id,
                bytes: part.to_vec(),
            });
        }
    }

    pub(super) fn start(
        &mut self,
        load: u64,
        descriptor: RequestDescriptor,
    ) -> Result<LoadId, ClientError> {
        let id = self.network.start_into(descriptor, self.events.clone())?;
        self.routes.insert(id, load);
        Ok(id)
    }

    pub(super) fn forget(&mut self, id: LoadId) {
        self.routes.remove(&id);
    }

    // A command for a load the network has finished with is not an error.
    pub(super) fn cancel(&mut self, id: LoadId) {
        self.forget(id);
        let _ = self.network.cancel(id);
    }

    pub(super) fn credit(&self, id: LoadId, bytes: usize) {
        let _ = self.network.credit(id, bytes);
    }

    pub(super) fn pause(&self, id: LoadId) {
        let _ = self.network.pause(id);
    }

    pub(super) fn set_priority(&self, id: LoadId, priority: RequestPriority) {
        let _ = self.network.set_priority(id, priority);
    }

    /// Reads off a response nobody will see, so that its connection stays
    /// usable, and gives it up if it is large.
    pub(super) fn drain(&mut self, id: LoadId) {
        self.forget(id);
        self.draining.push_back((id, 0));
        if self.draining.len() > MAX_DRAINING
            && let Some((oldest, _)) = self.draining.pop_front()
        {
            let _ = self.network.cancel(oldest);
        }
    }

    fn on_drain(&mut self, id: LoadId, event: &LoadEvent) {
        let Some(at) = self.draining.iter().position(|(drained, _)| *drained == id) else {
            return;
        };
        match event {
            LoadEvent::Data { chunk, .. } => {
                self.draining[at].1 = self.draining[at].1.saturating_add(chunk.len());
                if self.draining[at].1 <= MAX_DRAIN_BYTES {
                    self.credit(id, chunk.len());
                    return;
                }
                let _ = self.network.cancel(id);
            }
            LoadEvent::End { .. } | LoadEvent::Failed { .. } => {}
            LoadEvent::Redirect { .. } | LoadEvent::Head { .. } => return,
        }
        self.draining.remove(at);
    }

    pub(super) fn is_media(&self, url: &str) -> bool {
        self.media.iter().any(|known| known == url)
    }

    pub(super) fn remember_media(&mut self, url: String) {
        if self.is_media(&url) {
            return;
        }
        self.media.push_back(url);
        if self.media.len() > MAX_MEDIA_URLS {
            self.media.pop_front();
        }
    }
}

/// One endpoint's loads and what turns them.
pub(super) struct Pump {
    shared: Shared,
    budget: Arc<RendererBudget>,
    /// Loads in flight, by the renderer's id.
    loads: HashMap<u64, Load>,
    /// Loads waiting their turn on the network, oldest first.
    queue: VecDeque<u64>,
    /// Loads whose request body is still arriving.
    bodies: Vec<u64>,
    body_poll: Duration,
}

impl Pump {
    pub(super) fn new(shared: Shared, budget: Arc<RendererBudget>) -> Self {
        Self {
            shared,
            budget,
            loads: HashMap::new(),
            queue: VecDeque::new(),
            bodies: Vec::new(),
            body_poll: BODY_POLL_MIN,
        }
    }

    /// Serves until the renderer lets go, breaks the protocol or stops reading,
    /// or the document is revoked; then gives up everything it had.
    pub(super) fn run(
        mut self,
        events: &Receiver<LoadEvent>,
        commands: &Receiver<Command>,
        socket: &UnixStream,
    ) {
        while !self.shared.gone {
            let event = match self.wait() {
                None => events.recv().ok(),
                Some(wait) => match events.recv_timeout(wait) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            // What the renderer said comes first, so that a load it has given
            // up is not sent any more of.
            if !self.obey(commands) {
                break;
            }
            if let Some(event) = event {
                self.on_event(event);
            }
            self.read_bodies();
            self.start_queued();
        }
        for (_, mut load) in self.loads.drain() {
            load.abandon(&mut self.shared);
        }
        // Ends the renderer's reader, and this endpoint's.
        let _ = socket.shutdown(Shutdown::Both);
    }

    /// How long the loop may sleep with nothing arriving.
    fn wait(&self) -> Option<Duration> {
        if !self.bodies.is_empty() {
            Some(self.body_poll)
        } else if self.queue.is_empty() {
            None
        } else {
            Some(QUEUE_POLL)
        }
    }

    /// Whether the endpoint goes on.
    fn obey(&mut self, commands: &Receiver<Command>) -> bool {
        loop {
            match commands.try_recv() {
                Ok((message, body)) => {
                    if !self.command(message, body) {
                        return false;
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn command(&mut self, message: wire::ClientToNetwork, body: Option<OwnedFd>) -> bool {
        match message {
            wire::ClientToNetwork::Start {
                load_id,
                request,
                initial_credit,
                ..
            } => {
                // An id in use would leave a load nobody can name.
                if self.loads.contains_key(&load_id.raw()) {
                    return false;
                }
                if let Err(stop) = self.admit(load_id, &request, body, initial_credit) {
                    self.shared.send(stop.message(load_id));
                }
            }
            wire::ClientToNetwork::Cancel { load_id } => self.remove(load_id.raw()),
            wire::ClientToNetwork::Credit { load_id, bytes } => {
                if let Some(load) = self.loads.get_mut(&load_id.raw()) {
                    load.credit(&self.shared, usize::try_from(bytes).unwrap_or(usize::MAX));
                }
            }
            wire::ClientToNetwork::Pause { load_id, paused } => {
                if let Some(load) = self.loads.get_mut(&load_id.raw()) {
                    load.pause(&self.shared, paused);
                }
            }
            wire::ClientToNetwork::SetPriority { load_id, priority } => {
                if let Some(load) = self.loads.get_mut(&load_id.raw()) {
                    load.set_priority(&self.shared, priority);
                }
            }
        }
        true
    }

    /// Takes a load on, if it is one a page may ask for and its renderer may
    /// still hold.
    fn admit(
        &mut self,
        load_id: WireLoadId,
        request: &wire::RequestDescriptor,
        body: Option<OwnedFd>,
        initial_credit: u64,
    ) -> Result<(), Stop> {
        let asked = Asked::vet(request)?;
        let over = || Stop::refused("too many loads at once");
        let live = self.take(Resource::Live, 1).ok_or_else(over)?;
        let body_bytes = self.take(Resource::BodyBytes, 0).ok_or_else(over)?;
        let pipe = match body {
            Some(body) => {
                let slot = self.take(Resource::Body, 1).ok_or_else(over)?;
                Some((nonblocking(body)?, slot))
            }
            None => None,
        };
        if pipe.is_some() {
            self.bodies.push(load_id.raw());
        } else {
            self.queue.push_back(load_id.raw());
        }
        let load = Load::new(load_id, asked, pipe, initial_credit, live, body_bytes);
        self.loads.insert(load_id.raw(), load);
        Ok(())
    }

    fn take(&self, resource: Resource, amount: usize) -> Option<Held> {
        self.budget.take(resource, amount)
    }

    fn remove(&mut self, id: u64) {
        if let Some(mut load) = self.loads.remove(&id) {
            load.abandon(&mut self.shared);
            self.queue.retain(|queued| *queued != id);
            self.bodies.retain(|reading| *reading != id);
        }
    }

    fn settle(&mut self, id: u64, outcome: Result<Flow, Stop>) {
        match outcome {
            Ok(Flow::Continue) => {}
            Ok(Flow::Done) => self.remove(id),
            Err(stop) => {
                if let Some(load) = self.loads.get(&id) {
                    self.shared.send(load.failure(stop));
                }
                self.remove(id);
            }
        }
    }

    fn on_event(&mut self, event: LoadEvent) {
        let id = match &event {
            LoadEvent::Redirect { id, .. }
            | LoadEvent::Head { id, .. }
            | LoadEvent::Data { id, .. }
            | LoadEvent::End { id }
            | LoadEvent::Failed { id, .. } => *id,
        };
        if id == WAKE {
            return;
        }
        let Some(&at) = self.shared.routes.get(&id) else {
            self.shared.on_drain(id, &event);
            return;
        };
        if let Some(load) = self.loads.get_mut(&at) {
            let step = load.on_event(&mut self.shared, event);
            self.settle(at, step);
        }
    }

    fn read_bodies(&mut self) {
        if self.bodies.is_empty() {
            return;
        }
        let mut came = false;
        for id in self.bodies.clone() {
            let Some(load) = self.loads.get_mut(&id) else {
                continue;
            };
            match load.read_body() {
                Ok(some) => {
                    came |= some;
                    if !load.is_reading_body() {
                        self.bodies.retain(|reading| *reading != id);
                        self.queue.push_back(id);
                    }
                }
                Err(stop) => self.settle(id, Err(stop)),
            }
        }
        self.body_poll = if came {
            BODY_POLL_MIN
        } else {
            (self.body_poll * 2).min(BODY_POLL_MAX)
        };
    }

    /// Puts waiting loads on the network while the renderer has room.
    fn start_queued(&mut self) {
        while let Some(&id) = self.queue.front() {
            if !self.loads.get(&id).is_some_and(Load::is_queued) {
                self.queue.pop_front();
                continue;
            }
            let Some(active) = self.take(Resource::Active, 1) else {
                return;
            };
            self.queue.pop_front();
            if let Some(load) = self.loads.get_mut(&id) {
                let step = load.begin(&mut self.shared, active);
                self.settle(id, step);
            }
        }
    }
}

/// The read end of a body pipe, made to give what it has and no more. The
/// standard library offers the call for sockets only; it is the same call on
/// any descriptor.
fn nonblocking(body: OwnedFd) -> Result<File, Stop> {
    let body = UnixStream::from(body);
    body.set_nonblocking(true)
        .map_err(|err| Stop::new(wire::LoadErrorCode::ProtocolError, err.to_string()))?;
    Ok(File::from(OwnedFd::from(body)))
}
