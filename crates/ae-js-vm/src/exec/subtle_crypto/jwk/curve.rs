//! Curve JSON Web Keys. Spec: Web Cryptography Level 2 §§23.7.4–5,
//! 25.3.4–5 and 26.3.3–4, RFC 7518 §6.2 and RFC 8037 §2.

use ae_storage::crypto::{
    CryptoError, EcdsaP256SigningKey, Ed25519SigningKey, X25519PrivateKey, ecdsa_p256_public_point,
    ed25519_point_encoding,
};

use super::{
    Fail, Interp, JsonWebKey, Val, decode, host, reject_named, set_bytes, set_operations, set_str,
    validate_access,
};
use crate::exec::subtle_agree::import_failure;
use crate::exec::subtle_crypto::{CURVE_PRIVATE, CURVE_PUBLIC, Curve, decode_hex, kdf_failure};

impl Curve {
    fn key_type(self) -> &'static str {
        match self {
            Self::P256 => "EC",
            Self::Ed25519 | Self::X25519 => "OKP",
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.4, 25.3.4, 26.3.3.
    /// X25519 does not constrain the optional JOSE algorithm identifier.
    fn accepts_algorithm(self, alg: Option<&str>) -> bool {
        match self {
            Self::P256 => matches!(alg, None | Some("ES256")),
            Self::Ed25519 => matches!(alg, None | Some("Ed25519" | "EdDSA")),
            Self::X25519 => true,
        }
    }
}

/// Spec: RFC 7518 §6.2 and RFC 8037 §2. These curves use 32-byte fields,
/// including leading zeroes. Reject oversized strings before decoding.
fn component<'gc>(vm: &mut Interp<'gc>, encoded: Option<&str>) -> Result<[u8; 32], Fail<'gc>> {
    let Some(text) = encoded.filter(|text| text.len() == 43) else {
        return reject_named(vm, "DataError", "Missing or invalid JWK curve component");
    };
    let bytes = decode(vm, text)?;
    let Ok(component) = bytes.try_into() else {
        return reject_named(vm, "DataError", "Invalid JWK curve component length");
    };
    Ok(component)
}

/// Spec: Web Cryptography Level 2 §§23.7.4, 25.3.4, 26.3.3. Presence
/// of d determines the type. Usages cannot change a public key into a private one.
pub(in crate::exec) fn import_curve<'gc>(
    vm: &mut Interp<'gc>,
    jwk: &JsonWebKey,
    curve: Curve,
    extractable: bool,
    bits: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    if jwk.kty.as_deref() != Some(curve.key_type())
        || jwk.crv.as_deref() != Some(curve.name())
        || !curve.accepts_algorithm(jwk.alg.as_deref())
    {
        return reject_named(
            vm,
            "DataError",
            "JWK key type, curve, or algorithm mismatch",
        );
    }
    let purpose = if curve == Curve::X25519 { "enc" } else { "sig" };
    validate_access(vm, jwk, purpose, extractable, bits)?;
    let x = component(vm, jwk.x.as_deref())?;
    let d = jwk
        .d
        .as_deref()
        .map(|text| component(vm, Some(text)))
        .transpose()?;
    if curve == Curve::P256 {
        let y = component(vm, jwk.y.as_deref())?;
        p256_material(&x, &y, d.as_ref())
    } else {
        okp_material(curve, &x, d.as_ref())
    }
    .map_err(|error| import_failure(vm, error))
}

/// Spec: RFC 7518 §6.2. Convert the public coordinates to SEC 1. The
/// private-key constructor checks the point against the scalar before use.
fn p256_material(x: &[u8; 32], y: &[u8; 32], d: Option<&[u8; 32]>) -> Result<Vec<u8>, CryptoError> {
    let mut point = [0; 65];
    point[0] = 4;
    point[1..33].copy_from_slice(x);
    point[33..].copy_from_slice(y);
    match d {
        Some(scalar) => EcdsaP256SigningKey::from_scalar_and_public(scalar, &point)?.to_pkcs8(),
        None => Ok(ecdsa_p256_public_point(&point)?.to_vec()),
    }
}

/// Spec: RFC 8037 §2 and RFC 7748 §§5–6.1. Any 32-byte X25519 public
/// input is accepted. A zero shared secret is rejected at derivation.
fn okp_material(curve: Curve, x: &[u8; 32], d: Option<&[u8; 32]>) -> Result<Vec<u8>, CryptoError> {
    if let Some(seed) = d {
        if okp_public(curve, seed)? != *x {
            return Err(CryptoError::InvalidPrivateKey);
        }
        return Ok(seed.to_vec());
    }
    if curve == Curve::Ed25519 && !ed25519_point_encoding(x) {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(x.to_vec())
}

fn okp_public(curve: Curve, seed: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    match curve {
        Curve::Ed25519 => Ok(Ed25519SigningKey::from_seed(seed)?.public_key_bytes()),
        Curve::X25519 => X25519PrivateKey::from_bytes(seed)?.public_key_bytes(),
        Curve::P256 => Err(CryptoError::InvalidPrivateKey),
    }
}

/// Spec: Web Cryptography Level 2 §§23.7.5, 25.3.5, 26.3.4. Called after
/// checking extractability against the internal CryptoKey flags.
pub(in crate::exec) fn export_curve<'gc>(
    vm: &mut Interp<'gc>,
    curve: Curve,
    func_id: u32,
    usages: u32,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let private = match func_id {
        CURVE_PUBLIC => false,
        CURVE_PRIVATE => true,
        _ => return Err(host("Invalid curve key type")),
    };
    let bytes = decode_hex(text).map_err(host)?;
    let jwk = vm.new_object()?;
    if curve == Curve::Ed25519 {
        set_str(vm, jwk, "alg", "Ed25519")?;
    }
    set_str(vm, jwk, "crv", curve.name())?;
    let public = if !private {
        bytes
    } else if curve == Curve::P256 {
        let key =
            EcdsaP256SigningKey::from_pkcs8(&bytes).map_err(|error| kdf_failure(vm, error))?;
        let d = key
            .private_scalar_bytes()
            .map_err(|error| kdf_failure(vm, error))?;
        set_bytes(vm, jwk, "d", &d)?;
        key.public_key_bytes()
            .map_err(|error| kdf_failure(vm, error))?
            .to_vec()
    } else {
        let seed: &[u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| host("Invalid OKP seed"))?;
        set_bytes(vm, jwk, "d", seed)?;
        okp_public(curve, seed)
            .map_err(|error| kdf_failure(vm, error))?
            .to_vec()
    };
    vm.create_data_str(jwk, "ext", Val::bool(true))?;
    set_operations(vm, jwk, usages)?;
    set_str(vm, jwk, "kty", curve.key_type())?;
    if curve == Curve::P256 {
        let point: &[u8; 65] = public
            .as_slice()
            .try_into()
            .map_err(|_| host("Invalid P-256 point"))?;
        set_bytes(vm, jwk, "x", &point[1..33])?;
        set_bytes(vm, jwk, "y", &point[33..])?;
    } else {
        set_bytes(vm, jwk, "x", &public)?;
    }
    Ok(jwk)
}

#[cfg(test)]
mod tests;
