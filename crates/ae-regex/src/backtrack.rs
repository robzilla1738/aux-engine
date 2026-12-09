//! Explicit-stack backtracker for patterns with backreferences, and for
//! quantifiers the linear automaton declines to unroll.
//!
//! Spec: ECMA-262 §22.2.2.7.2 (`BackreferenceMatcher`) and §22.2.2 (leftmost-first
//! alternatives, greedy quantifiers tried before shorter ones). An unmatched
//! backreference matches the empty string. Quantifier bodies that match empty
//! do not spin: an iteration that consumes nothing is discarded once the
//! minimum is satisfied (ECMA-262 §22.2.2.3 RepeatMatcher step 2.a) and
//! otherwise counts against the minimum without looping the counter, which
//! keeps a minimum above `u128` from hanging.

use std::collections::HashMap;

use crate::ast::{Anchor, Class, Kind, Node, capture_range, nullable};
use crate::text::{self, anchor_matches, class_matches, prev_atom, read_atom};
use crate::{Flags, Match, RegexError, flags_with_mods, initial_mods};

#[derive(Debug, Clone)]
enum Ins {
    /// Literal unit; the u8 is the effective `i`/`m`/`s` bitmask at this
    /// instruction — regexp modifiers scope those flags per-instruction.
    Char(u32, u8),
    Dot(u8),
    Class(Class, u8),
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

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
struct Thread {
    pc: u32,
    ip: usize,
    saves: Vec<Option<usize>>,
    counters: Vec<Ctr>,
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
        Ok(Self {
            code: compiler.code,
            flags,
            slots: usize::from(groups).saturating_add(1).saturating_mul(2),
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
            let thread = Thread {
                pc: 0,
                ip: index,
                saves: vec![None; self.slots],
                counters: vec![Ctr::fresh(); self.counters],
            };
            if let Some(done) = self.execute(thread, input, false, &mut steps, limit)? {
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
        mut thread: Thread,
        input: &[u16],
        backward: bool,
        steps: &mut u64,
        limit: u64,
    ) -> Result<Option<Thread>, RegexError> {
        let mut stack: Vec<Thread> = Vec::new();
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
                .get(usize::try_from(thread.pc).unwrap_or(usize::MAX))
                .cloned()
            else {
                if let Some(next) = stack.pop() {
                    thread = next;
                    continue;
                }
                return Ok(None);
            };
            match ins {
                Ins::Accept => return Ok(Some(thread)),
                Ins::Jump(target) => thread.pc = target,
                Ins::Split { prefer, alt } => {
                    let mut other = thread.clone();
                    other.pc = alt;
                    stack.push(other);
                    thread.pc = prefer;
                }
                Ins::Save(slot) => {
                    if let Some(cell) = thread.saves.get_mut(usize::from(slot)) {
                        *cell = Some(thread.ip);
                    }
                    thread.pc = thread.pc.saturating_add(1);
                }
                Ins::Char(cp, mods) => match eat_char(
                    input,
                    thread.ip,
                    cp,
                    flags_with_mods(self.flags, mods),
                    backward,
                ) {
                    Some(ip) => {
                        thread.ip = ip;
                        thread.pc = thread.pc.saturating_add(1);
                    }
                    None => {
                        thread = match stack.pop() {
                            Some(next) => next,
                            None => return Ok(None),
                        }
                    }
                },
                Ins::Dot(mods) => match eat_dot(
                    input,
                    thread.ip,
                    flags_with_mods(self.flags, mods),
                    backward,
                ) {
                    Some(ip) => {
                        thread.ip = ip;
                        thread.pc = thread.pc.saturating_add(1);
                    }
                    None => {
                        thread = match stack.pop() {
                            Some(next) => next,
                            None => return Ok(None),
                        }
                    }
                },
                Ins::Class(class, mods) => {
                    match eat_class(
                        input,
                        thread.ip,
                        &class,
                        flags_with_mods(self.flags, mods),
                        backward,
                    ) {
                        Some(ip) => {
                            thread.ip = ip;
                            thread.pc = thread.pc.saturating_add(1);
                        }
                        None => {
                            thread = match stack.pop() {
                                Some(next) => next,
                                None => return Ok(None),
                            }
                        }
                    }
                }
                Ins::Anchor(kind, mods) => {
                    if anchor_matches(kind, input, thread.ip, flags_with_mods(self.flags, mods)) {
                        thread.pc = thread.pc.saturating_add(1);
                    } else if let Some(next) = stack.pop() {
                        thread = next;
                    } else {
                        return Ok(None);
                    }
                }
                Ins::BackRef(target, mods) => {
                    let candidates = self
                        .targets
                        .get(usize::from(target))
                        .map_or(&[][..], |list| &list[..]);
                    match eat_backref(
                        input,
                        thread.ip,
                        candidates,
                        &thread.saves,
                        flags_with_mods(self.flags, mods),
                        backward,
                    ) {
                        Some(ip) => {
                            thread.ip = ip;
                            thread.pc = thread.pc.saturating_add(1);
                        }
                        None => {
                            thread = match stack.pop() {
                                Some(next) => next,
                                None => return Ok(None),
                            }
                        }
                    }
                }
                Ins::ClearCaps { low, high } => {
                    // Group `i` owns save slots `2i` (start) and `2i + 1` (end).
                    let mut slot = usize::from(low).saturating_mul(2);
                    let end = usize::from(high).saturating_add(1).saturating_mul(2);
                    while slot < end {
                        if let Some(cell) = thread.saves.get_mut(slot) {
                            *cell = None;
                        }
                        slot = slot.saturating_add(1);
                    }
                    thread.pc = thread.pc.saturating_add(1);
                }
                Ins::CountEnter { id, choice } => {
                    if let Some(ctr) = thread.counters.get_mut(usize::from(id)) {
                        ctr.count = 0;
                        ctr.seen = false;
                        ctr.last_ip = thread.ip;
                    }
                    thread.pc = choice;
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
                    let (count, remaining) = counter_view(&thread, id, input.len(), backward);
                    if !nullable && count.saturating_add(remaining) < min {
                        thread = match stack.pop() {
                            Some(next) => next,
                            None => return Ok(None),
                        };
                        continue;
                    }
                    let can_take = max.is_none_or(|bound| count < bound);
                    let can_leave = count >= min;
                    if lazy {
                        if can_leave {
                            if can_take {
                                let mut alt = thread.clone();
                                alt.pc = body;
                                stack.push(alt);
                            }
                            thread.pc = after;
                        } else if can_take {
                            thread.pc = body;
                        } else if let Some(next) = stack.pop() {
                            thread = next;
                        } else {
                            return Ok(None);
                        }
                    } else if can_take {
                        if can_leave {
                            let mut alt = thread.clone();
                            alt.pc = after;
                            stack.push(alt);
                        }
                        thread.pc = body;
                    } else if can_leave {
                        thread.pc = after;
                    } else if let Some(next) = stack.pop() {
                        thread = next;
                    } else {
                        return Ok(None);
                    }
                }
                Ins::CountNext {
                    id,
                    choice,
                    min,
                    max,
                } => {
                    let ip = thread.ip;
                    let Some(ctr) = thread.counters.get_mut(usize::from(id)) else {
                        thread = match stack.pop() {
                            Some(next) => next,
                            None => return Ok(None),
                        };
                        continue;
                    };
                    let progressed = ip != ctr.last_ip;
                    if progressed {
                        ctr.count = ctr.count.saturating_add(1);
                        ctr.last_ip = ip;
                        thread.pc = choice;
                        continue;
                    }
                    // An iteration that consumed nothing. ECMA-262 §22.2.2.3
                    // RepeatMatcher step 2.a discards it once this invocation's
                    // minimum is already satisfied: the iteration fails, and
                    // the exit branch pushed by CountChoice — which holds the
                    // state from before the iteration — carries the captures.
                    if ctr.count >= min {
                        thread = match stack.pop() {
                            Some(next) => next,
                            None => return Ok(None),
                        };
                        continue;
                    }
                    // The minimum is still owed. Count the empty iteration and
                    // retry, which explores any non-empty alternatives the body
                    // has left; the retry is bounded because the next empty
                    // iteration satisfies the minimum.
                    let mut count = min;
                    if let Some(bound) = max {
                        if ctr.count >= bound {
                            thread = match stack.pop() {
                                Some(next) => next,
                                None => return Ok(None),
                            };
                            continue;
                        }
                        count = count.min(bound);
                    }
                    ctr.count = count;
                    ctr.last_ip = ip;
                    ctr.seen = true;
                    thread.pc = choice;
                }
                Ins::Look {
                    positive,
                    sub,
                    backward: look_back,
                } => {
                    let saved_ip = thread.ip;
                    let saved_saves = thread.saves.clone();
                    let mut nested = thread.clone();
                    nested.pc = sub;
                    let found = self.execute(nested, input, look_back, steps, limit)?;
                    let ok = found.is_some();
                    if ok == positive {
                        if positive {
                            if let Some(done) = found {
                                thread.saves = done.saves;
                            }
                        } else {
                            thread.saves = saved_saves;
                        }
                        thread.ip = saved_ip;
                        thread.pc = thread.pc.saturating_add(1);
                    } else if let Some(next) = stack.pop() {
                        thread = next;
                    } else {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

fn counter_view(thread: &Thread, id: u16, len: usize, backward: bool) -> (u128, u128) {
    let count = thread
        .counters
        .get(usize::from(id))
        .map(|ctr| ctr.count)
        .unwrap_or(0);
    // A backward matcher (lookbehind body) consumes toward index zero, so the
    // input it can still take is the prefix, not the suffix.
    let left = if backward {
        thread.ip
    } else {
        len.saturating_sub(thread.ip)
    };
    (count, u128::try_from(left).unwrap_or(u128::MAX))
}

fn eat_char(input: &[u16], ip: usize, cp: u32, flags: Flags, backward: bool) -> Option<usize> {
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
    if backward {
        let (cp, n) = prev_atom(input, ip, flags.unicode_mode())?;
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
    class: &Class,
    flags: Flags,
    backward: bool,
) -> Option<usize> {
    if backward {
        let (cp, n) = prev_atom(input, ip, flags.unicode_mode())?;
        class_matches(class, cp, flags).then_some(ip.checked_sub(n)?)
    } else {
        let (cp, n) = read_atom(input, ip, flags.unicode_mode())?;
        class_matches(class, cp, flags).then_some(ip.checked_add(n)?)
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
                self.emit(Ins::Class(class.clone(), mods))?;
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
