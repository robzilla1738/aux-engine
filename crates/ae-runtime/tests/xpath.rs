//! End-to-end `XPath` bridge tests over the runtime DOM host.
//!
//! Spec: W3C DOM Level 3 `XPath` (`XPathEvaluator`, `XPathExpression`,
//! `XPathResult`) and W3C `XPath` 1.0.

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

fn eval(window: &mut WindowProxy, source: &str) -> TestResult<String> {
    Ok(window.eval(source)?.value)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = eval(window, source)?;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn xpath_idl_surface_has_webidl_shapes() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "typeof XPathResult === 'function' && XPathResult.length === 0",
            "true",
        ),
        (
            "XPathResult.ANY_TYPE === 0 && XPathResult.NUMBER_TYPE === 1 && XPathResult.STRING_TYPE === 2 \
             && XPathResult.BOOLEAN_TYPE === 3 && XPathResult.UNORDERED_NODE_ITERATOR_TYPE === 4 \
             && XPathResult.ORDERED_NODE_ITERATOR_TYPE === 5 && XPathResult.UNORDERED_NODE_SNAPSHOT_TYPE === 6 \
             && XPathResult.ORDERED_NODE_SNAPSHOT_TYPE === 7 && XPathResult.ANY_UNORDERED_NODE_TYPE === 8 \
             && XPathResult.FIRST_ORDERED_NODE_TYPE === 9",
            "true",
        ),
        (
            "var d = Object.getOwnPropertyDescriptor(XPathResult, 'ANY_TYPE'); \
             d.enumerable === true && d.writable === false && d.configurable === false",
            "true",
        ),
        (
            "var d = Object.getOwnPropertyDescriptor(XPathResult.prototype, 'FIRST_ORDERED_NODE_TYPE'); \
             d.enumerable === true && d.writable === false && d.configurable === false",
            "true",
        ),
        (
            "Object.getOwnPropertyDescriptor(XPathResult.prototype, 'resultType').enumerable === true \
             && typeof XPathResult.prototype.iterateNext === 'function' \
             && XPathResult.prototype.iterateNext.length === 0 \
             && XPathResult.prototype.snapshotItem.length === 1",
            "true",
        ),
        (
            "typeof XPathExpression === 'function' && XPathExpression.length === 0 \
             && typeof XPathExpression.prototype.evaluate === 'function' \
             && XPathExpression.prototype.evaluate.length === 1",
            "true",
        ),
        (
            "typeof XPathEvaluator === 'function' && XPathEvaluator.length === 0 \
             && typeof XPathEvaluator.prototype.evaluate === 'function' \
             && XPathEvaluator.prototype.evaluate.length === 2 \
             && XPathEvaluator.prototype.createExpression.length === 1 \
             && XPathEvaluator.prototype.createNSResolver.length === 1",
            "true",
        ),
        (
            "Object.prototype.hasOwnProperty.call(Document.prototype, 'evaluate') \
             && Document.prototype.evaluate.length === 2 \
             && Document.prototype.createExpression.length === 1 \
             && Object.prototype.hasOwnProperty.call(Document.prototype, 'createNSResolver') \
             && !Object.prototype.hasOwnProperty.call(Node.prototype, 'evaluate')",
            "true",
        ),
        (
            "Object.getPrototypeOf(new XPathEvaluator()) === XPathEvaluator.prototype",
            "true",
        ),
        (
            "(function () { try { XPathEvaluator(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { try { new XPathExpression(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { try { document.evaluate(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { try { document.createExpression(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "Object.prototype.toString.call(document.evaluate('string(1)', document)) === '[object XPathResult]'",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xpath_document_queries_and_result_shapes() -> TestResult {
    let mut window = window()?;
    window.eval(
        "document.body.innerHTML = '<div id=\"host\"><span class=\"a\">one</span>' \
         + '<p id=\"p1\">two<b>bold</b></p><span>three</span></div>';",
    )?;
    for (source, expected) in [
        (
            "var r = document.evaluate('//span', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null); \
             r.resultType === XPathResult.ORDERED_NODE_SNAPSHOT_TYPE \
             && r.snapshotLength === 2 \
             && r.snapshotItem(0).textContent === 'one' \
             && r.snapshotItem(1).textContent === 'three' \
             && r.snapshotItem(2) === null",
            "true",
        ),
        (
            "var r = document.evaluate('//div/span/@class', document, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0) instanceof Attr \
             && r.snapshotItem(0).value === 'a' \
             && r.snapshotItem(0) === document.querySelector('.a').getAttributeNode('class')",
            "true",
        ),
        (
            "var r = document.evaluate('(//span | //p)[last()]', document, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0).textContent === 'three'",
            "true",
        ),
        (
            "var host = document.getElementById('host'); \
             var r = document.evaluate('(./p | ./span)[last()]', host, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0).textContent === 'three'",
            "true",
        ),
        (
            "document.evaluate('string(//p)', document).stringValue === 'twobold'",
            "true",
        ),
        (
            "document.evaluate('//missing', document, null, XPathResult.STRING_TYPE, null).stringValue === ''",
            "true",
        ),
        (
            "document.evaluate('count(//span)', document).numberValue === 2 \
             && document.evaluate('number(\"3.5\")', document).numberValue === 3.5 \
             && document.evaluate('boolean(//p)', document).booleanValue === true",
            "true",
        ),
        (
            "var r = document.evaluate('//p', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null); \
             r.resultType === 9 && r.singleNodeValue === document.getElementById('p1')",
            "true",
        ),
        (
            "var r = document.evaluate('//missing', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null); \
             r.singleNodeValue === null",
            "true",
        ),
        (
            "var r = document.evaluate('//span', document); \
             r.resultType === XPathResult.UNORDERED_NODE_ITERATOR_TYPE \
             && r.iterateNext().textContent === 'one' \
             && r.iterateNext().textContent === 'three' \
             && r.iterateNext() === null",
            "true",
        ),
        (
            "var r = document.evaluate('//p', document, null, 7, null); \
             var first = r; \
             var again = document.evaluate('//span', document, null, XPathResult.ANY_TYPE, r); \
             again === first && again.iterateNext().textContent === 'one'",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xpath_evaluator_expression_and_result_errors() -> TestResult {
    let mut window = window()?;
    window.eval(
        "document.body.innerHTML = '<div id=\"host\"><span>one</span><span>two</span></div>';",
    )?;
    for (source, expected) in [
        (
            "var d = document; var e = new XPathEvaluator(); \
             var attr = document.createAttribute('x'); \
             e.createNSResolver(d) === d && e.createNSResolver(document.body) === document.body \
             && e.createNSResolver(document.doctype === null ? document : document.doctype) === (document.doctype === null ? document : document.doctype) \
             && e.createNSResolver(attr) === attr",
            "true",
        ),
        (
            "var exp = document.createExpression('//span'); \
             exp instanceof XPathExpression \
             && exp.evaluate(document, 7, null).snapshotLength === 2",
            "true",
        ),
        (
            "var r = document.evaluate('//span', document); \
             var threw = false; \
             try { r.stringValue; } catch (e) { threw = e instanceof TypeError; } \
             var threwSnapshot = false; \
             try { r.snapshotLength; } catch (e) { threwSnapshot = e instanceof TypeError; } \
             threw && threwSnapshot",
            "true",
        ),
        (
            "var r = document.evaluate('boolean(/)', document, null, XPathResult.BOOLEAN_TYPE, null); \
             var threw = false; \
             try { r.iterateNext(); } catch (e) { threw = e instanceof TypeError; } \
             threw && r.invalidIteratorState === false",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xpath_iterator_invalidation_and_snapshot_stability() -> TestResult {
    let mut window = window()?;
    window.eval("document.body.innerHTML = '<ul id=\"list\"><li>one</li><li>two</li></ul>';")?;
    for (source, expected) in [
        (
            "var it = document.evaluate('//li', document, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE, null); \
             var first = it.iterateNext().textContent; \
             var state = it.invalidIteratorState; \
             document.getElementById('list').appendChild(document.createElement('li')); \
             var threw = false; \
             try { it.iterateNext(); } catch (e) { threw = e.name === 'InvalidStateError'; } \
             first === 'one' && state === false && threw && it.invalidIteratorState === true",
            "true",
        ),
        (
            "document.body.innerHTML = '<ul id=\"list\"><li>one</li><li>two</li></ul>'; \
             var snap = document.evaluate('//li', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null); \
             var length = snap.snapshotLength; \
             document.getElementById('list').appendChild(document.createElement('li')); \
             snap.snapshotLength === length && snap.snapshotItem(length - 1).textContent === 'two' \
             && snap.snapshotItem(length) === null",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xpath_functions_namespaces_and_errors() -> TestResult {
    let mut window = window()?;
    window.eval("document.body.innerHTML = '<div id=\"host\"><span>one</span></div>';")?;
    for (source, expected) in [
        (
            "document.evaluate('normalize-space(\"  a \\t b  \")', document).stringValue === 'a b' \
             && document.evaluate('concat(\"a\", \"b\", \"c\")', document).stringValue === 'abc' \
             && document.evaluate('substring(\"12345\", 1.5, 2.6)', document).stringValue === '234' \
             && document.evaluate('substring-before(\"a:b\", \":\")', document).stringValue === 'a' \
             && document.evaluate('substring-after(\"a:b\", \":\")', document).stringValue === 'b' \
             && document.evaluate('translate(\"bar\", \"abc\", \"ABC\")', document).stringValue === 'BAr' \
             && document.evaluate('starts-with(\"foobar\", \"foo\")', document).booleanValue === true \
             && document.evaluate('contains(\"foobar\", \"oba\")', document).booleanValue === true",
            "true",
        ),
        (
            "var nan = document.evaluate('number(\"abc\")', document).numberValue; \
             nan !== nan \
             && document.evaluate('floor(2.7)', document).numberValue === 2 \
             && document.evaluate('ceiling(2.1)', document).numberValue === 3 \
             && document.evaluate('round(2.5)', document).numberValue === 3",
            "true",
        ),
        (
            "document.evaluate('id(\"host\")', document, null, 7, null).snapshotItem(0) === document.getElementById('host') \
             && document.evaluate('id(\"missing\")', document, null, 7, null).snapshotLength === 0",
            "true",
        ),
        (
            "var r = document.evaluate('//DiV', document, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0) === document.getElementById('host')",
            "true",
        ),
        (
            "var calls = 0; var arg = null; var selfOk = false; \
             var resolver = { lookupNamespaceURI: function (prefix) { calls++; arg = prefix; selfOk = this === resolver; \
               return prefix === 'x' ? 'http://www.w3.org/1999/xhtml' : null; } }; \
             var r = document.evaluate('//x:span', document, resolver, 7, null); \
             calls === 1 && arg === 'x' && selfOk && r.snapshotLength === 1 \
             && r.snapshotItem(0) === document.querySelector('span')",
            "true",
        ),
        (
            "var calls = 0; \
             var r = document.evaluate('/foo:bar', document.documentElement, function () { calls++; return ''; }, 7, null); \
             calls === 1 && r.snapshotLength === 0",
            "true",
        ),
        (
            "var xml = new DOMParser().parseFromString('<root xmlns:alpha=\"http://example.com/alpha\" xmlns:gamma=\"http://example.com/gamma\" xml:lang=\"en-US\"><alpha:beta gamma:delta=\"epsilon\"/></root>', 'text/xml'); \
             var beta = xml.documentElement.firstChild; \
             xml.evaluate('name(./*[1])', xml.documentElement, null, 2, null).stringValue === 'alpha:beta' \
             && xml.evaluate('local-name(./*[1])', xml.documentElement, null, 2, null).stringValue === 'beta' \
             && xml.evaluate('namespace-uri(./*[1])', xml.documentElement, null, 2, null).stringValue === 'http://example.com/alpha' \
             && xml.evaluate('name(./*[1]/@*)', xml.documentElement, null, 2, null).stringValue === 'gamma:delta' \
             && xml.evaluate('lang(\"en\")', beta, null, 3, null).booleanValue === true \
             && xml.evaluate('lang(\"ja\")', beta, null, 3, null).booleanValue === false",
            "true",
        ),
        (
            "(function () { try { document.evaluate('//missing:div', document); return false; } \
               catch (e) { return e.name === 'NamespaceError'; } })()",
            "true",
        ),
        (
            "(function () { try { document.evaluate('//*[', document); return false; } \
               catch (e) { return e.name === 'SyntaxError'; } })()",
            "true",
        ),
        (
            "(function () { try { document.evaluate('string(/)', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null); return false; } \
               catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xpath_attributes_detached_nodes_and_shadow_trees() -> TestResult {
    let mut window = window()?;
    window.eval("document.body.innerHTML = '<div id=\"host\" data-x=\"value\"></div>';")?;
    for (source, expected) in [
        (
            "var host = document.getElementById('host'); \
             var r = document.evaluate('@data-x/parent::*', host, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0) === host",
            "true",
        ),
        (
            "var attr = document.createAttribute('data-test'); attr.value = 'hello'; \
             var r = document.evaluate('.', attr, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0) === attr \
             && document.evaluate('self::node()', attr, null, 2, null).stringValue === 'hello' \
             && document.evaluate('/', attr, null, 7, null).snapshotLength === 0",
            "true",
        ),
        (
            "var host = document.createElement('div'); document.body.appendChild(host); \
             var shadow = host.attachShadow({mode: 'open'}); \
             var span = document.createElement('span'); shadow.appendChild(span); \
             var r = new XPathEvaluator().evaluate('//span', span, null, 7, null); \
             r.snapshotLength === 1 && r.snapshotItem(0) === span \
             && document.evaluate('/', span, null, 7, null).snapshotItem(0) === shadow \
             && document.evaluate('//span', document, null, 7, null).snapshotItem(0) !== span",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    assert_eval(
        &mut window,
        "var root = document.createElement('section'); \
         var child = root.appendChild(document.createElement('div')); \
         child.setAttribute('foo', 'bar'); \
         var r = document.evaluate('@foo/parent::*', child, null, 7, null); \
         r.snapshotLength === 1 && r.snapshotItem(0) === child \
         && document.evaluate('/', child, null, 7, null).snapshotItem(0) === root",
        "true",
    )?;
    assert_eval(
        &mut window,
        "(function () { \
           try { new XPathEvaluator().evaluate('//span', {}, null, 7, null); return false; } \
           catch (e) { return e instanceof TypeError; } \
         })()",
        "true",
    )?;
    Ok(())
}
