// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `performance.getEntries()` and the `PerformanceEntry`
// shape it produces.
'use strict';

idl_test(['performance-timeline'], ['hr-time'], idl_array => {
  idl_array.add_objects({
    Performance: ['performance'],
  });
});
