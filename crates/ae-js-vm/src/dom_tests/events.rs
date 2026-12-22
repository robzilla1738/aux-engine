use super::*;

#[test]
fn window_is_an_event_target() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var identity = window === globalThis && window === self
          && typeof window.addEventListener === 'function'
          && typeof window.removeEventListener === 'function'
          && typeof window.dispatchEvent === 'function';
        var log = [];
        function captureHandler(event) {
          log.push('c:' + event.eventPhase + ':' + (event.target === window)
            + ':' + (event.currentTarget === window)
            + ':' + (event.composedPath()[0] === window));
        }
        window.addEventListener('ping', captureHandler, true);
        window.addEventListener('ping', function (event) {
          log.push('b:' + event.eventPhase + ':' + (event.target === window)
            + ':' + (event.currentTarget === window));
        });
        var event = new Event('ping', { bubbles: true });
        var dispatched = window.dispatchEvent(event);
        var order = log.join(',');
        var after = event.eventPhase + ':' + (event.target === window)
          + ':' + (event.currentTarget === null)
          + ':' + event.composedPath().length;
        ",
    )?;
    assert_eval(&mut realm, "identity", "true")?;
    assert_eval(&mut realm, "dispatched", "true")?;
    assert_eval(&mut realm, "order", "c:2:true:true:true,b:2:true:true")?;
    assert_eval(&mut realm, "after", "0:true:true:0")?;
    Ok(())
}
#[test]
fn window_listener_registration_follows_event_target_rules() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        var calls = 0;
        function handler() { calls++; }
        window.addEventListener('dup', handler);
        window.addEventListener('dup', handler);
        window.dispatchEvent(new Event('dup'));
        var duplicates = calls;

        window.removeEventListener('dup', handler);
        window.dispatchEvent(new Event('dup'));
        var afterRemoval = calls;

        var onceCount = 0;
        window.addEventListener('once', function () { onceCount++; }, { once: true });
        window.dispatchEvent(new Event('once'));
        window.dispatchEvent(new Event('once'));
        var once = onceCount;

        var captureCalls = 0;
        function captureOnly() { captureCalls++; }
        window.addEventListener('capture', captureOnly, true);
        window.removeEventListener('capture', captureOnly);
        window.dispatchEvent(new Event('capture'));
        var captureStillRegistered = captureCalls;
        window.removeEventListener('capture', captureOnly, true);
        window.dispatchEvent(new Event('capture'));
        var captureRemoved = captureCalls;

        var objectCalls = 0;
        var listenerObject = { handleEvent: function (event) {
          objectCalls += event.target === window ? 1 : 0;
        } };
        window.addEventListener('object', listenerObject);
        window.dispatchEvent(new Event('object'));
        var objectHandled = objectCalls;

        var stopped = [];
        window.addEventListener('stop', function (event) {
          stopped.push('first');
          event.stopImmediatePropagation();
        });
        window.addEventListener('stop', function () { stopped.push('second'); });
        window.addEventListener('stop', function () { stopped.push('third'); }, true);
        window.dispatchEvent(new Event('stop'));
        var stopOrder = stopped.join(',');

        var cancelable = new Event('cancel', { cancelable: true });
        window.addEventListener('cancel', function (event) { event.preventDefault(); });
        var canceled = window.dispatchEvent(cancelable);
        var cancelState = cancelable.defaultPrevented;

        var add = window.addEventListener;
        var badReceiver = (function () {
          try { add.call(document.body, 'x', handler); return false; }
          catch (error) { return error instanceof TypeError; }
        })();
        var argumentErrors = [
          throwsType(function () { window.addEventListener('x'); }),
          throwsType(function () { window.removeEventListener('x'); }),
          throwsType(function () { window.dispatchEvent(); }),
          throwsType(function () { add.call({}, 'x', handler); })
        ].join(',');
        ",
    )?;
    for source in [
        "duplicates === 1",
        "afterRemoval === 1",
        "once === 1",
        "captureStillRegistered === 1",
        "captureRemoved === 1",
        "objectHandled === 1",
        "stopOrder === 'third,first'",
        "canceled === false",
        "cancelState === true",
        "badReceiver",
        "argumentErrors === 'true,true,true,true'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn window_event_listeners_survive_major_collection() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var windowCalls = 0;
         window.addEventListener('gcwin', function () { windowCalls++; });",
    )?;
    realm.collect_major()?;
    eval(&mut realm, "window.dispatchEvent(new Event('gcwin'));")?;
    assert_eval(&mut realm, "windowCalls", "1")?;
    Ok(())
}
#[test]
fn dom_tree_mutations_fragments_and_error_shapes() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        var host = document.createElement('div');
        document.body.appendChild(host);
        var a = document.createElement('a');
        var b = document.createElement('b');
        var c = document.createElement('c');
        host.appendChild(a);
        host.insertBefore(b, a);
        var insertedOrder = host.childNodes.length === 2
          && host.firstChild === b && host.lastChild === a;
        var replaced = host.replaceChild(c, a);
        var replacedShape = replaced === a && a.parentNode === null
          && host.childNodes.length === 2
          && host.firstChild === b && host.lastChild === c;
        host.insertBefore(c, null);
        var nullReferenceAppends = host.lastChild === c;
        var appendedAgain = host.appendChild(b);
        var appendReturns = appendedAgain === b && host.firstChild === c;

        c.appendChild(document.createComment('note'));
        var deep = c.cloneNode(true);
        var shallow = c.cloneNode(false);
        var cloneShape = deep !== c && deep.firstChild !== null
          && deep.firstChild !== c.firstChild
          && deep.firstChild.nodeType === 8
          && deep.firstChild.data === 'note'
          && shallow.firstChild === null;
        var cloneIdentity = deep === deep
          && deep.firstChild === deep.firstChild
          && deep.cloneNode(true).firstChild !== deep.firstChild;

        var containsShape = c.contains(c)
          && c.contains(c.firstChild)
          && host.contains(c)
          && !c.contains(a)
          && !c.contains(null);

        b.remove();
        var removeShape = b.parentNode === null && host.childNodes.length === 1;
        host.appendChild(b);
        host.removeChild(b);
        var removedAgain = b.parentNode === null;

        var fragment = document.createDocumentFragment();
        var first = document.createElement('i');
        var second = document.createElement('u');
        fragment.appendChild(first);
        fragment.appendChild(second);
        var fragmentBefore = fragment.childNodes.length;
        host.insertBefore(fragment, c);
        var fragmentShape = fragmentBefore === 2
          && fragment.childNodes.length === 0
          && host.children.length === 3
          && host.children[0] === first
          && host.children[1] === second
          && host.children[2] === c
          && first.parentNode === host;

        var p = document.createElement('p');
        document.body.appendChild(p);
        p.append('x', document.createElement('em'), 'y');
        var appendShape = p.childNodes.length === 3
          && p.firstChild.nodeType === 3
          && p.firstChild.textContent === 'x'
          && p.lastChild.textContent === 'y'
          && p.children.length === 1;
        p.prepend('0');
        var prependShape = p.firstChild.textContent === '0'
          && p.childNodes.length === 4;
        var anchor = p.firstChild;
        p.prepend(anchor);
        var prependSelfStable = p.firstChild === anchor
          && p.childNodes.length === 4;
        p.replaceChildren('only', document.createElement('b'));
        var replaceChildrenShape = p.childNodes.length === 2
          && p.firstChild.textContent === 'only'
          && p.lastChild.nodeName === 'B'
          && p.children.length === 1;
        p.replaceChildren();
        var replaceChildrenEmpty = p.childNodes.length === 0
          && p.hasChildNodes() === false;

        var wrongChild = throwsType(function () { host.insertBefore(a, 1); });
        var wrongNode = throwsType(function () { host.insertBefore(1, c); });
        var missingNode = throwsType(function () { host.insertBefore(); });
        var missingReplaceChild = throwsType(function () { host.replaceChild(c); });
        var wrongContains = throwsType(function () { c.contains(1); });
        var missingContains = throwsType(function () { c.contains(); });
        var wrongDocument = throwsType(function () { document.createDocumentFragment.call({}); });
        var detachedInsert = errorName(function () {
          host.insertBefore(document.createElement('q'), document.createElement('q'));
        });
        var cycle = errorName(function () { c.appendChild(host); });
        ",
    )?;

    for source in [
        "insertedOrder",
        "replacedShape",
        "nullReferenceAppends",
        "appendReturns",
        "cloneShape",
        "cloneIdentity",
        "containsShape",
        "removeShape",
        "removedAgain",
        "fragmentShape",
        "appendShape",
        "prependShape",
        "prependSelfStable",
        "replaceChildrenShape",
        "replaceChildrenEmpty",
        "wrongChild",
        "wrongNode",
        "missingNode",
        "missingReplaceChild",
        "wrongContains",
        "missingContains",
        "wrongDocument",
        "detachedInsert === 'NotFoundError'",
        "cycle === 'HierarchyRequestError'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_comment_doctype_and_node_accessors() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        var shape = typeof document.createDocumentFragment === 'function'
          && typeof document.createComment === 'function'
          && typeof document.createDocumentType === 'function'
          && typeof document.doctype === 'object'
          && document.doctype === null
          && typeof document.body.insertBefore === 'function'
          && typeof document.body.replaceChild === 'function'
          && typeof document.body.cloneNode === 'function'
          && typeof document.body.contains === 'function'
          && typeof document.body.remove === 'function'
          && typeof document.body.hasChildNodes === 'function'
          && typeof document.body.append === 'function'
          && typeof document.body.prepend === 'function'
          && typeof document.body.replaceChildren === 'function'
          && typeof document.body.isConnected === 'boolean'
          && typeof document.body.parentElement === 'object';

        var doctype = document.createDocumentType(
          'html',
          '-//W3C//DTD HTML 4.01//EN',
          'http://www.w3.org/TR/html4/strict.dtd'
        );
        document.insertBefore(doctype, document.documentElement);
        var doctypeShape = document.doctype === doctype
          && doctype.nodeType === 10
          && doctype.nodeName === 'html'
          && doctype.name === 'html'
          && doctype.publicId === '-//W3C//DTD HTML 4.01//EN'
          && doctype.systemId === 'http://www.w3.org/TR/html4/strict.dtd'
          && doctype.textContent === null
          && doctype.parentNode === document;
        doctype.textContent = 'ignored';
        var doctypeImmutable = doctype.textContent === null && doctype.name === 'html';
        var defaultsThrow = errorName(function () {
          document.createDocumentType('html');
        }) === 'TypeError';
        var duplicate = errorName(function () {
          document.insertBefore(
            document.createDocumentType('html', '', ''),
            document.documentElement
          );
        });

        var comment = document.createComment('note');
        document.body.appendChild(comment);
        var commentShape = comment.nodeType === 8
          && comment.nodeName === '#comment'
          && comment.data === 'note'
          && comment.textContent === 'note'
          && comment.parentNode === document.body;
        comment.textContent = 'changed';
        var commentChanged = comment.data === 'changed';
        var shallowClone = comment.cloneNode();
        var cloneShape = shallowClone !== comment
          && shallowClone.nodeType === 8
          && shallowClone.data === 'changed'
          && shallowClone.parentNode === null;

        var host = document.createElement('div');
        document.body.appendChild(host);
        var x = document.createElement('x');
        var y = document.createElement('y');
        host.appendChild(x);
        host.appendChild(document.createComment('gap'));
        host.appendChild(y);
        var accessors = host.childElementCount === 2
          && host.firstElementChild === x
          && host.lastElementChild === y
          && host.children.length === 2
          && host.children[0] === x
          && host.children[1] === y
          && host.firstChild === x
          && host.lastChild === y;
        var siblings = x.nextElementSibling === y
          && y.previousElementSibling === x
          && y.previousSibling.nodeType === 8
          && x.nextSibling.nodeType === 8;
        var parents = y.parentElement === host
          && document.body.parentElement === document.documentElement
          && document.parentElement === null;
        var connected = host.isConnected
          && document.body.isConnected
          && document.isConnected
          && document.createElement('z').isConnected === false;
        var childFlags = host.hasChildNodes()
          && document.createElement('z').hasChildNodes() === false
          && document.createElement('z').childElementCount === 0;
        var wrongData = (function () {
          try {
            var getter = Object.getOwnPropertyDescriptor(
              Object.getPrototypeOf(comment), 'data'
            ).get;
            return getter.call({});
          } catch (error) { return error instanceof TypeError; }
        })();
        ",
    )?;

    for source in [
        "shape",
        "doctypeShape",
        "doctypeImmutable",
        "defaultsThrow",
        "duplicate === 'HierarchyRequestError'",
        "commentShape",
        "commentChanged",
        "cloneShape",
        "accessors",
        "siblings",
        "parents",
        "connected",
        "childFlags",
        "wrongData",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_selector_queries_scope_order_and_identity() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var app = document.createElement('div');
        app.setAttribute('id', 'app');
        app.setAttribute('class', 'root');
        document.body.appendChild(app);
        var list = document.createElement('section');
        list.setAttribute('id', 'list');
        list.setAttribute('class', 'item');
        list.setAttribute('data-x', '1');
        app.appendChild(list);
        var span = document.createElement('span');
        span.setAttribute('class', 'item leaf');
        list.appendChild(span);
        var em = document.createElement('em');
        app.appendChild(em);
        var first = document.querySelectorAll('.item')[0];
        var scopeKids = app.querySelectorAll(':scope > *');
        var closestCard = span.closest('.root');
        var shape = typeof document.querySelector === 'function'
          && typeof document.querySelectorAll === 'function'
          && typeof document.getElementsByTagName === 'function'
          && typeof document.getElementsByClassName === 'function'
          && typeof app.querySelector === 'function'
          && typeof app.querySelectorAll === 'function'
          && typeof app.getElementsByTagName === 'function'
          && typeof app.getElementsByClassName === 'function'
          && typeof app.matches === 'function'
          && typeof app.closest === 'function'
          && typeof app.getElementById === 'function';
        ",
    )?;
    for source in [
        "shape",
        "first === list",
        "document.querySelectorAll('.item').length === 2",
        "document.querySelectorAll('div span')[0] === span",
        "document.querySelector('div span') === span",
        "document.querySelector('#missing') === null",
        // An Element query never returns the scope element itself…
        "app.querySelectorAll('div').length === 0",
        // …but `:scope` still names it inside a larger selector.
        "app.querySelector(':scope') === null",
        "scopeKids.length === 2 && scopeKids[0] === list && scopeKids[1] === em",
        "app.querySelector(':scope > em') === em",
        "app.getElementById('list') === list",
        "span.getElementById('list') === null",
        "closestCard === app",
        "span.closest('.item') === span",
        "span.closest(':scope') === span",
        "span.closest('body') === document.body",
        "em.closest('.missing') === null",
        "span.matches('.item.leaf') === true",
        "span.matches('.item.leaf[data-x]') === false",
        "list.matches('[data-x=\"1\"]') === true",
        "app.getElementsByTagName('*').length === 3",
        "document.getElementsByTagName('SPAN').length === 1",
        "document.getElementsByTagName('span')[0] === span",
        "document.getElementsByClassName('item').length === 2",
        "document.getElementsByClassName('item leaf')[0] === span",
        "document.getElementsByClassName('item missing').length === 0",
        "app.getElementsByClassName('leaf').length === 1",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_selector_errors_are_syntax_and_type_errors() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var text = document.createTextNode('x');
         function errorName(fn) {
           try { fn(); return 'none'; } catch (error) { return error.name; }
         }
         function throwsType(fn) {
           try { fn(); return false; } catch (error) { return error instanceof TypeError; }
         }",
    )?;
    for source in [
        "errorName(function () { document.querySelectorAll('div['); }) === 'SyntaxError'",
        "errorName(function () { document.querySelector(''); }) === 'SyntaxError'",
        "errorName(function () { document.body.matches('div['); }) === 'SyntaxError'",
        "errorName(function () { document.body.closest('>'); }) === 'SyntaxError'",
        "errorName(function () { document.getElementsByClassName; document.querySelectorAll('div:unknown'); }) === 'SyntaxError'",
        // Query receivers must be ParentNode; element-only members must be Elements.
        "throwsType(function () { document.querySelector.call(text, 'div'); })",
        "throwsType(function () { document.querySelectorAll.call(text, 'div'); })",
        "throwsType(function () { document.getElementsByTagName.call(text, '*'); })",
        "throwsType(function () { document.getElementsByClassName.call(text, 'x'); })",
        // Fragments are ParentNode but not Document or Element.
        "throwsType(function () {
           document.getElementsByTagName.call(document.createDocumentFragment(), '*');
         })",
        "throwsType(function () { document.body.matches.call(document, 'div'); })",
        "throwsType(function () { document.body.closest.call(text, 'div'); })",
        "throwsType(function () { document.body.getElementById.call(text, 'x'); })",
        "document.body.matches('body') === true",
        // DocumentFragment is a ParentNode, so queries are valid on it.
        "(function () {
           var fragment = document.createDocumentFragment();
           fragment.appendChild(document.createElement('i'));
           return fragment.querySelector('i') !== null
             && fragment.querySelectorAll('*').length === 1
             && fragment.matches === undefined;
         })()",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// Web IDL interface objects and the `NodeList`/`HTMLCollection` shapes the
/// bridge hands to script.
///
/// Spec: WHATWG Web IDL §3.7.1 (interface objects, illegal constructors),
/// WHATWG DOM §4.4 (`Node`), §4.5 (`Document`), §4.6 (`Element`), §4.8
/// (`NodeList`), §4.9 (`HTMLCollection`), §4.10 (`CharacterData`), §4.13
/// (`DocumentType`) and WHATWG HTML §4.4 (`HTMLElement`).
#[test]
fn dom_interface_objects_and_collection_shapes() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r#"
        var div = document.createElement('div');
        document.body.appendChild(div);
        div.innerHTML = '<span class="x">a</span><i class="x">b</i>';
        var span = div.firstChild;
        var list = div.querySelectorAll('.x');
        var tags = document.getElementsByTagName('div');
        var kids = div.childNodes;
        var elems = div.children;
        var text = document.createTextNode('t');
        var comment = document.createComment('c');
        var fragment = document.createDocumentFragment();
        var doctype = document.createDocumentType('html', '', '');
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        function errorMessage(fn) {
          try { fn(); return 'none'; } catch (error) { return error.message; }
        }
        var foreachSeen = [];
        list.forEach(function (node, index, collection) {
          foreachSeen.push(index + ':' + (node === list[index]) + ':' + (collection === list));
        });
        "#,
    )?;

    for source in [
        // Interface objects exist and are functions.
        "typeof Node === 'function'",
        "typeof Document === 'function'",
        "typeof DocumentFragment === 'function'",
        "typeof Element === 'function'",
        "typeof CharacterData === 'function'",
        "typeof Text === 'function'",
        "typeof Comment === 'function'",
        "typeof DocumentType === 'function'",
        "typeof HTMLElement === 'function'",
        "typeof HTMLDivElement === 'function'",
        "typeof HTMLSpanElement === 'function'",
        "typeof HTMLUnknownElement === 'function'",
        "typeof NodeList === 'function'",
        "typeof HTMLCollection === 'function'",
        // Instances and the prototype chains.
        "document instanceof Document",
        "document instanceof Node",
        "document.documentElement instanceof Element",
        "document.documentElement instanceof HTMLElement",
        "document.body instanceof HTMLElement",
        "div instanceof HTMLDivElement",
        "div instanceof HTMLElement",
        "div instanceof Element",
        "div instanceof Node",
        "span instanceof HTMLSpanElement",
        "text instanceof Text",
        "text instanceof CharacterData",
        "text instanceof Node",
        "comment instanceof Comment",
        "comment instanceof CharacterData",
        "comment instanceof Node",
        "fragment instanceof DocumentFragment",
        "fragment instanceof Node",
        // The three Web IDL constructors create detached nodes in the
        // current document (WHATWG DOM §4.11, §4.12, §4.14).
        "new DocumentFragment() instanceof DocumentFragment",
        "new Text('x') instanceof Text",
        "new Comment('x') instanceof Comment",
        "doctype instanceof DocumentType",
        "doctype instanceof Node",
        "Object.getPrototypeOf(HTMLElement.prototype) === Element.prototype",
        "Object.getPrototypeOf(HTMLDivElement.prototype) === HTMLElement.prototype",
        "Object.getPrototypeOf(HTMLSpanElement.prototype) === HTMLElement.prototype",
        "Object.getPrototypeOf(HTMLUnknownElement.prototype) === HTMLElement.prototype",
        "Object.getPrototypeOf(Element.prototype) === Node.prototype",
        "Object.getPrototypeOf(CharacterData.prototype) === Node.prototype",
        "Object.getPrototypeOf(Text.prototype) === CharacterData.prototype",
        "Object.getPrototypeOf(Comment.prototype) === CharacterData.prototype",
        "Object.getPrototypeOf(Document.prototype) === Node.prototype",
        "Object.getPrototypeOf(DocumentFragment.prototype) === Node.prototype",
        "Object.getPrototypeOf(DocumentType.prototype) === Node.prototype",
        "Object.getPrototypeOf(HTMLDivElement) === HTMLElement",
        "Object.getPrototypeOf(NodeList.prototype) === Object.prototype",
        "Node.prototype.constructor === Node",
        "Element.prototype.constructor === Element",
        "HTMLElement.prototype.constructor === HTMLElement",
        "HTMLDivElement.prototype.constructor === HTMLDivElement",
        "Text.prototype.constructor === Text",
        "Comment.prototype.constructor === Comment",
        "Document.prototype.constructor === Document",
        "DocumentType.prototype.constructor === DocumentType",
        "NodeList.prototype.constructor === NodeList",
        "HTMLCollection.prototype.constructor === HTMLCollection",
        // Web IDL §3.7.1 attributes: `prototype` is non-writable,
        // non-enumerable, non-configurable.
        "Object.getOwnPropertyDescriptor(Node, 'prototype').writable === false",
        "Object.getOwnPropertyDescriptor(Node, 'prototype').enumerable === false",
        "Object.getOwnPropertyDescriptor(Node, 'prototype').configurable === false",
        "Object.getOwnPropertyDescriptor(Document, 'prototype').writable === false",
        "Object.getOwnPropertyDescriptor(NodeList, 'prototype').value === NodeList.prototype",
        // Calling a host-only interface object is illegal; `Document` alone
        // is constructible (WHATWG DOM §4.5 `new Document()` creates an XML
        // document with no browsing context).
        "throwsType(function () { Node(); })",
        "throwsType(function () { new Node(); })",
        "throwsType(function () { Document(); })",
        "new Document() instanceof Document",
        "throwsType(function () { Element(); })",
        "throwsType(function () { new Element(); })",
        "throwsType(function () { CharacterData(); })",
        "throwsType(function () { new CharacterData(); })",
        "throwsType(function () { DocumentType(); })",
        "throwsType(function () { new DocumentType(); })",
        "throwsType(function () { HTMLElement(); })",
        "throwsType(function () { new HTMLDivElement(); })",
        "throwsType(function () { new NodeList(); })",
        "throwsType(function () { new HTMLCollection(); })",
        "errorMessage(function () { Node(); }) === 'Illegal constructor'",
        "errorMessage(function () { new XMLDocument(); }) === 'Illegal constructor'",
        "errorMessage(function () { new HTMLDivElement(); }) === 'Illegal constructor'", // `querySelectorAll` is a NodeList, not an Array.
        "list instanceof NodeList",
        "list instanceof NodeList && !(list instanceof HTMLCollection)",
        "Array.isArray(list) === false",
        "list.length === 2",
        "list[0] === span",
        "list[1] === span.nextSibling",
        "list.item(0) === span",
        "list.item(1) === span.nextSibling",
        "list.item(2) === null",
        "list.item(-1) === null",
        "list[5] === undefined",
        "Object.keys(list).join(',') === '0,1'",
        "list.hasOwnProperty('0') === true",
        "foreachSeen.join(',') === '0:true:true,1:true:true'",
        "typeof list.forEach === 'function'",
        "typeof list.values === 'function'",
        "typeof list.keys === 'function'",
        "typeof list.entries === 'function'",
        "typeof NodeList.prototype.item === 'function'",
        "typeof Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get === 'function'",
        "[...list][0] === span && [...list].length === 2",
        "list.values().next().value === span",
        "list.keys().next().value === 0",
        "list.entries().next().value[0] === 0 && list.entries().next().value[1] === span",
        // `getElementsBy*` and `children` are HTMLCollections.
        "tags instanceof HTMLCollection",
        "tags instanceof HTMLCollection && !(tags instanceof NodeList)",
        "Array.isArray(tags) === false",
        "tags[0] === div",
        "tags.item(0) === div",
        "tags.item(99) === null",
        "typeof HTMLCollection.prototype.item === 'function'",
        "typeof HTMLCollection.prototype.namedItem === 'function'",
        "HTMLCollection.prototype.namedItem.call(tags, 'anything') === null",
        "typeof Object.getOwnPropertyDescriptor(HTMLCollection.prototype, 'length').get === 'function'",
        "elems instanceof HTMLCollection",
        "elems.length === 2",
        "elems[0] === span",
        "elems.item(1) === span.nextSibling",
        "document.body.children instanceof HTMLCollection",
        "document.children instanceof HTMLCollection",
        // `childNodes` is a live NodeList.
        "kids instanceof NodeList",
        "Array.isArray(kids) === false",
        "kids.length === 2",
        "kids[0] === span",
        "kids.item(1) === span.nextSibling",
        "document.childNodes instanceof NodeList",
        // Wrapper identity survives the collection copy.
        "list[0] === div.querySelector('.x')",
        "document.querySelectorAll('.x')[0] === span",
        "div.querySelectorAll('.x').item(1) === span.nextSibling",
        // Membership requires the collection brand, not just its prototype.
        "throwsType(function () { NodeList.prototype.item.call({}, 0); })",
        "throwsType(function () { NodeList.prototype.item.call(span, 0); })",
        "throwsType(function () {
           var length = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get;
           length.call({});
         })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// Live `childNodes`/`children`/`getElementsBy*`: the collection re-reads
/// the host on `length`, `item`, indexed reads, named lookup, and iteration,
/// while `querySelectorAll` stays a static snapshot.
///
/// Spec: WHATWG DOM §4.2.6 (`ParentNode` queries), §4.4
/// (`Node.childNodes`), §4.8 (`NodeList`), §4.9 (`HTMLCollection`), and
/// WHATWG Web IDL §3.7.4–§3.7.5 (iterable declarations).
#[test]
fn dom_collections_are_live() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var host = document.body;
        var a = document.createElement('p');
        a.setAttribute('id', 'a');
        a.setAttribute('class', 'x');
        host.appendChild(a);
        var b = document.createElement('p');
        b.setAttribute('name', 'bee');
        b.setAttribute('class', 'x');
        var kids = host.childNodes;
        var elems = host.children;
        var tags = document.getElementsByTagName('p');
        var classes = document.getElementsByClassName('x');
        var snapshot = document.querySelectorAll('p');
        var sameChildNodes = host.childNodes === kids;
        var sameChildren = host.children === elems;
        host.appendChild(b);
        host.appendChild(document.createTextNode('t'));
        var afterGrow = [kids.length, elems.length, tags.length, classes.length, snapshot.length].join(',');
        var secondKid = kids[1];
        var secondItem = kids.item(1);
        var secondTag = tags[1];
        var byId = elems.namedItem('a');
        var byName = elems.namedItem('bee');
        var noName = elems.namedItem('nope');
        var emptyName = elems.namedItem('');
        a.setAttribute('class', 'y');
        var afterReclass = [classes.length, document.getElementsByClassName('y').length].join(',');
        host.removeChild(b);
        host.removeChild(host.lastChild);
        var afterShrink = [kids.length, elems.length, tags.length, classes.length, snapshot.length].join(',');
        var missingItem = kids.item(1) === null;
        var missingIndex = kids[2] === undefined;
        var missingTag = tags[1] === undefined;
        var liveOwnKeys = Object.keys(kids).join(',');
        var liveHasZero = kids.hasOwnProperty(0);
        var liveHasTwo = kids.hasOwnProperty(2);
        var liveInZero = 0 in kids;
        var liveInTwo = 2 in kids;
        var liveIndexDesc = Object.getOwnPropertyDescriptor(kids, 0);
        var freshSnapshot = document.querySelectorAll('p').length;
        var iterated = [];
        kids.forEach(function (node, index, list) {
          iterated.push(index + ':' + (node === list[index]) + ':' + (list === kids));
        });
        var spread = [...elems];
        var c = document.createElement('p');
        host.appendChild(c);
        var afterGrowAgain = [tags.length, kids.length, elems.length].join(',');
        var d = document.createElement('p');
        d.setAttribute('name', 'a');
        host.insertBefore(d, a);
        var idBeatsName = elems.namedItem('a');
        ",
    )?;
    for source in [
        // `childNodes` and `children` are `[SameObject]`.
        "sameChildNodes && sameChildren",
        "kids !== elems",
        // Every live collection saw the appends; the `querySelectorAll`
        // snapshot did not.
        "afterGrow === '3,2,2,2,1'",
        "secondKid === b && secondItem === b && secondTag === b",
        // Named lookup: ID first, then the `name` attribute, never "".
        "byId === a && byName === b",
        "noName === null && emptyName === null",
        // A class mutation is reflected without re-querying.
        "afterReclass === '1,1'",
        // Removals shrink every live collection.
        "afterShrink === '1,1,1,0,1'",
        "missingItem && missingIndex && missingTag",
        // Web IDL own-property view of the supported indices.
        "liveOwnKeys === '0'",
        "liveHasZero && !liveHasTwo",
        "liveInZero && !liveInTwo",
        "liveIndexDesc.value === a",
        "liveIndexDesc.writable === false && liveIndexDesc.enumerable === true",
        // Iteration reads the current members, and the indexed getter backs
        // the callback's `list[index]` read.
        "iterated.join(',') === '0:true:true'",
        "spread.length === 1 && spread[0] === a",
        // The static `querySelectorAll` snapshot is unchanged by mutation.
        "snapshot.length === 1 && snapshot[0] === a",
        "freshSnapshot === 1",
        // Growth after a shrink is still live.
        "afterGrowAgain === '2,2,2'",
        // An earlier `name` match does not outrank a later ID match.
        "idBeatsName === a",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// `new DocumentFragment()`/`Text()`/`Comment()` and every `CharacterData`
/// member, including UTF-16 offsets and the Web IDL `unsigned long` wrap.
///
/// Spec: WHATWG DOM §4.10 (CharacterData), §4.11 (Text), §4.12
/// (DocumentFragment), §4.14 (Comment) and WHATWG Web IDL §3.2.7.
#[test]
fn dom_character_data_members_and_constructors() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var fragment = new DocumentFragment();
        var text = new Text('test');
        var comment = new Comment('note');
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        ",
    )?;

    for source in [
        // The three constructible interfaces create detached nodes in the
        // current document; the rest stay host-only.
        "fragment instanceof DocumentFragment && fragment.parentNode === null",
        "new DocumentFragment().ownerDocument === document",
        "text instanceof Text && text instanceof CharacterData",
        "text.ownerDocument === document && text.parentNode === null",
        "comment instanceof Comment && comment.data === 'note'",
        "new Text().data === '' && new Comment().data === ''",
        "new Text(undefined).data === ''",
        "new Text(null).data === 'null'",
        "new Text(42).data === '42'",
        "throwsType(function () { Text('x'); })",
        "throwsType(function () { DocumentFragment(); })",
        "throwsType(function () { new Node(); })",
        "throwsType(function () { new Element(); })",
        "throwsType(function () { new CharacterData(); })",
        "throwsType(function () { new DocumentType(); })",
        "throwsType(function () { new XMLDocument(); })",
        "throwsType(function () { new HTMLElement(); })",
        "throwsType(function () { new HTMLDivElement(); })",
        // data and length, including `[LegacyNullToEmptyString]`.
        "text.data === 'test' && text.length === 4",
        "(text.data = null, text.data === '' && text.length === 0)",
        "(text.data = undefined, text.data === 'undefined' && text.length === 9)",
        "(text.data = 0, text.data === '0' && text.length === 1)",
        "(text.data = '\\u{1F320}x', text.length === 3)",
        // UTF-16 code units: one astral character is two units.
        "(text.data = '\\u{1F320}', text.substringData(1, 1) === '\\uDF20')",
        // appendData/insertData/deleteData/replaceData/substringData.
        "(text.data = 'test', text.appendData('bar'), text.data === 'testbar')",
        "(text.data = 'test', text.insertData(2, 'XY'), text.data === 'teXYst')",
        "(text.data = 'test', text.deleteData(1, 2), text.data === 'tt')",
        "(text.data = 'test', text.replaceData(1, 2, 'AB'), text.data === 'tABt')",
        "(text.data = 'test', text.substringData(1, 2) === 'es')",
        "(text.data = 'test', text.substringData(2, 20) === 'st')",
        "(text.data = 'test', text.substringData(4, 0) === '')",
        // Web IDL `unsigned long`: a negative count wraps to 2^32-1 and
        // therefore runs to the end of the data.
        "(text.data = 'test', text.substringData(0, -1) === 'test')",
        "(text.data = 'test', text.deleteData(0, -1), text.data === '')",
        "(text.data = 'test', text.replaceData(2, -1, 'yo'), text.data === 'teyo')",
        // Out-of-range and missing arguments.
        "errorName(function () { text.substringData(5, 0); }) === 'IndexSizeError'",
        "errorName(function () { text.insertData(5, 'x'); }) === 'IndexSizeError'",
        "errorName(function () { text.deleteData(-1, 0); }) === 'IndexSizeError'",
        "errorName(function () { text.replaceData(-1, 0, ''); }) === 'IndexSizeError'",
        "throwsType(function () { text.appendData(); })",
        "throwsType(function () { text.substringData(0); })",
        "throwsType(function () { text.insertData(0); })",
        // Only CharacterData receivers have the members.
        "throwsType(function () {
           CharacterData.prototype.appendData.call(document.createElement('div'), 'x');
         })",
        "throwsType(function () {
           Object.getOwnPropertyDescriptor(CharacterData.prototype, 'data').get.call(document);
         })",
        "errorName(function () {
           CharacterData.prototype.substringData.call(new Comment('x'), 9, 0);
         }) === 'IndexSizeError'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// `Text.splitText()` and `Node.normalize()` over the bridge.
///
/// Spec: WHATWG DOM §4.11 (split a `Text` node) and §4.4 (`normalize()`).
/// The test host mirrors `ae-dom`'s live range steps, so a registered range
/// must follow the split and the merge instead of staying a snapshot.
#[test]
fn dom_split_text_and_normalize() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var parent = document.createElement('div');
        document.body.appendChild(parent);
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        ",
    )?;

    for source in [
        // `splitText` is a `Text` member with Web IDL's required argument.
        "typeof new Comment('x').splitText === 'undefined'",
        "typeof Object.getOwnPropertyDescriptor(Text.prototype, 'splitText').value === 'function'",
        "throwsType(function () { Text.prototype.splitText.call(new Comment('x'), 0); })",
        "throwsType(function () { Text.prototype.splitText.call(document.createElement('div'), 0); })",
        "throwsType(function () { new Text('abc').splitText(); })",
        "errorName(function () { new Text('abc').splitText(4); }) === 'IndexSizeError'",
        // The split keeps the head, returns the tail, and a detached node
        // still splits (§4.11 step 7 guards only the insertion).
        "(function () { var text = new Text('abcdef'); var tail = text.splitText(2);\
           return text.data === 'ab' && tail.data === 'cdef' &&\
             tail.parentNode === null && tail instanceof Text; })()",
        // A linked split inserts the tail after the original and moves a
        // range point that sat past the split offset.
        "(function () { var text = new Text('abcdef'); parent.appendChild(text);\
           var range = document.createRange();\
           range.setStart(text, 4); range.setEnd(text, 5);\
           var tail = text.splitText(3);\
           return text.data === 'abc' && tail.data === 'def' &&\
             text.nextSibling === tail && tail.previousSibling === text &&\
             range.startContainer === tail && range.startOffset === 1 &&\
             range.endContainer === tail && range.endOffset === 2; })()",
        // A parent-index point at the insertion slot advances by one.
        "(function () { parent.textContent = ''; var head = new Text('xy');\
           parent.appendChild(head); var slot = document.createRange();\
           slot.setStart(parent, 1); slot.setEnd(parent, 1);\
           var tail = head.splitText(1);\
           return slot.startContainer === parent && slot.startOffset === 2 &&\
             tail.parentNode === parent && parent.childNodes.length === 2; })()",
        // normalize() drops the empty text and merges the rest.
        "(function () { parent.textContent = ''; parent.appendChild(new Text(''));\
           parent.appendChild(new Text('ab')); parent.appendChild(new Text('cd'));\
           parent.normalize();\
           return parent.childNodes.length === 1 && parent.firstChild.data === 'abcd'; })()",
        // A live range that spans merged nodes keeps its position.
        "(function () { parent.textContent = '';\
           parent.appendChild(new Text('A')); parent.appendChild(new Text('BB'));\
           parent.appendChild(new Text('CCC')); parent.appendChild(new Text('DDDD'));\
           var span = document.createRange();\
           span.setStart(parent.childNodes[0], 0);\
           span.setEnd(parent.childNodes[3], 4);\
           parent.normalize();\
           return span.startContainer === parent.firstChild && span.startOffset === 0 &&\
             span.endContainer === parent.firstChild && span.endOffset === 10; })()",
        // A parent-index point inside the run becomes an offset in the
        // merged node (§4.4 step 6.3).
        "(function () { parent.textContent = '';\
           parent.appendChild(document.createElement('span'));\
           parent.appendChild(new Text('A')); parent.appendChild(new Text('BB'));\
           parent.appendChild(new Text('CCC')); parent.appendChild(new Text('DDDD'));\
           parent.appendChild(document.createElement('span'));\
           var indices = document.createRange();\
           indices.setStart(parent, 3); indices.setEnd(parent, 4);\
           parent.normalize();\
           return indices.startContainer === parent.childNodes[1] &&\
             indices.startOffset === 3 && indices.endContainer === parent.childNodes[1] &&\
             indices.endOffset === 6; })()",
        // normalize() is a Node member, so every wrapper has it.
        "typeof document.normalize === 'function' && typeof new Comment('x').normalize === 'function'",
        "document.normalize() === undefined && parent.normalize() === undefined",
        // A comment breaks a text run and is never merged.
        "(function () { parent.textContent = ''; parent.appendChild(new Text('a'));\
           parent.appendChild(new Comment('-')); parent.appendChild(new Text('b'));\
           parent.normalize();\
           return parent.childNodes.length === 3 && parent.childNodes[0].data === 'a' &&\
             parent.childNodes[2].data === 'b'; })()",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// `ChildNode.before`/`after`/`replaceWith` ordering, string conversion, and
/// fragment movement.
///
/// Spec: WHATWG DOM §4.2.4 and §4.4 ("converting nodes into a node").
#[test]
fn dom_child_node_before_after_replace_with() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function build(names) {
          var parent = document.createElement('div');
          for (var i = 0; i < names.length; i++) {
            parent.appendChild(document.createElement(names[i]));
          }
          return parent;
        }
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        ",
    )?;

    for source in [
        // before: no arguments is a no-op; strings become Text nodes.
        "(function () { var p = build(['a']); p.firstChild.before(); return p.innerHTML === '<a></a>'; })()",
        "(function () { var p = build(['a']); p.firstChild.before('x'); return p.innerHTML === 'x<a></a>'; })()",
        "(function () { var p = build(['a']); p.firstChild.before(null); return p.innerHTML === 'null<a></a>'; })()",
        "(function () { var p = build(['a']); p.firstChild.before('x', 'y'); return p.innerHTML === 'xy<a></a>'; })()",
        // A node without a parent ignores before/after/replaceWith.
        "(function () { var d = document.createElement('div'); d.before('x'); d.after('y'); d.replaceWith('z'); return d.parentNode === null; })()",
        // Sibling arguments are excluded from the viable sibling.
        "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[2], p.childNodes[0]); return p.innerHTML === '<c></c><a></a><b></b>'; })()",
        "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[0]); return p.innerHTML === '<a></a><b></b><c></c>'; })()",
        "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[2], 'x'); return p.innerHTML === '<a></a><c></c>x<b></b>'; })()",
        // A fragment argument moves its children, in order.
        "(function () { var p = build(['a']); var f = document.createDocumentFragment(); f.appendChild(document.createElement('x')); f.appendChild(document.createElement('y')); p.firstChild.before(f, 'z'); return p.innerHTML === '<x></x><y></y>z<a></a>'; })()",
        // after: text, elements, and the end of the list.
        "(function () { var p = build(['a', 'b']); p.firstChild.after('x', 'y'); return p.innerHTML === '<a></a>xy<b></b>'; })()",
        "(function () { var p = build(['a']); p.firstChild.after('x'); return p.innerHTML === '<a></a>x'; })()",
        "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].after(p.firstChild); return p.innerHTML === '<b></b><a></a><c></c>'; })()",
        // replaceWith: strings, multiple nodes, self, and nothing.
        "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].replaceWith('x', 'y'); return p.innerHTML === '<a></a>xy<c></c>'; })()",
        "(function () { var p = build(['a', 'b']); p.firstChild.replaceWith(p.firstChild); return p.innerHTML === '<a></a><b></b>'; })()",
        "(function () { var p = build(['a', 'b']); p.firstChild.replaceWith(); return p.innerHTML === '<b></b>'; })()",
        "(function () { var p = build(['a']); var f = document.createDocumentFragment(); f.appendChild(document.createElement('x')); p.firstChild.replaceWith(f); return p.innerHTML === '<x></x>'; })()",
        // Text and Comment are ChildNode too.
        "(function () { var p = build(['a']); var t = document.createTextNode('t'); p.appendChild(t); t.before('x'); return p.innerHTML === '<a></a>xt'; })()",
        "(function () { var p = build(['a']); var c = document.createComment('c'); p.appendChild(c); c.after('x'); return p.innerHTML === '<a></a><!--c-->x'; })()",
        // A document root is not a ChildNode receiver for these members.
        "throwsType(function () { Element.prototype.before.call(document, 'x'); })",
        "throwsType(function () { CharacterData.prototype.after.call(document, 'x'); })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// `Element.classList` as a live, identity-stable `DOMTokenList`.
///
/// Spec: WHATWG DOM §4.6 (`classList` is `[SameObject, PutForwards=value]`)
/// and §7.1 (token list algorithms and error names).
#[test]
fn dom_class_list_is_a_live_token_list() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var element = document.createElement('div');
        var list = element.classList;
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        function seen(list) {
          var out = [];
          list.forEach(function (token, index, self) {
            out.push(index + ':' + token + ':' + (self === list));
          });
          return out.join(',');
        }
        ",
    )?;

    for source in [
        "list instanceof DOMTokenList",
        "element.classList === list",
        "list.length === 0 && list.value === '' && list.toString() === ''",
        // Reflection in both directions.
        "(element.setAttribute('class', '  a  a b  '), list.length === 2 && list[0] === 'a' && list.item(1) === 'b')",
        "(list.value === '  a  a b  ')",
        "(list.add('c'), element.getAttribute('class') === 'a b c')",
        "(list.remove('a'), element.getAttribute('class') === 'b c')",
        "(list.remove('b', 'c'), element.getAttribute('class') === '')",
        "(list.length === 0 && element.hasAttribute('class') === true)",
        "(element.removeAttribute('class'), list.length === 0 && list.value === '')",
        // add is idempotent and runs the update steps.
        "(element.setAttribute('class', 'a a a  b'), list.add('a'), element.getAttribute('class') === 'a b')",
        "(element.setAttribute('class', ''), list.add('a', 'a'), element.getAttribute('class') === 'a')",
        // item and the indexed getter.
        "(element.setAttribute('class', 'x y'), list.item(0) === 'x' && list.item(1) === 'y' && list.item(2) === null)",
        "(element.setAttribute('class', 'x y'), list[0] === 'x' && list[1] === 'y' && list[2] === undefined)",
        "(list.item(-1) === null && list[-1] === undefined && list.item(0xffffffff) === null)",
        // contains does not validate its token.
        "(element.setAttribute('class', 'a b'), list.contains('a') === true && list.contains('') === false && list.contains('a ') === false)",
        // toggle, including the three-state force.
        "(element.setAttribute('class', 'a'), list.toggle('a') === false && element.getAttribute('class') === '')",
        "(element.setAttribute('class', 'a'), list.toggle('b') === true && element.getAttribute('class') === 'a b')",
        "(element.setAttribute('class', 'a a a'), list.toggle('a', true) === true && element.getAttribute('class') === 'a a a')",
        "(element.setAttribute('class', 'a'), list.toggle('b', false) === false && element.getAttribute('class') === 'a')",
        "(element.setAttribute('class', 'a'), list.toggle('b', null) === false && element.getAttribute('class') === 'a')",
        // replace: membership first, then the Infra "replace within" order.
        "(element.setAttribute('class', 'a b c'), list.replace('c', 'a') === true && element.getAttribute('class') === 'a b')",
        "(element.setAttribute('class', 'c b a'), list.replace('c', 'a') === true && element.getAttribute('class') === 'a b')",
        "(element.setAttribute('class', 'a b'), list.replace('c', 'a') === false && element.getAttribute('class') === 'a b')",
        "(element.setAttribute('class', 'a a a  b'), list.replace('a', 'a') === true && element.getAttribute('class') === 'a b')",
        // value writes the attribute verbatim.
        "(list.value = '  m  n ', element.getAttribute('class') === '  m  n ' && list.length === 2)",
        // PutForwards=value: assigning to classList writes the class attribute.
        "(element.classList = 'p q', element.getAttribute('class') === 'p q' && element.classList === list)",
        // Iteration is live over the current tokens.
        "(element.setAttribute('class', 'k1 k2'), seen(list) === '0:k1:true,1:k2:true')",
        "(element.setAttribute('class', 'k1 k2'), [...list].join(',') === 'k1,k2')",
        "(element.setAttribute('class', 'k1 k2'), list.keys().next().value === 0 && list.entries().next().value[1] === 'k1')",
        // Token validation: empty is SyntaxError, ASCII whitespace is
        // InvalidCharacterError, and no mutation happens on throw.
        "(element.setAttribute('class', 'a'), errorName(function () { list.add(''); }) === 'SyntaxError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.add('b c'); }) === 'InvalidCharacterError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.remove('\\t'); }) === 'InvalidCharacterError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.toggle(' '); }) === 'InvalidCharacterError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.replace('', 'b'); }) === 'SyntaxError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.replace('a', ''); }) === 'SyntaxError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.replace(' ', ''); }) === 'SyntaxError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.replace('a', 'b c'); }) === 'InvalidCharacterError')",
        "(element.setAttribute('class', 'a'), errorName(function () { list.add('x', ' '); }) === 'InvalidCharacterError' && element.getAttribute('class') === 'a')",
        // One wrapper per element and none for a non-element receiver.
        "document.createElement('div').classList !== list",
        "throwsType(function () { list.add.call(element, 'x'); })",
        "throwsType(function () { Object.getOwnPropertyDescriptor(Element.prototype, 'classList').get.call(new Text('x')); })",
        "throwsType(function () { new DOMTokenList(); })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
/// `document.implementation`, `Element.hasAttributes`, `insertAdjacent*`, and
/// `DocumentFragment.getElementById`.
///
/// Spec: WHATWG DOM §4.7 (DOMImplementation), §4.6 (`hasAttributes`,
/// `insertAdjacentElement`/`Text`), DOM Parsing (`insertAdjacentHTML`), and
/// §4.2.5 (`NonElementParentNode.getElementById`).
#[test]
fn dom_implementation_insert_adjacent_and_fragment_lookup() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var implementation = document.implementation;
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        function build(names) {
          var parent = document.createElement('div');
          for (var i = 0; i < names.length; i++) {
            parent.appendChild(document.createElement(names[i]));
          }
          return parent;
        }
        function wrap(parent) {
          var host = document.createElement('div');
          host.appendChild(parent);
          return host;
        }
        ",
    )?;

    for source in [
        // DOMImplementation identity and legacy hasFeature.
        "implementation === document.implementation",
        "implementation instanceof DOMImplementation",
        "implementation.hasFeature() === true",
        "implementation.hasFeature('Core', '2.0') === true",
        "implementation.hasFeature('Anything', 'nonsense') === true",
        "typeof implementation.createDocumentType === 'function'",
        // createDocumentType builds a detached doctype through the host.
        "(function () {
           var doctype = implementation.createDocumentType('html', 'pub', 'sys');
           return doctype instanceof DocumentType && doctype.name === 'html'
             && doctype.publicId === 'pub' && doctype.systemId === 'sys'
             && doctype.ownerDocument === document;
         })()",
        "throwsType(function () { implementation.createDocumentType('html'); })",
        "throwsType(function () { implementation.createDocumentType(); })",
        // Multi-document factories are not supported, and required
        // arguments are still checked first.
        "errorName(function () { implementation.createDocument('http://www.w3.org/1999/xhtml', 'html'); }) === 'NotSupportedError'",
        "errorName(function () { implementation.createHTMLDocument('title'); }) === 'NotSupportedError'",
        "throwsType(function () { implementation.createDocument(); })",
        // Brands and illegal construction.
        "throwsType(function () { new DOMImplementation(); })",
        "throwsType(function () { implementation.hasFeature.call(document); })",
        "throwsType(function () { Object.getOwnPropertyDescriptor(Document.prototype, 'implementation').get.call(document.body); })",
        // hasAttributes.
        "(function () {
           var element = document.createElement('div');
           var empty = !element.hasAttributes();
           element.setAttribute('id', 'x');
           var present = element.hasAttributes();
           element.removeAttribute('id');
           return empty && present && !element.hasAttributes();
         })()",
        // insertAdjacentElement's four positions.
        "(function () {
           var anchor = build(['a']);
           var host = wrap(anchor);
           var before = document.createElement('b');
           anchor.insertAdjacentElement('beforebegin', before);
           return host.innerHTML === '<b></b><div><a></a></div>';
         })()",
        "(function () {
           var anchor = build(['a']);
           var after = document.createElement('b');
           anchor.insertAdjacentElement('beforeEnd', after);
           return anchor.innerHTML === '<a></a><b></b>' && after.parentNode === anchor;
         })()",
        "(function () {
           var anchor = build(['a']);
           var first = document.createElement('b');
           anchor.insertAdjacentElement('AFTERBEGIN', first);
           return anchor.innerHTML === '<b></b><a></a>';
         })()",
        "(function () {
           var anchor = build(['a']);
           var host = wrap(anchor);
           var after = document.createElement('b');
           anchor.insertAdjacentElement('afterend', after);
           return host.innerHTML === '<div><a></a></div><b></b>';
         })()",
        "(function () {
           var anchor = build(['a']);
           return anchor.insertAdjacentElement('beforebegin', document.createElement('b')) === null;
         })()",
        // insertAdjacentText inserts one Text node.
        "(function () {
           var anchor = build(['a']);
           anchor.insertAdjacentText('beforeend', 'x');
           var host = wrap(anchor);
           anchor.insertAdjacentText('afterbegin', 'y');
           return anchor.innerHTML === 'y<a></a>x' && host.innerHTML === '<div>y<a></a>x</div>';
         })()",
        // insertAdjacentHTML parses through the host's fragment parser.
        "(function () {
           var anchor = build(['a']);
           anchor.insertAdjacentHTML('beforeend', '<b></b>text');
           return anchor.innerHTML === '<a></a><b></b>text';
         })()",
        "(function () {
           var anchor = build(['a']);
           anchor.insertAdjacentHTML('afterbegin', '<b></b>');
           return anchor.innerHTML === '<b></b><a></a>';
         })()",
        // Invalid positions are SyntaxError on all three methods, and a
        // document parent is a hierarchy failure for elements.
        "errorName(function () { build(['a']).insertAdjacentElement('nope', document.createElement('b')); }) === 'SyntaxError'",
        "errorName(function () { build(['a']).insertAdjacentText('nope', 'x'); }) === 'SyntaxError'",
        "errorName(function () { build(['a']).insertAdjacentHTML('nope', '<b></b>'); }) === 'SyntaxError'",
        "errorName(function () { document.documentElement.insertAdjacentElement('beforebegin', document.createElement('b')); }) === 'HierarchyRequestError'",
        // insertAdjacentElement takes an Element, not any Node.
        "throwsType(function () { build(['a']).insertAdjacentElement('beforeend', new Text('x')); })",
        // DocumentFragment.getElementById is a scoped, tree-order first match.
        "(function () {
           var fragment = document.createDocumentFragment();
           if (typeof fragment.getElementById !== 'function') { return false; }
           if (fragment.getElementById('missing') !== null) { return false; }
           var first = document.createElement('div');
           first.id = 'target';
           var second = document.createElement('span');
           second.setAttribute('id', 'target');
           var nested = document.createElement('i');
           nested.setAttribute('id', 'nested');
           first.appendChild(nested);
           fragment.appendChild(first);
           fragment.appendChild(second);
           return fragment.getElementById('target') === first
             && fragment.getElementById('nested') === nested
             && fragment.getElementById('') === null;
         })()",
        // An element-scoped lookup does not see itself.
        "(function () {
           var outer = document.createElement('div');
           outer.setAttribute('id', 'outer');
           var inner = document.createElement('span');
           inner.setAttribute('id', 'inner');
           outer.appendChild(inner);
           return outer.getElementById('inner') === inner && outer.getElementById('outer') === null;
         })()",
        "throwsType(function () { DocumentFragment.prototype.getElementById.call(new Text('x'), 'x'); })",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_namespace_element_and_attribute_surfaces() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var urn = 'urn:x';
         var el = document.createElementNS(urn, 'p:div');
         function throwsName(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }",
    )?;

    for source in [
        // Method shape: two required arguments, spec names and lengths.
        "typeof document.createElementNS === 'function'",
        "document.createElementNS.length === 2",
        "Element.prototype.setAttributeNS.length === 3",
        "Element.prototype.getAttributeNS.length === 2",
        "Element.prototype.removeAttributeNS.length === 2",
        "Element.prototype.hasAttributeNS.length === 2",
        // Arbitrary namespace data reaches prefix/localName/tagName/nodeName.
        "el.prefix === 'p'",
        "el.localName === 'div'",
        "el.tagName === 'p:div'",
        "el.nodeName === 'p:div'",
        "el.namespaceURI === 'urn:x'",
        "Object.getPrototypeOf(el) === Element.prototype",
        // HTML namespace keeps the fast path and uppercases tagName.
        "document.createElementNS('http://www.w3.org/1999/xhtml', 'span').tagName === 'SPAN'",
        "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').tagName === 'HTML:SPAN'",
        "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').prefix === 'html'",
        "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').localName === 'span'",
        // Null and empty namespaces are the null namespace.
        "document.createElementNS(null, 'div').namespaceURI === null",
        "document.createElementNS(undefined, 'div').namespaceURI === null",
        "document.createElementNS('', 'div').namespaceURI === null",
        // Error mapping.
        "throwsName(function () { document.createElementNS('urn:x', '1bad'); }) === 'InvalidCharacterError'",
        "throwsName(function () { document.createElementNS(null, 'p:div'); }) === 'NamespaceError'",
        "throwsName(function () { document.createElementNS('urn:x', 'xml:lang'); }) === 'NamespaceError'",
        "throwsName(function () { document.createElement('div').setAttributeNS(null, 'p:a', 'v'); }) === 'NamespaceError'",
        // Namespaced attribute identity and lookup.
        "el.setAttributeNS('urn:one', 'a:name', '1'); el.setAttributeNS('urn:two', 'b:name', '2'); true",
        "el.getAttributeNS('urn:one', 'name') === '1'",
        "el.getAttributeNS('urn:two', 'name') === '2'",
        "el.getAttributeNS('urn:three', 'name') === null",
        "el.hasAttributeNS('urn:one', 'name') === true",
        "el.hasAttributeNS('urn:three', 'name') === false",
        "el.getAttributeNS('urn:one', 'a:name') === null",
        "el.getAttributeNames().join(',') === 'a:name,b:name'",
        // The snapshot carries the Attr-shaped reflection members.
        "el.attributes.length === 2",
        "el.attributes[0].name === 'a:name'",
        "el.attributes[0].localName === 'name'",
        "el.attributes[0].prefix === 'a'",
        "el.attributes[0].namespaceURI === 'urn:one'",
        "el.attributes[0].value === '1'",
        // setAttribute compares qualified names across namespaces.
        "el.setAttribute('a:name', 'qualified'); el.getAttributeNS('urn:one', 'name') === 'qualified'",
        // Removal is by (namespace, local name).
        "el.removeAttributeNS('urn:one', 'name'); el.hasAttributeNS('urn:one', 'name') === false && el.getAttributeNS('urn:two', 'name') === '2'",
        // Wrong receivers are TypeErrors, not DOMExceptions.
        "throwsName(function () { Document.prototype.createElementNS.call(document.body, 'urn:x', 'p:div'); }) === 'TypeError'",
        "throwsName(function () { Element.prototype.setAttributeNS.call(document, 'urn:x', 'p:a', 'v'); }) === 'TypeError'",
        "throwsName(function () { Element.prototype.getAttributeNS.call(document.createTextNode('x'), 'urn:x', 'a'); }) === 'TypeError'",
        "throwsName(function () { Element.prototype.hasAttributeNS.call({}, 'urn:x', 'a'); }) === 'TypeError'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_range_interface_shape_and_construction() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    for source in [
        "typeof Range === 'function'",
        "typeof StaticRange === 'function'",
        "Range.length === 0",
        "StaticRange.length === 1",
        "Range.prototype.constructor === Range",
        "Reflect.ownKeys(Range.prototype).includes(Symbol.toStringTag)",
        "Range.START_TO_START === 0 && Range.START_TO_END === 1 && \
         Range.END_TO_END === 2 && Range.END_TO_START === 3",
        "Range.prototype.START_TO_START === 0 && Range.prototype.START_TO_END === 1 && \
         Range.prototype.END_TO_END === 2 && Range.prototype.END_TO_START === 3",
        "typeof document.createRange === 'function'",
        "Object.prototype.toString.call(new Range()) === '[object Range]'",
        "Object.prototype.toString.call(document.createRange()) === '[object Range]'",
        "document.createRange() instanceof Range",
        "document.createRange() instanceof StaticRange === false",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    eval(
        &mut realm,
        "var fresh = new Range();
         function throwsName(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         var illegal = false;
         try { Range(); } catch (error) { illegal = error instanceof TypeError; }",
    )?;
    for source in [
        "illegal",
        "fresh.startContainer === document",
        "fresh.startOffset === 0",
        "fresh.endContainer === document",
        "fresh.endOffset === 0",
        "fresh.collapsed === true",
        "fresh.commonAncestorContainer === document",
        "document.createRange() !== document.createRange()",
        "document.createRange() !== document.createRange().cloneRange()",
        "throwsName(function () { Range.prototype.startContainer.call({}); }) === 'TypeError'",
        "throwsName(function () { Range.prototype.setStart.call(new StaticRange({ \
             startContainer: document, startOffset: 0, endContainer: document, endOffset: 0 \
         }), document, 0); }) === 'TypeError'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn dom_range_boundary_points_setters_and_collapse() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var host = document.createElement('div');
         var text = document.createTextNode('abcdef');
         host.appendChild(text);
         document.body.appendChild(host);
         var range = document.createRange();
         range.setStart(text, 1);
         var afterStart = [range.startContainer === text, range.startOffset,
                           range.endContainer === text, range.endOffset, range.collapsed];
         range.setEnd(text, 4);
         var afterEnd = [range.startOffset, range.endOffset, range.collapsed, range.toString()];
         // Reversing the end before the start collapses both to the new point.
         range.setEnd(text, 0);
         var reversed = [range.startOffset, range.endOffset, range.collapsed];
         range.setStart(host, 0);
         range.setEnd(host, 1);
         var selected = [range.startContainer === host, range.startOffset, range.endOffset,
                         range.collapsed, range.commonAncestorContainer === host, range.toString()];
         range.collapse(true);
         var collapsedStart = [range.startOffset, range.endOffset, range.collapsed];
         range.collapse();
         var collapsedDefault = [range.startOffset, range.endOffset, range.collapsed];",
    )?;

    assert_eval(&mut realm, "afterStart.join(',')", "true,1,true,1,true")?;
    assert_eval(&mut realm, "afterEnd.join(',')", "1,4,false,bcd")?;
    assert_eval(&mut realm, "reversed.join(',')", "0,0,true")?;
    assert_eval(
        &mut realm,
        "selected.join(',')",
        "true,0,1,false,true,abcdef",
    )?;
    assert_eval(&mut realm, "collapsedStart.join(',')", "0,0,true")?;
    // `collapse()` defaults to `toStart = false`, the spec's default.
    assert_eval(&mut realm, "collapsedDefault.join(',')", "0,0,true")?;

    // out-of-range offsets and doctype containers
    eval(
        &mut realm,
        "var doctype = document.implementation.createDocumentType('html', '', '');
         function nameOf(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         var beyond = nameOf(function () { range.setStart(text, 7); });
         var negative = nameOf(function () { range.setStart(text, -1); });
         var wrongKind = nameOf(function () { range.setStart(doctype, 0); });
         // Web IDL wraps a negative offset to an unsigned long.
         var wrapped = range.startOffset;",
    )?;
    assert_eval(&mut realm, "beyond", "IndexSizeError")?;
    // `-1` wraps to 4294967295, which is still past the node's length.
    assert_eval(&mut realm, "negative", "IndexSizeError")?;
    assert_eval(&mut realm, "wrongKind", "InvalidNodeTypeError")?;
    assert_eval(&mut realm, "wrapped", "0")?;

    // before/after setters use the parent's child index.
    eval(
        &mut realm,
        "var block = document.createElement('div');
         var first = document.createTextNode('a');
         var middle = document.createTextNode('b');
         var last = document.createTextNode('c');
         block.appendChild(first);
         block.appendChild(middle);
         block.appendChild(last);
         document.body.appendChild(block);
         var sibling = document.createRange();
         sibling.setStartBefore(middle);
         sibling.setEndAfter(middle);
         var beforeAfter = [sibling.startOffset, sibling.endOffset, sibling.toString()];
         sibling.setStartAfter(last);
         var single = [sibling.startOffset, sibling.endOffset, sibling.collapsed];",
    )?;
    assert_eval(&mut realm, "beforeAfter.join(',')", "1,2,b")?;
    assert_eval(&mut realm, "single.join(',')", "3,3,true")?;
    Ok(())
}
#[test]
fn dom_range_select_node_and_compare_modes() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var host = document.createElement('div');
         var text = document.createTextNode('abcdef');
         var span = document.createElement('span');
         span.appendChild(document.createTextNode('hi'));
         host.appendChild(text);
         host.appendChild(span);
         document.body.appendChild(host);

         var range = document.createRange();
         range.selectNode(span);
         var selectedNode = [range.startContainer === host, range.startOffset,
                             range.endContainer === host, range.endOffset, range.toString()];
         range.selectNodeContents(span);
         var selectedContents = [range.startContainer === span, range.startOffset,
                                 range.endOffset, range.toString()];
         range.selectNodeContents(text);
         var selectedText = [range.startOffset, range.endOffset, range.collapsed];

         var left = document.createRange();
         left.setStart(text, 1);
         left.setEnd(text, 4);
         var right = document.createRange();
         right.setStart(text, 2);
         right.setEnd(text, 5);
         var points = [left.comparePoint(text, 0), left.comparePoint(text, 3),
                       left.comparePoint(text, 6), left.comparePoint(host, 0),
                       left.comparePoint(host, 2)];
         var modes = [
           left.compareBoundaryPoints(Range.START_TO_START, right),
           left.compareBoundaryPoints(Range.START_TO_END, right),
           left.compareBoundaryPoints(Range.END_TO_END, right),
           left.compareBoundaryPoints(Range.END_TO_START, right),
         ];
         var invalid = false;
         try { left.compareBoundaryPoints(9, right); }
         catch (error) { invalid = error.name === 'NotSupportedError'; }
         var wrongType = false;
         try { left.compareBoundaryPoints(Range.START_TO_START, {}); }
         catch (error) { wrongType = error instanceof TypeError; }",
    )?;

    assert_eval(&mut realm, "selectedNode.join(',')", "true,1,true,2,hi")?;
    assert_eval(&mut realm, "selectedContents.join(',')", "true,0,1,hi")?;
    assert_eval(&mut realm, "selectedText.join(',')", "0,6,false")?;
    assert_eval(&mut realm, "points.join(',')", "-1,0,1,-1,1")?;
    assert_eval(&mut realm, "modes.join(',')", "-1,1,-1,-1")?;
    assert_eval(&mut realm, "invalid", "true")?;
    assert_eval(&mut realm, "wrongType", "true")?;

    // Ranges in different trees are WrongDocumentError for comparePoint and
    // compareBoundaryPoints, and `false` for isPointInRange/intersectsNode.
    eval(
        &mut realm,
        "var other = document.createDocumentFragment();
         var stray = document.createTextNode('zz');
         other.appendChild(stray);
         var elsewhere = document.createRange();
         elsewhere.selectNodeContents(stray);
         function nameOf(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         var pointError = nameOf(function () { left.comparePoint(stray, 0); });
         var boundaryError = nameOf(function () {
           left.compareBoundaryPoints(Range.START_TO_START, elsewhere);
         });
         var notInside = left.isPointInRange(stray, 0);
         var noIntersection = left.intersectsNode(stray);",
    )?;
    assert_eval(&mut realm, "pointError", "WrongDocumentError")?;
    assert_eval(&mut realm, "boundaryError", "WrongDocumentError")?;
    assert_eval(&mut realm, "notInside", "false")?;
    assert_eval(&mut realm, "noIntersection", "false")?;
    Ok(())
}
#[test]
fn dom_range_clone_extract_delete_and_fragments() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var block = document.createElement('div');
         var first = document.createTextNode('ab');
         var bold = document.createElement('b');
         bold.appendChild(document.createTextNode('cd'));
         var last = document.createTextNode('ef');
         block.appendChild(first);
         block.appendChild(bold);
         block.appendChild(last);
         document.body.appendChild(block);

         var cloneRange = document.createRange();
         cloneRange.setStart(first, 1);
         cloneRange.setEnd(last, 1);
         var clone = cloneRange.cloneContents();
         var cloneShape = [clone.nodeType, clone.textContent, block.textContent,
                           cloneRange.startOffset, cloneRange.endOffset];

         // A fragment is a real host node: appendChild and selectors work.
         var holder = document.createElement('section');
         holder.appendChild(clone);
         var holderShape = [holder.textContent, holder.querySelector('b').textContent,
                            holder.childNodes.length];

         var extractedRange = document.createRange();
         extractedRange.setStart(first, 1);
         extractedRange.setEnd(last, 1);
         var extracted = extractedRange.extractContents();
         var extractedShape = [extracted.textContent, block.textContent, block.childNodes.length,
                               extractedRange.collapsed, extractedRange.startContainer === block,
                               extractedRange.startOffset];

         var deletedRange = document.createRange();
         block.appendChild(bold);
         deletedRange.setStartBefore(first);
         deletedRange.setEnd(last, 1);
         deletedRange.deleteContents();
         var deletedShape = [deletedRange.collapsed, deletedRange.toString()];",
    )?;

    assert_eval(&mut realm, "cloneShape.join(',')", "11,bcde,abcdef,1,1")?;
    assert_eval(&mut realm, "holderShape.join(',')", "bcde,cd,3")?;
    assert_eval(
        &mut realm,
        "extractedShape.join(',')",
        "bcde,af,2,true,true,1",
    )?;
    // After `deleteContents` the block keeps only the trimmed last text node.
    assert_eval(&mut realm, "deletedShape.join(',')", "true,")?;
    Ok(())
}
#[test]
fn dom_range_insert_surround_and_stringify() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var paragraph = document.createElement('p');
         var text = document.createTextNode('abcdef');
         paragraph.appendChild(text);
         document.body.appendChild(paragraph);

         var range = document.createRange();
         range.setStart(text, 3);
         range.setEnd(text, 3);
         var em = document.createElement('em');
         em.textContent = 'X';
         range.insertNode(em);
         var inserted = [paragraph.childNodes.length,
                         paragraph.childNodes[0].textContent,
                         paragraph.childNodes[1] === em,
                         paragraph.childNodes[2].textContent,
                         range.collapsed, range.startOffset, range.endOffset,
                         paragraph.textContent];

         var wrapHost = document.createElement('div');
         var wrapText = document.createTextNode('Hello world');
         wrapHost.appendChild(wrapText);
         document.body.appendChild(wrapHost);
         var wrapRange = document.createRange();
         wrapRange.setStart(wrapText, 0);
         wrapRange.setEnd(wrapText, 5);
         var wrapper = document.createElement('b');
         wrapRange.surroundContents(wrapper);
         var surrounded = [wrapHost.textContent, wrapHost.querySelector('b').textContent,
                           wrapRange.startContainer === wrapHost, wrapRange.startOffset,
                           wrapRange.endOffset, wrapRange.toString()];

         var whole = document.createRange();
         whole.selectNodeContents(wrapHost);
         var textified = [whole.toString(), whole.collapsed, whole.commonAncestorContainer === wrapHost];",
    )?;

    assert_eval(
        &mut realm,
        "inserted.join(',')",
        "3,abc,true,def,false,3,2,abcXdef",
    )?;
    assert_eval(
        &mut realm,
        "surrounded.join(',')",
        "Hello world,Hello,true,1,2,Hello",
    )?;
    assert_eval(&mut realm, "textified.join(',')", "Hello world,false,true")?;
    Ok(())
}
#[test]
fn dom_static_range_constructor_validation() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    let _body = dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    eval(
        &mut realm,
        "var text = document.createTextNode('abcdef');
         var stat = new StaticRange({ startContainer: text, startOffset: 1,
                                      endContainer: text, endOffset: 4 });
         var shape = [stat.startContainer === text, stat.startOffset,
                      stat.endContainer === text, stat.endOffset, stat.collapsed,
                      stat instanceof StaticRange, stat instanceof Range];
         // §5.5 keeps the values as written: no normalization, no offset check.
         var inverted = new StaticRange({ startContainer: text, startOffset: 4,
                                          endContainer: text, endOffset: 1 });
         var beyondLength = new StaticRange({ startContainer: text, startOffset: 0,
                                              endContainer: text, endOffset: 99 });
         var positional = new StaticRange(text, 2, text, 3);
         function nameOf(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         var missingArgument = nameOf(function () { new StaticRange(); });
         var missingMember = nameOf(function () {
           new StaticRange({ startContainer: text, startOffset: 0, endContainer: text });
         });
         var nullContainer = nameOf(function () {
           new StaticRange({ startContainer: null, startOffset: 0,
                             endContainer: text, endOffset: 0 });
         });
         var doctype = document.implementation.createDocumentType('html', '', '');
         var doctypeContainer = nameOf(function () {
           new StaticRange({ startContainer: doctype, startOffset: 0,
                             endContainer: doctype, endOffset: 0 });
         });
         var illegalCall = nameOf(function () { StaticRange(); });",
    )?;

    assert_eval(
        &mut realm,
        "shape.join(',')",
        "true,1,true,4,false,true,false",
    )?;
    assert_eval(
        &mut realm,
        "[inverted.startOffset, inverted.endOffset, inverted.collapsed].join(',')",
        "4,1,false",
    )?;
    assert_eval(
        &mut realm,
        "[beyondLength.startOffset, beyondLength.endOffset].join(',')",
        "0,99",
    )?;
    assert_eval(
        &mut realm,
        "[positional.startOffset, positional.endOffset].join(',')",
        "2,3",
    )?;
    assert_eval(&mut realm, "missingArgument", "TypeError")?;
    assert_eval(&mut realm, "missingMember", "TypeError")?;
    assert_eval(&mut realm, "nullContainer", "TypeError")?;
    assert_eval(&mut realm, "doctypeContainer", "InvalidNodeTypeError")?;
    assert_eval(&mut realm, "illegalCall", "TypeError")?;
    Ok(())
}
