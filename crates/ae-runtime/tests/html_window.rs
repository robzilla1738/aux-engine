//! `Window` global attributes, `BarProp`, replaceable properties, and global
//! operations regression tests.
//!
//! Spec: WHATWG HTML §7.1.2 (`Window` browsing context and operations), §7.2
//! (`Window` dialogs and `print`), §7.3 (`WindowOrWorkerGlobalScope`), §7.3.1
//! (`BarProp`), and WHATWG Web IDL §3.7.5 (`[Replaceable]`).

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
fn window_idl_surface_and_wrong_receivers() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var attrs = ['self','name','status','closed','frames','length','opener', \
           'parent','frameElement','clientInformation','locationbar','menubar', \
           'personalbar','scrollbars','statusbar','toolbar','origin', \
           'isSecureContext','crossOriginIsolated','originAgentCluster', \
           'customElements','navigator','external','localStorage','sessionStorage']; \
         var surface = attrs.every(function (name) { \
           var d = Object.getOwnPropertyDescriptor(window, name); \
           return !!d && d.enumerable === true && typeof d.get === 'function'; \
         }); \
         var ops = [['close',0],['stop',0],['focus',0],['blur',0],['open',0], \
           ['alert',0],['confirm',0],['prompt',0],['print',0],['btoa',1], \
           ['atob',1],['postMessage',1],['reportError',1],['setTimeout',1], \
           ['clearTimeout',1],['setInterval',1],['clearInterval',1], \
           ['structuredClone',1],['requestAnimationFrame',1], \
           ['cancelAnimationFrame',1],['captureEvents',0],['releaseEvents',0]]; \
         surface = surface && ops.every(function (row) { \
           var d = Object.getOwnPropertyDescriptor(window, row[0]); \
           return !!d && d.enumerable === true && typeof d.value === 'function' \
             && d.value.length === row[1]; \
         }); \
         var wrong = 0; \
         [['name','get'],['status','get'],['closed','get'],['frames','get'], \
          ['length','get'],['parent','get'],['frameElement','get'], \
          ['self','get'],['origin','get'],['locationbar','get']].forEach(function (pair) { \
           try { Object.getOwnPropertyDescriptor(window, pair[0])[pair[1]].call({}); } \
           catch (e) { if (e instanceof TypeError) wrong++; } \
         }); \
         ['btoa','atob','postMessage','reportError','setTimeout','structuredClone', \
          'requestAnimationFrame','captureEvents'].forEach(function (name) { \
           try { window[name].call({}, 1, '*'); } \
           catch (e) { if (e instanceof TypeError) wrong++; } \
         }); \
         surface && wrong === 18",
        "true",
    )?;
    Ok(())
}

#[test]
fn window_browsing_context_attributes_and_replaceable_properties() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var same = window.self === window && window.parent === window \
           && window.frames === window && window.top === window; \
         var nameStatus = window.name === '' && window.status === ''; \
         window.name = 'main'; window.status = 'ready'; \
         nameStatus = nameStatus && window.name === 'main' && window.status === 'ready'; \
         var openerDefault = window.opener === null; \
         var token = { tag: 1 }; window.opener = token; \
         openerDefault = openerDefault && window.opener === token; \
         window.opener = null; \
         openerDefault = openerDefault && window.opener === null; \
         var originOk = typeof window.origin === 'string' \
           && window.origin === location.origin; \
         var security = typeof window.isSecureContext === 'boolean' \
           && window.crossOriginIsolated === false \
           && window.originAgentCluster === true \
           && window.navigator === navigator \
           && window.clientInformation === navigator \
           && window.customElements instanceof CustomElementRegistry \
           && window.customElements === window.customElements; \
         var bars = ['locationbar','menubar','personalbar','scrollbars', \
           'statusbar','toolbar'].every(function (name) { \
           var bar = window[name]; \
           return bar instanceof BarProp && bar === window[name] \
             && bar.visible === false; \
         }); \
         var wrongBar = 0; \
         try { Object.getOwnPropertyDescriptor(BarProp.prototype, 'visible').get.call({}); } \
         catch (e) { if (e instanceof TypeError) wrongBar++; } \
         var frameBefore = window.length === 0; \
         var iframe = document.createElement('iframe'); document.body.appendChild(iframe); \
         var frameAfter = window.length === 1; \
         iframe.remove(); \
         var frameRemoved = window.length === 0; \
         same && nameStatus && openerDefault && originOk && security && bars \
           && wrongBar === 1 && frameBefore && frameAfter && frameRemoved",
        "true",
    )?;
    Ok(())
}

#[test]
fn window_replaceable_attributes_replace_global_properties() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "window.frames = 42; \
         var framesReplaced = window.frames === 42 \
           && Object.getOwnPropertyDescriptor(window, 'frames').get === undefined; \
         window.self = 'self-value'; \
         var selfReplaced = window.self === 'self-value'; \
         var info = {}; window.clientInformation = info; \
         var infoReplaced = window.clientInformation === info \
           && navigator instanceof Navigator; \
         window.locationbar = 'bar'; \
         var barReplaced = window.locationbar === 'bar'; \
         framesReplaced && selfReplaced && infoReplaced && barReplaced",
        "true",
    )?;
    Ok(())
}

#[test]
fn window_operations_dialogs_timers_and_utilities() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var closedBefore = window.closed === false; \
         window.close(); \
         var closedAfter = window.closed === true; \
         var noops = window.stop() === undefined && window.focus() === undefined \
           && window.blur() === undefined && window.print() === undefined \
           && window.alert() === undefined && window.alert('hi') === undefined \
           && window.confirm('verify') === false \
           && window.prompt('ask', 'default') === null \
           && window.open('page.html', '_blank', '') === null; \
         var base64 = btoa('hello') === 'aGVsbG8=' && atob('aGVsbG8=') === 'hello' \
           && btoa('') === '' && atob('') === ''; \
         var legacy = window.captureEvents() === undefined \
           && window.releaseEvents() === undefined; \
         var timerId = setTimeout('window.__fired = true', 0); \
         var timerOk = typeof timerId === 'number' && timerId > 0; \
         clearTimeout(timerId); \
         var intervalId = setInterval('void 0', 100); \
         clearInterval(intervalId); \
         var cloned = structuredClone({ a: [1, 2] }); \
         var cloneOk = cloned.a.length === 2 && cloned.a[1] === 2; \
         var frameId = requestAnimationFrame(function () {}); \
         var rafOk = typeof frameId === 'number' && frameId > 0; \
         cancelAnimationFrame(frameId); \
         window.postMessage('message', '*'); \
         var postOk = true; \
         closedBefore && closedAfter && noops && base64 && legacy && timerOk \
           && cloneOk && rafOk && postOk",
        "true",
    )?;
    Ok(())
}
