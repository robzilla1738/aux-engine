//! RFC 8410 key format interoperability and `WebCrypto` usage checks.

use crate::{Realm, VmError};

/// Spec: Web Cryptography API Level 2 §26.3.1. The fixed PKCS#8 and SPKI
/// inputs match the Web Platform Tests' X25519 length vectors.
#[test]
fn x25519_derive_bits_keeps_the_requested_prefix_after_agreement() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    realm.eval(r"
        var subtle = crypto.subtle, prefixes = {}, invalidPeer, emptyKey;
        var pkcs8 = Uint8Array.fromHex(
          '302e020100300506032b656e04220420c8838e76d057dfb7d8c95a69e138160add6373fd71a4d276bb56e3a81b64ff61');
        var spki = Uint8Array.fromHex(
          '302a300506032b656e0321001cf2b1e6022ec537371ed7f53e54fa1154d83e98eb64ea51fae5b3307cfe9706');
        subtle.importKey('pkcs8',pkcs8,'X25519',false,['deriveBits','deriveKey']).then(function(key) {
          subtle.importKey('spki',spki,'X25519',false,[]).then(function(peer) {
            var alg = {name:'X25519', public:peer};
            [0,230,237,245,256,257,384,null,undefined,'omitted'].forEach(function(n) {
              var result = n === 'omitted' ? subtle.deriveBits(alg,key) : subtle.deriveBits(alg,key,n);
              result.then(function(b) { prefixes[n] = new Uint8Array(b).toHex(); },
                          function(e) { prefixes[n] = e.name; });
            });
            var hmac = {name:'HMAC',hash:'SHA-256',length:0};
            subtle.deriveKey(alg,key,hmac,true,['sign']).catch(function(e) { emptyKey=e.name; });
          });
          subtle.importKey('raw',new Uint8Array(32),'X25519',false,[]).then(function(peer) {
            subtle.deriveBits({name:'X25519',public:peer},key,0).catch(function(e) { invalidPeer=e.name; });
          });
        });
    ")?;
    let full = "2768409dfab99ec23b8c89b93ff5880295f76176088f89e43dfebe7ea1950008";
    for (length, expected) in [
        ("0", ""),
        (
            "230",
            "2768409dfab99ec23b8c89b93ff5880295f76176088f89e43dfebe7ea0",
        ),
        (
            "237",
            "2768409dfab99ec23b8c89b93ff5880295f76176088f89e43dfebe7ea190",
        ),
        (
            "245",
            "2768409dfab99ec23b8c89b93ff5880295f76176088f89e43dfebe7ea19500",
        ),
        ("256", full),
        ("257", "OperationError"),
        ("384", "OperationError"),
        ("null", full),
        ("undefined", full),
        ("omitted", full),
    ] {
        assert_eq!(
            realm.eval(&format!("prefixes['{length}']"))?.value,
            expected,
            "{length}"
        );
    }
    assert_eq!(realm.eval("invalidPeer")?.value, "OperationError");
    assert_eq!(realm.eval("emptyKey")?.value, "TypeError");
    Ok(())
}

#[test]
fn rfc8410_keys_round_trip_across_formats() -> Result<(), VmError> {
    // RFC 8032 §7.1 and RFC 7748 §5.2, wrapped independently using RFC 8410.
    for (name, private_usage, public_usages, pkcs8, spki) in [
        (
            "Ed25519",
            "sign",
            "['verify']",
            "302e020100300506032b6570042204209d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "302a300506032b6570032100d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        ),
        (
            "X25519",
            "deriveKey",
            "[]",
            "302e020100300506032b656e04220420a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
            "302a300506032b656e0321001c9fd88f45606d932a80c71824ae151d15d73e77de38e8e000852e614fae7019",
        ),
    ] {
        let mut realm = Realm::new()?;
        realm.eval(&format!(r"
            var subtle = crypto.subtle, priv, pub, raw, badRaw, badSpki, badPkcs8;
            subtle.importKey('pkcs8', Uint8Array.fromHex('{pkcs8}'), '{name}', true, ['{private_usage}'])
              .then(function(key) {{
                subtle.exportKey('raw',key).catch(function(e){{badRaw=e.name;}});
                subtle.exportKey('spki',key).catch(function(e){{badSpki=e.name;}});
                return subtle.exportKey('jwk',key);
              }}).then(function(jwk) {{
                return subtle.importKey('jwk',jwk,'{name}',true,['{private_usage}']);
              }}).then(function(key) {{return subtle.exportKey('pkcs8',key);}})
                .then(function(b){{priv=new Uint8Array(b).toHex();}},function(e){{priv=e.name;}});
            subtle.importKey('spki',Uint8Array.fromHex('{spki}'),'{name}',true,{public_usages})
              .then(function(key) {{
                subtle.exportKey('pkcs8',key).catch(function(e){{badPkcs8=e.name;}});
                return subtle.exportKey('raw',key);
              }}).then(function(b) {{
                raw=new Uint8Array(b).toHex();
                return subtle.importKey('raw',b,'{name}',true,[]);
              }}).then(function(key) {{return subtle.exportKey('spki',key);}})
                .then(function(b){{pub=new Uint8Array(b).toHex();}},function(e){{pub=e.name;}});
        "))?;
        assert_eq!(realm.eval("priv")?.value, pkcs8, "{name}");
        assert_eq!(realm.eval("pub")?.value, spki, "{name}");
        assert_eq!(realm.eval("raw")?.value, &spki[24..]);
        assert_eq!(
            realm.eval("[badRaw,badSpki,badPkcs8].join(',')")?.value,
            "InvalidAccessError,InvalidAccessError,InvalidAccessError"
        );
    }
    Ok(())
}

#[test]
fn raw_curve_keys_are_public_even_when_private_usages_are_requested() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    for (name, usage) in [
        ("Ed25519", "sign"),
        ("X25519", "deriveKey"),
        ("X25519", "deriveBits"),
    ] {
        realm.eval(&format!(
            r"
            var rejected = 'pending';
            crypto.subtle.importKey('raw',new Uint8Array(32),'{name}',true,['{usage}'])
              .then(function(){{rejected='accepted';}},function(e){{rejected=e.name;}});
        "
        ))?;
        assert_eq!(
            realm.eval("rejected")?.value,
            "SyntaxError",
            "{name}:{usage}"
        );
    }
    Ok(())
}

#[test]
fn generated_curve_pairs_require_a_private_usage_and_keep_public_keys_exportable()
-> Result<(), VmError> {
    let mut realm = Realm::new()?;
    for (algorithm, private_usage) in [
        ("'Ed25519'", "sign"),
        ("'X25519'", "deriveBits"),
        ("{name:'ECDSA',namedCurve:'P-256'}", "sign"),
    ] {
        realm.eval(&format!(r"
            var empty, verify, pair, locked;
            var alg={algorithm}, subtle=crypto.subtle;
            subtle.generateKey(alg,true,[]).catch(function(e){{empty=e.name;}});
            subtle.generateKey(alg,true,['verify']).catch(function(e){{verify=e.name;}});
            subtle.generateKey(alg,false,['{private_usage}','{private_usage}']).then(function(keys) {{
              subtle.exportKey('pkcs8',keys.privateKey).catch(function(e){{locked=e.name;}});
              var meta=[keys.privateKey.type,keys.privateKey.usages.join(','),keys.publicKey.type,
                keys.publicKey.usages.length,keys.publicKey.extractable];
              return subtle.exportKey('spki',keys.publicKey).then(function(b) {{
                pair=meta.concat([b.byteLength>0]).join(':');
              }});
            }});
        "))?;
        assert_eq!(
            realm.eval("[empty,verify,locked].join(',')")?.value,
            "SyntaxError,SyntaxError,InvalidAccessError",
            "{algorithm}"
        );
        assert_eq!(
            realm.eval("pair")?.value,
            format!("private:{private_usage}:public:0:true:true")
        );
    }
    Ok(())
}

#[test]
fn generated_ed25519_signatures_verify_after_public_spki_import() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    realm.eval(
        r"
        var result, subtle=crypto.subtle, msg=new Uint8Array([1,2,3]);
        subtle.generateKey('Ed25519',true,['sign','verify']).then(function(pair) {
          return subtle.exportKey('spki',pair.publicKey).then(function(data) {
            return subtle.importKey('spki',data,'Ed25519',false,['verify']);
          }).then(function(pub) {
            return subtle.sign('Ed25519',pair.privateKey,msg).then(function(sig) {
              return subtle.verify('Ed25519',pub,sig,msg);
            });
          });
        }).then(function(ok){result=ok;},function(e){result=e.name;});
    ",
    )?;
    assert_eq!(realm.eval("result")?.value, "true");
    Ok(())
}

#[test]
fn rfc8410_malformed_der_fails_with_data_error() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    for (format, prefix, usages) in [
        ("spki", "302a300506032b656e032100", "[]"),
        ("spki", "302a300506032b6570032101", "[]"),
        ("spki", "302c300706032b65700500032100", "[]"),
        ("spki", "30812a300506032b6570032100", "[]"),
        ("pkcs8", "302e020100300506032b656e04220420", "['sign']"),
        ("pkcs8", "302e020101300506032b657004220420", "['sign']"),
        ("pkcs8", "3030020100300706032b6570050004220420", "['sign']"),
        ("pkcs8", "302c020100300506032b65700420", "['sign']"),
        ("pkcs8", "302e020100300506032b65700422041f", "['sign']"),
    ] {
        realm.eval(&format!(
            r"
            var result = 'pending';
            var data=Uint8Array.fromHex('{prefix}'+'00'.repeat(32));
            crypto.subtle.importKey('{format}',data,'Ed25519',true,{usages})
              .then(function(){{result='accepted';}},function(e){{result=e.name;}});
        "
        ))?;
        assert_eq!(realm.eval("result")?.value, "DataError", "{prefix}");
    }
    Ok(())
}

#[test]
fn p256_pkcs8_requires_exact_der_and_matching_curve_identifiers() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    // RFC 6979 Appendix A.2.5 scalar. RFC 5915 permits omission of publicKey.
    let scalar = "c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721";
    let bare =
        format!("3041020100301306072a8648ce3d020106082a8648ce3d030107042730250201010420{scalar}");
    let params = format!(
        "304d020100301306072a8648ce3d020106082a8648ce3d030107043330310201010420{scalar}a00a06082a8648ce3d030107"
    );
    let malformed = [
        format!("{bare}00"),
        bare.replacen("020100", "020101", 1),
        bare.replace("3025020101", "3025020100"),
        bare.replace("06072a8648ce3d0201", "06072a8648ce3d0202"),
        format!("{}08", &params[..params.len() - 2]),
        format!(
            "{}00",
            bare.replace("3041", "3042").replace("04273025", "04283025")
        ),
    ];
    for (der, expected) in [(&bare, "private"), (&params, "private")]
        .into_iter()
        .chain(malformed.iter().map(|key| (key, "DataError")))
    {
        realm.eval(&format!(
            r"
            var status = 'pending';
            crypto.subtle.importKey('pkcs8',Uint8Array.fromHex('{der}'),
                {{name:'ECDSA',namedCurve:'P-256'}},false,['sign'])
                .then(function(key){{status=key.type;}},function(e){{status=e.name;}});
        "
        ))?;
        assert_eq!(realm.eval("status")?.value, expected);
    }
    Ok(())
}
