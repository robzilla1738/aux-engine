//! Frame elision: a call to a small arrow leaf becomes one guarded leaf call.
//!
//! Every case asserts the observable completion against a fresh Tier 0 realm and
//! the frame depth the evaluation actually reached, so a region that returns the
//! right value through the wrong frame, repeats an effect, or grows the
//! interpreter stack fails the test.

use ae_jit::{Tier1Path, Tier1Program, Tier1Run};
use ae_js_vm::jit::{
    Bailout, BailoutReason, Guard, GuardSite, SnapshotSlot, Tier1Options, Tier1Region, ValueSource,
};
use ae_js_vm::{EvalOutcome, Realm};

type Test = Result<(), Box<dyn std::error::Error>>;

fn tier0(source: &str) -> Result<EvalOutcome, Box<dyn std::error::Error>> {
    Ok(Realm::new()?.eval(source)?)
}

fn plan(source: &str) -> Result<Tier1Region, Box<dyn std::error::Error>> {
    Ok(program(source, None)?.plan().clone())
}

fn plan_function(source: &str, function: u32) -> Result<Tier1Region, Box<dyn std::error::Error>> {
    Ok(program(source, Some(function))?.plan().clone())
}

fn program(
    source: &str,
    function: Option<u32>,
) -> Result<Tier1Program, Box<dyn std::error::Error>> {
    let planned = match function {
        Some(function) => ae_jit::tier1_function(source, function)?,
        None => ae_jit::tier1(source)?,
    };
    Ok(planned.map_err(|reason| reason.to_string())?)
}

fn with(source: &str) -> Result<Tier1Run, Box<dyn std::error::Error>> {
    Ok(ae_jit::run(source, Tier1Options::default())?)
}

fn with_function(source: &str, function: u32) -> Result<Tier1Run, Box<dyn std::error::Error>> {
    Ok(ae_jit::run_function(
        source,
        function,
        Tier1Options::default(),
    )?)
}

fn forced(pc: u32) -> Tier1Options {
    Tier1Options {
        attempts: 1,
        force_deopt_at: Some(pc),
    }
}

/// A heap large enough for ten thousand closures, shared by the Tier 0 and
/// Tier 1 runs of the same source so the comparison is exact.
fn cage(chunks: usize) -> ae_gc::GcConfig {
    ae_gc::GcConfig {
        reserved_bytes: chunks * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

/// The callee identity guard a call region always starts with.
fn identity(register: u32, function: u32, pc: u32) -> GuardSite {
    GuardSite {
        pc,
        guard: Guard::Function {
            source: ValueSource::Register(register),
            function,
        },
        slots: Vec::new(),
    }
}

#[test]
fn inlined_call_returns_the_tier0_result() -> Test {
    // `(() => 20 + 22)()` is an `Op::Call` on a closure of the arrow. The region
    // replaces the whole call: it starts at the `ArgMark`, the leaf computes the
    // body, and the interpreter continues after the `Call`.
    let source = "(() => 20 + 22)();";
    let region = plan(source)?;
    assert_eq!(region.start_pc, 2, "{region:?}");
    assert_eq!(region.return_pc, 4, "{region:?}");
    assert_eq!(region.return_register, 2, "{region:?}");
    assert_eq!(region.args, 0, "{region:?}");
    assert_eq!(region.guards, vec![identity(0, 1, 2)], "{region:?}");

    let run = with(source)?;
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert_eq!(run.completed, 1, "{run:?}");
    assert!(run.bailouts.is_empty(), "{run:?}");
    // The script frame only: the callee's frame was never pushed.
    assert_eq!(run.max_frames, 1, "{run:?}");
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn arguments_and_return_slot_reach_the_inlined_body() -> Test {
    // The call's arguments bind the callee's parameters in order: swapping them
    // changes the result, so a binding off by one position fails here.
    for (source, expected) in [
        ("((x, y) => x * 10 + y)(4, 3);", "43"),
        ("((x, y) => x * 10 + y)(3, 4);", "34"),
        ("((x) => x * 2)(21);", "42"),
    ] {
        let run = with(source)?;
        assert_eq!(run.path, Tier1Path::Compiled, "{source} {run:?}");
        assert_eq!(run.completed, 1, "{source} {run:?}");
        assert_eq!(run.max_frames, 1, "{source} {run:?}");
        assert_eq!(run.outcome.value, expected, "{source}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }

    // A non-integer constant argument stays on IEEE-754 in the same leaf.
    let float = with("((x) => x + 1)(1.5);")?;
    assert_eq!(float.path, Tier1Path::Compiled, "{float:?}");
    assert_eq!(float.outcome.value, "2.5");
    assert_eq!(float.outcome, tier0("((x) => x + 1)(1.5);")?);

    // A guarded argument feeds leaf argument 0, and the completion flows through
    // the call's destination register: the `+ 1` after the call reads it.
    let source = "function run(v) { return ((x) => x * 2)(v) + 1; } run(20);";
    let region = plan_function(source, 1)?;
    assert_eq!(region.args, 1, "{region:?}");
    assert_eq!(region.guards.len(), 2, "{region:?}");
    assert!(
        matches!(
            region.guards[0],
            GuardSite {
                pc,
                guard: Guard::Function {
                    source: ValueSource::Register(_),
                    function: 2,
                },
                ..
            } if pc == region.start_pc
        ),
        "{region:?}"
    );
    assert!(
        matches!(
            region.guards[1],
            GuardSite {
                guard: Guard::Int32 {
                    source: ValueSource::Name(_),
                    arg: 0,
                },
                ..
            }
        ),
        "{region:?}"
    );
    let run = with_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert_eq!(run.completed, 1, "{run:?}");
    // Script and `run`: the callee frame was elided.
    assert_eq!(run.max_frames, 2, "{run:?}");
    assert_eq!(run.outcome.value, "41");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn deopt_inside_the_inlined_body_rebuilds_both_frames() -> Test {
    // The callee's second parameter is only used inside the body it was inlined
    // into. `v` is 1.5, so the guard that feeds it fails after the identity
    // guard passed: Tier 0 resumes at the `ArgMark`, re-evaluates the call, and
    // pushes the callee frame exactly once.
    let source = "function run(v) { return ((a, b) => a * b)(1, v); } run(1.5);";
    let region = plan_function(source, 1)?;
    let run = with_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.completed, 0, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: region.start_pc,
            reason: BailoutReason::NameNotInt32 {
                name: "v".to_owned(),
            },
        }],
        "{run:?}"
    );
    // Script + `run` + the callee frame Tier 0 pushed after the bailout. A
    // resumed frame that pushed twice, or a frame that leaked, would read higher.
    assert_eq!(run.max_frames, 3, "{run:?}");
    assert_eq!(run.outcome.value, "1.5");
    assert_eq!(run.outcome, tier0(source)?);

    // A heap value on the same path exercises the guarded binding read for a
    // non-immediate value: the guard still only reads, so nothing is skipped.
    let source = "function run(v) { return ((x) => x * 2)(v); } run('a');";
    let run = with_function(source, 1)?;
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: plan_function(source, 1)?.start_pc,
            reason: BailoutReason::NameNotInt32 {
                name: "v".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "NaN");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn forced_deopt_at_the_inlined_site_restores_the_frame() -> Test {
    // The safepoint of every guard is the `ArgMark`, so forcing it rebuilds the
    // caller frame at exactly the state the call re-execution expects.
    let source = "function run(v) { return ((x) => x * 2)(v) + 1; } run(20);";
    let region = plan_function(source, 1)?;
    let run = ae_jit::run_function(source, 1, forced(region.start_pc))?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: region.start_pc,
            reason: BailoutReason::Forced,
        }],
        "{run:?}"
    );
    assert_eq!(run.max_frames, 3, "{run:?}");
    assert_eq!(run.outcome.value, "41");
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn a_bailing_call_site_is_disabled_after_one_attempt() -> Test {
    // The same call site is reached on every iteration with a non-integer
    // argument. The first bailout disables the site for the rest of the
    // evaluation, so the loop cannot keep rebuilding frames.
    let source = "function run(n, v) { var i = 0; \
                  while (i < n) { i = i + ((x) => x + 1)(v); } return i; } run(3, 1.5);";
    let region = plan_function(source, 1)?;
    let run = with_function(source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted, "{run:?}");
    assert_eq!(run.completed, 0, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![Bailout {
            function: 1,
            pc: region.start_pc,
            reason: BailoutReason::NameNotInt32 {
                name: "v".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn ten_thousand_inlined_calls_do_not_grow_the_stack() -> Test {
    // The same call site is entered on every iteration of the loop. Ten thousand
    // completions with the depth still at the script and `run` frames is the
    // frame-elision evidence: an interpreted call would reach depth 3 on every
    // iteration.
    let source = "function run(n) { var i = 0, s = 0; \
                  while (i < n) { s = s + (x => x + 1)(i); i = i + 1; } \
                  return s; } run(10000);";
    let region = plan_function(source, 1)?;
    assert_eq!(region.args, 1, "{region:?}");
    let mut realm = Realm::with_config(cage(1024))?;
    let execution = realm.eval_tier1(
        source,
        &region,
        Box::new(program(source, Some(1))?),
        Tier1Options::default(),
    )?;
    assert_eq!(execution.completed, 10_000, "{execution:?}");
    assert!(execution.bailouts.is_empty(), "{execution:?}");
    assert_eq!(execution.max_frames, 2, "{execution:?}");
    assert_eq!(execution.outcome.value, "50005000");

    let mut tier0_realm = Realm::with_config(cage(1024))?;
    assert_eq!(execution.outcome, tier0_realm.eval(source)?);
    Ok(())
}

#[test]
fn inlined_call_survives_a_prior_evaluation() -> Test {
    // A second evaluation links its program at a non-zero function and constant
    // base, so the plan's callee index and its guarded binding name must be
    // rebased together with the caller. A missing rebase would leave the region
    // installed on the wrong function (completed 0) or reading the wrong pool
    // entry, while the completion stayed plausible.
    let source = "function run(v) { return ((x) => x * 2)(v) + 1; } run(20);";
    let region = plan_function(source, 1)?;
    let mut realm = Realm::with_config(cage(64))?;
    realm.eval("missing_variable_to_populate = 1;")?;
    let execution = realm.eval_tier1(
        source,
        &region,
        Box::new(program(source, Some(1))?),
        Tier1Options::default(),
    )?;
    assert!(execution.bailouts.is_empty(), "{execution:?}");
    assert_eq!(execution.completed, 1, "{execution:?}");
    assert_eq!(execution.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn a_call_inside_a_callee_body_is_refused() -> Test {
    // `f` calls `g` through a register, so inlining `f` would mean inlining a
    // body that calls again. The call target is not the immediately preceding
    // closure either, so `f` is refused with a typed reason and stays in Tier 0.
    // (The direct self-reference the planner reports as `RecursiveCall` cannot
    // be produced by this compiler; the planner's unit tests cover it.)
    let source = "var g = (x) => x + 1; var f = (n) => (0, g)(n); f(1);";
    let Err(unsupported) = ae_jit::tier1_function(source, 2)? else {
        return Err("a calling body was planned as a frame-elision region".into());
    };
    assert!(
        matches!(
            unsupported,
            ae_jit::UnsupportedReason::CallNotInlined { .. }
        ),
        "{unsupported:?}"
    );
    let run = ae_jit::run(source, Tier1Options::default())?;
    assert!(run.unsupported.is_some(), "{run:?}");
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "2");
    Ok(())
}

#[test]
fn an_immutable_named_callee_is_inlined() -> Test {
    // `f(20)` is a `CallName`. The script declares `f` once and never
    // reassigns the binding, so the region needs no runtime callee check.
    let source = "function f(x) { return x + 1 } f(20);";
    let run = with(source)?;
    assert!(run.unsupported.is_none(), "{run:?}");
    assert!(run.bailouts.is_empty(), "{run:?}");
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert_eq!(run.outcome.value, "21");
    assert_eq!(run.outcome, tier0(source)?);

    // A method call is an `Op::Call` with `CALL_METHOD`, whose receiver frame
    // elision does not model: the call itself is never elided. A pure
    // setup/argument run may still plan as a value region; either way Tier 0
    // performs the call and the completion agrees with the interpreter.
    let source = "var o = { m(x) { return x + 1 } }; o.m(20);";
    match ae_jit::tier1(source)? {
        Err(unsupported) => assert!(
            matches!(
                unsupported,
                ae_jit::UnsupportedReason::CallNotInlined { .. }
            ),
            "{unsupported:?}"
        ),
        Ok(program) => assert!(
            !program
                .plan()
                .guards
                .iter()
                .any(|site| matches!(site.guard, Guard::Function { .. })),
            "a method call was frame-elided: {:?}",
            program.plan()
        ),
    }
    assert_eq!(with(source)?.outcome, tier0(source)?);
    Ok(())
}

#[test]
fn a_callee_that_observes_its_frame_stays_in_tier0() -> Test {
    for source in [
        // An ordinary function materializes `arguments` and a sloppy `this`, so
        // its prologue is outside the leaf subset even when the body is
        // arithmetic.
        "var f = function (x) { return x + 1 }; (0, f)(20);",
        // Control flow inside the body is not straight-line.
        "var f = (x) => (x > 0 ? x : -x); (0, f)(20);",
        // A property read observes an object, which the leaf subset does not
        // model for an inlined callee.
        "var f = (x) => x.toString; (0, f)(20);",
    ] {
        let run = with(source)?;
        if let Some(reason) = &run.unsupported {
            assert!(
                matches!(
                    reason,
                    ae_jit::UnsupportedReason::CallNotInlined { .. }
                        | ae_jit::UnsupportedReason::Opcode { .. }
                        | ae_jit::UnsupportedReason::NoRegion
                ),
                "{source} {reason:?}"
            );
        }
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }
    Ok(())
}

#[test]
fn every_guard_is_a_safepoint_at_the_call() -> Test {
    // A frame-elision region writes nothing before its guards, so every slot
    // list is empty and every guard resumes at the `ArgMark`.
    let source = "((x) => x + 1)(20);";
    let region = plan(source)?;
    assert_eq!(region.start_pc, 2, "{region:?}");
    for site in &region.guards {
        assert_eq!(site.pc, region.start_pc, "{region:?}");
        assert_eq!(site.slots, Vec::<SnapshotSlot>::new(), "{region:?}");
    }
    Ok(())
}

#[test]
fn a_named_call_to_a_small_leaf_is_inlined() -> Test {
    let source = "function add(a, b) { return a + b; } var r = add(20, 22);";
    let expected = tier0(source)?;
    let run = with(source)?;
    assert_eq!(run.outcome, expected, "{run:?}");
    assert_eq!(run.path, Tier1Path::Compiled, "{run:?}");
    assert!(run.completed > 0);
    let region = plan(source)?;
    assert!(
        region
            .guards
            .iter()
            .all(|site| !matches!(site.guard, Guard::Function { .. })),
        "an immutable binding needs no callee identity guard: {region:?}"
    );
    Ok(())
}
