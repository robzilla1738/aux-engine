use super::*;

#[test]
fn dom_globals_are_absent_without_a_host() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eval(&mut realm, "typeof document", "undefined")?;
    assert_eval(&mut realm, "typeof Node", "undefined")?;
    Ok(())
}
#[test]
fn dom_parser_reports_the_host_capability_and_web_idl_errors() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    for source in [
        "typeof DOMParser === 'function'",
        "Object.getPrototypeOf(new DOMParser()) === DOMParser.prototype",
        "DOMParser.prototype[Symbol.toStringTag] === 'DOMParser'",
        "typeof new DOMParser().parseFromString === 'function'",
        "DOMParser.length === 0",
        "new DOMParser().parseFromString.length === 2",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    // A host that owns one document cannot mint a second one, so the parser
    // reports its capability through `NotSupportedError`; the VM still owns
    // the Web IDL checks in front of the host call.
    for source in [
        "(function () {
           try { DOMParser(); return false; } catch (error) { return error instanceof TypeError; }
         })()",
        "(function () {
           try { new DOMParser().parseFromString('<p></p>'); return false; }
           catch (error) { return error instanceof TypeError; }
         })()",
        "(function () {
           try { new DOMParser().parseFromString('<p></p>', 'text/plain'); return false; }
           catch (error) { return error instanceof TypeError; }
         })()",
        "(function () {
           try { new DOMParser().parseFromString('<p></p>', 'text/html'); return false; }
           catch (error) { return error.name === 'NotSupportedError'; }
         })()",
        "(function () {
           try {
             DOMParser.prototype.parseFromString.call(document, '<p></p>', 'text/html');
             return false;
           } catch (error) { return error instanceof TypeError; }
         })()",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_document_and_wrappers_expose_real_tree_behavior() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    for source in [
        "typeof document === 'object'",
        "document.nodeType === 9",
        "document.nodeName === '#document'",
        "typeof document.createElement === 'function'",
        "typeof document.createTextNode === 'function'",
        "typeof document.getElementById === 'function'",
        "document.documentElement.nodeName === 'HTML'",
        "document.body.nodeName === 'BODY'",
        "document.documentElement.firstChild === document.body",
        "document.body.parentNode === document.documentElement",
        "typeof Object.getPrototypeOf(document.createElement('div')).setAttribute === 'function'",
        "Object.getPrototypeOf(document.createElement('div')) !==
         Object.getPrototypeOf(document.createTextNode('x'))",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    eval(
        &mut realm,
        "var app = document.createElement('div');
         app.setAttribute('id', 'app');
         var span = document.createElement('span');
         span.textContent = 'hi';
         app.appendChild(span);
         document.body.appendChild(app);
         var text = span.firstChild;",
    )?;

    for source in [
        "app.nodeType === 1",
        "app.nodeName === 'DIV'",
        "app.id === 'app'",
        "app.getAttribute('id') === 'app'",
        "app.getAttribute('missing') === null",
        "app.textContent === 'hi'",
        "span.parentNode === app",
        "app.firstChild === span",
        "app.nextSibling === null",
        "app.childNodes.length === 1",
        "app.childNodes[0] === span",
        "app.firstChild === app.firstChild",
        "document.getElementById('app') === app",
        "document.getElementById('missing') === null",
        "text.nodeType === 3",
        "text.nodeName === '#text'",
        "text.textContent === 'hi'",
        "document.textContent === null",
        "document.childNodes.length === 1",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    eval(&mut realm, "span.textContent = 'bye'")?;
    assert_eval(&mut realm, "app.textContent", "bye")?;
    assert_eval(&mut realm, "span.childNodes.length === 1", "true")?;

    eval(&mut realm, "var removed = app.removeChild(span)")?;
    for source in [
        "removed === span",
        "span.parentNode === null",
        "app.childNodes.length === 0",
        "app.textContent === ''",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    eval(
        &mut realm,
        "app.appendChild(document.createTextNode('x'));
         app.textContent = 'a';
         var replaced = app.childNodes.length === 1 &&
                        app.firstChild.nodeType === 3 && app.textContent === 'a';
         app.textContent = '';",
    )?;
    assert_eval(
        &mut realm,
        "replaced && app.childNodes.length === 0",
        "true",
    )?;
    assert_eval(
        &mut realm,
        "document.createElement('p') !== document.createElement('p')",
        "true",
    )?;
    Ok(())
}
#[test]
fn dom_element_reflection_property_shape() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var divProto = Object.getPrototypeOf(document.createElement('div'));
         var htmlProto = Object.getPrototypeOf(divProto);
         var elementProto = Object.getPrototypeOf(htmlProto);
         var nodeProto = Object.getPrototypeOf(elementProto);
         var text = document.createTextNode('x');
         var innerHtml = Object.getOwnPropertyDescriptor(elementProto, 'innerHTML');
         var outerHtml = Object.getOwnPropertyDescriptor(elementProto, 'outerHTML');
         var attributes = Object.getOwnPropertyDescriptor(elementProto, 'attributes');
         function throwsType(fn) {
           try { fn(); return false; } catch (e) { return e instanceof TypeError; }
         }",
    )?;

    for source in [
        // WHATWG DOM §4.6: `innerHTML` is a get/set accessor, configurable on
        // the prototype like every other Web IDL member. Web IDL §3.7.3 makes
        // interface members enumerable, unlike ECMA-262 built-ins.
        "typeof innerHtml.get === 'function'",
        "typeof innerHtml.set === 'function'",
        "innerHtml.enumerable === true",
        "innerHtml.configurable === true",
        "innerHtml.get.length === 0",
        "innerHtml.set.length === 1",
        // WHATWG HTML §4.5: `outerHTML` is a get/set accessor.
        "typeof outerHtml.get === 'function'",
        "typeof outerHtml.set === 'function'",
        "outerHtml.set.length === 1",
        // WHATWG DOM §4.4: `nodeValue` is a Node member with both halves.
        "typeof Object.getOwnPropertyDescriptor(nodeProto, 'nodeValue').get === 'function'",
        "typeof Object.getOwnPropertyDescriptor(nodeProto, 'nodeValue').set === 'function'",
        // WHATWG DOM §4.4/§4.6: localName/namespaceURI/prefix are Element
        // members (and Attr's own); ownerDocument is a Node member.
        "elementProto.hasOwnProperty('localName') === true",
        "elementProto.hasOwnProperty('namespaceURI') === true",
        "elementProto.hasOwnProperty('prefix') === true",
        "nodeProto.hasOwnProperty('localName') === false",
        "nodeProto.hasOwnProperty('namespaceURI') === false",
        "nodeProto.hasOwnProperty('prefix') === false",
        "nodeProto.hasOwnProperty('ownerDocument') === true",
        // Element-only members brand-check the receiver.
        "throwsType(function () { innerHtml.get.call(text); })",
        "throwsType(function () { innerHtml.set.call(text, '<i>'); })",
        "throwsType(function () { innerHtml.get.call(document); })",
        "throwsType(function () { innerHtml.set.call({}, '<i>'); })",
        "throwsType(function () { attributes.get.call(text); })",
        "throwsType(function () { attributes.get.call(7); })",
        // A document has no innerHTML at all: not on its chain, so undefined.
        "'innerHTML' in document === false",
        "document.innerHTML === undefined",
        "'outerHTML' in document === false",
        // Element-only attributes are absent on non-element nodes.
        "text.localName === undefined",
        "text.namespaceURI === undefined",
        "text.prefix === undefined",
        "text.ownerDocument === document",
        "document.ownerDocument === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_inner_html_round_trip_and_node_identity() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var div = document.createElement('div');
         document.body.appendChild(div);
         div.innerHTML = '<b class=\"hot\">hi</b>';
         var bold = div.firstChild;",
    )?;

    for source in [
        "div.innerHTML === '<b class=\"hot\">hi</b>'",
        "div.childNodes.length === 1",
        "bold.parentNode === div",
        "bold.tagName === 'B'",
        "bold.nodeName === 'B'",
        "bold.localName === 'b'",
        "bold.namespaceURI === 'http://www.w3.org/1999/xhtml'",
        "bold.prefix === null",
        "bold.outerHTML === '<b class=\"hot\">hi</b>'",
        "bold.ownerDocument === document",
        "bold.ownerDocument === bold.ownerDocument",
        "div.ownerDocument === document.documentElement.ownerDocument",
        "typeof div.outerHTML === 'string'",
        "'tagName' in div",
        // The setter parses into the receiver's current context: replacing
        // children leaves the receiver itself untouched.
        "(div.innerHTML = 'plain', div.innerHTML === 'plain' && div.childNodes.length === 1)",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // `document.title` reflects a title element and creates head/title on
    // first write (WHATWG HTML, `Document.title`).
    assert_eval(&mut realm, "document.title === ''", "true")?;
    eval(&mut realm, "document.title = 'Reflected'")?;
    for source in [
        "document.title === 'Reflected'",
        "document.documentElement.querySelector('title') !== null",
        "document.documentElement.querySelector('title').textContent === 'Reflected'",
        "document.documentElement.lastElementChild.localName === 'head'",
        // A second write updates the same title instead of adding another.
        "(document.title = 'Again', \
          document.documentElement.querySelectorAll('title').length === 1)",
        "document.title === 'Again'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_named_node_map_and_attribute_methods() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var el = document.createElement('p');
         el.setAttribute('id', 'x');
         el.setAttribute('data-k', 'v');
         el.className = 'one two';
         var attrs = el.attributes;",
    )?;

    for source in [
        "attrs instanceof NamedNodeMap",
        "el.attributes === attrs",
        "attrs.length === 3",
        "attrs[0] instanceof Attr",
        "attrs[0].name === 'id' && attrs[0].value === 'x'",
        "attrs[1].name === 'data-k' && attrs[1].value === 'v'",
        "attrs[2].name === 'class' && attrs[2].value === 'one two'",
        "attrs.item(0) === attrs[0]",
        "attrs.getNamedItem('id') === attrs[0]",
        // The qualified-name lookup follows the HTML lowercase rule.
        "attrs.getNamedItem('ID') === attrs[0]",
        "attrs.getNamedItem('missing') === null",
        "Object.getPrototypeOf(attrs[0]) === Attr.prototype",
        "'Attr' in window && 'NamedNodeMap' in window",
        "el.className === 'one two'",
        "el.getAttribute('class') === 'one two'",
        "document.createElement('p').className === ''",
        "el.hasAttribute('id') === true",
        "el.hasAttribute('nope') === false",
        "el.getAttributeNames().join(',') === 'id,data-k,class'",
        // The map is live: a later setAttribute shows through the same object.
        "(el.setAttribute('extra', ''), attrs.length === 4 && attrs[3].name === 'extra')",
        "el.removeAttribute('data-k') === undefined",
        "el.hasAttribute('data-k') === false",
        "el.getAttributeNames().join(',') === 'id,class,extra'",
        "attrs.length === 3 && attrs[2].name === 'extra'",
        // Missing attributes are a no-op, not an error.
        "el.removeAttribute('missing') === undefined",
        // toggleAttribute (WHATWG DOM §4.6), absent force.
        "el.toggleAttribute('hidden') === true",
        "el.getAttribute('hidden') === ''",
        "el.toggleAttribute('hidden') === false",
        "el.hasAttribute('hidden') === false",
        // Explicit force is idempotent and returns the current presence.
        "el.toggleAttribute('hidden', true) === true",
        "el.toggleAttribute('hidden', true) === true",
        "el.toggleAttribute('hidden', false) === false",
        "el.hasAttribute('hidden') === false",
        "el.toggleAttribute('hidden', false) === false",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // An invalid attribute name is the DOM's InvalidCharacterError even when
    // toggleAttribute would not have changed anything.
    assert_eval(
        &mut realm,
        "(() => { try { el.toggleAttribute('bad name', false); return 'none'; } \
          catch (e) { return e.name; } })()",
        "InvalidCharacterError",
    )?;
    Ok(())
}
#[test]
fn dom_attr_nodes_are_live_and_detach_on_removal() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    // `createAttribute` lowercases, validates, and returns a detached Attr.
    eval(
        &mut realm,
        "var el = document.createElement('p');
         document.body.appendChild(el);
         var made = document.createAttribute('DATA-X');
         var madeAgain = document.createAttribute('DATA-X');",
    )?;
    for source in [
        "made instanceof Attr",
        "made.name === 'data-x'",
        "made.localName === 'data-x'",
        "made.prefix === null",
        "made.namespaceURI === null",
        "made.value === ''",
        "made.ownerElement === null",
        "made.specified === true",
        // Every createAttribute call makes a distinct object.
        "made !== madeAgain",
        "(made.value = 'v', made.value === 'v')",
        "made.ownerElement === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Attaching a detached attribute publishes it through the element.
    eval(&mut realm, "var replaced = el.setAttributeNode(made);")?;
    for source in [
        "replaced === null",
        "made.ownerElement === el",
        "el.getAttribute('data-x') === 'v'",
        "el.getAttributeNode('data-x') === made",
        "el.attributes.getNamedItem('data-x') === made",
        "el.attributes.item(0) === made",
        // Writing through the wrapper writes through the element.
        "(made.value = 'w', el.getAttribute('data-x') === 'w')",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // A replacement detaches the old Attr at its last value.
    eval(
        &mut realm,
        "var replacement = document.createAttribute('data-x');
         replacement.value = 'r';
         var displaced = el.setAttributeNode(replacement);",
    )?;
    for source in [
        "displaced === made",
        "made.ownerElement === null",
        "made.value === 'w'",
        "made.name === 'data-x'",
        "replacement.ownerElement === el",
        "el.getAttribute('data-x') === 'r'",
        "el.getAttributeNode('data-x') === replacement",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // `removeAttributeNode` returns the node and detaches it.
    eval(
        &mut realm,
        "var taken = el.removeAttributeNode(replacement);",
    )?;
    for source in [
        "taken === replacement",
        "replacement.ownerElement === null",
        "replacement.value === 'r'",
        "el.hasAttribute('data-x') === false",
        "el.getAttributeNode('data-x') === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // `removeAttribute` also detaches any wrapper that was handed out.
    eval(
        &mut realm,
        "el.setAttribute('id', 'node');
         var idAttr = el.getAttributeNode('id');
         el.removeAttribute('id');",
    )?;
    for source in [
        "idAttr.ownerElement === null",
        "idAttr.value === 'node'",
        "idAttr.name === 'id'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // `NamedNodeMap.removeNamedItem` returns the node and detaches it.
    eval(
        &mut realm,
        "el.setAttribute('data-k', 'v');
         var mapRemoved = el.attributes.removeNamedItem('data-k');",
    )?;
    for source in [
        "mapRemoved.name === 'data-k'",
        "mapRemoved.value === 'v'",
        "mapRemoved.ownerElement === null",
        "el.hasAttribute('data-k') === false",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    assert_eval(
        &mut realm,
        "(() => { try { el.attributes.removeNamedItem('data-k'); return 'none'; } \
          catch (e) { return e.name; } })()",
        "NotFoundError",
    )?;

    // Namespaced attributes keep their identity parts and are live.
    eval(
        &mut realm,
        "var nsAttr = document.createAttributeNS('urn:x', 'p:q');
         var nsReplaced = el.setAttributeNodeNS(nsAttr);",
    )?;
    for source in [
        "nsReplaced === null",
        "nsAttr.name === 'p:q'",
        "nsAttr.localName === 'q'",
        "nsAttr.prefix === 'p'",
        "nsAttr.namespaceURI === 'urn:x'",
        "nsAttr.ownerElement === el",
        "el.getAttributeNS('urn:x', 'q') === ''",
        "el.attributes.getNamedItemNS('urn:x', 'q') === nsAttr",
        "el.getAttributeNodeNS('urn:x', 'q') === nsAttr",
        "(nsAttr.value = 'nv', el.getAttributeNS('urn:x', 'q') === 'nv')",
        // A namespaced attribute is invisible to the unqualified lookup.
        "el.attributes.getNamedItem('p:q') === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    eval(
        &mut realm,
        "var nsRemoved = el.attributes.removeNamedItemNS('urn:x', 'q');",
    )?;
    for source in [
        "nsRemoved === nsAttr",
        "nsAttr.ownerElement === null",
        "nsAttr.value === 'nv'",
        "el.hasAttributeNS('urn:x', 'q') === false",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // An attribute already owned by another element is InUseAttributeError.
    eval(
        &mut realm,
        "el.setAttribute('id', 'shared');
         var shared = el.getAttributeNode('id');
         var other = document.createElement('div');",
    )?;
    for source in [
        "shared.ownerElement === el",
        "shared !== idAttr",
        "shared.localName === 'id'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    assert_eval(
        &mut realm,
        "(() => { try { other.setAttributeNode(shared); return 'none'; } \
          catch (e) { return e.name; } })()",
        "InUseAttributeError",
    )?;

    // Outside the HTML namespace a qualified-name lookup is case-sensitive.
    eval(
        &mut realm,
        "var xml = document.createElementNS(null, 'x');
         xml.setAttributeNS(null, 'ID', '1');
         var xmlAttr = xml.getAttributeNode('ID');",
    )?;
    for source in [
        "xmlAttr !== null",
        "xmlAttr.name === 'ID'",
        "xmlAttr.value === '1'",
        "xml.getAttributeNode('id') === null",
        "xml.attributes.getNamedItem('id') === null",
        "xml.attributes.getNamedItem('ID') === xmlAttr",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Wrong receivers and non-Attr arguments are TypeErrors.
    assert_eval(
        &mut realm,
        "(() => { try { Element.prototype.setAttributeNode.call(document, shared); \
          return 'none'; } catch (e) { return e.name; } })()",
        "TypeError",
    )?;
    assert_eval(
        &mut realm,
        "(() => { try { el.setAttributeNode({}); return 'none'; } \
          catch (e) { return e.name; } })()",
        "TypeError",
    )?;
    assert_eval(
        &mut realm,
        "(() => { try { Attr.prototype.value.call(el); return 'none'; } \
          catch (e) { return e.name; } })()",
        "TypeError",
    )?;
    Ok(())
}
/// Spec: Web IDL §3.7.4.10 & WHATWG DOM §4.9 (`NamedNodeMap` `@@iterator`),
/// plus WHATWG DOM §4.4 (`Node.prototype.baseURI` and `Attr.prototype.baseURI`).
#[test]
fn named_node_map_iterator_and_node_attr_base_uri() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    realm.set_url_base("https://example.org/docs/index.html")?;
    let out = eval(
        &mut realm,
        r"
        var el = document.createElement('div');
        el.setAttribute('id', 'hero');
        el.setAttribute('data-role', 'banner');
        document.body.appendChild(el);
        var sameIter = NamedNodeMap.prototype[Symbol.iterator] === Array.prototype.values;
        var spread = [...el.attributes].map(a => a.name + '=' + a.value).join(',');
        var forOf = [];
        for (const a of el.attributes) forOf.push(a.name);
        var attr = el.getAttributeNode('id');
        var detached = document.createElement('span');
        var beforeBase = [document.baseURI, el.baseURI, attr.baseURI, detached.baseURI].join('|');
        var baseEl = document.createElement('base');
        baseEl.setAttribute('href', 'https://cdn.example.org/app/');
        document.documentElement.appendChild(baseEl);
        var afterBase = [document.baseURI, el.baseURI, attr.baseURI].join('|');
        [sameIter, spread, forOf.join(','), beforeBase, afterBase].join('||')
        ",
    )?;
    assert_eq!(
        out,
        "true||id=hero,data-role=banner||id,data-role||https://example.org/docs/index.html|https://example.org/docs/index.html|https://example.org/docs/index.html|https://example.org/docs/index.html||https://cdn.example.org/app/|https://cdn.example.org/app/|https://cdn.example.org/app/"
    );
    Ok(())
}
/// Moving-GC safety regression: `appendChild` returns the appended node
/// wrapper even when `connectedCallback` triggers minor collections inside
/// `ce_after_tree_mutation`.
#[test]
fn custom_element_append_child_roots_result_across_gc_in_connected_callback() -> Result<(), VmError>
{
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    let out = eval(
        &mut realm,
        r"
        var log = [];
        class GcBox extends HTMLElement {
          connectedCallback() {
            var count = 0;
            for (var i = 0; i < 600; i++) {
              var tmp = { i: i, s: 'v' + i };
              count += tmp.i >= 0 ? 1 : 0;
            }
            log.push('connected:' + this.isConnected + ':' + count);
          }
        }
        customElements.define('gc-box', GcBox);
        var el = document.createElement('gc-box');
        var returned = document.body.appendChild(el);
        (returned === el) + '|' + returned.isConnected + '|' + log.join(',')
        ",
    )?;
    assert_eq!(out, "true|true|connected:true:600");
    Ok(())
}
/// Moving-GC safety regression: queued nested custom-element reaction
/// roots, lifecycle callbacks, and RegExp replace match arrays must stay
/// rooted across minor collections inside callbacks and an explicit major
/// collection between evaluations.
#[test]
fn nested_custom_element_reaction_roots_survive_minor_and_major_gc() -> Result<(), VmError> {
    let mut realm = Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 256 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var gcLog = [];
        class GcLeaf extends HTMLElement {
          connectedCallback() {
            var junk = [];
            for (var i = 0; i < 500; i++) junk.push({ i: i, s: 'leaf' + i });
            gcLog.push('leaf:' + this.isConnected);
          }
          disconnectedCallback() { gcLog.push('leaf-off'); }
        }
        class GcBranch extends HTMLElement {
          connectedCallback() {
            gcLog.push('branch');
            var one = document.createElement('gc-leaf');
            var two = document.createElement('gc-leaf');
            this.appendChild(one);
            this.appendChild(two);
            var replaced = 'a-b-c'.replace(/-/g, function () {
              var junk = [];
              for (var j = 0; j < 500; j++) junk.push({ j: j, s: 'rep' + j });
              return '+';
            });
            gcLog.push('replace:' + replaced);
          }
          disconnectedCallback() { gcLog.push('branch-off'); }
        }
        customElements.define('gc-leaf', GcLeaf);
        customElements.define('gc-branch', GcBranch);
        ",
    )?;
    realm.collect_minor()?;
    realm.collect_major()?;
    let out = eval(
        &mut realm,
        r"
        var branch = document.createElement('gc-branch');
        var returned = document.body.appendChild(branch);
        (returned === branch) + '|' + returned.isConnected + '|' + gcLog.join(',')
        ",
    )?;
    assert_eq!(out, "true|true|branch,replace:a+b+c,leaf:true,leaf:true");
    realm.collect_minor()?;
    realm.collect_major()?;
    let after = eval(
        &mut realm,
        r"
        branch.remove();
        gcLog.slice(-3).join(',')
        ",
    )?;
    assert_eq!(after, "branch-off,leaf-off,leaf-off");
    Ok(())
}
#[test]
fn dom_node_value_rules_match_the_interface() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var text = document.createTextNode('data');
         var comment = document.createComment('note');
         var element = document.createElement('div');
         var fragment = document.createDocumentFragment();
         var doctype = document.createDocumentType('html', '', '');
         var div = document.createElement('div');
         div.textContent = 'kept';
         document.body.appendChild(div);",
    )?;

    for source in [
        "text.nodeValue === 'data'",
        "comment.nodeValue === 'note'",
        "element.nodeValue === null",
        "document.nodeValue === null",
        "fragment.nodeValue === null",
        "doctype.nodeValue === null",
        // Setter: character data is replaced through the host.
        "(text.nodeValue = 'next', text.nodeValue === 'next' && text.data === 'next')",
        "(comment.nodeValue = 'other', comment.nodeValue === 'other')",
        // A null value acts as the empty string, not the text 'null'.
        "(text.nodeValue = null, text.nodeValue === '')",
        "(text.nodeValue = 42, text.nodeValue === '42')",
        // Setting on an element, document, fragment, or doctype is a no-op.
        "(element.nodeValue = 'ignored', element.nodeValue === null)",
        "(document.nodeValue = 'ignored', document.nodeValue === null)",
        "(fragment.nodeValue = 'ignored', fragment.nodeValue === null)",
        "(doctype.nodeValue = 'ignored', doctype.nodeValue === null)",
        // The element's own children and text are untouched.
        "div.nodeValue === null && div.textContent === 'kept'",
        "(div.nodeValue = 'dropped', div.textContent === 'kept')",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn window_named_properties_cover_canonical_numeric_ids() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var zero = document.createElement('div');
         zero.setAttribute('id', '0');
         document.body.appendChild(zero);
         var mid = document.createElement('div');
         mid.setAttribute('id', '123');
         document.body.appendChild(mid);
         var edge = document.createElement('div');
         edge.setAttribute('id', '4294967294');
         document.body.appendChild(edge);
         var beyond = document.createElement('div');
         beyond.setAttribute('id', '4294967295');
         document.body.appendChild(beyond);
         var leading = document.createElement('div');
         leading.setAttribute('id', '01');
         document.body.appendChild(leading);",
    )?;
    for source in [
        "window[0] === zero && window['0'] === zero && (0 in window) && ('0' in window)",
        "window[123] === mid && window['123'] === mid && (123 in window)",
        "window[4294967294] === edge && (4294967294 in window)",
        "window[4294967295] === beyond && (4294967295 in window)",
        "window['01'] === leading && ('01' in window)",
        "window[7] === undefined && !(7 in window)",
        "window[-1] === undefined && !(-1 in window)",
        "!window.hasOwnProperty('0') && Object.getOwnPropertyDescriptor(window, '0') === undefined",
        "window[0] = 'own';
         var ownShadow = window[0] === 'own' && (0 in window);
         delete window[0];
         ownShadow && window[0] === zero",
        "Window.prototype[123] = 'proto';
         var protoShadow = window[123] === 'proto' && !window.hasOwnProperty('123');
         delete Window.prototype[123];
         protoShadow && window[123] === mid",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    eval(&mut realm, "zero.id = 'renamed-zero'")?;
    assert_eval(
        &mut realm,
        "window[0] === undefined && !(0 in window) && window['renamed-zero'] === zero",
        "true",
    )?;
    eval(&mut realm, "zero.id = '999'")?;
    assert_eval(
        &mut realm,
        "window[999] === zero && (999 in window) && window['renamed-zero'] === undefined",
        "true",
    )?;
    Ok(())
}
#[test]
fn dom_window_aliases_and_node_constants() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    for source in [
        "window === globalThis",
        "self === window",
        "window.document === document",
        "typeof Node === 'function'",
        "Node.ELEMENT_NODE === 1 && Node.TEXT_NODE === 3 && Node.COMMENT_NODE === 8",
        "Node.DOCUMENT_NODE === 9 && Node.DOCUMENT_TYPE_NODE === 10 \
         && Node.DOCUMENT_FRAGMENT_NODE === 11",
        "Node.prototype.isPrototypeOf(document)",
        "document.ELEMENT_NODE === 1 && document.COMMENT_NODE === 8",
        "(() => { try { Node(); return false; } catch (e) { return e instanceof TypeError; } })()",
        "(() => { try { new Node(); return false; } catch (e) { return e instanceof TypeError; } })()",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn canvas_2d_context_is_branded_and_same_object() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.install_dom(Box::new(TestDom::new()))?;
    assert_eval(
        &mut realm,
        "(() => {
           const c = document.createElement('canvas');
           const a = c.getContext('2d');
           if (a !== c.getContext('2d')) return 'identity';
           if (c.getContext('webgl') !== null) return 'webgl';
           if (c.getContext('2D') !== null) return 'case';
           if (c.width !== 300 || c.height !== 150) return 'default';
           c.setAttribute('width', '40');
           c.setAttribute('height', ' 10 ');
           if (c.width !== 40 || c.height !== 10) return 'reflect';
           c.setAttribute('width', 'nope');
           if (c.width !== 300) return 'invalid';
           if (a.fillStyle !== '#000000') return 'fill';
           a.fillStyle = 'green';
           a.fillStyle = 'not-a-color';
           if (a.fillStyle !== 'green') return 'ignore';
           if (Object.prototype.toString.call(a) !== '[object CanvasRenderingContext2D]') return 'brand';
           if (document.createElement('div').getContext !== undefined) return 'div';
           return 'ok';
         })()",
        "ok",
    )?;
    Ok(())
}
#[test]
fn dom_without_element_child_reports_null_document_element_and_body() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.install_dom(Box::new(TestDom::new()))?;
    assert_eval(&mut realm, "typeof document", "object")?;
    assert_eval(&mut realm, "document.documentElement === null", "true")?;
    assert_eval(&mut realm, "document.body === null", "true")?;
    Ok(())
}
#[test]
fn dom_rejects_invalid_receivers_and_forged_handles() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var divProto = Object.getPrototypeOf(document.createElement('div'));
         var elementProto = Object.getPrototypeOf(Object.getPrototypeOf(divProto));
         var nodeProto = Object.getPrototypeOf(elementProto);
         var setAttribute = elementProto.setAttribute;
         var appendChild = nodeProto.appendChild;
         var text = document.createTextNode('x');
         function throwsType(fn) {
           try { fn(); return false; } catch (e) { return e instanceof TypeError; }
         }
         function errorName(fn) {
           try { fn(); return 'none'; } catch (e) { return e.name; }
         }",
    )?;

    for source in [
        // A text wrapper reaches this method only through Element.prototype;
        // the host rejects the element brand with a TypeError.
        "throwsType(function () { setAttribute.call(text, 'id', 'y'); })",
        "throwsType(function () { setAttribute.call(7, 'id', 'y'); })",
        "throwsType(function () { setAttribute.call({}, 'id', 'y'); })",
        "throwsType(function () { appendChild.call(1, text); })",
        "throwsType(function () { appendChild.call(text, 1); })",
        "throwsType(function () { appendChild.call({}, text); })",
        // Handles are not numbers: a forged primitive names no wrapper.
        "throwsType(function () {
           var getter = Object.getOwnPropertyDescriptor(nodeProto, 'nodeType').get;
           return getter.call(1);
         })",
        // A forged wrapper is an ordinary object, not the DOM brand.
        "throwsType(function () {
           var fake = Object.create(elementProto);
           return fake.nodeType;
         })",
        "document.body.appendChild(document.createTextNode('y')); 'none'",
    ] {
        if source.ends_with("'none'") {
            assert_eval(&mut realm, source, "none")?;
        } else {
            assert_eval(&mut realm, source, "true")?;
        }
    }

    assert_eval(
        &mut realm,
        "errorName(function () { document.body.appendChild(document); })",
        "HierarchyRequestError",
    )?;
    assert_eval(
        &mut realm,
        "errorName(function () { document.body.removeChild(document.createElement('p')); })",
        "NotFoundError",
    )?;
    Ok(())
}
#[test]
fn dom_events_construct_with_real_slots() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "function throwsType(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
         var plain = new Event('x');
         var bubbling = new Event('x', { bubbles: true, cancelable: true });
         var custom = new CustomEvent('x', { detail: { a: 1 } });",
    )?;

    for source in [
        "typeof Event === 'function'",
        "typeof CustomEvent === 'function'",
        "plain instanceof Event",
        "custom instanceof Event",
        "custom instanceof CustomEvent",
        "Object.getPrototypeOf(plain) === Event.prototype",
        "Object.getPrototypeOf(custom) === CustomEvent.prototype",
        "Object.getPrototypeOf(CustomEvent.prototype) === Event.prototype",
        "Object.getPrototypeOf(CustomEvent) === Event",
        "Event.NONE === 0 && Event.CAPTURING_PHASE === 1 && Event.AT_TARGET === 2 && Event.BUBBLING_PHASE === 3",
        "CustomEvent.AT_TARGET === 2",
        "plain.type === 'x'",
        "plain.bubbles === false",
        "bubbling.bubbles === true",
        "plain.cancelable === false",
        "bubbling.cancelable === true",
        "plain.defaultPrevented === false",
        "plain.isTrusted === false",
        "plain.target === null",
        "plain.currentTarget === null",
        "plain.eventPhase === 0",
        "plain.timeStamp > 0",
        "custom.detail.a === 1",
        "new CustomEvent('y').detail === null",
        "typeof plain.preventDefault === 'function'",
        "typeof plain.stopPropagation === 'function'",
        "typeof plain.stopImmediatePropagation === 'function'",
        "typeof plain.composedPath === 'function'",
        "plain.composedPath().length === 0",
        "plain.cancelBubble === false && plain.returnValue === true",
        "document.createElement('div').dispatchEvent(new Event('noListeners')) === true",
        "var lonely = new Event('lonely'); document.body.dispatchEvent(lonely); lonely.target === document.body",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Constructors reject calls without `new` and primitive init
    // dictionaries. An empty type is a valid DOMString (WHATWG DOM §2.2);
    // `preventDefault` needs `cancelable`.
    eval(
        &mut realm,
        "var uncanceled = new Event('u');
         uncanceled.preventDefault();
         var canceled = new Event('c', { cancelable: true });
         var returned = canceled.preventDefault();",
    )?;
    for source in [
        "throwsType(function () { Event('x'); })",
        "throwsType(function () { CustomEvent('x'); })",
        "throwsType(function () { new Event(); })",
        "throwsType(function () { new CustomEvent(); })",
        "new Event('').type === ''",
        "new CustomEvent('').type === ''",
        "throwsType(function () { new Event('x', 7); })",
        "uncanceled.defaultPrevented === false",
        "canceled.defaultPrevented === true",
        "returned === undefined",
        "var bubbleEvent = new Event('x'); bubbleEvent.cancelBubble = true; bubbleEvent.cancelBubble === true",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn transition_events_construct_and_fire() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "function throwsType(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
         var ended = new TransitionEvent('transitionend', {
           propertyName: 'opacity', elapsedTime: 0.05, pseudoElement: '',
           bubbles: true, cancelable: true,
         });",
    )?;
    for source in [
        "typeof TransitionEvent === 'function'",
        "ended instanceof TransitionEvent",
        "ended instanceof UIEvent",
        "ended instanceof Event",
        "Object.getPrototypeOf(ended) === TransitionEvent.prototype",
        "Object.getPrototypeOf(TransitionEvent.prototype) === UIEvent.prototype",
        "Object.getPrototypeOf(TransitionEvent) === UIEvent",
        "TransitionEvent.AT_TARGET === 2",
        "ended.type === 'transitionend'",
        "ended.propertyName === 'opacity'",
        "ended.elapsedTime === 0.05",
        "ended.pseudoElement === ''",
        "ended.bubbles === true && ended.cancelable === true",
        "ended.isTrusted === false",
        "new TransitionEvent('x').propertyName === ''",
        "new TransitionEvent('x').elapsedTime === 0",
        "new TransitionEvent('x').pseudoElement === ''",
        "new TransitionEvent('x').bubbles === false",
        "new TransitionEvent('x', { view: null, detail: 7 }).view === null",
        "new TransitionEvent('x', { view: null, detail: 7 }).detail === 7",
        "new TransitionEvent('x').view === null && new TransitionEvent('x').detail === 0",
        "throwsType(function () { TransitionEvent('x'); })",
        "throwsType(function () { new TransitionEvent('x', { view: {} }); })",
        "throwsType(function () { new TransitionEvent(); })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Host firing: trusted, bubbling, non-cancelable `transitionend` at
    // the target; the property handler runs at the target, then capture/
    // bubble listeners, then queued microtasks drain.
    eval(
        &mut realm,
        "var seen = [];
         document.body.ontransitionend = function (e) { seen.push('prop:' + e.propertyName); };
         document.body.addEventListener('transitionend', function (e) {
           seen.push('body:' + e.type + ':' + e.elapsedTime + ':' + e.pseudoElement
             + ':' + e.bubbles + ':' + e.cancelable + ':' + e.isTrusted
             + ':' + (e.target === document.body) + ':' + (e instanceof TransitionEvent)
             + ':' + (e instanceof UIEvent) + ':' + (e.view === null) + ':' + e.detail);
           Promise.resolve().then(function () { seen.push('micro'); });
         });
         document.addEventListener('transitionend', function () { seen.push('doc'); });",
    )?;
    realm.fire_transition_end(body, "opacity", 0.05, "")?;
    assert_eval(
        &mut realm,
        "seen.join(',')",
        "prop:opacity,body:transitionend:0.05::true:false:true:true:true:true:true:0,doc,micro",
    )?;
    Ok(())
}
#[test]
fn image_element_members_reflect_attributes() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var img = document.createElement('img');
         img.src = '/photo.png';
         img.alt = 'logo';
         img.srcset = 'photo2x.png 2x';
         img.width = 120;
         img.height = 80;",
    )?;
    for (source, expected) in [
        ("img.getAttribute('src')", "/photo.png"),
        ("img.alt", "logo"),
        ("img.srcset", "photo2x.png 2x"),
        ("String(img.width)", "120"),
        ("String(img.height)", "80"),
        ("img.getAttribute('width')", "120"),
        // Web IDL unsigned long wraps a negative value modulo 2^32.
        ("img.width = -5; String(img.width)", "4294967291"),
        ("img.alt = ''; img.hasAttribute('alt')", "true"),
    ] {
        assert_eval(&mut realm, source, expected)?;
    }
    Ok(())
}
#[test]
fn host_mouse_events_are_trusted_and_report_cancellation() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let button = dom.element("button");
    dom.link(body, button);
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var seen = [];
         document.body.addEventListener('click', function (e) {
           seen.push(['body', e.type, e.isTrusted, e.bubbles, e.cancelable, e.composed,
             e.detail, e.button, e.buttons, e.clientX, e.clientY,
             e instanceof MouseEvent, e instanceof UIEvent, e.target === document.body,
             e.currentTarget === document.body].join(':'));
         });
         document.addEventListener('click', function (e) {
           seen.push('doc:' + e.type + ':' + (e.target === document.body));
         });",
    )?;
    // Trusted, bubbling, cancelable click with the host's coordinates.
    let allowed = realm.fire_dom_mouse_event(body, HostMouseEvent::Click, 12.5, 34.0, 0)?;
    assert!(allowed, "an unhandled click is not canceled");
    assert_eval(
        &mut realm,
        "seen.join(',')",
        "body:click:true:true:true:true:1:0:0:12.5:34:true:true:true:true,\
         doc:click:true",
    )?;

    // mousedown reports buttons === 1 and detail 0.
    eval(
        &mut realm,
        "seen = [];
         document.body.addEventListener('mousedown', function (e) {
           seen.push(e.type + ':' + e.detail + ':' + e.buttons + ':' + e.button);
         });",
    )?;
    realm.fire_dom_mouse_event(body, HostMouseEvent::Down, 1.0, 2.0, 0)?;
    assert_eval(&mut realm, "seen.join(',')", "mousedown:0:1:0")?;

    // preventDefault suppresses the activation behavior.
    eval(
        &mut realm,
        "document.body.addEventListener('click', function (e) { e.preventDefault(); });",
    )?;
    let allowed = realm.fire_dom_mouse_event(body, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert!(!allowed, "preventDefault must suppress activation");

    // Microtasks queued by a listener drain before the host regains control.
    eval(
        &mut realm,
        "seen = [];
         document.body.addEventListener('mouseup', function () {
           Promise.resolve().then(function () { seen.push('micro'); });
         });",
    )?;
    realm.fire_dom_mouse_event(body, HostMouseEvent::Up, 0.0, 0.0, 0)?;
    assert_eval(&mut realm, "seen.join(',')", "micro")?;

    // Non-finite coordinates cannot leak NaN into the event.
    eval(
        &mut realm,
        "seen = [];
         var nanSeen = null;
         document.body.addEventListener('click', function (e) { nanSeen = e.clientX + ':' + e.clientY; });",
    )?;
    realm.fire_dom_mouse_event(body, HostMouseEvent::Click, f64::NAN, f64::INFINITY, 0)?;
    assert_eval(&mut realm, "nanSeen", "0:0")?;
    Ok(())
}
/// A host error inside a test setup is a harness failure, not a VM outcome.
fn host_error(error: DomHostError) -> VmError {
    VmError::Host(format!("{error:?}"))
}
#[test]
fn event_handler_content_attributes_run_at_the_target() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let button = dom.element("button");
    dom.link(body, button);
    dom.set_attribute(
        button,
        "onclick",
        "clicks++;\
         order.push('handler');\
         seen.push('handler:' + event.type + ':' + event.eventPhase\
           + ':' + (this === document.querySelector('button'))\
           + ':' + (event.currentTarget === this)\
           + ':' + (event.target === this));",
    )
    .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var clicks = 0; var seen = []; var order = [];
         document.addEventListener('click', function () { order.push('doc-capture'); }, true);
         var target = document.querySelector('button');
         target.addEventListener('click', function () { order.push('target-capture'); }, true);
         target.addEventListener('click', function () { order.push('target-bubble'); });",
    )?;

    let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 1.0, 2.0, 0)?;
    assert!(allowed, "a handler without `return false` does not cancel");
    assert_eval(&mut realm, "clicks", "1")?;
    assert_eval(
        &mut realm,
        "seen.join(',')",
        "handler:click:2:true:true:true",
    )?;
    // The handler is a bubble/AT_TARGET participant: it runs after the
    // capture listeners and before the target's bubble listeners.
    assert_eval(
        &mut realm,
        "order.join(',')",
        "doc-capture,target-capture,handler,target-bubble",
    )?;
    eval(&mut realm, "order = [];")?;

    // The compiled function is cached: a second dispatch runs the same one.
    realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 1.0, 2.0, 0)?;
    assert_eval(&mut realm, "clicks", "2")?;
    assert_eval(
        &mut realm,
        "seen.join(',')",
        "handler:click:2:true:true:true,handler:click:2:true:true:true",
    )?;
    assert_eval(
        &mut realm,
        "order.join(',')",
        "doc-capture,target-capture,handler,target-bubble",
    )?;
    Ok(())
}
#[test]
fn event_handler_content_attribute_returning_false_cancels_the_event() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let button = dom.element("button");
    dom.link(body, button);
    dom.set_attribute(button, "onclick", "clicks++; return false;")
        .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(&mut realm, "var clicks = 0;")?;

    let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert!(!allowed, "`return false` from a content attribute cancels");
    assert_eval(&mut realm, "clicks", "1")?;

    // Only the boolean `false` cancels; a legacy `0` completion does not.
    eval(
        &mut realm,
        "document.querySelector('button').setAttribute('onclick', 'clicks++; return 0;')",
    )?;
    let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert!(allowed, "a non-boolean completion does not cancel");
    assert_eval(&mut realm, "clicks", "2")?;
    Ok(())
}
#[test]
fn event_handler_content_attribute_on_ancestor_runs_while_bubbling() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let div = dom.element("div");
    let span = dom.element("span");
    dom.link(body, div);
    dom.link(div, span);
    dom.set_attribute(
        div,
        "onmouseover",
        "hits.push('div:' + (this === divRef) + ':' + event.eventPhase\
           + ':' + (event.target === spanRef));",
    )
    .map_err(host_error)?;
    dom.set_attribute(span, "onmouseover", "hits.push('span');")
        .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var hits = [];
         var divRef = document.querySelector('div');
         var spanRef = document.querySelector('span');",
    )?;

    // A bubbling dispatch from the child reaches both handlers, target first.
    eval(
        &mut realm,
        "spanRef.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));",
    )?;
    assert_eval(&mut realm, "hits.join(',')", "span,div:true:3:true")?;

    // A non-bubbling dispatch never leaves the target.
    eval(
        &mut realm,
        "hits = []; spanRef.dispatchEvent(new MouseEvent('mouseover'));",
    )?;
    assert_eval(&mut realm, "hits.join(',')", "span")?;
    Ok(())
}
#[test]
fn event_handler_exception_does_not_stop_dispatch() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let button = dom.element("button");
    dom.link(body, button);
    dom.set_attribute(button, "onclick", "throw new Error('boom');")
        .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var seen = [];
         document.querySelector('button').addEventListener('click', function () {
           seen.push('listener');
         });",
    )?;

    let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert!(allowed, "a throwing handler does not cancel the event");
    assert_eval(&mut realm, "seen.join(',')", "listener")?;
    assert!(
        realm.dom_last_error_present()?,
        "the handler exception is recorded at web.dom.lastError"
    );
    Ok(())
}
#[test]
fn event_handler_content_attribute_writes_replace_and_remove() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let button = dom.element("button");
    dom.link(body, button);
    dom.set_attribute(button, "onclick", "hits.push('first');")
        .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var hits = []; var button = document.querySelector('button');",
    )?;

    realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert_eval(&mut realm, "hits.join(',')", "first")?;

    // setAttribute replaces the compiled function instead of running the
    // stale body or both bodies.
    eval(
        &mut realm,
        "button.setAttribute('onclick', \"hits.push('second');\")",
    )?;
    realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert_eval(&mut realm, "hits.join(',')", "first,second")?;

    // removeAttribute disables the handler, and a later host click is not
    // canceled by a stale compiled entry.
    eval(&mut realm, "button.removeAttribute('onclick')")?;
    let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert!(allowed);
    assert_eval(&mut realm, "hits.join(',')", "first,second")?;

    // Re-setting the attribute revives the handler.
    eval(
        &mut realm,
        "button.setAttribute('onclick', \"hits.push('third');\")",
    )?;
    realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert_eval(&mut realm, "hits.join(',')", "first,second,third")?;

    // A write that does not route through `setAttribute` (`Attr.value`) is
    // still seen: the cached source is revalidated against the live
    // attribute, so the new body replaces the compiled function.
    eval(
        &mut realm,
        "var attr = document.createAttribute('onclick');
         attr.value = \"hits.push('fourth');\";
         button.setAttributeNode(attr);
         attr.value = \"hits.push('fifth');\";",
    )?;
    realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
    assert_eval(&mut realm, "hits.join(',')", "first,second,third,fifth")?;
    Ok(())
}
#[test]
fn event_handler_content_attribute_onload_runs_through_the_load_path() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let body = dom.add_skeleton();
    let script = dom.element("script");
    dom.link(body, script);
    dom.set_attribute(
        body,
        "onload",
        "loaded++;\
         what = (this === document.body) + ':' + event.type\
           + ':' + (event.target === document.body)\
           + ':' + (event.currentTarget === document.body);",
    )
    .map_err(host_error)?;
    realm.install_dom(Box::new(dom))?;
    eval(&mut realm, "var loaded = 0; var what = '';")?;

    realm.fire_dom_load(body)?;
    assert_eval(&mut realm, "loaded", "1")?;
    assert_eval(&mut realm, "what", "true:load:true:true")?;

    // While the content attribute is present it owns the handler, so a
    // window-linked IDL value never runs the same load twice.
    eval(&mut realm, "window.onload = function () { loaded += 10; };")?;
    realm.fire_dom_load(body)?;
    assert_eval(&mut realm, "loaded", "2")?;

    // A non-body element keeps its IDL `on<type>` property: the host fire
    // path invokes it when there is no content attribute.
    eval(
        &mut realm,
        "var idlLoads = 0;
         document.querySelector('script').onload = function () { idlLoads++; };",
    )?;
    realm.fire_dom_load(script)?;
    assert_eval(&mut realm, "idlLoads", "1")?;
    Ok(())
}
#[test]
fn event_handler_content_attributes_cover_the_dispatch_types() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var hits = 0;
         var button = document.createElement('button');
         document.body.appendChild(button);",
    )?;

    let types = [
        "click",
        "dblclick",
        "mousedown",
        "mouseup",
        "mousemove",
        "mouseover",
        "mouseout",
        "mouseenter",
        "mouseleave",
        "input",
        "change",
        "submit",
        "reset",
        "focus",
        "blur",
        "focusin",
        "focusout",
        "keydown",
        "keyup",
        "keypress",
        "load",
        "error",
        "scroll",
        "wheel",
        "contextmenu",
        "pointerdown",
        "pointerup",
        "pointermove",
        "touchstart",
        "touchend",
    ];
    for type_name in types {
        eval(
            &mut realm,
            &format!(
                "button.setAttribute('on{type_name}', 'hits++');\
                 button.dispatchEvent(new Event('{type_name}', {{ bubbles: true }}));"
            ),
        )?;
    }
    assert_eval(&mut realm, "hits", &types.len().to_string())?;
    Ok(())
}
#[test]
fn dom_events_dispatch_order_and_phases() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var div = document.createElement('div');
        var span = document.createElement('span');
        div.appendChild(span);
        document.body.appendChild(div);
        var log = [];
        function label(node) {
          return node === span ? 'span'
            : node === div ? 'div'
            : node === document.body ? 'body'
            : node === document ? 'document' : 'other';
        }
        function record(name) {
          return function (event) {
            log.push(name + ':' + event.eventPhase + ':' + label(event.currentTarget)
              + ':' + (event.target === span) + ':' + (event.currentTarget === null));
          };
        }
        document.addEventListener('ping', record('doc-c'), true);
        document.body.addEventListener('ping', record('body-c'), true);
        div.addEventListener('ping', record('div-c'), true);
        document.addEventListener('ping', record('doc-b'));
        document.body.addEventListener('ping', record('body-b'));
        div.addEventListener('ping', record('div-b'));
        span.addEventListener('ping', record('span-c'), true);
        span.addEventListener('ping', record('span-b'));
        var event = new Event('ping', { bubbles: true });
        var dispatched = span.dispatchEvent(event);
        var order = log.join(',');
        var phases = event.eventPhase + ':' + (event.target === span) + ':'
          + (event.currentTarget === null) + ':' + dispatched;
        ",
    )?;

    assert_eval(
        &mut realm,
        "order",
        "doc-c:1:document:true:false,body-c:1:body:true:false,\
         div-c:1:div:true:false,span-c:2:span:true:false,\
         span-b:2:span:true:false,div-b:3:div:true:false,\
         body-b:3:body:true:false,doc-b:3:document:true:false",
    )?;
    assert_eval(&mut realm, "phases", "0:true:true:true")?;

    // A non-bubbling event still visits capture listeners on the ancestor
    // path; only the bubble pass stops at the target.
    assert_eval(
        &mut realm,
        "log.length = 0;
         var plain = new Event('ping');
         span.dispatchEvent(plain);
         log.join('|')",
        "doc-c:1:document:true:false|body-c:1:body:true:false|\
         div-c:1:div:true:false|span-c:2:span:true:false|\
         span-b:2:span:true:false",
    )?;
    Ok(())
}
#[test]
fn dom_events_once_stop_prevent_and_remove() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var node = document.createElement('div');
        document.body.appendChild(node);
        var onceCount = 0;
        node.addEventListener('tick', function () { onceCount++; }, { once: true });
        node.dispatchEvent(new Event('tick'));
        node.dispatchEvent(new Event('tick'));
        node.dispatchEvent(new Event('tick'));

        var order = [];
        var immediate = [];
        document.addEventListener('stop', function (event) {
          order.push('document');
          event.stopPropagation();
        }, true);
        node.addEventListener('stop', function () { order.push('target'); });
        node.dispatchEvent(new Event('stop', { bubbles: true }));

        var stopped = [];
        node.addEventListener('imm', function (event) {
          stopped.push('first');
          event.stopImmediatePropagation();
        });
        node.addEventListener('imm', function () { stopped.push('second'); });
        node.dispatchEvent(new Event('imm'));

        var cancelable = new Event('cancel', { cancelable: true });
        node.addEventListener('cancel', function (event) { event.preventDefault(); });
        var cancelableResult = node.dispatchEvent(cancelable);
        var plainResult = node.dispatchEvent(new Event('cancel'));
        ",
    )?;
    for source in [
        "onceCount === 1",
        "order.join(',') === 'document'",
        "stopped.join(',') === 'first'",
        "cancelableResult === false",
        "cancelable.defaultPrevented === true",
        "plainResult === true",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Duplicate registrations are independent records; one removal leaves
    // the other. Capture is part of the identity.
    eval(
        &mut realm,
        r"
        var count = 0;
        function handler() { count++; }
        var node = document.createElement('div');
        node.addEventListener('dup', handler);
        node.addEventListener('dup', handler);
        node.dispatchEvent(new Event('dup'));
        var afterBoth = count;
        node.removeEventListener('dup', handler);
        node.dispatchEvent(new Event('dup'));
        var afterOneRemoval = count;
        var captureCount = 0;
        function captureHandler() { captureCount++; }
        node.addEventListener('cap', captureHandler, true);
        node.removeEventListener('cap', captureHandler, false);
        node.dispatchEvent(new Event('cap'));
        var stillCapture = captureCount;
        node.removeEventListener('cap', captureHandler, true);
        node.dispatchEvent(new Event('cap'));
        var afterCaptureRemoval = captureCount;
        ",
    )?;
    for source in [
        "afterBoth === 1",
        "afterOneRemoval === 1",
        "stillCapture === 1",
        "afterCaptureRemoval === 1",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_events_legacy_create_event_and_listener_options() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function errorName(fn) { try { fn(); return 'none'; } catch (error) { return error.name; } }
        var legacy = document.createEvent('Event');
        var uninitialized = errorName(function () { document.body.dispatchEvent(legacy); });
        legacy.initEvent('custom', true, true);
        var log = [];
        document.body.addEventListener('custom', function (event) {
          log.push(event.currentTarget === document.body ? 'body' : 'other');
          log.push(event.srcElement === document.body ? 'src' : 'nosrc');
        });
        var legacyResult = document.body.dispatchEvent(legacy);
        var legacyState = legacy.type + ':' + legacy.bubbles + ':' + legacy.cancelable
          + ':' + legacy.defaultPrevented + ':' + legacy.target.localName;

        // A stopped event runs no listener; the dispatch end clears the
        // stop flag so the next dispatch runs normally.
        var stopped = document.createEvent('Event');
        stopped.initEvent('stopped', true, false);
        stopped.stopPropagation();
        var stoppedCalls = 0;
        document.body.addEventListener('stopped', function () { stoppedCalls++; });
        document.body.dispatchEvent(stopped);
        var afterStopCalls = stoppedCalls;
        document.body.dispatchEvent(stopped);

        // window joins a node event's path, capture first and bubble last.
        var windowOrder = [];
        window.addEventListener('window-path', function () { windowOrder.push('c'); }, true);
        document.body.addEventListener('window-path', function () { windowOrder.push('t'); });
        window.addEventListener('window-path', function () { windowOrder.push('b'); });
        document.body.dispatchEvent(new Event('window-path', { bubbles: true }));

        var trustedOwn = Object.getOwnPropertyDescriptor(new Event('x'), 'isTrusted');
        ",
    )?;
    for source in [
        "uninitialized === 'InvalidStateError'",
        "log.join(',') === 'body,src'",
        "legacyResult === true",
        "legacyState === 'custom:true:true:false:body'",
        "afterStopCalls === 0",
        "stoppedCalls === 1",
        "windowOrder.join(',') === 'c,t,b'",
        "typeof trustedOwn.get === 'function'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    eval(
        &mut realm,
        r"
        // `passive` suppresses cancellation, and a wheel listener on the
        // body is passive by default; an explicit `passive: false` keeps
        // `preventDefault` working.
        function passiveProbe(event) { event.preventDefault(); }
        var defaultEvent = new Event('wheel', { cancelable: true });
        document.body.addEventListener('wheel', passiveProbe);
        var defaultReturn = document.body.dispatchEvent(defaultEvent);
        document.body.removeEventListener('wheel', passiveProbe);

        var activeEvent = new Event('wheel', { cancelable: true });
        document.body.addEventListener('wheel', passiveProbe, { passive: false });
        var activeReturn = document.body.dispatchEvent(activeEvent);
        document.body.removeEventListener('wheel', passiveProbe, { passive: false });

        var passiveEvent = new Event('wheel', { cancelable: true });
        document.body.addEventListener('wheel', passiveProbe, { passive: true });
        var passiveReturn = document.body.dispatchEvent(passiveEvent);
        document.body.removeEventListener('wheel', passiveProbe, { passive: true });

        // An AbortSignal removes listeners on abort and never adds to an
        // already-aborted one.
        var controller = new AbortController();
        var count = 0;
        var target = new EventTarget();
        var pathLengths = [];
        target.addEventListener('go', function (event) {
          count++;
          pathLengths.push(event.composedPath().length);
        }, { signal: controller.signal });
        var goEvent = new Event('go');
        target.dispatchEvent(goEvent);
        controller.abort();
        target.dispatchEvent(new Event('go'));
        var abortedCount = count;
        target.addEventListener('go', function () { count++; }, { signal: controller.signal });
        target.dispatchEvent(new Event('go'));
        var afterAbortedAdd = count;
        ",
    )?;
    for source in [
        "defaultReturn === true",
        "defaultEvent.defaultPrevented === false",
        "activeReturn === false",
        "activeEvent.defaultPrevented === true",
        "passiveReturn === true",
        "passiveEvent.defaultPrevented === false",
        "abortedCount === 1",
        "afterAbortedAdd === 1",
        "pathLengths.join(',') === '1'",
        "goEvent.composedPath().length === 0",
        "goEvent.target === target && goEvent.currentTarget === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_events_document_listener_and_isolated_exceptions() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function throwsType(fn) { try { fn(); return false; } catch (error) { return error instanceof TypeError; } }
        var deep = document.createElement('div');
        var leaf = document.createElement('span');
        deep.appendChild(leaf);
        document.body.appendChild(deep);
        var seen = [];
        document.addEventListener('deep', function (event) {
          seen.push((event.target === leaf) + ':' + (event.currentTarget === document));
        });
        var dispatched = leaf.dispatchEvent(new Event('deep', { bubbles: true }));
        var documentSeen = seen.join(',');

        var afterThrow = [];
        leaf.addEventListener('boom', function () { throw new Error('listener'); });
        leaf.addEventListener('boom', function () { afterThrow.push('ran'); });
        var survived = leaf.dispatchEvent(new Event('boom'));

        var badArgument = (function () {
          try { leaf.dispatchEvent({}); return false; }
          catch (error) { return error instanceof TypeError; }
        })();
        var badReceiver = (function () {
          try {
            var dispatch = Object.getPrototypeOf(leaf).dispatchEvent;
            dispatch.call({}, new Event('boom'));
            return false;
          } catch (error) { return error instanceof TypeError; }
        })();

        var innerName = '';
        var reentrant = new Event('reenter');
        leaf.addEventListener('reenter', function (event) {
          try { leaf.dispatchEvent(event); }
          catch (error) { innerName = error.name; }
        });
        leaf.dispatchEvent(reentrant);
        ",
    )?;
    for source in [
        "documentSeen === 'true:true'",
        "dispatched === true",
        "afterThrow.join(',') === 'ran'",
        "survived === true",
        "badArgument",
        "badReceiver",
        "innerName === 'InvalidStateError'",
        "throwsType(function () { leaf.dispatchEvent(); })",
        "throwsType(function () { leaf.addEventListener('x'); })",
        "throwsType(function () { leaf.removeEventListener('x'); })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_event_listeners_survive_major_collection() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var host = document.createElement('div');
         document.body.appendChild(host);
         var calls = 0;
         function listener() { calls++; }
         host.addEventListener('gc', listener);
         var saved = new CustomEvent('gc', { detail: 'kept' });",
    )?;
    realm.collect_major()?;
    eval(
        &mut realm,
        "host.dispatchEvent(saved);
         host.dispatchEvent(new Event('gc'));",
    )?;
    assert_eval(&mut realm, "calls", "2")?;
    assert_eval(&mut realm, "saved.detail", "kept")?;
    Ok(())
}
