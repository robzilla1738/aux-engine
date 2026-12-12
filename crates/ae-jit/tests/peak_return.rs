//! Peak candidates must compute a function return, even when an earlier
//! operation could have been published as an independent baseline region.

use ae_jit::tier3::{Tier3Program, tier3_function};
use ae_js_bytecode::Op;
use ae_js_vm::Realm;
use ae_js_vm::jit::{BailoutReason, Guard, Tier1Execution, Tier1Options};

type Error = Box<dyn std::error::Error>;

fn first_function(source: &str) -> Result<Tier3Program, Error> {
    let peak = tier3_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let plan = peak.plan();
    let script = ae_js_syntax::parse_script(source)?;
    let program = ae_js_bytecode::compile_script(&script)?;
    let resume = program.functions[1]
        .ops
        .get(usize::try_from(plan.return_pc)?);
    assert!(matches!(resume, Some(Op::Return { src }) if *src == plan.return_register));
    assert_ne!(peak.code().bytes(), []);
    Ok(peak)
}

fn evaluate(
    peak: Tier3Program,
    source: &str,
    options: Tier1Options,
) -> Result<Tier1Execution, Error> {
    let expected = Realm::new()?.eval(source)?;
    let run = peak.eval_in(&mut Realm::new()?, source, options)?;
    assert_eq!(run.outcome, expected);
    Ok(run)
}

#[test]
fn binding_write_does_not_hide_a_later_boolean_return() -> Result<(), Error> {
    for directive in ["", "'use strict';"] {
        let source = format!(
            "{directive}
            var visits = 0;
            function above(x) {{ visits += 1; return x > 10; }}
            var flags = [8, , 11, 15].map(above);
            visits + ':' + flags.join(',');
        "
        );
        let baseline = ae_jit::tier1_function(&source, 1)?.map_err(|reason| reason.to_string())?;
        let peak = first_function(&source)?;
        assert!(baseline.plan().return_pc < peak.plan().start_pc);
        let run = evaluate(peak, &source, Tier1Options::default())?;
        assert_eq!(run.outcome.value, "3:false,,true,true");
        assert_eq!(run.completed, 3);
        assert_eq!(run.bailouts, []);
    }
    Ok(())
}

#[test]
fn failed_return_guard_does_not_repeat_a_prefix_write() -> Result<(), Error> {
    let source = "
        var visits = 0;
        function above(x) { visits += 1; return x > 10; }
        var flags = [8, 10.5, 15].map(above);
        visits + ':' + flags.join(',');
    ";
    let peak = first_function(source)?;
    let site = peak
        .plan()
        .guards
        .first()
        .ok_or("missing operand guard")?
        .pc;
    let run = evaluate(peak, source, Tier1Options::default())?;
    assert_eq!(run.outcome.value, "3:false,true,true");
    assert_eq!(run.completed, 1);
    assert_eq!(run.bailouts.len(), 1);
    assert_eq!(run.bailouts[0].pc, site);
    assert!(matches!(
        run.bailouts[0].reason,
        BailoutReason::RegisterNotInt32 { .. }
    ));
    Ok(())
}

#[test]
fn skips_an_earlier_inline_site_and_forwards_the_returned_call() -> Result<(), Error> {
    let source = "
        var visits = 0;
        function wrapper(x) { inc(0); visits += 1; return inc(x); }
        function inc(x) { return x + 1; }
        wrapper(41) + ':' + visits;
    ";
    let baseline = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let peak = first_function(source)?;
    let site = peak.plan().start_pc;
    assert!(baseline.plan().return_pc < site);
    assert!(matches!(
        peak.plan().guards[0].guard,
        Guard::Function { .. }
    ));
    let run = evaluate(peak.clone(), source, Tier1Options::default())?;
    assert_eq!(run.outcome.value, "42:1");
    assert_eq!(run.completed, 1);
    assert_eq!(run.bailouts, []);

    let forced = Tier1Options {
        attempts: 1,
        force_deopt_at: Some(site),
    };
    let replay = evaluate(peak, source, forced)?;
    assert_eq!(replay.completed, 0);
    assert_eq!(replay.bailouts.len(), 1);
    assert_eq!(replay.bailouts[0].pc, site);
    assert_eq!(replay.bailouts[0].reason, BailoutReason::Forced);
    Ok(())
}

#[test]
fn forwarded_call_rechecks_the_live_callee() -> Result<(), Error> {
    let source = "
        var changed = 0;
        function wrapper(x) { return inc(x); }
        function inc(x) { return x + 1; }
        var first = wrapper(6);
        globalThis.inc = function(x) { changed++; return x - 1; };
        first + ':' + wrapper(6) + ':' + changed;
    ";
    let peak = first_function(source)?;
    let site = peak.plan().start_pc;
    let run = evaluate(peak, source, Tier1Options::default())?;
    assert_eq!(run.outcome.value, "7:5:1");
    assert_eq!(run.completed, 1);
    assert_eq!(run.bailouts.len(), 1);
    assert_eq!(run.bailouts[0].pc, site);
    assert!(matches!(
        run.bailouts[0].reason,
        BailoutReason::CalleeMismatch { .. }
    ));
    Ok(())
}

#[test]
fn discarded_results_and_intervening_effects_cannot_count_as_returns() -> Result<(), Error> {
    for body in [
        "inc(x); return x;",
        "var v = inc(x); visits++; return v;",
        "visits += 1; return x;",
        "check(x + 1); return x;",
        "x + 1; return x;",
        "x + 1; return 7;",
        "x.a; return 7;",
        "x + 1; return visits;",
    ] {
        let source = format!("function wrapper(x) {{ {body} }} function inc(x) {{ return x+1; }}");
        assert!(tier3_function(&source, 1)?.is_err(), "{body}");
    }
    Ok(())
}

fn comparison_plan(source: &str, negated: bool) -> Result<Tier3Program, Error> {
    let peak = first_function(source)?;
    let plan = peak.plan();
    assert_eq!(plan.result, ae_js_vm::jit::LeafResult::Boolean);
    let site = plan
        .guards
        .iter()
        .find(
            |site| matches!(site.guard, Guard::StrictEquality { negated: op, .. } if op == negated),
        )
        .ok_or("missing strict comparison guard")?;
    assert_eq!(site.pc, plan.start_pc);
    assert_eq!(site.slots, []);
    Ok(peak)
}

#[test]
fn strict_comparisons_stream_exact_utf16_and_recheck_names() -> Result<(), Error> {
    for (operator, negated) in [("===", false), ("!==", true)] {
        let source = format!(
            r"
            var key;
            function same(value, idx) {{
                if (idx === 5) return value {operator} key;
                return false;
            }}
            var pairs = [
                ['', ''], ['', '\0'], ['ab', 'ab\0'], ['abc', 'abcd'],
                ['a\0b', 'a\0c'], ['\ud800', '\ud801'], ['\ud800', '\ufffd'],
                ['abc\ud800a', 'abc\ud800a'], ['ab😀z', 'ab😀z'], ['ab😀z', 'ab😁z'],
                ['prefix-mid-tail', 'prefix-xxx-tail'], ['prefix-mid-tail', 'prefix-mid-taiL'],
                ['012345'.repeat(200), '012'.concat('345').repeat(200)],
                ['012345'.repeat(200), '012345'.repeat(200) + '\0'],
                [2.25, 2.25], [NaN, NaN], [Infinity, Infinity], [-Infinity, ''],
                ['7', 7], [0, ''], [-0, 0], [-2147483648, -2147483648], [-1, 2147483647]
            ];
            var ok = true;
            for (var i = 0; i < pairs.length; ++i) {{
                key = pairs[i][1];
                var value = pairs[i][0];
                ok = ok && same(value, 5) === (value {operator} key);
            }}
            ok && same('prefix-mid-tail', 0) === false;
        "
        );
        let peak = comparison_plan(&source, negated)?;
        let run = evaluate(peak, &source, Tier1Options::default())?;
        assert_eq!(run.outcome.value, "true");
        assert_eq!(run.completed, 24);
        assert_eq!(run.bailouts, []);
    }
    Ok(())
}

#[test]
fn sparse_array_callbacks_count_actual_returns_in_both_modes() -> Result<(), Error> {
    for directive in ["", "'use strict';"] {
        for (method, body, expected) in [
            (
                "map",
                "if (idx === 5) return val === key; return false;",
                "false,,,,,true",
            ),
            (
                "some",
                "if (idx === 5) return key === val; return false;",
                "true",
            ),
            ("filter", "return idx === 5 && val === key;", "abcdefg"),
            (
                "every",
                "if (idx === 5) return val !== key; else return true;",
                "false",
            ),
        ] {
            let source = format!(
                "
                {directive}
                var key = 'abcdefg';
                function compare(val, idx, obj) {{ {body} }}
                [].{method}(compare);
                String(['abcdefg',,,,,key].{method}(compare));
            "
            );
            let peak = comparison_plan(&source, method == "every")?;
            let run = evaluate(peak, &source, Tier1Options::default())?;
            assert_eq!(run.outcome.value, expected, "{method}");
            assert_eq!(run.completed, 2, "{method}");
            assert_eq!(run.bailouts, []);
        }
    }
    Ok(())
}

#[test]
fn comparison_guard_misses_replay_only_the_selected_path() -> Result<(), Error> {
    for (setup, call, expected) in [
        ("var key = {};", "compare(key, 5)", "true:0:1"),
        (
            "var key = new String('abc');",
            "compare('abc', 5)",
            "false:0:1",
        ),
        ("var key = 2n;", "compare(2n, 5)", "true:0:1"),
        ("var key = Symbol();", "compare(key, 5)", "true:0:1"),
        ("var key = 'abc';", "compare(true, 5)", "false:0:1"),
        (
            "Object.defineProperty(globalThis, 'key', {get(){reads++;return 'abc'}});",
            "compare('abc', 5)",
            "true:1:1",
        ),
        (
            "Object.defineProperty(globalThis, 'key', {get(){throw 'unexpected'}});",
            "compare('abc', 0)",
            "false:0:1",
        ),
    ] {
        let source = format!(
            "
            var reads = 0, visits = 0;
            function compare(val, idx) {{
                ++visits;
                if (idx === 5) return val === key;
                return false;
            }}
            {setup}
            {call} + ':' + reads + ':' + visits;
        "
        );
        let peak = comparison_plan(&source, false)?;
        let start = peak.plan().start_pc;
        let run = evaluate(peak, &source, Tier1Options::default())?;
        assert_eq!(run.outcome.value, expected);
        assert_eq!(run.completed, 0);
        assert_eq!(run.bailouts.len(), 1);
        assert_eq!(run.bailouts[0].pc, start);
        if setup.starts_with("var") {
            assert!(matches!(
                run.bailouts[0].reason,
                BailoutReason::UnsupportedEqualityOperand { .. }
            ));
        }
    }
    Ok(())
}

#[test]
fn strict_equality_does_not_probe_dynamic_scope_or_tdz() -> Result<(), Error> {
    for (call, expected) in [
        ("compare('abc', 0); let key = 'abc';", "false"),
        (
            "try { compare('abc', 5); } catch (e) { e.name; } let key = 'abc';",
            "ReferenceError",
        ),
    ] {
        let source = format!(
            "
            function compare(val, idx) {{
                if (idx === 5) return val === key;
                return false;
            }}
            {call}
        "
        );
        let peak = comparison_plan(&source, false)?;
        let run = evaluate(peak, &source, Tier1Options::default())?;
        assert_eq!(run.outcome.value, expected);
        assert_eq!(run.completed, 0);
        assert!(matches!(
            run.bailouts[0].reason,
            BailoutReason::BindingUnavailable { .. }
        ));
    }
    let source = "
        var checks = 0, compare;
        with (new Proxy({key:'abc'}, {get(t,k) { if(k==='key') checks++; return t[k]; }})) {
            compare = function(val, idx) { if (idx === 5) return val === key; return false; };
        }
        compare('abc', 5) + ':' + checks;
    ";
    let peak = tier3_function(source, 2)?.map_err(|reason| reason.to_string())?;
    let run = evaluate(peak, source, Tier1Options::default())?;
    assert_eq!(run.outcome.value, "true:1");
    assert_eq!(run.completed, 0);
    assert!(matches!(
        run.bailouts[0].reason,
        BailoutReason::ObjectEnvironment { .. }
    ));
    Ok(())
}

#[test]
fn forced_comparison_reentry_keeps_the_prefix_and_live_index() -> Result<(), Error> {
    let source = "
        var visits = 0, key = 'abcdefg';
        function compare(val, idx) {
            ++visits;
            if (idx === 5) return val === key;
            return false;
        }
        compare('abcdefg', 5) + ':' + visits;
    ";
    let peak = comparison_plan(source, false)?;
    let site = peak.plan().start_pc;
    let run = evaluate(
        peak,
        source,
        Tier1Options {
            attempts: 1,
            force_deopt_at: Some(site),
        },
    )?;
    assert_eq!(run.outcome.value, "true:1");
    assert_eq!(run.completed, 0);
    assert_eq!(run.bailouts.len(), 1);
    assert_eq!(run.bailouts[0].pc, site);
    assert_eq!(run.bailouts[0].reason, BailoutReason::Forced);
    Ok(())
}

#[test]
fn direct_strict_returns_compare_full_binary64_in_both_tiers() -> Result<(), Error> {
    for (operator, negated) in [("===", false), ("!==", true)] {
        let source = format!(
            r"
            function compare(a, b) {{ return a {operator} b; }}
            var pairs = [
                [1, -1], [Infinity, -Infinity], [0, -0], [NaN, NaN], [NaN, 1],
                [Number.MIN_VALUE, 0], [Number.MAX_VALUE, Number.MAX_VALUE],
                [0.125, 0.125], [0.3, 0.1 + 0.2], ['0.3', 0.3],
                ['ab😀cd', 'ab😀cd'], ['ab😀cd', 'ab😁cd'], ['', -Infinity]
            ];
            var matches = true;
            for (var i = 0; i < pairs.length; ++i) {{
                var a = pairs[i][0], b = pairs[i][1];
                matches = matches && compare(a, b) === (a {operator} b);
            }}
            matches;
        "
        );
        let baseline = ae_jit::tier1_return(&source)?.ok_or("missing strict return template")?;
        let peak = comparison_plan(&source, negated)?;
        assert_eq!(baseline.plan(), peak.plan());
        let low = baseline.eval_in(&mut Realm::new()?, &source, Tier1Options::default())?;
        let high = evaluate(peak, &source, Tier1Options::default())?;
        assert_eq!(low.outcome, high.outcome);
        assert_eq!(low.outcome.value, "true");
        for run in [low, high] {
            assert_eq!(run.completed, 13);
            assert_eq!(run.bailouts, []);
        }
    }
    Ok(())
}

#[test]
fn strict_operand_bailout_resumes_after_the_getter() -> Result<(), Error> {
    let source = "
        var count = 0, token = {};
        function compare(obj) { return obj.item === token; }
        var same = compare({get item() { ++count; return token; }});
        same + ':' + count;
    ";
    let peak = comparison_plan(source, false)?;
    let site = peak.plan().start_pc;
    let low = ae_jit::tier1_return(source)?.ok_or("missing register guard")?;
    let run = low.eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
    let other = evaluate(peak, source, Tier1Options::default())?;
    assert_eq!(run.outcome, other.outcome);
    assert_eq!(run.outcome.value, "true:1");
    for result in [run, other] {
        assert_eq!(result.completed, 0);
        assert_eq!(result.bailouts.len(), 1);
        assert_eq!(result.bailouts[0].pc, site);
        assert!(matches!(
            result.bailouts[0].reason,
            BailoutReason::UnsupportedEqualityOperand { .. }
        ));
    }
    Ok(())
}
