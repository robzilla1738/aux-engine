//! End-to-end DOM bridge: script mutation reaches the runtime `ae-dom` tree.
//!
//! Spec: WHATWG HTML §7.3 and WHATWG DOM §4.

use ae_runtime::{EventLoop, HostFetchRequest, HostFetchResponse, WindowProxy};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn missing(what: &str) -> std::io::Error {
    std::io::Error::other(what.to_owned())
}

#[test]
fn document_is_absent_until_install_dom() -> TestResult {
    let mut window = WindowProxy::new()?;
    assert_eq!(window.eval("typeof document")?.value, "undefined");
    assert!(window.document().is_none());
    window.install_dom()?;
    assert!(window.document().is_some());
    assert_eq!(window.eval("typeof document")?.value, "object");
    Ok(())
}

#[test]
fn javascript_builds_a_real_dom_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;

    window.eval(
        "var app = document.createElement('div');
         app.setAttribute('id', 'app');
         app.setAttribute('data-state', 'ready');
         var span = document.createElement('span');
         span.textContent = 'hi';
         app.appendChild(span);
         document.body.appendChild(app);
         var extra = document.createTextNode('pending');
         app.appendChild(extra);
         var removed = app.removeChild(extra);
         var visible = app.textContent;",
    )?;

    // JavaScript-visible results.
    assert_eq!(window.eval("visible")?.value, "hi");
    assert_eq!(window.eval("removed.nodeType")?.value, "3");
    assert_eq!(window.eval("removed.parentNode === null")?.value, "true");
    assert_eq!(window.eval("app.childNodes.length")?.value, "1");
    assert_eq!(
        window.eval("document.getElementById('app') === app")?.value,
        "true"
    );
    assert_eq!(
        window.eval("document.body.firstChild === app")?.value,
        "true"
    );
    assert_eq!(
        window
            .eval(
                "Object.getPrototypeOf(span) === HTMLSpanElement.prototype \
                 && Object.getPrototypeOf(document.createElement('b')) === HTMLElement.prototype"
            )?
            .value,
        "true"
    );

    // The runtime's own tree, read through the shared document handle.
    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let root = document.root();
    assert_eq!(document.node_type(root)?, 9);
    assert_eq!(document.node_name(root)?, "#document");

    let html = document
        .first_child(root)?
        .ok_or_else(|| missing("document has no element child"))?;
    assert_eq!(document.node_name(html)?, "HTML");

    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("html has no body"))?;
    assert_eq!(document.node_type(body)?, 1);
    assert_eq!(document.node_name(body)?, "BODY");

    let app = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no app element"))?;
    assert_eq!(document.node_name(app)?, "DIV");
    assert_eq!(document.node_type(app)?, 1);
    assert_eq!(document.attribute(app, "id")?, Some("app"));
    assert_eq!(document.attribute(app, "data-state")?, Some("ready"));
    assert_eq!(document.attribute(app, "missing")?, None);
    assert_eq!(document.text_content(app)?, "hi");

    let span = document
        .first_child(app)?
        .ok_or_else(|| missing("app has no span"))?;
    assert_eq!(document.node_name(span)?, "SPAN");
    assert_eq!(document.text_content(span)?, "hi");
    assert_eq!(document.parent(span)?, Some(app));
    assert_eq!(document.next_sibling(span)?, None);
    assert_eq!(document.node_name(span)?, "SPAN");
    let text = document
        .first_child(span)?
        .ok_or_else(|| missing("span has no text node"))?;
    assert_eq!(document.text_content(text)?, "hi");

    // The removed text node is gone from the tree, not merely hidden.
    let mut children = 0usize;
    let mut child = document.first_child(app)?;
    while let Some(node) = child {
        children += 1;
        child = document.next_sibling(node)?;
    }
    assert_eq!(children, 1);
    Ok(())
}

#[test]
fn text_content_and_tree_errors_are_visible_to_script() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         host.textContent = 'one';
         host.appendChild(document.createTextNode('two'));
         document.body.appendChild(host);
         var joined = host.textContent;
         host.textContent = 'replaced';
         var replaced = host.textContent;
         var followed = host.childNodes.length;
         var caught;
         try {
           host.removeChild(document.createElement('p'));
         } catch (e) {
           caught = e.name;
         }",
    )?;

    assert_eq!(window.eval("joined")?.value, "onetwo");
    assert_eq!(window.eval("replaced")?.value, "replaced");
    assert_eq!(window.eval("followed")?.value, "1");
    assert_eq!(window.eval("caught")?.value, "NotFoundError");

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let body = document
        .first_child(document.root())?
        .and_then(|html| document.first_child(html).ok().flatten())
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("no host element"))?;
    assert_eq!(document.text_content(host)?, "replaced");
    assert_eq!(document.text_content(document.root())?, "");
    Ok(())
}

#[test]
fn events_follow_capture_and_bubble_order_with_real_phases() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var div = document.createElement('div');
        var span = document.createElement('span');
        div.appendChild(span);
        document.body.appendChild(div);
        var log = [];
        function which(node) {
          return node === span ? 'span'
            : node === div ? 'div'
            : node === document.body ? 'body' : 'document';
        }
        function note(name) {
          return function (event) {
            log.push(name + ':' + event.eventPhase + ':' + which(event.currentTarget));
          };
        }
        document.addEventListener('press', note('doc-c'), true);
        document.body.addEventListener('press', note('body-c'), true);
        div.addEventListener('press', note('div-c'), true);
        document.addEventListener('press', note('doc-b'));
        document.body.addEventListener('press', note('body-b'));
        div.addEventListener('press', note('div-b'));
        span.addEventListener('press', note('span-c'), true);
        span.addEventListener('press', note('span-b'));
        var press = new Event('press', { bubbles: true });
        var returned = span.dispatchEvent(press);
        var order = log.join(',');
        var targetOk = press.target === span;
        var currentOk = press.currentTarget === null;
        var phaseOk = press.eventPhase === 0;
        var typeOk = press.type === 'press';
        var trustedOk = press.isTrusted === false;
        ",
    )?;

    assert_eq!(
        window.eval("order")?.value,
        "doc-c:1:document,body-c:1:body,div-c:1:div,span-c:2:span,\
         span-b:2:span,div-b:3:div,body-b:3:body,doc-b:3:document"
    );
    assert_eq!(window.eval("returned")?.value, "true");
    assert_eq!(window.eval("targetOk")?.value, "true");
    assert_eq!(window.eval("currentOk")?.value, "true");
    assert_eq!(window.eval("phaseOk")?.value, "true");
    assert_eq!(window.eval("typeOk")?.value, "true");
    assert_eq!(window.eval("trustedOk")?.value, "true");
    Ok(())
}

#[test]
fn events_once_stop_propagation_and_remove_listener() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        document.body.appendChild(host);
        var onceCount = 0;
        host.addEventListener('once', function () { onceCount++; }, { once: true });
        host.dispatchEvent(new Event('once'));
        host.dispatchEvent(new Event('once'));

        var trace = [];
        document.addEventListener('halt', function (event) {
          trace.push('document');
          event.stopPropagation();
        }, true);
        host.addEventListener('halt', function () { trace.push('host'); });
        host.dispatchEvent(new Event('halt', { bubbles: true }));

        var count = 0;
        function handler() { count++; }
        host.addEventListener('dup', handler);
        host.addEventListener('dup', handler);
        host.dispatchEvent(new Event('dup'));
        var afterBoth = count;
        host.removeEventListener('dup', handler);
        host.dispatchEvent(new Event('dup'));
        var afterOne = count;
        ",
    )?;

    assert_eq!(window.eval("onceCount")?.value, "1");
    assert_eq!(window.eval("trace.join(',')")?.value, "document");
    assert_eq!(window.eval("afterBoth")?.value, "1");
    assert_eq!(window.eval("afterOne")?.value, "1");
    Ok(())
}

#[test]
fn events_prevent_default_and_custom_event_detail_reach_script() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        document.body.appendChild(host);
        var cancellable = new Event('cancel', { cancelable: true });
        var plain = new Event('cancel');
        host.addEventListener('cancel', function (event) { event.preventDefault(); });
        var cancelled = host.dispatchEvent(cancellable);
        var untouched = host.dispatchEvent(plain);

        var details = [];
        var pathDuring = false;
        document.addEventListener('custom', function (event) {
          details.push(event.detail.answer + ':' + event.detail.ok + ':' + (event.target === host));
          pathDuring = event.composedPath()[0] === host;
        });
        var custom = new CustomEvent('custom', { bubbles: true, detail: { answer: 42, ok: true } });
        var customReturned = host.dispatchEvent(custom);
        ",
    )?;

    assert_eq!(window.eval("cancelled")?.value, "false");
    assert_eq!(window.eval("cancellable.defaultPrevented")?.value, "true");
    assert_eq!(window.eval("untouched")?.value, "true");
    assert_eq!(window.eval("plain.defaultPrevented")?.value, "false");
    assert_eq!(window.eval("details.join(',')")?.value, "42:true:true");
    assert_eq!(window.eval("customReturned")?.value, "true");
    assert_eq!(window.eval("custom.detail.answer")?.value, "42");
    assert_eq!(window.eval("pathDuring")?.value, "true");
    assert_eq!(window.eval("custom.composedPath().length")?.value, "0");
    Ok(())
}

#[test]
fn script_inserts_doctype_and_rebuilds_a_subtree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        function errorName(fn) {
          try { fn(); return 'none'; } catch (error) { return error.name; }
        }
        var doctype = document.createDocumentType(
          'html', '-//ACME//DTD AUX 1.0//EN', 'about:legacy-compat'
        );
        document.insertBefore(doctype, document.documentElement);
        var doctypeOk = document.doctype === doctype
          && doctype.nodeType === 10
          && doctype.name === 'html'
          && doctype.publicId === '-//ACME//DTD AUX 1.0//EN'
          && doctype.systemId === 'about:legacy-compat'
          && doctype.nextSibling === document.documentElement;
        var duplicate = errorName(function () {
          document.insertBefore(
            document.createDocumentType('html', '', ''), document.documentElement
          );
        });
        var host = document.createElement('div');
        host.setAttribute('id', 'host');
        document.body.appendChild(host);
        var alpha = document.createElement('a'), beta = document.createElement('b'), gamma = document.createElement('c');
        host.appendChild(alpha); host.insertBefore(beta, alpha);
        var orderOk = host.firstChild === beta
          && beta.nextSibling === alpha
          && alpha.previousSibling === beta;
        var replaced = host.replaceChild(gamma, alpha);
        var replaceOk = replaced === alpha
          && alpha.parentNode === null
          && host.lastChild === gamma;
        gamma.appendChild(document.createComment('note'));
        gamma.appendChild(document.createTextNode('text'));
        var deep = gamma.cloneNode(true);
        var cloneOk = deep !== gamma
          && deep.parentNode === null
          && deep.childNodes.length === 2
          && deep.firstChild.nodeType === 8
          && deep.firstChild.data === 'note'
          && deep.lastChild.nodeType === 3
          && deep.lastChild.textContent === 'text'
          && deep.firstChild !== gamma.firstChild;
        var containsOk = host.contains(gamma)
          && gamma.contains(gamma.lastChild)
          && !gamma.contains(deep)
          && !gamma.contains(alpha);
        var trailing = gamma.lastChild;
        trailing.remove();
        var removeOk = gamma.childNodes.length === 1 && trailing.parentNode === null;
        ",
    )?;
    for source in [
        "doctypeOk",
        "duplicate === 'HierarchyRequestError'",
        "orderOk",
        "replaceOk",
        "cloneOk",
        "containsOk",
        "removeOk",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    // The same tree, read directly through the runtime's `ae-dom` document.
    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let root = document.root();
    let doctype = document
        .first_child(root)?
        .ok_or_else(|| missing("document has no doctype"))?;
    assert_eq!(document.node_type(doctype)?, 10);
    assert_eq!(document.doctype_name(doctype)?, "html");
    assert_eq!(document.doctype()?, Some(doctype));
    let html = document
        .next_sibling(doctype)?
        .ok_or_else(|| missing("doctype has no element sibling"))?;
    assert_eq!(document.node_name(html)?, "HTML");
    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("html has no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no host"))?;
    assert_eq!(document.attribute(host, "id")?, Some("host"));
    let first = document
        .first_child(host)?
        .ok_or_else(|| missing("host has no b element"))?;
    let gamma = document
        .last_child(host)?
        .ok_or_else(|| missing("host has no c element"))?;
    assert_eq!(document.node_name(first)?, "B");
    assert_eq!(document.node_name(gamma)?, "C");
    let note = document
        .first_child(gamma)?
        .ok_or_else(|| missing("c has no comment"))?;
    assert_eq!(document.node_type(note)?, 8);
    assert_eq!(document.character_data(note)?, "note");
    Ok(())
}
#[test]
fn script_doctype_identifiers_reach_the_runtime_document() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "document.insertBefore(
           document.createDocumentType('html', '-//ACME//DTD AUX 1.0//EN', 'about:legacy-compat'),
           document.documentElement
         );",
    )?;

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let doctype = document
        .first_child(document.root())?
        .ok_or_else(|| missing("document has no doctype"))?;
    assert_eq!(document.node_type(doctype)?, 10);
    assert_eq!(document.doctype_name(doctype)?, "html");
    assert_eq!(
        document.doctype_public_id(doctype)?,
        "-//ACME//DTD AUX 1.0//EN"
    );
    assert_eq!(document.doctype_system_id(doctype)?, "about:legacy-compat");
    let html = document
        .next_sibling(doctype)?
        .ok_or_else(|| missing("doctype has no element sibling"))?;
    assert_eq!(document.node_name(html)?, "HTML");
    Ok(())
}

#[test]
fn script_moves_fragment_children_and_exposes_element_accessors() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        document.body.appendChild(host);
        var alpha = document.createElement('a');
        var beta = document.createElement('b');
        var gamma = document.createElement('c');
        host.appendChild(gamma);
        var fragment = document.createDocumentFragment();
        var first = document.createElement('i');
        var second = document.createElement('u');
        fragment.appendChild(first);
        fragment.appendChild(second);
        host.insertBefore(fragment, gamma);
        var fragmentOk = fragment.childNodes.length === 0
          && host.children.length === 3
          && host.children[0] === first
          && host.children[1] === second
          && host.children[2] === gamma
          && first.parentNode === host;
        var accessorOk = host.childElementCount === 3
          && host.firstElementChild === first
          && host.lastElementChild === gamma
          && first.nextElementSibling === second
          && second.previousElementSibling === first
          && gamma.previousSibling === second
          && host.firstChild === first;
        var connectedOk = host.isConnected
          && document.isConnected
          && document.createElement('z').isConnected === false;
        var comment = document.createComment('gap');
        host.insertBefore(comment, gamma);
        var commentOk = comment.nodeType === 8
          && comment.nodeName === '#comment'
          && comment.data === 'gap'
          && comment.textContent === 'gap'
          && gamma.previousSibling === comment
          && gamma.previousElementSibling === second;
        comment.textContent = 'changed';
        var commentChanged = comment.data === 'changed'
          && comment.parentElement === host;
        host.removeChild(comment);
        var commentRemoved = comment.parentNode === null
          && host.childElementCount === 3;
        ",
    )?;

    for source in [
        "fragmentOk",
        "accessorOk",
        "connectedOk",
        "commentOk",
        "commentChanged",
        "commentRemoved",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let body = document
        .first_child(document.root())?
        .and_then(|html| document.first_child(html).ok().flatten())
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no host"))?;
    let mut names = Vec::new();
    let mut child = document.first_child(host)?;
    while let Some(node) = child {
        names.push(document.node_name(node)?);
        child = document.next_sibling(node)?;
    }
    assert_eq!(names, ["I", "U", "C"]);
    Ok(())
}

#[test]
fn script_appends_prepends_and_replaces_children_with_strings() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('p');
        document.body.appendChild(host);
        host.append('one', document.createElement('em'), 'two');
        var appendOk = host.childNodes.length === 3
          && host.firstChild.data === 'one'
          && host.lastChild.data === 'two'
          && host.children.length === 1;
        var lead = host.firstChild;
        host.prepend('zero', lead);
        var prependOk = host.firstChild.data === 'zero'
          && host.childNodes[1] === lead
          && host.childNodes.length === 4;
        host.replaceChildren('only', document.createElement('strong'));
        var replaceChildrenOk = host.childNodes.length === 2
          && host.firstChild.data === 'only'
          && host.lastChild.nodeName === 'STRONG'
          && host.children.length === 1
          && host.textContent === 'only';
        host.replaceChildren();
        var emptied = host.childNodes.length === 0
          && host.hasChildNodes() === false
          && host.childElementCount === 0;
        ",
    )?;

    for source in ["appendOk", "prependOk", "replaceChildrenOk", "emptied"] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let body = document
        .first_child(document.root())?
        .and_then(|html| document.first_child(html).ok().flatten())
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no host"))?;
    assert_eq!(document.node_name(host)?, "P");
    assert_eq!(document.first_child(host)?, None);
    Ok(())
}

/// The tree the selector tests share: two `div.item[data-x]` elements, one inside the
/// scoped container and one outside it.
///
/// Spec: WHATWG DOM §4.2.6 fixtures for `querySelector(All)` scoping and tree order.
const SELECTOR_TREE: &str = r"
    var app = document.createElement('div');
    app.setAttribute('id', 'app');
    document.body.appendChild(app);
    var card = document.createElement('div');
    card.setAttribute('class', 'item');
    card.setAttribute('data-x', '1');
    app.appendChild(card);
    var note = document.createElement('span');
    note.setAttribute('id', 'note');
    note.setAttribute('class', 'label');
    card.appendChild(note);
    var tail = document.createElement('p');
    tail.setAttribute('class', 'item');
    app.appendChild(tail);
    var outside = document.createElement('div');
    outside.setAttribute('class', 'item');
    outside.setAttribute('data-x', '1');
    document.body.appendChild(outside);

    function errorName(fn) {
      try { fn(); return 'none'; } catch (error) { return error.name; }
    }
    function throwsType(fn) {
      try { fn(); return false; } catch (error) { return error instanceof TypeError; }
    }
";

fn selectors_window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(SELECTOR_TREE)?;
    Ok(window)
}

#[test]
fn selectors_query_the_runtime_tree_with_real_scope_and_order() -> TestResult {
    let mut window = selectors_window()?;

    for source in [
        // WHATWG DOM §4.2.6: tree-order results from a real Selectors 4 matcher.
        "document.querySelectorAll('div.item[data-x] > span').length === 1",
        "document.querySelector('div.item[data-x] > span') === note",
        "document.querySelectorAll('.item')[0] === card",
        "document.querySelectorAll('.item')[1] === tail",
        "document.querySelector('#missing') === null",
        "document.querySelectorAll('span')[0] === note",
        // Scoping: the scope element is not a candidate and results stay inside it.
        "app.querySelectorAll('div.item[data-x] > span').length === 1",
        "app.querySelectorAll('div.item').length === 1",
        "document.querySelectorAll('div.item').length === 2",
        "tail.querySelectorAll('div.item').length === 0",
        "app.querySelector(':scope') === null",
        "app.querySelectorAll(':scope > *')[0] === card",
        "app.getElementById('note') === note",
        "card.getElementById('note') === note",
        "app.getElementById('app') === null",
        "card.getElementById('app') === null",
        // WHATWG DOM §4.6: matches and closest.
        "note.matches('span.label') === true",
        "note.matches('.item') === false",
        "card.matches('div[data-x=\"1\"]') === true",
        "note.closest('.item') === card",
        "card.closest(':scope') === card",
        "tail.closest('.item') === tail",
        "note.closest('.absent') === null",
        // getElementsBy* rules.
        "document.getElementsByClassName('item').length === 3",
        "app.getElementsByClassName('item').length === 2",
        "document.getElementsByClassName('item item').length === 3",
        "document.getElementsByTagName('div').length === 3",
        "app.getElementsByTagName('*').length === 3",
        "document.getElementsByTagName('SPAN')[0] === note",
        // Errors: invalid selector text is SyntaxError, a bad receiver is TypeError.
        "errorName(function () { document.querySelectorAll('div['); }) === 'SyntaxError'",
        "errorName(function () { note.closest('>'); }) === 'SyntaxError'",
        "throwsType(function () {
           document.querySelectorAll.call(document.createTextNode('x'), '*');
         })",
        "throwsType(function () { note.matches.call(document, 'div'); })",
        // Wrappers keep one identity per node.
        "document.querySelector('#app') === app",
        "document.querySelector('.label') === note",
        "app.querySelectorAll(':scope > *')[1] === tail",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    Ok(())
}

#[test]
fn selectors_read_the_same_nodes_through_the_runtime_document() -> TestResult {
    let window = selectors_window()?;

    // The same results read straight out of the runtime's `ae-dom` tree.
    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let body = document
        .first_child(document.root())?
        .and_then(|html| document.first_child(html).ok().flatten())
        .ok_or_else(|| missing("no body"))?;
    let app = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no app element"))?;
    assert_eq!(document.node_name(app)?, "DIV");
    assert_eq!(document.attribute(app, "id")?, Some("app"));
    let card = document
        .first_child(app)?
        .ok_or_else(|| missing("app has no card"))?;
    assert_eq!(document.node_name(card)?, "DIV");
    assert_eq!(document.attribute(card, "data-x")?, Some("1"));
    assert_eq!(document.attribute(card, "class")?, Some("item"));
    let note = document
        .first_child(card)?
        .ok_or_else(|| missing("card has no note"))?;
    assert_eq!(document.node_name(note)?, "SPAN");
    assert_eq!(document.attribute(note, "id")?, Some("note"));
    let tail = document
        .next_sibling(card)?
        .ok_or_else(|| missing("card has no sibling"))?;
    assert_eq!(document.node_name(tail)?, "P");
    let outside = document
        .next_sibling(app)?
        .ok_or_else(|| missing("app has no sibling"))?;
    assert_eq!(document.node_name(outside)?, "DIV");
    assert_eq!(document.attribute(outside, "class")?, Some("item"));
    Ok(())
}

/// `innerHTML`/`outerHTML` and the element reflection properties over the real
/// `ae-dom` parser and serializer.
///
/// Spec: WHATWG DOM §4.4 and §4.6 (`Element.innerHTML`, `outerHTML`, `tagName`,
/// `localName`, `namespaceURI`, attributes, `className`), §4.9 (`Attr`,
/// approximated here by plain objects), and WHATWG HTML §13.3 (fragment
/// serialization).
#[test]
fn inner_html_and_element_reflection_reach_the_real_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r#"
        var host = document.createElement('div');
        host.setAttribute('id', 'host');
        host.id = 'renamed';
        var idOk = host.id === 'renamed' && host.getAttribute('id') === 'renamed';
        host.className = 'alpha beta';
        document.body.appendChild(host);
        host.innerHTML = '<p data-k="v">one <em>two</em></p><svg><rect x="1"/></svg>';
        var p = host.children[0];
        var svg = host.children[1];
        var rect = svg.firstChild;

        var innerOk = host.innerHTML
          === '<p data-k="v">one <em>two</em></p><svg><rect x="1"></rect></svg>';
        var outerOk = p.outerHTML === '<p data-k="v">one <em>two</em></p>';
        var htmlNameOk = p.tagName === 'P' && p.localName === 'p'
          && p.namespaceURI === 'http://www.w3.org/1999/xhtml'
          && p.prefix === null;
        var svgNameOk = svg.tagName === 'svg' && svg.localName === 'svg'
          && svg.namespaceURI === 'http://www.w3.org/2000/svg'
          && rect.localName === 'rect'
          && rect.namespaceURI === 'http://www.w3.org/2000/svg';
        var attributesOk = host.className === 'alpha beta'
          && host.getAttribute('class') === 'alpha beta'
          && host.attributes.length === 2
          && host.getAttributeNames().join(',') === 'id,class'
          && p.attributes.length === 1
          && p.attributes[0].name === 'data-k'
          && p.attributes[0].value === 'v'
          // WHATWG DOM §4.9: `Element.attributes` is a live `NamedNodeMap`, not
          // an array; the indexed properties are the map's own entries.
          && p.attributes instanceof NamedNodeMap
          && typeof p.attributes.item === 'function'
          && Array.isArray(p.attributes) === false;
        var attributeMethodsOk = p.hasAttribute('data-k') === true
          && p.hasAttribute('missing') === false
          && p.getAttributeNames().length === 1;
        p.toggleAttribute('data-k');
        var toggledOff = p.hasAttribute('data-k') === false;
        p.toggleAttribute('data-k', true);
        p.setAttribute('data-k', 'v');
        var toggledOn = p.hasAttribute('data-k') === true
          && p.toggleAttribute('data-k', true) === true
          && p.toggleAttribute('data-k', false) === false
          && p.hasAttribute('data-k') === false;
        p.setAttribute('data-k', 'v');
        "#,
    )?;

    for source in [
        "innerOk",
        "outerOk",
        "htmlNameOk",
        "svgNameOk",
        "attributesOk",
        "attributeMethodsOk",
        "toggledOff",
        "toggledOn",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    assert_inner_html_tree(&document)?;
    Ok(())
}

/// Embedder-side view of the tree `inner_html_and_element_reflection_reach_the_real_tree`
/// builds: the same facts must hold in `ae-dom`, not only through script.
///
/// Spec: WHATWG DOM §4.6 and WHATWG HTML §13.3.
fn assert_inner_html_tree(document: &ae_dom::Document) -> TestResult {
    let html = document
        .first_child(document.root())?
        .ok_or_else(|| missing("no document element"))?;
    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("no host"))?;
    assert_eq!(document.node_name(host)?, "DIV");
    assert_eq!(document.attribute(host, "class")?, Some("alpha beta"));
    assert_eq!(document.attribute_names(host)?, ["id", "class"]);
    assert_eq!(
        document.inner_html(host)?,
        "<p data-k=\"v\">one <em>two</em></p><svg><rect x=\"1\"></rect></svg>"
    );

    let p = document
        .first_child(host)?
        .ok_or_else(|| missing("host has no p"))?;
    assert_eq!(document.element_local_name(p)?, "p");
    assert_eq!(
        document.element_namespace(p)?.as_uri(),
        "http://www.w3.org/1999/xhtml"
    );
    assert_eq!(
        document.outer_html(p)?,
        "<p data-k=\"v\">one <em>two</em></p>"
    );

    let svg = document
        .next_sibling(p)?
        .ok_or_else(|| missing("p has no svg sibling"))?;
    assert_eq!(document.element_local_name(svg)?, "svg");
    assert_eq!(
        document.element_namespace(svg)?.as_uri(),
        "http://www.w3.org/2000/svg"
    );
    let rect = document
        .first_child(svg)?
        .ok_or_else(|| missing("svg has no rect"))?;
    assert_eq!(document.element_local_name(rect)?, "rect");
    assert_eq!(
        document.element_namespace(rect)?.as_uri(),
        "http://www.w3.org/2000/svg"
    );
    assert_eq!(document.text_content(host)?, "one two");
    Ok(())
}

/// `Node.nodeValue`, `Node.ownerDocument`, and `Document.title` over the real tree.
///
/// Spec: WHATWG DOM §4.4 (`nodeValue`, `ownerDocument`) and WHATWG HTML
/// (`Document.title`).
#[test]
fn node_value_ownership_and_document_title_reach_the_real_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        document.body.appendChild(host);
        host.innerHTML = '<p>one <em>two</em></p>';
        var p = host.firstChild;
        var em = p.lastChild;
        var emText = em.firstChild;

        var ownershipOk = host.ownerDocument === document
          && p.ownerDocument === document
          && em.ownerDocument === document
          && document.ownerDocument === null
          && host.ownerDocument === p.ownerDocument;
        var nodeValueOk = emText.nodeValue === 'two'
          && p.firstChild.nodeValue === 'one '
          && em.nodeValue === null
          && p.nodeValue === null
          && document.nodeValue === null;
        var comment = document.createComment('gap');
        var commentOk = comment.nodeValue === 'gap';
        comment.nodeValue = 'next';
        var commentSet = comment.nodeValue === 'next' && comment.data === 'next';
        emText.nodeValue = 'changed';
        var textSet = emText.nodeValue === 'changed' && emText.data === 'changed';
        p.nodeValue = 'ignored';
        var elementNoOp = p.nodeValue === null && p.textContent === 'one changed';
        var noDocumentInnerHtml = ('innerHTML' in document) === false;
        ",
    )?;
    for source in [
        "ownershipOk",
        "nodeValueOk",
        "commentOk",
        "commentSet",
        "textSet",
        "elementNoOp",
        "noDocumentInnerHtml",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    // `Document.title` reads through the document element and writes a head/title
    // on first assignment (WHATWG HTML, `Document.title`).
    assert_eq!(window.eval("document.title")?.value, "");
    window.eval("document.title = 'A & B'")?;
    for source in [
        "document.title === 'A & B'",
        "document.documentElement.querySelector('title') !== null",
        "document.documentElement.querySelector('title').outerHTML === '<title>A &amp; B</title>'",
        "(document.title = 'Again', document.querySelectorAll('title').length === 1)",
        "document.title === 'Again'",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let html = document
        .first_child(document.root())?
        .ok_or_else(|| missing("no document element"))?;
    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no host"))?;
    assert_eq!(document.text_content(host)?, "one changed");

    // The first `document.title` write appended a `head` after the existing
    // body, and that head holds the single title element.
    let head = document
        .next_sibling(body)?
        .ok_or_else(|| missing("document.title created no head"))?;
    assert_eq!(document.element_local_name(head)?, "head");
    let title = document
        .first_child(head)?
        .ok_or_else(|| missing("head has no title"))?;
    assert_eq!(document.element_local_name(title)?, "title");
    assert_eq!(document.text_content(title)?, "Again");
    Ok(())
}

/// Web IDL interface objects and the static collection shapes over the runtime
/// `ae-dom` tree.
///
/// Spec: WHATWG Web IDL §3.7.1, WHATWG DOM §4.4/§4.6/§4.8/§4.9 and WHATWG
/// HTML §4.4. Liveness is explicitly out of scope: each read is a snapshot.
#[test]
fn interface_objects_and_collections_are_visible_to_script() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var div = document.createElement('div');
        div.className = 'probe';
        document.body.appendChild(div);
        var span = document.createElement('span');
        div.appendChild(span);
        var found = document.querySelectorAll('div');
        var byClass = document.getElementsByClassName('probe');
        var children = document.body.children;
        var kids = div.childNodes;
        ",
    )?;

    for source in [
        "typeof NodeList === 'function'",
        "typeof HTMLCollection === 'function'",
        "typeof HTMLDivElement === 'function'",
        "div instanceof HTMLDivElement",
        "div instanceof HTMLElement",
        "div instanceof Element",
        "div instanceof Node",
        "span instanceof HTMLSpanElement",
        "document.body instanceof HTMLElement",
        "document.documentElement instanceof HTMLElement",
        "document instanceof Document",
        "document.childNodes instanceof NodeList",
        "found instanceof NodeList",
        "Array.isArray(found) === false",
        "found.length >= 1",
        "found[0] === div",
        "found.item(0) === div",
        "found.item(99) === null",
        "byClass instanceof HTMLCollection",
        "byClass instanceof HTMLCollection && !(byClass instanceof NodeList)",
        "byClass.item(0) === div",
        "children instanceof HTMLCollection",
        "children.item(0) === div",
        "children[0] === div",
        "kids instanceof NodeList",
        "Array.isArray(kids) === false",
        "kids.length === 1",
        "kids[0] === span",
        "kids.item(0) === span",
        "kids.item(1) === null",
        "div.querySelectorAll('span')[0] === span",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    Ok(())
}

/// The broader `dom/nodes` surface over a seeded runtime document:
/// constructible `Document`/`DocumentFragment`/`Text`/`Comment`, the `CharacterData`
/// members, `ChildNode` insertion, `Element.classList`, `document.implementation`,
/// `hasAttributes`, `insertAdjacent*`, and `DocumentFragment.getElementById`.
///
/// Spec: WHATWG DOM §4.2.4, §4.5, §4.6, §4.7, §4.10–§4.12, §4.14, §7.1.
#[test]
#[allow(clippy::too_many_lines)] // One seeded document, read back at the end.
fn javascript_dom_nodes_breadth_over_a_seeded_document() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         host.setAttribute('id', 'host');
         host.setAttribute('class', '  alpha  beta  ');
         document.body.appendChild(host);

         var first = document.createElement('p');
         first.setAttribute('id', 'first');
         first.appendChild(document.createTextNode('one'));
         host.appendChild(first);

         var second = document.createElement('p');
         second.setAttribute('id', 'second');
         host.appendChild(second);

         var text = new Text('data');
         host.appendChild(text);
         var comment = new Comment('note');
         host.appendChild(comment);

         // DocumentFragment, Text, and Comment create detached nodes in the
         // current document. Document() creates a separate XML document.
         // The remaining interface objects stay illegal constructors.
         var loose = new DocumentFragment();
         var looseText = new Text();
         var looseComment = new Comment(7);
         function errorName(fn) {
           try { fn(); return 'none'; } catch (error) { return error.name; }
         }
         function throwsType(fn) {
           try { fn(); return false; } catch (error) { return error instanceof TypeError; }
         }",
    )?;

    for source in [
        // Constructors and their owner document.
        "loose instanceof DocumentFragment && loose.parentNode === null",
        "loose.ownerDocument === document",
        "looseText instanceof Text && looseText.data === ''",
        "looseComment instanceof Comment && looseComment.data === '7'",
        "throwsType(function () { Node(); })",
        "throwsType(function () { new Element(); })",
        "throwsType(function () { new CharacterData(); })",
        "throwsType(function () { new DocumentType(); })",
        "(function () {
           var xml = new Document();
           var created = xml.createElement('DIV');
           return xml instanceof Document
             && xml !== document
             && xml.nodeType === 9
             && xml.nodeName === '#document'
             && xml.documentElement === null
             && xml.contentType === 'application/xml'
             && xml.defaultView === null
             && created.localName === 'DIV'
             && created.ownerDocument === xml;
         })()",
        "throwsType(function () { Document(); })",
        "throwsType(function () { new HTMLElement(); })",
        // classList is one live DOMTokenList per element.
        "host.classList instanceof DOMTokenList",
        "host.classList === host.classList",
        "host.classList.length === 2",
        "host.classList[0] === 'alpha' && host.classList.item(1) === 'beta'",
        "host.classList.contains('alpha') === true && host.classList.contains('') === false",
        "(host.classList.add('gamma'), host.classList.replace('beta', 'delta'), host.getAttribute('class') === 'alpha delta gamma')",
        "(host.classList.remove('alpha'), host.classList.toggle('gamma'), host.getAttribute('class') === 'delta')",
        "host.classList.toString() === 'delta'",
        "errorName(function () { host.classList.add(''); }) === 'SyntaxError'",
        "errorName(function () { host.classList.add('a b'); }) === 'InvalidCharacterError'",
        "(host.classList = 'put forwards', host.getAttribute('class') === 'put forwards')",
        "(host.classList.value = 'final value', host.classList.length === 2)",
        // CharacterData: UTF-16 offsets and the five mutators.
        "text.data === 'data' && text.length === 4",
        "(text.data = 'test', text.appendData('bar'), text.insertData(0, 'X'), text.deleteData(1, 2), text.replaceData(0, 1, 'Y'), text.data === 'Ystbar')",
        "text.substringData(0, 2) === 'Ys'",
        "errorName(function () { text.substringData(9, 0); }) === 'IndexSizeError'",
        "throwsType(function () { text.substringData(0); })",
        "throwsType(function () { CharacterData.prototype.data; })",
        // ChildNode ordering with strings, nodes, and self references.
        "(second.before('before'), second.after(first), host.childNodes[0].data === 'before')",
        "(first.replaceWith('replaced'), first.parentNode === null)",
        "(comment.before(text), comment.previousSibling === text)",
        // DOMImplementation.
        "document.implementation === document.implementation",
        "document.implementation.hasFeature('Core', '2.0') === true",
        "document.implementation.hasFeature() === true",
        "(function () {
           var doctype = document.implementation.createDocumentType('html', 'pub', 'sys');
           return doctype.name === 'html' && doctype.publicId === 'pub'
             && doctype.systemId === 'sys' && doctype.ownerDocument === document;
         })()",
        "(function () {
           var created = document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html');
           var empty = document.implementation.createDocument(null, '');
           return created instanceof XMLDocument
             && created !== document
             && created.contentType === 'application/xhtml+xml'
             && created.documentElement.localName === 'html'
             && created.documentElement.namespaceURI === 'http://www.w3.org/1999/xhtml'
             && created.documentElement.ownerDocument === created
             && empty instanceof XMLDocument
             && empty.documentElement === null
             && empty.contentType === 'application/xml';
         })()",
        "throwsType(function () { document.implementation.createDocument(); })",
        "(function () {
           var second = document.implementation.createHTMLDocument('x');
           return second !== document
             && second.nodeType === 9
             && second.title === 'x'
             && second.documentElement.localName === 'html'
             && second.body !== null
             && second.body.ownerDocument === second
             && second.implementation !== document.implementation;
         })()",
        "(function () {
           var untitled = document.implementation.createHTMLDocument();
           return untitled.documentElement.firstChild.localName === 'head'
             && untitled.documentElement.firstChild.firstChild === null;
         })()",
        "throwsType(function () { new DOMImplementation(); })",
        // hasAttributes.
        "host.hasAttributes() === true",
        "document.createElement('div').hasAttributes() === false",
        // insertAdjacent* in all four positions.
        "(function () {
           var anchor = document.createElement('u');
           anchor.setAttribute('id', 'anchor');
           host.appendChild(anchor);
           anchor.insertAdjacentText('beforebegin', 'B');
           anchor.insertAdjacentElement('afterbegin', document.createElement('s'));
           anchor.insertAdjacentHTML('beforeend', '<b>deep</b>');
           anchor.insertAdjacentElement('afterend', document.createElement('q'));
           return anchor.innerHTML === '<s></s><b>deep</b>'
             && anchor.previousSibling.data === 'B'
             && anchor.nextSibling.localName === 'q';
         })()",
        "errorName(function () { host.insertAdjacentText('nope', 'x'); }) === 'SyntaxError'",
        "errorName(function () { document.documentElement.insertAdjacentElement('beforebegin', document.createElement('b')); }) === 'HierarchyRequestError'",
        "throwsType(function () { host.insertAdjacentElement('beforeend', new Text('x')); })",
        // DocumentFragment.getElementById is host-scoped.
        "(function () {
           var lookup = document.createDocumentFragment();
           var target = document.createElement('div');
           target.setAttribute('id', 'target');
           lookup.appendChild(target);
           return lookup.getElementById('target') === target
             && lookup.getElementById('missing') === null
             && lookup.getElementById('') === null;
         })()",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    // The runtime's own tree saw the same mutations.
    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let root = document.root();
    let html = document
        .first_child(root)?
        .ok_or_else(|| missing("document has no element child"))?;
    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("html has no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no seeded host"))?;
    assert_eq!(document.attribute(host, "class")?, Some("final value"));
    assert_eq!(document.attribute(host, "id")?, Some("host"));

    // The CharacterData mutators wrote through to the text node's data.
    let mut cursor = document.first_child(host)?;
    let mut found_text = None;
    while let Some(node) = cursor {
        if document.node_type(node)? == 3 && document.character_data(node)? == "Ystbar" {
            found_text = Some(node);
            break;
        }
        cursor = document.next_sibling(node)?;
    }
    assert!(found_text.is_some(), "the seeded text node keeps its data");
    Ok(())
}

/// `createElementNS` and the `*AttributeNS` family over the runtime document.
///
/// Spec: WHATWG DOM §4.5 (`createElementNS`), §1.4 (validate and extract), and
/// §4.9 (namespace attribute APIs).
#[test]
fn namespaced_elements_and_attributes_reach_the_real_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        document.body.appendChild(host);
        var el = document.createElementNS('urn:example', 'p:div');
        host.appendChild(el);
        el.setAttributeNS('urn:one', 'a:name', '1');
        el.setAttributeNS(null, 'plain', 'p');
        var reflected =
          el.prefix === 'p'
          && el.localName === 'div'
          && el.tagName === 'p:div'
          && el.nodeName === 'p:div'
          && el.namespaceURI === 'urn:example'
          && el.getAttributeNS('urn:one', 'name') === '1'
          && el.hasAttributeNS('urn:one', 'name') === true
          && el.hasAttributeNS('urn:two', 'name') === false
          && el.getAttributeNS(null, 'plain') === 'p'
          && el.getAttributeNames().join(',') === 'a:name,plain'
          && el.attributes[0].namespaceURI === 'urn:one'
          && el.attributes[0].prefix === 'a'
          && el.attributes[0].localName === 'name';
        function throwsName(fn) {
          try { fn(); return 'no throw'; } catch (e) { return e.name; }
        }
        var invalid = throwsName(function () {
          document.createElementNS('urn:example', '1bad');
        });
        var missingNamespace = throwsName(function () {
          el.setAttributeNS(null, 'p:name', 'x');
        });
        el.removeAttributeNS('urn:one', 'name');
        var removed = el.getAttributeNS('urn:one', 'name') === null
          && el.attributes.length === 1
          && el.attributes[0].name === 'plain';
        ",
    )?;

    for source in ["reflected", "removed"] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    assert_eq!(window.eval("invalid")?.value, "InvalidCharacterError");
    assert_eq!(window.eval("missingNamespace")?.value, "NamespaceError");

    let document = window.document().ok_or_else(|| missing("no document"))?;
    let body = document
        .first_child(
            document
                .first_child(document.root())?
                .ok_or_else(|| missing("no document element"))?,
        )?
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("no seeded host"))?;
    let element = document
        .first_child(host)?
        .ok_or_else(|| missing("host has no namespaced child"))?;

    assert_eq!(document.element_prefix(element)?, Some("p"));
    assert_eq!(document.element_local_name(element)?, "div");
    assert_eq!(document.element_qualified_name(element)?, "p:div");
    assert_eq!(document.node_name(element)?, "p:div");
    assert_eq!(
        document.element_namespace_uri(element)?,
        Some("urn:example")
    );
    assert_eq!(document.outer_html(element)?, "<p:div plain=\"p\"></p:div>");
    assert_eq!(
        document.get_attribute_ns(element, None, "plain")?,
        Some("p")
    );
    assert_eq!(document.attribute_names(element)?, ["plain"]);
    Ok(())
}

/// Selection API §Selection interface over the runtime document: the
/// `[SameObject]` selection, anchor/focus, `getRangeAt(0)` identity, and
/// `collapse` reach the real tree. Detached nodes and doctypes follow the
/// specified abort/error split.
#[test]
fn selection_singleton_and_boundary_accessors_reach_the_runtime_document() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        var hello = document.createTextNode('Hello ');
        host.appendChild(hello);
        var bold = document.createElement('b');
        bold.textContent = 'world';
        host.appendChild(bold);
        document.body.appendChild(host);

        function throwsName(fn) {
          try { fn(); return 'no throw'; } catch (e) { return e.name; }
        }

        var selection = document.getSelection();
        var shared = window.getSelection() === selection && getSelection() === selection;
        var initial = selection.rangeCount === 0
          && selection.type === 'None'
          && selection.direction === 'none'
          && selection.isCollapsed === true
          && selection.anchorNode === null
          && selection.focusNode === null
          && selection.anchorOffset === 0
          && selection.focusOffset === 0
          && selection.toString() === '';

        selection.selectAllChildren(host);
        var selected = selection.rangeCount === 1
          && selection.type === 'Range'
          && selection.direction === 'forward'
          && selection.isCollapsed === false
          && selection.anchorNode === host
          && selection.anchorOffset === 0
          && selection.focusNode === host
          && selection.focusOffset === 2
          && selection.toString() === 'Hello world';

        var range = selection.getRangeAt(0);
        var rangeOk = range === selection.getRangeAt(0)
          && range.startContainer === host
          && range.startOffset === 0
          && range.endContainer === host
          && range.endOffset === 2
          && range.collapsed === false
          && range.toString() === 'Hello world';
        var rangeTooHigh = throwsName(function () { selection.getRangeAt(1); });

        selection.collapse(bold.firstChild, 3);
        var caret = selection.type === 'Caret'
          && selection.isCollapsed === true
          && selection.anchorNode === bold.firstChild
          && selection.anchorOffset === 3
          && selection.focusOffset === 3
          && selection.toString() === '';

        var detached = document.createElement('p');
        detached.textContent = 'x';
        selection.collapse(detached.firstChild, 1);
        var detachedCollapseAborts = selection.anchorNode === bold.firstChild
          && selection.anchorOffset === 3;

        selection.collapse(null);
        var clearedByNull = selection.rangeCount === 0 && selection.type === 'None';

        var doctype = document.implementation.createDocumentType('x', '', '');
        var doctypeError = throwsName(function () { selection.collapse(doctype, 0); });
        var offsetError = throwsName(function () { selection.collapse(bold.firstChild, 99); });
        ",
    )?;

    for source in [
        "shared",
        "initial",
        "selected",
        "rangeOk",
        "caret",
        "detachedCollapseAborts",
        "clearedByNull",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    assert_eq!(window.eval("rangeTooHigh")?.value, "IndexSizeError");
    assert_eq!(window.eval("doctypeError")?.value, "InvalidNodeTypeError");
    assert_eq!(window.eval("offsetError")?.value, "IndexSizeError");

    let document = window.document().ok_or_else(|| missing("no document"))?;
    assert!(document.selection().range().is_none());
    Ok(())
}

/// Selection API §Selection interface: `removeAllRanges`, `addRange`,
/// `removeRange`, and `deleteFromDocument` update the real tree and report the
/// specified empty-selection errors.
#[test]
fn selection_range_add_remove_and_delete_mutate_the_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        var hello = document.createTextNode('Hello ');
        host.appendChild(hello);
        var bold = document.createElement('b');
        bold.textContent = 'world';
        host.appendChild(bold);
        document.body.appendChild(host);

        function throwsName(fn) {
          try { fn(); return 'no throw'; } catch (e) { return e.name; }
        }

        var selection = document.getSelection();
        selection.selectAllChildren(host);
        var saved = selection.getRangeAt(0);
        selection.removeAllRanges();
        var removedAll = selection.rangeCount === 0
          && selection.type === 'None'
          && selection.toString() === '';
        var emptyRangeError = throwsName(function () { selection.getRangeAt(0); });
        var emptyStateError = throwsName(function () { selection.collapseToStart(); });
        selection.addRange(saved);
        var restored = selection.rangeCount === 1 && selection.toString() === 'Hello world';
        selection.removeRange(saved);
        var removedOne = selection.rangeCount === 0;

        var beforeAnchor = selection.anchorNode;
        var detachedHost = document.createElement('div');
        detachedHost.textContent = 'zz';
        selection.selectAllChildren(detachedHost);
        var selectDetachedAborts = selection.anchorNode === beforeAnchor;

        selection.selectAllChildren(bold.firstChild);
        var textSelected = selection.toString() === 'world';
        selection.deleteFromDocument();
        var deleted = bold.textContent === ''
          && selection.type === 'Caret'
          && selection.isCollapsed === true
          && selection.anchorNode === bold.firstChild
          && selection.anchorOffset === 0;
        ",
    )?;

    for source in [
        "removedAll",
        "restored",
        "removedOne",
        "selectDetachedAborts",
        "textSelected",
        "deleted",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    assert_eq!(window.eval("emptyRangeError")?.value, "IndexSizeError");
    assert_eq!(window.eval("emptyStateError")?.value, "InvalidStateError");

    // The host selection is the one the script left: the deleted `world` text
    // node is collapsed at offset 0 and its data is empty.
    let document = window.document().ok_or_else(|| missing("no document"))?;
    let body = document
        .first_child(
            document
                .first_child(document.root())?
                .ok_or_else(|| missing("no document element"))?,
        )?
        .ok_or_else(|| missing("no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("no seeded host"))?;
    let bold = document
        .first_child(host)?
        .and_then(|text| document.next_sibling(text).ok().flatten())
        .ok_or_else(|| missing("host has no bold child"))?;
    let text = document
        .first_child(bold)?
        .ok_or_else(|| missing("bold has no text child"))?;
    assert_eq!(document.text_content(text)?, "");
    let range = document
        .selection()
        .range()
        .ok_or_else(|| missing("selection is empty"))?;
    assert_eq!(range.start().node, text);
    assert_eq!(range.start().offset, 0);
    assert_eq!(range.end().node, text);
    assert_eq!(range.end().offset, 0);
    Ok(())
}

/// One parsed document is a second tree, not a view of the primary document.
///
/// Spec: WHATWG DOM Parsing and Serialization §3, `DOMParser.parseFromString`
/// for `text/html`.
#[test]
fn dom_parser_returns_a_second_html_document() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;

    window.eval(
        "function errorName(fn) {
           try { fn(); return 'none'; } catch (error) { return error.name; }
         }
         function throwsType(fn) {
           try { fn(); return false; } catch (error) { return error instanceof TypeError; }
         }",
    )?;

    assert_eq!(
        window
            .eval("Object.getPrototypeOf(new DOMParser()) === DOMParser.prototype")?
            .value,
        "true"
    );
    assert_eq!(
        window
            .eval("throwsType(function () { DOMParser(); })")?
            .value,
        "true"
    );
    assert_eq!(
        window
            .eval("errorName(function () { new DOMParser().parseFromString('<p></p>'); })")?
            .value,
        "TypeError"
    );
    assert_eq!(
        window
            .eval(
                "errorName(function () { new DOMParser().parseFromString('<p></p>', 'text/plain'); })"
            )?
            .value,
        "TypeError"
    );

    window.eval(
        "var parsed = new DOMParser().parseFromString(
           '<!DOCTYPE html><html><head><title>Parsed</title></head>' +
           '<body><div id=\"inside\">deep <b>text</b></div></body></html>',
           'text/html');
         var inside = parsed.getElementById('inside');",
    )?;

    for source in [
        "parsed !== document",
        "parsed.nodeType === 9",
        "parsed.ownerDocument === null",
        "parsed.documentElement.localName === 'html'",
        "parsed.documentElement.namespaceURI === 'http://www.w3.org/1999/xhtml'",
        "parsed.documentElement.ownerDocument === parsed",
        "parsed.title === 'Parsed'",
        "parsed.body !== document.body",
        "parsed.body.textContent.indexOf('deep text') >= 0",
        "inside.localName === 'div'",
        "inside.isConnected === true",
        "document.getElementById('inside') === null",
        "parsed.implementation !== document.implementation",
        "parsed.doctype.name === 'html'",
        "Object.getPrototypeOf(parsed) === Document.prototype",
        "Object.getPrototypeOf(inside) === HTMLDivElement.prototype",
        "parsed.querySelector('#inside') === inside",
        "parsed.querySelectorAll('b').length === 1",
        "parsed.getElementsByTagName('b')[0].localName === 'b'",
        "inside.matches('div#inside') === true",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    // Creation members of the parsed document build nodes in that document.
    assert_eq!(
        window
            .eval(
                "var made = parsed.createElement('span');
                 made.textContent = 'made';
                 parsed.body.appendChild(made);
                 var detached = parsed.createElement('i');
                 made.ownerDocument === parsed \
                   && made.parentNode === parsed.body \
                   && document.querySelector('span') === null \
                   && detached.isConnected === false"
            )?
            .value,
        "true"
    );

    // The primary document's skeleton is untouched: no parser output leaked in.
    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let body = document
        .first_child(
            document
                .first_child(document.root())?
                .ok_or_else(|| missing("no document element"))?,
        )?
        .ok_or_else(|| missing("no body"))?;
    assert!(document.first_child(body)?.is_none());
    Ok(())
}

/// `application/xml` keeps namespaces, prefixes, attributes, and the doctype.
///
/// Spec: WHATWG DOM Parsing §3 (`text/xml`, `application/xml`,
/// `application/xhtml+xml`, `image/svg+xml`).
#[test]
fn dom_parser_builds_a_namespace_aware_xml_document() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;

    window.eval(
        "function errorName(fn) {
           try { fn(); return 'none'; } catch (error) { return error.name; }
         }
         var xml = new DOMParser().parseFromString(
           '<!DOCTYPE root><root xmlns=\"urn:x\" xmlns:p=\"urn:p\">' +
           '<p:child p:attr=\"v\">text</p:child></root>',
           'application/xml');
         var rootElement = xml.documentElement;
         var child = rootElement.firstChild;",
    )?;

    for source in [
        "xml.nodeType === 9",
        "xml.doctype.name === 'root'",
        "rootElement.localName === 'root'",
        "rootElement.prefix === null",
        "rootElement.namespaceURI === 'urn:x'",
        "rootElement.getAttribute('xmlns') === 'urn:x'",
        "rootElement.getAttributeNS('http://www.w3.org/2000/xmlns/', 'p') === 'urn:p'",
        "child.localName === 'child'",
        "child.prefix === 'p'",
        "child.namespaceURI === 'urn:p'",
        "child.nodeName === 'p:child'",
        "child.getAttributeNS('urn:p', 'attr') === 'v'",
        "child.textContent === 'text'",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }

    // `text/xml`, `application/xhtml+xml`, and `image/svg+xml` use the same parser.
    assert_eq!(
        window
            .eval(
                "new DOMParser().parseFromString('<a/>', 'text/xml').documentElement.localName === 'a' \
                 && new DOMParser().parseFromString('<b/>', 'application/xhtml+xml').documentElement.localName === 'b' \
                 && new DOMParser().parseFromString('<svg/>', 'image/svg+xml').documentElement.localName === 'svg'"
            )?
            .value,
        "true"
    );

    // Character data and CDATA coalesce into one text node, as a DOM tree
    // cannot hold adjacent text siblings (WHATWG DOM §4.10).
    assert_eq!(
        window
            .eval(
                "var mixed = new DOMParser().parseFromString('<a>x<![CDATA[y]]>z</a>', 'application/xml').documentElement;
                 mixed.childNodes.length === 1 && mixed.textContent === 'xyz'"
            )?
            .value,
        "true"
    );

    // Malformed XML yields a parsererror document instead of an exception.
    assert_eq!(
        window
            .eval(
                "var broken = new DOMParser().parseFromString('<a><b></a>', 'application/xml');
                 broken.documentElement.localName === 'parsererror' \
                   && broken.documentElement.namespaceURI === 'http://www.mozilla.org/newlayout/xml/parsererror.xml' \
                   && broken.documentElement.textContent.length > 0"
            )?
            .value,
        "true"
    );

    // WHATWG DOM §4.2.3: moving a node between two documents adopts it into the
    // destination document while preserving wrapper identity and detaching it
    // from the source tree.
    assert_eq!(
        window
            .eval(
                "var html = new DOMParser().parseFromString('<html></html>', 'text/html');
                 var moved = xml.documentElement;
                 html.documentElement.appendChild(moved);
                 [moved.ownerDocument === html,
                  html.documentElement.lastChild === moved,
                  xml.documentElement === null].join(',')"
            )?
            .value,
        "true,true,true"
    );
    Ok(())
}

/// `MutationObserver` records over the runtime document.
///
/// Spec: WHATWG DOM §4.3.2 (`MutationObserverInit`), §4.3.3 (`MutationRecord`),
/// and §4.3.5 (`takeRecords`). The synchronous `takeRecords` path proves the
/// record objects carry the wrapped target, `NodeList` children, and old value
/// before any notification runs.
#[test]
fn mutation_observer_take_records_reports_host_mutations() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         document.body.appendChild(host);
         var called = 0;
         var mo = new MutationObserver(function () { called += 1; });
         mo.observe(host, {
           attributes: true,
           attributeOldValue: true,
           childList: true,
         });
         host.setAttribute('data-x', 'one');
         host.setAttribute('data-x', 'two');
         var child = document.createElement('span');
         host.appendChild(child);
         var records = mo.takeRecords();
         var first = records[0];
         var second = records[1];
         var third = records[2];
         var summary = [
           first instanceof MutationRecord,
           first.type,
           first.attributeName,
           first.oldValue === null,
           first.target === host,
           first.addedNodes.length,
           first.removedNodes.length,
           first.attributeNamespace === null,
           first.previousSibling === null,
           first.nextSibling === null,
           third.type,
           third.addedNodes.length,
           third.addedNodes[0] === child,
           third.removedNodes.length,
           third.attributeName === null,
           third.oldValue === null,
           second.oldValue,
           mo.takeRecords().length,
         ].join(',');",
    )?;
    assert_eq!(
        window.eval("summary")?.value,
        "true,attributes,data-x,true,true,0,0,true,true,true,childList,1,true,0,true,true,one,0"
    );
    // Notification already consumed the queue; no callback runs at the checkpoint.
    assert_eq!(window.eval("called")?.value, "0");
    Ok(())
}

/// `MutationObserver` notification runs at the microtask checkpoint with the
/// observer as `this` and two arguments, in creation order.
///
/// Spec: WHATWG DOM §4.3, notify mutation observers.
#[test]
fn mutation_observer_notifies_after_eval_in_creation_order() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var order = [];
         var detail = [];
         var firstTarget = document.createElement('div');
         var secondTarget = document.createElement('div');
         document.body.appendChild(firstTarget);
         document.body.appendChild(secondTarget);
         function record(label) {
           return function (records, observer) {
             order.push(label);
             detail.push(records.length);
             detail.push(this === observer);
             detail.push(arguments.length);
             detail.push(records[0] instanceof MutationRecord);
             detail.push(records[0].type);
           };
         }
         var first = new MutationObserver(record('first'));
         var second = new MutationObserver(record('second'));
         first.observe(firstTarget, { attributes: true });
         second.observe(secondTarget, { attributes: true });
         secondTarget.setAttribute('data-test', '');
         firstTarget.setAttribute('data-test', '');",
    )?;
    // The record queues were created in the opposite order, but notification
    // follows creation order and already ran at the end of the eval.
    assert_eq!(window.eval("order.join(',')")?.value, "first,second");
    assert_eq!(
        window.eval("detail.join(',')")?.value,
        "1,true,2,true,attributes,1,true,2,true,attributes"
    );
    Ok(())
}

/// `MutationObserver.disconnect` drops queued records, stops registration, and a
/// later `observe` starts a fresh queue.
///
/// Spec: WHATWG DOM §4.3.4 and §4.3.2.
#[test]
fn mutation_observer_disconnect_clears_and_restarts_the_queue() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         document.body.appendChild(host);
         var seen = [];
         var mo = new MutationObserver(function (records) {
           seen.push(records.length + ':' + records[0].oldValue);
         });
         mo.observe(host, { attributes: true, attributeOldValue: true });
         host.id = 'before';
         mo.disconnect();
         var afterDisconnect = mo.takeRecords().length;
         host.id = 'while-disconnected';
         mo.observe(host, { attributes: true, attributeOldValue: true });
         host.id = 'after';",
    )?;
    assert_eq!(window.eval("afterDisconnect")?.value, "0");
    assert_eq!(window.eval("seen.join(',')")?.value, "1:while-disconnected");
    Ok(())
}

/// The Web IDL argument and `MutationObserverInit` `TypeError` cases.
///
/// Spec: WHATWG DOM §4.3.1, §4.3.2, and Web IDL §3.2.7.
#[test]
fn mutation_observer_rejects_invalid_arguments_and_options() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         document.body.appendChild(host);
         function throws(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         var mo = new MutationObserver(function () {});
         var cases = [
           throws(function () { new MutationObserver(); }),
           throws(function () { MutationObserver(function () {}); }),
           throws(function () { new MutationObserver(1); }),
           throws(function () { mo.observe(host, {}); }),
           throws(function () {
             mo.observe(host, { attributes: false, attributeOldValue: true });
           }),
           throws(function () {
             mo.observe(host, { attributes: false, attributeFilter: ['x'] });
           }),
           throws(function () {
             mo.observe(host, { characterData: false, characterDataOldValue: true });
           }),
           throws(function () { mo.observe({}, { childList: true }); }),
         ];
         // Present old-value members auto-enable their group when the group
         // member is omitted, even when the old-value member is false.
         mo.observe(document, { attributeOldValue: false });
         mo.disconnect();
         mo.observe(document, { characterDataOldValue: false });
         mo.disconnect();",
    )?;
    assert_eq!(
        window.eval("cases.join(',')")?.value,
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
    );
    Ok(())
}

/// `subtree` and `attributeFilter` narrow the host registrations and records.
///
/// Spec: WHATWG DOM §4.3.2 (`subtree`, `attributeFilter`).
#[test]
fn mutation_observer_subtree_and_attribute_filter() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var host = document.createElement('div');
         var kid = document.createElement('span');
         host.appendChild(kid);
         document.body.appendChild(host);
         var seen = [];
         var mo = new MutationObserver(function (records) {
           seen.push(records.map(function (record) {
             return record.type + ':' + record.attributeName + ':' + record.oldValue;
           }).join('|'));
         });
         mo.observe(host, {
           subtree: true,
           attributes: true,
           attributeOldValue: true,
           attributeFilter: ['data-keep'],
         });
         kid.setAttribute('data-skip', '1');
         kid.setAttribute('data-keep', '2');
         kid.setAttribute('data-keep', '3');
         host.setAttribute('data-skip', '4');",
    )?;
    assert_eq!(
        window.eval("seen.join(',')")?.value,
        "attributes:data-keep:null|attributes:data-keep:2"
    );
    Ok(())
}

/// Spec: WHATWG DOM §§4.2.6, 4.5, 4.6 and Selectors 5 §§2.1, 8.
#[test]
fn selector_levels_follow_each_document_mode_and_live_class_tokens() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let result = window.eval(
        r"
        var parser = new DOMParser();
        var markup = '<h2 class=FOO-top></h2><p class=foo--child></p>';
        var quirky = parser.parseFromString(markup, 'text/html');
        var standard = parser.parseFromString('<!doctype html>'+markup, 'text/html');
        var heading = quirky.querySelector(':heading(2)');
        var before = [
          quirky.compatMode,standard.compatMode,
          quirky.querySelectorAll('.foo-*').length,
          standard.querySelectorAll('.foo-*').length,
          heading.matches('.FOO-*'),heading.matches('.foo-top'),
          heading.matches(':has(+ .foo--*)')
        ];
        heading.className='foo--top';
        before.push(quirky.querySelectorAll('.foo-*').length);
        before.join(',');
    ",
    )?;
    assert_eq!(result.value, "BackCompat,CSS1Compat,1,0,false,true,true,0");
    Ok(())
}

#[test]
fn image_handler_has_its_own_listener_identity_and_position() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let outcome = window.eval(
        r#"
        var img = new Image(16, 24);
        var calls = [];
        function onload() { calls.push("same"); }
        img.onload = onload;
        img.addEventListener("load", onload);
        img.dispatchEvent(new Event("load"));
        img.removeEventListener("load", onload);
        img.addEventListener("load", function () { calls.push("last"); });
        img.onload = function () { calls.push("updated"); };
        img.dispatchEvent(new Event("load"));
        img.onload = null;
        img.dispatchEvent(new Event("load"));
        [img.width, img.height, calls.join(",")].join("|");
        "#,
    )?;
    assert_eq!(outcome.value, "16|24|same,same,updated,last,last");
    Ok(())
}

#[test]
fn document_cookie_and_font_face_set_methods_work() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let outcome = window.eval(
        r#"
        var empty = document.cookie;
        document.cookie = "a=1; path=/";
        document.cookie = "b=2; SameSite=Lax";
        document.cookie = "secret=x; HttpOnly";
        var both = document.cookie;
        document.cookie = "a=10";
        document.cookie = "b=; Max-Age=0";
        var updated = document.cookie;
        var visited = [];
        document.fonts.forEach(function (face) { visited.push(face); });
        [
          empty === "",
          both,
          updated,
          document.fonts.size,
          document.fonts.status,
          document.fonts.check("12px sans-serif"),
          Array.from(document.fonts.values()).length,
          visited.length
        ].join("|");
        "#,
    )?;
    assert_eq!(outcome.value, "true|a=1; b=2|a=10|0|loaded|true|0|0");
    Ok(())
}

#[test]
fn message_channel_delivers_tasks_in_fifo_order() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host.window().eval(
        r#"
        var log = [];
        var ch = new MessageChannel();
        ch.port1.onmessage = function (ev) {
          log.push("m:" + ev.data + ":" + (ev instanceof MessageEvent) + ":" + (ev.target === ch.port1));
        };
        ch.port2.postMessage("first");
        ch.port2.postMessage("second");
        var ch2 = new MessageChannel();
        var deferred = [];
        ch2.port1.addEventListener("message", function (ev) { deferred.push(ev.data); });
        ch2.port2.postMessage("queued");
        "#,
    )?;
    assert_eq!(
        loop_host
            .window()
            .eval("log.length + ',' + deferred.length")?
            .value,
        "0,0"
    );
    loop_host.pump(16)?;
    assert_eq!(
        loop_host
            .window()
            .eval("log.join('|') + '||' + deferred.length")?
            .value,
        "m:first:true:true|m:second:true:true||0"
    );
    loop_host.window().eval("ch2.port1.start();")?;
    loop_host.pump(16)?;
    assert_eq!(
        loop_host.window().eval("deferred.join(',')")?.value,
        "queued"
    );
    Ok(())
}

/// Spec: WHATWG HTML §8.6.1 step 11 vs §9.3.3 (`MessagePort.postMessage`).
/// The 4 ms nested-timer clamp applies solely to `setTimeout`/`setInterval`
/// chains past nesting level 5, never to `MessageChannel` task chains (such as
/// React 19's scheduler).
#[test]
fn message_channel_chain_is_not_clamped_by_html_4ms_timer_nesting() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "var mcSteps = 0;
         var ch = new MessageChannel();
         ch.port1.onmessage = function() {
             mcSteps++;
             if (mcSteps < 12) ch.port2.postMessage(null);
         };
         ch.port2.postMessage(null);",
    )?;
    let outcome = window.run_due_timers(0)?;
    assert_eq!(outcome.errors, Vec::<String>::new());
    assert_eq!(
        window.eval("String(mcSteps)")?.value,
        "12",
        "MessageChannel chain must complete in one pump without 4ms timer clamping"
    );
    assert_eq!(window.next_timer_deadline()?, None);

    // Nested setTimeout(fn, 0) beyond depth 5 MUST still clamp to 4 ms.
    window.eval(
        "var stSteps = 0;
         function step() {
             stSteps++;
             if (stSteps < 10) setTimeout(step, 0);
         }
         setTimeout(step, 0);",
    )?;
    let _ = window.run_due_timers(0)?;
    assert_eq!(
        window.eval("String(stSteps)")?.value,
        "5",
        "nested setTimeout(fn, 0) must clamp at nesting level > 5"
    );
    assert_eq!(window.next_timer_deadline()?, Some(4));
    Ok(())
}

#[test]
fn foreach_and_mutation_observer_survive_minor_gc_mid_callback() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    let outcome = loop_host.window().eval(
        r#"
        var alloc = function () {
          for (var i = 0; i < 24000; i += 1) { ({ i: i }); }
        };
        document.body.innerHTML = "<div id='t' class='alpha beta gamma'></div><span>1</span><span>2</span><span>3</span>";
        var seen = [];
        document.querySelectorAll("span").forEach(function (el, idx, list) {
          alloc();
          seen.push(el.textContent + ":" + idx + ":" + list.length);
        });
        var div = document.getElementById("t");
        var cls = [];
        div.classList.forEach(function (tok, idx, list) {
          alloc();
          cls.push(tok + ":" + idx + ":" + list.length);
        });
        var fd = new FormData();
        fd.append("a", "1");
        fd.append("b", "2");
        var fds = [];
        fd.forEach(function (v, k) {
          alloc();
          fds.push(k + "=" + v);
        });
        var sp = new URLSearchParams("x=10&y=20");
        var sps = [];
        sp.forEach(function (v, k) {
          alloc();
          sps.push(k + "=" + v);
        });
        var hd = new Headers({ "X-One": "one", "X-Two": "two" });
        var hds = [];
        hd.forEach(function (v, k) {
          alloc();
          hds.push(k + "=" + v);
        });
        var obsLog = [];
        var o1 = new MutationObserver(function (recs) { alloc(); obsLog.push("o1:" + recs.length); });
        var o2 = new MutationObserver(function (recs) { alloc(); obsLog.push("o2:" + recs.length); });
        o1.observe(div, { attributes: true });
        o2.observe(div, { attributes: true });
        div.setAttribute("data-ping", "1");
        seen.join(",") + "|" + cls.join(",") + "|" + fds.join(",") + "|" + sps.join(",") + "|" + hds.join(",")
        "#,
    )?;
    assert_eq!(
        outcome.value,
        "1:0:3,2:1:3,3:2:3|alpha:0:3,beta:1:3,gamma:2:3|a=1,b=2|x=10,y=20|x-one=one,x-two=two"
    );
    loop_host.pump(4)?;
    assert_eq!(
        loop_host.window().eval("obsLog.join(',')")?.value,
        "o1:1,o2:1"
    );
    Ok(())
}

#[test]
fn document_import_node_clones_across_documents_and_validates_receivers() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let outcome = window.eval(
        r#"
        var parser = new DOMParser();
        var other = parser.parseFromString("<section id='src'><em>hi</em></section>", "text/html");
        var src = other.getElementById("src");
        var shallow = document.importNode(src);
        var deep = document.importNode(src, true);
        var optsDeep = document.importNode(src, { selfOnly: false });
        var optsSelf = document.importNode(src, { selfOnly: true });
        document.body.appendChild(deep);
        var docErr = "";
        try { document.importNode(other, true); } catch (e) { docErr = e.name; }
        var host = document.createElement("div");
        var sr = host.attachShadow({ mode: "open" });
        var srErr = "";
        try { document.importNode(sr, true); } catch (e) { srErr = e.name; }
        [
          shallow.ownerDocument === document,
          shallow.childNodes.length,
          deep.ownerDocument === document,
          deep.firstChild.tagName,
          deep.firstChild.textContent,
          src.ownerDocument === other,
          optsDeep.childNodes.length,
          optsSelf.childNodes.length,
          docErr,
          srErr
        ].join("|")
        "#,
    )?;
    assert_eq!(
        outcome.value,
        "true|0|true|EM|hi|true|1|0|NotSupportedError|NotSupportedError"
    );
    Ok(())
}

/// `CDATASection` inherits from `Text` with standard `WebIDL` constructor and
/// prototype chaining (`WHATWG DOM §4.11`).
#[test]
fn cdata_section_inherits_from_text_with_expected_prototype_chain() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let outcome = window.eval(
        r"
        let ctorErr = '';
        try { new CDATASection(); } catch (e) { ctorErr = e.name; }
        [
          typeof CDATASection === 'function',
          CDATASection.prototype instanceof Text,
          CDATASection.prototype instanceof CharacterData,
          CDATASection.prototype instanceof Node,
          Object.getPrototypeOf(CDATASection.prototype) === Text.prototype,
          Object.getPrototypeOf(CDATASection) === Text,
          CDATASection.CDATA_SECTION_NODE === 4,
          CDATASection.prototype[Symbol.toStringTag] === 'CDATASection',
          ctorErr === 'TypeError'
        ].every(Boolean)
        ",
    )?;
    assert_eq!(outcome.value, "true");
    Ok(())
}

/// `btoa`, `atob`, and `PromiseRejectionEvent` follow WHATWG HTML §8.4 and §8.1.7.3.1.
#[test]
fn btoa_atob_and_promise_rejection_event_follow_html_spec() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let outcome = window.eval(
        r"
        const encoded = btoa('hello world');
        const decoded = atob(encoded);
        const padded = atob(' Y Q == ');
        const latin1 = btoa('\u00FF\u0000A');
        const roundtrip = atob(latin1);
        let highRangeErr = '';
        try { btoa('\u0100'); } catch (e) { highRangeErr = e.name; }
        let badBase64Err = '';
        try { atob('!!!'); } catch (e) { badBase64Err = e.name; }

        const p = Promise.resolve(7);
        const pre = new PromiseRejectionEvent('unhandledrejection', {
            promise: p,
            reason: 'boom',
            cancelable: true
        });
        let missingPromiseErr = '';
        try { new PromiseRejectionEvent('unhandledrejection', { reason: 'x' }); }
        catch (e) { missingPromiseErr = e.name; }

        [
            encoded === 'aGVsbG8gd29ybGQ=',
            decoded === 'hello world',
            padded === 'a',
            roundtrip.charCodeAt(0) === 255 && roundtrip.charCodeAt(1) === 0 && roundtrip.charCodeAt(2) === 65,
            highRangeErr === 'InvalidCharacterError',
            badBase64Err === 'InvalidCharacterError',
            pre instanceof Event,
            pre instanceof PromiseRejectionEvent,
            pre.type === 'unhandledrejection',
            pre.cancelable === true,
            pre.promise === p,
            pre.reason === 'boom',
            missingPromiseErr === 'TypeError'
        ].every(Boolean)
        ",
    )?;
    assert_eq!(outcome.value, "true");
    Ok(())
}

/// `XMLHttpRequest` drives both async and synchronous requests through the
/// window fetch host, firing `ProgressEvent` and `readystatechange` transitions.
#[test]
fn xml_http_request_sync_and_async_share_fetch_host_and_progress_events() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host
        .window()
        .set_url_base("https://app.example.test/index.html")?;
    loop_host
        .window()
        .set_fetch_handler(|req: &HostFetchRequest| {
            if req.url == "https://app.example.test/api/echo" {
                Ok(HostFetchResponse {
                    status: 200,
                    status_text: "OK".to_owned(),
                    headers: vec![
                        ("Content-Type".to_owned(), "application/json".to_owned()),
                        ("X-Echo".to_owned(), req.method.clone()),
                    ],
                    body: format!(
                        r#"{{"method":"{}","body":"{}"}}"#,
                        req.method,
                        String::from_utf8_lossy(&req.body)
                    )
                    .into_bytes(),
                    url: req.url.clone(),
                    redirected: false,
                    response_type: None,
                })
            } else if req.url == "https://app.example.test/api/sync" {
                Ok(HostFetchResponse {
                    status: 201,
                    status_text: "Created".to_owned(),
                    headers: vec![("Content-Type".to_owned(), "text/plain".to_owned())],
                    body: b"sync-ok".to_vec(),
                    url: req.url.clone(),
                    redirected: false,
                    response_type: None,
                })
            } else {
                Err(format!("unexpected url: {}", req.url))
            }
        });

    loop_host.window().eval(
        r"
        window.xhrLog = [];
        var sync = new XMLHttpRequest();
        sync.open('GET', '/api/sync', false);
        sync.send();
        window.xhrLog.push('sync:' + sync.readyState + ':' + sync.status + ':' + sync.responseText);

        var xhr = new XMLHttpRequest();
        xhr.responseType = 'json';
        xhr.onreadystatechange = function () {
            window.xhrLog.push('rs:' + xhr.readyState);
        };
        xhr.onload = function (e) {
            window.xhrLog.push(
                'load:' + (e instanceof ProgressEvent) + ':' + xhr.status + ':' +
                xhr.getResponseHeader('X-Echo') + ':' + xhr.response.method + ':' + xhr.response.body
            );
        };
        xhr.onloadend = function () {
            window.xhrLog.push('end:' + (xhr.readyState === XMLHttpRequest.DONE));
        };
        xhr.open('POST', '/api/echo');
        xhr.setRequestHeader('X-Custom', '1');
        xhr.send('ping');
        ",
    )?;
    loop_host.pump(8)?;
    assert_eq!(
        loop_host.window().eval("window.xhrLog.join('|')")?.value,
        "sync:4:201:sync-ok|rs:1|rs:2|rs:3|rs:4|load:true:200:POST:POST:ping|end:true"
    );
    Ok(())
}

/// Spec: WHATWG HTML §7.3.1 (`Document.location`, `Document.defaultView`) and
/// §3.1.3 (`Document.referrer`).
#[test]
fn document_location_default_view_and_referrer() -> Result<(), Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_url_base("https://app.example.test/docs/intro?tab=1#top")?;

    assert_eq!(
        window.eval("document.location === window.location")?.value,
        "true"
    );
    assert_eq!(
        window.eval("document.location.href")?.value,
        "https://app.example.test/docs/intro?tab=1#top"
    );
    assert_eq!(window.eval("document.location.protocol")?.value, "https:");
    assert_eq!(
        window.eval("document.location.hostname")?.value,
        "app.example.test"
    );
    assert_eq!(
        window.eval("document.location.pathname")?.value,
        "/docs/intro"
    );
    assert_eq!(window.eval("document.location.search")?.value, "?tab=1");
    assert_eq!(window.eval("document.location.hash")?.value, "#top");
    assert_eq!(
        window.eval("document.defaultView === window")?.value,
        "true"
    );
    assert_eq!(
        window
            .eval("typeof document.referrer === 'string' && document.referrer === ''")?
            .value,
        "true"
    );
    assert_eq!(
        window.eval("document.URL")?.value,
        "https://app.example.test/docs/intro?tab=1#top"
    );
    assert_eq!(window.eval("document.domain")?.value, "app.example.test");
    assert_eq!(
        window
            .eval("document.domain = 'example.test'; document.domain")?
            .value,
        "app.example.test"
    );

    // `[PutForwards=href]` on `Document.location`.
    window.eval("document.location = '/docs/next#sec'")?;
    assert_eq!(
        window.eval("window.location.href")?.value,
        "https://app.example.test/docs/next#sec"
    );

    // Documents without a browsing context still report `null` for `location`
    // and `defaultView`, `""` for `domain`, `"about:blank"` for `URL`, and
    // assigning `location` is a no-op.
    assert_eq!(
        window
            .eval(
                "(function () { \
                   var detached = new Document(); \
                   var before = detached.location === null && detached.defaultView === null && detached.domain === '' && detached.URL === 'about:blank'; \
                   detached.location = '/ignored'; \
                   return before && detached.location === null && window.location.pathname === '/docs/next'; \
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: WHATWG DOM §7.1 (`DOMTokenList.prototype.supports`), WHATWG HTML §4.6.6 & §4.8.5.
#[test]
fn dom_token_list_supports_validates_tokens_and_attributes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval(
                "(function () { \
                   var link = document.createElement('link'); \
                   var iframe = document.createElement('iframe'); \
                   var div = document.createElement('div'); \
                   var classThrows = false; \
                   try { div.classList.supports('x'); } catch (e) { classThrows = e.name === 'TypeError'; } \
                   var missingArgThrows = false; \
                   try { link.relList.supports(); } catch (e) { missingArgThrows = e.name === 'TypeError'; } \
                   return link.relList.supports('prefetch') === true \
                     && link.relList.supports('MODULEPRELOAD') === true \
                     && link.relList.supports('not-a-real-rel') === false \
                     && iframe.sandbox.supports('allow-scripts') === true \
                     && iframe.sandbox.supports('allow-fake') === false \
                     && classThrows \
                     && missingArgThrows; \
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: WHATWG HTML §8.1.6.4 (async page module top-level `await` settles on
/// subsequent event-loop turns) and GC rooting across `watch_module_evaluation`.
#[test]
fn page_module_top_level_await_survives_gc_and_settles_via_timer()
-> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop
        .window()
        .set_url_base("https://app.example.test/index.html")?;
    event_loop.window().set_document_html(
        "<!doctype html><body>\
         <script type=\"module\">\
           var garbage = [];\
           for (var i = 0; i < 4000; i++) { garbage.push({ i: i, s: 'pad-' + i }); }\
           window.beforeAwait = garbage.length;\
           await new Promise(function (resolve) { setTimeout(function () { resolve('settled'); }, 5); });\
           window.afterAwait = 'done';\
         </script>\
         </body>",
    )?;
    let report = event_loop
        .window()
        .run_all_scripts_with(|_| ae_runtime::ClassicScriptLoad::Inert)?;
    assert_eq!(report.executed, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        event_loop.window().eval("window.beforeAwait")?.value,
        "4000"
    );
    assert_eq!(
        event_loop.window().eval("typeof window.afterAwait")?.value,
        "undefined"
    );
    event_loop.pump(16)?;
    assert_eq!(event_loop.window().eval("window.afterAwait")?.value, "done");
    Ok(())
}

/// Spec: ECMA-262 §13.3.6.1 (`EvaluateCall`) & §13.3.11 (Tagged Templates).
/// Callee binding must be resolved before effectful arguments (e.g. esbuild's
/// `__esm` helper `e(e = 0)`).
#[test]
fn callee_evaluates_before_effectful_arguments() -> Result<(), Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    assert_eq!(
        window
            .eval(
                "(function () { \
                   var esm = (e, t) => () => (e && (t = e(e = 0)), t); \
                   var init = esm(() => 42); \
                   var first = init(); \
                   var second = init(); \
                   var side = 0; \
                   var refBeforeArg = false; \
                   try { __ae_undeclared_callee(side = 1); } catch (err) { refBeforeArg = err.name === 'ReferenceError' && side === 0; } \
                   var tag = (parts, val) => parts[0] + ':' + val; \
                   var tagged = tag`v${tag = 0}`; \
                   return first === 42 && second === 42 && refBeforeArg && tagged === 'v:0' && tag === 0; \
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: CSSOM View §4/§4.2, WHATWG HTML §3.1.1/§7.3.1/§9.4.3, CSS Font Loading 3 §2.1/§3.1,
/// Geometry Interfaces 1 §3, Performance Timeline §3, WHATWG Encoding §8.5–§8.6.
#[test]
fn web_platform_globals_screen_dpr_post_message_font_face_dom_matrix_and_text_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop
        .window()
        .set_url_base("https://app.example.test/index.html")?;

    assert_eq!(
        event_loop
            .window()
            .eval(
                "(function () { \
                   var okScreen = typeof screen === 'object' && screen.width > 0 && screen.height > 0 \
                     && screen.colorDepth === 24 && screen.orientation.angle === 0; \
                   var okWin = devicePixelRatio === 1 && frames === window && parent === window \
                     && top === window && length === 0 && document instanceof HTMLDocument; \
                   var ff = new FontFace('Inter', 'url(/inter.woff2)', { weight: '600' }); \
                   document.fonts.add(ff); \
                   var okFont = ff.family === 'Inter' && ff.weight === '600' && ff.status === 'unloaded' \
                     && document.fonts.size === 1 && document.fonts.has(ff); \
                   ff.load(); \
                   okFont = okFont && ff.status === 'loaded'; \
                   document.fonts.delete(ff); \
                   okFont = okFont && document.fonts.size === 0; \
                   var po = new PerformanceObserver(function () {}); \
                   po.observe({ entryTypes: ['mark'] }); \
                   var okPerf = Array.isArray(PerformanceObserver.supportedEntryTypes) && po.takeRecords().length === 0; \
                   po.disconnect(); \
                   var m = new DOMMatrix('translate(10px, 20px) scale(2)'); \
                   var pt = m.transformPoint({ x: 3, y: 4 }); \
                   var inv = m.inverse().transformPoint(pt); \
                   var okMatrix = m.is2D && m.a === 2 && m.d === 2 && m.e === 10 && m.f === 20 \
                     && pt.x === 16 && pt.y === 28 && Math.abs(inv.x - 3) < 1e-9 && Math.abs(inv.y - 4) < 1e-9 \
                     && m.toString() === 'matrix(2, 0, 0, 2, 10, 20)' \
                     && m.toFloat32Array().length === 16; \
                   window.received = null; \
                   window.addEventListener('message', function (ev) { window.received = ev.data.msg + '@' + ev.origin; }); \
                   window.postMessage({ msg: 'hello' }, 'https://app.example.test'); \
                   return okScreen && okWin && okFont && okPerf && okMatrix; \
                 })()"
            )?
            .value,
        "true"
    );

    event_loop.pump(4)?;
    assert_eq!(
        event_loop.window().eval("window.received")?.value,
        "hello@https://app.example.test"
    );

    event_loop.window().eval(
        "(async function () { \
           var enc = new TextEncoderStream(); \
           var w = enc.writable.getWriter(); \
           var r = enc.readable.getReader(); \
           await w.write('hi'); \
           await w.close(); \
           var chunk = await r.read(); \
           var dec = new TextDecoderStream(); \
           var dw = dec.writable.getWriter(); \
           var dr = dec.readable.getReader(); \
           await dw.write(chunk.value); \
           await dw.close(); \
           var out = await dr.read(); \
           window.streamRoundTrip = enc.encoding + ':' + dec.encoding + ':' + out.value; \
         })()",
    )?;
    event_loop.pump(4)?;
    assert_eq!(
        event_loop.window().eval("window.streamRoundTrip")?.value,
        "utf-8:utf-8:hi"
    );
    Ok(())
}

/// Spec: ECMA-262 §15.7.14 & Aux Engine SPEC §9 — newly constructed class
/// instances, constructor arguments, and home objects must stay GC-rooted
/// across field initializer evaluation.
#[test]
fn class_field_initializers_survive_gc_during_construction()
-> Result<(), Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    assert_eq!(
        window
            .eval(
                "(function () { \
                   function churn(tag) { \
                     var count = 0; \
                     for (var i = 0; i < 1500; i++) { ({ k: tag + i }); count += 1; } \
                     return count; \
                   } \
                   class Inner { \
                     a = churn('in-a'); \
                     b = churn('in-b'); \
                     constructor(v) { this.v = v; } \
                   } \
                   class Outer { \
                     first = churn('out-1'); \
                     child = new Inner(99); \
                     second = churn('out-2'); \
                     constructor(argObj) { this.argVal = argObj.tag; } \
                   } \
                   var o = new Outer({ tag: 'ok' }); \
                   return o.first === 1500 && o.second === 1500 && o.child.a === 1500 && o.child.b === 1500 && o.child.v === 99 && o.argVal === 'ok'; \
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: WHATWG HTML §8.1.7.2 & §9.3 — cooperative `MessageChannel` task slices
/// each receive their own per-task instruction budget while a single runaway
/// callback still trips `instruction fuel exhausted`.
#[test]
fn cooperative_message_channel_tasks_get_per_task_fuel_while_runaway_stops()
-> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_instruction_fuel(5_000);
    event_loop.window().eval(
        "(function () { \
           var ch = new MessageChannel(); \
           window.slices = 0; \
           ch.port1.onmessage = function () { \
             var sum = 0; \
             for (var i = 0; i < 150; i++) { sum += i; } \
             window.slices += 1; \
             if (window.slices < 6) { ch.port2.postMessage(sum); } \
           }; \
           ch.port2.postMessage(0); \
         })()",
    )?;
    event_loop.pump(4)?;
    assert_eq!(event_loop.window().eval("window.slices")?.value, "6");

    // A single runaway callback still hits the per-task fuel guard.
    event_loop
        .window()
        .eval("setTimeout(function () { while (true) {} }, 0);")?;
    let Err(err) = event_loop.pump(2) else {
        return Err("runaway callback must exhaust fuel".into());
    };
    assert!(
        err.to_string().contains("instruction fuel exhausted"),
        "got {err}"
    );
    Ok(())
}

/// Spec: WHATWG HTML §8.1.7.2 & §9.3 — when a long cooperative `MessageChannel`
/// chain exceeds one pump's 4× cumulative fuel slice, `timer_pump` yields
/// cleanly between tasks instead of starving the next task to 0 fuel.
#[test]
fn cooperative_message_channel_chain_yields_across_pumps_instead_of_starving()
-> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().set_instruction_fuel(5_000);
    event_loop.window().eval(
        "(function () { \
           var ch = new MessageChannel(); \
           window.slices = 0; \
           ch.port1.onmessage = function () { \
             var sum = 0; \
             for (var i = 0; i < 200; i++) { sum += i; } \
             window.slices += 1; \
             if (window.slices < 25) { ch.port2.postMessage(sum); } \
           }; \
           ch.port2.postMessage(0); \
         })()",
    )?;
    event_loop.pump(16)?;
    assert_eq!(event_loop.window().eval("window.slices")?.value, "25");
    Ok(())
}

/// Spec: WHATWG HTML §2.5.1.2 — `document_base_href` caches the document's
/// first HTML `<base href>` per `doc_epoch` and invalidates immediately when
/// a `<base>` element is inserted, mutated, or removed.
#[test]
fn cached_document_base_href_updates_on_base_element_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_url_base("https://origin.example/docs/index.html")?;
    let result = window.eval(
        "var a = document.createElement('a');\
         a.setAttribute('href', 'guide.html');\
         document.body.appendChild(a);\
         var r0 = a.href;\
         var base = document.createElement('base');\
         base.setAttribute('href', 'https://cdn.example/v1/');\
         document.documentElement.insertBefore(base, document.body);\
         var r1 = a.href;\
         base.setAttribute('href', 'https://cdn.example/v2/');\
         var r2 = a.href;\
         base.remove();\
         var r3 = a.href;\
         [r0, r1, r2, r3].join('|')",
    )?;
    assert_eq!(
        result.value,
        "https://origin.example/docs/guide.html|https://cdn.example/v1/guide.html|https://cdn.example/v2/guide.html|https://origin.example/docs/guide.html"
    );
    Ok(())
}

/// Spec: ECMA-262 §12 (`InputElementRegExp`) — `/` immediately following a
/// template interpolation opener (`TemplateHead`/`TemplateMiddle`, `${`) starts
/// a regular expression literal, while `/` after a closing template tail stays
/// division.
#[test]
fn template_literal_interpolation_allows_regexp_literals() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval(r"`a:${/^[a-z]/.test('hello')}:b:${/thin/i.test('THIN')}`")?
            .value,
        "a:true:b:true"
    );
    assert_eq!(window.eval("`10` / 2")?.value, "5");
    Ok(())
}

/// Spec: CSSOM View §6.2 — `document.scrollingElement` returns
/// `document.documentElement` in standards mode and `document.body` in quirks
/// mode.
#[test]
fn document_scrolling_element_respects_compat_mode() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval("document.scrollingElement === document.documentElement")?
            .value,
        "true"
    );
    assert_eq!(
        window
            .eval("typeof document.scrollingElement.scrollTop")?
            .value,
        "number"
    );
    Ok(())
}

/// Spec: WHATWG HTML §4.10.7 & §4.10.10 — `HTMLSelectElement.prototype.{add,
/// remove, item, namedItem}` and `new Option(text, value, defaultSelected,
/// selected)`.
#[test]
fn html_select_add_remove_item_named_item_and_option_ctor() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval(
                "(function () {
                   var sel = document.createElement('select');
                   document.body.appendChild(sel);
                   var a = new Option('Alpha', 'a');
                   a.id = 'opt-a';
                   var b = new Option('Beta', 'b', true, true);
                   b.setAttribute('name', 'opt-b');
                   var c = document.createElement('option');
                   c.textContent = 'Gamma';
                   c.value = 'g';
                   sel.add(a);
                   sel.add(c);
                   sel.add(b, 1);
                   var order1 = [sel.item(0).value, sel.item(1).value, sel.item(2).value].join(',');
                   var byId = sel.namedItem('opt-a') === a;
                   var byName = sel.namedItem('opt-b') === b;
                   var oob = sel.item(99) === null && sel.namedItem('missing') === null;
                   var bText = b.text === 'Beta' && b.getAttribute('selected') === '';
                   sel.remove(1);
                   var order2 = [sel.options[0].value, sel.options[1].value].join(',');
                   var count2 = sel.length;
                   sel.remove();
                   var detached = sel.parentNode === null;
                   return order1 === 'a,b,g' && byId && byName && oob && bText && order2 === 'a,g' && count2 === 2 && detached;
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: WHATWG DOM §2.7 & §2.9 — bucketed listener dispatch preserves exact
/// registration order, duplicate suppression, `removeEventListener`,
/// `AbortSignal`, and IDL `on*` handlers alongside many unrelated listeners.
#[test]
fn event_listener_buckets_preserve_order_dedup_remove_and_idl_handlers() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval(
                "(function () {
                   var box = document.createElement('div');
                   document.body.appendChild(box);
                   for (var i = 0; i < 60; i++) {
                     document.body.addEventListener('other' + i, function () {});
                   }
                   var log = [];
                   var ac = new AbortController();
                   function a() { log.push('a'); }
                   function b() { log.push('b'); }
                   box.addEventListener('click', a);
                   box.addEventListener('click', a); // duplicate ignored
                   box.onclick = function () { log.push('idl'); };
                   box.addEventListener('click', b, { signal: ac.signal });
                   box.dispatchEvent(new Event('click', { bubbles: true }));
                   var first = log.join(',');
                   log = [];
                   ac.abort();
                   box.removeEventListener('click', a);
                   box.onclick = function () { log.push('idl2'); };
                   box.dispatchEvent(new Event('click', { bubbles: true }));
                   var second = log.join(',');
                   return first === 'a,idl,b' && second === 'idl2';
                 })()"
            )?
            .value,
        "true"
    );
    Ok(())
}

/// Spec: WHATWG Streams §4.2.4 & WHATWG Encoding §8.5–§8.6 —
/// `ReadableStream.prototype.pipeThrough` pipes chunks through
/// `TextEncoderStream` and `TextDecoderStream` and closes cleanly.
#[test]
fn readable_stream_pipe_through_text_encoder_and_decoder_streams() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "window.pipeResult = 'pending';
         (async function () {
           var src = new ReadableStream({
             start: function (controller) {
               controller.enqueue('hello ');
               controller.enqueue('aux');
               controller.close();
             }
           });
           var decoded = src
             .pipeThrough(new TextEncoderStream())
             .pipeThrough(new TextDecoderStream());
           var reader = decoded.getReader();
           var out = '';
           while (true) {
             var step = await reader.read();
             if (step.done) { break; }
             out += step.value;
           }
           window.pipeResult = out;
         })();",
    )?;
    assert_eq!(window.eval("window.pipeResult")?.value, "hello aux");
    Ok(())
}

/// Spec: WHATWG Streams §4.2.4 — `pipeTo` handles multi-chunk writes and
/// write/read rejection paths cleanly under moving-GC allocation churn.
#[test]
fn readable_stream_pipe_to_survives_gc_churn_and_error_paths() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host.window().eval(
        "window.gcPipeOk = 'pending';
         window.gcPipeErr = 'pending';
         window.gcPipeReadErr = 'pending';
         function churn(n) { for (var i = 0; i < n; i += 1) { ({ idx: i, s: 'p-' + i }); } }
         (async function () {
           var src = new ReadableStream({
             start: function (c) {
               for (var i = 0; i < 20; i += 1) { c.enqueue('c' + i); }
               c.close();
             }
           });
           var received = [], closed = false;
           await src.pipeTo({
             locked: false,
             getWriter: function () {
               return {
                 write: function (chunk) { churn(4000); received.push(chunk); return Promise.resolve(); },
                 close: function () { churn(4000); closed = true; },
                 releaseLock: function () {}
               };
             }
           });
           window.gcPipeOk = received.length + ':' + closed + ':' + received[19];
         })();
         (async function () {
           var canceled = '';
           var src = new ReadableStream({
             start: function (c) { c.enqueue('boom'); },
             cancel: function (r) { churn(4000); canceled = String(r); }
           });
           try {
             await src.pipeTo({
               locked: false,
               getWriter: function () {
                 return {
                   write: function () { churn(4000); throw new Error('sink-fail'); },
                   releaseLock: function () {}
                 };
               }
             });
             window.gcPipeErr = 'unexpected-ok';
           } catch (e) { window.gcPipeErr = String(e && e.message) + '|' + canceled; }
         })();
         (async function () {
           var aborted = '';
           var src = new ReadableStream({
             pull: function () { churn(4000); return Promise.reject(new Error('src-fail')); }
           });
           try {
             await src.pipeTo({
               locked: false,
               getWriter: function () {
                 return {
                   write: function () { return Promise.resolve(); },
                   abort: function (r) { churn(4000); aborted = String(r); },
                   releaseLock: function () {}
                 };
               }
             });
             window.gcPipeReadErr = 'unexpected-ok';
           } catch (e) { window.gcPipeReadErr = String(e && e.message) + '|' + aborted; }
         })();",
    )?;
    assert_eq!(
        loop_host.window().eval("window.gcPipeOk")?.value,
        "20:true:c19"
    );
    assert_eq!(
        loop_host.window().eval("window.gcPipeErr")?.value,
        "sink-fail|Error: sink-fail"
    );
    assert_eq!(
        loop_host.window().eval("window.gcPipeReadErr")?.value,
        "src-fail|Error: src-fail"
    );
    Ok(())
}

/// Spec: CSSOM View §6.5 (`Element.prototype.{scroll,scrollTo,scrollBy,scrollIntoView}`),
/// WHATWG DOM §4.4 (`Node.prototype.compareDocumentPosition`), WHATWG HTML §3.2.6 / §6.1 /
/// §6.6.2 / §8.8.1 (`HTMLElement` reflected attributes, `document.hasFocus`, `NavigatorID`),
/// and `O(1)` indexed `JsCell` property/binding tables (> 16 entries + mutation/deletion).
#[test]
fn element_scroll_compare_doc_pos_html_attrs_has_focus_navigator_and_indexed_tables() -> TestResult
{
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    assert_eq!(
        window
            .eval(
                "(function () {
                   document.body.innerHTML = '<div id=\"wrap\"><button id=\"a\" title=\"hello\" lang=\"en\" dir=\"ltr\" hidden accesskey=\"k\" nonce=\"n1\">A</button><span id=\"b\">B</span></div>';
                   var wrap = document.getElementById('wrap');
                   var a = document.getElementById('a');
                   var b = document.getElementById('b');
                   var detached = document.createElement('p');
                   var scrollOk = typeof a.scroll === 'function'
                     && typeof a.scrollTo === 'function'
                     && typeof a.scrollBy === 'function'
                     && typeof a.scrollIntoView === 'function';
                   a.scrollTo({ left: 10, top: 20, behavior: 'smooth' });
                   a.scrollBy(5, 5);
                   a.scrollIntoView();
                   var posOk = a.compareDocumentPosition(a) === 0
                     && a.compareDocumentPosition(b) === Node.DOCUMENT_POSITION_FOLLOWING
                     && b.compareDocumentPosition(a) === Node.DOCUMENT_POSITION_PRECEDING
                     && wrap.compareDocumentPosition(a) === (Node.DOCUMENT_POSITION_CONTAINED_BY | Node.DOCUMENT_POSITION_FOLLOWING)
                     && a.compareDocumentPosition(wrap) === (Node.DOCUMENT_POSITION_CONTAINS | Node.DOCUMENT_POSITION_PRECEDING)
                     && (a.compareDocumentPosition(detached) & Node.DOCUMENT_POSITION_DISCONNECTED) !== 0
                     && Node.prototype.DOCUMENT_POSITION_FOLLOWING === 4;
                   var attrsOk = a.title === 'hello' && a.lang === 'en' && a.dir === 'ltr'
                     && a.hidden === true && a.accessKey === 'k' && a.nonce === 'n1'
                     && b.title === '' && b.hidden === false;
                   a.title = 'updated';
                   a.hidden = false;
                   var attrsMutOk = a.getAttribute('title') === 'updated' && !a.hasAttribute('hidden');
                   var focusNavOk = document.hasFocus() === true
                     && typeof navigator.appVersion === 'string' && navigator.appVersion.length > 0
                     && navigator.appCodeName === 'Mozilla' && navigator.appName === 'Netscape'
                     && navigator.cookieEnabled === true && navigator.onLine === true;
                   var big = {};
                   for (var i = 0; i < 32; i++) { big['k' + i] = i; }
                   delete big.k5;
                   delete big.k20;
                   big.k20 = 200;
                   var idxOk = big.k0 === 0 && big.k5 === undefined && big.k20 === 200 && big.k31 === 31;
                   return [scrollOk, posOk, attrsOk, attrsMutOk, focusNavOk, idxOk].join(',');
                 })()"
            )?
            .value,
        "true,true,true,true,true,true"
    );
    Ok(())
}

/// Spec: ECMA-262 §22.1.3 & Aux Engine SPEC §9 — freezing `%String.prototype%`
/// keeps it a String exotic object whose methods and custom properties are
/// traced and updated across moving GC compaction.
#[test]
fn frozen_string_prototype_retains_methods_and_custom_objects_across_gc() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   String.prototype.__auxPayload = { tag: 'live-across-gc', n: 42 };
                   Object.freeze(String.prototype);
                   for (var i = 0; i < 40000; i += 1) {
                     ({ i: i, s: 'churn-' + i });
                   }
                   return [
                     typeof String.prototype,
                     'hello'.toUpperCase(),
                     String.prototype.__auxPayload.tag,
                     String.prototype.__auxPayload.n
                   ].join('|');
                 })()"
            )?
            .value,
        "object|HELLO|live-across-gc|42"
    );
    Ok(())
}

/// Spec: CSSOM §6.7.2 (`'transform' in el.style` / empty string default for
/// supported CSS properties), WHATWG DOM §5.6 (multi-document live `Range`),
/// and WHATWG HTML §4.2.4 / §4.5.1 (`HTMLLinkElement`/`HTMLAnchorElement`
/// reflected properties `hreflang`, `rel`, `media`, `crossOrigin`, `integrity`,
/// `referrerPolicy`, `download`, `ping`, `as`).
#[test]
fn css_style_in_operator_multi_doc_range_and_link_reflected_attrs() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   // CSSOM §6.7.2: supported CSS properties are present on style
                   // declarations and read as '' when unset; unknown names are absent.
                   var div = document.createElement('div');
                   var styleOk = ('transform' in div.style) === true
                     && div.style.transform === ''
                     && ('perspective' in div.style) === true
                     && ('opacity' in div.style) === true
                     && ('backgroundColor' in div.style) === true
                     && ('notARealCssProp' in div.style) === false
                     && div.style.notARealCssProp === undefined
                     && ('msTransform' in div.style) === false;

                   // WHATWG DOM §5.6: Range created on or re-rooted to a secondary
                   // document dispatches to that document and enforces WrongDocument.
                   var doc2 = document.implementation.createHTMLDocument('sub');
                   doc2.body.textContent = 'hello-sub';
                   var r1 = doc2.createRange();
                   r1.selectNode(doc2.body);
                   var frag = r1.cloneContents();
                   var r2 = document.createRange();
                   r2.selectNode(doc2.body);
                   var wrongDoc = false;
                   try { r2.comparePoint(document.body, 0); } catch (e) { wrongDoc = e.name === 'WrongDocumentError'; }
                   var rangeOk = r1.startContainer === doc2.documentElement
                     && r1.toString() === 'hello-sub'
                     && frag.textContent === 'hello-sub'
                     && r2.startContainer === doc2.documentElement
                     && r2.intersectsNode(document.body) === false
                     && wrongDoc;

                   // WHATWG HTML §4.2.4 & §4.5.1: reflected link & anchor attributes.
                   var link = document.createElement('link');
                   link.setAttribute('rel', 'alternate');
                   link.setAttribute('hreflang', 'en-US');
                   link.setAttribute('media', 'screen');
                   link.setAttribute('as', 'style');
                   link.setAttribute('integrity', 'sha256-abc');
                   link.setAttribute('referrerpolicy', 'no-referrer');
                   var corsDefault = link.crossOrigin === null;
                   link.crossOrigin = 'anonymous';
                   var corsSet = link.crossOrigin === 'anonymous' && link.getAttribute('crossorigin') === 'anonymous';
                   link.crossOrigin = null;
                   var corsCleared = link.crossOrigin === null && !link.hasAttribute('crossorigin');
                   var a = document.createElement('a');
                   a.download = 'report.pdf';
                   a.ping = 'https://example.test/ping';
                   var linkOk = link.hreflang === 'en-US'
                     && link.hreflang.split('-')[1] === 'US'
                     && link.rel === 'alternate'
                     && link.media === 'screen'
                     && link.as === 'style'
                     && link.integrity === 'sha256-abc'
                     && link.referrerPolicy === 'no-referrer'
                     && corsDefault && corsSet && corsCleared
                     && a.download === 'report.pdf' && a.getAttribute('download') === 'report.pdf'
                     && a.ping === 'https://example.test/ping';

                   return [styleOk, rangeOk, linkOk].join(',');
                 })()"
            )?
            .value,
        "true,true,true"
    );
    Ok(())
}

/// Spec: W3C Screen Orientation API §4 (`interface ScreenOrientation : EventTarget`).
#[test]
fn screen_orientation_is_a_working_event_target() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   var o = window.screen.orientation;
                   var fired = [];
                   function onChange(e) {
                     fired.push([e.type, e.target === o, e.currentTarget === o].join(':'));
                   }
                   o.addEventListener('change', onChange);
                   o.dispatchEvent(new Event('change'));
                   o.removeEventListener('change', onChange);
                   o.dispatchEvent(new Event('change'));
                   return [o instanceof EventTarget, o instanceof ScreenOrientation, fired.join('|')].join(',');
                 })()"
            )?
            .value,
        "true,true,change:true:true"
    );
    Ok(())
}

/// Spec: ECMA-262 §24.2.3.6 (`Set.prototype.forEach`), §24.2.1.2 (`new Set`),
/// §24.1.1.2 (`new Map`), §24.2.4 (`Set` combining methods) & Aux Engine SPEC §9 —
/// receiver, iterator, and callback handles stay rooted across minor GC churn.
#[test]
fn set_and_map_higher_order_and_iterable_loops_survive_minor_gc() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   function churn(n) {
                     var last = null;
                     for (var i = 0; i < n; i += 1) { last = { i: i, s: 'k-' + i }; }
                     return last;
                   }
                   var s = new Set(['a', 'b', 'c', 'd', 'e']);
                   var seen = [];
                   s.forEach(function (v, v2, selfSet) {
                     churn(8000);
                     seen.push(v + ':' + (v === v2) + ':' + (selfSet === s));
                   });
                   var genSet = {
                     [Symbol.iterator]: function () {
                       var i = 0;
                       return {
                         next: function () {
                           churn(6000);
                           if (i >= 4) return { done: true, value: undefined };
                           return { done: false, value: 's' + (i++) };
                         }
                       };
                     }
                   };
                   var builtSet = new Set(genSet);
                   var genMap = {
                     [Symbol.iterator]: function () {
                       var i = 0;
                       return {
                         next: function () {
                           churn(6000);
                           if (i >= 4) return { done: true, value: undefined };
                           var k = 'm' + i;
                           i += 1;
                           return { done: false, value: [k, i * 10] };
                         }
                       };
                     }
                   };
                   var builtMap = new Map(genMap);
                   var setLike = {
                     size: 10,
                     has: function (k) { churn(6000); return k === 'b' || k === 'd'; },
                     keys: function () { return ['b', 'd'][Symbol.iterator](); }
                   };
                   var inter = Array.from(s.intersection(setLike)).join('|');
                   return [
                     seen.length === 5 && seen[0] === 'a:true:true' && seen[4] === 'e:true:true',
                     builtSet.size === 4 && builtSet.has('s3'),
                     builtMap.size === 4 && builtMap.get('m3') === 40,
                     inter === 'b|d'
                   ].join(',');
                 })()"
            )?
            .value,
        "true,true,true,true"
    );
    Ok(())
}

/// Spec: WHATWG DOM §4.2.3 (adopt) & §4.5 (`Document.prototype.adoptNode`):
/// adopting a node or inserting a secondary-document node/fragment migrates its
/// subtree into the target document while preserving JS wrapper identity and
/// event listeners.
#[test]
fn adopt_node_and_cross_document_insertion_preserve_identity_and_listeners() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   var sub = document.implementation.createHTMLDocument('sub');
                   var r = sub.createRange();
                   r.selectNode(sub.body);
                   var frag = r.createContextualFragment('<div id=\"imported\"><span>hello</span></div>');
                   var div = frag.firstChild;
                   var hits = 0;
                   div.addEventListener('ping', function () { hits += 1; });

                   // Cross-document appendChild implicitly adopts fragment and subtree.
                   document.body.appendChild(frag);
                   div.dispatchEvent(new Event('ping'));
                   var appendOk = document.getElementById('imported') === div
                     && div.ownerDocument === document
                     && div.firstChild.ownerDocument === document
                     && div.textContent === 'hello'
                     && hits === 1;

                   // Direct Document.adoptNode preserves identity and detaches from old parent.
                   var p = sub.createElement('p');
                   p.textContent = 'adopted';
                   sub.body.appendChild(p);
                   var ret = document.adoptNode(p);
                   var adoptOk = ret === p
                     && p.ownerDocument === document
                     && p.parentNode === null
                     && sub.body.childNodes.length === 0;

                   // Adopting a Document throws NotSupportedError.
                   var docErr = '';
                   try { document.adoptNode(sub); } catch (e) { docErr = e.name; }

                   return [appendOk, adoptOk, docErr].join(',');
                 })()"
            )?
            .value,
        "true,true,NotSupportedError"
    );
    Ok(())
}

/// Spec: W3C DOM Parsing & Serialization §2.2 / §4 (`XMLSerializer`).
#[test]
fn xml_serializer_serializes_elements_documents_fragments_and_namespaces() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    assert_eq!(
        loop_host
            .window()
            .eval(
                "(function () {
                   var ser = new XMLSerializer();
                   var div = document.createElement('div');
                   div.setAttribute('data-q', 'a\"b&<c>');
                   div.appendChild(document.createTextNode('1 < 2 & 3 > 0'));
                   div.appendChild(document.createElement('br'));
                   var htmlXml = ser.serializeToString(div);

                   var xmlDoc = new DOMParser().parseFromString(
                     '<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\"/></svg>',
                     'image/svg+xml'
                   );
                   var svgXml = ser.serializeToString(xmlDoc);

                   var frag = document.createDocumentFragment();
                   frag.appendChild(document.createComment('note'));
                   frag.appendChild(document.createTextNode('ok'));
                   var fragXml = ser.serializeToString(frag);

                   var callErr = '';
                   try { XMLSerializer(); } catch (e) { callErr = e.name; }
                   var argErr = '';
                   try { ser.serializeToString({}); } catch (e) { argErr = e.name; }

                   return [
                     ser instanceof XMLSerializer,
                     htmlXml === '<div xmlns=\"http://www.w3.org/1999/xhtml\" data-q=\"a&quot;b&amp;&lt;c&gt;\">1 &lt; 2 &amp; 3 &gt; 0<br/></div>',
                     svgXml === '<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\"/></svg>',
                     fragXml === '<!--note-->ok',
                     callErr,
                     argErr
                   ].join('|');
                 })()"
            )?
            .value,
        "true|true|true|true|TypeError|TypeError"
    );
    Ok(())
}

/// Verifies that an inert external `<link rel="stylesheet">` during `OfflineView`
/// geometry queries suppresses writes to `Document.transition_states`, so
/// active external-CSS animations are not canceled by a stylesheet-less layout.
#[test]
fn offline_view_with_inert_external_stylesheet_preserves_active_animations() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host.window().set_document_html(
        r#"<!doctype html>
        <head><link rel="stylesheet" href="https://example.test/app.css"></head>
        <body><div id="anim" style="width:40px;height:40px"></div></body>"#,
    )?;
    // Seed an active external-CSS animation on `#anim`, as the renderer does
    // after loading `app.css`.
    {
        let doc = loop_host
            .window()
            .document()
            .ok_or_else(|| "missing document".to_owned())?;
        let el = doc
            .get_element_by_id("anim")?
            .ok_or_else(|| "missing #anim".to_owned())?;
        doc.with_transitions_mut(el, |state| {
            state.active_animations.insert(
                "spin".to_owned(),
                ae_dom::ActiveCssAnimation {
                    start_ms: 0.0,
                    paused_at_ms: None,
                    duration_ms: 1000.0,
                    delay_ms: 0.0,
                    iterations: f64::INFINITY,
                    started: true,
                    last_iteration: 0,
                    finished: false,
                },
            );
        })?;
    }

    // Trigger `OfflineView` style+layout via `getBoundingClientRect()`.
    let width = loop_host
        .window()
        .eval("document.getElementById('anim').getBoundingClientRect().width")?
        .value;
    assert_eq!(width, "40");

    // The seeded external-CSS animation must survive untouched with zero
    // spurious `animationcancel` events.
    let (still_tracked, pending) = {
        let doc = loop_host
            .window()
            .document()
            .ok_or_else(|| "missing document".to_owned())?;
        (
            doc.has_any_tracked_animations(),
            doc.has_pending_transition_or_animation_events(),
        )
    };
    assert!(
        still_tracked,
        "OfflineView must not clear external-CSS active animations"
    );
    assert!(
        !pending,
        "OfflineView must not queue spurious cancel/transition events"
    );
    Ok(())
}

/// Spec: WHATWG DOM §2.9 — verifies that the zero-listener ancestor skip in
/// `dom_dispatch_path_inner` preserves capture, `AT_TARGET` dynamic bubble
/// listener registration, HTML `on*` content attribute handlers, and
/// `stopPropagation`.
#[test]
fn dom_dispatch_fast_path_preserves_capture_at_target_dynamic_bubble_and_content_attr() -> TestResult
{
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host.window().set_document_html(
        r#"<!doctype html>
        <body>
          <div id="outer" onclick="window.__log.push('attr-outer')">
            <div id="mid1"><div id="mid2"><div id="mid3">
              <button id="btn">go</button>
            </div></div></div>
          </div>
        </body>"#,
    )?;
    let out = loop_host
        .window()
        .eval(
            "(function () {
               window.__log = [];
               var outer = document.getElementById('outer');
               var btn = document.getElementById('btn');
               document.addEventListener('click', function () {
                 window.__log.push('doc-cap');
               }, true);
               btn.addEventListener('click', function () {
                 window.__log.push('btn-cap');
                 btn.addEventListener('click', function () {
                   window.__log.push('btn-dyn-bub');
                 });
               }, true);
               outer.addEventListener('click', function () {
                 window.__log.push('outer-bub');
               });
               btn.dispatchEvent(new Event('click', { bubbles: true }));
               var firstRun = window.__log.join(',');

               // Verify stopPropagation halts remaining phases.
               var log2 = [];
               var stopBtn = document.createElement('button');
               outer.appendChild(stopBtn);
               stopBtn.addEventListener('click', function (e) {
                 log2.push('stop-cap');
                 e.stopPropagation();
               }, true);
               stopBtn.addEventListener('click', function () {
                 log2.push('stop-bub-should-not-run');
               });
               stopBtn.dispatchEvent(new Event('click', { bubbles: true }));

               return firstRun + '|' + log2.join(',');
             })()",
        )?
        .value;
    assert_eq!(
        out,
        "doc-cap,btn-cap,btn-dyn-bub,attr-outer,outer-bub|stop-cap"
    );
    Ok(())
}

/// Spec: WHATWG DOM §4.2.2 (`connected`), §4.4 (`Node.prototype.isConnected`,
/// `Node.prototype.baseURI`), and WHATWG HTML §4.13.4–§4.13.7 (nested custom
/// element lifecycle reactions inside `ShadowRoot` trees and `[CEReactions]` on
/// `ShadowRoot.innerHTML`, `before`, `after`, `replaceWith`).
#[test]
fn shadow_dom_is_connected_and_nested_custom_element_reactions() -> TestResult {
    let mut loop_host = EventLoop::for_document()?;
    loop_host.window().install_dom()?;
    loop_host
        .window()
        .set_url_base("https://archive.example/home")?;
    loop_host.window().set_document_html(
        "<!doctype html><html><head></head><body><app-shell></app-shell></body></html>",
    )?;
    let out = loop_host
        .window()
        .eval(
            r"(function () {
              var log = [];
              class InnerWidget extends HTMLElement {
                connectedCallback() {
                  log.push('inner:conn:' + this.isConnected + ':' + document.contains(this));
                  if (!this.shadowRoot) {
                    var sr = this.attachShadow({ mode: 'open' });
                    sr.innerHTML = '<leaf-badge></leaf-badge>';
                  }
                }
                disconnectedCallback() {
                  log.push('inner:disc:' + this.isConnected);
                }
              }
              class LeafBadge extends HTMLElement {
                connectedCallback() {
                  log.push('leaf:conn:' + this.isConnected + ':' + this.baseURI);
                }
                disconnectedCallback() {
                  log.push('leaf:disc:' + this.isConnected);
                }
              }
              class AppShell extends HTMLElement {
                connectedCallback() {
                  log.push('shell:conn:' + this.isConnected);
                  var sr = this.attachShadow({ mode: 'open' });
                  sr.innerHTML = '<inner-widget></inner-widget>';
                }
                disconnectedCallback() {
                  log.push('shell:disc:' + this.isConnected);
                }
              }
              customElements.define('leaf-badge', LeafBadge);
              customElements.define('inner-widget', InnerWidget);
              customElements.define('app-shell', AppShell);

              var shell = document.querySelector('app-shell');
              var inner = shell.shadowRoot.querySelector('inner-widget');
              var leaf = inner.shadowRoot.querySelector('leaf-badge');
              var connectedBefore = [shell.isConnected, inner.isConnected, leaf.isConnected, document.contains(inner)].join(',');

              // Test [CEReactions] on ChildNode.after / replaceWith.
              var sibling = document.createElement('leaf-badge');
              inner.after(sibling);
              var replacement = document.createElement('leaf-badge');
              sibling.replaceWith(replacement);

              // Disconnecting the shadow host disconnects nested shadow descendants.
              shell.remove();
              var connectedAfter = [shell.isConnected, inner.isConnected, leaf.isConnected].join(',');
              return connectedBefore + '|' + connectedAfter + '|' + log.join(';');
            })()",
        )?
        .value;
    assert_eq!(
        out,
        "true,true,true,false|false,false,false|shell:conn:true;inner:conn:true:false;leaf:conn:true:https://archive.example/home;leaf:conn:true:https://archive.example/home;leaf:disc:false;leaf:conn:true:https://archive.example/home;shell:disc:false;inner:disc:false;leaf:disc:false;leaf:disc:false"
    );
    Ok(())
}
