//! Host parsing and serialization per WHATWG URL Standard §3.
//!
//! Spec: WHATWG URL §3.1 (Host representation), §3.5 (Host parsing), §3.6 (Host serializing).

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use crate::UrlError;
use crate::percent::{PercentEncodeSet, percent_decode_str, utf8_percent_encode};
use crate::punycode::domain_to_ascii;

/// A parsed URL host.
///
/// Spec: WHATWG URL §3.1 (Host representation).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Host {
    /// An ASCII domain name (IDNA-encoded).
    Domain(String),
    /// An opaque host (used by non-special schemes).
    Opaque(String),
    /// An IPv4 address stored in host byte order.
    Ipv4(u32),
    /// An IPv6 address stored as eight 16-bit pieces.
    Ipv6([u16; 8]),
}

impl Host {
    /// Parses a host string according to WHATWG URL §3.5 (`host parser`).
    ///
    /// Spec: WHATWG URL §3.5 (Host parsing).
    ///
    /// # Errors
    /// Returns [`UrlError`] if the host syntax, IPv4/IPv6 literal, or IDNA domain is invalid.
    pub fn parse(input: &str, is_opaque: bool) -> Result<Self, UrlError> {
        if let Some(rest) = input.strip_prefix('[') {
            let Some(ipv6_inner) = rest.strip_suffix(']') else {
                return Err(UrlError::InvalidIpv6Address);
            };
            return parse_ipv6(ipv6_inner).map(Self::Ipv6);
        }

        if is_opaque {
            return parse_opaque_host(input);
        }

        if input.is_empty() {
            return Err(UrlError::EmptyHost);
        }

        let decoded = percent_decode_str(input);
        let ascii_domain = domain_to_ascii(&decoded, false).map_err(|_| UrlError::InvalidDomain)?;

        if ascii_domain.is_empty() || ascii_domain.chars().any(is_forbidden_domain_code_point) {
            return Err(UrlError::InvalidDomain);
        }

        if ends_in_a_number(&ascii_domain) {
            return parse_ipv4(&ascii_domain).map(Self::Ipv4);
        }

        Ok(Self::Domain(ascii_domain))
    }

    /// Serializes the host according to WHATWG URL §3.6 (`host serializer`).
    ///
    /// Spec: WHATWG URL §3.6 (Host serializing).
    #[must_use]
    pub fn serialize(&self) -> String {
        match self {
            Self::Domain(d) | Self::Opaque(d) => d.clone(),
            Self::Ipv4(addr) => serialize_ipv4(*addr),
            Self::Ipv6(pieces) => format!("[{}]", serialize_ipv6(*pieces)),
        }
    }

    /// Returns `true` if this is an empty domain or opaque host.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Domain(s) | Self::Opaque(s) => s.is_empty(),
            Self::Ipv4(_) | Self::Ipv6(_) => false,
        }
    }

    /// Converts an IPv4 host to `std::net::Ipv4Addr` if applicable.
    #[must_use]
    pub const fn as_ipv4(&self) -> Option<Ipv4Addr> {
        match self {
            Self::Ipv4(bits) => Some(Ipv4Addr::from_bits(*bits)),
            _ => None,
        }
    }

    /// Converts an IPv6 host to `std::net::Ipv6Addr` if applicable.
    #[must_use]
    pub const fn as_ipv6(&self) -> Option<Ipv6Addr> {
        match self {
            Self::Ipv6(pieces) => Some(Ipv6Addr::new(
                pieces[0], pieces[1], pieces[2], pieces[3], pieces[4], pieces[5], pieces[6],
                pieces[7],
            )),
            _ => None,
        }
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialize())
    }
}

/// Returns `true` if `ch` is a forbidden host code point.
///
/// Spec: WHATWG URL §3.1 (forbidden host code point).
#[must_use]
pub const fn is_forbidden_host_code_point(ch: char) -> bool {
    matches!(
        ch,
        '\0' | '\t'
            | '\n'
            | '\r'
            | ' '
            | '#'
            | '/'
            | ':'
            | '<'
            | '>'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '^'
            | '|'
    )
}

/// Returns `true` if `ch` is a forbidden domain code point.
///
/// Spec: WHATWG URL §3.1 (forbidden domain code point).
#[must_use]
pub const fn is_forbidden_domain_code_point(ch: char) -> bool {
    is_forbidden_host_code_point(ch) || matches!(ch, '\u{0000}'..='\u{001F}' | '%' | '\u{007F}')
}

/// Parses an opaque host (non-special schemes).
///
/// Spec: WHATWG URL §3.5 (opaque-host parser).
fn parse_opaque_host(input: &str) -> Result<Host, UrlError> {
    if input.chars().any(is_forbidden_host_code_point) {
        return Err(UrlError::InvalidHost);
    }
    Ok(Host::Opaque(utf8_percent_encode(
        input,
        PercentEncodeSet::C0Control,
    )))
}

/// Checks whether a domain ends in a numeric label (triggering IPv4 parsing).
///
/// Spec: WHATWG URL §3.5 (ends in a number checker).
fn ends_in_a_number(input: &str) -> bool {
    let mut parts: Vec<&str> = input.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let Some(&last) = parts.last() else {
        return false;
    };
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // WHATWG ends-in-a-number is a SYNTACTIC classification: hex/octal/decimal
    // numeric forms route into the IPv4 parser even when their value overflows
    // u32 — the parser then rejects them as invalid. Classifying by successful
    // parse let overflowing forms like `0x100000000` escape into domain parsing.
    if let Some(rest) = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")) {
        return rest.is_empty() || rest.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Parses a single IPv4 numeric component (decimal, octal `0...`, or hex `0x...`).
///
/// Spec: WHATWG URL §3.5 (IPv4 number parser).
fn parse_ipv4_number(input: &str) -> Result<u64, UrlError> {
    if input.is_empty() {
        return Err(UrlError::InvalidIpv4Address);
    }

    let (radix, digits) = if let Some(rest) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        (16u32, rest)
    } else if input.len() >= 2 && input.starts_with('0') {
        (8u32, &input[1..])
    } else {
        (10u32, input)
    };

    if digits.is_empty() {
        return Ok(0);
    }

    let mut value: u64 = 0;
    for byte in digits.bytes() {
        let digit = match radix {
            8 if (b'0'..=b'7').contains(&byte) => u64::from(byte - b'0'),
            10 if byte.is_ascii_digit() => u64::from(byte - b'0'),
            16 => match byte {
                b'0'..=b'9' => u64::from(byte - b'0'),
                b'a'..=b'f' => u64::from(byte - b'a' + 10),
                b'A'..=b'F' => u64::from(byte - b'A' + 10),
                _ => return Err(UrlError::InvalidIpv4Address),
            },
            _ => return Err(UrlError::InvalidIpv4Address),
        };
        value = value
            .checked_mul(u64::from(radix))
            .and_then(|v| v.checked_add(digit))
            .ok_or(UrlError::InvalidIpv4Address)?;
        if value > u64::from(u32::MAX) {
            return Err(UrlError::InvalidIpv4Address);
        }
    }

    Ok(value)
}

/// Parses an IPv4 address per WHATWG URL §3.5 (`IPv4 parser`).
///
/// Spec: WHATWG URL §3.5 (IPv4 parser).
///
/// # Errors
/// Returns [`UrlError::InvalidIpv4Address`] if the address has invalid parts or overflows.
pub fn parse_ipv4(input: &str) -> Result<u32, UrlError> {
    let mut parts: Vec<&str> = input.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() > 1 {
            parts.pop();
        } else {
            return Err(UrlError::InvalidIpv4Address);
        }
    }
    if parts.is_empty() || parts.len() > 4 {
        return Err(UrlError::InvalidIpv4Address);
    }

    let mut numbers = Vec::with_capacity(parts.len());
    for part in parts {
        numbers.push(parse_ipv4_number(part)?);
    }

    let last_idx = numbers.len() - 1;
    for &n in &numbers[..last_idx] {
        if n > 255 {
            return Err(UrlError::InvalidIpv4Address);
        }
    }

    let last = numbers[last_idx];
    let shift = 8 * u32::try_from(5 - numbers.len()).map_err(|_| UrlError::InvalidIpv4Address)?;
    let max_last = 1u64
        .checked_shl(shift)
        .ok_or(UrlError::InvalidIpv4Address)?;
    if last >= max_last {
        return Err(UrlError::InvalidIpv4Address);
    }

    let mut ipv4 = last;
    for (counter, &n) in numbers[..last_idx].iter().enumerate() {
        let exponent = u32::try_from(3 - counter).map_err(|_| UrlError::InvalidIpv4Address)?;
        ipv4 += n << (8 * exponent);
    }

    u32::try_from(ipv4).map_err(|_| UrlError::InvalidIpv4Address)
}

/// Serializes an IPv4 address as dotted-decimal.
///
/// Spec: WHATWG URL §3.6 (IPv4 serializer).
#[must_use]
pub fn serialize_ipv4(addr: u32) -> String {
    let [a, b, c, d] = addr.to_be_bytes();
    format!("{a}.{b}.{c}.{d}")
}

/// Parses an IPv6 address (without surrounding brackets) per WHATWG URL §3.5 (`IPv6 parser`).
///
/// Spec: WHATWG URL §3.5 (IPv6 parser).
///
/// # Errors
/// Returns [`UrlError::InvalidIpv6Address`] on syntax or overflow errors.
pub fn parse_ipv6(input: &str) -> Result<[u16; 8], UrlError> {
    let bytes = input.as_bytes();
    let mut address = [0u16; 8];
    let mut piece_index: usize = 0;
    let mut compress: Option<usize> = None;
    let mut pointer: usize = 0;

    if bytes.first() == Some(&b':') {
        if bytes.get(1) != Some(&b':') {
            return Err(UrlError::InvalidIpv6Address);
        }
        pointer = 2;
        piece_index = 1;
        compress = Some(piece_index);
    }

    while pointer < bytes.len() {
        if piece_index == 8 {
            return Err(UrlError::InvalidIpv6Address);
        }
        if bytes[pointer] == b':' {
            if compress.is_some() {
                return Err(UrlError::InvalidIpv6Address);
            }
            pointer += 1;
            piece_index += 1;
            compress = Some(piece_index);
            continue;
        }

        let mut value: u16 = 0;
        let mut length: usize = 0;
        while length < 4 && pointer < bytes.len() {
            let Some(hex) = crate::percent::hex_value(bytes[pointer]) else {
                break;
            };
            value = (value << 4) | u16::from(hex);
            pointer += 1;
            length += 1;
        }

        if bytes.get(pointer) == Some(&b'.') {
            if length == 0 || piece_index > 6 {
                return Err(UrlError::InvalidIpv6Address);
            }
            pointer -= length;
            piece_index = parse_ipv6_embedded_ipv4(bytes, pointer, &mut address, piece_index)?;
            break;
        } else if bytes.get(pointer) == Some(&b':') {
            pointer += 1;
            if pointer == bytes.len() {
                return Err(UrlError::InvalidIpv6Address);
            }
        } else if pointer < bytes.len() {
            return Err(UrlError::InvalidIpv6Address);
        }

        address[piece_index] = value;
        piece_index += 1;
    }

    if let Some(compress_pos) = compress {
        let mut swaps = piece_index - compress_pos;
        piece_index = 7;
        while piece_index != 0 && swaps > 0 {
            address.swap(piece_index, compress_pos + swaps - 1);
            piece_index -= 1;
            swaps -= 1;
        }
    } else if piece_index != 8 {
        return Err(UrlError::InvalidIpv6Address);
    }

    Ok(address)
}

fn parse_ipv6_embedded_ipv4(
    bytes: &[u8],
    mut pointer: usize,
    address: &mut [u16; 8],
    mut piece_index: usize,
) -> Result<usize, UrlError> {
    let mut numbers_seen = 0;
    while pointer < bytes.len() {
        let mut ipv4_piece: Option<u16> = None;
        if numbers_seen > 0 {
            if bytes[pointer] == b'.' && numbers_seen < 4 {
                pointer += 1;
            } else {
                return Err(UrlError::InvalidIpv6Address);
            }
        }
        if pointer >= bytes.len() || !bytes[pointer].is_ascii_digit() {
            return Err(UrlError::InvalidIpv6Address);
        }
        while pointer < bytes.len() && bytes[pointer].is_ascii_digit() {
            let number = u16::from(bytes[pointer] - b'0');
            match ipv4_piece {
                None => ipv4_piece = Some(number),
                Some(0) => return Err(UrlError::InvalidIpv6Address),
                Some(prev) => {
                    let next = prev * 10 + number;
                    if next > 255 {
                        return Err(UrlError::InvalidIpv6Address);
                    }
                    ipv4_piece = Some(next);
                }
            }
            pointer += 1;
        }
        let octet = ipv4_piece.ok_or(UrlError::InvalidIpv6Address)?;
        address[piece_index] = (address[piece_index] << 8) | octet;
        numbers_seen += 1;
        if numbers_seen == 2 || numbers_seen == 4 {
            piece_index += 1;
        }
    }
    if numbers_seen != 4 {
        return Err(UrlError::InvalidIpv6Address);
    }
    Ok(piece_index)
}

/// Serializes an IPv6 address (without surrounding brackets) using longest-zero-run compression.
///
/// Spec: WHATWG URL §3.6 (IPv6 serializer).
#[must_use]
pub fn serialize_ipv6(address: [u16; 8]) -> String {
    use std::fmt::Write as _;

    // Find the longest sequence of consecutive zeros of length > 1 (earliest wins ties).
    let mut best_start: Option<usize> = None;
    let mut best_len: usize = 1;
    let mut cur_start: Option<usize> = None;
    let mut cur_len: usize = 0;

    for (idx, &piece) in address.iter().enumerate() {
        if piece == 0 {
            if cur_start.is_none() {
                cur_start = Some(idx);
            }
            cur_len += 1;
            if cur_len > best_len {
                best_len = cur_len;
                best_start = cur_start;
            }
        } else {
            cur_start = None;
            cur_len = 0;
        }
    }

    let mut out = String::with_capacity(39);
    let mut ignore_zero = false;

    for (idx, &piece) in address.iter().enumerate() {
        if ignore_zero && piece == 0 {
            continue;
        }
        if ignore_zero {
            ignore_zero = false;
        }
        if best_start == Some(idx) {
            out.push_str(if idx == 0 { "::" } else { ":" });
            ignore_zero = true;
            continue;
        }
        let _ = write!(out, "{piece:x}");
        if idx != 7 {
            out.push(':');
        }
    }

    out
}
