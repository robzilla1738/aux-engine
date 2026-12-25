use super::{Realm, VmError, test_config};

fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}

fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}

fn assert_eval(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
    assert_eq!(eval(realm, source)?, expected, "{source}");
    Ok(())
}

/// Spec: WHATWG Web IDL §3.7.1–§3.7.5 — interface members are enumerable,
/// constants are enumerable and non-configurable on both the interface
/// object and its prototype, callback interfaces have no `prototype`
/// property, and DOM mixins live on their including interfaces.
#[test]
fn webidl_descriptor_enumerability_constants_and_mixins() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = super::dom_tests::TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    for source in [
        "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').enumerable === true",
        "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').writable === false",
        "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').configurable === false",
        "Object.getOwnPropertyDescriptor(Range.prototype, 'START_TO_END').enumerable === true",
        "Object.getOwnPropertyDescriptor(Blob.prototype, 'size').enumerable === true",
        "Object.getOwnPropertyDescriptor(URL.prototype, 'href').enumerable === true",
        "Object.getOwnPropertyDescriptor(URL, 'parse').enumerable === true",
        "Object.getOwnPropertyDescriptor(URLSearchParams.prototype, 'append').enumerable === true",
        "webkitURL === URL",
        "!('prototype' in NodeFilter)",
        "Object.getOwnPropertyDescriptor(NodeFilter, 'FILTER_ACCEPT').enumerable === true",
        "NodeFilter.FILTER_ACCEPT === 1 && NodeFilter.SHOW_ALL === 4294967295",
        "Object.prototype.toString.call(document) === '[object Document]'",
        "Object.prototype.toString.call(document.documentElement) === '[object HTMLHtmlElement]'",
        "Object.prototype.toString.call(document.createElement('div')) === '[object HTMLDivElement]'",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'append')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'prepend')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'replaceChildren')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'remove')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'previousElementSibling')",
        "Object.prototype.hasOwnProperty.call(Document.prototype, 'append')",
        "Object.prototype.hasOwnProperty.call(DocumentFragment.prototype, 'append')",
        "Object.prototype.hasOwnProperty.call(CharacterData.prototype, 'remove')",
        "Object.prototype.hasOwnProperty.call(DocumentType.prototype, 'before')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'namespaceURI')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'prefix')",
        "Object.prototype.hasOwnProperty.call(Element.prototype, 'localName')",
        "!Object.prototype.hasOwnProperty.call(Node.prototype, 'append')",
        "!Object.prototype.hasOwnProperty.call(Node.prototype, 'children')",
        "!Object.prototype.hasOwnProperty.call(Node.prototype, 'namespaceURI')",
        "Element.prototype[Symbol.unscopables].slot === true",
        "Element.prototype[Symbol.unscopables].append === true",
        "Document.prototype[Symbol.unscopables].append === true",
        "DocumentType.prototype[Symbol.unscopables].remove === true",
        "Object.getPrototypeOf(Element.prototype[Symbol.unscopables]) === null",
        "Object.getPrototypeOf(Attr) === Node",
        "Object.getPrototypeOf(Attr.prototype) === Node.prototype",
        "typeof Node.prototype.lookupPrefix === 'function' && Node.prototype.lookupPrefix.length === 1",
        "document.createDocumentType.length === 3",
        "Document.prototype.createDocumentType.length === 3",
        "document.getElementById.length === 1",
        "Document.prototype.getElementById.length === 1",
        "DocumentFragment.prototype.getElementById.length === 1",
        "ShadowRoot.prototype.querySelector.length === 1",
        "ShadowRoot.prototype.querySelectorAll.length === 1",
        "ShadowRoot.prototype.getElementById.length === 1",
        "Element.prototype.getElementById.length === 1",
        "document.createElement('div').getElementById.length === 1",
        "DOMTokenList.prototype.item.length === 1",
        "DOMRectList.prototype.item.length === 1",
        "typeof Element.prototype.webkitMatchesSelector === 'function'",
        "Object.getPrototypeOf(Range.prototype) === NodeRange.prototype",
        "Object.getPrototypeOf(NodeRange.prototype) === AbstractRange.prototype",
        "Object.getPrototypeOf(StaticRange.prototype) === NodeRange.prototype",
        "Object.getPrototypeOf(Range) === NodeRange && Object.getPrototypeOf(NodeRange) === AbstractRange",
        "Object.prototype.hasOwnProperty.call(AbstractRange.prototype, 'startOffset')",
        "!Object.prototype.hasOwnProperty.call(Range.prototype, 'startOffset')",
        "document.createRange() instanceof AbstractRange",
        "document.createRange() instanceof NodeRange",
        "AbstractRange.length === 0 && NodeRange.length === 0 && Range.length === 0 && StaticRange.length === 1",
        "Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type').enumerable === true",
        "'get' in Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type')",
        "(function () { try { MutationRecord.prototype.type; return false; } catch (e) { return e instanceof TypeError; } })()",
        "Object.getOwnPropertyDescriptor(new Event('foo'), 'isTrusted').configurable === false",
        "Object.getOwnPropertyDescriptor(new Event('foo'), 'isTrusted').enumerable === true",
        "Object.getOwnPropertyDescriptor(NodeList.prototype, 'entries').value === Array.prototype.entries",
        "Object.getOwnPropertyDescriptor(NodeList.prototype, Symbol.iterator).value === Array.prototype[Symbol.iterator]",
        "Object.prototype.hasOwnProperty.call(DOMRect, 'length') && DOMRect.length === 0",
        "Object.prototype.hasOwnProperty.call(DOMMatrixReadOnly, 'length') && DOMMatrixReadOnly.length === 0",
        "Object.prototype.hasOwnProperty.call(DOMMatrix, 'length') && DOMMatrix.length === 0",
        "SVGRect === DOMRect && SVGMatrix === DOMMatrix",
        "URL.canParse.length === 1 && URL.parse.length === 1",
        "new UIEvent('x', { which: 7 }).which === 7",
        "UIEvent.prototype.initUIEvent.length === 1",
        "KeyboardEvent.prototype.initKeyboardEvent.length === 1",
        "CompositionEvent.prototype.initCompositionEvent.length === 1",
        "KeyboardEvent.DOM_KEY_LOCATION_STANDARD === 0 && KeyboardEvent.DOM_KEY_LOCATION_NUMPAD === 3",
        "KeyboardEvent.prototype.DOM_KEY_LOCATION_RIGHT === 2",
        "Object.prototype.hasOwnProperty.call(UIEvent.prototype, 'which')",
        "TextEvent.length === 0",
        "typeof TextEvent.prototype.initTextEvent === 'function'",
        "'get' in Object.getOwnPropertyDescriptor(TextEvent.prototype, 'data')",
        "BeforeUnloadEvent.length === 0",
        "'get' in Object.getOwnPropertyDescriptor(BeforeUnloadEvent.prototype, 'returnValue')",
        "(function () { var e = document.createEvent('TextEvent'); e.initTextEvent('foo'); return e.data === 'undefined'; })()",
        "(function () { var e = document.createEvent('TextEvent'); e.initTextEvent('foo', false, false, null, 'abc'); return e.data === 'abc'; })()",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}

/// Spec: WHATWG HTML §2.6.5 (reflecting content attributes) and §4.8.8
/// (`HTMLMediaElement` constants) — reflected accessors are real property
/// accessors with Web IDL getter names, brand checks, and state.
#[test]
fn reflected_html_attributes_are_real_named_and_branded() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = super::dom_tests::TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var input = document.createElement('input');
         input.accept = 'image/*';
         input.required = true;
         input.defaultValue = 'abc';
         input.defaultChecked = true;
         input.maxLength = 5;
         var anchor = document.createElement('a');
         anchor.text = 'label';
         var media = document.createElement('video');
         media.muted = true;
         media.currentTime = 4;
         media.currentTime = -1;
         media.volume = 2;
         var script = document.createElement('script');
         script.src = 'x.js';
         script.defer = true;
         function throwsType(fn) {
           try { fn(); return false; } catch (e) { return e instanceof TypeError; }
         }
         var protoThrows = throwsType(function () { HTMLInputElement.prototype.accept; });
         var setterThrows = throwsType(function () { Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML').set.call({}, 'x'); });",
    )?;
    for source in [
        "input.accept === 'image/*' && input.getAttribute('accept') === 'image/*'",
        "input.required === true && input.hasAttribute('required')",
        "input.hasAttribute('value') && input.getAttribute('value') === 'abc'",
        "input.defaultValue === 'abc'",
        "input.hasAttribute('checked') && input.defaultChecked === true",
        "input.maxLength === 5 && input.getAttribute('maxlength') === '5'",
        "Object.prototype.hasOwnProperty.call(HTMLInputElement.prototype, 'accept')",
        "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'accept').get.name === 'get accept'",
        "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'accept').set.name === 'set accept'",
        "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'maxLength').enumerable === true",
        "anchor.textContent === 'label' && anchor.text === 'label'",
        "Object.prototype.hasOwnProperty.call(HTMLAnchorElement.prototype, 'text')",
        "Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'text').get.name === 'get text'",
        "media.muted === true",
        "media.currentTime === 4",
        "media.volume === 1",
        "media.paused === true",
        "Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'paused').set === undefined",
        "Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'currentTime').get.name === 'get currentTime'",
        "HTMLMediaElement.NETWORK_EMPTY === 0 && HTMLMediaElement.HAVE_ENOUGH_DATA === 4",
        "HTMLMediaElement.prototype.NETWORK_LOADING === 2",
        "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').enumerable === true",
        "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').writable === false",
        "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').configurable === false",
        "script.getAttribute('src') === 'x.js' && script.src === 'x.js'",
        "script.defer === true && script.hasAttribute('defer')",
        "Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'src').get.name === 'get src'",
        "protoThrows && setterThrows",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}

/// Spec: WHATWG Web IDL §3.7.4 — calling an operation with fewer arguments
/// than its required count throws `TypeError` before conversions; DOM
/// methods and URL static operations enforce this at the binding boundary.
#[test]
fn webidl_required_arguments_throw_type_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = super::dom_tests::TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "throwsType = function (fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }",
    )?;
    for source in [
        "throwsType(function () { document.createElement(); })",
        "throwsType(function () { document.querySelector(); })",
        "throwsType(function () { document.documentElement.hasAttributeNS(); })",
        "throwsType(function () { document.documentElement.isEqualNode(); })",
        "throwsType(function () { document.documentElement.insertAdjacentText('beforebegin'); })",
        "throwsType(function () { document.createRange().setStart(document); })",
        "throwsType(function () { document.createRange().compareBoundaryPoints(0); })",
        "throwsType(function () { new KeyboardEvent('x').getModifierState(); })",
        "throwsType(function () { URL.parse(); })",
        "throwsType(function () { URL.canParse(); })",
        "throwsType(function () { new URLSearchParams('a=b').append(); })",
        "throwsType(function () { new URLSearchParams('a=b').delete(); })",
        "throwsType(function () { new URLSearchParams('a=b').get(); })",
        "throwsType(function () { new URLSearchParams('a=b').getAll(); })",
        "throwsType(function () { new URLSearchParams('a=b').has(); })",
        "throwsType(function () { new URLSearchParams('a=b').set(); })",
        "throwsType(function () { EventTarget.prototype.addEventListener.call(null, 'x', null); })",
        "throwsType(function () { EventTarget.prototype.removeEventListener.call(null, 'x', null); })",
        "throwsType(function () { document.moveBefore(document.createElement('p')); })",
        "typeof document.moveBefore === 'function' && document.moveBefore.length === 2",
        "typeof document.customElementRegistry === 'object'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
