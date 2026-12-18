//! Multi-region all-tier differential parity, exotic property guards,
//! callback exception retention, nursery GC pressure, and single-side-effect
//! bailout verification (SPEC.md §14, ECMA-262 §10.4.2, §10.4.4, §23.1.3).

use ae_gc::GcConfig;
use ae_jit::tier3::{eval_tier3_programs_report, tier3_regions};
use ae_jit::{
    BailoutReason, Tier1Options, eval_tier1_programs_report, tier1_returns, tier2_regions,
};
use ae_js_vm::{EvalOutcome, Realm};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn tight_nursery_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 1,
    }
}

fn assert_all_tiers_match_tier0(
    source: &str,
    min_t1: u32,
    min_t2: u32,
    min_t3: u32,
) -> Result<EvalOutcome, Box<dyn std::error::Error>> {
    let expected = Realm::with_config(tight_nursery_cage())?.eval(source)?;

    let (t1_programs, _) = tier1_returns(source)?;
    let t1 = eval_tier1_programs_report(
        t1_programs,
        &mut Realm::with_config(tight_nursery_cage())?,
        source,
        Tier1Options::default(),
    );
    let t1_outcome = t1.outcome?;
    assert_eq!(t1_outcome, expected, "Tier 1 diverged on:\n{source}");
    assert!(
        t1.completed >= min_t1,
        "Tier 1 expected >= {min_t1} completions, got {} ({:?}):\n{source}",
        t1.completed,
        t1.regions
    );

    let (t2_programs, _) = tier2_regions(source)?;
    let t2 = eval_tier1_programs_report(
        t2_programs,
        &mut Realm::with_config(tight_nursery_cage())?,
        source,
        Tier1Options::default(),
    );
    let t2_outcome = t2.outcome?;
    assert_eq!(t2_outcome, expected, "Tier 2 diverged on:\n{source}");
    assert!(
        t2.completed >= min_t2,
        "Tier 2 expected >= {min_t2} completions, got {} ({:?}):\n{source}",
        t2.completed,
        t2.regions
    );

    let (t3_programs, _) = tier3_regions(source)?;
    let t3 = eval_tier3_programs_report(
        t3_programs,
        &mut Realm::with_config(tight_nursery_cage())?,
        source,
        Tier1Options::default(),
    );
    let t3_outcome = t3.outcome?;
    assert_eq!(t3_outcome, expected, "Tier 3 diverged on:\n{source}");
    assert!(
        t3.completed >= min_t3,
        "Tier 3 expected >= {min_t3} completions, got {} ({:?}):\n{source}",
        t3.completed,
        t3.regions
    );

    Ok(expected)
}

#[test]
fn dormant_helpers_do_not_shadow_active_callbacks_across_tiers() -> TestResult {
    for directive in ["", "'use strict';"] {
        let source = format!(
            "{directive}
            function unusedArithmetic(x) {{ return x + 100; }}
            function unusedPredicate(a, b) {{ return a === b; }}
            var target = 'needle';
            function callbackfn(val, idx, obj) {{
                if (idx === 1) return val === target;
                return false;
            }}
            var res = ['hay', 'needle', 'straw'].some(callbackfn);
            String(res);
            "
        );
        // `some` visits indices 0 ('hay' -> false) and 1 ('needle' -> true), short-circuiting after 2 calls.
        let outcome = assert_all_tiers_match_tier0(&source, 1, 2, 2)?;
        assert_eq!(outcome.value, "true");
    }
    Ok(())
}

#[test]
fn fallback_return_region_completes_after_prefix_guard_bailout() -> TestResult {
    // `obj.length` on an accessor property bails the `OwnInt32Property`
    // prefix guard without running the getter; Tier 0 then runs the getter
    // once, evaluates `obj.length + val`, and enters the fallback
    // strict-equality return region natively.
    let source = "
        var lengthReads = 0;
        var like = {
            0: 11,
            1: 12,
            get length() {
                lengthReads += 1;
                return 2;
            }
        };
        function callbackfn(val, idx, obj) {
            return (obj.length & 255) === 2;
        }
        var found = Array.prototype.some.call(like, callbackfn);
        found + ':' + lengthReads;
    ";
    let expected = Realm::new()?.eval(source)?;
    assert_eq!(expected.value, "true:2");

    for (tier_name, run) in [
        ("tier2", {
            let (programs, _) = tier2_regions(source)?;
            eval_tier1_programs_report(
                programs,
                &mut Realm::new()?,
                source,
                Tier1Options::default(),
            )
        }),
        ("tier3", {
            let (programs, _) = tier3_regions(source)?;
            eval_tier3_programs_report(
                programs,
                &mut Realm::new()?,
                source,
                Tier1Options::default(),
            )
        }),
    ] {
        let outcome = run.outcome?;
        assert_eq!(outcome, expected, "{tier_name}");
        assert!(
            run.completed >= 1,
            "{tier_name} fallback return region did not complete natively: {:?}",
            run.regions
        );
        assert!(
            run.bailouts.iter().any(|b| matches!(
                b.reason,
                BailoutReason::AccessorProperty { ref key } if key == "length"
            )),
            "{tier_name} missing accessor bailout: {:?}",
            run.bailouts
        );
    }
    Ok(())
}

#[test]
fn array_and_arguments_own_int32_guards_match_tier0_on_holes_and_accessors() -> TestResult {
    let source = "
        function sumArray(arr) {
            return arr.length + arr[0] + arr[1];
        }
        function sumArgs(a, b) {
            a = a + 5;
            return arguments.length + arguments[0] + arguments[1];
        }
        function sumStrictArgs(a, b) {
            'use strict';
            a = a + 5;
            return arguments.length + arguments[0] + arguments[1];
        }
        var dense = sumArray([10, 20, 30]);
        Array.prototype[1] = 77;
        var sparse = sumArray([10, , 30]);
        delete Array.prototype[1];
        var getterHits = 0;
        var withGetter = [10, 20];
        Object.defineProperty(withGetter, '1', {
            get: function() { getterHits += 1; return 99; }
        });
        var acc = sumArray(withGetter);
        [dense, sparse, acc, getterHits, sumArgs(1, 2), sumStrictArgs(1, 2)].join(',');
    ";
    let outcome = assert_all_tiers_match_tier0(source, 3, 3, 3)?;
    assert_eq!(outcome.value, "33,90,111,1,10,5");
    Ok(())
}

#[test]
fn inliner_handles_arguments_omitted_params_and_prototype_bounds() -> TestResult {
    let source = "
        function countArgs(a, b) {
            return arguments.length + (b === undefined ? 10 : 0);
        }
        function mappedRead(a, a) {
            a = 50;
            return arguments[0] + arguments[1];
        }
        function outOfBounds() {
            return arguments[0];
        }
        Object.prototype[0] = 'from-proto';
        var oob = outOfBounds();
        delete Object.prototype[0];
        [countArgs(7), mappedRead(3, 4), oob].join(':');
    ";
    let outcome = assert_all_tiers_match_tier0(source, 0, 2, 2)?;
    assert_eq!(outcome.value, "11:53:from-proto");
    Ok(())
}

#[test]
fn callback_exceptions_preserve_native_completions_and_exact_side_effects() -> TestResult {
    for directive in ["", "'use strict';"] {
        let source = format!(
            "{directive}
            var log = [];
            function callbackfn(val, idx) {{
                log.push(idx);
                if (idx === 2) throw new RangeError('boom:' + log.join('-'));
                return val + 1;
            }}
            [10, 20, 30, 40].map(callbackfn);
            "
        );
        let tier0_err = Realm::new()?
            .eval(&source)
            .err()
            .ok_or("Tier 0 must propagate callback RangeError")?;

        let (t1_programs, _) = tier1_returns(&source)?;
        let t1 = eval_tier1_programs_report(
            t1_programs,
            &mut Realm::new()?,
            &source,
            Tier1Options::default(),
        );
        assert_eq!(t1.completed, 2);
        assert_eq!(
            t1.outcome.err().ok_or("Tier 1 must propagate RangeError")?,
            tier0_err
        );

        let (t2_programs, _) = tier2_regions(&source)?;
        let t2 = eval_tier1_programs_report(
            t2_programs,
            &mut Realm::new()?,
            &source,
            Tier1Options::default(),
        );
        // One more native completion than Tier 1/3: Tier 2 also publishes the
        // main-script `[...].map` property read as a guarded-value region, and
        // it completes once before the callback throws. The callback's own
        // return region still completes exactly twice (idx 0 and 1).
        assert_eq!(t2.completed, 3);
        assert_eq!(
            t2.outcome.err().ok_or("Tier 2 must propagate RangeError")?,
            tier0_err
        );

        let (t3_programs, _) = tier3_regions(&source)?;
        let t3 = eval_tier3_programs_report(
            t3_programs,
            &mut Realm::new()?,
            &source,
            Tier1Options::default(),
        );
        assert_eq!(t3.completed, 2);
        assert_eq!(
            t3.outcome.err().ok_or("Tier 3 must propagate RangeError")?,
            tier0_err
        );
        assert!(
            tier0_err.to_string().contains("boom:0-1-2"),
            "unexpected error: {tier0_err}"
        );
    }
    Ok(())
}

#[test]
fn moving_gc_pressure_and_mid_stream_bailout_never_repeat_side_effects() -> TestResult {
    let source = "
        var sideEffects = 0;
        var expected = 'target-' + 'value';
        function step(item, idx, arr) {
            sideEffects += 1;
            var scratch = { idx: idx, tag: 'alloc-' + idx, nested: [idx, idx + 1] };
            if (scratch.idx < 0) return false;
            return item.v + arr.length === 104;
        }
        var items = [];
        for (var i = 0; i < 96; i++) {
            items.push({ v: i });
        }
        var getterCalls = 0;
        Object.defineProperty(items, '60', {
            get: function() {
                getterCalls += 1;
                return {
                    get v() {
                        getterCalls += 10;
                        return 8;
                    }
                };
            }
        });
        var matched = items.filter(step);
        [matched.length, sideEffects, getterCalls, expected].join(':');
    ";
    let outcome = assert_all_tiers_match_tier0(source, 90, 90, 90)?;
    assert_eq!(outcome.value, "2:96:11:target-value");
    Ok(())
}

#[test]
fn ordinary_has_instance_and_to_boolean_guards_execute_across_all_tiers() -> TestResult {
    let source = "
        function Base() {}
        function Sub() {}
        Sub.prototype = Object.create(Base.prototype);
        function isBase(v) { return v instanceof Base; }
        function notBase(v) { return !(v instanceof Base); }
        function invert(v) { return !v; }

        var samples = [
            new Sub(),
            new Base(),
            {},
            null,
            undefined,
            0,
            -0,
            NaN,
            '',
            'ok',
            0n,
            3n,
            false,
            true
        ];
        var a = samples.map(isBase).join(',');
        var b = samples.map(notBase).join(',');
        var c = samples.map(invert).join(',');

        var customCalls = 0;
        function Custom() {}
        Object.defineProperty(Custom, Symbol.hasInstance, {
            value: function(v) { customCalls += 1; return v === 42; }
        });
        function isCustom(v) { return v instanceof Custom; }
        var bound = Base.bind(null);
        function isBound(v) { return v instanceof bound; }
        var d = [42, 7].map(isCustom).join(',') + ':' + customCalls;
        var e = [new Sub(), {}].map(isBound).join(',');
        [a, b, c, d, e].join('|');
    ";
    let outcome = assert_all_tiers_match_tier0(source, 36, 36, 36)?;
    assert!(
        outcome.value.starts_with("true,true,false,false,false,false,false,false,false,false,false,false,false,false|false,false,true"),
        "unexpected instanceof/not summary: {}",
        outcome.value
    );
    assert!(outcome.value.ends_with("|true,false:2|true,false"));
    Ok(())
}

#[test]
fn try_blocks_and_multi_region_void_scripts_execute_without_callee_getprop_bailouts() -> TestResult
{
    let source = "
        var assert = {
            sameValue: function(a, b) {
                if (a !== b) throw new Error('mismatch ' + a + ' vs ' + b);
            }
        };
        function testcase() {
            var caught = null;
            try {
                throw new TypeError('expected');
            } catch (e) {
                caught = e;
            }
            if ((caught instanceof TypeError) !== true) {
                throw new Error('wrong error');
            }
            assert.sameValue(10 % 3, 1);
            assert.sameValue(40 + 2, 42);
        }
        testcase();
        'ok';
    ";
    let expected = Realm::new()?.eval(source)?;
    assert_eq!(expected.value, "ok");

    let (t2_programs, _) = tier2_regions(source)?;
    let t2 = eval_tier1_programs_report(
        t2_programs,
        &mut Realm::new()?,
        source,
        Tier1Options::default(),
    );
    assert_eq!(t2.outcome?, expected);
    assert!(
        t2.completed >= 3,
        "expected multi-region execution inside try/catch testcase, got {:?}",
        t2.regions
    );
    assert!(
        !t2.bailouts.iter().any(|b| matches!(
            b.reason,
            BailoutReason::PropertyNotInt32 { ref key } if key == "sameValue"
        )),
        "false-positive callee GetProp bailout remained: {:?}",
        t2.bailouts
    );
    Ok(())
}
