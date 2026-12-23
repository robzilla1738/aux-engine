//! Loader endpoints: the network, as one renderer document may use it.
//!
//! The browser binds an endpoint to a document's origin and storage partition
//! before the renderer sees it. The renderer names a URL and nothing else about
//! itself, so a compromised one can only make requests this document could make.
//!
//! Spec: `idl/loader.aeidl`; WHATWG Fetch §4.1 and §2.2.2.

use std::collections::HashMap;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ae_ipc::{IpcError, KernelChannel};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_ipc_schema::generated::wire::RawHandle;
use ae_net::client::{ClientError, RedirectMode};
use ae_net::headers::{Headers, script_header_allowed};
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{
    LoadError, LoadEvent, LoadId, NetworkService, RequestDescriptor, ResponseHead,
};
use ae_url::Url;

/// Token the renderer uses for the one descriptor a `Start` can carry.
const BODY_HANDLE: RawHandle = 1;
/// Largest request body an endpoint buffers.
const MAX_REQUEST_BODY_BYTES: u64 = 256 * 1024 * 1024;
/// Loads one document may have in flight.
const MAX_ACTIVE_LOADS: usize = 1024;

/// Opens an endpoint bound to `key` and serves it until the renderer lets go.
///
/// Returns the renderer's end.
///
/// # Errors
/// Returns [`IpcError`] when the socket pair or the thread cannot be created.
pub(crate) fn open(
    network: Arc<NetworkService>,
    key: NetworkPartitionKey,
) -> Result<OwnedFd, IpcError> {
    let (ours, theirs) = UnixStream::pair()?;
    let endpoint = Endpoint {
        network,
        key,
        writer: Arc::new(Mutex::new(KernelChannel::from_stream(ours.try_clone()?))),
        active: Arc::new(Mutex::new(HashMap::new())),
    };
    let reader = KernelChannel::from_stream(ours);
    std::thread::Builder::new()
        .name("ae-browser-loader".to_owned())
        .spawn(move || endpoint.serve(reader))?;
    Ok(OwnedFd::from(theirs))
}

/// Renderer load id to the network's own.
type ActiveLoads = Arc<Mutex<HashMap<u64, LoadId>>>;

struct Endpoint {
    network: Arc<NetworkService>,
    key: NetworkPartitionKey,
    writer: Arc<Mutex<KernelChannel>>,
    active: ActiveLoads,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Endpoint {
    fn serve(&self, mut reader: KernelChannel) {
        while let Ok(payload) = reader.recv_raw() {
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
                    let body = request_body.and_then(|_| reader.take_fd());
                    self.start(load_id, &request, body, initial_credit);
                }
                wire::ClientToNetwork::Cancel { load_id } => {
                    if let Some(id) = locked(&self.active).remove(&load_id.raw()) {
                        let _ = self.network.cancel(id);
                    }
                }
                wire::ClientToNetwork::Credit { load_id, bytes } => {
                    if let Some(id) = locked(&self.active).get(&load_id.raw()) {
                        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
                        let _ = self.network.credit(*id, bytes);
                    }
                }
                wire::ClientToNetwork::Pause { load_id, paused } => {
                    if let Some(id) = locked(&self.active).get(&load_id.raw()) {
                        let _ = if paused {
                            self.network.pause(*id)
                        } else {
                            self.network.credit(*id, 1)
                        };
                    }
                }
                // Every load of a document has the network's default priority.
                wire::ClientToNetwork::SetPriority { .. } => {}
            }
        }
        for (_, id) in locked(&self.active).drain() {
            let _ = self.network.cancel(id);
        }
    }

    fn start(
        &self,
        load_id: WireLoadId,
        request: &wire::RequestDescriptor,
        body: Option<OwnedFd>,
        initial_credit: u64,
    ) {
        let started = self
            .describe(request, body, initial_credit)
            .and_then(|desc| {
                if locked(&self.active).len() >= MAX_ACTIVE_LOADS {
                    return Err(ClientError::Transport("too many loads at once".to_owned()));
                }
                self.network.start(desc)
            });
        let (id, events) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = send(&self.writer, failure(load_id, &LoadError::Client(error)));
                return;
            }
        };
        locked(&self.active).insert(load_id.raw(), id);
        let writer = Arc::clone(&self.writer);
        let active = Arc::clone(&self.active);
        let forwarder = std::thread::Builder::new()
            .name("ae-browser-load".to_owned())
            .spawn(move || forward(load_id, &events, &writer, &active));
        if forwarder.is_err() {
            locked(&self.active).remove(&load_id.raw());
            let _ = self.network.cancel(id);
            let _ = send(&self.writer, failure(load_id, &LoadError::Cancelled));
        }
    }

    /// Turns what the renderer asked for into what the network runs.
    fn describe(
        &self,
        request: &wire::RequestDescriptor,
        body: Option<OwnedFd>,
        initial_credit: u64,
    ) -> Result<RequestDescriptor, ClientError> {
        let url =
            Url::parse(&request.url).map_err(|err| ClientError::InvalidUrl(err.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ClientError::UnsupportedScheme(url.scheme().to_owned()));
        }
        let mut desc = RequestDescriptor::get(&url.serialize(true), self.key.clone());
        desc.client_origin = Some(self.key.origin.clone());
        method_name(request.method).clone_into(&mut desc.method);
        desc.headers = self.headers(&request.headers)?;
        desc.include_credentials = request.credentials != wire::CredentialsMode::Omit;
        desc.redirect_mode = match request.redirect {
            wire::RedirectMode::Follow => RedirectMode::Follow,
            wire::RedirectMode::Error => RedirectMode::Error,
            wire::RedirectMode::Manual => RedirectMode::Manual,
        };
        desc.initial_credit = usize::try_from(initial_credit).unwrap_or(usize::MAX);
        if let Some(body) = body {
            UnixStream::from(body)
                .take(MAX_REQUEST_BODY_BYTES)
                .read_to_end(&mut desc.body)
                .map_err(|err| ClientError::Transport(err.to_string()))?;
        }
        Ok(desc)
    }

    /// Request headers a document may choose, with the origin it really has.
    fn headers(&self, requested: &[wire::Header]) -> Result<Headers, ClientError> {
        let mut headers = Headers::new();
        for header in requested {
            let name = header.name.to_ascii_lowercase();
            if !script_header_allowed(&name, &header.value) {
                continue;
            }
            let value = if name == "origin" {
                self.key.origin.to_string()
            } else {
                header.value.clone()
            };
            headers
                .append_str(&name, &value)
                .map_err(|err| ClientError::Transport(err.to_string()))?;
        }
        Ok(headers)
    }
}

const fn method_name(method: wire::HttpMethod) -> &'static str {
    match method {
        wire::HttpMethod::Get => "GET",
        wire::HttpMethod::Head => "HEAD",
        wire::HttpMethod::Post => "POST",
        wire::HttpMethod::Put => "PUT",
        wire::HttpMethod::Delete => "DELETE",
        wire::HttpMethod::Options => "OPTIONS",
        wire::HttpMethod::Patch => "PATCH",
    }
}

fn send(writer: &Mutex<KernelChannel>, message: wire::NetworkToClient) -> Result<(), IpcError> {
    let encoded = wire::encode_network_to_client(message)
        .map_err(|_| IpcError::Wire(ae_ipc_schema::WireError::BlobTooLong))?;
    locked(writer).send_raw(&encoded.bytes)
}

/// Streams one load to the renderer until it ends or the renderer is gone.
fn forward(
    load_id: WireLoadId,
    events: &Receiver<LoadEvent>,
    writer: &Mutex<KernelChannel>,
    active: &ActiveLoads,
) {
    let mut total_bytes = 0_u64;
    while let Ok(event) = events.recv() {
        let sent = match event {
            LoadEvent::Redirect {
                status, next_url, ..
            } => send(
                writer,
                wire::NetworkToClient::Redirect {
                    load_id,
                    status,
                    location: next_url,
                    headers: Vec::new(),
                },
            ),
            LoadEvent::Head { head, .. } => send(
                writer,
                wire::NetworkToClient::Head {
                    load_id,
                    head: head_to_wire(head),
                    body_pipe: None,
                },
            ),
            LoadEvent::Data { chunk, .. } => {
                total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                chunk.chunks(wire::MAX_INLINE_CHUNK_BYTES).try_for_each(|part| {
                    send(
                        writer,
                        wire::NetworkToClient::Data {
                            load_id,
                            bytes: part.to_vec(),
                        },
                    )
                })
            }
            LoadEvent::End { .. } => {
                locked(active).remove(&load_id.raw());
                let _ = send(
                    writer,
                    wire::NetworkToClient::End {
                        load_id,
                        total_bytes,
                    },
                );
                return;
            }
            LoadEvent::Failed { error, .. } => {
                locked(active).remove(&load_id.raw());
                let _ = send(writer, failure(load_id, &error));
                return;
            }
        };
        if sent.is_err() {
            // The reader side cancels what is left once it sees the hang-up.
            return;
        }
    }
}

fn head_to_wire(head: ResponseHead) -> wire::ResponseHead {
    let mut mime_type = String::new();
    let mut content_length = None;
    let mut headers = Vec::new();
    for (name, value) in head.headers.iter() {
        // A cookie belongs to the jar in this process, never to a script.
        // Spec: WHATWG Fetch §2.2.2 (forbidden response-header name).
        if matches!(name.as_str(), "set-cookie" | "set-cookie2") {
            continue;
        }
        let value: String = value.as_bytes().iter().copied().map(char::from).collect();
        match name.as_str() {
            "content-type" => {
                mime_type = ae_net::mime::MimeType::parse(&value)
                    .map(|mime| mime.essence())
                    .unwrap_or_default();
            }
            "content-length" => content_length = value.trim().parse().ok(),
            _ => {}
        }
        if headers.len() < wire::MAX_HEADERS && value.len() <= wire::MAX_HEADER_VALUE_BYTES {
            headers.push(wire::Header {
                name: name.as_str().to_owned(),
                value,
            });
        }
    }
    wire::ResponseHead {
        status: head.status,
        status_text: head.status_text.chars().take(64).collect(),
        response_type: wire::ResponseType::Default,
        headers,
        final_url: head.url,
        mime_type,
        content_length,
        from_cache: head.from_cache,
        cors_exposed: false,
    }
}

fn failure(load_id: WireLoadId, error: &LoadError) -> wire::NetworkToClient {
    let code = match error {
        LoadError::Cancelled => wire::LoadErrorCode::Cancelled,
        LoadError::Client(error) => match error {
            ClientError::InvalidUrl(_) | ClientError::UnsupportedScheme(_) => {
                wire::LoadErrorCode::InvalidUrl
            }
            ClientError::BlockedByReputation | ClientError::RedirectBlocked => {
                wire::LoadErrorCode::BlockedByPolicy
            }
            ClientError::RedirectLimit => wire::LoadErrorCode::RedirectLimit,
            ClientError::Timeout(_) => wire::LoadErrorCode::Timeout,
            ClientError::Tls(_) => wire::LoadErrorCode::TlsError,
            ClientError::Transport(_) => wire::LoadErrorCode::ConnectError,
            ClientError::Http1(_) | ClientError::Http2(_) | ClientError::ContentDecoding(_) => {
                wire::LoadErrorCode::ProtocolError
            }
        },
    };
    wire::NetworkToClient::Failed {
        load_id,
        code,
        detail: error.to_string().chars().take(256).collect(),
    }
}
