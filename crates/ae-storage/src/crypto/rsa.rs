//! RSA key generation, DER/JWK component conversion, `RSASSA-PKCS1-v1_5`
//! signatures, `RSA-PSS` signatures, and multi-hash `RSA-OAEP` encryption.
//!
//! Spec: Web Cryptography API Level 2 §§20.4 (`RSASSA-PKCS1-v1_5`), 21.4
//! (`RSA-PSS`), 22.4 (`RSA-OAEP`), RFC 7518 §6.3 (JWK RSA parameters),
//! RFC 8017 (`PKCS #1` v2.2), RFC 5208 (`PrivateKeyInfo`), and RFC 3279 §2.3.1
//! (`rsaEncryption`).

use std::fmt;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{
    KeyPair, KeyPairComponents, KeySize, OAEP_SHA256_MGF1SHA256, OAEP_SHA384_MGF1SHA384,
    OAEP_SHA512_MGF1SHA512, OaepAlgorithm, OaepPrivateDecryptingKey, OaepPublicEncryptingKey,
    PrivateDecryptingKey, PublicEncryptingKey, PublicKeyComponents,
};
use aws_lc_rs::signature::{
    RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA512,
    RSA_PKCS1_SHA256, RSA_PKCS1_SHA384, RSA_PKCS1_SHA512, RSA_PSS_2048_8192_SHA256,
    RSA_PSS_2048_8192_SHA384, RSA_PSS_2048_8192_SHA512, RSA_PSS_SHA256, RSA_PSS_SHA384,
    RSA_PSS_SHA512, RsaParameters, RsaPssSaltLength, RsaSignatureEncoding,
};

use super::{CryptoError, SecureHashAlgorithm, key_info};

/// Spec: RFC 3279 §2.3.1. `rsaEncryption` OID (1.2.840.113549.1.1.1) with
/// explicit `NULL` parameters (`05 00`).
const RSA_ALGORITHM: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
];

/// Standard RSA public exponent 65537 (`0x010001`).
const F4_EXPONENT: &[u8] = &[0x01, 0x00, 0x01];

/// Builds a 1024-entry static `RsaSignatureEncoding` table for PSS salt lengths `0..1024`.
macro_rules! pss_table {
    ($base:expr) => {
        pss_table!(@512, $base, [0_u16])
    };
    (@512, $b:expr, [$($i:expr),+]) => { pss_table!(@256, $b, [$(($i), ($i) + 512),+]) };
    (@256, $b:expr, [$($i:expr),+]) => { pss_table!(@128, $b, [$(($i), ($i) + 256),+]) };
    (@128, $b:expr, [$($i:expr),+]) => { pss_table!(@64,  $b, [$(($i), ($i) + 128),+]) };
    (@64,  $b:expr, [$($i:expr),+]) => { pss_table!(@32,  $b, [$(($i), ($i) + 64),+]) };
    (@32,  $b:expr, [$($i:expr),+]) => { pss_table!(@16,  $b, [$(($i), ($i) + 32),+]) };
    (@16,  $b:expr, [$($i:expr),+]) => { pss_table!(@8,   $b, [$(($i), ($i) + 16),+]) };
    (@8,   $b:expr, [$($i:expr),+]) => { pss_table!(@4,   $b, [$(($i), ($i) + 8),+]) };
    (@4,   $b:expr, [$($i:expr),+]) => { pss_table!(@2,   $b, [$(($i), ($i) + 4),+]) };
    (@2,   $b:expr, [$($i:expr),+]) => { pss_table!(@1,   $b, [$(($i), ($i) + 2),+]) };
    (@1,   $b:expr, [$($i:expr),+]) => {
        [
            $(
                $b.with_pss_salt_length(RsaPssSaltLength::Custom($i)),
                $b.with_pss_salt_length(RsaPssSaltLength::Custom(($i) + 1)),
            )+
        ]
    };
}

static PSS_SHA256_TABLE: [RsaSignatureEncoding; 1024] = pss_table!(RSA_PSS_SHA256);
static PSS_SHA384_TABLE: [RsaSignatureEncoding; 1024] = pss_table!(RSA_PSS_SHA384);
static PSS_SHA512_TABLE: [RsaSignatureEncoding; 1024] = pss_table!(RSA_PSS_SHA512);

/// Minimal big-endian public RSA components (`n`, `e`) without leading zero
/// bytes, suitable for RFC 7518 §6.3.1 `Base64urlUInt` JWK encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RsaPublicComponents {
    /// Modulus `n` in minimal big-endian bytes (`n[0] != 0`).
    pub n: Vec<u8>,
    /// Public exponent `e` in minimal big-endian bytes (`e[0] != 0`).
    pub e: Vec<u8>,
}

/// Minimal big-endian private RSA CRT components (`n`, `e`, `d`, `p`, `q`,
/// `dp`, `dq`, `qi`) without leading zero bytes, suitable for RFC 7518 §6.3.2
/// `Base64urlUInt` JWK encoding.
#[derive(Clone, PartialEq, Eq)]
pub struct RsaPrivateComponents {
    /// Modulus `n`.
    pub n: Vec<u8>,
    /// Public exponent `e`.
    pub e: Vec<u8>,
    /// Private exponent `d`.
    pub d: Vec<u8>,
    /// First prime factor `p`.
    pub p: Vec<u8>,
    /// Second prime factor `q`.
    pub q: Vec<u8>,
    /// First factor CRT exponent `d mod (p - 1)`.
    pub dp: Vec<u8>,
    /// Second factor CRT exponent `d mod (q - 1)`.
    pub dq: Vec<u8>,
    /// First CRT coefficient `q^-1 mod p`.
    pub qi: Vec<u8>,
}

impl fmt::Debug for RsaPrivateComponents {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RsaPrivateComponents")
            .field("n_len", &self.n.len())
            .field("e", &self.e)
            .finish_non_exhaustive()
    }
}

/// Validated two-prime RSA private key supporting `RSASSA-PKCS1-v1_5` signing,
/// `RSA-PSS` signing, `RSA-OAEP` decryption (SHA-256/384/512), PKCS#8 v1 DER,
/// and JWK export.
pub struct RsaPrivateKey {
    signing: KeyPair,
    decrypting: PrivateDecryptingKey,
    pkcs8: Vec<u8>,
    components: RsaPrivateComponents,
}

impl fmt::Debug for RsaPrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RsaPrivateKey")
            .finish_non_exhaustive()
    }
}

impl RsaPrivateKey {
    /// Generates a new two-prime RSA private key with modulus size `2048`,
    /// `3072`, `4096`, or `8192` bits and public exponent `65537`.
    ///
    /// Spec: Web Cryptography API Level 2 §§20.4.3, 21.4.3, 22.4.3.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `modulus_bits` or
    /// `public_exponent` is not supported, or [`CryptoError::Internal`] if the
    /// underlying CSPRNG/provider fails.
    pub fn generate(modulus_bits: u32, public_exponent: &[u8]) -> Result<Self, CryptoError> {
        let stripped = strip_leading_zeros(public_exponent);
        if stripped != F4_EXPONENT {
            return Err(CryptoError::InvalidPrivateKey);
        }
        let size = match modulus_bits {
            2048 => KeySize::Rsa2048,
            3072 => KeySize::Rsa3072,
            4096 => KeySize::Rsa4096,
            8192 => KeySize::Rsa8192,
            _ => return Err(CryptoError::InvalidPrivateKey),
        };
        let signing = KeyPair::generate(size).map_err(|_| CryptoError::Internal)?;
        let der = AsDer::<Pkcs8V1Der>::as_der(&signing).map_err(|_| CryptoError::Internal)?;
        let pkcs8 = der.as_ref().to_vec();
        let components = parse_rsa_pkcs8(&pkcs8)?;
        let decrypting =
            PrivateDecryptingKey::from_pkcs8(&pkcs8).map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            signing,
            decrypting,
            pkcs8,
            components,
        })
    }

    /// Imports an unencrypted PKCS#8 v1 DER RSA private key.
    ///
    /// Spec: Web Cryptography API Level 2 §§20.4.4, 21.4.4, 22.4.4 and RFC 5208 §5.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if `pkcs8` is malformed, uses
    /// an unrecognized algorithm identifier, or fails provider validation.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, CryptoError> {
        let components = parse_rsa_pkcs8(pkcs8)?;
        let signing = KeyPair::from_pkcs8(pkcs8).map_err(|_| CryptoError::InvalidPrivateKey)?;
        let decrypting =
            PrivateDecryptingKey::from_pkcs8(pkcs8).map_err(|_| CryptoError::InvalidPrivateKey)?;
        let canonical =
            AsDer::<Pkcs8V1Der>::as_der(&signing).map_err(|_| CryptoError::InvalidPrivateKey)?;
        Ok(Self {
            signing,
            decrypting,
            pkcs8: canonical.as_ref().to_vec(),
            components,
        })
    }

    /// Imports an RSA private key from minimal big-endian JWK CRT parameters.
    ///
    /// Spec: Web Cryptography API Level 2 §§20.4.4, 21.4.4, 22.4.4 and RFC 7518 §6.3.2.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] if any component is empty,
    /// leading-zero padded, out of supported modulus bounds, or inconsistent.
    pub fn from_jwk_components(components: &RsaPrivateComponents) -> Result<Self, CryptoError> {
        for field in [
            &components.n,
            &components.e,
            &components.d,
            &components.p,
            &components.q,
            &components.dp,
            &components.dq,
            &components.qi,
        ] {
            if !is_canonical_positive_uint(field) {
                return Err(CryptoError::InvalidPrivateKey);
            }
        }
        let raw = KeyPairComponents {
            public_key: PublicKeyComponents {
                n: components.n.as_slice(),
                e: components.e.as_slice(),
            },
            d: components.d.as_slice(),
            p: components.p.as_slice(),
            q: components.q.as_slice(),
            dP: components.dp.as_slice(),
            dQ: components.dq.as_slice(),
            qInv: components.qi.as_slice(),
        };
        let signing = KeyPair::from_components(&raw).map_err(|_| CryptoError::InvalidPrivateKey)?;
        let der =
            AsDer::<Pkcs8V1Der>::as_der(&signing).map_err(|_| CryptoError::InvalidPrivateKey)?;
        let pkcs8 = der.as_ref().to_vec();
        let decrypting =
            PrivateDecryptingKey::from_pkcs8(&pkcs8).map_err(|_| CryptoError::InvalidPrivateKey)?;
        Ok(Self {
            signing,
            decrypting,
            pkcs8,
            components: components.clone(),
        })
    }

    /// Derives the matching [`RsaPublicKey`].
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the public key cannot be encoded.
    pub fn public_key(&self) -> Result<RsaPublicKey, CryptoError> {
        let public = self.decrypting.public_key();
        let spki = AsDer::<PublicKeyX509Der>::as_der(&public).map_err(|_| CryptoError::Internal)?;
        RsaPublicKey::from_spki(spki.as_ref())
    }

    /// Canonical PKCS#8 v1 DER encoding of this private key.
    #[must_use]
    pub fn to_pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// Minimal big-endian CRT components of this private key.
    #[must_use]
    pub const fn jwk_components(&self) -> &RsaPrivateComponents {
        &self.components
    }

    /// Signs `message` with `RSASSA-PKCS1-v1_5` and `hash`.
    ///
    /// Spec: Web Cryptography API Level 2 §20.4.1 and RFC 8017 §8.2.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if signing fails.
    pub fn sign_pkcs1_v1_5(
        &self,
        hash: SecureHashAlgorithm,
        message: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let encoding = pkcs1_sign_encoding(hash);
        let rng = SystemRandom::new();
        let mut signature_bytes = vec![0_u8; self.signing.public_modulus_len()];
        self.signing
            .sign(encoding, &rng, message, &mut signature_bytes)
            .map_err(|_| CryptoError::Internal)?;
        Ok(signature_bytes)
    }

    /// Signs `message` with `RSA-PSS` using `hash` (for both message digest and
    /// MGF1) and `salt_length` bytes.
    ///
    /// Spec: Web Cryptography API Level 2 §21.4.1 and RFC 8017 §§8.1.1, 9.1.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidRsaPssSaltLength`] when `salt_length`
    /// exceeds `ceil((modBits - 1) / 8) - hLen - 2`, or [`CryptoError::Internal`]
    /// if the underlying provider fails.
    pub fn sign_pss(
        &self,
        hash: SecureHashAlgorithm,
        salt_length: u32,
        message: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mod_bits = modulus_bit_len(&self.components.n)?;
        let maximum = max_pss_salt_len(mod_bits, hash)?;
        if salt_length > maximum {
            return Err(CryptoError::InvalidRsaPssSaltLength {
                actual: salt_length,
                maximum,
            });
        }
        let salt_u16 = u16::try_from(salt_length).map_err(|_| CryptoError::Internal)?;
        let encoding = pss_sign_encoding(hash, salt_u16).ok_or(CryptoError::Internal)?;
        let rng = SystemRandom::new();
        let mut signature_bytes = vec![0_u8; self.signing.public_modulus_len()];
        self.signing
            .sign(encoding, &rng, message, &mut signature_bytes)
            .map_err(|_| CryptoError::Internal)?;
        Ok(signature_bytes)
    }

    /// Decrypts `ciphertext` with `RSA-OAEP` using `hash` for both digest and
    /// MGF1.
    ///
    /// Spec: Web Cryptography API Level 2 §22.4.2 and RFC 8017 §7.1.2.
    ///
    /// # Errors
    /// Returns [`CryptoError::RsaOaepDecryptFailed`] on any padding, label, or
    /// length failure.
    pub fn decrypt_oaep(
        &self,
        hash: SecureHashAlgorithm,
        ciphertext: &[u8],
        label: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let decrypting = OaepPrivateDecryptingKey::new(self.decrypting.clone())
            .map_err(|_| CryptoError::Internal)?;
        let mut buffer = vec![0_u8; decrypting.min_output_size()];
        let plaintext = decrypting
            .decrypt(oaep_algorithm(hash), ciphertext, &mut buffer, Some(label))
            .map_err(|_| CryptoError::RsaOaepDecryptFailed)?;
        Ok(plaintext.to_vec())
    }
}

/// Validated RSA public key supporting `RSASSA-PKCS1-v1_5` verification,
/// `RSA-PSS` verification, `RSA-OAEP` encryption (SHA-256/384/512), X.509 SPKI
/// DER, and JWK export.
pub struct RsaPublicKey {
    encrypting: PublicEncryptingKey,
    spki: Vec<u8>,
    components: RsaPublicComponents,
}

impl fmt::Debug for RsaPublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RsaPublicKey")
            .finish_non_exhaustive()
    }
}

impl RsaPublicKey {
    /// Imports an X.509 `SubjectPublicKeyInfo` DER RSA public key.
    ///
    /// Spec: Web Cryptography API Level 2 §§20.4.4, 21.4.4, 22.4.4 and RFC 3279 §2.3.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPublicKey`] if `spki` is malformed or out
    /// of supported modulus bounds (2048..=8192 bits).
    pub fn from_spki(spki: &[u8]) -> Result<Self, CryptoError> {
        let components = parse_rsa_spki(spki)?;
        let encrypting =
            PublicEncryptingKey::from_der(spki).map_err(|_| CryptoError::InvalidPublicKey)?;
        let canonical =
            AsDer::<PublicKeyX509Der>::as_der(&encrypting).map_err(|_| CryptoError::Internal)?;
        Ok(Self {
            encrypting,
            spki: canonical.as_ref().to_vec(),
            components,
        })
    }

    /// Imports an RSA public key from minimal big-endian JWK parameters (`n`, `e`).
    ///
    /// Spec: Web Cryptography API Level 2 §§20.4.4, 21.4.4, 22.4.4 and RFC 7518 §6.3.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPublicKey`] if `n` or `e` is empty,
    /// leading-zero padded, or rejected by provider key validation.
    pub fn from_jwk_components(components: &RsaPublicComponents) -> Result<Self, CryptoError> {
        if !is_canonical_positive_uint(&components.n) || !is_canonical_positive_uint(&components.e)
        {
            return Err(CryptoError::InvalidPublicKey);
        }
        let spki = encode_rsa_spki(&components.n, &components.e)?;
        Self::from_spki(&spki)
    }

    /// Canonical X.509 `SubjectPublicKeyInfo` DER encoding of this public key.
    #[must_use]
    pub fn to_spki(&self) -> &[u8] {
        &self.spki
    }

    /// Minimal big-endian public components (`n`, `e`).
    #[must_use]
    pub const fn jwk_components(&self) -> &RsaPublicComponents {
        &self.components
    }

    /// Modulus length in bits.
    ///
    /// # Errors
    /// Returns [`CryptoError::Internal`] if the bit length overflows `u32`.
    pub fn modulus_bits(&self) -> Result<u32, CryptoError> {
        u32::try_from(self.encrypting.key_size_bits()).map_err(|_| CryptoError::Internal)
    }

    /// Public exponent in minimal big-endian bytes without leading zeros.
    #[must_use]
    pub fn public_exponent(&self) -> &[u8] {
        &self.components.e
    }

    /// Maximum `RSA-OAEP` plaintext byte length for `hash`.
    #[must_use]
    pub fn max_oaep_plaintext_len(&self, hash: SecureHashAlgorithm) -> usize {
        let digest_len = match hash {
            SecureHashAlgorithm::Sha256 => 32,
            SecureHashAlgorithm::Sha384 => 48,
            SecureHashAlgorithm::Sha512 => 64,
        };
        self.encrypting
            .key_size_bytes()
            .saturating_sub((digest_len * 2) + 2)
    }

    /// Encrypts `plaintext` with `RSA-OAEP` using `hash` for both digest and
    /// MGF1.
    ///
    /// Spec: Web Cryptography API Level 2 §22.4.1 and RFC 8017 §7.1.1.
    ///
    /// # Errors
    /// Returns [`CryptoError::RsaMessageTooLong`] when `plaintext` exceeds
    /// [`Self::max_oaep_plaintext_len`].
    pub fn encrypt_oaep(
        &self,
        hash: SecureHashAlgorithm,
        plaintext: &[u8],
        label: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let maximum = self.max_oaep_plaintext_len(hash);
        if plaintext.len() > maximum {
            return Err(CryptoError::RsaMessageTooLong {
                actual: plaintext.len(),
                maximum,
            });
        }
        let encrypting = OaepPublicEncryptingKey::new(self.encrypting.clone())
            .map_err(|_| CryptoError::Internal)?;
        let mut buffer = vec![0_u8; encrypting.ciphertext_size()];
        let ciphertext = encrypting
            .encrypt(oaep_algorithm(hash), plaintext, &mut buffer, Some(label))
            .map_err(|_| CryptoError::Internal)?;
        Ok(ciphertext.to_vec())
    }

    /// Verifies `signature_bytes` over `message` with `RSASSA-PKCS1-v1_5` and
    /// `hash`.
    ///
    /// Spec: Web Cryptography API Level 2 §20.4.2 and RFC 8017 §8.2.2.
    #[must_use]
    pub fn verify_pkcs1_v1_5(
        &self,
        hash: SecureHashAlgorithm,
        message: &[u8],
        signature_bytes: &[u8],
    ) -> bool {
        let public = PublicKeyComponents {
            n: self.components.n.as_slice(),
            e: self.components.e.as_slice(),
        };
        public
            .verify(pkcs1_verify_params(hash), message, signature_bytes)
            .is_ok()
    }

    /// Verifies `signature_bytes` over `message` with `RSA-PSS`, `hash`, and
    /// `salt_length` bytes.
    ///
    /// Spec: Web Cryptography API Level 2 §21.4.2 and RFC 8017 §§8.1.2, 9.1.2.
    /// Any oversize `salt_length`, wrong signature length, or verification
    /// mismatch returns `false`.
    #[must_use]
    pub fn verify_pss(
        &self,
        hash: SecureHashAlgorithm,
        salt_length: u32,
        message: &[u8],
        signature_bytes: &[u8],
    ) -> bool {
        let Ok(mod_bits) = modulus_bit_len(&self.components.n) else {
            return false;
        };
        let Ok(maximum) = max_pss_salt_len(mod_bits, hash) else {
            return false;
        };
        if salt_length > maximum {
            return false;
        }
        let Ok(salt_u16) = u16::try_from(salt_length) else {
            return false;
        };
        let params = pss_verify_base(hash).with_pss_salt_length(RsaPssSaltLength::Custom(salt_u16));
        let public = PublicKeyComponents {
            n: self.components.n.as_slice(),
            e: self.components.e.as_slice(),
        };
        public.verify(&params, message, signature_bytes).is_ok()
    }
}

fn modulus_bit_len(modulus: &[u8]) -> Result<u32, CryptoError> {
    let Some(&first) = modulus.first() else {
        return Err(CryptoError::InvalidPrivateKey);
    };
    if first == 0 {
        return Err(CryptoError::InvalidPrivateKey);
    }
    let tail_bits = u32::try_from(modulus.len().saturating_sub(1))
        .map_err(|_| CryptoError::Internal)?
        .checked_mul(8)
        .ok_or(CryptoError::Internal)?;
    let head_bits = 8_u32.saturating_sub(first.leading_zeros());
    tail_bits
        .checked_add(head_bits)
        .ok_or(CryptoError::Internal)
}

fn max_pss_salt_len(modulus_bits: u32, hash: SecureHashAlgorithm) -> Result<u32, CryptoError> {
    let em_bits = modulus_bits
        .checked_sub(1)
        .ok_or(CryptoError::InvalidPrivateKey)?;
    let em_len = em_bits.div_ceil(8);
    let overhead = u32::try_from(hash.output_len())
        .map_err(|_| CryptoError::Internal)?
        .checked_add(2)
        .ok_or(CryptoError::Internal)?;
    em_len
        .checked_sub(overhead)
        .ok_or(CryptoError::InvalidRsaPssSaltLength {
            actual: 0,
            maximum: 0,
        })
}

fn pss_sign_encoding(
    hash: SecureHashAlgorithm,
    salt_len: u16,
) -> Option<&'static RsaSignatureEncoding> {
    let idx = usize::from(salt_len);
    match hash {
        SecureHashAlgorithm::Sha256 => PSS_SHA256_TABLE.get(idx),
        SecureHashAlgorithm::Sha384 => PSS_SHA384_TABLE.get(idx),
        SecureHashAlgorithm::Sha512 => PSS_SHA512_TABLE.get(idx),
    }
}

const fn pss_verify_base(hash: SecureHashAlgorithm) -> RsaParameters {
    match hash {
        SecureHashAlgorithm::Sha256 => RSA_PSS_2048_8192_SHA256,
        SecureHashAlgorithm::Sha384 => RSA_PSS_2048_8192_SHA384,
        SecureHashAlgorithm::Sha512 => RSA_PSS_2048_8192_SHA512,
    }
}

const fn oaep_algorithm(hash: SecureHashAlgorithm) -> &'static OaepAlgorithm {
    match hash {
        SecureHashAlgorithm::Sha256 => &OAEP_SHA256_MGF1SHA256,
        SecureHashAlgorithm::Sha384 => &OAEP_SHA384_MGF1SHA384,
        SecureHashAlgorithm::Sha512 => &OAEP_SHA512_MGF1SHA512,
    }
}

const fn pkcs1_sign_encoding(hash: SecureHashAlgorithm) -> &'static RsaSignatureEncoding {
    match hash {
        SecureHashAlgorithm::Sha256 => &RSA_PKCS1_SHA256,
        SecureHashAlgorithm::Sha384 => &RSA_PKCS1_SHA384,
        SecureHashAlgorithm::Sha512 => &RSA_PKCS1_SHA512,
    }
}

const fn pkcs1_verify_params(hash: SecureHashAlgorithm) -> &'static RsaParameters {
    match hash {
        SecureHashAlgorithm::Sha256 => &RSA_PKCS1_2048_8192_SHA256,
        SecureHashAlgorithm::Sha384 => &RSA_PKCS1_2048_8192_SHA384,
        SecureHashAlgorithm::Sha512 => &RSA_PKCS1_2048_8192_SHA512,
    }
}

fn is_canonical_positive_uint(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes[0] != 0
}

fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn der_positive_uint(raw: &[u8], err: CryptoError) -> Result<Vec<u8>, CryptoError> {
    if raw.is_empty() || raw[0] & 0x80 != 0 {
        return Err(err);
    }
    if raw.len() > 1 && raw[0] == 0 && raw[1] & 0x80 == 0 {
        return Err(err);
    }
    let stripped = if raw[0] == 0 { &raw[1..] } else { raw };
    if stripped.is_empty() || stripped[0] == 0 {
        return Err(err);
    }
    Ok(stripped.to_vec())
}

fn parse_rsa_spki(spki: &[u8]) -> Result<RsaPublicComponents, CryptoError> {
    let mut body = key_info::sequence(spki)?;
    if body.tlv(0x30)? != RSA_ALGORITHM {
        return Err(CryptoError::InvalidPublicKey);
    }
    let bits = body.tlv(0x03)?;
    if !body.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    let Some((&0, pkcs1)) = bits.split_first() else {
        return Err(CryptoError::InvalidPublicKey);
    };
    let mut inner = key_info::sequence(pkcs1)?;
    let n = der_positive_uint(inner.tlv(0x02)?, CryptoError::InvalidPublicKey)?;
    let e = der_positive_uint(inner.tlv(0x02)?, CryptoError::InvalidPublicKey)?;
    if !inner.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(RsaPublicComponents { n, e })
}

fn parse_rsa_pkcs8(pkcs8: &[u8]) -> Result<RsaPrivateComponents, CryptoError> {
    let pkcs1 = key_info::private_key_info(pkcs8, RSA_ALGORITHM)?;
    let mut inner = key_info::sequence(pkcs1).map_err(|_| CryptoError::InvalidPrivateKey)?;
    let version = inner
        .tlv(0x02)
        .map_err(|_| CryptoError::InvalidPrivateKey)?;
    if version != [0] {
        return Err(CryptoError::InvalidPrivateKey);
    }
    let next_int = |der: &mut super::Der<'_>| -> Result<Vec<u8>, CryptoError> {
        let raw = der.tlv(0x02).map_err(|_| CryptoError::InvalidPrivateKey)?;
        der_positive_uint(raw, CryptoError::InvalidPrivateKey)
    };
    let modulus = next_int(&mut inner)?;
    let public_exp = next_int(&mut inner)?;
    let private_exp = next_int(&mut inner)?;
    let prime_p = next_int(&mut inner)?;
    let prime_q = next_int(&mut inner)?;
    let dp = next_int(&mut inner)?;
    let dq = next_int(&mut inner)?;
    let qi = next_int(&mut inner)?;
    if !inner.is_empty() {
        return Err(CryptoError::InvalidPrivateKey);
    }
    Ok(RsaPrivateComponents {
        n: modulus,
        e: public_exp,
        d: private_exp,
        p: prime_p,
        q: prime_q,
        dp,
        dq,
        qi,
    })
}

fn encode_rsa_spki(n: &[u8], e: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let n_der = encode_der_positive_uint(n)?;
    let e_der = encode_der_positive_uint(e)?;
    let mut pkcs1_payload = Vec::with_capacity(n_der.len() + e_der.len());
    pkcs1_payload.extend_from_slice(&n_der);
    pkcs1_payload.extend_from_slice(&e_der);
    let pkcs1 = encode_der_tlv(0x30, &pkcs1_payload)?;

    let mut bit_string = Vec::with_capacity(1 + pkcs1.len());
    bit_string.push(0x00);
    bit_string.extend_from_slice(&pkcs1);

    let alg_seq = encode_der_tlv(0x30, RSA_ALGORITHM)?;
    let key_bits = encode_der_tlv(0x03, &bit_string)?;
    let mut spki_payload = Vec::with_capacity(alg_seq.len() + key_bits.len());
    spki_payload.extend_from_slice(&alg_seq);
    spki_payload.extend_from_slice(&key_bits);
    encode_der_tlv(0x30, &spki_payload)
}

fn encode_der_positive_uint(bytes: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if !is_canonical_positive_uint(bytes) {
        return Err(CryptoError::InvalidPublicKey);
    }
    if bytes[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(1 + bytes.len());
        padded.push(0x00);
        padded.extend_from_slice(bytes);
        encode_der_tlv(0x02, &padded)
    } else {
        encode_der_tlv(0x02, bytes)
    }
}

fn encode_der_tlv(tag: u8, payload: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let len = payload.len();
    let mut out = Vec::with_capacity(5 + len);
    out.push(tag);
    if len < 0x80 {
        let low = u8::try_from(len).map_err(|_| CryptoError::InvalidPublicKey)?;
        out.push(low);
    } else if len <= 0xff {
        let low = u8::try_from(len).map_err(|_| CryptoError::InvalidPublicKey)?;
        out.push(0x81);
        out.push(low);
    } else if len <= 0xffff {
        let word = u16::try_from(len).map_err(|_| CryptoError::InvalidPublicKey)?;
        out.push(0x82);
        out.extend_from_slice(&word.to_be_bytes());
    } else if len <= 0xff_ffff {
        let wide = u32::try_from(len).map_err(|_| CryptoError::InvalidPublicKey)?;
        let bytes = wide.to_be_bytes();
        out.push(0x83);
        out.extend_from_slice(&bytes[1..]);
    } else {
        return Err(CryptoError::InvalidPublicKey);
    }
    out.extend_from_slice(payload);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsa_generate_jwk_round_trip_pkcs1_pss_and_oaep_all_hashes() -> Result<(), CryptoError> {
        let generated = RsaPrivateKey::generate(2048, &[0x01, 0x00, 0x01])?;
        let public = generated.public_key()?;
        assert_eq!(public.modulus_bits()?, 2048);
        assert_eq!(public.public_exponent(), &[0x01, 0x00, 0x01]);

        let priv_comp = generated.jwk_components().clone();
        let pub_comp = public.jwk_components().clone();
        assert_eq!(priv_comp.n, pub_comp.n);
        assert_eq!(priv_comp.e, pub_comp.e);

        let reimported_priv = RsaPrivateKey::from_jwk_components(&priv_comp)?;
        let reimported_pub = RsaPublicKey::from_jwk_components(&pub_comp)?;
        assert_eq!(reimported_pub.to_spki(), public.to_spki());

        for hash in [
            SecureHashAlgorithm::Sha256,
            SecureHashAlgorithm::Sha384,
            SecureHashAlgorithm::Sha512,
        ] {
            let sig = reimported_priv.sign_pkcs1_v1_5(hash, b"Aux WebCrypto RSA")?;
            assert_eq!(sig.len(), 256);
            assert!(reimported_pub.verify_pkcs1_v1_5(hash, b"Aux WebCrypto RSA", &sig));
            assert!(!reimported_pub.verify_pkcs1_v1_5(hash, b"Aux WebCrypto RSB", &sig));

            let max_salt = 256 - u32::try_from(hash.output_len()).unwrap_or(64) - 2;
            for salt_len in [0_u32, 16, 32, max_salt] {
                let pss_sig = reimported_priv.sign_pss(hash, salt_len, b"Aux RSA-PSS")?;
                assert_eq!(pss_sig.len(), 256);
                assert!(reimported_pub.verify_pss(hash, salt_len, b"Aux RSA-PSS", &pss_sig));
                assert!(!reimported_pub.verify_pss(
                    hash,
                    salt_len.saturating_add(1),
                    b"Aux RSA-PSS",
                    &pss_sig
                ));
                assert!(!reimported_pub.verify_pss(hash, salt_len, b"Aux RSA-PST", &pss_sig));
            }
            assert_eq!(
                reimported_priv.sign_pss(hash, max_salt + 1, b"Aux RSA-PSS"),
                Err(CryptoError::InvalidRsaPssSaltLength {
                    actual: max_salt + 1,
                    maximum: max_salt,
                })
            );

            let ciphertext = reimported_pub.encrypt_oaep(hash, b"oaep payload", b"ctx")?;
            let opened = reimported_priv.decrypt_oaep(hash, &ciphertext, b"ctx")?;
            assert_eq!(opened, b"oaep payload");
            assert_eq!(
                reimported_priv.decrypt_oaep(hash, &ciphertext, b"wrong"),
                Err(CryptoError::RsaOaepDecryptFailed)
            );
        }

        // Reject leading zero padding and CRT tampering.
        let mut padded_pub = pub_comp.clone();
        padded_pub.n.insert(0, 0);
        assert_eq!(
            RsaPublicKey::from_jwk_components(&padded_pub).err(),
            Some(CryptoError::InvalidPublicKey)
        );

        let mut tampered_priv = priv_comp;
        if let Some(last) = tampered_priv.dp.last_mut() {
            *last ^= 0x01;
        }
        assert_eq!(
            RsaPrivateKey::from_jwk_components(&tampered_priv).err(),
            Some(CryptoError::InvalidPrivateKey)
        );

        // Reject unsupported modulus or public exponent.
        assert_eq!(
            RsaPrivateKey::generate(1024, &[1, 0, 1]).err(),
            Some(CryptoError::InvalidPrivateKey)
        );
        assert_eq!(
            RsaPrivateKey::generate(2048, &[3]).err(),
            Some(CryptoError::InvalidPrivateKey)
        );
        Ok(())
    }
}
