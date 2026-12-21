#![forbid(unsafe_code)]

//! In-process WebRTC offer/answer, signaling state, ICE candidate state, and
//! one data message.
//!
//! Spec: W3C WebRTC 1.0 §4.4.1 (`RTCPeerConnection` states), RFC 8866 session
//! descriptions, RFC 8829 (JSEP offer/answer state machine), RFC 8841
//! (`m=application ... UDP/DTLS/SCTP webrtc-datachannel`), and RFC 8839
//! candidate attributes. [`loopback_deliver`] copies bytes between two agents
//! in this process. Port 9 is the trickle-ICE discard placeholder, not a bound
//! socket. DTLS, SRTP, SCTP, STUN, and TURN are not implemented, and no socket
//! is opened.

use std::fmt;

/// Largest data message the loopback channel accepts.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

/// Largest SDP document accepted by the parser.
pub const MAX_SDP_BYTES: usize = 64 * 1024;

const HOST_PRIORITY: u32 = 2_113_929_471;

/// Which description an agent is allowed to create.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Creates the offer.
    Offerer,
    /// Creates the answer.
    Answerer,
}

/// Offer or answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptionKind {
    /// Initial description.
    Offer,
    /// Description answering an offer.
    Answer,
}

/// ICE connection state for the in-process pair.
///
/// `Connected` means both descriptions and one remote candidate have been
/// applied. No STUN check is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IceState {
    /// No remote description yet.
    New,
    /// Descriptions are set and a remote candidate has not been applied.
    Checking,
    /// A remote candidate was applied after both descriptions.
    Connected,
    /// The agent was closed.
    Closed,
}

/// WebRTC signaling state (W3C WebRTC 1.0 §4.4.1.2, RFC 8829 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalingState {
    /// No offer/answer exchange in progress.
    Stable,
    /// A local offer is pending an answer.
    HaveLocalOffer,
    /// A remote offer is waiting for an answer.
    HaveRemoteOffer,
    /// A local provisional answer is set.
    HaveLocalPranswer,
    /// A remote provisional answer is set.
    HaveRemotePranswer,
    /// The connection is closed.
    Closed,
}

/// ICE gathering state (W3C WebRTC 1.0 §4.4.1.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IceGatheringState {
    /// No local description has started gathering.
    New,
    /// Gathering is in progress.
    Gathering,
    /// Gathering finished (end-of-candidates reached).
    Complete,
}

/// Aggregate connection state (W3C WebRTC 1.0 §4.4.1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// No transport yet.
    New,
    /// Transport checks are in progress.
    Connecting,
    /// The in-process transport is usable.
    Connected,
    /// The transport was interrupted.
    Disconnected,
    /// The transport failed.
    Failed,
    /// The connection was closed.
    Closed,
}

/// SDP document produced by an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDescription {
    kind: DescriptionKind,
    sdp: String,
}

impl SessionDescription {
    /// Offer or answer.
    #[must_use]
    pub const fn kind(&self) -> DescriptionKind {
        self.kind
    }

    /// SDP text.
    #[must_use]
    pub fn sdp(&self) -> &str {
        &self.sdp
    }
}

/// Placeholder host candidate. The address is not allocated by the operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceCandidate {
    foundation: String,
    priority: u32,
}

impl IceCandidate {
    /// Candidate foundation token.
    #[must_use]
    pub fn foundation(&self) -> &str {
        &self.foundation
    }

    /// Static host priority. It is not computed from a network interface.
    #[must_use]
    pub const fn priority(&self) -> u32 {
        self.priority
    }

    /// RFC 8839 candidate attribute value without the leading `a=`.
    #[must_use]
    pub fn sdp_attribute(&self) -> String {
        format!(
            "candidate:{} 1 udp {} 127.0.0.1 9 typ host",
            self.foundation, self.priority
        )
    }
}

/// Signaling or loopback failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebrtcError {
    /// The agent was not in the role or state this call requires.
    State,
    /// The SDP text is incomplete or not the expected offer or answer.
    Sdp,
    /// ICE is not [`IceState::Connected`].
    NotConnected,
    /// The two agents are not a matching offer/answer pair.
    Mismatch,
    /// `send` was called before the previous payload was delivered.
    Pending,
    /// The payload was empty or larger than [`MAX_MESSAGE_BYTES`].
    Message,
}

impl fmt::Display for WebrtcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State => formatter.write_str("WebRTC agent is in the wrong state"),
            Self::Sdp => formatter.write_str("SDP offer or answer is invalid"),
            Self::NotConnected => formatter.write_str("ICE is not connected"),
            Self::Mismatch => formatter.write_str("WebRTC agents are not a pair"),
            Self::Pending => formatter.write_str("a loopback payload is already waiting"),
            Self::Message => formatter.write_str("data message length is out of range"),
        }
    }
}

impl std::error::Error for WebrtcError {}

#[derive(Debug, Clone)]
struct RemoteDesc {
    ufrag: String,
    _pwd: String,
}

/// One side of an in-process data exchange.
#[derive(Debug)]
pub struct Agent {
    role: Role,
    session: u64,
    session_version: u64,
    local_ufrag: String,
    local_pwd: String,
    local_kind: Option<DescriptionKind>,
    negotiated_local: Option<DescriptionKind>,
    remote: Option<RemoteDesc>,
    candidate: IceCandidate,
    remote_candidates: Vec<IceCandidate>,
    ice: IceState,
    signaling: SignalingState,
    gathering: IceGatheringState,
    outbound: Vec<u8>,
    inbound: Vec<u8>,
    closed: bool,
}

impl Agent {
    /// Builds an agent with deterministic ICE credentials from `id`.
    ///
    /// Credentials are not secret and are not a DTLS certificate.
    #[must_use]
    pub fn new(role: Role, id: u64) -> Self {
        Self {
            role,
            session: id,
            session_version: 2,
            local_ufrag: format!("u{id:08x}"),
            local_pwd: format!("p{id:016x}{id:016x}"),
            local_kind: None,
            negotiated_local: None,
            remote: None,
            candidate: IceCandidate {
                foundation: format!("lb{id:x}"),
                priority: HOST_PRIORITY,
            },
            remote_candidates: Vec::new(),
            ice: IceState::New,
            signaling: SignalingState::Stable,
            gathering: IceGatheringState::New,
            outbound: Vec::new(),
            inbound: Vec::new(),
            closed: false,
        }
    }

    /// Current ICE state.
    #[must_use]
    pub const fn ice_state(&self) -> IceState {
        self.ice
    }

    /// Current WebRTC signaling state.
    #[must_use]
    pub const fn signaling_state(&self) -> SignalingState {
        self.signaling
    }

    /// Current ICE gathering state.
    #[must_use]
    pub const fn ice_gathering_state(&self) -> IceGatheringState {
        self.gathering
    }

    /// Aggregate connection state derived from the in-process ICE transport.
    #[must_use]
    pub const fn connection_state(&self) -> ConnectionState {
        if self.closed {
            return ConnectionState::Closed;
        }
        match self.ice {
            IceState::New => ConnectionState::New,
            IceState::Checking => ConnectionState::Connecting,
            IceState::Connected => ConnectionState::Connected,
            IceState::Closed => ConnectionState::Closed,
        }
    }

    /// Whether [`Self::close`] has run.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// This agent's placeholder host candidate.
    #[must_use]
    pub const fn local_candidate(&self) -> &IceCandidate {
        &self.candidate
    }

    /// Bytes delivered by [`loopback_deliver`].
    #[must_use]
    pub fn received(&self) -> &[u8] {
        &self.inbound
    }

    /// Creates an offer when in the stable state.
    ///
    /// A fresh offer or a renegotiation offer is allowed after the previous
    /// exchange returned to [`SignalingState::Stable`].
    ///
    /// # Errors
    /// Returns [`WebrtcError::State`] when the agent cannot offer.
    pub fn create_offer(&mut self) -> Result<SessionDescription, WebrtcError> {
        if self.closed || self.role != Role::Offerer || self.signaling != SignalingState::Stable {
            return Err(WebrtcError::State);
        }
        if self.negotiated_local.is_some() {
            self.session_version = self.session_version.saturating_add(1);
        }
        let description = self.description(DescriptionKind::Offer, "actpass");
        self.local_kind = Some(DescriptionKind::Offer);
        self.signaling = SignalingState::HaveLocalOffer;
        self.gathering = IceGatheringState::Gathering;
        self.refresh_ice();
        Ok(description)
    }

    /// Parses `offer` and returns an answer. Allowed while stable.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] or [`WebrtcError::State`].
    pub fn create_answer(
        &mut self,
        offer: &SessionDescription,
    ) -> Result<SessionDescription, WebrtcError> {
        if self.closed || self.role != Role::Answerer || self.signaling != SignalingState::Stable {
            return Err(WebrtcError::State);
        }
        if offer.kind != DescriptionKind::Offer {
            return Err(WebrtcError::Sdp);
        }
        let remote = parse_sdp(&offer.sdp, DescriptionKind::Offer)?;
        if remote.ufrag == self.local_ufrag {
            return Err(WebrtcError::Sdp);
        }
        if self.negotiated_local.is_some() {
            self.session_version = self.session_version.saturating_add(1);
        }
        let description = self.description(DescriptionKind::Answer, "active");
        self.remote = Some(remote);
        self.local_kind = Some(DescriptionKind::Answer);
        self.negotiated_local = Some(DescriptionKind::Answer);
        self.signaling = SignalingState::Stable;
        self.gathering = IceGatheringState::Gathering;
        self.refresh_ice();
        Ok(description)
    }

    /// Applies an answer to an offerer that has a local offer pending.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] or [`WebrtcError::State`].
    pub fn accept_answer(&mut self, answer: &SessionDescription) -> Result<(), WebrtcError> {
        if self.closed
            || self.role != Role::Offerer
            || self.signaling != SignalingState::HaveLocalOffer
            || self.local_kind != Some(DescriptionKind::Offer)
        {
            return Err(WebrtcError::State);
        }
        if answer.kind != DescriptionKind::Answer {
            return Err(WebrtcError::Sdp);
        }
        let remote = parse_sdp(&answer.sdp, DescriptionKind::Answer)?;
        if remote.ufrag == self.local_ufrag {
            return Err(WebrtcError::Sdp);
        }
        self.remote = Some(remote);
        self.negotiated_local = self.local_kind;
        self.signaling = SignalingState::Stable;
        self.refresh_ice();
        Ok(())
    }

    /// Aborts a pending local offer (JSEP rollback).
    ///
    /// # Errors
    /// Returns [`WebrtcError::State`] when no local offer is pending or the
    /// agent is closed.
    pub fn rollback(&mut self) -> Result<(), WebrtcError> {
        if self.closed || self.signaling != SignalingState::HaveLocalOffer {
            return Err(WebrtcError::State);
        }
        self.signaling = SignalingState::Stable;
        self.local_kind = self.negotiated_local;
        if self.local_kind.is_none() && self.remote.is_none() {
            self.gathering = IceGatheringState::New;
        }
        self.refresh_ice();
        Ok(())
    }

    /// Marks local ICE gathering complete (end-of-candidates).
    ///
    /// # Errors
    /// Returns [`WebrtcError::State`] when no gathering is active or the agent
    /// is closed.
    pub fn finish_ice_gathering(&mut self) -> Result<(), WebrtcError> {
        if self.closed || self.gathering != IceGatheringState::Gathering {
            return Err(WebrtcError::State);
        }
        self.gathering = IceGatheringState::Complete;
        Ok(())
    }

    /// Closes the agent (W3C WebRTC 1.0 §4.4.1 close).
    pub fn close(&mut self) {
        self.closed = true;
        self.signaling = SignalingState::Closed;
        self.ice = IceState::Closed;
        self.outbound.clear();
    }

    /// Records one remote candidate and updates [`IceState`].
    ///
    /// Candidates received before the remote description are queued and
    /// applied once both descriptions exist.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] when the foundation is not a 1-64 byte
    /// ICE token, and [`WebrtcError::State`] when the agent is closed.
    pub fn add_ice_candidate(&mut self, candidate: IceCandidate) -> Result<(), WebrtcError> {
        if self.closed {
            return Err(WebrtcError::State);
        }
        if !valid_token(&candidate.foundation, 1, 64) {
            return Err(WebrtcError::Sdp);
        }
        self.remote_candidates.push(candidate);
        self.refresh_ice();
        Ok(())
    }

    /// Queues one payload. The peer does not observe it until [`loopback_deliver`].
    ///
    /// # Errors
    /// Returns [`WebrtcError`] for closed, disconnected, pending, or invalid message state.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), WebrtcError> {
        if self.closed {
            return Err(WebrtcError::State);
        }
        if self.ice != IceState::Connected {
            return Err(WebrtcError::NotConnected);
        }
        if bytes.is_empty() || bytes.len() > MAX_MESSAGE_BYTES {
            return Err(WebrtcError::Message);
        }
        if !self.outbound.is_empty() {
            return Err(WebrtcError::Pending);
        }
        self.outbound.extend_from_slice(bytes);
        Ok(())
    }

    fn description(&self, kind: DescriptionKind, setup: &str) -> SessionDescription {
        let sdp = format!(
            "v=0\n\
             o=- {id} {version} IN IP4 127.0.0.1\n\
             s=-\n\
             t=0 0\n\
             a=group:BUNDLE 0\n\
             m=application 9 UDP/DTLS/SCTP webrtc-datachannel\n\
             c=IN IP4 0.0.0.0\n\
             a=ice-ufrag:{ufrag}\n\
             a=ice-pwd:{pwd}\n\
             a=mid:0\n\
             a=sctp-port:5000\n\
             a=setup:{setup}\n",
            id = self.session,
            version = self.session_version,
            ufrag = self.local_ufrag,
            pwd = self.local_pwd,
        );
        SessionDescription { kind, sdp }
    }

    fn refresh_ice(&mut self) {
        if self.closed {
            self.ice = IceState::Closed;
            return;
        }
        self.ice = if self.remote.is_none() {
            IceState::New
        } else if self.local_kind.is_some() && !self.remote_candidates.is_empty() {
            IceState::Connected
        } else if self.local_kind.is_some() {
            IceState::Checking
        } else {
            IceState::New
        };
    }
}

/// Moves `from`'s queued payload into `to`.
///
/// This is an in-process copy. It does not send a packet.
///
/// # Errors
/// Returns [`WebrtcError`] when either agent is closed or not connected, the
/// credentials do not form a pair, or no payload is queued.
pub fn loopback_deliver(from: &mut Agent, to: &mut Agent) -> Result<(), WebrtcError> {
    if from.closed || to.closed {
        return Err(WebrtcError::State);
    }
    if from.ice != IceState::Connected || to.ice != IceState::Connected {
        return Err(WebrtcError::NotConnected);
    }
    let forward = from
        .remote
        .as_ref()
        .is_some_and(|remote| remote.ufrag == to.local_ufrag);
    let backward = to
        .remote
        .as_ref()
        .is_some_and(|remote| remote.ufrag == from.local_ufrag);
    if !forward || !backward {
        return Err(WebrtcError::Mismatch);
    }
    if from.outbound.is_empty() {
        return Err(WebrtcError::Message);
    }
    to.inbound = std::mem::take(&mut from.outbound);
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn parse_sdp(sdp: &str, kind: DescriptionKind) -> Result<RemoteDesc, WebrtcError> {
    if sdp.len() > MAX_SDP_BYTES {
        return Err(WebrtcError::Sdp);
    }
    let mut lines = sdp.split(['\n', '\r']).filter(|line| !line.is_empty());
    if lines.next() != Some("v=0") {
        return Err(WebrtcError::Sdp);
    }
    let mut origin_version = None;
    let mut saw_session = false;
    let mut saw_time = false;
    let mut saw_group = false;
    let mut saw_connection = false;
    let mut media_sections = 0_usize;
    let mut mid = false;
    let mut sctp_port = false;
    let mut setup_ok = false;
    let mut ufrag = None;
    let mut pwd = None;
    for line in lines {
        if let Some(value) = line.strip_prefix("o=") {
            if origin_version.is_some() {
                return Err(WebrtcError::Sdp);
            }
            let fields: Vec<&str> = value.split_whitespace().collect();
            if fields.len() != 6
                || fields[0].is_empty()
                || fields[1].parse::<u64>().is_err()
                || fields[3] != "IN"
                || !matches!(fields[4], "IP4" | "IP6")
                || fields[5].is_empty()
            {
                return Err(WebrtcError::Sdp);
            }
            let version = fields[2].parse::<u64>().map_err(|_| WebrtcError::Sdp)?;
            origin_version = Some(version);
        } else if let Some(value) = line.strip_prefix("s=") {
            if saw_session || value.is_empty() {
                return Err(WebrtcError::Sdp);
            }
            saw_session = true;
        } else if let Some(value) = line.strip_prefix("t=") {
            if saw_time {
                return Err(WebrtcError::Sdp);
            }
            let fields: Vec<&str> = value.split_whitespace().collect();
            if fields.len() != 2
                || fields[0].parse::<u64>().is_err()
                || fields[1].parse::<u64>().is_err()
            {
                return Err(WebrtcError::Sdp);
            }
            saw_time = true;
        } else if let Some(value) = line.strip_prefix("a=group:") {
            if saw_group || value != "BUNDLE 0" {
                return Err(WebrtcError::Sdp);
            }
            saw_group = true;
        } else if let Some(value) = line.strip_prefix("c=") {
            if saw_connection {
                return Err(WebrtcError::Sdp);
            }
            let fields: Vec<&str> = value.split_whitespace().collect();
            if fields.len() != 3
                || fields[0] != "IN"
                || !matches!(fields[1], "IP4" | "IP6")
                || fields[2].is_empty()
            {
                return Err(WebrtcError::Sdp);
            }
            saw_connection = true;
        } else if let Some(value) = line.strip_prefix("m=") {
            media_sections = media_sections.saturating_add(1);
            if media_sections > 1 {
                return Err(WebrtcError::Sdp);
            }
            let fields: Vec<&str> = value.split_whitespace().collect();
            if fields.len() != 4
                || fields[0] != "application"
                || !valid_port(fields[1])
                || fields[2] != "UDP/DTLS/SCTP"
                || fields[3] != "webrtc-datachannel"
            {
                return Err(WebrtcError::Sdp);
            }
        } else if let Some(value) = line.strip_prefix("a=mid:") {
            if mid || value != "0" {
                return Err(WebrtcError::Sdp);
            }
            mid = true;
        } else if let Some(value) = line.strip_prefix("a=sctp-port:") {
            if sctp_port || !valid_port(value) {
                return Err(WebrtcError::Sdp);
            }
            sctp_port = true;
        } else if let Some(value) = line.strip_prefix("a=setup:") {
            let expected = match kind {
                DescriptionKind::Offer => "actpass",
                DescriptionKind::Answer => "active",
            };
            if setup_ok || value != expected {
                return Err(WebrtcError::Sdp);
            }
            setup_ok = true;
        } else if let Some(value) = line.strip_prefix("a=ice-ufrag:") {
            if ufrag.is_some() || !valid_token(value, 4, 256) {
                return Err(WebrtcError::Sdp);
            }
            ufrag = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("a=ice-pwd:") {
            if pwd.is_some() || !valid_token(value, 22, 256) {
                return Err(WebrtcError::Sdp);
            }
            pwd = Some(value.to_owned());
        } else if line.starts_with("a=") {
            // Other session or media attributes (candidate, fingerprint,
            // ice-options, extmap, rtcp-mux, ...) are ignored here.
        } else if line.starts_with("i=")
            || line.starts_with("u=")
            || line.starts_with("e=")
            || line.starts_with("p=")
            || line.starts_with("r=")
            || line.starts_with("z=")
            || line.starts_with("k=")
            || line.starts_with("b=")
        {
            // Optional SDP lines are accepted without interpretation.
        } else {
            return Err(WebrtcError::Sdp);
        }
    }
    let _origin_version = origin_version.ok_or(WebrtcError::Sdp)?;
    if !saw_session
        || !saw_time
        || !saw_group
        || !saw_connection
        || media_sections != 1
        || !mid
        || !sctp_port
        || !setup_ok
    {
        return Err(WebrtcError::Sdp);
    }
    let ufrag = ufrag.ok_or(WebrtcError::Sdp)?;
    let pwd = pwd.ok_or(WebrtcError::Sdp)?;
    Ok(RemoteDesc { ufrag, _pwd: pwd })
}

fn valid_port(value: &str) -> bool {
    value.parse::<u16>().is_ok_and(|port| port > 0)
}

fn valid_token(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(offerer: &mut Agent, answerer: &mut Agent) -> Result<(), WebrtcError> {
        let offer = offerer.create_offer()?;
        let answer = answerer.create_answer(&offer)?;
        offerer.accept_answer(&answer)?;
        offerer.add_ice_candidate(answerer.local_candidate().clone())?;
        answerer.add_ice_candidate(offerer.local_candidate().clone())?;
        Ok(())
    }

    #[test]
    fn loopback_exchanges_one_data_message() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 1);
        let mut answerer = Agent::new(Role::Answerer, 2);
        assert_eq!(offerer.ice_state(), IceState::New);
        assert_eq!(offerer.signaling_state(), SignalingState::Stable);
        assert_eq!(offerer.connection_state(), ConnectionState::New);
        assert_eq!(offerer.ice_gathering_state(), IceGatheringState::New);
        let offer = offerer.create_offer()?;
        assert_eq!(offer.kind(), DescriptionKind::Offer);
        assert_eq!(offerer.signaling_state(), SignalingState::HaveLocalOffer);
        assert_eq!(offerer.ice_gathering_state(), IceGatheringState::Gathering);
        let answer = answerer.create_answer(&offer)?;
        assert_eq!(answerer.signaling_state(), SignalingState::Stable);
        offerer.accept_answer(&answer)?;
        assert_eq!(offerer.signaling_state(), SignalingState::Stable);
        assert_eq!(offerer.ice_state(), IceState::Checking);
        assert_eq!(answerer.ice_state(), IceState::Checking);
        assert_eq!(offerer.connection_state(), ConnectionState::Connecting);
        offerer.add_ice_candidate(answerer.local_candidate().clone())?;
        answerer.add_ice_candidate(offerer.local_candidate().clone())?;
        assert_eq!(offerer.ice_state(), IceState::Connected);
        assert_eq!(answerer.ice_state(), IceState::Connected);
        assert_eq!(offerer.connection_state(), ConnectionState::Connected);
        assert_eq!(offerer.local_candidate().priority(), HOST_PRIORITY);
        assert!(
            offerer
                .local_candidate()
                .sdp_attribute()
                .starts_with("candidate:lb1 1 udp 2113929471 127.0.0.1 9 typ host")
        );
        offerer.send(b"ping")?;
        loopback_deliver(&mut offerer, &mut answerer)?;
        assert_eq!(answerer.received(), b"ping");
        assert_eq!(offerer.received(), b"");
        Ok(())
    }

    #[test]
    fn rejects_truncated_sdp_and_early_send() {
        let mut answerer = Agent::new(Role::Answerer, 4);
        let truncated = SessionDescription {
            kind: DescriptionKind::Offer,
            sdp: "v=0\n".to_owned(),
        };
        assert_eq!(answerer.create_answer(&truncated), Err(WebrtcError::Sdp));
        assert_eq!(answerer.ice_state(), IceState::New);
        let mut offerer = Agent::new(Role::Offerer, 5);
        assert_eq!(offerer.send(b"x"), Err(WebrtcError::NotConnected));
    }

    #[test]
    fn rollback_and_gathering_state_transitions() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 6);
        let _offer = offerer.create_offer()?;
        assert_eq!(offerer.signaling_state(), SignalingState::HaveLocalOffer);
        assert_eq!(offerer.ice_gathering_state(), IceGatheringState::Gathering);
        assert_eq!(offerer.finish_ice_gathering(), Ok(()));
        assert_eq!(offerer.ice_gathering_state(), IceGatheringState::Complete);
        assert_eq!(offerer.finish_ice_gathering(), Err(WebrtcError::State));
        offerer.rollback()?;
        assert_eq!(offerer.signaling_state(), SignalingState::Stable);
        assert_eq!(offerer.ice_state(), IceState::New);
        assert_eq!(offerer.ice_gathering_state(), IceGatheringState::New);
        assert_eq!(offerer.rollback(), Err(WebrtcError::State));
        let _second = offerer.create_offer()?;
        assert_eq!(offerer.signaling_state(), SignalingState::HaveLocalOffer);
        Ok(())
    }

    #[test]
    fn candidates_queued_before_descriptions_apply_when_ready() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 7);
        let mut answerer = Agent::new(Role::Answerer, 8);
        let offer = offerer.create_offer()?;
        answerer.add_ice_candidate(offerer.local_candidate().clone())?;
        assert_eq!(answerer.ice_state(), IceState::New);
        let answer = answerer.create_answer(&offer)?;
        assert_eq!(answerer.ice_state(), IceState::Connected);
        assert_eq!(offerer.ice_state(), IceState::New);
        offerer.add_ice_candidate(answerer.local_candidate().clone())?;
        assert_eq!(offerer.ice_state(), IceState::New);
        offerer.accept_answer(&answer)?;
        assert_eq!(offerer.ice_state(), IceState::Connected);

        let mut invalid = Agent::new(Role::Offerer, 9);
        let mut bad = invalid.local_candidate().clone();
        bad.foundation = "not a token".to_owned();
        assert_eq!(invalid.add_ice_candidate(bad), Err(WebrtcError::Sdp));
        Ok(())
    }

    #[test]
    fn renegotiation_increments_session_version_and_keeps_transport() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 10);
        let mut answerer = Agent::new(Role::Answerer, 11);
        connect(&mut offerer, &mut answerer)?;
        // The connected pair is stable, so a fresh offer is a renegotiation.
        offerer.send(b"a")?;
        loopback_deliver(&mut offerer, &mut answerer)?;
        assert_eq!(answerer.received(), b"a");
        let offer = offerer.create_offer()?;
        assert!(offer.sdp().contains("o=- 10 3 IN IP4 127.0.0.1"));
        assert_eq!(offerer.ice_state(), IceState::Connected);
        let answer = answerer.create_answer(&offer)?;
        assert!(answer.sdp().contains("o=- 11 3 IN IP4 127.0.0.1"));
        offerer.accept_answer(&answer)?;
        assert_eq!(offerer.signaling_state(), SignalingState::Stable);
        assert_eq!(offerer.ice_state(), IceState::Connected);
        offerer.send(b"b")?;
        loopback_deliver(&mut offerer, &mut answerer)?;
        assert_eq!(answerer.received(), b"b");
        Ok(())
    }

    #[test]
    fn rejects_malformed_sdp_shapes_and_accepts_crlf() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 12);
        let offer = offerer.create_offer()?;
        let mut answerer = Agent::new(Role::Answerer, 13);

        // CRLF line endings are valid SDP framing.
        let crlf = offer.sdp().replace('\n', "\r\n");
        let parsed = answerer.create_answer(&SessionDescription {
            kind: DescriptionKind::Offer,
            sdp: crlf,
        })?;
        assert_eq!(parsed.kind(), DescriptionKind::Answer);

        let mut other = Agent::new(Role::Answerer, 14);
        for broken in [
            offer.sdp().replace("t=0 0\n", ""),
            offer.sdp().replace("c=IN IP4 0.0.0.0\n", ""),
            offer.sdp().replace("UDP/DTLS/SCTP", "UDP/DTLS/RTP/SAVPF"),
            offer.sdp().replace("a=mid:0", "a=mid:1"),
            offer.sdp().replace("a=group:BUNDLE 0", "a=group:BUNDLE 1"),
            offer.sdp().replace("a=setup:actpass", "a=setup:active"),
            format!("{}a=ice-ufrag:u12\n", offer.sdp()),
            format!("{}bogus line\n", offer.sdp()),
            offer.sdp().replace("m=application 9", "m=application 0"),
        ] {
            let candidate = SessionDescription {
                kind: DescriptionKind::Offer,
                sdp: broken,
            };
            assert_eq!(
                other.create_answer(&candidate),
                Err(WebrtcError::Sdp),
                "should reject malformed SDP"
            );
        }
        // Wrong description kinds are rejected.
        assert_eq!(
            offerer.accept_answer(&SessionDescription {
                kind: DescriptionKind::Offer,
                sdp: offer.sdp().to_owned(),
            }),
            Err(WebrtcError::Sdp)
        );
        let mut answerer = Agent::new(Role::Answerer, 15);
        let answer = answerer.create_answer(&offer)?;
        let wrong_setup = answer.sdp().replace("a=setup:active", "a=setup:actpass");
        assert_eq!(
            offerer.accept_answer(&SessionDescription {
                kind: DescriptionKind::Answer,
                sdp: wrong_setup,
            }),
            Err(WebrtcError::Sdp)
        );
        Ok(())
    }

    #[test]
    fn close_transitions_all_states_and_blocks_transport() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 16);
        let mut answerer = Agent::new(Role::Answerer, 17);
        connect(&mut offerer, &mut answerer)?;
        offerer.close();
        assert!(offerer.is_closed());
        assert_eq!(offerer.signaling_state(), SignalingState::Closed);
        assert_eq!(offerer.ice_state(), IceState::Closed);
        assert_eq!(offerer.connection_state(), ConnectionState::Closed);
        assert_eq!(offerer.send(b"x"), Err(WebrtcError::State));
        assert_eq!(offerer.create_offer().err(), Some(WebrtcError::State));
        assert_eq!(
            offerer.add_ice_candidate(answerer.local_candidate().clone()),
            Err(WebrtcError::State)
        );
        assert_eq!(
            answerer.add_ice_candidate(offerer.local_candidate().clone()),
            Ok(())
        );
        answerer.close();
        assert_eq!(
            answerer.create_answer(&SessionDescription {
                kind: DescriptionKind::Offer,
                sdp: String::new(),
            }),
            Err(WebrtcError::State)
        );
        Ok(())
    }
}
