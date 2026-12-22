use super::{Realm, VmError};

/// A production-shaped nursery, so an allocating callback scavenges the
/// young generation while a native builtin still holds values from before
/// the call. The narrow shared test cage tenures too early to collect
/// inside one callback.
fn realm() -> Result<Realm, VmError> {
    Realm::with_config(ae_gc::GcConfig {
        reserved_bytes: 256 * 1024 * 1024,
        nursery_semi_space_bytes: 8 * 1024 * 1024,
        tenure_age: 2,
    })
}

fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
    Ok(realm.eval(source)?.value)
}

/// Dead-on-the-next-iteration allocation inside a callback: enough cells
/// to cross the minor trigger, so the scavenge copies live objects to the
/// survivor space while the builtin still holds the old addresses.
const ALLOCATE: &str = "for (var i = 0; i < 24000; i += 1) { ({ i: i }); }";

/// `%TypedArray%.prototype.map` creates the result view, then calls the
/// callback once per element and writes through the destination handle.
/// The destination, the receiver, the callback and `thisArg` are native
/// locals in the builtin — a collecting callback moves the nursery under
/// them, so they must be native roots reread through their pins.
#[test]
fn typed_array_map_keeps_its_result_across_a_collecting_callback() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var sample = new Uint8Array(3);
             var out = sample.map(function (value, index) {{
               {ALLOCATE}
               return index + 1;
             }});
             out.length + ':' + out[0] + ':' + out[1] + ':' + out[2]"
        ),
    )?;
    assert_eq!(value, "3:1:2:3");
    Ok(())
}

/// `%TypedArray%.prototype.filter` rereads the receiver for every element
/// read after a callback, and allocates its result only after the last
/// callback. Both the receiver handle and the retained element list are
/// native locals across the callback.
#[test]
fn typed_array_filter_keeps_its_receiver_across_a_collecting_callback() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var sample = new Uint8Array([1, 2, 3, 4]);
             var out = sample.filter(function (value) {{
               {ALLOCATE}
               return value % 2 === 0;
             }});
             out.length + ':' + out[0] + ':' + out[1]"
        ),
    )?;
    assert_eq!(value, "2:2:4");
    Ok(())
}

/// The reduce accumulator starts as the `initial` argument and is passed
/// back into every callback, so it is a mutable native local rather than a
/// plain value.
#[test]
fn typed_array_reduce_keeps_its_accumulator_across_a_collecting_callback() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var sample = new Uint8Array([1, 2, 3]);
             var seed = {{ total: 0 }};
             var out = sample.reduce(function (accumulator, value) {{
               {ALLOCATE}
               accumulator.total += value;
               return accumulator;
             }}, seed);
             (out === seed) + ':' + out.total"
        ),
    )?;
    assert_eq!(value, "true:6");
    Ok(())
}

/// `ArrayBuffer.prototype.sliceToImmutable` converts `start` and then
/// `end`; the second argument is the dispatcher's copy and the `start`
/// conversion runs page script, so `end` is a native root.
#[test]
fn slice_to_immutable_keeps_its_end_bound_across_a_collecting_start() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var buffer = new ArrayBuffer(8);
             var start = {{ valueOf: function () {{
               {ALLOCATE}
               return 2;
             }} }};
             var end = {{ valueOf: function () {{ return 6; }} }};
             var slice = buffer.sliceToImmutable(start, end);
             slice.byteLength + ':' + slice.immutable"
        ),
    )?;
    assert_eq!(value, "4:true");
    Ok(())
}

/// `ApplyStringOrNumericBinaryOperator` converts the left operand and then
/// the right one. A `valueOf` on the right operand scavenges the nursery
/// while the freshly created left string is still held by the operator.
#[test]
fn add_keeps_its_left_primitive_across_a_collecting_right_operand() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var n = 1;
             var left = 'a' + n;
             var right = {{ valueOf: function () {{
               {ALLOCATE}
               return 'b';
             }} }};
             left + right"
        ),
    )?;
    assert_eq!(value, "a1b");
    Ok(())
}

/// `Temporal.Duration.compare` converts `one`, then `two`, then the
/// options bag. Each conversion runs getters, so the dispatcher's later
/// arguments are stale copies unless they are native roots.
#[test]
fn duration_compare_keeps_its_arguments_across_a_collecting_field() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "var one = {{ days: {{ valueOf: function () {{
               {ALLOCATE}
               return 1;
             }} }} }};
             var two = {{ days: 2 }};
             var options = {{ relativeTo: {{ year: 2000, month: 1, day: 1 }} }};
             String(Temporal.Duration.compare(one, two, options))"
        ),
    )?;
    assert_eq!(value, "-1");
    Ok(())
}

/// `FinishDynamicImport` holds the import promise across module evaluation,
/// which runs the imported module's body (including top-level await) and
/// can scavenge the nursery. The job's promise is a native root.
#[test]
fn dynamic_import_keeps_its_promise_across_collecting_module_evaluation() -> Result<(), VmError> {
    let mut realm = realm()?;
    realm.set_script_referrer("/a.js");
    realm.set_module_loader(|id| match id {
        "/big.js" => Ok(format!(
            "{ALLOCATE}
             export const total = 42;"
        )),
        other => Err(format!("missing module {other}")),
    });
    let value = realm.eval_modules(
        &[(
            "/a.js".to_owned(),
            "const ns = await import('./big.js'); ns.total".to_owned(),
        )],
        "/a.js",
    )?;
    assert_eq!(value.value, "42");
    Ok(())
}

/// `with (proxy)` triggers arbitrary JS inside `has`, `get`, and `set` traps
/// during identifier resolution (`lookup`, `read_found`, `set_name`,
/// `resolve_name_ref`, `get_name_ref`, `set_name_ref`, `call_name`,
/// `typeof_name`, `delete_name`). When those traps scavenge/compact the
/// nursery, the enclosing lexical environment chain, proxy target, receiver,
/// and assigned value must all remain rooted (ECMA-262 §8.1.1.2).
#[test]
fn with_proxy_identifier_ops_keep_roots_across_collecting_traps() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "function run() {{
               let outer = 'outer-ok';
               let target = {{ count: 10, tag: 'init', bump(v) {{ return this === proxy ? v + 1 : -1; }} }};
               let proxy = new Proxy(target, {{
                 has(t, k) {{
                   {ALLOCATE}
                   return k in t;
                 }},
                 get(t, k, r) {{
                   {ALLOCATE}
                   return Reflect.get(t, k, r);
                 }},
                 set(t, k, v, r) {{
                   {ALLOCATE}
                   return Reflect.set(t, k, v, r);
                 }}
               }});
               let out = [];
               with (proxy) {{
                 // Miss on proxy -> must walk rooted parent env to read `outer`.
                 out.push(outer);
                 // Hit + compound assignment + object value write + method call.
                 count += 5;
                 tag = {{ nested: 'alive' }};
                 out.push(String(count));
                 out.push(tag.nested);
                 out.push(String(bump(41)));
                 out.push(typeof outer);
               }}
               return out.join('|');
             }}
             run()"
        ),
    )?;
    assert_eq!(value, "outer-ok|15|alive|42|string");
    Ok(())
}

/// Object spread (`{ ...src }`), object rest (`const { a, ...rest } = src`),
/// `Object.assign`, array spread (`[...iter]`), and call-argument spread
/// (`fn(...iter)`) invoke user getters, setters, or iterator `.next()` hooks
/// between property reads and writes. When those hooks scavenge/compact the
/// nursery, every source, target, iterator, and result handle must stay
/// rooted (ECMA-262 §7.3.24, §13.15.5.1, §20.1.2.1).
#[test]
fn spread_rest_and_object_assign_keep_roots_across_collecting_getters_and_iterators()
-> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "function makeSource(tag) {{
               return {{
                 get a() {{ {ALLOCATE} return tag + '-a'; }},
                 get b() {{ {ALLOCATE} return tag + '-b'; }},
                 get c() {{ {ALLOCATE} return tag + '-c'; }}
               }};
             }}
             function makeIter(prefix) {{
               let idx = 0;
               return {{
                 [Symbol.iterator]() {{ return this; }},
                 next() {{
                   {ALLOCATE}
                   if (idx < 3) {{ return {{ done: false, value: prefix + (idx++) }}; }}
                   return {{ done: true, value: undefined }};
                 }}
               }};
             }}
             const spread = {{ ...makeSource('s') }};
             const {{ a: omitted, ...rest }} = makeSource('r');
             const assigned = Object.assign({{ base: 'ok' }}, makeSource('x'), makeSource('y'));
             const arr = [...makeIter('m')];
             const joinArgs = (...xs) => xs.join(',');
             const called = joinArgs(...makeIter('n'));
             [
               spread.a + ':' + spread.b + ':' + spread.c,
               omitted + ':' + ('a' in rest) + ':' + rest.b + ':' + rest.c,
               assigned.base + ':' + assigned.a + ':' + assigned.c,
               arr.join(','),
               called
             ].join('|')"
        ),
    )?;
    assert_eq!(
        value,
        "s-a:s-b:s-c|r-a:false:r-b:r-c|ok:y-a:y-c|m0,m1,m2|n0,n1,n2"
    );
    Ok(())
}

/// `Map` and `Set` lazy hash indexing preserves ECMA-262 §24.1–§24.2
/// `SameValueZero` lookup semantics across strings (including lone
/// surrogates), `-0`/`+0`/`NaN`, `BigInt`, `Symbol`, heap object keys
/// relocated by minor/major GC, deletions, re-insertions, and `clear()`.
#[test]
fn map_and_set_hash_index_handles_large_collections_deletes_clear_and_gc_relocation()
-> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        &format!(
            "const m = new Map();
             const s = new Set();
             const objs = [];
             for (let k = 0; k < 200; k += 1) {{
               const key = 'url-' + k;
               m.set(key, k);
               s.add(key);
             }}
             for (let k = 0; k < 40; k += 1) {{
               const obj = {{ id: k }};
               objs.push(obj);
               m.set(obj, 'obj-' + k);
               s.add(obj);
             }}
             const sym = Symbol('k');
             m.set(-0, 'zero');
             m.set(NaN, 'nan');
             m.set(42n, 'big');
             m.set(sym, 'sym');
             m.set('\\uD800', 'hi-surr');
             m.set('\\uD801', 'hi-surr-2');
             // Trigger moving nursery collections so object pointers relocate.
             {ALLOCATE}
             const beforeDel = [
               m.get('url-199'),
               s.has('url-0'),
               m.get(objs[0]),
               m.get(objs[39]),
               s.has(objs[17]),
               m.get(0),
               m.get(NaN),
               m.get(42n),
               m.get(sym),
               m.get('\\uD800'),
               m.get('\\uD801'),
               m.size
             ].join(',');
             m.delete('url-50');
             m.delete(objs[10]);
             s.delete('url-50');
             s.delete(objs[10]);
             const afterDel = [
               m.has('url-50'),
               m.has(objs[10]),
               s.has('url-50'),
               s.has(objs[10]),
               m.size
             ].join(',');
             m.set('url-50', 999);
             const readded = m.get('url-50');
             m.clear();
             s.clear();
             m.set('fresh', 1);
             [beforeDel, afterDel, readded, m.size, s.size, m.get('fresh')].join('|')"
        ),
    )?;
    assert_eq!(
        value,
        "199,true,obj-0,obj-39,true,zero,nan,big,sym,hi-surr,hi-surr-2,246|false,false,false,false,244|999|1|0|1"
    );
    Ok(())
}

/// Zero-allocation string `===` matches ECMA-262 §6.1.4 & §7.2.15 across
/// ASCII, multi-byte UTF-8, lazily-cached `code_units`, and unpaired surrogates.
#[test]
fn strict_eq_handles_ascii_unicode_cached_units_and_lone_surrogates() -> Result<(), VmError> {
    let mut realm = realm()?;
    let value = eval(
        &mut realm,
        r#"
        const a1 = "hello-" + "world";
        const a2 = "hello-world";
        const u1 = "caf\u00e9-\u{1F680}";
        const u2 = "caf\u00e9-" + "\u{1F680}";
        // Force code_units caching on u1 only to exercise mixed fast/units comparison.
        void u1.charCodeAt(0);
        const s1 = "\uD800";
        const s2 = "\uD800";
        const s3 = "\uD801";
        // Boxed String wrapper objects must compare by identity, never by primitive text (ECMA-262 §7.2.15).
        const w1 = new String("abc");
        const w2 = new String("abc");
        const m = new Map();
        const s = new Set();
        for (let i = 0; i < 24; i++) {
          m.set("k" + i, i);
          s.add("k" + i);
        }
        m.set("abc", "prim");
        m.set(w1, "box1");
        m.set(w2, "box2");
        s.add("abc");
        s.add(w1);
        [
          a1 === a2,
          u1 === u2,
          u1 === a1,
          s1 === s2,
          s1 === s3,
          w1 === "abc",
          "abc" === w1,
          w1 === w2,
          w1 === w1,
          m.get("abc"),
          m.get(w1),
          m.get(w2),
          s.has("abc"),
          s.has(w1),
          s.has(w2),
        ].join(",")
        "#,
    )?;
    assert_eq!(
        value,
        "true,true,false,true,false,false,false,false,true,prim,box1,box2,true,true,false"
    );
    Ok(())
}

/// Wall-clock `eval_deadline` bounds a single runaway script execution
/// (such as an interaction-probe click handler) cleanly with
/// `VmError::BudgetExceeded` without hanging for the full instruction budget.
#[test]
fn eval_deadline_interrupts_runaway_loop() -> Result<(), VmError> {
    let mut realm = realm()?;
    let past = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_millis(1))
        .unwrap_or_else(std::time::Instant::now);
    realm.set_eval_deadline(Some(past));
    let outcome = realm.eval("let n = 0; for (let i = 0; i < 100000; i++) { n += i; } n");
    assert!(
        matches!(&outcome, Err(VmError::Host(msg)) if msg.contains("deadline")),
        "expected deadline Host error, got {outcome:?}"
    );
    realm.set_eval_deadline(None);
    assert_eq!(eval(&mut realm, "1 + 2")?, "3");
    Ok(())
}

/// Spec: WHATWG HTML §8.1.7.2 & §8.6 — `next_wake_deadline_ms` returns
/// `None` when idle, the earliest pending timer deadline, or `Some(now)`
/// immediately when `requestAnimationFrame` is queued.
#[test]
fn next_wake_deadline_ms_tracks_timers_and_animation_frames() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(realm.next_wake_deadline_ms(10.0), None);
    realm.eval("setTimeout(() => {}, 50);")?;
    assert_eq!(realm.next_wake_deadline_ms(10.0), Some(50.0));
    realm.eval("requestAnimationFrame(() => {});")?;
    assert_eq!(realm.next_wake_deadline_ms(10.0), Some(10.0));
    let (frames, _) = realm.run_rendering_update(10.0)?;
    assert_eq!(frames, 1);
    assert_eq!(realm.next_wake_deadline_ms(10.0), Some(50.0));
    let outcome = realm.run_due_timers(50)?;
    assert_eq!(outcome.fired, 1);
    assert_eq!(realm.next_wake_deadline_ms(50.0), None);
    Ok(())
}

/// Spec: W3C Cooperative Scheduling of Background Tasks §§4–6 —
/// `requestIdleCallback`, `cancelIdleCallback`, and `IdleDeadline`
/// (`didTimeout`, bounded `timeRemaining()`, ordering after due timers,
/// and deferring reentrant registrations to the next pump).
#[test]
fn request_idle_callback_schedules_cancels_and_reports_deadlines() -> Result<(), VmError> {
    let mut realm = realm()?;
    eval(
        &mut realm,
        r"
        var log = [];
        var ctorThrows = false;
        try { new IdleDeadline(); } catch (e) { ctorThrows = e instanceof TypeError; }
        var badThisThrows = false;
        try { Object.getOwnPropertyDescriptor(IdleDeadline.prototype, 'didTimeout').get.call({}); }
        catch (e) { badThisThrows = e instanceof TypeError; }
        var c1 = requestIdleCallback(function (d) {
          'use strict';
          var r = d.timeRemaining();
          log.push('i1:' + (this === undefined) + ':' + (d instanceof IdleDeadline) + ':' + d.didTimeout + ':' + (r > 0 && r <= 50));
          requestIdleCallback(function (d2) {
            log.push('reentrant:' + d2.didTimeout);
          });
        });
        var c2 = requestIdleCallback(function () { log.push('cancelled'); });
        cancelIdleCallback(c2);
        setTimeout(function () { log.push('timer0'); }, 0);
        ",
    )?;
    assert_eq!(realm.next_wake_deadline_ms(0.0), Some(0.0));
    let first = realm.run_due_timers(0)?;
    assert_eq!(first.errors, Vec::<String>::new());
    assert_eq!(first.fired, 2);
    // Reentrant idle callback must be deferred to the next pump, not fired in the first.
    assert_eq!(
        eval(
            &mut realm,
            "ctorThrows + ',' + badThisThrows + '|' + log.join(',')"
        )?,
        "true,true|timer0,i1:true:true:false:true"
    );
    // Schedule a timed-out idle callback before advancing clock past its timeout.
    eval(
        &mut realm,
        r"
        requestIdleCallback(function (d) {
          log.push('timedout:' + d.didTimeout + ':' + d.timeRemaining());
        }, { timeout: 25 });
        ",
    )?;
    let second = realm.run_due_timers(100)?;
    assert_eq!(second.errors, Vec::<String>::new());
    assert_eq!(second.fired, 2);
    assert_eq!(
        eval(&mut realm, "log.join(',')")?,
        "timer0,i1:true:true:false:true,reentrant:false,timedout:true:0"
    );
    assert_eq!(realm.next_wake_deadline_ms(100.0), None);
    Ok(())
}

/// Spec: ECMA-262 §10.4.2 (Array exotic objects) & SPEC §9 (write barriers
/// and snapshot codec) — verifies hybrid dense/sparse `ElementTable` across
/// dense growth absorbing sparse keys, holes, deletion, sparse reverse/forward
/// jumps, length truncation, moving GC, and snapshot round-trip; also verifies
/// O(1) `mutate_cell_field` property stores (`push_data`/`def_val`/`defineProperty`)
/// preserve old->young generational write barriers across minor GC.
#[test]
fn hybrid_element_table_and_o1_property_barriers_survive_gc_and_snapshot() -> Result<(), VmError> {
    let mut vm = realm()?;
    let out = eval(
        &mut vm,
        r"
        // 1. Hybrid dense + sparse ElementTable: sparse key absorbed when dense grows past it.
        var a = [10, 20, 30];
        a[80] = { tag: 'absorbed' };
        a[200000] = { tag: 'far-sparse' };
        for (var i = 3; i < 80; i++) a[i] = i;
        delete a[2];
        var has2 = 2 in a;
        var has80 = 80 in a;
        var hasFar = 200000 in a;
        var lastBeforeFar = a.findLastIndex(function (v, idx) { return idx < 100 && v !== undefined; });
        var firstAfter1 = a.indexOf(3);
        var keysTail = Object.keys(a).slice(-3).join(',');

        // 2. O(1) mutate_cell_field property barriers across old->young + minor GC.
        var holder = {};
        for (var k = 0; k < 200; k++) {
          Object.defineProperty(holder, 'p' + k, {
            value: { n: k },
            writable: true,
            enumerable: true,
            configurable: true,
          });
        }
        // Force minor GCs so `holder` promotes to old space, then write fresh young objects.
        for (var g = 0; g < 1200; g++) ({ junk: g, s: 'x' + g });
        holder.p0 = { n: 9001 };
        holder.fresh = { n: 9002 };
        Object.defineProperty(holder, 'p1', { value: { n: 9003 } });
        for (var g2 = 0; g2 < 1200; g2++) ({ junk: g2, s: 'y' + g2 });

        [
          has2, has80, hasFar, a[80].tag, a[200000].tag,
          lastBeforeFar, firstAfter1, keysTail,
          holder.p0.n, holder.p1.n, holder.fresh.n, holder.p199.n
        ].join('|')
        ",
    )?;
    assert_eq!(
        out,
        "false|true|true|absorbed|far-sparse|80|3|79,80,200000|9001|9003|9002|199"
    );
    // 3. Snapshot round-trip preserves both dense and sparse elements and O(1)-stored properties.
    let image = vm.snapshot()?;
    let mut restored = realm()?;
    restored.restore(&image)?;
    let restored_out = eval(
        &mut restored,
        "[(2 in a), a[0], a[79], a[80].tag, a[200000].tag, a.length, holder.p0.n, holder.fresh.n].join('|')",
    )?;
    assert_eq!(
        restored_out,
        "false|10|79|absorbed|far-sparse|200001|9001|9002"
    );
    Ok(())
}

/// Spec: ECMA-262 §13.5.1.2 (`delete` UnaryExpression) & §13.3.9.1
/// (`OptionalExpression` evaluation) — optional chains inside `delete`
/// short-circuit to `true` without evaluating subsequent segments or
/// throwing `TypeError`, while grouping parentheses `(a?.b).c` end the
/// optional chain and still throw on nullish bases.
#[test]
fn delete_optional_chain_short_circuits_per_ecma262() -> Result<(), VmError> {
    let mut vm = realm()?;
    let out = eval(
        &mut vm,
        r"
        'use strict';
        var sideEffects = 0;
        function bump() { sideEffects++; return 'k'; }
        var n = null;
        var u = undefined;
        var r1 = delete n?.ref;
        var r2 = delete u?.a.b.c;
        var r3 = delete n?.[bump()];
        var r4 = delete (n?.ref);
        var parenThrew = false;
        try { delete (n?.a).b; } catch (e) { parenThrew = e instanceof TypeError; }
        var box = { props: { ref: 42, keep: 1 } };
        var r5 = delete box.props?.ref;
        var holder = {
            target: { x: 7, y: 8 },
            getTarget() { return this.target; }
        };
        var r6 = delete holder?.getTarget().x;
        var r7 = delete n?.getTarget().x;
        [
            r1, r2, r3, r4, sideEffects, parenThrew,
            r5, ('ref' in box.props), box.props.keep,
            r6, ('x' in holder.target), holder.target.y, r7
        ].join('|')
        ",
    )?;
    assert_eq!(
        out,
        "true|true|true|true|0|true|true|false|1|true|false|8|true"
    );
    Ok(())
}

/// Spec: ECMA-262 §10.4.5.8, §10.4.5.9, & §23.2.4.1 — fast-path numeric
/// `TypedArray` element reads/writes preserve `-0` indexing, clamping,
/// `BigInt64Array`, out-of-bounds, detached-buffer, and side-effecting
/// `valueOf` conversion ordering semantics.
#[test]
fn typed_array_fast_indexed_get_and_set_preserve_ecma262_semantics() -> Result<(), VmError> {
    let mut vm = realm()?;
    let out = eval(
        &mut vm,
        r"
        'use strict';
        var u8 = new Uint8Array([10, 20, 30]);
        var negZero = -0;
        u8[negZero] = 99;
        u8[1] = 257;
        u8[99] = 5;
        var clamped = new Uint8ClampedArray(2);
        clamped[0] = 300;
        clamped[1] = -5;
        var i32 = new Int32Array(2);
        i32[0] = -42;
        var b64 = new BigInt64Array(1);
        b64[0] = 1234567890123n;
        var gcView = new Uint8Array(4);
        gcView[0] = {
            valueOf() {
                for (var g = 0; g < 1500; g++) ({ junk: g, s: 'gc' + g });
                return 77;
            }
        };
        var ab = new ArrayBuffer(4);
        var view = new Uint8Array(ab);
        view[0] = 7;
        var converted = 0;
        view[0] = { valueOf() { converted++; ab.transfer(); return 55; } };
        var afterDetach = view[0];
        view[0] = 88;
        [
            u8[0], u8[1], u8[2], String(u8[99]), String(u8[-1]),
            clamped[0], clamped[1], i32[0], String(b64[0]),
            gcView[0], converted, String(afterDetach), String(view[0])
        ].join('|')
        ",
    )?;
    assert_eq!(
        out,
        "99|1|30|undefined|undefined|255|0|-42|1234567890123|77|1|undefined|undefined"
    );
    Ok(())
}
