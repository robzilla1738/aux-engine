// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
//
// Aux Engine selection: the UI Events interface family. `UIEvent`, `MouseEvent`,
// `FocusEvent`, `InputEvent`, `KeyboardEvent`, `CompositionEvent`, and `TextEvent`
// are installed on the bridge; `[Exposed]` and inheritance therefore have to be
// right, not merely present.
'use strict';

idl_test(['uievents'], ['dom'], idl_array => {
  idl_array.add_objects({
    UIEvent: ['new UIEvent("x")'],
    MouseEvent: ['new MouseEvent("x")'],
    KeyboardEvent: ['new KeyboardEvent("x")'],
    FocusEvent: ['new FocusEvent("x")'],
    InputEvent: ['new InputEvent("x")'],
    CompositionEvent: ['new CompositionEvent("x")'],
  });
});
