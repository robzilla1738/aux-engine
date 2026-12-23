//! WebSocket (RFC 6455) frame codec/handshake and SSE (HTML §9.2) event stream parser.

use std::fmt;

use aws_lc_rs::digest;

/// WebSocket opcodes. Spec: RFC 6455 §5.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsOpcode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

/// A decoded WebSocket frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsFrame {
    /// FIN bit.
    pub fin: bool,
    /// Opcode.
    pub opcode: WsOpcode,
    /// Unmasked payload.
    pub payload: Vec<u8>,
    /// Whether the frame arrived masked. RFC 6455 §5.1 requires every
    /// client-to-server frame to be masked; servers enforce it (close 1002).
    pub masked: bool,
}

/// WebSocket codec errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsError {
    /// Reserved bits set or unknown opcode.
    Protocol,
    /// Truncated frame.
    Truncated,
    /// Control frame violates RFC rules (fragmented or >125 bytes).
    InvalidControl,
    /// Frame exceeds implementation limit.
    TooLarge,
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebSocket error: {self:?}")
    }
}
impl std::error::Error for WsError {}

const WS_MAX_PAYLOAD: u64 = 16 * 1024 * 1024;

/// Encodes a frame. Clients must mask (`mask_key` `Some`); servers must not.
/// Spec: RFC 6455 §5.1/§5.3.
#[must_use]
pub fn encode_ws_frame(
    fin: bool,
    opcode: WsOpcode,
    payload: &[u8],
    mask_key: Option<[u8; 4]>,
) -> Vec<u8> {
    let op = match opcode {
        WsOpcode::Continuation => 0,
        WsOpcode::Text => 1,
        WsOpcode::Binary => 2,
        WsOpcode::Close => 8,
        WsOpcode::Ping => 9,
        WsOpcode::Pong => 10,
    };
    let mut out = vec![if fin { 0x80 | op } else { op }];
    let mask_bit = if mask_key.is_some() { 0x80 } else { 0 };
    let len = payload.len() as u64;
    if len < 126 {
        out.push(mask_bit | u8::try_from(len).unwrap_or(0));
    } else if u16::try_from(len).is_ok() {
        out.push(mask_bit | 126);
        out.extend_from_slice(&u16::try_from(len).unwrap_or(0).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&len.to_be_bytes());
    }
    if let Some(key) = mask_key {
        out.extend_from_slice(&key);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    } else {
        out.extend_from_slice(payload);
    }
    out
}

/// Incremental WebSocket frame decoder validating RFC 6455 §5 rules.
#[derive(Debug, Default)]
pub struct WsDecoder {
    buffer: Vec<u8>,
}

impl WsDecoder {
    /// Feeds bytes, returning complete frames.
    ///
    /// # Errors
    /// Returns protocol errors (reserved bits, bad opcodes, control violations, oversize).
    pub fn push(&mut self, input: &[u8]) -> Result<Vec<WsFrame>, WsError> {
        self.buffer.extend_from_slice(input);
        let mut frames = Vec::new();
        while let Some(frame_len) = self.complete_frame_len()? {
            let bytes: Vec<u8> = self.buffer.drain(..frame_len).collect();
            frames.push(parse_frame(&bytes)?);
        }
        Ok(frames)
    }

    fn complete_frame_len(&self) -> Result<Option<usize>, WsError> {
        if self.buffer.len() < 2 {
            return Ok(None);
        }
        let b1 = self.buffer.get(1).copied().unwrap_or_default();
        let masked = b1 & 0x80 != 0;
        let len7 = u64::from(b1 & 0x7F);
        let header =
            2 + if len7 == 126 {
                2
            } else if len7 == 127 {
                8
            } else {
                0
            } + if masked { 4 } else { 0 };
        if self.buffer.len() < header {
            return Ok(None);
        }
        let payload_len = match len7 {
            126 => u64::from(u16::from_be_bytes([
                self.buffer.get(2).copied().unwrap_or_default(),
                self.buffer.get(3).copied().unwrap_or_default(),
            ])),
            127 => {
                let mut bytes = [0u8; 8];
                for (i, byte) in bytes.iter_mut().enumerate() {
                    *byte = self.buffer.get(2 + i).copied().unwrap_or_default();
                }
                u64::from_be_bytes(bytes)
            }
            len => len,
        };
        validate_ws_length(len7, payload_len)?;
        if payload_len > WS_MAX_PAYLOAD {
            return Err(WsError::TooLarge);
        }
        let total =
            header.saturating_add(usize::try_from(payload_len).map_err(|_| WsError::TooLarge)?);
        Ok((self.buffer.len() >= total).then_some(total))
    }
}

/// RFC 6455 §5.2 length validation: extended lengths must be minimal encodings
/// ("the minimal number of bytes MUST be used"), and 64-bit lengths must have
/// the most significant bit zero.
fn validate_ws_length(len7: u64, payload_len: u64) -> Result<(), WsError> {
    match len7 {
        126 if payload_len < 126 => Err(WsError::Protocol),
        127 if payload_len >= (1u64 << 63) => Err(WsError::Protocol),
        127 if payload_len < 65_536 => Err(WsError::Protocol),
        _ => Ok(()),
    }
}

fn parse_frame(bytes: &[u8]) -> Result<WsFrame, WsError> {
    let b0 = bytes.first().copied().ok_or(WsError::Truncated)?;
    if b0 & 0x70 != 0 {
        return Err(WsError::Protocol);
    } // RSV1-3 without extension negotiation
    let fin = b0 & 0x80 != 0;
    let opcode = match b0 & 0x0F {
        0 => WsOpcode::Continuation,
        1 => WsOpcode::Text,
        2 => WsOpcode::Binary,
        8 => WsOpcode::Close,
        9 => WsOpcode::Ping,
        10 => WsOpcode::Pong,
        _ => return Err(WsError::Protocol),
    };
    let b1 = bytes.get(1).copied().unwrap_or_default();
    let masked = b1 & 0x80 != 0;
    let len7 = u64::from(b1 & 0x7F);
    let mut offset = 2usize;
    let payload_len = match len7 {
        126 => {
            let v = u64::from(u16::from_be_bytes([
                bytes.get(2).copied().unwrap_or_default(),
                bytes.get(3).copied().unwrap_or_default(),
            ]));
            offset += 2;
            v
        }
        127 => {
            let mut raw = [0u8; 8];
            for (i, byte) in raw.iter_mut().enumerate() {
                *byte = bytes.get(2 + i).copied().unwrap_or_default();
            }
            offset += 8;
            u64::from_be_bytes(raw)
        }
        len => len,
    };
    validate_ws_length(len7, payload_len)?;
    let is_control = matches!(opcode, WsOpcode::Close | WsOpcode::Ping | WsOpcode::Pong);
    if is_control && (!fin || payload_len > 125) {
        return Err(WsError::InvalidControl);
    }
    let mask = if masked {
        let key = [
            bytes.get(offset).copied().unwrap_or_default(),
            bytes.get(offset + 1).copied().unwrap_or_default(),
            bytes.get(offset + 2).copied().unwrap_or_default(),
            bytes.get(offset + 3).copied().unwrap_or_default(),
        ];
        offset += 4;
        Some(key)
    } else {
        None
    };
    let len = usize::try_from(payload_len).map_err(|_| WsError::TooLarge)?;
    let payload = bytes
        .get(offset..offset.saturating_add(len))
        .ok_or(WsError::Truncated)?;
    let payload = match mask {
        Some(key) => payload
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key[i % 4])
            .collect(),
        None => payload.to_vec(),
    };
    Ok(WsFrame {
        fin,
        opcode,
        payload,
        masked: mask.is_some(),
    })
}

/// Computes the `Sec-WebSocket-Accept` value. Spec: RFC 6455 §1.3 (GUID constant).
#[must_use]
pub fn websocket_accept_key(sec_websocket_key: &str) -> String {
    let mut ctx = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(sec_websocket_key.as_bytes());
    ctx.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(ctx.finish().as_ref())
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(char::from(T[usize::try_from((n >> 18) & 63).unwrap_or(0)]));
        out.push(char::from(T[usize::try_from((n >> 12) & 63).unwrap_or(0)]));
        out.push(if chunk.len() > 1 {
            char::from(T[usize::try_from((n >> 6) & 63).unwrap_or(0)])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(T[usize::try_from(n & 63).unwrap_or(0)])
        } else {
            '='
        });
    }
    out
}

/// Generates a client handshake request key (16 bytes, base64) from caller entropy.
#[must_use]
pub fn websocket_key(random16: [u8; 16]) -> String {
    base64_encode(&random16)
}

// ---------------------------------------------------------------------------
// SSE — HTML §9.2 server-sent events stream parser
// ---------------------------------------------------------------------------

/// A parsed SSE event. Spec: HTML §9.2.6 (dispatching the event).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    /// Concatenated data buffer (lines joined with `\n`).
    pub data: String,
    /// Event type (`message` when unset).
    pub event_type: String,
    /// Last event ID.
    pub id: String,
    /// Retry delay in milliseconds when a valid `retry` field was seen.
    pub retry_ms: Option<u64>,
}

/// Incremental UTF-8-decoded SSE parser operating on complete lines.
/// Spec: HTML §9.2.5–§9.2.6.
#[derive(Debug, Default)]
pub struct SseParser {
    data: String,
    event_type: String,
    id: String,
    retry_ms: Option<u64>,
    input_tail: Vec<u8>,
}

impl SseParser {
    /// Feeds raw bytes; returns events completed by blank lines.
    /// Invalid UTF-8 is replaced per HTML §9.2.4 encoding rules.
    #[must_use]
    pub fn push(&mut self, input: &[u8]) -> Vec<SseEvent> {
        self.input_tail.extend_from_slice(input);
        let mut events = Vec::new();
        while let Some(pos) = self
            .input_tail
            .iter()
            .position(|b| matches!(b, b'\n' | b'\r'))
        {
            // HTML §9.2.7: CR terminates a line, and a CR immediately followed
            // by LF is a single line ending. When CR is the final buffered byte we
            // cannot yet know whether LF arrives in the next chunk, so defer the
            // decision instead of emitting a spurious empty line (which would
            // dispatch a duplicate event when the CRLF pair straddles chunks).
            if self.input_tail.get(pos) == Some(&b'\r')
                && pos.saturating_add(1) == self.input_tail.len()
            {
                break;
            }
            let mut line: Vec<u8> = self.input_tail.drain(..=pos).collect();
            let term = line.pop().unwrap_or_default();
            if term == b'\r' && self.input_tail.first() == Some(&b'\n') {
                drop(self.input_tail.drain(..1));
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            if line.is_empty() {
                if let Some(event) = self.dispatch() {
                    events.push(event);
                }
            } else {
                self.process_line(&line);
            }
        }
        events
    }

    fn process_line(&mut self, line: &str) {
        if line.starts_with(':') {
            return;
        } // comment
        let (field, value) = line
            .split_once(':')
            .map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "data" => {
                // HTML §9.2.8 process-field: "append the field value to the data
                // buffer, then append a single U+000A LINE FEED" — EVERY data
                // line, including empty ones. Joining conditionally on non-empty
                // content collapsed leading empty data lines out of existence.
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => value.clone_into(&mut self.event_type),
            "id" => {
                if !value.contains('\0') {
                    value.clone_into(&mut self.id);
                }
            }
            "retry" => {
                if let Ok(ms) = value.parse::<u64>() {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        // HTML §9.2.8 dispatch step 1: "If the data buffer is an empty string, set
        // the data buffer and the event type buffer to the empty string and return."
        // No event fires for a blank line that carries no data.
        if self.data.is_empty() {
            self.event_type.clear();
            return None;
        }
        // HTML §9.2.8 dispatch step 3: "If the data buffer's last character is a
        // U+000A LINE FEED character, then remove the last character."
        let mut data = std::mem::take(&mut self.data);
        if data.ends_with('\n') {
            data.pop();
        }
        let event = SseEvent {
            data,
            event_type: if self.event_type.is_empty() {
                "message".to_owned()
            } else {
                std::mem::take(&mut self.event_type)
            },
            id: self.id.clone(),
            retry_ms: self.retry_ms.take(),
        };
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_vector() {
        // RFC 6455 §1.3 example.
        assert_eq!(
            websocket_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frame_round_trip_masked_and_control_rules() -> Result<(), WsError> {
        let wire = encode_ws_frame(true, WsOpcode::Text, b"hello", Some([1, 2, 3, 4]));
        let mut decoder = WsDecoder::default();
        let frames = decoder.push(&wire)?;
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames.first().map(|f| f.payload.as_slice()),
            Some(b"hello".as_slice())
        );
        // Fragmented control frame must be rejected: FIN=0 opcode=9 len=0
        assert_eq!(
            decoder.push(&[0x09, 0x00]).map(|_| ()),
            Err(WsError::InvalidControl)
        );
        Ok(())
    }

    #[test]
    fn parses_sse_stream_across_chunks() {
        let mut parser = SseParser::default();
        assert_eq!(parser.push(b"data: par").len(), 0);
        let events = parser.push(b"tial\nevent: custom\nid: 7\n\ndata: x\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(
            events
                .first()
                .map(|e| (e.data.as_str(), e.event_type.as_str(), e.id.as_str())),
            Some(("partial", "custom", "7"))
        );
        assert_eq!(
            events.get(1).map(|e| e.event_type.as_str()),
            Some("message")
        );
    }

    #[test]
    fn non_minimal_extended_lengths_are_rejected() {
        let mut decoder = WsDecoder::default();
        // 16-bit extended length carrying 125 — must have used 7-bit form.
        assert_eq!(
            decoder.push(&[0x81, 126, 0, 125]).map(|_| ()),
            Err(WsError::Protocol)
        );
        decoder.buffer.clear();
        // 64-bit extended length carrying 1000 — must have used 16-bit form.
        let mut wire = vec![0x81, 127, 0, 0, 0, 0, 0, 0, 0x03, 0xE8];
        assert_eq!(decoder.push(&wire).map(|_| ()), Err(WsError::Protocol));
        decoder.buffer.clear();
        // 64-bit length with the most significant bit set — always forbidden.
        wire = vec![0x81, 127, 0x80, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decoder.push(&wire).map(|_| ()), Err(WsError::Protocol));
        decoder.buffer.clear();
        // Legal minimal encodings still pass: 126 encoded in 16-bit form needs payload.
        // (header-only check: no Protocol error, just incomplete)
        let legal = decoder.push(&[0x81, 126, 0, 126]);
        assert!(legal.is_ok());
    }

    #[test]
    fn sse_split_crlf_does_not_duplicate_events() {
        // Adversarial chunking: CR arrives at the end of one chunk, LF starts the next.
        let mut parser = SseParser::default();
        assert!(
            parser.push(b"data: hello\r").is_empty(),
            "trailing CR must defer"
        );
        let events = parser.push(b"\n\r\n");
        assert_eq!(events.len(), 1, "exactly one event for one data block");
        assert_eq!(events.first().map(|e| e.data.as_str()), Some("hello"));
    }

    #[test]
    fn sse_blank_line_without_data_dispatches_nothing() {
        let mut parser = SseParser::default();
        // HTML §9.2.8: empty data buffer means no event fires, but the event
        // type buffer is still reset.
        let ev = parser.push(b"event: ping\n\n");
        assert!(ev.is_empty(), "{ev:?}");
        let ev = parser.push(b"\n\n\n");
        assert!(ev.is_empty(), "{ev:?}");
        // Comment-only blocks never dispatch either.
        let ev = parser.push(b": keepalive\n\n");
        assert!(ev.is_empty(), "{ev:?}");
        // And a following real event still works after the suppressed ones.
        let events = parser.push(b"data: x\n\n");
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn sse_lone_cr_line_endings_work() {
        let mut parser = SseParser::default();
        // Classic Mac-style CR-only line endings in a single chunk (CR followed
        // by more data is unambiguous).
        let events = parser.push(b"data: a\r\rdata: b\r\r");
        // The final CR sits exactly at the buffer end: the parser cannot yet tell
        // whether an LF follows, so the second event is deferred (not lost).
        assert_eq!(events.len(), 1);
        assert_eq!(events.first().map(|e| e.data.as_str()), Some("a"));
        // Any further input resolves the pending CR and completes the event.
        let rest = parser.push(b"data: c\n\n");
        assert!(!rest.is_empty(), "expected events, got none");
        assert_eq!(rest.first().map(|e| e.data.as_str()), Some("b"));
        assert_eq!(rest.get(1).map(|e| e.data.as_str()), Some("c"));
    }
}
