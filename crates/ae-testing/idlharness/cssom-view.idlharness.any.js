// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
// META: timeout=long
//
// Aux Engine selection: CSSOM View scrolling and box geometry. `Element`,
// `Document`, `Range`, and `MouseEvent` exist and carry the client-rect and
// scroll members, so the element rows test real descriptors. `MediaQueryList`,
// `Screen`, `CaretPosition`, and `VisualViewport` are absent and are reported as
// unsupported with the interface named.
'use strict';

idl_test(['cssom-view'], ['geometry', 'dom'], idl_array => {
  idl_array.add_objects({
    Document: ['document'],
    Element: ['document.documentElement'],
    HTMLElement: ['document.documentElement'],
    Range: ['document.createRange()'],
    MouseEvent: ['new MouseEvent("click")'],
  });
});
