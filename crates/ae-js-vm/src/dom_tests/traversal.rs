use super::*;

#[test]
fn dom_tree_walker_traversal_and_node_filter() -> Result<(), VmError> {
    // The walker sweep evaluates ~90 scripts in one realm, and linked
    // bytecode is kept append-only, so this test needs more than the shared
    // small cage.
    let mut realm = Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 128 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 4 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;

    // body > (div#a > (span#a1 > "one", span#a2 > "two"), div#b > p)
    eval(
        &mut realm,
        "var body = document.body;
         function add(parent, name, text) {
           var node = document.createElement(name);
           parent.appendChild(node);
           if (text !== undefined) node.appendChild(document.createTextNode(text));
           return node;
         }
         var a = add(body, 'div');
         var a1 = add(a, 'span', 'one');
         var a2 = add(a, 'span', 'two');
         var b = add(body, 'div');
         var b1 = add(b, 'p');
         function throwsName(fn) {
           try { fn(); return 'no throw'; } catch (e) { return e.name; }
         }
         function collect(walker, step) {
           var names = [], node;
           while ((node = walker[step]())) names.push(node.nodeName);
           return names.join(',');
         }
         function forward(root, show, filter) {
           return collect(document.createTreeWalker(root, show, filter), 'nextNode');
         }",
    )?;

    for source in [
        // Interface surface (WHATWG DOM §6.2, §6.3).
        "typeof TreeWalker === 'function'",
        "typeof NodeFilter === 'function'",
        "NodeFilter.FILTER_ACCEPT === 1",
        "NodeFilter.FILTER_REJECT === 2",
        "NodeFilter.FILTER_SKIP === 3",
        "NodeFilter.SHOW_ALL === 0xFFFFFFFF",
        "NodeFilter.SHOW_ELEMENT === 1",
        "NodeFilter.SHOW_TEXT === 4",
        "NodeFilter.SHOW_CDATA_SECTION === 8",
        "NodeFilter.SHOW_COMMENT === 0x80",
        "NodeFilter.SHOW_DOCUMENT === 0x100",
        "NodeFilter.SHOW_DOCUMENT_FRAGMENT === 0x400",
        "!('prototype' in NodeFilter)",
        "NodeFilter.SHOW_TEXT === 4",
        "TreeWalker.prototype.nextNode.length === 0",
        "document.createTreeWalker.length === 1",
        "Object.prototype.toString.call(document.createTreeWalker(body)) === '[object TreeWalker]'",
        // Defaults: current starts at root, SHOW_ALL, no filter.
        "document.createTreeWalker(body).root === body",
        "document.createTreeWalker(body).currentNode === body",
        "document.createTreeWalker(body).whatToShow === 0xFFFFFFFF",
        "document.createTreeWalker(body).filter === null",
        "document.createTreeWalker(body, undefined).whatToShow === 0xFFFFFFFF",
        "document.createTreeWalker(body, 0, null).filter === null",
        "document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, null).whatToShow === 1",
        // `whatToShow` is an unsigned long: modulo 2^32, not clamped.
        "document.createTreeWalker(body, 4294967296).whatToShow === 0",
        "document.createTreeWalker(body, -1).whatToShow === 0xFFFFFFFF",
        // The filter object is returned by identity.
        "var keep = function () { return 1; }; document.createTreeWalker(body, 0, keep).filter === keep",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // Full pre-order traversal, forward and backward.
    assert_eval(
        &mut realm,
        "forward(body, NodeFilter.SHOW_ALL)",
        "DIV,SPAN,#text,SPAN,#text,DIV,P",
    )?;
    assert_eval(
        &mut realm,
        "forward(body, NodeFilter.SHOW_ELEMENT)",
        "DIV,SPAN,SPAN,DIV,P",
    )?;
    assert_eval(
        &mut realm,
        "forward(body, NodeFilter.SHOW_TEXT)",
        "#text,#text",
    )?;
    assert_eval(
        &mut realm,
        "forward(body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT)",
        "DIV,SPAN,#text,SPAN,#text,DIV,P",
    )?;
    assert_eval(&mut realm, "forward(body, NodeFilter.SHOW_COMMENT)", "")?;
    assert_eval(
        &mut realm,
        "var wf = document.createTreeWalker(body);
         collect(wf, 'nextNode');
         collect(wf, 'previousNode')",
        "DIV,#text,SPAN,#text,SPAN,DIV,BODY",
    )?;

    // FILTER_SKIP descends into the node, FILTER_REJECT prunes the subtree.
    assert_eval(
        &mut realm,
        "var spans = function (node) {
           if (node.nodeName === 'SPAN') return NodeFilter.FILTER_ACCEPT;
           return node.nodeType === 1 ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_REJECT;
         };
         forward(body, NodeFilter.SHOW_ALL, spans)",
        "SPAN,SPAN",
    )?;
    assert_eval(
        &mut realm,
        "var onlyP = function (node) {
           return node.nodeName === 'P' ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
         };
         forward(body, NodeFilter.SHOW_ALL, onlyP)",
        "",
    )?;
    assert_eval(
        &mut realm,
        "forward(body, NodeFilter.SHOW_ELEMENT, {
           acceptNode: function (node) { return node.nodeName === 'P' ? 1 : 3; }
         })",
        "P",
    )?;
    // A filter that skips every node still visits the whole subtree.
    assert_eval(
        &mut realm,
        "document.createTreeWalker(body, 0xFFFFFFFF, function () { return 3; }).nextNode() === null",
        "true",
    )?;
    // The return value is an unsigned short: 1.7 truncates to FILTER_ACCEPT.
    assert_eval(
        &mut realm,
        "document.createTreeWalker(body, 0xFFFFFFFF, function () { return 1.7; }).nextNode() === a",
        "true",
    )?;

    // The whatToShow mask answers before the callback runs.
    assert_eval(
        &mut realm,
        "var calls = 0;
         document.createTreeWalker(body, NodeFilter.SHOW_TEXT, function () { calls++; return 1; }).nextNode();
         calls === 1",
        "true",
    )?;

    // Child and sibling traversal.
    for source in [
        "var we = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we.firstChild() === a",
        "var we2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we2.lastChild() === b",
        "var we3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we3.currentNode = a; we3.nextSibling() === b",
        "var we4 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we4.currentNode = b; we4.previousSibling() === a",
        "document.createTreeWalker(body, 0xFFFFFFFF, spans).firstChild() === a1",
        "document.createTreeWalker(body, 0xFFFFFFFF, spans).lastChild() === a2",
        "document.createTreeWalker(body, 0xFFFFFFFF, onlyP).firstChild() === null",
        "document.createTreeWalker(body, 0xFFFFFFFF, onlyP).lastChild() === null",
        // A rejected sibling prunes its subtree; a skipped one is descended.
        "var wr = document.createTreeWalker(body, 0xFFFFFFFF, onlyP); wr.currentNode = a; wr.nextSibling() === null",
        "var wskip = document.createTreeWalker(body, 0xFFFFFFFF, spans); wskip.currentNode = a1; wskip.nextSibling() === a2",
        // parentNode walks up through accepted ancestors and can answer the root.
        "var wp = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp.currentNode = a1; wp.parentNode() === a",
        "var wp2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp2.currentNode = a; wp2.parentNode() === body",
        "var wp3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp3.currentNode = body; wp3.parentNode() === null",
        "var wp4 = document.createTreeWalker(body, 0xFFFFFFFF, spans); wp4.currentNode = a1.firstChild; wp4.parentNode() === a1",
        "var wp5 = document.createTreeWalker(body, 0xFFFFFFFF, spans); wp5.currentNode = a1; wp5.parentNode() === null",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // `currentNode` is a writable Node attribute with no containment check.
    for source in [
        "var wc = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc.currentNode = a2; wc.nextNode() === b",
        "var wc2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc2.currentNode = a; wc2.currentNode === a",
        "var wc3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc3.currentNode = document; wc3.currentNode === document",
        "var wc4 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc4.currentNode = document; wc4.nextNode() === document.documentElement",
        "var wc5 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc5.currentNode = a; throwsName(function () { wc5.currentNode = 5; }) === 'TypeError' && wc5.currentNode === a",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }

    // The spec `is active` guard throws InvalidStateError on reentrancy.
    assert_eval(
        &mut realm,
        "var reentrant = false;
         var wr2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, function (node) {
           if (node.nodeName === 'SPAN') {
             try { wr2.nextNode(); } catch (e) { reentrant = e.name === 'InvalidStateError'; }
           }
           return NodeFilter.FILTER_ACCEPT;
         });
         wr2.nextNode();
         wr2.nextNode();
         reentrant && wr2.nextNode() === a2",
        "true",
    )?;

    // Brands, constructors, and argument conversion.
    for source in [
        "throwsName(function () { new TreeWalker(); }) === 'TypeError'",
        "throwsName(function () { TreeWalker(); }) === 'TypeError'",
        "throwsName(function () { new NodeFilter(); }) === 'TypeError'",
        "throwsName(function () { TreeWalker.prototype.nextNode.call({}); }) === 'TypeError'",
        "throwsName(function () { TreeWalker.prototype.parentNode.call(document.body); }) === 'TypeError'",
        "throwsName(function () { Document.prototype.createTreeWalker.call(body, body); }) === 'TypeError'",
        "throwsName(function () { document.createTreeWalker(); }) === 'TypeError'",
        "throwsName(function () { document.createTreeWalker({}); }) === 'TypeError'",
        "throwsName(function () { document.createTreeWalker(body, 0, 5); }) === 'TypeError'",
        // A callback interface accepts any object at conversion time; a
        // non-callable `acceptNode` is only reported when a traversal
        // actually filters a node (Web IDL §3.11.3, WHATWG DOM §6).
        "var deferred = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, { acceptNode: 1 });
         throwsName(function () { deferred.nextNode(); }) === 'TypeError'",
        "throwsName(function () { document.createTreeWalker(body, 0xFFFFFFFF, function () { return Symbol(); }).nextNode(); }) === 'TypeError'",
    ] {
        assert_eval(&mut realm, source, "true")?;
    }
    Ok(())
}
#[test]
fn abort_controller_signal_lifecycle_and_event_shape() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var controller = new AbortController();
        var signal = controller.signal;
        var initial = [signal.aborted, signal.reason === undefined,
          controller.signal === signal, signal.onabort === null].join(',');
        var seen = [];
        signal.addEventListener('abort', function (event) {
          seen.push([
            this === signal,
            event.type,
            event.target === signal,
            event.currentTarget === signal,
            event.eventPhase,
            event.isTrusted,
            signal.aborted,
            signal.reason === reason,
            event instanceof Event,
            event instanceof CustomEvent,
          ].join(','));
        });
        var reason = { code: 'stop' };
        // A script-dispatched `abort` event runs listeners but does not set
        // the aborted flag: only the abort steps do.
        var manual = 0;
        signal.addEventListener('abort', function () { manual++; });
        signal.dispatchEvent(new Event('abort'));
        var manualState = [manual, signal.aborted].join(',');
        controller.abort(reason);
        var after = [signal.aborted, signal.reason === reason, seen.length].join(',');
        // A second abort keeps the first reason and does not dispatch again.
        controller.abort({ code: 'ignored' });
        var repeated = [signal.reason === reason, seen.length].join(',');
        var manualAfter = [manual, signal.aborted].join(',');
        ",
    )?;
    assert_eval(&mut realm, "initial", "false,true,true,true")?;
    assert_eval(&mut realm, "manualState", "1,false")?;
    // One record from the script dispatch, one from the real abort.
    assert_eval(&mut realm, "after", "true,true,2")?;
    assert_eval(
        &mut realm,
        "seen[0]",
        "true,abort,true,true,2,false,false,false,true,false",
    )?;
    assert_eval(
        &mut realm,
        "seen[1]",
        "true,abort,true,true,2,true,true,true,true,false",
    )?;
    assert_eval(&mut realm, "manualAfter", "2,true")?;
    assert_eval(&mut realm, "repeated", "true,2")?;
    Ok(())
}
#[test]
fn abort_default_reason_and_throw_if_aborted() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var controller = new AbortController();
        var signal = controller.signal;
        var before = 'passed';
        try { signal.throwIfAborted(); } catch (error) { before = 'threw'; }
        controller.abort();
        var reason = signal.reason;
        var name = reason.name;
        var message = reason.message;
        var thrown = false;
        try { signal.throwIfAborted(); } catch (error) { thrown = error === reason; }
        var explicit = AbortSignal.abort('explicit');
        var defaulted = AbortSignal.abort();
        [before, name, message, thrown, explicit.aborted, explicit.reason,
          defaulted.reason.name].join('|')
        ",
    )?;
    assert_eval(
        &mut realm,
        "[before, name, message, thrown, explicit.aborted, explicit.reason, defaulted.reason.name].join('|')",
        "passed|AbortError|signal is aborted without reason|true|true|explicit|AbortError",
    )?;
    Ok(())
}
#[test]
fn abort_onabort_once_removal_and_dispatch_event() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var controller = new AbortController();
        var signal = controller.signal;
        var log = [];
        var handler = function () { log.push('handler'); };
        var removed = function () { log.push('removed'); };
        signal.onabort = handler;
        var getterMatches = signal.onabort === handler;
        signal.addEventListener('abort', removed);
        signal.removeEventListener('abort', removed);
        signal.addEventListener('abort', function () { log.push('kept'); });
        signal.addEventListener('abort', function () { log.push('once'); }, { once: true });
        var duplicateCount = 0;
        var duplicate = function () { duplicateCount++; };
        signal.addEventListener('abort', duplicate);
        signal.addEventListener('abort', duplicate);
        controller.abort();
        controller.abort();

        var cleared = new AbortController();
        var clearedLog = [];
        cleared.signal.onabort = function () { clearedLog.push('first'); };
        cleared.signal.onabort = null;
        cleared.abort();

        // Assigning a non-callable clears the attribute instead of throwing.
        var nonCallable = new AbortController();
        var nonCallableLog = [];
        nonCallable.signal.onabort = function () { nonCallableLog.push('kept'); };
        nonCallable.signal.onabort = 5;
        var clearedValue = nonCallable.signal.onabort === null;
        nonCallable.abort();

        // A handler object runs through `handleEvent`.
        var handlerObject = new AbortController();
        var objectLog = [];
        handlerObject.signal.onabort = {
          handleEvent: function (event) { objectLog.push(event.type); },
        };
        handlerObject.abort();

        // `stopPropagation` does not suppress the remaining at-target
        // listeners; `stopImmediatePropagation` does.
        var stopLog = [];
        signal.addEventListener('stop', function (event) {
          stopLog.push('first');
          event.stopPropagation();
        });
        signal.addEventListener('stop', function () { stopLog.push('second'); });
        signal.dispatchEvent(new Event('stop'));
        var stopPropagationResult = stopLog.join(',');

        var immediateLog = [];
        signal.addEventListener('immediate', function (event) {
          immediateLog.push('first');
          event.stopImmediatePropagation();
        });
        signal.addEventListener('immediate', function () { immediateLog.push('second'); });
        signal.dispatchEvent(new Event('immediate'));
        var immediateResult = immediateLog.join(',');

        var custom = new Event('custom');
        var customSeen = 0;
        signal.addEventListener('custom', function () { customSeen++; });
        var dispatched = signal.dispatchEvent(custom);

        var reentrant = 'none';
        var looping = new Event('loop');
        signal.addEventListener('loop', function () {
          try { signal.dispatchEvent(looping); } catch (error) { reentrant = error.name; }
        });
        signal.dispatchEvent(looping);
        ",
    )?;
    assert_eval(&mut realm, "getterMatches", "true")?;
    assert_eval(&mut realm, "log.join(',')", "handler,kept,once")?;
    assert_eval(&mut realm, "duplicateCount", "1")?;
    assert_eval(&mut realm, "clearedLog.length", "0")?;
    assert_eval(&mut realm, "clearedValue", "true")?;
    assert_eval(&mut realm, "nonCallableLog.length", "0")?;
    assert_eval(&mut realm, "objectLog.join(',')", "abort")?;
    assert_eval(&mut realm, "stopPropagationResult", "first,second")?;
    assert_eval(&mut realm, "immediateResult", "first")?;
    assert_eval(&mut realm, "customSeen", "1")?;
    assert_eval(&mut realm, "dispatched", "true")?;
    assert_eval(&mut realm, "custom.target === signal", "true")?;
    assert_eval(&mut realm, "custom.currentTarget === null", "true")?;
    assert_eval(&mut realm, "reentrant", "InvalidStateError")?;
    Ok(())
}
#[test]
fn abort_dependents_timeout_option_signal_and_dom_exception() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        // Dependent signals fire after the source in creation order, even
        // when one of them is a flattened intermediate `any`.
        var source = new AbortController();
        var dependents = [
          AbortSignal.any([source.signal]),
          AbortSignal.any([source.signal]),
          AbortSignal.any([source.signal]),
        ];
        dependents.push(AbortSignal.any([dependents[0]]));
        var order = '';
        [source.signal].concat(dependents).forEach(function (signal, index) {
          signal.addEventListener('abort', function () { order += index; });
        });
        var observed = '';
        source.signal.addEventListener('abort', function () {
          observed = [source.signal.aborted, dependents[0].aborted,
            dependents[1].aborted, dependents[2].aborted,
            dependents[3].aborted].join(',');
        });
        source.abort('reason one');
        var dependentsShareReason = dependents.every(function (signal) {
          return signal.reason === 'reason one';
        });

        // `AbortSignal.timeout` schedules on the realm clock and defaults
        // its reason to a fresh TimeoutError DOMException.
        var timed = AbortSignal.timeout(5);
        var timeoutBefore = timed.aborted;
        var timeoutName = '';
        var timeoutSame = false;
        timed.onabort = function () {
          timeoutName = timed.reason.name;
          timeoutSame = timed.reason instanceof DOMException;
        };

        // The `signal` listener option removes a listener when the option
        // signal aborts; an aborted option never installs it.
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        var option = new AbortController();
        var watched = new AbortController();
        var watchedCalls = 0;
        watched.signal.addEventListener('abort', function () { watchedCalls++; },
          { signal: option.signal });
        option.abort();
        watched.abort();
        var alreadyAborted = new AbortController();
        var lateCalls = 0;
        alreadyAborted.signal.addEventListener('abort', function () { lateCalls++; },
          { signal: AbortSignal.abort() });
        alreadyAborted.abort();
        var kept = new AbortController();
        var keptSource = new AbortController();
        var keptCalls = 0;
        kept.signal.addEventListener('abort', function () { keptCalls++; },
          { signal: keptSource.signal });
        kept.abort();
        // The abort algorithm runs before the event, so a listener that
        // watches its own signal is removed before it could fire.
        var selfWatch = new AbortController();
        var selfCalls = 0;
        selfWatch.signal.addEventListener('abort', function () { selfCalls++; },
          { signal: selfWatch.signal });
        selfWatch.abort();
        var optionTypeError = throwsType(function () {
          new AbortController().signal.addEventListener('abort', function () {}, { signal: 5 });
        });

        // The DOMException interface object, its prototype chain, slots,
        // legacy code, and legacy constants.
        var exception = new DOMException('boom', 'AbortError');
        var defaults = new DOMException();
        var exceptionShape = [
          exception instanceof DOMException,
          exception instanceof Error,
          Object.getPrototypeOf(DOMException.prototype) === Error.prototype,
          Object.prototype.toString.call(exception) === '[object DOMException]',
          exception.constructor === DOMException,
          exception.name,
          exception.message,
          exception.code,
          defaults.name,
          defaults.message,
          defaults.code,
          String(exception),
          DOMException.ABORT_ERR,
          DOMException.prototype.ABORT_ERR,
          DOMException.DATA_CLONE_ERR,
        ].join('|');
        var exceptionBrand = throwsType(function () {
          Object.getOwnPropertyDescriptor(DOMException.prototype, 'name').get.call({});
        });
        ",
    )?;
    assert_eval(&mut realm, "order", "01234")?;
    assert_eval(&mut realm, "observed", "true,true,true,true,true")?;
    assert_eval(&mut realm, "dependentsShareReason", "true")?;
    assert_eval(&mut realm, "timeoutBefore", "false")?;
    assert_eq!(realm.next_timer_deadline()?, Some(5));
    assert_eq!(realm.run_due_timers(5)?.fired, 1);
    assert_eval(&mut realm, "timed.aborted", "true")?;
    assert_eval(&mut realm, "timeoutName", "TimeoutError")?;
    assert_eval(&mut realm, "timeoutSame", "true")?;
    assert_eval(&mut realm, "watchedCalls", "0")?;
    assert_eval(&mut realm, "lateCalls", "0")?;
    assert_eval(&mut realm, "keptCalls", "1")?;
    assert_eval(&mut realm, "selfCalls", "0")?;
    assert_eval(&mut realm, "optionTypeError", "true")?;
    assert_eval(
        &mut realm,
        "exceptionShape",
        "true|true|true|true|true|AbortError|boom|20|Error||0|AbortError: boom|20|20|25",
    )?;
    assert_eval(&mut realm, "exceptionBrand", "true")?;
    assert_eval(
        &mut realm,
        "Object.getOwnPropertyDescriptor(DOMException.prototype, 'code').get.name",
        "get code",
    )?;
    Ok(())
}
#[test]
fn abort_signal_any_composes_sources() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        var first = new AbortController();
        var second = new AbortController();
        var any = AbortSignal.any([first.signal, second.signal]);
        var log = [];
        any.addEventListener('abort', function (event) {
          log.push(event.target === any);
          log.push(any.reason);
        });
        first.abort('primary');
        var composed = [any.aborted, any.reason === 'primary', log.join(':')].join('|');
        // The composed signal is already aborted, so a later source is inert.
        second.abort('late');
        var stable = [any.reason === 'primary', log.length === 2].join(',');

        var empty = AbortSignal.any([]);
        var pre = AbortSignal.abort('pre');
        var derived = AbortSignal.any([pre]);
        var shortCircuit = [derived.aborted, derived.reason].join(',');
        var rejected = false;
        try { AbortSignal.any([{}]); } catch (error) { rejected = error instanceof TypeError; }
        [composed, stable, empty.aborted, shortCircuit, rejected].join('#')
        ",
    )?;
    assert_eval(
        &mut realm,
        "[composed, stable, empty.aborted, shortCircuit, rejected].join('#')",
        "true|true|true:primary#true,true#false#true,pre#true",
    )?;
    Ok(())
}
#[test]
fn abort_signal_shape_brand_and_interface_objects() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        r"
        function throwsType(fn) {
          try { fn(); return false; } catch (error) { return error instanceof TypeError; }
        }
        var signal = new AbortController().signal;
        var shapes = [
          Object.getPrototypeOf(signal) === AbortSignal.prototype,
          signal.constructor === AbortSignal,
          Object.prototype.toString.call(signal) === '[object AbortSignal]',
          Object.prototype.toString.call(new AbortController()) === '[object AbortController]',
          typeof AbortSignal.abort === 'function',
          typeof AbortSignal.any === 'function',
          typeof AbortSignal.timeout === 'function',
          AbortController.length === 0,
          AbortSignal.abort.length === 0,
          AbortSignal.any.length === 1,
          AbortSignal.timeout.length === 1,
          signal.addEventListener.length === 2,
          signal.removeEventListener.length === 2,
          signal.dispatchEvent.length === 1,
          signal.throwIfAborted.length === 0,
          signal.aborted === false && signal.reason === undefined,
        ].join(',');
        var illegal = throwsType(function () { AbortSignal(); })
          && throwsType(function () { new AbortSignal(); })
          && throwsType(function () { AbortController(); });
        var reasonGetter = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'reason').get;
        var signalGetter = Object.getOwnPropertyDescriptor(AbortController.prototype, 'signal').get;
        var branded = throwsType(function () { reasonGetter.call({}); })
          && throwsType(function () { signalGetter.call({}); })
          && throwsType(function () { AbortController.prototype.abort.call(Object.create(AbortController.prototype)); });
        shapes + '|' + illegal + '|' + branded
        ",
    )?;
    assert_eval(
        &mut realm,
        "shapes + '|' + illegal + '|' + branded",
        "true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true|true|true",
    )?;
    Ok(())
}
#[test]
fn abort_listeners_and_reasons_survive_major_collection() -> Result<(), VmError> {
    let mut realm = realm()?;
    let mut dom = TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    eval(
        &mut realm,
        "var controller = new AbortController();
         var calls = 0;
         var reasonObject = { tag: 'gc' };
         controller.signal.addEventListener('abort', function () { calls++; });
         controller.signal.onabort = function () { calls += 10; };",
    )?;
    realm.collect_major()?;
    eval(&mut realm, "controller.abort(reasonObject);")?;
    assert_eval(&mut realm, "calls", "11")?;
    assert_eval(
        &mut realm,
        "controller.signal.reason === reasonObject",
        "true",
    )?;
    assert_eval(
        &mut realm,
        "Object.getPrototypeOf(controller.signal) === AbortSignal.prototype",
        "true",
    )?;
    Ok(())
}
/// Spec: Resize Observer 1 §3.4 — once initial observations have been
/// delivered, subsequent rendering updates with an unchanged
/// `DomHost::layout_revision()` skip observer sampling completely until
/// layout revision advances or a new target is observed.
#[test]
fn layout_observers_skip_idle_ticks_when_layout_revision_is_unchanged() -> Result<(), VmError> {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };

    let rev = Arc::new(AtomicU64::new(1));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut dom = TestDom::new();
    dom.layout_rev = Some(Arc::clone(&rev));
    dom.metrics_calls = Some(Arc::clone(&calls));
    let mut realm = Realm::with_config(crate::test_config())?;
    realm.install_dom(Box::new(dom))?;
    realm.eval(
        "var html = document.createElement('html');
         var body = document.createElement('body');
         var el = document.createElement('div');
         html.appendChild(body);
         body.appendChild(el);
         document.appendChild(html);
         window.__hits = 0;
         var ro = new ResizeObserver(function () { window.__hits++; });
         ro.observe(el);",
    )?;
    let after_initial = calls.load(Ordering::Relaxed);
    assert!(after_initial >= 1, "initial observe must sample layout");
    for step in 1..=10 {
        realm.run_rendering_update(f64::from(step) * 16.0)?;
    }
    assert_eq!(
        calls.load(Ordering::Relaxed),
        after_initial,
        "idle ticks with unchanged layout_revision must not re-sample observers"
    );
    rev.store(2, Ordering::Relaxed);
    realm.run_rendering_update(200.0)?;
    assert!(
        calls.load(Ordering::Relaxed) > after_initial,
        "advancing layout_revision must re-sample observers"
    );
    Ok(())
}
