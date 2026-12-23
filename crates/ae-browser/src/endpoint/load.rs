//! One load: the request a renderer asked for, vetted and then driven through
//! the Fetch protocol hop by hop.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;

use ae_fetch::{
    FetchHopState, HeadDecision, HeaderList, HopPlan, HostFetchHead, HostFetchRequest,
    evaluate_fetch_head, is_cors_safelisted_method, is_cors_safelisted_request_header,
    is_forbidden_request_header, is_no_cors_safelisted_request_header, is_valid_header_name,
    prepare_fetch_hop, verify_cors_preflight, verify_cors_response,
};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_net::address::AddressSpace;
use ae_net::client::{ClientError, RedirectMode};
use ae_net::headers::Headers;
use ae_net::security::is_potentially_trustworthy_host;
use ae_net::service::{LoadError, LoadEvent, LoadId, RequestDescriptor, ResponseHead};
use ae_url::Url;

use super::{Context, Control, locked, network_priority};

/// Response bytes of a redirect or preflight read before giving its connection
/// up instead.
const MAX_DRAIN_BYTES: usize = 64 * 1024;

/// Why a load ends without a response.
pub(super) struct Stop {
    code: wire::LoadErrorCode,
    detail: String,
}

impl Stop {
    pub(super) fn new(code: wire::LoadErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    /// A request this document may not make.
    pub(super) fn refused(detail: impl Into<String>) -> Self {
        Self::new(wire::LoadErrorCode::BlockedByPolicy, detail)
    }

    fn cors(detail: impl Into<String>) -> Self {
        Self::new(wire::LoadErrorCode::BlockedByCors, detail)
    }

    /// Whether opaque-response blocking ended the load.
    pub(super) fn is_blocked_response(&self) -> bool {
        self.code == wire::LoadErrorCode::BlockedByOrb
    }

    pub(super) fn network(error: &LoadError) -> Self {
        use wire::LoadErrorCode as Code;
        let code = match error {
            LoadError::Cancelled => Code::Cancelled,
            LoadError::Client(error) => match error {
                ClientError::InvalidUrl(_) | ClientError::UnsupportedScheme(_) => Code::InvalidUrl,
                ClientError::BlockedByReputation
                | ClientError::RedirectBlocked
                | ClientError::AddressSpaceBlocked(_) => Code::BlockedByPolicy,
                ClientError::RedirectLimit => Code::RedirectLimit,
                ClientError::Timeout(_) => Code::Timeout,
                ClientError::Tls(_) => Code::TlsError,
                ClientError::Transport(_) => Code::ConnectError,
                ClientError::Http1(_) | ClientError::Http2(_) | ClientError::ContentDecoding(_) => {
                    Code::ProtocolError
                }
            },
        };
        Self::new(code, error.to_string())
    }

    pub(super) fn message(&self, load_id: WireLoadId) -> wire::NetworkToClient {
        wire::NetworkToClient::Failed {
            load_id,
            code: self.code,
            detail: self.detail.chars().take(256).collect(),
        }
    }
}

/// What a renderer asked for, once it is known to be something a page may ask.
pub(super) struct Asked {
    request: AskedRequest,
    body: Vec<u8>,
    priority: wire::RequestPriority,
    initial_credit: usize,
    /// A script's `fetch()` or XHR, not an element or the document loader.
    from_script: bool,
}

/// The parts of a wire request the protocol reads.
struct AskedRequest {
    url: String,
    method: &'static str,
    mode: &'static str,
    credentials: &'static str,
    redirect: &'static str,
    headers: HeaderList,
}

impl Asked {
    /// Reads a wire request. The headers a page may not set are refused here,
    /// whatever the renderer's own guard did.
    pub(super) fn vet(
        request: &wire::RequestDescriptor,
        initial_credit: u64,
    ) -> Result<Self, Stop> {
        let url = Url::parse(&request.url)
            .map_err(|err| Stop::new(wire::LoadErrorCode::InvalidUrl, err.to_string()))?;
        let mut headers = HeaderList::new();
        for header in &request.headers {
            let name = header.name.to_ascii_lowercase();
            if !is_valid_header_name(&name)
                || header.value.contains(['\r', '\n', '\0'])
                || is_forbidden_request_header(&name, &header.value)
            {
                return Err(Stop::refused(format!(
                    "'{name}' is not a request header a page may set"
                )));
            }
            headers.push((name, header.value.clone()));
        }
        Ok(Self {
            request: AskedRequest {
                url: url.serialize(true),
                method: method_name(request.method),
                mode: match request.mode {
                    wire::RequestMode::Cors => "cors",
                    wire::RequestMode::NoCors => "no-cors",
                    wire::RequestMode::SameOrigin => "same-origin",
                    wire::RequestMode::Navigate => "navigate",
                },
                credentials: match request.credentials {
                    wire::CredentialsMode::Omit => "omit",
                    wire::CredentialsMode::SameOrigin => "same-origin",
                    wire::CredentialsMode::Include => "include",
                },
                redirect: match request.redirect {
                    wire::RedirectMode::Follow => "follow",
                    wire::RedirectMode::Error => "error",
                    wire::RedirectMode::Manual => "manual",
                },
                headers,
            },
            body: Vec::new(),
            priority: request.priority,
            initial_credit: usize::try_from(initial_credit).unwrap_or(usize::MAX),
            from_script: request.destination == wire::RequestDestination::Fetch,
        })
    }

    pub(super) fn with_body(
        mut self,
        body: std::io::Result<Option<Vec<u8>>>,
    ) -> Result<Self, Stop> {
        self.body = body
            .map_err(|err| Stop::new(wire::LoadErrorCode::ProtocolError, err.to_string()))?
            .unwrap_or_default();
        Ok(self)
    }
}

/// The network load a hop is at.
pub(super) struct Running {
    pub(super) id: LoadId,
    pub(super) events: Receiver<LoadEvent>,
}

/// One load on its way to the renderer.
pub(super) struct Load {
    pub(super) context: Arc<Context>,
    pub(super) control: Arc<Control>,
    pub(super) id: WireLoadId,
}

impl Load {
    pub(super) fn run(self, asked: Asked) {
        if let Err(stop) = self.follow(asked) {
            let _ = self.context.send(stop.message(self.id));
        }
        locked(&self.context.active).remove(&self.id.raw());
    }

    /// Runs the hops until there is a response to hand over.
    fn follow(&self, asked: Asked) -> Result<(), Stop> {
        let Asked {
            request: first,
            body,
            priority,
            initial_credit,
            from_script,
        } = asked;
        let origin = self.context.key.origin.clone();
        let mut hop = FetchHopState {
            url: first.url,
            method: first.method.to_owned(),
            mode: first.mode.to_owned(),
            credentials: first.credentials.to_owned(),
            redirect: first.redirect.to_owned(),
            headers: first.headers,
            body,
            reject_url_credentials: true,
            doc_origin_serialized: origin.serialize(),
            doc_origin: Some(origin),
            redirects: 0,
            crossed_origin: false,
            wire_credentials: "omit",
            keepalive: false,
        };
        // Spec: RFC 6265bis §5.2.1: a chain that left the site stays cross-site.
        let mut same_site_so_far = true;
        let mut redirect = None;
        loop {
            let (ready, request) = self.plan(hop)?;
            permit(&ready, &request)?;
            if let Some((status, location)) = redirect.take() {
                self.report_redirect(status, location)?;
            }
            let mut descriptor = self.descriptor(&request, same_site_so_far)?;
            descriptor.priority = network_priority(priority);
            descriptor.initial_credit = initial_credit.max(ae_net::orb::SNIFF_BYTES);
            let (running, head) = self.exchange(&ready, descriptor)?;
            match evaluate_fetch_head(&ready, &request, &fetch_head(&head)) {
                HeadDecision::Redirect { next_hop } => {
                    self.drain(&running);
                    same_site_so_far &= Url::parse(&ready.url)
                        .ok()
                        .and_then(|url| url.as_site_key())
                        .is_some_and(|site| site == self.context.key.top_level_site);
                    redirect = Some((head.status, next_hop.url.clone()));
                    hop = next_hop;
                }
                HeadDecision::OpaqueRedirect { url } => {
                    self.drain(&running);
                    return self.deliver_opaque_redirect(url);
                }
                HeadDecision::Opaque => {
                    return self.deliver_opaque(&running, &head, from_script);
                }
                HeadDecision::Response {
                    resp_type, headers, ..
                } => return self.deliver(&running, head, resp_type, headers),
                HeadDecision::Error(message) => return Err(Stop::cors(message)),
            }
        }
    }

    /// Plans a hop, running its preflight if it needs one.
    fn plan(&self, hop: FetchHopState) -> Result<(FetchHopState, HostFetchRequest), Stop> {
        match prepare_fetch_hop(hop) {
            HopPlan::Send { hop, host_req } => Ok((hop, host_req)),
            HopPlan::Preflight {
                hop,
                pre_req,
                host_req,
                unsafe_headers,
            } => {
                self.preflight(&hop, &pre_req, &unsafe_headers)?;
                Ok((hop, host_req))
            }
            HopPlan::Error(message) => Err(Stop::cors(message)),
        }
    }

    /// Spec: WHATWG Fetch §4.9 (CORS-preflight fetch).
    fn preflight(
        &self,
        hop: &FetchHopState,
        request: &HostFetchRequest,
        unsafe_headers: &[String],
    ) -> Result<(), Stop> {
        let (running, head) = self.exchange(hop, self.descriptor(request, false)?)?;
        self.drain(&running);
        let head = fetch_head(&head);
        let allowed = verify_cors_preflight(
            head.status,
            head.redirected,
            &head.headers,
            &hop.doc_origin_serialized,
            hop.with_cors_credentials(),
            &hop.method,
            unsafe_headers,
        );
        allowed
            .then_some(())
            .ok_or_else(|| Stop::cors("CORS preflight rejected by server"))
    }

    /// The network's description of one request, made as this document: its
    /// partition, its cookies, and no more of them than the mode allows.
    fn descriptor(
        &self,
        request: &HostFetchRequest,
        same_site_so_far: bool,
    ) -> Result<RequestDescriptor, Stop> {
        let key = &self.context.key;
        let mut descriptor = RequestDescriptor::get(&request.url, key.clone());
        descriptor.client_origin = same_site_so_far.then(|| key.origin.clone());
        descriptor.method.clone_from(&request.method);
        let mut headers = Headers::new();
        for (name, value) in &request.headers {
            headers
                .append_str(name, value)
                .map_err(|err| Stop::refused(err.to_string()))?;
        }
        descriptor.headers = headers;
        descriptor.body.clone_from(&request.body);
        descriptor.include_credentials = request.credentials != "omit";
        descriptor.redirect_mode = RedirectMode::Manual;
        descriptor.address_space_limit = Some(self.context.space);
        Ok(descriptor)
    }

    /// Sends a request and waits for its head. A target on a less public
    /// network than the document's is asked for its leave first.
    fn exchange(
        &self,
        hop: &FetchHopState,
        mut descriptor: RequestDescriptor,
    ) -> Result<(Running, ResponseHead), Stop> {
        match self.send_request(descriptor.clone()) {
            Err(LoadError::Client(ClientError::AddressSpaceBlocked(target))) => {
                self.ask_private_network(hop, &descriptor, target)?;
                descriptor.address_space_limit = Some(target);
                self.send_request(descriptor)
            }
            other => other,
        }
        .map_err(|error| Stop::network(&error))
    }

    /// Starts a network load, unless the renderer has given this one up, and
    /// waits for the head of its response.
    fn send_request(
        &self,
        descriptor: RequestDescriptor,
    ) -> Result<(Running, ResponseHead), LoadError> {
        let running = {
            let mut current = locked(&self.control.current);
            if self.control.cancelled.load(Ordering::Acquire) {
                return Err(LoadError::Cancelled);
            }
            let (id, events) = self
                .context
                .network
                .start(descriptor)
                .map_err(LoadError::Client)?;
            *current = Some(id);
            Running { id, events }
        };
        let head = await_head(&running)?;
        Ok((running, head))
    }

    /// The preflight a server on a more private network answers to let a page
    /// from a less private one reach it. Only a secure document may ask.
    ///
    /// Spec: WICG Private Network Access §3.1 (private network access
    /// preflight).
    fn ask_private_network(
        &self,
        hop: &FetchHopState,
        request: &RequestDescriptor,
        target: AddressSpace,
    ) -> Result<(), Stop> {
        let origin = &self.context.key.origin;
        let secure = Url::parse(&origin.serialize()).is_ok_and(|url| {
            is_potentially_trustworthy_host(url.scheme() == "https", &url.hostname())
        });
        if !secure {
            return Err(Stop::refused(
                "an insecure page may not reach a more private network",
            ));
        }
        let mut preflight = RequestDescriptor::get(&request.url, self.context.key.clone());
        "OPTIONS".clone_into(&mut preflight.method);
        for (name, value) in [
            ("origin", hop.doc_origin_serialized.as_str()),
            ("access-control-request-method", request.method.as_str()),
            ("access-control-request-private-network", "true"),
        ] {
            preflight
                .headers
                .append_str(name, value)
                .map_err(|err| Stop::refused(err.to_string()))?;
        }
        preflight.include_credentials = false;
        preflight.redirect_mode = RedirectMode::Manual;
        preflight.address_space_limit = Some(target);
        let (running, head) = self
            .send_request(preflight)
            .map_err(|error| Stop::network(&error))?;
        self.drain(&running);
        let head = fetch_head(&head);
        let granted = (200..300).contains(&head.status)
            && verify_cors_response(
                &head.headers,
                &hop.doc_origin_serialized,
                hop.with_cors_credentials(),
            )
            && head.headers.iter().any(|(name, value)| {
                name == "access-control-allow-private-network" && value.trim() == "true"
            });
        granted
            .then_some(())
            .ok_or_else(|| Stop::refused("the server does not allow private network access"))
    }

    /// Reads off a response nobody will see, so that its connection stays
    /// usable, and gives it up if it is large.
    fn drain(&self, running: &Running) {
        let mut drained = 0_usize;
        while let Ok(event) = running.events.recv() {
            match event {
                LoadEvent::Data { chunk, .. } => {
                    drained = drained.saturating_add(chunk.len());
                    if drained > MAX_DRAIN_BYTES {
                        let _ = self.context.network.cancel(running.id);
                        break;
                    }
                    let _ = self.context.network.credit(running.id, chunk.len());
                }
                LoadEvent::End { .. } | LoadEvent::Failed { .. } => break,
                LoadEvent::Redirect { .. } | LoadEvent::Head { .. } => {}
            }
        }
    }

    fn report_redirect(&self, status: u16, location: String) -> Result<(), Stop> {
        self.context
            .send(wire::NetworkToClient::Redirect {
                load_id: self.id,
                status,
                location,
                headers: Vec::new(),
            })
            .map_err(|err| Stop::new(wire::LoadErrorCode::Cancelled, err.to_string()))
    }
}

fn await_head(running: &Running) -> Result<ResponseHead, LoadError> {
    loop {
        match running.events.recv() {
            Ok(LoadEvent::Head { head, .. }) => return Ok(head),
            Ok(LoadEvent::Failed { error, .. }) => return Err(error),
            Ok(LoadEvent::Redirect { .. } | LoadEvent::Data { .. }) => {}
            Ok(LoadEvent::End { .. }) | Err(_) => {
                return Err(LoadError::Client(ClientError::Transport(
                    "the response ended without headers".to_owned(),
                )));
            }
        }
    }
}

/// What a mode forbids beyond the CORS protocol: a request that needs no leave
/// from another origin may only be one an element could make, and a document is
/// loaded here only within the requester's origin.
///
/// Spec: WHATWG Fetch §2.2.5 (`no-cors` method and header guards).
fn permit(hop: &FetchHopState, request: &HostFetchRequest) -> Result<(), Stop> {
    if hop.is_same_origin() {
        return Ok(());
    }
    match hop.mode.as_str() {
        "navigate" => Err(Stop::refused(
            "a document of another origin is not loaded for this one",
        )),
        "no-cors"
            if !is_cors_safelisted_method(&request.method)
                || !request.headers.iter().all(|(name, value)| {
                    name == "origin"
                        || is_no_cors_safelisted_request_header(name, value)
                        || (name == "range" && is_cors_safelisted_request_header(name, value))
                }) =>
        {
            Err(Stop::cors(
                "a no-cors request to another origin takes no such method or header",
            ))
        }
        _ => Ok(()),
    }
}

/// The head as the protocol reads it, header bytes and all.
fn fetch_head(head: &ResponseHead) -> HostFetchHead {
    HostFetchHead {
        url: head.url.clone(),
        status: head.status,
        status_text: head.status_text.clone(),
        headers: head
            .headers
            .iter()
            .map(|(name, value)| {
                let value = value.as_bytes().iter().copied().map(char::from).collect();
                (name.as_str().to_owned(), value)
            })
            .collect(),
        redirected: false,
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
