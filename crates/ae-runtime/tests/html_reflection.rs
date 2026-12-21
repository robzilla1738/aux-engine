//! HTML reflected attribute and token-list interface regressions.
//!
//! Spec: WHATWG HTML §2.6.5 (reflecting content attributes §4.6 `DOMTokenList`
//! reflections), §4.10.5 (`HTMLInputElement.indeterminate`), §4.10.9
//! (`HTMLTextAreaElement.textLength`), and §4.11 (`HTMLOutputElement`).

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
fn reflected_html_attributes_and_token_lists_work_live() -> TestResult {
    let mut window = window()?;
    for (source, expected) in [
        (
            "var div = document.createElement('div'); \
             document.body.appendChild(div); \
             var initialIndex = div.tabIndex; \
             div.tabIndex = 3; \
             var reflectedIndex = div.tabIndex === 3 && div.getAttribute('tabindex') === '3'; \
             var input = document.createElement('input'); \
             document.body.appendChild(input); \
             var inputIndex = input.tabIndex; \
             div.autofocus = true; \
             div.htmlCustomElementRegistry = 'registry'; \
             initialIndex === -1 && inputIndex === 0 && reflectedIndex \
               && div.autofocus === true && div.hasAttribute('autofocus') \
               && div.htmlCustomElementRegistry === 'registry' \
               && div.getAttribute('customelementregistry') === 'registry'",
            "true",
        ),
        (
            "var input = document.createElement('input'); \
             input.indeterminate = true; \
             var set = input.indeterminate === true && !input.hasAttribute('indeterminate'); \
             input.indeterminate = false; \
             var textarea = document.createElement('textarea'); \
             textarea.value = 'h\\uD83D\\uDE00'; \
             set && input.indeterminate === false \
               && textarea.textLength === 3",
            "true",
        ),
        (
            "var output = document.createElement('output'); \
             output.name = 'result'; \
             output.value = 'hello'; \
             output.defaultValue = 'world'; \
             output.name === 'result' && output.type === 'output' \
               && output.getAttribute('name') === 'result' \
               && output.value === 'world' && output.defaultValue === 'world' \
               && output.textContent === 'world'",
            "true",
        ),
        (
            "var link = document.createElement('link'); \
             link.rel = 'a b'; \
             var first = link.relList; \
             var same = first === link.relList && first.value === 'a b'; \
             link.relList = 'c d'; \
             var set = link.getAttribute('rel') === 'c d' && link.relList.value === 'c d'; \
             link.blocking = 'render'; \
             var blocking = link.getAttribute('blocking') === 'render' \
               && link.blocking.value === 'render' \
               && link.blocking.supports('render') === true \
               && link.blocking.supports('bogus') === false; \
             var own1 = Object.prototype.hasOwnProperty.call(HTMLLinkElement.prototype, 'relList'); \
             var own2 = Object.prototype.hasOwnProperty.call(HTMLLinkElement.prototype, 'blocking'); \
             var setter = typeof Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype, 'relList').set === 'function'; \
             same && set && blocking && own1 && own2 && setter",
            "true",
        ),
        (
            "var anchor = document.createElement('a'); anchor.rel = 'noopener'; \
             var area = document.createElement('area'); area.rel = 'nofollow'; \
             var form = document.createElement('form'); form.rel = 'external'; \
             var iframe = document.createElement('iframe'); iframe.sandbox = 'allow-scripts'; \
             var style = document.createElement('style'); style.blocking = 'render'; \
             var script = document.createElement('script'); script.blocking = 'render'; \
             var output = document.createElement('output'); output.htmlFor = 'x y'; \
             var support = anchor.relList.value === 'noopener' \
               && area.relList.value === 'nofollow' \
               && form.relList.value === 'external' \
               && iframe.sandbox.value === 'allow-scripts' \
               && style.blocking.value === 'render' \
               && script.blocking.value === 'render' \
               && output.htmlFor.value === 'x y'; \
             anchor.relList = 'noreferrer'; \
             support && anchor.getAttribute('rel') === 'noreferrer'",
            "true",
        ),
    ] {
        assert_eval(&mut window, source, expected)?;
    }
    Ok(())
}

#[test]
fn legacy_html_element_reflections_cover_frame_param_and_font() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var frame = document.createElement('frame'); \
         frame.name = 'f'; frame.scrolling = 'no'; frame.src = 'frame.html'; \
         frame.frameBorder = '0'; frame.longDesc = 'desc'; frame.noResize = true; \
         frame.marginHeight = '4'; frame.marginWidth = '5'; \
         var frameset = document.createElement('frameset'); \
         frameset.cols = '50%,50%'; frameset.rows = '100%'; \
         var param = document.createElement('param'); \
         param.name = 'p'; param.value = 'v'; param.type = 't'; param.valueType = 'vt'; \
         var font = document.createElement('font'); \
         font.color = 'red'; font.face = 'Arial'; font.size = '3'; \
         frame.name === 'f' && frame.scrolling === 'no' && frame.src === 'frame.html' \
           && frame.frameBorder === '0' && frame.longDesc === 'desc' \
           && frame.noResize === true && frame.marginHeight === '4' \
           && frame.marginWidth === '5' \
           && frameset.cols === '50%,50%' && frameset.rows === '100%' \
           && param.name === 'p' && param.value === 'v' \
           && param.type === 't' && param.valueType === 'vt' \
           && font.color === 'red' && font.face === 'Arial' && font.size === '3'",
        "true",
    )?;
    Ok(())
}
