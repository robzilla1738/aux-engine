// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `Selection` and `document.getSelection()` (Selection API).
'use strict';

idl_test(['selection-api'], ['dom'], idl_array => {
  idl_array.add_objects({
    Selection: ['getSelection()'],
  });
});
