// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: the readable half of the Streams Standard. `ReadableStream`
// and its reader/controller interfaces exist; the writable and transform families
// are reported as unsupported.
'use strict';

idl_test(['streams'], [], idl_array => {
  idl_array.add_objects({
    ReadableStream: ['new ReadableStream()'],
    ReadableStreamDefaultReader: ['new ReadableStream().getReader()'],
  });
});
