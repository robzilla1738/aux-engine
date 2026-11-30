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

    /// Order-independent hash pair for an inserted key string.
    #[must_use]
    pub fn hashes(key: &str) -> (u32, u32) {
        // FNV-1a with two distinct seeds; good avalanche for short strings.
        let mut h1: u32 = 0x811c_9dc5;
        let mut h2: u32 = 0x0100_0193;
        for byte in key.as_bytes() {
            h1 = (h1 ^ u32::from(*byte)).wrapping_mul(0x0100_0193);
            h2 = (h2.wrapping_add(u32::from(*byte))).wrapping_mul(0x85eb_ca6b);
        }
        h1 ^= u32::try_from(key.len())
            .unwrap_or(0)
            .wrapping_mul(0x27d4_eb2f);
        (h1 % BITS, h2 % BITS)
    }

    /// Pushes an ancestor key (tag, id, or class) when descending the tree.
    pub fn push(&mut self, key: &str) {
        let (a, b) = Self::hashes(key);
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
}
