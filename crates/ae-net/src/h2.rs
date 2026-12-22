//! Clean-room HTTP/2 frame codec, HPACK integration, stream validation, flow control,
//! RFC 9218 priority signaling, and RFC 8441 Extended CONNECT support.
//!
//! This is a synchronous, embedder-runtime-agnostic state machine: feed encrypted or
//! plaintext transport bytes with [`H2Connection::receive`] and write
//! [`H2Connection::take_output`] to the transport. No upstream HTTP/2 implementation is used.
//!
//! Spec: RFC 9113 (HTTP/2), RFC 7541 (HPACK), RFC 9218 (Extensible Priorities),
//! and RFC 8441 (Bootstrapping WebSockets with HTTP/2).

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::fmt;

use crate::hpack::{HpackDecoder, HpackEncoder, HpackError, HpackField};

/// Client connection preface.
///
/// Spec: RFC 9113 §3.4.
pub const CLIENT_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
pub const FRAME_DATA: u8 = 0x0;
pub const FRAME_HEADERS: u8 = 0x1;
pub const FRAME_PRIORITY: u8 = 0x2;
pub const FRAME_RST_STREAM: u8 = 0x3;
pub const FRAME_SETTINGS: u8 = 0x4;
pub const FRAME_PUSH_PROMISE: u8 = 0x5;
pub const FRAME_PING: u8 = 0x6;
pub const FRAME_GOAWAY: u8 = 0x7;
pub const FRAME_WINDOW_UPDATE: u8 = 0x8;
pub const FRAME_CONTINUATION: u8 = 0x9;
pub const FRAME_PRIORITY_UPDATE: u8 = 0x10;
/// RFC 9113 §7 error codes.
pub const ERROR_NO_ERROR: u32 = 0x0;
pub const ERROR_PROTOCOL_ERROR: u32 = 0x1;
pub const ERROR_INTERNAL_ERROR: u32 = 0x2;
pub const ERROR_FLOW_CONTROL_ERROR: u32 = 0x3;
pub const ERROR_SETTINGS_TIMEOUT: u32 = 0x4;
pub const ERROR_STREAM_CLOSED: u32 = 0x5;
pub const ERROR_FRAME_SIZE_ERROR: u32 = 0x6;
pub const ERROR_REFUSED_STREAM: u32 = 0x7;
/// RFC 9113 §7 `CANCEL` error code used with `RST_STREAM`.
pub const ERROR_CANCEL: u32 = 0x8;
pub const ERROR_ENHANCE_YOUR_CALM: u32 = 0xB;
pub const DEFAULT_INITIAL_WINDOW_SIZE: i32 = 65_535;
pub const MAX_FRAME_SIZE_DEFAULT: u32 = 16_384;
/// Initial stream receive window used by tuned clients (6 MiB, matching RFC 9113 high-BDP guidance).
pub const CLIENT_INITIAL_STREAM_WINDOW: i32 = 6 * 1024 * 1024;
/// Initial connection receive window used by tuned clients (15 MiB).
pub const CLIENT_INITIAL_CONN_WINDOW: i32 = 15 * 1024 * 1024;
/// Upper bound for dynamic receive-window growth (32 MiB).
const MAX_AUTO_WINDOW_SIZE: i32 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H2Error {
    Truncated,
    FrameTooLarge,
    InvalidFrameTypeForStreamZero,
    InvalidFrameForNonzeroStream,
    InvalidPadding,
    InvalidPriority,
    InvalidSettings,
    InvalidWindowIncrement,
    InvalidStreamId,
    InvalidHeaderBlock,
    MissingPseudoHeader,
    DuplicatePseudoHeader,
    PseudoHeaderAfterRegular,
    InvalidPseudoHeader,
    ConnectionHeaderForbidden,
    UppercaseHeaderName,
    UnknownStream,
    StreamClosed,
    FlowControlViolation,
    ContinuationExpected,
    UnexpectedContinuation,
    InvalidPriorityUpdate,
    /// Peer opened the connection with a frame other than SETTINGS (RFC 9113 §3.5).
    MissingSettingsPreface,
    /// `te` header carried a value other than `trailers` (RFC 9113 §8.2.2).
    InvalidTeHeader,
    /// Response `:status` was not exactly three ASCII digits (RFC 9113 §8.3.2).
    InvalidStatusValue,
    /// New stream identifier had the wrong parity for its initiator (RFC 9113 §5.1.1).
    InvalidStreamParity,
    /// Server push is not enabled on this connection (RFC 9113 §6.6/§8.4).
    PushPromiseForbidden,
    /// Attempted to open a new stream after receiving `GOAWAY` (RFC 9113 §6.8).
    GoAwayReceived,
}

impl fmt::Display for H2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP/2 protocol error: {self:?}")
    }
}
impl Error for H2Error {}

/// Raw RFC 9113 frame with validated 24-bit length and 31-bit stream identifier.
/// Spec: RFC 9113 §4.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H2Frame {
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

impl H2Frame {
    pub fn new(
        frame_type: u8,
        flags: u8,
        stream_id: u32,
        payload: Vec<u8>,
    ) -> Result<Self, H2Error> {
        if stream_id & 0x8000_0000 != 0 || payload.len() > 0x00FF_FFFF {
            return Err(H2Error::InvalidStreamId);
        }
        Ok(Self {
            frame_type,
            flags,
            stream_id,
            payload,
        })
    }

    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 9);
        let len = u32::try_from(self.payload.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes()[1..]);
        out.push(self.frame_type);
        out.push(self.flags);
        out.extend_from_slice(&(self.stream_id & 0x7FFF_FFFF).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Validates frame-size and stream-id invariants from RFC 9113 §4.2 and §6.
    pub fn validate(&self, max_frame_size: usize) -> Result<(), H2Error> {
        if self.payload.len() > max_frame_size {
            return Err(H2Error::FrameTooLarge);
        }
        match self.frame_type {
            FRAME_DATA | FRAME_HEADERS | FRAME_PRIORITY | FRAME_RST_STREAM | FRAME_CONTINUATION
                if self.stream_id == 0 =>
            {
                Err(H2Error::InvalidFrameTypeForStreamZero)
            }
            FRAME_SETTINGS | FRAME_PING | FRAME_GOAWAY | FRAME_PRIORITY_UPDATE
                if self.stream_id != 0 =>
            {
                Err(H2Error::InvalidFrameForNonzeroStream)
            }
            FRAME_PRIORITY if self.payload.len() != 5 => Err(H2Error::InvalidPriority),
            FRAME_RST_STREAM if self.payload.len() != 4 => Err(H2Error::Truncated),
            FRAME_PING if self.payload.len() != 8 => Err(H2Error::Truncated),
            FRAME_WINDOW_UPDATE if self.payload.len() != 4 => Err(H2Error::Truncated),
            FRAME_SETTINGS if !self.payload.len().is_multiple_of(6) => {
                Err(H2Error::InvalidSettings)
            }
            FRAME_GOAWAY if self.payload.len() < 8 => Err(H2Error::Truncated),
            FRAME_PRIORITY_UPDATE if self.payload.len() < 4 => Err(H2Error::InvalidPriorityUpdate),
            FRAME_PUSH_PROMISE if self.payload.len() < 4 => Err(H2Error::Truncated),
            _ => Ok(()),
        }
    }
}

/// Incremental frame decoder.
#[derive(Debug, Clone)]
pub struct H2FrameDecoder {
    buffer: Vec<u8>,
    cursor: usize,
    max_frame_size: usize,
}
impl H2FrameDecoder {
    #[must_use]
    pub const fn new(max_frame_size: usize) -> Self {
        Self {
            buffer: Vec::new(),
            cursor: 0,
            max_frame_size,
        }
    }
    /// # Errors
    /// Returns frame syntax errors or length-limit violations.
    pub fn push(&mut self, input: &[u8]) -> Result<Vec<H2Frame>, H2Error> {
        self.buffer.extend_from_slice(input);
        let mut frames = Vec::new();
        loop {
            let remaining = self.buffer.len().saturating_sub(self.cursor);
            if remaining < 9 {
                break;
            }
            let len_bytes = self
                .buffer
                .get(self.cursor..self.cursor + 3)
                .ok_or(H2Error::Truncated)?;
            let len = (usize::from(len_bytes[0]) << 16)
                | (usize::from(len_bytes[1]) << 8)
                | usize::from(len_bytes[2]);
            if len > self.max_frame_size {
                return Err(H2Error::FrameTooLarge);
            }
            let total = len.saturating_add(9);
            if remaining < total {
                break;
            }
            let base = self.cursor;
            let frame_type = self
                .buffer
                .get(base + 3)
                .copied()
                .ok_or(H2Error::Truncated)?;
            let flags = self
                .buffer
                .get(base + 4)
                .copied()
                .ok_or(H2Error::Truncated)?;
            let stream_raw = u32::from_be_bytes([
                self.buffer.get(base + 5).copied().unwrap_or_default(),
                self.buffer.get(base + 6).copied().unwrap_or_default(),
                self.buffer.get(base + 7).copied().unwrap_or_default(),
                self.buffer.get(base + 8).copied().unwrap_or_default(),
            ]);
            let payload_end = base.saturating_add(total);
            let payload = self
                .buffer
                .get(base + 9..payload_end)
                .ok_or(H2Error::Truncated)?
                .to_vec();
            self.cursor = payload_end;
            let frame = H2Frame::new(frame_type, flags, stream_raw & 0x7FFF_FFFF, payload)?;
            frame.validate(self.max_frame_size)?;
            frames.push(frame);
        }
        if self.cursor > 0 {
            if self.cursor >= self.buffer.len() {
                self.buffer.clear();
            } else {
                drop(self.buffer.drain(..self.cursor));
            }
            self.cursor = 0;
        }
        if self.buffer.len() > self.max_frame_size.saturating_add(9) {
            return Err(H2Error::FrameTooLarge);
        }
        Ok(frames)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H2Role {
    Client,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    Idle,
    Open,
    HalfClosedRemote,
    HalfClosedLocal,
    Closed,
}

#[derive(Debug, Clone)]
struct StreamInfo {
    state: StreamState,
    local_window: i32,
    local_window_target: i32,
    local_consumed_since_growth: u64,
    remote_window: i32,
    /// Whether non-informational initial headers have been received from the peer.
    /// Any subsequent HEADERS frame on this stream must be trailers (RFC 9113 §8.1).
    received_final_headers: bool,
}

impl StreamInfo {
    fn new_with_remote(local_initial: i32, remote_initial: i32) -> Self {
        Self {
            state: StreamState::Idle,
            local_window: local_initial,
            local_window_target: local_initial,
            local_consumed_since_growth: 0,
            remote_window: remote_initial,
            received_final_headers: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H2Event {
    SettingsReceived,
    SettingsAck,
    Headers {
        stream_id: u32,
        fields: Vec<HpackField>,
        end_stream: bool,
        trailers: bool,
    },
    Data {
        stream_id: u32,
        data: Vec<u8>,
        end_stream: bool,
        /// Full wire payload length including padding — the amount deducted from
        /// flow-control windows (RFC 9113 §6.1). Pass this to
        /// [`H2Connection::release_incoming_data`] when the application has consumed
        /// the bytes; releasing the stripped data length would leak credit slowly.
        wire_len: u32,
    },
    Ping([u8; 8], bool),
    GoAway {
        last_stream_id: u32,
        error_code: u32,
        debug: Vec<u8>,
    },
    StreamReset {
        stream_id: u32,
        error_code: u32,
    },
    PriorityUpdate {
        stream_id: u32,
        priority: crate::h2::ExtensiblePriority,
    },
    WindowUpdate {
        stream_id: u32,
        increment: u32,
    },
}

/// RFC 9218 extensible priority (`urgency`, `incremental`) encoded as structured item.
/// Spec: RFC 9218 §4 (Priority Field Value) and §5 (PRIORITY_UPDATE Frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensiblePriority {
    pub urgency: u8,
    pub incremental: bool,
}
impl Default for ExtensiblePriority {
    fn default() -> Self {
        Self {
            urgency: 3,
            incremental: false,
        }
    }
}
impl ExtensiblePriority {
    #[must_use]
    pub const fn new(urgency: u8, incremental: bool) -> Option<Self> {
        if urgency > 7 {
            return None;
        }
        Some(Self {
            urgency,
            incremental,
        })
    }
    /// Serializes as an RFC 8941 sf-dictionary: `u=3` plus the bare boolean key
    /// `i` when incremental (a true boolean serializes without `=?1`).
    /// Spec: RFC 9218 §4, RFC 8941 §4.1.3/§3.1.2.
    #[must_use]
    pub fn serialize(self) -> String {
        if self.incremental {
            format!("u={}, i", self.urgency)
        } else {
            format!("u={}", self.urgency)
        }
    }
    /// Parses an RFC 8941 sf-dictionary priority value. Boolean `i` accepts the
    /// bare-key true form (`i`), explicit `i=?1`, or `i=?0`. Unknown keys are
    /// ignored per RFC 9218 §4 extensibility rules; a malformed `u` rejects.
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        let mut urgency = 3u8;
        let mut incremental = false;
        for item in input.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let (key, value) = match item.split_once('=') {
                Some((k, v)) => (k.trim(), Some(v.trim())),
                None => (item, None),
            };
            // RFC 9218 §2.1: a parameter with an invalid or out-of-range value
            // MUST be ignored — not fatal to the whole dictionary. The previous
            // implementation aborted the entire parse on the first malformed
            // member, discarding every valid sibling parameter with it.
            match key {
                "u" => {
                    if let Some(value) = value
                        && let Ok(parsed) = value.parse::<u8>()
                        && parsed <= 7
                    {
                        urgency = parsed;
                    }
                }
                "i" => {
                    match value {
                        None | Some("?1") => incremental = true,
                        Some("?0") => incremental = false,
                        // Wrong type (e.g. `i=2`) — ignored, previous value kept.
                        Some(_) => {}
                    }
                }
                // RFC 9218 §4: unknown keys MUST be ignored for extensibility.
                _ => {}
            }
        }
        Some(Self {
            urgency,
            incremental,
        })
    }
}

#[derive(Debug, Clone)]
struct PartialHeaders {
    stream_id: u32,
    end_stream: bool,
    trailers: bool,
    fragments: Vec<u8>,
}

/// HTTP/2 connection state machine. Safe for plaintext loopback tests and for use above TLS.
#[derive(Debug)]
pub struct H2Connection {
    role: H2Role,
    decoder: H2FrameDecoder,
    hpack_decoder: HpackDecoder,
    hpack_encoder: HpackEncoder,
    streams: HashMap<u32, StreamInfo>,
    partial: Option<PartialHeaders>,
    output: VecDeque<u8>,
    next_stream_id: u32,
    highest_remote_stream_id: u32,
    peer_settings_received: bool,
    peer_max_concurrent_streams: Option<u32>,
    goaway_last_stream_id: Option<u32>,
    preface_consumed: usize,
    pending_table_update: Vec<u8>,
    connection_local_window: i32,
    connection_local_window_target: i32,
    connection_consumed_since_growth: u64,
    local_initial_window: i32,
    auto_grow_receive_window: bool,
    connection_remote_window: i32,
    /// Peer's SETTINGS_INITIAL_WINDOW_SIZE for our sending direction.
    peer_initial_window: i32,
    max_remote_frame_size: usize,
}

impl H2Connection {
    #[must_use]
    pub fn new(role: H2Role) -> Self {
        Self::new_with_local_windows(
            role,
            DEFAULT_INITIAL_WINDOW_SIZE,
            DEFAULT_INITIAL_WINDOW_SIZE,
        )
    }

    /// Creates a client connection that advertises larger initial receive windows
    /// in its first flight (zero extra RTTs) and grows them dynamically up to
    /// `MAX_AUTO_WINDOW_SIZE` as data is consumed.
    ///
    /// Spec: RFC 9113 §6.5.2, §6.9.1.
    #[must_use]
    pub fn with_client_windows(initial_stream_window: i32, initial_conn_window: i32) -> Self {
        let stream_win =
            initial_stream_window.clamp(DEFAULT_INITIAL_WINDOW_SIZE, MAX_AUTO_WINDOW_SIZE);
        let conn_win = initial_conn_window.clamp(stream_win, MAX_AUTO_WINDOW_SIZE);
        Self::new_with_local_windows(H2Role::Client, stream_win, conn_win)
    }

    fn new_with_local_windows(
        role: H2Role,
        initial_stream_window: i32,
        initial_conn_window: i32,
    ) -> Self {
        let mut output = VecDeque::new();
        if role == H2Role::Client {
            output.extend(CLIENT_PREFACE);
        }
        let mut connection = Self {
            role,
            decoder: H2FrameDecoder::new(MAX_FRAME_SIZE_DEFAULT as usize),
            hpack_decoder: HpackDecoder::default(),
            hpack_encoder: HpackEncoder::default(),
            streams: HashMap::new(),
            partial: None,
            output,
            next_stream_id: if role == H2Role::Client { 1 } else { 2 },
            highest_remote_stream_id: 0,
            peer_settings_received: false,
            peer_max_concurrent_streams: None,
            goaway_last_stream_id: None,
            preface_consumed: 0,
            pending_table_update: Vec::new(),
            connection_local_window: initial_conn_window,
            connection_local_window_target: initial_conn_window,
            connection_consumed_since_growth: 0,
            local_initial_window: initial_stream_window,
            auto_grow_receive_window: role == H2Role::Client,
            connection_remote_window: DEFAULT_INITIAL_WINDOW_SIZE,
            peer_initial_window: DEFAULT_INITIAL_WINDOW_SIZE,
            max_remote_frame_size: MAX_FRAME_SIZE_DEFAULT as usize,
        };
        let advertised_stream =
            u32::try_from(initial_stream_window).unwrap_or(DEFAULT_INITIAL_WINDOW_SIZE as u32);
        // Spec: RFC 9113 §6.5.2 — clients that do not process PUSH_PROMISE
        // advertise SETTINGS_ENABLE_PUSH (0x2) = 0 in their initial SETTINGS.
        if role == H2Role::Client {
            connection.send_settings(&[
                (0x1, 4096),
                (0x2, 0),
                (0x3, 128),
                (0x4, advertised_stream),
                (0x6, MAX_FRAME_SIZE_DEFAULT),
            ]);
            if let Some(conn_delta) = initial_conn_window
                .checked_sub(DEFAULT_INITIAL_WINDOW_SIZE)
                .filter(|&d| d > 0)
                && let Ok(inc) = u32::try_from(conn_delta)
            {
                connection.queue_frame(FRAME_WINDOW_UPDATE, 0, 0, inc.to_be_bytes().to_vec());
            }
        } else {
            connection.send_settings(&[
                (0x1, 4096),
                (0x3, 128),
                (0x4, advertised_stream),
                (0x6, MAX_FRAME_SIZE_DEFAULT),
            ]);
        }
        connection
    }

    /// Current connection receive-window target in bytes.
    #[must_use]
    pub const fn local_connection_window_target(&self) -> i32 {
        self.connection_local_window_target
    }

    /// Current receive-window target for `stream_id` in bytes, if open.
    #[must_use]
    pub fn local_stream_window_target(&self, stream_id: u32) -> Option<i32> {
        self.streams.get(&stream_id).map(|s| s.local_window_target)
    }

    #[must_use]
    pub fn take_output(&mut self) -> Vec<u8> {
        self.output.drain(..).collect()
    }

    pub fn send_settings(&mut self, settings: &[(u16, u32)]) {
        let mut payload = Vec::with_capacity(settings.len() * 6);
        for (id, value) in settings {
            payload.extend_from_slice(&id.to_be_bytes());
            payload.extend_from_slice(&value.to_be_bytes());
        }
        self.queue_frame(FRAME_SETTINGS, 0, 0, payload);
    }

    /// Sends a connection-level `PING` frame (RFC 9113 §6.7).
    pub fn send_ping(&mut self, opaque: [u8; 8]) {
        self.queue_frame(FRAME_PING, 0, 0, opaque.to_vec());
    }

    /// Sends a connection-level `GOAWAY` frame (RFC 9113 §6.8).
    pub fn send_goaway(&mut self, last_stream_id: u32, error_code: u32, debug: &[u8]) {
        let mut payload = Vec::with_capacity(8 + debug.len());
        payload.extend_from_slice(&(last_stream_id & 0x7FFF_FFFF).to_be_bytes());
        payload.extend_from_slice(&error_code.to_be_bytes());
        payload.extend_from_slice(debug);
        self.queue_frame(FRAME_GOAWAY, 0, 0, payload);
    }

    /// Peer's advertised `SETTINGS_MAX_CONCURRENT_STREAMS` (`0x3`), if received.
    #[must_use]
    pub const fn peer_max_concurrent_streams(&self) -> Option<u32> {
        self.peer_max_concurrent_streams
    }

    /// Lowest `last_stream_id` received in a peer `GOAWAY` frame, if any.
    #[must_use]
    pub const fn goaway_last_stream_id(&self) -> Option<u32> {
        self.goaway_last_stream_id
    }

    /// Whether the peer's initial `SETTINGS` frame has been received.
    #[must_use]
    pub const fn has_received_peer_settings(&self) -> bool {
        self.peer_settings_received
    }

    /// Count of streams currently consuming concurrency budget (`Open` or half-closed).
    #[must_use]
    pub fn active_stream_count(&self) -> usize {
        self.streams
            .values()
            .filter(|s| {
                matches!(
                    s.state,
                    StreamState::Open
                        | StreamState::HalfClosedLocal
                        | StreamState::HalfClosedRemote
                )
            })
            .count()
    }

    /// Whether a new locally-initiated stream can be opened without violating
    /// `GOAWAY`, `local_cap`, `SETTINGS_MAX_CONCURRENT_STREAMS`, or stream-id space.
    #[must_use]
    pub fn can_open_stream(&self, local_cap: usize) -> bool {
        if self.goaway_last_stream_id.is_some() || self.next_stream_id > 0x7FFF_FFFD {
            return false;
        }
        let peer_cap = self
            .peer_max_concurrent_streams
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(usize::MAX);
        self.active_stream_count() < local_cap.min(peer_cap)
    }

    /// Header blocks this endpoint sends: clients send requests, servers responses.
    fn send_header_kind(&self) -> HeaderKind {
        match self.role {
            H2Role::Client => HeaderKind::Request,
            H2Role::Server => HeaderKind::Response,
        }
    }

    /// Header blocks this endpoint receives: clients receive responses, servers requests.
    fn receive_header_kind(&self) -> HeaderKind {
        match self.role {
            H2Role::Client => HeaderKind::Response,
            H2Role::Server => HeaderKind::Request,
        }
    }

    /// Starts a request or response stream by HPACK-encoding validated headers.
    ///
    /// Pseudo-header ordering and forbidden connection-specific fields are enforced.
    /// RFC 8441 Extended CONNECT is represented by the optional `:protocol` pseudo-header.
    pub fn send_headers(
        &mut self,
        stream_id: u32,
        mut fields: Vec<HpackField>,
        end_stream: bool,
        trailers: bool,
    ) -> Result<(), H2Error> {
        validate_h2_headers(&mut fields, trailers, self.send_header_kind())?;
        let mut block = std::mem::take(&mut self.pending_table_update);
        block.extend_from_slice(&self.hpack_encoder.encode(&fields));
        // RFC 9113 §6.2/§6.10: END_HEADERS (0x4) is set on the HEADERS frame only
        // when the entire header block fits in it; otherwise the block continues in
        // CONTINUATION frames and END_HEADERS is set on the final one only.
        let max_chunk = self.max_remote_frame_size.max(1);
        let chunk_count = block.len().div_ceil(max_chunk).max(1);
        let end_stream_flag = u8::from(end_stream);
        for (index, chunk) in block.chunks(max_chunk).enumerate() {
            let last = index.saturating_add(1) == chunk_count;
            let end_headers = if last { 0x4 } else { 0 };
            if index == 0 {
                self.queue_frame(
                    FRAME_HEADERS,
                    end_stream_flag | end_headers,
                    stream_id,
                    chunk.to_vec(),
                );
            } else {
                self.queue_frame(FRAME_CONTINUATION, end_headers, stream_id, chunk.to_vec());
            }
        }
        let local_initial = self.local_initial_window;
        let remote_initial = self.peer_initial_window;
        let stream = self
            .streams
            .entry(stream_id)
            .or_insert_with(|| StreamInfo::new_with_remote(local_initial, remote_initial));
        stream.state = match (stream.state, end_stream) {
            (StreamState::Idle | StreamState::Open, true) => StreamState::HalfClosedLocal,
            (StreamState::Idle | StreamState::Open, false) => StreamState::Open,
            (StreamState::HalfClosedRemote, true) => StreamState::Closed,
            (state, _) => state,
        };
        Ok(())
    }

    /// Allocates and starts a client/server-initiated stream.
    /// # Errors
    /// Returns stream allocation or header validation errors.
    pub fn start_stream(
        &mut self,
        fields: Vec<HpackField>,
        end_stream: bool,
    ) -> Result<u32, H2Error> {
        if self.goaway_last_stream_id.is_some() {
            return Err(H2Error::GoAwayReceived);
        }
        let id = self.next_stream_id;
        if id & 0x8000_0000 != 0 {
            return Err(H2Error::InvalidStreamId);
        }
        self.next_stream_id = self
            .next_stream_id
            .checked_add(2)
            .ok_or(H2Error::InvalidStreamId)?;
        self.send_headers(id, fields, end_stream, false)?;
        Ok(id)
    }

    /// Sends `RST_STREAM` for `stream_id` and transitions it to `Closed`.
    ///
    /// Spec: RFC 9113 §6.4 (`RST_STREAM`).
    ///
    /// # Errors
    /// Returns [`H2Error::InvalidStreamId`] for stream 0 or [`H2Error::UnknownStream`]
    /// if `stream_id` has not been opened.
    pub fn reset_stream(&mut self, stream_id: u32, error_code: u32) -> Result<(), H2Error> {
        if stream_id == 0 {
            return Err(H2Error::InvalidStreamId);
        }
        let stream = self
            .streams
            .get_mut(&stream_id)
            .ok_or(H2Error::UnknownStream)?;
        stream.state = StreamState::Closed;
        self.queue_frame(
            FRAME_RST_STREAM,
            0,
            stream_id,
            error_code.to_be_bytes().to_vec(),
        );
        Ok(())
    }

    /// Sends DATA respecting stream and connection flow-control windows.
    /// # Errors
    /// Returns flow-control or stream-state errors.
    pub fn send_data(
        &mut self,
        stream_id: u32,
        data: &[u8],
        end_stream: bool,
    ) -> Result<(), H2Error> {
        let stream = self
            .streams
            .get_mut(&stream_id)
            .ok_or(H2Error::UnknownStream)?;
        if matches!(
            stream.state,
            StreamState::Closed | StreamState::HalfClosedLocal
        ) {
            return Err(H2Error::StreamClosed);
        }
        let len = i32::try_from(data.len()).map_err(|_| H2Error::FlowControlViolation)?;
        // RFC 9113 §6.9.1: a zero-length DATA frame with END_STREAM may be sent
        // even when no flow-control window space is available (including a
        // negative stream window after a SETTINGS_INITIAL_WINDOW_SIZE change).
        if len > 0 && (len > stream.remote_window || len > self.connection_remote_window) {
            return Err(H2Error::FlowControlViolation);
        }
        stream.remote_window -= len;
        self.connection_remote_window -= len;
        if end_stream {
            stream.state = match stream.state {
                StreamState::HalfClosedRemote => StreamState::Closed,
                _ => StreamState::HalfClosedLocal,
            };
        }
        // RFC 9113 §6.1 + §4.2: DATA payloads are chunked to the peer's
        // SETTINGS_MAX_FRAME_SIZE. Previously one frame carried the entire write,
        // and peers correctly enforcing the limit would reset the connection.
        let max_chunk = self.max_remote_frame_size.max(1);
        if data.is_empty() {
            self.queue_frame(FRAME_DATA, u8::from(end_stream), stream_id, Vec::new());
        } else {
            let mut chunks = data.chunks(max_chunk).peekable();
            while let Some(chunk) = chunks.next() {
                let last = chunks.peek().is_none();
                let flags = u8::from(end_stream && last);
                self.queue_frame(FRAME_DATA, flags, stream_id, chunk.to_vec());
            }
        }
        Ok(())
    }

    /// Sends as many bytes of `data` as currently fit in the peer's stream and
    /// connection flow-control windows (RFC 9113 §6.9), returning the byte count
    /// queued. Sets `END_STREAM` only when `end_stream_if_complete` is true and
    /// the entire slice was sent (including an empty slice).
    ///
    /// # Errors
    /// Returns [`H2Error::UnknownStream`] or [`H2Error::StreamClosed`] if the
    /// stream cannot carry outbound data.
    pub fn send_data_partial(
        &mut self,
        stream_id: u32,
        data: &[u8],
        end_stream_if_complete: bool,
    ) -> Result<usize, H2Error> {
        let stream = self.streams.get(&stream_id).ok_or(H2Error::UnknownStream)?;
        if matches!(
            stream.state,
            StreamState::Closed | StreamState::HalfClosedLocal
        ) {
            return Err(H2Error::StreamClosed);
        }
        if data.is_empty() {
            if end_stream_if_complete {
                self.send_data(stream_id, &[], true)?;
            }
            return Ok(0);
        }
        let available = stream
            .remote_window
            .min(self.connection_remote_window)
            .max(0);
        let avail_usize = usize::try_from(available).unwrap_or(0);
        if avail_usize == 0 {
            return Ok(0);
        }
        let send_len = data.len().min(avail_usize);
        let is_end = end_stream_if_complete && send_len == data.len();
        self.send_data(stream_id, &data[..send_len], is_end)?;
        Ok(send_len)
    }

    /// Sends a PRIORITY_UPDATE frame. RFC 9218 §7.2: the Prioritized Element ID
    /// must be a valid client- or server-initiated stream (never zero).
    ///
    /// # Errors
    /// Returns [`H2Error::InvalidPriorityUpdate`] for a zero or out-of-range id.
    pub fn send_priority_update(
        &mut self,
        stream_id: u32,
        priority: ExtensiblePriority,
    ) -> Result<(), H2Error> {
        if stream_id == 0 || stream_id & 0x8000_0000 != 0 {
            return Err(H2Error::InvalidPriorityUpdate);
        }
        let mut payload = Vec::new();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        payload.extend_from_slice(priority.serialize().as_bytes());
        // RFC 9218 §5: PRIORITY_UPDATE is a connection-level frame sent on stream
        // zero; the prioritized stream ID lives in the payload, not the header.
        self.queue_frame(FRAME_PRIORITY_UPDATE, 0, 0, payload);
        Ok(())
    }

    fn queue_frame(&mut self, frame_type: u8, flags: u8, stream_id: u32, payload: Vec<u8>) {
        if let Ok(frame) = H2Frame::new(frame_type, flags, stream_id, payload) {
            self.output.extend(frame.serialize());
        }
    }

    /// Feeds transport bytes and returns semantic events.
    /// # Errors
    /// Returns connection-level protocol, HPACK, frame, flow-control, or state errors.
    pub fn receive(&mut self, input: &[u8]) -> Result<Vec<H2Event>, H2Error> {
        let mut input = input;
        if self.role == H2Role::Server && self.preface_consumed < CLIENT_PREFACE.len() {
            let mut consumed_now = 0usize;
            while consumed_now < input.len() && self.preface_consumed < CLIENT_PREFACE.len() {
                let expected = CLIENT_PREFACE
                    .get(self.preface_consumed)
                    .copied()
                    .unwrap_or_default();
                if input.get(consumed_now).copied().unwrap_or_default() != expected {
                    return Err(H2Error::InvalidHeaderBlock);
                }
                self.preface_consumed += 1;
                consumed_now += 1;
            }
            input = input.get(consumed_now..).unwrap_or_default();
            if input.is_empty() {
                return Ok(Vec::new());
            }
        }
        let frames = self.decoder.push(input)?;
        let mut events = Vec::new();
        for frame in frames {
            self.process_frame(frame, &mut events)?;
        }
        Ok(events)
    }

    fn process_frame(&mut self, frame: H2Frame, events: &mut Vec<H2Event>) -> Result<(), H2Error> {
        // RFC 9113 §3.5: the first frame of a connection MUST be SETTINGS — for
        // the server this follows the client preface; for the client it is the
        // server's first transmission. Peers opening with any other frame type
        // are non-conformant and the connection is unrecoverable.
        if !self.peer_settings_received && frame.frame_type != FRAME_SETTINGS {
            return Err(H2Error::MissingSettingsPreface);
        }
        if self.partial.is_some() && frame.frame_type != FRAME_CONTINUATION {
            return Err(H2Error::ContinuationExpected);
        }
        match frame.frame_type {
            FRAME_SETTINGS => self.process_settings(&frame, events),
            FRAME_PING => self.process_ping(&frame, events),
            FRAME_HEADERS => self.process_headers(&frame, events),
            FRAME_CONTINUATION => self.process_continuation(&frame, events),
            FRAME_DATA => self.process_data(&frame, events),
            FRAME_RST_STREAM => {
                // RFC 9113 §6.4: RST_STREAM for an idle stream is a connection
                // error of type PROTOCOL_ERROR.
                let Some(stream) = self.streams.get_mut(&frame.stream_id) else {
                    return Err(H2Error::UnknownStream);
                };
                stream.state = StreamState::Closed;
                events.push(H2Event::StreamReset {
                    stream_id: frame.stream_id,
                    error_code: read_u32(&frame.payload, 0)?,
                });
                Ok(())
            }
            FRAME_GOAWAY => {
                let last_stream_id = read_u32(&frame.payload, 0)? & 0x7FFF_FFFF;
                self.goaway_last_stream_id = Some(
                    self.goaway_last_stream_id
                        .map_or(last_stream_id, |prev| prev.min(last_stream_id)),
                );
                events.push(H2Event::GoAway {
                    last_stream_id,
                    error_code: read_u32(&frame.payload, 4)?,
                    debug: frame.payload.get(8..).unwrap_or_default().to_vec(),
                });
                Ok(())
            }
            FRAME_WINDOW_UPDATE => {
                if frame.stream_id != 0 && !self.streams.contains_key(&frame.stream_id) {
                    // RFC 9113 §5.1/§6.9: WINDOW_UPDATE on an idle stream is a
                    // connection error of type PROTOCOL_ERROR.
                    return Err(H2Error::UnknownStream);
                }
                self.process_window_update(&frame, events)
            }
            FRAME_PRIORITY_UPDATE => self.process_priority_update(&frame, events),
            FRAME_PRIORITY => {
                // RFC 9113 §6.3 (retained from RFC 7540 §5.3.1): a stream cannot
                // depend on itself.
                let dependency = read_u32(&frame.payload, 0)? & 0x7FFF_FFFF;
                if dependency == frame.stream_id {
                    return Err(H2Error::InvalidPriority);
                }
                Ok(())
            }
            FRAME_PUSH_PROMISE => {
                // This implementation never enables server push (clients send
                // SETTINGS_ENABLE_PUSH=0), and clients cannot send PUSH_PROMISE
                // (RFC 9113 §6.6/§8.4).
                Err(H2Error::PushPromiseForbidden)
            }
            _ => Ok(()),
        }
    }

    fn process_settings(
        &mut self,
        frame: &H2Frame,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        if frame.flags & 1 != 0 {
            if !frame.payload.is_empty() {
                return Err(H2Error::InvalidSettings);
            }
            events.push(H2Event::SettingsAck);
            return Ok(());
        }
        for chunk in frame.payload.as_chunks::<6>().0 {
            let id = u16::from_be_bytes([
                chunk.first().copied().unwrap_or_default(),
                chunk.get(1).copied().unwrap_or_default(),
            ]);
            let value = u32::from_be_bytes([
                chunk.get(2).copied().unwrap_or_default(),
                chunk.get(3).copied().unwrap_or_default(),
                chunk.get(4).copied().unwrap_or_default(),
                chunk.get(5).copied().unwrap_or_default(),
            ]);
            match id {
                // SETTINGS_HEADER_TABLE_SIZE
                0x1 => {
                    if value as usize != 4096 {
                        self.pending_table_update =
                            self.hpack_encoder.set_table_size(value as usize);
                    }
                }
                // SETTINGS_ENABLE_PUSH: only 0 or 1; a server MUST NOT set 1
                // and a client treats receipt of 1 as PROTOCOL_ERROR.
                0x2 => {
                    if value > 1 || (self.role == H2Role::Client && value == 1) {
                        return Err(H2Error::InvalidSettings);
                    }
                }
                // SETTINGS_MAX_CONCURRENT_STREAMS (RFC 9113 §6.5.2)
                0x3 => {
                    self.peer_max_concurrent_streams = Some(value);
                }
                // SETTINGS_INITIAL_WINDOW_SIZE: > 2^31-1 is FLOW_CONTROL_ERROR;
                // adjust existing streams by the difference (RFC 9113 §6.9.2).
                0x4 => {
                    if value > i32::MAX as u32 {
                        return Err(H2Error::FlowControlViolation);
                    }
                    let new_initial =
                        i32::try_from(value).map_err(|_| H2Error::FlowControlViolation)?;
                    let delta = new_initial
                        .checked_sub(self.peer_initial_window)
                        .ok_or(H2Error::FlowControlViolation)?;
                    if delta != 0 {
                        for stream in self.streams.values_mut() {
                            if matches!(
                                stream.state,
                                StreamState::Open | StreamState::HalfClosedRemote
                            ) {
                                stream.remote_window = stream
                                    .remote_window
                                    .checked_add(delta)
                                    .ok_or(H2Error::FlowControlViolation)?;
                            }
                        }
                        self.peer_initial_window = new_initial;
                    }
                }
                // SETTINGS_MAX_FRAME_SIZE
                0x5 => {
                    if !(16_384..=16_777_215).contains(&value) {
                        return Err(H2Error::InvalidSettings);
                    }
                    self.max_remote_frame_size = value as usize;
                }
                // SETTINGS_MAX_HEADER_LIST_SIZE is advisory; no frame-size effect.
                0x6 => {}
                // SETTINGS_ENABLE_CONNECT_PROTOCOL is boolean (RFC 8441 §3).
                0x8 if value > 1 => return Err(H2Error::InvalidSettings),
                0x8 => {}
                _ => {}
            }
        }
        self.peer_settings_received = true;
        self.queue_frame(FRAME_SETTINGS, 1, 0, Vec::new());
        events.push(H2Event::SettingsReceived);
        Ok(())
    }

    fn process_ping(&mut self, frame: &H2Frame, events: &mut Vec<H2Event>) -> Result<(), H2Error> {
        let mut opaque = [0u8; 8];
        opaque.copy_from_slice(frame.payload.get(..8).ok_or(H2Error::Truncated)?);
        if frame.flags & 1 == 0 {
            self.queue_frame(FRAME_PING, 1, 0, opaque.to_vec());
        }
        events.push(H2Event::Ping(opaque, frame.flags & 1 != 0));
        Ok(())
    }

    fn process_headers(
        &mut self,
        frame: &H2Frame,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        let end_stream = frame.flags & 1 != 0;
        let end_headers = frame.flags & 4 != 0;
        let padded = frame.flags & 8 != 0;
        let priority = frame.flags & 0x20 != 0;
        let mut payload = frame.payload.as_slice();
        if padded {
            let pad = usize::from(*payload.first().ok_or(H2Error::InvalidPadding)?);
            if pad >= payload.len() {
                return Err(H2Error::InvalidPadding);
            }
            payload = payload
                .get(1..payload.len().saturating_sub(pad))
                .ok_or(H2Error::InvalidPadding)?;
        }
        if priority {
            if payload.len() < 5 {
                return Err(H2Error::InvalidPriority);
            }
            let dependency = read_u32(payload, 0)? & 0x7FFF_FFFF;
            if dependency == frame.stream_id {
                return Err(H2Error::InvalidPriority);
            }
            payload = payload.get(5..).ok_or(H2Error::InvalidPriority)?;
        }
        let trailers = self
            .streams
            .get(&frame.stream_id)
            .is_some_and(|s| s.received_final_headers);
        if end_headers {
            self.finish_header_block(frame.stream_id, payload, end_stream, trailers, events)
        } else {
            // RFC 9113 §4.2: the only size bound is SETTINGS_MAX_FRAME_SIZE,
            // enforced when the frame is decoded. Accumulated header blocks are
            // not feature-capped — a legal block may span many max-size frames.
            self.partial = Some(PartialHeaders {
                stream_id: frame.stream_id,
                end_stream,
                trailers,
                fragments: payload.to_vec(),
            });
            Ok(())
        }
    }

    fn process_continuation(
        &mut self,
        frame: &H2Frame,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        let Some(mut partial) = self.partial.take() else {
            return Err(H2Error::UnexpectedContinuation);
        };
        if frame.stream_id != partial.stream_id {
            return Err(H2Error::UnexpectedContinuation);
        }
        partial.fragments.extend_from_slice(&frame.payload);
        if frame.flags & 4 != 0 {
            self.finish_header_block(
                partial.stream_id,
                &partial.fragments,
                partial.end_stream,
                partial.trailers,
                events,
            )
        } else {
            self.partial = Some(partial);
            Ok(())
        }
    }

    fn finish_header_block(
        &mut self,
        stream_id: u32,
        block: &[u8],
        end_stream: bool,
        trailers: bool,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        // RFC 9113 §5.1: HEADERS on a Closed or HalfClosedRemote stream is a
        // stream-closed protocol error.
        if self.streams.get(&stream_id).is_some_and(|existing| {
            matches!(
                existing.state,
                StreamState::Closed | StreamState::HalfClosedRemote
            )
        }) {
            return Err(H2Error::StreamClosed);
        }
        // RFC 9113 §8.1: a trailer header block MUST carry END_STREAM.
        if trailers && !end_stream {
            return Err(H2Error::InvalidHeaderBlock);
        }
        let mut fields = self.hpack_decoder.decode(block).map_err(|err| match err {
            HpackError::InvalidIndex
            | HpackError::InvalidHuffman
            | HpackError::InvalidTableSizeUpdate
            | HpackError::IntegerOverflow
            | HpackError::LengthOverflow
            | HpackError::Truncated => H2Error::InvalidHeaderBlock,
        })?;
        validate_h2_headers(&mut fields, trailers, self.receive_header_kind())?;
        // RFC 9113 §5.1.1: stream identifier parity is role-fixed — clients
        // initiate odd-numbered streams, servers initiate even-numbered ones.
        // A NEW stream of the wrong parity is a protocol error. (Streams the
        // local endpoint initiated already exist in the map, so response
        // HEADERS on client-odd ids do not trip this check.)
        if !self.streams.contains_key(&stream_id) {
            let peer_initiated_parity_ok = match self.role {
                H2Role::Server => stream_id % 2 == 1,
                H2Role::Client => stream_id.is_multiple_of(2),
            };
            if !peer_initiated_parity_ok {
                return Err(H2Error::InvalidStreamParity);
            }
            // RFC 9113 §5.1.1: newly initiated stream identifiers must be
            // strictly greater than any previously opened peer stream.
            if stream_id <= self.highest_remote_stream_id {
                return Err(H2Error::InvalidStreamId);
            }
            self.highest_remote_stream_id = stream_id;
        }
        let is_informational = !trailers
            && self.receive_header_kind() == HeaderKind::Response
            && field_value(&fields, b":status").is_some_and(|s| s.first() == Some(&b'1'));
        // RFC 9113 §8.1: informational 1xx responses MUST NOT carry END_STREAM.
        if is_informational && end_stream {
            return Err(H2Error::InvalidHeaderBlock);
        }
        let local_initial = self.local_initial_window;
        let remote_initial = self.peer_initial_window;
        let stream = self
            .streams
            .entry(stream_id)
            .or_insert_with(|| StreamInfo::new_with_remote(local_initial, remote_initial));
        if !trailers && !is_informational {
            stream.received_final_headers = true;
        }
        stream.state = match (stream.state, end_stream) {
            (StreamState::Idle | StreamState::Open, true) => StreamState::HalfClosedRemote,
            (StreamState::Idle | StreamState::Open, false) => StreamState::Open,
            (StreamState::HalfClosedLocal, true) => StreamState::Closed,
            (StreamState::HalfClosedLocal, false) => StreamState::HalfClosedLocal,
            (state, _) => state,
        };
        events.push(H2Event::Headers {
            stream_id,
            fields,
            end_stream,
            trailers,
        });
        Ok(())
    }

    fn process_data(&mut self, frame: &H2Frame, events: &mut Vec<H2Event>) -> Result<(), H2Error> {
        // RFC 9113 §6.1: "The entire DATA frame payload is included in flow control,
        // including the Pad Length and Padding fields if present." Accounting must
        // therefore use the wire payload length before padding is stripped.
        let accounted_len =
            i32::try_from(frame.payload.len()).map_err(|_| H2Error::FlowControlViolation)?;
        let mut payload = frame.payload.as_slice();
        if frame.flags & 8 != 0 {
            let pad = usize::from(*payload.first().ok_or(H2Error::InvalidPadding)?);
            if pad >= payload.len() {
                return Err(H2Error::InvalidPadding);
            }
            payload = payload
                .get(1..payload.len().saturating_sub(pad))
                .ok_or(H2Error::InvalidPadding)?;
        }
        if accounted_len > self.connection_local_window {
            return Err(H2Error::FlowControlViolation);
        }
        let stream = self
            .streams
            .get_mut(&frame.stream_id)
            .ok_or(H2Error::UnknownStream)?;
        // RFC 9113 §5.1 half-closed (remote): the peer already sent END_STREAM —
        // further DATA on this stream is a stream-closed error, not valid input.
        if matches!(
            stream.state,
            StreamState::Closed | StreamState::HalfClosedRemote
        ) {
            return Err(H2Error::StreamClosed);
        }
        if accounted_len > stream.local_window {
            return Err(H2Error::FlowControlViolation);
        }
        self.connection_local_window -= accounted_len;
        stream.local_window -= accounted_len;
        let end_stream = frame.flags & 1 != 0;
        if end_stream {
            stream.state = match stream.state {
                StreamState::HalfClosedLocal => StreamState::Closed,
                _ => StreamState::HalfClosedRemote,
            };
        }
        // Flow-control credit is deliberately NOT restored here: windows shrink until
        // the application consumes bytes and calls `release_incoming_data`. Anything
        // less would silently neutralize backpressure — the exact bug RFC 9113 §5.2
        // warns about when flow control is treated as decoration.
        events.push(H2Event::Data {
            stream_id: frame.stream_id,
            data: payload.to_vec(),
            end_stream,
            wire_len: u32::try_from(frame.payload.len()).unwrap_or(0),
        });
        Ok(())
    }

    /// Releases receive-window credit after the application has consumed
    /// `byte_count` bytes of stream data, emitting the WINDOW_UPDATE frames that
    /// re-open the peer's send window. This is the honest half of RFC 9113 §6.9
    /// backpressure: credit returns only when memory is actually reclaimed.
    ///
    /// # Errors
    /// Returns errors for unknown streams or out-of-range counts.
    pub fn release_incoming_data(
        &mut self,
        stream_id: u32,
        byte_count: u32,
    ) -> Result<(), H2Error> {
        if byte_count == 0 || byte_count > 0x7FFF_FFFF {
            return Err(H2Error::InvalidWindowIncrement);
        }
        let increment = i32::try_from(byte_count).map_err(|_| H2Error::FlowControlViolation)?;
        let mut conn_growth = 0i32;
        if self.auto_grow_receive_window {
            self.connection_consumed_since_growth = self
                .connection_consumed_since_growth
                .saturating_add(u64::from(byte_count));
            let target = u64::try_from(self.connection_local_window_target.max(1)).unwrap_or(1);
            if self.connection_local_window_target < MAX_AUTO_WINDOW_SIZE
                && self.connection_consumed_since_growth >= target
            {
                let headroom = MAX_AUTO_WINDOW_SIZE - self.connection_local_window_target;
                let max_inc = i32::MAX
                    .saturating_sub(self.connection_local_window.saturating_add(increment))
                    .max(0);
                conn_growth = self
                    .connection_local_window_target
                    .min(headroom)
                    .min(max_inc);
                self.connection_local_window_target = self
                    .connection_local_window_target
                    .saturating_add(conn_growth);
                self.connection_consumed_since_growth = 0;
            }
        }
        let conn_update = increment.saturating_add(conn_growth);
        self.connection_local_window = self.connection_local_window.saturating_add(conn_update);
        if let Ok(wire_inc) = u32::try_from(conn_update)
            && wire_inc > 0
        {
            self.queue_frame(FRAME_WINDOW_UPDATE, 0, 0, wire_inc.to_be_bytes().to_vec());
        }
        // RFC 9113 §5.1 / §6.9: only emit a stream-level WINDOW_UPDATE while
        // the stream can still receive DATA; sending it after END_STREAM on a
        // closed stream causes strict peers to tear down the connection.
        if let Some(stream) = self.streams.get_mut(&stream_id)
            && !matches!(
                stream.state,
                StreamState::Closed | StreamState::HalfClosedRemote
            )
        {
            let mut stream_growth = 0i32;
            if self.auto_grow_receive_window {
                stream.local_consumed_since_growth = stream
                    .local_consumed_since_growth
                    .saturating_add(u64::from(byte_count));
                let target = u64::try_from(stream.local_window_target.max(1)).unwrap_or(1);
                if stream.local_window_target < MAX_AUTO_WINDOW_SIZE
                    && stream.local_consumed_since_growth >= target
                {
                    let headroom = MAX_AUTO_WINDOW_SIZE - stream.local_window_target;
                    let max_inc = i32::MAX
                        .saturating_sub(stream.local_window.saturating_add(increment))
                        .max(0);
                    stream_growth = stream.local_window_target.min(headroom).min(max_inc);
                    stream.local_window_target =
                        stream.local_window_target.saturating_add(stream_growth);
                    stream.local_consumed_since_growth = 0;
                }
            }
            let stream_update = increment.saturating_add(stream_growth);
            stream.local_window = stream.local_window.saturating_add(stream_update);
            if let Ok(wire_inc) = u32::try_from(stream_update)
                && wire_inc > 0
            {
                self.queue_frame(
                    FRAME_WINDOW_UPDATE,
                    0,
                    stream_id,
                    wire_inc.to_be_bytes().to_vec(),
                );
            }
        }
        Ok(())
    }

    fn process_window_update(
        &mut self,
        frame: &H2Frame,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        let increment = read_u32(&frame.payload, 0)? & 0x7FFF_FFFF;
        if increment == 0 {
            return Err(H2Error::InvalidWindowIncrement);
        }
        if frame.stream_id == 0 {
            self.connection_remote_window = self
                .connection_remote_window
                .checked_add(i32::try_from(increment).map_err(|_| H2Error::FlowControlViolation)?)
                .ok_or(H2Error::FlowControlViolation)?;
        } else if let Some(stream) = self.streams.get_mut(&frame.stream_id) {
            stream.remote_window = stream
                .remote_window
                .checked_add(i32::try_from(increment).map_err(|_| H2Error::FlowControlViolation)?)
                .ok_or(H2Error::FlowControlViolation)?;
        }
        events.push(H2Event::WindowUpdate {
            stream_id: frame.stream_id,
            increment,
        });
        Ok(())
    }

    fn process_priority_update(
        &mut self,
        frame: &H2Frame,
        events: &mut Vec<H2Event>,
    ) -> Result<(), H2Error> {
        let prioritized = read_u32(&frame.payload, 0)? & 0x7FFF_FFFF;
        if prioritized == 0 {
            // RFC 9218 §7.2: Prioritized Element ID 0 is PROTOCOL_ERROR.
            return Err(H2Error::InvalidPriorityUpdate);
        }
        let text = std::str::from_utf8(frame.payload.get(4..).unwrap_or_default())
            .map_err(|_| H2Error::InvalidPriorityUpdate)?;
        let priority = ExtensiblePriority::parse(text).ok_or(H2Error::InvalidPriorityUpdate)?;
        events.push(H2Event::PriorityUpdate {
            stream_id: prioritized,
            priority,
        });
        Ok(())
    }
}

fn read_u32(input: &[u8], offset: usize) -> Result<u32, H2Error> {
    let b = input
        .get(offset..offset.saturating_add(4))
        .ok_or(H2Error::Truncated)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Whether a header block is a request or a response — pseudo-header rules
/// differ fundamentally between the two (RFC 9113 §8.3.1 vs §8.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderKind {
    Request,
    Response,
}

fn field_value<'a>(fields: &'a [HpackField], name: &[u8]) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|f| f.name.as_slice() == name)
        .map(|f| f.value.as_slice())
}

/// RFC 9113 §8.2.1 field value character validation: forbids NUL, CR, LF,
/// other C0 controls except HTAB, DEL, and leading/trailing SP or HTAB.
fn is_valid_h2_field_value(value: &[u8]) -> bool {
    if value.first().is_some_and(|&b| b == b' ' || b == b'\t')
        || value.last().is_some_and(|&b| b == b' ' || b == b'\t')
    {
        return false;
    }
    value
        .iter()
        .all(|&b| b == 0x09 || matches!(b, 0x20..=0x7E | 0x80..=0xFF))
}

fn validate_h2_headers(
    fields: &mut [HpackField],
    trailers: bool,
    kind: HeaderKind,
) -> Result<(), H2Error> {
    let mut regular = false;
    let mut seen = std::collections::HashSet::new();
    for field in fields.iter() {
        if field.name.is_empty() {
            return Err(H2Error::InvalidHeaderBlock);
        }
        if field.name.iter().any(u8::is_ascii_uppercase) {
            return Err(H2Error::UppercaseHeaderName);
        }
        if !is_valid_h2_field_value(&field.value) {
            return Err(H2Error::InvalidHeaderBlock);
        }
        if matches!(
            field.name.as_slice(),
            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding" | b"upgrade"
        ) {
            return Err(H2Error::ConnectionHeaderForbidden);
        }
        // RFC 9113 §8.2.2: `te` is the one connection-specific field permitted,
        // and only with the exact value `trailers`. Any other value is a
        // malformed-request connection error — smuggling `te: chunked` through
        // would reintroduce HTTP/1.1 transfer-coding desynchronization semantics.
        if field.name.as_slice() == b"te" && !field.value.eq_ignore_ascii_case(b"trailers") {
            return Err(H2Error::InvalidTeHeader);
        }
        if field.name.first() == Some(&b':') {
            if trailers || regular {
                return Err(H2Error::PseudoHeaderAfterRegular);
            }
            if !seen.insert(field.name.clone()) {
                return Err(H2Error::DuplicatePseudoHeader);
            }
            if !matches!(
                field.name.as_slice(),
                b":method" | b":scheme" | b":authority" | b":path" | b":status" | b":protocol"
            ) {
                return Err(H2Error::InvalidPseudoHeader);
            }
        } else {
            // RFC 9113 §8.2.1: regular field names must be RFC 9110 lowercase tokens
            // (no CR, LF, NUL, spaces, colons, or non-tchar bytes).
            if !field.name.iter().copied().all(crate::headers::is_tchar) {
                return Err(H2Error::InvalidHeaderBlock);
            }
            regular = true;
        }
    }
    if trailers {
        return Ok(());
    }
    match kind {
        HeaderKind::Request => {
            // RFC 9113 §8.3.1: response pseudo-headers never appear in requests.
            if field_value(fields, b":status").is_some() {
                return Err(H2Error::InvalidPseudoHeader);
            }
            let method = field_value(fields, b":method").ok_or(H2Error::InvalidPseudoHeader)?;
            let has_scheme = field_value(fields, b":scheme").is_some();
            let has_path = field_value(fields, b":path").is_some();
            let has_protocol = field_value(fields, b":protocol").is_some();
            if method == b"CONNECT" && !has_protocol {
                // Plain CONNECT: :scheme and :path MUST be omitted, :authority
                // carries the target host:port (RFC 9113 §8.5).
                if has_scheme || has_path {
                    return Err(H2Error::InvalidPseudoHeader);
                }
                if field_value(fields, b":authority").is_none() {
                    return Err(H2Error::InvalidPseudoHeader);
                }
            } else {
                // Regular and Extended CONNECT (RFC 8441) requests: exactly one
                // valid :method, :scheme, and :path are mandatory.
                if !has_scheme || !has_path {
                    return Err(H2Error::InvalidPseudoHeader);
                }
            }
        }
        HeaderKind::Response => {
            // RFC 9113 §8.3.2: exactly one :status; request pseudo-headers forbidden.
            if field_value(fields, b":method").is_some()
                || field_value(fields, b":scheme").is_some()
                || field_value(fields, b":authority").is_some()
                || field_value(fields, b":path").is_some()
                || field_value(fields, b":protocol").is_some()
            {
                return Err(H2Error::InvalidPseudoHeader);
            }
            let Some(status) = field_value(fields, b":status") else {
                return Err(H2Error::InvalidPseudoHeader);
            };
            // RFC 9113 §8.3.2: the status is the HTTP status code — a 3-digit
            // integer. Non-numeric or wrong-width values are malformed.
            if status.len() != 3 || !status.iter().all(u8::is_ascii_digit) {
                return Err(H2Error::InvalidStatusValue);
            }
        }
    }
    Ok(())
}

/// Builds RFC 9113 request pseudo-headers plus regular headers. `:protocol` enables
/// RFC 8441 Extended CONNECT when the client and server SETTINGS_ENABLE_CONNECT_PROTOCOL permit it.
#[must_use]
pub fn request_headers(
    method: &str,
    scheme: &str,
    authority: &str,
    path: &str,
    protocol: Option<&str>,
) -> Vec<HpackField> {
    let mut out = vec![
        HpackField::new(b":method".to_vec(), method.as_bytes().to_vec()),
        HpackField::new(b":scheme".to_vec(), scheme.as_bytes().to_vec()),
        HpackField::new(b":authority".to_vec(), authority.as_bytes().to_vec()),
        HpackField::new(b":path".to_vec(), path.as_bytes().to_vec()),
    ];
    if let Some(protocol) = protocol {
        out.push(HpackField::new(
            b":protocol".to_vec(),
            protocol.as_bytes().to_vec(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn write_or_teardown(
        socket: &mut TcpStream,
        bytes: &[u8],
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        match socket.write_all(bytes) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            Err(err) => Err(Box::new(err)),
        }
    }

    #[test]
    fn frame_round_trip_and_validation() -> Result<(), H2Error> {
        let frame = H2Frame::new(FRAME_PING, 0, 0, b"12345678".to_vec())?;
        let wire = frame.serialize();
        let mut decoder = H2FrameDecoder::new(16_384);
        let frames = decoder.push(&wire)?;
        assert_eq!(frames, vec![frame]);
        assert!(
            H2Frame::new(FRAME_HEADERS, 0, 0, vec![])?
                .validate(16_384)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn priority_parsing_and_serializing() {
        // RFC 8941 dictionary boolean true serializes as the bare key.
        assert_eq!(
            ExtensiblePriority::new(0, true).map(ExtensiblePriority::serialize),
            Some("u=0, i".to_owned())
        );
        assert_eq!(
            ExtensiblePriority::new(3, false).map(ExtensiblePriority::serialize),
            Some("u=3".to_owned())
        );
        // Parse accepts bare-key, explicit-boolean, and unknown-key extension forms.
        assert_eq!(
            ExtensiblePriority::parse("u=1, i"),
            ExtensiblePriority::new(1, true)
        );
        assert_eq!(
            ExtensiblePriority::parse("u=1, i=?1"),
            ExtensiblePriority::new(1, true)
        );
        assert_eq!(
            ExtensiblePriority::parse("u=2, i=?0"),
            ExtensiblePriority::new(2, false)
        );
        // RFC 9218 §4: unknown keys MUST be ignored, not rejected.
        assert_eq!(
            ExtensiblePriority::parse("u=5, x-future=1"),
            ExtensiblePriority::new(5, false)
        );
        // RFC 9218 §2.1: malformed/out-of-range parameters are IGNORED, keeping
        // defaults — they are not fatal to the dictionary.
        assert_eq!(
            ExtensiblePriority::parse("u=8"),
            ExtensiblePriority::new(3, false)
        );
        assert_eq!(
            ExtensiblePriority::parse("u=abc"),
            ExtensiblePriority::new(3, false)
        );
        // A malformed parameter must not poison valid siblings.
        assert_eq!(
            ExtensiblePriority::parse("u=8, i"),
            ExtensiblePriority::new(3, true)
        );
        assert_eq!(
            ExtensiblePriority::parse("u=1, i=2"),
            ExtensiblePriority::new(1, false)
        );
        assert_eq!(ExtensiblePriority::new(8, false), None);
    }

    #[test]
    fn live_loopback_h2_get_round_trip() -> Result<(), Box<dyn Error + Send + Sync>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
            let (mut socket, _) = listener.accept()?;
            let mut h2 = H2Connection::new(H2Role::Server);
            write_or_teardown(&mut socket, &h2.take_output())?;
            let mut body = Vec::new();
            let mut buf = [0u8; 8192];
            for _ in 0..20 {
                let n = socket.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let events = h2.receive(&buf[..n])?;
                for event in events {
                    if let H2Event::Headers {
                        stream_id,
                        fields,
                        end_stream: _,
                        trailers: _,
                    } = event
                        && fields
                            .iter()
                            .any(|f| f.name == b":method" && f.value == b"GET")
                    {
                        {
                            body = b"aux-h2-live".to_vec();
                            h2.send_headers(
                                stream_id,
                                vec![
                                    HpackField::new(b":status".to_vec(), b"200".to_vec()),
                                    HpackField::new(
                                        b"content-length".to_vec(),
                                        body.len().to_string().into_bytes(),
                                    ),
                                ],
                                false,
                                false,
                            )?;
                            h2.send_data(stream_id, &body, true)?;
                        }
                    }
                }
                let out = h2.take_output();
                if !out.is_empty() {
                    write_or_teardown(&mut socket, &out)?;
                }
                if !body.is_empty() {
                    // Half-close our write side after the response and keep
                    // draining client frames so closing the socket never sends
                    // an RST while the client is still reading its response.
                    let _ = socket.shutdown(std::net::Shutdown::Write);
                    let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut drain = [0u8; 256];
                    loop {
                        match socket.read(&mut drain) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    break;
                }
            }
            socket.flush()?;
            Ok(body)
        });
        let mut socket = TcpStream::connect(addr)?;
        let mut client = H2Connection::new(H2Role::Client);
        let preface = client.take_output();
        write_or_teardown(&mut socket, &preface)?;
        let id = client.start_stream(
            request_headers("GET", "http", "loopback", "/live", None),
            false,
        )?;
        write_or_teardown(&mut socket, &client.take_output())?;
        let mut ok = false;
        let mut received_body = Vec::new();
        let mut buf = [0u8; 8192];
        for _ in 0..20 {
            let n = socket.read(&mut buf)?;
            assert!(n > 0);
            for event in client.receive(&buf[..n])? {
                match event {
                    H2Event::Headers {
                        stream_id, fields, ..
                    } if stream_id == id => {
                        ok |= fields
                            .iter()
                            .any(|f| f.name == b":status" && f.value == b"200")
                    }
                    H2Event::Data {
                        stream_id, data, ..
                    } if stream_id == id => received_body.extend_from_slice(&data),
                    _ => {}
                }
            }
            let out = client.take_output();
            if !out.is_empty() {
                write_or_teardown(&mut socket, &out)?;
            }
            if ok && received_body == b"aux-h2-live" {
                break;
            }
        }
        assert!(ok);
        assert_eq!(received_body, b"aux-h2-live");
        drop(socket);
        let server_body = server
            .join()
            .map_err(|_| std::io::Error::other("h2 server panicked"))??;
        assert_eq!(server_body, b"aux-h2-live");
        Ok(())
    }

    #[test]
    fn priority_update_frame_uses_stream_zero_rfc9218() -> Result<(), H2Error> {
        // RFC 9218 §5: the frame header carries stream zero; the prioritized
        // stream id lives in the payload's first four bytes.
        let mut conn = H2Connection::new(H2Role::Client);
        conn.send_priority_update(
            3,
            ExtensiblePriority::new(1, true).ok_or(H2Error::InvalidPriorityUpdate)?,
        )?;
        let wire = conn.take_output();
        // Skip the client preface bytes.
        let frame_bytes = wire.get(CLIENT_PREFACE.len()..).ok_or(H2Error::Truncated)?;
        let mut decoder = H2FrameDecoder::new(16_384);
        let frames = decoder.push(frame_bytes)?;
        let frame = frames
            .iter()
            .find(|f| f.frame_type == FRAME_PRIORITY_UPDATE)
            .ok_or(H2Error::Truncated)?;
        assert_eq!(
            frame.stream_id, 0,
            "PRIORITY_UPDATE must be sent on stream zero"
        );
        assert_eq!(read_u32(&frame.payload, 0)? & 0x7FFF_FFFF, 3);
        assert!(frame.validate(16_384).is_ok());
        // Adversarial inverse: a PRIORITY_UPDATE addressed at a nonzero stream
        // in the frame header is invalid.
        let bad = H2Frame::new(FRAME_PRIORITY_UPDATE, 0, 3, vec![0, 0, 0, 3])?;
        assert!(bad.validate(16_384).is_err());
        Ok(())
    }

    #[test]
    fn fragmented_headers_set_end_headers_only_on_final_fragment() -> Result<(), H2Error> {
        // Force fragmentation with a tiny peer-advertised frame size.
        let mut conn = H2Connection::new(H2Role::Client);
        conn.max_remote_frame_size = 16;
        let mut fields = request_headers("GET", "https", "example.com", "/", None);
        fields.push(HpackField::new(b"x-pad".to_vec(), vec![b'a'; 64]));
        conn.send_headers(1, fields, false, false)?;
        let wire = conn.take_output();
        let mut decoder = H2FrameDecoder::new(16_384);
        let frames = decoder.push(wire.get(CLIENT_PREFACE.len()..).ok_or(H2Error::Truncated)?)?;
        assert!(frames.len() > 1, "header block must actually fragment");
        // The client preface carries a leading SETTINGS frame; the header block
        // frames follow it.
        let header_frames: Vec<&H2Frame> = frames
            .iter()
            .filter(|f| f.frame_type == FRAME_HEADERS || f.frame_type == FRAME_CONTINUATION)
            .collect();
        let frames = header_frames.as_slice();
        assert!(
            frames.len() > 1,
            "header block must actually fragment into continuations"
        );
        let first = frames.first().ok_or(H2Error::Truncated)?;
        assert_eq!(first.frame_type, FRAME_HEADERS);
        assert_eq!(
            first.flags & 0x4,
            0,
            "initial HEADERS must NOT carry END_HEADERS when fragmented"
        );
        for middle in frames
            .get(1..frames.len().saturating_sub(1))
            .unwrap_or_default()
        {
            assert_eq!(middle.frame_type, FRAME_CONTINUATION);
            assert_eq!(
                middle.flags & 0x4,
                0,
                "intermediate CONTINUATION must not end the block"
            );
        }
        let last = frames.last().ok_or(H2Error::Truncated)?;
        assert_eq!(last.frame_type, FRAME_CONTINUATION);
        assert_ne!(
            last.flags & 0x4,
            0,
            "final CONTINUATION must carry END_HEADERS"
        );
        Ok(())
    }

    #[test]
    fn pseudo_headers_enforce_role_rules() {
        // Server receiving a request missing :scheme must reject (RFC 9113 §8.3.1).
        let incomplete = vec![
            HpackField::new(b":method".to_vec(), b"GET".to_vec()),
            HpackField::new(b":path".to_vec(), b"/".to_vec()),
        ];
        let mut server = H2Connection::new(H2Role::Server);
        // Consume the preface requirement first by sending valid preface bytes.
        let mut wire = CLIENT_PREFACE.to_vec();
        // Build the invalid block manually, bypassing client-side validation
        // (which correctly refuses) by encoding raw HPACK.
        let mut enc = crate::hpack::HpackEncoder::new(4096);
        let block = enc.encode(&incomplete);
        let frame = H2Frame {
            frame_type: FRAME_HEADERS,
            flags: 0x4,
            stream_id: 1,
            payload: block,
        };
        wire.extend(frame.serialize());
        let result = server.receive(&wire);
        assert!(result.is_err(), "request missing :scheme must be rejected");

        // Client receiving a response missing :status must reject (RFC 9113 §8.3.2).
        let mut client2 = H2Connection::new(H2Role::Client);
        let mut enc2 = crate::hpack::HpackEncoder::new(4096);
        let bad_response = vec![HpackField::new(b"content-length".to_vec(), b"0".to_vec())];
        let frame2 = H2Frame {
            frame_type: FRAME_HEADERS,
            flags: 0x4,
            stream_id: 1,
            payload: enc2.encode(&bad_response),
        };
        let result2 = client2.receive(&frame2.serialize());
        assert!(
            result2.is_err(),
            "response missing :status must be rejected"
        );

        // Plain CONNECT must omit :scheme/:path (RFC 9113 §8.5): a client
        // attempting to send one WITH them is rejected at validation.
        let connect_bad = vec![
            HpackField::new(b":method".to_vec(), b"CONNECT".to_vec()),
            HpackField::new(b":scheme".to_vec(), b"https".to_vec()),
            HpackField::new(b":authority".to_vec(), b"example.com:443".to_vec()),
            HpackField::new(b":path".to_vec(), b"/".to_vec()),
        ];
        let mut client3 = H2Connection::new(H2Role::Client);
        assert!(client3.send_headers(1, connect_bad, false, false).is_err());

        // Legal plain CONNECT passes validation.
        let connect_ok = vec![
            HpackField::new(b":method".to_vec(), b"CONNECT".to_vec()),
            HpackField::new(b":authority".to_vec(), b"example.com:443".to_vec()),
        ];
        let mut client4 = H2Connection::new(H2Role::Client);
        assert!(client4.send_headers(1, connect_ok, false, false).is_ok());
    }

    #[test]
    fn flow_control_counts_padding_and_preserves_backpressure() -> Result<(), H2Error> {
        // RFC 9113 §6.1: padding bytes count against flow-control windows.
        let mut conn = H2Connection::new(H2Role::Server);
        let mut wire = CLIENT_PREFACE.to_vec();
        // RFC 9113 §3.5: the client's first frame after the preface is SETTINGS.
        let settings_frame = H2Frame {
            frame_type: FRAME_SETTINGS,
            flags: 0,
            stream_id: 0,
            payload: Vec::new(),
        };
        wire.extend(settings_frame.serialize());
        // Register stream 1 via a valid request first.
        let fields = request_headers("GET", "https", "example.com", "/", None);
        let mut enc = crate::hpack::HpackEncoder::new(4096);
        let headers_frame = H2Frame {
            frame_type: FRAME_HEADERS,
            flags: 0x4,
            stream_id: 1,
            payload: enc.encode(&fields),
        };
        wire.extend(headers_frame.serialize());
        drop(conn.receive(&wire)?);

        let before_conn = conn.connection_local_window;
        // DATA frame: flags PADDED (0x8), pad length 10, data "ab" — wire payload
        // is 1 + 2 + 10 = 13 bytes; flow control must deduct all 13, not 2.
        let mut payload = vec![10u8, b'a', b'b'];
        payload.extend(std::iter::repeat_n(0u8, 10));
        let data_frame = H2Frame {
            frame_type: FRAME_DATA,
            flags: 0x8,
            stream_id: 1,
            payload,
        };
        let events = conn.receive(&data_frame.serialize())?;
        let consumed = before_conn - conn.connection_local_window;
        assert_eq!(consumed, 13, "padding must count toward flow control");
        let data = events.iter().find_map(|e| match e {
            H2Event::Data { data, .. } => Some(data.clone()),
            _ => None,
        });
        assert_eq!(
            data.as_deref(),
            Some(b"ab".as_slice()),
            "padding is stripped for the application but not for accounting"
        );
        // Window is NOT silently restored: backpressure survives until the
        // application explicitly releases credit.
        assert_eq!(conn.connection_local_window, before_conn - 13);
        conn.release_incoming_data(1, 13)?;
        assert_eq!(conn.connection_local_window, before_conn);
        Ok(())
    }

    /// Builds a server connection that has already accepted the client preface
    /// plus an initial empty SETTINGS frame — the only legal wire shape.
    fn server_after_preface() -> Result<H2Connection, H2Error> {
        let mut conn = H2Connection::new(H2Role::Server);
        let mut wire = CLIENT_PREFACE.to_vec();
        let settings = H2Frame {
            frame_type: FRAME_SETTINGS,
            flags: 0,
            stream_id: 0,
            payload: Vec::new(),
        };
        wire.extend(settings.serialize());
        drop(conn.receive(&wire)?);
        Ok(conn)
    }

    fn headers_frame(stream_id: u32, fields: &[crate::hpack::HpackField]) -> H2Frame {
        let mut enc = crate::hpack::HpackEncoder::new(4096);
        H2Frame {
            frame_type: FRAME_HEADERS,
            flags: 0x4,
            stream_id,
            payload: enc.encode(fields),
        }
    }

    #[test]
    fn first_frame_must_be_settings() {
        // RFC 9113 §3.5 regression: peers opening with non-SETTINGS frames must
        // be rejected before any state is built on the connection.
        let mut server = H2Connection::new(H2Role::Server);
        let mut wire = CLIENT_PREFACE.to_vec();
        let fields = request_headers("GET", "https", "example.com", "/", None);
        wire.extend(headers_frame(1, &fields).serialize());
        let result = server.receive(&wire);
        assert!(
            matches!(result, Err(H2Error::MissingSettingsPreface)),
            "got {result:?}"
        );
        // Same rule binds the client: the server's first frame is SETTINGS.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let ping = H2Frame {
            frame_type: FRAME_PING,
            flags: 0,
            stream_id: 0,
            payload: vec![0; 8],
        };
        let result = client.receive(&ping.serialize());
        assert!(matches!(result, Err(H2Error::MissingSettingsPreface)));
    }

    #[test]
    fn te_values_other_than_trailers_are_rejected() -> Result<(), H2Error> {
        // RFC 9113 §8.2.2 regression — `te: chunked` is a desynchronization vector.
        let mut server = server_after_preface()?;
        let mut fields = request_headers("GET", "https", "example.com", "/", None);
        fields.push(crate::hpack::HpackField::new(
            b"te".to_vec(),
            b"chunked".to_vec(),
        ));
        let result = server.receive(&headers_frame(1, &fields).serialize());
        assert!(
            matches!(result, Err(H2Error::InvalidTeHeader)),
            "got {result:?}"
        );
        // The one legal value still passes.
        let mut server2 = server_after_preface()?;
        let mut fields2 = request_headers("GET", "https", "example.com", "/", None);
        fields2.push(crate::hpack::HpackField::new(
            b"te".to_vec(),
            b"trailers".to_vec(),
        ));
        assert!(
            server2
                .receive(&headers_frame(1, &fields2).serialize())
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn non_numeric_status_is_rejected() -> Result<(), H2Error> {
        // RFC 9113 §8.3.2 regression: `:status` must be exactly three digits.
        for bad in [
            b"20x".as_slice(),
            b"20".as_slice(),
            b"2000".as_slice(),
            b"abc".as_slice(),
        ] {
            let mut client = H2Connection::new(H2Role::Client);
            drop(client.take_output());
            // Feed server SETTINGS first, then the malformed response.
            let settings = H2Frame {
                frame_type: FRAME_SETTINGS,
                flags: 0,
                stream_id: 0,
                payload: Vec::new(),
            };
            drop(client.receive(&settings.serialize())?);
            let fields = vec![crate::hpack::HpackField::new(
                b":status".to_vec(),
                bad.to_vec(),
            )];
            // Client stream 1 exists because it is locally initiated.
            client.streams.insert(
                1,
                StreamInfo::new_with_remote(
                    DEFAULT_INITIAL_WINDOW_SIZE,
                    DEFAULT_INITIAL_WINDOW_SIZE,
                ),
            );
            let result = client.receive(&headers_frame(1, &fields).serialize());
            assert!(
                matches!(result, Err(H2Error::InvalidStatusValue)),
                "status {bad:?}: got {result:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn new_stream_parity_is_enforced() -> Result<(), H2Error> {
        // RFC 9113 §5.1.1 regression: a server must never see a NEW even-numbered
        // client stream; a client must never see a NEW odd-numbered server stream.
        let mut server = server_after_preface()?;
        let fields = request_headers("GET", "https", "example.com", "/", None);
        let result = server.receive(&headers_frame(2, &fields).serialize());
        assert!(
            matches!(result, Err(H2Error::InvalidStreamParity)),
            "got {result:?}"
        );
        // Odd (client-initiated) is fine.
        let mut server2 = server_after_preface()?;
        assert!(
            server2
                .receive(&headers_frame(1, &fields).serialize())
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn send_data_chunks_to_peer_max_frame_size() -> Result<(), H2Error> {
        // RFC 9113 §6.1/§4.2 regression: large writes must fragment at the peer's
        // SETTINGS_MAX_FRAME_SIZE, with END_STREAM only on the final chunk.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        // Peer advertises a small max frame size.
        let mut payload = Vec::new();
        payload.extend(0x5u16.to_be_bytes()); // SETTINGS_MAX_FRAME_SIZE
        payload.extend(16_384u32.to_be_bytes()); // the RFC 9113 §6.5.2 minimum legal value
        let settings = H2Frame {
            frame_type: FRAME_SETTINGS,
            flags: 0,
            stream_id: 0,
            payload,
        };
        drop(client.receive(&settings.serialize())?);
        client.streams.insert(
            1,
            StreamInfo::new_with_remote(DEFAULT_INITIAL_WINDOW_SIZE, DEFAULT_INITIAL_WINDOW_SIZE),
        );
        client.send_data(1, &vec![b'x'; 40_000], true)?;
        let bytes: Vec<u8> = client.take_output().into_iter().collect();
        // Decode frames: expect 3 — 16384, 16384, 7232 — END_STREAM only on last.
        let mut decoder = H2FrameDecoder::new(16_384);
        // The wire also carries the SETTINGS ACK — filter to DATA frames.
        let frames: Vec<H2Frame> = decoder
            .push(&bytes)?
            .into_iter()
            .filter(|f| f.frame_type == FRAME_DATA)
            .collect();
        assert_eq!(frames.len(), 3, "got {} frames", frames.len());
        assert_eq!(frames.first().map(|f| f.payload.len()), Some(16_384));
        assert_eq!(frames.first().map(|f| f.flags), Some(0));
        assert_eq!(frames.get(2).map(|f| f.payload.len()), Some(7232));
        assert_eq!(frames.get(2).map(|f| f.flags), Some(1));
        Ok(())
    }

    #[test]
    fn data_on_half_closed_remote_stream_is_rejected() -> Result<(), H2Error> {
        // RFC 9113 §5.1 regression: DATA after the peer's END_STREAM is an error.
        let mut server = server_after_preface()?;
        let fields = request_headers("GET", "https", "example.com", "/", None);
        // END_STREAM flag on the request headers.
        let mut frame = headers_frame(1, &fields);
        frame.flags |= 0x1;
        drop(server.receive(&frame.serialize())?);
        let data = H2Frame {
            frame_type: FRAME_DATA,
            flags: 0,
            stream_id: 1,
            payload: b"late".to_vec(),
        };
        let result = server.receive(&data.serialize());
        assert!(
            matches!(result, Err(H2Error::StreamClosed)),
            "got {result:?}"
        );
        Ok(())
    }

    #[test]
    fn rejects_crlf_nul_invalid_names_and_leading_trailing_ws_in_headers() -> Result<(), H2Error> {
        // RFC 9113 §8.2.1: CRLF/NUL/leading-trailing whitespace in values and
        // non-token characters in names must be rejected.
        let bad_cases: Vec<(&[u8], &[u8])> = vec![
            (b"x-evil", b"ok\r\nSet-Cookie: smuggled=1"),
            (b"x-nul", b"abc\0def"),
            (b"x-lead", b" leading"),
            (b"x-trail", b"trailing "),
            (b"bad name\r\n", b"v"),
            (b"bad space", b"v"),
            (b"X-Upper", b"v"),
        ];
        for (name, value) in bad_cases {
            let mut server = server_after_preface()?;
            let mut fields = request_headers("GET", "https", "example.com", "/", None);
            fields.push(HpackField::new(name.to_vec(), value.to_vec()));
            let res = server.receive(&headers_frame(1, &fields).serialize());
            assert!(
                res.is_err(),
                "header ({name:?}, {value:?}) must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn rst_stream_closes_stream_and_rejects_subsequent_data_and_headers() -> Result<(), H2Error> {
        let mut server = server_after_preface()?;
        let fields = request_headers("POST", "https", "example.com", "/upload", None);
        drop(server.receive(&headers_frame(1, &fields).serialize())?);
        let rst = H2Frame::new(FRAME_RST_STREAM, 0, 1, 0u32.to_be_bytes().to_vec())?;
        drop(server.receive(&rst.serialize())?);
        let data = H2Frame::new(FRAME_DATA, 0x1, 1, b"after-rst".to_vec())?;
        assert!(matches!(
            server.receive(&data.serialize()),
            Err(H2Error::StreamClosed)
        ));
        assert!(matches!(
            server.receive(&headers_frame(1, &fields).serialize()),
            Err(H2Error::StreamClosed)
        ));
        Ok(())
    }

    #[test]
    fn valid_response_trailers_accepted_and_second_headers_after_end_stream_rejected()
    -> Result<(), H2Error> {
        // Valid response trailers on a client-initiated stream.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(
            request_headers("GET", "https", "example.com", "/grpc", None),
            true,
        )?;
        drop(client.take_output());
        let mut enc = HpackEncoder::new(4096);
        let mut wire = H2Frame::new(FRAME_SETTINGS, 0, 0, vec![])?.serialize();
        let resp_hdrs = vec![HpackField::new(b":status".to_vec(), b"200".to_vec())];
        wire.extend(H2Frame::new(FRAME_HEADERS, 0x4, sid, enc.encode(&resp_hdrs))?.serialize());
        wire.extend(H2Frame::new(FRAME_DATA, 0x0, sid, b"payload".to_vec())?.serialize());
        let trailers = vec![HpackField::new(b"grpc-status".to_vec(), b"0".to_vec())];
        wire.extend(H2Frame::new(FRAME_HEADERS, 0x5, sid, enc.encode(&trailers))?.serialize());
        let events = client.receive(&wire)?;
        assert!(events.iter().any(|e| matches!(
            e,
            H2Event::Headers {
                stream_id,
                end_stream: true,
                trailers: true,
                ..
            } if *stream_id == sid
        )));

        // Second HEADERS after END_STREAM on server stream -> StreamClosed.
        let mut server = server_after_preface()?;
        let req = request_headers("GET", "https", "example.com", "/", None);
        let mut f1 = headers_frame(1, &req);
        f1.flags |= 0x1;
        drop(server.receive(&f1.serialize())?);
        assert!(matches!(
            server.receive(&f1.serialize()),
            Err(H2Error::StreamClosed)
        ));
        Ok(())
    }

    #[test]
    fn continuation_size_bound_is_frame_malformation_not_a_block_cap() -> Result<(), H2Error> {
        // RFC 9113 §4.2: a frame longer than SETTINGS_MAX_FRAME_SIZE is
        // FRAME_SIZE_ERROR. A header block assembled from many in-limit
        // CONTINUATION frames is legal and must not be feature-capped.
        let mut server = server_after_preface()?;
        let start = H2Frame::new(FRAME_HEADERS, 0x0, 1, vec![0x82; 16_384])?;
        drop(server.receive(&start.serialize())?);
        for _ in 0..16 {
            let cont = H2Frame::new(FRAME_CONTINUATION, 0x0, 1, vec![0x82; 16_384])?;
            server.receive(&cont.serialize())?;
        }
        // Length 16385 (0x004001) exceeds the default 16384 maximum.
        let over = [0x00, 0x40, 0x01, FRAME_CONTINUATION, 0x00, 0, 0, 0, 1];
        assert_eq!(server.receive(&over), Err(H2Error::FrameTooLarge));
        Ok(())
    }

    #[test]
    fn release_incoming_data_skips_stream_window_update_when_half_closed_remote()
    -> Result<(), H2Error> {
        // RFC 9113 §5.1 / §6.9: once the peer sends END_STREAM (HalfClosedRemote),
        // emitting stream-level WINDOW_UPDATE is wasted or rejected as a protocol error.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(
            request_headers("GET", "https", "example.com", "/", None),
            true,
        )?;
        drop(client.take_output());

        let mut enc = HpackEncoder::new(4096);
        let mut wire = H2Frame::new(FRAME_SETTINGS, 0, 0, vec![])?.serialize();
        let resp_hdrs = vec![HpackField::new(b":status".to_vec(), b"200".to_vec())];
        wire.extend(H2Frame::new(FRAME_HEADERS, 0x4, sid, enc.encode(&resp_hdrs))?.serialize());
        // Final DATA frame with END_STREAM (0x1) transitions stream to Closed.
        wire.extend(H2Frame::new(FRAME_DATA, 0x1, sid, vec![b'a'; 128])?.serialize());
        drop(client.receive(&wire)?);
        drop(client.take_output());

        client.release_incoming_data(sid, 128)?;
        let output = client.take_output();
        // Connection-level WINDOW_UPDATE (stream_id == 0) must still be emitted,
        // while stream-level WINDOW_UPDATE (stream_id == sid) must NOT be emitted.
        let mut decoder = H2FrameDecoder::new(16_384);
        let frames = decoder.push(&output)?;
        assert!(
            frames
                .iter()
                .any(|f| f.frame_type == FRAME_WINDOW_UPDATE && f.stream_id == 0),
            "expected connection-level WINDOW_UPDATE on stream 0, got {frames:?}"
        );
        assert!(
            !frames
                .iter()
                .any(|f| f.frame_type == FRAME_WINDOW_UPDATE && f.stream_id == sid),
            "must not emit stream-level WINDOW_UPDATE on closed/half-closed stream {sid}"
        );
        Ok(())
    }
    #[test]
    fn rst_stream_and_window_update_on_idle_streams_are_connection_errors() -> Result<(), H2Error> {
        // RFC 9113 §6.4/§5.1: RST_STREAM on an idle stream is PROTOCOL_ERROR.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, Vec::new())?;
        drop(client.receive(&settings.serialize())?);
        let rst = H2Frame::new(FRAME_RST_STREAM, 0, 1, 0u32.to_be_bytes().to_vec())?;
        assert_eq!(
            client.receive(&rst.serialize()),
            Err(H2Error::UnknownStream)
        );
        // RFC 9113 §6.9/§5.1: stream WINDOW_UPDATE on an idle stream is a
        // connection error; connection-level (stream 0) is always valid.
        let window = H2Frame::new(FRAME_WINDOW_UPDATE, 0, 1, 1u32.to_be_bytes().to_vec())?;
        assert_eq!(
            client.receive(&window.serialize()),
            Err(H2Error::UnknownStream)
        );
        let connection_window =
            H2Frame::new(FRAME_WINDOW_UPDATE, 0, 0, 1u32.to_be_bytes().to_vec())?;
        assert!(
            client
                .receive(&connection_window.serialize())?
                .iter()
                .any(|event| matches!(event, H2Event::WindowUpdate { stream_id: 0, .. }))
        );
        Ok(())
    }

    #[test]
    fn push_promise_and_self_dependent_priorities_are_rejected() -> Result<(), H2Error> {
        let mut server = server_after_preface()?;
        // RFC 9113 §6.6: server must reject PUSH_PROMISE (peers cannot push).
        let push = H2Frame::new(FRAME_PUSH_PROMISE, 0x4, 1, vec![0, 0, 0, 2])?;
        assert_eq!(
            server.receive(&push.serialize()),
            Err(H2Error::PushPromiseForbidden)
        );
        // RFC 9113 §6.3: a PRIORITY frame cannot make a stream depend on itself.
        let priority = H2Frame::new(FRAME_PRIORITY, 0, 1, 2u32.to_be_bytes().to_vec())?;
        assert_eq!(
            server.receive(&priority.serialize()),
            Err(H2Error::InvalidPriority)
        );
        // Self-dependent HEADERS priority field (5-byte priority block).
        let fields = request_headers("GET", "https", "example.com", "/", None);
        let encoded = HpackEncoder::new(4096).encode(&fields);
        let mut payload = 1u32.to_be_bytes().to_vec();
        payload.push(0); // weight
        payload.extend(encoded);
        let headers = H2Frame::new(FRAME_HEADERS, 0x20 | 0x4, 1, payload)?;
        assert_eq!(
            server.receive(&headers.serialize()),
            Err(H2Error::InvalidPriority)
        );
        Ok(())
    }

    #[test]
    fn priority_update_rejects_stream_zero() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, Vec::new())?;
        drop(client.receive(&settings.serialize())?);
        let frame = H2Frame::new(FRAME_PRIORITY_UPDATE, 0, 0, 0u32.to_be_bytes().to_vec())?;
        assert_eq!(
            client.receive(&frame.serialize()),
            Err(H2Error::InvalidPriorityUpdate)
        );
        let mut sender = H2Connection::new(H2Role::Client);
        assert_eq!(
            sender.send_priority_update(0, ExtensiblePriority::default()),
            Err(H2Error::InvalidPriorityUpdate)
        );
        Ok(())
    }

    #[test]
    fn settings_enable_push_validation_and_initial_window_adjustment() -> Result<(), H2Error> {
        // Server ENABLE_PUSH=1 is PROTOCOL_ERROR for clients; >1 is invalid for both.
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let mut payload = Vec::new();
        payload.extend(0x2u16.to_be_bytes());
        payload.extend(1u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        assert_eq!(
            client.receive(&settings.serialize()),
            Err(H2Error::InvalidSettings)
        );

        let mut server = server_after_preface()?;
        let mut payload = Vec::new();
        payload.extend(0x2u16.to_be_bytes());
        payload.extend(2u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        assert_eq!(
            server.receive(&settings.serialize()),
            Err(H2Error::InvalidSettings)
        );

        // SETTINGS_INITIAL_WINDOW_SIZE adjusts existing stream windows by delta
        // and new streams inherit the peer's initial value (RFC 9113 §6.9.2).
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(
            request_headers("POST", "https", "example.com", "/upload", None),
            false,
        )?;
        drop(client.take_output());
        // Peer lowers initial window to 1000 -> the untouched stream window
        // becomes the new initial size (65535 + (1000 - 65535) = 1000).
        let mut payload = Vec::new();
        payload.extend(0x4u16.to_be_bytes());
        payload.extend(1000u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        drop(client.receive(&settings.serialize())?);
        drop(client.take_output());
        assert_eq!(
            client.streams.get(&sid).map(|s| s.remote_window),
            Some(1000)
        );
        let sid2 = client.start_stream(
            request_headers("POST", "https", "example.com", "/upload2", None),
            false,
        )?;
        assert_eq!(
            client.streams.get(&sid2).map(|s| s.remote_window),
            Some(1000)
        );
        // Setting above 2^31-1 is a FLOW_CONTROL_ERROR.
        let mut payload = Vec::new();
        payload.extend(0x4u16.to_be_bytes());
        payload.extend(0x8000_0000u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        assert_eq!(
            client.receive(&settings.serialize()),
            Err(H2Error::FlowControlViolation)
        );
        Ok(())
    }

    #[test]
    fn max_header_list_size_is_advisory_and_max_frame_size_uses_id_five() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        // SETTINGS_MAX_HEADER_LIST_SIZE (0x6) does not change frame size and
        // accepts any value, including values outside the frame-size range.
        let mut payload = Vec::new();
        payload.extend(0x6u16.to_be_bytes());
        payload.extend(8192u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        drop(client.receive(&settings.serialize())?);
        assert_eq!(
            client.max_remote_frame_size,
            MAX_FRAME_SIZE_DEFAULT as usize
        );
        // SETTINGS_MAX_FRAME_SIZE (0x5) validates its legal range.
        let mut invalid = Vec::new();
        invalid.extend(0x5u16.to_be_bytes());
        invalid.extend(16_383u32.to_be_bytes());
        let bad = H2Frame::new(FRAME_SETTINGS, 0, 0, invalid)?;
        assert_eq!(
            client.receive(&bad.serialize()),
            Err(H2Error::InvalidSettings)
        );
        let mut valid = Vec::new();
        valid.extend(0x5u16.to_be_bytes());
        valid.extend(20_000u32.to_be_bytes());
        let good = H2Frame::new(FRAME_SETTINGS, 0, 0, valid)?;
        drop(client.receive(&good.serialize())?);
        assert_eq!(client.max_remote_frame_size, 20_000);
        // ACK with a non-empty payload is a FRAME_SIZE_ERROR.
        let bad_ack = H2Frame::new(FRAME_SETTINGS, 1, 0, vec![0; 6])?;
        assert_eq!(
            client.receive(&bad_ack.serialize()),
            Err(H2Error::InvalidSettings)
        );
        Ok(())
    }

    #[test]
    fn zero_length_data_with_end_stream_allowed_with_negative_window() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(
            request_headers("POST", "https", "example.com", "/x", None),
            false,
        )?;
        drop(client.take_output());
        // Send 100 bytes, then lower initial window to 0: the stream window
        // becomes 65535 - 100 + (0 - 65535) = -100.
        client.send_data(sid, &[b'x'; 100], false)?;
        drop(client.take_output());
        let mut payload = Vec::new();
        payload.extend(0x4u16.to_be_bytes());
        payload.extend(0u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        drop(client.receive(&settings.serialize())?);
        drop(client.take_output());
        assert!(
            client
                .streams
                .get(&sid)
                .is_some_and(|s| s.remote_window < 0)
        );
        // Non-empty DATA must fail; empty END_STREAM is permitted (RFC 9113 §6.9.1).
        assert!(client.send_data(sid, b"x", false).is_err());
        client.send_data(sid, b"", true)?;
        Ok(())
    }

    #[test]
    fn receive_window_grows_dynamically_with_consumption() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(
            request_headers("GET", "https", "example.com", "/stream", None),
            true,
        )?;
        drop(client.take_output());

        let mut enc = HpackEncoder::new(4096);
        let mut wire = H2Frame::new(FRAME_SETTINGS, 0, 0, Vec::new())?.serialize();
        let resp = vec![HpackField::new(b":status".to_vec(), b"200".to_vec())];
        wire.extend(H2Frame::new(FRAME_HEADERS, 0x4, sid, enc.encode(&resp))?.serialize());
        drop(client.receive(&wire)?);
        drop(client.take_output());

        let initial_conn_window = client.connection_local_window;
        let initial_stream_window = client.streams.get(&sid).map_or(0, |s| s.local_window);
        // Feed and consume multiple full 16 KiB frames; dynamic window auto-tuning
        // must grow the receive windows above the initial 65,535-byte default
        // while never restoring credit before `release_incoming_data`.
        for _ in 0..8 {
            let data = H2Frame::new(FRAME_DATA, 0, sid, vec![b'z'; 16_384])?;
            let before = client.connection_local_window;
            drop(client.receive(&data.serialize())?);
            assert_eq!(
                client.connection_local_window,
                before - 16_384,
                "credit must not return before release_incoming_data"
            );
            client.release_incoming_data(sid, 16_384)?;
            drop(client.take_output());
        }
        let grown_stream_window = client.streams.get(&sid).map_or(0, |s| s.local_window);
        assert!(
            client.connection_local_window > initial_conn_window,
            "expected connection receive window to grow above {initial_conn_window}, got {}",
            client.connection_local_window
        );
        assert!(
            grown_stream_window > initial_stream_window,
            "expected stream receive window to grow above {initial_stream_window}, got {grown_stream_window}"
        );
        Ok(())
    }

    #[test]
    fn max_concurrent_streams_and_goaway_gate_new_streams() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let mut payload = Vec::new();
        payload.extend(0x3u16.to_be_bytes());
        payload.extend(2u32.to_be_bytes());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, payload)?;
        drop(client.receive(&settings.serialize())?);
        assert_eq!(client.peer_max_concurrent_streams(), Some(2));
        assert!(client.can_open_stream(128));

        let s1 = client.start_stream(
            request_headers("GET", "https", "example.com", "/1", None),
            true,
        )?;
        let s2 = client.start_stream(
            request_headers("GET", "https", "example.com", "/2", None),
            true,
        )?;
        assert_eq!(client.active_stream_count(), 2);
        assert!(!client.can_open_stream(128));

        // Closing one stream frees a slot.
        client.reset_stream(s1, ERROR_CANCEL)?;
        assert_eq!(client.active_stream_count(), 1);
        assert!(client.can_open_stream(128));

        // GOAWAY monotonically lowers `last_stream_id` and blocks new streams.
        let mut goaway_hi = Vec::new();
        goaway_hi.extend(s2.to_be_bytes());
        goaway_hi.extend(ERROR_NO_ERROR.to_be_bytes());
        drop(client.receive(&H2Frame::new(FRAME_GOAWAY, 0, 0, goaway_hi)?.serialize())?);
        assert_eq!(client.goaway_last_stream_id(), Some(s2));
        let mut goaway_lo = Vec::new();
        goaway_lo.extend(s1.to_be_bytes());
        goaway_lo.extend(ERROR_ENHANCE_YOUR_CALM.to_be_bytes());
        drop(client.receive(&H2Frame::new(FRAME_GOAWAY, 0, 0, goaway_lo)?.serialize())?);
        assert_eq!(client.goaway_last_stream_id(), Some(s1));
        assert!(!client.can_open_stream(128));
        assert_eq!(
            client.start_stream(
                request_headers("GET", "https", "example.com", "/3", None),
                true
            ),
            Err(H2Error::GoAwayReceived)
        );
        Ok(())
    }

    #[test]
    fn non_monotonic_peer_stream_id_and_informational_end_stream_rejected() -> Result<(), H2Error> {
        let mut server = server_after_preface()?;
        let req = request_headers("GET", "https", "example.com", "/", None);
        drop(server.receive(&headers_frame(5, &req).serialize())?);
        assert_eq!(
            server.receive(&headers_frame(3, &req).serialize()),
            Err(H2Error::InvalidStreamId)
        );

        let mut client = H2Connection::new(H2Role::Client);
        drop(client.take_output());
        let sid = client.start_stream(req, true)?;
        drop(client.take_output());
        let settings = H2Frame::new(FRAME_SETTINGS, 0, 0, Vec::new())?;
        drop(client.receive(&settings.serialize())?);
        let info = vec![HpackField::new(b":status".to_vec(), b"103".to_vec())];
        let mut frame = headers_frame(sid, &info);
        frame.flags |= 0x1; // END_STREAM forbidden on 1xx (RFC 9113 §8.1)
        assert_eq!(
            client.receive(&frame.serialize()),
            Err(H2Error::InvalidHeaderBlock)
        );
        Ok(())
    }

    #[test]
    fn ping_and_goaway_helpers_round_trip() -> Result<(), H2Error> {
        let mut client = H2Connection::new(H2Role::Client);
        let mut server = server_after_preface()?;
        client.send_ping(*b"auxping!");
        client.send_goaway(0, ERROR_NO_ERROR, b"bye");
        let wire = client.take_output();
        let events = server.receive(&wire[CLIENT_PREFACE.len()..])?;
        assert!(events.contains(&H2Event::Ping(*b"auxping!", false)));
        assert!(events.contains(&H2Event::GoAway {
            last_stream_id: 0,
            error_code: ERROR_NO_ERROR,
            debug: b"bye".to_vec(),
        }));
        // Server automatically queues PING ACK.
        let ack_wire = server.take_output();
        let ack_events = client.receive(&ack_wire)?;
        assert!(ack_events.contains(&H2Event::Ping(*b"auxping!", true)));
        Ok(())
    }
}
