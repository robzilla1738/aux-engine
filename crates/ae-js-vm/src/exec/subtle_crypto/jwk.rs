//! JSON Web Keys. Spec: RFC 7517 §§4.1–4.4, RFC 7518 §§6.2, 6.4, RFC 8037 §2.

mod curve;
mod rsa;
pub(super) use curve::{export_curve, import_curve};
pub(super) use rsa::{export_rsa, import_rsa};

use std::collections::BTreeSet;

use super::{
    Fail, Interp, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_SHARED_ARRAY_BUFFER, KIND_TYPED_ARRAY,
    SecretKeyBytes, SecureHashAlgorithm, Val, aes_algorithm, hmac_hash, host, reject_named,
    string_sequence, usage_names,
};

#[derive(Clone, Copy)]
pub(super) enum Algorithm {
    Aes(&'static str),
    Hmac(SecureHashAlgorithm),
}

impl Algorithm {
    /// Spec: Web Cryptography Level 2, Appendix A. The AES label includes
    /// the decoded key width, while HMAC labels identify the hash.
    fn label(self, bytes: &[u8]) -> String {
        match self {
            Self::Aes(name) => format!("A{}{}", bytes.len() * 8, name.trim_start_matches("AES-")),
            Self::Hmac(SecureHashAlgorithm::Sha256) => "HS256".into(),
            Self::Hmac(SecureHashAlgorithm::Sha384) => "HS384".into(),
            Self::Hmac(SecureHashAlgorithm::Sha512) => "HS512".into(),
        }
    }
}

/// Spec: RFC 7515 §2 and RFC 4648 §§3.5, 5. Re-encoding checks canonical
/// trailing bits and rejects whitespace and padding allowed by Uint8Array.
fn decode<'gc>(vm: &mut Interp<'gc>, text: &str) -> Result<Vec<u8>, Fail<'gc>> {
    let (bytes, _, error) = vm.base64_decode(text, true, "loose", usize::MAX);
    if error || vm.base64_encode(&bytes, true).trim_end_matches('=') != text {
        return reject_named(vm, "DataError", "Invalid base64url key material");
    }
    Ok(bytes)
}

fn member<'gc>(
    vm: &mut Interp<'gc>,
    jwk: Val<'gc>,
    name: &str,
) -> Result<Option<String>, Fail<'gc>> {
    let value = vm.get_str(jwk, name)?;
    if vm.is_undefined(value) {
        Ok(None)
    } else {
        vm.to_string(value).map(Some)
    }
}

#[derive(Default)]
pub(in crate::exec) struct JsonWebKey {
    pub(super) alg: Option<String>,
    crv: Option<String>,
    pub(super) d: Option<String>,
    pub(super) dp: Option<String>,
    pub(super) dq: Option<String>,
    pub(super) e: Option<String>,
    pub(super) n: Option<String>,
    pub(super) oth_present: bool,
    pub(super) p: Option<String>,
    pub(super) q: Option<String>,
    pub(super) qi: Option<String>,
    x: Option<String>,
    y: Option<String>,
    ext: Option<bool>,
    key: Option<String>,
    operations: Option<Vec<String>>,
    pub(super) kty: Option<String>,
    purpose: Option<String>,
}

/// Spec: Web Cryptography Level 2 §15 and Web IDL §3.2.17. Read and
/// convert dictionary members in lexicographic order, before normalizing
/// the algorithm. Even unused members can have getters that throw.
pub(super) fn snapshot<'gc>(vm: &mut Interp<'gc>, jwk: Val<'gc>) -> Result<JsonWebKey, Fail<'gc>> {
    if vm.is_nullish(jwk) {
        return Ok(JsonWebKey::default());
    }
    let kind = jwk.cell().map(|cell| vm.kind(cell)).transpose()?;
    if !vm.is_object(jwk)?
        || matches!(
            kind,
            Some(KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER | KIND_TYPED_ARRAY | KIND_DATA_VIEW)
        )
    {
        return Err(vm.type_error("JWK import requires a JsonWebKey dictionary"));
    }
    let alg = member(vm, jwk, "alg")?;
    let crv = member(vm, jwk, "crv")?;
    let d = member(vm, jwk, "d")?;
    let dp = member(vm, jwk, "dp")?;
    let dq = member(vm, jwk, "dq")?;
    let e = member(vm, jwk, "e")?;
    let ext = vm.get_str(jwk, "ext")?;
    let ext = if vm.is_undefined(ext) {
        None
    } else {
        Some(vm.to_boolean(ext)?)
    };
    let key = member(vm, jwk, "k")?;
    let ops = vm.get_str(jwk, "key_ops")?;
    let operations = if vm.is_undefined(ops) {
        None
    } else {
        Some(string_sequence(vm, ops, |_| true)?)
    };
    let kty = member(vm, jwk, "kty")?;
    let n = member(vm, jwk, "n")?;
    let oth = vm.get_str(jwk, "oth")?;
    let oth_present = !vm.is_undefined(oth);
    if oth_present {
        if !vm.is_object(oth)? {
            return Err(vm.type_error("JWK oth must be a sequence"));
        }
        let iterator = vm.get_iterator(oth)?;
        let next = vm.iter_next_method(iterator)?;
        while let Some(prime) = vm.iter_step_with(iterator, next)? {
            if vm.is_nullish(prime) {
                continue;
            }
            if !vm.is_object(prime)? {
                return Err(vm.type_error("JWK oth requires RsaOtherPrimesInfo dictionaries"));
            }
            for field in ["d", "r", "t"] {
                member(vm, prime, field)?;
            }
        }
    }
    let p = member(vm, jwk, "p")?;
    let q = member(vm, jwk, "q")?;
    let qi = member(vm, jwk, "qi")?;
    let purpose = member(vm, jwk, "use")?;
    let x = member(vm, jwk, "x")?;
    let y = member(vm, jwk, "y")?;
    Ok(JsonWebKey {
        alg,
        crv,
        d,
        dp,
        dq,
        e,
        n,
        oth_present,
        p,
        q,
        qi,
        x,
        y,
        ext,
        key,
        operations,
        kty,
        purpose,
    })
}

/// Spec: Web Cryptography Level 2 §§27.7.4, 28.4.4, 29.4.4, 30.3.4,
/// 31.6.4. Raw and JWK imports share the final key length checks.
pub(super) fn import<'gc>(
    vm: &mut Interp<'gc>,
    jwk: &JsonWebKey,
    algorithm: Algorithm,
    extractable: bool,
    usages: u32,
) -> Result<Vec<u8>, Fail<'gc>> {
    if jwk.kty.as_deref() != Some("oct") {
        return reject_named(vm, "DataError", "Expected an octet sequence JWK");
    }
    let Some(encoded) = &jwk.key else {
        return reject_named(vm, "DataError", "Missing JWK key material");
    };
    let bytes = decode(vm, encoded)?;
    if jwk
        .alg
        .as_deref()
        .is_some_and(|value| value != algorithm.label(&bytes))
    {
        return reject_named(vm, "DataError", "JWK algorithm mismatch");
    }
    let expected = match algorithm {
        Algorithm::Aes(_) => "enc",
        Algorithm::Hmac(_) => "sig",
    };
    validate_access(vm, jwk, expected, extractable, usages)?;
    Ok(bytes)
}

/// Spec: RFC 7517 §§4.2–4.3 and Web Cryptography Level 2 §14.3.9.
fn validate_access<'gc>(
    vm: &mut Interp<'gc>,
    jwk: &JsonWebKey,
    expected: &str,
    extractable: bool,
    usages: u32,
) -> Result<(), Fail<'gc>> {
    if usages != 0
        && jwk
            .purpose
            .as_deref()
            .is_some_and(|value| value != expected)
    {
        return reject_named(vm, "DataError", "JWK use mismatch");
    }
    if let Some(operations) = &jwk.operations {
        let allowed: BTreeSet<_> = operations.iter().map(String::as_str).collect();
        if allowed.len() != operations.len()
            || usage_names(usages)
                .iter()
                .any(|name| !allowed.contains(name))
        {
            return reject_named(vm, "DataError", "Invalid or insufficient JWK key_ops");
        }
    }
    if extractable && jwk.ext == Some(false) {
        return reject_named(vm, "DataError", "JWK does not permit extraction");
    }
    Ok(())
}

/// Spec: Web Cryptography Level 2 §§27.7.5, 28.4.5, 29.4.5, 30.3.5,
/// 31.6.5. Build a fresh dictionary from the authorized internal key slots.
pub(super) fn export<'gc>(
    vm: &mut Interp<'gc>,
    key: &SecretKeyBytes,
) -> Result<Val<'gc>, Fail<'gc>> {
    let algorithm = if let Some(name) = aes_algorithm(&key.name) {
        Algorithm::Aes(name)
    } else if key.name == "HMAC" {
        Algorithm::Hmac(hmac_hash(key.func_id).map_err(host)?)
    } else {
        return reject_named(vm, "NotSupportedError", "JWK export requires AES or HMAC");
    };
    let jwk = vm.new_object()?;
    set_str(vm, jwk, "alg", &algorithm.label(&key.bytes))?;
    vm.create_data_str(jwk, "ext", Val::bool(true))?;
    set_bytes(vm, jwk, "k", &key.bytes)?;
    set_operations(vm, jwk, key.usages)?;
    set_str(vm, jwk, "kty", "oct")?;
    Ok(jwk)
}

fn set_str<'gc>(
    vm: &mut Interp<'gc>,
    jwk: Val<'gc>,
    name: &str,
    text: &str,
) -> Result<(), Fail<'gc>> {
    let value = vm.new_string(text)?;
    vm.create_data_str(jwk, name, value)
}

fn set_bytes<'gc>(
    vm: &mut Interp<'gc>,
    jwk: Val<'gc>,
    name: &str,
    bytes: &[u8],
) -> Result<(), Fail<'gc>> {
    let encoded = vm.base64_encode(bytes, true);
    set_str(vm, jwk, name, encoded.trim_end_matches('='))
}

fn set_operations<'gc>(vm: &mut Interp<'gc>, jwk: Val<'gc>, usages: u32) -> Result<(), Fail<'gc>> {
    let ops = vm.new_array()?;
    for name in usage_names(usages) {
        let value = vm.new_string(name)?;
        vm.array_push_val(ops, value)?;
    }
    vm.create_data_str(jwk, "key_ops", ops)
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError};

    #[test]
    fn aes_jwk_round_trips_every_mode_and_width() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for mode in ["GCM", "CBC", "CTR", "KW"] {
            let operation = if mode == "KW" { "wrapKey" } else { "encrypt" };
            for (bits, encoded) in [
                (128, "AAECAwQFBgcICQoLDA0ODw"),
                (192, "AAECAwQFBgcICQoLDA0ODxAREhMUFRYX"),
                (256, "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"),
            ] {
                let source = format!(
                    r"
                    var result = 'pending';
                    var jwk = {{ kty: 'oct', k: '{encoded}', alg: 'A{bits}{mode}',
                                 ext: true, use: 'enc', key_ops: ['{operation}'] }};
                    crypto.subtle.importKey('jwk', jwk, 'aes-{mode}', true, ['{operation}'])
                      .then(function(key) {{
                        key.algorithm.name = 'HMAC';
                        key.algorithm.length = 17;
                        key.usages[0] = 'sign';
                        return crypto.subtle.exportKey('jwk', key);
                      }}).then(function(out) {{
                        result = [out.kty, out.alg, out.k, out.key_ops.join(','), out.ext].join(':');
                      }}, function(error) {{ result = error.name; }});
                "
                );
                realm.eval(&source)?;
                assert_eq!(
                    realm.eval("result")?.value,
                    format!("oct:A{bits}{mode}:{encoded}:{operation}:true")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn hmac_jwk_signs_rfc4231_case_2_and_normalizes_usages() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        realm.eval(r"
            var signed, exported;
            var jwk = {kty:'oct', k:'SmVmZQ', alg:'HS256', use:'sig', key_ops:['verify','sign']};
            crypto.subtle.importKey('jwk', jwk, {name:'HMAC',hash:'SHA-256'}, true, ['verify','sign','sign'])
              .then(function(key) {
                crypto.subtle.exportKey('jwk', key).then(function(out) {
                  exported = [out.alg,out.k,out.key_ops.join(','),out.ext].join(':');
                });
                return crypto.subtle.sign('HMAC',key,new TextEncoder().encode('what do ya want for nothing?'));
              }).then(function(sig) { signed = new Uint8Array(sig).toHex(); },
                      function(error) { signed = error.name; });
        ")?;
        assert_eq!(
            realm.eval("exported")?.value,
            "HS256:SmVmZQ:sign,verify:true"
        );
        assert_eq!(
            realm.eval("signed")?.value,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        for hash in [384, 512] {
            realm.eval(&format!(r"
                var result = 'pending';
                crypto.subtle.importKey('jwk', {{kty:'oct', k:'-_8'}},
                  {{name:'HMAC', hash:'SHA-{hash}', length:13}}, true, ['verify'])
                  .then(function(key) {{ return crypto.subtle.exportKey('jwk', key); }})
                  .then(function(out) {{ result = [out.alg, out.k, out.key_ops.join(',')].join(':'); }});
            "))?;
            assert_eq!(realm.eval("result")?.value, format!("HS{hash}:-_g:verify"));
        }
        Ok(())
    }

    #[test]
    fn generated_and_derived_hmac_default_to_hash_block_size() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for (hash, bits) in [(256, 512), (384, 1024), (512, 1024)] {
            realm.eval(&format!(
                r"
                var generated = 'pending', derived = 'pending';
                var algorithm = {{name:'HMAC', hash:'SHA-{hash}'}};
                crypto.subtle.generateKey(algorithm, true, ['sign', 'verify']).then(function(key) {{
                  return crypto.subtle.exportKey('jwk', key);
                }}).then(function(jwk) {{
                  return crypto.subtle.importKey('jwk', jwk, algorithm, false, ['verify']);
                }}).then(function(key) {{ generated = key.algorithm.length; }});
                crypto.subtle.importKey('raw', new Uint8Array([1]), 'HKDF', false, ['deriveKey'])
                  .then(function(base) {{
                    return crypto.subtle.deriveKey({{
                      name:'HKDF', hash:'SHA-256', salt:new Uint8Array(), info:new Uint8Array()
                    }}, base, algorithm, false, ['sign']);
                  }}).then(function(key) {{ derived = key.algorithm.length; }});
            "
            ))?;
            assert_eq!(
                realm.eval("[generated,derived].join(',')")?.value,
                format!("{bits},{bits}")
            );
        }
        realm.eval(r"
            var partial, empty;
            crypto.subtle.generateKey({name:'HMAC', hash:'SHA-256', length:13}, true, ['verify'])
              .then(function(key) { return crypto.subtle.exportKey('raw', key); })
              .then(function(bytes) { partial = bytes.byteLength === 2 && (new Uint8Array(bytes)[1] & 7) === 0; });
            crypto.subtle.generateKey({name:'HMAC', hash:'SHA-256', length:0}, false, ['sign'])
              .catch(function(error) { empty = error.name; });
        ")?;
        assert_eq!(
            realm.eval("[partial,empty].join(',')")?.value,
            "true,OperationError"
        );
        Ok(())
    }

    #[test]
    fn jwk_permissions_do_not_come_from_mutable_key_properties() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        realm.eval(r"
            var jwkResult, rawResult, wrapResult;
            function failure(error) { return error.name; }
            crypto.subtle.importKey('jwk', {kty:'oct', k:'AAECAwQFBgcICQoLDA0ODw', ext:false},
              'AES-GCM', false, ['encrypt']).then(function(key) {
                Object.defineProperty(key, 'extractable', {value:true});
                crypto.subtle.exportKey('jwk', key).catch(failure).then(function(v){ jwkResult = v; });
                crypto.subtle.exportKey('raw', key).catch(failure).then(function(v){ rawResult = v; });
                crypto.subtle.generateKey({name:'AES-KW',length:128}, false, ['wrapKey']).then(function(kek) {
                  return crypto.subtle.wrapKey('raw', key, kek, 'AES-KW');
                }).catch(failure).then(function(v){ wrapResult = v; });
              });
        ")?;
        assert_eq!(
            realm
                .eval("[jwkResult, rawResult, wrapResult].join(',')")?
                .value,
            "InvalidAccessError,InvalidAccessError,InvalidAccessError"
        );
        Ok(())
    }

    #[test]
    fn import_captures_key_data_before_algorithm_getters() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        realm.eval(
            r"
            var locked, raw, trace = '';
            var jwk = {kty:'oct', k:'AQ', ext:false, get crv() { trace += 'c'; }};
            var algorithm = {
              get name() { trace += 'a'; jwk.ext = true; return 'HMAC'; },
              hash:'SHA-256'
            };
            var ops = ['sign'];
            Object.defineProperty(ops, '0', {get(){ trace += 'u'; return 'sign' }});
            crypto.subtle.importKey('jwk', jwk, algorithm, true, ops)
              .then(function(){ locked = 'accepted'; }, function(e){ locked = e.name; });
            var bytes = new Uint8Array(16);
            var aes = {
              get name() { bytes[0] = 9; return 'AES-GCM'; },
              get length() { throw new Error('unused AES import parameter'); }
            };
            crypto.subtle.importKey('raw', bytes, aes, true, ['encrypt'])
              .then(function(key){ return crypto.subtle.exportKey('raw', key); })
              .then(function(out){ raw = new Uint8Array(out)[0]; }, function(e){ raw = e.name; });
        ",
        )?;
        assert_eq!(
            realm.eval("[locked,raw,trace].join(',')")?.value,
            "DataError,0,cua"
        );
        Ok(())
    }

    #[test]
    fn derived_hmac_validates_lengths_before_rounding() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for name in ["HKDF", "PBKDF2"] {
            realm.eval(&format!(r"
                var zero = 'pending', partial = 'pending';
                var params = {{ name:'{name}', hash:'SHA-256', salt:new Uint8Array([1]),
                                info:new Uint8Array(), iterations:1 }};
                crypto.subtle.importKey('raw', new Uint8Array([1]), params.name, false, ['deriveKey'])
                  .then(function(base) {{
                    function derive(bits) {{
                      return crypto.subtle.deriveKey(params, base,
                        {{name:'HMAC', hash:'SHA-256', length:bits}}, false, ['sign']);
                    }}
                    derive(0).catch(function(e) {{ zero = e.name; }});
                    derive(13).catch(function(e) {{ partial = e.name; }});
                  }});
            "))?;
            assert_eq!(
                realm.eval("[zero,partial].join(',')")?.value,
                "TypeError,OperationError",
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_inconsistent_or_noncanonical_jwks() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        realm.eval(
            r"
            var result;
            function check(jwk, algorithm, usages) {
              result = 'pending';
              crypto.subtle.importKey('jwk', jwk, algorithm, true, usages).then(
                function(){ result = 'accepted'; }, function(e){ result = e.name; });
            }
            var hmac = {name:'HMAC', hash:'SHA-256'};
        ",
        )?;
        for (input, expected) in [
            ("{kty:'oct'}", "DataError"),
            ("{k:'AQ'}", "DataError"),
            ("{kty:'RSA',k:'AQ'}", "DataError"),
            ("{kty:'oct',k:'AQ',use:'enc'}", "DataError"),
            ("{kty:'oct',k:'AQ',alg:'HS384'}", "DataError"),
            ("{kty:'oct',k:'AQ',ext:false}", "DataError"),
            ("{kty:'oct',k:'AQ',key_ops:['verify']}", "DataError"),
            ("{kty:'oct',k:'AQ',key_ops:['sign','sign']}", "DataError"),
            ("{kty:'oct',k:'AQ',key_ops:'sign'}", "TypeError"),
            ("new Uint8Array(16)", "TypeError"),
            ("{kty:'oct',k:''}", "DataError"),
            ("{kty:'oct',k:'A'}", "DataError"),
            ("{kty:'oct',k:'AQ=='}", "DataError"),
            ("{kty:'oct',k:'A Q'}", "DataError"),
            ("{kty:'oct',k:'AR'}", "DataError"),
            ("{kty:'oct',k:'+/8'}", "DataError"),
        ] {
            realm.eval(&format!("check({input}, hmac, ['sign'])"))?;
            assert_eq!(realm.eval("result")?.value, expected, "{input}");
        }
        for input in [
            "{kty:'oct',k:'AQ'}",
            "{kty:'oct',k:'AAECAwQFBgcICQoLDA0ODw',alg:'A256GCM'}",
            "{kty:'oct',k:'AAECAwQFBgcICQoLDA0ODw',alg:'A128CBC'}",
            "{kty:'oct',k:'AAECAwQFBgcICQoLDA0ODw',use:'sig'}",
        ] {
            realm.eval(&format!("check({input}, 'AES-GCM', ['encrypt'])"))?;
            assert_eq!(realm.eval("result")?.value, "DataError", "{input}");
        }
        Ok(())
    }
}
