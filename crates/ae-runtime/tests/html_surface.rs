//! HTML event handler attribute and interface surface regression tests.
//!
//! Spec: WHATWG HTML §8.1.7 (event handler IDL attributes),
//! §4.12.4 (`HTMLSlotElement`), and HTML §4.12.5 (`HTMLCanvasElement`).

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
fn html_event_handler_attributes_activate_and_lenient_this_is_honored() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "var names = Object.getOwnPropertyNames(HTMLElement.prototype); \
             ['oncommand','oncontextlost','oncontextrestored','oncuechange','ondurationchange', \
              'onemptied','onended','onloadeddata','onloadedmetadata','onpause','onplay','onplaying', \
              'onprogress','onratechange','onsecuritypolicyviolation','onseeked','onseeking', \
              'onstalled','onsuspend','ontimeupdate','onvolumechange','onwaiting','onbeforematch'] \
               .every(function (name) { return names.indexOf(name) !== -1; })",
            "true",
        ),
        (
            "var element = document.createElement('div'); \
             var hit = 0; \
             element.onloadeddata = function () { hit++; }; \
             element.dispatchEvent(new Event('loadeddata')); \
             var handlerHit = 0; \
             document.oncommand = function () { handlerHit++; }; \
             document.dispatchEvent(new Event('command')); \
             var windowHit = 0; \
             window.onpageswap = function () { windowHit++; }; \
             window.dispatchEvent(new Event('pageswap')); \
             hit === 1 && handlerHit === 1 && windowHit === 1 \
               && element.onloadeddata !== null && document.oncommand !== null \
               && window.onpageswap !== null",
            "true",
        ),
        (
            "var desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onmouseenter'); \
             var setDesc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onmouseleave'); \
             desc.get.call({}) === undefined && desc.set.call({}) === undefined \
               && setDesc.get.call({}) === undefined && setDesc.set.call(undefined) === undefined \
               && desc.get.call(document.createElement('div')) === null",
            "true",
        ),
        (
            "var before = window.onblur; \
             Object.getOwnPropertyDescriptor(window, 'onblur').get.call(undefined) === before \
               && Object.getOwnPropertyDescriptor(window, 'onload').get.call(undefined) === window.onload",
            "true",
        ),
        (
            "Object.getOwnPropertyDescriptor(HTMLSlotElement.prototype, 'assignedNodes').enumerable === true \
             && Object.getOwnPropertyDescriptor(HTMLSlotElement.prototype, 'assignedElements').enumerable === true \
             && Object.getOwnPropertyDescriptor(HTMLSlotElement.prototype, 'assign').enumerable === true \
             && Object.getOwnPropertyDescriptor(HTMLCanvasElement.prototype, 'getContext').enumerable === true \
             && document.createElement('slot').assignedNodes().length === 0",
            "true",
        ),
        (
            "var element = document.createElement('div'); \
             element.setAttribute('onplay', 'window.playHits = (window.playHits || 0) + 1'); \
             var handler = element.onplay; \
             element.dispatchEvent(new Event('play')); \
             typeof handler === 'function' && window.playHits === 1",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}
