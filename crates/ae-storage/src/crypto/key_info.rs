//! Exact DER envelopes for Web Cryptography Level 2 §§23.7.4, 25.3.4,
//! 26.3.3. Key material and point validation remain with the crypto provider.

use super::{CryptoError, Der};

/// Spec: RFC 5480 §§2.1.1, 2.1.1.1. The two DER OIDs are id-ecPublicKey
/// (1.2.840.10045.2.1) and secp256r1 (1.2.840.10045.3.1.7).
pub(super) const P256_ALGORITHM: &[u8] = &[
    0x06, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 0x06, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7,
];

/// Spec: RFC 5208 §5. Require a complete v1 `PrivateKeyInfo`, including
/// the expected algorithm and its parameters, before decoding the inner key.
pub(super) fn private_key_info<'a>(
    bytes: &'a [u8],
    identifier: &[u8],
) -> Result<&'a [u8], CryptoError> {
    let mut body = sequence(bytes)?;
    if body.tlv(0x02)? != [0] || body.tlv(0x30)? != identifier {
        return Err(CryptoError::InvalidPrivateKey);
    }
    let key = body.tlv(0x04)?;
    if !body.is_empty() {
        check_attributes(body.tlv(0xa0)?)?;
    }
    if !body.is_empty() {
        return Err(CryptoError::InvalidPrivateKey);
    }
    Ok(key)
}

/// Spec: RFC 5915 §3. Both optional fields are explicit. The named curve
/// inside an `ECPrivateKey` must agree with its outer algorithm identifier.
pub(super) fn check_p256_private(bytes: &[u8]) -> Result<(), CryptoError> {
    let mut key = sequence(private_key_info(bytes, P256_ALGORITHM)?)?;
    if key.tlv(0x02)? != [1] || key.tlv(0x04)?.len() != 32 {
        return Err(CryptoError::InvalidPrivateKey);
    }
    if key.rest.first() == Some(&0xa0) && key.tlv(0xa0)? != &P256_ALGORITHM[9..] {
        return Err(CryptoError::InvalidPrivateKey);
    }
    if key.rest.first() == Some(&0xa1) {
        let mut public = Der::new(key.tlv(0xa1)?);
        let bits = public.tlv(0x03)?;
        if !public.is_empty()
            || !matches!(bits, [0, 4, ..] if bits.len() == 66)
                && !matches!(bits, [0, 2 | 3, ..] if bits.len() == 34)
        {
            return Err(CryptoError::InvalidPrivateKey);
        }
    }
    if !key.is_empty() {
        return Err(CryptoError::InvalidPrivateKey);
    }
    Ok(())
}

pub(super) fn sequence(bytes: &[u8]) -> Result<Der<'_>, CryptoError> {
    let mut outer = Der::new(bytes);
    let body = outer.tlv(0x30)?;
    if !outer.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(Der::new(body))
}

/// Spec: RFC 5208 §5, X.690 §11.6. Attributes have no bearing on `CryptoKey`
/// permissions. Validate the implicit SET OF Attribute and the encoded
/// attribute values in DER order before dropping the metadata.
fn check_attributes(bytes: &[u8]) -> Result<(), CryptoError> {
    let mut attributes = Der::new(bytes);
    let mut previous = &[][..];
    while !attributes.is_empty() {
        let before = attributes.rest;
        let mut attribute = Der::new(attributes.tlv(0x30)?);
        let encoded = &before[..before.len() - attributes.rest.len()];
        if previous > encoded {
            return Err(CryptoError::InvalidPrivateKey);
        }
        previous = encoded;
        let oid = attribute.tlv(0x06)?;
        if oid.is_empty()
            || oid[0] == 0x80
            || oid.last().is_some_and(|byte| byte & 0x80 != 0)
            || oid
                .windows(2)
                .any(|pair| pair[0] & 0x80 == 0 && pair[1] == 0x80)
        {
            return Err(CryptoError::InvalidPrivateKey);
        }
        let mut values = Der::new(attribute.tlv(0x31)?);
        if !attribute.is_empty() || values.is_empty() {
            return Err(CryptoError::InvalidPrivateKey);
        }
        let mut previous_value = &[][..];
        while let Some(&tag) = values.rest.first() {
            if tag == 0 || tag & 0x1f == 0x1f {
                return Err(CryptoError::InvalidPrivateKey);
            }
            let before_value = values.rest;
            values.tlv(tag)?;
            let encoded_value = &before_value[..before_value.len() - values.rest.len()];
            if previous_value > encoded_value {
                return Err(CryptoError::InvalidPrivateKey);
            }
            previous_value = encoded_value;
        }
    }
    Ok(())
}
