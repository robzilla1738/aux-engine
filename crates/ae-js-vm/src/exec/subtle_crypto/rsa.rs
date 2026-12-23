//! `RSASSA-PKCS1-v1_5` and `RSA-OAEP` key operations on `crypto.subtle`.
//!
//! Spec: Web Cryptography API Level 2 §§20 (`RSASSA-PKCS1-v1_5`) and 22
//! (`RSA-OAEP`). Internal key metadata (`private` vs. `public` and
//! `SHA-256`/`384`/`512`) is packed into `func_id` on the branded `CryptoKey`
//! cell so script modifications to `key.algorithm` or `key.type` never affect
//! cryptographic dispatch or JWK export.

use ae_storage::crypto::{RsaPrivateKey, RsaPublicKey, SecureHashAlgorithm};

use super::{
    Fail, ImportData, Interp, KEY_USAGES, KIND_TYPED_ARRAY, KeyFormat, USE_DECRYPT, USE_ENCRYPT,
    USE_SIGN, USE_UNWRAP, USE_VERIFY, USE_WRAP, Val, algorithm_name, buffer_source, decode_hex,
    fail_gc, hash_label, host, install_named_key, jwk, kdf_failure, load_branded_key_id,
    new_array_buffer, reject_named, usage_names,
};
use crate::buffer::EL_UINT8;
use crate::exec::subtle_agree::import_failure;

const RSA_PRIV_SHA256: u32 = 1;
const RSA_PUB_SHA256: u32 = 2;
const RSA_PRIV_SHA384: u32 = 3;
const RSA_PUB_SHA384: u32 = 4;
const RSA_PRIV_SHA512: u32 = 5;
const RSA_PUB_SHA512: u32 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum RsaScheme {
    RsassaPkcs1v1_5,
    RsaPss,
    RsaOaep,
}

impl RsaScheme {
    pub(in crate::exec) fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("RSASSA-PKCS1-v1_5") {
            Some(Self::RsassaPkcs1v1_5)
        } else if name.eq_ignore_ascii_case("RSA-PSS") {
            Some(Self::RsaPss)
        } else if name.eq_ignore_ascii_case("RSA-OAEP") {
            Some(Self::RsaOaep)
        } else {
            None
        }
    }

    pub(in crate::exec) const fn canonical_name(self) -> &'static str {
        match self {
            Self::RsassaPkcs1v1_5 => "RSASSA-PKCS1-v1_5",
            Self::RsaPss => "RSA-PSS",
            Self::RsaOaep => "RSA-OAEP",
        }
    }

    const fn allowed_usages(self, private: bool) -> u32 {
        match (self, private) {
            (Self::RsassaPkcs1v1_5 | Self::RsaPss, true) => USE_SIGN,
            (Self::RsassaPkcs1v1_5 | Self::RsaPss, false) => USE_VERIFY,
            (Self::RsaOaep, true) => USE_DECRYPT | USE_UNWRAP,
            (Self::RsaOaep, false) => USE_ENCRYPT | USE_WRAP,
        }
    }

    /// Spec: Web Cryptography API Level 2 §§20.4.4, 22.4.4.
    pub(in crate::exec) fn import<'gc>(
        self,
        vm: &mut Interp<'gc>,
        data: ImportData,
        algorithm: Val<'gc>,
        extractable: bool,
        usages: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let hash = rsa_hash_parameter(vm, algorithm, self.canonical_name())?;
        match data {
            ImportData::Bytes(KeyFormat::Pkcs8, bytes) => {
                let usage_bits = self.validate_side_usages(vm, usages, true)?;
                let parsed =
                    RsaPrivateKey::from_pkcs8(&bytes).map_err(|error| import_failure(vm, error))?;
                let public = parsed
                    .public_key()
                    .map_err(|error| kdf_failure(vm, error))?;
                let bits = public
                    .modulus_bits()
                    .map_err(|error| kdf_failure(vm, error))?;
                self.install_key(
                    vm,
                    parsed.to_pkcs8(),
                    true,
                    hash,
                    extractable,
                    usage_bits,
                    bits,
                    public.public_exponent(),
                )
            }
            ImportData::Bytes(KeyFormat::Spki, bytes) => {
                let usage_bits = self.validate_side_usages(vm, usages, false)?;
                let parsed =
                    RsaPublicKey::from_spki(&bytes).map_err(|error| import_failure(vm, error))?;
                let bits = parsed
                    .modulus_bits()
                    .map_err(|error| kdf_failure(vm, error))?;
                self.install_key(
                    vm,
                    parsed.to_spki(),
                    false,
                    hash,
                    extractable,
                    usage_bits,
                    bits,
                    parsed.public_exponent(),
                )
            }
            ImportData::Bytes(KeyFormat::Raw, _) => reject_named(
                vm,
                "NotSupportedError",
                &format!("{} import does not support raw keys", self.canonical_name()),
            ),
            ImportData::Bytes(KeyFormat::Jwk, _) => {
                Err(host("JWK import must arrive via ImportData::Jwk"))
            }
            ImportData::Jwk(key) => {
                let private = key.d.is_some();
                let usage_bits = self.validate_side_usages(vm, usages, private)?;
                let imported = jwk::import_rsa(vm, &key, self, hash, extractable, usage_bits)?;
                self.install_key(
                    vm,
                    &imported.bytes,
                    imported.private,
                    hash,
                    extractable,
                    usage_bits,
                    imported.modulus_bits,
                    &imported.public_exponent,
                )
            }
        }
    }

    /// Spec: Web Cryptography API Level 2 §§20.4.3, 22.4.3.
    pub(in crate::exec) fn generate<'gc>(
        self,
        vm: &mut Interp<'gc>,
        algorithm: Val<'gc>,
        extractable: bool,
        usages: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (modulus_bits, public_exponent, hash) =
            rsa_keygen_params(vm, algorithm, self.canonical_name())?;
        let allowed_all = self.allowed_usages(true) | self.allowed_usages(false);
        let usage_bits = parse_usage_mask(vm, usages, allowed_all, self.canonical_name())?;
        let private_bits = usage_bits & self.allowed_usages(true);
        if private_bits == 0 {
            return reject_named(
                vm,
                "SyntaxError",
                &format!(
                    "{} private key usages must not be empty",
                    self.canonical_name()
                ),
            );
        }
        let public_bits = usage_bits & self.allowed_usages(false);
        let generated = RsaPrivateKey::generate(modulus_bits, &public_exponent)
            .map_err(|error| kdf_failure(vm, error))?;
        let public = generated
            .public_key()
            .map_err(|error| kdf_failure(vm, error))?;
        let actual_bits = public
            .modulus_bits()
            .map_err(|error| kdf_failure(vm, error))?;
        let private_key = self.install_key(
            vm,
            generated.to_pkcs8(),
            true,
            hash,
            extractable,
            private_bits,
            actual_bits,
            public.public_exponent(),
        )?;
        let public_key = self.install_key(
            vm,
            public.to_spki(),
            false,
            hash,
            true,
            public_bits,
            actual_bits,
            public.public_exponent(),
        )?;
        let pair = vm.new_object()?;
        vm.create_data_str(pair, "publicKey", public_key)?;
        vm.create_data_str(pair, "privateKey", private_key)?;
        Ok(pair)
    }

    /// Spec: Web Cryptography API Level 2 §§20.4.5, 22.4.5.
    pub(in crate::exec) fn export<'gc>(
        self,
        vm: &mut Interp<'gc>,
        format: KeyFormat,
        func_id: u32,
        usages: u32,
        text: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (private, hash) = decode_rsa_slot(func_id).map_err(host)?;
        match format {
            KeyFormat::Raw => reject_named(
                vm,
                "NotSupportedError",
                &format!(
                    "{} export does not support raw format",
                    self.canonical_name()
                ),
            ),
            KeyFormat::Jwk => jwk::export_rsa(vm, self, hash, private, usages, text),
            KeyFormat::Pkcs8 if private => {
                let bytes = decode_hex(text).map_err(host)?;
                Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
            }
            KeyFormat::Spki if !private => {
                let bytes = decode_hex(text).map_err(host)?;
                Ok(Val::from_cell(new_array_buffer(vm, bytes)?))
            }
            KeyFormat::Pkcs8 | KeyFormat::Spki => reject_named(
                vm,
                "InvalidAccessError",
                &format!(
                    "{} export format does not match the key type",
                    self.canonical_name()
                ),
            ),
        }
    }

    fn validate_side_usages<'gc>(
        self,
        vm: &mut Interp<'gc>,
        usages: &[String],
        private: bool,
    ) -> Result<u32, Fail<'gc>> {
        let bits = parse_usage_mask(
            vm,
            usages,
            self.allowed_usages(private),
            self.canonical_name(),
        )?;
        if private && bits == 0 {
            return reject_named(
                vm,
                "SyntaxError",
                &format!(
                    "{} private key usages must not be empty",
                    self.canonical_name()
                ),
            );
        }
        Ok(bits)
    }

    #[allow(clippy::too_many_arguments)]
    fn install_key<'gc>(
        self,
        vm: &mut Interp<'gc>,
        bytes: &[u8],
        private: bool,
        hash: SecureHashAlgorithm,
        extractable: bool,
        usage_bits: u32,
        modulus_bits: u32,
        public_exponent: &[u8],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let func_id = encode_rsa_slot(private, hash);
        let key_type = if private { "private" } else { "public" };
        let key = install_named_key(
            vm,
            self.canonical_name(),
            bytes,
            usage_bits,
            func_id,
            extractable,
            key_type,
            &usage_names(usage_bits),
        )?;
        let algorithm = vm.get_str(key, "algorithm")?;
        vm.create_data_str(
            algorithm,
            "modulusLength",
            Val::number(f64::from(modulus_bits)),
        )?;
        let view = vm.text_codec_new_uint8_array(public_exponent.to_vec())?;
        vm.create_data_str(algorithm, "publicExponent", view)?;
        let hash_obj = vm.new_object()?;
        let hash_name = vm.new_string(hash_label(hash))?;
        vm.create_data_str(hash_obj, "name", hash_name)?;
        vm.create_data_str(algorithm, "hash", hash_obj)?;
        Ok(key)
    }
}

/// Spec: Web Cryptography API Level 2 §20.4.1 (`RSASSA-PKCS1-v1_5` sign).
pub(in crate::exec) fn sign_pkcs1<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (bytes, hash) = load_rsa_key(vm, key, RsaScheme::RsassaPkcs1v1_5, true, USE_SIGN, "sign")?;
    let Some(message) = buffer_source(vm, data, "sign")? else {
        return Err(vm.type_error("SubtleCrypto.sign requires a BufferSource"));
    };
    let signing = RsaPrivateKey::from_pkcs8(&bytes).map_err(|error| kdf_failure(vm, error))?;
    let sig = signing
        .sign_pkcs1_v1_5(hash, &message)
        .map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::from_cell(new_array_buffer(vm, sig)?))
}

/// Spec: Web Cryptography API Level 2 §20.4.2 (`RSASSA-PKCS1-v1_5` verify).
pub(in crate::exec) fn verify_pkcs1<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (bytes, hash) = load_rsa_key(
        vm,
        key,
        RsaScheme::RsassaPkcs1v1_5,
        false,
        USE_VERIFY,
        "verify",
    )?;
    let Some(signature) = buffer_source(vm, signature, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a signature BufferSource"));
    };
    let Some(message) = buffer_source(vm, data, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a BufferSource"));
    };
    let public = RsaPublicKey::from_spki(&bytes).map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::bool(
        public.verify_pkcs1_v1_5(hash, &message, &signature),
    ))
}

/// Spec: Web Cryptography API Level 2 §21.4.1 (`RSA-PSS` sign).
pub(in crate::exec) fn sign_pss<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let salt_len = rsa_pss_salt_length(vm, algorithm)?;
    let (bytes, hash) = load_rsa_key(vm, key, RsaScheme::RsaPss, true, USE_SIGN, "sign")?;
    let Some(message) = buffer_source(vm, data, "sign")? else {
        return Err(vm.type_error("SubtleCrypto.sign requires a BufferSource"));
    };
    let signing = RsaPrivateKey::from_pkcs8(&bytes).map_err(|error| kdf_failure(vm, error))?;
    let sig = signing
        .sign_pss(hash, salt_len, &message)
        .map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::from_cell(new_array_buffer(vm, sig)?))
}

/// Spec: Web Cryptography API Level 2 §21.4.2 (`RSA-PSS` verify).
pub(in crate::exec) fn verify_pss<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    signature: Val<'gc>,
    data: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let salt_len = rsa_pss_salt_length(vm, algorithm)?;
    let (bytes, hash) = load_rsa_key(vm, key, RsaScheme::RsaPss, false, USE_VERIFY, "verify")?;
    let Some(signature) = buffer_source(vm, signature, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a signature BufferSource"));
    };
    let Some(message) = buffer_source(vm, data, "verify")? else {
        return Err(vm.type_error("SubtleCrypto.verify requires a BufferSource"));
    };
    let public = RsaPublicKey::from_spki(&bytes).map_err(|error| kdf_failure(vm, error))?;
    Ok(Val::bool(
        public.verify_pss(hash, salt_len, &message, &signature),
    ))
}

fn rsa_pss_salt_length<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<u32, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error("RSA-PSS parameters require saltLength"));
    }
    let value = vm.get_str(algorithm, "saltLength")?;
    if vm.is_undefined(value) {
        return Err(vm.type_error("RSA-PSS parameters require saltLength"));
    }
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return Err(vm.type_error("RSA-PSS saltLength is out of range"));
    }
    let truncated = number.trunc();
    if truncated < 0.0 || truncated > f64::from(u32::MAX) {
        return Err(vm.type_error("RSA-PSS saltLength is out of range"));
    }
    Ok(truncated as u32)
}

/// Spec: Web Cryptography API Level 2 §22.4.1 / §22.4.2 (`RSA-OAEP` encrypt/decrypt).
pub(in crate::exec) fn rsa_oaep_cipher<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    data: Val<'gc>,
    encrypting: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let verb = if encrypting { "encrypt" } else { "decrypt" };
    let Some(bytes) = buffer_source(vm, data, verb)? else {
        return Err(vm.type_error(&format!("SubtleCrypto.{verb} requires a BufferSource")));
    };
    let output = if encrypting {
        oaep_encrypt_bytes(vm, algorithm, key, &bytes, USE_ENCRYPT, "encrypt")?
    } else {
        oaep_decrypt_bytes(vm, algorithm, key, &bytes, USE_DECRYPT, "decrypt")?
    };
    Ok(Val::from_cell(new_array_buffer(vm, output)?))
}

pub(in crate::exec) fn oaep_encrypt_bytes<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    plaintext: &[u8],
    usage_bit: u32,
    usage_name: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let (key_bytes, hash) =
        load_rsa_key(vm, key, RsaScheme::RsaOaep, false, usage_bit, usage_name)?;
    let label = optional_oaep_label(vm, algorithm)?;
    let public = RsaPublicKey::from_spki(&key_bytes).map_err(|error| kdf_failure(vm, error))?;
    public
        .encrypt_oaep(hash, plaintext, &label)
        .map_err(|error| kdf_failure(vm, error))
}

pub(in crate::exec) fn oaep_decrypt_bytes<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    key: Val<'gc>,
    ciphertext: &[u8],
    usage_bit: u32,
    usage_name: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let (key_bytes, hash) = load_rsa_key(vm, key, RsaScheme::RsaOaep, true, usage_bit, usage_name)?;
    let label = optional_oaep_label(vm, algorithm)?;
    let private = RsaPrivateKey::from_pkcs8(&key_bytes).map_err(|error| kdf_failure(vm, error))?;
    private
        .decrypt_oaep(hash, ciphertext, &label)
        .map_err(|error| kdf_failure(vm, error))
}

const fn encode_rsa_slot(private: bool, hash: SecureHashAlgorithm) -> u32 {
    match (private, hash) {
        (true, SecureHashAlgorithm::Sha256) => RSA_PRIV_SHA256,
        (false, SecureHashAlgorithm::Sha256) => RSA_PUB_SHA256,
        (true, SecureHashAlgorithm::Sha384) => RSA_PRIV_SHA384,
        (false, SecureHashAlgorithm::Sha384) => RSA_PUB_SHA384,
        (true, SecureHashAlgorithm::Sha512) => RSA_PRIV_SHA512,
        (false, SecureHashAlgorithm::Sha512) => RSA_PUB_SHA512,
    }
}

const fn decode_rsa_slot(func_id: u32) -> Result<(bool, SecureHashAlgorithm), &'static str> {
    match func_id {
        RSA_PRIV_SHA256 => Ok((true, SecureHashAlgorithm::Sha256)),
        RSA_PUB_SHA256 => Ok((false, SecureHashAlgorithm::Sha256)),
        RSA_PRIV_SHA384 => Ok((true, SecureHashAlgorithm::Sha384)),
        RSA_PUB_SHA384 => Ok((false, SecureHashAlgorithm::Sha384)),
        RSA_PRIV_SHA512 => Ok((true, SecureHashAlgorithm::Sha512)),
        RSA_PUB_SHA512 => Ok((false, SecureHashAlgorithm::Sha512)),
        _ => Err("RSA key slot is corrupt"),
    }
}

fn load_rsa_key<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: RsaScheme,
    private: bool,
    usage_bit: u32,
    operation: &str,
) -> Result<(Vec<u8>, SecureHashAlgorithm), Fail<'gc>> {
    let (name, stored_id, usages, text) = load_branded_key_id(vm, key)?;
    if name != expected.canonical_name() {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey algorithm is not {}", expected.canonical_name()),
        );
    }
    let (is_private, hash) = decode_rsa_slot(stored_id).map_err(host)?;
    if is_private != private || usages & usage_bit == 0 {
        return reject_named(
            vm,
            "InvalidAccessError",
            &format!("CryptoKey usages do not include {operation}"),
        );
    }
    Ok((decode_hex(&text).map_err(host)?, hash))
}

fn parse_usage_mask<'gc>(
    vm: &mut Interp<'gc>,
    usages: &[String],
    allowed: u32,
    which: &str,
) -> Result<u32, Fail<'gc>> {
    let mut bits = 0_u32;
    for usage in usages {
        let Some(&(_, bit)) = KEY_USAGES
            .iter()
            .find(|&&(label, _)| label == usage.as_str())
        else {
            return Err(vm.type_error("Key usage is not a recognized KeyUsage"));
        };
        if allowed & bit == 0 {
            return reject_named(vm, "SyntaxError", &format!("Invalid {which} key usage"));
        }
        bits |= bit;
    }
    Ok(bits)
}

fn rsa_hash_parameter<'gc>(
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
        _ => reject_named(
            vm,
            "NotSupportedError",
            &format!("Unsupported {which} hash"),
        ),
    }
}

fn rsa_keygen_params<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
    which: &str,
) -> Result<(u32, Vec<u8>, SecureHashAlgorithm), Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Err(vm.type_error(&format!("{which} key generation requires parameters")));
    }
    let mod_val = vm.get_str(algorithm, "modulusLength")?;
    if vm.is_undefined(mod_val) {
        return Err(vm.type_error(&format!("{which} parameters require modulusLength")));
    }
    let number = vm.to_number(mod_val)?;
    if !number.is_finite() {
        return Err(vm.type_error("RSA modulusLength is out of range"));
    }
    let truncated = number.trunc();
    if truncated < 0.0 || truncated > f64::from(u32::MAX) {
        return Err(vm.type_error("RSA modulusLength is out of range"));
    }
    let modulus_bits = truncated as u32;

    let exp_val = vm.get_str(algorithm, "publicExponent")?;
    let public_exponent = big_integer_uint8_array(vm, exp_val, which)?;
    let hash = rsa_hash_parameter(vm, algorithm, which)?;
    Ok((modulus_bits, public_exponent, hash))
}

/// Spec: Web Cryptography API Level 2 §11 (`typedef Uint8Array BigInteger`).
fn big_integer_uint8_array<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    which: &str,
) -> Result<Vec<u8>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Err(vm.type_error(&format!("{which} publicExponent must be a Uint8Array")));
    };
    if vm.kind(cell)? != KIND_TYPED_ARRAY {
        return Err(vm.type_error(&format!("{which} publicExponent must be a Uint8Array")));
    }
    let element = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
    if element != EL_UINT8 {
        return Err(vm.type_error(&format!("{which} publicExponent must be a Uint8Array")));
    }
    buffer_source(vm, value, "generateKey")?
        .ok_or_else(|| vm.type_error(&format!("{which} publicExponent must be a Uint8Array")))
}

fn optional_oaep_label<'gc>(
    vm: &mut Interp<'gc>,
    algorithm: Val<'gc>,
) -> Result<Vec<u8>, Fail<'gc>> {
    if !vm.is_object(algorithm)? {
        return Ok(Vec::new());
    }
    let label = vm.get_str(algorithm, "label")?;
    if vm.is_undefined(label) {
        return Ok(Vec::new());
    }
    buffer_source(vm, label, "RSA-OAEP")?
        .ok_or_else(|| vm.type_error("RSA-OAEP label must be a BufferSource"))
}

#[cfg(test)]
mod tests;
