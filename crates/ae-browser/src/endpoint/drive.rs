//! One load, driven through the Fetch protocol by what arrives for it: the
//! request body from its pipe, then the events of the network loads it makes.
//! Nothing here waits; each call does what it can and returns.

use std::fs::File;
use std::io::{ErrorKind, Read as _};

use ae_fetch::{
    FetchHopState, HeadDecision, HopPlan, HostFetchRequest, evaluate_fetch_head, prepare_fetch_hop,
    verify_cors_preflight, verify_cors_response,
};
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId as WireLoadId;
use ae_net::address::AddressSpace;
use ae_net::client::{ClientError, RedirectMode};
use ae_net::headers::Headers;
use ae_net::orb::{HeadVerdict, OpaqueResponse, SNIFF_BYTES, StartVerdict};
use ae_net::security::is_potentially_trustworthy_host;
use ae_net::service::{
    LoadError, LoadEvent, LoadId, RequestDescriptor, RequestDestination, ResponseHead,
};
use ae_url::Url;

use super::budget::Held;
use super::load::{Asked, Stop, fetch_head, permit};
use super::pump::Shared;
use super::{network_priority, reply};

/// The least and the most the network may send of a response ahead of the
/// renderer, whatever the renderer says it takes.
const MIN_WINDOW_BYTES: usize = 64 * 1024;
const MAX_WINDOW_BYTES: usize = 1024 * 1024;
/// Request body bytes read from one pipe before the other loads get a turn.
const BODY_TURN_BYTES: usize = 1024 * 1024;

/// Whether a load has more to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flow {
    Continue,
    Done,
}

type Step = Result<Flow, Stop>;

/// What a head that is awaited will be read as.
enum Waiting {
    Preflight {
        request: HostFetchRequest,
        unsafe_headers: Vec<String>,
    },
    Response {
        request: HostFetchRequest,
    },
}

/// A request whose head is awaited.
struct Sent {
    hop: FetchHopState,
    /// The request as the network was told it, without its body, to say again
    /// should its target need leave first.
    descriptor: RequestDescriptor,
    waiting: Waiting,
}

/// An opaque response held until its first bytes say what it is.
struct Sniffing {
    response: OpaqueResponse,
    head: ResponseHead,
    start: Vec<u8>,
}

enum Stage {
    /// The request body is still arriving.
    Body {
        asked: Box<Asked>,
        pipe: File,
        _slot: Held,
    },
    /// Waiting for its turn on the network.
    Queued(Box<Asked>),
    Head(Box<Sent>),
    /// Asking a more private network's leave before sending `sent`.
    Leave {
        sent: Box<Sent>,
        target: AddressSpace,
    },
    Sniff(Box<Sniffing>),
    Stream {
        total: u64,
    },
    /// Between stages.
    Idle,
}

/// One load on its way to the renderer.
pub(super) struct Load {
    id: WireLoadId,
    stage: Stage,
    /// The network load it is at now.
    network: Option<LoadId>,
    priority: wire::RequestPriority,
    /// Response bytes the network may be ahead of the renderer by.
    window: usize,
    /// Bytes handed to the renderer and not yet given back as credit.
    owed: usize,
    /// Credit granted to end a pause, to be kept back from the next given back.
    advance: usize,
    paused: bool,
    destination: RequestDestination,
    /// The last URL of the chain the renderer knows: what it asked for, or a
    /// redirect it was told of.
    told: String,
    /// A `no-cors` chain has left the origin: nothing further along it is the
    /// document's to see.
    hidden: bool,
    /// Spec: RFC 6265bis §5.2.1: a chain that left the site stays cross-site.
    same_site_so_far: bool,
    /// A redirect the renderer has yet to be told of.
    redirect: Option<(u16, String)>,
    _live: Held,
    active: Option<Held>,
    body_bytes: Held,
}

impl Load {
    /// A load for `asked`, its body still to be read from `pipe` if it has one.
    pub(super) fn new(
        id: WireLoadId,
        asked: Asked,
        pipe: Option<(File, Held)>,
        initial_credit: u64,
        live: Held,
        body_bytes: Held,
    ) -> Self {
        let window = usize::try_from(initial_credit)
            .unwrap_or(usize::MAX)
            .clamp(MIN_WINDOW_BYTES, MAX_WINDOW_BYTES);
        Self {
            id,
            priority: asked.priority,
            destination: asked.destination,
            told: asked.url().to_owned(),
            hidden: false,
            stage: match pipe {
                Some((pipe, slot)) => Stage::Body {
                    asked: Box::new(asked),
                    pipe,
                    _slot: slot,
                },
                None => Stage::Queued(Box::new(asked)),
            },
            network: None,
            window,
            owed: 0,
            advance: 0,
            paused: false,
            same_site_so_far: true,
            redirect: None,
            _live: live,
            active: None,
            body_bytes,
        }
    }

    /// What the renderer is told when `stop` ends this load.
    pub(super) fn failure(&self, stop: Stop) -> wire::NetworkToClient {
        let stop = if self.hidden { stop.withheld() } else { stop };
        stop.message(self.id)
    }

    pub(super) fn is_reading_body(&self) -> bool {
        matches!(self.stage, Stage::Body { .. })
    }

    pub(super) fn is_queued(&self) -> bool {
        matches!(self.stage, Stage::Queued(_))
    }

    /// Takes what the pipe holds now; returns whether anything came. The load
    /// is queued once the pipe ends.
    pub(super) fn read_body(&mut self) -> Result<bool, Stop> {
        let Stage::Body { asked, pipe, .. } = &mut self.stage else {
            return Ok(false);
        };
        let mut chunk = [0_u8; 16 * 1024];
        let mut taken = 0;
        while taken < BODY_TURN_BYTES {
            match pipe.read(&mut chunk) {
                Ok(0) => {
                    if let Stage::Body { asked, .. } =
                        std::mem::replace(&mut self.stage, Stage::Idle)
                    {
                        self.stage = Stage::Queued(asked);
                    }
                    return Ok(true);
                }
                Ok(count) => {
                    if !self.body_bytes.grow(count) {
                        return Err(Stop::refused("too much request body at once"));
                    }
                    asked.body.extend_from_slice(&chunk[..count]);
                    taken += count;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) => {
                    return Err(Stop::new(
                        wire::LoadErrorCode::ProtocolError,
                        err.to_string(),
                    ));
                }
            }
        }
        Ok(taken > 0)
    }

    /// Puts a queued load on the network.
    pub(super) fn begin(&mut self, shared: &mut Shared, active: Held) -> Step {
        let Stage::Queued(asked) = std::mem::replace(&mut self.stage, Stage::Idle) else {
            return Ok(Flow::Continue);
        };
        self.active = Some(active);
        let origin = shared.key.origin.clone();
        self.advance_to(shared, asked.into_hop(origin))
    }

    /// Plans a hop and sends its preflight or itself.
    fn advance_to(&mut self, shared: &mut Shared, hop: FetchHopState) -> Step {
        match prepare_fetch_hop(hop) {
            HopPlan::Send { hop, host_req } => self.send_actual(shared, hop, host_req),
            HopPlan::Preflight {
                hop,
                pre_req,
                host_req,
                unsafe_headers,
            } => {
                let descriptor = describe(shared, &pre_req, false)?;
                let waiting = Waiting::Preflight {
                    request: host_req,
                    unsafe_headers,
                };
                self.send(shared, hop, descriptor, waiting)
            }
            HopPlan::Error(message) => Err(Stop::cors(message)),
        }
    }

    fn send_actual(
        &mut self,
        shared: &mut Shared,
        hop: FetchHopState,
        request: HostFetchRequest,
    ) -> Step {
        permit(&hop, &request)?;
        if let Some((status, location)) = self.redirect.take() {
            shared.send(wire::NetworkToClient::Redirect {
                load_id: self.id,
                status,
                location,
                headers: Vec::new(),
            });
        }
        let mut descriptor = describe(shared, &request, self.same_site_so_far)?;
        descriptor.priority = network_priority(self.priority);
        descriptor.initial_credit = self.window;
        self.send(shared, hop, descriptor, Waiting::Response { request })
    }

    /// Starts a network load and awaits its head.
    fn send(
        &mut self,
        shared: &mut Shared,
        hop: FetchHopState,
        mut descriptor: RequestDescriptor,
        waiting: Waiting,
    ) -> Step {
        self.start(shared, descriptor.clone())?;
        descriptor.body = Vec::new();
        self.stage = Stage::Head(Box::new(Sent {
            hop,
            descriptor,
            waiting,
        }));
        Ok(Flow::Continue)
    }

    fn start(&mut self, shared: &mut Shared, descriptor: RequestDescriptor) -> Result<(), Stop> {
        let id = shared
            .start(self.id.raw(), descriptor)
            .map_err(|err| Stop::network(&LoadError::Client(err)))?;
        self.network = Some(id);
        Ok(())
    }

    /// Takes an event of the network load this one is at.
    pub(super) fn on_event(&mut self, shared: &mut Shared, event: LoadEvent) -> Step {
        match event {
            LoadEvent::Head { head, .. } => self.on_head(shared, head),
            LoadEvent::Data { chunk, .. } => self.on_data(shared, &chunk),
            LoadEvent::End { .. } => {
                self.finished(shared);
                self.on_end(shared)
            }
            LoadEvent::Failed { error, .. } => {
                self.finished(shared);
                self.on_failure(shared, error)
            }
            LoadEvent::Redirect { .. } => Ok(Flow::Continue),
        }
    }

    /// Forgets the network load, which is over.
    fn finished(&mut self, shared: &mut Shared) {
        if let Some(id) = self.network.take() {
            shared.forget(id);
        }
    }

    fn on_head(&mut self, shared: &mut Shared, head: ResponseHead) -> Step {
        match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Head(sent) => {
                let Sent { hop, waiting, .. } = *sent;
                match waiting {
                    Waiting::Preflight {
                        request,
                        unsafe_headers,
                    } => {
                        self.drain(shared);
                        check_preflight(&hop, &head, &unsafe_headers)?;
                        self.send_actual(shared, hop, request)
                    }
                    Waiting::Response { request } => self.respond(shared, &hop, &request, head),
                }
            }
            Stage::Leave { mut sent, target } => {
                self.drain(shared);
                check_leave(&sent.hop, &head)?;
                sent.descriptor.address_space_limit = Some(target);
                let (Waiting::Response { request } | Waiting::Preflight { request, .. }) =
                    &sent.waiting;
                sent.descriptor.body.clone_from(&request.body);
                let Sent {
                    hop,
                    descriptor,
                    waiting,
                } = *sent;
                self.send(shared, hop, descriptor, waiting)
            }
            stage => {
                self.stage = stage;
                Ok(Flow::Continue)
            }
        }
    }

    /// Acts on the head of the response to a hop.
    fn respond(
        &mut self,
        shared: &mut Shared,
        hop: &FetchHopState,
        request: &HostFetchRequest,
        head: ResponseHead,
    ) -> Step {
        match evaluate_fetch_head(hop, request, &fetch_head(&head)) {
            HeadDecision::Redirect { next_hop } => {
                self.drain(shared);
                self.same_site_so_far &= Url::parse(&hop.url)
                    .ok()
                    .and_then(|url| url.as_site_key())
                    .is_some_and(|site| site == shared.key.top_level_site);
                self.follow(shared, head.status, &next_hop)?;
                self.advance_to(shared, next_hop)
            }
            HeadDecision::OpaqueRedirect { url } => {
                shared.send_head(self.id, reply::opaque_redirect(url));
                Ok(self.send_end(shared, 0))
            }
            HeadDecision::Opaque => self.judge(shared, head),
            HeadDecision::Response {
                resp_type, headers, ..
            } => {
                shared.send_head(self.id, reply::readable(head, resp_type, headers));
                self.stage = Stage::Stream { total: 0 };
                Ok(Flow::Continue)
            }
            HeadDecision::Error(message) => Err(Stop::cors(message)),
        }
    }

    /// Takes a redirect on, if the document's policy lets it go there, and
    /// decides whether the renderer may be told of it.
    fn follow(&mut self, shared: &Shared, status: u16, next: &FetchHopState) -> Result<(), Stop> {
        if let Some(policy) = &shared.policy
            && !policy.allows_resource(self.destination, &next.url)
        {
            return Err(Stop::refused(
                "the document's Content Security Policy does not allow the redirect",
            ));
        }
        let leaves = Url::parse(&next.url)
            .map_or(true, |url| next.doc_origin.as_ref() != Some(&url.origin()));
        self.hidden |= next.mode == "no-cors" && leaves;
        if !self.hidden {
            self.told.clone_from(&next.url);
            self.redirect = Some((status, next.url.clone()));
        }
        Ok(())
    }

    /// Hands over an opaque response only if opaque-response blocking lets it
    /// through, holding its first bytes if they have to say.
    fn judge(&mut self, shared: &mut Shared, head: ResponseHead) -> Step {
        let response = OpaqueResponse::new(head.status, &head.headers);
        match response.on_head() {
            HeadVerdict::Allow => {
                shared.send_head(self.id, reply::opaque(&head, self.told.clone()));
                self.stage = Stage::Stream { total: 0 };
                Ok(Flow::Continue)
            }
            HeadVerdict::Block => self.block(shared),
            HeadVerdict::Sniff => {
                self.stage = Stage::Sniff(Box::new(Sniffing {
                    response,
                    head,
                    start: Vec::new(),
                }));
                Ok(Flow::Continue)
            }
        }
    }

    /// A blocked response fails an element's load; a script's `fetch()`, which
    /// could read nothing either way, gets an empty one instead, so that a
    /// beacon to a server that answers with data still counts as sent.
    fn block(&mut self, shared: &mut Shared) -> Step {
        if self.destination != RequestDestination::Fetch {
            return Err(Stop::new(
                wire::LoadErrorCode::BlockedByOrb,
                "blocked by opaque-response blocking",
            ));
        }
        shared.send_head(self.id, reply::empty_opaque(self.told.clone()));
        Ok(self.send_end(shared, 0))
    }

    /// Decides about a held response; `complete` when the body has ended.
    fn decide(&mut self, shared: &mut Shared, sniffing: Sniffing, complete: bool) -> Step {
        let Sniffing {
            response,
            head,
            start,
        } = sniffing;
        let known = shared.is_media(&head.url);
        let first = &start[..start.len().min(SNIFF_BYTES)];
        let whole = complete && start.len() <= SNIFF_BYTES;
        match response.on_start(first, whole, known) {
            StartVerdict::Allow => {}
            StartVerdict::Media => shared.remember_media(head.url.clone()),
            StartVerdict::Block => return self.block(shared),
        }
        shared.send_head(self.id, reply::opaque(&head, self.told.clone()));
        self.forward(shared, &start);
        let total = start.len() as u64;
        if complete {
            return Ok(self.send_end(shared, total));
        }
        self.stage = Stage::Stream { total };
        Ok(Flow::Continue)
    }

    fn on_data(&mut self, shared: &mut Shared, chunk: &[u8]) -> Step {
        match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Sniff(mut sniffing) => {
                sniffing.start.extend_from_slice(chunk);
                if sniffing.start.len() < SNIFF_BYTES {
                    self.stage = Stage::Sniff(sniffing);
                    return Ok(Flow::Continue);
                }
                self.decide(shared, *sniffing, false)
            }
            Stage::Stream { total } => {
                self.forward(shared, chunk);
                self.stage = Stage::Stream {
                    total: total + chunk.len() as u64,
                };
                Ok(Flow::Continue)
            }
            stage => {
                self.stage = stage;
                Ok(Flow::Continue)
            }
        }
    }

    fn on_end(&mut self, shared: &mut Shared) -> Step {
        match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Sniff(sniffing) => self.decide(shared, *sniffing, true),
            Stage::Stream { total } => Ok(self.send_end(shared, total)),
            _ => Err(Stop::network(&LoadError::Client(ClientError::Transport(
                "the response ended without headers".to_owned(),
            )))),
        }
    }

    fn on_failure(&mut self, shared: &mut Shared, error: LoadError) -> Step {
        match (std::mem::replace(&mut self.stage, Stage::Idle), error) {
            (Stage::Head(sent), LoadError::Client(ClientError::AddressSpaceBlocked(target))) => {
                self.ask_leave(shared, sent, target)
            }
            (_, error) => Err(Stop::network(&error)),
        }
    }

    /// Sends the preflight a server on a more private network answers to let a
    /// page from a less private one reach it. Only a secure document may ask.
    ///
    /// Spec: WICG Private Network Access §3.1 (private network access
    /// preflight).
    fn ask_leave(&mut self, shared: &mut Shared, sent: Box<Sent>, target: AddressSpace) -> Step {
        let origin = &shared.key.origin;
        let secure = Url::parse(&origin.serialize()).is_ok_and(|url| {
            is_potentially_trustworthy_host(url.scheme() == "https", &url.hostname())
        });
        if !secure {
            return Err(Stop::refused(
                "an insecure page may not reach a more private network",
            ));
        }
        let mut preflight = RequestDescriptor::get(&sent.descriptor.url, shared.key.clone());
        "OPTIONS".clone_into(&mut preflight.method);
        for (name, value) in [
            ("origin", sent.hop.doc_origin_serialized.as_str()),
            (
                "access-control-request-method",
                sent.descriptor.method.as_str(),
            ),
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
        self.start(shared, preflight)?;
        self.stage = Stage::Leave { sent, target };
        Ok(Flow::Continue)
    }

    /// Reads off the rest of a response nobody will see.
    fn drain(&mut self, shared: &mut Shared) {
        if let Some(id) = self.network.take() {
            shared.drain(id);
        }
    }

    fn forward(&mut self, shared: &mut Shared, bytes: &[u8]) {
        self.owed = self.owed.saturating_add(bytes.len());
        shared.send_data(self.id, bytes);
    }

    fn send_end(&self, shared: &mut Shared, total_bytes: u64) -> Flow {
        shared.send(wire::NetworkToClient::End {
            load_id: self.id,
            total_bytes,
        });
        Flow::Done
    }

    /// Passes on credit, never more than the renderer has been handed.
    pub(super) fn credit(&mut self, shared: &Shared, bytes: usize) {
        let returned = bytes.min(self.owed);
        self.owed -= returned;
        let kept = returned.min(self.advance);
        self.advance -= kept;
        if let Some(id) = self.network
            && returned > kept
        {
            shared.credit(id, returned - kept);
        }
    }

    pub(super) fn pause(&mut self, shared: &Shared, paused: bool) {
        let Some(id) = self.network else {
            return;
        };
        if paused {
            self.paused = true;
            shared.pause(id);
        } else if self.paused {
            self.paused = false;
            // Only credit ends a pause; this byte comes off the next given back.
            self.advance += 1;
            shared.credit(id, 1);
        }
    }

    pub(super) fn set_priority(&mut self, shared: &Shared, priority: wire::RequestPriority) {
        self.priority = priority;
        if let Some(id) = self.network {
            shared.set_priority(id, network_priority(priority));
        }
    }

    /// Gives up whatever it still has on the network.
    pub(super) fn abandon(&mut self, shared: &mut Shared) {
        if let Some(id) = self.network.take() {
            shared.cancel(id);
        }
    }
}

/// The network's description of one request, made as this document: its
/// partition, its cookies, and no more of them than the mode allows.
fn describe(
    shared: &Shared,
    request: &HostFetchRequest,
    same_site_so_far: bool,
) -> Result<RequestDescriptor, Stop> {
    let key = &shared.key;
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
    descriptor.address_space_limit = Some(shared.space);
    Ok(descriptor)
}

/// Spec: WHATWG Fetch §4.9 (CORS-preflight fetch).
fn check_preflight(
    hop: &FetchHopState,
    head: &ResponseHead,
    unsafe_headers: &[String],
) -> Result<(), Stop> {
    let head = fetch_head(head);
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

/// Spec: WICG Private Network Access §3.1.
fn check_leave(hop: &FetchHopState, head: &ResponseHead) -> Result<(), Stop> {
    let head = fetch_head(head);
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
