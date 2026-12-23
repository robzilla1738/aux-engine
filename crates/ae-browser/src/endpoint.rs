//! Loader endpoints: the network, as one renderer document may use it.
//!
//! The browser binds an endpoint to a document's origin and storage partition
//! before the renderer sees it. The renderer names a URL and nothing else about
//! itself, so a compromised one can only make requests this document could make,
//! and it is not handed another origin's documents (see [`withheld`]).
//!
//! Spec: `idl/loader.aeidl`; WHATWG Fetch §4.1 and §2.2.2.

use std::collections::HashMap;
use std::io::Read as _;
use std::net::Shutdown;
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
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{
    LoadError, LoadEvent, LoadId, NetworkService, RequestDescriptor, RequestPriority, ResponseHead,
};
use ae_url::{Origin, Url};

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
        socket: ours.try_clone()?,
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
                wire::ClientToNetwork::SetPriority { load_id, priority } => {
                    if let Some(id) = locked(&self.active).get(&load_id.raw()) {
                        let _ = self.network.set_priority(*id, network_priority(priority));
                    }
                }
            }
        }
        for (_, id) in locked(&self.active).drain() {
            let _ = self.network.cancel(id);
        }
        // Ends the renderer's reader too.
        let _ = self.socket.shutdown(Shutdown::Both);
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
        let origin = self.key.origin.clone();
        let network = Arc::clone(&self.network);
        let forwarder = std::thread::Builder::new()
            .name("ae-browser-load".to_owned())
            .spawn(move || {
                let reader = Reader {
                    load_id,
                    origin,
                    writer,
                    active,
                };
                if reader.forward(&events) {
                    let _ = network.cancel(id);
                }
            });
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
            std::fs::File::from(body)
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

/// Whether a response has to stay in the browser: a document or data file of
/// another origin that does not offer itself to this one. A page has no way to
/// read such a thing, so its process is not given the bytes.
///
/// Spec: WHATWG Fetch (opaque-response blocking) and the CORS check.
fn withheld(origin: &Origin, head: &ResponseHead) -> bool {
    let same_origin = Url::parse(&head.url).is_ok_and(|url| url.origin().is_same_origin(origin));
    let header = |wanted: &str| {
        head.headers
            .iter()
            .find(|(name, _)| name.as_str() == wanted)
            .and_then(|(_, value)| value.as_str())
    };
    let offered = header("access-control-allow-origin")
        .is_some_and(|allowed| allowed == "*" || allowed == origin.serialize());
    if same_origin || offered {
        return false;
    }
    let essence = header("content-type")
        .and_then(MimeType::parse)
        .map(|mime| mime.essence())
        .unwrap_or_default();
    !essence.starts_with("image/")
        && (matches!(
            essence.as_str(),
            "text/html" | "text/xml" | "application/xml" | "application/json" | "text/json"
        ) || essence.ends_with("+json")
            || essence.ends_with("+xml"))
}

/// One load on its way to the renderer.
struct Reader {
    load_id: WireLoadId,
    origin: Origin,
    writer: Arc<Mutex<KernelChannel>>,
    active: ActiveLoads,
}

impl Reader {
    /// Streams the load until it ends or the renderer is gone. Returns whether
    /// the network still has to be told to stop.
    fn forward(&self, events: &Receiver<LoadEvent>) -> bool {
        let load_id = self.load_id;
        let writer = self.writer.as_ref();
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
                LoadEvent::Head { head, .. } if withheld(&self.origin, &head) => {
                    locked(&self.active).remove(&load_id.raw());
                    let blocked = LoadError::Client(ClientError::RedirectBlocked);
                    let _ = send(writer, failure(load_id, &blocked));
                    return true;
                }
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
                    chunk
                        .chunks(wire::MAX_INLINE_CHUNK_BYTES)
                        .try_for_each(|part| {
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
                    locked(&self.active).remove(&load_id.raw());
                    let end = wire::NetworkToClient::End {
                        load_id,
                        total_bytes,
                    };
                    let _ = send(writer, end);
                    return false;
                }
                LoadEvent::Failed { error, .. } => {
                    locked(&self.active).remove(&load_id.raw());
                    let _ = send(writer, failure(load_id, &error));
                    return false;
                }
            };
            if sent.is_err() {
                // The reader side cancels what is left once it sees the hang-up.
                return false;
            }
        }
        false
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
                mime_type = MimeType::parse(&value)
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

#[cfg(test)]
mod tests {
    use ae_net::client::NegotiatedProtocol;
    use ae_net::headers::Headers;
    use ae_net::service::ResponseHead;
    use ae_url::Url;

    use super::withheld;

    fn head(url: &str, headers: &[(&str, &str)]) -> Result<ResponseHead, String> {
        let mut map = Headers::new();
        for (name, value) in headers {
            map.append_str(name, value).map_err(|err| err.to_string())?;
        }
        Ok(ResponseHead {
            status: 200,
            status_text: "OK".to_owned(),
            headers: map,
            url: url.to_owned(),
            protocol: NegotiatedProtocol::Http11,
            from_cache: false,
        })
    }

    #[test]
    fn another_origins_data_stays_in_the_browser() -> Result<(), String> {
        let own = Url::parse("https://a.test/").map_err(|err| err.to_string())?;
        let own = own.origin();
        let json = ("content-type", "application/json");
        assert!(withheld(&own, &head("https://b.test/x", &[json])?));
        assert!(!withheld(&own, &head("https://a.test/x", &[json])?));
        for allowed in ["*", "https://a.test"] {
            let grant = ("access-control-allow-origin", allowed);
            assert!(!withheld(&own, &head("https://b.test/x", &[json, grant])?));
        }
        for usable in ["image/png", "image/svg+xml", "text/css", "text/javascript"] {
            let response = head("https://b.test/x", &[("content-type", usable)])?;
            assert!(!withheld(&own, &response), "{usable}");
        }
        Ok(())
    }
}
