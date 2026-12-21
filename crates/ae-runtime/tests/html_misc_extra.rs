//! Remaining HTML streaming, input, image, video, legend, script,
//! `HTMLSelectedContentElement`, and `MessageChannel` member tests.
//!
//! Spec: WHATWG HTML §13.2.6 (streaming HTML insertion), §4.10.5
//! (`HTMLInputElement`), §4.8.4 (`HTMLImageElement`), §4.8.8
//! (`HTMLVideoElement`), §4.10.14 (`HTMLLegendElement`), §4.12.1
//! (`HTMLScriptElement`), §9.3.2 (`MessageChannel`), and W3C File API §5.1
//! (`FileList`).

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
fn streaming_html_surface_and_behavior() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var host = document.createElement('div'); document.body.appendChild(host); \
         var names = ['streamHTML','streamAppendHTML','streamPrependHTML', \
           'streamHTMLUnsafe','streamAppendHTMLUnsafe','streamPrependHTMLUnsafe', \
           'streamBeforeHTML','streamAfterHTML','streamReplaceWithHTML', \
           'streamBeforeHTMLUnsafe','streamAfterHTMLUnsafe','streamReplaceWithHTMLUnsafe']; \
         var surface = names.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(Element.prototype, name); \
           return !!d && d.enumerable === true && typeof d.value === 'function' \
             && d.value.length === 0; \
         }); \
         var out = []; \
         var w = host.streamHTML().getWriter(); \
         w.write('<p>Hel'); w.write('lo</p>'); w.close(); \
         out.push(host.querySelector('p') && host.querySelector('p').textContent); \
         w = host.streamAppendHTML().getWriter(); \
         w.write('<b>tail</b>'); w.close(); \
         out.push(host.lastElementChild && host.lastElementChild.tagName); \
         w = host.streamPrependHTML().getWriter(); \
         w.write('<i>head</i>'); w.close(); \
         out.push(host.firstElementChild && host.firstElementChild.tagName); \
         w = host.streamHTMLUnsafe().getWriter(); \
         w.write('<img id=\"u\" onerror=\"x\">'); w.close(); \
         out.push(host.querySelector('#u').hasAttribute('onerror')); \
         var aborted = host.streamHTML(); \
         var aw = aborted.getWriter(); aw.write('<b>bad</b>'); aw.abort(); \
         out.push(host.querySelector('#u') !== null); \
         surface && out.join('|') === 'Hello|B|I|true|true'",
        "true",
    )?;
    Ok(())
}

#[test]
fn character_data_and_shadow_streaming_insertion() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var host = document.createElement('div'); document.body.appendChild(host); \
         host.innerHTML = '<span id=\"mid\">M</span>'; \
         var text = document.createTextNode('T'); host.appendChild(text); \
         text.beforeHTML('<b id=\"b\">B</b>'); \
         text.afterHTML('<i id=\"i\">I</i>'); \
         var sideOk = host.querySelector('#b').nextSibling === text \
           && text.nextSibling.id === 'i'; \
         var text2 = document.createTextNode('X'); host.appendChild(text2); \
         text2.replaceWithHTML('<u id=\"u\">U</u>'); \
         var replaced = host.querySelector('#u') !== null \
           && !host.contains(text2); \
         var text3 = document.createTextNode('S'); host.appendChild(text3); \
         var writer = text3.streamAfterHTML().getWriter(); \
         writer.write('<em id=\"stream\">E</em>'); writer.close(); \
         var streamed = host.querySelector('#stream') !== null; \
         var shadowHost = document.createElement('div'); document.body.appendChild(shadowHost); \
         var root = shadowHost.attachShadow({mode: 'open'}); \
         var sw = root.streamHTML().getWriter(); sw.write('<p id=\"sp\">S</p>'); sw.close(); \
         var shadowOk = root.querySelector('#sp') && root.querySelector('#sp').textContent === 'S'; \
         sideOk && replaced && streamed && shadowOk",
        "true",
    )?;
    Ok(())
}

#[test]
fn input_numeric_date_and_file_apis() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var num = document.createElement('input'); num.type = 'number'; \
         num.min = '0'; num.max = '10'; num.step = '2'; num.value = '4'; \
         var numeric = num.valueAsNumber === 4 && num.stepUp() === undefined \
           && num.value === '6' && num.stepUp(2) === undefined && num.value === '10' \
           && num.stepUp() === undefined && num.value === '10' \
           && num.stepDown() === undefined && num.value === '8'; \
         num.valueAsNumber = 3.5; \
         numeric = numeric && num.value === '3.5'; \
         num.valueAsNumber = NaN; \
         numeric = numeric && num.value === ''; \
         var date = document.createElement('input'); date.type = 'date'; \
         date.value = '2024-02-29'; \
         var d = date.valueAsDate; \
         var dateOk = d instanceof Date && d.getUTCFullYear() === 2024 \
           && d.getUTCMonth() === 1 && d.getUTCDate() === 29; \
         date.valueAsDate = new Date(Date.UTC(2020, 0, 2)); \
         dateOk = dateOk && date.value === '2020-01-02'; \
         date.valueAsDate = null; \
         dateOk = dateOk && date.value === ''; \
         var file = document.createElement('input'); file.type = 'file'; \
         var files = file.files; \
         var fileOk = files instanceof FileList && files.length === 0 \
           && files.item(0) === null && file.files === files; \
         file.type = 'text'; \
         fileOk = fileOk && file.files === null; \
         var badStep = 0; \
         try { document.createElement('input').stepUp(); } \
         catch (e) { if (e.name === 'InvalidStateError') badStep++; } \
         numeric && dateOk && fileOk && badStep === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn image_video_legend_script_selected_content_and_message_channel() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var img = new Image(); \
         var imgOk = img.naturalWidth === 0 && img.naturalHeight === 0 \
           && img.complete === true && img.decode() instanceof Promise; \
         img.src = 'missing.png'; \
         imgOk = imgOk && img.complete === false \
           && img.decode() instanceof Promise; \
         var video = document.createElement('video'); \
         var videoOk = video.videoWidth === 0 && video.videoHeight === 0; \
         var form = document.createElement('form'); var legend = document.createElement('legend'); \
         form.appendChild(legend); document.body.appendChild(form); \
         legend.align = 'center'; \
         var legendOk = legend.form === form && legend.align === 'center'; \
         var script = document.createElement('script'); \
         var scriptSurface = ['innerText','textContent','text'].every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, name); \
           return !!d && d.enumerable === true && typeof d.get === 'function' \
             && typeof d.set === 'function'; \
         }); \
         script.text = '<b>x</b>'; \
         var scriptOk = script.text === '<b>x</b>' && script.textContent === '<b>x</b>' \
           && script.innerText === '<b>x</b>' \
           && HTMLScriptElement.supports('classic') === true \
           && HTMLScriptElement.supports('module') === true \
           && HTMLScriptElement.supports('importmap') === true \
           && HTMLScriptElement.supports('text/javascript') === false; \
         script.textContent = 'var x = 1;'; \
         scriptOk = scriptOk && script.text === 'var x = 1;'; \
         var wrongText = 0; \
         try { Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'text').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrongText++; } \
         var selected = document.createElement('selectedcontent'); \
         var selectedOk = selected instanceof HTMLSelectedContentElement; \
         var mc = new MessageChannel(); \
         var mcWrong = 0; \
         try { Object.getOwnPropertyDescriptor(MessageChannel.prototype, 'port1').get.call({}); } \
         catch (e) { if (e instanceof TypeError) mcWrong++; } \
         var channelOk = mc.port1 instanceof MessagePort && mc.port2 instanceof MessagePort \
           && mc.port1 !== mc.port2 \
           && !!Object.getOwnPropertyDescriptor(MessageChannel.prototype, 'port1') \
           && !!Object.getOwnPropertyDescriptor(MessageChannel.prototype, 'port2'); \
         imgOk && videoOk && legendOk && scriptSurface && scriptOk \
           && wrongText === 1 && selectedOk && channelOk && mcWrong === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn marquee_attributes_and_state_methods() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var marquee = document.createElement('marquee'); document.body.appendChild(marquee); \
         var surface = ['behavior','bgColor','direction','height','hspace','loop', \
           'scrollAmount','scrollDelay','trueSpeed','vspace','width'].every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(HTMLMarqueeElement.prototype, name); \
           return !!d && d.enumerable === true && typeof d.get === 'function' \
             && typeof d.set === 'function'; \
         }); \
         var defaults = marquee.scrollAmount === 6 && marquee.scrollDelay === 85 \
           && marquee.loop === -1 && marquee.trueSpeed === false; \
         marquee.behavior = 'alternate'; marquee.bgColor = 'red'; \
         marquee.direction = 'up'; marquee.height = '20'; marquee.hspace = 4; \
         marquee.loop = 3; marquee.scrollAmount = 12; marquee.scrollDelay = 100; \
         marquee.trueSpeed = true; marquee.vspace = 2; marquee.width = '50%'; \
         var values = marquee.behavior === 'alternate' && marquee.bgColor === 'red' \
           && marquee.direction === 'up' && marquee.height === '20' \
           && marquee.hspace === 4 && marquee.loop === 3 \
           && marquee.scrollAmount === 12 && marquee.scrollDelay === 100 \
           && marquee.trueSpeed === true && marquee.vspace === 2 \
           && marquee.width === '50%' \
           && marquee.getAttribute('bgcolor') === 'red' \
           && marquee.getAttribute('scrollamount') === '12'; \
         var methods = marquee.start() === undefined && marquee.stop() === undefined; \
         var wrong = 0; \
         try { HTMLMarqueeElement.prototype.start.call({}); } \
         catch (e) { if (e instanceof TypeError) wrong++; } \
         surface && defaults && values && methods && wrong === 1",
        "true",
    )?;
    Ok(())
}
