//! Linear-time ordered NFA for patterns without backreferences.
//!
//! Spec: ECMA-262 §22.2.2 (pattern matching is leftmost-first, with greedy
//! quantifiers tried before their shorter alternatives, and capture state
//! flowing through `RepeatMatcher` and assertions). The compiled program is
//! simulated with a prioritized Thompson/Pike VM: at each input position a
//! deduplicated ordered thread list performs epsilon closure in DFS priority
//! order, and only the highest-priority thread per program counter survives.
//! Each input position is processed once, so matching is `O(input * states)`
//! with no backtracking; an accept stops lower-priority threads in its closure
//! while higher-priority threads that were queued before it may still improve
//! the match, preserving leftmost-first greedy semantics.
//!
//! Captures are copy-on-write shared slot vectors; patterns without capturing
//! groups reuse one empty template and never allocate per character. Lookaround
//! assertions run the same anchored VM recursively in their own direction.
//!
//! Quantifiers wider than [`UNROLL_LIMIT`] copies or with nullable bodies that
//! need empty-iteration counting are declined (`None`) so the caller can run
//! the explicit-stack backtracker instead of expanding the automaton into an
//! input-independent blow-up.

use std::rc::Rc;

use crate::ast::{Anchor, Kind, Node, capture_range, nullable};
use crate::class::ClassMatcher;
use crate::text::{self, anchor_matches, prev_atom, read_atom};
use crate::{Flags, Match, RegexError, check_stack, flags_with_mods, initial_mods};

/// Copies of a quantifier body the NFA is willing to unroll. Wider bodies
/// decline to the backtracker, which counts repetitions without cloning states.
const UNROLL_LIMIT: u32 = 16;

type Saves = Rc<Vec<Option<usize>>>;

#[derive(Debug, Clone)]
enum Pred {
    Char(u32),
    Dot,
    Class(ClassMatcher),
}

#[derive(Debug, Clone)]
enum State {
    Accept,
    Jump(u32),
    Split(Vec<u32>),
    Consume {
        pred: Pred,
        next: u32,
        /// Effective inline `i`/`m`/`s` bits at this state — regexp modifiers
        /// scope those flags per-instruction.
        mods: u8,
    },
    Save {
        slot: u16,
        next: u32,
    },
    /// Clears the capture slots of a quantifier body before an iteration.
    /// Spec: ECMA-262 §22.2.2.3 RepeatMatcher step 4.
    ClearCaps {
        /// First capture index, 1-based.
        low: u16,
        /// Last capture index, inclusive.
        high: u16,
        next: u32,
    },
    Anchor {
        kind: Anchor,
        next: u32,
        mods: u8,
    },
    Look {
        ahead: bool,
        positive: bool,
        sub: u32,
        next: u32,
    },
}

#[derive(Debug, Clone, Copy)]
enum Out {
    Next(u32),
    Split(u32, usize),
}

struct Frag {
    start: u32,
    outs: Vec<Out>,
}

struct Compiler {
    states: Vec<State>,
    flags: Flags,
    /// Effective inline `i`/`m`/`s` bits at the emission point — adjusted
    /// by `(?ims:…)` modifier groups.
    mods: u8,
    backward: bool,
    swap_caps: bool,
}

/// Compiled linear automaton.
#[derive(Debug, Clone)]
pub(crate) struct Nfa {
    states: Vec<State>,
    start: u32,
    flags: Flags,
    slots: usize,
    empty_saves: Saves,
}

#[derive(Debug, Clone)]
struct Thread {
    pc: u32,
    start: usize,
    saves: Saves,
}

struct Capture {
    start: usize,
    end: usize,
    saves: Saves,
}

struct Budget {
    steps: u64,
    limit: u64,
}

impl Budget {
    fn tick(&mut self) -> Result<(), RegexError> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.limit {
            return Err(RegexError {
                message: "linear automaton exceeded its step bound".to_owned(),
                offset: None,
            });
        }
        Ok(())
    }
}

impl Nfa {
    pub(crate) fn compile(node: &Node, flags: Flags, groups: u16) -> Option<Self> {
        let mut compiler = Compiler {
            states: Vec::new(),
            flags,
            mods: initial_mods(flags),
            backward: false,
            swap_caps: false,
        };
        let body = compiler.node(node)?;
        let save0 = compiler.add(State::Save {
            slot: 0,
            next: u32::MAX,
        });
        let save1 = compiler.add(State::Save {
            slot: 1,
            next: u32::MAX,
        });
        let accept = compiler.add(State::Accept);
        compiler.set_next(save0, body.start);
        compiler.patch(&body.outs, save1);
        compiler.set_next(save1, accept);
        let slots = usize::from(groups).saturating_add(1).saturating_mul(2);
        let empty_saves = Rc::new(vec![None; slots]);
        Some(Self {
            states: compiler.states,
            start: save0,
            flags,
            slots,
            empty_saves,
        })
    }

    pub(crate) fn exec(
        &self,
        input: &[u16],
        from: usize,
        sticky: bool,
    ) -> Result<Option<Match>, RegexError> {
        if from > input.len() {
            return Ok(None);
        }
        let mut budget = Budget {
            steps: 0,
            limit: step_limit(self.states.len(), input.len()),
        };
        let mut seeds: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut ready: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut next_seeds: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut stack: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut seen = vec![0u32; self.states.len().max(1)];
        let mut generation = 0u32;
        let mut matched: Option<Capture> = None;
        let mut ip = from;
        let mut multi_start = false;
        seeds.push(Thread {
            pc: self.start,
            start: ip,
            saves: Rc::clone(&self.empty_saves),
        });
        loop {
            if multi_start && !sticky && matched.is_none() {
                seeds.push(Thread {
                    pc: self.start,
                    start: ip,
                    saves: Rc::clone(&self.empty_saves),
                });
            }
            multi_start = true;
            generation = next_generation(generation, &mut seen);
            ready.clear();
            let mut accepted: Option<Capture> = None;
            for seed in seeds.drain(..) {
                if accepted.is_some() {
                    break;
                }
                stack.clear();
                self.add_state(
                    seed,
                    input,
                    ip,
                    &mut ready,
                    &mut stack,
                    &mut seen,
                    generation,
                    &mut budget,
                    &mut accepted,
                )?;
            }
            stack.clear();
            if let Some(found) = accepted {
                matched = Some(found);
            }
            next_seeds.clear();
            let mut next_ip: Option<usize> = None;
            for thread in ready.drain(..) {
                let index = usize::try_from(thread.pc).unwrap_or(usize::MAX);
                let Some(State::Consume { pred, next, mods }) = self.states.get(index) else {
                    continue;
                };
                if let Some(advanced) =
                    advance(input, ip, pred, flags_with_mods(self.flags, *mods), false)
                {
                    next_seeds.push(Thread {
                        pc: *next,
                        start: thread.start,
                        saves: thread.saves,
                    });
                    if next_ip.is_none() {
                        next_ip = Some(advanced);
                    }
                }
            }
            if let Some(advanced) = next_ip {
                ip = advanced;
                std::mem::swap(&mut seeds, &mut next_seeds);
            } else if let Some(found) = matched {
                return Ok(Some(saves_to_match(
                    input,
                    found.start,
                    found.end,
                    &found.saves,
                    self.slots,
                )));
            } else if sticky || ip >= input.len() {
                return Ok(None);
            } else {
                ip = text::advance_index(input, ip, self.flags.unicode_mode());
                multi_start = true;
            }
        }
    }

    /// Runs one input position's epsilon closure for `seed`. States reached on
    /// `Consume` are appended to `ready` in priority order; `Accept` records
    /// the match without exploring lower-priority states.
    fn add_state(
        &self,
        seed: Thread,
        input: &[u16],
        ip: usize,
        ready: &mut Vec<Thread>,
        stack: &mut Vec<Thread>,
        seen: &mut [u32],
        generation: u32,
        budget: &mut Budget,
        accepted: &mut Option<Capture>,
    ) -> Result<(), RegexError> {
        stack.push(seed);
        while let Some(thread) = stack.pop() {
            budget.tick()?;
            let index = usize::try_from(thread.pc).unwrap_or(usize::MAX);
            let Some(mark) = seen.get_mut(index) else {
                continue;
            };
            if *mark == generation {
                continue;
            }
            *mark = generation;
            let Some(state) = self.states.get(index) else {
                continue;
            };
            match state {
                State::Accept => {
                    *accepted = Some(Capture {
                        start: thread.start,
                        end: ip,
                        saves: thread.saves,
                    });
                    return Ok(());
                }
                State::Jump(next) => {
                    let Thread { start, saves, .. } = thread;
                    stack.push(Thread {
                        pc: *next,
                        start,
                        saves,
                    });
                }
                State::Split(edges) => {
                    let Thread { start, saves, .. } = thread;
                    for &next in edges.iter().rev() {
                        stack.push(Thread {
                            pc: next,
                            start,
                            saves: Rc::clone(&saves),
                        });
                    }
                }
                State::Consume { .. } => ready.push(thread),
                State::Save { slot, next } => {
                    let Thread { start, saves, .. } = thread;
                    let slot = *slot;
                    let new_start = if slot == 0 { ip } else { start };
                    let mut saves = saves;
                    if slot >= 2 {
                        let slots = Rc::make_mut(&mut saves);
                        if let Some(cell) = slots.get_mut(usize::from(slot)) {
                            *cell = Some(ip);
                        }
                    }
                    stack.push(Thread {
                        pc: *next,
                        start: new_start,
                        saves,
                    });
                }
                State::ClearCaps { low, high, next } => {
                    let Thread { start, saves, .. } = thread;
                    let low_slot = usize::from(*low).saturating_mul(2);
                    let end_slot = usize::from(*high).saturating_add(1).saturating_mul(2);
                    let mut saves = saves;
                    let len = saves.len();
                    if low_slot < len && low_slot >= 2 {
                        let slots = Rc::make_mut(&mut saves);
                        for slot in low_slot..end_slot.min(len) {
                            slots[slot] = None;
                        }
                    }
                    stack.push(Thread {
                        pc: *next,
                        start,
                        saves,
                    });
                }
                State::Anchor { kind, next, mods } => {
                    if anchor_matches(*kind, input, ip, flags_with_mods(self.flags, *mods)) {
                        let Thread { start, saves, .. } = thread;
                        stack.push(Thread {
                            pc: *next,
                            start,
                            saves,
                        });
                    }
                }
                State::Look {
                    ahead,
                    positive,
                    sub,
                    next,
                } => {
                    let Thread { start, saves, .. } = thread;
                    let found =
                        self.run_look(input, *sub, ip, start, Rc::clone(&saves), !*ahead, budget)?;
                    match (*positive, found) {
                        (true, Some(done)) => stack.push(Thread {
                            pc: *next,
                            start,
                            saves: done,
                        }),
                        (false, None) => stack.push(Thread {
                            pc: *next,
                            start,
                            saves,
                        }),
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Runs an anchored lookaround subprogram at `ip` in its own direction.
    #[allow(clippy::too_many_arguments)]
    fn run_look(
        &self,
        input: &[u16],
        sub: u32,
        ip: usize,
        start: usize,
        saves: Saves,
        backward: bool,
        budget: &mut Budget,
    ) -> Result<Option<Saves>, RegexError> {
        check_stack()?;
        let mut seeds = vec![Thread {
            pc: sub,
            start,
            saves,
        }];
        let mut ready: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut next_seeds: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut stack: Vec<Thread> = Vec::with_capacity(self.states.len());
        let mut seen = vec![0u32; self.states.len().max(1)];
        let mut generation = 0u32;
        let mut matched: Option<Saves> = None;
        let mut at = ip;
        loop {
            generation = next_generation(generation, &mut seen);
            ready.clear();
            let mut accepted: Option<Capture> = None;
            for seed in seeds.drain(..) {
                if accepted.is_some() {
                    break;
                }
                stack.clear();
                self.add_state(
                    seed,
                    input,
                    at,
                    &mut ready,
                    &mut stack,
                    &mut seen,
                    generation,
                    budget,
                    &mut accepted,
                )?;
            }
            stack.clear();
            if let Some(found) = accepted {
                matched = Some(found.saves);
            }
            next_seeds.clear();
            let mut next_at: Option<usize> = None;
            for thread in ready.drain(..) {
                let index = usize::try_from(thread.pc).unwrap_or(usize::MAX);
                let Some(State::Consume { pred, next, mods }) = self.states.get(index) else {
                    continue;
                };
                if let Some(advanced) = advance(
                    input,
                    at,
                    pred,
                    flags_with_mods(self.flags, *mods),
                    backward,
                ) {
                    next_seeds.push(Thread {
                        pc: *next,
                        start: thread.start,
                        saves: thread.saves,
                    });
                    if next_at.is_none() {
                        next_at = Some(advanced);
                    }
                }
            }
            if let Some(advanced) = next_at {
                at = advanced;
                std::mem::swap(&mut seeds, &mut next_seeds);
            } else {
                return Ok(matched);
            }
        }
    }
}

fn next_generation(generation: u32, seen: &mut [u32]) -> u32 {
    let next = generation.wrapping_add(1);
    if next == 0 {
        seen.fill(0);
        1
    } else {
        next
    }
}

fn advance(input: &[u16], ip: usize, pred: &Pred, flags: Flags, backward: bool) -> Option<usize> {
    // Fast path for the common single-code-unit case: no Unicode code-point
    // decoding and no case-folding table lookup are needed.
    let single_unit = !flags.unicode_mode() && !matches!(pred, Pred::Char(cp) if *cp > 0xFFFF);
    if single_unit {
        if backward {
            let unit = u32::from(*input.get(ip.checked_sub(1)?)?);
            if !pred_ok(pred, unit, flags) {
                return None;
            }
            return ip.checked_sub(1);
        }
        let unit = u32::from(*input.get(ip)?);
        if !pred_ok(pred, unit, flags) {
            return None;
        }
        return ip.checked_add(1);
    }
    if backward {
        let (cp, n) = prev_atom(input, ip, atom_unicode(pred, flags))?;
        if !pred_ok(pred, cp, flags) {
            return None;
        }
        return ip.checked_sub(n);
    }
    let (cp, n) = read_atom(input, ip, atom_unicode(pred, flags))?;
    if !pred_ok(pred, cp, flags) {
        return None;
    }
    ip.checked_add(n)
}

fn atom_unicode(pred: &Pred, flags: Flags) -> bool {
    match pred {
        Pred::Char(cp) => flags.unicode_mode() || *cp > 0xFFFF,
        Pred::Dot | Pred::Class(_) => flags.unicode_mode(),
    }
}

#[inline]
fn pred_ok(pred: &Pred, cp: u32, flags: Flags) -> bool {
    match pred {
        Pred::Char(expected) => {
            if !flags.ignore_case {
                cp == *expected
            } else {
                text::fold_eq(cp, *expected, flags)
            }
        }
        Pred::Dot => flags.dot_all || !text::is_line_terminator(cp),
        Pred::Class(class) => class.matches(cp, flags),
    }
}

fn saves_to_match(
    input: &[u16],
    start: usize,
    end: usize,
    saves: &[Option<usize>],
    slots: usize,
) -> Match {
    let mut groups = Vec::new();
    let mut group_spans = Vec::new();
    let full_span = (start <= end && end <= input.len()).then_some((start, end));
    groups.push(full_span.and_then(|(left, right)| input.get(left..right).map(<[u16]>::to_vec)));
    group_spans.push(full_span);
    let mut index = 2;
    while index + 1 < slots {
        let left = saves.get(index).copied().flatten();
        let right = saves.get(index + 1).copied().flatten();
        let span = capture_span(input, left, right);
        groups.push(span.and_then(|(left, right)| input.get(left..right).map(<[u16]>::to_vec)));
        group_spans.push(span);
        index += 2;
    }
    Match {
        start,
        end,
        groups,
        group_spans,
    }
}

fn capture_span(
    input: &[u16],
    left: Option<usize>,
    right: Option<usize>,
) -> Option<(usize, usize)> {
    match (left, right) {
        (Some(left), Some(right)) if left <= right && right <= input.len() => Some((left, right)),
        _ => None,
    }
}

fn step_limit(states: usize, input_len: usize) -> u64 {
    let states = u64::try_from(states.max(1)).unwrap_or(u64::MAX);
    let span = u64::try_from(input_len.saturating_add(1)).unwrap_or(u64::MAX);
    states
        .saturating_mul(span)
        .saturating_mul(span)
        .saturating_mul(8)
        .saturating_add(10_000)
}

impl Compiler {
    fn add(&mut self, state: State) -> u32 {
        let id = u32::try_from(self.states.len()).unwrap_or(u32::MAX);
        self.states.push(state);
        id
    }

    fn set_next(&mut self, state: u32, next: u32) {
        let Some(slot) = self
            .states
            .get_mut(usize::try_from(state).unwrap_or(usize::MAX))
        else {
            return;
        };
        match slot {
            State::Jump(hole)
            | State::Consume { next: hole, .. }
            | State::Save { next: hole, .. }
            | State::ClearCaps { next: hole, .. }
            | State::Anchor { next: hole, .. }
            | State::Look { next: hole, .. } => {
                *hole = next;
            }
            State::Accept | State::Split(_) => {}
        }
    }

    fn set_split(&mut self, state: u32, index: usize, next: u32) {
        let Some(State::Split(edges)) = self
            .states
            .get_mut(usize::try_from(state).unwrap_or(usize::MAX))
        else {
            return;
        };
        if let Some(edge) = edges.get_mut(index) {
            *edge = next;
        }
    }

    fn patch(&mut self, outs: &[Out], target: u32) {
        for out in outs {
            match *out {
                Out::Next(state) => self.set_next(state, target),
                Out::Split(state, index) => self.set_split(state, index, target),
            }
        }
    }

    /// `None` declines the pattern. That includes one that nests too deeply for
    /// the native stack, which the backtracker's compiler then reports.
    fn node(&mut self, node: &Node) -> Option<Frag> {
        check_stack().ok()?;
        match &node.kind {
            Kind::Empty => Some(self.empty()),
            Kind::Char(cp) => Some(self.chars(*cp)),
            Kind::Dot => Some(self.consume(Pred::Dot)),
            Kind::Class(class) => Some(self.consume(Pred::Class(ClassMatcher::compile(class)))),
            Kind::Anchor(kind) => {
                let state = self.add(State::Anchor {
                    kind: *kind,
                    next: u32::MAX,
                    mods: self.mods,
                });
                Some(Frag {
                    start: state,
                    outs: vec![Out::Next(state)],
                })
            }
            Kind::Modifier { set, clear, body } => {
                let saved = self.mods;
                self.mods = (self.mods | set) & !clear;
                let out = self.node(body);
                self.mods = saved;
                out
            }
            Kind::BackRef(_) | Kind::NamedBackRef(_) => None,
            Kind::Concat(parts) => {
                if parts.is_empty() {
                    return Some(self.empty());
                }
                let mut frag = self.node(parts.first()?)?;
                for part in parts.iter().skip(1) {
                    let next = self.node(part)?;
                    self.patch(&frag.outs, next.start);
                    frag.outs = next.outs;
                }
                Some(frag)
            }
            Kind::Alt(parts) => {
                if parts.is_empty() {
                    return Some(self.empty());
                }
                let compiled = parts
                    .iter()
                    .map(|part| self.node(part))
                    .collect::<Option<Vec<_>>>()?;
                let split = self.add(State::Split(vec![u32::MAX; compiled.len()]));
                for (index, part) in compiled.iter().enumerate() {
                    self.set_split(split, index, part.start);
                }
                let mut outs = Vec::new();
                for part in &compiled {
                    outs.extend(part.outs.iter().copied());
                }
                Some(Frag { start: split, outs })
            }
            Kind::Capture { index, body, .. } => {
                let start_slot = index.saturating_mul(2);
                let end_slot = start_slot.saturating_add(1);
                let (first, second) = if self.swap_caps {
                    (end_slot, start_slot)
                } else {
                    (start_slot, end_slot)
                };
                let open = self.add(State::Save {
                    slot: first,
                    next: u32::MAX,
                });
                let body = self.node(body)?;
                let close = self.add(State::Save {
                    slot: second,
                    next: u32::MAX,
                });
                self.set_next(open, body.start);
                self.patch(&body.outs, close);
                Some(Frag {
                    start: open,
                    outs: vec![Out::Next(close)],
                })
            }
            Kind::Repeat {
                body,
                min,
                max,
                lazy,
                min_saturates,
            } => self.repeat(body, *min, *max, *lazy, *min_saturates),
            Kind::Look {
                ahead,
                positive,
                body,
            } => self.look(*ahead, *positive, body),
        }
    }

    fn repeat(
        &mut self,
        body: &Node,
        min: u128,
        max: Option<u128>,
        lazy: bool,
        min_saturates: bool,
    ) -> Option<Frag> {
        if min_saturates {
            return None;
        }
        let min = u32::try_from(min).ok()?;
        // An optional iteration whose body can match empty is discarded by
        // ECMA-262 §22.2.2.3 RepeatMatcher step 2.a, and the captures that
        // iteration wrote are discarded with it (step 11 restores the
        // pre-iteration state). Detecting "this iteration consumed nothing"
        // needs the position the iteration started at, which the unrolled
        // automaton does not track, so decline: the backtracker keeps that
        // state in its repetition counters and applies the rule exactly.
        let needs_counting = max.is_none_or(|max| max > u128::from(min));
        if needs_counting && nullable(body) {
            return None;
        }
        match max {
            Some(max) => {
                let max = u32::try_from(max).ok()?;
                if min > UNROLL_LIMIT || max > UNROLL_LIMIT || max < min {
                    return None;
                }
                let mut frag = self.copies(body, min)?;
                for _ in min..max {
                    let optional = self.optional(body, lazy)?;
                    self.patch(&frag.outs, optional.start);
                    frag.outs = optional.outs;
                }
                Some(frag)
            }
            None => {
                if min > UNROLL_LIMIT {
                    return None;
                }
                let mut frag = self.copies(body, min)?;
                let star = self.star(body, lazy)?;
                self.patch(&frag.outs, star.start);
                frag.outs = star.outs;
                Some(frag)
            }
        }
    }

    /// One quantifier iteration: clear the body's captures, then match it.
    /// Spec: ECMA-262 §22.2.2.3 RepeatMatcher step 4.
    fn iteration(&mut self, body: &Node) -> Option<Frag> {
        let mut frag = self.node(body)?;
        let Some((low, high)) = capture_range(body) else {
            return Some(frag);
        };
        let clear = self.add(State::ClearCaps {
            low,
            high,
            next: frag.start,
        });
        frag.start = clear;
        Some(frag)
    }

    fn copies(&mut self, body: &Node, count: u32) -> Option<Frag> {
        if count == 0 {
            return Some(self.empty());
        }
        let mut frag = self.iteration(body)?;
        for _ in 1..count {
            let next = self.iteration(body)?;
            self.patch(&frag.outs, next.start);
            frag.outs = next.outs;
        }
        Some(frag)
    }

    fn star(&mut self, body: &Node, lazy: bool) -> Option<Frag> {
        let body = self.iteration(body)?;
        let split = self.add(State::Split(vec![u32::MAX, u32::MAX]));
        if lazy {
            self.set_split(split, 1, body.start);
        } else {
            self.set_split(split, 0, body.start);
        }
        self.patch(&body.outs, split);
        let exit = if lazy { 0 } else { 1 };
        Some(Frag {
            start: split,
            outs: vec![Out::Split(split, exit)],
        })
    }

    fn optional(&mut self, body: &Node, lazy: bool) -> Option<Frag> {
        let body = self.iteration(body)?;
        let split = self.add(State::Split(vec![u32::MAX, u32::MAX]));
        if lazy {
            self.set_split(split, 1, body.start);
        } else {
            self.set_split(split, 0, body.start);
        }
        let mut outs = body.outs;
        let exit = if lazy { 0 } else { 1 };
        outs.push(Out::Split(split, exit));
        Some(Frag { start: split, outs })
    }

    fn look(&mut self, ahead: bool, positive: bool, body: &Node) -> Option<Frag> {
        let reversed;
        let source: &Node = if ahead {
            body
        } else {
            reversed = reverse_node(body);
            &reversed
        };
        let saved_backward = self.backward;
        let saved_swap = self.swap_caps;
        // A nested assertion runs in its own direction. Lookahead capture order
        // stays forward even when the surrounding lookbehind was reversed.
        self.backward = !ahead;
        self.swap_caps = !ahead;
        let sub = self.node(source)?;
        let accept = self.add(State::Accept);
        self.patch(&sub.outs, accept);
        self.backward = saved_backward;
        self.swap_caps = saved_swap;
        let state = self.add(State::Look {
            ahead,
            positive,
            sub: sub.start,
            next: u32::MAX,
        });
        Some(Frag {
            start: state,
            outs: vec![Out::Next(state)],
        })
    }

    fn empty(&mut self) -> Frag {
        let state = self.add(State::Jump(u32::MAX));
        Frag {
            start: state,
            outs: vec![Out::Next(state)],
        }
    }

    fn consume(&mut self, pred: Pred) -> Frag {
        let state = self.add(State::Consume {
            pred,
            mods: self.mods,
            next: u32::MAX,
        });
        Frag {
            start: state,
            outs: vec![Out::Next(state)],
        }
    }

    fn chars(&mut self, cp: u32) -> Frag {
        let units = expand_units(cp, self.flags.unicode_mode(), self.backward);
        let mut frag: Option<Frag> = None;
        for unit in units {
            let next = self.consume(Pred::Char(unit));
            if let Some(prev) = frag.as_mut() {
                self.patch(&prev.outs, next.start);
                prev.outs = next.outs;
            } else {
                frag = Some(next);
            }
        }
        frag.unwrap_or_else(|| self.empty())
    }
}

fn expand_units(cp: u32, unicode: bool, backward: bool) -> Vec<u32> {
    if unicode || cp <= 0xFFFF {
        return vec![cp];
    }
    let value = cp - 0x1_0000;
    let high = 0xD800 + (value >> 10);
    let low = 0xDC00 + (value & 0x3FF);
    if backward {
        vec![low, high]
    } else {
        vec![high, low]
    }
}

fn reverse_node(node: &Node) -> Node {
    let kind = match &node.kind {
        Kind::Concat(parts) => Kind::Concat(parts.iter().rev().map(reverse_node).collect()),
        Kind::Alt(parts) => Kind::Alt(parts.iter().map(reverse_node).collect()),
        Kind::Repeat {
            body,
            min,
            max,
            lazy,
            min_saturates,
        } => Kind::Repeat {
            body: Box::new(reverse_node(body)),
            min: *min,
            max: *max,
            lazy: *lazy,
            min_saturates: *min_saturates,
        },
        Kind::Capture { index, name, body } => Kind::Capture {
            index: *index,
            name: name.clone(),
            body: Box::new(reverse_node(body)),
        },
        // Nested assertions keep their own direction. Reversing their bodies
        // here would run them backwards twice.
        Kind::Look {
            ahead,
            positive,
            body,
        } => Kind::Look {
            ahead: *ahead,
            positive: *positive,
            body: body.clone(),
        },
        other => other.clone(),
    };
    Node { id: node.id, kind }
}
