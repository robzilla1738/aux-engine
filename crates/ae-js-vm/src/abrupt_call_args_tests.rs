//! An abrupt completion between `ArgMark` and the call that drains it must
//! not leak the pushed arguments: a leaked value used to surface as an extra
//! leading argument of the next call's argument list (ECMA-262 §13.3.6.1 —
//! only the arguments the call evaluated are passed).

use super::{Realm, VmError, test_config};

fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}

fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}

#[test]
fn unresolved_callee_in_try_does_not_leak_its_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    // `nope` is unresolvable, so the ReferenceError strikes after "arg" was
    // pushed. The caught throw must drop it: `id` receives exactly one
    // argument.
    assert_eq!(
        eval(
            &mut realm,
            r#"function f() { try { nope("arg"); } catch (_) {} return "DIRECT"; }
               function id(x) { return x; }
               id(f());"#
        )?,
        "DIRECT"
    );
    // The same function evaluated directly.
    assert_eq!(eval(&mut realm, "f();")?, "DIRECT");
    // And the argument count itself.
    assert_eq!(
        eval(
            &mut realm,
            r#"function count() { return arguments.length; }
               function g() { try { nope("a", "b", "c"); } catch (_) {} return "x"; }
               count(g());"#
        )?,
        "1"
    );
    Ok(())
}

#[test]
fn throwing_argument_expression_does_not_leak_earlier_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Here the callee resolves; the throw strikes while the second argument
    // evaluates, after "a" was pushed.
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function f() { try { id("a", nope()); } catch (_) {} return id("fin"); }
               f();"#
        )?,
        "fin"
    );
    Ok(())
}

#[test]
fn nested_call_arguments_unwind_together() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Three open argument regions when the throw strikes; all must close.
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function f() {
                 try { id(id("x", id("y", nope("z")))); } catch (_) {}
                 return id("clean");
               }
               id(f());"#
        )?,
        "clean"
    );
    Ok(())
}

#[test]
fn finally_entry_restores_argument_state() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The finally body runs calls of its own while the outer region's leaked
    // push is being discarded, and the rethrown error is caught outside.
    assert_eq!(
        eval(
            &mut realm,
            r#"var log = "";
               function id(x) { return x; }
               function f() {
                 try {
                   try { nope("leak"); } finally { log += id("F"); }
                 } catch (_) { log += "C"; }
                 return id("done");
               }
               id(f()) + ":" + log;"#
        )?,
        "done:FC"
    );
    Ok(())
}

#[test]
fn throw_crossing_frames_drops_the_callee_frames_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The inner function throws mid-argument-list and its frame pops; the
    // caller catches. Neither the popped frame's push nor the caller's own
    // open region may leak.
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function inner() { id("inner-leak", nope()); }
               function f() {
                 try { id("outer-leak", inner()); } catch (_) {}
                 return id("ok");
               }
               id(f());"#
        )?,
        "ok"
    );
    Ok(())
}

#[test]
fn generator_catch_discards_leaked_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function* gen() {
                 try { nope("leak"); } catch (_) {}
                 yield id("v");
                 return id("r");
               }
               var it = gen();
               id(it.next().value) + ":" + id(it.next().value);"#
        )?,
        "v:r"
    );
    Ok(())
}

#[test]
fn generator_suspension_inside_an_argument_list_still_unwinds_cleanly() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The frame suspends with an open argument region (mid `id(...)`), the
    // try record crosses the continuation, and the throw strikes after
    // resumption. The restored record must drop the leaked "a" and the
    // resumed value.
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function* gen() {
                 try { id("a", yield "q", nope()); } catch (_) {}
                 return id("fin");
               }
               var it = gen();
               id(it.next().value) + ":" + id(it.next("resumed").value);"#
        )?,
        "q:fin"
    );
    Ok(())
}

#[test]
fn async_function_catch_discards_leaked_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        r#"var out = "pending";
           function id(x) { return x; }
           async function af() {
             try { id("a", nope()); } catch (_) {}
             await 0;
             try { nope("b"); } catch (_) {}
             return id("async-done");
           }
           af().then(function (v) { out = id(v); });"#,
    )?;
    assert_eq!(eval(&mut realm, "out;")?, "async-done");
    Ok(())
}

#[test]
fn async_rejection_mid_argument_list_does_not_leak() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The throw escapes the async body: the frame pops by rejecting its
    // promise, and the pending "a" goes with it.
    eval(
        &mut realm,
        r#"var out = "pending";
           function id(x) { return x; }
           async function af() { id("a", nope()); }
           af().catch(function (e) { out = id(e instanceof ReferenceError ? "rejected" : "wrong"); });"#,
    )?;
    assert_eq!(eval(&mut realm, "out;")?, "rejected");
    Ok(())
}

#[test]
fn break_out_of_a_catch_block_keeps_argument_state_clean() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        eval(
            &mut realm,
            r#"function id(x) { return x; }
               function f() {
                 for (;;) {
                   try { nope("leak"); } catch (_) { break; }
                 }
                 return id("after-break");
               }
               id(f());"#
        )?,
        "after-break"
    );
    Ok(())
}
