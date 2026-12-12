//! CSS Font Loading 3 §3.4 and §4 through the rendering event loop.

use ae_runtime::EventLoop;

#[test]
fn ready_preserves_identity_and_runs_after_layout() -> Result<(), Box<dyn std::error::Error>> {
    let mut events = EventLoop::for_document()?;
    let window = events.window();
    window.install_dom()?;
    window.set_document_html("<!doctype html><body><div style='width:18px'></div>")?;
    window.eval(
        r"
        var order = [], set = document.fonts, p = set.ready;
        var detached = document.implementation.createHTMLDocument('').fonts;
        detached.ready.then(f => order.push(f === detached && f !== set));
        var getter = Object.getOwnPropertyDescriptor(FontFaceSet.prototype,'ready').get;
        var refused = false;
        try { getter.call(new EventTarget()); } catch (e) { refused = e instanceof TypeError; }
        Object.freeze(set);
        p.then(f => {
            order.push(f === set && p === document.fonts.ready);
            order.push(document.querySelector('div').offsetWidth);
            requestAnimationFrame(() => order.push('next'));
        });
        Promise.resolve().then(() => order.push('script'));
        ",
    )?;
    let start = window.eval(
        " [set === document.fonts, set instanceof EventTarget, set instanceof FontFaceSet,
         p instanceof Promise, refused].join('|')
    ",
    )?;
    assert_eq!(start.value, "true|true|true|true|true");
    assert_eq!(window.eval("order.join('|')")?.value, "true|script");
    assert!(!events.pump(4)?.exhausted);
    let window = events.window();
    assert_eq!(
        window.eval("order.join('|')")?.value,
        "true|script|true|18|next"
    );
    window.eval("p.then(() => order.push('late'))")?;
    assert_eq!(
        window.eval("order.join('|')")?.value,
        "true|script|true|18|next|late"
    );
    Ok(())
}
