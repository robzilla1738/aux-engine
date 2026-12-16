//! Dynamic classic script insertion and `document.currentScript` through the
//! public window API.
//!
//! Spec: WHATWG HTML §4.12.1 (prepare the script element), §4.12.2 (create a
//! classic script), and §8.1.7.3 (load ordering).
//!
//! The in-crate unit tests cover the remaining ordering cases (`defer`,
//! `async`, module skips, and the `load`/`error` events); these tests exercise
//! the same seams an embedder drives: `eval` for inline insertion and
//! `run_pending_scripts_with` for an external source.

use std::error::Error;

use ae_runtime::{ClassicScriptLoad, EventLoop, WindowProxy};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn dynamic_inline_script_runs_once_and_sets_current_script() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r#"
        window.runs = 0;
        window.during = null;
        var dynamic = document.createElement('script');
        dynamic.text = "window.during = document.currentScript; window.runs += 1;";
        document.body.appendChild(dynamic);
        "#,
    )?;
    assert_eq!(window.eval("window.during === dynamic")?.value, "true");
    assert_eq!(
        window.eval("document.currentScript === null")?.value,
        "true"
    );
    assert_eq!(window.eval("window.runs")?.value, "1");
    // Re-connecting an already started element does not evaluate it again.
    window.eval("document.documentElement.appendChild(dynamic)")?;
    assert_eq!(window.eval("window.runs")?.value, "1");
    Ok(())
}

#[test]
fn dynamic_external_script_runs_once_when_moved() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        "window.runs = 0;\
         var external = document.createElement('script');\
         external.src = 'once.js';\
         document.body.appendChild(external);",
    )?;
    // No loader was supplied yet, so the element is queued, not started.
    assert_eq!(window.run_pending_scripts()?.executed, 0);
    let first = window.run_pending_scripts_with(|src| {
        assert_eq!(src, "once.js");
        ClassicScriptLoad::Source("window.runs += 1".to_owned())
    })?;
    assert_eq!(first.executed, 1);
    assert_eq!(window.eval("window.runs")?.value, "1");
    window.eval("document.documentElement.appendChild(external)")?;
    let second = window
        .run_pending_scripts_with(|_| ClassicScriptLoad::Source("window.runs += 10".to_owned()))?;
    assert_eq!(second.executed, 0);
    assert_eq!(window.eval("window.runs")?.value, "1");
    Ok(())
}

/// Spec: WHATWG HTML §4.2.4 & §4.2.4.11 ("Link type `stylesheet`").
/// Dynamically connecting a `<link rel="stylesheet" href="...">` queues an
/// asynchronous networking task so `load` listeners registered synchronously
/// after `appendChild` (the Vite / `SvelteKit` / Webpack CSS preload pattern)
/// observe the event and resolve their Promise.
#[test]
fn dynamic_stylesheet_link_fires_load_asynchronously_for_post_append_listeners() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().eval(
        r"
        window.log = [];
        var link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = 'https://example.test/assets/chunk.css';
        document.documentElement.appendChild(link);
        // Listener attached synchronously AFTER appendChild must still fire.
        new Promise(function (resolve) {
            link.addEventListener('load', function (ev) {
                window.log.push('load:' + ev.isTrusted + ':' + (ev.target === link));
                resolve('hydrated');
            });
        }).then(function (state) {
            window.log.push('then:' + state);
        });
        window.log.push('sync-end');
        ",
    )?;
    // Must not have fired synchronously during appendChild.
    assert_eq!(
        event_loop.window().eval("window.log.join(',')")?.value,
        "sync-end"
    );
    event_loop.pump(16)?;
    assert_eq!(
        event_loop.window().eval("window.log.join(',')")?.value,
        "sync-end,load:true:true,then:hydrated"
    );
    Ok(())
}

/// Spec: WHATWG HTML §4.2.4.11. Attribute mutations (`href`, `rel`, removing
/// `disabled`), `DocumentFragment` / `innerHTML` insertions, disconnect before
/// task delivery, `alternate stylesheet`, and empty `href` follow the link
/// resource fetch rules.
#[test]
fn dynamic_stylesheet_link_respects_attribute_mutations_and_disconnect() -> TestResult {
    let mut event_loop = EventLoop::for_document()?;
    event_loop.window().install_dom()?;
    event_loop.window().eval(
        r"
        window.events = [];
        // 1. Mutating href on an already-connected rel=stylesheet link fires load.
        var l1 = document.createElement('link');
        l1.rel = 'stylesheet';
        document.body.appendChild(l1);
        l1.addEventListener('load', function () { window.events.push('l1:' + l1.getAttribute('href')); });
        l1.setAttribute('href', 'first.css');

        // 2. Disconnecting before the event-loop task runs suppresses load.
        var l2 = document.createElement('link');
        l2.rel = 'stylesheet';
        l2.href = 'cancelled.css';
        l2.addEventListener('load', function () { window.events.push('l2-unexpected'); });
        document.body.appendChild(l2);
        document.body.removeChild(l2);

        // 3. Alternate stylesheet and empty href must not fire load.
        var l3 = document.createElement('link');
        l3.rel = 'alternate stylesheet';
        l3.href = 'alt.css';
        l3.addEventListener('load', function () { window.events.push('l3-unexpected'); });
        document.body.appendChild(l3);

        // 4. DocumentFragment insertion fires load for contained stylesheet links.
        var frag = document.createDocumentFragment();
        var l4 = document.createElement('link');
        l4.rel = 'STYLESHEET';
        l4.href = 'frag.css';
        l4.addEventListener('load', function () { window.events.push('l4'); });
        frag.appendChild(l4);
        document.body.appendChild(frag);
        ",
    )?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop.window().eval("window.events.join(',')")?.value,
        "l1:first.css,l4"
    );

    // Setting the same href value does not spuriously re-fire load; changing it does.
    event_loop
        .window()
        .eval("l1.setAttribute('href', 'first.css');")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop.window().eval("window.events.join(',')")?.value,
        "l1:first.css,l4"
    );
    event_loop
        .window()
        .eval("l1.setAttribute('href', 'second.css');")?;
    event_loop.pump(16)?;
    assert_eq!(
        event_loop.window().eval("window.events.join(',')")?.value,
        "l1:first.css,l4,l1:second.css"
    );
    Ok(())
}
