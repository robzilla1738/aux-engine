//! `deriveKey`, `X25519`, `ECDH` (`P-256`/`P-384`/`P-521`), `ECDSA`
//! (`P-256`/`P-384`/`P-521` × `SHA-256`/`SHA-384`/`SHA-512`), and asymmetric
//! key export dispatch on `crypto.subtle`.

use ae_storage::crypto::{
    CryptoError, EcCurve, EcSigningKey, EcdhPrivateKey, SecureHashAlgorithm, X25519PrivateKey,
    ecdsa_verify, hkdf_derive, pbkdf2_derive,
};

use super::subtle_crypto::{
    CURVE_PRIVATE, CURVE_PUBLIC, Curve, KeyCut, KeyFormat, RsaScheme, USE_DERIVE_BITS,
    USE_DERIVE_KEY, USE_SIGN, USE_VERIFY, aes_algorithm, aes_generation_length, algorithm_name,
    buffer_source, decode_ec_slot, decode_hex, derivation_hash, hmac_bit_length,
    hmac_hash_parameter, kdf_byte_length, kdf_failure, load_branded_key_id, load_derivation_key,
    new_aes_key, new_array_buffer, new_hmac_key, pbkdf2_iterations, reject_named,
    require_extractable, required_bytes, secret_usages, take_key_material,
};
use super::{Fail, Interp, Val, host};

const X25519_BITS: u32 = 256;

enum DerivedKind {
    Aes(&'static str),
    Hmac(SecureHashAlgorithm),
}

struct DerivedSpec {
    kind: DerivedKind,
    bits: u32,
}

/// Spec: Web Cryptography API Level 2 §23.7.1 (`ECDSA` sign across `P-256`,
/// `P-384`, `P-521` and `SHA-256`, `SHA-384`, `SHA-512`).
pub(super) fn sign_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let hash = ecdsa_hash(vm, algorithm)?;
    let (curve, pkcs8) = load_ec_key(vm, key, "ECDSA", true, USE_SIGN, "sign")?;
    let message = require_bytes(vm, data, "sign")?;
    let signing =
        EcSigningKey::from_pkcs8(curve, &pkcs8).map_err(|error| kdf_failure(vm, error))?;
    let signature = signing
        .sign(hash, &message)
        .map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::from_cell(new_array_buffer(vm, signature)?))
}

/// Spec: Web Cryptography API Level 2 §23.7.2 (`ECDSA` verify across `P-256`,
/// `P-384`, `P-521` and `SHA-256`, `SHA-384`, `SHA-512`).
pub(super) fn verify_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let hash = ecdsa_hash(vm, algorithm)?;
    let (curve, public) = load_ec_key(vm, key, "ECDSA", false, USE_VERIFY, "verify")?;
    let signature = require_bytes(vm, signature, "verify")?;
    let message = require_bytes(vm, data, "verify")?;
    Ok(Val::bool(ecdsa_verify(
        curve, hash, &public, &message, &signature,
    )))
}

/// Spec: Web Cryptography API Level 2 §26.3.1 (`X25519` `deriveBits`).
pub(super) fn derive_x25519_bits<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = agreement_length(vm, length, X25519_BITS)?;
    let bytes = x25519_material(vm, algorithm, key, bits, USE_DERIVE_BITS)?;
    Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
}

/// Spec: Web Cryptography API Level 2 §24.5.1 (`ECDH` `deriveBits`).
pub(super) fn derive_ecdh_bits<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let requested = optional_derive_bits_length(vm, length)?;
    let bytes = ecdh_material(vm, algorithm, key, requested, USE_DERIVE_BITS)?;
    Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
}

pub(super) fn derive_key<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    base_key: Val<'gc>,
    derived: Val<'gc>,
    extractable: Val<'gc>,
    usages: &[String],
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    let derived_name = algorithm_name(vm, derived)?;
    let spec = derived_spec(vm, derived, &derived_name)?;
    let material = match name.to_ascii_lowercase().as_str() {
        "hkdf" => hkdf_material(vm, algorithm, base_key, spec.bits)?,
        "pbkdf2" => pbkdf2_material(vm, algorithm, base_key, spec.bits)?,
        "x25519" => x25519_material(vm, algorithm, base_key, spec.bits, USE_DERIVE_KEY)?,
        "ecdh" => ecdh_material(vm, algorithm, base_key, Some(spec.bits), USE_DERIVE_KEY)?,
        _ => {
            return reject_named(vm, "NotSupportedError", "Unrecognized derivation algorithm");
        }
    };
    let extractable = vm.to_boolean(extractable)?;
    install_derived(vm, &material, spec, extractable, usages)
}

pub(super) fn export_asymmetric<'gc>(
    vm: &mut Interp<'gc>,
    format: KeyFormat,
    key: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    let (name, func_id, usages, text) = load_branded_key_id(vm, key)?;
    require_extractable(vm, usages)?;
    let exported = match name.as_str() {
        "Ed25519" => Curve::Ed25519.export(vm, format, func_id, usages, &text)?,
        "X25519" => Curve::X25519.export(vm, format, func_id, usages, &text)?,
        "ECDSA" => {
            let (_, ec) = decode_ec_slot(func_id).map_err(host)?;
            Curve::Ecdsa(ec).export(vm, format, func_id, usages, &text)?
        }
        "ECDH" => {
            let (_, ec) = decode_ec_slot(func_id).map_err(host)?;
            Curve::Ecdh(ec).export(vm, format, func_id, usages, &text)?
        }
        "RSA-OAEP" => RsaScheme::RsaOaep.export(vm, format, func_id, usages, &text)?,
        "RSASSA-PKCS1-v1_5" => {
            RsaScheme::RsassaPkcs1v1_5.export(vm, format, func_id, usages, &text)?
        }
        "RSA-PSS" => RsaScheme::RsaPss.export(vm, format, func_id, usages, &text)?,
        _ => return Ok(None),
    };
    Ok(Some(exported))
}

fn derived_spec<'gc>(
    vm: &mut Interp<'gc>,
    derived: Val<'gc>,
    name: &str,
) -> Result<DerivedSpec, Fail<'gc>> {
    if let Some(canonical) = aes_algorithm(name) {
        let bits = aes_generation_length(vm, derived)?;
        return Ok(DerivedSpec {
            kind: DerivedKind::Aes(canonical),
            bits,
        });
    }
    if name.eq_ignore_ascii_case("HMAC") {
        let hash = hmac_hash_parameter(vm, derived)?;
        let bits = hmac_bit_length(vm, derived, hash)?;
        if bits == 0 {
            return Err(vm.type_error("Derived HMAC length must be positive"));
        }
        return Ok(DerivedSpec {
            kind: DerivedKind::Hmac(hash),
            bits,
        });
    }
    reject_named(
        vm,
        "NotSupportedError",
        "deriveKey cannot produce this key type",
    )
}

fn hkdf_material<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    bits: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    let loaded = load_derivation_key(vm, key, "HKDF", USE_DERIVE_KEY, "deriveKey")?;
    let hash = derivation_hash(vm, algorithm, "HKDF")?;
    let salt = required_bytes(vm, algorithm, "salt", "HKDF")?;
    let info = required_bytes(vm, algorithm, "info", "HKDF")?;
    fill_kdf(vm, bits, |out| {
        hkdf_derive(hash, &salt, &loaded, &info, out)
    })
}

fn pbkdf2_material<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    bits: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    let loaded = load_derivation_key(vm, key, "PBKDF2", USE_DERIVE_KEY, "deriveKey")?;
    let hash = derivation_hash(vm, algorithm, "PBKDF2")?;
    let salt = required_bytes(vm, algorithm, "salt", "PBKDF2")?;
    let iterations = pbkdf2_iterations(vm, algorithm)?;
    fill_kdf(vm, bits, |out| {
        pbkdf2_derive(hash, iterations, &salt, &loaded, out)
    })
}

fn fill_kdf<'gc>(
    vm: &mut Interp<'gc>,
    bits: u32,
    derive: impl FnOnce(&mut [u8]) -> Result<(), CryptoError>,
) -> Result<Vec<u8>, Fail<'gc>> {
    let len = kdf_byte_length(vm, bits)?;
    let mut out = vec![0_u8; len];
    derive(&mut out).map_err(|error| kdf_failure(vm, error))?;
    Ok(out)
}

/// Truncates `secret` to `bits` leading bits, zeroing any unused low bits in
/// the trailing byte per WebCrypto Level 2 §§24.5.1 and 26.3.1.
fn truncate_secret_bits<'gc>(
    vm: &mut Interp<'gc>,
    secret: &[u8],
    bits: u32,
    max_bits: u32,
    which: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    if bits > max_bits {
        return reject_named(
            vm,
            "OperationError",
            &format!("{which} cannot derive more than {max_bits} bits"),
        );
    }
    let len = usize::try_from(bits.div_ceil(8)).map_err(|_| host("deriveBits length overflow"))?;
    let mut prefix = secret[..len].to_vec();
    let remainder = bits % 8;
    if remainder != 0
        && let Some(last) = prefix.last_mut()
    {
        *last &= 0xff_u8 << (8 - remainder);
    }
    Ok(prefix)
}

/// Spec: Web Cryptography API Level 2 §§9 and 26.3.1.
fn x25519_material<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    bits: u32,
    usage: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    let secret = x25519_secret(vm, algorithm, key, usage)?;
    truncate_secret_bits(vm, &secret, bits, X25519_BITS, "X25519")
}

/// Spec: Web Cryptography API Level 2 §24.5.1 (`ECDH` shared-secret derivation).
fn ecdh_material<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    requested_bits: Option<u32>,
    usage: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    let peer_val = agreement_peer_val(vm, algorithm, "ECDH")?;
    let (peer_name, peer_slot, _peer_usages, peer_text) = load_branded_key_id(vm, peer_val)?;
    let operation = if usage == USE_DERIVE_KEY {
        "deriveKey"
    } else {
        "deriveBits"
    };
    let (base_curve, priv_pkcs8) = load_ec_key(vm, key, "ECDH", true, usage, operation)?;
    if peer_name != "ECDH" {
        return reject_named(vm, "InvalidAccessError", "ECDH public key is required");
    }
    let (peer_private, peer_curve) = decode_ec_slot(peer_slot).map_err(host)?;
    if peer_private || peer_curve != base_curve {
        return reject_named(
            vm,
            "InvalidAccessError",
            "ECDH public key must be a public key on the same namedCurve",
        );
    }
    let peer_point = decode_hex(&peer_text).map_err(host)?;
    let private = EcdhPrivateKey::from_pkcs8(base_curve, &priv_pkcs8)
        .map_err(|error| kdf_failure(vm, error))?;
    let secret = private
        .derive_shared_secret(&peer_point)
        .map_err(|error| kdf_failure(vm, error))?;
    let max_bits = base_curve.ecdh_secret_bits();
    let bits = requested_bits.unwrap_or(max_bits);
    truncate_secret_bits(vm, &secret, bits, max_bits, "ECDH")
}

fn install_derived<'gc>(
    vm: &mut Interp<'gc>,
    material: &[u8],
    spec: DerivedSpec,
    extractable: bool,
    usages: &[String],
) -> Result<Val<'gc>, Fail<'gc>> {
    match spec.kind {
        DerivedKind::Aes(name) => {
            let uses = secret_usages(vm, usages, name)?;
            let width = usize::try_from(spec.bits / 8).map_err(|_| host("AES length overflow"))?;
            if material.len() != width {
                return reject_named(vm, "OperationError", "derived AES key has the wrong length");
            }
            new_aes_key(vm, material, spec.bits, extractable, uses, name)
        }
        DerivedKind::Hmac(hash) => {
            let (bytes, bits) = match take_key_material(material, Some(spec.bits)) {
                Ok(taken) => taken,
                Err(KeyCut::Overflow) => return Err(host("derived HMAC key is too large")),
                Err(_) => {
                    return reject_named(
                        vm,
                        "OperationError",
                        "derived HMAC key length is not valid",
                    );
                }
            };
            let uses = secret_usages(vm, usages, "HMAC")?;
            new_hmac_key(vm, &bytes, hash, bits, extractable, uses)
        }
    }
}

fn x25519_secret<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    usage: u32,
) -> Result<[u8; 32], Fail<'gc>> {
    let peer_val = agreement_peer_val(vm, algorithm, "X25519")?;
    let (peer_name, peer_id, _usages, peer_text) = load_branded_key_id(vm, peer_val)?;
    let operation = if usage == USE_DERIVE_KEY {
        "deriveKey"
    } else {
        "deriveBits"
    };
    let private = load_okp_typed(vm, key, "X25519", CURVE_PRIVATE, usage, operation)?;
    if peer_name != "X25519" || peer_id != CURVE_PUBLIC {
        return reject_named(vm, "InvalidAccessError", "X25519 public key is required");
    }
    let peer_bytes = decode_hex(&peer_text).map_err(host)?;
    let peer = to_array(&peer_bytes).map_err(|_| host("X25519 public key is corrupt"))?;
    let seed = to_array(&private).map_err(|_| host("X25519 private key is corrupt"))?;
    let parsed = X25519PrivateKey::from_bytes(&seed).map_err(|error| kdf_failure(vm, error))?;
    parsed
        .derive_shared_secret(&peer)
        .map_err(|error| kdf_failure(vm, error))
}

fn agreement_peer_val<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    which: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error(&format!("{which} parameters are missing a public key")));
    }
    let public = vm.get_str(algorithm, "public")?;
    if vm.is_undefined(public) {
        return Err(vm.type_error(&format!("{which} parameters are missing a public key")));
    }
    Ok(public)
}

fn optional_derive_bits_length<'gc>(
    vm: &mut Interp<'gc>,
    length: Val<'gc>,
) -> Result<Option<u32>, Fail<'gc>> {
    if vm.is_undefined(length) || vm.is_null(length) {
        return Ok(None);
    }
    let number = vm.to_number(length)?;
    if !number.is_finite() || number < 0.0 || number > f64::from(u32::MAX) {
        return Err(vm.type_error("deriveBits length is out of range"));
    }
    Ok(Some(number.trunc() as u32))
}

fn agreement_length<'gc>(
    vm: &mut Interp<'gc>,
    length: Val<'gc>,
    default_bits: u32,
) -> Result<u32, Fail<'gc>> {
    Ok(optional_derive_bits_length(vm, length)?.unwrap_or(default_bits))
}

fn ecdsa_hash<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<SecureHashAlgorithm, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("ECDSA parameters are missing a hash"));
    }
    let hash = vm.get_str(algorithm, "hash")?;
    if vm.is_undefined(hash) {
        return Err(vm.type_error("ECDSA parameters are missing a hash"));
    }
    let name = algorithm_name(vm, hash)?;
    match name.to_ascii_lowercase().as_str() {
        "sha-256" => Ok(SecureHashAlgorithm::Sha256),
        "sha-384" => Ok(SecureHashAlgorithm::Sha384),
        "sha-512" => Ok(SecureHashAlgorithm::Sha512),
        _ => reject_named(
            vm,
            "NotSupportedError",
            "ECDSA hash must be SHA-256, SHA-384, or SHA-512",
        ),
    }
}

fn load_ec_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: &str,
    want_private: bool,
    usage_bit: u32,
    operation: &str,
) -> Result<(EcCurve, Vec<u8>), Fail<'gc>> {
    let (name, stored_id, usages, text) = load_branded_key_id(vm, key)?;
    if name != expected {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey algorithm is not {expected}"),
        );
    }
    let (is_private, curve) = decode_ec_slot(stored_id).map_err(host)?;
    if is_private != want_private || usages & usage_bit == 0 {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey usages do not include {operation}"),
        );
    }
    Ok((curve, decode_hex(&text).map_err(host)?))
}

fn load_okp_typed<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: &str,
    func_id: u32,
    usage_bit: u32,
    operation: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let (name, stored_id, usages, text) = load_branded_key_id(vm, key)?;
    if name != expected {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey algorithm is not {expected}"),
        );
    }
    if stored_id != func_id || usages & usage_bit == 0 {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey usages do not include {operation}"),
        );
    }
    decode_hex(&text).map_err(host)
}

fn require_bytes<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    what: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let Some(bytes) = buffer_source(vm, value, what)? else {
        return Err(vm.type_error(&format!("SubtleCrypto {what} requires a BufferSource")));
    };
    Ok(bytes)
}

fn to_array(bytes: &[u8]) -> Result<[u8; 32], Vec<u8>> {
    <[u8; 32]>::try_from(bytes).map_err(|_| bytes.to_vec())
}

pub(super) fn import_failure<'gc>(vm: &mut Interp<'gc>, error: CryptoError) -> Fail<'gc> {
    let name = match error {
        CryptoError::InvalidPrivateKey | CryptoError::InvalidPublicKey => "DataError",
        _ => "OperationError",
    };
    match vm.dom_exception_value(name, &error.to_string()) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}
