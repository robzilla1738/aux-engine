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
