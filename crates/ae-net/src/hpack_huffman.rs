//! RFC 7541 static Huffman encoder and strict canonical decoder.
//!
//! Spec: RFC 7541 §5.2 (String Literal Representation) and Appendix B.

use std::sync::OnceLock;

use crate::hpack_huffman_table::HUFFMAN_CODES;

/// Huffman coding errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HuffmanError {
    /// The encoded octets traversed a bit sequence not present in the canonical code tree.
    InvalidCode,
    /// The End-of-String symbol appeared in encoded input.
    EosInInput,
    /// Final padding was longer than seven bits or was not a prefix of EOS (all one bits).
    InvalidPadding,
}

#[derive(Debug, Clone, Copy)]
struct HuffmanNode {
    children: [u16; 2],
    symbol: Option<u16>,
}

impl HuffmanNode {
    const fn empty() -> Self {
        Self {
            children: [u16::MAX, u16::MAX],
            symbol: None,
        }
    }
}

static HUFFMAN_TREE: OnceLock<Vec<HuffmanNode>> = OnceLock::new();

fn huffman_tree() -> &'static [HuffmanNode] {
    HUFFMAN_TREE.get_or_init(build_huffman_tree).as_slice()
}

fn build_huffman_tree() -> Vec<HuffmanNode> {
    let mut nodes = vec![HuffmanNode::empty()];
    for (symbol, &(code, bits)) in HUFFMAN_CODES.iter().enumerate() {
        let mut node_index = 0usize;
        for depth in 0..bits {
            let shift = u32::from(bits.saturating_sub(1).saturating_sub(depth));
            let bit = usize::try_from((code >> shift) & 1).unwrap_or(0);
            let is_leaf = depth + 1 == bits;
            let next = if let Some(node) = nodes.get(node_index)
                && let Some(child) = node.children.get(bit)
                && *child != u16::MAX
            {
                usize::from(*child)
            } else {
                let created = nodes.len();
                nodes.push(HuffmanNode::empty());
                let created_u16 = u16::try_from(created).unwrap_or(u16::MAX);
                if let Some(node) = nodes.get_mut(node_index)
                    && let Some(child) = node.children.get_mut(bit)
                {
                    *child = created_u16;
                }
                created
            };
            if is_leaf {
                let symbol_u16 = u16::try_from(symbol).unwrap_or(u16::MAX);
                if let Some(node) = nodes.get_mut(next) {
                    node.symbol = Some(symbol_u16);
                }
            }
            node_index = next;
        }
    }
    nodes
}

/// Encodes bytes using the RFC 7541 static Huffman code.
///
/// Padding is emitted as a prefix of EOS (one bits), exactly as required by RFC 7541.
///
/// Spec: RFC 7541 §5.2 and Appendix B.
#[must_use]
pub fn huffman_encode(input: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut accumulator = 0u64;
    let mut bits_in_accumulator = 0u8;

    for &byte in input {
        let (code, bit_len) = HUFFMAN_CODES[usize::from(byte)];
        accumulator = (accumulator << bit_len) | u64::from(code);
        bits_in_accumulator = bits_in_accumulator.saturating_add(bit_len);
        while bits_in_accumulator >= 8 {
            let shift = bits_in_accumulator - 8;
            let octet = u8::try_from((accumulator >> shift) & 0xFF).unwrap_or(0);
            output.push(octet);
            bits_in_accumulator -= 8;
            accumulator &= (1u64 << shift) - 1;
        }
    }

    if bits_in_accumulator > 0 {
        let shift = 8 - bits_in_accumulator;
        let padded = (accumulator << shift) | ((1u64 << shift) - 1);
        output.push(u8::try_from(padded & 0xFF).unwrap_or(0));
    }

    output
}

/// Strictly decodes an RFC 7541 Huffman-coded string.
///
/// The decoder rejects EOS in input, non-canonical bit sequences, and invalid padding.
///
/// Spec: RFC 7541 §5.2 and Appendix B.
///
/// # Errors
/// Returns [`HuffmanError`] for malformed encoded input.
pub fn huffman_decode(input: &[u8]) -> Result<Vec<u8>, HuffmanError> {
    let tree = huffman_tree();
    let mut output = Vec::new();
    let mut node_index = 0usize;
    let mut pending_bits = 0u16;
    let mut pending_len = 0u8;

    for &byte in input {
        for bit_index in 0..8 {
            let shift = 7u8.saturating_sub(bit_index);
            let bit = usize::from((byte >> shift) & 1);
            let Some(node) = tree.get(node_index) else {
                return Err(HuffmanError::InvalidCode);
            };
            let Some(child_u16) = node.children.get(bit).copied() else {
                return Err(HuffmanError::InvalidCode);
            };
            if child_u16 == u16::MAX {
                return Err(HuffmanError::InvalidCode);
            }
            node_index = usize::from(child_u16);
            pending_bits = (pending_bits << 1) | u16::try_from(bit).unwrap_or(0);
            pending_len = pending_len.saturating_add(1);

            if let Some(symbol) = tree.get(node_index).and_then(|child| child.symbol) {
                if symbol == 256 {
                    return Err(HuffmanError::EosInInput);
                }
                output.push(u8::try_from(symbol).map_err(|_| HuffmanError::InvalidCode)?);
                node_index = 0;
                pending_bits = 0;
                pending_len = 0;
            }
        }
    }

    if pending_len > 7 {
        return Err(HuffmanError::InvalidPadding);
    }
    if pending_len > 0 {
        let expected = (1u16 << pending_len) - 1;
        if pending_bits != expected {
            return Err(HuffmanError::InvalidPadding);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_rfc_example_exactly() -> Result<(), HuffmanError> {
        let encoded = huffman_encode(b"www.example.com");
        assert_eq!(
            encoded,
            [
                0xF1, 0xE3, 0xC2, 0xE5, 0xF2, 0x3A, 0x6B, 0xA0, 0xAB, 0x90, 0xF4, 0xFF
            ]
        );
        assert_eq!(huffman_decode(&encoded)?, b"www.example.com");
        Ok(())
    }

    #[test]
    fn round_trips_every_octet() -> Result<(), HuffmanError> {
        let input: Vec<u8> = (0u8..=255).collect();
        let encoded = huffman_encode(&input);
        assert_eq!(huffman_decode(&encoded)?, input);
        Ok(())
    }

    #[test]
    fn rejects_zero_padding_and_eos() {
        assert_eq!(huffman_decode(&[0x00]), Err(HuffmanError::InvalidPadding));
        assert_eq!(
            huffman_decode(&[0x3F, 0xFF, 0xFF, 0xFF]),
            Err(HuffmanError::InvalidPadding)
        );
    }
}
