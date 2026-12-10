//! Compiled-frame root protocol at the collector boundary.
//!
//! Spec: SPEC.md §9 (compile-time precise rooting, safepoints, write barriers).
//!
//! `ae-jit`'s `safepoint` module publishes one persistent root per live tagged
//! slot of a compiled frame: a `Root<GcField<T>>` one-word cell written through
//! `GcScope::write_field`. This test proves the collector contract that
//! protocol depends on, with a typed payload `T` that owns its own outgoing
//! edge:
//!
//! * the publication is the only reference, so survival proves the collector
//!   traced it;
//! * minor and major collection move the payload, its nested edge, and the slot
//!   cell, and every one of those pointers is rewritten;
//! * a slot that stops being live is unrooted and its payload is reclaimed;
//! * 10 000 typed payloads with chained edges survive every move intact and
//!   are reclaimed after the publication is dropped, with no leak and a clean
//!   invariant audit.

#![allow(unsafe_code)]

use std::collections::HashSet;
use std::error::Error;

use ae_gc::cage::{CAGE_CHUNK_SIZE, CompressedPtr};
use ae_gc::{Gc, GcConfig, GcField, GcHeap, GcScope, PointerUpdater, Root, Trace, Tracer};

type Test = Result<(), Box<dyn Error>>;

#[derive(Debug)]
struct Node {
    id: u64,
    next: GcField<Node>,
}

impl Node {
    fn new(id: u64) -> Self {
        Self {
            id,
            next: GcField::null(),
        }
    }

    fn linked<'gc>(id: u64, next: Gc<'gc, Node>, edges: &ae_gc::GcBarrierToken<'gc>) -> Self {
        Self {
            id,
            next: edges.field(next),
        }
    }
}

// SAFETY: `Node` has exactly one GC edge, `next`, and both traversal methods
// visit exactly that field and nothing else.
unsafe impl Trace for Node {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.next);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.next);
    }
}

fn heap() -> Result<GcHeap, Box<dyn Error>> {
    Ok(GcHeap::with_config(GcConfig {
        reserved_bytes: 512 * CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 4 * CAGE_CHUNK_SIZE,
        tenure_age: 2,
    })?)
}

/// One persistent frame-slot root: a heap cell holding at most one `Node` edge.
fn new_slot(scope: &mut GcScope<'_>) -> Result<Root<GcField<Node>>, Box<dyn Error>> {
    let cell = scope.alloc(GcField::<Node>::null())?;
    Ok(scope.root(cell)?)
}

fn write_slot<'gc>(
    scope: &mut GcScope<'gc>,
    slot: &Root<GcField<Node>>,
    value: Gc<'gc, Node>,
) -> Result<(), Box<dyn Error>> {
    let cell = scope.handle_from_root(slot)?;
    scope.write_field::<GcField<Node>, Node>(cell, |field| field, Some(value))?;
    Ok(())
}

fn read_slot<'gc>(
    scope: &GcScope<'gc>,
    slot: &Root<GcField<Node>>,
) -> Result<Option<Gc<'gc, Node>>, Box<dyn Error>> {
    let cell = scope.handle_from_root(slot)?;
    Ok(scope.read_field::<GcField<Node>, Node>(cell, |field| field)?)
}

/// A node's payload id and its outgoing edge.
type NodeEdge<'gc> = (u64, Option<Gc<'gc, Node>>);

fn payload<'gc>(
    scope: &GcScope<'gc>,
    node: Gc<'gc, Node>,
) -> Result<NodeEdge<'gc>, Box<dyn Error>> {
    let id = scope.get(node)?.id;
    let next = scope.read_field(node, |node| &node.next)?;
    Ok((id, next))
}

fn assert_invariants(heap: &GcHeap) {
    let audit = heap.audit_invariants();
    assert!(audit.is_ok(), "{audit:?}");
}

#[test]
fn frame_slot_root_is_traced_and_rewritten_through_a_move() -> Test {
    let mut heap = heap()?;
    let baseline = heap.stats().live_cells;
    // A frame slot cell, created null and rooted before any value is stored.
    let (slot, head_old, tail_old) = heap.mutate(|mut scope| {
        let slot = new_slot(&mut scope)?;
        let tail = scope.alloc(Node::new(2))?;
        let first = scope.alloc_with(|edges| Node::linked(1, tail, edges))?;
        write_slot(&mut scope, &slot, first)?;
        Ok::<_, Box<dyn Error>>((slot, first.compressed(), tail.compressed()))
    })?;
    // The head node, its tail, and the slot cell: nothing else is live.
    assert_eq!(heap.stats().live_cells, baseline + 3);

    // Two scavenges move the head and the tail; the slot cell moves with them.
    heap.collect_minor()?;
    heap.collect_minor()?;
    heap.mutate(|scope| {
        let current = read_slot(&scope, &slot)?.ok_or("frame slot was lost in the move")?;
        let (id, next) = payload(&scope, current)?;
        assert_eq!(id, 1);
        let tail = next.ok_or("nested edge was lost in the move")?;
        assert_eq!(payload(&scope, tail)?.0, 2);
        assert_ne!(current.compressed(), head_old);
        Ok::<_, Box<dyn Error>>(())
    })?;
    assert!(
        heap.read_cell::<Node>(CompressedPtr::from_raw(head_old.raw()))
            .is_err()
    );
    assert!(
        heap.read_cell::<Node>(CompressedPtr::from_raw(tail_old.raw()))
            .is_err()
    );

    // A major collection may evacuate the same objects again; the publication
    // and the nested edge follow either way.
    heap.collect_major()?;
    let (head_after, tail_after) = heap.mutate(|scope| {
        let current = read_slot(&scope, &slot)?.ok_or("frame slot was lost in the major move")?;
        let (id, next) = payload(&scope, current)?;
        assert_eq!(id, 1);
        let tail = next.ok_or("nested edge was lost in the major move")?;
        assert_eq!(payload(&scope, tail)?.0, 2);
        Ok::<_, Box<dyn Error>>((current.compressed(), tail.compressed()))
    })?;
    assert_invariants(&heap);

    // Dropping the frame slot unroots the whole chain, and one collection
    // returns every cell: no leak, no dangling slot.
    drop(slot);
    heap.collect_major()?;
    assert_eq!(heap.stats().live_cells, baseline);
    assert!(
        heap.read_cell::<Node>(CompressedPtr::from_raw(head_after.raw()))
            .is_err()
    );
    assert!(
        heap.read_cell::<Node>(CompressedPtr::from_raw(tail_after.raw()))
            .is_err()
    );
    assert_invariants(&heap);
    Ok(())
}

#[test]
fn clearing_one_slot_keeps_the_other_slots_live() -> Test {
    let mut heap = heap()?;
    let baseline = heap.stats().live_cells;
    let (kept, cleared, two) = heap.mutate(|mut scope| {
        let kept = new_slot(&mut scope)?;
        let cleared = new_slot(&mut scope)?;
        let one = scope.alloc(Node::new(10))?;
        let two = scope.alloc(Node::new(20))?;
        write_slot(&mut scope, &kept, one)?;
        write_slot(&mut scope, &cleared, two)?;
        Ok::<_, Box<dyn Error>>((kept, cleared, two.compressed()))
    })?;
    // The second slot stops being live at the next safepoint.
    drop(cleared);
    heap.collect_minor()?;
    heap.collect_major()?;
    heap.mutate(|scope| {
        let node = read_slot(&scope, &kept)?.ok_or("the live slot was lost")?;
        assert_eq!(payload(&scope, node)?.0, 10);
        Ok::<_, Box<dyn Error>>(())
    })?;
    assert!(
        heap.read_cell::<Node>(CompressedPtr::from_raw(two.raw()))
            .is_err()
    );
    assert_eq!(heap.stats().live_cells, baseline + 2);
    drop(kept);
    heap.collect_major()?;
    assert_eq!(heap.stats().live_cells, baseline);
    assert_invariants(&heap);
    Ok(())
}

/// One slot's chain: its root, how many nodes it holds, and the head's id.
struct Chain {
    slot: Root<GcField<Node>>,
    length: u64,
    head: u64,
}

#[test]
fn typed_allocation_stress_keeps_every_chain_intact() -> Test {
    const ITERATIONS: u64 = 10_000;
    const SLOTS: usize = 4;
    let mut heap = heap()?;
    let baseline = heap.stats().live_cells;

    let mut chains: Vec<Chain> = Vec::new();
    heap.mutate(|mut scope| {
        for _ in 0..SLOTS {
            chains.push(Chain {
                slot: new_slot(&mut scope)?,
                length: 0,
                head: 0,
            });
        }
        Ok::<_, Box<dyn Error>>(())
    })?;

    let mut moved = 0_u64;
    for iteration in 0..ITERATIONS {
        let index = usize::try_from(iteration % u64::try_from(SLOTS)?)?;
        heap.mutate(|mut scope| {
            let chain = chains.get_mut(index).ok_or("missing chain")?;
            let previous = read_slot(&scope, &chain.slot)?;
            let node = match previous {
                Some(next) => scope.alloc_with(|edges| Node::linked(iteration, next, edges))?,
                None => scope.alloc(Node::new(iteration))?,
            };
            write_slot(&mut scope, &chain.slot, node)?;
            chain.length = chain.length.saturating_add(1);
            chain.head = iteration;
            Ok::<_, Box<dyn Error>>(())
        })?;

        if iteration % 61 == 0 {
            moved += collect(&mut heap, &chains, false)?;
        }
        if iteration % 611 == 0 {
            moved += collect(&mut heap, &chains, true)?;
        }
        if iteration % 499 == 0 {
            verify(&mut heap, &chains)?;
        }
        if iteration % 4093 == 0 {
            assert_invariants(&heap);
        }
    }

    assert!(moved > 0, "no collection moved a frame slot root");
    verify(&mut heap, &chains)?;
    heap.collect_major()?;
    assert_eq!(
        heap.stats().live_cells,
        baseline + usize::try_from(ITERATIONS)? + SLOTS
    );
    assert_invariants(&heap);

    drop(chains);
    heap.collect_major()?;
    assert_eq!(heap.stats().live_cells, baseline);
    assert_invariants(&heap);
    Ok(())
}

fn collect(heap: &mut GcHeap, chains: &[Chain], major: bool) -> Result<u64, Box<dyn Error>> {
    let before = pointers(chains);
    if major {
        heap.collect_major()?;
    } else {
        heap.collect_minor()?;
    }
    let after = pointers(chains);
    Ok(before
        .iter()
        .zip(after.iter())
        .filter(|(before, after)| before != after && before.is_some())
        .count()
        .try_into()?)
}

fn pointers(chains: &[Chain]) -> Vec<Option<CompressedPtr>> {
    chains.iter().map(|chain| chain.slot.compressed()).collect()
}

/// Walks every chain from its published head, checking identity, length, and
/// that no address repeats.
fn verify(heap: &mut GcHeap, chains: &[Chain]) -> Result<(), Box<dyn Error>> {
    for (index, chain) in chains.iter().enumerate() {
        if chain.length == 0 {
            continue;
        }
        let step = u64::try_from(index)?;
        let expected = chain.length;
        let chain_head = chain.head;
        heap.mutate(|scope| {
            let mut node = read_slot(&scope, &chain.slot)?.ok_or("chain head is null")?;
            assert_eq!(payload(&scope, node)?.0, chain_head, "slot {index} head");
            let mut seen = HashSet::new();
            let mut walked = 0_u64;
            loop {
                if !seen.insert(node.compressed()) {
                    return Err("chain cycle".into());
                }
                let (id, edge) = payload(&scope, node)?;
                assert_eq!(id % 4, step, "slot {index} node id");
                walked += 1;
                if walked > 10_001 {
                    return Err("chain longer than the allocation count".into());
                }
                match edge {
                    Some(next) => node = next,
                    None => break,
                }
            }
            assert_eq!(walked, expected, "slot {index} chain length");
            Ok::<_, Box<dyn Error>>(())
        })?;
    }
    Ok(())
}
