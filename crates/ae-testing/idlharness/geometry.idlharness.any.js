// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `DOMRect` and `DOMRectList` (Geometry Interfaces).
// `DOMPoint`, `DOMQuad`, and `DOMMatrix` are absent and are reported unsupported.
'use strict';

idl_test(['geometry'], [], idl_array => {
  idl_array.add_objects({
    DOMRect: ['new DOMRect(0, 0, 1, 1)'],
    DOMRectList: ['document.documentElement.getClientRects()'],
  });
});
