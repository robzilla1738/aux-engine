//! `crypto` and `crypto.subtle` (Web Cryptography API Level 2 §10 and §14).
//!
//! `SubtleCrypto.digest` hashes a `BufferSource` with SHA-1, SHA-256, SHA-384,
//! or SHA-512 via [`ae_storage::crypto::digest_bytes`]. HMAC `importKey`,
//! `sign`, and `verify` call [`ae_storage::crypto::hmac_sign`] and
//! [`ae_storage::crypto::hmac_verify`]. AES-GCM, AES-CBC, and AES-CTR
//! `importKey`, `generateKey`, `exportKey`, `encrypt`, and `decrypt` call the
//! matching `ae_storage::crypto` primitives. `exportKey` returns raw bytes
//! only, and only when the key is extractable.
//! `getRandomValues` and `randomUUID`
//! draw from the operating-system random source. HKDF and PBKDF2 `deriveBits`
//! call [`ae_storage::crypto::hkdf_derive`] and
//! [`ae_storage::crypto::pbkdf2_derive`]. Ed25519 `sign` and `verify` call
//! [`ae_storage::crypto::Ed25519SigningKey`] and
//! [`ae_storage::crypto::ed25519_verify`]. `deriveKey` turns HKDF, PBKDF2,
//! and X25519 bits into an HMAC or AES key. X25519, ECDSA P-256, and
//! RSA-OAEP SHA-256 call the matching `ae-storage` primitives.
//!
//! `Crypto`, `SubtleCrypto`, and `CryptoKey` are ordinary objects branded
//! through `primitive_id`, the same slot `TextEncoder` uses. A method call
//! whose receiver does not carry the right brand throws `TypeError` before a
//! promise exists. Algorithm and data failures reject the returned promise.
//!
//! An HMAC key's raw bytes live in the cell's `text` field as lowercase hex.
//! That field is not a JavaScript property, so a non-extractable key does not
//! expose key material, and the bytes travel with the cell instead of an
//! external handle the buffer finalizer would not recognize.

use std::io::Read;
use std::num::NonZeroU32;

use ae_gc::external_table::ExternalTypeTag;
use ae_gc::{ExternalHandle, Gc, GcError, GcScope};
use ae_storage::crypto::{
    AesCtrParameters, AesGcmParameters, AesGcmTagLength, CryptoError, DigestAlgorithm,
    Ed25519SigningKey, SecureHashAlgorithm, aes_cbc_decrypt, aes_cbc_encrypt, aes_ctr_decrypt,
    aes_ctr_encrypt, aes_gcm_decrypt, aes_gcm_encrypt, aes_kw_unwrap, aes_kw_wrap, digest_bytes,
    ed25519_verify, hkdf_derive, hmac_sign, hmac_verify, pbkdf2_derive,
};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_ORDINARY, KIND_SHARED_ARRAY_BUFFER,
    KIND_TYPED_ARRAY, Key,
};
use crate::native::{SYM_TO_STRING_TAG, def_gc, def_gc_key, make_fn};

/// `SubtleCrypto.digest`. The 3180 block sits in the unused gap before the
/// event-handler bases at 3220.
pub(crate) const N_SUBTLE_DIGEST: u32 = 3180;
/// `Crypto.getRandomValues`.
pub(crate) const N_CRYPTO_GET_RANDOM_VALUES: u32 = 3181;
/// `Crypto.randomUUID`.
pub(crate) const N_CRYPTO_RANDOM_UUID: u32 = 3182;
/// `SubtleCrypto.importKey`.
pub(crate) const N_SUBTLE_IMPORT_KEY: u32 = 3183;
/// `SubtleCrypto.sign`.
pub(crate) const N_SUBTLE_SIGN: u32 = 3184;
/// `SubtleCrypto.verify`.
pub(crate) const N_SUBTLE_VERIFY: u32 = 3185;
/// `SubtleCrypto.encrypt`.
pub(crate) const N_SUBTLE_ENCRYPT: u32 = 3186;
/// `SubtleCrypto.decrypt`.
pub(crate) const N_SUBTLE_DECRYPT: u32 = 3187;
/// `SubtleCrypto.generateKey`.
pub(crate) const N_SUBTLE_GENERATE_KEY: u32 = 3188;
/// `SubtleCrypto.exportKey`.
pub(crate) const N_SUBTLE_EXPORT_KEY: u32 = 3189;
/// `SubtleCrypto.wrapKey`.
pub(crate) const N_SUBTLE_WRAP_KEY: u32 = 3190;
/// `SubtleCrypto.unwrapKey`.
pub(crate) const N_SUBTLE_UNWRAP_KEY: u32 = 3191;
/// `SubtleCrypto.deriveBits`.
pub(crate) const N_SUBTLE_DERIVE_BITS: u32 = 3192;
/// `SubtleCrypto.deriveKey`.
pub(crate) const N_SUBTLE_DERIVE_KEY: u32 = 3193;

/// `primitive_id` brand of the realm's `crypto` object.
const CRYPTO_BRAND: u32 = 0x4352_5950;
/// `primitive_id` brand of the realm's `crypto.subtle` object.
const SUBTLE_BRAND: u32 = 0x5355_4254;
/// `primitive_id` brand of an HMAC `CryptoKey`.
const KEY_BRAND: u32 = 0x4B45_5901;

const HASH_SHA_256: u32 = 1;
const HASH_SHA_384: u32 = 2;
const HASH_SHA_512: u32 = 3;
pub(super) const USE_SIGN: u32 = 1;
pub(super) const USE_VERIFY: u32 = 2;
pub(super) const USE_ENCRYPT: u32 = 4;
pub(super) const USE_DECRYPT: u32 = 8;
const USE_WRAP: u32 = 16;
const USE_UNWRAP: u32 = 32;
pub(super) const USE_DERIVE_BITS: u32 = 64;
pub(super) const USE_DERIVE_KEY: u32 = 128;
/// `func_id` of an Ed25519 private seed.
const ED25519_PRIVATE: u32 = 1;
/// `func_id` of an Ed25519 public key.
const ED25519_PUBLIC: u32 = 2;

/// `getRandomValues` refuses views larger than this many bytes.
///
/// Spec: Web Cryptography API Level 2 §10.1.1 step 3.
const RANDOM_QUOTA: usize = 65_536;

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    (N_SUBTLE_DIGEST..=N_SUBTLE_DERIVE_KEY).contains(&id)
}

/// Dispatches `Crypto` and `SubtleCrypto` natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_SUBTLE_DIGEST => digest(vm, this, arg(0), arg(1), construct),
        N_CRYPTO_GET_RANDOM_VALUES => get_random_values(vm, this, arg(0), construct),
        N_CRYPTO_RANDOM_UUID => random_uuid(vm, this, construct),
        N_SUBTLE_IMPORT_KEY => {
            import_key(vm, this, arg(0), arg(1), arg(2), arg(3), arg(4), construct)
        }
        N_SUBTLE_SIGN => sign(vm, this, arg(0), arg(1), arg(2), construct),
        N_SUBTLE_VERIFY => verify(vm, this, arg(0), arg(1), arg(2), arg(3), construct),
        N_SUBTLE_ENCRYPT => encrypt(vm, this, arg(0), arg(1), arg(2), construct),
        N_SUBTLE_DECRYPT => decrypt(vm, this, arg(0), arg(1), arg(2), construct),
        N_SUBTLE_GENERATE_KEY => generate_key(vm, this, arg(0), arg(1), arg(2), construct),
        N_SUBTLE_EXPORT_KEY => export_key(vm, this, arg(0), arg(1), construct),
        N_SUBTLE_WRAP_KEY => wrap_key(vm, this, arg(0), arg(1), arg(2), arg(3), construct),
        N_SUBTLE_UNWRAP_KEY => unwrap_key(
            vm,
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            arg(6),
            construct,
        ),
        N_SUBTLE_DERIVE_BITS => derive_bits(vm, this, arg(0), arg(1), arg(2), construct),
        N_SUBTLE_DERIVE_KEY => {
            derive_key(vm, this, arg(0), arg(1), arg(2), arg(3), arg(4), construct)
        }
        _ => Err(host("unknown subtle crypto native")),
    }
}

/// Installs `crypto` and `crypto.subtle` on the realm global.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let crypto = ordinary(scope, object_proto)?;
    scope.mutate_cell(crypto, |cell, _| cell.primitive_id = CRYPTO_BRAND)?;
    def_tag(scope, crypto, string_proto, "Crypto")?;

    let subtle = ordinary(scope, object_proto)?;
    scope.mutate_cell(subtle, |cell, _| cell.primitive_id = SUBTLE_BRAND)?;
    def_tag(scope, subtle, string_proto, "SubtleCrypto")?;
    let digest = make_fn(scope, "digest", 2, N_SUBTLE_DIGEST, function_proto, false)?;
    def_gc(scope, subtle, "digest", digest, true, true, true)?;
    let import_key = make_fn(
        scope,
        "importKey",
        5,
        N_SUBTLE_IMPORT_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "importKey", import_key, true, true, true)?;
    let sign = make_fn(scope, "sign", 3, N_SUBTLE_SIGN, function_proto, false)?;
    def_gc(scope, subtle, "sign", sign, true, true, true)?;
    let verify = make_fn(scope, "verify", 4, N_SUBTLE_VERIFY, function_proto, false)?;
    def_gc(scope, subtle, "verify", verify, true, true, true)?;
    let encrypt = make_fn(scope, "encrypt", 3, N_SUBTLE_ENCRYPT, function_proto, false)?;
    def_gc(scope, subtle, "encrypt", encrypt, true, true, true)?;
    let decrypt = make_fn(scope, "decrypt", 3, N_SUBTLE_DECRYPT, function_proto, false)?;
    def_gc(scope, subtle, "decrypt", decrypt, true, true, true)?;
    let generate_key = make_fn(
        scope,
        "generateKey",
        3,
        N_SUBTLE_GENERATE_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "generateKey", generate_key, true, true, true)?;
    let export_key = make_fn(
        scope,
        "exportKey",
        2,
        N_SUBTLE_EXPORT_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "exportKey", export_key, true, true, true)?;
    let wrap_key = make_fn(
        scope,
        "wrapKey",
        4,
        N_SUBTLE_WRAP_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "wrapKey", wrap_key, true, true, true)?;
    let unwrap_key = make_fn(
        scope,
        "unwrapKey",
        7,
        N_SUBTLE_UNWRAP_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "unwrapKey", unwrap_key, true, true, true)?;
    let derive_bits = make_fn(
        scope,
        "deriveBits",
        3,
        N_SUBTLE_DERIVE_BITS,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "deriveBits", derive_bits, true, true, true)?;
    let derive_key = make_fn(
        scope,
        "deriveKey",
        5,
        N_SUBTLE_DERIVE_KEY,
        function_proto,
        false,
    )?;
    def_gc(scope, subtle, "deriveKey", derive_key, true, true, true)?;

    let random_values = make_fn(
        scope,
        "getRandomValues",
        1,
        N_CRYPTO_GET_RANDOM_VALUES,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        crypto,
        "getRandomValues",
        random_values,
        true,
        true,
        true,
    )?;
    let random_uuid = make_fn(
        scope,
        "randomUUID",
        0,
        N_CRYPTO_RANDOM_UUID,
        function_proto,
        false,
    )?;
    def_gc(scope, crypto, "randomUUID", random_uuid, true, true, true)?;
    def_gc(scope, crypto, "subtle", subtle, true, true, true)?;
    def_gc(scope, global, "crypto", crypto, true, true, true)?;
    Ok(())
}

/// `SubtleCrypto.digest(algorithm, data)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.5 and §32.3.1. The brand check is
/// the Web IDL `this` conversion and throws. The operation itself returns a
/// promise: an unknown algorithm rejects with `NotSupportedError`, and a
/// value that is not a `BufferSource` rejects with `TypeError`.
fn digest<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.digest is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        let Some(normalized) = normalize_digest(&name) else {
            return reject_named(vm, "NotSupportedError", "Unrecognized digest algorithm");
        };
        let Some(bytes) = buffer_source(vm, data, "digest")? else {
            return Err(vm.type_error("SubtleCrypto.digest requires a BufferSource"));
        };
        let hashed = digest_bytes(normalized, &bytes);
        let buffer = new_array_buffer(vm, hashed.as_bytes().to_vec())?;
        Ok(Val::from_cell(buffer))
    })
}

/// `Crypto.getRandomValues(typedArray)`.
///
/// Spec: Web Cryptography API Level 2 §10.1.1. Integer typed arrays are filled
/// in place. A float view, `DataView`, or any other value is `TypeError`. A
/// view longer than 65536 bytes is `QuotaExceededError`.
fn get_random_values<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    array: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("Crypto.getRandomValues is not a constructor"));
    }
    if !is_crypto(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    let span = integer_typed_span(vm, array)?;
    let byte_len = span.end.saturating_sub(span.start);
    if byte_len > RANDOM_QUOTA {
        return Err(Fail::Throw(vm.dom_exception_value(
            "QuotaExceededError",
            "getRandomValues byte length is greater than 65536",
        )?));
    }
    if byte_len > 0 {
        let mut bytes = vec![0_u8; byte_len];
        fill_os_random(&mut bytes).map_err(host)?;
        write_bytes(vm, span.buffer, span.start, &bytes)?;
    }
    Ok(array)
}

/// `Crypto.randomUUID()`.
///
/// Spec: Web Cryptography API Level 2 §10.1.2. The result is a version-4 UUID
/// in the RFC 4122 layout, with lowercase hex digits.
fn random_uuid<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("Crypto.randomUUID is not a constructor"));
    }
    if !is_crypto(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    let mut bytes = [0_u8; 16];
    fill_os_random(&mut bytes).map_err(host)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    vm.new_string(&format_uuid(&bytes))
}

/// `SubtleCrypto.importKey(format, keyData, algorithm, extractable, keyUsages)`.
///
/// The implemented path is raw HMAC with SHA-256, SHA-384, or SHA-512. The
/// returned key is a non-extractable object when `extractable` is false.
fn import_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.importKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        if let Some(canonical) = aes_algorithm(&name) {
            return import_aes(
                vm,
                format,
                key_data,
                algorithm,
                extractable,
                usages,
                canonical,
            );
        }
        if name.eq_ignore_ascii_case("HKDF") || name.eq_ignore_ascii_case("PBKDF2") {
            let canonical = if name.eq_ignore_ascii_case("HKDF") {
                "HKDF"
            } else {
                "PBKDF2"
            };
            return import_derivation_key(vm, format, key_data, extractable, usages, canonical);
        }
        if name.eq_ignore_ascii_case("Ed25519") {
            return import_ed25519(vm, format, key_data, extractable, usages);
        }
        if name.eq_ignore_ascii_case("X25519") {
            return super::subtle_agree::import_x25519(vm, format, key_data, extractable, usages);
        }
        if name.eq_ignore_ascii_case("ECDSA") {
            return super::subtle_agree::import_ecdsa(
                vm,
                format,
                key_data,
                algorithm,
                extractable,
                usages,
            );
        }
        if name.eq_ignore_ascii_case("RSA-OAEP") {
            return super::subtle_agree::import_rsa_oaep(
                vm,
                format,
                key_data,
                algorithm,
                extractable,
                usages,
            );
        }
        if !name.eq_ignore_ascii_case("HMAC") {
            return reject_named(vm, "NotSupportedError", "Unrecognized import algorithm");
        }
        let hash = hmac_import_hash(vm, algorithm)?;
        let requested = optional_hmac_length(vm, algorithm)?;
        let format = key_format(vm, format)?;
        if format != KeyFormat::Raw {
            return reject_named(
                vm,
                "NotSupportedError",
                "HMAC import only supports raw keys",
            );
        }
        let Some(data) = buffer_source(vm, key_data, "import")? else {
            return Err(vm.type_error("SubtleCrypto.importKey requires a BufferSource"));
        };
        let (bytes, bits) = match take_key_material(&data, requested) {
            Ok(taken) => taken,
            Err(KeyCut::Overflow) => return Err(host("HMAC key is too large")),
            Err(_) => {
                return reject_named(vm, "DataError", "HMAC key length is not valid");
            }
        };
        let uses = hmac_usages(vm, usages)?;
        let extractable = vm.to_boolean(extractable)?;
        new_hmac_key(vm, &bytes, hash, bits, extractable, &uses)
    })
}

/// `SubtleCrypto.sign(algorithm, key, data)`.
fn sign<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.sign is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        if name.eq_ignore_ascii_case("Ed25519") {
            return sign_ed25519(vm, key, data);
        }
        if name.eq_ignore_ascii_case("ECDSA") {
            return super::subtle_agree::sign_ecdsa(vm, algorithm, key, data);
        }
        if !name.eq_ignore_ascii_case("HMAC") {
            return reject_named(vm, "NotSupportedError", "Unrecognized signature algorithm");
        }
        let loaded = load_hmac_key(vm, key)?;
        if !loaded.sign {
            return reject_named(
                vm,
                "InvalidAccessError",
                "CryptoKey usages do not include sign",
            );
        }
        let Some(bytes) = buffer_source(vm, data, "sign")? else {
            return Err(vm.type_error("SubtleCrypto.sign requires a BufferSource"));
        };
        let tag = hmac_sign(loaded.hash, &loaded.bytes, &bytes);
        let buffer = new_array_buffer(vm, tag.as_bytes().to_vec())?;
        Ok(Val::from_cell(buffer))
    })
}

/// `SubtleCrypto.verify(algorithm, key, signature, data)`.
///
/// A signature that does not match resolves to `false`. It does not reject.
fn verify<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.verify is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        if name.eq_ignore_ascii_case("Ed25519") {
            return verify_ed25519(vm, key, signature, data);
        }
        if name.eq_ignore_ascii_case("ECDSA") {
            return super::subtle_agree::verify_ecdsa(vm, algorithm, key, signature, data);
        }
        if !name.eq_ignore_ascii_case("HMAC") {
            return reject_named(vm, "NotSupportedError", "Unrecognized signature algorithm");
        }
        let loaded = load_hmac_key(vm, key)?;
        if !loaded.verify {
            return reject_named(
                vm,
                "InvalidAccessError",
                "CryptoKey usages do not include verify",
            );
        }
        let Some(signature) = buffer_source(vm, signature, "verify")? else {
            return Err(vm.type_error("SubtleCrypto.verify requires a signature BufferSource"));
        };
        let Some(bytes) = buffer_source(vm, data, "verify")? else {
            return Err(vm.type_error("SubtleCrypto.verify requires a BufferSource"));
        };
        let matches = hmac_verify(loaded.hash, &loaded.bytes, &bytes, &signature).is_ok();
        Ok(Val::bool(matches))
    })
}

fn is_subtle<'gc>(vm: &Interp<'gc>, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
    branded(vm, this, SUBTLE_BRAND)
}

fn is_crypto<'gc>(vm: &Interp<'gc>, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
    branded(vm, this, CRYPTO_BRAND)
}

fn branded<'gc>(vm: &Interp<'gc>, this: Val<'gc>, brand: u32) -> Result<bool, Fail<'gc>> {
    let Some(cell) = this.cell() else {
        return Ok(false);
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Ok(false);
    }
    let stored = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
    Ok(stored == brand)
}

/// Algorithm name from a DOMString or an algorithm dictionary's `name`.
pub(super) fn algorithm_name<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<String, Fail<'gc>> {
    if vm.is_string(algorithm)? {
        return vm.to_string(algorithm);
    }
    if vm.is_object(algorithm)? {
        let name = vm.get_str(algorithm, "name")?;
        if vm.is_undefined(name) {
            return Err(vm.type_error("Algorithm object is missing a name"));
        }
        return vm.to_string(name);
    }
    Err(vm.type_error("Algorithm identifier must be a string or an object"))
}

/// Spec names, compared ASCII-case-insensitively. `SHA-1` stays the legacy
/// digest; unrecognized names are `NotSupportedError` at the call site.
fn normalize_digest(name: &str) -> Option<DigestAlgorithm> {
    match name.to_ascii_lowercase().as_str() {
        "sha-1" => Some(DigestAlgorithm::Sha1Legacy),
        "sha-256" => Some(DigestAlgorithm::Sha256),
        "sha-384" => Some(DigestAlgorithm::Sha384),
        "sha-512" => Some(DigestAlgorithm::Sha512),
        _ => None,
    }
}

pub(super) fn hmac_import_hash<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<SecureHashAlgorithm, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("HmacImportParams is missing a hash"));
    }
    let hash = vm.get_str(algorithm, "hash")?;
    if vm.is_undefined(hash) {
        return Err(vm.type_error("HmacImportParams is missing a hash"));
    }
    let name = algorithm_name(vm, hash)?;
    match name.to_ascii_lowercase().as_str() {
        "sha-256" => Ok(SecureHashAlgorithm::Sha256),
        "sha-384" => Ok(SecureHashAlgorithm::Sha384),
        "sha-512" => Ok(SecureHashAlgorithm::Sha512),
        _ => reject_named(vm, "NotSupportedError", "Unrecognized HMAC hash"),
    }
}

pub(super) fn optional_hmac_length<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<Option<u32>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Ok(None);
    }
    let value = vm.get_str(algorithm, "length")?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    // Web IDL `[EnforceRange] unsigned long`: non-finite values throw, and
    // every other value is truncated toward zero before the range check.
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return Err(vm.type_error("HMAC length is out of range"));
    }
    let truncated = number.trunc();
    if truncated < 0.0 || truncated > f64::from(u32::MAX) {
        return Err(vm.type_error("HMAC length is out of range"));
    }
    Ok(Some(truncated as u32))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyFormat {
    Raw,
    Pkcs8,
    Spki,
    Jwk,
}

pub(super) fn key_format<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
) -> Result<KeyFormat, Fail<'gc>> {
    if !vm.is_string(format)? {
        return Err(vm.type_error("Key format must be a string"));
    }
    match vm.to_string(format)?.as_str() {
        "raw" => Ok(KeyFormat::Raw),
        "pkcs8" => Ok(KeyFormat::Pkcs8),
        "spki" => Ok(KeyFormat::Spki),
        "jwk" => Ok(KeyFormat::Jwk),
        _ => Err(vm.type_error("Key format is not one of raw, pkcs8, spki, or jwk")),
    }
}

pub(super) struct HmacUsages {
    sign: bool,
    verify: bool,
    names: Vec<&'static str>,
}

pub(super) fn hmac_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
) -> Result<HmacUsages, Fail<'gc>> {
    if !vm.is_object(usages)? {
        return Err(vm.type_error("keyUsages must be a sequence"));
    }
    let length_value = vm.get_str(usages, "length")?;
    let length = vm.to_number(length_value)?;
    let count = crate::value::to_uint32(length);
    let mut parsed = HmacUsages {
        sign: false,
        verify: false,
        names: Vec::new(),
    };
    for index in 0..count {
        let item = vm.get_index(usages, index)?;
        let usage = vm.to_string(item)?;
        match usage.as_str() {
            "sign" if parsed.sign => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "sign" => {
                parsed.sign = true;
                parsed.names.push("sign");
            }
            "verify" if parsed.verify => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "verify" => {
                parsed.verify = true;
                parsed.names.push("verify");
            }
            "encrypt" | "decrypt" | "deriveKey" | "deriveBits" | "wrapKey" | "unwrapKey" => {
                return reject_named(vm, "SyntaxError", "HMAC key usage must be sign or verify");
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    if !parsed.sign && !parsed.verify {
        return reject_named(vm, "SyntaxError", "HMAC key usages must not be empty");
    }
    Ok(parsed)
}

pub(super) enum KeyCut {
    Empty,
    TooLong,
    TruncatedAway,
    Overflow,
}

/// Keeps the first `requested` bits, or the whole key when `requested` is absent.
///
/// Spec: Web Cryptography API Level 2 §31.6.4 steps 6–8. A requested length
/// inside the final byte masks the unused low bits to zero.
pub(super) fn take_key_material(
    data: &[u8],
    requested: Option<u32>,
) -> Result<(Vec<u8>, u32), KeyCut> {
    let Some(bit_len) = data.len().checked_mul(8) else {
        return Err(KeyCut::Overflow);
    };
    let Some(bits) = requested else {
        if data.is_empty() {
            return Err(KeyCut::Empty);
        }
        let bits_u32 = u32::try_from(bit_len).map_err(|_| KeyCut::Overflow)?;
        return Ok((data.to_vec(), bits_u32));
    };
    if bits == 0 || data.is_empty() {
        return Err(KeyCut::Empty);
    }
    let bits_usize = usize::try_from(bits).map_err(|_| KeyCut::Overflow)?;
    if bits_usize > bit_len {
        return Err(KeyCut::TooLong);
    }
    if let Some(limit) = bit_len.checked_sub(8)
        && bits_usize <= limit
    {
        return Err(KeyCut::TruncatedAway);
    }
    let byte_len = bits_usize.div_ceil(8);
    if byte_len > data.len() {
        return Err(KeyCut::TooLong);
    }
    let mut out = data[..byte_len].to_vec();
    let spare = byte_len * 8 - bits_usize;
    if spare > 0 {
        let shift = u32::try_from(spare).map_err(|_| KeyCut::Overflow)?;
        let Some(last) = out.last_mut() else {
            return Err(KeyCut::Empty);
        };
        let Some(mask) = 0xff_u8.checked_shl(shift) else {
            return Err(KeyCut::Overflow);
        };
        *last &= mask;
    }
    Ok((out, bits))
}

struct LoadedHmac {
    hash: SecureHashAlgorithm,
    bytes: Vec<u8>,
    sign: bool,
    verify: bool,
}

pub(super) fn new_hmac_key<'gc>(
    vm: &mut Interp<'gc>,
    bytes: &[u8],
    hash: SecureHashAlgorithm,
    bits: u32,
    extractable: bool,
    usages: &HmacUsages,
) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    let Some(cell) = object.cell() else {
        return Err(host("CryptoKey allocation returned no cell"));
    };
    let encoded = encode_hex(bytes);
    let hash_id = match hash {
        SecureHashAlgorithm::Sha256 => HASH_SHA_256,
        SecureHashAlgorithm::Sha384 => HASH_SHA_384,
        SecureHashAlgorithm::Sha512 => HASH_SHA_512,
    };
    let mut usage_bits = 0_u32;
    if usages.sign {
        usage_bits |= USE_SIGN;
    }
    if usages.verify {
        usage_bits |= USE_VERIFY;
    }
    vm.scope
        .mutate_cell(cell, |object, _| {
            object.primitive_id = KEY_BRAND;
            object.func_id = hash_id;
            object.iter_index = usage_bits;
            "HMAC".clone_into(&mut object.name);
            object.text = encoded;
        })
        .map_err(fail_gc)?;

    let type_name = vm.new_string("secret")?;
    vm.def_val(
        cell,
        &PKey::Str("type".to_owned()),
        type_name,
        false,
        true,
        true,
    )?;
    vm.def_val(
        cell,
        &PKey::Str("extractable".to_owned()),
        Val::bool(extractable),
        false,
        true,
        true,
    )?;

    let algorithm = vm.new_object()?;
    let hmac_name = vm.new_string("HMAC")?;
    vm.create_data_str(algorithm, "name", hmac_name)?;
    vm.create_data_str(algorithm, "length", Val::number(f64::from(bits)))?;
    let hash_object = vm.new_object()?;
    let hash_name = vm.new_string(hash_label(hash))?;
    vm.create_data_str(hash_object, "name", hash_name)?;
    vm.create_data_str(algorithm, "hash", hash_object)?;
    vm.def_val(
        cell,
        &PKey::Str("algorithm".to_owned()),
        algorithm,
        false,
        true,
        true,
    )?;

    let list = vm.new_array()?;
    for (index, name) in usages.names.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| host("too many key usages"))?;
        let usage_name = vm.new_string(name)?;
        vm.create_data_index(list, index, usage_name)?;
    }
    vm.def_val(
        cell,
        &PKey::Str("usages".to_owned()),
        list,
        false,
        true,
        true,
    )?;
    let tag = vm.new_string("CryptoKey")?;
    vm.def_val(cell, &PKey::Sym(SYM_TO_STRING_TAG), tag, false, false, true)?;
    Ok(object)
}

fn hash_label(hash: SecureHashAlgorithm) -> &'static str {
    match hash {
        SecureHashAlgorithm::Sha256 => "SHA-256",
        SecureHashAlgorithm::Sha384 => "SHA-384",
        SecureHashAlgorithm::Sha512 => "SHA-512",
    }
}

fn load_hmac_key<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<LoadedHmac, Fail<'gc>> {
    let Some(cell) = key.cell() else {
        return Err(vm.type_error("CryptoKey is required"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("CryptoKey is required"));
    }
    let (brand, name, hash_id, usages, text) = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        (
            object.primitive_id,
            object.name.clone(),
            object.func_id,
            object.iter_index,
            object.text.clone(),
        )
    };
    if brand != KEY_BRAND {
        return Err(vm.type_error("CryptoKey is required"));
    }
    if name != "HMAC" {
        return reject_named(vm, "InvalidAccessError", "CryptoKey algorithm is not HMAC");
    }
    let hash = match hash_id {
        HASH_SHA_256 => SecureHashAlgorithm::Sha256,
        HASH_SHA_384 => SecureHashAlgorithm::Sha384,
        HASH_SHA_512 => SecureHashAlgorithm::Sha512,
        _ => return Err(host("HMAC key hash is corrupt")),
    };
    Ok(LoadedHmac {
        hash,
        bytes: decode_hex(&text).map_err(host)?,
        sign: usages & USE_SIGN != 0,
        verify: usages & USE_VERIFY != 0,
    })
}

/// `SubtleCrypto.encrypt` for AES-GCM.
///
/// Spec: Web Cryptography API Level 2 §14.3.2 and §29.4.1. The brand check
/// throws. Parameter and cryptographic failures reject the returned promise.
fn encrypt<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.encrypt is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| aes_cipher(vm, algorithm, key, data, true))
}

/// `SubtleCrypto.decrypt` for AES-GCM.
///
/// Spec: Web Cryptography API Level 2 §14.3.3 and §29.4.2. Authentication
/// failure rejects with `OperationError` and returns no plaintext.
fn decrypt<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.decrypt is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| aes_cipher(vm, algorithm, key, data, false))
}

fn aes_cipher<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    if name.eq_ignore_ascii_case("AES-GCM") {
        return aes_gcm_operation(vm, algorithm, key, data, encrypting);
    }
    if name.eq_ignore_ascii_case("AES-CBC") {
        return aes_cbc_operation(vm, algorithm, key, data, encrypting);
    }
    if name.eq_ignore_ascii_case("AES-CTR") {
        return aes_ctr_operation(vm, algorithm, key, data, encrypting);
    }
    if name.eq_ignore_ascii_case("RSA-OAEP") {
        return super::subtle_agree::rsa_oaep_cipher(vm, algorithm, key, data, encrypting);
    }
    reject_named(vm, "NotSupportedError", "Unrecognized cipher algorithm")
}

/// Canonical AES algorithm name, or `None` when `name` is not an AES mode
/// this surface implements.
pub(super) fn aes_algorithm(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("AES-GCM") {
        Some("AES-GCM")
    } else if name.eq_ignore_ascii_case("AES-CBC") {
        Some("AES-CBC")
    } else if name.eq_ignore_ascii_case("AES-CTR") {
        Some("AES-CTR")
    } else if name.eq_ignore_ascii_case("AES-KW") {
        Some("AES-KW")
    } else {
        None
    }
}

/// `SubtleCrypto.wrapKey(format, key, wrappingKey, wrapAlgorithm)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.4 and §30.3.1. The only wrap
/// algorithm is AES-KW. `format` must be `raw`. The key being wrapped must
/// be extractable.
fn wrap_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    format: Val<'gc>,
    key: Val<'gc>,
    wrapping_key: Val<'gc>,
    wrap_algorithm: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.wrapKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        wrap_aes_kw(vm, format, key, wrapping_key, wrap_algorithm)
    })
}

fn wrap_aes_kw<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key: Val<'gc>,
    wrapping_key: Val<'gc>,
    wrap_algorithm: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    let secret = load_secret_key(vm, key)?;
    if !secret.extractable {
        return reject_named(vm, "InvalidAccessError", "CryptoKey is not extractable");
    }
    if !matches!(format, KeyFormat::Raw) {
        return reject_named(vm, "NotSupportedError", "AES-KW only wraps raw keys");
    }
    require_aes_kw(vm, wrap_algorithm)?;
    let kek = load_aes_key(vm, wrapping_key, "AES-KW")?;
    if !kek.wrap {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include wrapKey",
        );
    }
    let wrapped = aes_kw_wrap(&kek.bytes, &secret.bytes).map_err(|error| aes_failure(vm, error))?;
    Ok(Val::from_cell(new_array_buffer(vm, wrapped)?))
}

/// `SubtleCrypto.unwrapKey(...)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.5 and §30.3.2. AES-KW unwraps a
/// raw secret into an AES or HMAC `CryptoKey`. Integrity failure is
/// `OperationError`.
fn unwrap_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    format: Val<'gc>,
    wrapped_key: Val<'gc>,
    unwrapping_key: Val<'gc>,
    unwrap_algorithm: Val<'gc>,
    unwrapped_algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.unwrapKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        unwrap_aes_kw(
            vm,
            format,
            wrapped_key,
            unwrapping_key,
            unwrap_algorithm,
            unwrapped_algorithm,
            extractable,
            usages,
        )
    })
}

fn unwrap_aes_kw<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    wrapped_key: Val<'gc>,
    unwrapping_key: Val<'gc>,
    unwrap_algorithm: Val<'gc>,
    unwrapped_algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    if !matches!(format, KeyFormat::Raw) {
        return reject_named(vm, "NotSupportedError", "AES-KW only unwraps raw keys");
    }
    require_aes_kw(vm, unwrap_algorithm)?;
    let kek = load_aes_key(vm, unwrapping_key, "AES-KW")?;
    if !kek.unwrap {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include unwrapKey",
        );
    }
    let Some(wrapped) = buffer_source(vm, wrapped_key, "unwrap")? else {
        return Err(vm.type_error("Wrapped key must be a BufferSource"));
    };
    let bytes = aes_kw_unwrap(&kek.bytes, &wrapped).map_err(|error| aes_failure(vm, error))?;
    let extractable = vm.to_boolean(extractable)?;
    import_unwrapped(vm, &bytes, unwrapped_algorithm, extractable, usages)
}

fn require_aes_kw<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<(), Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    if name.eq_ignore_ascii_case("AES-KW") {
        Ok(())
    } else {
        reject_named(vm, "NotSupportedError", "Only AES-KW can wrap keys")
    }
}

fn import_unwrapped<'gc>(
    vm: &mut Interp<'gc>,
    bytes: &[u8],
    algorithm: Val<'gc>,
    extractable: bool,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    if let Some(canonical) = aes_algorithm(&name) {
        let bits = u32::try_from(bytes.len().saturating_mul(8)).unwrap_or(0);
        if !matches!(bits, 128 | 192 | 256) {
            return reject_named(vm, "DataError", "Unwrapped AES key has a bad length");
        }
        let uses = aes_usages(vm, usages, canonical)?;
        return new_aes_key(vm, bytes, bits, extractable, &uses, canonical);
    }
    if name.eq_ignore_ascii_case("HMAC") {
        let hash = hmac_import_hash(vm, algorithm)?;
        let requested = optional_hmac_length(vm, algorithm)?;
        let (material, material_bits) = match take_key_material(bytes, requested) {
            Ok(taken) => taken,
            Err(KeyCut::Overflow) => return Err(host("HMAC key is too large")),
            Err(_) => return reject_named(vm, "DataError", "HMAC key length is not valid"),
        };
        let uses = hmac_usages(vm, usages)?;
        return new_hmac_key(vm, &material, hash, material_bits, extractable, &uses);
    }
    reject_named(
        vm,
        "NotSupportedError",
        "Unwrapped key algorithm is not supported",
    )
}

/// `SubtleCrypto.exportKey(format, key)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.9. HMAC and AES secret keys export
/// their raw bytes when `extractable` is true. `pkcs8`, `spki`, and `jwk` are
/// recognized and rejected. Any other format is a `TypeError`.
fn export_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    format: Val<'gc>,
    key: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.exportKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| export_key_bytes(vm, format, key))
}

fn export_key_bytes<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    if let Some(exported) = super::subtle_agree::export_asymmetric(vm, format, key)? {
        return Ok(exported);
    }
    let loaded = load_secret_key(vm, key)?;
    if !loaded.extractable {
        return reject_named(vm, "InvalidAccessError", "CryptoKey is not extractable");
    }
    match format {
        KeyFormat::Raw => {
            let buffer = new_array_buffer(vm, loaded.bytes)?;
            Ok(Val::from_cell(buffer))
        }
        KeyFormat::Pkcs8 | KeyFormat::Spki | KeyFormat::Jwk => reject_named(
            vm,
            "NotSupportedError",
            "Key export format is not supported",
        ),
    }
}

struct SecretKeyBytes {
    bytes: Vec<u8>,
    extractable: bool,
}

/// Raw bytes of an HMAC or AES `CryptoKey`, plus its `extractable` flag.
fn load_secret_key<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<SecretKeyBytes, Fail<'gc>> {
    let Some(cell) = key.cell() else {
        return Err(vm.type_error("CryptoKey is required"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("CryptoKey is required"));
    }
    let (brand, name, text) = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        (
            object.primitive_id,
            object.name.clone(),
            object.text.clone(),
        )
    };
    if brand != KEY_BRAND {
        return Err(vm.type_error("CryptoKey is required"));
    }
    if name != "HMAC"
        && aes_algorithm(&name).is_none()
        && name != "HKDF"
        && name != "PBKDF2"
        && name != "Ed25519"
    {
        return reject_named(
            vm,
            "NotSupportedError",
            "CryptoKey algorithm cannot be exported",
        );
    }
    let extractable_value = vm.get_str(key, "extractable")?;
    let extractable = vm.to_boolean(extractable_value)?;
    Ok(SecretKeyBytes {
        bytes: decode_hex(&text).map_err(host)?,
        extractable,
    })
}

/// `SubtleCrypto.generateKey(algorithm, extractable, keyUsages)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.6 and §28–§29 AES key generation.
/// AES-GCM, AES-CBC, and AES-CTR share `AesKeyGenParams`.
fn generate_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.generateKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        if name.eq_ignore_ascii_case("X25519") {
            return super::subtle_agree::generate_x25519(vm, extractable, usages);
        }
        if name.eq_ignore_ascii_case("ECDSA") {
            return super::subtle_agree::generate_ecdsa(vm, algorithm, extractable, usages);
        }
        let Some(canonical) = aes_algorithm(&name) else {
            return reject_named(
                vm,
                "NotSupportedError",
                "Unrecognized key generation algorithm",
            );
        };
        generate_aes(vm, algorithm, extractable, usages, canonical)
    })
}

fn generate_aes<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    name: &'static str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = aes_generation_length(vm, algorithm)?;
    let uses = aes_usages(vm, usages, name)?;
    let extractable = vm.to_boolean(extractable)?;
    let mut bytes = vec![0_u8; (bits / 8) as usize];
    fill_os_random(&mut bytes).map_err(host)?;
    new_aes_key(vm, &bytes, bits, extractable, &uses, name)
}

/// `AesKeyGenParams.length`. 128, 192, or 256 are the only AES widths.
pub(super) fn aes_generation_length<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<u32, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("AES key generation requires a length"));
    }
    let length = vm.get_str(algorithm, "length")?;
    if vm.is_undefined(length) {
        return Err(vm.type_error("AES key generation requires a length"));
    }
    let number = vm.to_number(length)?;
    if !number.is_finite() || number.fract() != 0.0 || !(0.0..=65535.0).contains(&number) {
        return Err(vm.type_error("AES length is out of range"));
    }
    let bits = number as u32;
    if !matches!(bits, 128 | 192 | 256) {
        return reject_named(vm, "OperationError", "AES length must be 128, 192, or 256");
    }
    Ok(bits)
}

fn aes_gcm_operation<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = algorithm_name(vm, algorithm)?;
    if !name.eq_ignore_ascii_case("AES-GCM") {
        return reject_named(vm, "NotSupportedError", "Unrecognized cipher algorithm");
    }
    let loaded = load_aes_key(vm, key, "AES-GCM")?;
    if encrypting && !loaded.encrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include encrypt",
        );
    }
    if !encrypting && !loaded.decrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include decrypt",
        );
    }
    let params = aes_gcm_parameters(vm, algorithm)?;
    let verb = if encrypting { "encrypt" } else { "decrypt" };
    let Some(bytes) = buffer_source(vm, data, verb)? else {
        return Err(vm.type_error("SubtleCrypto cipher data must be a BufferSource"));
    };
    let parameters = AesGcmParameters::new(&params.iv, &params.additional_data, params.tag_length);
    let output = if encrypting {
        aes_gcm_encrypt(&loaded.bytes, parameters, &bytes)
    } else {
        aes_gcm_decrypt(&loaded.bytes, parameters, &bytes)
    };
    let output = output.map_err(|error| aes_failure(vm, error))?;
    let buffer = new_array_buffer(vm, output)?;
    Ok(Val::from_cell(buffer))
}

struct AesGcmCall {
    iv: Vec<u8>,
    additional_data: Vec<u8>,
    tag_length: AesGcmTagLength,
}

fn aes_gcm_parameters<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<AesGcmCall, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("AES-GCM parameters require an iv"));
    }
    let iv_value = vm.get_str(algorithm, "iv")?;
    if vm.is_undefined(iv_value) {
        return Err(vm.type_error("AES-GCM parameters require an iv"));
    }
    let Some(iv) = buffer_source(vm, iv_value, "AES-GCM")? else {
        return Err(vm.type_error("AES-GCM iv must be a BufferSource"));
    };
    let additional_data = optional_buffer(vm, algorithm, "additionalData")?;
    let tag_bits = optional_tag_length(vm, algorithm)?;
    let tag_length = AesGcmTagLength::try_from(tag_bits).map_err(|error| aes_failure(vm, error))?;
    Ok(AesGcmCall {
        iv,
        additional_data,
        tag_length,
    })
}

fn optional_buffer<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    name: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let value = vm.get_str(algorithm, name)?;
    if vm.is_undefined(value) {
        return Ok(Vec::new());
    }
    buffer_source(vm, value, "AES-GCM")?
        .ok_or_else(|| vm.type_error(&format!("AES-GCM {name} must be a BufferSource")))
}

fn optional_tag_length<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<u32, Fail<'gc>> {
    let value = vm.get_str(algorithm, "tagLength")?;
    if vm.is_undefined(value) {
        return Ok(AesGcmTagLength::Bits128.bits());
    }
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.fract() != 0.0 || !(0.0..=255.0).contains(&number) {
        return Err(vm.type_error("AES-GCM tagLength is out of range"));
    }
    Ok(number as u32)
}

fn aes_failure<'gc>(vm: &mut Interp<'gc>, error: CryptoError) -> Fail<'gc> {
    let name = match error {
        CryptoError::InvalidAesKeyLength { .. } => "DataError",
        _ => "OperationError",
    };
    match vm.dom_exception_value(name, &error.to_string()) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}

/// Raw AES `importKey` for `AES-GCM` and `AES-CBC`.
///
/// Spec: Web Cryptography API Level 2 §28.4.4 and §29.4.4. The key is 128,
/// 192, or 256 bits. A dictionary `length` must match those bits. Usages are
/// `encrypt` and `decrypt`.
fn import_aes<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    algorithm: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    name: &'static str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    if format != KeyFormat::Raw {
        return reject_named(
            vm,
            "NotSupportedError",
            &format!("{name} import only supports raw keys"),
        );
    }
    let Some(data) = buffer_source(vm, key_data, "import")? else {
        return Err(vm.type_error("SubtleCrypto.importKey requires a BufferSource"));
    };
    let (bytes, bits) = aes_key_material(vm, &data, name)?;
    if vm.is_object(algorithm)? {
        let length_value = vm.get_str(algorithm, "length")?;
        if !vm.is_undefined(length_value) {
            let number = vm.to_number(length_value)?;
            if number != f64::from(bits) {
                return reject_named(
                    vm,
                    "DataError",
                    &format!("{name} length does not match the key"),
                );
            }
        }
    }
    let uses = aes_usages(vm, usages, name)?;
    let extractable = vm.to_boolean(extractable)?;
    new_aes_key(vm, &bytes, bits, extractable, &uses, name)
}

/// `SubtleCrypto` AES-CBC encrypt or decrypt.
///
/// Spec: Web Cryptography API Level 2 §28.4. The `iv` is 16 bytes. Padding
/// failure rejects with `OperationError`.
fn aes_cbc_operation<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_aes_key(vm, key, "AES-CBC")?;
    if encrypting && !loaded.encrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include encrypt",
        );
    }
    if !encrypting && !loaded.decrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include decrypt",
        );
    }
    let iv = aes_cbc_iv(vm, algorithm)?;
    let verb = if encrypting { "encrypt" } else { "decrypt" };
    let Some(bytes) = buffer_source(vm, data, verb)? else {
        return Err(vm.type_error("SubtleCrypto cipher data must be a BufferSource"));
    };
    let output = if encrypting {
        aes_cbc_encrypt(&loaded.bytes, &iv, &bytes)
    } else {
        aes_cbc_decrypt(&loaded.bytes, &iv, &bytes)
    };
    let output = output.map_err(|error| aes_failure(vm, error))?;
    let buffer = new_array_buffer(vm, output)?;
    Ok(Val::from_cell(buffer))
}

fn aes_cbc_iv<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<Vec<u8>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("AES-CBC parameters require an iv"));
    }
    let iv_value = vm.get_str(algorithm, "iv")?;
    if vm.is_undefined(iv_value) {
        return Err(vm.type_error("AES-CBC parameters require an iv"));
    }
    let Some(iv) = buffer_source(vm, iv_value, "AES-CBC")? else {
        return Err(vm.type_error("AES-CBC iv must be a BufferSource"));
    };
    Ok(iv)
}

/// `SubtleCrypto` AES-CTR encrypt or decrypt.
///
/// Spec: Web Cryptography API Level 2 §27.7. `counter` is 16 bytes and
/// `length` is the number of low bits that increment, from 1 through 128.
fn aes_ctr_operation<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_aes_key(vm, key, "AES-CTR")?;
    if encrypting && !loaded.encrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include encrypt",
        );
    }
    if !encrypting && !loaded.decrypt {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include decrypt",
        );
    }
    let (counter, length_bits) = aes_ctr_parameters(vm, algorithm)?;
    let verb = if encrypting { "encrypt" } else { "decrypt" };
    let Some(bytes) = buffer_source(vm, data, verb)? else {
        return Err(vm.type_error("SubtleCrypto cipher data must be a BufferSource"));
    };
    let parameters = AesCtrParameters::new(&counter, length_bits);
    let output = if encrypting {
        aes_ctr_encrypt(&loaded.bytes, parameters, &bytes)
    } else {
        aes_ctr_decrypt(&loaded.bytes, parameters, &bytes)
    };
    let output = output.map_err(|error| aes_failure(vm, error))?;
    let buffer = new_array_buffer(vm, output)?;
    Ok(Val::from_cell(buffer))
}

fn aes_ctr_parameters<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<(Vec<u8>, u32), Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("AES-CTR parameters require a counter"));
    }
    let counter_value = vm.get_str(algorithm, "counter")?;
    if vm.is_undefined(counter_value) {
        return Err(vm.type_error("AES-CTR parameters require a counter"));
    }
    let Some(counter) = buffer_source(vm, counter_value, "AES-CTR")? else {
        return Err(vm.type_error("AES-CTR counter must be a BufferSource"));
    };
    let length_value = vm.get_str(algorithm, "length")?;
    if vm.is_undefined(length_value) {
        return Err(vm.type_error("AES-CTR parameters require a length"));
    }
    let number = vm.to_number(length_value)?;
    if !number.is_finite() || number.fract() != 0.0 || !(0.0..=255.0).contains(&number) {
        return Err(vm.type_error("AES-CTR length is out of range"));
    }
    Ok((counter, number as u32))
}

fn aes_key_material<'gc>(
    vm: &mut Interp<'gc>,
    data: &[u8],
    name: &str,
) -> Result<(Vec<u8>, u32), Fail<'gc>> {
    let bits = match data.len() {
        16 => 128,
        24 => 192,
        32 => 256,
        _ => {
            return reject_named(
                vm,
                "DataError",
                &format!("{name} key length is not 128, 192, or 256 bits"),
            );
        }
    };
    Ok((data.to_vec(), bits))
}

pub(super) struct AesUsages {
    encrypt: bool,
    decrypt: bool,
    wrap: bool,
    unwrap: bool,
    names: Vec<&'static str>,
}

struct LoadedAes {
    bytes: Vec<u8>,
    encrypt: bool,
    decrypt: bool,
    wrap: bool,
    unwrap: bool,
}

pub(super) fn aes_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
    name: &str,
) -> Result<AesUsages, Fail<'gc>> {
    if !vm.is_object(usages)? {
        return Err(vm.type_error("keyUsages must be a sequence"));
    }
    let length_value = vm.get_str(usages, "length")?;
    let length = vm.to_number(length_value)?;
    let count = crate::value::to_uint32(length);
    let mut parsed = AesUsages {
        encrypt: false,
        decrypt: false,
        wrap: false,
        unwrap: false,
        names: Vec::new(),
    };
    for index in 0..count {
        let item = vm.get_index(usages, index)?;
        let usage = vm.to_string(item)?;
        match usage.as_str() {
            "encrypt" | "decrypt" if name == "AES-KW" => {
                return reject_named(
                    vm,
                    "SyntaxError",
                    "AES-KW key usage must be wrapKey or unwrapKey",
                );
            }
            "encrypt" if parsed.encrypt => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "encrypt" => {
                parsed.encrypt = true;
                parsed.names.push("encrypt");
            }
            "decrypt" if parsed.decrypt => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "decrypt" => {
                parsed.decrypt = true;
                parsed.names.push("decrypt");
            }
            "wrapKey" if name == "AES-KW" && parsed.wrap => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "wrapKey" if name == "AES-KW" => {
                parsed.wrap = true;
                parsed.names.push("wrapKey");
            }
            "unwrapKey" if name == "AES-KW" && parsed.unwrap => {
                return reject_named(vm, "SyntaxError", "Duplicate key usage");
            }
            "unwrapKey" if name == "AES-KW" => {
                parsed.unwrap = true;
                parsed.names.push("unwrapKey");
            }
            "wrapKey" | "unwrapKey" => {
                return reject_named(
                    vm,
                    "NotSupportedError",
                    &format!("{name} wrapKey is not implemented"),
                );
            }
            "sign" | "verify" | "deriveKey" | "deriveBits" => {
                return reject_named(
                    vm,
                    "SyntaxError",
                    &format!("{name} key usage must be encrypt or decrypt"),
                );
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    let present = if name == "AES-KW" {
        parsed.wrap || parsed.unwrap
    } else {
        parsed.encrypt || parsed.decrypt
    };
    if !present {
        return reject_named(
            vm,
            "SyntaxError",
            &format!("{name} key usages must not be empty"),
        );
    }
    Ok(parsed)
}

pub(super) fn new_aes_key<'gc>(
    vm: &mut Interp<'gc>,
    bytes: &[u8],
    bits: u32,
    extractable: bool,
    usages: &AesUsages,
    name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    let Some(cell) = object.cell() else {
        return Err(host("CryptoKey allocation returned no cell"));
    };
    let encoded = encode_hex(bytes);
    let mut usage_bits = 0_u32;
    if usages.encrypt {
        usage_bits |= USE_ENCRYPT;
    }
    if usages.decrypt {
        usage_bits |= USE_DECRYPT;
    }
    if usages.wrap {
        usage_bits |= USE_WRAP;
    }
    if usages.unwrap {
        usage_bits |= USE_UNWRAP;
    }
    vm.scope
        .mutate_cell(cell, |object, _| {
            object.primitive_id = KEY_BRAND;
            object.iter_index = usage_bits;
            name.clone_into(&mut object.name);
            object.text = encoded;
        })
        .map_err(fail_gc)?;
    let type_name = vm.new_string("secret")?;
    vm.def_val(
        cell,
        &PKey::Str("type".to_owned()),
        type_name,
        false,
        true,
        true,
    )?;
    vm.def_val(
        cell,
        &PKey::Str("extractable".to_owned()),
        Val::bool(extractable),
        false,
        true,
        true,
    )?;
    let algorithm = vm.new_object()?;
    let aes_name = vm.new_string(name)?;
    vm.create_data_str(algorithm, "name", aes_name)?;
    vm.create_data_str(algorithm, "length", Val::number(f64::from(bits)))?;
    vm.def_val(
        cell,
        &PKey::Str("algorithm".to_owned()),
        algorithm,
        false,
        true,
        true,
    )?;
    let list = vm.new_array()?;
    for (index, name) in usages.names.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| host("too many key usages"))?;
        let usage_name = vm.new_string(name)?;
        vm.create_data_index(list, index, usage_name)?;
    }
    vm.def_val(
        cell,
        &PKey::Str("usages".to_owned()),
        list,
        false,
        true,
        true,
    )?;
    let tag = vm.new_string("CryptoKey")?;
    vm.def_val(cell, &PKey::Sym(SYM_TO_STRING_TAG), tag, false, false, true)?;
    Ok(object)
}

fn load_aes_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: &str,
) -> Result<LoadedAes, Fail<'gc>> {
    let Some(cell) = key.cell() else {
        return Err(vm.type_error("CryptoKey is required"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("CryptoKey is required"));
    }
    let (brand, name, usages, text) = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        (
            object.primitive_id,
            object.name.clone(),
            object.iter_index,
            object.text.clone(),
        )
    };
    if brand != KEY_BRAND {
        return Err(vm.type_error("CryptoKey is required"));
    }
    if name != expected {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey algorithm is not {expected}"),
        );
    }
    Ok(LoadedAes {
        bytes: decode_hex(&text).map_err(host)?,
        encrypt: usages & USE_ENCRYPT != 0,
        decrypt: usages & USE_DECRYPT != 0,
        wrap: usages & USE_WRAP != 0,
        unwrap: usages & USE_UNWRAP != 0,
    })
}

/// `SubtleCrypto.deriveBits(algorithm, baseKey, length)`.
///
/// Spec: Web Cryptography API Level 2 §14.3.8, §33.4.1 (HKDF), and §34.4.1
/// (PBKDF2). `length` is a bit count. Null and a non-multiple of 8 reject.
/// SHA-1 is not a derivation hash in `ae-storage`.
fn derive_bits<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.deriveBits is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        if name.eq_ignore_ascii_case("HKDF") {
            return derive_hkdf(vm, algorithm, key, length);
        }
        if name.eq_ignore_ascii_case("PBKDF2") {
            return derive_pbkdf2(vm, algorithm, key, length);
        }
        if name.eq_ignore_ascii_case("X25519") {
            return super::subtle_agree::derive_x25519_bits(vm, algorithm, key, length);
        }
        reject_named(vm, "NotSupportedError", "Unrecognized derivation algorithm")
    })
}

fn derive_hkdf<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_derivation_key(vm, key, "HKDF", USE_DERIVE_BITS, "deriveBits")?;
    let hash = derivation_hash(vm, algorithm, "HKDF")?;
    let salt = required_bytes(vm, algorithm, "salt", "HKDF")?;
    let info = required_bytes(vm, algorithm, "info", "HKDF")?;
    let bytes = derive_byte_length(vm, length)?;
    let mut out = vec![0_u8; bytes];
    hkdf_derive(hash, &salt, &loaded, &info, &mut out).map_err(|error| kdf_failure(vm, error))?;
    let buffer = new_array_buffer(vm, out)?;
    Ok(Val::from_cell(buffer))
}

fn derive_pbkdf2<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    length: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_derivation_key(vm, key, "PBKDF2", USE_DERIVE_BITS, "deriveBits")?;
    let hash = derivation_hash(vm, algorithm, "PBKDF2")?;
    let salt = required_bytes(vm, algorithm, "salt", "PBKDF2")?;
    let iterations = pbkdf2_iterations(vm, algorithm)?;
    let bytes = derive_byte_length(vm, length)?;
    let mut out = vec![0_u8; bytes];
    pbkdf2_derive(hash, iterations, &salt, &loaded, &mut out)
        .map_err(|error| kdf_failure(vm, error))?;
    let buffer = new_array_buffer(vm, out)?;
    Ok(Val::from_cell(buffer))
}

pub(super) fn derivation_hash<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    which: &str,
) -> Result<SecureHashAlgorithm, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error(&format!("{which} parameters are missing a hash")));
    }
    let hash = vm.get_str(algorithm, "hash")?;
    if vm.is_undefined(hash) {
        return Err(vm.type_error(&format!("{which} parameters are missing a hash")));
    }
    let name = algorithm_name(vm, hash)?;
    match name.to_ascii_lowercase().as_str() {
        "sha-256" => Ok(SecureHashAlgorithm::Sha256),
        "sha-384" => Ok(SecureHashAlgorithm::Sha384),
        "sha-512" => Ok(SecureHashAlgorithm::Sha512),
        "sha-1" => reject_named(vm, "NotSupportedError", "SHA-1 derivation is not supported"),
        _ => reject_named(vm, "NotSupportedError", "Unrecognized derivation hash"),
    }
}

pub(super) fn required_bytes<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    field: &str,
    which: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error(&format!("{which} parameters are missing {field}")));
    }
    let value = vm.get_str(algorithm, field)?;
    if vm.is_undefined(value) {
        return Err(vm.type_error(&format!("{which} parameters are missing {field}")));
    }
    let Some(bytes) = buffer_source(vm, value, "deriveBits")? else {
        return Err(vm.type_error(&format!("{which} {field} must be a BufferSource")));
    };
    Ok(bytes)
}

pub(super) fn pbkdf2_iterations<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<NonZeroU32, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("PBKDF2 parameters are missing iterations"));
    }
    let value = vm.get_str(algorithm, "iterations")?;
    if vm.is_undefined(value) {
        return Err(vm.type_error("PBKDF2 parameters are missing iterations"));
    }
    let number = vm.to_number(value)?;
    if !number.is_finite() || number < 0.0 || number > f64::from(u32::MAX) {
        return Err(vm.type_error("PBKDF2 iterations are out of range"));
    }
    let count = number.trunc() as u32;
    NonZeroU32::new(count).map_or_else(
        || {
            reject_named(
                vm,
                "OperationError",
                "PBKDF2 iterations must be greater than zero",
            )
        },
        Ok,
    )
}

fn derive_byte_length<'gc>(vm: &mut Interp<'gc>, length: Val<'gc>) -> Result<usize, Fail<'gc>> {
    if vm.is_undefined(length) || vm.is_null(length) {
        return reject_named(
            vm,
            "OperationError",
            "deriveBits length is required for this algorithm",
        );
    }
    let number = vm.to_number(length)?;
    if !number.is_finite() || number < 0.0 || number > f64::from(u32::MAX) {
        return Err(vm.type_error("deriveBits length is out of range"));
    }
    let bits = number.trunc() as u32;
    if !bits.is_multiple_of(8) {
        return reject_named(
            vm,
            "OperationError",
            "deriveBits length must be a multiple of 8",
        );
    }
    usize::try_from(bits / 8).map_err(|_| host("deriveBits length overflow"))
}

pub(super) fn kdf_failure<'gc>(vm: &mut Interp<'gc>, error: CryptoError) -> Fail<'gc> {
    match vm.dom_exception_value("OperationError", &error.to_string()) {
        Ok(value) => Fail::Throw(value),
        Err(fail) => fail,
    }
}

pub(super) fn load_derivation_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: &str,
    usage: u32,
    usage_name: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let (name, usages, text) = load_branded_key(vm, key)?;
    if name != expected {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey algorithm is not {expected}"),
        );
    }
    if usages & usage == 0 {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey usages do not include {usage_name}"),
        );
    }
    decode_hex(&text).map_err(host)
}

fn import_derivation_key<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    name: &'static str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    if format != KeyFormat::Raw {
        return reject_named(
            vm,
            "NotSupportedError",
            &format!("{name} import only supports raw keys"),
        );
    }
    let Some(bytes) = buffer_source(vm, key_data, "import")? else {
        return Err(vm.type_error("SubtleCrypto.importKey requires a BufferSource"));
    };
    let (bits, names) = derivation_usages(vm, usages, name)?;
    let extractable = vm.to_boolean(extractable)?;
    install_named_key(vm, name, &bytes, bits, 0, extractable, "secret", &names)
}

fn derivation_usages<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
    name: &str,
) -> Result<(u32, Vec<&'static str>), Fail<'gc>> {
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
            "encrypt" | "decrypt" | "sign" | "verify" | "wrapKey" | "unwrapKey" => {
                return reject_named(
                    vm,
                    "SyntaxError",
                    &format!("{name} key usage must be deriveBits or deriveKey"),
                );
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    if bits == 0 {
        return reject_named(
            vm,
            "SyntaxError",
            &format!("{name} key usages must not be empty"),
        );
    }
    Ok((bits, names))
}

/// `SubtleCrypto.deriveKey(algorithm, baseKey, derivedKeyType, extractable, keyUsages)`.
///
/// HKDF and PBKDF2 derive an HMAC or AES key. X25519 derives one from the
/// shared secret. The base key must include `deriveKey`.
fn derive_key<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    base_key: Val<'gc>,
    derived: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.deriveKey is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        super::subtle_agree::derive_key(vm, algorithm, base_key, derived, extractable, usages)
    })
}

fn sign_ed25519<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_ed25519_key(vm, key, ED25519_PRIVATE, USE_SIGN, "sign")?;
    let Some(message) = buffer_source(vm, data, "sign")? else {
        return Err(vm.type_error("SubtleCrypto.sign requires a BufferSource"));
    };
    let seed: [u8; 32] = loaded
        .try_into()
        .map_err(|_| host("Ed25519 private key is corrupt"))?;
    let signing = Ed25519SigningKey::from_seed(&seed).map_err(|error| kdf_failure(vm, error))?;
    let signature = signing
        .sign(&message)
        .map_err(|error| kdf_failure(vm, error))?;
    let buffer = new_array_buffer(vm, signature.to_vec())?;
    Ok(Val::from_cell(buffer))
}

fn verify_ed25519<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let loaded = load_ed25519_key(vm, key, ED25519_PUBLIC, USE_VERIFY, "verify")?;
    let Some(signature) = buffer_source(vm, signature, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a signature BufferSource"));
    };
    let Some(message) = buffer_source(vm, data, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a BufferSource"));
    };
    let Ok(public): Result<[u8; 32], _> = loaded.try_into() else {
        return Err(host("Ed25519 public key is corrupt"));
    };
    if signature.len() != 64 {
        return Ok(Val::bool(false));
    }
    let mut signature_bytes = [0_u8; 64];
    signature_bytes.copy_from_slice(&signature);
    Ok(Val::bool(ed25519_verify(
        &public,
        &message,
        &signature_bytes,
    )))
}

fn import_ed25519<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key_data: Val<'gc>,
    extractable: Val<'gc>,
    usages: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    if format != KeyFormat::Raw {
        return reject_named(
            vm,
            "NotSupportedError",
            "Ed25519 import only supports raw keys",
        );
    }
    let Some(bytes) = buffer_source(vm, key_data, "import")? else {
        return Err(vm.type_error("SubtleCrypto.importKey requires a BufferSource"));
    };
    if bytes.len() != 32 {
        return reject_named(vm, "DataError", "Ed25519 raw key must be 32 bytes");
    }
    let (func_id, usage_bit, key_type, names) = ed25519_import_usage(vm, usages)?;
    let extractable = vm.to_boolean(extractable)?;
    install_named_key(
        vm,
        "Ed25519",
        &bytes,
        usage_bit,
        func_id,
        extractable,
        key_type,
        &names,
    )
}

fn ed25519_import_usage<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
) -> Result<(u32, u32, &'static str, Vec<&'static str>), Fail<'gc>> {
    let mut sign = false;
    let mut verify = false;
    for usage in usage_strings(vm, usages)? {
        match usage.as_str() {
            "sign" if sign => return reject_named(vm, "SyntaxError", "Duplicate key usage"),
            "sign" => sign = true,
            "verify" if verify => return reject_named(vm, "SyntaxError", "Duplicate key usage"),
            "verify" => verify = true,
            "encrypt" | "decrypt" | "deriveKey" | "deriveBits" | "wrapKey" | "unwrapKey" => {
                return reject_named(
                    vm,
                    "SyntaxError",
                    "Ed25519 key usage must be sign or verify",
                );
            }
            _ => return Err(vm.type_error("Key usage is not a recognized KeyUsage")),
        }
    }
    if sign && verify {
        return reject_named(
            vm,
            "SyntaxError",
            "Ed25519 key cannot be both a private and a public key",
        );
    }
    if sign {
        return Ok((ED25519_PRIVATE, USE_SIGN, "private", vec!["sign"]));
    }
    if verify {
        return Ok((ED25519_PUBLIC, USE_VERIFY, "public", vec!["verify"]));
    }
    reject_named(vm, "SyntaxError", "Ed25519 key usages must not be empty")
}

fn load_ed25519_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    func_id: u32,
    usage_bit: u32,
    operation: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let (name, stored_id, usages, text) = load_branded_key_id(vm, key)?;
    if name != "Ed25519" {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey algorithm is not Ed25519",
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

pub(super) fn usage_strings<'gc>(
    vm: &mut Interp<'gc>,
    usages: Val<'gc>,
) -> Result<Vec<String>, Fail<'gc>> {
    if !vm.is_object(usages)? {
        return Err(vm.type_error("keyUsages must be a sequence"));
    }
    let length_value = vm.get_str(usages, "length")?;
    let length = vm.to_number(length_value)?;
    let count = crate::value::to_uint32(length);
    let mut names = Vec::new();
    for index in 0..count {
        let item = vm.get_index(usages, index)?;
        names.push(vm.to_string(item)?);
    }
    Ok(names)
}

fn load_branded_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
) -> Result<(String, u32, String), Fail<'gc>> {
    let (name, _func_id, usages, text) = load_branded_key_id(vm, key)?;
    Ok((name, usages, text))
}

pub(super) fn load_branded_key_id<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
) -> Result<(String, u32, u32, String), Fail<'gc>> {
    let Some(cell) = key.cell() else {
        return Err(vm.type_error("CryptoKey is required"));
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Err(vm.type_error("CryptoKey is required"));
    }
    let (brand, name, func_id, usages, text) = {
        let object = vm.scope.get(cell).map_err(fail_gc)?;
        (
            object.primitive_id,
            object.name.clone(),
            object.func_id,
            object.iter_index,
            object.text.clone(),
        )
    };
    if brand != KEY_BRAND {
        return Err(vm.type_error("CryptoKey is required"));
    }
    Ok((name, func_id, usages, text))
}

pub(super) fn install_named_key<'gc>(
    vm: &mut Interp<'gc>,
    name: &str,
    bytes: &[u8],
    usage_bits: u32,
    func_id: u32,
    extractable: bool,
    key_type: &str,
    usage_names: &[&str],
) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    let Some(cell) = object.cell() else {
        return Err(host("CryptoKey allocation returned no cell"));
    };
    let encoded = encode_hex(bytes);
    vm.scope
        .mutate_cell(cell, |object, _| {
            object.primitive_id = KEY_BRAND;
            object.func_id = func_id;
            object.iter_index = usage_bits;
            name.clone_into(&mut object.name);
            object.text = encoded;
        })
        .map_err(fail_gc)?;
    let type_name = vm.new_string(key_type)?;
    vm.def_val(
        cell,
        &PKey::Str("type".to_owned()),
        type_name,
        false,
        true,
        true,
    )?;
    vm.def_val(
        cell,
        &PKey::Str("extractable".to_owned()),
        Val::bool(extractable),
        false,
        true,
        true,
    )?;
    let algorithm = vm.new_object()?;
    let algorithm_name = vm.new_string(name)?;
    vm.create_data_str(algorithm, "name", algorithm_name)?;
    vm.def_val(
        cell,
        &PKey::Str("algorithm".to_owned()),
        algorithm,
        false,
        true,
        true,
    )?;
    let list = vm.new_array()?;
    for (index, usage) in usage_names.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| host("too many key usages"))?;
        let usage_name = vm.new_string(usage)?;
        vm.create_data_index(list, index, usage_name)?;
    }
    vm.def_val(
        cell,
        &PKey::Str("usages".to_owned()),
        list,
        false,
        true,
        true,
    )?;
    let tag = vm.new_string("CryptoKey")?;
    vm.def_val(cell, &PKey::Sym(SYM_TO_STRING_TAG), tag, false, false, true)?;
    Ok(object)
}

pub(super) fn reject_named<'gc, T>(
    vm: &mut Interp<'gc>,
    name: &str,
    message: &str,
) -> Result<T, Fail<'gc>> {
    Err(Fail::Throw(vm.dom_exception_value(name, message)?))
}

fn promise_of<'gc>(
    vm: &mut Interp<'gc>,
    work: impl FnOnce(&mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let promise = vm.new_async_promise()?;
    match work(vm) {
        Ok(value) => vm.resolve_promise(promise, value)?,
        Err(Fail::Throw(reason)) => vm.reject_promise(promise, reason)?,
        Err(fail @ Fail::Host(_)) => return Err(fail),
    }
    Ok(Val::from_cell(promise))
}

fn ordinary<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let cell = scope.alloc(JsCell::ordinary())?;
    scope.write_field(cell, |value| &value.proto, Some(proto))?;
    Ok(cell)
}

fn def_tag<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    text: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        text.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        obj,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

pub(super) fn new_array_buffer<'gc>(
    vm: &mut Interp<'gc>,
    bytes: Vec<u8>,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let len = bytes.len() as f64;
    let handle = vm
        .scope
        .insert_external(ExternalTypeTag::BACKING_STORE, bytes)
        .map_err(fail_gc)?;
    let proto = vm.array_buffer_proto;
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
        cell.proto = token.field(proto);
        cell.primitive_id = handle.raw();
        cell.length = len;
        cell
    })?;
    vm.scope.finalization_register(
        vm.buffer_registry,
        cell.erase(),
        u64::from(handle.raw()),
        None,
        Some(u64::from(handle.raw())),
    );
    Ok(cell)
}

fn array_buffer_bytes<'gc>(vm: &Interp<'gc>, cell: Gc<'gc, JsCell>) -> Result<Vec<u8>, Fail<'gc>> {
    let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
    if handle == 0 {
        return Ok(Vec::new());
    }
    vm.scope
        .external::<Vec<u8>>(
            ExternalHandle::from_raw(handle),
            ExternalTypeTag::BACKING_STORE,
        )
        .cloned()
        .map_err(fail_gc)
}

/// Bytes of a Web IDL `BufferSource`, or `None` when `value` is not one.
///
/// A detached buffer or an out-of-range view is a `TypeError`. `what` is the
/// verb in that message (`digest`, `sign`, `import`).
pub(super) fn buffer_source<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    what: &str,
) -> Result<Option<Vec<u8>>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    let kind = vm.kind(cell)?;
    match kind {
        KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER => {
            let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
            if handle == 0 {
                return Err(vm.type_error(&format!("Cannot {what} a detached ArrayBuffer")));
            }
            Ok(Some(array_buffer_bytes(vm, cell)?))
        }
        KIND_TYPED_ARRAY | KIND_DATA_VIEW => {
            let target = vm
                .scope
                .read_field(cell, |object| &object.target)
                .map_err(fail_gc)?;
            let Some(buffer) = target else {
                return Err(vm.type_error(&format!("Cannot {what} a detached view")));
            };
            let handle = vm.scope.get(buffer).map_err(fail_gc)?.primitive_id;
            if handle == 0 {
                return Err(vm.type_error(&format!("Cannot {what} a detached view")));
            }
            let bytes = array_buffer_bytes(vm, buffer)?;
            let (offset, length) = if kind == KIND_DATA_VIEW {
                let view = vm.scope.get(cell).map_err(fail_gc)?;
                (view.number, view.length)
            } else {
                let (offset, element, count) = {
                    let view = vm.scope.get(cell).map_err(fail_gc)?;
                    (view.number, view.primitive_id, view.length)
                };
                let size = crate::buffer::element_size(element) as f64;
                let count = if count.is_nan() {
                    (bytes.len() as f64 - offset) / size
                } else {
                    count
                };
                (offset, count * size)
            };
            let start = to_offset(offset);
            let end = to_offset(offset + length);
            if start > end || end > bytes.len() {
                return Err(vm.type_error(&format!("Cannot {what} an out-of-range view")));
            }
            Ok(Some(bytes[start..end].to_vec()))
        }
        _ => Ok(None),
    }
}

struct ByteSpan<'gc> {
    buffer: Gc<'gc, JsCell>,
    start: usize,
    end: usize,
}

fn integer_element(kind: u32) -> bool {
    matches!(
        kind,
        crate::buffer::EL_INT8
            | crate::buffer::EL_UINT8
            | crate::buffer::EL_UINT8_CLAMPED
            | crate::buffer::EL_INT16
            | crate::buffer::EL_UINT16
            | crate::buffer::EL_INT32
            | crate::buffer::EL_UINT32
            | crate::buffer::EL_BIGINT64
            | crate::buffer::EL_BIGUINT64
    )
}

fn integer_typed_span<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<ByteSpan<'gc>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Err(vm.type_error("getRandomValues requires an integer TypedArray"));
    };
    if vm.kind(cell)? != KIND_TYPED_ARRAY {
        return Err(vm.type_error("getRandomValues requires an integer TypedArray"));
    }
    let (offset, element, count) = {
        let view = vm.scope.get(cell).map_err(fail_gc)?;
        (view.number, view.primitive_id, view.length)
    };
    if !integer_element(element) {
        return Err(vm.type_error("getRandomValues requires an integer TypedArray"));
    }
    let target = vm
        .scope
        .read_field(cell, |object| &object.target)
        .map_err(fail_gc)?;
    let Some(buffer) = target else {
        return Err(vm.type_error("getRandomValues cannot fill a detached TypedArray"));
    };
    let (handle_raw, immutable) = {
        let object = vm.scope.get(buffer).map_err(fail_gc)?;
        (object.primitive_id, object.immutable)
    };
    if handle_raw == 0 {
        return Err(vm.type_error("getRandomValues cannot fill a detached TypedArray"));
    }
    if immutable {
        return Err(vm.type_error("getRandomValues cannot fill an immutable TypedArray"));
    }
    let buf_len = vm
        .scope
        .external::<Vec<u8>>(
            ExternalHandle::from_raw(handle_raw),
            ExternalTypeTag::BACKING_STORE,
        )
        .map_err(fail_gc)?
        .len();
    let size = crate::buffer::element_size(element) as f64;
    let count = if count.is_nan() {
        (buf_len as f64 - offset) / size
    } else {
        count
    };
    let length = count * size;
    let start = to_offset(offset);
    let end = to_offset(offset + length);
    if start > end || end > buf_len {
        return Err(vm.type_error("getRandomValues view is out of range"));
    }
    Ok(ByteSpan { buffer, start, end })
}

fn write_bytes<'gc>(
    vm: &mut Interp<'gc>,
    buffer: Gc<'gc, JsCell>,
    start: usize,
    bytes: &[u8],
) -> Result<(), Fail<'gc>> {
    let handle_raw = vm.scope.get(buffer).map_err(fail_gc)?.primitive_id;
    if handle_raw == 0 {
        return Err(vm.type_error("getRandomValues cannot fill a detached TypedArray"));
    }
    let wrote = {
        let store = vm
            .scope
            .external_mut::<Vec<u8>>(
                ExternalHandle::from_raw(handle_raw),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(fail_gc)?;
        let end = start.saturating_add(bytes.len());
        if start > store.len() || end > store.len() {
            false
        } else {
            store[start..end].copy_from_slice(bytes);
            true
        }
    };
    if wrote {
        Ok(())
    } else {
        Err(vm.type_error("getRandomValues view is out of range"))
    }
}

fn to_offset(value: f64) -> usize {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value as usize
    }
}

fn fill_os_random(bytes: &mut [u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    let mut source = std::fs::File::open("/dev/urandom")
        .map_err(|error| format!("cryptographic random source is unavailable: {error}"))?;
    source
        .read_exact(bytes)
        .map_err(|error| format!("cryptographic random source failed: {error}"))
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        push_hex(&mut out, *byte);
    }
    out
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        push_hex(&mut out, *byte);
    }
    out
}

fn push_hex(out: &mut String, byte: u8) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(DIGITS[usize::from(byte >> 4)]));
    out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
}

pub(super) fn decode_hex(text: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("HMAC key encoding is corrupt");
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let Some(hi) = hex_nibble(pair[0]) else {
            return Err("HMAC key encoding is corrupt");
        };
        let Some(lo) = hex_nibble(pair[1]) else {
            return Err("HMAC key encoding is corrupt");
        };
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use ae_storage::crypto::{
        AesCtrParameters, AesGcmParameters, AesGcmTagLength, EcdsaP256SigningKey,
        RsaOaepSha256PrivateKey, SecureHashAlgorithm, aes_cbc_encrypt, aes_ctr_encrypt,
        aes_gcm_encrypt, aes_kw_wrap, hkdf_derive, hmac_sign, pbkdf2_derive,
    };

    use crate::{Realm, VmError};

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn uuid_v4(text: &str) -> bool {
        let bytes = text.as_bytes();
        if bytes.len() != 36 {
            return false;
        }
        for (index, byte) in bytes.iter().enumerate() {
            let ok = match index {
                8 | 13 | 18 | 23 => *byte == b'-',
                14 => *byte == b'4',
                19 => matches!(*byte, b'8' | b'9' | b'a' | b'b'),
                _ => byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase(),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    #[test]
    fn subtle_digest_matches_the_fips_abc_vectors() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            function hex(buffer) {
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }
              return parts.join('');
            }
            var sha256 = 'pending';
            var sha1 = 'pending';
            var rejected = 'pending';
            var bytes = new Uint8Array([97, 98, 99]);
            crypto.subtle.digest('SHA-256', bytes).then(
              function (buffer) { sha256 = hex(buffer); },
              function (error) { sha256 = 'err:' + error.name; }
            );
            crypto.subtle.digest({ name: 'SHA-1' }, bytes).then(
              function (buffer) { sha1 = hex(buffer); },
              function (error) { sha1 = 'err:' + error.name; }
            );
            crypto.subtle.digest('nope', bytes).then(
              function () { rejected = 'ok'; },
              function (error) { rejected = error.name; }
            );
            ",
        )?;
        assert_eq!(
            eval(&mut realm, "sha256")?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            eval(&mut realm, "sha1")?,
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(eval(&mut realm, "rejected")?, "NotSupportedError");
        assert_eq!(
            eval(
                &mut realm,
                "typeof crypto.subtle.digest === 'function' && crypto.subtle.digest.length === 2"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.digest.call({}, 'SHA-256', new Uint8Array([1])); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        Ok(())
    }

    #[test]
    fn get_random_values_fills_integer_views_and_rejects_the_rest() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            var filled = new Uint8Array(32);
            var same = crypto.getRandomValues(filled) === filled;
            var first = filled.join(',');
            crypto.getRandomValues(filled);
            var second = filled.join(',');
            var distinct = first !== second;
            if (!distinct) {
              crypto.getRandomValues(filled);
              second = filled.join(',');
              distinct = first !== second;
            }
            var int8 = new Int8Array(4);
            var int8Same = crypto.getRandomValues(int8) === int8;
            var edge = new Uint8Array(65536);
            var edgeOk = crypto.getRandomValues(edge) === edge;
            function thrown(run) {
              try { run(); return 'none'; } catch (error) { return error.name; }
            }
            var float32 = thrown(function () { crypto.getRandomValues(new Float32Array(4)); });
            var float64 = thrown(function () { crypto.getRandomValues(new Float64Array(2)); });
            var missing = thrown(function () { crypto.getRandomValues(); });
            var dataView = thrown(function () { crypto.getRandomValues(new DataView(new ArrayBuffer(8))); });
            var quota = thrown(function () { crypto.getRandomValues(new Uint8Array(65537)); });
            var wrongThis = thrown(function () { crypto.getRandomValues.call({}, new Uint8Array(4)); });
            ",
        )?;
        assert_eq!(eval(&mut realm, "same")?, "true");
        assert_eq!(eval(&mut realm, "distinct")?, "true");
        assert_eq!(eval(&mut realm, "int8Same")?, "true");
        assert_eq!(eval(&mut realm, "edgeOk")?, "true");
        assert_eq!(eval(&mut realm, "float32")?, "TypeError");
        assert_eq!(eval(&mut realm, "float64")?, "TypeError");
        assert_eq!(eval(&mut realm, "missing")?, "TypeError");
        assert_eq!(eval(&mut realm, "dataView")?, "TypeError");
        assert_eq!(eval(&mut realm, "quota")?, "QuotaExceededError");
        assert_eq!(eval(&mut realm, "wrongThis")?, "TypeError");
        assert_eq!(eval(&mut realm, "crypto.getRandomValues.length")?, "1");
        Ok(())
    }

    #[test]
    fn random_uuid_matches_rfc4122_version_4() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        let first = eval(&mut realm, "crypto.randomUUID()")?;
        let mut second = eval(&mut realm, "crypto.randomUUID()")?;
        if first == second {
            second = eval(&mut realm, "crypto.randomUUID()")?;
        }
        assert!(uuid_v4(&first), "{first}");
        assert!(uuid_v4(&second), "{second}");
        assert_ne!(first, second);
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.randomUUID.call({}); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(eval(&mut realm, "crypto.randomUUID.length")?, "0");
        Ok(())
    }

    #[test]
    fn hmac_sign_matches_storage_and_rfc4231_case_2() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            function hex(buffer) {
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }
              return parts.join('');
            }
            var hexSig = 'pending';
            var hexHi = 'pending';
            var verified = 'pending';
            var flipped = 'pending';
            var shape = 'pending';
            var unknownSign = 'pending';
            var unknownImport = 'pending';
            var keyBytes = new Uint8Array([74, 101, 102, 101]);
            var data = new Uint8Array([
              119, 104, 97, 116, 32, 100, 111, 32, 121, 97, 32,
              119, 97, 110, 116, 32, 102, 111, 114, 32,
              110, 111, 116, 104, 105, 110, 103, 63
            ]);
            var hiKey = new Uint8Array(20);
            for (var i = 0; i < 20; i++) hiKey[i] = 11;
            var hiData = new Uint8Array([72, 105, 32, 84, 104, 101, 114, 101]);
            crypto.subtle.importKey('raw', keyBytes, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']).then(
              function (key) {
                shape = String(key.extractable === false && key.type === 'secret' && key.algorithm.name === 'HMAC' && key.algorithm.hash.name === 'SHA-256' && key.algorithm.length === 32 && key.usages[0] === 'sign' && key.usages[1] === 'verify');
                return crypto.subtle.sign('HMAC', key, data).then(function (sig) {
                  hexSig = hex(sig) + ':' + sig.byteLength;
                  return crypto.subtle.verify('HMAC', key, sig, data).then(function (ok) {
                    verified = String(ok);
                    var copy = new Uint8Array(sig.byteLength);
                    copy.set(new Uint8Array(sig));
                    copy[0] ^= 1;
                    return crypto.subtle.verify('HMAC', key, copy, data).then(function (ok2) {
                      flipped = String(ok2);
                    });
                  });
                });
              },
              function (error) { shape = 'err:' + error.name; }
            );
            crypto.subtle.importKey('raw', hiKey, { name: 'HMAC', hash: { name: 'SHA-256' } }, false, ['sign']).then(
              function (key) {
                return crypto.subtle.sign({ name: 'HMAC' }, key, hiData).then(
                  function (sig) { hexHi = hex(sig); },
                  function (error) { hexHi = 'err:' + error.name; }
                );
              },
              function (error) { hexHi = 'err:' + error.name; }
            );
            crypto.subtle.sign('nope', {}, new Uint8Array([1])).then(
              function () { unknownSign = 'ok'; },
              function (error) { unknownSign = error.name; }
            );
            crypto.subtle.importKey('raw', new Uint8Array([1]), { name: 'nope' }, false, ['sign']).then(
              function () { unknownImport = 'ok'; },
              function (error) { unknownImport = error.name; }
            );
            ",
        )?;
        let rfc = hmac_sign(
            SecureHashAlgorithm::Sha256,
            b"Jefe",
            b"what do ya want for nothing?",
        );
        let rfc_hex = super::encode_hex(rfc.as_bytes());
        assert_eq!(
            rfc_hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(eval(&mut realm, "hexSig")?, format!("{rfc_hex}:32"));
        let hi = hmac_sign(SecureHashAlgorithm::Sha256, &[0x0b; 20], b"Hi There");
        assert_eq!(eval(&mut realm, "hexHi")?, super::encode_hex(hi.as_bytes()));
        assert_eq!(eval(&mut realm, "verified")?, "true");
        assert_eq!(eval(&mut realm, "flipped")?, "false");
        assert_eq!(eval(&mut realm, "shape")?, "true");
        assert_eq!(eval(&mut realm, "unknownSign")?, "NotSupportedError");
        assert_eq!(eval(&mut realm, "unknownImport")?, "NotSupportedError");
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.sign.call({}, 'HMAC', {}, new Uint8Array([1])); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.verify.call({}, 'HMAC', {}, new Uint8Array([1]), new Uint8Array([1])); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.importKey.call({}, 'raw', new Uint8Array([1]), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut realm,
                "[crypto.subtle.importKey.length, crypto.subtle.sign.length, crypto.subtle.verify.length].join(',')"
            )?,
            "5,3,4"
        );
        Ok(())
    }

    #[test]
    fn aes_gcm_round_trip_matches_storage_nist_vector() -> Result<(), VmError> {
        let key = hex_bytes("10171e252c333a41484f565d646b7279")?;
        let iv = hex_bytes("0c17222d38434e59646f7a85")?;
        let aad = hex_bytes("03101d2a3744515e6b7885929facb9c6d3e0ed")?;
        let plaintext =
            hex_bytes("05162738495a6b7c8d9eafc0d1e2f30415263748596a7b8c9daebfd0e1f20314253647")?;
        let sealed = aes_gcm_encrypt(
            &key,
            AesGcmParameters::new(&iv, &aad, AesGcmTagLength::Bits128),
            &plaintext,
        )
        .map_err(|error| VmError::Host(error.to_string()))?;
        let sealed_hex = super::encode_hex(&sealed);
        assert_eq!(
            sealed_hex,
            concat!(
                "3c77cd92140440359e5cf3c870ffc363a8bf36265e89dccdc0e16d43eece86ad36dcaf",
                "d309df5e95c8f1e5a199b0994b09ce40"
            )
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var shape = 'pending';
            var sealed = 'pending';
            var opened = 'pending';
            var tampered = 'pending';
            var shortKey = 'pending';
            var badTag = 'pending';
            var noEncrypt = 'pending';
            var key = {key};
            var iv = {iv};
            var aad = {aad};
            var plaintext = {plaintext};
            crypto.subtle.importKey('raw', key, {{ name: 'AES-GCM', length: 128 }}, false, ['encrypt', 'decrypt']).then(
              function (cryptoKey) {{
                shape = String(cryptoKey.type === 'secret' && cryptoKey.algorithm.name === 'AES-GCM' && cryptoKey.algorithm.length === 128 && cryptoKey.usages[0] === 'encrypt' && cryptoKey.usages[1] === 'decrypt');
                return crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv, additionalData: aad, tagLength: 128 }}, cryptoKey, plaintext).then(
                  function (buffer) {{
                    sealed = hex(buffer);
                    return crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv, additionalData: aad }}, cryptoKey, buffer).then(
                      function (plain) {{
                        opened = hex(plain);
                        var copy = new Uint8Array(buffer.byteLength);
                        copy.set(new Uint8Array(buffer));
                        copy[copy.length - 1] ^= 1;
                        return crypto.subtle.decrypt({{ name: 'AES-GCM', iv: iv, additionalData: aad }}, cryptoKey, copy).then(
                          function () {{ tampered = 'ok'; }},
                          function (error) {{ tampered = error.name; }}
                        );
                      }}
                    );
                  }}
                );
              }},
              function (error) {{ shape = 'err:' + error.name; }}
            );
            crypto.subtle.importKey('raw', new Uint8Array(15), 'AES-GCM', false, ['encrypt']).then(
              function () {{ shortKey = 'ok'; }},
              function (error) {{ shortKey = error.name; }}
            );
            crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['encrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv, tagLength: 24 }}, cryptoKey, plaintext).then(
                  function () {{ badTag = 'ok'; }},
                  function (error) {{ badTag = error.name; }}
                );
              }}
            );
            crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['decrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt({{ name: 'AES-GCM', iv: iv }}, cryptoKey, plaintext).then(
                  function () {{ noEncrypt = 'ok'; }},
                  function (error) {{ noEncrypt = error.name; }}
                );
              }}
            );
            ",
            key = js_bytes(&key),
            iv = js_bytes(&iv),
            aad = js_bytes(&aad),
            plaintext = js_bytes(&plaintext),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "shape")?, "true");
        assert_eq!(eval(&mut realm, "sealed")?, sealed_hex);
        assert_eq!(eval(&mut realm, "opened")?, super::encode_hex(&plaintext));
        assert_eq!(eval(&mut realm, "tampered")?, "OperationError");
        assert_eq!(eval(&mut realm, "shortKey")?, "DataError");
        assert_eq!(eval(&mut realm, "badTag")?, "OperationError");
        assert_eq!(eval(&mut realm, "noEncrypt")?, "InvalidAccessError");
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.encrypt.call({}, { name: 'AES-GCM', iv: new Uint8Array(12) }, {}, new Uint8Array(0)); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut realm,
                "[crypto.subtle.encrypt.length, crypto.subtle.decrypt.length].join(',')"
            )?,
            "3,3"
        );
        Ok(())
    }

    #[test]
    fn aes_cbc_round_trip_matches_storage_nist_vector() -> Result<(), VmError> {
        let key = hex_bytes("2b7e151628aed2a6abf7158809cf4f3c")?;
        let iv = hex_bytes("000102030405060708090a0b0c0d0e0f")?;
        let plaintext = hex_bytes("6bc1bee22e409f96e93d7e117393172aae2d8a57")?;
        let sealed = aes_cbc_encrypt(&key, &iv, &plaintext)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let sealed_hex = super::encode_hex(&sealed);
        assert_eq!(
            sealed_hex,
            "7649abac8119b246cee98e9b12e9197d2e013f890472d82217b17f45f6e7f539"
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var shape = 'pending';
            var sealed = 'pending';
            var opened = 'pending';
            var shortIv = 'pending';
            var noEncrypt = 'pending';
            var wrongAlg = 'pending';
            var key = {key};
            var iv = {iv};
            var plaintext = {plaintext};
            crypto.subtle.importKey('raw', key, {{ name: 'AES-CBC', length: 128 }}, false, ['encrypt', 'decrypt']).then(
              function (cryptoKey) {{
                shape = String(cryptoKey.algorithm.name === 'AES-CBC' && cryptoKey.algorithm.length === 128);
                return crypto.subtle.encrypt({{ name: 'AES-CBC', iv: iv }}, cryptoKey, plaintext).then(
                  function (buffer) {{
                    sealed = hex(buffer);
                    return crypto.subtle.decrypt({{ name: 'AES-CBC', iv: iv }}, cryptoKey, buffer).then(
                      function (plain) {{ opened = hex(plain); }},
                      function (error) {{ opened = error.name; }}
                    );
                  }},
                  function (error) {{ sealed = error.name; }}
                );
              }},
              function (error) {{ shape = 'err:' + error.name; }}
            );
            crypto.subtle.importKey('raw', key, 'AES-CBC', false, ['encrypt']).then(
              function (cryptoKey) {{
                var bad = new Uint8Array(15);
                return crypto.subtle.encrypt({{ name: 'AES-CBC', iv: bad }}, cryptoKey, plaintext).then(
                  function () {{ shortIv = 'ok'; }},
                  function (error) {{ shortIv = error.name; }}
                );
              }}
            );
            crypto.subtle.importKey('raw', key, 'AES-CBC', false, ['decrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt({{ name: 'AES-CBC', iv: iv }}, cryptoKey, plaintext).then(
                  function () {{ noEncrypt = 'ok'; }},
                  function (error) {{ noEncrypt = error.name; }}
                );
              }}
            );
            crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['encrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt({{ name: 'AES-CBC', iv: iv }}, cryptoKey, plaintext).then(
                  function () {{ wrongAlg = 'ok'; }},
                  function (error) {{ wrongAlg = error.name; }}
                );
              }}
            );
            ",
            key = js_bytes(&key),
            iv = js_bytes(&iv),
            plaintext = js_bytes(&plaintext),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "shape")?, "true");
        assert_eq!(eval(&mut realm, "sealed")?, sealed_hex);
        assert_eq!(eval(&mut realm, "opened")?, super::encode_hex(&plaintext));
        assert_eq!(eval(&mut realm, "shortIv")?, "OperationError");
        assert_eq!(eval(&mut realm, "noEncrypt")?, "InvalidAccessError");
        assert_eq!(eval(&mut realm, "wrongAlg")?, "InvalidAccessError");
        Ok(())
    }

    #[test]
    fn aes_ctr_partial_length_matches_nist() -> Result<(), VmError> {
        let key = hex_bytes("2b7e151628aed2a6abf7158809cf4f3c")?;
        let counter = hex_bytes("f0f1f2f3f4f5f6f7f8f9fafbffffffff")?;
        let plaintext =
            hex_bytes("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51")?;
        let sealed = aes_ctr_encrypt(&key, AesCtrParameters::new(&counter, 32), &plaintext)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let sealed_hex = super::encode_hex(&sealed);
        assert_eq!(
            sealed_hex,
            "5720de614e98a465919711117cf295e8e7091b04479b56b8804ca4af5f118836"
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var sealed = 'pending';
            var opened = 'pending';
            var badLength = 'pending';
            var shortCounter = 'pending';
            var key = {key};
            var counter = {counter};
            var plaintext = {plaintext};
            crypto.subtle.importKey('raw', key, 'AES-CTR', false, ['encrypt', 'decrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt(
                  {{ name: 'AES-CTR', counter: counter, length: 32 }},
                  cryptoKey,
                  plaintext
                ).then(
                  function (buffer) {{
                    sealed = hex(buffer);
                    return crypto.subtle.decrypt(
                      {{ name: 'AES-CTR', counter: counter, length: 32 }},
                      cryptoKey,
                      buffer
                    ).then(
                      function (plain) {{ opened = hex(plain); }},
                      function (error) {{ opened = error.name; }}
                    );
                  }},
                  function (error) {{ sealed = error.name; }}
                );
              }},
              function (error) {{ sealed = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', key, 'AES-CTR', false, ['encrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt(
                  {{ name: 'AES-CTR', counter: counter, length: 0 }},
                  cryptoKey,
                  plaintext
                ).then(
                  function () {{ badLength = 'ok'; }},
                  function (error) {{ badLength = error.name; }}
                );
              }}
            );
            crypto.subtle.importKey('raw', key, 'AES-CTR', false, ['encrypt']).then(
              function (cryptoKey) {{
                return crypto.subtle.encrypt(
                  {{ name: 'AES-CTR', counter: new Uint8Array(15), length: 32 }},
                  cryptoKey,
                  plaintext
                ).then(
                  function () {{ shortCounter = 'ok'; }},
                  function (error) {{ shortCounter = error.name; }}
                );
              }}
            );
            ",
            key = js_bytes(&key),
            counter = js_bytes(&counter),
            plaintext = js_bytes(&plaintext),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "sealed")?, sealed_hex);
        assert_eq!(eval(&mut realm, "opened")?, super::encode_hex(&plaintext));
        assert_eq!(eval(&mut realm, "badLength")?, "OperationError");
        assert_eq!(eval(&mut realm, "shortCounter")?, "OperationError");
        Ok(())
    }

    #[test]
    fn generate_key_aes_round_trips_and_rejects_a_bad_length() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            var shape = 'pending';
            var opened = 'pending';
            var badLength = 'pending';
            var gcm = 'pending';
            crypto.subtle.generateKey({ name: 'AES-CBC', length: 128 }, false, ['encrypt', 'decrypt']).then(
              function (cryptoKey) {
                shape = String(cryptoKey.algorithm.name === 'AES-CBC' && cryptoKey.algorithm.length === 128 && cryptoKey.extractable === false);
                var iv = new Uint8Array(16);
                iv[0] = 7;
                var plain = new Uint8Array([1, 2, 3, 4, 5]);
                return crypto.subtle.encrypt({ name: 'AES-CBC', iv: iv }, cryptoKey, plain).then(
                  function (buffer) {
                    return crypto.subtle.decrypt({ name: 'AES-CBC', iv: iv }, cryptoKey, buffer).then(
                      function (out) {
                        var view = new Uint8Array(out);
                        opened = view.length === 5 && view[0] === 1 && view[4] === 5 ? 'yes' : 'no';
                      },
                      function (error) { opened = error.name; }
                    );
                  },
                  function (error) { opened = error.name; }
                );
              },
              function (error) { shape = 'err:' + error.name; }
            );
            crypto.subtle.generateKey({ name: 'AES-CBC', length: 64 }, true, ['encrypt']).then(
              function () { badLength = 'ok'; },
              function (error) { badLength = error.name; }
            );
            crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']).then(
              function (cryptoKey) { gcm = String(cryptoKey.algorithm.name === 'AES-GCM' && cryptoKey.algorithm.length === 256); },
              function (error) { gcm = error.name; }
            );
            ",
        )?;
        assert_eq!(eval(&mut realm, "shape")?, "true");
        assert_eq!(eval(&mut realm, "opened")?, "yes");
        assert_eq!(eval(&mut realm, "badLength")?, "OperationError");
        assert_eq!(eval(&mut realm, "gcm")?, "true");
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.generateKey.call({}, { name: 'AES-CBC', length: 128 }, false, ['encrypt']); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(eval(&mut realm, "crypto.subtle.generateKey.length")?, "3");
        Ok(())
    }

    #[test]
    fn export_key_returns_raw_bytes_only_when_extractable() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            function hex(buffer) {
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }
              return parts.join('');
            }
            var aes = 'pending';
            var hmac = 'pending';
            var locked = 'pending';
            var jwk = 'pending';
            var badFormat = 'pending';
            var key = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
            crypto.subtle.importKey('raw', key, 'AES-GCM', true, ['encrypt']).then(
              function (cryptoKey) {
                return crypto.subtle.exportKey('raw', cryptoKey).then(
                  function (buffer) { aes = hex(buffer); },
                  function (error) { aes = error.name; }
                );
              },
              function (error) { aes = 'import:' + error.name; }
            );
            crypto.subtle.importKey('raw', key, { name: 'HMAC', hash: 'SHA-256' }, true, ['sign']).then(
              function (cryptoKey) {
                return crypto.subtle.exportKey('raw', cryptoKey).then(
                  function (buffer) { hmac = hex(buffer); },
                  function (error) { hmac = error.name; }
                );
              },
              function (error) { hmac = 'import:' + error.name; }
            );
            crypto.subtle.importKey('raw', key, 'AES-CBC', false, ['encrypt']).then(
              function (cryptoKey) {
                return crypto.subtle.exportKey('raw', cryptoKey).then(
                  function () { locked = 'ok'; },
                  function (error) { locked = error.name; }
                );
              }
            );
            crypto.subtle.importKey('raw', key, 'AES-CTR', true, ['encrypt']).then(
              function (cryptoKey) {
                return crypto.subtle.exportKey('jwk', cryptoKey).then(
                  function () { jwk = 'ok'; },
                  function (error) { jwk = error.name; }
                );
              }
            );
            crypto.subtle.importKey('raw', key, 'AES-GCM', true, ['decrypt']).then(
              function (cryptoKey) {
                return crypto.subtle.exportKey('pem', cryptoKey).then(
                  function () { badFormat = 'ok'; },
                  function (error) { badFormat = error.name; }
                );
              }
            );
            ",
        )?;
        assert_eq!(eval(&mut realm, "aes")?, "0102030405060708090a0b0c0d0e0f10");
        assert_eq!(
            eval(&mut realm, "hmac")?,
            "0102030405060708090a0b0c0d0e0f10"
        );
        assert_eq!(eval(&mut realm, "locked")?, "InvalidAccessError");
        assert_eq!(eval(&mut realm, "jwk")?, "NotSupportedError");
        assert_eq!(eval(&mut realm, "badFormat")?, "TypeError");
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.exportKey.call({}, 'raw', {}); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        assert_eq!(eval(&mut realm, "crypto.subtle.exportKey.length")?, "2");
        Ok(())
    }

    #[test]
    fn aes_kw_wrap_matches_rfc3394_and_unwraps_to_the_same_key() -> Result<(), VmError> {
        let kek = hex_bytes("000102030405060708090a0b0c0d0e0f")?;
        let key = hex_bytes("00112233445566778899aabbccddeeff")?;
        let wrapped = aes_kw_wrap(&kek, &key).map_err(|error| VmError::Host(error.to_string()))?;
        let wrapped_hex = super::encode_hex(&wrapped);
        assert_eq!(
            wrapped_hex,
            "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5"
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var wrapped = 'pending';
            var opened = 'pending';
            var locked = 'pending';
            var tampered = 'pending';
            var kek = {kek};
            var key = {key};
            crypto.subtle.importKey('raw', kek, 'AES-KW', false, ['wrapKey', 'unwrapKey']).then(
              function (kekKey) {{
                return crypto.subtle.importKey('raw', key, {{ name: 'AES-GCM', length: 128 }}, true, ['encrypt']).then(
                  function (aesKey) {{
                    return crypto.subtle.wrapKey('raw', aesKey, kekKey, 'AES-KW').then(
                      function (buffer) {{
                        wrapped = hex(buffer);
                        return crypto.subtle.unwrapKey('raw', buffer, kekKey, 'AES-KW', {{ name: 'AES-GCM' }}, true, ['encrypt']).then(
                          function (unwrapped) {{
                            return crypto.subtle.exportKey('raw', unwrapped).then(
                              function (raw) {{ opened = hex(raw); }},
                              function (error) {{ opened = error.name; }}
                            );
                          }},
                          function (error) {{ opened = error.name; }}
                        );
                      }},
                      function (error) {{ wrapped = error.name; }}
                    );
                  }}
                );
              }},
              function (error) {{ wrapped = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', kek, 'AES-KW', true, ['wrapKey']).then(
              function (kekKey) {{
                return crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['encrypt']).then(
                  function (aesKey) {{
                    return crypto.subtle.wrapKey('raw', aesKey, kekKey, 'AES-KW').then(
                      function () {{ locked = 'ok'; }},
                      function (error) {{ locked = error.name; }}
                    );
                  }}
                );
              }}
            );
            crypto.subtle.importKey('raw', kek, 'AES-KW', false, ['unwrapKey']).then(
              function (kekKey) {{
                var bad = new Uint8Array({wrapped});
                bad[0] = bad[0] ^ 1;
                return crypto.subtle.unwrapKey('raw', bad, kekKey, 'AES-KW', 'AES-GCM', true, ['encrypt']).then(
                  function () {{ tampered = 'ok'; }},
                  function (error) {{ tampered = error.name; }}
                );
              }}
            );
            ",
            kek = js_bytes(&kek),
            key = js_bytes(&key),
            wrapped = js_bytes(&wrapped),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "wrapped")?, wrapped_hex);
        assert_eq!(eval(&mut realm, "opened")?, super::encode_hex(&key));
        assert_eq!(eval(&mut realm, "locked")?, "InvalidAccessError");
        assert_eq!(eval(&mut realm, "tampered")?, "OperationError");
        assert_eq!(
            eval(
                &mut realm,
                "crypto.subtle.wrapKey.length + ',' + crypto.subtle.unwrapKey.length"
            )?,
            "4,7"
        );
        Ok(())
    }

    #[test]
    fn hkdf_derive_bits_matches_rfc5869_a1() -> Result<(), VmError> {
        let ikm = vec![0x0b_u8; 22];
        let salt = hex_bytes("000102030405060708090a0b0c")?;
        let info = hex_bytes("f0f1f2f3f4f5f6f7f8f9")?;
        let mut expected = vec![0_u8; 42];
        hkdf_derive(
            SecureHashAlgorithm::Sha256,
            &salt,
            &ikm,
            &info,
            &mut expected,
        )
        .map_err(|error| VmError::Host(error.to_string()))?;
        assert_eq!(
            super::encode_hex(&expected),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var out = 'pending';
            var badLength = 'pending';
            crypto.subtle.importKey('raw', {ikm}, 'HKDF', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.deriveBits({{
                  name: 'HKDF', hash: 'SHA-256', salt: {salt}, info: {info}
                }}, key, 336).then(
                  function (buffer) {{ out = hex(buffer); }},
                  function (error) {{ out = error.name; }}
                );
              }},
              function (error) {{ out = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', {ikm}, 'HKDF', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.deriveBits({{
                  name: 'HKDF', hash: 'SHA-256', salt: {salt}, info: {info}
                }}, key, 12).then(
                  function () {{ badLength = 'ok'; }},
                  function (error) {{ badLength = error.name; }}
                );
              }}
            );
            ",
            ikm = js_bytes(&ikm),
            salt = js_bytes(&salt),
            info = js_bytes(&info),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "out")?, super::encode_hex(&expected));
        assert_eq!(eval(&mut realm, "badLength")?, "OperationError");
        assert_eq!(eval(&mut realm, "crypto.subtle.deriveBits.length")?, "3");
        Ok(())
    }

    #[test]
    fn pbkdf2_derive_bits_matches_the_one_iteration_vector() -> Result<(), VmError> {
        let password = b"password";
        let salt = b"salt";
        let mut expected = vec![0_u8; 32];
        let iterations =
            NonZeroU32::new(1).ok_or_else(|| VmError::Host("iterations".to_owned()))?;
        pbkdf2_derive(
            SecureHashAlgorithm::Sha256,
            iterations,
            salt,
            password,
            &mut expected,
        )
        .map_err(|error| VmError::Host(error.to_string()))?;
        assert_eq!(
            super::encode_hex(&expected),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var out = 'pending';
            var zero = 'pending';
            crypto.subtle.importKey('raw', {password}, 'PBKDF2', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.deriveBits({{
                  name: 'PBKDF2', hash: 'SHA-256', salt: {salt}, iterations: 1
                }}, key, 256).then(
                  function (buffer) {{ out = hex(buffer); }},
                  function (error) {{ out = error.name; }}
                );
              }},
              function (error) {{ out = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', {password}, 'PBKDF2', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.deriveBits({{
                  name: 'PBKDF2', hash: 'SHA-256', salt: {salt}, iterations: 0
                }}, key, 256).then(
                  function () {{ zero = 'ok'; }},
                  function (error) {{ zero = error.name; }}
                );
              }}
            );
            ",
            password = js_bytes(password),
            salt = js_bytes(salt),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "out")?, super::encode_hex(&expected));
        assert_eq!(eval(&mut realm, "zero")?, "OperationError");
        Ok(())
    }

    #[test]
    fn ed25519_sign_and_verify_match_rfc8032_empty_message() -> Result<(), VmError> {
        let seed = hex_bytes("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")?;
        let public = hex_bytes("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")?;
        let signature = hex_bytes(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )?;
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var signed = 'pending';
            var verified = 'pending';
            var forged = 'pending';
            var empty = new Uint8Array([]);
            crypto.subtle.importKey('raw', {seed}, 'Ed25519', false, ['sign']).then(
              function (key) {{
                return crypto.subtle.sign('Ed25519', key, empty).then(
                  function (buffer) {{ signed = hex(buffer); }},
                  function (error) {{ signed = error.name; }}
                );
              }},
              function (error) {{ signed = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', {public}, 'Ed25519', true, ['verify']).then(
              function (key) {{
                return crypto.subtle.verify('Ed25519', key, {signature}, empty).then(
                  function (ok) {{
                    verified = ok ? 'yes' : 'no';
                    var bad = new Uint8Array({signature});
                    bad[0] = bad[0] ^ 1;
                    return crypto.subtle.verify('Ed25519', key, bad, empty).then(
                      function (ok2) {{ forged = ok2 ? 'yes' : 'no'; }},
                      function (error) {{ forged = error.name; }}
                    );
                  }},
                  function (error) {{ verified = error.name; }}
                );
              }},
              function (error) {{ verified = 'import:' + error.name; }}
            );
            ",
            seed = js_bytes(&seed),
            public = js_bytes(&public),
            signature = js_bytes(&signature),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "signed")?, super::encode_hex(&signature));
        assert_eq!(eval(&mut realm, "verified")?, "yes");
        assert_eq!(eval(&mut realm, "forged")?, "no");
        Ok(())
    }

    #[test]
    fn hkdf_derive_key_signs_with_the_rfc5869_prefix() -> Result<(), VmError> {
        let ikm = vec![0x0b_u8; 22];
        let salt = hex_bytes("000102030405060708090a0b0c")?;
        let info = hex_bytes("f0f1f2f3f4f5f6f7f8f9")?;
        let mut okm = vec![0_u8; 42];
        hkdf_derive(SecureHashAlgorithm::Sha256, &salt, &ikm, &info, &mut okm)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let tag = hmac_sign(SecureHashAlgorithm::Sha256, &okm[..32], b"derive-key");
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var signed = 'pending';
            var denied = 'pending';
            var message = {message};
            crypto.subtle.importKey('raw', {ikm}, 'HKDF', false, ['deriveKey']).then(
              function (key) {{
                return crypto.subtle.deriveKey({{
                  name: 'HKDF', hash: 'SHA-256', salt: {salt}, info: {info}
                }}, key, {{ name: 'HMAC', hash: 'SHA-256', length: 256 }}, false, ['sign']).then(
                  function (derived) {{
                    return crypto.subtle.sign({{ name: 'HMAC', hash: 'SHA-256' }}, derived, message).then(
                      function (buffer) {{ signed = hex(buffer); }},
                      function (error) {{ signed = error.name; }}
                    );
                  }},
                  function (error) {{ signed = error.name; }}
                );
              }},
              function (error) {{ signed = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', {ikm}, 'HKDF', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.deriveKey({{
                  name: 'HKDF', hash: 'SHA-256', salt: {salt}, info: {info}
                }}, key, {{ name: 'HMAC', hash: 'SHA-256' }}, false, ['sign']).then(
                  function () {{ denied = 'ok'; }},
                  function (error) {{ denied = error.name; }}
                );
              }}
            );
            ",
            ikm = js_bytes(&ikm),
            salt = js_bytes(&salt),
            info = js_bytes(&info),
            message = js_bytes(b"derive-key"),
        );
        eval(&mut realm, &source)?;
        assert_eq!(
            eval(&mut realm, "signed")?,
            super::encode_hex(tag.as_bytes())
        );
        assert_eq!(eval(&mut realm, "denied")?, "InvalidAccessError");
        assert_eq!(eval(&mut realm, "crypto.subtle.deriveKey.length")?, "5");
        Ok(())
    }

    #[test]
    fn pbkdf2_derive_key_encrypts_with_the_leading_aes_block() -> Result<(), VmError> {
        let password = b"password";
        let salt = b"salt";
        let iv = [0_u8; 16];
        let plaintext = b"sixteen byte msg";
        let mut okm = vec![0_u8; 32];
        let iterations =
            NonZeroU32::new(1).ok_or_else(|| VmError::Host("iterations".to_owned()))?;
        pbkdf2_derive(
            SecureHashAlgorithm::Sha256,
            iterations,
            salt,
            password,
            &mut okm,
        )
        .map_err(|error| VmError::Host(error.to_string()))?;
        let ciphertext = aes_cbc_encrypt(&okm[..16], &iv, plaintext)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var out = 'pending';
            crypto.subtle.importKey('raw', {password}, 'PBKDF2', false, ['deriveKey']).then(
              function (key) {{
                return crypto.subtle.deriveKey({{
                  name: 'PBKDF2', hash: 'SHA-256', salt: {salt}, iterations: 1
                }}, key, {{ name: 'AES-CBC', length: 128 }}, false, ['encrypt']).then(
                  function (aes) {{
                    return crypto.subtle.encrypt(
                      {{ name: 'AES-CBC', iv: {iv} }}, aes, {plaintext}
                    ).then(
                      function (buffer) {{ out = hex(buffer); }},
                      function (error) {{ out = error.name; }}
                    );
                  }},
                  function (error) {{ out = error.name; }}
                );
              }},
              function (error) {{ out = 'import:' + error.name; }}
            );
            ",
            password = js_bytes(password),
            salt = js_bytes(salt),
            iv = js_bytes(&iv),
            plaintext = js_bytes(plaintext),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "out")?, super::encode_hex(&ciphertext));
        Ok(())
    }

    #[test]
    fn x25519_derive_bits_matches_rfc7748() -> Result<(), VmError> {
        let private =
            hex_bytes("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4")?;
        let public = hex_bytes("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")?;
        let secret = hex_bytes("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")?;
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function hex(buffer) {{
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {{
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }}
              return parts.join('');
            }}
            var full = 'pending';
            var shortBits = 'pending';
            var zero = 'pending';
            var generated = 'pending';
            var stable = 'pending';
            crypto.subtle.importKey('raw', {private}, 'X25519', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.importKey('raw', {public}, 'X25519', true, []).then(
                  function (peer) {{
                    return crypto.subtle.deriveBits({{ name: 'X25519', public: peer }}, key, 256).then(
                      function (buffer) {{
                        full = hex(buffer);
                        return crypto.subtle.deriveBits({{ name: 'X25519', public: peer }}, key, 128).then(
                          function (shortBuffer) {{ shortBits = hex(shortBuffer); }},
                          function (error) {{ shortBits = error.name; }}
                        );
                      }},
                      function (error) {{ full = error.name; }}
                    );
                  }}
                );
              }},
              function (error) {{ full = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('raw', {private}, 'X25519', false, ['deriveBits']).then(
              function (key) {{
                return crypto.subtle.importKey('raw', new Uint8Array(32), 'X25519', false, []).then(
                  function (peer) {{
                    return crypto.subtle.deriveBits({{ name: 'X25519', public: peer }}, key, 256).then(
                      function () {{ zero = 'ok'; }},
                      function (error) {{ zero = error.name; }}
                    );
                  }}
                );
              }}
            );
            crypto.subtle.generateKey({{ name: 'X25519' }}, true, ['deriveBits', 'deriveKey']).then(
              function (pair) {{
                generated = pair.privateKey.type + ':' + pair.publicKey.type + ':' + pair.publicKey.extractable;
                return crypto.subtle.deriveBits({{ name: 'X25519', public: pair.publicKey }}, pair.privateKey, 256).then(
                  function (first) {{
                    return crypto.subtle.deriveBits({{ name: 'X25519', public: pair.publicKey }}, pair.privateKey, 256).then(
                      function (second) {{ stable = hex(first) === hex(second) && first.byteLength === 32 ? 'yes' : 'no'; }},
                      function (error) {{ stable = error.name; }}
                    );
                  }},
                  function (error) {{ stable = error.name; }}
                );
              }},
              function (error) {{ generated = error.name; }}
            );
            ",
            private = js_bytes(&private),
            public = js_bytes(&public),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "full")?, super::encode_hex(&secret));
        assert_eq!(
            eval(&mut realm, "shortBits")?,
            super::encode_hex(&secret[..16])
        );
        assert_eq!(eval(&mut realm, "zero")?, "OperationError");
        assert_eq!(eval(&mut realm, "generated")?, "private:public:true");
        assert_eq!(eval(&mut realm, "stable")?, "yes");
        Ok(())
    }

    #[test]
    fn ecdsa_p256_verifies_the_rfc6979_signature_and_a_fresh_one() -> Result<(), VmError> {
        let scalar = hex_bytes("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721")?;
        let mut public = vec![0x04];
        public.extend(hex_bytes(
            "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
        )?);
        public.extend(hex_bytes(
            "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        )?);
        let mut signature =
            hex_bytes("efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716")?;
        signature.extend(hex_bytes(
            "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8",
        )?);
        let key = EcdsaP256SigningKey::from_scalar_and_public(&scalar, &public)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let pkcs8 = key
            .to_pkcs8()
            .map_err(|error| VmError::Host(error.to_string()))?;
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            var verified = 'pending';
            var forged = 'pending';
            var fresh = 'pending';
            var generated = 'pending';
            var badHash = 'pending';
            var message = {message};
            crypto.subtle.importKey('raw', {public}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']).then(
              function (key) {{
                return crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, key, {signature}, message).then(
                  function (ok) {{
                    verified = ok ? 'yes' : 'no';
                    var bad = new Uint8Array({signature});
                    bad[0] = bad[0] ^ 1;
                    return crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, key, bad, message).then(
                      function (ok2) {{ forged = ok2 ? 'yes' : 'no'; }},
                      function (error) {{ forged = error.name; }}
                    );
                  }},
                  function (error) {{ verified = error.name; }}
                );
              }},
              function (error) {{ verified = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('pkcs8', {pkcs8}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, false, ['sign']).then(
              function (privateKey) {{
                return crypto.subtle.importKey('raw', {public}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']).then(
                  function (publicKey) {{
                    return crypto.subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, privateKey, message).then(
                      function (buffer) {{
                        return crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, publicKey, buffer, message).then(
                          function (ok) {{ fresh = ok && buffer.byteLength === 64 ? 'yes' : 'no'; }},
                          function (error) {{ fresh = error.name; }}
                        );
                      }},
                      function (error) {{ fresh = error.name; }}
                    );
                  }}
                );
              }},
              function (error) {{ fresh = 'import:' + error.name; }}
            );
            crypto.subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-256' }}, false, ['sign', 'verify']).then(
              function (pair) {{
                return crypto.subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, pair.privateKey, message).then(
                  function (buffer) {{
                    return crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, pair.publicKey, buffer, message).then(
                      function (ok) {{
                        generated = ok && pair.publicKey.algorithm.namedCurve === 'P-256' ? 'yes' : 'no';
                      }},
                      function (error) {{ generated = error.name; }}
                    );
                  }},
                  function (error) {{ generated = error.name; }}
                );
              }},
              function (error) {{ generated = error.name; }}
            );
            crypto.subtle.importKey('raw', {public}, {{ name: 'ECDSA', namedCurve: 'P-256' }}, true, ['verify']).then(
              function (key) {{
                return crypto.subtle.verify({{ name: 'ECDSA', hash: 'SHA-1' }}, key, {signature}, message).then(
                  function () {{ badHash = 'ok'; }},
                  function (error) {{ badHash = error.name; }}
                );
              }}
            );
            ",
            public = js_bytes(&public),
            signature = js_bytes(&signature),
            pkcs8 = js_bytes(&pkcs8),
            message = js_bytes(b"sample"),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "verified")?, "yes");
        assert_eq!(eval(&mut realm, "forged")?, "no");
        assert_eq!(eval(&mut realm, "fresh")?, "yes");
        assert_eq!(eval(&mut realm, "generated")?, "yes");
        assert_eq!(eval(&mut realm, "badHash")?, "NotSupportedError");
        Ok(())
    }

    #[test]
    fn rsa_oaep_sha256_decrypts_wycheproof_and_round_trips() -> Result<(), VmError> {
        let pkcs8 =
            hex_bytes(include_str!("testdata/wycheproof_rsa_oaep_sha256_pkcs8.hex").trim())?;
        let ciphertext = hex_bytes(include_str!("testdata/wycheproof_tc1_ciphertext.hex").trim())?;
        let invalid = hex_bytes(include_str!("testdata/wycheproof_tc12_ciphertext.hex").trim())?;
        let private = RsaOaepSha256PrivateKey::from_pkcs8(&pkcs8)
            .map_err(|error| VmError::Host(error.to_string()))?;
        let spki = private
            .public_key()
            .to_spki()
            .map_err(|error| VmError::Host(error.to_string()))?;
        let mut realm = Realm::new()?;
        let source = format!(
            r"
            function text(buffer) {{
              var view = new Uint8Array(buffer);
              var out = '';
              for (var i = 0; i < view.length; i++) out += String.fromCharCode(view[i]);
              return out;
            }}
            var opened = 'pending';
            var padding = 'pending';
            var round = 'pending';
            var shape = 'pending';
            var label = new Uint8Array([1, 2, 3, 4]);
            var message = {message};
            crypto.subtle.importKey('pkcs8', {pkcs8}, {{ name: 'RSA-OAEP', hash: 'SHA-256' }}, false, ['decrypt']).then(
              function (key) {{
                shape = String(key.algorithm.modulusLength === 2048 && key.algorithm.hash.name === 'SHA-256' && key.algorithm.publicExponent instanceof Uint8Array && key.algorithm.publicExponent.length === 3 && key.algorithm.publicExponent[0] === 1 && key.algorithm.publicExponent[1] === 0 && key.algorithm.publicExponent[2] === 1);
                return crypto.subtle.decrypt({{ name: 'RSA-OAEP' }}, key, {ciphertext}).then(
                  function (buffer) {{
                    opened = text(buffer);
                    return crypto.subtle.decrypt({{ name: 'RSA-OAEP' }}, key, {invalid}).then(
                      function () {{ padding = 'ok'; }},
                      function (error) {{ padding = error.name; }}
                    );
                  }},
                  function (error) {{ opened = error.name; }}
                );
              }},
              function (error) {{ opened = 'import:' + error.name; }}
            );
            crypto.subtle.importKey('spki', {spki}, {{ name: 'RSA-OAEP', hash: 'SHA-256' }}, true, ['encrypt']).then(
              function (publicKey) {{
                return crypto.subtle.importKey('pkcs8', {pkcs8}, {{ name: 'RSA-OAEP', hash: 'SHA-256' }}, false, ['decrypt']).then(
                  function (privateKey) {{
                    return crypto.subtle.encrypt({{ name: 'RSA-OAEP', label: label }}, publicKey, message).then(
                      function (buffer) {{
                        return crypto.subtle.decrypt({{ name: 'RSA-OAEP', label: label }}, privateKey, buffer).then(
                          function (plain) {{ round = text(plain); }},
                          function (error) {{ round = error.name; }}
                        );
                      }},
                      function (error) {{ round = error.name; }}
                    );
                  }}
                );
              }},
              function (error) {{ round = 'import:' + error.name; }}
            );
            ",
            pkcs8 = js_bytes(&pkcs8),
            spki = js_bytes(&spki),
            ciphertext = js_bytes(&ciphertext),
            invalid = js_bytes(&invalid),
            message = js_bytes(b"oaep"),
        );
        eval(&mut realm, &source)?;
        assert_eq!(eval(&mut realm, "opened")?, "");
        assert_eq!(eval(&mut realm, "padding")?, "OperationError");
        assert_eq!(eval(&mut realm, "round")?, "oaep");
        assert_eq!(eval(&mut realm, "shape")?, "true");
        Ok(())
    }

    fn js_bytes(bytes: &[u8]) -> String {
        let parts: Vec<String> = bytes.iter().map(u8::to_string).collect();
        format!("new Uint8Array([{}])", parts.join(","))
    }

    fn hex_bytes(text: &str) -> Result<Vec<u8>, VmError> {
        super::decode_hex(text).map_err(|error| VmError::Host(error.to_owned()))
    }
}
