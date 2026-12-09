//! End-to-end DOM bridge: script mutation reaches the runtime `ae-dom` tree.
//!
//! Spec: WHATWG HTML §7.3 and WHATWG DOM §4.

use ae_runtime::WindowProxy;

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
                "Object.getPrototypeOf(span) === Object.getPrototypeOf(document.createElement('b'))"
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
