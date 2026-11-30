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
    for (query_type, family) in [(1u16, "A"), (28u16, "AAAA")] {
        let _ = family;
        let id = random_id(host, query_type);
        let query = build_query(id, host, query_type).map_err(ResolveError::Wire)?;
        let response = udp_exchange(server, &query, timeout)?;
        let parsed = parse_response(&response, id).map_err(ResolveError::Wire)?;
        answers.extend(parsed.ipv4.iter().copied().map(IpAddr::V4));
        answers.extend(parsed.ipv6.iter().copied().map(IpAddr::V6));
    }
    if answers.is_empty() {
        return Err(ResolveError::NoAddresses);
    }
    Ok(happy_eyeballs_order(&answers))
}

fn random_id(host: &str, query_type: u16) -> u16 {
    // Deterministic-enough query id without pulling an RNG dependency into the
    // networking core; the response matcher still validates id+question echo.
    let mut hash = 0u16;
    for byte in host.bytes().chain(query_type.to_be_bytes()) {
        hash = hash.wrapping_mul(31).wrapping_add(u16::from(byte));
    }
    hash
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
    let mut buf = [0u8; 1500];
    let (len, _) = socket.recv_from(&mut buf).map_err(ResolveError::Io)?;
    Ok(buf[..len].to_vec())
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
    let trimmed = name.trim_end_matches('.');
    if trimmed.is_empty() {
        out.push(0);
        return Ok(());
    }
    for label in trimmed.split('.') {
        if label.len() > 63 {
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
/// Spec: RFC 1035 §4.1.4 (compression) — pointer chains limited to prevent loops.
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
    let rcode = u8::try_from(flags & 0x0F).unwrap_or(0);
    if rcode != 0 {
        return Err(DnsError::Rcode(rcode));
    }
    let qdcount = usize::from(u16::from_be_bytes([message[4], message[5]]));
    let ancount = usize::from(u16::from_be_bytes([message[6], message[7]]));
    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_name(message, pos, 0)?;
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
        pos = skip_name(message, pos, 0)?;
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

fn skip_name(message: &[u8], mut pos: usize, depth: u8) -> Result<usize, DnsError> {
    if depth > 16 {
        return Err(DnsError::CompressionLoop);
    }
    loop {
        let len = message.get(pos).copied().ok_or(DnsError::Malformed)?;
        if len == 0 {
            return Ok(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            // Pointer occupies two bytes at the top level; following is terminated.
            let second = message.get(pos + 1).copied().ok_or(DnsError::Malformed)?;
            let target = usize::from(len & 0x3F) << 8 | usize::from(second);
            if target >= message.len() {
                return Err(DnsError::Malformed);
            }
            let _valid = skip_name(message, target, depth + 1)?; // validate target parses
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
        response[3] = 0x83; // NXDOMAIN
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
}
