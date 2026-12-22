use super::*;

pub(crate) const N_WINDOW_SCROLL: u32 = 4078;
pub(crate) const N_WINDOW_SCROLL_BY: u32 = 4079;

const _: () = assert!(N_WINDOW_SCROLL_BY < crate::temporal::N_DATE_TO_TEMPORAL_INSTANT);

/// `Selection.anchorNode`.
pub(crate) const N_DOM_SELECTION_ANCHOR_NODE: u32 = 2501;

/// `Selection.anchorOffset`.
pub(crate) const N_DOM_SELECTION_ANCHOR_OFFSET: u32 = 2502;

/// `Selection.focusNode`.
pub(crate) const N_DOM_SELECTION_FOCUS_NODE: u32 = 2503;

/// `Selection.focusOffset`.
pub(crate) const N_DOM_SELECTION_FOCUS_OFFSET: u32 = 2504;

/// `Selection.isCollapsed`.
pub(crate) const N_DOM_SELECTION_IS_COLLAPSED: u32 = 2505;

/// `Selection.rangeCount`.
pub(crate) const N_DOM_SELECTION_RANGE_COUNT: u32 = 2506;

/// `Selection.type`.
pub(crate) const N_DOM_SELECTION_TYPE: u32 = 2507;

/// `Selection.direction`.
pub(crate) const N_DOM_SELECTION_DIRECTION: u32 = 2508;

/// `Selection.getRangeAt`.
pub(crate) const N_DOM_SELECTION_GET_RANGE_AT: u32 = 2509;

/// `Selection.addRange`.
pub(crate) const N_DOM_SELECTION_ADD_RANGE: u32 = 2510;

/// `Selection.removeRange`.
pub(crate) const N_DOM_SELECTION_REMOVE_RANGE: u32 = 2511;

/// `Selection.removeAllRanges` / `Selection.empty`.
pub(crate) const N_DOM_SELECTION_REMOVE_ALL_RANGES: u32 = 2512;

/// `Selection.collapse` / `Selection.setPosition`.
pub(crate) const N_DOM_SELECTION_COLLAPSE: u32 = 2513;

/// `Selection.collapseToStart`.
pub(crate) const N_DOM_SELECTION_COLLAPSE_TO_START: u32 = 2514;

/// `Selection.collapseToEnd`.
pub(crate) const N_DOM_SELECTION_COLLAPSE_TO_END: u32 = 2515;

/// `Selection.selectAllChildren`.
pub(crate) const N_DOM_SELECTION_SELECT_ALL_CHILDREN: u32 = 2516;

/// `Selection.deleteFromDocument`.
pub(crate) const N_DOM_SELECTION_DELETE_FROM_DOCUMENT: u32 = 2517;

/// `Selection` stringifier.
pub(crate) const N_DOM_SELECTION_TO_STRING: u32 = 2518;

/// `Document.createNodeIterator(root, whatToShow, filter)`, WHATWG DOM §4.5.
pub(crate) const N_DOM_CREATE_NODE_ITERATOR: u32 = 2530;

/// `NodeIterator.root` getter.
pub(crate) const N_DOM_NODE_ITERATOR_ROOT: u32 = 2531;

/// `NodeIterator.referenceNode` getter.
pub(crate) const N_DOM_NODE_ITERATOR_REFERENCE: u32 = 2532;

/// `NodeIterator.pointerBeforeReferenceNode` getter.
pub(crate) const N_DOM_NODE_ITERATOR_POINTER_BEFORE: u32 = 2533;

/// `NodeIterator.whatToShow` getter.
pub(crate) const N_DOM_NODE_ITERATOR_WHAT_TO_SHOW: u32 = 2534;

/// `NodeIterator.filter` getter.
pub(crate) const N_DOM_NODE_ITERATOR_FILTER: u32 = 2535;

/// `NodeIterator.nextNode()`.
pub(crate) const N_DOM_NODE_ITERATOR_NEXT: u32 = 2536;

/// `NodeIterator.previousNode()`.
pub(crate) const N_DOM_NODE_ITERATOR_PREVIOUS: u32 = 2537;

/// `NodeIterator.detach()`.
pub(crate) const N_DOM_NODE_ITERATOR_DETACH: u32 = 2538;

/// `Document.createAttribute(localName)`.
pub(crate) const N_DOM_CREATE_ATTRIBUTE: u32 = 2540;

/// `Document.createAttributeNS(namespace, qualifiedName)`.
pub(crate) const N_DOM_CREATE_ATTRIBUTE_NS: u32 = 2541;

/// `Element.getAttributeNode(qualifiedName)`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NODE: u32 = 2542;

/// `Element.getAttributeNodeNS(namespace, localName)`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NODE_NS: u32 = 2543;

/// `Element.setAttributeNode(attr)`.
pub(crate) const N_DOM_SET_ATTRIBUTE_NODE: u32 = 2544;

/// `Element.setAttributeNodeNS(attr)`.
pub(crate) const N_DOM_SET_ATTRIBUTE_NODE_NS: u32 = 2545;

/// `Element.removeAttributeNode(attr)`.
pub(crate) const N_DOM_REMOVE_ATTRIBUTE_NODE: u32 = 2546;

/// `Attr.name`.
pub(crate) const N_DOM_ATTR_NAME: u32 = 2547;

/// `Attr.localName`.
pub(crate) const N_DOM_ATTR_LOCAL_NAME: u32 = 2548;

/// `Attr.prefix`.
pub(crate) const N_DOM_ATTR_PREFIX: u32 = 2549;

/// `Attr.namespaceURI`.
pub(crate) const N_DOM_ATTR_NAMESPACE_URI: u32 = 2550;

/// `Attr.value` getter.
pub(crate) const N_DOM_ATTR_VALUE: u32 = 2551;

/// `Attr.value` setter.
pub(crate) const N_DOM_ATTR_VALUE_SET: u32 = 2552;

/// `Attr.ownerElement`.
pub(crate) const N_DOM_ATTR_OWNER_ELEMENT: u32 = 2553;

/// `Attr.specified`.
pub(crate) const N_DOM_ATTR_SPECIFIED: u32 = 2554;

/// `NamedNodeMap.length`.
pub(crate) const N_DOM_ATTR_MAP_LENGTH: u32 = 2555;

/// `NamedNodeMap.item(index)`.
pub(crate) const N_DOM_ATTR_MAP_ITEM: u32 = 2556;

/// `NamedNodeMap.getNamedItem(qualifiedName)`.
pub(crate) const N_DOM_ATTR_MAP_GET_NAMED_ITEM: u32 = 2557;

/// `NamedNodeMap.getNamedItemNS(namespace, localName)`.
pub(crate) const N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS: u32 = 2558;

/// `NamedNodeMap.setNamedItem(attr)`.
pub(crate) const N_DOM_ATTR_MAP_SET_NAMED_ITEM: u32 = 2559;

/// `NamedNodeMap.setNamedItemNS(attr)`.
pub(crate) const N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS: u32 = 2560;

/// `NamedNodeMap.removeNamedItem(qualifiedName)`.
pub(crate) const N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM: u32 = 2561;

/// `NamedNodeMap.removeNamedItemNS(namespace, localName)`.
pub(crate) const N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS: u32 = 2562;

/// `HTMLElement.dataset` (WHATWG HTML §3.2.6.5).
pub(crate) const N_DOM_DATASET: u32 = 2563;

/// `getElementsByTagNameNS`.
pub(crate) const N_DOM_GET_BY_TAG_NAME_NS: u32 = 2564;

/// `HTMLElement.style` getter (CSSOM §2.1, `[SameObject]`).
pub(crate) const N_DOM_STYLE: u32 = 2565;

/// `HTMLElement.style` setter (`[PutForwards=cssText]`).
pub(crate) const N_DOM_STYLE_SET: u32 = 2566;

/// `CSSStyleDeclaration.cssText` getter.
pub(crate) const N_STYLE_CSS_TEXT: u32 = 2567;

/// `CSSStyleDeclaration.cssText` setter.
pub(crate) const N_STYLE_CSS_TEXT_SET: u32 = 2568;

/// `CSSStyleDeclaration.length`.
pub(crate) const N_STYLE_LENGTH: u32 = 2569;

/// `CSSStyleDeclaration.item(index)`.
pub(crate) const N_STYLE_ITEM: u32 = 2570;

/// `CSSStyleDeclaration.getPropertyValue(property)`.
pub(crate) const N_STYLE_GET_PROPERTY_VALUE: u32 = 2571;

/// `CSSStyleDeclaration.setProperty(property, value, priority)`.
pub(crate) const N_STYLE_SET_PROPERTY: u32 = 2572;

/// `CSSStyleDeclaration.removeProperty(property)`.
pub(crate) const N_STYLE_REMOVE_PROPERTY: u32 = 2573;

/// `CSSStyleDeclaration.cssFloat` getter. The attribute reflects `float`.
pub(crate) const N_STYLE_CSS_FLOAT: u32 = 2574;

/// `DOMParser` constructor (WHATWG DOM Parsing §3).
pub(crate) const N_DOM_PARSER_CTOR: u32 = 2590;

/// `DOMParser.parseFromString(str, type)`.
pub(crate) const N_DOM_PARSER_PARSE: u32 = 2591;

/// `XMLSerializer` constructor (W3C DOM Parsing & Serialization §4).
pub(crate) const N_XML_SERIALIZER_CTOR: u32 = 24_046;

/// `XMLSerializer.prototype.serializeToString(root)`.
pub(crate) const N_XML_SERIALIZER_SERIALIZE: u32 = 24_047;

/// `Document.getElementsByName(elementName)`.
pub(crate) const N_DOM_GET_BY_NAME: u32 = 2592;

/// `Window.requestAnimationFrame(callback)`.
pub(crate) const N_RAF_REQUEST: u32 = 2710;

/// `Window.cancelAnimationFrame(handle)`.
pub(crate) const N_RAF_CANCEL: u32 = 2711;

/// `Element.animate(keyframes, options)` for a background color or marker image pair.
pub(crate) const N_WAAPI_ANIMATE: u32 = 3040;

/// `Animation.pause()`.
pub(crate) const N_WAAPI_PAUSE: u32 = 3041;

/// `Animation.cancel()`.
pub(crate) const N_WAAPI_CANCEL: u32 = 3042;

/// `Animation.currentTime` getter, milliseconds.
pub(crate) const N_WAAPI_CURRENT_TIME: u32 = 3043;

/// `Animation.currentTime` setter, milliseconds.
pub(crate) const N_WAAPI_CURRENT_TIME_SET: u32 = 3044;

/// `Window.getComputedStyle(element)`.
pub(crate) const N_WAAPI_GET_COMPUTED_STYLE: u32 = 3045;

/// Computed-style `backgroundColor` getter.
pub(crate) const N_WAAPI_BACKGROUND_COLOR: u32 = 3046;

/// Live resolved display, CSSOM §7.2.
pub(crate) const N_COMPUTED_DISPLAY: u32 = 3047;

/// `getComputedStyle(element).listStyleImage`.
pub(crate) const N_COMPUTED_LIST_IMAGE: u32 = 3048;

/// CSS Font Loading 3 §4, `Document.fonts`.
pub(crate) const N_DOCUMENT_FONTS: u32 = 3049;

/// CSS Font Loading 3 §3.4, `FontFaceSet.ready`.
pub(crate) const N_FONT_SET_READY: u32 = 3050;
pub(crate) const N_FONT_SET_SIZE: u32 = 3051;
pub(crate) const N_FONT_SET_STATUS: u32 = 3052;
pub(crate) const N_FONT_SET_HAS: u32 = 3053;
pub(crate) const N_FONT_SET_FOR_EACH: u32 = 3054;
pub(crate) const N_FONT_SET_VALUES: u32 = 3055;
pub(crate) const N_FONT_SET_KEYS: u32 = 3056;
pub(crate) const N_FONT_SET_ENTRIES: u32 = 3057;
pub(crate) const N_FONT_SET_CHECK: u32 = 3058;
pub(crate) const N_FONT_SET_LOAD: u32 = 3059;

/// `Document.cookie` getter/setter (WHATWG HTML §3.1.3).
pub(crate) const N_DOM_COOKIE: u32 = 4088;
pub(crate) const N_DOM_COOKIE_SET: u32 = 4089;

/// `Document.readyState` getter (WHATWG HTML §3.1.3, §13.2.7).
pub(crate) const N_DOM_READY_STATE: u32 = 4090;

/// `EventTarget.addEventListener`.
pub(crate) const N_DOM_ADD_LISTENER: u32 = 900;

/// `EventTarget.removeEventListener`.
pub(crate) const N_DOM_REMOVE_LISTENER: u32 = 901;

/// `EventTarget.dispatchEvent`.
pub(crate) const N_DOM_DISPATCH_EVENT: u32 = 902;

/// `Event` constructor.
pub(crate) const N_DOM_EVENT: u32 = 903;

/// `CustomEvent` constructor.
pub(crate) const N_DOM_CUSTOM_EVENT: u32 = 904;

/// `Event.preventDefault`.
pub(crate) const N_EVENT_PREVENT_DEFAULT: u32 = 905;

/// `Event.stopPropagation`.
pub(crate) const N_EVENT_STOP_PROPAGATION: u32 = 906;

/// `Event.stopImmediatePropagation`.
pub(crate) const N_EVENT_STOP_IMMEDIATE: u32 = 907;

/// `Event.composedPath`.
pub(crate) const N_EVENT_COMPOSED_PATH: u32 = 908;

/// `Event.type` getter.
pub(crate) const N_EVENT_TYPE: u32 = 909;

/// `Event.target` getter.
pub(crate) const N_EVENT_TARGET: u32 = 910;

/// `Event.currentTarget` getter.
pub(crate) const N_EVENT_CURRENT_TARGET: u32 = 911;

/// `Event.eventPhase` getter.
pub(crate) const N_EVENT_PHASE: u32 = 912;

/// `Event.bubbles` getter.
pub(crate) const N_EVENT_BUBBLES: u32 = 913;

/// `Event.cancelable` getter.
pub(crate) const N_EVENT_CANCELABLE: u32 = 914;

/// `Event.defaultPrevented` getter.
pub(crate) const N_EVENT_DEFAULT_PREVENTED: u32 = 915;

/// `Event.isTrusted` getter.
pub(crate) const N_EVENT_IS_TRUSTED: u32 = 916;

/// `Event.timeStamp` getter.
pub(crate) const N_EVENT_TIME_STAMP: u32 = 917;

/// `CustomEvent.detail` getter.
pub(crate) const N_EVENT_DETAIL: u32 = 918;

/// Legacy `Event.cancelBubble` getter.
pub(crate) const N_EVENT_CANCEL_BUBBLE: u32 = 919;

/// Legacy `Event.cancelBubble` setter.
pub(crate) const N_EVENT_CANCEL_BUBBLE_SET: u32 = 920;

/// Legacy `Event.returnValue` getter.
pub(crate) const N_EVENT_RETURN_VALUE: u32 = 921;

/// Legacy `Event.returnValue` setter.
pub(crate) const N_EVENT_RETURN_VALUE_SET: u32 = 922;

/// `TextEvent.initTextEvent` (legacy UI Events).
pub(crate) const N_INIT_TEXT_EVENT: u32 = 5011;

/// `new ProcessingInstruction(target, data = "")` (WHATWG DOM §4.15).
pub(crate) const N_DOM_PI_CTOR: u32 = 5012;

/// `Node.lookupPrefix(namespace)` (WHATWG DOM §4.4).
pub(crate) const N_DOM_LOOKUP_PREFIX: u32 = 5013;

/// `ParentNode.moveBefore(node, child)` (WHATWG DOM §4.2.5).
pub(crate) const N_DOM_MOVE_BEFORE: u32 = 5014;

/// `DocumentOrShadowRoot.customElementRegistry` / `Element.customElementRegistry`.
pub(crate) const N_DOM_CUSTOM_ELEMENT_REGISTRY: u32 = 5015;

/// `ShadowRoot.delegatesFocus`.
pub(crate) const N_DOM_SHADOW_DELEGATES_FOCUS: u32 = 5016;

/// `ShadowRoot.serializable`.
pub(crate) const N_DOM_SHADOW_SERIALIZABLE: u32 = 5017;

/// `ShadowRoot.clonable`.
pub(crate) const N_DOM_SHADOW_CLONABLE: u32 = 5018;

/// Hidden `MutationRecord` brand in `JsCell::primitive_id`.
pub(crate) const MUTATION_RECORD_BRAND: u32 = 0x00de_0001;

/// `MutationRecord` attribute getters (WHATWG DOM §4.3.3).
pub(crate) const N_DOM_RECORD_TYPE: u32 = 5020;
pub(crate) const N_DOM_RECORD_TARGET: u32 = 5021;
pub(crate) const N_DOM_RECORD_ADDED: u32 = 5022;
pub(crate) const N_DOM_RECORD_REMOVED: u32 = 5023;
pub(crate) const N_DOM_RECORD_PREV: u32 = 5024;
pub(crate) const N_DOM_RECORD_NEXT: u32 = 5025;
pub(crate) const N_DOM_RECORD_ATTR_NAME: u32 = 5026;
pub(crate) const N_DOM_RECORD_ATTR_NS: u32 = 5027;
pub(crate) const N_DOM_RECORD_OLD_VALUE: u32 = 5028;

/// `AbstractRange` / `NodeRange` shared attribute getters.
pub(crate) const N_DOM_ABSTRACT_START_OFFSET: u32 = 5029;
pub(crate) const N_DOM_ABSTRACT_END_OFFSET: u32 = 5030;
pub(crate) const N_DOM_ABSTRACT_COLLAPSED: u32 = 5031;
pub(crate) const N_DOM_NODE_RANGE_START_CONTAINER: u32 = 5032;
pub(crate) const N_DOM_NODE_RANGE_END_CONTAINER: u32 = 5033;

/// `Element.assignedSlot` / `Text.assignedSlot` (WHATWG DOM §4.2.2).
pub(crate) const N_DOM_ASSIGNED_SLOT: u32 = 5034;

/// Generic reflected-attribute accessor entry points (WHATWG HTML §2.6.5).
pub(crate) const N_DOM_REFLECT_GET: u32 = 5035;
pub(crate) const N_DOM_REFLECT_SET: u32 = 5036;

/// Reflected-attribute kinds stored in the accessor function's `primitive_id`.
pub(crate) const REFLECT_STRING: u32 = 0;
pub(crate) const REFLECT_NULLABLE_STRING: u32 = 1;
pub(crate) const REFLECT_BOOL: u32 = 2;
pub(crate) const REFLECT_NUMBER: u32 = 3;
pub(crate) const REFLECT_TEXT: u32 = 4;
pub(crate) const REFLECT_STATE_BOOL: u32 = 5;
pub(crate) const REFLECT_STATE_ATTR_BOOL: u32 = 6;
pub(crate) const REFLECT_STATE_NUMBER: u32 = 7;
pub(crate) const REFLECT_STATE_OBJECT: u32 = 8;
pub(crate) const REFLECT_READONLY_ATTR_STRING: u32 = 9;
pub(crate) const REFLECT_CONST_BOOL: u32 = 10;
pub(crate) const REFLECT_CONST_NUMBER: u32 = 11;

/// HTML `tabIndex`: parsed reflection or focusability default.
pub(crate) const REFLECT_TAB_INDEX: u32 = 12;

/// Constant string reflected attribute value (the metadata text is the value).
pub(crate) const REFLECT_CONST_STRING: u32 = 13;

/// Computed UTF-16 length of a form control's API value (`textLength`).
pub(crate) const REFLECT_TEXT_LENGTH: u32 = 14;

/// `Event.composed` getter (WHATWG DOM §2.9).
pub(crate) const N_EVENT_COMPOSED: u32 = 3236;

/// `Window.addEventListener`.
pub(crate) const N_WINDOW_ADD_LISTENER: u32 = 923;

/// `Window.removeEventListener`.
pub(crate) const N_WINDOW_REMOVE_LISTENER: u32 = 924;

/// `Window.dispatchEvent`.
pub(crate) const N_WINDOW_DISPATCH_EVENT: u32 = 925;

/// `Document.createEvent(interface)` (WHATWG DOM §4.5, legacy).
pub(crate) const N_DOM_CREATE_EVENT: u32 = 883;

/// Legacy `Event.initEvent(type, bubbles, cancelable)`.
pub(crate) const N_EVENT_INIT_EVENT: u32 = 884;

/// Legacy `CustomEvent.initCustomEvent(type, bubbles, cancelable, detail)`.
pub(crate) const N_EVENT_INIT_CUSTOM_EVENT: u32 = 885;

/// Legacy `Event.srcElement` getter (alias of `target`).
pub(crate) const N_EVENT_SRC_ELEMENT: u32 = 886;

/// `EventTarget` constructor (WHATWG DOM §2.7).
pub(crate) const N_EVENT_TARGET_CTOR: u32 = 887;

/// `EventTarget.prototype.addEventListener`.
pub(crate) const N_EVENT_TARGET_ADD_LISTENER: u32 = 888;

/// `EventTarget.prototype.removeEventListener`.
pub(crate) const N_EVENT_TARGET_REMOVE_LISTENER: u32 = 889;

/// `EventTarget.prototype.dispatchEvent`.
pub(crate) const N_EVENT_TARGET_DISPATCH_EVENT: u32 = 890;

/// `UIEvent` constructor (UI Events §5.2). Reuses `KIND_DOM_EVENT`; the
/// prototype chain selects the interface. Extra members live in hidden
/// `\0`-prefixed own properties so prototype accessors stay authoritative.
pub(crate) const N_UI_EVENT: u32 = 3100;

/// `MouseEvent` constructor (UI Events §5.3).
pub(crate) const N_MOUSE_EVENT: u32 = 3101;

/// `KeyboardEvent` constructor (UI Events §5.4).
pub(crate) const N_KEYBOARD_EVENT: u32 = 3102;

/// `FocusEvent` constructor (UI Events §5.5).
pub(crate) const N_FOCUS_EVENT: u32 = 3103;

/// `WheelEvent` constructor (UI Events §5.6).
pub(crate) const N_WHEEL_EVENT: u32 = 3104;

/// `CompositionEvent` constructor (UI Events §5.7).
pub(crate) const N_COMPOSITION_EVENT: u32 = 3105;

/// `InputEvent` constructor (UI Events §5.8).
pub(crate) const N_INPUT_EVENT: u32 = 3106;

/// `ErrorEvent` constructor (HTML §7.5.2).
pub(crate) const N_ERROR_EVENT: u32 = 3107;

/// `TouchEvent` constructor (Touch Events §5.1, minimal `touches` surface).
pub(crate) const N_TOUCH_EVENT: u32 = 3108;

/// `TransitionEvent` constructor (CSS Transitions Level 2 §4).
pub(crate) const N_TRANSITION_EVENT: u32 = 3109;

/// `UIEvent.view` getter.
pub(crate) const N_UI_VIEW: u32 = 3110;

/// `UIEvent.detail` getter.
pub(crate) const N_UI_DETAIL: u32 = 3111;

/// `FocusEvent.relatedTarget` getter.
pub(crate) const N_FOCUS_RELATED: u32 = 3112;

/// `MouseEvent.screenX` getter.
pub(crate) const N_MOUSE_SCREEN_X: u32 = 3113;

/// `MouseEvent.screenY` getter.
pub(crate) const N_MOUSE_SCREEN_Y: u32 = 3114;

/// `MouseEvent.clientX` getter.
pub(crate) const N_MOUSE_CLIENT_X: u32 = 3115;

/// `MouseEvent.clientY` getter.
pub(crate) const N_MOUSE_CLIENT_Y: u32 = 3116;

/// `MouseEvent.button` getter.
pub(crate) const N_MOUSE_BUTTON: u32 = 3117;

/// `MouseEvent.buttons` getter.
pub(crate) const N_MOUSE_BUTTONS: u32 = 3118;

/// `MouseEvent.relatedTarget` getter.
pub(crate) const N_MOUSE_RELATED: u32 = 3119;

/// `EventModifierInit.ctrlKey` getter (Mouse/Keyboard).
pub(crate) const N_MOD_CTRL: u32 = 3120;

/// `EventModifierInit.shiftKey` getter.
pub(crate) const N_MOD_SHIFT: u32 = 3121;

/// `EventModifierInit.altKey` getter.
pub(crate) const N_MOD_ALT: u32 = 3122;

/// `EventModifierInit.metaKey` getter.
pub(crate) const N_MOD_META: u32 = 3123;

/// `MouseEvent.getModifierState` / `KeyboardEvent.getModifierState`.
pub(crate) const N_MOD_GET_STATE: u32 = 3124;

/// `KeyboardEvent.key` getter.
pub(crate) const N_KEY_KEY: u32 = 3125;

/// `KeyboardEvent.code` getter.
pub(crate) const N_KEY_CODE: u32 = 3126;

/// `KeyboardEvent.location` getter.
pub(crate) const N_KEY_LOCATION: u32 = 3127;

/// `KeyboardEvent.repeat` getter.
pub(crate) const N_KEY_REPEAT: u32 = 3128;

/// `KeyboardEvent.isComposing` getter.
pub(crate) const N_KEY_COMPOSING: u32 = 3129;

/// `KeyboardEvent.keyCode` getter.
pub(crate) const N_KEY_KEYCODE: u32 = 3130;

/// `KeyboardEvent.charCode` getter.
pub(crate) const N_KEY_CHARCODE: u32 = 3131;

/// `KeyboardEvent.which` getter.
pub(crate) const N_KEY_WHICH: u32 = 3132;

/// `WheelEvent.deltaX` getter.
pub(crate) const N_WHEEL_DELTAX: u32 = 3133;

/// `WheelEvent.deltaY` getter.
pub(crate) const N_WHEEL_DELTAY: u32 = 3134;

/// `WheelEvent.deltaZ` getter.
pub(crate) const N_WHEEL_DELTAZ: u32 = 3135;

/// `WheelEvent.deltaMode` getter.
pub(crate) const N_WHEEL_DELTAMODE: u32 = 3136;

/// `CompositionEvent.data` getter.
pub(crate) const N_COMP_DATA: u32 = 3137;

/// `InputEvent.data` getter.
pub(crate) const N_INPUT_DATA: u32 = 3138;

/// `InputEvent.isComposing` getter.
pub(crate) const N_INPUT_ISCOMPOSING: u32 = 3139;

/// `InputEvent.inputType` getter.
pub(crate) const N_INPUT_TYPE: u32 = 3140;

/// `ErrorEvent.message` getter.
pub(crate) const N_ERR_MESSAGE: u32 = 3141;

/// `ErrorEvent.filename` getter.
pub(crate) const N_ERR_FILENAME: u32 = 3142;

/// `ErrorEvent.lineno` getter.
pub(crate) const N_ERR_LINENO: u32 = 3143;

/// `ErrorEvent.colno` getter.
pub(crate) const N_ERR_COLNO: u32 = 3144;

/// `ErrorEvent.error` getter.
pub(crate) const N_ERR_ERROR: u32 = 3145;

/// `UIEvent.initUIEvent` (legacy).
pub(crate) const N_INIT_UI: u32 = 3146;

/// `MouseEvent.initMouseEvent` (legacy).
pub(crate) const N_INIT_MOUSE: u32 = 3147;

/// `KeyboardEvent.initKeyboardEvent` (legacy).
pub(crate) const N_INIT_KEYBOARD: u32 = 3148;

/// `FocusEvent.initFocusEvent` (legacy).
pub(crate) const N_INIT_FOCUS: u32 = 3149;

/// `CompositionEvent.initCompositionEvent` (legacy).
pub(crate) const N_INIT_COMPOSITION: u32 = 3150;

/// `TransitionEvent.propertyName` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_PROPERTY_NAME: u32 = 3151;

/// `TransitionEvent.elapsedTime` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_ELAPSED_TIME: u32 = 3152;

/// `TransitionEvent.pseudoElement` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_PSEUDO_ELEMENT: u32 = 3153;
pub(crate) const N_DOM_CREATE_PROCESSING_INSTRUCTION: u32 = 3950;

/// `Document.createCDATASection(data)` (WHATWG DOM §4.11).
/// The id block after every range-owned table (Temporal owns 4096 up to its
/// table length), so a new DOM member cannot land inside another module's `owns`.
pub(crate) const N_DOM_CREATE_CDATA_SECTION: u32 = 5000;

/// `Text.wholeText` getter (WHATWG DOM §4.11).
pub(crate) const N_DOM_WHOLE_TEXT: u32 = 5001;

/// `new MessageEvent(type, init)` (WHATWG HTML §7.3.2).
pub(crate) const N_DOM_MESSAGE_EVENT: u32 = 5002;

/// `MessageEvent.data` getter (WHATWG HTML §7.3.2).
pub(crate) const N_DOM_MESSAGE_DATA: u32 = 5003;

/// `Selection.extend(node, offset)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_EXTEND: u32 = 5004;

/// `Selection.containsNode(node, allowPartialContainment)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_CONTAINS_NODE: u32 = 5005;

/// `Selection.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_SET_BASE_AND_EXTENT: u32 = 5006;

/// `Selection.modify(alter, direction, granularity)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_MODIFY: u32 = 5007;

/// `Selection.getComposedRanges(options)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_GET_COMPOSED_RANGES: u32 = 5008;
pub(crate) const N_DOM_PI_TARGET: u32 = 3951;
pub(crate) const N_DOM_SET_HTML_UNSAFE: u32 = 3952;
pub(crate) const N_DOM_PARSE_HTML_UNSAFE: u32 = 3953;
pub(crate) const N_DOM_HYPERLINK_HREF: u32 = 3954;
pub(crate) const N_DOM_HYPERLINK_HREF_SET: u32 = 3955;
pub(crate) const N_DOM_ANCHOR_ORIGIN: u32 = 4056;
pub(crate) const N_DOM_ANCHOR_PROTOCOL: u32 = 4057;
pub(crate) const N_DOM_ANCHOR_PROTOCOL_SET: u32 = 4058;
pub(crate) const N_DOM_ANCHOR_USERNAME: u32 = 4059;
pub(crate) const N_DOM_ANCHOR_USERNAME_SET: u32 = 4060;
pub(crate) const N_DOM_ANCHOR_PASSWORD: u32 = 4061;
pub(crate) const N_DOM_ANCHOR_PASSWORD_SET: u32 = 4062;
pub(crate) const N_DOM_ANCHOR_HOST: u32 = 4063;
pub(crate) const N_DOM_ANCHOR_HOST_SET: u32 = 4064;
pub(crate) const N_DOM_ANCHOR_HOSTNAME: u32 = 4065;
pub(crate) const N_DOM_ANCHOR_HOSTNAME_SET: u32 = 4066;
pub(crate) const N_DOM_ANCHOR_PORT: u32 = 4067;
pub(crate) const N_DOM_ANCHOR_PORT_SET: u32 = 4068;
pub(crate) const N_DOM_ANCHOR_PATHNAME: u32 = 4069;
pub(crate) const N_DOM_ANCHOR_PATHNAME_SET: u32 = 4070;
pub(crate) const N_DOM_ANCHOR_SEARCH: u32 = 4071;
pub(crate) const N_DOM_ANCHOR_SEARCH_SET: u32 = 4072;
pub(crate) const N_DOM_ANCHOR_HASH: u32 = 4073;
pub(crate) const N_DOM_ANCHOR_HASH_SET: u32 = 4074;
pub(crate) const N_DOM_ANCHOR_TO_STRING: u32 = 4075;

const _: () = assert!(
    N_DOM_ANCHOR_ORIGIN > N_DOM_SCROLL_LEFT_SET
        && N_DOM_ANCHOR_TO_STRING < crate::temporal::N_DATE_TO_TEMPORAL_INSTANT
);

pub(crate) const N_ANIMATION_EVENT: u32 = 3956;
pub(crate) const N_ANIM_EVENT_NAME: u32 = 3957;
pub(crate) const N_ANIM_EVENT_ELAPSED: u32 = 3958;
pub(crate) const N_ANIM_EVENT_PSEUDO: u32 = 3959;
pub(crate) const N_WINDOW_EVENT_GET: u32 = 3960;
pub(crate) const N_WINDOW_EVENT_SET: u32 = 3961;
pub(crate) const N_FILE_READER_CTOR: u32 = 3962;

/// `AbortController` constructor (WHATWG DOM §3.2.1).
pub(crate) const N_ABORT_CONTROLLER_CTOR: u32 = 850;

/// `AbortController.prototype.signal` getter.
pub(crate) const N_ABORT_CONTROLLER_SIGNAL: u32 = 851;

/// `AbortController.prototype.abort(reason)`.
pub(crate) const N_ABORT_CONTROLLER_ABORT: u32 = 852;

/// `AbortSignal` throws `Illegal constructor` when called or constructed.
pub(crate) const N_ABORT_SIGNAL_ILLEGAL_CTOR: u32 = 853;

/// `AbortSignal.prototype.aborted` getter.
pub(crate) const N_ABORT_SIGNAL_ABORTED: u32 = 854;

/// `AbortSignal.prototype.reason` getter.
pub(crate) const N_ABORT_SIGNAL_REASON: u32 = 855;

/// `AbortSignal.prototype.throwIfAborted`.
pub(crate) const N_ABORT_SIGNAL_THROW_IF_ABORTED: u32 = 856;

/// `AbortSignal.prototype.onabort` getter.
pub(crate) const N_ABORT_SIGNAL_ONABORT: u32 = 857;

/// `AbortSignal.prototype.onabort` setter.
pub(crate) const N_ABORT_SIGNAL_ONABORT_SET: u32 = 858;

/// `AbortSignal.abort(reason)`.
pub(crate) const N_ABORT_SIGNAL_ABORT_STATIC: u32 = 859;

/// `AbortSignal.any(signals)`.
pub(crate) const N_ABORT_SIGNAL_ANY: u32 = 872;

/// `AbortSignal.prototype.addEventListener`.
pub(crate) const N_ABORT_ADD_LISTENER: u32 = 873;

/// `AbortSignal.prototype.removeEventListener`.
pub(crate) const N_ABORT_REMOVE_LISTENER: u32 = 874;

/// `AbortSignal.prototype.dispatchEvent`.
pub(crate) const N_ABORT_DISPATCH_EVENT: u32 = 882;

/// `AbortSignal.timeout(milliseconds)` (WHATWG DOM §3.3.5).
pub(crate) const N_ABORT_SIGNAL_TIMEOUT: u32 = 2930;

/// Internal timer callback for `AbortSignal.timeout`.
pub(crate) const N_ABORT_TIMEOUT_FIRE: u32 = 2931;

/// Internal `addEventListener` `signal`-option abort listener.
pub(crate) const N_ABORT_SIGNAL_OPTION_FIRED: u32 = 2932;

/// `DOMException` constructor (WHATWG Web IDL §4.4).
pub(crate) const N_DOM_EXCEPTION: u32 = 2933;

/// `DOMException.prototype.name`.
pub(crate) const N_DOM_EXCEPTION_NAME: u32 = 2934;

/// `DOMException.prototype.message`.
pub(crate) const N_DOM_EXCEPTION_MESSAGE: u32 = 2935;

/// `DOMException.prototype.code`.
pub(crate) const N_DOM_EXCEPTION_CODE: u32 = 2936;
pub(crate) const N_OBJ_DEFINE_PROPERTIES: u32 = 251;
pub(crate) const N_OBJ_ENTRIES: u32 = 252;
pub(crate) const N_OBJ_VALUES: u32 = 253;
pub(crate) const N_OBJ_GET_OWN_DESCS: u32 = 254;
pub(crate) const N_OBJ_IS: u32 = 255;
pub(crate) const N_ASYNC_RESUME_FULFILL: u32 = 269;
pub(crate) const N_ASYNC_RESUME_REJECT: u32 = 270;

/// Fulfillment reaction of an async module body (ECMA-262 §16.2.1.6.1.3.2).
pub(crate) const N_MODULE_EVAL_FULFILLED: u32 = 860;

/// Rejection reaction of an async module body.
pub(crate) const N_MODULE_EVAL_REJECTED: u32 = 861;

/// `%AbstractModuleSource%` throws whether it is called or constructed.
pub(crate) const N_ABSTRACT_MODULE_SOURCE: u32 = 862;

/// `get %AbstractModuleSource%.prototype [ @@toStringTag ]`.
pub(crate) const N_MODULE_SOURCE_TAG: u32 = 863;
pub(crate) const N_ASYNC_FUNCTION: u32 = 271;
pub(crate) const N_GEN_FUNCTION: u32 = 360;
pub(crate) const N_ASYNC_GEN_FUNCTION: u32 = 361;
pub(crate) const N_AGEN_NEXT: u32 = 362;
pub(crate) const N_AGEN_RETURN: u32 = 363;
pub(crate) const N_AGEN_THROW: u32 = 364;
pub(crate) const N_AGEN_YIELD_FULFILL: u32 = 365;
pub(crate) const N_AGEN_YIELD_REJECT: u32 = 366;
pub(crate) const N_AGEN_RETURN_FULFILL: u32 = 505;
pub(crate) const N_AGEN_RETURN_DRIVE_FULFILL: u32 = 506;
pub(crate) const N_AGEN_RETURN_DRIVE_REJECT: u32 = 507;
pub(crate) const N_DISP_STACK: u32 = 508;
pub(crate) const N_DISP_USE: u32 = 509;
pub(crate) const N_DISP_ADOPT: u32 = 510;
pub(crate) const N_DISP_DEFER: u32 = 511;
pub(crate) const N_DISP_MOVE: u32 = 512;
pub(crate) const N_DISP_DISPOSE: u32 = 513;
pub(crate) const N_DISP_DISPOSED: u32 = 514;
pub(crate) const N_ADISP_STACK: u32 = 527;
pub(crate) const N_ADISP_USE: u32 = 528;
pub(crate) const N_ADISP_ADOPT: u32 = 529;
pub(crate) const N_ADISP_DEFER: u32 = 530;
pub(crate) const N_ADISP_MOVE: u32 = 531;
pub(crate) const N_ADISP_DISPOSE: u32 = 532;
pub(crate) const N_ADISP_DISPOSED: u32 = 533;
pub(crate) const N_ADISP_STEP_FULFILL: u32 = 534;
pub(crate) const N_ADISP_STEP_REJECT: u32 = 535;

/// Rejection half of an async `using` disposal await: the failure merges
/// into the finally frame's pending completion through SuppressedError
/// chaining instead of raising over it (ECMA-262 §7.4.7 step 4.a).
pub(crate) const N_DISPOSE_AWAIT_REJECT: u32 = 536;

/// Continuation pair for the awaited `return`-completion value of async
/// delegation when the inner iterator has no `return` method.
pub(crate) const N_AGEN_DELEGATE_RETURN_FULFILL: u32 = 537;
pub(crate) const N_AGEN_DELEGATE_RETURN_REJECT: u32 = 538;

/// Continuation pair for the awaited close result of the `yield*` throw path
/// before the mandated TypeError.
pub(crate) const N_AGEN_THROW_CLOSE_FULFILL: u32 = 539;
pub(crate) const N_AGEN_THROW_CLOSE_REJECT: u32 = 540;

/// Rejection continuation for a delegated value promise that must close the
/// sync iterator first (`yield*` over a sync iterable, next/throw completions).
pub(crate) const N_AGEN_DELEGATE_YIELD_REJECT: u32 = 541;

/// Hidden root of the realm's single local-storage object.
pub(crate) const WEB_STORAGE_LOCAL_ROOT: &str = "web.storage.local";

/// Hidden root of the realm's single session-storage object.
pub(crate) const WEB_STORAGE_SESSION_ROOT: &str = "web.storage.session";

/// Hidden root of `URL.prototype` (WHATWG URL §6.1).
pub(crate) const URL_PROTO_ROOT: &str = "web.url.proto";

/// Hidden root of `URLSearchParams.prototype` (WHATWG URL §6.2).
pub(crate) const URL_SEARCH_PARAMS_PROTO_ROOT: &str = "web.url.searchParams.proto";

/// Hidden root of the embedder base URL string; empty when the realm has none.
pub(crate) const URL_BASE_ROOT: &str = "web.url.base";

/// Hidden root of the realm's single `performance` object (WHATWG HTML §8.6).
pub(crate) const PERF_OBJECT_ROOT: &str = "web.perf.object";

/// Hidden root of the realm's `[SameObject]` `performance.timing` object.
pub(crate) const PERF_TIMING_ROOT: &str = "web.perf.timing";

/// Hidden root holding the most recent `queueMicrotask` callback exception,
/// mirroring `web.dom.lastError` for listener exceptions.
pub(crate) const PERF_LAST_ERROR_ROOT: &str = "web.perf.lastError";

/// Hidden root of the `console` counter table (Console Standard §2.4).
pub(crate) const CONSOLE_COUNTERS_ROOT: &str = "web.console.counters";

/// Hidden root of the `console` timer table (Console Standard §2.6).
pub(crate) const CONSOLE_TIMERS_ROOT: &str = "web.console.timers";

/// Hidden root of the realm's `document` wrapper.
pub(crate) const DOM_DOCUMENT_ROOT: &str = "web.dom.document";

/// Hidden root of the handle-to-wrapper cache.
pub(crate) const DOM_CACHE_ROOT: &str = "web.dom.cache";

/// Hidden root of `Node.prototype`-shaped wrappers.
pub(crate) const DOM_NODE_PROTO_ROOT: &str = "web.dom.node.proto";

/// Hidden root of `Element.prototype`-shaped wrappers.
pub(crate) const DOM_ELEMENT_PROTO_ROOT: &str = "web.dom.element.proto";

/// Hidden root of `HTMLElement.prototype`-shaped wrappers (WHATWG HTML §4.4).
pub(crate) const DOM_HTML_ELEMENT_PROTO_ROOT: &str = "web.dom.htmlElement.proto";

/// Hidden root of `HTMLDivElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_DIV_PROTO_ROOT: &str = "web.dom.htmlDivElement.proto";

/// Hidden root of `HTMLSpanElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_SPAN_PROTO_ROOT: &str = "web.dom.htmlSpanElement.proto";

/// Hidden root of `HTMLUnknownElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_UNKNOWN_PROTO_ROOT: &str = "web.dom.htmlUnknownElement.proto";

/// Hidden root of `CharacterData.prototype`-shaped wrappers (WHATWG DOM §4.10).
pub(crate) const DOM_CHARACTER_DATA_PROTO_ROOT: &str = "web.dom.characterData.proto";

/// Hidden root of `DOMRectList.prototype` (Geometry Interfaces §4).
pub(crate) const DOM_RECT_LIST_PROTO_ROOT: &str = "web.dom.rectList.proto";

/// Hidden root of `NodeList.prototype` (WHATWG DOM §4.8).
pub(crate) const DOM_NODE_LIST_PROTO_ROOT: &str = "web.dom.nodeList.proto";

/// Hidden root of `HTMLCollection.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_HTML_COLLECTION_PROTO_ROOT: &str = "web.dom.htmlCollection.proto";

/// Hidden root of `HTMLOptionsCollection.prototype` (WHATWG HTML §4.10.7).
pub(crate) const DOM_HTML_OPTIONS_COLLECTION_PROTO_ROOT: &str =
    "web.dom.htmlOptionsCollection.proto";

/// Hidden root of `HTMLAllCollection.prototype` (WHATWG HTML §4.2.1).
pub(crate) const DOM_HTML_ALL_COLLECTION_PROTO_ROOT: &str = "web.dom.htmlAllCollection.proto";

/// Hidden root of `RadioNodeList.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_RADIO_NODE_LIST_PROTO_ROOT: &str = "web.dom.radioNodeList.proto";

/// Hidden root of `DOMStringList.prototype` (WHATWG HTML §2.7).
pub(crate) const DOM_STRING_LIST_PROTO_ROOT: &str = "web.dom.domStringList.proto";

/// Hidden root of `HTMLFormElement.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_HTML_FORM_PROTO_ROOT: &str = "web.dom.htmlFormElement.proto";

/// Hidden root of `HTMLFormControlsCollection.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_HTML_FORM_CONTROLS_PROTO_ROOT: &str =
    "web.dom.htmlFormControlsCollection.proto";

/// Hidden root of `HTMLInputElement.prototype` (WHATWG HTML §4.10.5).
pub(crate) const DOM_HTML_INPUT_PROTO_ROOT: &str = "web.dom.htmlInputElement.proto";

/// Hidden root of `HTMLTextAreaElement.prototype` (WHATWG HTML §4.10.9).
pub(crate) const DOM_HTML_TEXTAREA_PROTO_ROOT: &str = "web.dom.htmlTextAreaElement.proto";

/// Hidden root of `HTMLSelectElement.prototype` (WHATWG HTML §4.10.7).
pub(crate) const DOM_HTML_SELECT_PROTO_ROOT: &str = "web.dom.htmlSelectElement.proto";

/// Hidden root of `HTMLOptionElement.prototype` (WHATWG HTML §4.10.10).
pub(crate) const DOM_HTML_OPTION_PROTO_ROOT: &str = "web.dom.htmlOptionElement.proto";

/// Hidden root of `HTMLButtonElement.prototype` (WHATWG HTML §4.10.6).
pub(crate) const DOM_HTML_BUTTON_PROTO_ROOT: &str = "web.dom.htmlButtonElement.proto";

/// Hidden root of `HTMLFieldSetElement.prototype` (WHATWG HTML §4.10.15).
pub(crate) const DOM_HTML_FIELDSET_PROTO_ROOT: &str = "web.dom.htmlFieldSetElement.proto";

/// Hidden root of `FormData.prototype` (WHATWG XHR §5.1).
pub(crate) const DOM_FORM_DATA_PROTO_ROOT: &str = "web.dom.formData.proto";

/// Hidden root of `Attr.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_ATTR_PROTO_ROOT: &str = "web.dom.attr.proto";

/// Hidden root of `NamedNodeMap.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_NAMED_NODE_MAP_PROTO_ROOT: &str = "web.dom.namedNodeMap.proto";

/// Hidden root of `DOMStringMap.prototype` (WHATWG HTML §3.2.6.5).
pub(crate) const DOM_STRING_MAP_PROTO_ROOT: &str = "web.dom.stringMap.proto";

/// Hidden root of `CSSStyleDeclaration.prototype` (CSSOM §2.1).
pub(crate) const DOM_STYLE_PROTO_ROOT: &str = "web.dom.cssStyleDeclaration.proto";

/// Hidden root of `Text.prototype`-shaped wrappers.
pub(crate) const DOM_TEXT_PROTO_ROOT: &str = "web.dom.text.proto";

/// Hidden root of `Document.prototype`-shaped wrappers.
pub(crate) const DOM_DOCUMENT_PROTO_ROOT: &str = "web.dom.document.proto";

/// Hidden root of `DocumentFragment.prototype`-shaped wrappers.
pub(crate) const DOM_FRAGMENT_PROTO_ROOT: &str = "web.dom.fragment.proto";

/// Hidden root of `ShadowRoot.prototype`-shaped wrappers (WHATWG DOM §4.8).
pub(crate) const DOM_SHADOW_ROOT_PROTO_ROOT: &str = "web.dom.shadowRoot.proto";
pub(crate) const DOM_STYLE_SHEET_LIST_PROTO_ROOT: &str = "web.dom.styleSheetList.proto";
pub(crate) const DOM_STYLE_SHEET_PROTO_ROOT: &str = "web.dom.cssStyleSheet.proto";

/// Hidden root of `Comment.prototype`-shaped wrappers.
pub(crate) const DOM_COMMENT_PROTO_ROOT: &str = "web.dom.comment.proto";

/// Hidden root of `DocumentType.prototype`-shaped wrappers.
pub(crate) const DOM_DOCTYPE_PROTO_ROOT: &str = "web.dom.doctype.proto";

/// Hidden root of `DOMTokenList.prototype` (WHATWG DOM §7.1).
pub(crate) const DOM_TOKEN_LIST_PROTO_ROOT: &str = "web.dom.tokenList.proto";

/// Hidden handle-keyed cache of one `DOMTokenList` per element.
pub(crate) const DOM_TOKEN_LIST_CACHE_ROOT: &str = "web.dom.tokenList.cache";

/// Hidden root of `DOMImplementation.prototype` (WHATWG DOM §4.7).
pub(crate) const DOM_IMPLEMENTATION_PROTO_ROOT: &str = "web.dom.implementation.proto";

/// Hidden root of `NodeIterator.prototype` (WHATWG DOM §6.1).
pub(crate) const DOM_NODE_ITERATOR_PROTO_ROOT: &str = "web.dom.nodeIterator.proto";

/// Hidden root of the realm document's single `DOMImplementation` object.
pub(crate) const DOM_IMPLEMENTATION_ROOT: &str = "web.dom.implementation";

/// Hidden root of `MutationObserver.prototype` (WHATWG DOM §4.3).
pub(crate) const DOM_MUTATION_OBSERVER_PROTO_ROOT: &str = "web.dom.mutationObserver.proto";

/// Hidden root of `MutationRecord.prototype` (WHATWG DOM §4.3.3).
pub(crate) const DOM_MUTATION_RECORD_PROTO_ROOT: &str = "web.dom.mutationRecord.proto";

/// Hidden root of the creation-ordered array of live `MutationObserver` objects.
pub(crate) const DOM_OBSERVERS_ROOT: &str = "web.dom.observers";

/// `Range.prototype` (WHATWG DOM §5.6).
pub(crate) const DOM_RANGE_PROTO_ROOT: &str = "web.dom.range.proto";

/// Per-live-range wrapper cache, keyed by the packed range handle.
pub(crate) const DOM_RANGE_CACHE_ROOT: &str = "web.dom.range.cache";

/// `StaticRange.prototype` (WHATWG DOM §5.7).
pub(crate) const DOM_STATIC_RANGE_PROTO_ROOT: &str = "web.dom.staticRange.proto";

/// Hidden root of `DOMParser.prototype` (WHATWG DOM Parsing §3).
pub(crate) const DOM_PARSER_PROTO_ROOT: &str = "web.dom.parser.proto";

/// Hidden root of the `Event.prototype` object.
pub(crate) const DOM_EVENT_PROTO_ROOT: &str = "web.dom.event.proto";

/// Hidden root of the `CustomEvent.prototype` object.
pub(crate) const DOM_CUSTOM_EVENT_PROTO_ROOT: &str = "web.dom.customEvent.proto";

/// Hidden root of the `UIEvent.prototype` object (UI Events §5.2).
pub(crate) const DOM_UI_EVENT_PROTO_ROOT: &str = "web.dom.uiEvent.proto";

/// Hidden root of the `FocusEvent.prototype` object (UI Events §5.5).
pub(crate) const DOM_FOCUS_EVENT_PROTO_ROOT: &str = "web.dom.focusEvent.proto";

/// Hidden root of the `MouseEvent.prototype` object (UI Events §5.3).
pub(crate) const DOM_MOUSE_EVENT_PROTO_ROOT: &str = "web.dom.mouseEvent.proto";

/// Hidden root of the `WheelEvent.prototype` object (UI Events §5.6).
pub(crate) const DOM_WHEEL_EVENT_PROTO_ROOT: &str = "web.dom.wheelEvent.proto";

/// Hidden root of the `KeyboardEvent.prototype` object (UI Events §5.4).
pub(crate) const DOM_KEYBOARD_EVENT_PROTO_ROOT: &str = "web.dom.keyboardEvent.proto";

/// Hidden root of the `CompositionEvent.prototype` object (UI Events §5.7).
pub(crate) const DOM_COMPOSITION_EVENT_PROTO_ROOT: &str = "web.dom.compositionEvent.proto";

/// Hidden root of the `InputEvent.prototype` object (UI Events §5.8).
pub(crate) const DOM_INPUT_EVENT_PROTO_ROOT: &str = "web.dom.inputEvent.proto";

/// Hidden root of the `ErrorEvent.prototype` object (HTML §7.5.2).
pub(crate) const DOM_ERROR_EVENT_PROTO_ROOT: &str = "web.dom.errorEvent.proto";

/// Hidden root of the `TouchEvent.prototype` object (Touch Events §5.1).
pub(crate) const DOM_TOUCH_EVENT_PROTO_ROOT: &str = "web.dom.touchEvent.proto";

/// Hidden root of the `TransitionEvent.prototype` object (CSS Transitions
/// Level 2 §4).
pub(crate) const DOM_TRANSITION_EVENT_PROTO_ROOT: &str = "web.dom.transitionEvent.proto";
pub(crate) const DOM_PI_PROTO_ROOT: &str = "web.dom.processingInstruction.proto";
pub(crate) const DOM_ANIMATION_EVENT_PROTO_ROOT: &str = "web.dom.animationEvent.proto";

/// Hidden root of the `BeforeUnloadEvent.prototype` object (HTML §7.5.1, legacy
/// `createEvent` alias).
pub(crate) const DOM_BEFORE_UNLOAD_PROTO_ROOT: &str = "web.dom.beforeUnload.proto";

/// Hidden root of the `DragEvent.prototype` object (HTML drag-and-drop, legacy
/// `createEvent` alias over `MouseEvent`).
pub(crate) const DOM_DRAG_EVENT_PROTO_ROOT: &str = "web.dom.dragEvent.proto";

/// Hidden root of the `HashChangeEvent.prototype` object (HTML §7.5.3, legacy
/// `createEvent` alias).
pub(crate) const DOM_HASH_CHANGE_PROTO_ROOT: &str = "web.dom.hashChange.proto";

/// Hidden root of `HTMLImageElement.prototype` registered under its interface name.
pub(crate) const DOM_HTML_IMAGE_PROTO_ROOT: &str = "HTMLImageElement";

/// Hidden root of the `MessageEvent.prototype` object (HTML §9.4, legacy
/// `createEvent` alias).
pub(crate) const DOM_MESSAGE_EVENT_PROTO_ROOT: &str = "web.dom.messageEvent.proto";

/// Hidden root of the `XMLDocument.prototype` object (WHATWG DOM §4.5,
/// `createDocument` results). Inherits `Document.prototype`.
pub(crate) const DOM_XML_DOCUMENT_PROTO_ROOT: &str = "web.dom.xmlDocument.proto";

/// Hidden root of the legacy `StorageEvent` alias prototype (WHATWG HTML
/// §12.2.4, `createEvent` table). The storage data lives in `ae-runtime`, so
/// the alias carries no extra members.
pub(crate) const DOM_STORAGE_EVENT_PROTO_ROOT: &str = "web.dom.storageEvent.proto";

/// Hidden root of the `TextEvent.prototype` object (legacy `createEvent` alias
/// over `UIEvent`).
pub(crate) const DOM_TEXT_EVENT_PROTO_ROOT: &str = "web.dom.textEvent.proto";

/// Hidden root of the `DeviceMotionEvent.prototype` object (legacy
/// `createEvent` alias).
pub(crate) const DOM_DEVICE_MOTION_PROTO_ROOT: &str = "web.dom.deviceMotion.proto";

/// Hidden root of the `DeviceOrientationEvent.prototype` object (legacy
/// `createEvent` alias).
pub(crate) const DOM_DEVICE_ORIENTATION_PROTO_ROOT: &str = "web.dom.deviceOrientation.proto";

/// Named root of `EventTarget.prototype` (WHATWG DOM §2.7).
pub(crate) const DOM_EVENT_TARGET_PROTO_ROOT: &str = "web.dom.eventTarget.proto";

/// Hidden root of the `DOMException.prototype` object (WHATWG Web IDL §4.4).
pub(crate) const DOM_EXCEPTION_PROTO_ROOT: &str = "web.dom.exception.proto";

/// Legacy `DOMException` names and codes (WHATWG Web IDL §4.4).
///
/// The `code` getter reads this table; a name that is not listed (including
/// the names with no table entry such as `DOMStringSizeError`) answers `0`.
pub(crate) const DOM_EXCEPTION_LEGACY_CODES: [(&str, u16); 22] = [
    ("IndexSizeError", 1),
    ("HierarchyRequestError", 3),
    ("WrongDocumentError", 4),
    ("InvalidCharacterError", 5),
    ("NoModificationAllowedError", 7),
    ("NotFoundError", 8),
    ("NotSupportedError", 9),
    ("InUseAttributeError", 10),
    ("InvalidStateError", 11),
    ("SyntaxError", 12),
    ("InvalidModificationError", 13),
    ("NamespaceError", 14),
    ("InvalidAccessError", 15),
    ("TypeMismatchError", 17),
    ("SecurityError", 18),
    ("NetworkError", 19),
    ("AbortError", 20),
    ("URLMismatchError", 21),
    ("QuotaExceededError", 22),
    ("TimeoutError", 23),
    ("InvalidNodeTypeError", 24),
    ("DataCloneError", 25),
];

/// The 25 legacy constants installed on both `DOMException` and
/// `DOMException.prototype` (WHATWG Web IDL §4.4).
pub(crate) const DOM_EXCEPTION_CONSTANTS: [(&str, u16); 25] = [
    ("INDEX_SIZE_ERR", 1),
    ("DOMSTRING_SIZE_ERR", 2),
    ("HIERARCHY_REQUEST_ERR", 3),
    ("WRONG_DOCUMENT_ERR", 4),
    ("INVALID_CHARACTER_ERR", 5),
    ("NO_DATA_ALLOWED_ERR", 6),
    ("NO_MODIFICATION_ALLOWED_ERR", 7),
    ("NOT_FOUND_ERR", 8),
    ("NOT_SUPPORTED_ERR", 9),
    ("INUSE_ATTRIBUTE_ERR", 10),
    ("INVALID_STATE_ERR", 11),
    ("SYNTAX_ERR", 12),
    ("INVALID_MODIFICATION_ERR", 13),
    ("NAMESPACE_ERR", 14),
    ("INVALID_ACCESS_ERR", 15),
    ("VALIDATION_ERR", 16),
    ("TYPE_MISMATCH_ERR", 17),
    ("SECURITY_ERR", 18),
    ("NETWORK_ERR", 19),
    ("ABORT_ERR", 20),
    ("URL_MISMATCH_ERR", 21),
    ("QUOTA_EXCEEDED_ERR", 22),
    ("TIMEOUT_ERR", 23),
    ("INVALID_NODE_TYPE_ERR", 24),
    ("DATA_CLONE_ERR", 25),
];

/// Hidden root of `TreeWalker.prototype` (WHATWG DOM §6.2).
pub(crate) const DOM_TREE_WALKER_PROTO_ROOT: &str = "web.dom.treeWalker.proto";

/// Hidden root of the event listener registry (one record array per listener).
pub(crate) const DOM_LISTENERS_ROOT: &str = "web.dom.listeners";

/// Hidden root holding the most recent listener exception as one-element array.
pub(crate) const DOM_LAST_ERROR_ROOT: &str = "web.dom.lastError";

/// Hidden root of the click-in-progress flags, keyed by element handle.
pub(crate) const DOM_CLICK_IN_PROGRESS_ROOT: &str = "web.dom.clickInProgress";

/// Hidden root of the compiled event handler content attributes (WHATWG HTML
/// §8.1.8.1), keyed by `h<handle>:<type>`; each entry is an object with the
/// attribute `source` it was compiled from and the `handler` function (or
/// `null` when the body does not parse), so a dispatch can tell whether the
/// compiled function still matches the attribute the host reports.
pub(crate) const DOM_EVENT_HANDLER_ROOT: &str = "web.dom.eventHandlers";

/// Hidden root of the `Window` animation-frame callback registry.
///
/// Spec: WHATWG HTML, "Animation frames". The registry belongs to the realm
/// global, not to the document, so it exists before `install_dom`.
pub(crate) const ANIMATION_FRAME_ROOT: &str = "web.animation.frames";

pub(crate) fn is_buffer_native(id: u32) -> bool {
    id == N_AB_TRANSFER_IMMUTABLE
        || id == N_AB_IMMUTABLE
        || id == N_AB_SLICE_IMMUTABLE
        || id == N_TA_TAG_GET
        || (N_ARRAY_BUFFER..=N_DV_SET).contains(&id)
        || (N_SAB_CTOR..=N_ATOMICS_PAUSE).contains(&id)
        || id == N_SAB_MAX_BYTE_LENGTH
        || id == N_SAB_GROWABLE
        || id == N_ATOMICS_WAIT_ASYNC
        || (N_TA_KEYS..=N_TA_WITH).contains(&id)
        || id == N_TA_ABSTRACT
        || id == N_TA_LOCALE_STR
        || id == N_RE_G_FLAGS
        || id == N_RE_G_SOURCE
        || id == N_RE_G_GLOBAL
        || id == N_RE_G_IGNORECASE
        || id == N_RE_G_MULTILINE
        || id == N_RE_G_STICKY
        || id == N_RE_G_UNICODE
        || id == N_RE_G_UNICODESETS
        || id == N_RE_G_DOTALL
        || id == N_RE_G_HASINDICES
        || id == N_RE_SYM_MATCH
        || id == N_RE_SYM_SEARCH
        || id == N_STR_MATCH
        || id == N_STR_SEARCH
        || id == N_RE_SYM_REPLACE
        || id == N_RE_SYM_SPLIT
        || id == N_RE_SYM_MATCHALL
        || id == N_STR_MATCHALL
        || id == N_262_DETACH
}

/// Hidden array of canonical cells for symbol WeakMap keys.
pub(crate) const WEAK_SYMBOL_KEYS: &str = "weak.symbol.keys";
pub(crate) const N_ITER_NEXT: u32 = 59;
pub(crate) const N_STR_CHAR_AT: u32 = 60;
pub(crate) const N_STR_CHAR_CODE_AT: u32 = 61;
pub(crate) const N_STR_SLICE: u32 = 62;
pub(crate) const N_STR_SUBSTRING: u32 = 63;
pub(crate) const N_STR_SUBSTR: u32 = 64;
pub(crate) const N_STR_INDEX_OF: u32 = 65;
pub(crate) const N_STR_INCLUDES: u32 = 66;
pub(crate) const N_STR_SPLIT: u32 = 67;
pub(crate) const N_STR_LOWER: u32 = 68;
pub(crate) const N_STR_UPPER: u32 = 69;
pub(crate) const N_STR_LOCALE_LOWER: u32 = 845;
pub(crate) const N_STR_LOCALE_UPPER: u32 = 846;
pub(crate) const N_STR_TRIM: u32 = 70;
pub(crate) const N_STR_REPLACE: u32 = 71;
pub(crate) const N_STR_STARTS: u32 = 72;
pub(crate) const N_STR_ENDS: u32 = 73;
pub(crate) const N_STR_TO_STRING: u32 = 74;
pub(crate) const N_STR_VALUE_OF: u32 = 75;
pub(crate) const N_NUM_TO_STRING: u32 = 76;
pub(crate) const N_NUM_VALUE_OF: u32 = 77;
pub(crate) const N_BOOL_TO_STRING: u32 = 78;
pub(crate) const N_BOOL_VALUE_OF: u32 = 79;
pub(crate) const N_RE_TEST: u32 = 80;
pub(crate) const N_RE_EXEC: u32 = 81;
pub(crate) const N_RE_TO_STRING: u32 = 82;
pub(crate) const N_RE_COMPILE: u32 = 524;
pub(crate) const N_MATH_ABS: u32 = 83;
pub(crate) const N_MATH_FLOOR: u32 = 84;
pub(crate) const N_MATH_CEIL: u32 = 85;
pub(crate) const N_MATH_ROUND: u32 = 86;
pub(crate) const N_MATH_MIN: u32 = 87;
pub(crate) const N_MATH_MAX: u32 = 88;
pub(crate) const N_MATH_POW: u32 = 89;
pub(crate) const N_MATH_SQRT: u32 = 90;
pub(crate) const N_MATH_RANDOM: u32 = 91;
pub(crate) const N_MATH_SIN: u32 = 408;
pub(crate) const N_MATH_COS: u32 = 409;
pub(crate) const N_MATH_TAN: u32 = 410;
pub(crate) const N_MATH_ASIN: u32 = 411;
pub(crate) const N_MATH_ACOS: u32 = 412;
pub(crate) const N_MATH_ATAN: u32 = 413;
pub(crate) const N_MATH_ATAN2: u32 = 414;
pub(crate) const N_MATH_EXP: u32 = 415;
pub(crate) const N_MATH_LOG: u32 = 416;
pub(crate) const N_MATH_LOG2: u32 = 417;
pub(crate) const N_MATH_LOG10: u32 = 418;
pub(crate) const N_MATH_LOG1P: u32 = 419;
pub(crate) const N_MATH_EXPM1: u32 = 420;
pub(crate) const N_MATH_CBRT: u32 = 421;
pub(crate) const N_MATH_HYPOT: u32 = 422;
pub(crate) const N_MATH_SIGN: u32 = 423;
pub(crate) const N_MATH_TRUNC: u32 = 424;
pub(crate) const N_MATH_CLZ32: u32 = 425;
pub(crate) const N_MATH_IMUL: u32 = 426;
pub(crate) const N_MATH_FROUND: u32 = 427;
pub(crate) const N_MATH_SINH: u32 = 428;
pub(crate) const N_MATH_COSH: u32 = 429;
pub(crate) const N_MATH_TANH: u32 = 430;
pub(crate) const N_MATH_ASINH: u32 = 431;
pub(crate) const N_MATH_ACOSH: u32 = 432;
pub(crate) const N_MATH_ATANH: u32 = 433;
pub(crate) const N_OBJ_GROUP_BY: u32 = 434;
pub(crate) const N_MAP_GROUP_BY: u32 = 435;
pub(crate) const N_REGEXP_ESCAPE: u32 = 436;
pub(crate) const N_U8_FROM_BASE64: u32 = 437;
pub(crate) const N_U8_FROM_HEX: u32 = 438;
pub(crate) const N_U8_TO_BASE64: u32 = 439;
pub(crate) const N_U8_TO_HEX: u32 = 440;
pub(crate) const N_U8_SET_FROM_BASE64: u32 = 441;
pub(crate) const N_U8_SET_FROM_HEX: u32 = 442;
pub(crate) const N_ARRAY_FROM_ASYNC: u32 = 443;
pub(crate) const N_FA_STEP: u32 = 444;
pub(crate) const N_FA_RESULT: u32 = 445;
pub(crate) const N_FA_VALUE: u32 = 446;
pub(crate) const N_FA_MAPPED: u32 = 447;
pub(crate) const N_FA_REJECT: u32 = 448;
pub(crate) const N_OBJ_FROM_ENTRIES: u32 = 449;
pub(crate) const N_ERROR_IS_ERROR: u32 = 450;
pub(crate) const N_STR_IS_WELL_FORMED: u32 = 451;
pub(crate) const N_STR_TO_WELL_FORMED: u32 = 452;
pub(crate) const N_STR_REPLACE_ALL: u32 = 453;
pub(crate) const N_JSON_PARSE: u32 = 92;
pub(crate) const N_ITERATOR_CONCAT: u32 = 403;
pub(crate) const N_ITERATOR_ZIP: u32 = 404;
pub(crate) const N_ITERATOR_ZIP_KEYED: u32 = 405;
pub(crate) const N_AGEN_DELEGATE_FULFILL: u32 = 406;
pub(crate) const N_AGEN_DELEGATE_REJECT: u32 = 407;
pub(crate) const N_ITER_INCLUDES: u32 = 399;
pub(crate) const N_ITER_JOIN: u32 = 400;
pub(crate) const N_ITER_CHUNKS: u32 = 401;
pub(crate) const N_ITER_WINDOWS: u32 = 402;
pub(crate) const N_ITER_WRAP_NEXT: u32 = 826;
pub(crate) const N_ITER_WRAP_RETURN: u32 = 827;
pub(crate) const N_SUPPRESSED_ERROR: u32 = 828;
pub(crate) const N_ARR_TO_LOCALE_STRING: u32 = 829;
pub(crate) const N_NUM_TO_LOCALE_STRING: u32 = 830;
pub(crate) const N_FN_HAS_INSTANCE: u32 = 831;
pub(crate) const N_AFS_NEXT: u32 = 866;
pub(crate) const N_AFS_RETURN: u32 = 867;
pub(crate) const N_STR_NORMALIZE: u32 = 868;
pub(crate) const N_AFS_THROW: u32 = 847;
pub(crate) const N_AFS_FULFILL: u32 = 848;
pub(crate) const N_AFS_VALUE_REJECT: u32 = 849;
pub(crate) const N_STR_ANCHOR: u32 = 386;
pub(crate) const N_STR_BIG: u32 = 387;
pub(crate) const N_STR_BLINK: u32 = 388;
pub(crate) const N_STR_BOLD: u32 = 389;
pub(crate) const N_STR_FIXED: u32 = 390;
pub(crate) const N_STR_FONTCOLOR: u32 = 391;
pub(crate) const N_STR_FONTSIZE: u32 = 392;
pub(crate) const N_STR_ITALICS: u32 = 393;
pub(crate) const N_STR_LINK: u32 = 394;
pub(crate) const N_STR_SMALL: u32 = 395;
pub(crate) const N_STR_STRIKE: u32 = 396;
pub(crate) const N_STR_SUB: u32 = 397;
pub(crate) const N_STR_SUP: u32 = 398;
pub(crate) const N_JSON_STRINGIFY: u32 = 93;
pub(crate) const N_JSON_RAW_JSON: u32 = 801;
pub(crate) const N_JSON_IS_RAW_JSON: u32 = 802;

/// `SharedArrayBuffer` constructor.
pub(crate) const N_SAB_CTOR: u32 = 805;

/// `SharedArrayBuffer.prototype.byteLength` accessor.
pub(crate) const N_SAB_BYTE_LENGTH: u32 = 806;

/// `SharedArrayBuffer.prototype.slice`.
pub(crate) const N_SAB_SLICE: u32 = 807;

/// `Atomics.load`.
pub(crate) const N_ATOMICS_LOAD: u32 = 808;

/// `Atomics.store`.
pub(crate) const N_ATOMICS_STORE: u32 = 809;

/// `Atomics.add`.
pub(crate) const N_ATOMICS_ADD: u32 = 810;

/// `Atomics.sub`.
pub(crate) const N_ATOMICS_SUB: u32 = 811;

/// `Atomics.and`.
pub(crate) const N_ATOMICS_AND: u32 = 812;

/// `Atomics.or`.
pub(crate) const N_ATOMICS_OR: u32 = 813;

/// `Atomics.xor`.
pub(crate) const N_ATOMICS_XOR: u32 = 814;

/// `Atomics.exchange`.
pub(crate) const N_ATOMICS_EXCHANGE: u32 = 815;

/// `Atomics.compareExchange`.
pub(crate) const N_ATOMICS_COMPARE_EXCHANGE: u32 = 816;

/// `Atomics.isLockFree`.
pub(crate) const N_ATOMICS_IS_LOCK_FREE: u32 = 817;

/// `Atomics.wait`.
pub(crate) const N_ATOMICS_WAIT: u32 = 818;

/// `Atomics.notify`.
pub(crate) const N_ATOMICS_NOTIFY: u32 = 819;

/// `Atomics.waitAsync`.
pub(crate) const N_ATOMICS_WAIT_ASYNC: u32 = 864;

/// `%AsyncIteratorPrototype%[Symbol.asyncDispose]`.
pub(crate) const N_ASYNC_ITER_DISPOSE: u32 = 865;

/// `SharedArrayBuffer.prototype.grow`.
pub(crate) const N_SAB_GROW: u32 = 820;

/// `SharedArrayBuffer.prototype.maxByteLength` accessor.
pub(crate) const N_SAB_MAX_BYTE_LENGTH: u32 = 870;

/// `SharedArrayBuffer.prototype.growable` accessor.
pub(crate) const N_SAB_GROWABLE: u32 = 871;

/// `Atomics.pause`.
pub(crate) const N_ATOMICS_PAUSE: u32 = 821;

/// `String.prototype.concat`.
pub(crate) const N_STR_CONCAT: u32 = 822;

/// `String.prototype.lastIndexOf`.
pub(crate) const N_STR_LAST_INDEX_OF: u32 = 823;
pub(crate) const N_TA_LOCALE_STR: u32 = 824;
pub(crate) const N_MATH_F16ROUND: u32 = 825;
pub(crate) const N_ERR_TO_STRING: u32 = 94;
pub(crate) const N_SYM_FOR: u32 = 95;
pub(crate) const N_SYM_KEY_FOR: u32 = 96;
pub(crate) const N_BOUND: u32 = 97;
pub(crate) const N_BIGINT: u32 = 98;
pub(crate) const N_BIGINT_AS_INT_N: u32 = 99;
pub(crate) const N_BIGINT_AS_UINT_N: u32 = 100;

pub(super) const N_BIGINT_TO_STRING: u32 = 101;

pub(super) const N_BIGINT_TO_LOCALE_STRING: u32 = 102;

pub(super) const N_BIGINT_VALUE_OF: u32 = 103;

pub(crate) const N_MAP: u32 = 104;
pub(crate) const N_MAP_SET: u32 = 105;
pub(crate) const N_MAP_GET: u32 = 106;
pub(crate) const N_MAP_HAS: u32 = 107;
pub(crate) const N_MAP_DELETE: u32 = 108;
pub(crate) const N_MAP_CLEAR: u32 = 109;
pub(crate) const N_MAP_FOREACH: u32 = 110;
pub(crate) const N_MAP_KEYS: u32 = 111;
pub(crate) const N_MAP_VALUES: u32 = 112;
pub(crate) const N_MAP_ENTRIES: u32 = 113;
pub(crate) const N_MAP_SIZE: u32 = 114;
pub(crate) const N_SET: u32 = 115;
pub(crate) const N_SET_ADD: u32 = 116;
pub(crate) const N_SET_HAS: u32 = 117;
pub(crate) const N_SET_DELETE: u32 = 118;
pub(crate) const N_SET_CLEAR: u32 = 119;
pub(crate) const N_SET_FOREACH: u32 = 120;
pub(crate) const N_SET_VALUES: u32 = 121;
pub(crate) const N_SET_ENTRIES: u32 = 122;
pub(crate) const N_SET_SIZE: u32 = 123;
pub(crate) const N_ITER_SELF: u32 = 124;
pub(crate) const N_OBJ_PROTO_GET: u32 = 215;
pub(crate) const N_OBJ_PROTO_SET: u32 = 216;
pub(crate) const N_OBJ_DEFINE_GETTER: u32 = 217;
pub(crate) const N_OBJ_DEFINE_SETTER: u32 = 218;
pub(crate) const N_OBJ_LOOKUP_GETTER: u32 = 219;
pub(crate) const N_OBJ_LOOKUP_SETTER: u32 = 220;
pub(crate) const N_OBJ_GET_OWN_SYMBOLS: u32 = 221;
pub(crate) const N_SYM_TO_STRING: u32 = 222;
pub(crate) const N_SYM_VALUE_OF: u32 = 223;
pub(crate) const N_SYM_DESCRIPTION: u32 = 224;
pub(crate) const N_SYM_TO_PRIMITIVE: u32 = 225;
pub(crate) const N_PROMISE_SPECIES: u32 = 226;

// Reflect ids start after the stable storage ids (243-250) and the exact
// Object constructor operation ids (251-255) already installed on main.
pub(crate) const N_REFLECT_APPLY: u32 = 256;
pub(crate) const N_REFLECT_CONSTRUCT: u32 = 257;
pub(crate) const N_REFLECT_DEFINE_PROPERTY: u32 = 258;
pub(crate) const N_REFLECT_DELETE_PROPERTY: u32 = 259;
pub(crate) const N_REFLECT_GET: u32 = 260;
pub(crate) const N_REFLECT_GET_OWN_DESC: u32 = 261;
pub(crate) const N_REFLECT_GET_PROTO: u32 = 262;
pub(crate) const N_REFLECT_HAS: u32 = 263;
pub(crate) const N_REFLECT_IS_EXTENSIBLE: u32 = 264;
pub(crate) const N_REFLECT_OWN_KEYS: u32 = 265;
pub(crate) const N_REFLECT_PREVENT_EXTENSIONS: u32 = 266;
pub(crate) const N_REFLECT_SET: u32 = 267;
pub(crate) const N_REFLECT_SET_PROTO: u32 = 268;
pub(crate) const N_PROXY: u32 = 454;
pub(crate) const N_PROXY_REVOCABLE: u32 = 455;
pub(crate) const N_PROXY_REVOKE: u32 = 456;
pub(crate) const N_RE_G_FLAGS: u32 = 457;
pub(crate) const N_RE_G_SOURCE: u32 = 458;
pub(crate) const N_RE_G_GLOBAL: u32 = 459;
pub(crate) const N_RE_G_IGNORECASE: u32 = 460;
pub(crate) const N_RE_G_MULTILINE: u32 = 461;
pub(crate) const N_RE_G_STICKY: u32 = 462;
pub(crate) const N_RE_G_UNICODE: u32 = 463;
pub(crate) const N_RE_G_UNICODESETS: u32 = 464;
pub(crate) const N_RE_G_DOTALL: u32 = 465;
pub(crate) const N_RE_G_HASINDICES: u32 = 526;

// Legacy statics (ECMA-262 §B.2.4): getter ids are 600+slot and setter ids
// are 614+slot for slots 0-13 of `regexp_statics`.
pub(crate) const N_RE_STATIC_GET: u32 = 600;
pub(crate) const N_RE_STATIC_SET: u32 = 614;
pub(crate) const N_RE_SYM_MATCH: u32 = 466;
pub(crate) const N_RE_SYM_SEARCH: u32 = 467;
pub(crate) const N_STR_MATCH: u32 = 468;
pub(crate) const N_STR_SEARCH: u32 = 469;
pub(crate) const N_RE_SYM_REPLACE: u32 = 470;
pub(crate) const N_RE_SYM_SPLIT: u32 = 471;
pub(crate) const N_RE_SYM_MATCHALL: u32 = 472;
pub(crate) const N_STR_MATCHALL: u32 = 473;

/// `console.log` … `console.trace` (Console Standard §2.1–§2.8).
pub(crate) const N_CONSOLE_LOG: u32 = 2575;
pub(crate) const N_CONSOLE_INFO: u32 = 2576;
pub(crate) const N_CONSOLE_WARN: u32 = 2577;
pub(crate) const N_CONSOLE_ERROR: u32 = 2578;
pub(crate) const N_CONSOLE_DEBUG: u32 = 2579;
pub(crate) const N_CONSOLE_ASSERT: u32 = 2580;
pub(crate) const N_CONSOLE_COUNT: u32 = 2581;
pub(crate) const N_CONSOLE_COUNT_RESET: u32 = 2582;
pub(crate) const N_CONSOLE_TIME: u32 = 2583;
pub(crate) const N_CONSOLE_TIME_LOG: u32 = 2584;
pub(crate) const N_CONSOLE_TIME_END: u32 = 2585;
pub(crate) const N_CONSOLE_TRACE: u32 = 2586;

/// `CSSStyleDeclaration.parentRule`. Inline style has none, so this is `null`.
pub(crate) const N_STYLE_PARENT_RULE: u32 = 2587;

/// `CSSStyleDeclaration.cssFloat` setter.
pub(crate) const N_STYLE_CSS_FLOAT_SET: u32 = 2588;

/// `CSSStyleDeclaration.getPropertyPriority(property)`.
pub(crate) const N_STYLE_GET_PROPERTY_PRIORITY: u32 = 2589;

// WHATWG HTML §8.6 timer globals. Both clear operations share one
// implementation, but the two interfaces keep distinct ids so a future
// Web IDL `[LegacyUnforgeable]` or throttling difference has a seam.
pub(crate) const N_SET_TIMEOUT: u32 = 2700;
pub(crate) const N_CLEAR_TIMEOUT: u32 = 2701;
pub(crate) const N_SET_INTERVAL: u32 = 2702;
pub(crate) const N_CLEAR_INTERVAL: u32 = 2703;

/// `Window.requestIdleCallback(callback, options)` (W3C requestidlecallback §4.1).
pub(crate) const N_REQUEST_IDLE_CALLBACK: u32 = 2704;

/// `Window.cancelIdleCallback(handle)` (W3C requestidlecallback §4.2).
pub(crate) const N_CANCEL_IDLE_CALLBACK: u32 = 2705;

/// `IdleDeadline.prototype.didTimeout` (W3C requestidlecallback §5.1).
pub(crate) const N_IDLE_DEADLINE_DID_TIMEOUT: u32 = 2706;

/// `IdleDeadline.prototype.timeRemaining()` (W3C requestidlecallback §5.2).
pub(crate) const N_IDLE_DEADLINE_TIME_REMAINING: u32 = 2707;

/// `Node.prototype.baseURI` (WHATWG DOM §4.4).
pub(crate) const N_DOM_BASE_URI: u32 = 2708;

/// `Attr.prototype.baseURI` (WHATWG DOM §4.4).
pub(crate) const N_DOM_ATTR_BASE_URI: u32 = 2709;
pub(crate) const BIGINT_PROTO_ROOT: &str = "bigint.proto";
pub(crate) const SYMBOL_PROTO_ROOT: &str = "symbol.proto";

/// Hidden root of the timer queue (WHATWG HTML §8.6). The array holds timer
/// record objects plus the `now`/`next` bookkeeping properties.
pub(crate) const TIMER_REGISTRY_ROOT: &str = "web.timers";

/// The first 40 intrinsic slots and 12 typed array prototypes precede
/// the original `%Array.prototype.values%` function in each realm.
pub(crate) const REALM_ARRAY_VALUES_SLOT: u32 = 52;
pub(crate) const REALM_INTRINSIC_SLOTS: u32 = REALM_ARRAY_VALUES_SLOT + 1;
pub(crate) const SYM_ITERATOR: u32 = 1;
pub(crate) const SYM_UNSCOPABLES: u32 = 2;
pub(crate) const SYM_TO_PRIMITIVE: u32 = 3;
pub(crate) const SYM_TO_STRING_TAG: u32 = 4;
pub(crate) const SYM_SPECIES: u32 = 5;
pub(crate) const SYM_HAS_INSTANCE: u32 = 6;
pub(crate) const SYM_IS_CONCAT_SPREADABLE: u32 = 7;
pub(crate) const SYM_MATCH: u32 = 8;
pub(crate) const SYM_MATCH_ALL: u32 = 9;
pub(crate) const SYM_REPLACE: u32 = 10;
pub(crate) const SYM_SEARCH: u32 = 11;
pub(crate) const SYM_SPLIT: u32 = 12;
pub(crate) const SYM_ASYNC_ITERATOR: u32 = 13;
pub(crate) const SYM_DISPOSE: u32 = 14;
pub(crate) const SYM_ASYNC_DISPOSE: u32 = 15;

/// `new TextEncoder()`, WHATWG Encoding §7.4.
pub(crate) const N_TEXT_ENCODER_CTOR: u32 = 2100;

/// `TextEncoder.prototype.encoding` getter, WHATWG Encoding §7.3.
pub(crate) const N_TEXT_ENCODER_ENCODING: u32 = 2101;

/// `TextEncoder.prototype.encode`.
pub(crate) const N_TEXT_ENCODER_ENCODE: u32 = 2102;

/// `TextEncoder.prototype.encodeInto`.
pub(crate) const N_TEXT_ENCODER_ENCODE_INTO: u32 = 2103;

/// `new TextDecoder(label, options)`, WHATWG Encoding §7.2.
pub(crate) const N_TEXT_DECODER_CTOR: u32 = 2104;

/// `TextDecoder.prototype.encoding`, WHATWG Encoding §7.1.
pub(crate) const N_TEXT_DECODER_ENCODING: u32 = 2105;

/// `TextDecoder.prototype.fatal`.
pub(crate) const N_TEXT_DECODER_FATAL: u32 = 2106;

/// `TextDecoder.prototype.ignoreBOM`.
pub(crate) const N_TEXT_DECODER_IGNORE_BOM: u32 = 2107;

/// `TextDecoder.prototype.decode`.
pub(crate) const N_TEXT_DECODER_DECODE: u32 = 2108;

/// Longest prototype chain [`object_is_prototype_of`] follows. A proxy may
/// report itself as its own ancestor, which makes the chain endless.
pub(super) const MAX_PROTOTYPE_HOPS: u32 = 100 * 1024;

pub(super) const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

pub(super) const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub(super) const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
