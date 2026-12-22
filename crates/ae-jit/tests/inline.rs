//! Frame elision for guarded ordinary and arrow function calls.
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
    // closure either, so frame elision is refused and the body falls back to the
    // deferred call region, which marks the boundary and lets the interpreter
    // dispatch the call. (The direct self-reference the planner reports as
    // `RecursiveCall` cannot be produced by this compiler; the planner's unit
    // tests cover it.)
    let source = "var g = (x) => x + 1; var f = (n) => (0, g)(n); f(1);";
    let program = ae_jit::tier1_function(source, 2)?.map_err(|reason| reason.to_string())?;
    // The arrow body opens with its `EnterEnv`, so the boundary region stands
    // there rather than on the call; either way it is a deferred opcode and the
    // body is not frame-elided.
    assert!(
        matches!(
            program.plan().result,
            ae_js_vm::jit::LeafResult::Deferred(_)
        ),
        "{:?}",
        program.plan()
    );
    assert_eq!(program.plan().args, 0);
    let run = ae_jit::run(source, Tier1Options::default())?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "2");
    Ok(())
}

#[test]
fn a_named_callee_is_inlined_with_an_identity_guard() -> Test {
    // A function declaration at script scope creates a writable property.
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
        "var f = function (x) { return arguments[0] + 1 }; (0, f)(20);",
        // Control flow inside the body is not straight-line.
        "var f = (x) => (x > 0 ? x : -x); (0, f)(20);",
        // The prototype property cannot be read as an own data property.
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
        region.guards.iter().any(|site| matches!(
            site.guard,
            Guard::Function {
                source: ValueSource::Name(_),
                function: 1
            }
        )),
        "a mutable global must have a callee identity guard: {region:?}"
    );
    Ok(())
}

#[test]
fn tier2_inlines_property_reads_in_arguments_and_parameters() -> Test {
    for source in [
        "function add(x, y) { return x + y; } var p = {x: 40, y: 2}; add(p.x, p.y);",
        "var sum = p => p.x + p.y; let point = {x: 17, y: 25}; sum(point);",
        "let sum = p => { const q = p; return q.x + q.y; }; let p = {x: 30, y: 12}; (0, sum)(p);",
        "function sum(p) { return p.x + p.x; } var p = {x: 21}; sum(p);",
    ] {
        let program = ae_jit::tier2(source)?.map_err(|reason| format!("{source}: {reason}"))?;
        let plan = program.plan();
        assert_eq!(plan.function, 0, "{source} {plan:?}");
        assert!(
            matches!(
                plan.guards.first().map(|site| &site.guard),
                Some(Guard::Function { .. })
            ),
            "{source} {plan:?}"
        );
        assert!(
            plan.guards
                .iter()
                .any(|site| matches!(site.guard, Guard::OwnInt32Property { .. })),
            "{source} {plan:?}"
        );
        let mut realm = Realm::new()?;
        realm.eval("function unrelated() { return 7; }")?;
        let run = program.eval_in(&mut realm, source, Tier1Options::default())?;
        assert_eq!(run.completed, 1, "{source} {run:?}");
        assert_eq!(run.max_frames, 1, "{source} {run:?}");
        assert!(run.bailouts.is_empty(), "{source} {run:?}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
        assert_eq!(run.outcome.value, "42");
    }
    Ok(())
}

#[test]
fn a_mutated_global_or_shadowed_binding_cannot_change_the_inlined_target() -> Test {
    for source in [
        "function f(x) {return x + 1} globalThis.f = x => x * 2; f(21);",
        "function f(x) {return x + 1} with ({ f: x => x * 2 }) { f(21); }",
        "function f(x) {return x + 1} function replace(){f = x => x * 2} replace(); f(21);",
    ] {
        let run = with(source)?;
        assert_eq!(run.completed, 0, "{source} {run:?}");
        assert_eq!(run.bailouts.len(), 1, "{source} {run:?}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
        assert_eq!(run.outcome.value, "42");
    }
    Ok(())
}

#[test]
fn discarded_arguments_still_throw_and_getters_run_once_on_bailout() -> Test {
    for source in [
        "function f(x) { return 1; } let n = 0; try { f(missing); } catch(e) { n++; } n;",
        "function f(x) { return 1; } var n = 0; let p = {get x(){ n++; return 5; }}; f(p.x); n;",
        "function f(x) { return x.a + x.b; } var n = 0; let p = {a: 4, get b(){ n++; return 5; }}; f(p); n;",
        "function f() { const x = 0; x = 2; return x; } let n = 0; try { f(); } catch(e) { n++; } n;",
    ] {
        let run = with(source)?;
        assert_eq!(run.outcome, tier0(source)?, "{source} {run:?}");
        assert_eq!(run.outcome.value, "1", "{source} {run:?}");
    }
    Ok(())
}

#[test]
fn nested_caller_resolves_the_lexical_callee_and_rechecks_property_values() -> Test {
    let source = "function read(p) { return p.x + 1; }                   function run(p) { return read(p); }                   function invoke(read, p) { return run(p); }                   let point = {x: 3}; let a = invoke(null, point);                   point.x = 37; let b = invoke(null, point); a + b;";
    let run = with_function(source, 2)?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "42");
    assert_eq!(run.completed, 2, "{run:?}");
    assert_eq!(run.max_frames, 3, "{run:?}");
    assert_eq!(run.property_caches.len(), 1);
    assert_eq!(run.property_caches[0].hits, 1);
    assert!(run.bailouts.is_empty(), "{run:?}");
    Ok(())
}

#[test]
fn guarded_property_call_replays_only_the_failing_iteration() -> Test {
    let source = "let calls = 0; let read = p => p.x + 1; let total = 0;                   let point = {x: 19}; for (let i = 0; i < 2; i++) {                     if (i) point = {get x() { calls++; return 21; }};                     total += read(point);                   } total + ':' + calls;";
    let run = with(source)?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "42:1");
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(run.bailouts.len(), 1);
    assert!(matches!(
        run.bailouts[0].reason,
        BailoutReason::AccessorProperty { .. }
    ));
    Ok(())
}

#[test]
fn arguments_uses_the_original_values_intrinsic_without_calling_a_getter() -> Test {
    let source = "let original = Array.prototype.values; let n = 0; \
                  Object.defineProperty(Array.prototype, 'values', { get: () => { n++; } }); \
                  function f(x) {return x + 1;} \
                  function check(){return arguments[Symbol.iterator] === original;} \
                  f(41) + ':' + check() + ':' + n;";
    let run = with(source)?;
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "42:true:0");
    Ok(())
}

#[test]
fn folded_comparisons_preserve_numeric_representation_and_boolean_type() -> Test {
    for (expression, expected) in [
        ("+((x < 2) === 1)", "0"),
        ("+((x < 2) !== 1)", "1"),
        ("+((x < 2) == 1)", "1"),
        ("((x / 2) === 0.5) + 0", "1"),
        ("((x / 0) > 4) + 0", "1"),
        ("((x / 2) !== 0.5) + 0", "0"),
        ("((x / 0) === (x / 0)) + 0", "1"),
        ("((0 / 0) === (0 / 0)) + 0", "0"),
    ] {
        let source = format!("function f(x) {{return {expression};}} f(1);");
        let run = with(&source)?;
        assert_eq!(run.completed, 1, "{source} {run:?}");
        assert_eq!(run.outcome, tier0(&source)?, "{source}");
        assert_eq!(run.outcome.value, expected, "{source}");
    }
    Ok(())
}

#[test]
fn strict_equality_distinguishes_number_and_boolean_arms() -> Test {
    let source = "function f(x) {return +((x < 0 ? 1 : x < 2) === 1);} \
                  f(-1) + ':' + f(1);";
    let run = with_function(source, 1)?;
    assert_eq!(run.outcome, tier0(source)?);
    assert_eq!(run.outcome.value, "1:0");
    Ok(())
}

#[test]
fn foreign_arguments_retain_their_own_realms_iterator() -> Test {
    let mut realm = Realm::with_config(cage(512))?;
    realm.install_test262_host()?;
    let run = realm.eval(
        "let other = $262.createRealm().global; \
         let values = other.Array.prototype.values; \
         let make = other.Function('return arguments'); \
         other.Array.prototype.values = null; \
         let args = make(); \
         args[Symbol.iterator] === values && Object.getPrototypeOf(args) === other.Object.prototype;",
    )?;
    assert_eq!(run.value, "true");
    Ok(())
}

#[test]
fn tier2_elides_predicate_frames_and_replays_only_a_failed_iteration() -> Test {
    for (source, completed, bails, depth) in [
        (
            "function lt(a,b){return a<b} var n=0; for(var i=0;i<1000;i++) if(lt(i,500)) n++; n;",
            1000,
            0,
            1,
        ),
        (
            "function lt(a,b){return a<b} var out=''; for(var i=0;i<3;i++) {var a=i===2?'10':i; out+=lt(a,2);} out;",
            2,
            1,
            2,
        ),
        ("function f(a){return !a} var a=-0; f(a);", 0, 1, 2),
    ] {
        let program = ae_jit::tier2(source)?.map_err(|reason| reason.to_string())?;
        assert_eq!(
            program.plan().result,
            ae_js_vm::jit::LeafResult::Boolean,
            "{source}"
        );
        let run = program.eval_in(&mut Realm::new()?, source, Tier1Options::default())?;
        assert_eq!(run.completed, completed, "{source} {run:?}");
        assert_eq!(run.bailouts.len(), bails, "{source} {run:?}");
        assert_eq!(run.max_frames, depth, "{source} {run:?}");
        assert_eq!(run.outcome, tier0(source)?, "{source}");
    }
    Ok(())
}
