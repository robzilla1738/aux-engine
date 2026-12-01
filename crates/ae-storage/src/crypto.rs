//! SHA-256, HMAC-SHA-256, and AES-GCM.
//!
//! Spec: Web Cryptography API, limited to the algorithms `aws-lc-rs` already
//! provides in this workspace. AES-GCM accepts 128, 192, and 256-bit keys,
//! a 12-byte IV, and a 128-bit tag. Any other tag length or IV length is an
//! error. The IV is not hashed or shortened, and the tag is not truncated.
//! Nonce uniqueness for a key is the caller's job.
//!
//! This is not a WPT run and it does not claim a throughput win.

use std::fmt;

use aws_lc_rs::aead::{
    self, AES_128_GCM, AES_192_GCM, AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey,
};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::hmac::{self, HMAC_SHA256};

/// Failure of a `WebCrypto` operation in this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// Key length is not 16, 24, or 32 bytes.
    InvalidKeyLength,
    /// IV length is not 12 bytes.
    InvalidIv,
    /// Tag length is not 128 bits. Shorter tags are not produced.
    UnsupportedTagLength,
    /// AES-GCM authentication failed, or the ciphertext was shorter than the tag.
    DecryptFailed,
    /// HMAC verification failed.
    MacMismatch,
    /// The underlying implementation rejected a well-formed request.
    Internal,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKeyLength => {
                formatter.write_str("AES-GCM key must be 16, 24, or 32 bytes")
            }
            Self::InvalidIv => formatter.write_str("AES-GCM IV must be 12 bytes"),
            Self::UnsupportedTagLength => formatter.write_str("AES-GCM tag must be 128 bits"),
            Self::DecryptFailed => formatter.write_str("AES-GCM authentication failed"),
            Self::MacMismatch => formatter.write_str("HMAC-SHA-256 verification failed"),
            Self::Internal => formatter.write_str("crypto implementation failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// SHA-256 digest of `data`.
///
/// # Errors
/// Returns [`CryptoError::Internal`] if the implementation does not return 32 bytes.
#[must_use = "the digest is the result of the hash"]
pub fn sha256(data: &[u8]) -> Result<[u8; 32], CryptoError> {
    let digest = digest(&SHA256, data);
    <[u8; 32]>::try_from(digest.as_ref()).map_err(|_| CryptoError::Internal)
}

/// HMAC-SHA-256 of `data` under `key`.
///
/// An empty key is padded as in RFC 2104. It is not rejected.
///
/// # Errors
/// Returns [`CryptoError::Internal`] if the tag is not 32 bytes.
pub fn hmac_sha256_sign(key: &[u8], data: &[u8]) -> Result<[u8; 32], CryptoError> {
    let hmac_key = hmac::Key::new(HMAC_SHA256, key);
    let tag = hmac::sign(&hmac_key, data);
    <[u8; 32]>::try_from(tag.as_ref()).map_err(|_| CryptoError::Internal)
}

/// Checks an HMAC-SHA-256 tag.
///
/// # Errors
/// Returns [`CryptoError::MacMismatch`] when the tag does not match.
/// Returns [`CryptoError::Internal`] if signing itself fails.
pub fn hmac_sha256_verify(key: &[u8], data: &[u8], tag: &[u8]) -> Result<(), CryptoError> {
    let hmac_key = hmac::Key::new(HMAC_SHA256, key);
    hmac::verify(&hmac_key, data, tag).map_err(|_| CryptoError::MacMismatch)
}

/// Encrypts `plaintext` and appends the 16-byte tag.
///
/// `aad` is authenticated and is not encrypted. Output is ciphertext followed
/// by the tag.
///
/// # Errors
/// Returns [`CryptoError::UnsupportedTagLength`], [`CryptoError::InvalidIv`],
/// [`CryptoError::InvalidKeyLength`], or [`CryptoError::Internal`].
pub fn aes_gcm_seal(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    plaintext: &[u8],
    tag_bits: u32,
) -> Result<Vec<u8>, CryptoError> {
    let (cipher, nonce) = aead_key(key, iv, tag_bits)?;
    let mut out = plaintext.to_vec();
    cipher
        .seal_in_place_append_tag(nonce, Aad::from(aad), &mut out)
        .map_err(|_| CryptoError::Internal)?;
    Ok(out)
}

/// Decrypts ciphertext-then-tag produced by [`aes_gcm_seal`].
///
/// A ciphertext shorter than 16 bytes fails. It is not treated as a short
/// plaintext.
///
/// # Errors
/// Returns [`CryptoError::DecryptFailed`] when the tag does not match, plus
/// the parameter errors of [`aes_gcm_seal`].
pub fn aes_gcm_open(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
    tag_bits: u32,
) -> Result<Vec<u8>, CryptoError> {
    let (cipher, nonce) = aead_key(key, iv, tag_bits)?;
    if ciphertext_and_tag.len() < aead::MAX_TAG_LEN {
        return Err(CryptoError::DecryptFailed);
    }
    let mut buffer = ciphertext_and_tag.to_vec();
    let plain = cipher
        .open_in_place(nonce, Aad::from(aad), &mut buffer)
        .map_err(|_| CryptoError::DecryptFailed)?;
    Ok(plain.to_vec())
}

fn aead_key(key: &[u8], iv: &[u8], tag_bits: u32) -> Result<(LessSafeKey, Nonce), CryptoError> {
    if tag_bits != 128 {
        return Err(CryptoError::UnsupportedTagLength);
    }
    if iv.len() != aead::NONCE_LEN {
        return Err(CryptoError::InvalidIv);
    }
    let algorithm = match key.len() {
        16 => &AES_128_GCM,
        24 => &AES_192_GCM,
        32 => &AES_256_GCM,
        _ => return Err(CryptoError::InvalidKeyLength),
    };
    let unbound = UnboundKey::new(algorithm, key).map_err(|_| CryptoError::InvalidKeyLength)?;
    let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| CryptoError::InvalidIv)?;
    Ok((LessSafeKey::new(unbound), nonce))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(input: &str) -> Result<Vec<u8>, CryptoError> {
        if !input.len().is_multiple_of(2) {
            return Err(CryptoError::Internal);
        }
        let mut out = Vec::new();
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
            b'0'..=b'9' => byte.checked_sub(b'0').ok_or(CryptoError::Internal),
            b'a'..=b'f' => byte
                .checked_sub(b'a')
                .and_then(|value| value.checked_add(10))
                .ok_or(CryptoError::Internal),
            _ => Err(CryptoError::Internal),
        }
    }

    #[test]
    fn sha256_matches_empty_and_abc() -> Result<(), CryptoError> {
        let empty = hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")?;
        let abc = hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")?;
        assert_eq!(sha256(b"")?.as_slice(), empty.as_slice());
        assert_eq!(sha256(b"abc")?.as_slice(), abc.as_slice());
        Ok(())
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_case_1() -> Result<(), CryptoError> {
        let key = [0x0b_u8; 20];
        let expected = hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")?;
        let tag = hmac_sha256_sign(&key, b"Hi There")?;
        assert_eq!(tag.as_slice(), expected.as_slice());
        hmac_sha256_verify(&key, b"Hi There", &tag)?;
        let mut wrong = tag;
        wrong[0] ^= 0x01;
        assert!(matches!(
            hmac_sha256_verify(&key, b"Hi There", &wrong),
            Err(CryptoError::MacMismatch)
        ));
        let empty = hmac_sha256_sign(b"", b"")?;
        hmac_sha256_verify(b"", b"", &empty)?;
        Ok(())
    }

    #[test]
    fn aes_128_gcm_matches_nist_empty_aad_and_rejects_truncation() -> Result<(), CryptoError> {
        let key = [0_u8; 16];
        let iv = [0_u8; 12];
        let plaintext = [0_u8; 16];
        let expected = hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf")?;
        let sealed = aes_gcm_seal(&key, &iv, b"", &plaintext, 128)?;
        assert_eq!(sealed, expected);
        assert_eq!(aes_gcm_open(&key, &iv, b"", &sealed, 128)?, plaintext);

        let empty_plain = aes_gcm_seal(&key, &iv, b"", b"", 128)?;
        let empty_tag = hex("58e2fccefa7e3061367f1d57a4e7455a")?;
        assert_eq!(empty_plain, empty_tag);
        assert_eq!(aes_gcm_open(&key, &iv, b"", &empty_plain, 128)?, b"");

        assert!(matches!(
            aes_gcm_seal(&key, &iv, b"", &plaintext, 96),
            Err(CryptoError::UnsupportedTagLength)
        ));
        assert!(matches!(
            aes_gcm_seal(&key, &[0_u8; 8], b"", &plaintext, 128),
            Err(CryptoError::InvalidIv)
        ));
        assert!(matches!(
            aes_gcm_seal(&[0_u8; 15], &iv, b"", &plaintext, 128),
            Err(CryptoError::InvalidKeyLength)
        ));
        assert!(matches!(
            aes_gcm_open(&key, &iv, b"", &[0_u8; 10], 128),
            Err(CryptoError::DecryptFailed)
        ));
        let mut tampered = sealed;
        let last = tampered.last_mut().ok_or(CryptoError::Internal)?;
        *last ^= 0x01;
        assert!(matches!(
            aes_gcm_open(&key, &iv, b"", &tampered, 128),
            Err(CryptoError::DecryptFailed)
        ));

        let key256 = [9_u8; 32];
        let aad = b"associated";
        let message = b"round trip";
        let sealed256 = aes_gcm_seal(&key256, &iv, aad, message, 128)?;
        assert_eq!(aes_gcm_open(&key256, &iv, aad, &sealed256, 128)?, message);
        assert!(matches!(
            aes_gcm_open(&key256, &iv, b"other", &sealed256, 128),
            Err(CryptoError::DecryptFailed)
        ));
        Ok(())
    }
}
