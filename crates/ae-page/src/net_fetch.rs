#![forbid(unsafe_code)]

//! Non-blocking [`FetchHost`] adapter backed by [`ae_net::service::NetworkService`].
//!
//! Spec: WHATWG Fetch §4 (fetching), §4.6 (keepalive), RFC 9110/9112/9113,
//! Aux Engine SPEC §6 (single-reactor partitioned networking).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use ae_net::client::{ClientError, RedirectMode, Timeouts};
use ae_net::headers::Headers;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{
    DEFAULT_INITIAL_CREDIT, LoadCommand, LoadEvent, LoadId, NetworkService, RequestDescriptor,
    RequestDestination, RequestMode, RequestPriority,
};
use ae_net::ua::UserAgent;
use ae_runtime::{
    FetchEvent, FetchHost, FetchId, HostFetchHead, HostFetchRequest, HostFetchResponse,
};
use ae_url::Origin;

/// Maximum poll slice while waiting for an asynchronous socket event so callers
/// never busy-spin and wake up promptly when the first response chunk arrives.
const WAIT_POLL_SLICE: Duration = Duration::from_millis(1);

struct ActiveLoad {
    load_id: LoadId,
    rx: Receiver<LoadEvent>,
}

/// Asynchronous [`FetchHost`] backed by one shared [`NetworkService`] reactor thread.
pub struct NetworkServiceFetchHost {
    service: Arc<NetworkService>,
    partition: NetworkPartitionKey,
    client_origin: Option<Origin>,
    next_id: u64,
    active: BTreeMap<FetchId, ActiveLoad>,
}

impl std::fmt::Debug for NetworkServiceFetchHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkServiceFetchHost")
            .field("active_loads", &self.active.len())
            .field("client_origin", &self.client_origin)
            .finish_non_exhaustive()
    }
}

impl NetworkServiceFetchHost {
    /// Creates an adapter backed by the platform-verified TLS configuration.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the platform trust store or reactor cannot initialize.
    pub fn with_platform_tls(
        user_agent: UserAgent,
        partition: NetworkPartitionKey,
        client_origin: Option<Origin>,
    ) -> Result<Self, ClientError> {
        let service = Arc::new(NetworkService::with_platform_tls(user_agent)?);
        Ok(Self::from_service(service, partition, client_origin))
    }

    /// Creates an adapter sharing an existing [`NetworkService`].
    #[must_use]
    pub fn from_service(
        service: Arc<NetworkService>,
        partition: NetworkPartitionKey,
        client_origin: Option<Origin>,
    ) -> Self {
        Self {
            service,
            partition,
            client_origin,
            next_id: 1,
            active: BTreeMap::new(),
        }
    }

    /// Updates the document origin used for cookie same-site selection.
    pub fn set_client_origin(&mut self, origin: Option<Origin>) {
        self.client_origin = origin;
    }

    /// Underlying [`NetworkService`] reactor handle.
    #[must_use]
    pub const fn service(&self) -> &Arc<NetworkService> {
        &self.service
    }

    fn build_descriptor(&self, request: &HostFetchRequest, keepalive: bool) -> RequestDescriptor {
        let mut headers = Headers::new();
        for (name, value) in &request.headers {
            let _ = headers.append_str(name, value);
        }
        let include_credentials = !matches!(request.credentials.as_str(), "omit");
        let urgency = if keepalive { 6 } else { 3 };
        RequestDescriptor {
            url: request.url.clone(),
            method: request.method.clone(),
            headers,
            body: request.body.clone(),
            partition: self.partition.clone(),
            include_credentials,
            same_origin_credentials: false,
            mode: RequestMode::NoCors,
            destination: RequestDestination::Fetch,
            address_space_limit: None,
            is_top_level_navigation: false,
            client_origin: self.client_origin.clone(),
            ancestor_frame_sites: Vec::new(),
            // Fetch handles redirect hops and CORS checks in `ae-js-vm` so
            // `manual`, `error`, and cross-origin redirects remain exact.
            redirect_mode: RedirectMode::Manual,
            priority: RequestPriority::new(urgency, true),
            initial_credit: DEFAULT_INITIAL_CREDIT,
            tls_config: None,
            max_redirects: 0,
            timeouts: Timeouts::default(),
        }
    }
}

impl FetchHost for NetworkServiceFetchHost {
    fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String> {
        let desc = self.build_descriptor(request, false);
        let (load_id, rx) = self.service.start(desc).map_err(|err| err.to_string())?;
        let mut url = request.url.clone();
        let mut status = 0u16;
        let mut status_text = String::new();
        let mut headers = Vec::new();
        let mut body = Vec::new();
        let mut saw_head = false;
        let mut response_type = None;
        while let Ok(event) = rx.recv() {
            match event {
                LoadEvent::Redirect { .. } => {}
                LoadEvent::Head { head, .. } => {
                    url = head.url;
                    status = head.status;
                    status_text = head.status_text;
                    headers = head
                        .headers
                        .iter()
                        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.as_str()?.to_owned())))
                        .collect();
                    response_type = head.response_type;
                    saw_head = true;
                }
                LoadEvent::Data { chunk, .. } => {
                    // Return consumed bytes as credit so bodies larger than
                    // the initial flow-control window keep streaming.
                    let consumed = chunk.len();
                    body.extend_from_slice(&chunk);
                    let _ = self.service.credit(load_id, consumed);
                }
                LoadEvent::End { .. } => {
                    if !saw_head {
                        return Err("network load ended before response headers".to_owned());
                    }
                    return Ok(HostFetchResponse {
                        url,
                        status,
                        status_text,
                        headers,
                        body,
                        redirected: false,
                        response_type,
                    });
                }
                LoadEvent::Failed { error, .. } => {
                    return Err(error.to_string());
                }
            }
        }
        Err("network reactor stopped before response completed".to_owned())
    }

    fn supports_async(&self) -> bool {
        true
    }

    fn start(&mut self, request: &HostFetchRequest) -> Result<FetchId, String> {
        self.start_with_keepalive(request, false)
    }

    fn start_with_keepalive(
        &mut self,
        request: &HostFetchRequest,
        keepalive: bool,
    ) -> Result<FetchId, String> {
        let desc = self.build_descriptor(request, keepalive);
        let (load_id, rx) = self.service.start(desc).map_err(|err| err.to_string())?;
        let id = FetchId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.active.insert(id, ActiveLoad { load_id, rx });
        Ok(id)
    }

    fn poll(&mut self) -> Vec<(FetchId, FetchEvent)> {
        let mut ready = Vec::new();
        let mut finished = Vec::new();
        for (&id, load) in &self.active {
            loop {
                match load.rx.try_recv() {
                    Ok(LoadEvent::Redirect { .. }) => {}
                    Ok(LoadEvent::Head { head, .. }) => {
                        let headers = head
                            .headers
                            .iter()
                            .filter_map(|(k, v)| {
                                Some((k.as_str().to_owned(), v.as_str()?.to_owned()))
                            })
                            .collect();
                        ready.push((
                            id,
                            FetchEvent::Head(HostFetchHead {
                                url: head.url,
                                status: head.status,
                                status_text: head.status_text,
                                headers,
                                redirected: false,
                                response_type: head.response_type,
                            }),
                        ));
                    }
                    // The consumer grants credit for what it consumes
                    // ([`FetchHost::credit`]), so no more than the window is
                    // ever on its way to it.
                    Ok(LoadEvent::Data { chunk, .. }) => {
                        ready.push((id, FetchEvent::Data(chunk)));
                    }
                    Ok(LoadEvent::End { .. }) => {
                        ready.push((id, FetchEvent::End));
                        finished.push(id);
                        break;
                    }
                    Ok(LoadEvent::Failed { error, .. }) => {
                        ready.push((id, FetchEvent::Failed(error.to_string())));
                        finished.push(id);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ready.push((
                            id,
                            FetchEvent::Failed("network reactor disconnected".to_owned()),
                        ));
                        finished.push(id);
                        break;
                    }
                }
            }
        }
        for id in finished {
            self.active.remove(&id);
        }
        ready
    }

    fn wait_for_events(&mut self, timeout: Duration) -> bool {
        if self.active.is_empty() {
            return false;
        }
        let slice = timeout.min(WAIT_POLL_SLICE);
        if !slice.is_zero() {
            std::thread::sleep(slice);
        }
        !self.active.is_empty()
    }

    fn cancel(&mut self, id: FetchId) {
        if let Some(load) = self.active.remove(&id) {
            let _ = self.service.send(LoadCommand::Cancel(load.load_id));
        }
    }

    fn credit(&mut self, id: FetchId, bytes: usize) {
        if bytes > 0
            && let Some(load) = self.active.get(&id)
        {
            let _ = self.service.credit(load.load_id, bytes);
        }
    }

    fn has_pending(&self) -> bool {
        !self.active.is_empty()
    }
}
