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
pub const DEFAULT_INITIAL_WINDOW_SIZE: i32 = 65_535;
pub const MAX_FRAME_SIZE_DEFAULT: u32 = 16_384;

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
            FRAME_DATA
            | FRAME_HEADERS
            | FRAME_PRIORITY
            | FRAME_RST_STREAM
            | FRAME_CONTINUATION
            | FRAME_PRIORITY_UPDATE
                if self.stream_id == 0 =>
            {
                Err(H2Error::InvalidFrameTypeForStreamZero)
            }
            FRAME_SETTINGS | FRAME_PING | FRAME_GOAWAY if self.stream_id != 0 => {
                Err(H2Error::InvalidFrameForNonzeroStream)
            }
            FRAME_PRIORITY if self.payload.len() != 5 => Err(H2Error::InvalidPriority),
            FRAME_RST_STREAM if self.payload.len() != 4 => Err(H2Error::Truncated),
            FRAME_PING if self.payload.len() != 8 => Err(H2Error::Truncated),
            FRAME_WINDOW_UPDATE if self.payload.len() != 4 => Err(H2Error::Truncated),
            FRAME_SETTINGS if self.payload.len() % 6 != 0 => Err(H2Error::InvalidSettings),
            FRAME_GOAWAY if self.payload.len() < 8 => Err(H2Error::Truncated),
            FRAME_PRIORITY_UPDATE if self.payload.len() < 4 => Err(H2Error::InvalidPriorityUpdate),
            _ => Ok(()),
        }
    }
}

/// Incremental frame decoder.
#[derive(Debug, Clone)]
pub struct H2FrameDecoder {
    buffer: Vec<u8>,
    max_frame_size: usize,
}
impl H2FrameDecoder {
    #[must_use]
    pub const fn new(max_frame_size: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max_frame_size,
        }
    }
    /// # Errors
    /// Returns frame syntax errors or length-limit violations.
    pub fn push(&mut self, input: &[u8]) -> Result<Vec<H2Frame>, H2Error> {
        self.buffer.extend_from_slice(input);
        let mut frames = Vec::new();
        loop {
            if self.buffer.len() < 9 {
                break;
            }
            let len_bytes = self.buffer.get(..3).ok_or(H2Error::Truncated)?;
            let len = (usize::from(len_bytes[0]) << 16)
                | (usize::from(len_bytes[1]) << 8)
                | usize::from(len_bytes[2]);
            if len > self.max_frame_size {
                return Err(H2Error::FrameTooLarge);
            }
            let total = len.saturating_add(9);
            if self.buffer.len() < total {
                break;
            }
            let frame_type = self.buffer.get(3).copied().ok_or(H2Error::Truncated)?;
            let flags = self.buffer.get(4).copied().ok_or(H2Error::Truncated)?;
            let stream_raw = u32::from_be_bytes([
                self.buffer.get(5).copied().unwrap_or_default(),
                self.buffer.get(6).copied().unwrap_or_default(),
                self.buffer.get(7).copied().unwrap_or_default(),
                self.buffer.get(8).copied().unwrap_or_default(),
            ]);
            let payload: Vec<u8> = self.buffer.drain(9..total).collect();
            drop(self.buffer.drain(..9));
            let frame = H2Frame::new(frame_type, flags, stream_raw & 0x7FFF_FFFF, payload)?;
            frame.validate(self.max_frame_size)?;
            frames.push(frame);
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
    remote_window: i32,
}

impl StreamInfo {
    fn new(initial: i32) -> Self {
        Self {
            state: StreamState::Idle,
            local_window: initial,
            remote_window: initial,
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
    #[must_use]
    pub fn serialize(self) -> String {
        format!(
            "u={}{}",
            self.urgency,
            if self.incremental { ", ?1" } else { "" }
        )
    }
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        let mut urgency = 3u8;
        let mut incremental = false;
        let mut saw_u = false;
        for item in input.split(',') {
            let item = item.trim();
            if let Some(value) = item.strip_prefix("u=") {
                urgency = value.parse().ok()?;
                if urgency > 7 {
                    return None;
                }
                saw_u = true;
            } else if item == "?1" {
                incremental = true;
            } else if item == "?0" {
            } else if item.is_empty() {
            } else {
                return None;
            }
        }
        saw_u
            .then_some(Self {
                urgency,
                incremental,
            })
            .or(Some(Self::default()))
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
    peer_settings_received: bool,
    preface_consumed: usize,
    pending_table_update: Vec<u8>,
    connection_local_window: i32,
    connection_remote_window: i32,
    max_remote_frame_size: usize,
}

impl H2Connection {
    #[must_use]
    pub fn new(role: H2Role) -> Self {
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
            peer_settings_received: false,
            preface_consumed: 0,
            pending_table_update: Vec::new(),
            connection_local_window: DEFAULT_INITIAL_WINDOW_SIZE,
            connection_remote_window: DEFAULT_INITIAL_WINDOW_SIZE,
            max_remote_frame_size: MAX_FRAME_SIZE_DEFAULT as usize,
        };
        connection.send_settings(&[
            (0x1, 4096),
            (0x3, 128),
            (0x4, 65_535),
            (0x6, MAX_FRAME_SIZE_DEFAULT),
        ]);
        connection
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
        validate_h2_headers(&mut fields, trailers)?;
        let mut block = std::mem::take(&mut self.pending_table_update);
        block.extend_from_slice(&self.hpack_encoder.encode(&fields));
        let flags = if end_stream { 0x1 } else { 0 } | 0x4;
        for (index, chunk) in block.chunks(self.max_remote_frame_size.max(1)).enumerate() {
            if index == 0 {
                self.queue_frame(
                    FRAME_HEADERS,
                    flags | if chunk.len() == block.len() { 0x4 } else { 0 },
                    stream_id,
                    chunk.to_vec(),
                );
            } else {
                self.queue_frame(
                    FRAME_CONTINUATION,
                    if index * self.max_remote_frame_size + chunk.len() == block.len() {
                        0x4
                    } else {
                        0
                    },
                    stream_id,
                    chunk.to_vec(),
                );
            }
        }
        let stream = self
            .streams
            .entry(stream_id)
            .or_insert_with(|| StreamInfo::new(DEFAULT_INITIAL_WINDOW_SIZE));
        stream.state = match (stream.state, end_stream) {
            (StreamState::Idle | StreamState::Open, true) => StreamState::HalfClosedLocal,
            (StreamState::Idle | StreamState::Open, false) => StreamState::Open,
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
        let id = self.next_stream_id;
        self.next_stream_id = self
            .next_stream_id
            .checked_add(2)
            .ok_or(H2Error::InvalidStreamId)?;
        self.send_headers(id, fields, end_stream, false)?;
        Ok(id)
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
        if len > stream.remote_window || len > self.connection_remote_window {
            return Err(H2Error::FlowControlViolation);
        }
        stream.remote_window -= len;
        self.connection_remote_window -= len;
        if end_stream {
            stream.state = StreamState::HalfClosedLocal;
        }
        self.queue_frame(
            FRAME_DATA,
            if end_stream { 1 } else { 0 },
            stream_id,
            data.to_vec(),
        );
        Ok(())
    }

    pub fn send_priority_update(&mut self, stream_id: u32, priority: ExtensiblePriority) {
        let mut payload = Vec::new();
        payload.extend_from_slice(&stream_id.to_be_bytes());
        payload.extend_from_slice(priority.serialize().as_bytes());
        self.queue_frame(FRAME_PRIORITY_UPDATE, 0, stream_id, payload);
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
                events.push(H2Event::StreamReset {
                    stream_id: frame.stream_id,
                    error_code: read_u32(&frame.payload, 0)?,
                });
                Ok(())
            }
            FRAME_GOAWAY => {
                events.push(H2Event::GoAway {
                    last_stream_id: read_u32(&frame.payload, 0)? & 0x7FFF_FFFF,
                    error_code: read_u32(&frame.payload, 4)?,
                    debug: frame.payload.get(8..).unwrap_or_default().to_vec(),
                });
                Ok(())
            }
            FRAME_WINDOW_UPDATE => self.process_window_update(&frame, events),
            FRAME_PRIORITY_UPDATE => self.process_priority_update(&frame, events),
            FRAME_PRIORITY | FRAME_PUSH_PROMISE => Ok(()),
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
        for chunk in frame.payload.chunks_exact(6) {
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
                0x1 => {
                    if value as usize != 4096 {
                        self.pending_table_update =
                            self.hpack_encoder.set_table_size(value as usize);
                    }
                }
                0x4 => {
                    if value > i32::MAX as u32 {
                        return Err(H2Error::InvalidSettings);
                    }
                }
                0x6 => {
                    if !(16_384..=16_777_215).contains(&value) {
                        return Err(H2Error::InvalidSettings);
                    }
                    self.max_remote_frame_size = value as usize;
                }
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
            payload = payload.get(5..).ok_or(H2Error::InvalidPriority)?;
        }
        if end_headers {
            self.finish_header_block(frame.stream_id, payload, end_stream, false, events)
        } else {
            self.partial = Some(PartialHeaders {
                stream_id: frame.stream_id,
                end_stream,
                trailers: false,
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
        let mut fields = self.hpack_decoder.decode(block).map_err(|err| match err {
            HpackError::InvalidIndex
            | HpackError::InvalidHuffman
            | HpackError::InvalidTableSizeUpdate
            | HpackError::IntegerOverflow
            | HpackError::LengthOverflow
            | HpackError::Truncated => H2Error::InvalidHeaderBlock,
        })?;
        validate_h2_headers(&mut fields, trailers)?;
        let stream = self
            .streams
            .entry(stream_id)
            .or_insert_with(|| StreamInfo::new(DEFAULT_INITIAL_WINDOW_SIZE));
        stream.state = match (stream.state, end_stream) {
            (StreamState::Idle | StreamState::Open, true) => StreamState::HalfClosedRemote,
            (StreamState::Idle | StreamState::Open, false) => StreamState::Open,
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
        let len = i32::try_from(payload.len()).map_err(|_| H2Error::FlowControlViolation)?;
        if len > self.connection_local_window {
            return Err(H2Error::FlowControlViolation);
        }
        self.connection_local_window -= len;
        let stream = self
            .streams
            .get_mut(&frame.stream_id)
            .ok_or(H2Error::UnknownStream)?;
        if len > stream.local_window {
            return Err(H2Error::FlowControlViolation);
        }
        stream.local_window -= len;
        let end_stream = frame.flags & 1 != 0;
        if end_stream {
            stream.state = StreamState::HalfClosedRemote;
        }
        // Immediately restore consumed capacity. Real embedders can instead delay updates
        // until application bytes are consumed; this state machine exposes explicit methods.
        self.connection_local_window = self.connection_local_window.saturating_add(len);
        stream.local_window = stream.local_window.saturating_add(len);
        if len > 0 {
            self.queue_frame(FRAME_WINDOW_UPDATE, 0, 0, len.to_be_bytes().to_vec());
            self.queue_frame(
                FRAME_WINDOW_UPDATE,
                0,
                frame.stream_id,
                len.to_be_bytes().to_vec(),
            );
        }
        events.push(H2Event::Data {
            stream_id: frame.stream_id,
            data: payload.to_vec(),
            end_stream,
        });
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

fn validate_h2_headers(fields: &mut [HpackField], trailers: bool) -> Result<(), H2Error> {
    let mut regular = false;
    let mut seen = std::collections::HashSet::new();
    for field in fields {
        if field.name.iter().any(u8::is_ascii_uppercase) {
            return Err(H2Error::UppercaseHeaderName);
        }
        if matches!(
            field.name.as_slice(),
            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding" | b"upgrade"
        ) {
            return Err(H2Error::ConnectionHeaderForbidden);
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
            regular = true;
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
        assert_eq!(
            ExtensiblePriority::new(0, true).map(ExtensiblePriority::serialize),
            Some("u=0, ?1".to_owned())
        );
        assert_eq!(
            ExtensiblePriority::parse("u=1, ?1"),
            ExtensiblePriority::new(1, true)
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
                    {
                        if fields
                            .iter()
                            .any(|f| f.name == b":method" && f.value == b"GET")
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
        let server_body = server
            .join()
            .map_err(|_| std::io::Error::other("h2 server panicked"))??;
        assert_eq!(server_body, b"aux-h2-live");
        Ok(())
    }
}
