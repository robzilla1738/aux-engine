//! A fast hasher for maps that are looked up far more often than they grow,
//! such as a computed style's property table.
//!
//! The standard library's default hasher is keyed `SipHash`, which costs more
//! than the rest of the lookup for keys as short as a property name. This one
//! folds 16 bytes per 64 by 64 bit multiplication. Keys can come from a page, so
//! the hasher is seeded once per process from the operating system's entropy
//! and a page cannot precompute colliding names.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::LazyLock;

/// Arbitrary odd constant with no long runs of equal bits.
const MULTIPLIER: u64 = 0x9e37_79b9_7f4a_7c15;

static SEED: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(MULTIPLIER));

/// [`HashMap`] over [`FastHashState`].
pub type FastHashMap<K, V> = HashMap<K, V, FastHashState>;

/// Builds [`FastHasher`]s that share this process's seed.
#[derive(Debug, Clone, Copy)]
pub struct FastHashState {
    seed: u64,
}

impl Default for FastHashState {
    fn default() -> Self {
        Self { seed: *SEED }
    }
}

impl BuildHasher for FastHashState {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher {
            state: self.seed,
            seed: self.seed,
        }
    }
}

/// Seeded folded-multiply hasher. Not a cryptographic hash.
#[derive(Debug, Clone, Copy)]
pub struct FastHasher {
    state: u64,
    seed: u64,
}

/// Multiplies to 128 bits and folds both halves, so high input bits reach the
/// low output bits a table index is taken from.
#[inline]
fn fold(left: u64, right: u64) -> u64 {
    let (low, high) = left.carrying_mul(right, 0);
    low ^ high
}

/// Reads at most 16 bytes as two words that together cover every byte. The
/// words of a short key overlap instead of being padded, which avoids a copy of
/// variable length.
#[inline]
fn short_words(bytes: &[u8]) -> (u64, u64) {
    if let (Some(first), Some(last)) = (bytes.first_chunk::<8>(), bytes.last_chunk::<8>()) {
        return (u64::from_le_bytes(*first), u64::from_le_bytes(*last));
    }
    if let (Some(first), Some(last)) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>()) {
        return (
            u64::from(u32::from_le_bytes(*first)),
            u64::from(u32::from_le_bytes(*last)),
        );
    }
    match *bytes {
        [] => (0, 0),
        [only] => (u64::from(only), 0),
        [first, .., last] => (
            u64::from(first) | u64::from(bytes[bytes.len() / 2]) << 8,
            u64::from(last),
        ),
    }
}

impl FastHasher {
    #[inline]
    fn mix(&mut self, low: u64, high: u64) {
        self.state = fold(
            self.state ^ low,
            self.seed.rotate_left(32) ^ high ^ MULTIPLIER,
        );
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, _) = bytes.as_chunks::<8>();
        for pair in words.as_chunks::<2>().0 {
            self.mix(u64::from_le_bytes(pair[0]), u64::from_le_bytes(pair[1]));
        }
        let (_, tail) = bytes.as_chunks::<16>();
        // The length separates keys whose overlapping words are equal.
        let (low, high) = short_words(tail);
        self.mix(low, high ^ (bytes.len() as u64).rotate_right(8));
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.mix(u64::from(value), 0);
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.mix(u64::from(value), 0);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.mix(value, 0);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64, 0);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn padded_and_split_keys_hash_apart() {
        let state = FastHashState::default();
        let keys: Vec<Vec<u8>> = (0..64).map(|length| vec![0_u8; length]).collect();
        let hashes: HashSet<u64> = keys.iter().map(|key| state.hash_one(key)).collect();
        assert_eq!(hashes.len(), keys.len());
        assert_ne!(state.hash_one(("ab", "c")), state.hash_one(("a", "bc")));
    }

    #[test]
    fn table_index_bits_spread_over_similar_names() {
        let state = FastHashState::default();
        let mut buckets = [0_u32; 64];
        for index in 0..6400 {
            let hash = state.hash_one(format!("--token-{index}"));
            buckets[usize::try_from(hash % 64).unwrap_or(0)] += 1;
        }
        assert!(
            buckets.iter().all(|&count| (50..=170).contains(&count)),
            "{buckets:?}"
        );
    }

    #[test]
    fn a_seed_changes_every_hash() {
        let one = FastHashState { seed: 1 };
        let two = FastHashState { seed: 2 };
        for name in ["display", "margin-top", "color", ""] {
            assert_ne!(one.hash_one(name), two.hash_one(name));
        }
    }
}
