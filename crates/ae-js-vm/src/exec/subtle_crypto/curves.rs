//! Curve key formats and permissions, Web Cryptography Level 2 §§23, 25, 26.

use ae_storage::crypto::{
    CryptoError, EcdsaP256SigningKey, Ed25519SigningKey, OkpAlgorithm, X25519PrivateKey,
    ecdsa_p256_public_point, ecdsa_p256_public_spki,
};

use super::{
    CURVE_PRIVATE, CURVE_PUBLIC, Fail, ImportData, Interp, KEY_USAGES, KeyFormat, USE_DERIVE_BITS,
    USE_DERIVE_KEY, USE_SIGN, USE_VERIFY, Val, decode_hex, host, install_named_key, jwk,
    kdf_failure, new_array_buffer, reject_named, usage_names,
};
use crate::exec::subtle_agree::import_failure;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum Curve {
    Ed25519,
    X25519,
    P256,
}

impl Curve {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519",
            Self::X25519 => "X25519",
            Self::P256 => "P-256",
        }
    }

    pub(super) fn normalize<'gc>(
        vm: &mut Interp<'gc>,
        name: &str,
        algorithm: Val<'gc>,
    ) -> Result<Option<Self>, Fail<'gc>> {
        if name.eq_ignore_ascii_case("Ed25519") {
            return Ok(Some(Self::Ed25519));
        }
        if name.eq_ignore_ascii_case("X25519") {
            return Ok(Some(Self::X25519));
        }
        if !name.eq_ignore_ascii_case("ECDSA") {
            return Ok(None);
        }
        if !vm.is_object(algorithm)? {
            return Err(vm.type_error("ECDSA parameters are missing namedCurve"));
        }
        let curve = vm.get_str(algorithm, "namedCurve")?;
        if vm.is_undefined(curve) {
            return Err(vm.type_error("ECDSA parameters are missing namedCurve"));
        }
        if vm.to_string(curve)? != "P-256" {
            return reject_named(vm, "NotSupportedError", "ECDSA namedCurve must be P-256");
        }
        Ok(Some(Self::P256))
    }

    fn okp(self) -> Option<OkpAlgorithm> {
        match self {
            Self::Ed25519 => Some(OkpAlgorithm::Ed25519),
            Self::X25519 => Some(OkpAlgorithm::X25519),
            Self::P256 => None,
        }
    }

    fn allowed_usages(self, private: bool) -> u32 {
        match (self, private) {
            (Self::X25519, true) => USE_DERIVE_BITS | USE_DERIVE_KEY,
            (Self::X25519, false) => 0,
            (_, true) => USE_SIGN,
            (_, false) => USE_VERIFY,
        }
    }

    /// Spec: Web Cryptography Level 2 §§14.3.6, 14.3.9. A private key
    /// requires at least one usage. A public key may have none.
    fn install<'gc>(
        self,
        vm: &mut Interp<'gc>,
        bytes: &[u8],
        private: bool,
        extractable: bool,
        bits: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if private && bits == 0 {
            return reject_named(vm, "SyntaxError", "Private keys require a usage");
        }
        let (kind, id) = if private {
            ("private", CURVE_PRIVATE)
        } else {
            ("public", CURVE_PUBLIC)
        };
        let name = if self == Self::P256 {
            "ECDSA"
        } else {
            self.name()
        };
        let key = install_named_key(
            vm,
            name,
            bytes,
            bits,
            id,
            extractable,
            kind,
            &usage_names(bits),
        )?;
        if self == Self::P256 {
            let algorithm = vm.get_str(key, "algorithm")?;
            let curve = vm.new_string(self.name())?;
            vm.create_data_str(algorithm, "namedCurve", curve)?;
        }
        Ok(key)
    }

    /// Spec: Web Cryptography Level 2 §§23.7.4, 25.3.4 and 26.3.3.
    /// The container determines the key type before usage validation.
    pub(super) fn import<'gc>(
        self,
        vm: &mut Interp<'gc>,
        data: ImportData,
        extractable: bool,
        usages: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let private = match &data {
            ImportData::Jwk(key) => key.d.is_some(),
            ImportData::Bytes(format, _) => *format == KeyFormat::Pkcs8,
        };
        let bits = usage_bits(vm, usages, self.allowed_usages(private))?;
        let bytes = match data {
            ImportData::Jwk(key) => jwk::import_curve(vm, &key, self, extractable, bits)?,
            ImportData::Bytes(format, bytes) => self
                .import_binary(format, bytes)
                .map_err(|error| import_failure(vm, error))?,
        };
        self.install(vm, &bytes, private, extractable, bits)
    }

    fn import_binary(self, format: KeyFormat, bytes: Vec<u8>) -> Result<Vec<u8>, CryptoError> {
        if let Some(algorithm) = self.okp() {
            return match format {
                KeyFormat::Raw if bytes.len() == 32 => Ok(bytes),
                KeyFormat::Spki => Ok(algorithm.decode_spki(&bytes)?.to_vec()),
                KeyFormat::Pkcs8 => Ok(algorithm.decode_pkcs8(&bytes)?.to_vec()),
                _ => Err(CryptoError::InvalidPublicKey),
            };
        }
        match format {
            KeyFormat::Pkcs8 => {
                EcdsaP256SigningKey::from_pkcs8(&bytes)?;
                Ok(bytes)
            }
            KeyFormat::Raw if bytes.len() == 65 => Ok(ecdsa_p256_public_point(&bytes)?.to_vec()),
            KeyFormat::Spki if bytes.len() != 65 => Ok(ecdsa_p256_public_point(&bytes)?.to_vec()),
            _ => Err(CryptoError::InvalidPublicKey),
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.3, 25.3.3, 26.3.2.
    pub(super) fn generate<'gc>(
        self,
        vm: &mut Interp<'gc>,
        extractable: bool,
        usages: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let bits = usage_bits(
            vm,
            usages,
            self.allowed_usages(true) | self.allowed_usages(false),
        )?;
        let private_bits = bits & self.allowed_usages(true);
        if private_bits == 0 {
            return reject_named(vm, "SyntaxError", "Private keys require a usage");
        }
        let (private, public) = self
            .generate_bytes()
            .map_err(|error| kdf_failure(vm, error))?;
        let private_key = self.install(vm, &private, true, extractable, private_bits)?;
        let public_key =
            self.install(vm, &public, false, true, bits & self.allowed_usages(false))?;
        let pair = vm.new_object()?;
        vm.create_data_str(pair, "publicKey", public_key)?;
        vm.create_data_str(pair, "privateKey", private_key)?;
        Ok(pair)
    }

    fn generate_bytes(self) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
        match self {
            Self::Ed25519 => {
                let key = Ed25519SigningKey::generate()?;
                Ok((key.seed_bytes()?.to_vec(), key.public_key_bytes().to_vec()))
            }
            Self::X25519 => {
                let key = X25519PrivateKey::generate()?;
                Ok((key.to_bytes()?.to_vec(), key.public_key_bytes()?.to_vec()))
            }
            Self::P256 => {
                let key = EcdsaP256SigningKey::generate()?;
                Ok((key.to_pkcs8()?, key.public_key_bytes()?.to_vec()))
            }
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.5, 25.3.5, 26.3.4.
    /// The caller checks extractability against the key's internal flags.
    pub(in crate::exec) fn export<'gc>(
        self,
        vm: &mut Interp<'gc>,
        format: KeyFormat,
        id: u32,
        usages: u32,
        text: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if format == KeyFormat::Jwk {
            return jwk::export_curve(vm, self, id, usages, text);
        }
        let bytes = decode_hex(text).map_err(host)?;
        let output = match (format, id, self.okp()) {
            (KeyFormat::Raw, CURVE_PUBLIC, _) | (KeyFormat::Pkcs8, CURVE_PRIVATE, None) => bytes,
            (KeyFormat::Spki, CURVE_PUBLIC, Some(algorithm)) => {
                algorithm.encode_spki(okp_bytes(&bytes).map_err(host)?)
            }
            (KeyFormat::Pkcs8, CURVE_PRIVATE, Some(algorithm)) => {
                algorithm.encode_pkcs8(okp_bytes(&bytes).map_err(host)?)
            }
            (KeyFormat::Spki, CURVE_PUBLIC, None) => {
                let point = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| host("Invalid P-256 point"))?;
                ecdsa_p256_public_spki(point).map_err(|error| kdf_failure(vm, error))?
            }
            _ => {
                return reject_named(
                    vm,
                    "InvalidAccessError",
                    "Format does not match curve key type",
                );
            }
        };
        Ok(Val::from_cell(new_array_buffer(vm, output)?))
    }
}

fn okp_bytes(bytes: &[u8]) -> Result<&[u8; 32], &'static str> {
    bytes.try_into().map_err(|_| "Invalid curve key length")
}

fn usage_bits<'gc>(
    vm: &mut Interp<'gc>,
    usages: &[String],
    allowed: u32,
) -> Result<u32, Fail<'gc>> {
    let mut bits = 0;
    for usage in usages {
        let Some(&(_, flag)) = KEY_USAGES.iter().find(|(label, _)| usage == label) else {
            return Err(vm.type_error("Unrecognized key usage"));
        };
        if allowed & flag == 0 {
            return reject_named(vm, "SyntaxError", "Key usage does not match curve key type");
        }
        bits |= flag;
    }
    Ok(bits)
}

#[cfg(test)]
mod tests;
