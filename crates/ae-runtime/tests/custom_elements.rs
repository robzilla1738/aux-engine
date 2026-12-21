//! Custom element registry end to end over the runtime DOM bridge.
//!
//! Spec: WHATWG HTML §4.13 — `CustomElementRegistry` (§4.13.4), *upgrade an
//! element* (§4.13.5), valid custom element names (§4.13.3), and custom element
//! reactions (§4.13.7), exercised through [`ae_runtime::WindowProxy`].

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

#[test]
fn registry_is_a_platform_object_with_the_interface_shape() -> TestResult {
    let mut window = window()?;
    assert_eq!(window.eval("typeof customElements")?.value, "object");
    assert_eq!(
        window
            .eval("customElements instanceof CustomElementRegistry")?
            .value,
        "true"
    );
    assert_eq!(
        window
            .eval("CustomElementRegistry.length + ':' + CustomElementRegistry.name")?
            .value,
        "0:CustomElementRegistry"
    );
    assert_eq!(
        window
            .eval("typeof customElements.define + typeof customElements.get")?
            .value,
        "functionfunction"
    );
    assert_eq!(
        window
            .eval("Object.getOwnPropertyNames(CustomElementRegistry.prototype).sort().join(',')")?
            .value,
        "constructor,define,get,upgrade,whenDefined"
    );
    // The registry is not constructible and the methods brand-check.
    assert_eq!(
        window
            .eval("var bad = 0; try { new CustomElementRegistry() } catch (e) { bad = 1 } bad")?
            .value,
        "1"
    );
    assert_eq!(
        window
            .eval("var inv = 0; try { customElements.get.call({}, 'x-a') } catch (e) { inv = e instanceof TypeError } inv")?
            .value,
        "true"
    );
    Ok(())
}

#[test]
fn define_validates_names_constructors_and_duplicates() -> TestResult {
    let mut window = window()?;
    let value = window.eval(
        "function C() {}
         var rows = [];
         function attempt(run) { try { run(); rows.push('ok'); } catch (e) { rows.push(e.name || e.constructor.name); } }
         attempt(function () { customElements.define('nodash', C); });
         attempt(function () { customElements.define('Upper-case', C); });
         attempt(function () { customElements.define('annotation-xml', C); });
         attempt(function () { customElements.define('x-not-fn', {}); });
         var OK = class extends HTMLElement {};
         attempt(function () { customElements.define('x-ok', OK); });
         attempt(function () { customElements.define('x-ok', class extends HTMLElement {}); });
         attempt(function () { customElements.define('x-other', OK); });
         rows.join(',')",
    )?;
    assert_eq!(
        value.value,
        "SyntaxError,SyntaxError,SyntaxError,TypeError,ok,NotSupportedError,NotSupportedError"
    );
    assert_eq!(
        window.eval("customElements.get('x-ok') === OK")?.value,
        "true"
    );
    assert_eq!(
        window
            .eval("customElements.get('x-missing') === undefined")?
            .value,
        "true"
    );
    Ok(())
}

#[test]
fn create_element_constructs_and_upgrades_the_interface() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var log = [];
         class MyWidget extends HTMLElement {
           static observedAttributes = ['kind'];
           constructor() {
             super();
             this.constructed = true;
             this.setAttribute('kind', 'initial');
           }
           attributeChangedCallback(name, oldValue, newValue) {
             log.push('attr:' + name + ':' + oldValue + ':' + newValue);
           }
           connectedCallback() { log.push('connected'); }
           disconnectedCallback() { log.push('disconnected'); }
         }
         customElements.define('my-widget', MyWidget);
         var widget = document.createElement('my-widget');",
    )?;
    // Synchronous custom element creation constructs immediately, so the
    // attribute set by the constructor already notifies (§4.13.5).
    assert_eq!(
        window.eval("log.join(',')")?.value,
        "attr:kind:null:initial"
    );
    assert_eq!(window.eval("widget instanceof MyWidget")?.value, "true");
    assert_eq!(
        window
            .eval("Object.getPrototypeOf(widget) === MyWidget.prototype")?
            .value,
        "true"
    );
    assert_eq!(window.eval("widget.tagName")?.value, "MY-WIDGET");
    assert_eq!(window.eval("widget.constructed")?.value, "true");
    assert_eq!(window.eval("widget.localName")?.value, "my-widget");
    assert_eq!(
        window
            .eval("document.createElement('my-widget') !== widget")?
            .value,
        "true"
    );
    Ok(())
}

#[test]
fn new_constructor_creates_a_detached_element() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var events = [];
         class Bare extends HTMLElement {
           constructor() { super(); this.built = 7; }
           connectedCallback() { events.push('c'); }
         }
         customElements.define('x-bare', Bare);
         var bare = new Bare();",
    )?;
    assert_eq!(window.eval("bare instanceof Bare")?.value, "true");
    assert_eq!(window.eval("bare.localName")?.value, "x-bare");
    assert_eq!(window.eval("bare.built")?.value, "7");
    assert_eq!(window.eval("bare.isConnected")?.value, "false");
    assert_eq!(window.eval("events.length")?.value, "0");
    window.eval("document.body.appendChild(bare);")?;
    assert_eq!(window.eval("events.join(',')")?.value, "c");
    assert_eq!(window.eval("bare.isConnected")?.value, "true");
    Ok(())
}

#[test]
fn connection_callbacks_track_tree_membership() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var trace = [];
         class Traced extends HTMLElement {
           connectedCallback() { trace.push('connect'); }
           disconnectedCallback() { trace.push('disconnect'); }
         }
         customElements.define('x-traced', Traced);
         var traced = document.createElement('x-traced');",
    )?;
    assert_eq!(window.eval("trace.length")?.value, "0");
    window.eval("document.body.appendChild(traced);")?;
    assert_eq!(window.eval("trace.join(',')")?.value, "connect");
    // A move between connected trees still disconnects and reconnects unless
    // the author implements `connectedMoveCallback` (§4.13.2.1).
    window.eval("var holder = document.createElement('div'); holder.appendChild(traced); document.body.appendChild(holder);")?;
    assert_eq!(
        window.eval("trace.join(',')")?.value,
        "connect,disconnect,connect"
    );
    // Removing from a connected parent disconnects; re-inserting connects.
    window.eval("holder.removeChild(traced);")?;
    assert_eq!(
        window.eval("trace.join(',')")?.value,
        "connect,disconnect,connect,disconnect"
    );
    window.eval("holder.appendChild(traced);")?;
    assert_eq!(
        window.eval("trace.join(',')")?.value,
        "connect,disconnect,connect,disconnect,connect"
    );
    window.eval("document.body.removeChild(holder);")?;
    assert_eq!(
        window.eval("trace.join(',')")?.value,
        "connect,disconnect,connect,disconnect,connect,disconnect"
    );
    // Replacing the body's markup disconnects the subtree it contained.
    window.eval("document.body.appendChild(holder); document.body.innerHTML = '';")?;
    assert_eq!(window.eval("trace.slice(-1)[0]")?.value, "disconnect");
    Ok(())
}

#[test]
fn observed_attributes_notify_with_old_and_new_values() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var attrs = [];
         class Observed extends HTMLElement {
           static get observedAttributes() { return ['alpha', 'beta']; }
           attributeChangedCallback(name, oldValue, newValue) {
             attrs.push(name + '|' + oldValue + '|' + newValue);
           }
         }
         customElements.define('x-observed', Observed);
         var observed = document.createElement('x-observed');",
    )?;
    window.eval("observed.setAttribute('alpha', 'one');")?;
    assert_eq!(window.eval("attrs.join(',')")?.value, "alpha|null|one");
    window.eval("observed.setAttribute('alpha', 'two');")?;
    assert_eq!(
        window.eval("attrs.join(',')")?.value,
        "alpha|null|one,alpha|one|two"
    );
    // Unobserved attributes stay silent.
    window.eval("observed.setAttribute('gamma', 'x');")?;
    assert_eq!(window.eval("attrs.length")?.value, "2");
    window.eval("observed.removeAttribute('alpha');")?;
    assert_eq!(
        window.eval("attrs.join(',')")?.value,
        "alpha|null|one,alpha|one|two,alpha|two|null"
    );
    window.eval("observed.id = 'target'; observed.className = 'wide';")?;
    assert_eq!(window.eval("attrs.length")?.value, "3");
    window.eval(
        "class ToggleObserved extends HTMLElement {
           static observedAttributes = ['beta'];
           attributeChangedCallback(n, o, v) { attrs.push(n + '|' + o + '|' + v); }
         }
         customElements.define('x-toggle', ToggleObserved);
         var toggle = document.createElement('x-toggle');",
    )?;
    window.eval("toggle.toggleAttribute('beta', true);")?;
    assert_eq!(window.eval("attrs[3]")?.value, "beta|null|");
    window.eval("toggle.toggleAttribute('beta', false);")?;
    assert_eq!(window.eval("attrs[4]")?.value, "beta||null");
    Ok(())
}

#[test]
fn define_upgrades_connected_elements_and_deferred_detached_ones() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var upgraded = [];
         var connectedBefore = document.createElement('x-late');
         connectedBefore.setAttribute('data-n', '1');
         document.body.appendChild(connectedBefore);
         var detached = document.createElement('x-late');
         detached.setAttribute('data-n', '2');",
    )?;
    // Before the definition both are plain HTMLElements.
    assert_eq!(
        window
            .eval("connectedBefore.constructor === HTMLElement")?
            .value,
        "true"
    );
    window.eval(
        "class Late extends HTMLElement {
           static observedAttributes = ['data-n'];
           constructor() { super(); upgraded.push('ctor:' + this.getAttribute('data-n')); }
           attributeChangedCallback(n, o, v) { upgraded.push(n + ':' + o + ':' + v); }
           connectedCallback() { upgraded.push('connect:' + this.getAttribute('data-n')); }
         }
         customElements.define('x-late', Late);",
    )?;
    // The connected element upgraded during define(): constructor, the
    // pre-construction attribute values, then connectedCallback (§4.13.5).
    assert_eq!(
        window.eval("upgraded.join(',')")?.value,
        "ctor:1,data-n:null:1,connect:1"
    );
    assert_eq!(
        window.eval("connectedBefore instanceof Late")?.value,
        "true"
    );
    // An element not in the document is left un-upgraded until insertion.
    assert_eq!(window.eval("detached instanceof Late")?.value, "false");
    window.eval("document.body.appendChild(detached);")?;
    assert_eq!(
        window.eval("upgraded.join(',')")?.value,
        "ctor:1,data-n:null:1,connect:1,ctor:2,data-n:null:2,connect:2"
    );
    assert_eq!(window.eval("detached instanceof Late")?.value, "true");
    Ok(())
}

#[test]
fn explicit_upgrade_upgrades_a_detached_subtree() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var depth = document.createElement('div');
         var nested = document.createElement('x-nested');
         depth.appendChild(nested);
         var upgradedNested = false;
         class Nested extends HTMLElement {
           constructor() { super(); upgradedNested = true; }
         }
         customElements.define('x-nested', Nested);
         var before = nested instanceof Nested;",
    )?;
    // Detached: define() did not upgrade it.
    assert_eq!(window.eval("before")?.value, "false");
    assert_eq!(window.eval("upgradedNested")?.value, "false");
    window.eval("customElements.upgrade(depth);")?;
    assert_eq!(window.eval("upgradedNested")?.value, "true");
    assert_eq!(window.eval("nested instanceof Nested")?.value, "true");
    assert_eq!(window.eval("nested.isConnected")?.value, "false");
    assert_eq!(
        window
            .eval("var badRoot = 0; try { customElements.upgrade({}); } catch (e) { badRoot = e.constructor.name } badRoot")?
            .value,
        "TypeError"
    );
    // A DocumentFragment root is upgraded through the same algorithm.
    window.eval(
        "var fragment = document.createDocumentFragment();
         var inFragment = document.createElement('x-nested');
         fragment.appendChild(inFragment);
         customElements.upgrade(fragment);",
    )?;
    assert_eq!(window.eval("inFragment instanceof Nested")?.value, "true");
    Ok(())
}

#[test]
fn callback_exceptions_are_reported_not_propagated() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var after = 0;
         class Throwing extends HTMLElement {
           static observedAttributes = ['a'];
           attributeChangedCallback() { throw new Error('attribute boom'); }
           connectedCallback() { throw new Error('connect boom'); }
         }
         customElements.define('x-throwing', Throwing);
         var throwing = document.createElement('x-throwing');
         throwing.setAttribute('a', '1');
         after = throwing.getAttribute('a') === '1';
         document.body.appendChild(throwing);
         after = after && throwing.isConnected;",
    )?;
    // The setAttribute and appendChild operations completed despite the
    // reported exceptions (§4.13.7 report the exception).
    assert_eq!(window.eval("after")?.value, "true");
    Ok(())
}

#[test]
fn inner_html_markup_upgrades_custom_elements() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var made = [];
         class Marked extends HTMLElement {
           constructor() { super(); made.push(this.getAttribute('slot-id')); }
         }
         customElements.define('x-marked', Marked);
         var host = document.createElement('div');
         document.body.appendChild(host);
         host.innerHTML = '<x-marked slot-id=\"a\"></x-marked><x-marked slot-id=\"b\"></x-marked>';",
    )?;
    assert_eq!(window.eval("made.join(',')")?.value, "a,b");
    assert_eq!(
        window
            .eval("host.querySelectorAll('x-marked')[1] instanceof Marked")?
            .value,
        "true"
    );
    Ok(())
}

#[test]
fn when_defined_settles_when_a_definition_arrives() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var settled = null;
         customElements.whenDefined('x-promised').then(function (ctor) { settled = ctor; });
         var before = settled;",
    )?;
    assert_eq!(window.eval("before")?.value, "null");
    window.eval(
        "class Promised extends HTMLElement {}
         customElements.define('x-promised', Promised);",
    )?;
    assert_eq!(window.eval("settled === Promised")?.value, "true");
    // A definition that already exists resolves on the next checkpoint.
    window.eval(
        "var again = null;
         customElements.whenDefined('x-promised').then(function (ctor) { again = ctor; });",
    )?;
    assert_eq!(window.eval("again === Promised")?.value, "true");
    // An invalid name rejects with SyntaxError.
    window.eval(
        "var rejection = null;
         customElements.whenDefined('invalid').then(null, function (e) { rejection = e.name; });",
    )?;
    assert_eq!(window.eval("rejection")?.value, "SyntaxError");
    Ok(())
}

#[test]
fn a_constructor_may_construct_a_different_custom_element() -> TestResult {
    let mut window = window()?;
    window.eval(
        "class Inner extends HTMLElement { constructor() { super(); } }
         customElements.define('x-inner', Inner);
         var outerElement = document.createElement('x-outer');
         document.body.appendChild(outerElement);
         class Outer extends HTMLElement {
           constructor() { super(); this.inner = new Inner(); }
         }
         customElements.define('x-outer', Outer);",
    )?;
    // The upgrade construction stack is per definition, so the nested `new
    // Inner()` creates its own element instead of adopting the outer one.
    assert_eq!(window.eval("outerElement instanceof Outer")?.value, "true");
    assert_eq!(
        window.eval("outerElement.inner instanceof Inner")?.value,
        "true"
    );
    assert_eq!(
        window.eval("outerElement.inner.localName")?.value,
        "x-inner"
    );
    assert_eq!(
        window.eval("outerElement.inner !== outerElement")?.value,
        "true"
    );
    Ok(())
}

#[test]
fn upgrade_failure_is_reported_and_not_retried() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var attempts = 0;
         var failing = document.createElement('x-failing');
         document.body.appendChild(failing);
         class Failing extends HTMLElement {
           constructor() { super(); attempts++; throw new Error('boom'); }
         }
         var defined = false;
         try { customElements.define('x-failing', Failing); defined = true; } catch (e) { defined = e.message; }",
    )?;
    // define() reports the constructor exception instead of propagating it.
    assert_eq!(window.eval("defined")?.value, "true");
    assert_eq!(window.eval("attempts")?.value, "1");
    // The failed upgrade keeps the author prototype but is never retried.
    assert_eq!(window.eval("failing instanceof Failing")?.value, "true");
    window.eval("failing.remove(); document.body.appendChild(failing);")?;
    assert_eq!(window.eval("attempts")?.value, "1");
    Ok(())
}

#[test]
fn nested_mutations_from_callbacks_queue_reactions_in_the_same_pass() -> TestResult {
    let mut window = window()?;
    window.eval(
        "var nestedLog = [];
         class OuterNested extends HTMLElement {
           connectedCallback() {
             nestedLog.push('outer');
             var inner = document.createElement('x-inner-nested');
             document.body.appendChild(inner);
           }
         }
         class InnerNested extends HTMLElement {
           connectedCallback() { nestedLog.push('inner'); }
         }
         customElements.define('x-outer-nested', OuterNested);
         customElements.define('x-inner-nested', InnerNested);
         var outer = document.createElement('x-outer-nested');
         document.body.appendChild(outer);",
    )?;
    assert_eq!(window.eval("nestedLog.join(',')")?.value, "outer,inner");
    Ok(())
}
