// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
// META: timeout=long
//
// Aux Engine selection: the whole DOM Standard surface, minus the speculative
// parts, plus the `fullscreen` dependency. This is the broadest file; every
// interface in `dom.idl` is installed except `HTMLCollection`-adjacent legacy
// pieces, so this is where descriptor attribute and inheritance bugs surface.
'use strict';

idl_test(['dom'], ['html'], idl_array => {
  idl_array.add_objects({
    EventTarget: ['new EventTarget()'],
    Event: ['new Event("foo")'],
    CustomEvent: ['new CustomEvent("foo")'],
    AbortController: ['new AbortController()'],
    AbortSignal: ['new AbortController().signal'],
    Document: ['document'],
    DocumentFragment: ['document.createDocumentFragment()'],
    Element: ['document.documentElement'],
    Node: ['document.documentElement'],
    Range: ['document.createRange()'],
    Selection: ['getSelection()'],
  });
});
