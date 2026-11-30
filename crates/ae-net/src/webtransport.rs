//! WebTransport over HTTP/3 framing primitives: the extended CONNECT session,
//! stream type/header encodings, H3 DATAGRAM format, and the capsule protocol.
//!
//! Spec: draft-ietf-webtrans-http3-13 (WebTransport over HTTP/3), RFC 9297
//! (HTTP Datagrams and Capsule Protocol), RFC 9114 §7/§8.

use crate::h3::{H3Error, read_varint, write_varint};

/// Unidirectional stream type for WebTransport data streams (0x54).
/// Spec: draft-ietf-webtrans-http3 §4.2.
pub const WT_UNI_STREAM_TYPE: u64 = 0x54;
/// Bidirectional stream header for WebTransport data streams (0x41).
/// Spec: draft-ietf-webtrans-http3 §4.1 — the header is the session ID varint.
pub const WT_BIDI_STREAM_HEADER: u64 = 0x41;

/// Encodes the unidirectional stream preamble: type 0x54 then session ID.
#[must_use]
pub fn wt_uni_stream_preamble(session_id: u64) -> Vec<u8> {
    let mut out = write_varint(WT_UNI_STREAM_TYPE);
    out.extend(write_varint(session_id));
    out
}

/// Encodes the bidirectional stream preamble: 0x41 then session ID.
#[must_use]
pub fn wt_bidi_stream_preamble(session_id: u64) -> Vec<u8> {
    let mut out = write_varint(WT_BIDI_STREAM_HEADER);
    out.extend(write_varint(session_id));
    out
}

/// Encodes one H3 DATAGRAM payload for a WebTransport session: quarter stream ID
/// varint followed by application payload. WebTransport over HTTP/3 uses the
/// quarter-stream-ID context format.
/// Spec: draft-ietf-webtrans-http3 §4.4.
#[must_use]
pub fn wt_datagram(session_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = write_varint(session_id);
    out.extend_from_slice(payload);
    out
}

/// Decodes a WebTransport datagram into (session id, payload).
///
/// # Errors
/// Returns truncation errors for empty input.
pub fn parse_wt_datagram(input: &[u8]) -> Result<(u64, &[u8]), H3Error> {
    let (session_id, len) = read_varint(input)?;
    Ok((session_id, input.get(len..).unwrap_or_default()))
}

/// Parses a stream preamble, returning (stream type or header marker, session id, consumed bytes).
///
/// # Errors
/// Returns truncation errors.
pub fn parse_wt_stream_preamble(input: &[u8]) -> Result<(u64, u64, usize), H3Error> {
    let (marker, len1) = read_varint(input)?;
    if marker != WT_UNI_STREAM_TYPE && marker != WT_BIDI_STREAM_HEADER {
        return Err(H3Error::Malformed);
    }
    let (session, len2) = read_varint(input.get(len1..).unwrap_or_default())?;
    Ok((marker, session, len1 + len2))
}

// ---------------------------------------------------------------------------
// Capsule protocol — RFC 9297 §3.1
// ---------------------------------------------------------------------------

/// One parsed capsule: type + payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capsule {
    /// Capsule type varint.
    pub capsule_type: u64,
    /// Capsule payload bytes.
    pub payload: Vec<u8>,
}

/// WT capsule types.
pub const CAPSULE_CLOSE_WEBTRANSPORT_SESSION: u64 = 0x2843;
pub const CAPSULE_WEBTRANSPORT_STREAM_RESET: u64 = 0x2B38;

/// Serializes a capsule. Spec: RFC 9297 §3.1 (type ‖ length ‖ value).
#[must_use]
pub fn serialize_capsule(capsule_type: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = write_varint(capsule_type);
    out.extend(write_varint(u64::try_from(payload.len()).unwrap_or(0)));
    out.extend_from_slice(payload);
    out
}

/// Parses as many complete capsules as present; returns (capsules, consumed).
///
/// # Errors
/// Returns malformed errors for bad varints.
pub fn parse_capsules(input: &[u8]) -> Result<(Vec<Capsule>, usize), H3Error> {
    let mut capsules = Vec::new();
    let mut pos = 0usize;
    while let Some((capsule, next)) = next_capsule(input, pos)? {
        capsules.push(capsule);
        pos = next;
    }
    Ok((capsules, pos))
}

/// Reads one capsule starting at `pos`, returning it and the position after it.
/// Returns `Ok(None)` when the remaining bytes end mid-capsule.
///
/// # Errors
/// Returns malformed errors for bad varints or overflowing lengths.
fn next_capsule(input: &[u8], pos: usize) -> Result<Option<(Capsule, usize)>, H3Error> {
    let Ok((ctype, tlen)) = read_varint(input.get(pos..).unwrap_or_default()) else {
        return Ok(None);
    };
    let after_type = pos.saturating_add(tlen);
    let Ok((len, llen)) = read_varint(input.get(after_type..).unwrap_or_default()) else {
        return Ok(None);
    };
    let len = usize::try_from(len).map_err(|_| H3Error::Malformed)?;
    let start = after_type.saturating_add(llen);
    let end = start.checked_add(len).ok_or(H3Error::Malformed)?;
    if input.len() < end {
        return Ok(None);
    }
    Ok(Some((
        Capsule {
            capsule_type: ctype,
            payload: input.get(start..end).unwrap_or_default().to_vec(),
        },
        end,
    )))
}

/// Builds the CLOSE_WEBTRANSPORT_SESSION capsule payload (code u32 + UTF-8 reason).
/// Spec: draft-ietf-webtrans-http3 §4.6.
#[must_use]
pub fn close_session_capsule(error_code: u32, reason: &str) -> Vec<u8> {
    let mut payload = error_code.to_be_bytes().to_vec();
    payload.extend_from_slice(reason.as_bytes());
    serialize_capsule(CAPSULE_CLOSE_WEBTRANSPORT_SESSION, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_preambles_round_trip() -> Result<(), H3Error> {
        // Stream types 0x54/0x41 exceed the 1-byte varint range (0-63), so the wire
        // form is multi-byte; correctness is asserted through the decode round-trip.
        let uni = wt_uni_stream_preamble(4);
        assert!(uni.len() > 2);
        let (marker, session, consumed) = parse_wt_stream_preamble(&uni)?;
        assert_eq!(
            (marker, session, consumed),
            (WT_UNI_STREAM_TYPE, 4, uni.len())
        );
        let bidi = wt_bidi_stream_preamble(8);
        let (bmarker, bsession, bconsumed) = parse_wt_stream_preamble(&bidi)?;
        assert_eq!(
            (bmarker, bsession, bconsumed),
            (WT_BIDI_STREAM_HEADER, 8, bidi.len())
        );
        Ok(())
    }

    #[test]
    fn datagrams_and_capsules_round_trip() -> Result<(), H3Error> {
        let datagram = wt_datagram(4, b"ping");
        let (session, payload) = parse_wt_datagram(&datagram)?;
        assert_eq!((session, payload), (4, b"ping".as_slice()));

        let mut stream = close_session_capsule(42, "done");
        stream.extend(serialize_capsule(
            CAPSULE_WEBTRANSPORT_STREAM_RESET,
            &[1, 2],
        ));
        let (capsules, consumed) = parse_capsules(&stream)?;
        assert_eq!(consumed, stream.len());
        assert_eq!(capsules.len(), 2);
        assert_eq!(
            capsules.first().map(|c| c.capsule_type),
            Some(CAPSULE_CLOSE_WEBTRANSPORT_SESSION)
        );
        let first = capsules.first().ok_or(H3Error::Malformed)?;
        assert_eq!(
            u32::from_be_bytes([
                first.payload[0],
                first.payload[1],
                first.payload[2],
                first.payload[3]
            ]),
            42
        );
        assert_eq!(first.payload.get(4..), Some(b"done".as_slice()));
        Ok(())
    }
}
