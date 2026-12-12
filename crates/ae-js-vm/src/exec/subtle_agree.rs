//! `deriveKey`, X25519, ECDSA P-256, and RSA-OAEP on `crypto.subtle`.
//!
//! Each operation calls the matching `ae-storage` primitive. A key's raw
//! material stays in the cell `text` field as lowercase hex. `func_id` is
//! only meaningful together with `object.name`, so the private/public ids
//! here may reuse the numbers Ed25519 uses.

use ae_storage::crypto::{
    CryptoError, EcdsaP256SigningKey, RsaOaepSha256PrivateKey, RsaOaepSha256PublicKey,
    SecureHashAlgorithm, X25519PrivateKey, ecdsa_p256_public_point, ecdsa_p256_public_spki,
    ecdsa_p256_sha256_verify, hkdf_derive, pbkdf2_derive,
};

use super::subtle_crypto::{
    KeyCut, KeyFormat, USE_DECRYPT, USE_DERIVE_BITS, USE_DERIVE_KEY, USE_ENCRYPT, USE_SIGN,
    USE_VERIFY, aes_algorithm, aes_generation_length, aes_usages, algorithm_name, buffer_source,
    decode_hex, derivation_hash, hmac_import_hash, hmac_usages, install_named_key, kdf_failure,
    key_format, load_branded_key_id, load_derivation_key, new_aes_key, new_array_buffer,
    new_hmac_key, optional_hmac_length, pbkdf2_iterations, reject_named, required_bytes,
    take_key_material, usage_strings,
};
use super::{Fail, Interp, Val, host};

const X25519_PRIVATE: u32 = 1;
const X25519_PUBLIC: u32 = 2;
const ECDSA_PRIVATE: u32 = 1;
const ECDSA_PUBLIC: u32 = 2;
const RSA_PRIVATE: u32 = 1;
const RSA_PUBLIC: u32 = 2;
const X25519_BITS: u32 = 256;

enum KeySide {
    Private,
    Public,
}

enum DerivedKind {
    Aes(&'static str),
    Hmac(SecureHashAlgorithm),
}

struct DerivedSpec {
    kind: DerivedKind,
    bits: u32,
}

pub(super) fn import_x25519<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if key_format(vm, format)? != KeyFormat::Raw {
        return reject_named(
            vm,
            "NotSupportedError",
            "X25519 import only supports raw keys",
        );
    }
    let bytes = require_bytes(vm, key_data, "import")?;
    if bytes.len() != 32 {
        return reject_named(vm, "DataError", "X25519 raw key must be 32 bytes");
    }
    let (func_id, usage_bits, key_type, names) = x25519_usages(vm, usages)?;
    if func_id == X25519_PRIVATE {
        let seed = to_array(&bytes).map_err(|_| host("X25519 private key is corrupt"))?;
        X25519PrivateKey::from_bytes(&seed).map_err(|error| import_failure(vm, error))?;
    }
    let extractable = vm.to_boolean(extractable)?;
    install_named_key(
        vm,
        "X25519",
        &bytes,
        usage_bits,
        func_id,
        extractable,
        key_type,
        &names,
    )
}

pub(super) fn import_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_p256(vm, algorithm)?;
    let format = key_format(vm, format)?;
    let bytes = require_bytes(vm, key_data, "import")?;
    let extractable = vm.to_boolean(extractable)?;
    let key = match format {
        KeyFormat::Raw => {
            let point = ecdsa_point(vm, &bytes, false)?;
            let names = curve_usages(vm, usages, KeySide::Public)?;
            install_named_key(
                vm,
                "ECDSA",
                &point,
                USE_VERIFY,
                ECDSA_PUBLIC,
                extractable,
                "public",
                &names,
            )?
        }
        KeyFormat::Spki => {
            let point = ecdsa_point(vm, &bytes, true)?;
            let names = curve_usages(vm, usages, KeySide::Public)?;
            install_named_key(
                vm,
                "ECDSA",
                &point,
                USE_VERIFY,
                ECDSA_PUBLIC,
                extractable,
                "public",
                &names,
            )?
        }
        KeyFormat::Pkcs8 => {
            EcdsaP256SigningKey::from_pkcs8(&bytes).map_err(|error| import_failure(vm, error))?;
            let names = curve_usages(vm, usages, KeySide::Private)?;
            install_named_key(
                vm,
                "ECDSA",
                &bytes,
                USE_SIGN,
                ECDSA_PRIVATE,
                extractable,
                "private",
                &names,
            )?
        }
        KeyFormat::Jwk => {
            return reject_named(
                vm,
                "NotSupportedError",
                "ECDSA jwk import is not implemented",
            );
        }
    };
    add_named_curve(vm, key)
}

pub(super) fn import_rsa_oaep<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_sha256(vm, algorithm, "RSA-OAEP")?;
    let format = key_format(vm, format)?;
    let bytes = require_bytes(vm, key_data, "import")?;
    let extractable = vm.to_boolean(extractable)?;
    let (key, bits, exponent) = match format {
        KeyFormat::Pkcs8 => {
            let parsed = RsaOaepSha256PrivateKey::from_pkcs8(&bytes)
                .map_err(|error| import_failure(vm, error))?;
            let public = parsed.public_key();
            let names = rsa_usages(vm, usages, KeySide::Private)?;
            let key = install_named_key(
                vm,
                "RSA-OAEP",
                &bytes,
                USE_DECRYPT,
                RSA_PRIVATE,
                extractable,
                "private",
                &names,
            )?;
            (key, rsa_bits(vm, &public)?, rsa_exponent(vm, &public)?)
        }
        KeyFormat::Spki => {
            let parsed = RsaOaepSha256PublicKey::from_spki(&bytes)
                .map_err(|error| import_failure(vm, error))?;
            let names = rsa_usages(vm, usages, KeySide::Public)?;
            let key = install_named_key(
                vm,
                "RSA-OAEP",
                &bytes,
                USE_ENCRYPT,
                RSA_PUBLIC,
                extractable,
                "public",
                &names,
            )?;
            (key, rsa_bits(vm, &parsed)?, rsa_exponent(vm, &parsed)?)
        }
        KeyFormat::Raw => {
            return reject_named(
                vm,
                "NotSupportedError",
                "RSA-OAEP import does not support raw keys",
            );
        }
        KeyFormat::Jwk => {
            return reject_named(
                vm,
                "NotSupportedError",
                "RSA-OAEP jwk import is not implemented",
            );
        }
    };
    add_rsa_algorithm(vm, key, bits, &exponent)
}

pub(super) fn sign_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_sha256(vm, algorithm, "ECDSA")?;
    let loaded = load_typed(vm, key, "ECDSA", ECDSA_PRIVATE, USE_SIGN, "sign")?;
    let message = require_bytes(vm, data, "sign")?;
    let signing =
        EcdsaP256SigningKey::from_pkcs8(&loaded).map_err(|error| kdf_failure(vm, error))?;
    let signature = signing
        .sign(&message)
        .map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::from_cell(new_array_buffer(vm, signature.to_vec())?))
}

pub(super) fn verify_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_sha256(vm, algorithm, "ECDSA")?;
    let public = load_typed(vm, key, "ECDSA", ECDSA_PUBLIC, USE_VERIFY, "verify")?;
    let signature = require_bytes(vm, signature, "verify")?;
    let message = require_bytes(vm, data, "verify")?;
    if signature.len() != 64 {
        return Ok(Val::bool(false));
    }
    Ok(Val::bool(ecdsa_p256_sha256_verify(
        &public, &message, &signature,
    )))
}

pub(super) fn rsa_oaep_cipher<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let label = optional_label(vm, algorithm)?;
    let verb = if encrypting { "encrypt" } else { "decrypt" };
    let bytes = require_bytes(vm, data, verb)?;
    let output = if encrypting {
        let loaded = load_typed(vm, key, "RSA-OAEP", RSA_PUBLIC, USE_ENCRYPT, "encrypt")?;
        let public =
            RsaOaepSha256PublicKey::from_spki(&loaded).map_err(|error| kdf_failure(vm, error))?;
        public
            .encrypt(&bytes, &label)
            .map_err(|error| kdf_failure(vm, error))?
    } else {
        let loaded = load_typed(vm, key, "RSA-OAEP", RSA_PRIVATE, USE_DECRYPT, "decrypt")?;
        let private =
            RsaOaepSha256PrivateKey::from_pkcs8(&loaded).map_err(|error| kdf_failure(vm, error))?;
        private
            .decrypt(&bytes, &label)
            .map_err(|error| kdf_failure(vm, error))?
    };
    Ok(Val::from_cell(new_array_buffer(vm, output)?))
}

pub(super) fn generate_x25519<'gc>(
    vm: &mut Interp<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (func_id, usage_bits, _key_type, names) = x25519_usages(vm, usages)?;
    if func_id != X25519_PRIVATE {
        return reject_named(vm, "SyntaxError", "X25519 key usages must not be empty");
    }
    let private = X25519PrivateKey::generate().map_err(|error| kdf_failure(vm, error))?;
    let seed = private.to_bytes().map_err(|error| kdf_failure(vm, error))?;
    let public = private
        .public_key_bytes()
        .map_err(|error| kdf_failure(vm, error))?;
    let extractable = vm.to_boolean(extractable)?;
    let private_key = install_named_key(
        vm,
        "X25519",
        &seed,
        usage_bits,
        X25519_PRIVATE,
        extractable,
        "private",
        &names,
    )?;
    let public_key =
        install_named_key(vm, "X25519", &public, 0, X25519_PUBLIC, true, "public", &[])?;
    key_pair(vm, public_key, private_key)
}

pub(super) fn generate_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_p256(vm, algorithm)?;
    let (sign, verify) = ecdsa_generate_usages(vm, usages)?;
    let key = EcdsaP256SigningKey::generate().map_err(|error| kdf_failure(vm, error))?;
    let pkcs8 = key.to_pkcs8().map_err(|error| kdf_failure(vm, error))?;
    let point = key
        .public_key_bytes()
        .map_err(|error| kdf_failure(vm, error))?;
    let extractable = vm.to_boolean(extractable)?;
    let private_names: Vec<&str> = if sign { vec!["sign"] } else { Vec::new() };
    let public_names: Vec<&str> = if verify { vec!["verify"] } else { Vec::new() };
    let private_key = install_named_key(
        vm,
        "ECDSA",
        &pkcs8,
        if sign { USE_SIGN } else { 0 },
        ECDSA_PRIVATE,
        extractable,
        "private",
        &private_names,
    )?;
    let private_key = add_named_curve(vm, private_key)?;
    let public_key = install_named_key(
        vm,
        "ECDSA",
        &point,
        if verify { USE_VERIFY } else { 0 },
        ECDSA_PUBLIC,
        true,
        "public",
        &public_names,
    )?;
    let public_key = add_named_curve(vm, public_key)?;
    key_pair(vm, public_key, private_key)
}

pub(super) fn derive_x25519_bits<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = x25519_length(vm, length)?;
    let secret = x25519_secret(vm, algorithm, key, USE_DERIVE_BITS)?;
    let bytes = usize::try_from(bits / 8).map_err(|_| host("X25519 length overflow"))?;
    Ok(Val::from_cell(new_array_buffer(
        vm,
        secret[..bytes].to_vec(),
    )?))
}

pub(super) fn derive_key<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    base_key: Val<'gc>,
    derived: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    let derived_name = algorithm_name(vm, derived)?;
    let spec = derived_spec(vm, derived, &derived_name)?;
    let material = match name.to_ascii_lowercase().as_str() {
        "hkdf" => hkdf_material(vm, algorithm, base_key, spec.bits)?,
        "pbkdf2" => pbkdf2_material(vm, algorithm, base_key, spec.bits)?,
        "x25519" => x25519_material(vm, algorithm, base_key, spec.bits)?,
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
    let (name, func_id, _usages, text) = load_branded_key_id(vm, key)?;
    let exported = match name.as_str() {
        "X25519" => export_x25519(vm, format, key, &text)?,
        "ECDSA" => export_ecdsa(vm, format, key, func_id, &text)?,
        "RSA-OAEP" => export_rsa(vm, format, key, func_id, &text)?,
        _ => return Ok(None),
    };
    Ok(Some(exported))
}

fn export_x25519<'gc>(
    vm: &mut Interp<'gc>,
    format: KeyFormat,
    key: Val<'gc>,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    if format != KeyFormat::Raw {
        return reject_named(
            vm,
            "NotSupportedError",
            "X25519 export only supports raw keys",
        );
    }
    require_extractable(vm, key)?;
    let bytes = decode_hex(text).map_err(host)?;
    Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
}

fn export_ecdsa<'gc>(
    vm: &mut Interp<'gc>,
    format: KeyFormat,
    key: Val<'gc>,
    func_id: u32,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_extractable(vm, key)?;
    let bytes = decode_hex(text).map_err(host)?;
    let output = match (func_id, format) {
        (ECDSA_PUBLIC, KeyFormat::Raw) => bytes,
        (ECDSA_PUBLIC, KeyFormat::Spki) => {
            let point = <[u8; 65]>::try_from(bytes.as_slice())
                .map_err(|_| host("ECDSA public key is corrupt"))?;
            ecdsa_p256_public_spki(&point).map_err(|error| kdf_failure(vm, error))?
        }
        (ECDSA_PRIVATE, KeyFormat::Pkcs8) => bytes,
        (ECDSA_PUBLIC, KeyFormat::Pkcs8) | (ECDSA_PRIVATE, KeyFormat::Raw | KeyFormat::Spki) => {
            return reject_named(
                vm,
                "InvalidAccessError",
                "ECDSA export format does not match the key type",
            );
        }
        (_, KeyFormat::Jwk) => {
            return reject_named(
                vm,
                "NotSupportedError",
                "ECDSA jwk export is not implemented",
            );
        }
        _ => return Err(host("ECDSA key type is corrupt")),
    };
    Ok(Val::from_cell(new_array_buffer(vm, output)?))
}

fn export_rsa<'gc>(
    vm: &mut Interp<'gc>,
    format: KeyFormat,
    key: Val<'gc>,
    func_id: u32,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_extractable(vm, key)?;
    if matches!(format, KeyFormat::Raw | KeyFormat::Jwk) {
        return reject_named(
            vm,
            "NotSupportedError",
            "RSA-OAEP export only supports pkcs8 and spki",
        );
    }
    let matches_type = matches!(
        (func_id, format),
        (RSA_PRIVATE, KeyFormat::Pkcs8) | (RSA_PUBLIC, KeyFormat::Spki)
    );
    if !matches_type {
        return reject_named(
            vm,
            "InvalidAccessError",
            "RSA-OAEP export format does not match the key type",
        );
    }
    let bytes = decode_hex(text).map_err(host)?;
    Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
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
        let hash = hmac_import_hash(vm, derived)?;
        let bits = hmac_bit_length(vm, derived, hash)?;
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

fn hmac_bit_length<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    hash: SecureHashAlgorithm,
) -> Result<u32, Fail<'gc>> {
    if let Some(bits) = optional_hmac_length(vm, algorithm)? {
        if bits == 0 {
            return reject_named(
                vm,
                "OperationError",
                "HMAC length must be greater than zero",
            );
        }
        return Ok(bits);
    }
    let bytes = u32::try_from(hash.output_len()).map_err(|_| host("HMAC hash length overflow"))?;
    bytes
        .checked_mul(8)
        .ok_or_else(|| host("HMAC hash length overflow"))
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
    let len = derived_len(vm, bits)?;
    let mut out = vec![0_u8; len];
    derive(&mut out).map_err(|error| kdf_failure(vm, error))?;
    Ok(out)
}

fn x25519_material<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    bits: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    if bits > X25519_BITS {
        return reject_named(
            vm,
            "OperationError",
            "X25519 cannot derive more than 256 bits",
        );
    }
    let secret = x25519_secret(vm, algorithm, key, USE_DERIVE_KEY)?;
    let len = derived_len(vm, bits)?;
    Ok(secret[..len].to_vec())
}

fn install_derived<'gc>(
    vm: &mut Interp<'gc>,
    material: &[u8],
    spec: DerivedSpec,
    extractable: bool,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match spec.kind {
        DerivedKind::Aes(name) => {
            let uses = aes_usages(vm, usages, name)?;
            let width = usize::try_from(spec.bits / 8).map_err(|_| host("AES length overflow"))?;
            if material.len() != width {
                return reject_named(vm, "OperationError", "derived AES key has the wrong length");
            }
            new_aes_key(vm, material, spec.bits, extractable, &uses, name)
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
            let uses = hmac_usages(vm, usages)?;
            new_hmac_key(vm, &bytes, hash, bits, extractable, &uses)
        }
    }
}

fn x25519_secret<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    usage: u32,
) -> Result<[u8; 32], Fail<'gc>> {
    let operation = if usage == USE_DERIVE_KEY {
        "deriveKey"
    } else {
        "deriveBits"
    };
    let private = load_typed(vm, key, "X25519", X25519_PRIVATE, usage, operation)?;
    let peer = x25519_peer(vm, algorithm)?;
    let seed = to_array(&private).map_err(|_| host("X25519 private key is corrupt"))?;
    let parsed = X25519PrivateKey::from_bytes(&seed).map_err(|error| kdf_failure(vm, error))?;
    parsed
        .derive_shared_secret(&peer)
        .map_err(|error| kdf_failure(vm, error))
}

fn x25519_peer<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<[u8; 32], Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("X25519 parameters are missing a public key"));
    }
    let public = vm.get_str(algorithm, "public")?;
    if vm.is_undefined(public) {
        return Err(vm.type_error("X25519 parameters are missing a public key"));
    }
    let (name, func_id, _usages, text) = load_branded_key_id(vm, public)?;
    if name != "X25519" || func_id != X25519_PUBLIC {
        return reject_named(vm, "InvalidAccessError", "X25519 public key is required");
    }
    let bytes = decode_hex(&text).map_err(host)?;
    to_array(&bytes).map_err(|_| host("X25519 public key is corrupt"))
}

fn x25519_length<'gc>(vm: &mut Interp<'gc>, length: Val<'gc>) -> Result<u32, Fail<'gc>> {
    if vm.is_undefined(length) || vm.is_null(length) {
        return Ok(X25519_BITS);
    }
    let number = vm.to_number(length)?;
    if !number.is_finite() || number < 0.0 || number > f64::from(u32::MAX) {
        return Err(vm.type_error("deriveBits length is out of range"));
    }
    let bits = number.trunc() as u32;
    if bits == 0 || bits > X25519_BITS || !bits.is_multiple_of(8) {
        return reject_named(
            vm,
            "OperationError",
            "X25519 deriveBits length must be a multiple of 8 up to 256",
        );
    }
    Ok(bits)
}

fn derived_len<'gc>(vm: &mut Interp<'gc>, bits: u32) -> Result<usize, Fail<'gc>> {
    if bits == 0 {
        return reject_named(
            vm,
            "OperationError",
            "derived key length must be greater than zero",
        );
    }
    usize::try_from(bits.div_ceil(8)).map_err(|_| host("derived key length overflow"))
}

fn x25519_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
) -> Result<(u32, u32, &'static str, Vec<&'static str>), Fail<'gc>> {
    let mut bits = 0_u32;
    let mut names = Vec::new();
    let mut saw_bits = false;
    let mut saw_key = false;
    for usage in usage_strings(vm, usages)? {
        match usage.as_str() {
            "deriveBits" if saw_bits => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "deriveBits" => {
                saw_bits = true;
                bits |= USE_DERIVE_BITS;
                names.push("deriveBits");
            }
            "deriveKey" if saw_key => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "deriveKey" => {
                saw_key = true;
                bits |= USE_DERIVE_KEY;
                names.push("deriveKey");
            }
            "sign" | "verify" | "encrypt" | "decrypt" | "wrapKey" | "unwrapKey" => {
                return reject_named(
                    vm,
                    "SyntaxError",
                    "X25519 key usage must be deriveBits or deriveKey",
                );
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    if bits == 0 {
        return Ok((X25519_PUBLIC, 0, "public", names));
    }
    Ok((X25519_PRIVATE, bits, "private", names))
}

fn curve_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
    side: KeySide,
) -> Result<Vec<&'static str>, Fail<'gc>> {
    let allowed = match side {
        KeySide::Private => "sign",
        KeySide::Public => "verify",
    };
    let mut names = Vec::new();
    let mut seen = false;
    for usage in usage_strings(vm, usages)? {
        if usage == allowed && seen {
            return reject_named(vm, "SyntaxError", "Duplicate key usage");
        }
        if usage == allowed {
            seen = true;
            names.push(allowed);
            continue;
        }
        if matches!(
            usage.as_str(),
            "sign"
                | "verify"
                | "encrypt"
                | "decrypt"
                | "deriveKey"
                | "deriveBits"
                | "wrapKey"
                | "unwrapKey"
        ) {
            return reject_named(
                vm,
                "SyntaxError",
                &format!("ECDSA key usage must be {allowed}"),
            );
        }
        return Err(vm.type_error("Key usage is not a recognized KeyUsage"));
    }
    if !seen {
        return reject_named(vm, "SyntaxError", "ECDSA key usages must not be empty");
    }
    Ok(names)
}

fn ecdsa_generate_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
) -> Result<(bool, bool), Fail<'gc>> {
    let mut sign = false;
    let mut verify = false;
    for usage in usage_strings(vm, usages)? {
        match usage.as_str() {
            "sign" if sign => return reject_named(vm, "SyntaxError", "Duplicate key usage"),
            "sign" => sign = true,
            "verify" if verify => return reject_named(vm, "SyntaxError", "Duplicate key usage"),
            "verify" => verify = true,
            "encrypt" | "decrypt" | "deriveKey" | "deriveBits" | "wrapKey" | "unwrapKey" => {
                return reject_named(vm, "SyntaxError", "ECDSA key usage must be sign or verify");
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    if !sign && !verify {
        return reject_named(vm, "SyntaxError", "ECDSA key usages must not be empty");
    }
    Ok((sign, verify))
}

fn rsa_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
    side: KeySide,
) -> Result<Vec<&'static str>, Fail<'gc>> {
    let allowed = match side {
        KeySide::Private => "decrypt",
        KeySide::Public => "encrypt",
    };
    let mut names = Vec::new();
    let mut seen = false;
    for usage in usage_strings(vm, usages)? {
        if usage == allowed && seen {
            return reject_named(vm, "SyntaxError", "Duplicate key usage");
        }
        if usage == allowed {
            seen = true;
            names.push(allowed);
            continue;
        }
        if matches!(usage.as_str(), "wrapKey" | "unwrapKey") {
            return reject_named(
                vm,
                "NotSupportedError",
                "RSA-OAEP wrapKey is not implemented",
            );
        }
        if matches!(
            usage.as_str(),
            "sign" | "verify" | "encrypt" | "decrypt" | "deriveKey" | "deriveBits"
        ) {
            return reject_named(
                vm,
                "SyntaxError",
                &format!("RSA-OAEP key usage must be {allowed}"),
            );
        }
        return Err(vm.type_error("Key usage is not a recognized KeyUsage"));
    }
    if !seen {
        return reject_named(vm, "SyntaxError", "RSA-OAEP key usages must not be empty");
    }
    Ok(names)
}

fn ecdsa_point<'gc>(vm: &mut Interp<'gc>, bytes: &[u8], spki: bool) -> Result<[u8; 65], Fail<'gc>> {
    if spki == (bytes.len() == 65) {
        let message = if spki {
            "ECDSA spki key must be a SubjectPublicKeyInfo"
        } else {
            "ECDSA raw public key must be 65 bytes"
        };
        return reject_named(vm, "DataError", message);
    }
    ecdsa_p256_public_point(bytes).map_err(|error| import_failure(vm, error))
}

fn require_p256<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<(), Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("ECDSA parameters are missing namedCurve"));
    }
    let curve = vm.get_str(algorithm, "namedCurve")?;
    if vm.is_undefined(curve) {
        return Err(vm.type_error("ECDSA parameters are missing namedCurve"));
    }
    let name = vm.to_string(curve)?;
    if name == "P-256" {
        Ok(())
    } else {
        reject_named(vm, "NotSupportedError", "ECDSA namedCurve must be P-256")
    }
}

fn require_sha256<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    which: &str,
) -> Result<(), Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error(&format!("{which} parameters are missing a hash")));
    }
    let hash = vm.get_str(algorithm, "hash")?;
    if vm.is_undefined(hash) {
        return Err(vm.type_error(&format!("{which} parameters are missing a hash")));
    }
    let name = algorithm_name(vm, hash)?;
    match name.to_ascii_lowercase().as_str() {
        "sha-256" => Ok(()),
        _ => reject_named(
            vm,
            "NotSupportedError",
            &format!("{which} hash must be SHA-256"),
        ),
    }
}

fn optional_label<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<Vec<u8>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Ok(Vec::new());
    }
    let label = vm.get_str(algorithm, "label")?;
    if vm.is_undefined(label) {
        return Ok(Vec::new());
    }
    require_bytes(vm, label, "RSA-OAEP")
}

fn add_named_curve<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let algorithm = vm.get_str(key, "algorithm")?;
    let curve = vm.new_string("P-256")?;
    vm.create_data_str(algorithm, "namedCurve", curve)?;
    Ok(key)
}

fn add_rsa_algorithm<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    bits: u32,
    exponent: &[u8],
) -> Result<Val<'gc>, Fail<'gc>> {
    let algorithm = vm.get_str(key, "algorithm")?;
    vm.create_data_str(algorithm, "modulusLength", Val::number(f64::from(bits)))?;
    let view = vm.text_codec_new_uint8_array(exponent.to_vec())?;
    vm.create_data_str(algorithm, "publicExponent", view)?;
    let hash = vm.new_object()?;
    let hash_name = vm.new_string("SHA-256")?;
    vm.create_data_str(hash, "name", hash_name)?;
    vm.create_data_str(algorithm, "hash", hash)?;
    Ok(key)
}

fn rsa_bits<'gc>(vm: &mut Interp<'gc>, key: &RsaOaepSha256PublicKey) -> Result<u32, Fail<'gc>> {
    key.modulus_bits().map_err(|error| kdf_failure(vm, error))
}

fn rsa_exponent<'gc>(
    vm: &mut Interp<'gc>,
    key: &RsaOaepSha256PublicKey,
) -> Result<Vec<u8>, Fail<'gc>> {
    key.public_exponent()
        .map_err(|error| kdf_failure(vm, error))
}

fn key_pair<'gc>(
    vm: &mut Interp<'gc>,
    public_key: Val<'gc>,
    private_key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    vm.create_data_str(object, "publicKey", public_key)?;
    vm.create_data_str(object, "privateKey", private_key)?;
    Ok(object)
}

fn load_typed<'gc>(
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

fn require_extractable<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<(), Fail<'gc>> {
    let value = vm.get_str(key, "extractable")?;
    if vm.to_boolean(value)? {
        Ok(())
    } else {
        reject_named(vm, "InvalidAccessError", "CryptoKey is not extractable")
    }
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

fn import_failure<'gc>(vm: &mut Interp<'gc>, error: CryptoError) -> Fail<'gc> {
    let name = match error {
        CryptoError::InvalidPrivateKey | CryptoError::InvalidPublicKey => "DataError",
        _ => "OperationError",
    };
    match vm.dom_exception_value(name, &error.to_string()) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}
