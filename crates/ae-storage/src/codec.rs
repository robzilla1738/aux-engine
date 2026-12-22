//! Order-preserving byte encoding and length-prefixed blobs.
//!
//! A zero byte inside a key part is stored as `00 FF`. A part ends with `00 00`.
//! Lexicographic order of the encoded parts matches the order of the raw bytes,
//! so B+ tree scans are `IndexedDB` binary-key order.

use ae_storage_kv::{Bound, KeyRange, Scan};

use crate::error::StorageError;

pub(crate) const TAG_DATABASE: u8 = 1;
pub(crate) const TAG_STORE: u8 = 2;
pub(crate) const TAG_RECORD: u8 = 3;
pub(crate) const TAG_INDEX: u8 = 4;
pub(crate) const TAG_OPFS: u8 = 5;
pub(crate) const TAG_CACHE: u8 = 6;
pub(crate) const TAG_WEB_STORAGE: u8 = 7;
pub(crate) const TAG_WEB_STORAGE_META: u8 = 8;
pub(crate) const TAG_KEY_GEN: u8 = 9;

pub(crate) fn key_with(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(tag);
    for part in parts {
        push_part(&mut out, part);
    }
    out
}

pub(crate) fn rest_parts(key: &[u8], tag: u8) -> Option<Vec<Vec<u8>>> {
    if key.first() != Some(&tag) {
        return None;
    }
    let mut rest = &key[1..];
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (part, used) = read_part(rest)?;
        parts.push(part);
        rest = rest.get(used..)?;
    }
    Some(parts)
}

pub(crate) fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), StorageError> {
    let len = u32::try_from(bytes.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

pub(crate) fn read_bytes(input: &[u8]) -> Option<(&[u8], &[u8])> {
    let len_bytes: [u8; 4] = input.get(..4)?.try_into().ok()?;
    let len = usize::try_from(u32::from_be_bytes(len_bytes)).ok()?;
    let rest = input.get(4..)?;
    let (head, tail) = rest.split_at_checked(len)?;
    Some((head, tail))
}

pub(crate) fn prefix_scan(scan: Scan, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    scan.filter(|(key, _)| key.starts_with(prefix)).collect()
}

pub(crate) fn prefix_range(prefix: &[u8]) -> KeyRange {
    let upper = match prefix_successor(prefix) {
        Some(bound) => Bound::Excluded(bound),
        None => Bound::Unbounded,
    };
    KeyRange {
        lower: Bound::Included(prefix.to_vec()),
        upper,
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.as_bytes().contains(&0)
}

pub(crate) fn push_part(out: &mut Vec<u8>, part: &[u8]) {
    for &byte in part {
        if byte == 0 {
            out.extend_from_slice(&[0, 0xFF]);
        } else {
            out.push(byte);
        }
    }
    out.extend_from_slice(&[0, 0]);
}

pub(crate) fn read_part(input: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < input.len() {
        let byte = input[index];
        if byte != 0 {
            out.push(byte);
            index += 1;
            continue;
        }
        let marker = *input.get(index + 1)?;
        if marker == 0 {
            return Some((out, index + 2));
        }
        if marker != 0xFF {
            return None;
        }
        out.push(0);
        index += 2;
    }
    None
}

pub(crate) fn prefix_successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut upper = prefix.to_vec();
    while let Some(last) = upper.pop() {
        if let Some(next) = last.checked_add(1) {
            upper.push(next);
            return Some(upper);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_parts_keep_raw_byte_order_and_round_trip() -> Result<(), String> {
        let samples: [&[u8]; 4] = [b"a", b"a\0", b"aa", b"b"];
        let mut encoded = Vec::new();
        for sample in samples {
            let mut one = Vec::new();
            push_part(&mut one, sample);
            let (decoded, used) =
                read_part(&one).ok_or_else(|| "part did not decode".to_owned())?;
            if used != one.len() || decoded != sample {
                return Err("part round-trip changed bytes".to_owned());
            }
            encoded.push(one);
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let mut by_encoding = samples.to_vec();
        by_encoding.sort_unstable_by_key(|sample| {
            let mut one = Vec::new();
            push_part(&mut one, sample);
            one
        });
        assert_eq!(by_encoding, sorted);
        assert!(encoded[0] < encoded[1]);
        Ok(())
    }
}
