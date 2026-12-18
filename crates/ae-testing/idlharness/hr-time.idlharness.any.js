// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `performance.now()` and `Performance` (High Resolution
// Time). `WorkletPerformance` and `AudioWorkletGlobalScope` do not exist here.
'use strict';

idl_test(['hr-time'], [], idl_array => {
  idl_array.add_objects({
    Performance: ['performance'],
  });
});
