use super::*;

#[test]
fn function_to_string_reports_source_text_and_native_form() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §20.2.3.5 — a user-defined function returns the exact
    // source text of its production, while built-ins and bound functions
    // (no `[[SourceText]]`) return a string with NativeFunction syntax. A
    // class constructor reports the class production, not `constructor`.
    let value = eval(
        &mut realm,
        "var out = [];\n\
         function decl(a) { return a; }\n\
         var expr = function /*c*/ named() { return 1; };\n\
         var arrow = (x) => x * 2;\n\
         var obj = { /*b*/ m ( ) { } };\n\
         class C { constructor() {} static s() {} }\n\
         out.push(decl.toString(), expr.toString(), arrow.toString(), obj.m.toString(), C.toString(), C.s.toString());\n\
         out.push(Array.prototype.map.toString().indexOf('[native code]') >= 0);\n\
         out.push(decl.bind(null).toString().indexOf('[native code]') >= 0);\n\
         out.join('|')",
    )?;
    assert_eq!(
        value,
        "function decl(a) { return a; }|\
         function /*c*/ named() { return 1; }|\
         (x) => x * 2|\
         m ( ) { }|\
         class C { constructor() {} static s() {} }|\
         s() {}|true|true"
    );
    Ok(())
}
#[test]
fn function_source_text_survives_eval_collection_and_snapshot() -> Result<(), VmError> {
    let mut realm = realm()?;
    // `[[SourceText]]` belongs to the function, not to the program that
    // happened to be running when it was created (ECMA-262 §20.2.3.5).
    eval(
        &mut realm,
        "function outer() { return function inner(a) { return a; }; }
         var kept = [outer(), outer(), (0, eval)('(function fromEval() { return 7; })')];
         var shape = () => kept.map(String).join('|') + '|' + outer;",
    )?;
    let expected = "function inner(a) { return a; }|function inner(a) { return a; }|\
                    function fromEval() { return 7; }|\
                    function outer() { return function inner(a) { return a; }; }";
    assert_eq!(eval(&mut realm, "shape()")?, expected);
    realm.collect_minor()?;
    realm.collect_minor()?;
    assert_eq!(eval(&mut realm, "shape()")?, expected);
    let saved = realm.snapshot()?;
    eval(&mut realm, "kept = []; outer = null")?;
    realm.restore(&saved)?;
    assert_eq!(eval(&mut realm, "shape()")?, expected);
    Ok(())
}
#[test]
fn own_keys_keep_their_order_and_shadowing_at_any_size() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ECMA-262 §10.1.11.1: integer keys ascend, then strings in creation
    // order. §14.7.5.10: `for-in` visits each name once, and a
    // non-enumerable own name hides an enumerable inherited one. The sizes
    // sit on both sides of the switch from scanning to hashing.
    for size in [3, 15, 16, 17, 400] {
        let source = format!(
            "(function () {{
               var proto = {{}}, own = Object.create(proto), want = [], i;
               for (i = 0; i < {size}; i++) {{ own['name' + i] = i; want.push('name' + i); }}
               for (i = {size}; i-- > 0;) own[i] = i;
               for (i = 0; i < {size}; i++) proto['name' + i] = -1;
               proto.inheritedNameLongerThanTheInlineBuffer = 1;
               Object.defineProperty(own, 'hidden', {{ value: 1 }});
               proto.hidden = 2;
               var indexes = want.map(function (_, at) {{ return String(at); }});
               var expected = indexes.concat(want);
               var seen = [];
               for (var key in own) seen.push(key);
               return [
                 Object.keys(own).join() === expected.join(),
                 Object.getOwnPropertyNames(own).join() === expected.concat('hidden').join(),
                 seen.join() ===
                   expected.concat('inheritedNameLongerThanTheInlineBuffer').join(),
               ].join();
             }})()"
        );
        assert_eq!(eval(&mut realm, &source)?, "true,true,true", "{size}");
    }
    Ok(())
}
#[test]
fn string_code_units_agree_for_short_long_and_non_ascii_text() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ECMA-262 §22.1.3 works on UTF-16 code units whatever the storage.
    // 64 and 65 sit on both sides of the stack-widening limit.
    for (source, expected) in [
        ("''.length + ':' + ''.charCodeAt(0)", "0:NaN"),
        ("'abc'.charCodeAt(1) + ':' + 'abc'.length", "98:3"),
        (
            "'x'.repeat(64).lastIndexOf('x') + ':' + 'x'.repeat(65).lastIndexOf('x')",
            "63:64",
        ),
        (
            "'a\u{1F600}b'.length + ':' + 'a\u{1F600}b'.charCodeAt(2)",
            "4:56832",
        ),
        (
            "'\\uD83Dq'.charCodeAt(0) + ':' + '\\uD83Dq'.length",
            "55357:2",
        ),
        // The same receiver asked twice, so a cached answer is covered too.
        (
            "(function (s) { return s.charCodeAt(0) + s.charCodeAt(69); })('a'.repeat(70))",
            "194",
        ),
    ] {
        assert_eq!(eval(&mut realm, source)?, expected, "{source}");
    }
    Ok(())
}
#[test]
fn string_values_name_properties_like_their_literals() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ECMA-262 §7.1.19. A string primitive is used as is, a String object
    // goes through `toString`, and canonical indexes share one key.
    for (source, expected) in [
        ("var k = 'b' + 'c', o = {}; o[k] = 1; o.bc", "1"),
        (
            "var k = '1' + '0', a = []; a[k] = 7; a.length + ':' + a[10]",
            "11:7",
        ),
        (
            "var o = {}; o['0' + '1'] = 1; o[1] = 2; Object.keys(o).join()",
            "1,01",
        ),
        (
            "var w = new String('raw'); w.toString = function () { return 'own'; };
             var o = {}; o[w] = 1; Object.keys(o).join()",
            "own",
        ),
        (
            "var w = Object.preventExtensions(new String('raw'));
             w.valueOf = 0; var o = {}; o[w] = 1; Object.keys(o).join()",
            "raw",
        ),
    ] {
        assert_eq!(eval(&mut realm, source)?, expected, "{source}");
    }
    Ok(())
}
/// Each case runs at sizes and shapes on both sides of the plain access
/// paths, so a disagreement with the general algorithms shows as a wrong
/// answer here.
fn assert_cases(cases: &[(&str, &str)]) -> Result<(), VmError> {
    for (source, expected) in cases {
        let mut realm = realm()?;
        assert_eq!(eval(&mut realm, source)?, *expected, "{source}");
    }
    Ok(())
}
#[test]
fn property_reads_honour_accessors_holes_and_exotic_objects() -> Result<(), VmError> {
    // ECMA-262 §10.1.8 (`OrdinaryGet`).
    assert_cases(&[
        (
            "var p = { get who() { return this.tag; } }, o = Object.create(p);
             o.tag = 'own'; p.tag = 'proto'; o.who + ':' + p.who",
            "own:proto",
        ),
        (
            "var o = Object.defineProperty({}, 'x', { set: function () {} }); String(o.x)",
            "undefined",
        ),
        (
            "function f() {} var before = f.name; delete f.name;
             before + ':' + f.name + ':' + (function () {}).name + ':' + (() => 1).length",
            "f:::0",
        ),
        (
            "class A { static get name() { return 'own'; } } A.name",
            "own",
        ),
        (
            "'use strict'; function f() {}
             try { String(f.caller) } catch (e) { e.constructor.name }",
            "TypeError",
        ),
        (
            "var a = [1, , 3]; Array.prototype[1] = 'inherited';
             var out = a[1] + ':' + a[9] + ':' + a.length; delete Array.prototype[1]; out",
            "inherited:undefined:3",
        ),
        (
            "var a = [1, 2]; Object.defineProperty(a, 0, { get: function () { return this.length; } });
             a[0] + ':' + a['1'] + ':' + a['01']",
            "2:2:undefined",
        ),
        (
            "var o = Object.create(new Proxy({}, { get: function (t, k) { return 'trap ' + String(k); } }));
             o.own = 1; o.own + ':' + o.missing + ':' + o[3]",
            "1:trap missing:trap 3",
        ),
        (
            "var o = Object.create(new Uint8Array([5, 6])); String(o[1]) + ':' + String(o[2])",
            "6:undefined",
        ),
        (
            "var o = Object.create(new String('ab')); o[0] + o[1] + o.length + String(o[2])",
            "ab2undefined",
        ),
        (
            "(function (a) { arguments[0] = 'linked'; return a + ':' + arguments[0]; })('first')",
            "linked:linked",
        ),
        (
            "Object.defineProperty(Number.prototype, 'me', { get: function () { 'use strict'; return typeof this; } });
             (5).me",
            "number",
        ),
        (
            "Object.defineProperty(String.prototype, 'me', { get: function () { 'use strict'; return typeof this; } });
             'x'.me + ':' + ('x').missing + ':' + ('x').constructor.name",
            "string:undefined:String",
        ),
        (
            "var o = {}; o['4294967295'] = 'not an index'; o['4294967294'] = 'index'; o['007'] = 'text';
             o[4294967295] + ':' + o[4294967294] + ':' + o[7] + ':' + Object.keys(o).join()",
            "not an index:index:undefined:4294967294,4294967295,007",
        ),
        (
            "var o = {}, chain = o; for (var i = 0; i < 200; i++) chain = Object.create(chain);
             o.deep = 'found'; chain.deep + ':' + chain.missing",
            "found:undefined",
        ),
    ])
}
#[test]
fn property_writes_honour_the_whole_prototype_chain() -> Result<(), VmError> {
    // ECMA-262 §10.1.9 (`OrdinarySet`), §10.4.2.1 (array `[[DefineOwnProperty]]`).
    assert_cases(&[
        (
            "var log = '', p = { set x(v) { log += v + ':' + (this === o); } }, o = Object.create(p);
             o.x = 1; log + ':' + o.hasOwnProperty('x')",
            "1:true:false",
        ),
        (
            "'use strict'; var p = Object.defineProperty({}, 'x', { value: 1 }), o = Object.create(p);
             try { o.x = 2; 'written' } catch (e) { e.constructor.name + o.x }",
            "TypeError1",
        ),
        (
            "'use strict'; var o = Object.freeze({ x: 1 }), out = '';
             ['x', 'y'].forEach(function (k) { try { o[k] = 2; } catch (e) { out += e.constructor.name; } });
             out + Object.keys(o).join() + o.x",
            "TypeErrorTypeErrorx1",
        ),
        (
            "var o = Object.preventExtensions({ x: 1 }); o.x = 2; o.y = 3; o.x + ':' + o.y",
            "2:undefined",
        ),
        (
            "var o = Object.defineProperty({}, 'x', { value: 1, writable: true }); o.x = 2;
             JSON.stringify(Object.getOwnPropertyDescriptor(o, 'x'))",
            "{\"value\":2,\"writable\":true,\"enumerable\":false,\"configurable\":false}",
        ),
        (
            "var o = Object.create({ x: 1 }); o.x = 2;
             JSON.stringify(Object.getOwnPropertyDescriptor(o, 'x'))",
            "{\"value\":2,\"writable\":true,\"enumerable\":true,\"configurable\":true}",
        ),
        (
            "var log = '', o = Object.create(new Proxy({}, { set: function (t, k, v) { log += k + v; return true; } }));
             o.x = 1; o[2] = 3; log + ':' + Object.keys(o).length",
            "x123:0",
        ),
        (
            "function f() {} f.name = 'changed'; f.other = 1; f.name + ':' + f.other",
            "f:1",
        ),
        (
            "'use strict'; var a = Object.defineProperty([1], 'length', { writable: false }), out = '';
             a[0] = 2; try { a[1] = 3; } catch (e) { out = e.constructor.name; }
             out + ':' + a.length + ':' + a[0]",
            "TypeError:1:2",
        ),
        (
            "var a = []; a[3] = 'x'; a['5'] = 'y'; a[4294967295] = 'z';
             a.length + ':' + Object.keys(a).join()",
            "6:3,5,4294967295",
        ),
        (
            "var a = [1, 2, 3]; a.length = 1; a[1] = 'new'; a.join() + ':' + a.length",
            "1,new:2",
        ),
        (
            "var hit = ''; Object.defineProperty(Array.prototype, 2, { set: function (v) { hit += v; }, configurable: true });
             var a = []; a[2] = 'seen'; var made = [1, 2, 3]; delete Array.prototype[2];
             hit + ':' + a.length + ':' + made[2]",
            "seen:0:3",
        ),
        (
            "var hit = 0; Object.defineProperty(Object.prototype, 'q', { set: function () { hit++; }, configurable: true });
             var literal = { q: 1 }; var parsed = JSON.parse('{\"q\":2}'); var o = {}; o.q = 3;
             delete Object.prototype.q; hit + ':' + literal.q + ':' + parsed.q + ':' + o.q",
            "1:1:2:undefined",
        ),
        (
            "(function (a) { arguments[0] = 'linked'; arguments.extra = 1; return a + arguments.extra; })('x')",
            "linked1",
        ),
    ])
}
#[test]
fn identifier_reads_honour_every_kind_of_scope() -> Result<(), VmError> {
    // ECMA-262 §9.1.2.1 (`GetIdentifierReference`) and §9.1.1 (environment records).
    assert_cases(&[
        (
            "var x = 'global'; with ({ x: 'with' }) { (function () { return x; })() }",
            "with",
        ),
        (
            "var x = 'global', o = { x: 'hidden' }; o[Symbol.unscopables] = { x: true };
             with (o) { x }",
            "global",
        ),
        (
            "try { (function () { late; let late = 1; })() } catch (e) { e.constructor.name }",
            "ReferenceError",
        ),
        (
            "try { nowhere } catch (e) { e.constructor.name + typeof nowhere }",
            "ReferenceErrorundefined",
        ),
        (
            "var n = 0; Object.defineProperty(globalThis, 'counted', { get: function () { return ++n; } });
             counted + ':' + counted",
            "1:2",
        ),
        (
            "Object.prototype.inherited = 'yes'; var out = inherited; delete Object.prototype.inherited; out",
            "yes",
        ),
        (
            "var fns = []; for (let i = 0; i < 3; i++) fns.push(function () { return i; });
             fns.map(function (f) { return f(); }).join()",
            "0,1,2",
        ),
        (
            "(function (a, b = a) { var a = 2; return a + ':' + b; })(1)",
            "2:1",
        ),
        (
            "with ({ f: function () { return this.tag; }, tag: 'receiver' }) { f() }",
            "receiver",
        ),
        (
            "var f = 5; try { f() } catch (e) { e.constructor.name }",
            "TypeError",
        ),
    ])
}
#[test]
fn strings_index_join_and_order_by_code_unit() -> Result<(), VmError> {
    // ECMA-262 §10.4.3.5 (`StringGetOwnProperty`), §13.15.3 (`+`), and
    // §7.2.12 (`IsLessThan`), over ASCII, astral, and unpaired units.
    assert_cases(&[
        (
            "var s = 'a'.repeat(70) + 'z'; s[70] + s[0] + s[71] + s.length + s['70'] + s['070']",
            "zaundefined71zundefined",
        ),
        (
            "var s = 'é\\u{1F600}'; [s[0], s[1].charCodeAt(0), s[2].charCodeAt(0), s[3], s.length].join()",
            "é,55357,56832,,3",
        ),
        (
            "var s = '\\uD83Dq'; s[0].charCodeAt(0) + ':' + s[1] + ':' + (0 in Object(s)) + ':' + (2 in Object(s))",
            "55357:q:true:false",
        ),
        (
            "var hi = '\\uD83D', lo = '\\uDE00', s = hi + lo; s === '\\u{1F600}' && s.length === 2",
            "true",
        ),
        (
            "var s = '\\uD83D' + 1 + null; s.length + ':' + s.charCodeAt(0)",
            "6:55357",
        ),
        (
            "1 + '2' + 3 + true + undefined + null + -0 + 0.5 + 1e21",
            "123trueundefinednull00.51e+21",
        ),
        ("1 + 2 + '3'", "33"),
        (
            "try { 'a' + Symbol('b') } catch (e) { e.constructor.name }",
            "TypeError",
        ),
        ("'n' + 10n + 5n", "n105"),
        (
            "'a' + { valueOf: function () { return 1; } } + { toString: function () { return 'b'; } } + [1, 2]",
            "a1b1,2",
        ),
        (
            "['a' < 'b', 'b' < 'a', 'a' < 'a', 'a' < 'ab', 'ab' < 'a', '' < 'a', 'Z' < 'a', '10' < '9'].join()",
            "true,false,false,true,false,true,true,true",
        ),
        (
            "['\\u{1F600}' < '\\uFF5E', '\\uFF5E' < '\\u{1F600}', 'é' < 'z', '\\uD83D' < '\\u{1F600}'].join()",
            "true,false,false,true",
        ),
        (
            "['a' <= 'a', 'a' >= 'b', 'b' > 'a', '2' < 10, 'x' < 1, 'x' >= 1].join()",
            "true,false,true,true,false,false",
        ),
    ])
}
#[test]
fn loose_equality_with_null_converts_nothing() -> Result<(), VmError> {
    // ECMA-262 §7.2.13 (`IsLooselyEqual`) steps 2 and 3, and Annex B §B.3.6.2.
    assert_cases(&[
        (
            "var asked = 0, o = { valueOf: function () { asked++; return null; } };
             [o == null, null == o, undefined == o, asked].join()",
            "false,false,false,0",
        ),
        (
            "[null == undefined, undefined == null, null == null, null == 0, 0 == null, '' == null, null == false].join()",
            "true,true,true,false,false,false,false",
        ),
    ])?;
    let mut realm = realm()?;
    realm.install_test262_host()?;
    assert_eq!(
        eval(
            &mut realm,
            "var d = $262.IsHTMLDDA; [d == null, undefined == d, d === null, d == 0, d != null].join()"
        )?,
        "true,true,false,false,false"
    );
    Ok(())
}
#[test]
fn arguments_object_is_observable_from_every_form_that_can_reach_it() -> Result<(), VmError> {
    let mut realm = realm()?;
    // ECMA-262 §10.2.11 steps 15 to 22. The object is only skipped when
    // neither the function nor the arrows and direct evals inside it can
    // name it, so each of these must still see its own call's arguments.
    for (source, expected) in [
        ("(function () { return arguments.length; })(1, 2)", "2"),
        ("(function () { return (() => arguments[0])(); })(5)", "5"),
        (
            "(function () { return (() => () => arguments[1])()(); })(5, 6)",
            "6",
        ),
        (
            "(function () { return eval('arguments.length'); })(1, 2, 3)",
            "3",
        ),
        (
            "(function () { return (() => eval('arguments[0]'))(); })(8)",
            "8",
        ),
        ("(function (a, b = arguments[0]) { return b; })(4)", "4"),
        (
            "(function (a = eval('arguments.length')) { return a; })()",
            "0",
        ),
        (
            "(function () { return `${arguments.length}`; })(1, 1, 1, 1)",
            "4",
        ),
        ("(function () { return \\u0061rguments.length; })(1)", "1"),
        (
            "(function () { return { arguments }.arguments.length; })(1)",
            "1",
        ),
        (
            "(function () { class K { [arguments[0]]() { return 'm'; } } return new K().k(); })('k')",
            "m",
        ),
        (
            "(function () { return (function () { return arguments.length; })(1) + arguments.length; })(1, 2)",
            "3",
        ),
        ("(function (a) { arguments[0] = 9; return a; })(1)", "9"),
        (
            "(function (a) { 'use strict'; arguments[0] = 9; return a; })(1)",
            "1",
        ),
        ("(function () { return typeof arguments; })()", "object"),
        ("(function (arguments) { return arguments; })(3)", "3"),
        (
            "(function () { var arguments; return arguments.length; })(1)",
            "1",
        ),
        (
            "(function () { with ({ x: 1 }) { return arguments.length + x; } })(1)",
            "2",
        ),
        (
            "({ get v() { return arguments.length; } }).v + ({ m() { return arguments[0]; } }).m('z')",
            "0z",
        ),
        (
            "[...(function* () { yield arguments.length; yield* arguments; })(1, 2)].join()",
            "2,1,2",
        ),
        (
            "Function('return arguments.length')(1, 2) + new Function('a = arguments.length', 'return a')()",
            "2",
        ),
    ] {
        assert_eq!(eval(&mut realm, source)?, expected, "{source}");
    }
    assert_throws(&mut realm, "(() => arguments)()", "ReferenceError")?;
    Ok(())
}
#[test]
fn dynamic_async_function_constructor_and_eval_environment_after_await() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var AsyncFunction = (async function(){}).constructor; var af = AsyncFunction('a', 'return await Promise.resolve(a + 1)'); var seen; af(2).then(function(v){ seen = v; });",
    )?;
    // Spec: ECMA-262 §25.7.1.1 and §20.2.1.1.1. `%AsyncFunction%` works both
    // as a call and as a constructor, while created async instances do not.
    assert_eq!(eval(&mut realm, "seen")?, "3");
    assert_eq!(
        eval(
            &mut realm,
            "af.length + ':' + af.name + ':' + (af instanceof Promise)"
        )?,
        "1:anonymous:false"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var af2 = new AsyncFunction('a,b', 'return await Promise.resolve(a + b)'); af2.length"
        )?,
        "2"
    );
    assert_throws(&mut realm, "new af()", "TypeError")?;
    eval(
        &mut realm,
        "var evalScopeResult; async function evalScope(){ await Promise.resolve(); eval('var dynamicEvalLocal = 6'); return typeof dynamicEvalLocal + ':' + String(globalThis.dynamicEvalLocal); } evalScope().then(function(v){ evalScopeResult = v; });",
    )?;
    assert_eq!(eval(&mut realm, "evalScopeResult")?, "number:undefined");
    Ok(())
}
#[test]
fn async_continuation_survives_snapshot_and_gc_across_evals() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var resolveLater; var log=[]; async function f(){ var prefix='kept'; var x = await new Promise(function(resolve){ resolveLater = resolve; }); log.push(prefix + x); return x + 1; } var result = f(); result.then(function(v){ log.push('then' + v); });",
    )?;
    let saved = realm.snapshot()?;
    eval(
        &mut realm,
        "for (var i = 0; i < 40; i++) { var garbage = { index: i, values: [i, i + 1] }; } garbage = null;",
    )?;
    realm.restore(&saved)?;
    realm.collect_minor()?;
    eval(&mut realm, "resolveLater(8);")?;
    assert_eq!(eval(&mut realm, "log.join(',')")?, "kept8,then9");
    realm.collect_major()?;
    assert_eq!(
        eval(
            &mut realm,
            "result instanceof Promise && log.join(',') === 'kept8,then9'"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn promise_jobs_keep_spec_records_live_across_in_callback_minor_gc() -> Result<(), VmError> {
    let mut realm = realm()?;
    // A reaction job is popped before its handler runs. Its capability,
    // thenable resolving functions, and completion still have to survive a
    // moving nursery safepoint inside the script callback (ECMA-262
    // §27.2.2.1–2 and SPEC.md §9 precise rooting).
    eval(
        &mut realm,
        "var gcOut = []; var gcBase = Promise.resolve(1); gcBase.then(function(v) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 'x' + i, values: [i, i + 1] }; } return v + 1; }).then(function(v) { gcOut.push('reaction' + v); });",
    )?;
    eval(
        &mut realm,
        "var gcConstructed = new Promise(function(resolve) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 'c' + i, values: [i, i + 1] }; } resolve(3); }); gcConstructed.then(function(v) { gcOut.push('ctor' + v); });",
    )?;
    eval(
        &mut realm,
        "Promise.resolve({ then: function(resolve) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 't' + i, values: [i, i + 1] }; } resolve(4); } }).then(function(v) { gcOut.push('thenable' + v); });",
    )?;
    assert_eq!(
        eval(&mut realm, "gcOut.join(',')")?,
        "reaction2,ctor3,thenable4"
    );
    Ok(())
}
#[test]
fn promise_constructor_then_catch_and_fifo_microtasks() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.3.1, §27.2.5.1, §27.2.5.4, and §27.2.2.1.
    assert_eq!(
        eval(
            &mut realm,
            "typeof Promise === 'function' && typeof Promise.resolve === 'function' && typeof Promise.reject === 'function' && typeof Promise.prototype.then === 'function' && typeof Promise.prototype.catch === 'function' && Promise.length === 1 && Promise.resolve.length === 1 && Promise.prototype.constructor === Promise",
        )?,
        "true"
    );
    eval(
        &mut realm,
        "var before = -1; var out = []; var p = new Promise(function(resolve, reject) { out.push('executor'); resolve(3); out.push('after'); }); var chained = p.then(function(v) { out.push('first:' + v); return v + 1; }); before = out.length;",
    )?;
    assert_eq!(eval(&mut realm, "before")?, "2");
    assert_eq!(eval(&mut realm, "out.join(',')")?, "executor,after,first:3");
    assert_eq!(
        eval(
            &mut realm,
            "chained instanceof Promise && chained !== p && Object.getPrototypeOf(p) === Promise.prototype"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "class SubPromise extends Promise {} var sub = new SubPromise(function(resolve) { resolve(1); }); sub instanceof SubPromise && sub instanceof Promise",
        )?,
        "true"
    );
    eval(
        &mut realm,
        "var subStatic = SubPromise.resolve(2); var subChain = sub.then(function(v) { return v; });",
    )?;
    assert_eq!(
        eval(
            &mut realm,
            "subStatic instanceof SubPromise && subChain instanceof Promise && subChain instanceof SubPromise",
        )?,
        "true"
    );

    eval(
        &mut realm,
        "var fifo = []; var base = Promise.resolve(1); base.then(function(v) { fifo.push('a' + v); return v + 1; }).then(function(v) { fifo.push('b' + v); }); base.then(function(v) { fifo.push('c' + v); });",
    )?;
    assert_eq!(eval(&mut realm, "fifo.join(',')")?, "a1,c1,b2");

    eval(
        &mut realm,
        "var caught = ''; Promise.reject(5).then(function(v) { caught = 'bad'; return v; }).catch(function(reason) { return reason + 1; }).then(function(v) { caught = String(v); });",
    )?;
    assert_eq!(eval(&mut realm, "caught")?, "6");

    eval(
        &mut realm,
        "var thrown = false; Promise.resolve(1).then(function() { throw new TypeError('callback'); }).catch(function(error) { thrown = error instanceof TypeError && error.message === 'callback'; });",
    )?;
    assert_eq!(eval(&mut realm, "thrown")?, "true");
    Ok(())
}
#[test]
fn promise_resolution_rejection_edges_and_thenables() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.1.3, §27.2.1.3.1–2, §27.2.4.6–7, and §27.2.2.2.
    eval(
        &mut realm,
        "var first = 0; new Promise(function(resolve, reject) { resolve(1); reject(2); resolve(3); }).then(function(v) { first = v; });",
    )?;
    assert_eq!(eval(&mut realm, "first")?, "1");

    eval(
        &mut realm,
        "var executorReject = ''; new Promise(function(resolve, reject) { throw 'boom'; }).catch(function(reason) { executorReject = reason; });",
    )?;
    assert_eq!(eval(&mut realm, "executorReject")?, "boom");

    eval(
        &mut realm,
        "var resolveSelf; var selfPromise = new Promise(function(resolve) { resolveSelf = resolve; }); resolveSelf(selfPromise); var selfRejected = false; selfPromise.catch(function(error) { selfRejected = error instanceof TypeError; });",
    )?;
    assert_eq!(eval(&mut realm, "selfRejected")?, "true");

    eval(
        &mut realm,
        "var thenableValue = 0; var thenable = { then: function(resolve, reject) { resolve(7); } }; Promise.resolve(thenable).then(function(v) { thenableValue = v; });",
    )?;
    assert_eq!(eval(&mut realm, "thenableValue")?, "7");

    eval(
        &mut realm,
        "var nestedValue = 0; var inner = { then: function(resolve) { resolve(8); } }; var outer = { then: function(resolve) { resolve(inner); } }; Promise.resolve(outer).then(function(v) { nestedValue = v; });",
    )?;
    assert_eq!(eval(&mut realm, "nestedValue")?, "8");

    eval(
        &mut realm,
        "var getterRejected = false; var evil = {}; Object.defineProperty(evil, 'then', { get: function() { throw 'getter'; } }); Promise.resolve(evil).catch(function(reason) { getterRejected = reason === 'getter'; });",
    )?;
    assert_eq!(eval(&mut realm, "getterRejected")?, "true");

    eval(
        &mut realm,
        "var same = Promise.resolve(11); var sameResult = Promise.resolve(same) === same; var rejectedReason = ''; Promise.reject('why').catch(function(reason) { rejectedReason = reason; });",
    )?;
    assert_eq!(
        eval(&mut realm, "sameResult && rejectedReason === 'why'")?,
        "true"
    );

    eval(
        &mut realm,
        "var fulfillPass = 0; Promise.resolve(4).then().then(function(v) { fulfillPass = v; });",
    )?;
    assert_eq!(eval(&mut realm, "fulfillPass")?, "4");

    eval(
        &mut realm,
        "var plain = { then: 1 }; var plainSame = false; Promise.resolve(plain).then(function(v) { plainSame = v === plain; });",
    )?;
    assert_eq!(eval(&mut realm, "plainSame")?, "true");

    eval(
        &mut realm,
        "var thenThrow = ''; var throwingThenable = { then: function() { throw 'thenfail'; } }; Promise.resolve(throwingThenable).catch(function(reason) { thenThrow = reason; });",
    )?;
    assert_eq!(eval(&mut realm, "thenThrow")?, "thenfail");

    eval(
        &mut realm,
        "var thenReject = ''; var rejectingThenable = { then: function(resolve, reject) { reject('no'); } }; Promise.resolve(rejectingThenable).catch(function(reason) { thenReject = reason; });",
    )?;
    assert_eq!(eval(&mut realm, "thenReject")?, "no");

    eval(
        &mut realm,
        "var innerResolve; var innerPending = new Promise(function(resolve) { innerResolve = resolve; }); var adoptedValue = 0; var adopting = new Promise(function(resolve) { resolve(innerPending); }); adopting.then(function(v) { adoptedValue = v; }); innerResolve(12);",
    )?;
    assert_eq!(eval(&mut realm, "adoptedValue")?, "12");

    eval(
        &mut realm,
        "var pendingOrder = []; var resolveOrdered; var ordered = new Promise(function(resolve) { resolveOrdered = resolve; }); ordered.then(function(v) { pendingOrder.push('first' + v); }); ordered.then(function(v) { pendingOrder.push('second' + v); }); resolveOrdered(1);",
    )?;
    assert_eq!(
        eval(&mut realm, "pendingOrder.join(',')")?,
        "first1,second1"
    );

    eval(
        &mut realm,
        "var boundOut = 0; var extracted; var boundPromise = new Promise(function(resolve) { extracted = resolve; }); boundPromise.then(function(v) { boundOut = v; }); var boundResolve = extracted.bind(undefined); boundResolve(6);",
    )?;
    assert_eq!(eval(&mut realm, "boundOut")?, "6");
    Ok(())
}
#[test]
fn promise_errors_brands_and_checkpoint_after_abrupt_completion() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.3.1, §27.2.5.4, and §27.2.4.6–7.
    for source in [
        "Promise(function(resolve) { resolve(1); })",
        "new Promise(1)",
        "new Promise()",
        "Promise.prototype.then.call({}, function() {}, function() {})",
        "Promise.prototype.then.call(Promise.prototype, function() {}, function() {})",
        "Promise.resolve.call(1, 1)",
        "Promise.reject.call(1, 1)",
    ] {
        assert_throws(&mut realm, source, "TypeError")?;
    }
    assert_eq!(
        eval(
            &mut realm,
            "Object.prototype.toString.call(Promise.resolve(1))"
        )?,
        "[object Promise]"
    );
    assert_eq!(
        eval(
            &mut realm,
            "Promise.resolve.call(Promise, 4) instanceof Promise"
        )?,
        "true"
    );

    match realm.eval("var abruptCheckpoint = false; Promise.resolve(1).then(function() { abruptCheckpoint = true; }); throw 'script';") {
        Err(VmError::Exception { .. }) => {}
        other => {
            return Err(VmError::Host(format!(
                "expected script exception, got {other:?}"
            )));
        }
    }
    assert_eq!(eval(&mut realm, "abruptCheckpoint")?, "true");
    Ok(())
}
#[test]
fn promise_reactions_survive_snapshot_and_gc() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.2.1. The queued reaction graph is ordinary GC data:
    // promise, handler closure environment, capability, and derived promise all
    // remain strongly connected across snapshot and moving collection.
    eval(
        &mut realm,
        "var resolveLater; var suffix = '!'; var observed = ''; var pending = new Promise(function(resolve) { resolveLater = resolve; }); var derived = pending.then(function(v) { observed = String(v) + suffix; return v + 1; }); var chainedValue = 0; derived.then(function(v) { chainedValue = v; });",
    )?;
    let saved = realm.snapshot()?;
    eval(
        &mut realm,
        "for (var i = 0; i < 40; i++) { var garbage = { index: i, values: [i, i + 1] }; } garbage = null;",
    )?;
    realm.restore(&saved)?;
    realm.collect_minor()?;
    eval(&mut realm, "resolveLater(9);")?;
    assert_eq!(eval(&mut realm, "observed")?, "9!");
    assert_eq!(eval(&mut realm, "chainedValue")?, "10");
    realm.collect_major()?;
    assert_eq!(
        eval(
            &mut realm,
            "pending instanceof Promise && derived instanceof Promise && observed === '9!' && chainedValue === 10"
        )?,
        "true"
    );

    eval(
        &mut realm,
        "var keptResolve; var captured = new Promise(function(resolve) { keptResolve = resolve; }); var capturedValue = 0; captured.then(function(v) { capturedValue = v; });",
    )?;
    let resolving_snapshot = realm.snapshot()?;
    realm.restore(&resolving_snapshot)?;
    realm.collect_minor()?;
    eval(&mut realm, "keptResolve(42);")?;
    assert_eq!(eval(&mut realm, "capturedValue")?, "42");
    Ok(())
}
#[test]
fn promise_all_statics_and_receiver() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.1, §27.2.4.2, §27.2.4.3, §27.2.4.5, §27.2.4.8, §27.2.4.9.
    assert_eq!(
        eval(
            &mut realm,
            "typeof Promise.all === 'function' && typeof Promise.allSettled === 'function' && typeof Promise.any === 'function' && typeof Promise.race === 'function' && typeof Promise.try === 'function' && typeof Promise.withResolvers === 'function' && typeof Promise.prototype.finally === 'function' && Promise.all.length === 1 && Promise.withResolvers.length === 0 && Promise.prototype.finally.length === 1",
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn promise_all_fulfillment_rejection_and_iteration() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.1 and §27.2.4.1.2.
    eval(
        &mut realm,
        "var allOut = ''; Promise.all([Promise.resolve(1), 2, Promise.resolve(3)]).then(function(values) { allOut = values.join(',') + '|' + values.length; });",
    )?;
    assert_eq!(eval(&mut realm, "allOut")?, "1,2,3|3");

    eval(
        &mut realm,
        "var emptyAll = ''; Promise.all([]).then(function(values) { emptyAll = Array.isArray(values) && values.length === 0 ? 'empty' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "emptyAll")?, "empty");

    eval(
        &mut realm,
        "var allReject = ''; Promise.all([Promise.resolve(1), Promise.reject('boom'), Promise.reject('late')]).then(function() { allReject = 'fulfilled'; }, function(reason) { allReject = 'rejected:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "allReject")?, "rejected:boom");

    // Index order is preserved even when a later element settles first.
    eval(
        &mut realm,
        "var resolvers = []; var orderOut = ''; var pending = [new Promise(function(res) { resolvers.push(res); }), new Promise(function(res) { resolvers.push(res); })]; Promise.all(pending).then(function(values) { orderOut = values.join(','); }); resolvers[1]('second'); resolvers[0]('first');",
    )?;
    assert_eq!(eval(&mut realm, "orderOut")?, "first,second");

    // Sparse input arrays still contribute holes as undefined elements.
    eval(
        &mut realm,
        "var sparseOut = ''; Promise.all([, 7]).then(function(values) { sparseOut = String(values.length) + ':' + String(values[0] === undefined) + ':' + String(values[1]); });",
    )?;
    assert_eq!(eval(&mut realm, "sparseOut")?, "2:true:7");

    // Custom iterables are consumed through their own iterator protocol.
    eval(
        &mut realm,
        "var custom = { }; custom[Symbol.iterator] = function() { var index = 0; return { next: function() { index += 1; return index <= 2 ? { value: index * 10, done: false } : { value: undefined, done: true }; } }; }; var customOut = ''; Promise.all(custom).then(function(values) { customOut = values.join(','); });",
    )?;
    assert_eq!(eval(&mut realm, "customOut")?, "10,20");

    // A non-iterable argument rejects the result promise instead of throwing.
    eval(
        &mut realm,
        "var nonIter = ''; var captured = Promise.all(5); captured.then(function() { nonIter = 'fulfilled'; }, function(error) { nonIter = error instanceof TypeError ? 'typeerror' : 'other'; });",
    )?;
    assert_eq!(eval(&mut realm, "nonIter")?, "typeerror");
    assert_eq!(eval(&mut realm, "captured instanceof Promise")?, "true");

    // Iterator closing: a next() method throwing mid-iteration rejects with the
    // original error and still calls return (ECMA-262 §7.4.11).
    eval(
        &mut realm,
        "var closed = 'no'; var evilIter = { }; evilIter[Symbol.iterator] = function() { var index = 0; return { next: function() { index += 1; if (index === 1) { return { value: 1, done: false }; } throw new TypeError('nextfail'); }, 'return': function() { closed = 'yes'; return {}; } }; }; var evilOut = ''; Promise.all(evilIter).then(function() { evilOut = 'fulfilled'; }, function(error) { evilOut = error instanceof TypeError && error.message === 'nextfail' ? 'typeerror' : 'other'; });",
    )?;
    assert_eq!(eval(&mut realm, "evilOut")?, "typeerror");
    assert_eq!(eval(&mut realm, "closed")?, "yes");

    // A thenable whose then property is not callable is a plain value.
    eval(
        &mut realm,
        "var plainThenable = ''; Promise.all([{ then: 5 }]).then(function(values) { plainThenable = typeof values[0] === 'object' && values[0].then === 5 ? 'plain' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "plainThenable")?, "plain");

    // A throwing done getter sets [[Done]], so the iterator is NOT closed.
    eval(
        &mut realm,
        "var closedTwo = 'no'; var doneIter = { }; doneIter[Symbol.iterator] = function() { return { next: function() { return { get done() { throw new TypeError('done'); }, value: 1 }; }, 'return': function() { closedTwo = 'yes'; return {}; } }; }; var doneOut = ''; Promise.all(doneIter).then(function() { doneOut = 'fulfilled'; }, function(error) { doneOut = error.message; });",
    )?;
    assert_eq!(eval(&mut realm, "doneOut")?, "done");
    assert_eq!(eval(&mut realm, "closedTwo")?, "no");
    Ok(())
}
#[test]
fn promise_all_settled_shape_and_never_rejects() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.2 and §27.2.4.2.1.
    eval(
        &mut realm,
        "var settledOut = ''; Promise.allSettled([Promise.resolve(1), Promise.reject('no'), 3]).then(function(values) { settledOut = values.map(function(entry) { var extra = entry.status === 'fulfilled' ? entry.value : entry.reason; return entry.status + ':' + extra; }).join('|'); });",
    )?;
    assert_eq!(
        eval(&mut realm, "settledOut")?,
        "fulfilled:1|rejected:no|fulfilled:3"
    );
    eval(
        &mut realm,
        "var settledEmpty = ''; Promise.allSettled([]).then(function(values) { settledEmpty = values.length === 0 ? 'empty' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "settledEmpty")?, "empty");
    Ok(())
}
#[test]
fn promise_any_aggregate_error_and_first_fulfillment() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.3, §27.2.4.3.1, and §20.5.7.
    eval(
        &mut realm,
        "var anyOut = ''; Promise.any([Promise.reject('x'), Promise.resolve('win'), Promise.resolve('late')]).then(function(value) { anyOut = 'ok:' + value; }, function() { anyOut = 'rejected'; });",
    )?;
    assert_eq!(eval(&mut realm, "anyOut")?, "ok:win");

    eval(
        &mut realm,
        "var anyErr = ''; Promise.any([Promise.reject('a'), Promise.reject('b')]).then(function() { anyErr = 'fulfilled'; }, function(error) { anyErr = (error instanceof AggregateError) + '|' + error.name + '|' + error.errors.join(',') + '|' + error.message; });",
    )?;
    assert_eq!(eval(&mut realm, "anyErr")?, "true|AggregateError|a,b|");

    eval(
        &mut realm,
        "var anyEmpty = ''; Promise.any([]).then(function() { anyEmpty = 'fulfilled'; }, function(error) { anyEmpty = (error instanceof AggregateError) && error.errors.length === 0 ? 'empty' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "anyEmpty")?, "empty");
    Ok(())
}
#[test]
fn promise_race_first_settlement_and_pending() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.5 and §27.2.4.5.1.
    eval(
        &mut realm,
        "var raceOut = ''; Promise.race([Promise.resolve('fast'), new Promise(function() {})]).then(function(value) { raceOut = 'ok:' + value; });",
    )?;
    assert_eq!(eval(&mut realm, "raceOut")?, "ok:fast");

    eval(
        &mut realm,
        "var raceReject = ''; Promise.race([new Promise(function() {}), Promise.reject('first')]).then(function() { raceReject = 'fulfilled'; }, function(reason) { raceReject = 'no:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "raceReject")?, "no:first");

    eval(
        &mut realm,
        "var racePend = 'pending'; Promise.race([]).then(function() { racePend = 'fulfilled'; }, function() { racePend = 'rejected'; });",
    )?;
    assert_eq!(eval(&mut realm, "racePend")?, "pending");

    // Values pass through promiseResolve: non-promise values participate.
    eval(
        &mut realm,
        "var racePlain = ''; Promise.race([9]).then(function(value) { racePlain = String(value); });",
    )?;
    assert_eq!(eval(&mut realm, "racePlain")?, "9");
    Ok(())
}
#[test]
fn promise_try_with_resolvers_surface() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.4.8. A throwing callback rejects; arguments pass through.
    eval(
        &mut realm,
        "var tryOut = ''; Promise.try(function(a, b) { return a + b; }, 2, 3).then(function(value) { tryOut = String(value); });",
    )?;
    assert_eq!(eval(&mut realm, "tryOut")?, "5");

    eval(
        &mut realm,
        "var tryThrow = ''; Promise.try(function() { throw 'sync'; }).then(function() { tryThrow = 'fulfilled'; }, function(reason) { tryThrow = 'caught:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "tryThrow")?, "caught:sync");

    // A non-callable callback is a rejection, not a synchronous throw.
    eval(
        &mut realm,
        "var tryNonCallable = ''; var tryResult = Promise.try(5); tryResult.then(function() { tryNonCallable = 'fulfilled'; }, function(error) { tryNonCallable = error instanceof TypeError ? 'typeerror' : 'other'; });",
    )?;
    assert_eq!(eval(&mut realm, "tryNonCallable")?, "typeerror");

    // Returned thenables are adopted through PromiseResolve.
    eval(
        &mut realm,
        "var tryThenable = ''; Promise.try(function() { return Promise.resolve('deep'); }).then(function(value) { tryThenable = value; });",
    )?;
    assert_eq!(eval(&mut realm, "tryThenable")?, "deep");

    // Spec: ECMA-262 §27.2.4.9.
    eval(
        &mut realm,
        "var wr = Promise.withResolvers(); var wrOut = ''; wr.promise.then(function(value) { wrOut = 'res:' + value; }); wr.resolve('go');",
    )?;
    assert_eq!(eval(&mut realm, "wrOut")?, "res:go");
    assert_eq!(
        eval(
            &mut realm,
            "wr.promise instanceof Promise && typeof wr.resolve === 'function' && typeof wr.reject === 'function'",
        )?,
        "true"
    );
    eval(
        &mut realm,
        "var wr2 = Promise.withResolvers(); var wrReject = ''; wr2.promise.then(function() { wrReject = 'fulfilled'; }, function(reason) { wrReject = 'rej:' + reason; }); wr2.reject('stop');",
    )?;
    assert_eq!(eval(&mut realm, "wrReject")?, "rej:stop");
    Ok(())
}
#[test]
fn promise_finally_passthrough_and_override() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §27.2.5.3.
    eval(
        &mut realm,
        "var finOut = []; Promise.resolve(7).finally(function() { finOut.push('cleanup'); }).then(function(value) { finOut.push('value:' + value); });",
    )?;
    assert_eq!(eval(&mut realm, "finOut.join(',')")?, "cleanup,value:7");

    eval(
        &mut realm,
        "var finRej = ''; Promise.reject('bad').finally(function() {}).then(function() { finRej = 'fulfilled'; }, function(reason) { finRej = 'rejected:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "finRej")?, "rejected:bad");

    // A throwing onFinally overrides the original settlement.
    eval(
        &mut realm,
        "var finThrow = ''; Promise.resolve(1).finally(function() { throw 'override'; }).then(function() { finThrow = 'fulfilled'; }, function(reason) { finThrow = 'rej:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "finThrow")?, "rej:override");

    // A promise returned from onFinally is awaited before passthrough.
    eval(
        &mut realm,
        "var finWait = 'early'; Promise.resolve('v').finally(function() { return Promise.resolve('ignored'); }).then(function(value) { finWait = 'value:' + value; });",
    )?;
    assert_eq!(eval(&mut realm, "finWait")?, "value:v");

    // A rejected promise returned from onFinally overrides fulfillment.
    eval(
        &mut realm,
        "var finChainRej = ''; Promise.resolve(1).finally(function() { return Promise.reject('chain'); }).then(function() { finChainRej = 'fulfilled'; }, function(reason) { finChainRej = 'rej:' + reason; });",
    )?;
    assert_eq!(eval(&mut realm, "finChainRej")?, "rej:chain");

    // Non-callable onFinally is passed through directly.
    eval(
        &mut realm,
        "var finNonCallable = ''; Promise.resolve(4).finally(undefined).then(function(value) { finNonCallable = String(value); });",
    )?;
    assert_eq!(eval(&mut realm, "finNonCallable")?, "4");

    // The receiver check is IsObject: primitives are rejected synchronously.
    assert!(
        eval(
            &mut realm,
            "Promise.prototype.finally.call(5, function() {})"
        )
        .is_err()
    );
    Ok(())
}
#[test]
fn async_from_sync_iterator_closes_on_rejected_value_promises() -> Result<(), VmError> {
    let mut realm = realm()?;
    // `for await` reaches the sync iterable through the async-from-sync
    // wrapper, whose continuation closes the sync iterator when an
    // unfinished result's value promise rejects (ECMA-262 §27.1.4.4
    // `closeOnRejection`).
    eval(
        &mut realm,
        "var log = []; var counter = { [Symbol.iterator]() { return { next() { return { value: Promise.reject('boom'), done: false }; }, return() { log.push('close'); return { value: undefined, done: true }; } }; } }; (async function() { try { for await (var x of counter); } catch (e) { log.push('caught:' + e); } })();",
    )?;
    assert_eq!(eval(&mut realm, "log.join('|')")?, "close|caught:boom");
    // `yield*` inlines the same wrapper for sync iterables: the rejected
    // value promise closes the inner iterator and rejects the queue head.
    eval(
        &mut realm,
        "var log2 = []; function Reject() {} var inner = { [Symbol.iterator]() { return { next() { return { value: Promise.reject(new Reject()), done: false }; }, return() { log2.push('close'); return { done: true }; } }; } }; async function* g() { yield* inner; } var gi = g(); var seen; gi.next().then(function() { log2.push('fulfilled'); }, function(e) { seen = e; log2.push('rejected:' + (e instanceof Reject)); }); gi.next().then(function(r) { log2.push('after:' + r.done + ':' + r.value); });",
    )?;
    assert_eq!(
        eval(&mut realm, "log2.join('|')")?,
        "close|rejected:true|after:true:undefined"
    );
    // A poisoned result wrapper (`PromiseResolve` throws) closes the
    // sync iterator and rejects with the poison reason, not a TypeError.
    eval(
        &mut realm,
        "var log3 = []; function Poison() {} var poison = new Poison(); var bad = { [Symbol.iterator]() { return { next() { var p = Promise.resolve('FAIL'); Object.defineProperty(p, 'constructor', { get: function() { throw poison; } }); return { value: p, done: false }; }, return() { log3.push('close'); return { done: true }; } }; } }; async function* g2() { yield* bad; } g2().next().then(function() { log3.push('fulfilled'); }, function(e) { log3.push(e === poison ? 'poison' : 'other'); });",
    )?;
    assert_eq!(eval(&mut realm, "log3.join('|')")?, "close|poison");
    Ok(())
}
#[test]
fn async_from_sync_iterator_delegated_return_and_throw_close() -> Result<(), VmError> {
    let mut realm = realm()?;
    // A delegated return completion awaits the inner result's value before
    // the return completion resumes the generator (ECMA-262 §14.4.4
    // YieldDelegate, async kind).
    eval(
        &mut realm,
        "var obj = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { return { value: Promise.resolve(42), done: true }; } }; } }; async function* g() { yield* obj; } var gi = g(); var out = []; gi.next().then(function() { return gi.return(); }).then(function(r) { out.push(r.done + ':' + r.value); });",
    )?;
    assert_eq!(eval(&mut realm, "out.join('|')")?, "true:42");
    // A missing sync `throw` closes the iterator with a normal completion;
    // an abrupt close replaces the mandated TypeError.
    eval(
        &mut realm,
        "var log = []; function CloseError() {} var closeError = new CloseError(); var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, get return() { log.push('get'); throw closeError; } }; } }; async function* h() { yield* it; } var hi = h(); var err; hi.next().then(function() { return hi.throw('nope'); }).then(function() { log.push('fulfilled'); }, function(e) { err = e; log.push(e === closeError ? 'close-error' : 'other'); });",
    )?;
    assert_eq!(eval(&mut realm, "log.join('|')")?, "get|close-error");
    // A clean close still raises the fresh TypeError that reports the
    // protocol violation.
    eval(
        &mut realm,
        "var log2 = []; var clean = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { log2.push('close'); return { done: true }; } }; } }; async function* k() { yield* clean; } var ki = k(); ki.next().then(function() { return ki.throw('nope'); }).then(function() { log2.push('fulfilled'); }, function(e) { log2.push(e instanceof TypeError ? 'type-error' : 'other'); });",
    )?;
    assert_eq!(eval(&mut realm, "log2.join('|')")?, "close|type-error");
    Ok(())
}
#[test]
fn aggregate_error_constructor_shape_and_iterable() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §20.5.7.1.1 and §20.5.7.3–4.
    assert_eq!(
        eval(
            &mut realm,
            "typeof AggregateError === 'function' && AggregateError.length === 2 && Object.getPrototypeOf(AggregateError.prototype) === Error.prototype",
        )?,
        "true"
    );
    eval(
        &mut realm,
        "var agg = new AggregateError([1, 2], 'msg'); var aggOut = (agg instanceof AggregateError) + '|' + (agg instanceof Error) + '|' + agg.name + '|' + agg.message + '|' + agg.errors.join(',') + '|' + Object.keys(agg).join(',');",
    )?;
    assert_eq!(
        eval(&mut realm, "aggOut")?,
        "true|true|AggregateError|msg|1,2|"
    );

    // errors is non-enumerable but writable and configurable.
    assert_eq!(
        eval(
            &mut realm,
            "var aggAttrs = ''; agg.errors = [9]; var rewrote = agg.errors[0] === 9; delete agg.errors; var deleted = agg.errors === undefined; aggAttrs = rewrote && deleted && Object.keys(agg).indexOf('errors') === -1 ? 'ok' : 'bad'; aggAttrs",
        )?,
        "ok"
    );

    // message omitted: no own message property; inherited "" surfaces.
    eval(
        &mut realm,
        "var aggNoMsg = new AggregateError([]); var aggNoMsgOut = Object.prototype.hasOwnProperty.call(aggNoMsg, 'message') === false && aggNoMsg.message === '' ? 'ok' : 'bad';",
    )?;
    assert_eq!(eval(&mut realm, "aggNoMsgOut")?, "ok");

    // cause is installed from options.
    eval(
        &mut realm,
        "var aggCause = new AggregateError([], 'm', { cause: 'why' }); var aggCauseOut = aggCause.cause;",
    )?;
    assert_eq!(eval(&mut realm, "aggCauseOut")?, "why");

    // Called as a plain function the constructor still constructs.
    eval(
        &mut realm,
        "var aggCall = AggregateError([3]); var aggCallOut = aggCall instanceof AggregateError && aggCall.errors[0] === 3 ? 'ok' : 'bad';",
    )?;
    assert_eq!(eval(&mut realm, "aggCallOut")?, "ok");

    // Non-iterable errors argument throws a TypeError synchronously.
    assert!(eval(&mut realm, "new AggregateError(5)").is_err());
    Ok(())
}
#[test]
fn promise_species_constructor_lookup_and_fallback() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §7.3.22. The constructor property is read; undefined falls
    // back to the intrinsic; a non-object constructor throws a TypeError.
    // Constructor undefined falls back to %Promise% without throwing.
    eval(
        &mut realm,
        "var speciesFallback = ''; var noCtor = Promise.resolve(9); Object.defineProperty(noCtor, 'constructor', { value: undefined, writable: true, configurable: true }); noCtor.then(function(value) { speciesFallback = 'ran:' + value; });",
    )?;
    assert_eq!(eval(&mut realm, "speciesFallback")?, "ran:9");
    eval(
        &mut realm,
        "var speciesError = 'notyet'; var badCtor = Promise.resolve(1); Object.defineProperty(badCtor, 'constructor', { value: 5, writable: true, configurable: true }); try { badCtor.then(function() {}); } catch (error) { speciesError = error instanceof TypeError ? 'typeerror' : 'other'; }",
    )?;
    assert_eq!(eval(&mut realm, "speciesError")?, "typeerror");

    // The inherited species getter makes a subclass the derived-promise constructor.
    eval(
        &mut realm,
        "class SubC extends Promise {} var subDerived = new SubC(function(res) { res(1); }).then(function(v) { return v; }); var subDerivedOut = (subDerived instanceof Promise) && (subDerived instanceof SubC) ? 'ok' : 'bad';",
    )?;
    assert_eq!(eval(&mut realm, "subDerivedOut")?, "ok");

    // Null species selects the intrinsic %Promise%; any other non-constructor
    // value is a TypeError.
    eval(
        &mut realm,
        "class SubNull extends Promise {} Object.defineProperty(SubNull, Symbol.species, { value: null }); var nullDerived = new SubNull(function(res) { res(1); }).then(function(v) { return v; }); var nullSpeciesOut = (nullDerived instanceof Promise) && !(nullDerived instanceof SubNull) ? 'ok' : 'bad';",
    )?;
    assert_eq!(eval(&mut realm, "nullSpeciesOut")?, "ok");
    eval(
        &mut realm,
        "class SubBadSpecies extends Promise {} Object.defineProperty(SubBadSpecies, Symbol.species, { value: 5 }); var badSpeciesOut = 'notyet'; try { new SubBadSpecies(function(res) { res(1); }).then(function(v) { return v; }); } catch (error) { badSpeciesOut = error instanceof TypeError ? 'typeerror' : 'other'; }",
    )?;
    assert_eq!(eval(&mut realm, "badSpeciesOut")?, "typeerror");
    Ok(())
}
#[test]
fn promise_combinators_survive_snapshot_and_gc() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Combinator state cells and element closures must survive checkpoints.
    eval(
        &mut realm,
        "var comboResolvers = []; var comboOut = ''; var comboPending = [new Promise(function(res) { comboResolvers.push(res); }), new Promise(function(res) { comboResolvers.push(res); })]; Promise.all(comboPending).then(function(values) { comboOut = values.join('+'); });",
    )?;
    let saved = realm.snapshot()?;
    realm.restore(&saved)?;
    eval(&mut realm, "comboResolvers[0]('alpha')")?;
    realm.collect_minor()?;
    eval(&mut realm, "comboResolvers[1]('beta')")?;
    assert_eq!(eval(&mut realm, "comboOut")?, "alpha+beta");

    // finally chains survive too.
    eval(
        &mut realm,
        "var finRes; var finSnap = ''; new Promise(function(res) { finRes = res; }).finally(function() {}).then(function(value) { finSnap = 'done:' + value; });",
    )?;
    let saved_two = realm.snapshot()?;
    realm.restore(&saved_two)?;
    eval(&mut realm, "finRes('through')")?;
    assert_eq!(eval(&mut realm, "finSnap")?, "done:through");
    realm.collect_major()?;
    assert_eq!(eval(&mut realm, "finSnap")?, "done:through");
    Ok(())
}
#[test]
fn inherited_empty_array_index_setter_does_not_recurse() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "Object.defineProperty(Array.prototype, 0, { set: function() {} }); var a = []; a[0] = 42;",
    )?;
    // The inherited setter is terminal: it does not create an own element
    // on the receiver, and the empty setter invocation completes normally.
    assert_eq!(eval(&mut realm, "typeof a[0]")?, "undefined");
    Ok(())
}
#[test]
fn inherited_array_index_setter_is_called_once_with_receiver() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var calls = 0; var receiverOk = false; var thrownOk = false; var a = []; Object.defineProperty(Array.prototype, 0, { set: function(value) { calls++; receiverOk = this === a && value === 42; throw 'boom'; }, configurable: true }); try { a[0] = 42; } catch (error) { thrownOk = error === 'boom'; }",
    )?;
    assert_eq!(
        eval(
            &mut realm,
            "calls === 1 && receiverOk && thrownOk && a[0] === undefined"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn promise_combinator_result_arrays_bypass_index_setters() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var setterCalls = 0; Object.defineProperty(Array.prototype, 0, { set: function() { setterCalls++; }, configurable: true }); var allOut = 'pending'; Promise.all([42]).then(function(values) { allOut = setterCalls === 0 && values[0] === 42 && values.length === 1 ? 'ok' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "allOut")?, "ok");
    eval(
        &mut realm,
        "setterCalls = 0; var settledOut = 'pending'; Promise.allSettled([43]).then(function(values) { settledOut = setterCalls === 0 && values[0].status === 'fulfilled' && values[0].value === 43 && values.length === 1 ? 'ok' : 'bad'; });",
    )?;
    assert_eq!(eval(&mut realm, "settledOut")?, "ok");
    Ok(())
}
#[test]
fn spec_internal_array_creation_bypasses_index_setters() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var setterCalls = 0; Object.defineProperty(Array.prototype, 0, { set: function() { setterCalls++; }, configurable: true }); var literal = [1]; var constructed = Array('x'); var keys = Object.keys({a: 1}); var mapped = [2].map(function(value) { return value; }); var internalOk = literal[0] === 1 && constructed[0] === 'x' && keys[0] === 'a' && mapped[0] === 2 && setterCalls === 0;",
    )?;
    assert_eq!(eval(&mut realm, "internalOk")?, "true");
    Ok(())
}
#[test]
fn object_result_objects_bypass_inherited_data_setters() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var source = { resultKey: 9 }; var setterCalls = 0; function countedSetter() { setterCalls++; } var setterDesc = Object.create(null); setterDesc.set = countedSetter; setterDesc.configurable = true; Object.defineProperty(Object.prototype, 'resultKey', setterDesc); Object.defineProperty(Array.prototype, '0', setterDesc); Object.defineProperty(Object.prototype, 'value', setterDesc); var descriptor = Object.getOwnPropertyDescriptor(source, 'resultKey'); var descriptors = Object.getOwnPropertyDescriptors(source); var entries = Object.entries(source); var values = Object.values(source); var reflectDescriptor = Reflect.getOwnPropertyDescriptor(source, 'resultKey'); var ownKeys = Reflect.ownKeys(source); var objectResultsOk = setterCalls === 0 && descriptor.value === 9 && descriptors.resultKey.value === 9 && entries[0][0] === 'resultKey' && entries[0][1] === 9 && values[0] === 9 && reflectDescriptor.value === 9 && ownKeys[0] === 'resultKey';",
    )?;
    assert_eq!(eval(&mut realm, "objectResultsOk")?, "true");
    Ok(())
}
#[test]
fn with_call_resolves_a_proxy_binding_once() -> Result<(), VmError> {
    let mut realm = realm()?;
    // A missing with-binding consults `has` once and does not read
    // @@unscopables (ECMA-262 object-environment HasBinding).
    assert_eq!(
        eval(
            &mut realm,
            "var log = []; var proxy = new Proxy({}, { has(t, pk) { log.push('has:' + String(pk)); return Reflect.has(t, pk); }, get(t, pk, r) { log.push('get:' + String(pk)); return Reflect.get(t, pk, r); } }); with (proxy) { Object(); } log.join(',')"
        )?,
        "has:Object"
    );
    // A present binding is HasBinding (`has`, then @@unscopables) followed
    // by one GetBindingValue (`has`, then `get`). The call does not
    // resolve the name a second time.
    assert_eq!(
        eval(
            &mut realm,
            "log = []; var present = new Proxy({ Object }, { has(t, pk) { log.push('has:' + String(pk)); return Reflect.has(t, pk); }, get(t, pk, r) { log.push('get:' + String(pk)); return Reflect.get(t, pk, r); } }); with (present) { Object(); } log.join(',')"
        )?,
        "has:Object,get:Symbol(Symbol.unscopables),has:Object,get:Object"
    );
    Ok(())
}
#[test]
fn module_for_await_using_disposes_each_iteration_binding() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Each iteration gets its own binding, and `@@asyncDispose` runs
    // before the next iteration's body. A shared binding would make every
    // closure return the last id, and disposal after the loop would leave
    // the second body seeing an empty log.
    let result = realm.eval_module(
        "var log = [];
        function resource(id) {
          return { id: id, [Symbol.asyncDispose]() { log.push('d' + id); } };
        }
        var seen = [];
        var closed = [];
        for (await using x of [resource(1), resource(2), resource(3)]) {
          seen.push(log.join('-') + ':b' + x.id);
          closed.push(function () { return x.id; });
        }
        seen.join(',') + '|' + log.join(',') + '|' + closed[0]() + closed[1]() + closed[2]()",
    )?;
    assert_eq!(result.value, ":b1,d1:b2,d1-d2:b3|d1,d2,d3|123");
    Ok(())
}
#[test]
fn shadow_realm_has_spec_shape_and_validates_its_receiver() -> Result<(), VmError> {
    let mut realm = shadow_realm_realm()?;
    assert_eq!(
        eval(
            &mut realm,
            "var descriptor = Object.getOwnPropertyDescriptor(globalThis, 'ShadowRealm');
             [descriptor.enumerable, descriptor.writable, descriptor.configurable,
              ShadowRealm.length, ShadowRealm.name].join(',')"
        )?,
        "false,true,true,0,ShadowRealm"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var evaluateDescriptor = Object.getOwnPropertyDescriptor(ShadowRealm.prototype, 'evaluate');
             [evaluateDescriptor.enumerable, evaluateDescriptor.writable,
              ShadowRealm.prototype.evaluate.length, ShadowRealm.prototype.evaluate.name].join(',')"
        )?,
        "false,true,1,evaluate"
    );
    assert_eq!(
        eval(
            &mut realm,
            "Object.getPrototypeOf(new ShadowRealm()) === ShadowRealm.prototype"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "try { ShadowRealm(); 'called' } catch (e) { e instanceof TypeError }"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "try { new ShadowRealm.prototype.evaluate(''); 'constructed' }
             catch (e) { e instanceof TypeError }"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "try { ShadowRealm.prototype.evaluate.call({}, '1'); 'ran' }
             catch (e) { e instanceof TypeError }"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn shadow_realm_evaluate_crosses_primitives_and_wraps_errors() -> Result<(), VmError> {
    let mut realm = shadow_realm_realm()?;
    assert_eq!(
        eval(
            &mut realm,
            "var sr = new ShadowRealm(); sr.evaluate('1 + 1')"
        )?,
        "2"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var inner = new ShadowRealm(); inner.evaluate('var probe = 5; typeof probe')"
        )?,
        "number"
    );
    // The script's `var` binding lives in the ShadowRealm's own global.
    assert_eq!(eval(&mut realm, "typeof probe")?, "undefined");
    assert_eq!(
        eval(
            &mut realm,
            "var objects = new ShadowRealm();
             try { objects.evaluate('globalThis'); 'returned' }
             catch (e) { e.name + ':' + (e instanceof TypeError) }"
        )?,
        "TypeError:true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var badSyntax = new ShadowRealm();
             try { badSyntax.evaluate('...'); 'parsed' } catch (e) { e.name }"
        )?,
        "SyntaxError"
    );
    // A throw from inside the realm becomes a caller-realm TypeError.
    assert_eq!(
        eval(
            &mut realm,
            "var throwing = new ShadowRealm();
             try { throwing.evaluate('throw new RangeError(\"boom\")'); 'normal' }
             catch (e) { e.name + ':' + (e instanceof TypeError) }"
        )?,
        "TypeError:true"
    );
    Ok(())
}
#[test]
fn shadow_realm_wrapped_functions_round_trip_and_stay_opaque() -> Result<(), VmError> {
    let mut realm = shadow_realm_realm()?;
    assert_eq!(
        eval(
            &mut realm,
            "var sr = new ShadowRealm();
             var double = sr.evaluate('(x) => x * 2');
             typeof double + ':' + double(21)"
        )?,
        "function:42"
    );
    // WrappedFunctionCreate derives the wrapper from the caller realm.
    assert_eq!(
        eval(
            &mut realm,
            "Object.getPrototypeOf(double) === Function.prototype"
        )?,
        "true"
    );
    // The target's own properties never cross the boundary, but the
    // function still observes them in its own realm.
    assert_eq!(
        eval(
            &mut realm,
            "var secret = sr.evaluate('function inner() { return inner.hidden; } inner.hidden = 9; inner');
             secret.hidden === undefined && secret()"
        )?,
        "9"
    );
    // Every crossing creates a new wrapper, even for the same target.
    assert_eq!(
        eval(
            &mut realm,
            "sr.evaluate('function same() {}') !== sr.evaluate('same')"
        )?,
        "true"
    );
    // Callable arguments are wrapped into the target realm; primitives
    // cross unchanged and callable results are wrapped back.
    assert_eq!(
        eval(
            &mut realm,
            "var apply = sr.evaluate('(f, x) => f(x) + 1');
             apply((n) => n * 3, 4)"
        )?,
        "13"
    );
    // Non-callable objects are rejected in both directions.
    assert_eq!(
        eval(
            &mut realm,
            "try { double({}) } catch (e) { e instanceof TypeError }"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var leaky = sr.evaluate('() => globalThis');
             try { leaky() } catch (e) { e instanceof TypeError }"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn shadow_realm_import_value_uses_the_module_loader() -> Result<(), VmError> {
    let mut realm = shadow_realm_realm()?;
    realm.set_script_referrer("/entry.js");
    realm.set_module_loader(|id| match id {
        "/value.js" => Ok("export var x = 1;".to_owned()),
        "/missing.js" => Ok("export var y = 2;".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "const r = new ShadowRealm();
             const pending = r.importValue('./value.js', 'x');
             const sync = typeof r;
             const x = await pending;
             const after = typeof r;
             let rejected = false;
             try { await r.importValue('./missing.js', 'x'); }
             catch (e) { rejected = e instanceof TypeError; }
             x + ':' + sync + ':' + after + ':' + rejected"
                .to_owned(),
        )],
        "/entry.js",
    )?;
    assert_eq!(value.value, "1:object:object:true");
    Ok(())
}
/// Spec: proposal-decorators context objects and `addInitializer` timing.
///
/// Static method initializers run after every static method is assigned and
/// before static fields. Instance method initializers run at construction
/// before fields. Field initializers returned by decorators chain
/// closest-first, then that field's extra initializers run. Class extra
/// initializers run after static fields, with `this` set to the class.
#[test]
fn decorator_add_initializer_timing() -> Result<(), VmError> {
    let mut realm = realm()?;
    let log = realm.eval(
        r#"
        var log = [];
        function cls(value, ctx) {
          log.push("cls:" + ctx.kind + ":" + ctx.name + ":" + (ctx.static === undefined));
          ctx.addInitializer(function () { log.push("cls-init:" + this.name + ":" + this.y); });
        }
        function meth(value, ctx) {
          log.push("meth:" + ctx.kind + ":" + ctx.name + ":" + ctx.static + ":" + ctx.private);
          ctx.addInitializer(function () { log.push("meth-init:" + ctx.name); });
          return function () { return value.call(this) + 1; };
        }
        function fld(value, ctx) {
          log.push("fld:" + ctx.kind + ":" + ctx.name + ":" + ctx.static);
          ctx.addInitializer(function () { log.push("fld-extra:" + ctx.name); });
          return function (init) { log.push("fld-wrap:" + ctx.name + ":" + init); return init + 10; };
        }
        function late(value, ctx) {
          var add = ctx.addInitializer;
          return function (init) {
            this.fire = function () { add(function () {}); };
            return init;
          };
        }
        function add1(value, ctx) { return function (v) { return v + 1; }; }
        function mul2(value, ctx) { return function (v) { return v * 2; }; }
        @cls
        class C {
          @fld static y = (log.push("y-expr"), 2);
          @meth static s() { return 1; }
          @meth m() { return 3; }
          @fld x = (log.push("x-expr"), 4);
          @late z = 0;
          @add1 @mul2 w = 3;
        }
        log.push("defined:" + C.y + ":" + C.s());
        var c = new C();
        log.push("made:" + c.x + ":" + c.m() + ":" + c.w);
        var threw = false;
        try { c.fire(); } catch (e) { threw = e instanceof TypeError; }
        log.push("late:" + threw);
        log.join("|")
        "#,
    )?
    .value;
    assert_eq!(
        log,
        "meth:method:s:true:false|\
meth:method:m:false:false|\
fld:field:y:true|\
meth-init:s|\
y-expr|\
fld-wrap:y:2|\
fld-extra:y|\
fld:field:x:false|\
cls:class:C:true|\
cls-init:C:12|\
defined:12:2|\
meth-init:m|\
x-expr|\
fld-wrap:x:4|\
fld-extra:x|\
made:14:4:7|\
late:true"
    );
    let bad = realm.eval("function bad(v, ctx) { return 1; } class B { @bad m() {} }");
    match bad {
        Err(VmError::Exception { name, .. }) if name == "TypeError" => {}
        other => {
            return Err(VmError::Host(format!(
                "expected TypeError from a method decorator, got {other:?}"
            )));
        }
    }
    assert_eq!(realm.eval("class D { x = 1 } new D().x")?.value, "1");
    Ok(())
}
