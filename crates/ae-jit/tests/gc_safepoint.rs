//! GC interaction with compiled frames: safepoint root publication, moving
//! collection, deopt, and allocation stress.
//!
//! Spec: SPEC.md §9 (precise rooting, safepoints, write barriers) and §14
//! (Tier 1 baseline/OSR frames, exact deopt).
//!
//! Every test drives the real collector: a compiled frame's only reference to
//! an object is the safepoint publication, minor and major collections move
//! those objects, and every live reference is checked after the move. The
//! publication is instantiated over `u64` cells here because `ae-js-vm`'s
//! `JsCell` is private to that crate; a typed payload with its own outgoing
//! edge is covered by `crates/ae-gc/tests/frame_roots.rs`, which cannot reach
//! this crate.

use std::collections::HashMap;
use std::error::Error;

use ae_gc::cage::{CAGE_CHUNK_SIZE, CompressedPtr};
use ae_gc::{Gc, GcConfig, GcHeap, GcScope, Root};
use ae_jit::{CompiledFrame, NumericLoopCompiler, SafepointError, SafepointTable, StackMap};
use ae_js_bytecode::{ByteFunc, Constant, Op, Program, compile_script};
use ae_js_syntax::parse_script;
use ae_js_vm::Realm;
use ae_js_vm::frame::FrameLayout;
use ae_js_vm::jit::{
    Engine, Guard, GuardSite, Input, LoopCompile, LoopCompiler, LoopRequest, OsrConfig, Output,
    SnapshotSlot, SnapshotValue, ValueRef, ValueSource,
};

type Test = Result<(), Box<dyn Error>>;

/// The VM's tagged cell type for these tests. `ae-js-vm` uses `JsCell`.
type Payload = u64;

fn heap() -> Result<GcHeap, Box<dyn Error>> {
    Ok(GcHeap::with_config(GcConfig {
        reserved_bytes: 256 * CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 4 * CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?)
}

fn payload<'gc>(scope: &GcScope<'gc>, cell: Gc<'gc, Payload>) -> Result<Payload, Box<dyn Error>> {
    Ok(*scope.get(cell)?)
}

fn program(source: &str) -> Result<Program, Box<dyn Error>> {
    let script = parse_script(source)?;
    Ok(compile_script(&script)?)
}

/// The first loop interval of `func`: the `Jump` back to a target not after it.
fn loop_interval(func: &ByteFunc) -> Result<(u32, u32), Box<dyn Error>> {
    for (pc, op) in func.ops.iter().enumerate() {
        if let Op::Jump { pc: target } = op
            && *target <= u32::try_from(pc)?
        {
            return Ok((*target, u32::try_from(pc)?));
        }
    }
    Err("function has no backedge".into())
}

fn function(program: &Program, name: &str) -> Result<u32, Box<dyn Error>> {
    for (index, func) in program.functions.iter().enumerate() {
        if func.name.as_deref() == Some(name) {
            return Ok(u32::try_from(index)?);
        }
    }
    Err(format!("function {name} is missing").into())
}

fn name_text(program: &Program, name: u32) -> Result<String, Box<dyn Error>> {
    match program.constants.get(usize::try_from(name)?) {
        Some(Constant::String(text)) => Ok(text.clone()),
        _ => Err(format!("name {name} is not a string constant").into()),
    }
}

/// A tagged slot image: register capabilities first, then tagged spills.
fn slot_image<'gc>(
    layout: &FrameLayout,
    registers: &[Option<Gc<'gc, Payload>>],
    spills: &[Option<Gc<'gc, Payload>>],
) -> Vec<Option<Gc<'gc, Payload>>> {
    let mut slots = vec![None; usize::try_from(layout.tagged_slots()).unwrap_or(0)];
    for (index, value) in registers.iter().enumerate() {
        if let Some(entry) = slots.get_mut(index) {
            *entry = *value;
        }
    }
    for (index, value) in spills.iter().enumerate() {
        let slot = layout
            .registers()
            .saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
        if let Some(entry) = slots.get_mut(usize::try_from(slot).unwrap_or(usize::MAX)) {
            *entry = *value;
        }
    }
    slots
}

fn assert_invariants(heap: &GcHeap) {
    let audit = heap.audit_invariants();
    assert!(audit.is_ok(), "{audit:?}");
}

#[test]
fn safepoint_publication_is_the_frames_only_root() -> Test {
    let mut heap = heap()?;
    let baseline = heap.stats().live_cells;
    // Four registers, two tagged spills, two raw spills: the arm64 frame image.
    let layout = FrameLayout::new(4, 2, 2)?;
    let mut safepoints = SafepointTable::new(layout);
    let mut entry = StackMap::new(&layout, 12);
    entry.mark_tagged(4)?;
    safepoints.insert(entry)?;
    // The next safepoint does not mark the tagged spill live.
    safepoints.insert(StackMap::new(&layout, 13))?;
    let mut frame: CompiledFrame<Payload> = CompiledFrame::new(safepoints);

    let (first_old, second_old, spill_old) = heap.mutate(|mut scope| {
        let first = scope.alloc(11_u64)?;
        let second = scope.alloc(22_u64)?;
        let spill = scope.alloc(33_u64)?;
        let slots = slot_image(
            &layout,
            &[Some(first), None, Some(second), None],
            &[Some(spill), None],
        );
        let publication = frame.publish(&mut scope, 12, &slots)?;
        assert_eq!(publication.pc(), 12);
        assert_eq!(publication.roots(), 3);
        assert_eq!(publication.cleared(), 0);
        assert_eq!(frame.live_roots(), 3);
        let roots = frame.roots(&scope)?;
        assert_eq!(
            roots.iter().map(|root| root.slot()).collect::<Vec<_>>(),
            vec![0, 2, 4]
        );
        Ok::<_, Box<dyn Error>>((first.compressed(), second.compressed(), spill.compressed()))
    })?;
    // Three payload cells and three one-word slot cells; no other root exists.
    assert_eq!(heap.stats().live_cells, baseline + 6);

    // Two scavenges move each object twice: to-space, then promotion.
    heap.collect_minor()?;
    heap.collect_minor()?;

    let (first_new, second_new) = heap.mutate(|mut scope| {
        let roots = frame.roots(&scope)?;
        assert_eq!(roots.len(), 3);
        let mut ids = Vec::new();
        for root in &roots {
            ids.push(payload(&scope, root.cell())?);
        }
        assert_eq!(ids, vec![11, 22, 33]);
        // The publication is the only reference, so the collector had to trace
        // it and rewrite every one of these slots.
        assert_ne!(roots[0].cell().compressed(), first_old);
        assert_ne!(roots[1].cell().compressed(), second_old);
        assert_ne!(roots[2].cell().compressed(), spill_old);
        // The next safepoint does not list the tagged spill: publishing there
        // unroots the spill and keeps the two registers.
        let slots = slot_image(
            &layout,
            &[Some(roots[0].cell()), None, Some(roots[1].cell()), None],
            &[],
        );
        let publication = frame.publish(&mut scope, 13, &slots)?;
        assert_eq!(publication.roots(), 2);
        assert_eq!(publication.cleared(), 1);
        assert_eq!(frame.live_roots(), 2);
        Ok::<_, Box<dyn Error>>((roots[0].cell().compressed(), roots[1].cell().compressed()))
    })?;

    assert_ne!(first_new, first_old);
    assert_ne!(second_new, second_old);
    // The old addresses are dead, not merely superseded.
    assert!(
        heap.read_cell::<Payload>(CompressedPtr::from_raw(first_old.raw()))
            .is_err()
    );
    assert!(
        heap.read_cell::<Payload>(CompressedPtr::from_raw(second_old.raw()))
            .is_err()
    );
    assert!(
        heap.read_cell::<Payload>(CompressedPtr::from_raw(spill_old.raw()))
            .is_err()
    );

    // A major collection keeps the two registers' roots; the unrooted spill is
    // swept, so precise rooting is observable as memory returned.
    heap.collect_major()?;
    let (first_major, second_major) = heap.mutate(|scope| {
        let roots = frame.roots(&scope)?;
        assert_eq!(roots.len(), 2);
        assert_eq!(payload(&scope, roots[0].cell())?, 11);
        assert_eq!(payload(&scope, roots[1].cell())?, 22);
        // A major collection may evacuate the block that holds them; the
        // publication follows either way.
        Ok::<_, Box<dyn Error>>((roots[0].cell().compressed(), roots[1].cell().compressed()))
    })?;
    assert_eq!(heap.stats().live_cells, baseline + 4);
    assert_invariants(&heap);

    // Deopt consumes the publication; a collection then returns every cell.
    heap.mutate(|mut scope| {
        let deopt = frame.deopt(&mut scope)?;
        assert_eq!(deopt.pc(), 13);
        assert_eq!(deopt.len(), 2);
        assert_eq!(deopt.slot(0).map(Gc::compressed), Some(first_major));
        assert_eq!(deopt.slot(2).map(Gc::compressed), Some(second_major));
        assert_eq!(deopt.slot(4), None);
        assert_eq!(frame.live_roots(), 0);
        assert_eq!(frame.published_pc(), None);
        Ok::<_, Box<dyn Error>>(())
    })?;
    heap.collect_major()?;
    assert_eq!(heap.stats().live_cells, baseline);
    assert_invariants(&heap);
    Ok(())
}

#[test]
fn deopt_after_move_returns_the_moved_capabilities() -> Test {
    let mut heap = heap()?;
    let layout = FrameLayout::new(2, 1, 0)?;
    let mut safepoints = SafepointTable::new(layout);
    let mut map = StackMap::new(&layout, 5);
    map.mark_tagged(2)?;
    safepoints.insert(map)?;
    let mut frame: CompiledFrame<Payload> = CompiledFrame::new(safepoints);

    let (control, before) = heap.mutate(|mut scope| {
        let node = scope.alloc(7_u64)?;
        let slots = slot_image(&layout, &[Some(node), None], &[Some(node)]);
        frame.publish(&mut scope, 5, &slots)?;
        Ok::<_, Box<dyn Error>>((scope.root(node)?, node.compressed()))
    })?;
    heap.collect_minor()?;
    heap.collect_minor()?;

    let moved = heap.mutate(|mut scope| {
        let current = scope.handle_from_root(&control)?;
        let deopt = frame.deopt(&mut scope)?;
        assert_eq!(deopt.pc(), 5);
        assert_eq!(deopt.len(), 2);
        // The register and the tagged spill both name the moved object, and an
        // independent control root agrees on where it moved.
        assert_eq!(deopt.slot(0), Some(current));
        assert_eq!(deopt.slot(2), Some(current));
        assert_eq!(payload(&scope, current)?, 7);
        Ok::<_, Box<dyn Error>>(current.compressed())
    })?;
    assert_ne!(moved, before);

    // The deopt frame is the complete capability half of the resumed frame, so
    // re-publishing it at the same safepoint is an exact round trip.
    heap.mutate(|mut scope| {
        let current = scope.handle_from_root(&control)?;
        let slots = slot_image(&layout, &[Some(current), None], &[Some(current)]);
        let publication = frame.publish(&mut scope, 5, &slots)?;
        assert_eq!(publication.roots(), 2);
        Ok::<_, Box<dyn Error>>(())
    })?;
    heap.collect_minor()?;
    heap.mutate(|mut scope| {
        let current = scope.handle_from_root(&control)?;
        let deopt = frame.deopt(&mut scope)?;
        assert_eq!(deopt.slot(0), Some(current));
        assert_eq!(deopt.slot(2), Some(current));
        Ok::<_, Box<dyn Error>>(())
    })?;
    Ok(())
}

#[test]
fn publication_mismatches_are_typed_refusals() -> Test {
    let mut heap = heap()?;
    let layout = FrameLayout::new(3, 1, 1)?;
    let mut safepoints = SafepointTable::new(layout);
    let mut entry = StackMap::new(&layout, 4);
    entry.mark_tagged(3)?;
    safepoints.insert(entry)?;
    // Safepoint 5 does not list the tagged spill.
    safepoints.insert(StackMap::new(&layout, 5))?;
    let mut frame: CompiledFrame<Payload> = CompiledFrame::new(safepoints);
    heap.mutate(|mut scope| {
        let node = scope.alloc(1_u64)?;
        assert!(matches!(
            frame.publish(&mut scope, 9, &[]),
            Err(SafepointError::UnmappedSafepoint { pc: 9, covered: 2 })
        ));
        assert!(matches!(
            frame.publish(&mut scope, 4, &[Some(node)]),
            Err(SafepointError::SlotCountMismatch {
                expected: 4,
                got: 1
            })
        ));
        assert!(matches!(
            frame.publish(&mut scope, 5, &[None, None, None, Some(node)]),
            Err(SafepointError::UnlistedRoot {
                pc: 5,
                slot: 3,
                tagged_spills: 1
            })
        ));
        assert!(matches!(
            frame.deopt(&mut scope),
            Err(SafepointError::NotPublished)
        ));
        // The refusals left no partial publication behind.
        assert_eq!(frame.live_roots(), 0);
        Ok::<_, Box<dyn Error>>(())
    })?;
    Ok(())
}

#[test]
fn region_stack_maps_follow_the_guard_plan() -> Test {
    let source = "var a = 20; a + 22";
    let planned = ae_jit::tier1(source)?;
    let region = match planned {
        Ok(program) => program.plan().clone(),
        Err(reason) => return Err(format!("region declined: {reason}").into()),
    };
    let program = program(source)?;
    let entry = program
        .functions
        .get(usize::try_from(program.main)?)
        .ok_or("program has no entry function")?;
    let layout = FrameLayout::for_function(entry)?;
    let safepoints = SafepointTable::from_region(layout, &region)?;
    // The single binding guard sits at the region start, so start and guard
    // share one safepoint entry.
    assert_eq!(safepoints.covered(), 1);
    assert!(safepoints.lookup(region.start_pc).is_some());
    for site in &region.guards {
        assert!(safepoints.lookup(site.pc).is_some());
    }

    // A guard snapshot register outside the layout is a typed refusal, not a
    // silently trimmed map.
    let mut broken = region.clone();
    broken.guards = vec![GuardSite {
        pc: region.start_pc,
        guard: Guard::Int32 {
            source: ValueSource::Register(0),
            arg: 0,
        },
        slots: vec![SnapshotSlot {
            register: layout.registers(),
            value: SnapshotValue::Undefined,
        }],
    }];
    assert!(matches!(
        SafepointTable::from_region(layout, &broken),
        Err(SafepointError::RegionRegisterOutOfRange { .. })
    ));

    // The region safepoint publishes the live register file; the collector
    // keeps and moves the object that lives only in that register.
    let mut heap = heap()?;
    let mut frame: CompiledFrame<Payload> = CompiledFrame::new(safepoints);
    let before = heap.mutate(|mut scope| {
        let node = scope.alloc(99_u64)?;
        let mut slots = vec![None; usize::try_from(layout.tagged_slots())?];
        if let Some(entry) = slots.get_mut(0) {
            *entry = Some(node);
        }
        let publication = frame.publish(&mut scope, region.guards[0].pc, &slots)?;
        assert_eq!(publication.roots(), 1);
        Ok::<_, Box<dyn Error>>(node.compressed())
    })?;
    heap.collect_minor()?;
    heap.mutate(|scope| {
        let roots = frame.roots(&scope)?;
        assert_eq!(roots.len(), 1);
        assert_ne!(roots[0].cell().compressed(), before);
        assert_eq!(payload(&scope, roots[0].cell())?, 99);
        Ok::<_, Box<dyn Error>>(())
    })?;
    Ok(())
}

/// One published slot head: a persistent root and the payload it must name.
struct Head {
    root: Root<Payload>,
    payload: Payload,
}

#[test]
#[allow(clippy::too_many_lines)]
fn allocation_stress_across_compiled_iterations() -> Test {
    const ITERATIONS: u64 = 10_000;
    const N: f64 = 10_000.0;
    // A real loop body from the baseline compiler: `s = s + 2; i = i + 1`.
    let program = program(
        "function f(n) { var i = 0; var s = 0; while (i < n) { s = s + 2; i = i + 1; } return s; }",
    )?;
    let function = function(&program, "f")?;
    let body = program
        .functions
        .get(usize::try_from(function)?)
        .ok_or("missing loop function")?;
    let (header, backedge) = loop_interval(body)?;
    let request = LoopRequest {
        function,
        header,
        backedge,
        ops: &body.ops,
        constants: &program.constants,
    };
    let compiled = match NumericLoopCompiler.compile(&request) {
        LoopCompile::Compiled(compiled) => compiled,
        LoopCompile::Unsupported(reason) => {
            return Err(format!("loop body declined: {reason}").into());
        }
    };
    assert!(matches!(
        compiled.engine(),
        Engine::Machine | Engine::Emulated
    ));
    assert_ne!(compiled.inputs().len(), 0);
    assert_ne!(compiled.outputs().len(), 0);

    // The OSR frame: the function's own register file plus four tagged spills
    // used as the frame's live tagged heads.
    let layout = FrameLayout::new(body.registers, 4, 2)?;
    let mut safepoints = SafepointTable::new(layout);
    let mut entry_map = StackMap::new(&layout, compiled.body_start());
    for spill in 0..4 {
        entry_map.mark_tagged(layout.registers() + spill)?;
    }
    safepoints.insert(entry_map)?;
    let mut frame: CompiledFrame<Payload> = CompiledFrame::new(safepoints);
    let mut heap = heap()?;
    let baseline = heap.stats().live_cells;
    assert_invariants(&heap);

    // The compiled body reads and writes `i`/`s` by name and may use frame
    // registers for temporaries; the driver supplies both, exactly as the
    // interpreter does at a backedge.
    let mut names: HashMap<u32, f64> = HashMap::new();
    let mut registers = vec![0.0_f64; usize::try_from(body.registers)?];
    for input in compiled.inputs() {
        let Input::Name(name) = input else {
            continue;
        };
        let text = name_text(&program, *name)?;
        if text != "i" && text != "s" {
            return Err(format!("loop body reads unexpected name {text}").into());
        }
        names.insert(*name, 0.0);
    }

    let mut heads: Vec<Option<Head>> = (0..4).map(|_| None).collect();
    let mut moved = 0_u64;

    for iteration in 0..ITERATIONS {
        let spill = usize::try_from(iteration % 4)?;
        let published = heap.mutate(|mut scope| {
            let cell = scope.alloc(iteration)?;
            let mut spills = [None; 4];
            for (index, head) in heads.iter().enumerate() {
                if let Some(head) = head {
                    spills[index] = Some(scope.handle_from_root(&head.root)?);
                }
            }
            spills[spill] = Some(cell);
            let slots = slot_image(&layout, &[], &spills);
            let publication = frame.publish(&mut scope, compiled.body_start(), &slots)?;
            if let Some(slot) = heads.get_mut(spill) {
                *slot = Some(Head {
                    root: scope.root(cell)?,
                    payload: iteration,
                });
            }
            Ok::<_, Box<dyn Error>>(u64::from(publication.roots()))
        })?;
        assert_eq!(
            published,
            u64::try_from(heads.iter().filter(|head| head.is_some()).count())?
        );

        // One compiled iteration of the real loop body.
        let arguments = compiled
            .inputs()
            .iter()
            .map(|input| match input {
                Input::Name(name) => names
                    .get(name)
                    .copied()
                    .map(f64::to_bits)
                    .ok_or_else(|| format!("unbound name {name}")),
                Input::Register(register) => usize::try_from(*register)
                    .ok()
                    .and_then(|register| registers.get(register))
                    .copied()
                    .map(f64::to_bits)
                    .ok_or_else(|| format!("unbound register {register}")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let produced = compiled.run(&arguments)?;
        for output in compiled.outputs() {
            let value = match output {
                Output::Name { value, .. } | Output::Register { value, .. } => value,
                Output::Reference { .. } | Output::Completion(_) => continue,
            };
            let bits = match value {
                ValueRef::Produced(index) => *produced
                    .get(usize::try_from(*index)?)
                    .ok_or("produced value is missing")?,
                ValueRef::Input(index) => *arguments
                    .get(usize::try_from(*index)?)
                    .ok_or("input value is missing")?,
                ValueRef::Number(bits) => *bits,
            };
            match output {
                Output::Name { name, .. } => {
                    names.insert(*name, f64::from_bits(bits));
                }
                Output::Register { reg, .. } => {
                    if let Some(slot) = registers.get_mut(usize::try_from(*reg)?) {
                        *slot = f64::from_bits(bits);
                    }
                }
                Output::Reference { .. } | Output::Completion(_) => {}
            }
        }

        if iteration % 61 == 0 {
            moved += collect_and_count(&mut heap, &heads, Collection::Minor)?;
        }
        if iteration % 611 == 0 {
            moved += collect_and_count(&mut heap, &heads, Collection::Major)?;
        }
        if iteration % 997 == 0 {
            verify_heads(&mut heap, &frame, &heads, layout.registers())?;
        }
        if iteration % 4093 == 0 {
            assert_invariants(&heap);
        }
    }

    // The compiled body drove the loop arithmetic: 10 000 iterations, +2 each.
    for (name, value) in &names {
        match name_text(&program, *name)?.as_str() {
            "i" => assert_eq!(*value, N),
            "s" => assert_eq!(*value, 2.0 * N),
            other => return Err(format!("unexpected loop binding {other}").into()),
        }
    }

    // Every one of the ten thousand payloads is still reachable through the
    // frame's publication: no move lost a reference.
    verify_heads(&mut heap, &frame, &heads, layout.registers())?;
    assert!(moved > 0, "no collection moved a frame root");
    assert_eq!(frame.publications(), ITERATIONS);
    // After one full collection, only the four live heads and their four slot
    // cells remain allocated: every retired payload was reclaimed.
    heap.collect_major()?;
    assert_eq!(
        heap.stats().live_cells,
        baseline + 8,
        "roots={} heads={} moved={moved}",
        frame.live_roots(),
        heads.iter().flatten().count()
    );

    // Deopt: the publication is consumed, and one major collection frees all
    // ten thousand objects plus every slot cell. Zero leaks.
    heap.mutate(|mut scope| {
        let deopt = frame.deopt(&mut scope)?;
        assert_eq!(deopt.pc(), compiled.body_start());
        assert_eq!(deopt.len(), 4);
        Ok::<_, Box<dyn Error>>(())
    })?;
    // The test's own control roots are not part of the frame: drop them, then
    // one collection must return every cell the publication held.
    heads.clear();
    heap.collect_major()?;
    assert_eq!(heap.stats().live_cells, baseline);
    assert_invariants(&heap);
    Ok(())
}

/// Non-moving evidence for loop OSR: compiled iterations run while a heap
/// object stays live in the interpreter frame.
///
/// A moving collection cannot run *inside* this evaluation: `Interp<'gc>` owns
/// the whole `GcScope<'gc>` epoch (crates/ae-js-vm/src/exec.rs, `Interp::scope`)
/// and `GcScope` has no collection entry point, so `collect_minor` is only
/// reachable between epochs. The compiled loop subset also refuses allocation,
/// calls, and property access inside the body, so no allocation happens during
/// a compiled iteration. The test above is the moving half of the same protocol
/// driven across those epoch boundaries.
#[test]
fn osr_loop_runs_compiled_iterations_with_a_live_heap_object() -> Test {
    let mut realm = Realm::with_config(GcConfig {
        reserved_bytes: 256 * CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 4 * CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?;
    realm.set_osr_config(OsrConfig { loop_threshold: 3 });
    realm.set_loop_compiler(Box::new(NumericLoopCompiler));
    let outcome = realm.eval(
        "function f(n) { var o = { v: 7 }; var i = 0, s = 0; \
         while (i < n) { s = s + 1; i = i + 1; } return o.v + ':' + s; } f(10000);",
    )?;
    assert_eq!(outcome.value, "7:10000");
    let report = realm.osr_report();
    assert_eq!(report.loops.len(), 1, "{report:?}");
    assert!(report.deopts.is_empty(), "{report:?}");
    assert!(report.entries >= 9_900, "{report:?}");
    assert!(report.iterations >= 9_900, "{report:?}");
    assert!(report.loops[0].code_bytes > 0, "{report:?}");
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Collection {
    Minor,
    Major,
}

/// Runs one collection and counts how many published slot heads it moved.
fn collect_and_count(
    heap: &mut GcHeap,
    heads: &[Option<Head>],
    collection: Collection,
) -> Result<u64, Box<dyn Error>> {
    let before = head_pointers(heads);
    match collection {
        Collection::Minor => {
            heap.collect_minor()?;
        }
        Collection::Major => {
            heap.collect_major()?;
        }
    }
    let after = head_pointers(heads);
    Ok(before
        .iter()
        .zip(after.iter())
        .filter(|(before, after)| before != after && before.is_some())
        .count()
        .try_into()?)
}

fn head_pointers(heads: &[Option<Head>]) -> Vec<Option<CompressedPtr>> {
    heads
        .iter()
        .map(|head| head.as_ref().and_then(|head| head.root.compressed()))
        .collect()
}

/// Re-reads every published slot and checks the payload and the independent
/// persistent root. A pointer the collector failed to rewrite, or a payload
/// that moved with the wrong object, fails here.
fn verify_heads(
    heap: &mut GcHeap,
    frame: &CompiledFrame<Payload>,
    heads: &[Option<Head>],
    registers: u32,
) -> Result<(), Box<dyn Error>> {
    for (spill, head) in heads.iter().enumerate() {
        let Some(slot_head) = head else {
            continue;
        };
        let slot = registers
            .checked_add(u32::try_from(spill)?)
            .ok_or("spill index overflow")?;
        let expected = slot_head.payload;
        heap.mutate(|scope| {
            let roots = frame.roots(&scope)?;
            let root = roots
                .iter()
                .find(|root| root.slot() == slot)
                .ok_or_else(|| format!("spill {slot} is not published"))?;
            let control = scope.handle_from_root(&slot_head.root)?;
            // The publication and an independent persistent root agree on the
            // object and on where it moved.
            assert_eq!(root.cell().compressed(), control.compressed());
            assert_eq!(payload(&scope, root.cell())?, expected);
            Ok::<_, Box<dyn Error>>(())
        })?;
    }
    Ok(())
}
