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
//! An endpoint is one event loop and a thread reading for it, however many loads
//! it has. What it holds counts against the renderer process it serves, and it
//! lasts no longer than the document or the renderer does.
//!
//! Spec: `idl/loader.aeidl`; WHATWG Fetch §4.

mod budget;
mod drive;
mod load;
mod pump;
mod reply;
#[cfg(test)]
mod tests;

use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender, SyncSender};

use ae_ipc::{IpcError, KernelChannel};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::wire::RawHandle;
use ae_net::address::AddressSpace;
use ae_net::document_policy::DocumentPolicy;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{LoadEvent, NetworkService, RequestPriority};

pub(crate) use budget::RendererBudget;
use pump::{Command, Pump, Shared, WAKE};

/// Token the renderer uses for the one descriptor a `Start` can carry.
const BODY_HANDLE: RawHandle = 1;
/// Messages of a renderer read ahead of the loop that acts on them.
const COMMANDS_AHEAD: usize = 1024;

/// The browser's hold on an endpoint. Dropping it ends the endpoint: its loads
/// are cancelled and the renderer's end is closed.
#[derive(Debug)]
pub(crate) struct Revoker(Arc<UnixStream>);

impl Drop for Revoker {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// Opens an endpoint bound to `key` and serves it until the renderer lets go or
/// the [`Revoker`] is dropped. What it holds counts against `renderer`, which
/// the endpoints of one renderer process share. `document` says where on the
/// network the document came from and the policy its redirects have to meet.
///
/// Returns the renderer's end.
///
/// # Errors
/// Returns [`IpcError`] when the socket pair or a thread cannot be created.
pub(crate) fn open(
    network: Arc<NetworkService>,
    key: NetworkPartitionKey,
    document: (AddressSpace, Option<Arc<DocumentPolicy>>),
    renderer: &Arc<RendererBudget>,
) -> Result<(OwnedFd, Revoker), IpcError> {
    let (ours, theirs) = UnixStream::pair()?;
    // Everything here shares it: a document costs the browser one descriptor.
    let ours = Arc::new(ours);
    let revoker = Revoker(Arc::clone(&ours));
    let writer = KernelChannel::from_shared(Arc::clone(&ours));
    let reader = KernelChannel::from_shared_keeping_fds(Arc::clone(&ours));
    let (events, arriving) = mpsc::channel();
    let (commands, said) = mpsc::sync_channel(COMMANDS_AHEAD);
    let shared = Shared::new(network, key, document, writer, events.clone());
    let pump = Pump::new(shared, Arc::clone(renderer));
    std::thread::Builder::new()
        .name("ae-browser-loader".to_owned())
        .spawn(move || pump.run(&arriving, &said, &ours))?;
    std::thread::Builder::new()
        .name("ae-browser-loader-read".to_owned())
        .spawn(move || listen(reader, commands, &events))?;
    Ok((OwnedFd::from(theirs), revoker))
}

/// Hands the renderer's messages to the loop, and wakes it for each.
fn listen(mut reader: KernelChannel, commands: SyncSender<Command>, events: &Sender<LoadEvent>) {
    let wake = || events.send(LoadEvent::End { id: WAKE }).is_ok();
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
        // A request that names a body has to bring it.
        let body = match &message {
            wire::ClientToNetwork::Start {
                request_body: Some(_),
                ..
            } => match reader.take_fd() {
                Some(body) => Some(body),
                None => break,
            },
            _ => None,
        };
        if commands.send((message, body)).is_err() || !wake() {
            break;
        }
    }
    drop(commands);
    wake();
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
