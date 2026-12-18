// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: `Blob`, `File`, and `FileReader` (File API). `FileList`
// and `FileReaderSync` are absent.
'use strict';

idl_test(['FileAPI'], ['dom'], idl_array => {
  idl_array.add_objects({
    Blob: ['new Blob(["x"])'],
    File: ['new File(["x"], "a.txt")'],
    FileReader: ['new FileReader()'],
  });
});
