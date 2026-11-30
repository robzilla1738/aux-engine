//! HPACK encoder and decoder with static/dynamic tables and Huffman support.
//!
//! The implementation is clean-room and safe Rust. It enforces integer overflow
//! limits, input length checks, dynamic-table size accounting, and RFC-mandated
//! eviction behavior. Sensitive values can be forced onto the never-indexed wire
//! representation so intermediaries must preserve that confidentiality intent.
//!
//! Spec: RFC 7541 §2–§6 and Appendix A/B.

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;

use crate::hpack_huffman::{huffman_decode, huffman_encode};

/// Default maximum dynamic table size in octets.
///
/// Spec: RFC 7541 §4.2 (`SETTINGS_HEADER_TABLE_SIZE` default is defined by RFC 9113).
pub const DEFAULT_HEADER_TABLE_SIZE: usize = 4096;

/// Per-entry overhead required by RFC 7541 dynamic table size accounting.
///
/// Spec: RFC 7541 §4.1 (Calculating Table Size).
pub const ENTRY_OVERHEAD: usize = 32;

const STATIC_TABLE: &[(&[u8], &[u8])] = &[
    (b":authority", b""),
    (b":method", b"GET"),
    (b":method", b"POST"),
    (b":path", b"/"),
    (b":path", b"/index.html"),
    (b":scheme", b"http"),
    (b":scheme", b"https"),
    (b":status", b"200"),
    (b":status", b"204"),
    (b":status", b"206"),
    (b":status", b"304"),
    (b":status", b"400"),
    (b":status", b"404"),
    (b":status", b"500"),
    (b"accept-charset", b""),
    (b"accept-encoding", b"gzip, deflate"),
    (b"accept-language", b""),
    (b"accept-ranges", b""),
    (b"accept", b""),
    (b"access-control-allow-origin", b""),
    (b"age", b""),
    (b"allow", b""),
    (b"authorization", b""),
    (b"cache-control", b""),
    (b"content-disposition", b""),
    (b"content-encoding", b""),
    (b"content-language", b""),
    (b"content-length", b""),
    (b"content-location", b""),
    (b"content-range", b""),
    (b"content-type", b""),
    (b"cookie", b""),
    (b"date", b""),
    (b"etag", b""),
    (b"expect", b""),
    (b"expires", b""),
    (b"from", b""),
    (b"host", b""),
    (b"if-match", b""),
    (b"if-modified-since", b""),
    (b"if-none-match", b""),
    (b"if-range", b""),
    (b"if-unmodified-since", b""),
    (b"last-modified", b""),
    (b"link", b""),
    (b"location", b""),
    (b"max-forwards", b""),
    (b"proxy-authenticate", b""),
    (b"proxy-authorization", b""),
    (b"range", b""),
    (b"referer", b""),
    (b"refresh", b""),
    (b"retry-after", b""),
    (b"server", b""),
    (b"set-cookie", b""),
    (b"strict-transport-security", b""),
    (b"transfer-encoding", b""),
    (b"user-agent", b""),
    (b"vary", b""),
    (b"via", b""),
    (b"www-authenticate", b""),
];

/// One decoded or to-be-encoded header field.
///
/// HPACK strings are byte strings. HTTP/2 semantic validation (lowercase names,
/// pseudo-header ordering, connection-header bans) is enforced by the HTTP/2 layer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HpackField {
    /// Lowercase HTTP/2 field name bytes.
    pub name: Vec<u8>,
    /// Field value bytes.
    pub value: Vec<u8>,
    /// Whether the field must be encoded with the never-indexed representation.
    pub sensitive: bool,
}

impl HpackField {
    /// Creates a non-sensitive field.
    #[must_use]
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: false,
        }
    }

    /// Creates a sensitive field that must never be indexed.
    #[must_use]
    pub fn sensitive(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: true,
        }
    }
}

/// HPACK decoding/encoding errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HpackError {
    /// Input ended before the current representation was complete.
    Truncated,
    /// HPACK integer continuation was malformed or overflowed `u64`.
    IntegerOverflow,
    /// An index was zero or outside the static+dynamic table.
    InvalidIndex,
    /// A dynamic table size update exceeded the peer's maximum or appeared too late.
    InvalidTableSizeUpdate,
    /// Huffman input was malformed.
    InvalidHuffman,
    /// A decoded length could not fit in memory on this platform.
    LengthOverflow,
}

impl fmt::Display for HpackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated HPACK block"),
            Self::IntegerOverflow => f.write_str("malformed or overflowing HPACK integer"),
            Self::InvalidIndex => f.write_str("invalid HPACK table index"),
            Self::InvalidTableSizeUpdate => f.write_str("invalid HPACK table size update"),
            Self::InvalidHuffman => f.write_str("invalid HPACK Huffman string"),
            Self::LengthOverflow => f.write_str("HPACK length does not fit in memory"),
        }
    }
}

impl Error for HpackError {}

#[derive(Debug, Clone)]
struct DynamicTable {
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    max_size: usize,
}

impl DynamicTable {
    fn new(max_size: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            max_size,
        }
    }

    fn set_max_size(&mut self, max_size: usize) {
        self.max_size = max_size;
        self.evict_to_limit();
    }

    fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) {
        let Some(entry_size) = name
            .len()
            .checked_add(value.len())
            .and_then(|size| size.checked_add(ENTRY_OVERHEAD))
        else {
            self.entries.clear();
            self.size = 0;
            return;
        };
        if entry_size > self.max_size {
            self.entries.clear();
            self.size = 0;
            return;
        }
        self.size = self.size.saturating_add(entry_size);
        self.entries.push_front((name, value));
        self.evict_to_limit();
    }

    fn evict_to_limit(&mut self) {
        while self.size > self.max_size {
            if let Some((name, value)) = self.entries.pop_back() {
                let entry_size = name
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(ENTRY_OVERHEAD);
                self.size = self.size.saturating_sub(entry_size);
            } else {
                self.size = 0;
                break;
            }
        }
    }

    fn get(&self, dynamic_index_zero_based: usize) -> Option<&(Vec<u8>, Vec<u8>)> {
        self.entries.get(dynamic_index_zero_based)
    }

    fn find_exact(&self, name: &[u8], value: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|(n, v)| n.as_slice() == name && v.as_slice() == value)
            .map(|position| position + STATIC_TABLE.len() + 1)
    }

    fn find_name(&self, name: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|(n, _)| n.as_slice() == name)
            .map(|position| position + STATIC_TABLE.len() + 1)
    }
}

fn static_entry(index: u64) -> Option<(&'static [u8], &'static [u8])> {
    if index == 0 || index > u64::try_from(STATIC_TABLE.len()).unwrap_or(0) {
        return None;
    }
    let zero_based = usize::try_from(index - 1).ok()?;
    STATIC_TABLE.get(zero_based).copied()
}

fn find_static_exact(name: &[u8], value: &[u8]) -> Option<u64> {
    STATIC_TABLE
        .iter()
        .position(|(n, v)| *n == name && *v == value)
        .and_then(|position| u64::try_from(position + 1).ok())
}

fn find_static_name(name: &[u8]) -> Option<u64> {
    STATIC_TABLE
        .iter()
        .position(|(n, _)| *n == name)
        .and_then(|position| u64::try_from(position + 1).ok())
}

/// Stateful HPACK decoder.
///
/// One decoder must be used per direction of one HTTP/2 connection. Header blocks
/// must be complete and contiguous after CONTINUATION reassembly.
///
/// Spec: RFC 7541 §3 (Compression Context) and §6 (Representation Formats).
#[derive(Debug, Clone)]
pub struct HpackDecoder {
    table: DynamicTable,
    max_allowed_table_size: usize,
    saw_regular_field_in_block: bool,
}

impl Default for HpackDecoder {
    fn default() -> Self {
        Self::new(DEFAULT_HEADER_TABLE_SIZE)
    }
}

impl HpackDecoder {
    /// Creates a decoder with the RFC default maximum dynamic table size.
    #[must_use]
    pub fn new(max_allowed_table_size: usize) -> Self {
        Self {
            table: DynamicTable::new(max_allowed_table_size),
            max_allowed_table_size,
            saw_regular_field_in_block: false,
        }
    }

    /// Updates the maximum encoder table size the local peer will accept.
    pub fn set_max_allowed_table_size(&mut self, max_size: usize) {
        self.max_allowed_table_size = max_size;
        if self.table.max_size > max_size {
            self.table.set_max_size(max_size);
        }
    }

    /// Returns the current dynamic table occupancy in bytes.
    #[must_use]
    pub const fn dynamic_table_size(&self) -> usize {
        self.table.size
    }

    /// Decodes one complete header block.
    ///
    /// Spec: RFC 7541 §6 (Binary Representations).
    ///
    /// # Errors
    /// Returns structured errors for truncation, invalid indexes, malformed integers,
    /// invalid Huffman strings, or illegal table-size updates.
    pub fn decode(&mut self, block: &[u8]) -> Result<Vec<HpackField>, HpackError> {
        let mut output = Vec::new();
        let mut position = 0usize;
        self.saw_regular_field_in_block = false;

        while position < block.len() {
            let first = *block.get(position).ok_or(HpackError::Truncated)?;
            if first & 0x80 != 0 {
                let index = read_integer(block, &mut position, 7)?;
                let field = self.lookup(index)?;
                output.push(HpackField {
                    name: field.0,
                    value: field.1,
                    sensitive: false,
                });
                self.saw_regular_field_in_block = true;
            } else if first & 0xC0 == 0x40 {
                let name_index = read_integer(block, &mut position, 6)?;
                let (name, value) =
                    self.read_indexed_name_and_value(block, &mut position, name_index)?;
                self.table.insert(name.clone(), value.clone());
                output.push(HpackField {
                    name,
                    value,
                    sensitive: false,
                });
                self.saw_regular_field_in_block = true;
            } else if first & 0xE0 == 0x20 {
                if self.saw_regular_field_in_block {
                    return Err(HpackError::InvalidTableSizeUpdate);
                }
                let size = read_integer(block, &mut position, 5)?;
                let size = usize::try_from(size).map_err(|_| HpackError::LengthOverflow)?;
                if size > self.max_allowed_table_size {
                    return Err(HpackError::InvalidTableSizeUpdate);
                }
                self.table.set_max_size(size);
            } else {
                let never_indexed = first & 0xF0 == 0x10;
                if !(first & 0xF0 == 0x00 || never_indexed) {
                    return Err(HpackError::Truncated);
                }
                let name_index = read_integer(block, &mut position, 4)?;
                let (name, value) =
                    self.read_indexed_name_and_value(block, &mut position, name_index)?;
                output.push(HpackField {
                    name,
                    value,
                    sensitive: never_indexed,
                });
                self.saw_regular_field_in_block = true;
            }
        }

        Ok(output)
    }

    fn lookup(&self, index: u64) -> Result<(Vec<u8>, Vec<u8>), HpackError> {
        if let Some((name, value)) = static_entry(index) {
            return Ok((name.to_vec(), value.to_vec()));
        }
        let static_len = u64::try_from(STATIC_TABLE.len()).map_err(|_| HpackError::InvalidIndex)?;
        if index <= static_len {
            return Err(HpackError::InvalidIndex);
        }
        let dynamic_zero_based_u64 = index
            .checked_sub(static_len + 1)
            .ok_or(HpackError::InvalidIndex)?;
        let dynamic_zero_based =
            usize::try_from(dynamic_zero_based_u64).map_err(|_| HpackError::InvalidIndex)?;
        let Some((name, value)) = self.table.get(dynamic_zero_based) else {
            return Err(HpackError::InvalidIndex);
        };
        Ok((name.clone(), value.clone()))
    }

    fn read_indexed_name_and_value(
        &self,
        block: &[u8],
        position: &mut usize,
        name_index: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), HpackError> {
        let name = if name_index == 0 {
            read_string(block, position)?
        } else {
            self.lookup(name_index)?.0
        };
        let value = read_string(block, position)?;
        Ok((name, value))
    }
}

/// Stateful HPACK encoder.
///
/// The encoder indexes ordinary repeated fields but automatically uses never-indexed
/// literals for `authorization`, `proxy-authorization`, and fields explicitly marked
/// sensitive, limiting compression-oracle exposure as recommended by RFC 7541 §7.1.3.
#[derive(Debug, Clone)]
pub struct HpackEncoder {
    table: DynamicTable,
    use_huffman: bool,
}

impl Default for HpackEncoder {
    fn default() -> Self {
        Self::new(DEFAULT_HEADER_TABLE_SIZE)
    }
}

impl HpackEncoder {
    /// Creates an encoder with a dynamic table size limit.
    #[must_use]
    pub fn new(max_table_size: usize) -> Self {
        Self {
            table: DynamicTable::new(max_table_size),
            use_huffman: true,
        }
    }

    /// Enables or disables Huffman coding. Huffman is used only when it is shorter.
    pub fn set_huffman(&mut self, enabled: bool) {
        self.use_huffman = enabled;
    }

    /// Applies a dynamic table size update and emits the required representation.
    ///
    /// Spec: RFC 7541 §6.3 (Dynamic Table Size Update).
    #[must_use]
    pub fn set_table_size(&mut self, max_size: usize) -> Vec<u8> {
        self.table.set_max_size(max_size);
        let mut out = Vec::new();
        write_integer(
            &mut out,
            5,
            0x20,
            u64::try_from(max_size).unwrap_or(u64::MAX),
        );
        out
    }

    /// Returns current dynamic table occupancy in bytes.
    #[must_use]
    pub const fn dynamic_table_size(&self) -> usize {
        self.table.size
    }

    /// Encodes one complete ordered header list.
    ///
    /// Spec: RFC 7541 §6.
    #[must_use]
    pub fn encode(&mut self, fields: &[HpackField]) -> Vec<u8> {
        let mut out = Vec::new();
        for field in fields {
            self.encode_field(field, &mut out);
        }
        out
    }

    fn encode_field(&mut self, field: &HpackField, out: &mut Vec<u8>) {
        if let Some(index) = find_static_exact(&field.name, &field.value).or_else(|| {
            u64::try_from(
                self.table
                    .find_exact(&field.name, &field.value)
                    .unwrap_or(0),
            )
            .ok()
            .filter(|idx| *idx != 0)
        }) {
            write_integer(out, 7, 0x80, index);
            return;
        }

        let name_index = find_static_name(&field.name).or_else(|| {
            self.table
                .find_name(&field.name)
                .and_then(|idx| u64::try_from(idx).ok())
        });
        let security_sensitive = field.sensitive
            || matches!(
                field.name.as_slice(),
                b"authorization" | b"proxy-authorization"
            );

        if security_sensitive {
            write_integer(out, 4, 0x10, name_index.unwrap_or(0));
            if name_index.is_none() {
                write_string(out, &field.name, self.use_huffman);
            }
            write_string(out, &field.value, self.use_huffman);
            return;
        }

        write_integer(out, 6, 0x40, name_index.unwrap_or(0));
        if name_index.is_none() {
            write_string(out, &field.name, self.use_huffman);
        }
        write_string(out, &field.value, self.use_huffman);
        self.table.insert(field.name.clone(), field.value.clone());
    }
}

fn read_integer(input: &[u8], position: &mut usize, prefix_bits: u8) -> Result<u64, HpackError> {
    if !(1..=8).contains(&prefix_bits) {
        return Err(HpackError::IntegerOverflow);
    }
    let first = *input.get(*position).ok_or(HpackError::Truncated)?;
    *position = position.saturating_add(1);
    let mask = if prefix_bits == 8 {
        0xFF
    } else {
        (1u16 << prefix_bits) - 1
    };
    let prefix_max = u64::from(mask);
    let mut value = u64::from(first) & prefix_max;
    if value < prefix_max {
        return Ok(value);
    }

    let mut shift = 0u32;
    loop {
        let byte = *input.get(*position).ok_or(HpackError::Truncated)?;
        *position = position.saturating_add(1);
        let payload = u64::from(byte & 0x7F);
        if shift >= 63 || payload.checked_shl(shift).is_none() {
            return Err(HpackError::IntegerOverflow);
        }
        let increment = payload
            .checked_shl(shift)
            .ok_or(HpackError::IntegerOverflow)?;
        value = value
            .checked_add(increment)
            .ok_or(HpackError::IntegerOverflow)?;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift = shift.saturating_add(7);
        if shift > 56 {
            return Err(HpackError::IntegerOverflow);
        }
    }
}

fn write_integer(out: &mut Vec<u8>, prefix_bits: u8, high_bits: u8, value: u64) {
    let prefix_max = if prefix_bits == 8 {
        0xFFu64
    } else {
        (1u64 << prefix_bits) - 1
    };
    if value < prefix_max {
        out.push(high_bits | u8::try_from(value).unwrap_or(0));
        return;
    }
    out.push(high_bits | u8::try_from(prefix_max).unwrap_or(0));
    let mut remaining = value.saturating_sub(prefix_max);
    while remaining >= 128 {
        let low = u8::try_from(remaining % 128).unwrap_or(0);
        out.push(low | 0x80);
        remaining /= 128;
    }
    out.push(u8::try_from(remaining).unwrap_or(0));
}

fn read_string(input: &[u8], position: &mut usize) -> Result<Vec<u8>, HpackError> {
    let first = *input.get(*position).ok_or(HpackError::Truncated)?;
    let huffman = first & 0x80 != 0;
    let len = read_integer(input, position, 7)?;
    let len = usize::try_from(len).map_err(|_| HpackError::LengthOverflow)?;
    let end = position
        .checked_add(len)
        .ok_or(HpackError::LengthOverflow)?;
    let bytes = input.get(*position..end).ok_or(HpackError::Truncated)?;
    *position = end;
    if huffman {
        huffman_decode(bytes).map_err(|_| HpackError::InvalidHuffman)
    } else {
        Ok(bytes.to_vec())
    }
}

fn write_string(out: &mut Vec<u8>, value: &[u8], use_huffman: bool) {
    let huffman = if use_huffman {
        huffman_encode(value)
    } else {
        Vec::new()
    };
    if use_huffman && huffman.len() < value.len() {
        write_integer(
            out,
            7,
            0x80,
            u64::try_from(huffman.len()).unwrap_or(u64::MAX),
        );
        out.extend_from_slice(&huffman);
    } else {
        write_integer(out, 7, 0x00, u64::try_from(value.len()).unwrap_or(u64::MAX));
        out.extend_from_slice(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .filter_map(|part| u8::from_str_radix(part, 16).ok())
            .collect()
    }

    #[test]
    fn decodes_rfc_first_request_without_huffman() -> Result<(), HpackError> {
        let input = bytes("82 86 84 41 0f 77 77 77 2e 65 78 61 6d 70 6c 65 2e 63 6f 6d");
        let mut decoder = HpackDecoder::default();
        let fields = decoder.decode(&input)?;
        assert_eq!(fields.len(), 4);
        assert_eq!(
            fields
                .first()
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":method".as_slice(), b"GET".as_slice()))
        );
        assert_eq!(
            fields
                .get(3)
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":authority".as_slice(), b"www.example.com".as_slice()))
        );
        assert_eq!(decoder.dynamic_table_size(), 57);
        Ok(())
    }

    #[test]
    fn decodes_rfc_first_request_with_huffman() -> Result<(), HpackError> {
        let input = bytes("82 86 84 41 8c f1 e3 c2 e5 f2 3a 6b a0 ab 90 f4 ff");
        let mut decoder = HpackDecoder::default();
        let fields = decoder.decode(&input)?;
        assert_eq!(
            fields.get(3).map(|f| f.value.as_slice()),
            Some(b"www.example.com".as_slice())
        );
        Ok(())
    }

    #[test]
    fn encoder_decoder_round_trip_with_dynamic_references() -> Result<(), HpackError> {
        let fields = vec![
            HpackField::new(b":method".to_vec(), b"GET".to_vec()),
            HpackField::new(b":scheme".to_vec(), b"https".to_vec()),
            HpackField::new(b":path".to_vec(), b"/".to_vec()),
            HpackField::new(b":authority".to_vec(), b"www.example.com".to_vec()),
            HpackField::new(b"cache-control".to_vec(), b"no-cache".to_vec()),
        ];
        let mut encoder = HpackEncoder::default();
        let mut decoder = HpackDecoder::default();
        let first = encoder.encode(&fields);
        assert_eq!(decoder.decode(&first)?, fields);
        let second = encoder.encode(&fields);
        assert_eq!(decoder.decode(&second)?, fields);
        assert!(second.len() < first.len());
        Ok(())
    }

    #[test]
    fn sensitive_fields_use_never_indexed_representation() -> Result<(), HpackError> {
        let fields = vec![HpackField::sensitive(
            b"authorization".to_vec(),
            b"secret".to_vec(),
        )];
        let mut encoder = HpackEncoder::default();
        let wire = encoder.encode(&fields);
        assert_eq!(wire.first().copied().unwrap_or_default() & 0xF0, 0x10);
        let mut decoder = HpackDecoder::default();
        let round_tripped = decoder.decode(&wire)?;
        assert_eq!(round_tripped, fields);
        assert_eq!(decoder.dynamic_table_size(), 0);
        Ok(())
    }

    #[test]
    fn rejects_invalid_index_and_truncated_string() {
        let mut decoder = HpackDecoder::default();
        assert_eq!(decoder.decode(&[0x80]), Err(HpackError::InvalidIndex));
        assert_eq!(decoder.decode(&[0xFF, 0x00]), Err(HpackError::InvalidIndex));
        assert_eq!(
            decoder.decode(&[0x40, 0x05, b'a']),
            Err(HpackError::Truncated)
        );
    }

    #[test]
    fn integer_round_trips_large_values() {
        for value in [0, 1, 10, 30, 31, 32, 127, 128, 300, 16_384, 1_000_000] {
            let mut encoded = Vec::new();
            write_integer(&mut encoded, 5, 0x20, value);
            let mut position = 0;
            assert_eq!(read_integer(&encoded, &mut position, 5), Ok(value));
            assert_eq!(position, encoded.len());
        }
    }
}
