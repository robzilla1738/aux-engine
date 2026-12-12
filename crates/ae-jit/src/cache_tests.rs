//! Property inline caches in the guarded region path.
//!
//! Every case runs the same source twice — once through the guarded baseline and
//! once through a fresh Tier 0 realm — and asserts the completions match, so a
//! cache that serves a stale slot or a prototype value fails on the value even
//! when the counters look right. The counters are the point of the lane: a
//! monomorphic site hits after its first access, a second shape is polymorphic,
//! and a third shape is a typed megamorphic deopt.

use ae_js_vm::Realm;
use ae_js_vm::jit::{BailoutReason, PropertyCacheState, PropertySiteKind};

use crate::{Tier1Options, Tier1Path, Tier1Run, run_function};

type Test = Result<(), Box<dyn std::error::Error>>;

/// Runs `source` entering function `function`'s region, and asserts the
/// completion equals Tier 0's for the same source.
fn guarded(source: &str, function: u32) -> Result<Tier1Run, Box<dyn std::error::Error>> {
    let run = run_function(source, function, Tier1Options::default())?;
    let mut realm = Realm::new()?;
    assert_eq!(
        run.outcome,
        realm.eval(source)?,
        "region completion diverged from Tier 0: {source}"
    );
    Ok(run)
}

const LOADER: &str = "function f(o) { return o.x + 1 } ";

#[test]
fn monomorphic_load_hits_after_the_first_access() -> Test {
    // Eight calls, one receiver layout: the first access resolves the shape and
    // the other seven read the cached slot.
    let source = format!(
        "{LOADER}var o = {{ x: 41 }}; var t = 0; \
         for (var i = 0; i < 8; i = i + 1) {{ t = t + f(o); }} t"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 8, "{run:?}");
    assert_eq!(run.bailouts, Vec::new(), "{run:?}");
    assert_eq!(run.outcome.value, "336");
    assert_eq!(run.property_caches.len(), 1, "{run:?}");
    let load = &run.property_caches[0];
    assert_eq!(load.kind, PropertySiteKind::Load);
    assert_eq!(load.key.as_deref(), Some("x"));
    assert_eq!(load.hits, 7, "{load:?}");
    assert_eq!(load.misses, 1, "{load:?}");
    assert_eq!(load.shapes, 1, "{load:?}");
    assert_eq!(load.state, PropertyCacheState::Monomorphic);
    Ok(())
}

#[test]
fn a_second_shape_stays_compiled_and_both_slots_are_right() -> Test {
    // `a.x` is slot 0 and `b.x` is slot 1. A cache that kept one offset would
    // read `b.y` (9) for `f(b)`.
    let source = format!(
        "{LOADER}var a = {{ x: 1 }}, b = {{ y: 9, x: 2 }}; \
         f(a) + f(b) + f(a) + f(b)"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 4, "{run:?}");
    assert_eq!(run.bailouts, Vec::new(), "{run:?}");
    assert_eq!(run.outcome.value, "10");
    let load = &run.property_caches[0];
    assert_eq!(load.shapes, 2, "{load:?}");
    assert_eq!(load.misses, 2, "{load:?}");
    assert_eq!(load.hits, 2, "{load:?}");
    assert_eq!(load.state, PropertyCacheState::Polymorphic);
    Ok(())
}

#[test]
fn a_third_shape_deopts_as_megamorphic() -> Test {
    let source = format!(
        "{LOADER}var a = {{ x: 1 }}, b = {{ y: 0, x: 2 }}, c = {{ z: 0, y: 0, x: 3 }}; \
         f(a) + f(b) + f(c)"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 2, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 10,
            reason: BailoutReason::MegamorphicProperty {
                key: "x".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "9");
    let load = &run.property_caches[0];
    assert_eq!(load.state, PropertyCacheState::Megamorphic);
    assert_eq!(load.shapes, 2, "{load:?}");
    assert_eq!(load.hits, 0, "{load:?}");
    assert_eq!(load.misses, 3, "{load:?}");
    Ok(())
}

#[test]
fn an_accessor_deopts_without_running_the_getter() -> Test {
    // The getter counts its own calls. The guard bails on the accessor, and the
    // one call the completion observes happened in Tier 0 after the resume: a
    // guard that ran the getter would report 44.
    let source = format!(
        "var hits = 0; {LOADER}var o = {{ get x() {{ hits = hits + 1; return 41; }} }}; \
         f(o) + hits"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 10,
            reason: BailoutReason::AccessorProperty {
                key: "x".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "43");
    assert_eq!(
        run.property_caches[0].shapes, 0,
        "an accessor is not cached"
    );
    Ok(())
}

#[test]
fn an_inherited_property_is_never_read_as_an_own_slot() -> Test {
    // `a.x` records a shape with an own `x`. `o` inherits `x` from its
    // prototype and has no own property, so the guard bails instead of reading
    // the prototype: the completion is 2 + 21, and a wrong read would be 22.
    let source = format!(
        "{LOADER}var a = {{ x: 1 }}; var p = {{ x: 20 }}; var o = Object.create(p); \
         f(a) + f(o)"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.completed, 1, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 10,
            reason: BailoutReason::MissingOwnProperty {
                key: "x".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "23");
    Ok(())
}

const STORER: &str = "function f(o) { return o.x = o.x + 1 } ";

#[test]
fn monomorphic_store_hits_and_commits_the_write() -> Test {
    // Four compiled entries: the store's value is the leaf result, and `o.x`
    // ends at 4 because every commit landed.
    let source = format!(
        "{STORER}var o = {{ x: 0 }}; var t = 0; \
         for (var i = 0; i < 4; i = i + 1) {{ t = t + f(o); }} t + o.x"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 4, "{run:?}");
    assert_eq!(run.bailouts, Vec::new(), "{run:?}");
    assert_eq!(run.outcome.value, "14");
    assert_eq!(run.property_caches.len(), 2, "{run:?}");
    let load = &run.property_caches[0];
    assert_eq!(load.kind, PropertySiteKind::Load);
    assert_eq!(load.key.as_deref(), Some("x"));
    assert_eq!((load.hits, load.misses, load.shapes), (3, 1, 1), "{load:?}");
    let store = &run.property_caches[1];
    assert_eq!(store.kind, PropertySiteKind::Store);
    assert_eq!(store.key.as_deref(), Some("x"));
    assert_eq!(
        (store.hits, store.misses, store.shapes),
        (3, 1, 1),
        "{store:?}"
    );
    assert_eq!(store.state, PropertyCacheState::Monomorphic);
    Ok(())
}

#[test]
fn a_store_to_a_read_only_property_deopts() -> Test {
    // The property is an own, non-writable data property. The guard refuses it,
    // Tier 0 performs the assignment, and sloppy mode drops it: the completion
    // is f(o) = 2 plus o.x, which is still 1.
    let source = format!(
        "{STORER}var o = {{}}; \
         Object.defineProperty(o, \"x\", {{ value: 1, writable: false }}); \
         f(o) + o.x"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 11,
            reason: BailoutReason::PropertyNotWritable {
                key: "x".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "3");
    Ok(())
}

#[test]
fn a_store_to_a_non_string_key_deopts() -> Test {
    // `o[k]` with a numeric key is not a plain own data property store the
    // compiled path can commit: the key register is not a string primitive.
    let source = "function f(o, k) { return o[k] = 5 } var o = {}; f(o, 1) + o[1]";
    let run = guarded(source, 1)?;
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 12,
            reason: BailoutReason::StoreKeyNotString,
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "10");
    Ok(())
}

#[test]
fn a_shape_change_between_load_and_store_keeps_both_slots_right() -> Test {
    // Alternating receivers: `a` has `x` at slot 0, `b` has it at slot 1. The
    // load and the store are separate polymorphic sites; a shared or stale
    // offset would write `b.y` and the completion would not match Tier 0.
    let source = format!(
        "{STORER}var a = {{ x: 0 }}, b = {{ y: 100, x: 0 }}; \
         f(a) + f(b) + f(a) + f(b) + a.x + b.x + b.y"
    );
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Compiled);
    assert_eq!(run.completed, 4, "{run:?}");
    assert_eq!(run.bailouts, Vec::new(), "{run:?}");
    assert_eq!(run.outcome.value, "110");
    for site in &run.property_caches {
        assert_eq!(site.shapes, 2, "{site:?}");
        assert_eq!(site.state, PropertyCacheState::Polymorphic, "{site:?}");
    }
    Ok(())
}

#[test]
fn the_store_region_is_a_typed_plan() -> Test {
    // The deferred store is the region's last operation and its value is the
    // region's result; its guard runs at entry so a deopt has nothing to undo.
    let program = crate::tier1_function(STORER, 1)?.map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.start_pc, 11);
    assert_eq!(plan.return_pc, 18);
    assert_eq!(plan.guards.len(), 2);
    assert_eq!(plan.stores.len(), 1);
    assert_eq!(plan.stores[0].guard, 1);
    assert_eq!(plan.stores[0].pc, 17);
    assert_eq!(plan.guards[1].pc, plan.start_pc);
    assert_eq!(plan.guards[1].slots, Vec::new());
    Ok(())
}

#[test]
fn a_forced_deopt_before_a_deferred_store_leaves_nothing_to_undo() -> Test {
    // Forcing the store's own pc resembles a store that had already run: the
    // safepoint is the region entry, so Tier 0 re-executes the load, the add,
    // and the store exactly once. A commit before the bailout would leave
    // o.x = 43 and the completion would be 86 instead of Tier 0's 84.
    let source = format!("{STORER}var o = {{ x: 41 }}; f(o) + o.x");
    let run = run_function(
        &source,
        1,
        Tier1Options {
            attempts: 1,
            force_deopt_at: Some(17),
        },
    )?;
    let mut realm = Realm::new()?;
    assert_eq!(run.outcome, realm.eval(&source)?);
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(run.completed, 0, "{run:?}");
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 11,
            reason: BailoutReason::Forced,
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "84");
    Ok(())
}

#[test]
fn an_array_receiver_deopts_instead_of_reading_its_property_list() -> Test {
    // An array's `[[Get]]` consults its elements and `length` before the own
    // property list, so the compiled slot read is not that object's answer for
    // every name. The guard refuses the kind and Tier 0 reads the plain own
    // property the script wrote.
    let source = format!("{LOADER}var a = [1]; a.x = 5; f(a)");
    let run = guarded(&source, 1)?;
    assert_eq!(run.path, Tier1Path::Interpreted);
    assert_eq!(
        run.bailouts,
        vec![ae_js_vm::jit::Bailout {
            function: 1,
            pc: 10,
            reason: BailoutReason::NotPlainObject {
                key: "x".to_owned(),
            },
        }],
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "6");
    Ok(())
}

#[test]
fn a_region_never_commits_more_than_one_store() -> Test {
    // `o.x = o.y = 1` has two stores. The leaf's `x0` is the only value the
    // runtime holds after it returns, so a region can commit at most the
    // trailing one: the planner shrinks the region to start after the earlier
    // store instead of committing it twice or committing the wrong value.
    let program = crate::tier1_function("function f(o) { return o.x = o.y = 1 } ", 1)?
        .map_err(|reason| reason.to_string())?;
    let plan = program.plan();
    assert_eq!(plan.stores.len(), 1, "{plan:?}");
    assert!(plan.guards.len() >= 2, "{plan:?}");
    Ok(())
}

#[test]
fn boolean_store_and_return_share_the_same_js_value() -> Test {
    let source = "function f(o) { return o.done = o.x > 0 }
        var o = {done:null, x:1};
        var first = f(o) === true && o.done === true;
        o.x = -1;
        first && f(o) === false && o.done === false";
    let run = guarded(source, 1)?;
    assert_eq!(run.completed, 2, "{run:?}");
    assert!(
        run.property_caches
            .iter()
            .any(|site| site.kind == PropertySiteKind::Store && site.hits == 1),
        "{run:?}"
    );
    assert_eq!(run.outcome.value, "true");
    Ok(())
}
