use ae_storage::crypto::{RsaPrivateKey, SecureHashAlgorithm};

use crate::{Realm, VmError};

fn eval_str(realm: &mut Realm, code: &str) -> Result<String, VmError> {
    Ok(realm.eval(code)?.value)
}

fn wycheproof_pkcs8() -> Result<Vec<u8>, VmError> {
    let hex = include_str!("../../testdata/wycheproof_rsa_oaep_sha256_pkcs8.hex").trim();
    crate::exec::subtle_crypto::decode_hex(hex).map_err(|err| VmError::Host(err.to_owned()))
}

fn js_uint8(bytes: &[u8]) -> String {
    let csv = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!("new Uint8Array([{csv}])")
}

#[test]
fn rsassa_pkcs1_v1_5_matches_deterministic_vectors_and_jwk_across_all_hashes() -> Result<(), VmError>
{
    let pkcs8 = wycheproof_pkcs8()?;
    let storage_key =
        RsaPrivateKey::from_pkcs8(&pkcs8).map_err(|err| VmError::Host(err.to_string()))?;
    let spki = storage_key
        .public_key()
        .map_err(|err| VmError::Host(err.to_string()))?
        .to_spki()
        .to_vec();

    let mut realm = Realm::new()?;
    for (hash_name, alg_label, hash) in [
        ("SHA-256", "RS256", SecureHashAlgorithm::Sha256),
        ("SHA-384", "RS384", SecureHashAlgorithm::Sha384),
        ("SHA-512", "RS512", SecureHashAlgorithm::Sha512),
    ] {
        let message = b"WebCrypto RSASSA-PKCS1-v1_5 deterministic check";
        let expected_sig = storage_key
            .sign_pkcs1_v1_5(hash, message)
            .map_err(|err| VmError::Host(err.to_string()))?;
        let expected_hex = crate::exec::subtle_crypto::encode_hex(&expected_sig);

        let script = format!(
            r"
            var status = 'pending';
            var sigHex = '';
            var privAlg = {{ name: 'RSASSA-PKCS1-v1_5', hash: '{hash_name}' }};
            var msg = {msg};
            crypto.subtle.importKey('pkcs8', {pkcs8}, privAlg, true, ['sign'])
              .then(function(privKey) {{
                // Mutate visible properties to prove internal slots govern sign & JWK export.
                privKey.algorithm.hash.name = 'SHA-1';
                privKey.usages[0] = 'verify';
                return Promise.all([
                  crypto.subtle.sign('RSASSA-PKCS1-v1_5', privKey, msg),
                  crypto.subtle.exportKey('jwk', privKey),
                  crypto.subtle.importKey('spki', {spki}, privAlg, true, [])
                ]);
              }})
              .then(function(parts) {{
                var sig = new Uint8Array(parts[0]);
                sigHex = sig.toHex();
                var privJwk = parts[1];
                var emptyPub = parts[2];
                if (emptyPub.type !== 'public' || emptyPub.usages.length !== 0) {{
                  throw new Error('empty public usages rejected');
                }}
                if (privJwk.kty !== 'RSA' || privJwk.alg !== '{alg_label}' || !privJwk.d || !privJwk.qi) {{
                  throw new Error('bad private jwk: ' + JSON.stringify(privJwk));
                }}
                var pubJwk = {{ kty: 'RSA', n: privJwk.n, e: privJwk.e, alg: '{alg_label}', use: 'sig', key_ops: ['verify'] }};
                return Promise.all([
                  Promise.resolve(sig),
                  crypto.subtle.importKey('jwk', pubJwk, privAlg, true, ['verify']),
                  crypto.subtle.importKey('jwk', privJwk, privAlg, false, ['sign'])
                ]);
              }})
              .then(function(imported) {{
                var sig = imported[0];
                var pubFromJwk = imported[1];
                var privFromJwk = imported[2];
                var forged = new Uint8Array(sig);
                forged[forged.length - 1] ^= 1;
                return Promise.all([
                  crypto.subtle.verify('RSASSA-PKCS1-v1_5', pubFromJwk, sig, msg),
                  crypto.subtle.verify('RSASSA-PKCS1-v1_5', pubFromJwk, forged, msg),
                  crypto.subtle.sign('RSASSA-PKCS1-v1_5', privFromJwk, msg),
                  crypto.subtle.exportKey('jwk', pubFromJwk)
                ]);
              }})
              .then(function(checks) {{
                var pubOut = checks[3];
                status = [
                  checks[0],
                  checks[1],
                  new Uint8Array(checks[2]).toHex() === sigHex,
                  pubOut.alg,
                  pubOut.d === undefined
                ].join(':');
              }}, function(err) {{
                status = 'ERR:' + err.name + ':' + err.message;
              }});
            ",
            pkcs8 = js_uint8(&pkcs8),
            spki = js_uint8(&spki),
            msg = js_uint8(message),
        );
        realm.eval(&script)?;
        assert_eq!(eval_str(&mut realm, "sigHex")?, expected_hex);
        assert_eq!(
            eval_str(&mut realm, "status")?,
            format!("true:false:true:{alg_label}:true")
        );
    }
    Ok(())
}

#[test]
fn rsa_generate_key_and_jwk_validation_enforce_webcrypto_rules() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    realm.eval(
        r"
        var genResult = 'pending';
        var errors = [];
        crypto.subtle.generateKey(
          {
            name: 'RSASSA-PKCS1-v1_5',
            modulusLength: 2048,
            publicExponent: new Uint8Array([1, 0, 1]),
            hash: 'SHA-256'
          },
          true,
          ['sign', 'verify']
        ).then(function(pair) {
          var payload = new TextEncoder().encode('generated rsa pair');
          return Promise.all([
            Promise.resolve(pair),
            crypto.subtle.sign('RSASSA-PKCS1-v1_5', pair.privateKey, payload),
            crypto.subtle.exportKey('jwk', pair.privateKey),
            crypto.subtle.exportKey('spki', pair.publicKey),
            crypto.subtle.exportKey('pkcs8', pair.privateKey)
          ]);
        }).then(function(res) {
          var pair = res[0];
          var sig = res[1];
          var jwk = res[2];
          var spki = res[3];
          var pkcs8 = res[4];
          var payload = new TextEncoder().encode('generated rsa pair');
          return crypto.subtle.verify('RSASSA-PKCS1-v1_5', pair.publicKey, sig, payload)
            .then(function(ok) {
              genResult = [
                ok,
                pair.publicKey.extractable,
                pair.privateKey.extractable,
                pair.publicKey.algorithm.modulusLength,
                spki.byteLength > 256,
                pkcs8.byteLength > 1000
              ].join(':');
              // Check JWK validation rejections: oth, leading zero, partial CRT, wrong alg, wrong format
              var withOth = Object.assign({}, jwk, { oth: [{ r: 'AQAB', d: 'AQAB', t: 'AQAB' }] });
              var leadingZero = { kty: 'RSA', n: 'AA' + jwk.n.slice(2), e: jwk.e };
              var partialCrt = { kty: 'RSA', n: jwk.n, e: jwk.e, p: jwk.p };
              var badAlg = { kty: 'RSA', n: jwk.n, e: jwk.e, alg: 'RS512' };
              var alg = { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' };
              return Promise.all([
                crypto.subtle.importKey('jwk', withOth, alg, true, ['sign']).then(() => 'ok', e => e.name),
                crypto.subtle.importKey('jwk', leadingZero, alg, true, ['verify']).then(() => 'ok', e => e.name),
                crypto.subtle.importKey('jwk', partialCrt, alg, true, ['verify']).then(() => 'ok', e => e.name),
                crypto.subtle.importKey('jwk', badAlg, alg, true, ['verify']).then(() => 'ok', e => e.name),
                crypto.subtle.importKey('jwk', jwk, alg, true, []).then(() => 'ok', e => e.name),
                crypto.subtle.exportKey('raw', pair.publicKey).then(() => 'ok', e => e.name),
                crypto.subtle.exportKey('spki', pair.privateKey).then(() => 'ok', e => e.name),
                crypto.subtle.generateKey({ name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Int8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['sign']).then(() => 'ok', e => e.name),
                crypto.subtle.generateKey({ name: 'RSASSA-PKCS1-v1_5', modulusLength: 1024, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['sign']).then(() => 'ok', e => e.name),
                crypto.subtle.generateKey({ name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['verify']).then(() => 'ok', e => e.name),
                crypto.subtle.generateKey({ name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-1' }, true, ['sign']).then(() => 'ok', e => e.name)
              ]);
            });
        }).then(function(list) {
          errors = list.join(',');
        }, function(err) {
          genResult = 'ERR:' + err.name + ':' + err.message;
        });
        ",
    )?;
    assert_eq!(
        eval_str(&mut realm, "genResult")?,
        "true:true:true:2048:true:true"
    );
    assert_eq!(
        eval_str(&mut realm, "errors")?,
        "DataError,DataError,DataError,DataError,SyntaxError,NotSupportedError,InvalidAccessError,TypeError,OperationError,SyntaxError,NotSupportedError"
    );
    Ok(())
}

#[test]
fn wrap_and_unwrap_jwk_pkcs8_and_raw_across_rsa_oaep_and_aes_ignore_hijacked_json()
-> Result<(), VmError> {
    let pkcs8 = wycheproof_pkcs8()?;
    let storage_key =
        RsaPrivateKey::from_pkcs8(&pkcs8).map_err(|err| VmError::Host(err.to_string()))?;
    let spki = storage_key
        .public_key()
        .map_err(|err| VmError::Host(err.to_string()))?
        .to_spki()
        .to_vec();

    let mut realm = Realm::new()?;
    let script = format!(
        r"
        var outcome = 'pending';
        // Hijack globalThis.JSON to verify wrapKey('jwk') / unwrapKey('jwk') use intrinsic JSON.
        JSON.stringify = function() {{ throw new Error('hijacked stringify'); }};
        JSON.parse = function() {{ throw new Error('hijacked parse'); }};

        var oaep384 = {{ name: 'RSA-OAEP', hash: 'SHA-384' }};
        var hmacAlg = {{ name: 'HMAC', hash: 'SHA-256', length: 256 }};
        var oversizeHmacAlg = {{ name: 'HMAC', hash: 'SHA-256' }};
        var rsaSigAlg = {{ name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }};
        var iv = new Uint8Array([1,2,3,4,5,6,7,8,9,10,11,12]);
        var aad = new Uint8Array([99, 100]);
        var gcmParams = {{ name: 'AES-GCM', iv: iv, additionalData: aad }};
        var cbcParams = {{ name: 'AES-CBC', iv: new Uint8Array(16) }};
        var ctrParams = {{ name: 'AES-CTR', counter: new Uint8Array(16), length: 64 }};
        var msg = new TextEncoder().encode('wrapped key proof');

        Promise.all([
          crypto.subtle.importKey('spki', {spki}, oaep384, true, ['wrapKey']),
          crypto.subtle.importKey('pkcs8', {pkcs8}, oaep384, true, ['unwrapKey']),
          crypto.subtle.generateKey(hmacAlg, true, ['sign', 'verify']),
          crypto.subtle.importKey('pkcs8', {pkcs8}, rsaSigAlg, true, ['sign']),
          crypto.subtle.importKey('spki', {spki}, rsaSigAlg, true, ['verify']),
          crypto.subtle.generateKey({{ name: 'AES-GCM', length: 256 }}, false, ['wrapKey', 'unwrapKey']),
          crypto.subtle.generateKey({{ name: 'AES-CBC', length: 256 }}, false, ['wrapKey', 'unwrapKey']),
          crypto.subtle.generateKey({{ name: 'AES-CTR', length: 256 }}, false, ['wrapKey', 'unwrapKey']),
          crypto.subtle.generateKey(oversizeHmacAlg, true, ['sign', 'verify'])
        ]).then(function(keys) {{
          var oaepPub = keys[0];
          var oaepPriv = keys[1];
          var hmacKey = keys[2];
          var rsaPriv = keys[3];
          var rsaPub = keys[4];
          var gcmKek = keys[5];
          var cbcKek = keys[6];
          var ctrKek = keys[7];
          var oversizeHmac = keys[8];

          return Promise.all([
            // 1. RSA-OAEP-384 wrapping & unwrapping 256-bit HMAC key in 'jwk' format
            crypto.subtle.exportKey('jwk', oaepPriv),
            crypto.subtle.sign('HMAC', hmacKey, msg),
            crypto.subtle.wrapKey('jwk', hmacKey, oaepPub, {{ name: 'RSA-OAEP', label: aad }})
              .then(w => crypto.subtle.unwrapKey('jwk', w, oaepPriv, {{ name: 'RSA-OAEP', label: aad }}, hmacAlg, false, ['verify'])),
            // 2. AES-GCM wrapping & unwrapping 2048-bit RSASSA-PKCS1-v1_5 private key in 'jwk' format
            crypto.subtle.wrapKey('jwk', rsaPriv, gcmKek, gcmParams)
              .then(w => crypto.subtle.unwrapKey('jwk', w, gcmKek, gcmParams, rsaSigAlg, false, ['sign']))
              .then(unwrappedPriv => crypto.subtle.sign('RSASSA-PKCS1-v1_5', unwrappedPriv, msg))
              .then(sig => crypto.subtle.verify('RSASSA-PKCS1-v1_5', rsaPub, sig, msg)),
            // 3. AES-CBC wrapping & unwrapping RSASSA-PKCS1-v1_5 private key in 'pkcs8' format
            crypto.subtle.wrapKey('pkcs8', rsaPriv, cbcKek, cbcParams)
              .then(w => crypto.subtle.unwrapKey('pkcs8', w, cbcKek, cbcParams, rsaSigAlg, false, ['sign']))
              .then(unwrappedPriv => crypto.subtle.sign('RSASSA-PKCS1-v1_5', unwrappedPriv, msg))
              .then(sig => crypto.subtle.verify('RSASSA-PKCS1-v1_5', rsaPub, sig, msg)),
            // 4. AES-CTR wrapping & unwrapping RSASSA-PKCS1-v1_5 public key in 'spki' format
            crypto.subtle.wrapKey('spki', rsaPub, ctrKek, ctrParams)
              .then(w => crypto.subtle.unwrapKey('spki', w, ctrKek, ctrParams, rsaSigAlg, true, ['verify'])),
            // 5. Exact 159 > 158 byte OAEP-384 plaintext bound returns OperationError
            crypto.subtle.wrapKey('jwk', oversizeHmac, oaepPub, 'RSA-OAEP').then(() => 'ok', e => e.name)
          ]);
        }}).then(function(stage) {{
          var oaepJwk = stage[0];
          var hmacTag = stage[1];
          var unwrappedHmac = stage[2];
          var gcmRsaOk = stage[3];
          var cbcRsaOk = stage[4];
          var unwrappedPub = stage[5];
          var oversizeErr = stage[6];
          return crypto.subtle.verify('HMAC', unwrappedHmac, hmacTag, msg).then(function(hmacOk) {{
            outcome = [
              oaepJwk.alg,
              hmacOk,
              unwrappedHmac.extractable,
              gcmRsaOk,
              cbcRsaOk,
              unwrappedPub.type,
              oversizeErr
            ].join(':');
          }});
        }}, function(err) {{
          outcome = 'ERR:' + err.name + ':' + err.message;
        }});
        ",
        spki = js_uint8(&spki),
        pkcs8 = js_uint8(&pkcs8),
    );
    realm.eval(&script)?;
    assert_eq!(
        eval_str(&mut realm, "outcome")?,
        "RSA-OAEP-384:true:false:true:true:public:OperationError"
    );
    Ok(())
}

#[test]
fn rsa_pss_supports_all_hashes_salt_lengths_jwk_ps_labels_and_wrap_unwrap() -> Result<(), VmError> {
    let pkcs8 = wycheproof_pkcs8()?;
    let storage_key =
        RsaPrivateKey::from_pkcs8(&pkcs8).map_err(|err| VmError::Host(err.to_string()))?;
    let spki = storage_key
        .public_key()
        .map_err(|err| VmError::Host(err.to_string()))?
        .to_spki()
        .to_vec();

    let mut realm = Realm::new()?;
    for (hash_name, alg_label, max_salt, hash) in [
        ("SHA-256", "PS256", 222_u32, SecureHashAlgorithm::Sha256),
        ("SHA-384", "PS384", 206_u32, SecureHashAlgorithm::Sha384),
        ("SHA-512", "PS512", 190_u32, SecureHashAlgorithm::Sha512),
    ] {
        let message = b"WebCrypto RSA-PSS salt-length & JWK check";
        let expected_zero = storage_key
            .sign_pss(hash, 0, message)
            .map_err(|err| VmError::Host(err.to_string()))?;
        let expected_zero_hex = crate::exec::subtle_crypto::encode_hex(&expected_zero);
        let script = format!(
            r"
            var pssOut = 'pending';
            var zeroHex = '';
            var alg = {{ name: 'RSA-PSS', hash: '{hash_name}' }};
            var msg = {msg};
            var iv = new Uint8Array([9,8,7,6,5,4,3,2,1,0,11,12]);
            Promise.all([
              crypto.subtle.importKey('pkcs8', {pkcs8}, alg, true, ['sign']),
              crypto.subtle.importKey('spki', {spki}, alg, true, ['verify']),
              crypto.subtle.generateKey({{ name: 'AES-GCM', length: 256 }}, false, ['wrapKey', 'unwrapKey'])
            ]).then(function(keys) {{
              var priv = keys[0], pub = keys[1], kek = keys[2];
              return Promise.all([
                crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: 0 }}, priv, msg),
                crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: 32 }}, priv, msg),
                crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: {max_salt} }}, priv, msg),
                crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: {over} }}, priv, msg).then(() => 'ok', e => e.name),
                crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: -1 }}, priv, msg).then(() => 'ok', e => e.name),
                crypto.subtle.sign({{ name: 'RSA-PSS' }}, priv, msg).then(() => 'ok', e => e.name),
                crypto.subtle.exportKey('jwk', priv),
                crypto.subtle.wrapKey('jwk', priv, kek, {{ name: 'AES-GCM', iv: iv }})
                  .then(w => crypto.subtle.unwrapKey('jwk', w, kek, {{ name: 'AES-GCM', iv: iv }}, alg, false, ['sign']))
                  .then(u => crypto.subtle.sign({{ name: 'RSA-PSS', saltLength: 32 }}, u, msg)),
                Promise.resolve(pub)
              ]);
            }}).then(function(r) {{
              zeroHex = new Uint8Array(r[0]).toHex();
              var jwk = r[6], pub = r[8];
              var pubJwk = {{ kty: 'RSA', n: jwk.n, e: jwk.e, alg: '{alg_label}', use: 'sig' }};
              return crypto.subtle.importKey('jwk', pubJwk, alg, true, ['verify']).then(function(pubFromJwk) {{
                return Promise.all([
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: 0 }}, pub, r[0], msg),
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: 32 }}, pubFromJwk, r[1], msg),
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: 16 }}, pubFromJwk, r[1], msg),
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: {max_salt} }}, pub, r[2], msg),
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: {over} }}, pub, r[1], msg),
                  crypto.subtle.verify({{ name: 'RSA-PSS', saltLength: 32 }}, pub, r[7], msg),
                  Promise.resolve([jwk.alg, r[3], r[4], r[5]].join(':'))
                ]);
              }});
            }}).then(function(v) {{
              pssOut = [v[0], v[1], v[2], v[3], v[4], v[5], v[6]].join(':');
            }}, function(err) {{
              pssOut = 'ERR:' + err.name + ':' + err.message;
            }});
            ",
            pkcs8 = js_uint8(&pkcs8),
            spki = js_uint8(&spki),
            msg = js_uint8(message),
            over = max_salt + 1,
        );
        realm.eval(&script)?;
        assert_eq!(eval_str(&mut realm, "zeroHex")?, expected_zero_hex);
        assert_eq!(
            eval_str(&mut realm, "pssOut")?,
            format!(
                "true:true:false:true:false:true:{alg_label}:OperationError:TypeError:TypeError"
            )
        );
    }
    Ok(())
}
