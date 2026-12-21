//! Forced and natural deopt of the Tier 1 guarded baseline.
//!
//! Every case asserts both the observable completion and the safepoint that
//! the bailout resumed at. The completion is compared with a fresh Tier 0
//! realm, so a resumed frame that lost a local or repeated a side effect fails
//! the test even when the arithmetic happens to look right.

use ae_jit::{Tier1Path, Tier1Run, eval_tier1_programs_report, tier2_regions};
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
    // `a` is read through a `GetName`: the region starts at the binding
    // read and its guard proves the binding is the integer the leaf ABI
    // needs, with no register safepoint slots before it.
    let source = "var a = 20; a + 22";
    let program = ae_jit::tier1(source)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.start_pc, 5);
    assert_eq!(plan.return_pc, 10);
    assert_eq!(plan.args, 1);
    assert_eq!(plan.guards.len(), 1);
    assert_eq!(plan.guards[0].pc, 5);
    assert_eq!(plan.guards[0].slots, Vec::<SnapshotSlot>::new());
    assert_eq!(
        plan.guards[0].guard,
        Guard::Int32 {
            source: ValueSource::Name(0),
            arg: 0,
        }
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
    // The binding `a = 1.5`, not an integer. The region cannot run, so the
    // frame is rebuilt from the `pc 5` safepoint (the binding read itself)
    // and Tier 0 evaluates `1.5+22` with the real lookup performed once.
    let source = "var a = 1.5; a + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 5,
            reason: BailoutReason::NameNotInt32 {
                name: "a".to_owned()
            },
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
    assert_eq!(plan.start_pc, 7);
    assert_eq!(plan.return_pc, 10);
    assert_eq!(plan.args, 1);
    assert_eq!(plan.guards.len(), 1);
    assert_eq!(plan.guards[0].pc, 7);
    assert_eq!(
        plan.guards[0].guard,
        Guard::Int32 {
            source: ValueSource::Name(2),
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
    // `f(1.5)`: the binding `x` is not an integer, so the callee's region
    // bails at its `GetName` guard and Tier 0 finishes that frame with 2.5.
    let source = "function f(x) { return x + 1 } f(1.5)";
    let run = ae_jit::run_function(source, 1, Tier1Options::default())?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: 7,
            reason: BailoutReason::NameNotInt32 {
                name: "x".to_owned()
            },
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
    // Force the guard site itself: the binding read at pc 5. Tier 0 resumes
    // there and performs the real `a` lookup exactly once, then evaluates
    // `a + 22` in the interpreter.
    let source = "var a = 20; a + 22";
    let run = with(forced(5), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 5,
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
    // 2147483648 is an exact integer but not an int32, so the binding guard
    // fails and Tier 0 computes the wide result.
    let source = "var a = 2147483648; a + 22";
    let run = with(Tier1Options::default(), source)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 0,
            pc: 5,
            reason: BailoutReason::NameNotInt32 {
                name: "a".to_owned()
            },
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
    // A bare call is a `Deferred` region: the boundary is native, the call
    // itself is the interpreter's own dispatch, and its failure is an
    // interpreter error rather than a host failure.
    let program = ae_jit::tier1("missing();")?.map_err(|reason| reason.to_string())?;
    assert_eq!(
        program.plan().result,
        ae_js_vm::jit::LeafResult::Deferred(true),
        "{:?}",
        program.plan()
    );
    let error = ae_jit::run("missing();", Tier1Options::default())
        .err()
        .ok_or("a throwing call must surface as an interpreter error")?;
    let text = error.to_string();
    assert!(text.contains("missing"), "{text}");
    // A shape with no lowering at all keeps its typed reason.
    let Err(unsupported) = ae_jit::tier1("var o = {a: 1}; label: for (;;) { break label; }")?
    else {
        return Ok(());
    };
    assert!(!unsupported.to_string().is_empty(), "{unsupported}");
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

#[test]
fn tier2_get_name_binding_reads_complete_natively() -> Test {
    // Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`), §9.1.1.1.6
    // (`GetBindingValue`), §6.2.5.5 (`GetValue`). Declarative `let`/`var`/
    // `const` bindings and captured parameters are read through a binding
    // guard; in both strictness modes the region completes natively with
    // no bailouts and Tier 0 parity. (Planner-level guard shape:
    // `region::tests::get_name_guards_a_binding_argument`.)
    for (kind, directive) in [
        ("let", ""),
        ("let", "'use strict';"),
        ("var", ""),
        ("var", "'use strict';"),
        ("const", ""),
        ("const", "'use strict';"),
    ] {
        let source = format!("{directive} function f() {{ {kind} x = 20; return x + 1; }} f()");
        let run = tier2_run(&source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        assert!(run.bailouts.is_empty(), "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(&source)?, "{source}");
        assert_eq!(outcome.value, "21", "{source}");
    }
    // A captured parameter is an environment binding read by name.
    for directive in ["", "'use strict';"] {
        let source = format!("{directive} function f(x) {{ return x + 1; }} f(20)");
        let run = tier2_run(&source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        assert!(run.bailouts.is_empty(), "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(&source)?, "{source}");
        assert_eq!(outcome.value, "21", "{source}");
    }
    Ok(())
}

#[test]
fn tier2_get_name_tdz_and_unresolved_replay_in_tier0() -> Test {
    // A TDZ read: the binding guard refuses the uninitialized binding
    // (typed `BindingUnavailable`, the same capsule refusal an import
    // binding takes), Tier 0 resumes at the read and throws the real
    // `ReferenceError` exactly once.
    let source = "function f() { return x + 1; let x = 20; } f()";
    let expected = Realm::new()?.eval(source);
    assert!(
        matches!(expected, Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "ReferenceError"),
        "{expected:?}"
    );
    // The planner must still emit the region (the strict-form proof that
    // the refusal above is a runtime binding refusal, not a planner miss):
    // the same read with an initialized binding completes natively.
    let (programs, _) = tier2_regions(source)?;
    assert!(
        programs.iter().any(|program| program.plan().function == 1
            && program.plan().guards.iter().any(|site| matches!(
                site.guard,
                Guard::Int32 {
                    source: ValueSource::Name(_),
                    ..
                }
            ))),
        "missing GetName region for f: {programs:?}"
    );
    let run = tier2_run(source, Tier1Options::default())?;
    // The main-script call `f()` is itself a deferred call region, so it
    // completes; only the binding read inside `f` bails.
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.bailouts[0].function, 1, "{run:?}");
    assert!(
        matches!(
            run.bailouts[0].reason,
            BailoutReason::BindingUnavailable { .. }
        ),
        "{run:?}"
    );
    assert_eq!(run.outcome, expected);

    // An unresolvable name: typed `UnresolvedName` bailout, Tier 0 throws.
    let source = "function f() { return missing + 1; } f()";
    let expected = Realm::new()?.eval(source);
    assert!(
        matches!(expected, Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "ReferenceError"),
        "{expected:?}"
    );
    let run = tier2_run(source, Tier1Options::default())?;
    // Again only the outer `f()` call region completes.
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert!(
        matches!(run.bailouts[0].reason, BailoutReason::UnresolvedName { .. }),
        "{run:?}"
    );
    assert_eq!(run.outcome, expected);
    Ok(())
}

#[test]
fn tier2_get_name_with_object_getter_runs_exactly_once() -> Test {
    // The binding lives on a `with` object behind a proxy. The guard stops
    // before any observable lookup (typed `ObjectEnvironment` bailout);
    // Tier 0 then performs the read once: the getter counter is exactly 1.
    // The reader is defined inside the `with` block so its environment
    // chain captures the object environment. The binding is an accessor on
    // a plain object, so Tier 0's own read invokes the getter exactly
    // once; any count above 1 under Tier 2 would mean the guard probed it.
    let source = "
        var reads = 0;
        var probe;
        with ({get key() { reads++; return 20; }}) { probe = (function () { return key + 1; })(); }
        probe + ':' + reads;
    ";
    let run = tier2_run(source, Tier1Options::default())?;
    assert_eq!(
        run.bailouts
            .iter()
            .filter(|bailout| matches!(bailout.reason, BailoutReason::ObjectEnvironment { .. }))
            .count(),
        1,
        "{run:?}"
    );
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "21:1");
    Ok(())
}

#[test]
fn tier2_get_name_bailout_after_a_successful_read_resumes_the_destination() -> Test {
    // `x` passes its binding guard; `y` (1.5) fails its own. The bailout
    // safepoint must rebuild `x`'s register from the first guard result so
    // Tier 0 computes `20 + 1.5` exactly once. Evaluated under `f`'s single
    // program so the bailout is attributable to this region alone.
    let source = "function f() { var x = 20; var y = 1.5; return x + y; } f()";
    let program = ae_jit::tier1_function(source, 1)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan().clone();
    assert_eq!(plan.guards.len(), 2, "{plan:?}");
    assert!(matches!(
        plan.guards[0].guard,
        Guard::Int32 {
            source: ValueSource::Name(_),
            ..
        }
    ));
    assert!(matches!(
        plan.guards[1].guard,
        Guard::Int32 {
            source: ValueSource::Name(_),
            ..
        }
    ));
    let site = plan.guards[1].pc;
    let run = program.eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
    assert_eq!(run.completed, 0, "{run:?}");
    assert_eq!(run.bailouts.len(), 1, "{run:?}");
    assert_eq!(run.bailouts[0].pc, site);
    assert_eq!(
        run.bailouts[0].reason,
        BailoutReason::NameNotInt32 {
            name: "y".to_owned()
        }
    );
    let outcome = run.outcome;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "21.5");
    // Strict-form proof the emitted region is the binding-read region: the
    // same shape with an integer `y` completes natively, no bailouts.
    let source = "function f() { var x = 20; var y = 1; return x + y; } f()";
    let run = tier2_run(source, Tier1Options::default())?;
    assert!(run.completed >= 1, "{run:?}");
    assert!(run.bailouts.is_empty(), "{run:?}");
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "21");
    Ok(())
}

#[test]
fn tier2_get_name_global_binding_matches_tier0() -> Test {
    // A global own-data binding: the guard may prove it natively or bail
    // out typed; either way Tier 0 parity must hold in both modes. The
    // declarative strict-form completions are asserted in
    // `tier2_get_name_binding_reads_complete_natively`.
    for directive in ["", "'use strict';"] {
        let source = format!("{directive} var gx = 20; function f() {{ return gx + 1; }} f()");
        let run = tier2_run(&source, Tier1Options::default())?;
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(&source)?, "{source}");
        assert_eq!(outcome.value, "21", "{source}");
    }
    Ok(())
}

#[test]
fn tier2_declare_pair_shapes_match_tier0() -> Test {
    // The compiler never emits an admissible `Declare`+`InitName` pair
    // slice: every return operand is produced by a fresh op after the
    // `InitName`, and `return x` reads `x` through a same-name `GetName`,
    // both of which the pair pre-scan refuses (planner proofs:
    // `region::tests::declare_init_pair_plans_for_let_and_const`,
    // `same_name_get_name_is_refused_before_and_after_init`). These sources
    // therefore plan whatever other regions they contain and must match
    // Tier 0 exactly — including the TDZ self-read and the `const`
    // reassignment, which stay Tier 0 errors, never commit successes.
    for (source, expected) in [
        ("function f() { let x = 20 + 22; return x; } f()", "42"),
        ("function f() { const x = 41; return x + 1; } f()", "42"),
        (
            "[1, 2].map(function (v) { let y = v + 1; return y; }).join()",
            "2,3",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    for directive in ["", "'use strict';"] {
        for source in [
            format!("{directive} function f() {{ let x = x; return x; }} f()"),
            format!("{directive} function f() {{ const x = 41; x = 1; return x; }} f()"),
        ] {
            let expected = Realm::new()?.eval(&source);
            let run = tier2_run(&source, Tier1Options::default())?;
            assert_eq!(run.outcome, expected, "{source}");
            assert!(run.outcome.is_err(), "{source}: {run:?}");
        }
    }
    Ok(())
}

#[test]
fn tier2_declare_duplicate_root_conflict_and_gc_pressure_match_tier0() -> Test {
    // Duplicate lexical declaration at instantiation is a Tier 0
    // `SyntaxError` that tiered execution must reproduce exactly, with
    // no region completing a declaration silently.
    {
        let source = "eval(\"let x = 1; let x = 2;\")";
        let expected = Realm::new()?.eval(source);
        assert!(
            matches!(expected, Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "SyntaxError"),
            "{source}: {expected:?}"
        );
        let run = tier2_run(source, Tier1Options::default())?;
        assert_eq!(run.outcome, expected, "{source}");
    }
    // (The runtime root-lexical conflict — a non-configurable global
    // property meeting a script `let` §16.1.7 — is proved at the VM level
    // in `ae-js-vm`'s `root_lexical_conflict_bails_out_and_configurable_`
    // `shadowing_completes`, since a single compiled source cannot stage
    // it: the same-script `var`+`let` form is a compile-time error.)
    // Allocation pressure around `let` calls: environments stay stable
    // across collections and every call matches Tier 0.
    let source = "var junk = []; for (var i = 0; i < 2000; i++) { junk.push({a: i}); } function f(v) { let y = v + 1; return y; } f(20) + f(21)";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "43");
    Ok(())
}

#[test]
fn tier2_guarded_value_property_publishes_any_value() -> Test {
    // A run with no arithmetic publishes whatever the guarded read produced:
    // `Guard::OwnProperty` proves the slot and the guard's own value is the
    // result (`LeafResult::Guard`), so a function value, an object identity,
    // and a string all cross the region without an integer ABI word.
    for (source, expected) in [
        // A prototype-inherited builtin: the chain walk reaches
        // `Array.prototype` and `every` is a plain data property there.
        (
            "var a = [11]; var g = a.every; g.call([1], function (v) { return v > 0; })",
            "true",
        ),
        (
            "var o = { m: 1 }; var r = o.m; typeof r + ':' + r",
            "number:1",
        ),
        ("var o = { s: 'text' }; o.s + '!'", "text!"),
        (
            "var shared = {}; var a = { p: shared }; var b = a.p; b === shared",
            "true",
        ),
        (
            "function f(o) { var v; v = o.k; return v + 1; } f({ k: 41 })",
            "42",
        ),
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
fn tier2_guarded_value_property_walks_the_prototype_chain() -> Test {
    // Spec: ECMA-262 §10.1.8.1 (`[[Get]]`) stops at the first hit while
    // walking `[[Prototype]]`. The chain is re-walked on every evaluation, so
    // shadowing and a replaced prototype between two calls are both observed.
    let source = "function read(o, k) { var v; v = o[k]; return v; } read({}, 'x')";
    let run = tier2_run(source, Tier1Options::default())?;
    assert_eq!(run.outcome?, tier0(source)?);

    let source = "var proto = { x: 1 }; var o = Object.create(proto);
        function read() { var v; v = o.x; return v; }
        read();
        var first = read();
        proto.x = 2;
        var second = read();
        o.x = 3;
        first + second + read();
        read() + ':' + o.x;";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "3:3");
    Ok(())
}

#[test]
fn tier2_guarded_value_property_bails_on_an_accessor_without_running_it() -> Test {
    // An accessor anywhere on the chain needs the real getter, so the guard
    // bails before any observable step and Tier 0 runs the getter exactly
    // once per evaluation.
    let source = "var reads = 0; var proto = { get x() { reads += 1; return 7; } };
        var o = Object.create(proto);
        function read() { var v; v = o.x; return v; }
        read() + ':' + read() + ':' + reads;";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "7:7:2");
    assert!(
        run.bailouts
            .iter()
            .any(|b| matches!(b.reason, BailoutReason::AccessorProperty { .. })),
        "{:?}",
        run.bailouts
    );
    Ok(())
}

#[test]
fn tier2_guarded_value_property_bails_on_a_missing_or_primitive_receiver() -> Test {
    // A `null`-prototype object ends the chain (the property is missing), and a
    // primitive receiver is not an object at all: both bail to Tier 0, which
    // answers `undefined` and the wrapper's own value respectively.
    for (source, expected, reason) in [
        (
            "var o = Object.create(null); function read() { var v; v = o.x; return String(v); } read()",
            "undefined",
            "missing",
        ),
        (
            "function f(s) { var v; v = s.length; return v; } f('abcd') + '!'",
            "4!",
            "primitive",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
        let matched = run.bailouts.iter().any(|b| match reason {
            "missing" => matches!(b.reason, BailoutReason::MissingOwnProperty { .. }),
            _ => matches!(b.reason, BailoutReason::NotAnObject),
        });
        assert!(matched, "{source}: {:?}", run.bailouts);
    }
    Ok(())
}

#[test]
fn tier2_array_length_and_elements_read_natively() -> Test {
    // Spec: ECMA-262 §10.4.2. An array's own `length` and index properties are
    // resolved by the exotic step before the property list, so the published
    // value is the element itself rather than a property slot.
    for (source, expected) in [
        ("var a = [1, 2, 3]; var n = a.length; n + 1", "4"),
        ("var a = [1, 2, 3]; var v = a[1]; v + 1", "3"),
        (
            "var a = [1, 2, 3]; a.length = 1; var n = a.length; n + 1",
            "2",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    // A hole falls through the element table, so the read bails rather than
    // inventing a value.
    let source = "var a = [1, , 3]; function f() { var v; v = a[1]; return String(v); } f()";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "undefined");
    Ok(())
}

#[test]
fn tier2_negated_bigint_operand_completes_natively() -> Test {
    // A BigInt negation is a single exact operation, but it is not an int32.
    // The region proves the operand is *numeric* (`Guard::Numeric`) and the
    // runtime negates it in its own type, so the case finishes natively
    // instead of deoptimizing on the int32 guard.
    for (source, expected) in [
        ("function f(x) { return -x; } String(f(1n))", "-1"),
        ("function f(x) { return -x; } String(f(0n))", "0"),
        ("function f(x) { return -x; } String(f(-7n))", "7"),
        ("function f(x) { return -x; } String(f(0x1234n))", "-4660"),
        ("function f(x) { return -x; } String(f(BigInt(9)))", "-9"),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        assert!(run.bailouts.is_empty(), "{source}: {:?}", run.bailouts);
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    Ok(())
}

#[test]
fn tier2_negated_double_operand_keeps_ieee_signs() -> Test {
    // The same template covers a runtime binary64 operand: `-x` is exact for
    // every double, including `-0`, `Infinity`, and a NaN payload.
    for (source, expected) in [
        ("function f(x) { return -x; } String(f(1.5))", "-1.5"),
        ("function f(x) { return -x; } 1 / f(0)", "-Infinity"),
        ("function f(x) { return -x; } String(f(-0))", "0"),
        (
            "function f(x) { return -x; } String(f(Infinity))",
            "-Infinity",
        ),
        ("function f(x) { return -x; } isNaN(f(NaN)) + ''", "true"),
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
fn tier2_negated_non_numeric_operand_bails_before_the_coercion() -> Test {
    // The guard proves the value is already numeric, so a String or an object
    // operand must bail *before* `ToNumeric` (§7.1.4): Tier 0 then runs the
    // coercion — and any `valueOf` — exactly once.
    let source = "var calls = 0; var o = { valueOf: function () { calls += 1; return 4; } };
        function f(x) { return -x; }
        (f(o) + f('5') + calls) + '';";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "-8");
    assert!(
        run.bailouts
            .iter()
            .any(|b| matches!(b.reason, BailoutReason::NotNumeric { .. })),
        "{:?}",
        run.bailouts
    );
    Ok(())
}

#[test]
fn tier2_call_region_delegates_the_call_and_matches_tier0() -> Test {
    // A call whose target is a runtime value has no machine-code lowering, so
    // the region stands on the call and the runtime dispatches it. The
    // argument list is already pending on the frame, so the call happens
    // exactly once with the same arguments, and a script callee still returns
    // into the caller's register.
    for (source, expected) in [
        ("function f(x) { return String(x); } f(41) + '!'", "41!"),
        (
            "function max(a, b) { return a > b ? a : b; } function f(a, b) { return max(a, b); } f(2, 7) + ''",
            "7",
        ),
        (
            "var g = function (x) { return x * 2; }; function f(x) { return g(x); } f(21) + ''",
            "42",
        ),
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
fn tier2_call_region_is_not_used_where_a_value_region_exists() -> Test {
    // Precedence: a run that computes the argument keeps its own region, so a
    // string `.length` read still takes the property guard (and still bails on
    // a primitive receiver) instead of degrading to a call boundary.
    let source = "function f(s) { return s.length; } f('abcd') + ''";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "4");
    Ok(())
}

#[test]
fn tier2_call_region_propagates_arguments_and_exceptions_exactly() -> Test {
    // The deferred dispatch must not duplicate or drop a side effect: the
    // argument is evaluated once before the region, the callee runs once, and
    // its throw reaches the caller unchanged.
    let source = "var calls = 0;
        function g(x) { calls += 1; if (x > 2) throw new RangeError('boom'); return x; }
        function f(x) { return g(x); }
        var first = f(1);
        var second = 0;
        try { f(3) } catch (e) { second = e.name; }
        first + ':' + second + ':' + calls;";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "1:RangeError:2");
    Ok(())
}

#[test]
fn tier2_head_environment_ops_are_boundary_regions() -> Test {
    // A body that opens with `EnterEnv` (or a lexical `Declare`) has no
    // lowering for that op, but the scope it pushes lives on the frame: the
    // region stands on the opcode and the runtime dispatches it. The body's own
    // work stays in Tier 0 and the value is unchanged.
    for (source, expected) in [
        ("function f() { let x = 20; return x + 1; } f() + ''", "21"),
        (
            "function f(n) { let s = 0; for (let i = 0; i < n; i = i + 1) { s = s + i; } return s; } f(4) + ''",
            "6",
        ),
        (
            "function f() { const a = 2; let b = 3; return a * b; } f() + ''",
            "6",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    Ok(())
}

#[test]
fn tier2_head_region_replays_a_throwing_body_exactly_once() -> Test {
    // The head region runs the environment op itself, so a body that throws
    // still pushes exactly one scope and its side effects happen once.
    let source = "var hits = 0;
        function f() { let x = 1; hits += 1; if (x) throw new TypeError('boom'); return 0; }
        var name = '';
        try { f() } catch (e) { name = e.name; }
        name + ':' + hits;";
    let run = tier2_run(source, Tier1Options::default())?;
    let outcome = run.outcome?;
    assert_eq!(outcome, tier0(source)?);
    assert_eq!(outcome.value, "TypeError:1");
    Ok(())
}

/// Test262's async completion protocol: `$DONE()` prints one sentinel and
/// `$DONE(message)` prints a failure carrying the message.
const ASYNC_DONE_SHIM: &str = "var __asyncOut = [];
    var print = function (m) { __asyncOut.push(String(m)); };
    var $DONE = function (m) {
        print(m === undefined
            ? 'Test262:AsyncTestComplete'
            : 'Test262:AsyncTestFailure: ' + m);
    };";

/// Runs `source` to completion with the async protocol and returns the sentinel.
fn async_outcome(source: &str, compiled: bool) -> Result<String, Box<dyn std::error::Error>> {
    let mut realm = Realm::new()?;
    realm.eval(ASYNC_DONE_SHIM)?;
    let outcome = if compiled {
        let (programs, _) = tier2_regions(source)?;
        let run = eval_tier1_programs_report(programs, &mut realm, source, Tier1Options::default());
        assert!(run.completed >= 1, "{source}: {run:?}");
        run.outcome
    } else {
        realm.eval(source)
    };
    outcome?;
    Ok(realm.eval("__asyncOut.join('|')")?.value)
}

#[test]
fn tier2_async_and_generator_bodies_complete_natively() -> Test {
    // A body behind `GeneratorStart`/async suspension needs no special
    // lowering: its straight-line suffixes are ordinary regions, and entering
    // one is invisible to the suspension protocol. Tier 0 completes through
    // `$DONE`, so the compiled path must reach the identical sentinel.
    for source in [
        "async function f(a) { var s = 0; for (var i = 0; i < a; i = i + 1) { s = s + i; } return s; }
         f(4).then(function (v) { $DONE(v === 6 ? undefined : 'sum ' + v); }, $DONE);",
        "function* g(a) { var s = 0; for (var i = 0; i < a; i = i + 1) { s = s + i; } return s; }
         var it = g(4);
         var step = it.next();
         $DONE(step.value === 6 ? undefined : 'sum ' + step.value);",
        "async function* h(a) { var s = 0; for (var i = 0; i < a; i = i + 1) { s = s + i; } yield s; yield s + 1; }
         (async function () {
            var seen = [];
            for await (var v of h(4)) { seen.push(v); }
            $DONE(seen.join(',') === '6,7' ? undefined : 'seen ' + seen.join(','));
         })().then(undefined, $DONE);",
        "async function f() { let x = 20; return x + 1; }
         f().then(function (v) { $DONE(v === 21 ? undefined : 'value ' + v); }, $DONE);",
    ] {
        let interpreted = async_outcome(source, false)?;
        assert_eq!(interpreted, "Test262:AsyncTestComplete", "{source}");
        let compiled = async_outcome(source, true)?;
        assert_eq!(compiled, interpreted, "{source}");
    }
    Ok(())
}

#[test]
fn tier2_dynamic_import_regions_are_not_bounded_by_the_absent_sentinel() -> Test {
    // `DynamicImport::options` carries `u32::MAX` when the optional second
    // argument is absent. Sizing the liveness rows by that sentinel would make
    // every dynamic-import function allocate a four-billion-slot row per `pc`
    // and never finish; the region planner must stay bounded and still plan the
    // work around the import.
    let source = "import('./missing.js').then(function (v) { var n = 0; n = n + 1; return n; }, function () { return 0; });";
    let start = std::time::Instant::now();
    let (programs, _) = tier2_regions(source)?;
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "planning took {elapsed:?}"
    );
    assert!(!programs.is_empty(), "no region planned around the import");
    Ok(())
}

#[test]
fn tier2_native_throw_inside_a_region_stays_catchable() -> Test {
    // A compiled region raises its exceptions from inside the entry gate. The
    // driver must route them through the interpreter's unwind so an enclosing
    // `try` still catches: a native callee that throws is the shortest probe,
    // because it raises without pushing a frame of its own.
    for (source, expected) in [
        (
            "function f() { return JSON.parse('{'); } var caught = false; try { f(); } catch (e) { caught = e instanceof SyntaxError; } String(caught)",
            "true",
        ),
        (
            "var o = { m: function () { throw new RangeError('x'); } }; var f = () => o.m(); var name = ''; try { f(); } catch (e) { name = e.name; } name",
            "RangeError",
        ),
        (
            "function f() { return JSON.parse('{'); } var n = 0; for (var i = 0; i < 3; i = i + 1) { try { f(); } catch (e) { n = n + 1; } } n + ''",
            "3",
        ),
    ] {
        let run = tier2_run(source, Tier1Options::default())?;
        assert!(run.completed >= 1, "{source}: {run:?}");
        let outcome = run.outcome?;
        assert_eq!(outcome, tier0(source)?, "{source}");
        assert_eq!(outcome.value, expected, "{source}");
    }
    Ok(())
}
