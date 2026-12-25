//! Client of the loader endpoint the browser hands a document.
//!
//! The renderer has no socket of its own. Every request leaves through an
//! endpoint that the browser already bound to this document's origin and
//! storage partition, so nothing here names either.
//!
//! Spec: `idl/loader.aeidl`; WHATWG Fetch §4 (fetching), split across processes.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use ae_fetch::ResponseType;
use ae_ipc::{IpcError, RendererChannel};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_ipc_schema::generated::wire::RawHandle;
use ae_net::client::{ClientError, NegotiatedProtocol, RedirectMode, TimeoutStage};
use ae_net::headers::Headers;
use ae_net::service::{
    LoadError, LoadEvent, LoadId, LoadTransport, RequestDescriptor, RequestDestination,
    RequestMode, ResponseHead,
};

/// Token of the one descriptor a `Start` message can carry.
const BODY_HANDLE: RawHandle = 1;

/// Loads in flight on one endpoint.
#[derive(Debug, Default)]
struct Loads {
    active: HashMap<u64, Sender<LoadEvent>>,
    /// The user pressed Stop on the task that is running.
    stopped: bool,
    /// The endpoint is gone.
    closed: bool,
}

/// One document's connection to the browser's network service.
#[derive(Debug)]
pub(crate) struct LoaderClient {
    channel: Mutex<RendererChannel>,
    loads: Mutex<Loads>,
    next: AtomicU64,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn transport_error(error: impl std::fmt::Display) -> ClientError {
    ClientError::Transport(error.to_string())
}

impl LoaderClient {
    /// Adopts the endpoint descriptor and starts reading its events.
    ///
    /// # Errors
    /// Returns [`IpcError`] when the socket or the reader thread cannot be set up.
    pub(crate) fn connect(endpoint: OwnedFd) -> Result<Arc<Self>, IpcError> {
        let socket = UnixStream::from(endpoint);
        let reader = RendererChannel::from_stream(socket.try_clone()?);
        let client = Arc::new(Self {
            channel: Mutex::new(RendererChannel::from_stream(socket)),
            loads: Mutex::new(Loads::default()),
            next: AtomicU64::new(1),
        });
        let weak = Arc::downgrade(&client);
        std::thread::Builder::new()
            .name("ae-renderer-loader".to_owned())
            .spawn(move || read_events(reader, &weak))?;
        Ok(client)
    }

    /// Fails every load of the running task and refuses new ones until
    /// [`Self::resume`], so a script that waits for the network can stop.
    pub(crate) fn stop(&self) {
        let abandoned = {
            let mut loads = locked(&self.loads);
            loads.stopped = true;
            std::mem::take(&mut loads.active)
        };
        for (id, events) in abandoned {
            let _ = events.send(LoadEvent::Failed {
                id: LoadId::from_raw(id),
                error: LoadError::Cancelled,
            });
            let _ = self.cancel(LoadId::from_raw(id));
        }
    }

    /// Accepts loads again once the stopped task has settled.
    pub(crate) fn resume(&self) {
        locked(&self.loads).stopped = false;
    }

    fn send(
        &self,
        message: wire::ClientToNetwork,
        fd: Option<&OwnedFd>,
    ) -> Result<(), ClientError> {
        let encoded = wire::encode_client_to_network(message).map_err(transport_error)?;
        let mut channel = locked(&self.channel);
        match fd {
            Some(fd) => channel.send_raw_with_fd(&encoded.bytes, fd.as_raw_fd()),
            None => channel.send_raw(&encoded.bytes),
        }
        .map_err(transport_error)
    }

    fn deliver(&self, message: wire::NetworkToClient) {
        let (id, event) = event_from_wire(message);
        let finished = matches!(event, LoadEvent::End { .. } | LoadEvent::Failed { .. });
        let received = match &event {
            LoadEvent::Data { chunk, .. } => chunk.len(),
            _ => 0,
        };
        {
            let mut loads = locked(&self.loads);
            let Some(events) = loads.active.get(&id.raw()) else {
                return;
            };
            let _ = events.send(event);
            if finished {
                loads.active.remove(&id.raw());
            }
        }
        // The chunk is in this process now; let the browser send the next one.
        if received > 0
            && let Some(load_id) = WireLoadId::new(id.raw())
        {
            let _ = self.send(
                wire::ClientToNetwork::Credit {
                    load_id,
                    bytes: received as u64,
                },
                None,
            );
        }
    }

    fn close(&self) {
        let abandoned = {
            let mut loads = locked(&self.loads);
            loads.closed = true;
            std::mem::take(&mut loads.active)
        };
        for (id, events) in abandoned {
            let _ = events.send(LoadEvent::Failed {
                id: LoadId::from_raw(id),
                error: LoadError::Client(endpoint_closed()),
            });
        }
    }
}

impl Drop for LoaderClient {
    /// Says goodbye with an empty frame. The browser then closes the endpoint,
    /// which cancels what it still loads and ends the reader thread: the
    /// sandbox does not let this process shut the socket down itself.
    fn drop(&mut self) {
        let _ = locked(&self.channel).send_raw(&[]);
    }
}

impl LoadTransport for LoaderClient {
    fn start(&self, desc: RequestDescriptor) -> Result<(LoadId, Receiver<LoadEvent>), ClientError> {
        let raw = self.next.fetch_add(1, Ordering::Relaxed);
        let load_id = WireLoadId::new(raw).ok_or_else(endpoint_closed)?;
        let request = request_to_wire(&desc)?;
        let (events, receiver) = channel();
        {
            let mut loads = locked(&self.loads);
            if loads.closed {
                return Err(endpoint_closed());
            }
            if loads.stopped {
                return Err(ClientError::Transport("load cancelled".to_owned()));
            }
            loads.active.insert(raw, events);
        }
        let started = self.send_start(load_id, request, desc.initial_credit, &desc.body);
        if let Err(error) = started {
            locked(&self.loads).active.remove(&raw);
            return Err(error);
        }
        Ok((LoadId::from_raw(raw), receiver))
    }

    fn cancel(&self, id: LoadId) -> Result<(), ClientError> {
        locked(&self.loads).active.remove(&id.raw());
        let load_id = WireLoadId::new(id.raw()).ok_or_else(endpoint_closed)?;
        self.send(wire::ClientToNetwork::Cancel { load_id }, None)
    }

    /// Credit was returned when the chunk arrived, because it is held here.
    fn credit(&self, _id: LoadId, _bytes: usize) -> Result<(), ClientError> {
        Ok(())
    }
}

impl LoaderClient {
    fn send_start(
        &self,
        load_id: WireLoadId,
        request: wire::RequestDescriptor,
        initial_credit: usize,
        body: &[u8],
    ) -> Result<(), ClientError> {
        let initial_credit = initial_credit as u64;
        if body.is_empty() {
            return self.send(
                wire::ClientToNetwork::Start {
                    load_id,
                    request,
                    request_body: None,
                    initial_credit,
                },
                None,
            );
        }
        // A pipe: the sandbox lets this process make no socket.
        let (theirs, mut pipe) = std::io::pipe().map_err(transport_error)?;
        self.send(
            wire::ClientToNetwork::Start {
                load_id,
                request,
                request_body: wire::BodyPipeHandle::new(BODY_HANDLE),
                initial_credit,
            },
            Some(&OwnedFd::from(theirs)),
        )?;
        pipe.write_all(body).map_err(transport_error)
    }
}

fn read_events(mut channel: RendererChannel, client: &Weak<LoaderClient>) {
    while let Ok(payload) = channel.recv_raw() {
        let Ok(message) = wire::decode_network_to_client(&payload, &[]) else {
            break;
        };
        let Some(client) = client.upgrade() else {
            return;
        };
        client.deliver(message);
    }
    if let Some(client) = client.upgrade() {
        client.close();
    }
}

fn endpoint_closed() -> ClientError {
    ClientError::Transport("the browser closed this document's loader".to_owned())
}

fn request_to_wire(desc: &RequestDescriptor) -> Result<wire::RequestDescriptor, ClientError> {
    let method = match desc.method.as_str() {
        "GET" => wire::HttpMethod::Get,
        "HEAD" => wire::HttpMethod::Head,
        "POST" => wire::HttpMethod::Post,
        "PUT" => wire::HttpMethod::Put,
        "DELETE" => wire::HttpMethod::Delete,
        "OPTIONS" => wire::HttpMethod::Options,
        "PATCH" => wire::HttpMethod::Patch,
        other => {
            let forbidden = other.eq_ignore_ascii_case("CONNECT")
                || other.eq_ignore_ascii_case("TRACE")
                || other.eq_ignore_ascii_case("TRACK");
            if !ae_fetch::is_valid_header_name(other) || forbidden {
                return Err(ClientError::Transport(format!(
                    "invalid HTTP request method '{other}'"
                )));
            }
            wire::HttpMethod::Custom(other.to_owned())
        }
    };
    let headers = desc
        .headers
        .iter()
        .map(|(name, value)| wire::Header {
            name: name.as_str().to_owned(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect();
    Ok(wire::RequestDescriptor {
        url: desc.url.clone(),
        method,
        headers,
        destination: destination_to_wire(desc),
        mode: match desc.mode {
            RequestMode::Cors => wire::RequestMode::Cors,
            RequestMode::NoCors => wire::RequestMode::NoCors,
            RequestMode::SameOrigin => wire::RequestMode::SameOrigin,
            RequestMode::Navigate => wire::RequestMode::Navigate,
        },
        credentials: match (desc.include_credentials, desc.same_origin_credentials) {
            (false, _) => wire::CredentialsMode::Omit,
            (true, true) => wire::CredentialsMode::SameOrigin,
            (true, false) => wire::CredentialsMode::Include,
        },
        redirect: match desc.redirect_mode {
            RedirectMode::Follow => wire::RedirectMode::Follow,
            RedirectMode::Error => wire::RedirectMode::Error,
            RedirectMode::Manual => wire::RedirectMode::Manual,
        },
        referrer: String::new(),
        referrer_policy: wire::ReferrerPolicy::Default,
        integrity: String::new(),
        cache: wire::CacheMode::Default,
        priority: wire::RequestPriority::Medium,
        keepalive: false,
        policy_container: None,
    })
}

fn destination_to_wire(desc: &RequestDescriptor) -> wire::RequestDestination {
    match desc.destination {
        RequestDestination::Element if desc.is_top_level_navigation => {
            wire::RequestDestination::Document
        }
        RequestDestination::Element => wire::RequestDestination::Empty,
        RequestDestination::Script => wire::RequestDestination::Script,
        RequestDestination::Style => wire::RequestDestination::Style,
        RequestDestination::Image => wire::RequestDestination::Image,
        RequestDestination::Font => wire::RequestDestination::Font,
        RequestDestination::Frame => wire::RequestDestination::Iframe,
        RequestDestination::Object => wire::RequestDestination::Object,
        RequestDestination::Fetch => wire::RequestDestination::Fetch,
    }
}

fn event_from_wire(message: wire::NetworkToClient) -> (LoadId, LoadEvent) {
    match message {
        wire::NetworkToClient::Redirect {
            load_id,
            status,
            location,
            ..
        } => {
            let id = LoadId::from_raw(load_id.raw());
            let event = LoadEvent::Redirect {
                id,
                status,
                next_url: location.clone(),
                location,
            };
            (id, event)
        }
        wire::NetworkToClient::Head { load_id, head, .. } => {
            let id = LoadId::from_raw(load_id.raw());
            let mut headers = Headers::new();
            for header in &head.headers {
                // The browser took these from a parsed response, so a rejected
                // one is an encoding this process cannot use anyway.
                let _ = headers.append_str(&header.name, &header.value);
            }
            let event = LoadEvent::Head {
                id,
                head: ResponseHead {
                    url: head.final_url,
                    status: head.status,
                    status_text: head.status_text,
                    headers,
                    protocol: NegotiatedProtocol::Http11,
                    from_cache: head.from_cache,
                    address_space: None,
                    response_type: match head.response_type {
                        wire::ResponseType::Basic => Some(ResponseType::Basic),
                        wire::ResponseType::Cors => Some(ResponseType::Cors),
                        wire::ResponseType::Opaque => Some(ResponseType::Opaque),
                        wire::ResponseType::OpaqueRedirect => Some(ResponseType::OpaqueRedirect),
                        wire::ResponseType::Default | wire::ResponseType::Error => None,
                    },
                },
            };
            (id, event)
        }
        wire::NetworkToClient::Data { load_id, bytes } => {
            let id = LoadId::from_raw(load_id.raw());
            (id, LoadEvent::Data { id, chunk: bytes })
        }
        wire::NetworkToClient::End { load_id, .. } => {
            let id = LoadId::from_raw(load_id.raw());
            (id, LoadEvent::End { id })
        }
        wire::NetworkToClient::Failed {
            load_id,
            code,
            detail,
        } => {
            let id = LoadId::from_raw(load_id.raw());
            let error = match code {
                wire::LoadErrorCode::Cancelled => LoadError::Cancelled,
                wire::LoadErrorCode::InvalidUrl => {
                    LoadError::Client(ClientError::InvalidUrl(detail))
                }
                wire::LoadErrorCode::Timeout => {
                    LoadError::Client(ClientError::Timeout(TimeoutStage::Total))
                }
                wire::LoadErrorCode::RedirectLimit => LoadError::Client(ClientError::RedirectLimit),
                _ => LoadError::Client(ClientError::Transport(detail)),
            };
            (id, LoadEvent::Failed { id, error })
        }
    }
}
