//! JWK interoperability using RFC 8032 §7.1, RFC 7748 §5.2, and RFC 6979 Appendix A.2.5.

use crate::{Realm, VmError};

fn realm_with_vectors() -> Result<Realm, VmError> {
    let mut realm = Realm::new()?;
    realm.eval(r"
        var subtle = crypto.subtle;
        var ed = {kty:'OKP', crv:'Ed25519', alg:'EdDSA', use:'sig',
          x:'11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo',
          d:'nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A'};
        var xdh = {kty:'OKP', crv:'X25519', alg:'ignored', use:'enc',
          x:'HJ_Yj0VgbZMqgMcYJK4VHRXXPnfeOOjgAIUuYU-ucBk',
          d:'pUbja_BSfJ07FhVLgkZe3WIUTArB_FoYUGoiRLpEmsQ'};
        var p256 = {kty:'EC', crv:'P-256', alg:'ES256',
          x:'YP7UuiVanTHJYet0xjVtaMBJuJI7Yfps5mliLmDyn7Y',
          y:'eQP-EAi4vJmkGunpVii8ZPLxsgwtfp9Rd6PClNRGIpk',
          d:'ya-p2EW6dRZrXCFXZ7HWk05Qw9s26JsSe4piKxIPZyE'};
        var ec = {name:'ECDSA', namedCurve:'P-256'};
        var zero = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
        function exportJwk(key) { return subtle.exportKey('jwk', key); }
        function load(jwk, algorithm, ops) { return subtle.importKey('jwk', jwk, algorithm, true, ops); }
        function failure(e) { return e.name; }
    ")?;
    Ok(realm)
}

#[test]
fn ed25519_jwk_matches_rfc8032_and_exports_canonical_algorithm() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(r"
        var signed, verified, secret, pub;
        var msg = new Uint8Array(0);
        load(ed,'ed25519',['sign']).then(function(key) {
          key.algorithm.name = 'X25519';
          key.usages[0] = 'verify';
          exportJwk(key).then(function(out) {
            secret = [out.kty,out.crv,out.alg,out.ext,out.key_ops.join(','),out.d===ed.d,out.x===ed.x].join(':');
          });
          return subtle.sign('Ed25519',key,msg);
        }).then(function(sig) {
          signed = new Uint8Array(sig).toHex();
          return load({kty:'OKP',crv:'Ed25519',alg:'Ed25519',x:ed.x},'Ed25519',['verify'])
            .then(function(key) {
              exportJwk(key).then(function(out) {
                pub = [out.alg,out.x===ed.x,typeof out.d,out.key_ops.join(',')].join(':');
              });
              return subtle.verify('Ed25519',key,sig,msg);
            });
        }).then(function(ok) { verified = ok; },function(e){ verified = e.name; });
    ")?;
    assert_eq!(
        realm.eval("secret")?.value,
        "OKP:Ed25519:Ed25519:true:sign:true:true"
    );
    assert_eq!(realm.eval("pub")?.value, "Ed25519:true:undefined:verify");
    assert_eq!(
        realm.eval("signed")?.value,
        concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        )
    );
    assert_eq!(realm.eval("verified")?.value, "true");
    Ok(())
}

#[test]
fn x25519_jwk_matches_rfc7748_and_rejects_zero_at_agreement() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(r"
        var secret, pub, derived, invalid;
        load(xdh,'X25519',['deriveBits','deriveKey']).then(function(key) {
          exportJwk(key).then(function(out) {
            secret = [out.x===xdh.x,out.d===xdh.d,typeof out.alg,out.key_ops.join(',')].join(':');
          });
          function derive(x) {
            return load({kty:'OKP',crv:'X25519',x:x,alg:'ignored'},'X25519',[]).then(function(peer) {
              if (x !== zero) exportJwk(peer).then(function(out) {
                pub = [out.x===x,typeof out.alg,typeof out.d,out.key_ops.length].join(':');
              });
              return subtle.deriveBits({name:'X25519',public:peer},key,256);
            });
          }
          derive(zero).catch(function(e) { invalid=e.name; });
          return derive('5ttoZ1gwMNs1lMGkJLFffHJmJOwmszU7EKkDptCrHEw');
        }).then(function(bits) { derived = new Uint8Array(bits).toHex(); },function(e){ derived=e.name; });
    ")?;
    assert_eq!(
        realm.eval("secret")?.value,
        "true:true:undefined:deriveKey,deriveBits"
    );
    assert_eq!(realm.eval("pub")?.value, "true:undefined:undefined:0");
    assert_eq!(
        realm.eval("derived")?.value,
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
    );
    assert_eq!(realm.eval("invalid")?.value, "OperationError");
    Ok(())
}

/// Spec: Web Cryptography Level 2 §§14.3.7–8 and 26.3.1, RFC 7748 §5.2.
/// Null length returns the entire shared secret. Derived keys consume its
/// leading bits without an additional hashing or expansion step.
#[test]
fn x25519_null_length_and_derived_keys_match_rfc7748() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(r"
        var full, aes, hmac, excessive, unauthorized;
        var peer = { kty:'OKP', crv:'X25519', x:'5ttoZ1gwMNs1lMGkJLFffHJmJOwmszU7EKkDptCrHEw' };
        function hex(buffer) { return new Uint8Array(buffer).toHex(); }
        function extract(key) { return subtle.exportKey('raw',key).then(hex); }
        load(peer,'X25519',[]).then(function(publicKey) {
          var algorithm = { name:'X25519', public:publicKey };
          var aes128 = { name:'AES-GCM', length:128 };
          load(xdh,'X25519',['deriveBits']).then(function(key) {
            subtle.deriveBits(algorithm,key,null).then(function(bits) { full=hex(bits); });
            return subtle.deriveKey(algorithm,key,aes128,true,['encrypt']);
          }).catch(function(e) { unauthorized=e.name; });
          load(xdh,'X25519',['deriveKey']).then(function(key) {
            subtle.deriveKey(algorithm,key,aes128,true,['encrypt'])
              .then(extract).then(function(bytes) { aes=bytes; });
            subtle.deriveKey(algorithm,key,{name:'HMAC',hash:'SHA-256',length:256},true,['sign'])
              .then(extract).then(function(bytes) { hmac=bytes; });
            return subtle.deriveKey(algorithm,key,{name:'HMAC',hash:'SHA-256',length:264},true,['sign']);
          }).catch(function(e) { excessive=e.name; });
        });
    ")?;
    let secret = "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552";
    assert_eq!(realm.eval("full")?.value, secret);
    assert_eq!(realm.eval("aes")?.value, &secret[..32]);
    assert_eq!(realm.eval("hmac")?.value, secret);
    assert_eq!(realm.eval("unauthorized")?.value, "InvalidAccessError");
    assert_eq!(realm.eval("excessive")?.value, "OperationError");
    Ok(())
}

#[test]
fn p256_jwk_matches_rfc6979_and_round_trips_pkcs8() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(r"
        var secret, pub, verified, fresh;
        var alg = {name:'ECDSA',hash:'SHA-256'};
        var msg = new TextEncoder().encode('sample');
        var sig = Uint8Array.fromHex(
          'efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716' +
          'f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8');
        load({kty:'EC',crv:'P-256',x:p256.x,y:p256.y},ec,['verify']).then(function(peer) {
          exportJwk(peer).then(function(out) {
            pub = [out.kty,out.crv,out.x===p256.x,out.y===p256.y,typeof out.d,typeof out.alg].join(':');
          });
          subtle.verify(alg,peer,sig,msg).then(function(ok){verified = ok;});
          return load(p256,ec,['sign']).then(function(key) {
            return subtle.exportKey('pkcs8',key);
          }).then(function(bytes) {
            return subtle.importKey('pkcs8',bytes,ec,true,['sign']);
          }).then(function(key) {
            exportJwk(key).then(function(out) {
              secret = [out.x===p256.x,out.y===p256.y,out.d===p256.d,out.key_ops.join(',')].join(':');
            });
            return subtle.sign(alg,key,msg);
          }).then(function(signature) {return subtle.verify(alg,peer,signature,msg);});
        }).then(function(ok){ fresh=ok; },function(e){fresh=e.name;});
    ")?;
    assert_eq!(
        realm.eval("pub")?.value,
        "EC:P-256:true:true:undefined:undefined"
    );
    assert_eq!(realm.eval("secret")?.value, "true:true:true:sign");
    assert_eq!(realm.eval("[verified,fresh].join(',')")?.value, "true,true");
    Ok(())
}

#[test]
fn invalid_curve_jwks_reject_before_key_installation() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(
        r"
        var result;
        function check(key, alg, ops, changes) {
          result='pending';
          load(Object.assign({},key,changes),alg,ops)
            .then(function(){result='accepted';},function(e){result=e.name;});
        }
    ",
    )?;
    for input in [
        "ed,'Ed25519',['sign'],{kty:'EC'}",
        "ed,'Ed25519',['sign'],{crv:'X25519'}",
        "ed,'Ed25519',['sign'],{alg:'ES256'}",
        "ed,'Ed25519',['sign'],{use:'enc'}",
        "ed,'Ed25519',['sign'],{ext:false}",
        "ed,'Ed25519',['sign'],{key_ops:['sign','sign']}",
        "ed,'Ed25519',['sign'],{key_ops:['verify']}",
        "ed,'Ed25519',['sign'],{x:undefined}",
        "ed,'Ed25519',['sign'],{x:ed.x+'='}",
        "ed,'Ed25519',['sign'],{x:xdh.x}",
        "ed,'Ed25519',['verify'],{d:undefined,x:'__________________________________________8'}",
        "ed,'Ed25519',['verify'],{d:undefined,x:'AgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'}",
        "xdh,'X25519',['deriveBits'],{d:'AA'}",
        "xdh,'X25519',['deriveKey'],{x:ed.x}",
        "xdh,'X25519',['deriveKey'],{use:'sig'}",
        "xdh,'X25519',[],{d:undefined,x:'AQ'}",
        "p256,ec,['sign'],{alg:'ES384'}",
        "p256,ec,['sign'],{y:undefined}",
        "p256,ec,['sign'],{d:zero}",
        "p256,ec,['sign'],{d:ed.d}",
        "p256,ec,['verify'],{d:undefined,y:zero}",
        "p256,ec,['verify'],{d:undefined,crv:'P-384'}",
    ] {
        realm.eval(&format!("check({input})"))?;
        assert_eq!(realm.eval("result")?.value, "DataError", "{input}");
    }
    for input in [
        "ed,'Ed25519',['verify'],{}",
        "ed,'Ed25519',['sign'],{d:undefined}",
        "xdh,'X25519',[],{}",
        "xdh,'X25519',['deriveKey'],{d:undefined}",
        "p256,ec,[],{}",
        "p256,ec,['sign'],{d:undefined}",
    ] {
        realm.eval(&format!("check({input})"))?;
        assert_eq!(realm.eval("result")?.value, "SyntaxError", "{input}");
    }
    Ok(())
}

#[test]
fn curve_jwk_permissions_are_bound_to_internal_slots() -> Result<(), VmError> {
    let mut realm = realm_with_vectors()?;
    realm.eval(r"
        var locked, empty, raw, small;
        subtle.importKey('jwk',ed,'Ed25519',false,['sign']).then(function(key) {
          Object.defineProperty(key,'extractable',{value:true});
          return exportJwk(key);
        }).catch(function(e){ locked=e.name; });
        load({kty:'EC',crv:'P-256',x:p256.x,y:p256.y},ec,[]).then(function(key) {
          key.usages.push('verify');
          return subtle.verify({name:'ECDSA',hash:'SHA-256'},key,new Uint8Array(64),new Uint8Array(0));
        }).catch(function(e){ empty=e.name; });
        load(xdh,'X25519',['deriveKey']).then(function(key) {
          return subtle.exportKey('raw',key);
        }).catch(function(e){raw=e.name;});
        load({kty:'OKP',crv:'Ed25519',x:zero},'Ed25519',['verify']).then(function(key) {
          return subtle.verify('Ed25519',key,new Uint8Array(64),new Uint8Array(0));
        }).then(function(ok){small=ok;},function(e){small=e.name;});
    ")?;
    assert_eq!(
        realm.eval("[locked,empty,raw,small].join(',')")?.value,
        "InvalidAccessError,InvalidAccessError,InvalidAccessError,false"
    );
    Ok(())
}
