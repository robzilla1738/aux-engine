// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `TextDecoder` and `TextEncoder` (Encoding Standard). The
// streaming variants `TextDecoderStream`/`TextEncoderStream` are absent.
'use strict';

idl_test(['encoding'], [], idl_array => {
  idl_array.add_objects({
    TextDecoder: ['new TextDecoder()'],
    TextEncoder: ['new TextEncoder()'],
  });
});
