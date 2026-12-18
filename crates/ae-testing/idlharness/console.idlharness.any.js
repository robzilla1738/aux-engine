// META: script=/resources/WebIDLParser.js
// META: script=/resources/idlharness.js
// META: timeout=long
//
// Aux Engine selection: the Console Standard namespace. The engine implements
// logging levels and counters, so failures here are member and descriptor
// disagreements, not an absent surface.
'use strict';

idl_test(['console'], []);
