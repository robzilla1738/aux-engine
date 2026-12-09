#![forbid(unsafe_code)]

//! UAX #9 bidirectional resolution using ICU4X `Bidi_Class`.
//!
//! CSS Writing Modes 4 §2 derives the paragraph embedding level from `direction`
//! (rules P2 and P3 are skipped) except for `unicode-bidi: plaintext`, which
//! leaves the level to P2/P3. The CSS values are the X1 wrappers: `embed`
//! (LRE/RLE … PDF), `isolate` (LRI/RLI … PDI), `bidi-override` (LRO/RLO …
//! PDF), and `isolate-override` (LRI/RLI, LRO/RLO, PDF … PDI).
//!
//! Rules applied per paragraph: P1–P3, X1–X10, W1–W7, N0–N2, I1–I2, and L1.
//! L2–L4 (reordering and mirroring) belong to the caller. Characters removed
//! by X9 (embedding controls and BN) are retained in the result, as X9
//! permits; each takes the level of the preceding character, or the paragraph
//! level when the paragraph starts with one (§5.2 leaves this to the
//! implementation).

use icu_properties::props::{
    BidiClass, BidiMirroringGlyph, BidiPairedBracketType, EnumeratedProperty,
};
use icu_properties::{CodePointMapData, CodePointMapDataBorrowed};

/// CSS `direction` as a paragraph base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseDirection {
    /// `direction: ltr`, paragraph level 0.
    Ltr,
    /// `direction: rtl`, paragraph level 1.
    Rtl,
}

/// CSS `unicode-bidi` values that change the algorithm.
///
/// Spec: CSS Writing Modes 4 §2.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnicodeBidi {
    /// Paragraph base only.
    #[default]
    Normal,
    /// Wrap with LRE/RLE … PDF.
    Embed,
    /// Wrap with LRI/RLI … PDI.
    Isolate,
    /// Wrap with LRO/RLO … PDF.
    Override,
    /// Isolate plus an override inside it.
    IsolateOverride,
    /// UAX #9 P2/P3 per paragraph. CSS `direction` does not set the base.
    Plaintext,
}

/// Inputs to [`resolved_levels`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BidiParams {
    /// Used when `unicode_bidi` is not [`UnicodeBidi::Plaintext`].
    pub base: BaseDirection,
    /// Element's `unicode-bidi`.
    pub unicode_bidi: UnicodeBidi,
}

impl BidiParams {
    #[must_use]
    pub const fn new(base: BaseDirection) -> Self {
        Self {
            base,
            unicode_bidi: UnicodeBidi::Normal,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Override {
    None,
    Left,
    Right,
}

struct StackEntry {
    level: u8,
    status: Override,
    isolate: bool,
}

struct Unit {
    ch: char,
    class: BidiClass,
    original: BidiClass,
    level: u8,
    removed: bool,
}

/// UAX #9 BD2: the maximum explicit embedding depth.
const MAX_DEPTH: u8 = 125;

/// UAX #9 BD16: the fixed-size paired bracket stack.
const BRACKET_DEPTH: usize = 63;

/// One resolved embedding level per Unicode scalar, in logical order.
///
/// Levels follow I1/I2. Embedding controls inserted for `unicode-bidi` are not
/// included in the result. Each hard paragraph break (`Bidi_Class` B, including
/// CRLF) is resolved as its own paragraph (P1, X8) and takes the paragraph
/// level (L1).
#[must_use]
pub fn resolved_levels(text: &str, params: BidiParams) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.chars().count());
    let mut start = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((byte, ch)) = chars.next() {
        if BidiClass::for_char(ch) != BidiClass::ParagraphSeparator {
            continue;
        }
        let mut end = byte + ch.len_utf8();
        if ch == '\r'
            && let Some(&(next_byte, '\n')) = chars.peek()
        {
            end = next_byte + '\n'.len_utf8();
            chars.next();
        }
        push_paragraph(&text[start..byte], &text[byte..end], params, &mut out);
        start = end;
    }
    if start < text.len() {
        push_paragraph(&text[start..], "", params, &mut out);
    }
    out
}

/// Resolves one paragraph plus its terminating separator (P1).
fn push_paragraph(content: &str, separator: &str, params: BidiParams, out: &mut Vec<u8>) {
    let base = paragraph_level(content, params);
    let (wrapped, prefix) = wrap_controls(content, params);
    let levels = resolve_paragraph(&wrapped, base);
    let skip = prefix.chars().count();
    out.extend(levels.into_iter().skip(skip).take(content.chars().count()));
    for _ in 0..separator.chars().count() {
        out.push(base);
    }
}

/// X1–X10 and L1 for one paragraph (the caller splits at paragraph breaks).
fn resolve_paragraph(text: &str, base: u8) -> Vec<u8> {
    let mut units = explicit_levels(text, base);
    for sequence in isolating_runs(&units, base) {
        resolve_sequence(&mut units, &sequence);
    }
    apply_l1(&mut units, base);
    assign_removed_levels(&mut units, base);
    units.into_iter().map(|unit| unit.level).collect()
}

/// The wrappers of CSS Writing Modes 4 §2.1 in rule X1 terms.
fn wrap_controls(text: &str, params: BidiParams) -> (String, String) {
    let rtl = params.base == BaseDirection::Rtl;
    let (prefix, suffix) = match params.unicode_bidi {
        UnicodeBidi::Normal | UnicodeBidi::Plaintext => ("", ""),
        UnicodeBidi::Embed => {
            if rtl {
                ("\u{202B}", "\u{202C}")
            } else {
                ("\u{202A}", "\u{202C}")
            }
        }
        UnicodeBidi::Isolate => {
            if rtl {
                ("\u{2067}", "\u{2069}")
            } else {
                ("\u{2066}", "\u{2069}")
            }
        }
        UnicodeBidi::Override => {
            if rtl {
                ("\u{202E}", "\u{202C}")
            } else {
                ("\u{202D}", "\u{202C}")
            }
        }
        UnicodeBidi::IsolateOverride => {
            if rtl {
                ("\u{2067}\u{202E}", "\u{202C}\u{2069}")
            } else {
                ("\u{2066}\u{202D}", "\u{202C}\u{2069}")
            }
        }
    };
    (format!("{prefix}{text}{suffix}"), prefix.to_owned())
}

/// P2/P3 for `plaintext`, otherwise the CSS `direction` base.
fn paragraph_level(paragraph: &str, params: BidiParams) -> u8 {
    if params.unicode_bidi != UnicodeBidi::Plaintext {
        return u8::from(params.base == BaseDirection::Rtl);
    }
    first_strong_level(paragraph).unwrap_or(0)
}

/// P2: the first strong type, skipping isolate contents.
fn first_strong_level(text: &str) -> Option<u8> {
    let chars: Vec<char> = text.chars().collect();
    first_strong_level_chars(&chars)
}

fn first_strong_level_chars(chars: &[char]) -> Option<u8> {
    let mut index = 0;
    while index < chars.len() {
        let class = BidiClass::for_char(chars[index]);
        if is_isolate_initiator(class) {
            index = skip_isolate(chars, index);
            continue;
        }
        if class == BidiClass::LeftToRight {
            return Some(0);
        }
        if class == BidiClass::RightToLeft || class == BidiClass::ArabicLetter {
            return Some(1);
        }
        index += 1;
    }
    None
}

/// BD9 applied to `start`; returns the index just past the matching PDI.
fn skip_isolate(chars: &[char], start: usize) -> usize {
    let mut depth = 1usize;
    let mut index = start + 1;
    while index < chars.len() {
        let class = BidiClass::for_char(chars[index]);
        if is_isolate_initiator(class) {
            depth += 1;
        } else if class == BidiClass::PopDirectionalIsolate {
            depth -= 1;
            if depth == 0 {
                return index + 1;
            }
        }
        index += 1;
    }
    chars.len()
}

/// Rule X1: assigns explicit levels and override classes to every character.
fn explicit_levels(text: &str, base: u8) -> Vec<Unit> {
    let mut stack = vec![StackEntry {
        level: base,
        status: Override::None,
        isolate: false,
    }];
    let mut overflow_isolate = 0u32;
    let mut overflow_embedding = 0u32;
    let mut valid_isolate = 0u32;
    let chars: Vec<char> = text.chars().collect();
    let mut units = Vec::with_capacity(chars.len());
    for (index, ch) in chars.iter().enumerate() {
        let original = BidiClass::for_char(*ch);
        let mut unit = Unit {
            ch: *ch,
            class: original,
            original,
            level: stack_level(&stack, base),
            removed: original == BidiClass::BoundaryNeutral,
        };
        let mut levels = LevelStack {
            stack: &mut stack,
            overflow_isolate: &mut overflow_isolate,
            overflow_embedding: &mut overflow_embedding,
            valid_isolate: &mut valid_isolate,
        };
        apply_explicit(original, &chars, index, &mut unit, &mut levels);
        units.push(unit);
    }
    units
}

/// The directional status stack and its overflow counters (X1).
struct LevelStack<'a> {
    stack: &'a mut Vec<StackEntry>,
    overflow_isolate: &'a mut u32,
    overflow_embedding: &'a mut u32,
    valid_isolate: &'a mut u32,
}

fn directional_push(class: BidiClass) -> Option<(bool, Override, bool)> {
    match class {
        BidiClass::RightToLeftEmbedding => Some((false, Override::None, true)),
        BidiClass::LeftToRightEmbedding => Some((false, Override::None, false)),
        BidiClass::RightToLeftOverride => Some((false, Override::Right, true)),
        BidiClass::LeftToRightOverride => Some((false, Override::Left, false)),
        BidiClass::RightToLeftIsolate => Some((true, Override::None, true)),
        BidiClass::LeftToRightIsolate => Some((true, Override::None, false)),
        _ => None,
    }
}

fn apply_explicit(
    class: BidiClass,
    chars: &[char],
    index: usize,
    unit: &mut Unit,
    levels: &mut LevelStack<'_>,
) {
    // X6 and X9: BN keeps its class and is removed for the remaining rules.
    if class == BidiClass::BoundaryNeutral {
        return;
    }
    if let Some((isolate, status, odd)) = directional_push(class) {
        if isolate {
            // X5a/X5b: an override resets the initiator's own type.
            reset_override_class(levels.stack, unit);
        }
        let pushed = push_embedding(levels, unit, isolate, status, odd);
        if isolate && pushed {
            *levels.valid_isolate = (*levels.valid_isolate).saturating_add(1);
        }
        return;
    }
    if class == BidiClass::FirstStrongIsolate {
        // X5c: FSI behaves as RLI when P2/P3 inside the isolate yield level 1.
        reset_override_class(levels.stack, unit);
        let odd = first_strong_level_chars(isolate_content(chars, index)) == Some(1);
        let pushed = push_embedding(levels, unit, true, Override::None, odd);
        if pushed {
            *levels.valid_isolate = (*levels.valid_isolate).saturating_add(1);
        }
        return;
    }
    if class == BidiClass::PopDirectionalIsolate {
        pop_isolate(levels, unit);
        return;
    }
    if class == BidiClass::PopDirectionalFormat {
        pop_embedding(levels, unit);
        return;
    }
    apply_override(levels.stack, unit);
}

/// The characters between the isolate initiator at `start` and its matching
/// PDI, or to the end of the paragraph when there is none (BD9).
fn isolate_content(chars: &[char], start: usize) -> &[char] {
    let mut depth = 0usize;
    let mut index = start + 1;
    while index < chars.len() {
        let class = BidiClass::for_char(chars[index]);
        if is_isolate_initiator(class) {
            depth += 1;
        } else if class == BidiClass::PopDirectionalIsolate {
            if depth == 0 {
                return &chars[start + 1..index];
            }
            depth -= 1;
        }
        index += 1;
    }
    &chars[start + 1..]
}

/// X2–X5, X5a–X5c: pushes a new level when the depth limit allows it.
fn push_embedding(
    levels: &mut LevelStack<'_>,
    unit: &mut Unit,
    isolate: bool,
    status: Override,
    odd: bool,
) -> bool {
    let current = stack_level(levels.stack, 0);
    let next = if odd {
        next_odd(current)
    } else {
        next_even(current)
    };
    let valid =
        next <= MAX_DEPTH && *levels.overflow_isolate == 0 && *levels.overflow_embedding == 0;
    if valid {
        levels.stack.push(StackEntry {
            level: next,
            status,
            isolate,
        });
    } else if isolate {
        *levels.overflow_isolate = (*levels.overflow_isolate).saturating_add(1);
    } else if *levels.overflow_isolate == 0 {
        *levels.overflow_embedding = (*levels.overflow_embedding).saturating_add(1);
    }
    // X9 removes embedding controls; isolate initiators stay for X10.
    unit.removed = !isolate;
    valid
}

/// X6a: terminates the matching isolate and any embeddings nested inside it.
fn pop_isolate(levels: &mut LevelStack<'_>, unit: &mut Unit) {
    if *levels.overflow_isolate > 0 {
        *levels.overflow_isolate -= 1;
    } else if *levels.valid_isolate > 0 {
        *levels.overflow_embedding = 0;
        while levels.stack.len() > 1 && levels.stack.last().is_some_and(|entry| !entry.isolate) {
            levels.stack.pop();
        }
        levels.stack.pop();
        *levels.valid_isolate -= 1;
    }
    unit.level = stack_level(levels.stack, 0);
    reset_override_class(levels.stack, unit);
}

/// X7: terminates the matching embedding or override.
fn pop_embedding(levels: &mut LevelStack<'_>, unit: &mut Unit) {
    unit.removed = true;
    if *levels.overflow_isolate > 0 {
        unit.level = stack_level(levels.stack, 0);
        return;
    }
    if *levels.overflow_embedding > 0 {
        *levels.overflow_embedding -= 1;
        unit.level = stack_level(levels.stack, 0);
        return;
    }
    if levels.stack.len() > 1 && levels.stack.last().is_some_and(|entry| !entry.isolate) {
        levels.stack.pop();
    }
    unit.level = stack_level(levels.stack, 0);
}

/// X6: applies the active override status, if any.
fn apply_override(stack: &[StackEntry], unit: &mut Unit) {
    let Some(top) = stack.last() else {
        return;
    };
    unit.level = top.level;
    match top.status {
        Override::Left => unit.class = BidiClass::LeftToRight,
        Override::Right => unit.class = BidiClass::RightToLeft,
        Override::None => {}
    }
}

/// X5a/X5b/X6a: resets the character type of an isolate control.
fn reset_override_class(stack: &[StackEntry], unit: &mut Unit) {
    match stack.last().map(|entry| entry.status) {
        Some(Override::Left) => unit.class = BidiClass::LeftToRight,
        Some(Override::Right) => unit.class = BidiClass::RightToLeft,
        _ => {}
    }
}

fn stack_level(stack: &[StackEntry], fallback: u8) -> u8 {
    stack.last().map_or(fallback, |entry| entry.level)
}

fn next_even(level: u8) -> u8 {
    level.saturating_add(2 - (level % 2))
}

fn next_odd(level: u8) -> u8 {
    level.saturating_add(1 + (level % 2))
}

struct RunSeq {
    indices: Vec<usize>,
    sos: BidiClass,
    eos: BidiClass,
}

/// X9/X10: level runs over the characters that survive X9.
fn level_runs(units: &[Unit]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut current: Option<u8> = None;
    for (index, unit) in units.iter().enumerate() {
        if unit.removed {
            continue;
        }
        if current == Some(unit.level) {
            if let Some(run) = runs.last_mut() {
                run.push(index);
            }
        } else {
            runs.push(vec![index]);
            current = Some(unit.level);
        }
    }
    runs
}

/// BD13: level runs chained through matching isolate initiators and PDIs.
fn isolating_runs(units: &[Unit], base: u8) -> Vec<RunSeq> {
    let runs = level_runs(units);
    let mut owner = vec![usize::MAX; units.len()];
    for (run_index, run) in runs.iter().enumerate() {
        for index in run {
            owner[*index] = run_index;
        }
    }
    let mut used = vec![false; runs.len()];
    let mut sequences = Vec::with_capacity(runs.len());
    for run_index in 0..runs.len() {
        if used[run_index] {
            continue;
        }
        used[run_index] = true;
        let mut chain = vec![run_index];
        loop {
            let last_run = *chain.last().unwrap_or(&run_index);
            let run = &runs[last_run];
            let last = run[run.len() - 1];
            if !is_isolate_initiator(units[last].original) {
                break;
            }
            let Some(pdi) = matching_pdi(units, last) else {
                break;
            };
            let next = owner[pdi];
            if next == usize::MAX || used[next] || runs[next][0] != pdi {
                break;
            }
            used[next] = true;
            chain.push(next);
        }
        let indices = chain
            .iter()
            .flat_map(|run| runs[*run].iter().copied())
            .collect::<Vec<_>>();
        let sos = sos_class(units, &indices, base);
        let eos = eos_class(units, &indices, base);
        sequences.push(RunSeq { indices, sos, eos });
    }
    sequences
}

/// X10: compares the first level with the preceding character's level.
fn sos_class(units: &[Unit], indices: &[usize], base: u8) -> BidiClass {
    let first = indices[0];
    let level = units[first]
        .level
        .max(previous_level(units, first).unwrap_or(base));
    dir_of_level(level)
}

/// X10: compares the last level with the following character's level. A
/// trailing isolate initiator without a matching PDI compares with the
/// paragraph level instead of the isolated content.
fn eos_class(units: &[Unit], indices: &[usize], base: u8) -> BidiClass {
    let last = indices[indices.len() - 1];
    let neighbor = if is_isolate_initiator(units[last].original) {
        None
    } else {
        next_level(units, last)
    };
    let level = units[last].level.max(neighbor.unwrap_or(base));
    dir_of_level(level)
}

fn dir_of_level(level: u8) -> BidiClass {
    if level.is_multiple_of(2) {
        BidiClass::LeftToRight
    } else {
        BidiClass::RightToLeft
    }
}

fn previous_level(units: &[Unit], index: usize) -> Option<u8> {
    units[..index]
        .iter()
        .rev()
        .find(|unit| !unit.removed)
        .map(|unit| unit.level)
}

fn next_level(units: &[Unit], index: usize) -> Option<u8> {
    units
        .get(index + 1..)?
        .iter()
        .find(|unit| !unit.removed)
        .map(|unit| unit.level)
}

/// BD9: the matching PDI of the isolate initiator at `start`.
fn matching_pdi(units: &[Unit], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (index, unit) in units.iter().enumerate().skip(start + 1) {
        if unit.removed {
            continue;
        }
        if is_isolate_initiator(unit.original) {
            depth += 1;
        } else if unit.original == BidiClass::PopDirectionalIsolate {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// X10, W1–W7, N0–N2, and I1–I2 for one isolating run sequence.
fn resolve_sequence(units: &mut [Unit], sequence: &RunSeq) {
    let Some(first) = sequence.indices.first().copied() else {
        return;
    };
    let mut classes: Vec<BidiClass> = sequence
        .indices
        .iter()
        .map(|index| units[*index].class)
        .collect();
    weak_rules(&mut classes, sequence.sos);
    let embedding = dir_of_level(units[first].level);
    bracket_rule(units, sequence, &mut classes, embedding);
    neutral_rules(&mut classes, sequence.sos, sequence.eos, embedding);
    for (slot, index) in sequence.indices.iter().enumerate() {
        units[*index].class = classes[slot];
        units[*index].level = implicit_level(units[*index].level, classes[slot]);
    }
}

fn weak_rules(classes: &mut [BidiClass], sos: BidiClass) {
    w1(classes, sos);
    w2(classes, sos);
    w3(classes);
    w4(classes);
    w5(classes);
    w6(classes);
    w7(classes, sos);
}

fn w1(classes: &mut [BidiClass], sos: BidiClass) {
    let mut previous = sos;
    for class in classes.iter_mut() {
        if *class == BidiClass::NonspacingMark {
            *class = previous;
        } else {
            previous = *class;
        }
    }
}

fn w2(classes: &mut [BidiClass], sos: BidiClass) {
    for index in 0..classes.len() {
        if classes[index] != BidiClass::EuropeanNumber {
            continue;
        }
        if previous_strong(classes, index, sos) == BidiClass::ArabicLetter {
            classes[index] = BidiClass::ArabicNumber;
        }
    }
}

fn w3(classes: &mut [BidiClass]) {
    for class in classes.iter_mut() {
        if *class == BidiClass::ArabicLetter {
            *class = BidiClass::RightToLeft;
        }
    }
}

fn w4(classes: &mut [BidiClass]) {
    for index in 1..classes.len().saturating_sub(1) {
        let prev = classes[index - 1];
        let next = classes[index + 1];
        if classes[index] == BidiClass::EuropeanSeparator
            && prev == BidiClass::EuropeanNumber
            && next == BidiClass::EuropeanNumber
        {
            classes[index] = BidiClass::EuropeanNumber;
        }
        if classes[index] == BidiClass::CommonSeparator
            && prev == next
            && (prev == BidiClass::EuropeanNumber || prev == BidiClass::ArabicNumber)
        {
            classes[index] = prev;
        }
    }
}

fn w5(classes: &mut [BidiClass]) {
    let mut index = 0;
    while index < classes.len() {
        if classes[index] != BidiClass::EuropeanTerminator {
            index += 1;
            continue;
        }
        let start = index;
        while index < classes.len() && classes[index] == BidiClass::EuropeanTerminator {
            index += 1;
        }
        let touches_en = start > 0 && classes[start - 1] == BidiClass::EuropeanNumber
            || index < classes.len() && classes[index] == BidiClass::EuropeanNumber;
        if touches_en {
            for slot in &mut classes[start..index] {
                *slot = BidiClass::EuropeanNumber;
            }
        }
    }
}

fn w6(classes: &mut [BidiClass]) {
    for class in classes.iter_mut() {
        if matches!(
            *class,
            BidiClass::EuropeanSeparator
                | BidiClass::EuropeanTerminator
                | BidiClass::CommonSeparator
        ) {
            *class = BidiClass::OtherNeutral;
        }
    }
}

fn w7(classes: &mut [BidiClass], sos: BidiClass) {
    for index in 0..classes.len() {
        if classes[index] == BidiClass::EuropeanNumber
            && previous_strong(classes, index, sos) == BidiClass::LeftToRight
        {
            classes[index] = BidiClass::LeftToRight;
        }
    }
}

fn previous_strong(classes: &[BidiClass], index: usize, sos: BidiClass) -> BidiClass {
    for class in classes[..index].iter().rev() {
        if is_strong(*class) {
            return *class;
        }
    }
    sos
}

/// N0: resolves paired brackets in the logical order of their opening
/// bracket, including the context-sensitive opposite-direction case and the
/// nonspacing marks that follow a bracket which changed type.
fn bracket_rule(
    units: &[Unit],
    sequence: &RunSeq,
    classes: &mut [BidiClass],
    embedding: BidiClass,
) {
    let brackets = CodePointMapData::<BidiMirroringGlyph>::new();
    let mut stack: Vec<(usize, char)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (slot, index) in sequence.indices.iter().enumerate() {
        if classes[slot] != BidiClass::OtherNeutral {
            continue;
        }
        let Some(ch) = units.get(*index).map(|unit| unit.ch) else {
            continue;
        };
        let (kind, mate) = bracket_of(brackets, ch);
        match kind {
            BidiPairedBracketType::Open => {
                if stack.len() >= BRACKET_DEPTH {
                    // BD16: a full stack abandons all pairs in the sequence.
                    return;
                }
                let Some(mate) = mate else {
                    continue;
                };
                stack.push((slot, mate));
            }
            BidiPairedBracketType::Close => {
                let Some(position) = stack
                    .iter()
                    .rposition(|(_, mate)| brackets_match(*mate, ch))
                else {
                    continue;
                };
                let (open, _) = stack[position];
                stack.truncate(position);
                pairs.push((open, slot));
            }
            _ => {}
        }
    }
    pairs.sort_unstable_by_key(|(open, _)| *open);
    for (open, close) in pairs {
        assign_bracket_pair(units, sequence, classes, open, close, embedding);
    }
}

/// BD14/BD15 bracket type and, for opening brackets, the expected closing
/// bracket. ASCII avoids an ICU4X lookup for the common case.
fn bracket_of(
    brackets: CodePointMapDataBorrowed<'_, BidiMirroringGlyph>,
    ch: char,
) -> (BidiPairedBracketType, Option<char>) {
    match ch {
        '(' => (BidiPairedBracketType::Open, Some(')')),
        '[' => (BidiPairedBracketType::Open, Some(']')),
        '{' => (BidiPairedBracketType::Open, Some('}')),
        ')' => (BidiPairedBracketType::Close, Some('(')),
        ']' => (BidiPairedBracketType::Close, Some('[')),
        '}' => (BidiPairedBracketType::Close, Some('{')),
        _ if ch.is_ascii() => (BidiPairedBracketType::None, None),
        _ => {
            let glyph = brackets.get(ch);
            (glyph.paired_bracket_type, glyph.mirroring_glyph)
        }
    }
}

/// Canonical equivalence of U+3008/U+2329 and U+3009/U+232A (BD16).
fn brackets_match(mate: char, close: char) -> bool {
    canonical_bracket(mate) == canonical_bracket(close)
}

fn canonical_bracket(ch: char) -> char {
    match ch {
        '\u{2329}' => '\u{3008}',
        '\u{232A}' => '\u{3009}',
        other => other,
    }
}

fn assign_bracket_pair(
    units: &[Unit],
    sequence: &RunSeq,
    classes: &mut [BidiClass],
    open: usize,
    close: usize,
    embedding: BidiClass,
) {
    let opposite = opposite_of(embedding);
    let inside = &classes[open + 1..close];
    let target = if inside
        .iter()
        .any(|class| as_bracket_strong(*class) == Some(embedding))
    {
        embedding
    } else if inside
        .iter()
        .any(|class| as_bracket_strong(*class) == Some(opposite))
    {
        // N0 c: context only holds when the preceding strong type is also
        // opposite to the embedding direction.
        if preceding_strong_slot(classes, open, sequence.sos) == opposite {
            opposite
        } else {
            embedding
        }
    } else {
        return;
    };
    set_bracket_type(units, sequence, classes, open, target);
    set_bracket_type(units, sequence, classes, close, target);
}

/// Sets a bracket slot and any original nonspacing marks that follow it.
fn set_bracket_type(
    units: &[Unit],
    sequence: &RunSeq,
    classes: &mut [BidiClass],
    slot: usize,
    target: BidiClass,
) {
    classes[slot] = target;
    let following = &sequence.indices[slot + 1..];
    for (class, index) in classes[slot + 1..].iter_mut().zip(following) {
        if units[*index].original != BidiClass::NonspacingMark {
            break;
        }
        *class = target;
    }
}

/// N0 treats EN and AN as R, and only strong types participate.
fn as_bracket_strong(class: BidiClass) -> Option<BidiClass> {
    match class {
        BidiClass::LeftToRight => Some(BidiClass::LeftToRight),
        BidiClass::RightToLeft | BidiClass::EuropeanNumber | BidiClass::ArabicNumber => {
            Some(BidiClass::RightToLeft)
        }
        _ => None,
    }
}

fn opposite_of(class: BidiClass) -> BidiClass {
    if class == BidiClass::LeftToRight {
        BidiClass::RightToLeft
    } else {
        BidiClass::LeftToRight
    }
}

fn preceding_strong_slot(classes: &[BidiClass], slot: usize, sos: BidiClass) -> BidiClass {
    for class in classes[..slot].iter().rev() {
        match as_bracket_strong(*class) {
            Some(BidiClass::LeftToRight) => return BidiClass::LeftToRight,
            Some(_) => return BidiClass::RightToLeft,
            None => {}
        }
    }
    sos
}

/// N1/N2: neutral and isolate formatting characters take the surrounding
/// strong direction, or the embedding direction when the two sides differ.
fn neutral_rules(classes: &mut [BidiClass], sos: BidiClass, eos: BidiClass, embedding: BidiClass) {
    let mut index = 0;
    while index < classes.len() {
        if !is_neutral(classes[index]) {
            index += 1;
            continue;
        }
        let start = index;
        while index < classes.len() && is_neutral(classes[index]) {
            index += 1;
        }
        let prev = if start == 0 {
            sos
        } else {
            number_as_right(classes[start - 1])
        };
        let next = if index >= classes.len() {
            eos
        } else {
            number_as_right(classes[index])
        };
        let direction = if prev == next && is_strong(prev) {
            prev
        } else {
            embedding
        };
        for slot in &mut classes[start..index] {
            *slot = direction;
        }
    }
}

fn number_as_right(class: BidiClass) -> BidiClass {
    if class == BidiClass::EuropeanNumber || class == BidiClass::ArabicNumber {
        BidiClass::RightToLeft
    } else {
        class
    }
}

/// I1/I2.
fn implicit_level(level: u8, class: BidiClass) -> u8 {
    if level.is_multiple_of(2) {
        match class {
            BidiClass::RightToLeft => level.saturating_add(1),
            BidiClass::EuropeanNumber | BidiClass::ArabicNumber => level.saturating_add(2),
            _ => level,
        }
    } else if class == BidiClass::LeftToRight
        || class == BidiClass::EuropeanNumber
        || class == BidiClass::ArabicNumber
    {
        level.saturating_add(1)
    } else {
        level
    }
}

/// L1: separators, and whitespace or isolate controls before them or at the
/// end of the line, take the paragraph level.
fn apply_l1(units: &mut [Unit], base: u8) {
    let separators: Vec<usize> = units
        .iter()
        .enumerate()
        .filter(|(_, unit)| is_line_separator(unit.original))
        .map(|(index, _)| index)
        .collect();
    for index in separators {
        units[index].level = base;
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            if units[cursor].removed {
                continue;
            }
            if !is_l1_whitespace(units[cursor].original) {
                break;
            }
            units[cursor].level = base;
        }
    }
    for unit in units.iter_mut().rev() {
        if unit.removed {
            continue;
        }
        if !is_l1_whitespace(unit.original) {
            break;
        }
        unit.level = base;
    }
}

fn is_line_separator(class: BidiClass) -> bool {
    class == BidiClass::ParagraphSeparator || class == BidiClass::SegmentSeparator
}

/// X9 keeps the removed characters in the result; they inherit the level of
/// the preceding character, or the paragraph level for a leading run.
fn assign_removed_levels(units: &mut [Unit], base: u8) {
    let mut level = base;
    for unit in units.iter_mut() {
        if unit.removed {
            unit.level = level;
        } else {
            level = unit.level;
        }
    }
}

fn is_l1_whitespace(class: BidiClass) -> bool {
    class == BidiClass::WhiteSpace
        || class == BidiClass::FirstStrongIsolate
        || class == BidiClass::LeftToRightIsolate
        || class == BidiClass::RightToLeftIsolate
        || class == BidiClass::PopDirectionalIsolate
}

fn is_isolate_initiator(class: BidiClass) -> bool {
    class == BidiClass::LeftToRightIsolate
        || class == BidiClass::RightToLeftIsolate
        || class == BidiClass::FirstStrongIsolate
}

fn is_strong(class: BidiClass) -> bool {
    class == BidiClass::LeftToRight
        || class == BidiClass::RightToLeft
        || class == BidiClass::ArabicLetter
}

fn is_neutral(class: BidiClass) -> bool {
    matches!(
        class,
        BidiClass::OtherNeutral
            | BidiClass::WhiteSpace
            | BidiClass::BoundaryNeutral
            | BidiClass::ParagraphSeparator
            | BidiClass::SegmentSeparator
            | BidiClass::FirstStrongIsolate
            | BidiClass::LeftToRightIsolate
            | BidiClass::RightToLeftIsolate
            | BidiClass::PopDirectionalIsolate
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BidiCharacterTest` paragraph direction: 0 LTR, 1 RTL, 2 auto (P2/P3).
    fn params(direction: u8) -> BidiParams {
        match direction {
            1 => BidiParams {
                base: BaseDirection::Rtl,
                unicode_bidi: UnicodeBidi::Normal,
            },
            2 => BidiParams {
                base: BaseDirection::Ltr,
                unicode_bidi: UnicodeBidi::Plaintext,
            },
            _ => BidiParams::new(BaseDirection::Ltr),
        }
    }

    fn text(codepoints: &str) -> String {
        codepoints
            .split_whitespace()
            .filter_map(|cp| u32::from_str_radix(cp, 16).ok())
            .filter_map(char::from_u32)
            .collect()
    }

    /// Parses expected levels; `x` marks characters removed by X9.
    fn expected_levels(source: &str) -> Vec<Option<u8>> {
        source
            .split_whitespace()
            .map(|token| token.parse::<u8>().ok())
            .collect()
    }

    /// Cases taken from the Unicode conformance file
    /// `BidiCharacterTest-18.0.0.txt` (UAX #9 §4.4), one paragraph per case.
    const CONFORMANCE: &[(&str, &str, u8, &str)] = &[
        (
            "nested bracket pairs from the UAX #9 N0 examples, LTR",
            "05D0 05D1 0028 05D2 05D3 005B 0026 0065 0066 005D 002E 0029 0067 0068",
            0,
            "1 1 0 1 1 0 0 0 0 0 0 0 0 0",
        ),
        (
            "nested bracket pairs from the UAX #9 N0 examples, RTL",
            "05D0 05D1 0028 05D2 05D3 005B 0026 0065 0066 005D 002E 0029 0067 0068",
            1,
            "1 1 1 1 1 1 1 2 2 1 1 1 2 2",
        ),
        (
            "N0 c.1 with a nonspacing mark after the closing bracket",
            "0061 0028 0062 0029 0331",
            1,
            "2 2 2 2 2",
        ),
        (
            "N0 c.2: opposite strong type inside without context",
            "0028 05D0 0029 0020 0031 002E 0032",
            0,
            "0 1 0 0 2 2 2",
        ),
        (
            "N0 treats AN as R, including marks after the opening bracket",
            "0661 0028 0332 0662 0029 0333",
            0,
            "2 1 1 2 1 1",
        ),
        (
            "canonical bracket pair U+2329/U+232A",
            "0061 0020 2329 0062 002E 0031 232A",
            1,
            "2 2 2 2 2 2 2",
        ),
        (
            "canonical equivalence U+2329 opens for U+3009",
            "0061 0020 2329 0062 002E 0031 3009",
            1,
            "2 2 2 2 2 2 2",
        ),
        (
            "bracket pair around right-to-left text",
            "05D0 0020 2329 05D1 002E 0031 232A",
            0,
            "1 1 1 1 1 2 1",
        ),
        (
            "bracket pair across removed controls and an override",
            "202B 0061 0028 0062 202C 202E 0029",
            2,
            "x 2 2 2 x x 1",
        ),
        (
            "override, isolate, and embedding nesting",
            "202E 0061 202A 0062 202C 2066 0063 2069 202A 0064 202C 0065 202C",
            2,
            "x 1 x 2 x 1 2 1 x 2 x 1 x",
        ),
        (
            "LRI keeps the outer level with an LRE inside",
            "05D0 2066 202A 2069 05D1",
            0,
            "1 1 x 1 1",
        ),
        (
            "RLI keeps the outer level in an RTL paragraph",
            "0061 2067 202A 2069 0062",
            1,
            "2 2 x 2 2",
        ),
        (
            "dangling RLI compares eos with the paragraph level",
            "05D0 2067 202A 0041",
            1,
            "1 1 x 4",
        ),
        (
            "isolate, numbers, and brackets",
            "2066 0029 0029 0661 0028 0627 0029",
            1,
            "1 2 2 4 3 3 3",
        ),
        (
            "W2/W4: AL turns EN into AN and CS follows the numbers",
            "062A 0031 002F 0032",
            0,
            "1 2 2 2",
        ),
        (
            "W7: EN follows sos L across an AN",
            "0661 002D 0031",
            0,
            "2 0 0",
        ),
        (
            "W4: ES between European numbers",
            "05D0 0020 0031 002D 0032",
            0,
            "1 1 2 2 2",
        ),
        (
            "ALM makes the European numbers Arabic numbers",
            "061C 0020 0031 002D 0032",
            0,
            "1 1 2 1 2",
        ),
        (
            "plaintext base when only an AN is present",
            "002B 0661 0028 0662 0029",
            2,
            "0 2 1 2 1",
        ),
        (
            "plaintext base from the first strong letter",
            "062A 0031 002F 0032",
            2,
            "1 2 2 2",
        ),
        (
            "override inside an isolate does not leak",
            "05D0 2066 202D 2069 0031",
            0,
            "1 1 x 1 2",
        ),
        (
            "embedding nested in an isolate is popped by PDI",
            "0061 2067 202C 202E 2069 0062",
            1,
            "2 2 x x 2 2",
        ),
        (
            "bracket closed by an override",
            "202A 05D0 0028 05D1 202C 202D 0029",
            2,
            "x 3 3 3 x x 2",
        ),
    ];

    #[test]
    fn matches_uax9_conformance_subset() {
        for &(name, codepoints, direction, expected) in CONFORMANCE {
            let actual = resolved_levels(&text(codepoints), params(direction));
            let expected = expected_levels(expected);
            assert_eq!(actual.len(), expected.len(), "{name}: character count");
            for (index, want) in expected.iter().enumerate() {
                if let Some(want) = *want {
                    assert_eq!(actual[index], want, "{name}: level at {index}");
                }
            }
        }
    }

    #[test]
    fn hard_breaks_start_a_new_paragraph() {
        // P1/X8: explicit embeddings terminate at a paragraph separator, and
        // L1 gives the separator itself the paragraph level.
        let embed = BidiParams {
            base: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Embed,
        };
        assert_eq!(resolved_levels("a\nb", embed), vec![2, 0, 2]);
        // `plaintext` re-derives the base direction for each paragraph.
        let plaintext = BidiParams {
            base: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Plaintext,
        };
        assert_eq!(resolved_levels("א\nabc", plaintext), vec![1, 1, 0, 0, 0]);
        // CRLF is one paragraph break and keeps both characters at the previous
        // paragraph's level.
        assert_eq!(
            resolved_levels("abc\r\nא", plaintext),
            vec![0, 0, 0, 0, 0, 1]
        );
    }

    #[test]
    fn plaintext_direction_follows_p2() {
        let plaintext = BidiParams {
            base: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Plaintext,
        };
        // Digits are weak: the first strong type is still L.
        assert_eq!(resolved_levels("123abc", plaintext), vec![0; 6]);
        // P2 skips isolate contents, so the R character inside the isolate does
        // not make the paragraph RTL.
        assert_eq!(
            resolved_levels("\u{2067}א\u{2069}a", plaintext),
            vec![0, 1, 0, 0]
        );
        // `direction` does not decide the paragraph level for `plaintext`.
        let rtl_base = BidiParams {
            base: BaseDirection::Rtl,
            unicode_bidi: UnicodeBidi::Plaintext,
        };
        assert_eq!(resolved_levels("abc", rtl_base), vec![0, 0, 0]);
    }

    #[test]
    fn dangling_isolate_initiator_keeps_the_outer_level() {
        let ltr = BidiParams::new(BaseDirection::Ltr);
        // X5a assigns the initiator the level it had *before* the isolate was
        // pushed, and X10 compares eos with the paragraph level because the
        // initiator has no matching PDI.
        assert_eq!(resolved_levels("\u{2067}abc", ltr), vec![0, 2, 2, 2]);
        // With a matching PDI the isolate pair resolves as one neutral between
        // the surrounding right-to-left text (N1, I1).
        assert_eq!(resolved_levels("א\u{2066}\u{2069}ב", ltr), vec![1, 1, 1, 1]);
    }

    #[test]
    fn boundary_neutrals_are_not_resolved() {
        // X9 removes BN (here U+00AD soft hyphen) before W/N/I, so the two
        // digits resolve as one European number run even in an RTL paragraph.
        let rtl = BidiParams {
            base: BaseDirection::Rtl,
            unicode_bidi: UnicodeBidi::Normal,
        };
        assert_eq!(resolved_levels("1\u{00AD}2", rtl), vec![2, 2, 2]);
        // A leading BN takes the paragraph level, like a leading explicit
        // control (UAX #9 §5.2 leaves removed characters implementation-defined).
        let ltr = BidiParams::new(BaseDirection::Ltr);
        assert_eq!(resolved_levels("\u{00AD}א", ltr), vec![0, 1]);
    }

    #[test]
    fn trailing_whitespace_takes_the_paragraph_level() {
        let ltr = BidiParams::new(BaseDirection::Ltr);
        // L1: the space sits inside the RLE, but trailing whitespace resets to
        // the paragraph level; the removed controls keep neighbour levels.
        assert_eq!(
            resolved_levels("a\u{202B}א \u{202C}", ltr),
            vec![0, 0, 1, 0, 0]
        );
    }

    #[test]
    fn css_wrappers_use_the_x1_controls() {
        let embed = BidiParams {
            base: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Embed,
        };
        // LRE from level 0 raises the content to level 2.
        assert_eq!(resolved_levels("ab", embed), vec![2, 2]);
        let isolate = BidiParams {
            base: BaseDirection::Ltr,
            unicode_bidi: UnicodeBidi::Isolate,
        };
        assert_eq!(resolved_levels("ab", isolate), vec![2, 2]);
        let rtl_embed = BidiParams {
            base: BaseDirection::Rtl,
            unicode_bidi: UnicodeBidi::Embed,
        };
        // RLE from level 1 raises the content to level 3.
        assert_eq!(resolved_levels("אב", rtl_embed), vec![3, 3]);
    }

    #[test]
    fn explicit_depth_is_capped() {
        let ltr = BidiParams::new(BaseDirection::Ltr);
        // 63 nested RLEs reach max_depth (125); further embeddings overflow and
        // are ignored (X2), so the letter stays at the same level.
        let capped = format!("{}a", "\u{202B}".repeat(63));
        assert_eq!(resolved_levels(&capped, ltr)[63], 126);
        let overflow = format!("{}a", "\u{202B}".repeat(64));
        assert_eq!(resolved_levels(&overflow, ltr)[64], 126);
    }
}
