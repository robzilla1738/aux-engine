//! RSA JSON Web Keys.
//!
//! Spec: Web Cryptography API Level 2 §§20.4.4–5 (`RSASSA-PKCS1-v1_5`),
//! §§22.4.4–5 (`RSA-OAEP`), Appendix A (JWK algorithm mappings),
//! RFC 7517 §§4.1–4.4, and RFC 7518 §§4.1, 6.3.

use ae_storage::crypto::{
    RsaPrivateComponents, RsaPrivateKey, RsaPublicComponents, RsaPublicKey, SecureHashAlgorithm,
};

use super::{
    Fail, Interp, JsonWebKey, Val, decode, host, reject_named, set_bytes, set_operations, set_str,
    validate_access,
};
use crate::exec::subtle_agree::import_failure;
use crate::exec::subtle_crypto::{RsaScheme, decode_hex, kdf_failure};

pub(in crate::exec) struct ImportedRsaJwk {
    pub(in crate::exec) bytes: Vec<u8>,
    pub(in crate::exec) private: bool,
    pub(in crate::exec) modulus_bits: u32,
    pub(in crate::exec) public_exponent: Vec<u8>,
}

impl RsaScheme {
    const fn jwk_alg(self, hash: SecureHashAlgorithm) -> &'static str {
        match (self, hash) {
            (Self::RsassaPkcs1v1_5, SecureHashAlgorithm::Sha256) => "RS256",
            (Self::RsassaPkcs1v1_5, SecureHashAlgorithm::Sha384) => "RS384",
            (Self::RsassaPkcs1v1_5, SecureHashAlgorithm::Sha512) => "RS512",
            (Self::RsaPss, SecureHashAlgorithm::Sha256) => "PS256",
            (Self::RsaPss, SecureHashAlgorithm::Sha384) => "PS384",
            (Self::RsaPss, SecureHashAlgorithm::Sha512) => "PS512",
            (Self::RsaOaep, SecureHashAlgorithm::Sha256) => "RSA-OAEP-256",
            (Self::RsaOaep, SecureHashAlgorithm::Sha384) => "RSA-OAEP-384",
            (Self::RsaOaep, SecureHashAlgorithm::Sha512) => "RSA-OAEP-512",
        }
    }

    const fn jwk_purpose(self) -> &'static str {
        match self {
            Self::RsassaPkcs1v1_5 | Self::RsaPss => "sig",
            Self::RsaOaep => "enc",
        }
    }
}

fn rsa_uint<'gc>(vm: &mut Interp<'gc>, encoded: Option<&str>) -> Result<Vec<u8>, Fail<'gc>> {
    let Some(text) = encoded.filter(|text| !text.is_empty()) else {
        return reject_named(vm, "DataError", "Missing JWK RSA integer parameter");
    };
    let bytes = decode(vm, text)?;
    if bytes.is_empty() || bytes[0] == 0 {
        return reject_named(
            vm,
            "DataError",
            "JWK RSA integer must use minimal big-endian Base64urlUInt encoding",
        );
    }
    Ok(bytes)
}

/// Spec: Web Cryptography API Level 2 §§20.4.4, 22.4.4. Presence of `d`
/// selects private vs. public key import before usage validation.
pub(in crate::exec) fn import_rsa<'gc>(
    vm: &mut Interp<'gc>,
    jwk: &JsonWebKey,
    scheme: RsaScheme,
    hash: SecureHashAlgorithm,
    extractable: bool,
    usage_bits: u32,
) -> Result<ImportedRsaJwk, Fail<'gc>> {
    if jwk.kty.as_deref() != Some("RSA") {
        return reject_named(vm, "DataError", "Expected an RSA JWK");
    }
    if jwk.oth_present {
        return reject_named(vm, "DataError", "Multi-prime RSA JWK oth is not supported");
    }
    let expected_alg = scheme.jwk_alg(hash);
    if jwk
        .alg
        .as_deref()
        .is_some_and(|actual| actual != expected_alg)
    {
        return reject_named(vm, "DataError", "JWK RSA algorithm mismatch");
    }
    validate_access(vm, jwk, scheme.jwk_purpose(), extractable, usage_bits)?;

    let n = rsa_uint(vm, jwk.n.as_deref())?;
    let e = rsa_uint(vm, jwk.e.as_deref())?;
    if let Some(d_text) = jwk.d.as_deref() {
        let components = RsaPrivateComponents {
            n,
            e,
            d: rsa_uint(vm, Some(d_text))?,
            p: rsa_uint(vm, jwk.p.as_deref())?,
            q: rsa_uint(vm, jwk.q.as_deref())?,
            dp: rsa_uint(vm, jwk.dp.as_deref())?,
            dq: rsa_uint(vm, jwk.dq.as_deref())?,
            qi: rsa_uint(vm, jwk.qi.as_deref())?,
        };
        let key = RsaPrivateKey::from_jwk_components(&components)
            .map_err(|error| import_failure(vm, error))?;
        let public = key.public_key().map_err(|error| kdf_failure(vm, error))?;
        let modulus_bits = public
            .modulus_bits()
            .map_err(|error| kdf_failure(vm, error))?;
        Ok(ImportedRsaJwk {
            bytes: key.to_pkcs8().to_vec(),
            private: true,
            modulus_bits,
            public_exponent: public.public_exponent().to_vec(),
        })
    } else {
        if jwk.p.is_some()
            || jwk.q.is_some()
            || jwk.dp.is_some()
            || jwk.dq.is_some()
            || jwk.qi.is_some()
        {
            return reject_named(
                vm,
                "DataError",
                "Public RSA JWK must not contain private CRT parameters",
            );
        }
        let public = RsaPublicKey::from_jwk_components(&RsaPublicComponents { n, e })
            .map_err(|error| import_failure(vm, error))?;
        let modulus_bits = public
            .modulus_bits()
            .map_err(|error| kdf_failure(vm, error))?;
        Ok(ImportedRsaJwk {
            bytes: public.to_spki().to_vec(),
            private: false,
            modulus_bits,
            public_exponent: public.public_exponent().to_vec(),
        })
    }
}

/// Spec: Web Cryptography API Level 2 §§20.4.5, 22.4.5. Exports public or
/// private RSA JWK parameters from internal key slots after extractability
/// has been verified.
pub(in crate::exec) fn export_rsa<'gc>(
    vm: &mut Interp<'gc>,
    scheme: RsaScheme,
    hash: SecureHashAlgorithm,
    private: bool,
    usages: u32,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bytes = decode_hex(text).map_err(host)?;
    let jwk = vm.new_object()?;
    set_str(vm, jwk, "alg", scheme.jwk_alg(hash))?;
    if private {
        let key = RsaPrivateKey::from_pkcs8(&bytes).map_err(|error| kdf_failure(vm, error))?;
        let comp = key.jwk_components();
        set_bytes(vm, jwk, "d", &comp.d)?;
        set_bytes(vm, jwk, "dp", &comp.dp)?;
        set_bytes(vm, jwk, "dq", &comp.dq)?;
        set_bytes(vm, jwk, "e", &comp.e)?;
        vm.create_data_str(jwk, "ext", Val::bool(true))?;
        set_operations(vm, jwk, usages)?;
        set_str(vm, jwk, "kty", "RSA")?;
        set_bytes(vm, jwk, "n", &comp.n)?;
        set_bytes(vm, jwk, "p", &comp.p)?;
        set_bytes(vm, jwk, "q", &comp.q)?;
        set_bytes(vm, jwk, "qi", &comp.qi)?;
    } else {
        let key = RsaPublicKey::from_spki(&bytes).map_err(|error| kdf_failure(vm, error))?;
        let comp = key.jwk_components();
        set_bytes(vm, jwk, "e", &comp.e)?;
        vm.create_data_str(jwk, "ext", Val::bool(true))?;
        set_operations(vm, jwk, usages)?;
        set_str(vm, jwk, "kty", "RSA")?;
        set_bytes(vm, jwk, "n", &comp.n)?;
    }
    Ok(jwk)
}
