use super::{Realm, VmError, test_config};

fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}

#[test]
fn eval_var_bindings_are_deletable() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        realm
            .eval(
                "var initial;
             (function() { eval('initial = x; delete x; var x;'); }());
             typeof initial"
            )?
            .value,
        "undefined"
    );
    assert_eq!(
        realm
            .eval(
                "var kept;
             (function() { eval('kept = f; delete f; function f() {}'); }());
             typeof kept"
            )?
            .value,
        "function"
    );
    // Deleting the eval-created binding makes later resolution fail.
    assert_eq!(
        realm.eval(
            "var gone = false;
             (function() {
               eval('var z; delete z; try { z; } catch (e) { gone = e instanceof ReferenceError; }');
             }());
             gone"
        )?
        .value,
        "true"
    );
    // Ordinary function locals are not deletable.
    assert_eq!(
        realm
            .eval(
                "var local;
             (function() { var w = 1; local = delete w; return w; }());
             local"
            )?
            .value,
        "false"
    );
    Ok(())
}

#[test]
fn destructuring_resolves_the_target_before_the_property_read() -> Result<(), VmError> {
    let mut realm = realm()?;
    // `SingleNameBinding` resolves the binding, then GetV, then the
    // initializer — observable through a `with` proxy (ECMA-262 §14.3.3.7).
    assert_eq!(
        realm.eval(
            "var log = [];
             var key = { toString: function() { log.push('key'); return 'p'; } };
             var source = { get p() { log.push('get'); } };
             var zero = 0;
             var env = new Proxy({}, { has: function(t, pk) { log.push('has:' + pk); return false; } });
             var target;
             with (env) { var { [key]: target = zero } = source; }
             var first = log.indexOf('has:target');
             var read = log.indexOf('get');
             (first >= 0 && first < read
               && log.filter(function(entry) { return entry === 'has:target'; }).length === 1
               && log[log.length - 1] === 'has:zero')"
        )?
        .value,
        "true"
    );
    Ok(())
}

#[test]
fn strict_assignment_keeps_the_unresolvable_reference() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The reference is unresolvable when the left-hand side evaluates, so
    // PutValue throws even though the right-hand side creates the global
    // property first (ECMA-262 §6.2.5.6 step 2).
    assert_eq!(
        realm
            .eval(
                "'use strict';
             var threw = false;
             try { undeclaredTarget = (globalThis.undeclaredTarget = 5); }
             catch (e) { threw = e instanceof ReferenceError; }
             threw + ',' + globalThis.undeclaredTarget"
            )?
            .value,
        "true,5"
    );
    Ok(())
}
