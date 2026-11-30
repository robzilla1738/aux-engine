//! QPACK dynamic table with encoder/decoder instruction streams.
//!
//! Implements RFC 9204 §3 (dynamic table), §4.3 (encoder instructions),
//! §4.4 (decoder instructions), and §4.5.1 (encoded insert count) so peers
//! can negotiate nonzero `SETTINGS_QPACK_MAX_TABLE_CAPACITY`. The static-only
//! codec in [`crate::h3`] remains used when capacity is zero; this module
//! extends it rather than replacing it.
//!
//! Spec: RFC 9204.

use std::collections::VecDeque;

use crate::h3::H3Error;

/// QPACK dynamic table. Entry size = name + value + 32 per RFC 9204 §3.2.1.
#[derive(Debug, Clone, Default)]
pub struct QpackDynamicTable {
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    capacity: usize,
    insert_count: u64,
}

impl QpackDynamicTable {
    /// Creates a table with the given maximum capacity in bytes.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            capacity,
            insert_count: 0,
        }
    }

    /// Maximum entries for insert-count encoding: floor(capacity / 32).
    /// Spec: RFC 9204 §4.5.1.1.
    #[must_use]
    pub const fn max_entries(&self) -> u64 {
        (self.capacity / 32) as u64
    }

    /// Number of entries ever inserted (absolute index of next insertion).
    #[must_use]
    pub const fn insert_count(&self) -> u64 {
        self.insert_count
    }

    /// Sets capacity, evicting as needed. Spec: RFC 9204 §3.2.3.
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.evict();
    }

    fn entry_size(name: &[u8], value: &[u8]) -> usize {
        name.len().saturating_add(value.len()).saturating_add(32)
    }

    /// Inserts an entry, evicting oldest entries as needed.
    /// Returns `false` when the entry is larger than the table capacity.
    /// Spec: RFC 9204 §3.2.2 — an oversized entry is not inserted and MUST NOT
    /// evict existing entries (clearing the table desynchronizes the peer).
    pub fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) -> bool {
        let entry_size = Self::entry_size(&name, &value);
        if entry_size > self.capacity {
            return false;
        }
        self.entries.push_front((name, value));
        self.size = self.size.saturating_add(entry_size);
        self.insert_count += 1;
        self.evict();
        true
    }

    fn evict(&mut self) {
        while self.size > self.capacity {
            if let Some((name, value)) = self.entries.pop_back() {
                self.size = self.size.saturating_sub(Self::entry_size(&name, &value));
            } else {
                self.size = 0;
                break;
            }
        }
    }

    /// Resolves an absolute index (0 = first insertion ever) to an entry.
    /// Evicted entries return `None`.
    #[must_use]
    pub fn get_absolute(&self, absolute_index: u64) -> Option<&(Vec<u8>, Vec<u8>)> {
        if absolute_index >= self.insert_count {
            return None;
        }
        // Newest entry has absolute index insert_count-1 and position 0.
        let age = self.insert_count - 1 - absolute_index;
        self.entries.get(usize::try_from(age).ok()?)
    }

    /// Finds the absolute index of an exact match (newest first).
    #[must_use]
    pub fn find_exact(&self, name: &[u8], value: &[u8]) -> Option<u64> {
        self.entries
            .iter()
            .position(|(n, v)| n.as_slice() == name && v.as_slice() == value)
            .and_then(|pos| {
                let pos = u64::try_from(pos).ok()?;
                self.insert_count.checked_sub(1 + pos)
            })
    }

    /// Finds the absolute index of the newest entry with this name.
    #[must_use]
    pub fn find_name(&self, name: &[u8]) -> Option<u64> {
        self.entries
            .iter()
            .position(|(n, _)| n.as_slice() == name)
            .and_then(|pos| {
                let pos = u64::try_from(pos).ok()?;
                self.insert_count.checked_sub(1 + pos)
            })
    }
}

fn write_prefixed_int(out: &mut Vec<u8>, prefix_bits: u8, high_bits: u8, value: u64) {
    crate::h3::qpack_write_int_pub(out, prefix_bits, high_bits, value);
}

fn read_prefixed_int(input: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<u64, H3Error> {
    crate::h3::qpack_read_int_pub(input, pos, prefix_bits)
}

/// Stateful QPACK encoder with a dynamic table.
///
/// Spec: RFC 9204 §2.1 — the encoder emits encoder-stream instructions to build
/// table state, then field sections reference it.
#[derive(Debug)]
pub struct QpackEncoder {
    table: QpackDynamicTable,
    /// Insert count acknowledged by the decoder, for reference safety.
    known_received_count: u64,
}

impl QpackEncoder {
    /// Creates an encoder with the peer-advertised capacity.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            table: QpackDynamicTable::new(capacity),
            known_received_count: 0,
        }
    }

    /// Encodes an insertion of a literal name+value onto the encoder stream.
    /// Spec: RFC 9204 §4.3.2 (Insert Without Name Reference).
    #[must_use]
    pub fn encode_insert_literal(&mut self, name: &[u8], value: &[u8]) -> Vec<u8> {
        // RFC 9204 §3.2.2: do not emit an insert the table refused. Emitting it
        // anyway would ack a dynamic entry this encoder does not have.
        if !self.table.insert(name.to_vec(), value.to_vec()) {
            return Vec::new();
        }
        let mut out = Vec::new();
        write_prefixed_int(
            &mut out,
            5,
            0x40,
            u64::try_from(name.len()).unwrap_or(u64::MAX),
        );
        out.extend_from_slice(name);
        write_prefixed_int(
            &mut out,
            7,
            0,
            u64::try_from(value.len()).unwrap_or(u64::MAX),
        );
        out.extend_from_slice(value);
        out
    }

    /// Encodes a field section using static + dynamic references.
    ///
    /// For simplicity and correctness in a first iteration, entries are referenced
    /// with Base = current insert count, so relative index = base - 1 - absolute.
    /// Spec: RFC 9204 §4.5.1.2 (relative indexing), §4.5.1 (insert count encoding).
    ///
    /// # Errors
    /// Returns errors for integer overflow in encoding inputs.
    pub fn encode_section(&mut self, fields: &[crate::h3::QpackField]) -> Result<Vec<u8>, H3Error> {
        // RFC 9204 §4.5.1: the Required Insert Count is the minimum insert count
        // the decoder needs — zero when no dynamic entry is referenced. Encoding
        // the full table insert count unconditionally would make sections blocking
        // for no reason (exactly what QPACK exists to avoid).
        let mut required = 0u64;
        for field in fields {
            if let Some(absolute) = self
                .table
                .find_exact(&field.name, &field.value)
                .or_else(|| self.table.find_name(&field.name))
            {
                required = required.max(absolute.saturating_add(1));
            }
        }
        let base = self.table.insert_count();
        let encoded_insert_count = encode_insert_count(required, self.table.max_entries());
        let mut out = Vec::new();
        write_prefixed_int(&mut out, 8, 0, encoded_insert_count);
        // Delta Base sign bit: Base >= Insert Count here; delta = base - insert_count.
        let delta = if required == 0 {
            base
        } else {
            base.checked_sub(required).ok_or(H3Error::Malformed)?
        };
        write_prefixed_int(&mut out, 7, 0, delta);
        for field in fields {
            if let Some(absolute) = self.table.find_exact(&field.name, &field.value) {
                // Indexed Field Line with dynamic reference: '1' T=0, 6-bit relative index.
                let relative = base.checked_sub(1 + absolute).ok_or(H3Error::Malformed)?;
                write_prefixed_int(&mut out, 6, 0x80, relative);
            } else if let Some(absolute) = self.table.find_name(&field.name) {
                // Literal with dynamic name reference: '0100', 4-bit relative index.
                let relative = base.checked_sub(1 + absolute).ok_or(H3Error::Malformed)?;
                write_prefixed_int(&mut out, 4, 0x40, relative);
                crate::h3::qpack_write_string_pub(&mut out, 7, 0, &field.value);
            } else {
                return Err(H3Error::Malformed); // caller must emit static/literal fallback
            }
        }
        Ok(out)
    }

    /// Applies decoder-stream instructions (Section Acknowledgment, Stream
    /// Cancellation, Insert Count Increment) updating the known received count.
    /// Spec: RFC 9204 §4.4.
    ///
    /// # Errors
    /// Returns malformed errors for bad instruction bytes.
    pub fn apply_decoder_instructions(&mut self, input: &[u8]) -> Result<(), H3Error> {
        let mut pos = 0usize;
        while pos < input.len() {
            let first = input.get(pos).copied().ok_or(H3Error::Truncated)?;
            if first & 0x80 != 0 {
                // Section Acknowledgment '1xxxxxxx'
                let _ = read_prefixed_int(input, &mut pos, 7)?;
            } else if first & 0xC0 == 0x40 {
                // Stream Cancellation '01xxxxxx'
                let _ = read_prefixed_int(input, &mut pos, 6)?;
            } else {
                // Insert Count Increment '00xxxxxx'
                let increment = read_prefixed_int(input, &mut pos, 6)?;
                if increment == 0 {
                    return Err(H3Error::Malformed);
                }
                self.known_received_count = self
                    .known_received_count
                    .checked_add(increment)
                    .ok_or(H3Error::Malformed)?;
            }
        }
        Ok(())
    }
}

/// Stateful QPACK decoder supporting encoder-stream instructions.
#[derive(Debug)]
pub struct QpackDecoderDyn {
    table: QpackDynamicTable,
    /// Maximum capacity negotiated via SETTINGS_QPACK_MAX_TABLE_CAPACITY (RFC 9204 §4.3.1).
    max_capacity: usize,
}

impl QpackDecoderDyn {
    /// Creates a decoder with the advertised maximum capacity.
    #[must_use]
    pub fn new(max_capacity: usize) -> Self {
        Self {
            table: QpackDynamicTable::new(max_capacity),
            max_capacity,
        }
    }

    /// Table accessor for tests/inspection.
    #[must_use]
    pub const fn table(&self) -> &QpackDynamicTable {
        &self.table
    }

    /// Applies encoder-stream instructions, emitting any decoder-stream
    /// Insert Count Increment bytes the protocol requires.
    ///
    /// Spec: RFC 9204 §4.3 — insert-with/without-name-reference and duplicate.
    ///
    /// # Errors
    /// Returns malformed/truncation errors for invalid instructions.
    pub fn apply_encoder_instructions(&mut self, input: &[u8]) -> Result<Vec<u8>, H3Error> {
        let mut pos = 0usize;
        let mut inserted = 0u64;
        while pos < input.len() {
            let first = input.get(pos).copied().ok_or(H3Error::Truncated)?;
            if first & 0x80 != 0 {
                // Insert with name reference '1Txxxxxx'
                let index = read_prefixed_int(input, &mut pos, 6)?;
                let name = if first & 0x40 != 0 {
                    crate::h3::qpack_static_entry(index)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .to_vec()
                } else {
                    // RFC 9204 §4.3.2: "when T=0, the number is the RELATIVE
                    // index of the entry in the dynamic table" — relative index
                    // 0 is the newest insertion, so absolute =
                    // insert_count - index - 1. Treating it as an absolute index
                    // silently renames entries after the first insertion.
                    let absolute = self
                        .table
                        .insert_count()
                        .checked_sub(index.saturating_add(1))
                        .ok_or(H3Error::Malformed)?;
                    self.table
                        .get_absolute(absolute)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .clone()
                };
                let value = read_string(input, &mut pos)?;
                // RFC 9204 §3.2.2: inserting an entry larger than current capacity is
                // a QPACK_ENCODER_STREAM_ERROR — never silently ignore & desync.
                if !self.table.insert(name, value) {
                    return Err(H3Error::Malformed);
                }
                inserted += 1;
            } else if first & 0xE0 == 0x40 || first & 0xE0 == 0x60 {
                // Insert without name reference '01Hxxxxx' (H bit at 0x20).
                let huffman = first & 0x20 != 0;
                let name_len = read_prefixed_int(input, &mut pos, 5)?;
                let raw_name = take_bytes(input, &mut pos, name_len)?;
                let name = if huffman {
                    crate::hpack_huffman::huffman_decode(&raw_name).map_err(|_| H3Error::Huffman)?
                } else {
                    raw_name
                };
                let value = read_string(input, &mut pos)?;
                if !self.table.insert(name, value) {
                    return Err(H3Error::Malformed);
                }
                inserted += 1;
            } else if first & 0xE0 == 0x20 {
                // Set dynamic table capacity '001xxxxx' (RFC 9204 §4.3.1): MUST NOT
                // exceed the decoder's configured SETTINGS_QPACK_MAX_TABLE_CAPACITY.
                let capacity = read_prefixed_int(input, &mut pos, 5)?;
                let capacity = usize::try_from(capacity).map_err(|_| H3Error::Malformed)?;
                if capacity > self.max_capacity {
                    return Err(H3Error::Malformed);
                }
                self.table.set_capacity(capacity);
            } else if first & 0xE0 == 0x00 {
                // Duplicate entry '000xxxxx' (RFC 9204 §4.3.4): the index is
                // RELATIVE to the current insert count — absolute =
                // insert_count - index - 1 — as Appendix B.4 demonstrates.
                let index = read_prefixed_int(input, &mut pos, 5)?;
                let absolute = self
                    .table
                    .insert_count()
                    .checked_sub(index.saturating_add(1))
                    .ok_or(H3Error::Malformed)?;
                let (name, value) = self
                    .table
                    .get_absolute(absolute)
                    .ok_or(H3Error::Malformed)?
                    .clone();
                if !self.table.insert(name, value) {
                    return Err(H3Error::Malformed);
                }
                inserted += 1;
            } else {
                return Err(H3Error::Malformed);
            }
        }
        if inserted > 0 {
            let mut out = Vec::new();
            write_prefixed_int(&mut out, 6, 0, inserted);
            Ok(out) // Insert Count Increment
        } else {
            Ok(Vec::new())
        }
    }

    /// Decodes a field section that may reference dynamic entries.
    /// Spec: RFC 9204 §4.5.
    ///
    /// # Errors
    /// Returns errors for invalid insert counts, indexes, or truncation.
    pub fn decode_section(&self, input: &[u8]) -> Result<Vec<crate::h3::QpackField>, H3Error> {
        let mut pos = 0usize;
        let encoded = read_prefixed_int(input, &mut pos, 8)?;
        let max_entries = (self.max_capacity / 32) as u64;
        let insert_count = decode_insert_count(encoded, max_entries, self.table.insert_count())?;
        let base_sign = input.get(pos).copied().unwrap_or_default() & 0x80 != 0;
        let delta_base = read_prefixed_int(input, &mut pos, 7)?;
        let base = if base_sign {
            insert_count
                .checked_sub(delta_base)
                .and_then(|v| v.checked_sub(1))
                .ok_or(H3Error::Malformed)?
        } else {
            insert_count
                .checked_add(delta_base)
                .ok_or(H3Error::Malformed)?
        };
        let mut fields = Vec::new();
        while pos < input.len() {
            let first = input.get(pos).copied().ok_or(H3Error::Truncated)?;
            if first & 0x80 != 0 {
                let relative = read_prefixed_int(input, &mut pos, 6)?;
                if first & 0x40 != 0 {
                    let (n, v) =
                        crate::h3::qpack_static_entry(relative).ok_or(H3Error::Malformed)?;
                    fields.push(crate::h3::QpackField {
                        name: n.to_vec(),
                        value: v.to_vec(),
                    });
                } else {
                    let absolute = base.checked_sub(1 + relative).ok_or(H3Error::Malformed)?;
                    // RFC 9204 §4.5.1: every dynamic reference MUST satisfy absolute < RIC.
                    if absolute >= insert_count {
                        return Err(H3Error::Malformed);
                    }
                    let (n, v) = self
                        .table
                        .get_absolute(absolute)
                        .ok_or(H3Error::Malformed)?;
                    fields.push(crate::h3::QpackField {
                        name: n.clone(),
                        value: v.clone(),
                    });
                }
            } else if first & 0xC0 == 0x40 {
                // Literal field line with name reference '01NTxxxx': N bit 0x20,
                // T bit 0x10 (1 = static), 4-bit prefixed relative index.
                let is_static = first & 0x10 != 0;
                let relative = read_prefixed_int(input, &mut pos, 4)?;
                let name = if is_static {
                    crate::h3::qpack_static_entry(relative)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .to_vec()
                } else {
                    let absolute = base.checked_sub(1 + relative).ok_or(H3Error::Malformed)?;
                    if absolute >= insert_count {
                        return Err(H3Error::Malformed);
                    }
                    self.table
                        .get_absolute(absolute)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .clone()
                };
                let value = read_string(input, &mut pos)?;
                fields.push(crate::h3::QpackField { name, value });
            } else if first & 0xF0 == 0x10 {
                // Indexed field line with post-base index '0001xxxx' (RFC 9204
                // §4.5.3): absolute index = Base + post-base index.
                let post_base = read_prefixed_int(input, &mut pos, 4)?;
                let absolute = base.checked_add(post_base).ok_or(H3Error::Malformed)?;
                if absolute >= insert_count {
                    return Err(H3Error::Malformed);
                }
                let (n, v) = self
                    .table
                    .get_absolute(absolute)
                    .ok_or(H3Error::Malformed)?;
                fields.push(crate::h3::QpackField {
                    name: n.clone(),
                    value: v.clone(),
                });
            } else if first & 0xF0 == 0x00 {
                // Literal field line with post-base name reference '0000Nxxx'
                // (RFC 9204 §4.5.5): 3-bit prefixed post-base index for the name.
                let post_base = read_prefixed_int(input, &mut pos, 3)?;
                let absolute = base.checked_add(post_base).ok_or(H3Error::Malformed)?;
                if absolute >= insert_count {
                    return Err(H3Error::Malformed);
                }
                let name = self
                    .table
                    .get_absolute(absolute)
                    .ok_or(H3Error::Malformed)?
                    .0
                    .clone();
                let value = read_string(input, &mut pos)?;
                fields.push(crate::h3::QpackField { name, value });
            } else if first & 0xE0 == 0x20 {
                let name = read_string3(input, &mut pos)?;
                let value = read_string(input, &mut pos)?;
                fields.push(crate::h3::QpackField { name, value });
            } else {
                return Err(H3Error::Malformed);
            }
        }
        Ok(fields)
    }
}

fn take_bytes(input: &[u8], pos: &mut usize, len: u64) -> Result<Vec<u8>, H3Error> {
    let len = usize::try_from(len).map_err(|_| H3Error::Malformed)?;
    let end = pos.checked_add(len).ok_or(H3Error::Malformed)?;
    let bytes = input.get(*pos..end).ok_or(H3Error::Truncated)?;
    *pos = end;
    Ok(bytes.to_vec())
}

fn read_string(input: &[u8], pos: &mut usize) -> Result<Vec<u8>, H3Error> {
    crate::h3::qpack_read_string_pub(input, pos, 7)
}

fn read_string3(input: &[u8], pos: &mut usize) -> Result<Vec<u8>, H3Error> {
    crate::h3::qpack_read_string_pub(input, pos, 3)
}

/// Encoded insert count wrapping. Spec: RFC 9204 §4.5.1.1.
#[must_use]
pub fn encode_insert_count(insert_count: u64, max_entries: u64) -> u64 {
    if insert_count == 0 || max_entries == 0 {
        return 0;
    }
    let full_range = max_entries.saturating_mul(2);
    insert_count % full_range + 1
}

/// Reconstructs the insert count. Spec: RFC 9204 §4.5.1.1 pseudocode.
///
/// # Errors
/// Returns malformed errors when reconstruction exceeds bounds.
pub fn decode_insert_count(
    encoded: u64,
    max_entries: u64,
    total_inserted: u64,
) -> Result<u64, H3Error> {
    // RFC 9204 §4.5.1.1 pseudocode, verbatim semantics: an encoded insert count
    // of zero decodes to zero UNCONDITIONALLY — a field section referencing no
    // dynamic entries stays legal no matter how full the table is. The previous
    // implementation invented an error case the RFC does not contain.
    if encoded == 0 {
        return Ok(0);
    }
    let full_range = max_entries.saturating_mul(2);
    if max_entries == 0 || encoded > full_range {
        return Err(H3Error::Malformed);
    }
    let max_value = total_inserted.saturating_add(max_entries);
    let max_wrapped = max_value
        .checked_div(full_range)
        .map_or(0, |q| q.saturating_mul(full_range));
    let mut reconstructed = max_wrapped.saturating_add(encoded).saturating_sub(1);
    if reconstructed > max_value {
        if reconstructed <= full_range {
            return Err(H3Error::Malformed);
        }
        reconstructed = reconstructed.saturating_sub(full_range);
    }
    if reconstructed == 0 {
        return Err(H3Error::Malformed);
    }
    Ok(reconstructed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h3::QpackField;

    #[test]
    fn insert_count_round_trip_modular() -> Result<(), H3Error> {
        let max_entries = 128; // capacity 4096
        for count in [1, 2, 127, 128, 255, 256, 257, 1024] {
            let encoded = encode_insert_count(count, max_entries);
            // Decoder with total_inserted == count reconstructs exactly.
            let decoded = decode_insert_count(encoded, max_entries, count)?;
            assert_eq!(decoded, count);
        }
        Ok(())
    }

    #[test]
    fn encoder_instructions_and_dynamic_references_round_trip() -> Result<(), H3Error> {
        let mut encoder = QpackEncoder::new(4096);
        let mut decoder = QpackDecoderDyn::new(4096);

        // Encoder builds table state on the encoder stream.
        let mut instructions = encoder.encode_insert_literal(b"x-token", b"alpha");
        instructions.extend_from_slice(&encoder.encode_insert_literal(b"x-token", b"beta"));
        let ack = decoder.apply_encoder_instructions(&instructions)?;
        assert_eq!(decoder.table().insert_count(), 2);
        // Insert Count Increment emitted.
        assert_ne!(ack.len(), 0);
        encoder.apply_decoder_instructions(&ack)?;

        // Exact-match dynamic indexed field line.
        let fields = vec![QpackField {
            name: b"x-token".to_vec(),
            value: b"beta".to_vec(),
        }];
        let section = encoder.encode_section(&fields)?;
        let decoded = decoder.decode_section(&section)?;
        assert_eq!(decoded, fields);

        // Name-reference with new value.
        let fields2 = vec![QpackField {
            name: b"x-token".to_vec(),
            value: b"gamma".to_vec(),
        }];
        let section2 = encoder.encode_section(&fields2)?;
        let decoded2 = decoder.decode_section(&section2)?;
        assert_eq!(decoded2, fields2);
        Ok(())
    }

    #[test]
    fn eviction_preserves_accounting() {
        let mut table = QpackDynamicTable::new(100);
        // Each entry: 4+4+32 = 40 bytes; two fit, third evicts oldest.
        assert!(table.insert(b"aaaa".to_vec(), b"bbbb".to_vec()));
        assert!(table.insert(b"cccc".to_vec(), b"dddd".to_vec()));
        assert!(table.insert(b"eeee".to_vec(), b"ffff".to_vec()));
        assert_eq!(table.insert_count(), 3);
        assert!(table.get_absolute(0).is_none()); // evicted
        assert!(table.get_absolute(2).is_some());
        // RFC 9204 §3.2.2: an oversized insert does not evict what already fits.
        assert!(!table.insert(vec![b'x'; 200], vec![b'y'; 200]));
        assert_eq!(table.insert_count(), 3);
        assert!(table.get_absolute(2).is_some());
    }

    #[test]
    fn rejects_zero_insert_count_increment() {
        let mut encoder = QpackEncoder::new(4096);
        assert_eq!(
            encoder.apply_decoder_instructions(&[0x00]),
            Err(H3Error::Malformed)
        );
    }

    fn hex(input: &str) -> Vec<u8> {
        let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .map(|i| {
                u8::from_str_radix(clean.get(i..i.saturating_add(2)).unwrap_or("00"), 16)
                    .unwrap_or(0)
            })
            .collect()
    }

    #[test]
    fn rfc9204_appendix_b2_dynamic_table_exact_vector() -> Result<(), H3Error> {
        // Exact wire bytes from RFC 9204 Appendix B.2.
        let mut decoder = QpackDecoderDyn::new(220);
        let encoder_stream =
            hex("3fbd01 c00f 7777772e6578616d706c652e636f6d c10c 2f73616d706c652f70617468");
        // Encoder instructions: capacity 220, insert :authority=www.example.com,
        // insert :path=/sample/path.
        let ack = decoder.apply_encoder_instructions(&encoder_stream)?;
        assert!(!ack.is_empty(), "insert count increment must be emitted");
        assert_eq!(decoder.table().insert_count(), 2);
        // Exact field section from stream 4: RIC=2, Base=0, two post-base refs.
        let section = hex("0381 10 11");
        let fields = decoder.decode_section(&section)?;
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields
                .first()
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":authority".as_slice(), b"www.example.com".as_slice()))
        );
        assert_eq!(
            fields
                .get(1)
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":path".as_slice(), b"/sample/path".as_slice()))
        );
        Ok(())
    }

    #[test]
    fn rfc9204_appendix_b4_duplicate_and_relative_indexing() -> Result<(), H3Error> {
        // Rebuild the B.2 state, then apply B.3's literal insert and B.4's
        // duplicate so the table matches the appendix exactly.
        let mut decoder = QpackDecoderDyn::new(220);
        let setup = hex("3fbd01 c00f 7777772e6578616d706c652e636f6d c10c 2f73616d706c652f70617468");
        drop(decoder.apply_encoder_instructions(&setup)?);
        // B.3: insert literal custom-key=custom-value.
        let insert_literal = hex("4a637573 746f6d2d6b6579 0c637573746f6d2d76616c7565"
            .replace(' ', "")
            .as_str());
        drop(decoder.apply_encoder_instructions(&insert_literal)?);
        assert_eq!(decoder.table().insert_count(), 3);
        // B.4: duplicate with relative index 2 → duplicates absolute 0.
        let duplicate = hex("02");
        drop(decoder.apply_encoder_instructions(&duplicate)?);
        assert_eq!(decoder.table().insert_count(), 4);
        // Exact field section from stream 8: RIC=4, Base=4, dynamic+static refs.
        let section = hex("0500 80 c1 81");
        let fields = decoder.decode_section(&section)?;
        assert_eq!(fields.len(), 3);
        assert_eq!(
            fields
                .first()
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":authority".as_slice(), b"www.example.com".as_slice()))
        );
        assert_eq!(
            fields
                .get(1)
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b":path".as_slice(), b"/".as_slice()))
        );
        assert_eq!(
            fields
                .get(2)
                .map(|f| (f.name.as_slice(), f.value.as_slice())),
            Some((b"custom-key".as_slice(), b"custom-value".as_slice()))
        );
        Ok(())
    }

    fn hexbytes(input: &str) -> Vec<u8> {
        let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(clean.get(i..i + 2).unwrap_or("00"), 16).ok())
            .collect()
    }

    #[test]
    fn encoded_insert_count_zero_is_always_valid() {
        // RFC 9204 §4.5.1.1 regression: EncodedInsertCount=0 decodes to zero
        // unconditionally — a section referencing no dynamic entries stays legal
        // regardless of table population. The decoder used to invent an error.
        let mut decoder = QpackDecoderDyn::new(220);
        let setup =
            hexbytes("3fbd01 c00f 7777772e6578616d706c652e636f6d c10c 2f73616d706c652f70617468");
        assert!(decoder.apply_encoder_instructions(&setup).is_ok());
        let decoded = decoder.decode_section(&[0x00, 0x00]);
        assert_eq!(decoded.ok().map(|v| v.len()), Some(0));
    }

    #[test]
    fn encoder_instruction_dynamic_name_reference_is_relative() {
        // RFC 9204 §4.3.2 regression: T=0 name references are RELATIVE indexes —
        // treating them as absolute silently renamed entries after the first insert.
        let mut decoder = QpackDecoderDyn::new(220);
        let mut stream = hexbytes("3fbd01"); // capacity 220
        stream.extend(hexbytes("c0 01 61")); // insert :authority="a" (static name idx 0)
        stream.extend(hexbytes("c1 02 2f78")); // insert :path="/x" (static name idx 1)
        stream.extend(hexbytes("81 01 7a")); // insert dynamic-name rel-idx 1, value "z"
        assert!(decoder.apply_encoder_instructions(&stream).is_ok());
        // relative 1 with insert_count 2 → absolute 0 → the FIRST insertion (:authority).
        let newest = decoder.table().get_absolute(2).map(|(n, _)| n.clone());
        assert_eq!(newest.as_deref(), Some(b":authority".as_slice()));
    }

    #[test]
    fn set_capacity_exceeding_max_capacity_is_rejected() {
        // RFC 9204 §4.3.1: capacity > SETTINGS_QPACK_MAX_TABLE_CAPACITY MUST error.
        let mut dec = QpackDecoderDyn::new(220);
        let instr = vec![0x3f, 0x81, 0x8d, 0x06]; // Set Dynamic Table Capacity = 100000
        assert_eq!(
            dec.apply_encoder_instructions(&instr),
            Err(H3Error::Malformed)
        );
        assert_eq!(dec.table().insert_count(), 0);
    }

    #[test]
    fn dynamic_reference_with_ric_zero_is_rejected() -> Result<(), H3Error> {
        // RFC 9204 §4.5.1: every dynamic table reference must satisfy absolute < RIC.
        let mut dec = QpackDecoderDyn::new(220);
        drop(dec.apply_encoder_instructions(&[0xc0, 0x01, b'a'])?);
        // RIC=0, S=0, DeltaBase=1 -> Base=1, Indexed Dynamic rel=0 (abs=0 >= RIC=0).
        assert_eq!(
            dec.decode_section(&[0x00, 0x01, 0x80]),
            Err(H3Error::Malformed)
        );
        // Post-base indexed with RIC=0, Base=0, post-base=0 (abs=0 >= RIC=0).
        assert_eq!(
            dec.decode_section(&[0x00, 0x00, 0x10]),
            Err(H3Error::Malformed)
        );
        // Dynamic literal name ref with RIC=0, Base=1, rel=0 (abs=0 >= RIC=0).
        assert_eq!(
            dec.decode_section(&[0x00, 0x01, 0x40, 0x01, b'v']),
            Err(H3Error::Malformed)
        );
        // Post-base literal name ref with RIC=0, Base=0, post-base=0 (abs=0 >= RIC=0).
        assert_eq!(
            dec.decode_section(&[0x00, 0x00, 0x00, 0x01, b'v']),
            Err(H3Error::Malformed)
        );
        Ok(())
    }

    #[test]
    fn oversized_entry_insert_returns_error_without_ack() {
        // RFC 9204 §3.2.2: entry size > capacity is an encoder stream error.
        // The failure must not ack and must not drop entries already accepted.
        let mut dec = QpackDecoderDyn::new(64);
        assert!(
            dec.apply_encoder_instructions(&[0x41, b'a', 0x01, b'b'])
                .is_ok()
        );
        assert_eq!(dec.table().insert_count(), 1);
        let mut instr = vec![0x41, b'a', 100];
        instr.extend(vec![b'z'; 100]);
        assert_eq!(
            dec.apply_encoder_instructions(&instr),
            Err(H3Error::Malformed)
        );
        assert_eq!(dec.table().insert_count(), 1);
        assert_eq!(
            dec.table()
                .get_absolute(0)
                .map(|(n, v)| (n.as_slice(), v.as_slice())),
            Some((b"a".as_slice(), b"b".as_slice()))
        );
    }
}
