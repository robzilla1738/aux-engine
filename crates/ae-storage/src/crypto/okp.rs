//! Ed25519 and X25519 key containers. Spec: RFC 8410 §§3, 4, 7 and RFC 5208 §5.

use super::key_info::{private_key_info, sequence};
use super::{CryptoError, Der};

/// RFC 8410 algorithm identifiers with absent parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OkpAlgorithm {
    /// Edwards signing keys (1.3.101.112).
    Ed25519,
    /// Montgomery key agreement (1.3.101.110).
    X25519,
}

impl OkpAlgorithm {
    fn identifier(self) -> [u8; 5] {
        let arc = match self {
            Self::Ed25519 => 112,
            Self::X25519 => 110,
        };
        [0x06, 0x03, 0x2b, 0x65, arc]
    }

    /// Spec: RFC 8410 §4. The BIT STRING contains exactly 256 bits.
    #[must_use]
    pub fn encode_spki(self, public: &[u8; 32]) -> Vec<u8> {
        let mut der = Vec::with_capacity(44);
        der.extend([0x30, 42, 0x30, 5]);
        der.extend(self.identifier());
        der.extend([0x03, 33, 0]);
        der.extend(public);
        der
    }

    /// Decodes the public bytes in an RFC 8410 §4 `SubjectPublicKeyInfo`.
    /// Ed25519 point and X25519 shared-secret checks occur at use.
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPublicKey`] on a wrong OID, parameters,
    /// malformed DER, incorrect bit length or trailing data.
    pub fn decode_spki(self, bytes: &[u8]) -> Result<[u8; 32], CryptoError> {
        let mut body = sequence(bytes)?;
        if body.tlv(0x30)? != self.identifier() {
            return Err(CryptoError::InvalidPublicKey);
        }
        let bits = body.tlv(0x03)?;
        let Some((&0, public)) = bits.split_first() else {
            return Err(CryptoError::InvalidPublicKey);
        };
        if !body.is_empty() {
            return Err(CryptoError::InvalidPublicKey);
        }
        public.try_into().map_err(|_| CryptoError::InvalidPublicKey)
    }

    /// Spec: RFC 5208 §5 and RFC 8410 §7. The outer privateKey field
    /// contains a DER-encoded `CurvePrivateKey` OCTET STRING.
    #[must_use]
    pub fn encode_pkcs8(self, seed: &[u8; 32]) -> Vec<u8> {
        let mut der = Vec::with_capacity(48);
        der.extend([0x30, 46, 0x02, 1, 0, 0x30, 5]);
        der.extend(self.identifier());
        der.extend([0x04, 34, 0x04, 32]);
        der.extend(seed);
        der
    }

    /// Decodes the seed in a `WebCrypto` `PrivateKeyInfo` (RFC 5208 §5).
    ///
    /// # Errors
    /// Returns [`CryptoError::InvalidPrivateKey`] for a wrong algorithm,
    /// version, parameters, malformed DER or incorrectly wrapped seed.
    pub fn decode_pkcs8(self, bytes: &[u8]) -> Result<[u8; 32], CryptoError> {
        self.private_seed(bytes)
            .map_err(|_| CryptoError::InvalidPrivateKey)
    }

    fn private_seed(self, bytes: &[u8]) -> Result<[u8; 32], CryptoError> {
        let mut inner = Der::new(private_key_info(bytes, &self.identifier())?);
        let seed = inner.tlv(0x04)?;
        if !inner.is_empty() {
            return Err(CryptoError::InvalidPrivateKey);
        }
        seed.try_into().map_err(|_| CryptoError::InvalidPrivateKey)
    }
}
