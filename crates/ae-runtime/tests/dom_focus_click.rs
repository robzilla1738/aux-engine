//! `HTMLElement.click()`/`focus()`/`blur()` and `Document.activeElement` over
//! the real runtime document.
//!
//! Spec: WHATWG HTML §6.5 (activation behavior of elements, the `click()`
//! method) and §6.6 (focus: the focus update steps of §6.6.4 and the focus
//! management APIs of §6.6.6).

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn missing(what: &str) -> std::io::Error {
    std::io::Error::other(what.to_owned())
}

/// `click()` fires one untrusted, bubbling, cancelable `click` at the element,
/// returns `undefined`, keeps a re-entrant `click()` out, and does not focus.
#[test]
fn click_fires_an_untrusted_event_and_stays_out_of_its_own_dispatch() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        host.setAttribute('id', 'host');
        document.body.appendChild(host);
        var log = [];
        document.body.addEventListener('click', function (event) {
          if (event.target !== host) { return; }
          log.push('body:' + event.type + ':' + (event.target === host) + ':'
            + event.bubbles + ':' + event.cancelable + ':' + event.isTrusted
            + ':' + event.eventPhase);
        });
        host.addEventListener('click', function (event) {
          log.push('host:' + event.eventPhase + ':' + (event.currentTarget === host));
        });
        var returned = host.click();

        // WHATWG HTML §6.5: a listener that calls `click()` on the same element
        // re-enters neither, because the click-in-progress flag is set.
        var nested = 0;
        var button = document.createElement('button');
        document.body.appendChild(button);
        button.addEventListener('click', function () { nested++; button.click(); });
        button.click();

        // The synthetic event is cancelable, and `click()` still returns
        // `undefined` (it is not the dispatch result).
        var prevented = null;
        host.addEventListener('click', function (event) { event.preventDefault(); });
        document.body.addEventListener('click', function (event) {
          prevented = event.defaultPrevented;
        });
        var second = host.click();

        // WHATWG HTML §6.5: focusing is not an activation behavior.
        var focusMoved = false;
        host.addEventListener('focus', function () { focusMoved = true; });
        var focusedBefore = document.activeElement === document.body;
        var third = host.click();
        ",
    )?;

    assert_eq!(
        window.eval("log.join(',')")?.value,
        "host:2:true,body:click:true:true:true:false:3,\
         host:2:true,body:click:true:true:true:false:3,\
         host:2:true,body:click:true:true:true:false:3"
    );
    assert_eq!(window.eval("typeof returned")?.value, "undefined");
    assert_eq!(window.eval("nested")?.value, "1");
    assert_eq!(window.eval("prevented")?.value, "true");
    assert_eq!(window.eval("typeof second")?.value, "undefined");
    assert_eq!(window.eval("typeof third")?.value, "undefined");
    assert_eq!(window.eval("focusedBefore")?.value, "true");
    assert_eq!(window.eval("focusMoved")?.value, "false");
    Ok(())
}

/// Disabled form controls do not fire `click`; an enabled one does.
#[test]
fn click_skips_disabled_form_controls_only() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        function countClicks(element) {
          var handler = { clicks: 0 };
          element.addEventListener('click', function () { handler.clicks++; });
          return handler;
        }
        var disabled = document.createElement('input');
        disabled.setAttribute('disabled', '');
        document.body.appendChild(disabled);
        var disabledCounter = countClicks(disabled);
        disabled.click();

        var enabled = document.createElement('input');
        document.body.appendChild(enabled);
        var enabledCounter = countClicks(enabled);
        enabled.click();

        var plain = document.createElement('div');
        document.body.appendChild(plain);
        var plainCounter = countClicks(plain);
        plain.click();
        ",
    )?;

    assert_eq!(window.eval("disabledCounter.clicks")?.value, "0");
    assert_eq!(window.eval("enabledCounter.clicks")?.value, "1");
    assert_eq!(window.eval("plainCounter.clicks")?.value, "1");
    Ok(())
}

/// `focus()`/`blur()` move `document.activeElement` and fire `blur`, `focusout`,
/// `focus`, `focusin` in that order; the losing element is still the active
/// element inside its `blur` handler.
#[test]
fn focus_and_blur_follow_the_focus_update_steps() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        function makeButton(id) {
          var element = document.createElement('button');
          element.setAttribute('id', id);
          document.body.appendChild(element);
          return element;
        }
        var first = makeButton('first');
        var second = makeButton('second');
        var log = [];
        function note(element, type) {
          element.addEventListener(type, function (event) {
            log.push(type + ':' + event.target.getAttribute('id'));
          });
        }
        note(first, 'focus'); note(first, 'blur');
        note(first, 'focusin'); note(first, 'focusout');
        note(second, 'focus'); note(second, 'blur');
        note(second, 'focusin'); note(second, 'focusout');

        var during = [];
        first.addEventListener('blur', function () {
          during.push('blur:' + (document.activeElement === first));
        });
        second.addEventListener('focus', function () {
          during.push('focus:' + (document.activeElement === second));
        });

        var startActive = document.activeElement === document.body;
        first.focus();
        var firstActive = document.activeElement === first;
        second.focus();
        var secondActive = document.activeElement === second;
        second.blur();
        var cleared = document.activeElement === document.body;

        // Focusing the element that already holds focus fires nothing.
        var third = makeButton('third');
        var thirdFocus = 0;
        third.addEventListener('focus', function () { thirdFocus++; });
        third.focus();
        third.focus();
        ",
    )?;

    assert_eq!(window.eval("startActive")?.value, "true");
    assert_eq!(window.eval("firstActive")?.value, "true");
    assert_eq!(window.eval("secondActive")?.value, "true");
    assert_eq!(window.eval("cleared")?.value, "true");
    assert_eq!(
        window.eval("log.join(',')")?.value,
        "focus:first,focusin:first,blur:first,focusout:first,\
         focus:second,focusin:second,blur:second,focusout:second"
    );
    assert_eq!(
        window.eval("during.join(',')")?.value,
        "blur:true,focus:true"
    );
    assert_eq!(window.eval("thirdFocus")?.value, "1");
    Ok(())
}

/// Only focusable areas take focus, and removing the focused element clears it.
#[test]
fn focus_requires_a_focusable_area_and_clears_on_removal() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var plain = document.createElement('div');
        document.body.appendChild(plain);
        var plainFocus = 0;
        plain.addEventListener('focus', function () { plainFocus++; });
        plain.focus();
        var ignoredWithoutTabindex = plainFocus === 0
          && document.activeElement === document.body;

        plain.setAttribute('tabindex', '0');
        plain.focus();
        var acceptedWithTabindex = plainFocus === 1
          && document.activeElement === plain;

        var disabled = document.createElement('button');
        disabled.setAttribute('disabled', '');
        document.body.appendChild(disabled);
        disabled.focus();
        var disabledIgnored = document.activeElement === plain;

        var detached = document.createElement('button');
        detached.focus();
        var detachedIgnored = document.activeElement === plain;

        document.body.removeChild(plain);
        var removalClears = document.activeElement === document.body;
        ",
    )?;

    for source in [
        "ignoredWithoutTabindex",
        "acceptedWithTabindex",
        "disabledIgnored",
        "detachedIgnored",
        "removalClears",
    ] {
        assert_eq!(window.eval(source)?.value, "true", "{source}");
    }
    Ok(())
}

/// With no focused element, `activeElement` falls back to the body and then the
/// document element (WHATWG HTML §6.6.6).
#[test]
fn active_element_falls_back_to_body_then_document_element() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var body = document.body;
        var html = document.documentElement;
        var startsAtBody = document.activeElement === body;
        html.removeChild(body);
        var withoutBody = document.activeElement === html;
        document.removeChild(html);
        var withoutDocumentElement = document.activeElement === null;
        ",
    )?;

    assert_eq!(window.eval("startsAtBody")?.value, "true");
    assert_eq!(window.eval("withoutBody")?.value, "true");
    assert_eq!(window.eval("withoutDocumentElement")?.value, "true");
    Ok(())
}

/// Tree mutations made by a `click` listener are real runtime-document edits.
#[test]
fn click_listener_mutations_reach_the_runtime_tree() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.eval(
        r"
        var host = document.createElement('div');
        host.setAttribute('id', 'host');
        document.body.appendChild(host);
        host.addEventListener('click', function () {
          var added = document.createElement('span');
          added.setAttribute('data-from', 'click');
          host.appendChild(added);
        });
        host.click();
        var seen = host.firstChild !== null
          && host.firstChild.getAttribute('data-from') === 'click';
        ",
    )?;
    assert_eq!(window.eval("seen")?.value, "true");

    let document = window
        .document()
        .ok_or_else(|| missing("window has no document"))?;
    let html = document
        .first_child(document.root())?
        .ok_or_else(|| missing("document has no element child"))?;
    let body = document
        .first_child(html)?
        .ok_or_else(|| missing("html has no body"))?;
    let host = document
        .first_child(body)?
        .ok_or_else(|| missing("body has no host"))?;
    assert_eq!(document.node_name(host)?, "DIV");
    let added = document
        .first_child(host)?
        .ok_or_else(|| missing("host has no added span"))?;
    assert_eq!(document.node_name(added)?, "SPAN");
    assert_eq!(document.attribute(added, "data-from")?, Some("click"));
    Ok(())
}

#[test]
fn synthetic_mouse_click_preactivates_and_can_be_cancelled() -> TestResult {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(
        "<body><input type=checkbox><input type=radio name=g checked><input type=radio name=g>",
    )?;
    let result = window.eval(
        r"
        var inputs = document.querySelectorAll('input');
        var box = inputs[0], oldRadio = inputs[1], newRadio = inputs[2];
        var changes = [];
        box.onclick = function () { changes.push('click:' + this.checked); };
        box.oninput = function () { changes.push('input:' + this.checked); };
        box.onchange = function () { changes.push('change:' + this.checked); };
        box.dispatchEvent(new Event('click'));
        box.click();
        newRadio.onclick = function () {
          changes.push('radio:' + oldRadio.checked + ':' + newRadio.checked);
          return false;
        };
        newRadio.dispatchEvent(new MouseEvent('click', { cancelable: true }));
        changes.push('restored:' + oldRadio.checked + ':' + newRadio.checked);
        changes.join('|');
        ",
    )?;
    assert_eq!(
        result.value,
        "click:false|click:true|input:true|change:true|radio:false:true|restored:true:false"
    );
    Ok(())
}
