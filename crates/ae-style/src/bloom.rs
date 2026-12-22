//! Stylo-style Bloom filter tracking ancestor tags/classes/ids for fast selector rejection.
//!
//! Spec: implementation technique from Servo Stylo; the filter only ever produces false
//! positives (extra work), never false negatives (wrong results).

/// Number of bits in the filter. Stylo uses 128 bits per generation buffer.
const BITS: u32 = 128;

/// Ancestor Bloom filter with a parent-link chain for push/pop during tree traversal.
#[derive(Debug, Clone)]
pub struct StyleBloom {
    bits: u128,
    depth: u32,
    entries: Vec<(u32, u32)>,
}

impl Default for StyleBloom {
    fn default() -> Self {
        Self::new()
    }
}

impl StyleBloom {
    /// Creates an empty filter.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bits: 0,
            depth: 0,
            entries: Vec::new(),
        }
    }

    /// Creates a filter from the union of [`Self::mask_with`] masks. It holds no
    /// entries to pop.
    #[must_use]
    pub const fn from_bits(bits: u128) -> Self {
        Self {
            bits,
            depth: 0,
            entries: Vec::new(),
        }
    }

    /// Order-independent hash pair for an inserted key string.
    #[must_use]
    pub fn hashes(key: &str) -> (u32, u32) {
        Self::hashes_with(None, key, false)
    }

    /// Order-independent hash pair matching [`Self::hashes`] without allocating a string
    /// when adding a leading prefix byte (`b'#'` / `b'.'`) or ASCII-lowercasing tags.
    #[must_use]
    pub fn hashes_with(prefix: Option<u8>, key: &str, lowercase: bool) -> (u32, u32) {
        // FNV-1a with two distinct seeds; good avalanche for short strings.
        let mut h1: u32 = 0x811c_9dc5;
        let mut h2: u32 = 0x0100_0193;
        if let Some(p) = prefix {
            h1 = (h1 ^ u32::from(p)).wrapping_mul(0x0100_0193);
            h2 = (h2.wrapping_add(u32::from(p))).wrapping_mul(0x85eb_ca6b);
        }
        for mut byte in key.bytes() {
            if lowercase {
                byte = byte.to_ascii_lowercase();
            }
            h1 = (h1 ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            h2 = (h2.wrapping_add(u32::from(byte))).wrapping_mul(0x85eb_ca6b);
        }
        let total_len = key.len().saturating_add(usize::from(prefix.is_some()));
        h1 ^= u32::try_from(total_len)
            .unwrap_or(0)
            .wrapping_mul(0x27d4_eb2f);
        (h1 % BITS, h2 % BITS)
    }

    /// Pushes an ancestor key (tag, id, or class) when descending the tree.
    pub fn push(&mut self, key: &str) {
        self.push_pair(Self::hashes(key));
    }

    /// Pushes an ancestor key with an optional prefix (`b'#'` or `b'.'`) and optional
    /// ASCII-lowercasing without heap allocation.
    pub fn push_with(&mut self, prefix: Option<u8>, key: &str, lowercase: bool) {
        self.push_pair(Self::hashes_with(prefix, key, lowercase));
    }

    fn push_pair(&mut self, (a, b): (u32, u32)) {
        self.bits |= (1_u128 << a) | (1_u128 << b);
        self.entries.push((a, b));
        self.depth = self.depth.saturating_add(1);
    }

    /// Pops the most recently pushed key when ascending.
    pub fn pop(&mut self) {
        if self.entries.pop().is_some() {
            self.depth = self.depth.saturating_sub(1);
            self.rebuild();
        }
    }

    /// Removes all entries (tree traversal restart).
    pub fn clear(&mut self) {
        self.bits = 0;
        self.depth = 0;
        self.entries.clear();
    }

    fn rebuild(&mut self) {
        self.bits = 0;
        for &(a, b) in &self.entries {
            self.bits |= (1_u128 << a) | (1_u128 << b);
        }
    }

    /// Precomputed 2-bit mask matching [`Self::push_with`].
    #[must_use]
    pub fn mask_with(prefix: Option<u8>, key: &str, lowercase: bool) -> u128 {
        let (a, b) = Self::hashes_with(prefix, key, lowercase);
        (1_u128 << a) | (1_u128 << b)
    }

    /// Returns `false` when at least one required bit in `mask` is absent from
    /// every ancestor (safe to skip), or `true` when all bits are present.
    #[must_use]
    pub const fn may_contain_mask(&self, mask: u128) -> bool {
        (self.bits & mask) == mask
    }

    /// Returns `false` when the key is definitely not an ancestor (safe to skip),
    /// `true` when it may be an ancestor (must verify by walking the tree).
    #[must_use]
    pub fn may_contain(&self, key: &str) -> bool {
        let (a, b) = Self::hashes(key);
        (self.bits & (1_u128 << a)) != 0 && (self.bits & (1_u128 << b)) != 0
    }

    /// Number of pushed ancestors.
    #[must_use]
    pub const fn depth(&self) -> u32 {
        self.depth
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloom_never_false_negative() {
        let mut bloom = StyleBloom::new();
        bloom.push("div");
        bloom.push("main");
        assert!(bloom.may_contain("div"));
        assert!(bloom.may_contain("main"));
        // `span` was never inserted: if the filter says absent it must be absent.
        let negatives = ["span", "section", "article", "aside", "nav", "header"]
            .iter()
            .filter(|k| !bloom.may_contain(k))
            .count();
        assert!(
            negatives > 0,
            "filter rejected at least one non-inserted key"
        );
    }

    #[test]
    fn pop_restores_earlier_state() {
        let mut bloom = StyleBloom::new();
        bloom.push("div");
        bloom.push("span");
        bloom.pop();
        assert!(bloom.may_contain("div"));
        assert_eq!(bloom.depth(), 1);
        bloom.clear();
        assert!(!bloom.may_contain("div"));
    }

    #[test]
    fn push_with_matches_equivalent_formatted_keys() {
        let mut formatted = StyleBloom::new();
        formatted.push(".btn");
        formatted.push("#Hero");
        let mut prefixed = StyleBloom::new();
        prefixed.push_with(Some(b'.'), "Btn", true);
        prefixed.push_with(Some(b'#'), "Hero", false);
        assert_eq!(prefixed.bits, formatted.bits);
        assert_eq!(prefixed.depth(), formatted.depth());
        assert!(prefixed.may_contain(".btn"));
        assert!(prefixed.may_contain("#Hero"));
    }
}
