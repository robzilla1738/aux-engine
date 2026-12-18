// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: the URL Standard interfaces `URL` and `URLSearchParams`.
// Both are constructible on the bridge, so the object rows exercise the real
// members.
'use strict';

idl_test(['url'], [], idl_array => {
  idl_array.add_objects({
    URL: ['new URL("https://example.com/a?b=c")'],
    URLSearchParams: ['new URLSearchParams("a=b")'],
  });
});
