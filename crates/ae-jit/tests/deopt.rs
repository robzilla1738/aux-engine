//! Forced and natural deopt of the Tier 1 guarded baseline.
//!
//! Every case asserts both the observable completion and the safepoint that
//! the bailout resumed at. The completion is compared with a fresh Tier 0
//! realm, so a resumed frame that lost a local or repeated a side effect fails
//! the test even when the arithmetic happens to look right.

use ae_jit::{Tier1Path, Tier1Run, UnsupportedReason, eval_tier1_programs_report, tier2_regions};
use ae_js_vm::jit::{
    Bailout, BailoutReason, Guard, OsrConfig, SnapshotSlot, SnapshotValue, Tier1Options,
    ValueSource,
};
use ae_js_vm::{EvalOutcome, Realm};

type Test = Result<(), Box<dyn std::error::Error>>;

fn tier0(source: &str) -> Result<EvalOutcome, Box<dyn std::error::Error>> {
    Ok(Realm::new()?.eval(source)?)
}

fn with(options: Tier1Options, source: &str) -> Result<Tier1Run, Box<dyn std::error::Error>> {
    Ok(ae_jit::run(source, options)?)
}

fn forced(pc: u32) -> Tier1Options {
    Tier1Options {
        attempts: 1,
        force_deopt_at: Some(pc),
    }
}

#[test]
fn entry_leaf_completes_and_matches_tier0() -> Test {
    let source = "20 + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
    assert_eq!(run.unsupported, None);
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "42");
    Ok(())
}

#[test]
fn guarded_integer_completes() -> Test {
    // `a` is a live-in register: the region starts at the trailing constant
    // load, and the guard proves the value is the integer the leaf ABI needs.
    let source = "var a = 20; a + 22";
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.start_pc, 6);
    assert_eq!(plan.return_pc, 10);
    assert_eq!(plan.args, 1);
    assert_eq!(plan.guards.len(), 1);
    assert_eq!(plan.guards[0].pc, 7);
    assert_eq!(
        plan.guards[0].slots,
        vec![SnapshotSlot {
            register: 3,
            value: SnapshotValue::Number(22.0),
        }]
    );
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn guarded_property_completes() -> Test {
    // The region reads `o.x` through an own-data-property guard: the object
    // stays in the interpreter frame, and the guard supplies the integer.
    let source = "var o = { x: 20 }; o.x + 22";
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.start_pc, 10);
    assert_eq!(plan.guards.len(), 1);
    assert_eq!(plan.guards[0].pc, 11);
    assert_eq!(
        plan.guards[0].slots,
        vec![SnapshotSlot {
            register: 6,
            value: SnapshotValue::String("x".to_owned()),
        }]
    );
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn guard_failure_resumes_mid_expression() -> Test {
    // The live-in is `a = 1.5`, not an integer. The region cannot run, so the
    // frame is rebuilt from the `pc 7` safepoint and Tier 0 evaluates `1.5+22`.
    let source = "var a = 1.5; a + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 7,
            reason: BailoutReason::RegisterNotInt32 { register: 2 },
        }]
    );
    assert_eq!(run.outcome.value, "23.5");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn property_guard_failure_resumes_at_the_read() -> Test {
    let source = "var o = { x: 1.5 }; o.x + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 11,
            reason: BailoutReason::PropertyNotInt32 {
                key: "x".to_owned(),
            },
        }]
    );
    assert_eq!(run.outcome.value, "23.5");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn deopt_after_a_side_effect_does_not_repeat_it() -> Test {
    // `hits = hits + 1` runs in Tier 0 before the region. The getter is an
    // accessor, so the guard bails without running it, and Tier 0 invokes the
    // getter exactly once after the resume. hits is 2 at the completion: the
    // prefix side effect is not repeated and the getter is not double-run.
    let source = "var hits = 0; hits = hits + 1; \
                  var o = { get x() { hits = hits + 1; return 20 + hits; } }; \
                  o.x + 22";
    let run = with(Tier1Options::default(), source)?;
    // The prefix `hits = hits + 1` compiles before the property region bails.
    assert_eq!(run.path, Tier1Path::Compiled);
    assert!(run.bailouts.is_empty(), "{run:?}");
    // hits == 2 after the getter: x == 22, completion 44. A repeated prefix
    // would read 45; a getter run twice would read 46.
    assert_eq!(run.outcome.value, "44");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn callee_region_completes() -> Test {
    // The region is a suffix of the callee's body, not of the script. The
    // driver enters it on the callee frame when `f` reaches the safepoint.
    let source = "function f(x) { return x + 1 } f(20)";
    let program = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.function, 1);
    assert_eq!(plan.start_pc, 8);
    assert_eq!(plan.return_pc, 10);
    assert_eq!(plan.args, 1);
    assert_eq!(plan.guards.len(), 1);
    assert_eq!(plan.guards[0].pc, 9);
    assert_eq!(
        plan.guards[0].guard,
        Guard::Int32 {
            source: ValueSource::Register(2),
            arg: 0,
        }
    );
    let run = ae_jit::run_function(source, 1, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
    assert_eq!(run.outcome.value, "21");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn callee_region_is_entered_on_every_call() -> Test {
    // A completed entry resets the attempt budget, so both calls run compiled.
    let source = "function f(x) { return x + 1 } f(20) + f(21)";
    let run = ae_jit::run_function(source, 1, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 2, "{run:?}");
    assert!(run.bailouts.is_empty(), "{:?}", run.bailouts);
    assert_eq!(run.outcome.value, "43");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn natural_deopt_on_a_callee_frame() -> Test {
    // `f(1.5)`: the live-in `x` is not an integer, so the callee's region
    // bails and Tier 0 finishes that frame with 2.5.
    let source = "function f(x) { return x + 1 } f(1.5)";
    let run = ae_jit::run_function(source, 1, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: 9,
            reason: BailoutReason::RegisterNotInt32 { register: 2 },
        }]
    );
    assert_eq!(run.outcome.value, "2.5");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn forced_deopt_at_entry_rebuilds_the_frame() -> Test {
    let source = "20 + 22";
    let run = with(forced(0), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 0,
            reason: BailoutReason::Forced,
        }]
    );
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn forced_mid_expression_deopt_restores_the_safepoint() -> Test {
    // Force the guard site itself. Tier 0 resumes at pc 7 with register 3
    // restored from the snapshot's `Number(22.0)` and register 2 still holding
    // the global read.
    let source = "var a = 20; a + 22";
    let run = with(forced(7), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 7,
            reason: BailoutReason::Forced,
        }]
    );
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn forced_property_deopt_restores_the_string_slot() -> Test {
    // The safepoint before the property guard carries `register 6 = "x"`. A
    // missing or wrong string slot makes Tier 0 read `o.undefined` and the
    // completion becomes NaN, so 42 is the evidence the slot was rebuilt.
    let source = "var o = { x: 20 }; o.x + 22";
    let run = with(forced(11), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(run.bailouts.len(), 1);
    assert_eq!(run.bailouts[0].pc, 11);
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn repeated_deopt_does_not_corrupt_the_frame() -> Test {
    // The callee is called three times and its guard fails every time. Each
    // call reconstructs the same safepoint from a fresh frame; the attempt
    // budget allows all three and the completion is exact.
    let source = "function g(x) { var o = { v: 1.5 }; return o.v + x; } \
                  g(1); g(2); g(3);";
    let run = ae_jit::run_function(
        source,
        1,
        Tier1Options {
            attempts: 3,
            force_deopt_at: None,
        },
    )?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(run.bailouts.len(), 3, "{run:?}");
    let first = run.bailouts.first().ok_or("missing bailout")?;
    assert_eq!(first.function, 1);
    for bailout in &run.bailouts {
        assert_eq!(bailout.pc, first.pc, "{run:?}");
        assert_eq!(bailout.reason, first.reason, "{run:?}");
    }
    assert_eq!(run.outcome.value, "4.5");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn deopt_loop_terminates() -> Test {
    // A guard that always fails is retried only up to `attempts`; after that
    // the site is disabled for the rest of the evaluation, so a loop calling
    // it cannot keep deopting (or keep rebuilding frames) forever.
    let source = "function g(x) { var o = { v: 1.5 }; return o.v + x; } \
                  var i = 0, s = 0; \
                  while (i < 8) { s = s + g(i); i = i + 1; } \
                  s";
    let run = ae_jit::run_function(
        source,
        1,
        Tier1Options {
            attempts: 2,
            force_deopt_at: None,
        },
    )?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.bailouts.len(), 2, "{run:?}");
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "40");
    Ok(())
}

#[test]
fn wide_live_ins_bail_out_to_tier0() -> Test {
    // 2147483648 is an exact integer but not an int32, so the type guard
    // fails and Tier 0 computes the wide result.
    let source = "var a = 2147483648; a + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 7,
            reason: BailoutReason::RegisterNotInt32 { register: 2 },
        }]
    );
    assert_eq!(run.outcome.value, "2147483670");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn int32_overflow_guards_keep_javascript_rounding() -> Test {
    // The product of two int32 values is exact in i64 and rounds to the same
    // double JavaScript produces. A chained product cannot be proven to fit
    // an i64, so the region either refuses it or guards the wide intermediate.
    let compiled = with(Tier1Options::default(), "var a = 2147483647; a * a")?;
    assert_eq!(compiled.path, Tier1Path::Compiled);
    assert_eq!(compiled.bailouts, Vec::new());
    assert_eq!(compiled.outcome, tier0("var a = 2147483647; a * a")?);

    // The intermediate product is wider than int32, so the outer multiply's
    // live-in guard refuses the region and Tier 0 finishes the chain.
    let chained = with(Tier1Options::default(), "var a = 2147483647; a * a * a")?;
    assert_eq!(chained.path, Tier1Path::Interpreted);
    assert_eq!(
        chained.bailouts,
        vec![Bailout {
            function: 0,
            pc: 9,
            reason: BailoutReason::RegisterNotInt32 { register: 4 },
        }]
    );
    assert_eq!(chained.outcome, tier0("var a = 2147483647; a * a * a")?);
    Ok(())
}

#[test]
fn runtime_shift_shapes_stay_in_tier0() -> Test {
    let source = "var a = 1; a << 40";
    let run = with(Tier1Options::default(), source)?;
    assert!(run.unsupported.is_some(), "{run:?}");
    assert_eq!(run.bailouts, Vec::new());
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "256");
    Ok(())
}

#[test]
fn guarded_region_deopt_coexists_with_loop_osr() -> Test {
    // The callee `g` has a guarded region whose property guard fails. The very
    // same evaluation then runs a loop in `h`, which the shared entry gate
    // hands to loop OSR. The region deopt must not disturb the OSR state.
    let source = "function g(x) { var o = { v: 1.5 }; return o.v + x; } \
                  function h(n) { var i = 0, s = 0; \
                                  while (i < n) { s = s + i; i = i + 1; } \
                                  return s; } \
                  g(1); h(12)";
    let expected = tier0(source)?;
    let mut realm = Realm::new()?;
    realm.set_osr_config(OsrConfig { loop_threshold: 1 });
    realm.set_loop_compiler(Box::new(ae_jit::NumericLoopCompiler));
    let program = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan().clone();
    let execution = realm.eval_tier1(source, &plan, Box::new(program), Tier1Options::default())?;
    assert_eq!(execution.outcome, expected);
    assert_eq!(execution.completed, 0);
    assert_eq!(execution.bailouts.len(), 1, "{execution:?}");
    assert_eq!(execution.bailouts[0].function, 1, "{execution:?}");
    let osr = realm.osr_report();
    assert_eq!(osr.loops.len(), 1, "{osr:?}");
    assert!(osr.entries >= 2, "{osr:?}");
    assert!(osr.deopts.is_empty(), "{osr:?}");
    assert_eq!(osr.exits, 1, "{osr:?}");
    assert_eq!(execution.outcome.value, "66");
    Ok(())
}

#[test]
fn loop_osr_deopt_does_not_block_the_guarded_region() -> Test {
    // The loop body in `f` deopts once (its `s` input is a string), resumes in
    // the interpreter, and the entry script's guarded tail still completes.
    let source = "function f(n) { var i = 0, s = 0; \
                                 while ((s = 'x', i < n)) { s = s + 0.5; i = i + 1; } \
                                 return i; } \
                  var i = f(5); var o = { v: 20 }; o.v + i";
    let expected = tier0(source)?;
    let mut realm = Realm::new()?;
    realm.set_osr_config(OsrConfig { loop_threshold: 1 });
    realm.set_loop_compiler(Box::new(ae_jit::NumericLoopCompiler));
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan().clone();
    let execution = realm.eval_tier1(source, &plan, Box::new(program), Tier1Options::default())?;
    assert_eq!(execution.outcome, expected);
    assert_eq!(execution.completed, 1, "{execution:?}");
    assert_eq!(execution.bailouts, Vec::new());
    let osr = realm.osr_report();
    assert_eq!(osr.loops.len(), 1, "{osr:?}");
    assert_eq!(osr.deopts.len(), 1, "{osr:?}");
    assert_eq!(execution.outcome.value, "25");
    Ok(())
}

#[test]
fn tier0_results_are_unchanged() -> Test {
    let sources = [
        "20 + 22",
        "var a = 20; a + 22",
        "var a = 1.5; a + 22",
        "var o = { x: 20 }; o.x + 22",
        "var o = { x: 1.5 }; o.x + 22",
        "var hits = 0; hits = hits + 1; \
         var o = { get x() { hits = hits + 1; return 20 + hits; } }; \
         o.x + 22",
        "1.5 + 1.25",
        "'a' + 'b'",
        "1.5 << 1",
        "9007199254740991 + 2",
    ];
    for source in sources {
        let tier0 = tier0(source)?;
        for options in [
            Tier1Options::default(),
            forced(0),
            forced(7),
            forced(11),
            Tier1Options {
                attempts: 2,
                force_deopt_at: None,
            },
        ] {
            let run = with(options, source)?;
            assert_eq!(run.outcome, tier0, "{source} {options:?}");
        }
    }
    Ok(())
}

#[test]
fn unsupported_shapes_return_a_typed_reason() -> Test {
    let Err(unsupported) = ae_jit::tier1("missing();")? else {
        return Err("a call must not be planned as a region".into());
    };
    assert!(
        matches!(unsupported, UnsupportedReason::CallNotInlined { .. }),
        "{unsupported:?}"
    );
    let text = unsupported.to_string();
    assert!(text.contains("pc"), "{text}");
    let run = ae_jit::run("missing();", Tier1Options::default());
    assert!(run.is_err(), "a throwing script is an interpreter error");
    Ok(())
}

#[test]
fn thrown_script_retains_completed_helpers_and_bailouts_in_both_tiers() -> Test {
    let source = "function read(o) { return o.x + 1 }
                  var o = {x: 41}, total = read(o);
                  o.x = 'a';
                  var replay = read(o);
                  throw new TypeError('after read')";
    let expected = Realm::new()?.eval(source);
    assert!(
        matches!(expected, Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "TypeError"),
        "{expected:?}"
    );
    let mut realm = Realm::new()?;
    let options = Tier1Options::default();
    let baseline = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let peak = ae_jit::tier3::tier3_function(source, 1)?.map_err(|reason| reason.to_string())?;
    for report in [
        baseline.eval_in_report(&mut realm, source, options),
        peak.eval_in_report(&mut realm, source, options),
    ] {
        assert_eq!(report.outcome, expected);
        assert_eq!(report.completed, 1, "{report:?}");
        assert_eq!(report.bailouts.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.bailouts[0].reason,
                BailoutReason::PropertyNotInt32 { .. }
            ),
            "{report:?}"
        );
        assert_eq!(report.property_caches.len(), 1, "{report:?}");
        assert_eq!(report.property_caches[0].hits, 1, "{report:?}");
        assert_eq!(report.max_frames, 2, "{report:?}");
    }
    assert_eq!(realm.eval("total + ':' + replay")?.value, "42:a1");
    Ok(())
}

#[test]
fn exception_evidence_is_scoped_to_one_evaluation() -> Test {
    let source = "function plus(n) { return n + 1 } if (enabled) plus(41); throw new Error('end')";
    let mut realm = Realm::new()?;
    let options = Tier1Options::default();
    let program = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    realm.eval("var enabled = true;")?;
    let first = program.clone().eval_in_report(&mut realm, source, options);
    assert_eq!(first.completed, 1, "{first:?}");
    let Err(error @ ae_js_vm::VmError::Exception { .. }) = first.outcome else {
        return Err("script should have thrown after the compiled helper".into());
    };
    realm.eval("enabled = false")?;
    let skipped = program.clone().eval_in_report(&mut realm, source, options);
    assert_eq!(skipped.completed, 0, "{skipped:?}");
    assert_eq!(skipped.outcome, Err(error.clone()));
    assert_eq!(
        program.eval_in(&mut realm, source, options),
        Err(ae_jit::BaselineError::Interpreter(error))
    );
    Ok(())
}

#[test]
fn numeric_return_template_executes_only_at_the_operator() -> Test {
    let source = "
        var visits = 0;
        function greater(value) { ++visits; return value > 10; }
        var flags = [11,,8,10.5].map(greater);
        visits + ':' + flags.join(',');
    ";
    let program = ae_jit::tier1_return(source)?.ok_or("missing baseline return")?;
    let plan = program.plan();
    let site = plan.start_pc;
    assert_eq!(plan.function, 1);
    assert_eq!(plan.return_pc, site + 1);
    assert_eq!(plan.result, ae_js_vm::jit::LeafResult::Boolean);
    assert_eq!(plan.guards.len(), 2);
    for guard in &plan.guards {
        assert_eq!(guard.pc, site);
        assert_eq!(guard.slots, []);
        assert!(matches!(
            guard.guard,
            Guard::Int32 {
                source: ValueSource::Register(_),
                ..
            }
        ));
    }
    let run = program
        .clone()
        .eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "3:true,,false,true");
    assert_eq!(run.completed, 2);
    assert_eq!(run.bailouts.len(), 1);
    assert_eq!(run.bailouts[0].pc, site);
    let replay = program.eval_in(&mut Realm::new()?, source, forced(site))?;
    assert_eq!(replay.outcome, run.outcome);
    assert_eq!(replay.completed, 0);
    assert_eq!(replay.bailouts[0].reason, BailoutReason::Forced);
    Ok(())
}

#[test]
fn baseline_templates_leave_effectful_reads_and_coercion_in_the_vm() -> Test {
    let source = "
        var reads = 0, conversions = 0;
        function add(obj) { return obj.x + 1; }
        var first = add({get x(){ reads++; return 20; }});
        var second = add({get x(){ reads++; return {valueOf(){ conversions++; return 'x'; }}; }});
        [first, second, reads, conversions].join();
    ";
    let program = ae_jit::tier1_return(source)?.ok_or("missing baseline return")?;
    let run = program.eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "21,x1,2,1");
    assert_eq!(run.completed, 1);
    assert_eq!(run.bailouts.len(), 1);
    assert!(matches!(
        run.bailouts[0].reason,
        BailoutReason::RegisterNotInt32 { .. }
    ));
    for source in [
        "1 + 2;",
        "function identity(x){ return x; }",
        "function pass(x){ assert(x+1); return x; }",
    ] {
        assert!(ae_jit::tier1_return(source)?.is_none());
    }
    Ok(())
}

fn tier2_run(
    source: &str,
    options: Tier1Options,
) -> Result<
    ae_js_vm::jit::Tier1Execution<Result<EvalOutcome, ae_js_vm::VmError>>,
    Box<dyn std::error::Error>,
> {
    let (programs, _) = tier2_regions(source)?;
    Ok(eval_tier1_programs_report(
        programs,
        &mut Realm::new()?,
        source,
        options,
    ))
}

#[test]
fn tier2_load_undef_strict_equality_matches_tier0() -> Test {
    // Spec: ECMA-262 §7.2.15. Comparing a guarded int32 against `undefined`
    // folds to `false` in the leaf; `undefined === undefined` folds to
    // `true`. Both completions must equal Tier 0 with native completions.
    for (source, expected) in [
        ("function f(x) { return x === undefined; } f(41)", "false"),
        ("function f(x) { return x !== undefined; } f(41)", "true"),
        (
            "function f(x) { var u = undefined; return u === undefined; } f(41)",
            "true",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        assert!(run.bailouts.is_empty(), "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    // Loose equality is folded by the linear planner (covered at the
    // bytecode level in region::tests); at the JS level the return
    // template may instead guard the operand and bail out -- either way
    // Tier 0 parity holds.
    for source in [
        "function f(x) { return x == undefined; } f(41)",
        "function f(x) { return (x === undefined) + x; } f(41)",
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert_eq!(run.outcome?, tier0(source)?, "{source}");
    }
    Ok(())
}

#[test]
fn tier2_empty_function_returns_undefined_natively() -> Test {
    // The empty-function body is `LoadUndef; Return`: Tier 2 publishes it
    // as a `LeafResult::Undefined` region, so even a filter/map callback
    // that discards every element completes natively.
    for (source, expected) in [
        ("function noop() {} String(noop())", "undefined"),
        ("function cb() {} [11].filter(cb).length", "0"),
        ("[11].filter(function() {}).length", "0"),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    Ok(())
}

#[test]
fn tier2_bailout_after_load_undef_rebuilds_the_register() -> Test {
    // `f(1.5)`: the int32 guard on `x` fails after `LoadUndef` wrote `u`.
    // The bailout safepoint carries `u` as `SnapshotValue::Undefined`, so
    // Tier 0 resumes with `u === undefined` still true and computes
    // `(false) + 1.5` exactly once.
    let source = "function f(x) { var u = undefined; return (x === u) + x; } f(1.5)";
    let run = tier2_run(source, Tier1Options::default())?;
    assert!(
        run.bailouts
            .iter()
            .any(|b| b.function == 1 && matches!(b.reason, BailoutReason::RegisterNotInt32 { .. })),
        "{run:?}"
    );
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "1.5");

    // Forced deopt at the `LoadArg` guard site takes the same safepoint:
    // the outcome is unchanged and no native completion is claimed.
    let (programs, _) = tier2_regions(source)?;
    let guard_pc = programs
        .iter()
        .find(|program| program.plan().function == 1)
        .and_then(|program| program.plan().guards.first())
        .map(|site| site.pc)
        .ok_or("missing Tier 2 guard for f")?;
    let forced_run = tier2_run(source, forced(guard_pc))?;
    assert!(
        forced_run
            .bailouts
            .iter()
            .any(|b| b.reason == BailoutReason::Forced && b.pc == guard_pc),
        "{forced_run:?}"
    );
    assert_eq!(forced_run.outcome?, tier0(source)?);
    Ok(())
}
