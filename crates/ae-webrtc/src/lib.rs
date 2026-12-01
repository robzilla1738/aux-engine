#![forbid(unsafe_code)]

//! In-process SDP offer/answer and ICE candidate state for one data message.
//!
//! Spec: RFC 8866 session descriptions and the data-channel `m=application` line
//! from RFC 8841. [`loopback_deliver`] copies bytes between two agents in this
//! process. Port 9 is the trickle-ICE discard placeholder, not a bound socket.
//! DTLS, SRTP, SCTP, STUN, and TURN are not implemented, and no socket is opened.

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

#[derive(Debug)]
struct RemoteDesc {
    ufrag: String,
}

/// One side of an in-process data exchange.
#[derive(Debug)]
pub struct Agent {
    role: Role,
    session: u64,
    local_ufrag: String,
    local_pwd: String,
    local_kind: Option<DescriptionKind>,
    remote: Option<RemoteDesc>,
    candidate: IceCandidate,
    remote_candidate: Option<IceCandidate>,
    ice: IceState,
    outbound: Vec<u8>,
    inbound: Vec<u8>,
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
            local_ufrag: format!("u{id:08x}"),
            local_pwd: format!("p{id:016x}{id:016x}"),
            local_kind: None,
            remote: None,
            candidate: IceCandidate {
                foundation: format!("lb{id:x}"),
                priority: HOST_PRIORITY,
            },
            remote_candidate: None,
            ice: IceState::New,
            outbound: Vec::new(),
            inbound: Vec::new(),
        }
    }

    /// Current ICE state.
    #[must_use]
    pub const fn ice_state(&self) -> IceState {
        self.ice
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

    /// Creates an offer. Only an idle [`Role::Offerer`] may call this.
    ///
    /// # Errors
    /// Returns [`WebrtcError::State`] when the agent cannot offer.
    pub fn create_offer(&mut self) -> Result<SessionDescription, WebrtcError> {
        if self.role != Role::Offerer || self.local_kind.is_some() || self.remote.is_some() {
            return Err(WebrtcError::State);
        }
        let description = self.description(DescriptionKind::Offer, "actpass");
        self.local_kind = Some(DescriptionKind::Offer);
        self.refresh_ice();
        Ok(description)
    }

    /// Parses `offer` and returns an answer. Only an idle [`Role::Answerer`] may call this.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] or [`WebrtcError::State`].
    pub fn create_answer(
        &mut self,
        offer: &SessionDescription,
    ) -> Result<SessionDescription, WebrtcError> {
        if self.role != Role::Answerer || self.local_kind.is_some() || self.remote.is_some() {
            return Err(WebrtcError::State);
        }
        if offer.kind != DescriptionKind::Offer {
            return Err(WebrtcError::Sdp);
        }
        let remote = parse_sdp(&offer.sdp, DescriptionKind::Offer)?;
        let description = self.description(DescriptionKind::Answer, "active");
        self.remote = Some(remote);
        self.local_kind = Some(DescriptionKind::Answer);
        self.refresh_ice();
        Ok(description)
    }

    /// Applies an answer to an offerer that has already created an offer.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] or [`WebrtcError::State`].
    pub fn accept_answer(&mut self, answer: &SessionDescription) -> Result<(), WebrtcError> {
        if self.role != Role::Offerer
            || self.local_kind != Some(DescriptionKind::Offer)
            || self.remote.is_some()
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
        self.refresh_ice();
        Ok(())
    }

    /// Records one remote candidate and updates [`IceState`].
    ///
    /// A candidate received before the remote description stays pending.
    ///
    /// # Errors
    /// Returns [`WebrtcError::Sdp`] when the foundation is empty or longer than 64 bytes.
    pub fn add_ice_candidate(&mut self, candidate: IceCandidate) -> Result<(), WebrtcError> {
        if candidate.foundation.is_empty() || candidate.foundation.len() > 64 {
            return Err(WebrtcError::Sdp);
        }
        self.remote_candidate = Some(candidate);
        self.refresh_ice();
        Ok(())
    }

    /// Queues one payload. The peer does not observe it until [`loopback_deliver`].
    ///
    /// # Errors
    /// Returns [`WebrtcError::NotConnected`], [`WebrtcError::Pending`], or [`WebrtcError::Message`].
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), WebrtcError> {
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
             o=- {id} 2 IN IP4 127.0.0.1\n\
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
            ufrag = self.local_ufrag,
            pwd = self.local_pwd,
        );
        SessionDescription { kind, sdp }
    }

    fn refresh_ice(&mut self) {
        self.ice = if self.remote.is_none() {
            IceState::New
        } else if self.local_kind.is_some() && self.remote_candidate.is_some() {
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
/// Returns [`WebrtcError`] when either agent is not connected, the credentials
/// do not form a pair, or no payload is queued.
pub fn loopback_deliver(from: &mut Agent, to: &mut Agent) -> Result<(), WebrtcError> {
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

fn parse_sdp(sdp: &str, kind: DescriptionKind) -> Result<RemoteDesc, WebrtcError> {
    if sdp.len() > MAX_SDP_BYTES || !sdp.starts_with("v=0\n") {
        return Err(WebrtcError::Sdp);
    }
    let mut ufrag = None;
    let mut pwd = None;
    let mut media = false;
    let mut mid = false;
    let mut sctp = false;
    let mut setup_ok = false;
    for line in sdp.split(['\n', '\r']) {
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("a=ice-ufrag:") {
            if ufrag.is_some() || !valid_token(value, 4, 256) {
                return Err(WebrtcError::Sdp);
            }
            ufrag = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("a=ice-pwd:") {
            if pwd.is_some() || !valid_token(value, 22, 256) {
                return Err(WebrtcError::Sdp);
            }
            pwd = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("m=") {
            if media || !value.starts_with("application ") {
                return Err(WebrtcError::Sdp);
            }
            media = true;
        } else if line == "a=mid:0" {
            mid = true;
        } else if line == "a=sctp-port:5000" {
            sctp = true;
        } else if let Some(value) = line.strip_prefix("a=setup:") {
            let expected = match kind {
                DescriptionKind::Offer => "actpass",
                DescriptionKind::Answer => "active",
            };
            if setup_ok || value != expected {
                return Err(WebrtcError::Sdp);
            }
            setup_ok = true;
        }
    }
    if !media || !mid || !sctp || !setup_ok || pwd.is_none() {
        return Err(WebrtcError::Sdp);
    }
    let ufrag = ufrag.ok_or(WebrtcError::Sdp)?;
    Ok(RemoteDesc { ufrag })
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

    #[test]
    fn loopback_exchanges_one_data_message() -> Result<(), WebrtcError> {
        let mut offerer = Agent::new(Role::Offerer, 1);
        let mut answerer = Agent::new(Role::Answerer, 2);
        assert_eq!(offerer.ice_state(), IceState::New);
        let offer = offerer.create_offer()?;
        assert_eq!(offer.kind(), DescriptionKind::Offer);
        let answer = answerer.create_answer(&offer)?;
        offerer.accept_answer(&answer)?;
        assert_eq!(offerer.ice_state(), IceState::Checking);
        assert_eq!(answerer.ice_state(), IceState::Checking);
        offerer.add_ice_candidate(answerer.local_candidate().clone())?;
        answerer.add_ice_candidate(offerer.local_candidate().clone())?;
        assert_eq!(offerer.ice_state(), IceState::Connected);
        assert_eq!(answerer.ice_state(), IceState::Connected);
        assert_eq!(offerer.local_candidate().priority(), HOST_PRIORITY);
        assert!(offerer.send(b"ping").is_ok());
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
}
