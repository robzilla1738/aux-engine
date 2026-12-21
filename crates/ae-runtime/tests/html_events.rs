//! WHATWG HTML event interfaces and legacy event API regression tests.
//!
//! Spec: WHATWG HTML §7.3.2 (`MessageEvent`), §7.4.3–§7.4.5
//! (`PageTransitionEvent`, `PageSwapEvent`, `PageRevealEvent`), §9.3.2
//! (`StorageEvent`), §4.10.4.2 (`SubmitEvent`), §4.10.21.2 (`FormDataEvent`),
//! §4.11 (`CommandEvent`, `ToggleEvent`), `TrackEvent`, and the legacy
//! `captureEvents`/`releaseEvents` no-ops.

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
fn new_event_interfaces_have_webidl_surface_and_inheritance() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var names = ['ToggleEvent','SubmitEvent','FormDataEvent','CommandEvent', \
                      'PageTransitionEvent','PageRevealEvent','PageSwapEvent','TrackEvent']; \
         names.every(function (name) { \
           var ctor = window[name]; \
           return typeof ctor === 'function' && ctor.length >= 1 \
             && ctor.prototype instanceof Event \
             && typeof ctor.prototype.constructor === 'function' \
             && Object.getPrototypeOf(ctor) === Event; \
         }) \
         && FormDataEvent.length === 2 \
         && ['oldState','newState','source'].every(function (key) { \
           return Object.getOwnPropertyDescriptor(ToggleEvent.prototype, key).enumerable === true; \
         }) \
         && Object.getOwnPropertyDescriptor(SubmitEvent.prototype, 'submitter').enumerable === true \
         && Object.getOwnPropertyDescriptor(FormDataEvent.prototype, 'formData').enumerable === true \
         && Object.getOwnPropertyDescriptor(CommandEvent.prototype, 'source').enumerable === true \
         && Object.getOwnPropertyDescriptor(CommandEvent.prototype, 'command').enumerable === true \
         && Object.getOwnPropertyDescriptor(PageTransitionEvent.prototype, 'persisted').enumerable === true \
         && Object.getOwnPropertyDescriptor(PageRevealEvent.prototype, 'viewTransition').enumerable === true \
         && Object.getOwnPropertyDescriptor(PageSwapEvent.prototype, 'activation').enumerable === true \
         && Object.getOwnPropertyDescriptor(PageSwapEvent.prototype, 'viewTransition').enumerable === true \
         && Object.getOwnPropertyDescriptor(TrackEvent.prototype, 'track').enumerable === true",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var illegal = 0; \
         ['ToggleEvent','SubmitEvent','CommandEvent','PageTransitionEvent','PageRevealEvent', \
          'PageSwapEvent','TrackEvent'].forEach(function (name) { \
           try { window[name]('x'); } catch (e) { if (e instanceof TypeError) illegal++; } \
         }); \
         illegal === 7",
        "true",
    )?;
    Ok(())
}

#[test]
fn toggle_submit_command_and_page_events_construct_with_real_values() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var el = document.createElement('div'); \
         var toggle = new ToggleEvent('toggle', { oldState: 'closed', newState: 'open', source: el, bubbles: true, cancelable: true }); \
         var toggleOk = toggle instanceof ToggleEvent && toggle instanceof Event \
           && toggle.type === 'toggle' && toggle.oldState === 'closed' && toggle.newState === 'open' \
           && toggle.source === el && toggle.bubbles === true && toggle.cancelable === true; \
         var defaultToggle = new ToggleEvent('x'); \
         var defaults = defaultToggle.oldState === '' && defaultToggle.newState === '' && defaultToggle.source === null; \
         var submitter = document.createElement('button'); \
         var submit = new SubmitEvent('submit', { submitter: submitter }); \
         var submitOk = submit.submitter === submitter && new SubmitEvent('s').submitter === null; \
         var svg = document.createElementNS('http://www.w3.org/2000/svg', 'a'); \
         var submitTypeError = false; \
         try { new SubmitEvent('s', { submitter: svg }); } catch (e) { submitTypeError = e instanceof TypeError; } \
         var command = new CommandEvent('command', { source: el, command: '--foo' }); \
         var commandOk = command.source === el && command.command === '--foo' \
           && new CommandEvent('c').command === '' && new CommandEvent('c').source === null; \
         var page = new PageTransitionEvent('pageshow', { persisted: true }); \
         var pageOk = page.persisted === true && new PageTransitionEvent('pageshow').persisted === false; \
         var token = {}; \
         var reveal = new PageRevealEvent('pagereveal', { viewTransition: token }); \
         var swap = new PageSwapEvent('pageswap', { viewTransition: token, activation: token }); \
         var track = new TrackEvent('track', { track: token }); \
         var extras = reveal.viewTransition === token && swap.viewTransition === token \
           && swap.activation === token && track.track === token \
           && new PageRevealEvent('p').viewTransition === null \
           && new PageSwapEvent('p').activation === null \
           && new TrackEvent('t').track === null; \
         toggleOk && defaults && submitOk && submitTypeError && commandOk && pageOk && extras",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var typeErrors = 0; \
         try { new ToggleEvent('t', { source: {} }); } catch (e) { if (e instanceof TypeError) typeErrors++; } \
         try { new CommandEvent('c', { source: {} }); } catch (e) { if (e instanceof TypeError) typeErrors++; } \
         try { new PageRevealEvent('p', { viewTransition: 1 }); } catch (e) { if (e instanceof TypeError) typeErrors++; } \
         typeErrors === 3",
        "true",
    )?;
    Ok(())
}

#[test]
fn formdata_storage_and_message_events_initialize_and_validate() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var form = new FormData(); \
         var event = new FormDataEvent('formdata', { formData: form }); \
         var same = event.formData === form; \
         var errors = 0; \
         try { new FormDataEvent('formdata'); } catch (e) { if (e instanceof TypeError) errors++; } \
         try { new FormDataEvent('formdata', { formData: {} }); } catch (e) { if (e instanceof TypeError) errors++; } \
         var missingMember = 0; \
         try { new FormDataEvent('formdata', {}); } catch (e) { if (e instanceof TypeError) missingMember++; } \
         same && errors === 2 && missingMember === 1",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var storage = new StorageEvent('storage', { key: 'k', oldValue: null, newValue: 'v', url: 'https://example.test/', bubbles: true }); \
         var constructed = storage.key === 'k' && storage.oldValue === null && storage.newValue === 'v' \
           && storage.url === 'https://example.test/' && storage.storageArea === null && storage.bubbles === true; \
         var empty = new StorageEvent('storage'); \
         var defaults = empty.key === null && empty.oldValue === null && empty.newValue === null \
           && empty.url === '' && empty.storageArea === null; \
         var init = new StorageEvent('storage'); \
         init.initStorageEvent('changed', true, true, 'a', '1', '2', 'https://x.test/', null); \
         var initialized = init.type === 'changed' && init.bubbles === true && init.cancelable === true \
           && init.key === 'a' && init.oldValue === '1' && init.newValue === '2' \
           && init.url === 'https://x.test/' && init.storageArea === null; \
         var notStorage = 0; \
         try { new StorageEvent('s', { storageArea: {} }); } catch (e) { if (e instanceof TypeError) notStorage++; } \
         constructed && defaults && initialized && notStorage === 1",
        "true",
    )?;
    assert_eval(
        &mut window,
        "var payload = { answer: 42 }; \
         var msg = new MessageEvent('message', { data: payload, origin: 'https://a.test', lastEventId: 'id-1', source: window, ports: [] }); \
         var constructed = msg instanceof MessageEvent && msg instanceof Event \
           && msg.data === payload && msg.origin === 'https://a.test' && msg.lastEventId === 'id-1' \
           && msg.source === window && msg.ports.length === 0; \
         var empty = new MessageEvent('message'); \
         var defaults = empty.data === null && empty.origin === '' && empty.lastEventId === '' \
           && empty.source === null && empty.ports.length === 0; \
         var ports = new MessageChannel(); \
         var withPorts = new MessageEvent('message', { ports: [ports.port1] }); \
         var portList = withPorts.ports.length === 1 && withPorts.ports[0] === ports.port1 \
           && withPorts.ports === withPorts.ports; \
         var init = new MessageEvent('message'); \
         init.initMessageEvent('other', false, false, payload, 'https://b.test', 'id-2', window, [ports.port2]); \
         var initialized = init.type === 'other' && init.data === payload \
           && init.origin === 'https://b.test' && init.lastEventId === 'id-2' \
           && init.source === window && init.ports.length === 1 && init.ports[0] === ports.port2; \
         var badSource = 0; \
         try { new MessageEvent('m', { source: {} }); } catch (e) { if (e instanceof TypeError) badSource++; } \
         var badPort = 0; \
         try { new MessageEvent('m', { ports: [{}] }); } catch (e) { if (e instanceof TypeError) badPort++; } \
         constructed && defaults && portList && initialized && badSource === 1 && badPort === 1",
        "true",
    )?;
    Ok(())
}

#[test]
fn legacy_event_lengths_and_capture_release_methods() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "Object.prototype.hasOwnProperty.call(PopStateEvent, 'length') && PopStateEvent.length === 1 \
         && Object.prototype.hasOwnProperty.call(HashChangeEvent, 'length') && HashChangeEvent.length === 1 \
         && Object.prototype.hasOwnProperty.call(PromiseRejectionEvent, 'length') \
         && PromiseRejectionEvent.length === 2 \
         && typeof window.captureEvents === 'function' && window.captureEvents.length === 0 \
         && typeof window.releaseEvents === 'function' && window.releaseEvents.length === 0 \
         && typeof document.captureEvents === 'function' && document.captureEvents.length === 0 \
         && typeof document.releaseEvents === 'function' && document.releaseEvents.length === 0 \
         && window.captureEvents() === undefined && window.releaseEvents() === undefined \
         && document.captureEvents() === undefined && document.releaseEvents() === undefined \
         && Object.getOwnPropertyDescriptor(Window.prototype, 'captureEvents').enumerable === true \
         && Object.getOwnPropertyDescriptor(Document.prototype, 'captureEvents').enumerable === true",
        "true",
    )?;
    Ok(())
}
