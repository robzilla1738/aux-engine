//! Additional `Document` members regression tests.
//!
//! Spec: WHATWG HTML §4.5 (`Document`), §3.1.3 / §13.2.7 (readiness and
//! visibility), §7.1.2 (editing commands), and WHATWG DOM §4.5.

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn document_idl_surface_and_static_operations() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var attrs = ['lastModified','dir','body','images','embeds','plugins','links', \
           'scripts','currentScript','designMode','hidden','visibilityState', \
           'onreadystatechange','onvisibilitychange','fgColor','linkColor','vlinkColor', \
           'alinkColor','bgColor','anchors','applets','all']; \
         var ops = ['open','close','write','writeln','execCommand','queryCommandEnabled', \
           'queryCommandIndeterm','queryCommandState','queryCommandSupported', \
           'queryCommandValue','clear','captureEvents','releaseEvents']; \
         var surface = attrs.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Document.prototype, name); \
           return !!d && d.enumerable === true; \
         }) && ops.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Document.prototype, name); \
           return !!d && d.enumerable === true && typeof d.value === 'function'; \
         }); \
         var parseUnsafe = Object.getOwnPropertyDescriptor(Document, 'parseHTMLUnsafe'); \
         var parse = Object.getOwnPropertyDescriptor(Document, 'parseHTML'); \
         surface = surface && parseUnsafe && parseUnsafe.enumerable === true \
           && typeof parseUnsafe.value === 'function' \
           && parse && parse.enumerable === true && typeof parse.value === 'function'; \
         var wrong = 0; \
         try { Object.getOwnPropertyDescriptor(Document.prototype, 'currentScript').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Document.prototype.open.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Document.prototype.captureEvents.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { Document.prototype.releaseEvents.call(null); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         var lenient = Object.getOwnPropertyDescriptor(Document.prototype, 'onreadystatechange').get.call({}); \
         var parsed = Document.parseHTMLUnsafe('<p id=\"unsafe\">ok</p>'); \
         var parsedHtml = Document.parseHTML('<p id=\"safe\">ok</p>'); \
         surface && wrong === 5 && lenient === null \
           && parsed instanceof Document \
           && parsed.getElementById('unsafe').textContent === 'ok' \
           && parsedHtml instanceof Document \
           && parsedHtml.getElementById('safe').textContent === 'ok'",
        "true",
    )?;
    Ok(())
}

#[test]
fn document_collections_and_tree_accessors() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var img = document.createElement('img'); img.id = 'i'; \
         var embed = document.createElement('embed'); embed.id = 'e'; \
         var script = document.createElement('script'); script.id = 's'; \
         var link = document.createElement('a'); link.setAttribute('href', '/x'); \
         var anchor = document.createElement('a'); anchor.setAttribute('name', 'n'); \
         var area = document.createElement('area'); area.setAttribute('href', '/y'); \
         [img, embed, script, link, anchor, area].forEach(function (node) { document.body.appendChild(node); }); \
         var images = document.images; \
         var ok = images instanceof HTMLCollection && images.length === 1 && images[0] === img; \
         ok = ok && document.embeds.length === 1 && document.embeds[0] === embed \
           && document.plugins.length === 1 && document.plugins[0] === embed \
           && document.scripts.length === 1 && document.scripts[0] === script \
           && document.links.length === 2 && document.links[0] === link \
           && document.links[1] === area \
           && document.anchors.length === 1 && document.anchors[0] === anchor \
           && document.applets.length === 0; \
         var dir = document.dir === ''; \
         document.dir = 'rtl'; \
         dir = dir && document.dir === 'rtl' && document.documentElement.getAttribute('dir') === 'rtl'; \
         var fakeBody = document.createElement('body'); fakeBody.id = 'fresh'; \
         document.body = fakeBody; \
         var bodySwap = document.body === fakeBody \
           && fakeBody.parentNode === document.documentElement; \
         document.body = null; \
         var bodyCleared = document.body === null; \
         var replaced = document.createElement('body'); replaced.id = 'again'; \
         document.body = replaced; \
         var bodyRestored = document.body === replaced; \
         var badBody = 0; \
         try { document.body = document.createElement('div'); } \
         catch (e) { if (e.name === 'HierarchyRequestError') badBody++; } \
         ok && dir && bodySwap && bodyCleared && bodyRestored && badBody === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn document_metadata_colors_visibility_and_handlers() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var lastModified = typeof document.lastModified === 'string' \
           && /^\\d\\d\\/\\d\\d\\/\\d{4} \\d\\d:\\d\\d:\\d\\d$/.test(document.lastModified); \
         var visibility = document.hidden === false \
           && document.visibilityState === 'visible'; \
         var mode = document.designMode === 'off'; \
         document.designMode = 'ON'; \
         mode = mode && document.designMode === 'on'; \
         document.designMode = 'bogus'; \
         mode = mode && document.designMode === 'off'; \
         var colors = document.fgColor === '#000000' && document.bgColor === '#ffffff' \
           && document.linkColor === '#0000ee' && document.vlinkColor === '#551a8b' \
           && document.alinkColor === '#ee0000'; \
         document.fgColor = '#112233'; document.bgColor = '#445566'; \
         colors = colors && document.fgColor === '#112233' \
           && document.bgColor === '#445566' \
           && document.body.getAttribute('text') === '#112233' \
           && document.body.getAttribute('bgcolor') === '#445566'; \
         var script = document.currentScript === null; \
         var editing = document.execCommand('bold') === false \
           && document.queryCommandEnabled('bold') === false \
           && document.queryCommandIndeterm('bold') === false \
           && document.queryCommandState('bold') === false \
           && document.queryCommandSupported('bold') === false \
           && document.queryCommandValue('bold') === '' \
           && document.clear() === undefined; \
         var fired = 0; \
         var handler = function () { fired++; }; \
         document.onreadystatechange = handler; \
         var handlerGet = document.onreadystatechange === handler; \
         document.dispatchEvent(new Event('readystatechange')); \
         document.onreadystatechange = null; \
         var handlerCleared = document.onreadystatechange === null && fired === 1; \
         lastModified && visibility && mode && colors && script && editing \
           && handlerGet && handlerCleared",
        "true",
    )?;
    Ok(())
}

#[test]
fn document_open_close_write_and_writeln() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var opened = document.open(); \
         var reset = opened === document && document.readyState === 'loading' \
           && document.body instanceof HTMLBodyElement \
           && document.body.childNodes.length === 0; \
         document.write('<p id=\"one\">A</p>'); \
         document.writeln('<span id=\"two\">B</span>'); \
         document.write('<b>', 'C', '</b>'); \
         var wrote = document.getElementById('one').textContent === 'A' \
           && document.getElementById('two').textContent === 'B' \
           && document.body.querySelector('b').textContent === 'C'; \
         var didClose = document.close() === undefined \
           && document.readyState === 'complete'; \
         reset && wrote && didClose",
        "true",
    )?;
    Ok(())
}
