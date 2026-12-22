//! The remembered set has to name every old-space cell that points into the nursery.
//!
//! Spec: SPEC.md §9 (bump nursery, copying scavenger, forwarding, remembered sets).
#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::{Mutex, PoisonError};

use ae_gc::{
    Gc, GcBarrierToken, GcConfig, GcError, GcField, GcHeap, GcScope, InvariantViolation,
    PointerUpdater, Root, Trace, Tracer,
};

/// Edges of one [`Table`].
const SLOTS: usize = 4;

type TestResult = Result<(), Box<dyn Error>>;

/// Medium cell, so it is born in old space.
#[derive(Debug)]
struct Table {
    edges: [GcField<Leaf>; SLOTS],
    note: u64,
    _padding: [u64; 520],
}

impl Table {
    fn new() -> Self {
        Self {
            edges: std::array::from_fn(|_| GcField::null()),
            note: 0,
            _padding: [0; 520],
        }
    }
}

// SAFETY: `edges` holds every GcField of the type.
unsafe impl Trace for Table {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        for edge in &self.edges {
            tracer.mark_field(edge);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        for edge in &mut self.edges {
            updater.update_field(edge);
        }
    }

    const BARRIERED_EDGES: bool = true;
}

/// Small cell, so it is born in the nursery and has to be tenured.
#[derive(Debug)]
struct Leaf {
    value: u64,
    next: GcField<Leaf>,
}

impl Leaf {
    const fn new(value: u64) -> Self {
        Self {
            value,
            next: GcField::null(),
        }
    }
}

// SAFETY: `next` is the only GcField of the type.
unsafe impl Trace for Leaf {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.next);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(&mut self.next);
    }

    const BARRIERED_EDGES: bool = true;
}

/// Promises barriered edges, then keeps one behind a lock. Exists to prove the check notices.
#[derive(Debug)]
struct FalsePromise {
    edge: Mutex<GcField<Leaf>>,
    _padding: [u64; 520],
}

impl FalsePromise {
    fn new(edge: GcField<Leaf>) -> Self {
        Self {
            edge: Mutex::new(edge),
            _padding: [0; 520],
        }
    }

    fn swap(&self, edge: GcField<Leaf>) -> GcField<Leaf> {
        std::mem::replace(
            &mut *self.edge.lock().unwrap_or_else(PoisonError::into_inner),
            edge,
        )
    }
}

// SAFETY: traces and updates the only GcField. `BARRIERED_EDGES` is deliberately wrong; the tests
// using this type only run collections that verification stops before any cell moves.
unsafe impl Trace for FalsePromise {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(&self.edge.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(self.edge.get_mut().unwrap_or_else(PoisonError::into_inner));
    }

    const BARRIERED_EDGES: bool = true;
}

fn test_heap() -> Result<GcHeap, GcError> {
    let mut heap = GcHeap::with_config(GcConfig {
        reserved_bytes: 64 * 1024 * 1024,
        nursery_semi_space_bytes: 256 * 1024,
        tenure_age: 2,
    })?;
    heap.set_remembered_set_verification(true);
    Ok(heap)
}

fn audit(heap: &GcHeap) -> Result<(), InvariantViolation> {
    heap.audit_invariants()
        .map_err(|violations| InvariantViolation::new(format!("audit violations: {violations:?}")))
}

fn table_values(heap: &mut GcHeap, root: &Root<Table>) -> Result<Vec<Option<u64>>, GcError> {
    heap.mutate(|scope| {
        let table = scope.get(scope.handle_from_root(root)?)?;
        table
            .edges
            .iter()
            .map(|edge| match scope.resolve_field(edge)? {
                Some(leaf) => Ok(Some(scope.get(leaf)?.value)),
                None => Ok(None),
            })
            .collect()
    })
}

/// Every call that hands out `&mut` to an old cell keeps the young cell stored through it alive.
#[test]
fn each_mutation_entry_point_remembers_an_old_owner() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| {
        let table = scope.alloc(Table::new())?;
        scope.root(table)
    })?;
    assert_eq!(heap.collect_minor()?.remembered_owners, 0);

    let store_cell = |heap: &mut GcHeap, value: u64| {
        heap.mutate(|mut scope| -> Result<(), GcError> {
            let table = scope.handle_from_root(&root)?;
            let leaf = scope.alloc(Leaf::new(value))?;
            scope.mutate_cell(table, |cell, edges| {
                cell.edges[0] = edges.field(leaf);
            })
        })
    };
    let store_field = |heap: &mut GcHeap, value: u64| {
        heap.mutate(|mut scope| -> Result<(), GcError> {
            let table = scope.handle_from_root(&root)?;
            let leaf = scope.alloc(Leaf::new(value))?;
            scope.mutate_cell_field(
                table,
                |cell| &cell.edges[0],
                |cell, edges| {
                    cell.edges[0] = edges.field(leaf);
                },
            )
        })
    };
    for (round, store) in [&store_cell as &dyn Fn(&mut GcHeap, u64) -> _, &store_field]
        .into_iter()
        .enumerate()
    {
        let value = round as u64 + 1;
        store(&mut heap, value)?;
        // First scavenge copies the leaf inside the nursery, so the owner has to stay remembered;
        // the second tenures it, so the owner has to leave.
        assert_eq!(heap.collect_minor()?.remembered_owners, 1);
        assert_eq!(heap.collect_minor()?.remembered_owners, 0);
        assert_eq!(
            table_values(&mut heap, &root)?,
            [Some(value), None, None, None]
        );
        audit(&heap)?;
    }
    Ok(())
}

/// A payload-only transaction must still be covered: its closure holds the same `&mut`.
#[test]
fn payload_transaction_that_moves_a_young_edge_is_covered() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| {
        let table = scope.alloc(Table::new())?;
        scope.root(table)
    })?;
    heap.collect_minor()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let table = scope.handle_from_root(&root)?;
        let leaf = scope.alloc(Leaf::new(9))?;
        let mut minted = None;
        let donor = scope.alloc(Leaf::new(0))?;
        scope.mutate_cell(donor, |_, edges| minted = Some(edges.field(leaf)))?;
        scope.mutate_cell_payload(table, |cell| {
            cell.note = 1;
            if let Some(edge) = minted.take() {
                cell.edges[1] = edge;
            }
        })
    })?;
    heap.collect_minor()?;
    assert_eq!(table_values(&mut heap, &root)?, [None, Some(9), None, None]);
    audit(&heap)?;
    Ok(())
}

/// A tenured cell that still points at a younger survivor is remembered by the scavenge itself.
#[test]
fn promoted_owner_of_a_younger_survivor_stays_remembered() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| {
        let elder = scope.alloc(Leaf::new(1))?;
        scope.root(elder)
    })?;
    heap.collect_minor()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let elder = scope.handle_from_root(&root)?;
        let younger = scope.alloc(Leaf::new(2))?;
        scope.write_field(elder, |leaf| &leaf.next, Some(younger))
    })?;
    let stats = heap.collect_minor()?;
    assert_eq!((stats.objects_promoted, stats.survivors_copied), (1, 1));
    assert_eq!(stats.remembered_owners, 1);
    assert_eq!(heap.collect_minor()?.remembered_owners, 0);
    heap.mutate(|scope| -> Result<(), GcError> {
        let elder = scope.handle_from_root(&root)?;
        let younger = scope
            .read_field(elder, |leaf| &leaf.next)?
            .ok_or(GcError::InvalidConfiguration("younger leaf was lost"))?;
        assert_eq!(scope.get(younger)?.value, 2);
        Ok(())
    })?;
    audit(&heap)?;
    Ok(())
}

/// Reads of old space stop: an untouched old cell does not come back into the set.
#[test]
fn untouched_old_owners_are_not_remembered() -> TestResult {
    let mut heap = test_heap()?;
    let _roots = heap.mutate(|mut scope| {
        (0..64)
            .map(|_| {
                let table = scope.alloc(Table::new())?;
                scope.root(table)
            })
            .collect::<Result<Vec<_>, GcError>>()
    })?;
    for _ in 0..3 {
        assert_eq!(heap.collect_minor()?.remembered_owners, 0);
    }
    audit(&heap)?;
    Ok(())
}

/// Moves an edge into an old cell without any barrier and expects both checks to name it.
#[test]
fn missed_barrier_is_reported_before_anything_moves() -> TestResult {
    let mut heap = test_heap()?;
    let root = heap.mutate(|mut scope| {
        let owner = scope.alloc(FalsePromise::new(GcField::null()))?;
        scope.root(owner)
    })?;
    heap.collect_minor()?;
    heap.mutate(|mut scope| -> Result<(), GcError> {
        let leaf = scope.alloc(Leaf::new(5))?;
        let donor = scope.alloc(Leaf::new(0))?;
        let mut minted = None;
        scope.mutate_cell(donor, |_, edges: &GcBarrierToken<'_>| {
            minted = Some(edges.field(leaf));
        })?;
        let owner: Gc<'_, FalsePromise> = scope.handle_from_root(&root)?;
        if let Some(edge) = minted {
            scope.get(owner)?.swap(edge);
        }
        Ok(())
    })?;

    let owner = root
        .compressed()
        .ok_or(GcError::InvalidConfiguration("owner root was lost"))?;
    let live_before = heap.stats().live_cells;
    assert!(audit(&heap).is_err(), "the audit must report the edge");
    assert!(matches!(
        heap.collect_minor(),
        Err(GcError::MissedWriteBarrier(reported)) if reported == owner
    ));
    assert_eq!(heap.stats().live_cells, live_before);

    // Undo the bad store so the heap can be torn down through ordinary collections.
    heap.mutate(|scope| -> Result<(), GcError> {
        scope
            .get(scope.handle_from_root(&root)?)?
            .swap(GcField::null());
        Ok(())
    })?;
    heap.collect_minor()?;
    audit(&heap)?;
    Ok(())
}

/// Deterministic generator (xorshift64*), so a failure replays exactly.
struct Sequence(u64);

impl Sequence {
    const fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let word = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33;
        (word % bound as u64) as usize
    }
}

fn store<'gc>(
    mut scope: GcScope<'gc>,
    root: &Root<Table>,
    slot: usize,
    value: u64,
    through_field: bool,
) -> Result<(), GcError> {
    let owner = scope.handle_from_root(root)?;
    let leaf = scope.alloc(Leaf::new(value))?;
    let write = |cell: &mut Table, edges: &GcBarrierToken<'gc>| {
        cell.edges[slot] = edges.field(leaf);
    };
    if through_field {
        scope.mutate_cell_field(owner, |cell| &cell.edges[slot], write)
    } else {
        scope.mutate_cell(owner, write)
    }
}

/// Runs random stores, minor and major collections against a plain-Rust copy of the graph, with
/// the exhaustive check on for every scavenge.
#[test]
fn random_mutator_agrees_with_a_shadow_copy() -> TestResult {
    const TABLES: usize = 12;
    for seed in 1..=6u64 {
        let mut random = Sequence(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut heap = test_heap()?;
        let mut shadow = vec![vec![None::<u64>; SLOTS]; TABLES];
        let mut roots = heap.mutate(|mut scope| {
            (0..TABLES)
                .map(|_| {
                    let table = scope.alloc(Table::new())?;
                    scope.root(table)
                })
                .collect::<Result<Vec<_>, GcError>>()
        })?;
        for step in 0..1_500u64 {
            let table = random.below(TABLES);
            let slot = random.below(SLOTS);
            let (Some(root), Some(model)) = (roots.get(table), shadow.get_mut(table)) else {
                return Err("table index out of range".into());
            };
            match random.below(20) {
                0..=8 => {
                    let through_field = random.below(2) == 0;
                    heap.mutate(|scope| store(scope, root, slot, step, through_field))?;
                    if let Some(entry) = model.get_mut(slot) {
                        *entry = Some(step);
                    }
                }
                9..=11 => {
                    heap.mutate(|mut scope| -> Result<(), GcError> {
                        let owner = scope.handle_from_root(root)?;
                        scope.mutate_cell(owner, |cell, _| {
                            cell.edges[slot] = GcField::null();
                        })
                    })?;
                    if let Some(entry) = model.get_mut(slot) {
                        *entry = None;
                    }
                }
                // Replace the whole table, which leaves a dead old owner behind.
                12 => {
                    let fresh = heap.mutate(|mut scope| {
                        let cell = scope.alloc(Table::new())?;
                        scope.root(cell)
                    })?;
                    model.fill(None);
                    if let Some(root) = roots.get_mut(table) {
                        *root = fresh;
                    }
                }
                13..=18 => {
                    heap.collect_minor()?;
                }
                _ => {
                    heap.collect_major()?;
                }
            }
            if step % 50 == 0 {
                audit(&heap)?;
            }
        }
        for (root, model) in roots.iter().zip(&shadow) {
            assert_eq!(&table_values(&mut heap, root)?, model, "seed {seed}");
        }
        let distinct: BTreeSet<u64> = shadow.iter().flatten().flatten().copied().collect();
        assert!(!distinct.is_empty());
    }
    Ok(())
}
