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
    /// Returns `false` when the entry is too large ever to fit (table is cleared).
    /// Spec: RFC 9204 §3.2.2.
    pub fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) -> bool {
        let entry_size = Self::entry_size(&name, &value);
        if entry_size > self.capacity {
            self.entries.clear();
            self.size = 0;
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
        self.table.insert(name.to_vec(), value.to_vec());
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
        let base = self.table.insert_count();
        let encoded_insert_count = encode_insert_count(base, self.table.max_entries());
        let mut out = Vec::new();
        write_prefixed_int(&mut out, 8, 0, encoded_insert_count);
        // Delta Base sign bit: Base >= Insert Count here; delta = base - insert_count = 0.
        write_prefixed_int(&mut out, 7, 0, 0);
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
}

impl QpackDecoderDyn {
    /// Creates a decoder with the advertised capacity.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            table: QpackDynamicTable::new(capacity),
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
                    // Dynamic name reference: absolute index.
                    self.table
                        .get_absolute(index)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .clone()
                };
                let value = read_string(input, &mut pos)?;
                self.table.insert(name, value);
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
                self.table.insert(name, value);
                inserted += 1;
            } else if first & 0xE0 == 0x20 {
                // Set dynamic table capacity '001xxxxx'
                let capacity = read_prefixed_int(input, &mut pos, 5)?;
                self.table
                    .set_capacity(usize::try_from(capacity).map_err(|_| H3Error::Malformed)?);
            } else if first & 0xE0 == 0x00 {
                // Duplicate entry '000xxxxx': 5-bit absolute index.
                let index = read_prefixed_int(input, &mut pos, 5)?;
                let (name, value) = self
                    .table
                    .get_absolute(index)
                    .ok_or(H3Error::Malformed)?
                    .clone();
                self.table.insert(name, value);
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
        let insert_count =
            decode_insert_count(encoded, self.table.max_entries(), self.table.insert_count())?;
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
                    let (n, v) = self
                        .table
                        .get_absolute(absolute)
                        .ok_or(H3Error::Malformed)?;
                    fields.push(crate::h3::QpackField {
                        name: n.clone(),
                        value: v.clone(),
                    });
                }
            } else if first & 0xF0 == 0x40 || first & 0xF0 == 0x50 {
                let is_static = first & 0x10 != 0;
                let relative = read_prefixed_int(input, &mut pos, 4)?;
                let name = if is_static {
                    crate::h3::qpack_static_entry(relative)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .to_vec()
                } else {
                    let absolute = base.checked_sub(1 + relative).ok_or(H3Error::Malformed)?;
                    self.table
                        .get_absolute(absolute)
                        .ok_or(H3Error::Malformed)?
                        .0
                        .clone()
                };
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
    // RFC 9204 §4.5.1.1 pseudocode, verbatim semantics.
    if encoded == 0 {
        if total_inserted == 0 {
            return Ok(0);
        }
        return Err(H3Error::Malformed);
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
        // Oversize entry clears table.
        assert!(!table.insert(vec![b'x'; 200], vec![b'y'; 200]));
    }

    #[test]
    fn rejects_zero_insert_count_increment() {
        let mut encoder = QpackEncoder::new(4096);
        assert_eq!(
            encoder.apply_decoder_instructions(&[0x00]),
            Err(H3Error::Malformed)
        );
    }
}
