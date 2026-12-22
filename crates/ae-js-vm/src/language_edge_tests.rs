use super::{Realm, VmError, test_config};

fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}

fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}

/// A roomier cage for the cross-realm tests: `$262.createRealm` bootstraps
/// a complete second intrinsic graph, which the narrow shared test cage
/// cannot hold.
fn cross_realm() -> Result<Realm, VmError> {
    let mut realm = Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 512 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 8 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    realm.install_test262_host()?;
    Ok(realm)
}

#[test]
fn new_target_is_rejected_outside_a_function_body() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert!(realm.eval("new.target;").is_err());
    assert!(realm.eval("() => new.target;").is_err());
    // A function body, an arrow inside one, and class initializers all
    // supply the binding (evaluating to undefined without `new`).
    assert_eq!(
        realm
            .eval("function f() { return (() => new.target)(); } typeof f()")?
            .value,
        "undefined"
    );
    assert_eq!(
        realm.eval("class C { x = new.target } new C().x")?.value,
        "undefined"
    );
    assert_eq!(
        realm
            .eval("class D { static { globalThis.t = new.target } } new D(); typeof t")?
            .value,
        "undefined"
    );
    Ok(())
}

#[test]
fn string_relational_order_uses_utf16_code_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    // U+10000 encodes as D800 DC00, so it sorts before U+FFFF.
    assert_eq!(realm.eval(r#""\u{10000}" >= "\uFFFF""#)?.value, "false");
    assert_eq!(realm.eval(r#""\u{10000}" < "\uFFFF""#)?.value, "true");
    Ok(())
}

#[test]
fn script_and_eval_global_binding_attributes() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Classic script declarations are non-configurable data properties.
    assert_eq!(
        realm
            .eval("var scriptVar; Object.getOwnPropertyDescriptor(globalThis, 'scriptVar').configurable")?
            .value,
        "false"
    );
    // Eval-instantiated globals are configurable.
    assert_eq!(
        realm
            .eval("eval('var evalVar;'); Object.getOwnPropertyDescriptor(globalThis, 'evalVar').configurable")?
            .value,
        "true"
    );
    Ok(())
}

#[test]
fn cross_realm_regexp_prototype_brand_is_realm_relative() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    let value = realm
        .eval(
            "var other = $262.createRealm().global;
             var get = Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get;
             var otherGet = Object.getOwnPropertyDescriptor(other.RegExp.prototype, 'global').get;
             var own = false;
             var foreignGetter = false;
             try { get.call(other.RegExp.prototype); } catch (e) { own = e instanceof TypeError; }
             try { otherGet.call(RegExp.prototype); }
             catch (e) { foreignGetter = e instanceof other.TypeError; }
             [own, foreignGetter, other.RegExp.prototype.source,
              String(get.call(RegExp.prototype))].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,(?:),undefined");
    Ok(())
}

#[test]
fn cross_realm_eval_installs_the_callee_realm_intrinsics() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    // Object literals, arrays, and dynamic functions created by another
    // realm's eval chain through that realm's intrinsics.
    let value = realm
        .eval(
            "var other = $262.createRealm().global;
             var gen = other.eval('(function* () {})');
             var array = other.eval('[]');
             [
               array instanceof other.Array,
               other.eval('({})') instanceof other.Object,
               Object.getPrototypeOf(gen) === Object.getPrototypeOf(other.eval('(function* () {})'))
             ].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true");
    Ok(())
}

#[test]
fn cross_realm_function_constructor_uses_new_target_realm_prototype() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    let value = realm
        .eval(
            "var a = $262.createRealm().global;
             a.calls = 0;
             var b = $262.createRealm().global;
             var newTarget = new b.Function();
             newTarget.prototype = null;
             var fn = Reflect.construct(a.Function, ['calls += 1;'], newTarget);
             new fn();
             [
               Object.getPrototypeOf(fn) === b.Function.prototype,
               Object.getPrototypeOf(fn.prototype) === a.Object.prototype,
               a.calls
             ].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,1");
    Ok(())
}

#[test]
fn immutable_buffer_typed_array_elements_are_frozen() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm
        .eval(
            "var ta = new Uint8Array(new ArrayBuffer(4).transferToImmutable());
             var desc = Object.getOwnPropertyDescriptor(ta, '0');
             [
               desc.writable,
               desc.configurable,
               desc.enumerable,
               Reflect.set(ta, '0', 1),
               ta[0]
             ].join(',')",
        )?
        .value;
    assert_eq!(value, "false,false,true,false,0");
    Ok(())
}

#[test]
fn typed_array_from_rejects_immutable_result_before_source_reads() -> Result<(), VmError> {
    let mut realm = realm()?;
    // TypedArrayCreateFromConstructor runs with accessMode ~write~: the
    // array-like source's length is read and the destination constructed,
    // but the immutable backing rejects before any element is visited
    // (immutable-arraybuffer revision of §23.2.2.1).
    let value = realm
        .eval(
            "var calls = [];
             var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
             var ctor = function(len) { calls.push('construct(' + len + ')'); return target; };
             var source = {
               get length() { calls.push('length'); return 1; },
               get 0() { calls.push('get 0'); return 8; }
             };
             var threw = false;
             try { Uint8Array.from.call(ctor, source); }
             catch (e) { threw = e instanceof TypeError; }
             [threw, calls.join('|')].join(',')",
        )?
        .value;
    assert_eq!(value, "true,length|construct(1)");
    // The iterable path drains the iterator completely, then constructs.
    let value = realm
        .eval(
            "var calls = [];
             var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
             var ctor = function(len) { calls.push('construct(' + len + ')'); return target; };
             var source = {};
             source[Symbol.iterator] = function() {
               var step = 0;
               return {
                 next() {
                   step += 1;
                   return step > 1 ? {done: true} : {done: false, value: 4};
                 }
               };
             };
             var threw = false;
             try { Uint8Array.from.call(ctor, source); }
             catch (e) { threw = e instanceof TypeError; }
             [threw, calls.join('|')].join(',')",
        )?
        .value;
    assert_eq!(value, "true,construct(1)");
    Ok(())
}

#[test]
fn typed_array_of_rejects_immutable_result_before_value_coercion() -> Result<(), VmError> {
    let mut realm = realm()?;
    // `%TypedArray%.of` creates the destination before coercing any
    // element, so the immutable rejection precedes `valueOf`
    // (immutable-arraybuffer §23.2.2.2 step 4).
    let value = realm
        .eval(
            "var target = new Int16Array(new ArrayBuffer(4).transferToImmutable());
             var coerced = false;
             var item = { valueOf() { coerced = true; return 1; } };
             var threw = false;
             try { Int16Array.of.call(function(len) { return target; }, item); }
             catch (e) { threw = e instanceof TypeError; }
             [threw, coerced].join(',')",
        )?
        .value;
    assert_eq!(value, "true,false");
    Ok(())
}

#[test]
fn typed_array_map_rejects_immutable_species_result_before_callback() -> Result<(), VmError> {
    let mut realm = realm()?;
    // TypedArraySpeciesCreate validates its result for write access before
    // the first callback runs (§23.2.3.22 step 5).
    let value = realm
        .eval(
            "var receiver = new Uint8Array([1, 2]);
             var custom = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
             receiver.constructor = {};
             receiver.constructor[Symbol.species] = function(len) { return custom; };
             var visited = false;
             var threw = false;
             try { receiver.map(function() { visited = true; return 0; }); }
             catch (e) { threw = e instanceof TypeError; }
             [threw, visited].join(',')",
        )?
        .value;
    assert_eq!(value, "true,false");
    Ok(())
}

#[test]
fn typed_array_reverse_rejects_immutable_backing() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ValidateTypedArray's write gate applies even when the reversal would
    // move no element (§23.2.3.24 step 2).
    let value = realm
        .eval(
            "var threw = false;
             try { new Uint8Array(new ArrayBuffer(0).transferToImmutable()).reverse(); }
             catch (e) { threw = e instanceof TypeError; }
             threw",
        )?
        .value;
    assert_eq!(value, "true");
    Ok(())
}

#[test]
fn uint8array_set_from_encoded_rejects_immutable_backing() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ValidateUint8Array runs with accessMode ~write~ ahead of the string
    // check, so even an empty input throws and no byte is written.
    let value = realm
        .eval(
            "var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
             var results = [];
             for (var input of ['00', '']) {
               var threw = false;
               try { target.setFromHex(input); }
               catch (e) { threw = e instanceof TypeError; }
               results.push(threw);
             }
             var base64Threw = false;
             try { target.setFromBase64('AA=='); }
             catch (e) { base64Threw = e instanceof TypeError; }
             results.push(base64Threw, target[0], target[1]);
             results.join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,0,0");
    Ok(())
}

#[test]
fn typed_array_constructor_treats_null_iterator_as_array_like() -> Result<(), VmError> {
    let mut realm = realm()?;
    // GetMethod collapses a null `@@iterator` into undefined, so the
    // argument is consumed through its `length` and indices.
    let value = realm
        .eval(
            "var source = { length: 2, 0: 1, 1: 2 };
             source[Symbol.iterator] = null;
             var ta = new Uint8Array(source);
             [ta.length, ta[0], ta[1]].join(',')",
        )?
        .value;
    assert_eq!(value, "2,1,2");
    Ok(())
}

#[test]
fn typed_array_iteration_captures_next_once() -> Result<(), VmError> {
    let mut realm = realm()?;
    // GetIterator reads the `next` method a single time; re-reading it per
    // step would restart a getter-backed iterator forever.
    let value = realm
        .eval(
            "var reads = 0;
             var source = {};
             source[Symbol.iterator] = function() {
               var step = 0;
               return {
                 get next() {
                   reads += 1;
                   return function() {
                     step += 1;
                     return step > 3 ? {done: true} : {done: false, value: step};
                   };
                 }
               };
             };
             var ta = new Uint8Array(source);
             [reads, ta.length, ta[0], ta[2]].join(',')",
        )?
        .value;
    assert_eq!(value, "1,3,1,3");
    Ok(())
}

#[test]
fn cross_realm_call_binds_this_in_the_callee_realm() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    // OrdinaryCallBindThis: a non-strict cross-realm function binds the
    // callee realm's global for a nullish `this` and boxes primitives with
    // the callee realm's wrapper prototypes.
    let value = realm
        .eval(
            "var other = $262.createRealm().global;
             var fn = new other.Function('return this;');
             var boxed = fn.call(true);
             [fn() === other, fn.call(null) === other, boxed instanceof other.Boolean,
              boxed.constructor === other.Boolean].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true");
    Ok(())
}

#[test]
fn cross_realm_bigint_wrapper_serializes_through_its_own_realm() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    let value = realm
        .eval(
            "var other = $262.createRealm().global;
             var wrapped = other.Object(other.BigInt(7));
             var threw = false;
             try { JSON.stringify(wrapped); } catch (e) { threw = e instanceof TypeError; }
             other.BigInt.prototype.toJSON = function () { return this.toString(); };
             [threw, JSON.stringify(wrapped)].join(',')",
        )?
        .value;
    assert_eq!(value, "true,\"7\"");
    Ok(())
}

#[test]
fn cross_realm_error_stack_setter_brands_its_type_error() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    // The stack setter's recursion guard is the same function object, not
    // its native id: another realm's setter runs and brands the TypeError
    // with its own realm, while this realm's own accessor throws here.
    let value = realm
        .eval(
            "var setA = Object.getOwnPropertyDescriptor(Error.prototype, 'stack').set;
             var other = $262.createRealm().global;
             var errB = new other.Error('m');
             setA.call(errB, 'sentinel');
             var installed = Object.prototype.hasOwnProperty.call(errB, 'stack') && errB.stack === 'sentinel';
             var threwB = false;
             try { setA.call(other.Error.prototype, 'x'); } catch (e) { threwB = e instanceof other.TypeError; }
             var threwA = false;
             try { setA.call(Error.prototype, 'x'); } catch (e) { threwA = e instanceof TypeError; }
             [installed, threwB, threwA].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true");
    Ok(())
}

#[test]
fn eval_declarations_are_checked_before_any_binding_is_created() -> Result<(), VmError> {
    let mut realm = realm()?;
    // An existing non-configurable, non-enumerable data property is not a
    // declarable global function, and no earlier declaration is created.
    let result = realm.eval(
        "Object.defineProperty(globalThis, 'locked', {
           value: 0, writable: true, enumerable: false, configurable: false });
         try { eval('var early; function locked() {}'); } catch (e) { e.name }",
    )?;
    assert_eq!(result.value, "TypeError");
    assert_eq!(
        realm.eval("typeof early + ',' + typeof locked")?.value,
        "undefined,number"
    );
    // A non-extensible global rejects a brand-new var binding.
    let result = realm.eval(
        "Object.preventExtensions(globalThis);
         try { eval('var late;'); } catch (e) { e.name }",
    )?;
    assert_eq!(result.value, "TypeError");
    assert_eq!(realm.eval("typeof late")?.value, "undefined");
    Ok(())
}

/// ECMA-262 §19.2.6.1.3: an unpaired surrogate is a code unit the decoder
/// passes through, not an error and not U+FFFD.
#[test]
fn uri_decoders_return_unpaired_surrogates_unchanged() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm
        .eval(
            r"var lone = String.fromCharCode(0xD800), low = String.fromCharCode(0xDC00);
               [decodeURI(lone) === lone,
                decodeURIComponent(low) === low,
                decodeURI('a' + lone + '%41') === 'a' + lone + 'A',
                unescape('%uD800') === lone,
                unescape('%uDC00') === low].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true,true");
    Ok(())
}

/// ECMA-262 §19.2.6.1.2 step 6.c: a lone surrogate has no UTF-8 encoding.
#[test]
fn uri_encoders_reject_unpaired_surrogates() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm
        .eval(
            r"function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof URIError; } }
               var lone = String.fromCharCode(0xD800), low = String.fromCharCode(0xDC00);
               [throws(() => encodeURI(lone)),
                throws(() => encodeURI(low)),
                throws(() => encodeURIComponent(lone + 'A')),
                throws(() => encodeURIComponent('A' + low)),
                encodeURI(lone + low) === '%F0%90%80%80'].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true,true");
    Ok(())
}

#[test]
fn uri_codecs_round_trip_astral_code_points() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm
        .eval(
            r"function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof URIError; } }
               var astral = '\u{1F600}';
               [encodeURIComponent(astral) === '%F0%9F%98%80',
                decodeURIComponent(encodeURIComponent(astral)) === astral,
                encodeURI(astral) === '%F0%9F%98%80',
                decodeURI('%F0%9F%98%80') === astral,
                throws(() => decodeURI('%')),
                throws(() => decodeURIComponent('%G0')),
                throws(() => decodeURI('%ED%A0%80')),
                throws(() => decodeURIComponent('%F4%90%80%80')),
                decodeURI('%3B') === '%3B',
                decodeURIComponent('%3B') === ';'].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true,true,true,true,true,true,true");
    Ok(())
}

#[test]
fn is_well_formed_reads_utf16_code_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    // A lone surrogate is a code-unit fact, not a scalar one: reading the
    // lossy display text would report every such string as well-formed.
    let value = realm
        .eval(
            r"var lead = '\uD83D', trail = '\uDCA9';
               [('a' + lead + 'c').isWellFormed(),
                (lead + trail).isWellFormed(),
                ('a' + trail + 'c').isWellFormed(),
                (trail + lead).isWellFormed(),
                (lead + trail).toWellFormed() === lead + trail,
                ('a' + lead).toWellFormed().charCodeAt(1) === 0xFFFD].join(',')",
        )?
        .value;
    assert_eq!(value, "false,true,false,false,true,true");
    Ok(())
}

#[test]
fn string_pad_preserves_lone_surrogate_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    // The pad string is truncated by code units, so cutting a surrogate
    // pair leaves the leading unit intact instead of a replacement scalar.
    let value = realm
        .eval(
            r"var poo = '\uD83D\uDCA9';
               var lead = '\uD83D';
               var front = 'abc'.padStart(6, poo);
               var back = 'abc'.padEnd(6, poo);
               var single = 'a'.padEnd(3, lead);
               [front.length,
                front.charCodeAt(0) === 0xD83D,
                front.charCodeAt(1) === 0xDCA9,
                front.charCodeAt(2) === 0xD83D,
                front.slice(3) === 'abc',
                back.length,
                back.charCodeAt(3) === 0xD83D,
                back.charCodeAt(4) === 0xDCA9,
                back.charCodeAt(5) === 0xD83D,
                single.charCodeAt(1) === 0xD83D,
                single.charCodeAt(2) === 0xD83D].join(',')",
        )?
        .value;
    assert_eq!(value, "6,true,true,true,true,6,true,true,true,true,true");
    Ok(())
}

#[test]
fn string_iterator_coerces_this_before_creating_the_iterator() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm
        .eval(
            r"var propagated = false, nullish = false;
               try {
                 String.prototype[Symbol.iterator].call({ toString: function() { throw new RangeError('x'); } });
               } catch (e) { propagated = e instanceof RangeError; }
               try { String.prototype[Symbol.iterator].call(null); }
               catch (e) { nullish = e instanceof TypeError; }
               var step = String.prototype[Symbol.iterator].call(123).next();
               [propagated, nullish, step.value === '1', step.done === false].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true");
    Ok(())
}

#[test]
fn throw_type_error_is_one_frozen_intrinsic_per_realm() -> Result<(), VmError> {
    let mut realm = realm()?;
    // One function object backs both restricted Function.prototype
    // properties and every unmapped arguments `callee`, its name is the
    // anonymous non-configurable empty string, and it is non-extensible.
    let value = realm
        .eval(
            r"var strictArgs = (function() { 'use strict'; return arguments; })();
               var thrower = Object.getOwnPropertyDescriptor(strictArgs, 'callee').get;
               var callerDesc = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
               var nonSimple = Object.getOwnPropertyDescriptor(
                 (function(a = 0) { return arguments; })(), 'callee').get;
               var nameDesc = Object.getOwnPropertyDescriptor(thrower, 'name');
               var deleted = delete thrower.name;
               [thrower === callerDesc.get,
                thrower === callerDesc.set,
                thrower === nonSimple,
                nameDesc.value === '',
                nameDesc.writable === false,
                nameDesc.enumerable === false,
                nameDesc.configurable === false,
                deleted === false,
                Object.isExtensible(thrower) === false].join(',')",
        )?
        .value;
    assert_eq!(value, "true,true,true,true,true,true,true,true,true");
    Ok(())
}

#[test]
fn throw_type_error_is_distinct_and_realm_branded() -> Result<(), VmError> {
    let mut realm = cross_realm()?;
    let value = realm
        .eval(
            r#"var other = $262.createRealm().global;
               function localArguments() { 'use strict'; return arguments; }
               var localThrower = Object.getOwnPropertyDescriptor(localArguments(), 'callee').get;
               var first = Object.getOwnPropertyDescriptor(
                 other.Function('"use strict"; return arguments;')(), 'callee').get;
               var second = Object.getOwnPropertyDescriptor(
                 other.Function('"use strict"; return arguments;')(), 'callee').get;
               var localBranded = false, otherBranded = false;
               try { localThrower(); } catch (e) { localBranded = e instanceof TypeError; }
               try { first(); } catch (e) { otherBranded = e instanceof other.TypeError; }
               [localThrower !== first, first === second,
                localBranded, otherBranded].join(',')"#,
        )?
        .value;
    assert_eq!(value, "true,true,true,true");
    Ok(())
}

#[test]
fn timers_wait_for_the_host_pump_and_keep_order() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var order = [];
         setTimeout(function (tag) { order.push(tag); }, 30, 'third');
         setTimeout(function (tag) { order.push(tag); }, 5, 'first');
         setTimeout(function (tag) { order.push(tag); }, 5, 'second');",
    )?;
    // Nothing runs until the host pumps the clock (WHATWG HTML §8.6.1).
    assert_eq!(eval(&mut realm, "order.length")?, "0");
    assert_eq!(realm.next_timer_deadline()?, Some(5));
    let first = realm.run_due_timers(5)?;
    assert_eq!(first.fired, 2);
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(eval(&mut realm, "order.join(',')")?, "first,second");
    assert_eq!(realm.next_timer_deadline()?, Some(30));
    let second = realm.run_due_timers(30)?;
    assert_eq!(second.fired, 1);
    assert_eq!(eval(&mut realm, "order.join(',')")?, "first,second,third");
    assert_eq!(realm.next_timer_deadline()?, None);
    Ok(())
}

#[test]
fn timer_callbacks_get_window_this_and_extra_arguments() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var seen = [];
         setTimeout(function (a, b) {
           seen.push(this === globalThis, a, b, arguments.length);
         }, 0, 7, 'x');",
    )?;
    let outcome = realm.run_due_timers(0)?;
    assert_eq!(outcome.fired, 1);
    assert_eq!(eval(&mut realm, "seen.join(',')")?, "true,7,x,2");
    Ok(())
}

#[test]
fn clear_timeout_and_clear_interval_stop_pending_timers() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var hits = 0;
         var cancelled = setTimeout(function () { hits += 100; }, 1);
         clearTimeout(cancelled);
         var ticks = setInterval(function () { hits += 1; }, 2);
         var stopAfter = setTimeout(function () { clearInterval(ticks); }, 7);",
    )?;
    // The cancelled one-shot never runs. The interval repeats at 2, 4, and
    // 6; the 7 ms one-shot then clears it, so nothing fires at 8 or later.
    assert_eq!(realm.run_due_timers(2)?.fired, 1);
    assert_eq!(realm.run_due_timers(4)?.fired, 1);
    assert_eq!(realm.run_due_timers(6)?.fired, 1);
    assert_eq!(eval(&mut realm, "hits")?, "3");
    let stop = realm.run_due_timers(7)?;
    assert_eq!(stop.fired, 1);
    assert_eq!(realm.next_timer_deadline()?, None);
    let after = realm.run_due_timers(100)?;
    assert_eq!(after.fired, 0);
    assert_eq!(eval(&mut realm, "hits")?, "3");
    Ok(())
}

#[test]
fn timers_scheduled_by_a_callback_run_in_the_same_pump() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var chain = [];
         setTimeout(function () {
           chain.push(1);
           setTimeout(function () { chain.push(2); }, 0);
         }, 0);",
    )?;
    let outcome = realm.run_due_timers(0)?;
    assert_eq!(outcome.fired, 2);
    assert_eq!(eval(&mut realm, "chain.join(',')")?, "1,2");
    Ok(())
}

/// Spec: WHATWG HTML §8.6.1 step 11 — nested timers with nesting level > 5
/// clamp timeout < 4 ms to 4 ms so recursive zero-delay timers yield.
#[test]
fn nested_zero_delay_timers_clamp_to_4ms_after_nesting_level_5() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var count = 0;
         function step() {
           count += 1;
           if (count < 8) setTimeout(step, 0);
         }
         setTimeout(step, 0);",
    )?;
    // Nesting levels 1..=5 run at t=0; nesting level 6 clamps to t=4 ms.
    let at_zero = realm.run_due_timers(0)?;
    assert_eq!(at_zero.fired, 5);
    assert_eq!(eval(&mut realm, "count")?, "5");
    assert_eq!(realm.next_timer_deadline()?, Some(4));
    // Advancing to t=4 fires level 6 and schedules level 7 at t=8 ms.
    let at_four = realm.run_due_timers(4)?;
    assert_eq!(at_four.fired, 1);
    assert_eq!(eval(&mut realm, "count")?, "6");
    assert_eq!(realm.next_timer_deadline()?, Some(8));
    Ok(())
}

#[test]
fn timer_callback_exceptions_are_data_and_do_not_stop_the_pump() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var after = false;
         setTimeout(function () { throw new TypeError('boom'); }, 0);
         setTimeout(function () { after = true; }, 0);",
    )?;
    let outcome = realm.run_due_timers(0)?;
    assert_eq!(outcome.fired, 2);
    assert_eq!(outcome.errors, vec!["TypeError: boom".to_owned()]);
    assert_eq!(eval(&mut realm, "after")?, "true");
    Ok(())
}

#[test]
fn the_clock_is_monotonic_for_timer_pumps() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var clock = [];
         var id = setInterval(function () { clock.push(1); }, 5);",
    )?;
    assert_eq!(realm.run_due_timers(5)?.fired, 1);
    // A pump behind the last instant is clamped forward, so the interval
    // does not replay the tick it already ran.
    assert_eq!(realm.run_due_timers(0)?.fired, 0);
    assert_eq!(eval(&mut realm, "clock.length")?, "1");
    assert_eq!(eval(&mut realm, "clearInterval(id), clock.length")?, "1");
    Ok(())
}

#[test]
fn pending_timers_survive_a_realm_snapshot() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var fired = 0; setTimeout(function () { fired = 1; }, 5);",
    )?;
    let saved = realm.snapshot()?;
    realm.restore(&saved)?;
    assert_eq!(realm.next_timer_deadline()?, Some(5));
    assert_eq!(realm.run_due_timers(5)?.fired, 1);
    assert_eq!(eval(&mut realm, "fired")?, "1");
    Ok(())
}

/// A callback runs script, so it can reach a safepoint and move the nursery
/// underneath the pump. The queue and the record the pump is working on are
/// native locals, not interpreter-stack values: they must be published as
/// native roots before any call that can collect, and re-read afterwards.
#[test]
fn timer_pump_keeps_its_queue_and_record_across_a_minor_collection() -> Result<(), VmError> {
    // A production-shaped nursery, so the queue allocated by boot is still
    // young when the first callback scavenges it.
    let mut realm = Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 256 * 1024 * 1024,
        nursery_semi_space_bytes: 8 * 1024 * 1024,
        tenure_age: 2,
    })?;
    eval(
        &mut realm,
        "var ticks = 0;
         var id = setInterval(function () {
           ticks++;
           // Dead on the next iteration: enough cells to cross the minor
           // trigger, so the scavenge copies the live queue to the survivor
           // space while the pump still holds the old address.
           for (var i = 0; i < 24000; i += 1) { ({ index: i }); }
         }, 1);",
    )?;
    // Each pump fires one tick and then touches the queue again: the record
    // to reschedule the interval, and the scan of the next pump.
    for now in 1..=2 {
        let outcome = realm.run_due_timers(now)?;
        assert_eq!(outcome.fired, 1, "pump at {now}: {outcome:?}");
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    }
    assert_eq!(eval(&mut realm, "ticks")?, "2");
    assert_eq!(eval(&mut realm, "clearInterval(id), ticks")?, "2");
    Ok(())
}

/// `ToNumber(delay)` can run a `valueOf` that collects, and the native
/// argument slice the dispatcher passes is a copy, so the callback and the
/// extra arguments must be rooted before the conversion.
#[test]
fn timer_schedule_keeps_its_handler_across_a_collecting_delay() -> Result<(), VmError> {
    let mut realm = Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 256 * 1024 * 1024,
        nursery_semi_space_bytes: 8 * 1024 * 1024,
        tenure_age: 2,
    })?;
    eval(
        &mut realm,
        "var fired = 0;
         var delay = { valueOf: function () {
           for (var i = 0; i < 24000; i += 1) { ({ index: i }); }
           return 0;
         } };
         setTimeout(function () { fired += 1; }, delay, 'tag');",
    )?;
    let outcome = realm.run_due_timers(0)?;
    assert_eq!(outcome.fired, 1, "{outcome:?}");
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert_eq!(eval(&mut realm, "fired")?, "1");
    Ok(())
}

#[test]
fn timer_arguments_are_validated_before_any_record_is_stored() -> Result<(), VmError> {
    let mut realm = realm()?;
    let Err(missing) = realm.eval("setTimeout()") else {
        return Err(VmError::Host("setTimeout() accepted no handler".to_owned()));
    };
    assert!(
        missing.to_string().contains("1 argument required"),
        "unexpected error: {missing}"
    );
    assert_eq!(realm.next_timer_deadline()?, None);
    // WHATWG HTML §8.6.2 defines TimerHandler as `(DOMString or Function)`:
    // an object whose ToString throws must reject before storing a timer.
    let Err(not_convertible) = realm
        .eval("setTimeout({ toString: function () { throw new TypeError('bad handler'); } }, 0)")
    else {
        return Err(VmError::Host(
            "a throwing handler stringification was accepted".to_owned(),
        ));
    };
    assert!(
        not_convertible.to_string().contains("bad handler"),
        "unexpected error: {not_convertible}"
    );
    assert_eq!(realm.next_timer_deadline()?, None);
    // A DOMString handler is a valid TimerHandler and schedules a task.
    assert_eq!(eval(&mut realm, "typeof setTimeout('1', 0)")?, "number");
    assert_eq!(realm.next_timer_deadline()?, Some(0));
    assert_eq!(eval(&mut realm, "typeof setTimeout")?, "function");
    assert_eq!(eval(&mut realm, "setTimeout.length")?, "1");
    assert_eq!(eval(&mut realm, "setInterval.length")?, "1");
    Ok(())
}
