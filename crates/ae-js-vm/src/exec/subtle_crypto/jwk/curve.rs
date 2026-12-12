//! Curve JSON Web Keys. Spec: Web Cryptography Level 2 §§23.7.4–5,
//! 24.5.4–5, 25.3.4–5, and 26.3.3–4, RFC 7518 §6.2, and RFC 8037 §2.

use ae_storage::crypto::{
    CryptoError, EcCurve, EcSigningKey, EcdhPrivateKey, Ed25519SigningKey, X25519PrivateKey,
    ec_public_point_from_raw, ed25519_point_encoding,
};

use super::{
    Fail, Interp, JsonWebKey, Val, decode, host, reject_named, set_bytes, set_operations, set_str,
    validate_access,
};
use crate::exec::subtle_agree::import_failure;
use crate::exec::subtle_crypto::{
    CURVE_PRIVATE, CURVE_PUBLIC, Curve, decode_ec_slot, decode_hex, kdf_failure,
};

impl Curve {
    const fn key_type(self) -> &'static str {
        match self {
            Self::Ecdsa(_) | Self::Ecdh(_) => "EC",
            Self::Ed25519 | Self::X25519 => "OKP",
        }
    }

    const fn jwk_purpose(self) -> &'static str {
        match self {
            Self::X25519 | Self::Ecdh(_) => "enc",
            Self::Ed25519 | Self::Ecdsa(_) => "sig",
        }
    }

    /// Fixed byte width and unpadded base64url character width of field
    /// coordinates (`x`, `y`) and private scalars (`d`).
    const fn component_widths(self) -> (usize, usize) {
        match self {
            Self::Ed25519
            | Self::X25519
            | Self::Ecdsa(EcCurve::P256)
            | Self::Ecdh(EcCurve::P256) => (32, 43),
            Self::Ecdsa(EcCurve::P384) | Self::Ecdh(EcCurve::P384) => (48, 64),
            Self::Ecdsa(EcCurve::P521) | Self::Ecdh(EcCurve::P521) => (66, 88),
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.4, 24.5.4, 25.3.4, 26.3.3.
    /// `ECDH` and `X25519` do not constrain the optional JOSE `alg` field.
    fn accepts_algorithm(self, alg: Option<&str>) -> bool {
        match self {
            Self::Ecdsa(EcCurve::P256) => matches!(alg, None | Some("ES256")),
            Self::Ecdsa(EcCurve::P384) => matches!(alg, None | Some("ES384")),
            Self::Ecdsa(EcCurve::P521) => matches!(alg, None | Some("ES512")),
            Self::Ed25519 => matches!(alg, None | Some("Ed25519" | "EdDSA")),
            Self::Ecdh(_) | Self::X25519 => true,
        }
    }
}

/// Spec: RFC 7518 §6.2 and RFC 8037 §2. Coordinates and private scalars use
/// fixed-width big-endian byte strings, including leading zero bytes.
fn component<'gc>(
    vm: &mut Interp<'gc>,
    encoded: Option<&str>,
    byte_len: usize,
    char_len: usize,
) -> Result<Vec<u8>, Fail<'gc>> {
    let Some(text) = encoded.filter(|text| text.len() == char_len) else {
        return reject_named(vm, "DataError", "Missing or invalid JWK curve component");
    };
    let bytes = decode(vm, text)?;
    if bytes.len() != byte_len {
        return reject_named(vm, "DataError", "Invalid JWK curve component length");
    }
    Ok(bytes)
}

/// Spec: Web Cryptography Level 2 §§23.7.4, 24.5.4, 25.3.4, 26.3.3. Presence
/// of `d` determines the type before usage validation.
pub(in crate::exec) fn import_curve<'gc>(
    vm: &mut Interp<'gc>,
    jwk: &JsonWebKey,
    curve: Curve,
    extractable: bool,
    bits: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    if jwk.kty.as_deref() != Some(curve.key_type())
        || jwk.crv.as_deref() != Some(curve.curve_name())
        || !curve.accepts_algorithm(jwk.alg.as_deref())
    {
        return reject_named(
            vm,
            "DataError",
            "JWK key type, curve, or algorithm mismatch",
        );
    }
    validate_access(vm, jwk, curve.jwk_purpose(), extractable, bits)?;
    let (byte_len, char_len) = curve.component_widths();
    let x = component(vm, jwk.x.as_deref(), byte_len, char_len)?;
    let d = jwk
        .d
        .as_deref()
        .map(|text| component(vm, Some(text), byte_len, char_len))
        .transpose()?;
    if let Some(ec) = curve.ec_curve() {
        let y = component(vm, jwk.y.as_deref(), byte_len, char_len)?;
        ec_material(curve, ec, &x, &y, d.as_deref())
    } else {
        okp_material(curve, &x, d.as_deref())
    }
    .map_err(|error| import_failure(vm, error))
}

/// Spec: RFC 7518 §6.2. Convert `(x, y)` to SEC 1 uncompressed `04 || x || y`
/// and verify curve membership (plus `d * G == (x, y)` for private keys).
fn ec_material(
    curve: Curve,
    ec: EcCurve,
    x: &[u8],
    y: &[u8],
    d: Option<&[u8]>,
) -> Result<Vec<u8>, CryptoError> {
    let mut point = Vec::with_capacity(ec.uncompressed_point_len());
    point.push(0x04);
    point.extend_from_slice(x);
    point.extend_from_slice(y);
    match (curve, d) {
        (Curve::Ecdsa(_), Some(scalar)) => {
            Ok(EcSigningKey::from_scalar_and_public(ec, scalar, &point)?
                .to_pkcs8()
                .to_vec())
        }
        (Curve::Ecdh(_), Some(scalar)) => {
            Ok(EcdhPrivateKey::from_scalar_and_public(ec, scalar, &point)?
                .to_pkcs8()
                .to_vec())
        }
        (Curve::Ecdsa(_) | Curve::Ecdh(_), None) => ec_public_point_from_raw(ec, &point),
        (Curve::Ed25519 | Curve::X25519, _) => Err(CryptoError::Internal),
    }
}

/// Spec: RFC 8037 §2 and RFC 7748 §§5–6.1.
fn okp_material(curve: Curve, x: &[u8], d: Option<&[u8]>) -> Result<Vec<u8>, CryptoError> {
    let x_arr: &[u8; 32] = x.try_into().map_err(|_| CryptoError::InvalidPublicKey)?;
    if let Some(seed_slice) = d {
        let seed: &[u8; 32] = seed_slice
            .try_into()
            .map_err(|_| CryptoError::InvalidPrivateKey)?;
        if okp_public(curve, seed)? != *x_arr {
            return Err(CryptoError::InvalidPrivateKey);
        }
        return Ok(seed.to_vec());
    }
    if curve == Curve::Ed25519 && !ed25519_point_encoding(x_arr) {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(x_arr.to_vec())
}

fn okp_public(curve: Curve, seed: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    match curve {
        Curve::Ed25519 => Ok(Ed25519SigningKey::from_seed(seed)?.public_key_bytes()),
        Curve::X25519 => X25519PrivateKey::from_bytes(seed)?.public_key_bytes(),
        Curve::Ecdsa(_) | Curve::Ecdh(_) => Err(CryptoError::InvalidPrivateKey),
    }
}

/// Spec: Web Cryptography Level 2 §§23.7.5, 24.5.5, 25.3.5, 26.3.4.
pub(in crate::exec) fn export_curve<'gc>(
    vm: &mut Interp<'gc>,
    curve: Curve,
    func_id: u32,
    usages: u32,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bytes = decode_hex(text).map_err(host)?;
    let jwk = vm.new_object()?;
    if curve == Curve::Ed25519 {
        set_str(vm, jwk, "alg", "Ed25519")?;
    }
    set_str(vm, jwk, "crv", curve.curve_name())?;
    vm.create_data_str(jwk, "ext", Val::bool(true))?;
    set_operations(vm, jwk, usages)?;
    set_str(vm, jwk, "kty", curve.key_type())?;

    if let Some(ec) = curve.ec_curve() {
        let (private, stored_ec) = decode_ec_slot(func_id).map_err(host)?;
        if stored_ec != ec {
            return Err(host("EC curve slot mismatch"));
        }
        let point = export_ec_fields(vm, jwk, curve, ec, private, &bytes)?;
        let width = ec.scalar_len();
        if point.len() != ec.uncompressed_point_len() || point.first() != Some(&0x04) {
            return Err(host("Invalid EC uncompressed point"));
        }
        set_bytes(vm, jwk, "x", &point[1..=width])?;
        set_bytes(vm, jwk, "y", &point[1 + width..])?;
        return Ok(jwk);
    }

    let private = match func_id {
        CURVE_PUBLIC => false,
        CURVE_PRIVATE => true,
        _ => return Err(host("Invalid OKP key type")),
    };
    let public = if !private {
        bytes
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
    set_bytes(vm, jwk, "x", &public)?;
    Ok(jwk)
}

fn export_ec_fields<'gc>(
    vm: &mut Interp<'gc>,
    jwk: Val<'gc>,
    curve: Curve,
    ec: EcCurve,
    private: bool,
    bytes: &[u8],
) -> Result<Vec<u8>, Fail<'gc>> {
    if !private {
        return Ok(bytes.to_vec());
    }
    match curve {
        Curve::Ecdsa(_) => {
            let key = EcSigningKey::from_pkcs8(ec, bytes).map_err(|e| kdf_failure(vm, e))?;
            let d = key.private_scalar_bytes().map_err(|e| kdf_failure(vm, e))?;
            set_bytes(vm, jwk, "d", &d)?;
            Ok(key.public_key_bytes().to_vec())
        }
        Curve::Ecdh(_) => {
            let key = EcdhPrivateKey::from_pkcs8(ec, bytes).map_err(|e| kdf_failure(vm, e))?;
            let d = key.private_scalar_bytes().map_err(|e| kdf_failure(vm, e))?;
            set_bytes(vm, jwk, "d", &d)?;
            key.public_key_bytes().map_err(|e| kdf_failure(vm, e))
        }
        Curve::Ed25519 | Curve::X25519 => Err(host("Expected EC curve")),
    }
}

#[cfg(test)]
mod tests;
