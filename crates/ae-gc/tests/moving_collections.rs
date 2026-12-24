#![forbid(unsafe_code)]

//! Every collection step that moves cells rewrites the stack's roots.
//!
//! A scavenge may run inside a mutation scope; it moves young cells and rewrites the
//! roots it is handed. Old-space compaction moves cells only between scopes.
//!
//! The graph uses the built-in `Trace` types: a `u64` leaf, a link to a leaf, and a
//! link to a link.
//!
//! Spec: SPEC.md §9 (precise rooting at safepoints, opportunistic evacuation).

use std::error::Error;

use ae_gc::cage::CompressedPtr;
use ae_gc::{Gc, GcConfig, GcError, GcField, GcHeap, GcScope, Root};

type TestResult = Result<(), Box<dyn Error>>;
type Link = GcField<u64>;
type Chain = GcField<Link>;

fn heap() -> Result<GcHeap, GcError> {
    GcHeap::with_config(GcConfig {
        reserved_bytes: 256 << 20,
        nursery_semi_space_bytes: 1 << 20,
        tenure_age: 1,
    })
}

fn link<'gc>(scope: &mut GcScope<'gc>, leaf: Gc<'gc, u64>) -> Result<Gc<'gc, Link>, GcError> {
    scope.alloc_with(|edges| edges.field(leaf))
}

fn leaf_of<'gc>(scope: &GcScope<'gc>, link: Gc<'gc, Link>) -> Result<u64, GcError> {
    let leaf = scope
        .resolve_field(scope.get(link)?)?
        .ok_or(GcError::InvalidPointer(link.compressed()))?;
    scope.get(leaf).copied()
}

/// Roots `count` links, numbered in order, and tenures them.
fn tenured_links(heap: &mut GcHeap, count: u64) -> Result<Vec<Root<Link>>, GcError> {
    let roots = heap.mutate(|mut scope| {
        (0..count)
            .map(|value| {
                let leaf = scope.alloc(value)?;
                let link = link(&mut scope, leaf)?;
                scope.root(link)
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    heap.collect_minor()?;
    heap.collect_minor()?;
    Ok(roots)
}

fn remark(heap: &mut GcHeap) -> Result<(), GcError> {
    heap.begin_major_collection_incremental()?;
    heap.process_main_thread_marking()?;
    heap.finish_major_remark()?;
    Ok(())
}

/// Old space thinned to one link in 64, marked and remarked, not yet swept: the sweep
/// has a sparse block to compact. The links kept read `0, 64, 128, ...`.
fn sparse_heap_before_sweep() -> Result<(GcHeap, Vec<Root<Link>>), GcError> {
    let mut heap = heap()?;
    let mut roots = tenured_links(&mut heap, 8_192)?;
    let mut index = 0_u64;
    roots.retain(|_| {
        let kept = index.is_multiple_of(64);
        index += 1;
        kept
    });
    remark(&mut heap)?;
    Ok((heap, roots))
}

/// Runs a scavenge inside a scope that holds every link by address only.
fn scavenge_holding(heap: &mut GcHeap, roots: &[Root<Link>]) -> Result<(), GcError> {
    heap.mutate(|mut scope| {
        let mut stack = roots
            .iter()
            .map(|root| Ok(scope.handle_from_root(root)?.compressed()))
            .collect::<Result<Vec<_>, GcError>>()?;
        scope.collect_minor_with_stack_roots(&mut stack)?;
        for (slot, value) in stack.iter().zip((0_u64..).step_by(64)) {
            let link = scope.handle_from_live::<Link>(*slot)?;
            assert_eq!(leaf_of(&scope, link)?, value);
        }
        Ok(())
    })
}

#[test]
fn a_scavenge_in_a_scope_keeps_stack_roots_valid_and_compaction_follows() -> TestResult {
    let (mut heap, roots) = sparse_heap_before_sweep()?;
    assert!(heap.is_major_sweep_pending());
    scavenge_holding(&mut heap, &roots)?;

    // The scope has ended: the chosen block is compacted now.
    let before: Vec<_> = roots.iter().map(Root::compressed).collect();
    let (finished, stats) = heap.sweep_major_step(usize::MAX)?;
    assert!(finished && stats.evacuated_objects > 0, "{stats:?}");
    assert_ne!(
        before,
        roots.iter().map(Root::compressed).collect::<Vec<_>>()
    );
    heap.mutate(|scope| {
        for (root, value) in roots.iter().zip((0_u64..).step_by(64)) {
            let link = scope.handle_from_root(root)?;
            assert_eq!(leaf_of(&scope, link)?, value);
        }
        Ok::<_, GcError>(())
    })?;
    heap.audit_invariants()
        .map_err(|violations| format!("{violations:?}"))?;
    Ok(())
}

/// A sweep a scope finished is no longer pending, so a host's pacing does not count it
/// twice; its compaction is reported and run on its own.
#[test]
fn a_sweep_finished_in_a_scope_leaves_only_compaction_pending() -> TestResult {
    let (mut heap, roots) = sparse_heap_before_sweep()?;
    scavenge_holding(&mut heap, &roots)?;
    assert!(!heap.is_major_sweep_pending());
    assert!(heap.is_compaction_pending());
    let stats = heap.compact_old_space()?;
    assert!(stats.evacuated_objects > 0, "{stats:?}");
    assert!(!heap.is_compaction_pending());
    Ok(())
}

/// What the heap must hold: every chain names a link and every link a leaf value.
#[derive(Default)]
struct Model {
    links: Vec<u64>,
    chains: Vec<usize>,
}

struct World {
    heap: GcHeap,
    model: Model,
    link_roots: Vec<(Root<Link>, usize)>,
    chain_roots: Vec<(Root<Chain>, usize)>,
    next_value: u64,
    state: u64,
    scavenges_with_sweep_pending: u32,
    stack_only_links_checked: u32,
}

impl World {
    fn new(seed: u64) -> Result<Self, GcError> {
        Ok(Self {
            heap: heap()?,
            model: Model::default(),
            link_roots: Vec::new(),
            chain_roots: Vec::new(),
            next_value: 0,
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            scavenges_with_sweep_pending: 0,
            stack_only_links_checked: 0,
        })
    }

    /// xorshift64.
    fn below(&mut self, bound: usize) -> usize {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        usize::try_from(self.state % bound.max(1) as u64).unwrap_or(0)
    }

    fn value(&mut self) -> u64 {
        self.next_value += 1;
        self.next_value
    }

    /// Allocates links and chains, rooting only some of them.
    fn grow(&mut self, count: usize) -> Result<(), GcError> {
        let plan: Vec<(u64, usize)> = (0..count).map(|_| (self.value(), self.below(8))).collect();
        let Self {
            heap,
            model,
            link_roots,
            chain_roots,
            ..
        } = self;
        heap.mutate(|mut scope| {
            for (value, keep) in plan {
                let leaf = scope.alloc(value)?;
                let held = link(&mut scope, leaf)?;
                if keep == 0 {
                    link_roots.push((scope.root(held)?, model.links.len()));
                    model.links.push(value);
                } else if keep == 1 {
                    let chain: Gc<'_, Chain> = scope.alloc_with(|edges| edges.field(held))?;
                    chain_roots.push((scope.root(chain)?, model.chains.len()));
                    model.chains.push(model.links.len());
                    model.links.push(value);
                }
            }
            Ok(())
        })
    }

    /// Drops most roots at once, which leaves old blocks sparse.
    fn thin(&mut self) {
        let keep = 2 + self.below(30);
        let mut seen = 0;
        let mut one_in_keep = || {
            seen += 1;
            usize::is_multiple_of(seen, keep)
        };
        self.link_roots.retain(|_| one_in_keep());
        self.chain_roots.retain(|_| one_in_keep());
    }

    /// Stores new leaves into old links and repoints chains at other links.
    fn rewrite(&mut self) -> Result<(), GcError> {
        for _ in 0..16 {
            if !self.link_roots.is_empty() {
                let picked = self.below(self.link_roots.len());
                let value = self.value();
                let (root, id) = &self.link_roots[picked];
                self.heap.mutate(|mut scope| {
                    let held = scope.handle_from_root(root)?;
                    let leaf = scope.alloc(value)?;
                    scope.write_field(held, |field| field, Some(leaf))
                })?;
                self.model.links[*id] = value;
            }
            if !self.link_roots.is_empty() && !self.chain_roots.is_empty() {
                let from = self.below(self.chain_roots.len());
                let to = self.below(self.link_roots.len());
                let (chain, chain_id) = &self.chain_roots[from];
                let chain_id = *chain_id;
                let (held, link_id) = &self.link_roots[to];
                self.heap.mutate(|mut scope| {
                    let chain = scope.handle_from_root(chain)?;
                    let held = scope.handle_from_root(held)?;
                    scope.write_field(chain, |field| field, Some(held))
                })?;
                self.model.chains[chain_id] = *link_id;
            }
        }
        Ok(())
    }

    /// A scavenge inside a scope that holds links the way an interpreter stack does:
    /// by address, some of them reached only through a chain, some by nothing else.
    fn scavenge_in_scope(&mut self) -> Result<(), GcError> {
        let pending = self.heap.is_major_sweep_pending();
        let mut picks = Vec::new();
        for _ in 0..24 {
            if !self.chain_roots.is_empty() {
                picks.push(self.below(self.chain_roots.len()));
            }
        }
        let fresh = self.value();
        let Self {
            heap,
            model,
            chain_roots,
            ..
        } = self;
        heap.mutate(|mut scope| {
            let mut stack: Vec<CompressedPtr> = Vec::new();
            let mut expected = Vec::new();
            for &picked in &picks {
                let (root, id) = &chain_roots[picked];
                let chain = scope.handle_from_root(root)?;
                let held = scope
                    .resolve_field(scope.get(chain)?)?
                    .ok_or(GcError::InvalidPointer(chain.compressed()))?;
                stack.push(held.compressed());
                expected.push(model.links[model.chains[*id]]);
            }
            let leaf = scope.alloc(fresh)?;
            stack.push(link(&mut scope, leaf)?.compressed());
            expected.push(fresh);
            scope.collect_minor_with_stack_roots(&mut stack)?;
            for (slot, value) in stack.iter().zip(expected) {
                let held = scope.handle_from_live::<Link>(*slot)?;
                assert_eq!(leaf_of(&scope, held)?, value, "stack root {slot:?}");
            }
            Ok::<_, GcError>(())
        })?;
        self.stack_only_links_checked += 1;
        self.scavenges_with_sweep_pending += u32::from(pending);
        Ok(())
    }

    fn collector_step(&mut self) -> Result<(), GcError> {
        match self.below(8) {
            0 => {
                self.heap.collect_minor()?;
            }
            1 | 2 if !self.heap.is_marking_active() => {
                self.heap.begin_major_collection_incremental()?;
            }
            3 if self.heap.is_marking_active() => {
                let budget = self.below(512);
                self.heap.process_main_thread_marking_budget(budget)?;
            }
            4 | 5 if self.heap.is_marking_active() => {
                self.heap.process_main_thread_marking()?;
                self.heap.finish_major_remark()?;
            }
            6 => {
                let budget = self.below(2_000);
                self.heap.sweep_major_step(budget)?;
            }
            _ => self.scavenge_in_scope()?,
        }
        Ok(())
    }

    /// Every rooted object still reads what the model says.
    fn check(&mut self) -> Result<(), GcError> {
        let Self {
            heap,
            model,
            link_roots,
            chain_roots,
            ..
        } = self;
        heap.mutate(|scope| {
            for (root, id) in link_roots.iter() {
                let held = scope.handle_from_root(root)?;
                assert_eq!(leaf_of(&scope, held)?, model.links[*id], "link {id}");
            }
            for (root, id) in chain_roots.iter() {
                let chain = scope.handle_from_root(root)?;
                let held = scope
                    .resolve_field(scope.get(chain)?)?
                    .ok_or(GcError::InvalidPointer(chain.compressed()))?;
                assert_eq!(
                    leaf_of(&scope, held)?,
                    model.links[model.chains[*id]],
                    "chain {id}"
                );
            }
            Ok(())
        })
    }
}

#[test]
fn randomized_graph_changes_keep_every_root_valid() -> TestResult {
    let mut compacted = 0;
    let mut pending = 0;
    for seed in 1..=48 {
        let mut world = World::new(seed)?;
        world.grow(4_000)?;
        for round in 0..300 {
            match world.below(16) {
                0 => world.grow(600)?,
                1 => world.thin(),
                2 => world.rewrite()?,
                _ => world.collector_step()?,
            }
            if round % 10 == 0 {
                world.check()?;
            }
        }
        world.check()?;
        compacted += world.heap.stats().immix_evacuated_blocks_total;
        pending += world.scavenges_with_sweep_pending;
        assert!(world.stack_only_links_checked > 0, "seed {seed}");
    }
    // The seeds must reach the two cases the test is about.
    assert!(compacted > 0, "no block was ever compacted");
    assert!(pending > 0, "no scavenge ran with a sweep pending");
    Ok(())
}
