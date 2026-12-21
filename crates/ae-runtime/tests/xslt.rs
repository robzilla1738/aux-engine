//! End-to-end `XSLTProcessor` bridge tests over the runtime DOM host.
//!
//! Spec: WHATWG DOM §9.1 (`XSLTProcessor`), Web IDL §3.7.1–§3.7.4, and
//! XSLT 1.0.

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

const XML_SOURCE: &str = r#"<items><item id="a">One</item><item id="b">Two</item></items>"#;

const XSLT_STYLESHEET: &str = r#"<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:param name="who">default</xsl:param>
  <xsl:template match="/">
    <result who="{$who}">
      <xsl:apply-templates select="/items/item"/>
    </result>
  </xsl:template>
  <xsl:template match="item">
    <entry id="{@id}"><xsl:value-of select="."/></entry>
  </xsl:template>
</xsl:stylesheet>"#;

#[test]
fn xslt_processor_idl_surface_and_brand_checks() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "typeof XSLTProcessor === 'function' && XSLTProcessor.length === 0 \
             && XSLTProcessor.name === 'XSLTProcessor' \
             && Object.getPrototypeOf(XSLTProcessor.prototype) === Object.prototype",
            "true",
        ),
        (
            "Object.prototype.hasOwnProperty.call(XSLTProcessor.prototype, 'importStylesheet') \
             && XSLTProcessor.prototype.importStylesheet.length === 1 \
             && XSLTProcessor.prototype.importStylesheet.name === 'importStylesheet'",
            "true",
        ),
        (
            "XSLTProcessor.prototype.transformToFragment.length === 2 \
             && XSLTProcessor.prototype.transformToDocument.length === 1 \
             && XSLTProcessor.prototype.setParameter.length === 3 \
             && XSLTProcessor.prototype.getParameter.length === 2 \
             && XSLTProcessor.prototype.removeParameter.length === 2 \
             && XSLTProcessor.prototype.clearParameters.length === 0 \
             && XSLTProcessor.prototype.reset.length === 0",
            "true",
        ),
        (
            "var names = ['importStylesheet', 'transformToFragment', 'transformToDocument', \
                          'setParameter', 'getParameter', 'removeParameter', \
                          'clearParameters', 'reset']; \
             names.every(function (name) { \
               var d = Object.getOwnPropertyDescriptor(XSLTProcessor.prototype, name); \
               return d !== undefined && d.enumerable === true && d.writable === true \
                 && d.configurable === true && typeof d.value === 'function'; \
             })",
            "true",
        ),
        (
            "Object.getOwnPropertyDescriptor(XSLTProcessor.prototype, Symbol.unscopables) === undefined",
            "true",
        ),
        (
            "var ctor = Object.getOwnPropertyDescriptor(XSLTProcessor.prototype, 'constructor'); \
             ctor.writable === true && ctor.enumerable === false && ctor.configurable === true \
             && ctor.value === XSLTProcessor",
            "true",
        ),
        (
            "Object.getOwnPropertyDescriptor(XSLTProcessor, 'prototype').enumerable === false \
             && Object.prototype.hasOwnProperty.call(XSLTProcessor, 'prototype')",
            "true",
        ),
        (
            "var p = new XSLTProcessor(); \
             Object.getPrototypeOf(p) === XSLTProcessor.prototype \
             && Object.prototype.toString.call(p) === '[object XSLTProcessor]'",
            "true",
        ),
        (
            "(function () { try { XSLTProcessor(); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { try { new XSLTProcessor().importStylesheet.call({}, null); \
             return false; } catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToDocument.call({}, document); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xslt_required_arguments_and_argument_types() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.importStylesheet(); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToDocument(); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToFragment(); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToFragment(document, ); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.setParameter(null, 'x'); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.getParameter(null); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.removeParameter(); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.importStylesheet(null); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.importStylesheet('not a node'); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.importStylesheet(document.createTextNode('x')); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.importStylesheet(document.createDocumentFragment()); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToDocument(null); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToFragment(document, document.createElement('div')); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
        (
            "(function () { var p = new XSLTProcessor(); \
             try { p.transformToFragment(document, null); return false; } \
             catch (e) { return e instanceof TypeError; } })()",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xslt_parameters_are_namespace_keyed_and_survive_get_set_remove_clear() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var p = new XSLTProcessor();
         var object = { tag: 'value-object' };
         p.setParameter(null, 'who', 'Ada');
         p.setParameter('', 'count', 42);
         p.setParameter('urn:one', 'who', 'One');
         p.setParameter('urn:two', 'who', 'Two');
         p.setParameter('urn:one', 'obj', object);",
    )?;
    for (source, expected) in [
        ("p.getParameter(null, 'who')", "Ada"),
        ("p.getParameter('', 'who')", "Ada"),
        ("p.getParameter(undefined, 'who')", "null"),
        ("p.getParameter('', 'count')", "42"),
        ("p.getParameter('urn:one', 'who')", "One"),
        ("p.getParameter('urn:two', 'who')", "Two"),
        ("p.getParameter('urn:missing', 'who')", "null"),
        ("p.getParameter('', 'missing')", "null"),
        ("p.getParameter('urn:one', 'obj') === object", "true"),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    window.eval(
        "p.setParameter(null, 'who', 'Grace');
         var replaced = p.getParameter('', 'who');
         p.removeParameter(null, 'who');
         var removed = p.getParameter(null, 'who');
         var stillOne = p.getParameter('urn:one', 'who');
         p.clearParameters();
         var clearedOne = p.getParameter('urn:one', 'who');
         var clearedCount = p.getParameter('', 'count');",
    )?;
    for (source, expected) in [
        ("replaced", "Grace"),
        ("removed", "null"),
        ("stillOne", "One"),
        ("clearedOne", "null"),
        ("clearedCount", "null"),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xslt_transform_to_document_builds_real_dom_nodes() -> TestResult {
    let mut window = window()?;
    window.eval(&format!(
        r"
        var parser = new DOMParser();
        var sourceDoc = parser.parseFromString('{XML_SOURCE}', 'application/xml');
        var styleDoc = parser.parseFromString(`{XSLT_STYLESHEET}`, 'application/xml');
        var processor = new XSLTProcessor();
        processor.setParameter(null, 'who', 'Ada');
        processor.importStylesheet(styleDoc);
        var resultDoc = processor.transformToDocument(sourceDoc);
        "
    ))?;
    for (source, expected) in [
        ("resultDoc !== sourceDoc", "true"),
        ("resultDoc instanceof Document", "true"),
        ("resultDoc.contentType", "text/xml"),
        ("resultDoc.documentElement.nodeType", "1"),
        ("resultDoc.documentElement.localName", "result"),
        ("resultDoc.documentElement.getAttribute('who')", "Ada"),
        ("resultDoc.documentElement.children.length", "2"),
        ("resultDoc.querySelectorAll('entry').length", "2"),
        ("resultDoc.querySelector('entry').getAttribute('id')", "a"),
        ("resultDoc.querySelector('entry').textContent", "One"),
        ("resultDoc.querySelectorAll('entry')[1].textContent", "Two"),
        (
            "resultDoc.querySelector('entry').ownerDocument === resultDoc",
            "true",
        ),
        (
            "Object.getPrototypeOf(resultDoc) === XMLDocument.prototype \
             && XMLDocument.prototype instanceof Document",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }

    // A second transform returns an independent document, and an Element source
    // is accepted as well as a Document source.
    assert_eval(
        &mut window,
        "var secondDoc = processor.transformToDocument(sourceDoc.documentElement); \
         secondDoc !== resultDoc \
         && secondDoc.documentElement.getAttribute('who') === 'Ada' \
         && secondDoc.querySelectorAll('entry').length === 2 \
         && resultDoc.querySelectorAll('entry').length === 2",
        "true",
    )?;
    Ok(())
}

#[test]
fn xslt_transform_to_fragment_owns_nodes_in_output_document() -> TestResult {
    let mut window = window()?;
    window.eval(&format!(
        r"
        var parser = new DOMParser();
        var sourceDoc = parser.parseFromString('{XML_SOURCE}', 'application/xml');
        var styleDoc = parser.parseFromString(`{XSLT_STYLESHEET}`, 'application/xml');
        var processor = new XSLTProcessor();
        processor.setParameter('', 'who', 'Fragment');
        processor.importStylesheet(styleDoc.documentElement);
        var fragment = processor.transformToFragment(sourceDoc, document);
        "
    ))?;
    for (source, expected) in [
        ("fragment.nodeType", "11"),
        ("fragment.ownerDocument === document", "true"),
        ("fragment.childNodes.length", "1"),
        ("fragment.firstChild.localName", "result"),
        ("fragment.firstChild.getAttribute('who')", "Fragment"),
        ("fragment.querySelectorAll('entry').length", "2"),
        ("fragment.querySelectorAll('entry')[0].textContent", "One"),
        ("fragment.querySelectorAll('entry')[1].textContent", "Two"),
        ("fragment.querySelector('entry') instanceof Element", "true"),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    // The fragment's nodes can be inserted into the live document.
    window.eval(
        "var host = document.createElement('div');
         host.id = 'xslt-host';
         document.body.appendChild(host);
         host.appendChild(fragment);
         var rendered = host.firstChild;",
    )?;
    assert_eval(
        &mut window,
        "rendered.localName === 'result' \
         && rendered.ownerDocument === document \
         && document.getElementById('xslt-host').textContent === 'OneTwo' \
         && fragment.childNodes.length === 0",
        "true",
    )?;

    // Output document from a second document owns the fragment.
    window.eval(
        "var outputDoc = document.implementation.createHTMLDocument('output');
         var otherFragment = processor.transformToFragment(sourceDoc, outputDoc);",
    )?;
    assert_eval(
        &mut window,
        "otherFragment.nodeType === 11 \
         && otherFragment.ownerDocument === outputDoc \
         && otherFragment.firstChild.ownerDocument === outputDoc \
         && otherFragment.querySelector('entry').textContent === 'One'",
        "true",
    )?;
    Ok(())
}

#[test]
fn xslt_element_source_and_namespaced_output() -> TestResult {
    let mut window = window()?;
    let stylesheet = r#"<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:template match="*">
    <xsl:value-of select="name(.)"/>
  </xsl:template>
</xsl:stylesheet>"#;
    window.eval(&format!(
        r#"
        var parser = new DOMParser();
        var xmlDoc = parser.parseFromString('<items><item/></items>', 'application/xml');
        var xslDoc = parser.parseFromString(`{stylesheet}`, 'application/xml');
        var p = new XSLTProcessor();
        p.importStylesheet(xslDoc);
        var frag = p.transformToFragment(xmlDoc.documentElement, document);
        var nsStyle = parser.parseFromString(
          '<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">' +
          '<xsl:template match="/"><out xmlns="urn:example" data-x="1">' +
          '<xsl:value-of select="/doc/name"/></out></xsl:template></xsl:stylesheet>',
          'application/xml');
        p.importStylesheet(nsStyle);
        var nsSource = parser.parseFromString('<doc><name>Namespaced</name></doc>', 'application/xml');
        var nsFrag = p.transformToFragment(nsSource, document);
        var nsDoc = p.transformToDocument(nsSource);
        "#
    ))?;
    for (source, expected) in [
        ("frag.childNodes.length", "1"),
        ("frag.firstChild.nodeValue", "items"),
        ("nsFrag.firstChild.localName", "out"),
        ("nsFrag.firstChild.namespaceURI", "urn:example"),
        ("nsFrag.firstChild.getAttribute('data-x')", "1"),
        ("nsFrag.firstChild.textContent", "Namespaced"),
        ("nsDoc.documentElement.localName", "out"),
        ("nsDoc.documentElement.namespaceURI", "urn:example"),
        ("nsDoc.documentElement.textContent", "Namespaced"),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn xslt_failure_handling_returns_null_and_reset_clears_state() -> TestResult {
    let mut window = window()?;
    window.eval(&format!(
        r"
        var parser = new DOMParser();
        var sourceDoc = parser.parseFromString('{XML_SOURCE}', 'application/xml');
        var styleDoc = parser.parseFromString(`{XSLT_STYLESHEET}`, 'application/xml');
        var p = new XSLTProcessor();
        var noStyleDoc = p.transformToDocument(sourceDoc);
        var noStyleFrag = p.transformToFragment(sourceDoc, document);
        var badStyleDoc = parser.parseFromString('<not-a-stylesheet/>', 'application/xml');
        p.importStylesheet(badStyleDoc);
        var badStyleTransform = p.transformToDocument(sourceDoc);
        var badStyleFragment = p.transformToFragment(sourceDoc, document);
        p.importStylesheet(styleDoc);
        var validDoc = p.transformToDocument(sourceDoc);
        var textSourceResult = p.transformToDocument(document.createTextNode('plain text'));
        p.setParameter(null, 'who', 'Kept');
        var keptParam = p.getParameter(null, 'who');
        p.reset();
        var resetParam = p.getParameter(null, 'who');
        var afterReset = p.transformToDocument(sourceDoc);
        "
    ))?;
    for (source, expected) in [
        ("noStyleDoc", "null"),
        ("noStyleFrag", "null"),
        ("badStyleTransform", "null"),
        ("badStyleFragment", "null"),
        ("validDoc.documentElement.localName", "result"),
        ("textSourceResult", "null"),
        ("keptParam", "Kept"),
        ("resetParam", "null"),
        ("afterReset", "null"),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}
