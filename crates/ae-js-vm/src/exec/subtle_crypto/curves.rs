//! Curve key formats and permissions, Web Cryptography Level 2 §§23, 24, 25, 26.

use ae_storage::crypto::{
    CryptoError, EcCurve, EcSigningKey, EcdhPrivateKey, Ed25519SigningKey, OkpAlgorithm,
    X25519PrivateKey, ec_public_point_from_raw, ec_public_point_from_spki, ec_public_spki,
};

use super::{
    CURVE_PRIVATE, CURVE_PUBLIC, Fail, ImportData, Interp, KEY_USAGES, KeyFormat, USE_DERIVE_BITS,
    USE_DERIVE_KEY, USE_SIGN, USE_VERIFY, Val, decode_hex, host, install_named_key, jwk,
    kdf_failure, new_array_buffer, reject_named, usage_names,
};
use crate::exec::subtle_agree::import_failure;

/// Encodes `(private, curve)` into `JsCell::func_id` on branded `ECDSA`/`ECDH`
/// `CryptoKey`s so script edits to `key.algorithm.namedCurve` or `key.type`
/// cannot confuse cryptographic operations or key export.
pub(in crate::exec) const fn encode_ec_slot(private: bool, curve: EcCurve) -> u32 {
    let side = if private { CURVE_PRIVATE } else { CURVE_PUBLIC };
    let curve_tag = match curve {
        EcCurve::P256 => 0,
        EcCurve::P384 => 1,
        EcCurve::P521 => 2,
    };
    (curve_tag << 2) | side
}

/// Decodes `(private, curve)` from `JsCell::func_id` on an `ECDSA`/`ECDH` key.
pub(in crate::exec) const fn decode_ec_slot(func_id: u32) -> Result<(bool, EcCurve), &'static str> {
    let private = match func_id & 0b11 {
        CURVE_PRIVATE => true,
        CURVE_PUBLIC => false,
        _ => return Err("Invalid EC key side slot"),
    };
    let curve = match func_id >> 2 {
        0 => EcCurve::P256,
        1 => EcCurve::P384,
        2 => EcCurve::P521,
        _ => return Err("Invalid EC curve slot"),
    };
    Ok((private, curve))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum Curve {
    Ed25519,
    X25519,
    Ecdsa(EcCurve),
    Ecdh(EcCurve),
}

impl Curve {
    pub(super) const fn algorithm_label(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519",
            Self::X25519 => "X25519",
            Self::Ecdsa(_) => "ECDSA",
            Self::Ecdh(_) => "ECDH",
        }
    }

    pub(super) const fn curve_name(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519",
            Self::X25519 => "X25519",
            Self::Ecdsa(ec) | Self::Ecdh(ec) => ec.name(),
        }
    }

    pub(super) const fn ec_curve(self) -> Option<EcCurve> {
        match self {
            Self::Ecdsa(ec) | Self::Ecdh(ec) => Some(ec),
            Self::Ed25519 | Self::X25519 => None,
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
        let is_ecdsa = name.eq_ignore_ascii_case("ECDSA");
        let is_ecdh = name.eq_ignore_ascii_case("ECDH");
        if !is_ecdsa && !is_ecdh {
            return Ok(None);
        }
        let label = if is_ecdsa { "ECDSA" } else { "ECDH" };
        if !vm.is_object(algorithm)? {
            return Err(vm.type_error(&format!("{label} parameters are missing namedCurve")));
        }
        let curve_val = vm.get_str(algorithm, "namedCurve")?;
        if vm.is_undefined(curve_val) {
            return Err(vm.type_error(&format!("{label} parameters are missing namedCurve")));
        }
        let curve_text = vm.to_string(curve_val)?;
        let Some(ec) = EcCurve::from_name(&curve_text) else {
            return reject_named(
                vm,
                "NotSupportedError",
                &format!("{label} namedCurve must be P-256, P-384, or P-521"),
            );
        };
        Ok(Some(if is_ecdsa {
            Self::Ecdsa(ec)
        } else {
            Self::Ecdh(ec)
        }))
    }

    const fn okp(self) -> Option<OkpAlgorithm> {
        match self {
            Self::Ed25519 => Some(OkpAlgorithm::Ed25519),
            Self::X25519 => Some(OkpAlgorithm::X25519),
            Self::Ecdsa(_) | Self::Ecdh(_) => None,
        }
    }

    const fn allowed_usages(self, private: bool) -> u32 {
        match (self, private) {
            (Self::X25519 | Self::Ecdh(_), true) => USE_DERIVE_BITS | USE_DERIVE_KEY,
            (Self::X25519 | Self::Ecdh(_), false) => 0,
            (Self::Ed25519 | Self::Ecdsa(_), true) => USE_SIGN,
            (Self::Ed25519 | Self::Ecdsa(_), false) => USE_VERIFY,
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
        let kind = if private { "private" } else { "public" };
        let id = match self.ec_curve() {
            Some(ec) => encode_ec_slot(private, ec),
            None if private => CURVE_PRIVATE,
            None => CURVE_PUBLIC,
        };
        let key = install_named_key(
            vm,
            self.algorithm_label(),
            bytes,
            bits,
            id,
            extractable,
            kind,
            &usage_names(bits),
        )?;
        if let Some(ec) = self.ec_curve() {
            let algorithm = vm.get_str(key, "algorithm")?;
            let curve = vm.new_string(ec.name())?;
            vm.create_data_str(algorithm, "namedCurve", curve)?;
        }
        Ok(key)
    }

    /// Spec: Web Cryptography Level 2 §§23.7.4, 24.5.4, 25.3.4, and 26.3.3.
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
        let Some(ec) = self.ec_curve() else {
            return Err(CryptoError::Internal);
        };
        match format {
            KeyFormat::Pkcs8 => match self {
                Self::Ecdsa(_) => Ok(EcSigningKey::from_pkcs8(ec, &bytes)?.to_pkcs8().to_vec()),
                Self::Ecdh(_) => Ok(EcdhPrivateKey::from_pkcs8(ec, &bytes)?.to_pkcs8().to_vec()),
                Self::Ed25519 | Self::X25519 => Err(CryptoError::Internal),
            },
            KeyFormat::Raw => ec_public_point_from_raw(ec, &bytes),
            KeyFormat::Spki => ec_public_point_from_spki(ec, &bytes),
            KeyFormat::Jwk => Err(CryptoError::InvalidPublicKey),
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.3, 24.5.3, 25.3.3, 26.3.2.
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
            Self::Ecdsa(ec) => {
                let key = EcSigningKey::generate(ec)?;
                Ok((key.to_pkcs8().to_vec(), key.public_key_bytes().to_vec()))
            }
            Self::Ecdh(ec) => {
                let key = EcdhPrivateKey::generate(ec)?;
                Ok((key.to_pkcs8().to_vec(), key.public_key_bytes()?))
            }
        }
    }

    /// Spec: Web Cryptography Level 2 §§23.7.5, 24.5.5, 25.3.5, 26.3.4.
    /// The caller checks extractability against the key's internal flags.
    pub(in crate::exec) fn export<'gc>(
        self,
        vm: &mut Interp<'gc>,
        format: KeyFormat,
        func_id: u32,
        usages: u32,
        text: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if format == KeyFormat::Jwk {
            return jwk::export_curve(vm, self, func_id, usages, text);
        }
        let bytes = decode_hex(text).map_err(host)?;
        if let Some(algorithm) = self.okp() {
            let output = match (format, func_id) {
                (KeyFormat::Raw, CURVE_PUBLIC) => bytes,
                (KeyFormat::Spki, CURVE_PUBLIC) => {
                    algorithm.encode_spki(okp_bytes(&bytes).map_err(host)?)
                }
                (KeyFormat::Pkcs8, CURVE_PRIVATE) => {
                    algorithm.encode_pkcs8(okp_bytes(&bytes).map_err(host)?)
                }
                _ => {
                    return reject_named(
                        vm,
                        "InvalidAccessError",
                        "Format does not match curve key type",
                    );
                }
            };
            return Ok(Val::from_cell(new_array_buffer(vm, output)?));
        }
        let Some(ec) = self.ec_curve() else {
            return Err(host("Invalid curve export target"));
        };
        let (private, stored_ec) = decode_ec_slot(func_id).map_err(host)?;
        if stored_ec != ec {
            return Err(host("EC curve slot mismatch"));
        }
        let output = match (format, private) {
            (KeyFormat::Raw, false) | (KeyFormat::Pkcs8, true) => bytes,
            (KeyFormat::Spki, false) => {
                ec_public_spki(ec, &bytes).map_err(|error| kdf_failure(vm, error))?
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
