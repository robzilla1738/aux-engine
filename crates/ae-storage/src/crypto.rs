//! `WebCrypto` service-layer primitives implemented with `aws-lc-rs`.
//!
//! This module is deliberately typed Rust, not a JavaScript `WebIDL` binding.
//! It covers SHA digests, HMAC, HKDF, PBKDF2, AES-GCM (every tag length
//! `WebCrypto` permits), AES-CBC, AES-CTR, AES-KW, Ed25519, X25519, ECDSA
//! P-256 with SHA-256, and RSA-OAEP with SHA-256. Algorithm normalization,
//! key usages, JWK, and JavaScript exception mapping are outside this module.
//! Raw key bytes, PKCS#8, and X.509 `SubjectPublicKeyInfo` are the encodings
//! these primitives consume; this is not `importKey` or `exportKey`.
//!
//! Spec: Web Cryptography API Level 2 §32.3.1 (digest), §31.6.1 and §31.6.2
//! (HMAC), §22.4.1 and §22.4.2 (RSA-OAEP), §23.7.1 and §23.7.2 (ECDSA),
//! §25.3.1 and §25.3.2 (Ed25519), §26.3.1 (X25519), §27.7.1 and §27.7.2
//! (AES-CTR), §28.4.1 and §28.4.2 (AES-CBC), §29.4.1 and §29.4.2 (AES-GCM),
//! §30.3.1 and §30.3.2 (AES-KW), §33.4.1 (HKDF), and §34.4.1 (PBKDF2).
//!
//! AES-CTR increments only the rightmost `length` bits of the 16-byte counter
//! block, as a big-endian integer modulo `2^length` (NIST SP 800-38A Appendix
//! B.1). Those bits may wrap to zero. The operation fails when a counter
//! block would be used twice, which is when the input needs more blocks than
//! `2^length`. `aws-lc-rs` CTR increments the whole 128-bit block, so this
//! module applies the AES block primitive itself.
//!
//! AES-CBC uses a 16-byte IV and PKCS#7 padding (RFC 5652 §6.3) around NIST SP
//! 800-38A CBC. An empty plaintext encrypts as one full padding block.
//! Decryption rejects an empty ciphertext, a length that is not a multiple of
//! the block size, and invalid padding.
//!
//! AES-KW is RFC 3394 with the default IV, for 128-, 192-, and 256-bit KEKs.
//! Key data must be a multiple of 8 bytes and at least 16 bytes (`n >= 2`).
//! An integrity failure is one error and does not return plaintext. AES-KWP
//! (RFC 5649) is not implemented. `aws-lc-rs` key wrap has no AES-192, so the
//! RFC 3394 rounds run on the AES block primitive.
//!
//! ECDSA P-256 signatures are raw IEEE P1363 `r || s` (32 bytes each), which
//! is the `WebCrypto` `EcdsaParams` format. DER signatures are rejected.
//! Signing is not deterministic. RSA-OAEP uses SHA-256 for both the hash and
//! MGF1. An empty label is the absent label. Every RSA-OAEP decrypt failure
//! is the same error.
//!
//! AES-GCM notes:
//!
//! * Tags of 32, 64, 96, 104, 112, 120, and 128 bits are supported exactly as
//!   required by `WebCrypto` §29.4.1 and §29.4.2. Truncated tags are the
//!   most-significant bytes of the full NIST SP 800-38D tag. Verification
//!   recomputes the full tag before comparing only the requested prefix with
//!   `aws-lc-rs`'s constant-time byte comparison.
//! * A 12-byte IV is the deterministic construction recommended by NIST SP
//!   800-38D §8.2.1. For that IV shape and a 128-bit tag this module uses the
//!   `aws-lc-rs` AEAD directly. For shorter tags, `aws-lc-rs` still computes a
//!   128-bit tag internally and this module truncates it on encryption.
//! * `WebCrypto` passes other non-empty IV lengths to NIST SP 800-38D, which
//!   defines `J0` by GHASH for IVs whose length is not 96 bits. `aws-lc-rs`
//!   exposes only 12-byte nonces in its public AEAD API, so those IVs use the
//!   local, spec-exact GCM construction in this file. That construction uses
//!   `aws-lc-rs` only as the AES block primitive; it never exposes ECB as an
//!   encryption mode. An empty IV is rejected because it is outside the input
//!   domain of SP 800-38D §7.1 and §7.2.
//! * Nonce uniqueness for a key remains the caller's responsibility. Reusing
//!   an AES-GCM `(key, IV)` pair is catastrophic for confidentiality and
//!   authenticity.
//!
//! SHA-1 is exposed only as `DigestAlgorithm::Sha1Legacy` for digest
//! interoperability. SHA-1 HMAC and SHA-1 password/key derivation are not part
//! of this service-layer batch.

mod ec;
mod key_info;
mod okp;
mod rsa;

pub use ec::{
    EcCurve, EcSigningKey, EcdhPrivateKey, ec_public_point_from_raw, ec_public_point_from_spki,
    ec_public_spki, ecdsa_verify,
};
pub use okp::OkpAlgorithm;
pub use rsa::{RsaPrivateComponents, RsaPrivateKey, RsaPublicComponents, RsaPublicKey};

use std::fmt;
use std::num::NonZeroU32;

use aws_lc_rs::aead::{
    self, AES_128_GCM, AES_192_GCM, AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey,
};
use aws_lc_rs::cipher::{
    self, AES_128, AES_192, AES_256, DecryptingKey, DecryptionContext, EncryptingKey,
    EncryptionContext, PaddedBlockDecryptingKey, PaddedBlockEncryptingKey, UnboundCipherKey,
};
use aws_lc_rs::digest::{self, SHA1_FOR_LEGACY_USE_ONLY, SHA256, SHA384, SHA512};
use aws_lc_rs::encoding::{
    AsBigEndian, AsDer, Curve25519SeedBin, EcPrivateKeyBin, PublicKeyX509Der,
};
use aws_lc_rs::hkdf::{self, HKDF_SHA256, HKDF_SHA384, HKDF_SHA512};
use aws_lc_rs::hmac::{self, HMAC_SHA256, HMAC_SHA384, HMAC_SHA512};
use aws_lc_rs::iv::FixedLength;
use aws_lc_rs::pbkdf2::{self, PBKDF2_HMAC_SHA256, PBKDF2_HMAC_SHA384, PBKDF2_HMAC_SHA512};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{
    OAEP_SHA256_MGF1SHA256, OaepPrivateDecryptingKey, OaepPublicEncryptingKey,
    PrivateDecryptingKey, PublicEncryptingKey,
};
use aws_lc_rs::signature::{KeyPair as _, ParsedPublicKey};
use aws_lc_rs::{agreement, constant_time, signature};

/// Failure of a `WebCrypto` primitive in this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// AES key length is not 16, 24, or 32 bytes.
    InvalidAesKeyLength {
        /// Length supplied by the caller.
        actual: usize,
    },
    /// AES-CBC IV or AES-CTR counter block was not 16 bytes.
    InvalidAesBlockIvLength {
        /// Length supplied by the caller.
        actual: usize,
    },
    /// AES-CBC ciphertext was empty, not a multiple of the block size, or PKCS#7 padding was invalid.
    InvalidPkcs7Padding,
    /// AES-CTR `length` was not in `1..=128`.
    InvalidAesCtrLength {
        /// Bit length supplied by the caller.
        actual: u32,
    },
    /// An AES-CTR message would reuse a counter block.
    AesCtrCounterRepeated,
    /// AES-KW input was not a multiple of 8 bytes, or was shorter than RFC 3394 allows.
    InvalidAesKwDataLength {
        /// Length supplied by the caller.
        actual: usize,
    },
    /// AES-KW integrity check failed.
    AesKwIntegrityFailed,
    /// AES-GCM IV was empty. Non-empty arbitrary-length IVs are accepted.
    InvalidIvLength {
        /// Length supplied by the caller.
        actual: usize,
    },
    /// An untyped AES-GCM tag length was not in `WebCrypto`'s valid set.
    InvalidTagLengthBits {
        /// Bit length supplied by the caller.
        actual: u32,
    },
    /// The IV exceeds `WebCrypto`'s length bound.
    IvTooLong,
    /// Additional authenticated data exceeds `WebCrypto`'s length bound.
    AdditionalDataTooLong,
    /// Plaintext exceeds `WebCrypto`'s AES-GCM length bound.
    PlaintextTooLong,
    /// Ciphertext input was shorter than the selected authentication tag.
    CiphertextTooShort {
        /// Total byte length of ciphertext and tag input.
        actual: usize,
        /// Required tag bytes.
        tag_bytes: usize,
    },
    /// AES-GCM authentication failed.
    DecryptFailed,
    /// HMAC verification failed.
    MacMismatch,
    /// An Ed25519, X25519, ECDSA P-256, or RSA private key was malformed or could not be used.
    InvalidPrivateKey,
    /// An RSA public key could not be parsed.
    InvalidPublicKey,
    /// X25519 key agreement failed. In particular, the all-zero shared secret required
    /// to be rejected by RFC 7748 §6.1 never reaches the caller.
    KeyAgreementFailed,
    /// HKDF output exceeded RFC 5869's `255 * HashLen` bound.
    HkdfOutputTooLong {
        /// Requested bytes.
        requested: usize,
        /// Maximum bytes for the selected hash.
        maximum: usize,
    },
    /// PBKDF2 output exceeded RFC 8018's `(2^32 - 1) * HashLen` bound.
    Pbkdf2OutputTooLong {
        /// Requested bytes as a wide integer.
        requested: u128,
        /// Maximum bytes for the selected hash as a wide integer.
        maximum: u128,
    },
    /// RSA-OAEP plaintext is longer than the key and SHA-256 allow.
    RsaMessageTooLong {
        /// Plaintext length supplied by the caller.
        actual: usize,
        /// Maximum plaintext length for this key.
        maximum: usize,
    },
    /// RSA-OAEP decryption failed. Padding, label, and ciphertext failures are not distinguished.
    RsaOaepDecryptFailed,
    /// RSA-PSS `saltLength` exceeds the modulus and hash capacity.
    InvalidRsaPssSaltLength {
        /// Salt length in bytes requested by the caller.
        actual: u32,
        /// Maximum salt length in bytes permitted for this key and hash.
        maximum: u32,
    },
    /// The underlying implementation rejected a request whose inputs had already
    /// been validated. This is not used for normal authentication failures.
    Internal,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAesKeyLength { actual } => {
                write!(
                    formatter,
                    "AES key length {actual} is not 16, 24, or 32 bytes"
                )
            }
            Self::InvalidAesBlockIvLength { actual } => write!(
                formatter,
                "AES-CBC IV or AES-CTR counter length {actual} is not 16 bytes"
            ),
            Self::InvalidPkcs7Padding => formatter.write_str(
                "AES-CBC ciphertext is empty, not a multiple of the block size, or has invalid PKCS#7 padding",
            ),
            Self::InvalidAesCtrLength { actual } => write!(
                formatter,
                "AES-CTR counter length {actual} is not between 1 and 128 bits"
            ),
            Self::AesCtrCounterRepeated => {
                formatter.write_str("AES-CTR counter block would repeat")
            }
            Self::InvalidAesKwDataLength { actual } => write!(
                formatter,
                "AES-KW data length {actual} is not a multiple of 8 bytes of at least the RFC 3394 minimum"
            ),
            Self::AesKwIntegrityFailed => formatter.write_str("AES-KW integrity check failed"),
            Self::InvalidIvLength { actual } => {
                write!(formatter, "AES-GCM IV length {actual} is empty")
            }
            Self::InvalidTagLengthBits { actual } => write!(
                formatter,
                "AES-GCM tag length {actual} is not 32, 64, 96, 104, 112, 120, or 128 bits"
            ),
            Self::IvTooLong => formatter.write_str("AES-GCM IV exceeds 2^64 - 1 bytes"),
            Self::AdditionalDataTooLong => {
                formatter.write_str("AES-GCM additional data exceeds 2^64 - 1 bytes")
            }
            Self::PlaintextTooLong => {
                formatter.write_str("AES-GCM plaintext exceeds 2^39 - 256 bytes")
            }
            Self::CiphertextTooShort { actual, tag_bytes } => write!(
                formatter,
                "AES-GCM input length {actual} is shorter than tag length {tag_bytes}"
            ),
            Self::DecryptFailed => formatter.write_str("AES-GCM authentication failed"),
            Self::MacMismatch => formatter.write_str("HMAC verification failed"),
            Self::InvalidPrivateKey => formatter.write_str("private key is invalid"),
            Self::InvalidPublicKey => formatter.write_str("public key is invalid"),
            Self::KeyAgreementFailed => formatter.write_str("X25519 key agreement failed"),
            Self::HkdfOutputTooLong { requested, maximum } => write!(
                formatter,
                "HKDF output length {requested} exceeds maximum {maximum} bytes"
            ),
            Self::Pbkdf2OutputTooLong { requested, maximum } => write!(
                formatter,
                "PBKDF2 output length {requested} exceeds maximum {maximum} bytes"
            ),
            Self::RsaMessageTooLong { actual, maximum } => write!(
                formatter,
                "RSA-OAEP plaintext length {actual} exceeds maximum {maximum} bytes"
            ),
            Self::RsaOaepDecryptFailed => formatter.write_str("RSA-OAEP decryption failed"),
            Self::InvalidRsaPssSaltLength { actual, maximum } => write!(
                formatter,
                "RSA-PSS salt length {actual} exceeds maximum {maximum} bytes"
            ),
            Self::Internal => formatter.write_str("crypto implementation failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// SHA-2 hash algorithms accepted for keyed and derivation operations in this batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecureHashAlgorithm {
    /// SHA-256, with a 32-byte output.
    Sha256,
    /// SHA-384, with a 48-byte output.
    Sha384,
    /// SHA-512, with a 64-byte output.
    Sha512,
}

impl SecureHashAlgorithm {
    /// Output length in bytes.
    #[must_use]
    pub const fn output_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    const fn aws_hmac(self) -> hmac::Algorithm {
        match self {
            Self::Sha256 => HMAC_SHA256,
            Self::Sha384 => HMAC_SHA384,
            Self::Sha512 => HMAC_SHA512,
        }
    }

    const fn aws_hkdf(self) -> hkdf::Algorithm {
        match self {
            Self::Sha256 => HKDF_SHA256,
            Self::Sha384 => HKDF_SHA384,
            Self::Sha512 => HKDF_SHA512,
        }
    }

    const fn aws_pbkdf2(self) -> pbkdf2::Algorithm {
        match self {
            Self::Sha256 => PBKDF2_HMAC_SHA256,
            Self::Sha384 => PBKDF2_HMAC_SHA384,
            Self::Sha512 => PBKDF2_HMAC_SHA512,
        }
    }
}

/// Digest algorithms exposed for `WebCrypto`-style one-shot hashing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigestAlgorithm {
    /// SHA-1, retained only for legacy digest interoperability.
    Sha1Legacy,
    /// SHA-256.
    Sha256,
    /// SHA-384.
    Sha384,
    /// SHA-512.
    Sha512,
}

impl DigestAlgorithm {
    /// Output length in bytes.
    #[must_use]
    pub const fn output_len(self) -> usize {
        match self {
            Self::Sha1Legacy => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    const fn aws(self) -> &'static digest::Algorithm {
        match self {
            Self::Sha1Legacy => &SHA1_FOR_LEGACY_USE_ONLY,
            Self::Sha256 => &SHA256,
            Self::Sha384 => &SHA384,
            Self::Sha512 => &SHA512,
        }
    }
}

/// A digest whose byte length is fixed by its algorithm variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigestOutput {
    /// SHA-1 output. Retained only for legacy interoperability.
    Sha1Legacy([u8; 20]),
    /// SHA-256 output.
    Sha256([u8; 32]),
    /// SHA-384 output.
    Sha384([u8; 48]),
    /// SHA-512 output.
    Sha512([u8; 64]),
}

impl DigestOutput {
    /// Algorithm that produced this value.
    #[must_use]
    pub const fn algorithm(&self) -> DigestAlgorithm {
        match self {
            Self::Sha1Legacy(_) => DigestAlgorithm::Sha1Legacy,
            Self::Sha256(_) => DigestAlgorithm::Sha256,
            Self::Sha384(_) => DigestAlgorithm::Sha384,
            Self::Sha512(_) => DigestAlgorithm::Sha512,
        }
    }

    /// Digest bytes. Their length is always [`DigestAlgorithm::output_len`].
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha1Legacy(bytes) => bytes,
            Self::Sha256(bytes) => bytes,
            Self::Sha384(bytes) => bytes,
            Self::Sha512(bytes) => bytes,
        }
    }
}

impl AsRef<[u8]> for DigestOutput {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Computes a one-shot digest.
///
/// Spec: Web Cryptography API Level 2 §32.3.1; FIPS 180-4 §6.1, §6.2, §6.5,
/// and §6.4 for SHA-1, SHA-256, SHA-384, and SHA-512 respectively.
#[must_use]
pub fn digest_bytes(algorithm: DigestAlgorithm, data: &[u8]) -> DigestOutput {
    let value = digest::digest(algorithm.aws(), data);
    match algorithm {
        DigestAlgorithm::Sha1Legacy => {
            let mut out = [0_u8; 20];
            out.copy_from_slice(value.as_ref());
            DigestOutput::Sha1Legacy(out)
        }
        DigestAlgorithm::Sha256 => {
            let mut out = [0_u8; 32];
            out.copy_from_slice(value.as_ref());
            DigestOutput::Sha256(out)
        }
        DigestAlgorithm::Sha384 => {
            let mut out = [0_u8; 48];
            out.copy_from_slice(value.as_ref());
            DigestOutput::Sha384(out)
        }
        DigestAlgorithm::Sha512 => {
            let mut out = [0_u8; 64];
            out.copy_from_slice(value.as_ref());
            DigestOutput::Sha512(out)
        }
    }
}

/// SHA-1 digest of `data`, retained for legacy interoperability.
///
/// Spec: FIPS 180-4 §6.1 as referenced by Web Cryptography API Level 2 §32.3.1.
#[must_use]
pub fn sha1_legacy(data: &[u8]) -> [u8; 20] {
    let value = digest::digest(&SHA1_FOR_LEGACY_USE_ONLY, data);
    let mut out = [0_u8; 20];
    out.copy_from_slice(value.as_ref());
    out
}

/// SHA-256 digest of `data`.
///
/// Spec: FIPS 180-4 §6.2 as referenced by Web Cryptography API Level 2 §32.3.1.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let value = digest::digest(&SHA256, data);
    let mut out = [0_u8; 32];
    out.copy_from_slice(value.as_ref());
    out
}

/// SHA-384 digest of `data`.
///
/// Spec: FIPS 180-4 §6.5 as referenced by Web Cryptography API Level 2 §32.3.1.
#[must_use]
pub fn sha384(data: &[u8]) -> [u8; 48] {
    let value = digest::digest(&SHA384, data);
    let mut out = [0_u8; 48];
    out.copy_from_slice(value.as_ref());
    out
}

/// SHA-512 digest of `data`.
///
/// Spec: FIPS 180-4 §6.4 as referenced by Web Cryptography API Level 2 §32.3.1.
#[must_use]
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let value = digest::digest(&SHA512, data);
    let mut out = [0_u8; 64];
    out.copy_from_slice(value.as_ref());
    out
}

/// An HMAC tag whose byte length is fixed by its algorithm variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MacTag {
    /// HMAC-SHA-256 output.
    Sha256([u8; 32]),
    /// HMAC-SHA-384 output.
    Sha384([u8; 48]),
    /// HMAC-SHA-512 output.
    Sha512([u8; 64]),
}

impl MacTag {
    /// Hash algorithm used for this tag.
    #[must_use]
    pub const fn algorithm(&self) -> SecureHashAlgorithm {
        match self {
            Self::Sha256(_) => SecureHashAlgorithm::Sha256,
            Self::Sha384(_) => SecureHashAlgorithm::Sha384,
            Self::Sha512(_) => SecureHashAlgorithm::Sha512,
        }
    }

    /// Tag bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha256(bytes) => bytes,
            Self::Sha384(bytes) => bytes,
            Self::Sha512(bytes) => bytes,
        }
    }
}

impl AsRef<[u8]> for MacTag {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Reusable HMAC key.
///
/// Empty keys follow RFC 2104 padding. Keys longer than the hash block size
/// are first hashed as required by RFC 2104 §2 and NIST SP 800-224 §2.
#[derive(Clone)]
pub struct HmacKey {
    algorithm: SecureHashAlgorithm,
    inner: hmac::Key,
}

impl fmt::Debug for HmacKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HmacKey")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl HmacKey {
    /// Constructs a key for `algorithm`.
    #[must_use]
    pub fn new(algorithm: SecureHashAlgorithm, key: &[u8]) -> Self {
        Self {
            algorithm,
            inner: hmac::Key::new(algorithm.aws_hmac(), key),
        }
    }

    /// Hash algorithm for this key.
    #[must_use]
    pub const fn algorithm(&self) -> SecureHashAlgorithm {
        self.algorithm
    }

    /// Computes the HMAC tag for `data`.
    ///
    /// Spec: Web Cryptography API Level 2 §31.6.1; NIST SP 800-224 §2.
    #[must_use]
    pub fn sign(&self, data: &[u8]) -> MacTag {
        let tag = hmac::sign(&self.inner, data);
        match self.algorithm {
            SecureHashAlgorithm::Sha256 => {
                let mut out = [0_u8; 32];
                out.copy_from_slice(tag.as_ref());
                MacTag::Sha256(out)
            }
            SecureHashAlgorithm::Sha384 => {
                let mut out = [0_u8; 48];
                out.copy_from_slice(tag.as_ref());
                MacTag::Sha384(out)
            }
            SecureHashAlgorithm::Sha512 => {
                let mut out = [0_u8; 64];
                out.copy_from_slice(tag.as_ref());
                MacTag::Sha512(out)
            }
        }
    }

    /// Verifies `tag` for `data`.
    ///
    /// The expected tag length is fixed by the key's algorithm. After that public
    /// length check, comparison is constant time with respect to tag contents as
    /// required by Web Cryptography API Level 2 §31.6.2.
    ///
    /// # Errors
    /// Returns [`CryptoError::MacMismatch`] when the length or bytes do not match.
    pub fn verify(&self, data: &[u8], tag: &[u8]) -> Result<(), CryptoError> {
        hmac::verify(&self.inner, data, tag).map_err(|_| CryptoError::MacMismatch)
    }
}

/// Computes an HMAC in one shot.
///
/// Spec: Web Cryptography API Level 2 §31.6.1; NIST SP 800-224 §2.
#[must_use]
pub fn hmac_sign(algorithm: SecureHashAlgorithm, key: &[u8], data: &[u8]) -> MacTag {
    HmacKey::new(algorithm, key).sign(data)
}

/// Verifies an HMAC in one shot.
///
/// # Errors
/// Returns [`CryptoError::MacMismatch`] when verification fails.
pub fn hmac_verify(
    algorithm: SecureHashAlgorithm,
    key: &[u8],
    data: &[u8],
    tag: &[u8],
) -> Result<(), CryptoError> {
    HmacKey::new(algorithm, key).verify(data, tag)
}

/// AES-GCM tag lengths allowed by `WebCrypto`.
///
/// Spec: Web Cryptography API Level 2 §29.4.1 and §29.4.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AesGcmTagLength {
    /// 32-bit tag, permitted by `WebCrypto` but weak in most applications.
    Bits32,
    /// 64-bit tag, permitted by `WebCrypto` but weak in most applications.
    Bits64,
    /// 96-bit tag.
    Bits96,
    /// 104-bit tag.
    Bits104,
    /// 112-bit tag.
    Bits112,
    /// 120-bit tag.
    Bits120,
    /// 128-bit tag.
    Bits128,
}

impl AesGcmTagLength {
    /// Length in bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        match self {
            Self::Bits32 => 32,
            Self::Bits64 => 64,
            Self::Bits96 => 96,
            Self::Bits104 => 104,
            Self::Bits112 => 112,
            Self::Bits120 => 120,
            Self::Bits128 => 128,
        }
    }

    /// Length in bytes. Every `WebCrypto`-valid tag length is byte-aligned.
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Self::Bits32 => 4,
            Self::Bits64 => 8,
            Self::Bits96 => 12,
            Self::Bits104 => 13,
            Self::Bits112 => 14,
            Self::Bits120 => 15,
            Self::Bits128 => 16,
        }
    }
}

impl TryFrom<u32> for AesGcmTagLength {
    type Error = CryptoError;

    fn try_from(bits: u32) -> Result<Self, Self::Error> {
        match bits {
            32 => Ok(Self::Bits32),
            64 => Ok(Self::Bits64),
            96 => Ok(Self::Bits96),
            104 => Ok(Self::Bits104),
            112 => Ok(Self::Bits112),
            120 => Ok(Self::Bits120),
            128 => Ok(Self::Bits128),
            actual => Err(CryptoError::InvalidTagLengthBits { actual }),
        }
    }
}

/// Parameters for one AES-GCM operation.
///
/// `iv` must be non-empty. A 12-byte IV uses SP 800-38D's deterministic `J0`
/// construction; every other non-empty length uses the GHASH-derived `J0`
/// construction. `additional_data` is optional in `WebCrypto` and passing an
/// empty slice has exactly the same cryptographic meaning as omitting it.
#[derive(Debug, Clone, Copy)]
pub struct AesGcmParameters<'a> {
    /// Initialization vector.
    pub iv: &'a [u8],
    /// Additional authenticated data.
    pub additional_data: &'a [u8],
    /// Authentication tag length.
    pub tag_length: AesGcmTagLength,
}

impl<'a> AesGcmParameters<'a> {
    /// Constructs parameters with an explicit tag length.
    #[must_use]
    pub const fn new(iv: &'a [u8], additional_data: &'a [u8], tag_length: AesGcmTagLength) -> Self {
        Self {
            iv,
            additional_data,
            tag_length,
        }
    }

    /// Constructs parameters with `WebCrypto`'s default 128-bit tag length.
    #[must_use]
    pub const fn default_tag(iv: &'a [u8], additional_data: &'a [u8]) -> Self {
        Self::new(iv, additional_data, AesGcmTagLength::Bits128)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AesWidth {
    Bits128,
    Bits192,
    Bits256,
}

impl AesWidth {
    fn aead_algorithm(self) -> &'static aead::Algorithm {
        match self {
            Self::Bits128 => &AES_128_GCM,
            Self::Bits192 => &AES_192_GCM,
            Self::Bits256 => &AES_256_GCM,
        }
    }

    fn cipher_algorithm(self) -> &'static cipher::Algorithm {
        match self {
            Self::Bits128 => &AES_128,
            Self::Bits192 => &AES_192,
            Self::Bits256 => &AES_256,
        }
    }
}

fn aes_width(key: &[u8]) -> Result<AesWidth, CryptoError> {
    match key.len() {
        16 => Ok(AesWidth::Bits128),
        24 => Ok(AesWidth::Bits192),
        32 => Ok(AesWidth::Bits256),
        actual => Err(CryptoError::InvalidAesKeyLength { actual }),
    }
}

const AES_GCM_MAX_PLAINTEXT_BYTES: u64 = (1_u64 << 39) - 256;
const AES_BLOCK_BYTES: usize = 16;
const AES_GCM_FULL_TAG_BYTES: usize = 16;
const AES_GCM_STANDARD_IV_BYTES: usize = 12;

fn checked_len(bytes: &[u8]) -> Option<u64> {
    u64::try_from(bytes.len()).ok()
}

fn validate_aes_gcm_parameters(parameters: AesGcmParameters<'_>) -> Result<(), CryptoError> {
    if parameters.iv.is_empty() {
        return Err(CryptoError::InvalidIvLength { actual: 0 });
    }
    if checked_len(parameters.iv).is_none() {
        return Err(CryptoError::IvTooLong);
    }
    if checked_len(parameters.additional_data).is_none() {
        return Err(CryptoError::AdditionalDataTooLong);
    }
    Ok(())
}

fn validate_aes_gcm_key_and_parameters(
    key: &[u8],
    parameters: AesGcmParameters<'_>,
) -> Result<AesWidth, CryptoError> {
    validate_aes_gcm_parameters(parameters)?;
    aes_width(key)
}

/// Encrypts `plaintext` and returns ciphertext followed by the selected tag.
///
/// Spec: Web Cryptography API Level 2 §29.4.1 and NIST SP 800-38D §7.1.
///
/// # Errors
/// Returns a key, IV, length, or internal error. It never silently changes the
/// IV length, tag length, or plaintext length.
pub fn aes_gcm_encrypt(
    key: &[u8],
    parameters: AesGcmParameters<'_>,
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let width = validate_aes_gcm_key_and_parameters(key, parameters)?;
    if checked_len(plaintext).is_none_or(|len| len > AES_GCM_MAX_PLAINTEXT_BYTES) {
        return Err(CryptoError::PlaintextTooLong);
    }

    if parameters.iv.len() == AES_GCM_STANDARD_IV_BYTES {
        let mut out = plaintext.to_vec();
        let (cipher_key, nonce) = aws_aead_key(width, key, parameters.iv)?;
        cipher_key
            .seal_in_place_append_tag(nonce, Aad::from(parameters.additional_data), &mut out)
            .map_err(|_| CryptoError::Internal)?;
        let full_len = plaintext
            .len()
            .checked_add(AES_GCM_FULL_TAG_BYTES)
            .ok_or(CryptoError::PlaintextTooLong)?;
        debug_assert_eq!(out.len(), full_len);
        out.truncate(
            plaintext
                .len()
                .checked_add(parameters.tag_length.bytes())
                .ok_or(CryptoError::PlaintextTooLong)?,
        );
        return Ok(out);
    }

    let cipher = AesBlockCipher::new(width, key)?;
    aes_gcm_encrypt_spec(&cipher, parameters, plaintext)
}

/// Decrypts ciphertext-then-tag produced by [`aes_gcm_encrypt`].
///
/// The plaintext is not decrypted or returned unless authentication succeeds.
///
/// Spec: Web Cryptography API Level 2 §29.4.2 and NIST SP 800-38D §7.2.
///
/// # Errors
/// Returns [`CryptoError::DecryptFailed`] when authentication fails, or a key,
/// IV, length, or internal error for malformed parameters.
pub fn aes_gcm_decrypt(
    key: &[u8],
    parameters: AesGcmParameters<'_>,
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let width = validate_aes_gcm_key_and_parameters(key, parameters)?;
    let tag_bytes = parameters.tag_length.bytes();
    if ciphertext_and_tag.len() < tag_bytes {
        return Err(CryptoError::CiphertextTooShort {
            actual: ciphertext_and_tag.len(),
            tag_bytes,
        });
    }

    if parameters.iv.len() == AES_GCM_STANDARD_IV_BYTES
        && parameters.tag_length == AesGcmTagLength::Bits128
    {
        let (cipher_key, nonce) = aws_aead_key(width, key, parameters.iv)?;
        let mut buffer = ciphertext_and_tag.to_vec();
        let plaintext = cipher_key
            .open_in_place(nonce, Aad::from(parameters.additional_data), &mut buffer)
            .map_err(|_| CryptoError::DecryptFailed)?;
        return Ok(plaintext.to_vec());
    }

    let cipher = AesBlockCipher::new(width, key)?;
    aes_gcm_decrypt_spec(&cipher, parameters, ciphertext_and_tag)
}

fn aws_aead_key(
    width: AesWidth,
    key: &[u8],
    iv: &[u8],
) -> Result<(LessSafeKey, Nonce), CryptoError> {
    let unbound =
        UnboundKey::new(width.aead_algorithm(), key).map_err(|_| CryptoError::Internal)?;
    let nonce = Nonce::try_assume_unique_for_key(iv)
        .map_err(|_| CryptoError::InvalidIvLength { actual: iv.len() })?;
    Ok((LessSafeKey::new(unbound), nonce))
}

struct AesBlockCipher {
    encrypting: EncryptingKey,
    decrypting: DecryptingKey,
}

impl AesBlockCipher {
    fn new(width: AesWidth, key: &[u8]) -> Result<Self, CryptoError> {
        let algorithm = width.cipher_algorithm();
        let encrypting = EncryptingKey::ecb(
            UnboundCipherKey::new(algorithm, key)
                .map_err(|_| CryptoError::InvalidAesKeyLength { actual: key.len() })?,
        )
        .map_err(|_| CryptoError::Internal)?;
        let decrypting = DecryptingKey::ecb(
            UnboundCipherKey::new(algorithm, key)
                .map_err(|_| CryptoError::InvalidAesKeyLength { actual: key.len() })?,
        )
        .map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            encrypting,
            decrypting,
        })
    }

    fn encrypt_block(
        &self,
        input: [u8; AES_BLOCK_BYTES],
    ) -> Result<[u8; AES_BLOCK_BYTES], CryptoError> {
        let mut block = input;
        self.encrypting
            .less_safe_encrypt(&mut block, EncryptionContext::None)
            .map_err(|_| CryptoError::Internal)?;
        Ok(block)
    }

    fn decrypt_block(
        &self,
        input: [u8; AES_BLOCK_BYTES],
    ) -> Result<[u8; AES_BLOCK_BYTES], CryptoError> {
        let mut block = input;
        let decrypted = self
            .decrypting
            .decrypt(&mut block, DecryptionContext::None)
            .map_err(|_| CryptoError::Internal)?;
        decrypted.try_into().map_err(|_| CryptoError::Internal)
    }
}

fn aes_gcm_encrypt_spec(
    cipher: &AesBlockCipher,
    parameters: AesGcmParameters<'_>,
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let h = gcm_hash_key(cipher)?;
    let j0 = gcm_j0(h, parameters.iv)?;
    let first_counter = inc32(j0);
    let ciphertext = gcm_gctr(cipher, first_counter, plaintext)?;
    let tag = gcm_full_tag(cipher, h, j0, parameters.additional_data, &ciphertext)?;
    let mut out = ciphertext;
    out.extend_from_slice(&tag[..parameters.tag_length.bytes()]);
    Ok(out)
}

fn aes_gcm_decrypt_spec(
    cipher: &AesBlockCipher,
    parameters: AesGcmParameters<'_>,
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let tag_bytes = parameters.tag_length.bytes();
    let ciphertext_len = ciphertext_and_tag.len() - tag_bytes;
    let (ciphertext, supplied_tag) = ciphertext_and_tag.split_at(ciphertext_len);
    let h = gcm_hash_key(cipher)?;
    let j0 = gcm_j0(h, parameters.iv)?;
    let expected_tag = gcm_full_tag(cipher, h, j0, parameters.additional_data, ciphertext)?;
    constant_time::verify_slices_are_equal(&expected_tag[..tag_bytes], supplied_tag)
        .map_err(|_| CryptoError::DecryptFailed)?;
    gcm_gctr(cipher, inc32(j0), ciphertext)
}

fn gcm_hash_key(cipher: &AesBlockCipher) -> Result<u128, CryptoError> {
    let h = cipher.encrypt_block([0_u8; AES_BLOCK_BYTES])?;
    Ok(u128::from_be_bytes(h))
}

fn gcm_j0(h: u128, iv: &[u8]) -> Result<[u8; AES_BLOCK_BYTES], CryptoError> {
    if iv.len() == AES_GCM_STANDARD_IV_BYTES {
        let mut j0 = [0_u8; AES_BLOCK_BYTES];
        j0[..AES_GCM_STANDARD_IV_BYTES].copy_from_slice(iv);
        j0[AES_BLOCK_BYTES - 1] = 1;
        return Ok(j0);
    }

    let mut state = ghash_update(0, h, iv);
    let iv_bits = bit_len(iv).ok_or(CryptoError::IvTooLong)?;
    let mut lengths = [0_u8; AES_BLOCK_BYTES];
    lengths[8..].copy_from_slice(&iv_bits.to_be_bytes());
    state = ghash_block(state, h, u128::from_be_bytes(lengths));
    Ok(state.to_be_bytes())
}

fn gcm_gctr(
    cipher: &AesBlockCipher,
    initial_counter: [u8; AES_BLOCK_BYTES],
    input: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut out = Vec::with_capacity(input.len());
    let mut counter = initial_counter;
    for chunk in input.chunks(AES_BLOCK_BYTES) {
        let stream = cipher.encrypt_block(counter)?;
        out.extend(
            chunk
                .iter()
                .zip(stream)
                .map(|(input_byte, stream_byte)| input_byte ^ stream_byte),
        );
        counter = inc32(counter);
    }
    Ok(out)
}

fn inc32(mut block: [u8; AES_BLOCK_BYTES]) -> [u8; AES_BLOCK_BYTES] {
    let counter = u32::from_be_bytes([block[12], block[13], block[14], block[15]]);
    let incremented = counter.wrapping_add(1).to_be_bytes();
    block[12..].copy_from_slice(&incremented);
    block
}

fn gcm_full_tag(
    cipher: &AesBlockCipher,
    h: u128,
    j0: [u8; AES_BLOCK_BYTES],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<[u8; AES_BLOCK_BYTES], CryptoError> {
    let s = ghash(h, aad, ciphertext).ok_or(CryptoError::AdditionalDataTooLong)?;
    let encrypted_j0 = cipher.encrypt_block(j0)?;
    let mut tag = [0_u8; AES_BLOCK_BYTES];
    for ((output, left), right) in tag.iter_mut().zip(s.to_be_bytes()).zip(encrypted_j0) {
        *output = left ^ right;
    }
    Ok(tag)
}

fn bit_len(data: &[u8]) -> Option<u64> {
    checked_len(data)?.checked_mul(8)
}

fn ghash(h: u128, aad: &[u8], ciphertext: &[u8]) -> Option<u128> {
    let mut state = ghash_update(0, h, aad);
    state = ghash_update(state, h, ciphertext);
    let aad_bits = bit_len(aad)?;
    let ciphertext_bits = bit_len(ciphertext)?;
    let mut lengths = [0_u8; AES_BLOCK_BYTES];
    lengths[..8].copy_from_slice(&aad_bits.to_be_bytes());
    lengths[8..].copy_from_slice(&ciphertext_bits.to_be_bytes());
    Some(ghash_block(state, h, u128::from_be_bytes(lengths)))
}

fn ghash_update(mut state: u128, h: u128, data: &[u8]) -> u128 {
    for chunk in data.chunks(AES_BLOCK_BYTES) {
        let mut block = [0_u8; AES_BLOCK_BYTES];
        block[..chunk.len()].copy_from_slice(chunk);
        state = ghash_block(state, h, u128::from_be_bytes(block));
    }
    state
}

fn ghash_block(state: u128, h: u128, block: u128) -> u128 {
    gf128_multiply(state ^ block, h)
}

/// Multiplies in the NIST SP 800-38D §6.3 field. This is the standard
/// shift-and-XOR multiplication written without data-dependent branches so
/// every input bit takes the same path.
fn gf128_multiply(x: u128, y: u128) -> u128 {
    const REDUCTION: u128 = 0xe100_0000_0000_0000_0000_0000_0000_0000;
    let mut z = 0_u128;
    let mut v = y;
    for shift in (0..128).rev() {
        let x_bit = (x >> shift) & 1;
        z ^= 0_u128.wrapping_sub(x_bit) & v;
        let low_bit = v & 1;
        v = (v >> 1) ^ (0_u128.wrapping_sub(low_bit) & REDUCTION);
    }
    z
}

struct HkdfOutputLen(usize);

impl hkdf::KeyType for HkdfOutputLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// Derives HKDF output keying material into `out`.
///
/// This performs HKDF-Extract followed by HKDF-Expand. An empty output slice is
/// valid and produces no bytes. `salt` and `info` may be empty; RFC 5869 §2.2
/// defines an absent salt as `HashLen` zero bytes, which is equivalent to HMAC
/// padding of an empty salt.
///
/// Spec: Web Cryptography API Level 2 §33.4.1 and RFC 5869 §2.
///
/// # Errors
/// Returns [`CryptoError::HkdfOutputTooLong`] when `out` is longer than
/// `255 * HashLen`, or [`CryptoError::Internal`] if `aws-lc-rs` rejects the
/// validated request.
pub fn hkdf_derive(
    hash: SecureHashAlgorithm,
    salt: &[u8],
    input_key_material: &[u8],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), CryptoError> {
    let maximum = 255_usize
        .checked_mul(hash.output_len())
        .ok_or(CryptoError::Internal)?;
    if out.len() > maximum {
        return Err(CryptoError::HkdfOutputTooLong {
            requested: out.len(),
            maximum,
        });
    }
    if out.is_empty() {
        return Ok(());
    }
    let salt = hkdf::Salt::new(hash.aws_hkdf(), salt);
    let prk = salt.extract(input_key_material);
    let info_parts = [info];
    let okm = prk
        .expand(&info_parts, HkdfOutputLen(out.len()))
        .map_err(|_| CryptoError::HkdfOutputTooLong {
            requested: out.len(),
            maximum,
        })?;
    okm.fill(out).map_err(|_| CryptoError::Internal)
}

/// Derives PBKDF2 output into `out`.
///
/// `iterations` is nonzero by type, matching `WebCrypto`'s rejection of zero in
/// Web Cryptography API Level 2 §34.4.1. An empty output slice is valid and
/// produces no bytes. The password and salt are byte strings and may be empty.
///
/// Spec: Web Cryptography API Level 2 §34.4.1 and RFC 8018 §5.2.
///
/// # Errors
/// Returns [`CryptoError::Pbkdf2OutputTooLong`] if the output violates the
/// PBKDF2 `(2^32 - 1) * HashLen` limit.
pub fn pbkdf2_derive(
    hash: SecureHashAlgorithm,
    iterations: NonZeroU32,
    salt: &[u8],
    password: &[u8],
    out: &mut [u8],
) -> Result<(), CryptoError> {
    validate_pbkdf2_output_len(hash, out.len())?;
    if out.is_empty() {
        return Ok(());
    }
    pbkdf2::derive(hash.aws_pbkdf2(), iterations, salt, password, out);
    Ok(())
}

/// Verifies a previously derived PBKDF2 value in constant time with respect to
/// its contents.
///
/// # Errors
/// Returns [`CryptoError::MacMismatch`] when verification fails, including an
/// empty or wrong-length expected value, or [`CryptoError::Pbkdf2OutputTooLong`]
/// for a length outside the PBKDF2 domain.
pub fn pbkdf2_verify(
    hash: SecureHashAlgorithm,
    iterations: NonZeroU32,
    salt: &[u8],
    password: &[u8],
    previously_derived: &[u8],
) -> Result<(), CryptoError> {
    validate_pbkdf2_output_len(hash, previously_derived.len())?;
    pbkdf2::verify(
        hash.aws_pbkdf2(),
        iterations,
        salt,
        password,
        previously_derived,
    )
    .map_err(|_| CryptoError::MacMismatch)
}

fn validate_pbkdf2_output_len(hash: SecureHashAlgorithm, len: usize) -> Result<(), CryptoError> {
    let requested = u128::from(u64::try_from(len).map_err(|_| CryptoError::Internal)?);
    let maximum = u128::from(u32::MAX)
        * u128::try_from(hash.output_len()).map_err(|_| CryptoError::Internal)?;
    if requested > maximum {
        return Err(CryptoError::Pbkdf2OutputTooLong { requested, maximum });
    }
    Ok(())
}

/// Ed25519 signing key.
///
/// Spec: Web Cryptography API Level 2 §25.3.1 and RFC 8032 §5.1.
pub struct Ed25519SigningKey {
    inner: signature::Ed25519KeyPair,
}

impl fmt::Debug for Ed25519SigningKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Ed25519SigningKey")
            .finish_non_exhaustive()
    }
}

impl Ed25519SigningKey {
    /// Generates a random Ed25519 key pair.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if secure key generation fails.
    pub fn generate() -> Result<Self, CryptoError> {
        signature::Ed25519KeyPair::generate()
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::Internal)
    }

    /// Imports a 32-byte Ed25519 seed as defined by RFC 8032 §5.1.5.
    ///
    /// Every 32-byte seed is a valid private key input; the public key is derived
    /// from it. This function does not treat a seed as an already-derived public
    /// key.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `aws-lc-rs` rejects the seed.
    pub fn from_seed(seed: &[u8; 32]) -> Result<Self, CryptoError> {
        signature::Ed25519KeyPair::from_seed_unchecked(seed)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    /// Returns the private seed defined by RFC 8032 §5.1.5.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] when the seed cannot be serialized.
    pub fn seed_bytes(&self) -> Result<[u8; 32], CryptoError> {
        let seed = self.inner.seed().map_err(|_| CryptoError::Internal)?;
        let bytes = AsBigEndian::<Curve25519SeedBin>::as_be_bytes(&seed)
            .map_err(|_| CryptoError::Internal)?;
        bytes.as_ref().try_into().map_err(|_| CryptoError::Internal)
    }

    /// Raw 32-byte public key.
    #[must_use]
    pub fn public_key_bytes(&self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        out.copy_from_slice(self.inner.public_key().as_ref());
        out
    }

    /// Signs `message` using deterministic Ed25519.
    ///
    /// Spec: Web Cryptography API Level 2 §25.3.1 and RFC 8032 §5.1.6.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the implementation cannot produce a
    /// signature. This is not an input-validation failure: every imported seed
    /// and arbitrary message bytes are valid Ed25519 inputs.
    pub fn sign(&self, message: &[u8]) -> Result<[u8; 64], CryptoError> {
        let signature = self
            .inner
            .try_sign(message)
            .map_err(|_| CryptoError::Internal)?;
        let mut out = [0_u8; 64];
        out.copy_from_slice(signature.as_ref());
        Ok(out)
    }
}

/// Verifies an Ed25519 signature.
///
/// This implements Web Cryptography API Level 2 §25.3.2: canonical public-key
/// decoding errors and invalid signatures are false; canonical small-order
/// encodings are rejected for both the public key `A` and the signature's `R`
/// point before invoking `aws-lc-rs`. RFC 8032 §5.1.7 verification itself is
/// performed by `aws-lc-rs` using the cofactorless equation.
///
/// `ed25519-compact` decodes the two public points. Private material
/// and signature operations stay in `aws-lc-rs`.
#[must_use]
pub fn ed25519_verify(public_key: &[u8; 32], message: &[u8], signature_bytes: &[u8; 64]) -> bool {
    if ed25519_compact::PublicKey::new(*public_key)
        .validate()
        .is_err()
    {
        return false;
    }
    let mut r_encoded = [0_u8; 32];
    r_encoded.copy_from_slice(&signature_bytes[..32]);
    if ed25519_compact::PublicKey::new(r_encoded)
        .validate()
        .is_err()
    {
        return false;
    }
    signature::UnparsedPublicKey::new(&signature::ED25519, public_key)
        .verify(message, signature_bytes)
        .is_ok()
}

/// Whether the bytes canonically encode an Edwards point.
///
/// Spec: RFC 8032 §5.1.3 and Web Cryptography Level 2 §25.3.2. A small-order
/// point still has a valid encoding, but verification must always reject it.
#[must_use]
pub fn ed25519_point_encoding(bytes: &[u8; 32]) -> bool {
    matches!(
        ed25519_compact::PublicKey::new(*bytes).validate(),
        Ok(()) | Err(ed25519_compact::Error::WeakPublicKey)
    )
}

/// X25519 private key for shared-secret derivation.
///
/// Spec: Web Cryptography API Level 2 §26.3.1 and RFC 7748 §5.
pub struct X25519PrivateKey {
    inner: agreement::PrivateKey,
}

impl fmt::Debug for X25519PrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("X25519PrivateKey")
            .finish_non_exhaustive()
    }
}

impl X25519PrivateKey {
    /// Generates a random X25519 private key.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if secure key generation fails.
    pub fn generate() -> Result<Self, CryptoError> {
        agreement::PrivateKey::generate(&agreement::X25519)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::Internal)
    }

    /// Imports a raw 32-byte X25519 private key seed.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `aws-lc-rs` rejects it.
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, CryptoError> {
        agreement::PrivateKey::from_private_key(&agreement::X25519, bytes)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    /// Returns the raw 32-byte seed.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the seed cannot be marshaled, or
    /// if the marshaled seed is not 32 bytes.
    pub fn to_bytes(&self) -> Result<[u8; 32], CryptoError> {
        let seed = AsBigEndian::<Curve25519SeedBin>::as_be_bytes(&self.inner)
            .map_err(|_| CryptoError::Internal)?;
        <[u8; 32]>::try_from(seed.as_ref()).map_err(|_| CryptoError::Internal)
    }

    /// Computes the raw 32-byte public key `X25519(k, 9)`.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if `aws-lc-rs` cannot marshal the key.
    pub fn public_key_bytes(&self) -> Result<[u8; 32], CryptoError> {
        let public = self
            .inner
            .compute_public_key()
            .map_err(|_| CryptoError::Internal)?;
        let mut out = [0_u8; 32];
        out.copy_from_slice(public.as_ref());
        Ok(out)
    }

    /// Derives the 32-byte X25519 shared secret.
    ///
    /// `aws-lc-rs` implements RFC 7748 §6.1's required all-zero shared-secret
    /// check. The error type does not expose whether a failure was caused by
    /// that check or an internal failure, but neither outcome returns key material.
    ///
    /// Spec: Web Cryptography API Level 2 §26.3.1 and RFC 7748 §5 and §6.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::KeyAgreementFailed`] for an invalid peer key, an
    /// all-zero shared secret, or an internal agreement failure.
    pub fn derive_shared_secret(
        &self,
        peer_public_key: &[u8; 32],
    ) -> Result<[u8; 32], CryptoError> {
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, peer_public_key);
        agreement::agree(
            &self.inner,
            peer,
            CryptoError::KeyAgreementFailed,
            |secret| {
                if secret.len() != 32 {
                    return Err(CryptoError::KeyAgreementFailed);
                }
                let mut out = [0_u8; 32];
                out.copy_from_slice(secret);
                Ok(out)
            },
        )
    }
}

/// Parameters for one AES-CTR operation.
///
/// `counter` is the 16-byte initial counter block. `length_bits` is the
/// `WebCrypto` `length` member: the number of rightmost bits that increment.
#[derive(Debug, Clone, Copy)]
pub struct AesCtrParameters<'a> {
    /// Initial 16-byte counter block.
    pub counter: &'a [u8],
    /// Number of low-order counter bits, from 1 through 128.
    pub length_bits: u32,
}

impl<'a> AesCtrParameters<'a> {
    /// Constructs AES-CTR parameters.
    #[must_use]
    pub const fn new(counter: &'a [u8], length_bits: u32) -> Self {
        Self {
            counter,
            length_bits,
        }
    }
}

fn aes_block_iv(bytes: &[u8]) -> Result<[u8; AES_BLOCK_BYTES], CryptoError> {
    <[u8; AES_BLOCK_BYTES]>::try_from(bytes).map_err(|_| CryptoError::InvalidAesBlockIvLength {
        actual: bytes.len(),
    })
}

/// Encrypts `plaintext` with AES-CBC and PKCS#7 padding.
///
/// An empty plaintext is valid and becomes one block of `0x10` bytes. The IV
/// must be exactly 16 bytes.
///
/// Spec: Web Cryptography API Level 2 §28.4.1, NIST SP 800-38A §6.2, and
/// RFC 5652 §6.3.
///
/// # Errors
/// Returns [`CryptoError::InvalidAesBlockIvLength`] when `iv` is not 16 bytes,
/// [`CryptoError::InvalidAesKeyLength`] when `key` is not an AES key, or
/// [`CryptoError::Internal`] when the implementation fails after those checks.
pub fn aes_cbc_encrypt(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let iv = aes_block_iv(iv)?;
    let width = aes_width(key)?;
    let encrypting = PaddedBlockEncryptingKey::cbc_pkcs7(
        UnboundCipherKey::new(width.cipher_algorithm(), key)
            .map_err(|_| CryptoError::InvalidAesKeyLength { actual: key.len() })?,
    )
    .map_err(|_| CryptoError::Internal)?;
    let mut buffer = plaintext.to_vec();
    encrypting
        .less_safe_encrypt(&mut buffer, EncryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| CryptoError::Internal)?;
    Ok(buffer)
}

/// Decrypts an AES-CBC ciphertext and removes PKCS#7 padding.
///
/// Spec: Web Cryptography API Level 2 §28.4.2, NIST SP 800-38A §6.2, and
/// RFC 5652 §6.3.
///
/// # Errors
/// Returns [`CryptoError::InvalidAesBlockIvLength`] when `iv` is not 16 bytes,
/// [`CryptoError::InvalidAesKeyLength`] when `key` is not an AES key, or
/// [`CryptoError::InvalidPkcs7Padding`] when `ciphertext` is empty, is not a
/// multiple of 16 bytes, or has invalid PKCS#7 padding.
pub fn aes_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let iv = aes_block_iv(iv)?;
    let width = aes_width(key)?;
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(AES_BLOCK_BYTES) {
        return Err(CryptoError::InvalidPkcs7Padding);
    }
    let decrypting = PaddedBlockDecryptingKey::cbc_pkcs7(
        UnboundCipherKey::new(width.cipher_algorithm(), key)
            .map_err(|_| CryptoError::InvalidAesKeyLength { actual: key.len() })?,
    )
    .map_err(|_| CryptoError::Internal)?;
    let mut buffer = ciphertext.to_vec();
    let plaintext = decrypting
        .decrypt(&mut buffer, DecryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| CryptoError::InvalidPkcs7Padding)?;
    Ok(plaintext.to_vec())
}

fn reject_repeated_aes_ctr(input_len: usize, length_bits: u32) -> Result<(), CryptoError> {
    if length_bits == 128 {
        return Ok(());
    }
    let blocks =
        u128::try_from(input_len.div_ceil(AES_BLOCK_BYTES)).map_err(|_| CryptoError::Internal)?;
    let distinct = 1_u128
        .checked_shl(length_bits)
        .ok_or(CryptoError::Internal)?;
    if blocks > distinct {
        return Err(CryptoError::AesCtrCounterRepeated);
    }
    Ok(())
}

fn increment_aes_ctr(
    counter: &mut [u8; AES_BLOCK_BYTES],
    length_bits: u32,
) -> Result<(), CryptoError> {
    let current = u128::from_be_bytes(*counter);
    let next = if length_bits == 128 {
        current.wrapping_add(1)
    } else {
        let distinct = 1_u128
            .checked_shl(length_bits)
            .ok_or(CryptoError::Internal)?;
        let mask = distinct.checked_sub(1).ok_or(CryptoError::Internal)?;
        let low = (current & mask).wrapping_add(1) & mask;
        (current & !mask) | low
    };
    *counter = next.to_be_bytes();
    Ok(())
}

fn aes_ctr_apply(
    key: &[u8],
    parameters: AesCtrParameters<'_>,
    input: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut counter = aes_block_iv(parameters.counter)?;
    if parameters.length_bits == 0 || parameters.length_bits > 128 {
        return Err(CryptoError::InvalidAesCtrLength {
            actual: parameters.length_bits,
        });
    }
    let width = aes_width(key)?;
    reject_repeated_aes_ctr(input.len(), parameters.length_bits)?;
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let cipher = AesBlockCipher::new(width, key)?;
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.chunks(AES_BLOCK_BYTES) {
        let stream = cipher.encrypt_block(counter)?;
        out.extend(
            chunk
                .iter()
                .zip(stream)
                .map(|(input_byte, stream_byte)| input_byte ^ stream_byte),
        );
        increment_aes_ctr(&mut counter, parameters.length_bits)?;
    }
    Ok(out)
}

/// Encrypts `plaintext` with AES-CTR.
///
/// The low `length_bits` of `parameters.counter` wrap modulo `2^length_bits`.
/// Encryption fails before producing output when that wrap would reuse a
/// counter block inside this call.
///
/// Spec: Web Cryptography API Level 2 §27.7.1 and NIST SP 800-38A §6.5 and
/// Appendix B.1.
///
/// # Errors
/// Returns [`CryptoError::InvalidAesBlockIvLength`],
/// [`CryptoError::InvalidAesCtrLength`], [`CryptoError::InvalidAesKeyLength`],
/// [`CryptoError::AesCtrCounterRepeated`], or [`CryptoError::Internal`].
pub fn aes_ctr_encrypt(
    key: &[u8],
    parameters: AesCtrParameters<'_>,
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    aes_ctr_apply(key, parameters, plaintext)
}

/// Decrypts `ciphertext` with AES-CTR.
///
/// CTR decryption is the same keystream operation as encryption, including
/// the counter-repetition check.
///
/// Spec: Web Cryptography API Level 2 §27.7.2 and NIST SP 800-38A §6.5 and
/// Appendix B.1.
///
/// # Errors
/// Returns the same errors as [`aes_ctr_encrypt`].
pub fn aes_ctr_decrypt(
    key: &[u8],
    parameters: AesCtrParameters<'_>,
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    aes_ctr_apply(key, parameters, ciphertext)
}

const AES_KW_IV: [u8; 8] = [0xA6; 8];
const AES_KW_ROUNDS: u64 = 6;
const AES_SEMI_BLOCK_BYTES: usize = 8;

fn aes_kw_semiblocks(len: usize, minimum_bytes: usize) -> Result<u64, CryptoError> {
    if len < minimum_bytes || !len.is_multiple_of(AES_SEMI_BLOCK_BYTES) {
        return Err(CryptoError::InvalidAesKwDataLength { actual: len });
    }
    u64::try_from(len / AES_SEMI_BLOCK_BYTES)
        .map_err(|_| CryptoError::InvalidAesKwDataLength { actual: len })
}

fn semiblock_start(index: u64) -> Result<usize, CryptoError> {
    let bytes = index
        .checked_mul(u64::try_from(AES_SEMI_BLOCK_BYTES).map_err(|_| CryptoError::Internal)?)
        .ok_or(CryptoError::Internal)?;
    usize::try_from(bytes).map_err(|_| CryptoError::Internal)
}

fn kw_load(data: &[u8], index: u64) -> Result<[u8; AES_SEMI_BLOCK_BYTES], CryptoError> {
    let start = semiblock_start(index)?;
    let end = start
        .checked_add(AES_SEMI_BLOCK_BYTES)
        .ok_or(CryptoError::Internal)?;
    data.get(start..end)
        .ok_or(CryptoError::Internal)?
        .try_into()
        .map_err(|_| CryptoError::Internal)
}

fn kw_store(
    data: &mut [u8],
    index: u64,
    bytes: [u8; AES_SEMI_BLOCK_BYTES],
) -> Result<(), CryptoError> {
    let start = semiblock_start(index)?;
    let end = start
        .checked_add(AES_SEMI_BLOCK_BYTES)
        .ok_or(CryptoError::Internal)?;
    data.get_mut(start..end)
        .ok_or(CryptoError::Internal)?
        .copy_from_slice(&bytes);
    Ok(())
}

fn aes_kw_t(blocks: u64, round: u64, index: u64) -> Result<u64, CryptoError> {
    blocks
        .checked_mul(round)
        .and_then(|value| value.checked_add(index))
        .ok_or(CryptoError::Internal)
}

fn xor_be_u64(bytes: &mut [u8; AES_SEMI_BLOCK_BYTES], value: u64) {
    *bytes = (u64::from_be_bytes(*bytes) ^ value).to_be_bytes();
}

fn kw_half(
    block: [u8; AES_BLOCK_BYTES],
    high: bool,
) -> Result<[u8; AES_SEMI_BLOCK_BYTES], CryptoError> {
    let slice = if high { &block[..8] } else { &block[8..] };
    slice.try_into().map_err(|_| CryptoError::Internal)
}

/// Wraps `plaintext` with AES-KW and the RFC 3394 default IV.
///
/// `plaintext` is the key data, not an arbitrary message. It must be a
/// multiple of 8 bytes and at least 16 bytes.
///
/// Spec: Web Cryptography API Level 2 §30.3.1 and RFC 3394 §2.2.1.
///
/// # Errors
/// Returns [`CryptoError::InvalidAesKwDataLength`] when `plaintext` is the
/// wrong length, [`CryptoError::InvalidAesKeyLength`] when `key` is not an
/// AES KEK, or [`CryptoError::Internal`] after those checks succeed.
pub fn aes_kw_wrap(key: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let blocks = aes_kw_semiblocks(plaintext.len(), AES_BLOCK_BYTES)?;
    let cipher = AesBlockCipher::new(aes_width(key)?, key)?;
    let mut register = AES_KW_IV;
    let mut wrapped = plaintext.to_vec();
    for round in 0..AES_KW_ROUNDS {
        for index in 1..=blocks {
            let mut block = [0_u8; AES_BLOCK_BYTES];
            block[..AES_SEMI_BLOCK_BYTES].copy_from_slice(&register);
            block[AES_SEMI_BLOCK_BYTES..].copy_from_slice(&kw_load(&wrapped, index - 1)?);
            let encrypted = cipher.encrypt_block(block)?;
            register = kw_half(encrypted, true)?;
            xor_be_u64(&mut register, aes_kw_t(blocks, round, index)?);
            kw_store(&mut wrapped, index - 1, kw_half(encrypted, false)?)?;
        }
    }
    let capacity = AES_SEMI_BLOCK_BYTES
        .checked_add(wrapped.len())
        .ok_or(CryptoError::Internal)?;
    let mut out = Vec::new();
    out.try_reserve(capacity)
        .map_err(|_| CryptoError::Internal)?;
    out.extend_from_slice(&register);
    out.extend_from_slice(&wrapped);
    Ok(out)
}

/// Unwraps an AES-KW ciphertext with the RFC 3394 default IV.
///
/// The integrity check compares the recovered IV in constant time. A mismatch
/// discards the candidate plaintext.
///
/// Spec: Web Cryptography API Level 2 §30.3.2 and RFC 3394 §2.2.2.
///
/// # Errors
/// Returns [`CryptoError::InvalidAesKwDataLength`] when `ciphertext` is not a
/// multiple of 8 bytes or is shorter than 24 bytes,
/// [`CryptoError::InvalidAesKeyLength`] when `key` is not an AES KEK,
/// [`CryptoError::AesKwIntegrityFailed`] when the default IV does not match,
/// or [`CryptoError::Internal`] after the inputs have been validated.
pub fn aes_kw_unwrap(key: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let blocks = aes_kw_semiblocks(ciphertext.len(), AES_BLOCK_BYTES + AES_SEMI_BLOCK_BYTES)?;
    let data_blocks = blocks.checked_sub(1).ok_or(CryptoError::Internal)?;
    let cipher = AesBlockCipher::new(aes_width(key)?, key)?;
    let (prefix, rest) = ciphertext
        .split_at_checked(AES_SEMI_BLOCK_BYTES)
        .ok_or(CryptoError::Internal)?;
    let mut register =
        <[u8; AES_SEMI_BLOCK_BYTES]>::try_from(prefix).map_err(|_| CryptoError::Internal)?;
    let mut wrapped = rest.to_vec();
    for round in (0..AES_KW_ROUNDS).rev() {
        for index in (1..=data_blocks).rev() {
            let mut prefixed = register;
            xor_be_u64(&mut prefixed, aes_kw_t(data_blocks, round, index)?);
            let mut block = [0_u8; AES_BLOCK_BYTES];
            block[..AES_SEMI_BLOCK_BYTES].copy_from_slice(&prefixed);
            block[AES_SEMI_BLOCK_BYTES..].copy_from_slice(&kw_load(&wrapped, index - 1)?);
            let decrypted = cipher.decrypt_block(block)?;
            register = kw_half(decrypted, true)?;
            kw_store(&mut wrapped, index - 1, kw_half(decrypted, false)?)?;
        }
    }
    constant_time::verify_slices_are_equal(&register, &AES_KW_IV)
        .map_err(|_| CryptoError::AesKwIntegrityFailed)?;
    Ok(wrapped)
}

/// ECDSA P-256 signing key.
///
/// The private scalar is a 32-byte big-endian integer. The public key is the
/// SEC 1 uncompressed point `04 || x || y`. The two components must describe
/// the same key.
pub struct EcdsaP256SigningKey {
    inner: signature::EcdsaKeyPair,
}

impl fmt::Debug for EcdsaP256SigningKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EcdsaP256SigningKey")
            .finish_non_exhaustive()
    }
}

impl EcdsaP256SigningKey {
    /// Imports a P-256 scalar and its uncompressed public key.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] when either component is
    /// the wrong length, the point is not on the curve, or the public key
    /// does not match the scalar.
    pub fn from_scalar_and_public(scalar: &[u8], public_key: &[u8]) -> Result<Self, CryptoError> {
        signature::EcdsaKeyPair::from_private_key_and_public_key(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            scalar,
            public_key,
        )
        .map(|inner| Self { inner })
        .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    /// Imports an unencrypted PKCS#8 v1 P-256 private key.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] when `pkcs8` is not an
    /// acceptable P-256 private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, CryptoError> {
        key_info::check_p256_private(pkcs8).map_err(|_| CryptoError::InvalidPrivateKey)?;
        signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    /// Generates a random P-256 signing key.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if secure key generation fails.
    pub fn generate() -> Result<Self, CryptoError> {
        signature::EcdsaKeyPair::generate(&signature::ECDSA_P256_SHA256_FIXED_SIGNING)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::Internal)
    }

    /// Returns the SEC 1 uncompressed public point `04 || x || y`.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] when the public key is not 65 bytes.
    pub fn public_key_bytes(&self) -> Result<[u8; 65], CryptoError> {
        <[u8; 65]>::try_from(self.inner.public_key().as_ref()).map_err(|_| CryptoError::Internal)
    }

    /// Fixed-width big-endian P-256 private scalar for RFC 7518 §6.2.2.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the scalar cannot be serialized.
    pub fn private_scalar_bytes(&self) -> Result<[u8; 32], CryptoError> {
        let scalar = AsBigEndian::<EcPrivateKeyBin>::as_be_bytes(&self.inner.private_key())
            .map_err(|_| CryptoError::Internal)?;
        scalar
            .as_ref()
            .try_into()
            .map_err(|_| CryptoError::Internal)
    }

    /// Serializes this key as PKCS#8 v1 DER.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the key cannot be marshaled.
    pub fn to_pkcs8(&self) -> Result<Vec<u8>, CryptoError> {
        let document = self.inner.to_pkcs8v1().map_err(|_| CryptoError::Internal)?;
        Ok(document.as_ref().to_vec())
    }

    /// Signs `message` with ECDSA P-256 and SHA-256.
    ///
    /// The result is the 64-byte IEEE P1363 encoding `r || s`. `aws-lc-rs`
    /// hashes `message` with SHA-256 and draws a fresh nonce; the signature
    /// is not the RFC 6979 deterministic signature.
    ///
    /// Spec: Web Cryptography API Level 2 §23.7.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] when signing fails after the key was
    /// imported, or when the implementation does not return 64 bytes.
    pub fn sign(&self, message: &[u8]) -> Result<[u8; 64], CryptoError> {
        let signature = self
            .inner
            .sign(&SystemRandom::new(), message)
            .map_err(|_| CryptoError::Internal)?;
        signature
            .as_ref()
            .try_into()
            .map_err(|_| CryptoError::Internal)
    }
}

/// Verifies an ECDSA P-256 SHA-256 signature in raw `r || s` form.
///
/// A malformed public key, a signature that is not 64 bytes, and a signature
/// that does not verify all return `false`.
///
/// Spec: Web Cryptography API Level 2 §23.7.2.
#[must_use]
pub fn ecdsa_p256_sha256_verify(public_key: &[u8], message: &[u8], signature_bytes: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, public_key)
        .verify(message, signature_bytes)
        .is_ok()
}

/// Returns the 65-byte uncompressed P-256 point from raw bytes or from SPKI.
///
/// A raw key is `04 || x || y`. An SPKI key is the X.509 encoding of that
/// point on `prime256v1`. Both forms are checked with `aws-lc-rs`.
///
/// # Errors
/// Returns [`CryptoError::InvalidPublicKey`] when the bytes are not a P-256
/// point on the curve.
pub fn ecdsa_p256_public_point(bytes: &[u8]) -> Result<[u8; 65], CryptoError> {
    let point = if bytes.len() == 65 {
        let mut out = [0_u8; 65];
        out.copy_from_slice(bytes);
        out
    } else {
        ecdsa_spki_point(bytes)?
    };
    validate_p256_public(&point)?;
    if bytes.len() != 65 {
        validate_p256_public(bytes)?;
    }
    Ok(point)
}

/// Serializes a P-256 point as X.509 `SubjectPublicKeyInfo`.
///
/// # Errors
/// Returns [`CryptoError::InvalidPublicKey`] when `point` is not on the curve,
/// or [`CryptoError::Internal`] if the accepted point cannot be marshaled.
pub fn ecdsa_p256_public_spki(point: &[u8; 65]) -> Result<Vec<u8>, CryptoError> {
    validate_p256_public(point)?;
    let parsed = ParsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
        .map_err(|_| CryptoError::InvalidPublicKey)?;
    let der = AsDer::<PublicKeyX509Der>::as_der(&parsed).map_err(|_| CryptoError::Internal)?;
    Ok(der.as_ref().to_vec())
}

fn validate_p256_public(bytes: &[u8]) -> Result<(), CryptoError> {
    ParsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, bytes)
        .map(|_| ())
        .map_err(|_| CryptoError::InvalidPublicKey)
}

fn rsa_spki_exponent(spki: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut outer = Der::new(spki);
    let body = outer.tlv(0x30)?;
    if !outer.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let mut body = Der::new(body);
    let _algorithm = body.tlv(0x30)?;
    let bits = body.tlv(0x03)?;
    if !body.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let Some((&0, pkcs1)) = bits.split_first() else {
        return Err(CryptoError::InvalidPublicKey);
    };
    let mut pkcs1 = Der::new(pkcs1);
    let inner = pkcs1.tlv(0x30)?;
    if !pkcs1.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let mut inner = Der::new(inner);
    let _modulus = inner.tlv(0x02)?;
    let exponent = inner.tlv(0x02)?;
    if !inner.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    unsigned_integer(exponent)
}

fn unsigned_integer(bytes: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let start = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    if start == bytes.len() {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(bytes[start..].to_vec())
}

struct Der<'a> {
    rest: &'a [u8],
}

impl<'a> Der<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { rest: input }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], CryptoError> {
        if self.rest.len() < len {
            return Err(CryptoError::InvalidPublicKey);
        }
        let (head, tail) = self.rest.split_at(len);
        self.rest = tail;
        Ok(head)
    }

    fn length(&mut self) -> Result<usize, CryptoError> {
        let header = self.take(1)?;
        let first = header
            .first()
            .copied()
            .ok_or(CryptoError::InvalidPublicKey)?;
        if first < 0x80 {
            return Ok(usize::from(first));
        }
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 {
            return Err(CryptoError::InvalidPublicKey);
        }
        let bytes = self.take(count)?;
        if bytes.first() == Some(&0) {
            return Err(CryptoError::InvalidPublicKey);
        }
        let mut value = 0_usize;
        for byte in bytes {
            value = value
                .checked_shl(8)
                .ok_or(CryptoError::Internal)?
                .checked_add(usize::from(*byte))
                .ok_or(CryptoError::Internal)?;
        }
        if value < 0x80 {
            return Err(CryptoError::InvalidPublicKey);
        }
        Ok(value)
    }

    fn tlv(&mut self, tag: u8) -> Result<&'a [u8], CryptoError> {
        let actual = self.take(1)?;
        if actual.first() != Some(&tag) {
            return Err(CryptoError::InvalidPublicKey);
        }
        let len = self.length()?;
        self.take(len)
    }

    fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }
}

fn ecdsa_spki_point(spki: &[u8]) -> Result<[u8; 65], CryptoError> {
    let mut body = key_info::sequence(spki)?;
    if body.tlv(0x30)? != key_info::P256_ALGORITHM {
        return Err(CryptoError::InvalidPublicKey);
    }
    let bits = body.tlv(0x03)?;
    if !body.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let Some((&0, point)) = bits.split_first() else {
        return Err(CryptoError::InvalidPublicKey);
    };
    if point.len() != 65 || point.first() != Some(&0x04) {
        return Err(CryptoError::InvalidPublicKey);
    }
    let mut out = [0_u8; 65];
    out.copy_from_slice(point);
    Ok(out)
}

const RSA_OAEP_SHA256_OVERHEAD: usize = (32 * 2) + 2;

/// RSA-OAEP SHA-256 private key, parsed from PKCS#8 v1 DER.
pub struct RsaOaepSha256PrivateKey {
    inner: PrivateDecryptingKey,
}

impl fmt::Debug for RsaOaepSha256PrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RsaOaepSha256PrivateKey")
            .finish_non_exhaustive()
    }
}

impl RsaOaepSha256PrivateKey {
    /// Imports an unencrypted PKCS#8 v1 RSA private key.
    ///
    /// `aws-lc-rs` accepts moduli from 2048 through 8192 bits.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] when `pkcs8` is not an
    /// acceptable RSA private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, CryptoError> {
        PrivateDecryptingKey::from_pkcs8(pkcs8)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    /// Returns the public key that matches this private key.
    #[must_use]
    pub fn public_key(&self) -> RsaOaepSha256PublicKey {
        RsaOaepSha256PublicKey {
            inner: self.inner.public_key(),
        }
    }

    /// Decrypts an RSA-OAEP SHA-256 ciphertext.
    ///
    /// `label` may be empty. That is the same input as an absent `WebCrypto`
    /// label. Padding failures, a wrong label, and a ciphertext of the wrong
    /// length all return [`CryptoError::RsaOaepDecryptFailed`].
    ///
    /// Spec: Web Cryptography API Level 2 §22.4.2 and RFC 8017 §7.1.2.
    ///
    /// # Errors
    /// Returns [`CryptoError::RsaOaepDecryptFailed`] for every decrypt
    /// failure, or [`CryptoError::Internal`] if the already-imported key
    /// cannot be prepared.
    pub fn decrypt(&self, ciphertext: &[u8], label: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let decrypting =
            OaepPrivateDecryptingKey::new(self.inner.clone()).map_err(|_| CryptoError::Internal)?;
        let mut buffer = vec![0_u8; decrypting.min_output_size()];
        let plaintext = decrypting
            .decrypt(
                &OAEP_SHA256_MGF1SHA256,
                ciphertext,
                &mut buffer,
                Some(label),
            )
            .map_err(|_| CryptoError::RsaOaepDecryptFailed)?;
        Ok(plaintext.to_vec())
    }
}

/// RSA-OAEP SHA-256 public key.
pub struct RsaOaepSha256PublicKey {
    inner: PublicEncryptingKey,
}

impl fmt::Debug for RsaOaepSha256PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RsaOaepSha256PublicKey")
            .finish_non_exhaustive()
    }
}

impl RsaOaepSha256PublicKey {
    /// Imports an X.509 `SubjectPublicKeyInfo` DER encoding of an RSA public key.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPublicKey`] when `spki` is not an
    /// acceptable RSA public key.
    pub fn from_spki(spki: &[u8]) -> Result<Self, CryptoError> {
        PublicEncryptingKey::from_der(spki)
            .map(|inner| Self { inner })
            .map_err(|_| CryptoError::InvalidPublicKey)
    }

    /// Maximum plaintext length for RSA-OAEP with SHA-256, in bytes.
    #[must_use]
    pub fn max_plaintext_len(&self) -> usize {
        self.inner
            .key_size_bytes()
            .saturating_sub(RSA_OAEP_SHA256_OVERHEAD)
    }

    /// Serializes this key as X.509 `SubjectPublicKeyInfo` DER.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the key cannot be marshaled.
    pub fn to_spki(&self) -> Result<Vec<u8>, CryptoError> {
        let der =
            AsDer::<PublicKeyX509Der>::as_der(&self.inner).map_err(|_| CryptoError::Internal)?;
        Ok(der.as_ref().to_vec())
    }

    /// Modulus length in bits.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the bit length does not fit in `u32`.
    pub fn modulus_bits(&self) -> Result<u32, CryptoError> {
        u32::try_from(self.inner.key_size_bits()).map_err(|_| CryptoError::Internal)
    }

    /// Public exponent as a big-endian integer without leading zeros.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if this key's SPKI cannot be read.
    pub fn public_exponent(&self) -> Result<Vec<u8>, CryptoError> {
        let spki = self.to_spki()?;
        rsa_spki_exponent(&spki).map_err(|_| CryptoError::Internal)
    }

    /// Encrypts `plaintext` with RSA-OAEP SHA-256.
    ///
    /// The ciphertext is not deterministic: the OAEP seed comes from the
    /// implementation RNG. `label` may be empty.
    ///
    /// Spec: Web Cryptography API Level 2 §22.4.1 and RFC 8017 §7.1.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::RsaMessageTooLong`] when `plaintext` exceeds
    /// [`Self::max_plaintext_len`], or [`CryptoError::Internal`] if encryption
    /// fails after that check.
    pub fn encrypt(&self, plaintext: &[u8], label: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let maximum = self.max_plaintext_len();
        if plaintext.len() > maximum {
            return Err(CryptoError::RsaMessageTooLong {
                actual: plaintext.len(),
                maximum,
            });
        }
        let encrypting =
            OaepPublicEncryptingKey::new(self.inner.clone()).map_err(|_| CryptoError::Internal)?;
        let mut buffer = vec![0_u8; encrypting.ciphertext_size()];
        let ciphertext = encrypting
            .encrypt(&OAEP_SHA256_MGF1SHA256, plaintext, &mut buffer, Some(label))
            .map_err(|_| CryptoError::Internal)?;
        Ok(ciphertext.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(input: &str) -> Result<Vec<u8>, CryptoError> {
        if !input.len().is_multiple_of(2) {
            return Err(CryptoError::Internal);
        }
        let mut out = Vec::with_capacity(input.len() / 2);
        let bytes = input.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let hi = hex_nibble(bytes[index])?;
            let lo = hex_nibble(bytes[index + 1])?;
            out.push((hi << 4) | lo);
            index += 2;
        }
        Ok(out)
    }

    fn hex_nibble(byte: u8) -> Result<u8, CryptoError> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(CryptoError::Internal),
        }
    }

    fn fixed32(input: &str) -> Result<[u8; 32], CryptoError> {
        let bytes = hex(input)?;
        <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| CryptoError::Internal)
    }

    fn fixed64(input: &str) -> Result<[u8; 64], CryptoError> {
        let bytes = hex(input)?;
        <[u8; 64]>::try_from(bytes.as_slice()).map_err(|_| CryptoError::Internal)
    }

    struct Vector {
        key: &'static str,
        ciphertext: &'static str,
        tag: &'static str,
    }

    fn aes_params<'a>(
        iv: &'a [u8],
        aad: &'a [u8],
        tag_length: AesGcmTagLength,
    ) -> AesGcmParameters<'a> {
        AesGcmParameters::new(iv, aad, tag_length)
    }

    #[test]
    fn digests_match_fips_known_answers() -> Result<(), CryptoError> {
        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(
            sha1_legacy(b"abc").as_slice(),
            hex("a9993e364706816aba3e25717850c26c9cd0d89d")?
        );
        assert_eq!(
            sha256(b"abc").as_slice(),
            hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")?
        );
        assert_eq!(
            sha384(b"abc").as_slice(),
            hex(
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
            )?
        );
        assert_eq!(
            sha512(b"abc").as_slice(),
            hex(
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
            )?
        );
        assert_eq!(
            sha1_legacy(long).as_slice(),
            hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1")?
        );
        assert_eq!(
            sha256(long).as_slice(),
            hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")?
        );
        assert_eq!(
            sha384(long).as_slice(),
            hex(
                "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b"
            )?
        );
        assert_eq!(
            sha512(long).as_slice(),
            hex(
                "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c33596fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445"
            )?
        );
        assert_eq!(sha1_legacy(b"").len(), 20);
        assert_eq!(sha256(b"").len(), 32);
        assert_eq!(sha384(b"").len(), 48);
        assert_eq!(sha512(b"").len(), 64);
        let dynamic = digest_bytes(DigestAlgorithm::Sha256, b"abc");
        assert_eq!(dynamic.algorithm(), DigestAlgorithm::Sha256);
        assert_eq!(dynamic.as_bytes(), sha256(b"abc"));
        Ok(())
    }

    #[test]
    fn hmac_matches_rfc4231_case_1_for_sha2() -> Result<(), CryptoError> {
        let key = [0x0b_u8; 20];
        let data = b"Hi There";
        let cases = [
            (
                SecureHashAlgorithm::Sha256,
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                SecureHashAlgorithm::Sha384,
                "afd03944d84895626b0825f4ab46907f15f9dadbe4101ec682aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6",
            ),
            (
                SecureHashAlgorithm::Sha512,
                "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
            ),
        ];
        for (algorithm, expected) in cases {
            let tag = hmac_sign(algorithm, &key, data);
            assert_eq!(tag.as_bytes(), hex(expected)?);
            assert_eq!(tag.algorithm(), algorithm);
            hmac_verify(algorithm, &key, data, tag.as_bytes())?;
            let mut wrong = tag.as_bytes().to_vec();
            let first = wrong.first_mut().ok_or(CryptoError::Internal)?;
            *first ^= 1;
            assert!(matches!(
                hmac_verify(algorithm, &key, data, &wrong),
                Err(CryptoError::MacMismatch)
            ));
            assert!(matches!(
                hmac_verify(
                    algorithm,
                    &key,
                    data,
                    &tag.as_bytes()[..tag.as_bytes().len() - 1]
                ),
                Err(CryptoError::MacMismatch)
            ));
        }
        Ok(())
    }

    #[test]
    fn hmac_key_reuse_and_long_key_compression() -> Result<(), CryptoError> {
        let key = [0xaa_u8; 131];
        let data = b"Test Using Larger Than Block-Size Key - Hash Key First";
        let signing_key = HmacKey::new(SecureHashAlgorithm::Sha256, &key);
        let first = signing_key.sign(data);
        let second = signing_key.sign(data);
        assert_eq!(first, second);
        signing_key.verify(data, first.as_bytes())?;
        assert!(matches!(
            signing_key.verify(b"wrong", first.as_bytes()),
            Err(CryptoError::MacMismatch)
        ));
        Ok(())
    }

    #[test]
    fn aes_gcm_matches_nist_and_openssl_vectors() -> Result<(), CryptoError> {
        let zero_key = [0_u8; 16];
        let zero_iv = [0_u8; 12];
        let plaintext = [0_u8; 16];
        let params = aes_params(&zero_iv, b"", AesGcmTagLength::Bits128);
        let expected = hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf")?;
        let sealed = aes_gcm_encrypt(&zero_key, params, &plaintext)?;
        assert_eq!(sealed, expected);
        assert_eq!(aes_gcm_decrypt(&zero_key, params, &sealed)?, plaintext);

        let iv = hex("0c17222d38434e59646f7a85")?;
        let aad = hex("03101d2a3744515e6b7885929facb9c6d3e0ed")?;
        let plaintext =
            hex("05162738495a6b7c8d9eafc0d1e2f30415263748596a7b8c9daebfd0e1f20314253647")?;
        let vectors = [
            Vector {
                key: "10171e252c333a41484f565d646b7279",
                ciphertext: "3c77cd92140440359e5cf3c870ffc363a8bf36265e89dccdc0e16d43eece86ad36dcaf",
                tag: "d309df5e95c8f1e5a199b0994b09ce40",
            },
            Vector {
                key: "181f262d343b424950575e656c737a81888f969da4abb2b9",
                ciphertext: "545a8708d8fc81886bf11044e68c48fcf0cc477090eea379a7944369d6755dcd7fa1f0",
                tag: "4e1da83725dcfc34b819629dda53d9f1",
            },
            Vector {
                key: "20272e353c434a51585f666d747b828990979ea5acb3bac1c8cfd6dde4ebf2f9",
                ciphertext: "9cb9fda6f1f43d99575a63e18c28e9144271e0900298052b5e58e3e096996edef84b7b",
                tag: "cc369eba30224bf1865c18db72b74304",
            },
        ];
        for vector in vectors {
            let key = hex(vector.key)?;
            let mut expected = hex(vector.ciphertext)?;
            expected.extend_from_slice(&hex(vector.tag)?);
            let params = aes_params(&iv, &aad, AesGcmTagLength::Bits128);
            let encrypted = aes_gcm_encrypt(&key, params, &plaintext)?;
            assert_eq!(encrypted, expected);
            assert_eq!(aes_gcm_decrypt(&key, params, &encrypted)?, plaintext);
        }
        Ok(())
    }

    #[test]
    fn aes_gcm_supports_every_webcrypto_tag_length() -> Result<(), CryptoError> {
        let key = hex("10171e252c333a41484f565d646b7279")?;
        let iv = hex("0c17222d38434e59646f7a85")?;
        let aad = hex("03101d2a3744515e6b7885929facb9c6d3e0ed")?;
        let plaintext =
            hex("05162738495a6b7c8d9eafc0d1e2f30415263748596a7b8c9daebfd0e1f20314253647")?;
        let ciphertext =
            hex("3c77cd92140440359e5cf3c870ffc363a8bf36265e89dccdc0e16d43eece86ad36dcaf")?;
        let full_tag = hex("d309df5e95c8f1e5a199b0994b09ce40")?;
        for tag_length in [
            AesGcmTagLength::Bits32,
            AesGcmTagLength::Bits64,
            AesGcmTagLength::Bits96,
            AesGcmTagLength::Bits104,
            AesGcmTagLength::Bits112,
            AesGcmTagLength::Bits120,
            AesGcmTagLength::Bits128,
        ] {
            let tag_bytes = tag_length.bytes();
            let mut expected = ciphertext.clone();
            expected.extend_from_slice(&full_tag[..tag_bytes]);
            let params = aes_params(&iv, &aad, tag_length);
            let encrypted = aes_gcm_encrypt(&key, params, &plaintext)?;
            assert_eq!(encrypted.len(), plaintext.len() + tag_bytes);
            assert_eq!(encrypted, expected);
            assert_eq!(aes_gcm_decrypt(&key, params, &encrypted)?, plaintext);

            let mut tampered = encrypted;
            let tag_index = tampered.len() - 1;
            let byte = tampered.get_mut(tag_index).ok_or(CryptoError::Internal)?;
            *byte ^= 1;
            assert!(matches!(
                aes_gcm_decrypt(&key, params, &tampered),
                Err(CryptoError::DecryptFailed)
            ));
        }
        assert!(matches!(
            AesGcmTagLength::try_from(24),
            Err(CryptoError::InvalidTagLengthBits { actual: 24 })
        ));
        assert!(matches!(
            AesGcmTagLength::try_from(129),
            Err(CryptoError::InvalidTagLengthBits { actual: 129 })
        ));
        assert_eq!(AesGcmTagLength::try_from(104)?, AesGcmTagLength::Bits104);
        Ok(())
    }

    #[test]
    fn aes_gcm_supports_non96_bit_ivs_and_rejects_bad_inputs() -> Result<(), CryptoError> {
        let key = hex("20272e353c434a51585f666d747b828990979ea5acb3bac1c8cfd6dde4ebf2f9")?;
        let iv32 = hex("202b36414c57626d78838e99a4afbac5d0dbe6f1fc07121d28333e49545f6a75")?;
        let aad = hex("03101d2a3744515e6b7885929facb9c6d3e0ed")?;
        let plaintext =
            hex("05162738495a6b7c8d9eafc0d1e2f30415263748596a7b8c9daebfd0e1f20314253647")?;
        let mut expected =
            hex("14341d56f45de2d0b2e0f564b339defa7f687fb79c2d0d28ddfd3b1ba0517986ca5e9a")?;
        expected.extend_from_slice(&hex("cbebbe32160b021b6811a5f1bc66aa44")?);
        let params = aes_params(&iv32, &aad, AesGcmTagLength::Bits128);
        let encrypted = aes_gcm_encrypt(&key, params, &plaintext)?;
        assert_eq!(encrypted, expected);
        assert_eq!(aes_gcm_decrypt(&key, params, &encrypted)?, plaintext);

        let key128 = hex("10171e252c333a41484f565d646b7279")?;
        let iv8 = hex("08131e29343f4a55")?;
        let short_plaintext = hex("05162738495a6b7c8d9eafc0d1e2f30415")?;
        let mut short_expected = hex("c46399116ebb5c487da96d26312bec6fa9")?;
        short_expected.extend_from_slice(&hex("74a9d153befcdd683de297089d6aea9b")?);
        let no_aad = aes_params(&iv8, b"", AesGcmTagLength::Bits128);
        assert_eq!(
            aes_gcm_encrypt(&key128, no_aad, &short_plaintext)?,
            short_expected
        );
        assert_eq!(
            aes_gcm_decrypt(&key128, no_aad, &short_expected)?,
            short_plaintext
        );

        assert!(matches!(
            aes_gcm_encrypt(&key128[..15], no_aad, &short_plaintext),
            Err(CryptoError::InvalidAesKeyLength { actual: 15 })
        ));
        let empty_iv = aes_params(b"", b"", AesGcmTagLength::Bits128);
        assert!(matches!(
            aes_gcm_encrypt(&key128, empty_iv, &short_plaintext),
            Err(CryptoError::InvalidIvLength { actual: 0 })
        ));
        assert!(matches!(
            aes_gcm_decrypt(&key128, no_aad, &[0_u8; 3]),
            Err(CryptoError::CiphertextTooShort {
                actual: 3,
                tag_bytes: 16
            })
        ));
        Ok(())
    }

    #[test]
    fn hkdf_matches_rfc5869_and_cross_checked_sha2_vectors() -> Result<(), CryptoError> {
        let salt = hex("000102030405060708090a0b0c")?;
        let info = hex("f0f1f2f3f4f5f6f7f8f9")?;
        let ikm = [0x0b_u8; 22];
        let mut out = [0_u8; 42];
        hkdf_derive(SecureHashAlgorithm::Sha256, &salt, &ikm, &info, &mut out)?;
        assert_eq!(
            out.as_slice(),
            hex(
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
            )?
        );

        let ikm = b"key material";
        let info = b"context";
        let mut out384 = [0_u8; 48];
        hkdf_derive(SecureHashAlgorithm::Sha384, &salt, ikm, info, &mut out384)?;
        assert_eq!(
            out384.as_slice(),
            hex(
                "41486a149f48910f5a8092e6eb81bb1a21b92c364115a658594fb5c1b14f6131500208168f8f26bf7774acc16205b949"
            )?
        );
        let mut out512 = [0_u8; 64];
        hkdf_derive(SecureHashAlgorithm::Sha512, &salt, ikm, info, &mut out512)?;
        assert_eq!(
            out512.as_slice(),
            hex(
                "9bdc90c6e171f9a786f67ec3a38bb1c4892e3305775298e1aca766d994c75c35feb72b377046e4daf3449a892c6437aa0a190acebca7173c1560b5f083e0af08"
            )?
        );

        let mut empty = [];
        hkdf_derive(SecureHashAlgorithm::Sha256, b"", b"", b"", &mut empty)?;
        let maximum = 255 * SecureHashAlgorithm::Sha256.output_len();
        let mut too_long = vec![0_u8; maximum + 1];
        assert!(matches!(
            hkdf_derive(SecureHashAlgorithm::Sha256, &salt, ikm, info, &mut too_long),
            Err(CryptoError::HkdfOutputTooLong {
                requested,
                maximum: seen_maximum
            }) if requested == maximum + 1 && seen_maximum == maximum
        ));
        Ok(())
    }

    #[test]
    fn pbkdf2_matches_cross_checked_sha2_vectors_and_verifies() -> Result<(), CryptoError> {
        let one = NonZeroU32::new(1).ok_or(CryptoError::Internal)?;
        let two = NonZeroU32::new(2).ok_or(CryptoError::Internal)?;
        let many = NonZeroU32::new(4096).ok_or(CryptoError::Internal)?;

        let mut out256 = [0_u8; 32];
        pbkdf2_derive(
            SecureHashAlgorithm::Sha256,
            one,
            b"salt",
            b"password",
            &mut out256,
        )?;
        assert_eq!(
            out256.as_slice(),
            hex("120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b")?
        );
        pbkdf2_verify(
            SecureHashAlgorithm::Sha256,
            one,
            b"salt",
            b"password",
            &out256,
        )?;
        let mut wrong = out256;
        wrong[0] ^= 1;
        assert!(matches!(
            pbkdf2_verify(
                SecureHashAlgorithm::Sha256,
                one,
                b"salt",
                b"password",
                &wrong
            ),
            Err(CryptoError::MacMismatch)
        ));

        let mut out384 = [0_u8; 48];
        pbkdf2_derive(
            SecureHashAlgorithm::Sha384,
            two,
            b"salt",
            b"password",
            &mut out384,
        )?;
        assert_eq!(
            out384.as_slice(),
            hex(
                "54f775c6d790f21930459162fc535dbf04a939185127016a04176a0730c6f1f4fb48832ad1261baadd2cedd50814b1c8"
            )?
        );
        let mut out512 = [0_u8; 64];
        pbkdf2_derive(
            SecureHashAlgorithm::Sha512,
            many,
            b"salt",
            b"password",
            &mut out512,
        )?;
        assert_eq!(
            out512.as_slice(),
            hex(
                "d197b1b33db0143e018b12f3d1d1479e6cdebdcc97c5c0f87f6902e072f457b5143f30602641b3d55cd335988cb36b84376060ecd532e039b742a239434af2d5"
            )?
        );
        let mut empty = [];
        pbkdf2_derive(SecureHashAlgorithm::Sha256, one, b"", b"", &mut empty)?;
        Ok(())
    }

    #[test]
    fn ed25519_matches_rfc8032_and_rejects_bad_or_small_order_inputs() -> Result<(), CryptoError> {
        let seed = fixed32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")?;
        let expected_public =
            fixed32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")?;
        let expected_signature = fixed64(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )?;
        let key = Ed25519SigningKey::from_seed(&seed)?;
        assert_eq!(key.public_key_bytes(), expected_public);
        assert_eq!(key.sign(b"")?, expected_signature);
        assert!(ed25519_verify(&expected_public, b"", &expected_signature));

        let mut wrong_message_signature = expected_signature;
        assert!(!ed25519_verify(
            &expected_public,
            b"x",
            &wrong_message_signature
        ));
        wrong_message_signature[10] ^= 1;
        assert!(!ed25519_verify(
            &expected_public,
            b"",
            &wrong_message_signature
        ));

        let mut identity_key = [0_u8; 32];
        identity_key[0] = 1;
        let mut identity_signature = [0_u8; 64];
        identity_signature[0] = 1;
        assert!(!ed25519_verify(&identity_key, b"test", &identity_signature));

        let mut small_order_r = expected_signature;
        small_order_r[..32].copy_from_slice(&[0_u8; 32]);
        assert!(!ed25519_verify(&expected_public, b"", &small_order_r));

        let mut noncanonical_key = [0_u8; 32];
        noncanonical_key[0] = 0xed;
        for byte in &mut noncanonical_key[1..31] {
            *byte = 0xff;
        }
        noncanonical_key[31] = 0x7f;
        assert!(!ed25519_verify(&noncanonical_key, b"", &expected_signature));
        Ok(())
    }

    #[test]
    fn x25519_matches_rfc7748_and_rejects_all_zero_secret() -> Result<(), CryptoError> {
        let private_bytes =
            fixed32("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4")?;
        let peer = fixed32("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")?;
        let expected_public =
            fixed32("1c9fd88f45606d932a80c71824ae151d15d73e77de38e8e000852e614fae7019")?;
        let expected_secret =
            fixed32("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")?;
        let private = X25519PrivateKey::from_bytes(&private_bytes)?;
        assert_eq!(private.public_key_bytes()?, expected_public);
        assert_eq!(private.derive_shared_secret(&peer)?, expected_secret);
        assert!(matches!(
            private.derive_shared_secret(&[0_u8; 32]),
            Err(CryptoError::KeyAgreementFailed)
        ));

        let generated = X25519PrivateKey::generate()?;
        let generated_public = generated.public_key_bytes()?;
        let first = generated.derive_shared_secret(&generated_public)?;
        let second = generated.derive_shared_secret(&generated_public)?;
        assert_eq!(first, second);
        let seed = generated.to_bytes()?;
        let restored = X25519PrivateKey::from_bytes(&seed)?;
        assert_eq!(restored.public_key_bytes()?, generated_public);
        assert_eq!(restored.derive_shared_secret(&generated_public)?, first);
        Ok(())
    }

    /// PKCS#8 v1 RSA private key from Wycheproof `rsa_oaep_2048_sha256_mgf1sha256`.
    const WYCHEPROOF_RSA_OAEP_SHA256_PKCS8: &str = "308204bd020100300d06092a864886f70d0101010500048204a7308204a30201000282010100a2b451a07d0aa5f96e455671513550514a8a5b462ebef717094fa1fee82224e637f9746d3f7cafd31878d80325b6ef5a1700f65903b469429e89d6eac8845097b5ab393189db92512ed8a7711a1253facd20f79c15e8247f3d3e42e46e48c98e254a2fe9765313a03eff8f17e1a029397a1fa26a8dce26f490ed81299615d9814c22da610428e09c7d9658594266f5c021d0fceca08d945a12be82de4d1ece6b4c03145b5d3495d4ed5411eb878daf05fd7afc3e09ada0f1126422f590975a1969816f48698bcbba1b4d9cae79d460d8f9f85e7975005d9bc22c4e5ac0f7c1a45d12569a62807d3b9a02e5a530e773066f453d1f5b4c2e9cf7820283f742b9d502030100010282010024cdc62317f5d72a6f6ba6cc9632899b01d1ff28867d72f61688995bc855a4e420a8405250089bdb13cf8e09543827b748b9d27fbb2b4d9e20af8c5a6a862796d1a4cc18ad16ea678bc1bd4a83bbbe9c5e57453b5ce7388e41a3ba4ce2b77b4438a229e954f720dae0353dc088ac8a76b26dc276f8e1b7851ddd6398ad16ff2e78195123b9b036e945c38c9d12434f6df76fe22359eb3e1ac9c011678fc926fad3ae475a4fffff55feb2d147e9c894f4c0e29a599e762462482d968bf42780945fc0d2c31c573c4431b8f4fe8b8c67bec815abd44f7a86edca1c2308737358d2c2ae5e2e0e2dadf730980262377e58b13b7d9992060a0bc870ccfdb4a9319ee102818100dc431050f782e894fb5248247d98cb7d58b8d1e24f3b55d041c56e4de086b0d5bb028bda42eeb5d234d5681e5809d415e6a289ad4cfbf78f978f6c35814f50eebff1c5b80a69f788e81e6bab5ddaa78369d659d143ec6f17e79813a575cfad9c569156b90113e2e9110ad9e7b48a1c9348a6e653321191290ea36cfb3a5b18f102818100bd1a81e7977f9898122273ae3222b598ea5fb19eb4eabc38308a5e32196603b2e500ffb79f5b886816611debc472fac45544070beb057c941378a6868af3b7a03d3f9880ec47d5e089b94fbde542aba9ae8d72c57088d7abf5b131f39098f7bc160f90536abc9492fd4e06f3ed7299d4b97bb03677207d95669f140cfbc20f2502818100a94b528b28f291599121d91952ffd1c7f21d7c1479d99d478885fb161870ee1218bf08472612dbe5497e8d9c650688e09c786961ae3e2c354dc48ae34514759c4c23c4588488961dc06b414e61c0e1e7fbbd2923d31532fe289f96da220711e58c14019808e00414276933bb07e4efb9b4a9b37656917205209f33f09515d7c10281803af0e72a933aef09ff2503df78bafed531c02ff1a2bc437c540cdcbd4ad35435cf511763596543480629b114ca7f780ff7efa32ea0cb6e000d6d9ea1f2ef71fd9cf9948422a165557e37e755edfe70d90b920502eb478bc98a63f788ce3a0f856d6ede7251a383bfa8fa480a81a925af7b3cc538c4bab8c9f7597ffb68011d8d0281802640fbfbcfefb163ee7a87b6483a66ee41f956d90fa8a7939bfc042ee0924b1b7993d0445f758d51933e85179c0320b0c968b48a91c38b5be923e1097c0c562f88d42294b6a2759bafa5428a74f1270874e45f6fcc60f21602de5eccd143cf31241f5921b5ad3983fb54ef17be3b285367e50c999c67247b552fe4bfce945f7b";
    /// Wycheproof tcId 1 ciphertext. Empty message, empty label.
    const WYCHEPROOF_TC1_CIPHERTEXT: &str = "6e62bf24d95aff6868afec2a92a445b6458f16f688c19fe1212f66a63137831653cedd359d8cff4dd485d77dfd55812c181373201f54aafd65730d2a304e623455d51125d891e65d97fce52341cae45fb64c38a384a1c621e2713ee6794633f029a9fd4d774f56551eac2176162e162640f25eab873a3451c475570f19228bcede4c67c370a75ed7fabccd538c9819eff182481b10d42f1a9f6a05373b8cf9b71818d467bd3b8ebacb619e8ad42916e600c043effceb3855bc48a629e60ae886f51b2a7876b0e623fb2ce68af4b039242f963adb0e4240aed0ed07f65f1ee7c0cc77d210d0c2d1dc10c81b881aa0c9c9e9499665cf2970d2ccfeeb3191531765";
    /// Wycheproof tcId 8 ciphertext. Message 313233343030, label eight zero bytes.
    const WYCHEPROOF_TC8_CIPHERTEXT: &str = "6583e2f176aa7e7f655d2c53497349c156c8851fb23325589e85fb83bfa857346caba222cdaa3234e71564154298c24dbb85e18822a1d5e7faa47863a64d76874a3cbc70f4d9f137426a344c473fac1dd7008a9973765e9f66c5b492535a647c273c4f78ceb5aa7ba963a2142f2ce4a81f804c002b9b2eabb3c75e80a3c6ceafe5384a544c672a5d28d32bb87115f43eb79775fd9b3f4a2f6e6a89368bdd95ef1d014877b60afdb1234acd57653a65459f01b2fbe381f22a739504b4897a7e6c33b6349b276db6083abad9c169405859b800c812237634b503de6ada43013c1d86697a135be78a9784576d796d62aa7819e2ea0e2d902ffdd9cfdd1ae66212ee";
    /// Wycheproof tcId 12 ciphertext. Invalid OAEP padding, empty label.
    const WYCHEPROOF_TC12_CIPHERTEXT: &str = "287d7108a1c6e7a18acb0045b20c57cdf2ac03456b44942764a7a9e9fdf3db481d7e202e4c8d733b56b9c1e93d71e791af8325c9363df789b252a5ed0eddc79e76fa41c2cb0a35618398217a390a5e6d99eed905d5554d19c1cf4e30bdf1c2fcc5148b641d71b3f1977b63d232648ddd935ec9499a53ac2fbcac55f462e91065adaa018a39c453ba759bd68b454074153421e2ce75cf149f748b5b84758df8a423d1c50c880af863f2a6df3cd465ca36aa2152b5771f3d507f4a4dd9f8006d80eca23537092287976f218a90df1e16d889fe31e79f7309f3224f613e9b52479fe73b7aad915319a3b62a5936649f7d015d7b09f7fa9f454f78a7c3dd4bf791e0";

    /// NIST SP 800-38A Appendix F.2 CBC examples, with the RFC 5652 PKCS#7
    /// block appended. The first ciphertext blocks are the published unpadded
    /// NIST output. The final block is that padding block under the same key
    /// and IV.
    #[test]
    fn aes_cbc_matches_nist_sp800_38a_pkcs7() -> Result<(), CryptoError> {
        let iv = hex("000102030405060708090a0b0c0d0e0f")?;
        let plaintext = hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        )?;
        let cases = [
            (
                "2b7e151628aed2a6abf7158809cf4f3c",
                "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b273bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a78cb82807230e1321d3fae00d18cc2012",
            ),
            (
                "8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b",
                "4f021db243bc633d7178183a9fa071e8b4d9ada9ad7dedf4e5e738763f69145a571b242012fb7ae07fa9baac3df102e008b0e27988598881d920a9e64f5615cd612ccd79224b350935d45dd6a98f8176",
            ),
            (
                "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
                "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d39f23369a9d9bacfa530e26304231461b2eb05e2c39be9fcda6c19078c6a9d1b3f461796d6b0d6b2e0c2a72b4d80e644",
            ),
        ];
        for (key_hex, ciphertext_hex) in cases {
            let key = hex(key_hex)?;
            let expected = hex(ciphertext_hex)?;
            let encrypted = aes_cbc_encrypt(&key, &iv, &plaintext)?;
            assert_eq!(encrypted, expected);
            assert_eq!(aes_cbc_decrypt(&key, &iv, &encrypted)?, plaintext);
        }

        // NIST F.2.1 key and IV. Twenty leading plaintext bytes, so PKCS#7
        // finishes the second block instead of adding a whole block.
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c")?;
        let short_plain = hex("6bc1bee22e409f96e93d7e117393172aae2d8a57")?;
        let short_cipher = hex("7649abac8119b246cee98e9b12e9197d2e013f890472d82217b17f45f6e7f539")?;
        assert_eq!(aes_cbc_encrypt(&key, &iv, &short_plain)?, short_cipher);
        assert_eq!(aes_cbc_decrypt(&key, &iv, &short_cipher)?, short_plain);

        // Empty plaintext is one block of 0x10 under the same NIST F.2.1 key and IV.
        let empty_cipher = hex("c84af0b613435d5d9182801a9bd9320b")?;
        assert_eq!(aes_cbc_encrypt(&key, &iv, b"")?, empty_cipher);
        assert_eq!(aes_cbc_decrypt(&key, &iv, &empty_cipher)?, b"");

        assert!(matches!(
            aes_cbc_encrypt(&key, &iv[..15], &plaintext),
            Err(CryptoError::InvalidAesBlockIvLength { actual: 15 })
        ));
        assert!(matches!(
            aes_cbc_encrypt(&key[..15], &iv, &plaintext),
            Err(CryptoError::InvalidAesKeyLength { actual: 15 })
        ));
        assert!(matches!(
            aes_cbc_decrypt(&key, &iv, b""),
            Err(CryptoError::InvalidPkcs7Padding)
        ));
        assert!(matches!(
            aes_cbc_decrypt(&key, &iv, &short_cipher[..15]),
            Err(CryptoError::InvalidPkcs7Padding)
        ));
        // The published unpadded NIST ciphertext is not valid PKCS#7.
        let unpadded = hex(
            "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b273bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a7",
        )?;
        assert!(matches!(
            aes_cbc_decrypt(&key, &iv, &unpadded),
            Err(CryptoError::InvalidPkcs7Padding)
        ));
        let mut tampered = short_cipher;
        let last = tampered.last_mut().ok_or(CryptoError::Internal)?;
        *last ^= 1;
        assert!(matches!(
            aes_cbc_decrypt(&key, &iv, &tampered),
            Err(CryptoError::InvalidPkcs7Padding)
        ));
        Ok(())
    }

    /// NIST SP 800-38A Appendix F.5.1 is the 128-bit counter. The partial-length
    /// vector increments only the rightmost 32 bits, so a counter whose low
    /// 32 bits are all ones wraps those bits to zero and leaves the rest fixed.
    #[test]
    fn aes_ctr_matches_nist_and_rejects_repeated_counter() -> Result<(), CryptoError> {
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c")?;
        let plaintext = hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        )?;
        let counter = hex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff")?;
        let expected = hex(
            "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff5ae4df3edbd5d35e5b4f09020db03eab1e031dda2fbe03d1792170a0f3009cee",
        )?;
        let params = AesCtrParameters::new(&counter, 128);
        assert_eq!(aes_ctr_encrypt(&key, params, &plaintext)?, expected);
        assert_eq!(aes_ctr_decrypt(&key, params, &expected)?, plaintext);
        assert_eq!(aes_ctr_encrypt(&key, params, b"")?, b"");

        let partial_counter = hex("f0f1f2f3f4f5f6f7f8f9fafbffffffff")?;
        let partial_plain =
            hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51")?;
        let partial_expected =
            hex("5720de614e98a465919711117cf295e8e7091b04479b56b8804ca4af5f118836")?;
        let full_width_ciphertext =
            hex("5720de614e98a465919711117cf295e86e695ce7126f1b6a4d45402fc91bb33a")?;
        let partial = AesCtrParameters::new(&partial_counter, 32);
        let encrypted = aes_ctr_encrypt(&key, partial, &partial_plain)?;
        assert_eq!(encrypted, partial_expected);
        assert_ne!(encrypted, full_width_ciphertext);
        assert_eq!(aes_ctr_decrypt(&key, partial, &encrypted)?, partial_plain);

        // Low 8 bits wrap from 0xff to 0x00. Two blocks do not repeat a counter.
        let wrapping = hex("00112233445566778899aabbccddeeff")?;
        let wrapping_plain =
            hex("000102030405060708090a0b0c0d0e0f000102030405060708090a0b0c0d0e0f")?;
        let wrapping_expected =
            hex("8df5eba9c1c2513d2fd1da5edae9d84483e93aabd460a678bab3a34ed6424db1")?;
        let length_8 = AesCtrParameters::new(&wrapping, 8);
        assert_eq!(
            aes_ctr_encrypt(&key, length_8, &wrapping_plain)?,
            wrapping_expected
        );

        let exactly_one_cycle = vec![0x5a_u8; 256 * AES_BLOCK_BYTES];
        let cycled = aes_ctr_encrypt(&key, length_8, &exactly_one_cycle)?;
        assert_eq!(aes_ctr_decrypt(&key, length_8, &cycled)?, exactly_one_cycle);
        let mut repeated = exactly_one_cycle;
        repeated.push(0);
        assert!(matches!(
            aes_ctr_encrypt(&key, length_8, &repeated),
            Err(CryptoError::AesCtrCounterRepeated)
        ));
        assert!(matches!(
            aes_ctr_decrypt(&key, length_8, &repeated),
            Err(CryptoError::AesCtrCounterRepeated)
        ));
        assert!(matches!(
            aes_ctr_encrypt(&key, AesCtrParameters::new(&counter, 0), &plaintext),
            Err(CryptoError::InvalidAesCtrLength { actual: 0 })
        ));
        assert!(matches!(
            aes_ctr_encrypt(&key, AesCtrParameters::new(&counter, 129), &plaintext),
            Err(CryptoError::InvalidAesCtrLength { actual: 129 })
        ));
        assert!(matches!(
            aes_ctr_encrypt(&key, AesCtrParameters::new(&counter[..15], 128), &plaintext),
            Err(CryptoError::InvalidAesBlockIvLength { actual: 15 })
        ));
        Ok(())
    }

    /// RFC 3394 §4.1, §4.2, and §4.3. Default IV A6A6A6A6A6A6A6A6.
    #[test]
    fn aes_kw_matches_rfc3394() -> Result<(), CryptoError> {
        let key_data = hex("00112233445566778899aabbccddeeff")?;
        let cases = [
            (
                "000102030405060708090a0b0c0d0e0f",
                "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5",
            ),
            (
                "000102030405060708090a0b0c0d0e0f1011121314151617",
                "96778b25ae6ca435f92b5b97c050aed2468ab8a17ad84e5d",
            ),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                "64e8c3f9ce0f5ba263e9777905818a2a93c8191e7d6e8ae7",
            ),
        ];
        for (kek_hex, ciphertext_hex) in cases {
            let kek = hex(kek_hex)?;
            let expected = hex(ciphertext_hex)?;
            assert_eq!(aes_kw_wrap(&kek, &key_data)?, expected);
            assert_eq!(aes_kw_unwrap(&kek, &expected)?, key_data);
        }

        let kek = hex("000102030405060708090a0b0c0d0e0f")?;
        let ciphertext = hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5")?;
        assert!(matches!(
            aes_kw_wrap(&kek, &key_data[..8]),
            Err(CryptoError::InvalidAesKwDataLength { actual: 8 })
        ));
        assert!(matches!(
            aes_kw_wrap(&kek, &key_data[..15]),
            Err(CryptoError::InvalidAesKwDataLength { actual: 15 })
        ));
        assert!(matches!(
            aes_kw_unwrap(&kek, &ciphertext[..16]),
            Err(CryptoError::InvalidAesKwDataLength { actual: 16 })
        ));
        assert!(matches!(
            aes_kw_wrap(&kek[..15], &key_data),
            Err(CryptoError::InvalidAesKeyLength { actual: 15 })
        ));
        let mut tampered = ciphertext;
        let first = tampered.first_mut().ok_or(CryptoError::Internal)?;
        *first ^= 1;
        assert!(matches!(
            aes_kw_unwrap(&kek, &tampered),
            Err(CryptoError::AesKwIntegrityFailed)
        ));
        Ok(())
    }

    /// RFC 6979 Appendix A.2.5, ECDSA P-256 with SHA-256, message "sample".
    /// The signature is raw IEEE P1363 `r || s`, not the DER encoding.
    #[test]
    fn ecdsa_p256_verifies_rfc6979_p1363_signature() -> Result<(), CryptoError> {
        let scalar = hex("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721")?;
        let mut public = vec![0x04];
        public.extend(hex(
            "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        )?);
        public.extend(hex(
            "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        )?);
        let mut signature =
            hex("efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716")?;
        signature.extend(hex(
            "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
        )?);
        let message = b"sample";
        let key = EcdsaP256SigningKey::from_scalar_and_public(&scalar, &public)?;
        assert!(ecdsa_p256_sha256_verify(&public, message, &signature));
        let signed = key.sign(message)?;
        assert!(ecdsa_p256_sha256_verify(&public, message, &signed));
        assert!(!ecdsa_p256_sha256_verify(&public, b"test", &signature));

        let mut tampered = signature.clone();
        let byte = tampered.first_mut().ok_or(CryptoError::Internal)?;
        *byte ^= 1;
        assert!(!ecdsa_p256_sha256_verify(&public, message, &tampered));
        assert!(!ecdsa_p256_sha256_verify(
            &public,
            message,
            &signature[..63]
        ));
        // DER SEQUENCE of the same r and s. WebCrypto rejects this encoding.
        let der = hex(
            "3046022100efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716022100f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
        )?;
        assert!(!ecdsa_p256_sha256_verify(&public, message, &der));
        let mut wrong_public = public.clone();
        let coordinate = wrong_public.get_mut(1).ok_or(CryptoError::Internal)?;
        *coordinate ^= 1;
        assert!(!ecdsa_p256_sha256_verify(
            &wrong_public,
            message,
            &signature
        ));
        assert!(matches!(
            EcdsaP256SigningKey::from_scalar_and_public(&scalar[..31], &public),
            Err(CryptoError::InvalidPrivateKey)
        ));
        assert!(matches!(
            EcdsaP256SigningKey::from_scalar_and_public(&scalar, &wrong_public),
            Err(CryptoError::InvalidPrivateKey)
        ));
        let pkcs8 = key.to_pkcs8()?;
        let imported = EcdsaP256SigningKey::from_pkcs8(&pkcs8)?;
        let point = imported.public_key_bytes()?;
        assert_eq!(point.as_slice(), public.as_slice());
        let spki = ecdsa_p256_public_spki(&point)?;
        assert_eq!(ecdsa_p256_public_point(&spki)?, point);
        assert_eq!(ecdsa_p256_public_point(&point)?, point);
        assert!(matches!(
            ecdsa_p256_public_point(&[0x04; 65]),
            Err(CryptoError::InvalidPublicKey)
        ));
        assert!(matches!(
            EcdsaP256SigningKey::from_pkcs8(&pkcs8[..16]),
            Err(CryptoError::InvalidPrivateKey)
        ));
        let generated = EcdsaP256SigningKey::generate()?;
        let generated_public = generated.public_key_bytes()?;
        let generated_sig = generated.sign(message)?;
        assert!(ecdsa_p256_sha256_verify(
            &generated_public,
            message,
            &generated_sig
        ));
        Ok(())
    }

    /// Wycheproof `rsa_oaep_2048_sha256_mgf1sha256` v1, group keySize 2048.
    /// tcId 1 is an empty message and an empty label. tcId 8 uses a label.
    /// tcId 12 is invalid OAEP padding and must be the same error as every
    /// other decrypt failure.
    #[test]
    fn rsa_oaep_sha256_matches_wycheproof() -> Result<(), CryptoError> {
        let private = RsaOaepSha256PrivateKey::from_pkcs8(&hex(WYCHEPROOF_RSA_OAEP_SHA256_PKCS8)?)?;
        let public = private.public_key();
        let empty_ciphertext = hex(WYCHEPROOF_TC1_CIPHERTEXT)?;
        assert_eq!(private.decrypt(&empty_ciphertext, b"")?, b"");

        let label = hex("0000000000000000")?;
        let labeled_message = hex("313233343030")?;
        let labeled_ciphertext = hex(WYCHEPROOF_TC8_CIPHERTEXT)?;
        assert_eq!(
            private.decrypt(&labeled_ciphertext, &label)?,
            labeled_message
        );
        assert!(matches!(
            private.decrypt(&labeled_ciphertext, b""),
            Err(CryptoError::RsaOaepDecryptFailed)
        ));

        let invalid_padding = hex(WYCHEPROOF_TC12_CIPHERTEXT)?;
        assert!(matches!(
            private.decrypt(&invalid_padding, b""),
            Err(CryptoError::RsaOaepDecryptFailed)
        ));
        let mut flipped = empty_ciphertext;
        let byte = flipped.first_mut().ok_or(CryptoError::Internal)?;
        *byte ^= 1;
        assert!(matches!(
            private.decrypt(&flipped, b""),
            Err(CryptoError::RsaOaepDecryptFailed)
        ));
        assert!(matches!(
            private.decrypt(&flipped[..flipped.len() - 1], b""),
            Err(CryptoError::RsaOaepDecryptFailed)
        ));

        let message = b"oaep";
        let encrypted = public.encrypt(message, &label)?;
        assert_eq!(private.decrypt(&encrypted, &label)?, message);
        assert!(matches!(
            private.decrypt(&encrypted, b"other"),
            Err(CryptoError::RsaOaepDecryptFailed)
        ));
        let too_long = vec![0_u8; public.max_plaintext_len() + 1];
        assert!(matches!(
            public.encrypt(&too_long, b""),
            Err(CryptoError::RsaMessageTooLong { .. })
        ));
        assert!(matches!(
            RsaOaepSha256PrivateKey::from_pkcs8(&hex(WYCHEPROOF_RSA_OAEP_SHA256_PKCS8)?[..16]),
            Err(CryptoError::InvalidPrivateKey)
        ));
        assert!(matches!(
            RsaOaepSha256PublicKey::from_spki(&[0x30, 0x00]),
            Err(CryptoError::InvalidPublicKey)
        ));
        let spki = public.to_spki()?;
        let reimported = RsaOaepSha256PublicKey::from_spki(&spki)?;
        let again = reimported.encrypt(message, &label)?;
        assert_eq!(private.decrypt(&again, &label)?, message);
        assert_eq!(public.modulus_bits()?, 2048);
        assert_eq!(public.public_exponent()?, [1, 0, 1]);
        Ok(())
    }
}
