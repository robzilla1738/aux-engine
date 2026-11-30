//! DNS wire-format codec (RFC 1035), encrypted resolver transport configuration
//! for DoH/DoT/DoQ (RFC 8484/7858/9250), and Happy Eyeballs v2 ordering (RFC 8305).
//!
//! The wire codec is clean-room: query construction for A/AAAA, response parsing
//! with compression-pointer resolution and loop/depth limits.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// DNS errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsError {
    /// Wire message truncated or malformed.
    Malformed,
    /// Name compression loop or depth limit exceeded.
    CompressionLoop,
    /// Name or message too long.
    TooLong,
    /// Response code was not NOERROR.
    Rcode(u8),
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DNS error: {self:?}")
    }
}
impl std::error::Error for DnsError {}

/// Resolver transport selection.
///
/// Only transports with real implementations exist here — encrypted variants
/// (DoH RFC 8484 / DoT RFC 7858 / DoQ RFC 9250) are deliberately absent until
/// their transports are implemented; a decorative variant is a silent promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolverTransport {
    /// Cleartext UDP 53 with TCP fallback for truncated responses.
    Plaintext,
}

/// Errors from live resolution.
#[derive(Debug)]
pub enum ResolveError {
    /// DNS wire codec error.
    Wire(DnsError),
    /// OS socket error.
    Io(std::io::Error),
    /// Server returned a nonzero rcode.
    ServerFailure(u8),
    /// No usable answers.
    NoAddresses,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "resolution error: {self:?}")
    }
}
impl std::error::Error for ResolveError {}

/// Resolves a hostname through the selected resolver transport, returning
/// Happy Eyeballs (RFC 8305) ordered addresses. This performs real UDP DNS
/// wire queries; encrypted transports do not exist yet (see enum docs).
///
/// # Errors
/// Returns wire, IO, or server failure errors.
pub fn resolve(
    host: &str,
    server: std::net::SocketAddr,
    timeout: std::time::Duration,
) -> Result<Vec<IpAddr>, ResolveError> {
    let mut answers = Vec::new();
    for query_type in [1u16, 28u16] {
        let id = random_id()?;
        let query = build_query(id, host, query_type).map_err(ResolveError::Wire)?;
        let response = udp_exchange(server, &query, timeout)?;
        validate_response_shape(&response, id, host, query_type).map_err(ResolveError::Wire)?;
        let parsed = parse_response(&response, id).map_err(ResolveError::Wire)?;
        answers.extend(parsed.ipv4.iter().copied().map(IpAddr::V4));
        answers.extend(parsed.ipv6.iter().copied().map(IpAddr::V6));
    }
    if answers.is_empty() {
        return Err(ResolveError::NoAddresses);
    }
    Ok(happy_eyeballs_order(&answers))
}

fn random_id() -> Result<u16, ResolveError> {
    // RFC 5452 §6: query IDs must be unpredictable — a deterministic hash of
    // the query (the original implementation) lets an off-path attacker race a
    // forged answer. aws-lc-rs is already the crate's cryptographic provider,
    // so the CSPRNG comes from there rather than a new dependency. Entropy
    // failure aborts the resolution: falling back to any fixed id would
    // reintroduce the predictability this function exists to eliminate.
    let mut bytes = [0u8; 2];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| ResolveError::Io(std::io::Error::other("CSPRNG unavailable")))?;
    Ok(u16::from_be_bytes(bytes))
}

/// Validates that a UDP response packet is consistent with the query: RFC 1035
/// §4.1.1 QR bit set, matching id, and the question section echoing the asked
/// name/type/class. Off-path or mismatched traffic must never reach the answer
/// parser even when the id collides.
fn validate_response_shape(
    message: &[u8],
    expected_id: u16,
    query_name: &str,
    query_type: u16,
) -> Result<(), DnsError> {
    if message.len() < 12 {
        return Err(DnsError::Malformed);
    }
    let id = u16::from_be_bytes([message[0], message[1]]);
    if id != expected_id {
        return Err(DnsError::Malformed);
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    // QR bit (0x8000) must be SET in a response — a reflected query is not an answer.
    if flags & 0x8000 == 0 {
        return Err(DnsError::Malformed);
    }
    // Question echo: walk the first question and compare qtype/qclass/name wire
    // form. Name comparison is byte-exact on the wire encoding of the query —
    // servers echo the question verbatim.
    let qdcount = u16::from_be_bytes([message[4], message[5]]);
    if qdcount != 1 {
        return Err(DnsError::Malformed);
    }
    let mut expected_wire = Vec::new();
    encode_name(query_name, &mut expected_wire)?;
    let qend = 12usize
        .checked_add(expected_wire.len())
        .and_then(|v| v.checked_add(4))
        .ok_or(DnsError::Malformed)?;
    let question = message.get(12..qend).ok_or(DnsError::Malformed)?;
    if question.len() != expected_wire.len().saturating_add(4)
        || !question.starts_with(&expected_wire)
        || question.get(expected_wire.len()..expected_wire.len().saturating_add(2))
            != Some(&query_type.to_be_bytes())
        || question.get(expected_wire.len().saturating_add(2)..) != Some(&1u16.to_be_bytes())
    {
        return Err(DnsError::Malformed);
    }
    Ok(())
}

fn udp_exchange(
    server: std::net::SocketAddr,
    query: &[u8],
    timeout: std::time::Duration,
) -> Result<Vec<u8>, ResolveError> {
    let bind = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = std::net::UdpSocket::bind(bind).map_err(ResolveError::Io)?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    socket.send_to(query, server).map_err(ResolveError::Io)?;
    let mut buf = [0u8; 4096];
    // RFC 5452 §6: responses from any source other than the queried server are
    // dropped, not parsed — accepting the first packet from ANY address makes
    // blind injection trivially reliable.
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let (len, from) = socket.recv_from(&mut buf).map_err(ResolveError::Io)?;
        if from != server {
            if std::time::Instant::now() >= deadline {
                return Err(ResolveError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no response from the queried server",
                )));
            }
            continue;
        }
        let response = buf[..len].to_vec();
        // RFC 1035 §4.2.1/§4.2.2: a truncated (TC) UDP answer must be retried
        // over TCP — the partial answer is not usable.
        if response.len() >= 4 {
            let flags = u16::from_be_bytes([response[2], response[3]]);
            if flags & 0x0200 != 0 {
                return tcp_exchange(server, query, timeout);
            }
        }
        return Ok(response);
    }
}

/// RFC 1035 §4.2.2 TCP fallback: two-octet length-prefixed wire format.
fn tcp_exchange(
    server: std::net::SocketAddr,
    query: &[u8],
    timeout: std::time::Duration,
) -> Result<Vec<u8>, ResolveError> {
    use std::io::{Read, Write};
    let mut stream =
        std::net::TcpStream::connect_timeout(&server, timeout).map_err(ResolveError::Io)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    let len = u16::try_from(query.len()).map_err(|_| ResolveError::Wire(DnsError::TooLong))?;
    stream
        .write_all(&len.to_be_bytes())
        .map_err(ResolveError::Io)?;
    stream.write_all(query).map_err(ResolveError::Io)?;
    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf).map_err(ResolveError::Io)?;
    let response_len = usize::from(u16::from_be_bytes(len_buf));
    if response_len > 65_535 || response_len == 0 {
        return Err(ResolveError::Wire(DnsError::Malformed));
    }
    let mut response = vec![0u8; response_len];
    stream.read_exact(&mut response).map_err(ResolveError::Io)?;
    Ok(response)
}

/// A parsed DNS response's address answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAnswers {
    /// A records.
    pub ipv4: Vec<Ipv4Addr>,
    /// AAAA records.
    pub ipv6: Vec<Ipv6Addr>,
    /// Response TTL minimum across answers (seconds).
    pub min_ttl: u32,
}

/// Builds a wireformat query for A and/or AAAA. One query per call per RFC 1035 §4.1.
///
/// # Errors
/// Returns [`DnsError::TooLong`] for over-limit names.
pub fn build_query(id: u16, name: &str, query_type: u16) -> Result<Vec<u8>, DnsError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1 standard query
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN/NS/AR counts
    encode_name(name, &mut out)?;
    out.extend_from_slice(&query_type.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // IN class
    Ok(out)
}

fn encode_name(name: &str, out: &mut Vec<u8>) -> Result<(), DnsError> {
    // RFC 1035 §2.3.1 / §3.1: reject empty names and empty labels ("a..b",
    // leading ".", or multiple trailing "..") so we never emit a premature
    // 0x00 root terminator mid-name.
    if name.is_empty() {
        return Err(DnsError::Malformed);
    }
    if name == "." {
        out.push(0);
        return Ok(());
    }
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        return Err(DnsError::Malformed);
    }
    let mut wire_len = 1usize; // terminating root label
    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err(DnsError::Malformed);
        }
        if label.len() > 63 {
            return Err(DnsError::TooLong);
        }
        wire_len = wire_len.saturating_add(1 + label.len());
        if wire_len > 255 {
            return Err(DnsError::TooLong);
        }
        out.push(u8::try_from(label.len()).map_err(|_| DnsError::TooLong)?);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    if out.len() > 512 {
        return Err(DnsError::TooLong);
    }
    Ok(())
}

/// Parses a response message, extracting A/AAAA answers with compression support.
/// Spec: RFC 1035 §4.1.4 (compression) — pointer loops are rejected.
///
/// # Errors
/// Returns malformed/compression errors or nonzero RCODE failures.
pub fn parse_response(message: &[u8], expected_id: u16) -> Result<DnsAnswers, DnsError> {
    if message.len() < 12 {
        return Err(DnsError::Malformed);
    }
    let id = u16::from_be_bytes([message[0], message[1]]);
    if id != expected_id {
        return Err(DnsError::Malformed);
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    // RFC 1035 §4.1.1: QR must be set — a message without it is a QUERY, and
    // parsing reflected queries as answers is a cache-poisoning primitive.
    if flags & 0x8000 == 0 {
        return Err(DnsError::Malformed);
    }
    let rcode = u8::try_from(flags & 0x0F).unwrap_or(0);
    if rcode != 0 {
        return Err(DnsError::Rcode(rcode));
    }
    let qdcount = usize::from(u16::from_be_bytes([message[4], message[5]]));
    let ancount = usize::from(u16::from_be_bytes([message[6], message[7]]));
    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_name(message, pos)?;
        pos = pos.checked_add(4).ok_or(DnsError::Malformed)?;
        if pos > message.len() {
            return Err(DnsError::Malformed);
        }
    }
    let mut answers = DnsAnswers {
        ipv4: Vec::new(),
        ipv6: Vec::new(),
        min_ttl: u32::MAX,
    };
    for _ in 0..ancount {
        pos = skip_name(message, pos)?;
        let end = pos.checked_add(10).ok_or(DnsError::Malformed)?;
        if end > message.len() {
            return Err(DnsError::Malformed);
        }
        let rtype = u16::from_be_bytes([message[pos], message[pos + 1]]);
        let ttl = u32::from_be_bytes([
            message[pos + 4],
            message[pos + 5],
            message[pos + 6],
            message[pos + 7],
        ]);
        let rdlen = usize::from(u16::from_be_bytes([message[pos + 8], message[pos + 9]]));
        pos = end;
        let rend = pos.checked_add(rdlen).ok_or(DnsError::Malformed)?;
        let rdata = message.get(pos..rend).ok_or(DnsError::Malformed)?;
        answers.min_ttl = answers.min_ttl.min(ttl);
        match (rtype, rdlen) {
            (1, 4) => answers
                .ipv4
                .push(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])),
            (28, 16) => {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(rdata.get(..16).ok_or(DnsError::Malformed)?);
                answers.ipv6.push(Ipv6Addr::from(octets));
            }
            _ => {}
        }
        pos = rend;
    }
    if answers.min_ttl == u32::MAX {
        answers.min_ttl = 0;
    }
    Ok(answers)
}

fn skip_name(message: &[u8], pos: usize) -> Result<usize, DnsError> {
    // RFC 1035 §4.1.4: a compression pointer must refer to a prior name and
    // must not loop. Tracking label offsets rejects cycles without also
    // rejecting a long non-cyclic chain.
    let mut seen = Vec::new();
    skip_name_at(message, pos, &mut seen)
}

fn skip_name_at(message: &[u8], mut pos: usize, seen: &mut Vec<usize>) -> Result<usize, DnsError> {
    loop {
        if seen.contains(&pos) {
            return Err(DnsError::CompressionLoop);
        }
        seen.push(pos);
        let len = message.get(pos).copied().ok_or(DnsError::Malformed)?;
        if len == 0 {
            return Ok(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            // Pointer occupies two bytes; the name continues at the target.
            let second = message.get(pos + 1).copied().ok_or(DnsError::Malformed)?;
            let target = usize::from(len & 0x3F) << 8 | usize::from(second);
            if target >= message.len() {
                return Err(DnsError::Malformed);
            }
            skip_name_at(message, target, seen)?;
            return Ok(pos + 2);
        }
        if len & 0xC0 != 0 {
            return Err(DnsError::Malformed);
        }
        pos = pos
            .checked_add(usize::from(len) + 1)
            .ok_or(DnsError::Malformed)?;
        if pos >= message.len() {
            return Err(DnsError::Malformed);
        }
    }
}

/// Happy Eyeballs v2 address ordering. Spec: RFC 8305 §4 — interleave IPv6/IPv4
/// with IPv6 preferred first, preserving input order within families.
#[must_use]
pub fn happy_eyeballs_order(addresses: &[IpAddr]) -> Vec<IpAddr> {
    let v6: Vec<IpAddr> = addresses.iter().copied().filter(IpAddr::is_ipv6).collect();
    let v4: Vec<IpAddr> = addresses.iter().copied().filter(IpAddr::is_ipv4).collect();
    let mut out = Vec::with_capacity(addresses.len());
    let mut i6 = v6.iter();
    let mut i4 = v4.iter();
    loop {
        let mut progressed = false;
        if let Some(a) = i6.next() {
            out.push(*a);
            progressed = true;
        }
        if let Some(a) = i4.next() {
            out.push(*a);
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Builds a DoH wireformat POST body and content type.
/// Spec: RFC 8484 §4.1 — `application/dns-message`.
#[must_use]
pub fn doh_request_body(query: &[u8]) -> (Vec<u8>, &'static str) {
    (query.to_vec(), "application/dns-message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_response_round_trip() -> Result<(), DnsError> {
        let query = build_query(0x1234, "example.com", 1)?;
        assert_eq!(query.first(), Some(&0x12));
        // Construct a minimal response: header + question echo + one A answer.
        let mut response = query.clone();
        response[2] = 0x81;
        response[3] = 0x80; // standard response, no error
        response[7] = 0x01; // ANCOUNT=1
        response.extend_from_slice(&[0xC0, 0x0C]); // compressed name -> question
        response.extend_from_slice(&1u16.to_be_bytes()); // type A
        response.extend_from_slice(&1u16.to_be_bytes()); // class IN
        response.extend_from_slice(&300u32.to_be_bytes()); // TTL
        response.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        response.extend_from_slice(&[93, 184, 216, 34]);
        let answers = parse_response(&response, 0x1234)?;
        assert_eq!(answers.ipv4, vec![Ipv4Addr::new(93, 184, 216, 34)]);
        assert_eq!(answers.min_ttl, 300);
        Ok(())
    }

    #[test]
    fn rejects_rcode_and_bad_id() -> Result<(), DnsError> {
        let mut response = build_query(1, "x.example", 1)?;
        // A real NXDOMAIN response has QR set — 0x8083 = QR | rcode 3.
        response[2] = 0x80;
        response[3] = 0x83;
        assert_eq!(parse_response(&response, 1), Err(DnsError::Rcode(3)));
        assert_eq!(parse_response(&response, 2), Err(DnsError::Malformed));
        Ok(())
    }

    #[test]
    fn happy_eyeballs_interleaves() {
        let addrs = vec![
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        ];
        let ordered = happy_eyeballs_order(&addrs);
        assert!(ordered.first().is_some_and(IpAddr::is_ipv6));
        assert_eq!(ordered.len(), 4);
        assert!(ordered.get(1).is_some_and(IpAddr::is_ipv4));
    }

    #[test]
    fn response_without_qr_bit_is_rejected() {
        // RFC 1035 §4.1.1 regression: a reflected query (QR clear) must never
        // parse as an answer — the codec itself guarantees this, not just the
        // resolution path.
        let mut query = build_query(0x1234, "example.com", 1).unwrap_or_default();
        assert_ne!(query.len(), 0);
        // Zero the flags entirely: QR clear, no bits — this is what a query
        // looks like coming back off-path.
        query[2] = 0;
        query[3] = 0;
        assert!(parse_response(&query, 0x1234).is_err());
    }

    #[test]
    fn question_echo_mismatch_is_rejected() {
        // RFC 5452-adjacent regression: even a matching id must not suffice when
        // the question section echoes a different name or type.
        let query = build_query(0x1234, "example.com", 1).unwrap_or_default();
        let mut response = query.clone();
        response[2] = 0x81;
        response[3] = 0x80; // QR+RD+RA, rcode 0
        assert!(validate_response_shape(&response, 0x1234, "example.com", 1).is_ok());
        // Different question name than asked.
        assert!(validate_response_shape(&response, 0x1234, "other.com", 1).is_err());
        // Different question type than asked.
        assert!(validate_response_shape(&response, 0x1234, "example.com", 28).is_err());
        // Wrong id.
        assert!(validate_response_shape(&response, 0x9999, "example.com", 1).is_err());
    }

    #[test]
    fn query_ids_are_unpredictable() {
        // RFC 5452 §6 regression: ids must not be a deterministic function of
        // the query. Two consecutive draws differing is the minimal smoke test —
        // the deterministic hash implementation ALWAYS produced equality here.
        let first = random_id().unwrap_or(0);
        let mut same_count = 0;
        for _ in 0..100 {
            if random_id().unwrap_or(0) == first {
                same_count += 1;
            }
        }
        assert!(same_count < 100, "deterministic id generator detected");
    }

    #[test]
    fn build_query_rejects_empty_labels() {
        // RFC 1035 §3.1: empty labels would emit 0x00 root terminator mid-name.
        assert_eq!(build_query(0x1234, "", 1), Err(DnsError::Malformed));
        assert_eq!(
            build_query(0x1234, "evil.com..good.com", 1),
            Err(DnsError::Malformed)
        );
        assert_eq!(
            build_query(0x1234, ".example.com", 1),
            Err(DnsError::Malformed)
        );
        assert_eq!(
            build_query(0x1234, "example.com..", 1),
            Err(DnsError::Malformed)
        );
        // Valid FQDN with single trailing dot and root "." remain accepted.
        assert!(build_query(0x1234, "example.com.", 1).is_ok());
        assert!(build_query(0x1234, ".", 1).is_ok());
    }

    #[test]
    fn compression_pointer_loops_are_rejected() {
        // RFC 1035 §4.1.4: a pointer to its own offset, and a two-pointer cycle.
        let mut self_ptr = vec![0u8; 12];
        self_ptr[0] = 0x12;
        self_ptr[1] = 0x34;
        self_ptr[2] = 0x80;
        self_ptr[5] = 1;
        self_ptr.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert_eq!(
            parse_response(&self_ptr, 0x1234),
            Err(DnsError::CompressionLoop)
        );

        let mut cycle = vec![0u8; 12];
        cycle[0] = 0x12;
        cycle[1] = 0x34;
        cycle[2] = 0x80;
        cycle[5] = 1;
        // Offset 12 points at 14; offset 14 points at 12.
        cycle.extend_from_slice(&[0xC0, 0x0E, 0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert_eq!(
            parse_response(&cycle, 0x1234),
            Err(DnsError::CompressionLoop)
        );
    }
}
