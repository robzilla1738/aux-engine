//! NIST prime-curve (`P-256`, `P-384`, `P-521`) `ECDSA` and `ECDH` primitives.
//!
//! Spec: Web Cryptography API Level 2 §23 (`ECDSA`) and §24 (`ECDH`),
//! FIPS 186-4 §6.4, NIST SP 800-56A Rev. 3 §5.7.1.2, RFC 5208 (`PKCS #8`),
//! RFC 5480 §2.1.1 (`id-ecPublicKey`), RFC 5915 (`ECPrivateKey`), and
//! RFC 7518 §6.2 (`JWK` elliptic-curve parameters).

use std::fmt;

use aws_lc_rs::agreement;
use aws_lc_rs::digest::{self, Digest};
use aws_lc_rs::encoding::{AsBigEndian, AsDer, EcPrivateKeyBin, Pkcs8V1Der, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    self, EcdsaKeyPair, EcdsaSigningAlgorithm, EcdsaVerificationAlgorithm, KeyPair as _,
    ParsedPublicKey, VerificationAlgorithm as _,
};

use super::{CryptoError, Der, SecureHashAlgorithm, key_info};

/// Spec: RFC 5480 §§2.1.1, 2.1.1.1 (`id-ecPublicKey` + `secp256r1`).
pub(super) const P256_ALGORITHM: &[u8] = &[
    0x06, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 0x06, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7,
];

/// Spec: RFC 5480 §§2.1.1, 2.1.1.1 (`id-ecPublicKey` + `secp384r1`, 1.3.132.0.34).
pub(super) const P384_ALGORITHM: &[u8] = &[
    0x06, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 0x06, 5, 0x2b, 0x81, 0x04, 0x00, 0x22,
];

/// Spec: RFC 5480 §§2.1.1, 2.1.1.1 (`id-ecPublicKey` + `secp521r1`, 1.3.132.0.35).
pub(super) const P521_ALGORITHM: &[u8] = &[
    0x06, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 0x06, 5, 0x2b, 0x81, 0x04, 0x00, 0x23,
];

/// Supported `WebCrypto` NIST prime elliptic curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EcCurve {
    /// NIST P-256 (`secp256r1` / `prime256v1`).
    P256,
    /// NIST P-384 (`secp384r1`).
    P384,
    /// NIST P-521 (`secp521r1`).
    P521,
}

impl EcCurve {
    /// Canonical `WebCrypto` `namedCurve` and JWK `crv` identifier.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::P256 => "P-256",
            Self::P384 => "P-384",
            Self::P521 => "P-521",
        }
    }

    /// Parses a `WebCrypto` `namedCurve` identifier (`"P-256"`, `"P-384"`, `"P-521"`).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            "P-521" => Some(Self::P521),
            _ => None,
        }
    }

    /// Fixed byte width of one field coordinate (`x`, `y`) or private scalar (`d`).
    #[must_use]
    pub const fn scalar_len(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
            Self::P521 => 66,
        }
    }

    /// Byte length of the SEC 1 uncompressed public point `04 || x || y`.
    #[must_use]
    pub const fn uncompressed_point_len(self) -> usize {
        1 + (self.scalar_len() * 2)
    }

    /// Byte length of the IEEE P1363 `r || s` ECDSA signature.
    #[must_use]
    pub const fn signature_len(self) -> usize {
        self.scalar_len() * 2
    }

    /// Bit length of the ECDH shared secret (`8 * scalar_len`: `256`, `384`, `528`).
    ///
    /// Spec: Web Cryptography API Level 2 §24.5.1 step 6 (`P-521` yields 66
    /// bytes = 528 bits).
    #[must_use]
    pub const fn ecdh_secret_bits(self) -> u32 {
        match self {
            Self::P256 => 256,
            Self::P384 => 384,
            Self::P521 => 528,
        }
    }

    pub(super) const fn algorithm_id_der(self) -> &'static [u8] {
        match self {
            Self::P256 => P256_ALGORITHM,
            Self::P384 => P384_ALGORITHM,
            Self::P521 => P521_ALGORITHM,
        }
    }

    const fn default_ecdsa_signing(self) -> &'static EcdsaSigningAlgorithm {
        match self {
            Self::P256 => &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            Self::P384 => &signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            Self::P521 => &signature::ECDSA_P521_SHA512_FIXED_SIGNING,
        }
    }

    const fn default_ecdsa_verify(self) -> &'static EcdsaVerificationAlgorithm {
        match self {
            Self::P256 => &signature::ECDSA_P256_SHA256_FIXED,
            Self::P384 => &signature::ECDSA_P384_SHA384_FIXED,
            Self::P521 => &signature::ECDSA_P521_SHA512_FIXED,
        }
    }

    const fn ecdh_algorithm(self) -> &'static agreement::Algorithm {
        match self {
            Self::P256 => &agreement::ECDH_P256,
            Self::P384 => &agreement::ECDH_P384,
            Self::P521 => &agreement::ECDH_P521,
        }
    }
}

/// Spec: RFC 5208 §5 and RFC 5915 §3. Validates an unencrypted PKCS#8 v1
/// `ECPrivateKey` envelope and ensures its inner/outer curve OIDs and scalar
/// width match `curve`.
pub(super) fn check_ec_private_pkcs8(curve: EcCurve, bytes: &[u8]) -> Result<(), CryptoError> {
    let alg = curve.algorithm_id_der();
    let scalar_len = curve.scalar_len();
    let uncompressed_bits_len = 1 + curve.uncompressed_point_len();
    let compressed_bits_len = 2 + scalar_len;

    let mut key = key_info::sequence(key_info::private_key_info(bytes, alg)?)
        .map_err(|_| CryptoError::InvalidPrivateKey)?;
    if key.tlv(0x02).map_err(|_| CryptoError::InvalidPrivateKey)? != [1]
        || key
            .tlv(0x04)
            .map_err(|_| CryptoError::InvalidPrivateKey)?
            .len()
            != scalar_len
    {
        return Err(CryptoError::InvalidPrivateKey);
    }
    if key.rest.first() == Some(&0xa0)
        && key.tlv(0xa0).map_err(|_| CryptoError::InvalidPrivateKey)? != &alg[9..]
    {
        return Err(CryptoError::InvalidPrivateKey);
    }
    if key.rest.first() == Some(&0xa1) {
        let mut public = Der::new(key.tlv(0xa1).map_err(|_| CryptoError::InvalidPrivateKey)?);
        let bits = public
            .tlv(0x03)
            .map_err(|_| CryptoError::InvalidPrivateKey)?;
        let valid_uncompressed = matches!(bits, [0, 4, ..] if bits.len() == uncompressed_bits_len);
        let valid_compressed = matches!(bits, [0, 2 | 3, ..] if bits.len() == compressed_bits_len);
        if !public.is_empty() || (!valid_uncompressed && !valid_compressed) {
            return Err(CryptoError::InvalidPrivateKey);
        }
    }
    if !key.is_empty() {
        return Err(CryptoError::InvalidPrivateKey);
    }
    Ok(())
}

/// Validates a raw SEC 1 uncompressed public point `04 || x || y` on `curve`.
///
/// Spec: Web Cryptography API Level 2 §§23.7.4, 24.5.4.
///
/// # Errors
/// Returns [`CryptoError::InvalidPublicKey`] if `bytes` does not have the
/// uncompressed length for `curve`, does not start with `0x04`, or does not lie
/// on `curve`.
pub fn ec_public_point_from_raw(curve: EcCurve, bytes: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if bytes.len() != curve.uncompressed_point_len() || bytes.first() != Some(&0x04) {
        return Err(CryptoError::InvalidPublicKey);
    }
    ParsedPublicKey::new(curve.default_ecdsa_verify(), bytes)
        .map_err(|_| CryptoError::InvalidPublicKey)?;
    Ok(bytes.to_vec())
}

/// Validates a canonical X.509 `SubjectPublicKeyInfo` DER public key on `curve`
/// and returns its uncompressed SEC 1 point `04 || x || y`.
///
/// Spec: Web Cryptography API Level 2 §§23.7.4, 24.5.4 and RFC 5480 §2.
///
/// # Errors
/// Returns [`CryptoError::InvalidPublicKey`] if the DER envelope, curve OID, or
/// curve point is invalid.
pub fn ec_public_point_from_spki(curve: EcCurve, spki: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut body = key_info::sequence(spki)?;
    if body.tlv(0x30)? != curve.algorithm_id_der() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let bits = body.tlv(0x03)?;
    if !body.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let Some((&0, point)) = bits.split_first() else {
        return Err(CryptoError::InvalidPublicKey);
    };
    // Accept uncompressed SEC 1 points (`04 || x || y`); if compressed, let
    // `ParsedPublicKey` validate and re-export via `agreement` / X.509 if needed.
    if point.len() != curve.uncompressed_point_len() || point.first() != Some(&0x04) {
        return Err(CryptoError::InvalidPublicKey);
    }
    ParsedPublicKey::new(curve.default_ecdsa_verify(), spki)
        .map_err(|_| CryptoError::InvalidPublicKey)?;
    ec_public_point_from_raw(curve, point)
}

/// Encodes an uncompressed SEC 1 public point `04 || x || y` on `curve` as
/// X.509 `SubjectPublicKeyInfo` DER.
///
/// # Errors
/// Returns [`CryptoError::InvalidPublicKey`] if `point` is not on `curve`.
pub fn ec_public_spki(curve: EcCurve, point: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if point.len() != curve.uncompressed_point_len() || point.first() != Some(&0x04) {
        return Err(CryptoError::InvalidPublicKey);
    }
    let parsed = ParsedPublicKey::new(curve.default_ecdsa_verify(), point)
        .map_err(|_| CryptoError::InvalidPublicKey)?;
    let der = AsDer::<PublicKeyX509Der>::as_der(&parsed).map_err(|_| CryptoError::Internal)?;
    Ok(der.as_ref().to_vec())
}

/// Curve-parametric ECDSA private key supporting `P-256`, `P-384`, and `P-521`
/// across `SHA-256`, `SHA-384`, and `SHA-512`.
pub struct EcSigningKey {
    curve: EcCurve,
    pkcs8: Vec<u8>,
    default_pair: EcdsaKeyPair,
}

impl fmt::Debug for EcSigningKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EcSigningKey")
            .field("curve", &self.curve)
            .finish_non_exhaustive()
    }
}

impl EcSigningKey {
    /// Generates a new random ECDSA key pair on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if key generation fails.
    pub fn generate(curve: EcCurve) -> Result<Self, CryptoError> {
        let default_pair = EcdsaKeyPair::generate(curve.default_ecdsa_signing())
            .map_err(|_| CryptoError::Internal)?;
        let pkcs8_doc = default_pair
            .to_pkcs8v1()
            .map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            curve,
            pkcs8: pkcs8_doc.as_ref().to_vec(),
            default_pair,
        })
    }

    /// Imports an unencrypted PKCS#8 v1 DER private key on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `pkcs8` is malformed or on
    /// a different curve.
    pub fn from_pkcs8(curve: EcCurve, pkcs8: &[u8]) -> Result<Self, CryptoError> {
        check_ec_private_pkcs8(curve, pkcs8)?;
        let default_pair = EcdsaKeyPair::from_pkcs8(curve.default_ecdsa_signing(), pkcs8)
            .map_err(|_| CryptoError::InvalidPrivateKey)?;
        let canonical = default_pair
            .to_pkcs8v1()
            .map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            curve,
            pkcs8: canonical.as_ref().to_vec(),
            default_pair,
        })
    }

    /// Imports fixed-width scalar `d` and uncompressed public point `04 || x || y`,
    /// verifying that `d * G == (x, y)` on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if lengths, curve membership,
    /// or scalar-to-point consistency fail.
    pub fn from_scalar_and_public(
        curve: EcCurve,
        scalar: &[u8],
        public_point: &[u8],
    ) -> Result<Self, CryptoError> {
        if scalar.len() != curve.scalar_len()
            || public_point.len() != curve.uncompressed_point_len()
            || public_point.first() != Some(&0x04)
        {
            return Err(CryptoError::InvalidPrivateKey);
        }
        let default_pair = EcdsaKeyPair::from_private_key_and_public_key(
            curve.default_ecdsa_signing(),
            scalar,
            public_point,
        )
        .map_err(|_| CryptoError::InvalidPrivateKey)?;
        let canonical = default_pair
            .to_pkcs8v1()
            .map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            curve,
            pkcs8: canonical.as_ref().to_vec(),
            default_pair,
        })
    }

    /// Curve of this signing key.
    #[must_use]
    pub const fn curve(&self) -> EcCurve {
        self.curve
    }

    /// Canonical PKCS#8 v1 DER bytes.
    #[must_use]
    pub fn to_pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// Uncompressed SEC 1 public point `04 || x || y`.
    #[must_use]
    pub fn public_key_bytes(&self) -> &[u8] {
        self.default_pair.public_key().as_ref()
    }

    /// Fixed-width big-endian private scalar `d` (`32`, `48`, or `66` bytes).
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if serialization fails.
    pub fn private_scalar_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        let scalar = AsBigEndian::<EcPrivateKeyBin>::as_be_bytes(&self.default_pair.private_key())
            .map_err(|_| CryptoError::Internal)?;
        let raw = scalar.as_ref();
        let width = self.curve.scalar_len();
        if raw.len() == width {
            return Ok(raw.to_vec());
        }
        if raw.len() < width {
            let mut padded = vec![0_u8; width];
            padded[width - raw.len()..].copy_from_slice(raw);
            return Ok(padded);
        }
        Err(CryptoError::Internal)
    }

    /// Signs `message` with ECDSA on `self.curve` using `hash`, returning the
    /// fixed-width IEEE P1363 `r || s` signature (`64`, `96`, or `132` bytes).
    ///
    /// Spec: Web Cryptography API Level 2 §23.7.1 and FIPS 186-4 §6.4.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if signing fails.
    pub fn sign(&self, hash: SecureHashAlgorithm, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let rng = SystemRandom::new();
        match (self.curve, hash) {
            (EcCurve::P256, SecureHashAlgorithm::Sha256)
            | (EcCurve::P384, SecureHashAlgorithm::Sha384)
            | (EcCurve::P521, SecureHashAlgorithm::Sha512) => {
                let sig = self
                    .default_pair
                    .sign(&rng, message)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            (EcCurve::P521, SecureHashAlgorithm::Sha256) => {
                let pair = EcdsaKeyPair::from_pkcs8(
                    &signature::ECDSA_P521_SHA256_FIXED_SIGNING,
                    &self.pkcs8,
                )
                .map_err(|_| CryptoError::Internal)?;
                let sig = pair
                    .sign(&rng, message)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            (EcCurve::P521, SecureHashAlgorithm::Sha384) => {
                let pair = EcdsaKeyPair::from_pkcs8(
                    &signature::ECDSA_P521_SHA384_FIXED_SIGNING,
                    &self.pkcs8,
                )
                .map_err(|_| CryptoError::Internal)?;
                let sig = pair
                    .sign(&rng, message)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            // FIPS 186-4 §6.4: when hash output exceeds P-256's 256-bit order,
            // `z` is the leftmost 256 bits (32 bytes) of Hash(message).
            (EcCurve::P256, SecureHashAlgorithm::Sha384) => {
                let full = super::sha384(message);
                let digest = Digest::import_less_safe(&full[..32], &digest::SHA256)
                    .map_err(|_| CryptoError::Internal)?;
                let sig = self
                    .default_pair
                    .sign_digest(&digest)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            (EcCurve::P256, SecureHashAlgorithm::Sha512) => {
                let full = super::sha512(message);
                let digest = Digest::import_less_safe(&full[..32], &digest::SHA256)
                    .map_err(|_| CryptoError::Internal)?;
                let sig = self
                    .default_pair
                    .sign_digest(&digest)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            // FIPS 186-4 §6.4: when hash output (256 bits) is shorter than
            // P-384's 384-bit order, `z` is the big-endian integer value of
            // Hash(message) (left-padded with 16 zero bytes to 48 bytes).
            (EcCurve::P384, SecureHashAlgorithm::Sha256) => {
                let full = super::sha256(message);
                let mut padded = [0_u8; 48];
                padded[16..].copy_from_slice(&full);
                let digest = Digest::import_less_safe(&padded, &digest::SHA384)
                    .map_err(|_| CryptoError::Internal)?;
                let sig = self
                    .default_pair
                    .sign_digest(&digest)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
            // FIPS 186-4 §6.4: when SHA-512 (512 bits) exceeds P-384's 384-bit
            // order, `z` is the leftmost 384 bits (48 bytes) of SHA-512(message).
            (EcCurve::P384, SecureHashAlgorithm::Sha512) => {
                let full = super::sha512(message);
                let digest = Digest::import_less_safe(&full[..48], &digest::SHA384)
                    .map_err(|_| CryptoError::Internal)?;
                let sig = self
                    .default_pair
                    .sign_digest(&digest)
                    .map_err(|_| CryptoError::Internal)?;
                Ok(sig.as_ref().to_vec())
            }
        }
    }
}

/// Verifies a fixed-width IEEE P1363 `r || s` ECDSA signature on `curve` with `hash`.
///
/// Spec: Web Cryptography API Level 2 §23.7.2. Invalid points, DER-encoded
/// signatures, wrong-length signatures, and verification mismatches return `false`.
#[must_use]
pub fn ecdsa_verify(
    curve: EcCurve,
    hash: SecureHashAlgorithm,
    public_point: &[u8],
    message: &[u8],
    signature_bytes: &[u8],
) -> bool {
    if public_point.len() != curve.uncompressed_point_len()
        || public_point.first() != Some(&0x04)
        || signature_bytes.len() != curve.signature_len()
    {
        return false;
    }
    match (curve, hash) {
        (EcCurve::P256, SecureHashAlgorithm::Sha256) => signature::ECDSA_P256_SHA256_FIXED
            .verify_sig(public_point, message, signature_bytes)
            .is_ok(),
        (EcCurve::P384, SecureHashAlgorithm::Sha384) => signature::ECDSA_P384_SHA384_FIXED
            .verify_sig(public_point, message, signature_bytes)
            .is_ok(),
        (EcCurve::P521, SecureHashAlgorithm::Sha256) => signature::ECDSA_P521_SHA256_FIXED
            .verify_sig(public_point, message, signature_bytes)
            .is_ok(),
        (EcCurve::P521, SecureHashAlgorithm::Sha384) => signature::ECDSA_P521_SHA384_FIXED
            .verify_sig(public_point, message, signature_bytes)
            .is_ok(),
        (EcCurve::P521, SecureHashAlgorithm::Sha512) => signature::ECDSA_P521_SHA512_FIXED
            .verify_sig(public_point, message, signature_bytes)
            .is_ok(),
        (EcCurve::P256, SecureHashAlgorithm::Sha384) => {
            let Some(asn1) = p1363_to_asn1_der(signature_bytes, 32) else {
                return false;
            };
            signature::ECDSA_P256_SHA384_ASN1
                .verify_sig(public_point, message, &asn1)
                .is_ok()
        }
        (EcCurve::P256, SecureHashAlgorithm::Sha512) => {
            let Some(asn1) = p1363_to_asn1_der(signature_bytes, 32) else {
                return false;
            };
            signature::ECDSA_P256_SHA512_ASN1
                .verify_sig(public_point, message, &asn1)
                .is_ok()
        }
        (EcCurve::P384, SecureHashAlgorithm::Sha256) => {
            let Some(asn1) = p1363_to_asn1_der(signature_bytes, 48) else {
                return false;
            };
            signature::ECDSA_P384_SHA256_ASN1
                .verify_sig(public_point, message, &asn1)
                .is_ok()
        }
        (EcCurve::P384, SecureHashAlgorithm::Sha512) => {
            let Some(asn1) = p1363_to_asn1_der(signature_bytes, 48) else {
                return false;
            };
            signature::ECDSA_P384_SHA512_ASN1
                .verify_sig(public_point, message, &asn1)
                .is_ok()
        }
    }
}

/// Converts a fixed-width IEEE P1363 `r || s` signature (`2 * width` bytes)
/// into canonical ASN.1 DER `Ecdsa-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }`.
/// Returns `None` if `r == 0` or `s == 0`.
fn p1363_to_asn1_der(sig: &[u8], width: usize) -> Option<Vec<u8>> {
    if sig.len() != width * 2 {
        return None;
    }
    let r_der = encode_positive_der_int(&sig[..width])?;
    let s_der = encode_positive_der_int(&sig[width..])?;
    let body_len = r_der.len() + s_der.len();
    let mut seq = Vec::with_capacity(4 + body_len);
    seq.push(0x30);
    push_der_len(&mut seq, body_len)?;
    seq.extend_from_slice(&r_der);
    seq.extend_from_slice(&s_der);
    Some(seq)
}

fn encode_positive_der_int(fixed: &[u8]) -> Option<Vec<u8>> {
    let first_non_zero = fixed.iter().position(|&b| b != 0)?;
    let trimmed = &fixed[first_non_zero..];
    let needs_pad = trimmed[0] & 0x80 != 0;
    let payload_len = trimmed.len() + usize::from(needs_pad);
    let mut out = Vec::with_capacity(3 + payload_len);
    out.push(0x02);
    push_der_len(&mut out, payload_len)?;
    if needs_pad {
        out.push(0x00);
    }
    out.extend_from_slice(trimmed);
    Some(out)
}

fn push_der_len(out: &mut Vec<u8>, len: usize) -> Option<()> {
    if len < 0x80 {
        out.push(u8::try_from(len).ok()?);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(u8::try_from(len).ok()?);
    } else {
        let word = u16::try_from(len).ok()?;
        out.push(0x82);
        out.extend_from_slice(&word.to_be_bytes());
    }
    Some(())
}

/// Curve-parametric ECDH private key supporting `P-256`, `P-384`, and `P-521`.
///
/// Spec: Web Cryptography API Level 2 §24 (`ECDH`).
pub struct EcdhPrivateKey {
    curve: EcCurve,
    inner: agreement::PrivateKey,
    pkcs8: Vec<u8>,
}

impl fmt::Debug for EcdhPrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EcdhPrivateKey")
            .field("curve", &self.curve)
            .finish_non_exhaustive()
    }
}

impl EcdhPrivateKey {
    /// Generates a new random ECDH private key on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if key generation fails.
    pub fn generate(curve: EcCurve) -> Result<Self, CryptoError> {
        let inner = agreement::PrivateKey::generate(curve.ecdh_algorithm())
            .map_err(|_| CryptoError::Internal)?;
        let der = AsDer::<Pkcs8V1Der>::as_der(&inner).map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            curve,
            inner,
            pkcs8: der.as_ref().to_vec(),
        })
    }

    /// Imports an unencrypted PKCS#8 v1 DER ECDH private key on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `pkcs8` is malformed or on
    /// a different curve.
    pub fn from_pkcs8(curve: EcCurve, pkcs8: &[u8]) -> Result<Self, CryptoError> {
        check_ec_private_pkcs8(curve, pkcs8)?;
        let inner = agreement::PrivateKey::from_private_key_der(curve.ecdh_algorithm(), pkcs8)
            .map_err(|_| CryptoError::InvalidPrivateKey)?;
        let der = AsDer::<Pkcs8V1Der>::as_der(&inner).map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            curve,
            inner,
            pkcs8: der.as_ref().to_vec(),
        })
    }

    /// Imports fixed-width scalar `d` and uncompressed public point `04 || x || y`,
    /// verifying that `d * G == (x, y)` on `curve`.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `scalar` or `public_point`
    /// is invalid or inconsistent.
    pub fn from_scalar_and_public(
        curve: EcCurve,
        scalar: &[u8],
        public_point: &[u8],
    ) -> Result<Self, CryptoError> {
        // Reuse `EcSigningKey::from_scalar_and_public` to verify `d * G == Q`
        // and produce canonical PKCS#8 v1 DER.
        let checked = EcSigningKey::from_scalar_and_public(curve, scalar, public_point)?;
        Self::from_pkcs8(curve, checked.to_pkcs8())
    }

    /// Curve of this private key.
    #[must_use]
    pub const fn curve(&self) -> EcCurve {
        self.curve
    }

    /// Canonical PKCS#8 v1 DER bytes.
    #[must_use]
    pub fn to_pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// Uncompressed SEC 1 public point `04 || x || y`.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if point marshaling fails.
    pub fn public_key_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        let public = self
            .inner
            .compute_public_key()
            .map_err(|_| CryptoError::Internal)?;
        Ok(public.as_ref().to_vec())
    }

    /// Fixed-width big-endian private scalar `d` (`32`, `48`, or `66` bytes).
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if serialization fails.
    pub fn private_scalar_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        let scalar = AsBigEndian::<EcPrivateKeyBin>::as_be_bytes(&self.inner)
            .map_err(|_| CryptoError::Internal)?;
        let raw = scalar.as_ref();
        let width = self.curve.scalar_len();
        if raw.len() == width {
            return Ok(raw.to_vec());
        }
        if raw.len() < width {
            let mut padded = vec![0_u8; width];
            padded[width - raw.len()..].copy_from_slice(raw);
            return Ok(padded);
        }
        Err(CryptoError::Internal)
    }

    /// Performs Cofactor/Standard ECDH shared-secret derivation (`x_Z`, big-endian
    /// padded to `curve.scalar_len()` bytes: `32`, `48`, or `66`).
    ///
    /// Spec: Web Cryptography API Level 2 §24.5.1 and NIST SP 800-56A §5.7.1.2.
    ///
    /// # Errors
    /// Returns [`CryptoError::KeyAgreementFailed`] if `peer_public_point` is not
    /// a valid uncompressed point on `self.curve` or agreement fails.
    pub fn derive_shared_secret(&self, peer_public_point: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if peer_public_point.len() != self.curve.uncompressed_point_len()
            || peer_public_point.first() != Some(&0x04)
        {
            return Err(CryptoError::KeyAgreementFailed);
        }
        let expected_len = self.curve.scalar_len();
        let peer =
            agreement::UnparsedPublicKey::new(self.curve.ecdh_algorithm(), peer_public_point);
        agreement::agree(
            &self.inner,
            peer,
            CryptoError::KeyAgreementFailed,
            |secret| {
                if secret.len() != expected_len {
                    return Err(CryptoError::KeyAgreementFailed);
                }
                Ok(secret.to_vec())
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdsa_all_curves_and_hashes_round_trip_and_reject_tampering() -> Result<(), CryptoError> {
        for curve in [EcCurve::P256, EcCurve::P384, EcCurve::P521] {
            let key = EcSigningKey::generate(curve)?;
            let pub_point = key.public_key_bytes().to_vec();
            assert_eq!(pub_point.len(), curve.uncompressed_point_len());
            let scalar = key.private_scalar_bytes()?;
            assert_eq!(scalar.len(), curve.scalar_len());

            let restored = EcSigningKey::from_scalar_and_public(curve, &scalar, &pub_point)?;
            assert_eq!(restored.public_key_bytes(), pub_point.as_slice());

            let spki = ec_public_spki(curve, &pub_point)?;
            assert_eq!(ec_public_point_from_spki(curve, &spki)?, pub_point);
            assert_eq!(ec_public_point_from_raw(curve, &pub_point)?, pub_point);

            for hash in [
                SecureHashAlgorithm::Sha256,
                SecureHashAlgorithm::Sha384,
                SecureHashAlgorithm::Sha512,
            ] {
                let sig = restored.sign(hash, b"Aux ECDSA cross-hash vector")?;
                assert_eq!(sig.len(), curve.signature_len());
                assert!(ecdsa_verify(
                    curve,
                    hash,
                    &pub_point,
                    b"Aux ECDSA cross-hash vector",
                    &sig
                ));
                assert!(!ecdsa_verify(
                    curve,
                    hash,
                    &pub_point,
                    b"Aux ECDSA cross-hash vectos",
                    &sig
                ));
                let mut flipped = sig;
                flipped[0] ^= 0x01;
                assert!(!ecdsa_verify(
                    curve,
                    hash,
                    &pub_point,
                    b"Aux ECDSA cross-hash vector",
                    &flipped
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn ecdh_all_curves_agree_symmetrically_and_reject_wrong_curve() -> Result<(), CryptoError> {
        for curve in [EcCurve::P256, EcCurve::P384, EcCurve::P521] {
            let alice = EcdhPrivateKey::generate(curve)?;
            let bob = EcdhPrivateKey::generate(curve)?;
            let alice_pub = alice.public_key_bytes()?;
            let bob_pub = bob.public_key_bytes()?;
            let s1 = alice.derive_shared_secret(&bob_pub)?;
            let s2 = bob.derive_shared_secret(&alice_pub)?;
            assert_eq!(s1, s2);
            assert_eq!(s1.len(), curve.scalar_len());

            let alice_restored = EcdhPrivateKey::from_scalar_and_public(
                curve,
                &alice.private_scalar_bytes()?,
                &alice_pub,
            )?;
            assert_eq!(alice_restored.derive_shared_secret(&bob_pub)?, s1);
        }

        let p256 = EcdhPrivateKey::generate(EcCurve::P256)?;
        let p384_pub = EcdhPrivateKey::generate(EcCurve::P384)?.public_key_bytes()?;
        assert_eq!(
            p256.derive_shared_secret(&p384_pub),
            Err(CryptoError::KeyAgreementFailed)
        );
        Ok(())
    }
}
