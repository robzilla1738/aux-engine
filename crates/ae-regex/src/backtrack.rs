//! Compiled explicit-stack backtracker for patterns with backreferences, and
//! for quantifiers the linear automaton declines to unroll.
//!
//! Spec: ECMA-262 §22.2.2.7.2 (`BackreferenceMatcher`) and §22.2.2 (leftmost-first
//! alternatives, greedy quantifiers tried before shorter ones). An unmatched
//! backreference matches the empty string. Quantifier bodies that match empty
//! do not spin: an iteration that consumes nothing is discarded once the
//! minimum is satisfied (ECMA-262 §22.2.2.3 RepeatMatcher step 2.a) and
//! otherwise counts against the minimum without looping the counter, which
//! keeps a minimum above `u128` from hanging.
//!
//! The pattern is compiled to a compact instruction array whose predicates
//! carry precompiled character-class tables. Backtracking uses an explicit
//! choice stack plus an undo journal for capture slots and repetition
//! counters, so pushing an alternative is `O(1)` and never clones a thread,
//! capture vector, or counter vector. Neither the compiler nor the matcher
//! recurses on the Rust call stack per input character.

use std::collections::HashMap;

use crate::ast::{Anchor, Kind, Node, capture_range, nullable};
use crate::class::ClassMatcher;
use crate::text::{self, anchor_matches, prev_atom, read_atom};
use crate::{Flags, Match, RegexError, check_stack, flags_with_mods, initial_mods};

#[derive(Debug, Clone)]
enum Ins {
    /// Literal unit; the u8 is the effective `i`/`m`/`s` bitmask at this
    /// instruction — regexp modifiers scope those flags per-instruction.
    Char(u32, u8),
    Dot(u8),
    Class(ClassMatcher, u8),
    Anchor(Anchor, u8),
    /// Backreference to `targets[id]` — one capture for `\1`, or every capture
    /// sharing a `\k<name>` (duplicate named groups).
    BackRef(u16, u8),
    Split {
        prefer: u32,
        alt: u32,
    },
    Jump(u32),
    Save(u16),
    /// Clears the capture slots of the quantifier body before an iteration.
    /// Spec: ECMA-262 §22.2.2.3 RepeatMatcher step 4.
    ClearCaps {
        /// First capture index, 1-based.
        low: u16,
        /// Last capture index, inclusive.
        high: u16,
    },
    Accept,
    CountEnter {
        id: u16,
        choice: u32,
    },
    CountChoice {
        id: u16,
        min: u128,
        max: Option<u128>,
        lazy: bool,
        body: u32,
        after: u32,
        nullable: bool,
    },
    CountNext {
        id: u16,
        choice: u32,
        min: u128,
        max: Option<u128>,
    },
    Look {
        positive: bool,
        sub: u32,
        backward: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ctr {
    count: u128,
    last_ip: usize,
    seen: bool,
}

impl Ctr {
    fn fresh() -> Self {
        Self {
            count: 0,
            last_ip: 0,
            seen: false,
        }
    }
}

struct RunState {
    pc: u32,
    ip: usize,
    saves: Vec<Option<usize>>,
    counters: Vec<Ctr>,
}

#[derive(Debug, Clone, Copy)]
enum Undo {
    Save { slot: usize, old: Option<usize> },
    Counter { id: u16, old: Ctr },
}

struct Choice {
    pc: u32,
    ip: usize,
    journal: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct BacktrackProgram {
    code: Vec<Ins>,
    flags: Flags,
    slots: usize,
    counters: usize,
    /// Capture-index lists behind each `Ins::BackRef` target.
    targets: Vec<Box<[u16]>>,
}

struct Compiler<'a> {
    code: Vec<Ins>,
    flags: Flags,
    /// Effective inline `i`/`m`/`s` bits at the emission point (bit 0
    /// ignoreCase, bit 1 multiline, bit 2 dotAll) — adjusted by `(?ims:…)`
    /// modifier groups, which scope flags per-instruction.
    mods: u8,
    backward: bool,
    swap_caps: bool,
    counters: usize,
    targets: Vec<Box<[u16]>>,
    numeric_targets: HashMap<u16, u16>,
    named_targets: HashMap<u16, u16>,
    named_refs: &'a [Vec<u16>],
}

impl BacktrackProgram {
    pub(crate) fn compile(
        node: &Node,
        flags: Flags,
        groups: u16,
        named_refs: &[Vec<u16>],
    ) -> Result<Self, RegexError> {
        let mut compiler = Compiler {
            code: Vec::new(),
            flags,
            mods: initial_mods(flags),
            backward: false,
            swap_caps: false,
            counters: 0,
            targets: Vec::new(),
            numeric_targets: HashMap::new(),
            named_targets: HashMap::new(),
            named_refs,
        };
        compiler.emit(Ins::Save(0))?;
        compiler.node(node)?;
        compiler.emit(Ins::Save(1))?;
        compiler.emit(Ins::Accept)?;
        let slots = usize::from(groups).saturating_add(1).saturating_mul(2);
        Ok(Self {
            code: compiler.code,
            flags,
            slots,
            counters: compiler.counters,
            targets: compiler.targets,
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
        let mut steps = 0u64;
        let limit = step_limit(self.code.len(), input.len());
        let mut index = from;
        loop {
            let state = RunState {
                pc: 0,
                ip: index,
                saves: vec![None; self.slots],
                counters: vec![Ctr::fresh(); self.counters],
            };
            if let Some(done) = self.execute(state, input, false, &mut steps, limit)? {
                let start = done.saves.first().copied().flatten().unwrap_or(index);
                return Ok(Some(saves_to_match(input, &done.saves, start)));
            }
            if sticky || index == input.len() {
                return Ok(None);
            }
            index = text::advance_index(input, index, self.flags.unicode_mode());
        }
    }

    fn execute(
        &self,
        mut state: RunState,
        input: &[u16],
        backward: bool,
        steps: &mut u64,
        limit: u64,
    ) -> Result<Option<RunState>, RegexError> {
        check_stack()?;
        let mut stack: Vec<Choice> = Vec::new();
        let mut journal: Vec<Undo> = Vec::new();
        loop {
            *steps = steps.saturating_add(1);
            if *steps > limit {
                return Err(RegexError {
                    message: "backtracker exceeded its step bound".to_owned(),
                    offset: None,
                });
            }
            let Some(ins) = self
                .code
                .get(usize::try_from(state.pc).unwrap_or(usize::MAX))
            else {
                if !backtrack(&mut stack, &mut journal, &mut state) {
                    return Ok(None);
                }
                continue;
            };
            match ins {
                Ins::Accept => return Ok(Some(state)),
                Ins::Jump(target) => state.pc = *target,
                Ins::Split { prefer, alt } => {
                    let alt = *alt;
                    let prefer = *prefer;
                    stack.push(Choice {
                        pc: alt,
                        ip: state.ip,
                        journal: journal.len(),
                    });
                    state.pc = prefer;
                }
                Ins::Save(slot) => {
                    let slot = *slot;
                    let next = state.pc.saturating_add(1);
                    let index = usize::from(slot);
                    if let Some(cell) = state.saves.get_mut(index) {
                        let new = Some(state.ip);
                        if *cell != new {
                            if !stack.is_empty() {
                                journal.push(Undo::Save {
                                    slot: index,
                                    old: *cell,
                                });
                            }
                            *cell = new;
                        }
                    }
                    state.pc = next;
                }
                Ins::ClearCaps { low, high } => {
                    let mut slot = usize::from(*low).saturating_mul(2);
                    let end = usize::from(*high).saturating_add(1).saturating_mul(2);
                    while slot < end {
                        if let Some(cell) = state.saves.get_mut(slot) {
                            if cell.is_some() {
                                if !stack.is_empty() {
                                    journal.push(Undo::Save { slot, old: *cell });
                                }
                                *cell = None;
                            }
                        }
                        slot = slot.saturating_add(1);
                    }
                    state.pc = state.pc.saturating_add(1);
                }
                Ins::CountEnter { id, choice } => {
                    let id = *id;
                    let choice = *choice;
                    let index = usize::from(id);
                    let new = Ctr {
                        count: 0,
                        last_ip: state.ip,
                        seen: false,
                    };
                    if let Some(ctr) = state.counters.get_mut(index) {
                        let old = *ctr;
                        if old != new {
                            if !stack.is_empty() {
                                journal.push(Undo::Counter { id, old });
                            }
                            *ctr = new;
                        }
                    }
                    state.pc = choice;
                }
                Ins::CountChoice {
                    id,
                    min,
                    max,
                    lazy,
                    body,
                    after,
                    nullable,
                } => {
                    let id = *id;
                    let min = *min;
                    let max = *max;
                    let lazy = *lazy;
                    let body = *body;
                    let after = *after;
                    let nullable = *nullable;
                    let (count, remaining) = counter_view(&state, id, input.len(), backward);
                    if !nullable && count.saturating_add(remaining) < min {
                        if !backtrack(&mut stack, &mut journal, &mut state) {
                            return Ok(None);
                        }
                        continue;
                    }
                    let can_take = max.is_none_or(|bound| count < bound);
                    let can_leave = count >= min;
                    if lazy {
                        if can_leave {
                            if can_take {
                                stack.push(Choice {
                                    pc: body,
                                    ip: state.ip,
                                    journal: journal.len(),
                                });
                            }
                            state.pc = after;
                        } else if can_take {
                            state.pc = body;
                        } else if !backtrack(&mut stack, &mut journal, &mut state) {
                            return Ok(None);
                        }
                    } else if can_take {
                        if can_leave {
                            stack.push(Choice {
                                pc: after,
                                ip: state.ip,
                                journal: journal.len(),
                            });
                        }
                        state.pc = body;
                    } else if can_leave {
                        state.pc = after;
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::CountNext {
                    id,
                    choice,
                    min,
                    max,
                } => {
                    let id = *id;
                    let choice = *choice;
                    let min = *min;
                    let max = *max;
                    let index = usize::from(id);
                    let Some(current) = state.counters.get(index).copied() else {
                        if !backtrack(&mut stack, &mut journal, &mut state) {
                            return Ok(None);
                        }
                        continue;
                    };
                    let progressed = state.ip != current.last_ip;
                    if progressed {
                        let new = Ctr {
                            count: current.count.saturating_add(1),
                            last_ip: state.ip,
                            seen: current.seen,
                        };
                        if let Some(ctr) = state.counters.get_mut(index) {
                            if !stack.is_empty() {
                                journal.push(Undo::Counter { id, old: current });
                            }
                            *ctr = new;
                        }
                        state.pc = choice;
                        continue;
                    }
                    // An iteration that consumed nothing. ECMA-262 §22.2.2.3
                    // RepeatMatcher step 2.a discards it once this invocation's
                    // minimum is already satisfied: the iteration fails, and
                    // the exit branch pushed by CountChoice — which holds the
                    // state from before the iteration — carries the captures.
                    if current.count >= min {
                        if !backtrack(&mut stack, &mut journal, &mut state) {
                            return Ok(None);
                        }
                        continue;
                    }
                    let mut count = min;
                    if let Some(bound) = max {
                        if current.count >= bound {
                            if !backtrack(&mut stack, &mut journal, &mut state) {
                                return Ok(None);
                            }
                            continue;
                        }
                        count = count.min(bound);
                    }
                    let new = Ctr {
                        count,
                        last_ip: state.ip,
                        seen: true,
                    };
                    if let Some(ctr) = state.counters.get_mut(index) {
                        if !stack.is_empty() {
                            journal.push(Undo::Counter { id, old: current });
                        }
                        *ctr = new;
                    }
                    state.pc = choice;
                }
                Ins::Char(cp, mods) => {
                    let cp = *cp;
                    let mods = *mods;
                    if let Some(ip) = eat_char(
                        input,
                        state.ip,
                        cp,
                        flags_with_mods(self.flags, mods),
                        backward,
                    ) {
                        state.ip = ip;
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::Dot(mods) => {
                    let mods = *mods;
                    if let Some(ip) =
                        eat_dot(input, state.ip, flags_with_mods(self.flags, mods), backward)
                    {
                        state.ip = ip;
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::Class(class, mods) => {
                    let mods = *mods;
                    if let Some(ip) = eat_class(
                        input,
                        state.ip,
                        class,
                        flags_with_mods(self.flags, mods),
                        backward,
                    ) {
                        state.ip = ip;
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::Anchor(kind, mods) => {
                    let kind = *kind;
                    let mods = *mods;
                    if anchor_matches(kind, input, state.ip, flags_with_mods(self.flags, mods)) {
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::BackRef(target, mods) => {
                    let target = *target;
                    let mods = *mods;
                    let candidates = self
                        .targets
                        .get(usize::from(target))
                        .map_or(&[][..], |list| &list[..]);
                    if let Some(ip) = eat_backref(
                        input,
                        state.ip,
                        candidates,
                        &state.saves,
                        flags_with_mods(self.flags, mods),
                        backward,
                    ) {
                        state.ip = ip;
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
                Ins::Look {
                    positive,
                    sub,
                    backward: look_back,
                } => {
                    let positive = *positive;
                    let sub = *sub;
                    let look_back = *look_back;
                    let saved_ip = state.ip;
                    let nested = RunState {
                        pc: sub,
                        ip: state.ip,
                        saves: state.saves.clone(),
                        counters: state.counters.clone(),
                    };
                    let found = self.execute(nested, input, look_back, steps, limit)?;
                    let ok = found.is_some();
                    if ok == positive {
                        if positive {
                            if let Some(done) = found {
                                for slot in 0..state.saves.len() {
                                    let new = done.saves.get(slot).copied().flatten();
                                    if let Some(cell) = state.saves.get_mut(slot) {
                                        if *cell != new {
                                            if !stack.is_empty() {
                                                journal.push(Undo::Save { slot, old: *cell });
                                            }
                                            *cell = new;
                                        }
                                    }
                                }
                            }
                        }
                        state.ip = saved_ip;
                        state.pc = state.pc.saturating_add(1);
                    } else if !backtrack(&mut stack, &mut journal, &mut state) {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

fn backtrack(stack: &mut Vec<Choice>, journal: &mut Vec<Undo>, state: &mut RunState) -> bool {
    let Some(choice) = stack.pop() else {
        return false;
    };
    while journal.len() > choice.journal {
        let Some(entry) = journal.pop() else {
            break;
        };
        match entry {
            Undo::Save { slot, old } => {
                if let Some(cell) = state.saves.get_mut(slot) {
                    *cell = old;
                }
            }
            Undo::Counter { id, old } => {
                if let Some(cell) = state.counters.get_mut(usize::from(id)) {
                    *cell = old;
                }
            }
        }
    }
    state.pc = choice.pc;
    state.ip = choice.ip;
    true
}

fn counter_view(state: &RunState, id: u16, len: usize, backward: bool) -> (u128, u128) {
    let count = state
        .counters
        .get(usize::from(id))
        .map(|ctr| ctr.count)
        .unwrap_or(0);
    // A backward matcher (lookbehind body) consumes toward index zero, so the
    // input it can still take is the prefix, not the suffix.
    let left = if backward {
        state.ip
    } else {
        len.saturating_sub(state.ip)
    };
    (count, u128::try_from(left).unwrap_or(u128::MAX))
}

fn eat_char(input: &[u16], ip: usize, cp: u32, flags: Flags, backward: bool) -> Option<usize> {
    if !flags.ignore_case && !flags.unicode_mode() && cp <= 0xFFFF {
        let unit = u16::try_from(cp).ok()?;
        if backward {
            let previous = ip.checked_sub(1)?;
            return (input.get(previous) == Some(&unit)).then_some(previous);
        }
        return (input.get(ip) == Some(&unit)).then_some(ip.checked_add(1)?);
    }
    let unicode = flags.unicode_mode() || cp > 0xFFFF;
    if backward {
        let (got, n) = prev_atom(input, ip, unicode)?;
        text::fold_eq(got, cp, flags).then_some(ip.checked_sub(n)?)
    } else {
        let (got, n) = read_atom(input, ip, unicode)?;
        text::fold_eq(got, cp, flags).then_some(ip.checked_add(n)?)
    }
}

fn eat_dot(input: &[u16], ip: usize, flags: Flags, backward: bool) -> Option<usize> {
    if !flags.unicode_mode() {
        if backward {
            let previous = ip.checked_sub(1)?;
            let cp = u32::from(*input.get(previous)?);
            if !flags.dot_all && text::is_line_terminator(cp) {
                return None;
            }
            return Some(previous);
        }
        let cp = u32::from(*input.get(ip)?);
        if !flags.dot_all && text::is_line_terminator(cp) {
            return None;
        }
        return ip.checked_add(1);
    }
    if backward {
        let (cp, n) = prev_atom(input, ip, true)?;
        if !flags.dot_all && text::is_line_terminator(cp) {
            return None;
        }
        ip.checked_sub(n)
    } else {
        text::eat_dot(input, ip, flags).and_then(|n| ip.checked_add(n))
    }
}

fn eat_class(
    input: &[u16],
    ip: usize,
    class: &ClassMatcher,
    flags: Flags,
    backward: bool,
) -> Option<usize> {
    if !flags.unicode_mode() {
        if backward {
            let previous = ip.checked_sub(1)?;
            let cp = u32::from(*input.get(previous)?);
            return class.matches(cp, flags).then_some(previous);
        }
        let cp = u32::from(*input.get(ip)?);
        return class.matches(cp, flags).then_some(ip.checked_add(1)?);
    }
    if backward {
        let (cp, n) = prev_atom(input, ip, true)?;
        class.matches(cp, flags).then_some(ip.checked_sub(n)?)
    } else {
        let (cp, n) = read_atom(input, ip, true)?;
        class.matches(cp, flags).then_some(ip.checked_add(n)?)
    }
}

/// Matches a backreference. `candidates` is one capture for `\1`, and every
/// capture sharing a name for `\k<name>`: duplicate names are legal in
/// disjoint alternatives, so the reference follows the participating capture —
/// the last one set in capture order. An unset reference matches empty
/// (ECMA-262 §22.2.2.7.2 `BackreferenceMatcher`).
fn eat_backref(
    input: &[u16],
    ip: usize,
    candidates: &[u16],
    saves: &[Option<usize>],
    flags: Flags,
    backward: bool,
) -> Option<usize> {
    let span = candidates.iter().rev().find_map(|group| {
        let base = usize::from(*group).saturating_mul(2);
        let start = saves.get(base).copied().flatten()?;
        let end = saves.get(base.saturating_add(1)).copied().flatten()?;
        (start <= end && end <= input.len()).then_some((start, end))
    });
    let Some((start, end)) = span else {
        return Some(ip);
    };
    if flags.unicode_mode() {
        return eat_backref_unicode(input, ip, start, end, flags, backward);
    }
    let cap = input.get(start..end)?;
    if backward {
        if ip < cap.len() {
            return None;
        }
        for (offset, unit) in cap.iter().rev().enumerate() {
            let got = u32::from(*input.get(ip - 1 - offset)?);
            if !text::fold_eq(got, u32::from(*unit), flags) {
                return None;
            }
        }
        Some(ip - cap.len())
    } else {
        for (offset, unit) in cap.iter().enumerate() {
            let got = u32::from(*input.get(ip + offset)?);
            if !text::fold_eq(got, u32::from(*unit), flags) {
                return None;
            }
        }
        Some(ip + cap.len())
    }
}

/// Compares a Unicode-mode backreference as encoded code points rather than as
/// isolated UTF-16 units. This matters for astral case pairs such as Deseret:
/// Canonicalize operates on the code point, not independently on its surrogates
/// (ECMA-262 §22.2.2.7.2-§22.2.2.7.3).
fn eat_backref_unicode(
    input: &[u16],
    ip: usize,
    start: usize,
    end: usize,
    flags: Flags,
    backward: bool,
) -> Option<usize> {
    if backward {
        let mut capture_at = end;
        let mut target_at = ip;
        while capture_at > start {
            let (capture_cp, capture_units) = prev_atom(input, capture_at, true)?;
            if capture_at.checked_sub(capture_units)? < start {
                return None;
            }
            let (target_cp, target_units) = prev_atom(input, target_at, true)?;
            if !text::fold_eq(target_cp, capture_cp, flags) {
                return None;
            }
            capture_at = capture_at.checked_sub(capture_units)?;
            target_at = target_at.checked_sub(target_units)?;
        }
        Some(target_at)
    } else {
        let mut capture_at = start;
        let mut target_at = ip;
        while capture_at < end {
            let (capture_cp, capture_units) = read_atom(input, capture_at, true)?;
            if capture_at.checked_add(capture_units)? > end {
                return None;
            }
            let (target_cp, target_units) = read_atom(input, target_at, true)?;
            if !text::fold_eq(target_cp, capture_cp, flags) {
                return None;
            }
            capture_at = capture_at.checked_add(capture_units)?;
            target_at = target_at.checked_add(target_units)?;
        }
        Some(target_at)
    }
}

fn saves_to_match(input: &[u16], saves: &[Option<usize>], at: usize) -> Match {
    let start = saves.first().copied().flatten().unwrap_or(at);
    let end = saves.get(1).copied().flatten().unwrap_or(start);
    let mut groups = Vec::new();
    let mut group_spans = Vec::new();
    let mut index = 0;
    while index + 1 < saves.len() {
        let left = saves.get(index).copied().flatten();
        let right = saves.get(index + 1).copied().flatten();
        let span = match (left, right) {
            (Some(left), Some(right)) if left <= right && right <= input.len() => {
                Some((left, right))
            }
            _ => None,
        };
        let text = span.and_then(|(left, right)| input.get(left..right).map(<[u16]>::to_vec));
        groups.push(text);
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

fn step_limit(code: usize, input_len: usize) -> u64 {
    let code = u64::try_from(code.max(1)).unwrap_or(u64::MAX);
    let n = u64::try_from(input_len.saturating_add(1)).unwrap_or(u64::MAX);
    code.saturating_mul(n)
        .saturating_mul(n)
        .saturating_mul(32)
        .saturating_add(100_000)
}

impl Compiler<'_> {
    /// Interns `\1` … so the emitted instruction carries a small target id
    /// instead of cloning the capture list at every step.
    fn numeric_target(&mut self, group: u16) -> u16 {
        if let Some(target) = self.numeric_targets.get(&group) {
            return *target;
        }
        let target = u16::try_from(self.targets.len()).unwrap_or(u16::MAX);
        self.targets.push(Box::from([group]));
        self.numeric_targets.insert(group, target);
        target
    }

    /// Interns `\k<name>`'s candidate captures.
    fn named_target(&mut self, slot: u16) -> Result<u16, RegexError> {
        if let Some(target) = self.named_targets.get(&slot) {
            return Ok(*target);
        }
        let Some(indices) = self.named_refs.get(usize::from(slot)) else {
            return Err(RegexError {
                message: "missing named backreference target".to_owned(),
                offset: None,
            });
        };
        let target = u16::try_from(self.targets.len()).map_err(|_| RegexError {
            message: "too many backreference targets".to_owned(),
            offset: None,
        })?;
        self.targets.push(indices.as_slice().into());
        self.named_targets.insert(slot, target);
        Ok(target)
    }

    fn emit(&mut self, ins: Ins) -> Result<u32, RegexError> {
        let pc = u32::try_from(self.code.len()).map_err(|_| RegexError {
            message: "pattern bytecode does not fit in u32".to_owned(),
            offset: None,
        })?;
        self.code.push(ins);
        Ok(pc)
    }

    fn here(&self) -> Result<u32, RegexError> {
        u32::try_from(self.code.len()).map_err(|_| RegexError {
            message: "pattern bytecode does not fit in u32".to_owned(),
            offset: None,
        })
    }

    fn node(&mut self, node: &Node) -> Result<(), RegexError> {
        check_stack()?;
        match &node.kind {
            Kind::Empty => Ok(()),
            Kind::Char(cp) => {
                let mods = self.mods;
                for unit in expand_units(*cp, self.flags.unicode_mode(), self.backward) {
                    self.emit(Ins::Char(unit, mods))?;
                }
                Ok(())
            }
            Kind::Dot => {
                let mods = self.mods;
                self.emit(Ins::Dot(mods))?;
                Ok(())
            }
            Kind::Class(class) => {
                let mods = self.mods;
                self.emit(Ins::Class(ClassMatcher::compile(class), mods))?;
                Ok(())
            }
            Kind::Anchor(kind) => {
                let mods = self.mods;
                self.emit(Ins::Anchor(*kind, mods))?;
                Ok(())
            }
            Kind::BackRef(group) => {
                let mods = self.mods;
                let target = self.numeric_target(*group);
                self.emit(Ins::BackRef(target, mods))?;
                Ok(())
            }
            Kind::NamedBackRef(slot) => {
                let mods = self.mods;
                let target = self.named_target(*slot)?;
                self.emit(Ins::BackRef(target, mods))?;
                Ok(())
            }
            Kind::Modifier { set, clear, body } => {
                // The modifier scopes over the body only — save/restore the
                // effective bitmask around the recursive emission.
                let saved = self.mods;
                self.mods = (self.mods | set) & !clear;
                let out = self.node(body);
                self.mods = saved;
                out
            }
            Kind::Concat(parts) => {
                for part in parts {
                    self.node(part)?;
                }
                Ok(())
            }
            Kind::Alt(parts) => self.alt(parts),
            Kind::Capture { index, body, .. } => {
                let start = index.saturating_mul(2);
                let end = start.saturating_add(1);
                let (open, close) = if self.swap_caps {
                    (end, start)
                } else {
                    (start, end)
                };
                self.emit(Ins::Save(open))?;
                self.node(body)?;
                self.emit(Ins::Save(close))?;
                Ok(())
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

    fn alt(&mut self, parts: &[Node]) -> Result<(), RegexError> {
        if parts.is_empty() {
            return Ok(());
        }
        let mut jumps = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            if index + 1 == parts.len() {
                self.node(part)?;
            } else {
                let split = self.emit(Ins::Split { prefer: 0, alt: 0 })?;
                let prefer = self.here()?;
                self.node(part)?;
                let jump = self.emit(Ins::Jump(0))?;
                jumps.push(jump);
                let alt_pc = self.here()?;
                if let Some(slot) = self
                    .code
                    .get_mut(usize::try_from(split).unwrap_or(usize::MAX))
                {
                    *slot = Ins::Split {
                        prefer,
                        alt: alt_pc,
                    };
                }
            }
        }
        let end = self.here()?;
        for jump in jumps {
            if let Some(slot) = self
                .code
                .get_mut(usize::try_from(jump).unwrap_or(usize::MAX))
            {
                *slot = Ins::Jump(end);
            }
        }
        Ok(())
    }

    fn repeat(
        &mut self,
        body: &Node,
        min: u128,
        max: Option<u128>,
        lazy: bool,
        min_saturates: bool,
    ) -> Result<(), RegexError> {
        let id = u16::try_from(self.counters).map_err(|_| RegexError {
            message: "too many quantifiers in one pattern".to_owned(),
            offset: None,
        })?;
        self.counters += 1;
        let min = if min_saturates { u128::MAX } else { min };
        let body_nullable = nullable(body);
        let enter = self.emit(Ins::CountEnter { id, choice: 0 })?;
        let choice = self.here()?;
        self.emit(Ins::CountChoice {
            id,
            min,
            max,
            lazy,
            body: 0,
            after: 0,
            nullable: body_nullable,
        })?;
        let body_pc = self.here()?;
        // ECMA-262 §22.2.2.3 RepeatMatcher step 4: every iteration starts from a
        // copy of the incoming captures with the body's own captures cleared.
        if let Some((low, high)) = capture_range(body) {
            self.emit(Ins::ClearCaps { low, high })?;
        }
        self.node(body)?;
        self.emit(Ins::CountNext {
            id,
            choice,
            min,
            max,
        })?;
        let after = self.here()?;
        if let Some(Ins::CountEnter { choice: hole, .. }) = self
            .code
            .get_mut(usize::try_from(enter).unwrap_or(usize::MAX))
        {
            *hole = choice;
        }
        if let Some(Ins::CountChoice {
            body: body_hole,
            after: after_hole,
            ..
        }) = self
            .code
            .get_mut(usize::try_from(choice).unwrap_or(usize::MAX))
        {
            *body_hole = body_pc;
            *after_hole = after;
        }
        Ok(())
    }

    fn look(&mut self, ahead: bool, positive: bool, body: &Node) -> Result<(), RegexError> {
        let jump = self.emit(Ins::Jump(0))?;
        let sub = self.here()?;
        let saved_backward = self.backward;
        let saved_swap = self.swap_caps;
        self.backward = !ahead;
        self.swap_caps = !ahead;
        if ahead {
            self.node(body)?;
        } else {
            let reversed = reverse_node(body);
            self.node(&reversed)?;
        }
        self.emit(Ins::Accept)?;
        self.backward = saved_backward;
        self.swap_caps = saved_swap;
        let after = self.here()?;
        if let Some(slot) = self
            .code
            .get_mut(usize::try_from(jump).unwrap_or(usize::MAX))
        {
            *slot = Ins::Jump(after);
        }
        self.emit(Ins::Look {
            positive,
            sub,
            backward: !ahead,
        })?;
        Ok(())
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
