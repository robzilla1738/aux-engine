//! Loader endpoints: the network, as one renderer document may use it.
//!
//! The browser binds an endpoint to the origin and partition of a document it
//! fetched itself, before the renderer sees it. A renderer names a URL, a mode
//! and headers, and nothing about who is asking. The endpoint treats all of it
//! as a request from that document: it runs the CORS protocol, blocks opaque
//! responses a page has no use for, attaches cookies and keeps a public page off
//! the local network. What a response may not give the document does not leave
//! this process.
//!
//! Spec: `idl/loader.aeidl`; WHATWG Fetch §4.

mod load;
mod reply;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ae_ipc::{IpcError, KernelChannel};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_ipc_schema::generated::wire::RawHandle;
use ae_net::address::AddressSpace;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{LoadId, NetworkService, RequestPriority};

use load::{Asked, Load, Stop};

/// Token the renderer uses for the one descriptor a `Start` can carry.
const BODY_HANDLE: RawHandle = 1;
/// Largest request body an endpoint buffers.
const MAX_REQUEST_BODY_BYTES: u64 = 256 * 1024 * 1024;
/// Loads one document may have in flight.
const MAX_ACTIVE_LOADS: usize = 1024;
/// Stack of the thread that drives one load; deciding whether an opaque
/// response is a script parses it.
const LOAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Opens an endpoint bound to `key` and serves it until the renderer lets go.
///
/// Returns the renderer's end.
///
/// # Errors
/// Returns [`IpcError`] when the socket pair or the thread cannot be created.
pub(crate) fn open(
    network: Arc<NetworkService>,
    key: NetworkPartitionKey,
    space: AddressSpace,
) -> Result<OwnedFd, IpcError> {
    let (ours, theirs) = UnixStream::pair()?;
    let endpoint = Endpoint {
        context: Arc::new(Context {
            network,
            key,
            space,
            writer: Mutex::new(KernelChannel::from_stream(ours.try_clone()?)),
            active: Mutex::new(HashMap::new()),
            media: Mutex::new(HashSet::new()),
        }),
        socket: ours.try_clone()?,
    };
    let reader = KernelChannel::from_stream(ours);
    std::thread::Builder::new()
        .name("ae-browser-loader".to_owned())
        .spawn(move || endpoint.serve(reader))?;
    Ok(OwnedFd::from(theirs))
}

/// What the loads of one endpoint share.
struct Context {
    network: Arc<NetworkService>,
    /// The document's origin, sites and storage partition.
    key: NetworkPartitionKey,
    /// Where on the network the document came from.
    space: AddressSpace,
    writer: Mutex<KernelChannel>,
    /// Loads in flight, by the renderer's id.
    active: Mutex<HashMap<u64, Arc<Control>>>,
    /// URLs handed over as audio or video, whose later ranges may follow.
    media: Mutex<HashSet<String>>,
}

impl Context {
    fn send(&self, message: wire::NetworkToClient) -> Result<(), IpcError> {
        let encoded = wire::encode_network_to_client(message)
            .map_err(|_| IpcError::Wire(ae_ipc_schema::WireError::BlobTooLong))?;
        locked(&self.writer).send_raw(&encoded.bytes)
    }
}

/// The renderer's handle on one load: the network load it is at now.
#[derive(Default)]
struct Control {
    current: Mutex<Option<LoadId>>,
    cancelled: AtomicBool,
}

impl Control {
    fn cancel(&self, network: &NetworkService) {
        let mut current = locked(&self.current);
        self.cancelled.store(true, Ordering::Release);
        if let Some(id) = current.take() {
            let _ = network.cancel(id);
        }
    }
}

struct Endpoint {
    context: Arc<Context>,
    socket: UnixStream,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Endpoint {
    fn serve(&self, mut reader: KernelChannel) {
        while let Ok(payload) = reader.recv_raw() {
            // An empty frame is the renderer's goodbye.
            if payload.is_empty() {
                break;
            }
            // Handles are out of band: a message that names one brought it.
            let message = wire::decode_client_to_network(&payload, &[])
                .or_else(|_| wire::decode_client_to_network(&payload, &[BODY_HANDLE]));
            let Ok(message) = message else {
                // A renderer that breaks the protocol loses the network.
                break;
            };
            match message {
                wire::ClientToNetwork::Start {
                    load_id,
                    request,
                    request_body,
                    initial_credit,
                } => {
                    // A request that names a body has to bring it.
                    let body = match request_body.map(|_| reader.take_fd()) {
                        Some(None) => break,
                        body => body.flatten(),
                    };
                    self.start(load_id, &request, body, initial_credit);
                }
                wire::ClientToNetwork::Cancel { load_id } => {
                    if let Some(control) = locked(&self.context.active).remove(&load_id.raw()) {
                        control.cancel(&self.context.network);
                    }
                }
                wire::ClientToNetwork::Credit { load_id, bytes } => {
                    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
                    self.on_load(load_id, |network, id| {
                        let _ = network.credit(id, bytes);
                    });
                }
                wire::ClientToNetwork::Pause { load_id, paused } => {
                    self.on_load(load_id, |network, id| {
                        let _ = if paused {
                            network.pause(id)
                        } else {
                            network.credit(id, 1)
                        };
                    });
                }
                wire::ClientToNetwork::SetPriority { load_id, priority } => {
                    self.on_load(load_id, |network, id| {
                        let _ = network.set_priority(id, network_priority(priority));
                    });
                }
            }
        }
        for (_, control) in locked(&self.context.active).drain() {
            control.cancel(&self.context.network);
        }
        // Ends the renderer's reader too.
        let _ = self.socket.shutdown(Shutdown::Both);
    }

    /// Applies `command` to the network load behind the renderer's `load_id`.
    fn on_load(&self, load_id: WireLoadId, command: impl FnOnce(&NetworkService, LoadId)) {
        let control = locked(&self.context.active).get(&load_id.raw()).cloned();
        if let Some(id) = control.and_then(|control| *locked(&control.current)) {
            command(&self.context.network, id);
        }
    }

    fn start(
        &self,
        load_id: WireLoadId,
        request: &wire::RequestDescriptor,
        body: Option<OwnedFd>,
        initial_credit: u64,
    ) {
        let context = Arc::clone(&self.context);
        // The body is read whatever becomes of the request: the renderer is
        // writing it, and would not get to hear a refusal otherwise.
        let body = body.map(read_body).transpose();
        let asked = Asked::vet(request, initial_credit)
            .and_then(|asked| asked.with_body(body))
            .and_then(|asked| {
                if locked(&context.active).len() >= MAX_ACTIVE_LOADS {
                    return Err(Stop::refused("too many loads at once"));
                }
                Ok(asked)
            });
        let asked = match asked {
            Ok(asked) => asked,
            Err(stop) => {
                let _ = context.send(stop.message(load_id));
                return;
            }
        };
        let control = Arc::new(Control::default());
        locked(&context.active).insert(load_id.raw(), Arc::clone(&control));
        let load = Load {
            context: Arc::clone(&context),
            control,
            id: load_id,
        };
        let driver = std::thread::Builder::new()
            .name("ae-browser-load".to_owned())
            .stack_size(LOAD_STACK_BYTES)
            .spawn(move || {
                ae_base::stack::declare_thread(LOAD_STACK_BYTES);
                load.run(asked);
            });
        if driver.is_err() {
            locked(&context.active).remove(&load_id.raw());
            let _ = context.send(Stop::refused("no thread for the load").message(load_id));
        }
    }
}

/// Spec: RFC 9218 §4.1 (urgency, 0 highest).
const fn network_priority(priority: wire::RequestPriority) -> RequestPriority {
    let urgency = match priority {
        wire::RequestPriority::Highest => 0,
        wire::RequestPriority::High => 1,
        wire::RequestPriority::Medium => 3,
        wire::RequestPriority::Low => 5,
        wire::RequestPriority::Lowest => 7,
    };
    RequestPriority::new(urgency, false)
}

/// The body a `Start` brought, up to the size an endpoint buffers.
fn read_body(body: OwnedFd) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::from(body)
        .take(MAX_REQUEST_BODY_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}
