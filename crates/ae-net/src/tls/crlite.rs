//! Clean-room CRLite cascading Bloom filter revocation checker.
//!
//! Spec: Larisch et al., "CRLite: A Scalable System for Pushing All TLS
//! Revocations to All Browsers" (IEEE S&P 2017) — multi-level cascade of
//! Bloom filters keyed by `(issuer_spki_sha256, canonical_serial_bytes)`.

use super::der::sha256_bytes;

const CRLITE_MAGIC: &[u8; 8] = b"AECRLIT\x01";
const MAX_LEVELS: usize = 16;
const MAX_FILTER_BYTES: usize = 8 * 1024 * 1024;
const MAX_HASHES: u8 = 32;

/// Revocation lookup outcome for a certificate against a [`CrliteFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationStatus {
    /// Covered by the filter cascade and not revoked.
    Valid,
    /// Covered by the filter cascade and definitively revoked.
    Revoked,
    /// Not covered by the filter's issuer/validity snapshot or filter is stale.
    NotCovered,
}

/// Policy controlling how [`RevocationStatus::NotCovered`] is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrlitePolicy {
    /// Rejects `Revoked`; permits `NotCovered` certificates.
    #[default]
    AllowNotCovered,
    /// Fail-closed: rejects both `Revoked` and `NotCovered`.
    RequireCovered,
}

/// Errors decoding a serialized [`CrliteFilter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrliteError {
    BadMagic,
    Truncated,
    ChecksumMismatch,
    LimitExceeded,
    InvalidLevel,
}

impl core::fmt::Display for CrliteError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMagic => f.write_str("invalid CRLite filter magic"),
            Self::Truncated => f.write_str("truncated CRLite filter"),
            Self::ChecksumMismatch => f.write_str("CRLite filter SHA-256 checksum mismatch"),
            Self::LimitExceeded => f.write_str("CRLite filter exceeds safe size bounds"),
            Self::InvalidLevel => f.write_str("invalid CRLite Bloom filter level"),
        }
    }
}

impl core::error::Error for CrliteError {}

/// One Bloom filter level in the CRLite cascade.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BloomLevel {
    num_bits: u32,
    num_hashes: u8,
    salt: u32,
    bits: Vec<u8>,
}

impl BloomLevel {
    fn build(items: &[[u8; 32]], salt: u32, bits_per_item: usize, num_hashes: u8) -> Self {
        let target_bits = items
            .len()
            .max(1)
            .saturating_mul(bits_per_item.max(8))
            .min(MAX_FILTER_BYTES * 8);
        let num_bytes = target_bits.div_ceil(8);
        let num_bits = u32::try_from(num_bytes * 8).unwrap_or(u32::MAX);
        let mut bits = vec![0u8; num_bytes];
        let level = Self {
            num_bits,
            num_hashes: num_hashes.clamp(1, MAX_HASHES),
            salt,
            bits,
        };
        let mut populated = level.bits;
        for item in items {
            for h in 0..level.num_hashes {
                let idx = bit_index(item, salt, h, num_bits);
                populated[idx / 8] |= 1u8 << (idx % 8);
            }
        }
        bits = populated;
        Self {
            num_bits,
            num_hashes: level.num_hashes,
            salt,
            bits,
        }
    }

    fn contains(&self, key: &[u8; 32]) -> bool {
        if self.num_bits == 0 || self.bits.is_empty() {
            return false;
        }
        for h in 0..self.num_hashes {
            let idx = bit_index(key, self.salt, h, self.num_bits);
            let byte_idx = idx / 8;
            if byte_idx >= self.bits.len() || (self.bits[byte_idx] & (1u8 << (idx % 8))) == 0 {
                return false;
            }
        }
        true
    }
}

/// Multi-level cascading Bloom filter encoding the exact revoked/valid partition
/// over a known set of covered `(issuer_spki_sha256, serial)` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrliteFilter {
    /// Unix timestamp (seconds) when this filter snapshot was issued.
    pub generated_at_unix: u64,
    /// Maximum age (seconds) before the filter reports `NotCovered`.
    pub max_age_secs: u64,
    /// True if level 0 stores revoked certs (inverted cascades use `false`).
    revoked_at_even: bool,
    /// Issuers covered by this filter snapshot (SHA-256 of issuer SPKI).
    covered_issuers: Vec<[u8; 32]>,
    levels: Vec<BloomLevel>,
}

impl CrliteFilter {
    /// Builds an exact cascading Bloom filter distinguishing `revoked` from `valid`
    /// certificates for the given `covered_issuers` snapshot.
    #[must_use]
    pub fn build(
        generated_at_unix: u64,
        max_age_secs: u64,
        mut covered_issuers: Vec<[u8; 32]>,
        revoked: &[([u8; 32], &[u8])],
        valid: &[([u8; 32], &[u8])],
    ) -> Self {
        covered_issuers.sort_unstable();
        covered_issuers.dedup();
        let mut positive: Vec<[u8; 32]> = revoked
            .iter()
            .map(|(issuer, serial)| cert_key(issuer, serial))
            .collect();
        let mut negative: Vec<[u8; 32]> = valid
            .iter()
            .map(|(issuer, serial)| cert_key(issuer, serial))
            .collect();
        positive.sort_unstable();
        positive.dedup();
        negative.retain(|k| !positive.contains(k));
        negative.sort_unstable();
        negative.dedup();

        let mut levels = Vec::new();
        let mut current_pos = positive;
        let mut current_neg = negative;
        for depth in 0..MAX_LEVELS {
            if current_pos.is_empty() {
                break;
            }
            let salt = u32::try_from(depth).unwrap_or(0).wrapping_mul(0x9E37_79B1) ^ 0xA511_E9B3;
            let level = BloomLevel::build(&current_pos, salt, 12, 7);
            let false_positives: Vec<[u8; 32]> = current_neg
                .into_iter()
                .filter(|key| level.contains(key))
                .collect();
            levels.push(level);
            // Swap: next level stores false positives from the opposite set.
            current_neg = current_pos;
            current_pos = false_positives;
        }
        Self {
            generated_at_unix,
            max_age_secs,
            revoked_at_even: true,
            covered_issuers,
            levels,
        }
    }

    /// Checks revocation status of `(issuer_spki_sha256, serial)` at `now_unix`.
    #[must_use]
    pub fn check(
        &self,
        issuer_spki_sha256: &[u8; 32],
        serial: &[u8],
        now_unix: u64,
    ) -> RevocationStatus {
        if self.max_age_secs > 0
            && now_unix > self.generated_at_unix.saturating_add(self.max_age_secs)
        {
            return RevocationStatus::NotCovered;
        }
        if self
            .covered_issuers
            .binary_search(issuer_spki_sha256)
            .is_err()
        {
            return RevocationStatus::NotCovered;
        }
        let key = cert_key(issuer_spki_sha256, serial);
        let mut matched_depth = 0usize;
        for level in &self.levels {
            if level.contains(&key) {
                matched_depth += 1;
            } else {
                break;
            }
        }
        let is_revoked = if self.revoked_at_even {
            matched_depth % 2 == 1
        } else {
            matched_depth.is_multiple_of(2)
        };
        if is_revoked {
            RevocationStatus::Revoked
        } else {
            RevocationStatus::Valid
        }
    }

    /// Serializes this filter with magic header, version, and trailing SHA-256 integrity hash.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(CRLITE_MAGIC);
        out.extend_from_slice(&self.generated_at_unix.to_be_bytes());
        out.extend_from_slice(&self.max_age_secs.to_be_bytes());
        out.push(u8::from(self.revoked_at_even));
        out.extend_from_slice(
            &u32::try_from(self.covered_issuers.len())
                .unwrap_or(0)
                .to_be_bytes(),
        );
        for issuer in &self.covered_issuers {
            out.extend_from_slice(issuer);
        }
        out.push(u8::try_from(self.levels.len()).unwrap_or(0));
        for level in &self.levels {
            out.extend_from_slice(&level.num_bits.to_be_bytes());
            out.push(level.num_hashes);
            out.extend_from_slice(&level.salt.to_be_bytes());
            out.extend_from_slice(&u32::try_from(level.bits.len()).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(&level.bits);
        }
        let checksum = sha256_bytes(&out);
        out.extend_from_slice(&checksum);
        out
    }

    /// Decodes a serialized filter, verifying magic, SHA-256 checksum, and safe size bounds.
    pub fn decode(bytes: &[u8]) -> Result<Self, CrliteError> {
        if bytes.len() < CRLITE_MAGIC.len() + 32 {
            return Err(CrliteError::Truncated);
        }
        let payload_len = bytes.len() - 32;
        let payload = &bytes[..payload_len];
        let expected_sum = &bytes[payload_len..];
        if sha256_bytes(payload) != expected_sum {
            return Err(CrliteError::ChecksumMismatch);
        }
        if !payload.starts_with(CRLITE_MAGIC) {
            return Err(CrliteError::BadMagic);
        }
        let mut cur = &payload[CRLITE_MAGIC.len()..];
        let generated_at_unix = read_u64(&mut cur)?;
        let max_age_secs = read_u64(&mut cur)?;
        let revoked_at_even = read_u8(&mut cur)? != 0;
        let issuer_count = usize::try_from(read_u32(&mut cur)?).unwrap_or(usize::MAX);
        if issuer_count > 65_536 {
            return Err(CrliteError::LimitExceeded);
        }
        let mut covered_issuers = Vec::with_capacity(issuer_count);
        for _ in 0..issuer_count {
            if cur.len() < 32 {
                return Err(CrliteError::Truncated);
            }
            let mut issuer = [0u8; 32];
            issuer.copy_from_slice(&cur[..32]);
            cur = &cur[32..];
            covered_issuers.push(issuer);
        }
        covered_issuers.sort_unstable();
        covered_issuers.dedup();
        let level_count = usize::from(read_u8(&mut cur)?);
        if level_count > MAX_LEVELS {
            return Err(CrliteError::LimitExceeded);
        }
        let mut levels = Vec::with_capacity(level_count);
        let mut total_bytes = 0usize;
        for _ in 0..level_count {
            let num_bits = read_u32(&mut cur)?;
            let num_hashes = read_u8(&mut cur)?;
            let salt = read_u32(&mut cur)?;
            let byte_len = usize::try_from(read_u32(&mut cur)?).unwrap_or(usize::MAX);
            total_bytes = total_bytes.saturating_add(byte_len);
            if total_bytes > MAX_FILTER_BYTES || num_hashes == 0 || num_hashes > MAX_HASHES {
                return Err(CrliteError::LimitExceeded);
            }
            if byte_len == 0 || num_bits == 0 || (num_bits as usize) > byte_len * 8 {
                return Err(CrliteError::InvalidLevel);
            }
            if cur.len() < byte_len {
                return Err(CrliteError::Truncated);
            }
            let bits = cur[..byte_len].to_vec();
            cur = &cur[byte_len..];
            levels.push(BloomLevel {
                num_bits,
                num_hashes,
                salt,
                bits,
            });
        }
        if !cur.is_empty() {
            return Err(CrliteError::Truncated);
        }
        Ok(Self {
            generated_at_unix,
            max_age_secs,
            revoked_at_even,
            covered_issuers,
            levels,
        })
    }
}

fn cert_key(issuer_spki_sha256: &[u8; 32], serial: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(32 + serial.len());
    buf.extend_from_slice(issuer_spki_sha256);
    buf.extend_from_slice(serial);
    sha256_bytes(&buf)
}

fn bit_index(key: &[u8; 32], salt: u32, hash_idx: u8, num_bits: u32) -> usize {
    // Derive independent 64-bit hashes via SplitMix64 mixing over SHA-256 output words.
    let mut w0 = [0u8; 8];
    let mut w1 = [0u8; 8];
    w0.copy_from_slice(&key[0..8]);
    w1.copy_from_slice(&key[8..16]);
    let mut x = u64::from_le_bytes(w0)
        ^ u64::from_le_bytes(w1).rotate_left(u32::from(hash_idx) + 1)
        ^ u64::from(salt).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(hash_idx).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    usize::try_from(x % u64::from(num_bits)).unwrap_or(0)
}

fn read_u8(cur: &mut &[u8]) -> Result<u8, CrliteError> {
    let Some((&b, rest)) = cur.split_first() else {
        return Err(CrliteError::Truncated);
    };
    *cur = rest;
    Ok(b)
}

fn read_u32(cur: &mut &[u8]) -> Result<u32, CrliteError> {
    if cur.len() < 4 {
        return Err(CrliteError::Truncated);
    }
    let mut b = [0u8; 4];
    b.copy_from_slice(&cur[..4]);
    *cur = &cur[4..];
    Ok(u32::from_be_bytes(b))
}

fn read_u64(cur: &mut &[u8]) -> Result<u64, CrliteError> {
    if cur.len() < 8 {
        return Err(CrliteError::Truncated);
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&cur[..8]);
    *cur = &cur[8..];
    Ok(u64::from_be_bytes(b))
}
