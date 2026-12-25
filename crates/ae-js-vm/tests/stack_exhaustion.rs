//! Recursion a page can drive through native code ends in a catchable
//! `RangeError`, never in a stack overflow, which would abort the process and
//! with it this whole test binary. Every script runs on an ordinary test
//! thread, whose stack is smaller than the one that runs a page.

type TestResult = Result<(), Box<dyn std::error::Error>>;

const EXHAUSTED: &str = "RangeError: Maximum call stack size exceeded";

/// Runs every script in one realm. Each must throw the stack error to script,
/// and the realm must keep working afterwards.
fn assert_exhausts(cases: &[(&str, &str)]) -> TestResult {
    let mut realm = ae_js_vm::Realm::new()?;
    for (name, body) in cases {
        let source = format!(
            "(function () {{
                 try {{ {body} }} catch (error) {{ return String(error); }}
                 return 'completed';
             }})()"
        );
        assert_eq!(realm.eval(&source)?.value, EXHAUSTED, "{name}");
        assert_eq!(
            realm
                .eval("[3, 1, 2].sort(function (a, b) { return a - b; }).join()")?
                .value,
            "1,2,3",
            "realm after {name}"
        );
    }
    Ok(())
}

fn eval(source: &str) -> Result<String, Box<dyn std::error::Error>> {
    Ok(ae_js_vm::Realm::new()?.eval(source)?.value)
}

/// An object whose prototype is a proxy over the object itself. ECMA-262
/// §10.1.2.1 stops its cycle check at the first proxy, so this is legal.
const SELF_PROXY: &str = "var o = {}; Object.setPrototypeOf(o, new Proxy(o, {}));";

#[test]
fn a_prototype_cycle_through_a_proxy_throws() -> TestResult {
    let through = |body: &str| format!("{SELF_PROXY} {body}");
    let cases = [
        ("get", through("o.missing;")),
        ("set", through("o.missing = 1;")),
        ("has", through("'missing' in o;")),
        ("call", through("o.missing();")),
        ("string conversion", through("o + '';")),
        ("Reflect.get", through("Reflect.get(o, 'missing');")),
        ("Reflect.set", through("Reflect.set(o, 'missing', 1);")),
        ("Reflect.has", through("Reflect.has(o, 'missing');")),
        ("isPrototypeOf", through("({}).isPrototypeOf(o);")),
        (
            "with",
            through("Function('o', 'with (o) { missing; }')(o);"),
        ),
        (
            "two objects",
            "var a = {}, b = {};
             Object.setPrototypeOf(a, new Proxy(b, {}));
             Object.setPrototypeOf(b, new Proxy(a, {}));
             a.missing;"
                .to_owned(),
        ),
    ];
    let cases: Vec<(&str, &str)> = cases
        .iter()
        .map(|(name, body)| (*name, body.as_str()))
        .collect();
    assert_exhausts(&cases[..8])?;
    assert_exhausts(&cases[8..])
}

#[test]
fn a_long_proxy_chain_throws_from_every_internal_method() -> TestResult {
    let mut realm = ae_js_vm::Realm::new()?;
    realm.eval(
        "function chain(target, length) {
             for (var i = 0; i < length; i++) target = new Proxy(target, {});
             return target;
         }
         var operations = {
             get: function (p) { return p.x; },
             set: function (p) { p.x = 1; },
             has: function (p) { return 'x' in p; },
             deleteProperty: function (p) { return delete p.x; },
             ownKeys: function (p) { return Object.keys(p); },
             getOwnPropertyDescriptor: function (p) {
                 return Object.getOwnPropertyDescriptor(p, 'x');
             },
             defineProperty: function (p) { Object.defineProperty(p, 'x', { value: 1 }); },
             getPrototypeOf: function (p) { return Object.getPrototypeOf(p); },
             setPrototypeOf: function (p) { Object.setPrototypeOf(p, null); },
             isExtensible: function (p) { return Object.isExtensible(p); },
             preventExtensions: function (p) { Object.preventExtensions(p); },
             apply: function (p) { p(); },
             construct: function (p) { new p(); },
             stringify: function (p) { JSON.stringify(p); }
         };
         function run(name, length) {
             var target = name === 'stringify' ? [] : function () {};
             try { operations[name](chain(target, length)); }
             catch (error) { return String(error); }
             return 'completed';
         }",
    )?;
    for name in [
        "get",
        "set",
        "has",
        "deleteProperty",
        "ownKeys",
        "getOwnPropertyDescriptor",
        "defineProperty",
        "getPrototypeOf",
        "setPrototypeOf",
        "isExtensible",
        "preventExtensions",
        "apply",
        "construct",
        "stringify",
    ] {
        let run = |length: u32| format!("run('{name}', {length})");
        assert_eq!(realm.eval(&run(20_000))?.value, EXHAUSTED, "{name}");
        // A chain no page would call long still reaches its target.
        assert_eq!(realm.eval(&run(50))?.value, "completed", "{name}");
    }
    // IsArray (ECMA-262 §7.2.2) only follows targets, which needs no stack.
    assert_eq!(realm.eval("Array.isArray(chain([], 20000))")?.value, "true");
    Ok(())
}

#[test]
fn a_long_bound_function_chain_throws() -> TestResult {
    let chain = "var f = function () {};
         for (var i = 0; i < 20000; i++) {
             f = f.bind(null);
             Object.defineProperty(f, 'name', { value: '' });
         }";
    let call = format!("{chain} f();");
    let construct = format!("{chain} new f();");
    let instance = format!("{chain} ({{}}) instanceof f;");
    assert_exhausts(&[
        ("call", &call),
        ("construct", &construct),
        ("instanceof", &instance),
    ])
}

#[test]
fn script_that_reenters_itself_through_a_builtin_throws() -> TestResult {
    assert_exhausts(&[
        ("plain call", "function f() { return f() + 1; } f();"),
        ("getter", "var o = { get x() { return this.x; } }; o.x;"),
        ("setter", "var o = { set x(v) { this.x = v; } }; o.x = 1;"),
        ("forEach", "function f() { [1].forEach(f); } f();"),
        ("sort", "function f() { [1, 2].sort(f); return 0; } f();"),
        (
            "replace",
            "function f() { return 'a'.replace('a', f); } f();",
        ),
        ("apply", "function f() { f.apply(null, []); } f();"),
        (
            "Reflect.apply",
            "function f() { Reflect.apply(f, null, []); } f();",
        ),
        (
            "toString",
            "var o = { toString() { return '' + this; } }; '' + o;",
        ),
        ("valueOf", "var o = { valueOf() { return +this; } }; +o;"),
        (
            "@@toPrimitive",
            "var o = { [Symbol.toPrimitive]() { return o + ''; } }; o + '';",
        ),
        (
            "@@hasInstance",
            "var o = { [Symbol.hasInstance](x) { return x instanceof o; } }; ({}) instanceof o;",
        ),
    ])?;
    assert_exhausts(&[
        (
            "constructor",
            "class A { constructor() { new A(); } } new A();",
        ),
        (
            "Reflect.construct",
            "function A() { Reflect.construct(A, []); } new A();",
        ),
        (
            "super",
            "class A { constructor() { new B(); } } class B extends A {} new B();",
        ),
        (
            "iterator",
            "var it = { [Symbol.iterator]() { return [...it]; } }; [...it];",
        ),
        ("generator", "function* g() { yield* g(); } [...g()];"),
        (
            "get trap",
            "var p = new Proxy({}, { get(t, k, r) { return r[k]; } }); p.x;",
        ),
        (
            "has trap",
            "var p = new Proxy({}, { has(t, k) { return k in p; } }); 'x' in p;",
        ),
        (
            "toJSON",
            "var o = { toJSON() { return JSON.stringify(o); } }; JSON.stringify(o);",
        ),
        ("eval", "function f() { eval('f()'); } f();"),
        (
            "structuredClone",
            "var o = { get x() { return structuredClone(o); } }; structuredClone(o);",
        ),
    ])
}

#[test]
fn deeply_nested_values_throw() -> TestResult {
    let nested = "var a = []; for (var i = 0; i < 20000; i++) a = [a];";
    let stringify = format!("{nested} JSON.stringify(a);");
    let join = format!("{nested} a + '';");
    let clone = format!("{nested} structuredClone(a);");
    assert_exhausts(&[
        ("JSON.stringify", &stringify),
        ("Array.prototype.join", &join),
        ("structuredClone", &clone),
        (
            "JSON.parse",
            "JSON.parse('['.repeat(20000) + ']'.repeat(20000));",
        ),
    ])
}

#[test]
fn deeply_nested_source_throws_a_range_error_at_run_time() -> TestResult {
    assert_exhausts(&[
        (
            "eval",
            "(0, eval)('('.repeat(20000) + '1' + ')'.repeat(20000));",
        ),
        (
            "direct eval",
            "eval('['.repeat(20000) + ']'.repeat(20000));",
        ),
        ("Function", "Function('!'.repeat(50000) + '1');"),
        (
            "RegExp",
            "new RegExp('('.repeat(50000) + ')'.repeat(50000));",
        ),
    ])
}

#[test]
fn the_error_belongs_to_the_page_and_recursion_works_again_after_it() -> TestResult {
    assert_eq!(
        eval(
            "var depth = 0;
             function dive() { depth++; dive(); }
             var seen = [];
             for (var i = 0; i < 3; i++) {
                 depth = 0;
                 try { dive(); } catch (error) {
                     seen.push(error instanceof RangeError && depth > 1000);
                 }
             }
             seen.join()"
        )?,
        "true,true,true"
    );
    // `finally` blocks on the way out run as for any other exception.
    assert_eq!(
        eval(
            "var entered = 0, left = 0;
             function dive() { entered++; try { [1].forEach(dive); } finally { left++; } }
             try { dive(); } catch (error) {}
             entered > 10 && entered === left"
        )?,
        "true"
    );
    Ok(())
}

#[test]
fn script_recursion_stays_deep_enough_for_real_code() -> TestResult {
    assert_eq!(
        eval("function sum(n) { return n === 0 ? 0 : n + sum(n - 1); } sum(10000)")?,
        "50005000"
    );
    Ok(())
}

#[test]
fn strict_calls_in_tail_position_can_chain_a_hundred_thousand_deep() -> TestResult {
    // ECMA-262 §15.10 positions, at the depth Test262 asks for.
    for body in [
        "if (n === 0) { return 'done'; } return f(n - 1);",
        "return n === 0 ? 'done' : f(n - 1);",
        "return (n === 0 && 'done') || f(n - 1);",
        "return n === 0 ? 'done' : (0, f(n - 1));",
        "while (true) { return n === 0 ? 'done' : f(n - 1); }",
        "switch (n) { case 0: return 'done'; default: return f(n - 1); }",
        "try { } finally { return n === 0 ? 'done' : f(n - 1); }",
        "function id(value) { return value; } return n === 0 ? id('done') : f(n - 1, id);",
    ] {
        let source = format!(
            "(function () {{ 'use strict'; function f(n) {{ {body} }} return f(100000); }})()"
        );
        assert_eq!(eval(&source)?, "done", "{body}");
    }
    Ok(())
}

#[test]
fn endless_recursion_of_a_large_function_is_stopped_by_what_it_holds() -> TestResult {
    // Far fewer calls than small functions get, or their locals alone would
    // take gigabytes.
    let locals: Vec<String> = (0..4000).map(|index| format!("v{index} = 1")).collect();
    let source = format!(
        "var depth = 0, caught;
         function wide() {{ depth++; let {}; wide(); }}
         try {{ wide(); }} catch (error) {{ caught = error; }}
         caught instanceof RangeError && depth > 100 && depth < 2000",
        locals.join(", ")
    );
    assert_eq!(eval(&source)?, "true");
    Ok(())
}

#[test]
fn a_builtin_that_moves_its_callee_keeps_the_callback_error() -> TestResult {
    // The callback allocates enough for collections to move the builtin while
    // it runs. Its exception must still reach the page as it was thrown.
    assert_eq!(
        eval(
            "try {
                 [1].forEach(function () {
                     var kept = [];
                     for (var i = 0; i < 60000; i++) kept.push([i]);
                     throw new Error('from the callback');
                 });
             } catch (error) { String(error) }"
        )?,
        "Error: from the callback"
    );
    Ok(())
}

/// Automation clients send argument values as literals nested a few dozen
/// levels. That is shallow source, so it has to evaluate even on a thread
/// that was never declared and gets only the smallest stack budget.
#[test]
fn a_literal_nested_thirty_levels_evaluates() -> TestResult {
    let literal = format!(
        "{}1{}",
        r#"{"o":[{"k":"a","v":"#.repeat(10),
        "}]}".repeat(10)
    );
    let source = format!(
        "(function (value) {{
             for (var i = 0; i < 10; i++) value = value.o[0].v;
             return value;
         }}).apply(undefined, [{literal}])"
    );
    assert_eq!(eval(&source)?, "1");
    Ok(())
}
