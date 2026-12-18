// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
// META: timeout=long
//
// Aux Engine selection: the Web Cryptography primitives the engine has —
// `crypto.getRandomValues`, `crypto.randomUUID`, and the `SubtleCrypto` digest,
// HMAC, and RSA paths. `crypto.subtle` exists, so `Crypto`/`SubtleCrypto`
// descriptor shape is a real requirement rather than an absent surface.
'use strict';

idl_test(['webcrypto'], [], idl_array => {
  idl_array.add_objects({
    Crypto: ['crypto'],
    SubtleCrypto: ['crypto.subtle'],
  });
});
