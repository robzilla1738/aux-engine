// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
// META: timeout=long
//
// Aux Engine selection: CSSOM stylesheets and rules. The engine builds
// `CSSStyleSheet`, `CSSRule`, `CSSStyleRule`, and the rule list, so the style
// sheet rows test real descriptors.
'use strict';

idl_test(['cssom'], ['dom'], idl_array => {
  idl_array.add_objects({
    StyleSheetList: ['document.styleSheets'],
    CSSStyleSheet: ['document.implementation.createCSSStyleSheet()'],
  });
});
