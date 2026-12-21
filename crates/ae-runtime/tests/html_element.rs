//! Additional `Element`, `ShadowRoot`, and `HTMLElement` member regression tests.
//!
//! Spec: WHATWG HTML §4.5 (`outerHTML`), §13.2.6 (HTML fragment insertion and
//! serialization), §3.2.6–§3.2.7 (`HTMLElement` metadata and `outerText`), and
//! §4.8 (`ShadowRoot.activeElement`).

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    let _ = window;
    Ok(window)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn element_shadow_fragment_methods_and_idl_surface() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var elementOps = ['getHTML','setHTML','appendHTML','prependHTML','beforeHTML', \
           'afterHTML','replaceWithHTML','appendHTMLUnsafe','prependHTMLUnsafe', \
           'beforeHTMLUnsafe','afterHTMLUnsafe','replaceWithHTMLUnsafe']; \
         var surface = elementOps.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Element.prototype, name); \
           return !!d && d.enumerable === true && typeof d.value === 'function'; \
         }); \
         var outer = Object.getOwnPropertyDescriptor(Element.prototype, 'outerHTML'); \
         surface = surface && outer && typeof outer.get === 'function' \
           && typeof outer.set === 'function'; \
         var shadowOps = ['getHTML','setHTML','appendHTML','prependHTML', \
           'appendHTMLUnsafe','prependHTMLUnsafe']; \
         surface = surface && shadowOps.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(ShadowRoot.prototype, name); \
           return !!d && d.enumerable === true && typeof d.value === 'function'; \
         }) && !!Object.getOwnPropertyDescriptor(ShadowRoot.prototype, 'activeElement'); \
         var wrong = 0; \
         try { Element.prototype.getHTML.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         try { ShadowRoot.prototype.getHTML.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         surface && wrong === 2",
        "true",
    )?;
    Ok(())
}

#[test]
fn element_safe_and_unsafe_fragment_insertion_sanitizes() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var host = document.createElement('div'); document.body.appendChild(host); \
         host.setHTML('<p onclick=\"evil()\">Hello</p><script>bad()</script> \
           <a href=\"javascript:alert(1)\" title=\"ok\">Link</a><b style=\"color:red\">B</b>'); \
         var p = host.querySelector('p'); var a = host.querySelector('a'); \
         var sanitized = p && p.textContent === 'Hello' && !p.hasAttribute('onclick') \
           && host.querySelector('script') === null \
           && a && !a.hasAttribute('href') && a.getAttribute('title') === 'ok' \
           && host.querySelector('b').getAttribute('style') === 'color:red'; \
         var html = host.getHTML(); \
         var serialized = typeof html === 'string' && html.indexOf('onclick') === -1 \
           && html.indexOf('<script') === -1 && html.indexOf('Hello') !== -1; \
         host.appendHTML('<i id=\"appended\">A</i>'); \
         host.prependHTML('<u id=\"prepended\">P</u>'); \
         var order = host.firstElementChild.id === 'prepended' \
           && host.lastElementChild.id === 'appended'; \
         var target = document.createElement('span'); target.id = 'target'; \
         host.appendChild(target); \
         target.beforeHTML('<em id=\"before\">B</em>'); \
         target.afterHTML('<strong id=\"after\">A</strong>'); \
         var beforeAfter = host.querySelector('#before').nextElementSibling === target \
           && target.nextElementSibling.id === 'after'; \
         var replacement = document.createElement('div'); replacement.id = 'rep'; \
         host.appendChild(replacement); \
         replacement.replaceWithHTML('<mark id=\"marks\">M</mark>'); \
         var replaced = host.querySelector('#rep') === null \
           && host.querySelector('#marks').textContent === 'M'; \
         var detached = document.createElement('div'); var detachedError = 0; \
         try { detached.outerHTML = '<p>x</p>'; } \
         catch (e) { if (e.name === 'NoModificationAllowedError') detachedError++; } \
         var wrapper = document.createElement('section'); \
         var old = document.createElement('span'); old.textContent = 'old'; \
         wrapper.appendChild(old); \
         old.outerHTML = '<b id=\"first\">F</b><i id=\"second\">S</i>'; \
         var outerSet = wrapper.children.length === 2 \
           && wrapper.children[0].id === 'first' && wrapper.children[1].id === 'second'; \
         host.appendHTMLUnsafe('<img id=\"unsafe-img\" src=\"x\" onerror=\"evil()\">'); \
         var unsafeKept = host.querySelector('#unsafe-img').hasAttribute('onerror'); \
         sanitized && serialized && order && beforeAfter && replaced \
           && detachedError === 1 && outerSet && unsafeKept",
        "true",
    )?;
    Ok(())
}

#[test]
fn shadow_root_html_methods_and_active_element() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var host = document.createElement('div'); document.body.appendChild(host); \
         var root = host.attachShadow({mode: 'open'}); \
         root.setHTML('<p id=\"inside\">Hi</p><script>bad()</script>'); \
         var initial = root.querySelector('#inside').textContent === 'Hi' \
           && root.querySelector('script') === null \
           && root.getHTML().indexOf('inside') !== -1; \
         root.appendHTML('<span id=\"tail\">T</span>'); \
         root.prependHTML('<b id=\"head\">H</b>'); \
         var order = root.firstElementChild.id === 'head' \
           && root.lastElementChild.id === 'tail'; \
         root.appendHTMLUnsafe('<i id=\"unsafe\">U</i>'); \
         root.prependHTMLUnsafe('<u id=\"uhead\">U</u>'); \
         var unsafeOrder = root.querySelector('#uhead').nextElementSibling.id === 'head' \
           && root.querySelector('#unsafe') !== null; \
         var input = document.createElement('input'); input.id = 'focused'; \
         root.appendChild(input); \
         input.focus(); \
         var active = root.activeElement === input; \
         var outside = document.createElement('input'); document.body.appendChild(outside); \
         outside.focus(); \
         initial && order && unsafeOrder && active",
        "true",
    )?;
    Ok(())
}

#[test]
fn html_element_metadata_outer_text_and_editing_state() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var div = document.createElement('div'); document.body.appendChild(div); \
         var surface = ['translate','accessKeyLabel','draggable','spellcheck', \
           'writingSuggestions','outerText','headingOffset','headingReset', \
           'isContentEditable'].every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(HTMLElement.prototype, name); \
           return !!d && d.enumerable === true && typeof d.get === 'function'; \
         }); \
         var wrong = 0; \
         try { Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'isContentEditable').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         var translate = div.translate === true; \
         div.translate = false; \
         translate = translate && div.translate === false && div.getAttribute('translate') === 'no'; \
         div.translate = true; \
         translate = translate && div.translate === true && div.getAttribute('translate') === ''; \
         div.setAttribute('translate', 'bogus'); \
         translate = translate && div.translate === true; \
         var label = div.accessKeyLabel === ''; \
         div.accessKey = 'x'; \
         label = label && div.accessKeyLabel === 'Alt+X'; \
         var drag = div.draggable === false; \
         div.draggable = true; \
         drag = drag && div.draggable === true && div.getAttribute('draggable') === 'true'; \
         div.draggable = false; \
         drag = drag && div.draggable === false && div.getAttribute('draggable') === 'false'; \
         var img = document.createElement('img'); var link = document.createElement('a'); \
         link.setAttribute('href', '/x'); \
         drag = drag && img.draggable === true && link.draggable === true; \
         var spell = div.spellcheck === true; \
         div.spellcheck = false; \
         spell = spell && div.spellcheck === false \
           && div.getAttribute('spellcheck') === 'false'; \
         var child = document.createElement('span'); div.appendChild(child); \
         spell = spell && child.spellcheck === false; \
         child.spellcheck = true; \
         spell = spell && child.spellcheck === true; \
         div.setAttribute('spellcheck', 'false'); \
         var suggestions = div.writingSuggestions === ''; \
         div.writingSuggestions = 'false'; \
         suggestions = suggestions && div.writingSuggestions === 'false' \
           && div.getAttribute('writingsuggestions') === 'false'; \
         var heading = div.headingOffset === 0; \
         div.headingOffset = 5; \
         heading = heading && div.headingOffset === 5 \
           && div.getAttribute('headingoffset') === '5'; \
         div.headingOffset = 99; \
         heading = heading && div.headingOffset === 8; \
         var reset = div.headingReset === false; \
         div.headingReset = true; \
         reset = reset && div.headingReset === true && div.hasAttribute('headingreset'); \
         div.headingReset = false; \
         reset = reset && div.headingReset === false && !div.hasAttribute('headingreset'); \
         var editable = div.isContentEditable === false; \
         div.setAttribute('contenteditable', ''); \
         editable = editable && div.isContentEditable === true && child.isContentEditable === true; \
         child.setAttribute('contenteditable', 'false'); \
         editable = editable && child.isContentEditable === false; \
         var outer = document.createElement('p'); outer.id = 'outer'; \
         outer.innerHTML = '<b>Hi</b>'; document.body.appendChild(outer); \
         var outerText = outer.outerText === 'Hi'; \
         outer.outerText = 'bye'; \
         outerText = outerText && document.getElementById('outer') === null \
           && document.body.lastChild.textContent === 'bye'; \
         document.designMode = 'on'; \
         var modeEditable = div.isContentEditable === true; \
         document.designMode = 'off'; \
         surface && wrong === 1 && translate && label && drag && spell \
           && suggestions && heading && reset && editable && outerText && modeEditable",
        "true",
    )?;
    Ok(())
}
