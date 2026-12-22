use super::{Realm, VmError, test_config};

mod builtins;
mod runtime;

pub(super) fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}
/// ShadowRealm bootstraps a full second intrinsic set inside the heap, so
/// its tests need more than the small shared test cage.
fn shadow_realm_realm() -> Result<Realm, VmError> {
    Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 256 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 4 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })
}
pub(super) fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}
#[test]
fn string_constant_cache_stays_rooted_across_gc_and_eval_links() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Load string literals, allocate enough garbage inside the same
    // interpreter epoch to trigger moving minor collections, then reload
    // the literals and use them as property keys and eval-linked constants.
    let source = "var seen = []; var table = {alpha: 1, beta: 2};
         var literal = 'cache-sentinel-alpha';
         for (var i = 0; i < 14000; i++) {
           var prop = (i % 2 === 0) ? 'alpha' : 'beta';
           var text = literal + ':' + prop + ':' + table[prop] + ':' + i;
           var garbage = { a: 'g' + i, b: [i, i + 1], c: { d: 'x' + i } };
           if (i === 0 || i === 7000 || i === 13999) seen.push(text);
         }
         var linked = eval(\"'cache-sentinel-alpha' + ':' + 'alpha'.length\");
         'literal=' + literal + '|prop=' + table['alpha'] + '|seen=' + seen.join(',') +
         '|linked=' + linked + '|slice=' + 'cache-sentinel-alpha'.slice(0, 5) +
         '|eq=' + (literal === 'cache-sentinel-alpha')";
    let value = eval(&mut realm, source)?;
    assert_eq!(
        value,
        "literal=cache-sentinel-alpha|prop=1|\
         seen=cache-sentinel-alpha:alpha:1:0,cache-sentinel-alpha:alpha:1:7000,cache-sentinel-alpha:beta:2:13999|\
         linked=cache-sentinel-alpha:5|slice=cache|eq=true"
    );
    assert!(
        realm.heap_stats().minor_collections > 0,
        "guarding script must scavenge the nursery while constant cells are cached"
    );
    Ok(())
}
#[test]
fn module_import_is_a_live_binding() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/a.js".to_owned(),
                "import { x, inc } from './b.js'; inc(); x".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "export let x = 1; export function inc() { x = 2; }".to_owned(),
            ),
        ],
        "/a.js",
    )?;
    assert_eq!(value.value, "2");
    let leaked = eval(&mut realm, "typeof x")?;
    assert_eq!(leaked, "undefined");
    Ok(())
}
#[test]
fn module_namespace_keeps_live_exports_across_evaluation_and_restore() -> Result<(), VmError> {
    let mut original = realm()?;
    original.eval_modules(
        &[
            ("/entry.js".into(), "import * as ns from './exports.js'; globalThis.saved = ns;".into()),
            ("/exports.js".into(), "export { count, bump } from './counter.js'; export * as counter from './counter.js';".into()),
            ("/counter.js".into(), "export let count = 1; export function bump() { return ++count; } export function meta() { return import.meta; } export * as parent from './exports.js';".into()),
        ],
        "/entry.js",
    )?;
    let image = original.snapshot()?;
    let mut copy = realm()?;
    copy.restore(&image)?;
    for vm in [&mut original, &mut copy] {
        vm.collect_minor()?;
        assert_eq!(eval(vm, "saved.counter.parent === saved")?, "true");
        assert_eq!(eval(vm, "saved.counter.meta().url")?, "/counter.js");
        assert_eq!(eval(vm, "saved.bump() + saved.counter.count")?, "4");
        assert_eq!(eval(vm, "Object.keys(saved).join()")?, "bump,count,counter");
        assert_eq!(
            eval(vm, "Object.getOwnPropertyDescriptor(saved, 'count').value")?,
            "2"
        );
    }
    Ok(())
}
#[test]
fn derived_arrows_share_one_this_binding_per_invocation() -> Result<(), VmError> {
    let mut vm = realm()?;
    eval(
        &mut vm,
        r#"
        let get, init;
        class Base {}
        class Derived extends Base {
            field = 42;
            constructor(escape) {
                const previous = get;
                get = () => this;
                init = () => eval("super()");
                if (escape) return {};
                thisBeforeSuper = previous();
                super();
            }
        }
        let thisBeforeSuper;
        new Derived(true);
        const first = get;
    "#,
    )?;
    let image = vm.snapshot()?;
    vm.restore(&image)?;
    vm.collect_minor()?;
    assert_eq!(
        eval(&mut vm, "try { first() } catch (e) { e.name }")?,
        "ReferenceError"
    );
    assert_eq!(eval(&mut vm, "init().field")?, "42");
    assert_eq!(
        eval(&mut vm, "try { init() } catch (e) { e.name }")?,
        "ReferenceError"
    );
    assert_eq!(
        eval(
            &mut vm,
            "const second = new Derived(false); first() === thisBeforeSuper && get() === second && first() !== get()"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn array_from_async_constructs_this_and_closes_on_define_failure() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var closed = false, rejected = false;
         function C() { Object.defineProperty(this, 0, { value: 0, configurable: false, writable: true, enumerable: true }); }
         var it = {
           next() { return { value: 1, done: false }; },
           return() { closed = true; return { done: true }; },
           [Symbol.iterator]() { return this; }
         };
         Array.fromAsync.call(C, it).then(null, function(e) { rejected = e instanceof TypeError; });",
    )?;
    let value = eval(&mut realm, "closed + ',' + rejected")?;
    assert_eq!(value, "true,true");

    eval(
        &mut realm,
        "var calls = [], shaped;
         function C(len) { calls.push(len); }
         Array.fromAsync.call(C, { length: 2, 0: 1, 1: 2 }).then(function(a) {
           shaped = a.length + ':' + a[0] + a[1] + ':' + calls[0];
         });",
    )?;
    let value = eval(&mut realm, "shaped")?;
    assert_eq!(value, "2:12:2");

    eval(
        &mut realm,
        "var prom = Promise.resolve(7), kept = false;
         var input = {
           [Symbol.asyncIterator]() {
             var i = 0;
             return { next() { return Promise.resolve(i++ ? { done: true } : { value: prom, done: false }); } };
           }
         };
         Array.fromAsync(input).then(function(a) { kept = a[0] === prom; });",
    )?;
    let value = eval(&mut realm, "kept")?;
    assert_eq!(value, "true");
    Ok(())
}
#[test]
fn array_species_and_slice_splice_handle_extended_lengths() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var mapped = 0, range = false;
         var proxy = new Proxy([], {
           get(t, k) { return k === 'length' ? Math.pow(2, 32) : t[k]; }
         });
         try {
           Array.prototype.map.call(proxy, function () { mapped++; });
         } catch (e) {
           range = e instanceof RangeError;
         }
         range + ',' + mapped",
    )?;
    assert_eq!(value, "true,0");

    let value = eval(
        &mut realm,
        "var source = { '9007199254740989': 'a', '9007199254740990': 'b', length: Math.pow(2, 53) + 2 };
         var cut = Array.prototype.slice.call(source, 9007199254740989);
         [cut.length, cut[0], cut[1]].join(',')",
    )?;
    assert_eq!(value, "2,a,b");

    let value = eval(
        &mut realm,
        "var source = { '9007199254740987': 'x', '9007199254740988': 'y', length: Math.pow(2, 53) + 2 };
         var removed = Array.prototype.splice.call(source, 9007199254740987, 1);
         [removed.length, removed[0], source.length, source['9007199254740987']].join(',')",
    )?;
    assert_eq!(value, "1,x,9007199254740990,y");

    let value = eval(
        &mut realm,
        "var source = { '9007199254740989': 'a', '9007199254740990': 'b', length: Math.pow(2, 53) + 20 };
         var copy = Array.prototype.toSpliced.call(source, 0, Math.pow(2, 53) - 3);
         [copy.length, copy[0], copy[1]].join(',')",
    )?;
    assert_eq!(value, "2,a,b");

    let value = eval(
        &mut realm,
        "var order = [];
         var source = { length: 3, get 0() { order.push(0); }, get 1() { order.push(1); }, get 2() { order.push(2); } };
         Array.prototype.toReversed.call(source);
         order.join(',')",
    )?;
    assert_eq!(value, "2,1,0");

    let value = eval(
        &mut realm,
        "var source = { 0: 'a', 1: 'b', get 2() { throw new Error('discarded'); }, 3: 'c', length: 4 };
         Array.prototype.toSpliced.call(source, 2, 1).join(',')",
    )?;
    assert_eq!(value, "a,b,c");

    let value = eval(
        &mut realm,
        "var array = ['first', 'second'];
         Object.defineProperty(array, 0, { get: function () { array.length = 0; return 'first'; } });
         array.reverse();
         [(0 in array), (1 in array), array[1]].join(',')",
    )?;
    assert_eq!(value, "false,true,first");

    let value = eval(
        &mut realm,
        "var source = { 0: 'a', 1: 'b', '9007199254740990': 'c', '9007199254740991': 'd', length: Infinity };
         [].includes.call(source, 'c', 9007199254740990) + ',' + [].includes.call(source, 'd', 9007199254740990)",
    )?;
    assert_eq!(value, "true,false");

    let value = eval(
        &mut realm,
        "var source = { length: Math.pow(2, 53) - 1 }, thrown = false;
         try { Array.prototype.unshift.call(source, null); } catch (e) { thrown = e instanceof TypeError; }
         thrown",
    )?;
    assert_eq!(value, "true");

    let value = eval(
        &mut realm,
        "var buffer = new ArrayBuffer(4, { maxByteLength: 8 });
         var view = new Int32Array(buffer, 0, 1);
         var iterator = Array.prototype.values.call(view);
         buffer.resize(0);
         var caught = false;
         try { iterator.next(); } catch (e) { caught = e instanceof TypeError; }
         caught",
    )?;
    assert_eq!(value, "true");

    let value = eval(
        &mut realm,
        "var growing = [1, 2, 3];
         var separator = { toString: function () { growing.push(4); return ','; } };
         growing.join(separator)",
    )?;
    assert_eq!(value, "1,2,3");

    let value = eval(
        &mut realm,
        "var unscopables = Array.prototype[Symbol.unscopables];
         var descriptor = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.unscopables);
         [descriptor.writable, descriptor.enumerable, descriptor.configurable,
          Object.prototype.hasOwnProperty.call(unscopables, 'with')].join(',')",
    )?;
    assert_eq!(value, "false,false,true,false");
    Ok(())
}
#[test]
fn string_wrapper_indexing_keeps_utf16_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var text = new String('a\\u{1F4A9}');
         [text[1].charCodeAt(0), text[2].charCodeAt(0)].join(',')",
    )?;
    assert_eq!(value, "55357,56489");
    Ok(())
}
#[test]
fn string_concat_keeps_lone_surrogate_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var text = '\\uD800' + '\\uDCA9'; text.length + ',' + text.charCodeAt(0) + ',' + text.charCodeAt(1)",
    )?;
    assert_eq!(value, "2,55296,56489");
    Ok(())
}
#[test]
fn from_code_point_keeps_lone_surrogate_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "String.fromCodePoint(0xD800).charCodeAt(0) + ',' + String.fromCodePoint(0x1F4A9).length",
    )?;
    assert_eq!(value, "55296,2");
    Ok(())
}
#[test]
fn json_stringify_escapes_lone_surrogates() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(&mut realm, r#"JSON.stringify("\uD834")"#)?;
    assert_eq!(value, r#""\ud834""#);
    Ok(())
}
#[test]
fn async_iterator_async_dispose_awaits_return() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        "var done = false, value;
         var proto = Object.getPrototypeOf(Object.getPrototypeOf((async function* () {})()));
         proto[Symbol.asyncDispose].call({
           return: function () { return Promise.resolve(7); }
         }).then(function (v) { done = true; value = v; });
         var thrown = false;
         proto[Symbol.asyncDispose].call({ return: 1 }).then(null, function (e) {
           thrown = e instanceof TypeError;
         });",
    )?;
    let value = eval(&mut realm, "[done, value, thrown].join(',')")?;
    assert_eq!(value, "true,7,true");
    Ok(())
}
#[test]
fn atomics_wait_async_reports_not_equal_and_timed_out() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var buffer = new SharedArrayBuffer(4), view = new Int32Array(buffer);
         var mismatch = Atomics.waitAsync(view, 0, 1, 0);
         Atomics.store(view, 0, 1);
         var timeout = Atomics.waitAsync(view, 0, 1, 0);
         var thrown = false;
         try { Atomics.wait(view, 0, 1, 10); } catch (e) { thrown = e instanceof TypeError; }
         var zero = Atomics.wait(view, 0, 1, 0);
         [mismatch.async, mismatch.value, timeout.async, timeout.value, thrown, zero].join(',')",
    )?;
    assert_eq!(value, "false,not-equal,false,timed-out,true,timed-out");
    Ok(())
}
#[test]
fn locale_compare_treats_canonically_equivalent_strings_as_equal() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "[ 'o\\u0308'.localeCompare('ö'), '\\u1111\\u1171\\u11b6'.localeCompare('퓛') ].join(',')",
    )?;
    assert_eq!(value, "0,0");
    Ok(())
}
#[test]
fn string_at_and_char_at_keep_lone_surrogate_units() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var s = '12\\ud80034'; [s.at(2).charCodeAt(0), s.charAt(2).charCodeAt(0)].join(',')",
    )?;
    assert_eq!(value, "55296,55296");
    Ok(())
}
#[test]
fn for_of_string_yields_lone_surrogates_by_code_unit() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var out = []; for (var c of 'a\\ud801b') out.push(c.charCodeAt(0)); out.join(',')",
    )?;
    assert_eq!(value, "97,55297,98");
    Ok(())
}
#[test]
fn string_normalize_covers_all_four_forms() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var s = '\\u1E9B\\u0323';
         [s.normalize('NFC'), s.normalize('NFD'), s.normalize('NFKC'), s.normalize('NFKD')]
           .map(function (text) {
             return Array.prototype.map.call(text, function (ch) {
               return ch.charCodeAt(0).toString(16);
             }).join(' ');
           }).join('|')",
    )?;
    assert_eq!(value, "1e9b 323|17f 323 307|1e69|73 323 307");
    let value = eval(
        &mut realm,
        "var s = '\\u00C5\\u2ADC\\u0958\\u2126\\u0344';
         s.normalize() === '\\xC5\\u2ADD\\u0338\\u0915\\u093C\\u03A9\\u0308\\u0301' &&
           s.normalize(undefined) === s.normalize('NFC')",
    )?;
    assert_eq!(value, "true");
    Ok(())
}
#[test]
fn string_normalize_rejects_invalid_forms_with_range_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var results = ['nfc', 'NFC1', 'bar', null, 'NFKC '].map(function (form) {
           try { 'a'.normalize(form); return 'no throw'; }
           catch (e) { return e instanceof RangeError ? 'range' : 'other'; }
         });
         results.join(',')",
    )?;
    assert_eq!(value, "range,range,range,range,range");
    Ok(())
}
#[test]
fn string_normalize_coerces_this_then_form_and_propagates_abrupt() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var order = [];
         var receiver = { toString: function () { order.push('this'); return 'a'; } };
         var form = { toString: function () { order.push('form'); return 'NFC'; } };
         String.prototype.normalize.call(receiver, form);
         var abrupt = false;
         try {
           'a'.normalize({ toString: function () { throw new SyntaxError('boom'); } });
         } catch (e) { abrupt = e instanceof SyntaxError; }
         var symbol = false;
         try { 'a'.normalize(Symbol('form')); } catch (e) { symbol = e instanceof TypeError; }
         [order.join(','), abrupt, symbol].join('|')",
    )?;
    assert_eq!(value, "this,form|true|true");
    Ok(())
}
#[test]
fn string_normalize_keeps_lone_surrogates() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var s = 'a\\uD800e\\u0301';
         var nfc = s.normalize('NFC');
         var nfd = s.normalize('NFD');
         var units = function (text) {
           return Array.prototype.map.call(text, function (ch) {
             return ch.charCodeAt(0);
           }).join(',');
         };
         [units(nfc), units(nfd)].join('|')",
    )?;
    assert_eq!(value, "97,55296,233|97,55296,101,769");
    Ok(())
}
#[test]
fn string_normalize_property_shape() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        "var d = Object.getOwnPropertyDescriptor(String.prototype, 'normalize');
         [typeof String.prototype.normalize, d.writable, d.enumerable, d.configurable,
          String.prototype.normalize.length, String.prototype.normalize.name,
          String.prototype.normalize.prototype === undefined].join(',')",
    )?;
    assert_eq!(value, "function,true,false,true,0,normalize,true");
    Ok(())
}
#[test]
fn star_reexport_of_one_binding_is_not_ambiguous() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "export * from './via.js'; export * from './re.js'; import { foo } from './entry.js'; foo"
                    .to_owned(),
            ),
            (
                "/via.js".to_owned(),
                "export { foo } from './origin.js';".to_owned(),
            ),
            (
                "/re.js".to_owned(),
                "import { foo } from './origin.js'; export { foo };".to_owned(),
            ),
            (
                "/origin.js".to_owned(),
                "export const foo = 2;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "2");
    Ok(())
}
#[test]
fn namespace_omits_an_ambiguous_star_export() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import * as ns from './ns.js'; ('first' in ns)+':'+('second' in ns)+':'+('both' in ns)"
                    .to_owned(),
            ),
            (
                "/ns.js".to_owned(),
                "export * from './a.js'; export * from './b.js';".to_owned(),
            ),
            (
                "/a.js".to_owned(),
                "export var first = null; export var both = null;".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "export var second = null; export var both = null;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:true:false");
    Ok(())
}
#[test]
fn requested_modules_evaluate_in_source_order() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import './a.js'; export {} from './b.js'; import './c.js'; Function('return this;')().order"
                    .to_owned(),
            ),
            (
                "/a.js".to_owned(),
                "Function('return this;')().order = 'a';".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "Function('return this;')().order += 'b';".to_owned(),
            ),
            (
                "/c.js".to_owned(),
                "Function('return this;')().order += 'c';".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "abc");
    Ok(())
}
#[test]
fn duplicate_export_star_as_default_is_a_syntax_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    let err = match realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "var x; export default x; export * as default from './missing.js';".to_owned(),
        )],
        "/a.js",
    ) {
        Err(err) => err,
        Ok(value) => {
            return Err(VmError::Host(format!(
                "expected a syntax error, got {}",
                value.value
            )));
        }
    };
    match err {
        VmError::Compile(message) | VmError::Syntax(message) => {
            assert!(message.contains("duplicate export"));
        }
        other => {
            return Err(VmError::Host(format!(
                "expected a syntax error, got {other}"
            )));
        }
    }
    Ok(())
}
#[test]
fn dynamic_import_evaluates_once_and_reuses_the_namespace() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/a.js");
    realm.set_module_loader(|id| match id {
        "/b.js" => Ok("globalThis.loads = (globalThis.loads || 0) + 1; export const value = globalThis.loads;".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "const first = await import('./b.js'); const second = await import('./b.js'); first.value + ':' + second.value + ':' + (first === second)".to_owned(),
        )],
        "/a.js",
    )?;
    assert_eq!(value.value, "1:1:true");
    Ok(())
}
#[test]
fn module_namespace_exposes_string_and_index_export_names() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import * as ns from './m.js'; ns['ok'] + ':' + ns[0]".to_owned(),
            ),
            (
                "/m.js".to_owned(),
                "export const value = 3; export { value as 'ok', value as '0' };".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "3:3");
    Ok(())
}
#[test]
fn import_attributes_do_not_change_evaluation() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/a.js".to_owned(),
                "import x from './b.js' with {}; x".to_owned(),
            ),
            ("/b.js".to_owned(), "export default 262.1".to_owned()),
        ],
        "/a.js",
    )?;
    assert_eq!(value.value, "262.1");
    Ok(())
}
#[test]
fn source_phase_reexport_is_an_abstract_module_source() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.install_test262_host()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import { x } from './re.js'; import * as ns from './re.js'; (x instanceof $262.AbstractModuleSource) + ':' + (ns.x === x)".to_owned(),
            ),
            (
                "/re.js".to_owned(),
                "import source x from '<module source>'; export { x };".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:true");
    Ok(())
}
#[test]
fn import_source_call_returns_the_module_source() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.install_test262_host()?;
    let value = realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "const src = await import.source('<module source>'); src instanceof $262.AbstractModuleSource".to_owned(),
        )],
        "/a.js",
    )?;
    assert_eq!(value.value, "true");
    Ok(())
}
#[test]
fn import_options_reject_a_primitive() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/a.js");
    realm.set_module_loader(|id| match id {
        "/b.js" => Ok("export default 1".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "let name = ''; try { await import('./b.js', 1); name = 'ok'; } catch (e) { name = e.name; } name".to_owned(),
        )],
        "/a.js",
    )?;
    assert_eq!(value.value, "TypeError");
    Ok(())
}
#[test]
fn import_defer_evaluates_on_namespace_get() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "globalThis.evaluations = []; import defer * as ns from './dep.js'; let text = ''; try { text = globalThis.evaluations.length + ':' + ns.exported + ':' + globalThis.evaluations.join(','); } catch (e) { text = e.name + ':' + e.message; } text".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "globalThis.evaluations.push('dep'); export let exported = 3;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "0:3:dep");
    Ok(())
}
#[test]
fn import_defer_evaluation_keeps_the_callers_argument_mark() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "globalThis.evaluations = []; import defer * as ns from './dep.js'; function check(value) { return value; } check(ns.exported) + ':' + globalThis.evaluations.join(',')".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "globalThis.evaluations.push('dep'); export const exported = 3;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "3:dep");
    Ok(())
}
#[test]
fn import_defer_namespace_get_walks_the_prototype() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "globalThis.evaluations = []; import defer * as ns from './dep.js'; const obj = Object.create(ns); const has = 'exported' in obj; const via = obj.exported; const child = { read(key) { return super[key]; } }; Object.setPrototypeOf(child, ns); const supered = child.read('exported'); globalThis.evaluations.join(',') + ':' + has + ':' + via + ':' + supered".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "globalThis.evaluations.push('dep'); export let exported = 3;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "dep:true:3:3");
    Ok(())
}
#[test]
fn import_defer_reexport_keeps_the_deferred_namespace() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import defer * as direct from './dep.js'; import { ns } from './re.js'; const nested = direct.nested; nested.foo; (direct === ns) + ':' + nested[Symbol.toStringTag] + ':' + ns[Symbol.toStringTag] + ':' + globalThis.evaluations.join(',')".to_owned(),
            ),
            (
                "/re.js".to_owned(),
                "globalThis.evaluations = []; import defer * as ns from './dep.js'; globalThis.evaluations.push('re'); export { ns };".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "import defer * as nested from './leaf.js'; globalThis.evaluations.push('dep'); export { nested }; export const foo = 42;".to_owned(),
            ),
            (
                "/leaf.js".to_owned(),
                "globalThis.evaluations.push('leaf'); export const foo = 1;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    // `re` evaluates because it is eager. `dep` evaluates when `nested`
    // is read. `leaf` evaluates on the deferred namespace's property.
    assert_eq!(
        value.value,
        "true:Deferred Module:Deferred Module:re,dep,leaf"
    );
    Ok(())
}
#[test]
fn import_defer_private_brand_does_not_evaluate() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "globalThis.evaluations = []; import defer * as ns from './dep.js'; class Marker extends function (x) { return x } { #mark = 'bar'; static access(obj) { return #mark in obj; } } let thrown = false; try { new Marker(ns); } catch (e) { thrown = e instanceof TypeError; } thrown + ':' + Marker.access(ns) + ':' + globalThis.evaluations.length".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "globalThis.evaluations.push('dep'); export const exported = 1;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:false:0");
    Ok(())
}
#[test]
fn import_defer_rethrows_the_same_evaluation_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/entry.js");
    realm.set_module_loader(|id| match id {
        "/throws.js" => Ok("throw { someError: 'the error' };".to_owned()),
        "/re.js" => Ok("import defer * as ns from './throws.js'; export { ns };".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "let err1; try { await import('./throws.js'); } catch (e) { err1 = e; } const { ns } = await import('./re.js'); let err2; try { ns.foo; } catch (e) { err2 = e; } (err1 === err2) + ':' + err1.someError".to_owned(),
        )],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:the error");
    Ok(())
}
#[test]
fn json_module_default_is_one_parsed_object() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import first from './data.json' with { type: 'json' }; import { default as second } from './data.json' with { type: 'json' }; import * as ns from './data.json' with { type: 'json' }; (first === second) + ':' + (ns.default === first) + ':' + Object.getOwnPropertyNames(ns).length + ':' + first.test262 + ':' + first.number + ':' + Object.isExtensible(first) + ':' + (Object.getPrototypeOf(first) === Object.prototype)".to_owned(),
            ),
            (
                "/data.json".to_owned(),
                " \r\t{\"test262\":\"JSON module\",\"number\":42}\r\t ".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:true:1:JSON module:42:true:true");
    Ok(())
}
#[test]
fn json_module_parses_each_json_value() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import n from './n.json' with { type: 'json' }; import b from './b.json' with { type: 'json' }; import s from './s.json' with { type: 'json' }; import z from './z.json' with { type: 'json' }; import a from './a.json' with { type: 'json' }; (n === -1.2345) + ':' + b + ':' + s + ':' + String(z) + ':' + Array.isArray(a) + ':' + (Object.getPrototypeOf(a) === Array.prototype) + ':' + a.length + ':' + (a.extra = 1)".to_owned(),
            ),
            ("/n.json".to_owned(), "-1234.500e-003".to_owned()),
            ("/b.json".to_owned(), "true".to_owned()),
            ("/s.json".to_owned(), "\"a string value\"".to_owned()),
            ("/z.json".to_owned(), "null".to_owned()),
            (
                "/a.json".to_owned(),
                "[-1.2345,true,\"a string value\",null,{},[]]".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:true:a string value:null:true:true:6:1");
    Ok(())
}
#[test]
fn json_module_deferred_namespace_reads_default_after_the_tag() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import defer * as ns from './data.json' with { type: 'json' }; const tag = ns[Symbol.toStringTag]; const value = ns.default; tag + ':' + value.test262 + ':' + value.number".to_owned(),
            ),
            (
                "/data.json".to_owned(),
                "{\"test262\":\"JSON module\",\"number\":42}".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "Deferred Module:JSON module:42");
    Ok(())
}
#[test]
fn json_module_dynamic_import_reuses_the_parsed_value() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/entry.js");
    realm.set_module_loader(|id| match id {
        "/data.json" => Ok("{\"n\":1}".to_owned()),
        "/only.json" => Ok("262".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import value from './data.json' with { type: 'json' }; const again = await import('./data.json', { with: { type: 'json' } }); const only = await import('./only.json', { with: { type: 'json' } }); (again.default === value) + ':' + value.n + ':' + only.default".to_owned(),
            ),
            ("/data.json".to_owned(), "{\"n\":1}".to_owned()),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:1:262");
    Ok(())
}
#[test]
fn text_module_default_is_the_source_text() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import value from './note.txt' with { type: 'text' }; import empty from './empty.txt' with { type: 'text' }; import code from './bad.js' with { type: 'text' }; import * as ns from './note.txt' with { type: 'text' }; (value === 'a string value') + ':' + empty.length + ':' + code.includes('invalid') + ':' + (ns.default === value) + ':' + Object.getOwnPropertyNames(ns).length".to_owned(),
            ),
            ("/note.txt".to_owned(), "a string value".to_owned()),
            ("/empty.txt".to_owned(), String::new()),
            ("/bad.js".to_owned(), "invalid { javascript".to_owned()),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:0:true:true:1");
    Ok(())
}
#[test]
fn text_module_can_import_its_own_source() -> Result<(), VmError> {
    let mut realm = realm()?;
    let source = "import value from './entry.js' with { type: 'text' }; typeof value + ':' + value.startsWith('import value')";
    let value = realm.eval_modules(&[("/entry.js".to_owned(), source.to_owned())], "/entry.js")?;
    assert_eq!(value.value, "string:true");
    Ok(())
}
#[test]
fn text_module_dynamic_import_returns_the_source() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/entry.js");
    realm.set_module_loader(|id| match id {
        "/note.txt" => Ok("a string value".to_owned()),
        "/only.txt" => Ok("262".to_owned()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import value from './note.txt' with { type: 'text' }; const again = await import('./note.txt', { with: { type: 'text' } }); const only = await import('./only.txt', { with: { type: 'text' } }); (again.default === value) + ':' + only.default".to_owned(),
            ),
            ("/note.txt".to_owned(), "a string value".to_owned()),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:262");
    Ok(())
}
#[test]
fn bytes_module_default_is_an_immutable_uint8_array() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_module_byte_loader(|id| match id {
        "/data.bin" => Ok(vec![0, 1, 2, 255]),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "import value from './data.bin' with { type: 'bytes' }; import * as ns from './data.bin' with { type: 'bytes' }; (value instanceof Uint8Array) + ':' + value.length + ':' + value.buffer.byteLength + ':' + value.buffer.immutable + ':' + Array.from(value).join(',') + ':' + (value.buffer instanceof ArrayBuffer) + ':' + (ns.default === value) + ':' + Object.getOwnPropertyNames(ns).length".to_owned(),
        )],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:4:4:true:0,1,2,255:true:true:1");
    Ok(())
}
#[test]
fn bytes_module_buffer_rejects_resize_and_transfer() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_module_byte_loader(|id| match id {
        "/data.bin" => Ok(vec![1, 2, 3]),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "import value from './data.bin' with { type: 'bytes' }; let resized = '', transferred = '', sliced = ''; try { value.buffer.resize(0); } catch (e) { resized = e.name; } try { value.buffer.transfer(); } catch (e) { transferred = e.name; } try { value.buffer.sliceToImmutable(0, 1).byteLength; } catch (e) { sliced = e.name; } resized + ':' + transferred + ':' + sliced + ':' + value.length".to_owned(),
        )],
        "/entry.js",
    )?;
    assert_eq!(value.value, "TypeError:TypeError::3");
    Ok(())
}
#[test]
fn bytes_module_is_distinct_from_the_source_module_of_one_specifier() -> Result<(), VmError> {
    let source = "export default 1;";
    let mut realm = realm()?;
    realm.set_module_byte_loader(|id| match id {
        "/m.js" => Ok(source.as_bytes().to_vec()),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import raw from './m.js' with { type: 'bytes' }; import code from './m.js'; (raw instanceof Uint8Array) + ':' + raw.length + ':' + code".to_owned(),
            ),
            ("/m.js".to_owned(), source.to_owned()),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, format!("true:{}:1", source.len()));
    Ok(())
}
#[test]
fn bytes_module_without_a_byte_loader_is_a_resolution_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    let result = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "import value from './data.bin' with { type: 'bytes' }; value".to_owned(),
        )],
        "/entry.js",
    );
    assert!(
        matches!(&result, Err(VmError::Resolution(message)) if message.contains("byte loader")),
        "{result:?}"
    );
    Ok(())
}
#[test]
fn bytes_module_dynamic_import_reuses_the_same_view() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/entry.js");
    realm.set_module_byte_loader(|id| match id {
        "/data.bin" => Ok(vec![7, 8]),
        "/only.bin" => Ok(vec![42]),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "import value from './data.bin' with { type: 'bytes' }; const again = await import('./data.bin', { with: { type: 'bytes' } }); const only = await import('./only.bin', { with: { type: 'bytes' } }); (again.default === value) + ':' + again.default.length + ':' + only.default[0]".to_owned(),
        )],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:2:42");
    Ok(())
}
#[test]
fn bytes_module_exports_only_default() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_module_byte_loader(|id| match id {
        "/data.bin" => Ok(vec![0]),
        other => Err(format!("missing module {other}")),
    });
    let result = realm.eval_modules(
        &[(
            "/entry.js".to_owned(),
            "import { length } from './data.bin' with { type: 'bytes' }; length".to_owned(),
        )],
        "/entry.js",
    );
    assert!(matches!(result, Err(VmError::Resolution(_))), "{result:?}");
    Ok(())
}
#[test]
fn json_module_invalid_text_and_named_imports_are_resolution_errors() -> Result<(), VmError> {
    {
        let mut realm = realm()?;
        let invalid = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import value from './bad.json' with { type: 'json' }; value".to_owned(),
                ),
                ("/bad.json".to_owned(), "{ notJson: 0 }".to_owned()),
            ],
            "/entry.js",
        );
        assert!(
            matches!(invalid, Err(VmError::Resolution(_))),
            "{invalid:?}"
        );
    }
    let mut realm = realm()?;
    let named = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import { name } from './data.json' with { type: 'json' }; name".to_owned(),
            ),
            ("/data.json".to_owned(), "{\"name\":1}".to_owned()),
        ],
        "/entry.js",
    );
    assert!(matches!(named, Err(VmError::Resolution(_))), "{named:?}");
    Ok(())
}
#[test]
fn deferred_namespace_is_not_callable() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import defer * as ns from './dep.js'; let apply = ''; try { Reflect.apply(ns, null, []); } catch (e) { apply = e.name; } let construct = ''; try { Reflect.construct(ns, [], function () {}); } catch (e) { construct = e.name; } const keys = Reflect.ownKeys(ns).map((key) => typeof key === 'symbol' ? 'symbol' : key).join(','); apply + ':' + construct + ':' + keys + ':' + (typeof ns)".to_owned(),
            ),
            (
                "/dep.js".to_owned(),
                "export const bar = 2; export const foo = 1;".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "TypeError:TypeError:bar,foo,symbol:object");
    Ok(())
}
#[test]
fn import_meta_is_one_null_prototype_object_per_module() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import { meta, getMeta } from './f.js'; const mine = import.meta; const same = (function () { return import.meta; })(); import.meta.added = 1; (mine === same) + ':' + (mine === meta) + ':' + (meta === getMeta()) + ':' + (Object.getPrototypeOf(mine) === null) + ':' + mine.added + ':' + (typeof mine)".to_owned(),
            ),
            (
                "/f.js".to_owned(),
                "export var meta = import.meta; export function getMeta() { return import.meta; }".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "true:false:true:true:1:object");
    let eval_name = realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "let name = ''; try { eval('import.meta'); name = 'ok'; } catch (e) { name = e.name; } try { Function('import.meta'); name += ':ok'; } catch (e) { name += ':' + e.name; } name".to_owned(),
        )],
        "/a.js",
    )?;
    assert_eq!(eval_name.value, "SyntaxError:SyntaxError");
    Ok(())
}
#[test]
fn top_level_await_resolves_to_the_module_completion() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[("/a.js".to_owned(), "await Promise.resolve(7)".to_owned())],
        "/a.js",
    )?;
    assert_eq!(value.value, "7");
    Ok(())
}
#[test]
fn top_level_await_runs_importers_after_the_dependency() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/entry.js".to_owned(),
                "import './a.js'; Function('return this;')().order".to_owned(),
            ),
            (
                "/a.js".to_owned(),
                "import './b.js'; Function('return this;')().order += 'a';".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "await Promise.resolve(); Function('return this;')().order = 'b';".to_owned(),
            ),
        ],
        "/entry.js",
    )?;
    assert_eq!(value.value, "ba");
    Ok(())
}
#[test]
fn top_level_await_cycle_runs_the_sync_participant_first() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = realm.eval_modules(
        &[
            (
                "/a.js".to_owned(),
                "import './b.js'; await Promise.resolve(); Function('return this;')().order += 'a'; Function('return this;')().order".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "import './a.js'; Function('return this;')().order = 'b';".to_owned(),
            ),
        ],
        "/a.js",
    )?;
    assert_eq!(value.value, "ba");
    Ok(())
}
#[test]
fn top_level_await_rejection_rejects_the_importer() -> Result<(), VmError> {
    let mut realm = realm()?;
    let err = match realm.eval_modules(
        &[
            (
                "/a.js".to_owned(),
                "import './b.js'; Function('return this;')().order = 'a';".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "await Promise.reject(new Error('no'));".to_owned(),
            ),
        ],
        "/a.js",
    ) {
        Err(err) => err,
        Ok(value) => {
            return Err(VmError::Host(format!(
                "expected a rejection, got {}",
                value.value
            )));
        }
    };
    match err {
        VmError::Exception { name, message } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "no");
        }
        other => return Err(VmError::Host(format!("expected an exception, got {other}"))),
    }
    Ok(())
}
#[test]
fn module_import_sees_uninitialized_export() -> Result<(), VmError> {
    let mut realm = realm()?;
    let err = match realm.eval_modules(
        &[
            (
                "/a.js".to_owned(),
                "import { x } from './b.js'; export let y = x;".to_owned(),
            ),
            (
                "/b.js".to_owned(),
                "import { y } from './a.js'; export let x = y;".to_owned(),
            ),
        ],
        "/a.js",
    ) {
        Err(err) => err,
        Ok(value) => {
            return Err(VmError::Host(format!(
                "expected ReferenceError, got {}",
                value.value
            )));
        }
    };
    match err {
        VmError::Exception { name, .. } => assert_eq!(name, "ReferenceError"),
        other => {
            return Err(VmError::Host(format!(
                "expected ReferenceError, got {other}"
            )));
        }
    }
    Ok(())
}
#[test]
fn arithmetic_closure_object_array_class_and_regexp() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(eval(&mut realm, "1+2*3")?, "7");
    assert_eq!(
        eval(
            &mut realm,
            "function f(a){return function(b){return a+b}} f(1)(2)"
        )?,
        "3"
    );
    assert_eq!(
        eval(&mut realm, "function F(){} F.prototype.x=1; (new F).x")?,
        "1"
    );
    assert_eq!(
        eval(&mut realm, "[1,2,3].map(x => x+1).join('-')")?,
        "2-3-4"
    );
    assert_eq!(
        eval(
            &mut realm,
            "new (class C { constructor(n){ this.n = n } get v(){ return this.n } })(3).v",
        )?,
        "3"
    );
    assert_eq!(eval(&mut realm, "/a+/.test('aaa')")?, "true");
    // Annex B: escape walks UTF-16 code units, and a non-strict for-in
    // initializer runs once before the right-hand side.
    assert_eq!(eval(&mut realm, "escape('\\u{10401}')")?, "%uD801%uDC01");
    assert_eq!(
        eval(&mut realm, "escape('\\ud834\\udf06')")?,
        "%uD834%uDF06"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var pair = '\\ud834\\udf06'; var lead = pair.substr(0, 1); var trail = pair.substr(1); lead.charCodeAt(0) + ':' + trail.charCodeAt(0) + ':' + (lead === trail)"
        )?,
        "55348:57094:false"
    );
    assert_throws(&mut realm, "''.match({ [Symbol.match]: 1 })", "TypeError")?;
    let trace = eval(
        &mut realm,
        r"
function probe(fn) {
  try { return fn(); } catch (e) { return 'THROW ' + e; }
}
probe(function() {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'simple';
}) + '/' + probe(function(x) {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'named';
}) + '/' + probe(function(..._) {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'rest';
})
",
    )?;
    assert_eq!(trace, "simple/named/rest");
    assert_eq!(
        eval(
            &mut realm,
            "var n = 0; for (var a = ++n in {x:1}); a + ':' + n"
        )?,
        "x:1"
    );
    // IsHTMLDDA is callable and returns null, so @@replace is invoked.
    realm.install_test262_host()?;
    assert_eq!(
        eval(
            &mut realm,
            "var o = $262.IsHTMLDDA; Object.defineProperty(o, Symbol.replace, { get: function() { return o; } }); 'ab'.replace(o)"
        )?,
        "null"
    );
    let strict = realm.eval("'use strict'; undeclared = 1");
    match strict {
        Err(VmError::Exception { name, .. }) if name == "ReferenceError" => {}
        other => {
            return Err(VmError::Host(format!(
                "expected ReferenceError, got {other:?}"
            )));
        }
    }
    Ok(())
}
#[test]
fn regexp_last_index_is_an_observable_data_property() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §22.2.7.2 steps 4 and 15. `lastIndex` keeps the value
    // that was assigned — coercion happens only where a matcher reads it —
    // and every write is a strict `Set`, so a frozen cursor aborts.
    assert_eq!(
        eval(
            &mut realm,
            "var r = /a/; var boxed = { valueOf: function () { return 0; } };
             r.lastIndex = boxed;
             var found = r.exec('abc');
             [found[0], r.lastIndex === boxed].join(',')"
        )?,
        "a,true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var r = /a/g; var hit = r.exec('abc'); [hit[0], r.lastIndex].join(',')"
        )?,
        "a,1"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var r = /a/g; r.lastIndex = Infinity;
             [String(r.exec('abc')), r.lastIndex].join(',')"
        )?,
        "null,0"
    );
    assert_throws(
        &mut realm,
        "var r = /c/y; Object.defineProperty(r, 'lastIndex', { writable: false }); r.exec('abc')",
        "TypeError",
    )?;
    // The empty-match loops advance by code point under the `u` flag.
    assert_eq!(
        eval(
            &mut realm,
            "var m = /^|\\udf06/ug[Symbol.match]('\\ud834\\udf06'); m.length"
        )?,
        "1"
    );
    Ok(())
}
#[test]
fn regexp_constructor_accepts_regexp_like_objects() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §22.2.4.1 steps 1-4. `IsRegExp` decides the shape of
    // the conversion, a same-constructor call answers its argument, and the
    // source arrives through an ordinary `source`/`flags` read.
    assert_eq!(
        eval(&mut realm, "var re = /x/i; RegExp(re) === re")?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var o = { source: 'a+', flags: 'i' };
             o[Symbol.match] = true;
             var made = new RegExp(o);
             [made.source, made.flags, made instanceof RegExp].join(',')"
        )?,
        "a+,i,true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var o = { source: 'a+' };
             Object.defineProperty(o, 'flags', { get: function () { throw new RangeError('unread'); } });
             o[Symbol.match] = true;
             new RegExp(o, 'g').flags"
        )?,
        "g"
    );
    assert_throws(
        &mut realm,
        "var o = {}; Object.defineProperty(o, 'source', { get: function () { throw new RangeError('boom'); } });
         o[Symbol.match] = true; new RegExp(o)",
        "RangeError",
    )?;
    Ok(())
}
#[test]
fn regexp_empty_class_and_restricted_unicode_syntax() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §22.2.1.1 — `ClassRanges` may be empty, so `[]`
    // matches nothing and `[^]` matches any code unit.
    assert_eq!(
        eval(
            &mut realm,
            "var out = [new RegExp('[]').test(''), /[^]/.test('a'), /[]]/.test(']')];
             out.join(',')"
        )?,
        "false,true,false"
    );
    // Annex B's `\c` digit extension is unavailable in Unicode mode, and a
    // standalone `}` is a SyntaxError there.
    assert_throws(&mut realm, "new RegExp('[\\\\c0]', 'u')", "SyntaxError")?;
    assert_throws(&mut realm, "new RegExp('}', 'u')", "SyntaxError")?;
    assert_eq!(
        eval(
            &mut realm,
            "new RegExp('[\\\\c0]').test(String.fromCharCode(0x10))"
        )?,
        "true"
    );
    Ok(())
}
#[test]
fn eval_source_keeps_unpaired_surrogates_in_literals() -> Result<(), VmError> {
    let mut realm = realm()?;
    // A regular expression literal written through eval has real source
    // units, and an unpaired surrogate is one code unit — not U+FFFD.
    assert_eq!(
        eval(
            &mut realm,
            "var re = eval('/' + String.fromCharCode(0xD800) + '/');
             [re.source === String.fromCharCode(0xD800),
              re.source.length,
              re.toString().charCodeAt(1),
              re.test('a')].join(',')"
        )?,
        "true,1,55296,false"
    );
    // Annex B identity escape: the backslash stays part of the pattern
    // source and the surrogate is its operand.
    assert_eq!(
        eval(
            &mut realm,
            "var re = eval('/' + String.fromCharCode(0x5C) + String.fromCharCode(0xDC00) + '/');
             [re.source === String.fromCharCode(0x5C) + String.fromCharCode(0xDC00),
              re.source.length,
              re.test('a')].join(',')"
        )?,
        "true,2,false"
    );
    // A string literal with a raw lone surrogate keeps the exact unit.
    assert_eq!(
        eval(
            &mut realm,
            "var s = eval(\"'\" + String.fromCharCode(0xDC00) + \"'\");
             [s.length, s.charCodeAt(0)].join(',')"
        )?,
        "1,56320"
    );
    // A well-formed astral character is untouched by the exact-units path.
    assert_eq!(
        eval(
            &mut realm,
            "var re = eval('/' + String.fromCodePoint(0x1F600) + '/u');
             [re.source === String.fromCodePoint(0x1F600),
              re.test(String.fromCodePoint(0x1F600))].join(',')"
        )?,
        "true,true"
    );
    Ok(())
}
#[test]
fn regexp_source_escapes_slashes_and_line_terminators() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §22.2.6.13.1 `EscapeRegExpPattern` — `/source/flags`
    // must parse back to an equivalent literal.
    assert_eq!(
        eval(
            &mut realm,
            "var out = [new RegExp('/').source, new RegExp('a/b').source,
                        new RegExp('\\n').source, String(new RegExp('/'))];
             out.join('|')"
        )?,
        "\\/|a\\/b|\\n|/\\//"
    );
    Ok(())
}
#[test]
fn regexp_escape_covers_whitespace_and_surrogates() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Proposal: `EncodeForRegExpEscape`. Whitespace outside the control
    // table and unpaired surrogates take the `\xNN`/`\uNNNN` form so the
    // output is a valid pattern in every flag combination.
    assert_eq!(
        eval(
            &mut realm,
            "var out = [RegExp.escape('\\uFEFF'), RegExp.escape('\\u00A0'),
                        RegExp.escape('\\u202F'), RegExp.escape(' '),
                        RegExp.escape('\\uD800'), RegExp.escape('a-b')];
             out.join('|')"
        )?,
        "\\ufeff|\\xa0|\\u202f|\\x20|\\ud800|\\x61\\x2db"
    );
    Ok(())
}
#[test]
fn regexp_prototype_is_an_ordinary_object() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §22.2.6 — the prototype carries no RegExp internal
    // slots, so it brands as an ordinary object and `exec` on it throws.
    assert_eq!(
        eval(
            &mut realm,
            "var out = [Object.prototype.toString.call(RegExp.prototype),
                        String(RegExp.prototype.lastIndex),
                        RegExp.prototype.source, String(RegExp.prototype)];
             out.join(',')"
        )?,
        "[object Object],undefined,(?:),/(?:)/",
    );
    assert_throws(&mut realm, "RegExp.prototype.exec('')", "TypeError")?;
    assert_throws(&mut realm, "RegExp.prototype.test('')", "TypeError")?;
    Ok(())
}
#[test]
fn regexp_symbol_methods_have_spec_lengths() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        eval(
            &mut realm,
            "[RegExp.prototype[Symbol.match].length,
              RegExp.prototype[Symbol.search].length,
              RegExp.prototype[Symbol.replace].length,
              RegExp.prototype[Symbol.split].length,
              RegExp.prototype[Symbol.matchAll].length].join(',')"
        )?,
        "1,1,2,2,1"
    );
    Ok(())
}
#[test]
fn splice_past_uint32_length_is_a_range_error() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Two inserts at length 2^32-2 would wrap a u32 length. The spec
    // rejects an array length above 2^32-1 with RangeError.
    assert_throws(
        &mut realm,
        "var a = []; a.length = 4294967294; a.splice(4294967294, 0, 1, 2)",
        "RangeError",
    )?;
    Ok(())
}
fn assert_throws(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
    match realm.eval(source) {
        Err(VmError::Exception { name, .. }) if name == expected => Ok(()),
        other => Err(VmError::Host(format!(
            "expected {expected} from {source:?}, got {other:?}"
        ))),
    }
}
#[test]
fn eval_completion_directness_and_non_string_inputs() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §19.2.1, §19.2.1.1 steps 2 and 30. Non-strings are
    // returned unchanged and an empty/non-value-producing completion is undefined.
    assert_eq!(eval(&mut realm, "eval('1;2')")?, "2");
    assert_eq!(eval(&mut realm, "eval.length")?, "1");
    assert_eq!(
        eval(
            &mut realm,
            "delete eval.length; eval.hasOwnProperty('length') + ':' + eval.length"
        )?,
        "false:0"
    );
    assert_throws(&mut realm, "new eval('')", "TypeError")?;
    assert_eq!(
        eval(&mut realm, "eval('var completionless = 1')")?,
        "undefined"
    );
    assert_eq!(eval(&mut realm, "eval('')")?, "undefined");
    assert_eq!(
        eval(
            &mut realm,
            "var objectInput = {x: 1}; eval(objectInput) === objectInput"
        )?,
        "true"
    );
    assert_eq!(
        eval(&mut realm, "eval(3) === 3 && eval(null) === null")?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var symInput = Symbol('s'); eval(symInput) === symInput"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "try { eval('throw new TypeError(\\'boom\\')') } catch (e) { e.name + ':' + e.message }"
        )?,
        "TypeError:boom"
    );
    // `(0, eval)` and another reference are indirect; the parenthesized exact
    // identifier remains a direct-eval syntactic form (ECMA-262 §13.3.6.1).
    assert_eq!(
        eval(
            &mut realm,
            "function indirectLocal() { var x = 1; (0,eval)('x = 9'); return x } indirectLocal()"
        )?,
        "1"
    );
    assert_eq!(
        eval(
            &mut realm,
            "function directLocal() { var x = 1; (eval)('x = 9'); return x } directLocal()"
        )?,
        "9"
    );
    assert_eq!(
        eval(
            &mut realm,
            "function shadowed(eval) { return eval('1') } shadowed(function() { return 7 })"
        )?,
        "7"
    );
    assert_eq!(
        eval(
            &mut realm,
            "function intrinsicParam(eval) { var x = 1; eval('x = 4'); return x } intrinsicParam(eval)"
        )?,
        "4"
    );
    Ok(())
}
#[test]
fn eval_environments_strictness_closures_this_newtarget_and_super() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §19.2.1.1 steps 16–18 and its note. Non-strict direct
    // eval instantiates vars/functions in the caller VariableEnvironment;
    // lexical declarations always stay in the fresh eval LexicalEnvironment.
    assert_eq!(
        eval(
            &mut realm,
            "function directVars() { var x = 1; eval('x = 4; var inserted = 5; function hoisted(){ return x + inserted }; let hidden = 6'); return inserted + hoisted() + (typeof hidden === 'undefined' ? 1 : 0) } directVars()"
        )?,
        "15"
    );
    assert_eq!(eval(&mut realm, "typeof inserted")?, "undefined");
    assert_eq!(eval(&mut realm, "typeof hoisted")?, "undefined");
    assert_eq!(eval(&mut realm, "eval('let confined = 8; confined')")?, "8");
    assert_eq!(eval(&mut realm, "typeof confined")?, "undefined");
    assert_eq!(
        eval(
            &mut realm,
            "var evalClosure; eval('let captured = 8; evalClosure = function(){ return captured }'); evalClosure()"
        )?,
        "8"
    );
    // Strict eval code (whether inherited or declared) confines vars to eval.
    assert_eq!(
        eval(
            &mut realm,
            "function strictCaller() { 'use strict'; var x = 1; eval('var strictHidden = 2; x = 3'); return x + (typeof strictHidden === 'undefined' ? 1 : 0) } strictCaller()"
        )?,
        "4"
    );
    assert_eq!(
        eval(
            &mut realm,
            "function strictSource() { var x = 1; eval('\\'use strict\\'; var strictHidden2 = 2; x = 4'); return x + (typeof strictHidden2 === 'undefined' ? 1 : 0) } strictSource()"
        )?,
        "5"
    );
    assert_eq!(
        eval(
            &mut realm,
            "function strictWith() { 'use strict'; try { eval('with ({}) {}'); return 'no error' } catch (e) { return e.name } } strictWith()"
        )?,
        "SyntaxError"
    );
    // Indirect eval uses the global environment even in a function.
    assert_eq!(
        eval(
            &mut realm,
            "function indirectGlobal() { var x = 1; (0,eval)('x = 9; var indirectInserted = 2'); return x } indirectGlobal()"
        )?,
        "1"
    );
    assert_eq!(eval(&mut realm, "indirectInserted")?, "2");
    // `this` and `new.target` follow a direct caller; indirect/top-level eval
    // rejects `new.target` as required by §19.2.1.1 step 11.5.
    assert_eq!(
        eval(
            &mut realm,
            "function thisEval() { return eval('this === globalThis') } thisEval()"
        )?,
        "true"
    );
    assert_eq!(
        eval(
            &mut realm,
            "var targetSeen; function Target() { targetSeen = eval('new.target === Target') } new Target(); targetSeen"
        )?,
        "true"
    );
    assert_throws(&mut realm, "eval('new.target')", "SyntaxError")?;
    assert_throws(&mut realm, "(0,eval)('new.target')", "SyntaxError")?;
    // Super property/call permissions follow the direct caller. The super()
    // case initializes the caller's derived-constructor this binding.
    assert_eq!(
        eval(
            &mut realm,
            "var superProto = {x: 42}; var superObj = {__proto__: superProto, m() { return eval('super.x') }}; superObj.m()"
        )?,
        "42"
    );
    assert_throws(&mut realm, "eval('super.x')", "SyntaxError")?;
    assert_eq!(
        eval(
            &mut realm,
            "class EvalBase { constructor() { this.base = 2 } } class EvalDerived extends EvalBase { constructor() { eval('super()'); this.own = this.base + 1 } } new EvalDerived().own"
        )?,
        "3"
    );
    Ok(())
}
#[test]
fn bigint_literals_arithmetic_and_errors() -> Result<(), VmError> {
    let mut realm = realm()?;
    // Spec: ECMA-262 §6.1.6.2, §12.8.3, §13.15.3.
    assert_eq!(eval(&mut realm, "1n + 2n")?, "3");
    assert_eq!(realm.eval("1n + 2n")?.type_of, "bigint");
    assert_eq!(eval(&mut realm, "typeof 1n")?, "bigint");
    assert_eq!(eval(&mut realm, "typeof 1n === 'bigint'")?, "true");
    assert_eq!(eval(&mut realm, "5n - 8n")?, "-3");
    assert_eq!(eval(&mut realm, "6n * 7n")?, "42");
    assert_eq!(eval(&mut realm, "-5n")?, "-5");
    assert_eq!(eval(&mut realm, "10n / 3n")?, "3");
    assert_eq!(eval(&mut realm, "-10n / 3n")?, "-3");
    assert_eq!(eval(&mut realm, "10n % 3n")?, "1");
    assert_eq!(eval(&mut realm, "-10n % 3n")?, "-1");
    assert_eq!(eval(&mut realm, "2n ** 64n")?, "18446744073709551616");
    assert_eq!(
        eval(&mut realm, "9007199254740993n + 1n")?,
        "9007199254740994"
    );
    assert_eq!(eval(&mut realm, "0xFFn + 0b1n + 0o10n")?, "264");
    assert_eq!(eval(&mut realm, "1n << 64n")?, "18446744073709551616");
    assert_eq!(eval(&mut realm, "-8n >> 2n")?, "-2");
    assert_eq!(eval(&mut realm, "-1n >> 100n")?, "-1");
    assert_eq!(eval(&mut realm, "(6n & 3n) + (4n | 1n) + (5n ^ 3n)")?, "13");
    assert_eq!(eval(&mut realm, "~0n")?, "-1");
    assert_eq!(eval(&mut realm, "-0n === 0n")?, "true");
    assert_eq!(eval(&mut realm, "2n < 3n && 3n >= 3n")?, "true");
    assert_eq!(eval(&mut realm, "2n < 3 && 3n > 2.5")?, "true");
    assert_eq!(eval(&mut realm, "1n == 1 && !(1n === 1)")?, "true");
    assert_eq!(eval(&mut realm, "1n == '1' && 0n == false")?, "true");
    assert_eq!(eval(&mut realm, "'x' + 1n")?, "x1");
    assert_eq!(eval(&mut realm, "!0n && !(!1n)")?, "true");
    assert_eq!(eval(&mut realm, "let a = 1n; a += 2n; a")?, "3");
    assert_eq!(eval(&mut realm, "let c = 1n; c++; ++c")?, "3");
    assert_eq!(eval(&mut realm, "let d = 3; d++; d")?, "4");
    assert_eq!(eval(&mut realm, "let o = {v: 40n}; o.v + 2n")?, "42");
    assert_eq!(
        eval(&mut realm, "function inc(x){ return x + 1n } inc(41n)")?,
        "42"
    );
    assert_eq!(eval(&mut realm, "Number(42n)")?, "42");
    assert_eq!(
        eval(&mut realm, "try { 1n + 1 } catch (e) { e.name }")?,
        "TypeError"
    );
    assert_throws(&mut realm, "1n + 1", "TypeError")?;
    assert_throws(&mut realm, "1n - 1", "TypeError")?;
    assert_throws(&mut realm, "1n * 2", "TypeError")?;
    assert_throws(&mut realm, "+1n", "TypeError")?;
    assert_throws(&mut realm, "1n >>> 1n", "TypeError")?;
    assert_throws(&mut realm, "Math.abs(1n)", "TypeError")?;
    assert_throws(&mut realm, "JSON.stringify(1n)", "TypeError")?;
    assert_throws(&mut realm, "1n / 0n", "RangeError")?;
    assert_throws(&mut realm, "1n % 0n", "RangeError")?;
    assert_throws(&mut realm, "2n ** -1n", "RangeError")?;
    // Bindings and snapshots keep the side table.
    eval(&mut realm, "let kept = 41n")?;
    let saved = realm.snapshot()?;
    eval(&mut realm, "kept = 1n")?;
    realm.restore(&saved)?;
    assert_eq!(eval(&mut realm, "kept + 1n")?, "42");
    Ok(())
}
