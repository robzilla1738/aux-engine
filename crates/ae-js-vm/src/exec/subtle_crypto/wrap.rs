//! `SubtleCrypto.wrapKey` and `SubtleCrypto.unwrapKey`.
//!
//! Spec: Web Cryptography API Level 2 §§14.3.11 (`wrapKey`) and 14.3.12
//! (`unwrapKey`). Supports `raw`, `pkcs8`, `spki`, and `jwk` key formats across
//! `AES-KW`, `AES-GCM`, `AES-CBC`, `AES-CTR`, and `RSA-OAEP`.
//!
//! JWK wrapping and unwrapping use the VM's intrinsic JSON serializer and
//! parser (`Interp::json_stringify_full` and `native::parse_json_value`) so
//! user modifications to `globalThis.JSON` never intercept key material.

use ae_storage::crypto::{
    AesCtrParameters, AesGcmParameters, aes_cbc_decrypt, aes_cbc_encrypt, aes_ctr_decrypt,
    aes_ctr_encrypt, aes_gcm_decrypt, aes_gcm_encrypt, aes_kw_unwrap, aes_kw_wrap,
};

use super::{
    Fail, ImportData, Interp, KeyFormat, USE_UNWRAP, USE_WRAP, Val, aes_cbc_iv, aes_ctr_parameters,
    aes_failure, aes_gcm_parameters, algorithm_name, array_buffer_bytes, buffer_source,
    export_key_for_format, host, import_key_from_data, jwk, key_format, key_usages, load_aes_key,
    load_branded_key_id, new_array_buffer, reject_named, rsa,
};

/// Spec: Web Cryptography API Level 2 §14.3.11.
pub(super) fn wrap_key_inner<'gc>(
    vm: &mut Interp<'gc>,
    format: Val<'gc>,
    key: Val<'gc>,
    wrapping_key: Val<'gc>,
    wrap_algorithm: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let format = key_format(vm, format)?;
    let _ = load_branded_key_id(vm, wrapping_key)?;
    let alg_name = algorithm_name(vm, wrap_algorithm)?;
    let exported = export_bytes_for_wrap(vm, format, key)?;
    let wrapped = wrap_encrypt(vm, &alg_name, wrap_algorithm, wrapping_key, &exported)?;
    Ok(Val::from_cell(new_array_buffer(vm, wrapped)?))
}

/// Spec: Web Cryptography API Level 2 §14.3.12.
#[allow(clippy::too_many_arguments)]
pub(super) fn unwrap_key_inner<'gc>(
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
    let Some(wrapped) = buffer_source(vm, wrapped_key, "unwrap")? else {
        return Err(vm.type_error("Wrapped key must be a BufferSource"));
    };
    let unwrap_name = algorithm_name(vm, unwrap_algorithm)?;
    let extractable = vm.to_boolean(extractable)?;
    let usages = key_usages(vm, usages)?;
    let bytes = unwrap_decrypt(vm, &unwrap_name, unwrap_algorithm, unwrapping_key, &wrapped)?;
    let import_data = match format {
        KeyFormat::Jwk => {
            let without_bom = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            let text = String::from_utf8_lossy(without_bom);
            let parsed = crate::native::parse_json_value(vm, &text)?;
            let snapshot = jwk::snapshot(vm, parsed)?;
            ImportData::Jwk(Box::new(snapshot))
        }
        KeyFormat::Raw | KeyFormat::Pkcs8 | KeyFormat::Spki => ImportData::Bytes(format, bytes),
    };
    import_key_from_data(vm, import_data, unwrapped_algorithm, extractable, &usages)
}

fn export_bytes_for_wrap<'gc>(
    vm: &mut Interp<'gc>,
    format: KeyFormat,
    key: Val<'gc>,
) -> Result<Vec<u8>, Fail<'gc>> {
    let exported = export_key_for_format(vm, format, key)?;
    if format == KeyFormat::Jwk {
        let json = vm
            .json_stringify_full(exported, "", Val::undef())?
            .ok_or_else(|| host("JWK export produced an unserializable value"))?;
        Ok(json.into_bytes())
    } else {
        let Some(cell) = exported.cell() else {
            return Err(host("Binary key export returned a non-buffer value"));
        };
        array_buffer_bytes(vm, cell)
    }
}

fn wrap_encrypt<'gc>(
    vm: &mut Interp<'gc>,
    name: &str,
    algorithm: Val<'gc>,
    wrapping_key: Val<'gc>,
    plaintext: &[u8],
) -> Result<Vec<u8>, Fail<'gc>> {
    if name.eq_ignore_ascii_case("AES-KW") {
        let kek = load_wrap_aes(vm, wrapping_key, "AES-KW", true)?;
        return aes_kw_wrap(&kek, plaintext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-GCM") {
        let kek = load_wrap_aes(vm, wrapping_key, "AES-GCM", true)?;
        let params = aes_gcm_parameters(vm, algorithm)?;
        let gcm = AesGcmParameters::new(&params.iv, &params.additional_data, params.tag_length);
        return aes_gcm_encrypt(&kek, gcm, plaintext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-CBC") {
        let kek = load_wrap_aes(vm, wrapping_key, "AES-CBC", true)?;
        let iv = aes_cbc_iv(vm, algorithm)?;
        return aes_cbc_encrypt(&kek, &iv, plaintext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-CTR") {
        let kek = load_wrap_aes(vm, wrapping_key, "AES-CTR", true)?;
        let (counter, length_bits) = aes_ctr_parameters(vm, algorithm)?;
        let ctr = AesCtrParameters::new(&counter, length_bits);
        return aes_ctr_encrypt(&kek, ctr, plaintext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("RSA-OAEP") {
        return rsa::oaep_encrypt_bytes(
            vm,
            algorithm,
            wrapping_key,
            plaintext,
            USE_WRAP,
            "wrapKey",
        );
    }
    reject_named(
        vm,
        "NotSupportedError",
        "Unrecognized key wrapping algorithm",
    )
}

fn unwrap_decrypt<'gc>(
    vm: &mut Interp<'gc>,
    name: &str,
    algorithm: Val<'gc>,
    unwrapping_key: Val<'gc>,
    ciphertext: &[u8],
) -> Result<Vec<u8>, Fail<'gc>> {
    if name.eq_ignore_ascii_case("AES-KW") {
        let kek = load_wrap_aes(vm, unwrapping_key, "AES-KW", false)?;
        return aes_kw_unwrap(&kek, ciphertext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-GCM") {
        let kek = load_wrap_aes(vm, unwrapping_key, "AES-GCM", false)?;
        let params = aes_gcm_parameters(vm, algorithm)?;
        let gcm = AesGcmParameters::new(&params.iv, &params.additional_data, params.tag_length);
        return aes_gcm_decrypt(&kek, gcm, ciphertext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-CBC") {
        let kek = load_wrap_aes(vm, unwrapping_key, "AES-CBC", false)?;
        let iv = aes_cbc_iv(vm, algorithm)?;
        return aes_cbc_decrypt(&kek, &iv, ciphertext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("AES-CTR") {
        let kek = load_wrap_aes(vm, unwrapping_key, "AES-CTR", false)?;
        let (counter, length_bits) = aes_ctr_parameters(vm, algorithm)?;
        let ctr = AesCtrParameters::new(&counter, length_bits);
        return aes_ctr_decrypt(&kek, ctr, ciphertext).map_err(|error| aes_failure(vm, error));
    }
    if name.eq_ignore_ascii_case("RSA-OAEP") {
        return rsa::oaep_decrypt_bytes(
            vm,
            algorithm,
            unwrapping_key,
            ciphertext,
            USE_UNWRAP,
            "unwrapKey",
        );
    }
    reject_named(
        vm,
        "NotSupportedError",
        "Unrecognized key unwrapping algorithm",
    )
}

fn load_wrap_aes<'gc>(
    vm: &mut Interp<'gc>,
    key: Val<'gc>,
    expected: &str,
    wrapping: bool,
) -> Result<Vec<u8>, Fail<'gc>> {
    let loaded = load_aes_key(vm, key, expected)?;
    if wrapping && !loaded.wrap {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include wrapKey",
        );
    }
    if !wrapping && !loaded.unwrap {
        return reject_named(
            vm,
            "InvalidAccessError",
            "CryptoKey usages do not include unwrapKey",
        );
    }
    Ok(loaded.bytes)
}
