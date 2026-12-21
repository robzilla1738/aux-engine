//! HTTP/3 wire codecs: QUIC variable-length integers (RFC 9000 §16), HTTP/3 frame
//! codec (RFC 9114 §7), and QPACK encoder/decoder (RFC 9204) operating in the
//! interoperable static-table mode — an encoder is explicitly permitted never to
//! use the dynamic table, and this decoder fully handles static-indexed and
//! literal representations. Dynamic-table-capable peers must negotiate
//! `SETTINGS_QPACK_MAX_TABLE_CAPACITY=0`, which this implementation emits.
//!
//! Spec: RFC 9114, RFC 9204, RFC 9000.

use std::fmt;

/// QUIC varint errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H3Error {
    /// Input ended early.
    Truncated,
    /// Malformed frame or instruction.
    Malformed,
    /// Peer used dynamic-table entries we did not permit (capacity zero).
    DynamicTableForbidden,
    /// HUFFMAN errors inside QPACK strings (shares HPACK Huffman table).
    Huffman,
    /// SETTINGS identifier/value violation (RFC 9114 §7.2.4 H3_SETTINGS_ERROR).
    SettingsError,
}

impl fmt::Display for H3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP/3 error: {self:?}")
    }
}
impl std::error::Error for H3Error {}

/// Reads a QUIC variable-length integer. Returns `(value, bytes_consumed)`.
/// Spec: RFC 9000 §16 — two high bits encode length 1/2/4/8.
///
/// # Errors
/// Returns truncation errors for short input.
pub fn read_varint(input: &[u8]) -> Result<(u64, usize), H3Error> {
    let first = input.first().copied().ok_or(H3Error::Truncated)?;
    let len = 1usize << (first >> 6);
    if input.len() < len {
        return Err(H3Error::Truncated);
    }
    let mut value = u64::from(first & 0x3F);
    for byte in input.get(1..len).unwrap_or_default() {
        value = (value << 8) | u64::from(*byte);
    }
    Ok((value, len))
}

/// Writes a QUIC variable-length integer in minimal encoding.
#[must_use]
pub fn write_varint(value: u64) -> Vec<u8> {
    if value < 64 {
        vec![u8::try_from(value).unwrap_or(0)]
    } else if value < 16_384 {
        let v = u16::try_from(value | 0x4000).unwrap_or(0);
        v.to_be_bytes().to_vec()
    } else if value < 1_073_741_824 {
        let v = u32::try_from(value | 0x8000_0000).unwrap_or(0);
        v.to_be_bytes().to_vec()
    } else {
        (value | 0xC000_0000_0000_0000).to_be_bytes().to_vec()
    }
}

// ---------------------------------------------------------------------------
// HTTP/3 frames — RFC 9114 §7.2
// ---------------------------------------------------------------------------

/// HTTP/3 frame types. Unknown types must be skipped per RFC 9114 §7.2.1/§9.
pub const H3_FRAME_DATA: u64 = 0x0;
pub const H3_FRAME_HEADERS: u64 = 0x1;
pub const H3_FRAME_CANCEL_PUSH: u64 = 0x3;
pub const H3_FRAME_SETTINGS: u64 = 0x4;
pub const H3_FRAME_PUSH_PROMISE: u64 = 0x5;
pub const H3_FRAME_GOAWAY: u64 = 0x7;
pub const H3_FRAME_MAX_PUSH_ID: u64 = 0xD;
pub const H3_FRAME_WEBTRANSPORT_STREAM: u64 = 0x41;

/// One HTTP/3 frame with raw payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H3Frame {
    /// Frame type varint.
    pub frame_type: u64,
    /// Raw payload bytes.
    pub payload: Vec<u8>,
}

impl H3Frame {
    /// Serializes as `type varint ‖ length varint ‖ payload`.
    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = write_varint(self.frame_type);
        out.extend(write_varint(u64::try_from(self.payload.len()).unwrap_or(0)));
        out.extend_from_slice(&self.payload);
        out
    }

    /// Incremental parse of a frame sequence. Returns `(frames, consumed_bytes)`.
    /// Incomplete trailing frames remain unconsumed for the caller to buffer.
    ///
    /// # Errors
    /// Returns malformed errors for bad varints.
    pub fn parse_all(input: &[u8]) -> Result<(Vec<H3Frame>, usize), H3Error> {
        let mut frames = Vec::new();
        let mut pos = 0usize;
        while let Some((frame, next)) = next_frame(input, pos)? {
            frames.push(frame);
            pos = next;
        }
        Ok((frames, pos))
    }
}

/// Reads one H3 frame starting at `pos`, returning the frame and the position
/// after it. Returns `Ok(None)` when the remaining bytes end mid-frame — the
/// caller keeps them buffered for the next chunk.
///
/// # Errors
/// Returns malformed errors for bad varints or overflowing lengths.
fn next_frame(input: &[u8], pos: usize) -> Result<Option<(H3Frame, usize)>, H3Error> {
    let Ok((frame_type, tlen)) = read_varint(input.get(pos..).unwrap_or_default()) else {
        return Ok(None);
    };
    let after_type = pos.saturating_add(tlen);
    let Ok((len, len_len)) = read_varint(input.get(after_type..).unwrap_or_default()) else {
        return Ok(None);
    };
    let len = usize::try_from(len).map_err(|_| H3Error::Malformed)?;
    let start = after_type.saturating_add(len_len);
    let end = start.checked_add(len).ok_or(H3Error::Malformed)?;
    if input.len() < end {
        return Ok(None);
    }
    Ok(Some((
        H3Frame {
            frame_type,
            payload: input.get(start..end).unwrap_or_default().to_vec(),
        },
        end,
    )))
}

/// Parses and validates an HTTP/3 SETTINGS frame payload.
///
/// Spec: RFC 9114 §7.2.4 — each setting is a varint identifier and varint
/// value; duplicate identifiers, reserved HTTP/2 setting identifiers
/// (0x2, 0x3, 0x4, 0x5), and boolean settings with a value other than 0 or 1
/// are connection errors of type H3_SETTINGS_ERROR. Unknown identifiers are
/// returned for extensibility (the caller ignores them).
///
/// # Errors
/// Returns [`H3Error::SettingsError`] for settings protocol violations and
/// [`H3Error::Truncated`] for an incomplete varint.
pub fn parse_h3_settings(payload: &[u8]) -> Result<Vec<(u64, u64)>, H3Error> {
    let mut position = 0usize;
    let mut settings: Vec<(u64, u64)> = Vec::new();
    while position < payload.len() {
        let (identifier, id_len) = read_varint(payload.get(position..).ok_or(H3Error::Truncated)?)?;
        position = position.checked_add(id_len).ok_or(H3Error::Malformed)?;
        let (value, value_len) = read_varint(payload.get(position..).ok_or(H3Error::Truncated)?)?;
        position = position.checked_add(value_len).ok_or(H3Error::Malformed)?;
        // RFC 9114 §7.2.4: setting identifiers 0x2, 0x3, 0x4, 0x5 are reserved
        // (HTTP/2 settings) and MUST be treated as H3_SETTINGS_ERROR.
        if matches!(identifier, 0x2..=0x5) {
            return Err(H3Error::SettingsError);
        }
        if settings.iter().any(|(existing, _)| *existing == identifier) {
            return Err(H3Error::SettingsError);
        }
        // Boolean-valued settings: SETTINGS_ENABLE_CONNECT_PROTOCOL (0x8),
        // H3_DATAGRAM (0x33), SETTINGS_ENABLE_WEBTRANSPORT (0x2b603742).
        if matches!(identifier, 0x8 | 0x33 | 0x2b60_3742) && value > 1 {
            return Err(H3Error::SettingsError);
        }
        settings.push((identifier, value));
    }
    Ok(settings)
}

/// Encodes the H3 SETTINGS frame advertising QPACK capacity zero and WebTransport
/// (H3_DATAGRAM) support control.
/// Spec: RFC 9114 §7.2.4 — SETTINGS identifiers are varints.
#[must_use]
pub fn h3_settings(enable_webtransport: bool) -> H3Frame {
    let mut payload = Vec::new();
    // QPACK_MAX_TABLE_CAPACITY (0x1) = 0 — decoder-only static mode.
    payload.extend(write_varint(0x1));
    payload.extend(write_varint(0));
    // QPACK_BLOCKED_STREAMS (0x7) = 0.
    payload.extend(write_varint(0x7));
    payload.extend(write_varint(0));
    if enable_webtransport {
        // SETTINGS_ENABLE_WEBTRANSPORT (0x2b603742) = 1 per RFC 9220/draft.
        payload.extend(write_varint(0x2b60_3742));
        payload.extend(write_varint(1));
        // H3_DATAGRAM (0x33) = 1 per RFC 9297.
        payload.extend(write_varint(0x33));
        payload.extend(write_varint(1));
    }
    H3Frame {
        frame_type: H3_FRAME_SETTINGS,
        payload,
    }
}

// ---------------------------------------------------------------------------
// QPACK — RFC 9204, static-table mode
// ---------------------------------------------------------------------------

/// QPACK static table entries needed by clients and servers (RFC 9204 Appendix A);
/// index 0 `:authority` … index 17 `user-agent` subset plus common entries.
/// RFC 9204 Appendix A static table — all 99 entries, extracted against the
/// reference implementation (ls-qpack) for whitespace fidelity in wrapped values.
const QPACK_STATIC: &[(&[u8], &[u8])] = &[
    (b":authority", b""),                                    // 0
    (b":path", b"/"),                                        // 1
    (b"age", b"0"),                                          // 2
    (b"content-disposition", b""),                           // 3
    (b"content-length", b"0"),                               // 4
    (b"cookie", b""),                                        // 5
    (b"date", b""),                                          // 6
    (b"etag", b""),                                          // 7
    (b"if-modified-since", b""),                             // 8
    (b"if-none-match", b""),                                 // 9
    (b"last-modified", b""),                                 // 10
    (b"link", b""),                                          // 11
    (b"location", b""),                                      // 12
    (b"referer", b""),                                       // 13
    (b"set-cookie", b""),                                    // 14
    (b":method", b"CONNECT"),                                // 15
    (b":method", b"DELETE"),                                 // 16
    (b":method", b"GET"),                                    // 17
    (b":method", b"HEAD"),                                   // 18
    (b":method", b"OPTIONS"),                                // 19
    (b":method", b"POST"),                                   // 20
    (b":method", b"PUT"),                                    // 21
    (b":scheme", b"http"),                                   // 22
    (b":scheme", b"https"),                                  // 23
    (b":status", b"103"),                                    // 24
    (b":status", b"200"),                                    // 25
    (b":status", b"304"),                                    // 26
    (b":status", b"404"),                                    // 27
    (b":status", b"503"),                                    // 28
    (b"accept", b"*/*"),                                     // 29
    (b"accept", b"application/dns-message"),                 // 30
    (b"accept-encoding", b"gzip, deflate, br"),              // 31
    (b"accept-ranges", b"bytes"),                            // 32
    (b"access-control-allow-headers", b"cache-control"),     // 33
    (b"access-control-allow-headers", b"content-type"),      // 34
    (b"access-control-allow-origin", b"*"),                  // 35
    (b"cache-control", b"max-age=0"),                        // 36
    (b"cache-control", b"max-age=2592000"),                  // 37
    (b"cache-control", b"max-age=604800"),                   // 38
    (b"cache-control", b"no-cache"),                         // 39
    (b"cache-control", b"no-store"),                         // 40
    (b"cache-control", b"public, max-age=31536000"),         // 41
    (b"content-encoding", b"br"),                            // 42
    (b"content-encoding", b"gzip"),                          // 43
    (b"content-type", b"application/dns-message"),           // 44
    (b"content-type", b"application/javascript"),            // 45
    (b"content-type", b"application/json"),                  // 46
    (b"content-type", b"application/x-www-form-urlencoded"), // 47
    (b"content-type", b"image/gif"),                         // 48
    (b"content-type", b"image/jpeg"),                        // 49
    (b"content-type", b"image/png"),                         // 50
    (b"content-type", b"text/css"),                          // 51
    (b"content-type", b"text/html; charset=utf-8"),          // 52
    (b"content-type", b"text/plain"),                        // 53
    (b"content-type", b"text/plain;charset=utf-8"),          // 54
    (b"range", b"bytes=0-"),                                 // 55
    (b"strict-transport-security", b"max-age=31536000"),     // 56
    (
        b"strict-transport-security",
        b"max-age=31536000; includesubdomains",
    ), // 57
    (
        b"strict-transport-security",
        b"max-age=31536000; includesubdomains; preload",
    ), // 58
    (b"vary", b"accept-encoding"),                           // 59
    (b"vary", b"origin"),                                    // 60
    (b"x-content-type-options", b"nosniff"),                 // 61
    (b"x-xss-protection", b"1; mode=block"),                 // 62
    (b":status", b"100"),                                    // 63
    (b":status", b"204"),                                    // 64
    (b":status", b"206"),                                    // 65
    (b":status", b"302"),                                    // 66
    (b":status", b"400"),                                    // 67
    (b":status", b"403"),                                    // 68
    (b":status", b"421"),                                    // 69
    (b":status", b"425"),                                    // 70
    (b":status", b"500"),                                    // 71
    (b"accept-language", b""),                               // 72
    (b"access-control-allow-credentials", b"FALSE"),         // 73
    (b"access-control-allow-credentials", b"TRUE"),          // 74
    (b"access-control-allow-headers", b"*"),                 // 75
    (b"access-control-allow-methods", b"get"),               // 76
    (b"access-control-allow-methods", b"get, post, options"), // 77
    (b"access-control-allow-methods", b"options"),           // 78
    (b"access-control-expose-headers", b"content-length"),   // 79
    (b"access-control-request-headers", b"content-type"),    // 80
    (b"access-control-request-method", b"get"),              // 81
    (b"access-control-request-method", b"post"),             // 82
    (b"alt-svc", b"clear"),                                  // 83
    (b"authorization", b""),                                 // 84
    (
        b"content-security-policy",
        b"script-src 'none'; object-src 'none'; base-uri 'none'",
    ), // 85
    (b"early-data", b"1"),                                   // 86
    (b"expect-ct", b""),                                     // 87
    (b"forwarded", b""),                                     // 88
    (b"if-range", b""),                                      // 89
    (b"origin", b""),                                        // 90
    (b"purpose", b"prefetch"),                               // 91
    (b"server", b""),                                        // 92
    (b"timing-allow-origin", b"*"),                          // 93
    (b"upgrade-insecure-requests", b"1"),                    // 94
    (b"user-agent", b""),                                    // 95
    (b"x-forwarded-for", b""),                               // 96
    (b"x-frame-options", b"deny"),                           // 97
    (b"x-frame-options", b"sameorigin"),                     // 98
];

/// One QPACK header field (name/value bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QpackField {
    /// Field name bytes.
    pub name: Vec<u8>,
    /// Field value bytes.
    pub value: Vec<u8>,
}

pub(crate) fn qpack_write_int_pub(out: &mut Vec<u8>, prefix_bits: u8, high_bits: u8, value: u64) {
    qpack_write_integer_impl(out, prefix_bits, high_bits, value);
}

fn qpack_write_integer_impl(out: &mut Vec<u8>, prefix_bits: u8, high_bits: u8, value: u64) {
    let max = (1u64 << prefix_bits) - 1;
    if value < max {
        out.push(high_bits | u8::try_from(value).unwrap_or(0));
        return;
    }
    out.push(high_bits | u8::try_from(max).unwrap_or(0));
    let mut remaining = value - max;
    while remaining >= 128 {
        out.push(u8::try_from(remaining % 128).unwrap_or(0) | 0x80);
        remaining /= 128;
    }
    out.push(u8::try_from(remaining).unwrap_or(0));
}

pub(crate) fn qpack_read_int_pub(
    input: &[u8],
    pos: &mut usize,
    prefix_bits: u8,
) -> Result<u64, H3Error> {
    qpack_read_integer_impl(input, pos, prefix_bits)
}

fn qpack_read_integer_impl(input: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<u64, H3Error> {
    let first = input.get(*pos).copied().ok_or(H3Error::Truncated)?;
    *pos += 1;
    let max = (1u64 << prefix_bits) - 1;
    let mut value = u64::from(first) & max;
    if value < max {
        return Ok(value);
    }
    let mut shift = 0u32;
    loop {
        let byte = input.get(*pos).copied().ok_or(H3Error::Truncated)?;
        *pos += 1;
        if shift > 56 {
            return Err(H3Error::Malformed);
        }
        value = value
            .checked_add(u64::from(byte & 0x7F) << shift)
            .ok_or(H3Error::Malformed)?;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

pub(crate) fn qpack_write_string_pub(
    out: &mut Vec<u8>,
    prefix_bits: u8,
    high_bits: u8,
    value: &[u8],
) {
    qpack_write_string_impl(out, prefix_bits, high_bits, value);
}

fn qpack_write_string_impl(out: &mut Vec<u8>, prefix_bits: u8, high_bits: u8, value: &[u8]) {
    qpack_write_integer_impl(
        out,
        prefix_bits,
        high_bits,
        u64::try_from(value.len()).unwrap_or(u64::MAX),
    );
    out.extend_from_slice(value);
}

pub(crate) fn qpack_read_string_pub(
    input: &[u8],
    pos: &mut usize,
    prefix_bits: u8,
) -> Result<Vec<u8>, H3Error> {
    qpack_read_string_impl(input, pos, prefix_bits)
}

fn qpack_read_string_impl(
    input: &[u8],
    pos: &mut usize,
    prefix_bits: u8,
) -> Result<Vec<u8>, H3Error> {
    let huffman = input.get(*pos).copied().ok_or(H3Error::Truncated)? & (1 << prefix_bits) != 0;
    let len = qpack_read_integer_impl(input, pos, prefix_bits)?;
    let len = usize::try_from(len).map_err(|_| H3Error::Malformed)?;
    let end = pos.checked_add(len).ok_or(H3Error::Malformed)?;
    let bytes = input.get(*pos..end).ok_or(H3Error::Truncated)?;
    *pos = end;
    if huffman {
        crate::hpack_huffman::huffman_decode(bytes).map_err(|_| H3Error::Huffman)
    } else {
        Ok(bytes.to_vec())
    }
}

/// Static table lookup by index for QPACK codec modules.
pub(crate) fn qpack_static_entry(index: u64) -> Option<(&'static [u8], &'static [u8])> {
    QPACK_STATIC.get(usize::try_from(index).ok()?).copied()
}

/// Encodes a field section in static-only mode.
/// Spec: RFC 9204 §4.5 — the Required Insert Count is always zero; prefix bytes `0x00 0x00`.
#[must_use]
pub fn qpack_encode(fields: &[QpackField]) -> Vec<u8> {
    let mut out = vec![0x00, 0x00]; // Required Insert Count = 0, Base = 0
    for field in fields {
        if let Some(index) = QPACK_STATIC
            .iter()
            .position(|(n, v)| *n == field.name.as_slice() && *v == field.value.as_slice())
        {
            // §4.5.4 Indexed Field Line: '1' 'T=1 static' 6-bit index
            qpack_write_integer_impl(&mut out, 6, 0xC0, u64::try_from(index).unwrap_or(0));
        } else if let Some(index) = QPACK_STATIC
            .iter()
            .position(|(n, _)| *n == field.name.as_slice())
        {
            // §4.5.6 Literal with static name reference: '0101' + 4-bit index
            qpack_write_integer_impl(&mut out, 4, 0x50, u64::try_from(index).unwrap_or(0));
            qpack_write_string_impl(&mut out, 7, 0, &field.value);
        } else {
            // §4.5.7 Literal Field Line with Literal Name: '001' N=0 H+3-bit name len
            qpack_write_string_impl(&mut out, 3, 0x20, &field.name);
            qpack_write_string_impl(&mut out, 7, 0, &field.value);
        }
    }
    out
}

/// Decodes a field section encoded with Insert Count zero.
/// Spec: RFC 9204 §4.5.1 — nonzero Required Insert Count is a connection error here
/// because SETTINGS_QPACK_MAX_TABLE_CAPACITY=0 forbids encoder dynamic use.
///
/// # Errors
/// Returns dynamic-table-forbidden or malformed errors.
pub fn qpack_decode(input: &[u8]) -> Result<Vec<QpackField>, H3Error> {
    let mut pos = 0usize;
    let ric = qpack_read_integer_impl(input, &mut pos, 8)?;
    if ric != 0 {
        return Err(H3Error::DynamicTableForbidden);
    }
    let _base = qpack_read_integer_impl(input, &mut pos, 7)?; // Base
    let mut fields = Vec::new();
    while pos < input.len() {
        let first = input.get(pos).copied().ok_or(H3Error::Truncated)?;
        if first & 0x80 != 0 {
            // Indexed field line; T bit 0x40: 1=static, 0=dynamic
            let index = qpack_read_integer_impl(input, &mut pos, 6)?;
            if first & 0x40 == 0 {
                return Err(H3Error::DynamicTableForbidden);
            }
            let (name, value) = QPACK_STATIC
                .get(usize::try_from(index).map_err(|_| H3Error::Malformed)?)
                .ok_or(H3Error::Malformed)?;
            fields.push(QpackField {
                name: (*name).to_vec(),
                value: (*value).to_vec(),
            });
        } else if first & 0xC0 == 0x40 {
            // RFC 9204 §4.5.6: Literal Field Line With Name Reference '01NTxxxx'.
            // N bit (0x20) = never-indexed, T bit (0x10): 1 = static, 0 = dynamic.
            if first & 0x10 == 0 {
                return Err(H3Error::DynamicTableForbidden);
            }
            let index = qpack_read_integer_impl(input, &mut pos, 4)?;
            let (name, _) = QPACK_STATIC
                .get(usize::try_from(index).map_err(|_| H3Error::Malformed)?)
                .ok_or(H3Error::Malformed)?;
            let value = qpack_read_string_impl(input, &mut pos, 7)?;
            fields.push(QpackField {
                name: (*name).to_vec(),
                value,
            });
        } else if first & 0xE0 == 0x20 {
            // Literal with literal name '001NHxxx'
            let name = qpack_read_string_impl(input, &mut pos, 3)?;
            let value = qpack_read_string_impl(input, &mut pos, 7)?;
            fields.push(QpackField { name, value });
        } else {
            // Post-base indexed/literal forms reference the dynamic table.
            return Err(H3Error::DynamicTableForbidden);
        }
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_rfc9000_vectors() -> Result<(), H3Error> {
        assert_eq!(write_varint(63), vec![0x3F]);
        assert_eq!(write_varint(64), vec![0x40, 0x40]);
        // RFC 9000 Appendix A.1: 15293 = 0x7bbd 2-byte 0x7b 0xbd... verify round trips.
        for value in [
            0,
            1,
            63,
            64,
            15_293,
            16_383,
            16_384,
            1_073_741_823,
            1_073_741_824,
            4_611_686_018_427_387_903,
        ] {
            let encoded = write_varint(value);
            let (decoded, consumed) = read_varint(&encoded)?;
            assert_eq!(decoded, value);
            assert_eq!(consumed, encoded.len());
        }
        Ok(())
    }

    #[test]
    fn frame_round_trip_and_settings() -> Result<(), H3Error> {
        let settings = h3_settings(true);
        let data = H3Frame {
            frame_type: H3_FRAME_DATA,
            payload: b"abc".to_vec(),
        };
        let mut wire = settings.serialize();
        wire.extend(data.serialize());
        let (frames, consumed) = H3Frame::parse_all(&wire)?;
        assert_eq!(consumed, wire.len());
        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames.get(1).map(|f| f.payload.as_slice()),
            Some(b"abc".as_slice())
        );
        Ok(())
    }

    #[test]
    fn qpack_static_round_trip() -> Result<(), H3Error> {
        let fields = vec![
            QpackField {
                name: b":method".to_vec(),
                value: b"GET".to_vec(),
            },
            QpackField {
                name: b":scheme".to_vec(),
                value: b"https".to_vec(),
            },
            QpackField {
                name: b"x-custom".to_vec(),
                value: b"value".to_vec(),
            },
        ];
        let encoded = qpack_encode(&fields);
        assert_eq!(encoded.first(), Some(&0));
        let decoded = qpack_decode(&encoded)?;
        assert_eq!(decoded, fields);
        // Nonzero insert count must be rejected in static-only mode.
        assert_eq!(
            qpack_decode(&[0x80, 0x00]),
            Err(H3Error::DynamicTableForbidden)
        );
        // RFC 9204 §4.5.6: never-indexed static-name-ref (N=1, T=1 -> 0x70..=0x7F)
        // must decode cleanly, while N=1, T=0 (0x60..=0x6F) must reject as dynamic.
        let never_indexed = qpack_decode(&[0x00, 0x00, 0x70, 0x01, b'a'])?;
        assert_eq!(
            never_indexed,
            vec![QpackField {
                name: b":authority".to_vec(),
                value: b"a".to_vec(),
            }]
        );
        assert_eq!(
            qpack_decode(&[0x00, 0x00, 0x60, 0x01, b'a']),
            Err(H3Error::DynamicTableForbidden)
        );
        Ok(())
    }
    #[test]
    fn settings_validation_enforces_rfc9114_rules() -> Result<(), H3Error> {
        let settings = h3_settings(true);
        let parsed = parse_h3_settings(&settings.payload)?;
        assert!(parsed.iter().any(|(id, value)| *id == 0x1 && *value == 0));
        assert!(parsed.iter().any(|(id, value)| *id == 0x7 && *value == 0));
        assert!(parsed.iter().any(|(id, value)| *id == 0x33 && *value == 1));
        // Unknown identifiers are accepted for extensibility.
        let mut unknown = Vec::new();
        unknown.extend(write_varint(0x21));
        unknown.extend(write_varint(42));
        assert_eq!(parse_h3_settings(&unknown)?, vec![(0x21, 42)]);
        // Duplicate identifier is H3_SETTINGS_ERROR.
        let mut duplicate = Vec::new();
        duplicate.extend(write_varint(0x1));
        duplicate.extend(write_varint(0));
        duplicate.extend(write_varint(0x1));
        duplicate.extend(write_varint(0));
        assert_eq!(parse_h3_settings(&duplicate), Err(H3Error::SettingsError));
        // Reserved HTTP/2 setting identifiers are rejected.
        for reserved in [0x2u64, 0x3, 0x4, 0x5] {
            let mut payload = Vec::new();
            payload.extend(write_varint(reserved));
            payload.extend(write_varint(0));
            assert_eq!(
                parse_h3_settings(&payload),
                Err(H3Error::SettingsError),
                "{reserved:#x}"
            );
        }
        // Boolean setting with value > 1 is rejected.
        let mut boolean = Vec::new();
        boolean.extend(write_varint(0x33));
        boolean.extend(write_varint(2));
        assert_eq!(parse_h3_settings(&boolean), Err(H3Error::SettingsError));
        // Truncated id/value varint is Truncated.
        assert_eq!(parse_h3_settings(&[0x01]), Err(H3Error::Truncated));
        assert_eq!(parse_h3_settings(&[0x01, 0x00]), Ok(vec![(1, 0)]));
        Ok(())
    }

    #[test]
    fn qpack_static_table_has_the_rfc9204_entries_at_both_ends() {
        assert_eq!(QPACK_STATIC.len(), 99);
        assert_eq!(QPACK_STATIC.first(), Some(&(&b":authority"[..], &b""[..])));
        assert_eq!(
            QPACK_STATIC.get(31),
            Some(&(&b"accept-encoding"[..], &b"gzip, deflate, br"[..]))
        );
        assert_eq!(
            QPACK_STATIC.get(32),
            Some(&(&b"accept-ranges"[..], &b"bytes"[..]))
        );
        assert_eq!(
            QPACK_STATIC.get(98),
            Some(&(&b"x-frame-options"[..], &b"sameorigin"[..]))
        );
    }
}
